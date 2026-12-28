use std::f32::consts::PI;

/// Coefficients normalisés (a0 = 1), formules du « Audio EQ Cookbook » de R. Bristow-Johnson.
#[derive(Clone, Copy, Debug)]
pub struct Coeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Coeffs {
    fn design(freq: f32, q: f32, sr: f32, b: impl Fn(f32, f32) -> [f32; 3]) -> Self {
        // Fréquence bornée sous Nyquist : au-delà, le filtre serait instable.
        let w = 2.0 * PI * freq.clamp(10.0, sr * 0.45) / sr;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let [b0, b1, b2] = b(cos, alpha);
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
        }
    }
    pub fn lowpass(freq: f32, q: f32, sr: f32) -> Self {
        Self::design(freq, q, sr, |c, _| [(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0])
    }
    pub fn highpass(freq: f32, q: f32, sr: f32) -> Self {
        Self::design(freq, q, sr, |c, _| [(1.0 + c) / 2.0, -1.0 - c, (1.0 + c) / 2.0])
    }
    pub fn allpass(freq: f32, q: f32, sr: f32) -> Self {
        Self::design(freq, q, sr, |c, a| [1.0 - a, -2.0 * c, 1.0 + a])
    }
}

/// Biquad stéréo, forme directe II transposée (bon comportement numérique en `f32`).
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    c: Coeffs,
    s1: [f32; 2],
    s2: [f32; 2],
}

impl Biquad {
    pub fn new(c: Coeffs) -> Self {
        Self { c, s1: [0.0; 2], s2: [0.0; 2] }
    }
    #[inline]
    pub fn process(&mut self, x: [f32; 2]) -> [f32; 2] {
        let c = &self.c;
        std::array::from_fn(|i| {
            let y = c.b0 * x[i] + self.s1[i];
            self.s1[i] = c.b1 * x[i] - c.a1 * y + self.s2[i];
            self.s2[i] = c.b2 * x[i] - c.a2 * y;
            y
        })
    }
}
