//! NextIDE's own C# generators, written from the syntax tree of the type at the caret:
//! `ToString()` listing the properties, a constructor from chosen fields and properties, and
//! `Deconstruct(out …)`. The language server's generators (Equals/GetHashCode, overrides,
//! interface members…) are offered beside them by the Generate popup.

use super::refactor::{parse, text_of};
use super::syntax::Language;
use std::ops::Range;
use tree_sitter::Node;

/// A field or property of a type.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: String,
    pub ty: String,
    pub property: bool,
    pub is_static: bool,
    pub is_const: bool,
    pub readonly: bool,
    /// A property with a setter or `init`, or a field.
    pub assignable: bool,
    /// `= value` after it.
    pub initialized: bool,
    /// A property computed by an expression (`=> …`) or with a getter body.
    pub computed: bool,
}

/// What the generators need to know about the type at the caret.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeShape {
    pub name: String,
    /// "class", "struct", "record"…
    pub kind: String,
    pub members: Vec<Member>,
    pub has_to_string: bool,
    pub has_deconstruct: bool,
    /// Parameter types of each constructor.
    pub constructors: Vec<Vec<String>>,
    /// Start of the line after the last field or property (or after the opening brace).
    pub after_fields: usize,
    /// Start of the line holding the closing brace.
    pub before_end: usize,
    /// Indentation of the members.
    pub indent: String,
    /// The declaration's name (to ask the language server for its generators).
    pub name_range: Range<usize>,
    /// From the start of the declaration to its opening brace.
    pub header: Range<usize>,
}

fn line_start(source: &str, byte: usize) -> usize {
    source[..byte.min(source.len())].rfind('\n').map(|i| i + 1).unwrap_or(0)
}

fn line_end(source: &str, byte: usize) -> usize {
    let byte = byte.min(source.len());
    source[byte..].find('\n').map(|i| byte + i + 1).unwrap_or(source.len())
}

fn indentation(source: &str, byte: usize) -> String {
    let start = line_start(source, byte);
    source[start..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

fn modifiers(node: Node, source: &str) -> Vec<String> {
    node.children(&mut node.walk()).filter(|c| c.kind() == "modifier").map(|c| text_of(c, source).to_string()).collect()
}

/// The innermost class, struct or record around `byte` in a C# file, with a body on several
/// lines.
pub fn csharp_type_at(source: &str, byte: usize, unit: &str) -> Option<TypeShape> {
    let tree = parse(Language::CSharp, source)?;
    let mut node = tree.root_node().descendant_for_byte_range(byte, byte)?;
    let declaration = loop {
        if matches!(node.kind(), "class_declaration" | "struct_declaration" | "record_declaration" | "record_struct_declaration") {
            break node;
        }
        node = node.parent()?;
    };
    let name = declaration.child_by_field_name("name")?;
    let body = declaration.child_by_field_name("body")?;
    let open = body.start_byte();
    let close = body.end_byte().saturating_sub(1);
    if !source[open..close].contains('\n') {
        return None;
    }
    let mut members = Vec::new();
    let mut has_to_string = false;
    let mut has_deconstruct = false;
    let mut constructors = Vec::new();
    let mut after_fields = line_end(source, open);
    let mut first_member: Option<usize> = None;
    for child in body.named_children(&mut body.walk()) {
        if child.kind() != "comment" && first_member.is_none() {
            first_member = Some(child.start_byte());
        }
        let mods = modifiers(child, source);
        let is_static = mods.iter().any(|m| m == "static");
        match child.kind() {
            "field_declaration" => {
                let Some(variables) = child.named_children(&mut child.walk()).find(|c| c.kind() == "variable_declaration") else { continue };
                let ty = variables.child_by_field_name("type").map(|t| text_of(t, source).to_string()).unwrap_or_default();
                for declarator in variables.named_children(&mut variables.walk()).filter(|c| c.kind() == "variable_declarator") {
                    let Some(name) = declarator.child_by_field_name("name") else { continue };
                    members.push(Member {
                        name: text_of(name, source).to_string(),
                        ty: ty.clone(),
                        property: false,
                        is_static,
                        is_const: mods.iter().any(|m| m == "const"),
                        readonly: mods.iter().any(|m| m == "readonly"),
                        assignable: true,
                        initialized: text_of(declarator, source).contains('='),
                        computed: false,
                    });
                }
                after_fields = line_end(source, child.end_byte());
            }
            "property_declaration" => {
                let (Some(name), Some(ty)) = (child.child_by_field_name("name"), child.child_by_field_name("type")) else { continue };
                let accessors = child.named_children(&mut child.walk()).find(|c| c.kind() == "accessor_list");
                let accessor_texts: Vec<&str> = accessors.map(|list| list.named_children(&mut list.walk()).filter(|a| a.kind() == "accessor_declaration").map(|a| text_of(a, source)).collect()).unwrap_or_default();
                let computed = accessors.is_none() || accessor_texts.iter().any(|a| a.contains('{') || a.contains("=>"));
                let assignable = accessor_texts.iter().any(|a| a.trim_start().starts_with("set") || a.trim_start().starts_with("init") || a.contains(" set") || a.contains(" init"));
                let after_accessors = accessors.map(|a| &source[a.end_byte()..child.end_byte()]).unwrap_or("");
                members.push(Member {
                    name: text_of(name, source).to_string(),
                    ty: text_of(ty, source).to_string(),
                    property: true,
                    is_static,
                    is_const: false,
                    readonly: !assignable,
                    assignable,
                    initialized: after_accessors.contains('='),
                    computed,
                });
                after_fields = line_end(source, child.end_byte());
            }
            "method_declaration" => {
                let name = child.child_by_field_name("name").map(|n| text_of(n, source)).unwrap_or("");
                let parameters = child.child_by_field_name("parameters").map(|p| p.named_child_count()).unwrap_or(0);
                has_to_string |= name == "ToString" && parameters == 0 && !is_static;
                has_deconstruct |= name == "Deconstruct";
            }
            "constructor_declaration" if !is_static => {
                let types = child
                    .child_by_field_name("parameters")
                    .map(|p| p.named_children(&mut p.walk()).filter(|c| c.kind() == "parameter").filter_map(|c| c.child_by_field_name("type")).map(|t| text_of(t, source).to_string()).collect())
                    .unwrap_or_default();
                constructors.push(types);
            }
            _ => {}
        }
    }
    let base_indent = indentation(source, declaration.start_byte());
    let indent = match first_member {
        Some(at) => indentation(source, at),
        None => format!("{base_indent}{unit}"),
    };
    let kind = declaration.kind().trim_end_matches("_declaration").replace("record_struct", "record struct");
    Some(TypeShape {
        name: text_of(name, source).to_string(),
        kind,
        members,
        has_to_string,
        has_deconstruct,
        constructors,
        after_fields,
        before_end: line_start(source, close),
        indent,
        name_range: name.byte_range(),
        header: declaration.start_byte()..open,
    })
}

const KEYWORDS: &[&str] = &[
    "abstract", "as", "base", "bool", "break", "byte", "case", "catch", "char", "checked", "class", "const", "continue", "decimal", "default", "delegate", "do",
    "double", "else", "enum", "event", "explicit", "extern", "false", "finally", "fixed", "float", "for", "foreach", "goto", "if", "implicit", "in", "int",
    "interface", "internal", "is", "lock", "long", "namespace", "new", "null", "object", "operator", "out", "override", "params", "private", "protected",
    "public", "readonly", "ref", "return", "sbyte", "sealed", "short", "sizeof", "stackalloc", "static", "string", "struct", "switch", "this", "throw",
    "true", "try", "typeof", "uint", "ulong", "unchecked", "unsafe", "ushort", "using", "virtual", "void", "volatile", "while",
];

/// `_count`, `m_count`, `Count` → `count` (a keyword gets an `@`).
pub fn parameter_name(member: &str) -> String {
    let bare = member.strip_prefix("m_").unwrap_or(member).trim_start_matches('_');
    let mut chars = bare.chars();
    let name = match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => "value".to_string(),
    };
    if KEYWORDS.contains(&name.as_str()) { format!("@{name}") } else { name }
}

impl TypeShape {
    /// Members a constructor can set: instance fields that are not constants, and properties
    /// with a setter or a backing field (auto properties), not computed ones.
    pub fn assignable(&self) -> Vec<usize> {
        (0..self.members.len())
            .filter(|&i| {
                let m = &self.members[i];
                !m.is_static && !m.is_const && !m.computed && (m.assignable || (m.property && !m.computed))
            })
            .collect()
    }

    /// Members `ToString()` lists: the instance properties, else the instance fields.
    pub fn listed(&self) -> Vec<usize> {
        let properties: Vec<usize> = (0..self.members.len()).filter(|&i| self.members[i].property && !self.members[i].is_static).collect();
        if !properties.is_empty() {
            return properties;
        }
        (0..self.members.len()).filter(|&i| !self.members[i].is_static && !self.members[i].is_const).collect()
    }

    /// Whether a constructor with these parameter types exists already.
    pub fn has_constructor(&self, chosen: &[usize]) -> bool {
        let types: Vec<String> = chosen.iter().map(|&i| self.members[i].ty.replace(' ', "")).collect();
        self.constructors.iter().any(|c| c.iter().map(|t| t.replace(' ', "")).collect::<Vec<_>>() == types)
    }
}

/// A method's lines, indented like the members.
fn block(shape: &TypeShape, unit: &str, signature: &str, body: &[String]) -> String {
    let i = &shape.indent;
    let mut text = format!("{i}{signature}\n{i}{{\n");
    for line in body {
        text.push_str(&format!("{i}{unit}{line}\n"));
    }
    text.push_str(&format!("{i}}}\n"));
    text
}

/// `public override string ToString()` returning the listed members, as Rider writes it.
pub fn to_string_method(shape: &TypeShape, unit: &str) -> String {
    let parts: Vec<String> = shape.listed().iter().map(|&i| &shape.members[i].name).map(|n| format!("{{nameof({n})}}: {{{n}}}")).collect();
    let value = if parts.is_empty() { format!("nameof({})", shape.name) } else { format!("$\"{}\"", parts.join(", ")) };
    block(shape, unit, "public override string ToString()", &[format!("return {value};")])
}

/// A constructor setting the chosen members.
pub fn constructor(shape: &TypeShape, chosen: &[usize], unit: &str) -> String {
    let members: Vec<&Member> = chosen.iter().map(|&i| &shape.members[i]).collect();
    let parameters: Vec<String> = members.iter().map(|m| format!("{} {}", m.ty, parameter_name(&m.name))).collect();
    let body: Vec<String> = members
        .iter()
        .map(|m| {
            let parameter = parameter_name(&m.name);
            let target = if parameter.trim_start_matches('@') == m.name { format!("this.{}", m.name) } else { m.name.clone() };
            format!("{target} = {parameter};")
        })
        .collect();
    block(shape, unit, &format!("public {}({})", shape.name, parameters.join(", ")), &body)
}

/// `public void Deconstruct(out T a, out U b)` over the listed members.
pub fn deconstruct_method(shape: &TypeShape, unit: &str) -> String {
    let members: Vec<&Member> = shape.listed().iter().map(|&i| &shape.members[i]).collect();
    let parameters: Vec<String> = members.iter().map(|m| format!("out {} {}", m.ty, parameter_name(&m.name))).collect();
    let body: Vec<String> = members.iter().map(|m| format!("{} = {};", parameter_name(&m.name), m.name)).collect();
    block(shape, unit, &format!("public void Deconstruct({})", parameters.join(", ")), &body)
}

/// Where to insert a generated member and the text to insert there (blank lines around as
/// needed): after the fields and properties (constructors) or at the end of the type.
pub fn insertion(source: &str, shape: &TypeShape, member: &str, after_fields: bool) -> (usize, String) {
    let at = if after_fields { shape.after_fields } else { shape.before_end }.min(source.len());
    let previous = source[..at].trim_end_matches(['\n', '\r']).rsplit('\n').next().unwrap_or("").trim();
    let next = source[at..].lines().next().unwrap_or("").trim();
    let before = if previous.ends_with('{') || previous.is_empty() { "" } else { "\n" };
    let after = if next.starts_with('}') || next.is_empty() { "" } else { "\n" };
    (at, format!("{before}{member}{after}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POINT: &str = "namespace Geo;\n\npublic class Point\n{\n    private readonly int _id;\n    public static int Count;\n    public const int Max = 3;\n\n    public int X { get; set; }\n    public int Y { get; init; } = 2;\n    public int Sum => X + Y;\n\n    public void Move() { }\n}\n";

    fn shape() -> TypeShape {
        csharp_type_at(POINT, POINT.find("Move").unwrap(), "    ").unwrap()
    }

    #[test]
    fn the_type_at_the_caret_is_described() {
        let shape = shape();
        assert_eq!((shape.name.as_str(), shape.kind.as_str(), shape.indent.as_str()), ("Point", "class", "    "));
        let names: Vec<&str> = shape.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["_id", "Count", "Max", "X", "Y", "Sum"]);
        assert!(shape.members[5].computed && !shape.members[3].computed && shape.members[4].initialized);
        assert_eq!(shape.assignable(), [0, 3, 4]);
        assert_eq!(shape.listed(), [3, 4, 5]);
        assert!(!shape.has_to_string && shape.constructors.is_empty());
        assert_eq!(&POINT[shape.after_fields..shape.after_fields + 5], "\n    ");
        assert!(POINT[shape.before_end..].starts_with('}'));
        // A one-line body is left alone.
        assert!(csharp_type_at("class A { int x; }", 12, "    ").is_none());
    }

    #[test]
    fn to_string_lists_the_properties() {
        let shape = shape();
        let method = to_string_method(&shape, "    ");
        assert_eq!(method, "    public override string ToString()\n    {\n        return $\"{nameof(X)}: {X}, {nameof(Y)}: {Y}, {nameof(Sum)}: {Sum}\";\n    }\n");
        let (at, text) = insertion(POINT, &shape, &method, false);
        let result = format!("{}{}{}", &POINT[..at], text, &POINT[at..]);
        assert!(result.ends_with("    public void Move() { }\n\n    public override string ToString()\n    {\n        return $\"{nameof(X)}: {X}, {nameof(Y)}: {Y}, {nameof(Sum)}: {Sum}\";\n    }\n}\n"));
    }

    #[test]
    fn constructors_set_the_chosen_members() {
        let shape = shape();
        let ctor = constructor(&shape, &[0, 3], "    ");
        assert_eq!(ctor, "    public Point(int id, int x)\n    {\n        _id = id;\n        X = x;\n    }\n");
        let (at, text) = insertion(POINT, &shape, &ctor, true);
        let result = format!("{}{}{}", &POINT[..at], text, &POINT[at..]);
        assert!(result.contains("    public int Sum => X + Y;\n\n    public Point(int id, int x)\n    {\n        _id = id;\n        X = x;\n    }\n\n    public void Move() { }\n"));
        assert_eq!((parameter_name("m_name"), parameter_name("Event"), parameter_name("_value")), ("name".to_string(), "@event".to_string(), "value".to_string()));
        // Same name as the parameter: `this.` tells them apart.
        let lower = "class P\n{\n    int count;\n}\n";
        let shape = csharp_type_at(lower, 10, "    ").unwrap();
        assert_eq!(constructor(&shape, &[0], "    "), "    public P(int count)\n    {\n        this.count = count;\n    }\n");
        assert!(!shape.has_constructor(&[0]));
    }

    #[test]
    fn deconstruct_returns_the_properties() {
        let source = "public struct Size\n{\n    public double Width { get; }\n    public double Height { get; }\n}\n";
        let shape = csharp_type_at(source, 25, "    ").unwrap();
        assert_eq!(shape.kind, "struct");
        assert_eq!(deconstruct_method(&shape, "    "), "    public void Deconstruct(out double width, out double height)\n    {\n        width = Width;\n        height = Height;\n    }\n");
        let (at, text) = insertion(source, &shape, "X\n", false);
        assert_eq!(format!("{}{}{}", &source[..at], text, &source[at..]), "public struct Size\n{\n    public double Width { get; }\n    public double Height { get; }\n\nX\n}\n");
    }
}
