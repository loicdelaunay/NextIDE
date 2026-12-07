//! Markdown files as JetBrains IDEs show them: the editor and its preview side by side (or
//! either alone), the preview drawn here and scrolled with the editor; a formatting toolbar
//! over the selection and the formatting shortcuts (Ctrl+B, Ctrl+I…); lists, quotes and
//! tables that continue themselves on Enter and Tab; links that open pages, files and
//! headings; task boxes ticked from the preview; the export to HTML.

use super::app::App;
use super::editor::{Doc, EditorAction};
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::buffer::Selection;
use crate::core::docs::Code;
use crate::core::i18n::{tr, trf};
use crate::core::markdown::{self as md, Align as ColumnAlign, Alert, Block, BlockKind, Document, LinePrefix, Span};
use crate::core::syntax::{Language, Token};
use egui::text::LayoutJob;
use egui::{Align, Align2, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Rect, Sense, Stroke, TextFormat, Ui, Vec2, pos2, vec2};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// Settings > Editor: how a Markdown file opens (0 editor, 1 editor and preview, 2 preview).
pub static DEFAULT_LAYOUT: AtomicU8 = AtomicU8::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Editor,
    Split,
    Preview,
}

impl Layout {
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => Layout::Editor,
            2 => Layout::Preview,
            _ => Layout::Split,
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Layout::Editor => 0,
            Layout::Split => 1,
            Layout::Preview => 2,
        }
    }
}

/// The preview of each open Markdown file, and the images and code blocks they show.
#[derive(Default)]
pub struct MarkdownState {
    views: HashMap<PathBuf, View>,
    images: HashMap<String, Picture>,
    /// Images decoded on worker threads, waiting to become textures.
    decoded: Arc<Mutex<Vec<(String, Result<egui::ColorImage, String>)>>>,
    /// Code blocks with their colours, by hash of language and text.
    codes: HashMap<u64, Arc<Code>>,
}

impl MarkdownState {
    /// Forgets the files no longer open.
    pub fn retain(&mut self, open: &[PathBuf]) {
        self.views.retain(|p, _| open.contains(p));
        if self.views.is_empty() {
            self.images.clear();
            self.codes.clear();
        }
    }
}

struct View {
    layout: Layout,
    /// The editor's share of the width when both are shown.
    ratio: f32,
    parsed: Option<(u64, Arc<Document>)>,
    /// Where the top-level blocks were drawn in the last frame: (source line, y from the top of
    /// the preview's content), and their heights (blocks far from the screen are skipped).
    anchors: Vec<(usize, f32)>,
    heights: Vec<f32>,
    width: f32,
    /// Heading anchors and their y.
    headings: HashMap<String, f32>,
    /// The editor's first visible line followed last.
    followed: Option<usize>,
    scroll_to: Option<f32>,
    /// A heading to bring into view once the preview has been drawn.
    reveal_anchor: Option<String>,
}

impl View {
    fn new() -> Self {
        Self {
            layout: Layout::from_u8(DEFAULT_LAYOUT.load(Ordering::Relaxed)),
            ratio: 0.5,
            parsed: None,
            anchors: Vec::new(),
            heights: Vec::new(),
            width: 0.0,
            headings: HashMap::new(),
            followed: None,
            scroll_to: None,
            reveal_anchor: None,
        }
    }
}

enum Picture {
    Loading,
    Ready(egui::TextureHandle, Vec2),
    Failed,
}

/// What the preview asks for.
enum Act {
    Link(String),
    /// Tick or untick the task box whose mark is at this byte of the source.
    Task(usize),
    /// Put the caret on this line of the source (double click).
    Line(usize),
    Copy(String),
    Zoom(i32),
}

// ------------------------------------------------------------------------ editing

impl Doc {
    /// Replaces chars `range` of the document by `text` and selects `selection` (chars of the
    /// document after the edit), as one undo step.
    fn md_replace(&mut self, range: Range<usize>, text: &str, selection: Range<usize>) {
        if self.read_only {
            return;
        }
        let text = text.to_string();
        self.edit(false, move |buffer, _| {
            buffer.replace(range, &text);
            Selection { anchor: selection.start, head: selection.end }
        });
        self.reveal = true;
    }

    /// The lines the selection covers (a selection ending at the start of a line leaves it out).
    fn md_lines(&self) -> (usize, usize) {
        let range = self.sel.range();
        let first = self.buffer.line_col(range.start).0;
        let (mut last, column) = self.buffer.line_col(range.end);
        if last > first && column == 0 {
            last -= 1;
        }
        (first, last)
    }

    /// Bold, italic, strikethrough or code on the selection (or the word at the caret).
    pub fn md_wrap(&mut self, marker: &str) {
        let (first, last) = self.md_lines();
        let start = self.buffer.line_start(first);
        let end = self.buffer.line_start(last) + self.buffer.line_len(last);
        let piece = self.buffer.slice(start..end);
        let range = self.sel.range();
        let edit = md::toggle_wrap(&piece, range.start - start..range.end - start, marker);
        self.md_replace(start + edit.range.start..start + edit.range.end, &edit.text, start + edit.selection.start..start + edit.selection.end);
    }

    /// A link (or an image) around the selection, its destination selected.
    pub fn md_link(&mut self, image: bool) {
        let range = self.sel.range();
        let selected = self.buffer.slice(range.clone());
        let (text, selection) = if image { md::image_for(&selected) } else { md::link_for(&selected) };
        self.md_replace(range.clone(), &text, range.start + selection.start..range.start + selection.end);
    }

    /// A URL pasted over selected text (one line): `[text](url)`, as JetBrains IDEs do.
    pub(super) fn md_paste_link(&mut self, pasted: &str) -> bool {
        let url = pasted.trim();
        let is_url = (url.starts_with("http://") || url.starts_with("https://")) && !url.contains(char::is_whitespace);
        if !is_url || self.sel.is_empty() || !self.extra.is_empty() {
            return false;
        }
        let range = self.sel.range();
        let selected = self.buffer.slice(range.clone());
        if selected.contains('\n') || selected.starts_with("http") {
            return false;
        }
        let text = format!("[{selected}]({url})");
        let caret = range.start + text.chars().count();
        self.md_replace(range, &text, caret..caret);
        true
    }

    /// Completion in a link's destination (`[text](…`): the files and folders next to the
    /// document (or in the folder typed), the headings of the document after `#`, those of
    /// another Markdown file after `file.md#`. False outside a link.
    pub(super) fn md_complete(&mut self) -> bool {
        let (line, column) = self.buffer.line_col(self.sel.head);
        let before: String = self.buffer.line(line).chars().take(column).collect();
        let Some(open) = before.rfind("](") else { return false };
        let destination = &before[open + 2..];
        if destination.contains([')', ' ', '\t']) || destination.starts_with("http") {
            return false;
        }
        let base = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let line_start = self.buffer.line_start(line);
        let char_of = |byte: usize| line_start + before[..byte].chars().count();
        let mut items = Vec::new();
        let segment_start;
        let item = |label: String, insert: String, kind: u8, detail: String, order: usize| crate::core::lsp::CompletionItem {
            filter_text: label.trim_end_matches('/').to_string(),
            label,
            kind,
            detail,
            sort_text: format!("{order:05}"),
            insert_text: insert,
            range: None,
            preselect: false,
            raw: serde_json::Value::Null,
        };
        if let Some(hash) = destination.find('#') {
            // Headings: of this document, or of the Markdown file named before `#`.
            let file = &destination[..hash];
            let text = if file.is_empty() {
                Some(self.buffer.text())
            } else {
                match md::resolve_link(&self.path, None, file) {
                    md::LinkTarget::File { path, .. } if md::is_markdown(&path) => std::fs::read_to_string(path).ok(),
                    _ => None,
                }
            };
            for (order, heading) in text.map(|t| md::headings(&t)).unwrap_or_default().into_iter().enumerate() {
                items.push(item(heading.anchor.clone(), heading.anchor, 9, format!("{} {}", "#".repeat(heading.level as usize), heading.text), order));
            }
            segment_start = char_of(open + 2 + hash + 1);
        } else {
            // Files and folders of the folder typed so far.
            let (folder, start) = match destination.rfind('/') {
                Some(slash) => (&destination[..=slash], open + 2 + slash + 1),
                None => ("", open + 2),
            };
            let dir = if let Some(rest) = folder.strip_prefix('/') { repo_root(&self.path).unwrap_or(base.clone()).join(rest) } else { base.join(folder) };
            let mut entries: Vec<(bool, String)> = std::fs::read_dir(&dir)
                .map(|read| read.flatten().filter_map(|e| Some((e.file_type().ok()?.is_dir(), e.file_name().to_string_lossy().to_string()))).filter(|(_, n)| !n.starts_with('.')).collect())
                .unwrap_or_default();
            entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));
            let own = self.path.file_name().map(|n| n.to_string_lossy().to_string());
            for (order, (is_dir, name)) in entries.into_iter().take(400).enumerate() {
                if !is_dir && Some(&name) == own.as_ref() && folder.is_empty() {
                    continue;
                }
                let encoded = name.replace(' ', "%20");
                if is_dir {
                    items.push(item(format!("{name}/"), format!("{encoded}/"), 19, String::new(), order));
                } else {
                    items.push(item(name, encoded, 17, String::new(), order));
                }
            }
            segment_start = char_of(start);
        }
        if items.is_empty() {
            return false;
        }
        let (start_line, start_character) = self.buffer.to_lsp(segment_start);
        let (end_line, end_character) = self.buffer.to_lsp(self.sel.head);
        let range = crate::core::lsp::LspRange { start: crate::core::lsp::LspPosition { line: start_line, character: start_character }, end: crate::core::lsp::LspPosition { line: end_line, character: end_character } };
        for item in &mut items {
            item.range = Some(range);
        }
        self.set_completion(items);
        if let Some(completion) = &mut self.completion {
            completion.note = Some(tr("Files and headings the link can lead to").to_string());
        }
        self.completion.is_some()
    }

    /// The heading level of the selected lines (0: a paragraph).
    pub fn md_heading(&mut self, level: u8) {
        let (first, last) = self.md_lines();
        let lines: Vec<String> = (first..=last).map(|l| md::set_heading(&self.buffer.line(l), level)).collect();
        self.md_set_lines(first, last, lines);
    }

    /// A list or a quote on the selected lines (removed when they all have it).
    pub fn md_prefix(&mut self, kind: LinePrefix) {
        let (first, last) = self.md_lines();
        let lines: Vec<String> = (first..=last).map(|l| self.buffer.line(l)).collect();
        self.md_set_lines(first, last, md::toggle_prefix(&lines, kind));
    }

    fn md_set_lines(&mut self, first: usize, last: usize, lines: Vec<String>) {
        let start = self.buffer.line_start(first);
        let end = self.buffer.line_start(last) + self.buffer.line_len(last);
        let text = lines.join("\n");
        let caret = start + text.chars().count();
        let selection = if self.sel.is_empty() { caret..caret } else { start..caret };
        self.md_replace(start..end, &text, selection);
    }

    /// A block inserted on its own lines at the caret (a table, a rule).
    pub fn md_insert_block(&mut self, block: &str, caret_in_block: usize) {
        let at = self.sel.range().end;
        let (line, column) = self.buffer.line_col(at);
        let current = self.buffer.line(line);
        let mut text = String::new();
        let mut offset = 0;
        if column > 0 || !current.trim().is_empty() {
            // After the current line, with a blank line between.
            let end = self.buffer.line_start(line) + self.buffer.line_len(line);
            text.push_str("\n\n");
            offset = 2;
            let block = block.trim_end_matches('\n');
            text.push_str(block);
            text.push('\n');
            let caret = end + offset + caret_in_block;
            self.md_replace(end..end, &text, caret..caret);
            return;
        }
        text.push_str(block);
        let caret = at + offset + caret_in_block;
        self.md_replace(at..at, &text, caret..caret);
    }

    /// Aligns the columns of every table of the document.
    pub fn md_format_tables(&mut self) {
        let lines: Vec<String> = (0..self.buffer.line_count()).map(|l| self.buffer.line(l)).collect();
        let mut tables = Vec::new();
        let mut line = 0;
        while line < lines.len() {
            match md::table_around(&lines, line) {
                Some(range) if range.start == line || range.contains(&line) => {
                    line = range.end;
                    tables.push(range);
                }
                _ => line += 1,
            }
        }
        if tables.is_empty() {
            return;
        }
        let (caret_line, caret_column) = self.buffer.line_col(self.sel.head);
        let mut new_lines = lines.clone();
        for range in tables.iter().rev() {
            let formatted = md::format_table(&lines[range.clone()]);
            new_lines.splice(range.clone(), formatted);
        }
        if new_lines != lines {
            let text = new_lines.join("\n");
            let end = self.buffer.len_chars();
            let caret_line = caret_line.min(new_lines.len().saturating_sub(1));
            let caret = new_lines[..caret_line].iter().map(|l| l.chars().count() + 1).sum::<usize>() + caret_column.min(new_lines[caret_line].chars().count());
            self.md_replace(0..end, &text, caret..caret);
        }
    }

    /// Whether a line is inside a fenced code block (lists and tables do not continue there).
    fn md_in_code(&self, line: usize) -> bool {
        let mut fence: Option<(char, usize)> = None;
        for index in 0..line {
            let text = self.buffer.line(index);
            let trimmed = text.trim_start();
            let Some(mark) = trimmed.chars().next().filter(|c| *c == '`' || *c == '~') else { continue };
            let run = trimmed.chars().take_while(|c| *c == mark).count();
            if run < 3 {
                continue;
            }
            fence = match fence {
                None => Some((mark, run)),
                Some((open, length)) if open == mark && run >= length && trimmed.trim_end().chars().all(|c| c == mark) => None,
                other => other,
            };
        }
        fence.is_some()
    }

    /// Enter in a list item or a quote: the next item, or the end of the list on an empty one.
    pub(super) fn md_enter(&mut self) -> bool {
        if !self.sel.is_empty() || !self.extra.is_empty() {
            return false;
        }
        let (line, column) = self.buffer.line_col(self.sel.head);
        if self.md_in_code(line) {
            return false;
        }
        let text = self.buffer.line(line);
        match md::enter_in_list(&text, column) {
            Some(md::EnterAction::Insert(prefix)) => {
                let at = self.sel.head;
                // The text after the caret goes to the new item, without its leading spaces.
                let rest: String = text.chars().skip(column).collect();
                let spaces = rest.chars().take_while(|c| *c == ' ').count();
                let caret = at + prefix.chars().count();
                self.md_replace(at..at + spaces, &prefix, caret..caret);
                true
            }
            Some(md::EnterAction::EndList(kept)) => {
                let start = self.buffer.line_start(line);
                let end = start + self.buffer.line_len(line);
                let caret = start + kept.chars().count();
                self.md_replace(start..end, &kept, caret..caret);
                true
            }
            None => false,
        }
    }

    /// Tab in a table: formats it and goes to the next cell (Shift+Tab: the previous one); a
    /// new row after the last cell. Tab on a list item indents it. False elsewhere.
    pub(super) fn md_tab(&mut self, back: bool) -> bool {
        if !self.extra.is_empty() {
            return false;
        }
        let (line, column) = self.buffer.line_col(self.sel.head);
        if self.md_in_code(line) {
            return false;
        }
        let lines: Vec<String> = (0..self.buffer.line_count()).map(|l| self.buffer.line(l)).collect();
        if let Some(table) = md::table_around(&lines, line) {
            let cell = md::cell_index(&lines[line], column);
            let mut formatted = md::format_table(&lines[table.clone()]);
            let columns = md::table_cells(&formatted[0]).map(|c| c.len()).unwrap_or(1);
            let row = line - table.start;
            // The next (or previous) cell, skipping the delimiter row.
            let (mut target_row, mut target_cell) = (row, cell);
            if back {
                if target_cell > 0 {
                    target_cell -= 1;
                } else if target_row > 0 {
                    target_row -= 1;
                    target_cell = columns - 1;
                }
                if target_row == 1 {
                    target_row = 0;
                }
            } else if target_cell + 1 < columns {
                target_cell += 1;
            } else {
                target_row += 1;
                target_cell = 0;
                if target_row == 1 {
                    target_row = 2;
                }
            }
            if target_row >= formatted.len() {
                // A new row.
                let empty = md::format_table(&[formatted[0].clone(), formatted[1].clone(), format!("|{}|", vec![" "; columns].join("|"))]);
                formatted.push(empty[2].clone());
            }
            let start = self.buffer.line_start(table.start);
            let end = self.buffer.line_start(table.end - 1) + self.buffer.line_len(table.end - 1);
            let column_in_row = md::cell_start(&formatted[target_row], target_cell).unwrap_or(0);
            let row_start: usize = formatted[..target_row].iter().map(|l| l.chars().count() + 1).sum();
            // The cell's text selected, as JetBrains does.
            let cell_text = md::table_cells(&formatted[target_row]).and_then(|c| c.get(target_cell).cloned()).unwrap_or_default();
            let caret = start + row_start + column_in_row;
            let text = formatted.join("\n");
            self.md_replace(start..end, &text, caret..caret + cell_text.chars().count());
            return true;
        }
        if self.sel.is_empty() && md::list_line(&lines[line]).is_some_and(|item| !item.marker.is_empty()) {
            self.indent_lines(back);
            return true;
        }
        false
    }

    /// Warnings on the links whose file or heading does not exist.
    pub(super) fn md_check_links(&mut self) {
        let text = self.buffer.text();
        let root = repo_root(&self.path);
        let rope = &self.buffer.rope;
        let position = |byte: usize| {
            let (line, character) = self.buffer.to_lsp(rope.byte_to_char(byte.min(rope.len_bytes())));
            crate::core::lsp::LspPosition { line, character }
        };
        let items: Vec<crate::core::lsp::LspDiagnostic> = md::broken_links(&text, &self.path, root.as_deref())
            .into_iter()
            .map(|(range, problem)| crate::core::lsp::LspDiagnostic {
                range: crate::core::lsp::LspRange { start: position(range.start), end: position(range.end) },
                severity: crate::core::build::Severity::Warning,
                code: "Markdown".into(),
                message: match problem {
                    md::BrokenLink::Anchor(anchor) => trf("No heading with the anchor #{0} in this file", &[&anchor]),
                    md::BrokenLink::File(path) => trf("{0} does not exist", &[&path.display().to_string()]),
                    md::BrokenLink::AnchorIn(anchor, file) => trf("No heading with the anchor #{0} in {1}", &[&anchor, &file]),
                },
            })
            .collect();
        self.diagnostic_sources.insert(super::editor::LOCAL_SYNTAX.into(), items);
        self.resolve_diagnostics();
    }

    /// The task box whose mark is at byte `offset` ticked or unticked.
    fn md_toggle_task(&mut self, offset: usize) {
        let rope = &self.buffer.rope;
        if offset >= rope.len_bytes() {
            return;
        }
        let at = rope.byte_to_char(offset);
        let replacement = match self.buffer.char(at) {
            Some(' ') => "x",
            Some('x' | 'X') => " ",
            _ => return,
        };
        let selection = self.sel;
        self.edit(false, move |buffer, _| {
            buffer.replace(at..at + 1, replacement);
            selection
        });
    }
}

/// The formatting shortcuts of a focused Markdown editor, as in JetBrains IDEs: Ctrl+B bold,
/// Ctrl+I italic, Ctrl+Shift+S strikethrough (unless the keymap uses it), Ctrl+Shift+C code,
/// Ctrl+Shift+K link. They win over the keymap in Markdown files.
pub fn shortcuts(ctx: &egui::Context, doc: &mut Doc, keymap: &super::keymap::Keymap) {
    use egui::{Key, Modifiers};
    let shortcuts: [(Modifiers, Key, &str); 5] = [
        (Modifiers::COMMAND, Key::B, "**"),
        (Modifiers::COMMAND, Key::I, "_"),
        (Modifiers::COMMAND | Modifiers::SHIFT, Key::S, "~~"),
        (Modifiers::COMMAND | Modifiers::SHIFT, Key::C, "`"),
        (Modifiers::COMMAND | Modifiers::SHIFT, Key::K, "link"),
    ];
    for (modifiers, key, marker) in shortcuts {
        // The bold and italic keys always; the others only where the keymap leaves them free.
        let free = matches!(key, Key::B | Key::I) || keymap.command_for(key, modifiers).is_none();
        if free && ctx.input_mut(|i| i.consume_key(modifiers, key)) {
            if marker == "link" {
                doc.md_link(false);
            } else {
                doc.md_wrap(marker);
            }
        }
    }
}

/// The "Markdown" entries of the editor's context menu.
pub fn context_menu(ui: &mut Ui, th: &Theme, doc: &mut Doc) {
    let enabled = !doc.read_only;
    let glyph = egui::RichText::new(icons::TITLE).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
    ui.menu_button((glyph, egui::RichText::new(tr("Markdown")).font(widgets::body())), |ui| {
        ui.set_min_width(240.0);
        for (glyph, label, shortcut, marker) in [
            (icons::FORMAT_BOLD, "Bold", "Ctrl+B", "**"),
            (icons::FORMAT_ITALIC, "Italic", "Ctrl+I", "_"),
            (icons::FORMAT_STRIKETHROUGH, "Strikethrough", "Ctrl+Shift+S", "~~"),
            (icons::CODE, "Code", "Ctrl+Shift+C", "`"),
        ] {
            if widgets::menu_item(ui, th, glyph, label, shortcut, enabled) {
                doc.md_wrap(marker);
                ui.close();
            }
        }
        if widgets::menu_item(ui, th, icons::LINK, "Link", "Ctrl+Shift+K", enabled) {
            doc.md_link(false);
            ui.close();
        }
        if widgets::menu_item(ui, th, icons::IMAGE, "Image", "", enabled) {
            doc.md_link(true);
            ui.close();
        }
        ui.separator();
        let current = md::heading_of(&doc.buffer.line(doc.caret_line_col().0));
        for level in 0..=6u8 {
            let label = if level == 0 { "Paragraph".to_string() } else { trf("Heading {0}", &[&level.to_string()]) };
            if widgets::menu_check(ui, th, current == level, &label) && enabled {
                doc.md_heading(level);
                ui.close();
            }
        }
        ui.separator();
        for (glyph, label, kind) in [
            (icons::FORMAT_LIST_BULLETED, "Bulleted list", LinePrefix::Bullet),
            (icons::FORMAT_LIST_NUMBERED, "Numbered list", LinePrefix::Numbered),
            (icons::CHECKLIST, "Task list", LinePrefix::Task),
            (icons::FORMAT_QUOTE, "Quote", LinePrefix::Quote),
        ] {
            if widgets::menu_item(ui, th, glyph, label, "", enabled) {
                doc.md_prefix(kind);
                ui.close();
            }
        }
        ui.separator();
        if widgets::menu_item(ui, th, icons::TABLE, "Insert table", "", enabled) {
            doc.md_insert_block(&md::table_template(3, 2), 2);
            ui.close();
        }
        if widgets::menu_item(ui, th, icons::HORIZONTAL_RULE, "Insert horizontal rule", "", enabled) {
            doc.md_insert_block("---\n", 4);
            ui.close();
        }
        if widgets::menu_item(ui, th, icons::FORMAT_ALIGN_LEFT, "Format tables", "", enabled) {
            doc.md_format_tables();
            ui.close();
        }
    });
}

// ------------------------------------------------------------------------ app

impl App {
    fn md_view(&mut self, path: &Path) -> &mut View {
        self.markdown.views.entry(path.to_path_buf()).or_insert_with(View::new)
    }

    /// Shows a Markdown file as `layout` (a generated page opens as its preview).
    pub(super) fn markdown_set_layout(&mut self, path: &Path, layout: Layout) {
        self.md_view(path).layout = layout;
    }

    /// The buttons at the right of a Markdown file's header: the three layouts and a menu.
    pub(super) fn markdown_header(&mut self, ui: &mut Ui, th: &Theme, path: &Path) {
        let c = th.c;
        let layout = self.md_view(path).layout;
        let mut chosen = None;
        let mut export = false;
        let mut browser = false;
        ui.spacing_mut().item_spacing.x = 0.0;
        let menu = widgets::icon_button(ui, th, icons::MORE_VERT, "More");
        egui::Popup::menu(&menu).show(|ui| {
            ui.set_min_width(220.0);
            if widgets::menu_item(ui, th, icons::OPEN_IN_BROWSER, "Open in browser", "", true) {
                browser = true;
            }
            if widgets::menu_item(ui, th, icons::HTML, "Export to HTML…", "", true) {
                export = true;
            }
        });
        ui.add_space(6.0);
        for (glyph, tooltip, value) in [(icons::VISIBILITY, "Preview only", Layout::Preview), (icons::VERTICAL_SPLIT, "Editor and preview", Layout::Split), (icons::NOTES, "Editor only", Layout::Editor)] {
            let selected = layout == value;
            let (fg, bg) = if selected { (c.on_secondary_container, c.secondary_container) } else { (c.on_surface_variant, Color32::TRANSPARENT) };
            let response = widgets::icon_button_tonal(ui, th, glyph, tooltip, bg, fg);
            if response.clicked() {
                chosen = Some(value);
            }
        }
        if let Some(value) = chosen {
            self.md_view(path).layout = value;
            // The last choice is how the next file opens, as in JetBrains IDEs.
            DEFAULT_LAYOUT.store(value.to_u8(), Ordering::Relaxed);
            self.db.set_setting(crate::core::db::keys::EDITOR_MARKDOWN_LAYOUT, &value.to_u8().to_string());
        }
        if export {
            self.markdown_export(path);
        }
        if browser {
            self.markdown_open_in_browser(path);
        }
    }

    /// Writes the document as an HTML page where the user chooses.
    fn markdown_export(&mut self, path: &Path) {
        let Some(doc) = self.docs.iter().find(|d| d.path == path) else { return };
        let title = md::headings(&doc.buffer.text()).first().map(|h| h.text.clone()).unwrap_or_else(|| doc.name.clone());
        let html = md::to_html(&doc.buffer.text(), &title);
        let name = format!("{}.html", path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "document".into()));
        let mut dialog = rfd::FileDialog::new().set_title(tr("Export to HTML")).add_filter("HTML", &["html", "htm"]).set_file_name(&name);
        if let Some(dir) = path.parent() {
            dialog = dialog.set_directory(dir);
        }
        let Some(target) = dialog.save_file() else { return };
        match std::fs::write(&target, html) {
            Ok(()) => self.toast(trf("Exported to {0}", &[&target.display().to_string()]), None),
            Err(error) => self.toast(trf("Could not write {0}: {1}", &[&target.display().to_string(), &error.to_string()]), Some(crate::core::build::Severity::Error)),
        }
    }

    /// The document as a page in the browser (a temporary file whose links and images point
    /// next to the document).
    fn markdown_open_in_browser(&mut self, path: &Path) {
        let Some(doc) = self.docs.iter().find(|d| d.path == path) else { return };
        let title = doc.name.clone();
        let mut html = md::to_html(&doc.buffer.text(), &title);
        if let Some(dir) = path.parent() {
            let base = url::Url::from_directory_path(dir).map(|u| u.to_string()).unwrap_or_default();
            html = html.replacen("<head>", &format!("<head>\n<base href=\"{base}\">"), 1);
        }
        let target = std::env::temp_dir().join(format!("nextide-preview-{}.html", path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()));
        match std::fs::write(&target, html) {
            Ok(()) => {
                let link = url::Url::from_file_path(&target).map(|u| u.to_string()).unwrap_or_else(|_| target.display().to_string());
                self.ctx.open_url(egui::OpenUrl::new_tab(link));
            }
            Err(error) => self.toast(trf("Could not write {0}: {1}", &[&target.display().to_string(), &error.to_string()]), Some(crate::core::build::Severity::Error)),
        }
    }

    /// The editor, its preview or both, and the formatting toolbar over the selection.
    pub(super) fn markdown_area(&mut self, ui: &mut Ui, th: &Theme, active: usize, lsp_ready: bool) -> Vec<EditorAction> {
        let path = self.docs[active].path.clone();
        self.markdown_receive_images();
        let layout = self.md_view(&path).layout;
        let rect = ui.available_rect_before_wrap();
        let mut actions = Vec::new();
        let mut acts = Vec::new();
        match layout {
            Layout::Editor => {
                actions = super::editor::show(ui, th, &mut self.docs[active], lsp_ready);
            }
            Layout::Preview => {
                acts = self.markdown_preview(ui, th, active, rect);
            }
            Layout::Split => {
                let ratio = self.md_view(&path).ratio.clamp(0.2, 0.8);
                let split = (rect.left() + rect.width() * ratio).round();
                let left = Rect::from_min_max(rect.min, pos2(split - 3.0, rect.bottom()));
                let right = Rect::from_min_max(pos2(split + 3.0, rect.top()), rect.max);
                let mut editor_ui = ui.new_child(egui::UiBuilder::new().max_rect(left).layout(egui::Layout::top_down(Align::Min)));
                actions = super::editor::show(&mut editor_ui, th, &mut self.docs[active], lsp_ready);
                acts = self.markdown_preview(ui, th, active, right);
                let gap = Rect::from_min_max(pos2(split - 3.0, rect.top()), pos2(split + 3.0, rect.bottom()));
                ui.painter().rect_filled(Rect::from_center_size(gap.center(), vec2(1.0, gap.height())), 0.0, th.c.outline_variant);
                let (delta, _) = widgets::sash(ui, th, &format!("md-split-{}", path.display()), gap, true);
                if delta != 0.0 && rect.width() > 0.0 {
                    let view = self.md_view(&path);
                    view.ratio = (view.ratio + delta / rect.width()).clamp(0.2, 0.8);
                }
                ui.allocate_rect(rect, Sense::hover());
            }
        }
        if layout != Layout::Preview {
            self.markdown_toolbar(ui, th, active);
        }
        for act in acts {
            match act {
                Act::Link(url) => self.markdown_follow(&path, &url),
                Act::Task(offset) => self.docs[active].md_toggle_task(offset),
                Act::Line(line) => {
                    let doc = &mut self.docs[active];
                    doc.goto(line, 0, 0);
                    doc.request_focus = true;
                }
                Act::Copy(text) => {
                    ui.ctx().copy_text(text);
                    self.toast(tr("Copied"), None);
                }
                Act::Zoom(step) => actions.push(EditorAction::Zoom { step }),
            }
        }
        actions
    }

    /// Ctrl+click in a Markdown file: the link at the char `at` followed. False elsewhere.
    pub(super) fn markdown_go_to(&mut self, index: usize, at: usize) -> bool {
        let Some(doc) = self.docs.get(index).filter(|d| d.language == Language::Markdown) else { return false };
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(at.min(doc.buffer.len_chars()));
        let path = doc.path.clone();
        match md::link_at(&text, byte) {
            Some((_, url)) => self.markdown_follow(&path, &url),
            None => self.toast(tr("No link here"), None),
        }
        true
    }

    /// Opens a link of a Markdown file: a page in the browser, a heading of the file, another
    /// file (at its heading or line).
    pub(super) fn markdown_follow(&mut self, path: &Path, url: &str) {
        let root = self.solution.as_ref().map(|s| s.root.clone()).or_else(|| repo_root(path));
        match md::resolve_link(path, root.as_deref(), url) {
            md::LinkTarget::Web(url) => self.ctx.open_url(egui::OpenUrl::new_tab(url)),
            md::LinkTarget::Anchor(anchor) => self.markdown_reveal(path, &anchor),
            md::LinkTarget::File { path: target, anchor, line } => {
                if !target.exists() {
                    self.toast(trf("{0} does not exist", &[&target.display().to_string()]), Some(crate::core::build::Severity::Warning));
                    return;
                }
                if target.is_dir() {
                    let _ = crate::core::media::reveal(&target);
                    return;
                }
                if !self.open_file(&target) {
                    return;
                }
                if let Some(line) = line {
                    if let Some(doc) = self.docs.iter_mut().find(|d| d.path == target) {
                        doc.goto(line.saturating_sub(1), 0, 0);
                    }
                } else if let Some(anchor) = anchor {
                    self.markdown_reveal(&target, &anchor);
                }
            }
        }
    }

    /// A heading of a Markdown file in view: in the editor (the caret on it) and the preview.
    fn markdown_reveal(&mut self, path: &Path, anchor: &str) {
        let Some(doc) = self.docs.iter_mut().find(|d| d.path == path) else { return };
        let headings = md::headings(&doc.buffer.text());
        let Some(heading) = headings.iter().find(|h| h.anchor.eq_ignore_ascii_case(anchor)) else {
            self.toast(trf("No heading with the anchor #{0}", &[anchor]), Some(crate::core::build::Severity::Warning));
            return;
        };
        doc.goto(heading.line, 0, 0);
        let anchor = heading.anchor.clone();
        let view = self.md_view(path);
        view.reveal_anchor = Some(anchor);
    }

    fn markdown_receive_images(&mut self) {
        let decoded: Vec<_> = std::mem::take(&mut *self.markdown.decoded.lock().unwrap_or_else(|p| p.into_inner()));
        for (key, result) in decoded {
            let picture = match result {
                Ok(image) => {
                    let size = vec2(image.resolution()[0] as f32, image.resolution()[1] as f32);
                    Picture::Ready(self.ctx.load_texture(format!("md:{key}"), image, egui::TextureOptions::LINEAR), size)
                }
                Err(_) => Picture::Failed,
            };
            self.markdown.images.insert(key, picture);
        }
    }

    /// The formatting toolbar over the selection, as in JetBrains IDEs.
    fn markdown_toolbar(&mut self, ui: &mut Ui, th: &Theme, active: usize) {
        let doc = &mut self.docs[active];
        if doc.sel.is_empty() || doc.read_only || !doc.extra.is_empty() {
            return;
        }
        let Some(caret) = doc.caret_rect() else { return };
        let id = egui::Id::unique(("md-toolbar", &doc.path));
        let focused = ui.memory(|m| m.has_focus(super::editor::editor_id(&doc.path)));
        let over_toolbar = ui.ctx().memory(|m| m.area_rect(id)).is_some_and(|r| ui.rect_contains_pointer(r.expand(6.0)));
        let dragging = ui.input(|i| i.pointer.primary_down()) && !over_toolbar;
        if !(focused || over_toolbar) || dragging {
            return;
        }
        // Above the first selected line.
        let (head_line, _) = doc.buffer.line_col(doc.sel.head);
        let first_line = doc.buffer.line_col(doc.sel.range().start).0;
        let top = caret.top() - (head_line - first_line) as f32 * caret.height();
        let clip = ui.clip_rect();
        if top < clip.top() + 30.0 || top > clip.bottom() {
            return;
        }
        let at = pos2(caret.left().clamp(clip.left() + 4.0, (clip.right() - 330.0).max(clip.left() + 4.0)), top - 40.0);
        let c = th.c;
        let mut wrap: Option<&str> = None;
        let mut link = false;
        let mut prefix: Option<LinePrefix> = None;
        let mut heading: Option<u8> = None;
        let current = md::heading_of(&doc.buffer.line(first_line));
        egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(at).show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(c.surface_container_high)
                .corner_radius(CornerRadius::same(8))
                .stroke(Stroke::new(1.0, c.outline_variant))
                .shadow(egui::epaint::Shadow { offset: [0, 2], blur: 8, spread: 0, color: Color32::from_black_alpha(60) })
                .inner_margin(Margin::symmetric(4, 2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (glyph, tooltip, marker) in [
                            (icons::FORMAT_BOLD, "Bold (Ctrl+B)", "**"),
                            (icons::FORMAT_ITALIC, "Italic (Ctrl+I)", "_"),
                            (icons::FORMAT_STRIKETHROUGH, "Strikethrough (Ctrl+Shift+S)", "~~"),
                            (icons::CODE, "Code (Ctrl+Shift+C)", "`"),
                        ] {
                            if widgets::icon_button(ui, th, glyph, tooltip).clicked() {
                                wrap = Some(marker);
                            }
                        }
                        if widgets::icon_button(ui, th, icons::LINK, "Link (Ctrl+Shift+K)").clicked() {
                            link = true;
                        }
                        ui.add_space(4.0);
                        let label = if current == 0 { "Paragraph".to_string() } else { format!("H{current}") };
                        let response = widgets::chip(ui, th, Some(icons::TITLE), &label, false).on_hover_text(tr("Heading level"));
                        egui::Popup::menu(&response).show(|ui| {
                            ui.set_min_width(150.0);
                            for level in 0..=6u8 {
                                let text = if level == 0 { "Paragraph".to_string() } else { trf("Heading {0}", &[&level.to_string()]) };
                                if widgets::menu_check(ui, th, current == level, &text) {
                                    heading = Some(level);
                                }
                            }
                        });
                        ui.add_space(4.0);
                        for (glyph, tooltip, kind) in [
                            (icons::FORMAT_LIST_BULLETED, "Bulleted list", LinePrefix::Bullet),
                            (icons::FORMAT_LIST_NUMBERED, "Numbered list", LinePrefix::Numbered),
                            (icons::CHECKLIST, "Task list", LinePrefix::Task),
                            (icons::FORMAT_QUOTE, "Quote", LinePrefix::Quote),
                        ] {
                            if widgets::icon_button(ui, th, glyph, tooltip).clicked() {
                                prefix = Some(kind);
                            }
                        }
                    });
                });
        });
        let acted = wrap.is_some() || link || prefix.is_some() || heading.is_some();
        if let Some(marker) = wrap {
            doc.md_wrap(marker);
        }
        if link {
            doc.md_link(false);
        }
        if let Some(kind) = prefix {
            doc.md_prefix(kind);
        }
        if let Some(level) = heading {
            doc.md_heading(level);
        }
        if acted {
            doc.request_focus = true;
        }
    }

    /// The preview in `rect`; returns what was clicked.
    fn markdown_preview(&mut self, ui: &mut Ui, th: &Theme, active: usize, rect: Rect) -> Vec<Act> {
        let path = self.docs[active].path.clone();
        let version = self.docs[active].buffer.version;
        let top_line = self.docs[active].top_line;
        let editor_shown = self.md_view(&path).layout == Layout::Split;
        // The document, parsed again when it changed.
        let parsed = match &self.md_view(&path).parsed {
            Some((v, parsed)) if *v == version => parsed.clone(),
            _ => {
                let parsed = Arc::new(md::parse(&self.docs[active].buffer.text()));
                self.md_view(&path).parsed = Some((version, parsed.clone()));
                parsed
            }
        };
        ui.painter().rect_filled(rect, 0.0, th.c.surface);
        let mut preview_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(Align::Min)));
        let ui = &mut preview_ui;
        // Ctrl + wheel: the text larger or smaller, with the editor's.
        let mut acts = Vec::new();
        let step = widgets::ctrl_wheel_step(ui);
        if step != 0 && ui.rect_contains_pointer(rect) {
            acts.push(Act::Zoom(step));
        }
        // Follow the editor: the block at its first visible line at the top.
        let view = self.markdown.views.get_mut(&path).expect("view");
        if editor_shown && view.followed != Some(top_line) {
            // Once the blocks have been placed (not in the first frame).
            if let Some(y) = follow_y(&view.anchors, top_line) {
                view.scroll_to = Some(y);
                view.followed = Some(top_line);
            }
        }
        if let Some(anchor) = view.reveal_anchor.clone() {
            if let Some(y) = view.headings.get(&anchor) {
                view.scroll_to = Some((*y - 8.0).max(0.0));
                view.reveal_anchor = None;
            }
        }
        let mut area = egui::ScrollArea::vertical().id_salt(("md-preview", &path)).auto_shrink([false, false]);
        if let Some(y) = view.scroll_to.take() {
            area = area.vertical_scroll_offset(y);
        }
        let width = rect.width();
        if (view.width - width).abs() > 0.5 {
            view.heights.clear();
            view.width = width;
        }
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let size = (th.editor_font_size + 1.5).clamp(10.0, 32.0);
        let mut heights = std::mem::take(&mut view.heights);
        heights.resize(parsed.blocks.len(), -1.0);
        let mut anchors = Vec::with_capacity(parsed.blocks.len());
        let mut headings = HashMap::new();
        let (images, decoded, codes) = (&mut self.markdown.images, self.markdown.decoded.clone(), &mut self.markdown.codes);
        let ctx = ui.ctx().clone();
        area.show_viewport(ui, |ui, viewport| {
            let margin = if width > 700.0 { 32.0 } else { 18.0 };
            let content_width = (width - 2.0 * margin - 12.0).clamp(120.0, 980.0);
            let left = ((width - content_width) / 2.0).max(margin);
            ui.add_space(16.0);
            let top = ui.cursor().top() - 16.0;
            ui.horizontal_top(|ui| {
                ui.add_space(left);
                ui.vertical(|ui| {
                    ui.set_width(content_width);
                    ui.set_max_width(content_width);
                    let mut painter = Painter { th, base: &base, images, decoded: &decoded, codes, ctx: &ctx, acts: &mut acts, headings: &mut headings, top, size, depth: 0 };
                    for (index, block) in parsed.blocks.iter().enumerate() {
                        let y = ui.cursor().top() - top;
                        anchors.push((block.line, y));
                        // Far from the screen: its room only.
                        let height = heights[index];
                        let visible = y + height.max(0.0) >= viewport.top() - 600.0 && y <= viewport.bottom() + 600.0;
                        if height >= 0.0 && !visible && !matches!(block.kind, BlockKind::Heading { .. }) {
                            ui.add_space(height);
                            continue;
                        }
                        let before = ui.cursor().top();
                        let response = ui.scope(|ui| painter.block(ui, block)).response;
                        // A double click on a block puts the editor's caret on it.
                        if ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary)) && ui.rect_contains_pointer(response.rect) {
                            painter.acts.push(Act::Line(block.line));
                        }
                        heights[index] = ui.cursor().top() - before;
                    }
                    if !parsed.footnotes.is_empty() {
                        painter.footnotes(ui, &parsed.footnotes);
                    }
                    if parsed.blocks.is_empty() && parsed.footnotes.is_empty() {
                        ui.add_space(24.0);
                        widgets::text(ui, tr("Nothing to preview yet."), widgets::body(), th.c.outline);
                    }
                });
            });
            ui.add_space(viewport.height() * 0.6);
        });
        let view = self.markdown.views.get_mut(&path).expect("view");
        view.heights = heights;
        view.anchors = anchors;
        view.headings = headings;
        acts
    }
}

/// The y of the preview matching the editor's first visible line, between the blocks around it.
fn follow_y(anchors: &[(usize, f32)], line: usize) -> Option<f32> {
    if anchors.is_empty() {
        return None;
    }
    if line == 0 {
        return Some(0.0);
    }
    let after = anchors.iter().position(|(l, _)| *l > line);
    match after {
        Some(0) => Some(0.0),
        Some(index) => {
            let (l0, y0) = anchors[index - 1];
            let (l1, y1) = anchors[index];
            let t = (line - l0) as f32 / (l1 - l0).max(1) as f32;
            Some(y0 + (y1 - y0) * t)
        }
        None => anchors.last().map(|(_, y)| *y),
    }
}

/// The folder of the Git repository holding a file (links starting with `/` start there).
fn repo_root(path: &Path) -> Option<PathBuf> {
    path.ancestors().skip(1).find(|dir| dir.join(".git").exists()).map(Path::to_path_buf)
}

// ------------------------------------------------------------------------ drawing

struct Painter<'a> {
    th: &'a Theme,
    base: &'a Path,
    images: &'a mut HashMap<String, Picture>,
    decoded: &'a Arc<Mutex<Vec<(String, Result<egui::ColorImage, String>)>>>,
    codes: &'a mut HashMap<u64, Arc<Code>>,
    ctx: &'a egui::Context,
    acts: &'a mut Vec<Act>,
    headings: &'a mut HashMap<String, f32>,
    /// Screen y of the top of the content (heading positions are kept from it).
    top: f32,
    /// The size of body text.
    size: f32,
    /// Nesting of lists (for the bullets).
    depth: usize,
}

impl Painter<'_> {
    fn body_font(&self) -> FontId {
        FontId::new(self.size, FontFamily::Proportional)
    }

    fn blocks(&mut self, ui: &mut Ui, blocks: &[Block]) {
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                ui.add_space(self.size * 0.6);
            }
            self.block(ui, block);
        }
    }

    fn block(&mut self, ui: &mut Ui, block: &Block) {
        let c = self.th.c;
        let gap = self.size * 0.75;
        match &block.kind {
            BlockKind::Heading { level, content, anchor } => {
                let scale = match level {
                    1 => 2.0,
                    2 => 1.5,
                    3 => 1.25,
                    4 => 1.0,
                    5 => 0.875,
                    _ => 0.85,
                };
                ui.add_space(if *level <= 2 { gap * 1.4 } else { gap });
                self.headings.insert(anchor.clone(), ui.cursor().top() - self.top);
                let color = if *level == 6 { c.on_surface_variant } else { c.on_surface };
                self.inline(ui, content, self.size * scale, color, super::theme::medium(), false);
                if *level <= 2 {
                    ui.add_space(4.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter().rect_filled(rect, 0.0, c.outline_variant);
                }
                ui.add_space(gap * 0.6);
            }
            BlockKind::Paragraph(content) => {
                self.inline(ui, content, self.size, c.on_surface, FontFamily::Proportional, false);
                ui.add_space(gap);
            }
            BlockKind::Html { content, centered, heading } => {
                let (size, family) = match heading {
                    Some(1) => (self.size * 2.0, super::theme::medium()),
                    Some(2) => (self.size * 1.5, super::theme::medium()),
                    Some(level) if *level <= 4 => (self.size * 1.2, super::theme::medium()),
                    _ => (self.size, FontFamily::Proportional),
                };
                self.inline(ui, content, size, c.on_surface, family, *centered);
                ui.add_space(gap);
            }
            BlockKind::Code { info, language, text } => {
                self.code(ui, info, *language, text);
                ui.add_space(gap);
            }
            BlockKind::FrontMatter(text) => {
                self.code(ui, "yaml", Some(Language::Yaml), text);
                ui.add_space(gap);
            }
            BlockKind::Math(text) => {
                self.code(ui, "math", None, text);
                ui.add_space(gap);
            }
            BlockKind::Rule => {
                ui.add_space(gap * 0.5);
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
                ui.painter().rect_filled(rect, CornerRadius::same(1), c.outline_variant);
                ui.add_space(gap * 1.5);
            }
            BlockKind::Quote { alert, blocks } => {
                let (bar, title): (Color32, Option<(&str, &str)>) = match alert {
                    Some(Alert::Note) => (c.info, Some((icons::INFO, Alert::Note.title()))),
                    Some(Alert::Tip) => (c.success, Some((icons::LIGHTBULB, Alert::Tip.title()))),
                    Some(Alert::Important) => (c.tertiary, Some((icons::REPORT, Alert::Important.title()))),
                    Some(Alert::Warning) => (c.warning, Some((icons::WARNING, Alert::Warning.title()))),
                    Some(Alert::Caution) => (c.error, Some((icons::ERROR, Alert::Caution.title()))),
                    None => (c.outline_variant, None),
                };
                let start = ui.cursor().top();
                ui.horizontal_top(|ui| {
                    ui.add_space(16.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        if let Some((glyph, text)) = title {
                            ui.horizontal(|ui| {
                                widgets::icon(ui, glyph, self.size + 2.0, bar);
                                ui.add_space(4.0);
                                ui.label(egui::RichText::new(tr(text)).font(FontId::new(self.size, super::theme::medium())).color(bar));
                            });
                            ui.add_space(4.0);
                        }
                        let saved = self.th;
                        let _ = saved;
                        self.quote_blocks(ui, blocks, alert.is_none());
                    });
                });
                let end = ui.min_rect().bottom().max(start + 4.0);
                let bar_rect = Rect::from_min_max(pos2(ui.min_rect().left(), start), pos2(ui.min_rect().left() + 4.0, end));
                ui.painter().rect_filled(bar_rect, CornerRadius::same(2), bar);
                ui.add_space(gap);
            }
            BlockKind::List { start, items } => {
                self.list(ui, *start, items);
                ui.add_space(gap * 0.6);
            }
            BlockKind::Table { alignments, head, rows } => {
                self.table(ui, alignments, head, rows);
                ui.add_space(gap);
            }
        }
    }

    /// The blocks of a quote: text in the muted colour.
    fn quote_blocks(&mut self, ui: &mut Ui, blocks: &[Block], muted: bool) {
        if muted {
            ui.visuals_mut().override_text_color = Some(self.th.c.on_surface_variant);
        }
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                ui.add_space(self.size * 0.3);
            }
            match &block.kind {
                BlockKind::Paragraph(content) if muted => {
                    self.inline(ui, content, self.size, self.th.c.on_surface_variant, FontFamily::Proportional, false);
                }
                _ => self.block(ui, block),
            }
        }
    }

    fn list(&mut self, ui: &mut Ui, start: Option<u64>, items: &[md::Item]) {
        let c = self.th.c;
        let depth = self.depth;
        let numbers = start.map(|s| (0..items.len()).map(|i| format!("{}.", s + i as u64)).collect::<Vec<_>>());
        let marker_width = match &numbers {
            Some(numbers) => numbers.iter().map(|n| widgets::text_width(ui, n, &self.body_font())).fold(0.0, f32::max) + 8.0,
            None => self.size * 1.3,
        };
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                ui.add_space(self.size * 0.25);
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let row = self.size * 1.45;
                // A task of a bulleted list: its box where the bullet would be, as on GitHub.
                let marker_width = if item.task.is_some() && numbers.is_none() { 0.0 } else { marker_width };
                let (rect, _) = ui.allocate_exact_size(vec2(marker_width, row), Sense::hover());
                match &numbers {
                    Some(numbers) => {
                        ui.painter().text(pos2(rect.right() - 6.0, rect.center().y), Align2::RIGHT_CENTER, &numbers[index], self.body_font(), c.on_surface_variant);
                    }
                    None if item.task.is_none() => {
                        // A disc, a circle, a square, by depth (drawn: not every font has them).
                        let center = pos2(rect.center().x, rect.top() + row / 2.0);
                        let radius = (self.size * 0.17).max(2.0);
                        match depth % 3 {
                            0 => {
                                ui.painter().circle_filled(center, radius, c.on_surface_variant);
                            }
                            1 => {
                                ui.painter().circle_stroke(center, radius, Stroke::new(1.2, c.on_surface_variant));
                            }
                            _ => {
                                ui.painter().rect_filled(Rect::from_center_size(center, Vec2::splat(radius * 1.7)), 0.0, c.on_surface_variant);
                            }
                        }
                    }
                    None => {}
                }
                if let Some(task) = &item.task {
                    let (rect, response) = ui.allocate_exact_size(vec2(self.size * 1.5, row), Sense::click());
                    let glyph = if task.checked { icons::CHECK_BOX } else { icons::CHECK_BOX_OUTLINE_BLANK };
                    let color = if task.checked { c.primary } else if response.hovered() { c.on_surface } else { c.on_surface_variant };
                    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, widgets::icon_font(self.size + 3.0), color);
                    if response.on_hover_text(tr("Tick or untick (changes the file)")).clicked() {
                        self.acts.push(Act::Task(task.offset));
                    }
                }
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    self.depth += 1;
                    let checked = item.task.as_ref().is_some_and(|t| t.checked);
                    for (block_index, block) in item.blocks.iter().enumerate() {
                        if block_index > 0 {
                            ui.add_space(self.size * 0.3);
                        }
                        match &block.kind {
                            // Tight items: their text without the space after a paragraph.
                            BlockKind::Paragraph(content) => {
                                let color = if checked { c.on_surface_variant } else { c.on_surface };
                                self.inline(ui, content, self.size, color, FontFamily::Proportional, false);
                            }
                            _ => self.block(ui, block),
                        }
                    }
                    self.depth -= 1;
                });
            });
        }
    }

    fn table(&mut self, ui: &mut Ui, alignments: &[ColumnAlign], head: &[md::Inline], rows: &[Vec<md::Inline>]) {
        let c = self.th.c;
        let columns = head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
        if columns == 0 {
            return;
        }
        let available = ui.available_width();
        let pad = vec2(12.0, 6.0);
        // Natural widths, then shared out when the table is wider than the room.
        let natural: Vec<f32> = (0..columns)
            .map(|col| {
                std::iter::once(head.get(col)).chain(rows.iter().map(|r| r.get(col))).flatten().map(|cell| self.measure(ui, cell, col == usize::MAX)).fold(24.0f32, f32::max).min(available * 0.6) + pad.x * 2.0
            })
            .collect();
        let total: f32 = natural.iter().sum();
        let widths: Vec<f32> = if total > available { natural.iter().map(|w| (w / total * available).max(48.0)).collect() } else { natural };
        let table_width: f32 = widths.iter().sum();
        let lay_row = |ui: &mut Ui, painter: &mut Self, cells: &[md::Inline], header: bool, index: usize| {
            let jobs: Vec<(Arc<egui::Galley>, Vec<(Range<usize>, String)>)> = (0..columns)
                .map(|col| {
                    let empty = Vec::new();
                    let cell = cells.get(col).unwrap_or(&empty);
                    let family = if header { super::theme::medium() } else { FontFamily::Proportional };
                    let (job, links) = painter.job(cell, painter.size * 0.95, c.on_surface, &family, widths[col] - pad.x * 2.0);
                    (ui.fonts_mut(|f| f.layout_job(job)), links)
                })
                .collect();
            let height = jobs.iter().map(|(g, _)| g.size().y).fold(0.0, f32::max) + pad.y * 2.0;
            let (rect, _) = ui.allocate_exact_size(vec2(table_width, height), Sense::hover());
            if header {
                ui.painter().rect_filled(rect, 0.0, c.surface_container);
            } else if index % 2 == 1 {
                ui.painter().rect_filled(rect, 0.0, c.surface_container_low);
            }
            let mut x = rect.left();
            for (col, (galley, links)) in jobs.into_iter().enumerate() {
                let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(widths[col], height));
                ui.painter().rect_stroke(cell, 0.0, Stroke::new(1.0, c.outline_variant), egui::StrokeKind::Inside);
                let inner = widths[col] - pad.x * 2.0;
                let offset = match alignments.get(col).copied().unwrap_or(ColumnAlign::None) {
                    ColumnAlign::Right => inner - galley.size().x,
                    ColumnAlign::Center => (inner - galley.size().x) / 2.0,
                    _ => 0.0,
                };
                let at = pos2(cell.left() + pad.x + offset.max(0.0), cell.top() + pad.y);
                if !links.is_empty() {
                    let response = ui.interact(Rect::from_min_size(at, galley.size()), ui.scope_id().with(("md-cell", index, col, header)), Sense::click());
                    painter.links(ui, &response, at, &galley, &links);
                }
                ui.painter().galley(at, galley, c.on_surface);
                x += widths[col];
            }
        };
        let painter = self;
        egui::ScrollArea::horizontal().id_salt(ui.next_auto_id()).auto_shrink([false, true]).max_width(available).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.vertical(|ui| {
                lay_row(ui, painter, head, true, 0);
                for (index, row) in rows.iter().enumerate() {
                    lay_row(ui, painter, row, false, index);
                }
            });
        });
    }

    /// The width of a cell's text on one line.
    fn measure(&self, ui: &Ui, cell: &[Span], _bold: bool) -> f32 {
        let (job, _) = self.job(cell, self.size * 0.95, self.th.c.on_surface, &FontFamily::Proportional, f32::INFINITY);
        ui.fonts_mut(|f| f.layout_job(job)).size().x
    }

    fn footnotes(&mut self, ui: &mut Ui, notes: &[(String, Vec<Block>)]) {
        let c = self.th.c;
        ui.add_space(self.size);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, c.outline_variant);
        ui.add_space(self.size * 0.5);
        let size = self.size;
        self.size = size * 0.85;
        for (index, (label, blocks)) in notes.iter().enumerate() {
            self.headings.insert(format!("fn-{label}"), ui.cursor().top() - self.top);
            ui.horizontal_top(|ui| {
                ui.label(egui::RichText::new(format!("{}.", index + 1)).font(self.body_font()).color(c.on_surface_variant));
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    self.blocks(ui, blocks);
                });
            });
        }
        self.size = size;
    }

    fn code(&mut self, ui: &mut Ui, info: &str, language: Option<Language>, text: &str) {
        let c = self.th.c;
        let language = language.unwrap_or(Language::Plain);
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (language.label(), text).hash(&mut hasher);
            hasher.finish()
        };
        if self.codes.len() > 400 {
            self.codes.clear();
        }
        let code = self.codes.entry(key).or_insert_with(|| Arc::new(Code::new(text, language))).clone();
        let width = ui.available_width();
        let mut copy = false;
        egui::Frame::NONE.fill(c.surface_container_low).corner_radius(CornerRadius::same(8)).stroke(Stroke::new(1.0, c.outline_variant)).inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.set_width(width - 24.0);
            let label = info.split_whitespace().next().unwrap_or("");
            let size = (self.size * 0.88).max(9.0);
            let job = super::hovercard::code_job(self.th, &code, size, width - 24.0);
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            let (rect, response) = ui.allocate_exact_size(vec2(width - 24.0, galley.size().y), Sense::hover());
            ui.painter().galley(rect.min, galley, c.on_surface);
            // The language and a copy button in the corner, the button while hovered.
            let corner = pos2(rect.right(), rect.top() - 4.0);
            if response.hovered() || ui.rect_contains_pointer(rect.expand(12.0)) {
                let button = Rect::from_min_size(pos2(corner.x - 24.0, corner.y), vec2(24.0, 24.0));
                let clicked = ui.interact(button, ui.scope_id().with(("md-copy", key)), Sense::click()).on_hover_text(tr("Copy"));
                ui.painter().text(button.center(), Align2::CENTER_CENTER, icons::CONTENT_COPY, widgets::icon_font(16.0), if clicked.hovered() { c.on_surface } else { c.on_surface_variant });
                copy = clicked.clicked();
            } else if !label.is_empty() {
                ui.painter().text(corner, Align2::RIGHT_TOP, label, widgets::small(), c.outline);
            }
        });
        if copy {
            self.acts.push(Act::Copy(text.to_string()));
        }
    }

    /// The text format of a span.
    fn format(&self, span: &Span, size: f32, color: Color32, family: &FontFamily) -> TextFormat {
        let c = self.th.c;
        let style = span.style;
        let mut size = size;
        if style.superscript || style.subscript {
            size *= 0.75;
        }
        let font = if style.code || style.math {
            widgets::mono(size * 0.9)
        } else if style.bold {
            FontId::new(size, super::theme::medium())
        } else {
            FontId::new(size, family.clone())
        };
        let mut color = if span.link.is_some() { c.primary } else { color };
        if style.math {
            color = self.th.syntax(Token::Number);
        }
        let mut format = TextFormat { font_id: font, color, italics: style.italic, valign: if style.superscript { Align::TOP } else if style.subscript { Align::BOTTOM } else { Align::Center }, ..Default::default() };
        if style.code {
            format.background = c.surface_container_high;
            format.background_corner_radius = CornerRadius::same(4);
            format.background_margin = Margin::symmetric(2, 0);
        }
        if style.strike {
            format.strikethrough = Stroke::new(1.0, color);
        }
        format
    }

    /// The layout of inline text and the links in it (char ranges of the job's text).
    fn job(&self, spans: &[Span], size: f32, color: Color32, family: &FontFamily, wrap: f32) -> (LayoutJob, Vec<(Range<usize>, String)>) {
        let mut job = LayoutJob { wrap: egui::text::TextWrapping { max_width: wrap, ..Default::default() }, ..Default::default() };
        let mut links = Vec::new();
        let mut chars = 0;
        for span in spans {
            let text = if span.image.is_some() { if span.text.is_empty() { "🖼".to_string() } else { span.text.clone() } } else { span.text.clone() };
            if text.is_empty() {
                continue;
            }
            let count = text.chars().count();
            if let Some(link) = &span.link {
                links.push((chars..chars + count, link.clone()));
            }
            job.append(&text, 0.0, self.format(span, size, color, family));
            chars += count;
        }
        (job, links)
    }

    /// Inline content: text, links and images; `centered` for HTML centred blocks.
    fn inline(&mut self, ui: &mut Ui, content: &[Span], size: f32, color: Color32, family: FontFamily, centered: bool) {
        if content.is_empty() {
            return;
        }
        let has_images = content.iter().any(|s| s.image.is_some());
        if !has_images && !centered {
            let (job, links) = self.job(content, size, color, &family, ui.available_width());
            self.text(ui, job, links);
            return;
        }
        // Line by line (hard breaks), images and text runs flowing.
        let mut lines: Vec<Vec<Span>> = vec![Vec::new()];
        for span in content {
            if span.image.is_some() {
                lines.last_mut().expect("line").push(span.clone());
                continue;
            }
            let mut parts = span.text.split('\n').peekable();
            while let Some(part) = parts.next() {
                if !part.is_empty() {
                    lines.last_mut().expect("line").push(Span { text: part.to_string(), ..span.clone() });
                }
                if parts.peek().is_some() {
                    lines.push(Vec::new());
                }
            }
        }
        let width = ui.available_width();
        for line in lines {
            if line.is_empty() {
                ui.add_space(size * 0.5);
                continue;
            }
            // Runs: consecutive text spans, or one image.
            let mut runs: Vec<Vec<Span>> = Vec::new();
            for span in line {
                let image = span.image.is_some();
                match runs.last_mut() {
                    Some(run) if !image && run.last().is_some_and(|s| s.image.is_none()) => run.push(span),
                    _ => runs.push(vec![span]),
                }
            }
            let leading = if centered {
                let total: f32 = runs
                    .iter()
                    .map(|run| match run[0].image.as_deref() {
                        Some(src) => self.image_size(src, width).x + 4.0,
                        None => {
                            let (job, _) = self.job(run, size, color, &family, f32::INFINITY);
                            ui.fonts_mut(|f| f.layout_job(job)).size().x
                        }
                    })
                    .sum();
                ((width - total) / 2.0).max(0.0)
            } else {
                0.0
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 4.0);
                if leading > 0.0 {
                    ui.add_space(leading);
                }
                for run in runs {
                    match run[0].image.clone() {
                        Some(src) => self.image(ui, &run[0], &src, width),
                        None => {
                            let (job, links) = self.job(&run, size, color, &family, ui.available_width());
                            self.text(ui, job, links);
                        }
                    }
                }
            });
        }
    }

    /// Text laid out in the flow of the ui, its links clickable.
    fn text(&mut self, ui: &mut Ui, job: LayoutJob, links: Vec<(Range<usize>, String)>) {
        let sense = if links.is_empty() { Sense::hover() } else { Sense::click() };
        let (at, galley, response) = egui::Label::new(job).wrap().sense(sense).selectable(false).layout_in_ui(ui);
        if !links.is_empty() {
            self.links(ui, &response, at, &galley, &links);
        }
        ui.painter().galley(at, galley, self.th.c.on_surface);
    }

    /// The link under the pointer: a hand, its destination as a tooltip; clicked, it opens.
    fn links(&mut self, ui: &Ui, response: &egui::Response, at: Pos2, galley: &egui::Galley, links: &[(Range<usize>, String)]) {
        let Some(pointer) = response.hover_pos() else { return };
        let index = galley.cursor_from_pos(pointer - at).index.0;
        // The char under the pointer, not the gap after the text.
        if !galley.rect.translate(at.to_vec2()).expand(2.0).contains(pointer) {
            return;
        }
        if let Some((_, url)) = links.iter().find(|(range, _)| range.contains(&index) || (index > 0 && range.contains(&(index - 1)) && range.end == index)) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            response.clone().on_hover_text_at_pointer(url.as_str());
            if response.clicked() {
                self.acts.push(Act::Link(url.clone()));
            }
        }
    }

    /// The key of an image: its path (relative to the document) or its URL.
    fn image_key(&self, src: &str) -> String {
        let lower = src.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return src.to_string();
        }
        let file = src.split(['?', '#']).next().unwrap_or(src);
        let decoded = match md::resolve_link(&self.base.join("doc.md"), None, file) {
            md::LinkTarget::File { path, .. } => path,
            _ => self.base.join(file),
        };
        decoded.to_string_lossy().to_string()
    }

    /// The size an image is drawn at (its own, fitted to the width), or of its placeholder.
    fn image_size(&mut self, src: &str, width: f32) -> Vec2 {
        let key = self.image_key(src);
        match self.images.get(&key) {
            Some(Picture::Ready(_, size)) => fit(*size, width),
            _ => vec2(140.0, self.size * 1.6),
        }
    }

    fn image(&mut self, ui: &mut Ui, span: &Span, src: &str, width: f32) {
        let c = self.th.c;
        let key = self.image_key(src);
        if !self.images.contains_key(&key) {
            self.images.insert(key.clone(), Picture::Loading);
            load_image(key.clone(), self.decoded.clone(), self.ctx.clone());
        }
        let response = match self.images.get(&key) {
            Some(Picture::Ready(texture, size)) => {
                let size = fit(*size, width);
                ui.add(egui::Image::new((texture.id(), size)).sense(Sense::click()))
            }
            other => {
                // A placeholder: the description (SVG badges, missing files, loading).
                let loading = matches!(other, Some(Picture::Loading));
                let text = if span.text.is_empty() { src.rsplit('/').next().unwrap_or(src).to_string() } else { span.text.clone() };
                let glyph = if loading { icons::HOURGLASS_EMPTY } else { icons::IMAGE };
                let font = FontId::new(self.size * 0.85, FontFamily::Proportional);
                let text_width = widgets::text_width(ui, &text, &font).min(width - 40.0);
                let (rect, response) = ui.allocate_exact_size(vec2(text_width + 34.0, self.size * 1.6), Sense::click());
                ui.painter().rect(rect.shrink2(vec2(1.0, 1.0)), CornerRadius::same(4), c.surface_container, Stroke::new(1.0, c.outline_variant), egui::StrokeKind::Inside);
                ui.painter().text(pos2(rect.left() + 14.0, rect.center().y), Align2::CENTER_CENTER, glyph, widgets::icon_font(self.size), c.on_surface_variant);
                let clip = Rect::from_min_max(pos2(rect.left() + 26.0, rect.top()), pos2(rect.right() - 4.0, rect.bottom()));
                ui.painter().with_clip_rect(clip).text(pos2(clip.left(), rect.center().y), Align2::LEFT_CENTER, &text, font, c.on_surface_variant);
                response
            }
        };
        ui.add_space(4.0);
        let response = response.on_hover_text(span.link.clone().unwrap_or_else(|| src.to_string()));
        if span.link.is_some() && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            if let Some(link) = &span.link {
                self.acts.push(Act::Link(link.clone()));
            }
        }
    }
}

/// An image's size fitted to the width (never enlarged).
fn fit(size: Vec2, width: f32) -> Vec2 {
    if size.x <= width || size.x <= 0.0 { size } else { size * (width / size.x) }
}

/// Reads (a file) or downloads (a URL) an image on a worker thread and decodes it.
fn load_image(key: String, decoded: Arc<Mutex<Vec<(String, Result<egui::ColorImage, String>)>>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let lower = key.to_ascii_lowercase();
        let bytes: Result<Vec<u8>, String> = if lower.starts_with("http://") || lower.starts_with("https://") {
            crate::core::net::agent().and_then(|agent| {
                let mut response = agent.get(&key).call().map_err(|e| e.to_string())?;
                response.body_mut().with_config().limit(16 * 1024 * 1024).read_to_vec().map_err(|e| e.to_string())
            })
        } else {
            std::fs::read(&key).map_err(|e| e.to_string())
        };
        let result = bytes.and_then(|bytes| {
            let image = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
            let image = if image.width() > 2048 || image.height() > 2048 { image.thumbnail(2048, 2048) } else { image };
            let rgba = image.to_rgba8();
            Ok(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
        });
        decoded.lock().unwrap_or_else(|p| p.into_inner()).push((key, result));
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Doc {
        Doc::from_text(Path::new("/tmp/notes.md"), text)
    }

    fn caret(doc: &mut Doc, at: usize) {
        doc.sel = Selection::caret(at);
    }

    #[test]
    fn the_preview_follows_the_editor_between_blocks() {
        let anchors = [(0, 0.0), (10, 100.0), (20, 300.0)];
        assert_eq!(follow_y(&anchors, 0), Some(0.0));
        assert_eq!(follow_y(&anchors, 15), Some(200.0));
        assert_eq!(follow_y(&anchors, 30), Some(300.0));
        assert_eq!(follow_y(&[], 3), None);
    }

    #[test]
    fn formatting_commands_edit_the_document() {
        let mut d = doc("make it bold\n");
        d.sel = Selection { anchor: 8, head: 12 };
        d.md_wrap("**");
        assert_eq!(d.buffer.text(), "make it **bold**\n");
        assert_eq!(d.sel.range(), 10..14);
        d.md_wrap("**");
        assert_eq!(d.buffer.text(), "make it bold\n");
        d.md_heading(2);
        assert_eq!(d.buffer.text(), "## make it bold\n");
        d.sel = Selection { anchor: 0, head: 3 };
        d.md_prefix(LinePrefix::Bullet);
        assert_eq!(d.buffer.text(), "- ## make it bold\n");
        let mut d = doc("see docs");
        d.sel = Selection { anchor: 4, head: 8 };
        d.md_link(false);
        assert_eq!(d.buffer.text(), "see [docs](url)");
        assert_eq!(d.buffer.slice(d.sel.range()), "url");
        // A URL pasted over a word links it; other text is pasted as usual.
        let mut d = doc("see docs");
        d.sel = Selection { anchor: 4, head: 8 };
        assert!(d.md_paste_link("https://x.y/docs\n"));
        assert_eq!(d.buffer.text(), "see [docs](https://x.y/docs)");
        d.sel = Selection { anchor: 0, head: 3 };
        assert!(!d.md_paste_link("not a url"));
        d.sel = Selection::caret(0);
        assert!(!d.md_paste_link("https://x.y"));
    }

    #[test]
    fn enter_and_tab_continue_lists_and_tables() {
        let mut d = doc("- first");
        caret(&mut d, 7);
        assert!(d.md_enter());
        assert_eq!(d.buffer.text(), "- first\n- ");
        assert!(d.md_enter(), "an empty item ends the list");
        assert_eq!(d.buffer.text(), "- first\n");
        let mut d = doc("plain");
        caret(&mut d, 5);
        assert!(!d.md_enter());
        // Not inside a code block.
        let mut d = doc("```yaml\n- item");
        let end = d.buffer.len_chars();
        caret(&mut d, end);
        assert!(!d.md_enter());
        let mut d = doc("```\ncode\n```\n- item");
        let end = d.buffer.len_chars();
        caret(&mut d, end);
        assert!(d.md_enter());

        let mut d = doc("| a | b |\n|---|---|\n| 1 | 2 |");
        caret(&mut d, 2);
        assert!(d.md_tab(false));
        assert_eq!(d.buffer.text(), "| a   | b   |\n|-----|-----|\n| 1   | 2   |");
        assert_eq!(d.buffer.slice(d.sel.range()), "b");
        assert!(d.md_tab(false), "to the first cell of the next row, past the delimiter");
        assert_eq!(d.buffer.slice(d.sel.range()), "1");
        assert!(d.md_tab(false));
        assert!(d.md_tab(false), "after the last cell: a new row");
        assert_eq!(d.buffer.line_count(), 4);
        assert!(d.md_tab(true));
        assert_eq!(d.buffer.slice(d.sel.range()), "2");

        let mut d = doc("- item");
        caret(&mut d, 3);
        assert!(d.md_tab(false));
        assert!(d.buffer.text().starts_with("    - item") || d.buffer.text().starts_with("\t- item"));
    }

    #[test]
    fn links_complete_files_folders_and_headings() {
        let dir = std::env::temp_dir().join(format!("nextide-mdc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/guide.md"), "# Guide\n\n## Install it\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        let labels = |d: &Doc| d.completion.as_ref().map(|c| c.filtered.iter().map(|i| c.items[*i].label.clone()).collect::<Vec<_>>()).unwrap_or_default();
        let mut d = Doc::from_text(&dir.join("README.md"), "# Top\n\nSee [it](");
        let end = d.buffer.len_chars();
        caret(&mut d, end);
        assert!(d.md_complete());
        assert_eq!(labels(&d), vec!["docs/", "notes.txt"]);
        // In a folder, then a heading of another file, then of this one.
        d.insert("docs/", false);
        assert!(d.md_complete());
        assert_eq!(labels(&d), vec!["guide.md"]);
        d.insert("guide.md#", false);
        assert!(d.md_complete());
        assert_eq!(labels(&d), vec!["guide", "install-it"]);
        let mut d = Doc::from_text(&dir.join("README.md"), "# Top\n\nSee [it](#");
        let end = d.buffer.len_chars();
        caret(&mut d, end);
        assert!(d.md_complete());
        assert_eq!(labels(&d), vec!["top"]);
        // Accepting replaces what was typed of the name.
        let mut d = Doc::from_text(&dir.join("README.md"), "[a](docs/gu");
        let end = d.buffer.len_chars();
        caret(&mut d, end);
        assert!(d.md_complete());
        d.accept_completion();
        assert_eq!(d.buffer.text(), "[a](docs/guide.md");
        let mut d = Doc::from_text(&dir.join("README.md"), "no link (here");
        let end = d.buffer.len_chars();
        caret(&mut d, end);
        assert!(!d.md_complete());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_boxes_are_ticked_from_the_preview() {
        let text = "- [ ] todo\n- [x] done\n";
        let mut d = doc(text);
        let parsed = md::parse(text);
        let BlockKind::List { items, .. } = &parsed.blocks[0].kind else { panic!() };
        let offsets: Vec<usize> = items.iter().map(|i| i.task.as_ref().unwrap().offset).collect();
        d.md_toggle_task(offsets[0]);
        d.md_toggle_task(offsets[1]);
        assert_eq!(d.buffer.text(), "- [x] todo\n- [ ] done\n");
    }

    #[test]
    fn tables_are_formatted_and_blocks_inserted() {
        let mut d = doc("text\n\n|a|bb|\n|-|-|\n|ccc|d|\n");
        caret(&mut d, 0);
        d.md_format_tables();
        assert_eq!(d.buffer.text(), "text\n\n| a   | bb  |\n|-----|-----|\n| ccc | d   |\n");
        let mut d = doc("intro");
        caret(&mut d, 5);
        d.md_insert_block("---\n", 4);
        assert_eq!(d.buffer.text(), "intro\n\n---\n");
    }
}
