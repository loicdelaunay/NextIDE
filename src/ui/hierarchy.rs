//! The Hierarchy tool window: type hierarchy (supertypes / subtypes) and call hierarchy
//! (callers / callees) of the symbol at the caret, as a lazy tree (expanding a node loads the
//! next level). From the language server when it offers them (`typeHierarchyProvider`,
//! `callHierarchyProvider`: Roslyn, gopls, rust-analyzer for calls…); otherwise from the code
//! index and the syntax tree: C# base lists for types, call sites found by name for calls.

use super::app::App;
use super::icons;
use super::panels::empty_state;
use super::widgets;
use crate::core::hierarchy::{self, Item};
use crate::core::i18n::{tr, trf};
use crate::core::index::{CodeIndex, TextSearchOptions};
use crate::core::lsp;
use crate::core::syntax::Language;
use crate::core::toolchain::ServerKind;
use egui::{Rect, Sense, Ui, pos2, vec2};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Supertypes,
    Subtypes,
    Callers,
    Callees,
}

impl Mode {
    fn is_type(self) -> bool {
        matches!(self, Mode::Supertypes | Mode::Subtypes)
    }

    fn title(self) -> &'static str {
        match self {
            Mode::Supertypes => "Supertypes",
            Mode::Subtypes => "Subtypes",
            Mode::Callers => "Callers",
            Mode::Callees => "Callees",
        }
    }
}

pub struct TreeNode {
    pub item: Item,
    pub depth: usize,
    /// None until the next level was asked for.
    pub children: Option<Vec<usize>>,
    pub expanded: bool,
    pub loading: bool,
}

#[derive(Default)]
pub struct HierarchyView {
    pub mode: Option<Mode>,
    /// The tree; node 0 is the root.
    pub nodes: Vec<TreeNode>,
    /// The language server whose items these are (None: NextIDE's own search).
    pub server: Option<ServerKind>,
    /// Bumped at each new hierarchy: late answers of an older one are dropped.
    pub generation: u64,
    pub message: Option<String>,
    pub selected: Option<usize>,
}

fn has_provider(capabilities: &serde_json::Value, key: &str) -> bool {
    capabilities.get(key).is_some_and(|v| !v.is_null() && v != &json!(false))
}

/// The item of a declaration found in the index (types and members).
fn index_item(index: &CodeIndex, root: &Path, name: &str, types: bool) -> Option<Item> {
    let hit = index.search_symbols(root, name, 60).into_iter().find(|h| h.name == name && h.kind.is_type() == types)?;
    Some(Item {
        name: hit.name.clone(),
        detail: hit.container.clone(),
        kind: match hit.kind {
            crate::core::syntax::SymbolKind::Interface => 11,
            crate::core::syntax::SymbolKind::Struct => 23,
            crate::core::syntax::SymbolKind::Enum => 10,
            kind if kind.is_type() => 5,
            _ => 6,
        },
        path: Some(hit.path.clone()),
        line: hit.line.saturating_sub(1),
        column: hit.column.saturating_sub(1),
        raw: serde_json::Value::Null,
        calls: 0,
        sites: Vec::new(),
    })
}

fn unresolved(name: &str, kind: u8) -> Item {
    Item { name: name.to_string(), detail: tr("not in the solution").to_string(), kind, path: None, line: 0, column: 0, raw: serde_json::Value::Null, calls: 0, sites: Vec::new() }
}

/// The next level of a hierarchy without the language server (off the UI thread).
fn search_level(index: &CodeIndex, root: &Path, item: &Item, mode: Mode) -> Vec<Item> {
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    match mode {
        Mode::Supertypes => {
            let Some(path) = &item.path else { return Vec::new() };
            let source = read(path);
            let Some(declaration) = hierarchy::csharp_types(&source).into_iter().find(|t| t.name == item.name) else { return Vec::new() };
            declaration.bases.iter().map(|base| index_item(index, root, base, true).unwrap_or_else(|| unresolved(base, if base.starts_with('I') && base.chars().nth(1).is_some_and(char::is_uppercase) { 11 } else { 5 }))).collect()
        }
        Mode::Subtypes => {
            let options = TextSearchOptions { match_case: true, whole_word: true, regex: false };
            let mut files: Vec<PathBuf> = index.search_text(root, &item.name, options, 2000).into_iter().map(|h| h.path).filter(|p| p.extension().is_some_and(|e| e == "cs")).collect();
            files.sort();
            files.dedup();
            let mut found = Vec::new();
            for path in files {
                for declaration in hierarchy::csharp_types(&read(&path)).into_iter().filter(|t| t.bases.iter().any(|b| *b == item.name)) {
                    found.push(Item { name: declaration.name, detail: declaration.container, kind: declaration.kind, path: Some(path.clone()), line: declaration.line, column: declaration.column, raw: serde_json::Value::Null, calls: 0, sites: Vec::new() });
                }
            }
            found
        }
        Mode::Callers => {
            let options = TextSearchOptions { match_case: true, whole_word: true, regex: false };
            let mut callers: Vec<Item> = Vec::new();
            let mut texts: HashMap<PathBuf, String> = HashMap::new();
            for hit in index.search_text(root, &item.name, options, 2000) {
                let language = Language::from_path(&hit.path);
                let source: &str = texts.entry(hit.path.clone()).or_insert_with(|| read(&hit.path));
                let line_start: usize = source.split_inclusive('\n').take(hit.line.saturating_sub(1)).map(str::len).sum();
                let line_text = source[line_start..].lines().next().unwrap_or("");
                let byte = line_start + line_text.char_indices().nth(hit.column).map(|(b, _)| b).unwrap_or(line_text.len());
                if !hierarchy::is_call_site(source, byte, &item.name) {
                    continue;
                }
                let Some((name, line, column, _)) = hierarchy::enclosing_member(language, source, byte) else { continue };
                match callers.iter_mut().find(|c| c.path.as_deref() == Some(hit.path.as_path()) && c.line == line && c.name == name) {
                    Some(caller) => {
                        caller.calls += 1;
                        caller.sites.push((hit.line - 1, hit.column));
                    }
                    None => callers.push(Item { name, detail: hit.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), kind: 6, path: Some(hit.path.clone()), line, column, raw: serde_json::Value::Null, calls: 1, sites: vec![(hit.line - 1, hit.column)] }),
                }
            }
            callers
        }
        Mode::Callees => {
            let Some(path) = &item.path else { return Vec::new() };
            let source = read(path);
            let line_start: usize = source.split_inclusive('\n').take(item.line).map(str::len).sum();
            let line_text = source[line_start.min(source.len())..].lines().next().unwrap_or("");
            let byte = line_start + line_text.char_indices().nth(item.column).map(|(b, _)| b).unwrap_or(0);
            let language = Language::from_path(path);
            let Some((_, _, _, range)) = hierarchy::enclosing_member(language, &source, byte) else { return Vec::new() };
            let mut callees: Vec<Item> = Vec::new();
            for (name, line, column) in hierarchy::calls_in(language, &source, range) {
                match callees.iter_mut().find(|c| c.name == name) {
                    Some(callee) => {
                        callee.calls += 1;
                        callee.sites.push((line, column));
                    }
                    None => {
                        let mut callee = index_item(index, root, &name, false).unwrap_or_else(|| unresolved(&name, 6));
                        callee.calls = 1;
                        callee.sites = vec![(line, column)];
                        callees.push(callee);
                    }
                }
            }
            callees
        }
    }
}

impl App {
    /// Type hierarchy (`types`) or call hierarchy of the symbol at the caret.
    pub(super) fn open_hierarchy(&mut self, types: bool) {
        let index = self.active;
        let Some(doc) = self.docs.get(index).filter(|d| d.media.is_none()) else { return };
        let at = doc.sel.head;
        let mode = if types { Mode::Supertypes } else { Mode::Callers };
        let path = doc.path.clone();
        let language = doc.language;
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(at.min(doc.buffer.len_chars()));
        let word = doc.buffer.slice(doc.buffer.word_range(at));
        let word_byte = doc.buffer.rope.char_to_byte(doc.buffer.word_range(at).start);
        let view = &mut self.analysis.hierarchy;
        view.generation += 1;
        view.mode = Some(mode);
        view.nodes.clear();
        view.selected = None;
        view.message = None;
        view.server = None;
        self.show_tool(super::app::Tool::Hierarchy);
        let generation = self.analysis.hierarchy.generation;

        let kind = self.server_kind(index).filter(|k| self.server_ready(*k));
        let provider = if types { "typeHierarchyProvider" } else { "callHierarchyProvider" };
        if let Some(kind) = kind.filter(|k| self.client(*k).is_some_and(|c| has_provider(&c.capabilities(), provider))) {
            self.sync_doc(index);
            // The caret, then the member (or type) around it, as Rider does from inside a body.
            let doc = &self.docs[index];
            let mut positions = vec![Self::lsp_position(doc, at)];
            let around = if types { hierarchy::enclosing_type(&text, byte) } else { hierarchy::enclosing_member(language, &text, byte).map(|(_, line, column, _)| (line, column)) };
            if let Some((line, column)) = around {
                positions.push(Self::lsp_position(doc, doc.buffer.char_at(line, column)));
            }
            self.analysis.hierarchy.server = Some(kind);
            self.analysis.hierarchy.message = Some(trf("Asking {0}…", &[kind.label()]));
            self.prepare_hierarchy(kind, path, positions, types, generation);
            return;
        }

        // NextIDE's own search: C# base lists, call sites by name.
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let Some(root) = root else { return };
        if types && language != Language::CSharp {
            self.analysis.hierarchy.message = Some(trf("The type hierarchy of {0} files needs their language server (C# works from the code index too).", &[language.label()]));
            return;
        }
        let item = if types {
            let declared = hierarchy::csharp_types(&text);
            match declared.iter().find(|t| t.name == word).or_else(|| declared.iter().rfind(|t| t.line <= doc_line(&text, byte))) {
                Some(t) if t.name == word || !word.chars().next().is_some_and(char::is_uppercase) => Some(Item { name: t.name.clone(), detail: t.container.clone(), kind: t.kind, path: Some(path.clone()), line: t.line, column: t.column, raw: serde_json::Value::Null, calls: 0, sites: Vec::new() }),
                _ => index_item(&self.index, &root, &word, true),
            }
        } else {
            let member = hierarchy::enclosing_member(language, &text, byte);
            let on_call = hierarchy::is_call_site(&text, word_byte, &word);
            match member {
                Some((name, line, column, _)) if !on_call || name == word => Some(Item { name, detail: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), kind: 6, path: Some(path.clone()), line, column, raw: serde_json::Value::Null, calls: 0, sites: Vec::new() }),
                _ => index_item(&self.index, &root, &word, false),
            }
        };
        match item {
            Some(item) => {
                self.analysis.hierarchy.nodes = vec![TreeNode { item, depth: 0, children: None, expanded: true, loading: false }];
                self.load_hierarchy_children(0);
            }
            None => self.analysis.hierarchy.message = Some(tr(if types { "No type found at the caret." } else { "No method or function found at the caret." }).to_string()),
        }
    }

    /// `textDocument/prepare…Hierarchy` at the first position; the next ones when it finds nothing.
    fn prepare_hierarchy(&mut self, kind: ServerKind, path: PathBuf, mut positions: Vec<lsp::LspPosition>, types: bool, generation: u64) {
        if positions.is_empty() {
            self.analysis.hierarchy.message = Some(tr(if types { "No type hierarchy here: put the caret on a type." } else { "No call hierarchy here: put the caret on a method or function." }).to_string());
            return;
        }
        let position = positions.remove(0);
        let method = if types { "textDocument/prepareTypeHierarchy" } else { "textDocument/prepareCallHierarchy" };
        let Some(client) = self.client(kind) else { return };
        let id = client.request(method, json!({ "textDocument": { "uri": lsp::path_to_uri(&path) }, "position": { "line": position.line, "character": position.character } }));
        self.lsp_then(
            kind,
            id,
            Box::new(move |app: &mut App, result| {
                if app.analysis.hierarchy.generation != generation {
                    return;
                }
                match result.map(|v| hierarchy::parse_items(&v)).unwrap_or_default().into_iter().next() {
                    Some(root) => {
                        let view = &mut app.analysis.hierarchy;
                        view.message = None;
                        view.nodes = vec![TreeNode { item: root, depth: 0, children: None, expanded: true, loading: false }];
                        app.load_hierarchy_children(0);
                    }
                    None => app.prepare_hierarchy(kind, path, positions, types, generation),
                }
            }),
        );
    }

    /// Asks for the next level of node `node`.
    fn load_hierarchy_children(&mut self, node: usize) {
        let view = &mut self.analysis.hierarchy;
        let (Some(mode), Some(entry)) = (view.mode, view.nodes.get_mut(node)) else { return };
        if entry.children.is_some() || entry.loading {
            return;
        }
        entry.loading = true;
        let item = entry.item.clone();
        let depth = entry.depth + 1;
        let generation = view.generation;
        let apply = move |app: &mut App, items: Vec<Item>| {
            let view = &mut app.analysis.hierarchy;
            if view.generation != generation || view.mode != Some(mode) {
                return;
            }
            let start = view.nodes.len();
            let count = items.len();
            view.nodes.extend(items.into_iter().map(|item| TreeNode { item, depth, children: None, expanded: false, loading: false }));
            if let Some(entry) = view.nodes.get_mut(node) {
                entry.loading = false;
                entry.children = Some((start..start + count).collect());
                entry.expanded = true;
            }
        };
        if let (Some(kind), false) = (view.server, item.raw.is_null()) {
            let method = match mode {
                Mode::Supertypes => "typeHierarchy/supertypes",
                Mode::Subtypes => "typeHierarchy/subtypes",
                Mode::Callers => "callHierarchy/incomingCalls",
                Mode::Callees => "callHierarchy/outgoingCalls",
            };
            let Some(client) = self.client(kind) else { return };
            let id = client.request(method, json!({ "item": item.raw }));
            self.lsp_then(
                kind,
                id,
                Box::new(move |app: &mut App, result| {
                    let items = match (&result, mode) {
                        (Ok(value), Mode::Callers) => hierarchy::parse_calls(value, "from"),
                        (Ok(value), Mode::Callees) => hierarchy::parse_calls(value, "to"),
                        (Ok(value), _) => hierarchy::parse_items(value),
                        (Err(_), _) => Vec::new(),
                    };
                    apply(app, items);
                }),
            );
            return;
        }
        let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else { return };
        let index = self.index.clone();
        self.spawn(move |tx, _| {
            let items = search_level(&index, &root, &item, mode);
            let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| apply(app, items))));
        });
    }

    /// Another direction for the same root (supertypes ⇄ subtypes, callers ⇄ callees).
    fn switch_hierarchy_mode(&mut self, mode: Mode) {
        let view = &mut self.analysis.hierarchy;
        let Some(root) = view.nodes.first().map(|n| n.item.clone()) else { return };
        view.generation += 1;
        view.mode = Some(mode);
        view.nodes = vec![TreeNode { item: root, depth: 0, children: None, expanded: true, loading: false }];
        view.selected = None;
        self.load_hierarchy_children(0);
    }

    fn open_hierarchy_item(&mut self, item: &Item) {
        let Some(path) = item.path.clone() else {
            self.toast(trf("{0} is not declared in the solution.", &[&item.name]), None);
            return;
        };
        self.open_at(&path, item.line + 1, item.column, item.name.chars().count());
    }

    pub(super) fn hierarchy_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let Some(mode) = self.analysis.hierarchy.mode else {
            empty_state(ui, &th, icons::SCHEMA, "No hierarchy yet", &trf("Type hierarchy ({0}) or call hierarchy ({1}) of the symbol at the caret, also in the editor's Refactor menu.", &[&self.keymap.label(super::keymap::Command::TypeHierarchy), &self.keymap.label(super::keymap::Command::CallHierarchy)]));
            return;
        };
        let mut switch: Option<Mode> = None;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let options = if mode.is_type() { [Mode::Supertypes, Mode::Subtypes] } else { [Mode::Callers, Mode::Callees] };
            for option in options {
                if widgets::chip(ui, &th, None, option.title(), mode == option).clicked() && option != mode {
                    switch = Some(option);
                }
            }
            ui.add_space(8.0);
            let source = match self.analysis.hierarchy.server {
                Some(kind) => trf("from {0}", &[kind.label()]),
                None if mode.is_type() => tr("from the code index (C# base lists)").to_string(),
                None => tr("from the code index: calls found by name, overloads not told apart").to_string(),
            };
            widgets::text(ui, source, widgets::small(), c.outline);
        });
        ui.add_space(4.0);
        if let Some(message) = self.analysis.hierarchy.message.clone() {
            empty_state(ui, &th, icons::SCHEMA, mode.title(), &message);
        }
        // Visible rows: the expanded nodes, depth first.
        let view = &self.analysis.hierarchy;
        let mut rows: Vec<usize> = Vec::new();
        let mut stack = if view.nodes.is_empty() { vec![] } else { vec![0usize] };
        while let Some(node) = stack.pop() {
            rows.push(node);
            if let (true, Some(children)) = (view.nodes[node].expanded, &view.nodes[node].children) {
                stack.extend(children.iter().rev());
            }
        }
        let mut toggle: Option<usize> = None;
        let mut open: Option<usize> = None;
        let selected = view.selected;
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("hierarchy-tree").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
            for &node in &rows[range] {
                let entry = &view.nodes[node];
                let (rect, response) = widgets::row(ui, &th, ("hierarchy", node), 24.0, selected == Some(node));
                let x = rect.left() + 10.0 + entry.depth as f32 * 18.0;
                let leaf = entry.children.as_ref().is_some_and(|c| c.is_empty());
                let chevron = Rect::from_center_size(pos2(x + 8.0, rect.center().y), vec2(18.0, 18.0));
                if entry.loading {
                    widgets::paint_icon(ui, chevron, icons::PROGRESS_ACTIVITY, 14.0, c.outline);
                    ui.ctx().request_repaint_after_secs(0.2);
                } else if !leaf {
                    widgets::paint_icon(ui, chevron, if entry.expanded && entry.children.is_some() { icons::EXPAND_MORE } else { icons::CHEVRON_RIGHT }, 16.0, c.on_surface_variant);
                }
                let glyph = match entry.item.kind {
                    11 => icons::DATA_OBJECT,
                    5 | 23 | 10 => icons::CATEGORY,
                    _ => icons::FUNCTION,
                };
                let color = if entry.item.path.is_some() { c.primary } else { c.outline };
                widgets::paint_icon(ui, Rect::from_center_size(pos2(x + 28.0, rect.center().y), vec2(18.0, 18.0)), glyph, 15.0, color);
                let name_color = if entry.item.path.is_some() { c.on_surface } else { c.outline };
                let width = widgets::paint_text_clipped(ui, pos2(x + 42.0, rect.center().y), rect.right() - x - 60.0, &entry.item.name, widgets::body(), name_color);
                let mut detail = entry.item.detail.clone();
                if entry.item.calls > 1 {
                    detail = trf("{0} calls  {1}", &[&entry.item.calls.to_string(), &detail]);
                }
                widgets::paint_text_clipped(ui, pos2(x + 52.0 + width, rect.center().y), (rect.right() - x - width - 70.0).max(0.0), &detail, widgets::small(), c.outline);
                let chevron_hit = ui.interact(chevron, ui.scope_id().with(("hierarchy-chevron", node)), Sense::click());
                if chevron_hit.clicked() {
                    toggle = Some(node);
                } else if response.double_clicked() {
                    toggle = Some(node);
                    open = Some(node);
                } else if response.clicked() {
                    open = Some(node);
                }
            }
        });
        if let Some(node) = toggle {
            let entry = &mut self.analysis.hierarchy.nodes[node];
            if entry.children.is_none() {
                self.load_hierarchy_children(node);
            } else {
                entry.expanded = !entry.expanded;
            }
        }
        if let Some(node) = open {
            self.analysis.hierarchy.selected = Some(node);
            let item = self.analysis.hierarchy.nodes[node].item.clone();
            self.open_hierarchy_item(&item);
        }
        if let Some(mode) = switch {
            self.switch_hierarchy_mode(mode);
        }
    }
}

/// 0-based line of `byte`.
fn doc_line(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].matches('\n').count()
}
