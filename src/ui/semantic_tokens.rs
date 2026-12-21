//! Semantic colouring in the editor: the semantic tokens of the files on screen are asked
//! from their language server once typing pauses, for each version of the text, and laid over
//! the syntax colours (`core::semantic`); the previous ones, moved with the edits, stay shown
//! meanwhile. Settings > Editor turns it off.

use super::app::{App, Pending};
use crate::core::semantic::{self, Styled};
use crate::core::toolchain::ServerKind;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Settings > Editor.
pub static SEMANTIC_COLORING: AtomicBool = AtomicBool::new(true);

/// How long typing must pause before the tokens are asked again (seconds), and how long an
/// unanswered request waits before it is sent again.
const PAUSE: f64 = 0.35;
const RETRY: f64 = 4.0;

#[derive(Default)]
pub struct SemanticState {
    /// Whether each server was ready last frame (tokens asked while it loaded the projects
    /// are asked again once it is).
    ready: HashMap<ServerKind, bool>,
}

impl App {
    /// Asks for the semantic tokens of the files on screen (once a frame).
    pub(super) fn pump_semantic_tokens(&mut self, now: f64) {
        if !SEMANTIC_COLORING.load(Ordering::Relaxed) {
            return;
        }
        // A server that just finished loading: its answers may have been incomplete.
        let kinds: Vec<ServerKind> = self.all_clients().into_iter().map(|(k, _)| k).collect();
        for kind in kinds {
            let ready = self.server_ready(kind);
            if ready && self.semantic.ready.get(&kind) != Some(&true) {
                for doc in self.docs.iter_mut().filter(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)) {
                    doc.semantic_version = None;
                    doc.semantic_requested = None;
                }
            }
            self.semantic.ready.insert(kind, ready);
        }
        let shown: Vec<PathBuf> = self.editors.groups.iter().filter_map(|g| g.active.clone()).collect();
        for path in shown {
            let Some(index) = self.doc_index(&path) else { continue };
            let doc = &self.docs[index];
            let version = doc.buffer.version;
            if doc.media.is_some() || doc.semantic_version == Some(version) || doc.semantic_requested.is_some_and(|(v, at)| v == version && now - at < RETRY) {
                continue;
            }
            if now - doc.last_edit_time < PAUSE {
                self.ctx.request_repaint_after_secs(PAUSE as f32);
                continue;
            }
            let Some(kind) = self.server_kind(index).filter(|_| self.doc_server_usable(index)) else { continue };
            let Some(legend) = self.client(kind).and_then(|c| c.semantic_legend()) else { continue };
            self.sync_doc(index);
            let (Some(client), Some(doc)) = (self.client(kind), self.docs.get(index)) else { continue };
            let document = json!({ "uri": crate::core::lsp::path_to_uri(&doc.path) });
            let id = if legend.full {
                client.request("textDocument/semanticTokens/full", json!({ "textDocument": document }))
            } else {
                let (line, character) = doc.buffer.to_lsp(doc.buffer.len_chars());
                client.request("textDocument/semanticTokens/range", json!({ "textDocument": document, "range": { "start": { "line": 0, "character": 0 }, "end": { "line": line, "character": character } } }))
            };
            self.pending.insert((kind, id), Pending::SemanticTokens { path: doc.path.clone(), version });
            self.docs[index].semantic_requested = Some((version, now));
        }
    }

    /// The server's tokens for a version of a document: decoded and placed in the text on a
    /// thread of their own (hundreds of thousands in a very large file).
    pub(super) fn apply_semantic_tokens(&mut self, path: PathBuf, version: u64, value: Value) {
        let Some(index) = self.doc_index(&path) else { return };
        let Some(legend) = self.server_kind(index).and_then(|k| self.client(k)).and_then(|c| c.semantic_legend()) else { return };
        // An answer for an older text, or no answer (projects still loading): asked again.
        if self.docs[index].buffer.version != version || value.get("data").is_none() {
            return;
        }
        let rope = self.docs[index].buffer.rope.clone(); // shares the text
        self.spawn(move |tx, _| {
            let spans = semantic::place(&semantic::decode(&semantic::data_of(&value), &legend), &rope);
            super::tech::send(tx, move |app| app.show_semantic_tokens(&path, version, spans));
        });
    }

    /// The tokens placed: shown when the text did not change meanwhile (else asked again).
    fn show_semantic_tokens(&mut self, path: &Path, version: u64, spans: Vec<Styled>) {
        let Some(index) = self.doc_index(path) else { return };
        let doc = &mut self.docs[index];
        if doc.buffer.version != version {
            return;
        }
        doc.semantic_tokens = Arc::new(spans);
        doc.semantic_version = Some(version);
        doc.semantic_generation += 1;
    }
}
