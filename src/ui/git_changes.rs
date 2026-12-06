//! The Changes page of the Git window: conflicted, staged and unstaged files (stage, unstage,
//! discard per file, per folder or all; a click shows the diff in the editor area) and the
//! commit box (summary, description, amend, identity, commit and push).

use super::app::{App, Tool};
use super::git::{Act, Area, commit_message, kind_color, split_message};
use super::git_dialogs::GitDialog;
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::gitbridge::{self, Done, Snapshot};
use crate::core::i18n::{tr, trf};
use crate::git::{ChangeKind, FileChange};
use egui::{Align, Align2, CornerRadius, Id, Key, Layout, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use std::sync::Arc;

enum Row {
    Header(Area, usize),
    File(Area, usize),
}

fn area_files(snap: &Snapshot, area: Area) -> &[FileChange] {
    match area {
        Area::Conflicted => &snap.status.conflicted,
        Area::Staged => &snap.status.staged,
        Area::Unstaged => &snap.status.unstaged,
    }
}

fn area_title(area: Area) -> &'static str {
    match area {
        Area::Conflicted => "Conflicts",
        Area::Staged => "Staged",
        Area::Unstaged => "Changes",
    }
}

/// "src/Calc" for "src/Calc/Program.cs" (empty at the root).
pub(super) fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

pub(super) fn name_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(_, name)| name).unwrap_or(path)
}

/// A small icon button painted inside a row; returns whether it was clicked.
pub(super) fn row_button(ui: &mut Ui, th: &Theme, id: impl std::hash::Hash + std::fmt::Debug, center: egui::Pos2, glyph: &str, tip: &str) -> bool {
    let rect = Rect::from_center_size(center, vec2(22.0, 22.0));
    let response = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(11), Theme::alpha(th.c.on_surface, 0.10));
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, widgets::icon_font(17.0), if response.hovered() { th.c.on_surface } else { th.c.on_surface_variant });
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr(tip)).clicked()
}

impl App {
    pub(super) fn git_changes_page(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let full = ui.available_rect_before_wrap();
        let commit_height = 226.0_f32.min(full.height() * 0.6);
        let (list_rect, commit_rect) = super::git::split_at(full, full.bottom() - commit_height);
        let mut list = ui.new_child(egui::UiBuilder::new().max_rect(list_rect).layout(Layout::top_down(Align::Min)));
        self.git_change_list(&mut list, th, snap, acts);
        ui.painter().hline(commit_rect.x_range().shrink(8.0), commit_rect.top(), Stroke::new(1.0, th.c.outline_variant));
        let mut commit = ui.new_child(egui::UiBuilder::new().max_rect(commit_rect.shrink2(vec2(10.0, 6.0))).layout(Layout::top_down(Align::Min)));
        self.git_commit_box(&mut commit, th, snap, acts);
        ui.allocate_rect(full, Sense::hover());
    }

    fn git_change_list(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let c = th.c;
        if snap.status.is_clean() {
            let detail = if snap.info.unborn { "This repository has no commit yet: add files to the solution, then commit them." } else { "Nothing to commit: the working tree matches the last commit." };
            super::panels::empty_state(ui, th, icons::CHECK_CIRCLE, "No changes", detail);
            return;
        }
        let mut rows: Vec<Row> = Vec::new();
        for area in [Area::Conflicted, Area::Staged, Area::Unstaged] {
            let files = area_files(snap, area);
            if files.is_empty() {
                continue;
            }
            rows.push(Row::Header(area, files.len()));
            if !self.git.collapsed.contains(area_title(area)) {
                rows.extend((0..files.len()).map(|i| Row::File(area, i)));
            }
        }
        let busy = self.git.busy();
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("git-changes").auto_shrink([false, false]).show_rows(ui, widgets::dense(26.0), rows.len(), |ui, range| {
            for row in &rows[range] {
                match row {
                    Row::Header(area, count) => {
                        let area = *area;
                        let (rect, response) = widgets::row(ui, th, ("git-head", area), 26.0, false);
                        let mid = rect.center().y;
                        let collapsed = self.git.collapsed.contains(area_title(area));
                        ui.painter().text(pos2(rect.left() + 15.0, mid), Align2::CENTER_CENTER, if collapsed { icons::KEYBOARD_ARROW_RIGHT } else { icons::KEYBOARD_ARROW_DOWN }, widgets::icon_font(16.0), c.on_surface_variant);
                        let title = format!("{}  {count}", tr(area_title(area)).to_uppercase());
                        let color = if area == Area::Conflicted { c.error } else { c.on_surface_variant };
                        ui.painter().text(pos2(rect.left() + 28.0, mid), Align2::LEFT_CENTER, title, widgets::label_small(), color);
                        let mut x = rect.right() - 16.0;
                        if !busy {
                            match area {
                                Area::Unstaged => {
                                    if row_button(ui, th, ("stage-all", 0), pos2(x, mid), icons::ADD, "Stage all") {
                                        acts.push(Box::new(|app: &mut App| app.git_op(tr("Stage all"), |repo, _| {
                                            crate::git::status::stage_all(repo)?;
                                            Ok(Done::silent())
                                        })));
                                    }
                                    x -= 24.0;
                                    if row_button(ui, th, ("discard-all", 0), pos2(x, mid), icons::UNDO, "Discard all changes…") {
                                        acts.push(Box::new(|app: &mut App| app.git_confirm_discard_all()));
                                    }
                                }
                                Area::Staged => {
                                    if row_button(ui, th, ("unstage-all", 0), pos2(x, mid), icons::REMOVE, "Unstage all") {
                                        acts.push(Box::new(|app: &mut App| app.git_op(tr("Unstage all"), |repo, _| {
                                            crate::git::status::unstage_all(repo)?;
                                            Ok(Done::silent())
                                        })));
                                    }
                                }
                                Area::Conflicted => {}
                            }
                        }
                        if response.clicked() {
                            acts.push(Box::new(move |app: &mut App| {
                                let key = area_title(area).to_string();
                                if !app.git.collapsed.remove(&key) {
                                    app.git.collapsed.insert(key);
                                }
                            }));
                        }
                    }
                    Row::File(area, index) => {
                        let (area, file) = (*area, &area_files(snap, *area)[*index]);
                        self.git_file_row(ui, th, snap, area, file, busy, acts);
                    }
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn git_file_row(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, area: Area, file: &FileChange, busy: bool, acts: &mut Vec<Act>) {
        let c = th.c;
        let selected = self.git.selected.as_ref().is_some_and(|(a, p)| *a == area && *p == file.path);
        let (rect, response) = widgets::row(ui, th, ("git-file", area, &file.path), 26.0, selected);
        let mid = rect.center().y;
        let full = snap.absolute(&file.path);
        let mut x = rect.left() + 26.0;
        super::fileicons::paint(ui.painter(), pos2(x + 8.0, mid), 15.0, &full, file.kind == ChangeKind::Deleted);
        x += 22.0;
        // Trailing: status letter, and actions on the hovered row.
        let mut right = rect.right() - 12.0;
        let letter = file.kind.letter();
        let letter = if letter == "+" { "U" } else { letter };
        ui.painter().text(pos2(right - 4.0, mid), Align2::CENTER_CENTER, letter, widgets::label(), kind_color(th, file.kind));
        right -= 18.0;
        let hovered = ui.rect_contains_pointer(rect);
        if hovered && !busy {
            let path = file.path.clone();
            let paths: Vec<String> = std::iter::once(file.path.clone()).chain(file.old_path.clone()).collect();
            match area {
                Area::Unstaged => {
                    if row_button(ui, th, ("stage", &file.path), pos2(right - 8.0, mid), icons::ADD, "Stage") {
                        acts.push(Box::new(move |app: &mut App| app.git_stage(paths)));
                    }
                    right -= 24.0;
                    let one = vec![file.clone()];
                    if row_button(ui, th, ("discard", &file.path), pos2(right - 8.0, mid), icons::UNDO, "Discard changes…") {
                        acts.push(Box::new(move |app: &mut App| app.git_confirm_discard(one, false)));
                    }
                    right -= 24.0;
                }
                Area::Staged => {
                    if row_button(ui, th, ("unstage", &file.path), pos2(right - 8.0, mid), icons::REMOVE, "Unstage") {
                        acts.push(Box::new(move |app: &mut App| app.git_unstage(paths)));
                    }
                    right -= 24.0;
                }
                Area::Conflicted => {
                    if row_button(ui, th, ("resolved", &file.path), pos2(right - 8.0, mid), icons::CHECK, "Mark resolved (stage the file as it is)") {
                        acts.push(Box::new(move |app: &mut App| app.git_mark_resolved(path)));
                    }
                    right -= 24.0;
                    let p = file.path.clone();
                    if row_button(ui, th, ("theirs", &file.path), pos2(right - 8.0, mid), icons::ARROW_DOWNWARD, "Accept theirs (the branch being merged)") {
                        acts.push(Box::new(move |app: &mut App| app.git_take_side(p, false)));
                    }
                    right -= 24.0;
                    let p = file.path.clone();
                    if row_button(ui, th, ("ours", &file.path), pos2(right - 8.0, mid), icons::ARROW_UPWARD, "Accept ours (the current branch)") {
                        acts.push(Box::new(move |app: &mut App| app.git_take_side(p, true)));
                    }
                    right -= 24.0;
                }
            }
            if file.kind != ChangeKind::Deleted {
                let target = full.clone();
                if row_button(ui, th, ("open", &file.path), pos2(right - 8.0, mid), icons::FILE_OPEN, "Open the file") {
                    acts.push(Box::new(move |app: &mut App| {
                        app.open_file(&target);
                    }));
                }
                right -= 24.0;
            }
        }
        let name = name_of(&file.path);
        let fg = if selected { c.on_secondary_container } else if file.kind == ChangeKind::Deleted { c.outline } else { c.on_surface };
        let used = widgets::paint_text_clipped(ui, pos2(x, mid), right - x, name, widgets::body(), fg);
        let mut folder = folder_of(&file.path).to_string();
        if let Some(old) = &file.old_path {
            folder = trf("{0}  (was {1})", &[&folder, old]);
        }
        if !folder.is_empty() && x + used + 8.0 < right {
            widgets::paint_text_clipped(ui, pos2(x + used + 6.0, mid), right - x - used - 6.0, &folder, widgets::small(), c.outline);
        }
        if file.kind == ChangeKind::Deleted {
            ui.painter().hline(x..=x + used, mid, Stroke::new(1.0, c.outline));
        }
        let response = response.on_hover_text(&file.path);
        if response.clicked() || response.double_clicked() {
            let (file, preview) = (file.clone(), !response.double_clicked());
            acts.push(Box::new(move |app: &mut App| {
                app.git.selected = Some((area, file.path.clone()));
                if area == Area::Conflicted {
                    app.git_open_merge(&file.path);
                } else {
                    app.git_open_change(area, &file, preview);
                }
            }));
        }
        let file = file.clone();
        response.context_menu(|ui| {
            ui.set_min_width(230.0);
            self.git_file_menu(ui, th, snap, area, &file, busy, acts);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn git_file_menu(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, area: Area, file: &FileChange, busy: bool, acts: &mut Vec<Act>) {
        let full = snap.absolute(&file.path);
        let exists = file.kind != ChangeKind::Deleted;
        if widgets::menu_item(ui, th, icons::FILE_OPEN, "Open", "", exists) {
            let target = full.clone();
            acts.push(Box::new(move |app: &mut App| {
                app.open_file(&target);
            }));
        }
        if area != Area::Conflicted && widgets::menu_item(ui, th, icons::DIFFERENCE, "Open diff", "", true) {
            let file = file.clone();
            acts.push(Box::new(move |app: &mut App| app.git_open_change(area, &file, false)));
        }
        ui.separator();
        let paths: Vec<String> = std::iter::once(file.path.clone()).chain(file.old_path.clone()).collect();
        let folder = folder_of(&file.path).to_string();
        let in_folder = |list: &[FileChange]| -> Vec<String> { list.iter().filter(|f| folder_of(&f.path).starts_with(&folder)).map(|f| f.path.clone()).collect() };
        match area {
            Area::Unstaged => {
                if widgets::menu_item(ui, th, icons::ADD, "Stage", "", !busy) {
                    acts.push(Box::new(move |app: &mut App| app.git_stage(paths)));
                }
                if !folder.is_empty() && widgets::menu_item(ui, th, icons::FOLDER, &trf("Stage folder {0}", &[&folder]), "", !busy) {
                    let all = in_folder(&snap.status.unstaged);
                    acts.push(Box::new(move |app: &mut App| app.git_stage(all)));
                }
                let one = vec![file.clone()];
                if widgets::menu_item(ui, th, icons::UNDO, "Discard changes…", "", !busy) {
                    acts.push(Box::new(move |app: &mut App| app.git_confirm_discard(one, false)));
                }
                if !folder.is_empty() && widgets::menu_item(ui, th, icons::UNDO, &trf("Discard folder {0}…", &[&folder]), "", !busy) {
                    let all: Vec<FileChange> = snap.status.unstaged.iter().filter(|f| folder_of(&f.path).starts_with(&folder)).cloned().collect();
                    acts.push(Box::new(move |app: &mut App| app.git_confirm_discard(all, false)));
                }
            }
            Area::Staged => {
                if widgets::menu_item(ui, th, icons::REMOVE, "Unstage", "", !busy) {
                    acts.push(Box::new(move |app: &mut App| app.git_unstage(paths)));
                }
                if !folder.is_empty() && widgets::menu_item(ui, th, icons::FOLDER, &trf("Unstage folder {0}", &[&folder]), "", !busy) {
                    let all = in_folder(&snap.status.staged);
                    acts.push(Box::new(move |app: &mut App| app.git_unstage(all)));
                }
                let one = vec![file.clone()];
                if widgets::menu_item(ui, th, icons::UNDO, "Discard changes…", "", !busy) {
                    acts.push(Box::new(move |app: &mut App| app.git_confirm_discard(one, true)));
                }
            }
            Area::Conflicted => {
                let p = file.path.clone();
                if widgets::menu_item(ui, th, icons::DIFFERENCE, "Open in the merge tool", "", true) {
                    acts.push(Box::new(move |app: &mut App| app.git_open_merge(&p)));
                }
                let p = file.path.clone();
                if widgets::menu_item(ui, th, icons::ARROW_UPWARD, "Accept ours", "", !busy) {
                    acts.push(Box::new(move |app: &mut App| app.git_take_side(p, true)));
                }
                let p = file.path.clone();
                if widgets::menu_item(ui, th, icons::ARROW_DOWNWARD, "Accept theirs", "", !busy) {
                    acts.push(Box::new(move |app: &mut App| app.git_take_side(p, false)));
                }
                let p = file.path.clone();
                if widgets::menu_item(ui, th, icons::CHECK, "Mark resolved", "", !busy) {
                    acts.push(Box::new(move |app: &mut App| app.git_mark_resolved(p)));
                }
            }
        }
        ui.separator();
        if file.kind == ChangeKind::Untracked && widgets::menu_item(ui, th, icons::VISIBILITY_OFF, "Add to .gitignore", "", !busy) {
            let pattern = format!("/{}", file.path);
            acts.push(Box::new(move |app: &mut App| app.git_op(tr("Ignore"), move |repo, _| {
                crate::git::status::ignore_pattern(repo, &pattern)?;
                Ok(Done::msg(trf("Added {0} to .gitignore", &[&pattern])))
            })));
        }
        if file.kind == ChangeKind::Untracked && !folder.is_empty() && widgets::menu_item(ui, th, icons::VISIBILITY_OFF, &trf("Add folder {0}/ to .gitignore", &[&folder]), "", !busy) {
            let pattern = format!("/{folder}/");
            acts.push(Box::new(move |app: &mut App| app.git_op(tr("Ignore"), move |repo, _| {
                crate::git::status::ignore_pattern(repo, &pattern)?;
                Ok(Done::msg(trf("Added {0} to .gitignore", &[&pattern])))
            })));
        }
        if exists && widgets::menu_item(ui, th, icons::HISTORY, "Show history", "", !snap.info.unborn) {
            let path = file.path.clone();
            acts.push(Box::new(move |app: &mut App| app.git_open_file_history(&path)));
        }
        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy path", "", true) {
            ui.ctx().copy_text(file.path.clone());
        }
        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy absolute path", "", true) {
            ui.ctx().copy_text(full.to_string_lossy().to_string());
        }
        if exists && widgets::menu_item(ui, th, icons::ACCOUNT_TREE, "Reveal in explorer", "", true) {
            let target = full.clone();
            acts.push(Box::new(move |app: &mut App| {
                app.explorer.reveal(&target);
                app.explorer.scroll_to_selected = true;
                app.show_tool(Tool::Explorer);
            }));
        }
    }

    // ------------------------------------------------------------------ actions

    pub(super) fn git_stage(&mut self, paths: Vec<String>) {
        self.git_op(tr("Stage"), move |repo, _| {
            crate::git::status::stage_paths(repo, &paths)?;
            Ok(Done::silent())
        });
    }

    pub(super) fn git_unstage(&mut self, paths: Vec<String>) {
        self.git_op(tr("Unstage"), move |repo, _| {
            crate::git::status::unstage_paths(repo, &paths)?;
            Ok(Done::silent())
        });
    }

    pub(super) fn git_confirm_discard(&mut self, files: Vec<FileChange>, staged: bool) {
        let text = match files.as_slice() {
            [one] if one.kind == ChangeKind::Untracked || one.kind == ChangeKind::Added => trf("{0} is new: it will be deleted. This cannot be undone.", &[&one.path]),
            [one] => trf("The changes to {0} will be lost. This cannot be undone.", &[&one.path]),
            many => trf("The changes to {0} files will be lost (new files are deleted). This cannot be undone.", &[&many.len().to_string()]),
        };
        self.git.dialog = Some(GitDialog::confirm("Discard changes?", &text, "Discard", move |app: &mut App| {
            let count = files.len();
            app.git_op(tr("Discard"), move |repo, _| {
                gitbridge::discard(repo, &files, staged)?;
                Ok(Done::msg(trf("Discarded the changes of {0} file(s)", &[&count.to_string()])))
            });
        }));
    }

    pub(super) fn git_confirm_discard_all(&mut self) {
        let text = "Every change of the working tree is lost: modified files come back to the last commit, new (untracked) files are deleted. This cannot be undone.";
        self.git.dialog = Some(GitDialog::confirm("Discard all changes?", text, "Discard all", |app: &mut App| {
            app.git_op(tr("Discard all"), |repo, _| {
                gitbridge::discard_all(repo)?;
                Ok(Done::msg(tr("Discarded all changes")))
            });
        }));
    }

    pub(super) fn git_take_side(&mut self, path: String, ours: bool) {
        self.git_op(tr(if ours { "Accept ours" } else { "Accept theirs" }), move |repo, _| {
            crate::git::ops::resolve_take_side(repo, &path, ours)?;
            Ok(Done::msg(if ours { trf("{0}: kept ours", &[&path]) } else { trf("{0}: kept theirs", &[&path]) }))
        });
    }

    pub(super) fn git_mark_resolved(&mut self, path: String) {
        let full = self.git.root.clone().unwrap_or_default().join(&path);
        let markers = std::fs::read_to_string(&full).map(|t| crate::git::conflict::has_markers(&t)).unwrap_or(false);
        let run = move |app: &mut App| {
            app.git_op(tr("Mark resolved"), move |repo, _| {
                crate::git::status::stage_paths(repo, std::slice::from_ref(&path))?;
                Ok(Done::msg(trf("{0} marked resolved", &[&path])))
            });
        };
        if markers {
            self.git.dialog = Some(GitDialog::ask("Conflict markers left", "The file still contains conflict markers (<<<<<<< ======= >>>>>>>). Mark it resolved anyway?", "Mark resolved", run));
        } else {
            run(self);
        }
    }

    pub(super) fn git_commit(&mut self, and_push: bool) {
        self.git_commit_with(and_push, true);
    }

    pub(super) fn git_commit_with(&mut self, and_push: bool, check_identity: bool) {
        let Some(snap) = self.git.snap.clone() else { return };
        let message = commit_message(&self.git.summary, &self.git.description);
        if message.is_empty() {
            self.git.focus_summary = true;
            return self.error("Write a commit message first.");
        }
        if check_identity && !snap.has_identity() {
            let (name, email) = (snap.user_name.clone().unwrap_or_default(), snap.user_email.clone().unwrap_or_default());
            self.git.dialog = Some(GitDialog::Identity { name, email, global: true, then_commit: true });
            return;
        }
        let amend = self.git.amend;
        if snap.info.state != crate::git::RepoOpState::Clean && !amend {
            return self.git_continue();
        }
        let stage_all = !amend && snap.status.staged.is_empty();
        if stage_all && snap.status.unstaged.is_empty() {
            return self.error("Nothing to commit.");
        }
        if stage_all {
            let text = trf("No change is staged. Stage all {0} changed files (new ones included) and commit them?", &[&snap.status.unstaged.len().to_string()]);
            self.git.dialog = Some(GitDialog::ask("Commit all changes?", &text, "Commit all", move |app: &mut App| app.git_commit_now(message, amend, true, and_push)));
            return;
        }
        self.git_commit_now(message, amend, false, and_push);
    }

    fn git_commit_now(&mut self, message: String, amend: bool, stage_all: bool, and_push: bool) {
        let summary = message.lines().next().unwrap_or_default().to_string();
        self.git_op_then(tr(if amend { "Amend" } else { "Commit" }), move |repo, _| {
            if stage_all {
                crate::git::status::stage_all(repo)?;
            }
            let oid = crate::git::ops::commit(repo, &message, amend, None, None)?;
            Ok(Done::msg(trf(if amend { "Amended {0}: {1}" } else { "Committed {0}: {1}" }, &[&gitbridge::short(oid), &summary])))
        }, move |app: &mut App| {
            app.git.summary.clear();
            app.git.description.clear();
            app.git.amend = false;
            app.git.before_amend = None;
            if and_push {
                app.git_push();
            }
        });
    }

    // ------------------------------------------------------------------ commit box

    fn git_commit_box(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let c = th.c;
        let summary_id = Id::unique("git-commit-summary");
        let description_id = Id::unique("git-commit-description");
        // Ctrl+Enter in the message commits (taken before the text fields see it).
        let typing = ui.memory(|m| m.has_focus(summary_id) || m.has_focus(description_id));
        if typing && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter)) {
            acts.push(Box::new(|app: &mut App| app.git_commit(false)));
        }
        let merging = snap.info.state != crate::git::RepoOpState::Clean;
        ui.spacing_mut().item_spacing.y = 6.0;
        // Summary.
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
        let focused = ui.memory(|m| m.has_focus(summary_id));
        ui.painter().rect_stroke(rect, CornerRadius::same(widgets::RADIUS_S), Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { c.primary } else { c.outline }), StrokeKind::Inside);
        let count = self.git.summary.chars().count();
        let count_w = if count > 0 { 26.0 } else { 0.0 };
        let hint = if merging { "Message of the merge commit" } else if self.git.amend { "Message of the amended commit" } else { "Commit message" };
        let edit = egui::TextEdit::singleline(&mut self.git.summary)
            .id(summary_id)
            .hint_text(egui::RichText::new(tr(hint)).color(Theme::alpha(c.on_surface_variant, 0.7)))
            .frame(egui::Frame::NONE)
            .text_color(c.on_surface)
            .font(widgets::body())
            .desired_width(rect.width() - 24.0 - count_w)
            .align(Align2::LEFT_CENTER);
        let response = ui.put(rect.shrink2(vec2(10.0, 0.0)).with_max_x(rect.right() - 10.0 - count_w), edit);
        if std::mem::take(&mut self.git.focus_summary) {
            response.request_focus();
        }
        if count > 0 {
            let color = if count > 72 { c.error } else if count > 50 { c.warning } else { c.outline };
            ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, count.to_string(), widgets::small(), color);
        }
        // Description.
        let (rect, _) = ui.allocate_exact_size(vec2(width, 54.0), Sense::hover());
        let focused = ui.memory(|m| m.has_focus(description_id));
        ui.painter().rect_stroke(rect, CornerRadius::same(widgets::RADIUS_S), Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { c.primary } else { c.outline_variant }), StrokeKind::Inside);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 5.0))).layout(Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().id_salt("git-description").auto_shrink([false, false]).show(&mut child, |ui| {
            ui.add(egui::TextEdit::multiline(&mut self.git.description)
                .id(description_id)
                .hint_text(egui::RichText::new(tr("Description (optional)")).color(Theme::alpha(c.on_surface_variant, 0.7)))
                .frame(egui::Frame::NONE)
                .text_color(c.on_surface)
                .font(widgets::body())
                .desired_width(f32::INFINITY)
                .desired_rows(2));
        });
        // Amend and identity.
        ui.horizontal(|ui| {
            let mut amend = self.git.amend;
            ui.add_enabled_ui(snap.info.head_oid.is_some() && !merging, |ui| {
                if widgets::switch(ui, th, &mut amend).on_hover_text(tr("Replace the last commit with the staged changes and this message")).changed() {
                    let head = snap.head_message.clone();
                    acts.push(Box::new(move |app: &mut App| app.git_set_amend(amend, head)));
                }
            });
            widgets::text(ui, "Amend last commit", widgets::small(), c.on_surface_variant);
        });
        if snap.has_identity() {
            let who = format!("{} <{}>", snap.user_name.clone().unwrap_or_default(), snap.user_email.clone().unwrap_or_default());
            let (rect, response) = ui.allocate_exact_size(vec2(width, 14.0), Sense::click());
            widgets::paint_text_clipped(ui, pos2(rect.left(), rect.center().y), rect.width(), &trf("As {0}", &[&who]), widgets::small(), c.outline);
            if response.on_hover_text(tr("Change your Git name and e-mail")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                let (name, email) = (snap.user_name.clone().unwrap_or_default(), snap.user_email.clone().unwrap_or_default());
                acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::Identity { name, email, global: true, then_commit: false })));
            }
        } else {
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::WARNING, 14.0, c.warning);
                widgets::text(ui, "No Git name and e-mail", widgets::small(), c.warning);
                if ui.add(egui::Button::new(egui::RichText::new(tr("Set…")).font(widgets::small()).color(c.primary)).frame(false)).clicked() {
                    let (name, email) = (snap.user_name.clone().unwrap_or_default(), snap.user_email.clone().unwrap_or_default());
                    acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::Identity { name, email, global: true, then_commit: false })));
                }
            });
        }
        // Buttons.
        let busy = self.git.busy();
        let has_message = !self.git.summary.trim().is_empty() && snap.status.conflicted.is_empty();
        ui.horizontal(|ui| {
            let wide = ui.available_width() > 300.0;
            ui.add_enabled_ui(!busy && has_message, |ui| {
                let label = if merging && !self.git.amend { "Commit merge" } else if self.git.amend { "Amend" } else { "Commit" };
                let staged = snap.status.staged.len();
                let tip = if staged > 0 { trf("Commit the {0} staged file(s) (Ctrl+Enter)", &[&staged.to_string()]) } else { tr("Commit (Ctrl+Enter)").to_string() };
                if widgets::button(ui, th, Btn::Filled, Some(icons::CHECK), label).on_hover_text(tip).clicked() {
                    acts.push(Box::new(|app: &mut App| app.git_commit(false)));
                }
                if !snap.info.remotes.is_empty() && !merging {
                    let clicked = if wide {
                        widgets::button(ui, th, Btn::Tonal, Some(icons::UPLOAD), "Commit and push").clicked()
                    } else {
                        widgets::icon_button_tonal(ui, th, icons::UPLOAD, "Commit and push", c.secondary_container, c.on_secondary_container).clicked()
                    };
                    if clicked {
                        acts.push(Box::new(|app: &mut App| app.git_commit(true)));
                    }
                }
            });
        });
    }

    fn git_set_amend(&mut self, on: bool, head_message: Option<String>) {
        self.git.amend = on;
        if on {
            self.git.before_amend = Some((std::mem::take(&mut self.git.summary), std::mem::take(&mut self.git.description)));
            let (summary, description) = split_message(&head_message.unwrap_or_default());
            self.git.summary = summary;
            self.git.description = description;
        } else if let Some((summary, description)) = self.git.before_amend.take() {
            self.git.summary = summary;
            self.git.description = description;
        }
    }
}
