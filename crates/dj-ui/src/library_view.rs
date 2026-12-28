//! Liste des pistes.

use crate::deck_view::clock;
use crate::widgets::{DIM, TEXT};
use dj_audio::TrackRow;
use dj_core::DeckId;
use eframe::egui::{self, Align2, FontId, Rect, Sense, Ui, pos2, vec2};
use std::path::PathBuf;

#[derive(Default)]
pub struct LibraryView {
    pub rows: Vec<TrackRow>,
    pub search: String,
    pub selected: usize,
    pub progress: Option<(usize, usize)>,
    pub scroll_to_selection: bool,
}

pub enum LibraryAction {
    Import(PathBuf),
    Search,
    Load(DeckId, PathBuf),
}

impl LibraryView {
    pub fn selected_path(&self) -> Option<PathBuf> {
        self.rows.get(self.selected).map(|r| r.path.clone())
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Option<LibraryAction> {
        let mut action = None;
        ui.horizontal(|ui| {
            if ui.button("Importer un dossier…").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                action = Some(LibraryAction::Import(dir));
            }
            let hint = egui::TextEdit::singleline(&mut self.search)
                .hint_text("Rechercher un titre ou un artiste")
                .desired_width(260.0);
            if ui.add(hint).changed() {
                action = Some(LibraryAction::Search);
            }
            ui.colored_label(DIM, format!("{} pistes", self.rows.len()));
            if let Some((done, total)) = self.progress {
                ui.add(egui::Spinner::new().size(14.0));
                ui.colored_label(DIM, format!("Analyse {done}/{total}"));
            }
        });
        if self.rows.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.colored_label(
                    DIM,
                    if self.search.is_empty() {
                        "Bibliothèque vide. Importez un dossier, ou déposez des fichiers sur la fenêtre."
                    } else {
                        "Aucune piste ne correspond à cette recherche."
                    },
                );
            });
            return action;
        }

        let h = 24.0;
        let mut area = egui::ScrollArea::vertical().auto_shrink(false);
        if std::mem::take(&mut self.scroll_to_selection) {
            let step = h + ui.spacing().item_spacing.y;
            let middle = ui.available_height() / 2.0;
            area = area.vertical_scroll_offset((self.selected as f32 * step - middle).max(0.0));
        }
        area.show_rows(ui, h, self.rows.len(), |ui, range| {
            for i in range {
                let row = &self.rows[i];
                ui.horizontal(|ui| {
                    for d in DeckId::ALL {
                        let name = if d == DeckId::A { "A" } else { "B" };
                        let b = ui.add_sized([24.0, 20.0], egui::Button::new(name));
                        if b.on_hover_text(format!("Charger sur le deck {name}")).clicked() {
                            action = Some(LibraryAction::Load(d, row.path.clone()));
                        }
                    }
                    let (rect, r) =
                        ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
                    if self.selected == i || r.hovered() {
                        let a = if self.selected == i { 1.0 } else { 0.4 };
                        let c = ui.visuals().selection.bg_fill.gamma_multiply(a);
                        ui.painter().rect_filled(rect, 2.0, c);
                    }
                    if r.clicked() {
                        self.selected = i;
                    }
                    let w = rect.width() - 150.0;
                    let cell = |x: f32, w: f32, text: &str, color| {
                        let clip = Rect::from_min_size(
                            pos2(rect.left() + x, rect.top()),
                            vec2((w - 10.0).max(0.0), h),
                        );
                        ui.painter().with_clip_rect(clip.intersect(ui.clip_rect())).text(
                            pos2(clip.left() + 6.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            text,
                            FontId::proportional(13.0),
                            color,
                        );
                    };
                    cell(0.0, w * 0.55, &row.title, TEXT);
                    cell(w * 0.55, w * 0.45, &row.artist, DIM);
                    let bpm = row.bpm.map_or("--".into(), |b| format!("{b:.1}"));
                    cell(w, 70.0, &bpm, TEXT);
                    cell(w + 70.0, 80.0, &row.seconds.map_or("--".into(), clock), DIM);
                });
            }
        });
        action
    }
}
