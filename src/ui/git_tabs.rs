//! Git views opened as tabs of the editor area: the diff of a file (unified or side by side,
//! syntax colours, changed words, stage / unstage / discard per hunk or per line), the blame
//! of a file, its history, and the full commit log. Each tab is a read-only document whose
//! path is virtual (under `.git/nextide/` of the repository, so it never collides with a real
//! file and keeps the file's icon); its content lives in `GitView::tabs`.
//!
//! The diff rendering follows FalconGit's `src/ui/diff_view.rs` (row model, word diff, split
//! pairing, line selection), painted with NextIDE's theme and tree-sitter colours.

use super::app::App;
use super::git::{Act, Area, next_id, send};
use super::git_changes::name_of;
use super::git_dialogs::GitDialog;
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::gitbridge::{self, DiffData, Done, Snapshot};
use crate::core::i18n::{tr, trf};
use crate::core::syntax::Token;
use crate::git::diff::{DiffSource, PatchMode};
use crate::git::{FileChange, FileDiff, Hunk, LineKind};
use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub enum GitTab {
    Diff(Box<DiffTab>),
    Blame(Box<super::git_log::BlameTab>),
    History(Box<super::git_log::HistoryTab>),
    Merge(Box<super::git_merge::MergeTab>),
    Log,
}

pub struct DiffTab {
    pub root: PathBuf,
    pub path: String,
    pub old_path: Option<String>,
    pub source: DiffSource,
    /// A change of the working tree: its staged and unstaged sides, and the staging actions.
    pub working: bool,
    /// What the diff compares ("Working tree", "abc1234 Fix the parser").
    pub detail: String,
    pub data: Option<Arc<DiffData>>,
    pub error: Option<String>,
    pub generation: u64,
    pub split: bool,
    pub whole_file: bool,
    /// Selected changed lines: (hunk, line in hunk).
    pub selected: HashSet<(usize, usize)>,
    pub anchor: Option<(usize, usize)>,
    /// The change is not in the working tree any more (committed or discarded).
    pub gone: bool,
}

impl DiffTab {
    pub fn staged(&self) -> bool {
        self.source == DiffSource::Staged
    }
}

/// The virtual path of a Git tab: `<repo>/.git/nextide/<kind>/<file>`.
pub(super) fn tab_path(root: &Path, kind: &str, file: &str) -> PathBuf {
    root.join(".git").join("nextide").join(kind).join(file)
}

#[derive(Clone, Copy)]
enum URow {
    Header(usize),
    Line(usize, usize),
}

#[derive(Clone, Copy)]
enum SRow {
    Header(usize),
    Pair(Option<(usize, usize)>, Option<(usize, usize)>),
}

impl App {
    /// Opens (or focuses) a Git tab in the editor area.
    pub(super) fn git_open_tab(&mut self, path: PathBuf, title: String, tab: GitTab) {
        if let Some(index) = self.docs.iter().position(|d| d.path == path) {
            self.active = index;
            self.git.tabs.insert(path, tab);
            return;
        }
        let mut doc = super::editor::Doc::from_text(&path, "");
        doc.read_only = true;
        doc.name = title;
        self.git.tabs.insert(path, tab);
        self.docs.push(doc);
        self.active = self.docs.len() - 1;
    }

    /// The diff of a changed file of the working tree. `preview`: replaces the diff tab opened
    /// by the previous single click, if it is still a preview.
    pub(super) fn git_open_change(&mut self, area: Area, file: &FileChange, preview: bool) {
        let Some(root) = self.git.root.clone() else { return };
        let path = tab_path(&root, "changes", &file.path);
        let staged = area == Area::Staged;
        if let Some(GitTab::Diff(tab)) = self.git.tabs.get_mut(&path) {
            let source = if staged { DiffSource::Staged } else { DiffSource::Unstaged };
            if tab.source != source {
                tab.source = source;
                tab.data = None;
                tab.selected.clear();
            }
            if let Some(index) = self.docs.iter().position(|d| d.path == path) {
                self.active = index;
            }
            if !preview && self.git.preview_tab.as_ref() == Some(&path) {
                self.git.preview_tab = None;
            }
            self.git_load_diff(&path);
            return;
        }
        if preview {
            if let Some(old) = self.git.preview_tab.take() {
                if let Some(index) = self.docs.iter().position(|d| d.path == old) {
                    self.close_doc(index);
                }
            }
            self.git.preview_tab = Some(path.clone());
        }
        let tab = DiffTab {
            root,
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            source: if staged { DiffSource::Staged } else { DiffSource::Unstaged },
            working: true,
            detail: "Working tree".into(),
            data: None,
            error: None,
            generation: 0,
            split: self.db.setting_bool(KEY_SPLIT, false),
            whole_file: false,
            selected: HashSet::new(),
            anchor: None,
            gone: false,
        };
        self.git_open_tab(path.clone(), trf("{0} (changes)", &[name_of(&file.path)]), GitTab::Diff(Box::new(tab)));
        self.git_load_diff(&path);
    }

    /// The diff of a file in a commit (against its first parent).
    pub(super) fn git_open_commit_file(&mut self, oid: git2::Oid, summary: &str, file: &FileChange) {
        let Some(root) = self.git.root.clone() else { return };
        let short = gitbridge::short(oid);
        let path = tab_path(&root, &short, &file.path);
        let tab = DiffTab {
            root,
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            source: DiffSource::Commit(oid),
            working: false,
            detail: format!("{short} {summary}"),
            data: None,
            error: None,
            generation: 0,
            split: self.db.setting_bool(KEY_SPLIT, false),
            whole_file: false,
            selected: HashSet::new(),
            anchor: None,
            gone: false,
        };
        self.git_open_tab(path.clone(), format!("{} ({short})", name_of(&file.path)), GitTab::Diff(Box::new(tab)));
        self.git_load_diff(&path);
    }

    pub(super) fn git_open_log_tab(&mut self) {
        let Some(root) = self.git.root.clone() else { return };
        self.git_open_tab(tab_path(&root, "log", "Git Log"), tr("Git Log").into(), GitTab::Log);
        self.git_graph_if_needed(false);
    }

    pub(super) fn git_load_diff(&mut self, path: &Path) {
        let Some(GitTab::Diff(tab)) = self.git.tabs.get_mut(path) else { return };
        let generation = next_id();
        tab.generation = generation;
        let (root, source, file, old) = (tab.root.clone(), tab.source.clone(), tab.path.clone(), tab.old_path.clone());
        let context = if tab.whole_file { 1_000_000 } else { 3 };
        let key = path.to_path_buf();
        self.spawn(move |tx, ctx| {
            let result = gitbridge::load_diff(&root, &source, &file, old.as_deref(), context).map_err(|e| format!("{e:#}"));
            send(tx, ctx, move |app| {
                let Some(GitTab::Diff(tab)) = app.git.tabs.get_mut(&key) else { return };
                if tab.generation != generation {
                    return;
                }
                match result {
                    Ok(data) => {
                        // Keep the selected lines when the diff did not change.
                        let same = tab.data.as_ref().is_some_and(|old| same_hunks(&old.file, &data.file));
                        if !same {
                            tab.selected.clear();
                            tab.anchor = None;
                        }
                        tab.data = Some(Arc::new(data));
                        tab.error = None;
                    }
                    Err(error) => tab.error = Some(error),
                }
            });
        });
    }

    /// The working tree changed: working-tree diffs follow their file (staged ↔ unstaged) and
    /// are read again.
    pub(super) fn git_reload_tabs(&mut self, snap: &Snapshot) {
        let mut reload = Vec::new();
        for (path, tab) in self.git.tabs.iter_mut() {
            match tab {
                GitTab::Diff(tab) if tab.working => {
                    let unstaged = snap.status.unstaged.iter().find(|f| f.path == tab.path);
                    let staged = snap.status.staged.iter().find(|f| f.path == tab.path);
                    tab.gone = unstaged.is_none() && staged.is_none();
                    if tab.source == DiffSource::Unstaged && unstaged.is_none() && staged.is_some() {
                        tab.source = DiffSource::Staged;
                    } else if tab.source == DiffSource::Staged && staged.is_none() && unstaged.is_some() {
                        tab.source = DiffSource::Unstaged;
                    }
                    if let Some(f) = staged.filter(|_| tab.staged()).or(unstaged) {
                        tab.old_path = f.old_path.clone();
                    }
                    reload.push(path.clone());
                }
                GitTab::Blame(_) | GitTab::History(_) | GitTab::Merge(_) | GitTab::Diff(_) | GitTab::Log => {}
            }
        }
        for path in reload {
            self.git_load_diff(&path);
        }
    }

    /// The content of a Git tab of the editor area.
    pub(super) fn git_tab_view(&mut self, ui: &mut Ui, th: &Theme, index: usize) {
        let Some(path) = self.docs.get(index).map(|d| d.path.clone()) else { return };
        let Some(mut tab) = self.git.tabs.remove(&path) else { return };
        let mut acts: Vec<Act> = Vec::new();
        match &mut tab {
            GitTab::Diff(diff) => self.git_diff_view(ui, th, &path, diff, &mut acts),
            GitTab::Blame(blame) => self.git_blame_view(ui, th, blame, &mut acts),
            GitTab::History(history) => self.git_history_view(ui, th, history, &mut acts),
            GitTab::Merge(merge) => self.git_merge_view(ui, th, merge, &mut acts),
            GitTab::Log => {
                if let Some(snap) = self.git.snap.clone() {
                    self.git.history.in_tab = true;
                    self.git_log_page(ui, th, &snap, &mut acts);
                } else {
                    super::panels::empty_state(ui, th, icons::HISTORY, "No repository", "");
                }
            }
        }
        self.git.tabs.entry(path).or_insert(tab);
        for act in acts {
            act(self);
        }
    }

    fn git_diff_view(&mut self, ui: &mut Ui, th: &Theme, path: &Path, tab: &mut DiffTab, acts: &mut Vec<Act>) {
        let c = th.c;
        let busy = self.git.busy();
        let snap = self.git.snap.clone();
        let has_staged = snap.as_ref().is_some_and(|s| s.status.staged.iter().any(|f| f.path == tab.path));
        let has_unstaged = snap.as_ref().is_some_and(|s| s.status.unstaged.iter().any(|f| f.path == tab.path));
        let file_on_disk = tab.root.join(&tab.path);
        let can_stage = tab.working && !tab.gone && tab.data.as_ref().is_some_and(|d| !d.file.binary && !d.file.lossy && !d.file.too_large && !d.file.hunks.is_empty());
        // Toolbar.
        let key = path.to_path_buf();
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 8, top: 4, bottom: 4 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                super::fileicons::paint(ui.painter(), rect.center(), 13.0, &file_on_disk, false);
                let title = match &tab.old_path {
                    Some(old) if old != &tab.path => trf("{0} (renamed from {1})", &[&tab.path, old]),
                    _ => tab.path.clone(),
                };
                widgets::text(ui, title, widgets::label(), c.on_surface);
                if let Some(data) = &tab.data {
                    widgets::text(ui, format!("+{}", data.file.additions), widgets::small(), c.success);
                    widgets::text(ui, format!("−{}", data.file.deletions), widgets::small(), c.error);
                }
                let detail = if !tab.working { tab.detail.as_str() } else if tab.staged() { "Staged changes" } else { "Unstaged changes" };
                widgets::text(ui, detail, widgets::small(), c.outline);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if let Some(choice) = widgets::segmented(ui, th, &[(icons::VIEW_AGENDA, "Unified"), (icons::VERTICAL_SPLIT, "Split")], usize::from(tab.split)) {
                        tab.split = choice == 1;
                        let split = tab.split;
                        acts.push(Box::new(move |app: &mut App| app.db.set_setting_bool(KEY_SPLIT, split)));
                    }
                    if widgets::chip(ui, th, Some(icons::UNFOLD_MORE), "Whole file", tab.whole_file).on_hover_text(tr("Show the whole file around the changes")).clicked() {
                        tab.whole_file = !tab.whole_file;
                        let key = key.clone();
                        acts.push(Box::new(move |app: &mut App| app.git_load_diff(&key)));
                    }
                    if file_on_disk.exists() && widgets::icon_button(ui, th, icons::FILE_OPEN, "Open the file").clicked() {
                        let target = file_on_disk.clone();
                        acts.push(Box::new(move |app: &mut App| {
                            app.open_file(&target);
                        }));
                    }
                    if tab.working && !tab.gone {
                        ui.add_enabled_ui(!busy, |ui| {
                            let paths: Vec<String> = std::iter::once(tab.path.clone()).chain(tab.old_path.clone()).collect();
                            if tab.staged() {
                                if widgets::button(ui, th, Btn::Tonal, Some(icons::REMOVE), "Unstage file").clicked() {
                                    acts.push(Box::new(move |app: &mut App| app.git_unstage(paths)));
                                }
                            } else if widgets::button(ui, th, Btn::Tonal, Some(icons::ADD), "Stage file").clicked() {
                                acts.push(Box::new(move |app: &mut App| app.git_stage(paths)));
                            }
                        });
                        if has_staged && has_unstaged {
                            let current = usize::from(tab.staged());
                            if let Some(choice) = widgets::segmented(ui, th, &[("", "Unstaged"), ("", "Staged")], current) {
                                if choice != current {
                                    tab.source = if choice == 1 { DiffSource::Staged } else { DiffSource::Unstaged };
                                    tab.data = None;
                                    let key = key.clone();
                                    acts.push(Box::new(move |app: &mut App| app.git_load_diff(&key)));
                                }
                            }
                        }
                    }
                });
            });
            // Line staging: a hint, or the actions of the selected lines (same row, so that the
            // diff does not move under the pointer while lines are picked).
            if can_stage && tab.selected.is_empty() {
                ui.horizontal(|ui| {
                    ui.set_height(widgets::dense(28.0));
                    widgets::text(ui, "Click line numbers to pick lines (Shift+click for a range), or use the buttons of each change.", widgets::small(), c.outline);
                });
            } else if can_stage {
                ui.horizontal(|ui| {
                    ui.set_height(widgets::dense(28.0));
                    let n = tab.selected.len();
                    widgets::text(ui, trf("{0} line(s) selected", &[&n.to_string()]), widgets::small(), c.on_surface_variant);
                    ui.add_enabled_ui(!busy, |ui| {
                        if tab.staged() {
                            if widgets::chip(ui, th, Some(icons::REMOVE), "Unstage lines", false).clicked() {
                                acts.push(lines_act(tab, PatchMode::Unstage));
                            }
                        } else {
                            if widgets::chip(ui, th, Some(icons::ADD), "Stage lines", false).clicked() {
                                acts.push(lines_act(tab, PatchMode::Stage));
                            }
                            if widgets::chip(ui, th, Some(icons::UNDO), "Discard lines…", false).clicked() {
                                acts.push(lines_act(tab, PatchMode::Discard));
                            }
                        }
                    });
                    if widgets::chip(ui, th, None, "Clear selection", false).clicked() {
                        tab.selected.clear();
                    }
                });
            }
        });
        widgets::divider(ui, th);
        // Body.
        let Some(data) = tab.data.clone() else {
            match &tab.error {
                Some(error) => super::panels::empty_state(ui, th, icons::ERROR, "The diff cannot be read", error),
                None => super::panels::empty_state(ui, th, icons::HOURGLASS_EMPTY, "Reading the diff…", ""),
            }
            return;
        };
        let file = &data.file;
        if tab.gone {
            super::panels::empty_state(ui, th, icons::CHECK_CIRCLE, "No change left", "This file has no staged or unstaged change any more.");
            return;
        }
        if file.binary {
            return super::panels::empty_state(ui, th, icons::MEMORY, "Binary file", "Its content cannot be compared as text.");
        }
        if file.too_large {
            return super::panels::empty_state(ui, th, icons::WARNING, "File too large", "The diff of files over 8 MB is not shown.");
        }
        if file.hunks.is_empty() && tab.old_path.as_ref().is_some_and(|o| o != &tab.path) {
            return super::panels::empty_state(ui, th, icons::DIFFERENCE, "Renamed", "The file was moved or renamed without changing its content.");
        }
        if file.hunks.is_empty() {
            let detail = if tab.working { "Nothing differs on this side (the change may be staged or unstaged only, or concern the file mode)." } else { "The file mode or its location changed, not its content." };
            return super::panels::empty_state(ui, th, icons::DIFFERENCE, "No textual change", detail);
        }
        if file.lfs_pointer {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                widgets::text(ui, "This file is stored with Git LFS: its pointer is shown.", widgets::small(), c.warning);
            });
        }
        let font = widgets::mono(th.editor_font_size);
        let (row_height, char_width) = ui.ctx().fonts_mut(|f| (f.row_height(&font).ceil() + widgets::code_line_gap() + 2.0, f.glyph_width(&font, 'm')));
        let ctx = RowCtx { th, font, row_height, char_width, can_stage: can_stage && !file.lossy, busy };
        if tab.split {
            split_view(ui, &ctx, tab, &data, acts, &key);
        } else {
            unified_view(ui, &ctx, tab, &data, acts, &key);
        }
    }
}

const KEY_SPLIT: &str = "git.diff.split";

/// Hunks with the same headers and lines (the selection stays meaningful).
fn same_hunks(a: &FileDiff, b: &FileDiff) -> bool {
    a.hunks.len() == b.hunks.len() && a.hunks.iter().zip(&b.hunks).all(|(x, y)| x.header == y.header && x.lines.len() == y.lines.len())
}

/// Stage, unstage or discard the selected lines (hunk after hunk, from the bottom).
fn lines_act(tab: &mut DiffTab, mode: PatchMode) -> Act {
    let selected = std::mem::take(&mut tab.selected);
    let hunks: Vec<Hunk> = tab.data.as_ref().map(|d| d.file.hunks.clone()).unwrap_or_default();
    let path = tab.path.clone();
    let apply = move |app: &mut App| {
        let mut groups: Vec<usize> = selected.iter().map(|(h, _)| *h).collect();
        groups.sort_unstable();
        groups.dedup();
        app.git_op(tr(mode_label(mode, true)), move |repo, _| {
            for h in groups.into_iter().rev() {
                let lines: HashSet<usize> = selected.iter().filter(|(x, _)| *x == h).map(|(_, l)| *l).collect();
                if let Some(hunk) = hunks.get(h) {
                    crate::git::diff::apply_partial(repo, &path, hunk, Some(&lines), mode)?;
                }
            }
            Ok(Done::silent())
        });
    };
    if mode == PatchMode::Discard {
        Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::confirm("Discard the selected lines?", "These changes are removed from the file. This cannot be undone.", "Discard", apply)))
    } else {
        Box::new(apply)
    }
}

fn hunk_act(tab: &DiffTab, hunk: usize, mode: PatchMode) -> Act {
    let Some(hunk) = tab.data.as_ref().and_then(|d| d.file.hunks.get(hunk)).cloned() else { return Box::new(|_: &mut App| {}) };
    let path = tab.path.clone();
    let apply = move |app: &mut App| {
        app.git_op(tr(mode_label(mode, false)), move |repo, _| {
            crate::git::diff::apply_partial(repo, &path, &hunk, None, mode)?;
            Ok(Done::silent())
        });
    };
    if mode == PatchMode::Discard {
        Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::confirm("Discard this change?", "The lines of this hunk come back to their previous content. This cannot be undone.", "Discard", apply)))
    } else {
        Box::new(apply)
    }
}

fn mode_label(mode: PatchMode, lines: bool) -> &'static str {
    match (mode, lines) {
        (PatchMode::Stage, false) => "Stage hunk",
        (PatchMode::Unstage, false) => "Unstage hunk",
        (PatchMode::Discard, false) => "Discard hunk",
        (PatchMode::Stage, true) => "Stage lines",
        (PatchMode::Unstage, true) => "Unstage lines",
        (PatchMode::Discard, true) => "Discard lines",
    }
}

struct RowCtx<'a> {
    th: &'a Theme,
    font: FontId,
    row_height: f32,
    char_width: f32,
    can_stage: bool,
    busy: bool,
}

/// Byte ranges (in `a` and `b`) of the words that differ, for the intra-line highlight.
/// From FalconGit's `word_diff`.
fn word_diff(a: &str, b: &str) -> (Vec<(usize, usize)>, Vec<(usize, usize)>) {
    use similar::{ChangeTag, TextDiff};
    if a.len() > 2000 || b.len() > 2000 {
        return (vec![], vec![]);
    }
    let diff = TextDiff::configure().algorithm(similar::Algorithm::Myers).diff_words(a, b);
    let (mut ra, mut rb) = (Vec::new(), Vec::new());
    let (mut pa, mut pb, mut equal) = (0usize, 0usize, 0usize);
    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                pa += len;
                pb += len;
                equal += len;
            }
            ChangeTag::Delete => {
                ra.push((pa, pa + len));
                pa += len;
            }
            ChangeTag::Insert => {
                rb.push((pb, pb + len));
                pb += len;
            }
        }
    }
    // When almost everything changed, highlighting words is noise.
    if equal * 4 < a.len().min(b.len()) {
        return (vec![], vec![]);
    }
    (ra, rb)
}

/// For each line of a hunk, its counterpart (removed ↔ added) when the runs are adjacent.
fn pairs(hunk: &Hunk) -> Vec<Option<usize>> {
    let mut out = vec![None; hunk.lines.len()];
    let mut i = 0;
    while i < hunk.lines.len() {
        if hunk.lines[i].kind != LineKind::Del {
            i += 1;
            continue;
        }
        let dels = i;
        while i < hunk.lines.len() && hunk.lines[i].kind == LineKind::Del {
            i += 1;
        }
        let adds = i;
        while i < hunk.lines.len() && hunk.lines[i].kind == LineKind::Add {
            i += 1;
        }
        for k in 0..(adds - dels).min(i - adds) {
            out[dels + k] = Some(adds + k);
            out[adds + k] = Some(dels + k);
        }
    }
    out
}

/// A line of code with its syntax colours and the background of changed words.
fn line_job(text: &str, spans: &[(Range<usize>, Token)], words: &[(usize, usize)], th: &Theme, font: &FontId, base: Color32, strong: Color32) -> LayoutJob {
    let text = text.strip_suffix('\r').unwrap_or(text);
    let mut cuts: Vec<usize> = vec![0, text.len()];
    for (range, _) in spans {
        cuts.extend([range.start, range.end]);
    }
    for (a, b) in words {
        cuts.extend([*a, *b]);
    }
    cuts.retain(|x| *x <= text.len() && text.is_char_boundary(*x));
    cuts.sort_unstable();
    cuts.dedup();
    let mut job = LayoutJob::default();
    for w in cuts.windows(2) {
        let (s, e) = (w[0], w[1]);
        if s >= e {
            continue;
        }
        let color = spans.iter().find(|(r, _)| r.start <= s && e <= r.end).map(|(_, t)| th.syntax(*t)).unwrap_or(base);
        let mut format = TextFormat::simple(font.clone(), color);
        if words.iter().any(|(a, b)| *a <= s && e <= *b) {
            format.background = strong;
        }
        job.append(&text[s..e].replace('\t', "    "), 0.0, format);
    }
    job
}

fn max_columns(file: &FileDiff) -> usize {
    file.hunks.iter().flat_map(|h| h.lines.iter()).map(|l| l.content.chars().count() + l.content.matches('\t').count() * 3).max().unwrap_or(0)
}

fn colors(th: &Theme, kind: LineKind) -> (Color32, Color32) {
    match kind {
        LineKind::Add => (Theme::alpha(th.c.success, if th.dark { 0.14 } else { 0.12 }), Theme::alpha(th.c.success, if th.dark { 0.34 } else { 0.28 })),
        LineKind::Del => (Theme::alpha(th.c.error, if th.dark { 0.14 } else { 0.10 }), Theme::alpha(th.c.error, if th.dark { 0.34 } else { 0.26 })),
        _ => (Color32::TRANSPARENT, Color32::TRANSPARENT),
    }
}

fn hunk_header(ui: &mut Ui, ctx: &RowCtx, rect: Rect, tab: &DiffTab, h: usize, buttons: bool, acts: &mut Vec<Act>) {
    let c = ctx.th.c;
    let Some(hunk) = tab.data.as_ref().and_then(|d| d.file.hunks.get(h)) else { return };
    ui.painter().rect_filled(rect, CornerRadius::ZERO, c.surface_container);
    let visible = rect.intersect(ui.clip_rect());
    ui.painter().text(pos2(visible.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, &hunk.header, widgets::mono(ctx.th.editor_font_size - 1.5), c.outline);
    if !(buttons && ctx.can_stage && !ctx.busy) {
        return;
    }
    // Buttons at the right edge of what is visible (the diff scrolls horizontally).
    let mut x = visible.right() - 8.0;
    let mut button = |ui: &mut Ui, text: &str, tip: &str, act: Act, acts: &mut Vec<Act>| {
        let label = tr(text);
        let width = widgets::text_width(ui, label, &widgets::label_small()) + 16.0;
        let r = Rect::from_min_max(pos2(x - width, rect.top() + 2.0), pos2(x, rect.bottom() - 2.0));
        x -= width + 6.0;
        let response = ui.interact(r, ui.scope_id().with(("hunk-button", h, text)), Sense::click());
        let fill = if response.hovered() { c.secondary_container } else { c.surface_container_highest };
        ui.painter().rect_filled(r, CornerRadius::same(widgets::RADIUS_S), fill);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, widgets::label_small(), c.on_secondary_container);
        if response.on_hover_text(tr(tip)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            acts.push(act);
        }
    };
    if tab.staged() {
        button(ui, "Unstage hunk", "Move this change back to the unstaged changes", hunk_act(tab, h, PatchMode::Unstage), acts);
    } else {
        button(ui, "Stage hunk", "Stage only this change", hunk_act(tab, h, PatchMode::Stage), acts);
        button(ui, "Discard", "Undo this change in the file", hunk_act(tab, h, PatchMode::Discard), acts);
    }
}

/// Click (or Shift+click for a range in the same hunk) on the line numbers selects lines.
fn gutter_click(tab: &mut DiffTab, h: usize, l: usize, shift: bool) {
    let Some(hunk) = tab.data.as_ref().and_then(|d| d.file.hunks.get(h)).cloned() else { return };
    let changed = |i: usize| matches!(hunk.lines.get(i).map(|x| x.kind), Some(LineKind::Add | LineKind::Del));
    if !changed(l) {
        return;
    }
    if shift {
        if let Some((ah, al)) = tab.anchor.filter(|(ah, _)| *ah == h) {
            let (a, b) = if al < l { (al, l) } else { (l, al) };
            tab.selected.extend((a..=b).filter(|i| changed(*i)).map(|i| (ah, i)));
            return;
        }
    }
    if !tab.selected.remove(&(h, l)) {
        tab.selected.insert((h, l));
    }
    tab.anchor = Some((h, l));
}

fn unified_view(ui: &mut Ui, ctx: &RowCtx, tab: &mut DiffTab, data: &Arc<DiffData>, acts: &mut Vec<Act>, key: &Path) {
    let c = ctx.th.c;
    let file = &data.file;
    let mut rows: Vec<URow> = Vec::with_capacity(file.hunks.iter().map(|h| h.lines.len() + 1).sum());
    for (hi, hunk) in file.hunks.iter().enumerate() {
        rows.push(URow::Header(hi));
        rows.extend((0..hunk.lines.len()).map(|li| URow::Line(hi, li)));
    }
    let pairs: Vec<Vec<Option<usize>>> = file.hunks.iter().map(pairs).collect();
    let digits = file.hunks.iter().map(|h| (h.old_start + h.old_lines).max(h.new_start + h.new_lines)).max().unwrap_or(1).to_string().len().max(3) as f32;
    let number_w = digits * ctx.char_width + 10.0;
    let gutter = number_w * 2.0 + 22.0;
    let content_w = gutter + max_columns(file) as f32 * ctx.char_width + 40.0;
    let shift = ui.input(|i| i.modifiers.shift);
    let mut click: Option<(usize, usize)> = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::both().id_salt(("git-diff", key)).auto_shrink([false, false]).show_rows(ui, ctx.row_height, rows.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for row in &rows[range] {
            let width = ui.available_width().max(content_w);
            let (rect, response) = ui.allocate_exact_size(vec2(width, ctx.row_height), Sense::click());
            match *row {
                URow::Header(h) => hunk_header(ui, ctx, rect, tab, h, true, acts),
                URow::Line(h, l) => {
                    let line = &file.hunks[h].lines[l];
                    let (bg, strong) = colors(ctx.th, line.kind);
                    if bg != Color32::TRANSPARENT {
                        ui.painter().rect_filled(rect, CornerRadius::ZERO, bg);
                    }
                    if tab.selected.contains(&(h, l)) {
                        ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2(gutter - 4.0, ctx.row_height)), CornerRadius::ZERO, Theme::alpha(c.primary, 0.45));
                    }
                    let number = |n: Option<u32>| n.map(|x| x.to_string()).unwrap_or_default();
                    let small = widgets::mono(ctx.th.editor_font_size - 1.5);
                    let mid = rect.center().y;
                    ui.painter().text(pos2(rect.left() + number_w, mid), Align2::RIGHT_CENTER, number(line.old_no), small.clone(), c.outline);
                    ui.painter().text(pos2(rect.left() + number_w * 2.0, mid), Align2::RIGHT_CENTER, number(line.new_no), small, c.outline);
                    let (sign, sign_color) = match line.kind {
                        LineKind::Add => ("+", c.success),
                        LineKind::Del => ("−", c.error),
                        _ => ("", c.outline),
                    };
                    ui.painter().text(pos2(rect.left() + number_w * 2.0 + 10.0, mid), Align2::CENTER_CENTER, sign, ctx.font.clone(), sign_color);
                    let words = match (line.kind, pairs[h][l]) {
                        (LineKind::Del, Some(p)) => word_diff(&line.content, &file.hunks[h].lines[p].content).0,
                        (LineKind::Add, Some(p)) => word_diff(&file.hunks[h].lines[p].content, &line.content).1,
                        _ => vec![],
                    };
                    let job = if line.kind == LineKind::NoNewline {
                        line_job(&line.content, &[], &[], ctx.th, &ctx.font, c.outline, strong)
                    } else {
                        let new_side = line.kind != LineKind::Del;
                        let spans = data.spans(new_side, if new_side { line.new_no } else { line.old_no });
                        line_job(&line.content, spans, &words, ctx.th, &ctx.font, c.on_surface, strong)
                    };
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    ui.painter().galley(pos2(rect.left() + gutter, mid - galley.size().y / 2.0), galley, c.on_surface);
                    if ctx.can_stage && matches!(line.kind, LineKind::Add | LineKind::Del) {
                        let on_gutter = |p: Pos2| p.x < rect.left() + gutter;
                        if response.hover_pos().is_some_and(on_gutter) {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if response.clicked() && response.interact_pointer_pos().is_some_and(on_gutter) {
                            click = Some((h, l));
                        }
                    }
                }
            }
        }
    });
    if let Some((h, l)) = click {
        gutter_click(tab, h, l, shift);
    }
}

fn split_view(ui: &mut Ui, ctx: &RowCtx, tab: &mut DiffTab, data: &Arc<DiffData>, acts: &mut Vec<Act>, key: &Path) {
    let c = ctx.th.c;
    let file = &data.file;
    let mut rows: Vec<SRow> = Vec::new();
    for (hi, hunk) in file.hunks.iter().enumerate() {
        rows.push(SRow::Header(hi));
        let mut i = 0;
        while i < hunk.lines.len() {
            match hunk.lines[i].kind {
                LineKind::Context => {
                    rows.push(SRow::Pair(Some((hi, i)), Some((hi, i))));
                    i += 1;
                }
                LineKind::NoNewline => i += 1,
                LineKind::Del | LineKind::Add => {
                    let mut dels = Vec::new();
                    while i < hunk.lines.len() && matches!(hunk.lines[i].kind, LineKind::Del | LineKind::NoNewline) {
                        if hunk.lines[i].kind == LineKind::Del {
                            dels.push(i);
                        }
                        i += 1;
                    }
                    let mut adds = Vec::new();
                    while i < hunk.lines.len() && matches!(hunk.lines[i].kind, LineKind::Add | LineKind::NoNewline) {
                        if hunk.lines[i].kind == LineKind::Add {
                            adds.push(i);
                        }
                        i += 1;
                    }
                    for k in 0..dels.len().max(adds.len()) {
                        rows.push(SRow::Pair(dels.get(k).map(|x| (hi, *x)), adds.get(k).map(|x| (hi, *x))));
                    }
                }
            }
        }
    }
    let digits = file.hunks.iter().map(|h| (h.old_start + h.old_lines).max(h.new_start + h.new_lines)).max().unwrap_or(1).to_string().len().max(3) as f32;
    let number_w = digits * ctx.char_width + 10.0;
    let gutter = number_w + 18.0;
    let side_w = gutter + max_columns(file) as f32 * ctx.char_width + 24.0;
    let shift = ui.input(|i| i.modifiers.shift);
    let mut click: Option<(usize, usize)> = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::both().id_salt(("git-split", key)).auto_shrink([false, false]).show_rows(ui, ctx.row_height, rows.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let half = (ui.available_width() / 2.0).max(side_w);
        for row in &rows[range] {
            let (rect, response) = ui.allocate_exact_size(vec2(half * 2.0, ctx.row_height), Sense::click());
            match *row {
                SRow::Header(h) => hunk_header(ui, ctx, rect, tab, h, true, acts),
                SRow::Pair(a, b) => {
                    let words = match (a, b) {
                        (Some((h1, l1)), Some((h2, l2))) if file.hunks[h1].lines[l1].kind == LineKind::Del => word_diff(&file.hunks[h1].lines[l1].content, &file.hunks[h2].lines[l2].content),
                        _ => (vec![], vec![]),
                    };
                    for (side, item) in [(0usize, a), (1, b)] {
                        let r = Rect::from_min_size(pos2(rect.left() + side as f32 * half, rect.top()), vec2(half - 1.0, ctx.row_height));
                        let painter = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
                        let Some((h, l)) = item else {
                            painter.rect_filled(r, CornerRadius::ZERO, Theme::alpha(c.on_surface, 0.035));
                            continue;
                        };
                        let line = &file.hunks[h].lines[l];
                        let (bg, strong) = colors(ctx.th, line.kind);
                        painter.rect_filled(r, CornerRadius::ZERO, bg);
                        if tab.selected.contains(&(h, l)) {
                            painter.rect_filled(Rect::from_min_size(r.min, vec2(gutter - 6.0, ctx.row_height)), CornerRadius::ZERO, Theme::alpha(c.primary, 0.45));
                        }
                        let number = if side == 0 { line.old_no } else { line.new_no };
                        painter.text(pos2(r.left() + number_w, r.center().y), Align2::RIGHT_CENTER, number.map(|n| n.to_string()).unwrap_or_default(), widgets::mono(ctx.th.editor_font_size - 1.5), c.outline);
                        let spans = data.spans(side == 1, number);
                        let words = if side == 0 { &words.0 } else { &words.1 };
                        let job = line_job(&line.content, spans, words, ctx.th, &ctx.font, c.on_surface, strong);
                        let galley = ui.fonts_mut(|f| f.layout_job(job));
                        painter.galley(pos2(r.left() + gutter, r.center().y - galley.size().y / 2.0), galley, c.on_surface);
                        if ctx.can_stage && line.kind != LineKind::Context && response.clicked() {
                            if let Some(p) = response.interact_pointer_pos() {
                                if r.contains(p) && p.x < r.left() + gutter {
                                    click = Some((h, l));
                                }
                            }
                        }
                    }
                    ui.painter().vline(rect.left() + half - 0.5, rect.y_range(), Stroke::new(1.0, c.outline_variant));
                }
            }
        }
    });
    if let Some((h, l)) = click {
        gutter_click(tab, h, l, shift);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::DiffLine;

    fn line(kind: LineKind, content: &str) -> DiffLine {
        DiffLine { kind, old_no: None, new_no: None, content: content.into() }
    }

    #[test]
    fn removed_and_added_runs_are_paired() {
        let hunk = Hunk {
            header: String::new(),
            old_start: 1,
            old_lines: 3,
            new_start: 1,
            new_lines: 3,
            lines: vec![line(LineKind::Context, "a"), line(LineKind::Del, "b"), line(LineKind::Del, "c"), line(LineKind::Add, "B"), line(LineKind::Context, "d")],
        };
        assert_eq!(pairs(&hunk), vec![None, Some(3), None, Some(1), None]);
        // Words are cut at spaces: "1;" changed to "2;".
        let (old, new) = word_diff("let total = 1;", "let total = 2;");
        assert_eq!(old, vec![(12, 14)]);
        assert_eq!(new, vec![(12, 14)]);
    }
}
