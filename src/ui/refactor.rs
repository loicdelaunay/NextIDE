//! "Refactor This" and "Generate", as in Rider: a popup at the caret listing the refactorings
//! (or the generators) available there, grouped, filtered by typing, applied with Enter, with
//! the preview of the change beside the list. The entries come from the language server
//! (`refactor.*` code actions; Roslyn's "Generate constructor…", "Implement interface"…) and
//! from NextIDE itself: Rename, C# "Move type to matching file" and "Rename file to match
//! type", Safe delete, and C# ToString / constructor / Deconstruct generators.

use super::app::{App, Usage};
use super::editor::{CodePreview, EditorAction};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::generate::{self, TypeShape};
use crate::core::i18n::{tr, trf};
use crate::core::lsp::{self, CodeAction};
use crate::core::refactor::{self, Group};
use crate::core::syntax::Language;
use crate::core::toolchain::ServerKind;
use egui::{CornerRadius, Event, Key, Pos2, Rect, Sense, Ui, pos2, vec2};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const WIDTH: f32 = 460.0;
const ROW: f32 = 26.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupMode {
    Refactor,
    Generate,
}

/// An entry of the popup.
#[derive(Debug, Clone)]
pub enum Item {
    Rename,
    Server(CodeAction),
    MoveType(String),
    RenameFile(String),
    MoveToFolder,
    SafeDelete(String),
    ToStringMethod,
    Constructor,
    Deconstruct,
}

impl Item {
    pub fn title(&self) -> String {
        match self {
            Item::Rename => "Rename…".to_string(),
            Item::Server(action) => action.title.clone(),
            Item::MoveType(name) => format!("Move type to {name}.cs"),
            Item::RenameFile(name) => format!("Rename file to {name}.cs"),
            Item::MoveToFolder => "Move to folder…".to_string(),
            Item::SafeDelete(name) => format!("Safe delete '{name}'…"),
            Item::ToStringMethod => "Formatting members (ToString)".to_string(),
            Item::Constructor => "Constructor from fields and properties…".to_string(),
            Item::Deconstruct => "Deconstructor (Deconstruct)".to_string(),
        }
    }

    /// The title as shown: NextIDE's own entries in the interface language, the server's as sent.
    pub fn label(&self) -> String {
        match self {
            Item::Server(action) => action.title.clone(),
            Item::MoveType(name) => trf("Move type to {0}.cs", &[name]),
            Item::RenameFile(name) => trf("Rename file to {0}.cs", &[name]),
            Item::SafeDelete(name) => trf("Safe delete '{0}'…", &[name]),
            _ => tr(&self.title()).to_string(),
        }
    }

    fn icon(&self) -> &'static str {
        match self {
            Item::Rename => icons::EDIT_NOTE,
            Item::Server(_) => icons::AUTO_FIX_HIGH,
            Item::MoveType(_) | Item::RenameFile(_) | Item::MoveToFolder => icons::SWAP_HORIZ,
            Item::SafeDelete(_) => icons::DELETE,
            Item::ToStringMethod | Item::Constructor | Item::Deconstruct => icons::NOTE_ADD,
        }
    }

    /// Who offers it, shown at the right of the row.
    fn source(&self) -> &'static str {
        match self {
            Item::Server(_) => "server",
            Item::Rename => "",
            _ => "NextIDE",
        }
    }
}

pub struct ActionsPopup {
    pub mode: PopupMode,
    pub path: PathBuf,
    pub version: u64,
    /// The caret (char index) the popup was opened at.
    pub at: usize,
    pub kind: Option<ServerKind>,
    pub anchor: Pos2,
    pub items: Vec<(Group, Item)>,
    /// Requests to the language server not answered yet.
    pub pending: usize,
    pub filter: String,
    pub selected: usize,
    pub previews: HashMap<String, CodePreview>,
    /// Why some entries are missing (no language server…).
    pub note: Option<String>,
    opened_pass: u64,
}

impl ActionsPopup {
    /// The entries shown: filtered by the typed text, in group order.
    pub fn visible(&self) -> Vec<(Group, Item)> {
        let filter = self.filter.to_lowercase();
        let mut items: Vec<(Group, Item)> = self.items.iter().filter(|(_, item)| filter.is_empty() || item.title().to_lowercase().contains(&filter) || item.label().to_lowercase().contains(&filter)).cloned().collect();
        items.sort_by_key(|(group, _)| *group);
        items
    }
}

/// The constructor generator's checklist.
pub struct ConstructorDialog {
    pub path: PathBuf,
    pub version: u64,
    pub shape: TypeShape,
    /// (member index, chosen).
    pub members: Vec<(usize, bool)>,
}

/// What a resolved code action changes, as the preview beside the list shows it.
pub fn preview_of(path: &Path, text: &str, resolved: &Value) -> CodePreview {
    let Some(edit) = resolved.get("edit") else { return CodePreview::Unavailable };
    let mut lines = Vec::new();
    let mut others = Vec::new();
    for (file, edits) in lsp::parse_workspace_edit(edit) {
        if crate::core::paths::same_path(&file, path) {
            let mut buffer = crate::core::buffer::Buffer::from_text(text);
            lsp::apply_text_edits(&mut buffer, &edits);
            lines = lsp::preview_lines(text, &buffer.text(), 2, 24);
        } else {
            others.push((file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), edits.len()));
        }
    }
    CodePreview::Ready { lines, others, resolved: resolved.clone() }
}

/// A sentence instead of changed lines (what NextIDE's own entries do without an edit).
fn note_preview(text: &str) -> CodePreview {
    CodePreview::Ready { lines: Vec::new(), others: Vec::new(), resolved: Value::String(text.to_string()) }
}

fn show_note(ctx: &egui::Context, th: &Theme, at: Pos2, text: &str) {
    egui::Area::new(egui::Id::unique("nextide-actions-note")).order(egui::Order::Tooltip).fixed_pos(at).interactable(false).show(ctx, |ui| {
        widgets::popup_frame(th).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.set_max_width(360.0);
            ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::small()).color(th.c.on_surface_variant)).wrap());
        });
    });
}

impl App {
    /// Opens Refactor This or Generate at the caret of the active editor.
    pub(super) fn open_actions_popup(&mut self, mode: PopupMode) {
        let index = self.active;
        let Some(doc) = self.docs.get(index).filter(|d| d.media.is_none()) else { return };
        if doc.read_only {
            self.toast("This file is read-only.", None);
            return;
        }
        let at = doc.sel.head;
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(at.min(doc.buffer.len_chars()));
        let stem = doc.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let language = doc.language;
        let path = doc.path.clone();
        let version = doc.buffer.version;
        let mut items: Vec<(Group, Item)> = Vec::new();
        match mode {
            PopupMode::Refactor => {
                items.push((Group::Other, Item::Rename));
                if language == Language::CSharp {
                    if let Some(moved) = refactor::move_type_to_file(&text, &stem, byte) {
                        items.push((Group::Move, Item::MoveType(moved.name)));
                    }
                    if let Some(top) = refactor::type_for_file_rename(&text, &stem, byte) {
                        items.push((Group::Move, Item::RenameFile(top.name)));
                    }
                }
                if self.solution.as_ref().is_some_and(|s| s.project_for_file(&path).is_some()) {
                    items.push((Group::Move, Item::MoveToFolder));
                }
                if let Some(declaration) = refactor::declaration_at(language, &text, byte) {
                    items.push((Group::Other, Item::SafeDelete(declaration.name)));
                }
            }
            PopupMode::Generate => {
                if language == Language::CSharp {
                    if let Some(shape) = generate::csharp_type_at(&text, byte, &doc.indent) {
                        if !shape.has_to_string {
                            items.push((Group::Generate, Item::ToStringMethod));
                        }
                        if !shape.assignable().is_empty() {
                            items.push((Group::Generate, Item::Constructor));
                        }
                        if !shape.has_deconstruct && !shape.listed().is_empty() {
                            items.push((Group::Generate, Item::Deconstruct));
                        }
                    }
                }
            }
        }
        let kind = self.server_kind(index).filter(|k| self.client(*k).is_some());
        let note = match (kind, self.server_kind(index)) {
            (None, Some(server)) => Some(trf("{0} is not running: only NextIDE's own entries are listed.", &[server.label()])),
            (None, None) => Some(tr("No language server for this file type: only NextIDE's own entries are listed.").to_string()),
            (Some(server), _) if !self.server_ready(server) => Some(trf("{0} is still loading the projects: some entries may be missing.", &[server.label()])),
            _ => None,
        };
        let anchor = self.caret_anchor().unwrap_or(pos2(240.0, 200.0));
        let opened_pass = self.ctx.cumulative_pass_nr();
        self.analysis.actions = Some(ActionsPopup { mode, path: path.clone(), version, at, kind, anchor, items, pending: 0, filter: String::new(), selected: 0, previews: HashMap::new(), note, opened_pass });
        self.analysis.constructor = None;
        if let Some(kind) = kind {
            self.sync_doc(index);
            self.request_popup_actions(index, mode, kind, &text, byte);
        }
    }

    /// Asks the server for the code actions of the popup: the refactorings of the caret or the
    /// selection, or the generators of the type (at the caret and on its declaration).
    fn request_popup_actions(&mut self, index: usize, mode: PopupMode, kind: ServerKind, text: &str, byte: usize) {
        let Some(doc) = self.docs.get(index) else { return };
        let path = doc.path.clone();
        let version = doc.buffer.version;
        let caret = |doc: &super::editor::Doc| {
            let range = doc.sel.range();
            lsp::LspRange { start: Self::lsp_position(doc, range.start), end: Self::lsp_position(doc, range.end) }
        };
        let mut requests: Vec<(lsp::LspRange, Vec<lsp::LspDiagnostic>, bool)> = vec![(caret(doc), Vec::new(), mode == PopupMode::Refactor)];
        if mode == PopupMode::Generate && doc.language == Language::CSharp {
            if let Some(shape) = generate::csharp_type_at(text, byte, &doc.indent) {
                let to_lsp = |b: usize| Self::lsp_position(doc, doc.buffer.rope.byte_to_char(b.min(text.len())));
                let header = lsp::LspRange { start: to_lsp(shape.header.start), end: to_lsp(shape.header.end) };
                let diagnostics: Vec<lsp::LspDiagnostic> = doc.diagnostic_sources.values().flatten().filter(|d| d.range.start.line >= header.start.line && d.range.end.line <= header.end.line).cloned().collect();
                requests.push((lsp::LspRange { start: to_lsp(shape.name_range.start), end: to_lsp(shape.name_range.end) }, diagnostics.clone(), false));
                if !diagnostics.is_empty() {
                    requests.push((header, diagnostics, false));
                }
            }
        }
        for (range, diagnostics, only_refactor) in requests {
            let mut context = json!({ "diagnostics": diagnostics.iter().map(lsp::LspDiagnostic::to_json).collect::<Vec<_>>(), "triggerKind": 1 });
            if only_refactor {
                context["only"] = json!(["refactor"]);
            }
            let params = json!({
                "textDocument": { "uri": lsp::path_to_uri(&path) },
                "range": { "start": { "line": range.start.line, "character": range.start.character }, "end": { "line": range.end.line, "character": range.end.character } },
                "context": context,
            });
            let Some(client) = self.client(kind) else { return };
            let id = client.request("textDocument/codeAction", params);
            if let Some(popup) = self.analysis.actions.as_mut() {
                popup.pending += 1;
            }
            let path = path.clone();
            self.lsp_then(
                kind,
                id,
                Box::new(move |app: &mut App, result| {
                    let Some(popup) = app.analysis.actions.as_mut().filter(|p| p.path == path && p.version == version) else { return };
                    popup.pending = popup.pending.saturating_sub(1);
                    let Ok(value) = result else { return };
                    for action in lsp::parse_code_actions(&value) {
                        let group = refactor::group_of(&action.title, &action.kind);
                        let wanted = match popup.mode {
                            PopupMode::Refactor => refactor::is_refactoring(&action.kind, action.fixes_problem) && !matches!(group, Group::Generate | Group::Fix),
                            PopupMode::Generate => group == Group::Generate,
                        };
                        if wanted && !popup.items.iter().any(|(_, i)| i.title() == action.title) {
                            popup.items.push((group, Item::Server(action)));
                        }
                    }
                    // The server's own "Move type to …" / "Rename file to …" win over NextIDE's.
                    let server_titles: Vec<String> = popup.items.iter().filter(|(_, i)| matches!(i, Item::Server(_))).map(|(_, i)| i.title().to_lowercase()).collect();
                    popup.items.retain(|(_, item)| match item {
                        Item::MoveType(_) => !server_titles.iter().any(|t| t.starts_with("move type to")),
                        Item::RenameFile(_) => !server_titles.iter().any(|t| t.starts_with("rename file to")),
                        _ => true,
                    });
                }),
            );
        }
    }

    /// Keys of the popup, read before the editor: arrows, Enter, Escape, and typing filters.
    pub(super) fn actions_popup_keys(&mut self, ctx: &egui::Context) {
        if self.analysis.constructor.is_some() {
            return;
        }
        let Some(popup) = self.analysis.actions.as_mut() else { return };
        let count = popup.visible().len();
        let (mut apply, mut close) = (false, false);
        ctx.input_mut(|i| {
            i.events.retain(|event| match event {
                Event::Text(text) => {
                    popup.filter.push_str(text);
                    popup.selected = 0;
                    false
                }
                Event::Key { key, pressed, modifiers, .. } if !modifiers.ctrl && !modifiers.alt && !modifiers.command => {
                    let handled = matches!(key, Key::ArrowDown | Key::ArrowUp | Key::Enter | Key::Escape | Key::Backspace | Key::Tab | Key::Home | Key::End);
                    if handled && *pressed {
                        match key {
                            Key::ArrowDown if count > 0 => popup.selected = (popup.selected + 1) % count,
                            Key::ArrowUp if count > 0 => popup.selected = (popup.selected + count - 1) % count,
                            Key::Home => popup.selected = 0,
                            Key::End => popup.selected = count.saturating_sub(1),
                            Key::Enter | Key::Tab => apply = true,
                            Key::Backspace => {
                                popup.filter.pop();
                                popup.selected = 0;
                            }
                            Key::Escape => close = true,
                            _ => {}
                        }
                    }
                    !handled
                }
                _ => true,
            });
        });
        if close {
            self.analysis.actions = None;
        } else if apply {
            self.apply_selected_popup_item();
        }
    }

    fn apply_selected_popup_item(&mut self) {
        let Some(popup) = self.analysis.actions.take() else { return };
        let Some((_, item)) = popup.visible().get(popup.selected).cloned() else { return };
        let Some(index) = self.doc_index(&popup.path) else { return };
        self.active = index;
        if let Some(doc) = self.docs.get_mut(index) {
            doc.request_focus = true;
        }
        if self.docs[index].buffer.version != popup.version && !matches!(item, Item::Rename) {
            self.toast("The file changed since the list was made: open it again.", None);
            return;
        }
        match item {
            Item::Rename => self.handle_editor_actions(vec![EditorAction::Rename { at: popup.at }]),
            Item::Server(action) => match (popup.previews.get(&action.title), popup.kind) {
                (Some(CodePreview::Ready { resolved, .. }), Some(kind)) if !resolved.is_null() => {
                    let resolved = resolved.clone();
                    self.run_code_action(kind, &resolved, &action.title);
                }
                _ => self.apply_code_action(index, action),
            },
            Item::MoveType(_) => self.move_type_to_file(index, popup.at),
            Item::RenameFile(name) => {
                let path = popup.path.clone();
                let target = path.with_file_name(format!("{name}.cs"));
                self.rename_file(&path, &target);
            }
            Item::MoveToFolder => self.open_move_dialog(&popup.path),
            Item::SafeDelete(_) => self.safe_delete(index, popup.at),
            Item::ToStringMethod | Item::Deconstruct => self.generate_member(index, &item),
            Item::Constructor => {
                let doc = &self.docs[index];
                let text = doc.buffer.text();
                let byte = doc.buffer.rope.char_to_byte(popup.at.min(doc.buffer.len_chars()));
                if let Some(shape) = generate::csharp_type_at(&text, byte, &doc.indent) {
                    let members = shape.assignable().into_iter().map(|i| (i, !shape.members[i].initialized)).collect();
                    self.analysis.constructor = Some(ConstructorDialog { path: popup.path.clone(), version: popup.version, shape, members });
                }
            }
        }
    }

    /// Replaces the text of a document by `new_text` as one undoable change (only the part
    /// that differs is replaced, so the caret and the view stay put).
    pub(super) fn replace_doc_text(&mut self, index: usize, new_text: &str) {
        let Some(doc) = self.docs.get_mut(index) else { return };
        let old = doc.buffer.text();
        let old_chars: Vec<char> = old.chars().collect();
        let new_chars: Vec<char> = new_text.chars().collect();
        let prefix = old_chars.iter().zip(&new_chars).take_while(|(a, b)| a == b).count();
        let suffix = old_chars[prefix..].iter().rev().zip(new_chars[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
        let replacement: String = new_chars[prefix..new_chars.len() - suffix].iter().collect();
        let before = doc.sel;
        doc.buffer.begin(before);
        doc.buffer.replace(prefix..old_chars.len() - suffix, &replacement);
        let caret = if before.head >= old_chars.len() - suffix { before.head + new_chars.len() - old_chars.len() } else { before.head.min(prefix + replacement.chars().count()) };
        let caret = caret.min(doc.buffer.len_chars());
        doc.buffer.commit(crate::core::buffer::Selection::caret(caret), false);
        doc.sel = crate::core::buffer::Selection::caret(caret);
    }

    /// Renames a file on disk and the documents showing it, and tells the servers.
    pub(super) fn rename_file(&mut self, from: &Path, to: &Path) -> bool {
        if to.exists() {
            self.error(trf("{0} already exists.", &[&to.display().to_string()]));
            return false;
        }
        if let Err(error) = std::fs::rename(from, to) {
            self.error(trf("Could not rename: {0}", &[&error.to_string()]));
            return false;
        }
        for (_, client) in self.all_clients() {
            client.close(from);
        }
        for doc in self.docs.iter_mut().filter(|d| crate::core::paths::same_path(&d.path, from)) {
            doc.name = to.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            doc.path = to.to_path_buf();
            doc.synced_version = None;
        }
        for group in self.editors.groups.iter_mut() {
            for tab in group.tabs.iter_mut().filter(|t| crate::core::paths::same_path(t, from)) {
                *tab = to.to_path_buf();
            }
            if group.active.as_deref().is_some_and(|a| crate::core::paths::same_path(a, from)) {
                group.active = Some(to.to_path_buf());
            }
        }
        self.files_changed(&[from.to_path_buf(), to.to_path_buf()]);
        self.toast(trf("Renamed to {0}.", &[to.file_name().and_then(|n| n.to_str()).unwrap_or("")]), None);
        true
    }

    /// C#: the type at the caret goes to `<Type>.cs` next to the file.
    fn move_type_to_file(&mut self, index: usize, at: usize) {
        let doc = &self.docs[index];
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(at.min(doc.buffer.len_chars()));
        let stem = doc.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let Some(moved) = refactor::move_type_to_file(&text, &stem, byte) else {
            self.toast("Nothing to move here.", None);
            return;
        };
        let target = doc.path.with_file_name(format!("{}.cs", moved.name));
        if target.exists() {
            self.error(trf("{0} already exists.", &[&target.display().to_string()]));
            return;
        }
        let bom = if doc.bom { "\u{feff}" } else { "" };
        let new_file = if doc.buffer.text_for_save().contains("\r\n") { moved.new_file.replace('\n', "\r\n") } else { moved.new_file.clone() };
        let content = format!("{bom}{new_file}");
        if let Err(error) = std::fs::write(&target, &content) {
            self.error(trf("Could not write {0}: {1}", &[&target.display().to_string(), &error.to_string()]));
            return;
        }
        // One step for both files: Ctrl+Z puts the type back and removes the new file.
        let path = doc.path.clone();
        self.replace_doc_text(index, &moved.remaining);
        self.write_doc(index);
        self.journal_changes(&trf("Move {0} to {1}.cs", &[&moved.name, &moved.name]), vec![(path, text)], vec![(target.clone(), None, Some(content))]);
        self.files_changed(std::slice::from_ref(&target));
        self.toast(trf("{0} moved to {1}.cs.", &[&moved.name, &moved.name]), None);
    }

    /// Safe delete: the declaration at the caret is removed when nothing uses it; otherwise its
    /// usages are listed and nothing is deleted.
    fn safe_delete(&mut self, index: usize, at: usize) {
        let doc = &self.docs[index];
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(at.min(doc.buffer.len_chars()));
        let Some(declaration) = refactor::declaration_at(doc.language, &text, byte) else { return };
        let path = doc.path.clone();
        let version = doc.buffer.version;
        let kind = self.server_kind(index).filter(|k| self.server_ready(*k));
        let name_at = doc.buffer.rope.byte_to_char(declaration.name_range.start);
        let delete_lines = doc.buffer.rope.byte_to_line(declaration.delete.start)..=doc.buffer.rope.byte_to_line(declaration.delete.end.saturating_sub(1));
        if let Some(kind) = kind.filter(|k| self.client(*k).is_some()) {
            self.sync_doc(index);
            let position = Self::lsp_position(&self.docs[index], name_at);
            let Some(client) = self.client(kind) else { return };
            let id = client.references(&path, position);
            self.lsp_then(
                kind,
                id,
                Box::new(move |app: &mut App, result| {
                    let Ok(value) = result else {
                        app.error("The language server could not look for usages: nothing was deleted.");
                        return;
                    };
                    let usages: Vec<lsp::Location> = lsp::parse_locations(&value).into_iter().filter(|l| !(crate::core::paths::same_path(&l.path, &path) && delete_lines.contains(&l.range.start.line))).collect();
                    app.finish_safe_delete(&path, version, declaration, usages);
                }),
            );
            return;
        }
        // Without a server: the name as a whole word anywhere else in the solution (or the
        // file) counts as a usage, which never deletes something used.
        let others: Vec<lsp::Location> = {
            let mut found = Vec::new();
            for (line, content) in text.lines().enumerate() {
                if delete_lines.contains(&line) {
                    continue;
                }
                if let Some(column) = find_word(content, &declaration.name) {
                    found.push(lsp::Location { path: path.clone(), range: lsp::LspRange { start: lsp::LspPosition { line, character: column }, end: lsp::LspPosition { line, character: column + declaration.name.chars().count() } } });
                }
            }
            if let Some(solution) = self.solution.as_ref() {
                let options = crate::core::index::TextSearchOptions { match_case: true, whole_word: true, regex: false };
                for hit in self.index.search_text(&solution.root, &declaration.name, options, 200) {
                    if !crate::core::paths::same_path(&hit.path, &path) {
                        found.push(lsp::Location { path: hit.path, range: lsp::LspRange { start: lsp::LspPosition { line: hit.line - 1, character: hit.column }, end: lsp::LspPosition { line: hit.line - 1, character: hit.column + hit.length } } });
                    }
                }
            }
            found
        };
        self.finish_safe_delete(&path, version, declaration, others);
    }

    fn finish_safe_delete(&mut self, path: &Path, version: u64, declaration: refactor::Declaration, usages: Vec<lsp::Location>) {
        let Some(index) = self.doc_index(path) else { return };
        if !usages.is_empty() {
            let items: Vec<Usage> = self.locations_to_usages(&usages);
            let title = trf("{0} — {1} usage(s): not deleted", &[&declaration.name, &items.len().to_string()]);
            self.toast(trf("'{0}' is used {1} time(s): nothing was deleted.", &[&declaration.name, &items.len().to_string()]), None);
            self.usages = (title.clone(), items.clone());
            self.show_usages(title, items, None);
            return;
        }
        if self.docs[index].buffer.version != version {
            self.toast("The file changed meanwhile: nothing was deleted.", None);
            return;
        }
        let text = self.docs[index].buffer.text();
        self.replace_doc_text(index, &refactor::delete_range(&text, declaration.delete));
        self.toast(trf("'{0}' had no usages: deleted.", &[&declaration.name]), None);
    }

    fn locations_to_usages(&self, locations: &[lsp::Location]) -> Vec<Usage> {
        locations
            .iter()
            .map(|l| {
                let text = match self.doc_index(&l.path) {
                    Some(i) => self.docs[i].buffer.text().lines().nth(l.range.start.line).unwrap_or("").to_string(),
                    None => std::fs::read_to_string(&l.path).ok().and_then(|t| t.lines().nth(l.range.start.line).map(str::to_string)).unwrap_or_default(),
                };
                Usage { path: l.path.clone(), line: l.range.start.line + 1, column: l.range.start.character, length: l.range.end.character.saturating_sub(l.range.start.character), text }
            })
            .collect()
    }

    /// ToString / Deconstruct: written into the type at the caret.
    fn generate_member(&mut self, index: usize, item: &Item) {
        let doc = &self.docs[index];
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(doc.sel.head.min(doc.buffer.len_chars()));
        let unit = doc.indent.clone();
        let Some(shape) = generate::csharp_type_at(&text, byte, &unit) else { return };
        let member = match item {
            Item::ToStringMethod => generate::to_string_method(&shape, &unit),
            _ => generate::deconstruct_method(&shape, &unit),
        };
        self.insert_generated(index, &text, &shape, &member, false);
    }

    fn insert_generated(&mut self, index: usize, text: &str, shape: &TypeShape, member: &str, after_fields: bool) {
        let (at, insert) = generate::insertion(text, shape, member, after_fields);
        let new_text = format!("{}{}{}", &text[..at], insert, &text[at..]);
        self.replace_doc_text(index, &new_text);
        if let Some(doc) = self.docs.get_mut(index) {
            let caret = doc.buffer.rope.byte_to_char((at + insert.len() - insert.trim_start_matches('\n').len()).min(doc.buffer.rope.len_bytes()));
            doc.sel = crate::core::buffer::Selection::caret(caret);
            doc.reveal = true;
        }
    }

    /// The popup and the constructor checklist.
    pub(super) fn actions_popup_ui(&mut self, ui: &mut Ui, th: &Theme) {
        self.constructor_dialog_ui(ui, th);
        if self.analysis.actions.is_none() {
            return;
        }
        // No documentation card over the list.
        if let Some(doc) = self.docs.get_mut(self.active) {
            doc.close_popups();
        }
        let Some(popup) = self.analysis.actions.as_mut() else { return };
        let c = th.c;
        let visible = popup.visible();
        if popup.selected >= visible.len() {
            popup.selected = visible.len().saturating_sub(1);
        }
        let screen = ui.ctx().content_rect();
        let height = 90.0 + visible.len().min(14) as f32 * ROW + 24.0;
        let x = popup.anchor.x.clamp(screen.left() + 8.0, (screen.right() - WIDTH - 8.0).max(screen.left() + 8.0));
        let y = if popup.anchor.y + height > screen.bottom() - 8.0 { (popup.anchor.y - height - 24.0).max(screen.top() + 8.0) } else { popup.anchor.y };
        let language = Language::from_path(&popup.path);
        let mut clicked: Option<usize> = None;
        let mut rows: Vec<Rect> = Vec::new();
        let shown = egui::Area::new(egui::Id::unique("nextide-actions-popup")).order(egui::Order::Foreground).fixed_pos(pos2(x, y)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(WIDTH - 12.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    let (glyph, title) = match popup.mode {
                        PopupMode::Refactor => (icons::AUTO_FIX_HIGH, "Refactor this"),
                        PopupMode::Generate => (icons::NOTE_ADD, "Generate"),
                    };
                    widgets::icon(ui, glyph, 17.0, c.primary);
                    widgets::text(ui, title, widgets::label(), c.on_surface);
                    ui.add_space(8.0);
                    let filter = if popup.filter.is_empty() { "type to filter".to_string() } else { format!("{}▏", popup.filter) };
                    widgets::text(ui, filter, widgets::small(), if popup.filter.is_empty() { c.outline } else { c.primary });
                    if popup.pending > 0 {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(6.0);
                            ui.spinner();
                        });
                        ui.ctx().request_repaint_after_secs(0.1);
                    }
                });
                ui.add_space(4.0);
                widgets::divider(ui, th);
                if visible.is_empty() {
                    ui.add_space(6.0);
                    let text = if popup.pending > 0 { "  Asking the language server…" } else if popup.filter.is_empty() { "  Nothing available here" } else { "  Nothing matches" };
                    widgets::text(ui, text, widgets::small(), c.outline);
                    ui.add_space(6.0);
                }
                egui::ScrollArea::vertical().max_height(14.0 * ROW + 40.0).auto_shrink([false, true]).show(ui, |ui| {
                    let mut section = None;
                    for (row, (group, item)) in visible.iter().enumerate() {
                        if section != Some(*group) {
                            section = Some(*group);
                            ui.add_space(4.0);
                            widgets::text(ui, format!("  {}", tr(group.title())), widgets::label_small(), c.primary);
                            ui.add_space(2.0);
                        }
                        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                        let active = row == popup.selected;
                        if active {
                            ui.painter().rect_filled(rect, CornerRadius::same(6), c.secondary_container);
                            ui.scroll_to_rect(rect, None);
                        } else if response.hovered() {
                            ui.painter().rect_filled(rect, CornerRadius::same(6), th.hover());
                        }
                        if response.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            popup.selected = row;
                        }
                        let fg = if active { c.on_secondary_container } else { c.on_surface };
                        widgets::paint_icon(ui, Rect::from_min_size(rect.min + vec2(6.0, 3.0), egui::Vec2::splat(20.0)), item.icon(), 16.0, c.primary);
                        let source = item.source();
                        let source_width = if source.is_empty() { 0.0 } else { 64.0 };
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 32.0, rect.center().y), rect.width() - 44.0 - source_width, &item.label(), widgets::body(), fg);
                        if !source.is_empty() {
                            widgets::paint_text_clipped(ui, pos2(rect.right() - source_width, rect.center().y), source_width - 6.0, tr(source), widgets::small(), c.outline);
                        }
                        if response.clicked() {
                            clicked = Some(row);
                        }
                        rows.push(rect);
                    }
                });
                ui.add_space(4.0);
                widgets::divider(ui, th);
                ui.add_space(3.0);
                widgets::text(ui, "  Up / Down · Enter applies · type to filter · Esc closes", widgets::small(), c.outline);
                if popup.mode == PopupMode::Generate && visible.iter().any(|(_, i)| matches!(i, Item::Server(a) if a.title.ends_with("...") || a.title.ends_with('…'))) {
                    widgets::text(ui, "  Server entries ending with … apply to every member (no chooser here).", widgets::small(), c.outline);
                }
                if let Some(note) = &popup.note {
                    ui.add(egui::Label::new(egui::RichText::new(format!("  {note}")).font(widgets::small()).color(c.warning)).wrap());
                }
                ui.add_space(2.0);
            });
        });
        let rect = shown.response.rect;
        if let Some(row) = clicked {
            popup.selected = row;
        }
        let selected = popup.selected;
        let wanted = visible.get(selected).cloned();
        let opened_pass = popup.opened_pass;
        if let (Some((_, item)), Some(row_rect)) = (wanted, rows.get(selected).copied()) {
            let at = pos2(rect.right() + 8.0, row_rect.top() - 6.0);
            if let Some(preview) = self.popup_preview(&item) {
                match &preview {
                    CodePreview::Ready { resolved: Value::String(note), .. } => show_note(ui.ctx(), th, at, note),
                    _ => super::editor::show_code_preview(ui.ctx(), th, at, &preview, language),
                }
            }
        }
        if clicked.is_some() {
            self.apply_selected_popup_item();
            return;
        }
        let outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p)));
        if outside && ui.ctx().cumulative_pass_nr() > opened_pass + 1 {
            self.analysis.actions = None;
        }
    }

    /// What the selected entry would change: the server's edit (resolved on demand), or what
    /// NextIDE's own refactoring does.
    fn popup_preview(&mut self, item: &Item) -> Option<CodePreview> {
        let popup = self.analysis.actions.as_ref()?;
        let index = self.doc_index(&popup.path)?;
        let doc = &self.docs[index];
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(popup.at.min(doc.buffer.len_chars()));
        let stem = doc.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        match item {
            Item::Server(action) => {
                if let Some(preview) = popup.previews.get(&action.title) {
                    return Some(preview.clone());
                }
                let (title, path, kind) = (action.title.clone(), popup.path.clone(), popup.kind);
                let preview = if action.raw.get("edit").is_none() && action.raw.get("data").is_some() {
                    if let Some(kind) = kind {
                        if let Some(client) = self.client(kind) {
                            let id = client.resolve_code_action(&action.raw);
                            let title = title.clone();
                            self.lsp_then(
                                kind,
                                id,
                                Box::new(move |app: &mut App, result| {
                                    let preview = match (result, app.doc_index(&path)) {
                                        (Ok(resolved), Some(index)) => preview_of(&path, &app.docs[index].buffer.text(), &resolved),
                                        _ => CodePreview::Unavailable,
                                    };
                                    if let Some(popup) = app.analysis.actions.as_mut() {
                                        popup.previews.insert(title, preview);
                                    }
                                }),
                            );
                        }
                    }
                    CodePreview::Loading
                } else {
                    preview_of(&path, &text, &action.raw)
                };
                self.analysis.actions.as_mut()?.previews.insert(title, preview.clone());
                Some(preview)
            }
            Item::Rename => Some(note_preview(tr("Renames the symbol and every usage in the solution (language server)."))),
            Item::RenameFile(name) => Some(note_preview(&trf("Renames the file to {0}.cs. The code does not change.", &[name]))),
            Item::MoveToFolder => Some(note_preview(tr("Moves the file to another folder of the project, then offers to change its namespace to the folder's."))),
            Item::MoveType(_) => {
                let moved = refactor::move_type_to_file(&text, &stem, byte)?;
                let lines = lsp::preview_lines(&text, &moved.remaining, 1, 24);
                Some(CodePreview::Ready { lines, others: vec![(trf("{0}.cs (new file, {1} lines)", &[&moved.name, &moved.new_file.lines().count().to_string()]), 1)], resolved: Value::Null })
            }
            Item::SafeDelete(_) => {
                let declaration = refactor::declaration_at(doc.language, &text, byte)?;
                let lines = lsp::preview_lines(&text, &refactor::delete_range(&text, declaration.delete), 1, 24);
                Some(CodePreview::Ready { lines, others: Vec::new(), resolved: Value::Null })
            }
            Item::ToStringMethod | Item::Deconstruct | Item::Constructor => {
                let shape = generate::csharp_type_at(&text, byte, &doc.indent)?;
                let (member, after_fields) = match item {
                    Item::ToStringMethod => (generate::to_string_method(&shape, &doc.indent), false),
                    Item::Deconstruct => (generate::deconstruct_method(&shape, &doc.indent), false),
                    _ => {
                        let chosen: Vec<usize> = shape.assignable().into_iter().filter(|&i| !shape.members[i].initialized).collect();
                        (generate::constructor(&shape, &chosen, &doc.indent), true)
                    }
                };
                let (at, insert) = generate::insertion(&text, &shape, &member, after_fields);
                let new_text = format!("{}{}{}", &text[..at], insert, &text[at..]);
                Some(CodePreview::Ready { lines: lsp::preview_lines(&text, &new_text, 1, 24), others: Vec::new(), resolved: Value::Null })
            }
        }
    }

    fn constructor_dialog_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(dialog) = self.analysis.constructor.as_mut() else { return };
        let c = th.c;
        let mut result: Option<bool> = None;
        egui::Modal::new(egui::Id::unique("nextide-generate-constructor")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::NOTE_ADD, 20.0, c.primary);
                widgets::text(ui, trf("Generate a constructor for {0}", &[&dialog.shape.name]), widgets::title(), c.on_surface);
            });
            ui.add_space(4.0);
            widgets::text(ui, "Members the constructor sets:", widgets::body(), c.on_surface_variant);
            ui.add_space(4.0);
            for (member, on) in dialog.members.iter_mut() {
                let m = &dialog.shape.members[*member];
                ui.horizontal(|ui| {
                    ui.checkbox(on, "");
                    ui.label(egui::RichText::new(&m.name).font(widgets::mono(12.5)).color(c.on_surface));
                    widgets::text(ui, format!("{}{}", m.ty, if m.property { tr(" (property)") } else { "" }), widgets::small(), c.outline);
                });
            }
            let chosen: Vec<usize> = dialog.members.iter().filter(|(_, on)| *on).map(|(i, _)| *i).collect();
            let exists = dialog.shape.has_constructor(&chosen);
            if exists {
                widgets::text(ui, "A constructor with these parameters exists already.", widgets::small(), c.error);
            }
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = ui.add_enabled_ui(!exists, |ui| widgets::button(ui, th, widgets::Btn::Filled, None, "Generate").clicked()).inner;
                if ok || (!exists && ui.input(|i| i.key_pressed(Key::Enter))) {
                    result = Some(true);
                }
                if widgets::button(ui, th, widgets::Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    result = Some(false);
                }
            });
        });
        match result {
            Some(true) => {
                let Some(dialog) = self.analysis.constructor.take() else { return };
                let Some(index) = self.doc_index(&dialog.path).filter(|&i| self.docs[i].buffer.version == dialog.version) else {
                    self.toast("The file changed meanwhile: generate again.", None);
                    return;
                };
                let chosen: Vec<usize> = dialog.members.iter().filter(|(_, on)| *on).map(|(i, _)| *i).collect();
                let unit = self.docs[index].indent.clone();
                let member = generate::constructor(&dialog.shape, &chosen, &unit);
                let text = self.docs[index].buffer.text();
                self.insert_generated(index, &text, &dialog.shape, &member, true);
            }
            Some(false) => self.analysis.constructor = None,
            None => {}
        }
    }
}

/// Char column of `word` as a whole word in `line`.
fn find_word(line: &str, word: &str) -> Option<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(at) = line[from..].find(word).map(|i| i + from) {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        if before.is_none_or(|c| !is_word(c)) && after.is_none_or(|c| !is_word(c)) {
            return Some(line[..at].chars().count());
        }
        from = at + word.len();
    }
    None
}
