use super::{Biquad, Coeffs, Smoothed, db_to_gain};
use std::f32::consts::FRAC_1_SQRT_2;

const LOW_MID_HZ: f32 = 250.0;
const MID_HIGH_HZ: f32 = 2_500.0;

/// Potard d'EQ (-1..+1) vers gain linéaire : coupure totale à gauche, +6 dB à droite.
pub fn eq_knob_to_gain(k: f32) -> f32 {
    if k <= 0.0 { (1.0 + k).max(0.0).powi(2) } else { db_to_gain(6.0 * k) }
}

/// EQ 3 bandes « isolateur » : séparation Linkwitz-Riley d'ordre 4 puis somme pondérée.
///
/// Contrairement à des filtres en plateau, une bande à zéro est **réellement coupée**. La bande
/// grave traverse un passe-tout accordé sur le second croisement : les trois bandes restent en
/// phase, et leur somme à gain unité a une réponse en amplitude plate.
#[derive(Debug)]
pub struct ThreeBandEq {
    low: [Biquad; 2],
    low_align: Biquad,
    rest: [Biquad; 2],
    mid: [Biquad; 2],
    high: [Biquad; 2],
    gains: [Smoothed; 3],
}

impl ThreeBandEq {
    pub fn new(sr: f32) -> Self {
        // Deux Butterworth d'ordre 2 en cascade = un Linkwitz-Riley d'ordre 4.
        let q = FRAC_1_SQRT_2;
        let lp = |f| [Biquad::new(Coeffs::lowpass(f, q, sr)); 2];
        let hp = |f| [Biquad::new(Coeffs::highpass(f, q, sr)); 2];
        Self {
            low: lp(LOW_MID_HZ),
            low_align: Biquad::new(Coeffs::allpass(MID_HIGH_HZ, q, sr)),
            rest: hp(LOW_MID_HZ),
            mid: lp(MID_HIGH_HZ),
            high: hp(MID_HIGH_HZ),
            gains: [Smoothed::new(1.0, 0.005, sr); 3],
        }
    }

    /// Gains linéaires cibles (grave, médium, aigu).
    pub fn set_gains(&mut self, g: [f32; 3]) {
        for (s, g) in self.gains.iter_mut().zip(g) {
            s.set(g);
        }
    }

    #[inline]
    pub fn process(&mut self, x: [f32; 2]) -> [f32; 2] {
        let run = |f: &mut [Biquad; 2], x| {
            let y = f[0].process(x);
            f[1].process(y)
        };
        let low = run(&mut self.low, x);
        let low = self.low_align.process(low);
        let rest = run(&mut self.rest, x);
        let mid = run(&mut self.mid, rest);
        let high = run(&mut self.high, rest);
        let [gl, gm, gh] = [
            self.gains[0].tick(),
            self.gains[1].tick(),
            self.gains[2].tick(),
        ];
        std::array::from_fn(|c| low[c] * gl + mid[c] * gm + high[c] * gh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gain mesuré (dB) d'une sinusoïde à travers l'EQ, régime établi.
    fn response(freq: f32, gains: [f32; 3]) -> f32 {
        let sr = 48_000.0;
        let mut eq = ThreeBandEq::new(sr);
        eq.set_gains(gains);
        let (mut i2, mut o2) = (0.0f64, 0.0f64);
        for n in 0..48_000 {
            let x = (std::f64::consts::TAU * freq as f64 * n as f64 / sr as f64).sin() as f32;
            let y = eq.process([x, x])[0];
            if n > 24_000 {
                i2 += (x * x) as f64;
                o2 += (y * y) as f64;
            }
        }
        10.0 * (o2 / i2).log10() as f32
    }

    #[test]
    fn flat_at_unity() {
        for f in [30.0, 100.0, 250.0, 500.0, 1_000.0, 2_500.0, 6_000.0, 15_000.0] {
            let db = response(f, [1.0; 3]);
            assert!(db.abs() < 0.1, "{f} Hz : {db} dB");
        }
    }

    #[test]
    fn kill_really_kills() {
        assert!(response(50.0, [0.0, 1.0, 1.0]) < -45.0);
        assert!(response(800.0, [1.0, 0.0, 1.0]) < -30.0);
        assert!(response(12_000.0, [1.0, 1.0, 0.0]) < -45.0);
        assert!(response(12_000.0, [0.0, 1.0, 1.0]).abs() < 0.2);
    }

    #[test]
    fn knob_law() {
        assert_eq!(eq_knob_to_gain(-1.0), 0.0);
        assert_eq!(eq_knob_to_gain(0.0), 1.0);
        assert!((eq_knob_to_gain(1.0) - 1.995).abs() < 0.01);
    }
}
