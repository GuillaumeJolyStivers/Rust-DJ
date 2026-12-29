//! Petits utilitaires liés au thread temps réel.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

/// `f32` atomique (stocké par ses bits). Sans verrou sur toutes les cibles supportées.
#[derive(Debug, Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub const fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// `f64` atomique, pour les positions de lecture.
#[derive(Debug, Default)]
pub struct AtomicF64(AtomicU64);

impl AtomicF64 {
    pub const fn new(v: f64) -> Self {
        Self(AtomicU64::new(v.to_bits()))
    }
    pub fn load(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn store(&self, v: f64) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// Quelques valeurs publiées ensemble, sans verrou (seqlock sur atomiques, sans `unsafe`).
///
/// **Un seul écrivain**, qui n'attend jamais. Un lecteur qui tombe pendant une écriture recommence.
#[derive(Debug)]
pub struct SeqCell<const N: usize> {
    seq: AtomicU32,
    words: [AtomicU64; N],
}

impl<const N: usize> Default for SeqCell<N> {
    fn default() -> Self {
        Self { seq: AtomicU32::new(0), words: std::array::from_fn(|_| AtomicU64::new(0)) }
    }
}

impl<const N: usize> SeqCell<N> {
    pub fn store(&self, v: [u64; N]) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        for (a, w) in self.words.iter().zip(v) {
            a.store(w, Ordering::Relaxed);
        }
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    /// `None` si rien n'a été publié, ou si l'écrivain est interrompu en pleine écriture.
    pub fn load(&self) -> Option<[u64; N]> {
        for _ in 0..64 {
            let before = self.seq.load(Ordering::Acquire);
            if before == 0 {
                return None;
            }
            if before & 1 == 0 {
                let v = std::array::from_fn(|i| self.words[i].load(Ordering::Relaxed));
                fence(Ordering::Acquire);
                if self.seq.load(Ordering::Relaxed) == before {
                    return Some(v);
                }
            }
            std::hint::spin_loop();
        }
        None
    }
}

/// Active « flush-to-zero » sur le thread courant.
///
/// Les queues de filtres IIR tendent vers des nombres dénormalisés, dont le calcul peut coûter
/// des dizaines de fois plus cher : c'est une cause classique d'underrun *pendant les silences*.
/// À appeler depuis le thread audio, car ce réglage est propre à chaque thread.
pub fn enable_flush_to_zero() {
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr: u32 = 0;
        // SAFETY: SSE est garanti sur x86_64 ; on ne modifie que les bits FTZ (15) et DAZ (6).
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags));
            csr |= (1 << 15) | (1 << 6);
            std::arch::asm!("ldmxcsr [{}]", in(reg) &csr, options(nostack, preserves_flags));
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let mut fpcr: u64;
        // SAFETY: FPCR est accessible en mode utilisateur ; on ne modifie que le bit FZ (24).
        unsafe {
            std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack, preserves_flags));
            fpcr |= 1 << 24;
            std::arch::asm!("msr fpcr, {}", in(reg) fpcr, options(nomem, nostack, preserves_flags));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn readers_never_see_a_torn_value() {
        let (cell, stop) = (SeqCell::<8>::default(), AtomicBool::new(false));
        assert_eq!(cell.load(), None);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        if let Some(v) = cell.load() {
                            assert!(v.iter().all(|x| *x == v[0]), "mélange : {v:?}");
                        }
                    }
                });
            }
            for i in 0..200_000 {
                cell.store([i; 8]);
            }
            stop.store(true, Ordering::Relaxed);
        });
    }
}
