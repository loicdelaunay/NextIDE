//! Text buffer of an open document: a rope with undo/redo, plus the bookkeeping that
//! incremental parsing (tree-sitter edits) and the language server (UTF-16 positions) need.

use ropey::Rope;
use std::ops::Range;
use std::time::Instant;
use tree_sitter::{InputEdit, Point};

/// Caret and selection, as char indices into the rope. `anchor == head` means no selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(at: usize) -> Self {
        Self { anchor: at, head: at }
    }
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Debug, Clone)]
struct Edit {
    at: usize,
    removed: String,
    inserted: String,
}

#[derive(Debug, Clone)]
struct EditGroup {
    edits: Vec<Edit>,
    before: Selection,
    after: Selection,
    /// The other carets (multiple carets) before and after the step.
    extra_before: Vec<Selection>,
    extra_after: Vec<Selection>,
    /// Single-character typing merges into one undo step.
    typing: bool,
    time: Instant,
    /// The refactoring this step belongs to (0: none): undoing it undoes the others too.
    tag: u64,
}

pub struct Buffer {
    pub rope: Rope,
    /// Incremented by every change; used to invalidate caches and to version LSP syncs.
    pub version: u64,
    saved_version: u64,
    undo: Vec<EditGroup>,
    redo: Vec<EditGroup>,
    open_group: Option<EditGroup>,
    syntax_edits: Vec<InputEdit>,
    /// "\r\n" when the file used Windows line endings; restored on save (or set by
    /// `.editorconfig`).
    pub line_ending: &'static str,
}

impl Buffer {
    pub fn from_text(text: &str) -> Self {
        let line_ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let normalized = if line_ending == "\r\n" { text.replace("\r\n", "\n") } else { text.to_string() };
        Self {
            rope: Rope::from_str(&normalized),
            version: 0,
            saved_version: 0,
            undo: vec![],
            redo: vec![],
            open_group: None,
            syntax_edits: vec![],
            line_ending,
        }
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// The text as it is written to disk (original line endings).
    pub fn text_for_save(&self) -> String {
        let text = self.rope.to_string();
        if self.line_ending != "\n" { text.replace('\n', self.line_ending) } else { text }
    }

    pub fn is_modified(&self) -> bool {
        self.version != self.saved_version
    }

    /// Shown as modified: what the tab holds is not what the file holds.
    pub fn mark_unsaved(&mut self) {
        self.saved_version = u64::MAX;
    }

    pub fn mark_saved(&mut self) {
        self.saved_version = self.version;
        // A save is a natural undo boundary.
        if let Some(last) = self.undo.last_mut() {
            last.typing = false;
        }
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Text of a line without its line break.
    pub fn line(&self, line: usize) -> String {
        if line >= self.rope.len_lines() {
            return String::new();
        }
        let slice = self.rope.line(line);
        let mut text: String = slice.chars().collect();
        while text.ends_with(['\n', '\r']) {
            text.pop();
        }
        text
    }

    pub fn line_len(&self, line: usize) -> usize {
        if line >= self.rope.len_lines() {
            return 0;
        }
        let slice = self.rope.line(line);
        let mut len = slice.len_chars();
        while len > 0 && matches!(slice.char(len - 1), '\n' | '\r') {
            len -= 1;
        }
        len
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_char(line.min(self.rope.len_lines().saturating_sub(1)))
    }

    /// (line, column) of a char index, both 0-based, column in chars.
    pub fn line_col(&self, at: usize) -> (usize, usize) {
        let at = at.min(self.rope.len_chars());
        let line = self.rope.char_to_line(at);
        (line, at - self.rope.line_to_char(line))
    }

    pub fn char_at(&self, line: usize, column: usize) -> usize {
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.rope.line_to_char(line) + column.min(self.line_len(line))
    }

    pub fn slice(&self, range: Range<usize>) -> String {
        let end = range.end.min(self.rope.len_chars());
        self.rope.slice(range.start.min(end)..end).to_string()
    }

    pub fn char(&self, at: usize) -> Option<char> {
        (at < self.rope.len_chars()).then(|| self.rope.char(at))
    }

    // ------------------------------------------------------------ LSP positions

    /// (line, UTF-16 column) as the language server protocol counts them.
    pub fn to_lsp(&self, at: usize) -> (usize, usize) {
        let (line, column) = self.line_col(at);
        let start = self.rope.line_to_char(line);
        let utf16: usize = self.rope.slice(start..start + column).chars().map(char::len_utf16).sum();
        (line, utf16)
    }

    pub fn from_lsp(&self, line: usize, utf16: usize) -> usize {
        if line >= self.rope.len_lines() {
            return self.rope.len_chars();
        }
        let start = self.rope.line_to_char(line);
        let limit = self.line_len(line);
        let mut units = 0;
        let mut column = 0;
        for c in self.rope.line(line).chars().take(limit) {
            if units >= utf16 {
                break;
            }
            units += c.len_utf16();
            column += 1;
        }
        start + column
    }

    // ------------------------------------------------------------------ editing

    fn point(&self, at: usize) -> (usize, Point) {
        let byte = self.rope.char_to_byte(at);
        let row = self.rope.byte_to_line(byte);
        (byte, Point { row, column: byte - self.rope.line_to_byte(row) })
    }

    fn apply(&mut self, at: usize, remove: usize, insert: &str) -> Edit {
        let at = at.min(self.rope.len_chars());
        let end = (at + remove).min(self.rope.len_chars());
        let (start_byte, start_position) = self.point(at);
        let (old_end_byte, old_end_position) = self.point(end);
        let removed = self.rope.slice(at..end).to_string();
        if end > at {
            self.rope.remove(at..end);
        }
        if !insert.is_empty() {
            self.rope.insert(at, insert);
        }
        let (new_end_byte, new_end_position) = self.point(at + insert.chars().count());
        self.syntax_edits.push(InputEdit { start_byte, old_end_byte, new_end_byte, start_position, old_end_position, new_end_position });
        self.version += 1;
        Edit { at, removed, inserted: insert.to_string() }
    }

    /// Starts an undo step. Every `replace` until `commit` belongs to it.
    pub fn begin(&mut self, before: Selection) {
        self.begin_multi(before, &[]);
    }

    /// Starts an undo step made with several carets (`extra`: the carets other than `before`).
    pub fn begin_multi(&mut self, before: Selection, extra: &[Selection]) {
        if self.open_group.is_none() {
            self.open_group = Some(EditGroup { edits: vec![], before, after: before, extra_before: extra.to_vec(), extra_after: vec![], typing: false, time: Instant::now(), tag: 0 });
        }
    }

    /// How many edits the open undo step holds (to read the ones a command adds next).
    pub fn open_edit_count(&self) -> usize {
        self.open_group.as_ref().map(|g| g.edits.len()).unwrap_or(0)
    }

    /// The edits of the open step from index `from`, in order: (char index, chars removed,
    /// chars inserted).
    pub fn open_edits_since(&self, from: usize) -> Vec<(usize, usize, usize)> {
        let Some(group) = &self.open_group else { return vec![] };
        group.edits.iter().skip(from).map(|e| (e.at, e.removed.chars().count(), e.inserted.chars().count())).collect()
    }

    /// Replaces `range` (char indices) with `text` inside the current undo step.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let text = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.to_string() };
        if range.is_empty() && text.is_empty() {
            return;
        }
        let implicit = self.open_group.is_none();
        if implicit {
            self.begin(Selection::caret(range.start));
        }
        let edit = self.apply(range.start, range.end - range.start, &text);
        if let Some(group) = &mut self.open_group {
            group.edits.push(edit);
        }
        if implicit {
            self.commit(Selection::caret(range.start + text.chars().count()), false);
        }
    }

    /// Ends the undo step. `typing` lets consecutive keystrokes merge into one step.
    pub fn commit(&mut self, after: Selection, typing: bool) {
        self.commit_multi(after, &[], typing);
    }

    /// Ends an undo step made with several carets (`extra`: the carets other than `after`).
    pub fn commit_multi(&mut self, after: Selection, extra: &[Selection], typing: bool) {
        let Some(mut group) = self.open_group.take() else { return };
        if group.edits.is_empty() {
            return;
        }
        group.after = after;
        group.extra_after = extra.to_vec();
        group.typing = typing;
        self.redo.clear();
        if typing {
            if let Some(last) = self.undo.last_mut() {
                let contiguous = last.typing && last.after == group.before && last.extra_after == group.extra_before && last.time.elapsed().as_millis() < 1200;
                let breaks_word = group.edits.iter().any(|e| e.inserted.contains(['\n', ' ']));
                if contiguous && !breaks_word {
                    last.edits.append(&mut group.edits);
                    last.after = after;
                    last.extra_after = group.extra_after;
                    last.time = Instant::now();
                    return;
                }
            }
        }
        self.undo.push(group);
        if self.undo.len() > 2000 {
            self.undo.remove(0);
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Marks the last undo step as part of the refactoring `tag`.
    pub fn tag_last(&mut self, tag: u64) {
        if let Some(group) = self.undo.last_mut() {
            group.tag = tag;
        }
    }

    /// The refactoring of the step Undo would undo (0: none).
    pub fn undo_tag(&self) -> u64 {
        self.undo.last().map_or(0, |g| g.tag)
    }

    /// The refactoring of the step Redo would redo (0: none).
    pub fn redo_tag(&self) -> u64 {
        self.redo.last().map_or(0, |g| g.tag)
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> Option<Selection> {
        self.undo_multi().map(|(selection, _)| selection)
    }

    pub fn redo(&mut self) -> Option<Selection> {
        self.redo_multi().map(|(selection, _)| selection)
    }

    /// Undoes the last step; returns the carets it started with (primary, others).
    pub fn undo_multi(&mut self) -> Option<(Selection, Vec<Selection>)> {
        let group = self.undo.pop()?;
        for edit in group.edits.iter().rev() {
            self.apply(edit.at, edit.inserted.chars().count(), &edit.removed);
        }
        let carets = (group.before, group.extra_before.clone());
        self.redo.push(group);
        Some(carets)
    }

    /// Redoes the last undone step; returns the carets it ended with (primary, others).
    pub fn redo_multi(&mut self) -> Option<(Selection, Vec<Selection>)> {
        let group = self.redo.pop()?;
        for edit in &group.edits {
            self.apply(edit.at, edit.removed.chars().count(), &edit.inserted);
        }
        let carets = (group.after, group.extra_after.clone());
        self.undo.push(group);
        Some(carets)
    }

    /// Edits since the last call, in order, for `Syntax::edit`.
    pub fn take_syntax_edits(&mut self) -> Vec<InputEdit> {
        std::mem::take(&mut self.syntax_edits)
    }

    /// Replaces the whole content (external change, rename) as one undoable step.
    pub fn set_text(&mut self, text: &str, selection: Selection) {
        let normalized = text.replace("\r\n", "\n");
        if normalized == self.text() {
            return;
        }
        self.begin(selection);
        let len = self.rope.len_chars();
        self.replace(0..len, &normalized);
        let caret = selection.head.min(self.rope.len_chars());
        self.commit(Selection::caret(caret), false);
    }

    // ---------------------------------------------------------------- word math

    pub fn is_word_char(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    /// The identifier around `at` (used for double-click, completion prefix, hover).
    pub fn word_range(&self, at: usize) -> Range<usize> {
        let len = self.rope.len_chars();
        let at = at.min(len);
        let mut start = at;
        while start > 0 && Self::is_word_char(self.rope.char(start - 1)) {
            start -= 1;
        }
        let mut end = at;
        while end < len && Self::is_word_char(self.rope.char(end)) {
            end += 1;
        }
        start..end
    }

    pub fn word_left(&self, at: usize) -> usize {
        let mut at = at.min(self.rope.len_chars());
        while at > 0 && self.rope.char(at - 1).is_whitespace() && self.rope.char(at - 1) != '\n' {
            at -= 1;
        }
        if at > 0 && self.rope.char(at - 1) == '\n' {
            return at - 1;
        }
        if at > 0 && Self::is_word_char(self.rope.char(at - 1)) {
            while at > 0 && Self::is_word_char(self.rope.char(at - 1)) {
                at -= 1;
            }
        } else if at > 0 {
            at -= 1;
        }
        at
    }

    pub fn word_right(&self, at: usize) -> usize {
        let len = self.rope.len_chars();
        let mut at = at.min(len);
        if at < len && self.rope.char(at) == '\n' {
            return at + 1;
        }
        if at < len && Self::is_word_char(self.rope.char(at)) {
            while at < len && Self::is_word_char(self.rope.char(at)) {
                at += 1;
            }
        } else if at < len {
            at += 1;
        }
        while at < len && self.rope.char(at).is_whitespace() && self.rope.char(at) != '\n' {
            at += 1;
        }
        at
    }

    /// Leading whitespace of a line (for auto-indent).
    pub fn indent_of(&self, line: usize) -> String {
        self.line(line).chars().take_while(|c| *c == ' ' || *c == '\t').collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_columns_and_slices() {
        let buffer = Buffer::from_text("alpha\r\nbêta\r\n\r\nlast");
        assert_eq!(buffer.line_ending, "\r\n");
        assert_eq!(buffer.line_count(), 4);
        assert_eq!((buffer.line(1), buffer.line_len(1), buffer.line_len(2)), ("bêta".to_string(), 4, 0));
        assert_eq!(buffer.line_col(8), (1, 2));
        assert_eq!(buffer.char_at(1, 99), 10); // clamped to the end of the line
        assert_eq!(buffer.slice(6..10), "bêta");
        assert_eq!(buffer.text_for_save(), "alpha\r\nbêta\r\n\r\nlast");
    }

    #[test]
    fn lsp_positions_count_utf16_units() {
        let buffer = Buffer::from_text("let s = \"😀é\"; x");
        let at_x = buffer.text().chars().position(|c| c == 'x').unwrap();
        // The emoji is one char but two UTF-16 units.
        assert_eq!(buffer.to_lsp(at_x), (0, at_x + 1));
        assert_eq!(buffer.from_lsp(0, at_x + 1), at_x);
        assert_eq!(buffer.from_lsp(5, 0), buffer.len_chars());
    }

    #[test]
    fn typing_merges_into_one_undo_step_per_word() {
        let mut buffer = Buffer::from_text("");
        let mut caret = 0;
        for c in "hello world".chars() {
            buffer.begin(Selection::caret(caret));
            buffer.replace(caret..caret, &c.to_string());
            caret += 1;
            buffer.commit(Selection::caret(caret), true);
        }
        assert_eq!(buffer.text(), "hello world");
        assert!(buffer.is_modified());

        // A space starts a new step: "hello" and " world" are undone separately.
        assert_eq!(buffer.undo(), Some(Selection::caret(5)));
        assert_eq!(buffer.text(), "hello");
        buffer.undo();
        assert_eq!(buffer.text(), "");
        assert!(!buffer.can_undo());

        assert_eq!(buffer.redo(), Some(Selection::caret(5)));
        assert_eq!(buffer.text(), "hello");
        buffer.redo();
        assert_eq!(buffer.text(), "hello world");
        assert!(!buffer.can_redo());
    }

    #[test]
    fn multi_edit_steps_undo_atomically_and_new_edits_clear_redo() {
        let mut buffer = Buffer::from_text("one\ntwo\nthree");
        // Comment out three lines as a single step (edits applied bottom-up).
        buffer.begin(Selection { anchor: 0, head: 13 });
        for line in (0..3).rev() {
            let start = buffer.line_start(line);
            buffer.replace(start..start, "// ");
        }
        buffer.commit(Selection { anchor: 0, head: 22 }, false);
        assert_eq!(buffer.text(), "// one\n// two\n// three");

        assert_eq!(buffer.undo(), Some(Selection { anchor: 0, head: 13 }));
        assert_eq!(buffer.text(), "one\ntwo\nthree");
        buffer.replace(0..3, "ONE");
        assert!(!buffer.can_redo());
        assert_eq!(buffer.text(), "ONE\ntwo\nthree");
    }

    #[test]
    fn multi_caret_steps_restore_every_caret() {
        let mut buffer = Buffer::from_text("a\nb");
        let (first, second) = (Selection::caret(1), Selection::caret(3));
        buffer.begin_multi(second, &[first]);
        buffer.replace(3..3, "!");
        assert_eq!(buffer.open_edits_since(0), vec![(3, 0, 1)]);
        buffer.replace(1..1, "!");
        assert_eq!(buffer.open_edit_count(), 2);
        buffer.commit_multi(Selection::caret(5), &[Selection::caret(2)], true);
        assert_eq!(buffer.text(), "a!\nb!");
        assert_eq!(buffer.undo_multi(), Some((second, vec![first])));
        assert_eq!(buffer.text(), "a\nb");
        assert_eq!(buffer.redo_multi(), Some((Selection::caret(5), vec![Selection::caret(2)])));
    }

    #[test]
    fn saved_state_tracks_modifications() {
        let mut buffer = Buffer::from_text("a");
        assert!(!buffer.is_modified());
        buffer.replace(1..1, "b");
        assert!(buffer.is_modified());
        buffer.mark_saved();
        assert!(!buffer.is_modified());
        buffer.undo();
        assert!(buffer.is_modified());
    }

    #[test]
    fn word_navigation() {
        let buffer = Buffer::from_text("var user_name = GetUser(id);");
        assert_eq!(buffer.word_range(6), 4..13);
        assert_eq!(buffer.slice(buffer.word_range(17)), "GetUser");
        assert_eq!(buffer.word_right(0), 4);
        assert_eq!(buffer.word_right(4), 14);
        assert_eq!(buffer.word_left(13), 4);
        assert_eq!(buffer.word_left(4), 0);
        assert_eq!(Buffer::from_text("    indented();").indent_of(0), "    ");
    }

    #[test]
    fn edits_are_recorded_for_incremental_parsing() {
        let mut buffer = Buffer::from_text("class A { }\n");
        buffer.replace(10..10, "int x;\n");
        let edits = buffer.take_syntax_edits();
        assert_eq!(edits.len(), 1);
        assert_eq!((edits[0].start_byte, edits[0].old_end_byte, edits[0].new_end_byte), (10, 10, 17));
        assert_eq!(edits[0].new_end_position, Point { row: 1, column: 0 });
        assert!(buffer.take_syntax_edits().is_empty());
    }
}
