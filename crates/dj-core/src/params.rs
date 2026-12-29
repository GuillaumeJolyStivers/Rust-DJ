//! Paramètres continus (potards, faders) partagés par atomiques.
//!
//! Pourquoi des atomiques plutôt que la file de commandes ? Un fader MIDI émet des centaines de
//! valeurs par seconde dont seule **la dernière** compte. Avec des atomiques, rien ne peut saturer,
//! et UI et MIDI peuvent écrire le même paramètre sans se coordonner.
//!
//! Le moteur lit les cibles une fois par callback, puis les lisse à l'échantillon : aucune marche
//! d'escalier audible, quelle que soit la taille de buffer.

use crate::rt::AtomicF32;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeckId {
    A,
    B,
}

impl DeckId {
    pub const ALL: [DeckId; 2] = [DeckId::A, DeckId::B];
    pub const fn index(self) -> usize {
        match self {
            DeckId::A => 0,
            DeckId::B => 1,
        }
    }
    pub const fn other(self) -> DeckId {
        match self {
            DeckId::A => DeckId::B,
            DeckId::B => DeckId::A,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeckParam {
    /// Fader de voie, 0..1.
    Volume,
    /// Gain d'entrée en dB, -12..+12.
    Trim,
    /// Bandes d'EQ : -1 = coupure totale, 0 = neutre, +1 = +6 dB.
    EqLow,
    EqMid,
    EqHigh,
    /// Filtre à un bouton : négatif = passe-bas, positif = passe-haut, 0 = neutre.
    Filter,
    /// Rapport de vitesse, 1.0 = original. Change aussi la hauteur (pas de key-lock en V1).
    Tempo,
}

const DECK_PARAMS: usize = 7;
const GLOBAL_PARAMS: usize = 4;
const PARAM_COUNT: usize = GLOBAL_PARAMS + 2 * DECK_PARAMS;

/// Course du fader de tempo (UI et MIDI) : ±8 %.
pub const TEMPO_FADER_RANGE: f32 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParamId {
    /// -1 = deck A seul, +1 = deck B seul.
    Crossfader,
    /// Gain linéaire 0..1.
    MasterGain,
    HeadphoneGain,
    /// 0 = cue seul, 1 = master seul.
    HeadphoneMix,
    Deck(DeckId, DeckParam),
}

impl ParamId {
    const fn index(self) -> usize {
        match self {
            ParamId::Crossfader => 0,
            ParamId::MasterGain => 1,
            ParamId::HeadphoneGain => 2,
            ParamId::HeadphoneMix => 3,
            ParamId::Deck(d, p) => GLOBAL_PARAMS + d.index() * DECK_PARAMS + p as usize,
        }
    }

    /// Bornes absolues acceptées par le moteur.
    pub const fn range(self) -> (f32, f32) {
        match self {
            ParamId::Crossfader => (-1.0, 1.0),
            ParamId::MasterGain | ParamId::HeadphoneGain | ParamId::HeadphoneMix => (0.0, 1.0),
            ParamId::Deck(_, p) => match p {
                DeckParam::Volume => (0.0, 1.0),
                DeckParam::Trim => (-12.0, 12.0),
                DeckParam::EqLow | DeckParam::EqMid | DeckParam::EqHigh | DeckParam::Filter => {
                    (-1.0, 1.0)
                }
                // Plus large que le fader : le SYNC peut avoir besoin d'aller plus loin.
                DeckParam::Tempo => (0.5, 2.0),
            },
        }
    }

    pub const fn default_value(self) -> f32 {
        match self {
            ParamId::Crossfader | ParamId::HeadphoneMix => 0.0,
            ParamId::MasterGain | ParamId::HeadphoneGain => 0.8,
            ParamId::Deck(_, p) => match p {
                DeckParam::Volume | DeckParam::Tempo => 1.0,
                _ => 0.0,
            },
        }
    }

    /// Convertit une position physique 0..1 (MIDI) en valeur du paramètre.
    pub fn from_normalized(self, x: f32) -> f32 {
        let (lo, hi) = match self {
            ParamId::Deck(_, DeckParam::Tempo) => {
                (1.0 - TEMPO_FADER_RANGE, 1.0 + TEMPO_FADER_RANGE)
            }
            _ => self.range(),
        };
        lo + (hi - lo) * x.clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CrossfaderCurve {
    /// Somme des gains = 1 : creux de 3 dB au centre sur des signaux décorrélés.
    Linear = 0,
    /// Somme des puissances = 1 : niveau perçu constant pour deux morceaux différents.
    ConstantPower = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OutputMode {
    /// Master sur 1-2, pas de pré-écoute.
    Stereo = 0,
    /// Câble splitter : gauche = master mono, droite = casque mono.
    SplitCue = 1,
    /// Master sur 1-2, casque sur 3-4 (repli en `Stereo` si moins de 4 canaux).
    MasterAndCue = 2,
}

/// Tous les réglages. Écrits par n'importe quel thread, lus par le moteur.
#[derive(Debug)]
pub struct Params {
    values: [AtomicF32; PARAM_COUNT],
    pfl: [AtomicBool; 2],
    curve: AtomicU8,
    output: AtomicU8,
    /// Retard demandé pour le son de la salle, en secondes.
    master_delay: AtomicF32,
}

impl Default for Params {
    fn default() -> Self {
        let p = Self {
            values: std::array::from_fn(|_| AtomicF32::new(0.0)),
            pfl: [AtomicBool::new(false), AtomicBool::new(false)],
            curve: AtomicU8::new(CrossfaderCurve::ConstantPower as u8),
            output: AtomicU8::new(OutputMode::Stereo as u8),
            master_delay: AtomicF32::new(0.0),
        };
        use DeckParam::*;
        let globals = [
            ParamId::Crossfader,
            ParamId::MasterGain,
            ParamId::HeadphoneGain,
            ParamId::HeadphoneMix,
        ];
        let decks = DeckId::ALL.into_iter().flat_map(|d| {
            [Volume, Trim, EqLow, EqMid, EqHigh, Filter, Tempo].map(|q| ParamId::Deck(d, q))
        });
        for id in globals.into_iter().chain(decks) {
            p.set(id, id.default_value());
        }
        p
    }
}

impl Params {
    pub fn get(&self, id: ParamId) -> f32 {
        self.values[id.index()].load()
    }

    /// Borne la valeur. NaN et infinis sont ignorés : un seul NaN empoisonnerait les filtres.
    pub fn set(&self, id: ParamId, v: f32) {
        if v.is_finite() {
            let (lo, hi) = id.range();
            self.values[id.index()].store(v.clamp(lo, hi));
        }
    }

    pub fn deck(&self, d: DeckId, p: DeckParam) -> f32 {
        self.get(ParamId::Deck(d, p))
    }

    /// Pré-écoute casque (PFL) du deck.
    pub fn pfl(&self, d: DeckId) -> bool {
        self.pfl[d.index()].load(Ordering::Relaxed)
    }
    pub fn set_pfl(&self, d: DeckId, on: bool) {
        self.pfl[d.index()].store(on, Ordering::Relaxed);
    }
    pub fn toggle_pfl(&self, d: DeckId) {
        self.pfl[d.index()].fetch_xor(true, Ordering::Relaxed);
    }

    /// Retard du son de la salle, en secondes. Le casque reste en direct.
    pub fn master_delay(&self) -> f32 {
        self.master_delay.load()
    }
    pub fn set_master_delay(&self, seconds: f32) {
        if seconds.is_finite() {
            self.master_delay.store(seconds.clamp(0.0, crate::dsp::MAX_DELAY_S));
        }
    }

    pub fn curve(&self) -> CrossfaderCurve {
        match self.curve.load(Ordering::Relaxed) {
            0 => CrossfaderCurve::Linear,
            _ => CrossfaderCurve::ConstantPower,
        }
    }
    pub fn set_curve(&self, c: CrossfaderCurve) {
        self.curve.store(c as u8, Ordering::Relaxed);
    }

    pub fn output_mode(&self) -> OutputMode {
        match self.output.load(Ordering::Relaxed) {
            1 => OutputMode::SplitCue,
            2 => OutputMode::MasterAndCue,
            _ => OutputMode::Stereo,
        }
    }
    pub fn set_output_mode(&self, m: OutputMode) {
        self.output.store(m as u8, Ordering::Relaxed);
    }
}
