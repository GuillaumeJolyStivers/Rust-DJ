//! Table de mixage centrale.

use crate::app::Sender;
use crate::deck_view::DeckView;
use crate::widgets::{self, DIM, YELLOW};
use dj_core::{DeckId, DeckParam, ParamId, Shared};
use eframe::egui::{RichText, Ui, vec2};

pub fn show(ui: &mut Ui, decks: &[&DeckView; 2], shared: &Shared, out: &mut Sender) {
    ui.horizontal_top(|ui| {
        channel(ui, decks[0], shared, out);
        ui.vertical(|ui| {
            ui.set_width(64.0);
            ui.vertical_centered(|ui| {
                param_knob(ui, out, "Master", ParamId::MasterGain);
                widgets::vu(ui, shared.master_vu(), vec2(18.0, 96.0));
                param_knob(ui, out, "Casque", ParamId::HeadphoneGain);
                param_knob(ui, out, "Cue/Mix", ParamId::HeadphoneMix);
            });
        });
        channel(ui, decks[1], shared, out);
    });
    ui.vertical_centered(|ui| {
        let mut x = out.get(ParamId::Crossfader);
        let w = ui.available_width().min(260.0);
        if widgets::fader(ui, "Crossfader", &mut x, -1.0..=1.0, 0.0, vec2(w, 30.0)).changed() {
            out.set(ParamId::Crossfader, x);
        }
    });
}

fn channel(ui: &mut Ui, d: &DeckView, shared: &Shared, out: &mut Sender) {
    let id = d.id;
    let knobs = |ui: &mut Ui, out: &mut Sender| {
        ui.vertical(|ui| {
            for (l, p) in [
                ("Gain", DeckParam::Trim),
                ("Aigu", DeckParam::EqHigh),
                ("Médium", DeckParam::EqMid),
                ("Grave", DeckParam::EqLow),
                ("Filtre", DeckParam::Filter),
            ] {
                colored_knob(ui, out, l, ParamId::Deck(id, p), d.color);
            }
        });
    };
    let strip = |ui: &mut Ui, out: &mut Sender| {
        ui.vertical(|ui| {
            ui.set_width(56.0);
            let on = shared.params.pfl(id);
            let r = widgets::toggle(ui, "PFL", on, YELLOW, vec2(52.0, 24.0));
            if r.on_hover_text("Pré-écoute au casque").clicked() {
                shared.params.set_pfl(id, !on);
            }
            ui.horizontal(|ui| {
                let p = ParamId::Deck(id, DeckParam::Volume);
                let mut v = out.get(p);
                if widgets::fader(ui, "Volume", &mut v, 0.0..=1.0, 1.0, vec2(30.0, 210.0)).changed() {
                    out.set(p, v);
                }
                widgets::vu(ui, shared.deck(id).vu(), vec2(14.0, 210.0));
            });
            ui.label(RichText::new(format!("Deck {}", d.name())).small().color(DIM));
        });
    };
    // Voies en miroir : les faders encadrent le centre, comme sur une table de mixage.
    if id == DeckId::A {
        knobs(ui, out);
        strip(ui, out);
    } else {
        strip(ui, out);
        knobs(ui, out);
    }
}

fn param_knob(ui: &mut Ui, out: &mut Sender, label: &str, id: ParamId) {
    colored_knob(ui, out, label, id, widgets::TEXT);
}

fn colored_knob(
    ui: &mut Ui,
    out: &mut Sender,
    label: &str,
    id: ParamId,
    color: eframe::egui::Color32,
) {
    let mut v = out.get(id);
    let (lo, hi) = id.range();
    if widgets::knob(ui, label, &mut v, lo..=hi, id.default_value(), color).changed() {
        out.set(id, v);
    }
}
