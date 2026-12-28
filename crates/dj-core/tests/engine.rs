//! Comportement du moteur, rendu hors ligne.

use dj_core::*;
use std::sync::Arc;

const SR: u32 = 48_000;

fn sine(id: u64, freq: f64, secs: f64) -> Arc<TrackBuffer> {
    let s: Vec<f32> = (0..(secs * SR as f64) as usize)
        .flat_map(|i| {
            let x = (std::f64::consts::TAU * freq * i as f64 / SR as f64).sin() as f32 * 0.5;
            [x, x]
        })
        .collect();
    TrackBuffer::from_interleaved(id, SR, &s)
}

struct Rig {
    engine: Engine,
    h: EngineHandles,
}

impl Rig {
    fn new() -> Self {
        let (engine, h) = Engine::new(SR, 2);
        h.shared.params.set(ParamId::MasterGain, 1.0);
        Self { engine, h }
    }
    fn send(&mut self, d: DeckId, c: DeckCommand) {
        self.h.controllers[0].send(d, c).expect("file pleine");
    }
    fn run(&mut self, frames: usize) -> Vec<f32> {
        self.run_ch(frames, 2)
    }
    fn run_ch(&mut self, frames: usize, ch: usize) -> Vec<f32> {
        let mut out = vec![9.0; frames * ch];
        // Tailles de callback irrégulières, comme sur un vrai système.
        let mut rest = &mut out[..];
        for size in [64, 441, 1, 256, 1024].into_iter().cycle() {
            let n = (size * ch).min(rest.len());
            let (head, tail) = rest.split_at_mut(n);
            self.engine.process(head, ch);
            rest = tail;
            if rest.is_empty() {
                break;
            }
        }
        out
    }
    fn pos(&self, d: DeckId) -> f64 {
        self.h.shared.deck(d).position()
    }
}

fn rms(s: &[f32]) -> f32 {
    (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
}
fn max_step(s: &[f32]) -> f32 {
    s.chunks(2).map(|f| f[0]).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
}
fn grid(bpm: f64, first_beat: f64) -> Option<BeatGrid> {
    Some(BeatGrid { bpm, first_beat, sample_rate: SR })
}

#[test]
fn silent_when_empty() {
    assert!(Rig::new().run(4096).iter().all(|s| *s == 0.0));
}

#[test]
fn play_pause_and_end_of_track() {
    let mut r = Rig::new();
    r.send(DeckId::A, DeckCommand::Load(sine(1, 440.0, 1.0)));
    r.send(DeckId::A, DeckCommand::Play);
    r.h.shared.params.set(ParamId::Crossfader, -1.0);
    r.run(4800);
    assert!((rms(&r.run(9600)) - 0.3535).abs() < 0.01, "gain unité");
    assert!((r.pos(DeckId::A) - 14_400.0).abs() < 2.0);
    r.send(DeckId::A, DeckCommand::Pause);
    r.run(2000);
    let p = r.pos(DeckId::A);
    assert!(rms(&r.run(4800)) < 1e-3);
    assert_eq!(r.pos(DeckId::A), p, "la pause fige la position");
    r.send(DeckId::A, DeckCommand::Play);
    r.run(SR as usize);
    assert!(!r.h.shared.deck(DeckId::A).playing(), "arrêt en fin de piste");
}

#[test]
fn crossfader_isolates_decks() {
    let mut r = Rig::new();
    r.send(DeckId::A, DeckCommand::Load(sine(1, 440.0, 5.0)));
    r.send(DeckId::A, DeckCommand::Play);
    r.h.shared.params.set(ParamId::Crossfader, 1.0);
    r.run(9600);
    assert_eq!(rms(&r.run(4800)), 0.0, "deck A inaudible côté B");
}

#[test]
fn transitions_do_not_click() {
    let mut r = Rig::new();
    r.send(DeckId::A, DeckCommand::Load(sine(1, 200.0, 5.0)));
    r.send(DeckId::A, DeckCommand::Play);
    r.run(4800);
    let normal = max_step(&r.run(4800));
    use DeckCommand::*;
    for c in [Pause, Play, Seek(100_037.0), HotCue(0), Seek(3_000.0), HotCue(0), CuePress] {
        r.send(DeckId::A, c.clone());
        let step = max_step(&r.run(4800));
        assert!(step < normal * 1.6, "{c:?} : saut de {step}, normal {normal}");
    }
    for (id, v) in [
        (ParamId::Crossfader, 1.0),
        (ParamId::MasterGain, 0.0),
        (ParamId::Deck(DeckId::A, DeckParam::EqLow), -1.0),
    ] {
        r.send(DeckId::A, Play);
        r.run(4800);
        r.h.shared.params.set(id, v);
        assert!(max_step(&r.run(4800)) < normal * 1.6, "{id:?}");
        r.h.shared.params.set(id, id.default_value());
        r.run(4800);
    }
}

#[test]
fn cue_button_behaves_like_a_cdj() {
    let mut r = Rig::new();
    let st = |r: &Rig| (r.h.shared.deck(DeckId::A).playing(), r.pos(DeckId::A));
    r.send(DeckId::A, DeckCommand::Load(sine(1, 440.0, 5.0)));
    r.send(DeckId::A, DeckCommand::Seek(10_000.0));
    r.send(DeckId::A, DeckCommand::CuePress);
    r.send(DeckId::A, DeckCommand::CueRelease);
    r.run(100);
    assert_eq!(st(&r), (false, 10_000.0), "pose le cue sans jouer");
    r.send(DeckId::A, DeckCommand::CuePress);
    r.run(5000);
    assert!(st(&r).0 && st(&r).1 > 14_000.0, "pré-écoute");
    r.send(DeckId::A, DeckCommand::CueRelease);
    r.run(100);
    assert_eq!(st(&r), (false, 10_000.0), "retour au cue");
    r.send(DeckId::A, DeckCommand::CuePress);
    r.run(100);
    r.send(DeckId::A, DeckCommand::TogglePlay);
    r.send(DeckId::A, DeckCommand::CueRelease);
    r.run(100);
    assert!(st(&r).0, "PLAY pendant la pré-écoute verrouille la lecture");
    r.send(DeckId::A, DeckCommand::CuePress);
    r.run(100);
    assert_eq!(st(&r), (false, 10_000.0), "CUE en lecture revient au point");
}

#[test]
fn manual_and_beat_loops() {
    let mut r = Rig::new();
    let a = DeckId::A;
    r.send(a, DeckCommand::Load(sine(1, 440.0, 20.0)));
    r.send(a, DeckCommand::Play);
    r.run(4800);
    r.send(a, DeckCommand::LoopIn);
    r.run(9600);
    r.send(a, DeckCommand::LoopOut);
    r.run(100_000);
    let (s, e) = r.h.shared.deck(a).loop_range().expect("boucle");
    assert!((s..e).contains(&r.pos(a)));
    assert!((e - s - 9600.0).abs() < 2.0);
    r.send(a, DeckCommand::LoopToggle);
    r.run(20_000);
    assert!(r.pos(a) > e, "sortie de boucle");

    r.send(a, DeckCommand::SetBeatGrid { track_id: 1, grid: grid(120.0, 100.0) });
    r.send(a, DeckCommand::Seek(100.0 + 24_000.0 * 4.6));
    r.send(a, DeckCommand::LoopBeats(4.0));
    r.run(300_000);
    let (s, e) = r.h.shared.deck(a).loop_range().expect("boucle");
    assert_eq!((s, e), (100.0 + 24_000.0 * 4.0, 100.0 + 24_000.0 * 8.0));
    assert!((s..e).contains(&r.pos(a)));
    r.send(a, DeckCommand::LoopScale(0.125));
    r.run(50_000);
    assert!((s..s + 12_000.0).contains(&r.pos(a)));
}

#[test]
fn sync_matches_tempo_and_phase_and_stays_locked() {
    // Rapport d'octave compris : 87 BPM doit se caler sur 172.
    for (master, slave) in [(128.0, 124.0), (172.0, 87.0), (85.0, 172.0)] {
        let mut r = Rig::new();
        let (a, b) = (DeckId::A, DeckId::B);
        r.send(a, DeckCommand::Load(sine(1, 440.0, 60.0)));
        r.send(a, DeckCommand::SetBeatGrid { track_id: 1, grid: grid(master, 1_234.0) });
        r.send(b, DeckCommand::Load(sine(2, 330.0, 60.0)));
        r.send(b, DeckCommand::SetBeatGrid { track_id: 2, grid: grid(slave, 777.0) });
        r.send(a, DeckCommand::Play);
        r.run(50_000);
        r.send(b, DeckCommand::Play);
        r.run(3_000);
        r.send(b, DeckCommand::Sync);
        let phase = |r: &Rig| {
            let ma = grid(master, 1_234.0).map_or(0.0, |g| g.beat_at(r.pos(a)));
            let sb = grid(slave, 777.0).map_or(0.0, |g| g.beat_at(r.pos(b)));
            let k = r.h.shared.params.deck(b, DeckParam::Tempo) as f64 * slave / master;
            let d = ma - sb / k;
            d - d.round()
        };
        r.run(480);
        assert!(phase(&r).abs() < 0.01, "{master}/{slave} : {}", phase(&r));
        r.run(SR as usize * 20);
        assert!(phase(&r).abs() < 0.01, "dérive après 20 s : {}", phase(&r));
    }
}

#[test]
fn starvation_is_silent_counted_and_recovers() {
    let mut r = Rig::new();
    let (t, mut w) = TrackBuffer::new(7, SR, None);
    r.send(DeckId::A, DeckCommand::Load(t));
    r.send(DeckId::A, DeckCommand::Play);
    let out = r.run(4800);
    assert!(out.iter().all(|s| *s == 0.0));
    assert_eq!(r.pos(DeckId::A), 0.0, "la tête attend les données");
    assert!(r.h.shared.starved_callbacks() > 0);
    w.push_interleaved(&vec![0.4; 2 * 70_000]);
    r.run(9600);
    assert!(rms(&r.run(480)) > 0.1, "reprise dès l'arrivée des données");
}

#[test]
fn jog_scratches_and_bends() {
    let mut r = Rig::new();
    let a = DeckId::A;
    r.send(a, DeckCommand::Load(sine(1, 440.0, 20.0)));
    r.send(a, DeckCommand::Seek(100_000.0));
    r.send(a, DeckCommand::Play);
    r.send(a, DeckCommand::JogTouch(true));
    r.run(4800);
    assert_eq!(r.pos(a), 100_000.0, "main posée = plateau immobile");
    r.send(a, DeckCommand::JogMove(-0.5));
    r.run(9600);
    assert!((r.pos(a) - 76_000.0).abs() < 5.0, "scratch arrière : {}", r.pos(a));
    r.send(a, DeckCommand::JogTouch(false));
    r.run(4800);
    let p = r.pos(a);
    r.send(a, DeckCommand::JogMove(0.1));
    r.run(48_000);
    let gained = r.pos(a) - p - 48_000.0;
    assert!((100.0..400.0).contains(&gained), "pitch-bend temporaire : {gained}");
}

#[test]
fn output_routing() {
    let mut r = Rig::new();
    r.send(DeckId::A, DeckCommand::Load(sine(1, 440.0, 20.0)));
    r.send(DeckId::A, DeckCommand::Play);
    let p = Arc::clone(&r.h.shared);
    p.params.set(ParamId::Crossfader, 1.0); // master muet, casque actif
    p.params.set_pfl(DeckId::A, true);
    p.params.set_output_mode(OutputMode::MasterAndCue);
    let pick = |s: &[f32], ch: usize, k: usize| {
        rms(&s.chunks(ch).map(|f| f[k]).collect::<Vec<_>>())
    };
    r.run_ch(9600, 6);
    let o = r.run_ch(9600, 6);
    assert!(pick(&o, 6, 0) < 1e-6 && pick(&o, 6, 2) > 0.2 && pick(&o, 6, 5) == 0.0);
    p.params.set_output_mode(OutputMode::SplitCue);
    let o = r.run_ch(9600, 2);
    assert!(pick(&o, 2, 0) < 1e-6 && pick(&o, 2, 1) > 0.2);
    p.params.set_output_mode(OutputMode::MasterAndCue);
    assert!(rms(&r.run_ch(9600, 2)) < 1e-6, "repli stéréo : le casque ne fuit pas en façade");
    r.run_ch(100, 1);
}

#[test]
fn tracks_are_reclaimed_off_thread_even_when_queue_is_full() {
    let mut r = Rig::new();
    let weak: Vec<_> = (1..=100)
        .map(|i| {
            let t = sine(i, 440.0, 0.01);
            let w = Arc::downgrade(&t);
            r.send(DeckId::A, DeckCommand::Load(t));
            w
        })
        .collect();
    let mut freed = 0;
    for _ in 0..10 {
        r.run(2000);
        // Le moteur n'a rien libéré lui-même : tout attend encore dans la file.
        assert_eq!(weak.iter().filter(|w| w.strong_count() == 0).count(), freed);
        freed += r.h.reclaimer.collect();
    }
    assert_eq!(freed, 99);
    assert_eq!(r.h.shared.deck(DeckId::A).track_id(), 100);
}

#[test]
fn full_queue_is_reported() {
    let (_engine, mut h) = Engine::new(SR, 1);
    let c = &mut h.controllers[0];
    let sent = (0..1000).take_while(|_| c.send(DeckId::A, DeckCommand::Play).is_ok()).count();
    assert_eq!(sent, 256);
}

#[test]
fn invalid_parameters_are_ignored() {
    let p = Params::default();
    p.set(ParamId::MasterGain, f32::NAN);
    assert_eq!(p.get(ParamId::MasterGain), ParamId::MasterGain.default_value());
    p.set(ParamId::MasterGain, 50.0);
    assert_eq!(p.get(ParamId::MasterGain), 1.0);
}
