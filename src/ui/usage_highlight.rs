//! Highlight usages of the symbol at the caret, as in Rider: once the caret rests, every
//! occurrence in the file gets a subtle background, from the language server
//! (`textDocument/documentHighlight`, writes in another tint than reads) or else from the
//! syntax tree (`core::occurrences`). They are marked in the minimap too, hidden as soon as
//! the text changes or the caret leaves them, and can be turned off (Settings > Editor).

use super::app::{App, Pending};
use crate::core::buffer::Buffer;
use serde_json::{Value, json};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Settings > Editor.
pub static HIGHLIGHT_USAGES: AtomicBool = AtomicBool::new(true);

/// How long the caret must rest before the usages are looked for (seconds).
const PAUSE: f64 = 0.3;

/// The usages found for a place, in a version of the text.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageMarks {
    pub version: u64,
    /// Char ranges in order, and whether each is a write.
    pub ranges: Vec<(Range<usize>, bool)>,
    /// Their lines (for the minimap).
    pub lines: Vec<(usize, bool)>,
}

impl UsageMarks {
    pub fn new(buffer: &Buffer, mut ranges: Vec<(Range<usize>, bool)>) -> Self {
        ranges.sort_by_key(|(r, _)| r.start);
        ranges.dedup_by(|a, b| a.0 == b.0);
        let lines = ranges.iter().map(|(r, write)| (buffer.line_col(r.start).0, *write)).collect();
        Self { version: buffer.version, ranges, lines }
    }

    /// Shown while the text is the one they were found in and the caret stands on one.
    pub fn visible_for(&self, version: u64, caret: usize) -> bool {
        HIGHLIGHT_USAGES.load(Ordering::Relaxed) && self.version == version && self.ranges.iter().any(|(r, _)| r.start <= caret && caret <= r.end)
    }
}

/// The caret being watched: document, position, version, since when.
#[derive(Default)]
pub struct HighlightState {
    last: Option<(PathBuf, usize, u64, f64)>,
}

impl App {
    /// Looks for the usages once the caret of the active document rests (once a frame).
    pub(super) fn pump_usage_highlights(&mut self, now: f64) {
        if !HIGHLIGHT_USAGES.load(Ordering::Relaxed) {
            return;
        }
        let index = self.active;
        let Some(doc) = self.docs.get(index).filter(|d| d.media.is_none() && d.sel.is_empty()) else { return };
        let (caret, version) = (doc.sel.head, doc.buffer.version);
        let moved = self.usage_highlight.last.as_ref().is_none_or(|(p, c, v, _)| *p != doc.path || *c != caret || *v != version);
        if moved {
            self.usage_highlight.last = Some((doc.path.clone(), caret, version, now));
            self.ctx.request_repaint_after_secs(PAUSE as f32 + 0.05);
            return;
        }
        let since = self.usage_highlight.last.as_ref().map(|l| l.3).unwrap_or(now);
        if now - since < PAUSE {
            self.ctx.request_repaint_after_secs((PAUSE - (now - since)) as f32 + 0.02);
            return;
        }
        let word = doc.buffer.word_range(caret);
        if word.is_empty() || doc.usage_marks.as_ref().is_some_and(|m| m.visible_for(version, caret)) || doc.usage_requested == Some((version, word.start)) {
            return;
        }
        self.docs[index].usage_requested = Some((version, word.start));
        // The language server when it is there (it knows what the name refers to).
        if let Some(kind) = self.server_kind(index).filter(|_| self.doc_server_usable(index)) {
            self.sync_doc(index);
            if let (Some(client), Some(doc)) = (self.client(kind), self.docs.get(index)) {
                let (line, character) = doc.buffer.to_lsp(word.start);
                let id = client.request("textDocument/documentHighlight", json!({ "textDocument": { "uri": crate::core::lsp::path_to_uri(&doc.path) }, "position": { "line": line, "character": character } }));
                self.pending.insert((kind, id), Pending::DocumentHighlight { path: doc.path.clone(), version, at: word.start });
                return;
            }
        }
        self.local_usage_highlights(index, word.start);
    }

    /// The occurrences of the identifier from the syntax tree.
    fn local_usage_highlights(&mut self, index: usize, at: usize) {
        let Some(doc) = self.docs.get_mut(index) else { return };
        let (tree, buffer) = doc.syntax_tree();
        let ranges = match tree {
            Some(tree) => crate::core::occurrences::identifier_occurrences(&buffer.rope, tree, at),
            None => Vec::new(),
        };
        let marks = UsageMarks::new(buffer, ranges.into_iter().map(|r| (r, false)).collect());
        doc.usage_marks = Some(marks);
    }

    /// The server's answer to `textDocument/documentHighlight`; nothing from it (a name it
    /// does not resolve yet) falls back to the syntax tree.
    pub(super) fn apply_document_highlights(&mut self, path: &Path, version: u64, at: usize, value: &Value) {
        let Some(index) = self.doc_index(path) else { return };
        let doc = &mut self.docs[index];
        if doc.buffer.version != version {
            return;
        }
        let position = |p: &Value| -> Option<usize> { Some(doc.buffer.from_lsp(p.get("line")?.as_u64()? as usize, p.get("character")?.as_u64()? as usize)) };
        let ranges: Vec<(Range<usize>, bool)> = value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let range = item.get("range")?;
                        let (start, end) = (position(range.get("start")?)?, position(range.get("end")?)?);
                        (end > start).then(|| (start..end, item.get("kind").and_then(Value::as_u64) == Some(3)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if ranges.is_empty() {
            self.local_usage_highlights(index, at);
        } else {
            let marks = UsageMarks::new(&doc.buffer, ranges);
            doc.usage_marks = Some(marks);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_show_only_on_their_text_with_the_caret_on_one() {
        let buffer = Buffer::from_text("int a = 1;\na = a + 2;\n");
        let marks = UsageMarks::new(&buffer, vec![(15..16, false), (4..5, true), (11..12, true), (4..5, true)]);
        assert_eq!(marks.ranges, vec![(4..5, true), (11..12, true), (15..16, false)], "sorted, without duplicates");
        assert_eq!(marks.lines, vec![(0, true), (1, true), (1, false)]);
        assert!(marks.visible_for(buffer.version, 5), "the caret right after a usage");
        assert!(!marks.visible_for(buffer.version, 8), "elsewhere");
        assert!(!marks.visible_for(buffer.version + 1, 4), "the text changed");
    }
}
