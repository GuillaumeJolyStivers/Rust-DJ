//! Potard, fader et VU-mètre.

use eframe::egui::{self, Color32, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2, pos2, vec2};
use std::ops::RangeInclusive;

pub const BG: Color32 = Color32::from_rgb(16, 17, 20);
pub const PANEL: Color32 = Color32::from_rgb(26, 28, 33);
pub const TRACK: Color32 = Color32::from_rgb(52, 56, 64);
pub const TEXT: Color32 = Color32::from_rgb(222, 225, 230);
pub const DIM: Color32 = Color32::from_rgb(150, 156, 166);
pub const RED: Color32 = Color32::from_rgb(235, 80, 70);
pub const GREEN: Color32 = Color32::from_rgb(80, 200, 120);
pub const YELLOW: Color32 = Color32::from_rgb(240, 200, 70);

/// Déplacement relatif, avec réglage fin par Maj et retour au défaut par double-clic.
fn drag(
    ui: &Ui,
    r: &mut Response,
    value: &mut f32,
    range: &RangeInclusive<f32>,
    default: f32,
    delta: f32,
) {
    let old = *value;
    if r.double_clicked() {
        *value = default;
    } else if r.dragged() && delta != 0.0 {
        let fine = if ui.input(|i| i.modifiers.shift) { 0.2 } else { 1.0 };
        *value += delta * fine * (range.end() - range.start());
    }
    *value = value.clamp(*range.start(), *range.end());
    if *value != old && (r.dragged() || r.double_clicked()) {
        r.mark_changed();
    }
}

/// Potard rotatif : glisser verticalement.
pub fn knob(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    default: f32,
    color: Color32,
) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(46.0, 54.0), Sense::click_and_drag());
    let dy = -r.drag_delta().y / 150.0;
    drag(ui, &mut r, value, &range, default, dy);
    let c = pos2(rect.center().x, rect.top() + 20.0);
    let norm = |v: f32| (v - range.start()) / (range.end() - range.start());
    let angle = |n: f32| (n * 270.0 - 225.0).to_radians();
    let at = |n: f32, rad: f32| c + Vec2::angled(angle(n)) * rad;
    let arc = |a: f32, b: f32| -> Vec<Pos2> {
        (0..=24).map(|i| at(a + (b - a) * i as f32 / 24.0, 17.0)).collect()
    };
    let p = ui.painter();
    p.add(egui::Shape::line(arc(0.0, 1.0), Stroke::new(3.0, TRACK)));
    p.add(egui::Shape::line(arc(norm(default), norm(*value)), Stroke::new(3.0, color)));
    p.circle_filled(c, 12.0, if r.hovered() || r.dragged() { TRACK } else { PANEL });
    p.line_segment([at(norm(*value), 4.0), at(norm(*value), 12.0)], Stroke::new(2.0, TEXT));
    p.text(
        pos2(rect.center().x, rect.bottom()),
        egui::Align2::CENTER_BOTTOM,
        label,
        egui::FontId::proportional(11.0),
        DIM,
    );
    name(&r, label, *value);
    r.on_hover_text(format!("{label} : {:.2}\nDouble-clic : défaut. Maj : réglage fin.", *value))
}

/// Fader linéaire, horizontal si plus large que haut.
pub fn fader(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    default: f32,
    size: Vec2,
) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let horizontal = size.x > size.y;
    let d = r.drag_delta();
    let delta = if horizontal { d.x / (size.x - 20.0) } else { -d.y / (size.y - 20.0) };
    drag(ui, &mut r, value, &range, default, delta);
    let norm = |v: f32| ((v - range.start()) / (range.end() - range.start())).clamp(0.0, 1.0);
    let at = |n: f32| {
        if horizontal {
            pos2(rect.left() + 10.0 + n * (size.x - 20.0), rect.center().y)
        } else {
            pos2(rect.center().x, rect.bottom() - 10.0 - n * (size.y - 20.0))
        }
    };
    let across = if horizontal { vec2(0.0, 8.0) } else { vec2(8.0, 0.0) };
    let p = ui.painter();
    p.line_segment([at(0.0), at(1.0)], Stroke::new(4.0, TRACK));
    let mark = at(norm(default));
    p.line_segment([mark - across, mark + across], Stroke::new(1.0, DIM));
    let cap = if horizontal { vec2(14.0, 24.0) } else { vec2(26.0, 14.0) };
    let cap = Rect::from_center_size(at(norm(*value)), cap);
    p.rect_filled(cap, 3.0, if r.hovered() || r.dragged() { TEXT } else { Color32::from_gray(190) });
    let c = cap.center();
    p.line_segment([c - across * 0.8, c + across * 0.8], Stroke::new(1.5, BG));
    name(&r, label, *value);
    r.on_hover_text(format!("{label}\nDouble-clic : défaut. Maj : réglage fin."))
}

/// Décrit le widget aux technologies d'assistance.
fn name(r: &Response, label: &str, value: f32) {
    r.widget_info(|| egui::WidgetInfo::slider(true, value as f64, label));
}

/// VU-mètre stéréo vertical, échelle en dB de -48 à 0.
pub fn vu(ui: &mut Ui, level: [f32; 2], size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let w = (size.x - 2.0) / 2.0;
    const SEG: usize = 24;
    let h = size.y / SEG as f32;
    for (ch, l) in level.into_iter().enumerate() {
        let lit = ((20.0 * l.max(1e-6).log10() + 48.0) / 48.0 * SEG as f32).ceil() as i32;
        for s in 0..SEG {
            let color = match s {
                22.. => RED,
                18.. => YELLOW,
                _ => GREEN,
            };
            let color = if (s as i32) < lit { color } else { color.gamma_multiply(0.12) };
            let x = rect.left() + ch as f32 * (w + 2.0);
            let y = rect.bottom() - (s + 1) as f32 * h;
            ui.painter().rect_filled(Rect::from_min_size(pos2(x, y), vec2(w, h - 1.0)), 0.0, color);
        }
    }
}

/// Bouton qui reste allumé quand `on`.
pub fn toggle(ui: &mut Ui, text: &str, on: bool, color: Color32, size: Vec2) -> Response {
    let (fill, fg) = if on { (color, BG) } else { (TRACK, TEXT) };
    ui.add_sized(size, egui::Button::new(egui::RichText::new(text).color(fg).strong()).fill(fill))
}
