//! Mesure gigue et coupures sur la vraie carte son. **Silencieux** : gain master à zéro, mais
//! les deux decks tournent avec toute la chaîne DSP.
//!
//! `cargo run --release -p dj-audio --example rt_probe -- [secondes] [ms] [--stress]
//! [--exclusif | --rapide]`
//!
//! `--stress` occupe tous les cœurs sauf un, pour vérifier la priorité temps réel.
//! Code de sortie 1 si une coupure ou un dépassement a été observé.

use dj_audio::{Access, AudioOutput, OutputConfig, StreamStatus};
use dj_core::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut nums = args.iter().filter_map(|a| a.parse::<f32>().ok());
    let secs = nums.next().unwrap_or(20.0);
    let period_ms = nums.next();
    let has = |f: &str| args.iter().any(|a| a == f);
    let access = match (has("--exclusif"), has("--rapide")) {
        (true, _) => Access::Exclusive,
        (_, true) => Access::SharedLowLatency,
        _ => Access::Shared,
    };
    let stress = has("--stress");

    let (engine, mut h) = Engine::new(48_000, 1);
    h.shared.params.set(ParamId::MasterGain, 0.0);
    let noise: Vec<f32> = (0..44_100 * 2 * 10).map(|i| (i as f32 * 0.013).sin() * 0.3).collect();
    for (d, id) in [(DeckId::A, 1), (DeckId::B, 2)] {
        let t = TrackBuffer::from_interleaved(id, 44_100, &noise);
        let grid = Some(BeatGrid { bpm: 128.0, first_beat: 0.0, sample_rate: 44_100 });
        for c in [
            DeckCommand::Load(t),
            DeckCommand::SetBeatGrid { track_id: id, grid },
            DeckCommand::LoopBeats(4.0),
            DeckCommand::Play,
        ] {
            h.controllers[0].send(d, c)?;
        }
    }
    let out = AudioOutput::start(engine, &OutputConfig { device: None, access, period_ms })
        .map_err(|(e, _)| e)?;

    let stop = Arc::new(AtomicBool::new(false));
    if stress {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1));
        for _ in 0..n {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut x = 1.0f64;
                while !stop.load(Ordering::Relaxed) {
                    x = std::hint::black_box(x * 1.000_001).sqrt() + 1.0;
                }
            });
        }
    }
    std::thread::sleep(Duration::from_secs_f32(secs));
    stop.store(true, Ordering::Relaxed);

    let s = &out.stats;
    let (sr, buf) = (out.info.sample_rate, s.last_buffer_frames());
    println!("Sortie          : {} ({} Hz, {} canaux)", out.info.device, sr, out.info.channels);
    println!("Buffer          : {buf} trames ({:.2} ms)", buf as f64 * 1000.0 / sr as f64);
    println!("Callbacks       : {} ({:.1} s d'audio)", s.callbacks(), s.frames() as f64 / sr as f64);
    println!("Charge moyenne  : {:.2} %", s.load() * 100.0);
    println!("Pire callback   : {:.0} µs", s.max_callback().as_secs_f64() * 1e6);
    println!("Gigue p50/p99/max : <= {} / {} / {} µs", s.jitter_us(0.5), s.jitter_us(0.99), s.jitter_us(1.0));
    println!("Dépassements    : {}", s.overruns());
    println!("Coupures pilote : {}", s.xruns());
    println!("Priorité RT     : {}", if s.status() == StreamStatus::Running { "accordée" } else { "PROBLÈME" });
    let bad = s.overruns() + s.xruns() > 0 || s.callbacks() == 0 || s.status() == StreamStatus::Lost;
    let engine_back = out.stop().is_some();
    println!("Moteur restitué : {engine_back}");
    std::process::exit(i32::from(bad || !engine_back));
}
