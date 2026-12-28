//! Non-régression : un mix scénarisé est comparé à une empreinte enregistrée.
//!
//! L'empreinte est le niveau RMS par tranche de 50 ms, pas les échantillons exacts : `sin` et
//! `tan` diffèrent légèrement entre plateformes. Après un changement sonore **voulu** :
//! `UPDATE_GOLDEN=1 cargo test -p dj-core --test golden`

use dj_core::*;
use std::sync::Arc;

const SR: u32 = 48_000;

fn track(id: u64, bpm: f64, freq: f64) -> Arc<TrackBuffer> {
    let s: Vec<f32> = (0..SR as usize * 6)
        .flat_map(|i| {
            let t = i as f64 / SR as f64;
            let b = t % (60.0 / bpm);
            let kick = (b * 55.0 * std::f64::consts::TAU).sin() * (-b * 15.0).exp() * 0.6;
            let lead = (t * freq * std::f64::consts::TAU).sin() * 0.15;
            let hat = (t * 9_000.0 * std::f64::consts::TAU).sin() * (-b * 60.0).exp() * 0.2;
            [(kick + lead) as f32, (kick + hat) as f32]
        })
        .collect();
    TrackBuffer::from_interleaved(id, SR, &s)
}

#[test]
fn scripted_mix_matches_reference() {
    let (mut e, mut h) = Engine::new(SR, 1);
    let (a, b) = (DeckId::A, DeckId::B);
    let mut send = |d, c| h.controllers[0].send(d, c).expect("file pleine");
    for (d, id, bpm, f) in [(a, 1, 120.0, 440.0), (b, 2, 126.0, 660.0)] {
        send(d, DeckCommand::Load(track(id, bpm, f)));
        let grid = Some(BeatGrid { bpm, first_beat: 0.0, sample_rate: SR });
        send(d, DeckCommand::SetBeatGrid { track_id: id, grid });
    }
    send(a, DeckCommand::Play);
    let p = &h.shared.params;
    p.set(ParamId::Crossfader, -1.0);
    let mut got = Vec::new();
    let mut buf = vec![0.0f32; 2 * 240];
    let mut acc = [0.0f64; 2];
    for n in 0..800usize {
        match n {
            100 => send(b, DeckCommand::Play),
            101 => send(b, DeckCommand::Sync),
            300 => p.set(ParamId::Deck(a, DeckParam::EqLow), -1.0),
            400 => p.set(ParamId::Deck(b, DeckParam::Filter), -0.6),
            450 => send(b, DeckCommand::LoopBeats(1.0)),
            650 => p.set(ParamId::Deck(b, DeckParam::Filter), 0.5),
            _ => {}
        }
        if (150..350).contains(&n) {
            p.set(ParamId::Crossfader, (n - 150) as f32 / 100.0 - 1.0);
        }
        e.process(&mut buf, 2);
        for f in buf.chunks(2) {
            acc[0] += (f[0] * f[0]) as f64;
            acc[1] += (f[1] * f[1]) as f64;
        }
        if n % 10 == 9 {
            got.push(acc.map(|x| (x / 2400.0).sqrt()));
            acc = [0.0; 2];
        }
    }

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden_mix.txt");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        let txt: String = got.iter().map(|[l, r]| format!("{l:.5} {r:.5}\n")).collect();
        std::fs::write(path, txt).expect("écriture de la référence");
        return;
    }
    let txt = std::fs::read_to_string(path).expect("référence absente : lancer avec UPDATE_GOLDEN=1");
    let want: Vec<f64> = txt.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    let got: Vec<f64> = got.into_iter().flatten().collect();
    assert_eq!(want.len(), got.len());
    for (i, (w, g)) in want.iter().zip(&got).enumerate() {
        assert!((w - g).abs() < 2e-3, "tranche {} ({} ms) : {w} attendu, {g} obtenu", i / 2, i / 2 * 50);
    }
}
