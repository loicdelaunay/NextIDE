//! The `.resx` editor: the resources of a neutral file and of its culture files in one grid
//! (a column per culture), edited in place, with the XML one click away in the tab header.
//! The document's own file follows every change in its buffer (so save, undo of the text and
//! the unsaved mark work as usual); the other culture files are written when it is saved.

use super::app::App;
use super::icons;
use super::tech;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::i18n::{tr, tr_in, trf};
use crate::core::resx::{ResxFile, ResxSet};
use egui::{Align, CornerRadius, Id, Key, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct ResxState {
    editors: HashMap<PathBuf, ResxEditor>,
    /// Documents shown as XML instead of the grid.
    xml: HashSet<PathBuf>,
}

struct CellEdit {
    row: String,
    col: usize,
    text: String,
    focus: bool,
}

enum PromptKind {
    Add,
    Rename(String),
    Culture,
}

struct Prompt {
    kind: PromptKind,
    text: String,
    error: Option<String>,
}

struct ResxEditor {
    set: ResxSet,
    /// The file of the document (its column), synced with its buffer at `synced`.
    primary: usize,
    synced: u64,
    /// The text on disk of the other files, to tell which ones changed.
    saved: HashMap<PathBuf, String>,
    undo: Vec<ResxSet>,
    redo: Vec<ResxSet>,
    filter: String,
    missing_only: bool,
    /// Column and descending.
    sort: Option<(usize, bool)>,
    selected: BTreeSet<String>,
    anchor: Option<String>,
    cursor: Option<(String, usize)>,
    edit: Option<CellEdit>,
    popup: Option<CellEdit>,
    prompt: Option<Prompt>,
    /// The XML of the document does not parse (being edited as text).
    error: Option<String>,
    scroll_to: Option<String>,
    /// The grid has the keyboard (arrows, Enter, Delete, Ctrl+C / V / Z / Y / D).
    active: bool,
}

/// What the grid asked for this frame.
enum Op {
    Set(String, usize, String),
    Add(String),
    Rename(String, String),
    Delete(Vec<String>),
    Duplicate(Vec<String>),
    Culture(String),
    Paste(String),
    Undo,
    Redo,
}

impl ResxEditor {
    fn columns(&self) -> usize {
        self.set.files.len() + 2
    }

    fn comment_col(&self) -> usize {
        self.set.files.len() + 1
    }

    fn cell_text(&self, row: &str, col: usize) -> String {
        if col == 0 {
            row.to_string()
        } else if col == self.comment_col() {
            self.set.comment(row)
        } else {
            self.set.entry(row, col - 1).map(|e| if e.is_string() { e.value.clone() } else { e.describe() }).unwrap_or_default()
        }
    }

    fn editable(&self, row: &str, col: usize) -> bool {
        !(self.set.is_read_only(row) && col != self.comment_col())
    }

    /// The rows shown: filtered, then sorted.
    fn rows(&self) -> Vec<String> {
        let filter = self.filter.to_lowercase();
        let mut rows: Vec<String> = self
            .set
            .names()
            .into_iter()
            .filter(|name| !self.missing_only || self.set.missing_count(name) > 0)
            .filter(|name| filter.is_empty() || (0..self.columns()).any(|col| self.cell_text(name, col).to_lowercase().contains(&filter)))
            .collect();
        if let Some((col, descending)) = self.sort {
            rows.sort_by_cached_key(|name| self.cell_text(name, col).to_lowercase());
            if descending {
                rows.reverse();
            }
        }
        rows
    }

    fn pending_files(&self) -> Vec<usize> {
        (0..self.set.files.len()).filter(|i| *i != self.primary).filter(|i| self.saved.get(&self.set.files[*i].path).is_none_or(|text| *text != self.set.files[*i].file.serialize())).collect()
    }

    fn apply(&mut self, op: Op) -> Result<(), String> {
        match op {
            Op::Undo => {
                let previous = self.undo.pop().ok_or("Nothing to undo.")?;
                self.redo.push(std::mem::replace(&mut self.set, previous));
                return Ok(());
            }
            Op::Redo => {
                let next = self.redo.pop().ok_or("Nothing to redo.")?;
                self.undo.push(std::mem::replace(&mut self.set, next));
                return Ok(());
            }
            _ => {}
        }
        let before = self.set.clone();
        match op {
            Op::Set(row, col, text) => {
                if col == 0 {
                    self.set.rename(&row, &text)?;
                    self.rename_selection(&row, text.trim());
                } else if col == self.comment_col() {
                    self.set.set_comment(&row, &text);
                } else {
                    self.set.set_value(&row, col - 1, &text);
                }
            }
            Op::Add(name) => {
                self.set.add(&name)?;
                let name = name.trim().to_string();
                self.selected = [name.clone()].into();
                self.cursor = Some((name.clone(), 1));
                self.scroll_to = Some(name);
            }
            Op::Rename(from, to) => {
                self.set.rename(&from, &to)?;
                self.rename_selection(&from, to.trim());
            }
            Op::Delete(rows) => {
                for row in &rows {
                    self.set.remove(row);
                }
                self.selected.clear();
                self.cursor = None;
            }
            Op::Duplicate(rows) => {
                let copies: Vec<String> = rows.iter().map(|row| self.set.duplicate(row)).collect();
                self.scroll_to = copies.last().cloned();
                self.selected = copies.into_iter().collect();
            }
            Op::Culture(culture) => {
                self.set.add_culture(&culture)?;
                // The document's column may have moved.
                self.primary = self.set.files.iter().position(|f| f.path == before.files[self.primary].path).unwrap_or(0);
            }
            Op::Paste(text) => {
                let touched = self.set.paste_tsv(&text);
                if touched.is_empty() {
                    return Err("The clipboard holds no rows (Name, values, comment separated by tabs).".into());
                }
                self.selected = touched.into_iter().collect();
            }
            Op::Undo | Op::Redo => {}
        }
        if self.set != before {
            self.undo.push(before);
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
        Ok(())
    }

    fn rename_selection(&mut self, from: &str, to: &str) {
        if self.selected.remove(from) {
            self.selected.insert(to.to_string());
        }
        if let Some((row, _)) = &mut self.cursor {
            if row == from {
                *row = to.to_string();
            }
        }
    }
}

impl App {
    pub(super) fn resx_grid_shown(&self, path: &Path) -> bool {
        !self.tech.resx.xml.contains(path)
    }

    pub(super) fn resx_show_grid(&mut self, path: &Path, grid: bool) {
        if grid {
            self.tech.resx.xml.remove(path);
        } else {
            self.tech.resx.xml.insert(path.to_path_buf());
            if let Some(doc) = self.docs.iter_mut().find(|d| d.path == path) {
                doc.request_focus = true;
            }
        }
    }

    /// Culture files changed in the grid and not written yet.
    pub(super) fn resx_pending(&self, path: &Path) -> bool {
        self.tech.resx.editors.get(path).is_some_and(|e| !e.pending_files().is_empty())
    }

    /// The document was saved: the culture files changed in the grid are written too.
    pub(super) fn resx_saved(&mut self, path: &Path) {
        let Some(editor) = self.tech.resx.editors.get_mut(path) else { return };
        let mut written = Vec::new();
        let mut errors = Vec::new();
        for index in editor.pending_files() {
            let file = &editor.set.files[index];
            match std::fs::write(&file.path, file.file.to_bytes()) {
                Ok(()) => {
                    editor.saved.insert(file.path.clone(), file.file.serialize());
                    written.push((file.path.clone(), String::from_utf8_lossy(&file.file.to_bytes()).to_string()));
                }
                Err(e) => errors.push(format!("{}: {e}", file.path.display())),
            }
        }
        // A culture file also open in a tab (unchanged there) shows what was written.
        for (file, text) in &written {
            if let Some(doc) = self.docs.iter_mut().find(|d| crate::core::paths::same_path(&d.path, file) && !d.buffer.is_modified()) {
                let sel = doc.sel;
                doc.buffer.set_text(text.strip_prefix('\u{feff}').unwrap_or(text), sel);
                doc.buffer.mark_saved();
            }
        }
        if !written.is_empty() {
            let paths: Vec<PathBuf> = written.into_iter().map(|(p, _)| p).collect();
            self.files_changed(&paths);
        }
        if !errors.is_empty() {
            self.error(trf("Could not write {0}", &[&errors.join(", ")]));
        }
    }

    /// Each frame: forgets the grids of closed documents, shows the grids' dialogs.
    pub(super) fn resx_frame(&mut self, ui: &mut Ui, th: &Theme) {
        let open: HashSet<PathBuf> = self.docs.iter().map(|d| d.path.clone()).collect();
        self.tech.resx.editors.retain(|p, _| open.contains(p));
        self.tech.resx.xml.retain(|p| open.contains(p));
        let paths: Vec<PathBuf> = self.tech.resx.editors.iter().filter(|(_, e)| e.popup.is_some() || e.prompt.is_some()).map(|(p, _)| p.clone()).collect();
        for path in paths {
            let mut ops = Vec::new();
            let Some(editor) = self.tech.resx.editors.get_mut(&path) else { continue };
            resx_dialogs(ui, th, editor, &mut ops);
            self.resx_apply(&path, ops);
        }
    }

    /// Creates the grid of a document, or brings it up to date with the document's text.
    fn resx_sync(&mut self, active: usize) {
        let doc = &self.docs[active];
        let path = doc.path.clone();
        let version = doc.buffer.version;
        match self.tech.resx.editors.get_mut(&path) {
            Some(editor) if editor.synced == version => {}
            Some(editor) => {
                match ResxFile::parse(&doc.buffer.text()) {
                    Ok(file) => {
                        editor.set.files[editor.primary].file = file;
                        editor.error = None;
                    }
                    Err(error) => editor.error = Some(error),
                }
                editor.synced = version;
            }
            None => {
                let texts: HashMap<PathBuf, String> = self.docs.iter().filter(|d| crate::core::resx::is_resx(&d.path)).map(|d| (d.path.clone(), d.buffer.text())).collect();
                let loaded = ResxSet::load(&path, |p| texts.iter().find(|(k, _)| crate::core::paths::same_path(k, p)).map(|(_, t)| t.clone()));
                let set = match loaded {
                    Ok(set) => set,
                    Err(error) => {
                        // Shown as XML with the reason.
                        self.tech.resx.xml.insert(path.clone());
                        self.error(error);
                        return;
                    }
                };
                let primary = set.index_of(&path).unwrap_or(0);
                let saved = set.files.iter().map(|f| (f.path.clone(), f.file.serialize())).collect();
                self.tech.resx.editors.insert(
                    path,
                    ResxEditor {
                        set,
                        primary,
                        synced: version,
                        saved,
                        undo: vec![],
                        redo: vec![],
                        filter: String::new(),
                        missing_only: false,
                        sort: None,
                        selected: BTreeSet::new(),
                        anchor: None,
                        cursor: None,
                        edit: None,
                        popup: None,
                        prompt: None,
                        error: None,
                        scroll_to: None,
                        active: false,
                    },
                );
            }
        }
    }

    /// Applies the grid's operations, then writes the document's file into its buffer.
    fn resx_apply(&mut self, path: &Path, ops: Vec<Op>) {
        if ops.is_empty() {
            return;
        }
        let Some(editor) = self.tech.resx.editors.get_mut(path) else { return };
        let mut error = None;
        for op in ops {
            if let Err(e) = editor.apply(op) {
                error = Some(e);
            }
        }
        let text = editor.set.files[editor.primary].file.serialize();
        if let Some(doc) = self.docs.iter_mut().find(|d| d.path == path) {
            let sel = doc.sel;
            doc.buffer.set_text(&text, sel);
            let version = doc.buffer.version;
            if let Some(editor) = self.tech.resx.editors.get_mut(path) {
                editor.synced = version;
            }
        }
        if let Some(error) = error {
            self.toast(error, Some(crate::core::build::Severity::Warning));
        }
    }

    pub(super) fn resx_view(&mut self, ui: &mut Ui, th: &Theme, active: usize) {
        self.resx_sync(active);
        let path = self.docs[active].path.clone();
        let c = th.c;
        let mut ops: Vec<Op> = Vec::new();
        let mut save = false;
        let mut show_xml = false;
        let Some(editor) = self.tech.resx.editors.get_mut(&path) else {
            return;
        };
        if let Some(error) = editor.error.clone() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                widgets::icon(ui, icons::ERROR, 40.0, c.error);
                widgets::text(ui, "The XML of this file does not parse", widgets::title(), c.on_surface);
                widgets::text(ui, error, widgets::small(), c.on_surface_variant);
                ui.add_space(8.0);
                if widgets::button(ui, th, Btn::Tonal, Some(icons::CODE), "Show the XML").clicked() {
                    show_xml = true;
                }
            });
            if show_xml {
                self.resx_show_grid(&path, false);
            }
            return;
        }
        let rows = editor.rows();
        let pending = editor.pending_files();
        let modified = self.docs[active].buffer.is_modified() || !pending.is_empty();

        // Toolbar.
        egui::Frame::NONE.inner_margin(egui::Margin::symmetric(10, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if widgets::icon_button(ui, th, icons::ADD, "Add a resource").clicked() {
                    editor.prompt = Some(Prompt { kind: PromptKind::Add, text: String::new(), error: None });
                }
                let chosen: Vec<String> = rows.iter().filter(|r| editor.selected.contains(*r)).cloned().collect();
                ui.add_enabled_ui(!chosen.is_empty(), |ui| {
                    if widgets::icon_button(ui, th, icons::FILE_COPY, "Duplicate the selected resources (Ctrl+D)").clicked() {
                        ops.push(Op::Duplicate(chosen.clone()));
                    }
                    if widgets::icon_button(ui, th, icons::EDIT, "Rename the resource (in every culture)").clicked() {
                        if let Some(first) = chosen.first() {
                            editor.prompt = Some(Prompt { kind: PromptKind::Rename(first.clone()), text: first.clone(), error: None });
                        }
                    }
                    if widgets::icon_button(ui, th, icons::DELETE, "Delete the selected resources from every culture (Delete)").clicked() {
                        ops.push(Op::Delete(chosen.clone()));
                    }
                });
                if widgets::icon_button(ui, th, icons::LANGUAGE, "Add a culture (creates Name.<culture>.resx)").clicked() {
                    editor.prompt = Some(Prompt { kind: PromptKind::Culture, text: String::new(), error: None });
                }
                ui.add_space(4.0);
                ui.add_enabled_ui(!editor.undo.is_empty(), |ui| {
                    if widgets::icon_button(ui, th, icons::UNDO, "Undo (Ctrl+Z)").clicked() {
                        ops.push(Op::Undo);
                    }
                });
                ui.add_enabled_ui(!editor.redo.is_empty(), |ui| {
                    if widgets::icon_button(ui, th, icons::REDO, "Redo (Ctrl+Y)").clicked() {
                        ops.push(Op::Redo);
                    }
                });
                ui.add_space(6.0);
                widgets::text_field(ui, th, &mut editor.filter, "Filter keys, values, comments", Some(icons::FILTER_LIST), 260.0, true);
                ui.add_space(4.0);
                let missing_total: usize = editor.set.names().iter().map(|n| editor.set.missing_count(n)).sum();
                let label = if missing_total > 0 { trf("Missing ({0})", &[&missing_total.to_string()]) } else { tr("Missing").to_string() };
                if widgets::chip(ui, th, Some(icons::WARNING), &label, editor.missing_only).on_hover_text(tr("Only the resources whose translation is missing in a culture")).clicked() {
                    editor.missing_only = !editor.missing_only;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(modified, |ui| {
                        if widgets::button(ui, th, Btn::Tonal, Some(icons::SAVE), "Save").on_hover_text(tr("Save this file and the culture files changed (Ctrl+S)")).clicked() {
                            save = true;
                        }
                    });
                    let mut status = trf("{0} resources · {1} files", &[&editor.set.names().len().to_string(), &editor.set.files.len().to_string()]);
                    if !pending.is_empty() {
                        let names: Vec<String> = pending.iter().map(|i| editor.set.files[*i].path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).collect();
                        status = trf("{0} · unsaved: {1}", &[&status, &names.join(", ")]);
                    }
                    widgets::paint_text_clipped(ui, pos2(ui.max_rect().left(), ui.max_rect().center().y), (ui.available_width() - 8.0).max(0.0), &status, widgets::small(), c.on_surface_variant);
                });
            });
        });

        resx_grid(ui, th, editor, &rows, &mut ops);
        self.resx_apply(&path, ops);
        if save {
            self.save_doc(active);
        }
    }
}

/// The table: a header (click to sort), a row per resource, in-place editing.
fn resx_grid(ui: &mut Ui, th: &Theme, editor: &mut ResxEditor, rows: &[String], ops: &mut Vec<Op>) {
    let c = th.c;
    let row_height = widgets::dense(26.0);
    let files = editor.set.files.len();
    let comment_col = editor.comment_col();
    let full = ui.available_rect_before_wrap();
    let name_width = 220.0;
    let comment_width = 220.0;
    let value_width = ((full.width() - name_width - comment_width - 12.0) / files.max(1) as f32).clamp(170.0, 460.0);
    let widths: Vec<f32> = (0..editor.columns()).map(|col| if col == 0 { name_width } else if col == comment_col { comment_width } else { value_width }).collect();
    let total: f32 = widths.iter().sum();
    let grid_id = Id::unique(("resx-grid", &editor.set.dir, &editor.set.base));
    // The grid takes the keyboard after a click in it, until a click elsewhere or a text field
    // is focused (egui's focus would be surrendered by clicks on the cells).
    if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !full.contains(p))) {
        editor.active = false;
    }
    let focused = editor.active && ui.memory(|m| m.focused().is_none());
    let editing = editor.edit.is_some();
    let font = widgets::mono(12.0);
    let headers: Vec<String> = (0..editor.columns())
        .map(|col| {
            if col == 0 {
                tr("Name").to_string()
            } else if col == comment_col {
                tr("Comment").to_string()
            } else {
                let file = &editor.set.files[col - 1];
                let mut title = if file.culture.is_empty() { tr("Default (neutral)").to_string() } else { file.culture.clone() };
                if col - 1 == editor.primary && files > 1 {
                    title.push_str(" ●");
                }
                title
            }
        })
        .collect();

    // Keyboard, while the grid has the focus and no cell is being edited.
    if focused && !editing && editor.popup.is_none() && editor.prompt.is_none() {
        let events = ui.input(|i| i.events.clone());
        let chosen: Vec<String> = rows.iter().filter(|r| editor.selected.contains(*r)).cloned().collect();
        let position = editor.cursor.as_ref().and_then(|(r, col)| rows.iter().position(|x| x == r).map(|i| (i, *col)));
        let move_to = |editor: &mut ResxEditor, row: usize, col: usize| {
            if let Some(name) = rows.get(row) {
                editor.cursor = Some((name.clone(), col));
                editor.selected = [name.clone()].into();
                editor.anchor = Some(name.clone());
                editor.scroll_to = Some(name.clone());
            }
        };
        for event in events {
            match event {
                egui::Event::Copy if !chosen.is_empty() => ui.ctx().copy_text(editor.set.to_tsv(&chosen)),
                egui::Event::Paste(text) => ops.push(Op::Paste(text)),
                egui::Event::Key { key, pressed: true, modifiers, .. } => match key {
                    Key::Z if modifiers.command && modifiers.shift => ops.push(Op::Redo),
                    Key::Z if modifiers.command => ops.push(Op::Undo),
                    Key::Y if modifiers.command => ops.push(Op::Redo),
                    Key::D if modifiers.command && !chosen.is_empty() => ops.push(Op::Duplicate(chosen.clone())),
                    Key::A if modifiers.command => editor.selected = rows.iter().cloned().collect(),
                    Key::Delete if !chosen.is_empty() => ops.push(Op::Delete(chosen.clone())),
                    Key::ArrowDown => {
                        let (row, col) = position.map(|(r, c)| (r + 1, c)).unwrap_or((0, 1));
                        move_to(editor, row.min(rows.len().saturating_sub(1)), col);
                    }
                    Key::ArrowUp => {
                        let (row, col) = position.map(|(r, c)| (r.saturating_sub(1), c)).unwrap_or((0, 1));
                        move_to(editor, row, col);
                    }
                    Key::ArrowRight | Key::Tab => {
                        if let Some((row, col)) = position {
                            move_to(editor, row, (col + 1).min(comment_col));
                        }
                    }
                    Key::ArrowLeft => {
                        if let Some((row, col)) = position {
                            move_to(editor, row, col.saturating_sub(1));
                        }
                    }
                    Key::Enter | Key::F2 => {
                        if let Some((row, col)) = editor.cursor.clone() {
                            start_edit(editor, &row, col, None);
                        }
                    }
                    Key::Escape => editor.selected.clear(),
                    _ => {}
                },
                egui::Event::Text(text) if !text.trim().is_empty() => {
                    // Typing over a cell starts editing it with that text, as in a spreadsheet.
                    if let Some((row, col)) = editor.cursor.clone() {
                        start_edit(editor, &row, col, Some(text));
                    }
                }
                _ => {}
            }
        }
    }

    let height = ui.available_height().max(60.0);
    let scroll_to = editor.scroll_to.take();
    egui::ScrollArea::horizontal().id_salt(grid_id.with("h")).auto_shrink([false, false]).max_height(height).show(ui, |ui| {
        ui.set_min_width(total + 12.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        let (header, _) = ui.allocate_exact_size(vec2(total, row_height + 2.0), Sense::hover());
        ui.painter().rect_filled(header, CornerRadius::same(4), c.surface_container_high);
        let mut x = header.left();
        for (col, title) in headers.iter().enumerate() {
            let cell = Rect::from_min_size(pos2(x, header.top()), vec2(widths[col], header.height()));
            let response = ui.interact(cell, grid_id.with(("header", col)), Sense::click());
            if response.hovered() {
                ui.painter().rect_filled(cell, 0.0, Theme::alpha(c.on_surface, 0.06));
            }
            let arrow = editor.sort.filter(|(s, _)| *s == col).map(|(_, d)| if d { icons::ARROW_DOWNWARD } else { icons::ARROW_UPWARD });
            widgets::paint_text_clipped(ui, pos2(cell.left() + 8.0, cell.center().y), cell.width() - 26.0, title, egui::FontId::new(12.0, super::theme::medium()), c.on_surface);
            if let Some(arrow) = arrow {
                widgets::paint_icon(ui, Rect::from_center_size(pos2(cell.right() - 12.0, cell.center().y), vec2(14.0, 14.0)), arrow, 13.0, c.primary);
            }
            ui.painter().vline(cell.right(), cell.y_range(), Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.6)));
            let tip = if col > 0 && col < comment_col { editor.set.files[col - 1].path.display().to_string() } else { String::new() };
            let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            let response = if tip.is_empty() { response } else { response.on_hover_text(trf("{0}\nClick to sort", &[&tip])) };
            if response.clicked() {
                editor.sort = match editor.sort {
                    Some((s, false)) if s == col => Some((col, true)),
                    Some((s, true)) if s == col => None,
                    _ => Some((col, false)),
                };
            }
            x += widths[col];
        }
        if rows.is_empty() {
            ui.add_space(20.0);
            let text = if editor.set.names().is_empty() { "No resources yet: add one with +, or paste rows (Ctrl+V)." } else { "No resource matches the filter." };
            widgets::text(ui, format!("   {}", tr(text)), widgets::body(), c.on_surface_variant);
        }
        let mut scroll = egui::ScrollArea::vertical().id_salt(grid_id.with("v")).auto_shrink([false, false]).max_height(height - row_height - 2.0);
        if let Some(target) = scroll_to.as_ref().and_then(|t| rows.iter().position(|r| r == t)) {
            // Keep the row in view: scroll so it is roughly in the middle.
            let viewport = height - row_height;
            scroll = scroll.vertical_scroll_offset((target as f32 * row_height - viewport / 2.0).max(0.0));
        }
        scroll.show_rows(ui, row_height, rows.len(), |ui, range| {
            for index in range {
                let name = &rows[index];
                let (rect, _) = ui.allocate_exact_size(vec2(total, row_height), Sense::hover());
                let selected = editor.selected.contains(name);
                if selected {
                    ui.painter().rect_filled(rect, 0.0, Theme::alpha(c.primary, if focused { 0.14 } else { 0.08 }));
                } else if index % 2 == 1 {
                    ui.painter().rect_filled(rect, 0.0, Theme::alpha(c.on_surface, 0.025));
                }
                let read_only = editor.set.is_read_only(name);
                let mut x = rect.left();
                for col in 0..editor.columns() {
                    let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(widths[col], rect.height()));
                    x += widths[col];
                    let editing_here = editor.edit.as_ref().is_some_and(|e| e.row == *name && e.col == col);
                    if editing_here {
                        let mut commit = false;
                        let mut cancel = false;
                        let mut to_popup = false;
                        if let Some(edit) = editor.edit.as_mut() {
                            ui.painter().rect(cell.shrink(1.0), CornerRadius::same(3), c.surface_container_highest, Stroke::new(1.5, c.primary), egui::StrokeKind::Inside);
                            let id = id_of_edit(grid_id, name, col);
                            let response = ui.put(cell.shrink2(vec2(6.0, 2.0)), egui::TextEdit::singleline(&mut edit.text).id(id).frame(egui::Frame::NONE).font(font.clone()).text_color(c.on_surface).desired_width(cell.width() - 12.0).align(egui::Align2::LEFT_CENTER));
                            if edit.focus {
                                response.request_focus();
                                edit.focus = false;
                            }
                            let (enter, escape, shift) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), i.modifiers.shift));
                            if escape {
                                cancel = true;
                            } else if enter && shift {
                                to_popup = true;
                            } else if response.lost_focus() {
                                commit = true;
                            }
                        }
                        if to_popup {
                            editor.popup = editor.edit.take().map(|mut e| {
                                e.text.push('\n');
                                e.focus = true;
                                e
                            });
                        } else if cancel {
                            editor.edit = None;
                            ui.memory_mut(|m| m.surrender_focus(id_of_edit(grid_id, name, col)));
                        } else if commit {
                            if let Some(edit) = editor.edit.take() {
                                if edit.text != editor.cell_text(&edit.row, edit.col) {
                                    ops.push(Op::Set(edit.row, edit.col, edit.text));
                                }
                            }
                        }
                        continue;
                    }
                    let response = ui.interact(cell, grid_id.with(("cell", name, col)), Sense::click());
                    let is_cursor = editor.cursor.as_ref().is_some_and(|(r, cc)| r == name && *cc == col);
                    let missing = col > 0 && col < comment_col && editor.set.is_missing(name, col - 1);
                    if missing {
                        ui.painter().rect_filled(cell.shrink(1.0), CornerRadius::same(2), Theme::alpha(c.error, 0.10));
                    }
                    if is_cursor && focused {
                        ui.painter().rect_stroke(cell.shrink(1.0), CornerRadius::same(3), Stroke::new(1.0, c.primary), egui::StrokeKind::Inside);
                    } else if response.hovered() {
                        ui.painter().rect_filled(cell, 0.0, Theme::alpha(c.on_surface, 0.05));
                    }
                    let text = editor.cell_text(name, col);
                    let shown = text.replace('\n', " ¶ ");
                    let mut left = cell.left() + 8.0;
                    if col == 0 && read_only {
                        widgets::paint_icon(ui, Rect::from_center_size(pos2(left + 6.0, cell.center().y), vec2(14.0, 14.0)), icons::LOCK, 13.0, c.outline);
                        left += 16.0;
                    }
                    let color = if col == 0 {
                        c.on_surface
                    } else if col == comment_col {
                        c.on_surface_variant
                    } else if read_only {
                        c.tertiary
                    } else {
                        th.syntax(crate::core::syntax::Token::String)
                    };
                    if missing && text.is_empty() {
                        widgets::paint_text_clipped(ui, pos2(left, cell.center().y), cell.right() - left - 6.0, tr("missing"), widgets::small(), Theme::alpha(c.error, 0.8));
                    } else {
                        widgets::paint_text_clipped(ui, pos2(left, cell.center().y), cell.right() - left - 6.0, &shown, if col == comment_col { widgets::small() } else { font.clone() }, color);
                    }
                    ui.painter().vline(cell.right(), cell.y_range(), Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.35)));
                    let response = if missing { response.on_hover_text(tr("Missing translation: the neutral value is used")) } else if text.contains('\n') || shown.len() > 40 { response.on_hover_text(&text) } else { response };
                    if response.clicked() || response.secondary_clicked() {
                        editor.active = true;
                        let modifiers = ui.input(|i| i.modifiers);
                        if modifiers.command {
                            if !editor.selected.remove(name) {
                                editor.selected.insert(name.clone());
                            }
                        } else if modifiers.shift {
                            let from = editor.anchor.as_ref().and_then(|a| rows.iter().position(|r| r == a)).unwrap_or(index);
                            let (a, b) = (from.min(index), from.max(index));
                            editor.selected = rows[a..=b].iter().cloned().collect();
                        } else if !(response.secondary_clicked() && selected) {
                            editor.selected = [name.clone()].into();
                            editor.anchor = Some(name.clone());
                        }
                        editor.cursor = Some((name.clone(), col));
                    }
                    if response.double_clicked() {
                        start_edit(editor, name, col, None);
                    }
                    let chosen: Vec<String> = if editor.selected.contains(name) { rows.iter().filter(|r| editor.selected.contains(*r)).cloned().collect() } else { vec![name.clone()] };
                    let editable = editor.editable(name, col);
                    response.context_menu(|ui| {
                        ui.set_min_width(240.0);
                        if widgets::menu_item(ui, th, icons::EDIT, tr_in("action", "Edit"), "Enter", editable) {
                            start_edit(editor, name, col, None);
                            ui.close();
                        }
                        if widgets::menu_item(ui, th, icons::NOTES, "Edit in a multi-line editor…", "Shift+Enter", editable && col > 0) {
                            editor.popup = Some(CellEdit { row: name.clone(), col, text: editor.cell_text(name, col), focus: true });
                            ui.close();
                        }
                        ui.separator();
                        if widgets::menu_item(ui, th, icons::FILE_COPY, "Duplicate", "Ctrl+D", true) {
                            ops.push(Op::Duplicate(chosen.clone()));
                        }
                        if widgets::menu_item(ui, th, icons::EDIT_NOTE, "Rename…", "", chosen.len() == 1) {
                            editor.prompt = Some(Prompt { kind: PromptKind::Rename(name.clone()), text: name.clone(), error: None });
                        }
                        if widgets::menu_item(ui, th, icons::DELETE, &trf("Delete ({0})", &[&chosen.len().to_string()]), "Delete", true) {
                            ops.push(Op::Delete(chosen.clone()));
                        }
                        ui.separator();
                        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy rows (tab-separated)", "Ctrl+C", true) {
                            ui.ctx().copy_text(editor.set.to_tsv(&chosen));
                        }
                        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy the value", "", true) {
                            ui.ctx().copy_text(editor.cell_text(name, col));
                        }
                        if widgets::menu_item(ui, th, icons::CONTENT_PASTE, "Paste rows", "Ctrl+V", true) {
                            match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                                Ok(text) => ops.push(Op::Paste(text)),
                                Err(_) => ops.push(Op::Paste(String::new())),
                            }
                        }
                    });
                }
            }
        });
    });
}

fn id_of_edit(grid_id: Id, name: &str, col: usize) -> Id {
    grid_id.with(("edit", name, col))
}

fn start_edit(editor: &mut ResxEditor, row: &str, col: usize, typed: Option<String>) {
    if !editor.editable(row, col) {
        return;
    }
    let current = editor.cell_text(row, col);
    if typed.is_none() && current.contains('\n') && col > 0 {
        editor.popup = Some(CellEdit { row: row.to_string(), col, text: current, focus: true });
        return;
    }
    editor.edit = Some(CellEdit { row: row.to_string(), col, text: typed.unwrap_or(current), focus: true });
}

/// The multi-line editor and the name / culture prompts of a grid.
fn resx_dialogs(ui: &mut Ui, th: &Theme, editor: &mut ResxEditor, ops: &mut Vec<Op>) {
    let c = th.c;
    if let Some(mut popup) = editor.popup.take() {
        let title = if popup.col == editor.comment_col() {
            trf("Comment of {0}", &[&popup.row])
        } else {
            let culture = editor.set.files.get(popup.col.wrapping_sub(1)).map(|f| if f.culture.is_empty() { tr("neutral").to_string() } else { f.culture.clone() }).unwrap_or_default();
            format!("{} ({culture})", popup.row)
        };
        let mut result = None;
        let keep = tech::modal(ui, th, "resx-popup", 620.0, |ui| {
            tech::dialog_title(ui, th, icons::NOTES, &title);
            let response = ui.add(egui::TextEdit::multiline(&mut popup.text).font(widgets::mono(13.0)).desired_rows(10).desired_width(f32::INFINITY).lock_focus(true));
            if popup.focus {
                response.request_focus();
                popup.focus = false;
            }
            widgets::text(ui, "Ctrl+Enter to apply", widgets::small(), c.outline);
            if ui.input(|i| i.key_pressed(Key::Enter) && i.modifiers.command) {
                result = Some(true);
            }
            result = tech::ok_cancel(ui, th, "Apply", true).or(result);
            result.is_none()
        });
        match result {
            Some(true) => ops.push(Op::Set(popup.row, popup.col, popup.text)),
            Some(false) => {}
            None if keep => editor.popup = Some(popup),
            None => {}
        }
    }
    if let Some(mut prompt) = editor.prompt.take() {
        let (glyph, title, hint, ok) = match &prompt.kind {
            PromptKind::Add => (icons::ADD, "New resource".to_string(), "Name, e.g. Login.Title", "Add"),
            PromptKind::Rename(from) => (icons::EDIT, trf("Rename {0}", &[from]), "New name (renamed in every culture)", "Rename"),
            PromptKind::Culture => (icons::LANGUAGE, "Add a culture".to_string(), "Culture, e.g. fr, de-DE, zh-Hans", "Add"),
        };
        let mut result = None;
        let keep = tech::modal(ui, th, "resx-prompt", 420.0, |ui| {
            tech::dialog_title(ui, th, glyph, &title);
            let response = widgets::text_field(ui, th, &mut prompt.text, hint, None, 0.0, false);
            if !response.has_focus() && prompt.error.is_none() && prompt.text.is_empty() {
                response.request_focus();
            }
            if let PromptKind::Culture = prompt.kind {
                let file = format!("{}.{}.resx", editor.set.base, if prompt.text.trim().is_empty() { "<culture>" } else { prompt.text.trim() });
                widgets::text(ui, trf("Creates {0} with the header of the neutral file.", &[&file]), widgets::small(), c.on_surface_variant);
            }
            if let Some(error) = &prompt.error {
                widgets::text(ui, error, widgets::small(), c.error);
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                result = Some(true);
            }
            result = tech::ok_cancel(ui, th, ok, !prompt.text.trim().is_empty()).or(result);
            result.is_none()
        });
        match result {
            Some(true) => {
                let text = prompt.text.trim().to_string();
                let check = match &prompt.kind {
                    PromptKind::Add => editor.set.clone().add(&text),
                    PromptKind::Rename(from) => editor.set.clone().rename(from, &text),
                    PromptKind::Culture => editor.set.clone().add_culture(&text).map(|_| ()),
                };
                match check {
                    Ok(()) => ops.push(match prompt.kind {
                        PromptKind::Add => Op::Add(text),
                        PromptKind::Rename(from) => Op::Rename(from, text),
                        PromptKind::Culture => Op::Culture(text),
                    }),
                    Err(error) => {
                        prompt.error = Some(error);
                        editor.prompt = Some(prompt);
                    }
                }
            }
            Some(false) => {}
            None if keep => editor.prompt = Some(prompt),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn grid_operations_are_undoable() {
        let dir = TempDir::new();
        let neutral = dir.file("Strings.resx", crate::core::resx::EMPTY_RESX);
        let set = ResxSet::load(&neutral, |_| None).unwrap();
        let saved = set.files.iter().map(|f| (f.path.clone(), f.file.serialize())).collect();
        let mut editor = ResxEditor { set, primary: 0, synced: 0, saved, undo: vec![], redo: vec![], filter: String::new(), missing_only: false, sort: None, selected: BTreeSet::new(), anchor: None, cursor: None, edit: None, popup: None, prompt: None, error: None, scroll_to: None, active: false };
        editor.apply(Op::Add("B".into())).unwrap();
        editor.apply(Op::Add("A".into())).unwrap();
        editor.apply(Op::Culture("fr".into())).unwrap();
        editor.apply(Op::Set("A".into(), 2, "Bonjour".into())).unwrap();
        assert_eq!(editor.pending_files(), [1], "the new culture file is not written yet");
        editor.sort = Some((0, false));
        assert_eq!(editor.rows(), ["A", "B"]);
        editor.missing_only = true;
        editor.apply(Op::Set("B".into(), 1, "Hello".into())).unwrap();
        assert_eq!(editor.rows(), ["B"], "B has a neutral value and no French one");
        editor.missing_only = false;
        editor.apply(Op::Undo).unwrap();
        assert_eq!(editor.set.entry("B", 0).unwrap().value, "");
        editor.apply(Op::Redo).unwrap();
        assert_eq!(editor.set.entry("B", 0).unwrap().value, "Hello");
        editor.apply(Op::Set("A".into(), 0, "Renamed".into())).unwrap();
        assert_eq!(editor.set.entry("Renamed", 1).unwrap().value, "Bonjour");
        editor.filter = "bonj".into();
        assert_eq!(editor.rows(), ["Renamed"]);
        assert!(editor.apply(Op::Paste("no tabs here\n".into())).is_ok(), "a single field is a name");
    }
}
