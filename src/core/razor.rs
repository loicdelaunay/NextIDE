//! Razor (`.razor` components, `.cshtml` views): the document is split into markup and C#
//! (`@code { }`, `@{ }`, `@if (…) { <markup> }`, `@(expr)`, `@Model.Name`, directives,
//! `@* comments *@`, `@onclick` / `@bind-Value` attributes). The markup is coloured with the
//! HTML grammar (the C# blanked out), each piece of C# with the C# grammar (wrapped so that it
//! parses), components (PascalCase tags) as types. The structure lists the directives and the
//! members of `@code` / `@functions` blocks.

use super::syntax::{Language, Symbol, SymbolKind, Syntax, Token};
use ropey::Rope;
use std::ops::Range;

/// Directives written `@name …` at the start of a line.
pub const DIRECTIVES: &[&str] = &[
    "page", "using", "inject", "inherits", "model", "namespace", "attribute", "layout", "implements", "typeparam", "rendermode", "code", "functions", "section",
    "addTagHelper", "removeTagHelper", "tagHelperPrefix", "preservewhitespace",
];

/// Keywords that start a C# block in markup (`@if (…) { … }`).
const CONTROL: &[&str] = &["if", "for", "foreach", "while", "switch", "lock", "try", "do"];

const VOID_ELEMENTS: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr", "!doctype"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeKind {
    /// `@{ … }` and control blocks: statements.
    Statements,
    /// `@code { … }`, `@functions { … }`: class members.
    Members,
    /// `@Model.Name`, `@(a + b)`, attribute values of `@onclick="…"`.
    Expression,
    /// The rest of a directive's line (`@inject ILogger Log`), by directive.
    Directive(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    /// `@`, `@{`, `}`, `@(`, `)`, `@:`, `<text>`: Razor's own punctuation.
    Transition(Range<usize>),
    /// `@page`, `@code`…
    Directive(Range<usize>),
    /// `@* … *@`.
    Comment(Range<usize>),
    /// `@onclick`, `@bind-Value`, `@ref` in a tag.
    AttributeDirective(Range<usize>),
    /// C#; `holes` are the markup inside it (an element in an `@if` block).
    Code { range: Range<usize>, kind: CodeKind, holes: Vec<Range<usize>> },
}

#[derive(Clone, Copy, PartialEq)]
enum Until<'a> {
    End,
    /// The close tag of an element named so (nesting counted).
    CloseTag(&'a str),
    /// The `}` closing a markup block (`@section Name { … }`).
    Brace,
    /// The end of the line (`@:`).
    LineEnd,
}

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    out: Vec<Piece>,
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Splits a Razor document.
pub fn parse(text: &str) -> Vec<Piece> {
    let mut parser = Parser { s: text, b: text.as_bytes(), out: Vec::new() };
    parser.markup(0, Until::End);
    parser.out
}

impl<'a> Parser<'a> {
    fn word(&self, at: usize) -> &'a str {
        let mut end = at;
        while end < self.b.len() && is_ident(self.b[end]) {
            end += 1;
        }
        &self.s[at..end]
    }

    fn skip_ws(&self, mut at: usize) -> usize {
        while at < self.b.len() && self.b[at].is_ascii_whitespace() {
            at += 1;
        }
        at
    }

    fn line_start(&self, at: usize) -> bool {
        self.s[..at].rsplit('\n').next().is_some_and(|before| before.trim().is_empty())
    }

    fn line_end(&self, at: usize) -> usize {
        self.s[at..].find('\n').map(|e| at + e).unwrap_or(self.b.len())
    }

    /// The position after the `close` matching the `open` at `at` (C# strings and comments
    /// skipped).
    fn matching(&self, at: usize, open: u8, close: u8) -> usize {
        let mut depth = 0;
        let mut i = at;
        while i < self.b.len() {
            match self.b[i] {
                c if c == open => depth += 1,
                c if c == close => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                b'"' | b'\'' => i = self.skip_string(i) - 1,
                b'/' if self.b.get(i + 1) == Some(&b'/') => i = self.line_end(i).saturating_sub(1),
                b'/' if self.b.get(i + 1) == Some(&b'*') => i = self.s[i + 2..].find("*/").map(|e| i + 2 + e + 1).unwrap_or(self.b.len()),
                _ => {}
            }
            i += 1;
        }
        self.b.len()
    }

    /// The position after a C# string or character literal starting at `at`.
    fn skip_string(&self, at: usize) -> usize {
        let quote = self.b[at];
        let verbatim = at > 0 && self.b[at - 1] == b'@' && quote == b'"';
        let mut i = at + 1;
        while i < self.b.len() {
            let c = self.b[i];
            if verbatim {
                if c == b'"' {
                    if self.b.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    return i + 1;
                }
            } else if c == b'\\' {
                i += 2;
                continue;
            } else if c == quote {
                return i + 1;
            } else if c == b'\n' {
                return i;
            }
            i += 1;
        }
        self.b.len()
    }

    /// Markup from `at` to the end condition; returns the position after it.
    fn markup(&mut self, at: usize, until: Until) -> usize {
        let mut i = at;
        let mut depth = 0usize;
        let mut braces = 0usize;
        let mut in_tag = false;
        let mut quote: Option<u8> = None;
        while i < self.b.len() {
            let c = self.b[i];
            if until == Until::LineEnd && c == b'\n' {
                return i;
            }
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                } else if c == b'@' {
                    i = self.transition(i, in_tag);
                    continue;
                }
                i += 1;
                continue;
            }
            match c {
                b'@' => {
                    i = self.transition(i, in_tag);
                    continue;
                }
                b'<' if !in_tag => {
                    if self.s[i..].starts_with("<!--") {
                        i = self.s[i..].find("-->").map(|e| i + e + 3).unwrap_or(self.b.len());
                        continue;
                    }
                    let closing = self.b.get(i + 1) == Some(&b'/');
                    let name_at = i + 1 + usize::from(closing);
                    if self.b.get(name_at).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'!') {
                        let name = self.tag_name(name_at);
                        if let Until::CloseTag(wanted) = until {
                            if name.eq_ignore_ascii_case(wanted) {
                                if closing {
                                    depth = depth.saturating_sub(1);
                                    if depth == 0 {
                                        let end = self.s[i..].find('>').map(|e| i + e + 1).unwrap_or(self.b.len());
                                        if name == "text" {
                                            self.out.push(Piece::Transition(i..end));
                                        }
                                        return end;
                                    }
                                } else {
                                    depth += 1;
                                }
                            }
                        }
                        if name == "text" && matches!(until, Until::CloseTag("text")) {
                            let end = self.s[i..].find('>').map(|e| i + e + 1).unwrap_or(self.b.len());
                            self.out.push(Piece::Transition(i..end));
                            i = end;
                            continue;
                        }
                        in_tag = true;
                        i = name_at + name.len();
                        continue;
                    }
                }
                b'>' if in_tag => {
                    in_tag = false;
                    // A self-closing or void element closes the element markup started at.
                    if let Until::CloseTag(wanted) = until {
                        let self_closing = i > 0 && self.b[i - 1] == b'/';
                        if depth == 1 && (self_closing || VOID_ELEMENTS.contains(&wanted.to_ascii_lowercase().as_str())) {
                            return i + 1;
                        }
                    }
                }
                b'"' | b'\'' if in_tag => quote = Some(c),
                b'{' if until == Until::Brace => braces += 1,
                b'}' if until == Until::Brace => {
                    if braces == 0 {
                        return i;
                    }
                    braces -= 1;
                }
                _ => {}
            }
            i += 1;
        }
        self.b.len()
    }

    fn tag_name(&self, at: usize) -> &'a str {
        let mut end = at;
        while end < self.b.len() && (self.b[end].is_ascii_alphanumeric() || matches!(self.b[end], b'-' | b'_' | b':' | b'.' | b'!')) {
            end += 1;
        }
        &self.s[at..end]
    }

    /// A `@` in markup at `at`; returns the position after what it starts.
    fn transition(&mut self, at: usize, in_tag: bool) -> usize {
        let next = self.b.get(at + 1).copied().unwrap_or(b' ');
        // An e-mail address (`name@example.com`) or `@@`.
        if at > 0 && is_ident(self.b[at - 1]) {
            return at + 1;
        }
        match next {
            b'@' => at + 2,
            b'*' => {
                let end = self.s[at + 2..].find("*@").map(|e| at + 2 + e + 2).unwrap_or(self.b.len());
                self.out.push(Piece::Comment(at..end));
                end
            }
            b'{' => {
                self.out.push(Piece::Transition(at..at + 2));
                self.code_block(at + 1, CodeKind::Statements)
            }
            b'(' => {
                self.out.push(Piece::Transition(at..at + 2));
                let end = self.matching(at + 1, b'(', b')');
                let inner_end = end.saturating_sub(1).max(at + 2);
                self.out.push(Piece::Code { range: at + 2..inner_end, kind: CodeKind::Expression, holes: vec![] });
                if end > inner_end {
                    self.out.push(Piece::Transition(inner_end..end));
                }
                end
            }
            c if is_ident_start(c) => {
                let word = self.word(at + 1);
                let after = at + 1 + word.len();
                if in_tag {
                    // `@onclick="…"`, `@bind-Value:event="…"`, `@ref`, `@key`.
                    let mut end = after;
                    while end < self.b.len() && (is_ident(self.b[end]) || matches!(self.b[end], b'-' | b':')) {
                        end += 1;
                    }
                    self.out.push(Piece::AttributeDirective(at..end));
                    let value = self.skip_ws(end);
                    if self.b.get(value) == Some(&b'=') {
                        let open = self.skip_ws(value + 1);
                        if let Some(&q) = self.b.get(open).filter(|q| **q == b'"' || **q == b'\'') {
                            let close = self.s[open + 1..].find(q as char).map(|e| open + 1 + e).unwrap_or(self.b.len());
                            let inner = &self.s[open + 1..close];
                            // A value starting with @ is an expression of its own (`@onclick="@(() => x++)"`).
                            if inner.trim_start().starts_with('@') {
                                let first = open + 1 + (inner.len() - inner.trim_start().len());
                                self.transition(first, false);
                            } else if !inner.trim().is_empty() {
                                self.out.push(Piece::Code { range: open + 1..close, kind: CodeKind::Expression, holes: vec![] });
                            }
                            return (close + 1).min(self.b.len());
                        }
                    }
                    return end;
                }
                if let Some(directive) = DIRECTIVES.iter().find(|d| **d == word).filter(|_| self.line_start(at)) {
                    self.out.push(Piece::Directive(at..after));
                    return self.directive(directive, after);
                }
                if CONTROL.contains(&word) || (word == "using" && self.b.get(self.skip_ws(after)) == Some(&b'(')) {
                    self.out.push(Piece::Transition(at..at + 1));
                    return self.control(at + 1);
                }
                self.out.push(Piece::Transition(at..at + 1));
                let end = self.implicit_expression(at + 1);
                self.out.push(Piece::Code { range: at + 1..end, kind: CodeKind::Expression, holes: vec![] });
                end
            }
            _ => at + 1,
        }
    }

    fn directive(&mut self, name: &'static str, after: usize) -> usize {
        match name {
            "code" | "functions" => {
                let open = self.skip_ws(after);
                if self.b.get(open) != Some(&b'{') {
                    return after;
                }
                self.code_block(open, CodeKind::Members)
            }
            "section" => {
                let name_at = self.skip_ws(after);
                let section = self.word(name_at);
                if !section.is_empty() {
                    self.out.push(Piece::Code { range: name_at..name_at + section.len(), kind: CodeKind::Directive("section"), holes: vec![] });
                }
                let open = self.skip_ws(name_at + section.len());
                if self.b.get(open) != Some(&b'{') {
                    return open;
                }
                self.out.push(Piece::Transition(open..open + 1));
                let close = self.markup(open + 1, Until::Brace);
                if close < self.b.len() {
                    self.out.push(Piece::Transition(close..close + 1));
                    return close + 1;
                }
                close
            }
            _ => {
                let end = self.line_end(after);
                let start = self.skip_ws(after).min(end);
                let text_end = start + self.s[start..end].trim_end().len();
                if text_end > start {
                    self.out.push(Piece::Code { range: start..text_end, kind: CodeKind::Directive(name), holes: vec![] });
                }
                end
            }
        }
    }

    /// `@if (…) { … } else { … }`, `@foreach…`, `@try … catch … finally`, `@do { } while (…);`
    fn control(&mut self, start: usize) -> usize {
        let mut i = start;
        let mut holes = Vec::new();
        loop {
            // The header, up to the block.
            while i < self.b.len() && self.b[i] != b'{' {
                match self.b[i] {
                    b'(' => i = self.matching(i, b'(', b')'),
                    b'"' | b'\'' => i = self.skip_string(i),
                    b'\n' if self.s[start..i].trim().is_empty() => break,
                    _ => i += 1,
                }
            }
            if i >= self.b.len() {
                break;
            }
            let (end, mut inner) = self.statements(i);
            holes.append(&mut inner);
            i = end;
            let next = self.skip_ws(i);
            let word = self.word(next);
            if matches!(word, "else" | "catch" | "finally") {
                i = next;
                continue;
            }
            if word == "while" && self.word(start) == "do" {
                let close = self.s[next..].find(';').map(|e| next + e + 1).unwrap_or(self.b.len());
                i = close;
            }
            break;
        }
        self.out.push(Piece::Code { range: start..i, kind: CodeKind::Statements, holes });
        i
    }

    /// `{ … }` of C# from the `{` at `open`; pushes the code and its braces.
    fn code_block(&mut self, open: usize, kind: CodeKind) -> usize {
        if kind == CodeKind::Members {
            self.out.push(Piece::Transition(open..open + 1));
        }
        let (end, holes) = self.statements(open);
        let inner_end = if end > open + 1 && self.b.get(end - 1) == Some(&b'}') { end - 1 } else { end };
        self.out.push(Piece::Code { range: open + 1..inner_end, kind, holes });
        if inner_end < end {
            self.out.push(Piece::Transition(inner_end..end));
        }
        end
    }

    /// C# statements from the `{` at `open` to its `}`; markup found at the start of a
    /// statement (`<p>…</p>`, `@:text`, `<text>…</text>`) is returned as holes.
    fn statements(&mut self, open: usize) -> (usize, Vec<Range<usize>>) {
        let mut holes = Vec::new();
        let mut depth = 0usize;
        let mut statement_start = true;
        let mut i = open;
        while i < self.b.len() {
            let c = self.b[i];
            match c {
                b'{' => {
                    depth += 1;
                    statement_start = true;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return (i + 1, holes);
                    }
                    statement_start = true;
                }
                // `case X:` and labels: markup may follow.
                b';' | b':' => statement_start = true,
                b'"' | b'\'' => {
                    i = self.skip_string(i);
                    statement_start = false;
                    continue;
                }
                b'/' if self.b.get(i + 1) == Some(&b'/') => {
                    i = self.line_end(i);
                    continue;
                }
                b'/' if self.b.get(i + 1) == Some(&b'*') => {
                    i = self.s[i + 2..].find("*/").map(|e| i + 2 + e + 2).unwrap_or(self.b.len());
                    continue;
                }
                b'@' if self.b.get(i + 1) == Some(&b':') => {
                    self.out.push(Piece::Transition(i..i + 2));
                    let end = self.markup(i + 2, Until::LineEnd);
                    holes.push(i + 2..end);
                    i = end;
                    statement_start = true;
                    continue;
                }
                b'@' if self.b.get(i + 1) == Some(&b'*') => {
                    let end = self.s[i + 2..].find("*@").map(|e| i + 2 + e + 2).unwrap_or(self.b.len());
                    self.out.push(Piece::Comment(i..end));
                    holes.push(i..end);
                    i = end;
                    continue;
                }
                // `@<p>…</p>`: a markup lambda (RenderFragment).
                b'@' if self.b.get(i + 1) == Some(&b'<') => {
                    self.out.push(Piece::Transition(i..i + 1));
                    let name = self.tag_name(i + 2);
                    let end = self.markup(i + 1, Until::CloseTag(if name.is_empty() { "div" } else { name }));
                    holes.push(i + 1..end);
                    i = end;
                    continue;
                }
                b'<' if statement_start && self.b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic()) => {
                    let name = self.tag_name(i + 1);
                    let end = self.markup(i, Until::CloseTag(name));
                    if name == "text" {
                        // The <text> tags themselves are not markup.
                        holes.push(i..end);
                    } else {
                        holes.push(i..end);
                    }
                    i = end;
                    statement_start = true;
                    continue;
                }
                c if c.is_ascii_whitespace() => {}
                _ => statement_start = false,
            }
            i += 1;
        }
        (self.b.len(), holes)
    }

    /// `Model.Items[0].Name`, `DateTime.Now.ToString("t")`, `await LoadAsync()`.
    fn implicit_expression(&self, start: usize) -> usize {
        let mut i = start;
        if self.word(i) == "await" {
            i = self.skip_ws(i + 5);
        }
        loop {
            let word = self.word(i);
            if word.is_empty() {
                break;
            }
            i += word.len();
            loop {
                match self.b.get(i) {
                    Some(b'(') => i = self.matching(i, b'(', b')'),
                    Some(b'[') => i = self.matching(i, b'[', b']'),
                    _ => break,
                }
            }
            let dot = if self.s[i..].starts_with("?.") { 2 } else if self.s[i..].starts_with('.') || self.s[i..].starts_with('!') && self.s[i + 1..].starts_with('.') { if self.b[i] == b'!' { 2 } else { 1 } } else { 0 };
            if dot > 0 && self.b.get(i + dot).is_some_and(|c| is_ident_start(*c)) {
                i += dot;
                continue;
            }
            break;
        }
        i.max(start)
    }
}

/// Byte classes of a document: markup or not.
fn markup_mask(text: &str, pieces: &[Piece]) -> Vec<bool> {
    let mut mask = vec![true; text.len()];
    let mut set = |range: &Range<usize>, value: bool| {
        for m in &mut mask[range.start.min(text.len())..range.end.min(text.len())] {
            *m = value;
        }
    };
    let mut codes: Vec<&Piece> = pieces.iter().filter(|p| matches!(p, Piece::Code { .. })).collect();
    // Outer blocks first: their holes are markup again, the code inside the holes comes after.
    codes.sort_by_key(|p| match p {
        Piece::Code { range, .. } => std::cmp::Reverse(range.len()),
        _ => std::cmp::Reverse(0),
    });
    for piece in codes {
        if let Piece::Code { range, holes, .. } = piece {
            set(range, false);
            for hole in holes {
                set(hole, true);
            }
        }
    }
    for piece in pieces {
        match piece {
            Piece::Transition(r) | Piece::Directive(r) | Piece::Comment(r) | Piece::AttributeDirective(r) => set(r, false),
            Piece::Code { .. } => {}
        }
    }
    mask
}

/// `text` with every byte where `keep` is false replaced by a space (line breaks kept).
fn blank(text: &str, keep: impl Fn(usize) -> bool) -> String {
    let bytes: Vec<u8> = text.bytes().enumerate().map(|(i, b)| if keep(i) || b == b'\n' { b } else { b' ' }).collect();
    // Ranges always start and end on ASCII delimiters, so the result is valid UTF-8; be safe.
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn highlight(language: Language, source: &str) -> Vec<(Range<usize>, Token)> {
    let Some(mut syntax) = Syntax::new(language) else { return vec![] };
    let rope = Rope::from_str(source);
    syntax.reparse(&rope);
    syntax.highlights(&rope, 0..rope.len_bytes())
}

/// The C# around a piece of code so that it parses: (before, after).
fn wrapper(kind: CodeKind) -> (&'static str, &'static str) {
    match kind {
        CodeKind::Statements => ("class __R{void __M(){", "\n}}"),
        CodeKind::Members => ("class __R{", "\n}"),
        CodeKind::Expression | CodeKind::Directive("page" | "rendermode" | "preservewhitespace" | "addTagHelper" | "removeTagHelper" | "tagHelperPrefix") => ("class __R{object __M()=>", ";}"),
        CodeKind::Directive("inject") => ("class __R{", ";}"),
        CodeKind::Directive("using") => ("using ", ";"),
        CodeKind::Directive("namespace") => ("namespace ", ";"),
        CodeKind::Directive("attribute") => ("", "class __R{}"),
        CodeKind::Directive("typeparam") => ("class __R<", ">{}"),
        CodeKind::Directive("section") => ("class __R{void ", "(){}}"),
        CodeKind::Directive(_) => ("class __R:", "{}"),
    }
}

/// The colours of a Razor document.
pub fn tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let pieces = parse(text);
    let mask = markup_mask(text, &pieces);
    let mut out: Vec<(Range<usize>, Token)> = Vec::new();

    // Markup, with the C# blanked out; components (PascalCase tags) as types.
    let html = blank(text, |i| mask[i]);
    for (range, token) in highlight(Language::Html, &html) {
        if !mask.get(range.start).copied().unwrap_or(false) {
            continue;
        }
        let token = if token == Token::Tag && text[range.clone()].starts_with(|c: char| c.is_ascii_uppercase()) { Token::Type } else { token };
        out.push((range, token));
    }

    // Razor's own punctuation and comments, never C# (computed once: checked per byte below).
    let mut razor_mask = vec![false; text.len()];
    for piece in &pieces {
        if let Piece::Transition(r) | Piece::Comment(r) = piece {
            for m in &mut razor_mask[r.start.min(text.len())..r.end.min(text.len())] {
                *m = true;
            }
        }
    }
    // Every piece of C#, wrapped so that it parses, its markup holes blanked.
    let mut blocks = 0;
    for piece in &pieces {
        match piece {
            Piece::Transition(r) | Piece::Directive(r) | Piece::AttributeDirective(r) => out.push((r.clone(), Token::Keyword)),
            Piece::Comment(r) => out.push((r.clone(), Token::Comment)),
            Piece::Code { range, kind, holes } => {
                blocks += 1;
                if range.is_empty() {
                    continue;
                }
                let inside = |i: usize| !mask[i] && !razor_mask[i] && !holes.iter().any(|h| h.contains(&i));
                let body = blank(&text[range.clone()], |i| inside(range.start + i));
                let (before, after) = wrapper(*kind);
                if blocks > 400 && *kind == CodeKind::Expression {
                    // Very long views: simple expressions are coloured as one variable.
                    out.push((range.clone(), Token::Variable));
                    continue;
                }
                let source = format!("{before}{body}{after}");
                for (r, token) in highlight(Language::CSharp, &source) {
                    if r.start < before.len() || r.end > before.len() + body.len() {
                        continue;
                    }
                    let (start, end) = (r.start - before.len() + range.start, r.end - before.len() + range.start);
                    if (start..end).any(|i| !inside(i)) {
                        continue;
                    }
                    out.push((start..end, token));
                }
            }
        }
    }
    out.sort_by_key(|(r, _)| (r.start, std::cmp::Reverse(r.end)));
    // Non-overlapping, earliest first.
    let mut flat: Vec<(Range<usize>, Token)> = Vec::with_capacity(out.len());
    for (range, token) in out {
        if flat.last().is_some_and(|(last, _)| last.end > range.start) {
            continue;
        }
        flat.push((range, token));
    }
    flat
}

/// The structure of a Razor document: its directives and the members of its code blocks.
pub fn symbols(text: &str) -> Vec<Symbol> {
    let pieces = parse(text);
    let position = |at: usize| {
        let before = &text[..at];
        let line = before.matches('\n').count() + 1;
        let column = at - before.rfind('\n').map(|i| i + 1).unwrap_or(0) + 1;
        (line, column)
    };
    let mut out = Vec::new();
    let mut directive: Option<(Range<usize>, String)> = None;
    for piece in &pieces {
        match piece {
            Piece::Directive(range) => {
                let name = text[range.start + 1..range.end].to_string();
                directive = Some((range.clone(), name.clone()));
                if matches!(name.as_str(), "code" | "functions") {
                    let (line, column) = position(range.start);
                    out.push(Symbol { name: format!("@{name}"), kind: SymbolKind::Module, container: String::new(), line, column, depth: 0 });
                }
            }
            Piece::Code { range, kind: CodeKind::Directive(name), .. } => {
                if let Some((at, _)) = directive.take() {
                    let (line, column) = position(at.start);
                    let kind = if *name == "section" { SymbolKind::Module } else { SymbolKind::Constant };
                    out.push(Symbol { name: format!("@{name} {}", &text[range.clone()]), kind, container: String::new(), line, column, depth: 0 });
                }
            }
            Piece::Code { range, kind: CodeKind::Members, holes } => {
                let (start_line, start_column) = position(range.start);
                let body = blank(&text[range.clone()], |i| !holes.iter().any(|h| h.contains(&(range.start + i))));
                let source = format!("class __R{{\n{body}\n}}");
                for symbol in super::syntax::extract_symbols(Language::CSharp, &source) {
                    if symbol.name == "__R" && symbol.depth == 0 {
                        continue;
                    }
                    let line = start_line + symbol.line - 2;
                    let column = if symbol.line == 2 { start_column + symbol.column - 1 } else { symbol.column };
                    let container = symbol.container.trim_start_matches("__R").trim_start_matches('.').to_string();
                    out.push(Symbol { line, column, depth: symbol.depth, container, ..symbol });
                }
            }
            _ => {}
        }
    }
    out.sort_by_key(|s| (s.line, s.column));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const COUNTER: &str = r#"@page "/counter"
@using System.Globalization
@inject ILogger<Counter> Logger
@rendermode InteractiveServer

<PageTitle>Counter</PageTitle>

<h1 class="title">Counter</h1>
@* The current value *@
<p role="status">Current count: @currentCount at @DateTime.Now.ToString("t")</p>

<button class="btn" @onclick="IncrementCount">Click me</button>
<input @bind-Value="name" @bind-Value:event="oninput" />

@if (currentCount > 3)
{
    <p>Big: @(currentCount * 2)</p>
}
else
{
    @:Small @currentCount
}

<ul>
@foreach (var item in items)
{
    <li @key="item">@item.Name</li>
}
</ul>
<a href="mailto:me@example.com">mail</a>

@code {
    private int currentCount = 0;
    private string name = "";
    private List<Item> items = new();

    private void IncrementCount()
    {
        currentCount++;
        Logger.LogInformation("Clicked {Count}", currentCount);
    }

    public record Item(string Name);
}
"#;

    fn token_of(tokens: &[(Range<usize>, Token)], text: &str, needle: &str, nth: usize) -> Option<Token> {
        let at = text.match_indices(needle).nth(nth)?.0;
        tokens.iter().find(|(r, _)| r.start <= at && at < r.end).map(|(_, t)| *t)
    }

    #[test]
    fn component_pieces() {
        let pieces = parse(COUNTER);
        let directives: Vec<&str> = pieces.iter().filter_map(|p| if let Piece::Directive(r) = p { Some(&COUNTER[r.clone()]) } else { None }).collect();
        assert_eq!(directives, ["@page", "@using", "@inject", "@rendermode", "@code"]);
        let attributes: Vec<&str> = pieces.iter().filter_map(|p| if let Piece::AttributeDirective(r) = p { Some(&COUNTER[r.clone()]) } else { None }).collect();
        assert_eq!(attributes, ["@onclick", "@bind-Value", "@bind-Value:event", "@key"]);
        let expressions: Vec<&str> = pieces.iter().filter_map(|p| if let Piece::Code { range, kind: CodeKind::Expression, .. } = p { Some(&COUNTER[range.clone()]) } else { None }).collect();
        assert!(expressions.contains(&"currentCount") && expressions.contains(&"DateTime.Now.ToString(\"t\")") && expressions.contains(&"currentCount * 2") && expressions.contains(&"item.Name") && expressions.contains(&"IncrementCount"));
        assert!(!expressions.iter().any(|e| e.contains("example")), "an e-mail address is not code");
        // The @if block holds its markup as holes, else included.
        let control = pieces.iter().find_map(|p| if let Piece::Code { range, kind: CodeKind::Statements, holes } = p { COUNTER[range.clone()].starts_with("if").then(|| (range.clone(), holes.clone())) } else { None }).unwrap();
        assert!(COUNTER[control.0.clone()].contains("else"));
        assert_eq!(control.1.iter().map(|h| COUNTER[h.clone()].trim()).collect::<Vec<_>>(), ["<p>Big: @(currentCount * 2)</p>", "Small @currentCount"]);
        let members = pieces.iter().find_map(|p| if let Piece::Code { range, kind: CodeKind::Members, .. } = p { Some(&COUNTER[range.clone()]) } else { None }).unwrap();
        assert!(members.trim_start().starts_with("private int currentCount") && members.trim_end().ends_with("public record Item(string Name);"));
    }

    #[test]
    fn component_colours() {
        let t = tokens(COUNTER);
        assert_eq!(token_of(&t, COUNTER, "@page", 0), Some(Token::Keyword));
        assert_eq!(token_of(&t, COUNTER, "\"/counter\"", 0), Some(Token::String));
        assert_eq!(token_of(&t, COUNTER, "PageTitle", 0), Some(Token::Type), "a component");
        assert_eq!(token_of(&t, COUNTER, "h1", 0), Some(Token::Tag));
        assert_eq!(token_of(&t, COUNTER, "@* The", 0), Some(Token::Comment));
        assert_eq!(token_of(&t, COUNTER, "@onclick", 0), Some(Token::Keyword));
        assert_eq!(token_of(&t, COUNTER, "private", 0), Some(Token::Keyword), "C# of @code");
        assert_eq!(token_of(&t, COUNTER, "\"Clicked {Count}\"", 0), Some(Token::String));
        assert_eq!(token_of(&t, COUNTER, "var", 0), Some(Token::Keyword), "C# of @foreach");
        assert_eq!(token_of(&t, COUNTER, "class=\"btn\"", 0).or(token_of(&t, COUNTER, "class", 1)), Some(Token::Attribute));
        assert_ne!(token_of(&t, COUNTER, "Click me", 0), Some(Token::Keyword), "text stays markup");
        for window in t.windows(2) {
            assert!(window[0].0.end <= window[1].0.start, "sorted, non-overlapping");
        }
    }

    #[test]
    fn component_structure() {
        let symbols = symbols(COUNTER);
        let names: Vec<(String, SymbolKind)> = symbols.iter().map(|s| (s.name.clone(), s.kind)).collect();
        assert!(names.contains(&("@page \"/counter\"".to_string(), SymbolKind::Constant)));
        assert!(names.contains(&("@inject ILogger<Counter> Logger".to_string(), SymbolKind::Constant)));
        assert!(names.contains(&("@code".to_string(), SymbolKind::Module)));
        let increment = symbols.iter().find(|s| s.name == "IncrementCount").expect("member of @code");
        assert_eq!(increment.kind, SymbolKind::Method);
        assert_eq!(COUNTER.lines().nth(increment.line - 1).map(|l| l.trim_start().starts_with("private void IncrementCount")), Some(true));
        assert!(symbols.iter().any(|s| s.name == "currentCount" && s.kind == SymbolKind::Field));
        assert!(symbols.iter().any(|s| s.name == "Item"));
    }

    #[test]
    fn mvc_view_with_sections_and_text_tags() {
        let view = r#"@model ShopViewModel
@{
    ViewData["Title"] = "Shop";
    var total = Model.Items.Sum(i => i.Price);
}
<h2>@ViewData["Title"]</h2>
@section Scripts {
    <script src="~/js/shop.js"></script>
}
@{ <text>Total: @total</text> }
@switch (Model.State)
{
    case State.Open:
        <span>open</span>
        break;
}
"#;
        let pieces = parse(view);
        assert!(pieces.iter().any(|p| matches!(p, Piece::Code { range, kind: CodeKind::Directive("model"), .. } if &view[range.clone()] == "ShopViewModel")));
        assert!(pieces.iter().any(|p| matches!(p, Piece::Code { range, kind: CodeKind::Expression, .. } if &view[range.clone()] == "ViewData[\"Title\"]")));
        let t = tokens(view);
        assert_eq!(token_of(&t, view, "var", 0), Some(Token::Keyword));
        assert_eq!(token_of(&t, view, "script", 0), Some(Token::Tag), "markup of a section");
        assert_eq!(token_of(&t, view, "<text>", 0), Some(Token::Keyword), "text tags are Razor's");
        assert_eq!(token_of(&t, view, "span", 0), Some(Token::Tag), "markup in a switch case");
        assert_eq!(token_of(&t, view, "break", 0), Some(Token::Keyword));
        let symbols = symbols(view);
        assert!(symbols.iter().any(|s| s.name == "@model ShopViewModel"));
        assert!(symbols.iter().any(|s| s.name == "@section Scripts" && s.kind == SymbolKind::Module));
    }
}
