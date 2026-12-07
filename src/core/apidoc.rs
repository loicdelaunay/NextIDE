//! The documentation view of a C# file: its types and their public members (signature and
//! XML documentation) as a Markdown page, read-only in the IDE, which the AI can complete with
//! an overview of each type and a description of the members that have none.

use super::i18n::{tr, trf};
use super::syntax::Language;
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

/// How members are grouped, in the order they are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Values,
    Constructors,
    Properties,
    Indexers,
    Methods,
    Operators,
    Events,
    Constants,
    Fields,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Values => "Values",
            Group::Constructors => "Constructors",
            Group::Properties => "Properties",
            Group::Indexers => "Indexers",
            Group::Methods => "Methods",
            Group::Operators => "Operators",
            Group::Events => "Events",
            Group::Constants => "Constants",
            Group::Fields => "Fields",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub group: Group,
    pub name: String,
    /// The declaration without its body: `public int Add(int left, int right)`.
    pub signature: String,
    /// Its documentation comment, as Markdown.
    pub doc: Option<String>,
    /// 1-based line.
    pub line: usize,
    /// What the AI is asked about it: `Calculator.Add(int left, int right)`.
    pub key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Type {
    /// class, struct, record, interface, enum, delegate.
    pub kind: String,
    /// With the types it is nested in: `Outer.Inner`.
    pub name: String,
    pub namespace: String,
    pub signature: String,
    pub doc: Option<String>,
    pub line: usize,
    pub public: bool,
    pub members: Vec<Member>,
    /// Members that are not public (not shown).
    pub hidden: usize,
}

/// The types of a C# source and their public members (all members of interfaces and enums).
pub fn csharp_api(source: &str) -> Vec<Type> {
    let mut parser = Parser::new();
    if parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else { return Vec::new() };
    let mut types = Vec::new();
    // A file-scoped namespace (`namespace A.B;`) holds the rest of the file.
    let mut file_namespace = String::new();
    let root = tree.root_node();
    for child in children(root) {
        if child.kind() == "file_scoped_namespace_declaration" {
            file_namespace = child.child_by_field_name("name").map(|n| text(source, n)).unwrap_or_default();
        }
    }
    collect(source, root, &file_namespace, "", &mut types);
    types
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

fn text(source: &str, node: Node) -> String {
    source.get(node.byte_range()).unwrap_or("").to_string()
}

/// Whitespace collapsed to single spaces.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn modifiers(source: &str, node: Node) -> Vec<String> {
    children(node).into_iter().filter(|c| c.kind() == "modifier").map(|c| text(source, c)).collect()
}

/// The declaration from its first modifier or keyword (attributes left out) to `end`.
fn header(source: &str, node: Node, end: usize) -> String {
    let start = children(node).into_iter().find(|c| c.kind() != "attribute_list").map(|c| c.start_byte()).unwrap_or(node.start_byte()).min(end);
    squeeze(source.get(start..end).unwrap_or("").trim_end_matches(';').trim())
}

fn collect(source: &str, node: Node, namespace: &str, outer: &str, types: &mut Vec<Type>) {
    for child in children(node) {
        match child.kind() {
            "namespace_declaration" => {
                let name = child.child_by_field_name("name").map(|n| text(source, n)).unwrap_or_default();
                let full = if namespace.is_empty() { name } else { format!("{namespace}.{name}") };
                if let Some(body) = child.child_by_field_name("body") {
                    collect(source, body, &full, "", types);
                }
            }
            "file_scoped_namespace_declaration" | "declaration_list" => collect(source, child, namespace, outer, types),
            "class_declaration" | "struct_declaration" | "record_declaration" | "interface_declaration" | "enum_declaration" | "delegate_declaration" => {
                type_declaration(source, child, namespace, outer, types);
            }
            _ => {}
        }
    }
}

fn type_declaration(source: &str, node: Node, namespace: &str, outer: &str, types: &mut Vec<Type>) {
    let simple = node.child_by_field_name("name").map(|n| text(source, n)).unwrap_or_default();
    let name = if outer.is_empty() { simple } else { format!("{outer}.{simple}") };
    let kind = match node.kind() {
        "class_declaration" => "class",
        "struct_declaration" => "struct",
        "record_declaration" if text(source, node).split('{').next().unwrap_or("").contains("record struct") => "record struct",
        "record_declaration" => "record",
        "interface_declaration" => "interface",
        "enum_declaration" => "enum",
        _ => "delegate",
    };
    let body = node.child_by_field_name("body");
    let end = body.map(|b| b.start_byte()).unwrap_or(node.end_byte());
    let mods = modifiers(source, node);
    let public = mods.iter().any(|m| m == "public");
    let line = node.start_position().row + 1;
    let mut entry = Type {
        kind: kind.to_string(),
        name: name.clone(),
        namespace: namespace.to_string(),
        signature: header(source, node, end),
        doc: super::docs::doc_comment(source, first_line(source, node), Language::CSharp),
        line,
        public,
        members: Vec::new(),
        hidden: 0,
    };
    let index = types.len();
    types.push(entry.clone());
    let Some(body) = body else { return };
    let interface = kind == "interface";
    for member in children(body) {
        if matches!(member.kind(), "class_declaration" | "struct_declaration" | "record_declaration" | "interface_declaration" | "enum_declaration" | "delegate_declaration") {
            if modifiers(source, member).iter().any(|m| m == "public") || interface {
                type_declaration(source, member, namespace, &name, types);
            } else {
                entry.hidden += 1;
            }
            continue;
        }
        let found = member_entries(source, member, &name, interface);
        for (member, visible) in found {
            if visible {
                entry.members.push(member);
            } else {
                entry.hidden += 1;
            }
        }
    }
    entry.members.sort_by_key(|m| (m.group, m.line));
    types[index] = entry;
}

/// The 1-based line a declaration starts on, attributes included (its doc comment is above).
fn first_line(_source: &str, node: Node) -> usize {
    node.start_position().row + 1
}

/// The members a declaration makes (a field declaration can declare several), and whether each
/// is public.
fn member_entries(source: &str, node: Node, owner: &str, interface: bool) -> Vec<(Member, bool)> {
    let mods = modifiers(source, node);
    let access = mods.iter().any(|m| matches!(m.as_str(), "public" | "private" | "protected" | "internal"));
    let visible = mods.iter().any(|m| m == "public") || (interface && !access) || node.kind() == "enum_member_declaration";
    let line = node.start_position().row + 1;
    let doc = || super::docs::doc_comment(source, first_line(source, node), Language::CSharp);
    let name_of = |n: Node| n.child_by_field_name("name").map(|n| text(source, n)).unwrap_or_default();
    let params = |n: Node| n.child_by_field_name("parameters").map(|p| squeeze(&text(source, p))).unwrap_or_else(|| "()".into());
    let body_start = |n: Node| {
        children(n).into_iter().find(|c| matches!(c.kind(), "block" | "arrow_expression_clause" | "accessor_list")).map(|c| c.start_byte()).unwrap_or(n.end_byte())
    };
    let one = |group: Group, name: String, signature: String, key: String| vec![(Member { group, name, signature, doc: doc(), line, key }, visible)];
    match node.kind() {
        "method_declaration" => {
            let name = name_of(node);
            let key = format!("{owner}.{name}{}", params(node));
            one(Group::Methods, name, header(source, node, body_start(node)), key)
        }
        "constructor_declaration" => {
            let name = name_of(node);
            let key = format!("{owner}.{name}{}", params(node));
            one(Group::Constructors, name, header(source, node, body_start(node)), key)
        }
        "operator_declaration" | "conversion_operator_declaration" => {
            let signature = header(source, node, body_start(node));
            let name = signature.split('(').next().unwrap_or("").rsplit(' ').take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" ");
            let key = format!("{owner}.{signature}");
            one(Group::Operators, name, signature, key)
        }
        "property_declaration" | "indexer_declaration" | "event_declaration" => {
            let accessors = children(node).into_iter().find(|c| c.kind() == "accessor_list");
            let mut signature = header(source, node, body_start(node));
            match accessors {
                // Auto-properties show their accessors (`{ get; private set; }`).
                Some(list) if !text(source, list).contains("=>") && text(source, list).matches('{').count() == 1 => {
                    signature = format!("{signature} {}", squeeze(&text(source, list)));
                }
                Some(list) => {
                    let names: Vec<String> = children(list).into_iter().filter(|c| c.kind() == "accessor_declaration").map(|c| {
                        let accessor = text(source, c);
                        let head = accessor.split(['{', '=', ';']).next().unwrap_or("").trim().to_string();
                        format!("{head};")
                    }).collect();
                    signature = format!("{signature} {{ {} }}", names.join(" "));
                }
                None if children(node).iter().any(|c| c.kind() == "arrow_expression_clause") => signature = format!("{signature} {{ get; }}"),
                None => {}
            }
            let (group, name) = match node.kind() {
                "indexer_declaration" => (Group::Indexers, "this[]".to_string()),
                "event_declaration" => (Group::Events, name_of(node)),
                _ => (Group::Properties, name_of(node)),
            };
            let key = format!("{owner}.{name}");
            one(group, name, signature, key)
        }
        "field_declaration" | "event_field_declaration" => {
            let constant = mods.iter().any(|m| m == "const");
            let group = if node.kind() == "event_field_declaration" { Group::Events } else if constant { Group::Constants } else { Group::Fields };
            let signature = header(source, node, node.end_byte());
            let declaration = children(node).into_iter().find(|c| c.kind() == "variable_declaration");
            let names: Vec<String> = declaration.map(|d| children(d).into_iter().filter(|c| c.kind() == "variable_declarator").map(|v| v.child_by_field_name("name").map(|n| text(source, n)).unwrap_or_else(|| text(source, v))).collect()).unwrap_or_default();
            names.into_iter().map(|name| (Member { group, key: format!("{owner}.{name}"), name, signature: signature.clone(), doc: doc(), line }, visible)).collect()
        }
        "enum_member_declaration" => {
            let name = name_of(node);
            let signature = squeeze(&text(source, node));
            let key = format!("{owner}.{name}");
            one(Group::Values, name, signature, key)
        }
        "destructor_declaration" => Vec::new(),
        _ => Vec::new(),
    }
}

/// What the AI completes: an overview of each type, and the members without documentation.
pub fn ai_keys(types: &[Type]) -> Vec<String> {
    let mut keys = Vec::new();
    for t in types {
        keys.push(format!("{} ({})", t.name, t.kind));
        for member in t.members.iter().filter(|m| m.doc.is_none() && m.group != Group::Values) {
            keys.push(member.key.clone());
        }
    }
    keys
}

/// The type a key of `ai_keys` names, without its kind: `Calculator (class)` → `Calculator`.
fn type_key(t: &Type) -> String {
    format!("{} ({})", t.name, t.kind)
}

pub const AI_INSTRUCTIONS: &str = "You write the API documentation of a C# source file for an IDE's documentation view. \
The user sends the file and a list of keys. Answer with ONLY a JSON object, no markdown fences, no text around it: \
its keys are exactly the keys of the list, its values Markdown strings. For a type key (`Name (kind)`): what the type is for and how to use it, \
in 2 to 4 sentences, then, when useful, a short usage example in a ```csharp block. For a member key: what the member does, its parameters \
and return value when relevant, and a pitfall if there is one, in 1 to 3 sentences. Describe only what the code shows; do not invent behaviour.";

/// The request sent to the AI: the source (cut when very long) and the keys to document.
pub fn ai_request(file_name: &str, source: &str, keys: &[String]) -> String {
    let source = if source.len() > 60_000 { &source[..source.char_indices().map(|(i, _)| i).take_while(|i| *i <= 60_000).last().unwrap_or(0)] } else { source };
    format!("File: {file_name}\n\n```csharp\n{source}\n```\n\nKeys to document:\n{}", keys.iter().map(|k| format!("- {k}")).collect::<Vec<_>>().join("\n"))
}

/// The descriptions of the AI's answer by key (a JSON object, possibly in a fence).
pub fn parse_ai_answer(answer: &str) -> HashMap<String, String> {
    let (Some(start), Some(end)) = (answer.find('{'), answer.rfind('}')) else { return HashMap::new() };
    if end <= start {
        return HashMap::new();
    }
    let value: serde_json::Value = serde_json::from_str(&answer[start..=end]).unwrap_or_default();
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| value.as_str().map(|v| (key.trim().to_string(), v.trim().to_string())))
        .filter(|(_, v)| !v.is_empty())
        .collect()
}

/// Where the AI stands, shown at the top of the page.
#[derive(Debug, Clone, PartialEq)]
pub enum AiStatus {
    /// AI is off (a tip says what it would add).
    Off,
    Writing,
    Done,
    Failed(String),
}

/// The documentation page of a file.
pub fn to_markdown(file_name: &str, types: &[Type], ai: &HashMap<String, String>, status: &AiStatus) -> String {
    let mut out = format!("# {file_name}\n\n");
    let members: usize = types.iter().map(|t| t.members.len()).sum();
    out.push_str(&format!("*{}*\n\n", trf("API documentation: {0} types, {1} public members. Read-only, generated from the source.", &[&types.len().to_string(), &members.to_string()])));
    let undocumented = types.iter().flat_map(|t| &t.members).filter(|m| m.doc.is_none() && m.group != Group::Values).count();
    match status {
        AiStatus::Writing => out.push_str(&format!("> [!NOTE]\n> {}\n\n", tr("The AI is writing an overview of each type and the missing descriptions…"))),
        AiStatus::Failed(error) => out.push_str(&format!("> [!WARNING]\n> {}\n\n", trf("The AI could not complete the documentation: {0}", &[error]))),
        AiStatus::Off if undocumented > 0 => out.push_str(&format!("> [!TIP]\n> {}\n\n", tr("With AI turned on (Settings > AI), this page also gets an overview of each type and descriptions of the undocumented members."))),
        _ => {}
    }
    if types.is_empty() {
        out.push_str(&format!("{}\n", tr("No type is declared in this file.")));
        return out;
    }
    let ai_note = |text: &str| format!("> **{}** {}\n\n", tr("AI:"), text.replace('\n', "\n> "));
    for t in types {
        out.push_str("---\n\n");
        let visibility = if t.public { String::new() } else { format!(" *({})*", tr("not public")) };
        out.push_str(&format!("## {} `{}`{visibility}\n\n", t.name, t.kind));
        if !t.namespace.is_empty() {
            out.push_str(&format!("{} `{}`\n\n", tr("Namespace"), t.namespace));
        }
        out.push_str(&format!("```csharp\n{}\n```\n\n", t.signature));
        if let Some(doc) = &t.doc {
            out.push_str(doc.trim());
            out.push_str("\n\n");
        }
        if let Some(text) = ai.get(&type_key(t)) {
            out.push_str(&ai_note(text));
        }
        let mut group = None;
        for member in &t.members {
            if group != Some(member.group) {
                group = Some(member.group);
                out.push_str(&format!("### {}\n\n", tr(member.group.title())));
            }
            if member.group == Group::Values {
                let doc = member.doc.as_deref().map(|d| format!(" — {}", d.replace('\n', " "))).unwrap_or_default();
                out.push_str(&format!("- `{}`{doc}\n", member.signature));
                continue;
            }
            out.push_str(&format!("#### {}\n\n```csharp\n{}\n```\n\n", member.name, member.signature));
            match (&member.doc, ai.get(&member.key)) {
                (Some(doc), _) => {
                    out.push_str(doc.trim());
                    out.push_str("\n\n");
                }
                (None, Some(text)) => out.push_str(&ai_note(text)),
                (None, None) => out.push_str(&format!("*{}*\n\n", tr("No documentation."))),
            }
        }
        if t.members.last().is_some_and(|m| m.group == Group::Values) {
            out.push('\n');
        }
        if t.members.is_empty() && t.kind != "delegate" {
            out.push_str(&format!("*{}*\n\n", tr("No public member.")));
        }
        if t.hidden > 0 {
            out.push_str(&format!("*{}*\n\n", trf("{0} members that are not public are not shown.", &[&t.hidden.to_string()])));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"namespace Demo.Math;

/// <summary>A small calculator.</summary>
public class Calculator : ICalculator
{
    /// <summary>Adds two numbers.</summary>
    /// <param name="left">The first.</param>
    [Pure]
    public int Add(int left, int right) => left + right;

    public int Subtract(int left, int right) { return left - right; }

    public Calculator() { }

    /// <summary>The last result.</summary>
    public int Last { get; private set; }

    public int Twice => Last * 2;

    public const double Pi = 3.14159;

    public static int A, B;

    internal int hidden;

    private int Secret() => 42;

    public event System.EventHandler? Computed;

    public static Calculator operator +(Calculator a, Calculator b) => a;

    public class Inner { public void Go() { } }
}

internal interface ICalculator
{
    int Add(int left, int right);
}

public enum Operation
{
    Add,
    /// <summary>Takes away.</summary>
    Subtract,
}
"#;

    #[test]
    fn public_members_are_listed_with_signatures_and_docs() {
        let types = csharp_api(SOURCE);
        let names: Vec<(&str, &str, bool)> = types.iter().map(|t| (t.name.as_str(), t.kind.as_str(), t.public)).collect();
        assert_eq!(names, vec![("Calculator", "class", true), ("Calculator.Inner", "class", true), ("ICalculator", "interface", false), ("Operation", "enum", true)]);
        let calc = &types[0];
        assert_eq!(calc.namespace, "Demo.Math");
        assert_eq!(calc.signature, "public class Calculator : ICalculator");
        assert!(calc.doc.as_deref().is_some_and(|d| d.contains("A small calculator")));
        let members: Vec<(Group, &str, &str)> = calc.members.iter().map(|m| (m.group, m.name.as_str(), m.signature.as_str())).collect();
        assert_eq!(members, vec![
            (Group::Constructors, "Calculator", "public Calculator()"),
            (Group::Properties, "Last", "public int Last { get; private set; }"),
            (Group::Properties, "Twice", "public int Twice { get; }"),
            (Group::Methods, "Add", "public int Add(int left, int right)"),
            (Group::Methods, "Subtract", "public int Subtract(int left, int right)"),
            (Group::Operators, "operator +", "public static Calculator operator +(Calculator a, Calculator b)"),
            (Group::Events, "Computed", "public event System.EventHandler? Computed"),
            (Group::Constants, "Pi", "public const double Pi = 3.14159"),
            (Group::Fields, "A", "public static int A, B"),
            (Group::Fields, "B", "public static int A, B"),
        ]);
        assert_eq!(calc.hidden, 2, "the internal field and the private method");
        let add = calc.members.iter().find(|m| m.name == "Add").unwrap();
        assert!(add.doc.as_deref().is_some_and(|d| d.contains("Adds two numbers") && d.contains("left")), "the doc above the attribute");
        assert_eq!(add.key, "Calculator.Add(int left, int right)");
        // Interface members are public without a modifier; enum values are listed.
        assert_eq!(types[2].members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Add"]);
        assert_eq!(types[3].members.iter().map(|m| (m.name.as_str(), m.doc.is_some())).collect::<Vec<_>>(), [("Add", false), ("Subtract", true)]);
    }

    #[test]
    fn the_page_and_the_ai_answer() {
        let types = csharp_api(SOURCE);
        let keys = ai_keys(&types);
        assert!(keys.contains(&"Calculator (class)".to_string()) && keys.contains(&"Calculator.Subtract(int left, int right)".to_string()));
        assert!(!keys.iter().any(|k| k.starts_with("Calculator.Add(")), "documented members are kept as written");
        let answer = "Here:\n```json\n{\"Calculator (class)\": \"Does arithmetic.\", \"Calculator.Subtract(int left, int right)\": \"Subtracts.\", \"other\": 3}\n```";
        let ai = parse_ai_answer(answer);
        assert_eq!(ai.len(), 2);
        let page = to_markdown("Calculator.cs", &types, &ai, &AiStatus::Done);
        assert!(page.starts_with("# Calculator.cs\n"));
        assert!(page.contains("## Calculator `class`") && page.contains("```csharp\npublic int Add(int left, int right)\n```"));
        assert!(page.contains("> **AI:** Does arithmetic.") && page.contains("> **AI:** Subtracts."));
        assert!(page.contains("No documentation."), "members the AI did not describe");
        assert!(page.contains("- `Subtract` — Takes away."));
        let pending = to_markdown("Calculator.cs", &types, &HashMap::new(), &AiStatus::Writing);
        assert!(pending.contains("[!NOTE]"));
        assert!(parse_ai_answer("no json").is_empty());
        assert!(ai_request("Calculator.cs", SOURCE, &keys).contains("- Calculator (class)"));
    }
}
