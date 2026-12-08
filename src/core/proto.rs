//! Protocol Buffers (.proto): a small lexer for the colours, the declarations for the
//! structure view and the index (messages, enums, services and their rpcs, fields), and what a
//! gRPC request needs to know about a service (its package, its methods' request messages).

use super::syntax::{Symbol, SymbolKind, Token};
use std::ops::Range;

pub const KEYWORDS: &[&str] = &[
    "syntax", "edition", "package", "import", "option", "message", "enum", "service", "rpc", "returns", "stream", "oneof", "map", "repeated", "optional",
    "required", "reserved", "extensions", "extend", "to", "max", "weak", "public", "group",
];

pub const SCALARS: &[&str] = &["double", "float", "int32", "int64", "uint32", "uint64", "sint32", "sint64", "fixed32", "fixed64", "sfixed32", "sfixed64", "bool", "string", "bytes"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Raw {
    Ident,
    Number,
    Str,
    Comment,
    Punct(u8),
}

/// Words, numbers, strings, comments and punctuation, with their byte ranges.
pub(super) fn raw_tokens(text: &str) -> Vec<(Range<usize>, Raw)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let start = i;
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push((start..i, Raw::Comment));
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push((start..i, Raw::Comment));
        } else if b == b'"' || b == b'\'' {
            i += 1;
            while i < bytes.len() && bytes[i] != b && bytes[i] != b'\n' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(bytes.len());
            out.push((start..i, Raw::Str));
        } else if b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            out.push((start..i, Raw::Number));
        } else if b.is_ascii_alphabetic() || b == b'_' || b == b'.' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic()) {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.') {
                i += 1;
            }
            out.push((start..i, Raw::Ident));
        } else {
            // Multi-byte characters are skipped whole.
            i += text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            if b.is_ascii() {
                out.push((start..i, Raw::Punct(b)));
            }
        }
    }
    out
}

/// The colours of a .proto file.
pub fn tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let raw = raw_tokens(text);
    let mut out = Vec::with_capacity(raw.len());
    let mut in_option = false; // between `[` and `]`, or after `option`
    for (index, (range, kind)) in raw.iter().enumerate() {
        let token = match kind {
            Raw::Comment => Some(Token::Comment),
            Raw::Str => Some(Token::String),
            Raw::Number => Some(Token::Number),
            Raw::Punct(b'[') => {
                in_option = true;
                Some(Token::Punctuation)
            }
            Raw::Punct(b']' | b';') => {
                in_option = false;
                Some(Token::Punctuation)
            }
            Raw::Punct(b'=') => Some(Token::Operator),
            Raw::Punct(_) => Some(Token::Punctuation),
            Raw::Ident => {
                let word = &text[range.clone()];
                let previous = index.checked_sub(1).and_then(|p| raw.get(p)).filter(|(_, k)| *k == Raw::Ident).map(|(r, _)| &text[r.clone()]);
                let next = raw.get(index + 1).map(|(_, k)| *k);
                if KEYWORDS.contains(&word) {
                    if word == "option" {
                        in_option = true;
                    }
                    Some(Token::Keyword)
                } else if SCALARS.contains(&word) {
                    Some(Token::Type)
                } else if matches!(word, "true" | "false" | "inf" | "nan") {
                    Some(Token::Constant)
                } else if in_option {
                    Some(Token::Attribute)
                } else if previous == Some("rpc") {
                    Some(Token::Function)
                } else if matches!(previous, Some("message" | "enum" | "service" | "extend")) {
                    Some(Token::Type)
                } else if previous == Some("package") {
                    Some(Token::Namespace)
                } else if next == Some(Raw::Punct(b'=')) {
                    // A field (`name = 1`) or an enum value (`RED = 0`).
                    Some(if word.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') { Token::Constant } else { Token::Property })
                } else {
                    // A type name: a message, an enum or a well-known type.
                    Some(Token::Type)
                }
            }
        };
        if let Some(token) = token {
            out.push((range.clone(), token));
        }
    }
    out
}

/// A message's field: (name, type, repeated).
pub type Field = (String, String, bool);

/// What a .proto file declares, for gRPC requests.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outline {
    pub package: Option<String>,
    pub services: Vec<String>,
    /// (service, method, request message, 0-based line of the rpc).
    pub methods: Vec<(String, String, String, usize)>,
    /// Message name (nested ones dotted: Outer.Inner) → its fields.
    pub messages: Vec<(String, Vec<Field>)>,
    pub enums: Vec<String>,
    /// Declarations, as the structure view lists them.
    pub symbols: Vec<Symbol>,
}

pub fn outline(text: &str) -> Outline {
    let raw: Vec<(Range<usize>, Raw)> = raw_tokens(text).into_iter().filter(|(_, k)| *k != Raw::Comment).collect();
    let word = |i: usize| raw.get(i).filter(|(_, k)| *k == Raw::Ident).map(|(r, _)| &text[r.clone()]);
    let punct = |i: usize| raw.get(i).and_then(|(_, k)| if let Raw::Punct(b) = k { Some(*b) } else { None });
    let position = |at: usize| {
        let line = text[..at].matches('\n').count();
        let column = at - text[..at].rfind('\n').map(|n| n + 1).unwrap_or(0) + 1;
        (line, column)
    };
    let mut out = Outline::default();
    // Open blocks: (kind, name); `None` for braces that are not declarations (options).
    let mut stack: Vec<Option<(&str, String)>> = Vec::new();
    // Inside `[…]`: field options, not fields.
    let mut brackets = 0usize;
    let mut i = 0;
    while i < raw.len() {
        let container = || stack.iter().flatten().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(".");
        let depth = stack.iter().flatten().count();
        let current = stack.iter().rev().flatten().next().map(|(k, n)| (*k, n.clone()));
        match (word(i), punct(i)) {
            (Some("package"), _) => {
                out.package = word(i + 1).map(str::to_string);
                i += 2;
                continue;
            }
            (Some(keyword @ ("message" | "enum" | "service" | "oneof")), _) if word(i + 1).is_some() && punct(i + 2) == Some(b'{') => {
                let name = word(i + 1).unwrap_or_default().to_string();
                let kind = match keyword {
                    "message" => SymbolKind::Class,
                    "enum" => SymbolKind::Enum,
                    "service" => SymbolKind::Interface,
                    _ => SymbolKind::Property,
                };
                let (line, column) = position(raw[i + 1].0.start);
                out.symbols.push(Symbol { name: name.clone(), kind, container: container(), line: line + 1, column, depth });
                match keyword {
                    "service" => out.services.push(name.clone()),
                    "message" => {
                        let prefix = stack.iter().flatten().filter(|(k, _)| *k == "message").map(|(_, n)| format!("{n}.")).collect::<String>();
                        out.messages.push((format!("{prefix}{name}"), Vec::new()));
                    }
                    "enum" => out.enums.push(name.clone()),
                    _ => {}
                }
                stack.push(Some((keyword, name)));
                i += 3;
                continue;
            }
            (Some("rpc"), _) if word(i + 1).is_some() => {
                let name = word(i + 1).unwrap_or_default().to_string();
                let (line, column) = position(raw[i + 1].0.start);
                out.symbols.push(Symbol { name: name.clone(), kind: SymbolKind::Method, container: container(), line: line + 1, column, depth });
                // rpc Name ( [stream] Request ) returns ( … )
                let mut j = i + 2;
                if punct(j) == Some(b'(') {
                    j += 1;
                }
                if word(j) == Some("stream") {
                    j += 1;
                }
                let request = word(j).unwrap_or_default().trim_start_matches('.').to_string();
                if let Some((_, service)) = current.filter(|(k, _)| *k == "service") {
                    out.methods.push((service, name, request, line));
                }
                i += 2;
                continue;
            }
            (_, Some(b'[')) => brackets += 1,
            (_, Some(b']')) => brackets = brackets.saturating_sub(1),
            (_, Some(b'{')) => stack.push(None),
            (_, Some(b'}')) => {
                stack.pop();
            }
            // A field: [label] type name = number;   or an enum value: NAME = number;
            (Some(name), _) if brackets == 0 && word(i.wrapping_sub(1)) != Some("option") && punct(i + 1) == Some(b'=') && raw.get(i + 2).is_some_and(|(_, k)| *k == Raw::Number) && current.is_some() => {
                let (kind, in_message) = match current.as_ref().map(|(k, _)| *k) {
                    Some("enum") => (SymbolKind::EnumMember, false),
                    Some("message" | "oneof") => (SymbolKind::Field, true),
                    _ => {
                        i += 1;
                        continue;
                    }
                };
                let (line, column) = position(raw[i].0.start);
                out.symbols.push(Symbol { name: name.to_string(), kind, container: container(), line: line + 1, column, depth });
                if in_message {
                    // The type: the word before the name, or map<…>.
                    let ty = if punct(i.wrapping_sub(1)) == Some(b'>') { "map".to_string() } else { word(i.wrapping_sub(1)).unwrap_or("").to_string() };
                    let repeated = word(i.wrapping_sub(2)) == Some("repeated");
                    // The message that owns it (a oneof's fields belong to its message).
                    let owner = stack.iter().flatten().filter(|(k, _)| *k == "message").map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(".");
                    if let Some((_, fields)) = out.messages.iter_mut().rev().find(|(n, _)| *n == owner) {
                        fields.push((name.to_string(), ty, repeated));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// A JSON body to fill for a message: its fields with empty values ("" , 0, false, {}, []).
pub fn json_template(outline: &Outline, message: &str, depth: usize) -> String {
    let indent = "  ".repeat(depth + 1);
    let short = message.rsplit('.').next().unwrap_or(message);
    let Some((_, fields)) = outline.messages.iter().find(|(n, _)| n == message || n.ends_with(&format!(".{short}")) || n == short) else { return "{}".into() };
    if fields.is_empty() {
        return "{}".into();
    }
    let mut lines = Vec::new();
    for (name, ty, repeated) in fields {
        let value = match ty.as_str() {
            "string" | "bytes" => "\"\"".to_string(),
            "bool" => "false".to_string(),
            t if SCALARS.contains(&t) => "0".to_string(),
            "map" => "{}".to_string(),
            t if outline.enums.iter().any(|e| e == t || t.ends_with(&format!(".{e}"))) => "0".to_string(),
            t if depth < 3 => json_template(outline, t, depth + 1),
            _ => "{}".to_string(),
        };
        let value = if *repeated { format!("[{value}]") } else { value };
        lines.push(format!("{indent}\"{}\": {value}", lower_camel(name)));
    }
    format!("{{\n{}\n{}}}", lines.join(",\n"), "  ".repeat(depth))
}

/// The JSON name of a field: snake_case → lowerCamelCase.
fn lower_camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for ch in name.chars() {
        if ch == '_' {
            upper = true;
        } else if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GREET: &str = r#"syntax = "proto3";
option csharp_namespace = "Demo.Grpc";
package greet;

import "google/protobuf/timestamp.proto";

// The greeting service.
service Greeter {
  rpc SayHello (HelloRequest) returns (HelloReply);
  rpc Chat (stream HelloRequest) returns (stream HelloReply) { option deprecated = true; }
}

message HelloRequest {
  string name = 1;
  repeated int32 lucky_numbers = 2 [packed = true];
  Mood mood = 3;
  Address home = 4;
  map<string, string> tags = 5;
  oneof contact {
    string email = 6;
    string phone = 7;
  }
  message Address { string street_name = 1; }
}

enum Mood {
  MOOD_UNSPECIFIED = 0;
  HAPPY = 1;
}

message HelloReply { string message = 1; google.protobuf.Timestamp at = 2; }
"#;

    #[test]
    fn outline_and_template() {
        let outline = outline(GREET);
        assert_eq!(outline.package.as_deref(), Some("greet"));
        assert_eq!(outline.services, ["Greeter"]);
        assert_eq!(outline.methods.iter().map(|(s, m, r, l)| (s.as_str(), m.as_str(), r.as_str(), *l)).collect::<Vec<_>>(), [("Greeter", "SayHello", "HelloRequest", 8), ("Greeter", "Chat", "HelloRequest", 9)]);
        let names: Vec<(&str, SymbolKind, &str)> = outline.symbols.iter().map(|s| (s.name.as_str(), s.kind, s.container.as_str())).collect();
        assert!(names.contains(&("SayHello", SymbolKind::Method, "Greeter")));
        assert!(names.contains(&("lucky_numbers", SymbolKind::Field, "HelloRequest")));
        assert!(names.contains(&("email", SymbolKind::Field, "HelloRequest.contact")));
        assert!(names.contains(&("street_name", SymbolKind::Field, "HelloRequest.Address")));
        assert!(names.contains(&("HAPPY", SymbolKind::EnumMember, "Mood")));
        assert!(!names.iter().any(|(n, ..)| *n == "deprecated" || *n == "packed"), "options are not declarations");
        assert!(!super::outline("syntax = \"proto2\";\nmessage M { optional int32 n = 1 [default = 5]; }").symbols.iter().any(|s| s.name == "default"));
        let hello = outline.symbols.iter().find(|s| s.name == "HelloRequest").unwrap();
        assert_eq!((hello.line, hello.column, hello.depth), (13, 9, 0));

        let template = json_template(&outline, "HelloRequest", 0);
        let json: serde_json::Value = serde_json::from_str(&template).unwrap_or_else(|e| panic!("{e}: {template}"));
        assert_eq!(json["name"], "");
        assert_eq!(json["luckyNumbers"], serde_json::json!([0]));
        assert_eq!(json["mood"], 0);
        assert_eq!(json["home"]["streetName"], "");
        assert_eq!(json["tags"], serde_json::json!({}));
        assert_eq!(json["email"], "");
    }

    #[test]
    fn colours() {
        let text = "message A { repeated string name = 1 [deprecated = true]; Mood m = 2; }\nenum Mood { RED = 0; } // done";
        let colour = |word: &str, nth: usize| {
            let at = text.match_indices(word).nth(nth).unwrap().0;
            tokens(text).into_iter().find(|(r, _)| r.start == at).map(|(_, t)| t)
        };
        assert_eq!(colour("message", 0), Some(Token::Keyword));
        assert_eq!(colour("A", 0), Some(Token::Type));
        assert_eq!(colour("string", 0), Some(Token::Type));
        assert_eq!(colour("name", 0), Some(Token::Property));
        assert_eq!(colour("deprecated", 0), Some(Token::Attribute));
        assert_eq!(colour("true", 0), Some(Token::Constant));
        assert_eq!(colour("Mood", 0), Some(Token::Type));
        assert_eq!(colour("RED", 0), Some(Token::Constant));
        assert_eq!(colour("1", 0), Some(Token::Number));
        assert_eq!(colour("// done", 0), Some(Token::Comment));
    }
}
