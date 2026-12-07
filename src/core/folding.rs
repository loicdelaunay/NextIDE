//! Code folding: the regions of a document that can be folded (from its syntax tree, else
//! from its indentation; Markdown by headings) and the folded ones, which follow the edits.
//! A region keeps its first line (the header) visible and hides the lines after it, through
//! its `end` line.

use super::syntax::Language;
use ropey::Rope;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tree_sitter::{InputEdit, Node, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FoldKind {
    /// A body or a literal (a method's block, an object, an element…).
    Block,
    /// The body of a type, namespace or module (and the root of a data file): "fold all"
    /// leaves them open, so their members show as one line each.
    Container,
    /// Several comment lines, or a block comment.
    Comment,
    /// Consecutive `using` / `import` / `#include` lines.
    Imports,
    /// `#region` … `#endregion`.
    Region,
}

/// A region that can be folded: `start` stays visible, `start + 1 ..= end` are hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRegion {
    pub start: usize,
    pub end: usize,
    pub kind: FoldKind,
}

/// The foldable regions of a document, sorted by start line, one per start line (the
/// largest). `tree` is its syntax tree when the language has one.
pub fn regions(language: Language, tree: Option<&Tree>, rope: &Rope, path: &Path) -> Vec<FoldRegion> {
    let lines: Vec<String> = rope.lines().map(|l| l.to_string().trim_end_matches(['\n', '\r']).to_string()).collect();
    let mut found: Vec<FoldRegion> = Vec::new();
    let markdown = matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("md" | "markdown"));
    match tree {
        Some(tree) => tree_regions(language, tree.root_node(), &lines, &mut found),
        None if markdown => markdown_regions(&lines, &mut found),
        None => indentation_regions(&lines, &mut found),
    }
    comment_regions(language, &lines, &mut found);
    import_regions(language, &lines, &mut found);
    marker_regions(language, &lines, &mut found);
    found.retain(|r| r.end > r.start && r.end < lines.len().max(1));
    found.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    found.dedup_by_key(|r| r.start);
    found
}

/// What a node of a language folds as, if it folds.
fn node_fold(language: Language, kind: &str) -> Option<FoldKind> {
    use FoldKind::{Block, Container};
    let fold = match language {
        Language::CSharp => match kind {
            "declaration_list" | "enum_member_declaration_list" => Container,
            "block" | "accessor_list" | "switch_body" | "switch_expression" | "initializer_expression" | "anonymous_object_creation_expression" | "collection_expression" | "raw_string_literal" | "verbatim_string_literal" | "interpolated_string_expression" | "property_pattern_clause" => Block,
            _ => return None,
        },
        Language::Rust => match kind {
            "declaration_list" | "field_declaration_list" | "enum_variant_list" => Container,
            "block" | "match_block" | "token_tree" | "array_expression" | "field_initializer_list" | "use_list" | "arguments" | "raw_string_literal" | "string_literal" | "ordered_field_declaration_list" => Block,
            _ => return None,
        },
        Language::Go => match kind {
            "field_declaration_list" | "interface_type" => Container,
            "block" | "literal_value" | "import_spec_list" | "const_declaration" | "var_declaration" | "expression_switch_statement" | "type_switch_statement" | "select_statement" | "raw_string_literal" | "argument_list" => Block,
            _ => return None,
        },
        Language::JavaScript | Language::TypeScript | Language::Tsx => match kind {
            "class_body" | "interface_body" | "enum_body" => Container,
            "statement_block" | "object" | "array" | "switch_body" | "template_string" | "object_pattern" | "array_pattern" | "object_type" | "named_imports" | "jsx_element" | "arguments" => Block,
            _ => return None,
        },
        Language::C | Language::Cpp => match kind {
            "field_declaration_list" | "declaration_list" | "enumerator_list" => Container,
            "compound_statement" | "initializer_list" | "preproc_if" | "preproc_ifdef" | "raw_string_literal" | "argument_list" => Block,
            _ => return None,
        },
        Language::Python => match kind {
            "block" | "dictionary" | "list" | "set" | "tuple" | "string" | "argument_list" | "parameters" => Block,
            _ => return None,
        },
        Language::Json => match kind {
            "object" | "array" => Block,
            _ => return None,
        },
        Language::Yaml => match kind {
            "block_mapping_pair" | "block_sequence_item" | "flow_mapping" | "flow_sequence" | "block_scalar" => Block,
            _ => return None,
        },
        Language::Toml => match kind {
            "table" | "table_array_element" | "array" | "inline_table" | "string" => Block,
            _ => return None,
        },
        Language::Xml | Language::Html | Language::Vue => match kind {
            "element" | "script_element" | "style_element" | "template_element" => Block,
            _ => return None,
        },
        Language::Css => match kind {
            "block" | "keyframe_block_list" => Block,
            _ => return None,
        },
        _ => return None,
    };
    Some(fold)
}

/// Bodies whose opening bracket may stand alone on its line (Allman style): the region then
/// starts on the line before, the declaration's.
fn is_body(kind: &str) -> bool {
    matches!(
        kind,
        "block" | "declaration_list" | "enum_member_declaration_list" | "accessor_list" | "switch_body" | "initializer_expression" | "compound_statement" | "field_declaration_list" | "enumerator_list" | "statement_block" | "class_body" | "interface_body" | "enum_body" | "object" | "array" | "initializer_list" | "collection_expression" | "anonymous_object_creation_expression"
    )
}

fn trimmed(lines: &[String], row: usize) -> &str {
    lines.get(row).map(|l| l.trim()).unwrap_or("")
}

fn tree_regions(language: Language, root: Node, lines: &[String], found: &mut Vec<FoldRegion>) {
    let mut cursor = root.walk();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let (start_row, end_row) = (node.start_position().row, node.end_position().row);
        if end_row > start_row {
            if node.is_named() {
                if let Some(kind) = node_fold(language, node.kind()) {
                    if let Some(region) = node_region(language, node, kind, lines) {
                        found.push(region);
                    }
                }
                // Block comments spanning lines (line comments are grouped by `comment_regions`).
                if node.kind().contains("comment") || node.kind() == "Comment" {
                    let text = trimmed(lines, start_row);
                    if text.starts_with("/*") || text.starts_with("<!--") {
                        found.push(FoldRegion { start: start_row, end: end_row, kind: FoldKind::Comment });
                    }
                }
            }
            for child in node.children(&mut cursor) {
                stack.push(child);
            }
        }
    }
}

fn node_region(language: Language, node: Node, kind: FoldKind, lines: &[String]) -> Option<FoldRegion> {
    let (start, end) = (node.start_position(), node.end_position());
    let mut header = start.row;
    if language == Language::Python && node.kind() == "block" {
        // The block starts after `def f():`; its statement's line is the header.
        header = node.parent().map(|p| p.start_position().row).unwrap_or(start.row.saturating_sub(1));
    } else if is_body(node.kind()) && header > 0 {
        let previous = trimmed(lines, header - 1);
        let alone = matches!(trimmed(lines, header), "{" | "[");
        if alone && !previous.is_empty() && !previous.ends_with(['{', '[', '(', ',', ';']) {
            header -= 1;
        }
    }
    // The last line stays visible when more than closing punctuation follows the node there
    // (`} else {`).
    let mut last = end.row;
    let line_text = lines.get(end.row).map(String::as_str).unwrap_or("");
    let rest = line_text.get(end.column.min(line_text.len())..).unwrap_or("");
    if !rest.trim().chars().all(|c| matches!(c, ';' | ',' | ')' | ']' | '}' | '>')) {
        last = end.row.saturating_sub(1);
    }
    // A node ending at column 0 (YAML, TOML tables) does not take that line.
    if end.column == 0 && last == end.row {
        last = end.row.saturating_sub(1);
    }
    // Trailing blank lines stay visible.
    while last > header && trimmed(lines, last).is_empty() {
        last -= 1;
    }
    // Nothing but closing brackets to hide (an empty body): no region.
    if (header + 1..=last).all(|row| trimmed(lines, row).chars().all(|c| matches!(c, ';' | ',' | ')' | ']' | '}' | '>'))) {
        return None;
    }
    let root_level = node.parent().is_some_and(|p| p.parent().is_none()) && matches!(language, Language::Json | Language::Xml | Language::Html | Language::Vue);
    let kind = if root_level { FoldKind::Container } else { kind };
    (last > header).then_some(FoldRegion { start: header, end: last, kind })
}

/// Runs of two or more comment lines (`//`, `///`, `#`, `--`).
fn comment_regions(language: Language, lines: &[String], found: &mut Vec<FoldRegion>) {
    let Some(marker) = language.line_comment() else { return };
    let mut run: Option<usize> = None;
    for (index, line) in lines.iter().enumerate().chain(std::iter::once((lines.len(), &String::new()))) {
        let comment = index < lines.len() && line.trim_start().starts_with(marker) && !is_marker_line(line);
        match (comment, run) {
            (true, None) => run = Some(index),
            (false, Some(start)) => {
                if index - 1 > start {
                    found.push(FoldRegion { start, end: index - 1, kind: FoldKind::Comment });
                }
                run = None;
            }
            _ => {}
        }
    }
}

fn is_import(language: Language, line: &str) -> bool {
    let line = line.trim_start();
    match language {
        Language::CSharp => line.starts_with("using ") && !line.starts_with("using (") && !line.starts_with("using var ") && line.ends_with(';') || line.starts_with("global using "),
        Language::Rust => line.starts_with("use ") || line.starts_with("pub use ") || line.starts_with("extern crate "),
        Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Vue => line.starts_with("import ") || line.starts_with("import{"),
        Language::Python => line.starts_with("import ") || line.starts_with("from "),
        Language::C | Language::Cpp => line.starts_with("#include"),
        Language::Go => line.starts_with("import "),
        _ => false,
    }
}

/// Consecutive import lines (blank lines between them allowed).
fn import_regions(language: Language, lines: &[String], found: &mut Vec<FoldRegion>) {
    let mut run: Option<(usize, usize)> = None;
    for (index, line) in lines.iter().enumerate() {
        if is_import(language, line) {
            run = Some(run.map(|(s, _)| (s, index)).unwrap_or((index, index)));
        } else if !line.trim().is_empty() {
            if let Some((start, end)) = run.take().filter(|(s, e)| e > s) {
                found.push(FoldRegion { start, end, kind: FoldKind::Imports });
            }
        }
    }
    if let Some((start, end)) = run.filter(|(s, e)| e > s) {
        found.push(FoldRegion { start, end, kind: FoldKind::Imports });
    }
}

fn is_marker_line(line: &str) -> bool {
    region_marker(line).is_some()
}

/// `Some(true)` for a region start (`#region`, `// #region`, `#pragma region`), `Some(false)`
/// for its end.
fn region_marker(line: &str) -> Option<bool> {
    let text = line.trim_start();
    let text = text.strip_prefix("//").or_else(|| text.strip_prefix("# ")).map(str::trim_start).unwrap_or(text);
    let text = text.strip_prefix("#pragma ").unwrap_or(text);
    let text = text.strip_prefix('#').unwrap_or(text);
    if text.starts_with("endregion") {
        Some(false)
    } else if text.starts_with("region") {
        Some(true)
    } else {
        None
    }
}

/// `#region` … `#endregion` (and `// #region`, `#pragma region`, `# region`).
fn marker_regions(language: Language, lines: &[String], found: &mut Vec<FoldRegion>) {
    if matches!(language, Language::Json | Language::Yaml | Language::Toml | Language::Xml | Language::Html | Language::Css | Language::Plain | Language::Markdown) {
        return;
    }
    let mut stack: Vec<usize> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        match region_marker(line) {
            Some(true) => stack.push(index),
            Some(false) => {
                if let Some(start) = stack.pop() {
                    found.push(FoldRegion { start, end: index, kind: FoldKind::Region });
                }
            }
            None => {}
        }
    }
}

fn indent_of(line: &str) -> Option<usize> {
    (!line.trim().is_empty()).then(|| line.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum())
}

/// Without a syntax tree: a line followed by more indented lines folds them.
fn indentation_regions(lines: &[String], found: &mut Vec<FoldRegion>) {
    // (indent, line) of the lines that may still take the following ones.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut last_text = 0;
    let close = |open: &mut Vec<(usize, usize)>, indent: usize, last_text: usize, found: &mut Vec<FoldRegion>| {
        while let Some(&(level, start)) = open.last() {
            if level < indent {
                break;
            }
            open.pop();
            if last_text > start {
                found.push(FoldRegion { start, end: last_text, kind: FoldKind::Block });
            }
        }
    };
    for (index, line) in lines.iter().enumerate() {
        let Some(indent) = indent_of(line) else { continue };
        close(&mut open, indent, last_text, found);
        open.push((indent, index));
        last_text = index;
    }
    close(&mut open, 0, last_text, found);
}

/// Markdown: a heading folds what follows up to the next heading of its level or higher;
/// fenced code blocks fold too.
fn markdown_regions(lines: &[String], found: &mut Vec<FoldRegion>) {
    let level = |line: &str| -> Option<usize> {
        let hashes = line.chars().take_while(|c| *c == '#').count();
        (hashes > 0 && hashes <= 6 && line[hashes..].starts_with(' ')).then_some(hashes)
    };
    let mut headings: Vec<(usize, usize)> = Vec::new();
    let mut fence: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("```") {
            match fence.take() {
                Some(start) => found.push(FoldRegion { start, end: index, kind: FoldKind::Block }),
                None => fence = Some(index),
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if let Some(depth) = level(line) {
            headings.push((index, depth));
        }
    }
    for (i, &(start, depth)) in headings.iter().enumerate() {
        let next = headings[i + 1..].iter().find(|(_, d)| *d <= depth).map(|(l, _)| *l).unwrap_or(lines.len());
        let mut end = next.saturating_sub(1);
        while end > start && lines[end].trim().is_empty() {
            end -= 1;
        }
        found.push(FoldRegion { start, end, kind: FoldKind::Block });
    }
}

/// Moves the folded regions after an edit. A region whose hidden lines the edit touches (or
/// whose header gains or loses a line break) is unfolded; lines below move with the lines
/// added or removed. True when something changed.
pub fn follow_edit(folds: &mut Vec<(usize, usize)>, edit: &InputEdit) -> bool {
    let (start, old_end, new_end) = (edit.start_position.row, edit.old_end_position.row, edit.new_end_position.row);
    if start == old_end && old_end == new_end {
        // Within one line: only a hidden line's text changes, which unfolds its region.
        let before = folds.len();
        folds.retain(|&(a, b)| !(start > a && start <= b));
        return folds.len() != before;
    }
    let delta = new_end as isize - old_end as isize;
    let before = folds.clone();
    let mut kept = Vec::with_capacity(folds.len());
    for &(a, b) in folds.iter() {
        if start > b {
            kept.push((a, b));
        } else if old_end < a {
            kept.push(((a as isize + delta) as usize, (b as isize + delta) as usize));
        } else if old_end == a && start < a {
            // The line before was joined with the header.
            kept.push((start, (b as isize + delta) as usize));
        }
        // Otherwise the edit touches the header's line break or the hidden lines: unfolded.
    }
    kept.retain(|(a, b)| b > a);
    *folds = kept;
    *folds != before
}

/// The folded regions of a solution's files, kept in the database with the session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavedFolds {
    pub files: BTreeMap<PathBuf, Vec<(usize, usize)>>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    path: PathBuf,
    folds: Vec<(usize, usize)>,
}

impl SavedFolds {
    pub fn from_json(text: &str) -> Self {
        let stored: Vec<Stored> = serde_json::from_str(text).unwrap_or_default();
        Self { files: stored.into_iter().filter(|s| !s.folds.is_empty()).map(|s| (s.path, s.folds)).collect() }
    }

    pub fn to_json(&self) -> String {
        let stored: Vec<Stored> = self.files.iter().filter(|(_, f)| !f.is_empty()).map(|(path, folds)| Stored { path: path.clone(), folds: folds.clone() }).collect();
        serde_json::to_string(&stored).unwrap_or_else(|_| "[]".into())
    }

    pub fn set(&mut self, path: &Path, folds: &[(usize, usize)]) {
        if folds.is_empty() {
            self.files.remove(path);
        } else {
            self.files.insert(path.to_path_buf(), folds.to_vec());
        }
    }

    pub fn of(&self, path: &Path) -> Vec<(usize, usize)> {
        self.files.get(path).cloned().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::Buffer;
    use crate::core::syntax::Syntax;
    use FoldKind::*;

    fn folds_of(language: Language, file: &str, text: &str) -> Vec<(usize, usize, FoldKind)> {
        let rope = Rope::from_str(text);
        let mut syntax = Syntax::new(language);
        if let Some(syntax) = syntax.as_mut() {
            syntax.reparse(&rope);
        }
        let tree = syntax.as_ref().and_then(|s| s.tree());
        regions(language, tree, &rope, Path::new(file)).into_iter().map(|r| (r.start, r.end, r.kind)).collect()
    }

    #[test]
    fn csharp_bodies_regions_comments_and_initializers() {
        let text = "using A;\nnamespace N;\npublic class C\n{\n    #region R\n    int x;\n    #endregion\n    /* a\n       b */\n    public void M()\n    {\n        var d = new D\n        {\n            X = 1,\n        };\n        F(() =>\n        {\n            G();\n        });\n        if (x) {\n        } else {\n        }\n    }\n    public int P\n    {\n        get; set;\n    }\n    enum E\n    {\n        A,\n    }\n}\n";
        assert_eq!(
            folds_of(Language::CSharp, "C.cs", text),
            vec![(2, 31, Container), (4, 6, Region), (7, 8, Comment), (9, 22, Block), (11, 14, Block), (15, 18, Block), (23, 26, Block), (27, 30, Container)],
            "Allman bodies start on their declaration's line"
        );
        // Usings and `///` comments fold as runs; K&R bodies start on their own line and
        // `} else {` keeps its line.
        let text = "using A;\nusing B;\n\nusing C;\nclass D {\n    /// <summary>\n    /// x\n    /// </summary>\n    void M() {\n        if (a) {\n            b();\n        } else {\n            c();\n        }\n    }\n}\n";
        assert_eq!(folds_of(Language::CSharp, "D.cs", text), vec![(0, 3, Imports), (4, 15, Container), (5, 7, Comment), (8, 14, Block), (9, 10, Block), (11, 13, Block)]);
    }

    #[test]
    fn rust_go_and_typescript_blocks() {
        let rust = "use a::b;\nuse c;\nimpl X {\n    fn f() {\n        match x {\n            _ => {}\n        }\n        let v = vec![\n            1,\n        ];\n    }\n}\nstruct S {\n    a: i32,\n}\n/* c\n d */\n";
        assert_eq!(folds_of(Language::Rust, "a.rs", rust), vec![(0, 1, Imports), (2, 11, Container), (3, 10, Block), (4, 6, Block), (7, 9, Block), (12, 14, Container), (15, 16, Comment)]);
        let go = "package p\nimport (\n    \"a\"\n    \"b\"\n)\ntype S struct {\n    A int\n}\nfunc f() {\n    v := []int{\n        1,\n    }\n}\n";
        assert_eq!(folds_of(Language::Go, "a.go", go), vec![(1, 4, Block), (5, 7, Container), (8, 12, Block), (9, 11, Block)]);
        let ts = "import a from 'a';\nimport b from 'b';\nclass C {\n  m() {\n    const o = {\n      a: 1,\n    };\n  }\n}\nconst t = `a\nb`;\n";
        assert_eq!(folds_of(Language::TypeScript, "a.ts", ts), vec![(0, 1, Imports), (2, 8, Container), (3, 7, Block), (4, 6, Block), (9, 10, Block)]);
    }

    #[test]
    fn python_blocks_start_on_their_statement() {
        let text = "import os\nimport sys\nclass C:\n    def m(self):\n        d = {\n            'a': 1,\n        }\n        return d\n\"\"\"doc\nstring\"\"\"\n";
        assert_eq!(folds_of(Language::Python, "a.py", text), vec![(0, 1, Imports), (2, 7, Block), (3, 7, Block), (4, 6, Block), (8, 9, Block)]);
    }

    #[test]
    fn data_files_fold_their_objects_tables_and_elements() {
        let json = "{\n  \"a\": [\n    1,\n    {\n      \"b\": 2\n    }\n  ]\n}\n";
        assert_eq!(folds_of(Language::Json, "a.json", json), vec![(0, 7, Container), (1, 6, Block), (3, 5, Block)]);
        let yaml = "a:\n  b: 1\n  c:\n    - x\n    - y\nd: |\n  text\n  more\n";
        assert_eq!(folds_of(Language::Yaml, "a.yaml", yaml), vec![(0, 4, Block), (2, 4, Block), (5, 7, Block)]);
        let toml = "[package]\nname = \"x\"\nversion = \"1\"\n\n[deps]\na = [\n  1,\n]\n";
        assert_eq!(folds_of(Language::Toml, "a.toml", toml), vec![(0, 2, Block), (4, 7, Block), (5, 7, Block)]);
        let xml = "<Project>\n  <PropertyGroup>\n    <A>1</A>\n  </PropertyGroup>\n  <!-- c\n  d -->\n</Project>\n";
        assert_eq!(folds_of(Language::Xml, "a.csproj", xml), vec![(0, 6, Container), (1, 3, Block), (4, 5, Comment)]);
    }

    #[test]
    fn markdown_folds_by_headings_and_plain_text_by_indentation() {
        let md = "# A\ntext\n\n## B\nmore\n# C\nx\n```\ncode\n```\n";
        assert_eq!(folds_of(Language::Plain, "README.md", md), vec![(0, 4, Block), (3, 4, Block), (5, 9, Block), (7, 9, Block)]);
        let plain = "a\n  b\n  c\nd\n  e\n";
        assert_eq!(folds_of(Language::Plain, "notes.txt", plain), vec![(0, 2, Block), (3, 4, Block)]);
    }

    #[test]
    fn folds_follow_the_edits() {
        let mut buffer = Buffer::from_text("0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
        let mut folds = vec![(2, 5)];
        let apply = |buffer: &mut Buffer, folds: &mut Vec<(usize, usize)>, range: std::ops::Range<usize>, text: &str| {
            buffer.replace(range, text);
            for edit in buffer.take_syntax_edits() {
                follow_edit(folds, &edit);
            }
        };
        // A line added above moves the region down; text typed in the header keeps it.
        apply(&mut buffer, &mut folds, 0..0, "new\n");
        assert_eq!(folds, vec![(3, 6)]);
        let header = buffer.line_start(3) + 1;
        apply(&mut buffer, &mut folds, header..header, "x");
        assert_eq!(folds, vec![(3, 6)]);
        // The line before joined with the header: the region starts there.
        let join = buffer.line_start(3) - 1;
        apply(&mut buffer, &mut folds, join..join + 1, "");
        assert_eq!(folds, vec![(2, 5)]);
        // A change after the region leaves it; one in its hidden lines unfolds it.
        let after = buffer.line_start(8);
        apply(&mut buffer, &mut folds, after..after, "\n\n");
        assert_eq!(folds, vec![(2, 5)]);
        let hidden = buffer.line_start(4);
        apply(&mut buffer, &mut folds, hidden..hidden, "y");
        assert!(folds.is_empty());
        // Saved with the session.
        let mut saved = SavedFolds::default();
        saved.set(Path::new("/s/a.cs"), &[(1, 4), (6, 9)]);
        assert_eq!(SavedFolds::from_json(&saved.to_json()).of(Path::new("/s/a.cs")), vec![(1, 4), (6, 9)]);
    }
}
