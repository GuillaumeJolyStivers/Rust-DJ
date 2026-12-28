//! Contrôleurs MIDI : mapping TOML, jogwheels, prise en main douce et retour LED.
//!
//! Le thread MIDI parle **directement** au moteur par sa propre file, sans passer par l'UI : la
//! latence d'un bouton ne dépend pas du taux d'affichage.

pub mod device;
pub mod led;
pub mod mapping;
pub mod translate;

pub use device::{MidiError, MidiHub};
pub use mapping::{Mapping, MappingError};
