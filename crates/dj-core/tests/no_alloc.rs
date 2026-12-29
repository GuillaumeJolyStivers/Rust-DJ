//! Garantit qu'`Engine::process` n'alloue ni ne libère jamais, commandes comprises.

use dj_core::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static HITS: Cell<u32> = const { Cell::new(0) };
}
struct Spy;
fn note() {
    let _ = ARMED.try_with(|a| {
        if a.get() {
            let _ = HITS.try_with(|h| h.set(h.get() + 1));
        }
    });
}
// SAFETY: délègue tout à l'allocateur système ; le compteur n'alloue pas (thread_local const).
unsafe impl GlobalAlloc for Spy {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        note();
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Spy = Spy;

fn guarded(f: impl FnOnce()) -> u32 {
    HITS.set(0);
    ARMED.set(true);
    f();
    ARMED.set(false);
    HITS.get()
}

#[test]
fn process_never_touches_the_allocator() {
    assert!(guarded(|| drop(std::hint::black_box(Box::new(1u64)))) >= 2, "l'espion fonctionne");

    let (mut e, mut h) = Engine::new(48_000, 1);
    // Jamais lu : la file de l'analyseur se remplit puis déborde, ce qui ne doit rien changer.
    let _tap = e.attach_tap();
    let mut out = vec![0.0; 2 * 512];
    let grid = BeatGrid { bpm: 120.0, first_beat: 0.0, sample_rate: 44_100 };
    use DeckCommand::*;
    for round in 0..50u64 {
        for (k, d) in DeckId::ALL.into_iter().enumerate() {
            let id = round * 2 + k as u64 + 1;
            let t = TrackBuffer::from_interleaved(id, 44_100, &vec![0.1; 2 * 90_000]);
            let cmds = [
                Load(t), SetBeatGrid { track_id: id, grid: Some(grid) }, Play, LoopIn, HotCue(1),
                Sync, LoopBeats(0.25), LoopScale(2.0), JogTouch(true), JogMove(0.2),
                JogTouch(false), JogMove(0.1), Seek(500.0), CuePress, CueRelease, TogglePlay,
                LoopToggle, LoopOut, SeekBeats(1.0), SetHotCue(2, None), Pause, Play,
            ];
            for c in cmds {
                h.controllers[0].send(d, c).expect("file pleine");
            }
        }
        h.shared.params.set_master_delay((round % 3) as f32 * 0.4);
        h.shared.params.set(ParamId::Crossfader, (round as f32 * 0.7).sin());
        h.shared.params.set(ParamId::Deck(DeckId::A, DeckParam::Filter), (round as f32).cos());
        let hits = guarded(|| {
            for _ in 0..20 {
                e.process(&mut out, 2);
            }
        });
        assert_eq!(hits, 0, "tour {round}");
        h.reclaimer.collect();
    }
}
