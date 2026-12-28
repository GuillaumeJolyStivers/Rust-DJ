//! Panneau d'un deck.

use crate::app::Sender;
use crate::waveform_view;
use crate::widgets::{self, DIM, GREEN, RED, TEXT, YELLOW};
use dj_core::params::TEMPO_FADER_RANGE;
use dj_core::{
    BeatGrid, DeckCommand, DeckId, DeckParam, DeckState, HOT_CUES, ParamId, TrackBuffer, Waveform,
};
use eframe::egui::{self, Color32, RichText, Ui, vec2};
use std::sync::Arc;

/// Ce que l'UI sait d'un deck en plus de l'état publié par le moteur.
pub struct DeckView {
    pub id: DeckId,
    pub color: Color32,
    pub track: Option<Arc<TrackBuffer>>,
    pub title: String,
    pub artist: String,
    pub grid: Option<BeatGrid>,
    pub waveform: Option<Arc<Waveform>>,
    /// Position affichée, lissée entre deux callbacks audio.
    pub playhead: f64,
    /// Hot cues déjà enregistrés en base.
    pub saved_cues: [Option<f64>; HOT_CUES],
    pub scratching: bool,
    pub cue_mouse: bool,
    pub cue_key: bool,
}

impl DeckView {
    pub fn new(id: DeckId, color: Color32) -> Self {
        Self {
            id,
            color,
            track: None,
            title: String::new(),
            artist: String::new(),
            grid: None,
            waveform: None,
            playhead: 0.0,
            saved_cues: [None; HOT_CUES],
            scratching: false,
            cue_mouse: false,
            cue_key: false,
        }
    }

    pub fn name(&self) -> &'static str {
        match self.id {
            DeckId::A => "A",
            DeckId::B => "B",
        }
    }

    /// Le moteur publie sa position toutes les ~10 ms, l'écran s'affiche toutes les ~16 ms : lue
    /// telle quelle, l'onde avancerait par saccades. On extrapole au tempo courant et on corrige
    /// l'écart en douceur.
    pub fn advance_playhead(&mut self, st: &DeckState, tempo: f32, dt: f32) {
        let real = st.position();
        let sr = self.track.as_ref().map_or(44_100.0, |t| t.sample_rate() as f64);
        if !st.playing() || self.scratching {
            self.playhead = real;
            return;
        }
        let guess = self.playhead + dt as f64 * tempo as f64 * sr;
        let err = real - guess;
        self.playhead = if err.abs() > 0.05 * sr { real } else { guess + err * 0.15 };
    }

    pub fn ui(&mut self, ui: &mut Ui, st: &DeckState, out: &mut Sender) {
        let id = self.id;
        let sr = self.track.as_ref().map_or(44_100.0, |t| t.sample_rate() as f64);
        let has_grid = self.grid.is_some();

        ui.horizontal(|ui| {
            ui.label(RichText::new(self.name()).size(26.0).strong().color(self.color));
            // Zone droite d'abord : un titre long est tronqué au lieu de pousser le BPM dehors.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let bpm = if st.bpm() > 0.0 { format!("{:.2}", st.bpm()) } else { "--".into() };
                ui.label(RichText::new(bpm).size(24.0).monospace().color(TEXT));
                ui.label(RichText::new("BPM").size(11.0).color(DIM));
                ui.vertical(|ui| {
                    let title = if self.track.is_some() { &self.title } else { "Deck vide" };
                    ui.add(egui::Label::new(RichText::new(title).strong().color(TEXT)).truncate());
                    ui.add(egui::Label::new(RichText::new(&self.artist).color(DIM)).truncate());
                });
            });
        });

        if let Some(f) = waveform_view::overview(ui, self, st, 44.0) {
            out.send(id, DeckCommand::Seek(f));
        }
        ui.horizontal(|ui| {
            let total = self.track.as_ref().map_or(0.0, |t| t.display_frames() as f64);
            let mono = |s: String| RichText::new(s).monospace().color(DIM);
            ui.label(mono(clock(self.playhead / sr)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(mono(format!("-{}", clock((total - self.playhead).max(0.0) / sr))));
            });
        });

        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(ui.available_width() - 52.0);
                self.transport(ui, st, out, has_grid);
            });
            ui.vertical_centered(|ui| {
                let p = ParamId::Deck(id, DeckParam::Tempo);
                let mut v = out.get(p);
                let r = 1.0 - TEMPO_FADER_RANGE..=1.0 + TEMPO_FADER_RANGE;
                // Un SYNC peut dépasser la course du fader : ne réécrire que sur action.
                if widgets::fader(ui, "Tempo", &mut v, r, 1.0, vec2(34.0, 118.0)).changed() {
                    out.set(p, v);
                }
                let pct = (out.get(p) - 1.0) * 100.0;
                ui.label(RichText::new(format!("{pct:+.1}%")).small().color(DIM));
            });
        });
    }

    fn transport(&mut self, ui: &mut Ui, st: &DeckState, out: &mut Sender, has_grid: bool) {
        let id = self.id;
        ui.add_enabled_ui(self.track.is_some(), |ui| {
            ui.horizontal(|ui| {
                let big = vec2(72.0, 38.0);
                let cue = widgets::toggle(ui, "CUE", !st.playing(), YELLOW, big);
                // Doit réagir à l'appui et au relâchement, pas au clic complet.
                let held = cue.is_pointer_button_down_on();
                if held != self.cue_mouse {
                    self.cue_mouse = held;
                    let c = if held { DeckCommand::CuePress } else { DeckCommand::CueRelease };
                    out.send(id, c);
                }
                if widgets::toggle(ui, "PLAY", st.playing(), GREEN, big).clicked() {
                    out.send(id, DeckCommand::TogglePlay);
                }
                ui.add_enabled_ui(has_grid, |ui| {
                    let r = widgets::toggle(ui, "SYNC", false, self.color, big);
                    if r.on_hover_text("Cale tempo et phase sur l'autre deck, une fois").clicked() {
                        out.send(id, DeckCommand::Sync);
                    }
                });
            });
            ui.horizontal(|ui| {
                for i in 0..HOT_CUES {
                    let set = st.hot_cue(i).is_some();
                    let r = widgets::toggle(ui, &format!("{}", i + 1), set, RED, vec2(28.0, 26.0));
                    if r.secondary_clicked() {
                        out.send(id, DeckCommand::SetHotCue(i as u8, None));
                    }
                    let r = r.on_hover_text("Clic : poser ou rappeler. Clic droit : effacer.");
                    if r.clicked() {
                        out.send(id, DeckCommand::HotCue(i as u8));
                    }
                }
            });
            ui.horizontal(|ui| {
                let s = vec2(36.0, 24.0);
                for (t, c) in [("IN", DeckCommand::LoopIn), ("OUT", DeckCommand::LoopOut)] {
                    if widgets::toggle(ui, t, false, GREEN, s).clicked() {
                        out.send(id, c);
                    }
                }
                if widgets::toggle(ui, "LOOP", st.loop_active(), GREEN, vec2(48.0, 24.0)).clicked() {
                    out.send(id, DeckCommand::LoopToggle);
                }
                for (t, k) in [("½", 0.5), ("×2", 2.0)] {
                    if widgets::toggle(ui, t, false, GREEN, vec2(28.0, 24.0)).clicked() {
                        out.send(id, DeckCommand::LoopScale(k));
                    }
                }
                ui.add_enabled_ui(has_grid, |ui| {
                    for n in [1.0, 4.0, 8.0] {
                        let r = widgets::toggle(ui, &format!("{n}"), false, GREEN, vec2(24.0, 24.0));
                        if r.on_hover_text(format!("Boucle de {n} temps")).clicked() {
                            out.send(id, DeckCommand::LoopBeats(n));
                        }
                    }
                });
            });
        });
    }
}

pub fn clock(s: f64) -> String {
    let t = (s.max(0.0) * 10.0) as u64;
    format!("{:02}:{:02}.{}", t / 600, t / 10 % 60, t % 10)
}
