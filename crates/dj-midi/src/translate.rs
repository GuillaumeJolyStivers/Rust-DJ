//! Traduction des octets MIDI en commandes moteur. Sans E/S, donc entièrement testable.

use crate::mapping::{Action, Control, Encoding, Kind, Mapping};
use dj_core::{Controller, DeckCommand, DeckId, DeckParam, ParamId};

/// Durée d'un tour de vinyle à 33⅓ tr/min : relie l'angle du jog au temps d'audio.
const SECONDS_PER_TURN: f32 = 1.8;
/// Écart (fraction de la course) sous lequel un potard « accroche » la valeur courante.
const PICKUP: f32 = 0.03;

#[derive(Debug, Default, Clone, Copy)]
struct State {
    msb: u8,
    /// Dernière position brute, pour les jogs absolus.
    raw: Option<u8>,
    /// Dernière position physique convertie, et valeur écrite si elle a été acceptée.
    seen: Option<f32>,
    written: Option<f32>,
}

#[derive(Debug)]
pub struct Translator {
    controls: Vec<(Control, State)>,
    soft_takeover: bool,
}

impl Translator {
    pub fn new(m: &Mapping) -> Self {
        Self {
            controls: m.controls.iter().map(|c| (c.clone(), State::default())).collect(),
            soft_takeover: m.soft_takeover,
        }
    }

    /// Traite un message. Les messages inconnus, incomplets ou système sont ignorés.
    pub fn handle(&mut self, msg: &[u8], out: &mut Controller) {
        let &[status, number, value] = msg else { return };
        let (kind, value) = match status & 0xF0 {
            0x80 => (Kind::Note, 0),
            0x90 => (Kind::Note, value & 0x7F),
            0xB0 => (Kind::Cc, value & 0x7F),
            _ => return,
        };
        let channel = (status & 0x0F) + 1;
        // Quelques dizaines d'entrées : un parcours linéaire se compte en nanosecondes.
        for (c, st) in &mut self.controls {
            if c.kind != kind || c.channel != channel {
                continue;
            }
            let x = match c.lsb {
                None if c.number == number => value as f32 / 127.0,
                // 14 bits : le poids fort arrive d'abord ; on n'agit qu'à réception du faible.
                Some(_) if c.number == number => {
                    st.msb = value;
                    continue;
                }
                Some(l) if l == number => ((st.msb as u16) << 7 | value as u16) as f32 / 16_383.0,
                _ => continue,
            };
            apply(c, st, value, x, self.soft_takeover, out);
        }
    }
}

fn apply(c: &Control, st: &mut State, value: u8, x: f32, soft: bool, out: &mut Controller) {
    let deck: DeckId = c.deck.map_or(DeckId::A, Into::into);
    let arg = c.arg.unwrap_or(0.0);
    let pressed = value > 0;
    let on_deck = |p| ParamId::Deck(deck, p);

    let param = match c.action {
        Action::Volume => on_deck(DeckParam::Volume),
        Action::Trim => on_deck(DeckParam::Trim),
        Action::EqLow => on_deck(DeckParam::EqLow),
        Action::EqMid => on_deck(DeckParam::EqMid),
        Action::EqHigh => on_deck(DeckParam::EqHigh),
        Action::Filter => on_deck(DeckParam::Filter),
        Action::Tempo => on_deck(DeckParam::Tempo),
        Action::Crossfader => ParamId::Crossfader,
        Action::MasterGain => ParamId::MasterGain,
        Action::HeadphoneGain => ParamId::HeadphoneGain,
        Action::HeadphoneMix => ParamId::HeadphoneMix,
        _ => {
            let cmd = match c.action {
                // Actions sensibles au relâchement.
                Action::Cue if pressed => DeckCommand::CuePress,
                Action::Cue => DeckCommand::CueRelease,
                Action::JogTouch => DeckCommand::JogTouch(pressed),
                Action::Jog => match jog_ticks(c.encoding, value, st) {
                    0 => return,
                    n => {
                        let n = if c.invert { -n } else { n };
                        DeckCommand::JogMove(n as f32 / c.ticks_per_turn * SECONDS_PER_TURN)
                    }
                },
                _ if !pressed => return,
                Action::Play => DeckCommand::TogglePlay,
                Action::Sync => DeckCommand::Sync,
                Action::HotCue => DeckCommand::HotCue(arg as u8 - 1),
                Action::LoopIn => DeckCommand::LoopIn,
                Action::LoopOut => DeckCommand::LoopOut,
                Action::LoopToggle => DeckCommand::LoopToggle,
                Action::LoopBeats => DeckCommand::LoopBeats(arg),
                Action::LoopHalve => DeckCommand::LoopScale(0.5),
                Action::LoopDouble => DeckCommand::LoopScale(2.0),
                Action::BeatJump => DeckCommand::SeekBeats(arg),
                Action::Pfl => {
                    out.shared().params.toggle_pfl(deck);
                    return;
                }
                _ => return,
            };
            // File pleine : le moteur est arrêté, il n'y a rien d'utile à faire de ce bouton.
            let _ = out.send(deck, cmd);
            return;
        }
    };

    let x = if c.invert { 1.0 - x } else { x };
    let new = param.from_normalized(x);
    let current = out.shared().params.get(param);
    let previous = st.seen.replace(new);
    // Accepté si personne d'autre n'a bougé la valeur, si le potard en est proche, ou s'il vient
    // de la franchir.
    let range = param.from_normalized(1.0) - param.from_normalized(0.0);
    let ours = st.written == Some(current);
    let near = (new - current).abs() <= PICKUP * range;
    let crossed = previous.is_some_and(|p| (p - current) * (new - current) <= 0.0);
    if !soft || ours || near || crossed {
        out.set(param, new);
        st.written = Some(out.shared().params.get(param));
    }
}

fn jog_ticks(e: Encoding, value: u8, st: &mut State) -> i32 {
    let v = value as i32;
    match e {
        Encoding::TwosComplement if v >= 64 => v - 128,
        Encoding::TwosComplement => v,
        Encoding::Offset64 => v - 64,
        Encoding::Absolute => {
            // Plus court chemin modulo 128 : 127 -> 1 vaut +2, pas -126.
            let d = st.raw.replace(value).map_or(0, |p| v - p as i32);
            (d + 64).rem_euclid(128) - 64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dj_core::{Engine, EngineHandles, TrackBuffer};

    struct Rig {
        engine: Engine,
        h: EngineHandles,
        t: Translator,
    }
    impl Rig {
        fn new(toml: &str) -> Self {
            let (engine, mut h) = Engine::new(48_000, 1);
            let track = TrackBuffer::from_interleaved(1, 48_000, &vec![0.1; 2 * 480_000]);
            h.controllers[0].send(DeckId::A, DeckCommand::Load(track)).expect("file pleine");
            let m = Mapping::parse(&format!("name='t'\n{toml}")).expect("mapping");
            Self { engine, h, t: Translator::new(&m) }
        }
        fn midi(&mut self, msg: [u8; 3]) {
            self.t.handle(&msg, &mut self.h.controllers[0]);
        }
        fn run(&mut self, frames: usize) {
            self.engine.process(&mut vec![0.0; frames * 2], 2);
        }
        fn pos(&self) -> f64 {
            self.h.shared.deck(DeckId::A).position()
        }
    }

    #[test]
    fn buttons_act_on_press_only() {
        let mut r = Rig::new("[[control]]\nkind='note'\nchannel=2\nnumber=11\naction='play'\ndeck='A'");
        r.midi([0x90, 11, 127]);
        r.run(64);
        assert!(!r.h.shared.deck(DeckId::A).playing(), "mauvais canal");
        r.midi([0x91, 11, 127]);
        r.midi([0x91, 11, 0]);
        r.midi([0x81, 11, 64]);
        r.run(64);
        assert!(r.h.shared.deck(DeckId::A).playing());
    }

    #[test]
    fn fourteen_bit_and_soft_takeover() {
        let mut r = Rig::new(
            "[[control]]\nkind='cc'\nchannel=1\nnumber=19\nlsb=51\naction='volume'\ndeck='A'",
        );
        let id = ParamId::Deck(DeckId::A, DeckParam::Volume);
        let vol = |r: &Rig| r.h.shared.params.get(id);
        r.midi([0xB0, 19, 10]);
        r.midi([0xB0, 51, 0]);
        assert_eq!(vol(&r), 1.0, "loin de la valeur : ignoré");
        r.midi([0xB0, 19, 127]);
        r.midi([0xB0, 51, 100]);
        assert!(vol(&r) > 0.99 && vol(&r) < 1.0, "accroché, résolution 14 bits");
        r.midi([0xB0, 19, 64]);
        r.midi([0xB0, 51, 0]);
        assert!((vol(&r) - 0.5).abs() < 0.001);
        r.h.shared.params.set(id, 0.9); // l'UI bouge le fader
        r.midi([0xB0, 19, 60]);
        r.midi([0xB0, 51, 0]);
        assert_eq!(vol(&r), 0.9);
        r.midi([0xB0, 19, 120]);
        r.midi([0xB0, 51, 0]);
        assert!(vol(&r) > 0.92, "valeur franchie : reprise en main");
    }

    #[test]
    fn jog_encodings_agree() {
        for (enc, seq) in [
            ("twos-complement", vec![10u8, 10, 123]),
            ("offset64", vec![74, 74, 59]),
            ("absolute", vec![120, 2, 12, 7]),
        ] {
            let mut r = Rig::new(&format!(
                "[[control]]\nkind='cc'\nchannel=1\nnumber=34\naction='jog'\ndeck='A'\n\
                 encoding='{enc}'\nticks_per_turn=100"
            ));
            for v in seq {
                r.midi([0xB0, 34, v]);
            }
            r.run(9600);
            // 15 pas sur 100 par tour de 1,8 s.
            assert!((r.pos() - 0.15 * 1.8 * 48_000.0).abs() < 3.0, "{enc} : {}", r.pos());
        }
    }

    #[test]
    fn garbage_is_ignored() {
        let mut r = Rig::new("");
        for m in [&[][..], &[0xF8], &[0x90], &[0xF0, 1, 2, 3, 0xF7], &[0xE0, 0, 64]] {
            r.t.handle(m, &mut r.h.controllers[0]);
        }
    }
}
