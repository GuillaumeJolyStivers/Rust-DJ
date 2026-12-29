//! Journal des incidents, dans `journal.log` à côté de la bibliothèque : de quoi comprendre une
//! panne après coup.
//!
//! Le thread audio n'y touche pas : il incrémente des compteurs, que l'interface relève. L'écriture
//! se fait sur un thread à part, un disque lent ne fige donc pas l'interface non plus.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;
use time::{OffsetDateTime, UtcOffset};

/// Au-delà, le fichier devient `journal.1.log` et on en commence un autre.
const MAX_BYTES: u64 = 1 << 20;
const CLOSED: &str = "Fermeture";

enum Message {
    Line(OffsetDateTime, String),
    Close(SyncSender<()>),
}

pub struct Journal {
    tx: Option<SyncSender<Message>>,
}

/// Linux ne donne le fuseau qu'à un programme à un seul thread : la première demande doit venir du
/// tout début de `main`.
pub fn local_offset() -> UtcOffset {
    static OFFSET: OnceLock<UtcOffset> = OnceLock::new();
    *OFFSET.get_or_init(|| UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC))
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc().to_offset(local_offset())
}

fn line(t: OffsetDateTime, text: &str) -> String {
    let (h, m, s) = t.time().as_hms();
    let text = text.trim().replace(['\r', '\n'], " ");
    format!("{} {h:02}:{m:02}:{s:02}  {text}\n", t.date())
}

fn file(folder: &Path) -> PathBuf {
    folder.join("journal.log")
}

impl Journal {
    pub fn open(folder: &Path) -> (Self, Option<String>) {
        match Writer::open(folder) {
            Ok(w) => {
                let (tx, rx) = sync_channel(256);
                let t = std::thread::Builder::new().name("dj-journal".into());
                match t.spawn(move || w.run(&rx)) {
                    Ok(_) => (Self { tx: Some(tx) }, None),
                    Err(e) => (Self { tx: None }, Some(format!("Journal indisponible : {e}"))),
                }
            }
            Err(e) => (Self { tx: None }, Some(format!("Journal indisponible : {e}"))),
        }
    }

    /// N'attend jamais. File pleine (disque bloqué) : la ligne est perdue.
    pub fn log(&self, text: impl Into<String>) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Message::Line(now(), text.into()));
        }
    }

    /// Écrit ce qui attend et note une fermeture normale. Attente bornée.
    pub fn close(&mut self) {
        if let Some(tx) = self.tx.take() {
            let (ack, done) = sync_channel(1);
            if tx.try_send(Message::Close(ack)).is_ok() {
                let _ = done.recv_timeout(Duration::from_millis(500));
            }
        }
    }
}

struct Writer {
    path: PathBuf,
    file: File,
    size: u64,
    last: String,
    repeats: u32,
}

impl Writer {
    fn open(folder: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(folder)?;
        let path = file(folder);
        let mut file = OpenOptions::new().create(true).read(true).append(true).open(&path)?;
        let size = file.metadata()?.len();
        let unclean = size > 0 && !closed(&mut file, size)?;
        let mut w = Self { path, file, size, last: String::new(), repeats: 0 };
        let version = env!("CARGO_PKG_VERSION");
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        w.write(now(), &format!("Démarrage, version {version}, {os} {arch}, UTC{}", local_offset()));
        if unclean {
            w.write(
                now(),
                "La session précédente ne s'est pas fermée normalement (plantage, arrêt de \
                 l'ordinateur, ou autre fenêtre encore ouverte).",
            );
        }
        Ok(w)
    }

    fn run(mut self, rx: &Receiver<Message>) {
        while let Ok(m) = rx.recv() {
            match m {
                Message::Line(t, text) => self.add(t, text),
                Message::Close(ack) => {
                    self.end_repeats(now());
                    self.write(now(), CLOSED);
                    let _ = ack.send(());
                    return;
                }
            }
        }
    }

    /// Une sortie absente est réessayée toutes les deux secondes : ne pas remplir le fichier.
    fn add(&mut self, t: OffsetDateTime, text: String) {
        if text == self.last {
            self.repeats += 1;
            return;
        }
        self.end_repeats(t);
        self.write(t, &text);
        self.last = text;
    }

    fn end_repeats(&mut self, t: OffsetDateTime) {
        if self.repeats > 0 {
            self.write(t, &format!("(message précédent répété {} fois)", self.repeats));
            self.repeats = 0;
        }
    }

    /// Une écriture impossible est ignorée : le journal ne doit créer aucun autre problème.
    fn write(&mut self, t: OffsetDateTime, text: &str) {
        if self.size > MAX_BYTES {
            let _ = std::fs::rename(&self.path, self.path.with_extension("1.log"));
            if let Ok(f) = OpenOptions::new().create(true).append(true).open(&self.path) {
                (self.file, self.size) = (f, 0);
            }
        }
        let l = line(t, text);
        if self.file.write_all(l.as_bytes()).is_ok() {
            self.size += l.len() as u64;
        }
    }
}

/// La dernière ligne est-elle une fermeture normale ?
fn closed(f: &mut File, size: u64) -> std::io::Result<bool> {
    f.seek(SeekFrom::Start(size.saturating_sub(64)))?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail).trim_end().ends_with(CLOSED))
}

/// Écrit directement, sans [`Journal`] : pour un programme qui n'a pas démarré, ou qui va s'arrêter. Au
/// premier lancement, le dossier n'existe pas encore.
pub fn log_now(folder: &Path, text: &str) {
    let _ = std::fs::create_dir_all(folder);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(file(folder)) {
        let _ = f.write_all(line(now(), text).as_bytes());
    }
}

/// Note tout plantage, quel que soit le thread, avant le comportement habituel.
pub fn log_panics(folder: &Path) {
    let (folder, previous) = (folder.to_owned(), std::panic::take_hook());
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let what = info.payload_as_str().unwrap_or("cause inconnue");
        let place = info.location().map(|l| format!(" ({}:{})", l.file(), l.line()));
        let text = format!(
            "PLANTAGE du thread « {} » : {what}{}",
            thread.name().unwrap_or("sans nom"),
            place.unwrap_or_default()
        );
        log_now(&folder, &text);
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("rust-dj-log-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            Self(d)
        }
        fn read(&self) -> String {
            std::fs::read_to_string(file(&self.0)).unwrap()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn repeats_are_counted_and_closing_is_noted() {
        let d = Dir::new("repete");
        let (mut j, notice) = Journal::open(&d.0);
        assert!(notice.is_none());
        for _ in 0..50 {
            j.log("Pas de sortie audio");
        }
        j.log("Sortie\nouverte");
        j.close();
        j.log("après la fermeture");
        let t = d.read();
        let l: Vec<_> = t.lines().map(|l| &l[21..]).collect();
        assert!(l[0].starts_with("Démarrage, version "), "{t}");
        assert_eq!(l[1..], [
            "Pas de sortie audio",
            "(message précédent répété 49 fois)",
            "Sortie ouverte",
            "Fermeture"
        ]);

        // Fermée normalement, puis non.
        drop(Journal::open(&d.0));
        assert!(!d.read().contains("session précédente"));
        let (mut j, _) = Journal::open(&d.0);
        j.close();
        assert_eq!(d.read().matches("session précédente").count(), 1);
    }

    #[test]
    fn size_is_bounded() {
        let d = Dir::new("taille");
        let mut w = Writer::open(&d.0).unwrap();
        for i in 0..30_000 {
            w.add(now(), format!("{i} {}", "x".repeat(80)));
        }
        let len = |n: &str| std::fs::metadata(d.0.join(n)).unwrap().len();
        assert!(len("journal.log") <= MAX_BYTES + 200 && len("journal.1.log") <= MAX_BYTES + 200);
        assert!(d.read().contains("29999 "), "les plus récentes sont gardées");
        assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 2);
    }

    #[test]
    fn failure_before_the_first_start_is_kept() {
        let d = Dir::new("premier");
        log_now(&d.0.join("RustDJ"), "Démarrage impossible");
        let t = std::fs::read_to_string(file(&d.0.join("RustDJ"))).unwrap();
        assert!(t.ends_with("  Démarrage impossible\n"), "{t}");
    }

    #[test]
    fn unusable_folder_is_reported_not_fatal() {
        let d = Dir::new("refus");
        std::fs::create_dir_all(file(&d.0)).unwrap();
        let (mut j, notice) = Journal::open(&d.0);
        assert!(notice.is_some());
        j.log("sans effet");
        j.close();
    }
}
