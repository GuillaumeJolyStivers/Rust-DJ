//! Format des fichiers de mapping. Exemples commentés dans `mappings/`.

use dj_core::{DeckId, HOT_CUES};
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum MappingError {
    #[error("syntaxe : {0}")]
    Toml(#[from] toml::de::Error),
    #[error("entrée n°{index} ({what}) : {problem}")]
    Invalid { what: &'static str, index: usize, problem: &'static str },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub name: String,
    /// Le mapping s'applique aux ports dont le nom contient l'un de ces textes.
    /// Liste vide : mapping de repli, accepté par tous.
    #[serde(default)]
    pub ports: Vec<String>,
    /// Un potard n'agit qu'après avoir rejoint la valeur courante, ce qui évite les sauts.
    #[serde(default = "yes")]
    pub soft_takeover: bool,
    #[serde(default, rename = "control")]
    pub controls: Vec<Control>,
    #[serde(default, rename = "led")]
    pub leds: Vec<Led>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Note,
    Cc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Deck {
    A,
    B,
}

impl From<Deck> for DeckId {
    fn from(d: Deck) -> Self {
        match d {
            Deck::A => DeckId::A,
            Deck::B => DeckId::B,
        }
    }
}

/// Codage des valeurs d'une commande `cc`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Encoding {
    /// 0..127 (ou 14 bits avec `lsb`). Pour un jog : position absolue qui reboucle.
    #[default]
    Absolute,
    /// 1, 2, 3… en avant ; 127, 126… en arrière.
    TwosComplement,
    /// 65, 66… en avant ; 63, 62… en arrière.
    Offset64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    // Boutons
    Play,
    Cue,
    Sync,
    Pfl,
    HotCue,
    LoopIn,
    LoopOut,
    LoopToggle,
    LoopBeats,
    LoopHalve,
    LoopDouble,
    BeatJump,
    JogTouch,
    // Encodeur
    Jog,
    // Potards et faders
    Volume,
    Trim,
    EqLow,
    EqMid,
    EqHigh,
    Filter,
    Tempo,
    Crossfader,
    MasterGain,
    HeadphoneGain,
    HeadphoneMix,
}

impl Action {
    fn is_global(self) -> bool {
        matches!(
            self,
            Action::Crossfader | Action::MasterGain | Action::HeadphoneGain | Action::HeadphoneMix
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub kind: Kind,
    /// Canal MIDI, de 1 à 16.
    pub channel: u8,
    pub number: u8,
    /// Numéro du CC de poids faible, pour les commandes 14 bits.
    pub lsb: Option<u8>,
    pub action: Action,
    /// Obligatoire, sauf pour les actions globales.
    pub deck: Option<Deck>,
    /// Hot cue : 1 à 8. Boucle et saut : nombre de temps.
    pub arg: Option<f64>,
    #[serde(default)]
    pub encoding: Encoding,
    #[serde(default)]
    pub invert: bool,
    /// Jog : nombre de pas par tour.
    #[serde(default = "default_ticks")]
    pub ticks_per_turn: f32,
}

fn default_ticks() -> f32 {
    720.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LedState {
    Playing,
    Loaded,
    Pfl,
    Loop,
    HotCue,
    /// Niveau du deck, de 0 à 127.
    Vu,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Led {
    pub state: LedState,
    pub deck: Deck,
    pub arg: Option<u8>,
    pub kind: Kind,
    pub channel: u8,
    pub number: u8,
    #[serde(default = "full")]
    pub on: u8,
    #[serde(default)]
    pub off: u8,
}

fn full() -> u8 {
    127
}

impl Mapping {
    pub fn parse(text: &str) -> Result<Self, MappingError> {
        let m: Mapping = toml::from_str(text)?;
        for (i, c) in m.controls.iter().enumerate() {
            c.check().map_err(|problem| MappingError::Invalid {
                what: "control",
                index: i + 1,
                problem,
            })?;
        }
        for (i, l) in m.leds.iter().enumerate() {
            l.check().map_err(|problem| MappingError::Invalid {
                what: "led",
                index: i + 1,
                problem,
            })?;
        }
        Ok(m)
    }

    /// Mappings fournis avec le logiciel, du plus spécifique au plus générique.
    pub fn builtin() -> Vec<Self> {
        [include_str!("../mappings/ddj-400.toml"), include_str!("../mappings/generic.toml")]
            .into_iter()
            .filter_map(|t| Self::parse(t).ok())
            .collect()
    }

    pub fn matches(&self, port: &str) -> bool {
        let port = port.to_lowercase();
        self.ports.is_empty() || self.ports.iter().any(|p| port.contains(&p.to_lowercase()))
    }
}

fn check_address(channel: u8, number: u8) -> Result<(), &'static str> {
    if !(1..=16).contains(&channel) {
        return Err("`channel` doit être compris entre 1 et 16");
    }
    if number > 127 {
        return Err("`number` doit être compris entre 0 et 127");
    }
    Ok(())
}

fn valid_slot(n: f64) -> bool {
    n.fract() == 0.0 && (1.0..=HOT_CUES as f64).contains(&n)
}

impl Control {
    fn check(&self) -> Result<(), &'static str> {
        check_address(self.channel, self.number)?;
        if self.lsb.is_some_and(|n| n > 127) {
            return Err("`lsb` doit être compris entre 0 et 127");
        }
        if self.lsb.is_some() && (self.kind != Kind::Cc || self.encoding != Encoding::Absolute) {
            return Err("`lsb` exige kind = \"cc\" et un codage absolu");
        }
        if self.deck.is_none() && !self.action.is_global() {
            return Err("`deck` est obligatoire pour cette action");
        }
        if self.action == Action::Jog && (self.ticks_per_turn.is_nan() || self.ticks_per_turn <= 0.0) {
            return Err("`ticks_per_turn` doit être positif");
        }
        match self.action {
            Action::HotCue if !self.arg.is_some_and(valid_slot) => {
                Err("`arg` doit être un numéro de hot cue, de 1 à 8")
            }
            Action::LoopBeats if !self.arg.is_some_and(|a| a.is_finite() && a > 0.0) => {
                Err("`arg` doit être un nombre de temps positif")
            }
            Action::BeatJump if !self.arg.is_some_and(f64::is_finite) => {
                Err("`arg` doit être un nombre de temps")
            }
            _ => Ok(()),
        }
    }
}

impl Led {
    fn check(&self) -> Result<(), &'static str> {
        check_address(self.channel, self.number)?;
        if self.on > 127 || self.off > 127 {
            return Err("`on` et `off` doivent être compris entre 0 et 127");
        }
        if self.state == LedState::HotCue && !self.arg.is_some_and(|a| valid_slot(a as f64)) {
            return Err("`arg` doit être un numéro de hot cue, de 1 à 8");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_mappings_are_valid() {
        assert_eq!(Mapping::builtin().len(), 2);
        assert!(Mapping::builtin()[0].matches("PIONEER DDJ-400 MIDI 1"));
        assert!(!Mapping::builtin()[0].matches("Launchpad"));
        assert!(Mapping::builtin()[1].matches("Launchpad"));
    }

    #[test]
    fn mistakes_are_explained() {
        let e = |body: &str| {
            Mapping::parse(&format!("name='x'\n{body}")).map_err(|e| e.to_string()).unwrap_err()
        };
        assert!(e("[[control]]\nkind='note'\nchannel=0\nnumber=1\naction='play'\ndeck='A'").contains("channel"));
        assert!(e("[[control]]\nkind='note'\nchannel=1\nnumber=1\naction='play'").contains("deck"));
        assert!(e("[[control]]\nkind='note'\nchannel=1\nnumber=1\naction='hot-cue'\ndeck='A'\narg=9").contains("hot cue"));
        assert!(e("[[control]]\nkind='note'\nchannel=1\nnumber=1\naction='plya'\ndeck='A'").contains("plya"));
        assert!(e("typo=1").contains("typo"));
    }
}
