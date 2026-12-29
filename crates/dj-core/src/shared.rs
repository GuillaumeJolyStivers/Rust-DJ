//! État publié par le moteur : lecture seule pour l'UI et les LED.
//!
//! Chaque champ est atomique individuellement. Une lecture peut donc mélanger deux callbacks
//! successifs, ce qui est sans conséquence pour de l'affichage et évite tout verrou.

use crate::command::HOT_CUES;
use crate::params::{DeckId, Params};
use crate::rt::{AtomicF32, AtomicF64, SeqCell};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct DeckState {
    pub(crate) track_id: AtomicU64,
    pub(crate) playing: AtomicBool,
    /// Lecture tenue par le bouton CUE.
    pub(crate) previewing: AtomicBool,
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

/// Relie les trames du moteur à l'heure où elles sortent de la carte son.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackMark {
    /// Trames calculées avant ce callback.
    pub frame: u64,
    /// Sortie prévue de cette trame, sans le retard ajouté par le moteur. Secondes depuis
    /// [`PlaybackClock::epoch`].
    pub heard: f64,
}

#[derive(Debug)]
pub struct PlaybackClock {
    epoch: Instant,
    cell: SeqCell<2>,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self { epoch: Instant::now(), cell: SeqCell::default() }
    }
}

impl PlaybackClock {
    pub fn epoch(&self) -> Instant {
        self.epoch
    }
    /// Secondes depuis [`Self::epoch`].
    pub fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }
    /// Dernier callback. `None` tant que la sortie n'a pas démarré.
    pub fn mark(&self) -> Option<PlaybackMark> {
        self.cell.load().map(|[frame, t]| PlaybackMark { frame, heard: f64::from_bits(t) })
    }
    pub(crate) fn publish(&self, frame: u64, at: Instant, latency: Duration) {
        let t = at.saturating_duration_since(self.epoch) + latency;
        self.cell.store([frame, t.as_secs_f64().to_bits()]);
    }
}

#[derive(Debug, Default)]
pub struct Shared {
    pub params: Params,
    pub(crate) decks: [DeckState; 2],
    pub(crate) master_vu: [AtomicF32; 2],
    pub(crate) starved: AtomicU64,
    pub(crate) sample_rate: AtomicU32,
    pub clock: PlaybackClock,
    /// Trames calculées, puis position en temps musicaux de chaque deck à cet instant (NaN sans
    /// grille).
    pub(crate) beats: SeqCell<3>,
    /// Retard appliqué au mix, en secondes.
    pub(crate) delay: AtomicF32,
    /// Seul moteur autorisé à publier ici. Change quand un successeur remplace un moteur perdu.
    pub(crate) owner: AtomicU64,
}

impl Shared {
    pub fn deck(&self, d: DeckId) -> &DeckState {
        &self.decks[d.index()]
    }
    pub fn master_vu(&self) -> [f32; 2] {
        [self.master_vu[0].load(), self.master_vu[1].load()]
    }
    /// Taux de sortie du moteur, en Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed)
    }
    /// Position musicale des decks, avec le nombre de trames calculées à cet instant. NaN : deck
    /// sans grille.
    pub fn beats(&self) -> Option<(u64, [f64; 2])> {
        self.beats.load().map(|[n, a, b]| (n, [f64::from_bits(a), f64::from_bits(b)]))
    }
    /// Retard réellement appliqué au son de la salle, en secondes.
    pub fn master_delay(&self) -> f32 {
        self.delay.load()
    }
    /// Callbacks où un deck a manqué de données décodées (silence de repli).
    pub fn starved_callbacks(&self) -> u64 {
        self.starved.load(Ordering::Relaxed)
    }
}
