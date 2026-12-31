//! Tout ce qui touche au système : sortie audio, décodage de fichiers, bibliothèque SQLite.
//!
//! Seuls [`output`] et `wasapi` contiennent du code exécuté sur le thread audio, et ce code se limite à
//! appeler `dj_core::Engine::process` et à convertir ses échantillons. Décodage, analyse et SQLite vivent sur des threads ordinaires.

pub mod capture;
pub mod decode;
pub mod library;
pub mod loader;
pub mod output;
pub mod stats;
#[cfg(windows)]
mod wasapi;

pub use capture::{Capture, list_inputs};
pub use decode::{DecodeError, TrackMeta};
pub use library::{Library, LibraryError, TrackRow};
pub use loader::{Loader, LoaderEvent};
pub use output::{
    Access, AudioError, AudioOutput, LatencyOption, OutputConfig, OutputDevice, OutputInfo,
    latency_options, list_devices,
};
pub use stats::{StreamStats, StreamStatus};
