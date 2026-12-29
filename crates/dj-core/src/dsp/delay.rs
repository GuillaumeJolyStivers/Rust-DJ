//! Retard du mix envoyé à la salle, pour laisser à l'image le temps d'arriver.

/// Retard maximal.
pub const MAX_DELAY_S: f32 = 1.0;
/// Fondu entre l'ancien retard et le nouveau : ni clic, ni glissement de hauteur.
const FADE_S: f32 = 0.02;

/// Ligne à retard stéréo. Alloue à la création seulement.
#[derive(Debug)]
pub struct DelayLine {
    buf: Vec<[f32; 2]>,
    at: usize,
    from: usize,
    to: usize,
    /// 1.0 : plus de fondu en cours.
    fade: f32,
    step: f32,
    sample_rate: f32,
}

impl DelayLine {
    pub fn new(sample_rate: f32) -> Self {
        let len = (sample_rate * MAX_DELAY_S).ceil() as usize + 1;
        let step = 1.0 / (sample_rate * FADE_S).max(1.0);
        Self { buf: vec![[0.0; 2]; len], at: 0, from: 0, to: 0, fade: 1.0, step, sample_rate }
    }

    /// Demande un retard. Pendant un fondu, attend sa fin : à rappeler à chaque callback.
    pub fn set(&mut self, seconds: f32) {
        let target = (seconds.clamp(0.0, MAX_DELAY_S) * self.sample_rate).round() as usize;
        let target = target.min(self.buf.len() - 1);
        if self.fade >= 1.0 && target != self.to {
            (self.from, self.to, self.fade) = (self.to, target, 0.0);
        }
    }

    /// Retard en cours, en trames.
    pub fn frames(&self) -> usize {
        self.to
    }

    pub fn tick(&mut self, x: [f32; 2]) -> [f32; 2] {
        let n = self.buf.len();
        self.buf[self.at] = x;
        let read = |d: usize| self.buf[(self.at + n - d) % n];
        let mut y = read(self.to);
        if self.fade < 1.0 {
            let old = read(self.from);
            y = std::array::from_fn(|k| old[k] + (y[k] - old[k]) * self.fade);
            self.fade += self.step;
        }
        self.at = (self.at + 1) % n;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_exactly_and_changes_without_a_click() {
        let mut d = DelayLine::new(48_000.0);
        let wave = |i: usize| (i as f32 * 0.02).sin();
        for i in 0..100 {
            assert_eq!(d.tick([wave(i), -wave(i)]), [wave(i), -wave(i)], "sans retard : inchangé");
        }
        let mut last = wave(99);
        for i in 100..80_000 {
            d.set(if i < 60_000 { 0.5 } else { 0.1 });
            let y = d.tick([wave(i); 2])[0];
            assert!((y - last).abs() < 0.03, "clic à {i} : {last} puis {y}");
            last = y;
            if (30_000..60_000).contains(&i) {
                assert_eq!(y, wave(i - 24_000));
            }
        }
        assert_eq!(d.frames(), 4800);
        d.set(9.0);
        assert!(d.frames() <= 48_000);
    }
}
