//! Small lexers for languages without a tree-sitter grammar in NextIDE: Dockerfile, Visual
//! Basic .NET and GDScript (Godot). Each gives colours (byte ranges and highlight classes) and
//! the declarations for the Structure view.

use super::syntax::{Symbol, SymbolKind, Token};
use std::ops::Range;

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn word_at(bytes: &[u8], at: usize) -> usize {
    let mut end = at;
    while end < bytes.len() && is_ident(bytes[end]) {
        end += 1;
    }
    end
}

fn number_at(bytes: &[u8], at: usize) -> usize {
    let mut end = at;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'.' || bytes[end] == b'_') {
        end += 1;
    }
    end
}

fn symbol(name: &str, kind: SymbolKind, container: &str, line: usize, column: usize, depth: usize) -> Symbol {
    Symbol { name: name.to_string(), kind, container: container.to_string(), line, column, depth }
}

// ------------------------------------------------------------------ Dockerfile

pub const DOCKERFILE_KEYWORDS: &[&str] = &["FROM", "RUN", "CMD", "LABEL", "MAINTAINER", "EXPOSE", "ENV", "ADD", "COPY", "ENTRYPOINT", "VOLUME", "USER", "WORKDIR", "ARG", "ONBUILD", "STOPSIGNAL", "HEALTHCHECK", "SHELL", "AS"];

pub fn dockerfile_tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut line_start = 0;
    let mut continued = false;
    while line_start < bytes.len() {
        let line_end = text[line_start..].find('\n').map(|e| line_start + e).unwrap_or(bytes.len());
        let line = &text[line_start..line_end];
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let mut i = line_start + indent;
        if trimmed.starts_with('#') {
            out.push((i..line_end, Token::Comment));
        } else {
            let mut instruction = String::new();
            if !continued && i < line_end {
                let end = word_at(bytes, i);
                instruction = text[i..end].to_ascii_uppercase();
                if DOCKERFILE_KEYWORDS.contains(&instruction.as_str()) {
                    out.push((i..end, Token::Keyword));
                    i = end;
                }
            }
            let mut after_as = false;
            while i < line_end {
                let c = bytes[i];
                match c {
                    b'"' | b'\'' => {
                        let mut end = i + 1;
                        while end < line_end && bytes[end] != c {
                            end += if bytes[end] == b'\\' { 2 } else { 1 };
                        }
                        let end = (end + 1).min(line_end);
                        out.push((i..end, Token::String));
                        i = end;
                    }
                    b'$' => {
                        let end = if bytes.get(i + 1) == Some(&b'{') { text[i..line_end].find('}').map(|e| i + e + 1).unwrap_or(line_end) } else { word_at(bytes, i + 1) };
                        if end > i + 1 {
                            out.push((i..end, Token::Variable));
                        }
                        i = end.max(i + 1);
                    }
                    b'-' if bytes.get(i + 1) == Some(&b'-') && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                        let mut end = i + 2;
                        while end < line_end && (is_ident(bytes[end]) || bytes[end] == b'-') {
                            end += 1;
                        }
                        out.push((i..end, Token::Attribute));
                        i = end;
                    }
                    b'#' if i > 0 && bytes[i - 1].is_ascii_whitespace() && instruction != "RUN" => {
                        out.push((i..line_end, Token::Comment));
                        i = line_end;
                    }
                    b'[' | b']' | b',' | b'=' | b'\\' => {
                        out.push((i..i + 1, Token::Punctuation));
                        i += 1;
                    }
                    c if c.is_ascii_digit() && (i == 0 || !is_ident(bytes[i - 1])) && instruction == "EXPOSE" => {
                        let end = number_at(bytes, i);
                        out.push((i..end, Token::Number));
                        i = end;
                    }
                    c if is_ident(c) => {
                        let end = word_at(bytes, i);
                        let word = &text[i..end];
                        if instruction == "FROM" && word.eq_ignore_ascii_case("as") && bytes.get(end).is_some_and(|b| b.is_ascii_whitespace()) {
                            out.push((i..end, Token::Keyword));
                            after_as = true;
                        } else if after_as {
                            out.push((i..end, Token::Type));
                            after_as = false;
                        }
                        i = end;
                    }
                    _ => i += 1,
                }
            }
        }
        continued = line.trim_end().ends_with('\\') && !trimmed.starts_with('#');
        line_start = line_end + 1;
    }
    out
}

/// The build stages (`FROM image AS name`).
pub fn dockerfile_symbols(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.len() < 5 || !trimmed[..5].eq_ignore_ascii_case("FROM ") {
            continue;
        }
        let words: Vec<&str> = trimmed.split_whitespace().filter(|w| !w.starts_with("--")).collect();
        let image = words.get(1).copied().unwrap_or("");
        let name = match words.iter().position(|w| w.eq_ignore_ascii_case("as")) {
            Some(at) => format!("{} ({image})", words.get(at + 1).copied().unwrap_or("")),
            None => image.to_string(),
        };
        out.push(symbol(&name, SymbolKind::Module, "", index + 1, line.len() - trimmed.len() + 1, 0));
    }
    out
}

// ------------------------------------------------------------- Visual Basic .NET

pub const VB_KEYWORDS: &[&str] = &[
    "AddHandler", "AddressOf", "Alias", "And", "AndAlso", "As", "Async", "Await", "ByRef", "ByVal", "Call", "Case", "Catch", "CBool", "CByte", "CChar", "CDate",
    "CDbl", "CDec", "CInt", "Class", "CLng", "CObj", "Const", "Continue", "CSByte", "CShort", "CSng", "CStr", "CType", "CUInt", "CULng", "CUShort", "Declare",
    "Default", "Delegate", "Dim", "DirectCast", "Do", "Each", "Else", "ElseIf", "End", "Enum", "Erase", "Error", "Event", "Exit", "False", "Finally", "For",
    "Friend", "Function", "Get", "GetType", "Global", "GoTo", "Handles", "If", "Implements", "Imports", "In", "Inherits", "Interface", "Is", "IsNot", "Iterator",
    "Key", "Let", "Lib", "Like", "Loop", "Me", "Mod", "Module", "MustInherit", "MustOverride", "MyBase", "MyClass", "NameOf", "Namespace", "Narrowing", "New",
    "Next", "Not", "Nothing", "NotInheritable", "NotOverridable", "Of", "On", "Operator", "Option", "Optional", "Or", "OrElse", "Overloads", "Overridable",
    "Overrides", "ParamArray", "Partial", "Private", "Property", "Protected", "Public", "RaiseEvent", "ReadOnly", "ReDim", "RemoveHandler", "Resume", "Return",
    "Select", "Set", "Shadows", "Shared", "Static", "Step", "Stop", "Structure", "Sub", "SyncLock", "Then", "Throw", "To", "True", "Try", "TryCast", "TypeOf",
    "Using", "When", "While", "Widening", "With", "WithEvents", "WriteOnly", "Xor", "Yield", "Strict", "Explicit", "Infer", "Off",
];

const VB_TYPES: &[&str] = &["Boolean", "Byte", "Char", "Date", "Decimal", "Double", "Integer", "Long", "Object", "SByte", "Short", "Single", "String", "UInteger", "ULong", "UShort"];

fn vb_keyword(word: &str) -> Option<Token> {
    if VB_TYPES.iter().any(|k| k.eq_ignore_ascii_case(word)) {
        Some(Token::Type)
    } else if VB_KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word)) {
        Some(Token::Keyword)
    } else {
        None
    }
}

pub fn vb_tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line_start = true;
    let mut previous_word = String::new();
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\n' => {
                line_start = true;
                i += 1;
                continue;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
                continue;
            }
            b'\'' => {
                let end = text[i..].find('\n').map(|e| i + e).unwrap_or(bytes.len());
                out.push((i..end, Token::Comment));
                i = end;
            }
            b'"' => {
                let mut end = i + 1;
                while end < bytes.len() && bytes[end] != b'\n' {
                    if bytes[end] == b'"' {
                        if bytes.get(end + 1) == Some(&b'"') {
                            end += 2;
                            continue;
                        }
                        end += 1;
                        break;
                    }
                    end += 1;
                }
                // "a"c is a Char.
                if bytes.get(end).is_some_and(|b| *b == b'c' || *b == b'C') && !bytes.get(end + 1).is_some_and(|b| is_ident(*b)) {
                    end += 1;
                }
                let start = if i > 0 && bytes[i - 1] == b'$' { i - 1 } else { i };
                out.push((start..end, Token::String));
                i = end;
            }
            b'#' if line_start => {
                // #Region, #End Region, #If, #Const…
                let end = text[i..].find('\n').map(|e| i + e).unwrap_or(bytes.len());
                let directive_end = word_at(bytes, i + 1);
                out.push((i..directive_end, Token::Keyword));
                let rest = &text[directive_end..end];
                if let Some(quote) = rest.find('"') {
                    out.push((directive_end + quote..end, Token::String));
                } else if rest.trim_start().to_ascii_lowercase().starts_with("region") {
                    out.push((directive_end..end, Token::Keyword));
                }
                i = end;
            }
            b'<' if line_start && bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) => {
                // An attribute: <Serializable>, <TestMethod()>.
                let end = text[i..].find('>').map(|e| i + e + 1).filter(|e| !text[i..*e].contains('\n')).unwrap_or(i + 1);
                out.push((i..end, Token::Attribute));
                i = end;
            }
            c if c.is_ascii_digit() => {
                let end = number_at(bytes, i);
                out.push((i..end, Token::Number));
                i = end;
            }
            c if is_ident(c) => {
                let end = word_at(bytes, i);
                let word = &text[i..end];
                if word.eq_ignore_ascii_case("rem") && line_start {
                    let end = text[i..].find('\n').map(|e| i + e).unwrap_or(bytes.len());
                    out.push((i..end, Token::Comment));
                    i = end;
                    continue;
                }
                let prev = previous_word.to_ascii_lowercase();
                let token = match vb_keyword(word) {
                    Some(token) => Some(token),
                    None if matches!(prev.as_str(), "sub" | "function") => Some(Token::Function),
                    None if matches!(prev.as_str(), "class" | "module" | "structure" | "interface" | "enum" | "as" | "new" | "inherits" | "implements" | "of") => Some(Token::Type),
                    None if bytes.get(end) == Some(&b'(') => Some(Token::Function),
                    None => None,
                };
                if let Some(token) = token {
                    out.push((i..end, token));
                }
                previous_word = word.to_string();
                i = end;
                line_start = false;
                continue;
            }
            _ => i += 1,
        }
        line_start = false;
    }
    out
}

/// Namespaces, types and members, nested as declared (`End Class` closes a class).
pub fn vb_symbols(text: &str) -> Vec<Symbol> {
    const MODIFIERS: &[&str] = &[
        "public", "private", "protected", "friend", "shared", "overrides", "overridable", "mustoverride", "notoverridable", "overloads", "shadows", "partial",
        "mustinherit", "notinheritable", "async", "iterator", "readonly", "writeonly", "default", "static", "widening", "narrowing", "withevents", "dim", "const",
    ];
    let mut out = Vec::new();
    let mut stack: Vec<(String, String)> = Vec::new(); // (block keyword, name)
    let lines: Vec<&str> = text.lines().collect();
    // A property with a body (Get / Set on the next lines) ends with End Property; an
    // auto-property (`Public Property Name As String`) has no body.
    let has_accessors = |index: usize| {
        lines.iter().skip(index + 1).map(|l| l.trim()).find(|l| !l.is_empty() && !l.starts_with('\'')).is_some_and(|l| {
            let lower = l.to_ascii_lowercase();
            ["get", "set", "<", "private set", "private get", "protected set", "friend set"].iter().any(|p| lower == *p || lower.starts_with(&format!("{p}(")) || lower.starts_with(&format!("{p} ")) || (*p == "<" && lower.starts_with('<')))
        })
    };
    for (index, line) in lines.iter().enumerate() {
        let code = line.split('\'').next().unwrap_or("");
        let words: Vec<&str> = code.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let lower: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
        if lower[0] == "end" {
            if let Some(kind) = lower.get(1) {
                if let Some(at) = stack.iter().rposition(|(k, _)| k == kind) {
                    stack.truncate(at);
                }
            }
            continue;
        }
        let mut at = 0;
        while at < lower.len() && MODIFIERS.contains(&lower[at].as_str()) {
            at += 1;
        }
        let Some(keyword) = lower.get(at) else { continue };
        let (kind, block) = match keyword.as_str() {
            "namespace" => (SymbolKind::Module, true),
            "class" => (SymbolKind::Class, true),
            "module" => (SymbolKind::Module, true),
            "structure" => (SymbolKind::Struct, true),
            "interface" => (SymbolKind::Interface, true),
            "enum" => (SymbolKind::Enum, true),
            "sub" => (SymbolKind::Method, true),
            "function" | "operator" => (SymbolKind::Method, true),
            "property" => (SymbolKind::Property, has_accessors(index)),
            "event" => (SymbolKind::Event, false),
            "delegate" => (SymbolKind::Delegate, false),
            _ if at > 0 && lower[at - 1] == "dim" || at > 0 && lower[at - 1] == "const" || (at > 0 && stack.last().is_some_and(|(k, _)| matches!(k.as_str(), "class" | "module" | "structure"))) => {
                let name = words[at].split(['(', '=']).next().unwrap_or("");
                if !name.is_empty() && name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && !stack.iter().any(|(k, _)| matches!(k.as_str(), "sub" | "function" | "property")) {
                    let container: Vec<&str> = stack.iter().filter(|(k, _)| k != "namespace").map(|(_, n)| n.as_str()).collect();
                    let kind = if lower[at - 1] == "const" { SymbolKind::Constant } else { SymbolKind::Field };
                    out.push(symbol(name, kind, &container.join("."), index + 1, line.find(words[at]).unwrap_or(0) + 1, container.len()));
                }
                continue;
            }
            _ => continue,
        };
        let name_index = if keyword == "delegate" { at + 2 } else { at + 1 };
        let Some(raw) = words.get(name_index) else { continue };
        let name = raw.split(['(', '{']).next().unwrap_or(raw);
        if name.is_empty() {
            continue;
        }
        let kind = if keyword == "sub" && name.eq_ignore_ascii_case("new") { SymbolKind::Constructor } else { kind };
        // Inside a method, nothing else is a declaration of the outline.
        if stack.iter().any(|(k, _)| matches!(k.as_str(), "sub" | "function" | "property" | "operator")) {
            continue;
        }
        let container: Vec<&str> = stack.iter().filter(|(k, _)| k != "namespace").map(|(_, n)| n.as_str()).collect();
        let column = line.to_ascii_lowercase().find(&format!("{keyword} ")).map(|c| c + keyword.len() + 2).unwrap_or(1);
        let depth = stack.iter().filter(|(k, _)| k != "namespace").count();
        out.push(symbol(name, kind, &container.join("."), index + 1, column, depth));
        // MustOverride and interface members have no body (no End).
        let abstract_member = lower.iter().any(|w| w == "mustoverride") || stack.last().is_some_and(|(k, _)| k == "interface");
        if block && !abstract_member && !lower.iter().any(|w| w == "declare") {
            stack.push((keyword.clone(), name.to_string()));
        }
    }
    out
}

/// A new Visual Basic class file in a project's folder (the root namespace is implied by the
/// project in VB). Returns the file.
pub fn add_vb_class(project: &std::path::Path, name: &str) -> Result<std::path::PathBuf, String> {
    let file = project.parent().unwrap_or(std::path::Path::new(".")).join(format!("{name}.vb"));
    if file.exists() {
        return Err(format!("{} exists.", file.display()));
    }
    std::fs::write(&file, format!("Public Class {name}\n\nEnd Class\n")).map_err(|e| e.to_string())?;
    Ok(file)
}

// ----------------------------------------------------------------------- GDScript

pub const GDSCRIPT_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "await", "break", "breakpoint", "class", "class_name", "const", "continue", "elif", "else", "enum", "extends", "false", "for", "func",
    "if", "in", "is", "match", "not", "null", "or", "pass", "preload", "return", "self", "signal", "static", "super", "true", "var", "void", "when", "while",
    "yield", "PI", "TAU", "INF", "NAN",
];

const GDSCRIPT_TYPES: &[&str] = &["bool", "int", "float", "String", "StringName", "NodePath", "Vector2", "Vector2i", "Vector3", "Vector3i", "Vector4", "Color", "Rect2", "Transform2D", "Transform3D", "Basis", "Quaternion", "Array", "Dictionary", "Callable", "Signal", "Object", "Node", "Node2D", "Node3D", "Resource"];

pub fn gdscript_tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut previous = String::new();
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'#' => {
                let end = text[i..].find('\n').map(|e| i + e).unwrap_or(bytes.len());
                out.push((i..end, Token::Comment));
                i = end;
            }
            b'"' | b'\'' => {
                let triple = text[i..].starts_with("\"\"\"") || text[i..].starts_with("'''");
                let end = if triple {
                    let delimiter = &text[i..i + 3];
                    text[i + 3..].find(delimiter).map(|e| i + 3 + e + 3).unwrap_or(bytes.len())
                } else {
                    let mut end = i + 1;
                    while end < bytes.len() && bytes[end] != c && bytes[end] != b'\n' {
                        end += if bytes[end] == b'\\' { 2 } else { 1 };
                    }
                    (end + 1).min(bytes.len())
                };
                // &"StringName", ^"NodePath"
                let start = if i > 0 && matches!(bytes[i - 1], b'&' | b'^') { i - 1 } else { i };
                out.push((start..end, Token::String));
                i = end;
            }
            b'@' => {
                let end = word_at(bytes, i + 1);
                out.push((i..end, Token::Attribute));
                i = end.max(i + 1);
            }
            b'$' | b'%' if bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic() || *b == b'"') => {
                // $Path/To/Node, %UniqueNode
                let mut end = i + 1;
                while end < bytes.len() && (is_ident(bytes[end]) || bytes[end] == b'/') {
                    end += 1;
                }
                out.push((i..end, Token::Variable));
                i = end;
            }
            c if c.is_ascii_digit() => {
                let end = number_at(bytes, i);
                out.push((i..end, Token::Number));
                i = end;
            }
            c if is_ident(c) => {
                let end = word_at(bytes, i);
                let word = &text[i..end];
                let token = if GDSCRIPT_KEYWORDS.contains(&word) {
                    Some(Token::Keyword)
                } else if GDSCRIPT_TYPES.contains(&word) || matches!(previous.as_str(), "extends" | "class_name" | "class" | "->") || (previous == ":" && word.starts_with(|c: char| c.is_ascii_uppercase())) {
                    Some(Token::Type)
                } else if previous == "func" || previous == "signal" || bytes.get(end) == Some(&b'(') {
                    Some(Token::Function)
                } else if word.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()) && word.len() > 1 {
                    Some(Token::Constant)
                } else {
                    None
                };
                if let Some(token) = token {
                    out.push((i..end, token));
                }
                previous = word.to_string();
                i = end;
                continue;
            }
            b'-' if bytes.get(i + 1) == Some(&b'>') => {
                previous = "->".into();
                i += 2;
                continue;
            }
            b':' => {
                previous = ":".into();
                i += 1;
                continue;
            }
            _ => i += 1,
        }
        if !c.is_ascii_whitespace() {
            previous.clear();
        }
    }
    out
}

pub fn gdscript_symbols(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    // (indent, class name) of the inner classes the lines are in.
    let mut classes: Vec<(usize, String)> = Vec::new();
    // The indentation of the function the lines are in (their variables are locals).
    let mut function: Option<usize> = None;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        while classes.last().is_some_and(|(level, _)| indent <= *level) {
            classes.pop();
        }
        if function.is_some_and(|level| indent <= level) {
            function = None;
        }
        let trimmed = trimmed.trim_start_matches(|c: char| c == '@' || c.is_alphanumeric() || c == '_').trim_start();
        let code = if line.trim_start().starts_with('@') { trimmed } else { line.trim_start() };
        let code = code.strip_prefix("static ").unwrap_or(code);
        let (kind, rest) = if let Some(rest) = code.strip_prefix("func ") {
            (SymbolKind::Function, rest)
        } else if let Some(rest) = code.strip_prefix("class_name ") {
            (SymbolKind::Class, rest)
        } else if let Some(rest) = code.strip_prefix("class ") {
            (SymbolKind::Class, rest)
        } else if let Some(rest) = code.strip_prefix("signal ") {
            (SymbolKind::Event, rest)
        } else if let Some(rest) = code.strip_prefix("enum ") {
            (SymbolKind::Enum, rest)
        } else if let Some(rest) = code.strip_prefix("const ") {
            (SymbolKind::Constant, rest)
        } else if let Some(rest) = code.strip_prefix("var ") {
            // Only the fields of the script or of a class, not local variables.
            if function.is_some() {
                continue;
            }
            (SymbolKind::Field, rest)
        } else {
            continue;
        };
        let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if name.is_empty() {
            continue;
        }
        let container = classes.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(".");
        let column = line.find(&name).unwrap_or(0) + 1;
        out.push(symbol(&name, kind, &container, index + 1, column, classes.len()));
        if code.starts_with("class ") {
            classes.push((indent, name));
        } else if kind == SymbolKind::Function {
            function = Some(indent);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_of(tokens: &[(Range<usize>, Token)], text: &str, needle: &str) -> Option<Token> {
        let at = text.find(needle)?;
        tokens.iter().find(|(r, _)| r.start <= at && at < r.end).map(|(_, t)| *t)
    }

    #[test]
    fn dockerfile() {
        let text = "# syntax=docker/dockerfile:1\nFROM mcr.microsoft.com/dotnet/sdk:10.0 AS build\nARG BUILD_CONFIGURATION=Release\nWORKDIR /src\nCOPY [\"Api/Api.csproj\", \"Api/\"]\nRUN dotnet restore \\\n    \"Api/Api.csproj\"\nCOPY --from=build /app/publish .\nENV PATH=\"${PATH}:/tools\" HOME=$HOME\nEXPOSE 8080\nFROM base\n";
        let t = dockerfile_tokens(text);
        assert_eq!(token_of(&t, text, "# syntax"), Some(Token::Comment));
        assert_eq!(token_of(&t, text, "FROM"), Some(Token::Keyword));
        assert_eq!(token_of(&t, text, "AS build"), Some(Token::Keyword));
        assert_eq!(token_of(&t, text, "build\nARG"), Some(Token::Type));
        assert_eq!(token_of(&t, text, "\"Api/Api.csproj\""), Some(Token::String));
        assert_eq!(token_of(&t, text, "--from"), Some(Token::Attribute));
        assert_eq!(token_of(&t, text, "${PATH}"), Some(Token::String), "inside a string");
        assert_eq!(token_of(&t, text, "$HOME"), Some(Token::Variable));
        assert_eq!(token_of(&t, text, "8080"), Some(Token::Number));
        assert_eq!(token_of(&t, text, "    \"Api"), None, "a continuation line has no instruction");
        let stages: Vec<String> = dockerfile_symbols(text).into_iter().map(|s| s.name).collect();
        assert_eq!(stages, ["build (mcr.microsoft.com/dotnet/sdk:10.0)", "base"]);
    }

    const VB: &str = r#"Imports System.Text

Namespace Demo
    ''' <summary>A calculator.</summary>
    <Serializable>
    Public Class Calculator
        Private Const Version As Integer = 2
        Private total As Decimal

        #Region "Operations"
        Public Function Add(a As Integer, b As Integer) As Integer
            Dim result = a + b ' local
            Return result
        End Function

        Public Sub New()
            total = 0
        End Sub
        #End Region

        Public Property Name As String
        Public Event Changed As EventHandler
    End Class

    Public Interface IShape
        Function Area() As Double
    End Interface
End Namespace
"#;

    #[test]
    fn visual_basic() {
        let t = vb_tokens(VB);
        assert_eq!(token_of(&t, VB, "Imports"), Some(Token::Keyword));
        assert_eq!(token_of(&t, VB, "''' <summary>"), Some(Token::Comment));
        assert_eq!(token_of(&t, VB, "<Serializable>"), Some(Token::Attribute));
        assert_eq!(token_of(&t, VB, "Calculator"), Some(Token::Type));
        assert_eq!(token_of(&t, VB, "Integer = 2"), Some(Token::Type));
        assert_eq!(token_of(&t, VB, "#Region"), Some(Token::Keyword));
        assert_eq!(token_of(&t, VB, "\"Operations\""), Some(Token::String));
        assert_eq!(token_of(&t, VB, "Add("), Some(Token::Function));
        assert_eq!(token_of(&t, VB, "' local"), Some(Token::Comment));
        assert_eq!(token_of(&t, VB, "2\n"), Some(Token::Number));

        let symbols = vb_symbols(VB);
        let names: Vec<(&str, SymbolKind, &str)> = symbols.iter().map(|s| (s.name.as_str(), s.kind, s.container.as_str())).collect();
        assert!(names.contains(&("Demo", SymbolKind::Module, "")));
        assert!(names.contains(&("Calculator", SymbolKind::Class, "")));
        assert!(names.contains(&("Version", SymbolKind::Constant, "Calculator")));
        assert!(names.contains(&("total", SymbolKind::Field, "Calculator")));
        assert!(names.contains(&("Add", SymbolKind::Method, "Calculator")));
        assert!(names.contains(&("New", SymbolKind::Constructor, "Calculator")));
        assert!(names.contains(&("Name", SymbolKind::Property, "Calculator")));
        assert!(names.contains(&("Changed", SymbolKind::Event, "Calculator")));
        assert!(names.contains(&("Area", SymbolKind::Method, "IShape")));
        assert!(!names.iter().any(|(n, _, _)| *n == "result"), "locals are not listed");
        let add = symbols.iter().find(|s| s.name == "Add").unwrap();
        assert_eq!((add.line, add.depth), (11, 1));
    }

    #[test]
    fn gdscript() {
        let text = "@tool\nextends CharacterBody2D\nclass_name Player\n\nsignal died(reason: String)\nconst SPEED := 300.0\n@export var health: int = 100\nvar _velocity := Vector2.ZERO\n\nfunc _physics_process(delta: float) -> void:\n\tvar input := Input.get_vector(\"left\", \"right\", \"up\", \"down\")\n\t$Sprite2D.flip_h = input.x < 0\n\nclass Inventory:\n\tvar items: Array = []\n\tfunc add(item) -> void:\n\t\titems.append(item)\n";
        let t = gdscript_tokens(text);
        assert_eq!(token_of(&t, text, "@tool"), Some(Token::Attribute));
        assert_eq!(token_of(&t, text, "extends"), Some(Token::Keyword));
        assert_eq!(token_of(&t, text, "CharacterBody2D"), Some(Token::Type));
        assert_eq!(token_of(&t, text, "SPEED"), Some(Token::Constant));
        assert_eq!(token_of(&t, text, "_physics_process"), Some(Token::Function));
        assert_eq!(token_of(&t, text, "\"left\""), Some(Token::String));
        assert_eq!(token_of(&t, text, "$Sprite2D"), Some(Token::Variable));
        assert_eq!(token_of(&t, text, "300.0"), Some(Token::Number));
        let symbols = gdscript_symbols(text);
        let names: Vec<(&str, SymbolKind, &str)> = symbols.iter().map(|s| (s.name.as_str(), s.kind, s.container.as_str())).collect();
        assert_eq!(
            names,
            [
                ("Player", SymbolKind::Class, ""),
                ("died", SymbolKind::Event, ""),
                ("SPEED", SymbolKind::Constant, ""),
                ("health", SymbolKind::Field, ""),
                ("_velocity", SymbolKind::Field, ""),
                ("_physics_process", SymbolKind::Function, ""),
                ("Inventory", SymbolKind::Class, ""),
                ("items", SymbolKind::Field, "Inventory"),
                ("add", SymbolKind::Function, "Inventory"),
            ]
        );
    }
}
