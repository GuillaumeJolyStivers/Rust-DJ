//! Affichage des formes d'onde. Une colonne par pixel, regroupées dans un seul maillage.

use crate::deck_view::DeckView;
use crate::widgets::{BG, DIM, GREEN, RED, TEXT, YELLOW};
use dj_core::{DeckState, HOT_CUES};
use eframe::egui::{self, Color32, Mesh, Painter, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

/// Contenu à dessiner : une fenêtre `[left, left + width × fpp)` de la piste.
struct Window {
    rect: Rect,
    left: f64,
    /// Trames par point logique.
    fpp: f64,
}

impl Window {
    fn x(&self, frame: f64) -> f32 {
        self.rect.left() + ((frame - self.left) / self.fpp) as f32
    }
    fn visible(&self, frame: f64) -> Option<f32> {
        let x = self.x(frame);
        self.rect.x_range().contains(x).then_some(x)
    }

    fn wave(&self, p: &Painter, v: &DeckView) {
        let Some(w) = &v.waveform else { return };
        let mut mesh = Mesh::default();
        let mid = self.rect.center().y;
        let half = self.rect.height() * 0.48;
        // Colonnes ancrées sur la piste et non sur l'écran : pas de scintillement au défilement.
        let first = (self.left / self.fpp).floor() as i64;
        for k in first..=first + self.rect.width().ceil() as i64 {
            let start = k as f64 * self.fpp;
            let Some(b) = w.column(start, start + self.fpp) else { continue };
            let x = self.x(start);
            let mut bar = |up: f32, down: f32, c: Color32| {
                mesh.add_colored_rect(
                    Rect::from_min_max(
                        pos2(x, mid - up * half),
                        pos2(x + 1.0, mid + down * half + 0.5),
                    ),
                    c,
                );
            };
            bar(b.max as f32 / 127.0, -(b.min as f32) / 127.0, v.color.gamma_multiply(0.55));
            let r = b.rms as f32 / 255.0;
            bar(r, r, v.color);
        }
        p.add(mesh);
    }

    fn markers(&self, p: &Painter, st: &DeckState) {
        let y = self.rect.y_range();
        if let Some((s, e)) = st.loop_range() {
            let c = if st.loop_active() { GREEN } else { DIM };
            let r = Rect::from_x_y_ranges(self.x(s)..=self.x(e), y).intersect(self.rect);
            if r.is_positive() {
                p.rect_filled(r, 0.0, c.gamma_multiply(0.2));
            }
        }
        if let Some(x) = self.visible(st.cue()) {
            p.vline(x, y, Stroke::new(1.5, YELLOW));
        }
        for i in 0..HOT_CUES {
            if let Some(x) = st.hot_cue(i).and_then(|f| self.visible(f)) {
                p.vline(x, y, Stroke::new(1.5, RED));
                let tag = Rect::from_min_size(pos2(x, self.rect.top()), vec2(12.0, 13.0));
                p.rect_filled(tag, 0.0, RED);
                p.text(
                    tag.center(),
                    egui::Align2::CENTER_CENTER,
                    i + 1,
                    egui::FontId::proportional(11.0),
                    BG,
                );
            }
        }
    }
}

fn message(p: &Painter, rect: Rect, text: &str) {
    p.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(13.0), DIM);
}

/// Vue défilante, tête de lecture au centre. `seconds` : durée visible.
pub fn zoomed(ui: &mut Ui, v: &DeckView, st: &DeckState, seconds: f64, height: f32) -> Response {
    let size = vec2(ui.available_width(), height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::drag());
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, 2.0, BG);
    let Some(track) = &v.track else {
        message(&p, rect, "Aucune piste. Choisissez-en une dans la bibliothèque.");
        return resp;
    };
    let fpp = seconds * track.sample_rate() as f64 / rect.width() as f64;
    let win = Window { rect, left: v.playhead - rect.width() as f64 / 2.0 * fpp, fpp };
    win.wave(&p, v);
    if v.waveform.is_none() {
        message(&p, rect, "Analyse en cours…");
    }
    if let Some(g) = v.grid {
        let per = g.frames_per_beat();
        // Dézoomé, une ligne par mesure suffit : au-delà, la grille masquerait l'onde.
        let every = if per / fpp < 14.0 { 4 } else { 1 };
        let last = g.beat_at(win.left + rect.width() as f64 * fpp).floor() as i64;
        for b in g.beat_at(win.left).ceil() as i64..=last {
            if b % every == 0
                && let Some(x) = win.visible(g.first_beat + b as f64 * per)
            {
                let a = if b % 4 == 0 { 0.5 } else { 0.2 };
                p.vline(x, rect.y_range(), Stroke::new(1.0, TEXT.gamma_multiply(a)));
            }
        }
    }
    win.markers(&p, st);
    p.vline(rect.center().x, rect.y_range(), Stroke::new(2.0, Color32::WHITE));
    resp
}

/// Morceau entier. Renvoie la trame visée si l'utilisateur clique ou glisse.
pub fn overview(ui: &mut Ui, v: &DeckView, st: &DeckState, height: f32) -> Option<f64> {
    let size = vec2(ui.available_width(), height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, 2.0, BG);
    let track = v.track.as_ref()?;
    let total = track.display_frames().max(1) as f64;
    let win = Window { rect, left: 0.0, fpp: total / rect.width() as f64 };
    win.wave(&p, v);
    // Pendant le décodage, la partie pas encore disponible est grisée.
    if track.total_frames().is_none() {
        let x = win.x(track.ready_frames() as f64);
        let rest = Rect::from_x_y_ranges(x..=rect.right(), rect.y_range());
        p.rect_filled(rest, 0.0, DIM.gamma_multiply(0.2));
    }
    let played = Rect::from_x_y_ranges(rect.left()..=win.x(v.playhead), rect.y_range());
    p.rect_filled(played, 0.0, BG.gamma_multiply(0.55));
    win.markers(&p, st);
    p.vline(win.x(v.playhead), rect.y_range(), Stroke::new(2.0, Color32::WHITE));
    let pos = resp.interact_pointer_pos()?;
    ((resp.clicked() || resp.dragged()) && resp.hovered())
        .then(|| ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * total)
}
