//! Recent files (`Ctrl+E`), as in Rider: the files opened lately in the solution, most
//! recent first, the current one left out (Enter goes back to the previous file), typed to
//! filter, edited ones marked (and "Edited only", `Ctrl+E` again). The list is kept per
//! solution in the database (`core::recent`).

use super::app::App;
use super::keymap::Command;
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::db::keys;
use crate::core::recent::RecentFiles;
use egui::{Align2, CornerRadius, Id, Key, Modifiers, Sense, Ui, pos2, vec2};
use std::path::PathBuf;

#[derive(Default)]
pub struct RecentState {
    pub files: RecentFiles,
    /// The solution the list belongs to.
    solution: Option<PathBuf>,
    /// The active document last frame and its buffer version (edits mark it).
    last: Option<(PathBuf, u64)>,
    pub popup: Option<RecentPopup>,
}

#[derive(Default)]
pub struct RecentPopup {
    pub query: String,
    pub selected: usize,
    pub edited_only: bool,
    focus: bool,
    reveal: bool,
    /// The files listed (the ones that still exist), computed when the popup opens.
    candidates: Vec<PathBuf>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl App {
    fn save_recent_files(&self) {
        if let Some(solution) = &self.recent.solution {
            self.db.set_setting(&format!("{}{}", keys::RECENT_FILES_PREFIX, solution.to_string_lossy()), &self.recent.files.to_json());
        }
    }

    /// Follows the active file (called once a frame): it goes first in the list; its first
    /// edit marks it.
    pub(super) fn track_recent_files(&mut self) {
        let solution = self.solution.as_ref().map(|s| s.path.clone());
        if self.recent.solution != solution {
            self.recent.files = solution.as_ref().map(|s| RecentFiles::from_json(&self.db.setting_or(&format!("{}{}", keys::RECENT_FILES_PREFIX, s.to_string_lossy()), "[]"))).unwrap_or_default();
            self.recent.solution = solution;
            self.recent.last = None;
            self.recent.popup = None;
        }
        if self.recent.solution.is_none() {
            return;
        }
        let Some(doc) = self.docs.get(self.active) else { return };
        let (path, version) = (doc.path.clone(), doc.buffer.version);
        let modified = doc.buffer.is_modified();
        let changed = match &self.recent.last {
            Some((last, _)) if *last != path => true,
            None => true,
            _ => false,
        };
        if changed {
            self.recent.files.touch(&path, now_ms());
            self.save_recent_files();
        } else if modified && self.recent.last.as_ref().is_some_and(|(_, v)| *v != version) && !self.recent.files.was_edited(&path) {
            self.recent.files.mark_edited(&path, now_ms());
            self.save_recent_files();
        }
        self.recent.last = Some((path, version));
    }

    /// `Ctrl+E`: opens the popup, or switches "Edited only" while it is open.
    pub(super) fn toggle_recent_files(&mut self) {
        if let Some(popup) = &mut self.recent.popup {
            popup.edited_only = !popup.edited_only;
            popup.selected = 0;
            return;
        }
        let current = self.docs.get(self.active).map(|d| d.path.clone());
        let candidates = self.recent.files.list(current.as_deref(), "", false, |p| p.is_file()).into_iter().map(|f| f.path.clone()).collect();
        self.recent.popup = Some(RecentPopup { focus: true, candidates, ..Default::default() });
    }

    /// The popup, in the middle of the window like Search everywhere.
    pub(super) fn recent_files_popup(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut popup) = self.recent.popup.take() else { return };
        let c = th.c;
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let shown: Vec<(PathBuf, bool)> = self
            .recent
            .files
            .list(None, &popup.query, popup.edited_only, |p| popup.candidates.iter().any(|c| c == p))
            .into_iter()
            .map(|f| (f.path.clone(), f.edited.is_some()))
            .collect();

        // Keys: arrows, Enter, Escape.
        let mut keep = true;
        let mut open: Option<PathBuf> = None;
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            keep = false;
        }
        if !shown.is_empty() {
            let count = shown.len();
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
                open = Some(shown[popup.selected].0.clone());
            }
        }

        let screen = ui.ctx().content_rect();
        let scrim = egui::Area::new(Id::unique("recent-files-scrim")).order(egui::Order::Middle).fixed_pos(screen.min).show(ui.ctx(), |ui| {
            let (rect, response) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(rect, 0.0, Theme::alpha(egui::Color32::BLACK, 0.32));
            response.clicked()
        });
        if scrim.inner {
            keep = false;
        }
        let width = 560.0_f32.min(screen.width() - 40.0);
        let shortcut = self.keymap.label(Command::RecentFiles);
        egui::Area::new(Id::unique("recent-files")).order(egui::Order::Foreground).fixed_pos(pos2(screen.center().x - width / 2.0, screen.top() + 90.0)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).corner_radius(CornerRadius::same(widgets::RADIUS_XL)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(width - 20.0);
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    widgets::icon(ui, icons::HISTORY, 18.0, c.primary);
                    widgets::text(ui, "Recent files", widgets::title(), c.on_surface);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tip = if shortcut.is_empty() { crate::core::i18n::tr("Show the edited files only").to_string() } else { crate::core::i18n::trf("Show the edited files only ({0})", &[&shortcut]) };
                        let mut on = popup.edited_only;
                        if ui.checkbox(&mut on, egui::RichText::new(crate::core::i18n::tr("Edited only")).font(widgets::small()).color(c.on_surface_variant)).on_hover_text(tip).changed() {
                            popup.edited_only = on;
                            popup.selected = 0;
                            popup.focus = true;
                        }
                    });
                });
                let response = widgets::text_field(ui, th, &mut popup.query, "Type to filter", Some(icons::SEARCH), 0.0, true);
                if popup.focus || (!response.has_focus() && keep) {
                    response.request_focus();
                    popup.focus = false;
                }
                if response.changed() {
                    popup.selected = 0;
                }
                ui.add_space(4.0);
                if shown.is_empty() {
                    let message = if popup.candidates.is_empty() { "No other file was opened in this solution yet." } else if popup.edited_only { "No edited file." } else { "Nothing matches." };
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        widgets::text(ui, message, widgets::small(), c.outline);
                    });
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                let reveal = std::mem::take(&mut popup.reveal);
                egui::ScrollArea::vertical().id_salt("recent-files-list").max_height((screen.height() - 260.0).clamp(160.0, 520.0)).auto_shrink([false, true]).show(ui, |ui| {
                    for (index, (path, edited)) in shown.iter().enumerate() {
                        let selected = index == popup.selected;
                        let (rect, response) = widgets::row(ui, th, ("recent-file", index), 32.0, selected);
                        if reveal && selected {
                            ui.scroll_to_rect(rect, None);
                        }
                        let fg = if selected { c.on_secondary_container } else { c.on_surface };
                        super::fileicons::paint(ui.painter(), pos2(rect.left() + 22.0, rect.center().y), 16.0, path, selected);
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        let name_width = widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.center().y), rect.width() * 0.5, name, widgets::label(), fg);
                        let folder = path.parent().map(|p| root.as_ref().and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p).to_string_lossy().to_string()).unwrap_or_default();
                        let unsaved = self.docs.iter().any(|d| d.path == *path && d.buffer.is_modified());
                        let marks = if *edited || unsaved { 26.0 } else { 0.0 };
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 52.0 + name_width, rect.center().y), rect.width() - name_width - 72.0 - marks, &folder, widgets::small(), Theme::alpha(fg, 0.55));
                        if unsaved {
                            ui.painter().circle_filled(pos2(rect.right() - 18.0, rect.center().y), 4.0, c.primary);
                        } else if *edited {
                            ui.painter().text(pos2(rect.right() - 18.0, rect.center().y), Align2::CENTER_CENTER, icons::EDIT, widgets::icon_font(15.0), Theme::alpha(fg, 0.6));
                        }
                        let response = match (unsaved, *edited) {
                            (true, _) => response.on_hover_text("Edited, not saved"),
                            (false, true) => response.on_hover_text("Edited"),
                            _ => response,
                        };
                        if response.hovered() && ui.input(|i| i.pointer.delta() != vec2(0.0, 0.0)) {
                            popup.selected = index;
                        }
                        if response.clicked() {
                            open = Some(path.clone());
                        }
                    }
                });
                ui.add_space(4.0);
                widgets::text(ui, "  Up / Down to choose · Enter opens · Esc closes", widgets::small(), c.outline);
            });
        });

        if let Some(path) = open {
            self.open_file(&path);
            keep = false;
        }
        if keep {
            self.recent.popup = Some(popup);
        } else if let Some(doc) = self.active_doc() {
            doc.request_focus = true;
        }
    }
}
