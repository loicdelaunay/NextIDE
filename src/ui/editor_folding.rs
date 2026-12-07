//! Code folding and soft word wrap in the editor. The folded regions follow the edits and
//! are saved with the session; the regions come from `core::folding`. Both feed the one
//! visual-row layout of the editor (`core::visual_rows`), rebuilt only when the text, the
//! folds, the wrap width or the Code Vision bands change; with wrapping, the rows of each line
//! are cached and only edited lines are measured again.

use super::app::App;
use super::editor::Doc;
use crate::core::buffer::Selection;
use crate::core::db::keys;
use crate::core::folding::{self, FoldKind, FoldRegion, SavedFolds};
use crate::core::visual_rows::{VisualRows, WrapIndex, Wrapped, wrap_line};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use tree_sitter::InputEdit;

/// Settings > Editor, soft word wrap: 0 off, 1 on, 2 for prose files only (Markdown, text).
pub static WORD_WRAP: AtomicU8 = AtomicU8::new(2);
/// Settings > Editor, fold chevrons in the gutter: 0 while the pointer is over the gutter,
/// 1 always (a folded region always shows its chevron).
pub static FOLD_CHEVRONS: AtomicU8 = AtomicU8::new(0);

/// Reads the word wrap and fold chevron settings.
pub fn load_settings(db: &crate::core::db::Database) {
    let wrap = match db.setting(keys::EDITOR_WORD_WRAP).as_deref() {
        Some("off") => 0,
        Some("on") => 1,
        _ => 2,
    };
    WORD_WRAP.store(wrap, Ordering::Relaxed);
    FOLD_CHEVRONS.store(u8::from(db.setting(keys::EDITOR_FOLD_CHEVRONS).as_deref() == Some("always")), Ordering::Relaxed);
}

/// Settings > Editor: word wrap and fold chevrons.
pub fn settings_rows(ui: &mut egui::Ui, th: &super::theme::Theme, db: &crate::core::db::Database, row: &mut dyn FnMut(&mut egui::Ui, &str, &str, &mut dyn FnMut(&mut egui::Ui))) {
    let mut wrap = WORD_WRAP.load(Ordering::Relaxed) as usize;
    row(ui, "Word wrap", "Long lines continue on the next row at the editor's width (Alt+Z turns it on or off in one editor).", &mut |ui| {
        if let Some(picked) = super::widgets::segmented(ui, th, &[("", "Off"), ("", "On"), ("", "Prose files")], wrap) {
            wrap = picked;
        }
    });
    if wrap != WORD_WRAP.load(Ordering::Relaxed) as usize {
        WORD_WRAP.store(wrap as u8, Ordering::Relaxed);
        db.set_setting(keys::EDITOR_WORD_WRAP, ["off", "on", "prose"][wrap.min(2)]);
    }
    let mut chevrons = FOLD_CHEVRONS.load(Ordering::Relaxed) as usize;
    row(ui, "Fold chevrons", "Where the gutter shows its fold chevrons (a folded region always shows its own).", &mut |ui| {
        if let Some(picked) = super::widgets::segmented(ui, th, &[("", "On hover"), ("", "Always")], chevrons) {
            chevrons = picked;
        }
    });
    if chevrons != FOLD_CHEVRONS.load(Ordering::Relaxed) as usize {
        FOLD_CHEVRONS.store(chevrons as u8, Ordering::Relaxed);
        db.set_setting(keys::EDITOR_FOLD_CHEVRONS, if chevrons == 1 { "always" } else { "hover" });
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RowsKey {
    version: u64,
    generation: u64,
    width: usize,
    lines: usize,
    bands: Vec<usize>,
}

/// Folding and wrapping state of an editor.
#[derive(Default)]
pub struct View {
    /// Folded regions: (header line, last hidden line), sorted by header.
    pub folds: Vec<(usize, usize)>,
    /// Changes with `folds`.
    generation: u64,
    regions: Option<(u64, Arc<Vec<FoldRegion>>)>,
    /// This editor's word wrap (Alt+Z); `None` follows the setting.
    pub wrap: Option<bool>,
    /// The width lines are wrapped at (screen columns), 0 when they are not.
    pub(super) wrap_width: usize,
    /// Rows of each line when wrapping (0: to measure), the hints they were measured with
    /// and the lines that had hints.
    wrap_rows: Vec<u32>,
    wrap_hints: (Option<u64>, usize),
    hint_lines: Vec<usize>,
    wrap_index: Option<Arc<WrapIndex>>,
    rows: Option<(RowsKey, Arc<VisualRows>)>,
    /// The Code Vision bands of the last frame.
    pub(super) bands: Vec<usize>,
}

fn prose(doc: &Doc) -> bool {
    let extension = doc.path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    doc.language == crate::core::syntax::Language::Markdown
        || doc.language == crate::core::syntax::Language::Plain && matches!(extension.as_deref(), None | Some("txt" | "text" | "rst" | "adoc"))
}

impl Doc {
    /// The regions that can be folded, for the current text.
    pub fn fold_regions(&mut self) -> Arc<Vec<FoldRegion>> {
        if let Some((version, regions)) = &self.view.regions {
            if *version == self.buffer.version {
                return regions.clone();
            }
        }
        let (language, path) = (self.language, self.path.clone());
        let (tree, buffer) = self.syntax_tree();
        let regions = Arc::new(folding::regions(language, tree, &buffer.rope, &path));
        self.view.regions = Some((self.buffer.version, regions.clone()));
        regions
    }

    /// The region starting on `line`, if one does.
    pub fn region_at(&mut self, line: usize) -> Option<FoldRegion> {
        let regions = self.fold_regions();
        let index = regions.partition_point(|r| r.start < line);
        regions.get(index).filter(|r| r.start == line).copied()
    }

    /// The folded region whose header is `line`, if any: (header, last hidden line).
    pub fn folded_at(&self, line: usize) -> Option<(usize, usize)> {
        self.view.folds.iter().find(|(a, _)| *a == line).copied()
    }

    fn set_folds(&mut self, mut folds: Vec<(usize, usize)>) {
        folds.sort_unstable();
        folds.dedup_by_key(|f| f.0);
        if folds != self.view.folds {
            self.view.folds = folds;
            self.view.generation += 1;
        }
        self.carets_out_of_folds();
    }

    /// Folds a region; carets inside go to its first line.
    pub fn fold(&mut self, start: usize, end: usize) {
        let mut folds = self.view.folds.clone();
        folds.push((start, end));
        self.set_folds(folds);
    }

    /// Unfolds the region whose header is `line`. True when there was one.
    pub fn unfold(&mut self, line: usize) -> bool {
        let folds: Vec<(usize, usize)> = self.view.folds.iter().copied().filter(|(a, _)| *a != line).collect();
        let changed = folds.len() != self.view.folds.len();
        self.set_folds(folds);
        changed
    }

    /// A click on a chevron of the gutter: folds or unfolds the region of that line.
    pub fn toggle_fold(&mut self, line: usize) {
        if !self.unfold(line) {
            if let Some(region) = self.region_at(line) {
                self.fold(region.start, region.end);
            }
        }
    }

    /// Unfolds what hides `line`. True when something was unfolded.
    pub fn unfold_hiding(&mut self, line: usize) -> bool {
        let folds: Vec<(usize, usize)> = self.view.folds.iter().copied().filter(|(a, b)| !(line > *a && line <= *b)).collect();
        let changed = folds.len() != self.view.folds.len();
        if changed {
            self.set_folds(folds);
        }
        changed
    }

    /// Carets, a debugger stop or a jump target inside a folded region unfold it (search
    /// results, go to line or definition, errors navigation all move the caret there).
    pub fn reveal_folded(&mut self) {
        if self.view.folds.is_empty() {
            return;
        }
        let mut lines: Vec<usize> = std::iter::once(self.sel).chain(self.extra.iter().copied()).map(|s| self.buffer.line_col(s.head).0).collect();
        if let Some(line) = self.execution_line {
            lines.push(line.saturating_sub(1));
        }
        for line in lines {
            self.unfold_hiding(line);
        }
    }

    /// The carets left inside folded regions go to the end of their header line.
    fn carets_out_of_folds(&mut self) {
        if self.view.folds.is_empty() {
            return;
        }
        let rows = VisualRows::new(self.buffer.line_count(), &self.view.folds, &[], None);
        let out = |doc: &Doc, s: Selection| -> Selection {
            let line = doc.buffer.line_col(s.head).0;
            if !rows.is_hidden(line) {
                return s;
            }
            let header = rows.shown_line(line);
            Selection::caret(doc.buffer.line_start(header) + doc.buffer.line_len(header))
        };
        let moved = out(self, self.sel);
        let extra: Vec<Selection> = self.extra.iter().map(|s| out(self, *s)).collect();
        if moved != self.sel || extra != self.extra {
            let mut list = extra;
            list.push(moved);
            let primary = list.len() - 1;
            self.set_carets(list, primary);
            self.reveal = true;
        }
    }

    /// Fold (`Ctrl+Shift+[` in VS Code): the innermost unfolded region around the caret.
    pub fn fold_at_caret(&mut self) {
        let line = self.buffer.line_col(self.sel.head).0;
        let regions = self.fold_regions();
        let inner = regions.iter().filter(|r| r.start <= line && line <= r.end && self.folded_at(r.start).is_none()).min_by_key(|r| r.end - r.start).copied();
        if let Some(region) = inner {
            self.fold(region.start, region.end);
        }
    }

    /// Unfold (`Ctrl+Shift+]` in VS Code): the region folded on the caret line, else the
    /// innermost folded one around it.
    pub fn unfold_at_caret(&mut self) {
        let line = self.buffer.line_col(self.sel.head).0;
        if !self.unfold(line) {
            let inner = self.view.folds.iter().filter(|(a, b)| *a <= line && line <= *b).min_by_key(|(a, b)| b - a).copied();
            if let Some((start, _)) = inner {
                self.unfold(start);
            }
        }
    }

    /// Toggle fold (`Ctrl+M Ctrl+M` in Visual Studio).
    pub fn toggle_fold_at_caret(&mut self) {
        let line = self.buffer.line_col(self.sel.head).0;
        if !self.unfold(line) {
            self.fold_at_caret();
        }
    }

    /// Fold all: every region but the bodies of types and namespaces (and the root of a data
    /// file), which stay open with their members folded, as Visual Studio's "collapse to
    /// definitions".
    pub fn fold_all(&mut self) {
        let regions = self.fold_regions();
        let mut folds = self.view.folds.clone();
        folds.extend(regions.iter().filter(|r| r.kind != FoldKind::Container).map(|r| (r.start, r.end)));
        self.set_folds(folds);
    }

    pub fn unfold_all(&mut self) {
        self.set_folds(Vec::new());
    }

    /// The edits move the folds (an edit in hidden lines unfolds them) and drop the cached
    /// rows of the lines they touch.
    pub(super) fn follow_view_edit(&mut self, edit: &InputEdit) {
        if !self.view.folds.is_empty() && folding::follow_edit(&mut self.view.folds, edit) {
            self.view.generation += 1;
        }
        if !self.view.wrap_rows.is_empty() {
            let (start, old_end, new_end) = (edit.start_position.row, edit.old_end_position.row, edit.new_end_position.row);
            let end = (old_end + 1).min(self.view.wrap_rows.len());
            if start <= end {
                self.view.wrap_rows.splice(start..end, std::iter::repeat_n(0, new_end - start + 1));
            }
            self.view.wrap_index = None;
        }
    }

    /// Whether this editor wraps long lines (its own toggle, else the setting).
    pub fn wrap_enabled(&self) -> bool {
        self.view.wrap.unwrap_or_else(|| match WORD_WRAP.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => prose(self),
        })
    }

    /// Alt+Z (VS Code): word wrap on or off for this editor.
    pub fn toggle_wrap(&mut self) {
        self.view.wrap = Some(!self.wrap_enabled());
        self.reveal = true;
    }

    /// The rows of a line as drawn: where they start and how far continuation rows are
    /// indented (one row when not wrapping).
    pub fn wrapped(&self, line: usize) -> Wrapped {
        if self.view.wrap_width == 0 {
            return Wrapped::single();
        }
        let text = self.buffer.line(line);
        let start = self.buffer.rope.line_to_char(line.min(self.buffer.line_count().saturating_sub(1)));
        let hints: Vec<(usize, usize)> = super::editor::line_hints(self, start, text.chars().count()).iter().map(|h| (h.column, h.len())).collect();
        wrap_line(&text, &hints, self.view.wrap_width)
    }

    fn wrap_index(&mut self) -> Arc<WrapIndex> {
        let lines = self.buffer.line_count();
        if self.view.wrap_rows.len() != lines {
            self.view.wrap_rows = vec![0; lines];
            self.view.wrap_index = None;
        }
        // Inlay hints came or went: their lines are measured again.
        let hints = (self.inlay_version.filter(|v| *v == self.buffer.version), self.inlay_hints.len());
        if hints != self.view.wrap_hints {
            self.view.wrap_hints = hints;
            let now: Vec<usize> = if hints.0.is_some() { self.inlay_hints.iter().map(|h| self.buffer.line_col(h.at).0).collect() } else { Vec::new() };
            for line in std::mem::replace(&mut self.view.hint_lines, now.clone()).into_iter().chain(now) {
                if let Some(rows) = self.view.wrap_rows.get_mut(line) {
                    *rows = 0;
                    self.view.wrap_index = None;
                }
            }
        }
        if let Some(index) = &self.view.wrap_index {
            return index.clone();
        }
        for line in 0..lines {
            if self.view.wrap_rows[line] == 0 {
                self.view.wrap_rows[line] = self.wrapped(line).rows() as u32;
            }
        }
        let index = Arc::new(WrapIndex::from_rows(&self.view.wrap_rows));
        self.view.wrap_index = Some(index.clone());
        index
    }

    /// Lines ↔ visual rows for a frame: `width` the wrap width in screen columns (0: no
    /// wrapping), `bands` the lines with a Code Vision band. Cached until something changes.
    pub fn visual_rows(&mut self, width: usize, bands: &[usize]) -> Arc<VisualRows> {
        self.ensure_syntax();
        if width != self.view.wrap_width {
            self.view.wrap_width = width;
            self.view.wrap_rows.clear();
            self.view.wrap_index = None;
        }
        let wrap = (width > 0).then(|| self.wrap_index());
        let key = RowsKey { version: self.buffer.version, generation: self.view.generation, width, lines: self.buffer.line_count(), bands: bands.to_vec() };
        if let Some((cached, rows)) = &self.view.rows {
            if *cached == key && wrap.as_ref().is_none_or(|_| self.view.wrap_index.is_some()) {
                return rows.clone();
            }
        }
        self.view.bands = bands.to_vec();
        let rows = Arc::new(VisualRows::new(key.lines, &self.view.folds, bands, wrap));
        self.view.rows = Some((key, rows.clone()));
        rows
    }

    /// The layout of the last frame, brought up to date with the text and the folds (for the
    /// keyboard: Up / Down, Page Up / Down go by visual rows).
    pub fn current_rows(&mut self) -> Arc<VisualRows> {
        let (width, bands) = (self.view.wrap_width, self.view.bands.clone());
        self.visual_rows(width, &bands)
    }

    /// A caret move landing in a folded region goes past it (forward) or to its header's end.
    pub(super) fn skip_folded(&mut self, at: usize, forward: bool) -> usize {
        if self.view.folds.is_empty() {
            return at;
        }
        let rows = self.current_rows();
        let line = self.buffer.line_col(at).0;
        match rows.hidden_range(line) {
            Some(range) if forward && range.end < self.buffer.line_count() => self.buffer.line_start(range.end),
            Some(range) => {
                let header = range.start.saturating_sub(1);
                self.buffer.line_start(header) + self.buffer.line_len(header)
            }
            None => at,
        }
    }

    /// What the chip after a folded header shows: `{…}`, `…}`, `…`.
    pub(super) fn fold_chip(&self, start: usize, end: usize) -> String {
        let header = self.buffer.line(start);
        let first_hidden = self.buffer.line(start + 1);
        let last = self.buffer.line(end);
        let opens = first_hidden.trim_start().starts_with('{') && !header.trim_end().ends_with('{');
        let closing = last.trim();
        let closes = !closing.is_empty() && closing.len() <= 4 && closing.chars().all(|c| matches!(c, '}' | ']' | ')' | ';' | ','));
        format!("{}…{}", if opens { "{" } else { "" }, if closes { closing } else { "" })
    }

    /// The summary a folded documentation comment shows on its line (`/// <summary>` blocks).
    pub(super) fn fold_summary(&self, start: usize, end: usize) -> Option<String> {
        if end - start > 200 {
            return None;
        }
        let lines: Vec<String> = (start..=end).map(|l| self.buffer.line(l)).collect();
        crate::core::docs::folded_summary(&lines)
    }

    /// The hidden lines of a folded region, for the chip's preview (at most `max`).
    pub(super) fn fold_preview(&self, start: usize, end: usize, max: usize) -> String {
        let lines: Vec<String> = (start + 1..=end.min(start + max)).map(|l| self.buffer.line(l)).collect();
        let indent = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0);
        let mut text: Vec<String> = lines.iter().map(|l| l.chars().skip(indent).collect()).collect();
        if end > start + max {
            text.push(crate::core::i18n::trf("… {0} more lines", &[&(end - start - max).to_string()]));
        }
        text.join("\n")
    }
}

/// `--bench-scroll N` (performance check): once the window has settled, the editor scrolls
/// down by three rows a frame for N frames; then how long the editor took per frame (and the
/// frames themselves) is printed and the application quits.
static BENCH: std::sync::Mutex<Option<Bench>> = std::sync::Mutex::new(None);

struct Bench {
    frames: usize,
    y: f32,
    editor: Vec<f64>,
    intervals: Vec<f64>,
    last: Option<std::time::Instant>,
}

pub fn start_bench(frames: usize) {
    *BENCH.lock().unwrap_or_else(|p| p.into_inner()) = Some(Bench { frames: frames.max(10), y: 0.0, editor: Vec::new(), intervals: Vec::new(), last: None });
}

/// Start of a benchmarked frame: the next scroll position. `None` when not benchmarking.
pub(super) fn bench_begin(ui: &egui::Ui, doc: &mut Doc, row_height: f32) -> Option<std::time::Instant> {
    let mut guard = BENCH.lock().unwrap_or_else(|p| p.into_inner());
    let bench = guard.as_mut()?;
    if ui.input(|i| i.time) < 8.0 {
        ui.ctx().request_repaint();
        return None;
    }
    let now = std::time::Instant::now();
    if let Some(last) = bench.last.replace(now) {
        bench.intervals.push(now.duration_since(last).as_secs_f64() * 1000.0);
    }
    bench.y += row_height * 3.0;
    doc.scroll_to_y = Some(bench.y);
    ui.ctx().request_repaint();
    Some(now)
}

/// End of a benchmarked frame; prints the figures and quits after the last one.
pub(super) fn bench_end(ui: &egui::Ui, started: Option<std::time::Instant>) {
    let Some(started) = started else { return };
    let mut guard = BENCH.lock().unwrap_or_else(|p| p.into_inner());
    let Some(bench) = guard.as_mut() else { return };
    bench.editor.push(started.elapsed().as_secs_f64() * 1000.0);
    if bench.editor.len() < bench.frames {
        return;
    }
    let stats = |values: &mut Vec<f64>| {
        values.sort_by(|a, b| a.total_cmp(b));
        let average = values.iter().sum::<f64>() / values.len().max(1) as f64;
        let p95 = values.get(values.len() * 95 / 100).copied().unwrap_or(0.0);
        (average, p95, values.last().copied().unwrap_or(0.0))
    };
    let (editor, frames) = (stats(&mut bench.editor), stats(&mut bench.intervals));
    println!("bench-scroll: {} frames, editor {:.2} ms avg / {:.2} ms p95 / {:.2} ms max; frame interval {:.2} ms avg / {:.2} ms p95 / {:.2} ms max", bench.editor.len(), editor.0, editor.1, editor.2, frames.0, frames.1, frames.2);
    *guard = None;
    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
}

impl App {
    fn folds_key(&self) -> Option<String> {
        self.solution.as_ref().map(|s| format!("{}{}", keys::FOLDS_PREFIX, s.path.to_string_lossy()))
    }

    /// The folded regions of a file being opened, as saved with the session.
    pub(super) fn restore_folds(&self, doc: &mut Doc) {
        let Some(key) = self.folds_key() else { return };
        let lines = doc.buffer.line_count();
        let folds: Vec<(usize, usize)> = SavedFolds::from_json(&self.db.setting_or(&key, "[]")).of(&doc.path).into_iter().filter(|(a, b)| a < b && *b < lines).collect();
        if !folds.is_empty() {
            doc.view.folds = folds;
            doc.view.generation += 1;
        }
    }

    /// Saves the folded regions of the open files with the session.
    pub(super) fn save_folds(&self) {
        let Some(key) = self.folds_key() else { return };
        let mut saved = SavedFolds::from_json(&self.db.setting_or(&key, "[]"));
        for doc in self.docs.iter().filter(|d| d.media.is_none()) {
            saved.set(&doc.path, &doc.view.folds);
        }
        self.db.set_setting(&key, &saved.to_json());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SOURCE: &str = "class A\n{\n    void M()\n    {\n        a();\n        b();\n    }\n\n    void N()\n    {\n        c();\n    }\n}\n";

    fn doc() -> Doc {
        Doc::from_text(Path::new("/tmp/A.cs"), SOURCE)
    }

    #[test]
    fn folding_commands_move_carets_out_and_unfold_jump_targets() {
        let mut d = doc();
        // The caret in M's body: fold the innermost region (M), the caret goes to its header.
        d.sel = Selection::caret(d.buffer.char_at(4, 4));
        d.fold_at_caret();
        assert_eq!(d.view.folds, vec![(2, 6)]);
        assert_eq!(d.caret_line_col(), (2, 12));
        assert_eq!(d.fold_chip(2, 6), "{…}");
        // Down skips the hidden lines.
        d.move_vertical(1, false);
        assert_eq!(d.caret_line_col().0, 7);
        // Fold all keeps the class open; unfold at the caret line of N.
        d.unfold_all();
        d.fold_all();
        assert_eq!(d.view.folds, vec![(2, 6), (8, 11)]);
        d.sel = Selection::caret(d.buffer.char_at(8, 0));
        d.unfold_at_caret();
        assert_eq!(d.view.folds, vec![(2, 6)]);
        // A jump into hidden lines (go to line, a search hit) unfolds them.
        d.goto(5, 4, 0);
        d.reveal_folded();
        assert!(d.view.folds.is_empty());
        // Right at the end of a folded header goes past the region; Left comes back.
        d.toggle_fold(2);
        let end_of_header = d.buffer.char_at(2, 99);
        assert_eq!(d.skip_folded(end_of_header + 1, true), d.buffer.line_start(7));
        assert_eq!(d.skip_folded(d.buffer.line_start(7) - 1, false), end_of_header);
    }

    #[test]
    fn wrapped_rows_follow_the_edits() {
        let mut d = Doc::from_text(Path::new("/tmp/notes.md"), "short\nthe quick brown fox jumps over the lazy dog\nend");
        assert!(d.wrap_enabled(), "Markdown wraps by default");
        let rows = d.visual_rows(12, &[]);
        assert_eq!((rows.rows(0), rows.rows(1), rows.total_rows()), (1, 4, 6));
        // Typing into the long line measures it again, not the others.
        let at = d.buffer.char_at(1, 0);
        d.sel = Selection::caret(at);
        d.insert("a very long prefix ", false);
        let rows = d.visual_rows(12, &[]);
        assert_eq!(rows.rows(1), 6);
        // A fold hides the wrapped rows too; the caret moves by visual rows.
        d.sel = Selection::caret(d.buffer.char_at(1, 3));
        d.move_vertical(1, false);
        assert_eq!(d.buffer.line_col(d.sel.head).0, 1, "still the long line, its second row");
        d.toggle_wrap();
        assert!(!d.wrap_enabled());
    }
}
