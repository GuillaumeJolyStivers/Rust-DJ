use super::Smoothed;
use std::f32::consts::PI;

const DEAD_ZONE: f32 = 0.02;
/// Recalcul des coefficients toutes les N trames : `tan` et `powf` sont trop chers à chaque trame.
const UPDATE_PERIOD: u32 = 16;

/// Filtre DJ à un bouton : passe-bas à gauche, passe-haut à droite, transparent au centre.
///
/// Filtre à variables d'état topologiquement conservateur (TPT) : il reste stable quand la
/// coupure est balayée rapidement, contrairement à un biquad dont on change les coefficients.
#[derive(Debug)]
pub struct KnobFilter {
    sr: f32,
    knob: Smoothed,
    ic1: [f32; 2],
    ic2: [f32; 2],
    a1: f32,
    a2: f32,
    a3: f32,
    wet: f32,
    highpass: bool,
    counter: u32,
}

/// Amortissement = 1/Q ; Q ≈ 1,1 donne une résonance légère.
const K: f32 = 0.9;

impl KnobFilter {
    pub fn new(sr: f32) -> Self {
        Self {
            sr,
            knob: Smoothed::new(0.0, 0.010, sr),
            ic1: [0.0; 2],
            ic2: [0.0; 2],
            a1: 0.0,
            a2: 0.0,
            a3: 0.0,
            wet: 0.0,
            highpass: false,
            counter: 0,
        }
    }

    pub fn set(&mut self, knob: f32) {
        self.knob.set(knob);
    }

    fn update(&mut self, x: f32) {
        let amount = ((x.abs() - DEAD_ZONE) / (1.0 - DEAD_ZONE)).clamp(0.0, 1.0);
        self.highpass = x > 0.0;
        // Fondu sec/filtré près du centre. Le bouton étant lissé, il passe toujours par wet = 0
        // avant de changer de mode : la bascule passe-bas/passe-haut est inaudible.
        self.wet = (amount * 20.0).min(1.0);
        let hz = if self.highpass {
            20.0 * 400f32.powf(amount) // 20 Hz -> 8 kHz
        } else {
            18_000.0 * (1.0f32 / 180.0).powf(amount) // 18 kHz -> 100 Hz
        };
        let g = (PI * hz.min(self.sr * 0.45) / self.sr).tan();
        self.a1 = 1.0 / (1.0 + g * (g + K));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
    }

    #[inline]
    pub fn process(&mut self, x: [f32; 2]) -> [f32; 2] {
        let knob = self.knob.tick();
        if self.counter == 0 {
            self.update(knob);
            self.counter = UPDATE_PERIOD;
        }
        self.counter -= 1;
        std::array::from_fn(|c| {
            let v3 = x[c] - self.ic2[c];
            let v1 = self.a1 * self.ic1[c] + self.a2 * v3;
            let v2 = self.ic2[c] + self.a2 * self.ic1[c] + self.a3 * v3;
            self.ic1[c] = 2.0 * v1 - self.ic1[c];
            self.ic2[c] = 2.0 * v2 - self.ic2[c];
            let y = if self.highpass { x[c] - K * v1 - v2 } else { v2 };
            x[c] + (y - x[c]) * self.wet
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(knob: f32, freq: f32) -> f32 {
        let mut f = KnobFilter::new(48_000.0);
        f.set(knob);
        let mut e = 0.0;
        for n in 0..24_000 {
            let x = (2.0 * PI * freq * n as f32 / 48_000.0).sin();
            let y = f.process([x, x])[0];
            if n >= 12_000 {
                e += y * y;
            }
        }
        (e / 12_000.0).sqrt()
    }

    #[test]
    fn centre_is_transparent_and_sides_filter() {
        let mut f = KnobFilter::new(48_000.0);
        assert_eq!(f.process([0.3, -0.7]), [0.3, -0.7]);
        assert!(rms(-0.8, 8_000.0) < 0.01, "le passe-bas coupe l'aigu");
        assert!(rms(-0.8, 60.0) > 0.6, "le passe-bas garde le grave");
        assert!(rms(0.8, 60.0) < 0.01, "le passe-haut coupe le grave");
        assert!(rms(0.8, 10_000.0) > 0.6, "le passe-haut garde l'aigu");
    }

    #[test]
    fn stable_under_violent_sweeps() {
        let mut f = KnobFilter::new(44_100.0);
        for n in 0..200_000 {
            if n % 97 == 0 {
                f.set(if (n / 97) % 2 == 0 { 1.0 } else { -1.0 });
            }
            let y = f.process([if n % 50 < 25 { 1.0 } else { -1.0 }; 2])[0];
            assert!(y.is_finite() && y.abs() < 8.0);
        }
    }
}
