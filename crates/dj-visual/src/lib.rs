//! Visuels abstraits synchronisés sur la musique.
//!
//! # Règle absolue
//!
//! Le son ne dépend jamais des visuels. Le thread audio copie son mix dans une file SPSC qui déborde
//! sans l'arrêter ([`dj_core::MasterTap`]), et l'affichage vit dans un **autre processus**
//! ([`child`]), surveillé et relancé par [`host`] : un pilote graphique qui plante ne coupe rien.
//!
//! # Synchronisation
//!
//! Chaque mesure porte l'heure à laquelle le son correspondant sera entendu. L'image dessinée est
//! celle de l'instant où elle sera visible ([`Timeline`]). Sous Windows, la part de latence que les
//! pilotes n'annoncent pas est mesurée en réécoutant la sortie ([`latency`]). Un retard ajouté au son de la salle donne
//! à l'IA le temps de préparer ses images à l'avance.

pub mod ai_stylizer;
pub mod audio_bridge;
pub mod benchmark;
pub mod child;
pub mod external;
pub mod host;
pub mod ipc;
pub mod latency;
pub mod profiler;
pub mod quality_manager;
pub mod renderer_wgpu;
pub mod tempo;
pub mod timeline;
pub mod visual_engine;

pub use ai_stylizer::{Accelerator, AiPaths};
pub use audio_bridge::{Analysis, AudioFeatures};
pub use external::{InputState, OpenSource};
pub use host::{HostConfig, HostStatus, State, VisualHost};
pub use profiler::{Calibration, HardwareProfiler};
pub use quality_manager::{Profile, Quality, QualityManager};
pub use renderer_wgpu::{Gpu, GpuError};
pub use timeline::Timeline;
pub use visual_engine::{FrameReport, VisualEngine};
