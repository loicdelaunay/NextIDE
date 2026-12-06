//! Git in the editor: changed-line marks in the gutter against HEAD (computed off the UI
//! thread after edits, with a debounce), the popup of a mark (the previous text, "Revert"),
//! and the Git entries of the editor's context menu (history, blame).

use super::app::{App, Tool};
use super::git::{Area, send};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::gitbridge::{self, LineChange, LineChangeKind};
use crate::core::i18n::{tr, trf};
use egui::{CornerRadius, Id, Pos2, Ui, vec2};
use std::path::PathBuf;
use std::sync::Arc;

/// The popup of a clicked gutter mark.
pub struct MarkPopup {
    pub path: PathBuf,
    pub change: LineChange,
    pub at: Pos2,
    /// When it opened (the click that opened it is not a click outside).
    pub opened: f64,
}

/// How long typing must pause before the marks are computed again (seconds).
const DEBOUNCE: f64 = 0.35;

impl App {
    /// Recomputes the gutter marks of the open files whose text or HEAD changed.
    pub(super) fn git_pump_gutter(&mut self, now: f64) {
        let Some(root) = self.git.root.clone() else { return };
        let head = self.git.snap.as_ref().and_then(|s| s.info.head_oid);
        let open: Vec<PathBuf> = self.docs.iter().map(|d| d.path.clone()).collect();
        self.git.gutter.retain(|p, _| open.contains(p));
        self.git.heads.retain(|p, _| open.contains(p));
        for index in 0..self.docs.len() {
            let doc = &self.docs[index];
            if doc.media.is_some() || self.git.tabs.contains_key(&doc.path) || !doc.path.starts_with(&root) {
                continue;
            }
            let wanted = (doc.buffer.version, head);
            let entry = self.git.gutter.entry(doc.path.clone()).or_default();
            if entry.version == Some(wanted) || entry.pending {
                continue;
            }
            let idle = now - doc.last_edit_time;
            if idle < DEBOUNCE {
                self.ctx.request_repaint_after_secs((DEBOUNCE - idle) as f32 + 0.05);
                continue;
            }
            entry.pending = true;
            let text = doc.buffer.text();
            let path = doc.path.clone();
            let cached = self.git.heads.get(&path).filter(|(h, _)| *h == head).map(|(_, base)| base.clone());
            let root = root.clone();
            self.spawn(move |tx, ctx| {
                let base = cached.unwrap_or_else(|| gitbridge::relative_to(&root, &path).and_then(|rel| gitbridge::head_text(&root, &rel)).map(Arc::new));
                let marks = base.as_deref().map(|b| gitbridge::line_changes(b, &text)).unwrap_or_default();
                send(tx, ctx, move |app| {
                    if let Some(entry) = app.git.gutter.get_mut(&path) {
                        entry.pending = false;
                        entry.version = Some(wanted);
                    }
                    app.git.heads.insert(path.clone(), (head, base));
                    if let Some(doc) = app.docs.iter_mut().find(|d| d.path == path && d.buffer.version == wanted.0) {
                        doc.git_marks = Arc::new(marks);
                    }
                });
            });
        }
    }

    pub(super) fn git_editor_history(&mut self, index: usize) {
        let Some(path) = self.docs.get(index).map(|d| d.path.clone()) else { return };
        match self.git.root.as_ref().and_then(|root| gitbridge::relative_to(root, &path)) {
            Some(relative) => self.git_open_file_history(&relative),
            None => self.error("This file is not in the solution's Git repository."),
        }
    }

    pub(super) fn git_editor_blame(&mut self, index: usize) {
        if let Some(path) = self.docs.get(index).map(|d| d.path.clone()) {
            self.git_open_blame(&path);
        }
    }

    /// A gutter mark was clicked: its popup, at the pointer.
    pub(super) fn git_mark_clicked(&mut self, index: usize, line: usize) {
        let Some(doc) = self.docs.get(index) else { return };
        let Some(change) = doc.git_marks.iter().find(|m| m.line == line).cloned() else { return };
        let at = self.ctx.pointer_latest_pos().unwrap_or_default();
        let opened = self.ctx.input(|i| i.time);
        self.git.mark_popup = Some(MarkPopup { path: doc.path.clone(), change, at, opened });
    }

    /// The popup of a gutter mark: what the lines were in HEAD, and a way back.
    pub(super) fn git_mark_popup_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(popup) = &self.git.mark_popup else { return };
        let c = th.c;
        let (path, change, at, opened) = (popup.path.clone(), popup.change.clone(), popup.at, popup.opened);
        let mut close = false;
        let mut revert = false;
        let mut diff = false;
        let area = egui::Area::new(Id::unique("git-mark-popup")).order(egui::Order::Foreground).fixed_pos(at + vec2(12.0, 8.0)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).show(ui, |ui| {
                ui.set_max_width(560.0);
                let title = match change.kind {
                    LineChangeKind::Added => trf("{0} line(s) added", &[&change.count.to_string()]),
                    LineChangeKind::Modified => trf("{0} line(s) changed", &[&change.count.to_string()]),
                    LineChangeKind::Deleted => trf("{0} line(s) deleted", &[&change.old_lines.len().to_string()]),
                };
                widgets::text(ui, title, widgets::label(), c.on_surface);
                if !change.old_lines.is_empty() {
                    widgets::text(ui, "In the last commit:", widgets::small(), c.outline);
                    let shown: Vec<&String> = change.old_lines.iter().take(20).collect();
                    let mut text = shown.iter().map(|l| l.replace('\t', "    ")).collect::<Vec<_>>().join("\n");
                    if change.old_lines.len() > 20 {
                        text.push_str(&format!("\n{}", trf("… {0} more line(s)", &[&(change.old_lines.len() - 20).to_string()])));
                    }
                    egui::Frame::NONE.fill(Theme::alpha(c.error, 0.12)).corner_radius(CornerRadius::same(widgets::RADIUS_XS)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::mono(th.editor_font_size - 1.0)).color(c.on_surface)).extend());
                    });
                }
                ui.horizontal(|ui| {
                    if widgets::button(ui, th, Btn::Tonal, Some(icons::UNDO), "Revert").on_hover_text(tr("Put the lines back as they are in the last commit (Ctrl+Z undoes it)")).clicked() {
                        revert = true;
                    }
                    if widgets::button(ui, th, Btn::Text, Some(icons::DIFFERENCE), "Show diff").clicked() {
                        diff = true;
                    }
                    if widgets::button(ui, th, Btn::Text, None, "Close").clicked() {
                        close = true;
                    }
                });
            });
        });
        let clicked_outside = ui.input(|i| i.pointer.any_pressed() && i.time - opened > 0.2) && !area.response.contains_pointer();
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) || clicked_outside {
            close = true;
        }
        if revert {
            self.git_revert_change(&path, &change);
            close = true;
        }
        if diff {
            if let (Some(snap), Some(root)) = (self.git.snap.clone(), self.git.root.clone()) {
                if let Some(rel) = gitbridge::relative_to(&root, &path) {
                    let found = snap.status.unstaged.iter().map(|f| (Area::Unstaged, f)).chain(snap.status.staged.iter().map(|f| (Area::Staged, f))).find(|(_, f)| f.path == rel).map(|(a, f)| (a, f.clone()));
                    match found {
                        Some((area, file)) => self.git_open_change(area, &file, false),
                        None => self.toast("Save the file to compare it with the last commit.", None),
                    }
                }
            }
            close = true;
        }
        if close {
            self.git.mark_popup = None;
        }
    }

    /// Puts the lines of a change back as they are in HEAD (one undo step).
    fn git_revert_change(&mut self, path: &std::path::Path, change: &LineChange) {
        let Some(doc) = self.docs.iter_mut().find(|d| d.path == path) else { return };
        if doc.read_only {
            return;
        }
        let buffer = &mut doc.buffer;
        let lines = buffer.line_count();
        let old = change.old_lines.join("\n");
        match change.kind {
            LineChangeKind::Added => {
                let end_line = change.line + change.count;
                let range = if end_line < lines {
                    buffer.line_start(change.line)..buffer.line_start(end_line)
                } else if change.line > 0 {
                    buffer.line_start(change.line) - 1..buffer.len_chars()
                } else {
                    0..buffer.len_chars()
                };
                buffer.replace(range, "");
            }
            LineChangeKind::Modified => {
                let last = change.line + change.count - 1;
                let range = buffer.line_start(change.line)..buffer.line_start(last) + buffer.line_len(last);
                buffer.replace(range, &old);
            }
            LineChangeKind::Deleted => {
                if change.line < lines.saturating_sub(1) || (change.line < lines && buffer.line_len(change.line) > 0) {
                    let at = buffer.line_start(change.line);
                    buffer.replace(at..at, &format!("{old}\n"));
                } else {
                    let at = buffer.len_chars();
                    let text = if buffer.len_chars() == 0 || buffer.line_len(lines - 1) == 0 { format!("{old}\n") } else { format!("\n{old}") };
                    buffer.replace(at..at, &text);
                }
            }
        }
        doc.last_edit_time = self.ctx.input(|i| i.time);
    }

    /// The Commit shortcut: the Git window on its Changes page, the message focused.
    pub(super) fn git_commit_shortcut(&mut self) {
        if self.git.root.is_none() {
            self.show_tool(Tool::Git);
            return;
        }
        self.git_focus_commit();
    }
}
