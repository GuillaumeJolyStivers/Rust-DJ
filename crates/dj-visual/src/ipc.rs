//! Messages entre l'application, qui joue le son, et le processus des visuels.
//!
//! Deux tubes anonymes : ni réseau, ni mémoire partagée. Un message abîmé ferme la liaison, ce qui
//! arrête le processus des visuels ; l'application le relance.

use crate::audio_bridge::AudioFeatures;
use crate::benchmark::Report;
use crate::quality_manager::{Profile, Quality};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

const FEATURES: u8 = 1;
const COMMAND: u8 = 2;
const MAX_LEN: usize = 4096;

/// Ordres de l'application.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Recalibrate,
    /// Essaie tous les paliers et répond par [`FromChild::Report`].
    Benchmark,
    /// Impose un palier.
    Quality(Quality),
    /// Avance de l'image, en secondes : compense un écran ou un projecteur lent.
    Advance(f32),
    /// Provoque un plantage, pour essayer la surveillance.
    Crash,
    /// Provoque un blocage, pour essayer la surveillance.
    Hang,
}

/// Vers le processus des visuels.
#[derive(Clone, Debug)]
pub enum ToChild {
    Features(Box<AudioFeatures>),
    Command(Command),
}

impl ToChild {
    /// `now` : heure d'envoi, qui permet à l'autre côté de caler son horloge sur la nôtre.
    pub fn write(&self, out: &mut impl Write, now: f64) -> io::Result<()> {
        let json;
        let (kind, body): (u8, &[u8]) = match self {
            Self::Features(f) => (FEATURES, bytemuck::bytes_of(&**f)),
            Self::Command(c) => {
                json = serde_json::to_vec(c)?;
                (COMMAND, &json)
            }
        };
        // Un seul appel d'écriture par message.
        let mut m = Vec::with_capacity(body.len() + 11);
        m.push(kind);
        m.extend_from_slice(&(body.len() as u16).to_le_bytes());
        m.extend_from_slice(&now.to_le_bytes());
        m.extend_from_slice(body);
        out.write_all(&m)
    }

    /// Renvoie le message et son heure d'envoi.
    pub fn read(input: &mut impl Read) -> io::Result<(Self, f64)> {
        let mut head = [0; 11];
        input.read_exact(&mut head)?;
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
        let len = u16::from_le_bytes([head[1], head[2]]) as usize;
        if len > MAX_LEN {
            return Err(bad("message trop long"));
        }
        let mut now = [0; 8];
        now.copy_from_slice(&head[3..]);
        let mut body = vec![0; len];
        input.read_exact(&mut body)?;
        let message = match head[0] {
            FEATURES => {
                let f = bytemuck::try_pod_read_unaligned(&body).map_err(|_| bad("mesure"))?;
                Self::Features(Box::new(f))
            }
            COMMAND => Self::Command(serde_json::from_slice(&body)?),
            _ => return Err(bad("type de message inconnu")),
        };
        Ok((message, f64::from_le_bytes(now)))
    }
}

/// Nouvelles du processus des visuels, une ligne JSON chacune.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromChild {
    Calibrating,
    /// Prêt : résumé lisible de la calibration.
    Ready(String),
    /// Résultat du mini benchmark, à l'instant ou relu du disque.
    Report(Report),
    /// Au moins une par seconde tant que l'affichage tourne.
    Alive(Alive),
    /// Un éclair de kick vient d'être dessiné. Heures dans l'horloge de l'application.
    Kick {
        /// Où le kick est entendu, d'après les mesures reçues.
        heard: f64,
        /// Quand l'image est visible, latence d'écran estimée comprise.
        shown: f64,
    },
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alive {
    pub profile: Profile,
    /// Définition maximale du palier, puis celle réellement calculée.
    pub height: u32,
    pub rendered: u32,
    pub fps: f32,
    pub gpu_ms: f32,
    /// Présence de l'image stylisée : 0 à 1.
    pub ai_amount: f32,
    /// Retard des images stylisées sur le son, en ms.
    pub ai_lag_ms: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_pipe_and_garbage_is_refused() {
        let f = AudioFeatures {
            time: 12.5,
            kicks: 7,
            ..Default::default()
        };
        let mut pipe = Vec::new();
        ToChild::Features(Box::new(f))
            .write(&mut pipe, 1.25)
            .expect("écriture");
        ToChild::Command(Command::Advance(0.04))
            .write(&mut pipe, 2.0)
            .expect("écriture");
        let mut input = &pipe[..];
        let Ok((ToChild::Features(g), now)) = ToChild::read(&mut input) else {
            panic!("mesure")
        };
        assert_eq!((g.time, g.kicks, now), (12.5, 7, 1.25));
        let Ok((ToChild::Command(c), _)) = ToChild::read(&mut input) else {
            panic!("ordre")
        };
        assert_eq!(c, Command::Advance(0.04));
        assert!(ToChild::read(&mut input).is_err(), "fin du tube");

        for bad in [
            &[9u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..],
            &[1, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert!(ToChild::read(&mut &bad[..]).is_err());
        }
    }
}
