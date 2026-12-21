//! Semantic colouring: the language server's semantic tokens (`textDocument/semanticTokens`)
//! decoded with its legend, mapped to the highlight classes that tell apart what tree-sitter
//! cannot (classes, structs, interfaces, enums, type parameters, fields, properties, events,
//! methods and extension methods, locals, parameters, constants, namespaces; static members
//! in italics), and laid over the syntax colours. Between two answers the tokens follow the
//! edits, so nothing flickers while typing.

use super::syntax::Token;
use serde_json::Value;
use std::ops::Range;
use tree_sitter::InputEdit;

/// The token types and modifiers a server numbers its tokens with, and how it can be asked.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Legend {
    pub types: Vec<String>,
    pub modifiers: Vec<String>,
    pub full: bool,
    pub range: bool,
}

impl Legend {
    /// From the server's `semanticTokensProvider` (or the options of its registration).
    pub fn from_provider(provider: &Value) -> Option<Self> {
        let legend = provider.get("legend")?;
        let names = |key: &str| -> Vec<String> { legend.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default() };
        let present = |key: &str| provider.get(key).is_some_and(|v| v.as_bool() != Some(false) && !v.is_null());
        let legend = Self { types: names("tokenTypes"), modifiers: names("tokenModifiers"), full: present("full"), range: present("range") };
        (!legend.types.is_empty() && (legend.full || legend.range)).then_some(legend)
    }
}

/// The token types and modifiers the client understands (the `initialize` capability).
pub const CLIENT_TYPES: &[&str] = &[
    "namespace", "type", "class", "enum", "interface", "struct", "typeParameter", "parameter", "variable", "property", "enumMember", "event", "function",
    "method", "macro", "keyword", "modifier", "comment", "string", "number", "regexp", "operator", "decorator",
];
pub const CLIENT_MODIFIERS: &[&str] = &["declaration", "definition", "readonly", "static", "deprecated", "abstract", "async", "modification", "documentation", "defaultLibrary"];

/// The class a token type gives (None: the syntax colour stays) and whether it is static.
pub fn classify(kind: &str, modifiers: &[&str]) -> Option<(Token, bool)> {
    let kind = kind.to_ascii_lowercase();
    let is = |m: &str| modifiers.iter().any(|x| x.eq_ignore_ascii_case(m));
    let token = match kind.as_str() {
        "namespace" | "namespace name" | "module" => Token::Namespace,
        "class" | "class name" | "recordclass" | "record class name" | "record name" | "type" | "delegate" | "delegate name" | "builtintype" => Token::Type,
        "struct" | "struct name" | "recordstruct" | "record struct name" => Token::Struct,
        "interface" | "interface name" | "trait" => Token::Interface,
        "enum" | "enum name" => Token::Enum,
        "typeparameter" | "type parameter name" | "typealias" => Token::TypeParameter,
        "parameter" | "parameter name" | "selfparameter" => Token::Parameter,
        "variable" | "local name" | "local" => Token::Variable,
        "field" | "field name" => Token::Field,
        "property" | "property name" => Token::Property,
        "event" | "event name" => Token::Event,
        "method" | "method name" | "function" => Token::Function,
        "extension method name" | "extensionmethod" => Token::ExtensionMethod,
        "enummember" | "enum member name" | "constant name" | "constant" => Token::Constant,
        _ => return None,
    };
    let static_member = is("static") && matches!(token, Token::Field | Token::Property | Token::Function | Token::ExtensionMethod | Token::Event);
    Some((token, static_member))
}

/// A token as decoded: 0-based line, UTF-16 start and length, its class, static or not.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticToken {
    pub line: usize,
    pub start: usize,
    pub length: usize,
    pub token: Token,
    pub italic: bool,
}

/// Decodes the `data` of a `SemanticTokens` answer (five numbers a token, positions
/// relative to the previous one), keeping the tokens worth a colour.
pub fn decode(data: &[u64], legend: &Legend) -> Vec<SemanticToken> {
    let mut tokens = Vec::with_capacity(data.len() / 5);
    let (mut line, mut start) = (0usize, 0usize);
    for chunk in data.chunks_exact(5) {
        let (delta_line, delta_start, length, kind, bits) = (chunk[0] as usize, chunk[1] as usize, chunk[2] as usize, chunk[3] as usize, chunk[4]);
        if delta_line > 0 {
            line += delta_line;
            start = delta_start;
        } else {
            start += delta_start;
        }
        let Some(kind) = legend.types.get(kind) else { continue };
        let modifiers: Vec<&str> = legend.modifiers.iter().enumerate().filter(|(i, _)| *i < 64 && bits & (1 << i) != 0).map(|(_, m)| m.as_str()).collect();
        if let Some((token, italic)) = classify(kind, &modifiers) {
            tokens.push(SemanticToken { line, start, length, token, italic });
        }
    }
    tokens
}

/// The `data` numbers of an answer.
pub fn data_of(result: &Value) -> Vec<u64> {
    result.get("data").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default()
}

/// A span to paint: byte range, class, italic.
pub type Styled = (Range<usize>, Token, bool);

/// The byte ranges of tokens in the text they were given for, sorted, without overlaps. Each
/// line is walked once, whatever its number of tokens.
pub fn place(tokens: &[SemanticToken], rope: &ropey::Rope) -> Vec<Styled> {
    let mut spans: Vec<Styled> = Vec::with_capacity(tokens.len());
    // The byte each UTF-16 position of the current line is at (the last one: the line's end).
    let mut offsets: Vec<usize> = Vec::new();
    let mut current = None;
    for token in tokens.iter().filter(|t| t.line < rope.len_lines() && t.length > 0) {
        if current != Some(token.line) {
            current = Some(token.line);
            offsets.clear();
            let mut byte = rope.line_to_byte(token.line);
            offsets.push(byte);
            for c in rope.line(token.line).chars().take_while(|c| !matches!(c, '\n' | '\r')) {
                byte += c.len_utf8();
                // Inside a surrogate pair: after the character.
                offsets.extend(std::iter::repeat_n(byte, c.len_utf16()));
            }
        }
        let at = |unit: usize| offsets[unit.min(offsets.len() - 1)];
        let range = at(token.start)..at(token.start.saturating_add(token.length));
        if !range.is_empty() {
            spans.push((range, token.token, token.italic));
        }
    }
    spans.sort_by_key(|(r, _, _)| r.start);
    spans.dedup_by(|next, kept| next.0.start < kept.0.end);
    spans
}

/// Lays semantic spans (byte ranges, sorted, not overlapping) over the syntax spans: they
/// win where they are, except over comments and strings (tokens left from an older text).
pub fn overlay(syntax: &[(Range<usize>, Token)], semantic: &[Styled]) -> Vec<Styled> {
    let protected = |range: &Range<usize>| syntax.iter().any(|(r, t)| matches!(t, Token::Comment | Token::String) && r.start < range.end && range.start < r.end);
    let semantic: Vec<&Styled> = semantic.iter().filter(|(r, _, _)| !r.is_empty() && !protected(r)).collect();
    let mut out: Vec<Styled> = Vec::with_capacity(syntax.len() + semantic.len());
    let mut first = 0;
    for (range, token) in syntax {
        while first < semantic.len() && semantic[first].0.end <= range.start {
            first += 1;
        }
        // The parts of the span that no semantic token covers.
        let mut cursor = range.start;
        let mut index = first;
        while index < semantic.len() && semantic[index].0.start < range.end {
            let covered = &semantic[index].0;
            if covered.start > cursor {
                out.push((cursor..covered.start, *token, false));
            }
            cursor = cursor.max(covered.end);
            index += 1;
        }
        if cursor < range.end {
            out.push((cursor..range.end, *token, false));
        }
    }
    out.extend(semantic.into_iter().cloned());
    out.sort_by_key(|(r, _, _)| r.start);
    out
}

/// Follows an edit of the text: spans after it move, spans it touches go (the next answer
/// brings them back).
pub fn follow_edit(spans: &mut Vec<Styled>, edit: &InputEdit) {
    let delta = edit.new_end_byte as isize - edit.old_end_byte as isize;
    spans.retain_mut(|(range, _, _)| {
        if range.end <= edit.start_byte {
            true
        } else if range.start >= edit.old_end_byte && (range.start > edit.start_byte || edit.old_end_byte > edit.start_byte) {
            *range = (range.start as isize + delta) as usize..(range.end as isize + delta) as usize;
            true
        } else {
            false
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn legend() -> Legend {
        Legend::from_provider(&json!({ "legend": { "tokenTypes": ["class name", "method name", "extension method name", "local name", "keyword", "field name", "struct name"], "tokenModifiers": ["static", "declaration"] }, "full": true, "range": true })).unwrap()
    }

    #[test]
    fn tokens_are_decoded_with_the_legend() {
        // Line 0: class at 6 (5 long); line 2: local at 8, method at +6 (static), keyword.
        let data = [0, 6, 5, 0, 0, 2, 8, 4, 3, 2, 0, 6, 3, 1, 1, 0, 4, 2, 4, 0];
        let tokens = decode(&data, &legend());
        assert_eq!(tokens.len(), 3, "the keyword keeps its syntax colour");
        assert_eq!(tokens[0], SemanticToken { line: 0, start: 6, length: 5, token: Token::Type, italic: false });
        assert_eq!(tokens[1], SemanticToken { line: 2, start: 8, length: 4, token: Token::Variable, italic: false });
        assert_eq!(tokens[2], SemanticToken { line: 2, start: 14, length: 3, token: Token::Function, italic: true });
        assert_eq!(data_of(&json!({ "resultId": "1", "data": [1, 2, 3, 4, 5] })), vec![1, 2, 3, 4, 5]);
        assert!(Legend::from_provider(&json!({ "legend": { "tokenTypes": [] }, "full": true })).is_none());
        assert!(Legend::from_provider(&json!({ "legend": { "tokenTypes": ["class"] }, "full": false })).is_none());
    }

    #[test]
    fn standard_and_roslyn_names_are_classified() {
        assert_eq!(classify("struct", &[]), Some((Token::Struct, false)));
        assert_eq!(classify("recordStruct", &[]), Some((Token::Struct, false)), "Roslyn's own names");
        assert_eq!(classify("field", &["static"]), Some((Token::Field, true)));
        assert_eq!(classify("interface name", &[]), Some((Token::Interface, false)));
        assert_eq!(classify("enumMember", &[]), Some((Token::Constant, false)));
        assert_eq!(classify("typeParameter", &[]), Some((Token::TypeParameter, false)));
        assert_eq!(classify("extension method name", &["static"]), Some((Token::ExtensionMethod, true)));
        assert_eq!(classify("property", &["static", "readonly"]), Some((Token::Property, true)));
        assert_eq!(classify("class", &["static"]), Some((Token::Type, false)), "a static class keeps its colour, upright");
        assert_eq!(classify("comment", &[]), None);
        assert_eq!(classify("keyword", &[]), None);
    }

    #[test]
    fn semantic_spans_win_except_over_comments_and_strings() {
        // `Foo.Bar(x) // Baz`: tree-sitter sees Foo as a variable, Bar as a function.
        let syntax = vec![(0..3, Token::Variable), (3..4, Token::Punctuation), (4..7, Token::Function), (11..17, Token::Comment)];
        let semantic = vec![(0..3, Token::Type, false), (4..7, Token::ExtensionMethod, true), (8..9, Token::Parameter, false), (14..17, Token::Type, false)];
        let out = overlay(&syntax, &semantic);
        assert_eq!(out, vec![(0..3, Token::Type, false), (3..4, Token::Punctuation, false), (4..7, Token::ExtensionMethod, true), (8..9, Token::Parameter, false), (11..17, Token::Comment, false)]);
        // A token over part of a span splits it.
        let out = overlay(&[(0..10, Token::Variable)], &[(3..5, Token::Field, false)]);
        assert_eq!(out, vec![(0..3, Token::Variable, false), (3..5, Token::Field, false), (5..10, Token::Variable, false)]);
    }

    #[test]
    fn tokens_are_placed_in_the_text() {
        // Accents take two bytes, the emoji four (two UTF-16 units).
        let buffer = crate::core::buffer::Buffer::from_text("var été = 1;\nvar 😀a = été;\nx");
        let token = |line, start, length| SemanticToken { line, start, length, token: Token::Field, italic: false };
        let tokens = [token(0, 4, 3), token(1, 4, 2), token(1, 6, 1), token(1, 10, 3), token(1, 10, 1), token(1, 13, 90), token(2, 0, 1), token(2, 5, 1), token(9, 0, 1)];
        let spans = place(&tokens, &buffer.rope);
        let texts: Vec<String> = spans.iter().map(|(r, _, _)| buffer.rope.byte_slice(r.clone()).to_string()).collect();
        assert_eq!(texts, ["été", "😀", "a", "été", ";", "x"], "one per place, what is out of the text left out");
        // As the buffer converts the positions one by one.
        for t in &tokens[..4] {
            let (start, end) = (buffer.from_lsp(t.line, t.start), buffer.from_lsp(t.line, t.start + t.length));
            let range = buffer.rope.char_to_byte(start)..buffer.rope.char_to_byte(end);
            assert!(spans.iter().any(|(r, _, _)| *r == range), "{range:?}");
        }
    }

    #[test]
    fn spans_follow_the_edits() {
        let point = tree_sitter::Point { row: 0, column: 0 };
        let edit = |start: usize, old_end: usize, new_end: usize| InputEdit { start_byte: start, old_end_byte: old_end, new_end_byte: new_end, start_position: point, old_end_position: point, new_end_position: point };
        let mut spans = vec![(0..3, Token::Type, false), (10..13, Token::Field, false), (20..25, Token::Function, true)];
        follow_edit(&mut spans, &edit(5, 5, 7)); // two bytes typed between the first two
        assert_eq!(spans, vec![(0..3, Token::Type, false), (12..15, Token::Field, false), (22..27, Token::Function, true)]);
        follow_edit(&mut spans, &edit(13, 14, 13)); // a byte removed inside the field
        assert_eq!(spans, vec![(0..3, Token::Type, false), (21..26, Token::Function, true)]);
        follow_edit(&mut spans, &edit(3, 3, 4)); // typed right after a token: it stays
        assert_eq!(spans[0], (0..3, Token::Type, false));
    }
}
