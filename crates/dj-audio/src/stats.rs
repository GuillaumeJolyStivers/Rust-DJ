//! Mesures prises dans le callback audio, sans verrou ni allocation.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// Classes de gigue : [0,1) µs, [1,2), [2,4), … la dernière regroupe tout au-delà de ~260 ms.
const BUCKETS: usize = 20;
/// Le pilote remplit ses buffers d'une traite au démarrage : ces intervalles ne disent rien de
/// la gigue en régime établi.
const WARM_UP: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamStatus {
    Running,
    /// Le système a refusé la priorité temps réel : ça joue, mais les coupures sont probables.
    NoRealtimePriority,
    /// Périphérique débranché ou configuration invalidée : il faut rouvrir une sortie.
    Lost,
}

#[derive(Debug, Default)]
pub struct StreamStats {
    callbacks: AtomicU64,
    frames: AtomicU64,
    last_frames: AtomicU64,
    /// Charge moyenne glissante, en millionièmes du budget.
    load_ppm: AtomicU64,
    max_ns: AtomicU64,
    overruns: AtomicU64,
    xruns: AtomicU64,
    jitter: [AtomicU64; BUCKETS],
    status: AtomicU8,
}

impl StreamStats {
    /// Un callback de `frames` trames, dont le calcul a duré `spent`. `gap` : temps écoulé
    /// depuis le début du précédent.
    pub(crate) fn record(&self, frames: u64, sr: u32, spent: Duration, gap: Option<Duration>) {
        let budget = (frames * 1_000_000_000 / sr.max(1) as u64).max(1);
        let spent = spent.as_nanos() as u64;
        let count = self.callbacks.fetch_add(1, Relaxed);
        self.frames.fetch_add(frames, Relaxed);
        let previous = self.last_frames.swap(frames, Relaxed);
        self.max_ns.fetch_max(spent, Relaxed);
        if spent > budget {
            self.overruns.fetch_add(1, Relaxed);
        }
        let old = self.load_ppm.load(Relaxed);
        self.load_ppm.store((old * 31 + spent * 1_000_000 / budget) / 32, Relaxed);
        if let Some(gap) = gap.filter(|_| count >= WARM_UP) {
            // Le buffer précédent fixe l'intervalle attendu avant ce callback.
            let expected = previous * 1_000_000_000 / sr.max(1) as u64;
            let us = (gap.as_nanos() as u64).abs_diff(expected) / 1000;
            let b = (u64::BITS - us.leading_zeros()) as usize;
            self.jitter[b.min(BUCKETS - 1)].fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn driver_xrun(&self) {
        self.xruns.fetch_add(1, Relaxed);
    }

    pub(crate) fn set_status(&self, s: StreamStatus) {
        // `fetch_max` : un flux perdu le reste.
        self.status.fetch_max(s as u8, Relaxed);
    }
    pub fn status(&self) -> StreamStatus {
        match self.status.load(Relaxed) {
            0 => StreamStatus::Running,
            1 => StreamStatus::NoRealtimePriority,
            _ => StreamStatus::Lost,
        }
    }

    pub fn callbacks(&self) -> u64 {
        self.callbacks.load(Relaxed)
    }
    pub fn frames(&self) -> u64 {
        self.frames.load(Relaxed)
    }
    pub fn last_buffer_frames(&self) -> u64 {
        self.last_frames.load(Relaxed)
    }
    /// Part du budget de calcul utilisée, 1.0 = saturation.
    pub fn load(&self) -> f32 {
        self.load_ppm.load(Relaxed) as f32 / 1e6
    }
    pub fn max_callback(&self) -> Duration {
        Duration::from_nanos(self.max_ns.load(Relaxed))
    }
    /// Callbacks dont le calcul a dépassé la durée du buffer.
    pub fn overruns(&self) -> u64 {
        self.overruns.load(Relaxed)
    }
    /// Coupures signalées par le pilote.
    pub fn xruns(&self) -> u64 {
        self.xruns.load(Relaxed)
    }
    /// Borne supérieure, en µs, de la gigue d'arrivée des callbacks au quantile `q`.
    pub fn jitter_us(&self, q: f64) -> u64 {
        let h: [u64; BUCKETS] = std::array::from_fn(|i| self.jitter[i].load(Relaxed));
        let total: u64 = h.iter().sum();
        let mut acc = 0;
        for (i, n) in h.iter().enumerate() {
            acc += n;
            if total > 0 && acc as f64 >= q * total as f64 {
                return 1 << i;
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_load_jitter_and_overruns() {
        let s = StreamStats::default();
        let ms = Duration::from_millis;
        s.record(480, 48_000, ms(1), None); // budget : 10 ms
        for _ in 0..99 {
            s.record(480, 48_000, ms(1), Some(ms(10)));
        }
        s.record(480, 48_000, ms(12), Some(ms(13)));
        assert_eq!((s.callbacks(), s.overruns()), (101, 1));
        assert_eq!(s.jitter_us(0.5), 1);
        assert!((3000..=4096).contains(&s.jitter_us(1.0)));
        assert_eq!(s.max_callback(), ms(12));
    }

    #[test]
    fn a_lost_stream_stays_lost() {
        let s = StreamStats::default();
        s.set_status(StreamStatus::Lost);
        s.set_status(StreamStatus::NoRealtimePriority);
        assert_eq!(s.status(), StreamStatus::Lost);
    }
}
