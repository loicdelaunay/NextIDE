//! The C and C++ standard library reference (`core::cppdocs`) in the editor: hover cards for
//! standard names, clangd's hover answers made readable and completed with the reference, and
//! completion after `std::` (or another standard namespace), after `.` on a variable of a
//! standard type, and among the words of C/C++ files when no server answers.

use super::app::{App, LspState};
use super::editor::Doc;
use crate::core::cppdocs::{self, Context, Entry, Resolved};
use crate::core::docs::DocCard;
use crate::core::i18n::{tr, trf};
use crate::core::lsp::{CompletionItem, ResolvedCompletion};
use crate::core::syntax::Language;
use std::collections::{HashMap, HashSet};

fn is_c_family(doc: &Doc) -> bool {
    matches!(doc.language, Language::C | Language::Cpp)
}

/// The text of the line before char `at`, and the byte offset of `at` in the document.
fn line_before(doc: &Doc, at: usize) -> (String, usize) {
    let rope = &doc.buffer.rope;
    let at = at.min(rope.len_chars());
    let start = rope.line_to_char(rope.char_to_line(at));
    (doc.buffer.slice(start..at), rope.char_to_byte(at))
}

/// The standard name at char `at` of a C or C++ document, resolved through the usings and
/// aliases of the file.
pub(super) fn entry_at(doc: &Doc, at: usize) -> Option<Resolved<'static>> {
    if !is_c_family(doc) {
        return None;
    }
    let rope = &doc.buffer.rope;
    let at = at.min(rope.len_chars());
    let line = rope.char_to_line(at);
    let column = at - rope.line_to_char(line);
    let written = cppdocs::written_at(&rope.line(line).to_string(), column)?;
    let text = doc.buffer.text();
    let scope = cppdocs::scope_of(&text);
    cppdocs::library().resolve(&written, &scope, doc.language, &text, rope.char_to_byte(at))
}

/// The reference card of the standard name at `at`, and whether it was written qualified
/// (then it wins over declarations of the code with the same name).
pub(super) fn card_at(doc: &Doc, at: usize) -> Option<(DocCard, bool)> {
    entry_at(doc, at).map(|resolved| (resolved.entry.card(doc.language), resolved.qualified))
}

/// clangd's hover card made like the others, with the reference of the standard name added
/// when clangd has no documentation for it.
pub(super) fn refine_server_card(doc: &Doc, at: usize, card: &mut DocCard) {
    cppdocs::refine_clangd_card(card);
    if let Some(resolved) = entry_at(doc, at) {
        // Only when clangd speaks of the same name.
        if card.title.is_empty() || card.title == resolved.entry.simple_name() {
            cppdocs::enrich_server_card(card, resolved.entry, doc.language);
        }
    }
}

fn items_of<'a>(entries: impl IntoIterator<Item = (String, String, &'a Entry)>, language: Language, seen: &mut HashSet<String>) -> (Vec<CompletionItem>, HashMap<String, ResolvedCompletion>) {
    let mut items = Vec::new();
    let mut docs = HashMap::new();
    for (label, insert, entry) in entries {
        if !seen.insert(label.clone()) {
            continue;
        }
        let (item, resolved) = entry.completion_item(&label, &insert, language);
        docs.insert(label, resolved);
        items.push(item);
    }
    (items, docs)
}

/// For the word completion of a C or C++ file: the C library and the names of `std`, with
/// their documentation by label. Nothing after a member access or a qualifier.
pub(super) fn word_items(doc: &Doc, seen: &mut HashSet<String>) -> (Vec<CompletionItem>, HashMap<String, ResolvedCompletion>) {
    if !is_c_family(doc) {
        return Default::default();
    }
    let (before, _) = line_before(doc, doc.sel.head);
    if cppdocs::completion_context(&before) != Context::Word {
        return Default::default();
    }
    let scope = cppdocs::scope_of(&doc.buffer.text());
    items_of(cppdocs::library().word_entries(doc.language, &scope), doc.language, seen)
}

/// The documentation of the reference's items, once the list is installed (the popup beside
/// the list shows it as it shows what a server says of its items).
pub(super) fn fill_completion_docs(doc: &mut Doc, mut docs: HashMap<String, ResolvedCompletion>) {
    let Some(completion) = doc.completion.as_mut() else { return };
    for (index, item) in completion.items.iter().enumerate() {
        if item.raw.is_null() {
            if let Some(resolved) = docs.remove(&item.label) {
                completion.resolved.insert(index, resolved);
            }
        }
    }
}

/// The server's completion items of standard names (clangd's after `std::`, `.`…) get the
/// reference's documentation until the server describes them.
pub(super) fn document_server_items(doc: &mut Doc) {
    if !is_c_family(doc) {
        return;
    }
    let Some(start) = doc.completion.as_ref().map(|c| c.start) else { return };
    let (before, until) = line_before(doc, start);
    let text = doc.buffer.text();
    let scope = cppdocs::scope_of(&text);
    let library = cppdocs::library();
    let entries: Vec<&Entry> = match cppdocs::completion_context(&before) {
        Context::Scope(qualifier) => library.scope_entries(&qualifier, &scope),
        Context::Member { object: Some(object), arrow } => library.member_entries(&text, &object, arrow, until, &scope).unwrap_or_default(),
        Context::Member { object: None, .. } => Vec::new(),
        Context::Word => library.word_entries(doc.language, &scope).into_iter().map(|(_, _, entry)| entry).collect(),
    };
    let mut by_name: HashMap<&str, &Entry> = HashMap::new();
    for entry in entries {
        by_name.entry(entry.simple_name()).or_insert(entry);
    }
    let language = doc.language;
    let Some(completion) = doc.completion.as_mut() else { return };
    for (index, item) in completion.items.iter().enumerate() {
        if item.raw.is_null() || completion.resolved.contains_key(&index) {
            continue;
        }
        if let Some(entry) = by_name.get(item.filter_text.trim()) {
            let (_, resolved) = entry.completion_item(&item.label, &item.insert_text, language);
            completion.resolved.insert(index, resolved);
        }
    }
}

/// What the server says of a completion item once asked, keeping the reference's
/// documentation (and signature) when the server has none.
pub(super) fn keep_reference_docs(previous: Option<&ResolvedCompletion>, mut resolved: ResolvedCompletion) -> ResolvedCompletion {
    if let Some(previous) = previous {
        if resolved.documentation.trim().is_empty() {
            resolved.documentation = previous.documentation.clone();
        }
        if resolved.signature.trim().is_empty() {
            resolved.signature = previous.signature.clone();
        }
    }
    resolved
}

impl App {
    /// Completion without a server after `std::` (`std::chrono::`, `fs::`…) or after `.` on
    /// a variable of a standard type, from the reference. False when the caret is not at
    /// such a place: the usual completion goes on.
    pub(super) fn cpp_scope_completion(&mut self, index: usize) -> bool {
        let Some(doc) = self.docs.get(index).filter(|d| d.language == Language::Cpp) else { return false };
        let (before, until) = line_before(doc, doc.sel.head);
        let context = cppdocs::completion_context(&before);
        if context == Context::Word {
            return false;
        }
        let text = doc.buffer.text();
        let scope = cppdocs::scope_of(&text);
        let library = cppdocs::library();
        let entries = match &context {
            Context::Scope(qualifier) => library.scope_entries(qualifier, &scope),
            Context::Member { object: Some(object), arrow } => library.member_entries(&text, object, *arrow, until, &scope).unwrap_or_default(),
            _ => Vec::new(),
        };
        if entries.is_empty() {
            return false;
        }
        let named = entries.into_iter().map(|e| (e.simple_name().to_string(), e.simple_name().to_string(), e));
        let (items, docs) = items_of(named, Language::Cpp, &mut HashSet::new());
        let note = self.cpp_completion_note(index);
        self.apply_completion(index, items);
        if let Some(doc) = self.docs.get_mut(index) {
            fill_completion_docs(doc, docs);
            if let Some(completion) = doc.completion.as_mut() {
                completion.note = note;
            }
        }
        true
    }

    /// Why the language server does not complete here (shown under the list).
    fn cpp_completion_note(&self, index: usize) -> Option<String> {
        let kind = self.server_kind(index)?;
        match self.server_state(kind).0 {
            LspState::Ready => None,
            LspState::Loading | LspState::Starting => Some(trf("Basic completion: {0} is still loading the projects", &[tr(kind.label())])),
            LspState::Off(_) => Some(trf("Basic completion: {0} is not running (Settings > SDKs)", &[tr(kind.label())])),
        }
    }
}
