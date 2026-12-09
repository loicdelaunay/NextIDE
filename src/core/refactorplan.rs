//! Rider's refactoring preview: what a refactoring changes, file by file and line by line,
//! before anything is written. The language server's edits are checked against the files as
//! they are (an edit outside its file or overlapping another is reported, not applied); for a
//! rename, a text search finds the old name where the server changes nothing — comments,
//! strings, files it does not read (XAML, Razor, JSON, Markdown…) or another symbol of the
//! same name — to be ticked if wanted; after the change, the files are searched again so that
//! no occurrence that should have changed is left.

use super::buffer::Buffer;
use super::i18n::trf;
use super::lsp::TextEdit;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Where a change comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    /// An edit of the language server.
    Server,
    /// The old name in code the server does not change (often another symbol of that name).
    Code,
    Comment,
    String,
    /// A file the language server does not read: XAML, Razor, JSON, Markdown…
    OtherFile,
}

impl Origin {
    pub fn label(self) -> &'static str {
        match self {
            Origin::Server => "code change",
            Origin::Code => "same name",
            Origin::Comment => "in a comment",
            Origin::String => "in a string",
            Origin::OtherFile => "other file",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// Chars of the file's text.
    pub range: Range<usize>,
    pub new_text: String,
    /// 0-based line where the change starts, its text, and the change's chars in it.
    pub line: usize,
    pub line_text: String,
    pub in_line: Range<usize>,
    pub origin: Origin,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FilePlan {
    pub path: PathBuf,
    /// The text the changes were planned on, lines ending with `\n` (as in the editor).
    pub text: String,
    /// The file's lines end with `\r\n` on disk.
    pub crlf: bool,
    /// The file starts with a byte order mark on disk.
    pub bom: bool,
    pub changes: Vec<Change>,
}

impl FilePlan {
    pub fn selected(&self) -> usize {
        self.changes.iter().filter(|c| c.selected).count()
    }

    /// The text with the changes ticked, with the file's line endings.
    pub fn text_to_write(&self) -> String {
        to_disk(&self.changed_text(), self.crlf, self.bom)
    }

    /// The text with the changes ticked.
    pub fn changed_text(&self) -> String {
        let mut buffer = Buffer::from_text(&self.text);
        let mut changes: Vec<&Change> = self.changes.iter().filter(|c| c.selected).collect();
        changes.sort_by(|a, b| b.range.start.cmp(&a.range.start));
        for change in changes {
            buffer.replace(change.range.clone(), &change.new_text);
        }
        buffer.text()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub files: Vec<FilePlan>,
    /// Edits of the server that cannot be applied, said why.
    pub problems: Vec<String>,
}

impl Plan {
    /// The language server's edits, on the texts `read` gives (the open documents as edited,
    /// else the files on disk).
    pub fn from_edits(edits: Vec<(PathBuf, Vec<TextEdit>)>, read: &dyn Fn(&Path) -> Option<String>) -> Plan {
        let mut plan = Plan::default();
        for (path, edits) in edits {
            if edits.is_empty() {
                continue;
            }
            let index = match plan.files.iter().position(|f| f.path == path) {
                Some(index) => index,
                None => {
                    let Some(text) = read(&path) else {
                        plan.problems.push(trf("{0}: the file cannot be read, {1} change(s) left out.", &[&path.display().to_string(), &edits.len().to_string()]));
                        continue;
                    };
                    let (text, crlf, bom) = normalize(text);
                    plan.files.push(FilePlan { path: path.clone(), text, crlf, bom, changes: Vec::new() });
                    plan.files.len() - 1
                }
            };
            let file = &mut plan.files[index];
            let buffer = Buffer::from_text(&file.text);
            let lines = buffer.line_count();
            for edit in edits {
                let (start, end) = (edit.range.start, edit.range.end);
                if start.line >= lines || end.line >= lines.max(1) + 1 || (end.line, end.character) < (start.line, start.character) {
                    plan.problems.push(trf("{0}:{1}: the change is outside the file (did it change since?), left out.", &[&path.display().to_string(), &(start.line + 1).to_string()]));
                    continue;
                }
                let from = buffer.from_lsp(start.line, start.character);
                let to = buffer.from_lsp(end.line, end.character).max(from);
                if file.changes.iter().any(|c| c.origin == Origin::Server && c.range.start < to && from < c.range.end) {
                    plan.problems.push(trf("{0}:{1}: two changes overlap, the second one left out.", &[&path.display().to_string(), &(start.line + 1).to_string()]));
                    continue;
                }
                file.changes.push(change_at(&buffer, from..to, edit.new_text, Origin::Server, true));
            }
            file.changes.sort_by_key(|c| c.range.start);
        }
        plan.files.retain(|f| !f.changes.is_empty());
        plan.files.sort_by(|a, b| a.path.cmp(&b.path));
        plan
    }

    /// For a rename: the old name where the server changes nothing, in `texts` (path, text),
    /// not ticked.
    pub fn add_text_occurrences(&mut self, old: &str, new: &str, texts: Vec<(PathBuf, String)>) {
        for (path, text) in texts {
            let (text, crlf, bom) = normalize(text);
            let found = whole_words(&text, old);
            if found.is_empty() {
                continue;
            }
            let index = match self.files.iter().position(|f| f.path == path) {
                Some(index) => index,
                None => {
                    self.files.push(FilePlan { path: path.clone(), text: text.clone(), crlf, bom, changes: Vec::new() });
                    self.files.len() - 1
                }
            };
            let file = &mut self.files[index];
            if file.text != text {
                continue;
            }
            let buffer = Buffer::from_text(&file.text);
            let contexts = if is_c_like(&path) { Some(c_like_contexts(&file.text)) } else { None };
            for range in found {
                if file.changes.iter().any(|c| c.range.start < range.end && range.start < c.range.end) {
                    continue;
                }
                let origin = match &contexts {
                    None => Origin::OtherFile,
                    Some(contexts) => match contexts.iter().find(|(r, _)| r.start <= range.start && range.start < r.end).map(|(_, kind)| *kind) {
                        Some(Context::Comment) => Origin::Comment,
                        Some(Context::String) => Origin::String,
                        None => Origin::Code,
                    },
                };
                file.changes.push(change_at(&buffer, range, new.to_string(), origin, false));
            }
            file.changes.sort_by_key(|c| c.range.start);
        }
        self.files.retain(|f| !f.changes.is_empty());
        // The files the server changes first, then those with text occurrences only.
        self.files.sort_by(|a, b| {
            let server = |f: &FilePlan| !f.changes.iter().any(|c| c.origin == Origin::Server);
            server(a).cmp(&server(b)).then(a.path.cmp(&b.path))
        });
    }

    /// (changes ticked, files they are in).
    pub fn selected(&self) -> (usize, usize) {
        let files: Vec<usize> = self.files.iter().map(FilePlan::selected).filter(|n| *n > 0).collect();
        (files.iter().sum(), files.len())
    }

    /// How many changes of each origin.
    pub fn count(&self, origin: Origin) -> usize {
        self.files.iter().flat_map(|f| &f.changes).filter(|c| c.origin == origin).count()
    }
}

/// The text as the editor holds it: `\n` line endings, no byte order mark; and whether it had
/// `\r\n` endings and a mark.
pub fn normalize(text: String) -> (String, bool, bool) {
    let (text, bom) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (rest.to_string(), true),
        None => (text, false),
    };
    if text.contains("\r\n") { (text.replace("\r\n", "\n"), true, bom) } else { (text, false, bom) }
}

/// The text as it is written to disk again, with its line endings and mark.
pub fn to_disk(text: &str, crlf: bool, bom: bool) -> String {
    let text = if crlf { text.replace('\n', "\r\n") } else { text.to_string() };
    if bom { format!("\u{feff}{text}") } else { text }
}

/// A change and the line it is on.
fn change_at(buffer: &Buffer, range: Range<usize>, new_text: String, origin: Origin, selected: bool) -> Change {
    let (line, column) = buffer.line_col(range.start);
    let line_text = buffer.line(line).trim_end_matches(['\n', '\r']).to_string();
    let length = line_text.chars().count();
    let end = (column + (range.end - range.start)).min(length);
    Change { range, new_text, line, line_text, in_line: column.min(length)..end, origin, selected }
}

/// The occurrences of `word` as a whole word (not inside another name), in chars.
pub fn whole_words(text: &str, word: &str) -> Vec<Range<usize>> {
    if word.is_empty() {
        return Vec::new();
    }
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    let mut found = Vec::new();
    let mut chars = 0;
    let mut last = 0;
    for (byte, _) in text.match_indices(word) {
        chars += text[last..byte].chars().count();
        last = byte;
        let before = text[..byte].chars().next_back();
        let after = text[byte + word.len()..].chars().next();
        if !before.is_some_and(is_name) && !after.is_some_and(is_name) {
            found.push(chars..chars + word.chars().count());
        }
    }
    found
}

/// What should be left of the old name once the plan is applied, per file: (path, expected,
/// found). Expected is what the text planned keeps (the occurrences not ticked, and the old
/// name in what is written); a file where more is found kept occurrences that should have
/// changed (the change did not land, or the file changed meanwhile).
pub fn verify(old: &str, plan: &Plan, texts_after: &dyn Fn(&Path) -> Option<String>) -> Vec<(PathBuf, usize, usize)> {
    let mut wrong = Vec::new();
    for file in plan.files.iter().filter(|f| f.selected() > 0) {
        let Some(text) = texts_after(&file.path) else { continue };
        let (text, _, _) = normalize(text);
        let expected = whole_words(&file.changed_text(), old).len();
        let found = whole_words(&text, old).len();
        if found > expected {
            wrong.push((file.path.clone(), expected, found));
        }
    }
    wrong
}

/// Files whose comments and strings are told apart (C-like syntax).
fn is_c_like(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("cs" | "java" | "kt" | "ts" | "tsx" | "js" | "jsx" | "go" | "rs" | "cpp" | "cc" | "c" | "h" | "hpp" | "swift"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Context {
    Comment,
    String,
}

/// The comments and string literals of a C-like text (C# verbatim, raw and interpolated
/// strings included; the holes of an interpolated string are code), in chars.
fn c_like_contexts(text: &str) -> Vec<(Range<usize>, Context)> {
    let chars: Vec<char> = text.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && at(i + 1) == '/' {
            let start = i;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            found.push((start..i, Context::Comment));
        } else if c == '/' && at(i + 1) == '*' {
            let start = i;
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && at(i + 1) == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            found.push((start..i, Context::Comment));
        } else if c == '"' || ((c == '@' || c == '$') && (at(i + 1) == '"' || ((at(i + 1) == '@' || at(i + 1) == '$') && at(i + 2) == '"'))) {
            // Prefixes: @ verbatim, $ interpolated (in any order).
            let mut j = i;
            let (mut verbatim, mut interpolated) = (false, false);
            while chars[j] != '"' {
                verbatim |= chars[j] == '@';
                interpolated |= chars[j] == '$';
                j += 1;
            }
            // Raw strings: three quotes or more.
            let quotes = chars[j..].iter().take_while(|c| **c == '"').count();
            let start = i;
            if quotes >= 3 {
                i = j + quotes;
                while i < chars.len() && chars[i..].iter().take_while(|c| **c == '"').count() < quotes {
                    i += 1;
                }
                i = (i + quotes).min(chars.len());
                found.push((start..i, Context::String));
                continue;
            }
            i = j + 1;
            let mut piece = start;
            while i < chars.len() {
                let ch = chars[i];
                if !verbatim && ch == '\\' {
                    i += 2;
                    continue;
                }
                if ch == '"' {
                    if verbatim && at(i + 1) == '"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if !verbatim && ch == '\n' {
                    break;
                }
                if interpolated && ch == '{' {
                    if at(i + 1) == '{' {
                        i += 2;
                        continue;
                    }
                    // A hole: code up to its brace.
                    found.push((piece..i + 1, Context::String));
                    let mut depth = 0;
                    while i < chars.len() {
                        match chars[i] {
                            '{' => depth += 1,
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    piece = i;
                    i += 1;
                    continue;
                }
                i += 1;
            }
            found.push((piece..i.min(chars.len()), Context::String));
        } else if c == '\'' {
            // A char literal ('x', '\n'); an apostrophe elsewhere is left alone.
            let close = if at(i + 1) == '\\' { (i + 3..i + 8).find(|k| at(*k) == '\'') } else if at(i + 2) == '\'' { Some(i + 2) } else { None };
            match close {
                Some(end) => {
                    found.push((i..end + 1, Context::String));
                    i = end + 1;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::lsp::{LspPosition, LspRange};

    fn edit(line: usize, from: usize, to: usize, text: &str) -> TextEdit {
        TextEdit { range: LspRange { start: LspPosition { line, character: from }, end: LspPosition { line, character: to } }, new_text: text.into() }
    }

    const SERVICE: &str = "/// Creates orders. See OrderService.Create.\npublic class OrderService\n{\n    public OrderService() { Log(\"OrderService ready\"); var s = $\"{OrderService.Name}\"; }\n}\n";
    const USER: &str = "var service = new OrderService();\n";

    fn read(path: &Path) -> Option<String> {
        match path.to_str()? {
            "/src/OrderService.cs" => Some(SERVICE.into()),
            "/src/Program.cs" => Some(USER.into()),
            _ => None,
        }
    }

    fn rename_plan() -> Plan {
        // The server renames the declaration, the constructor, the usage in the interpolation
        // hole and the one in Program.cs; not the comment nor the string.
        Plan::from_edits(
            vec![
                (PathBuf::from("/src/OrderService.cs"), vec![edit(1, 13, 25, "OrderManager"), edit(3, 11, 23, "OrderManager"), edit(3, 64, 76, "OrderManager")]),
                (PathBuf::from("/src/Program.cs"), vec![edit(0, 18, 30, "OrderManager")]),
            ],
            &read,
        )
    }

    #[test]
    fn server_edits_by_file_and_line() {
        let plan = rename_plan();
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
        assert_eq!(plan.selected(), (4, 2));
        let service = &plan.files[0];
        assert_eq!(service.changes[0].line, 1);
        assert_eq!(service.changes[0].line_text, "public class OrderService");
        assert_eq!(&service.changes[0].line_text.chars().collect::<String>()[13..25], "OrderService");
        assert!(service.changed_text().contains("public class OrderManager"));
        // An edit beyond the file is reported, not applied.
        let broken = Plan::from_edits(vec![(PathBuf::from("/src/Program.cs"), vec![edit(9, 0, 3, "x")]), (PathBuf::from("/nowhere.cs"), vec![edit(0, 0, 1, "x")])], &read);
        assert_eq!(broken.problems.len(), 2);
        assert!(broken.files.is_empty());
    }

    #[test]
    fn text_occurrences_the_server_leaves() {
        let mut plan = rename_plan();
        let readme = "The `OrderService` takes orders; OrderServices is another word.\n";
        plan.add_text_occurrences(
            "OrderService",
            "OrderManager",
            vec![(PathBuf::from("/src/OrderService.cs"), SERVICE.into()), (PathBuf::from("/src/Program.cs"), USER.into()), (PathBuf::from("/docs/README.md"), readme.into())],
        );
        assert_eq!(plan.count(Origin::Server), 4);
        assert_eq!(plan.count(Origin::Comment), 1, "the doc comment");
        assert_eq!(plan.count(Origin::String), 1, "the string, not the interpolation hole");
        assert_eq!(plan.count(Origin::OtherFile), 1, "README, whole word only");
        assert_eq!(plan.selected(), (4, 2), "text occurrences are not ticked");
        assert_eq!(plan.files.last().unwrap().path, PathBuf::from("/docs/README.md"), "files of the server first");
    }

    #[test]
    fn verification_finds_what_was_left() {
        let mut plan = rename_plan();
        plan.add_text_occurrences("OrderService", "OrderManager", vec![(PathBuf::from("/src/OrderService.cs"), SERVICE.into())]);
        // Applied as planned: only the comment and the string keep the old name.
        let applied: Vec<(PathBuf, String)> = plan.files.iter().map(|f| (f.path.clone(), f.changed_text())).collect();
        let after = |path: &Path| applied.iter().find(|(p, _)| p == path).map(|(_, t)| t.clone());
        assert!(verify("OrderService", &plan, &after).is_empty());
        // A change that did not land is found.
        let stale = |path: &Path| if path.ends_with("Program.cs") { Some(USER.to_string()) } else { after(path) };
        assert_eq!(verify("OrderService", &plan, &stale), [(PathBuf::from("/src/Program.cs"), 0, 1)]);
    }

    #[test]
    fn minimal_edits_are_verified_too() {
        // Roslyn replaces only what differs: "Service" by "Manager" in "OrderService".
        let read = |_: &Path| Some(USER.to_string());
        let plan = Plan::from_edits(vec![(PathBuf::from("/src/Program.cs"), vec![edit(0, 23, 30, "Manager")])], &read);
        assert_eq!(plan.files[0].changed_text(), "var service = new OrderManager();\n");
        let done = plan.files[0].changed_text();
        assert!(verify("OrderService", &plan, &|_| Some(done.clone())).is_empty());
        assert_eq!(verify("OrderService", &plan, &|_| Some(USER.to_string())), [(PathBuf::from("/src/Program.cs"), 0, 1)]);
    }

    #[test]
    fn crlf_files_keep_their_line_endings() {
        let read = |_: &Path| Some("class A\r\n{\r\n    A a;\r\n}\r\n".to_string());
        let mut plan = Plan::from_edits(vec![(PathBuf::from("/a.cs"), vec![edit(2, 4, 5, "B"), edit(0, 6, 7, "B")])], &read);
        plan.add_text_occurrences("A", "B", vec![(PathBuf::from("/a.cs"), read(Path::new("/a.cs")).unwrap())]);
        let file = &plan.files[0];
        assert!(file.crlf);
        assert_eq!(file.changes.len(), 2, "the occurrences found by text are those of the server");
        assert_eq!(file.text_to_write(), "class B\r\n{\r\n    B a;\r\n}\r\n");
    }

    #[test]
    fn byte_order_marks_are_kept() {
        let read = |_: &Path| Some("\u{feff}class A {}\r\n".to_string());
        let plan = Plan::from_edits(vec![(PathBuf::from("/a.cs"), vec![edit(0, 6, 7, "B")])], &read);
        assert!(plan.files[0].bom && plan.files[0].crlf);
        assert_eq!(plan.files[0].text_to_write(), "\u{feff}class B {}\r\n");
    }

    #[test]
    fn whole_words_and_contexts() {
        assert_eq!(whole_words("Foo FooBar _Foo Foo.Bar é Foo", "Foo"), [0..3, 16..19, 26..29]);
        let contexts = c_like_contexts("a // x\nb /* y */ \"s\\\"t\" @\"v\"\"w\" 'c' it's $\"{h} z\"");
        let kinds: Vec<Context> = contexts.iter().map(|(_, k)| *k).collect();
        assert_eq!(kinds, [Context::Comment, Context::Comment, Context::String, Context::String, Context::String, Context::String, Context::String]);
    }
}
