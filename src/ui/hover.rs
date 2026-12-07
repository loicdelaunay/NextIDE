//! Builds the hover card of the editor: problems at the place, the reference of keywords,
//! the declaration found in the code with its doc comment ("smart documentation"), then the
//! language server's answer when it comes, and an AI explanation on request.

use super::app::{App, Msg, Pending};
use super::editor::Hover;
use crate::core::docs::{self, CardKind, DocCard};
use crate::core::lsp;
use crate::core::syntax::{Symbol, Token};
use crate::core::toolchain::ServerKind;
use serde_json::Value;
use std::path::{Path, PathBuf};

impl App {
    /// The pointer rests on the word at `at` of document `index`, or quick documentation was
    /// asked at the caret (`pinned`).
    pub(super) fn hover_at(&mut self, index: usize, at: usize, pinned: bool) {
        // Paused in the debugger: the value of what is under the pointer (or the caret).
        if self.debug_hover(index, at, pinned) {
            return;
        }
        let explainable = self.ai_config().is_some();
        let Some(doc) = self.docs.get_mut(index) else { return };
        let mut word_range = doc.buffer.word_range(at);
        if word_range.is_empty() && pinned && at > 0 {
            word_range = doc.buffer.word_range(at - 1); // caret just after the word
        }
        if word_range.is_empty() {
            return;
        }
        let word = doc.buffer.slice(word_range.clone());
        let language = doc.language;
        let token = doc.token_at(word_range.start);
        let diagnostics: Vec<_> = doc.diagnostics.iter().filter(|d| d.range.start <= word_range.end && d.range.end >= word_range.start).map(|d| (d.severity, if d.code.is_empty() { d.message.clone() } else { format!("{} — {}", d.code, d.message) })).collect();
        let in_text = matches!(token, Some(Token::String | Token::Comment));

        // C and C++: the standard library reference (`std::tolower`, `printf`).
        let mut cpp = if in_text { None } else { super::cppdocs::card_at(doc, word_range.start) };
        // Keywords and built-in types: the reference card.
        let mut card = if in_text { None } else { docs::keyword_card(language, &word) };
        // A name written with its namespace, or `string` / `vector` (also in the keyword table).
        if cpp.as_ref().is_some_and(|(_, qualified)| *qualified || card.is_some()) {
            card = cpp.take().map(|(card, _)| card);
        }
        // Declarations: in this file first (nearest one before the word), then in the index.
        if card.is_none() && !in_text && !language.is_data() {
            let line = doc.buffer.rope.char_to_line(word_range.start.min(doc.buffer.rope.len_chars())) + 1;
            let symbols = doc.symbols();
            let local = symbols.iter().filter(|s| s.name == word).min_by_key(|s| if s.line <= line { line - s.line } else { usize::MAX / 2 + s.line });
            card = match local {
                Some(symbol) => {
                    let text = doc.buffer.text();
                    Some(docs::symbol_card(symbol, &text, doc.path.clone(), language))
                }
                None => self.indexed_symbol_card(&word, language),
            };
            // The declaration itself is not worth a card that only repeats the line.
            if let (Some(c), Some(doc)) = (&card, self.docs.get(index)) {
                let declared_here = c.location.as_ref().map(|(p, l)| p == &doc.path && *l == line).unwrap_or(false);
                if declared_here && c.body.is_empty() && diagnostics.is_empty() {
                    card = None;
                }
            }
        }
        // A standard name the code does not declare itself.
        if card.is_none() {
            card = cpp.map(|(card, _)| card);
        }
        // Framework types and members (DateTime, DateTime.UtcNow): the .NET reference docs.
        if card.is_none() && !in_text && language == crate::core::syntax::Language::CSharp {
            if let Some(doc) = self.docs.get(index) {
                card = framework_card(doc, word_range.clone(), &word);
            }
        }
        let mut card = card.unwrap_or_else(|| DocCard::problems(vec![]));
        card.diagnostics = diagnostics;
        let is_keyword = card.kind == CardKind::Keyword;
        // The language server knows more (types, external libraries): it is asked below.
        let server = self.server_kind(index).filter(|_| self.doc_server_usable(index) && !in_text);
        let now = self.ctx.input(|i| i.time);
        let Some(doc) = self.docs.get_mut(index) else { return };
        let word_rect = doc.probe_rect(word_range.start);
        if !card.is_empty() || server.is_some() {
            let placeholder = card.is_empty();
            if placeholder {
                // Nothing in the code: a small card says the server is being asked.
                card.title = word.clone();
                card.kind = CardKind::Info;
            }
            let mut hover = Hover::new(word_range.clone(), card, explainable);
            hover.pinned = pinned;
            hover.word_rect = word_rect;
            hover.placeholder = placeholder;
            // A keyword's reference is complete: the server's answer only adds to it quietly.
            hover.loading = server.filter(|_| !is_keyword).map(|kind| (kind.label().to_string(), now));
            doc.hover = Some(hover);
        }

        let Some(kind) = server else { return };
        self.sync_doc(index);
        let client = match kind {
            ServerKind::CSharp => self.lsp.as_ref(),
            other => self.servers.get(&other).and_then(|s| s.client.as_ref()),
        };
        let (Some(client), Some(doc)) = (client, self.docs.get(index)) else { return };
        let path = doc.path.clone();
        let id = client.hover(&path, Self::lsp_position(doc, word_range.start));
        self.pending.insert((kind, id), Pending::Hover { kind, path, at: word_range.start, pinned });
    }

    /// A declaration of `name` elsewhere in the solution, from the code index.
    fn indexed_symbol_card(&self, name: &str, language: crate::core::syntax::Language) -> Option<DocCard> {
        let root = self.solution.as_ref()?.root.clone();
        let hit = self.index.search_symbols(&root, name, 40).into_iter().filter(|h| h.name == name).max_by_key(|h| (crate::core::syntax::Language::from_path(&h.path) == language, h.kind.is_type()))?;
        let source = std::fs::read_to_string(&hit.path).ok()?;
        let symbol = Symbol { name: hit.name.clone(), kind: hit.kind, container: hit.container.clone(), line: hit.line, column: hit.column, depth: 0 };
        Some(docs::symbol_card(&symbol, &source, hit.path.clone(), crate::core::syntax::Language::from_path(&hit.path)))
    }

    /// The server answered the hover request: merge its information into the card.
    pub(super) fn merge_server_hover(&mut self, kind: ServerKind, path: &Path, at: usize, pinned: bool, value: &Value) {
        let explainable = self.ai_config().is_some();
        let Some(index) = self.doc_index(path) else { return };
        let doc = &mut self.docs[index];
        let word = doc.buffer.word_range(at);
        let server = lsp::hover_markdown(value).and_then(|markdown| docs::card_from_server(&markdown, doc.language, kind.label()));
        // A server answer with a signature but no text (framework symbols when the docs are
        // not found by the server): the .NET reference completes it, with its Learn page.
        let server = server.map(|mut card| {
            if let (Some(index), Some(signature)) = (crate::core::dotnetdocs::index(), card.signature.clone()) {
                if let Some((text, link)) = index.for_signature(&signature.text) {
                    if card.body.is_empty() {
                        card.body = docs::parse_markdown(&text, doc.language);
                    }
                    card.link.get_or_insert(link);
                }
            }
            card
        });
        // clangd: its card made readable, with the standard library reference when it has no text.
        let server = server.map(|mut card| {
            if kind == ServerKind::Clangd {
                super::cppdocs::refine_server_card(doc, at, &mut card);
            }
            card
        });
        let Some(server) = server else {
            // Nothing more to say: stop the spinner, drop a card that only waited for it.
            if let Some(hover) = doc.hover.as_mut().filter(|h| h.word == word) {
                hover.loading = None;
                if hover.placeholder {
                    doc.hover = None;
                }
            }
            return;
        };
        let current = doc.hover.as_ref().filter(|h| h.word == word);
        // Closed meanwhile (the pointer or the caret left the word): a late answer stays unseen.
        if current.is_none() && (if pinned { !(word.start..=word.end).contains(&doc.sel.head) } else { !doc.hover_wanted(word.start) }) {
            return;
        }
        let merged = match current.map(|h| h.card.clone()) {
            // Keyword: keep the reference, add what the server says (the type behind `int`…).
            Some(mut card) if card.kind == CardKind::Keyword => {
                if card.signature.is_none() {
                    card.signature = server.signature;
                }
                card.source = format!("{} · {}", card.source, kind.label());
                card
            }
            Some(local) => {
                let mut card = server;
                if card.body.is_empty() {
                    card.body = local.body; // the doc comment found in the code
                }
                if card.kind == CardKind::Info {
                    card.kind = local.kind;
                }
                if card.title.is_empty() {
                    card.title = local.title;
                }
                if card.subtitle.is_empty() {
                    card.subtitle = local.subtitle;
                }
                card.location = local.location;
                card.diagnostics = local.diagnostics;
                card.ai = local.ai;
                card.ai_busy = local.ai_busy;
                card
            }
            None => {
                let mut card = server;
                card.diagnostics = doc.diagnostics.iter().filter(|d| d.range.start <= word.end && d.range.end >= word.start).map(|d| (d.severity, if d.code.is_empty() { d.message.clone() } else { format!("{} — {}", d.code, d.message) })).collect();
                card
            }
        };
        let previous = doc.hover.as_ref().filter(|h| h.word == word);
        let (anchor, word_rect) = (previous.and_then(|h| h.anchor), previous.and_then(|h| h.word_rect).or_else(|| doc.probe_rect(word.start)));
        let mut hover = Hover::new(word, merged, explainable);
        hover.anchor = anchor;
        hover.word_rect = word_rect;
        hover.pinned = pinned;
        doc.hover = Some(hover);
    }

    /// "Explain with AI" on the hover card.
    pub(super) fn explain_hover(&mut self, index: usize) {
        let Some(config) = self.ai_config() else {
            self.toast("Connect an AI provider in Settings > AI first.", None);
            return;
        };
        let Some(doc) = self.docs.get_mut(index) else { return };
        let Some(hover) = doc.hover.as_mut() else { return };
        hover.card.ai_busy = true;
        hover.card.ai = None;
        let word = doc.buffer.slice(hover.word.clone());
        let known = hover.card.plain_text();
        let line = doc.buffer.rope.char_to_line(hover.word.start.min(doc.buffer.rope.len_chars()));
        let first = line.saturating_sub(15);
        let last = (line + 15).min(doc.buffer.rope.len_lines());
        let context: String = (first..last).map(|l| doc.buffer.rope.line(l).to_string()).collect();
        let language = doc.language.label().to_string();
        let path = doc.path.clone();
        let start = hover.word.start;
        self.spawn(move |tx, _| {
            let result = config.explain(&word, &language, &context, &known);
            let _ = tx.send(Msg::HoverExplained { path, start, result });
        });
    }

    pub(super) fn on_hover_explained(&mut self, path: PathBuf, start: usize, result: Result<String, String>) {
        let Some(index) = self.doc_index(&path) else { return };
        if let Some(hover) = self.docs[index].hover.as_mut().filter(|h| h.word.start == start) {
            hover.card.ai_busy = false;
            hover.card.ai = Some(result);
        }
    }

    /// Ctrl+click / Go to definition. A keyword shows its documentation; a name goes to its
    /// declaration: the language server's answer when it runs, else what the code declares
    /// (this file, then the code index), so navigation works without any server.
    pub(super) fn go_to_definition(&mut self, index: usize, at: usize) {
        let Some(doc) = self.docs.get_mut(index) else { return };
        let word = doc.buffer.word_range(at);
        if word.is_empty() {
            return;
        }
        if doc.token_at(word.start) == Some(Token::Keyword) {
            self.hover_at(index, word.start, true);
            return;
        }
        let path = doc.path.clone();
        if let Some(kind) = self.server_kind(index).filter(|_| self.doc_server_usable(index)) {
            self.sync_doc(index);
            let client = match kind {
                ServerKind::CSharp => self.lsp.as_ref(),
                other => self.servers.get(&other).and_then(|s| s.client.as_ref()),
            };
            if let (Some(client), Some(doc)) = (client, self.docs.get(index)) {
                let id = client.definition(&path, Self::lsp_position(doc, word.start));
                self.pending.insert((kind, id), Pending::Definition { path, at: word.start });
                return;
            }
        }
        self.local_definition(&path, word.start);
    }

    /// The declaration of the word at `at`, found in the code without the language server.
    pub(super) fn local_definition(&mut self, path: &Path, at: usize) {
        let Some(index) = self.doc_index(path) else { return };
        let doc = &mut self.docs[index];
        let word_range = doc.buffer.word_range(at);
        let word = doc.buffer.slice(word_range.clone());
        let language = doc.language;
        let line = doc.buffer.rope.char_to_line(word_range.start.min(doc.buffer.rope.len_chars())) + 1;
        let column = word_range.start - doc.buffer.rope.line_to_char(line - 1);
        let symbols = doc.symbols();
        // Nearest declaration before the word in this file (locals shadow outer names), then
        // any one after it; the word itself, when it is the declaration, does not count.
        let here = |s: &&Symbol| s.name == word && !(s.line == line && s.column == column + 1); // 1-based columns
        let local = symbols.iter().filter(here).min_by_key(|s| if s.line <= line { line - s.line } else { usize::MAX / 2 + s.line }).cloned();
        if let Some(symbol) = local {
            self.open_at(path, symbol.line, symbol.column.saturating_sub(1), symbol.name.chars().count());
            return;
        }
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let hit = root.and_then(|root| {
            self.index.search_symbols(&root, &word, 40).into_iter().filter(|h| h.name == word && !(h.path == path && h.line == line)).max_by_key(|h| (crate::core::syntax::Language::from_path(&h.path) == language, h.kind.is_type()))
        });
        if let Some(hit) = hit {
            let length = hit.name.chars().count();
            self.open_at(&hit.path, hit.line, hit.column.saturating_sub(1), length);
        } else if docs::keyword_card(language, &word).is_some() || framework_card(&self.docs[index], word_range.clone(), &word).is_some() || super::cppdocs::entry_at(&self.docs[index], word_range.start).is_some() {
            // A built-in or framework type without its source: its documentation.
            self.hover_at(index, word_range.start, true);
        } else if symbols.iter().any(|s| s.name == word && s.line == line) {
            self.toast(crate::core::i18n::trf("This is the declaration of {0}.", &[&word]), None);
        } else {
            self.toast(crate::core::i18n::trf("No declaration of {0} found.", &[&word]), None);
        }
    }
}

/// The .NET reference card of `word` (a framework type, or a member after `Type.`).
fn framework_card(doc: &super::editor::Doc, word_range: std::ops::Range<usize>, word: &str) -> Option<DocCard> {
    let index = crate::core::dotnetdocs::index()?;
    if word_range.start > 0 && doc.buffer.char(word_range.start - 1) == Some('.') {
        let qualifier = doc.buffer.slice(doc.buffer.word_range(word_range.start - 1));
        if let Some(card) = index.member_card(&qualifier, word) {
            return Some(card);
        }
    }
    word.chars().next().filter(|c| c.is_uppercase())?;
    index.type_card(word)
}
