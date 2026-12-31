//! Du son vers les visuels, sans que les visuels puissent retenir le son.
//!
//! ```text
//! thread audio ──file SPSC (jette si pleine)──▶ analyse ──tube──▶ processus des visuels
//! ```
//!
//! Le thread audio ne fait que copier des échantillons. FFT et détection vivent sur un thread
//! ordinaire : même bloqué, il ne peut que perdre des trames.
//!
//! Chaque mesure porte l'heure à laquelle ce son sera **entendu** : latence de la carte son et
//! retard de salle compris. C'est ce qui permet d'afficher la bonne image au bon moment.

use crate::external::{External, InputState, LAG_S, OpenSource};
use crate::latency::{LatencyProbe, OpenMonitor};
use bytemuck::{Pod, Zeroable};
use dj_core::dsp::crossfade_gains;
use dj_core::{DeckId, DeckParam, MasterTap, OutputMode, ParamId, PlaybackMark, Shared};
use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex32};
use std::sync::Arc;

/// Bandes du spectre compressé, espacées logarithmiquement.
pub const SPECTRUM_BANDS: usize = 32;
const FFT_SIZE: usize = 2048;
pub const HOP: usize = 512;

/// Métriques lues par le rendu. Énergies normalisées entre 0 et 1 par un gain automatique.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct AudioFeatures {
    /// Heure à laquelle ce son est entendu, en secondes.
    pub time: f64,
    /// Position en temps musicaux (partie entière = temps, fraction = phase). 0 sans grille.
    pub beat: f64,
    /// 0 si aucun deck audible n'a de grille.
    pub bpm: f32,
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub level: f32,
    /// Compteur de kicks. Un compteur plutôt qu'un drapeau : le rendu n'en manque aucun, même s'il
    /// saute des images.
    pub kicks: u32,
    pub spectrum: [f32; SPECTRUM_BANDS],
}

impl Default for AudioFeatures {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// Normalise une énergie par son maximum récent, pour réagir pareil à un titre fort ou faible.
#[derive(Clone, Copy, Debug)]
struct AutoGain(f32);

impl AutoGain {
    fn apply(&mut self, x: f32) -> f32 {
        // Retombée de moitié en 5 s environ. Le plancher évite d'amplifier un silence.
        self.0 = (self.0 * 0.9985).max(x).max(1e-3);
        x / self.0
    }
}

/// Analyse par blocs. Aucune dépendance au temps réel : testable hors ligne.
pub struct Analyzer {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    history: Vec<f32>,
    pending: Vec<f32>,
    time: Vec<f32>,
    freq: Vec<Complex32>,
    scratch: Vec<Complex32>,
    sample_rate: f32,
    gains: [AutoGain; 4],
    band_gain: AutoGain,
    /// Deux passe-bas du second ordre, dont la différence isole la bande des kicks.
    filters: [[f32; 2]; 2],
    last_power: f32,
    recent: [f32; 5],
    kick_avg: f32,
    since_kick: f32,
    f: AudioFeatures,
}

impl Analyzer {
    pub fn new(sample_rate: u32) -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        Self {
            window: (0..FFT_SIZE)
                .map(|i| {
                    let x = i as f32 / FFT_SIZE as f32;
                    0.5 - 0.5 * (std::f32::consts::TAU * x).cos()
                })
                .collect(),
            history: vec![0.0; FFT_SIZE],
            pending: Vec::with_capacity(HOP),
            time: fft.make_input_vec(),
            freq: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            fft,
            sample_rate: sample_rate.max(1) as f32,
            gains: [AutoGain(1e-3); 4],
            band_gain: AutoGain(1e-3),
            filters: [[0.0; 2]; 2],
            last_power: 0.0,
            recent: [0.0; 5],
            kick_avg: 0.0,
            since_kick: 1.0,
            f: AudioFeatures::default(),
        }
    }

    pub fn features(&self) -> &AudioFeatures {
        &self.f
    }

    /// Appelle `on_hop` après chaque bloc complet, avec les mesures et le nombre d'échantillons de
    /// `samples` consommés.
    pub fn push(&mut self, samples: &[f32], mut on_hop: impl FnMut(&AudioFeatures, usize)) {
        for (i, &s) in samples.iter().enumerate() {
            self.pending.push(if s.is_finite() { s } else { 0.0 });
            if self.pending.len() == HOP {
                self.hop();
                self.pending.clear();
                on_hop(&self.f, i + 1);
            }
        }
    }

    fn hop(&mut self) {
        self.detect_kick();
        self.history.copy_within(HOP.., 0);
        self.history[FFT_SIZE - HOP..].copy_from_slice(&self.pending);
        for ((t, h), w) in self.time.iter_mut().zip(&self.history).zip(&self.window) {
            *t = h * w;
        }
        // N'échoue que si les tailles diffèrent, ce que le constructeur exclut.
        if self
            .fft
            .process_with_scratch(&mut self.time, &mut self.freq, &mut self.scratch)
            .is_err()
        {
            return;
        }
        let bin = self.sample_rate / FFT_SIZE as f32;
        let rms = |lo: f32, hi: f32| {
            let a = ((lo / bin) as usize).clamp(1, self.freq.len() - 1);
            let b = ((hi / bin).ceil() as usize).clamp(a + 1, self.freq.len());
            // 4/N : amplitude d'une sinusoïde après fenêtre de Hann.
            let p: f32 = self.freq[a..b].iter().map(|c| c.norm_sqr()).sum();
            p.sqrt() * 4.0 / FFT_SIZE as f32
        };
        let level = (self.pending.iter().map(|s| s * s).sum::<f32>() / HOP as f32).sqrt();
        let raw = [
            rms(30.0, 160.0),
            rms(160.0, 2500.0),
            rms(2500.0, 16000.0),
            level,
        ];
        let mut bands = [0.0; SPECTRUM_BANDS];
        for (i, b) in bands.iter_mut().enumerate() {
            let edge = |k: usize| 40.0 * 400f32.powf(k as f32 / SPECTRUM_BANDS as f32);
            // Racine : compresse la dynamique. Pente : compense la chute naturelle des aigus.
            *b = rms(edge(i), edge(i + 1)).sqrt() * (1.0 + i as f32 * 0.05);
        }
        let peak = bands.iter().copied().fold(0.0, f32::max);
        let norm = self.band_gain.apply(peak) / peak.max(1e-6);
        // Montée immédiate, descente douce : lisible à l'œil.
        let follow = |v: &mut f32, x: f32| *v = if x > *v { x } else { *v + (x - *v) * 0.18 };
        let f = &mut self.f;
        for (v, (g, x)) in [&mut f.bass, &mut f.mid, &mut f.treble, &mut f.level]
            .into_iter()
            .zip(self.gains.iter_mut().zip(raw))
        {
            follow(v, g.apply(x));
        }
        for (v, b) in f.spectrum.iter_mut().zip(bands) {
            follow(v, b * norm);
        }
    }

    /// Saut d'énergie entre 120 et 500 Hz, où se trouve l'attaque d'un kick. Plus bas, une basse
    /// tenue la masque. Dans le domaine temporel : plus rapide que la FFT, dont la fenêtre étale
    /// une attaque sur 40 ms. Un tom ou une caisse claire grave compte aussi.
    fn detect_kick(&mut self) {
        let k =
            [120.0, 500.0].map(|hz| 1.0 - (-std::f32::consts::TAU * hz / self.sample_rate).exp());
        let mut power = 0.0;
        for &s in &self.pending {
            for ([a, b], k) in self.filters.iter_mut().zip(k) {
                *a += (s - *a) * k;
                *b += (*a - *b) * k;
            }
            power += (self.filters[1][1] - self.filters[0][1]).powi(2);
        }
        // Deux blocs à la fois : un seul est plus court qu'une période de basse et ondule trop.
        let e = ((power + self.last_power) / HOP as f32).sqrt();
        self.last_power = power;
        self.since_kick += HOP as f32 / self.sample_rate;
        // Comparer au creux récent : une attaque s'étale souvent sur plusieurs blocs.
        let floor = self.recent.iter().copied().fold(f32::MAX, f32::min);
        let rising = e > floor * 1.5 && e > self.kick_avg * 1.3 && e > 0.01;
        if rising && self.since_kick > 0.18 {
            self.f.kicks = self.f.kicks.wrapping_add(1);
            self.since_kick = 0.0;
        }
        self.recent.rotate_left(1);
        self.recent[4] = e;
        self.kick_avg += (e - self.kick_avg) * 0.03;
    }
}

/// Deck le plus audible parmi ceux qui jouent avec une grille. Sa position et son tempo donnent la
/// phase : plus sûr que de redétecter le BPM dans un mix de deux morceaux.
fn leading_deck(shared: &Shared, beats: &[f64; 2]) -> Option<DeckId> {
    let p = &shared.params;
    let xf = crossfade_gains(p.get(ParamId::Crossfader), p.curve());
    let gain = |d: DeckId| p.deck(d, DeckParam::Volume).powi(2) * xf[d.index()];
    DeckId::ALL
        .into_iter()
        .filter(|d| beats[d.index()].is_finite() && shared.deck(*d).playing())
        .max_by(|a, b| gain(*a).total_cmp(&gain(*b)))
}

/// Écart au-delà duquel l'horloge de sortie a sauté (autre carte son, coupure) et non dérivé.
const CLOCK_JUMP_S: f64 = 0.03;

/// Analyse en continu du mix d'un moteur, avec datation.
pub struct Analysis {
    tap: MasterTap,
    shared: Arc<Shared>,
    analyzer: Analyzer,
    rate: u32,
    buf: Vec<f32>,
    /// Numéro, côté moteur, de la prochaine trame à lire.
    cursor: u64,
    mark: Option<PlaybackMark>,
    /// Heure de sortie de la trame 0, lissée : les callbacks arrivent avec de la gigue.
    origin: Option<f64>,
    jumps: u32,
    probe: LatencyProbe,
    /// Écoutée à la place du moteur.
    external: Option<External>,
}

impl Analysis {
    /// `monitor` : de quoi mesurer la latence réelle de la sortie, si le système le permet.
    pub fn new(tap: MasterTap, shared: Arc<Shared>, monitor: Option<OpenMonitor>) -> Self {
        let rate = shared.sample_rate();
        Self {
            tap,
            analyzer: Analyzer::new(rate),
            rate,
            shared,
            buf: Vec::with_capacity(1 << 15),
            cursor: 0,
            mark: None,
            origin: None,
            jumps: 0,
            probe: LatencyProbe::new(monitor),
            external: None,
        }
    }

    /// Latence mesurée en plus de celle annoncée, en secondes.
    pub fn extra_latency(&self) -> Option<f64> {
        self.probe.result().filter(|_| self.external.is_none())
    }

    /// Écoute une autre source que le moteur, ou de nouveau le moteur avec `None`.
    pub fn set_source(&mut self, source: Option<OpenSource>) {
        self.external = source.map(External::new);
        self.analyzer.pending.clear();
        (self.origin, self.mark, self.jumps) = (None, None, 0);
        self.probe.restart();
    }

    /// État de la source externe, s'il y en a une.
    pub fn input(&self) -> Option<&InputState> {
        self.external.as_ref().map(External::state)
    }

    /// Retard des mesures sur le son entendu, en secondes.
    pub fn lag(&self) -> f64 {
        self.external.as_ref().map_or(0.0, |_| LAG_S)
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Suit un nouveau moteur, qui publie au même endroit que l'ancien.
    pub fn set_tap(&mut self, tap: MasterTap) {
        self.cursor = tap.start();
        self.tap = tap;
        self.analyzer.pending.clear();
        (self.origin, self.mark, self.jumps) = (None, None, 0);
        self.probe.restart();
    }

    /// Rend la prise audio, pour une prochaine utilisation.
    pub fn into_tap(self) -> MasterTap {
        self.tap
    }

    /// Analyse le son arrivé depuis le dernier appel. À appeler plusieurs fois par bloc audio.
    pub fn poll(&mut self, mut out: impl FnMut(&AudioFeatures)) {
        if let Some(x) = &mut self.external {
            return x.poll(self.shared.clock.now(), out);
        }
        if self.shared.sample_rate() != self.rate {
            self.rate = self.shared.sample_rate();
            let f = self.analyzer.f;
            self.analyzer = Analyzer {
                f,
                ..Analyzer::new(self.rate)
            };
            (self.origin, self.mark) = (None, None);
        }
        // Lire le repère avant la file : toutes les trames qui le précèdent y sont déjà passées.
        let mark = self.shared.clock.mark();
        self.buf.clear();
        self.tap.read_into(&mut self.buf);
        let Some(mark) = mark else { return };
        self.follow_clock(mark);
        let first = self.cursor;
        self.cursor += self.buf.len() as u64;
        if self.cursor < mark.frame {
            // La file a débordé (ou l'analyse vient de démarrer) : ce son est trop vieux.
            self.cursor = mark.frame;
            self.analyzer.pending.clear();
            return;
        }
        let Some(origin) = self.origin else { return };
        let sr = self.rate.max(1) as f64;
        let delay = self.shared.master_delay() as f64;
        let split = self.shared.params.output_mode() == OutputMode::SplitCue;
        self.probe
            .poll(&self.buf, first, origin, self.rate, delay, split);
        let delay = delay + self.extra_latency().unwrap_or(0.0);
        let clock = self.shared.beats().and_then(|(frame, beats)| {
            let d = leading_deck(&self.shared, &beats)?;
            Some((frame as f64, beats[d.index()], self.shared.deck(d).bpm()))
        });
        self.analyzer.push(&self.buf, |f, used| {
            // Début du bloc : là où se trouve en moyenne l'attaque qui vient d'être détectée.
            let frame = (first + used as u64) as f64 - HOP as f64;
            let (beat, bpm) = clock.map_or((0.0, 0.0), |(at, beat, bpm)| {
                (beat + (frame - at) / sr * bpm as f64 / 60.0, bpm)
            });
            out(&AudioFeatures {
                time: origin + frame / sr + delay,
                beat,
                bpm,
                ..*f
            });
        });
    }

    fn follow_clock(&mut self, mark: PlaybackMark) {
        if self.mark == Some(mark) {
            return;
        }
        self.mark = Some(mark);
        let seen = mark.heard - mark.frame as f64 / self.rate.max(1) as f64;
        self.origin = Some(match self.origin {
            Some(o) if (seen - o).abs() < CLOCK_JUMP_S => {
                self.jumps = 0;
                o + (seen - o) * 0.05
            }
            // Un callback isolé très en retard ne prouve rien ; trois de suite, si.
            Some(o) if self.jumps < 2 => {
                self.jumps += 1;
                o
            }
            _ => {
                self.jumps = 0;
                self.probe.restart();
                seen
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn feed(a: &mut Analyzer, secs: f32, f: impl Fn(f32) -> f32) {
        let s: Vec<f32> = (0..(secs * 48_000.0) as usize)
            .map(|i| f(i as f32 / 48_000.0))
            .collect();
        a.push(&s, |_, _| {});
    }

    #[test]
    fn bands_separate_frequencies() {
        for (hz, want) in [(60.0, 0), (800.0, 1), (6000.0, 2)] {
            let mut a = Analyzer::new(48_000);
            // Un court bruit large bande règle les gains, puis la sinusoïde seule.
            feed(&mut a, 0.5, |t| {
                0.3 * [60.0, 800.0, 6000.0]
                    .map(|h| (TAU * h * t).sin())
                    .iter()
                    .sum::<f32>()
            });
            feed(&mut a, 1.0, |t| 0.3 * (TAU * hz * t).sin());
            let f = a.features();
            let v = [f.bass, f.mid, f.treble];
            assert!(v[want] > 0.8, "{hz} Hz : {v:?}");
            assert!(
                (0..3).filter(|i| *i != want).all(|i| v[i] < 0.1),
                "{hz} Hz : {v:?}"
            );
        }
    }

    #[test]
    fn counts_kicks_not_hats_nor_drones() {
        let kick = |t: f32| {
            let p = t % 0.5;
            (TAU * (50.0 * p + 3.0 * (1.0 - (-p * 30.0).exp()))).sin() * (-p * 14.0).exp()
        };
        let noise = |t: f32| ((t * 91_234.5).sin() * 43_758.547).fract();
        let mut a = Analyzer::new(48_000);
        feed(&mut a, 10.0, |t| {
            0.7 * kick(t) + 0.15 * noise(t) * (-(t % 0.25) * 60.0).exp()
        });
        assert!(
            (19..=21).contains(&a.features().kicks),
            "{}",
            a.features().kicks
        );

        // Basse qui s'efface sous chaque kick, comme dans la plupart des morceaux club.
        let mut a = Analyzer::new(48_000);
        feed(&mut a, 20.0, |t| {
            0.6 * kick(t) + 0.22 * (TAU * 55.0 * t).sin() * (t % 0.5) * 2.0
        });
        assert!(
            (39..=41).contains(&a.features().kicks),
            "avec basse : {}",
            a.features().kicks
        );

        for hz in [38.0, 55.0, 82.0] {
            let mut a = Analyzer::new(48_000);
            feed(&mut a, 5.0, |t| 0.5 * (TAU * hz * t).sin());
            assert!(
                a.features().kicks <= 1,
                "note tenue à {hz} Hz : {}",
                a.features().kicks
            );
        }
    }

    #[test]
    fn silence_and_bad_samples_stay_finite() {
        let mut a = Analyzer::new(48_000);
        a.push(&[f32::NAN; 4096], |_, _| {});
        a.push(&[0.0; 48_000], |_, _| {});
        let f = a.features();
        assert!(f.level < 0.01 && f.kicks == 0 && f.spectrum.iter().all(|x| x.is_finite()));
    }

    /// Un kick joué par le vrai moteur doit être daté de l'instant où il sort, retard compris.
    #[test]
    fn kicks_are_dated_when_heard() {
        check_dating(false);
    }

    /// Même exigence quand un successeur remplace un moteur perdu en pleine lecture.
    #[test]
    fn dating_survives_a_replaced_engine() {
        check_dating(true);
    }

    fn check_dating(replace: bool) {
        use dj_core::{BeatGrid, DeckCommand, Engine, TrackBuffer};
        use std::time::{Duration, Instant};
        const SR: u32 = 48_000;
        let (mut e, mut h) = Engine::new(SR, 1);
        h.shared.params.set(ParamId::Crossfader, -1.0);
        h.shared.params.set_master_delay(0.5);
        let mut analysis = Analysis::new(e.attach_tap(), Arc::clone(&h.shared), None);
        let mono: Vec<f32> = (0..SR * 10)
            .map(|i| {
                let p = i as f32 / SR as f32 % 0.5;
                0.7 * (TAU * (50.0 * p + 3.0 * (1.0 - (-p * 30.0).exp()))).sin() * (-p * 12.0).exp()
            })
            .collect();
        let stereo: Vec<f32> = mono.iter().flat_map(|s| [*s, *s]).collect();
        let grid = Some(BeatGrid {
            bpm: 120.0,
            first_beat: 0.0,
            sample_rate: SR,
        });
        let track = TrackBuffer::from_interleaved(1, SR, &stereo);
        for c in [
            DeckCommand::Load(Arc::clone(&track)),
            DeckCommand::SetBeatGrid { track_id: 1, grid },
            DeckCommand::Play,
        ] {
            h.controllers[0].send(DeckId::A, c).expect("commande");
        }
        let (latency, start) = (Duration::from_millis(20), Instant::now());
        let zero = start.duration_since(h.shared.clock.epoch()).as_secs_f64() + 0.02 + 0.5;
        let (mut out, mut dated, mut phases, mut kicks) = (vec![0.0; 960], vec![], vec![], 0);
        for block in 0..900u64 {
            if replace && block == 450 {
                let tracks = [Some((Arc::clone(&track), grid)), None];
                (e, h) = Engine::succeed(&h.shared, 1, tracks);
                analysis.set_tap(e.attach_tap());
            }
            // Gigue de 0 à 1,5 ms, comme un vrai callback.
            let jitter = Duration::from_micros(block * 7919 % 1500);
            e.mark_playback(start + Duration::from_millis(10 * block) + jitter, latency);
            e.process(&mut out, 2);
            analysis.poll(|f| {
                if f.kicks != kicks {
                    kicks = f.kicks;
                    dated.push(f.time - zero);
                }
                if f.time - zero > 1.0 {
                    phases.push((f.beat - (f.time - zero) * 2.0).abs());
                }
            });
        }
        assert!((17..=19).contains(&dated.len()), "{} kicks", dated.len());
        for t in &dated[2..] {
            let error = (t + 0.25).rem_euclid(0.5) - 0.25;
            assert!(
                error.abs() < 0.012,
                "kick daté à {:.1} ms près",
                error * 1e3
            );
        }
        assert!(phases.iter().all(|e| *e < 0.01), "phase fausse");
    }
}
