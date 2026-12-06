//! Type hierarchy and call hierarchy: the items of the language server's answers
//! (`textDocument/prepareTypeHierarchy`, `typeHierarchy/supertypes|subtypes`,
//! `textDocument/prepareCallHierarchy`, `callHierarchy/incomingCalls|outgoingCalls`), and the
//! syntax-tree knowledge the fallbacks use when the server offers none: the base lists of the
//! C# types, the member around a place, the calls inside a member.

use super::lsp::{LspRange, uri_to_path};
use super::refactor::{parse, text_of};
use super::syntax::Language;
use serde_json::Value;
use std::path::PathBuf;
use tree_sitter::Node;

/// A node of a hierarchy.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub name: String,
    /// The container or signature ("Calc.Shapes", "double Area()").
    pub detail: String,
    /// LSP SymbolKind (5 class, 11 interface, 6 method…), 0 when unknown.
    pub kind: u8,
    /// Where it is declared (None: outside the solution, e.g. a framework type).
    pub path: Option<PathBuf>,
    /// 0-based line and UTF-16 column of its name.
    pub line: usize,
    pub column: usize,
    /// The server's item, sent back to ask for the next level (Null for NextIDE's own).
    pub raw: Value,
    /// Call sites in the caller (incoming) or of the callee (outgoing).
    pub calls: usize,
    /// The places of those calls: 0-based (line, column) in the caller's file.
    pub sites: Vec<(usize, usize)>,
}

fn range_of(value: &Value) -> Option<LspRange> {
    let position = |v: &Value| super::lsp::LspPosition { line: v.get("line").and_then(Value::as_u64).unwrap_or(0) as usize, character: v.get("character").and_then(Value::as_u64).unwrap_or(0) as usize };
    Some(LspRange { start: position(value.get("start")?), end: position(value.get("end")?) })
}

fn parse_item(value: &Value) -> Option<Item> {
    let name = value.get("name")?.as_str()?.to_string();
    let range = value.get("selectionRange").and_then(range_of).or_else(|| value.get("range").and_then(range_of)).unwrap_or_default();
    Some(Item {
        name,
        detail: value.get("detail").and_then(Value::as_str).unwrap_or("").to_string(),
        kind: value.get("kind").and_then(Value::as_u64).unwrap_or(0) as u8,
        path: value.get("uri").and_then(Value::as_str).and_then(uri_to_path),
        line: range.start.line,
        column: range.start.character,
        raw: value.clone(),
        calls: 0,
        sites: Vec::new(),
    })
}

/// `TypeHierarchyItem[]` / `CallHierarchyItem[]`.
pub fn parse_items(result: &Value) -> Vec<Item> {
    result.as_array().into_iter().flatten().filter_map(parse_item).collect()
}

/// `CallHierarchyIncomingCall[]` (`key` "from") or `CallHierarchyOutgoingCall[]` ("to").
pub fn parse_calls(result: &Value, key: &str) -> Vec<Item> {
    result
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|call| {
            let mut item = parse_item(call.get(key)?)?;
            let ranges: Vec<LspRange> = call.get("fromRanges").and_then(Value::as_array).into_iter().flatten().filter_map(range_of).collect();
            item.calls = ranges.len().max(1);
            item.sites = ranges.iter().map(|r| (r.start.line, r.start.character)).collect();
            Some(item)
        })
        .collect()
}

pub fn kind_label(kind: u8) -> &'static str {
    match kind {
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        23 => "struct",
        _ => "",
    }
}

// ------------------------------------------------------------- C# fallbacks

/// A C# type and the names in its base list.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    pub name: String,
    pub bases: Vec<String>,
    /// LSP SymbolKind.
    pub kind: u8,
    /// 0-based line and char column of the name.
    pub line: usize,
    pub column: usize,
    pub container: String,
}

/// `System.IDisposable` → `IDisposable`, `List<int>` → `List`, `global::A.B` → `B`.
pub fn base_name(text: &str) -> String {
    let without_generics = text.split(['<', '(']).next().unwrap_or(text).trim();
    without_generics.rsplit(['.', ':']).next().unwrap_or(without_generics).trim().to_string()
}

/// Every type declared in a C# file (nested ones too), with its base list.
pub fn csharp_types(source: &str) -> Vec<TypeDecl> {
    let Some(tree) = parse(Language::CSharp, source) else { return Vec::new() };
    let root = tree.root_node();
    // A file-scoped namespace is a sibling of the types it covers.
    let file_namespace = root.named_children(&mut root.walk()).find(|c| c.kind() == "file_scoped_namespace_declaration").and_then(|n| n.child_by_field_name("name")).map(|n| text_of(n, source).to_string()).unwrap_or_default();
    let mut types = Vec::new();
    let mut stack: Vec<(Node, String)> = vec![(root, file_namespace)];
    while let Some((node, container)) = stack.pop() {
        let kind = match node.kind() {
            "class_declaration" | "record_declaration" => 5,
            "struct_declaration" | "record_struct_declaration" => 23,
            "interface_declaration" => 11,
            "enum_declaration" => 10,
            _ => 0,
        };
        let join = |name: &str| if container.is_empty() { name.to_string() } else { format!("{container}.{name}") };
        let mut inner = container.clone();
        if let (true, Some(name)) = (kind != 0, node.child_by_field_name("name")) {
            let bases = node
                .named_children(&mut node.walk())
                .find(|c| c.kind() == "base_list")
                .map(|list| list.named_children(&mut list.walk()).filter(|c| c.kind() != "argument_list").map(|c| base_name(text_of(c, source))).filter(|n| !n.is_empty()).collect())
                .unwrap_or_default();
            let line_start = source[..name.start_byte()].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let type_name = text_of(name, source).to_string();
            types.push(TypeDecl { name: type_name.clone(), bases, kind, line: name.start_position().row, column: source[line_start..name.start_byte()].chars().count(), container: container.clone() });
            inner = join(&type_name);
        } else if node.kind() == "namespace_declaration" {
            if let Some(name) = node.child_by_field_name("name") {
                inner = join(text_of(name, source));
            }
        }
        let mut children: Vec<Node> = node.named_children(&mut node.walk()).collect();
        children.reverse();
        stack.extend(children.into_iter().map(|c| (c, inner.clone())));
    }
    types
}

const MEMBERS: &[&str] = &[
    "method_declaration", "constructor_declaration", "property_declaration", "local_function_statement", "operator_declaration", "accessor_declaration",
    "function_item", "function_declaration", "method_definition", "function_definition", "arrow_function",
];

/// The member (method, constructor, property, function) around `byte`: its name and the
/// 0-based line and char column of the name, and its byte range.
pub fn enclosing_member(language: Language, source: &str, byte: usize) -> Option<(String, usize, usize, std::ops::Range<usize>)> {
    let tree = parse(language, source)?;
    let mut node = tree.root_node().descendant_for_byte_range(byte, byte)?;
    loop {
        if MEMBERS.contains(&node.kind()) && node.kind() != "accessor_declaration" {
            let name = node.child_by_field_name("name").or_else(|| (node.kind() == "arrow_function").then_some(node).and_then(|n| n.parent()).and_then(|p| p.child_by_field_name("name")))?;
            let line_start = source[..name.start_byte()].rfind('\n').map(|i| i + 1).unwrap_or(0);
            return Some((text_of(name, source).to_string(), name.start_position().row, source[line_start..name.start_byte()].chars().count(), node.byte_range()));
        }
        node = node.parent()?;
    }
}

/// The C# type around `byte`: 0-based line and char column of its name.
pub fn enclosing_type(source: &str, byte: usize) -> Option<(usize, usize)> {
    let tree = parse(Language::CSharp, source)?;
    let mut node = tree.root_node().descendant_for_byte_range(byte, byte)?;
    loop {
        if matches!(node.kind(), "class_declaration" | "struct_declaration" | "interface_declaration" | "record_declaration" | "record_struct_declaration" | "enum_declaration") {
            let name = node.child_by_field_name("name")?;
            let line_start = source[..name.start_byte()].rfind('\n').map(|i| i + 1).unwrap_or(0);
            return Some((name.start_position().row, source[line_start..name.start_byte()].chars().count()));
        }
        node = node.parent()?;
    }
}

/// Whether the word at `byte` is called there (`Name(`, `Name<T>(`, `.Name(`), not declared.
pub fn is_call_site(source: &str, byte: usize, name: &str) -> bool {
    let after = &source[(byte + name.len()).min(source.len())..];
    let after = after.trim_start();
    let after = if after.starts_with('<') { after.find('>').map(|i| after[i + 1..].trim_start()).unwrap_or(after) } else { after };
    if !after.starts_with('(') {
        return false;
    }
    // A declaration has a type or a keyword before its name and a body after its parameters.
    let before = source[..byte].trim_end();
    let previous_word: String = before.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '>' || *c == ']' || *c == '?').collect::<Vec<_>>().into_iter().rev().collect();
    let declared = !previous_word.is_empty() && !before.ends_with('.') && !matches!(previous_word.as_str(), "return" | "await" | "new" | "throw" | "yield" | "in" | "is" | "else" | "case" | "nameof");
    !declared || before.ends_with("new")
}

/// The calls made in a member's body: name, 0-based line and char column.
pub fn calls_in(language: Language, source: &str, member: std::ops::Range<usize>) -> Vec<(String, usize, usize)> {
    let Some(tree) = parse(language, source) else { return Vec::new() };
    let Some(root) = tree.root_node().descendant_for_byte_range(member.start, member.end.saturating_sub(1).max(member.start)) else { return Vec::new() };
    let mut calls = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "invocation_expression" | "call_expression" | "call") {
            let function = node.child_by_field_name("function").or_else(|| node.named_child(0));
            if let Some(function) = function {
                // The last name of `a.b.Method`, `Method<T>`, `obj?.Method`.
                let mut target = function;
                while let Some(name) = target.child_by_field_name("name").or_else(|| target.child_by_field_name("field")).or_else(|| target.child_by_field_name("property")).or_else(|| target.child_by_field_name("attribute")) {
                    if name.id() == target.id() {
                        break;
                    }
                    target = name;
                }
                let text = text_of(target, source);
                let name = text.split('<').next().unwrap_or(text).rsplit(['.', ':']).next().unwrap_or(text).trim().to_string();
                if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    let line_start = source[..target.start_byte()].rfind('\n').map(|i| i + 1).unwrap_or(0);
                    calls.push((name, target.start_position().row, source[line_start..target.start_byte()].chars().count()));
                }
            }
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    calls.sort_by_key(|c| (c.1, c.2));
    calls
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn server_items_and_calls_are_parsed() {
        let range = json!({ "start": { "line": 4, "character": 13 }, "end": { "line": 4, "character": 19 } });
        let items = parse_items(&json!([{ "name": "Circle", "kind": 5, "detail": "Calc", "uri": "file:///src/Shapes.cs", "range": range, "selectionRange": range, "data": { "id": 1 } }]));
        assert_eq!((items[0].name.as_str(), items[0].kind, items[0].line, items[0].column), ("Circle", 5, 4, 13));
        assert_eq!(items[0].path.as_deref(), Some(std::path::Path::new("/src/Shapes.cs")));
        assert_eq!(items[0].raw["data"]["id"], 1);
        let calls = parse_calls(&json!([{ "from": { "name": "Print", "kind": 6, "uri": "file:///src/D.cs", "range": range, "selectionRange": range }, "fromRanges": [range, range] }]), "from");
        assert_eq!((calls[0].name.as_str(), calls[0].calls, calls[0].sites[0]), ("Print", 2, (4, 13)));
        assert!(parse_items(&Value::Null).is_empty());
        assert_eq!(kind_label(11), "interface");
    }

    #[test]
    fn csharp_base_lists() {
        let source = "namespace Calc;\n\npublic interface IShape { }\npublic abstract class Shape : IShape, System.IDisposable { }\npublic class Circle : Shape\n{\n    private class Inner : List<int> { }\n}\npublic record Point(int X) : Base(X);\n";
        let types = csharp_types(source);
        let shown: Vec<(&str, Vec<&str>, usize)> = types.iter().map(|t| (t.name.as_str(), t.bases.iter().map(String::as_str).collect(), t.line)).collect();
        assert_eq!(shown, [("IShape", vec![], 2), ("Shape", vec!["IShape", "IDisposable"], 3), ("Circle", vec!["Shape"], 4), ("Inner", vec!["List"], 6), ("Point", vec!["Base"], 8)]);
        assert_eq!(types[2].column, 13);
        assert_eq!(enclosing_type(source, source.find("List<int>").unwrap()), Some((6, 18)));
        assert!(enclosing_type(source, 3).is_none());
        assert_eq!((types[2].container.as_str(), types[3].container.as_str()), ("Calc", "Calc.Circle"));
        assert_eq!((base_name("global::System.IDisposable"), base_name("IEnumerable<IShape>")), ("IDisposable".to_string(), "IEnumerable".to_string()));
    }

    #[test]
    fn members_and_calls() {
        let source = "class D\n{\n    public static void Print()\n    {\n        var t = Total(shapes);\n        Console.WriteLine(t.ToString());\n        Helper<int>();\n    }\n    static double Total(object s) => 1;\n}\n";
        let at = source.find("Total(shapes)").unwrap();
        let (name, line, column, range) = enclosing_member(Language::CSharp, source, at).unwrap();
        assert_eq!((name.as_str(), line, column), ("Print", 2, 23));
        let calls: Vec<String> = calls_in(Language::CSharp, source, range).into_iter().map(|c| c.0).collect();
        assert_eq!(calls, ["Total", "WriteLine", "ToString", "Helper"]);
        assert!(is_call_site(source, at, "Total"));
        assert!(!is_call_site(source, source.find("Total(object").unwrap(), "Total"));
        assert!(!is_call_site(source, source.find("Print").unwrap(), "Print"));
        let rust = "fn main() {\n    helper(1);\n    x.method();\n}\nfn helper(v: i32) {}\n";
        let (name, _, _, range) = enclosing_member(Language::Rust, rust, rust.find("helper(1)").unwrap()).unwrap();
        assert_eq!(name, "main");
        let calls: Vec<String> = calls_in(Language::Rust, rust, range).into_iter().map(|c| c.0).collect();
        assert_eq!(calls, ["helper", "method"]);
    }
}
