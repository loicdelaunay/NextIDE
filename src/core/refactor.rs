//! Refactorings computed by NextIDE itself from the syntax tree, and the sorting of the
//! language server's code actions for the "Refactor This" and "Generate" popups: C# "Move type
//! to matching file" and "Rename file to match type", the declaration "Safe delete" removes,
//! and the namespace a file's folder implies.

use super::syntax::Language;
use std::ops::Range;
use std::path::{Path, PathBuf};
use tree_sitter::{Node, Parser, Tree};

/// A syntax tree of `text`, for the languages NextIDE refactors.
pub fn parse(language: Language, text: &str) -> Option<Tree> {
    let grammar: tree_sitter::Language = match language {
        Language::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
        Language::Go => tree_sitter_go::LANGUAGE.into(),
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::C => tree_sitter_c::LANGUAGE.into(),
        Language::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        _ => return None,
    };
    let mut parser = Parser::new();
    parser.set_language(&grammar).ok()?;
    parser.parse(text, None)
}

pub fn text_of<'s>(node: Node, source: &'s str) -> &'s str {
    source.get(node.byte_range()).unwrap_or("")
}

// ------------------------------------------------------------- code actions

/// Where an action of the language server goes in the popups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Extract,
    Inline,
    Move,
    Other,
    /// Constructors, members, overrides, interface implementations: the Generate popup.
    Generate,
    /// Fixes of problems: Alt+Enter only.
    Fix,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Extract => "EXTRACT / INTRODUCE",
            Group::Inline => "INLINE",
            Group::Move => "MOVE",
            Group::Other => "OTHER",
            Group::Generate => "GENERATE",
            Group::Fix => "FIXES",
        }
    }
}

/// The group of a code action, from its kind and, as servers name kinds loosely, its title.
pub fn group_of(title: &str, kind: &str) -> Group {
    let lower = title.trim().to_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| lower.starts_with(p));
    if starts(&["generate", "implement", "override ", "create constructor", "add constructor", "add 'debuggerdisplay'", "add debuggerdisplay", "create and assign", "initialize field from", "initialize property from"]) {
        return Group::Generate;
    }
    if kind.starts_with("quickfix") {
        return Group::Fix;
    }
    if kind.starts_with("refactor.extract") || starts(&["extract", "introduce"]) {
        return Group::Extract;
    }
    if kind.starts_with("refactor.inline") || starts(&["inline"]) {
        return Group::Inline;
    }
    if kind.starts_with("refactor.move") || starts(&["move ", "rename file", "rename type to", "change namespace", "sync namespace", "pull ", "push "]) {
        return Group::Move;
    }
    Group::Other
}

/// Whether a server action is a refactoring ("refactor…" kind, or no kind and no problem fixed).
pub fn is_refactoring(kind: &str, fixes_problem: bool) -> bool {
    kind.starts_with("refactor") || (kind.is_empty() && !fixes_problem)
}

// ----------------------------------------------------------- C# type ⇄ file

const CSHARP_TYPES: &[&str] = &["class_declaration", "struct_declaration", "interface_declaration", "enum_declaration", "record_declaration", "record_struct_declaration", "delegate_declaration"];

/// A type declared at the top of a C# file (in no other type).
#[derive(Debug, Clone, PartialEq)]
pub struct TopType {
    pub name: String,
    /// The declaration, with its doc comments and attributes, as whole lines.
    pub lines: Range<usize>,
    /// The declaration node itself.
    pub node: Range<usize>,
    /// Its name.
    pub name_range: Range<usize>,
}

/// Start of the line holding `byte`.
fn line_start(source: &str, byte: usize) -> usize {
    source[..byte.min(source.len())].rfind('\n').map(|i| i + 1).unwrap_or(0)
}

/// Past the line break of the line holding `byte`.
fn line_end(source: &str, byte: usize) -> usize {
    let byte = byte.min(source.len());
    source[byte..].find('\n').map(|i| byte + i + 1).unwrap_or(source.len())
}

/// `range` widened to whole lines when nothing else shares them, with the comments and
/// attributes right above it (`prefix_kinds`) taken along.
fn whole_lines(node: Node, source: &str, prefix_kinds: &[&str]) -> Range<usize> {
    let mut start = node.start_byte();
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous {
        let gap = &source[sibling.end_byte()..start];
        if !prefix_kinds.contains(&sibling.kind()) || gap.matches('\n').count() > 1 || !gap.trim().is_empty() {
            break;
        }
        start = sibling.start_byte();
        previous = sibling.prev_sibling();
    }
    let first = line_start(source, start);
    let last = line_end(source, node.end_byte());
    let alone = source[first..start].trim().is_empty() && source[node.end_byte()..last].trim().is_empty();
    if alone { first..last } else { start..node.end_byte() }
}

/// The types declared at the top of a C# file, in order.
pub fn csharp_top_types(source: &str) -> Vec<TopType> {
    let Some(tree) = parse(Language::CSharp, source) else { return Vec::new() };
    let mut types = Vec::new();
    let mut visit = |list: Node| {
        let mut cursor = list.walk();
        for child in list.children(&mut cursor) {
            if CSHARP_TYPES.contains(&child.kind()) {
                if let Some(name) = child.child_by_field_name("name") {
                    types.push(TopType { name: text_of(name, source).to_string(), lines: whole_lines(child, source, &["comment"]), node: child.byte_range(), name_range: name.byte_range() });
                }
            }
        }
    };
    let root = tree.root_node();
    visit(root);
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() == "namespace_declaration" {
            if let Some(body) = child.child_by_field_name("body") {
                visit(body);
            }
        }
    }
    types
}

/// The type a C# file is about: its only top-level type, or the one named like the file.
pub fn main_type(source: &str, file_stem: &str) -> Option<TopType> {
    let types = csharp_top_types(source);
    if types.len() == 1 {
        return types.into_iter().next();
    }
    types.into_iter().find(|t| t.name == file_stem)
}

/// "Rename file to match type": the type at `byte` (or the only one) when its name differs
/// from the file's.
pub fn type_for_file_rename(source: &str, file_stem: &str, byte: usize) -> Option<TopType> {
    let types = csharp_top_types(source);
    let chosen = if types.len() == 1 { types.into_iter().next() } else { types.into_iter().find(|t| t.node.contains(&byte)) }?;
    (chosen.name != file_stem).then_some(chosen)
}

/// The result of "Move type to matching file": the file without the type, and the new file.
#[derive(Debug, Clone, PartialEq)]
pub struct MovedType {
    pub name: String,
    pub remaining: String,
    pub new_file: String,
}

/// "Move type to matching file": the type at `byte` goes to a file of its own (with the
/// usings and namespace of this one) when the file declares other types and is not named
/// after it.
pub fn move_type_to_file(source: &str, file_stem: &str, byte: usize) -> Option<MovedType> {
    let types = csharp_top_types(source);
    if types.len() < 2 {
        return None;
    }
    let moved = types.iter().find(|t| t.node.contains(&byte))?.clone();
    if moved.name == file_stem {
        return None;
    }
    let tree = parse(Language::CSharp, source)?;
    let root = tree.root_node();
    let mut header = String::new();
    let mut namespace: Option<(String, bool)> = None;
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        match child.kind() {
            "using_directive" | "extern_alias_directive" => {
                header.push_str(text_of(child, source).trim());
                header.push('\n');
            }
            "file_scoped_namespace_declaration" => namespace = child.child_by_field_name("name").map(|n| (text_of(n, source).to_string(), true)),
            "namespace_declaration" if child.byte_range().contains(&moved.node.start) => {
                namespace = child.child_by_field_name("name").map(|n| (text_of(n, source).to_string(), false));
                // Usings inside the namespace go along too.
                if let Some(body) = child.child_by_field_name("body") {
                    let mut inner = body.walk();
                    for using in body.children(&mut inner).filter(|n| n.kind() == "using_directive") {
                        header.push_str(text_of(using, source).trim());
                        header.push('\n');
                    }
                }
            }
            _ => {}
        }
    }
    let declaration = &source[moved.lines.clone()];
    let declaration = if declaration.ends_with('\n') { declaration.to_string() } else { format!("{declaration}\n") };
    let mut new_file = String::new();
    if !header.is_empty() {
        new_file.push_str(&header);
        new_file.push('\n');
    }
    match namespace {
        Some((name, true)) => new_file.push_str(&format!("namespace {name};\n\n{declaration}")),
        Some((name, false)) => new_file.push_str(&format!("namespace {name}\n{{\n{declaration}}}\n")),
        None => new_file.push_str(&declaration),
    }
    let mut remaining = String::with_capacity(source.len());
    remaining.push_str(&source[..moved.lines.start]);
    remaining.push_str(&source[moved.lines.end..]);
    Some(MovedType { name: moved.name, remaining: collapse_blank_lines(&remaining, moved.lines.start), new_file })
}

/// What was left around a removal (at `at`) tidied: no blank line doubled, none left after an
/// opening brace or before a closing one or the end of the file.
fn collapse_blank_lines(text: &str, at: usize) -> String {
    let at = at.min(text.len());
    let (before, after) = text.split_at(at);
    let blank_before = before.is_empty() || before.ends_with("\n\n") || before.ends_with("\n\r\n");
    let last_line = before.trim_end_matches(['\n', '\r']).rsplit('\n').next().unwrap_or("");
    let after_brace = before.ends_with('\n') && last_line.trim_end().ends_with('{');
    let after_trimmed = after.trim_start_matches([' ', '\t']);
    let newline = if after_trimmed.starts_with("\r\n") { 2 } else if after_trimmed.starts_with('\n') { 1 } else { 0 };
    if (blank_before || after_brace) && newline > 0 {
        return format!("{before}{}", &after[after.len() - after_trimmed.len() + newline..]);
    }
    if !before.is_empty() && blank_before && (after_trimmed.starts_with('}') || after.trim().is_empty()) {
        let cut = if before.ends_with("\r\n") { 2 } else { 1 };
        return format!("{}{after}", &before[..before.len() - cut]);
    }
    text.to_string()
}

/// The namespace a C# file's folder implies: the project's root namespace (or its name),
/// then the folders from the project to the file.
pub fn namespace_for(project_dir: &Path, root_namespace: &str, file: &Path) -> Option<String> {
    let relative = file.parent()?.strip_prefix(project_dir).ok()?;
    let mut parts = vec![root_namespace.to_string()];
    for part in relative.components() {
        let name = part.as_os_str().to_string_lossy();
        // Folder names that are not identifiers are made into ones, as Visual Studio does.
        let cleaned: String = name.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect();
        let cleaned = if cleaned.chars().next().is_some_and(|c| c.is_ascii_digit()) { format!("_{cleaned}") } else { cleaned };
        parts.push(cleaned);
    }
    Some(parts.join("."))
}

/// The edit that changes a file's only `namespace X;` (file-scoped) declaration to `name`:
/// the byte range of the old name and the old name. `None` when the file has no file-scoped
/// namespace, several namespaces, or already the right one.
pub fn file_scoped_namespace_edit(source: &str, name: &str) -> Option<(Range<usize>, String)> {
    let tree = parse(Language::CSharp, source)?;
    let root = tree.root_node();
    let mut cursor = root.walk();
    let namespaces: Vec<Node> = root.children(&mut cursor).filter(|n| n.kind().ends_with("namespace_declaration")).collect();
    let [only] = namespaces.as_slice() else { return None };
    if only.kind() != "file_scoped_namespace_declaration" {
        return None;
    }
    let current = only.child_by_field_name("name")?;
    let old = text_of(current, source).to_string();
    (old != name).then(|| (current.byte_range(), old))
}

/// The project folder and root namespace of a .csproj (`<RootNamespace>`, else the project's
/// file name).
pub fn root_namespace(project: &Path) -> (PathBuf, String) {
    let dir = project.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = project.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let text = std::fs::read_to_string(project).unwrap_or_default();
    let declared = text.split("<RootNamespace>").nth(1).and_then(|rest| rest.split("</RootNamespace>").next()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && !s.contains('$'));
    (dir, declared.unwrap_or_else(|| stem.replace(['-', ' '], "_")))
}

// ------------------------------------------------------------- safe delete

/// A declaration Safe delete can remove: its name, the name's range (to ask for usages) and
/// what to delete (whole lines with its doc comments and attributes).
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub name_range: Range<usize>,
    pub delete: Range<usize>,
}

const DECLARATIONS: &[&str] = &[
    // C#
    "class_declaration", "struct_declaration", "interface_declaration", "enum_declaration", "record_declaration", "record_struct_declaration",
    "delegate_declaration", "method_declaration", "property_declaration", "constructor_declaration", "event_declaration", "local_function_statement",
    "enum_member_declaration", "operator_declaration",
    // Rust
    "function_item", "struct_item", "enum_item", "trait_item", "const_item", "static_item", "type_item", "mod_item", "union_item",
    // Go
    "function_declaration", "method_declaration",
    // JavaScript / TypeScript
    "class_declaration", "method_definition", "interface_declaration", "type_alias_declaration", "abstract_class_declaration",
    // Python
    "function_definition", "class_definition",
];

const PREFIXES: &[&str] = &["comment", "line_comment", "block_comment", "attribute_item", "decorator"];

/// The declaration whose name is at `byte` (the caret on the name, as for Rename).
pub fn declaration_at(language: Language, source: &str, byte: usize) -> Option<Declaration> {
    let tree = parse(language, source)?;
    let mut node = tree.root_node().descendant_for_byte_range(byte, byte)?;
    loop {
        if let Some(name) = node.child_by_field_name("name").filter(|n| n.start_byte() <= byte && byte <= n.end_byte()) {
            let mut target = node;
            match node.kind() {
                // `int count;` / `var x = …;`: the whole field when it declares one variable.
                "variable_declarator" => {
                    let declaration = node.parent().filter(|p| p.kind() == "variable_declaration")?;
                    if declaration.named_children(&mut declaration.walk()).filter(|n| n.kind() == "variable_declarator").count() != 1 {
                        return None;
                    }
                    target = declaration.parent().filter(|p| matches!(p.kind(), "field_declaration" | "event_field_declaration"))?;
                }
                // Go: `type Point struct {…}`.
                "type_spec" => {
                    let declaration = node.parent().filter(|p| p.kind() == "type_declaration")?;
                    if declaration.named_children(&mut declaration.walk()).filter(|n| n.kind() == "type_spec").count() != 1 {
                        return None;
                    }
                    target = declaration;
                }
                kind if DECLARATIONS.contains(&kind) => {}
                _ => return None,
            }
            // Python: the decorators go too.
            if let Some(parent) = target.parent().filter(|p| p.kind() == "decorated_definition") {
                target = parent;
            }
            return Some(Declaration { name: text_of(name, source).to_string(), name_range: name.byte_range(), delete: whole_lines(target, source, PREFIXES) });
        }
        node = node.parent()?;
    }
}

/// `source` without `range`, a blank line left over collapsed.
pub fn delete_range(source: &str, range: Range<usize>) -> String {
    let mut text = String::with_capacity(source.len());
    text.push_str(&source[..range.start]);
    text.push_str(&source[range.end..]);
    collapse_blank_lines(&text, range.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_actions_are_grouped_like_rider() {
        assert_eq!(group_of("Extract method", "refactor.extract"), Group::Extract);
        assert_eq!(group_of("Introduce local for 'a + b'", "refactor"), Group::Extract);
        assert_eq!(group_of("Inline temporary variable", "refactor"), Group::Inline);
        assert_eq!(group_of("Move type to Circle.cs", "refactor"), Group::Move);
        assert_eq!(group_of("Generate constructor 'Point(int, int)'", "refactor"), Group::Generate);
        assert_eq!(group_of("Implement interface", "quickfix"), Group::Generate);
        assert_eq!(group_of("Add using System.Text;", "quickfix"), Group::Fix);
        assert_eq!(group_of("Convert to block body", "refactor.rewrite"), Group::Other);
        assert!(is_refactoring("refactor.rewrite", false) && is_refactoring("", false) && !is_refactoring("quickfix", false) && !is_refactoring("", true));
    }

    const SHAPES: &str = "using System;\nusing System.Linq;\n\nnamespace Calc;\n\n/// <summary>A shape.</summary>\npublic interface IShape\n{\n    double Area();\n}\n\n[Serializable]\npublic class Circle : IShape\n{\n    public double Area() => 1;\n}\n\npublic class Square : IShape\n{\n    public double Area() => 4;\n}\n";

    #[test]
    fn top_level_types_are_found_with_their_comments_and_attributes() {
        let types = csharp_top_types(SHAPES);
        assert_eq!(types.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["IShape", "Circle", "Square"]);
        assert!(SHAPES[types[0].lines.clone()].starts_with("/// <summary>"));
        assert!(SHAPES[types[1].lines.clone()].starts_with("[Serializable]"));
        assert_eq!(main_type(SHAPES, "Circle").unwrap().name, "Circle");
        assert!(main_type(SHAPES, "Shapes").is_none());
        let single = "namespace A\n{\n    public record Point(int X, int Y);\n}\n";
        assert_eq!(main_type(single, "Whatever").unwrap().name, "Point");
        let at = SHAPES.find("Square :").unwrap();
        assert_eq!(type_for_file_rename(SHAPES, "Shapes", at).unwrap().name, "Square");
        assert!(type_for_file_rename(single, "Point", 20).is_none());
    }

    #[test]
    fn a_type_moves_to_its_own_file_with_usings_and_namespace() {
        let at = SHAPES.find("class Circle").unwrap();
        let moved = move_type_to_file(SHAPES, "Shapes", at).unwrap();
        assert_eq!(moved.name, "Circle");
        assert_eq!(moved.new_file, "using System;\nusing System.Linq;\n\nnamespace Calc;\n\n[Serializable]\npublic class Circle : IShape\n{\n    public double Area() => 1;\n}\n");
        assert_eq!(moved.remaining, "using System;\nusing System.Linq;\n\nnamespace Calc;\n\n/// <summary>A shape.</summary>\npublic interface IShape\n{\n    double Area();\n}\n\npublic class Square : IShape\n{\n    public double Area() => 4;\n}\n");
        // The last type of the file: no blank line left at the end.
        let last = move_type_to_file(SHAPES, "Shapes", SHAPES.find("class Square").unwrap()).unwrap();
        assert!(last.remaining.ends_with("double Area() => 1;\n}\n"));
        // Block namespaces are kept as blocks.
        let block = "namespace App.Models\n{\n    public class A { }\n\n    public class B { }\n}\n";
        let moved = move_type_to_file(block, "A", block.find("class B").unwrap()).unwrap();
        assert_eq!(moved.new_file, "namespace App.Models\n{\n    public class B { }\n}\n");
        assert_eq!(moved.remaining, "namespace App.Models\n{\n    public class A { }\n}\n");
        // A file named after the type, or with one type, has nothing to move.
        assert!(move_type_to_file(block, "B", block.find("class B").unwrap()).is_none());
        assert!(move_type_to_file("class Only { }\n", "Other", 7).is_none());
    }

    #[test]
    fn namespaces_follow_folders() {
        let project = Path::new("/src/Calc");
        assert_eq!(namespace_for(project, "Calc", Path::new("/src/Calc/Models/2D Shapes/Circle.cs")).as_deref(), Some("Calc.Models._2D_Shapes"));
        assert_eq!(namespace_for(project, "Calc", Path::new("/src/Calc/Circle.cs")).as_deref(), Some("Calc"));
        assert!(namespace_for(project, "Calc", Path::new("/elsewhere/Circle.cs")).is_none());
        let source = "using System;\n\nnamespace Calc;\n\nclass A { }\n";
        let (range, old) = file_scoped_namespace_edit(source, "Calc.Models").unwrap();
        assert_eq!((&source[range], old.as_str()), ("Calc", "Calc"));
        assert!(file_scoped_namespace_edit(source, "Calc").is_none());
        assert!(file_scoped_namespace_edit("namespace A { class B { } }", "C").is_none());
    }

    #[test]
    fn safe_delete_finds_the_declaration_under_the_caret() {
        let source = "class Calc\n{\n    /// <summary>Adds.</summary>\n    public int Add(int a, int b) => a + b;\n\n    private int count;\n    private int x, y;\n\n    public int Sub(int a, int b) => a - b;\n}\n";
        let at = source.find("Add(").unwrap() + 1;
        let declaration = declaration_at(Language::CSharp, source, at).unwrap();
        assert_eq!(declaration.name, "Add");
        assert!(source[declaration.delete.clone()].starts_with("    /// <summary>"));
        assert_eq!(delete_range(source, declaration.delete), "class Calc\n{\n    private int count;\n    private int x, y;\n\n    public int Sub(int a, int b) => a - b;\n}\n");
        let field = declaration_at(Language::CSharp, source, source.find("count").unwrap()).unwrap();
        assert_eq!(&source[field.delete.clone()], "    private int count;\n");
        // Several variables in one field, or the caret off a name: nothing to delete.
        assert!(declaration_at(Language::CSharp, source, source.find("x, y").unwrap()).is_none());
        assert!(declaration_at(Language::CSharp, source, source.find("a + b").unwrap()).is_none());
        let rust = "#[derive(Debug)]\nstruct Unused;\n\nfn main() {}\n";
        let unused = declaration_at(Language::Rust, rust, rust.find("Unused").unwrap()).unwrap();
        assert_eq!(delete_range(rust, unused.delete), "fn main() {}\n");
        let python = "@cache\ndef helper():\n    pass\n\ndef main():\n    pass\n";
        let helper = declaration_at(Language::Python, python, python.find("helper").unwrap()).unwrap();
        assert_eq!(delete_range(python, helper.delete), "def main():\n    pass\n");
    }
}
