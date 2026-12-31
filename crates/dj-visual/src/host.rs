//! Côté application : lance le processus des visuels, l'alimente, le surveille et le relance.
//!
//! Le son ne dépend de rien ici. Si les visuels plantent ou se figent, le système libère leur GPU et
//! leur mémoire, et la musique continue.

use crate::audio_bridge::Analysis;
use crate::benchmark::Report;
use crate::external::{InputState, OpenSource};
use crate::ipc::{Alive, Command, FromChild, ToChild};
use crate::latency::OpenMonitor;
use crate::quality_manager::Quality;
use crossbeam_channel::{Receiver, Sender, bounded};
use dj_core::{MasterTap, Shared};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Premier argument qui transforme l'application en processus des visuels.
pub const CHILD_FLAG: &str = "--processus-visuels";

const PERIOD: Duration = Duration::from_millis(4);
/// Sans nouvelles pendant ce délai, le processus est considéré comme figé.
const HANG_LIMIT: Duration = Duration::from_secs(8);
/// Pendant la calibration, TensorRT peut compiler plusieurs minutes.
const CALIBRATION_LIMIT: Duration = Duration::from_secs(600);
/// Temps laissé au processus pour se fermer seul.
const EXIT_LIMIT: Duration = Duration::from_secs(3);
/// Les pannes plus anciennes sont oubliées.
const CRASH_MEMORY: Duration = Duration::from_secs(120);
/// À la deuxième panne rapprochée, repartir sans IA ; à la quatrième, abandonner.
const CRASHES_BEFORE_SAFE: usize = 2;
const CRASHES_BEFORE_STOP: usize = 4;
const LOG_LIMIT: u64 = 1 << 20;

#[derive(Clone, Debug)]
pub struct HostConfig {
    pub program: PathBuf,
    /// Arguments placés avant ceux du processus des visuels.
    pub args: Vec<OsString>,
    /// Dossier des modèles, de la calibration et du journal.
    pub data: PathBuf,
}

impl HostConfig {
    /// Relance le programme en cours : rien de plus à installer. Son `main` doit commencer par
    /// [`crate::child::run_if_requested`].
    pub fn current_program(data: PathBuf) -> std::io::Result<Self> {
        let args = vec![CHILD_FLAG.into()];
        Ok(Self {
            program: std::env::current_exe()?,
            args,
            data,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Stopped,
    Starting,
    Calibrating,
    Running,
    /// Panne : nouveau départ imminent.
    Restarting,
    /// Trop de pannes, ou démarrage impossible.
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct HostStatus {
    pub state: State,
    pub alive: Option<Alive>,
    /// Résumé de la calibration.
    pub calibration: String,
    /// Résultat du mini benchmark, s'il a déjà été lancé sur cet ordinateur.
    pub report: Option<Report>,
    /// Pannes depuis le démarrage, et la dernière.
    pub crashes: u32,
    pub last_crash: Option<String>,
    /// Vrai si l'IA est coupée après des pannes répétées.
    pub safe_mode: bool,
    /// Latence de la carte son mesurée en plus de celle qu'elle annonce, en secondes.
    pub extra_latency: Option<f64>,
    /// État de la source externe. `None` : les visuels suivent Rust-DJ.
    pub input: Option<InputState>,
    /// Derniers éclairs de kick : (entendu, visible), en secondes.
    pub kicks: VecDeque<(f64, f64)>,
}

impl HostStatus {
    /// Écart médian entre image et son, en ms. Positif : l'image est en retard.
    pub fn sync_error_ms(&self) -> Option<f32> {
        let mut v: Vec<f64> = self
            .kicks
            .iter()
            .map(|(heard, shown)| shown - heard)
            .collect();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).map(|s| (s * 1000.0) as f32)
    }
}

#[derive(Default)]
struct Control {
    stop: AtomicBool,
    status: Mutex<HostStatus>,
    /// Prise d'un nouveau moteur, à adopter en marche.
    next_tap: Mutex<Option<MasterTap>>,
    /// Nouvelle source à écouter, `Some(None)` pour revenir au moteur.
    next_source: Mutex<Option<Option<OpenSource>>>,
}

impl Control {
    fn status(&self) -> MutexGuard<'_, HostStatus> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_tap(&self) -> MutexGuard<'_, Option<MasterTap>> {
        self.next_tap.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_source(&self) -> MutexGuard<'_, Option<Option<OpenSource>>> {
        self.next_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Les visuels, vus de l'application. Aucune méthode n'attend le processus, sauf la destruction.
pub struct VisualHost {
    config: HostConfig,
    shared: Arc<Shared>,
    /// Présente quand les visuels sont arrêtés.
    tap: Option<MasterTap>,
    thread: Option<JoinHandle<MasterTap>>,
    control: Arc<Control>,
    commands: Option<Sender<Command>>,
    advance: f32,
    monitor: Option<OpenMonitor>,
    source: Option<OpenSource>,
}

impl VisualHost {
    pub fn new(tap: MasterTap, shared: Arc<Shared>, config: HostConfig) -> Self {
        Self {
            config,
            shared,
            tap: Some(tap),
            thread: None,
            control: Arc::default(),
            commands: None,
            advance: 0.0,
            monitor: None,
            source: None,
        }
    }

    /// Fournit une réécoute de la sortie, pour mesurer sa latence réelle. Avant [`Self::start`].
    pub fn set_monitor(&mut self, open: OpenMonitor) {
        self.monitor = Some(open);
    }

    /// Fait suivre aux visuels un autre son que celui de Rust-DJ, même en marche. `None` : Rust-DJ.
    pub fn set_source(&mut self, source: Option<OpenSource>) {
        self.source = source.clone();
        *self.control.next_source() = Some(source);
    }

    /// Branche les visuels sur le successeur d'un moteur perdu, sans les arrêter.
    pub fn set_tap(&mut self, tap: MasterTap) {
        self.reap();
        if self.thread.is_some() {
            *self.control.next_tap() = Some(tap);
        } else {
            self.tap = Some(tap);
        }
    }

    /// Démarre les visuels. Sans effet s'ils tournent ou finissent de s'arrêter.
    pub fn start(&mut self) {
        self.reap();
        let Some(tap) = self.tap.take() else { return };
        let (tx, rx) = bounded(16);
        let _ = tx.try_send(Command::Advance(self.advance));
        self.commands = Some(tx);
        self.control = Arc::default();
        self.control.status().state = State::Starting;
        let (config, control) = (self.config.clone(), Arc::clone(&self.control));
        let mut analysis = Analysis::new(tap, Arc::clone(&self.shared), self.monitor.clone());
        analysis.set_source(self.source.clone());
        let run = move || supervise(analysis, &config, &control, &rx);
        match std::thread::Builder::new()
            .name("dj-visuels".into())
            .spawn(run)
        {
            Ok(t) => self.thread = Some(t),
            // La prise audio est perdue avec le thread : les visuels resteront indisponibles.
            Err(e) => self.control.status().state = State::Failed(e.to_string()),
        }
    }

    /// Demande l'arrêt, sans attendre.
    pub fn stop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
        self.commands = None;
    }

    /// Vrai entre le démarrage et l'arrêt complet.
    pub fn active(&mut self) -> bool {
        self.reap();
        self.thread.is_some()
    }

    pub fn status(&self) -> HostStatus {
        self.control.status().clone()
    }

    pub fn recalibrate(&self) {
        self.command(Command::Recalibrate);
    }

    /// Avance l'image, en secondes, pour compenser un écran lent. Négatif : la retarde.
    pub fn set_advance(&mut self, seconds: f32) {
        self.advance = seconds.clamp(-0.5, 0.5);
        self.command(Command::Advance(self.advance));
    }

    /// Essaie tous les paliers. Les visuels se figent une dizaine de secondes, pas le son.
    pub fn benchmark(&self) {
        self.command(Command::Benchmark);
    }

    /// Impose un palier, conservé si les visuels redémarrent après une panne isolée.
    pub fn set_quality(&self, q: Quality) {
        self.command(Command::Quality(q));
    }

    pub fn command(&self, c: Command) {
        if let Some(tx) = &self.commands {
            let _ = tx.try_send(c);
        }
    }

    fn reap(&mut self) {
        if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            let old = self.thread.take().and_then(|t| t.join().ok());
            self.tap = self.control.next_tap().take().or(old);
        }
    }
}

impl Drop for VisualHost {
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Réglages à redonner à un processus relancé.
#[derive(Default)]
struct Wishes {
    advance: f32,
    quality: Option<Quality>,
}

enum End {
    /// L'utilisateur a fermé la fenêtre, ou l'application a demandé l'arrêt.
    Wanted,
    Crash(String),
}

fn supervise(
    mut analysis: Analysis,
    config: &HostConfig,
    control: &Control,
    commands: &Receiver<Command>,
) -> MasterTap {
    let mut crashes: VecDeque<Instant> = VecDeque::new();
    let mut wishes = Wishes::default();
    let last = loop {
        let safe = crashes.len() >= CRASHES_BEFORE_SAFE;
        {
            let mut s = control.status();
            (s.safe_mode, s.alive) = (safe, None);
            s.kicks.clear();
        }
        let end = match Link::open(config, safe, &analysis) {
            Ok(link) => link.run(&mut analysis, control, commands, &mut wishes, safe),
            Err(e) => break State::Failed(format!("lancement impossible : {e}")),
        };
        let End::Crash(why) = end else {
            break State::Stopped;
        };
        crashes.push_back(Instant::now());
        while crashes.front().is_some_and(|t| t.elapsed() > CRASH_MEMORY) {
            crashes.pop_front();
        }
        {
            let mut s = control.status();
            s.crashes += 1;
            s.last_crash = Some(why.clone());
            s.state = State::Restarting;
            // Ces nouvelles décrivaient le processus disparu.
            s.alive = None;
            s.kicks.clear();
        }
        if crashes.len() >= CRASHES_BEFORE_STOP {
            break State::Failed(why);
        }
        // Laisser le pilote graphique se remettre.
        std::thread::sleep(Duration::from_millis(300));
    };
    let mut s = control.status();
    (s.state, s.alive) = (last, None);
    drop(s);
    analysis.into_tap()
}

/// Un processus en cours et ses deux tubes, chacun servi par un thread : un tube plein ne bloque
/// que le sien.
struct Link {
    child: Child,
    out: Option<Sender<ToChild>>,
    news: Receiver<FromChild>,
}

impl Link {
    fn open(config: &HostConfig, safe: bool, analysis: &Analysis) -> std::io::Result<Self> {
        std::fs::create_dir_all(&config.data)?;
        let mut c = std::process::Command::new(&config.program);
        c.args(&config.args).arg("--donnees").arg(&config.data);
        if safe {
            c.arg("--sans-ia");
        }
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(journal(config));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows::Win32::System::Threading::{
                BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW,
            };
            // Le son et l'interface passent avant les visuels.
            c.creation_flags((BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW).0);
        }
        let mut child = c.spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(std::io::Error::other("tubes absents"));
        };
        // Environ une seconde de mesures.
        let (out, queue) = bounded::<ToChild>(128);
        let clock = Arc::clone(analysis.shared());
        std::thread::Builder::new()
            .name("dj-visuels-envoi".into())
            .spawn(move || {
                let mut stdin = stdin;
                for m in queue {
                    if m.write(&mut stdin, clock.clock.now()).is_err() {
                        return;
                    }
                }
            })?;
        let (tx, news) = bounded(64);
        std::thread::Builder::new()
            .name("dj-visuels-retour".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    // Une bibliothèque peut écrire autre chose sur la sortie : l'ignorer.
                    if let Ok(m) = serde_json::from_str(&line)
                        && tx.send(m).is_err()
                    {
                        return;
                    }
                }
            })?;
        Ok(Self {
            child,
            out: Some(out),
            news,
        })
    }

    fn run(
        mut self,
        analysis: &mut Analysis,
        control: &Control,
        commands: &Receiver<Command>,
        wishes: &mut Wishes,
        safe: bool,
    ) -> End {
        let mut last_news = Instant::now();
        let mut limit = CALIBRATION_LIMIT;
        let mut error = None;
        self.send(ToChild::Command(Command::Advance(wishes.advance)));
        // Après des pannes répétées, le palier choisi est peut-être en cause.
        if let Some(q) = wishes.quality.filter(|_| !safe) {
            self.send(ToChild::Command(Command::Quality(q)));
        }
        loop {
            if control.stop.load(Ordering::Relaxed) {
                return End::Wanted;
            }
            if let Some(tap) = control.next_tap().take() {
                analysis.set_tap(tap);
            }
            if let Some(source) = control.next_source().take() {
                analysis.set_source(source);
                control.status().kicks.clear();
            }
            analysis.poll(|f| self.send(ToChild::Features(Box::new(*f))));
            {
                let mut s = control.status();
                s.extra_latency = analysis.extra_latency();
                s.input = analysis.input().cloned();
            }
            for c in commands.try_iter() {
                match c {
                    Command::Advance(a) => wishes.advance = a,
                    Command::Quality(_) | Command::Benchmark if safe => continue,
                    Command::Quality(q) => wishes.quality = Some(q),
                    // Retour au choix automatique.
                    Command::Recalibrate => wishes.quality = None,
                    _ => {}
                }
                self.send(ToChild::Command(c));
            }
            while let Ok(m) = self.news.try_recv() {
                last_news = Instant::now();
                let mut s = control.status();
                match m {
                    FromChild::Calibrating => {
                        (s.state, limit) = (State::Calibrating, CALIBRATION_LIMIT);
                    }
                    FromChild::Ready(text) => {
                        (s.state, s.calibration, limit) = (State::Running, text, HANG_LIMIT);
                    }
                    FromChild::Report(r) => s.report = Some(r),
                    FromChild::Alive(a) => s.alive = Some(a),
                    FromChild::Kick { heard, shown } => {
                        if s.kicks.len() == 32 {
                            s.kicks.pop_front();
                        }
                        s.kicks.push_back((heard - analysis.lag(), shown));
                    }
                    FromChild::Error(e) => error = Some(e),
                }
            }
            match self.child.try_wait() {
                Ok(Some(code)) if code.success() => return End::Wanted,
                Ok(Some(code)) => {
                    // Les derniers messages arrivent parfois juste après la fin du processus.
                    while let Ok(m) = self.news.recv_timeout(Duration::from_millis(100)) {
                        if let FromChild::Error(e) = m {
                            error = Some(e);
                        }
                    }
                    return End::Crash(error.unwrap_or_else(|| format!("arrêt brutal ({code})")));
                }
                Ok(None) => {}
                Err(e) => return End::Crash(e.to_string()),
            }
            if last_news.elapsed() > limit {
                let _ = self.child.kill();
                return End::Crash("l'affichage ne répondait plus".into());
            }
            std::thread::sleep(PERIOD);
        }
    }

    /// File pleine : le processus n'écoute plus. Perdre la mesure, ne jamais attendre.
    fn send(&self, m: ToChild) {
        if let Some(out) = &self.out {
            let _ = out.try_send(m);
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // Fermer le tube demande au processus de se terminer.
        self.out = None;
        let end = Instant::now() + EXIT_LIMIT;
        while Instant::now() < end {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Erreurs du processus, y compris celles des pilotes, dans `visuels.log`.
fn journal(config: &HostConfig) -> Stdio {
    let path = config.data.join("visuels.log");
    let big = std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT);
    let mut o = std::fs::OpenOptions::new();
    o.create(true).write(true);
    if big {
        o.truncate(true)
    } else {
        o.append(true)
    };
    match o.open(path) {
        Ok(f) => {
            let mut w = BufWriter::new(&f);
            let _ = writeln!(w, "--- démarrage des visuels ---");
            drop(w);
            Stdio::from(f)
        }
        Err(_) => Stdio::null(),
    }
}
