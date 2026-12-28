//! Estimation du tempo et de la phase, en supposant un **tempo constant** (musique électronique).
//!
//! 1. Enveloppe d'attaques : hausses d'énergie dans le grave (kick) et sur tout le spectre.
//! 2. Recherche grossière : pour chaque BPM candidat, l'enveloppe est repliée modulo la durée
//!    d'un temps, par segments courts. Au bon tempo, les attaques s'empilent au même endroit.
//! 3. Affinage au centième de BPM par repliement sur le morceau entier, qui donne aussi la phase.

use crate::track::TrackBuffer;

/// Grille à tempo constant, en trames de la piste.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BeatGrid {
    pub bpm: f64,
    /// Position d'un temps de référence.
    pub first_beat: f64,
    pub sample_rate: u32,
}

impl BeatGrid {
    pub fn is_valid(&self) -> bool {
        (20.0..=400.0).contains(&self.bpm) && self.first_beat.is_finite() && self.sample_rate > 0
    }
    pub fn frames_per_beat(&self) -> f64 {
        self.sample_rate as f64 * 60.0 / self.bpm
    }
    /// Position exprimée en temps (fractionnaire).
    pub fn beat_at(&self, frame: f64) -> f64 {
        (frame - self.first_beat) / self.frames_per_beat()
    }
}

const HOP: usize = 128;
const BINS: usize = 64;
const MIN_BPM: f64 = 70.0;
const MAX_BPM: f64 = 180.0;
const SEGMENT_S: f64 = 12.0;

fn onset_envelope(track: &TrackBuffer) -> Vec<f32> {
    let n = track.ready_frames() as usize;
    let sr = track.sample_rate() as f32;
    let lp = 1.0 - (-std::f32::consts::TAU * 150.0 / sr).exp();
    // Suiveur de crête à retombée de 50 ms : gomme l'ondulation des basses fréquences.
    let rel = (-(HOP as f32) / (0.05 * sr)).exp();
    let (mut l1, mut l2) = (0.0f32, 0.0f32);
    let (mut env_lo, mut env_all) = (0.0f32, 0.0f32);
    let mut out = Vec::with_capacity(n / HOP);
    for h in 0..n / HOP {
        let (mut lo, mut all) = (0.0f32, 0.0f32);
        for i in h * HOP..(h + 1) * HOP {
            let [l, r] = track.frame(i as i64).unwrap_or_default();
            let x = (l + r) * 0.5;
            l1 += lp * (x - l1);
            l2 += lp * (l1 - l2);
            lo += l2 * l2;
            all += x * x;
        }
        let lo = (lo / HOP as f32).sqrt().max(env_lo * rel);
        let all = (all / HOP as f32).sqrt().max(env_all * rel);
        // Compression logarithmique : un passage calme compte autant qu'un drop.
        let rise = |new: f32, old: f32| ((1.0 + 100.0 * new).ln() - (1.0 + 100.0 * old).ln()).max(0.0);
        out.push(rise(lo, env_lo) + 0.5 * rise(all, env_all));
        env_lo = lo;
        env_all = all;
    }
    out
}

/// Replie l'enveloppe sur deux temps. Renvoie (score, phase dans 0..1 du temps le plus marqué).
fn fold(env: &[f32], beat: f64) -> (f32, f64) {
    const N: usize = BINS * 2;
    let mut hist = [0.0f32; N];
    let inc = N as f64 / (2.0 * beat);
    let mut p = 0.0f64;
    let mut sum = 0.0;
    for &e in env {
        hist[(p as usize).min(N - 1)] += e;
        sum += e;
        p += inc;
        if p >= N as f64 {
            p -= N as f64;
        }
    }
    if sum <= 1e-6 {
        return (0.0, 0.0);
    }
    let smooth = |i: usize| {
        0.5 * hist[i % N] + 0.25 * (hist[(i + 1) % N] + hist[(i + N - 1) % N])
    };
    let (mut best, mut at) = (0.0f32, 0usize);
    for i in 0..BINS {
        let v = smooth(i) + smooth(i + BINS);
        if v > best {
            (best, at) = (v, i);
        }
    }
    // Si un temps sur deux est vide, le candidat vaut le double du vrai tempo : pénalité.
    let (a, b) = (smooth(at), smooth(at + BINS));
    let balance = a.min(b) / a.max(b).max(1e-9);
    // Barycentre des bins voisins pour une phase plus fine que la résolution.
    let v = |d: usize| {
        let i = at + N + d - 1;
        hist[i % N] + hist[(i + BINS) % N]
    };
    let w = v(0) + v(1) + v(2);
    let frac = if w > 0.0 { (v(2) - v(0)) / w } else { 0.0 };
    let phase = (at as f64 + 0.5 + frac as f64) / BINS as f64;
    (best / sum * (0.6 + 0.4 * balance), phase.rem_euclid(1.0))
}

/// Renvoie `None` pour un signal trop court (< 4 s), silencieux, ou sans pulsation nette.
pub fn detect_beat_grid(track: &TrackBuffer) -> Option<BeatGrid> {
    let sr = track.sample_rate() as f64;
    let env = onset_envelope(track);
    let hops_per_min = sr * 60.0 / HOP as f64;
    if (env.len() as f64) < 4.0 * sr / HOP as f64 {
        return None;
    }

    let seg = (SEGMENT_S * sr / HOP as f64) as usize;
    let score = |bpm: f64| -> f64 {
        let s: f32 = env.chunks(seg).map(|c| fold(c, hops_per_min / bpm).0 * c.len() as f32).sum();
        // Préférence douce pour les tempos usuels, pour départager une octave.
        let oct = (bpm / 125.0).log2();
        s as f64 / env.len() as f64 * (-0.5 * oct * oct).exp()
    };
    let steps = ((MAX_BPM - MIN_BPM) / 0.5) as usize;
    let (coarse, best) = (0..=steps)
        .map(|i| MIN_BPM + i as f64 * 0.5)
        .map(|b| (b, score(b)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    // Un signal sans rythme remplit l'histogramme uniformément (score ≈ 2/BINS ≈ 0,03).
    if best < 0.06 {
        return None;
    }

    let fine = |bpm: f64| fold(&env, hops_per_min / bpm);
    let (mut bpm, (top, mut phase)) = (-80..=80)
        .map(|i| coarse + i as f64 * 0.01)
        .map(|b| (b, fine(b)))
        .max_by(|a, b| a.1.0.total_cmp(&b.1.0))?;
    // La plupart des productions sont à un BPM entier : on l'adopte s'il explique aussi bien.
    let round = bpm.round();
    if (round - bpm).abs() < 0.06 {
        let (s, p) = fine(round);
        // Écart trop faible pour déplacer un temps d'une case sur tout le morceau : la mesure ne
        // peut pas distinguer les deux valeurs.
        let beats = env.len() as f64 / hops_per_min * bpm;
        let same = (round - bpm).abs() / bpm * beats < 1.5 / BINS as f64;
        if same || s >= top * 0.9 {
            (bpm, phase) = (round, p);
        }
    }
    let beat = sr * 60.0 / bpm;
    Some(BeatGrid { bpm, first_beat: phase * beat, sample_rate: track.sample_rate() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kick synthétique + bruit, tempo et décalage connus.
    fn clicks(bpm: f64, offset_s: f64, secs: f64, sr: u32) -> std::sync::Arc<TrackBuffer> {
        let n = (secs * sr as f64) as usize;
        let mut seed = 1u32;
        let s: Vec<f32> = (0..n)
            .flat_map(|i| {
                let t = i as f64 / sr as f64 - offset_s;
                let since = t.rem_euclid(60.0 / bpm);
                let kick = if t >= 0.0 {
                    (since * 60.0 * std::f64::consts::TAU).cos() * (-since * 18.0).exp() * 0.8
                } else {
                    0.0
                };
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 16) as f64 / 65_536.0 - 0.5;
                [(kick + noise * 0.02) as f32; 2]
            })
            .collect();
        TrackBuffer::from_interleaved(1, sr, &s)
    }

    #[test]
    fn finds_tempo_and_phase() {
        for (bpm, off, sr) in
            [(120.0, 0.1, 44_100), (128.0, 0.35, 44_100), (124.03, 0.2, 44_100), (128.0, 0.25, 48_000), (87.3, 0.4, 44_100), (174.0, 0.05, 44_100)]
        {
            let t = clicks(bpm, off, 60.0, sr);
            let g = detect_beat_grid(&t).expect("tempo non détecté");
            assert!((g.bpm - bpm).abs() < 0.05, "{bpm} attendu, {} trouvé", g.bpm);
            if bpm.fract() == 0.0 {
                assert_eq!(g.bpm, bpm, "un tempo entier doit être exact");
            }
            let err = g.beat_at(off * sr as f64);
            let ms = (err - err.round()) * 60_000.0 / bpm;
            assert!(ms.abs() < 10.0, "{bpm} BPM : phase fausse de {ms} ms");
        }
    }

    #[test]
    fn rejects_silence_and_noise() {
        let t = TrackBuffer::from_interleaved(1, 44_100, &vec![0.0; 44_100 * 20]);
        assert!(detect_beat_grid(&t).is_none());
        let mut seed = 7u32;
        let s: Vec<f32> = (0..44_100 * 40)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as f32 / 65_536.0 - 0.5
            })
            .collect();
        assert!(detect_beat_grid(&TrackBuffer::from_interleaved(1, 44_100, &s)).is_none());
    }
}
