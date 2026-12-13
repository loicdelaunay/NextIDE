//! Rider's refactoring preview (`core::refactorplan`): before a rename — or a refactoring of
//! the language server that changes other files — is applied, every change file by file and
//! line by line, ticked or not; for a rename, the old name the server leaves (comments,
//! strings, other files, another symbol of the same name), found by a text search, to tick if
//! wanted. Applied, the files are searched again: what should have changed and did not is
//! listed in the Usages window.

use super::app::{App, Usage};
use super::dialogs::Dialog;
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::lsp;
use crate::core::refactorplan::{self, Change, Origin, Plan};
use crate::core::toolchain::ServerKind;
use egui::{Align, Color32, CornerRadius, FontId, Layout, Sense, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct RefactorPreview {
    pub title: String,
    /// A rename: (old name, new name).
    pub rename: Option<(String, String)>,
    pub plan: Plan,
    /// The text search for the old name is still running.
    pub searching: bool,
    /// What runs once the change is applied: a code action's command.
    pub then: Option<(ServerKind, serde_json::Value)>,
    /// Folded files, by (group, file).
    folded: HashSet<(bool, usize)>,
    /// The change shown with its surroundings: (file, change).
    focus: Option<(usize, usize)>,
}

/// What a plan's writing did.
pub struct Written {
    pub count: usize,
    pub files: usize,
    pub problems: Vec<String>,
}

/// A refactoring applied, to undo (and redo) in every file at once.
#[derive(Clone)]
pub struct Record {
    id: u64,
    title: String,
    /// The open tabs it changed (their undo step carries `id`), with their text before and
    /// after (for a tab closed since).
    docs: Vec<(PathBuf, String, String)>,
    /// The files written on disk: what they held before and after (None: there was no file).
    disk: Vec<(PathBuf, Option<String>, Option<String>)>,
    /// When it was made (the window's clock): a record of files not open only is undone by
    /// Ctrl+Z in a tab not edited since.
    time: f64,
    undone: bool,
}

/// The refactorings applied lately.
#[derive(Default)]
pub struct Journal {
    records: Vec<Record>,
    last: u64,
}

impl Journal {
    fn next_id(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn push(&mut self, record: Record) {
        self.records.push(record);
        if self.records.len() > 30 {
            self.records.remove(0);
        }
    }
}

/// A line of the list.
#[derive(Clone, Copy)]
enum Row {
    /// The changes of the server (false) or the occurrences it leaves (true).
    Group(bool),
    File(bool, usize),
    Change(usize, usize),
}

/// The rename field at a symbol: Enter renames, Shift+Enter shows the preview first.
pub struct InlineRename {
    path: PathBuf,
    /// The symbol's first char.
    at: usize,
    original: String,
    name: String,
    anchor: egui::Pos2,
    fresh: bool,
}

/// When a refactoring is shown before it is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    /// When something needs a choice: occurrences the server leaves, edits it could not make.
    WhenNeeded,
    Always,
    Never,
}

impl PreviewMode {
    pub const ALL: [PreviewMode; 3] = [PreviewMode::WhenNeeded, PreviewMode::Always, PreviewMode::Never];

    fn id(self) -> &'static str {
        match self {
            PreviewMode::WhenNeeded => "auto",
            PreviewMode::Always => "always",
            PreviewMode::Never => "never",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            PreviewMode::WhenNeeded => "When needed",
            PreviewMode::Always => "Always",
            PreviewMode::Never => "Never",
        }
    }
}

/// What the preview asks for.
pub enum Outcome {
    Keep,
    Cancel,
    Apply,
}

impl RefactorPreview {
    fn new(title: String, rename: Option<(String, String)>, plan: Plan, then: Option<(ServerKind, serde_json::Value)>) -> Self {
        let focus = plan.files.iter().enumerate().find_map(|(f, file)| file.changes.iter().position(|c| c.origin == Origin::Server).map(|c| (f, c)));
        // Many files: folded, but the first ones.
        let folded = (0..plan.files.len()).filter(|f| *f >= 8).flat_map(|f| [(false, f), (true, f)]).collect();
        Self { title, rename, plan, searching: false, then, folded, focus }
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for text in [false, true] {
            let in_group = |c: &Change| (c.origin != Origin::Server) == text;
            let files: Vec<usize> = (0..self.plan.files.len()).filter(|f| self.plan.files[*f].changes.iter().any(in_group)).collect();
            if files.is_empty() {
                continue;
            }
            rows.push(Row::Group(text));
            for f in files {
                rows.push(Row::File(text, f));
                if self.folded.contains(&(text, f)) {
                    continue;
                }
                for (c, change) in self.plan.files[f].changes.iter().enumerate() {
                    if in_group(change) {
                        rows.push(Row::Change(f, c));
                    }
                }
            }
        }
        rows
    }
}

impl App {
    /// When refactorings are shown before they are applied (Settings > Features).
    pub(super) fn preview_mode(&self) -> PreviewMode {
        match self.db.setting_or(keys::REFACTOR_PREVIEW, "auto").as_str() {
            "always" => PreviewMode::Always,
            "never" | "0" | "false" => PreviewMode::Never,
            _ => PreviewMode::WhenNeeded,
        }
    }

    pub(super) fn set_preview_mode(&mut self, mode: PreviewMode) {
        self.db.set_setting(keys::REFACTOR_PREVIEW, mode.id());
    }

    /// The text of a file as NextIDE knows it: its tab's, else the disk's.
    pub(super) fn text_of(&self, path: &Path) -> Option<String> {
        match self.doc_index(path) {
            Some(index) => Some(self.docs[index].buffer.text()),
            None => crate::core::textenc::read_string(path).ok().map(|t| t.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(t)),
        }
    }

    /// A rename's edit came back from the language server. The old name is searched for in the
    /// solution's files; the preview is shown when something needs a choice (occurrences the
    /// server leaves, edits it could not make) — always with `force` or when set so — else the
    /// rename is applied at once and checked.
    pub(super) fn rename_answered(&mut self, value: &serde_json::Value, old: String, new: String, force: bool) {
        let edits = lsp::parse_workspace_edit(value);
        if edits.iter().all(|(_, e)| e.is_empty()) {
            self.toast("Nothing was renamed.", None);
            return;
        }
        let plan = Plan::from_edits(edits, &|p| self.text_of(p));
        match self.preview_mode() {
            PreviewMode::Never if !force => self.apply_refactor_plan(plan, Some((old, new)), None),
            PreviewMode::Always => self.open_rename_preview(plan, old, new, true),
            _ if force => self.open_rename_preview(plan, old, new, true),
            _ => self.search_old_name(old, new, Some(plan)),
        }
    }

    /// The preview of a rename, the search for the old name running (`searching`) or done.
    fn open_rename_preview(&mut self, plan: Plan, old: String, new: String, searching: bool) {
        let title = trf("Rename '{0}' to '{1}'", &[&old, &new]);
        let mut preview = RefactorPreview::new(title, Some((old.clone(), new.clone())), plan, None);
        preview.searching = searching;
        let planned: Vec<PathBuf> = preview.plan.files.iter().map(|f| f.path.clone()).collect();
        self.dialog = Some(Dialog::RefactorPreview(Box::new(preview)));
        if searching {
            self.search_old_name_in(old, new, None, planned);
        }
    }

    /// A refactoring of the language server that changes several files: shown first. False
    /// when it is applied as it is (one file, or the preview turned off).
    pub(super) fn preview_code_action_edit(&mut self, kind: ServerKind, title: &str, edit: &serde_json::Value, then: Option<serde_json::Value>) -> bool {
        let files = lsp::parse_workspace_edit(edit);
        if self.preview_mode() != PreviewMode::Always || files.iter().filter(|(_, e)| !e.is_empty()).count() < 2 {
            return false;
        }
        let plan = Plan::from_edits(files, &|p| self.text_of(p));
        let preview = RefactorPreview::new(title.to_string(), None, plan, then.map(|c| (kind, c)));
        self.dialog = Some(Dialog::RefactorPreview(Box::new(preview)));
        true
    }

    /// The old name in the solution's text files, in the background, for a rename planned:
    /// shown when the server leaves some, else applied.
    fn search_old_name(&mut self, old: String, new: String, plan: Option<Plan>) {
        let planned = plan.iter().flat_map(|p| p.files.iter().map(|f| f.path.clone())).collect();
        self.search_old_name_in(old, new, plan, planned);
    }

    /// The search: the open preview gets what it finds (`plan` None), or the plan decides.
    fn search_old_name_in(&mut self, old: String, new: String, plan: Option<Plan>, planned: Vec<PathBuf>) {
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let open: HashMap<PathBuf, String> = self.docs.iter().filter(|d| d.media.is_none()).map(|d| (d.path.clone(), d.buffer.text())).collect();
        self.spawn(move |tx, _| {
            let mut paths = root.map(|r| text_files(&r)).unwrap_or_default();
            for path in planned.into_iter().chain(open.keys().cloned()) {
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
            let texts: Vec<(PathBuf, String)> = paths
                .into_iter()
                .filter_map(|path| {
                    let text = open.get(&path).cloned().or_else(|| crate::core::textenc::read_string(&path).ok())?;
                    text.contains(old.as_str()).then_some((path, text))
                })
                .collect();
            let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| match plan {
                // Nothing to choose: applied at once (and checked).
                Some(mut plan) => {
                    plan.add_text_occurrences(&old, &new, texts);
                    let left = plan.files.iter().flat_map(|f| &f.changes).any(|c| c.origin != Origin::Server);
                    if left || !plan.problems.is_empty() {
                        app.open_rename_preview(plan, old, new, false);
                    } else {
                        app.apply_refactor_plan(plan, Some((old, new)), None);
                    }
                }
                None => {
                    if let Some(Dialog::RefactorPreview(preview)) = &mut app.dialog {
                        if preview.rename.as_ref() == Some(&(old.clone(), new.clone())) {
                            preview.plan.add_text_occurrences(&old, &new, texts);
                            preview.searching = false;
                            preview.folded.retain(|(text, _)| !text);
                        }
                    }
                }
            })));
        });
    }

    /// Applies the changes ticked, file by file; a file that changed since the preview is left
    /// as it is. Ctrl+Z undoes them all (`undo_refactoring`). A rename is checked afterwards.
    pub(super) fn apply_refactor_plan(&mut self, plan: Plan, rename: Option<(String, String)>, then: Option<(ServerKind, serde_json::Value)>) {
        let title = match &rename {
            Some((old, new)) => trf("Rename '{0}' to '{1}'", &[old, new]),
            None => tr("Refactoring").to_string(),
        };
        let Written { count, files, problems } = self.write_plan(&plan, &title);
        // The keyboard back to the code: Ctrl+Z undoes the refactoring at once.
        if let Some(doc) = self.docs.get_mut(self.active) {
            doc.request_focus = true;
        }
        if let Some((kind, command)) = then {
            if let Some(client) = self.client(kind) {
                let id = client.execute_command(&command);
                self.pending.insert((kind, id), super::app::Pending::Command);
            }
        }
        for problem in &problems {
            self.tools_log.push((problem.clone(), crate::core::build::OutputKind::Warning));
        }
        // The check: is any occurrence of the old name left where it should have changed?
        let left = match &rename {
            Some((old, _)) => refactorplan::verify(old, &plan, &|p| self.text_of(p)),
            None => Vec::new(),
        };
        let summary = trf("{0} change(s) in {1} file(s).", &[&count.to_string(), &files.to_string()]);
        if !left.is_empty() {
            let (old, new) = rename.clone().unwrap_or_default();
            let items = self.occurrences(&old, left.iter().map(|(p, _, _)| p.clone()).collect());
            let title = trf("'{0}' left after the rename to '{1}'", &[&old, &new]);
            self.error(trf("{0} Check: '{1}' is still where it should have changed, in {2} file(s) — see Usages.", &[&summary, &old, &left.len().to_string()]));
            self.usages = (title.clone(), items.clone());
            self.show_usages(title, items, None);
        } else if !problems.is_empty() {
            self.error(trf("{0} {1} change(s) could not be made — see the Tools window.", &[&summary, &problems.len().to_string()]));
        } else if rename.is_some() {
            self.toast(trf("{0} Checked: no occurrence that should change is left.", &[&summary]), None);
        } else {
            self.toast(summary, None);
        }
    }

    /// Writes the changes ticked of a plan: in the open tabs as one undo step each (tagged with
    /// the refactoring), in the other files on disk; remembered so that Ctrl+Z undoes them all.
    pub(super) fn write_plan(&mut self, plan: &Plan, title: &str) -> Written {
        let id = self.journal.next_id();
        let time = self.ctx.input(|i| i.time);
        let mut record = Record { id, title: title.to_string(), docs: Vec::new(), disk: Vec::new(), time, undone: false };
        let mut problems = plan.problems.clone();
        let mut written = Vec::new();
        let (mut count, mut files) = (0, 0);
        for file in &plan.files {
            let mut selected: Vec<&Change> = file.changes.iter().filter(|c| c.selected).collect();
            if selected.is_empty() {
                continue;
            }
            selected.sort_by(|a, b| b.range.start.cmp(&a.range.start));
            let name = file.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match self.doc_index(&file.path) {
                Some(index) => {
                    let doc = &mut self.docs[index];
                    if doc.buffer.text() != file.text {
                        problems.push(trf("{0} changed since the preview: left as it is.", &[&name]));
                        continue;
                    }
                    let before = doc.sel;
                    doc.buffer.begin(before);
                    for change in &selected {
                        doc.buffer.replace(change.range.clone(), &change.new_text);
                    }
                    let caret = crate::core::buffer::Selection::caret(before.head.min(doc.buffer.len_chars()));
                    doc.buffer.commit(caret, false);
                    doc.buffer.tag_last(id);
                    doc.sel = caret;
                    record.docs.push((file.path.clone(), file.text.clone(), doc.buffer.text()));
                }
                None => {
                    let raw = crate::core::textenc::read_string(&file.path).unwrap_or_default();
                    if refactorplan::normalize(raw.clone()).0 != file.text {
                        problems.push(trf("{0} changed since the preview: left as it is.", &[&name]));
                        continue;
                    }
                    let after = file.text_to_write();
                    if let Err(error) = crate::core::textenc::write_string(&file.path, &after) {
                        problems.push(trf("{0} cannot be written: {1}", &[&name, &error.to_string()]));
                        continue;
                    }
                    record.disk.push((file.path.clone(), Some(raw), Some(after)));
                    written.push(file.path.clone());
                }
            }
            count += selected.len();
            files += 1;
        }
        if !written.is_empty() {
            self.files_changed(&written);
        }
        if count > 0 {
            self.journal.push(record);
        }
        Written { count, files, problems }
    }

    /// Ctrl+Z (or Ctrl+Y, `redo`) on the step of a refactoring: undoes (redoes) it in every file
    /// it changed, open or not, as Rider does. False when the active tab's step is not one.
    pub(super) fn undo_refactoring(&mut self, redo: bool) -> bool {
        let Some(doc) = self.docs.get(self.active) else { return false };
        let step = if redo { doc.buffer.redo_tag() } else { doc.buffer.undo_tag() };
        let record = if step != 0 {
            self.journal.records.iter().find(|r| r.id == step && r.undone == redo).cloned()
        } else if redo {
            // A change of files not open only, undone last: redone when this tab has nothing to redo.
            self.journal.records.iter().rev().find(|r| r.undone).filter(|r| r.docs.is_empty() && !doc.buffer.can_redo()).cloned()
        } else {
            // The last change, of files not open only, when this tab was not edited since.
            self.journal.records.iter().rev().find(|r| !r.undone).filter(|r| r.docs.is_empty() && r.time > doc.last_edit_time).cloned()
        };
        let Some(record) = record else { return false };
        let tag = record.id;
        let mut problems = Vec::new();
        let mut changed = Vec::new();
        let mut files = 0;
        let name = |path: &Path| path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        for (path, before, after) in &record.docs {
            let (from, to) = if redo { (before, after) } else { (after, before) };
            match self.doc_index(path) {
                Some(index) => {
                    let doc = &mut self.docs[index];
                    let step = if redo { doc.buffer.redo_tag() } else { doc.buffer.undo_tag() };
                    if step != tag {
                        problems.push(trf("{0} was edited since: its part was left.", &[&name(path)]));
                        continue;
                    }
                    if redo {
                        doc.redo();
                    } else {
                        doc.undo();
                    }
                    // Back to what the file holds: not shown as modified.
                    let on_disk = crate::core::textenc::read_string(path).ok().map(|t| refactorplan::normalize(t).0);
                    if on_disk.as_deref() == Some(doc.buffer.text().as_str()) {
                        doc.buffer.mark_saved();
                    }
                    files += 1;
                }
                // The tab was closed since: its file on disk, when it holds what the refactoring left.
                None => {
                    let raw = crate::core::textenc::read_string(path).unwrap_or_default();
                    let (text, crlf, bom) = refactorplan::normalize(raw);
                    if text != *from || crate::core::textenc::write_string(path, refactorplan::to_disk(to, crlf, bom)).is_err() {
                        problems.push(trf("{0} was edited since: its part was left.", &[&name(path)]));
                        continue;
                    }
                    changed.push(path.clone());
                    files += 1;
                }
            }
        }
        for (path, before, after) in &record.disk {
            let (from, to) = if redo { (before, after) } else { (after, before) };
            let current = crate::core::textenc::read_string(path).ok();
            let done = current == *from
                && match to {
                    Some(text) => self.write_file(path, text).is_ok(),
                    None => std::fs::remove_file(path).is_ok(),
                };
            if !done {
                problems.push(trf("{0} was edited since: its part was left.", &[&name(path)]));
                continue;
            }
            changed.push(path.clone());
            files += 1;
        }
        if let Some(entry) = self.journal.records.iter_mut().find(|r| r.id == tag) {
            entry.undone = !redo;
        }
        if !changed.is_empty() {
            self.files_changed(&changed);
        }
        for problem in &problems {
            self.tools_log.push((problem.clone(), crate::core::build::OutputKind::Warning));
        }
        let done = if redo { trf("Redone: {0} ({1} file(s)).", &[&record.title, &files.to_string()]) } else { trf("Undone: {0} ({1} file(s)).", &[&record.title, &files.to_string()]) };
        if problems.is_empty() {
            self.toast(done, None);
        } else {
            self.error(trf("{0} {1} file(s) were edited since and kept as they are — see the Tools window.", &[&done, &problems.len().to_string()]));
        }
        true
    }

    /// Remembers a change NextIDE made outside a plan (a file created, a tool's rewrite) so that
    /// Ctrl+Z undoes it: the open tabs whose last step belongs to it, with their text before,
    /// and the files on disk, before and after (None: no file).
    pub(super) fn journal_changes(&mut self, title: &str, tabs: Vec<(PathBuf, String)>, disk: Vec<(PathBuf, Option<String>, Option<String>)>) {
        if tabs.is_empty() && disk.is_empty() {
            return;
        }
        let id = self.journal.next_id();
        let time = self.ctx.input(|i| i.time);
        let mut record = Record { id, title: title.to_string(), docs: Vec::new(), disk, time, undone: false };
        for (path, before) in tabs {
            if let Some(index) = self.doc_index(&path) {
                self.docs[index].buffer.tag_last(id);
                record.docs.push((path, before, self.docs[index].buffer.text()));
            }
        }
        self.journal.push(record);
    }

    /// Changes a file as one step Ctrl+Z undoes: in its tab when it is open (saved too when it
    /// was), else on disk. `text` with `\n` line endings.
    pub(super) fn change_file(&mut self, path: &Path, text: &str, title: &str) -> Result<(), String> {
        match self.doc_index(path) {
            Some(index) => {
                let before = self.docs[index].buffer.text();
                let saved = !self.docs[index].buffer.is_modified();
                self.replace_doc_text(index, text);
                if saved {
                    self.write_doc(index);
                }
                self.journal_changes(title, vec![(path.to_path_buf(), before)], Vec::new());
            }
            None => {
                let raw = crate::core::textenc::read_string(path).ok();
                let (_, crlf, bom) = refactorplan::normalize(raw.clone().unwrap_or_default());
                let after = refactorplan::to_disk(text, crlf, bom);
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                crate::core::textenc::write_string(path, &after).map_err(|e| trf("{0} could not be written: {1}", &[&path.display().to_string(), &e.to_string()]))?;
                self.journal_changes(title, Vec::new(), vec![(path.to_path_buf(), raw, Some(after))]);
                self.files_changed(&[path.to_path_buf()]);
            }
        }
        Ok(())
    }

    /// Writes a file NextIDE changes itself (its tab, if open and not edited, follows).
    pub(super) fn write_file(&mut self, path: &Path, raw: &str) -> std::io::Result<()> {
        crate::core::textenc::write_string(path, raw)?;
        if let Some(index) = self.doc_index(path).filter(|i| !self.docs[*i].buffer.is_modified()) {
            let (text, _, _) = refactorplan::normalize(raw.to_string());
            self.replace_doc_text(index, &text);
            self.docs[index].buffer.mark_saved();
        }
        Ok(())
    }

    /// The occurrences of a name in files, for the Usages window.
    fn occurrences(&self, name: &str, paths: Vec<PathBuf>) -> Vec<Usage> {
        let mut items = Vec::new();
        for path in paths {
            let Some((text, _, _)) = self.text_of(&path).map(refactorplan::normalize) else { continue };
            let buffer = crate::core::buffer::Buffer::from_text(&text);
            for range in refactorplan::whole_words(&text, name) {
                let (line, column) = buffer.line_col(range.start);
                items.push(Usage { path: path.clone(), line: line + 1, column, length: range.len(), text: buffer.line(line).trim_end().to_string() });
            }
        }
        items
    }

    /// Opens the rename field under the symbol at the caret.
    pub(super) fn start_inline_rename(&mut self, index: usize, word: std::ops::Range<usize>) {
        let Some(doc) = self.docs.get(index) else { return };
        let original = doc.buffer.slice(word.clone());
        let anchor = doc.caret_rect().map(|r| pos2(r.left() - 12.0, r.bottom() + 4.0)).unwrap_or_else(|| self.ctx.content_rect().center());
        self.inline_rename = Some(InlineRename { path: doc.path.clone(), at: word.start, name: original.clone(), original, anchor, fresh: true });
    }

    /// The rename field, while it is open.
    pub(super) fn inline_rename_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut rename) = self.inline_rename.take() else { return };
        let c = th.c;
        let ctx = ui.ctx().clone();
        let field = egui::Id::unique("inline-rename-field");
        let mut keep = true;
        let mut submit: Option<bool> = None;
        let valid = {
            let name = rename.name.trim();
            !name.is_empty() && name != rename.original && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '@') && !name.chars().next().is_some_and(|ch| ch.is_ascii_digit())
        };
        let area = egui::Area::new(egui::Id::unique("inline-rename")).order(egui::Order::Foreground).fixed_pos(rename.anchor).show(&ctx, |ui| {
            egui::Frame::NONE
                .fill(c.surface_container_high)
                .stroke(egui::Stroke::new(1.0, if valid || rename.name == rename.original { c.primary } else { c.error }))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .shadow(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(90) })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let response = ui.add(egui::TextEdit::singleline(&mut rename.name).id(field).font(widgets::mono(13.5)).desired_width(280.0));
                    if rename.fresh {
                        // The name selected, to type the new one over it.
                        response.request_focus();
                        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), field) {
                            let end = egui::text::CCursor::new(rename.name.chars().count());
                            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), end)));
                            state.store(ui.ctx(), field);
                        }
                        rename.fresh = false;
                    }
                    let (enter, shift, escape) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.modifiers.shift, i.key_pressed(egui::Key::Escape)));
                    if escape {
                        keep = false;
                    } else if enter && (response.lost_focus() || response.has_focus()) {
                        if valid {
                            submit = Some(shift);
                        } else if rename.name.trim() == rename.original {
                            keep = false;
                        } else {
                            response.request_focus();
                        }
                    }
                    let hint = if !valid && rename.name.trim() != rename.original { tr("Not a valid name.") } else { tr("Enter: rename · Shift+Enter: preview") };
                    widgets::text(ui, hint, widgets::small(), if !valid && rename.name.trim() != rename.original { c.error } else { c.outline });
                });
        });
        // A click elsewhere closes it.
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p)));
        if outside {
            keep = false;
        }
        if let Some(preview) = submit {
            self.rename_symbol(&rename.path.clone(), rename.at, rename.name.trim(), preview);
            keep = false;
        }
        if keep {
            self.inline_rename = Some(rename);
        } else if let Some(index) = self.doc_index(&rename.path) {
            // The keyboard back to the code (Ctrl+Z, typing).
            self.docs[index].request_focus = true;
        }
    }

    /// The preview dialog's content.
    pub(super) fn refactor_preview_ui(&mut self, ui: &mut Ui, th: &Theme, preview: &mut RefactorPreview) -> Outcome {
        let c = th.c;
        let mut outcome = Outcome::Keep;
        let width = (ui.ctx().content_rect().width() - 120.0).clamp(620.0, 980.0);
        ui.set_width(width);
        super::dialogs::dialog_title(ui, th, icons::MANAGE_SEARCH, &trf("Refactoring preview: {0}", &[&preview.title]));
        // What is going to change, and what the search found.
        let server = preview.plan.count(Origin::Server);
        let server_files = preview.plan.files.iter().filter(|f| f.changes.iter().any(|c| c.origin == Origin::Server)).count();
        let mut summary = trf("{0} change(s) in {1} file(s) by the language server.", &[&server.to_string(), &server_files.to_string()]);
        if let Some((old, _)) = &preview.rename {
            let others = [Origin::Code, Origin::Comment, Origin::String, Origin::OtherFile].map(|o| preview.plan.count(o));
            summary.push(' ');
            if preview.searching {
                summary.push_str(&trf("Searching the solution's files for other occurrences of '{0}'…", &[old]));
            } else if others.iter().sum::<usize>() == 0 {
                summary.push_str(&trf("No other occurrence of '{0}' in the solution's files: nothing is left out.", &[old]));
            } else {
                summary.push_str(&trf(
                    "{0} other occurrence(s) of '{1}' the server does not change: {2} in comments, {3} in strings, {4} in other files, {5} of another symbol with the same name. Tick those to change too.",
                    &[&others.iter().sum::<usize>().to_string(), old, &others[1].to_string(), &others[2].to_string(), &others[3].to_string(), &others[0].to_string()],
                ));
            }
        }
        ui.add(egui::Label::new(egui::RichText::new(summary).font(widgets::body()).color(c.on_surface_variant)).wrap());
        for problem in preview.plan.problems.iter().take(4) {
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::WARNING, 15.0, c.warning);
                ui.add(egui::Label::new(egui::RichText::new(problem).font(widgets::small()).color(c.warning)).wrap());
            });
        }
        ui.add_space(4.0);

        // The list.
        let rows = preview.rows();
        let tallest = (ui.ctx().content_rect().height() * 0.42).clamp(160.0, 420.0);
        let height = (rows.len() as f32 * (widgets::dense(26.0) + ui.spacing().item_spacing.y) + 4.0).min(tallest);
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let row_height = widgets::dense(26.0);
        let mut toggle: Option<Row> = None;
        let mut fold: Option<(bool, usize)> = None;
        let mut open: Option<(PathBuf, usize, usize)> = None;
        egui::Frame::NONE.fill(c.surface_container_low).corner_radius(CornerRadius::same(10)).inner_margin(6.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().id_salt("refactor-preview").max_height(height).min_scrolled_height(height).auto_shrink([false, false]).show_rows(ui, row_height, rows.len(), |ui, range| {
                for &row in &rows[range] {
                    let selected = matches!(row, Row::Change(f, ch) if preview.focus == Some((f, ch)));
                    let (rect, response) = widgets::row(ui, th, ("refactor-row", row_key(row)), 26.0, selected);
                    let mid = rect.center().y;
                    match row {
                        Row::Group(text) => {
                            let title = if text { tr("NOT CHANGED BY THE LANGUAGE SERVER — TICK TO CHANGE") } else { tr("CHANGES") };
                            ui.painter().text(pos2(rect.left() + 8.0, mid), egui::Align2::LEFT_CENTER, title, widgets::label_small(), if text { c.tertiary } else { c.primary });
                        }
                        Row::File(text, f) => {
                            let file = &preview.plan.files[f];
                            let mine: Vec<&Change> = file.changes.iter().filter(|ch| (ch.origin != Origin::Server) == text).collect();
                            let ticked = mine.iter().filter(|ch| ch.selected).count();
                            let x = rect.left() + 6.0;
                            let folded = preview.folded.contains(&(text, f));
                            ui.painter().text(pos2(x + 6.0, mid), egui::Align2::CENTER_CENTER, if folded { icons::CHEVRON_RIGHT } else { icons::EXPAND_MORE }, widgets::icon_font(16.0), c.outline);
                            let glyph = if ticked == mine.len() { icons::CHECK_BOX } else { icons::CHECK_BOX_OUTLINE_BLANK };
                            ui.painter().text(pos2(x + 28.0, mid), egui::Align2::CENTER_CENTER, glyph, widgets::icon_font(18.0), if ticked > 0 { c.primary } else { c.outline });
                            if ticked > 0 && ticked < mine.len() {
                                // Some ticked: a bar in the box.
                                ui.painter().rect_filled(egui::Rect::from_center_size(pos2(x + 28.0, mid), vec2(8.0, 2.5)), CornerRadius::same(1), c.primary);
                            }
                            super::fileicons::paint(ui.painter(), pos2(x + 50.0, mid), 15.0, &file.path, false);
                            let name = file.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                            let used = widgets::paint_text_clipped(ui, pos2(x + 64.0, mid), rect.width() * 0.4, &name, FontId::new(13.0, super::theme::medium()), c.on_surface);
                            let folder = file.path.parent().map(|p| root.as_ref().and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p).display().to_string()).unwrap_or_default();
                            let detail = format!("{}  ·  {}", folder, trf("{0} of {1}", &[&ticked.to_string(), &mine.len().to_string()]));
                            widgets::paint_text_clipped(ui, pos2(x + 74.0 + used, mid), rect.right() - x - 84.0 - used, &detail, widgets::small(), c.outline);
                            if response.clicked() {
                                match response.interact_pointer_pos() {
                                    Some(p) if p.x < x + 16.0 => fold = Some((text, f)),
                                    _ if response.interact_pointer_pos().is_some_and(|p| p.x < x + 40.0) => toggle = Some(row),
                                    _ => fold = Some((text, f)),
                                }
                            }
                        }
                        Row::Change(f, ch) => {
                            let file = &preview.plan.files[f];
                            let change = &file.changes[ch];
                            let x = rect.left() + 30.0;
                            ui.painter().text(pos2(x + 4.0, mid), egui::Align2::CENTER_CENTER, if change.selected { icons::CHECK_BOX } else { icons::CHECK_BOX_OUTLINE_BLANK }, widgets::icon_font(17.0), if change.selected { c.primary } else { c.outline });
                            let number = format!("{:>5}", change.line + 1);
                            ui.painter().text(pos2(x + 18.0, mid), egui::Align2::LEFT_CENTER, number, widgets::mono(12.0), c.outline);
                            let mut right = rect.right() - 8.0;
                            if change.origin != Origin::Server {
                                let label = tr(change.origin.label());
                                let galley = ui.painter().layout_no_wrap(label.to_string(), widgets::small(), c.on_tertiary_container);
                                let badge = egui::Rect::from_min_size(pos2(right - galley.size().x - 10.0, mid - 9.0), vec2(galley.size().x + 10.0, 18.0));
                                ui.painter().rect_filled(badge, CornerRadius::same(5), c.tertiary_container);
                                ui.painter().galley(pos2(badge.left() + 5.0, mid - galley.size().y / 2.0), galley, c.on_tertiary_container);
                                right = badge.left() - 8.0;
                            }
                            let job = change_line(th, change, right - x - 70.0);
                            let galley = ui.painter().layout_job(job);
                            ui.painter().galley(pos2(x + 66.0, mid - galley.size().y / 2.0), galley, c.on_surface);
                            if response.clicked() {
                                if response.interact_pointer_pos().is_some_and(|p| p.x < x + 14.0) {
                                    toggle = Some(row);
                                } else {
                                    preview.focus = Some((f, ch));
                                }
                            }
                            if response.double_clicked() {
                                open = Some((file.path.clone(), change.line + 1, change.in_line.start));
                            }
                        }
                    }
                }
            });
        });
        match toggle {
            Some(Row::Change(f, ch)) => {
                let change = &mut preview.plan.files[f].changes[ch];
                change.selected = !change.selected;
            }
            Some(Row::File(text, f)) => {
                let changes = &mut preview.plan.files[f].changes;
                let all = changes.iter().filter(|ch| (ch.origin != Origin::Server) == text).all(|ch| ch.selected);
                for change in changes.iter_mut().filter(|ch| (ch.origin != Origin::Server) == text) {
                    change.selected = !all;
                }
            }
            _ => {}
        }
        if let Some(key) = fold {
            if !preview.folded.remove(&key) {
                preview.folded.insert(key);
            }
        }
        if let Some((path, line, column)) = open {
            self.open_at(&path, line, column, 0);
        }

        // The change chosen, in its surroundings.
        if let Some((f, ch)) = preview.focus {
            if let Some(file) = preview.plan.files.get(f) {
                if let Some(change) = file.changes.get(ch) {
                    ui.add_space(4.0);
                    surroundings(ui, th, &file.text, change);
                }
            }
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            widgets::text(ui, "Show this preview", widgets::small(), c.on_surface_variant);
            let mode = self.preview_mode();
            let labels: Vec<(&str, &str)> = PreviewMode::ALL.iter().map(|m| ("", m.title())).collect();
            if let Some(index) = widgets::segmented(ui, th, &labels, PreviewMode::ALL.iter().position(|m| *m == mode).unwrap_or(0)) {
                self.set_preview_mode(PreviewMode::ALL[index]);
            }
            if preview.searching {
                ui.add(egui::Spinner::new().size(14.0).color(c.primary));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (count, files) = preview.plan.selected();
                let label = trf("Do refactor: {0} change(s) in {1} file(s)", &[&count.to_string(), &files.to_string()]);
                let enabled = count > 0;
                if ui.add_enabled_ui(enabled, |ui| widgets::button(ui, th, widgets::Btn::Filled, Some(icons::CHECK), &label)).inner.clicked() {
                    outcome = Outcome::Apply;
                }
                if widgets::button(ui, th, widgets::Btn::Text, None, "Cancel").clicked() {
                    outcome = Outcome::Cancel;
                }
            });
        });
        outcome
    }
}

fn row_key(row: Row) -> (u8, bool, usize, usize) {
    match row {
        Row::Group(text) => (0, text, 0, 0),
        Row::File(text, f) => (1, text, f, 0),
        Row::Change(f, c) => (2, false, f, c),
    }
}

/// A change's line: the old text struck through, the new one beside it, cut to `width`.
fn change_line(th: &Theme, change: &Change, width: f32) -> egui::text::LayoutJob {
    let c = th.c;
    let font = widgets::mono(12.5);
    let chars: Vec<char> = change.line_text.chars().collect();
    let start = change.in_line.start.min(chars.len());
    let end = change.in_line.end.clamp(start, chars.len());
    // The indentation goes, and what is far before the change.
    let indent = chars.iter().take_while(|ch| ch.is_whitespace()).count().min(start);
    let lead = if start - indent > 60 { start - 50 } else { indent };
    let text = |range: std::ops::Range<usize>| chars[range].iter().collect::<String>();
    let plain = |color: Color32| egui::TextFormat { font_id: font.clone(), color, ..Default::default() };
    let mut job = egui::text::LayoutJob::default();
    if lead > indent {
        job.append("…", 0.0, plain(c.outline));
    }
    job.append(&text(lead..start), 0.0, plain(c.on_surface_variant));
    let old = text(start..end);
    if !old.is_empty() {
        job.append(&old, 0.0, egui::TextFormat { strikethrough: egui::Stroke::new(1.0, c.error), color: c.error, background: Theme::alpha(c.error, 0.12), ..plain(c.error) });
    }
    let new = change.new_text.lines().next().unwrap_or("").to_string() + if change.new_text.contains('\n') { " …" } else { "" };
    if !new.is_empty() {
        job.append(&new, 0.0, egui::TextFormat { background: Theme::alpha(c.success, 0.18), ..plain(c.success) });
    }
    job.append(&text(end..chars.len()), 0.0, plain(c.on_surface_variant));
    job.wrap = egui::text::TextWrapping { max_width: width.max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    job
}

/// The lines around a change: before (−) and after (+) it.
fn surroundings(ui: &mut Ui, th: &Theme, text: &str, change: &Change) {
    let c = th.c;
    let lines: Vec<&str> = text.lines().collect();
    let from = change.line.saturating_sub(2);
    let to = (change.line + 3).min(lines.len());
    let chars: Vec<char> = change.line_text.chars().collect();
    let start = change.in_line.start.min(chars.len());
    let end = change.in_line.end.clamp(start, chars.len());
    let after: String = chars[..start].iter().collect::<String>() + &change.new_text + &chars[end..].iter().collect::<String>();
    egui::Frame::NONE.fill(c.surface_container_lowest).stroke(egui::Stroke::new(1.0, c.outline_variant)).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 1.0;
        let line = |ui: &mut Ui, number: Option<usize>, sign: &str, text: &str, color: Color32, fill: Option<Color32>| {
            let row = format!("{:>5} {sign} {}", number.map(|n| n.to_string()).unwrap_or_default(), text.trim_end());
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
            if let Some(fill) = fill {
                ui.painter().rect_filled(rect, CornerRadius::same(3), fill);
            }
            widgets::paint_text_clipped(ui, pos2(rect.left() + 4.0, rect.center().y), rect.width() - 8.0, &row, widgets::mono(12.0), color);
        };
        for n in from..to {
            if n == change.line {
                line(ui, Some(n + 1), "−", lines.get(n).copied().unwrap_or(""), c.error, Some(Theme::alpha(c.error, 0.10)));
                for (k, added) in after.split('\n').enumerate() {
                    line(ui, if k == 0 { Some(n + 1) } else { None }, "+", added, c.success, Some(Theme::alpha(c.success, 0.12)));
                }
            } else {
                line(ui, Some(n + 1), " ", lines.get(n).copied().unwrap_or(""), c.on_surface_variant, None);
            }
        }
    });
}

/// The solution's text files a name can be written in (sources, markup, configuration,
/// documentation), build output and dependencies left out.
fn text_files(root: &Path) -> Vec<PathBuf> {
    const EXTENSIONS: &[&str] = &[
        "cs", "csx", "fs", "fsx", "vb", "razor", "cshtml", "xaml", "axaml", "json", "xml", "config", "resx", "csproj", "fsproj", "vbproj", "props", "targets", "md", "txt", "yml", "yaml", "sql", "http", "proto", "html", "js", "ts", "tsx", "jsx", "go", "rs", "py", "java", "kt", "cpp", "cc", "c", "h", "hpp",
    ];
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !name.starts_with('.') && !matches!(name.as_str(), "bin" | "obj" | "node_modules" | "target" | "packages" | "dist" | "out") {
                    stack.push(entry.path());
                }
            } else if kind.is_file() {
                let path = entry.path();
                let wanted = path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
                if wanted && entry.metadata().is_ok_and(|m| m.len() < 2_000_000) {
                    found.push(path);
                    if found.len() >= 30_000 {
                        return found;
                    }
                }
            }
        }
    }
    found
}
