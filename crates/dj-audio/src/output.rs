//! Sortie audio via `cpal` : WASAPI (Windows), CoreAudio (macOS), ALSA/JACK/PipeWire (Linux).

use crate::stats::{StreamStats, StreamStatus};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig,
    SupportedBufferSize};
use crossbeam_channel::{Receiver, Sender, bounded};
use dj_core::Engine;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("aucune sortie audio disponible")]
    NoDevice,
    #[error("format d'échantillon non géré : {0}")]
    Format(SampleFormat),
    #[error("pilote audio : {0}")]
    Driver(#[from] cpal::Error),
    #[error("mode non géré par cette sortie")]
    Unsupported,
    #[error("sortie déjà utilisée par une autre application")]
    Busy,
    #[error("Windows interdit le mode exclusif sur cette sortie (voir ses propriétés avancées)")]
    ExclusiveForbidden,
    #[cfg(windows)]
    #[error("WASAPI : {0}")]
    Wasapi(windows::core::Error),
}

#[cfg(windows)]
impl From<windows::core::Error> for AudioError {
    fn from(e: windows::core::Error) -> Self {
        use windows::Win32::Media::Audio::*;
        match e.code() {
            AUDCLNT_E_DEVICE_IN_USE => AudioError::Busy,
            AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED => AudioError::ExclusiveForbidden,
            _ => AudioError::Wasapi(e),
        }
    }
}

/// Façon d'ouvrir la carte son.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    /// Via cpal, période choisie par le système. Fonctionne partout.
    #[default]
    Shared,
    /// Windows, si le pilote le permet : partagé, période réduite.
    SharedLowLatency,
    /// Windows : latence minimale, mais les autres applications perdent cette sortie.
    Exclusive,
}

/// Un mode plus rapide que [`Access::Shared`], disponible sur une sortie donnée.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LatencyOption {
    pub access: Access,
    pub period_ms: f32,
}

/// Modes rapides de la sortie `device` (`None` : par défaut). Vide hors Windows, où la période se
/// règle directement par [`OutputConfig::period_ms`] en mode partagé.
pub fn latency_options(device: Option<&str>) -> Vec<LatencyOption> {
    #[cfg(windows)]
    return crate::wasapi::latency_options(device);
    #[cfg(not(windows))]
    {
        let _ = device;
        Vec::new()
    }
}

#[derive(Clone, Debug, Default)]
pub struct OutputConfig {
    /// Identifiant issu de [`list_devices`]. `None` : sortie par défaut du système.
    pub device: Option<String>,
    pub access: Access,
    /// Durée de buffer demandée. Le système peut en imposer une autre.
    pub period_ms: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct OutputInfo {
    pub device: String,
    pub sample_rate: u32,
    pub channels: usize,
}

impl OutputDevice {
    pub(crate) fn of(d: &cpal::Device) -> Option<Self> {
        Some(Self { id: d.id().ok()?.to_string(), name: d.description().ok()?.name().to_owned() })
    }
}

pub fn list_devices() -> Result<Vec<OutputDevice>, AudioError> {
    Ok(cpal::default_host()
        .output_devices()?
        .filter_map(|d| OutputDevice::of(&d))
        .collect())
}

/// Rend le moteur à son propriétaire quand cpal détruit le callback, que ce soit à l'arrêt ou
/// après une erreur : pistes et positions survivent à un changement de carte son.
pub(crate) struct EngineLease {
    engine: Option<Engine>,
    back: Sender<Engine>,
}

impl Drop for EngineLease {
    fn drop(&mut self) {
        if let Some(e) = self.engine.take() {
            let _ = self.back.try_send(e);
        }
    }
}

/// Partie du callback commune à tous les backends.
pub(crate) struct Renderer {
    lease: EngineLease,
    scratch: Vec<f32>,
    channels: usize,
    sample_rate: u32,
    previous: Option<Instant>,
    stats: Arc<StreamStats>,
}

impl Renderer {
    /// Alloue tout ce dont le rendu aura besoin.
    pub(crate) fn new(
        mut lease: EngineLease,
        sample_rate: u32,
        channels: usize,
        stats: Arc<StreamStats>,
    ) -> Self {
        let channels = channels.max(1);
        if let Some(e) = &mut lease.engine {
            e.set_sample_rate(sample_rate);
        }
        let scratch = vec![0.0; SCRATCH_FRAMES * channels];
        Self { lease, scratch, channels, sample_rate, previous: None, stats }
    }

    #[cfg(windows)]
    pub(crate) fn stats(&self) -> &StreamStats {
        &self.stats
    }

    /// Calcule `frames` trames et les remet à `sink` par morceaux entrelacés successifs.
    /// `latency` : temps avant que la première ne sorte de la carte son.
    ///
    /// THREAD AUDIO : ni allocation, ni verrou, ni E/S, ni panique.
    pub(crate) fn render(
        &mut self,
        frames: usize,
        latency: Duration,
        mut sink: impl FnMut(&[f32]),
    ) {
        let now = Instant::now();
        if self.previous.is_none() {
            dj_core::rt::enable_flush_to_zero();
        }
        if let Some(e) = &self.lease.engine {
            e.mark_playback(now, latency);
        }
        let mut left = frames * self.channels;
        while left > 0 {
            let n = left.min(self.scratch.len());
            let block = &mut self.scratch[..n];
            match &mut self.lease.engine {
                Some(e) => e.process(block, self.channels),
                None => block.fill(0.0),
            }
            sink(block);
            left -= n;
        }
        let gap = self.previous.replace(now).map(|p| now - p);
        self.stats.record(frames as u64, self.sample_rate, now.elapsed(), gap);
    }
}

/// Selon le mode, flux cpal ou WASAPI direct. Le détruire arrête l'audio.
enum Stream {
    Cpal(cpal::Stream),
    #[cfg(windows)]
    Wasapi(#[allow(dead_code, reason = "détenu pour son Drop")] crate::wasapi::WasapiStream),
}

/// Flux ouvert. L'audio s'arrête quand cette valeur est détruite.
pub struct AudioOutput {
    stream: Stream,
    back: Receiver<Engine>,
    pub stats: Arc<StreamStats>,
    pub info: OutputInfo,
}

impl AudioOutput {
    /// Ouvre la sortie. En cas d'échec, le moteur est rendu intact avec l'erreur.
    pub fn start(
        engine: Engine,
        cfg: &OutputConfig,
    ) -> Result<Self, (AudioError, Option<Box<Engine>>)> {
        let (tx, back) = bounded(1);
        let mut lease = EngineLease { engine: Some(engine), back: tx };
        let stats = Arc::new(StreamStats::default());
        let opened = if cfg.access == Access::Shared {
            let r = Self::open(&mut lease, &back, cfg, &stats);
            drop(lease);
            r
        } else {
            Self::open_low_latency(lease, cfg, &stats)
        };
        match opened {
            Ok((stream, info)) => Ok(Self { stream, back, stats, info }),
            Err(e) => Err((e, back.recv_timeout(Duration::from_secs(1)).ok().map(Box::new))),
        }
    }

    #[cfg(windows)]
    fn open_low_latency(
        lease: EngineLease,
        cfg: &OutputConfig,
        stats: &Arc<StreamStats>,
    ) -> Result<(Stream, OutputInfo), AudioError> {
        let (s, mut info) = crate::wasapi::WasapiStream::start(lease, cfg, stats)?;
        info.device = device_name(cfg.device.as_deref());
        Ok((Stream::Wasapi(s), info))
    }

    #[cfg(not(windows))]
    fn open_low_latency(
        _: EngineLease,
        _: &OutputConfig,
        _: &Arc<StreamStats>,
    ) -> Result<(Stream, OutputInfo), AudioError> {
        Err(AudioError::Unsupported)
    }

    /// Arrête le flux et récupère le moteur. `None` : le pilote n'a pas répondu en une seconde, le
    /// moteur est perdu. Voir [`Engine::succeed`].
    pub fn stop(self) -> Option<Engine> {
        match &self.stream {
            Stream::Cpal(s) => _ = s.pause(),
            #[cfg(windows)]
            Stream::Wasapi(_) => {}
        }
        release(self.stream, &self.back)
    }

    fn open(
        lease: &mut EngineLease,
        back: &Receiver<Engine>,
        cfg: &OutputConfig,
        stats: &Arc<StreamStats>,
    ) -> Result<(Stream, OutputInfo), AudioError> {
        let host = cpal::default_host();
        let device = match &cfg.device {
            Some(id) => id.parse().ok().and_then(|id| host.device_by_id(&id)),
            None => host.default_output_device(),
        }
        .ok_or(AudioError::NoDevice)?;
        let supported = device.default_output_config()?;
        let format = supported.sample_format();
        let mut config: StreamConfig = supported.config();
        if let (Some(n), SupportedBufferSize::Range { min, max }) =
            (cfg.period_ms, supported.buffer_size())
        {
            let n = (n * config.sample_rate as f32 / 1000.0).round() as u32;
            config.buffer_size = BufferSize::Fixed(n.clamp(*min, *max));
        }
        let info = OutputInfo {
            device: device.description().map(|d| d.name().to_owned()).unwrap_or_default(),
            sample_rate: config.sample_rate,
            channels: config.channels as usize,
        };
        let build = match format {
            SampleFormat::F32 => build::<f32>,
            SampleFormat::I16 => build::<i16>,
            SampleFormat::I24 => build::<cpal::I24>,
            SampleFormat::I32 => build::<i32>,
            SampleFormat::U16 => build::<u16>,
            SampleFormat::F64 => build::<f64>,
            f => return Err(AudioError::Format(f)),
        };
        let stream = match build(&device, config, lease, back, stats) {
            // Taille de buffer refusée : on se rabat sur celle du pilote.
            Err(_) if config.buffer_size != BufferSize::Default => {
                config.buffer_size = BufferSize::Default;
                build(&device, config, lease, back, stats)?
            }
            r => r?,
        };
        stream.play()?;
        Ok((Stream::Cpal(stream), info))
    }
}

/// Détruit le flux sur un autre thread : cette destruction attend le pilote, parfois sans fin.
fn release(stream: impl Send + 'static, back: &Receiver<Engine>) -> Option<Engine> {
    let limit = Instant::now() + Duration::from_secs(1);
    let (tx, done) = bounded::<()>(0);
    // En cas d'échec du lancement, le flux est détruit ici même.
    let _ = std::thread::Builder::new().name("dj-audio-fin".into()).spawn(move || {
        drop(stream);
        drop(tx);
    });
    // Attendre la fin complète : la sortie doit être libre avant d'en rouvrir une.
    let _ = done.recv_deadline(limit);
    back.recv_deadline(limit).ok()
}

#[cfg(windows)]
fn device_name(id: Option<&str>) -> String {
    let host = cpal::default_host();
    id.and_then(|i| host.device_by_id(&i.parse().ok()?))
        .or_else(|| host.default_output_device())
        .and_then(|d| d.description().ok())
        .map(|d| d.name().to_owned())
        .unwrap_or_default()
}

/// Au-delà, la latence annoncée par le pilote est jugée fausse.
pub(crate) const MAX_LATENCY: Duration = Duration::from_millis(500);
/// Trames calculées par passe ; les buffers plus longs sont découpés.
const SCRATCH_FRAMES: usize = 1024;

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    lease: &mut EngineLease,
    back: &Receiver<Engine>,
    stats: &Arc<StreamStats>,
) -> Result<cpal::Stream, cpal::Error> {
    let own = EngineLease { engine: lease.engine.take(), back: lease.back.clone() };
    let channels = config.channels.max(1) as usize;
    let mut renderer = Renderer::new(own, config.sample_rate, channels, Arc::clone(stats));
    let err_stats = Arc::clone(stats);
    let result = device.build_output_stream(
        config,
        move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
            let t = info.timestamp();
            // Certains pilotes donnent des heures absurdes : ne pas les croire aveuglément.
            let latency = t.playback.duration_since(t.callback).min(MAX_LATENCY);
            let mut dst = out.iter_mut();
            renderer.render(dst.len() / channels, latency, |block| {
                for (o, s) in dst.by_ref().zip(block) {
                    *o = T::from_sample(*s);
                }
            });
        },
        // Peut être appelé depuis le thread audio : uniquement des atomiques.
        move |e: cpal::Error| match e.kind() {
            ErrorKind::Xrun => err_stats.driver_xrun(),
            ErrorKind::RealtimeDenied => err_stats.set_status(StreamStatus::NoRealtimePriority),
            ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => {
                err_stats.set_status(StreamStatus::Lost)
            }
            _ => {}
        },
        None,
    );
    if result.is_err() {
        // cpal a détruit le callback, donc rendu le moteur : une seconde tentative est possible.
        lease.engine = back.recv_timeout(Duration::from_secs(1)).ok();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Comme un flux : rend le moteur en étant détruit, quand le pilote le veut bien.
    struct Fake {
        _lease: EngineLease,
        driver: Receiver<()>,
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.driver.recv();
        }
    }

    #[test]
    fn stuck_driver_does_not_block_the_caller() {
        let open = || {
            let (tx, back) = bounded(1);
            let (driver_tx, driver) = bounded(0);
            let lease = EngineLease { engine: Some(Engine::new(48_000, 1).0), back: tx };
            (Fake { _lease: lease, driver }, back, driver_tx)
        };
        let (s, back, driver) = open();
        drop(driver);
        let t = Instant::now();
        assert!(release(s, &back).is_some() && t.elapsed() < Duration::from_millis(500));

        let (s, back, driver) = open();
        let t = Instant::now();
        assert!(release(s, &back).is_none(), "moteur perdu");
        assert!((0.9..2.0).contains(&t.elapsed().as_secs_f32()));
        // Le pilote se réveille plus tard : plus personne n'attend, rien ne casse.
        drop((back, driver));
    }
}
