//! Détection du matériel et calibration au premier démarrage.
//!
//! La calibration bloque le thread appelant : moins de 3 s de mesures, plus le chargement du
//! modèle. Le chargement est compté à part, car il dépend de l'accélérateur : une fraction de
//! seconde avec DirectML, plusieurs minutes pour une première compilation TensorRT.

use crate::ai_stylizer::{AiPaths, AiTarget, Os, Stylizer, Vendor};
use crate::benchmark::Report;
use crate::quality_manager::{Evidence, FRAME_BUDGET_MS, Profile, Quality, choose};
use crate::renderer_wgpu::{Draw, Globals, Gpu, GpuError, Renderer, offscreen, width};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Durée maximale des mesures.
const BENCH_LIMIT: Duration = Duration::from_millis(2900);
const FRAMES: usize = 30;
const WARMUP_INFERENCES: usize = 2;
const INFERENCES: usize = 8;
const BENCH_AI_SIZE: u32 = 512;
/// À augmenter si les shaders ou la méthode de mesure changent : les anciens résultats sont ignorés.
const CACHE_VERSION: u32 = 5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HardwareInfo {
    pub gpu: String,
    pub vendor_id: u32,
    pub backend: String,
    pub device_type: String,
    pub driver: String,
    pub unified_memory: bool,
    /// `None` : le système ne la donne pas.
    pub vram_total: Option<u64>,
    pub ram_total: u64,
    pub ram_available: u64,
    pub on_battery: bool,
    /// Rang DXGI (Windows), utilisé pour viser le même GPU avec DirectML.
    pub dxgi_index: Option<i32>,
}

impl HardwareInfo {
    pub fn detect(gpu: &Gpu) -> Self {
        let i = &gpu.info;
        // Inconnue = 0 : l'enveloppe d'une machine à mémoire unifiée est alors nulle, donc sans IA.
        let (ram_total, ram_available) = sysinfo::System::new().map_or((0, 0), |mut sys| {
            sys.refresh_memory();
            (sys.total_memory(), sys.available_memory())
        });
        let (dxgi_index, dxgi_vram) = dxgi(i.vendor, i.device).unzip();
        let unified = i.device_type == wgpu::DeviceType::IntegratedGpu
            || cfg!(all(target_os = "macos", target_arch = "aarch64"));
        Self {
            gpu: i.name.clone(),
            vendor_id: i.vendor,
            backend: i.backend.to_string(),
            device_type: format!("{:?}", i.device_type),
            driver: format!("{} {}", i.driver, i.driver_info).trim().to_owned(),
            unified_memory: unified,
            vram_total: if unified {
                None
            } else {
                dxgi_vram.or_else(|| vulkan_vram(gpu))
            },
            ram_total,
            ram_available,
            on_battery: on_battery(),
            dxgi_index,
        }
    }

    pub fn vendor(&self) -> Vendor {
        Vendor::from_pci(self.vendor_id)
    }

    /// Un nouveau pilote ou un nouveau modèle peut tout changer : ils font partie de la clé.
    fn cache_key(&self, paths: &AiPaths) -> String {
        format!(
            "{} | {} | {} | {}",
            self.gpu,
            self.driver,
            self.backend,
            paths.fingerprint()
        )
    }
}

/// wgpu ne donne pas la mémoire vidéo. Sous Windows, DXGI la connaît quel que soit le backend.
#[cfg(windows)]
fn dxgi(vendor: u32, device: u32) -> Option<(i32, u64)> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    // SAFETY: appels COM sans pointeur fourni par nous ; les objets sont libérés par leur Drop.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        (0..16)
            .map_while(|i| Some((i, factory.EnumAdapters1(i).ok()?.GetDesc1().ok()?)))
            .find(|(_, d)| (d.VendorId, d.DeviceId) == (vendor, device))
            .map(|(i, d)| (i as i32, d.DedicatedVideoMemory as u64))
    }
}

#[cfg(not(windows))]
fn dxgi(_: u32, _: u32) -> Option<(i32, u64)> {
    None
}

/// Plus grand tas local à la carte, d'après Vulkan.
#[cfg(any(windows, target_os = "linux"))]
fn vulkan_vram(gpu: &Gpu) -> Option<u64> {
    const DEVICE_LOCAL: u32 = 1;
    // SAFETY: lecture seule de propriétés, sur des poignées que wgpu garde valides pendant l'appel.
    let m = unsafe {
        let a = gpu.adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
        a.shared_instance()
            .raw_instance()
            .get_physical_device_memory_properties(a.raw_physical_device())
    };
    m.memory_heaps[..(m.memory_heap_count as usize).min(m.memory_heaps.len())]
        .iter()
        .filter(|h| h.flags.as_raw() & DEVICE_LOCAL != 0)
        .map(|h| h.size)
        .max()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn vulkan_vram(_: &Gpu) -> Option<u64> {
    None
}

/// Faux sur un ordinateur fixe, ou si l'état est inconnu.
pub fn on_battery() -> bool {
    use starship_battery::{Manager, State};
    let Ok(all) = Manager::new().and_then(|m| m.batteries()) else {
        return false;
    };
    all.flatten().any(|b| b.state() == State::Discharging)
}

/// Résultat d'une calibration, tel qu'enregistré.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Calibration {
    pub hardware: HardwareInfo,
    pub evidence: Evidence,
    pub quality: Quality,
    pub accelerator: Option<String>,
    /// Pourquoi l'IA est absente, s'il y a lieu.
    pub note: Option<String>,
    /// Durée des mesures, puis du chargement du modèle, en ms.
    pub bench_ms: u32,
    pub load_ms: u32,
    /// Résultat du mini benchmark, s'il a été lancé.
    #[serde(default)]
    pub report: Option<Report>,
    #[serde(skip)]
    pub from_cache: bool,
}

impl Calibration {
    pub fn ai_target(&self) -> AiTarget {
        AiTarget {
            vendor: self.hardware.vendor(),
            dxgi_index: self.hardware.dxgi_index,
            memory_limit: usize::try_from(self.evidence.memory_envelope()).unwrap_or(usize::MAX),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    entries: BTreeMap<String, Calibration>,
}

/// Session d'IA ouverte pendant la calibration, et sa taille : évite de la recharger.
pub type WarmStylizer = Option<(u32, Stylizer)>;

#[derive(Clone)]
pub struct HardwareProfiler {
    cache: PathBuf,
    paths: AiPaths,
    without_ai: bool,
}

impl HardwareProfiler {
    /// `data` : dossier de données de l'application.
    pub fn new(data: &Path, paths: AiPaths) -> Self {
        Self {
            cache: data.join("visual_profile.json"),
            paths,
            without_ai: false,
        }
    }

    /// N'ouvre jamais l'IA et n'enregistre rien : après une panne, pour repartir à coup sûr.
    pub fn without_ai(self) -> Self {
        Self {
            without_ai: true,
            ..self
        }
    }

    pub fn paths(&self) -> &AiPaths {
        &self.paths
    }

    /// Relit la calibration de cette machine, ou la fait. `force` : bouton « Recalibrer ».
    pub fn calibrate(
        &self,
        gpu: &Gpu,
        force: bool,
    ) -> Result<(Calibration, WarmStylizer), GpuError> {
        let hardware = HardwareInfo::detect(gpu);
        let key = hardware.cache_key(&self.paths);
        if !force
            && !self.without_ai
            && let Some(c) = self.load().entries.remove(&key)
        {
            return Ok((refresh(c, hardware), None));
        }
        let (c, warm) = self.measure(gpu, hardware)?;
        self.remember(&c);
        Ok((c, warm))
    }

    /// Enregistre une calibration, benchmark compris.
    pub fn remember(&self, c: &Calibration) {
        // Sur batterie, le GPU est bridé : ces mesures ne valent pas une fois branché.
        if !c.hardware.on_battery && !self.without_ai {
            self.save(c.hardware.cache_key(&self.paths), c);
        }
    }

    /// Fichier absent, abîmé ou d'une autre version : on recalibre, sans erreur.
    fn load(&self) -> CacheFile {
        std::fs::read(&self.cache)
            .ok()
            .and_then(|b| serde_json::from_slice::<CacheFile>(&b).ok())
            .filter(|c| c.version == CACHE_VERSION)
            .unwrap_or_default()
    }

    /// Un échec d'écriture coûte une calibration au prochain démarrage, rien de plus.
    fn save(&self, key: String, c: &Calibration) {
        let mut file = self.load();
        file.version = CACHE_VERSION;
        file.entries.insert(key, c.clone());
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.cache.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // Écrire à côté puis renommer : jamais de fichier à moitié écrit.
            let tmp = self.cache.with_extension("tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&file)?)?;
            std::fs::rename(tmp, &self.cache)
        };
        if let Err(e) = write() {
            eprintln!("dj-visual, calibration non enregistrée : {e}");
        }
    }

    fn measure(
        &self,
        gpu: &Gpu,
        hardware: HardwareInfo,
    ) -> Result<(Calibration, WarmStylizer), GpuError> {
        let mut evidence = Evidence {
            unified_memory: hardware.unified_memory,
            vram_total: hardware.vram_total,
            ram_total: hardware.ram_total,
            on_battery: hardware.on_battery,
            ..Default::default()
        };
        let target = Calibration {
            hardware: hardware.clone(),
            evidence,
            quality: Quality {
                profile: Profile::PureShaders,
                height: 1080,
            },
            accelerator: None,
            note: None,
            bench_ms: 0,
            load_ms: 0,
            report: None,
            from_cache: false,
        }
        .ai_target();

        // Hors chronomètre : compilation des shaders et du modèle.
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut bench = Bench {
            gpu,
            renderer: Renderer::new(gpu, format),
            view: offscreen(gpu, format, width(1080), 1080).create_view(&Default::default()),
            target: 1080,
            frame: 0,
        };
        let t0 = Instant::now();
        // Inutile de charger une IA que le palier interdira.
        let allowed = choose(&Evidence {
            frame_720_ms: 1.0,
            frame_1080_ms: 1.0,
            inference_ms: Some(1.0),
            ..evidence
        })
        .profile
            != Profile::PureShaders;
        let mut note = None;
        let mut ai = if self.without_ai {
            note = Some("désactivée après une panne".into());
            None
        } else if allowed {
            Stylizer::open(&self.paths, &target, BENCH_AI_SIZE)
                .map_err(|e| note = Some(e.to_string()))
                .ok()
        } else {
            note = Some("mémoire insuffisante ou alimentation sur batterie".into());
            None
        };
        let load_ms = t0.elapsed().as_millis() as u32;

        let start = Instant::now();
        let deadline = start + BENCH_LIMIT;
        // Réveille le GPU, dont la fréquence est basse au repos.
        bench.frames(1080, 10, deadline)?;
        evidence.frame_720_ms = percentile(bench.frames(720, FRAMES, deadline)?, 0.9);
        evidence.frame_1080_ms = percentile(bench.frames(1080, FRAMES, deadline)?, 0.9);

        // Quatre fois plus de pixels : inutile d'essayer si 1080p est déjà loin du compte.
        if evidence.frame_1080_ms < FRAME_BUDGET_MS / 2.0 {
            let times = bench.frames(2160, FRAMES, deadline)?;
            evidence.frame_2160_ms = Some(percentile(times, 0.9));
            // Retour au 1080p pour la suite.
            bench.frames(1080, 1, deadline)?;
        }

        if let Some(s) = &mut ai {
            let picture = bench.picture()?;
            match infer(s, &picture, deadline) {
                Ok(ms) => {
                    evidence.inference_ms = Some(ms);
                    if Instant::now() < deadline {
                        evidence.contended_frame_ms = bench.contended(s, &picture, deadline)?;
                    }
                }
                Err(e) => note = Some(e),
            }
        }
        let quality = choose(&evidence);
        let accelerator = ai.as_ref().map(|s| s.accelerator().name().to_owned());
        let warm = ai.filter(|_| {
            quality
                .profile
                .ai()
                .is_some_and(|p| p.size == BENCH_AI_SIZE)
        });
        let c = Calibration {
            hardware,
            evidence,
            quality,
            accelerator,
            note,
            bench_ms: start.elapsed().as_millis() as u32,
            load_ms,
            report: None,
            from_cache: false,
        };
        Ok((c, warm.map(|s| (BENCH_AI_SIZE, s))))
    }
}

/// Garde les mesures, mais tient compte de l'état actuel : batterie, mémoire ajoutée…
fn refresh(c: Calibration, hardware: HardwareInfo) -> Calibration {
    let evidence = Evidence {
        on_battery: hardware.on_battery,
        ram_total: hardware.ram_total,
        vram_total: hardware.vram_total,
        ..c.evidence
    };
    // Le benchmark n'a été enregistré que sur secteur.
    let report = c.report.filter(|_| !hardware.on_battery);
    Calibration {
        // Le benchmark a essayé chaque palier : son avis vaut mieux qu'une estimation.
        quality: report
            .as_ref()
            .and_then(Report::best)
            .map_or_else(|| choose(&evidence), |t| t.quality),
        report,
        evidence,
        hardware,
        from_cache: true,
        ..c
    }
}

pub(crate) fn percentile(mut v: Vec<f32>, p: f32) -> f32 {
    v.sort_by(f32::total_cmp);
    // Aucune mesure dans le temps imparti : infiniment lent, donc palier minimal.
    v.get(((v.len().max(1) - 1) as f32 * p).round() as usize)
        .copied()
        .unwrap_or(1e6)
}

/// Médiane des inférences, après échauffement.
fn infer(s: &mut Stylizer, picture: &[u8], deadline: Instant) -> Result<f32, String> {
    let mut out = Vec::new();
    let mut times = Vec::new();
    for i in 0..WARMUP_INFERENCES + INFERENCES {
        let ms = s
            .run(picture, &mut out)
            .map_err(|e| e.to_string())?
            .as_secs_f32()
            * 1000.0;
        if i >= WARMUP_INFERENCES {
            times.push(ms);
        }
        // Matériel très lent : se contenter de ce qu'on a, mais garder au moins une mesure.
        if Instant::now() > deadline {
            if times.is_empty() {
                times.push(ms);
            }
            break;
        }
    }
    Ok(percentile(times, 0.5))
}

struct Bench<'a> {
    gpu: &'a Gpu,
    renderer: Renderer,
    view: wgpu::TextureView,
    /// Hauteur de l'image finale.
    target: u32,
    frame: u32,
}

impl Bench<'_> {
    /// Une image de charge réaliste : toutes les bandes du spectre sont actives.
    fn one(&mut self, capture: bool) -> Result<(f32, f32), GpuError> {
        self.frame += 1;
        let t = self.frame as f32 / 60.0;
        let globals = Globals {
            time: t,
            beat: t * 2.0,
            bass: 0.8,
            mid: 0.6,
            treble: 0.7,
            level: 0.8,
            kick: 0.5,
            spectrum: std::array::from_fn(|i| 0.5 + 0.5 * (i as f32 + t).sin()),
            ai_amount: 1.0,
            layer_b: 1,
            ..Default::default()
        };
        self.renderer.draw_and_time(
            self.gpu,
            Draw {
                target: &self.view,
                target_size: (width(self.target), self.target),
                globals,
                capture: capture.then_some((0, globals)),
            },
        )
    }

    fn frames(&mut self, height: u32, n: usize, deadline: Instant) -> Result<Vec<f32>, GpuError> {
        if height.max(1080) != self.target {
            self.target = height.max(1080);
            let format = wgpu::TextureFormat::Rgba8Unorm;
            let t = offscreen(self.gpu, format, width(self.target), self.target);
            self.view = t.create_view(&Default::default());
        }
        self.renderer.set_height(height);
        let mut v = Vec::with_capacity(n);
        while v.len() < n && Instant::now() < deadline {
            v.push(self.one(false)?.0);
        }
        Ok(v)
    }

    fn picture(&mut self) -> Result<Vec<u8>, GpuError> {
        self.renderer.configure_ai(self.gpu, BENCH_AI_SIZE, 2);
        self.one(true)?;
        self.renderer
            .take_capture(|b, _| b.to_vec())
            .ok_or(GpuError::Lost)
    }

    /// Images 1080p à 60 Hz pendant que l'IA tourne à la cadence du palier Ultra. Durée vue du
    /// processeur : elle seule comprend l'attente derrière une inférence.
    fn contended(
        &mut self,
        s: &mut Stylizer,
        picture: &[u8],
        deadline: Instant,
    ) -> Result<Option<f32>, GpuError> {
        let stop = AtomicBool::new(false);
        let pace = Profile::Ultra
            .ai()
            .map_or(Duration::ZERO, |p| p.min_interval);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut out = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let t = Instant::now();
                    if s.run(picture, &mut out).is_err() {
                        break;
                    }
                    std::thread::sleep(pace.saturating_sub(t.elapsed()));
                }
            });
            self.renderer.set_height(1080);
            let mut times = Vec::new();
            let mut result = Ok(());
            while times.len() < FRAMES && Instant::now() < deadline {
                let t = Instant::now();
                // Comme en vrai : l'image pour l'IA est dessinée en plus.
                let _ = self.renderer.take_capture(|_, _| ());
                match self.one(times.len() % 2 == 0) {
                    Ok((_, wall)) => times.push(wall),
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
                std::thread::sleep(Duration::from_micros(16_667).saturating_sub(t.elapsed()));
            }
            stop.store(true, Ordering::Relaxed);
            // Trop peu d'images : pas de conclusion.
            result.map(|()| (times.len() >= 10).then(|| percentile(times, 0.9)))
        })
    }
}

impl std::fmt::Display for Calibration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
        let (h, e) = (&self.hardware, &self.evidence);
        writeln!(
            f,
            "GPU          : {} ({}, {}), pilote {}",
            h.gpu, h.backend, h.device_type, h.driver
        )?;
        match h.vram_total {
            _ if h.unified_memory => {
                writeln!(f, "Mémoire      : unifiée, {:.1} Gio", gb(h.ram_total))?
            }
            Some(v) => writeln!(
                f,
                "Mémoire      : {:.1} Gio dédiés, {:.1} Gio de RAM",
                gb(v),
                gb(h.ram_total)
            )?,
            None => writeln!(f, "Mémoire      : dédiée, taille inconnue")?,
        }
        writeln!(
            f,
            "Enveloppe    : {:.1} Gio pour visuels et IA",
            gb(e.memory_envelope())
        )?;
        writeln!(
            f,
            "Shaders      : 720p {:.2} ms, 1080p {:.2} ms (p90)",
            e.frame_720_ms, e.frame_1080_ms
        )?;
        if let Some(ms) = e.frame_2160_ms {
            writeln!(f, "Shaders 4K   : {ms:.2} ms (p90)")?;
        }
        match (e.inference_ms, &self.accelerator) {
            (Some(ms), Some(a)) => writeln!(f, "IA 512×512   : {ms:.1} ms (médiane), {a}")?,
            _ => writeln!(
                f,
                "IA           : indisponible, {}",
                self.note.as_deref().unwrap_or("raison inconnue")
            )?,
        }
        if let Some(ms) = e.contended_frame_ms {
            writeln!(f, "1080p avec IA: {ms:.2} ms (p90)")?;
        }
        let source = if self.from_cache {
            "relue du cache"
        } else {
            "mesurée"
        };
        writeln!(
            f,
            "Calibration  : {source}, {} ms + {} ms de chargement IA",
            self.bench_ms, self.load_ms
        )?;
        write!(
            f,
            "Palier       : {:?}, {}p",
            self.quality.profile, self.quality.height
        )
    }
}

/// Plateforme décrite en une ligne, pour les rapports de bogue.
pub fn platform() -> String {
    format!("{:?} {}", Os::current(), std::env::consts::ARCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(on_battery: bool) -> (HardwareInfo, Evidence) {
        let gib = 1u64 << 30;
        let h = HardwareInfo {
            gpu: "Carte".into(),
            vendor_id: 0x10de,
            backend: "vulkan".into(),
            device_type: "DiscreteGpu".into(),
            driver: "1.0".into(),
            unified_memory: false,
            vram_total: Some(16 * gib),
            ram_total: 32 * gib,
            ram_available: 20 * gib,
            on_battery,
            dxgi_index: None,
        };
        let e = Evidence {
            vram_total: h.vram_total,
            ram_total: h.ram_total,
            frame_720_ms: 1.0,
            frame_1080_ms: 2.0,
            inference_ms: Some(10.0),
            ..Default::default()
        };
        (h, e)
    }

    #[test]
    fn cache_roundtrip_and_damage() {
        let dir = std::env::temp_dir().join(format!("dj-visual-cache-{}", std::process::id()));
        let paths = AiPaths {
            runtime: "x".into(),
            models: "x".into(),
            cache: "x".into(),
        };
        let p = HardwareProfiler::new(&dir, paths);
        assert!(p.load().entries.is_empty());
        let (hardware, evidence) = sample(false);
        let key = hardware.cache_key(&p.paths);
        let c = Calibration {
            quality: choose(&evidence),
            hardware,
            evidence,
            accelerator: Some("CUDA".into()),
            note: None,
            bench_ms: 1,
            load_ms: 2,
            report: None,
            from_cache: false,
        };
        p.save(key.clone(), &c);
        let back = p.load().entries.remove(&key).expect("retrouvée");
        assert_eq!(
            (back.quality.profile, back.evidence),
            (Profile::Ultra, evidence)
        );
        // Débranché depuis : même mesures, palier de sécurité.
        assert_eq!(
            refresh(back, sample(true).0).quality.profile,
            Profile::PureShaders
        );
        let newer = HardwareInfo {
            driver: "2.0".into(),
            ..sample(false).0
        };
        assert_ne!(
            newer.cache_key(&p.paths),
            key,
            "nouveau pilote, nouvelle calibration"
        );
        std::fs::write(&p.cache, b"{ abime").expect("écriture");
        assert!(p.load().entries.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn percentiles() {
        assert_eq!(percentile(vec![3.0, 1.0, 2.0], 0.5), 2.0);
        assert!(
            percentile(vec![], 0.9) > 1000.0,
            "sans mesure, le pire est supposé"
        );
    }
}
