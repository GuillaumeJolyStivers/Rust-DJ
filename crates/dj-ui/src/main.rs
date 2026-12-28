#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Rust-DJ : `rust-dj [piste deck A] [piste deck B]`

mod app;
mod deck_view;
mod library_view;
mod mixer_view;
mod shortcuts;
mod waveform_view;
mod widgets;

use eframe::egui;

fn main() -> eframe::Result {
    let files = std::env::args_os().skip(1).take(2).map(Into::into).collect();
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
            let opts = app::Options { audio: true, db: dj_audio::Library::default_path(), files };
            Ok(Box::new(app::DjApp::new(&cc.egui_ctx, opts)))
        }),
    )
}
