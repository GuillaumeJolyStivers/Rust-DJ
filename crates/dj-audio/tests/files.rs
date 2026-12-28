//! Décodage, cache SQLite et chargeur, sur de vrais fichiers temporaires.

use dj_audio::{Library, Loader, LoaderEvent, TrackMeta, decode};
use dj_core::DeckId;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Dossier temporaire supprimé en fin de test.
struct Tmp(PathBuf);
impl Tmp {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("rust-dj-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).expect("dossier temporaire");
        Self(d)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// WAV PCM 16 bits : kick à `bpm`.
fn write_wav(path: &Path, bpm: f64, secs: f64, channels: u16) {
    let sr = 44_100u32;
    let mut data = Vec::new();
    for i in 0..(secs * sr as f64) as usize {
        let b = (i as f64 / sr as f64) % (60.0 / bpm);
        let x = (b * 60.0 * std::f64::consts::TAU).cos() * (-b * 18.0).exp() * 0.8;
        for _ in 0..channels {
            data.extend(((x * 32_767.0) as i16).to_le_bytes());
        }
    }
    let block = channels * 2;
    let mut w = Vec::new();
    w.extend(b"RIFF");
    w.extend((36 + data.len() as u32).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend(channels.to_le_bytes());
    w.extend(sr.to_le_bytes());
    w.extend((sr * block as u32).to_le_bytes());
    w.extend(block.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend((data.len() as u32).to_le_bytes());
    w.extend(data);
    std::fs::write(path, w).expect("écriture WAV");
}

#[test]
fn decodes_mono_and_stereo_wav() {
    let tmp = Tmp::new("wav");
    for ch in [1, 2] {
        let p = tmp.0.join(format!("{ch}.wav"));
        write_wav(&p, 120.0, 3.0, ch);
        let mut early = false;
        let (t, meta) = decode::decode_file(&p, 5, &AtomicBool::new(false), |t, _| {
            early = t.total_frames().is_none();
        })
        .expect("décodage");
        assert!(early, "la piste est livrée avant la fin du décodage");
        assert_eq!(t.total_frames(), Some(44_100 * 3));
        assert_eq!(meta.seconds, Some(3.0));
        let f = t.frame(0).unwrap_or_default();
        assert!((f[0] - 0.8).abs() < 1e-3 && f[0] == f[1]);
    }
}

/// Fixtures : 2 s d'une sinusoïde à 440 Hz, amplitude 0,5.
#[test]
fn decodes_compressed_formats() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut seen = 0;
    for e in std::fs::read_dir(dir).expect("fixtures").flatten() {
        let (t, _) = decode::decode_file(&e.path(), 1, &AtomicBool::new(false), |_, _| {})
            .unwrap_or_else(|err| panic!("{:?} : {err}", e.path()));
        let sr = t.sample_rate() as f64;
        let n = t.total_frames().unwrap_or(0) as f64;
        assert!((n / sr - 2.0).abs() < 0.1, "{:?} : durée {}", e.path(), n / sr);
        let mid: Vec<f32> =
            (0..sr as i64).filter_map(|i| t.frame(i + sr as i64 / 2)).map(|f| f[0]).collect();
        let rms = (mid.iter().map(|x| x * x).sum::<f32>() / mid.len() as f32).sqrt();
        assert!((rms - 0.3535).abs() < 0.02, "{:?} : rms {rms}", e.path());
        let crossings = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((438..=442).contains(&crossings), "{:?} : {crossings} Hz", e.path());
        seen += 1;
    }
    assert!(seen >= 2);
}

#[test]
fn bad_files_are_errors_not_panics() {
    let tmp = Tmp::new("bad");
    let p = tmp.0.join("faux.mp3");
    std::fs::write(&p, b"ceci n'est pas un mp3").expect("écriture");
    let go = |p: &Path| decode::decode_file(p, 1, &AtomicBool::new(false), |_, _| {});
    assert!(go(&p).is_err());
    assert!(go(&tmp.0.join("absent.wav")).is_err());
    // Fichier tronqué : on garde ce qui est lisible.
    let w = tmp.0.join("t.wav");
    write_wav(&w, 120.0, 2.0, 2);
    let bytes = std::fs::read(&w).expect("lecture");
    std::fs::write(&w, &bytes[..bytes.len() / 2]).expect("écriture");
    let (t, _) = go(&w).expect("piste partielle");
    assert!(t.total_frames().is_some_and(|n| n > 20_000));
}

#[test]
fn library_roundtrip_and_invalidation() {
    let tmp = Tmp::new("lib");
    let wav = tmp.0.join("Morceau.wav");
    write_wav(&wav, 120.0, 1.0, 2);
    let lib = Library::open(&tmp.0.join("l.db")).expect("base");
    let meta = TrackMeta { title: Some("Été 100%".into()), ..Default::default() };
    let id = lib.upsert(&wav, &meta).expect("ajout");
    assert!(id > 0 && lib.is_current(&wav).expect("état"));
    assert_eq!(lib.upsert(&wav, &meta).expect("ajout"), id);
    lib.set_hot_cue(id, 3, Some(123.5)).expect("cue");
    assert_eq!(lib.list("0%").expect("liste").len(), 1);
    assert_eq!(lib.list("zzz").expect("liste").len(), 0);

    let (t, _) = decode::decode_file(&wav, id, &AtomicBool::new(false), |_, _| {}).expect("wav");
    let grid = dj_core::BeatGrid { bpm: 120.0, first_beat: 1.0, sample_rate: 44_100 };
    lib.save_analysis(id, None, Some(grid), &dj_core::Waveform::analyze(&t)).expect("cache");
    assert!(lib.pending_analysis().expect("reste").is_empty());
    assert_eq!(lib.analysis(id).expect("cache").and_then(|a| a.0), Some(grid));

    write_wav(&wav, 120.0, 1.5, 2);
    assert!(!lib.is_current(&wav).expect("état"));
    assert_eq!(lib.upsert(&wav, &meta).expect("maj"), id);
    assert!(lib.analysis(id).expect("cache").is_none(), "fichier modifié = analyse invalide");
    assert_eq!(lib.hot_cues(id).expect("cues")[3], Some(123.5), "les cues survivent");
}

#[test]
fn loader_streams_analyzes_then_uses_the_cache() {
    let tmp = Tmp::new("loader");
    let wav = tmp.0.join("a.wav");
    write_wav(&wav, 126.0, 30.0, 2);
    let mut l = Loader::new(tmp.0.join("l.db"), || {});
    let next = |l: &Loader| l.events.recv_timeout(Duration::from_secs(30)).expect("événement");
    for pass in 0..2 {
        l.load(DeckId::B, wav.clone());
        let e = next(&l);
        assert!(
            matches!(&e, LoaderEvent::Ready { deck: DeckId::B, title, .. } if title == "a"),
            "passe {pass} : {e:?}"
        );
        match next(&l) {
            LoaderEvent::Analyzed { grid: Some(g), waveform, .. } => {
                assert!((g.bpm - 126.0).abs() < 0.05);
                assert!(!waveform.is_empty());
            }
            e => panic!("passe {pass} : {e:?}"),
        }
        if pass == 0 {
            assert!(matches!(next(&l), LoaderEvent::LibraryChanged));
        }
    }
    l.import(tmp.0.clone());
    assert!(matches!(next(&l), LoaderEvent::LibraryChanged));
    assert!(matches!(next(&l), LoaderEvent::Progress { done: 0, total: 0 }));
}
