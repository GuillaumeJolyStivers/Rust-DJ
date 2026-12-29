//! Connexion aux ports MIDI.

use crate::led::LedFeedback;
use crate::mapping::Mapping;
use crate::translate::Translator;
use dj_core::Controller;
use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

const CLIENT: &str = "Rust-DJ";
/// 30 Hz suffisent à l'œil et ménagent les contrôleurs à la liaison lente.
const LED_PERIOD: Duration = Duration::from_millis(33);

#[derive(Debug, thiserror::Error)]
pub enum MidiError {
    #[error("MIDI indisponible : {0}")]
    Init(#[from] midir::InitError),
    #[error("port MIDI introuvable : {0}")]
    NotFound(String),
    #[error("connexion au port MIDI impossible : {0}")]
    Connect(String),
}

struct Connection {
    port: String,
    mapping: String,
    _input: MidiInputConnection<()>,
    leds: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.leds.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
    }
}

/// Gère au plus un contrôleur connecté.
///
/// Le `Mutex` n'est pris que par le thread MIDI du système et n'est jamais disputé ; il permet de
/// garder le [`Controller`] d'une connexion à l'autre. **Le thread audio n'y touche pas.**
pub struct MidiHub {
    controller: Arc<Mutex<Controller>>,
    mappings: Vec<Mapping>,
    connection: Option<Connection>,
}

impl MidiHub {
    /// `custom` : mappings de l'utilisateur, prioritaires sur ceux fournis.
    pub fn new(controller: Controller, custom: Vec<Mapping>) -> Self {
        Self {
            controller: Arc::new(Mutex::new(controller)),
            mappings: custom.into_iter().chain(Mapping::builtin()).collect(),
            connection: None,
        }
    }

    /// Après le remplacement d'un moteur perdu. La connexion en cours continue.
    pub fn set_controller(&mut self, c: Controller) {
        *self.controller.lock().unwrap_or_else(PoisonError::into_inner) = c;
    }

    pub fn ports() -> Result<Vec<String>, MidiError> {
        let input = MidiInput::new(CLIENT)?;
        Ok(input.ports().iter().filter_map(|p| input.port_name(p).ok()).collect())
    }

    /// (port, mapping) du contrôleur connecté.
    pub fn connected(&self) -> Option<(&str, &str)> {
        self.connection.as_ref().map(|c| (c.port.as_str(), c.mapping.as_str()))
    }

    pub fn disconnect(&mut self) {
        self.connection = None;
    }

    pub fn connect(&mut self, port: &str) -> Result<(), MidiError> {
        self.disconnect();
        let mapping = self
            .mappings
            .iter()
            .find(|m| m.matches(port))
            .ok_or_else(|| MidiError::NotFound(port.to_owned()))?;

        let mut input = MidiInput::new(CLIENT)?;
        // Horloge et « active sensing » : jusqu'à des centaines de messages par seconde, inutiles.
        input.ignore(Ignore::All);
        let target = input
            .ports()
            .into_iter()
            .find(|p| input.port_name(p).is_ok_and(|n| n == port))
            .ok_or_else(|| MidiError::NotFound(port.to_owned()))?;
        let mut translator = Translator::new(mapping);
        let controller = Arc::clone(&self.controller);
        let conn = input
            .connect(
                &target,
                "entrée",
                move |_, msg, _| {
                    if let Ok(mut c) = controller.lock() {
                        translator.handle(msg, &mut c);
                    }
                },
                (),
            )
            .map_err(|e| MidiError::Connect(e.to_string()))?;

        let leds = LedFeedback::new(mapping);
        // Pas de port de sortie : le contrôleur fonctionne, simplement sans LED.
        let leds = (!leds.is_empty())
            .then(|| open_output(port))
            .flatten()
            .and_then(|out| self.spawn_leds(leds, out));
        self.connection = Some(Connection {
            port: port.to_owned(),
            mapping: mapping.name.clone(),
            _input: conn,
            leds,
        });
        Ok(())
    }

    fn spawn_leds(
        &self,
        mut leds: LedFeedback,
        mut out: MidiOutputConnection,
    ) -> Option<(Arc<AtomicBool>, JoinHandle<()>)> {
        let shared = Arc::clone(self.controller.lock().ok()?.shared());
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("dj-midi-leds".into())
            .spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    leds.update(&shared, |m| _ = out.send(&m));
                    std::thread::sleep(LED_PERIOD);
                }
                leds.clear(|m| _ = out.send(&m));
            })
            .ok()?;
        Some((stop, thread))
    }
}

fn open_output(input_name: &str) -> Option<MidiOutputConnection> {
    let out = MidiOutput::new(CLIENT).ok()?;
    // Windows numérote parfois entrée et sortie différemment (« 0- DDJ », « 1- DDJ »).
    let key = |s: &str| {
        s.to_lowercase().chars().filter(|c| c.is_alphabetic()).collect::<String>()
    };
    let port = out
        .ports()
        .into_iter()
        .find(|p| out.port_name(p).is_ok_and(|n| key(&n) == key(input_name)))?;
    out.connect(&port, "sortie").ok()
}
