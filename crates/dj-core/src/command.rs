//! Événements discrets envoyés au moteur par file SPSC.
//!
//! À la différence des paramètres continus (voir [`crate::params`]), aucun ne doit être perdu et
//! leur ordre compte. L'ordre n'est garanti qu'au sein d'une même source (UI ou MIDI).

use crate::analysis::BeatGrid;
use crate::params::DeckId;
use crate::track::TrackBuffer;
use std::sync::Arc;

pub const HOT_CUES: usize = 8;

/// Les positions sont en trames de la piste, à son propre taux d'échantillonnage.
#[derive(Debug, Clone)]
pub enum DeckCommand {
    /// Charge une piste. L'ancienne est renvoyée au [`crate::Reclaimer`] pour libération.
    Load(Arc<TrackBuffer>),
    /// Grille rythmique issue de l'analyse. Ignorée si `track_id` n'est plus la piste chargée.
    SetBeatGrid { track_id: u64, grid: Option<BeatGrid> },
    TogglePlay,
    Play,
    Pause,
    /// Bouton CUE façon platine : pose le point, y revient, ou pré-écoute tant qu'il est tenu.
    CuePress,
    CueRelease,
    Seek(f64),
    /// Déplacement en temps (négatif = arrière).
    SeekBeats(f64),
    /// Appelle le hot cue, ou le pose s'il est vide.
    HotCue(u8),
    /// Fixe ou efface un hot cue (restauration depuis la bibliothèque).
    SetHotCue(u8, Option<f64>),
    LoopIn,
    LoopOut,
    /// Active ou désactive la boucle déjà définie.
    LoopToggle,
    /// Boucle de N temps, calée sur la grille.
    LoopBeats(f64),
    /// Multiplie la longueur de la boucle (0.5 ou 2).
    LoopScale(f64),
    /// Cale tempo et phase sur l'autre deck, une fois.
    Sync,
    /// Main posée sur ou retirée du plateau.
    JogTouch(bool),
    /// Rotation du plateau, en secondes d'audio. Scratch si touché, sinon pitch-bend.
    JogMove(f32),
}

#[derive(Debug, Clone)]
pub struct Command {
    pub deck: DeckId,
    pub kind: DeckCommand,
}
