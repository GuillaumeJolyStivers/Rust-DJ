//! Réécoute de ce que Windows envoie vraiment à la carte son, pour connaître la latence réelle : les
//! effets des pilotes ajoutent souvent des dizaines de millisecondes qu'ils n'annoncent pas.

use crate::AudioError;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, bounded};
use std::time::Instant;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Son réécouté : heure de sortie du premier échantillon (secondes depuis l'origine demandée), puis
/// les deux premiers canaux.
pub type Heard = (f64, Vec<[f32; 2]>);

/// Réécoute en cours, arrêtée à la destruction.
pub struct OutputMonitor {
    pub sample_rate: u32,
    pub blocks: Receiver<Heard>,
    _stream: cpal::Stream,
}

fn qpc_seconds() -> Option<f64> {
    let (mut count, mut freq) = (0, 0);
    // SAFETY: deux pointeurs valides vers des variables locales.
    unsafe {
        QueryPerformanceCounter(&mut count).ok()?;
        QueryPerformanceFrequency(&mut freq).ok()?;
    }
    Some(count as f64 / freq as f64)
}

impl OutputMonitor {
    /// `device` : identifiant de la sortie, ou `None` pour celle par défaut. Impossible en mode
    /// exclusif, où Windows ne voit pas passer le son.
    pub fn open(device: Option<&str>, epoch: Instant) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = match device {
            Some(id) => id.parse().ok().and_then(|id| host.device_by_id(&id)),
            None => host.default_output_device(),
        }
        .ok_or(AudioError::NoDevice)?;
        let config = device.default_output_config()?.config();
        let (sample_rate, channels) = (config.sample_rate, config.channels as usize);
        let (tx, blocks) = bounded(256);
        let stream = device.build_input_stream(
            config,
            move |data: &[f32], info: &cpal::InputCallbackInfo| {
                // `callback` est daté du dernier passage de la carte son, pas de maintenant.
                let Some(now) = qpc_seconds() else { return };
                let ahead = info.timestamp().capture.as_nanos() as f64 / 1e9 - now;
                let at = epoch.elapsed().as_secs_f64() + ahead;
                let pick = |f: &[f32]| [f[0], f[if channels > 1 { 1 } else { 0 }]];
                let _ = tx.try_send((at, data.chunks_exact(channels).map(pick).collect()));
            },
            // Une réécoute perdue ne coûte qu'une mesure.
            |_| {},
            None,
        )?;
        stream.play()?;
        Ok(Self { sample_rate, blocks, _stream: stream })
    }
}
