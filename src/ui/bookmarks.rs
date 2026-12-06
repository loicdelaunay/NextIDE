//! Bookmarks: toggled on the caret line (an editor command), marked in the gutter, gone
//! through with next / previous (across files), listed in a popup to jump to or remove.
//! Each open document holds the lines of its file (they follow its edits); the solution's
//! bookmarks are kept in the database (`core::bookmarks`).

use super::app::App;
use super::keymap::Command;
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::bookmarks::Bookmarks;
use crate::core::db::keys;
use egui::{Color32, CornerRadius, Id, Key, Modifiers, Pos2, Sense, Ui, pos2, vec2};
use std::path::PathBuf;

#[derive(Default)]
pub struct BookmarkState {
    pub store: Bookmarks,
    solution: Option<PathBuf>,
    /// Changed since saved: when (they are saved once edits pause).
    dirty: Option<f64>,
    pub popup: Option<BookmarkPopup>,
}

#[derive(Default)]
pub struct BookmarkPopup {
    pub selected: usize,
    reveal: bool,
}

/// The bookmark mark: a small ribbon centred on `center`.
pub fn paint_ribbon(painter: &egui::Painter, center: Pos2, height: f32, color: Color32) {
    let (w, h) = (height * 0.55, height);
    let top = center.y - h / 2.0;
    let points = vec![pos2(center.x - w / 2.0, top), pos2(center.x + w / 2.0, top), pos2(center.x + w / 2.0, top + h), pos2(center.x, top + h * 0.72), pos2(center.x - w / 2.0, top + h)];
    painter.add(egui::Shape::convex_polygon(points, color, egui::Stroke::NONE));
}

impl App {
    fn bookmarks_key(&self) -> Option<String> {
        self.bookmarks.solution.as_ref().map(|s| format!("{}{}", keys::BOOKMARKS_PREFIX, s.to_string_lossy()))
    }

    /// Keeps the store in step with the open documents (once a frame) and saves it once
    /// changes pause.
    pub(super) fn track_bookmarks(&mut self, now: f64) {
        let solution = self.solution.as_ref().map(|s| s.path.clone());
        if self.bookmarks.solution != solution {
            self.bookmarks.solution = solution;
            self.bookmarks.store = self.bookmarks_key().map(|key| Bookmarks::from_json(&self.db.setting_or(&key, "[]"))).unwrap_or_default();
            self.bookmarks.dirty = None;
            self.bookmarks.popup = None;
            // Documents restored with the solution get their marks.
            for doc in &mut self.docs {
                doc.bookmarks = self.bookmarks.store.lines_of(&doc.path);
            }
        }
        if self.bookmarks.solution.is_none() {
            return;
        }
        let mut changed = false;
        for doc in &self.docs {
            changed |= self.bookmarks.store.set(&doc.path, &doc.bookmarks);
        }
        if changed {
            self.bookmarks.dirty = Some(now);
        }
        if let Some(since) = self.bookmarks.dirty {
            if now - since > 1.0 {
                if let Some(key) = self.bookmarks_key() {
                    self.db.set_setting(&key, &self.bookmarks.store.to_json());
                }
                self.bookmarks.dirty = None;
            } else {
                self.ctx.request_repaint_after_secs(1.1);
            }
        }
    }

    /// The bookmarks of a file being opened.
    pub(super) fn bookmarks_of(&self, path: &std::path::Path) -> std::collections::BTreeSet<usize> {
        self.bookmarks.store.lines_of(path)
    }

    /// Goes to the next (or previous) bookmark, in this file or the next one.
    pub(super) fn next_bookmark(&mut self, forward: bool) {
        let here = self.docs.get(self.active).map(|d| (d.path.clone(), d.caret_line_col().0));
        let (path, line) = here.clone().unwrap_or_default();
        let target = self.bookmarks.store.next(&path, line, forward);
        match target {
            Some((path, line)) if here.as_ref() != Some(&(path.clone(), line)) || self.bookmarks.store.all().len() == 1 => self.open_at(&path, line + 1, 0, 0),
            Some(_) => {}
            None => self.toast("No bookmark yet: toggle one on a line first.", None),
        }
    }

    pub(super) fn toggle_bookmarks_popup(&mut self) {
        self.bookmarks.popup = match self.bookmarks.popup {
            Some(_) => None,
            None => Some(BookmarkPopup::default()),
        };
    }

    fn remove_bookmark(&mut self, path: &std::path::Path, line: usize) {
        if let Some(doc) = self.docs.iter_mut().find(|d| d.path == path) {
            doc.bookmarks.remove(&line);
        }
        let mut lines = self.bookmarks.store.lines_of(path);
        lines.remove(&line);
        if self.bookmarks.store.set(path, &lines) {
            self.bookmarks.dirty = Some(self.ctx.input(|i| i.time) - 1.0);
        }
    }

    /// The list of bookmarks: Enter (or a click) goes there, Delete removes one.
    pub(super) fn bookmarks_popup(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut popup) = self.bookmarks.popup.take() else { return };
        let c = th.c;
        let all = self.bookmarks.store.all();
        let root = self.solution.as_ref().map(|s| s.root.clone());
        // The text of each line: from the open document, else from the file.
        let mut files: std::collections::HashMap<PathBuf, Vec<String>> = std::collections::HashMap::new();
        let line_text = |path: &PathBuf, line: usize, files: &mut std::collections::HashMap<PathBuf, Vec<String>>| -> String {
            if let Some(doc) = self.docs.iter().find(|d| d.path == *path) {
                return doc.buffer.line(line);
            }
            let lines = files.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(path).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default());
            lines.get(line).cloned().unwrap_or_default()
        };
        let rows: Vec<(PathBuf, usize, String)> = all.iter().map(|(path, line)| (path.clone(), *line, line_text(path, *line, &mut files).trim().to_string())).collect();

        let mut keep = true;
        let mut open: Option<(PathBuf, usize)> = None;
        let mut remove: Option<(PathBuf, usize)> = None;
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            keep = false;
        }
        if !rows.is_empty() {
            let count = rows.len();
            popup.selected = popup.selected.min(count - 1);
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                popup.selected = (popup.selected + 1) % count;
                popup.reveal = true;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                popup.selected = (popup.selected + count - 1) % count;
                popup.reveal = true;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                open = Some((rows[popup.selected].0.clone(), rows[popup.selected].1));
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace)) {
                remove = Some((rows[popup.selected].0.clone(), rows[popup.selected].1));
            }
        }
        // The editor must not take the keys meant for the list.
        ui.memory_mut(|m| m.stop_text_input());

        let screen = ui.ctx().content_rect();
        let scrim = egui::Area::new(Id::unique("bookmarks-scrim")).order(egui::Order::Middle).fixed_pos(screen.min).show(ui.ctx(), |ui| {
            let (rect, response) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(rect, 0.0, Theme::alpha(Color32::BLACK, 0.32));
            response.clicked()
        });
        if scrim.inner {
            keep = false;
        }
        let width = 620.0_f32.min(screen.width() - 40.0);
        let (toggle_key, next_key) = (self.keymap.label(Command::ToggleBookmark), self.keymap.label(Command::NextBookmark));
        egui::Area::new(Id::unique("bookmarks-popup")).order(egui::Order::Foreground).fixed_pos(pos2(screen.center().x - width / 2.0, screen.top() + 90.0)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).corner_radius(CornerRadius::same(widgets::RADIUS_XL)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(width - 20.0);
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
                    paint_ribbon(ui.painter(), rect.center(), 14.0, c.primary);
                    widgets::text(ui, "Bookmarks", widgets::title(), c.on_surface);
                    widgets::text(ui, format!("{}", rows.len()), widgets::small(), c.outline);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(ui, th, icons::CLOSE, "Close (Escape)").clicked() {
                            keep = false;
                        }
                    });
                });
                ui.add_space(2.0);
                widgets::divider(ui, th);
                ui.add_space(4.0);
                if rows.is_empty() {
                    let hint = if toggle_key.is_empty() { crate::core::i18n::tr("No bookmark. Toggle one on a line from the editor's menu.").to_string() } else { crate::core::i18n::trf("No bookmark. Toggle one on the caret's line with {0}.", &[&toggle_key]) };
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        widgets::text(ui, hint, widgets::small(), c.outline);
                    });
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                let reveal = std::mem::take(&mut popup.reveal);
                egui::ScrollArea::vertical().id_salt("bookmarks-list").max_height((screen.height() - 260.0).clamp(160.0, 520.0)).auto_shrink([false, true]).show(ui, |ui| {
                    for (index, (path, line, text)) in rows.iter().enumerate() {
                        let selected = index == popup.selected;
                        let (rect, response) = widgets::row(ui, th, ("bookmark", index), 34.0, selected);
                        if reveal && selected {
                            ui.scroll_to_rect(rect, None);
                        }
                        let fg = if selected { c.on_secondary_container } else { c.on_surface };
                        paint_ribbon(ui.painter(), pos2(rect.left() + 16.0, rect.center().y), 13.0, c.primary);
                        super::fileicons::paint(ui.painter(), pos2(rect.left() + 38.0, rect.center().y), 15.0, path, selected);
                        let name = format!("{}:{}", path.file_name().and_then(|n| n.to_str()).unwrap_or(""), line + 1);
                        let name_width = widgets::paint_text_clipped(ui, pos2(rect.left() + 54.0, rect.center().y), 200.0, &name, widgets::label(), fg);
                        let folder = path.parent().map(|p| root.as_ref().and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p).to_string_lossy().to_string()).unwrap_or_default();
                        let code_left = rect.left() + 64.0 + name_width;
                        let code_width = widgets::paint_text_clipped(ui, pos2(code_left, rect.center().y), (rect.width() - name_width - 190.0).max(40.0), text, widgets::mono(12.0), Theme::alpha(fg, 0.8));
                        widgets::paint_text_clipped(ui, pos2(code_left + code_width + 10.0, rect.center().y), (rect.right() - 40.0 - code_left - code_width).max(0.0), &folder, widgets::small(), Theme::alpha(fg, 0.5));
                        if ui.rect_contains_pointer(rect) && super::search_replace::row_button(ui, th, rect, 8.0, ("bookmark-remove", index), icons::CLOSE, "Remove this bookmark (Delete)") {
                            remove = Some((path.clone(), *line));
                        } else if response.clicked() {
                            open = Some((path.clone(), *line));
                        }
                        if response.hovered() && ui.input(|i| i.pointer.delta() != vec2(0.0, 0.0)) {
                            popup.selected = index;
                        }
                    }
                });
                ui.add_space(4.0);
                let next = if next_key.is_empty() { String::new() } else { crate::core::i18n::trf(" · {0}: next bookmark", &[&next_key]) };
                widgets::text(ui, crate::core::i18n::trf("  Enter goes there · Delete removes · Esc closes{0}", &[&next]), widgets::small(), c.outline);
            });
        });

        if let Some((path, line)) = remove {
            self.remove_bookmark(&path, line);
        }
        if let Some((path, line)) = open {
            self.open_at(&path, line + 1, 0, 0);
            keep = false;
        }
        if keep {
            self.bookmarks.popup = Some(popup);
        } else if let Some(doc) = self.active_doc() {
            doc.request_focus = true;
        }
    }
}
