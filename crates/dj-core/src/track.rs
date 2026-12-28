//! Piste décodée, remplie progressivement par un thread de chargement et lue sans verrou.
//!
//! La piste est une table de blocs de taille fixe, chacun publié une seule fois via `OnceLock`.
//! Côté audio, `OnceLock::get` est une simple lecture atomique `Acquire`. La lecture peut donc
//! démarrer dès le premier bloc décodé, et une fois tout décodé, seek, boucles et scratch sont
//! instantanés sans jamais retoucher le disque.
//!
//! Coût mémoire : 8 octets par trame stéréo, soit environ 21 Mo par minute à 44,1 kHz.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Trames par bloc (~1,5 s à 44,1 kHz). Puissance de deux : l'indexation est un décalage.
pub const CHUNK_FRAMES: usize = 1 << CHUNK_SHIFT;
const CHUNK_SHIFT: usize = 16;
/// Durée maximale quand le conteneur n'annonce pas la sienne.
const MAX_SECONDS_UNKNOWN: u64 = 3 * 3600;
const UNKNOWN: u64 = u64::MAX;

#[derive(Debug)]
pub struct TrackBuffer {
    id: u64,
    sample_rate: u32,
    chunks: Box<[OnceLock<Box<[f32]>>]>,
    /// Durée annoncée par le conteneur : affichage uniquement.
    announced: Option<u64>,
    /// Durée exacte, connue à la fin du décodage.
    total: AtomicU64,
    ready: AtomicU64,
}

impl TrackBuffer {
    /// Crée une piste vide et son unique écrivain. `id` est choisi par l'appelant.
    pub fn new(id: u64, sample_rate: u32, announced: Option<u64>) -> (Arc<Self>, TrackWriter) {
        let sample_rate = sample_rate.max(1);
        // Marge : certaines durées annoncées (MP3 VBR sans en-tête) sont des estimations.
        let cap = announced
            .map(|n| n + n / 4 + CHUNK_FRAMES as u64)
            .unwrap_or(MAX_SECONDS_UNKNOWN * sample_rate as u64)
            .min(12 * MAX_SECONDS_UNKNOWN * sample_rate as u64);
        let n = (cap as usize).div_ceil(CHUNK_FRAMES).max(1);
        let buf = Arc::new(Self {
            id,
            sample_rate,
            chunks: (0..n).map(|_| OnceLock::new()).collect(),
            announced,
            total: AtomicU64::new(UNKNOWN),
            ready: AtomicU64::new(0),
        });
        let writer = TrackWriter {
            buf: Arc::clone(&buf),
            pending: Vec::with_capacity(CHUNK_FRAMES * 2),
            next: 0,
        };
        (buf, writer)
    }

    /// Construit une piste complète depuis des échantillons stéréo entrelacés.
    pub fn from_interleaved(id: u64, sample_rate: u32, samples: &[f32]) -> Arc<Self> {
        let (buf, mut w) = Self::new(id, sample_rate, Some(samples.len() as u64 / 2));
        w.push_interleaved(samples);
        w.finish();
        buf
    }

    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    /// Longueur exacte, `None` tant que le décodage continue.
    pub fn total_frames(&self) -> Option<u64> {
        match self.total.load(Ordering::Acquire) {
            UNKNOWN => None,
            n => Some(n),
        }
    }
    /// Meilleure estimation de la longueur, pour l'affichage.
    pub fn display_frames(&self) -> u64 {
        self.total_frames()
            .or(self.announced)
            .unwrap_or_else(|| self.ready_frames())
    }
    pub fn ready_frames(&self) -> u64 {
        self.ready.load(Ordering::Acquire)
    }

    /// Lit une trame. Hors de la piste : silence. `None` = pas encore décodée.
    #[inline]
    pub fn frame(&self, i: i64) -> Option<[f32; 2]> {
        if i < 0 || i as u64 >= self.total.load(Ordering::Acquire) {
            return Some([0.0; 2]);
        }
        let i = i as usize;
        let chunk = self.chunks.get(i >> CHUNK_SHIFT)?.get()?;
        let o = (i & (CHUNK_FRAMES - 1)) * 2;
        Some([*chunk.get(o)?, *chunk.get(o + 1)?])
    }

    /// Lecture interpolée (Hermite cubique, 4 points) à une position fractionnaire.
    #[inline]
    pub fn read(&self, pos: f64) -> Option<[f32; 2]> {
        let base = pos.floor();
        let t = (pos - base) as f32;
        let i = base as i64;
        let (p0, p1, p2, p3) = (
            self.frame(i - 1)?,
            self.frame(i)?,
            self.frame(i + 1)?,
            self.frame(i + 2)?,
        );
        Some(std::array::from_fn(|c| {
            let c1 = 0.5 * (p2[c] - p0[c]);
            let c2 = p0[c] - 2.5 * p1[c] + 2.0 * p2[c] - 0.5 * p3[c];
            let c3 = 0.5 * (p3[c] - p0[c]) + 1.5 * (p1[c] - p2[c]);
            ((c3 * t + c2) * t + c1) * t + p1[c]
        }))
    }
}

/// Côté écriture d'un [`TrackBuffer`]. Unique et non clonable : un seul thread décode.
#[derive(Debug)]
pub struct TrackWriter {
    buf: Arc<TrackBuffer>,
    pending: Vec<f32>,
    next: usize,
}

impl TrackWriter {
    /// Ajoute des trames stéréo entrelacées. Renvoie `false` si la capacité est atteinte.
    pub fn push_interleaved(&mut self, mut samples: &[f32]) -> bool {
        while !samples.is_empty() {
            if self.next >= self.buf.chunks.len() {
                return false;
            }
            let n = (CHUNK_FRAMES * 2 - self.pending.len()).min(samples.len());
            // Un WAV flottant peut contenir des NaN : on assainit ici, hors du thread audio.
            self.pending.extend(
                samples[..n]
                    .iter()
                    .map(|s| if s.is_finite() { *s } else { 0.0 }),
            );
            samples = &samples[n..];
            if self.pending.len() == CHUNK_FRAMES * 2 {
                self.publish();
            }
        }
        true
    }

    fn publish(&mut self) {
        let chunk = std::mem::replace(&mut self.pending, Vec::with_capacity(CHUNK_FRAMES * 2));
        let frames = chunk.len() as u64 / 2;
        if let Some(slot) = self.buf.chunks.get(self.next) {
            let _ = slot.set(chunk.into_boxed_slice());
            self.next += 1;
            self.buf.ready.fetch_add(frames, Ordering::Release);
        }
    }

    /// Publie le reliquat et fixe la longueur définitive.
    pub fn finish(mut self) {
        self.finish_inner();
    }

    fn finish_inner(&mut self) {
        if self.buf.total_frames().is_none() {
            if self.pending.len() >= 2 {
                self.publish();
            }
            let n = self.buf.ready.load(Ordering::Acquire);
            self.buf.total.store(n, Ordering::Release);
        }
    }
}

impl Drop for TrackWriter {
    /// Si le décodage s'interrompt, la piste se termine là où il s'est arrêté : le deck ne reste
    /// pas bloqué à attendre des données qui n'arriveront jamais.
    fn drop(&mut self) {
        self.finish_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progressive_read_and_bounds() {
        let (buf, mut w) = TrackBuffer::new(1, 44_100, None);
        assert_eq!(buf.frame(0), None, "rien n'est décodé");
        w.push_interleaved(&vec![0.5; CHUNK_FRAMES * 2]);
        assert_eq!(buf.frame(10), Some([0.5, 0.5]));
        assert_eq!(buf.frame(CHUNK_FRAMES as i64), None);
        w.push_interleaved(&[0.25, f32::NAN]);
        drop(w);
        assert_eq!(buf.total_frames(), Some(CHUNK_FRAMES as u64 + 1));
        assert_eq!(buf.frame(CHUNK_FRAMES as i64), Some([0.25, 0.0]));
        assert_eq!(buf.frame(-1), Some([0.0, 0.0]));
        assert_eq!(buf.frame(i64::MAX), Some([0.0, 0.0]));
    }

    #[test]
    fn hermite_interpolates_a_sine_accurately() {
        let f = |i: f64| (i * 0.05).sin() as f32;
        let s: Vec<f32> = (0..1000).flat_map(|i| [f(i as f64); 2]).collect();
        let t = TrackBuffer::from_interleaved(1, 44_100, &s);
        for k in 0..900 {
            let p = 10.0 + k as f64 * 1.037;
            let got = t.read(p).map(|x| x[0]).unwrap_or(9.0);
            assert!((got - f(p)).abs() < 1e-4);
        }
    }
}
