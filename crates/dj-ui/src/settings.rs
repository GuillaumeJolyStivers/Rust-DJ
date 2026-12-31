//! Réglages gardés d'un lancement à l'autre, dans `settings.toml` à côté de la bibliothèque.
//!
//! On garde ce que l'utilisateur a **choisi**, pas ce qui tourne : une carte son débranchée ou un
//! mode exclusif refusé ne doivent pas effacer sa préférence.

use dj_audio::{Access, OutputConfig};
use dj_core::{CrossfaderCurve, OutputMode};
use dj_visual::Quality;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Un curseur qu'on déplace ne doit pas écrire le fichier à chaque image.
const SETTLE: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Port MIDI. Absent : jamais choisi, le seul contrôleur branché est pris. Vide : « Aucun ».
    pub controller: Option<String>,
    #[serde(with = "Curve")]
    pub crossfader: CrossfaderCurve,
    pub audio: Audio,
    pub visuals: Visuals,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    /// Absent : sortie par défaut du système.
    pub device: Option<String>,
    #[serde(with = "Mode")]
    pub access: Access,
    pub period_ms: Option<f32>,
    #[serde(with = "Headphones")]
    pub headphones: OutputMode,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visuals {
    pub delay_ms: f32,
    pub advance_ms: f32,
    /// Absent : choix automatique.
    pub quality: Option<Quality>,
    /// Son suivi à la place de celui de Rust-DJ.
    pub source: Option<Source>,
}

/// Une sortie écoutée, ou une entrée. Le nom sert à la retrouver sur une autre prise USB.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// Vrai : ce que joue cette sortie, quel que soit le logiciel. Faux : une entrée.
    pub output: bool,
    pub id: String,
    pub name: String,
}

// Les types d'origine n'ont pas à connaître ce fichier : `dj-core` reste sans serde.
#[derive(Serialize, Deserialize)]
#[serde(remote = "CrossfaderCurve")]
enum Curve {
    Linear,
    ConstantPower,
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "Access")]
enum Mode {
    Shared,
    SharedLowLatency,
    Exclusive,
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "OutputMode")]
enum Headphones {
    Stereo,
    SplitCue,
    MasterAndCue,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            controller: None,
            crossfader: CrossfaderCurve::ConstantPower,
            audio: Audio::default(),
            visuals: Visuals::default(),
        }
    }
}

impl Default for Audio {
    fn default() -> Self {
        Self { device: None, access: Access::Shared, period_ms: None, headphones: OutputMode::Stereo }
    }
}

impl Default for Visuals {
    fn default() -> Self {
        Self { delay_ms: 500.0, advance_ms: 0.0, quality: None, source: None }
    }
}

impl Audio {
    pub fn config(&self) -> OutputConfig {
        OutputConfig { device: self.device.clone(), access: self.access, period_ms: self.period_ms }
    }

    /// À n'appeler que sur un choix de l'utilisateur, avant tout repli automatique.
    pub fn choose(&mut self, c: &OutputConfig) {
        (self.device, self.access, self.period_ms) = (c.device.clone(), c.access, c.period_ms);
    }
}

impl Settings {
    /// Le fichier se modifie à la main : ramener les nombres dans leurs bornes.
    fn sane(mut self) -> Self {
        let v = &mut self.visuals;
        let fix = |x: f32, lo, hi, default| if x.is_finite() { x.clamp(lo, hi) } else { default };
        v.delay_ms = fix(v.delay_ms, 0.0, 1000.0, 500.0);
        v.advance_ms = fix(v.advance_ms, -200.0, 300.0, 0.0);
        self.audio.period_ms = self.audio.period_ms.filter(|p| (0.1..=1000.0).contains(p));
        self
    }
}

pub struct Store {
    path: PathBuf,
    saved: Settings,
    /// Valeurs pas encore écrites, et depuis quand elles n'ont pas bougé.
    pending: Option<(Settings, Instant)>,
    /// Écriture refusée : ne pas insister ni répéter le message à chaque image.
    failed: bool,
}

impl Store {
    /// Ne bloque jamais le démarrage. Le texte renvoyé est à montrer à l'utilisateur.
    pub fn open(folder: &Path) -> (Self, Settings, Option<String>) {
        let path = folder.join("settings.toml");
        let (settings, notice) = match std::fs::read_to_string(&path) {
            Ok(t) => match toml::from_str::<Settings>(&t) {
                Ok(s) => (s.sane(), None),
                Err(_) => {
                    // Gardé de côté : il a pu être écrit à la main, ou par une version plus récente.
                    let _ = std::fs::rename(&path, path.with_extension("toml.bad"));
                    let n = "Réglages illisibles, remis à zéro. Ancien fichier : settings.toml.bad";
                    (Settings::default(), Some(n.to_owned()))
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
            Err(e) => (Settings::default(), Some(format!("Réglages non relus : {e}"))),
        };
        (Self { path, saved: settings.clone(), pending: None, failed: false }, settings, notice)
    }

    /// À appeler à chaque image. Écrit quand les réglages ont cessé de bouger.
    pub fn update(&mut self, now: &Settings) -> Result<(), String> {
        if *now == self.saved {
            self.pending = None;
            return Ok(());
        }
        match &self.pending {
            Some((p, since)) if p == now => {
                if since.elapsed() < SETTLE || self.failed {
                    return Ok(());
                }
                self.flush()
            }
            _ => {
                self.pending = Some((now.clone(), Instant::now()));
                self.failed = false;
                Ok(())
            }
        }
    }

    /// Écrit tout de suite ce qui attend.
    pub fn flush(&mut self) -> Result<(), String> {
        let Some((s, _)) = &self.pending else { return Ok(()) };
        match write(&self.path, s) {
            Ok(()) => {
                self.saved = s.clone();
                self.pending = None;
                Ok(())
            }
            Err(e) => {
                self.failed = true;
                Err(format!("Réglages non enregistrés : {e}"))
            }
        }
    }
}

/// Fichier temporaire puis renommage : une coupure de courant laisse l'ancien ou le nouveau, entier.
fn write(path: &Path, s: &Settings) -> std::io::Result<()> {
    use std::io::Write;
    let text = toml::to_string(s).map_err(std::io::Error::other)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dj_visual::Profile;

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("rust-dj-set-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn full() -> Settings {
        Settings {
            controller: Some("DDJ-400".into()),
            crossfader: CrossfaderCurve::Linear,
            audio: Audio {
                device: Some("wasapi:{0.0.0}".into()),
                access: Access::Exclusive,
                period_ms: Some(2.9025),
                headphones: OutputMode::MasterAndCue,
            },
            visuals: Visuals {
                delay_ms: 160.0,
                advance_ms: -35.0,
                quality: Some(Quality { profile: Profile::Max, height: 2160 }),
                source: Some(Source {
                    output: true,
                    id: "wasapi:{0.0.1}".into(),
                    name: "Haut-parleurs (DJControl)".into(),
                }),
            },
        }
    }

    #[test]
    fn everything_survives_a_restart() {
        let d = Dir::new("complet");
        let (mut s, first, notice) = Store::open(&d.0);
        assert!(first == Settings::default() && notice.is_none(), "premier lancement");
        s.update(&full()).unwrap();
        assert!(!d.0.join("settings.toml").exists(), "attend que les réglages se posent");
        s.flush().unwrap();
        assert_eq!(Store::open(&d.0).1, full());
        // Par-dessus un fichier existant aussi.
        s.update(&Settings::default()).unwrap();
        s.flush().unwrap();
        assert_eq!(Store::open(&d.0).1, Settings::default());
        assert!(!d.0.join("settings.toml.tmp").exists());
    }

    #[test]
    fn damaged_file_is_set_aside() {
        let d = Dir::new("abime");
        for bad in ["crossfader = \"Lin", "crossfader = \"Inconnue\"", "audio = 3"] {
            std::fs::write(d.0.join("settings.toml"), bad).unwrap();
            let (_, s, notice) = Store::open(&d.0);
            assert!(s == Settings::default() && notice.is_some(), "{bad}");
            assert_eq!(std::fs::read_to_string(d.0.join("settings.toml.bad")).unwrap(), bad);
        }
    }

    #[test]
    fn partial_or_absurd_values_are_repaired() {
        let d = Dir::new("partiel");
        let text = "inconnu = 1\n[audio]\nperiod_ms = -4.0\n[visuals]\ndelay_ms = 9e9\nadvance_ms = nan\n";
        std::fs::write(d.0.join("settings.toml"), text).unwrap();
        let (_, s, notice) = Store::open(&d.0);
        assert!(notice.is_none());
        assert_eq!((s.visuals.delay_ms, s.visuals.advance_ms), (1000.0, 0.0));
        assert_eq!(s.audio, Audio::default());
    }

    #[test]
    fn refused_write_is_reported_once() {
        let d = Dir::new("refus");
        let (mut s, ..) = Store::open(&d.0);
        // Un dossier à la place du fichier : le renommage échoue.
        std::fs::create_dir_all(d.0.join("settings.toml/x")).unwrap();
        s.update(&full()).unwrap();
        s.pending.as_mut().unwrap().1 -= SETTLE;
        assert!(s.update(&full()).is_err());
        assert!(s.update(&full()).is_ok(), "pas à chaque image");
    }
}
