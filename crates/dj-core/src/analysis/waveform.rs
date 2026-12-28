use crate::track::TrackBuffer;

/// Trames par point au niveau le plus fin (~3 ms à 44,1 kHz).
pub const BASE_BIN_FRAMES: usize = 128;

/// Un point de forme d'onde, quantifié sur 8 bits : trois octets suffisent à l'affichage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaveBin {
    pub min: i8,
    pub max: i8,
    pub rms: u8,
}

impl WaveBin {
    fn merge(a: Self, b: Self) -> Self {
        let (x, y) = (a.rms as f32, b.rms as f32);
        Self {
            min: a.min.min(b.min),
            max: a.max.max(b.max),
            rms: ((x * x + y * y) * 0.5).sqrt().round() as u8,
        }
    }
}

/// Forme d'onde multi-résolution : chaque niveau divise la résolution par deux.
///
/// L'UI choisit le niveau dont un point couvre au plus un pixel : le coût d'affichage dépend de la
/// largeur de l'écran, jamais de la durée du morceau ni du zoom.
#[derive(Clone, Debug, Default)]
pub struct Waveform {
    levels: Vec<Vec<WaveBin>>,
}

impl Waveform {
    pub fn analyze(track: &TrackBuffer) -> Self {
        let n = track.ready_frames() as usize;
        let base = (0..n.div_ceil(BASE_BIN_FRAMES))
            .map(|b| {
                let start = b * BASE_BIN_FRAMES;
                let end = (start + BASE_BIN_FRAMES).min(n);
                let (mut lo, mut hi, mut sq) = (0.0f32, 0.0f32, 0.0f32);
                for i in start..end {
                    let [l, r] = track.frame(i as i64).unwrap_or_default();
                    lo = lo.min(l).min(r);
                    hi = hi.max(l).max(r);
                    sq += (l * l + r * r) * 0.5;
                }
                let rms = (sq / (end - start) as f32).sqrt();
                WaveBin {
                    min: (lo * 127.0).clamp(-127.0, 0.0) as i8,
                    max: (hi * 127.0).clamp(0.0, 127.0) as i8,
                    rms: (rms * 255.0).clamp(0.0, 255.0) as u8,
                }
            })
            .collect();
        Self::from_base(base)
    }

    fn from_base(base: Vec<WaveBin>) -> Self {
        let mut levels = vec![base];
        while let Some(last) = levels.last().filter(|l| l.len() > 256) {
            let next = last
                .chunks(2)
                .map(|p| WaveBin::merge(p[0], *p.get(1).unwrap_or(&p[0])))
                .collect();
            levels.push(next);
        }
        Self { levels }
    }

    pub fn is_empty(&self) -> bool {
        self.levels.first().is_none_or(Vec::is_empty)
    }

    /// Résume l'intervalle de trames `[start, end)` en un seul point (une colonne de pixels).
    pub fn column(&self, start: f64, end: f64) -> Option<WaveBin> {
        if self.is_empty() || end <= 0.0 || end <= start {
            return None;
        }
        let want = ((end - start) / BASE_BIN_FRAMES as f64).max(1.0).log2().floor() as usize;
        let lvl = want.min(self.levels.len() - 1);
        let bins = &self.levels[lvl];
        let size = (BASE_BIN_FRAMES << lvl) as f64;
        let i0 = (start.max(0.0) / size) as usize;
        let i1 = ((end / size).ceil() as usize).clamp(i0 + 1, i0 + 1 + bins.len());
        bins.get(i0..i1.min(bins.len()))?.iter().copied().reduce(WaveBin::merge)
    }

    /// Sérialise le niveau le plus fin ; les autres se recalculent instantanément.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.levels
            .first()
            .into_iter()
            .flatten()
            .flat_map(|b| [b.min as u8, b.max as u8, b.rms])
            .collect()
    }

    /// `None` si la taille est incohérente (cache corrompu).
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (bins, rest) = bytes.as_chunks::<3>();
        rest.is_empty().then(|| {
            Self::from_base(
                bins.iter()
                    .map(|[a, b, c]| WaveBin { min: *a as i8, max: *b as i8, rms: *c })
                    .collect(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_survive_every_zoom_level() {
        let mut s = vec![0.0f32; 2 * 500_000];
        s[2 * 300_000] = 1.0;
        let w = Waveform::analyze(&TrackBuffer::from_interleaved(1, 44_100, &s));
        for span in [128.0, 1_000.0, 20_000.0, 500_000.0] {
            let start = (300_000.0f64 / span).floor() * span;
            assert_eq!(w.column(start, start + span).map(|b| b.max), Some(127), "{span}");
        }
        assert_eq!(w.column(0.0, 10_000.0).map(|b| b.max), Some(0));
        assert_eq!(w.column(-500.0, -10.0), None);
        assert_eq!(w.column(9e9, 9e9 + 1.0), None);
        let back = Waveform::from_bytes(&w.to_bytes()).unwrap_or_default();
        assert_eq!(back.levels, w.levels);
        assert!(Waveform::from_bytes(&[1, 2]).is_none());
    }
}
