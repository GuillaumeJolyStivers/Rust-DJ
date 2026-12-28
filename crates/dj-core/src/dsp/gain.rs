use crate::params::CrossfaderCurve;
use std::f32::consts::FRAC_PI_4;

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Lissage exponentiel d'un paramètre, avancé d'un pas par trame.
#[derive(Clone, Copy, Debug)]
pub struct Smoothed {
    value: f32,
    target: f32,
    coef: f32,
}

impl Smoothed {
    /// `tau` : constante de temps en secondes (63 % du trajet).
    pub fn new(value: f32, tau: f32, sr: f32) -> Self {
        Self { value, target: value, coef: 1.0 - (-1.0 / (tau * sr)).exp() }
    }
    pub fn set(&mut self, target: f32) {
        self.target = target;
    }
    /// Saut immédiat, sans lissage.
    pub fn snap(&mut self, v: f32) {
        self.value = v;
        self.target = v;
    }
    #[inline]
    pub fn tick(&mut self) -> f32 {
        let d = self.target - self.value;
        // Termine exactement sur la cible : sans cela, un gain « nul » ne le serait jamais.
        if d.abs() < 1e-6 {
            self.value = self.target;
        } else {
            self.value += d * self.coef;
        }
        self.value
    }
}

/// Gains (A, B) pour une position de crossfader dans -1..+1.
pub fn crossfade_gains(x: f32, curve: CrossfaderCurve) -> [f32; 2] {
    let x = x.clamp(-1.0, 1.0);
    match curve {
        CrossfaderCurve::Linear => [(1.0 - x) * 0.5, (1.0 + x) * 0.5],
        CrossfaderCurve::ConstantPower => {
            // Extrémités exactes : cos(pi/2) ne vaut pas tout à fait 0 en f32.
            if x <= -1.0 {
                return [1.0, 0.0];
            }
            if x >= 1.0 {
                return [0.0, 1.0];
            }
            let (s, c) = ((x + 1.0) * FRAC_PI_4).sin_cos();
            [c, s]
        }
    }
}

/// Protection de sortie : transparente sous 0,8, puis saturation douce qui n'atteint jamais 1.
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    const T: f32 = 0.8;
    let a = x.abs();
    if a <= T {
        x
    } else if a.is_finite() {
        let over = (a - T) / (1.0 - T);
        (T + (1.0 - T) * (over / (1.0 + over))).copysign(x)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossfader_laws() {
        for i in 0..=100 {
            let x = i as f32 / 50.0 - 1.0;
            let [a, b] = crossfade_gains(x, CrossfaderCurve::ConstantPower);
            assert!((a * a + b * b - 1.0).abs() < 1e-5);
            let [a, b] = crossfade_gains(x, CrossfaderCurve::Linear);
            assert!((a + b - 1.0).abs() < 1e-6);
        }
        for c in [CrossfaderCurve::Linear, CrossfaderCurve::ConstantPower] {
            assert_eq!(crossfade_gains(-1.0, c), [1.0, 0.0]);
            assert_eq!(crossfade_gains(1.0, c), [0.0, 1.0]);
        }
    }

    #[test]
    fn clipper_is_bounded_and_transparent() {
        assert_eq!(soft_clip(0.5), 0.5);
        assert!(soft_clip(100.0) < 1.0 && soft_clip(-100.0) > -1.0);
        assert_eq!(soft_clip(f32::NAN), 0.0);
        assert_eq!(soft_clip(f32::INFINITY), 0.0);
    }

    #[test]
    fn smoothing_converges_exactly() {
        let mut s = Smoothed::new(1.0, 0.005, 48_000.0);
        s.set(0.0);
        for _ in 0..10_000 {
            s.tick();
        }
        assert_eq!(s.tick(), 0.0);
    }
}
