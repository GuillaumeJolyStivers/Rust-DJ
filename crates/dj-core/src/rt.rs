//! Petits utilitaires liés au thread temps réel.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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
