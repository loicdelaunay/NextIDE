//! Language Server Protocol client (JSON-RPC over stdio) for the C# language server.
//!
//! The client never blocks the UI: requests return an id, and everything the server says
//! comes back as [`LspEvent`]s on a channel that the UI drains once per frame.

use super::build::Severity;
use super::process::hide_console;
use super::{Res, err};
use crossbeam_channel::{Receiver, unbounded};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

// ----------------------------------------------------------------------- URIs

pub fn path_to_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        uri.push('/'); // Windows drive paths: file:///C:/…
    }
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => uri.push(byte as char),
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'%' && index + 2 < raw.len() && rest.is_char_boundary(index + 1) && rest.is_char_boundary(index + 3) {
            if let Ok(value) = u8::from_str_radix(&rest[index + 1..index + 3], 16) {
                bytes.push(value);
                index += 3;
                continue;
            }
        }
        bytes.push(raw[index]);
        index += 1;
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // "/C:/dir" → "C:/dir"
    let drive = text.as_bytes();
    if drive.len() >= 3 && drive[0] == b'/' && drive[1].is_ascii_alphabetic() && drive[2] == b':' {
        text.remove(0);
        // Servers often send a lower-case drive letter; Windows itself reports it upper-case.
        let letter = text[..1].to_ascii_uppercase();
        text.replace_range(..1, &letter);
    }
    if cfg!(windows) {
        text = text.replace('/', "\\");
    }
    Some(PathBuf::from(text))
}

// ---------------------------------------------------------------------- models

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LspPosition {
    pub line: usize,
    /// UTF-16 code units, as the protocol counts.
    pub character: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

fn parse_position(value: &Value) -> LspPosition {
    LspPosition {
        line: value.get("line").and_then(Value::as_u64).unwrap_or(0) as usize,
        character: value.get("character").and_then(Value::as_u64).unwrap_or(0) as usize,
    }
}

fn parse_range(value: &Value) -> Option<LspRange> {
    Some(LspRange { start: parse_position(value.get("start")?), end: parse_position(value.get("end")?) })
}

#[derive(Debug, Clone, PartialEq)]
pub struct LspDiagnostic {
    pub range: LspRange,
    pub severity: Severity,
    pub code: String,
    pub message: String,
}

impl LspDiagnostic {
    /// Back to the protocol's shape (the context of a code action request).
    pub fn to_json(&self) -> Value {
        let severity = match self.severity {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Info => 3,
            _ => 4,
        };
        let mut value = json!({
            "range": { "start": { "line": self.range.start.line, "character": self.range.start.character }, "end": { "line": self.range.end.line, "character": self.range.end.character } },
            "severity": severity,
            "message": self.message,
        });
        if !self.code.is_empty() {
            value["code"] = json!(self.code);
        }
        value
    }
}

/// A fix or refactoring offered by the server for a place in the code.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeAction {
    pub title: String,
    /// "quickfix", "refactor.extract"… (empty when the server does not say).
    pub kind: String,
    /// The server's favourite fix for the problem.
    pub preferred: bool,
    /// Fixes one of the diagnostics sent with the request.
    pub fixes_problem: bool,
    /// The item as received: its `edit`, `command`, or `data` to resolve it.
    pub raw: Value,
}

impl CodeAction {
    pub fn is_fix(&self) -> bool {
        self.kind.starts_with("quickfix") || self.fixes_problem
    }
}

/// The actions of a `textDocument/codeAction` answer, fixes first (the preferred ones on
/// top), then the refactorings, in the server's order otherwise. Disabled ones are left out;
/// Roslyn's nested actions (a fix offered for several scopes) are flattened.
pub fn parse_code_actions(result: &Value) -> Vec<CodeAction> {
    fn collect(item: &Value, out: &mut Vec<CodeAction>) {
        if item.get("disabled").is_some() {
            return;
        }
        let title = item.get("title").and_then(Value::as_str).unwrap_or("").to_string();
        if title.is_empty() {
            return;
        }
        // Roslyn: a parent whose children are the real actions (fix in document / project…).
        if let Some(children) = item.pointer("/data/NestedCodeActions").and_then(Value::as_array).filter(|c| !c.is_empty()) {
            for child in children.iter().take(1) {
                let mut child = child.clone();
                if child.get("kind").is_none() {
                    if let Some(kind) = item.get("kind") {
                        child["kind"] = kind.clone();
                    }
                }
                if child.get("diagnostics").is_none() {
                    if let Some(diagnostics) = item.get("diagnostics") {
                        child["diagnostics"] = diagnostics.clone();
                    }
                }
                if let Some(child_title) = child.get("title").and_then(Value::as_str) {
                    if !title.contains(child_title) {
                        child["title"] = json!(format!("{title} — {child_title}"));
                    }
                }
                collect(&child, out);
            }
            return;
        }
        out.push(CodeAction {
            title,
            kind: item.get("kind").and_then(Value::as_str).unwrap_or("").to_string(),
            preferred: item.get("isPreferred").and_then(Value::as_bool).unwrap_or(false),
            fixes_problem: item.get("diagnostics").and_then(Value::as_array).is_some_and(|d| !d.is_empty()),
            raw: item.clone(),
        });
    }
    let mut actions = Vec::new();
    for item in result.as_array().into_iter().flatten() {
        collect(item, &mut actions);
    }
    // Stable sort: fixes first, the preferred fix first among them.
    actions.sort_by_key(|a| (!a.is_fix(), !a.preferred));
    actions
}

/// The full reports of a `workspace/diagnostic` answer, by file.
pub fn parse_workspace_diagnostics(report: &Value) -> Vec<(PathBuf, Vec<LspDiagnostic>)> {
    report
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("kind").and_then(Value::as_str) != Some("unchanged"))
        .filter_map(|item| Some((uri_to_path(item.get("uri")?.as_str()?)?, parse_diagnostics(item.get("items").unwrap_or(&Value::Null)))))
        .collect()
}

pub fn parse_diagnostics(items: &Value) -> Vec<LspDiagnostic> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            Some(LspDiagnostic {
                range: parse_range(item.get("range")?)?,
                severity: match item.get("severity").and_then(Value::as_u64).unwrap_or(1) {
                    1 => Severity::Error,
                    2 => Severity::Warning,
                    3 => Severity::Info,
                    _ => Severity::Hint,
                },
                code: match item.get("code") {
                    Some(Value::String(code)) => code.clone(),
                    Some(Value::Number(code)) => code.to_string(),
                    _ => String::new(),
                },
                message: item.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionItem {
    pub label: String,
    /// LSP CompletionItemKind (2 = method, 7 = class, 10 = property, 14 = keyword…).
    pub kind: u8,
    pub detail: String,
    pub sort_text: String,
    pub filter_text: String,
    pub insert_text: String,
    /// Range the insert text replaces; when absent the identifier before the caret.
    pub range: Option<LspRange>,
    pub preselect: bool,
    /// The raw item, sent back for `completionItem/resolve`.
    pub raw: Value,
}

pub fn completion_kind_label(kind: u8) -> &'static str {
    match kind {
        2 | 3 => "method",
        4 => "constructor",
        5 => "field",
        6 => "variable",
        7 => "class",
        8 => "interface",
        9 => "namespace",
        10 => "property",
        13 => "enum",
        14 => "keyword",
        15 => "snippet",
        20 => "enum member",
        21 => "constant",
        22 => "struct",
        23 => "event",
        25 => "type parameter",
        _ => "",
    }
}

pub fn parse_completion(result: &Value) -> Vec<CompletionItem> {
    let (items, defaults) = match result {
        Value::Array(items) => (items.as_slice(), None),
        Value::Object(map) => (map.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]), map.get("itemDefaults")),
        _ => (&[][..], None),
    };
    let default_range = defaults.and_then(|d| d.get("editRange")).and_then(|r| parse_range(r).or_else(|| parse_range(r.get("replace")?)));
    let default_data = defaults.and_then(|d| d.get("data"));

    items
        .iter()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?.to_string();
            let text = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_string);
            let edit = item.get("textEdit");
            let insert_text = edit
                .and_then(|e| e.get("newText"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| text("textEditText"))
                .or_else(|| text("insertText"))
                .unwrap_or_else(|| label.clone());
            let range = edit.and_then(|e| e.get("range").and_then(parse_range).or_else(|| e.get("replace").and_then(parse_range))).or(default_range);
            let mut raw = item.clone();
            if raw.get("data").is_none() {
                if let (Some(data), Some(object)) = (default_data, raw.as_object_mut()) {
                    object.insert("data".into(), data.clone());
                }
            }
            Some(CompletionItem {
                kind: item.get("kind").and_then(Value::as_u64).unwrap_or(0) as u8,
                detail: text("detail")
                    .or_else(|| item.get("labelDetails").and_then(|d| d.get("description")).and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default(),
                sort_text: text("sortText").unwrap_or_else(|| label.clone()),
                filter_text: text("filterText").unwrap_or_else(|| label.clone()),
                insert_text,
                range,
                preselect: item.get("preselect").and_then(Value::as_bool).unwrap_or(false),
                raw,
                label,
            })
        })
        .collect()
}

/// What `completionItem/resolve` says about an item: its signature (the first line of code
/// of its documentation, or its detail), its documentation as plain text, and the edits to
/// make elsewhere (a `using` to add).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedCompletion {
    pub signature: String,
    pub documentation: String,
    pub additional_edits: Vec<TextEdit>,
    /// How many overloads the item has, this one included ("(+ 2 overloads)" → 3).
    pub overloads: usize,
}

pub fn parse_resolved_completion(item: &Value) -> ResolvedCompletion {
    let markdown = match item.get("documentation") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(map)) => map.get("value").and_then(Value::as_str).unwrap_or("").to_string(),
        _ => String::new(),
    };
    // The first code block holds the signature; the rest is the documentation.
    let mut signature = String::new();
    let mut prose = Vec::new();
    let mut in_code = false;
    let mut code_seen = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            if in_code {
                code_seen = true;
            }
            in_code = !in_code;
            continue;
        }
        if in_code && !code_seen {
            if signature.is_empty() && !line.trim().is_empty() {
                signature = line.trim().to_string();
            }
        } else {
            prose.push(line);
        }
    }
    let detail = item.get("detail").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if signature.is_empty() {
        signature = detail;
    }
    // "(+ 2 overloads)" (or "(+ 2 surcharges)", as the server's language says it): counted,
    // and left out of the text (the list of overloads is browsed instead).
    let mut overloads = 1;
    let documentation: Vec<String> = strip_markdown(&prose.join("\n"))
        .lines()
        .filter(|line| {
            // Non-breaking spaces count as spaces.
            let normalized: String = line.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
            let trimmed = normalized.trim();
            if let Some(rest) = trimmed.strip_prefix("(+") {
                let count: String = rest.trim_start().chars().take_while(char::is_ascii_digit).collect();
                if let (Ok(count), true) = (count.parse::<usize>(), trimmed.ends_with(')')) {
                    overloads = count + 1;
                    return false;
                }
            }
            true
        })
        .map(str::to_string)
        .collect();
    ResolvedCompletion {
        signature,
        documentation: documentation.join("\n").trim().to_string(),
        additional_edits: parse_text_edits(item.get("additionalTextEdits").unwrap_or(&Value::Null)),
        overloads,
    }
}

/// Hover text with Markdown reduced to plain text (code fences removed).
/// The Markdown of a hover answer (MarkupContent, MarkedString or a list of them).
pub fn hover_markdown(result: &Value) -> Option<String> {
    fn text_of(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Object(map) => {
                let text = map.get("value").and_then(Value::as_str).unwrap_or("");
                match map.get("language").and_then(Value::as_str) {
                    // MarkedString { language, value } is code.
                    Some(language) if !text.trim().is_empty() => format!("```{language}\n{text}\n```"),
                    _ => text.to_string(),
                }
            }
            Value::Array(items) => items.iter().map(text_of).filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join("\n\n"),
            _ => String::new(),
        }
    }
    let text = text_of(result.get("contents")?);
    (!text.trim().is_empty()).then_some(text)
}

pub fn parse_hover(result: &Value) -> Option<String> {
    fn text_of(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Object(map) => map.get("value").and_then(Value::as_str).unwrap_or("").to_string(),
            Value::Array(items) => items.iter().map(text_of).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n"),
            _ => String::new(),
        }
    }
    let text = text_of(result.get("contents")?);
    let cleaned = strip_markdown(&text);
    (!cleaned.trim().is_empty()).then_some(cleaned)
}

/// `\(+ 12 overloads\)`, `8\-bit` → `(+ 12 overloads)`, `8-bit`: a backslash before ASCII
/// punctuation only escapes it.
fn unescape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek().is_some_and(|n| n.is_ascii_punctuation()) {
            out.push(chars.next().unwrap_or('\\'));
        } else {
            out.push(c);
        }
    }
    out
}

/// Markdown images left out (`![Baseline icon](data:…)`), links reduced to their text
/// (`[MDN Reference](https://…)` → `MDN Reference`).
fn strip_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let image = open > 0 && rest[..open].ends_with('!');
        let Some(close) = rest[open..].find("](").map(|c| open + c) else { break };
        let Some(end) = rest[close + 2..].find(')').map(|e| close + 2 + e) else { break };
        out.push_str(&rest[..if image { open - 1 } else { open }]);
        if !image {
            out.push_str(&rest[open + 1..close]);
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

pub fn strip_markdown(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim_start().starts_with("```") {
            continue;
        }
        let mut cleaned = unescape_markdown(&strip_links(&trimmed.replace("&nbsp;", " ")));
        for marker in ["**", "__"] {
            cleaned = cleaned.replace(marker, "");
        }
        lines.push(cleaned);
    }
    // Collapse runs of blank lines.
    let mut result = String::new();
    let mut blank = false;
    for line in lines {
        if line.trim().is_empty() {
            blank = !result.is_empty();
            continue;
        }
        if blank {
            result.push('\n');
        }
        blank = false;
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&line);
    }
    result
}

#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    pub path: PathBuf,
    pub range: LspRange,
}

/// Accepts `Location`, `Location[]` and `LocationLink[]`.
pub fn parse_locations(result: &Value) -> Vec<Location> {
    let one = |value: &Value| -> Option<Location> {
        let uri = value.get("uri").or(value.get("targetUri"))?.as_str()?;
        let range = value.get("range").or(value.get("targetSelectionRange")).and_then(parse_range)?;
        Some(Location { path: uri_to_path(uri)?, range })
    };
    match result {
        Value::Array(items) => items.iter().filter_map(one).collect(),
        Value::Object(_) => one(result).into_iter().collect(),
        _ => vec![],
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextEdit {
    pub range: LspRange,
    pub new_text: String,
}

/// A piece of text the server shows inside the code (a type, a parameter name).
#[derive(Debug, Clone, PartialEq)]
pub struct InlayHint {
    pub position: LspPosition,
    pub label: String,
    /// 1 type, 2 parameter (0 when not said).
    pub kind: u8,
    pub padding_left: bool,
    pub padding_right: bool,
}

pub fn parse_inlay_hints(result: &Value) -> Vec<InlayHint> {
    result
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|hint| {
            let label = match hint.get("label")? {
                Value::String(text) => text.clone(),
                Value::Array(parts) => parts.iter().filter_map(|p| p.get("value").and_then(Value::as_str)).collect(),
                _ => return None,
            };
            let label = label.trim().to_string();
            if label.is_empty() {
                return None;
            }
            Some(InlayHint {
                position: parse_position(hint.get("position")?),
                label,
                kind: hint.get("kind").and_then(Value::as_u64).unwrap_or(0) as u8,
                padding_left: hint.get("paddingLeft").and_then(Value::as_bool).unwrap_or(false),
                padding_right: hint.get("paddingRight").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

/// One line of an edit preview: ' ' context, '-' removed, '+' added; with its 1-based number
/// in the old text (removed and context) or the new one (added).
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewLine {
    pub kind: char,
    pub number: usize,
    pub text: String,
}

/// The lines that change between `old` and `new` (one changed block: common lines at both
/// ends are cut), with `context` lines around, at most `max` lines.
pub fn preview_lines(old: &str, new: &str, context: usize, max: usize) -> Vec<PreviewLine> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    if prefix == a.len() && prefix == b.len() {
        return vec![];
    }
    let mut lines = Vec::new();
    for i in prefix.saturating_sub(context)..prefix {
        lines.push(PreviewLine { kind: ' ', number: i + 1, text: a[i].to_string() });
    }
    for (i, text) in a.iter().enumerate().take(a.len() - suffix).skip(prefix) {
        lines.push(PreviewLine { kind: '-', number: i + 1, text: text.to_string() });
    }
    for (i, text) in b.iter().enumerate().take(b.len() - suffix).skip(prefix) {
        lines.push(PreviewLine { kind: '+', number: i + 1, text: text.to_string() });
    }
    let after = a.len() - suffix;
    for (i, text) in a.iter().enumerate().skip(after).take(context) {
        lines.push(PreviewLine { kind: ' ', number: i + 1, text: text.to_string() });
    }
    if lines.len() > max {
        lines.truncate(max);
        lines.push(PreviewLine { kind: '…', number: 0, text: String::new() });
    }
    lines
}

pub fn parse_text_edits(result: &Value) -> Vec<TextEdit> {
    result
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|edit| Some(TextEdit { range: parse_range(edit.get("range")?)?, new_text: edit.get("newText")?.as_str()?.to_string() }))
        .collect()
}

/// Flattens a `WorkspaceEdit` (both `changes` and `documentChanges` shapes).
pub fn parse_workspace_edit(result: &Value) -> Vec<(PathBuf, Vec<TextEdit>)> {
    let mut files: Vec<(PathBuf, Vec<TextEdit>)> = Vec::new();
    if let Some(changes) = result.get("changes").and_then(Value::as_object) {
        for (uri, edits) in changes {
            if let Some(path) = uri_to_path(uri) {
                files.push((path, parse_text_edits(edits)));
            }
        }
    }
    for change in result.get("documentChanges").and_then(Value::as_array).into_iter().flatten() {
        let Some(uri) = change.get("textDocument").and_then(|d| d.get("uri")).and_then(Value::as_str) else { continue };
        if let (Some(path), Some(edits)) = (uri_to_path(uri), change.get("edits")) {
            files.push((path, parse_text_edits(edits)));
        }
    }
    files
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SignatureHelp {
    pub signatures: Vec<Signature>,
    pub active_signature: usize,
    pub active_parameter: usize,
    /// The overload chosen by the user (Up / Down, the arrows), kept when the server answers
    /// again for the same call.
    pub chosen: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Signature {
    pub label: String,
    pub documentation: String,
    /// Char ranges of each parameter inside `label`.
    pub parameters: Vec<(usize, usize)>,
}

pub fn parse_signature_help(result: &Value) -> Option<SignatureHelp> {
    let doc = |value: Option<&Value>| match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(map)) => strip_markdown(map.get("value").and_then(Value::as_str).unwrap_or("")),
        _ => String::new(),
    };
    let signatures: Vec<Signature> = result
        .get("signatures")?
        .as_array()?
        .iter()
        .filter_map(|signature| {
            let label = signature.get("label")?.as_str()?.to_string();
            let parameters = signature
                .get("parameters")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|parameter| match parameter.get("label")? {
                    Value::Array(offsets) => {
                        // UTF-16 offsets; identical to char offsets for the BMP text signatures consist of.
                        Some((offsets.first()?.as_u64()? as usize, offsets.get(1)?.as_u64()? as usize))
                    }
                    Value::String(text) => {
                        let start = label.find(text.as_str())?;
                        let start_chars = label[..start].chars().count();
                        Some((start_chars, start_chars + text.chars().count()))
                    }
                    _ => None,
                })
                .collect();
            Some(Signature { label, documentation: doc(signature.get("documentation")), parameters })
        })
        .collect();
    if signatures.is_empty() {
        return None;
    }
    let active_signature = result.get("activeSignature").and_then(Value::as_u64).unwrap_or(0) as usize;
    let active_parameter = result
        .get("activeParameter")
        .and_then(Value::as_u64)
        .or_else(|| result.get("signatures")?.get(active_signature)?.get("activeParameter")?.as_u64())
        .unwrap_or(0) as usize;
    Some(SignatureHelp { active_signature: active_signature.min(signatures.len() - 1), active_parameter, signatures, chosen: None })
}

// ---------------------------------------------------------------------- client

#[derive(Debug, Clone)]
pub enum LspEvent {
    /// The server answered `initialize` and the solution was handed over.
    Initialized,
    /// Projects are loaded: semantic features are fully available.
    ProjectsLoaded,
    Response { id: i64, result: Result<Value, String> },
    /// Diagnostics of one document from one source (pull identifier or "push").
    Diagnostics { path: PathBuf, source: String, items: Vec<LspDiagnostic> },
    /// The server asks for diagnostics to be pulled again (project loaded, config changed).
    RefreshDiagnostics,
    Status(String),
    Log(String),
    Exited,
    /// The server asks the client to apply a `WorkspaceEdit` (after a command).
    ApplyEdit(Value),
    /// The server's inlay hints changed (options, projects loaded): ask for them again.
    RefreshInlayHints,
    /// Diagnostics of every file of the workspace from one source (`workspace/diagnostic`).
    WorkspaceDiagnostics { source: String, files: Vec<(PathBuf, Vec<LspDiagnostic>)> },
}

struct Shared {
    stdin: Mutex<ChildStdin>,
    /// Messages queued until the server answered `initialize`.
    outbox: Mutex<Option<Vec<Value>>>,
    diagnostic_sources: Mutex<Vec<String>>,
    pulls: Mutex<HashMap<i64, (PathBuf, String)>>,
    /// Sources that report on every file of the workspace, and their requests in flight.
    workspace_sources: Mutex<Vec<String>>,
    workspace_pulls: Mutex<HashMap<i64, String>>,
    next_id: AtomicI64,
    /// Settings by section (`python`, `json`…): answers `workspace/configuration`, and is sent
    /// with `workspace/didChangeConfiguration` once initialized.
    settings: Mutex<Value>,
    /// What the server said it can do, in its answer to `initialize`.
    capabilities: Mutex<Value>,
    /// How the server numbers its semantic tokens, once it said it gives them.
    semantic: Mutex<Option<super::semantic::Legend>>,
}

impl Shared {
    fn write(&self, message: &Value) {
        let body = message.to_string();
        let mut stdin = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        let _ = write!(stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = stdin.flush();
    }

    fn send(&self, message: Value) {
        let mut outbox = self.outbox.lock().unwrap_or_else(|p| p.into_inner());
        match outbox.as_mut() {
            Some(queue) => queue.push(message),
            None => {
                drop(outbox);
                self.write(&message);
            }
        }
    }
}

pub struct LspClient {
    shared: Arc<Shared>,
    child: Mutex<Child>,
    pub events: Receiver<LspEvent>,
    versions: Mutex<HashMap<PathBuf, i64>>,
}

pub struct LspLaunch<'a> {
    pub program: &'a Path,
    pub args: &'a [String],
    pub env: &'a HashMap<String, String>,
    pub root: &'a Path,
    /// Workspace folders announced to the server (the root when empty).
    pub folders: &'a [PathBuf],
    pub workspace: Workspace<'a>,
    /// Server-specific `initializationOptions` (null when none).
    pub init_options: &'a Value,
    /// Settings by section, for servers that ask for them (null when none).
    pub settings: &'a Value,
}

/// What the server is told to load once initialized.
pub enum Workspace<'a> {
    /// Roslyn: a .sln/.slnx file (`solution/open`).
    Solution(&'a Path),
    /// Roslyn: individual projects (`project/open`).
    Projects(&'a [PathBuf]),
    /// Standard servers discover the projects in the workspace folders themselves.
    Folders,
}

impl LspClient {
    /// Starts the server and begins the handshake. `wake` is called (from a background
    /// thread) whenever new events are available.
    pub fn start(launch: LspLaunch, wake: impl Fn() + Send + Sync + 'static) -> Res<Self> {
        let mut command = Command::new(launch.program);
        command.args(launch.args).envs(launch.env).current_dir(launch.root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hide_console(&mut command);
        let mut child = command.spawn().map_err(|e| format!("Could not start the language server: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stderr = child.stderr.take().ok_or("no stderr")?;

        let (sender, events) = unbounded::<LspEvent>();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let shared = Arc::new(Shared {
            stdin: Mutex::new(stdin),
            outbox: Mutex::new(Some(Vec::new())),
            diagnostic_sources: Mutex::new(Vec::new()),
            pulls: Mutex::new(HashMap::new()),
            workspace_sources: Mutex::new(Vec::new()),
            workspace_pulls: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(2),
            settings: Mutex::new(launch.settings.clone()),
            capabilities: Mutex::new(Value::Null),
            semantic: Mutex::new(None),
        });

        // Handshake: `initialize` is id 1; everything else waits in the outbox.
        let root_uri = path_to_uri(launch.root);
        let folder_name = |p: &Path| p.file_name().and_then(|n| n.to_str()).unwrap_or("workspace").to_string();
        let folders: Vec<Value> = if launch.folders.is_empty() {
            vec![json!({ "uri": root_uri, "name": folder_name(launch.root) })]
        } else {
            launch.folders.iter().map(|f| json!({ "uri": path_to_uri(f), "name": folder_name(f) })).collect()
        };
        shared.write(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "clientInfo": { "name": "NextIDE", "version": env!("CARGO_PKG_VERSION") },
                "rootUri": root_uri,
                "workspaceFolders": folders,
                "initializationOptions": launch.init_options,
                "capabilities": {
                    "workspace": {
                        "configuration": true,
                        "workspaceFolders": true,
                        "applyEdit": true,
                        "workspaceEdit": { "documentChanges": true },
                        "diagnostics": { "refreshSupport": true },
                        "inlayHint": { "refreshSupport": true },
                    },
                    "textDocument": {
                        "synchronization": { "didSave": true, "dynamicRegistration": false },
                        "completion": {
                            "contextSupport": true,
                            "completionItem": {
                                "snippetSupport": false,
                                "documentationFormat": ["plaintext", "markdown"],
                                "labelDetailsSupport": true,
                                "resolveSupport": { "properties": ["documentation", "detail", "additionalTextEdits", "textEdit"] },
                            },
                            "completionList": { "itemDefaults": ["editRange", "commitCharacters", "data"] },
                        },
                        "hover": { "contentFormat": ["markdown", "plaintext"] },
                        "signatureHelp": { "signatureInformation": { "documentationFormat": ["plaintext", "markdown"], "parameterInformation": { "labelOffsetSupport": true }, "activeParameterSupport": true } },
                        "definition": { "linkSupport": false },
                        "references": {},
                        "documentHighlight": {},
                        "semanticTokens": {
                            "dynamicRegistration": false,
                            "requests": { "range": true, "full": { "delta": false } },
                            "tokenTypes": super::semantic::CLIENT_TYPES,
                            "tokenModifiers": super::semantic::CLIENT_MODIFIERS,
                            "formats": ["relative"],
                            "overlappingTokenSupport": false,
                            "multilineTokenSupport": false,
                            "augmentsSyntaxTokens": true,
                        },
                        "rename": { "prepareSupport": false },
                        "formatting": {},
                        "inlayHint": { "dynamicRegistration": false },
                        "typeHierarchy": { "dynamicRegistration": false },
                        "callHierarchy": { "dynamicRegistration": false },
                        "codeAction": {
                            "codeActionLiteralSupport": { "codeActionKind": { "valueSet": ["", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.move", "refactor.rewrite", "source", "source.organizeImports", "source.fixAll"] } },
                            "isPreferredSupport": true,
                            "disabledSupport": true,
                            "dataSupport": true,
                            "resolveSupport": { "properties": ["edit"] },
                        },
                        "diagnostic": { "dynamicRegistration": true, "relatedDocumentSupport": false },
                        "publishDiagnostics": { "relatedInformation": false },
                    },
                    "window": { "workDoneProgress": true },
                },
            },
        }));

        let open_message = match launch.workspace {
            Workspace::Solution(solution) => json!({ "jsonrpc": "2.0", "method": "solution/open", "params": { "solution": path_to_uri(solution) } }),
            Workspace::Projects(projects) => json!({ "jsonrpc": "2.0", "method": "project/open", "params": { "projects": projects.iter().map(|p| path_to_uri(p)).collect::<Vec<_>>() } }),
            Workspace::Folders => Value::Null,
        };

        // stderr → log
        {
            let sender = sender.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let _ = sender.send(LspEvent::Log(line));
                }
            });
        }

        // stdout → events
        {
            let shared = shared.clone();
            let wake = wake.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                while let Some(message) = read_message(&mut reader) {
                    for event in dispatch(&shared, &message, &open_message) {
                        let _ = sender.send(event);
                    }
                    wake();
                }
                let _ = sender.send(LspEvent::Exited);
                wake();
            });
        }

        Ok(Self { shared, child: Mutex::new(child), events, versions: Mutex::new(HashMap::new()) })
    }

    pub fn request(&self, method: &str, params: Value) -> i64 {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        self.shared.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// The legend of the server's semantic tokens, when it gives them.
    pub fn semantic_legend(&self) -> Option<super::semantic::Legend> {
        self.shared.semantic.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.shared.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    // ------------------------------------------------------- document lifecycle

    pub fn is_open(&self, path: &Path) -> bool {
        self.versions.lock().unwrap_or_else(|p| p.into_inner()).contains_key(path)
    }

    /// Opens the document, or pushes its new full text when it is already open.
    pub fn sync(&self, path: &Path, text: &str) {
        let uri = path_to_uri(path);
        let mut versions = self.versions.lock().unwrap_or_else(|p| p.into_inner());
        match versions.get_mut(path) {
            None => {
                versions.insert(path.to_path_buf(), 1);
                self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": super::toolchain::language_id(path), "version": 1, "text": text } }));
            }
            Some(version) => {
                *version += 1;
                self.notify("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": *version }, "contentChanges": [{ "text": text }] }));
            }
        }
    }

    pub fn did_save(&self, path: &Path) {
        if self.is_open(path) {
            self.notify("textDocument/didSave", json!({ "textDocument": { "uri": path_to_uri(path) } }));
        }
    }

    pub fn close(&self, path: &Path) {
        if self.versions.lock().unwrap_or_else(|p| p.into_inner()).remove(path).is_some() {
            self.notify("textDocument/didClose", json!({ "textDocument": { "uri": path_to_uri(path) } }));
        }
    }

    /// Tells the server that files changed on disk outside of open editors.
    pub fn files_changed(&self, paths: &[PathBuf]) {
        let changes: Vec<Value> = paths.iter().map(|p| json!({ "uri": path_to_uri(p), "type": if p.exists() { 2 } else { 3 } })).collect();
        self.notify("workspace/didChangeWatchedFiles", json!({ "changes": changes }));
    }

    /// Asks the sources that cover the whole workspace for their diagnostics (one request at
    /// a time per source). False when the server has no such source.
    pub fn pull_workspace_diagnostics(&self) -> bool {
        let sources = self.shared.workspace_sources.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut in_flight = self.shared.workspace_pulls.lock().unwrap_or_else(|p| p.into_inner());
        for source in &sources {
            if in_flight.values().any(|s| s == source) {
                continue;
            }
            let mut params = json!({ "previousResultIds": [] });
            if !source.is_empty() {
                params["identifier"] = json!(source);
            }
            let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
            in_flight.insert(id, source.clone());
            self.shared.send(json!({ "jsonrpc": "2.0", "id": id, "method": "workspace/diagnostic", "params": params }));
        }
        !sources.is_empty()
    }

    /// Asks every diagnostic source the server registered for fresh diagnostics.
    pub fn pull_diagnostics(&self, path: &Path) {
        let sources = self.shared.diagnostic_sources.lock().unwrap_or_else(|p| p.into_inner()).clone();
        for source in sources {
            let mut params = json!({ "textDocument": { "uri": path_to_uri(path) } });
            if !source.is_empty() {
                params["identifier"] = json!(source);
            }
            let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
            self.shared.pulls.lock().unwrap_or_else(|p| p.into_inner()).insert(id, (path.to_path_buf(), source));
            self.shared.send(json!({ "jsonrpc": "2.0", "id": id, "method": "textDocument/diagnostic", "params": params }));
        }
    }

    // ------------------------------------------------------------ feature calls

    fn position_params(path: &Path, position: LspPosition) -> Value {
        json!({ "textDocument": { "uri": path_to_uri(path) }, "position": { "line": position.line, "character": position.character } })
    }

    pub fn completion(&self, path: &Path, position: LspPosition, trigger: Option<char>) -> i64 {
        let mut params = Self::position_params(path, position);
        params["context"] = match trigger {
            Some(c) => json!({ "triggerKind": 2, "triggerCharacter": c.to_string() }),
            None => json!({ "triggerKind": 1 }),
        };
        self.request("textDocument/completion", params)
    }

    pub fn resolve_completion(&self, item: &Value) -> i64 {
        self.request("completionItem/resolve", item.clone())
    }

    pub fn hover(&self, path: &Path, position: LspPosition) -> i64 {
        self.request("textDocument/hover", Self::position_params(path, position))
    }

    pub fn signature_help(&self, path: &Path, position: LspPosition) -> i64 {
        self.request("textDocument/signatureHelp", Self::position_params(path, position))
    }

    pub fn definition(&self, path: &Path, position: LspPosition) -> i64 {
        self.request("textDocument/definition", Self::position_params(path, position))
    }

    /// Where the type of what is at `position` is declared (a variable's, a parameter's…).
    pub fn type_definition(&self, path: &Path, position: LspPosition) -> i64 {
        self.request("textDocument/typeDefinition", Self::position_params(path, position))
    }

    pub fn references(&self, path: &Path, position: LspPosition) -> i64 {
        let mut params = Self::position_params(path, position);
        params["context"] = json!({ "includeDeclaration": true });
        self.request("textDocument/references", params)
    }

    pub fn rename(&self, path: &Path, position: LspPosition, new_name: &str) -> i64 {
        let mut params = Self::position_params(path, position);
        params["newName"] = json!(new_name);
        self.request("textDocument/rename", params)
    }

    /// Fixes and refactorings for `range`, with the problems found there.
    pub fn code_actions(&self, path: &Path, range: LspRange, diagnostics: &[LspDiagnostic]) -> i64 {
        let params = json!({
            "textDocument": { "uri": path_to_uri(path) },
            "range": { "start": { "line": range.start.line, "character": range.start.character }, "end": { "line": range.end.line, "character": range.end.character } },
            "context": { "diagnostics": diagnostics.iter().map(LspDiagnostic::to_json).collect::<Vec<_>>(), "triggerKind": 1 },
        });
        self.request("textDocument/codeAction", params)
    }

    pub fn resolve_code_action(&self, action: &Value) -> i64 {
        self.request("codeAction/resolve", action.clone())
    }

    pub fn execute_command(&self, command: &Value) -> i64 {
        let params = json!({ "command": command.get("command").cloned().unwrap_or(Value::Null), "arguments": command.get("arguments").cloned().unwrap_or(json!([])) });
        self.request("workspace/executeCommand", params)
    }

    /// Formats the document with the indentation of its `.editorconfig`.
    /// Inlay hints (types, parameter names) of the whole document.
    /// `end` is the end of the document (line, UTF-16 column): a position past it is refused.
    pub fn inlay_hints(&self, path: &Path, end: (usize, usize)) -> i64 {
        self.request("textDocument/inlayHint", json!({ "textDocument": { "uri": path_to_uri(path) }, "range": { "start": { "line": 0, "character": 0 }, "end": { "line": end.0, "character": end.1 } } }))
    }

    /// The server's capabilities (`typeHierarchyProvider`, `callHierarchyProvider`…), null until
    /// it answered `initialize`.
    pub fn capabilities(&self) -> Value {
        self.shared.capabilities.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// New settings (an option changed): kept for the server's next questions and announced.
    pub fn change_settings(&self, settings: Value) {
        *self.shared.settings.lock().unwrap_or_else(|p| p.into_inner()) = settings.clone();
        self.notify("workspace/didChangeConfiguration", json!({ "settings": settings }));
    }

    pub fn formatting(&self, path: &Path, tab_size: usize, insert_spaces: bool, trim: bool, final_newline: bool) -> i64 {
        let options = json!({ "tabSize": tab_size, "insertSpaces": insert_spaces, "trimTrailingWhitespace": trim, "insertFinalNewline": final_newline });
        self.request("textDocument/formatting", json!({ "textDocument": { "uri": path_to_uri(path) }, "options": options }))
    }

    pub fn shutdown(&self) {
        let _ = self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        std::thread::sleep(std::time::Duration::from_millis(150));
        if matches!(child.try_wait(), Ok(None)) {
            super::process::kill_tree(child.id());
            let _ = child.kill();
        }
        let _ = child.wait();
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn read_message(reader: &mut impl BufRead) -> Option<Value> {
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let header = header.trim_end();
        if header.is_empty() {
            if length > 0 {
                break;
            }
            continue;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).map_err(err).ok()?;
    serde_json::from_slice(&body).ok().or(Some(Value::Null))
}

/// The value of a dotted section (`python.analysis`) of the settings; null when absent, and
/// the whole settings for an empty section.
fn setting_section(settings: &Value, section: &str) -> Value {
    if section.is_empty() {
        return settings.clone();
    }
    section.split('.').try_fold(settings, |value, key| value.get(key)).cloned().unwrap_or(Value::Null)
}

/// Handles one message from the server; returns the events it produces for the UI.
fn dispatch(shared: &Shared, message: &Value, open_message: &Value) -> Vec<LspEvent> {
    let id = message.get("id");
    let method = message.get("method").and_then(Value::as_str);
    let params = message.get("params").unwrap_or(&Value::Null);

    match (id, method) {
        // Server → client request: always answer, the server blocks on some of them.
        (Some(id), Some(method)) => {
            let mut events = Vec::new();
            let result = match method {
                "client/registerCapability" => {
                    let mut sources = shared.diagnostic_sources.lock().unwrap_or_else(|p| p.into_inner());
                    for registration in params.get("registrations").and_then(Value::as_array).into_iter().flatten() {
                        if registration.get("method").and_then(Value::as_str) == Some("textDocument/semanticTokens") {
                            if let Some(legend) = registration.get("registerOptions").and_then(super::semantic::Legend::from_provider) {
                                *shared.semantic.lock().unwrap_or_else(|p| p.into_inner()) = Some(legend);
                            }
                        }
                        if registration.get("method").and_then(Value::as_str) == Some("textDocument/diagnostic") {
                            let source = registration.get("registerOptions").and_then(|o| o.get("identifier")).and_then(Value::as_str).unwrap_or("").to_string();
                            if registration.pointer("/registerOptions/workspaceDiagnostics").and_then(Value::as_bool) == Some(true) {
                                let mut workspace = shared.workspace_sources.lock().unwrap_or_else(|p| p.into_inner());
                                if !workspace.contains(&source) {
                                    workspace.push(source.clone());
                                }
                            }
                            if !sources.contains(&source) {
                                sources.push(source);
                                events.push(LspEvent::RefreshDiagnostics);
                            }
                        }
                    }
                    Value::Null
                }
                "workspace/configuration" => {
                    let items = params.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                    let settings = shared.settings.lock().unwrap_or_else(|p| p.into_inner()).clone();
                    Value::Array(items.iter().map(|item| setting_section(&settings, item.get("section").and_then(Value::as_str).unwrap_or(""))).collect())
                }
                "workspace/applyEdit" => {
                    if let Some(edit) = params.get("edit") {
                        events.push(LspEvent::ApplyEdit(edit.clone()));
                    }
                    json!({ "applied": true })
                }
                "workspace/inlayHint/refresh" => {
                    events.push(LspEvent::RefreshInlayHints);
                    Value::Null
                }
                "workspace/diagnostic/refresh" => {
                    events.push(LspEvent::RefreshDiagnostics);
                    Value::Null
                }
                _ => Value::Null,
            };
            shared.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            events
        }

        // Response to one of our requests.
        (Some(id), None) => {
            let id = id.as_i64().unwrap_or(-1);
            let result = match message.get("error") {
                Some(error) => Err(error.get("message").and_then(Value::as_str).unwrap_or("request failed").to_string()),
                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };

            if id == 1 {
                // A server that refuses to start (missing dependency, bad setup) answers
                // `initialize` with an error and quits: report why, as a stop.
                if let Err(error) = &result {
                    return vec![LspEvent::Log(format!("The server refused to start: {error}")), LspEvent::Exited];
                }
                // `initialize` answered: finish the handshake and release the queue.
                let capabilities = result.as_ref().ok().and_then(|r| r.get("capabilities")).cloned().unwrap_or(Value::Null);
                *shared.capabilities.lock().unwrap_or_else(|p| p.into_inner()) = capabilities.clone();
                if let Some(legend) = capabilities.get("semanticTokensProvider").and_then(super::semantic::Legend::from_provider) {
                    *shared.semantic.lock().unwrap_or_else(|p| p.into_inner()) = Some(legend);
                }
                if let Some(provider) = capabilities.get("diagnosticProvider").filter(|p| !p.is_null()) {
                    let source = provider.get("identifier").and_then(Value::as_str).unwrap_or("").to_string();
                    if provider.get("workspaceDiagnostics").and_then(Value::as_bool) == Some(true) {
                        shared.workspace_sources.lock().unwrap_or_else(|p| p.into_inner()).push(source.clone());
                    }
                    let mut sources = shared.diagnostic_sources.lock().unwrap_or_else(|p| p.into_inner());
                    if !sources.contains(&source) {
                        sources.push(source);
                    }
                }
                shared.write(&json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
                let settings = shared.settings.lock().unwrap_or_else(|p| p.into_inner()).clone();
                if !settings.is_null() {
                    shared.write(&json!({ "jsonrpc": "2.0", "method": "workspace/didChangeConfiguration", "params": { "settings": settings } }));
                }
                if !open_message.is_null() {
                    shared.write(open_message);
                }
                let queued = shared.outbox.lock().unwrap_or_else(|p| p.into_inner()).take().unwrap_or_default();
                for message in queued {
                    shared.write(&message);
                }
                return vec![LspEvent::Initialized];
            }

            if let Some(source) = shared.workspace_pulls.lock().unwrap_or_else(|p| p.into_inner()).remove(&id) {
                // A failed pull (cancelled, server busy) keeps what we have: it is asked again later.
                return match result {
                    Ok(report) => vec![LspEvent::WorkspaceDiagnostics { source, files: parse_workspace_diagnostics(&report) }],
                    Err(_) => Vec::new(),
                };
            }
            if let Some((path, source)) = shared.pulls.lock().unwrap_or_else(|p| p.into_inner()).remove(&id) {
                return match result {
                    // "unchanged" reports carry no items: keep what we have.
                    Ok(report) if report.get("kind").and_then(Value::as_str) != Some("unchanged") => {
                        vec![LspEvent::Diagnostics { path, source, items: parse_diagnostics(report.get("items").unwrap_or(&Value::Null)) }]
                    }
                    _ => vec![],
                };
            }
            vec![LspEvent::Response { id, result }]
        }

        // Notification.
        (None, Some(method)) => match method {
            "textDocument/publishDiagnostics" => params
                .get("uri")
                .and_then(Value::as_str)
                .and_then(uri_to_path)
                .map(|path| vec![LspEvent::Diagnostics { path, source: "push".into(), items: parse_diagnostics(params.get("diagnostics").unwrap_or(&Value::Null)) }])
                .unwrap_or_default(),
            "workspace/projectInitializationComplete" => vec![LspEvent::ProjectsLoaded],
            "window/logMessage" | "window/showMessage" => {
                vec![LspEvent::Log(params.get("message").and_then(Value::as_str).unwrap_or("").to_string())]
            }
            "$/progress" => {
                let value = params.get("value").unwrap_or(&Value::Null);
                let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
                match text("kind") {
                    "end" => vec![LspEvent::Status(String::new())],
                    _ => {
                        let status = [text("title"), text("message")].iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" — ");
                        if status.is_empty() { vec![] } else { vec![LspEvent::Status(status)] }
                    }
                }
            }
            _ => vec![],
        },
        (None, None) => vec![],
    }
}

/// Applies LSP text edits to a text, given a converter from LSP positions to char indices.
/// Edits are applied back to front so earlier offsets stay valid.
pub fn apply_text_edits(buffer: &mut super::buffer::Buffer, edits: &[TextEdit]) {
    let mut resolved: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|edit| {
            let start = buffer.from_lsp(edit.range.start.line, edit.range.start.character);
            let end = buffer.from_lsp(edit.range.end.line, edit.range.end.character);
            (start, end.max(start), edit.new_text.as_str())
        })
        .collect();
    resolved.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    for (start, end, text) in resolved {
        buffer.replace(start..end, text);
    }
}

/// When a server that stopped on its own is started again: a few times, then no more (it would
/// stop again and again), until some time has passed.
#[derive(Default)]
pub struct Restarts {
    times: Vec<std::time::Instant>,
}

impl Restarts {
    pub const MAX: usize = 3;
    pub const WINDOW: std::time::Duration = std::time::Duration::from_secs(5 * 60);

    /// Whether the server may be started again at `now`; counts it when it may.
    pub fn allow(&mut self, now: std::time::Instant) -> bool {
        self.times.retain(|t| now.saturating_duration_since(*t) < Self::WINDOW);
        if self.times.len() >= Self::MAX {
            return false;
        }
        self.times.push(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_keeps_stopping_is_not_started_forever() {
        let mut restarts = Restarts::default();
        let start = std::time::Instant::now();
        let at = |s: u64| start + std::time::Duration::from_secs(s);
        assert!(restarts.allow(at(0)) && restarts.allow(at(1)) && restarts.allow(at(2)));
        assert!(!restarts.allow(at(3)), "three times in five minutes");
        assert!(restarts.allow(at(302)), "later, it is tried again");
    }

    #[test]
    fn uris_round_trip() {
        let path = Path::new("/home/dev/My Project/Ünïcode#1/Program.cs");
        let uri = path_to_uri(path);
        assert_eq!(uri, "file:///home/dev/My%20Project/%C3%9Cn%C3%AFcode%231/Program.cs");
        assert_eq!(uri_to_path(&uri).unwrap(), path);
        let windows = uri_to_path("file:///c%3A/Users/dev/App/Program.cs").unwrap();
        assert!(windows.to_string_lossy().replace('\\', "/").ends_with("C:/Users/dev/App/Program.cs"));
        assert_eq!(path_to_uri(Path::new("C:\\src\\App.cs")), "file:///C:/src/App.cs");
        assert!(uri_to_path("untitled:Untitled-1").is_none());
    }

    #[test]
    fn completion_lists_use_item_defaults() {
        let result = json!({
            "isIncomplete": false,
            "itemDefaults": { "editRange": { "start": { "line": 3, "character": 8 }, "end": { "line": 3, "character": 10 } }, "data": { "resultId": 7 } },
            "items": [
                { "label": "Greet", "kind": 2, "sortText": "Greet", "labelDetails": { "description": "string" } },
                { "label": "ToString", "kind": 2, "textEditText": "ToString", "preselect": true, "data": { "own": true } },
                { "label": "override Equals", "kind": 2, "textEdit": { "newText": "public override bool Equals(object? obj)", "range": { "start": { "line": 3, "character": 0 }, "end": { "line": 3, "character": 10 } } } },
            ],
        });
        let items = parse_completion(&result);
        assert_eq!(items.len(), 3);
        assert_eq!((items[0].label.as_str(), items[0].insert_text.as_str(), items[0].detail.as_str()), ("Greet", "Greet", "string"));
        assert_eq!(items[0].range.unwrap().start, LspPosition { line: 3, character: 8 });
        assert_eq!(items[0].raw["data"]["resultId"], 7); // default data attached for resolve
        assert!(items[1].preselect);
        assert_eq!(items[1].raw["data"]["own"], true);
        assert_eq!(items[2].range.unwrap().start.character, 0);
        assert!(items[2].insert_text.starts_with("public override"));
        assert_eq!(completion_kind_label(items[0].kind), "method");
        assert_eq!(parse_completion(&json!([{ "label": "x" }])).len(), 1);
        assert!(parse_completion(&Value::Null).is_empty());
    }

    #[test]
    fn resolved_completions_give_signature_documentation_and_edits() {
        let item = json!({ "label": "Max", "documentation": { "kind": "markdown", "value": "```csharp\nbyte Math.Max(byte val1, byte val2)\n```\n\\(+\u{a0}12\u{a0}overloads\\)  \nReturns the larger of two 8\\-bit unsigned integers\\." },
            "additionalTextEdits": [{ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": "using System;\n" }] });
        let resolved = parse_resolved_completion(&item);
        assert_eq!(resolved.signature, "byte Math.Max(byte val1, byte val2)");
        assert_eq!(resolved.documentation, "Returns the larger of two 8-bit unsigned integers.");
        assert_eq!(resolved.overloads, 13);
        assert_eq!(resolved.additional_edits.len(), 1);
        assert_eq!(parse_resolved_completion(&json!({ "label": "x", "detail": "int x" })).signature, "int x");
        assert_eq!(strip_markdown("The section element.\n\n![Baseline icon](data:image/svg+xml;base64,PHN2Zz4=) _Widely available_\n\n[MDN Reference](https://developer.mozilla.org/x)"), "The section element.\n\n _Widely available_\n\nMDN Reference");
    }

    #[test]
    fn hover_markdown_becomes_plain_text() {
        let result = json!({ "contents": { "kind": "markdown", "value": "```csharp\nstring Greeter.Greet()\n```\n\n\nBuilds the **greeting**\\.\n" } });
        assert_eq!(parse_hover(&result).unwrap(), "string Greeter.Greet()\n\nBuilds the greeting.");
        assert!(parse_hover(&json!({ "contents": "" })).is_none());
        assert!(parse_hover(&Value::Null).is_none());
    }

    #[test]
    fn edit_previews_show_the_changed_block() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nb\nC1\nC2\nd\ne\n";
        let lines = preview_lines(old, new, 1, 20);
        let shown: Vec<(char, usize, &str)> = lines.iter().map(|l| (l.kind, l.number, l.text.as_str())).collect();
        assert_eq!(shown, [(' ', 2, "b"), ('-', 3, "c"), ('+', 3, "C1"), ('+', 4, "C2"), (' ', 4, "d")]);
        assert!(preview_lines(old, old, 2, 20).is_empty());
        assert_eq!(preview_lines("x\n", "using A;\nx\n", 2, 20)[0].text, "using A;");
    }

    #[test]
    fn locations_and_workspace_edits_are_flattened() {
        let range = json!({ "start": { "line": 5, "character": 18 }, "end": { "line": 5, "character": 23 } });
        let single = json!({ "uri": "file:///src/Greeter.cs", "range": range });
        assert_eq!(parse_locations(&single)[0].path, Path::new("/src/Greeter.cs"));
        let links = json!([{ "targetUri": "file:///src/A.cs", "targetRange": range, "targetSelectionRange": range }, { "uri": "file:///src/B.cs", "range": range }]);
        assert_eq!(parse_locations(&links).iter().map(|l| l.path.as_path()).collect::<Vec<_>>(), [Path::new("/src/A.cs"), Path::new("/src/B.cs")]);
        assert!(parse_locations(&Value::Null).is_empty());

        let edit = json!({
            "changes": { "file:///src/A.cs": [{ "range": range, "newText": "SayHello" }] },
            "documentChanges": [{ "textDocument": { "uri": "file:///src/B.cs", "version": 3 }, "edits": [{ "range": range, "newText": "SayHello" }, { "range": range, "newText": "x" }] }],
        });
        let files = parse_workspace_edit(&edit);
        assert_eq!(files.len(), 2);
        assert_eq!(files[1].1.len(), 2);
    }

    #[test]
    fn text_edits_apply_back_to_front() {
        let mut buffer = super::super::buffer::Buffer::from_text("class   Messy{\nvoid M( ){}\n}");
        let edit = |l1, c1, l2, c2, text: &str| TextEdit {
            range: LspRange { start: LspPosition { line: l1, character: c1 }, end: LspPosition { line: l2, character: c2 } },
            new_text: text.into(),
        };
        apply_text_edits(&mut buffer, &[edit(0, 5, 0, 8, " "), edit(0, 13, 0, 13, "\n"), edit(1, 0, 1, 0, "    "), edit(1, 7, 1, 8, "")]);
        assert_eq!(buffer.text(), "class Messy\n{\n    void M(){}\n}");
    }

    #[test]
    fn signature_help_is_parsed() {
        let result = json!({
            "signatures": [
                { "label": "int Calculator.Add(int left, int right)", "documentation": { "kind": "markdown", "value": "Adds two numbers\\." }, "parameters": [{ "label": [19, 27] }, { "label": "int right" }] },
                { "label": "int Calculator.Add(int a, int b, int c)", "parameters": [] },
            ],
            "activeSignature": 0,
            "activeParameter": 1,
        });
        let help = parse_signature_help(&result).unwrap();
        assert_eq!((help.signatures.len(), help.active_parameter), (2, 1));
        assert_eq!(help.signatures[0].documentation, "Adds two numbers.");
        assert_eq!(help.signatures[0].parameters, [(19, 27), (29, 38)]);
        assert!(parse_signature_help(&json!({ "signatures": [] })).is_none());
    }

    #[test]
    fn server_requests_are_answered_and_diagnostics_routed() {
        // A fake server process is not needed to test dispatch: use `cat`-less plumbing with a real pipe.
        let mut child = Command::new(if cfg!(windows) { "cmd" } else { "cat" }).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let shared = Shared {
            stdin: Mutex::new(child.stdin.take().unwrap()),
            outbox: Mutex::new(Some(vec![json!({ "queued": true })])),
            diagnostic_sources: Mutex::new(vec![]),
            pulls: Mutex::new(HashMap::new()),
            workspace_sources: Mutex::new(Vec::new()),
            workspace_pulls: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(2),
            settings: Mutex::new(json!({ "python": { "pythonPath": "/venv/bin/python", "analysis": { "autoSearchPaths": true } }, "csharp|inlay_hints": { "csharp_enable_inlay_hints_for_types": "true" } })),
            capabilities: Mutex::new(Value::Null),
            semantic: Mutex::new(None),
        };
        let settings = shared.settings.lock().unwrap().clone();
        assert_eq!(setting_section(&settings, "python.analysis"), json!({ "autoSearchPaths": true }));
        assert_eq!(setting_section(&settings, "python.pythonPath"), json!("/venv/bin/python"));
        assert_eq!(setting_section(&settings, "missing.section"), Value::Null);
        assert_eq!(setting_section(&settings, "csharp|inlay_hints.csharp_enable_inlay_hints_for_types"), json!("true"));
        let open = json!({ "jsonrpc": "2.0", "method": "solution/open", "params": {} });

        // A refused initialize is a stop, with the reason; the queue stays held.
        let events = dispatch(&shared, &json!({ "id": 1, "error": { "code": -32603, "message": "Could not find a valid TypeScript installation." } }), &open);
        assert!(matches!(&events[..], [LspEvent::Log(line), LspEvent::Exited] if line.contains("valid TypeScript")));
        assert!(shared.outbox.lock().unwrap().is_some());

        // initialize response → Initialized, queue flushed, the semantic tokens' legend kept.
        let events = dispatch(&shared, &json!({ "id": 1, "result": { "capabilities": { "diagnosticProvider": { "identifier": "syntax" }, "semanticTokensProvider": { "legend": { "tokenTypes": ["class", "method"], "tokenModifiers": ["static"] }, "full": true, "range": true } } } }), &open);
        assert!(matches!(events[..], [LspEvent::Initialized]));
        assert!(shared.outbox.lock().unwrap().is_none());
        assert_eq!(shared.semantic.lock().unwrap().as_ref().map(|l| l.types.clone()), Some(vec!["class".to_string(), "method".to_string()]));

        // Dynamic registration of another diagnostic source.
        let events = dispatch(&shared, &json!({ "id": 9, "method": "client/registerCapability", "params": { "registrations": [
            { "id": "a", "method": "textDocument/diagnostic", "registerOptions": { "identifier": "DocumentCompilerSemantic" } },
            { "id": "b", "method": "workspace/didChangeWatchedFiles" },
        ]}}), &open);
        assert!(matches!(events[..], [LspEvent::RefreshDiagnostics]));
        assert_eq!(*shared.diagnostic_sources.lock().unwrap(), ["syntax", "DocumentCompilerSemantic"]);

        // A source of the whole workspace: its report lists every file (unchanged ones skipped).
        dispatch(&shared, &json!({ "id": 10, "method": "client/registerCapability", "params": { "registrations": [
            { "id": "w", "method": "textDocument/diagnostic", "registerOptions": { "identifier": "WorkspaceDocumentsAndProject", "workspaceDiagnostics": true } },
        ]}}), &open);
        assert_eq!(*shared.workspace_sources.lock().unwrap(), ["WorkspaceDocumentsAndProject"]);
        shared.workspace_pulls.lock().unwrap().insert(43, "WorkspaceDocumentsAndProject".into());
        let uri = path_to_uri(Path::new(if cfg!(windows) { r"C:\src\B.cs" } else { "/src/B.cs" }));
        let report = json!({ "id": 43, "result": { "items": [
            { "kind": "full", "uri": uri, "items": [{ "range": { "start": { "line": 2, "character": 4 }, "end": { "line": 2, "character": 9 } }, "severity": 2, "code": "CS0168", "message": "unused" }] },
            { "kind": "unchanged", "uri": uri, "resultId": "1" },
        ] } });
        match &dispatch(&shared, &report, &open)[..] {
            [LspEvent::WorkspaceDiagnostics { source, files }] => {
                assert_eq!((source.as_str(), files.len(), files[0].1[0].code.as_str()), ("WorkspaceDocumentsAndProject", 1, "CS0168"));
            }
            other => panic!("unexpected {other:?}"),
        }
        shared.workspace_pulls.lock().unwrap().insert(44, "WorkspaceDocumentsAndProject".into());
        assert!(dispatch(&shared, &json!({ "id": 44, "error": { "code": -32802, "message": "cancelled" } }), &open).is_empty());
        assert!(shared.workspace_pulls.lock().unwrap().is_empty());

        // Pull response routed to its document and source.
        shared.pulls.lock().unwrap().insert(42, (PathBuf::from("/src/A.cs"), "syntax".into()));
        let report = json!({ "id": 42, "result": { "kind": "full", "items": [{ "range": { "start": { "line": 5, "character": 18 }, "end": { "line": 5, "character": 22 } }, "severity": 1, "code": "CS0103", "message": "The name 'totl' does not exist" }] } });
        match &dispatch(&shared, &report, &open)[..] {
            [LspEvent::Diagnostics { path, source, items }] => {
                assert_eq!((path.as_path(), source.as_str(), items.len()), (Path::new("/src/A.cs"), "syntax", 1));
                assert_eq!((items[0].severity, items[0].code.as_str(), items[0].range.start.line), (Severity::Error, "CS0103", 5));
            }
            other => panic!("unexpected {other:?}"),
        }

        // Plain responses, errors and notifications.
        assert!(matches!(&dispatch(&shared, &json!({ "id": 7, "result": [] }), &open)[..], [LspEvent::Response { id: 7, result: Ok(_) }]));
        assert!(matches!(&dispatch(&shared, &json!({ "id": 8, "error": { "code": -32603, "message": "boom" } }), &open)[..], [LspEvent::Response { id: 8, result: Err(e) }] if e == "boom"));
        assert!(matches!(dispatch(&shared, &json!({ "method": "workspace/projectInitializationComplete" }), &open)[..], [LspEvent::ProjectsLoaded]));
        assert!(matches!(&dispatch(&shared, &json!({ "method": "$/progress", "params": { "token": "t", "value": { "kind": "begin", "title": "Loading", "message": "Demo.sln" } } }), &open)[..], [LspEvent::Status(s)] if s == "Loading — Demo.sln"));

        drop(shared);
        let _ = child.kill();
        let _ = child.wait();
    }
}
