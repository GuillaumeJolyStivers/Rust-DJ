//! Tempo d'un son qu'on découvre en l'écoutant, d'après ses kicks. Moins sûr que la grille d'un morceau
//! analysé, mais il permet de prédire les temps suivants, alors que l'image arrive après le son.

use std::collections::VecDeque;
use std::f64::consts::TAU;

/// Une octave : le double et la moitié d'un tempo ne se distinguent pas par leurs kicks.
const BPM: std::ops::Range<f64> = 85.0..170.0;
const STEP: f64 = 0.1;
const MEMORY_S: f64 = 10.0;
const MIN_KICKS: usize = 8;
/// Régularité exigée des kicks, de 0 (au hasard) à 1 (métronome).
const MIN_MATCH: f64 = 0.75;

#[derive(Debug, Default)]
pub struct Tempo {
    kicks: VecDeque<f64>,
    bpm: f64,
    /// Position en temps musicaux, `beat` à l'heure `at`.
    beat: f64,
    at: f64,
}

impl Tempo {
    pub fn kick(&mut self, t: f64) {
        self.kicks.push_back(t);
        while self.kicks.front().is_some_and(|k| t - k > MEMORY_S) {
            self.kicks.pop_front();
        }
        if self.kicks.len() < MIN_KICKS {
            return;
        }
        // Enroulés sur la bonne période, tous les kicks tombent au même endroit du cercle.
        let fold = |bpm: f64| {
            let (mut x, mut y) = (0.0, 0.0);
            for k in &self.kicks {
                let (s, c) = ((k - t) * bpm / 60.0 * TAU).sin_cos();
                (x, y) = (x + c, y + s);
            }
            (x.hypot(y) / self.kicks.len() as f64, y.atan2(x) / TAU)
        };
        let steps = ((BPM.end - BPM.start) / STEP) as usize;
        let (score, phase, bpm) = (0..steps)
            .map(|i| BPM.start + i as f64 * STEP)
            .map(|bpm| (fold(bpm).0, fold(bpm).1, bpm))
            .fold((0.0, 0.0, 0.0), |a, b| if b.0 > a.0 { b } else { a });
        if score < MIN_MATCH {
            return; // Pause ou passage irrégulier : garder le tempo connu.
        }
        let now = self.beat(t);
        // Position voulue : `-phase` à un temps entier près. S'en approcher sans saut visible.
        let error = (-phase - now + 0.5).rem_euclid(1.0) - 0.5;
        let pull = if self.bpm > 0.0 { 0.3 } else { 1.0 };
        (self.beat, self.at, self.bpm) = (now + error * pull, t, bpm);
    }

    /// 0 tant qu'aucun tempo n'est trouvé.
    pub fn bpm(&self) -> f64 {
        self.bpm
    }

    pub fn beat(&self, t: f64) -> f64 {
        self.beat + (t - self.at) * self.bpm / 60.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Erreur de phase, en temps, 5 s après le dernier kick : ce que vaut la prédiction.
    fn drift(t: &Tempo, period: f64, last: f64) -> f64 {
        ((t.beat(last + 5.0) - (last + 5.0) / period + 0.5).rem_euclid(1.0) - 0.5).abs()
    }

    #[test]
    fn finds_tempo_and_predicts_beats() {
        for bpm in [87.0, 100.0, 124.0, 128.4, 140.0, 168.0] {
            let (mut t, period) = (Tempo::default(), 60.0 / bpm);
            let mut last = 0.0;
            for n in 0..60 {
                // Datation à un bloc d'analyse près, et un kick manquant de temps en temps.
                let jitter = (n * 7919 % 11) as f64 / 1000.0 - 0.005;
                if n % 9 != 5 {
                    last = n as f64 * period;
                    t.kick(last + jitter);
                }
            }
            assert!((t.bpm() - bpm).abs() < 0.6, "{bpm} BPM : {}", t.bpm());
            assert!(drift(&t, period, last) < 0.1, "{bpm} BPM : phase fausse");
        }
    }

    #[test]
    fn follows_a_new_track_and_ignores_noise() {
        let mut t = Tempo::default();
        let mut at = 0.0;
        for i in 0..40u64 {
            at += 0.2 + (i * 7919 % 97) as f64 / 97.0 * 0.6;
            t.kick(at);
        }
        assert_eq!(t.bpm(), 0.0, "tempo inventé");
        for _ in 0..40 {
            at += 60.0 / 120.0;
            t.kick(at);
        }
        assert!((t.bpm() - 120.0).abs() < 0.6);
        for _ in 0..40 {
            at += 60.0 / 138.0;
            t.kick(at);
        }
        assert!((t.bpm() - 138.0).abs() < 0.6, "{}", t.bpm());
    }
}
