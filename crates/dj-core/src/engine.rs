//! Moteur de mixage. [`Engine`] appartient au thread audio ; tout le reste passe par
//! [`EngineHandles`].

use crate::analysis::BeatGrid;
use crate::command::{Command, DeckCommand};
use crate::deck::Deck;
use crate::dsp::{DelayLine, KnobFilter, Smoothed, ThreeBandEq, crossfade_gains, db_to_gain, eq_knob_to_gain,
    soft_clip};
use crate::params::{DeckId, DeckParam, OutputMode, ParamId};
use crate::shared::Shared;
use crate::track::TrackBuffer;
use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const COMMAND_QUEUE: usize = 256;
const GARBAGE_QUEUE: usize = 32;
/// Environ 0,7 s à 48 kHz : largement plus que la période de l'analyseur.
const TAP_QUEUE: usize = 1 << 15;
/// Plafond de commandes par source et par callback : borne le temps de calcul. Le surplus est
/// traité au callback suivant, soit quelques millisecondes plus tard.
const MAX_COMMANDS_PER_BLOCK: usize = 32;
const GAIN_TAU_S: f32 = 0.005;

/// La file est pleine : le moteur ne tourne pas. La commande n'a pas été envoyée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueFull;

impl std::fmt::Display for QueueFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("file de commandes pleine : le moteur audio est arrêté")
    }
}
impl std::error::Error for QueueFull {}

/// Une source de commandes (UI, MIDI…). Chacune possède sa propre file SPSC : plusieurs threads
/// peuvent ainsi piloter le moteur sans aucun verrou entre eux.
#[derive(Debug)]
pub struct Controller {
    tx: Producer<Command>,
    shared: Arc<Shared>,
}

impl Controller {
    pub fn send(&mut self, deck: DeckId, kind: DeckCommand) -> Result<(), QueueFull> {
        self.tx
            .push(Command { deck, kind })
            .map_err(|PushError::Full(_)| QueueFull)
    }
    pub fn set(&self, id: ParamId, v: f32) {
        self.shared.params.set(id, v);
    }
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }
}

/// Reçoit les pistes dont le moteur n'a plus besoin, pour les libérer hors du thread audio.
#[derive(Debug)]
pub struct Reclaimer {
    rx: Consumer<Arc<TrackBuffer>>,
}

impl Reclaimer {
    /// À appeler régulièrement depuis un thread normal. Renvoie le nombre de pistes rendues.
    pub fn collect(&mut self) -> usize {
        std::iter::from_fn(|| self.rx.pop().ok()).count()
    }
}

/// Copie mono du mix pour un analyseur, avant le gain master : elle ne dépend pas du volume de
/// sortie. File SPSC : si le lecteur prend du retard, le moteur jette des trames sans attendre.
#[derive(Debug)]
pub struct MasterTap {
    rx: Consumer<f32>,
    start: u64,
}

impl MasterTap {
    /// Numéro, côté moteur, de la première trame copiée.
    pub fn start(&self) -> u64 {
        self.start
    }

    /// Vide la file dans `out` et renvoie le nombre d'échantillons ajoutés.
    pub fn read_into(&mut self, out: &mut Vec<f32>) -> usize {
        let before = out.len();
        out.extend(std::iter::from_fn(|| self.rx.pop().ok()));
        out.len() - before
    }
}

#[derive(Debug)]
pub struct EngineHandles {
    pub controllers: Vec<Controller>,
    pub reclaimer: Reclaimer,
    pub shared: Arc<Shared>,
}

#[derive(Debug)]
struct Channel {
    deck: Deck,
    eq: ThreeBandEq,
    filter: KnobFilter,
    trim: Smoothed,
    /// Fader de voie × crossfader.
    level: Smoothed,
    pfl: Smoothed,
    peak: [f32; 2],
    vu: [f32; 2],
}

impl Channel {
    fn new(sr: f32) -> Self {
        Self {
            deck: Deck::new(sr),
            eq: ThreeBandEq::new(sr),
            filter: KnobFilter::new(sr),
            trim: Smoothed::new(1.0, GAIN_TAU_S, sr),
            level: Smoothed::new(0.0, GAIN_TAU_S, sr),
            pfl: Smoothed::new(0.0, GAIN_TAU_S, sr),
            peak: [0.0; 2],
            vu: [0.0; 2],
        }
    }
}

/// Le moteur. Possédé par le thread audio, jamais partagé.
///
/// Chaîne par deck : lecture → trim → EQ 3 bandes → filtre → (départ casque) → fader ×
/// crossfader → somme → retard de salle → gain master → protection de sortie.
#[derive(Debug)]
pub struct Engine {
    sample_rate: f32,
    inputs: Vec<Consumer<Command>>,
    garbage: Producer<Arc<TrackBuffer>>,
    tap: Option<Producer<f32>>,
    shared: Arc<Shared>,
    ch: [Channel; 2],
    master: Smoothed,
    phones: Smoothed,
    phones_mix: Smoothed,
    master_vu: [f32; 2],
    delay: DelayLine,
    /// Trames calculées depuis la création, prédécesseurs compris.
    rendered: u64,
    /// À comparer à [`Shared::owner`].
    id: u64,
}

impl Engine {
    /// Seul endroit où le moteur alloue. `sources` : nombre de contrôleurs indépendants.
    pub fn new(sample_rate: u32, sources: usize) -> (Self, EngineHandles) {
        Self::build(sample_rate, sources, Arc::default())
    }

    /// Remplace un moteur perdu (pilote figé, panique) en gardant son état publié : réglages,
    /// positions, cues, boucles. `tracks` : les pistes et grilles que l'application détient encore.
    ///
    /// L'ancien moteur, s'il tourne toujours quelque part, ne produit plus que du silence. Ses
    /// contrôleurs et son [`MasterTap`] ne servent plus à rien : utiliser les nouveaux.
    pub fn succeed(
        shared: &Arc<Shared>,
        sources: usize,
        tracks: [Option<(Arc<TrackBuffer>, Option<BeatGrid>)>; 2],
    ) -> (Self, EngineHandles) {
        let (mut e, handles) = Self::build(shared.sample_rate(), sources, Arc::clone(shared));
        // Les trames restent numérotées sans retour en arrière : l'analyse s'y repère.
        e.rendered = shared.beats().map_or(0, |(n, _)| n);
        for ((id, c), t) in DeckId::ALL.into_iter().zip(&mut e.ch).zip(tracks) {
            if let Some((track, grid)) = t {
                let tempo = shared.params.deck(id, DeckParam::Tempo);
                c.deck.resume(track, grid, shared.deck(id), tempo);
            }
        }
        (e, handles)
    }

    fn build(sample_rate: u32, sources: usize, shared: Arc<Shared>) -> (Self, EngineHandles) {
        let sr = sample_rate.max(1) as f32;
        shared.sample_rate.store(sr as u32, Ordering::Relaxed);
        let id = shared.owner.fetch_add(1, Ordering::AcqRel) + 1;
        let (garbage, garbage_rx) = RingBuffer::new(GARBAGE_QUEUE);
        let (controllers, inputs) = (0..sources)
            .map(|_| {
                let (tx, rx) = RingBuffer::new(COMMAND_QUEUE);
                (Controller { tx, shared: Arc::clone(&shared) }, rx)
            })
            .unzip();
        let engine = Self {
            sample_rate: sr,
            inputs,
            garbage,
            tap: None,
            shared: Arc::clone(&shared),
            ch: [Channel::new(sr), Channel::new(sr)],
            master: Smoothed::new(0.0, GAIN_TAU_S, sr),
            phones: Smoothed::new(0.0, GAIN_TAU_S, sr),
            phones_mix: Smoothed::new(0.0, GAIN_TAU_S, sr),
            master_vu: [0.0; 2],
            delay: DelayLine::new(sr),
            rendered: 0,
            id,
        };
        let handles =
            EngineHandles { controllers, reclaimer: Reclaimer { rx: garbage_rx }, shared };
        (engine, handles)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate as u32
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Branche un analyseur sur le mix. Alloue : à appeler hors callback, avant l'ouverture de la
    /// sortie. Remplace l'analyseur précédent.
    pub fn attach_tap(&mut self) -> MasterTap {
        let (tx, rx) = RingBuffer::new(TAP_QUEUE);
        self.tap = Some(tx);
        MasterTap { rx, start: self.rendered }
    }

    /// Change le taux de sortie en conservant pistes et positions. À appeler hors callback,
    /// quand on change de périphérique.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1) as f32;
        self.sample_rate = sr;
        self.shared.sample_rate.store(sr as u32, Ordering::Relaxed);
        for c in &mut self.ch {
            c.deck.set_sample_rate(sr);
            c.eq = ThreeBandEq::new(sr);
            c.filter = KnobFilter::new(sr);
            c.trim = Smoothed::new(1.0, GAIN_TAU_S, sr);
            c.level = Smoothed::new(0.0, GAIN_TAU_S, sr);
            c.pfl = Smoothed::new(0.0, GAIN_TAU_S, sr);
        }
        self.delay = DelayLine::new(sr);
        self.master = Smoothed::new(0.0, GAIN_TAU_S, sr);
        self.phones = Smoothed::new(0.0, GAIN_TAU_S, sr);
        self.phones_mix = Smoothed::new(0.0, GAIN_TAU_S, sr);
    }

    /// Date la prochaine trame calculée : `at` est l'heure du callback, `latency` le temps qu'elle
    /// mettra à sortir de la carte son. THREAD AUDIO.
    pub fn mark_playback(&self, at: Instant, latency: Duration) {
        if self.replaced() {
            return;
        }
        self.shared.clock.publish(self.rendered, at, latency);
    }

    fn replaced(&self) -> bool {
        self.shared.owner.load(Ordering::Acquire) != self.id
    }

    fn drain_commands(&mut self) {
        for i in 0..self.inputs.len() {
            for _ in 0..MAX_COMMANDS_PER_BLOCK {
                // Un chargement rend une ancienne piste : sans place pour elle, on laisse la
                // commande en file plutôt que de libérer de la mémoire ici.
                let blocked = matches!(
                    self.inputs[i].peek(),
                    Ok(Command { kind: DeckCommand::Load(_), .. })
                ) && self.garbage.is_full();
                if blocked {
                    break;
                }
                let Ok(cmd) = self.inputs[i].pop() else { break };
                self.apply(cmd);
            }
        }
    }

    fn apply(&mut self, Command { deck: id, kind }: Command) {
        let [a, b] = &mut self.ch;
        let (deck, other) = match id {
            DeckId::A => (&mut a.deck, &b.deck),
            DeckId::B => (&mut b.deck, &a.deck),
        };
        match kind {
            DeckCommand::Load(t) => {
                if let Some(old) = deck.load(t)
                    && let Err(PushError::Full(old)) = self.garbage.push(old)
                {
                    // Impossible (place vérifiée, producteur unique). Par sûreté : fuir la
                    // mémoire vaut mieux que la libérer sur le thread audio.
                    std::mem::forget(old);
                }
            }
            DeckCommand::SetBeatGrid { track_id, grid } => deck.set_grid(track_id, grid),
            DeckCommand::TogglePlay => {
                // Pendant une pré-écoute CUE, PLAY verrouille la lecture au lieu de l'arrêter.
                let on = !deck.playing() || deck.previewing();
                deck.set_playing(on);
            }
            DeckCommand::Play => deck.set_playing(true),
            DeckCommand::Pause => deck.set_playing(false),
            DeckCommand::CuePress => deck.cue_press(),
            DeckCommand::CueRelease => deck.cue_release(),
            DeckCommand::Seek(p) => deck.seek(p),
            DeckCommand::SeekBeats(n) => deck.seek_beats(n),
            DeckCommand::HotCue(i) => deck.hot_cue(i),
            DeckCommand::SetHotCue(i, p) => deck.set_hot_cue(i, p),
            DeckCommand::LoopIn => deck.loop_in(),
            DeckCommand::LoopOut => deck.loop_out(),
            DeckCommand::LoopToggle => deck.loop_toggle(),
            DeckCommand::LoopBeats(n) => deck.loop_beats(n),
            DeckCommand::LoopScale(k) => deck.loop_scale(k),
            DeckCommand::Sync => {
                let p = &self.shared.params;
                let master_tempo = p.deck(id.other(), DeckParam::Tempo) as f64;
                if let Some(t) = deck.sync_tempo(other, master_tempo) {
                    p.set(ParamId::Deck(id, DeckParam::Tempo), t as f32);
                    deck.sync_to(other, master_tempo, t);
                }
            }
            DeckCommand::JogTouch(on) => deck.jog_touch(on),
            DeckCommand::JogMove(s) => deck.jog_move(s),
        }
    }

    /// Remplit `out` (entrelacé, `channels` canaux). Point d'entrée du callback audio.
    ///
    /// Accepte n'importe quelle taille de buffer, y compris variable d'un appel à l'autre (cas de
    /// WASAPI et PipeWire).
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        if channels == 0 || out.is_empty() {
            return;
        }
        if self.replaced() {
            out.fill(0.0);
            return;
        }
        self.drain_commands();

        // Les cibles sont lues une fois par callback, puis lissées à chaque trame.
        let p = &self.shared.params;
        let xf = crossfade_gains(p.get(ParamId::Crossfader), p.curve());
        for (i, id) in DeckId::ALL.into_iter().enumerate() {
            let c = &mut self.ch[i];
            c.deck.begin_block(p.deck(id, DeckParam::Tempo));
            c.trim.set(db_to_gain(p.deck(id, DeckParam::Trim)));
            c.eq.set_gains([
                eq_knob_to_gain(p.deck(id, DeckParam::EqLow)),
                eq_knob_to_gain(p.deck(id, DeckParam::EqMid)),
                eq_knob_to_gain(p.deck(id, DeckParam::EqHigh)),
            ]);
            c.filter.set(p.deck(id, DeckParam::Filter));
            // Loi quadratique : course du fader plus naturelle à l'oreille.
            c.level.set(p.deck(id, DeckParam::Volume).powi(2) * xf[i]);
            c.pfl.set(if p.pfl(id) { 1.0 } else { 0.0 });
            c.peak = [0.0; 2];
        }
        self.master.set(p.get(ParamId::MasterGain));
        self.phones.set(p.get(ParamId::HeadphoneGain));
        self.phones_mix.set(p.get(ParamId::HeadphoneMix));
        let mode = match p.output_mode() {
            OutputMode::MasterAndCue if channels < 4 => OutputMode::Stereo,
            OutputMode::SplitCue if channels < 2 => OutputMode::Stereo,
            m => m,
        };

        self.delay.set(p.master_delay());

        let mut master_peak = [0.0f32; 2];
        for frame in out.chunks_mut(channels) {
            let mut mix = [0.0f32; 2];
            let mut cue = [0.0f32; 2];
            for c in &mut self.ch {
                let trim = c.trim.tick();
                let x = c.deck.next_frame().map(|s| s * trim);
                let x = c.filter.process(c.eq.process(x));
                let (level, pfl) = (c.level.tick(), c.pfl.tick());
                for k in 0..2 {
                    c.peak[k] = c.peak[k].max(x[k].abs());
                    mix[k] += x[k] * level;
                    cue[k] += x[k] * pfl;
                }
            }
            if let Some(tap) = &mut self.tap {
                // File pleine : la trame est perdue pour les visuels, jamais pour le son.
                let _ = tap.push((mix[0] + mix[1]) * 0.5);
            }
            let g = self.master.tick();
            // Avant le gain : baisser le volume agit tout de suite. Le casque reste en direct.
            let m = self.delay.tick(mix).map(|s| soft_clip(s * g));
            for k in 0..2 {
                master_peak[k] = master_peak[k].max(m[k].abs());
            }
            let (hg, hm) = (self.phones.tick(), self.phones_mix.tick());
            let h: [f32; 2] =
                std::array::from_fn(|k| soft_clip((cue[k] * (1.0 - hm) + mix[k] * hm) * hg));

            frame.fill(0.0);
            match (mode, frame) {
                (OutputMode::SplitCue, [l, r, ..]) => {
                    *l = (m[0] + m[1]) * 0.5;
                    *r = (h[0] + h[1]) * 0.5;
                }
                (OutputMode::MasterAndCue, [l, r, hl, hr, ..]) => {
                    (*l, *r, *hl, *hr) = (m[0], m[1], h[0], h[1]);
                }
                (_, [l, r, ..]) => (*l, *r) = (m[0], m[1]),
                (_, [mono]) => *mono = (m[0] + m[1]) * 0.5,
                _ => {}
            }
        }
        self.publish(out.len() / channels, master_peak);
    }

    fn publish(&mut self, frames: usize, master_peak: [f32; 2]) {
        // Montée instantanée, retombée de 20 dB en 300 ms, indépendante de la taille de buffer.
        let decay = 10f32.powf(-(frames as f32) / (0.3 * self.sample_rate));
        let follow = |vu: &mut [f32; 2], peak: [f32; 2]| {
            for k in 0..2 {
                vu[k] = peak[k].max(vu[k] * decay);
            }
        };
        self.rendered += frames as u64;
        let beats = self.ch.each_ref().map(|c| c.deck.beat().to_bits());
        self.shared.beats.store([self.rendered, beats[0], beats[1]]);
        self.shared.delay.store(self.delay.frames() as f32 / self.sample_rate);

        let mut starved = false;
        for (i, id) in DeckId::ALL.into_iter().enumerate() {
            let c = &mut self.ch[i];
            follow(&mut c.vu, c.peak);
            let s = &self.shared.decks[i];
            c.deck.publish(s, self.shared.params.deck(id, DeckParam::Tempo));
            for k in 0..2 {
                s.vu[k].store(c.vu[k]);
            }
            starved |= c.deck.was_starved();
        }
        follow(&mut self.master_vu, master_peak);
        for k in 0..2 {
            self.shared.master_vu[k].store(self.master_vu[k]);
        }
        if starved {
            self.shared.starved.fetch_add(1, Ordering::Relaxed);
        }
    }
}
