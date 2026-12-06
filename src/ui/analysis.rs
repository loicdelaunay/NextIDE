//! Refactoring and code analysis: the state of the TODO window and of the popups and windows
//! of the refactoring features, and the few hooks the application calls (each frame, on save,
//! for a command, for a language server answer).

use super::app::App;
use super::keymap::Command;
use super::theme::Theme;
use egui::{Rect, Stroke, pos2};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Work done off the UI thread, applied to the app when it comes back.
pub type AnalysisApply = Box<dyn FnOnce(&mut App) + Send>;

/// What to do with a language server's answer.
pub type LspCallback = Box<dyn FnOnce(&mut App, Result<serde_json::Value, String>)>;

/// A piece of text the editor marks: a TODO comment (tinted) or a spelling mistake (a wavy
/// line of its own colour, not counted as a problem). Char range in the buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct TextMark {
    pub range: Range<usize>,
    pub kind: MarkKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Todo,
    Spelling,
}

/// Commands of the editor's "Refactor" submenu.
pub const CONTEXT_COMMANDS: [Command; 5] = [Command::RefactorThis, Command::Generate, Command::CodeCleanup, Command::TypeHierarchy, Command::CallHierarchy];

/// Whether a command changes the file (disabled in read-only files).
pub fn edits(command: Command) -> bool {
    matches!(command, Command::RefactorThis | Command::Generate | Command::CodeCleanup)
}

#[derive(Default)]
pub struct AnalysisState {
    pub todo: super::todo::TodoView,
    pub hierarchy: super::hierarchy::HierarchyView,
    pub assemblies: super::assemblies::AssembliesView,
    /// Refactor This / Generate, open at the caret.
    pub actions: Option<super::refactor::ActionsPopup>,
    /// The constructor generator's checklist.
    pub constructor: Option<super::refactor::ConstructorDialog>,
    /// File ⇄ type rename and namespace questions, and the "Move to folder…" dialog.
    pub offer: Option<super::typefile::OfferDialog>,
    pub move_dialog: Option<super::typefile::MoveDialog>,
    /// A type named like its file being renamed: (file, new name, when).
    pub type_renamed: Option<(PathBuf, String, f64)>,
    /// The code cleanup dialog, a cleanup running with tools, a file cleaned up before its save.
    pub cleanup: Option<super::cleanup::CleanupDialog>,
    pub cleanup_running: bool,
    pub cleanup_saving: Option<PathBuf>,
    /// Buffer version NextIDE's inspections ran on, per document.
    pub inspected: HashMap<PathBuf, u64>,
    /// The severity chooser: (.editorconfig, diagnostic id).
    pub severity: Option<(PathBuf, String)>,
    /// A dialog took the keyboard from the editor: it gets it back once closed.
    refocus: bool,
    /// The words of the user's and the solution's dictionaries, for a solution folder.
    pub spell_words: Option<(Option<PathBuf>, Arc<std::collections::HashSet<String>>)>,
    /// Buffer version whose marks were asked for, per document.
    marks_requested: HashMap<PathBuf, u64>,
}

/// Paints a mark over the text of a line (`rect` covers the marked characters of the row).
pub fn paint_mark(painter: &egui::Painter, th: &Theme, kind: MarkKind, rect: Rect) {
    match kind {
        MarkKind::Todo => {
            painter.rect_filled(rect.shrink2(egui::vec2(0.0, 1.0)), 2.0, Theme::alpha(th.c.tertiary, if th.dark { 0.16 } else { 0.12 }));
        }
        MarkKind::Spelling => {
            let color = Theme::alpha(th.c.tertiary, 0.8);
            let y = rect.bottom() - 2.0;
            let mut points = Vec::new();
            let mut x = rect.left();
            let mut up = true;
            while x <= rect.right() + 0.1 {
                points.push(pos2(x, if up { y - 1.0 } else { y + 0.8 }));
                up = !up;
                x += 2.0;
            }
            if points.len() >= 2 {
                painter.line(points, Stroke::new(0.9, color));
            }
        }
    }
}

/// Char ranges of `bytes` ranges of `text` (sorted by start).
pub fn char_ranges(text: &str, bytes: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut chars = 0usize;
    let mut byte = 0usize;
    let mut to_char = |target: usize| {
        let target = target.min(text.len());
        if target < byte {
            byte = 0;
            chars = 0;
        }
        chars += text[byte..target].chars().count();
        byte = target;
        chars
    };
    for range in bytes {
        let start = to_char(range.start);
        let end = to_char(range.end);
        out.push(start..end);
    }
    out
}

impl App {
    /// Sends a request result to `callback` instead of the usual handling.
    pub(super) fn lsp_then(&mut self, kind: crate::core::toolchain::ServerKind, id: i64, callback: LspCallback) {
        self.pending.insert((kind, id), super::app::Pending::Then(callback));
    }

    /// Commands of the refactoring features (keymap, menus).
    pub(super) fn analysis_command(&mut self, command: Command) {
        match command {
            Command::ShowTodo => self.show_tool(super::app::Tool::Todo),
            Command::RefactorThis => self.open_actions_popup(super::refactor::PopupMode::Refactor),
            Command::Generate => self.open_actions_popup(super::refactor::PopupMode::Generate),
            Command::CodeCleanup => self.open_cleanup_dialog(),
            Command::TypeHierarchy => self.open_hierarchy(true),
            Command::CallHierarchy => self.open_hierarchy(false),
            _ => {}
        }
    }

    /// Keys of the popups, read before the editor sees them.
    pub(super) fn analysis_keys(&mut self, ctx: &egui::Context) {
        // A dialog of these features is open: the editor does not type its keys.
        let modal = self.analysis.constructor.is_some() || self.analysis.offer.is_some() || self.analysis.move_dialog.is_some() || self.analysis.cleanup.is_some() || self.analysis.severity.is_some();
        if let Some(doc) = self.docs.get_mut(self.active) {
            let id = super::editor::editor_id(&doc.path);
            if modal {
                ctx.memory_mut(|m| m.surrender_focus(id));
                self.analysis.refocus = true;
            } else if std::mem::take(&mut self.analysis.refocus) {
                doc.request_focus = true;
            }
        }
        self.actions_popup_keys(ctx);
    }

    /// Popups and dialogs, painted over the window.
    pub(super) fn analysis_ui(&mut self, ui: &mut egui::Ui, th: &Theme) {
        self.actions_popup_ui(ui, th);
        self.typefile_ui(ui, th);
        self.cleanup_dialog_ui(ui, th);
        self.severity_dialog_ui(ui, th);
    }

    /// Per-frame work: the marks of the documents on screen.
    pub(super) fn pump_analysis(&mut self, now: f64) {
        self.pump_marks(now);
        self.pump_type_rename(now);
        self.pump_inspections(now);
    }


    /// Patterns or dictionaries changed: the marks of the documents are computed again.
    pub(super) fn analysis_marks_outdated(&mut self) {
        self.analysis.marks_requested.clear();
    }

    /// A document was written to disk.
    pub(super) fn analysis_file_saved(&mut self, path: &Path) {
        self.todo_file_saved(path);
    }

    /// TODO comments and typos of the files on screen, found again once typing pauses.
    fn pump_marks(&mut self, now: f64) {
        let shown: Vec<PathBuf> = self.editors.groups.iter().filter_map(|g| g.active.clone()).collect();
        let patterns = self.todo_patterns();
        let spelling = super::spell::SPELL_CHECK.load(std::sync::atomic::Ordering::Relaxed);
        let identifiers = super::spell::SPELL_IDENTIFIERS.load(std::sync::atomic::Ordering::Relaxed);
        let words = if spelling { Some(self.spelling_words()) } else { None };
        for path in shown {
            let Some(index) = self.doc_index(&path) else { continue };
            let doc = &self.docs[index];
            let version = doc.buffer.version;
            if doc.media.is_some() || self.analysis.marks_requested.get(&path) == Some(&version) {
                continue;
            }
            if now - doc.last_edit_time < 0.4 {
                self.ctx.request_repaint_after_secs(0.3);
                continue;
            }
            self.analysis.marks_requested.insert(path.clone(), version);
            let text = doc.buffer.text();
            let language = doc.language;
            let patterns = patterns.clone();
            let words = words.clone();
            self.spawn(move |tx, _| {
                let found = crate::core::todo::scan_text(&text, language, &patterns);
                let mut bytes: Vec<(Range<usize>, MarkKind)> = found.iter().map(|m| (m.bytes.clone(), MarkKind::Todo)).collect();
                if let Some(words) = words.filter(|_| text.len() < 2 * 1024 * 1024) {
                    bytes.extend(crate::core::spell::check(&text, language, identifiers, &words).into_iter().map(|(range, _)| (range, MarkKind::Spelling)));
                }
                bytes.sort_by_key(|(range, _)| range.start);
                let ranges: Vec<Range<usize>> = bytes.iter().map(|(r, _)| r.clone()).collect();
                let marks: Vec<TextMark> = char_ranges(&text, &ranges).into_iter().zip(bytes.iter().map(|(_, k)| *k)).map(|(range, kind)| TextMark { range, kind }).collect();
                let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| {
                    if let Some(doc) = app.doc_index(&path).map(|i| &mut app.docs[i]).filter(|d| d.buffer.version == version) {
                        doc.marks = Arc::new(marks);
                    }
                })));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_ranges_become_char_ranges() {
        let text = "é // TODO ü\nx";
        let start = text.find("TODO").unwrap();
        assert_eq!(char_ranges(text, &[start..start + 4, text.len() - 1..text.len()]), [5..9, 12..13]);
    }
}
