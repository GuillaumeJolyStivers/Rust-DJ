//! Son capté sur l'ordinateur : une entrée de carte son ou, sous Windows, ce qu'une sortie joue, quel que
//! soit le logiciel. Sert aux visuels d'une source externe, et à mesurer la latence réelle d'une sortie :
//! les effets des pilotes ajoutent souvent des dizaines de millisecondes qu'ils n'annoncent pas.

use crate::{AudioError, OutputDevice};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig,
    SupportedStreamConfig};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::time::Instant;

/// Son capté : heure du premier échantillon (secondes depuis l'origine demandée), puis les deux premiers
/// canaux. Un bloc vide annonce que l'appareil est perdu.
pub type Heard = (f64, Vec<[f32; 2]>);

/// Capture en cours, arrêtée à la destruction.
pub struct Capture {
    pub sample_rate: u32,
    pub blocks: Receiver<Heard>,
    _stream: cpal::Stream,
}

impl Capture {
    /// Ce que joue une sortie : `device` est son identifiant, ou `None` pour celle par défaut. Impossible
    /// en mode exclusif ou en ASIO, où Windows ne voit pas passer le son.
    #[cfg(windows)]
    pub fn output(device: Option<&str>, epoch: Instant) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = match device {
            Some(id) => id.parse().ok().and_then(|id| host.device_by_id(&id)),
            None => host.default_output_device(),
        }
        .ok_or(AudioError::NoDevice)?;
        let config = device.default_output_config()?;
        Self::open(&device, config, epoch)
    }

    /// Une entrée : ligne, micro, table de mixage USB.
    pub fn input(device: &str, epoch: Instant) -> Result<Self, AudioError> {
        let id = device.parse().ok();
        let device = id.and_then(|id| cpal::default_host().device_by_id(&id));
        let device = device.ok_or(AudioError::NoDevice)?;
        let config = device.default_input_config()?;
        Self::open(&device, config, epoch)
    }

    fn open(device: &Device, config: SupportedStreamConfig, epoch: Instant) -> Result<Self, AudioError> {
        let build = match config.sample_format() {
            SampleFormat::F32 => build::<f32>,
            SampleFormat::I16 => build::<i16>,
            SampleFormat::I24 => build::<cpal::I24>,
            SampleFormat::I32 => build::<i32>,
            SampleFormat::U16 => build::<u16>,
            f => return Err(AudioError::Format(f)),
        };
        let (tx, blocks) = bounded(256);
        let stream = build(device, config.config(), epoch, tx)?;
        stream.play()?;
        Ok(Self { sample_rate: config.sample_rate(), blocks, _stream: stream })
    }
}

fn build<T: SizedSample + 'static>(
    device: &Device,
    config: StreamConfig,
    epoch: Instant,
    tx: Sender<Heard>,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let lost = tx.clone();
    device.build_input_stream(
        config,
        move |data: &[T], info: &cpal::InputCallbackInfo| {
            let Some(ahead) = age(info) else { return };
            let at = epoch.elapsed().as_secs_f64() + ahead;
            let s = |x: T| <f32 as FromSample<T>>::from_sample_(x);
            let pick = |f: &[T]| [s(f[0]), s(f[if channels > 1 { 1 } else { 0 }])];
            let _ = tx.try_send((at, data.chunks_exact(channels).map(pick).collect()));
        },
        move |e: cpal::Error| {
            if matches!(e.kind(), ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated) {
                let _ = lost.try_send((0.0, Vec::new()));
            }
        },
        None,
    )
}

/// Heure du son par rapport à maintenant, en secondes : négative s'il est déjà passé.
#[cfg(windows)]
fn age(info: &cpal::InputCallbackInfo) -> Option<f64> {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut count, mut freq) = (0, 0);
    // SAFETY: deux pointeurs valides vers des variables locales.
    unsafe {
        QueryPerformanceCounter(&mut count).ok()?;
        QueryPerformanceFrequency(&mut freq).ok()?;
    }
    // `callback` est daté du dernier passage de la carte son, pas de maintenant.
    Some(info.timestamp().capture.as_nanos() as f64 / 1e9 - count as f64 / freq as f64)
}

#[cfg(not(windows))]
fn age(info: &cpal::InputCallbackInfo) -> Option<f64> {
    let t = info.timestamp();
    Some((t.capture.as_nanos() as f64 - t.callback.as_nanos() as f64) / 1e9)
}

pub fn list_inputs() -> Result<Vec<OutputDevice>, AudioError> {
    Ok(cpal::default_host().input_devices()?.filter_map(|d| OutputDevice::of(&d)).collect())
}
