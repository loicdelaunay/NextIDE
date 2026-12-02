//! Syntax highlighting and symbol extraction with tree-sitter.
//!
//! Parsing is incremental (edits are fed to the previous tree) and highlighting is only
//! computed for the byte range that is on screen, so cost is independent of file size.

use ropey::Rope;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::{InputEdit, Node, Parser, Query, QueryCursor, StreamingIterator, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    CSharp,
    Json,
    Xml,
    Plain,
}

impl Language {
    pub fn from_path(path: &Path) -> Self {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        match extension.as_str() {
            "cs" | "csx" => Self::CSharp,
            "json" => Self::Json,
            "xml" | "csproj" | "fsproj" | "vbproj" | "props" | "targets" | "xaml" | "axaml" | "resx" | "config" | "slnx" | "manifest"
            | "nuspec" | "svg" | "plist" | "appxmanifest" => Self::Xml,
            _ => Self::Plain,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CSharp => "C#",
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Plain => "Plain text",
        }
    }

    pub fn line_comment(self) -> Option<&'static str> {
        match self {
            Self::CSharp | Self::Json => Some("//"),
            _ => None,
        }
    }
}

/// Highlight classes the theme assigns colours to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Token {
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Constant,
    Property,
    Parameter,
    Variable,
    Operator,
    Punctuation,
    Attribute,
    Tag,
    Namespace,
}

fn token_for_capture(name: &str) -> Option<Token> {
    let head = name.split('.').next().unwrap_or(name);
    Some(match (head, name) {
        (_, "type.builtin") | (_, "constant.builtin") | (_, "variable.builtin") => Token::Keyword,
        (_, "variable.parameter") => Token::Parameter,
        (_, "string.special.key") => Token::Property,
        ("keyword", _) | ("include", _) | ("conditional", _) | ("repeat", _) | ("exception", _) => Token::Keyword,
        ("type", _) => Token::Type,
        ("function", _) | ("method", _) | ("constructor", _) => Token::Function,
        ("string", _) | ("character", _) => Token::String,
        ("number", _) | ("float", _) | ("boolean", _) => Token::Number,
        ("comment", _) => Token::Comment,
        ("constant", _) | ("label", _) => Token::Constant,
        ("property", _) | ("field", _) => Token::Property,
        ("parameter", _) => Token::Parameter,
        ("variable", _) => Token::Variable,
        ("operator", _) => Token::Operator,
        ("punctuation", _) => Token::Punctuation,
        ("attribute", _) => Token::Attribute,
        ("tag", _) => Token::Tag,
        ("module", _) | ("namespace", _) => Token::Namespace,
        _ => return None,
    })
}

/// Additions to the stock C# query: calls, member access, attributes, object creation.
const CSHARP_EXTRA: &str = r#"
(invocation_expression function: (identifier) @function)
(invocation_expression function: (member_access_expression name: (identifier) @function))
(invocation_expression function: (generic_name (identifier) @function))
(invocation_expression function: (member_access_expression name: (generic_name (identifier) @function)))
(object_creation_expression type: (identifier) @type)
(attribute name: (identifier) @attribute)
(parameter name: (identifier) @variable.parameter)
(property_declaration name: (identifier) @property)
"#;

/// The stock XML query only covers DTDs; this one colours elements and attributes.
const XML_QUERY: &str = r#"
(STag (Name) @tag)
(ETag (Name) @tag)
(EmptyElemTag (Name) @tag)
(Attribute (Name) @property)
(AttValue) @string
(Comment) @comment
(CDSect) @string
(EntityRef) @constant
(CharRef) @constant
(XMLDecl) @keyword
(PI) @comment
"#;

struct Grammar {
    language: tree_sitter::Language,
    query: Query,
    tokens: Vec<Option<Token>>,
}

fn grammar(language: Language) -> Option<&'static Grammar> {
    static CSHARP: OnceLock<Option<Grammar>> = OnceLock::new();
    static JSON: OnceLock<Option<Grammar>> = OnceLock::new();
    static XML: OnceLock<Option<Grammar>> = OnceLock::new();

    fn build(language: tree_sitter::Language, sources: &[String]) -> Option<Grammar> {
        // Try the richest query first; fall back if the grammar rejects a pattern.
        let query = sources.iter().find_map(|source| Query::new(&language, source).ok())?;
        let tokens = query.capture_names().iter().map(|name| token_for_capture(name)).collect();
        Some(Grammar { language, query, tokens })
    }

    match language {
        Language::CSharp => CSHARP
            .get_or_init(|| {
                let base = tree_sitter_c_sharp::HIGHLIGHTS_QUERY;
                build(tree_sitter_c_sharp::LANGUAGE.into(), &[format!("{base}\n{CSHARP_EXTRA}"), base.to_string()])
            })
            .as_ref(),
        Language::Json => JSON.get_or_init(|| build(tree_sitter_json::LANGUAGE.into(), &[tree_sitter_json::HIGHLIGHTS_QUERY.to_string()])).as_ref(),
        Language::Xml => XML.get_or_init(|| build(tree_sitter_xml::LANGUAGE_XML.into(), &[XML_QUERY.to_string(), tree_sitter_xml::XML_HIGHLIGHT_QUERY.to_string()])).as_ref(),
        Language::Plain => None,
    }
}

/// Incremental parse state of one open document.
pub struct Syntax {
    pub language: Language,
    grammar: &'static Grammar,
    parser: Parser,
    tree: Option<Tree>,
}

fn parse_rope(parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Option<Tree> {
    let length = rope.len_bytes();
    parser.parse_with_options(
        &mut |byte, _| {
            if byte >= length {
                return "";
            }
            let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
            &chunk[byte - chunk_start..]
        },
        old,
        None,
    )
}

impl Syntax {
    pub fn new(language: Language) -> Option<Self> {
        let grammar = grammar(language)?;
        let mut parser = Parser::new();
        parser.set_language(&grammar.language).ok()?;
        Some(Self { language, grammar, parser, tree: None })
    }

    /// Tells the tree about an edit; call before `reparse`.
    pub fn edit(&mut self, edit: &InputEdit) {
        if let Some(tree) = &mut self.tree {
            tree.edit(edit);
        }
    }

    /// Re-parses, reusing every subtree that the recorded edits did not touch.
    pub fn reparse(&mut self, rope: &Rope) {
        self.tree = parse_rope(&mut self.parser, rope, self.tree.as_ref());
    }

    pub fn has_tree(&self) -> bool {
        self.tree.is_some()
    }

    /// Highlight spans intersecting `bytes`, sorted by start, non-overlapping.
    pub fn highlights(&self, rope: &Rope, bytes: Range<usize>) -> Vec<(Range<usize>, Token)> {
        let Some(tree) = &self.tree else { return vec![] };
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(bytes.clone());
        let provider = |node: Node| {
            let range = node.byte_range();
            let end = range.end.min(rope.len_bytes());
            rope.byte_slice(range.start.min(end)..end).chunks().map(|chunk: &str| chunk.as_bytes())
        };
        let mut captures = cursor.captures(&self.grammar.query, tree.root_node(), provider);

        // Later patterns are more specific than earlier ones: they override on the same span.
        let mut spans: Vec<(Range<usize>, Token, usize)> = Vec::new();
        while let Some((matched, index)) = StreamingIterator::next(&mut captures) {
            let capture = matched.captures()[*index];
            let Some(token) = self.grammar.tokens[capture.index as usize] else { continue };
            let range = capture.node.byte_range();
            if range.end <= bytes.start || range.start >= bytes.end || range.is_empty() {
                continue;
            }
            spans.push((range, token, matched.pattern_index));
        }
        let window = bytes.start.min(rope.len_bytes())..bytes.end.min(rope.len_bytes());
        flatten(spans, window)
    }

    /// The blocks enclosing `line` (namespace, type, member, if/for/…): for each, the row of
    /// its header (the line with its name, past attributes) and its last row. Outermost first.
    pub fn scopes_at(&self, rope: &Rope, line: usize) -> Vec<(usize, usize)> {
        let Some(tree) = &self.tree else { return vec![] };
        if line >= rope.len_lines() {
            return vec![];
        }
        let text: String = rope.line(line).chars().collect();
        let indent = text.len() - text.trim_start().len();
        let point = tree_sitter::Point { row: line, column: indent };
        let Some(mut node) = tree.root_node().descendant_for_point_range(point, point) else { return vec![] };
        let mut scopes: Vec<(usize, usize)> = Vec::new();
        loop {
            if is_scope(node.kind()) {
                let header = node.child_by_field_name("name").map(|n| n.start_position().row).unwrap_or(node.start_position().row);
                let end = node.end_position().row;
                if header < line && end >= line && end > header && !scopes.iter().any(|s| s.0 == header) {
                    scopes.push((header, end));
                }
            }
            match node.parent() {
                Some(parent) => node = parent,
                None => break,
            }
        }
        scopes.reverse();
        scopes
    }

    /// Declarations in the document (C# only), in source order.
    pub fn symbols(&self, rope: &Rope) -> Vec<Symbol> {
        if self.language != Language::CSharp {
            return vec![];
        }
        let Some(tree) = &self.tree else { return vec![] };
        let text = rope.to_string();
        collect_symbols(tree.root_node(), text.as_bytes())
    }
}

/// Resolves overlaps by painting: wider spans first, so inner (more specific) spans win
/// over the ones that contain them, and for identical spans the pattern declared last wins.
/// The window is the visible byte range, so this stays proportional to what is on screen.
fn flatten(mut spans: Vec<(Range<usize>, Token, usize)>, window: Range<usize>) -> Vec<(Range<usize>, Token)> {
    if window.is_empty() {
        return vec![];
    }
    spans.sort_by(|a, b| (b.0.end - b.0.start).cmp(&(a.0.end - a.0.start)).then(a.2.cmp(&b.2)));
    let mut cells: Vec<Option<Token>> = vec![None; window.end - window.start];
    for (range, token, _) in spans {
        let start = range.start.max(window.start) - window.start;
        let end = range.end.min(window.end) - window.start;
        cells[start..end].fill(Some(token));
    }

    let mut result = Vec::new();
    let mut run_start = 0;
    for index in 1..=cells.len() {
        if index == cells.len() || cells[index] != cells[run_start] {
            if let Some(token) = cells[run_start] {
                result.push((window.start + run_start..window.start + index, token));
            }
            run_start = index;
        }
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SymbolKind {
    Class = 1,
    Struct,
    Interface,
    Enum,
    Record,
    Delegate,
    Method,
    Property,
    Field,
    Event,
    EnumMember,
    Constructor,
}

impl SymbolKind {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Class,
            2 => Self::Struct,
            3 => Self::Interface,
            4 => Self::Enum,
            5 => Self::Record,
            6 => Self::Delegate,
            7 => Self::Method,
            8 => Self::Property,
            9 => Self::Field,
            10 => Self::Event,
            11 => Self::EnumMember,
            _ => Self::Constructor,
        }
    }

    pub fn is_type(self) -> bool {
        (self as u8) <= 6
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Struct => "struct",
            Self::Interface => "interface",
            Self::Enum => "enum",
            Self::Record => "record",
            Self::Delegate => "delegate",
            Self::Method => "method",
            Self::Property => "property",
            Self::Field => "field",
            Self::Event => "event",
            Self::EnumMember => "enum member",
            Self::Constructor => "constructor",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Enclosing namespace and types, dot separated.
    pub container: String,
    /// 1-based line, 1-based column (in bytes, which equals chars for ASCII identifiers).
    pub line: usize,
    pub column: usize,
    /// Nesting depth among types, for outline indentation.
    pub depth: usize,
}

/// Syntax nodes that open a block worth pinning at the top of the editor ("sticky lines").
fn is_scope(kind: &str) -> bool {
    matches!(
        kind,
        // C#
        "namespace_declaration" | "class_declaration" | "struct_declaration" | "interface_declaration" | "record_declaration"
            | "record_struct_declaration" | "enum_declaration" | "method_declaration" | "constructor_declaration" | "destructor_declaration"
            | "operator_declaration" | "conversion_operator_declaration" | "property_declaration" | "indexer_declaration" | "event_declaration"
            | "accessor_declaration" | "local_function_statement" | "if_statement" | "else_clause" | "for_statement" | "foreach_statement"
            | "while_statement" | "do_statement" | "switch_statement" | "switch_section" | "try_statement" | "catch_clause" | "finally_clause"
            | "using_statement" | "lock_statement"
            // Rust
            | "function_item" | "impl_item" | "trait_item" | "mod_item" | "struct_item" | "enum_item" | "match_expression" | "match_arm"
            | "if_expression" | "for_expression" | "while_expression" | "loop_expression" | "closure_expression"
            // Go, JavaScript / TypeScript, C / C++
            | "function_declaration" | "method_definition" | "type_declaration" | "class_body" | "for_in_statement" | "function_definition"
            | "class_specifier" | "struct_specifier" | "namespace_definition" | "enum_specifier" | "case_statement" | "arrow_function"
            | "function_expression" | "generator_function_declaration"
            // Data files: multi-line keys
            | "pair" | "block_mapping_pair" | "element"
    )
}

/// Parses C# source and lists its declarations (used by the indexer, thread-safe).
pub fn extract_symbols(source: &str) -> Vec<Symbol> {
    let Some(grammar) = grammar(Language::CSharp) else { return vec![] };
    let mut parser = Parser::new();
    if parser.set_language(&grammar.language).is_err() {
        return vec![];
    }
    match parser.parse(source, None) {
        Some(tree) => collect_symbols(tree.root_node(), source.as_bytes()),
        None => vec![],
    }
}

fn collect_symbols(root: Node, source: &[u8]) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    let mut containers: Vec<String> = Vec::new();
    walk_symbols(root, source, &mut containers, 0, &mut symbols);
    symbols
}

fn name_of(node: Node, source: &[u8]) -> Option<(String, tree_sitter::Point)> {
    let name = node.child_by_field_name("name")?;
    let text = std::str::from_utf8(&source[name.byte_range()]).ok()?;
    Some((text.to_string(), name.start_position()))
}

fn walk_symbols(node: Node, source: &[u8], containers: &mut Vec<String>, depth: usize, out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    let mut pushed_file_scoped = false;
    for child in node.named_children(&mut cursor) {
        let kind = match child.kind() {
            "class_declaration" => Some(SymbolKind::Class),
            "struct_declaration" => Some(SymbolKind::Struct),
            "interface_declaration" => Some(SymbolKind::Interface),
            "enum_declaration" => Some(SymbolKind::Enum),
            "record_declaration" | "record_struct_declaration" => Some(SymbolKind::Record),
            "delegate_declaration" => Some(SymbolKind::Delegate),
            "method_declaration" => Some(SymbolKind::Method),
            "constructor_declaration" => Some(SymbolKind::Constructor),
            "property_declaration" | "indexer_declaration" => Some(SymbolKind::Property),
            "event_declaration" => Some(SymbolKind::Event),
            "enum_member_declaration" => Some(SymbolKind::EnumMember),
            _ => None,
        };
        let push = |name: &str, position: tree_sitter::Point, kind: SymbolKind, containers: &[String], out: &mut Vec<Symbol>| {
            out.push(Symbol { name: name.to_string(), kind, container: containers.join("."), line: position.row + 1, column: position.column + 1, depth });
        };

        match child.kind() {
            "namespace_declaration" => {
                if let Some((name, _)) = name_of(child, source) {
                    containers.push(name);
                    walk_symbols(child, source, containers, depth, out);
                    containers.pop();
                }
            }
            "file_scoped_namespace_declaration" => {
                if let Some((name, _)) = name_of(child, source) {
                    containers.push(name);
                    pushed_file_scoped = true;
                    // Older grammar versions nest the declarations inside the node.
                    walk_symbols(child, source, containers, depth, out);
                }
            }
            "field_declaration" | "event_field_declaration" => {
                let symbol_kind = if child.kind() == "field_declaration" { SymbolKind::Field } else { SymbolKind::Event };
                let mut inner = child.walk();
                for declaration in child.named_children(&mut inner).filter(|n| n.kind() == "variable_declaration") {
                    let mut declarators = declaration.walk();
                    for declarator in declaration.named_children(&mut declarators).filter(|n| n.kind() == "variable_declarator") {
                        let name_node = declarator.child_by_field_name("name").or_else(|| declarator.named_child(0));
                        if let Some(name_node) = name_node {
                            if let Ok(name) = std::str::from_utf8(&source[name_node.byte_range()]) {
                                push(name, name_node.start_position(), symbol_kind, containers, out);
                            }
                        }
                    }
                }
            }
            "declaration_list" | "enum_member_declaration_list" | "global_statement" => walk_symbols(child, source, containers, depth, out),
            _ => {
                if let Some(symbol_kind) = kind {
                    if let Some((name, position)) = name_of(child, source) {
                        push(&name, position, symbol_kind, containers, out);
                        if symbol_kind.is_type() {
                            containers.push(name);
                            walk_symbols(child, source, containers, depth + 1, out);
                            containers.pop();
                        }
                    }
                }
            }
        }
    }
    if pushed_file_scoped {
        containers.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"using System;

namespace App.Services;

/// <summary>Greets people.</summary>
public class UserService : IService
{
    private readonly int _retryCount = 3;
    public string DisplayName { get; set; } = "";
    public event EventHandler? Changed;

    public UserService(int retries) { _retryCount = retries; }

    [Obsolete]
    public void RegisterUser(string name)
    {
        var message = $"Hello {name}"; // greet
        Console.WriteLine(message);
    }

    public enum Mode { Fast, Slow }
}

public record Customer(string Name);
public interface IService { }
"#;

    fn token_at(spans: &[(Range<usize>, Token)], source: &str, needle: &str) -> Option<Token> {
        let start = source.find(needle).unwrap();
        spans.iter().find(|(range, _)| range.start <= start && start < range.end).map(|(_, token)| *token)
    }

    #[test]
    fn csharp_is_highlighted() {
        let rope = Rope::from_str(SOURCE);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());

        assert!(spans.windows(2).all(|w| w[0].0.end <= w[1].0.start), "spans must not overlap");
        assert_eq!(token_at(&spans, SOURCE, "using System"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, SOURCE, "public class"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, SOURCE, "UserService : IService"), Some(Token::Type));
        assert_eq!(token_at(&spans, SOURCE, "RegisterUser(string"), Some(Token::Function));
        assert_eq!(token_at(&spans, SOURCE, "WriteLine(message)"), Some(Token::Function));
        assert_eq!(token_at(&spans, SOURCE, "\"\";"), Some(Token::String));
        assert_eq!(token_at(&spans, SOURCE, "3;"), Some(Token::Number));
        assert_eq!(token_at(&spans, SOURCE, "// greet"), Some(Token::Comment));
        assert_eq!(token_at(&spans, SOURCE, "/// <summary>"), Some(Token::Comment));
        assert_eq!(token_at(&spans, SOURCE, "Obsolete]"), Some(Token::Attribute));
        assert_eq!(token_at(&spans, SOURCE, "string name)"), Some(Token::Keyword));
    }

    #[test]
    fn only_the_requested_range_is_highlighted() {
        let rope = Rope::from_str(SOURCE);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        let start = SOURCE.find("public void RegisterUser").unwrap();
        let end = start + 40;
        let spans = syntax.highlights(&rope, start..end);
        assert!(!spans.is_empty());
        assert!(spans.iter().all(|(range, _)| range.end > start && range.start < end));
    }

    #[test]
    fn edits_are_reparsed_incrementally() {
        let mut text = String::from("class A { void M() { int x = 1; } }");
        let mut rope = Rope::from_str(&text);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        assert_eq!(syntax.symbols(&rope).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["A", "M"]);

        // Insert a second method before the closing brace.
        let at = text.rfind('}').unwrap();
        let inserted = "void N() { } ";
        text.insert_str(at, inserted);
        rope.insert(at, inserted);
        let point = |byte: usize| tree_sitter::Point { row: 0, column: byte };
        syntax.edit(&InputEdit {
            start_byte: at,
            old_end_byte: at,
            new_end_byte: at + inserted.len(),
            start_position: point(at),
            old_end_position: point(at),
            new_end_position: point(at + inserted.len()),
        });
        syntax.reparse(&rope);
        assert_eq!(syntax.symbols(&rope).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["A", "M", "N"]);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(token_at(&spans, &text, "N()"), Some(Token::Function));
    }

    #[test]
    fn symbols_carry_kind_container_and_position() {
        let symbols = extract_symbols(SOURCE);
        let find = |name: &str| symbols.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} missing: {symbols:?}"));

        let service = find("UserService");
        assert_eq!((service.kind, service.container.as_str(), service.line, service.depth), (SymbolKind::Class, "App.Services", 6, 0));
        let register = find("RegisterUser");
        assert_eq!((register.kind, register.container.as_str(), register.line, register.depth), (SymbolKind::Method, "App.Services.UserService", 15, 1));
        assert_eq!(find("_retryCount").kind, SymbolKind::Field);
        assert_eq!(find("DisplayName").kind, SymbolKind::Property);
        assert_eq!(find("Changed").kind, SymbolKind::Event);
        assert_eq!((find("Fast").kind, find("Fast").container.as_str()), (SymbolKind::EnumMember, "App.Services.UserService.Mode"));
        assert_eq!(find("Customer").kind, SymbolKind::Record);
        assert_eq!(find("IService").kind, SymbolKind::Interface);
        assert!(symbols.iter().any(|s| s.kind == SymbolKind::Constructor && s.name == "UserService"));
    }

    #[test]
    fn enclosing_scopes_are_found_for_sticky_lines() {
        let rope = Rope::from_str(SOURCE);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        let line_of = |needle: &str| SOURCE[..SOURCE.find(needle).unwrap()].matches('\n').count();
        // Inside RegisterUser's body: the class header (not its doc comment) and the method header.
        let inside = line_of("Console.WriteLine(message)");
        let scopes = syntax.scopes_at(&rope, inside);
        let headers: Vec<usize> = scopes.iter().map(|s| s.0).collect();
        assert_eq!(headers, [line_of("public class UserService"), line_of("public void RegisterUser")]);
        assert!(scopes.iter().all(|(start, end)| start < &inside && end >= &inside));
        // At the top level there is nothing to pin.
        assert!(syntax.scopes_at(&rope, 0).is_empty());
    }

    #[test]
    fn json_and_xml_are_highlighted() {
        let json = r#"{ "name": "demo", "count": 3, "ok": true }"#;
        let rope = Rope::from_str(json);
        let mut syntax = Syntax::new(Language::Json).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(token_at(&spans, json, "\"demo\""), Some(Token::String));
        assert_eq!(token_at(&spans, json, "3,"), Some(Token::Number));

        let xml = r#"<Project Sdk="Microsoft.NET.Sdk"><!-- note --><TargetFramework>net10.0</TargetFramework></Project>"#;
        let rope = Rope::from_str(xml);
        let mut syntax = Syntax::new(Language::Xml).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(token_at(&spans, xml, "Project Sdk"), Some(Token::Tag));
        assert_eq!(token_at(&spans, xml, "\"Microsoft.NET.Sdk\""), Some(Token::String));
        assert_eq!(token_at(&spans, xml, "<!-- note"), Some(Token::Comment));

        assert_eq!(Language::from_path(Path::new("App.csproj")), Language::Xml);
        assert_eq!(Language::from_path(Path::new("Program.CS")), Language::CSharp);
        assert_eq!(Language::from_path(Path::new("notes.txt")), Language::Plain);
        assert!(Syntax::new(Language::Plain).is_none());
    }
}
