//! Coût du moteur en pire cas, sans carte son : `cargo run --release -p dj-core --example engine_bench`

use dj_core::*;
use std::time::Instant;

fn main() {
    const SR: u32 = 48_000;
    rt::enable_flush_to_zero();
    println!("{:>7} {:>10} {:>10} {:>10} {:>10} {:>9}", "trames", "budget", "médiane", "p99,9", "max", "charge");
    for frames in [32usize, 64, 128, 256, 512] {
        let (mut e, mut h) = Engine::new(SR, 1);
        for (d, id) in [(DeckId::A, 1), (DeckId::B, 2)] {
            let s: Vec<f32> = (0..SR * 2 * 30).map(|i| (i as f32 * 0.01).sin() * 0.3).collect();
            for c in [
                DeckCommand::Load(TrackBuffer::from_interleaved(id, 44_100, &s)),
                DeckCommand::SetBeatGrid {
                    track_id: id,
                    grid: Some(BeatGrid { bpm: 128.0, first_beat: 0.0, sample_rate: 44_100 }),
                },
                DeckCommand::LoopBeats(4.0),
                DeckCommand::Play,
            ] {
                h.controllers[0].send(d, c).expect("file pleine");
            }
            h.shared.params.set(ParamId::Deck(d, DeckParam::Filter), 0.4);
            h.shared.params.set_pfl(d, true);
        }
        let mut out = vec![0.0f32; frames * 2];
        let mut t: Vec<f64> = (0..SR as usize * 60 / frames)
            .map(|_| {
                let t0 = Instant::now();
                e.process(std::hint::black_box(&mut out), 2);
                t0.elapsed().as_secs_f64() * 1e6
            })
            .collect();
        t.sort_by(f64::total_cmp);
        let budget = frames as f64 / SR as f64 * 1e6;
        let (med, p, max) = (t[t.len() / 2], t[t.len() * 999 / 1000], t[t.len() - 1]);
        println!("{frames:>7} {budget:>8.0}µs {med:>8.1}µs {p:>8.1}µs {max:>8.1}µs {:>8.2}%", med / budget * 100.0);
    }
}
