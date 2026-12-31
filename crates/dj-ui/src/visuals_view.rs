//! Fenêtre de réglage des visuels. L'affichage lui-même vit dans un autre processus.

use crate::settings::{Source, Visuals};
use crate::widgets::{DIM, RED, YELLOW};
use dj_audio::{AudioError, Capture};
use dj_core::{DeckId, MasterTap, OutputMode, Shared};
use dj_visual::benchmark::{Report, Verdict, label};
use dj_visual::{HostConfig, InputState, OpenSource, Quality, State, VisualHost};
use eframe::egui::{self, RichText, Slider, Ui};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Silence exigé avant de changer le retard : plus long que le plus grand retard possible.
const QUIET: Duration = Duration::from_millis(1200);

pub struct VisualsView {
    pub open: bool,
    host: Option<VisualHost>,
    error: Option<String>,
    /// Sortie audio à réécouter pour mesurer sa latence.
    device: Arc<Mutex<Option<String>>>,
    delay_ms: f32,
    advance_ms: f32,
    /// Retard voulu, pas forcément encore appliqué.
    wanted_s: f32,
    last_sound: Instant,
    /// Dernier test de l'ordinateur, gardé après l'arrêt des visuels.
    report: Option<Report>,
    testing: bool,
    /// Type de visuels choisi. `None` : automatique.
    quality: Option<Quality>,
    /// Visuels lancés, choix pas encore redonné : il faut d'abord les résultats du test.
    restore: bool,
    source: Option<Source>,
    /// Sources proposées, relues à chaque ouverture de la liste.
    sources: Vec<Source>,
    listing: bool,
    epoch: Instant,
    /// Pannes déjà signalées par [`Self::incident`].
    crashes: u32,
    failed: bool,
}

impl VisualsView {
    pub fn new(tap: MasterTap, shared: &Arc<Shared>, data: &Path, saved: Visuals) -> Self {
        let device = Arc::new(Mutex::new(None));
        let (mut host, error) = match HostConfig::current_program(data.to_owned()) {
            Ok(c) => (Some(host(tap, shared, c, &device)), None),
            Err(e) => (None, Some(e.to_string())),
        };
        if let Some(h) = &mut host {
            h.set_advance(saved.advance_ms / 1000.0);
            h.set_source(saved.source.as_ref().map(|s| opener(s, shared.clock.epoch())));
        }
        Self {
            open: false,
            host,
            error,
            device,
            delay_ms: saved.delay_ms,
            advance_ms: saved.advance_ms,
            wanted_s: 0.0,
            last_sound: Instant::now(),
            report: None,
            testing: false,
            quality: saved.quality,
            source: saved.source,
            sources: Vec::new(),
            listing: false,
            epoch: shared.clock.epoch(),
            restore: false,
            crashes: 0,
            failed: false,
        }
    }

    pub fn running(&mut self) -> bool {
        self.host.as_mut().is_some_and(VisualHost::active)
    }

    pub fn start(&mut self) {
        if let Some(h) = &mut self.host {
            h.start();
            self.restore = true;
        }
    }

    /// État en une ligne, pour le journal.
    pub fn summary(&self) -> String {
        match self.host.as_ref().map(VisualHost::status) {
            Some(s) => {
                let input = match s.input {
                    Some(InputState::Playing { bpm }) => format!(", source externe à {bpm:.0} BPM"),
                    Some(InputState::Silent) => ", source externe muette".into(),
                    Some(InputState::Missing(e)) => format!(", source externe absente ({e})"),
                    Some(InputState::Opening) | None => String::new(),
                };
                match s.alive {
                    Some(a) => format!(
                        "visuels {:.0} images/s, IA en retard de {:.0} ms, {} panne(s){input}",
                        a.fps, a.ai_lag_ms, s.crashes
                    ),
                    None => format!("visuels {:?}, {} panne(s){input}", s.state, s.crashes),
                }
            }
            None => "visuels indisponibles".into(),
        }
    }

    /// Nouvelle panne des visuels depuis le dernier appel, pour le journal.
    pub fn incident(&mut self) -> Option<String> {
        let s = self.host.as_ref()?.status();
        // Le compte repart de zéro à chaque démarrage.
        let new = s.crashes > self.crashes;
        self.crashes = s.crashes;
        let failed = matches!(s.state, State::Failed(_));
        let ended = failed && !std::mem::replace(&mut self.failed, failed);
        self.failed = failed;
        match (&s.state, s.last_crash) {
            (State::Failed(e), _) if ended => Some(format!("Visuels arrêtés : {e}")),
            (_, Some(e)) if new => Some(format!("Panne des visuels, relancés : {e}")),
            _ => None,
        }
    }

    pub fn set_tap(&mut self, tap: MasterTap) {
        if let Some(h) = &mut self.host {
            h.set_tap(tap);
        }
    }

    pub fn settings(&self) -> Visuals {
        Visuals {
            delay_ms: self.delay_ms,
            advance_ms: self.advance_ms,
            quality: self.quality,
            source: self.source.clone(),
        }
    }

    pub fn set_device(&self, id: Option<String>) {
        *self.device.lock().unwrap_or_else(PoisonError::into_inner) = id;
    }

    /// À appeler à chaque image, fenêtre de réglage ouverte ou non.
    pub fn update(&mut self, shared: &Shared) {
        if DeckId::ALL.into_iter().any(|d| shared.deck(d).playing()) {
            self.last_sound = Instant::now();
        }
        let active = self.host.as_mut().is_some_and(VisualHost::active);
        // Retarder Rust-DJ ne donnerait aucune avance sur un son qui vient d'ailleurs.
        let ours = active && self.source.is_none();
        self.wanted_s = if ours { self.delay_ms / 1000.0 } else { 0.0 };
        if self.restore
            && let (Some(host), Some(q)) = (&self.host, self.quality)
        {
            let s = host.status();
            if let (State::Running, Some(r)) = (&s.state, &s.report) {
                if let Some(q) = still_fits(r, q) {
                    host.set_quality(q);
                }
                self.restore = false;
            }
        }
        // Changer le retard fait sauter le son : attendre que rien ne joue.
        if self.pending(shared) && self.last_sound.elapsed() > QUIET {
            shared.params.set_master_delay(self.wanted_s);
        }
    }

    fn pending(&self, shared: &Shared) -> bool {
        (shared.params.master_delay() - self.wanted_s).abs() > 5e-4
    }

    pub fn ui(&mut self, ctx: &egui::Context, shared: &Shared) {
        let mut open = self.open;
        egui::Window::new("Visuels")
            .open(&mut open)
            .resizable(false)
            .default_width(380.0)
            // Sur la bibliothèque, pour laisser decks et mixeur visibles.
            .default_pos([880.0, 470.0])
            .show(ctx, |ui| self.content(ui, shared));
        self.open = open;
    }

    fn content(&mut self, ui: &mut Ui, shared: &Shared) {
        if let Some(e) = &self.error {
            ui.colored_label(RED, format!("Visuels indisponibles : {e}"));
        }
        self.source_ui(ui);
        let pending = self.pending(shared);
        let Some(host) = &mut self.host else { return };
        let active = host.active();
        let s = host.status();
        ui.horizontal(|ui| {
            if !active {
                if ui.button("Démarrer").clicked() {
                    host.start();
                    self.restore = true;
                }
            } else if ui.button("Arrêter").clicked() {
                host.stop();
            }
            let idle = active && s.state == State::Running;
            let again = ui.add_enabled(idle, egui::Button::new("Recalibrer"));
            if again.on_hover_text("Refait les mesures et revient au choix automatique.").clicked() {
                host.recalibrate();
                (self.quality, self.restore) = (None, false);
            }
            let ready = matches!(s.state, State::Stopped | State::Running) && !s.safe_mode;
            let test = ui.add_enabled(ready, egui::Button::new("Tester cet ordinateur"));
            if test
                .on_hover_text("Essaie chaque type de visuels. Ils se figent 15 à 25 s, pas le son.")
                .clicked()
            {
                self.restore |= !active;
                host.start();
                host.benchmark();
                self.testing = true;
            }
            if matches!(s.state, State::Stopped | State::Failed(_)) && !active {
                self.testing = false;
            }
            match &s.state {
                State::Calibrating if self.testing => ui.label("test en cours…"),
                State::Stopped => ui.colored_label(DIM, "arrêtés"),
                State::Starting => ui.label("démarrage…"),
                State::Calibrating => ui.label("calibration…"),
                State::Running => ui.label("en marche"),
                State::Restarting => ui.colored_label(YELLOW, "panne, nouveau départ…"),
                State::Failed(e) => ui.colored_label(RED, format!("arrêtés : {e}")),
            };
        });
        if let Some(r) = &s.report {
            self.testing &= self.report.as_ref() == Some(r);
            self.report = Some(r.clone());
        }
        if let Some(r) = &self.report {
            ui.separator();
            let current = s.alive.filter(|_| active).map(|a| (a.profile, a.height));
            if let Some(i) = report_table(ui, r, current, self.delay_ms, s.state == State::Running && !s.safe_mode) {
                host.set_quality(r.tiers[i].quality);
                self.quality = Some(r.tiers[i].quality);
                self.delay_ms = r.tiers[i].delay_ms as f32;
            }
        }
        ui.separator();
        if self.source.is_none() {
            ui.label("Retard du son de la salle");
            // N'agir qu'au relâchement : chaque changement fait sauter le son.
            let mut delay = self.delay_ms;
            ui.add(Slider::new(&mut delay, 0.0..=1000.0).step_by(10.0).suffix(" ms"));
            self.delay_ms = delay;
        } else {
            ui.colored_label(
                DIM,
                "Ce son est déjà joué quand il arrive ici : l'image le suit de peu, et les images d'IA d'un \
                 peu plus.",
            );
        }
        if pending {
            ui.horizontal(|ui| {
                ui.colored_label(YELLOW, "Changera au prochain silence.");
                if ui.button("Maintenant").on_hover_text("Le son de la salle va sauter.").clicked() {
                    shared.params.set_master_delay(self.wanted_s);
                }
            });
        }
        if shared.params.master_delay() > 0.0 && shared.params.output_mode() == OutputMode::Stereo {
            ui.colored_label(
                YELLOW,
                "Vous entendez aussi ce retard. Pour mixer, choisissez une sortie avec casque : lui reste \
                 en direct.",
            );
        }
        ui.add_space(6.0);
        ui.label("Avance de l'image");
        let slider = Slider::new(&mut self.advance_ms, -200.0..=300.0).step_by(5.0).suffix(" ms");
        let r = ui.add(slider).on_hover_text(
            "Augmentez si l'image arrive après le son : les projecteurs sont souvent lents.",
        );
        if r.changed() {
            host.set_advance(self.advance_ms / 1000.0);
        }
        ui.separator();
        if let Some(a) = s.alive.filter(|_| active) {
            let ai = match a.ai_amount > 0.0 {
                true => format!(", images d'IA en retard de {:.0} ms", a.ai_lag_ms),
                false => String::new(),
            };
            let shown = Quality { profile: a.profile, height: a.rendered };
            if a.fps > 0.0 {
                ui.label(format!("{}, {:.0} images/s{ai}", label(shown), a.fps));
                if a.rendered < a.height {
                    ui.colored_label(DIM, "Définition limitée à celle de la fenêtre des visuels.");
                }
            }
        }
        if let Some(ms) = s.sync_error_ms().filter(|_| active) {
            ui.label(format!("Écart entre image et son : {ms:+.0} ms"));
        }
        if active && self.source.is_none() {
            ui.colored_label(DIM, match s.extra_latency {
                Some(l) => format!("Latence cachée de la carte son : {:.0} ms, corrigée", l * 1e3),
                None if cfg!(windows) => "Latence de la carte son : pas encore mesurée".into(),
                None => "Latence de la carte son : celle annoncée par le système".into(),
            });
        }
        if let Some(e) = &s.last_crash {
            ui.colored_label(YELLOW, format!("{} panne(s), dernière : {e}", s.crashes));
            if s.safe_mode {
                ui.colored_label(YELLOW, "IA coupée jusqu'au prochain démarrage.");
            }
        }
        if !s.calibration.is_empty() {
            ui.collapsing("Calibration", |ui| {
                ui.label(RichText::new(&s.calibration).monospace().small());
            });
        }
        ui.colored_label(DIM, "Dans la fenêtre des visuels : F plein écran, Échap quitter.");
    }
}

impl VisualsView {
    fn source_ui(&mut self, ui: &mut Ui) {
        let label = |s: &Source| match s.output {
            true => format!("Son joué par : {}", s.name),
            false => format!("Entrée : {}", s.name),
        };
        let mut choice = self.source.clone();
        ui.label("Son suivi par les visuels");
        let shown = choice.as_ref().map_or("Rust-DJ".into(), label);
        let list = egui::ComboBox::from_id_salt("source").width(350.0).selected_text(shown).show_ui(ui, |ui| {
            if !self.listing {
                self.sources = sources();
            }
            ui.selectable_value(&mut choice, None, "Rust-DJ");
            for s in &self.sources {
                ui.selectable_value(&mut choice, Some(s.clone()), label(s));
            }
        });
        self.listing = list.inner.is_some();
        if choice != self.source {
            self.source = choice;
            if let Some(h) = &mut self.host {
                h.set_source(self.source.as_ref().map(|s| opener(s, self.epoch)));
            }
        }
        let (Some(source), Some(host)) = (&self.source, &mut self.host) else { return };
        if !host.active() {
            return;
        }
        match host.status().input {
            Some(InputState::Playing { bpm }) if bpm > 0.0 => {
                ui.label(format!("Son reçu, {bpm:.0} BPM"));
            }
            Some(InputState::Playing { .. }) => {
                ui.label("Son reçu, recherche du tempo…");
            }
            Some(InputState::Silent) if source.output => {
                ui.colored_label(YELLOW, "Rien n'arrive.").on_hover_text(
                    "Si un logiciel joue en ASIO ou en mode exclusif, Windows ne voit pas passer son son : \
                     choisissez-y WASAPI en mode partagé.",
                );
            }
            Some(InputState::Silent) => {
                ui.colored_label(YELLOW, "Rien n'arrive.");
            }
            Some(InputState::Missing(e)) => {
                ui.colored_label(RED, format!("Source indisponible : {e}. Nouvel essai en cours."));
            }
            Some(InputState::Opening) | None => {}
        }
    }
}

/// Sorties que Windows laisse écouter, puis entrées.
fn sources() -> Vec<Source> {
    let outputs = if cfg!(windows) { dj_audio::list_devices() } else { Ok(Vec::new()) };
    let as_source = |output| move |d: dj_audio::OutputDevice| Source { output, id: d.id, name: d.name };
    let outputs = outputs.unwrap_or_default().into_iter().map(as_source(true));
    outputs.chain(dj_audio::list_inputs().unwrap_or_default().into_iter().map(as_source(false))).collect()
}

fn opener(source: &Source, epoch: Instant) -> OpenSource {
    let source = source.clone();
    let open = move |id: &str| {
        #[cfg(windows)]
        if source.output {
            return Capture::output(Some(id), epoch);
        }
        Capture::input(id, epoch)
    };
    let (id, name, output) = (source.id.clone(), source.name.clone(), source.output);
    Arc::new(move || {
        let capture = open(&id).or_else(|e| {
            // Rebranchée sur une autre prise, une carte USB change d'identifiant mais pas de nom.
            let found = sources().into_iter().find(|s| s.output == output && s.name == name && s.id != id);
            found.map_or(Err(e), |s| open(&s.id))
        });
        let m = capture.map_err(|e| match e {
            AudioError::NoDevice => "débranchée ou absente".into(),
            e => e.to_string(),
        })?;
        let (sample_rate, blocks) = (m.sample_rate, m.blocks.clone());
        Ok(dj_visual::latency::Monitor { sample_rate, blocks, keep: Box::new(m) })
    })
}

/// Le choix gardé, si cet ordinateur le tient encore. Avec l'IA, la définition a pu changer depuis.
fn still_fits(r: &Report, q: Quality) -> Option<Quality> {
    let mut smooth = r.tiers.iter().filter(|t| t.verdict == Verdict::Smooth).map(|t| t.quality);
    let same = smooth.clone().find(|t| *t == q);
    same.or_else(|| smooth.find(|t| t.profile == q.profile && q.profile.ai().is_some()))
}

/// Résultats du test. Renvoie le palier que l'utilisateur vient de choisir.
fn report_table(
    ui: &mut Ui,
    r: &Report,
    current: Option<(dj_visual::Profile, u32)>,
    delay_ms: f32,
    can_choose: bool,
) -> Option<usize> {
    let mut chosen = None;
    let best = r.best().map(|t| t.quality);
    // 720p et 540p n'intéressent que les ordinateurs trop lents pour le 1080p.
    let full_hd = r.tiers.iter().any(|t| t.quality.height >= 1080 && t.verdict == Verdict::Smooth);
    egui::Grid::new("test").num_columns(4).spacing([14.0, 4.0]).show(ui, |ui| {
        for h in ["Visuels", "Images/s", "Retard du son", ""] {
            ui.colored_label(DIM, h);
        }
        ui.end_row();
        for (i, t) in r.tiers.iter().enumerate() {
            if full_hd && t.quality.height < 1080 {
                continue;
            }
            let star = if best == Some(t.quality) { " (conseillé)" } else { "" };
            if t.verdict == Verdict::No {
                ui.colored_label(DIM, label(t.quality));
                ui.colored_label(DIM, "non");
                ui.colored_label(DIM, "");
                ui.colored_label(DIM, "ⓘ").on_hover_text(t.reason.as_deref().unwrap_or("trop lent"));
                ui.end_row();
                continue;
            }
            ui.label(format!("{}{star}", label(t.quality)));
            let fps = format!("{:.0}", r.fps(t));
            let more = format!("Limite de cet ordinateur : {:.0} images/s", t.max_fps);
            match t.verdict {
                Verdict::Smooth => ui.label(fps).on_hover_text(more),
                _ => ui.colored_label(YELLOW, format!("{fps}, saccadé")).on_hover_text(more),
            };
            ui.label(format!("{} ms", t.delay_ms));
            let shown = current == Some((t.quality.profile, t.quality.height));
            if shown && delay_ms == t.delay_ms as f32 {
                ui.colored_label(DIM, "affiché");
            } else {
                let ok = can_choose && t.verdict == Verdict::Smooth;
                let b = ui.add_enabled(ok, egui::Button::new(if shown { "Régler" } else { "Choisir" }).small());
                if b.on_hover_text("Applique ces visuels et ce retard").clicked() {
                    chosen = Some(i);
                }
            }
            ui.end_row();
        }
    });
    chosen
}

#[cfg_attr(not(windows), allow(unused_variables, unused_mut))]
fn host(
    tap: MasterTap,
    shared: &Arc<Shared>,
    config: HostConfig,
    device: &Arc<Mutex<Option<String>>>,
) -> VisualHost {
    let mut host = VisualHost::new(tap, Arc::clone(shared), config);
    #[cfg(windows)]
    {
        let (epoch, device) = (shared.clock.epoch(), Arc::clone(device));
        host.set_monitor(Arc::new(move || {
            let id = device.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let m = Capture::output(id.as_deref(), epoch).ok()?;
            let (sample_rate, blocks) = (m.sample_rate, m.blocks.clone());
            Some(dj_visual::latency::Monitor { sample_rate, blocks, keep: Box::new(m) })
        }));
    }
    host
}

#[cfg(test)]
mod tests {
    use super::*;
    use dj_visual::Profile;
    use dj_visual::benchmark::Tier;

    /// Écoute la vraie sortie par défaut, sans rien jouer : `cargo test -p dj-ui -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore = "exige une carte son"]
    fn source_is_found_again_by_name() {
        let all = sources();
        let known = all.iter().find(|s| s.output && opener(s, Instant::now())().is_ok());
        let mut s = known.expect("aucune sortie écoutable").clone();
        s.id = "wasapi:{ancienne prise}".into();
        assert!(opener(&s, Instant::now())().is_ok(), "retrouvée par son nom");
        s.name = "Platine absente".into();
        let e = opener(&s, Instant::now())().err();
        assert_eq!(e.as_deref(), Some("débranchée ou absente"));
    }

    #[test]
    fn saved_visuals_return_only_if_still_smooth() {
        let q = |profile, height| Quality { profile, height };
        let tier = |quality, verdict| Tier {
            quality,
            verdict,
            max_fps: 100.0,
            ai_fps: 0.0,
            delay_ms: 60,
            reason: None,
        };
        let r = Report {
            screen_hz: 60.0,
            tiers: vec![
                tier(q(Profile::Max, 1440), Verdict::Choppy),
                tier(q(Profile::Ultra, 1440), Verdict::Smooth),
                tier(q(Profile::PureShaders, 2160), Verdict::Choppy),
                tier(q(Profile::PureShaders, 1080), Verdict::Smooth),
            ],
            took_ms: 1,
        };
        let same = q(Profile::PureShaders, 1080);
        assert_eq!(still_fits(&r, same), Some(same));
        assert_eq!(still_fits(&r, q(Profile::Ultra, 2160)), Some(q(Profile::Ultra, 1440)));
        assert_eq!(still_fits(&r, q(Profile::Max, 1440)), None);
        assert_eq!(still_fits(&r, q(Profile::PureShaders, 2160)), None);
    }
}
