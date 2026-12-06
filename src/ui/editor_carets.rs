//! Multiple carets in the editor, as in VS Code and Rider: every edit and caret move applies
//! to each caret in one undo step (`each_caret`, `each_line_block`); carets are added with
//! Alt+click, above / below the others, on the next occurrence of the selection or on all of
//! them, or as a column (box) selection. The primary caret (`Doc::sel`) is the one popups,
//! hover and sessions follow; the others are `Doc::extra`. The model is `core::carets`.

use super::editor::Doc;
use crate::core::buffer::Selection;
use crate::core::carets::{self, Tracker};

/// How the carets of a block of lines move when a line command (comment, duplicate…) runs
/// once for the whole block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BlockFollow {
    /// Through the edits made (comment toggle, indentation).
    Edits,
    /// By as much as the block's selection moved (duplicate, move lines).
    Selection,
    /// Onto the block's new caret (delete line).
    Collapse,
}

/// Occurrences looked at, at most (select all occurrences).
const OCCURRENCE_LIMIT: usize = 10_000;

impl Doc {
    /// How many carets the editor has.
    pub fn caret_count(&self) -> usize {
        1 + self.extra.len()
    }

    /// Every caret sorted by place, and the index of the primary one.
    pub fn all_carets(&self) -> (Vec<Selection>, usize) {
        let primary = self.extra.partition_point(|s| s.range().start < self.sel.range().start);
        let mut list = self.extra.clone();
        list.insert(primary, self.sel);
        (list, primary)
    }

    /// The other carets are those of the current place and text.
    pub(super) fn carets_valid(&mut self) {
        self.carets_key = (self.sel, self.buffer.version);
    }

    /// Drops the other carets when the primary one moved or the text changed without them
    /// (a click, a jump, a single-caret command).
    pub fn sync_carets(&mut self) {
        if !self.extra.is_empty() && self.carets_key != (self.sel, self.buffer.version) {
            self.extra.clear();
            self.extra_columns.clear();
        }
    }

    /// Back to the primary caret alone (Escape).
    pub fn collapse_carets(&mut self) {
        self.extra.clear();
        self.extra_columns.clear();
        self.box_corners = None;
        self.reveal = true;
    }

    /// Sets the carets (sorted and merged); `primary` indexes `list`.
    pub fn set_carets(&mut self, list: Vec<Selection>, primary: usize) {
        self.set_carets_with_columns(list, primary, Vec::new());
    }

    fn set_carets_with_columns(&mut self, list: Vec<Selection>, primary: usize, columns: Vec<Option<usize>>) {
        if list.is_empty() {
            return;
        }
        let length = list.len();
        let (merged, primary) = carets::normalize(&list, primary.min(list.len() - 1));
        // The columns survive when nothing merged or moved.
        let columns = if merged.len() == length && merged == list && columns.len() == length { columns } else { vec![None; merged.len()] };
        self.sel = merged[primary];
        self.desired_column = columns[primary];
        self.extra = merged.iter().enumerate().filter(|(i, _)| *i != primary).map(|(_, s)| *s).collect();
        self.extra_columns = columns.iter().enumerate().filter(|(i, _)| *i != primary).map(|(_, c)| *c).collect();
        self.carets_valid();
    }

    /// The carets an undo step restores.
    pub(super) fn restore_carets(&mut self, primary: Selection, extra: Vec<Selection>) {
        let len = self.buffer.len_chars();
        let clamp = |s: Selection| Selection { anchor: s.anchor.min(len), head: s.head.min(len) };
        self.sel = clamp(primary);
        self.extra = extra.into_iter().map(clamp).collect();
        self.extra_columns = vec![None; self.extra.len()];
        if !self.extra.is_empty() {
            let (list, primary) = self.all_carets();
            self.set_carets(list, primary);
        }
        self.carets_valid();
    }

    fn all_columns(&self, primary: usize, count: usize) -> Vec<Option<usize>> {
        let mut columns: Vec<Option<usize>> = if self.extra_columns.len() + 1 == count { self.extra_columns.clone() } else { vec![None; count - 1] };
        columns.insert(primary, self.desired_column);
        columns
    }

    /// Runs `f` for every caret, from the last to the first, with `sel` set to that caret;
    /// the edits made for one move the others, and everything is one undo step (`typing`
    /// lets keystrokes merge as with one caret).
    pub fn each_caret(&mut self, typing: bool, mut f: impl FnMut(&mut Doc)) {
        self.sync_carets();
        if self.extra.is_empty() {
            f(self);
            self.carets_valid();
            return;
        }
        let (list, primary) = self.all_carets();
        let mut columns = self.all_columns(primary, list.len());
        self.buffer.begin_multi(self.sel, &self.extra);
        self.multi_edit = true;
        let mut tracker = Tracker::new(list);
        for index in (0..tracker.len()).rev() {
            self.sel = tracker.get(index);
            self.desired_column = columns[index];
            let mark = self.buffer.open_edit_count();
            f(self);
            columns[index] = self.desired_column;
            let edits = self.buffer.open_edits_since(mark);
            tracker.done(index, self.sel, &edits);
        }
        self.multi_edit = false;
        self.finish_multi(tracker.finish(), primary, columns, typing);
    }

    fn finish_multi(&mut self, after: Vec<Selection>, primary: usize, columns: Vec<Option<usize>>, typing: bool) {
        let len = self.buffer.len_chars();
        let after: Vec<Selection> = after.into_iter().map(|s| Selection { anchor: s.anchor.min(len), head: s.head.min(len) }).collect();
        self.set_carets_with_columns(after, primary, columns);
        self.buffer.commit_multi(self.sel, &self.extra, typing);
        self.box_corners = None;
        self.carets_valid();
        self.reveal = true;
    }

    /// Runs a line command (`f`, which reads `sel`) once per block of lines holding carets,
    /// from the last block to the first, as one undo step; the carets of each block follow.
    pub fn each_line_block(&mut self, follow: BlockFollow, mut f: impl FnMut(&mut Doc)) {
        self.sync_carets();
        if self.extra.is_empty() {
            f(self);
            self.carets_valid();
            return;
        }
        let (list, primary) = self.all_carets();
        // Carets whose lines overlap or touch share a block.
        let mut blocks: Vec<(usize, usize, std::ops::Range<usize>)> = Vec::new();
        for (index, selection) in list.iter().enumerate() {
            let (first, last) = self.lines_of(*selection);
            match blocks.last_mut() {
                Some(block) if first <= block.1 + 1 => {
                    block.1 = block.1.max(last);
                    block.2.end = index + 1;
                }
                _ => blocks.push((first, last, index..index + 1)),
            }
        }
        let columns = vec![None; list.len()];
        self.buffer.begin_multi(self.sel, &self.extra);
        self.multi_edit = true;
        let mut tracker = Tracker::new(list);
        for (_, _, members) in blocks.into_iter().rev() {
            let (first, last) = (tracker.get(members.start), tracker.get(members.end - 1));
            let span = Selection { anchor: first.range().start, head: last.range().end };
            self.sel = if members.len() == 1 { first } else { span };
            let before = self.sel;
            let mark = self.buffer.open_edit_count();
            f(self);
            let edits = self.buffer.open_edits_since(mark);
            let delta = self.sel.head as isize - before.head as isize;
            let moved: Vec<Selection> = members
                .clone()
                .map(|i| match follow {
                    BlockFollow::Edits => carets::map_selection(tracker.get(i), &edits),
                    BlockFollow::Selection => {
                        let s = tracker.get(i);
                        let shift = |p: usize| (p as isize + delta).max(0) as usize;
                        Selection { anchor: shift(s.anchor), head: shift(s.head) }
                    }
                    BlockFollow::Collapse => self.sel,
                })
                .collect();
            let mut indices = members.clone().rev();
            if let Some(top) = indices.next() {
                tracker.done(top, moved[top - members.start], &edits);
            }
            for i in indices {
                tracker.done(i, moved[i - members.start], &[]);
            }
        }
        self.multi_edit = false;
        self.finish_multi(tracker.finish(), primary, columns, false);
    }

    /// The lines a selection covers (one ending at a line start does not take that line).
    fn lines_of(&self, selection: Selection) -> (usize, usize) {
        let range = selection.range();
        let first = self.buffer.line_col(range.start).0;
        let (mut last, column) = self.buffer.line_col(range.end);
        if last > first && column == 0 {
            last -= 1;
        }
        (first, last)
    }

    fn push_caret_history(&mut self) {
        let before = (self.sel, self.extra.clone());
        self.caret_history.push((before, (Selection::default(), u64::MAX)));
        if self.caret_history.len() > 200 {
            self.caret_history.remove(0);
        }
    }

    /// Marks the state reached after the last `push_caret_history`.
    fn seal_caret_history(&mut self) {
        let key = (self.sel, self.buffer.version);
        if let Some(last) = self.caret_history.last_mut() {
            last.1 = key;
        }
    }

    /// Adds a caret, which becomes the primary one (the view follows it).
    fn add_caret(&mut self, caret: Selection) {
        self.sync_carets();
        self.push_caret_history();
        let (mut list, _) = self.all_carets();
        list.push(caret);
        let primary = list.len() - 1;
        self.set_carets(list, primary);
        self.seal_caret_history();
        self.reveal = true;
    }

    /// Alt+click: a caret there, or the one there removed (never the last one).
    pub fn toggle_caret_at(&mut self, at: usize) {
        self.sync_carets();
        let (list, primary) = self.all_carets();
        if let Some(index) = list.iter().position(|s| if s.is_empty() { s.head == at } else { s.range().contains(&at) }) {
            if list.len() > 1 {
                self.push_caret_history();
                let mut list = list;
                list.remove(index);
                let primary = if index == primary { list.len() - 1 } else if index < primary { primary - 1 } else { primary };
                self.set_carets(list, primary);
                self.seal_caret_history();
            }
            return;
        }
        self.add_caret(Selection::caret(at));
    }

    /// Ctrl+Alt+Up / Down: a caret on the line above the topmost caret (below the lowest),
    /// at the same column.
    pub fn add_caret_vertical(&mut self, down: bool) {
        self.sync_carets();
        let (list, _) = self.all_carets();
        let from = if down { *list.last().expect("one caret at least") } else { list[0] };
        let saved = (self.sel, self.desired_column);
        self.sel = Selection::caret(from.head);
        self.desired_column = if from.head == saved.0.head { saved.1 } else { None };
        self.move_vertical(if down { 1 } else { -1 }, false);
        let target = self.sel;
        let column = self.desired_column;
        self.sel = saved.0;
        self.desired_column = saved.1;
        if target.head != from.head {
            self.add_caret(target);
            self.desired_column = column;
        }
    }

    /// The word around the primary caret, as a selection (the start of "add next occurrence").
    fn select_word_at_caret(&mut self) -> bool {
        let word = self.buffer.word_range(self.sel.head);
        if word.is_empty() {
            return false;
        }
        self.sel = Selection { anchor: word.start, head: word.end };
        self.carets_valid();
        self.occurrence_word = Some((true, self.carets_key));
        self.reveal = true;
        true
    }

    /// What "add next occurrence" looks for: the primary selection's text, whole word or not.
    fn occurrence_needle(&self) -> Option<(String, bool)> {
        if self.sel.is_empty() {
            return None;
        }
        let whole = self.occurrence_word.filter(|(_, key)| *key == self.carets_key).map(|(w, _)| w).unwrap_or(false);
        Some((self.buffer.slice(self.sel.range()), whole))
    }

    /// Ctrl+D (VS Code), Alt+J (Rider), Shift+Alt+. (Visual Studio): the word at the caret,
    /// then a caret on each next occurrence of the selection.
    pub fn add_next_occurrence(&mut self) {
        self.sync_carets();
        if self.sel.is_empty() && self.extra.is_empty() {
            self.select_word_at_caret();
            return;
        }
        let Some((needle, whole)) = self.occurrence_needle() else { return };
        let all = carets::occurrences(&self.buffer, &needle, whole, OCCURRENCE_LIMIT);
        let (list, _) = self.all_carets();
        if let Some(next) = carets::next_free(&all, self.sel.range().end, &list) {
            let keep = self.occurrence_word;
            self.add_caret(Selection { anchor: next.start, head: next.end });
            self.occurrence_word = keep.map(|(w, _)| (w, self.carets_key));
        }
    }

    /// Ctrl+K Ctrl+D (VS Code): the last occurrence added moves on to the next one.
    pub fn skip_occurrence(&mut self) {
        self.sync_carets();
        let Some((needle, whole)) = self.occurrence_needle() else { return };
        let all = carets::occurrences(&self.buffer, &needle, whole, OCCURRENCE_LIMIT);
        let (list, primary) = self.all_carets();
        let others: Vec<Selection> = list.iter().enumerate().filter(|(i, _)| *i != primary).map(|(_, s)| *s).collect();
        if let Some(next) = carets::next_free(&all, self.sel.range().end, &list) {
            let keep = self.occurrence_word;
            let mut list = others;
            list.push(Selection { anchor: next.start, head: next.end });
            let primary = list.len() - 1;
            self.set_carets(list, primary);
            self.occurrence_word = keep.map(|(w, _)| (w, self.carets_key));
            self.reveal = true;
        }
    }

    /// Ctrl+U (VS Code), Alt+Shift+J (Rider): the caret added last is removed.
    pub fn remove_last_caret(&mut self) {
        self.sync_carets();
        let current = (self.sel, self.buffer.version);
        while let Some((before, after)) = self.caret_history.pop() {
            if after == current {
                let keep = self.occurrence_word;
                let (primary, extra) = before;
                self.sel = primary;
                self.extra = extra;
                self.extra_columns = vec![None; self.extra.len()];
                self.carets_valid();
                self.occurrence_word = keep.map(|(w, _)| (w, self.carets_key));
                self.reveal = true;
                return;
            }
            // History of another state: of no use any more.
            self.caret_history.clear();
        }
        if !self.extra.is_empty() {
            let (mut list, primary) = self.all_carets();
            list.remove(primary);
            let primary = primary.min(list.len() - 1);
            self.set_carets(list, primary);
            self.reveal = true;
        }
    }

    /// Ctrl+Shift+L (VS Code), Ctrl+Alt+Shift+J (Rider), Shift+Alt+; (Visual Studio): a caret
    /// on every occurrence of the selection (of the word at the caret, whole words).
    pub fn select_all_occurrences(&mut self) {
        self.sync_carets();
        if self.sel.is_empty() && !self.select_word_at_caret() {
            return;
        }
        let Some((needle, whole)) = self.occurrence_needle() else { return };
        let all = carets::occurrences(&self.buffer, &needle, whole, OCCURRENCE_LIMIT);
        if all.is_empty() {
            return;
        }
        let at = self.sel.range().start;
        let primary = all.iter().position(|r| r.start == at).unwrap_or(0);
        self.push_caret_history();
        self.set_carets(all.into_iter().map(|r| Selection { anchor: r.start, head: r.end }).collect(), primary);
        self.seal_caret_history();
        self.occurrence_word = Some((whole, self.carets_key));
    }

    /// (line, screen column) of a char position.
    fn screen_place(&self, at: usize) -> (usize, usize) {
        let (line, column) = self.buffer.line_col(at);
        (line, carets::visual_column(&self.buffer.line(line), column))
    }

    /// Sets a column (box) selection between two corners (line, screen column).
    pub fn set_box(&mut self, anchor: (usize, usize), head: (usize, usize)) {
        let (list, primary) = carets::box_selection(&self.buffer, anchor.0, anchor.1, head.0, head.1);
        self.set_carets(list, primary);
        self.box_corners = Some((anchor, head, self.carets_key));
        self.reveal = true;
    }

    /// Shift+Alt+arrows (Ctrl+Shift+Alt+arrows in VS Code): grows or shrinks the column
    /// selection by a line or a column.
    pub fn column_select(&mut self, lines: isize, columns: isize) {
        self.sync_carets();
        let (anchor, head) = match self.box_corners.filter(|(_, _, key)| *key == (self.sel, self.buffer.version)) {
            Some((anchor, head, _)) => (anchor, head),
            None => (self.screen_place(self.sel.anchor), self.screen_place(self.sel.head)),
        };
        let last = self.buffer.line_count().saturating_sub(1) as isize;
        let head = ((head.0 as isize + lines).clamp(0, last) as usize, (head.1 as isize + columns).max(0) as usize);
        self.set_box(anchor, head);
    }

    /// Copy with several carets: the selections joined by line breaks (the caret lines when
    /// nothing is selected).
    pub fn copy_text(&self) -> String {
        if self.extra.is_empty() {
            return if self.sel.is_empty() { format!("{}\n", self.buffer.line(self.caret_line_col().0)) } else { self.selected_text() };
        }
        carets::copy_text(&self.buffer, &self.all_carets().0)
    }

    /// Cut: the selections (or the caret lines) to the clipboard text returned, removed.
    pub fn cut(&mut self) -> String {
        self.sync_carets();
        let text = self.copy_text();
        let (list, _) = self.all_carets();
        if list.iter().all(|s| s.is_empty()) {
            self.each_line_block(BlockFollow::Collapse, |doc| doc.delete_line());
        } else {
            self.each_caret(false, |doc| doc.insert("", false));
        }
        text
    }

    /// Paste: with as many lines as carets, one line per caret; else the text at each caret.
    pub fn paste(&mut self, text: &str) {
        self.sync_carets();
        match carets::distribute(text, self.caret_count()) {
            Some(lines) => {
                let mut index = lines.len();
                self.each_caret(false, |doc| {
                    index -= 1;
                    doc.insert(&lines[index], false);
                });
            }
            None => self.each_caret(false, |doc| doc.insert(text, false)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn doc(text: &str) -> Doc {
        Doc::from_text(Path::new("/tmp/Test.cs"), text)
    }

    fn carets_of(d: &Doc) -> Vec<(usize, usize)> {
        d.all_carets().0.iter().map(|s| (s.anchor, s.head)).collect()
    }

    #[test]
    fn typing_and_deleting_apply_at_every_caret_in_one_undo_step() {
        let mut d = doc("one\ntwo\nthree");
        d.set_carets(vec![Selection::caret(3), Selection::caret(7), Selection::caret(13)], 0);
        for c in ["(", "x"] {
            d.each_caret(true, |doc| doc.type_char(c));
        }
        assert_eq!(d.buffer.text(), "one(x)\ntwo(x)\nthree(x)", "brackets close at each caret");
        assert_eq!(carets_of(&d), vec![(5, 5), (12, 12), (21, 21)]);
        d.each_caret(true, |doc| doc.backspace(false));
        d.each_caret(true, |doc| doc.backspace(false));
        assert_eq!(d.buffer.text(), "one\ntwo\nthree", "Backspace removes the empty pair too");
        // Enter keeps each line's indentation; one undo restores text and carets.
        let mut d = doc("  a\n    b");
        d.set_carets(vec![Selection::caret(3), Selection::caret(9)], 1);
        d.each_caret(false, |doc| doc.newline());
        assert_eq!(d.buffer.text(), "  a\n  \n    b\n    ");
        d.undo();
        assert_eq!(d.buffer.text(), "  a\n    b");
        assert_eq!((d.caret_count(), d.sel), (2, Selection::caret(9)));
        d.redo();
        assert_eq!(carets_of(&d), vec![(6, 6), (17, 17)]);
    }

    #[test]
    fn line_commands_run_once_per_block() {
        let mut d = doc("a\nb\nc\nd");
        // Two carets on line 0, one on line 2.
        d.set_carets(vec![Selection::caret(0), Selection::caret(1), Selection::caret(4)], 0);
        d.each_line_block(BlockFollow::Edits, |doc| doc.toggle_comment());
        assert_eq!(d.buffer.text(), "// a\nb\n// c\nd");
        assert_eq!(carets_of(&d), vec![(0, 0), (4, 4), (7, 7)], "carets follow the inserted markers");
        d.each_line_block(BlockFollow::Selection, |doc| doc.duplicate_line());
        assert_eq!(d.buffer.text(), "// a\n// a\nb\n// c\n// c\nd");
        assert_eq!(d.buffer.line_col(d.all_carets().0[2].head), (4, 0), "the carets follow the copies");
        d.each_line_block(BlockFollow::Collapse, |doc| doc.delete_line());
        assert_eq!(d.buffer.text(), "// a\nb\n// c\nd");
    }

    #[test]
    fn clipboard_text_is_spread_over_the_carets() {
        let mut d = doc("x = ;\ny = ;");
        d.set_carets(vec![Selection::caret(4), Selection::caret(10)], 0);
        d.paste("1\n2\n");
        assert_eq!(d.buffer.text(), "x = 1;\ny = 2;");
        d.paste("ab");
        assert_eq!(d.buffer.text(), "x = 1ab;\ny = 2ab;");
        let (list, _) = d.all_carets();
        d.set_carets(list.iter().map(|s| Selection { anchor: s.head - 3, head: s.head }).collect(), 0);
        assert_eq!(d.copy_text(), "1ab\n2ab");
        assert_eq!(d.cut(), "1ab\n2ab");
        assert_eq!(d.buffer.text(), "x = ;\ny = ;");
    }

    #[test]
    fn occurrences_are_added_skipped_and_removed() {
        let mut d = doc("int count = count + counter; count++;");
        d.sel = Selection::caret(5);
        d.add_next_occurrence();
        assert_eq!(d.selected_text(), "count");
        d.add_next_occurrence();
        d.add_next_occurrence();
        // Whole words only: "counter" is skipped.
        assert_eq!(carets_of(&d), vec![(4, 9), (12, 17), (29, 34)]);
        d.remove_last_caret();
        assert_eq!(d.caret_count(), 2);
        d.skip_occurrence();
        assert_eq!(carets_of(&d), vec![(4, 9), (29, 34)]);
        d.collapse_carets();
        d.select_all_occurrences();
        assert_eq!(d.caret_count(), 3);
        d.each_caret(true, |doc| doc.type_char("n"));
        assert_eq!(d.buffer.text(), "int n = n + counter; n++;");
    }

    #[test]
    fn carets_are_added_vertically_and_as_a_box() {
        let mut d = doc("abcd\nab\nabcdef");
        d.sel = Selection::caret(3);
        d.add_caret_vertical(true);
        d.add_caret_vertical(true);
        assert_eq!(carets_of(&d), vec![(3, 3), (7, 7), (11, 11)], "the short line gets its end, the column is kept");
        d.collapse_carets();
        d.sel = Selection::caret(1);
        d.column_select(1, 0);
        d.column_select(1, 0);
        d.column_select(0, 2);
        assert_eq!(carets_of(&d), vec![(1, 3), (6, 7), (9, 11)]);
        // A caret moved elsewhere (a click) leaves one caret.
        d.sel = Selection::caret(0);
        d.sync_carets();
        assert_eq!(d.caret_count(), 1);
    }
}
