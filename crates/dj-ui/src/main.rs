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

use eframe::egui;
use std::process::ExitCode;

fn main() -> Result<ExitCode, eframe::Error> {
    // Les visuels tournent dans une copie de ce programme : une panne d'affichage n'atteint pas le son.
    if let Some(code) = dj_visual::child::run_if_requested() {
        return Ok(code);
    }
    // Avant tout autre thread, voir `local_offset`.
    journal::local_offset();
    let db = dj_audio::Library::default_path();
    journal::log_panics(db.parent().unwrap_or(std::path::Path::new(".")));
    let mut args = std::env::args_os().skip(1).peekable();
    let trial = args.next_if(|a| a == "--essai").and_then(|_| {
        let minutes: f32 = args.next()?.to_str()?.parse().ok()?;
        std::time::Duration::try_from_secs_f32(minutes * 60.0).ok()
    });
    let files = args.take(2).map(Into::into).collect();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Rust-DJ")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([1000.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Rust-DJ",
        options,
        Box::new(move |cc| {
            let opts = app::Options { audio: true, db, files, trial };
            Ok(Box::new(app::DjApp::new(&cc.egui_ctx, opts)))
        }),
    )?;
    Ok(ExitCode::SUCCESS)
}
