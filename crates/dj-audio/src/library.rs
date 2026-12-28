//! Bibliothèque locale et cache d'analyse, dans un fichier SQLite.

use crate::decode::TrackMeta;
use dj_core::{BeatGrid, HOT_CUES, Waveform};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// À incrémenter quand l'algorithme d'analyse change : les anciens résultats seront recalculés.
const ANALYSIS_VERSION: i64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("base de données : {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("accès fichier : {0}")]
    Io(#[from] std::io::Error),
    #[error("chemin non UTF-8 : {0}")]
    Path(PathBuf),
    #[error("base créée par une version plus récente du logiciel (schéma {0})")]
    TooRecent(i64),
}

type Result<T> = std::result::Result<T, LibraryError>;

#[derive(Clone, Debug, PartialEq)]
pub struct TrackRow {
    pub id: u64,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub seconds: Option<f64>,
    pub bpm: Option<f64>,
}

#[derive(Debug)]
pub struct Library {
    db: Connection,
}

impl Library {
    /// Dossier de données de l'utilisateur ; `RUST_DJ_DATA` le remplace (tests, clé USB).
    pub fn default_path() -> PathBuf {
        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let base = env("RUST_DJ_DATA").or_else(|| {
            if cfg!(windows) {
                env("APPDATA").map(|p| p.join("RustDJ"))
            } else if cfg!(target_os = "macos") {
                env("HOME").map(|p| p.join("Library/Application Support/RustDJ"))
            } else {
                env("XDG_DATA_HOME")
                    .or_else(|| env("HOME").map(|p| p.join(".local/share")))
                    .map(|p| p.join("rust-dj"))
            }
        });
        base.unwrap_or_default().join("library.db")
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        // Plusieurs threads ouvrent leur propre connexion : le mode WAL laisse l'UI lire pendant
        // qu'une analyse s'enregistre.
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => db.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS tracks (
                    id INTEGER PRIMARY KEY,
                    path TEXT NOT NULL UNIQUE,
                    mtime INTEGER NOT NULL,
                    size INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    artist TEXT NOT NULL,
                    seconds REAL,
                    analysis_version INTEGER,
                    sample_rate INTEGER,
                    bpm REAL,
                    first_beat REAL,
                    waveform BLOB
                 );
                 CREATE TABLE IF NOT EXISTS hot_cues (
                    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
                    slot INTEGER NOT NULL,
                    frame REAL NOT NULL,
                    PRIMARY KEY (track_id, slot)
                 );
                 PRAGMA user_version = 1;
                 COMMIT;",
            )?,
            1 => {}
            v => return Err(LibraryError::TooRecent(v)),
        }
        Ok(Self { db })
    }

    /// Ajoute ou met à jour un fichier et renvoie son identifiant (jamais 0).
    ///
    /// Si le fichier a changé sur le disque, son analyse est invalidée. Les cues sont conservés.
    pub fn upsert(&self, path: &Path, meta: &TrackMeta) -> Result<u64> {
        let (key, mtime, size) = fingerprint(path)?;
        let title = meta.title_or_file_name(path);
        Ok(self.db.query_row(
            "INSERT INTO tracks (path, mtime, size, title, artist, seconds)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(path) DO UPDATE SET
                analysis_version = CASE WHEN mtime = excluded.mtime AND size = excluded.size
                                        THEN analysis_version END,
                mtime = excluded.mtime, size = excluded.size,
                title = excluded.title, artist = excluded.artist,
                seconds = coalesce(excluded.seconds, seconds)
             RETURNING id",
            params![key, mtime, size, title, meta.artist.as_deref().unwrap_or(""), meta.seconds],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    /// Vrai si le fichier est connu et inchangé.
    pub fn is_current(&self, path: &Path) -> Result<bool> {
        let (key, mtime, size) = fingerprint(path)?;
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tracks WHERE path = ?1 AND mtime = ?2 AND size = ?3)",
            params![key, mtime, size],
            |r| r.get(0),
        )?)
    }

    /// Pistes dont titre ou artiste contient `search`, triées par artiste puis titre.
    pub fn list(&self, search: &str) -> Result<Vec<TrackRow>> {
        let mut q = self.db.prepare(
            "SELECT id, path, title, artist, seconds,
                    CASE WHEN analysis_version = ?2 THEN bpm END
             FROM tracks
             WHERE instr(lower(title || ' ' || artist), lower(?1)) > 0
             ORDER BY artist COLLATE NOCASE, title COLLATE NOCASE",
        )?;
        let rows = q.query_map(params![search.trim(), ANALYSIS_VERSION], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Pistes jamais analysées, ou avec une version périmée de l'algorithme.
    pub fn pending_analysis(&self) -> Result<Vec<(u64, PathBuf)>> {
        let mut q = self.db.prepare(
            "SELECT id, path FROM tracks WHERE analysis_version IS NOT ?1 ORDER BY id",
        )?;
        let rows = q.query_map([ANALYSIS_VERSION], |r| {
            Ok((r.get::<_, i64>(0)? as u64, PathBuf::from(r.get::<_, String>(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_analysis(
        &self,
        id: u64,
        seconds: Option<f64>,
        grid: Option<BeatGrid>,
        wave: &Waveform,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE tracks SET analysis_version = ?2, seconds = coalesce(?3, seconds),
                sample_rate = ?4, bpm = ?5, first_beat = ?6, waveform = ?7 WHERE id = ?1",
            params![
                id as i64,
                ANALYSIS_VERSION,
                seconds,
                grid.map(|g| g.sample_rate),
                grid.map(|g| g.bpm),
                grid.map(|g| g.first_beat),
                wave.to_bytes()
            ],
        )?;
        Ok(())
    }

    /// Analyse en cache, ou `None` si absente, périmée ou corrompue.
    pub fn analysis(&self, id: u64) -> Result<Option<(Option<BeatGrid>, Waveform)>> {
        let found = self
            .db
            .query_row(
                "SELECT sample_rate, bpm, first_beat, waveform FROM tracks
                 WHERE id = ?1 AND analysis_version = ?2 AND waveform IS NOT NULL",
                params![id as i64, ANALYSIS_VERSION],
                |r| {
                    let grid = match (r.get(0)?, r.get(1)?, r.get(2)?) {
                        (Some(sample_rate), Some(bpm), Some(first_beat)) => {
                            Some(BeatGrid { bpm, first_beat, sample_rate })
                        }
                        _ => None,
                    };
                    Ok((grid, r.get::<_, Vec<u8>>(3)?))
                },
            )
            .optional()?;
        Ok(found.and_then(|(g, w)| Some((g, Waveform::from_bytes(&w)?))))
    }

    pub fn hot_cues(&self, id: u64) -> Result<[Option<f64>; HOT_CUES]> {
        let mut out = [None; HOT_CUES];
        let mut q = self.db.prepare("SELECT slot, frame FROM hot_cues WHERE track_id = ?1")?;
        let rows = q.query_map([id as i64], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?)))?;
        for r in rows {
            let (slot, frame) = r?;
            if let Some(s) = usize::try_from(slot).ok().and_then(|s| out.get_mut(s)) {
                *s = Some(frame);
            }
        }
        Ok(out)
    }

    pub fn set_hot_cue(&self, id: u64, slot: usize, frame: Option<f64>) -> Result<()> {
        match frame {
            Some(f) => self.db.execute(
                "INSERT INTO hot_cues VALUES (?1, ?2, ?3)
                 ON CONFLICT DO UPDATE SET frame = excluded.frame",
                params![id as i64, slot as i64, f],
            )?,
            None => self.db.execute(
                "DELETE FROM hot_cues WHERE track_id = ?1 AND slot = ?2",
                params![id as i64, slot as i64],
            )?,
        };
        Ok(())
    }
}

fn row(r: &Row<'_>) -> rusqlite::Result<TrackRow> {
    Ok(TrackRow {
        id: r.get::<_, i64>(0)? as u64,
        path: PathBuf::from(r.get::<_, String>(1)?),
        title: r.get(2)?,
        artist: r.get(3)?,
        seconds: r.get(4)?,
        bpm: r.get(5)?,
    })
}

fn fingerprint(path: &Path) -> Result<(String, i64, i64)> {
    let key = path.to_str().ok_or_else(|| LibraryError::Path(path.to_owned()))?.to_owned();
    let m = std::fs::metadata(path)?;
    let mtime = m.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
    Ok((key, mtime, m.len() as i64))
}
