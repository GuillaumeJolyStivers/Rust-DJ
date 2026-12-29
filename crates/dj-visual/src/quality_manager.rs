//! Paliers de qualité : attribution après calibration, rétrogradation en direct.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Budget d'une image à 60 Hz, en millisecondes.
pub const FRAME_BUDGET_MS: f32 = 1000.0 / 60.0;
/// Marge exigée à la calibration : 25 % du budget restent libres.
pub const CALIBRATION_BUDGET_MS: f32 = FRAME_BUDGET_MS * 0.75;
/// Seuil du garde-fou pendant le mix.
pub const WATCHDOG_LIMIT_MS: f32 = FRAME_BUDGET_MS * 0.80;
/// Une inférence plus lente trahit un calcul sur processeur, même non déclaré.
const HOPELESS_INFERENCE_MS: f32 = 400.0;

const GIB: u64 = 1 << 30;
/// Une carte « 8 Go » en déclare un peu moins (8188 Mio, voire 7,8 Gio) : seuils abaissés d'autant.
const fn nominal_gb(n: u64) -> u64 {
    n * GIB - GIB / 2
}

/// Du plus léger au plus exigeant : l'ordre sert à rétrograder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Profile {
    PureShaders,
    AsyncLoops,
    Balanced,
    Ultra,
    /// Seulement après un benchmark : la calibration ne mesure pas l'IA à cette taille.
    Max,
}

/// Usage de l'IA pour un palier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AiPlan {
    /// Côté de l'image carrée stylisée.
    pub size: u32,
    /// Temps minimal entre deux inférences. Laisse respirer le GPU, donc le rendu.
    pub min_interval: Duration,
    /// Boucle générée en tâche de fond plutôt que flux en direct.
    pub looped: bool,
}

impl Profile {
    pub const ALL: [Self; 5] = [
        Self::PureShaders,
        Self::AsyncLoops,
        Self::Balanced,
        Self::Ultra,
        Self::Max,
    ];

    pub fn ai(self) -> Option<AiPlan> {
        let plan = |size, ms, looped| {
            Some(AiPlan {
                size,
                min_interval: Duration::from_millis(ms),
                looped,
            })
        };
        match self {
            Self::PureShaders => None,
            Self::AsyncLoops => plan(384, 250, true),
            // Une image stylisée pour deux affichées au plus, interpolées par le shader.
            Self::Balanced => plan(384, 40, false),
            Self::Ultra => plan(512, 33, false),
            Self::Max => plan(768, 33, false),
        }
    }

    pub fn lower(self) -> Option<Self> {
        match self {
            Self::PureShaders => None,
            Self::AsyncLoops => Some(Self::PureShaders),
            Self::Balanced => Some(Self::AsyncLoops),
            Self::Ultra => Some(Self::Balanced),
            Self::Max => Some(Self::Ultra),
        }
    }

    /// Mémoire graphique nécessaire, visuels et IA. Ordres de grandeur prudents, à comparer à
    /// l'enveloppe : la mesure réelle dépend du pilote et du modèle.
    pub fn memory_need(self) -> u64 {
        match self {
            Self::PureShaders => GIB / 4,
            Self::AsyncLoops | Self::Balanced => GIB * 3 / 2,
            Self::Ultra => GIB * 2,
            Self::Max => GIB * 4,
        }
    }
}

/// Ce que la calibration a constaté. Seule entrée de [`choose`], donc facile à tester.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub unified_memory: bool,
    /// Mémoire dédiée. `None` : inconnue.
    pub vram_total: Option<u64>,
    pub ram_total: u64,
    pub on_battery: bool,
    pub frame_720_ms: f32,
    pub frame_1080_ms: f32,
    /// `None` : 1080p coûte déjà trop pour que ce soit utile.
    #[serde(default)]
    pub frame_2160_ms: Option<f32>,
    /// Inférence en 512×512. `None` : aucun accélérateur n'accepte le modèle en entier.
    pub inference_ms: Option<f32>,
    /// Image 1080p pendant que l'IA tourne : elles se partagent souvent le même GPU.
    pub contended_frame_ms: Option<f32>,
}

impl Evidence {
    /// Coût ajouté par une définition supérieure à 1080p. `None` : non mesuré.
    fn extra_ms(&self, height: u32) -> Option<f32> {
        // Proportionnel aux pixels ajoutés.
        let pixels = |h: f32| h * h;
        let share = (pixels(height as f32) - pixels(1080.0)) / (pixels(2160.0) - pixels(1080.0));
        Some((self.frame_2160_ms? - self.frame_1080_ms).max(0.0) * share)
    }

    /// Mémoire que visuels et IA peuvent occuper ensemble.
    pub fn memory_envelope(&self) -> u64 {
        if self.unified_memory {
            // 37,5 %, au milieu de la fourchette de 35 à 40 %.
            self.ram_total / 8 * 3
        } else {
            self.vram_total.unwrap_or(0).saturating_sub(2 * GIB)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quality {
    pub profile: Profile,
    /// Hauteur de rendu des shaders ; l'affichage est agrandi ensuite.
    pub height: u32,
}

/// Attribue un palier. Dans le doute, le plus léger.
pub fn choose(e: &Evidence) -> Quality {
    let fits = |ms: f32| ms.is_finite() && ms > 0.0 && ms <= CALIBRATION_BUDGET_MS;
    let height = match (fits(e.frame_1080_ms), fits(e.frame_720_ms)) {
        (true, _) => 1080,
        (false, true) => 720,
        _ => 540,
    };
    // Les trois paliers avec IA promettent du 1080p à 60 images/s.
    let mut profile = if height < 1080 || e.on_battery {
        Profile::PureShaders
    } else {
        by_ai(e)
    };
    while profile.memory_need() > e.memory_envelope() {
        let Some(p) = profile.lower() else { break };
        profile = p;
    }
    let live = matches!(profile, Profile::Ultra | Profile::Balanced);
    if live && e.contended_frame_ms.is_some_and(|ms| !fits(ms)) {
        profile = profile.lower().unwrap_or(profile);
    }
    // Avec l'IA en direct, le fond doit tenir pendant qu'elle occupe la carte.
    let live = matches!(profile, Profile::Ultra | Profile::Balanced);
    let contended = e.contended_frame_ms.filter(|_| live).unwrap_or(0.0);
    let base = contended.max(e.frame_1080_ms);
    let height = [2160, 1440]
        .into_iter()
        .filter(|_| height == 1080)
        .find(|h| e.extra_ms(*h).is_some_and(|ms| fits(base + ms)))
        .unwrap_or(height);
    Quality { profile, height }
}

/// Pourquoi ce palier est exclu avant même de l'essayer. `None` : il peut être essayé.
pub fn refusal(e: &Evidence, p: Profile) -> Option<&'static str> {
    p.ai()?;
    if e.on_battery {
        return Some("ordinateur sur batterie");
    }
    let (memory, need) = match (e.unified_memory, p) {
        (true, Profile::Ultra | Profile::Max) => {
            return Some("réservé aux cartes à mémoire dédiée");
        }
        (true, Profile::Balanced) => (e.ram_total, 16),
        (true, _) => (e.ram_total, 8),
        (false, Profile::Max) => (e.vram_total.unwrap_or(0), 10),
        (false, Profile::Ultra) => (e.vram_total.unwrap_or(0), 8),
        (false, _) => (e.vram_total.unwrap_or(0), 6),
    };
    (memory < nominal_gb(need) || p.memory_need() > e.memory_envelope())
        .then_some("mémoire graphique insuffisante")
}

fn by_ai(e: &Evidence) -> Profile {
    let Some(ms) = e
        .inference_ms
        .filter(|ms| ms.is_finite() && *ms <= HOPELESS_INFERENCE_MS)
    else {
        return Profile::PureShaders;
    };
    if e.unified_memory {
        return match e.ram_total {
            r if r >= nominal_gb(16) && ms <= 60.0 => Profile::Balanced,
            r if r >= nominal_gb(8) => Profile::AsyncLoops,
            _ => Profile::PureShaders,
        };
    }
    match e.vram_total.unwrap_or(0) {
        v if v < nominal_gb(6) => Profile::PureShaders,
        v if v >= nominal_gb(8) && ms < 25.0 => Profile::Ultra,
        _ if ms <= 60.0 => Profile::Balanced,
        _ => Profile::AsyncLoops,
    }
}

/// Moyenne glissante des 60 dernières images.
#[derive(Debug, Clone)]
pub struct Watchdog {
    window: [f32; 60],
    len: usize,
    next: usize,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self {
            window: [0.0; 60],
            len: 0,
            next: 0,
        }
    }
}

impl Watchdog {
    /// Renvoie vrai quand la fenêtre est pleine et que sa moyenne dépasse 80 % du budget.
    pub fn push(&mut self, ms: f32) -> bool {
        // Une image isolée très lente (fenêtre déplacée…) ne doit pas décider seule.
        self.window[self.next] = if ms.is_finite() {
            ms.clamp(0.0, 4.0 * FRAME_BUDGET_MS)
        } else {
            0.0
        };
        self.next = (self.next + 1) % self.window.len();
        self.len = (self.len + 1).min(self.window.len());
        self.len == self.window.len() && self.average() > WATCHDOG_LIMIT_MS
    }

    pub fn average(&self) -> f32 {
        self.window[..self.len].iter().sum::<f32>() / self.len.max(1) as f32
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Palier courant. Ne remonte jamais seul : une remontée ferait osciller une machine qui chauffe.
#[derive(Debug, Clone)]
pub struct QualityManager {
    quality: Quality,
    watchdog: Watchdog,
}

impl QualityManager {
    pub fn new(quality: Quality) -> Self {
        Self {
            quality,
            watchdog: Watchdog::default(),
        }
    }

    pub fn quality(&self) -> Quality {
        self.quality
    }

    pub fn average_ms(&self) -> f32 {
        self.watchdog.average()
    }

    /// Enregistre le coût d'une image. `Some` : nouveau palier à appliquer.
    /// `rendered` : hauteur réellement calculée, parfois limitée par la fenêtre.
    pub fn observe(&mut self, frame_ms: f32, rendered: u32) -> Option<Quality> {
        self.watchdog
            .push(frame_ms)
            .then(|| self.degrade(rendered))
            .flatten()
    }

    /// Baisse d'un cran : retour au 1080p, puis palier, puis définition quand il n'y a plus d'IA à
    /// retirer.
    pub fn degrade(&mut self, rendered: u32) -> Option<Quality> {
        let q = &mut self.quality;
        // Baisser une définition que la fenêtre n'atteint pas ne soulagerait rien.
        q.height = q.height.min(rendered);
        match (q.profile.lower(), q.height) {
            (_, 1441..) => q.height = 1440,
            (_, 1081..) => q.height = 1080,
            (Some(p), _) => q.profile = p,
            (None, 721..) => q.height = 720,
            (None, 541..) => q.height = 540,
            _ => return None,
        }
        // Juger le nouveau palier sur ses propres images.
        self.watchdog.reset();
        Some(*q)
    }

    pub fn set(&mut self, quality: Quality) {
        *self = Self::new(quality);
    }

    /// Après un travail exceptionnel (recalibration), dont la durée ne dit rien du rendu.
    pub fn forget_history(&mut self) {
        self.watchdog.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discrete(gb: u64, ms: Option<f32>) -> Evidence {
        Evidence {
            vram_total: Some((gb * GIB).saturating_sub(4 * (1 << 20))),
            ram_total: 32 * GIB,
            frame_720_ms: 1.0,
            frame_1080_ms: 2.0,
            inference_ms: ms,
            ..Default::default()
        }
    }
    fn unified(gb: u64, ms: Option<f32>) -> Evidence {
        Evidence {
            unified_memory: true,
            vram_total: None,
            ram_total: gb * GIB,
            ..discrete(0, ms)
        }
    }
    impl Evidence {
        fn p(self) -> Profile {
            choose(&self).profile
        }
    }

    #[test]
    fn specification_table() {
        use Profile::*;
        assert_eq!(discrete(8, Some(24.0)).p(), Ultra);
        assert_eq!(discrete(8, Some(25.0)).p(), Balanced);
        assert_eq!(discrete(6, Some(10.0)).p(), Balanced, "Ultra exige 8 Go");
        assert_eq!(discrete(8, Some(61.0)).p(), AsyncLoops);
        assert_eq!(discrete(4, Some(5.0)).p(), PureShaders);
        assert_eq!(
            discrete(24, None).p(),
            PureShaders,
            "repli processeur refusé"
        );
        assert_eq!(
            discrete(24, Some(900.0)).p(),
            PureShaders,
            "repli processeur caché"
        );
        assert_eq!(
            unified(16, Some(10.0)).p(),
            Balanced,
            "Ultra exige une VRAM dédiée"
        );
        assert_eq!(unified(16, Some(80.0)).p(), AsyncLoops);
        assert_eq!(unified(8, Some(20.0)).p(), AsyncLoops);
        assert_eq!(unified(4, Some(20.0)).p(), PureShaders);
    }

    #[test]
    fn caution_wins() {
        let ok = discrete(16, Some(8.0));
        assert_eq!(
            Evidence {
                on_battery: true,
                ..ok
            }
            .p(),
            Profile::PureShaders
        );
        assert_eq!(
            Evidence {
                vram_total: None,
                ..ok
            }
            .p(),
            Profile::PureShaders
        );
        assert_eq!(
            Evidence {
                contended_frame_ms: Some(13.0),
                ..ok
            }
            .p(),
            Profile::Balanced
        );
        // 12,6 ms tiennent dans 16,7 ms, mais pas avec 25 % de marge.
        let slow = choose(&Evidence {
            frame_1080_ms: 12.6,
            ..ok
        });
        assert_eq!(
            slow,
            Quality {
                profile: Profile::PureShaders,
                height: 720
            }
        );
        assert_eq!(choose(&Evidence::default()).height, 540, "aucune mesure");
    }

    #[test]
    fn envelopes() {
        assert_eq!(unified(16, None).memory_envelope(), 6 * GIB);
        assert!(discrete(8, None).memory_envelope() < 6 * GIB);
    }

    #[test]
    fn watchdog_steps_down_one_level_at_a_time() {
        let mut m = QualityManager::new(Quality {
            profile: Profile::Ultra,
            height: 1080,
        });
        for _ in 0..600 {
            assert_eq!(m.observe(WATCHDOG_LIMIT_MS - 0.1, 1080), None);
        }
        let mut seen = Vec::new();
        for i in 0..1000 {
            if let Some(q) = m.observe(15.0, 1080) {
                seen.push((i, q.profile, q.height));
            }
        }
        use Profile::*;
        let steps: Vec<_> = seen.iter().map(|s| (s.1, s.2)).collect();
        assert_eq!(
            steps,
            [
                (Balanced, 1080),
                (AsyncLoops, 1080),
                (PureShaders, 1080),
                (PureShaders, 720),
                (PureShaders, 540)
            ]
        );
        assert!(
            seen.windows(2).all(|w| w[1].0 - w[0].0 == 60),
            "chaque palier a sa chance"
        );
    }

    #[test]
    fn definition_above_1080p_needs_headroom() {
        let height = |full: Option<f32>, contended: Option<f32>| {
            let e = Evidence {
                frame_2160_ms: full,
                contended_frame_ms: contended,
                ..discrete(8, Some(8.0))
            };
            choose(&e).height
        };
        assert_eq!(height(None, None), 1080, "4K non mesuré");
        assert_eq!(height(Some(4.0), None), 2160);
        assert_eq!(height(Some(4.0), Some(3.0)), 2160);
        assert_eq!(height(Some(100.0), None), 1080);
        // 1440p n'ajoute qu'un quart du surcoût de la 4K.
        assert_eq!(height(Some(2.0 + FRAME_BUDGET_MS), None), 1440);
    }

    #[test]
    fn watchdog_drops_definition_before_ai() {
        let start = Quality {
            profile: Profile::Max,
            height: 2160,
        };
        let mut m = QualityManager::new(start);
        let mut next = |rendered| m.degrade(rendered).map(|q| (q.profile, q.height));
        assert_eq!(next(2160), Some((Profile::Max, 1440)));
        assert_eq!(next(1440), Some((Profile::Max, 1080)));
        assert_eq!(next(1080), Some((Profile::Ultra, 1080)));
        // Fenêtre en 1080p : baisser la définition ne changerait rien, l'IA passe d'abord.
        let mut m = QualityManager::new(start);
        let q = m.degrade(1080).unwrap();
        assert_eq!((q.profile, q.height), (Profile::Ultra, 1080));
    }

    #[test]
    fn a_single_hiccup_is_forgiven() {
        let mut m = QualityManager::new(Quality {
            profile: Profile::Ultra,
            height: 1080,
        });
        for i in 0..300 {
            assert_eq!(m.observe(if i == 100 { 5000.0 } else { 3.0 }, 1080), None);
        }
    }
}
