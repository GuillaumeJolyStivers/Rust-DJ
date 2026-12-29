//! Cœur du logiciel de DJ : moteur de mixage, DSP et analyse.
//!
//! Cette crate ne fait **aucune E/S** : ni fichier, ni périphérique, ni UI. Elle se teste donc
//! entièrement hors ligne, en rendant de l'audio dans un tableau.
//!
//! # Invariants temps réel
//!
//! Tout ce qui est appelé depuis [`Engine::process`] respecte ces règles :
//!
//! 1. **Aucune allocation ni libération.** Les buffers sont alloués dans [`Engine::new`]. Les pistes
//!    déchargées repartent vers un thread normal via une file « garbage » (voir [`Reclaimer`]).
//!    Vérifié par `tests/no_alloc.rs`.
//! 2. **Aucun verrou, aucun appel système.** Paramètres continus : atomiques. Événements : files SPSC.
//! 3. **Travail borné.** Nombre de commandes par callback plafonné, aucune boucle dépendant de la
//!    longueur d'une piste.
//! 4. **Aucune panique attendue.** Donnée absente = silence, jamais `unwrap()`.

pub mod analysis;
pub mod command;
pub mod deck;
pub mod dsp;
pub mod engine;
pub mod params;
pub mod rt;
pub mod shared;
pub mod track;

pub use analysis::{BeatGrid, Waveform};
pub use command::{Command, DeckCommand, HOT_CUES};
pub use engine::{Controller, Engine, EngineHandles, MasterTap, QueueFull, Reclaimer};
pub use params::{CrossfaderCurve, DeckId, DeckParam, OutputMode, ParamId, Params};
pub use shared::{DeckState, PlaybackClock, PlaybackMark, Shared};
pub use track::{TrackBuffer, TrackWriter};
