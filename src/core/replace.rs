//! Find and replace: the matching options of the find bar and of Find in files (match case,
//! whole word, regular expression), replacement templates with `$1` / `${name}` groups, and
//! the replacement of occurrences found by a search, checked again against the current text
//! (in a buffer or in a file on disk, whose byte order mark and line endings are kept).

use super::index::TextSearchOptions;
use std::ops::Range;
use std::path::Path;

/// A compiled query.
#[derive(Debug, Clone)]
pub struct Matcher {
    regex: regex::Regex,
    whole_word: bool,
    /// The query is a regular expression: `$1` and `${name}` in replacements are its groups.
    groups: bool,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The byte index after the char at `at`.
fn next_char(text: &str, at: usize) -> usize {
    at + text[at..].chars().next().map(char::len_utf8).unwrap_or(1)
}

/// A match is a whole word when it does not continue a word on either side (a side that
/// starts or ends with punctuation always is: `+x` is found in ` +x`).
fn is_whole_word(text: &str, range: &Range<usize>) -> bool {
    let matched = &text[range.clone()];
    let joins = |outside: Option<char>, inside: Option<char>| outside.is_some_and(is_word) && inside.is_some_and(is_word);
    !joins(text[..range.start].chars().next_back(), matched.chars().next()) && !joins(text[range.end..].chars().next(), matched.chars().next_back())
}

impl Matcher {
    /// An invalid regular expression gives its error, in short.
    pub fn new(query: &str, options: TextSearchOptions) -> Result<Self, String> {
        if query.is_empty() {
            return Err("Nothing to find".into());
        }
        let pattern = if options.regex { query.to_string() } else { regex::escape(query) };
        let regex = regex::RegexBuilder::new(&pattern)
            .case_insensitive(!options.match_case)
            .multi_line(true)
            .size_limit(1 << 24)
            .build()
            .map_err(|error| {
                let text = error.to_string();
                let short = text.lines().rev().find_map(|l| l.trim().strip_prefix("error: ")).unwrap_or(text.lines().last().unwrap_or("invalid pattern")).to_string();
                format!("Invalid regular expression: {short}")
            })?;
        Ok(Self { regex, whole_word: options.whole_word, groups: options.regex })
    }

    /// The first match that starts at or after byte `from` and ends by byte `end`. Empty
    /// matches (`x*`, `^`) are never returned.
    pub fn find_at(&self, text: &str, from: usize, end: usize) -> Option<Range<usize>> {
        let end = end.min(text.len());
        let mut at = from;
        while at <= end {
            let found = self.regex.find_at(text, at)?.range();
            if found.end > end {
                return None;
            }
            if !found.is_empty() && (!self.whole_word || is_whole_word(text, &found)) {
                return Some(found);
            }
            if found.start >= text.len() {
                return None;
            }
            at = next_char(text, found.start);
        }
        None
    }

    /// Every match inside `within` (byte ranges), at most `limit`.
    pub fn find_all(&self, text: &str, within: Range<usize>, limit: usize) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        let mut at = within.start;
        while found.len() < limit {
            let Some(range) = self.find_at(text, at, within.end) else { break };
            at = range.end;
            found.push(range);
        }
        found
    }

    /// What replaces a match of this matcher (`range` in `text`): with a regular expression,
    /// the template's `$0`, `$1`, `${name}`, `$$`, `\n`, `\t` expanded; otherwise the template
    /// as it is.
    pub fn replacement(&self, text: &str, range: Range<usize>, template: &str) -> String {
        if !self.groups {
            return template.to_string();
        }
        let captures = self.regex.captures_at(text, range.start).filter(|c| c.get(0).map(|m| m.range()) == Some(range.clone()));
        let group = |name: &str| -> String {
            let Some(captures) = &captures else { return if name == "0" { text[range.clone()].to_string() } else { String::new() } };
            let found = match name.parse::<usize>() {
                Ok(index) => captures.get(index),
                Err(_) => captures.name(name),
            };
            found.map(|m| m.as_str().to_string()).unwrap_or_default()
        };
        expand(template, &group)
    }

    /// The edits that replace every match inside `within` (byte ranges and their new text).
    pub fn replace_all(&self, text: &str, within: Range<usize>, template: &str) -> Vec<(Range<usize>, String)> {
        self.find_all(text, within, usize::MAX).into_iter().map(|range| (range.clone(), self.replacement(text, range, template))).collect()
    }
}

/// Expands a regular-expression replacement template. `$12` is group 12 (digits are read
/// greedily, `$1a` is group 1 then `a`), `$name` and `${name}` a named group, `$$` a dollar.
fn expand(template: &str, group: &dyn Fn(&str) -> String) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len());
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        match c {
            '$' if index + 1 < chars.len() => {
                let next = chars[index + 1];
                if next == '$' {
                    out.push('$');
                    index += 2;
                } else if next == '{' {
                    match chars[index + 2..].iter().position(|c| *c == '}') {
                        Some(close) => {
                            let name: String = chars[index + 2..index + 2 + close].iter().collect();
                            out.push_str(&group(&name));
                            index += close + 3;
                        }
                        None => {
                            out.push('$');
                            index += 1;
                        }
                    }
                } else if next.is_ascii_digit() {
                    let digits: String = chars[index + 1..].iter().take_while(|c| c.is_ascii_digit()).collect();
                    out.push_str(&group(&digits));
                    index += 1 + digits.len();
                } else if next.is_alphabetic() || next == '_' {
                    let name: String = chars[index + 1..].iter().take_while(|c| c.is_alphanumeric() || **c == '_').collect();
                    out.push_str(&group(&name));
                    index += 1 + name.chars().count();
                } else {
                    out.push('$');
                    index += 1;
                }
            }
            '\\' if index + 1 < chars.len() => {
                match chars[index + 1] {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                index += 2;
            }
            _ => {
                out.push(c);
                index += 1;
            }
        }
    }
    out
}

/// An occurrence found by Find in files: 1-based line, 0-based char column and length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Occurrence {
    pub line: usize,
    pub column: usize,
    pub length: usize,
}

/// A replacement in a line: 0-based line, char columns, new text.
#[derive(Debug, Clone, PartialEq)]
pub struct LineEdit {
    pub line: usize,
    pub columns: Range<usize>,
    pub text: String,
}

/// The edits replacing `occurrences`, each checked again in the current text of its line
/// (`line_text`, 0-based, without the line break): an occurrence the matcher no longer finds
/// at its place (the file changed since the search) is left alone. Returns the edits in
/// order and the number of occurrences skipped.
pub fn plan(occurrences: &[Occurrence], line_text: &dyn Fn(usize) -> Option<String>, matcher: &Matcher, template: &str) -> (Vec<LineEdit>, usize) {
    let mut sorted = occurrences.to_vec();
    sorted.sort_by_key(|o| (o.line, o.column));
    sorted.dedup();
    let mut edits: Vec<LineEdit> = Vec::new();
    let mut skipped = 0;
    let mut cached: Option<(usize, String)> = None;
    for occurrence in sorted {
        let line = occurrence.line.saturating_sub(1);
        if cached.as_ref().map(|c| c.0) != Some(line) {
            cached = line_text(line).map(|text| (line, text));
        }
        let Some((_, text)) = cached.as_ref().filter(|c| c.0 == line) else {
            skipped += 1;
            continue;
        };
        let byte = text.char_indices().nth(occurrence.column).map(|(b, _)| b).unwrap_or(text.len());
        let overlaps = edits.last().is_some_and(|e| e.line == line && e.columns.end > occurrence.column);
        let found = matcher.find_at(text, byte, text.len()).filter(|r| r.start == byte && text[r.clone()].chars().count() == occurrence.length);
        match found {
            Some(range) if !overlaps && occurrence.column <= text.chars().count() => {
                let replacement = matcher.replacement(text, range, template);
                edits.push(LineEdit { line, columns: occurrence.column..occurrence.column + occurrence.length, text: replacement });
            }
            _ => skipped += 1,
        }
    }
    (edits, skipped)
}

/// What a replacement in a file did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileOutcome {
    pub replaced: usize,
    pub skipped: usize,
}

/// Applies `plan` to a whole text, keeping its line endings (`\n` or `\r\n`, even mixed).
pub fn replace_in_text(text: &str, occurrences: &[Occurrence], matcher: &Matcher, template: &str) -> (String, FileOutcome) {
    // Lines as Find in files reads them: split at `\n`, without a `\r` before it.
    let mut lines: Vec<(usize, usize)> = Vec::new(); // byte start, byte end of the content
    let mut start = 0;
    for (index, _) in text.match_indices('\n') {
        let end = if index > start && text.as_bytes()[index - 1] == b'\r' { index - 1 } else { index };
        lines.push((start, end));
        start = index + 1;
    }
    lines.push((start, text.len()));
    let line_text = |line: usize| lines.get(line).map(|(s, e)| text[*s..*e].to_string());
    let (edits, skipped) = plan(occurrences, &line_text, matcher, template);
    let mut out = text.to_string();
    for edit in edits.iter().rev() {
        let (line_start, line_end) = lines[edit.line];
        let content = &text[line_start..line_end];
        let byte = |column: usize| line_start + content.char_indices().nth(column).map(|(b, _)| b).unwrap_or(content.len());
        out.replace_range(byte(edit.columns.start)..byte(edit.columns.end), &edit.text);
    }
    (out, FileOutcome { replaced: edits.len(), skipped })
}

/// Replaces occurrences in a file on disk. The file is read again: its byte order mark and
/// line endings are kept, occurrences that are no longer there are skipped, and a file that
/// is not UTF-8 is not rewritten (it would be damaged).
pub fn replace_in_file(path: &Path, occurrences: &[Occurrence], matcher: &Matcher, template: &str) -> Result<FileOutcome, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text: left unchanged", path.display()))?;
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(body) => ("\u{feff}", body),
        None => ("", text.as_str()),
    };
    let (new_body, outcome) = replace_in_text(body, occurrences, matcher, template);
    if outcome.replaced > 0 {
        std::fs::write(path, format!("{bom}{new_body}")).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(match_case: bool, whole_word: bool, regex: bool) -> TextSearchOptions {
        TextSearchOptions { match_case, whole_word, regex }
    }

    fn found(matcher: &Matcher, text: &str) -> Vec<String> {
        matcher.find_all(text, 0..text.len(), 100).into_iter().map(|r| text[r].to_string()).collect()
    }

    #[test]
    fn options_change_what_is_found() {
        let text = "Count count COUNT counter recount";
        assert_eq!(found(&Matcher::new("count", options(false, false, false)).unwrap(), text).len(), 5);
        assert_eq!(found(&Matcher::new("count", options(true, false, false)).unwrap(), text), ["count", "count", "count"]);
        assert_eq!(found(&Matcher::new("count", options(false, true, false)).unwrap(), text), ["Count", "count", "COUNT"]);
        assert_eq!(found(&Matcher::new("count", options(true, true, false)).unwrap(), text), ["count"]);
        // Plain text is not a pattern; a pattern is.
        assert_eq!(found(&Matcher::new("a.b", options(false, false, false)).unwrap(), "a.b axb"), ["a.b"]);
        assert_eq!(found(&Matcher::new("a.b", options(false, false, true)).unwrap(), "a.b axb"), ["a.b", "axb"]);
        // Whole word next to punctuation, and after a rejected match inside a word.
        assert_eq!(found(&Matcher::new("+x", options(false, true, false)).unwrap(), " +x a+xy"), ["+x"]);
        assert_eq!(found(&Matcher::new("aa", options(false, true, false)).unwrap(), "aaa aa"), ["aa"]);
        // Unicode case folding, empty matches skipped, `^` at each line.
        assert_eq!(found(&Matcher::new("été", options(false, false, false)).unwrap(), "ÉTÉ été"), ["ÉTÉ", "été"]);
        assert!(found(&Matcher::new("x*", options(false, false, true)).unwrap(), "abc").is_empty());
        assert_eq!(found(&Matcher::new("^\\w+", options(false, false, true)).unwrap(), "one two\nthree"), ["one", "three"]);
    }

    #[test]
    fn invalid_patterns_are_reported() {
        let error = Matcher::new("(unclosed", options(false, false, true)).unwrap_err();
        assert!(error.starts_with("Invalid regular expression: ") && error.contains("unclosed"), "{error}");
        assert!(Matcher::new("(unclosed", options(false, false, false)).is_ok(), "plain text is escaped");
        assert!(Matcher::new("", options(false, false, false)).is_err());
    }

    #[test]
    fn templates_expand_groups_only_for_patterns() {
        let text = "let total = add(1, 2);";
        let matcher = Matcher::new(r"add\((?<a>\d+), (\d+)\)", options(false, false, true)).unwrap();
        let range = matcher.find_at(text, 0, text.len()).unwrap();
        assert_eq!(matcher.replacement(text, range.clone(), "sum($2, ${a})"), "sum(2, 1)");
        assert_eq!(matcher.replacement(text, range.clone(), "$0 /* $$ */"), "add(1, 2) /* $ */");
        assert_eq!(matcher.replacement(text, range.clone(), "$2a\\n$a"), "2a\n1");
        assert_eq!(matcher.replacement(text, range, "$9"), "", "an unknown group is empty");
        let plain = Matcher::new("add", options(false, false, false)).unwrap();
        assert_eq!(plain.replacement(text, 12..15, "$1 \\n"), "$1 \\n", "plain replacements are literal");
        let edits = Matcher::new(r"(\d)", options(false, false, true)).unwrap().replace_all(text, 0..text.len(), "<$1>");
        assert_eq!(edits, vec![(16..17, "<1>".to_string()), (19..20, "<2>".to_string())]);
    }

    #[test]
    fn occurrences_are_checked_again_before_they_are_replaced() {
        let matcher = Matcher::new("old", options(true, true, false)).unwrap();
        let text = "old one\r\nkeep old\r\nnothing here\r\nold\n";
        let occurrences = [Occurrence { line: 1, column: 0, length: 3 }, Occurrence { line: 2, column: 5, length: 3 }, Occurrence { line: 3, column: 0, length: 3 }, Occurrence { line: 4, column: 0, length: 3 }];
        let (out, outcome) = replace_in_text(text, &occurrences, &matcher, "new");
        assert_eq!(out, "new one\r\nkeep new\r\nnothing here\r\nnew\n", "line endings are kept, even mixed");
        assert_eq!(outcome, FileOutcome { replaced: 3, skipped: 1 }, "line 3 no longer has the text");
        // Columns are chars, not bytes.
        let (out, outcome) = replace_in_text("é old", &[Occurrence { line: 1, column: 2, length: 3 }], &matcher, "new");
        assert_eq!((out.as_str(), outcome.replaced), ("é new", 1));
        // A line out of range, or a match that grew (whole word fails now), is skipped.
        let (out, outcome) = replace_in_text("older", &[Occurrence { line: 1, column: 0, length: 3 }, Occurrence { line: 9, column: 0, length: 3 }], &matcher, "new");
        assert_eq!((out.as_str(), outcome.skipped), ("older", 2));
    }

    #[test]
    fn files_on_disk_keep_their_bom_and_line_endings() {
        let dir = crate::core::db::tests::TempDir::new();
        let matcher = Matcher::new(r"Add\((\w+)\)", options(true, false, true)).unwrap();
        let path = dir.file("Calc.cs", "\u{feff}var a = Add(x);\r\nvar b = Add(y);\r\n");
        let occurrences = [Occurrence { line: 1, column: 8, length: 6 }, Occurrence { line: 2, column: 8, length: 6 }];
        let outcome = replace_in_file(&path, &occurrences, &matcher, "Sum($1, 0)").unwrap();
        assert_eq!(outcome, FileOutcome { replaced: 2, skipped: 0 });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "\u{feff}var a = Sum(x, 0);\r\nvar b = Sum(y, 0);\r\n");
        // Changed since the search: nothing matches at the old places any more.
        let outcome = replace_in_file(&path, &occurrences, &matcher, "Sum($1, 0)").unwrap();
        assert_eq!(outcome, FileOutcome { replaced: 0, skipped: 2 });
        // Not UTF-8: refused, untouched.
        let latin = dir.0.join("latin.txt");
        std::fs::write(&latin, b"caf\xe9 Add(z)").unwrap();
        assert!(replace_in_file(&latin, &[Occurrence { line: 1, column: 5, length: 6 }], &matcher, "x").is_err());
        assert_eq!(std::fs::read(&latin).unwrap(), b"caf\xe9 Add(z)");
    }
}
