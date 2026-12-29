//! Backend WASAPI faible latence. cpal n'offre que le mode partagé classique, figé à la période du
//! moteur audio de Windows (10 ms en général).
//!
//! - **Partagé rapide** (`IAudioClient3`) : cohabite avec les autres applications, mais seuls
//!   certains pilotes descendent sous 10 ms.
//! - **Exclusif** : dialogue direct avec le pilote, souvent dès 3 ms. Les autres applications
//!   perdent cette sortie tant que le flux est ouvert.

use crate::output::{Access, AudioError, EngineLease, LatencyOption, MAX_LATENCY,
    OutputConfig, OutputInfo, Renderer};
use crate::stats::{StreamStats, StreamStatus};
use crossbeam_channel::bounded;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, w};

type WinResult<T> = windows::core::Result<T>;

/// Unités de 100 ns par seconde.
const HNS: f64 = 1e7;
/// Sans signal du pilote pendant ce délai, le périphérique est considéré comme perdu.
const TIMEOUT_MS: u32 = 2000;
/// Réveils ignorés par la détection de coupures, le temps que l'horloge se stabilise.
const WARM_UP: u32 = 16;

/// Initialise COM sur le thread courant, et ne le libère que si l'initialisation a réussi.
struct Com(bool);
impl Com {
    fn new() -> Self {
        // SAFETY: appel sans précondition. Un échec (autre modèle déjà choisi) laisse COM utilisable.
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: équilibre l'appel réussi de `new`, sur le même thread (type non transféré).
            unsafe { CoUninitialize() }
        }
    }
}

/// Événement Win32 à réarmement automatique.
struct Event(HANDLE);
// SAFETY: un handle d'événement est utilisable depuis n'importe quel thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}
impl Event {
    fn new() -> WinResult<Self> {
        // SAFETY: arguments par défaut, handle détenu par `Event`.
        unsafe { CreateEventW(None, false, false, None) }.map(Event)
    }
    fn set(&self) {
        // SAFETY: handle valide tant que `self` existe.
        let _ = unsafe { SetEvent(self.0) };
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: handle détenu par nous seuls, fermé une fois.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Mémoire rendue par WASAPI, à libérer avec `CoTaskMemFree`.
struct MixFormat(*mut WAVEFORMATEX);
impl MixFormat {
    fn get(&self) -> WAVEFORMATEX {
        // SAFETY: pointeur valide fourni par GetMixFormat ; la structure n'est pas alignée.
        unsafe { std::ptr::read_unaligned(self.0) }
    }
    fn mask(&self) -> u32 {
        let f = self.get();
        if f.wFormatTag as u32 == WAVE_FORMAT_EXTENSIBLE && f.cbSize >= 22 {
            // SAFETY: cbSize >= 22 garantit la forme étendue.
            unsafe { std::ptr::read_unaligned(self.0.cast::<WAVEFORMATEXTENSIBLE>()) }.dwChannelMask
        } else {
            default_mask(f.nChannels)
        }
    }
}
impl Drop for MixFormat {
    fn drop(&mut self) {
        // SAFETY: alloué par COM, libéré une fois.
        unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
    }
}

fn default_mask(channels: u16) -> u32 {
    // Les N premières positions standard : 3 = avant gauche + avant droit.
    1u32.checked_shl(channels as u32).unwrap_or(0).wrapping_sub(1)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pcm {
    F32,
    I32,
    /// 24 bits utiles, calés à gauche dans 32.
    I24In32,
    I24,
    I16,
}

impl Pcm {
    /// Par ordre de préférence. Beaucoup de pilotes refusent le flottant en exclusif.
    const ALL: [Pcm; 5] = [Pcm::I32, Pcm::I24In32, Pcm::I24, Pcm::F32, Pcm::I16];

    fn bytes(self) -> usize {
        match self {
            Pcm::F32 | Pcm::I32 | Pcm::I24In32 => 4,
            Pcm::I24 => 3,
            Pcm::I16 => 2,
        }
    }

    fn describe(self, channels: u16, sr: u32, mask: u32) -> WAVEFORMATEXTENSIBLE {
        let align = channels * self.bytes() as u16;
        WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: channels,
                nSamplesPerSec: sr,
                nAvgBytesPerSec: sr * align as u32,
                nBlockAlign: align,
                wBitsPerSample: self.bytes() as u16 * 8,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: if self == Pcm::I24In32 { 24 } else { self.bytes() as u16 * 8 },
            },
            dwChannelMask: mask,
            SubFormat: if self == Pcm::F32 {
                KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
            } else {
                KSDATAFORMAT_SUBTYPE_PCM
            },
        }
    }

    /// Convertit des échantillons vers le format du périphérique. THREAD AUDIO.
    fn write(self, src: &[f32], dst: &mut [u8]) {
        // En f64 : un f32 ne représente pas 2^31 - 1, et +1.0 déborderait.
        let int = |s: f32| (s.clamp(-1.0, 1.0) as f64 * i32::MAX as f64) as i32;
        for (s, d) in src.iter().zip(dst.chunks_exact_mut(self.bytes())) {
            match self {
                Pcm::F32 => d.copy_from_slice(&s.to_le_bytes()),
                Pcm::I32 => d.copy_from_slice(&int(*s).to_le_bytes()),
                Pcm::I24In32 => d.copy_from_slice(&(int(*s) & !0xFF).to_le_bytes()),
                Pcm::I24 => d.copy_from_slice(&int(*s).to_le_bytes()[1..]),
                Pcm::I16 => d.copy_from_slice(&int(*s).to_le_bytes()[2..]),
            }
        }
    }
}

fn device(id: Option<&str>) -> WinResult<IMMDevice> {
    // SAFETY: COM est initialisé par l'appelant (`Com`).
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        match id {
            // Les identifiants de cpal sont ceux de Windows, préfixés par l'hôte.
            Some(id) => all.GetDevice(&HSTRING::from(id.strip_prefix("wasapi:").unwrap_or(id))),
            None => all.GetDefaultAudioEndpoint(eRender, eConsole),
        }
    }
}

fn client(d: &IMMDevice) -> WinResult<IAudioClient3> {
    // SAFETY: `d` est valide.
    unsafe { d.Activate(CLSCTX_ALL, None) }
}

fn mix_format(c: &IAudioClient3) -> WinResult<MixFormat> {
    // SAFETY: `c` est valide ; le résultat est pris en charge par `MixFormat`.
    unsafe { c.GetMixFormat() }.map(MixFormat)
}

/// (défaut, pas, min, max) en trames.
fn shared_periods(c: &IAudioClient3, f: &MixFormat) -> WinResult<(u32, u32, u32, u32)> {
    let (mut def, mut step, mut min, mut max) = (0, 0, 0, 0);
    // SAFETY: pointeurs vers des variables locales vivantes.
    unsafe { c.GetSharedModeEnginePeriod(f.0, &mut def, &mut step, &mut min, &mut max)? };
    Ok((def, step.max(1), min, max))
}

fn exclusive_format(c: &IAudioClient3, mix: &MixFormat) -> Option<(Pcm, WAVEFORMATEXTENSIBLE)> {
    let m = mix.get();
    let layouts = [(m.nChannels, mix.mask()), (2, default_mask(2))];
    for (channels, mask) in layouts {
        for sr in [m.nSamplesPerSec, 48_000, 44_100, 96_000] {
            for pcm in Pcm::ALL {
                let f = pcm.describe(channels, sr, mask);
                // SAFETY: `f` décrit une WAVEFORMATEXTENSIBLE complète (cbSize = 22).
                let ok = unsafe { c.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &f.Format, None) };
                if ok.is_ok() {
                    return Some((pcm, f));
                }
            }
        }
    }
    None
}

/// Modes réellement disponibles sous la latence partagée ordinaire.
pub(crate) fn latency_options(id: Option<&str>) -> Vec<LatencyOption> {
    let _com = Com::new();
    let query = || -> WinResult<Vec<LatencyOption>> {
        let c = client(&device(id)?)?;
        let mix = mix_format(&c)?;
        let sr = mix.get().nSamplesPerSec as f32;
        let mut out = Vec::new();
        if let Ok((def, _, min, _)) = shared_periods(&c, &mix)
            && min < def
        {
            let period_ms = min as f32 * 1000.0 / sr;
            out.push(LatencyOption { access: Access::SharedLowLatency, period_ms });
        }
        if exclusive_format(&c, &mix).is_some() {
            let mut min = 0;
            // SAFETY: pointeur vers une variable locale vivante.
            unsafe { c.GetDevicePeriod(None, Some(&mut min))? };
            let min = min as f32 / 1e4;
            // Une seconde option plus prudente, pour les machines qui coupent à la période minimale.
            out.extend([min, (min * 2.0).max(5.0)].map(|period_ms| LatencyOption {
                access: Access::Exclusive,
                period_ms,
            }));
        }
        Ok(out)
    };
    query().unwrap_or_default()
}

pub(crate) struct WasapiStream {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl WasapiStream {
    /// En cas d'échec, `lease` est détruit : le moteur revient par son canal.
    pub(crate) fn start(
        lease: EngineLease,
        cfg: &OutputConfig,
        stats: &Arc<StreamStats>,
    ) -> Result<(Self, OutputInfo), AudioError> {
        let stop = Arc::new(Event::new()?);
        let (tx, opened) = bounded(1);
        let (cfg, stats, signal) = (cfg.clone(), Arc::clone(stats), Arc::clone(&stop));
        let thread = std::thread::Builder::new()
            .name("dj-audio".into())
            .spawn(move || {
                let _com = Com::new();
                match Opened::new(&cfg) {
                    Ok(o) => {
                        let mut r = Renderer::new(lease, o.sample_rate, o.channels, stats);
                        let _ = tx.send(Ok((o.sample_rate, o.channels)));
                        if o.run(&mut r, &signal).is_err() {
                            r.stats().set_status(StreamStatus::Lost);
                        }
                    }
                    Err(e) => {
                        drop(lease);
                        let _ = tx.send(Err(e));
                    }
                }
            })
            .map_err(|_| AudioError::Unsupported)?;
        let this = Self { stop, thread: Some(thread) };
        let (sample_rate, channels) = opened.recv().map_err(|_| AudioError::Unsupported)??;
        Ok((this, OutputInfo { device: String::new(), sample_rate, channels }))
    }
}

/// Flux ouvert et prêt à démarrer. Reste sur le thread qui l'a créé.
struct Opened {
    client: IAudioClient3,
    render: IAudioRenderClient,
    clock: IAudioClock,
    ready: Event,
    exclusive: bool,
    pcm: Pcm,
    sample_rate: u32,
    channels: usize,
    buffer: u32,
}

impl Opened {
    fn new(cfg: &OutputConfig) -> Result<Self, AudioError> {
        let dev = device(cfg.device.as_deref())?;
        let mut c = client(&dev)?;
        let mix = mix_format(&c)?;
        let exclusive = cfg.access == Access::Exclusive;
        let (pcm, format);
        // SAFETY: tous les pointeurs visent des valeurs locales vivantes pendant l'appel.
        unsafe {
            if exclusive {
                (pcm, format) = exclusive_format(&c, &mix).ok_or(AudioError::Unsupported)?;
                let sr = format.Format.nSamplesPerSec as f64;
                let mut min = 0;
                c.GetDevicePeriod(None, Some(&mut min))?;
                let wanted = cfg.period_ms.map_or(min, |ms| (ms as f64 * 1e4) as i64).max(min);
                let init = |c: &IAudioClient3, period: i64| {
                    c.Initialize(
                        AUDCLNT_SHAREMODE_EXCLUSIVE,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        period,
                        period,
                        &format.Format,
                        None,
                    )
                };
                match init(&c, wanted) {
                    // Procédure documentée : reprendre la taille alignée que propose le pilote, avec
                    // un client neuf.
                    Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                        let n = c.GetBufferSize()? as f64;
                        c = client(&dev)?;
                        init(&c, (HNS * n / sr + 0.5) as i64)?;
                    }
                    r => r?,
                }
            } else {
                // Le moteur de Windows mélange en flottant ; la période doit être un multiple du pas.
                let m = mix.get();
                (pcm, format) =
                    (Pcm::F32, Pcm::F32.describe(m.nChannels, m.nSamplesPerSec, mix.mask()));
                let (_, step, min, max) = shared_periods(&c, &mix)?;
                let n = cfg.period_ms.map_or(0, |ms| (ms * m.nSamplesPerSec as f32 / 1000.0) as u32);
                let n = (n.div_ceil(step) * step).clamp(min, max);
                c.InitializeSharedAudioStream(
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    n,
                    &format.Format,
                    None,
                )?;
            }
            let ready = Event::new()?;
            c.SetEventHandle(ready.0)?;
            let f = format.Format;
            Ok(Self {
                render: c.GetService()?,
                clock: c.GetService()?,
                buffer: c.GetBufferSize()?,
                client: c,
                ready,
                exclusive,
                pcm,
                sample_rate: f.nSamplesPerSec,
                channels: f.nChannels as usize,
            })
        }
    }

    /// Boucle audio. Après le démarrage : ni allocation, ni verrou, ni E/S.
    fn run(&self, r: &mut Renderer, stop: &Event) -> WinResult<()> {
        // SAFETY: interfaces valides et utilisées sur ce seul thread ; les tampons de GetBuffer
        // font exactement `n` trames et ne sont plus touchés après ReleaseBuffer.
        unsafe {
            // Classe « Pro Audio » de MMCSS : l'équivalent Windows de la priorité temps réel.
            let mut task = 0;
            let boost = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
            if boost.is_err() {
                r.stats().set_status(StreamStatus::NoRealtimePriority);
            }
            // Un premier tampon de silence : le pilote exige des données avant le démarrage.
            self.render.GetBuffer(self.buffer)?;
            self.render.ReleaseBuffer(self.buffer, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            self.client.Start()?;
            let result = self.pump(r, stop);
            let _ = self.client.Stop();
            if let Ok(h) = boost {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
            result
        }
    }

    unsafe fn pump(&self, r: &mut Renderer, stop: &Event) -> WinResult<()> {
        let handles = [stop.0, self.ready.0];
        let frame_bytes = self.channels * self.pcm.bytes();
        let mut drops = DropDetector::default();
        let mut written = self.buffer as u64;
        // SAFETY: voir `run`.
        unsafe {
            let freq = self.clock.GetFrequency()?.max(1);
            // Part fixe annoncée par Windows. En exclusif, elle compte déjà le tampon.
            let fixed = self.client.GetStreamLatency().unwrap_or(0).max(0) as f64 / HNS;
            loop {
                let w = WaitForMultipleObjects(&handles, false, TIMEOUT_MS);
                if w == WAIT_OBJECT_0 {
                    return Ok(());
                }
                if w.0 != WAIT_OBJECT_0.0 + 1 {
                    return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
                }
                let n = if self.exclusive {
                    self.buffer
                } else {
                    self.buffer - self.client.GetCurrentPadding()?.min(self.buffer)
                };
                if n == 0 {
                    continue;
                }
                let mut pos = 0;
                if self.clock.GetPosition(&mut pos, None).is_ok() {
                    let played = pos as f64 * self.sample_rate as f64 / freq as f64;
                    for _ in 0..drops.missed(played - written as f64, self.buffer as f64) {
                        r.stats().driver_xrun();
                    }
                }
                let p = self.render.GetBuffer(n)?;
                let out = std::slice::from_raw_parts_mut(p, n as usize * frame_bytes);
                let mut at = 0;
                // Ce tampon sortira après les trames déjà en attente.
                let wait = if self.exclusive {
                    self.buffer as f64 / self.sample_rate as f64
                } else {
                    (self.buffer - n) as f64 / self.sample_rate as f64 + fixed
                };
                let latency = Duration::from_secs_f64(wait).min(MAX_LATENCY);
                r.render(n as usize, latency, |s| {
                    let end = at + s.len() * self.pcm.bytes();
                    self.pcm.write(s, &mut out[at..end]);
                    at = end;
                });
                self.render.ReleaseBuffer(n, 0)?;
                written += n as u64;
            }
        }
    }
}

/// Repère les coupures en comparant l'horloge du périphérique aux trames fournies.
///
/// En exclusif, WASAPI ne signale rien : un tampon manqué est rejoué, et l'horloge prend un
/// tampon d'avance définitif sur nos écritures. On compte ces marches. Un long gel peut n'en
/// laisser qu'une : le total indique qu'il y a eu coupure, pas sa durée.
#[derive(Default)]
struct DropDetector {
    seen: u32,
    base: f64,
    steps: u64,
}

impl DropDetector {
    fn missed(&mut self, lag: f64, buffer: f64) -> u64 {
        if self.seen < WARM_UP {
            self.base = if self.seen == 0 { lag } else { self.base.max(lag) };
            self.seen += 1;
            return 0;
        }
        let steps = ((lag - self.base) / buffer).round().max(0.0) as u64;
        let new = steps.saturating_sub(self.steps);
        self.steps = self.steps.max(steps);
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_samples_without_overflow() {
        let one = |p: Pcm, s: f32| {
            let mut b = vec![0; p.bytes()];
            p.write(&[s], &mut b);
            b
        };
        assert_eq!(one(Pcm::I16, 1.0), 32_767i16.to_le_bytes());
        assert_eq!(one(Pcm::I16, -9.0), (-32_768i16).to_le_bytes());
        assert_eq!(one(Pcm::I24, 1.0), [0xFF, 0xFF, 0x7F]);
        assert_eq!(one(Pcm::I24In32, 1.0), [0, 0xFF, 0xFF, 0x7F]);
        assert_eq!(one(Pcm::I32, 1.0), i32::MAX.to_le_bytes());
        assert_eq!(one(Pcm::F32, 0.25), 0.25f32.to_le_bytes());
        for p in Pcm::ALL {
            assert!(one(p, 0.0).iter().all(|b| *b == 0));
        }
    }

    #[test]
    fn counts_each_missed_buffer_once() {
        let mut d = DropDetector::default();
        let jitter = |i: u32| (i % 7) as f64 * 4.0;
        for i in 0..100 {
            assert_eq!(d.missed(-144.0 + jitter(i), 144.0), 0);
        }
        assert_eq!(d.missed(0.0, 144.0), 1);
        for i in 0..100 {
            assert_eq!(d.missed(jitter(i), 144.0), 0);
        }
        assert_eq!(d.missed(288.0, 144.0), 2);
    }
}
