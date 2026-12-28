//! Retour lumineux : compare l'état du moteur au dernier envoyé et n'émet que les différences.

use crate::mapping::{Kind, Led, LedState, Mapping};
use dj_core::{DeckId, Shared};

#[derive(Debug)]
pub struct LedFeedback {
    leds: Vec<(Led, Option<u8>)>,
}

impl LedFeedback {
    pub fn new(m: &Mapping) -> Self {
        Self { leds: m.leds.iter().map(|l| (l.clone(), None)).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.leds.is_empty()
    }

    pub fn update(&mut self, shared: &Shared, mut send: impl FnMut([u8; 3])) {
        for (l, last) in &mut self.leds {
            let id: DeckId = l.deck.into();
            let d = shared.deck(id);
            let on = match l.state {
                LedState::Playing => d.playing(),
                LedState::Loaded => d.track_id() != 0,
                LedState::Pfl => shared.params.pfl(id),
                LedState::Loop => d.loop_active(),
                LedState::HotCue => {
                    let slot = l.arg.unwrap_or(1).saturating_sub(1) as usize;
                    d.track_id() != 0 && d.hot_cue(slot).is_some()
                }
                LedState::Vu => {
                    let [a, b] = d.vu();
                    emit(l, last, (a.max(b).clamp(0.0, 1.0) * 127.0) as u8, &mut send);
                    continue;
                }
            };
            let v = if on { l.on } else { l.off };
            emit(l, last, v, &mut send);
        }
    }

    /// Éteint tout, à la déconnexion.
    pub fn clear(&mut self, mut send: impl FnMut([u8; 3])) {
        for (l, last) in &mut self.leds {
            let off = if l.state == LedState::Vu { 0 } else { l.off };
            emit(l, last, off, &mut send);
        }
    }
}

fn emit(l: &Led, last: &mut Option<u8>, v: u8, send: &mut impl FnMut([u8; 3])) {
    if last.replace(v) != Some(v) {
        let status = match l.kind {
            Kind::Note => 0x90,
            Kind::Cc => 0xB0,
        };
        send([status | (l.channel - 1), l.number, v]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_only_changes() {
        let m = Mapping::parse(
            "name='t'\n[[led]]\nstate='pfl'\ndeck='B'\nkind='note'\nchannel=2\nnumber=84",
        )
        .expect("mapping");
        let s = Shared::default();
        let mut l = LedFeedback::new(&m);
        let mut step = |s: &Shared| {
            let mut v = vec![];
            l.update(s, |m| v.push(m));
            v
        };
        assert_eq!(step(&s), [[0x91, 84, 0]], "état initial");
        assert!(step(&s).is_empty());
        s.params.set_pfl(DeckId::B, true);
        assert_eq!(step(&s), [[0x91, 84, 127]]);
        assert!(step(&s).is_empty());
    }
}
