//! Threads de travail : chargement des decks, import de dossiers, analyse de fond.
//!
//! Chaque chargement a son propre thread : l'analyse d'un deck ne retarde jamais l'autre. Un
//! nouveau chargement sur un deck annule le précédent.

use crate::decode;
use crate::library::Library;
use crossbeam_channel::{Receiver, Sender, unbounded};
use dj_core::analysis::detect_beat_grid;
use dj_core::{BeatGrid, DeckId, HOT_CUES, TrackBuffer, Waveform};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
pub enum LoaderEvent {
    /// Début de piste décodé : à envoyer au moteur tout de suite.
    Ready {
        deck: DeckId,
        track: Arc<TrackBuffer>,
        title: String,
        artist: String,
        cues: [Option<f64>; HOT_CUES],
    },
    /// Résultat du cache, ou d'une analyse qui vient de finir.
    Analyzed { deck: DeckId, track_id: u64, grid: Option<BeatGrid>, waveform: Arc<Waveform> },
    LibraryChanged,
    /// Import ou analyse de fond : (faits, total). `faits == total` : terminé.
    Progress { done: usize, total: usize },
    Failed { what: String, error: String },
}

type Notify = Arc<dyn Fn() + Send + Sync>;

pub struct Loader {
    db: PathBuf,
    tx: Sender<LoaderEvent>,
    pub events: Receiver<LoaderEvent>,
    notify: Notify,
    decks: [Arc<AtomicBool>; 2],
    background: Arc<AtomicBool>,
}

impl Loader {
    /// `notify` est appelé après chaque événement, par exemple pour réveiller l'UI.
    pub fn new(db: PathBuf, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, events) = unbounded();
        Self {
            db,
            tx,
            events,
            notify: Arc::new(notify),
            decks: Default::default(),
            background: Default::default(),
        }
    }

    pub fn load(&mut self, deck: DeckId, path: PathBuf) {
        let cancel = renew(&mut self.decks[deck.index()]);
        self.spawn("chargement", move |cx| {
            if let Err(e) = load_job(cx, deck, &path, &cancel)
                && !cancel.load(Ordering::Relaxed)
            {
                cx.send(LoaderEvent::Failed { what: file_name(&path), error: e.to_string() });
            }
        });
    }

    /// Importe un dossier récursivement puis analyse ce qui ne l'est pas encore.
    pub fn import(&mut self, folder: PathBuf) {
        let cancel = renew(&mut self.background);
        self.spawn("import", move |cx| {
            if let Err(e) = import_job(cx, &folder, &cancel) {
                cx.send(LoaderEvent::Failed { what: file_name(&folder), error: e.to_string() });
            }
        });
    }

    fn spawn(&self, name: &str, job: impl FnOnce(&Cx) + Send + 'static) {
        let cx = Cx { db: self.db.clone(), tx: self.tx.clone(), notify: Arc::clone(&self.notify) };
        let fallback = cx.tx.clone();
        let r = std::thread::Builder::new().name(format!("dj-{name}")).spawn(move || job(&cx));
        if let Err(e) = r {
            let _ = fallback.send(LoaderEvent::Failed { what: name.into(), error: e.to_string() });
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        for c in self.decks.iter().chain([&self.background]) {
            c.store(true, Ordering::Relaxed);
        }
    }
}

/// Annule la tâche en cours et fournit un drapeau neuf à la suivante.
fn renew(flag: &mut Arc<AtomicBool>) -> Arc<AtomicBool> {
    flag.store(true, Ordering::Relaxed);
    *flag = Arc::default();
    Arc::clone(flag)
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

struct Cx {
    db: PathBuf,
    tx: Sender<LoaderEvent>,
    notify: Notify,
}

impl Cx {
    fn send(&self, e: LoaderEvent) {
        let _ = self.tx.send(e);
        (self.notify)();
    }
}

type JobResult = Result<(), Box<dyn std::error::Error>>;

fn load_job(cx: &Cx, deck: DeckId, path: &Path, cancel: &AtomicBool) -> JobResult {
    let lib = Library::open(&cx.db)?;
    let known = lib.is_current(path)?;
    let id = lib.upsert(path, &decode::read_meta(path)?)?;
    let cues = lib.hot_cues(id)?;
    let mut cached = lib.analysis(id)?;
    let done = cached.is_some();

    let (track, meta) = decode::decode_file(path, id, cancel, |track, meta| {
        cx.send(LoaderEvent::Ready {
            deck,
            track: Arc::clone(track),
            title: meta.title_or_file_name(path),
            artist: meta.artist.clone().unwrap_or_default(),
            cues,
        });
        if let Some((grid, w)) = cached.take() {
            cx.send(LoaderEvent::Analyzed { deck, track_id: id, grid, waveform: Arc::new(w) });
        }
    })?;
    if !done {
        let (grid, waveform) = (detect_beat_grid(&track), Waveform::analyze(&track));
        lib.save_analysis(id, meta.seconds, grid, &waveform)?;
        if !cancel.load(Ordering::Relaxed) {
            cx.send(LoaderEvent::Analyzed { deck, track_id: id, grid, waveform: Arc::new(waveform) });
        }
    }
    if !(done && known) {
        cx.send(LoaderEvent::LibraryChanged);
    }
    Ok(())
}

fn import_job(cx: &Cx, folder: &Path, cancel: &AtomicBool) -> JobResult {
    let lib = Library::open(&cx.db)?;
    let mut files = Vec::new();
    collect_audio(folder, 0, &mut files);
    for f in &files {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        // Un fichier illisible n'interrompt pas l'import : il est signalé et ignoré.
        let r = lib.is_current(f).map_err(|e| e.to_string()).and_then(|known| {
            if known {
                return Ok(());
            }
            let meta = decode::read_meta(f).map_err(|e| e.to_string())?;
            lib.upsert(f, &meta).map(drop).map_err(|e| e.to_string())
        });
        if let Err(error) = r {
            cx.send(LoaderEvent::Failed { what: file_name(f), error });
        }
    }
    cx.send(LoaderEvent::LibraryChanged);

    let todo = lib.pending_analysis()?;
    let total = todo.len();
    for (i, (id, path)) in todo.into_iter().enumerate() {
        cx.send(LoaderEvent::Progress { done: i, total });
        // Une seule piste en mémoire à la fois.
        match decode::decode_file(&path, id, cancel, |_, _| {}) {
            Ok((t, meta)) => {
                lib.save_analysis(id, meta.seconds, detect_beat_grid(&t), &Waveform::analyze(&t))?;
                cx.send(LoaderEvent::LibraryChanged);
            }
            Err(decode::DecodeError::Cancelled) => return Ok(()),
            Err(e) => cx.send(LoaderEvent::Failed { what: file_name(&path), error: e.to_string() }),
        }
    }
    cx.send(LoaderEvent::Progress { done: total, total });
    Ok(())
}

fn collect_audio(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        // `file_type` ne suit pas les liens symboliques : pas de cycle possible.
        let (Ok(ty), path) = (e.file_type(), e.path()) else { continue };
        if ty.is_dir() && depth < 32 {
            collect_audio(&path, depth + 1, out);
        } else if ty.is_file()
            && path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| decode::EXTENSIONS.contains(&x.to_ascii_lowercase().as_str()))
        {
            out.push(path);
        }
    }
}
