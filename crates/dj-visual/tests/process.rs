//! Les visuels dans leur vrai processus, sans fenêtre : synchro, plantages, blocage, relance.
//! Sans carte graphique, le test s'arrête sans échouer.

use dj_core::*;
use dj_visual::benchmark::Verdict;
use dj_visual::ipc::Command;
use dj_visual::{Gpu, HostConfig, HostStatus, Profile, State, VisualHost};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SR: u32 = 48_000;

fn kicks() -> Arc<TrackBuffer> {
    let s: Vec<f32> = (0..SR * 90)
        .flat_map(|i| {
            let p = i as f32 / SR as f32 % 0.5;
            let phase = 50.0 * p + 3.0 * (1.0 - (-p * 30.0).exp());
            [0.7 * (std::f32::consts::TAU * phase).sin() * (-p * 12.0).exp(); 2]
        })
        .collect();
    TrackBuffer::from_interleaved(1, SR, &s)
}

fn until(
    host: &mut VisualHost,
    what: &str,
    secs: u64,
    ok: impl Fn(&HostStatus) -> bool,
) -> HostStatus {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        host.active();
        let s = host.status();
        if ok(&s) {
            return s;
        }
        assert!(Instant::now() < end, "{what} : trop long, {s:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn visuals_crash_alone_and_come_back() {
    if let Err(e) = Gpu::open(&Gpu::instance(), None) {
        eprintln!("test ignoré : {e}");
        return;
    }
    let (mut e, mut h) = Engine::new(SR, 1);
    let tap = e.attach_tap();
    h.shared.params.set(ParamId::Crossfader, -1.0);
    h.shared.params.set_master_delay(0.5);
    let grid = Some(BeatGrid {
        bpm: 120.0,
        first_beat: 0.0,
        sample_rate: SR,
    });
    for c in [
        DeckCommand::Load(kicks()),
        DeckCommand::SetBeatGrid { track_id: 1, grid },
        DeckCommand::Play,
    ] {
        h.controllers[0].send(DeckId::A, c).expect("commande");
    }
    // Carte son simulée, en temps réel.
    let stop = Arc::new(AtomicBool::new(false));
    let audio = std::thread::spawn({
        let stop = Arc::clone(&stop);
        move || {
            let (mut out, start) = (vec![0.0; 960], Instant::now());
            for n in 0u64.. {
                let at = start + Duration::from_millis(10 * n);
                std::thread::sleep(at.saturating_duration_since(Instant::now()));
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                e.mark_playback(Instant::now(), Duration::from_millis(20));
                e.process(&mut out, 2);
            }
        }
    });

    let data = std::env::temp_dir().join(format!("dj-visuels-{}", std::process::id()));
    let config = HostConfig {
        program: env!("CARGO_BIN_EXE_dj-visuels").into(),
        args: vec!["--sans-fenetre".into()],
        data: data.clone(),
    };
    let mut host = VisualHost::new(tap, Arc::clone(&h.shared), config);
    host.start();
    let s = until(&mut host, "synchro", 60, |s| s.kicks.len() >= 6);
    let error = s.sync_error_ms().expect("kicks");
    let fps = s.alive.as_ref().map_or(0.0, |a| a.fps);
    eprintln!("au départ : décalage {error:.1} ms, à {fps:.0} images/s");
    // Un éclair apparaît au plus tôt sur l'image qui suit le kick : jamais en avance.
    assert!(error >= 0.0, "image en avance de {} ms", -error);
    if fps >= 50.0 {
        assert!(error < 40.0, "image décalée de {error} ms");
    } else {
        // Machine virtuelle sans vraie carte : la qualité baisse d'abord, puis la synchro doit tenir.
        // L'image suivante arrive plus tard, d'où la limite de deux images.
        until(&mut host, "synchro d'une machine lente", 30, |s| {
            let mut last: Vec<f64> = s.kicks.iter().rev().take(6).map(|k| k.1 - k.0).collect();
            last.sort_by(f64::total_cmp);
            let fps = s.alive.as_ref().map_or(0.0, |a| a.fps as f64);
            let limit = (2.0 / fps.max(1.0)).clamp(0.04, 0.1);
            last.len() == 6 && (0.0..limit).contains(&last[3])
        });
    }
    assert!(!s.calibration.is_empty());

    for (n, command) in [(1, Command::Crash), (2, Command::Crash), (3, Command::Hang)] {
        host.command(command);
        let s = until(&mut host, "relance", 60, |s| {
            s.crashes == n && s.kicks.len() >= 3
        });
        assert_eq!(
            (s.state, s.safe_mode),
            (State::Running, n >= 2),
            "panne {n}"
        );
    }
    host.command(Command::Crash);
    let s = until(&mut host, "abandon", 20, |s| {
        matches!(s.state, State::Failed(_))
    });
    assert_eq!(s.crashes, 4);
    let end = Instant::now() + Duration::from_secs(5);
    while host.active() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }

    // L'utilisateur peut toujours réessayer, puis arrêter proprement.
    host.start();
    until(&mut host, "nouveau départ", 60, |s| s.alive.is_some());
    // Test de l'ordinateur, à travers les deux processus, puis choix d'un palier.
    host.benchmark();
    let s = until(&mut host, "benchmark", 90, |s| {
        s.report.is_some() && s.state == State::Running
    });
    let report = s.report.expect("rapport");
    assert_eq!(report.tiers.len(), 9);
    for t in &report.tiers {
        // Aucun modèle d'IA dans ce dossier.
        let ai = t.quality.profile != Profile::PureShaders;
        assert!(
            !ai || (t.verdict == Verdict::No && t.reason.is_some()),
            "{t:?}"
        );
        assert!(ai || t.max_fps > 0.0, "{t:?}");
    }
    let light = report.tiers[8].quality;
    host.set_quality(light);
    until(&mut host, "palier choisi", 10, |s| {
        s.alive.is_some_and(|a| a.height == light.height)
    });
    // Le résultat est gardé pour la prochaine fois.
    let t = Instant::now();
    host.stop();
    while host.active() {
        assert!(t.elapsed() < Duration::from_secs(3), "arrêt trop long");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        (host.status().state, host.status().crashes),
        (State::Stopped, 0)
    );
    host.start();
    let s = until(&mut host, "rapport relu", 60, |s| s.report.is_some());
    assert_eq!(s.report, Some(report));
    drop(host);
    stop.store(true, Ordering::Relaxed);
    audio.join().expect("son");
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn a_missing_program_is_reported() {
    let (mut e, h) = Engine::new(SR, 1);
    let data = std::env::temp_dir().join(format!("dj-visuels-absent-{}", std::process::id()));
    let config = HostConfig {
        program: data.join("absent"),
        args: vec![],
        data: data.clone(),
    };
    let mut host = VisualHost::new(e.attach_tap(), h.shared, config);
    host.start();
    until(&mut host, "échec", 5, |s| {
        matches!(s.state, State::Failed(_))
    });
    drop(host);
    let _ = std::fs::remove_dir_all(data);
}
