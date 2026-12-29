#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Rust-DJ : `rust-dj [--essai MINUTES] [piste deck A] [piste deck B]`
//!
//! `--essai` : lecture en boucle, muette, avec les visuels, puis fermeture. Voir `scripts/endurance.ps1`.

mod app;
mod awake;
mod deck_view;
mod journal;
mod library_view;
mod mixer_view;
mod settings;
mod shortcuts;
mod visuals_view;
mod waveform_view;
mod widgets;

use eframe::{egui, egui_wgpu};
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    // Les visuels tournent dans une copie de ce programme : une panne d'affichage n'atteint pas le son.
    if let Some(code) = dj_visual::child::run_if_requested() {
        return code;
    }
    // Avant tout autre thread, voir `local_offset`.
    journal::local_offset();
    let db = dj_audio::Library::default_path();
    let folder = db.parent().unwrap_or(Path::new(".")).to_owned();
    journal::log_panics(&folder);
    let mut args = std::env::args_os().skip(1).peekable();
    let trial = args.next_if(|a| a == "--essai").and_then(|_| {
        let minutes: f32 = args.next()?.to_str()?.parse().ok()?;
        std::time::Duration::try_from_secs_f32(minutes * 60.0).ok()
    });
    let unattended = trial.is_some();
    let files = args.take(2).map(Into::into).collect();
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Rust-DJ")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([1000.0, 640.0]),
        ..Default::default()
    };
    // Même choix que les visuels. Ailleurs, eframe garde aussi OpenGL en secours.
    if cfg!(windows)
        && let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup
    {
        setup.instance_descriptor.backends = dj_visual::Gpu::backends();
    }
    let result = eframe::run_native(
        "Rust-DJ",
        options,
        Box::new(move |cc| {
            let opts = app::Options { audio: true, db, files, trial };
            Ok(Box::new(app::DjApp::new(&cc.egui_ctx, opts)))
        }),
    );
    let Err(e) = result else { return ExitCode::SUCCESS };
    // Sans console, une erreur écrite sur stderr serait invisible.
    let text = format!("Rust-DJ n'a pas pu ouvrir sa fenêtre : {e}");
    journal::log_now(&folder, &text);
    if !unattended {
        let more = "Mettre à jour le pilote de la carte graphique peut suffire. Détails dans";
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("Rust-DJ")
            .set_description(format!("{text}\n\n{more} {}", folder.join("journal.log").display()))
            .show();
    }
    ExitCode::FAILURE
}
