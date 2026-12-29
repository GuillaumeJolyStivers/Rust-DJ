//! Stylisation d'image par ONNX Runtime, sur son propre thread.
//!
//! Contrat du modèle : une entrée `[1, 3, N, N]` et une sortie de même forme, en `f32` RVB entre 0
//! et 1. Le modèle peut calculer en FP16 ou INT8 en interne (voir `tools/visuals/export_model.py`).
//!
//! Règle : jamais de repli sur le processeur. Un modèle qu'aucun accélérateur n'accepte en entier
//! est refusé, et les visuels continuent sans IA.

use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Apple,
    Qualcomm,
    Intel,
    Other,
}

impl Vendor {
    pub fn from_pci(id: u32) -> Self {
        match id & 0xffff {
            0x10de => Self::Nvidia,
            0x1002 | 0x1022 => Self::Amd,
            0x106b => Self::Apple,
            // 0x5143 : Vulkan. 0x4d4f4351 (« QCOM ») : DirectX.
            0x5143 | 0x4351 => Self::Qualcomm,
            0x8086 => Self::Intel,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accelerator {
    TensorRt,
    Cuda,
    DirectMl,
    MiGraphX,
    Rocm,
    CoreMl,
    Qnn,
}

impl Accelerator {
    pub fn name(self) -> &'static str {
        match self {
            Self::TensorRt => "TensorRT",
            Self::Cuda => "CUDA",
            Self::DirectMl => "DirectML",
            Self::MiGraphX => "MIGraphX",
            Self::Rocm => "ROCm",
            Self::CoreMl => "CoreML",
            Self::Qnn => "QNN",
        }
    }

    /// Le NPU Qualcomm calcule en entiers ; les autres préfèrent la demi-précision.
    fn precision(self) -> &'static str {
        if self == Self::Qnn { "int8" } else { "fp16" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
    MacOs,
}

impl Os {
    pub fn current() -> Self {
        match () {
            _ if cfg!(windows) => Self::Windows,
            _ if cfg!(target_os = "macos") => Self::MacOs,
            _ => Self::Linux,
        }
    }
}

/// Accélérateurs à essayer, du meilleur au moins bon.
pub fn candidates(os: Os, vendor: Vendor) -> &'static [Accelerator] {
    use Accelerator::*;
    match (os, vendor) {
        (Os::MacOs, _) => &[CoreMl],
        // DirectML en dernier : CUDA demande plusieurs Go de bibliothèques, souvent absentes.
        (Os::Windows, Vendor::Nvidia) => &[TensorRt, Cuda, DirectMl],
        (Os::Windows, Vendor::Qualcomm) => &[Qnn, DirectMl],
        (Os::Windows, _) => &[DirectMl],
        (Os::Linux, Vendor::Nvidia) => &[TensorRt, Cuda],
        // ONNX Runtime a remplacé ROCm par MIGraphX à partir de la version 1.23.
        (Os::Linux, Vendor::Amd) => &[MiGraphX, Rocm],
        (Os::Linux, _) => &[],
    }
}

/// Où trouver ONNX Runtime et les modèles. Rien n'est téléchargé.
#[derive(Clone, Debug)]
pub struct AiPaths {
    /// Bibliothèque ONNX Runtime. Chemin complet exigé : Windows en fournit une ancienne dans
    /// System32, qu'une recherche par nom chargerait par erreur.
    pub runtime: PathBuf,
    /// Dossier contenant `style_{taille}_{fp16|int8}.onnx`.
    pub models: PathBuf,
    /// Modèles déjà compilés par TensorRT ou CoreML.
    pub cache: PathBuf,
}

impl AiPaths {
    /// Disposition par défaut sous le dossier de données de l'application.
    pub fn in_dir(data: &Path) -> Self {
        let lib = match Os::current() {
            Os::Windows => "onnxruntime.dll",
            Os::MacOs => "libonnxruntime.dylib",
            Os::Linux => "libonnxruntime.so",
        };
        Self {
            runtime: std::env::var_os("ORT_DYLIB_PATH")
                .map_or_else(|| data.join("onnxruntime").join(lib), PathBuf::from),
            models: std::env::var_os("RUST_DJ_MODELS")
                .map_or_else(|| data.join("models"), PathBuf::from),
            cache: data.join("ai-cache"),
        }
    }

    pub fn model(&self, size: u32, precision: &str) -> PathBuf {
        self.models.join(format!("style_{size}_{precision}.onnx"))
    }

    /// Change dès que la bibliothèque ou un modèle change : invalide alors la calibration.
    pub fn fingerprint(&self) -> String {
        let stamp = |p: &Path| {
            let m = std::fs::metadata(p).ok()?;
            let t = m
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?;
            Some(format!("{}-{}", m.len(), t.as_secs()))
        };
        let mut parts = vec![stamp(&self.runtime)];
        for size in [384, 512, 768] {
            parts.extend(["fp16", "int8"].map(|p| stamp(&self.model(size, p))));
        }
        parts
            .into_iter()
            .map(|p| p.unwrap_or_else(|| "-".into()))
            .collect::<Vec<_>>()
            .join("|")
    }
}

/// Matériel visé par l'IA.
#[derive(Clone, Copy, Debug)]
pub struct AiTarget {
    pub vendor: Vendor,
    /// Rang du GPU de rendu selon DXGI, pour que DirectML choisisse le même.
    pub dxgi_index: Option<i32>,
    /// Plafond mémoire, en octets, pour les accélérateurs qui savent le respecter.
    pub memory_limit: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum StylizeError {
    #[error("ONNX Runtime absent ou inutilisable : {0}")]
    Runtime(String),
    #[error("aucun accélérateur utilisable ({0})")]
    NoAccelerator(String),
    #[error("inférence impossible : {0}")]
    Run(String),
}

pub use session::Stylizer;

#[cfg(feature = "ai")]
mod session {
    use super::*;
    use ort::ep::{self, ExecutionProviderDispatch};
    use ort::session::{Session, builder::GraphOptimizationLevel};
    use ort::value::TensorRef;
    use std::sync::OnceLock;

    /// Un modèle chargé sur un accélérateur, pour une taille d'image.
    pub struct Stylizer {
        session: Session,
        accelerator: Accelerator,
        size: u32,
        input: Vec<f32>,
    }

    /// ONNX Runtime ne se charge qu'une fois par processus. Un échec n'est pas mémorisé.
    fn environment(path: &Path) -> Result<&'static ort::environment::Environment, StylizeError> {
        static ENV: OnceLock<ort::environment::Environment> = OnceLock::new();
        if let Some(e) = ENV.get() {
            return Ok(e);
        }
        if !path.is_file() {
            return Err(StylizeError::Runtime(format!(
                "{} introuvable",
                path.display()
            )));
        }
        let env = ort::init_from(path)
            .map_err(|e| StylizeError::Runtime(e.to_string()))?
            .with_name("dj-visual")
            .build()
            .map_err(|e| StylizeError::Runtime(e.to_string()))?;
        Ok(ENV.get_or_init(|| env))
    }

    fn provider(
        a: Accelerator,
        paths: &AiPaths,
        t: &AiTarget,
    ) -> Result<ExecutionProviderDispatch, String> {
        let cache = paths.cache.join(a.name().to_lowercase());
        let cached = || -> Result<String, String> {
            std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
            Ok(cache.to_string_lossy().into_owned())
        };
        Ok(match a {
            Accelerator::TensorRt => ep::TensorRT::default()
                .with_fp16(true)
                .with_max_workspace_size(t.memory_limit)
                // Première compilation : souvent plus d'une minute. Ensuite, relue du disque.
                .with_engine_cache(true)
                .with_engine_cache_path(cached()?)
                .build(),
            Accelerator::Cuda => ep::CUDA::default()
                .with_memory_limit(t.memory_limit)
                .with_arena_extend_strategy(ep::ArenaExtendStrategy::SameAsRequested)
                // La recherche exhaustive par défaut ralentit beaucoup le premier passage.
                .with_conv_algorithm_search(ep::cuda::ConvAlgorithmSearch::Heuristic)
                .build(),
            Accelerator::DirectMl => match t.dxgi_index {
                Some(i) => ep::DirectML::default().with_device_id(i),
                None => ep::DirectML::default().with_performance_preference(
                    ep::directml::PerformancePreference::HighPerformance,
                ),
            }
            .build(),
            Accelerator::MiGraphX => ep::MIGraphX::default().build(),
            Accelerator::Rocm => ep::ROCm::default().with_mem_limit(t.memory_limit).build(),
            Accelerator::CoreMl => ep::CoreML::default()
                .with_model_format(ep::coreml::ModelFormat::MLProgram)
                .with_static_input_shapes(true)
                .with_model_cache_dir(cached()?)
                .build(),
            Accelerator::Qnn => ep::QNN::default()
                .with_backend_path("QnnHtp.dll")
                .with_performance_mode(ep::qnn::PerformanceMode::SustainedHighPerformance)
                // Sinon, la conversion f32 → entiers repart sur le processeur.
                .with_offload_graph_io_quantization(false)
                .build(),
        }
        // Un accélérateur demandé mais absent est une erreur, pas un repli silencieux.
        .error_on_failure())
    }

    /// Fichier livré à côté d'ONNX Runtime pour les accélérateurs en module séparé. Son absence
    /// évite une tentative de chargement longue et bruyante.
    fn module_missing(a: Accelerator, runtime: &Path) -> bool {
        let stem = match a {
            Accelerator::TensorRt => "tensorrt",
            Accelerator::Cuda => "cuda",
            Accelerator::MiGraphX => "migraphx",
            Accelerator::Rocm => "rocm",
            _ => return false,
        };
        let name = if cfg!(windows) {
            format!("onnxruntime_providers_{stem}.dll")
        } else {
            format!("libonnxruntime_providers_{stem}.so")
        };
        !runtime.with_file_name(name).is_file()
    }

    impl Stylizer {
        /// Essaie chaque accélérateur dans l'ordre. Lent (compilation) : jamais sur un thread qui
        /// dessine.
        pub fn open(paths: &AiPaths, target: &AiTarget, size: u32) -> Result<Self, StylizeError> {
            let env = environment(&paths.runtime)?;
            let mut why = Vec::new();
            for &a in candidates(Os::current(), target.vendor) {
                if module_missing(a, &paths.runtime) {
                    why.push(format!("{} : module absent", a.name()));
                    continue;
                }
                match Self::open_with(env, a, paths, target, size) {
                    Ok(s) => return Ok(s),
                    Err(e) => why.push(format!("{} : {e}", a.name())),
                }
            }
            if why.is_empty() {
                why.push("aucun pour ce matériel".into());
            }
            Err(StylizeError::NoAccelerator(why.join(" ; ")))
        }

        fn open_with(
            env: &ort::environment::Environment,
            accelerator: Accelerator,
            paths: &AiPaths,
            target: &AiTarget,
            size: u32,
        ) -> Result<Self, String> {
            let model = paths.model(size, accelerator.precision());
            if !model.is_file() {
                return Err(format!("{} introuvable", model.display()));
            }
            let ep = provider(accelerator, paths, target)?;
            let session = (|| -> ort::Result<Session> {
                let mut b = Session::builder(env)?
                    .with_optimization_level(GraphOptimizationLevel::Level3)?
                    // Échoue si une seule opération devait tourner sur le processeur.
                    .with_config_entry("session.disable_cpu_ep_fallback", "1")?
                    // Un seul thread, qui dort en attendant le GPU au lieu de tourner à vide.
                    .with_intra_threads(1)?
                    .with_config_entry("session.intra_op.allow_spinning", "0")?;
                if accelerator == Accelerator::DirectMl {
                    // Imposé par DirectML.
                    b = b
                        .with_memory_pattern(false)?
                        .with_parallel_execution(false)?;
                }
                b.with_execution_providers([ep])?.commit_from_file(&model)
            })()
            .map_err(|e| e.to_string())?;
            if session.inputs().len() != 1 || session.outputs().is_empty() {
                return Err("le modèle doit avoir une entrée et une sortie".into());
            }
            Ok(Self {
                session,
                accelerator,
                size,
                input: vec![0.0; (3 * size * size) as usize],
            })
        }

        pub fn accelerator(&self) -> Accelerator {
            self.accelerator
        }

        /// Stylise une image RVBA 8 bits dans `out`. Renvoie la durée totale, conversions comprises.
        pub fn run(&mut self, rgba: &[u8], out: &mut Vec<u8>) -> Result<Duration, StylizeError> {
            let start = Instant::now();
            let fail = |e: ort::Error| StylizeError::Run(e.to_string());
            let (n, side) = ((self.size * self.size) as usize, self.size as i64);
            if rgba.len() != 4 * n {
                return Err(StylizeError::Run(format!("image de {} octets", rgba.len())));
            }
            let (r, rest) = self.input.split_at_mut(n);
            let (g, b) = rest.split_at_mut(n);
            for (((px, r), g), b) in rgba.as_chunks::<4>().0.iter().zip(r).zip(g).zip(b) {
                (*r, *g, *b) = (
                    px[0] as f32 / 255.0,
                    px[1] as f32 / 255.0,
                    px[2] as f32 / 255.0,
                );
            }
            let tensor = TensorRef::from_array_view(([1, 3, side, side], self.input.as_slice()))
                .map_err(fail)?;
            let outputs = self.session.run(ort::inputs![tensor]).map_err(fail)?;
            let (_, y) = outputs[0].try_extract_tensor::<f32>().map_err(fail)?;
            if y.len() != 3 * n {
                return Err(StylizeError::Run(format!("sortie de {} valeurs", y.len())));
            }
            out.resize(4 * n, 255);
            // `as u8` sature et transforme NaN en 0 : aucune valeur ne peut poser problème.
            let byte = |x: f32| (x * 255.0 + 0.5) as u8;
            let ((r, rest), px) = (y.split_at(n), out.as_chunks_mut::<4>().0);
            let (g, b) = rest.split_at(n);
            for (((px, r), g), b) in px.iter_mut().zip(r).zip(g).zip(b) {
                *px = [byte(*r), byte(*g), byte(*b), 255];
            }
            Ok(start.elapsed())
        }
    }
}

#[cfg(not(feature = "ai"))]
mod session {
    use super::*;

    /// Compilé sans IA : ne s'ouvre jamais.
    pub struct Stylizer(std::convert::Infallible);

    impl Stylizer {
        pub fn open(_: &AiPaths, _: &AiTarget, _: u32) -> Result<Self, StylizeError> {
            Err(StylizeError::Runtime("compilé sans IA".into()))
        }
        pub fn accelerator(&self) -> Accelerator {
            match self.0 {}
        }
        pub fn run(&mut self, _: &[u8], _: &mut Vec<u8>) -> Result<Duration, StylizeError> {
            match self.0 {}
        }
    }
}

enum Command {
    Configure {
        epoch: u32,
        size: u32,
        min_interval: Duration,
    },
    Frame {
        epoch: u32,
        tag: u32,
        rgba: Vec<u8>,
    },
}

/// Réponses du thread d'IA.
#[derive(Debug)]
pub enum AiEvent {
    Ready(Accelerator),
    Frame {
        tag: u32,
        rgba: Vec<u8>,
        took: Duration,
    },
    Failed(StylizeError),
}

/// Thread d'IA. Le rendu ne l'attend jamais : une file pleine fait simplement sauter une image.
pub struct AiWorker {
    tx: Option<Sender<Command>>,
    rx: Receiver<(u32, AiEvent)>,
    pool: Vec<Vec<u8>>,
    /// Numéro de configuration : écarte les images d'une taille abandonnée.
    epoch: u32,
    pending: u32,
    thread: Option<JoinHandle<()>>,
}

impl AiWorker {
    /// `ready` : session déjà ouverte par la calibration, à réutiliser si la taille convient.
    pub fn spawn(
        paths: AiPaths,
        target: AiTarget,
        ready: Option<(u32, Stylizer)>,
    ) -> std::io::Result<Self> {
        let (tx, commands) = bounded(4);
        let (events, rx) = bounded(8);
        let thread = std::thread::Builder::new()
            .name("dj-visual-ia".into())
            .spawn(move || {
                lower_priority();
                work(&paths, &target, ready, &commands, &events);
            })?;
        Ok(Self {
            tx: Some(tx),
            rx,
            pool: Vec::new(),
            epoch: 0,
            pending: 0,
            thread: Some(thread),
        })
    }

    pub fn configure(&mut self, size: u32, min_interval: Duration) {
        self.epoch += 1;
        self.pending = 0;
        self.send(Command::Configure {
            epoch: self.epoch,
            size,
            min_interval,
        });
    }

    /// Vrai si une image envoyée maintenant serait traitée sans attendre derrière une autre.
    pub fn idle(&self) -> bool {
        self.pending == 0
    }

    pub fn submit(&mut self, tag: u32, rgba: &[u8]) {
        let mut buf = self.pool.pop().unwrap_or_default();
        buf.clear();
        buf.extend_from_slice(rgba);
        if self.send(Command::Frame {
            epoch: self.epoch,
            tag,
            rgba: buf,
        }) {
            self.pending += 1;
        }
    }

    /// Rend un tampon reçu, pour éviter d'allouer à chaque image.
    pub fn recycle(&mut self, buf: Vec<u8>) {
        if self.pool.len() < 4 {
            self.pool.push(buf);
        }
    }

    pub fn try_event(&mut self) -> Option<AiEvent> {
        loop {
            match self.rx.try_recv() {
                Ok((epoch, _)) if epoch != self.epoch => {}
                Ok((_, e)) => {
                    if !matches!(e, AiEvent::Ready(_)) {
                        self.pending = self.pending.saturating_sub(1);
                    }
                    return Some(e);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
            }
        }
    }

    fn send(&self, c: Command) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.try_send(c).is_ok())
    }
}

impl AiWorker {
    /// Demande l'arrêt sans attendre : le modèle est libéré sur le thread d'IA.
    pub fn retire(&mut self) {
        // Fermer les deux sens débloque le thread, où qu'il en soit.
        self.tx = None;
        self.rx = bounded(0).1;
    }

    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for AiWorker {
    /// Peut attendre jusqu'à 2 s : préférer [`AiWorker::retire`] pendant le rendu.
    fn drop(&mut self) {
        self.retire();
        // Laisser finir l'inférence en cours : quitter pendant un calcul GPU fait planter certains
        // pilotes. Mais une compilation de modèle peut durer, et l'application doit se fermer.
        let Some(t) = self.thread.take() else { return };
        let end = Instant::now() + Duration::from_secs(2);
        while !t.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn work(
    paths: &AiPaths,
    target: &AiTarget,
    mut spare: Option<(u32, Stylizer)>,
    commands: &Receiver<Command>,
    events: &Sender<(u32, AiEvent)>,
) {
    let mut current: Option<(Stylizer, Duration)> = None;
    let mut out = Vec::new();
    let mut last = Instant::now();
    for c in commands {
        let (epoch, event) = match c {
            Command::Configure {
                epoch,
                size,
                min_interval,
            } => {
                // Libérer l'ancien modèle avant de charger le suivant : jamais deux en mémoire.
                current = None;
                let opened = match spare.take().filter(|(n, _)| *n == size) {
                    Some((_, s)) => Ok(s),
                    None => Stylizer::open(paths, target, size),
                };
                match opened {
                    Ok(s) => {
                        let a = s.accelerator();
                        current = Some((s, min_interval));
                        (epoch, AiEvent::Ready(a))
                    }
                    Err(e) => (epoch, AiEvent::Failed(e)),
                }
            }
            Command::Frame {
                epoch,
                tag,
                mut rgba,
            } => {
                let Some((s, min_interval)) = &mut current else {
                    continue;
                };
                std::thread::sleep(min_interval.saturating_sub(last.elapsed()));
                last = Instant::now();
                match s.run(&rgba, &mut out) {
                    Ok(took) => {
                        std::mem::swap(&mut rgba, &mut out);
                        (epoch, AiEvent::Frame { tag, rgba, took })
                    }
                    Err(e) => (epoch, AiEvent::Failed(e)),
                }
            }
        };
        if events.send((epoch, event)).is_err() {
            return;
        }
    }
}

/// L'IA passe après tout le reste, surtout après le décodage des pistes.
fn lower_priority() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: pseudo-poignée du thread courant, toujours valide.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_follow_the_hardware() {
        use Accelerator::*;
        assert_eq!(
            candidates(Os::Windows, Vendor::Nvidia),
            [TensorRt, Cuda, DirectMl]
        );
        assert_eq!(candidates(Os::Windows, Vendor::Qualcomm), [Qnn, DirectMl]);
        assert_eq!(candidates(Os::Windows, Vendor::Amd), [DirectMl]);
        assert_eq!(candidates(Os::Linux, Vendor::Amd), [MiGraphX, Rocm]);
        assert_eq!(candidates(Os::MacOs, Vendor::Apple), [CoreMl]);
        assert_eq!(Vendor::from_pci(0x4d4f_4351), Vendor::Qualcomm);
    }

    #[test]
    fn a_missing_runtime_is_reported_not_fatal() {
        let dir = std::env::temp_dir().join("dj-visual-absent");
        let paths = AiPaths {
            runtime: dir.join("rien.dll"),
            models: dir.clone(),
            cache: dir,
        };
        let target = AiTarget {
            vendor: Vendor::Nvidia,
            dxgi_index: None,
            memory_limit: 1 << 30,
        };
        let mut w = AiWorker::spawn(paths, target, None).expect("thread");
        w.configure(512, Duration::ZERO);
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Some(e) = w.try_event() {
                assert!(
                    matches!(e, AiEvent::Failed(StylizeError::Runtime(_))),
                    "{e:?}"
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("aucune réponse");
    }
}
