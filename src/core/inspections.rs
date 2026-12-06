//! NextIDE's own inspections, computed from the C# syntax tree for files the language server
//! does not analyse: few and precise (no false positives), each with an id, a default
//! severity and a description. And the severities of diagnostics written to `.editorconfig`
//! (`dotnet_diagnostic.<ID>.severity = …`), and `#pragma warning disable` around a line.

use super::build::Severity;
use super::lsp::{LspDiagnostic, LspPosition, LspRange};
use super::refactor::{parse, text_of};
use super::syntax::Language;
use tree_sitter::Node;

/// One of NextIDE's inspections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inspection {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub severity: Severity,
}

pub const INSPECTIONS: [Inspection; 5] = [
    Inspection { id: "NX0001", title: "Empty catch block", description: "A catch block without statements or comment swallows the exception silently.", severity: Severity::Warning },
    Inspection { id: "NX0002", title: "async void method", description: "An async void method that is not an event handler: its exceptions cannot be caught and it cannot be awaited. Return Task.", severity: Severity::Warning },
    Inspection { id: "NX0003", title: "Thread.Sleep in an async method", description: "Thread.Sleep blocks the thread inside an async method; use await Task.Delay.", severity: Severity::Warning },
    Inspection { id: "NX0004", title: "DateTime.Now", description: "DateTime.Now is local time; DateTime.UtcNow is usually what is stored or compared.", severity: Severity::Info },
    Inspection { id: "NX0005", title: "String concatenation in a loop", description: "A string built with += in a loop is copied at every turn; use a StringBuilder.", severity: Severity::Info },
];

/// The bits of the inspections switched off (Settings > Inspections), bit `i` for INSPECTIONS[i].
pub fn enabled(disabled_bits: u32, index: usize) -> bool {
    disabled_bits & (1 << index) == 0
}

fn diagnostic(source: &str, node: Node, index: usize, message: String) -> LspDiagnostic {
    let point = |p: tree_sitter::Point, byte: usize| {
        // Columns in UTF-16 units, as the protocol counts.
        let line_start = source[..byte].rfind('\n').map(|i| i + 1).unwrap_or(0);
        LspPosition { line: p.row, character: source[line_start..byte].encode_utf16().count() }
    };
    let inspection = &INSPECTIONS[index];
    LspDiagnostic { range: LspRange { start: point(node.start_position(), node.start_byte()), end: point(node.end_position(), node.end_byte()) }, severity: inspection.severity, code: inspection.id.to_string(), message }
}

fn modifiers(node: Node, source: &str) -> Vec<String> {
    node.children(&mut node.walk()).filter(|c| c.kind() == "modifier").map(|c| text_of(c, source).to_string()).collect()
}

fn is_async(node: Node, source: &str) -> bool {
    modifiers(node, source).iter().any(|m| m == "async")
}

/// The method, local function or lambda a node is in.
fn enclosing_function(node: Node) -> Option<Node> {
    let mut current = node.parent();
    while let Some(parent) = current {
        if matches!(parent.kind(), "method_declaration" | "local_function_statement" | "lambda_expression" | "anonymous_method_expression" | "constructor_declaration") {
            return Some(parent);
        }
        current = parent.parent();
    }
    None
}

/// `(object sender, …EventArgs e)`: the signature of an event handler.
fn is_event_handler(method: Node, source: &str) -> bool {
    let Some(parameters) = method.child_by_field_name("parameters") else { return false };
    let list: Vec<Node> = parameters.named_children(&mut parameters.walk()).filter(|p| p.kind() == "parameter").collect();
    if list.len() != 2 {
        return false;
    }
    let ty = |p: Node| p.child_by_field_name("type").map(|t| text_of(t, source).trim_end_matches('?').to_string()).unwrap_or_default();
    let first = ty(list[0]);
    (first == "object" || first == "Object") && (ty(list[1]).ends_with("EventArgs") || ty(list[1]).ends_with("Args"))
}

fn in_loop(node: Node, stop: Node) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.id() == stop.id() {
            return false;
        }
        if matches!(parent.kind(), "for_statement" | "foreach_statement" | "while_statement" | "do_statement") {
            return true;
        }
        current = parent.parent();
    }
    false
}

/// Whether `name` is declared as a string local in `function`: `string s`, `var s = "…"`.
fn declared_string(function: Node, name: &str, source: &str) -> bool {
    let mut found = false;
    let mut stack = vec![function];
    while let Some(node) = stack.pop() {
        if node.kind() == "variable_declaration" {
            let ty = node.child_by_field_name("type").map(|t| text_of(t, source)).unwrap_or("");
            for declarator in node.named_children(&mut node.walk()).filter(|c| c.kind() == "variable_declarator") {
                if declarator.child_by_field_name("name").map(|n| text_of(n, source)) != Some(name) {
                    continue;
                }
                let value = text_of(declarator, source);
                let literal = value.split_once('=').map(|(_, v)| v.trim()).is_some_and(|v| v.starts_with('"') || v.starts_with("$\"") || v.starts_with("@\"") || v.starts_with("string.Empty"));
                found = ty == "string" || ty == "String" || (ty == "var" && literal);
            }
        }
        if node.kind() == "parameter" && node.child_by_field_name("name").map(|n| text_of(n, source)) == Some(name) {
            let ty = node.child_by_field_name("type").map(|t| text_of(t, source)).unwrap_or("");
            found = ty == "string" || ty == "String";
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    found
}

/// The problems NextIDE's inspections find in a C# file (the switched-off ones skipped).
pub fn inspect_csharp(source: &str, disabled_bits: u32) -> Vec<LspDiagnostic> {
    let Some(tree) = parse(Language::CSharp, source) else { return Vec::new() };
    let mut found = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "catch_clause" if enabled(disabled_bits, 0) => {
                if let Some(body) = node.child_by_field_name("body") {
                    // No statement and no comment between the braces.
                    if body.named_child_count() == 0 && text_of(body, source).trim_start_matches('{').trim_end_matches('}').trim().is_empty() {
                        let keyword = node.child(0).unwrap_or(node);
                        found.push(diagnostic(source, keyword, 0, "Empty catch block: the exception is swallowed.".into()));
                    }
                }
            }
            "method_declaration" | "local_function_statement" if enabled(disabled_bits, 1) => {
                let returns = node.child_by_field_name("returns").or_else(|| node.child_by_field_name("type")).map(|t| text_of(t, source)).unwrap_or("");
                if returns == "void" && is_async(node, source) && !is_event_handler(node, source) {
                    let name = node.child_by_field_name("name").unwrap_or(node);
                    found.push(diagnostic(source, name, 1, format!("async void method '{}': return Task (not an event handler).", text_of(name, source))));
                }
            }
            "invocation_expression" if enabled(disabled_bits, 2) => {
                let function = node.child_by_field_name("function").map(|f| text_of(f, source).replace(char::is_whitespace, "")).unwrap_or_default();
                if matches!(function.as_str(), "Thread.Sleep" | "System.Threading.Thread.Sleep") && enclosing_function(node).is_some_and(|f| is_async(f, source)) {
                    found.push(diagnostic(source, node, 2, "Thread.Sleep in an async method blocks the thread: use await Task.Delay.".into()));
                }
            }
            "member_access_expression" if enabled(disabled_bits, 3) => {
                let text = text_of(node, source).replace(char::is_whitespace, "");
                if text == "DateTime.Now" || text == "System.DateTime.Now" {
                    found.push(diagnostic(source, node, 3, "DateTime.Now is local time: consider DateTime.UtcNow.".into()));
                }
            }
            "assignment_expression" if enabled(disabled_bits, 4) => {
                let operator = node.child_by_field_name("operator").map(|o| text_of(o, source)).unwrap_or("");
                let left = node.child_by_field_name("left");
                if let (true, Some(left), Some(function)) = (operator == "+=", left.filter(|l| l.kind() == "identifier"), enclosing_function(node)) {
                    let name = text_of(left, source);
                    if in_loop(node, function) && declared_string(function, name, source) {
                        found.push(diagnostic(source, node, 4, format!("'{name}' is concatenated in a loop: use a StringBuilder.")));
                    }
                }
            }
            _ => {}
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    found.sort_by_key(|d| (d.range.start.line, d.range.start.character));
    found
}

// ------------------------------------------------------------ .editorconfig

/// The severities `.editorconfig` accepts for a diagnostic.
pub const SEVERITIES: [&str; 5] = ["none", "silent", "suggestion", "warning", "error"];

/// `text` (an .editorconfig, maybe empty) with `dotnet_diagnostic.<id>.severity = <severity>`
/// set in its `[*.cs]` section (added at the end when there is none).
pub fn set_severity(text: &str, id: &str, severity: &str) -> String {
    let key = format!("dotnet_diagnostic.{id}.severity");
    let line = format!("{key} = {severity}");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let is_section = |l: &str| l.trim_start().starts_with('[');
    let cs_section = |l: &str| {
        let t = l.trim();
        t.starts_with('[') && (t == "[*.cs]" || t == "[*.{cs,vb}]" || t == "[*.{vb,cs}]" || t == "[*.{cs,csx}]")
    };
    if let Some(start) = lines.iter().position(|l| cs_section(l)) {
        let end = lines[start + 1..].iter().position(|l| is_section(l)).map(|i| start + 1 + i).unwrap_or(lines.len());
        if let Some(existing) = (start + 1..end).find(|&i| lines[i].split('=').next().is_some_and(|k| k.trim().eq_ignore_ascii_case(&key))) {
            lines[existing] = line;
        } else {
            // After the section's last setting (blank lines before the next section kept).
            let mut at = end;
            while at > start + 1 && lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            lines.insert(at, line);
        }
    } else {
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("[*.cs]".to_string());
        lines.push(line);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// The diagnostic ids `.editorconfig` severities apply to: compiler (CS…), code style (IDE…),
/// analyzers (CA…, xUnit…), not NextIDE's (NX…) or other servers' plain numbers.
pub fn configurable(code: &str) -> bool {
    let letters: String = code.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits = &code[letters.len()..];
    letters.len() >= 2 && letters != "NX" && digits.len() >= 3 && digits.chars().all(|c| c.is_ascii_digit())
}

/// `#pragma warning disable <id>` before line `line` (0-based) and `restore` after it, with
/// its indentation: (insertion before, insertion after) as (byte offset, text).
pub fn pragma_edits(source: &str, line: usize, id: &str) -> Option<((usize, String), (usize, String))> {
    let mut start = 0;
    for (index, text) in source.split_inclusive('\n').enumerate() {
        if index == line {
            let indent: String = text.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let newline = if text.ends_with("\r\n") { "\r\n" } else { "\n" };
            let end = start + text.len();
            let after = if text.ends_with('\n') { (end, format!("{indent}#pragma warning restore {id}{newline}")) } else { (end, format!("{newline}{indent}#pragma warning restore {id}")) };
            return Some(((start, format!("{indent}#pragma warning disable {id}{newline}")), after));
        }
        start += text.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(source: &str) -> Vec<(String, usize)> {
        inspect_csharp(source, 0).into_iter().map(|d| (d.code, d.range.start.line)).collect()
    }

    #[test]
    fn empty_catch_blocks() {
        let source = "class A {\n  void M() {\n    try { } catch { }\n    try { } catch (Exception) {\n    }\n    try { } catch { /* ignored on purpose */ }\n    try { } catch { Log(); }\n  }\n}\n";
        assert_eq!(codes(source), [("NX0001".to_string(), 2), ("NX0001".to_string(), 3)]);
    }

    #[test]
    fn async_void_except_event_handlers() {
        let source = "class A {\n  async void Fire() { }\n  async void OnClick(object sender, EventArgs e) { }\n  async Task Ok() { }\n  void Sync() { }\n  void M() { async void Local() { } }\n}\n";
        assert_eq!(codes(source), [("NX0002".to_string(), 1), ("NX0002".to_string(), 5)]);
    }

    #[test]
    fn thread_sleep_only_in_async_code() {
        let source = "class A {\n  async Task M() { Thread.Sleep(10); await Task.Delay(1); }\n  void S() { Thread.Sleep(10); }\n  async Task L() { Action a = () => Thread.Sleep(1); }\n  void N() { Func<Task> f = async () => { System.Threading.Thread.Sleep(5); }; }\n}\n";
        assert_eq!(codes(source), [("NX0003".to_string(), 1), ("NX0003".to_string(), 4)]);
    }

    #[test]
    fn datetime_now_is_a_hint() {
        let source = "class A { void M() { var a = DateTime.Now; var b = DateTime.UtcNow; var c = DateTime.Now.Date; var d = NowProvider.Now; } }\n";
        let found = inspect_csharp(source, 0);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|d| d.code == "NX0004" && d.severity == Severity::Info));
        // Switched off: nothing.
        assert!(inspect_csharp(source, 1 << 3).is_empty());
    }

    #[test]
    fn string_concatenation_in_loops() {
        let source = "class A {\n  string M(string[] items, string p) {\n    string s = \"\";\n    var t = \"x\";\n    var n = 0;\n    var b = new StringBuilder();\n    foreach (var i in items) {\n      s += i;\n      t += i;\n      n += 1;\n      p += i;\n    }\n    s += \"end\";\n    return s;\n  }\n}\n";
        let found: Vec<usize> = inspect_csharp(source, 0).iter().filter(|d| d.code == "NX0005").map(|d| d.range.start.line).collect();
        assert_eq!(found, [7, 8, 10]);
    }

    #[test]
    fn severities_go_to_the_cs_section() {
        assert_eq!(set_severity("", "CA1822", "none"), "[*.cs]\ndotnet_diagnostic.CA1822.severity = none\n");
        let existing = "root = true\n\n[*.cs]\nindent_size = 4\ndotnet_diagnostic.IDE0005.severity = warning\n\n[*.json]\nindent_size = 2\n";
        assert_eq!(set_severity(existing, "IDE0005", "error"), "root = true\n\n[*.cs]\nindent_size = 4\ndotnet_diagnostic.IDE0005.severity = error\n\n[*.json]\nindent_size = 2\n");
        assert_eq!(set_severity(existing, "CS0168", "suggestion"), "root = true\n\n[*.cs]\nindent_size = 4\ndotnet_diagnostic.IDE0005.severity = warning\ndotnet_diagnostic.CS0168.severity = suggestion\n\n[*.json]\nindent_size = 2\n");
        assert_eq!(set_severity("[*]\nend_of_line = lf", "CS1591", "none"), "[*]\nend_of_line = lf\n\n[*.cs]\ndotnet_diagnostic.CS1591.severity = none\n");
        assert!(configurable("CS0168") && configurable("IDE0005") && configurable("CA1822") && configurable("xUnit1004"));
        assert!(!configurable("NX0001") && !configurable("2304") && !configurable("") && !configurable("E0308"));
    }

    #[test]
    fn pragmas_surround_the_line() {
        let source = "class A\n{\n    int x;\n}\n";
        let ((before_at, before), (after_at, after)) = pragma_edits(source, 2, "CS0169").unwrap();
        let result = format!("{}{}{}{}{}", &source[..before_at], before, &source[before_at..after_at], after, &source[after_at..]);
        assert_eq!(result, "class A\n{\n    #pragma warning disable CS0169\n    int x;\n    #pragma warning restore CS0169\n}\n");
        assert!(pragma_edits(source, 9, "X").is_none());
    }
}
