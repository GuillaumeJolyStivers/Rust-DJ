//! État publié par le moteur : lecture seule pour l'UI et les LED.
//!
//! Chaque champ est atomique individuellement. Une lecture peut donc mélanger deux callbacks
//! successifs, ce qui est sans conséquence pour de l'affichage et évite tout verrou.

use crate::command::HOT_CUES;
use crate::params::{DeckId, Params};
use crate::rt::{AtomicF32, AtomicF64};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Debug, Default)]
pub struct DeckState {
    pub(crate) track_id: AtomicU64,
    pub(crate) playing: AtomicBool,
    pub(crate) position: AtomicF64,
    pub(crate) cue: AtomicF64,
    pub(crate) loop_start: AtomicF64,
    pub(crate) loop_end: AtomicF64,
    pub(crate) loop_active: AtomicBool,
    /// Négatif = vide.
    pub(crate) hot_cues: [AtomicF64; HOT_CUES],
    pub(crate) bpm: AtomicF32,
    pub(crate) vu: [AtomicF32; 2],
}

impl DeckState {
    /// Identifiant de la piste chargée, 0 si aucune.
    pub fn track_id(&self) -> u64 {
        self.track_id.load(Ordering::Relaxed)
    }
    pub fn playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }
    pub fn position(&self) -> f64 {
        self.position.load()
    }
    pub fn cue(&self) -> f64 {
        self.cue.load()
    }
    pub fn loop_active(&self) -> bool {
        self.loop_active.load(Ordering::Relaxed)
    }
    /// Bornes de la boucle si elle est définie, active ou non.
    pub fn loop_range(&self) -> Option<(f64, f64)> {
        let (s, e) = (self.loop_start.load(), self.loop_end.load());
        (e > s).then_some((s, e))
    }
    pub fn hot_cue(&self, i: usize) -> Option<f64> {
        self.hot_cues.get(i).map(|c| c.load()).filter(|p| *p >= 0.0)
    }
    /// BPM effectif, tempo compris. 0 si inconnu.
    pub fn bpm(&self) -> f32 {
        self.bpm.load()
    }
    /// Crêtes gauche et droite, post-EQ et pré-fader.
    pub fn vu(&self) -> [f32; 2] {
        [self.vu[0].load(), self.vu[1].load()]
    }
}

#[derive(Debug, Default)]
pub struct Shared {
    pub params: Params,
    pub(crate) decks: [DeckState; 2],
    pub(crate) master_vu: [AtomicF32; 2],
    pub(crate) starved: AtomicU64,
}

impl Shared {
    pub fn deck(&self, d: DeckId) -> &DeckState {
        &self.decks[d.index()]
    }
    pub fn master_vu(&self) -> [f32; 2] {
        [self.master_vu[0].load(), self.master_vu[1].load()]
    }
    /// Callbacks où un deck a manqué de données décodées (silence de repli).
    pub fn starved_callbacks(&self) -> u64 {
        self.starved.load(Ordering::Relaxed)
    }
}
