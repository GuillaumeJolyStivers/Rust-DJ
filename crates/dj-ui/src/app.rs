//! Application : assemble moteur, sortie audio, chargeur, bibliothèque et MIDI.
//!
//! Le thread UI ne partage aucun verrou avec le thread audio. S'il se fige (dialogue système,
//! fenêtre déplacée sous Windows), le son continue.

use crate::awake::Awake;
use crate::deck_view::DeckView;
use crate::journal::Journal;
use crate::library_view::{LibraryAction, LibraryView};
use crate::settings::{Settings, Store};
use crate::visuals_view::VisualsView;
use crate::widgets::{BG, DIM, PANEL, RED, YELLOW};
use crate::{mixer_view, shortcuts, waveform_view};
use dj_audio::{
    Access, AudioOutput, LatencyOption, Library, Loader, LoaderEvent, OutputConfig, OutputDevice,
    StreamStatus,
};
use dj_core::{
    Controller, CrossfaderCurve, DeckCommand, DeckId, DeckParam, Engine, OutputMode,
    ParamId, Reclaimer, Shared,
};
use dj_midi::{Mapping, MidiHub};
use eframe::egui::{self, Color32, Key, RichText, Ui};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Options {
    pub audio: bool,
    pub db: PathBuf,
    /// Pistes à charger au démarrage sur A puis B.
    pub files: Vec<PathBuf>,
    /// Essai d'endurance de cette durée.
    pub trial: Option<Duration>,
}

/// Accès au moteur depuis les vues. Mémorise les envois refusés pour les signaler une fois.
pub struct Sender {
    ctl: Controller,
    failed: bool,
}

impl Sender {
    pub fn send(&mut self, d: DeckId, c: DeckCommand) {
        self.failed |= self.ctl.send(d, c).is_err();
    }
    pub fn get(&self, id: ParamId) -> f32 {
        self.ctl.shared().params.get(id)
    }
    pub fn set(&self, id: ParamId, v: f32) {
        self.ctl.set(id, v);
    }
}

/// L'UI et le MIDI, chacun avec sa file.
const SOURCES: usize = 2;
/// Un son arrêté sans erreur ne se signale pas : on surveille l'avancée des callbacks.
const STALL_S: f32 = 3.0;
/// Deuxième arrêt dans ce délai : la sortie choisie est en cause.
const STALL_MEMORY: Duration = Duration::from_secs(30);

struct Watch {
    callbacks: u64,
    still: f32,
    seen: Instant,
    last_stall: Option<Instant>,
}

impl Watch {
    fn new() -> Self {
        Self { callbacks: 0, still: 0.0, seen: Instant::now(), last_stall: None }
    }

    /// Vrai si plus aucun callback n'arrive. `dt` : temps depuis le dernier appel.
    fn stalled(&mut self, callbacks: u64, dt: f32) -> bool {
        if callbacks != self.callbacks {
            (self.callbacks, self.still) = (callbacks, 0.0);
            return false;
        }
        // Interface figée ou veille : un long trou ne prouve rien sur le son.
        self.still += dt.min(0.25);
        self.still >= STALL_S
    }
}

const TRIAL_REPORT: Duration = Duration::from_secs(300);

/// Essai sans personne : chaque piste finie est rechargée depuis le disque, puis relancée.
struct Trial {
    end: Instant,
    report: Instant,
    files: Vec<PathBuf>,
    loading: [bool; 2],
    loads: u32,
}

/// Compteurs déjà reportés dans le journal.
struct Noted {
    at: Instant,
    cuts: u64,
    starved: u64,
}

pub struct DjApp {
    shared: Arc<Shared>,
    out: Sender,
    reclaimer: Reclaimer,
    /// Moteur en attente d'une sortie (aucune carte son, ou changement en cours).
    idle: Option<Engine>,
    output: Option<AudioOutput>,
    config: OutputConfig,
    retry_at: Option<Instant>,
    watch: Watch,
    devices: Vec<OutputDevice>,
    /// Modes rapides de la sortie choisie, en plus du mode standard.
    latencies: Vec<LatencyOption>,
    midi: MidiHub,
    midi_ports: Vec<String>,
    loader: Loader,
    library: Option<Library>,
    list: LibraryView,
    decks: [DeckView; 2],
    seconds_visible: f64,
    notice: Option<(String, Instant)>,
    help: bool,
    visuals: VisualsView,
    /// Ce que l'utilisateur a choisi. `config`, lui, décrit ce qui tourne.
    settings: Settings,
    store: Store,
    journal: Journal,
    awake: Awake,
    noted: Noted,
    trial: Option<Trial>,
    /// Durée moyenne d'une image pendant la lecture, en secondes.
    frame_time: f32,
}

impl DjApp {
    pub fn new(ctx: &egui::Context, opts: Options) -> Self {
        style(ctx);
        let (mut engine, mut handles) = Engine::new(48_000, SOURCES);
        let data = opts.db.parent().unwrap_or(Path::new("."));
        let (journal, mut notice) = Journal::open(data);
        let (store, settings, unread) = Store::open(data);
        notice = unread.or(notice);
        handles.shared.params.set_curve(settings.crossfader);
        handles.shared.params.set_output_mode(settings.audio.headphones);
        let tap = engine.attach_tap();
        let visuals = VisualsView::new(tap, &handles.shared, data, settings.visuals.clone());
        let midi_ctl = handles.controllers.pop();
        let ui_ctl = handles.controllers.pop();
        let (Some(midi_ctl), Some(ui_ctl)) = (midi_ctl, ui_ctl) else {
            unreachable!("un contrôleur par source")
        };

        let library = Library::open(&opts.db)
            .map_err(|e| notice = Some(format!("Bibliothèque indisponible : {e}")))
            .ok();
        let folder = opts.db.parent().unwrap_or(Path::new(".")).join("mappings");
        let custom = user_mappings(&folder, &mut notice);
        let wake = ctx.clone();
        let mut app = Self {
            shared: handles.shared,
            out: Sender { ctl: ui_ctl, failed: false },
            reclaimer: handles.reclaimer,
            idle: Some(engine),
            output: None,
            config: settings.audio.config(),
            retry_at: None,
            watch: Watch::new(),
            devices: Vec::new(),
            latencies: Vec::new(),
            midi: MidiHub::new(midi_ctl, custom),
            midi_ports: Vec::new(),
            loader: Loader::new(opts.db, move || wake.request_repaint()),
            library,
            list: LibraryView::default(),
            decks: [
                DeckView::new(DeckId::A, Color32::from_rgb(64, 180, 232)),
                DeckView::new(DeckId::B, Color32::from_rgb(242, 140, 60)),
            ],
            seconds_visible: 8.0,
            notice: notice.map(|n| (n, Instant::now())),
            help: false,
            visuals,
            settings,
            store,
            journal,
            awake: Awake::new(),
            trial: opts.trial.map(|d| Trial {
                end: Instant::now() + d,
                report: Instant::now() + TRIAL_REPORT.min(d / 4),
                files: opts.files.clone(),
                loading: [true; 2],
                loads: 0,
            }),
            noted: Noted { at: Instant::now(), cuts: 0, starved: 0 },
            frame_time: 0.0,
        };
        if let Some((n, _)) = &app.notice {
            app.journal.log(n.clone());
        }
        if opts.audio {
            app.open_output();
            if app.output.is_none() && app.config.device.is_some() {
                // La sortie d'hier n'est pas branchée. Le choix reste enregistré.
                app.config = OutputConfig::default();
                app.open_output();
                if app.output.is_some() {
                    app.warn("Sortie habituelle absente : son sur la sortie par défaut.");
                }
            }
            app.refresh_devices();
            if let Some(port) = midi_at_start(app.settings.controller.as_deref(), &app.midi_ports) {
                app.connect_midi(&port);
            }
        }
        if app.trial.is_some() {
            app.shared.params.set(ParamId::MasterGain, 0.0);
            app.journal.log("Essai d'endurance, volume à zéro");
            app.visuals.start();
        }
        app.refresh_list();
        for (d, f) in DeckId::ALL.into_iter().zip(opts.files) {
            app.load(d, f);
        }
        app
    }

    // ---- Audio et MIDI ---------------------------------------------------------------------

    /// Un incident : affiché, et noté dans le journal.
    fn warn(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.journal.log(text.clone());
        self.say(text);
    }

    /// Un simple conseil.
    fn say(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }

    fn run_trial(&mut self, ctx: &egui::Context) {
        let Some(t) = &mut self.trial else { return };
        let now = Instant::now();
        let mut again = Vec::new();
        for (d, f) in DeckId::ALL.into_iter().zip(&t.files) {
            let st = self.shared.deck(d);
            // Attendre de l'avoir vue jouer : rechargée, la même piste garde le même identifiant.
            if st.playing() {
                t.loading[d.index()] = false;
            } else if !t.loading[d.index()] {
                t.loading[d.index()] = true;
                again.push((d, f.clone()));
            }
        }
        let over = now >= t.end;
        if over || now >= t.report {
            t.report = now + TRIAL_REPORT;
            let sound = self.output.as_ref().map_or("aucune sortie".into(), |o| {
                let s = &o.stats;
                format!(
                    "{} coupure(s), {} callbacks, pire calcul {:.2} ms, gigue p99,9 {} µs",
                    s.xruns() + s.overruns(),
                    s.callbacks(),
                    s.max_callback().as_secs_f64() * 1e3,
                    s.jitter_us(0.999)
                )
            });
            let (loads, visuals) = (t.loads, self.visuals.summary());
            self.journal.log(format!("Essai : {sound}, {loads} chargements, {visuals}"));
        }
        if over {
            self.journal.log("Essai terminé");
            self.trial = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        for (d, f) in again {
            self.load(d, f);
        }
    }

    /// Relève les compteurs du thread audio.
    fn note_cuts(&mut self) {
        self.noted.at = Instant::now();
        if let Some(o) = &self.output {
            let s = &o.stats;
            let cuts = s.xruns() + s.overruns();
            if cuts > self.noted.cuts {
                self.journal.log(format!(
                    "{} coupure(s), {cuts} depuis l'ouverture. Charge {:.0} %, pire calcul {:.2} ms",
                    cuts - self.noted.cuts,
                    s.load() * 100.0,
                    s.max_callback().as_secs_f64() * 1e3,
                ));
                self.noted.cuts = cuts;
            }
        }
        let starved = self.shared.starved_callbacks();
        if starved > self.noted.starved {
            let n = starved - self.noted.starved;
            self.journal.log(format!("Piste pas encore décodée à cet endroit : {n} blocs de silence"));
            self.noted.starved = starved;
        }
    }

    fn open_output(&mut self) {
        self.note_cuts();
        if let Some(o) = self.output.take() {
            self.idle = o.stop();
        }
        self.retry_at = None;
        self.watch.still = 0.0;
        self.visuals.set_device(self.config.device.clone());
        let engine = match self.idle.take() {
            Some(e) => e,
            None => self.new_engine(),
        };
        match AudioOutput::start(engine, &self.config) {
            Ok(o) => {
                let i = &o.info;
                let period = self.config.period_ms.map_or(String::new(), |p| format!(" {p:.1} ms"));
                self.journal.log(format!(
                    "Sortie ouverte : {}, {} Hz, {} canaux, {:?}{period}",
                    i.device, i.sample_rate, i.channels, self.config.access
                ));
                self.noted.cuts = 0;
                self.output = Some(o);
            }
            // Mode rapide refusé (sortie occupée, interdite…) : le son avant la latence.
            Err((e, engine)) if self.config.access != Access::Shared => {
                self.idle = engine.map(|e| *e);
                (self.config.access, self.config.period_ms) = (Access::Shared, None);
                self.open_output();
                self.warn(format!("Retour au mode standard : {e}"));
            }
            Err((e, engine)) => {
                self.idle = engine.map(|e| *e);
                self.warn(format!("Pas de sortie audio : {e}"));
                self.retry_at = Some(Instant::now() + Duration::from_secs(2));
            }
        }
    }

    /// Le pilote n'a pas rendu le moteur : un successeur reprend pistes, positions et réglages.
    fn new_engine(&mut self) -> Engine {
        let tracks = self.decks.each_ref().map(|v| Some((Arc::clone(v.track.as_ref()?), v.grid)));
        let (mut engine, mut h) = Engine::succeed(&self.shared, SOURCES, tracks);
        self.visuals.set_tap(engine.attach_tap());
        if let (Some(midi), Some(ui)) = (h.controllers.pop(), h.controllers.pop()) {
            self.midi.set_controller(midi);
            self.out.ctl = ui;
        }
        self.reclaimer = h.reclaimer;
        for v in &self.decks {
            // Chargement resté dans l'ancienne file : la piste repart du début, avec ses cues.
            let Some(t) = &v.track else { continue };
            if t.id() != self.shared.deck(v.id).track_id() {
                for (i, c) in v.saved_cues.into_iter().enumerate().filter(|(_, c)| c.is_some()) {
                    self.out.send(v.id, DeckCommand::SetHotCue(i as u8, c));
                }
            }
        }
        self.warn("Moteur audio relancé : pistes et positions reprises.");
        engine
    }

    fn refresh_devices(&mut self) {
        match dj_audio::list_devices() {
            Ok(d) => self.devices = d,
            Err(e) => self.warn(format!("Périphériques audio : {e}")),
        }
        self.latencies = dj_audio::latency_options(self.config.device.as_deref());
        match MidiHub::ports() {
            Ok(p) => self.midi_ports = p,
            Err(e) => self.warn(e.to_string()),
        }
    }

    fn connect_midi(&mut self, port: &str) {
        if let Err(e) = self.midi.connect(port) {
            self.warn(e.to_string());
        }
    }

    fn watch_output(&mut self) {
        let dt = self.watch.seen.elapsed().as_secs_f32();
        self.watch.seen = Instant::now();
        if self.noted.at.elapsed() > Duration::from_secs(1) {
            self.note_cuts();
        }
        let lost = self.output.as_ref().is_some_and(|o| o.stats.status() == StreamStatus::Lost);
        if lost {
            // Le périphérique choisi a disparu : repli sur la sortie par défaut du système.
            self.config = OutputConfig::default();
            self.latencies = dj_audio::latency_options(None);
            self.open_output();
            if self.output.is_some() {
                self.warn("Sortie audio débranchée : retour à la sortie par défaut.");
            }
        } else if self.output.as_ref().is_some_and(|o| self.watch.stalled(o.stats.callbacks(), dt)) {
            self.warn("Le son s'était arrêté sans erreur : sortie relancée.");
            // Même s'il est rendu, ce moteur a pu s'arrêter au milieu d'un calcul : en refaire un.
            drop(self.output.take().and_then(AudioOutput::stop));
            if self.watch.last_stall.replace(Instant::now()).is_some_and(|t| t.elapsed() < STALL_MEMORY) {
                self.config = OutputConfig::default();
                self.latencies = dj_audio::latency_options(None);
            }
            self.open_output();
        } else if self.retry_at.is_some_and(|t| Instant::now() >= t) {
            self.open_output();
        }
    }

    // ---- Pistes ----------------------------------------------------------------------------

    fn load(&mut self, d: DeckId, path: PathBuf) {
        if self.shared.deck(d).playing() {
            self.say("Ce deck est en lecture : mettez-le en pause avant de charger.");
            return;
        }
        self.loader.load(d, path);
    }

    fn refresh_list(&mut self) {
        let Some(lib) = &self.library else { return };
        match lib.list(&self.list.search) {
            Ok(rows) => {
                self.list.rows = rows;
                self.list.selected = self.list.selected.min(self.list.rows.len().saturating_sub(1));
            }
            Err(e) => self.warn(e.to_string()),
        }
    }

    fn handle_loader_events(&mut self) {
        let mut changed = false;
        while let Ok(e) = self.loader.events.try_recv() {
            match e {
                LoaderEvent::Ready { deck, track, title, artist, cues } => {
                    // Lancé entre-temps (MIDI) : ne pas couper le son du public.
                    if self.shared.deck(deck).playing() {
                        self.say("Chargement ignoré : le deck est en lecture.");
                        continue;
                    }
                    let v = &mut self.decks[deck.index()];
                    (v.title, v.artist) = (title, artist);
                    v.track = Some(Arc::clone(&track));
                    (v.grid, v.waveform, v.playhead, v.saved_cues) = (None, None, 0.0, cues);
                    self.out.send(deck, DeckCommand::Load(track));
                    if let Some(t) = &mut self.trial {
                        t.loads += 1;
                        self.out.send(deck, DeckCommand::Play);
                    }
                    for (i, c) in cues.into_iter().enumerate().filter(|(_, c)| c.is_some()) {
                        self.out.send(deck, DeckCommand::SetHotCue(i as u8, c));
                    }
                }
                LoaderEvent::Analyzed { deck, track_id, grid, waveform } => {
                    let v = &mut self.decks[deck.index()];
                    if v.track.as_ref().is_some_and(|t| t.id() == track_id) {
                        v.grid = grid;
                        v.waveform = Some(waveform);
                        self.out.send(deck, DeckCommand::SetBeatGrid { track_id, grid });
                    }
                }
                LoaderEvent::LibraryChanged => changed = true,
                LoaderEvent::Progress { done, total } => {
                    self.list.progress = (done < total).then_some((done, total));
                }
                LoaderEvent::Failed { what, error } => self.warn(format!("{what} : {error}")),
            }
        }
        if changed {
            self.refresh_list();
        }
    }

    /// Enregistre les hot cues modifiés, qu'ils viennent de la souris, du clavier ou du MIDI.
    fn persist_cues(&mut self) {
        let Some(lib) = &self.library else { return };
        let mut error = None;
        for v in &mut self.decks {
            let st = self.shared.deck(v.id);
            // Tant que le moteur n'a pas pris la nouvelle piste, ses cues sont ceux de l'ancienne.
            let Some(id) = v.track.as_ref().map(|t| t.id()).filter(|id| *id == st.track_id()) else {
                continue;
            };
            for (i, saved) in v.saved_cues.iter_mut().enumerate() {
                let now = st.hot_cue(i);
                if now != *saved {
                    if let Err(e) = lib.set_hot_cue(id, i, now) {
                        error = Some(e.to_string());
                    }
                    *saved = now;
                }
            }
        }
        if let Some(e) = error {
            self.warn(e);
        }
    }

    fn persist_settings(&mut self) {
        let p = &self.shared.params;
        self.settings.crossfader = p.curve();
        self.settings.audio.headphones = p.output_mode();
        self.settings.visuals = self.visuals.settings();
        if let Err(e) = self.store.update(&self.settings) {
            self.warn(e);
        }
    }

    // ---- Interface -------------------------------------------------------------------------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Pendant la saisie d'une recherche, les lettres ne pilotent pas les decks.
        let typing = ctx.egui_wants_keyboard_input();
        for (key, d) in shortcuts::CUE {
            let held = !typing && ctx.input(|i| i.focused && i.key_down(key));
            let was = &mut self.decks[d.index()].cue_key;
            if held != *was {
                *was = held;
                let c = if held { DeckCommand::CuePress } else { DeckCommand::CueRelease };
                self.out.send(d, c);
            }
        }
        if typing {
            return;
        }
        // La répétition automatique ne doit pas basculer PLAY en rafale.
        let pressed = |k: Key| {
            ctx.input(|i| {
                !i.modifiers.command
                    && i.events.iter().any(|e| {
                        matches!(e, egui::Event::Key { key, pressed: true, repeat: false, .. } if *key == k)
                    })
            })
        };
        for (k, d, c) in shortcuts::commands() {
            if pressed(k) {
                self.out.send(d, c);
            }
        }
        for (k, d) in shortcuts::PFL {
            if pressed(k) {
                self.shared.params.toggle_pfl(d);
            }
        }
        for (k, d) in shortcuts::LOAD {
            if pressed(k)
                && let Some(p) = self.list.selected_path()
            {
                self.load(d, p);
            }
        }
        let (left, right, dt) =
            ctx.input(|i| (i.key_down(Key::ArrowLeft), i.key_down(Key::ArrowRight), i.stable_dt));
        if left != right {
            let dir = if right { 1.0 } else { -1.0 };
            let x = self.out.get(ParamId::Crossfader) + dir * 2.0 * dt.min(0.1);
            self.out.set(ParamId::Crossfader, x);
            ctx.request_repaint();
        }
        let (up, down) =
            ctx.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
        if (up || down) && !self.list.rows.is_empty() {
            let s = self.list.selected;
            self.list.selected =
                if up { s.saturating_sub(1) } else { (s + 1).min(self.list.rows.len() - 1) };
            self.list.scroll_to_selection = true;
        }
    }

    fn handle_drops(&mut self, ctx: &egui::Context) {
        let files: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        for f in files {
            if f.is_dir() {
                self.loader.import(f);
                continue;
            }
            let free = DeckId::ALL.into_iter().find(|d| !self.shared.deck(*d).playing());
            match free {
                Some(d) => self.load(d, f),
                None => self.say("Les deux decks sont en lecture."),
            }
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Rust-DJ").strong());
            ui.separator();

            let current = self.output.as_ref().map_or("Aucune sortie", |o| o.info.device.as_str());
            let mut choice = None;
            egui::ComboBox::from_id_salt("sortie").width(220.0).selected_text(current).show_ui(
                ui,
                |ui| {
                    if ui.selectable_label(self.config.device.is_none(), "Par défaut").clicked() {
                        choice = Some(None);
                    }
                    for d in &self.devices {
                        let on = self.config.device.as_ref() == Some(&d.id);
                        if ui.selectable_label(on, &d.name).clicked() {
                            choice = Some(Some(d.id.clone()));
                        }
                    }
                },
            );
            if let Some(device) = choice {
                // Les périodes permises changent d'une carte à l'autre : on repart du standard.
                self.config = OutputConfig { device, ..Default::default() };
                self.settings.audio.choose(&self.config);
                self.latencies = dj_audio::latency_options(self.config.device.as_deref());
                self.open_output();
            }
            self.latency_menu(ui);

            let p = &self.shared.params;
            let channels = self.output.as_ref().map_or(2, |o| o.info.channels);
            let mode = p.output_mode();
            let label = |m| match m {
                OutputMode::Stereo => "Sans pré-écoute",
                OutputMode::SplitCue => "Câble splitter",
                OutputMode::MasterAndCue => "Casque sur 3-4",
            };
            egui::ComboBox::from_id_salt("mode").width(130.0).selected_text(label(mode)).show_ui(
                ui,
                |ui| {
                    for m in [OutputMode::Stereo, OutputMode::SplitCue, OutputMode::MasterAndCue] {
                        let ok = m != OutputMode::MasterAndCue || channels >= 4;
                        ui.add_enabled_ui(ok, |ui| {
                            let r = ui.selectable_label(mode == m, label(m));
                            if r.on_disabled_hover_text("Exige une carte à 4 sorties").clicked() {
                                p.set_output_mode(m);
                            }
                        });
                    }
                },
            );
            let curve = p.curve();
            let label = |c| match c {
                CrossfaderCurve::Linear => "Fondu linéaire",
                CrossfaderCurve::ConstantPower => "Puissance constante",
            };
            egui::ComboBox::from_id_salt("courbe").width(140.0).selected_text(label(curve)).show_ui(
                ui,
                |ui| {
                    for c in [CrossfaderCurve::ConstantPower, CrossfaderCurve::Linear] {
                        if ui.selectable_label(curve == c, label(c)).clicked() {
                            p.set_curve(c);
                        }
                    }
                },
            );

            let midi = self.midi.connected().map_or("MIDI : aucun".into(), |c| format!("MIDI : {}", c.1));
            let mut port = None;
            egui::ComboBox::from_id_salt("midi").width(150.0).selected_text(midi).show_ui(ui, |ui| {
                if ui.selectable_label(self.midi.connected().is_none(), "Aucun").clicked() {
                    port = Some(None);
                }
                for n in &self.midi_ports {
                    let on = self.midi.connected().is_some_and(|c| c.0 == n);
                    if ui.selectable_label(on, n).clicked() {
                        port = Some(Some(n.clone()));
                    }
                }
            });
            match port {
                Some(Some(n)) => {
                    self.connect_midi(&n);
                    self.settings.controller = Some(n);
                }
                Some(None) => {
                    self.midi.disconnect();
                    self.settings.controller = Some(String::new());
                }
                None => {}
            }
            if ui.button("⟳").on_hover_text("Actualiser les périphériques").clicked() {
                self.refresh_devices();
            }
            if ui.button("Raccourcis").clicked() {
                self.help = !self.help;
            }
            if ui.button("Visuels").clicked() {
                self.visuals.open = !self.visuals.open;
            }
        });
    }

    fn latency_menu(&mut self, ui: &mut Ui) {
        if self.latencies.is_empty() {
            return;
        }
        let label = |a: Access, ms: Option<f32>| {
            let ms = ms.map_or(String::new(), |m| format!(" {m:.1} ms"));
            match a {
                Access::Shared => "Latence standard".to_owned(),
                Access::SharedLowLatency => format!("Partagé{ms}"),
                Access::Exclusive => format!("Exclusif{ms}"),
            }
        };
        let now = (self.config.access, self.config.period_ms);
        let mut choice = None;
        let menu = egui::ComboBox::from_id_salt("latence").width(130.0);
        menu.selected_text(label(now.0, now.1)).show_ui(ui, |ui| {
            let fast = self.latencies.iter().map(|l| (l.access, Some(l.period_ms)));
            for o in std::iter::once((Access::Shared, None)).chain(fast) {
                let mut r = ui.selectable_label(now == o, label(o.0, o.1));
                if o.0 == Access::Exclusive {
                    r = r.on_hover_text(
                        "Les autres applications n'ont plus de son sur cette sortie.\n\
                         Le volume de Windows peut ne plus agir : baissez le master avant.",
                    );
                }
                if r.clicked() && now != o {
                    choice = Some(o);
                }
            }
        });
        if let Some((access, period_ms)) = choice {
            (self.config.access, self.config.period_ms) = (access, period_ms);
            self.settings.audio.choose(&self.config);
            self.open_output();
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(o) = &self.output {
                let s = &o.stats;
                let ms = s.last_buffer_frames() as f64 * 1000.0 / o.info.sample_rate.max(1) as f64;
                let text = format!(
                    "{} Hz · buffer {} ({ms:.1} ms) · charge {:.1} %",
                    o.info.sample_rate,
                    s.last_buffer_frames(),
                    s.load() * 100.0
                );
                ui.colored_label(DIM, text);
                let cuts = s.xruns() + s.overruns();
                let c = if cuts > 0 { RED } else { DIM };
                ui.colored_label(c, format!("coupures : {cuts}"))
                    .on_hover_text("Détails dans journal.log, dans le dossier de la bibliothèque.");
                if self.frame_time > 0.0 {
                    ui.colored_label(DIM, format!("{:.0} images/s", 1.0 / self.frame_time));
                }
                if s.status() == StreamStatus::NoRealtimePriority {
                    ui.colored_label(YELLOW, "priorité temps réel refusée");
                }
            } else {
                ui.colored_label(RED, "Audio arrêté");
            }
            if self.notice.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(8)) {
                self.notice = None;
            }
            if let Some((n, _)) = &self.notice {
                ui.separator();
                ui.add(egui::Label::new(RichText::new(n).color(YELLOW)).truncate());
            }
        });
    }

    fn waveforms(&mut self, ui: &mut Ui) {
        let mut zoom = 1.0;
        for v in &mut self.decks {
            let st = self.shared.deck(v.id);
            let r = waveform_view::zoomed(ui, v, st, self.seconds_visible, 84.0);
            if r.contains_pointer() {
                zoom *= (-ui.input(|i| i.smooth_scroll_delta.y) as f64 * 0.004).exp();
            }
            // Glisser l'onde = poser la main sur le vinyle.
            let held = r.dragged() && v.track.is_some();
            if held != v.scratching {
                v.scratching = held;
                self.out.send(v.id, DeckCommand::JogTouch(held));
            }
            let dx = r.drag_delta().x;
            if held && dx != 0.0 {
                let s = -dx as f64 / r.rect.width() as f64 * self.seconds_visible;
                self.out.send(v.id, DeckCommand::JogMove(s as f32));
            }
        }
        self.seconds_visible = (self.seconds_visible * zoom).clamp(1.0, 60.0);
    }

    /// Tout ce qui ne dessine rien. Appelé avant chaque image, et aussi fenêtre réduite : le son doit
    /// rester surveillé quand personne ne regarde.
    fn tick(&mut self, ctx: &egui::Context) {
        self.reclaimer.collect();
        self.watch_output();
        self.handle_loader_events();
        self.visuals.update(&self.shared);
        if let Some(e) = self.visuals.incident() {
            self.journal.log(e);
        }
        let playing = DeckId::ALL.into_iter().any(|d| self.shared.deck(d).playing());
        let active = self.visuals.running() || playing;
        if let Some(e) = self.awake.update(active) {
            self.journal.log(e);
        }
        self.persist_cues();
        self.run_trial(ctx);
        self.persist_settings();
        if std::mem::take(&mut self.out.failed) {
            self.warn("Commande ignorée : le moteur audio ne tourne pas.");
        }
        // Au repos ou fenêtre réduite : 10 fois par seconde suffisent au MIDI et aux VU.
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.handle_keys(&ctx);
        self.handle_drops(&ctx);
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        for v in &mut self.decks {
            let tempo = self.shared.params.deck(v.id, DeckParam::Tempo);
            v.advance_playhead(self.shared.deck(v.id), tempo, dt);
        }

        let frame = egui::Frame::new().fill(BG).inner_margin(8.0);
        egui::Panel::top("barre").frame(frame).show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("état").frame(frame).show(ui, |ui| self.status_bar(ui));
        egui::Panel::top("ondes").frame(frame).show(ui, |ui| self.waveforms(ui));
        egui::Panel::top("decks").frame(frame).show(ui, |ui| {
            let mixer = 300.0;
            let gap = ui.spacing().item_spacing.x;
            let side = ((ui.available_width() - mixer - 2.0 * gap) / 2.0).max(200.0);
            let card = egui::Frame::new().fill(PANEL).corner_radius(6.0).inner_margin(10.0);
            ui.horizontal_top(|ui| {
                let [a, b] = &mut self.decks;
                deck_card(ui, card, side, a, &self.shared, &mut self.out);
                ui.allocate_ui(egui::vec2(mixer, 0.0), |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(mixer);
                        let views = &[&*a, &*b];
                        mixer_view::show(ui, views, &self.shared, &mut self.out);
                    });
                });
                deck_card(ui, card, side, b, &self.shared, &mut self.out);
            });
        });
        let action =
            egui::CentralPanel::default().frame(frame).show(ui, |ui| self.list.ui(ui)).inner;
        match action {
            Some(LibraryAction::Import(p)) => self.loader.import(p),
            Some(LibraryAction::Search) => self.refresh_list(),
            Some(LibraryAction::Load(d, p)) => self.load(d, p),
            None => {}
        }
        egui::Window::new("Raccourcis clavier").open(&mut self.help).resizable(false).show(
            &ctx,
            |ui| {
                egui::Grid::new("aide").num_columns(3).spacing([24.0, 6.0]).show(ui, |ui| {
                    ui.strong("Action");
                    ui.strong("Deck A");
                    ui.strong("Deck B");
                    ui.end_row();
                    for (what, a, b) in shortcuts::HELP {
                        ui.label(*what);
                        ui.monospace(*a);
                        ui.monospace(*b);
                        ui.end_row();
                    }
                });
            },
        );

        self.visuals.ui(&ctx, &self.shared);
        // Lecture : cadence de l'écran (vsync).
        let live = DeckId::ALL.into_iter().any(|d| self.shared.deck(d).playing());
        self.frame_time = match (live, self.frame_time) {
            (false, _) => 0.0,
            (true, 0.0) => dt,
            (true, t) => t + (dt - t) * 0.05,
        };
        if live || self.decks.iter().any(|v| v.scratching) {
            ctx.request_repaint();
        }
    }
}

impl eframe::App for DjApp {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }

    fn on_exit(&mut self) {
        // Plus personne pour lire un message d'erreur.
        let _ = self.store.flush();
        self.note_cuts();
        self.journal.close();
        // Sans cela, un pilote figé empêcherait l'application de se fermer.
        self.idle = self.output.take().and_then(AudioOutput::stop);
    }
}

/// Contrôleur à ouvrir au démarrage : celui choisi, sinon le seul branché. `saved` vide : aucun.
fn midi_at_start(saved: Option<&str>, ports: &[String]) -> Option<String> {
    match saved {
        Some("") => None,
        Some(s) if ports.iter().any(|p| p == s) => Some(s.to_owned()),
        _ => match ports {
            [only] => Some(only.clone()),
            _ => None,
        },
    }
}

fn deck_card(
    ui: &mut Ui,
    card: egui::Frame,
    width: f32,
    v: &mut DeckView,
    shared: &Shared,
    out: &mut Sender,
) {
    ui.allocate_ui(egui::vec2(width, 0.0), |ui| {
        card.show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width(width - 20.0);
                v.ui(ui, shared.deck(v.id), out);
            });
        });
    });
}

fn user_mappings(folder: &Path, notice: &mut Option<String>) -> Vec<Mapping> {
    let Ok(dir) = std::fs::read_dir(folder) else { return Vec::new() };
    dir.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .filter_map(|p| {
            let r = std::fs::read_to_string(&p)
                .map_err(|e| e.to_string())
                .and_then(|t| Mapping::parse(&t).map_err(|e| e.to_string()));
            r.map_err(|e| *notice = Some(format!("Mapping {} : {e}", p.display()))).ok()
        })
        .collect()
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.selection.bg_fill = Color32::from_rgb(48, 74, 102);
    ctx.set_visuals_of(egui::Theme::Dark, v);
}

#[cfg(test)]
mod tests {
    //! L'interface complète, sans fenêtre ni carte son : on injecte des événements egui et on
    //! fait tourner le moteur à la main.
    use super::*;
    use eframe::egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};

    struct Rig {
        ctx: egui::Context,
        app: DjApp,
        dir: PathBuf,
        time: f64,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Rig {
        fn new(name: &str) -> Self {
            Self::with_audio(name, false)
        }

        fn with_audio(name: &str, audio: bool) -> Self {
            let dir = std::env::temp_dir().join(format!("rust-dj-ui-{}-{name}", std::process::id()));
            let ctx = egui::Context::default();
            let opts = Options { audio, db: dir.join("l.db"), files: vec![], trial: None };
            let app = DjApp::new(&ctx, opts);
            Self { ctx, app, dir, time: 0.0 }
        }

        /// Une image d'UI puis ~16 ms d'audio.
        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 820.0))),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = self.ctx.run_ui(input, |ui| {
                self.app.tick(ui.ctx());
                self.app.show(ui);
            });
            out.textures_delta.clear(); // pas de GPU ici
            if let Some(e) = &mut self.app.idle {
                e.process(&mut [0.0; 2 * 800], 2);
            }
        }

        fn key(&mut self, key: Key, pressed: bool, repeat: bool) {
            let modifiers = Modifiers::NONE;
            self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat, modifiers }]);
        }

        fn load(&mut self, d: DeckId, id: u64, bpm: f64) {
            let track = dj_core::TrackBuffer::from_interleaved(id, 48_000, &vec![0.2; 96_000 * 30]);
            let grid = Some(dj_core::BeatGrid { bpm, first_beat: 0.0, sample_rate: 48_000 });
            let v = &mut self.app.decks[d.index()];
            v.waveform = Some(Arc::new(dj_core::Waveform::analyze(&track)));
            (v.track, v.grid) = (Some(Arc::clone(&track)), grid);
            self.app.out.send(d, DeckCommand::Load(track));
            self.app.out.send(d, DeckCommand::SetBeatGrid { track_id: id, grid });
            self.frame(vec![]);
        }

        fn deck(&self, d: DeckId) -> &dj_core::DeckState {
            self.app.shared.deck(d)
        }
    }

    #[test]
    fn keyboard_drives_the_engine() {
        let mut r = Rig::new("clavier");
        r.load(DeckId::A, 1, 120.0);
        r.load(DeckId::B, 2, 124.0);
        r.key(Key::S, true, false);
        r.key(Key::S, true, true);
        assert!(r.deck(DeckId::A).playing(), "la répétition automatique ne rebascule pas");
        assert!(!r.deck(DeckId::B).playing());
        r.key(Key::S, false, false);

        r.key(Key::J, true, false);
        for _ in 0..5 {
            r.frame(vec![]);
        }
        assert!(r.deck(DeckId::B).playing(), "CUE tenu : pré-écoute");
        r.key(Key::J, false, false);
        r.frame(vec![]);
        assert!(!r.deck(DeckId::B).playing() && r.deck(DeckId::B).position() == 0.0);

        r.key(Key::H, true, false);
        assert!((r.deck(DeckId::B).bpm() - 120.0).abs() < 0.01, "SYNC sur A");
    }

    #[test]
    fn choices_come_back_and_fallbacks_do_not_erase_them() {
        let mut r = Rig::new("reglages");
        let wanted = OutputConfig {
            device: Some("carte de scène".into()),
            access: Access::Exclusive,
            period_ms: Some(3.0),
        };
        r.app.settings.audio.choose(&wanted);
        r.app.settings.controller = Some("DDJ".into());
        r.app.shared.params.set_curve(CrossfaderCurve::Linear);
        r.app.shared.params.set_output_mode(OutputMode::SplitCue);
        // Carte débranchée : repli automatique.
        r.app.config = OutputConfig::default();
        r.frame(vec![]);
        eframe::App::on_exit(&mut r.app);

        let ctx = egui::Context::default();
        let opts = Options { audio: false, db: r.dir.join("l.db"), files: vec![], trial: None };
        let again = DjApp::new(&ctx, opts);
        assert_eq!(again.config.device, wanted.device);
        assert_eq!((again.config.access, again.config.period_ms), (Access::Exclusive, Some(3.0)));
        assert_eq!(again.settings, r.app.settings);
        assert_eq!(again.shared.params.curve(), CrossfaderCurve::Linear);
        assert_eq!(again.shared.params.output_mode(), OutputMode::SplitCue);
    }

    #[test]
    fn incidents_reach_the_journal_but_hints_do_not() {
        let mut r = Rig::new("journal");
        let bad = r.dir.join("abime.mp3");
        std::fs::write(&bad, b"pas du son").unwrap();
        r.app.load(DeckId::A, bad);
        for _ in 0..200 {
            r.frame(vec![]);
            std::thread::sleep(Duration::from_millis(5));
            if r.app.notice.is_some() {
                break;
            }
        }
        r.app.say("un conseil");
        eframe::App::on_exit(&mut r.app);
        let t = std::fs::read_to_string(r.dir.join("journal.log")).unwrap();
        assert!(t.contains("abime.mp3 : ") && !t.contains("un conseil"), "{t}");
        assert!(t.trim_end().ends_with("Fermeture"));
    }

    #[test]
    fn stall_needs_real_silence() {
        let mut w = Watch::new();
        assert!((0..100).all(|i| !w.stalled(i, 0.1)), "le son avance");
        assert!(!w.stalled(99, 60.0), "interface figée une minute");
        assert!((0..10).all(|_| !w.stalled(99, 0.1)));
        assert!((0..20).any(|_| w.stalled(99, 0.1)));
    }

    #[test]
    fn lost_engine_is_replaced_without_losing_the_set() {
        let mut r = Rig::new("perdu");
        r.load(DeckId::A, 1, 120.0);
        r.load(DeckId::B, 2, 124.0);
        r.app.shared.params.set(ParamId::Deck(DeckId::A, DeckParam::Tempo), 1.04);
        r.app.out.send(DeckId::A, DeckCommand::Seek(480_000.0));
        r.app.out.send(DeckId::A, DeckCommand::SetHotCue(2, Some(96_000.0)));
        r.app.out.send(DeckId::A, DeckCommand::Play);
        r.frame(vec![]);
        r.frame(vec![]);
        let at = r.deck(DeckId::A).position();

        let mut ghost = r.app.idle.take().expect("moteur");
        // Une piste chargée pendant la panne n'atteint jamais l'ancien moteur.
        let late = dj_core::TrackBuffer::from_interleaved(3, 48_000, &vec![0.1; 96_000]);
        r.app.decks[1].track = Some(Arc::clone(&late));
        r.app.decks[1].saved_cues[0] = Some(4_800.0);
        r.app.out.send(DeckId::B, DeckCommand::Load(late));
        let engine = r.app.new_engine();
        r.app.idle = Some(engine);
        r.frame(vec![]);

        let a = r.deck(DeckId::A);
        assert!(a.playing() && a.hot_cue(2) == Some(96_000.0));
        assert!((at..at + 2_000.0).contains(&a.position()), "{} après {at}", a.position());
        assert!((a.bpm() - 124.8).abs() < 0.01, "grille et tempo repris");
        assert_eq!((r.deck(DeckId::B).track_id(), r.deck(DeckId::B).hot_cue(0)), (3, Some(4_800.0)));

        // L'ancien moteur se réveille : silence, et l'état affiché ne bouge pas.
        let before = r.deck(DeckId::A).position();
        let mut out = [1.0; 256];
        ghost.process(&mut out, 2);
        assert!(out.iter().all(|x| *x == 0.0) && r.deck(DeckId::A).position() == before);

        // Les commandes passent par le nouveau moteur.
        r.key(Key::S, true, false);
        assert!(!r.deck(DeckId::A).playing());
    }

    /// Silencieux : `cargo test -p dj-ui -- --ignored`
    #[test]
    #[ignore = "exige une carte son"]
    fn real_output_recovers_from_a_stall_and_a_lost_engine() {
        let mut r = Rig::with_audio("panne", true);
        r.app.shared.params.set(ParamId::MasterGain, 0.0);
        r.load(DeckId::A, 1, 120.0);
        r.app.out.send(DeckId::A, DeckCommand::Play);
        let run = |r: &mut Rig, s: f32| {
            let t = Instant::now();
            while t.elapsed().as_secs_f32() < s {
                r.frame(vec![]);
                std::thread::sleep(Duration::from_millis(16));
            }
        };
        run(&mut r, 0.5);
        let at = r.deck(DeckId::A).position();
        assert!(at > 0.0);
        // Compteur détaché : pour l'application, plus aucun callback n'arrive.
        r.app.output.as_mut().unwrap().stats = Arc::default();
        run(&mut r, 5.0);
        let o = r.app.output.as_ref().expect("sortie rouverte");
        assert!(o.stats.callbacks() > 5 && r.deck(DeckId::A).position() > at);

        // Flux jamais rendu : l'ancien moteur continue de tourner sur la vraie carte son.
        std::mem::forget(r.app.output.take());
        let at = r.deck(DeckId::A).position();
        r.app.open_output();
        run(&mut r, 1.0);
        let moved = (r.deck(DeckId::A).position() - at) / 48_000.0;
        assert!((0.5..1.5).contains(&moved), "un seul moteur avance : {moved} s");
        assert!(r.deck(DeckId::A).playing());
    }

    #[test]
    fn controller_at_start() {
        let ports = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let two = ports(&["A", "B"]);
        assert_eq!(midi_at_start(None, &two), None, "l'utilisateur choisit");
        assert_eq!(midi_at_start(Some("B"), &two).as_deref(), Some("B"));
        assert_eq!(midi_at_start(Some("C"), &two), None);
        assert_eq!(midi_at_start(Some("C"), &ports(&["A"])).as_deref(), Some("A"));
        assert_eq!(midi_at_start(Some(""), &ports(&["A"])), None, "« Aucun » est un choix");
    }

    /// Silencieux : `cargo test -p dj-ui -- --ignored`
    #[test]
    #[ignore = "exige une carte son"]
    fn missing_saved_device_falls_back_to_the_default_one() {
        let first = Rig::new("absente");
        let text = "[audio]\ndevice = \"wasapi:absente\"\naccess = \"Exclusive\"\nperiod_ms = 3.0\n";
        std::fs::write(first.dir.join("settings.toml"), text).unwrap();
        let ctx = egui::Context::default();
        let opts = Options { audio: true, db: first.dir.join("l.db"), files: vec![], trial: None };
        let app = DjApp::new(&ctx, opts);
        assert!(app.output.is_some() && app.config.device.is_none());
        assert_eq!(app.settings.audio.device.as_deref(), Some("wasapi:absente"), "choix gardé");
    }

    #[test]
    fn room_delay_waits_for_silence() {
        let mut r = Rig::new("retard");
        r.app.visuals.open = true;
        r.load(DeckId::A, 1, 120.0);
        // Retard laissé par des visuels arrêtés en pleine musique.
        r.app.shared.params.set_master_delay(0.5);
        r.key(Key::S, true, false);
        r.key(Key::S, false, false);
        r.frame(vec![]);
        let playing = r.deck(DeckId::A).playing();
        assert!(playing, "le deck doit jouer");
        assert_eq!(r.app.shared.params.master_delay(), 0.5, "aucun saut pendant la lecture");
        r.app.out.send(DeckId::A, DeckCommand::Pause);
        r.frame(vec![]);
        assert_eq!(r.app.shared.params.master_delay(), 0.5, "la fin du son doit sortir");
        std::thread::sleep(Duration::from_millis(1300));
        r.frame(vec![]);
        assert_eq!(r.app.shared.params.master_delay(), 0.0);
    }

    #[test]
    fn dragging_the_waveform_scratches() {
        let mut r = Rig::new("souris");
        r.load(DeckId::A, 1, 120.0);
        r.app.out.send(DeckId::A, DeckCommand::Seek(480_000.0));
        r.frame(vec![]);
        // Première onde, juste sous la barre supérieure.
        let p = Pos2::new(640.0, 90.0);
        let button = |pressed, pos| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        r.frame(vec![Event::PointerMoved(p)]);
        r.frame(vec![button(true, p)]);
        for i in 1..=20 {
            r.frame(vec![Event::PointerMoved(p + vec2(-8.0 * i as f32, 0.0))]);
        }
        for _ in 0..20 {
            r.frame(vec![]);
        }
        // 160 px vers la gauche sur 8 s visibles : ~1 s en avant.
        let moved = (r.deck(DeckId::A).position() - 480_000.0) / 48_000.0;
        assert!((0.85..1.1).contains(&moved), "déplacement de {moved} s");
        r.frame(vec![button(false, p)]);
        r.frame(vec![]);
        assert!(!r.app.decks[0].scratching);
    }

    #[test]
    fn typing_a_search_does_not_trigger_shortcuts() {
        let mut r = Rig::new("saisie");
        r.load(DeckId::A, 1, 120.0);
        // Tab jusqu'au champ de recherche.
        for _ in 0..80 {
            if r.ctx.egui_wants_keyboard_input() {
                break;
            }
            r.key(Key::Tab, true, false);
        }
        assert!(r.ctx.egui_wants_keyboard_input(), "champ de recherche atteint");
        r.key(Key::S, true, false);
        assert!(!r.deck(DeckId::A).playing());
    }

    /// Silencieux, mais prend brièvement la sortie aux autres applications :
    /// `cargo test -p dj-ui -- --ignored`
    #[test]
    #[ignore = "exige une carte son Windows acceptant le mode exclusif"]
    fn latency_menu_switches_the_real_device_and_keeps_the_deck() {
        let mut r = Rig::with_audio("latence", true);
        r.app.shared.params.set(ParamId::MasterGain, 0.0);
        let wait = || std::thread::sleep(Duration::from_millis(300));
        r.load(DeckId::A, 1, 120.0);
        r.app.out.send(DeckId::A, DeckCommand::Seek(480_000.0));
        wait();
        let click = |r: &mut Rig, p: Pos2| {
            for pressed in [true, false] {
                let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
                r.frame(vec![
                    Event::PointerMoved(p),
                    Event::PointerButton { pos: p, button, pressed, modifiers },
                ]);
            }
            r.frame(vec![]);
        };
        for (access, ys) in [(Access::Exclusive, 40..130), (Access::Shared, 36..60)] {
            for y in ys.step_by(8) {
                if r.app.config.access == access {
                    break;
                }
                // Loin du menu pour le fermer, puis ouverture et essai d'une ligne.
                click(&mut r, Pos2::new(640.0, 700.0));
                click(&mut r, Pos2::new(370.0, 18.0));
                click(&mut r, Pos2::new(350.0, y as f32));
            }
            assert_eq!(r.app.config.access, access, "choix dans le menu");
            wait();
            let o = r.app.output.as_ref().expect("sortie ouverte");
            let ms = o.stats.last_buffer_frames() as f32 * 1000.0 / o.info.sample_rate as f32;
            println!("{access:?} : buffer de {ms:.2} ms");
            assert!(o.stats.callbacks() > 5);
            assert_eq!(ms < 9.0, access == Access::Exclusive);
            assert_eq!(r.deck(DeckId::A).position(), 480_000.0, "le deck survit au changement");
        }
    }
}
