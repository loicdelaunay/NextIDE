//! The occurrences of the identifier at the caret, found with the syntax tree (not in comments
//! or strings): what the editor highlights when no language server answers
//! `textDocument/documentHighlight`.

use ropey::Rope;
use std::ops::Range;
use tree_sitter::{Node, Tree};

/// Occurrences highlighted at most.
const LIMIT: usize = 2000;

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// An identifier-like leaf: named (keywords are anonymous tokens), not inside a comment or
/// a string's text.
fn is_identifier(node: Node) -> bool {
    if !node.is_named() {
        return false;
    }
    let mut current = Some(node);
    while let Some(n) = current {
        let kind = n.kind();
        if kind.contains("comment") || kind.contains("string_content") || kind.contains("string_fragment") || kind == "string_literal_content" || kind == "escape_sequence" || kind == "character_literal" {
            return false;
        }
        // Inside a string, only its interpolations are code.
        if kind.contains("interpolation") {
            return true;
        }
        if kind.contains("string") && n.id() != node.id() {
            return false;
        }
        current = n.parent();
    }
    !node.kind().contains("string")
}

/// The occurrences (char ranges) of the identifier at `at`, or nothing when the caret is not
/// on one (a keyword, a comment, a string, a number).
pub fn identifier_occurrences(rope: &Rope, tree: &Tree, at: usize) -> Vec<Range<usize>> {
    let len = rope.len_chars();
    let at = at.min(len);
    let (mut start, mut end) = (at, at);
    while start > 0 && is_word(rope.char(start - 1)) {
        start -= 1;
    }
    while end < len && is_word(rope.char(end)) {
        end += 1;
    }
    if start == end || rope.char(start).is_ascii_digit() {
        return Vec::new();
    }
    let node_at = |range: &Range<usize>| tree.root_node().descendant_for_byte_range(rope.char_to_byte(range.start), rope.char_to_byte(range.end));
    if !node_at(&(start..end)).is_some_and(is_identifier) {
        return Vec::new();
    }
    let word: String = rope.slice(start..end).chars().collect();
    let text = rope.to_string();
    let mut found = Vec::new();
    for (byte, _) in text.match_indices(&word) {
        let after = byte + word.len();
        let before_ok = !text[..byte].chars().next_back().is_some_and(is_word);
        let after_ok = !text[after..].chars().next().is_some_and(is_word);
        if !before_ok || !after_ok {
            continue;
        }
        let range = rope.byte_to_char(byte)..rope.byte_to_char(after);
        let node = tree.root_node().descendant_for_byte_range(byte, after);
        if node.is_some_and(|n| is_identifier(n) && n.byte_range() == (byte..after)) {
            found.push(range);
            if found.len() >= LIMIT {
                break;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::syntax::{Language, Syntax};

    fn occurrences(language: Language, text: &str, at: usize) -> Vec<String> {
        let rope = Rope::from_str(text);
        let mut syntax = Syntax::new(language).unwrap();
        syntax.reparse(&rope);
        identifier_occurrences(&rope, syntax.tree().unwrap(), at).into_iter().map(|r| format!("{}@{}", rope.slice(r.clone()), r.start)).collect()
    }

    #[test]
    fn identifiers_are_found_outside_comments_and_strings() {
        let text = "class A {\n  // total is the sum\n  int total = 1;\n  string s = \"total\";\n  string t = $\"{total}!\";\n  int M() => total + subtotal;\n}\n";
        let at = text.find("total =").unwrap() + 1;
        let found = occurrences(Language::CSharp, text, at);
        let expected: Vec<String> = text.match_indices("total").filter(|(i, _)| {
            let line = text[..*i].lines().last().unwrap_or("");
            !line.contains("//") && !line.trim_start().starts_with("string s") && !text[..*i].ends_with("sub")
        }).map(|(i, _)| format!("total@{i}")).collect();
        assert_eq!(found, expected, "the declaration, the interpolation and the use; not the comment, the string or subtotal");
        assert_eq!(found.len(), 3);
        // On a keyword, a comment or a string: nothing.
        assert!(occurrences(Language::CSharp, text, text.find("class").unwrap() + 1).is_empty());
        assert!(occurrences(Language::CSharp, text, text.find("sum").unwrap() + 1).is_empty());
        assert!(occurrences(Language::CSharp, text, text.find("\"total\"").unwrap() + 2).is_empty());
    }

    #[test]
    fn works_for_other_grammars() {
        let text = "fn main() {\n    let count = 1; // count\n    println!(\"{}\", count);\n}\n";
        let found = occurrences(Language::Rust, text, text.find("count").unwrap());
        assert_eq!(found.len(), 2, "{found:?}");
    }
}
