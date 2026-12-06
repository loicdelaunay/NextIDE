//! Extend / shrink selection, as in Rider (`Ctrl+W` / `Ctrl+Shift+W`): the word, then the
//! syntax nodes around it from the tree-sitter tree, the content between delimiters before
//! the delimited node (a string's text before the string, the arguments before the call's
//! parentheses, a block's statements before its braces), up to the whole file. Without a
//! tree: word, line, paragraph, file. Shrinking walks back the steps taken (the editor keeps
//! them).

use ropey::Rope;
use std::ops::Range;
use tree_sitter::{Node, Tree};

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The identifier around `at` (chars).
fn word_at(rope: &Rope, at: usize) -> Range<usize> {
    let len = rope.len_chars();
    let mut start = at.min(len);
    while start > 0 && is_word(rope.char(start - 1)) {
        start -= 1;
    }
    let mut end = at.min(len);
    while end < len && is_word(rope.char(end)) {
        end += 1;
    }
    start..end
}

fn strictly_contains(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && outer.end >= inner.end && outer.len() > inner.len()
}

/// The next larger selection around `range` (chars), or None when it is the whole file.
pub fn extend(rope: &Rope, tree: Option<&Tree>, range: Range<usize>) -> Option<Range<usize>> {
    let len = rope.len_chars();
    if range.start == 0 && range.end >= len {
        return None;
    }
    // The word first (also when only a part of it is selected).
    let word = word_at(rope, range.start);
    if word.end >= range.end && strictly_contains(&word, &range) {
        return Some(word);
    }
    let next = match tree {
        Some(tree) => node_step(rope, tree, &range),
        None => text_step(rope, &range),
    };
    Some(next.filter(|r| strictly_contains(r, &range)).unwrap_or(0..len))
}

/// The content of a node between its opening and closing delimiters (anonymous first and
/// last children: quotes, parentheses, braces, brackets), without the blanks inside.
fn inner(rope: &Rope, node: Node) -> Option<Range<usize>> {
    let count = node.child_count();
    if count < 2 {
        return None;
    }
    let (first, last) = (node.child(0)?, node.child((count - 1) as u32)?);
    let delimiter = |n: Node| !n.is_named() && n.byte_range().len() <= 3 && !n.kind().chars().any(|c| c.is_alphanumeric());
    if !delimiter(first) || !delimiter(last) || first.end_byte() >= last.start_byte() {
        return None;
    }
    let (mut start, mut end) = (rope.byte_to_char(first.end_byte()), rope.byte_to_char(last.start_byte()));
    while start < end && rope.char(start).is_whitespace() {
        start += 1;
    }
    while end > start && rope.char(end - 1).is_whitespace() {
        end -= 1;
    }
    (start < end).then_some(start..end)
}

fn node_step(rope: &Rope, tree: &Tree, range: &Range<usize>) -> Option<Range<usize>> {
    let bytes = rope.char_to_byte(range.start)..rope.char_to_byte(range.end);
    let mut node = tree.root_node().descendant_for_byte_range(bytes.start, bytes.end)?;
    loop {
        let whole = rope.byte_to_char(node.start_byte())..rope.byte_to_char(node.end_byte().min(rope.len_bytes()));
        for candidate in [inner(rope, node), Some(whole)].into_iter().flatten() {
            if strictly_contains(&candidate, range) {
                return Some(candidate);
            }
        }
        node = node.parent()?;
    }
}

/// Without a tree: the line's text, the whole line, the paragraph.
fn text_step(rope: &Rope, range: &Range<usize>) -> Option<Range<usize>> {
    let first = rope.char_to_line(range.start);
    let last = rope.char_to_line(range.end.saturating_sub(usize::from(range.end > range.start)).max(range.start));
    let line_end = |line: usize| {
        let start = rope.line_to_char(line);
        let text = rope.line(line);
        let mut len = text.len_chars();
        while len > 0 && matches!(text.char(len - 1), '\n' | '\r') {
            len -= 1;
        }
        start + len
    };
    let blank = |line: usize| rope.line(line).chars().all(char::is_whitespace);
    let (start, end) = (rope.line_to_char(first), line_end(last));
    if first == last {
        // The text of the line without its indentation and trailing blanks.
        let text: Vec<char> = rope.slice(start..end).chars().collect();
        let lead = text.iter().take_while(|c| c.is_whitespace()).count();
        let trail = text.iter().rev().take_while(|c| c.is_whitespace()).count();
        let trimmed = start + lead..(end - trail).max(start + lead);
        if strictly_contains(&trimmed, range) {
            return Some(trimmed);
        }
    }
    let lines = start..end;
    if strictly_contains(&lines, range) {
        return Some(lines);
    }
    let (mut top, mut bottom) = (first, last);
    while top > 0 && !blank(top - 1) {
        top -= 1;
    }
    while bottom + 1 < rope.len_lines() && !blank(bottom + 1) {
        bottom += 1;
    }
    Some(rope.line_to_char(top)..line_end(bottom))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::syntax::{Language, Syntax};

    fn steps(language: Language, text: &str, caret: usize) -> Vec<String> {
        let rope = Rope::from_str(text);
        let mut syntax = Syntax::new(language);
        if let Some(syntax) = syntax.as_mut() {
            syntax.reparse(&rope);
        }
        let tree = syntax.as_ref().and_then(|s| s.tree());
        let mut range = caret..caret;
        let mut out = Vec::new();
        while let Some(next) = extend(&rope, tree, range.clone()) {
            assert!(strictly_contains(&next, &range), "{next:?} must contain {range:?}");
            out.push(rope.slice(next.clone()).to_string());
            range = next;
        }
        out
    }

    #[test]
    fn csharp_goes_from_the_word_through_the_syntax_to_the_file() {
        let text = "class A\n{\n    void M()\n    {\n        Call(\"hello world\", 2);\n    }\n}\n";
        let caret = text.find("world").unwrap() + 2;
        let found = steps(Language::CSharp, text, caret);
        assert_eq!(found[0], "world");
        assert_eq!(found[1], "hello world", "the string's text before the string");
        assert_eq!(found[2], "\"hello world\"");
        assert_eq!(found[3], "\"hello world\", 2", "the arguments before the parentheses");
        assert_eq!(found[4], "(\"hello world\", 2)");
        assert_eq!(found[5], "Call(\"hello world\", 2)");
        assert_eq!(found[6], "Call(\"hello world\", 2);");
        assert!(found.contains(&"{\n        Call(\"hello world\", 2);\n    }".to_string()), "the block: {found:?}");
        assert!(found.iter().any(|s| s.starts_with("void M()")), "the method: {found:?}");
        assert_eq!(found.last().map(String::as_str), Some(text), "the whole file last");
    }

    #[test]
    fn plain_text_goes_by_word_line_and_paragraph() {
        let text = "first line\n    second line here\nthird\n\nother paragraph\n";
        let caret = text.find("line here").unwrap() + 1;
        let found = steps(Language::Plain, text, caret);
        assert_eq!(found, ["line", "second line here", "    second line here", "first line\n    second line here\nthird", text]);
    }

    #[test]
    fn a_partly_selected_word_grows_to_the_word() {
        let rope = Rope::from_str("let total = 1;");
        assert_eq!(extend(&rope, None, 5..7), Some(4..9));
        assert_eq!(extend(&rope, None, 0..14), None);
    }
}
