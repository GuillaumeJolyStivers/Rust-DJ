//! Mesures rangées par heure d'écoute. L'image d'un instant ne dépend que de cet instant : une image
//! préparée en avance par l'IA correspond donc exactement au son qu'elle accompagnera.

use crate::audio_bridge::AudioFeatures;
use std::collections::VecDeque;

/// Passé conservé derrière l'instant affiché.
const KEEP_S: f64 = 1.0;
/// Décroissance de l'éclair d'un kick, par seconde.
const KICK_FADE: f64 = 7.0;

#[derive(Clone, Copy, Debug)]
struct Point {
    f: AudioFeatures,
    /// Avancement de l'animation, plus rapide quand la musique est forte.
    motion: f64,
    kick_at: f64,
}

/// État musical à un instant donné.
#[derive(Clone, Copy, Debug, Default)]
pub struct Moment {
    pub features: AudioFeatures,
    /// 1 à l'attaque d'un kick, puis retombe.
    pub kick: f32,
    pub kick_at: f64,
    pub motion: f64,
}

#[derive(Debug, Default)]
pub struct Timeline {
    points: VecDeque<Point>,
}

fn flash(t: f64, kick_at: f64) -> f64 {
    if t < kick_at {
        0.0
    } else {
        (-(t - kick_at) * KICK_FADE).exp()
    }
}

fn pace(level: f64, kick: f64) -> f64 {
    0.35 + 1.1 * level + 0.8 * kick
}

impl Timeline {
    pub fn push(&mut self, f: AudioFeatures) {
        if !f.time.is_finite() {
            return;
        }
        // Retard de salle réduit en cours de route : ce qui était prévu plus tard n'a plus lieu.
        while self.points.len() > 1 && self.points.back().is_some_and(|p| p.f.time >= f.time) {
            self.points.pop_back();
        }
        let point = match self.points.back() {
            None => Point {
                f,
                motion: 0.0,
                kick_at: f64::NEG_INFINITY,
            },
            Some(last) => {
                let kick_at = if f.kicks != last.f.kicks {
                    f.time
                } else {
                    last.kick_at
                };
                let dt = (f.time - last.f.time).clamp(0.0, 0.1);
                let speed = pace(f.level as f64, flash(f.time, kick_at));
                Point {
                    f,
                    motion: last.motion + dt * speed,
                    kick_at,
                }
            }
        };
        self.points.push_back(point);
    }

    /// Oublie ce qui est trop ancien pour l'instant affiché `t`.
    pub fn forget_before(&mut self, t: f64) {
        while self.points.len() > 1 && self.points[1].f.time < t - KEEP_S {
            self.points.pop_front();
        }
    }

    /// Heure de la mesure la plus tardive.
    pub fn end(&self) -> Option<f64> {
        self.points.back().map(|p| p.f.time)
    }

    pub fn at(&self, t: f64) -> Moment {
        let i = self.points.partition_point(|p| p.f.time <= t);
        let Some(a) = self.points.get(i.saturating_sub(1)) else {
            return Moment {
                motion: t * pace(0.0, 0.0),
                ..Default::default()
            };
        };
        // `t` reste avant la première mesure tant que le retard vient de commencer.
        let past = (t - a.f.time).max(0.0);
        let mut f = a.f;
        let mut motion = a.motion;
        if let Some(b) = self.points.get(i).filter(|_| i > 0) {
            let k = (past / (b.f.time - a.f.time).max(1e-6)).min(1.0);
            let mix = |x: f32, y: f32| x + (y - x) * k as f32;
            f.bass = mix(a.f.bass, b.f.bass);
            f.mid = mix(a.f.mid, b.f.mid);
            f.treble = mix(a.f.treble, b.f.treble);
            f.level = mix(a.f.level, b.f.level);
            f.spectrum = std::array::from_fn(|n| mix(a.f.spectrum[n], b.f.spectrum[n]));
            motion += (b.motion - a.motion) * k;
        } else {
            // Plus de son connu : les énergies retombent, l'animation continue doucement.
            let fade = (-past * 5.0).exp() as f32;
            for v in [&mut f.bass, &mut f.mid, &mut f.treble, &mut f.level]
                .into_iter()
                .chain(&mut f.spectrum)
            {
                *v *= fade;
            }
            motion += past * pace(0.0, 0.0);
        }
        f.beat += past.min(0.1) * f.bpm as f64 / 60.0;
        f.time = t;
        Moment {
            features: f,
            kick: flash(t, a.kick_at) as f32,
            kick_at: a.kick_at,
            motion,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(time: f64, kicks: u32) -> AudioFeatures {
        let level = time as f32;
        AudioFeatures {
            time,
            beat: time * 2.0,
            bpm: 120.0,
            level,
            kicks,
            ..Default::default()
        }
    }

    #[test]
    fn a_moment_depends_only_on_its_time() {
        let mut t = Timeline::default();
        for i in 0..100 {
            t.push(point(i as f64 * 0.01, u32::from(i >= 50)));
        }
        let ahead = t.at(0.505);
        assert_eq!(t.at(0.499).kick, 0.0, "pas d'éclair avant le kick");
        assert!(ahead.kick > 0.95 && (ahead.features.beat - 1.01).abs() < 1e-9);
        assert!((ahead.features.level - 0.505).abs() < 1e-4);
        for i in 100..200 {
            t.push(point(i as f64 * 0.01, 1));
        }
        let later = t.at(0.505);
        assert_eq!((later.kick, later.motion), (ahead.kick, ahead.motion));
        t.forget_before(1.9);
        assert!(t.points.len() < 120 && t.at(1.5).features.level > 1.4);
    }

    #[test]
    fn silence_fades_and_shorter_delay_rewinds() {
        let mut t = Timeline::default();
        assert!(t.at(5.0).features.level == 0.0, "sans mesure");
        for i in 0..100 {
            t.push(point(1.0 + i as f64 * 0.01, 0));
        }
        assert!(t.at(4.0).features.level < 0.01);
        assert!(t.at(4.0).motion > t.at(3.0).motion);
        t.push(point(1.5, 0));
        assert_eq!(t.end(), Some(1.5));
    }
}
