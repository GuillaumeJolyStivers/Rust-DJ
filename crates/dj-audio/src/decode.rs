//! Décodage progressif (MP3, FLAC, WAV, OGG Vorbis) vers un [`TrackBuffer`].

use dj_core::{TrackBuffer, TrackWriter};
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTag};

pub const EXTENSIONS: [&str; 5] = ["mp3", "flac", "wav", "ogg", "oga"];

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("lecture impossible : {0}")]
    Io(#[from] std::io::Error),
    #[error("format non reconnu ou corrompu : {0}")]
    Format(#[from] SymError),
    #[error("aucune piste audio exploitable")]
    NoAudio,
    #[error("annulé")]
    Cancelled,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackMeta {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub seconds: Option<f64>,
}

impl TrackMeta {
    /// Titre à afficher : l'étiquette, sinon le nom du fichier sans extension.
    pub fn title_or_file_name(&self, path: &Path) -> String {
        self.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| {
            path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
        })
    }
}

struct Opened {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    frames: Option<u64>,
    meta: TrackMeta,
}

fn open(path: &Path) -> Result<Opened, DecodeError> {
    let mss = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?;

    let mut meta = TrackMeta::default();
    if let Some(rev) = format.metadata().skip_to_latest() {
        for tag in rev.media.tags.iter().chain(rev.per_track.iter().flat_map(|t| &t.metadata.tags)) {
            match &tag.std {
                Some(StandardTag::TrackTitle(s)) => meta.title = Some(s.trim().to_owned()),
                Some(StandardTag::Artist(s)) => meta.artist = Some(s.trim().to_owned()),
                _ => {}
            }
        }
    }

    let track = format.default_track(TrackType::Audio).ok_or(DecodeError::NoAudio)?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or(DecodeError::NoAudio)?;
    let frames = track.num_frames;
    if let (Some(n), Some(sr)) = (frames, params.sample_rate.filter(|r| *r > 0)) {
        meta.seconds = Some(n as f64 / sr as f64);
    }
    let decoder =
        symphonia::default::get_codecs().make_audio_decoder(params, &AudioDecoderOptions::default())?;
    let track_id = track.id;
    Ok(Opened { format, decoder, track_id, frames, meta })
}

/// Lit seulement les étiquettes et la durée (import rapide).
pub fn read_meta(path: &Path) -> Result<TrackMeta, DecodeError> {
    open(path).map(|o| o.meta)
}

/// Décode un fichier entier. `ready` est appelé dès que la piste existe, avant la fin du
/// décodage : la lecture peut commencer pendant que cette fonction continue.
///
/// Un paquet corrompu est ignoré ; un fichier tronqué donne une piste plus courte.
pub fn decode_file(
    path: &Path,
    id: u64,
    cancel: &AtomicBool,
    ready: impl FnOnce(&Arc<TrackBuffer>, &TrackMeta),
) -> Result<(Arc<TrackBuffer>, TrackMeta), DecodeError> {
    let Opened { mut format, mut decoder, track_id, frames, mut meta } = open(path)?;
    let mut ready = Some(ready);
    let mut out: Option<(Arc<TrackBuffer>, TrackWriter)> = None;
    let (mut raw, mut stereo) = (Vec::<f32>::new(), Vec::<f32>::new());

    while let Ok(Some(packet)) = format.next_packet() {
        if cancel.load(Ordering::Relaxed) {
            return Err(DecodeError::Cancelled);
        }
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(a) => a,
            Err(SymError::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let rate = audio.spec().rate();
        let channels = audio.spec().channels().count();
        if channels == 0 || audio.frames() == 0 {
            continue;
        }
        audio.copy_to_vec_interleaved(&mut raw);
        stereo.clear();
        // Mono dupliqué ; au-delà de deux canaux, seuls avant gauche et droit sont gardés.
        stereo.extend(raw.chunks_exact(channels).flat_map(|f| [f[0], f[usize::from(channels > 1)]]));

        let (buf, writer) = out.get_or_insert_with(|| TrackBuffer::new(id, rate, frames));
        // Changement de taux en cours de flux (OGG chaîné) : non géré, on s'arrête là.
        if buf.sample_rate() != rate || !writer.push_interleaved(&stereo) {
            break;
        }
        if buf.ready_frames() > 0
            && let Some(f) = ready.take()
        {
            f(buf, &meta);
        }
    }

    let (buf, writer) = out.ok_or(DecodeError::NoAudio)?;
    writer.finish();
    let n = buf.total_frames().filter(|n| *n > 0).ok_or(DecodeError::NoAudio)?;
    meta.seconds = Some(n as f64 / buf.sample_rate() as f64);
    // Morceau plus court qu'un bloc : il n'a été publié qu'à l'instant.
    if let Some(f) = ready.take() {
        f(&buf, &meta);
    }
    Ok((buf, meta))
}
