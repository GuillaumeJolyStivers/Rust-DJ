//! Analyse hors ligne (jamais sur le thread audio) : tempo, grille rythmique, forme d'onde.

mod beat;
mod waveform;

pub use beat::{BeatGrid, detect_beat_grid};
pub use waveform::{BASE_BIN_FRAMES, WaveBin, Waveform};
