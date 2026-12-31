//! Visuels en direct sur une boucle de test ou un fichier audio.
//!
//! ```text
//! cargo run --release -p dj-visual --example visuels -- [fichier] [options]
//!   --donnees DOSSIER   modèles, ONNX Runtime et calibration (défaut : target/visuels)
//!   --recalibrer        ignore la calibration enregistrée
//!   --palier NOM        max, ultra, balanced, asyncloops ou pureshaders
//!   --hauteur N         définition maximale du fond avec --palier (540 à 2160) ; sans fenêtre,
//!                       taille de l'image
//!   --muet              coupe le son, pas les visuels
//!   --retard SECONDES   retard du son de la salle (défaut : 0.5)
//!   --benchmark         dit quels visuels cet ordinateur supporte, à quelle cadence et avec quel
//!                       retard du son
//!   --mesure SECONDES   sans fenêtre et sans son : affiche des mesures, code 1 si coupure audio
//!   --captures DOSSIER  avec --mesure : enregistre une image PNG par seconde
//!   --etrangler         avec --mesure : surcharge le GPU, pour voir agir le garde-fou
//!   --synchro SECONDES  comme en vrai, dans deux processus : réécoute le son sortant (très faible)
//!                       et compare avec les images. Windows seulement.
//!   --externe           les visuels écoutent la sortie de Windows, comme un son d'un autre logiciel
//!   --rapide            mode à faible latence, partagé ou sinon exclusif (Windows)
//!   --sans-fenetre      avec --synchro : n'ouvre pas de fenêtre
//!   --panne GENRE       avec --synchro : provoque un `plantage` ou un `blocage` à mi-parcours
//! ```
//!
//! Dans la fenêtre : R recalibre, F bascule en plein écran, Échap quitte.

use dj_audio::{Access, AudioOutput, OutputConfig, StreamStatus};
use dj_core::analysis::detect_beat_grid;
use dj_core::*;
#[cfg(windows)]
use dj_visual::audio_bridge::{Analyzer, HOP};
use dj_visual::ipc::Command;
use dj_visual::{
    AiPaths, Analysis, AudioFeatures, Gpu, HardwareProfiler, HostConfig, Profile, Quality, State,
    VisualEngine, VisualHost, renderer_wgpu,
};
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct Options {
    file: Option<PathBuf>,
    data: PathBuf,
    recalibrate: bool,
    profile: Option<Profile>,
    mute: bool,
    measure: Option<f32>,
    captures: Option<PathBuf>,
    choke: bool,
    delay: f32,
    sync: Option<f32>,
    windowless: bool,
    fast: bool,
    external: bool,
    height: u32,
    benchmark: bool,
    failure: Option<Command>,
}

fn options() -> Res<Options> {
    let mut o = Options {
        data: "target/visuels".into(),
        delay: 0.5,
        height: 1080,
        ..Default::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("valeur manquante après {a}"))
        };
        match a.as_str() {
            "--donnees" => o.data = value()?.into(),
            "--recalibrer" => o.recalibrate = true,
            "--palier" => {
                let v = value()?.to_lowercase();
                let found = Profile::ALL
                    .into_iter()
                    .find(|p| format!("{p:?}").to_lowercase() == v);
                o.profile = Some(found.ok_or("palier inconnu")?);
            }
            "--muet" => o.mute = true,
            "--mesure" => o.measure = Some(value()?.parse()?),
            "--captures" => o.captures = Some(value()?.into()),
            "--etrangler" => o.choke = true,
            "--retard" => o.delay = value()?.parse()?,
            "--synchro" => o.sync = Some(value()?.parse()?),
            "--sans-fenetre" => o.windowless = true,
            "--externe" => o.external = true,
            "--rapide" => o.fast = true,
            "--hauteur" => o.height = value()?.parse()?,
            "--benchmark" => o.benchmark = true,
            "--panne" => {
                o.failure = Some(match value()?.as_str() {
                    "plantage" => Command::Crash,
                    "blocage" => Command::Hang,
                    _ => return Err("panne inconnue".into()),
                });
            }
            f if !f.starts_with("--") => o.file = Some(f.into()),
            _ => return Err(format!("option inconnue : {a}").into()),
        }
    }
    Ok(o)
}

/// Quatre mesures à 126 BPM : grosse caisse, charleston, basse et accord.
fn test_loop() -> (Arc<TrackBuffer>, BeatGrid) {
    const SR: u32 = 48_000;
    let beat = 60.0 / 126.0;
    // Un temps de plus que la boucle, qui doit tenir entièrement dans la piste.
    let n = (beat * 17.0 * SR as f32) as usize;
    let samples: Vec<f32> = (0..n)
        .flat_map(|i| {
            let t = i as f32 / SR as f32;
            let p = t % beat;
            let kick =
                (TAU * (48.0 * p + 3.5 * (1.0 - (-p * 32.0).exp()))).sin() * (-p * 9.0).exp();
            let h = (t + beat * 0.5) % beat;
            let hat = ((i as f32 * 12.9898).sin() * 43_758.547).fract() * (-h * 45.0).exp();
            let duck = (p / beat).min(1.0);
            let root = [55.0, 55.0, 65.4, 49.0][(t / (beat * 4.0)) as usize % 4];
            let bass = (TAU * root * t).sin() * duck;
            let pad: f32 = [4.0, 4.76, 6.0]
                .iter()
                .map(|m| (TAU * root * m * t).sin())
                .sum::<f32>()
                * duck;
            let v = 0.6 * kick + 0.14 * hat + 0.22 * bass + 0.05 * pad;
            [v, v]
        })
        .collect();
    (
        TrackBuffer::from_interleaved(1, SR, &samples),
        BeatGrid {
            bpm: 126.0,
            first_beat: 0.0,
            sample_rate: SR,
        },
    )
}

/// Gain de la mesure de synchro : inaudible en pratique, mais largement mesurable.
const PROBE_GAIN: f32 = 0.002;

fn start_audio(o: &Options) -> Res<(AudioOutput, EngineHandles, MasterTap)> {
    let (mut engine, mut h) = Engine::new(48_000, 1);
    let tap = engine.attach_tap();
    // Le gain master est appliqué après la copie : les visuels réagissent même sans son.
    let gain = match () {
        () if o.sync.is_some() => PROBE_GAIN,
        () if o.mute || o.measure.is_some() => 0.0,
        () => 0.5,
    };
    h.shared.params.set(ParamId::MasterGain, gain);
    h.shared.params.set_master_delay(o.delay);
    h.shared.params.set(ParamId::Crossfader, -1.0);
    let (track, grid, looped) = match &o.file {
        Some(f) => {
            let (track, _) =
                dj_audio::decode::decode_file(f, 1, &AtomicBool::new(false), |_, _| {})?;
            let grid = detect_beat_grid(&track);
            (track, grid, false)
        }
        None => {
            let (t, g) = test_loop();
            (t, Some(g), true)
        }
    };
    let c = &mut h.controllers[0];
    c.send(DeckId::A, DeckCommand::SetBeatGrid { track_id: 1, grid })?;
    c.send(DeckId::A, DeckCommand::Load(track))?;
    c.send(DeckId::A, DeckCommand::SetBeatGrid { track_id: 1, grid })?;
    if looped {
        c.send(DeckId::A, DeckCommand::LoopBeats(16.0))?;
    }
    c.send(DeckId::A, DeckCommand::Play)?;
    let mut config = OutputConfig {
        device: None,
        access: Access::Shared,
        period_ms: None,
    };
    if o.fast {
        let options = dj_audio::latency_options(None);
        let shared = options
            .iter()
            .find(|l| l.access == Access::SharedLowLatency);
        let fast = shared
            .or(options.first())
            .ok_or("aucun mode à faible latence")?;
        (config.access, config.period_ms) = (fast.access, Some(fast.period_ms));
        println!("{:?}, {:.1} ms", fast.access, fast.period_ms);
    }
    let out = AudioOutput::start(engine, &config).map_err(|(e, _)| e)?;
    Ok((out, h, tap))
}

fn visuals(gpu: &Gpu, format: wgpu::TextureFormat, o: &Options) -> Res<VisualEngine> {
    let data = std::path::absolute(&o.data)?;
    let profiler = HardwareProfiler::new(&data, AiPaths::in_dir(&data));
    if o.recalibrate {
        profiler.calibrate(gpu, true)?;
    }
    let mut v = VisualEngine::new(gpu, format, profiler)?;
    println!("{}", v.calibration());
    if let Some(profile) = o.profile {
        println!("Palier imposé : {profile:?}");
        v.set_quality(
            gpu,
            Quality {
                profile,
                height: o.height,
            },
        );
    }
    Ok(v)
}

fn main() -> Res<()> {
    if let Some(code) = dj_visual::child::run_if_requested() {
        std::process::exit(if code == std::process::ExitCode::SUCCESS {
            0
        } else {
            1
        });
    }
    let o = options()?;
    println!("{}", dj_visual::profiler::platform());
    if o.benchmark {
        let gpu = Gpu::open(&Gpu::instance(), None)?;
        let mut v = visuals(&gpu, wgpu::TextureFormat::Rgba8Unorm, &o)?;
        println!("\n{}", v.benchmark(&gpu, 60.0)?);
        return Ok(());
    }
    match o.measure {
        Some(secs) => measure(&o, secs),
        None => show(&o),
    }
}

// --- Dans deux processus -----------------------------------------------------------------------

fn show(o: &Options) -> Res<()> {
    let (out, h, tap) = start_audio(o)?;
    let mut config = HostConfig::current_program(std::path::absolute(&o.data)?)?;
    if o.windowless {
        config.args.push("--sans-fenetre".into());
        config.args.push("--hauteur".into());
        config.args.push(o.height.to_string().into());
    }
    let mut host = VisualHost::new(tap, Arc::clone(&h.shared), config);
    let epoch = h.shared.clock.epoch();
    #[cfg(windows)]
    host.set_monitor(Arc::new(move || {
        let m = dj_audio::Capture::output(None, epoch).ok()?;
        let (sample_rate, blocks) = (m.sample_rate, m.blocks.clone());
        Some(dj_visual::latency::Monitor {
            sample_rate,
            blocks,
            keep: Box::new(m),
        })
    }));
    let probe = o.sync.and_then(|_| {
        // Impossible en mode exclusif : les autres mesures restent utiles.
        Loopback::start(epoch)
            .map_err(|e| println!("Pas de réécoute : {e}"))
            .ok()
    });
    #[cfg(windows)]
    if o.external {
        host.set_source(Some(Arc::new(move || {
            let m = dj_audio::Capture::output(None, epoch).map_err(|e| e.to_string())?;
            let (tx, blocks) = crossbeam_channel::unbounded();
            let (sample_rate, live) = (m.sample_rate, m.blocks.clone());
            // Annuler l'atténuation de l'essai, sous le plancher de bruit d'une vraie source.
            std::thread::spawn(move || {
                live.iter().all(|(at, mut frames)| {
                    frames.iter_mut().flatten().for_each(|s| *s /= PROBE_GAIN);
                    tx.send((at, frames)).is_ok()
                })
            });
            Ok(dj_visual::latency::Monitor {
                sample_rate,
                blocks,
                keep: Box::new(m),
            })
        })));
    }
    host.start();
    if let Some(profile) = o.profile {
        host.set_quality(Quality {
            profile,
            height: o.height,
        });
    }
    let (mut state, mut crashes, mut from) = (State::Stopped, 0, None);
    let (mut failure, mut seen) = (o.failure.clone(), Vec::<(f64, f64)>::new());
    let t0 = Instant::now();
    let clock = || t0.elapsed().as_secs_f32();
    let mut printed = Instant::now();
    let (mut extra, mut valid) = (None, 0.0);
    while host.active() {
        std::thread::sleep(Duration::from_millis(50));
        let s = host.status();
        if s.state != state {
            println!("{:5.1} s : {:?}", clock(), s.state);
            if s.state == State::Running && from.is_none() {
                println!("{}", s.calibration);
                from = Some(Instant::now());
            }
            state = s.state.clone();
        }
        if s.crashes != crashes {
            crashes = s.crashes;
            println!(
                "{:5.1} s : panne, {}",
                clock(),
                s.last_crash.as_deref().unwrap_or("?")
            );
        }
        if s.extra_latency != extra {
            // Les mesures d'avant ne disent rien du régime établi.
            extra = s.extra_latency;
            valid = h.shared.clock.now() + 1.0;
            seen.clear();
        }
        for k in s.kicks.iter().filter(|k| k.0 > valid) {
            if seen.last().is_none_or(|last| k.0 > last.0) {
                seen.push(*k);
            }
        }
        if let Some(a) = s.alive
            && printed.elapsed().as_secs() >= 4
        {
            printed = Instant::now();
            println!(
                "{:5.1} s : {:?} {}p, {:.0} images/s, IA {:.0} % (retard {:.0} ms), son à {:.0} ms \
                 près",
                clock(),
                a.profile,
                a.rendered,
                a.fps,
                a.ai_amount * 100.0,
                a.ai_lag_ms,
                s.sync_error_ms().unwrap_or(f32::NAN)
            );
        }
        if let (Some(secs), Some(from)) = (o.sync, from) {
            let t: Duration = from.elapsed();
            if t.as_secs_f32() > secs / 2.0
                && let Some(c) = failure.take()
            {
                println!("{:5.1} s : panne provoquée, {c:?}", clock());
                host.command(c);
            }
            if t.as_secs_f32() > secs {
                host.stop();
            }
        }
    }
    if let State::Failed(e) = host.status().state {
        return Err(e.into());
    }
    if o.sync.is_none() {
        return Ok(());
    }
    if let Some(probe) = probe {
        report(&probe.kicks(), &seen);
    }
    if o.external {
        println!("Source externe    : {:?}", host.status().input);
    }
    match host.status().extra_latency {
        Some(s) => println!("Latence cachée    : {:.1} ms, corrigée", s * 1e3),
        None => println!("Latence cachée    : non mesurée"),
    }
    let s = &out.stats;
    println!(
        "Audio             : {} callbacks, pire {:.0} µs, {} dépassements, {} coupures",
        s.callbacks(),
        s.max_callback().as_secs_f64() * 1e6,
        s.overruns(),
        s.xruns()
    );
    if s.overruns() + s.xruns() > 0 {
        return Err("coupure audio pendant la mesure".into());
    }
    Ok(())
}

/// Compare les kicks réellement sortis de Windows aux éclairs dessinés.
fn report(sound: &[f64], images: &[(f64, f64)]) {
    let mut gaps: Vec<f64> = sound.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort_by(f64::total_cmp);
    if gaps.is_empty() {
        println!("Aucun kick réécouté.");
        return;
    }
    println!(
        "\nSon réécouté      : {} kicks, espacés de {:.0} à {:.0} ms",
        sound.len(),
        gaps[0] * 1e3,
        gaps[gaps.len() - 1] * 1e3
    );
    let line = |name: &str, pick: fn(&(f64, f64)) -> f64| {
        let mut e: Vec<f64> = images
            .iter()
            .filter_map(|k| {
                let t = pick(k);
                let near = sound
                    .iter()
                    .map(|s| (t - s) * 1e3)
                    .min_by(|a, b| a.abs().total_cmp(&b.abs()))?;
                // Les images dessinées avant ou après l'enregistrement n'ont pas de son en face.
                (near.abs() < 230.0).then_some(near)
            })
            .collect();
        e.sort_by(f64::total_cmp);
        if !e.is_empty() {
            let q = |p: f64| e[((e.len() - 1) as f64 * p) as usize];
            println!(
                "{name} : {} kicks, médiane {:+.1} ms, de {:+.1} à {:+.1} ms",
                e.len(),
                q(0.5),
                q(0.0),
                q(1.0)
            );
        }
    };
    line("Heure prévue - son", |k| k.0);
    line("Image - son       ", |k| k.1);
}

/// Kicks repérés dans la réécoute de la sortie par défaut.
struct Loopback {
    #[cfg(windows)]
    monitor: dj_audio::Capture,
}

#[cfg(windows)]
impl Loopback {
    fn start(epoch: Instant) -> Res<Self> {
        let mut monitor = dj_audio::Capture::output(None, epoch)?;
        // File assez longue pour tout garder jusqu'à la fin.
        let (tx, all) = crossbeam_channel::unbounded();
        let live = std::mem::replace(&mut monitor.blocks, all);
        std::thread::spawn(move || live.iter().all(|b| tx.send(b).is_ok()));
        Ok(Self { monitor })
    }

    fn kicks(&self) -> Vec<f64> {
        let rate = self.monitor.sample_rate;
        let (mut analyzer, mut count, mut found) = (Analyzer::new(rate), 0, Vec::new());
        for (at, frames) in self.monitor.blocks.try_iter() {
            let mono: Vec<f32> = frames
                .iter()
                .map(|[l, r]| (l + r) * 0.5 / PROBE_GAIN)
                .collect();
            analyzer.push(&mono, |f, used| {
                if f.kicks != count {
                    count = f.kicks;
                    found.push(at + (used as f64 - HOP as f64) / rate as f64);
                }
            });
        }
        found
    }
}

#[cfg(not(windows))]
impl Loopback {
    fn start(_: Instant) -> Res<Self> {
        Err("--synchro : Windows seulement".into())
    }

    fn kicks(&self) -> Vec<f64> {
        Vec::new()
    }
}

// --- Mesures sans fenêtre ----------------------------------------------------------------------

fn measure(o: &Options, secs: f32) -> Res<()> {
    let (out, h, tap) = start_audio(o)?;
    let mut analysis = Analysis::new(tap, Arc::clone(&h.shared), None);
    let gpu = Gpu::open(&Gpu::instance(), None)?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let size = (renderer_wgpu::width(o.height), o.height);
    let target = renderer_wgpu::offscreen(&gpu, format, size.0, size.1);
    let view = target.create_view(&Default::default());
    let mut v = visuals(&gpu, format, o)?;
    if let Some(d) = &o.captures {
        std::fs::create_dir_all(d)?;
    }

    let mut choke = o.choke.then(|| Choke::new(&gpu));

    let (mut heard, mut kicks) = (AudioFeatures::default(), None);
    let (mut lag, mut mixed) = (0.0f32, 0u32);
    let (start, mut next) = (Instant::now(), Instant::now());
    let (mut cpu, mut late, mut shot, mut full) = (Vec::new(), 0u32, 0, false);
    while start.elapsed().as_secs_f32() < secs {
        if let Some(c) = choke.as_mut().filter(|_| start.elapsed().as_secs() >= 4) {
            c.load(&gpu);
        }
        let t = Instant::now();
        analysis.poll(|f| {
            heard = *f;
            v.listen(*f);
        });
        kicks.get_or_insert(heard.kicks);
        let r = v.frame(&gpu, &view, size, h.shared.clock.now())?;
        if r.ai_amount >= 1.0 {
            (lag, mixed) = (lag.max(r.ai_lag), mixed + 1);
        }
        let ms = t.elapsed().as_secs_f32() * 1000.0;
        cpu.push(ms);
        if ms > 8.0 {
            println!(
                "{:5.1} s : image lente, {ms:.0} ms côté processeur",
                start.elapsed().as_secs_f32()
            );
        }
        if (r.ai_amount >= 1.0) != full {
            full = !full;
            println!(
                "{:5.1} s : image stylisée {}",
                start.elapsed().as_secs_f32(),
                if full { "affichée" } else { "en retrait" }
            );
        }
        if r.downgraded {
            println!(
                "{:5.1} s : garde-fou, passage en {:?} {}p",
                start.elapsed().as_secs_f32(),
                r.quality.profile,
                r.quality.height
            );
        }
        if let Some(d) = &o.captures
            && start.elapsed().as_secs() as u32 > shot
        {
            shot = start.elapsed().as_secs() as u32;
            save(
                &d.join(format!("{shot:02}.png")),
                size.0,
                size.1,
                &renderer_wgpu::read_rgba(&gpu, &target)?,
            )?;
            println!(
                "{shot:5} s : {:?}, IA {:.0} %, {:.2} ms GPU",
                r.quality.profile,
                r.ai_amount * 100.0,
                r.average_ms
            );
            next = Instant::now();
        }
        next += Duration::from_nanos(16_666_667);
        match next.checked_duration_since(Instant::now()) {
            Some(d) => std::thread::sleep(d),
            None => {
                late += 1;
                next = Instant::now();
            }
        }
    }
    let elapsed = start.elapsed().as_secs_f32();
    let r = v.frame(&gpu, &view, size, h.shared.clock.now())?;
    cpu.sort_by(f32::total_cmp);
    let q = |p: f32| cpu[((cpu.len() - 1) as f32 * p) as usize];
    println!(
        "\nImages            : {} ({:.1}/s), {late} en retard",
        cpu.len(),
        cpu.len() as f32 / elapsed
    );
    println!("GPU, 60 dernières : {:.2} ms en moyenne", r.average_ms);
    println!(
        "CPU par image     : p50 {:.2}, p99 {:.2}, max {:.2} ms",
        q(0.5),
        q(0.99),
        q(1.0)
    );
    println!(
        "Images stylisées  : {} ({:.1}/s)",
        v.inferences(),
        v.inferences() as f32 / elapsed
    );
    println!(
        "Palier final      : {:?} {}p",
        r.quality.profile, r.quality.height
    );
    println!(
        "Retard de l'IA    : {:.0} ms au pire, sur {mixed} images",
        lag * 1000.0
    );
    let kicks = heard.kicks - kicks.unwrap_or(0);
    println!(
        "Kicks             : {kicks} ({:.0} par minute), grille à {:.0} BPM",
        kicks as f32 * 60.0 / elapsed,
        heard.bpm
    );
    let s = &out.stats;
    println!(
        "Audio             : {} callbacks, pire {:.0} µs, gigue p99 {} µs, {} dépassements, {} coupures",
        s.callbacks(),
        s.max_callback().as_secs_f64() * 1e6,
        s.jitter_us(0.99),
        s.overruns(),
        s.xruns()
    );
    let bad =
        s.overruns() + s.xruns() > 0 || s.callbacks() == 0 || s.status() == StreamStatus::Lost;
    drop(v);
    drop(out);
    if bad {
        Err("coupure audio pendant la mesure".into())
    } else {
        Ok(())
    }
}

/// Travail étranger placé dans la même file GPU que les visuels : environ 25 dessins en 8K.
struct Choke {
    renderer: renderer_wgpu::Renderer,
    view: wgpu::TextureView,
}

impl Choke {
    const SIZE: (u32, u32) = (7680, 4320);

    fn new(gpu: &Gpu) -> Self {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let view = renderer_wgpu::offscreen(gpu, format, Self::SIZE.0, Self::SIZE.1);
        Self {
            renderer: renderer_wgpu::Renderer::new(gpu, format),
            view: view.create_view(&Default::default()),
        }
    }

    fn load(&mut self, gpu: &Gpu) {
        // Ne pas empiler sans fin : attendre que la charge précédente soit presque finie.
        if self.renderer.backlog_ms() > 40.0 {
            return;
        }
        for _ in 0..25 {
            let globals = renderer_wgpu::Globals {
                ai_amount: 1.0,
                ..Default::default()
            };
            let (target, target_size) = (&self.view, Self::SIZE);
            self.renderer.draw(
                gpu,
                renderer_wgpu::Draw {
                    target,
                    target_size,
                    globals,
                    capture: None,
                },
            );
        }
    }
}

fn save(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Res<()> {
    let mut e = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), w, h);
    e.set_color(png::ColorType::Rgba);
    e.write_header()?.write_image_data(rgba)?;
    Ok(())
}
