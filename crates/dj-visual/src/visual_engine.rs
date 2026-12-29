//! Assemble les modules : une image par appel, sans jamais attendre l'IA.

use crate::ai_stylizer::{AiEvent, AiWorker};
use crate::audio_bridge::AudioFeatures;
use crate::benchmark::{self, Report};
use crate::profiler::{Calibration, HardwareProfiler, WarmStylizer, percentile};
use crate::quality_manager::{AiPlan, Profile, Quality, QualityManager};
use crate::renderer_wgpu::{Draw, Globals, Gpu, GpuError, Renderer};
use crate::timeline::{Moment, Timeline};
use std::collections::VecDeque;
use std::time::Instant;

/// Images d'une boucle : une par demi-temps, sur 4 temps.
const LOOP_FRAMES: u32 = 8;
const LOOP_BEATS: f64 = 4.0;
/// Durée minimale d'affichage d'une boucle, avant de montrer la suivante.
const LOOP_HOLD_S: f64 = 16.0;
/// Durée d'un fondu entre shaders seuls et image stylisée.
const FADE_S: f32 = 0.6;
/// Avance maximale des images préparées par l'IA. Au-delà, elles n'apporteraient que de la
/// mémoire occupée.
pub(crate) const MAX_LEAD_S: f64 = 0.3;
/// Marge gardée avant la fin des mesures connues.
pub(crate) const LEAD_MARGIN_S: f64 = 0.03;
/// Images stylisées en attente d'affichage, au plus.
const LIVE_LAYERS: u32 = 16;
/// Tempo utilisé pour les boucles quand la musique n'en a pas.
const FREE_BPM: f64 = 120.0;
/// Délais d'IA gardés pour en tirer un centile.
const TURNAROUNDS: usize = 128;

/// Résumé d'une image, pour l'affichage et les mesures.
#[derive(Clone, Copy, Debug)]
pub struct FrameReport {
    pub quality: Quality,
    /// Hauteur calculée : au plus celle du palier, et pas plus que l'écran n'en montre.
    pub rendered: u32,
    /// Moyenne des 60 dernières images, en ms.
    pub average_ms: f32,
    /// Présence de l'image stylisée : 0 à 1.
    pub ai_amount: f32,
    /// Retard des images stylisées sur le son, en secondes. 0 : synchronisées.
    pub ai_lag: f32,
    /// Heure d'écoute du dernier kick dont l'éclair est commencé.
    pub kick_at: f64,
    /// Vrai si le garde-fou vient de baisser la qualité.
    pub downgraded: bool,
}

/// Couches de texture à mélanger, et part de la seconde.
type Blend = (u32, u32, f32);

/// Ce que l'IA affiche en ce moment.
enum Show {
    /// Rien de prêt.
    Nothing,
    /// Flux en direct : images datées, de la plus ancienne à la plus récente.
    Live(Box<Live>),
    /// Boucle : deux banques, l'une affichée pendant que l'autre se remplit.
    Loop {
        shown: Option<u32>,
        since: f64,
        filled: u32,
        asked: u32,
    },
}

#[derive(Default)]
struct Live {
    /// Heure d'écoute et couche de chaque image.
    images: VecDeque<(f64, u32)>,
    /// Heure demandée pour chaque couche.
    asked: [f64; LIVE_LAYERS as usize],
    /// Heure affichée au moment de chaque demande.
    asked_at: [f64; LIVE_LAYERS as usize],
    /// Derniers délais entre une demande et la fin de l'image suivante.
    turnarounds: VecDeque<f64>,
    next: u32,
    /// Écart moyen entre deux images.
    interval: f64,
    /// Retard d'affichage, nul quand l'IA a assez d'avance sur le son.
    lag: f64,
}

struct Ai {
    worker: AiWorker,
    plan: AiPlan,
    show: Show,
    ready: bool,
    /// Une image réduite est demandée au GPU et pas encore arrivée.
    capturing: bool,
    /// Numéro de configuration, joint à chaque capture : écarte celles de la précédente.
    generation: u32,
    /// Nouvelle configuration en attente que l'image stylisée ait disparu.
    next: Option<AiPlan>,
}

pub struct VisualEngine {
    renderer: Renderer,
    manager: QualityManager,
    calibration: Calibration,
    profiler: HardwareProfiler,
    timeline: Timeline,
    ai: Option<Ai>,
    /// Threads d'IA en train de s'arrêter, gardés pour ne pas les attendre pendant le rendu.
    retired: Vec<AiWorker>,
    ai_amount: f32,
    last: Instant,
    inferences: u32,
    gpu_ms: f32,
    /// Palier imposé pendant un benchmark : le garde-fou n'agit pas.
    pinned: bool,
}

impl VisualEngine {
    /// Calibre au besoin (bloquant), puis prépare le palier choisi. `format` : celui de la cible.
    pub fn new(
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        profiler: HardwareProfiler,
    ) -> Result<Self, GpuError> {
        let (calibration, warm) = profiler.calibrate(gpu, false)?;
        Ok(Self::build(gpu, format, profiler, calibration, warm))
    }

    /// Palier de `calibration`, sans garde-fou.
    pub(crate) fn pinned(
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        profiler: HardwareProfiler,
        calibration: Calibration,
    ) -> Self {
        Self {
            pinned: true,
            ..Self::build(gpu, format, profiler, calibration, None)
        }
    }

    fn build(
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        profiler: HardwareProfiler,
        calibration: Calibration,
        warm: WarmStylizer,
    ) -> Self {
        let mut e = Self {
            renderer: Renderer::new(gpu, format),
            manager: QualityManager::new(calibration.quality),
            calibration,
            profiler,
            timeline: Timeline::default(),
            last: Instant::now(),
            ai: None,
            retired: Vec::new(),
            ai_amount: 0.0,
            inferences: 0,
            gpu_ms: 0.0,
            pinned: false,
        };
        e.start(gpu, warm);
        e
    }

    /// Bouton « Tester cet ordinateur ». Bloque le rendu une dizaine de secondes ; le son continue.
    pub fn benchmark(&mut self, gpu: &Gpu, screen_hz: f32) -> Result<&Report, GpuError> {
        self.ai = None;
        self.retired.clear();
        self.ai_amount = 0.0;
        let report = benchmark::run(gpu, &self.profiler, &self.calibration, screen_hz)?;
        self.calibration.report = Some(report.clone());
        self.profiler.remember(&self.calibration);
        self.manager.forget_history();
        self.start(gpu, None);
        self.last = Instant::now();
        Ok(self.calibration.report.insert(report))
    }

    /// Temps dont l'IA a besoin pour qu'une image soit prête à l'heure, en secondes (95e centile).
    pub(crate) fn ai_turnaround(&self) -> Option<f64> {
        let Some(Ai {
            show: Show::Live(l),
            ..
        }) = &self.ai
        else {
            return None;
        };
        let v: Vec<f32> = l.turnarounds.iter().map(|t| *t as f32).collect();
        (!v.is_empty()).then(|| percentile(v, 0.95) as f64)
    }

    pub(crate) fn forget_turnaround(&mut self) {
        if let Some(Ai {
            show: Show::Live(l),
            ..
        }) = &mut self.ai
        {
            l.turnarounds.clear();
        }
    }

    /// Bouton « Recalibrer ». Bloque le thread de rendu le temps des mesures ; le son continue.
    pub fn recalibrate(&mut self, gpu: &Gpu) -> Result<&Calibration, GpuError> {
        // Libérer d'abord l'IA en cours, en l'attendant : elle fausserait les mesures.
        self.ai = None;
        self.retired.clear();
        let (c, warm) = self.profiler.calibrate(gpu, true)?;
        self.manager.set(c.quality);
        self.calibration = c;
        self.ai_amount = 0.0;
        self.start(gpu, warm);
        self.last = Instant::now();
        Ok(&self.calibration)
    }

    pub fn calibration(&self) -> &Calibration {
        &self.calibration
    }

    pub fn quality(&self) -> Quality {
        self.manager.quality()
    }

    /// Images stylisées reçues depuis le démarrage.
    pub fn inferences(&self) -> u32 {
        self.inferences
    }

    /// Impose un palier, avec le même fondu qu'une rétrogradation.
    pub fn set_quality(&mut self, gpu: &Gpu, q: Quality) {
        self.manager.set(q);
        self.apply(gpu, q);
    }

    fn start(&mut self, gpu: &Gpu, warm: WarmStylizer) {
        let q = self.quality();
        self.renderer.set_height(q.height);
        let Some(plan) = q.profile.ai() else { return };
        let target = self.calibration.ai_target();
        match AiWorker::spawn(self.profiler.paths().clone(), target, warm) {
            Ok(worker) => {
                let mut ai = Ai {
                    worker,
                    plan,
                    show: Show::Nothing,
                    ready: false,
                    capturing: false,
                    generation: 0,
                    next: None,
                };
                ai.configure(gpu, &mut self.renderer, plan);
                self.ai = Some(ai);
            }
            Err(e) => self.lose_ai(&format!("thread d'IA : {e}")),
        }
    }

    fn apply(&mut self, gpu: &Gpu, q: Quality) {
        self.renderer.set_height(q.height);
        match (&mut self.ai, q.profile.ai()) {
            (Some(ai), Some(plan)) => ai.next = Some(plan),
            (None, Some(_)) => self.start(gpu, None),
            // Le modèle est libéré par `frame`, une fois le fondu terminé.
            (_, None) => {}
        }
    }

    fn retire_ai(&mut self) {
        self.retired.retain(|w| !w.finished());
        self.retired.extend(self.ai.take().map(|mut a| {
            a.worker.retire();
            a.worker
        }));
    }

    /// L'IA est inutilisable : continuer avec les shaders.
    fn lose_ai(&mut self, why: &str) {
        eprintln!("dj-visual, IA désactivée : {why}");
        self.calibration.note = Some(why.to_owned());
        self.retire_ai();
        self.manager.set(Quality {
            profile: Profile::PureShaders,
            ..self.quality()
        });
    }

    /// Ajoute une mesure, datée dans la même horloge que l'instant passé à [`Self::frame`].
    pub fn listen(&mut self, f: AudioFeatures) {
        self.timeline.push(f);
    }

    /// Dessine dans `target` l'image de l'instant `at` : l'heure à laquelle elle sera visible.
    pub fn frame(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        target_size: (u32, u32),
        at: f64,
    ) -> Result<FrameReport, GpuError> {
        if gpu.failed() {
            return Err(GpuError::Lost);
        }
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        let dt = self.last.elapsed().as_secs_f32().min(0.1);
        self.last = Instant::now();
        self.timeline.forget_before(at);

        // Le garde-fou retient le pire de deux mesures : le coût de nos shaders, et le retard du GPU
        // quand autre chose l'occupe. L'intervalle entre images, lui, ne dirait rien : il suit la
        // synchro verticale, lente sur un projecteur à 30 Hz.
        while let Some(ms) = self.renderer.take_gpu_ms() {
            self.gpu_ms = ms;
        }
        let new_quality = self
            .manager
            .observe(
                self.gpu_ms.max(self.renderer.backlog_ms()),
                self.renderer.rendered_height(),
            )
            .filter(|_| !self.pinned);
        if let Some(q) = new_quality {
            self.apply(gpu, q);
        }

        let moment = self.timeline.at(at);
        let (blend, capture) = self.drive_ai(gpu, at, dt);
        let (layer_a, layer_b, ai_mix) = blend.unwrap_or((0, 1, 0.0));
        let globals = Globals {
            // Départ et arrivée doux.
            ai_amount: self.ai_amount * self.ai_amount * (3.0 - 2.0 * self.ai_amount) * 0.85,
            ai_mix,
            layer_a,
            layer_b,
            ..scene(&moment)
        };
        self.renderer.draw(
            gpu,
            Draw {
                target,
                target_size,
                globals,
                capture,
            },
        );
        let ai_lag = match &self.ai {
            Some(Ai {
                show: Show::Live(l),
                ..
            }) => l.lag as f32,
            _ => 0.0,
        };
        Ok(FrameReport {
            quality: self.quality(),
            rendered: self.renderer.rendered_height(),
            average_ms: self.manager.average_ms(),
            ai_amount: self.ai_amount,
            ai_lag,
            kick_at: moment.kick_at,
            downgraded: new_quality.is_some(),
        })
    }

    /// Reçoit les images stylisées, choisit celles à afficher et la prochaine à demander.
    fn drive_ai(&mut self, gpu: &Gpu, at: f64, dt: f32) -> (Option<Blend>, Option<(u32, Globals)>) {
        let wanted = self.quality().profile.ai();
        let mut failure = None;
        let Some(ai) = &mut self.ai else {
            self.ai_amount = 0.0;
            return (None, None);
        };
        while let Some(e) = ai.worker.try_event() {
            match e {
                AiEvent::Ready(_) => ai.ready = true,
                AiEvent::Frame { tag, rgba, .. } => {
                    self.renderer.upload_ai(gpu, tag, &rgba);
                    ai.worker.recycle(rgba);
                    ai.received(tag, at);
                    self.inferences += 1;
                }
                AiEvent::Failed(e) => failure = Some(e.to_string()),
            }
        }
        if let Some(why) = failure {
            self.lose_ai(&why);
            self.ai_amount = 0.0;
            return (None, None);
        }

        let leaving = ai.next.is_some() || wanted.is_none();
        let swap = ai.loop_due(at);
        let visible = ai.has_picture() && !leaving && !swap;
        let step = dt / FADE_S;
        self.ai_amount = (self.ai_amount + if visible { step } else { -step }).clamp(0.0, 1.0);
        if self.ai_amount == 0.0 {
            // Invisible : seul moment où changer de modèle, de textures ou de boucle.
            if wanted.is_none() {
                self.retire_ai();
                return (None, None);
            }
            if let Some(plan) = ai.next.take() {
                ai.configure(gpu, &mut self.renderer, plan);
            } else if swap {
                ai.swap_loop(at);
            }
        }
        let blend = ai.blend(at, loop_beat(&self.timeline.at(at).features));

        // Une seule image en vol : l'IA travaille toujours sur la plus récente.
        if ai.ready && !leaving {
            let (worker, generation) = (&mut ai.worker, ai.generation);
            let arrived = self.renderer.take_capture(|rgba, tag| {
                let current = tag >> 8 == generation;
                if current {
                    worker.submit(tag & 0xff, rgba);
                }
                current
            });
            if arrived == Some(true) {
                ai.capturing = false;
            }
        }
        let free = !ai.capturing && ai.worker.idle() && self.renderer.can_capture();
        if !ai.ready || leaving || !free {
            return (blend, None);
        }
        // Le son est retardé : l'IA peut préparer l'image d'un instant qu'on n'a pas encore entendu.
        let known = self.timeline.end().unwrap_or(at);
        let lead = (known - at - LEAD_MARGIN_S).clamp(0.0, MAX_LEAD_S);
        let future = self.timeline.at(at + lead);
        let capture = ai
            .next_layer(at + lead, at, loop_beat(&future.features))
            .map(|layer| (ai.generation << 8 | layer, scene(&future)));
        ai.capturing |= capture.is_some();
        (blend, capture)
    }
}

/// Paramètres de la scène à un instant : ils ne dépendent de rien d'autre.
fn scene(m: &Moment) -> Globals {
    let f = &m.features;
    Globals {
        time: m.motion as f32,
        beat: f.beat.rem_euclid(64.0) as f32,
        bass: f.bass,
        mid: f.mid,
        treble: f.treble,
        level: f.level,
        kick: m.kick,
        spectrum: f.spectrum,
        ..Default::default()
    }
}

fn loop_beat(f: &AudioFeatures) -> f64 {
    if f.bpm > 0.0 {
        f.beat
    } else {
        f.time * FREE_BPM / 60.0
    }
}

impl Live {
    fn received(&mut self, layer: u32, now: f64) {
        let t = self.asked[layer as usize % self.asked.len()];
        // Retard de salle réduit entre-temps : les images prévues plus tard ne servent plus.
        while self.images.back().is_some_and(|(last, _)| *last >= t) {
            self.images.pop_back();
        }
        if let Some((last, _)) = self.images.back() {
            let gap = (t - last).clamp(0.01, 1.0);
            self.interval += (gap - self.interval) * if self.interval == 0.0 { 1.0 } else { 0.2 };
        }
        self.images.push_back((t, layer));
        if self.turnarounds.len() == TURNAROUNDS {
            self.turnarounds.pop_front();
        }
        let asked_at = self.asked_at[layer as usize % self.asked_at.len()];
        self.turnarounds.push_back(now - asked_at + self.interval);
        // La suivante arrivera dans un intervalle : il faut de quoi tenir jusque-là.
        let need = (now - t + self.interval).max(0.0);
        self.lag += (need - self.lag) * if need > self.lag { 0.5 } else { 0.05 };
        if self.lag < 1e-3 {
            self.lag = 0.0;
        }
    }

    fn next_layer(&mut self, t: f64, now: f64) -> Option<u32> {
        // Garder les couches affichées et celles qui attendent leur tour.
        if self.images.len() as u32 >= LIVE_LAYERS - 2 {
            return None;
        }
        let layer = self.next;
        self.next = (self.next + 1) % LIVE_LAYERS;
        self.asked[layer as usize] = t;
        self.asked_at[layer as usize] = now;
        Some(layer)
    }

    fn blend(&mut self, now: f64) -> Option<Blend> {
        let t = now - self.lag;
        while self.images.len() > 2 && self.images[1].0 <= t {
            self.images.pop_front();
        }
        let (a, b) = (*self.images.front()?, *self.images.get(1)?);
        let mix = ((t - a.0) / (b.0 - a.0).max(1e-6)).clamp(0.0, 1.0);
        Some((a.1, b.1, mix as f32))
    }
}

impl Ai {
    fn configure(&mut self, gpu: &Gpu, renderer: &mut Renderer, plan: AiPlan) {
        let layers = if plan.looped {
            2 * LOOP_FRAMES
        } else {
            LIVE_LAYERS
        };
        renderer.configure_ai(gpu, plan.size, layers);
        self.show = if plan.looped {
            Show::Loop {
                shown: None,
                since: 0.0,
                filled: 0,
                asked: 0,
            }
        } else {
            Show::Live(Box::default())
        };
        self.plan = plan;
        self.ready = false;
        self.capturing = false;
        self.generation = (self.generation + 1) & 0xff_ffff;
        self.worker.configure(plan.size, plan.min_interval);
    }

    fn received(&mut self, layer: u32, now: f64) {
        match &mut self.show {
            Show::Nothing => {}
            Show::Live(l) => l.received(layer, now),
            Show::Loop { filled, .. } => *filled |= 1 << (layer % LOOP_FRAMES),
        }
    }

    fn has_picture(&self) -> bool {
        match &self.show {
            Show::Nothing => false,
            Show::Live(l) => l.images.len() >= 2,
            Show::Loop { shown, .. } => shown.is_some(),
        }
    }

    /// Vrai si la boucle suivante est prête et que l'actuelle, s'il y en a une, a assez duré.
    fn loop_due(&self, now: f64) -> bool {
        matches!(self.show, Show::Loop { shown, since, filled, .. }
            if filled == (1 << LOOP_FRAMES) - 1 && (shown.is_none() || now - since > LOOP_HOLD_S))
    }

    fn swap_loop(&mut self, now: f64) {
        if let Show::Loop {
            shown,
            since,
            filled,
            asked,
        } = &mut self.show
        {
            *shown = Some(shown.map_or(0, |b| 1 - b));
            *since = now;
            (*filled, *asked) = (0, 0);
        }
    }

    /// Couche où ranger l'image de l'instant `t`, ou `None` s'il n'y a rien à demander.
    fn next_layer(&mut self, t: f64, now: f64, beat: f64) -> Option<u32> {
        match &mut self.show {
            Show::Nothing => None,
            Show::Live(l) => l.next_layer(t, now),
            Show::Loop { shown, asked, .. } => {
                let slot = loop_position(beat).floor() as u32 % LOOP_FRAMES;
                // Chaque image est prise à son moment de la mesure : la boucle tombe sur les temps.
                if *asked & (1 << slot) != 0 {
                    return None;
                }
                *asked |= 1 << slot;
                Some(shown.map_or(0, |b| 1 - b) * LOOP_FRAMES + slot)
            }
        }
    }

    fn blend(&mut self, now: f64, beat: f64) -> Option<Blend> {
        match &mut self.show {
            Show::Nothing => None,
            Show::Live(l) => l.blend(now),
            Show::Loop { shown, .. } => {
                let (bank, p) = ((*shown)? * LOOP_FRAMES, loop_position(beat));
                let i = p.floor() as u32 % LOOP_FRAMES;
                Some((bank + i, bank + (i + 1) % LOOP_FRAMES, p.fract() as f32))
            }
        }
    }
}

fn loop_position(beat: f64) -> f64 {
    beat.rem_euclid(LOOP_BEATS) / LOOP_BEATS * LOOP_FRAMES as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L'IA rend une image tous les 40 ms, `delay` après la demande, pour l'instant `lead` plus
    /// tard. Renvoie le retard final et l'erreur entre l'instant affiché et l'instant voulu.
    fn simulate(lead: f64, delay: f64) -> (f64, f64) {
        let mut l = Live::default();
        let mut waiting: Option<(f64, u32)> = None;
        let mut error = 0.0f64;
        for i in 0..2000 {
            let now = i as f64 * 0.005;
            if waiting.is_some_and(|(due, _)| now >= due) {
                l.received(waiting.take().map_or(0, |w| w.1), now);
            }
            if waiting.is_none() && i % 8 == 0 {
                waiting = l.next_layer(now + lead, now).map(|k| (now + delay, k));
            }
            if let (true, Some((a, b, mix))) = (i > 1000, l.blend(now)) {
                let t = |k: u32| l.asked[k as usize];
                error = error.max((t(a) + (t(b) - t(a)) * mix as f64 - now).abs());
            }
        }
        (l.lag, error)
    }

    #[test]
    fn ai_pictures_match_the_sound_when_there_is_enough_lead() {
        let (lag, error) = simulate(0.3, 0.06);
        assert!(lag == 0.0 && error < 1e-6, "retard {lag}, erreur {error}");
        let (lag, error) = simulate(0.0, 0.06);
        assert!(
            (0.06..0.2).contains(&lag),
            "sans avance, retard assumé : {lag}"
        );
        assert!(error < 0.2, "erreur {error}");
    }
}
