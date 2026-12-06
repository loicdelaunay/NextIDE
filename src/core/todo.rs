//! TODO comments, as Rider's TODO window lists them: `TODO`, `FIXME`, `HACK`, `BUG`, `NOTE`
//! (configurable), case-insensitive, whole words, inside comments only. The comments come
//! from the tree-sitter grammar or NextIDE's lexer of the language; files of an unknown
//! language fall back to comment markers (`//`, `#`, `/*`, `<!--`, `--`…) on each line.

use super::syntax::{Language, Syntax, Token};
use ropey::Rope;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const DEFAULT_PATTERNS: &str = "TODO, FIXME, HACK, BUG, NOTE";

/// Largest file scanned (bigger ones are generated or minified).
const MAX_SIZE: u64 = 2 * 1024 * 1024;

/// The patterns of a setting ("TODO, FIXME"), without repeats or invalid words.
pub fn parse_patterns(text: &str) -> Vec<String> {
    let mut patterns: Vec<String> = Vec::new();
    for part in text.split([',', ';', ' ', '\n', '\t']) {
        let word = part.trim();
        if !word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') && !patterns.iter().any(|p| p.eq_ignore_ascii_case(word)) {
            patterns.push(word.to_string());
        }
    }
    patterns
}

/// A TODO comment found in a text: 0-based line, char column and length of the pattern, the
/// index of the pattern, and the comment's text from the pattern on.
#[derive(Debug, Clone, PartialEq)]
pub struct TodoMatch {
    pub line: usize,
    pub column: usize,
    pub length: usize,
    pub kind: usize,
    pub text: String,
    /// Byte range of the text in the source (pattern to the end of the comment's line).
    pub bytes: Range<usize>,
}

/// A TODO comment of the solution (1-based line, as the editor opens it).
#[derive(Debug, Clone, PartialEq)]
pub struct TodoItem {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub length: usize,
    /// The pattern as configured ("TODO").
    pub kind: String,
    pub text: String,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Byte ranges of the comments of `text`, from the language's grammar or lexer; `None` when
/// NextIDE has neither for the language.
pub fn comment_ranges(language: Language, text: &str) -> Option<Vec<Range<usize>>> {
    token_ranges(language, text, &[Token::Comment]).map(|spans| spans.into_iter().map(|(range, _)| range).collect())
}

/// Byte ranges of the tokens of the given kinds, adjacent pieces of the same kind merged.
pub fn token_ranges(language: Language, text: &str, kinds: &[Token]) -> Option<Vec<(Range<usize>, Token)>> {
    let mut syntax = Syntax::new(language)?;
    let rope = Rope::from_str(text);
    syntax.reparse(&rope);
    if !syntax.has_tree() {
        return None;
    }
    let mut ranges: Vec<(Range<usize>, Token)> = Vec::new();
    for (range, token) in syntax.highlights(&rope, 0..rope.len_bytes()) {
        if !kinds.contains(&token) {
            continue;
        }
        match ranges.last_mut() {
            Some((last, kind)) if *kind == token && last.end == range.start => last.end = range.end,
            _ => ranges.push((range, token)),
        }
    }
    Some(ranges)
}

/// Comments guessed from markers, for languages without a grammar: from a `//`, `/*`, `<!--`,
/// `--` or `#` (at the start of the line or after a space) to the end of its line, and lines
/// starting with `*` or `;` (block comment bodies, INI files).
pub fn heuristic_comment_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.trim_end_matches(['\n', '\r']).len();
        let body = &text[start..end];
        let trimmed = body.trim_start();
        let indent = body.len() - trimmed.len();
        let mut found = if trimmed.starts_with('*') || trimmed.starts_with(';') { Some(indent) } else { None };
        for marker in ["//", "/*", "<!--", "--", "#"] {
            let mut from = 0;
            while let Some(at) = body[from..].find(marker).map(|i| i + from) {
                let before = body[..at].chars().next_back();
                if marker != "#" || before.is_none_or(char::is_whitespace) {
                    found = Some(found.map_or(at, |f: usize| f.min(at)));
                    break;
                }
                from = at + marker.len();
            }
        }
        if let Some(at) = found {
            ranges.push(start + at..end);
        }
        start += line.len();
    }
    ranges
}

/// The first pattern found as a whole word (case-insensitive) in `segment`: byte offset,
/// pattern index, byte length.
fn find_pattern(segment: &str, patterns: &[String]) -> Option<(usize, usize, usize)> {
    let mut previous: Option<char> = None;
    for (at, c) in segment.char_indices() {
        if previous.is_none_or(|p| !is_word(p)) && is_word(c) {
            for (index, pattern) in patterns.iter().enumerate() {
                let end = at + pattern.len();
                if end <= segment.len() && segment.is_char_boundary(end) && segment[at..end].eq_ignore_ascii_case(pattern) && segment[end..].chars().next().is_none_or(|n| !is_word(n)) {
                    return Some((at, index, pattern.len()));
                }
            }
        }
        previous = Some(c);
    }
    None
}

/// The text of a TODO comment: from its pattern to the end of the line, without the closing
/// marker of a block comment.
fn comment_text(text: &str) -> String {
    let mut text = text.trim();
    for close in ["*/", "-->", "#}", "--}}", "*}"] {
        text = text.strip_suffix(close).unwrap_or(text).trim_end();
    }
    text.to_string()
}

/// The TODO comments of a text, at most one per line.
pub fn scan_text(text: &str, language: Language, patterns: &[String]) -> Vec<TodoMatch> {
    if patterns.is_empty() {
        return Vec::new();
    }
    // Most files have none: a quick look before parsing.
    let lower = text.to_ascii_lowercase();
    if !patterns.iter().any(|p| lower.contains(&p.to_ascii_lowercase())) {
        return Vec::new();
    }
    let ranges = comment_ranges(language, text).unwrap_or_else(|| heuristic_comment_ranges(text));
    let mut line_starts = vec![0usize];
    line_starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let line_of = |byte: usize| line_starts.partition_point(|s| *s <= byte) - 1;
    let mut matches: Vec<TodoMatch> = Vec::new();
    for range in ranges {
        let range = range.start.min(text.len())..range.end.min(text.len());
        // A block comment spans lines: each of its lines may hold a TODO.
        let mut start = range.start;
        while start < range.end {
            let line = line_of(start);
            let line_end = line_starts.get(line + 1).map(|s| s - 1).unwrap_or(text.len()).min(range.end);
            let segment = &text[start..line_end.max(start)];
            if let Some((at, kind, length)) = find_pattern(segment, patterns) {
                if !matches.iter().any(|m| m.line == line) {
                    let byte = start + at;
                    let column = text[line_starts[line]..byte].chars().count();
                    matches.push(TodoMatch { line, column, length: segment[at..at + length].chars().count(), kind, text: comment_text(&segment[at..]), bytes: byte..line_end.max(byte) });
                }
            }
            start = line_end + 1;
        }
    }
    matches.sort_by_key(|m| m.line);
    matches
}

fn skipped(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.ends_with(".min.js") || name.ends_with(".min.css") || name.ends_with(".lock") || name.ends_with(".sum") || name.ends_with(".svg") || name.ends_with("-lock.json") || name.ends_with(".designer.cs")
}

/// The TODO comments of one file on disk.
pub fn scan_file(path: &Path, patterns: &[String]) -> Vec<TodoItem> {
    if skipped(path) || !super::index::is_text_file(path) || std::fs::metadata(path).map(|m| m.len() > MAX_SIZE).unwrap_or(true) {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    items_of(path, &text, patterns)
}

/// The TODO comments of a text, as items of the file `path`.
pub fn items_of(path: &Path, text: &str, patterns: &[String]) -> Vec<TodoItem> {
    scan_text(text, Language::from_path(path), patterns)
        .into_iter()
        .map(|m| TodoItem { path: path.to_path_buf(), line: m.line + 1, column: m.column, length: m.length, kind: patterns[m.kind].clone(), text: m.text })
        .collect()
}

/// Every TODO comment under `root` (build output, `.git`, `node_modules`… skipped), by file
/// and line.
pub fn scan(root: &Path, patterns: &[String], cancel: &AtomicBool) -> Vec<TodoItem> {
    let files = super::index::source_files(root);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4);
    let chunk = files.len().div_ceil(threads).max(1);
    let mut items: Vec<TodoItem> = std::thread::scope(|scope| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let mut found = Vec::new();
                    for path in part {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        found.extend(scan_file(path, patterns));
                    }
                    found
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    items.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns() -> Vec<String> {
        parse_patterns(DEFAULT_PATTERNS)
    }

    #[test]
    fn patterns_are_parsed_without_repeats() {
        assert_eq!(parse_patterns("TODO, fixme;todo  HACK\nbad! ?"), ["TODO", "fixme", "HACK"]);
        assert_eq!(patterns(), ["TODO", "FIXME", "HACK", "BUG", "NOTE"]);
    }

    #[test]
    fn only_comments_are_scanned_in_known_languages() {
        let code = "class Todo {\n    // todo: rename this class\n    string s = \"TODO not a comment\";\n    /* FIXME: one\n       HACK two */\n    int todos; // TODOS is not a word match\n    /// <summary>NOTE: doc comments count</summary>\n}\n";
        let found = scan_text(code, Language::CSharp, &patterns());
        let shown: Vec<(usize, usize, &str, usize)> = found.iter().map(|m| (m.line, m.column, m.text.as_str(), m.kind)).collect();
        assert_eq!(shown, [(1, 7, "todo: rename this class", 0), (3, 7, "FIXME: one", 1), (4, 7, "HACK two", 2), (6, 17, "NOTE: doc comments count</summary>", 4)]);
        assert_eq!(found[0].length, 4);
        // A pattern inside an identifier or a string is not a TODO.
        assert!(scan_text("let todo_list = \"TODO\";\n", Language::Rust, &patterns()).is_empty());
        assert_eq!(scan_text("# TODO(alice): python\nx = 'FIXME'\n", Language::Python, &patterns()).len(), 1);
        assert_eq!(scan_text("<!-- BUG: markup -->\n<p>todo</p>\n", Language::Html, &patterns())[0].text, "BUG: markup");
    }

    #[test]
    fn unknown_languages_fall_back_to_comment_markers() {
        let text = "key = value ; TODO no\n; TODO ini comment\nREADME todo plain\necho hi # FIXME shell\nissue#TODO\n";
        let found = scan_text(text, Language::Plain, &patterns());
        let lines: Vec<usize> = found.iter().map(|m| m.line).collect();
        assert_eq!(lines, [1, 3]);
        assert_eq!(found[1].text, "FIXME shell");
        assert!(scan_text("nothing to see", Language::Plain, &patterns()).is_empty());
        assert!(scan_text("// TODO", Language::CSharp, &[]).is_empty());
    }

    #[test]
    fn files_of_a_folder_are_scanned_skipping_build_output() {
        let dir = super::super::db::tests::TempDir::new();
        std::fs::create_dir_all(dir.0.join("src")).unwrap();
        std::fs::create_dir_all(dir.0.join("obj")).unwrap();
        std::fs::write(dir.0.join("src/A.cs"), "// TODO: a\nclass A {}\n").unwrap();
        std::fs::write(dir.0.join("obj/B.cs"), "// TODO: generated\n").unwrap();
        std::fs::write(dir.0.join("main.rs"), "fn main() {}\n// FIXME: b\n").unwrap();
        let items = scan(&dir.0, &patterns(), &AtomicBool::new(false));
        let shown: Vec<(String, usize, &str)> = items.iter().map(|i| (i.path.file_name().unwrap().to_string_lossy().to_string(), i.line, i.kind.as_str())).collect();
        assert_eq!(shown, [("main.rs".to_string(), 2, "FIXME"), ("A.cs".to_string(), 1, "TODO")]);
    }
}
