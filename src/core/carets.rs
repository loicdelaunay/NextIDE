//! Multiple carets: the selections of the editor kept sorted and merged, edits made for one
//! caret followed by the others, clipboard text spread over the carets, column (box)
//! selections and the occurrences "add next occurrence" walks through.

use super::buffer::{Buffer, Selection};
use std::ops::Range;

/// Width of a tab in columns, as the editor draws it (four spaces, no tab stops).
pub const TAB_COLUMNS: usize = 4;

/// Sorts selections by place and merges those that overlap (or carets at the same place, or
/// a caret touching a selection). Returns the list and where `primary` ended up.
pub fn normalize(list: &[Selection], primary: usize) -> (Vec<Selection>, usize) {
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by_key(|&i| (list[i].range().start, list[i].range().end));
    let mut merged: Vec<Selection> = Vec::with_capacity(list.len());
    let mut primary_at = 0;
    for index in order {
        let current = list[index];
        let range = current.range();
        let joins = merged.last().is_some_and(|last: &Selection| {
            let previous = last.range();
            range.start < previous.end || range.start == previous.start || (range.start == previous.end && (range.is_empty() || previous.is_empty()))
        });
        if joins {
            let last = merged.last_mut().expect("checked above");
            let previous = last.range();
            let (start, end) = (previous.start.min(range.start), previous.end.max(range.end));
            // Reversed when one of them is and the other is too or is a caret.
            let reversed = |s: &Selection| s.head < s.anchor;
            let backward = (reversed(last) || last.is_empty()) && (reversed(&current) || current.is_empty()) && (reversed(last) || reversed(&current));
            *last = if backward { Selection { anchor: end, head: start } } else { Selection { anchor: start, head: end } };
            if index == primary {
                primary_at = merged.len() - 1;
            }
        } else {
            if index == primary {
                primary_at = merged.len();
            }
            merged.push(current);
        }
    }
    (merged, primary_at)
}

/// A char position after an edit at `at` that removed `removed` chars and inserted `inserted`:
/// text before stays, text after moves, a place inside the removed text goes to its start.
pub fn map_position(position: usize, (at, removed, inserted): (usize, usize, usize)) -> usize {
    if position <= at {
        position
    } else if position >= at + removed {
        position + inserted - removed
    } else {
        at
    }
}

pub fn map_selection(selection: Selection, edits: &[(usize, usize, usize)]) -> Selection {
    let mut s = selection;
    for &edit in edits {
        s = Selection { anchor: map_position(s.anchor, edit), head: map_position(s.head, edit) };
    }
    s
}

fn shifted(selection: Selection, delta: isize) -> Selection {
    let move_by = |p: usize| (p as isize + delta).max(0) as usize;
    Selection { anchor: move_by(selection.anchor), head: move_by(selection.head) }
}

/// Carets edited one after the other, from the last to the first: the edits made for one move
/// the others. The carets already edited usually all lie after the new edits and just shift,
/// so typing with many carets stays linear.
pub struct Tracker {
    sels: Vec<Selection>,
    base: Vec<isize>,
    delta: isize,
    /// The lowest index already edited (`len` when none).
    next: usize,
}

impl Tracker {
    pub fn new(sels: Vec<Selection>) -> Self {
        let len = sels.len();
        Self { base: vec![0; len], sels, delta: 0, next: len }
    }

    pub fn len(&self) -> usize {
        self.sels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sels.is_empty()
    }

    /// Where caret `index` is now.
    pub fn get(&self, index: usize) -> Selection {
        if index >= self.next { shifted(self.sels[index], self.delta - self.base[index]) } else { self.sels[index] }
    }

    /// Caret `index` (just below the ones already edited) was edited: the selection it leaves
    /// and the edits made, in order.
    pub fn done(&mut self, index: usize, selection: Selection, edits: &[(usize, usize, usize)]) {
        if !edits.is_empty() {
            // The carets below are only touched by an edit reaching back over them (rare).
            let lowest_at = edits.iter().map(|e| e.0).min().unwrap_or(0);
            for j in (0..index).rev() {
                let s = self.sels[j];
                if s.anchor.max(s.head) <= lowest_at {
                    break;
                }
                self.sels[j] = map_selection(s, edits);
            }
            // The carets above: a shift when every edit ends before the lowest of them.
            if index + 1 < self.sels.len() {
                let low = self.get(index + 1);
                let mut lowest = low.anchor.min(low.head) as isize;
                let mut uniform = true;
                for &(at, removed, inserted) in edits {
                    if (at + removed) as isize > lowest {
                        uniform = false;
                        break;
                    }
                    lowest += inserted as isize - removed as isize;
                }
                if uniform {
                    self.delta += edits.iter().map(|e| e.2 as isize - e.1 as isize).sum::<isize>();
                } else {
                    for j in index + 1..self.sels.len() {
                        self.sels[j] = map_selection(self.get(j), edits);
                        self.base[j] = self.delta;
                    }
                }
            }
        }
        self.sels[index] = selection;
        self.base[index] = self.delta;
        self.next = self.next.min(index);
    }

    /// Every caret where it is now.
    pub fn finish(&self) -> Vec<Selection> {
        (0..self.sels.len()).map(|i| self.get(i)).collect()
    }
}

/// Clipboard text pasted with several carets: one line for each caret when the text has as
/// many lines as there are carets (as VS Code and Rider do), else `None` (the whole text at
/// each caret).
pub fn distribute(text: &str, carets: usize) -> Option<Vec<String>> {
    if carets < 2 {
        return None;
    }
    let text = text.strip_suffix('\n').unwrap_or(text);
    let lines: Vec<String> = text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
    (lines.len() == carets).then_some(lines)
}

/// What Copy puts on the clipboard for several carets: the selected texts joined by line
/// breaks, or the caret lines (each with its line break) when nothing is selected.
pub fn copy_text(buffer: &Buffer, list: &[Selection]) -> String {
    if list.iter().all(|s| s.is_empty()) {
        let mut lines: Vec<usize> = list.iter().map(|s| buffer.line_col(s.head).0).collect();
        lines.dedup();
        return lines.iter().map(|&l| format!("{}\n", buffer.line(l))).collect();
    }
    list.iter().filter(|s| !s.is_empty()).map(|s| buffer.slice(s.range())).collect::<Vec<_>>().join("\n")
}

/// Columns a char takes on screen: two for wide (CJK, emoji…) characters.
pub fn char_columns(c: char) -> usize {
    match c {
        '\t' => TAB_COLUMNS,
        '\u{1100}'..='\u{115F}' | '\u{2E80}'..='\u{A4CF}' | '\u{AC00}'..='\u{D7A3}' | '\u{F900}'..='\u{FAFF}' | '\u{FE30}'..='\u{FE4F}' | '\u{FF00}'..='\u{FF60}' | '\u{FFE0}'..='\u{FFE6}' | '\u{1F300}'..='\u{1FAFF}' | '\u{20000}'..='\u{3FFFD}' => 2,
        _ => 1,
    }
}

/// The screen column of char `column` of a line.
pub fn visual_column(line: &str, column: usize) -> usize {
    line.chars().take(column).map(char_columns).sum()
}

/// The char of a line at screen column `target` (the nearest boundary; the line's end past it).
pub fn column_at_visual(line: &str, target: usize) -> usize {
    let mut x = 0;
    for (index, c) in line.chars().enumerate() {
        let width = char_columns(c);
        if target < x + width.div_ceil(2) {
            return index;
        }
        x += width;
    }
    line.chars().count()
}

/// A column (box) selection from screen column `anchor_column` of `anchor_line` to
/// `head_column` of `head_line`: one selection per line, lines too short getting a caret at
/// their end (no virtual space). Returns the selections, top to bottom, and the index of the
/// head line's (the primary caret).
pub fn box_selection(buffer: &Buffer, anchor_line: usize, anchor_column: usize, head_line: usize, head_column: usize) -> (Vec<Selection>, usize) {
    let last = buffer.line_count().saturating_sub(1);
    let (top, bottom) = (anchor_line.min(head_line).min(last), anchor_line.max(head_line).min(last));
    let list: Vec<Selection> = (top..=bottom)
        .map(|line| {
            let text = buffer.line(line);
            let start = buffer.line_start(line);
            Selection { anchor: start + column_at_visual(&text, anchor_column), head: start + column_at_visual(&text, head_column) }
        })
        .collect();
    let primary = head_line.min(last) - top;
    (list, primary)
}

/// The places of `needle` in the text, case sensitive; with `whole_word`, only where it is not
/// part of a longer identifier.
pub fn occurrences(buffer: &Buffer, needle: &str, whole_word: bool, limit: usize) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let text = buffer.text();
    let rope = &buffer.rope;
    let length = needle.chars().count();
    let mut found = Vec::new();
    for (byte, _) in text.match_indices(needle) {
        let start = rope.byte_to_char(byte);
        let end = start + length;
        if whole_word {
            let before = start.checked_sub(1).and_then(|i| buffer.char(i)).is_some_and(Buffer::is_word_char);
            let after = buffer.char(end).is_some_and(Buffer::is_word_char);
            if before || after {
                continue;
            }
        }
        found.push(start..end);
        if found.len() >= limit {
            break;
        }
    }
    found
}

/// The first of `all` (sorted) at or after `from` that no caret selects yet, wrapping around.
pub fn next_free(all: &[Range<usize>], from: usize, taken: &[Selection]) -> Option<Range<usize>> {
    let free = |r: &&Range<usize>| !taken.iter().any(|s| s.range() == **r);
    let split = all.partition_point(|r| r.start < from);
    all[split..].iter().find(free).or_else(|| all[..split].iter().find(free)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caret(at: usize) -> Selection {
        Selection::caret(at)
    }

    fn sel(anchor: usize, head: usize) -> Selection {
        Selection { anchor, head }
    }

    #[test]
    fn selections_are_sorted_and_merged() {
        // Out of order, a duplicate caret, two overlapping selections, a caret touching one.
        let list = [caret(9), sel(2, 5), caret(9), sel(4, 7), caret(12), sel(14, 12)];
        let (merged, primary) = normalize(&list, 4);
        assert_eq!(merged, vec![sel(2, 7), caret(9), sel(14, 12)]);
        assert_eq!(primary, 2, "the primary caret was merged into the reversed selection");
        // Two selections that only touch stay apart.
        assert_eq!(normalize(&[sel(0, 3), sel(3, 6)], 1), (vec![sel(0, 3), sel(3, 6)], 1));
    }

    #[test]
    fn edits_go_back_to_front_and_move_the_other_carets() {
        // Type "xy" at three carets of "ab|cd|ef|", then Backspace twice: back to the start.
        let mut buffer = Buffer::from_text("abcdef");
        let mut carets = vec![caret(2), caret(4), caret(6)];
        for text in ["x", "y"] {
            let mut tracker = Tracker::new(carets.clone());
            buffer.begin_multi(carets[0], &carets[1..]);
            for index in (0..tracker.len()).rev() {
                let at = tracker.get(index).head;
                let mark = buffer.open_edit_count();
                buffer.replace(at..at, text);
                tracker.done(index, caret(at + 1), &buffer.open_edits_since(mark));
            }
            carets = tracker.finish();
            buffer.commit_multi(carets[0], &carets[1..], true);
        }
        assert_eq!(buffer.text(), "abxycdxyefxy");
        assert_eq!(carets, vec![caret(4), caret(8), caret(12)]);
        // An edit reaching over the next caret (delete a word forward) maps it.
        let mut tracker = Tracker::new(vec![caret(0), caret(2)]);
        tracker.done(1, caret(2), &[(2, 2, 0)]);
        tracker.done(0, caret(0), &[(0, 3, 0)]);
        assert_eq!(tracker.finish(), vec![caret(0), caret(0)], "the second caret was inside the removed text");
        assert_eq!(map_position(10, (4, 2, 5)), 13);
        assert_eq!(map_position(4, (4, 2, 5)), 4);
    }

    #[test]
    fn pasted_lines_are_spread_over_the_carets() {
        assert_eq!(distribute("one\ntwo\nthree\n", 3), Some(vec!["one".into(), "two".into(), "three".into()]));
        assert_eq!(distribute("one\r\ntwo", 2), Some(vec!["one".into(), "two".into()]));
        assert_eq!(distribute("one\ntwo", 3), None, "line count differs: the whole text at each caret");
        assert_eq!(distribute("one", 1), None);
        let buffer = Buffer::from_text("alpha beta\ngamma");
        assert_eq!(copy_text(&buffer, &[sel(0, 5), sel(6, 10)]), "alpha\nbeta");
        assert_eq!(copy_text(&buffer, &[caret(1), caret(3), caret(12)]), "alpha beta\ngamma\n");
    }

    #[test]
    fn column_selection_puts_a_caret_on_every_line() {
        let buffer = Buffer::from_text("abcdef\nab\n\tcdef\nabcdefgh");
        // Columns 1 to 4 from line 0 to line 3, upwards (the head on line 0).
        let (list, primary) = box_selection(&buffer, 3, 1, 0, 4);
        let texts: Vec<String> = list.iter().map(|s| buffer.slice(s.range())).collect();
        assert_eq!(texts, vec!["bcd", "b", "\t", "bcd"], "a short line gets what it has, the tab is four columns");
        assert_eq!(primary, 0);
        assert_eq!(list[1], sel(8, 9));
        // Past the end of a line: a caret at its end.
        let (list, _) = box_selection(&buffer, 1, 5, 1, 7);
        assert_eq!(list, vec![caret(9)]);
        assert_eq!((visual_column("\tx", 2), column_at_visual("\tx", 4), column_at_visual("\tx", 1)), (5, 1, 0));
        assert_eq!(column_at_visual("日本", 2), 1);
    }

    #[test]
    fn occurrences_respect_whole_words_and_case() {
        let buffer = Buffer::from_text("count counter Count count");
        assert_eq!(occurrences(&buffer, "count", true, 100), vec![0..5, 20..25]);
        assert_eq!(occurrences(&buffer, "count", false, 100), vec![0..5, 6..11, 20..25]);
        let all = occurrences(&buffer, "count", true, 100);
        assert_eq!(next_free(&all, 5, &[sel(0, 5)]), Some(20..25));
        assert_eq!(next_free(&all, 25, &[sel(20, 25)]), Some(0..5), "wraps around");
        assert_eq!(next_free(&all, 0, &[sel(0, 5), sel(20, 25)]), None);
    }
}
