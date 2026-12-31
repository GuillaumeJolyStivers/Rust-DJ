//! Mesure de la latence que la carte son n'annonce pas.
//!
//! On réécoute la sortie pendant une à deux secondes et on cherche de combien elle est en retard sur
//! ce que le moteur a calculé. La musique elle-même sert de repère : aucun son de test.

use crossbeam_channel::Receiver;
use realfft::RealFftPlanner;
use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Son capté : réécoute de la sortie audio, ou source externe.
pub struct Monitor {
    pub sample_rate: u32,
    /// Heure du premier échantillon, dans l'horloge du moteur, et deux premiers canaux. Bloc vide :
    /// appareil perdu.
    pub blocks: Receiver<(f64, Vec<[f32; 2]>)>,
    /// Ce qui maintient la réécoute ouverte.
    pub keep: Box<dyn Any + Send>,
}

/// Ouvre une réécoute de la sortie en cours. `None` si c'est impossible.
pub type OpenMonitor = Arc<dyn Fn() -> Option<Monitor> + Send + Sync>;

const WINDOW_S: f64 = 1.25;
/// Écarts recherchés, en secondes.
const MIN_LAG_S: f64 = -0.05;
const MAX_LAG_S: f64 = 0.25;
/// Ressemblance minimale entre le son calculé et le son réécouté.
const MIN_MATCH: f32 = 0.6;
const HISTORY_S: usize = 4;
const TRIES: u32 = 8;
const RETRY: Duration = Duration::from_secs(60);

pub(crate) struct LatencyProbe {
    open: Option<OpenMonitor>,
    monitor: Option<Monitor>,
    tries: u32,
    next: Option<Instant>,
    /// Son calculé, et numéro de sa première trame.
    past: Vec<f32>,
    past_first: u64,
    /// Son réécouté, d'un seul tenant, et heure de son début.
    heard: Vec<f32>,
    heard_at: f64,
    delay: f64,
    result: Option<f64>,
}

impl LatencyProbe {
    pub fn new(open: Option<OpenMonitor>) -> Self {
        Self {
            open,
            monitor: None,
            tries: 0,
            next: Some(Instant::now()),
            past: Vec::new(),
            past_first: 0,
            heard: Vec::new(),
            heard_at: 0.0,
            delay: 0.0,
            result: None,
        }
    }

    /// Retard supplémentaire mesuré, en secondes.
    pub fn result(&self) -> Option<f64> {
        self.result
    }

    /// La sortie a changé : mesurer à nouveau.
    pub fn restart(&mut self) {
        self.monitor = None;
        self.next = Some(Instant::now());
    }

    /// `samples` : son calculé à partir de la trame `first`. `origin` : heure annoncée de la trame 0.
    pub fn poll(
        &mut self,
        samples: &[f32],
        first: u64,
        origin: f64,
        rate: u32,
        delay: f64,
        split: bool,
    ) {
        if self.monitor.is_none() {
            if self.next.is_none_or(|t| Instant::now() < t) {
                return;
            }
            self.next = Some(Instant::now() + RETRY);
            self.monitor = self.open.as_ref().and_then(|open| open());
            (self.tries, self.past, self.heard) = (0, Vec::new(), Vec::new());
            if self.monitor.is_none() {
                // Mode exclusif ou autre système : la latence annoncée est la seule connue.
                self.result = None;
                return;
            }
        }
        let Some(monitor) = &self.monitor else { return };
        if monitor.sample_rate != rate {
            (self.monitor, self.result) = (None, None);
            return;
        }
        if first != self.past_first + self.past.len() as u64 {
            self.past.clear();
        }
        if self.past.is_empty() {
            self.past_first = first;
        }
        self.past.extend_from_slice(samples);
        let sr = rate as f64;
        let excess = self.past.len().saturating_sub(HISTORY_S * rate as usize);
        if excess > rate as usize {
            self.past.drain(..excess);
            self.past_first += excess as u64;
        }
        if delay != self.delay {
            self.delay = delay;
            self.heard.clear();
        }
        for (at, frames) in monitor.blocks.try_iter().filter(|b| !b.1.is_empty()) {
            let expected = self.heard_at + self.heard.len() as f64 / sr;
            if self.heard.is_empty() || (at - expected).abs() > 0.003 {
                self.heard.clear();
                self.heard_at = at;
            }
            // En sortie partagée salle et casque, seul le canal gauche porte le son de la salle.
            self.heard.extend(
                frames
                    .iter()
                    .map(|[l, r]| if split { *l } else { (l + r) * 0.5 }),
            );
        }
        let window = (WINDOW_S * sr) as usize;
        if self.heard.len() < window {
            return;
        }
        if self.heard.iter().all(|s| s.abs() < 1e-5) {
            self.heard.clear(); // Rien ne joue : attendre.
            return;
        }
        // Trame qui devait sortir au plus tard possible avant le début de la réécoute.
        let start = (self.heard_at - origin - delay - MAX_LAG_S) * sr;
        let span = ((MAX_LAG_S - MIN_LAG_S) * sr) as usize;
        let from = start.round() - self.past_first as f64;
        if from < 0.0 {
            self.heard.clear(); // Historique trop court : attendre la suite.
            return;
        }
        let Some(reference) = self
            .past
            .get(from as usize..)
            .filter(|p| p.len() >= window + span)
        else {
            return; // Sans retard, la fin n'est pas encore calculée : attendre un peu.
        };
        let heard = std::mem::take(&mut self.heard);
        self.tries += 1;
        let found = best_shift(&reference[..window + span], &heard[..window]);
        if let Some(shift) = found {
            self.result = Some(MAX_LAG_S - shift as f64 / sr);
            (self.monitor, self.next) = (None, None);
        } else if self.tries >= TRIES {
            // Autre son par-dessus, ou volume à zéro : ne pas insister pour l'instant.
            self.monitor = None;
        }
    }
}

/// Décalage de `heard` dans `reference` qui se ressemble le plus, quel que soit le volume.
fn best_shift(reference: &[f32], heard: &[f32]) -> Option<usize> {
    let n = reference.len().next_power_of_two();
    let mut planner = RealFftPlanner::<f32>::new();
    let (fft, back) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
    // Atténue les basses, qui se ressemblent d'un décalage à l'autre.
    let sharpen = |x: &[f32]| -> Vec<f32> {
        let mut last = x.first().copied().unwrap_or(0.0);
        let mut y: Vec<f32> = x
            .iter()
            .map(|&s| {
                let d = s - 0.95 * last;
                last = s;
                d
            })
            .collect();
        y.resize(n, 0.0);
        y
    };
    let (mut a, mut b) = (sharpen(reference), sharpen(heard));
    // Énergie de la référence sous chaque position possible.
    let mut sums = vec![0.0f64];
    for s in &a {
        sums.push(sums[sums.len() - 1] + (s * s) as f64);
    }
    let energy: f64 = b.iter().map(|s| (s * s) as f64).sum();
    let (mut fa, mut fb) = (fft.make_output_vec(), fft.make_output_vec());
    fft.process(&mut a, &mut fa).ok()?;
    fft.process(&mut b, &mut fb).ok()?;
    for (x, y) in fa.iter_mut().zip(&fb) {
        *x *= y.conj();
    }
    // Exigence de la transformée inverse réelle.
    let last = fa.len() - 1;
    (fa[0].im, fa[last].im) = (0.0, 0.0);
    let mut c = back.make_output_vec();
    back.process(&mut fa, &mut c).ok()?;
    (0..reference.len() - heard.len())
        .map(|s| {
            let e = (sums[s + heard.len()] - sums[s]) * energy;
            (s, (c[s] as f64 / n as f64 / e.sqrt().max(1e-12)) as f32)
        })
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .filter(|(_, m)| *m > MIN_MATCH)
        .map(|(s, _)| s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::bounded;

    /// Musique rythmée très répétitive, avec un peu de bruit : le cas difficile.
    fn music(n: usize) -> Vec<f32> {
        let mut noise = 1u32;
        (0..n)
            .map(|i| {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let p = i as f32 / 48_000.0 % 0.47;
                let kick = (314.0 * p).sin() * (-p * 12.0).exp();
                0.6 * kick + 0.1 * (noise as f32 / u32::MAX as f32 - 0.5) * (-p * 30.0).exp()
            })
            .collect()
    }

    fn measure(hidden: f64, delay: f64, volume: f32, other: f32) -> Option<f64> {
        let (tx, blocks) = bounded(4096);
        let slot = std::sync::Mutex::new(Some(blocks));
        let open: OpenMonitor = Arc::new(move || {
            let blocks = slot.lock().ok()?.take()?;
            Some(Monitor {
                sample_rate: 48_000,
                blocks,
                keep: Box::new(()),
            })
        });
        let mut p = LatencyProbe::new(Some(open));
        let (m, origin) = (music(48_000 * 6), 10.0);
        for (i, block) in m.chunks(480).enumerate() {
            let first = i * 480;
            // Son sortant au même moment, selon l'horloge du moteur.
            let out = first as f64 - (delay + hidden) * 48_000.0;
            let frames = (0..480)
                .map(|k| {
                    let s = (out + k as f64).round();
                    let s = if s < 0.0 { 0.0 } else { m[s as usize] };
                    [s * volume + other * (k as f32 * 0.7 + i as f32).sin(); 2]
                })
                .collect();
            tx.send((origin + first as f64 / 48_000.0, frames)).ok();
            p.poll(block, first as u64, origin, 48_000, delay, false);
        }
        p.result()
    }

    #[test]
    fn hidden_latency_is_found_at_any_volume() {
        for (hidden, delay, volume) in [
            (0.047, 0.5, 0.01),
            (0.0, 0.5, 1.0),
            (0.18, 1.0, 0.5),
            (0.047, 0.0, 0.5),
        ] {
            let found = measure(hidden, delay, volume, 0.0).expect("mesure");
            assert!((found - hidden).abs() < 1e-3, "{found} au lieu de {hidden}");
        }
        assert_eq!(
            measure(0.047, 0.5, 0.01, 0.5),
            None,
            "un autre son couvre la musique"
        );
        assert_eq!(measure(0.047, 0.5, 0.0, 0.0), None, "volume coupé");
    }
}
