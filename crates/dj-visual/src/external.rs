//! Son venu d'ailleurs que de Rust-DJ : autre logiciel, platine, table de mixage.
//!
//! Il est déjà audible quand il arrive ici : l'image le suit d'environ [`LAG_S`]. Seul le tempo se prédit.

use crate::audio_bridge::{Analyzer, AudioFeatures, HOP};
use crate::latency::Monitor;
use crate::tempo::Tempo;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Ouvre la source. En cas d'échec, la raison à montrer à l'utilisateur.
pub type OpenSource = Arc<dyn Fn() -> Result<Monitor, String> + Send + Sync>;

/// Retard donné aux mesures : le temps de capter un son, de l'analyser et de l'afficher. Sans lui,
/// l'image d'un instant serait dessinée avant d'en connaître le son, puis corrigée par à-coups.
pub const LAG_S: f64 = 0.06;
const RETRY: Duration = Duration::from_secs(2);
/// Une sortie où rien ne joue ne livre aucun bloc : au-delà, c'est du silence.
const QUIET_S: f64 = 0.15;
/// En dessous, du bruit de fond, qu'il ne faut pas amplifier.
const FLOOR: f32 = 0.003;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum InputState {
    #[default]
    Opening,
    /// Absente ou refusée : nouvel essai toutes les deux secondes.
    Missing(String),
    Silent,
    /// Son présent. `bpm` vaut 0 tant que le tempo n'est pas trouvé.
    Playing {
        bpm: f32,
    },
}

struct Open {
    input: Monitor,
    analyzer: Analyzer,
    /// Heure de la fin du dernier bloc.
    until: f64,
}

pub(crate) struct External {
    source: OpenSource,
    open: Option<Open>,
    next: Instant,
    state: InputState,
    tempo: Tempo,
    kicks: u32,
    /// Crête récente, pour réagir pareil quel que soit le volume de la source.
    peak: f32,
    loud_at: f64,
    mono: Vec<f32>,
}

impl External {
    pub fn new(source: OpenSource) -> Self {
        Self {
            source,
            open: None,
            next: Instant::now(),
            state: InputState::Opening,
            tempo: Tempo::default(),
            kicks: 0,
            peak: 0.0,
            loud_at: f64::NEG_INFINITY,
            mono: Vec::new(),
        }
    }

    pub fn state(&self) -> &InputState {
        &self.state
    }

    /// `now` : heure actuelle dans l'horloge des blocs.
    pub fn poll(&mut self, now: f64, mut out: impl FnMut(&AudioFeatures)) {
        if self.open.is_none() {
            if Instant::now() < self.next {
                return;
            }
            self.next = Instant::now() + RETRY;
            match (self.source)() {
                Ok(input) => {
                    let analyzer = Analyzer::new(input.sample_rate);
                    self.kicks = 0;
                    self.open = Some(Open {
                        input,
                        analyzer,
                        until: now,
                    });
                }
                Err(e) => {
                    self.state = InputState::Missing(e);
                    return;
                }
            }
        }
        while let Some(block) = self
            .open
            .as_ref()
            .and_then(|o| o.input.blocks.try_recv().ok())
        {
            let (at, frames) = block;
            if frames.is_empty() {
                self.open = None;
                self.state = InputState::Missing("appareil débranché".into());
                return;
            }
            self.mono.clear();
            self.mono.extend(
                frames.iter().map(|[l, r]| (l + r) * 0.5).map(
                    |s| {
                        if s.is_finite() { s } else { 0.0 }
                    },
                ),
            );
            self.analyze(at, &mut out);
        }
        let Some(o) = &self.open else { return };
        if now - o.until > QUIET_S {
            // Des mesures de silence : l'image continue de vivre et reprendra sans saut.
            let missing = (now - o.until).min(1.0);
            self.mono.clear();
            let n = (missing * o.input.sample_rate as f64) as usize;
            self.mono.resize(n, 0.0);
            self.analyze(now - missing, &mut out);
        }
        self.state = if now - self.loud_at < 1.0 {
            InputState::Playing {
                bpm: self.tempo.bpm() as f32,
            }
        } else {
            InputState::Silent
        };
    }

    /// Analyse `mono`, dont le premier échantillon date de `at`.
    fn analyze(&mut self, at: f64, out: &mut impl FnMut(&AudioFeatures)) {
        let Some(o) = &mut self.open else { return };
        let sr = o.input.sample_rate.max(1) as f64;
        let secs = self.mono.len() as f64 / sr;
        o.until = at + secs;
        let peak = self.mono.iter().fold(0.0, |m: f32, s| m.max(s.abs()));
        // Retombée de moitié en 10 s.
        self.peak = (self.peak * 0.5f32.powf(secs as f32 / 10.0)).max(peak);
        if peak > FLOOR {
            self.loud_at = at;
        }
        let gain = 0.7 / self.peak.max(FLOOR);
        self.mono.iter_mut().for_each(|s| *s *= gain);
        let (tempo, kicks) = (&mut self.tempo, &mut self.kicks);
        o.analyzer.push(&self.mono, |f, used| {
            // Début du bloc : là où se trouve en moyenne l'attaque qui vient d'être détectée.
            let heard = at + (used as f64 - HOP as f64) / sr;
            if f.kicks != *kicks {
                *kicks = f.kicks;
                tempo.kick(heard);
            }
            let time = heard + LAG_S;
            // Le temps musical, lui, est celui de l'instant affiché : il se prédit.
            out(&AudioFeatures {
                time,
                beat: tempo.beat(time),
                bpm: tempo.bpm() as f32,
                ..*f
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{Sender, bounded};
    use std::f32::consts::TAU;
    use std::sync::Mutex;

    const SR: u32 = 44_100;
    type Block = (f64, Vec<[f32; 2]>);

    fn kick(t: f64) -> f32 {
        let p = (t % 0.5) as f32;
        (TAU * (50.0 * p + 3.0 * (1.0 - (-p * 30.0).exp()))).sin() * (-p * 12.0).exp()
    }

    /// Une source dont l'essai garde l'autre bout.
    fn source() -> (External, Arc<Mutex<Option<Sender<Block>>>>) {
        let tx = Arc::new(Mutex::new(None));
        let end = Arc::clone(&tx);
        let open: OpenSource = Arc::new(move || {
            let (tx, blocks) = bounded(8);
            *end.lock().unwrap() = Some(tx);
            Ok(Monitor {
                sample_rate: SR,
                blocks,
                keep: Box::new(()),
            })
        });
        (External::new(open), tx)
    }

    #[test]
    fn follows_a_quiet_source_through_silence_and_unplugging() {
        let (mut x, tx) = source();
        x.poll(0.0, |_| {});
        assert_eq!(x.state(), &InputState::Silent);
        let send = |b: Block| tx.lock().unwrap().as_ref().unwrap().send(b).unwrap();
        let (mut kicks, mut dates, mut phases, mut last) = (0, vec![], vec![], f64::NEG_INFINITY);
        // 12 s très faibles, en blocs de 10 ms livrés une fois joués.
        for n in 0..1200 {
            let at = n as f64 * 0.01;
            let frame = |i| [0.01 * kick(at + i as f64 / SR as f64); 2];
            send((at, (0..SR as usize / 100).map(frame).collect()));
            x.poll(at + 0.01, |f| {
                assert!(f.time > last, "mesures dans le désordre");
                last = f.time;
                if f.kicks != kicks {
                    kicks = f.kicks;
                    dates.push(f.time - LAG_S);
                }
                if f.time > 8.0 {
                    phases.push((f.beat - f.time * 2.0 + 0.5).rem_euclid(1.0) - 0.5);
                }
            });
        }
        assert!((23..=25).contains(&dates.len()), "{} kicks", dates.len());
        for t in &dates[1..] {
            assert!(
                ((t + 0.25).rem_euclid(0.5) - 0.25).abs() < 0.02,
                "kick à {t}"
            );
        }
        assert!(phases.iter().all(|p| p.abs() < 0.06), "temps mal prédits");
        let InputState::Playing { bpm } = x.state() else {
            panic!("{:?}", x.state());
        };
        assert!((bpm - 120.0).abs() < 0.6, "{bpm} BPM");

        // Plus rien n'arrive : des mesures de silence, sans trou.
        let (mut n, mut level) = (0, 1.0);
        for i in 0..200 {
            x.poll(12.0 + i as f64 * 0.01, |f| (n, level) = (n + 1, f.level));
        }
        assert!(n > 140 && level < 0.05, "{n} mesures, niveau {level}");
        assert_eq!(x.state(), &InputState::Silent);

        send((0.0, Vec::new()));
        x.poll(14.0, |_| {});
        assert!(matches!(x.state(), InputState::Missing(_)));
        // Rebranchée : reprise d'elle-même.
        x.next = Instant::now();
        x.poll(14.1, |_| {});
        assert_eq!(x.state(), &InputState::Silent);
    }
}
