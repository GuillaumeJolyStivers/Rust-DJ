//! Raccourcis clavier. Seules des touches placées au même endroit en AZERTY et QWERTY sont
//! utilisées.

use dj_core::{DeckCommand, DeckId};
use eframe::egui::Key;

pub const HELP: &[(&str, &str, &str)] = &[
    ("Lecture / pause", "S", "K"),
    ("Cue (maintenir)", "D", "J"),
    ("Sync", "F", "H"),
    ("Hot cues 1 et 2", "E  R", "I  O"),
    ("Boucle de 4 temps", "X", "N"),
    ("Activer / quitter la boucle", "C", "B"),
    ("Pré-écoute casque", "T", "Y"),
    ("Charger la sélection", "F1", "F2"),
    ("Crossfader", "←", "→"),
    ("Parcourir la bibliothèque", "↑", "↓"),
];

/// Touches CUE, traitées à part car elles réagissent aussi au relâchement.
pub const CUE: [(Key, DeckId); 2] = [(Key::D, DeckId::A), (Key::J, DeckId::B)];
pub const PFL: [(Key, DeckId); 2] = [(Key::T, DeckId::A), (Key::Y, DeckId::B)];
pub const LOAD: [(Key, DeckId); 2] = [(Key::F1, DeckId::A), (Key::F2, DeckId::B)];

pub fn commands() -> [(Key, DeckId, DeckCommand); 12] {
    use DeckCommand::*;
    use DeckId::*;
    [
        (Key::S, A, TogglePlay),
        (Key::K, B, TogglePlay),
        (Key::F, A, Sync),
        (Key::H, B, Sync),
        (Key::E, A, HotCue(0)),
        (Key::R, A, HotCue(1)),
        (Key::I, B, HotCue(0)),
        (Key::O, B, HotCue(1)),
        (Key::X, A, LoopBeats(4.0)),
        (Key::N, B, LoopBeats(4.0)),
        (Key::C, A, LoopToggle),
        (Key::B, B, LoopToggle),
    ]
}
