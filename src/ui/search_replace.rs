//! Replace in the solution, from the Search window: a replace field, each result line shown
//! as it will be (the old text struck out in red, the new one in green), and Replace for an
//! occurrence, a file or everything (confirmed first). Open documents are changed through
//! their buffer (one undo step per file, left unsaved like any edit); closed files are
//! rewritten on disk in the background, each occurrence checked again first
//! (`core::replace`). The index and the results are refreshed afterwards.

use super::app::{App, Msg};
use super::dialogs::{ConfirmAction, Dialog};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::buffer::Selection;
use crate::core::index::{TextHit, TextSearchOptions};
use crate::core::i18n::{tr, trf};
use crate::core::replace::{self, FileOutcome, Matcher, Occurrence};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, Key, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The replace part of the Search window.
#[derive(Default)]
pub struct ReplaceState {
    /// The replace field is shown, with its text.
    pub text: Option<String>,
    pub focus: bool,
    /// The options the results were found with (the replacement uses the same).
    pub options: TextSearchOptions,
    /// Files being rewritten in the background.
    pub busy: bool,
}

impl ReplaceState {
    /// The matcher of the results and the replacement text, while replacing.
    pub fn preview(&self, searched: &str) -> Option<(Matcher, String)> {
        let template = self.text.clone()?;
        Some((Matcher::new(searched, self.options).ok()?, template))
    }
}

/// A line of the results as it will be after the replacement: the old text struck out in
/// red, the new text in green.
pub fn preview_job(th: &Theme, hit: &TextHit, shown: &str, offset: usize, matcher: &Matcher, template: &str, width: f32) -> LayoutJob {
    let c = th.c;
    let font = widgets::mono(12.0);
    let plain = TextFormat { font_id: font.clone(), color: c.on_surface_variant, ..Default::default() };
    let removed = TextFormat { font_id: font.clone(), color: c.error, background: Theme::alpha(c.error, 0.14), strikethrough: Stroke::new(1.0, c.error), ..Default::default() };
    let added = TextFormat { font_id: font, color: c.success, background: Theme::alpha(c.success, 0.16), ..Default::default() };
    let chars: Vec<char> = shown.chars().collect();
    let start = hit.column.saturating_sub(offset).min(chars.len());
    let end = (start + hit.length).min(chars.len());
    // The replacement as the matcher computes it on the whole line (groups, context).
    let byte = |column: usize| hit.text.char_indices().nth(column).map(|(b, _)| b).unwrap_or(hit.text.len());
    let range = byte(hit.column)..byte(hit.column + hit.length);
    let new_text = if range.end <= hit.text.len() { matcher.replacement(&hit.text, range, template) } else { template.to_string() };
    let mut job = LayoutJob::default();
    // A match far in a long line: the start of the line is cut so the change shows.
    let lead = if start > 28 { start - 12 } else { 0 };
    if lead > 0 {
        job.append("…", 0.0, plain.clone());
    }
    job.append(&chars[lead..start].iter().collect::<String>(), 0.0, plain.clone());
    job.append(&chars[start..end].iter().collect::<String>(), 0.0, removed);
    job.append(&new_text.replace('\n', "⏎").replace('\t', "    "), 0.0, added);
    job.append(&chars[end..].iter().collect::<String>(), 0.0, plain);
    job.wrap = egui::text::TextWrapping { max_width: width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    job
}

/// A small button at the right end of a result row (shown while the row is hovered).
pub fn row_button(ui: &mut Ui, th: &Theme, row: Rect, right_margin: f32, id: impl std::hash::Hash + std::fmt::Debug, glyph: &str, tip: &str) -> bool {
    let rect = Rect::from_center_size(pos2(row.right() - right_margin - 11.0, row.center().y), vec2(22.0, 20.0));
    let response = ui.interact(rect, ui.scope_id().with(("replace-row", id)), Sense::click());
    let color = if response.hovered() { th.c.primary } else { th.c.on_surface_variant };
    ui.painter().rect_filled(rect, 5.0, if response.hovered() { Theme::alpha(th.c.primary, 0.14) } else { th.c.surface_container_high });
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, widgets::icon_font(15.0), color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr(tip)).clicked()
}

impl App {
    /// Replace in files: the Search window with its replace field.
    pub(super) fn open_replace_in_files(&mut self) {
        self.run_command(super::keymap::Command::FindInFiles);
        let state = &mut self.search.replace;
        state.text.get_or_insert_with(String::new);
        state.focus = !self.search.query.is_empty();
        self.search.focus = self.search.query.is_empty();
    }

    /// The replace field under the query of the Search window, with Replace all.
    pub(super) fn search_replace_field(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut text) = self.search.replace.text.take() else { return };
        let mut replace_all = false;
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let hint = if self.search.options.regex { "Replace with ($1, ${name})" } else { "Replace with" };
            let response = widgets::text_field(ui, th, &mut text, hint, Some(icons::FIND_REPLACE), ui.available_width() - 10.0, true);
            if self.search.replace.focus {
                response.request_focus();
                self.search.replace.focus = false;
            }
            if response.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::ALT, Key::Enter)) {
                replace_all = true;
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let count = self.search.results.len();
            let usable = count > 0 && !self.search.busy && !self.search.replace.busy && self.search.searched == self.search.query;
            ui.add_enabled_ui(usable, |ui| {
                if widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::FIND_REPLACE), "Replace all").on_hover_text("Replace every occurrence found (Ctrl+Alt+Enter); asks first").clicked() {
                    replace_all = true;
                }
            });
            if self.search.replace.busy {
                ui.spinner();
                widgets::text(ui, "Replacing…", widgets::small(), th.c.on_surface_variant);
            } else if self.search.searched != self.search.query && !self.search.query.is_empty() {
                widgets::text(ui, "Press Enter to search first", widgets::small(), th.c.outline);
            }
        });
        self.search.replace.text = Some(text);
        if replace_all && !self.search.results.is_empty() && !self.search.replace.busy {
            self.confirm_replace_all();
        }
    }

    /// Asks before replacing every result.
    fn confirm_replace_all(&mut self) {
        let occurrences = self.search.results.len();
        let files = self.search.results.iter().map(|h| &h.path).collect::<std::collections::BTreeSet<_>>().len();
        let with = self.search.replace.text.clone().unwrap_or_default();
        let question = match (occurrences == 1, files == 1) {
            (true, _) => "Replace {0} occurrence of “{1}” with “{2}” in {3} file?",
            (false, true) => "Replace {0} occurrences of “{1}” with “{2}” in {3} file?",
            (false, false) => "Replace {0} occurrences of “{1}” with “{2}” in {3} files?",
        };
        let message = format!(
            "{}\n\n{}",
            trf(question, &[&occurrences.to_string(), &self.search.searched, &with, &files.to_string()]),
            tr("Open files are changed in their editor (undo works there, save them afterwards); the other files are written now.")
        );
        self.dialog = Some(Dialog::Confirm { title: "Replace in files".into(), message, confirm: trf("Replace {0}", &[&occurrences.to_string()]), action: ConfirmAction::ReplaceInFiles });
    }

    /// Every result replaced (after the confirmation).
    pub(super) fn replace_all_in_solution(&mut self) {
        let hits = self.search.results.clone();
        self.replace_hits(hits);
    }

    /// Replaces some results: one occurrence, those of a file, or all.
    pub(super) fn replace_hits(&mut self, hits: Vec<TextHit>) {
        let Some((matcher, template)) = self.search.replace.preview(&self.search.searched) else { return };
        let mut by_file: BTreeMap<PathBuf, Vec<Occurrence>> = BTreeMap::new();
        for hit in &hits {
            by_file.entry(hit.path.clone()).or_default().push(Occurrence { line: hit.line, column: hit.column, length: hit.length });
        }
        let mut outcome = FileOutcome::default();
        let mut files = 0;
        let mut on_disk: Vec<(PathBuf, Vec<Occurrence>)> = Vec::new();
        for (path, occurrences) in by_file {
            let Some(index) = self.doc_index(&path) else {
                on_disk.push((path, occurrences));
                continue;
            };
            let doc = &mut self.docs[index];
            if doc.read_only {
                outcome.skipped += occurrences.len();
                continue;
            }
            let buffer = &doc.buffer;
            let line_text = |line: usize| (line < buffer.line_count()).then(|| buffer.line(line));
            let (edits, skipped) = replace::plan(&occurrences, &line_text, &matcher, &template);
            outcome.skipped += skipped;
            if edits.is_empty() {
                continue;
            }
            // One undo step per file; the caret stays on the same text.
            let before = doc.sel;
            let caret = before.head;
            let mut shift: isize = 0;
            doc.buffer.begin(before);
            for edit in edits.iter().rev() {
                let start = doc.buffer.char_at(edit.line, edit.columns.start);
                let end = doc.buffer.char_at(edit.line, edit.columns.end);
                if end <= caret {
                    shift += edit.text.replace("\r\n", "\n").chars().count() as isize - (end - start) as isize;
                }
                doc.buffer.replace(start..end, &edit.text);
            }
            let after = Selection::caret(((caret as isize + shift).max(0) as usize).min(doc.buffer.len_chars()));
            doc.buffer.commit(after, false);
            doc.sel = after;
            outcome.replaced += edits.len();
            files += 1;
        }
        if on_disk.is_empty() {
            self.replaced_in_files(Vec::new(), outcome, files);
            return;
        }
        self.search.replace.busy = true;
        let (index, root) = (self.index.clone(), self.solution.as_ref().map(|s| s.root.clone()));
        self.spawn(move |tx, _| {
            let mut results = Vec::new();
            for (path, occurrences) in on_disk {
                let result = replace::replace_in_file(&path, &occurrences, &matcher, &template);
                if let (Some(root), Ok(done)) = (&root, &result) {
                    if done.replaced > 0 {
                        let _ = index.update_file(root, &path);
                    }
                }
                results.push((path, result));
            }
            let _ = tx.send(Msg::ReplacedInFiles { results, in_buffers: outcome, buffer_files: files });
        });
    }

    /// The end of a replacement: what was done, then the results found again.
    pub(super) fn replaced_in_files(&mut self, results: Vec<(PathBuf, Result<FileOutcome, String>)>, in_buffers: FileOutcome, buffer_files: usize) {
        self.search.replace.busy = false;
        let mut outcome = in_buffers;
        let mut files = buffer_files;
        let mut written: Vec<PathBuf> = Vec::new();
        let mut failed: Vec<String> = Vec::new();
        for (path, result) in results {
            match result {
                Ok(done) => {
                    outcome.replaced += done.replaced;
                    outcome.skipped += done.skipped;
                    if done.replaced > 0 {
                        files += 1;
                        written.push(path);
                    }
                }
                Err(error) => failed.push(error),
            }
        }
        // The servers and the explorer learn about the files written (the index already did).
        for (_, client) in self.all_clients() {
            client.files_changed(&written);
        }
        if !written.is_empty() {
            self.code_vision_outdated();
            self.workspace_outdated = true;
        }
        let mut text = match (outcome.replaced, files) {
            (0, _) => tr("Nothing was replaced").to_string(),
            (1, _) => tr("Replaced 1 occurrence").to_string(),
            (n, 1) => trf("Replaced {0} occurrences in 1 file", &[&n.to_string()]),
            (n, f) => trf("Replaced {0} occurrences in {1} files", &[&n.to_string(), &f.to_string()]),
        };
        if outcome.skipped > 0 {
            text.push_str(&trf(" · {0} skipped (changed since the search)", &[&outcome.skipped.to_string()]));
        }
        if let Some(first) = failed.first() {
            text.push_str(&format!(" · {first}"));
        }
        let severity = if failed.is_empty() && outcome.skipped == 0 { None } else { Some(crate::core::build::Severity::Warning) };
        self.toast(text, severity);
        if !self.search.searched.is_empty() {
            self.search.query = self.search.searched.clone();
            self.search_in_files();
        }
    }

    /// Search results with the open documents that have unsaved changes searched in their
    /// buffer instead of on disk (so a replacement made there shows at once).
    pub(super) fn with_open_documents(&self, mut hits: Vec<TextHit>) -> Vec<TextHit> {
        let modified: Vec<&super::editor::Doc> = self.docs.iter().filter(|d| d.buffer.is_modified() && d.media.is_none()).collect();
        if modified.is_empty() || self.search.searched.is_empty() {
            return hits;
        }
        let Ok(matcher) = Matcher::new(&self.search.searched, self.search.replace.options) else { return hits };
        let root = self.solution.as_ref().map(|s| s.root.clone());
        for doc in modified {
            if root.as_ref().is_some_and(|r| !doc.path.starts_with(r)) {
                continue;
            }
            hits.retain(|h| !crate::core::paths::same_path(&h.path, &doc.path));
            for line in 0..doc.buffer.line_count() {
                let text = doc.buffer.line(line);
                for found in matcher.find_all(&text, 0..text.len(), 200) {
                    hits.push(TextHit { path: doc.path.clone(), line: line + 1, column: text[..found.start].chars().count(), length: text[found].chars().count(), text: text.chars().take(400).collect() });
                }
            }
        }
        hits.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)).then(a.column.cmp(&b.column)));
        hits.truncate(2000);
        hits
    }
}

/// The colour of the replace toggle in the Search window's header.
pub fn toggle_colors(th: &Theme, on: bool) -> (Color32, Color32) {
    if on { (th.c.primary_container, th.c.on_primary_container) } else { (Color32::TRANSPARENT, th.c.on_surface_variant) }
}
