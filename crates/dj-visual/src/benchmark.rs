//! Mini benchmark : pour chaque palier, est-il utilisable sur cet ordinateur, à combien d'images par
//! seconde, et quel retard du son faut-il pour que tout reste synchronisé ?
//!
//! Le vrai moteur visuel tourne quelques secondes par palier, hors écran, sur une musique simulée.

use crate::audio_bridge::AudioFeatures;
use crate::profiler::{Calibration, HardwareProfiler, percentile};
use crate::quality_manager::{FRAME_BUDGET_MS, Profile, Quality, WATCHDOG_LIMIT_MS, refusal};
use crate::renderer_wgpu::{Gpu, GpuError, HEIGHTS, offscreen, width};
use crate::visual_engine::{LEAD_MARGIN_S, MAX_LEAD_S, VisualEngine};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Images d'IA par seconde à partir desquelles la qualité maximale est conseillée.
const MAX_MIN_AI_FPS: f32 = 24.0;
/// Du meilleur au plus léger.
const WITH_AI: [Profile; 4] = [
    Profile::Max,
    Profile::Ultra,
    Profile::Balanced,
    Profile::AsyncLoops,
];
/// À la cadence de l'écran : comportement de l'IA en conditions réelles.
const PACED: Duration = Duration::from_millis(1300);
/// Puis sans pause : peu chargée, une carte graphique ralentit et paraîtrait plus lente qu'elle n'est.
const BURST: Duration = Duration::from_millis(500);
const WARM_UP: Duration = Duration::from_millis(250);
/// TensorRT peut compiler un modèle pendant plusieurs minutes, une seule fois.
const LOAD_LIMIT: Duration = Duration::from_secs(300);
/// Entre un son et sa mesure utilisable par l'affichage : bloc d'analyse, thread, tube, une image.
const ANALYSIS_S: f64 = 0.035;
/// Sous cette cadence, le mouvement paraît saccadé.
const MIN_FPS: f32 = 30.0;
const SMOOTH_FPS: f32 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// Au moins 60 images/s, avec 20 % de marge.
    Smooth,
    /// De 30 à 60 images/s : le garde-fou baisserait la qualité.
    Choppy,
    No,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tier {
    pub quality: Quality,
    pub verdict: Verdict,
    /// Cadence tenable avec 20 % de marge, sans tenir compte de l'écran.
    pub max_fps: f32,
    /// Images stylisées par seconde.
    pub ai_fps: f32,
    /// Retard du son nécessaire, en ms.
    pub delay_ms: u32,
    /// Pourquoi ce palier est inutilisable.
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// Fréquence de l'écran pour lequel les retards sont calculés.
    pub screen_hz: f32,
    pub tiers: Vec<Tier>,
    pub took_ms: u32,
}

impl Report {
    /// Meilleur palier fluide. L'IA en 768×768 n'est conseillée que si elle suit le mouvement :
    /// plus nette mais plus lente, elle n'est pas meilleure.
    pub fn best(&self) -> Option<&Tier> {
        self.tiers.iter().find(|t| {
            let follows = t.quality.profile != Profile::Max || t.ai_fps >= MAX_MIN_AI_FPS;
            t.verdict == Verdict::Smooth && follows
        })
    }

    /// Cadence visible : l'écran limite toujours.
    pub fn fps(&self, t: &Tier) -> f32 {
        t.max_fps.min(self.screen_hz)
    }
}

/// `turnaround_s` : de la demande d'une image stylisée jusqu'à la suivante. 0 sans IA en direct.
fn delay_ms(fps: f32, turnaround_s: f64) -> u32 {
    let screen = 1.5 / fps.max(10.0) as f64;
    let ai = if turnaround_s > 0.0 {
        turnaround_s + LEAD_MARGIN_S
    } else {
        0.0
    };
    ((screen + ANALYSIS_S + ai) * 100.0 - 1e-6).ceil() as u32 * 10
}

fn verdict(max_fps: f32) -> Verdict {
    match max_fps {
        f if f >= SMOOTH_FPS => Verdict::Smooth,
        f if f >= MIN_FPS => Verdict::Choppy,
        _ => Verdict::No,
    }
}

/// Bloque le thread appelant une dizaine de secondes. Aucune autre IA ne doit tourner.
pub(crate) fn run(
    gpu: &Gpu,
    profiler: &HardwareProfiler,
    calibration: &Calibration,
    screen_hz: f32,
) -> Result<Report, GpuError> {
    let start = Instant::now();
    let try_one = |profile: Profile, height| -> Result<Tier, GpuError> {
        let quality = Quality { profile, height };
        // Sans accélérateur, inutile de recharger l'IA pour échouer à chaque palier.
        let refused = match (profile.ai(), calibration.evidence.inference_ms) {
            (Some(_), None) => Some(
                calibration
                    .note
                    .clone()
                    .unwrap_or_else(|| "IA indisponible".into()),
            ),
            _ => refusal(&calibration.evidence, profile).map(str::to_owned),
        };
        let result = match refused {
            Some(r) => Err(r),
            None => measure(gpu, profiler, calibration, quality, screen_hz)?,
        };
        Ok(match result {
            Ok(m) => m.tier(quality, screen_hz),
            Err(reason) => Tier {
                quality,
                verdict: Verdict::No,
                max_fps: 0.0,
                ai_fps: 0.0,
                delay_ms: 0,
                reason: Some(reason),
            },
        })
    };
    // Le fond seul d'abord : la meilleure définition fluide sert de départ aux paliers avec IA.
    let plain = HEIGHTS
        .into_iter()
        .rev()
        .map(|h| try_one(Profile::PureShaders, h))
        .collect::<Result<Vec<_>, _>>()?;
    let top = plain.iter().find(|t| t.verdict == Verdict::Smooth);
    let top = top.map_or(1080, |t| t.quality.height.max(1080));
    let mut tiers = Vec::new();
    for profile in WITH_AI {
        let mut tier = try_one(profile, top)?;
        for h in HEIGHTS
            .into_iter()
            .rev()
            .filter(|h| (1080..top).contains(h))
        {
            if tier.verdict == Verdict::Smooth || tier.max_fps == 0.0 {
                break;
            }
            tier = try_one(profile, h)?;
        }
        tiers.push(tier);
    }
    tiers.extend(plain);
    Ok(Report {
        screen_hz,
        tiers,
        took_ms: start.elapsed().as_millis() as u32,
    })
}

struct Measured {
    /// Durée d'une image, attente derrière l'IA comprise, au 95e centile.
    cost_ms: f32,
    ai_fps: f32,
    turnaround_s: f64,
}

impl Measured {
    fn tier(self, quality: Quality, screen_hz: f32) -> Tier {
        let max_fps = 1000.0 / self.cost_ms.max(0.01) * (WATCHDOG_LIMIT_MS / FRAME_BUDGET_MS);
        let live = quality.profile.ai().is_some_and(|p| !p.looped);
        let mut verdict = verdict(max_fps);
        let mut reason = (verdict == Verdict::No).then(|| "carte graphique trop lente".to_owned());
        if live && self.turnaround_s > MAX_LEAD_S {
            verdict = Verdict::No;
            reason = Some("IA trop lente pour suivre la musique".into());
        }
        Tier {
            quality,
            verdict,
            max_fps,
            ai_fps: self.ai_fps,
            // Les boucles sont préparées à l'avance : elles tombent sur les temps sans retard.
            delay_ms: delay_ms(
                screen_hz.min(max_fps),
                if live { self.turnaround_s } else { 0.0 },
            ),
            reason,
        }
    }
}

fn measure(
    gpu: &Gpu,
    profiler: &HardwareProfiler,
    calibration: &Calibration,
    quality: Quality,
    screen_hz: f32,
) -> Result<Result<Measured, String>, GpuError> {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let height = quality.height.max(1080);
    let size = (width(height), height);
    let view = offscreen(gpu, format, size.0, size.1).create_view(&Default::default());
    let calibration = Calibration {
        quality,
        ..calibration.clone()
    };
    let mut engine = VisualEngine::pinned(gpu, format, profiler.clone(), calibration);
    let looped = quality.profile.ai().is_some_and(|p| p.looped);
    let start = Instant::now();
    let (mut next, mut fed) = (start, 0u32);
    let period = Duration::from_secs_f32(1.0 / screen_hz.max(10.0));
    // Sans IA, seule la limite de la carte compte.
    let paced = quality.profile.ai().map_or(Duration::ZERO, |_| PACED);
    let mut from: Option<(Instant, u32)> = None;
    let mut ai: Option<(f32, f64)> = None;
    let mut costs = Vec::new();
    loop {
        let now = start.elapsed().as_secs_f64();
        // Musique connue une seconde à l'avance : l'IA montre ainsi ce dont elle a besoin.
        while (fed as f64) * 0.01 < now + 1.0 {
            engine.listen(music(fed));
            fed += 1;
        }
        let t = Instant::now();
        let report = engine.frame(gpu, &view, size, now)?;
        gpu.wait()?;
        let cost = t.elapsed().as_secs_f32() * 1000.0;
        if report.quality.profile != quality.profile {
            let note = engine.calibration().note.clone();
            return Ok(Err(note.unwrap_or_else(|| "IA indisponible".into())));
        }
        match from {
            Some((t0, first)) => {
                let elapsed = t0.elapsed();
                if let Some((ai_fps, turnaround_s)) = ai {
                    costs.push(cost);
                    if elapsed > paced + BURST {
                        return Ok(Ok(Measured {
                            cost_ms: percentile(costs, 0.95),
                            ai_fps,
                            turnaround_s,
                        }));
                    }
                    continue;
                }
                if elapsed >= paced {
                    let done = (engine.inferences() - first) as f32;
                    ai = Some((
                        done / elapsed.as_secs_f32().max(1e-3),
                        engine.ai_turnaround().unwrap_or(0.0),
                    ));
                }
            }
            None => {
                // Une boucle met plusieurs secondes à se remplir : il suffit que l'IA travaille.
                let ready = match quality.profile.ai() {
                    None => true,
                    Some(_) if looped => engine.inferences() >= 1,
                    Some(_) => report.ai_amount >= 1.0,
                };
                if ready && start.elapsed() > WARM_UP {
                    engine.forget_turnaround();
                    from = Some((Instant::now(), engine.inferences()));
                } else if start.elapsed() > LOAD_LIMIT {
                    return Ok(Err("chargement de l'IA trop long".into()));
                }
            }
        }
        next = (next + period).max(Instant::now());
        std::thread::sleep(next - Instant::now());
    }
}

/// Musique dense à 120 BPM, une mesure toutes les 10 ms.
fn music(i: u32) -> AudioFeatures {
    let time = i as f64 * 0.01;
    AudioFeatures {
        time,
        beat: time * 2.0,
        bpm: 120.0,
        bass: 0.8,
        mid: 0.6,
        treble: 0.7,
        level: 0.8,
        kicks: i / 50 + 1,
        spectrum: std::array::from_fn(|n| 0.5 + 0.5 * (n as f32 + time as f32).sin()),
    }
}

/// Nom d'un palier pour l'utilisateur.
pub fn label(q: Quality) -> String {
    let what = match q.profile {
        Profile::Max => "IA en direct, qualité maximale",
        Profile::Ultra => "IA en direct, haute qualité",
        Profile::Balanced => "IA en direct, allégée",
        Profile::AsyncLoops => "Boucles d'IA",
        Profile::PureShaders => "Sans IA",
    };
    match q.height {
        2160 => format!("{what}, 4K"),
        h => format!("{what}, {h}p"),
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "Écran {:.0} Hz, test de {:.1} s",
            self.screen_hz,
            self.took_ms as f32 / 1000.0
        )?;
        for t in &self.tiers {
            write!(f, "{:<38}", label(t.quality))?;
            let ai = match t.ai_fps > 0.0 {
                true => format!(", {:.0} images d'IA/s", t.ai_fps),
                false => String::new(),
            };
            match (&t.reason, t.verdict) {
                (Some(r), _) => writeln!(f, "non : {r}")?,
                (None, v) => writeln!(
                    f,
                    "{} : {:.0} images/s (jusqu'à {:.0}), retard {} ms{ai}",
                    if v == Verdict::Smooth {
                        "oui"
                    } else {
                        "saccadé"
                    },
                    self.fps(t),
                    t.max_fps,
                    t.delay_ms
                )?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tier(profile: Profile, cost_ms: f32, turnaround_s: f64) -> Tier {
        let q = Quality {
            profile,
            height: 1080,
        };
        Measured {
            cost_ms,
            ai_fps: 20.0,
            turnaround_s,
        }
        .tier(q, 60.0)
    }

    #[test]
    fn verdicts_and_delays() {
        let ultra = tier(Profile::Ultra, 2.0, 0.09);
        assert_eq!((ultra.verdict, ultra.delay_ms), (Verdict::Smooth, 180));
        assert_eq!(tier(Profile::Ultra, 20.0, 0.09).verdict, Verdict::Choppy);
        let slow = tier(Profile::Balanced, 2.0, 0.5);
        assert!(slow.verdict == Verdict::No && slow.reason.is_some());
        // Mêmes durées d'IA, mais les boucles n'attendent rien.
        let loops = tier(Profile::AsyncLoops, 2.0, 0.5);
        assert_eq!((loops.verdict, loops.delay_ms), (Verdict::Smooth, 60));
        assert_eq!(tier(Profile::PureShaders, 60.0, 0.0).verdict, Verdict::No);

        let tiers = vec![slow, tier(Profile::PureShaders, 1.0, 0.0), loops];
        let r = Report {
            screen_hz: 60.0,
            tiers,
            took_ms: 1,
        };
        let best = r.best().expect("un palier fluide");
        assert_eq!(best.quality.profile, Profile::PureShaders);
        assert_eq!(r.fps(best), 60.0, "l'écran limite la cadence");

        // 20 images d'IA/s : utilisable, mais le palier suivant est conseillé.
        let max = tier(Profile::Max, 2.0, 0.09);
        assert_eq!(max.verdict, Verdict::Smooth);
        let mut r = Report {
            screen_hz: 60.0,
            tiers: vec![max, ultra],
            took_ms: 1,
        };
        assert_eq!(r.best().unwrap().quality.profile, Profile::Ultra);
        r.tiers[0].ai_fps = 28.0;
        assert_eq!(r.best().unwrap().quality.profile, Profile::Max);
    }
}
