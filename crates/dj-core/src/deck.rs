//! Un deck : tête de lecture, cue, boucles, jog, synchronisation.

use crate::analysis::BeatGrid;
use crate::command::HOT_CUES;
use crate::dsp::Smoothed;
use crate::shared::DeckState;
use crate::track::TrackBuffer;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Durée des fondus anti-clic sur chaque saut, pause et reprise.
const DECLICK_S: f32 = 0.004;
/// Inertie du scratch : temps pour rattraper la main.
const SCRATCH_TAU_S: f64 = 0.008;
/// Retour du pitch-bend à zéro quand le plateau s'arrête.
const BEND_TAU_S: f64 = 0.08;
const MIN_LOOP_S: f64 = 0.010;

#[derive(Debug, Clone, Copy)]
struct Loop {
    start: f64,
    end: f64,
    active: bool,
}

#[derive(Debug)]
pub struct Deck {
    out_sr: f64,
    track: Option<Arc<TrackBuffer>>,
    grid: Option<BeatGrid>,
    pos: f64,
    playing: bool,
    /// Vrai pendant la pré-écoute « CUE tenu ».
    previewing: bool,
    cue: f64,
    hot_cues: [Option<f64>; HOT_CUES],
    lp: Option<Loop>,
    tempo: Smoothed,

    touched: bool,
    scratch: f64,
    bend: f64,
    scratch_coef: f64,
    bend_decay: f64,

    // Anti-clic : l'ancienne tête continue en s'éteignant pendant que la nouvelle monte.
    voice: bool,
    fade: f32,
    fade_step: f32,
    fade_pos: f64,
    fade_gain: f32,

    /// Dernière trame produite, éteinte progressivement si les données manquent.
    hold: [f32; 2],
    starved: bool,
}

impl Deck {
    pub fn new(out_sr: f32) -> Self {
        let mut d = Self {
            out_sr: 1.0,
            track: None,
            grid: None,
            pos: 0.0,
            playing: false,
            previewing: false,
            cue: 0.0,
            hot_cues: [None; HOT_CUES],
            lp: None,
            tempo: Smoothed::new(1.0, 0.005, out_sr),
            touched: false,
            scratch: 0.0,
            bend: 0.0,
            scratch_coef: 0.0,
            bend_decay: 0.0,
            voice: false,
            fade: 0.0,
            fade_step: 0.0,
            fade_pos: 0.0,
            fade_gain: 0.0,
            hold: [0.0; 2],
            starved: false,
        };
        d.set_sample_rate(out_sr);
        d
    }

    /// Adapte les constantes de temps. La position, en trames de la piste, reste valable.
    pub fn set_sample_rate(&mut self, sr: f32) {
        let tempo = self.tempo.tick();
        self.out_sr = sr as f64;
        self.tempo = Smoothed::new(tempo, 0.005, sr);
        self.scratch_coef = 1.0 - (-1.0 / (SCRATCH_TAU_S * self.out_sr)).exp();
        self.bend_decay = (-1.0 / (BEND_TAU_S * self.out_sr)).exp();
        self.fade_step = 1.0 / (DECLICK_S * sr);
    }

    // ---- Transport -------------------------------------------------------------------------

    /// Remplace la piste et rend l'ancienne : l'appelant doit la libérer hors du thread audio.
    #[must_use]
    pub fn load(&mut self, track: Arc<TrackBuffer>) -> Option<Arc<TrackBuffer>> {
        self.grid = None;
        self.pos = 0.0;
        self.playing = false;
        self.previewing = false;
        self.cue = 0.0;
        self.hot_cues = [None; HOT_CUES];
        self.lp = None;
        self.scratch = 0.0;
        self.bend = 0.0;
        self.voice = false;
        // L'ancienne piste n'est plus lisible : `hold` éteint le son restant sans clic.
        self.fade = 0.0;
        self.track.replace(track)
    }

    /// Reprend une piste là où un moteur perdu l'avait laissée, d'après son dernier état publié.
    /// Une autre piste que la sienne est simplement chargée. HORS thread audio.
    pub(crate) fn resume(&mut self, t: Arc<TrackBuffer>, grid: Option<BeatGrid>, s: &DeckState, tempo: f32) {
        let same = t.id() == s.track_id();
        self.track = Some(t);
        self.grid = grid.filter(|g| g.is_valid());
        self.tempo.snap(tempo);
        if !same {
            return;
        }
        let sane = |p: f64| if p.is_finite() { p.max(0.0) } else { 0.0 };
        self.cue = sane(s.cue());
        self.hot_cues = std::array::from_fn(|i| s.hot_cue(i));
        self.lp = s.loop_range().map(|(start, end)| Loop { start, end, active: s.loop_active() });
        // CUE tenu : le relâchement a pu se perdre avec le moteur. Ne pas partir en lecture.
        let previewing = s.previewing.load(Ordering::Relaxed);
        self.pos = if previewing { self.cue } else { sane(s.position()) };
        self.playing = s.playing() && !previewing;
        self.refresh_voice();
    }

    pub fn has_track(&self) -> bool {
        self.track.is_some()
    }
    pub fn playing(&self) -> bool {
        self.playing
    }
    pub fn previewing(&self) -> bool {
        self.previewing
    }
    pub fn position(&self) -> f64 {
        self.pos
    }

    pub fn set_grid(&mut self, track_id: u64, grid: Option<BeatGrid>) {
        if self.track.as_ref().is_some_and(|t| t.id() == track_id) {
            self.grid = grid.filter(|g| g.is_valid());
        }
    }

    pub fn set_playing(&mut self, on: bool) {
        self.previewing = false;
        self.playing = on && self.track.is_some();
        self.refresh_voice();
    }

    pub fn cue_press(&mut self) {
        if self.track.is_none() {
            return;
        }
        if self.playing {
            // En lecture : retour au point de cue, à l'arrêt.
            self.previewing = false;
            self.playing = false;
            self.jump(self.cue);
        } else if (self.pos - self.cue).abs() < 1.0 {
            // Arrêté sur le cue : pré-écoute tant que le bouton est tenu.
            self.previewing = true;
            self.playing = true;
        } else {
            self.cue = self.pos;
        }
        self.refresh_voice();
    }

    pub fn cue_release(&mut self) {
        // PLAY pendant la pré-écoute a déjà remis `previewing` à faux : la lecture continue.
        if self.previewing {
            self.previewing = false;
            self.playing = false;
            self.jump(self.cue);
            self.refresh_voice();
        }
    }

    pub fn seek(&mut self, frame: f64) {
        if let Some(t) = &self.track
            && frame.is_finite()
        {
            let end = t.display_frames().saturating_sub(1) as f64;
            self.jump(frame.clamp(0.0, end));
        }
    }

    pub fn seek_beats(&mut self, beats: f64) {
        if let Some(g) = self.grid {
            self.seek(self.pos + beats * g.frames_per_beat());
        }
    }

    pub fn hot_cue(&mut self, i: u8) {
        if self.track.is_none() {
            return;
        }
        let pos = self.pos;
        if let Some(slot) = self.hot_cues.get_mut(i as usize) {
            match *slot {
                Some(p) => self.seek(p),
                None => *slot = Some(pos),
            }
        }
    }

    pub fn set_hot_cue(&mut self, i: u8, pos: Option<f64>) {
        if let Some(slot) = self.hot_cues.get_mut(i as usize) {
            *slot = pos.filter(|p| p.is_finite() && *p >= 0.0);
        }
    }

    // ---- Boucles ---------------------------------------------------------------------------

    pub fn loop_in(&mut self) {
        if self.track.is_some() {
            // `end == start` signale une boucle en cours de définition.
            self.lp = Some(Loop { start: self.pos, end: self.pos, active: false });
        }
    }

    pub fn loop_out(&mut self) {
        let (pos, min) = (self.pos, self.min_loop());
        if let Some(l) = &mut self.lp
            && pos - l.start >= min
        {
            l.end = pos;
            l.active = true;
            let start = l.start;
            self.jump(start);
        }
    }

    pub fn loop_toggle(&mut self) {
        let min = self.min_loop();
        let Some(l) = &mut self.lp else { return };
        if l.end - l.start < min {
            return;
        }
        l.active = !l.active;
        // Réactivation loin de la boucle : on y retourne, comme « RELOOP ».
        if l.active && !(l.start..l.end).contains(&self.pos) {
            let start = l.start;
            self.jump(start);
        }
    }

    pub fn loop_beats(&mut self, beats: f64) {
        let (Some(g), true) = (self.grid, beats.is_finite() && beats > 0.0) else { return };
        let fpb = g.frames_per_beat();
        // Début calé sur le temps précédent, ou sur la subdivision pour les boucles courtes :
        // la position courante est ainsi toujours dans la boucle.
        let unit = beats.min(1.0);
        let start = g.first_beat + (g.beat_at(self.pos) / unit).floor() * unit * fpb;
        let len = beats * fpb;
        if len >= self.min_loop() {
            self.lp = Some(Loop { start, end: start + len, active: true });
        }
    }

    pub fn loop_scale(&mut self, k: f64) {
        let (pos, min) = (self.pos, self.min_loop());
        let Some(l) = &mut self.lp else { return };
        let len = (l.end - l.start) * k;
        if !len.is_finite() || len < min {
            return;
        }
        let inside = (l.start..l.end).contains(&pos);
        l.end = l.start + len;
        if l.active && inside && pos >= l.end {
            let p = l.start + (pos - l.start) % len;
            self.jump(p);
        }
    }

    fn min_loop(&self) -> f64 {
        self.track.as_ref().map_or(1.0, |t| MIN_LOOP_S * t.sample_rate() as f64)
    }

    // ---- Jog et synchronisation ------------------------------------------------------------

    pub fn jog_touch(&mut self, on: bool) {
        self.touched = on && self.track.is_some();
        self.scratch = 0.0;
        self.bend = 0.0;
        self.refresh_voice();
    }

    pub fn jog_move(&mut self, seconds: f32) {
        let Some(t) = &self.track else { return };
        if !seconds.is_finite() {
            return;
        }
        if self.touched || !self.playing {
            let sr = t.sample_rate() as f64;
            // Borné à une seconde de retard : un contrôleur défaillant ne peut pas emballer le deck.
            self.scratch = (self.scratch + seconds as f64 * sr).clamp(-sr, sr);
        } else {
            self.bend = (self.bend + seconds as f64 * 0.5).clamp(-0.3, 0.3);
        }
        self.refresh_voice();
    }

    pub fn grid(&self) -> Option<BeatGrid> {
        self.grid
    }

    /// Durée d'un temps en secondes réelles, au tempo donné.
    fn beat_seconds(&self, tempo: f64) -> Option<f64> {
        Some(60.0 / (self.grid?.bpm * tempo))
    }

    /// Tempo à appliquer pour suivre `master`, dont le tempo courant est `master_tempo`.
    ///
    /// Le rapport est ramené à l'octave la plus proche : 87 BPM se cale sur 174, pas sur le double.
    pub fn sync_tempo(&self, master: &Deck, master_tempo: f64) -> Option<f64> {
        let target = master.grid?.bpm * master_tempo;
        let mut r = target / self.grid?.bpm;
        if !(r.is_finite() && r > 0.0) {
            return None;
        }
        while r > std::f64::consts::SQRT_2 {
            r *= 0.5;
        }
        while r < std::f64::consts::FRAC_1_SQRT_2 {
            r *= 2.0;
        }
        Some(r)
    }

    /// Applique le tempo et, si les deux decks jouent, aligne les temps.
    pub fn sync_to(&mut self, master: &Deck, master_tempo: f64, tempo: f64) {
        self.tempo.snap(tempo as f32);
        let (Some(g), Some(mg)) = (self.grid, master.grid) else { return };
        let (Some(own), Some(mas)) = (self.beat_seconds(tempo), master.beat_seconds(master_tempo))
        else {
            return;
        };
        if !(self.playing && master.playing) {
            return;
        }
        // Longueur de notre temps, en temps du master (1, 2 ou 1/2).
        let k = own / mas;
        let diff = mg.beat_at(master.pos) - g.beat_at(self.pos) * k;
        let diff = diff - diff.round();
        let target = self.pos + diff / k * g.frames_per_beat();
        // Au tout début de la piste, reculer est impossible : on avance d'un temps.
        let target = if target < 0.0 { target + g.frames_per_beat() / k } else { target };
        self.seek(target);
    }

    // ---- Rendu -----------------------------------------------------------------------------

    fn refresh_voice(&mut self) {
        let on = self.track.is_some()
            && (self.playing || self.touched || self.scratch.abs() > 0.5);
        if on != self.voice {
            self.begin_fade();
            self.voice = on;
        }
    }

    fn begin_fade(&mut self) {
        // Plusieurs transitions avant la moindre trame rendue (CUE = stop + saut) : seule la
        // première tête était audible, c'est elle qu'il faut éteindre.
        if self.fade >= 1.0 {
            return;
        }
        self.fade_pos = self.pos;
        self.fade_gain = if self.voice { 1.0 - self.fade } else { 0.0 };
        self.fade = 1.0;
    }

    fn jump(&mut self, to: f64) {
        self.begin_fade();
        self.pos = to;
    }

    /// À appeler une fois par callback, avant [`Deck::next_frame`].
    pub fn begin_block(&mut self, tempo: f32) {
        self.tempo.set(tempo);
        self.starved = false;
        self.refresh_voice();
    }

    /// Vrai si des données ont manqué depuis [`Deck::begin_block`].
    pub fn was_starved(&self) -> bool {
        self.starved
    }

    /// Produit une trame et avance la tête de lecture.
    #[inline]
    pub fn next_frame(&mut self) -> [f32; 2] {
        let tempo = self.tempo.tick() as f64;
        let Some(track) = &self.track else { return self.decay_hold() };
        if !self.voice && self.fade <= 0.0 {
            return self.decay_hold();
        }

        let step = if self.touched || !self.playing {
            let s = self.scratch * self.scratch_coef;
            self.scratch -= s;
            s
        } else {
            self.bend *= self.bend_decay;
            (tempo + self.bend) * track.sample_rate() as f64 / self.out_sr
        };

        let mut out = [0.0f32; 2];
        if self.voice {
            // Données non décodées : silence, et la tête attend au lieu de sauter du contenu.
            let Some(f) = track.read(self.pos) else {
                self.starved = true;
                return self.decay_hold();
            };
            let g = 1.0 - self.fade;
            out = [f[0] * g, f[1] * g];
        }
        if self.fade > 0.0 {
            if self.fade_gain > 0.0
                && let Some(f) = track.read(self.fade_pos)
            {
                let g = self.fade_gain * self.fade;
                out[0] += f[0] * g;
                out[1] += f[1] * g;
            }
            self.fade_pos += step;
            self.fade = (self.fade - self.fade_step).max(0.0);
        }

        if self.voice {
            let end = track.total_frames();
            let prev = self.pos;
            self.pos = (self.pos + step).max(0.0);
            if let Some(l) = self.lp
                && l.active
                && prev < l.end
                && self.pos >= l.end
            {
                let to = l.start + (self.pos - l.end) % (l.end - l.start).max(1.0);
                self.jump(to);
            } else if let Some(end) = end
                && self.pos >= end as f64
            {
                self.pos = end as f64;
                self.set_playing(false);
            }
        }
        self.hold = out;
        out
    }

    #[inline]
    fn decay_hold(&mut self) -> [f32; 2] {
        self.hold = [self.hold[0] * 0.98, self.hold[1] * 0.98];
        self.hold
    }

    /// Position en temps musicaux depuis le premier temps de la grille. NaN sans grille.
    pub(crate) fn beat(&self) -> f64 {
        self.grid.map_or(f64::NAN, |g| g.beat_at(self.pos))
    }

    pub(crate) fn publish(&self, s: &DeckState, tempo: f32) {
        s.track_id.store(self.track.as_ref().map_or(0, |t| t.id()), Ordering::Relaxed);
        s.playing.store(self.playing, Ordering::Relaxed);
        s.previewing.store(self.previewing, Ordering::Relaxed);
        s.position.store(self.pos);
        s.cue.store(self.cue);
        let l = self.lp.unwrap_or(Loop { start: 0.0, end: 0.0, active: false });
        s.loop_start.store(l.start);
        s.loop_end.store(l.end);
        s.loop_active.store(l.active, Ordering::Relaxed);
        for (a, c) in s.hot_cues.iter().zip(self.hot_cues) {
            a.store(c.unwrap_or(-1.0));
        }
        s.bpm.store(self.grid.map_or(0.0, |g| g.bpm as f32 * tempo));
    }
}
