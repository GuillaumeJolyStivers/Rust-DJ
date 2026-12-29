//! Processus des visuels : une fenêtre, un GPU, une IA. Reçoit les mesures sur son entrée standard
//! et donne de ses nouvelles sur sa sortie standard.
//!
//! Il s'arrête dès que l'application ferme le tube, même si elle a planté.

use crate::ai_stylizer::AiPaths;
use crate::audio_bridge::AudioFeatures;
use crate::host::CHILD_FLAG;
use crate::ipc::{Alive, Command, FromChild, ToChild};
use crate::profiler::HardwareProfiler;
use crate::renderer_wgpu::{self, Gpu, GpuError};
use crate::visual_engine::VisualEngine;
use crossbeam_channel::{Receiver, bounded};
use dj_core::rt::AtomicF64;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

type Error = Box<dyn std::error::Error>;

const TITLE: &str = "Rust-DJ, visuels";
/// Messages gardés pour estimer l'écart d'horloge : le plus rapide donne la bonne valeur.
const CLOCK_WINDOW: usize = 256;

/// À appeler au tout début de `main`. `Some` : ce processus était celui des visuels, et il a fini.
pub fn run_if_requested() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    (args.next()? == CHILD_FLAG).then(|| run(args))
}

pub fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    let (mut data, mut ai, mut window) = (PathBuf::from("."), true, true);
    let (mut args, mut height) = (args, 1080);
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--donnees") => data = args.next().map_or(data, PathBuf::from),
            Some("--sans-ia") => ai = false,
            Some("--sans-fenetre") => window = false,
            Some("--hauteur") => {
                let n = args.next().and_then(|n| n.to_str()?.parse().ok());
                height = n.filter(|n| (180..=2160).contains(n)).unwrap_or(height);
            }
            _ => {}
        }
    }
    let setup = Setup {
        data,
        ai,
        height,
        link: Link::open(),
    };
    let result = if window {
        windowed(setup)
    } else {
        offscreen(setup)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            say(&FromChild::Error(e.to_string()));
            ExitCode::FAILURE
        }
    }
}

fn say(m: &FromChild) {
    if let Ok(mut line) = serde_json::to_vec(m) {
        line.push(b'\n');
        let mut out = std::io::stdout().lock();
        // Application disparue : la fin du tube d'entrée nous arrêtera.
        let _ = out.write_all(&line).and_then(|()| out.flush());
    }
}

/// Liaison avec l'application.
struct Link {
    features: Receiver<AudioFeatures>,
    commands: Receiver<Command>,
    closed: Arc<AtomicBool>,
    start: Instant,
    /// Notre horloge moins celle de l'application, en secondes.
    skew: Arc<AtomicF64>,
}

impl Link {
    fn open() -> Self {
        let (tx, features) = bounded(2048);
        let (order, commands) = bounded(64);
        let (closed, start) = (Arc::new(AtomicBool::new(false)), Instant::now());
        let skew = Arc::new(AtomicF64::new(0.0));
        let (flag, clock) = (Arc::clone(&closed), Arc::clone(&skew));
        std::thread::spawn(move || {
            let mut input = std::io::stdin().lock();
            let (mut seen, mut n) = ([f64::INFINITY; CLOCK_WINDOW], 0);
            while let Ok((m, sent)) = ToChild::read(&mut input) {
                seen[n % CLOCK_WINDOW] = start.elapsed().as_secs_f64() - sent;
                n += 1;
                clock.store(seen.iter().copied().fold(f64::INFINITY, f64::min));
                match m {
                    // Pleine pendant une longue calibration : ces mesures seraient périmées.
                    ToChild::Features(f) => _ = tx.try_send(*f),
                    ToChild::Command(c) => _ = order.try_send(c),
                }
            }
            flag.store(true, Ordering::Relaxed);
            // Si l'affichage est figé, personne d'autre n'arrêterait ce processus.
            std::thread::sleep(Duration::from_secs(2));
            std::process::exit(0);
        });
        Self {
            features,
            commands,
            closed,
            start,
            skew,
        }
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Heure de l'application.
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() - self.skew.load()
    }
}

struct Setup {
    data: PathBuf,
    ai: bool,
    /// Hauteur de l'image sans fenêtre.
    height: u32,
    link: Link,
}

/// Les visuels, quelle que soit la cible.
struct Show {
    link: Link,
    gpu: Gpu,
    engine: VisualEngine,
    screen_hz: f32,
    advance: f64,
    last_kick: f64,
    frames: u32,
    reported: Instant,
}

impl Show {
    fn new(setup: Setup, gpu: Gpu, format: wgpu::TextureFormat) -> Result<Self, Error> {
        say(&FromChild::Calibrating);
        let mut profiler = HardwareProfiler::new(&setup.data, AiPaths::in_dir(&setup.data));
        if !setup.ai {
            profiler = profiler.without_ai();
        }
        let engine = VisualEngine::new(&gpu, format, profiler)?;
        say(&FromChild::Ready(engine.calibration().to_string()));
        if let Some(r) = &engine.calibration().report {
            say(&FromChild::Report(r.clone()));
        }
        Ok(Self {
            link: setup.link,
            gpu,
            engine,
            screen_hz: 60.0,
            advance: 0.0,
            last_kick: f64::NEG_INFINITY,
            frames: 0,
            reported: Instant::now(),
        })
    }

    fn recalibrate(&mut self) -> Result<(), GpuError> {
        say(&FromChild::Calibrating);
        let text = self.engine.recalibrate(&self.gpu)?.to_string();
        say(&FromChild::Ready(text));
        self.reported = Instant::now();
        Ok(())
    }

    fn benchmark(&mut self) -> Result<(), GpuError> {
        say(&FromChild::Calibrating);
        let r = self.engine.benchmark(&self.gpu, self.screen_hz)?.clone();
        say(&FromChild::Report(r));
        say(&FromChild::Ready(self.engine.calibration().to_string()));
        (self.frames, self.reported) = (0, Instant::now());
        Ok(())
    }

    /// Ordres de l'application. À appeler même quand rien n'est dessiné (fenêtre réduite).
    fn tick(&mut self) -> Result<(), GpuError> {
        while let Ok(c) = self.link.commands.try_recv() {
            match c {
                Command::Recalibrate => self.recalibrate()?,
                Command::Benchmark => self.benchmark()?,
                Command::Quality(q) => self.engine.set_quality(&self.gpu, q),
                Command::Advance(s) => self.advance = s as f64,
                Command::Crash => std::process::abort(),
                Command::Hang => loop {
                    std::thread::sleep(Duration::from_secs(1));
                },
            }
        }
        Ok(())
    }

    /// Signe de vie quand rien n'est dessiné.
    fn heartbeat(&mut self) {
        let q = self.engine.quality();
        say(&FromChild::Alive(Alive {
            profile: q.profile,
            height: q.height,
            rendered: 0,
            fps: 0.0,
            gpu_ms: 0.0,
            ai_amount: 0.0,
            ai_lag_ms: 0.0,
        }));
        self.reported = Instant::now();
    }

    /// `screen` : délai estimé entre cet appel et l'apparition de l'image, en secondes.
    fn draw(
        &mut self,
        view: &wgpu::TextureView,
        size: (u32, u32),
        screen: f64,
    ) -> Result<(), GpuError> {
        while let Ok(f) = self.link.features.try_recv() {
            self.engine.listen(f);
        }
        let shown = self.link.now() + screen;
        let r = self
            .engine
            .frame(&self.gpu, view, size, shown + self.advance)?;
        self.frames += 1;
        if r.kick_at > self.last_kick {
            self.last_kick = r.kick_at;
            say(&FromChild::Kick {
                heard: r.kick_at,
                shown: shown + self.advance,
            });
        }
        let elapsed = self.reported.elapsed().as_secs_f32();
        if elapsed > 0.5 {
            say(&FromChild::Alive(Alive {
                profile: r.quality.profile,
                height: r.quality.height,
                rendered: r.rendered,
                fps: self.frames as f32 / elapsed,
                gpu_ms: r.average_ms,
                ai_amount: r.ai_amount,
                ai_lag_ms: r.ai_lag * 1000.0,
            }));
            (self.frames, self.reported) = (0, Instant::now());
        }
        Ok(())
    }
}

/// Sans fenêtre : essais automatiques, et machines sans écran.
fn offscreen(setup: Setup) -> Result<(), Error> {
    let gpu = Gpu::open(&Gpu::instance(), None)?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let size = (renderer_wgpu::width(setup.height), setup.height);
    let view =
        renderer_wgpu::offscreen(&gpu, format, size.0, size.1).create_view(&Default::default());
    let mut show = Show::new(setup, gpu, format)?;
    let mut next = Instant::now();
    while !show.link.closed() {
        show.tick()?;
        show.draw(&view, size, 0.0)?;
        next = (next + Duration::from_nanos(16_666_667)).max(Instant::now());
        std::thread::sleep(next - Instant::now());
    }
    Ok(())
}

fn windowed(setup: Setup) -> Result<(), Error> {
    let mut app = App {
        setup: Some(setup),
        live: None,
        error: None,
    };
    EventLoop::new()?.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

struct Live {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    show: Show,
}

struct App {
    setup: Option<Setup>,
    live: Option<Live>,
    error: Option<Error>,
}

impl App {
    fn open(&mut self, el: &ActiveEventLoop) -> Result<Live, Error> {
        let attributes = Window::default_attributes()
            .with_title(format!("{TITLE} : préparation…"))
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 720.0));
        let window = Arc::new(el.create_window(attributes)?);
        let instance = Gpu::instance();
        let surface = instance.create_surface(Arc::clone(&window))?;
        let gpu = Gpu::open(&instance, Some(&surface))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .ok_or("fenêtre incompatible avec ce GPU")?;
        // Le shader final écrit déjà des valeurs prêtes à afficher.
        config.format = config.format.remove_srgb_suffix();
        config.present_mode = wgpu::PresentMode::AutoVsync;
        // Une seule image d'avance : la latence d'écran reste courte et prévisible.
        config.desired_maximum_frame_latency = 1;
        surface.configure(&gpu.device, &config);
        let setup = self.setup.take().ok_or("fenêtre déjà ouverte")?;
        let mut show = Show::new(setup, gpu, config.format)?;
        show.screen_hz = refresh_rate(&window);
        window.set_title(TITLE);
        Ok(Live {
            window,
            surface,
            config,
            show,
        })
    }

    fn check(&mut self, el: &ActiveEventLoop, r: Result<(), GpuError>) {
        if let Err(e) = r {
            self.error = Some(e.into());
            el.exit();
        }
    }
}

/// Fréquence de l'écran où se trouve la fenêtre.
fn refresh_rate(window: &Window) -> f32 {
    let mhz = window
        .current_monitor()
        .and_then(|m| m.refresh_rate_millihertz());
    mhz.unwrap_or(60_000).max(10_000) as f32 / 1000.0
}

impl Live {
    fn draw(&mut self) -> Result<(), GpuError> {
        use wgpu::CurrentSurfaceTexture as T;
        let texture = match self.surface.get_current_texture() {
            T::Success(t) | T::Suboptimal(t) => t,
            T::Outdated | T::Lost => {
                self.surface.configure(&self.show.gpu.device, &self.config);
                return Ok(());
            }
            // Fenêtre cachée : ne pas tourner à vide.
            _ => {
                std::thread::sleep(Duration::from_millis(10));
                return Ok(());
            }
        };
        let view = texture.texture.create_view(&Default::default());
        // Affichée au balayage suivant, dont le milieu arrive une demi-période plus tard.
        self.show.screen_hz = refresh_rate(&self.window);
        let screen = 1.5 / self.show.screen_hz as f64;
        self.show
            .draw(&view, (self.config.width, self.config.height), screen)?;
        self.show.gpu.queue.present(texture);
        Ok(())
    }
}

impl Live {
    /// Fenêtre réduite : rien n'est dessiné, mais l'application doit nous savoir en vie.
    fn idle(&mut self) {
        if self.show.reported.elapsed() > Duration::from_secs(2) {
            self.show.heartbeat();
            self.window.request_redraw();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.live.is_some() || self.error.is_some() {
            return;
        }
        el.set_control_flow(ControlFlow::wait_duration(Duration::from_millis(100)));
        match self.open(el) {
            Ok(l) => {
                l.window.request_redraw();
                self.live = Some(l);
            }
            Err(e) => {
                self.error = Some(e);
                el.exit();
            }
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        el.set_control_flow(ControlFlow::wait_duration(Duration::from_millis(100)));
        let Some(l) = &mut self.live else { return };
        if l.show.link.closed() {
            el.exit();
            return;
        }
        let r = l.show.tick();
        l.idle();
        self.check(el, r);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(l) = &mut self.live else { return };
        let r = match event {
            WindowEvent::CloseRequested => {
                el.exit();
                Ok(())
            }
            WindowEvent::Resized(s) if s.width > 0 && s.height > 0 => {
                (l.config.width, l.config.height) = (s.width, s.height);
                l.surface.configure(&l.show.gpu.device, &l.config);
                Ok(())
            }
            WindowEvent::RedrawRequested => {
                let r = l.draw();
                l.window.request_redraw();
                r
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                match event.logical_key.as_ref() {
                    // Échap quitte d'abord le plein écran : pas de fermeture par erreur en public.
                    Key::Named(NamedKey::Escape) => {
                        if l.window.fullscreen().is_some() {
                            l.window.set_fullscreen(None);
                        } else {
                            el.exit();
                        }
                        Ok(())
                    }
                    Key::Character("f" | "F") => {
                        let full = l.window.fullscreen().is_some();
                        l.window
                            .set_fullscreen((!full).then_some(Fullscreen::Borderless(None)));
                        Ok(())
                    }
                    Key::Character("r" | "R") => l.show.recalibrate(),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        };
        self.check(el, r);
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        // Le GPU d'abord, tant que la fenêtre existe.
        self.live = None;
    }
}
