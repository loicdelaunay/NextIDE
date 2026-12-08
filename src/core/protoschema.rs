//! The schema of .proto files for the Protobuf Explorer: messages and their fields (numbers,
//! labels, map types, oneofs, options), enums and their values, services and their rpcs
//! (streaming, request and response), imports and file options, with the comments written
//! above or after each declaration; the files of a folder, a search over them, and which
//! fields and rpcs use a type.

use super::proto::{Raw, raw_tokens};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Field {
    pub name: String,
    /// The type as written (`string`, `Address`, `google.protobuf.Timestamp`); for a map, its
    /// value type.
    pub type_name: String,
    pub number: String,
    /// `repeated`, `optional`, `required`, or empty.
    pub label: String,
    /// `map<key, value>`: the key type.
    pub map_key: Option<String>,
    /// The oneof the field belongs to.
    pub oneof: Option<String>,
    /// The text between `[` and `]` (`deprecated = true, json_name = "x"`).
    pub options: String,
    pub doc: String,
    /// 1-based line.
    pub line: usize,
}

impl Field {
    /// The type as declared: `repeated string`, `map<string, int32>`.
    pub fn declared_type(&self) -> String {
        match &self.map_key {
            Some(key) => format!("map<{key}, {}>", self.type_name),
            None if self.label.is_empty() => self.type_name.clone(),
            None => format!("{} {}", self.label, self.type_name),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Message {
    /// Dotted in the file: `Outer.Inner`.
    pub name: String,
    pub fields: Vec<Field>,
    pub reserved: Vec<String>,
    pub options: Vec<String>,
    pub doc: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnumValue {
    pub name: String,
    pub number: String,
    pub options: String,
    pub doc: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Enum {
    pub name: String,
    pub values: Vec<EnumValue>,
    pub doc: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rpc {
    pub name: String,
    pub request: String,
    pub response: String,
    pub client_streaming: bool,
    pub server_streaming: bool,
    /// The options of its body (`option (google.api.http) = { get: "/v1/…" }`).
    pub options: Vec<String>,
    pub doc: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Service {
    pub name: String,
    pub rpcs: Vec<Rpc>,
    pub doc: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProtoFile {
    pub path: PathBuf,
    pub syntax: String,
    pub package: String,
    pub imports: Vec<String>,
    pub options: Vec<String>,
    pub messages: Vec<Message>,
    pub enums: Vec<Enum>,
    pub services: Vec<Service>,
    pub doc: String,
}

/// Comments: their text cleaned of `//`, `/*`, `*/` and leading `*`.
fn clean_comment(text: &str) -> String {
    let body = if let Some(rest) = text.strip_prefix("/*") { rest.trim_end_matches("*/").to_string() } else { text.trim_start_matches('/').to_string() };
    body.lines().map(|l| l.trim().trim_start_matches('*').trim()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

struct Parser<'a> {
    text: &'a str,
    /// Tokens without the comments.
    tokens: Vec<(Range<usize>, Raw)>,
    comments: Vec<Range<usize>>,
    at: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        let all = raw_tokens(text);
        let comments = all.iter().filter(|(_, k)| *k == Raw::Comment).map(|(r, _)| r.clone()).collect();
        let tokens = all.into_iter().filter(|(_, k)| *k != Raw::Comment).collect();
        Self { text, tokens, comments, at: 0 }
    }

    fn word(&self, offset: usize) -> Option<&'a str> {
        self.tokens.get(self.at + offset).filter(|(_, k)| matches!(k, Raw::Ident | Raw::Number)).map(|(r, _)| &self.text[r.clone()])
    }

    fn punct(&self, offset: usize) -> Option<u8> {
        self.tokens.get(self.at + offset).and_then(|(_, k)| if let Raw::Punct(b) = k { Some(*b) } else { None })
    }

    fn start(&self, offset: usize) -> usize {
        self.tokens.get(self.at + offset).map(|(r, _)| r.start).unwrap_or(self.text.len())
    }

    fn line_of(&self, byte: usize) -> usize {
        self.text[..byte.min(self.text.len())].matches('\n').count() + 1
    }

    /// The comments right above `byte` (no blank line between them and it), then the one after
    /// the end of its statement on the same line.
    fn doc(&self, byte: usize, statement_end: usize) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut limit = byte;
        for comment in self.comments.iter().rev().filter(|c| c.end <= byte) {
            let gap = &self.text[comment.end..limit];
            // Only whitespace, with at most one line break, between the comment and what follows.
            if !gap.trim().is_empty() || gap.matches('\n').count() > 1 {
                break;
            }
            // A comment that ends a code line belongs to that line.
            let line_start = self.text[..comment.start].rfind('\n').map(|i| i + 1).unwrap_or(0);
            if !self.text[line_start..comment.start].trim().is_empty() {
                break;
            }
            lines.push(clean_comment(&self.text[comment.clone()]));
            limit = comment.start;
        }
        lines.reverse();
        let line_end = self.text[statement_end.min(self.text.len())..].find('\n').map(|i| i + statement_end).unwrap_or(self.text.len());
        if let Some(trailing) = self.comments.iter().find(|c| c.start >= statement_end && c.start < line_end) {
            lines.push(clean_comment(&self.text[trailing.clone()]));
        }
        lines.into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
    }

    /// Moves past the next `;` (or the closing `}` of a `{ … }` value), returning the byte where
    /// the statement ends.
    fn skip_statement(&mut self) -> usize {
        let mut depth = 0i32;
        while self.at < self.tokens.len() {
            let token = self.tokens[self.at].clone();
            self.at += 1;
            match token.1 {
                Raw::Punct(b'{') => depth += 1,
                Raw::Punct(b'}') => {
                    depth -= 1;
                    if depth <= 0 {
                        // `option x = { … };` ends with `;` after the brace.
                        if self.punct(0) == Some(b';') {
                            let end = self.tokens[self.at].0.end;
                            self.at += 1;
                            return end;
                        }
                        if depth < 0 {
                            return token.0.end;
                        }
                        return token.0.end;
                    }
                }
                Raw::Punct(b';') if depth == 0 => return token.0.end,
                _ => {}
            }
        }
        self.text.len()
    }

    /// The source of a statement from `start` to its end (`option …;`, `reserved …;`).
    fn statement_text(&mut self, start: usize) -> String {
        let end = self.skip_statement();
        self.text[start..end].trim().trim_end_matches(';').split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The text between `[` and `]` at the current token (moved past), if there is one.
    fn bracket_options(&mut self) -> String {
        if self.punct(0) != Some(b'[') {
            return String::new();
        }
        let start = self.tokens[self.at].0.end;
        let mut depth = 0;
        while self.at < self.tokens.len() {
            match self.punct(0) {
                Some(b'[') => depth += 1,
                Some(b']') => {
                    depth -= 1;
                    if depth == 0 {
                        let end = self.tokens[self.at].0.start;
                        self.at += 1;
                        return self.text[start..end].split_whitespace().collect::<Vec<_>>().join(" ");
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
        String::new()
    }

    fn file(mut self, path: &Path) -> ProtoFile {
        let mut file = ProtoFile { path: path.to_path_buf(), ..Default::default() };
        // The file's doc: the comment block at its top, before `syntax`.
        if let Some(first) = self.comments.first().filter(|c| self.text[..c.start].trim().is_empty()) {
            let block_end = self.tokens.first().map(|t| t.0.start).unwrap_or(self.text.len());
            let gap = &self.text[first.end..block_end];
            if gap.matches('\n').count() > 1 || self.comments.len() > 1 {
                file.doc = self.comments.iter().take_while(|c| c.end <= block_end).map(|c| clean_comment(&self.text[c.clone()])).collect::<Vec<_>>().join("\n");
                // A doc right above `syntax` belongs to the file anyway.
            }
        }
        while self.at < self.tokens.len() {
            let start = self.start(0);
            match self.word(0) {
                Some("syntax" | "edition") => {
                    let text = self.statement_text(start);
                    file.syntax = text.split('=').nth(1).map(|s| s.trim().trim_matches('"').to_string()).unwrap_or_default();
                }
                Some("package") => {
                    file.package = self.word(1).unwrap_or("").to_string();
                    self.skip_statement();
                }
                Some("import") => {
                    let text = self.statement_text(start);
                    if let Some(target) = text.split('"').nth(1) {
                        file.imports.push(target.to_string());
                    }
                }
                Some("option") => {
                    let text = self.statement_text(start);
                    file.options.push(text.trim_start_matches("option").trim().to_string());
                }
                Some("message") => self.message("", &mut file),
                Some("enum") => {
                    let e = self.enumeration("");
                    file.enums.push(e);
                }
                Some("service") => {
                    let s = self.service();
                    file.services.push(s);
                }
                _ => {
                    // `extend`, stray tokens: skipped whole.
                    if self.word(0) == Some("extend") {
                        self.skip_statement();
                    } else {
                        self.at += 1;
                    }
                }
            }
        }
        file
    }

    /// `message Name { … }` at the current token, its nested types added to the file.
    fn message(&mut self, outer: &str, file: &mut ProtoFile) {
        let start = self.start(0);
        let simple = self.word(1).unwrap_or("").to_string();
        let name = if outer.is_empty() { simple } else { format!("{outer}.{simple}") };
        let header_end = self.tokens.get(self.at + 2).map(|t| t.0.end).unwrap_or(start);
        let mut message = Message { name: name.clone(), doc: self.doc(start, header_end), line: self.line_of(start), ..Default::default() };
        self.at += 2;
        if self.punct(0) != Some(b'{') {
            file.messages.push(message);
            return;
        }
        self.at += 1;
        let index = file.messages.len();
        file.messages.push(Message::default());
        let mut oneof: Option<String> = None;
        let mut oneof_depth = 0;
        while self.at < self.tokens.len() {
            let start = self.start(0);
            match (self.word(0), self.punct(0)) {
                (_, Some(b'}')) => {
                    self.at += 1;
                    if oneof.is_some() && oneof_depth > 0 {
                        oneof = None;
                        oneof_depth = 0;
                        continue;
                    }
                    break;
                }
                (Some("message"), _) => self.message(&name, file),
                (Some("enum"), _) => {
                    let e = self.enumeration(&name);
                    file.enums.push(e);
                }
                (Some("oneof"), _) if self.punct(2) == Some(b'{') => {
                    oneof = self.word(1).map(str::to_string);
                    oneof_depth = 1;
                    self.at += 3;
                }
                (Some("option"), _) => {
                    let text = self.statement_text(start);
                    message.options.push(text.trim_start_matches("option").trim().to_string());
                }
                (Some("reserved" | "extensions"), _) => {
                    let text = self.statement_text(start);
                    message.reserved.push(text);
                }
                (Some("extend"), _) => {
                    self.skip_statement();
                }
                (Some(_), _) => {
                    if let Some(field) = self.field(oneof.clone()) {
                        message.fields.push(field);
                    }
                }
                _ => self.at += 1,
            }
        }
        file.messages[index] = message;
    }

    /// A field at the current token (moved past its `;`).
    fn field(&mut self, oneof: Option<String>) -> Option<Field> {
        let start = self.start(0);
        let mut field = Field { oneof, line: self.line_of(start), ..Default::default() };
        if matches!(self.word(0), Some("repeated" | "optional" | "required")) {
            field.label = self.word(0).unwrap_or("").to_string();
            self.at += 1;
        }
        if self.word(0) == Some("map") && self.punct(1) == Some(b'<') {
            field.map_key = self.word(2).map(str::to_string);
            field.type_name = self.word(4).unwrap_or("").to_string();
            self.at += 6; // map < key , value >
        } else {
            field.type_name = self.word(0).unwrap_or("").to_string();
            self.at += 1;
        }
        field.name = self.word(0).unwrap_or("").to_string();
        if self.punct(1) != Some(b'=') {
            self.skip_statement();
            return None;
        }
        field.number = self.word(2).unwrap_or("").to_string();
        self.at += 3;
        field.options = self.bracket_options();
        let end = self.skip_statement();
        field.doc = self.doc(start, end);
        (!field.name.is_empty()).then_some(field)
    }

    fn enumeration(&mut self, outer: &str) -> Enum {
        let start = self.start(0);
        let simple = self.word(1).unwrap_or("").to_string();
        let header_end = self.tokens.get(self.at + 2).map(|t| t.0.end).unwrap_or(start);
        let mut e = Enum { name: if outer.is_empty() { simple } else { format!("{outer}.{simple}") }, doc: self.doc(start, header_end), line: self.line_of(start), ..Default::default() };
        self.at += 2;
        if self.punct(0) != Some(b'{') {
            return e;
        }
        self.at += 1;
        while self.at < self.tokens.len() {
            let start = self.start(0);
            match (self.word(0), self.punct(0)) {
                (_, Some(b'}')) => {
                    self.at += 1;
                    break;
                }
                (Some("option" | "reserved"), _) => {
                    self.skip_statement();
                }
                (Some(name), _) if self.punct(1) == Some(b'=') => {
                    let mut value = EnumValue { name: name.to_string(), number: self.word(2).unwrap_or("").to_string(), line: self.line_of(start), ..Default::default() };
                    self.at += 3;
                    value.options = self.bracket_options();
                    let end = self.skip_statement();
                    value.doc = self.doc(start, end);
                    e.values.push(value);
                }
                _ => self.at += 1,
            }
        }
        e
    }

    fn service(&mut self) -> Service {
        let start = self.start(0);
        let header_end = self.tokens.get(self.at + 2).map(|t| t.0.end).unwrap_or(start);
        let mut service = Service { name: self.word(1).unwrap_or("").to_string(), doc: self.doc(start, header_end), line: self.line_of(start), ..Default::default() };
        self.at += 2;
        if self.punct(0) != Some(b'{') {
            return service;
        }
        self.at += 1;
        while self.at < self.tokens.len() {
            let start = self.start(0);
            match (self.word(0), self.punct(0)) {
                (_, Some(b'}')) => {
                    self.at += 1;
                    break;
                }
                (Some("rpc"), _) => {
                    let mut rpc = Rpc { name: self.word(1).unwrap_or("").to_string(), line: self.line_of(start), ..Default::default() };
                    self.at += 2;
                    // ( [stream] Request ) returns ( [stream] Response )
                    let part = |p: &mut Self| -> (bool, String) {
                        if p.punct(0) == Some(b'(') {
                            p.at += 1;
                        }
                        let stream = p.word(0) == Some("stream") && p.punct(1) != Some(b')');
                        if stream {
                            p.at += 1;
                        }
                        let name = p.word(0).unwrap_or("").to_string();
                        p.at += 1;
                        if p.punct(0) == Some(b')') {
                            p.at += 1;
                        }
                        (stream, name)
                    };
                    let (client, request) = part(self);
                    if self.word(0) == Some("returns") {
                        self.at += 1;
                    }
                    let (server, response) = part(self);
                    rpc.client_streaming = client;
                    rpc.server_streaming = server;
                    rpc.request = request;
                    rpc.response = response;
                    let header_end = self.tokens.get(self.at.saturating_sub(1)).map(|t| t.0.end).unwrap_or(start);
                    // A body of options, or `;`.
                    if self.punct(0) == Some(b'{') {
                        self.at += 1;
                        while self.at < self.tokens.len() && self.punct(0) != Some(b'}') {
                            let option_start = self.start(0);
                            if self.word(0) == Some("option") {
                                let text = self.statement_text(option_start);
                                rpc.options.push(text.trim_start_matches("option").trim().to_string());
                            } else {
                                self.at += 1;
                            }
                        }
                        self.at += 1;
                        if self.punct(0) == Some(b';') {
                            self.at += 1;
                        }
                    } else if self.punct(0) == Some(b';') {
                        self.at += 1;
                    }
                    rpc.doc = self.doc(start, header_end);
                    service.rpcs.push(rpc);
                }
                (Some("option"), _) => {
                    self.skip_statement();
                }
                _ => self.at += 1,
            }
        }
        service
    }
}

/// The schema of a .proto file.
pub fn parse(path: &Path, text: &str) -> ProtoFile {
    Parser::new(text).file(path)
}

/// The .proto files under `root` (build output, dependencies and hidden folders left out),
/// at most `limit`.
pub fn find_files(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !name.starts_with('.') && !matches!(name.as_str(), "bin" | "obj" | "node_modules" | "target" | "build" | "out" | "packages") {
                    stack.push(path);
                }
            } else if name.ends_with(".proto") {
                found.push(path);
                if found.len() >= limit {
                    stack.clear();
                    break;
                }
            }
        }
    }
    found.sort();
    found
}

/// Reads (with `read`) and parses files on several threads; in the order of `paths`.
pub fn parse_all(paths: &[PathBuf], read: &(dyn Fn(&Path) -> Option<String> + Sync)) -> Vec<ProtoFile> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let chunk = paths.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let parts: Vec<_> = paths.chunks(chunk).map(|part| scope.spawn(move || part.iter().filter_map(|p| read(p).map(|text| parse(p, &text))).collect::<Vec<_>>())).collect();
        parts.into_iter().flat_map(|part| part.join().unwrap_or_default()).collect()
    })
}

/// What a search or a reference names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Item {
    File(usize),
    Message(usize, usize),
    Enum(usize, usize),
    Service(usize, usize),
    Rpc(usize, usize, usize),
}

/// The schemas of a folder's .proto files, with what is looked up while browsing them indexed
/// once (a folder can hold thousands of files: nothing walks every declaration per frame).
#[derive(Debug, Clone, Default)]
pub struct Workspace {
    pub files: Vec<ProtoFile>,
    /// Messages and enums by every dotted suffix of their full name (`Inner`, `Outer.Inner`,
    /// `pkg.Outer.Inner`), in declaration order; true when the key is the full name.
    names: HashMap<String, Vec<(Item, bool)>>,
    /// The fields and rpcs that use each message or enum.
    uses: HashMap<Item, Vec<(Item, String)>>,
    /// The lowercase text a search looks into, per item, in the order of the tree.
    haystacks: Vec<(Item, String)>,
    /// The file of each import of each file.
    imports: Vec<Vec<Option<usize>>>,
    /// The packages, sorted, with their files.
    packages: Vec<(String, Vec<usize>)>,
    rpcs: usize,
}

impl Workspace {
    pub fn load(paths: &[PathBuf]) -> Self {
        Self::new(parse_all(paths, &|p: &Path| std::fs::read_to_string(p).ok()))
    }

    /// The workspace of these files, indexed.
    pub fn new(files: Vec<ProtoFile>) -> Self {
        let mut workspace = Self { files, ..Default::default() };
        workspace.index();
        workspace
    }

    /// The workspace with `file` read again (or added).
    pub fn with_file(&self, file: ProtoFile) -> Self {
        let mut files = self.files.clone();
        match files.iter().position(|f| f.path == file.path) {
            Some(index) => files[index] = file,
            None => files.push(file),
        }
        Self::new(files)
    }

    /// The full name of a declaration: `package.Outer.Inner`.
    fn full(file: &ProtoFile, name: &str) -> String {
        if file.package.is_empty() { name.to_string() } else { format!("{}.{name}", file.package) }
    }

    fn index(&mut self) {
        // Names: every suffix at a dot.
        let mut names: HashMap<String, Vec<(Item, bool)>> = HashMap::new();
        for (fi, file) in self.files.iter().enumerate() {
            let declared = file.messages.iter().enumerate().map(|(i, m)| (Item::Message(fi, i), &m.name)).chain(file.enums.iter().enumerate().map(|(i, e)| (Item::Enum(fi, i), &e.name)));
            for (item, name) in declared {
                let full = Self::full(file, name);
                names.entry(full.clone()).or_default().push((item, true));
                for (dot, _) in full.match_indices('.') {
                    names.entry(full[dot + 1..].to_string()).or_default().push((item, false));
                }
            }
        }
        self.names = names;
        // Uses.
        let mut uses: HashMap<Item, Vec<(Item, String)>> = HashMap::new();
        for (fi, file) in self.files.iter().enumerate() {
            for (mi, message) in file.messages.iter().enumerate() {
                for field in &message.fields {
                    if let Some(target) = self.resolve(fi, &field.type_name) {
                        uses.entry(target).or_default().push((Item::Message(fi, mi), format!("{}.{}", message.name, field.name)));
                    }
                }
            }
            for (si, service) in file.services.iter().enumerate() {
                for (ri, rpc) in service.rpcs.iter().enumerate() {
                    let request = self.resolve(fi, &rpc.request);
                    let response = self.resolve(fi, &rpc.response);
                    let name = format!("{}.{}", service.name, rpc.name);
                    if request.is_some() && request == response {
                        uses.entry(request.unwrap_or(Item::File(fi))).or_default().push((Item::Rpc(fi, si, ri), format!("{name} (request, response)")));
                        continue;
                    }
                    for (target, role) in [(request, "request"), (response, "response")] {
                        if let Some(target) = target {
                            uses.entry(target).or_default().push((Item::Rpc(fi, si, ri), format!("{name} ({role})")));
                        }
                    }
                }
            }
        }
        self.uses = uses;
        // Search texts.
        let mut haystacks = Vec::new();
        for (fi, file) in self.files.iter().enumerate() {
            let file_name = file.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            haystacks.push((Item::File(fi), format!("{file_name}\n{}", file.package).to_lowercase()));
            for (si, service) in file.services.iter().enumerate() {
                haystacks.push((Item::Service(fi, si), service.name.to_lowercase()));
                for (ri, rpc) in service.rpcs.iter().enumerate() {
                    haystacks.push((Item::Rpc(fi, si, ri), rpc.name.to_lowercase()));
                }
            }
            for (mi, message) in file.messages.iter().enumerate() {
                let text = std::iter::once(message.name.as_str()).chain(message.fields.iter().map(|f| f.name.as_str())).collect::<Vec<_>>().join("\n");
                haystacks.push((Item::Message(fi, mi), text.to_lowercase()));
            }
            for (ei, e) in file.enums.iter().enumerate() {
                let text = std::iter::once(e.name.as_str()).chain(e.values.iter().map(|v| v.name.as_str())).collect::<Vec<_>>().join("\n");
                haystacks.push((Item::Enum(fi, ei), text.to_lowercase()));
            }
        }
        self.haystacks = haystacks;
        // Imports, by the file name then the end of the path.
        let paths: Vec<String> = self.files.iter().map(|f| f.path.to_string_lossy().replace('\\', "/")).collect();
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, path) in paths.iter().enumerate() {
            by_name.entry(path.rsplit('/').next().unwrap_or(path)).or_default().push(index);
        }
        self.imports = self
            .files
            .iter()
            .map(|file| {
                file.imports
                    .iter()
                    .map(|import| {
                        let import = import.replace('\\', "/");
                        let name = import.rsplit('/').next().unwrap_or(&import);
                        by_name.get(name)?.iter().copied().find(|&i| paths[i] == import || paths[i].ends_with(&format!("/{import}")))
                    })
                    .collect()
            })
            .collect();
        // Packages.
        let mut packages: std::collections::BTreeMap<&str, Vec<usize>> = std::collections::BTreeMap::new();
        for (index, file) in self.files.iter().enumerate() {
            packages.entry(&file.package).or_default().push(index);
        }
        self.packages = packages.into_iter().map(|(name, files)| (name.to_string(), files)).collect();
        self.rpcs = self.files.iter().flat_map(|f| &f.services).map(|s| s.rpcs.len()).sum();
    }

    /// The message or enum a type names, as seen from `file`: a full name, a name of the same
    /// package, or a name nested in the referring message's scope.
    pub fn resolve(&self, from: usize, type_name: &str) -> Option<Item> {
        let wanted = type_name.trim_start_matches('.');
        let package = self.files.get(from).map(|f| f.package.as_str()).unwrap_or("");
        let mut best: Option<(Item, bool)> = None;
        for &(item, full) in self.names.get(wanted)? {
            let exact = full || self.files[item_file(item)].package == package;
            if best.is_none_or(|(_, e)| !e && exact) {
                best = Some((item, exact));
            }
        }
        best.map(|(item, _)| item)
    }

    /// The fields and rpcs that use a message or an enum: (where, text).
    pub fn used_by(&self, target: Item) -> &[(Item, String)] {
        self.uses.get(&target).map(Vec::as_slice).unwrap_or_default()
    }

    /// The declarations whose name (or a field's, a value's) contains `query`, case ignored;
    /// files whose name or package does.
    pub fn search(&self, query: &str) -> Vec<Item> {
        let query = query.trim().to_lowercase();
        self.haystacks.iter().filter(|(item, text)| if query.is_empty() { !matches!(item, Item::Rpc(..)) } else { text.contains(&query) }).map(|(item, _)| *item).collect()
    }

    /// The file an import of a file names, when it is in the folder.
    pub fn import_target(&self, file: usize, import: usize) -> Option<usize> {
        self.imports.get(file)?.get(import).copied().flatten()
    }

    /// The packages, sorted, with their files.
    pub fn packages(&self) -> &[(String, Vec<usize>)] {
        &self.packages
    }

    /// The name of an item and its 1-based line.
    pub fn label(&self, item: Item) -> (String, usize) {
        match item {
            Item::File(f) => (self.files[f].path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), 1),
            Item::Message(f, m) => (self.files[f].messages[m].name.clone(), self.files[f].messages[m].line),
            Item::Enum(f, e) => (self.files[f].enums[e].name.clone(), self.files[f].enums[e].line),
            Item::Service(f, s) => (self.files[f].services[s].name.clone(), self.files[f].services[s].line),
            Item::Rpc(f, s, r) => (self.files[f].services[s].rpcs[r].name.clone(), self.files[f].services[s].rpcs[r].line),
        }
    }

    /// Files, messages, enums, services and rpcs.
    pub fn counts(&self) -> (usize, usize, usize, usize, usize) {
        let messages = self.files.iter().map(|f| f.messages.len()).sum();
        let enums = self.files.iter().map(|f| f.enums.len()).sum();
        let services = self.files.iter().map(|f| f.services.len()).sum();
        (self.files.len(), messages, enums, services, self.rpcs)
    }
}

/// The file an item is in.
pub fn item_file(item: Item) -> usize {
    match item {
        Item::File(f) | Item::Message(f, _) | Item::Enum(f, _) | Item::Service(f, _) | Item::Rpc(f, _, _) => f,
    }
}

/// The AI's request to document a file's declarations without comments, and its keys.
pub fn ai_keys(file: &ProtoFile) -> Vec<String> {
    let mut keys = Vec::new();
    for service in &file.services {
        if service.doc.is_empty() {
            keys.push(format!("service {}", service.name));
        }
        for rpc in service.rpcs.iter().filter(|r| r.doc.is_empty()) {
            keys.push(format!("rpc {}.{}", service.name, rpc.name));
        }
    }
    for message in &file.messages {
        if message.doc.is_empty() {
            keys.push(format!("message {}", message.name));
        }
        for field in message.fields.iter().filter(|f| f.doc.is_empty()) {
            keys.push(format!("field {}.{}", message.name, field.name));
        }
    }
    for e in &file.enums {
        if e.doc.is_empty() {
            keys.push(format!("enum {}", e.name));
        }
        for value in e.values.iter().filter(|v| v.doc.is_empty()) {
            keys.push(format!("value {}.{}", e.name, value.name));
        }
    }
    keys
}

pub const AI_INSTRUCTIONS: &str = "You document Protocol Buffers APIs inside an IDE. The user sends a .proto file and a list of keys naming its \
declarations (`message Name`, `field Message.field`, `enum Name`, `value Enum.VALUE`, `service Name`, `rpc Service.Method`). Answer with ONLY \
a JSON object, no markdown fences: its keys are exactly the keys of the list, its values one or two plain sentences (no Markdown) saying what \
the declaration is for, its unit or format when the name suggests one, and its role in the API. Describe only what the file shows.";

/// The request sent to the AI for a file.
pub fn ai_request(file: &ProtoFile, text: &str, keys: &[String]) -> String {
    let name = file.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let text = if text.len() > 60_000 { &text[..text.char_indices().map(|(i, _)| i).take_while(|i| *i <= 60_000).last().unwrap_or(0)] } else { text };
    format!("File: {name}\n\n```protobuf\n{text}\n```\n\nKeys to document:\n{}", keys.iter().map(|k| format!("- {k}")).collect::<Vec<_>>().join("\n"))
}

/// The file with the AI's descriptions as `//` comments above the declarations that had none
/// (`docs` by the keys of `ai_keys`); the lines of the source otherwise unchanged.
pub fn insert_comments(file: &ProtoFile, text: &str, docs: &std::collections::HashMap<String, String>) -> String {
    let mut at_line: Vec<(usize, String)> = Vec::new();
    let mut add = |key: String, line: usize| {
        if let Some(doc) = docs.get(&key) {
            at_line.push((line, doc.clone()));
        }
    };
    for service in &file.services {
        if service.doc.is_empty() {
            add(format!("service {}", service.name), service.line);
        }
        for rpc in service.rpcs.iter().filter(|r| r.doc.is_empty()) {
            add(format!("rpc {}.{}", service.name, rpc.name), rpc.line);
        }
    }
    for message in &file.messages {
        if message.doc.is_empty() {
            add(format!("message {}", message.name), message.line);
        }
        for field in message.fields.iter().filter(|f| f.doc.is_empty()) {
            add(format!("field {}.{}", message.name, field.name), field.line);
        }
    }
    for e in &file.enums {
        if e.doc.is_empty() {
            add(format!("enum {}", e.name), e.line);
        }
        for value in e.values.iter().filter(|v| v.doc.is_empty()) {
            add(format!("value {}.{}", e.name, value.name), value.line);
        }
    }
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    at_line.sort_by(|a, b| b.0.cmp(&a.0));
    for (line, doc) in at_line {
        let index = line.saturating_sub(1).min(lines.len());
        let indent: String = lines.get(index).map(|l| l.chars().take_while(|c| c.is_whitespace()).collect()).unwrap_or_default();
        let comment: Vec<String> = doc.lines().filter(|l| !l.trim().is_empty()).map(|l| format!("{indent}// {}", l.trim())).collect();
        for (offset, comment_line) in comment.into_iter().enumerate() {
            lines.insert(index + offset, comment_line);
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    /// Timing on a real folder: NEXTIDE_PROTO_BENCH=<folder> cargo test --lib proto_bench -- --ignored --nocapture
    #[test]
    #[ignore]
    fn proto_bench() {
        let Some(root) = std::env::var_os("NEXTIDE_PROTO_BENCH") else { return };
        let started = std::time::Instant::now();
        let paths = find_files(Path::new(&root), 100_000);
        let ws = Workspace::load(&paths);
        eprintln!("load: {} files in {:?}", ws.files.len(), started.elapsed());
        let started = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(ws.resolve(5, "M5_3"));
            std::hint::black_box(ws.resolve(5, "acme.common.Money"));
        }
        eprintln!("resolve: {:?} each", started.elapsed() / 40);
        let started = std::time::Instant::now();
        let found = ws.search("field_3");
        eprintln!("search: {} items in {:?}", found.len(), started.elapsed());
        let started = std::time::Instant::now();
        let target = ws.resolve(5, "M5_3").unwrap();
        let uses = ws.used_by(target);
        eprintln!("used_by: {} uses in {:?}", uses.len(), started.elapsed());
    }

    use super::*;

    const GREETER: &str = r#"// The greeting service of the samples.
//
// Second line of the file doc.

syntax = "proto3";

package demo.greet;

import "google/protobuf/timestamp.proto";
option csharp_namespace = "Demo.Greet";

// Says hello.
service Greeter {
  // Sends a greeting.
  rpc SayHello (HelloRequest) returns (HelloReply);
  rpc Chat (stream HelloRequest) returns (stream HelloReply) {
    option (google.api.http) = { post: "/v1/chat" body: "*" };
  }
}

/* The request. */
message HelloRequest {
  string name = 1; // Who to greet.
  repeated string tags = 2 [deprecated = true];
  map<string, int32> counts = 3;
  oneof contact {
    string email = 4;
    string phone = 5;
  }
  Mood mood = 6;
  message Inner { int64 id = 1; }
  Inner inner = 7;
  reserved 8, 9;
}

message HelloReply {
  string message = 1;
  google.protobuf.Timestamp at = 2;
}

enum Mood {
  // Not said.
  MOOD_UNSPECIFIED = 0;
  HAPPY = 1;
}
"#;

    #[test]
    fn a_file_is_read_with_numbers_options_and_comments() {
        let file = parse(Path::new("greet.proto"), GREETER);
        assert_eq!((file.syntax.as_str(), file.package.as_str()), ("proto3", "demo.greet"));
        assert_eq!(file.imports, ["google/protobuf/timestamp.proto"]);
        assert_eq!(file.options, ["csharp_namespace = \"Demo.Greet\""]);
        assert!(file.doc.starts_with("The greeting service of the samples."));
        let service = &file.services[0];
        assert_eq!((service.name.as_str(), service.doc.as_str()), ("Greeter", "Says hello."));
        let say = &service.rpcs[0];
        assert_eq!((say.name.as_str(), say.request.as_str(), say.response.as_str(), say.doc.as_str(), say.line), ("SayHello", "HelloRequest", "HelloReply", "Sends a greeting.", 15));
        let chat = &service.rpcs[1];
        assert!(chat.client_streaming && chat.server_streaming);
        assert_eq!(chat.options, ["(google.api.http) = { post: \"/v1/chat\" body: \"*\" }"]);
        let request = file.messages.iter().find(|m| m.name == "HelloRequest").unwrap();
        assert_eq!(request.doc, "The request.");
        let fields: Vec<(&str, String, &str, Option<&str>)> = request.fields.iter().map(|f| (f.name.as_str(), f.declared_type(), f.number.as_str(), f.oneof.as_deref())).collect();
        assert_eq!(fields, vec![
            ("name", "string".to_string(), "1", None),
            ("tags", "repeated string".to_string(), "2", None),
            ("counts", "map<string, int32>".to_string(), "3", None),
            ("email", "string".to_string(), "4", Some("contact")),
            ("phone", "string".to_string(), "5", Some("contact")),
            ("mood", "Mood".to_string(), "6", None),
            ("inner", "Inner".to_string(), "7", None),
        ]);
        assert_eq!(request.fields[0].doc, "Who to greet.");
        assert_eq!(request.fields[1].options, "deprecated = true");
        assert_eq!(request.reserved, ["reserved 8, 9"]);
        assert!(file.messages.iter().any(|m| m.name == "HelloRequest.Inner"));
        let mood = &file.enums[0];
        assert_eq!(mood.values.iter().map(|v| (v.name.as_str(), v.number.as_str(), v.doc.as_str())).collect::<Vec<_>>(), [("MOOD_UNSPECIFIED", "0", "Not said."), ("HAPPY", "1", "")]);
    }

    #[test]
    fn types_resolve_across_files_and_searches_find_declarations() {
        let shared = "syntax = \"proto3\";\npackage demo.common;\nmessage Address { string city = 1; }\n";
        let user = "syntax = \"proto3\";\npackage demo.users;\nimport \"common.proto\";\nmessage User { demo.common.Address home = 1; Address work = 2; }\nservice Users { rpc Get (User) returns (User); }\n";
        let workspace = Workspace::new(vec![parse(Path::new("common.proto"), shared), parse(Path::new("users.proto"), user)]);
        assert_eq!(workspace.resolve(1, "demo.common.Address"), Some(Item::Message(0, 0)));
        assert_eq!(workspace.resolve(1, "Address"), Some(Item::Message(0, 0)), "by its simple name when unique");
        assert_eq!(workspace.resolve(1, "string"), None);
        let uses = workspace.used_by(Item::Message(0, 0));
        assert_eq!(uses.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(), ["User.home", "User.work"]);
        let user_uses = workspace.used_by(Item::Message(1, 0));
        assert_eq!(user_uses.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(), ["Users.Get (request, response)"]);
        assert_eq!(workspace.search("city"), [Item::Message(0, 0)]);
        assert!(workspace.search("get").contains(&Item::Rpc(1, 0, 0)));
        assert_eq!(workspace.counts(), (2, 2, 0, 1, 1));
        assert_eq!(workspace.import_target(1, 0), Some(0));
        assert_eq!(workspace.packages().iter().map(|(p, f)| (p.as_str(), f.clone())).collect::<Vec<_>>(), [("demo.common", vec![0]), ("demo.users", vec![1])]);
    }

    #[test]
    fn the_ai_documents_what_has_no_comment() {
        let file = parse(Path::new("greet.proto"), GREETER);
        let keys = ai_keys(&file);
        assert!(keys.contains(&"rpc Greeter.Chat".to_string()) && keys.contains(&"field HelloReply.at".to_string()));
        assert!(!keys.contains(&"rpc Greeter.SayHello".to_string()), "already documented");
        let mut docs = std::collections::HashMap::new();
        docs.insert("message HelloReply".to_string(), "The answer.".to_string());
        docs.insert("field HelloReply.at".to_string(), "When it was sent.".to_string());
        let text = insert_comments(&file, GREETER, &docs);
        assert!(text.contains("// The answer.\nmessage HelloReply {\n  string message = 1;\n  // When it was sent.\n  google.protobuf.Timestamp at = 2;"));
        assert!(ai_request(&file, GREETER, &keys).contains("- rpc Greeter.Chat"));
    }

    #[test]
    fn proto_files_are_found_under_a_folder() {
        let dir = std::env::temp_dir().join(format!("nextide-protos-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("api/v1")).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("api/v1/a.proto"), "").unwrap();
        std::fs::write(dir.join("b.proto"), "").unwrap();
        std::fs::write(dir.join("bin/c.proto"), "").unwrap();
        let found: Vec<String> = find_files(&dir, 100).iter().map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(found, ["api/v1/a.proto", "b.proto"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
