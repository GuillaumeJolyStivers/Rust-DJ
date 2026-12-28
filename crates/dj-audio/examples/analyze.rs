//! Décode et analyse des fichiers : `cargo run --release -p dj-audio --example analyze -- fichier…`

use dj_core::analysis::{Waveform, detect_beat_grid};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() {
    for arg in std::env::args().skip(1) {
        let t0 = Instant::now();
        let mut first = None;
        let r = dj_audio::decode::decode_file(Path::new(&arg), 1, &AtomicBool::new(false), |_, _| {
            first = Some(t0.elapsed());
        });
        let decoded = t0.elapsed();
        match r {
            Ok((t, meta)) => {
                let t1 = Instant::now();
                let grid = detect_beat_grid(&t);
                let wave = Waveform::analyze(&t);
                println!(
                    "{arg}\n  {:.1} s à {} Hz | jouable en {:.0?}, décodé en {decoded:.0?}, analysé en {:.0?}\n  tempo : {} | cache : {} Ko",
                    meta.seconds.unwrap_or(0.0), t.sample_rate(), first.unwrap_or_default(), t1.elapsed(),
                    grid.map_or("non détecté".into(), |g| format!("{:.2} BPM, premier temps à {:.3} s", g.bpm, g.first_beat / g.sample_rate as f64)),
                    wave.to_bytes().len() / 1024,
                );
            }
            Err(e) => println!("{arg}\n  ERREUR : {e}"),
        }
    }
}
