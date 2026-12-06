//! HTTP request files (.http, .rest), as JetBrains' HTTP Client and VS Code's REST Client read
//! them, and as the ASP.NET templates create them: requests separated by `###`, `@name = value`
//! variables, `{{name}}` references, environments from http-client.env.json, request bodies
//! inline or from a file (`< ./body.json`), and gRPC requests (`GRPC host/package.Service/Method`).

use super::Res;
use super::syntax::Token;
use std::ops::Range;
use std::path::{Path, PathBuf};

pub const METHODS: [&str; 10] = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT", "GRPC"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// From `### Name` or `# @name Name`.
    pub name: Option<String>,
    /// GET, POST… or GRPC.
    pub method: String,
    /// As written, variables not replaced yet.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// 0-based line of the request line, where its run icon goes.
    pub line: usize,
    /// 0-based lines of the whole block.
    pub lines: Range<usize>,
    /// `< {% … %}` or `< ./script.js` before the request line.
    pub pre_script: Option<Script>,
    /// `> {% … %}` or `> ./script.js` after the body.
    pub response_script: Option<Script>,
    /// `>> file` (a new file when it exists) or `>>! file` (overwritten): where the body goes.
    pub output: Option<(String, bool)>,
    /// `# @no-redirect`, `# @no-cookie-jar`, `# @timeout 30` (seconds, or `500 ms`, `2 m`).
    pub no_redirect: bool,
    pub no_cookie_jar: bool,
    pub timeout_ms: Option<u64>,
}

/// A JavaScript handler of the JetBrains HTTP Client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Script {
    Inline(String),
    /// A file, relative to the .http file.
    File(String),
}

/// `# @timeout 30`, `30 s`, `500 ms`, `2 m` → milliseconds.
fn parse_timeout(text: &str) -> Option<u64> {
    let text = text.trim().trim_start_matches('=').trim();
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    let value: u64 = digits.parse().ok()?;
    let unit = text[digits.len()..].trim();
    Some(match unit {
        "ms" => value,
        "m" | "min" => value * 60_000,
        _ => value * 1000,
    })
}

/// `{% … %}` from the line that opens it: the script and the index of the line after it.
fn script_block(lines: &[&str], start: usize, end: usize, first: &str) -> (String, usize) {
    let after_open = first.split_once("{%").map(|(_, r)| r).unwrap_or("");
    if let Some((inside, _)) = after_open.split_once("%}") {
        return (inside.trim().to_string(), start + 1);
    }
    let mut body = vec![after_open];
    let mut index = start + 1;
    while index < end {
        let line = lines[index];
        index += 1;
        if let Some((inside, _)) = line.split_once("%}") {
            body.push(inside);
            break;
        }
        body.push(line);
    }
    (body.join("\n").trim().to_string(), index)
}

impl HttpRequest {
    pub fn is_grpc(&self) -> bool {
        self.method == "GRPC"
    }

    /// What the run icon and the history show: the name, or the method and the address.
    pub fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| format!("{} {}", self.method, self.url))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpFile {
    pub requests: Vec<HttpRequest>,
    /// `@name = value` lines, in order.
    pub variables: Vec<(String, String)>,
}

fn is_separator(line: &str) -> bool {
    line.trim_start().starts_with("###")
}

fn is_comment(line: &str) -> bool {
    let line = line.trim_start();
    (line.starts_with('#') && !line.starts_with("###")) || line.starts_with("//")
}

/// `@name = value` (or `@name value`).
fn variable(line: &str) -> Option<(String, String)> {
    let rest = line.trim_start().strip_prefix('@')?;
    let (name, value) = match rest.split_once('=') {
        Some((name, value)) => (name.trim(), value.trim()),
        None => rest.trim().split_once(char::is_whitespace).map(|(n, v)| (n.trim(), v.trim()))?,
    };
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')).then(|| (name.to_string(), value.to_string()))
}

/// `GET https://…`, `GRPC host/Service/Method`, or an address alone (GET).
fn request_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    let (first, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let upper = first.to_ascii_uppercase();
    if METHODS.contains(&upper.as_str()) && !rest.trim().is_empty() {
        let url = rest.trim();
        // A trailing `HTTP/1.1` is the protocol, not the address.
        let url = url.rsplit_once(char::is_whitespace).filter(|(_, v)| v.starts_with("HTTP/")).map(|(u, _)| u.trim()).unwrap_or(url);
        return Some((upper, url.to_string()));
    }
    let looks_like_url = line.starts_with("http://") || line.starts_with("https://") || line.starts_with("{{");
    (looks_like_url && !line.contains(char::is_whitespace)).then(|| ("GET".to_string(), line.to_string()))
}

pub fn parse(text: &str) -> HttpFile {
    let lines: Vec<&str> = text.lines().collect();
    let mut file = HttpFile::default();
    let mut start = 0;
    while start < lines.len() {
        let end = (start + 1..lines.len()).find(|&i| is_separator(lines[i])).unwrap_or(lines.len());
        let mut name = lines.get(start).filter(|l| is_separator(l)).map(|l| l.trim_start().trim_start_matches('#').trim().to_string()).filter(|n| !n.is_empty());
        let mut index = if is_separator(lines[start]) { start + 1 } else { start };
        // Before the request line: comments (`# @name x` names it, other `@` tags set
        // options), variables, pre-request scripts, blank lines.
        let mut found = None;
        let (mut pre_script, mut no_redirect, mut no_cookie_jar, mut timeout_ms) = (None, false, false, None);
        while index < end {
            let line = lines[index];
            let trimmed = line.trim();
            if trimmed.is_empty() {
                index += 1;
                continue;
            }
            if trimmed.starts_with("< {%") {
                let (script, next) = script_block(&lines, index, end, trimmed);
                pre_script = Some(Script::Inline(script));
                index = next;
                continue;
            }
            if let Some(path) = trimmed.strip_prefix("< ") {
                pre_script = Some(Script::File(path.trim().to_string()));
                index += 1;
                continue;
            }
            if is_comment(line) {
                let comment = trimmed.trim_start_matches('#').trim_start_matches('/').trim();
                if let Some(rest) = comment.strip_prefix("@name") {
                    let value = rest.trim().trim_start_matches('=').trim();
                    if !value.is_empty() {
                        name = Some(value.to_string());
                    }
                } else if comment.starts_with("@no-redirect") {
                    no_redirect = true;
                } else if comment.starts_with("@no-cookie-jar") {
                    no_cookie_jar = true;
                } else if let Some(rest) = comment.strip_prefix("@timeout").or_else(|| comment.strip_prefix("@connection-timeout")) {
                    timeout_ms = parse_timeout(rest).or(timeout_ms);
                }
                index += 1;
                continue;
            }
            if let Some(variable) = variable(line) {
                file.variables.push(variable);
                index += 1;
                continue;
            }
            found = request_line(line).map(|r| (index, r));
            break;
        }
        let Some((line, (method, mut url))) = found else {
            start = end;
            continue;
        };
        let mut index = line + 1;
        // A query split over several indented lines.
        while index < end && lines[index].starts_with(char::is_whitespace) && matches!(lines[index].trim_start().chars().next(), Some('?' | '&')) {
            url.push_str(lines[index].trim());
            index += 1;
        }
        let mut headers = Vec::new();
        while index < end && !lines[index].trim().is_empty() {
            let header = lines[index];
            if !is_comment(header) {
                if let Some((key, value)) = header.split_once(':') {
                    headers.push((key.trim().to_string(), value.trim().to_string()));
                }
            }
            index += 1;
        }
        // The body, without response handlers (`> {% … %}`, `> file.js`) and redirections.
        let mut body: Vec<&str> = Vec::new();
        let (mut response_script, mut output) = (None, None);
        let mut at = index + 1;
        while at < end {
            let body_line = lines[at];
            let trimmed = body_line.trim_start();
            if trimmed.starts_with("> {%") {
                let (script, next) = script_block(&lines, at, end, trimmed);
                response_script = Some(Script::Inline(script));
                at = next;
                continue;
            }
            at += 1;
            if let Some(path) = trimmed.strip_prefix(">>! ") {
                output = Some((path.trim().to_string(), true));
            } else if let Some(path) = trimmed.strip_prefix(">> ") {
                output = Some((path.trim().to_string(), false));
            } else if let Some(path) = trimmed.strip_prefix("> ") {
                response_script = Some(Script::File(path.trim().to_string()));
            } else if !trimmed.starts_with("<> ") {
                body.push(body_line);
            }
        }
        while body.last().is_some_and(|l| l.trim().is_empty() || is_comment(l)) {
            body.pop();
        }
        file.requests.push(HttpRequest { name, method, url, headers, body: body.join("\n"), line, lines: start..end, pre_script, response_script, output, no_redirect, no_cookie_jar, timeout_ms });
        start = end;
    }
    file
}

/// The request whose block holds a line (0-based).
pub fn request_at(file: &HttpFile, line: usize) -> Option<&HttpRequest> {
    file.requests.iter().find(|r| r.lines.contains(&line))
}

// ------------------------------------------------------------------ variables

/// The http-client.env.json (and the private one, which wins) nearest to the file, up to the
/// solution's folder: environment name → variables. `$shared` goes into every environment.
pub fn environments(http_file: &Path, root: Option<&Path>) -> Vec<(String, Vec<(String, String)>)> {
    let mut dir = http_file.parent().map(Path::to_path_buf);
    while let Some(current) = dir {
        let public = current.join("http-client.env.json");
        let private = current.join("http-client.private.env.json");
        if public.is_file() || private.is_file() {
            return read_environments(&[public, private]);
        }
        if root.is_some_and(|r| current == r) {
            break;
        }
        dir = current.parent().map(Path::to_path_buf);
    }
    Vec::new()
}

fn read_environments(files: &[PathBuf]) -> Vec<(String, Vec<(String, String)>)> {
    let mut environments: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut shared: Vec<(String, String)> = Vec::new();
    for file in files {
        let Some(json) = std::fs::read_to_string(file).ok().and_then(|t| super::runconfig::parse_jsonc(&t)) else { continue };
        let Some(object) = json.as_object() else { continue };
        for (name, values) in object {
            let values: Vec<(String, String)> = values.as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect()).unwrap_or_default();
            let target = if name == "$shared" {
                &mut shared
            } else {
                match environments.iter().position(|(n, _)| n == name) {
                    Some(at) => &mut environments[at].1,
                    None => {
                        environments.push((name.clone(), Vec::new()));
                        &mut environments.last_mut().expect("just pushed").1
                    }
                }
            };
            for (key, value) in values {
                match target.iter_mut().find(|(k, _)| *k == key) {
                    Some(entry) => entry.1 = value,
                    None => target.push((key, value)),
                }
            }
        }
    }
    for (_, values) in &mut environments {
        for (key, value) in &shared {
            if !values.iter().any(|(k, _)| k == key) {
                values.push((key.clone(), value.clone()));
            }
        }
    }
    environments
}

fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    hasher.finish()
}

fn uuid() -> String {
    let (a, b) = (random_u64(), random_u64());
    let hex = format!("{a:016x}{b:016x}");
    // Version 4, variant 10xx.
    format!("{}-{}-4{}-{:x}{}-{}", &hex[0..8], &hex[8..12], &hex[13..16], 8 + (b >> 62) as u8 % 4, &hex[17..20], &hex[20..32])
}

/// `{{$uuid}}`, `{{$timestamp}}`… (JetBrains and VS Code spellings).
fn dynamic(name: &str) -> Option<String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let (name, argument) = name.split_once(char::is_whitespace).map(|(n, a)| (n, a.trim())).unwrap_or((name, ""));
    Some(match name {
        "$uuid" | "$random.uuid" | "$guid" => uuid(),
        "$timestamp" => now.as_secs().to_string(),
        "$isoTimestamp" | "$datetime" => {
            let secs = now.as_secs() as i64;
            let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
            let (y, m, d) = civil_from_days(days);
            format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
        }
        "$randomInt" | "$random.integer" | "$random.integer()" => (random_u64() % 1000).to_string(),
        "$processEnv" => std::env::var(argument).unwrap_or_default(),
        _ => return None,
    })
}

/// Days since 1970-01-01 → (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Replaces `{{name}}` with the file's variables first, then the environment's, then the
/// dynamic ones. Unknown names stay as they are; they are returned so they can be reported.
pub fn substitute(text: &str, file: &[(String, String)], environment: &[(String, String)]) -> (String, Vec<String>) {
    let lookup = |name: &str| file.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone()).or_else(|| environment.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()));
    substitute_with(text, &lookup)
}

/// `substitute` with any source of values (the dynamic variables come last).
pub fn substitute_with(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> (String, Vec<String>) {
    substitute_depth(text, lookup, 0)
}

fn substitute_depth(text: &str, lookup: &dyn Fn(&str) -> Option<String>, depth: usize) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut unknown = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            return (out, unknown);
        };
        let name = after[..close].trim();
        let value = lookup(name).or_else(|| dynamic(name));
        match value {
            // A file variable may itself use variables.
            Some(value) if value.contains("{{") && depth < 8 => {
                let (inner, missing) = substitute_depth(&value, lookup, depth + 1);
                unknown.extend(missing);
                out.push_str(&inner);
            }
            Some(value) => out.push_str(&value),
            None => {
                unknown.push(name.to_string());
                out.push_str(&rest[open..open + 4 + close]);
            }
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    (out, unknown)
}

/// `{{login.response.body.$.token}}`, `{{login.response.headers.Location}}`,
/// `{{login.request.body.*}}` (VS Code REST Client's request variables): the part after the
/// request's name, read from its last exchange.
pub fn request_variable(path: &str, request: &ResolvedRequest, response: &HttpResponse) -> Option<String> {
    let (side, rest) = path.split_once('.')?;
    let (part, selector) = rest.split_once('.').unwrap_or((rest, "*"));
    let (headers, body): (&[(String, String)], &str) = match side {
        "response" => (&response.headers, &response.body),
        "request" => (&request.headers, &request.body),
        _ => return None,
    };
    match part {
        "headers" => headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(selector)).map(|(_, v)| v.clone()),
        "body" if selector == "*" => Some(body.to_string()),
        "body" => {
            let json: serde_json::Value = serde_json::from_str(body).ok()?;
            let value = json_path(&json, selector)?;
            Some(match value {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
        }
        _ => None,
    }
}

/// The names of the requests whose exchange a request uses (`{{login.response.…}}`).
pub fn referenced_requests(request: &HttpRequest) -> Vec<String> {
    let mut texts: Vec<&str> = vec![&request.url, &request.body];
    texts.extend(request.headers.iter().map(|(_, v)| v.as_str()));
    let mut names = Vec::new();
    for text in texts {
        let mut rest = text;
        while let Some(open) = rest.find("{{") {
            let after = &rest[open + 2..];
            let Some(close) = after.find("}}") else { break };
            let inside = after[..close].trim();
            if let Some((name, path)) = inside.split_once('.') {
                if (path.starts_with("response.") || path.starts_with("request.")) && !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
            rest = &after[close + 2..];
        }
    }
    names
}

/// A small JSONPath: `$`, `.key`, `['key']`, `[0]`.
pub fn json_path<'a>(value: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let path = path.trim();
    let mut rest = path.strip_prefix('$').unwrap_or(path);
    let mut current = value;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('[') {
            let close = after.find(']')?;
            let inside = after[..close].trim();
            let quoted = inside.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).or_else(|| inside.strip_prefix('"').and_then(|s| s.strip_suffix('"')));
            current = match quoted {
                Some(key) => current.get(key)?,
                None if inside == "*" => current.as_array()?.first()?,
                None => current.get(inside.parse::<usize>().ok()?)?,
            };
            rest = &after[close + 1..];
        } else {
            let after = rest.strip_prefix('.').unwrap_or(rest);
            let end = after.find(['.', '[']).unwrap_or(after.len());
            let key = &after[..end];
            if !key.is_empty() {
                current = current.get(key)?;
            }
            rest = &after[end..];
        }
    }
    Some(current)
}

/// A request with its variables replaced and its body read, ready to send.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// The body as text (files of a multipart body show as `< path`).
    pub body: String,
    /// What is sent when it is not `body` itself: a binary file, a multipart body.
    pub bytes: Option<Vec<u8>>,
}

impl ResolvedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The request as text: request line, headers, body.
    pub fn summary(&self) -> String {
        let mut text = format!("{} {}\n", self.method, self.url);
        for (key, value) in &self.headers {
            text.push_str(&format!("{key}: {value}\n"));
        }
        if !self.body.is_empty() {
            text.push('\n');
            text.push_str(&self.body);
        }
        text
    }
}

pub fn resolve(request: &HttpRequest, http_file: &Path, file_variables: &[(String, String)], environment: &[(String, String)]) -> Result<ResolvedRequest, String> {
    let lookup = |name: &str| file_variables.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone()).or_else(|| environment.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()));
    resolve_with(request, http_file, &lookup)
}

/// `resolve` with any source of variables.
pub fn resolve_with(request: &HttpRequest, http_file: &Path, lookup: &dyn Fn(&str) -> Option<String>) -> Result<ResolvedRequest, String> {
    let mut unknown = Vec::new();
    let mut sub = |text: &str| {
        let (value, missing) = substitute_with(text, lookup);
        unknown.extend(missing);
        value
    };
    let url = sub(&request.url);
    let headers: Vec<(String, String)> = request.headers.iter().map(|(k, v)| (k.clone(), sub(v))).collect();
    let dir = http_file.parent().unwrap_or(Path::new("."));
    let read = |path: &str| std::fs::read(dir.join(path)).map_err(|e| format!("The body file {path} could not be read: {e}"));
    let trimmed = request.body.trim();
    let multipart = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.trim_start().to_ascii_lowercase().starts_with("multipart/"));
    let (body, bytes) = match trimmed.strip_prefix("< ") {
        // `< ./file.json`: the body is that file.
        Some(path) if !trimmed.contains('\n') => {
            let path = sub(path.trim());
            let data = read(&path)?;
            match String::from_utf8(data) {
                Ok(text) => (text, None),
                Err(binary) => (format!("< {path}"), Some(binary.into_bytes())),
            }
        }
        // Multipart: CRLF line ends, and `< ./file` lines replaced by the files.
        _ if multipart => {
            let mut data: Vec<u8> = Vec::new();
            let text = sub(&request.body);
            for line in text.lines() {
                match line.trim_start().strip_prefix("< ") {
                    Some(path) => data.extend(read(path.trim())?),
                    None => data.extend_from_slice(line.as_bytes()),
                }
                data.extend_from_slice(b"\r\n");
            }
            (text, Some(data))
        }
        _ => (sub(&request.body), None),
    };
    unknown.sort();
    unknown.dedup();
    if !unknown.is_empty() {
        return Err(format!("Unknown variable(s): {}. Define them with @name = value in the file, in http-client.env.json, or with client.global.set in a response handler.", unknown.join(", ")));
    }
    Ok(ResolvedRequest { method: request.method.clone(), url, headers, body, bytes })
}

// ----------------------------------------------------------------------- gRPC

/// `GRPC host:port/package.Service/Method`: (address, plaintext, service, method).
pub fn grpc_target(url: &str) -> Option<(String, bool, String, String)> {
    let (plaintext, rest) = if let Some(rest) = url.strip_prefix("grpcs://").or_else(|| url.strip_prefix("https://")) {
        (false, rest)
    } else {
        (true, url.strip_prefix("grpc://").or_else(|| url.strip_prefix("http://")).unwrap_or(url))
    };
    let (address, path) = rest.split_once('/')?;
    let (service, method) = path.trim_end_matches('/').rsplit_once('/').or_else(|| path.rsplit_once('.'))?;
    (!address.is_empty() && !service.is_empty() && !method.is_empty()).then(|| (address.to_string(), plaintext, service.to_string(), method.to_string()))
}

/// The grpcurl arguments of a gRPC request. `protos` are (import path, file relative to it) of
/// the .proto files that describe the service; without any, grpcurl asks the server
/// (reflection).
pub fn grpcurl_arguments(request: &ResolvedRequest, protos: &[(PathBuf, String)]) -> Result<Vec<String>, String> {
    let (address, plaintext, service, method) = grpc_target(&request.url).ok_or("A gRPC request is written GRPC host:port/package.Service/Method.")?;
    let mut args: Vec<String> = Vec::new();
    if plaintext {
        args.push("-plaintext".into());
    }
    args.extend(["-emit-defaults".into(), "-max-time".into(), "60".into()]);
    for (key, value) in &request.headers {
        args.extend(["-H".into(), format!("{key}: {value}")]);
    }
    let mut import_paths: Vec<&PathBuf> = Vec::new();
    for (import_path, _) in protos {
        if !import_paths.contains(&import_path) {
            import_paths.push(import_path);
        }
    }
    for import_path in import_paths {
        args.extend(["-import-path".into(), import_path.to_string_lossy().to_string()]);
    }
    for (_, file) in protos {
        args.extend(["-proto".into(), file.clone()]);
    }
    if !request.body.trim().is_empty() {
        args.extend(["-d".into(), request.body.trim().to_string()]);
    }
    args.push(address);
    args.push(format!("{service}/{method}"));
    Ok(args)
}

/// The .proto files under `root` that declare a service (`package.Service` or `Service`):
/// (import path, file name relative to it), the file's folder being the import path.
pub fn find_service_protos(root: &Path, service: &str) -> Vec<(PathBuf, String)> {
    let (package, name) = service.rsplit_once('.').map(|(p, n)| (Some(p), n)).unwrap_or((None, service));
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0;
    while let Some(dir) = stack.pop() {
        visited += 1;
        if visited > 4000 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !super::paths::is_ignored_dir(&entry.file_name().to_string_lossy()) {
                    stack.push(path);
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("proto") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let symbols = super::proto::outline(&text);
            let declares = symbols.services.iter().any(|s| s == name);
            let package_matches = package.is_none_or(|p| symbols.package.as_deref() == Some(p));
            if declares && package_matches {
                if let (Some(dir), Some(file)) = (path.parent(), path.file_name()) {
                    found.push((dir.to_path_buf(), file.to_string_lossy().to_string()));
                }
            }
        }
    }
    found
}

// ------------------------------------------------------------------- colours

/// `text` from `offset`, `{{variables}}` as attributes (they stand out), the rest as `base`.
fn push_with_variables(out: &mut Vec<(Range<usize>, Token)>, offset: usize, text: &str, base: Option<Token>) {
    let mut at = 0;
    while let Some(open) = text[at..].find("{{").map(|o| o + at) {
        let close = text[open..].find("}}").map(|c| open + c + 2).unwrap_or(text.len());
        if open > at {
            if let Some(base) = base {
                out.push((offset + at..offset + open, base));
            }
        }
        out.push((offset + open..offset + close, Token::Attribute));
        at = close;
    }
    if at < text.len() {
        if let Some(base) = base {
            out.push((offset + at..offset + text.len(), base));
        }
    }
}

/// JSON-looking body lines: keys, strings, numbers, constants.
fn body_tokens(out: &mut Vec<(Range<usize>, Token)>, offset: usize, line: &str) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(bytes.len());
            let key = line[i..].trim_start().starts_with(':');
            push_with_variables(out, offset + start, &line[start..i], Some(if key { Token::Property } else { Token::String }));
        } else if b == b'{' && bytes.get(i + 1) == Some(&b'{') {
            let close = line[i..].find("}}").map(|c| i + c + 2).unwrap_or(line.len());
            out.push((offset + i..offset + close, Token::Attribute));
            i = close;
        } else if b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-')) {
                i += 1;
            }
            out.push((offset + start..offset + i, Token::Number));
        } else if b.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if matches!(&line[start..i], "true" | "false" | "null") {
                out.push((offset + start..offset + i, Token::Constant));
            }
        } else {
            i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
}

/// The colours of an .http file: separators and comments, variables, methods, addresses,
/// headers and JSON bodies.
pub fn tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    #[derive(PartialEq)]
    enum State {
        Before,
        Headers,
        Body,
    }
    let mut out = Vec::new();
    let mut state = State::Before;
    let mut in_handler = false;
    let mut offset = 0;
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\n', '\r']);
        let start = offset;
        offset += raw_line.len();
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if is_separator(line) {
            out.push((start..start + line.len(), Token::Comment));
            state = State::Before;
            in_handler = false;
            continue;
        }
        if in_handler {
            out.push((start..start + line.len(), Token::Comment));
            in_handler = !trimmed.contains("%}");
            continue;
        }
        match state {
            State::Before => {
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.starts_with("< {%") {
                    out.push((start..start + line.len(), Token::Comment));
                    in_handler = !trimmed.contains("%}");
                } else if trimmed.starts_with("< ") {
                    out.push((start..start + line.len(), Token::Comment));
                } else if is_comment(line) {
                    out.push((start..start + line.len(), Token::Comment));
                } else if variable(line).is_some() {
                    let name_end = trimmed.find(|c: char| c == '=' || c.is_whitespace()).unwrap_or(trimmed.len());
                    out.push((start + indent..start + indent + name_end, Token::Attribute));
                    if let Some(equals) = trimmed.find('=') {
                        out.push((start + indent + equals..start + indent + equals + 1, Token::Operator));
                        let value = &trimmed[equals + 1..];
                        let lead = value.len() - value.trim_start().len();
                        push_with_variables(&mut out, start + indent + equals + 1 + lead, value.trim_start(), Some(Token::String));
                    }
                } else if request_line(line).is_some() {
                    let (first, _) = trimmed.split_once(char::is_whitespace).unwrap_or((trimmed, ""));
                    let mut url_start = indent;
                    if METHODS.contains(&first.to_ascii_uppercase().as_str()) {
                        out.push((start + indent..start + indent + first.len(), Token::Keyword));
                        url_start = indent + first.len();
                        url_start += line[url_start..].len() - line[url_start..].trim_start().len();
                    }
                    let mut url_end = line.trim_end().len();
                    let mut version = None;
                    if let Some((before, protocol)) = line[url_start..url_end].rsplit_once(' ') {
                        if protocol.starts_with("HTTP/") {
                            version = Some(start + url_start + before.len() + 1..start + url_end);
                            url_end = url_start + before.trim_end().len();
                        }
                    }
                    push_with_variables(&mut out, start + url_start, &line[url_start..url_end], Some(Token::String));
                    if let Some(version) = version {
                        out.push((version, Token::Constant));
                    }
                    state = State::Headers;
                }
            }
            State::Headers => {
                if trimmed.is_empty() {
                    state = State::Body;
                } else if is_comment(line) {
                    out.push((start..start + line.len(), Token::Comment));
                } else if indent > 0 && matches!(trimmed.chars().next(), Some('?' | '&')) {
                    push_with_variables(&mut out, start + indent, trimmed, Some(Token::String));
                } else if let Some(colon) = line.find(':') {
                    out.push((start..start + colon, Token::Property));
                    out.push((start + colon..start + colon + 1, Token::Punctuation));
                    push_with_variables(&mut out, start + colon + 1, &line[colon + 1..], None);
                }
            }
            State::Body => {
                if trimmed.starts_with("> {%") {
                    out.push((start..start + line.len(), Token::Comment));
                    in_handler = !trimmed.contains("%}");
                } else if trimmed.starts_with("> ") || trimmed.starts_with(">> ") || trimmed.starts_with(">>! ") || trimmed.starts_with("<> ") {
                    out.push((start..start + line.len(), Token::Comment));
                } else if let Some(path) = trimmed.strip_prefix("< ") {
                    out.push((start + indent..start + indent + 1, Token::Keyword));
                    push_with_variables(&mut out, start + line.len() - path.len(), path, Some(Token::String));
                } else if is_comment(line) && !trimmed.starts_with("//") {
                    out.push((start..start + line.len(), Token::Comment));
                } else {
                    body_tokens(&mut out, start, line);
                }
            }
        }
    }
    out
}

/// The requests as the structure view lists them.
pub fn symbols(text: &str) -> Vec<super::syntax::Symbol> {
    parse(text)
        .requests
        .iter()
        .map(|r| super::syntax::Symbol { name: r.title(), kind: super::syntax::SymbolKind::Function, container: String::new(), line: r.line + 1, column: 1, depth: 0 })
        .collect()
}

// ------------------------------------------------------------------- sending

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// "200 OK", or a gRPC status ("OK", "Unavailable"…).
    pub status: String,
    pub success: bool,
    /// "HTTP/1.1", "HTTP/2.0" or "gRPC".
    pub protocol: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub millis: u128,
    pub size: usize,
    /// The body's bytes when they are not UTF-8 text (an image, a zip…).
    pub binary: Option<Vec<u8>>,
}

impl HttpResponse {
    pub fn content_type(&self) -> &str {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.as_str()).unwrap_or("")
    }

    /// The body as it is best read: JSON indented.
    pub fn pretty_body(&self) -> String {
        let trimmed = self.body.trim_start();
        if self.content_type().contains("json") || self.protocol == "gRPC" || trimmed.starts_with('{') || trimmed.starts_with('[') {
            // grpcurl prints one JSON document per message of a stream.
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&self.body) {
                return serde_json::to_string_pretty(&value).unwrap_or_else(|_| self.body.clone());
            }
        }
        self.body.clone()
    }
}

fn is_local(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', ':', '?']).next().unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "0.0.0.0")
}

/// Sends an HTTP request (blocking: call from a worker thread). Redirects are followed;
/// error statuses are responses, not errors.
pub fn send(request: &ResolvedRequest) -> Res<HttpResponse> {
    send_with(request, &SendOptions::default(), None)
}

#[derive(Debug, Clone, Copy)]
pub struct SendOptions {
    pub follow_redirects: bool,
    pub timeout_ms: Option<u64>,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self { follow_redirects: true, timeout_ms: None }
    }
}

/// `send` with options and a cookie jar: redirects are followed here (not by ureq) so that
/// the cookies set on the way are kept and sent.
pub fn send_with(request: &ResolvedRequest, options: &SendOptions, mut jar: Option<&mut super::httprun::CookieJar>) -> Res<HttpResponse> {
    let timeout = std::time::Duration::from_millis(options.timeout_ms.unwrap_or(120_000).max(1));
    let mut config = super::net::config_builder()?.timeout_global(Some(timeout)).http_status_as_error(false).allow_non_standard_methods(true).max_redirects(0);
    if is_local(&request.url) {
        // Never send local traffic through a corporate proxy.
        config = config.proxy(None);
    }
    let agent: ureq::Agent = config.build().into();
    let started = std::time::Instant::now();
    let (mut method, mut url, mut body) = (request.method.clone(), request.url.clone(), request.bytes.clone().unwrap_or_else(|| request.body.clone().into_bytes()));
    let mut headers = request.headers.clone();
    for _hop in 0..=10 {
        let mut builder = ureq::http::Request::builder().method(method.as_str()).uri(url.as_str());
        let mut has_cookie = false;
        for (key, value) in &headers {
            has_cookie |= key.eq_ignore_ascii_case("cookie");
            builder = builder.header(key.as_str(), value.as_str());
        }
        if let (Some(jar), false) = (jar.as_deref(), has_cookie) {
            if let Some(cookies) = jar.header_for(&url) {
                builder = builder.header("Cookie", cookies);
            }
        }
        let result = if body.is_empty() {
            agent.run(builder.body(()).map_err(|e| format!("Invalid request: {e}"))?)
        } else {
            agent.run(builder.body(body.clone()).map_err(|e| format!("Invalid request: {e}"))?)
        };
        let mut response = result.map_err(|e| match e {
            ureq::Error::Timeout(_) => format!("No response from {url} within {:.0} s (# @timeout sets the limit).", timeout.as_secs_f32()),
            e => super::net::describe(&url, &e),
        })?;
        let status = response.status();
        let response_headers: Vec<(String, String)> = response.headers().iter().map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).to_string())).collect();
        if let Some(jar) = jar.as_deref_mut() {
            for (_, value) in response_headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")) {
                jar.store(&url, value);
            }
        }
        let location = response_headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.clone());
        if let (true, true, Some(location)) = (options.follow_redirects, status.is_redirection(), location) {
            if let Ok(next) = url::Url::parse(&url).and_then(|base| base.join(&location)) {
                url = next.to_string();
                // 307 and 308 keep the method and the body; the others become a GET.
                if !matches!(status.as_u16(), 307 | 308) {
                    if method != "HEAD" {
                        method = "GET".into();
                    }
                    body.clear();
                    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("content-length"));
                }
                continue;
            }
        }
        let protocol = format!("{:?}", response.version());
        let bytes = response.body_mut().with_config().limit(64 * 1024 * 1024).read_to_vec().map_err(|e| format!("The response could not be read: {e}"))?;
        return Ok(HttpResponse {
            status: format!("{} {}", status.as_u16(), status.canonical_reason().unwrap_or("")).trim().to_string(),
            success: status.is_success() || status.is_redirection(),
            protocol,
            headers: response_headers,
            size: bytes.len(),
            body: String::from_utf8_lossy(&bytes).to_string(),
            millis: started.elapsed().as_millis(),
            binary: std::str::from_utf8(&bytes).is_err().then_some(bytes),
        });
    }
    Err(format!("Too many redirects from {}.", request.url))
}

/// Sends a gRPC request with grpcurl (blocking).
pub fn send_grpc(grpcurl: &Path, request: &ResolvedRequest, protos: &[(PathBuf, String)]) -> Res<HttpResponse> {
    let mut args = grpcurl_arguments(request, protos)?;
    // The ASP.NET development certificate is not trusted by grpcurl.
    if grpc_target(&request.url).is_some_and(|(address, plaintext, ..)| !plaintext && is_local(&format!("x://{address}"))) {
        args.insert(0, "-insecure".into());
    }
    let mut env = std::collections::HashMap::new();
    super::net::child_environment(&mut env);
    let spec = super::process::ProcessSpec { program: grpcurl.to_path_buf(), args, cwd: None, env };
    let started = std::time::Instant::now();
    let output = super::process::capture(&spec)?;
    let millis = started.elapsed().as_millis();
    if output.ok() {
        return Ok(HttpResponse { status: "OK".into(), success: true, protocol: "gRPC".into(), headers: vec![], size: output.stdout.len(), body: output.stdout, millis, binary: None });
    }
    // ERROR:\n  Code: Unavailable\n  Message: …
    let code = output.stderr.lines().find_map(|l| l.trim().strip_prefix("Code:")).map(|c| c.trim().to_string()).unwrap_or_else(|| "Error".into());
    let body = if output.stdout.trim().is_empty() { output.stderr.clone() } else { format!("{}\n{}", output.stdout, output.stderr) };
    Ok(HttpResponse { status: code, success: false, protocol: "gRPC".into(), headers: vec![], size: body.len(), body, millis, binary: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"@host = http://localhost:5080
@token = secret

### List the forecasts
GET {{host}}/weatherforecast
Accept: application/json

###
# @name create
POST {{host}}/items?debug=true
    &page=2
Content-Type: application/json
Authorization: Bearer {{token}}

{
  "id": "{{$uuid}}",
  "name": "Pen"
}

> {%
    client.global.set("id", response.body.id);
%}

### Body from a file
PUT https://example.com/upload HTTP/1.1

< ./body.json

###
GRPC localhost:5001/greet.Greeter/SayHello

{ "name": "Ada" }
"#;

    #[test]
    fn requests_are_parsed() {
        let file = parse(SAMPLE);
        assert_eq!(file.variables, [("host".to_string(), "http://localhost:5080".to_string()), ("token".to_string(), "secret".to_string())]);
        assert_eq!(file.requests.len(), 4);
        let list = &file.requests[0];
        assert_eq!((list.name.as_deref(), list.method.as_str(), list.url.as_str(), list.line), (Some("List the forecasts"), "GET", "{{host}}/weatherforecast", 4));
        assert_eq!(list.headers, [("Accept".to_string(), "application/json".to_string())]);
        assert!(list.body.is_empty());
        let create = &file.requests[1];
        assert_eq!((create.name.as_deref(), create.url.as_str()), (Some("create"), "{{host}}/items?debug=true&page=2"));
        assert_eq!(create.headers.len(), 2);
        assert!(create.body.starts_with('{') && create.body.ends_with('}') && !create.body.contains("client.global"), "{}", create.body);
        let put = &file.requests[2];
        assert_eq!((put.method.as_str(), put.url.as_str(), put.body.as_str()), ("PUT", "https://example.com/upload", "< ./body.json"));
        let grpc = &file.requests[3];
        assert!(grpc.is_grpc() && grpc.title() == "GRPC localhost:5001/greet.Greeter/SayHello");
        assert_eq!(request_at(&file, 12).map(|r| r.name.clone()), Some(Some("create".to_string())));
        // An address alone is a GET.
        assert_eq!(parse("https://example.com/a").requests[0].method, "GET");
    }

    #[test]
    fn variables_and_environments() {
        let file = parse(SAMPLE);
        let (url, unknown) = substitute("{{host}}/a/{{missing}}/{{ token }}", &file.variables, &[]);
        assert_eq!((url.as_str(), unknown), ("http://localhost:5080/a/{{missing}}/secret", vec!["missing".to_string()]));
        let (id, _) = substitute("{{$uuid}}", &[], &[]);
        assert_eq!((id.len(), id.chars().nth(14)), (36, Some('4')));
        let (time, _) = substitute("{{$isoTimestamp}}", &[], &[]);
        assert!(time.ends_with('Z') && time.len() == 20, "{time}");
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        // File variables may use the environment's.
        let (nested, _) = substitute("{{base}}/x", &[("base".into(), "{{env_host}}/api".into())], &[("env_host".into(), "http://h".into())]);
        assert_eq!(nested, "http://h/api/x");

        let dir = std::env::temp_dir().join(format!("nextide-http-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("api")).unwrap();
        std::fs::write(dir.join("http-client.env.json"), r#"{ "$shared": { "version": "v1" }, "dev": { "host": "http://localhost" }, "prod": { "host": "https://prod", "version": "v2" } }"#).unwrap();
        std::fs::write(dir.join("http-client.private.env.json"), r#"{ "dev": { "token": "dev-secret" } }"#).unwrap();
        std::fs::write(dir.join("api/body.json"), r#"{"a":1}"#).unwrap();
        let envs = environments(&dir.join("api/requests.http"), Some(&dir));
        assert_eq!(envs.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["dev", "prod"]);
        let dev = &envs[0].1;
        assert!(dev.contains(&("token".into(), "dev-secret".into())) && dev.contains(&("version".into(), "v1".into())));
        assert!(envs[1].1.contains(&("version".into(), "v2".into())), "an environment's own value wins over $shared");

        let request = parse("POST {{host}}/x\nX-Token: {{token}}\n\n< ./body.json").requests.remove(0);
        let resolved = resolve(&request, &dir.join("api/requests.http"), &[], dev).unwrap();
        assert_eq!((resolved.url.as_str(), resolved.headers[0].1.as_str(), resolved.body.as_str()), ("http://localhost/x", "dev-secret", r#"{"a":1}"#));
        assert!(resolve(&request, &dir.join("api/requests.http"), &[], &[]).unwrap_err().contains("host"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handlers_options_and_request_variables() {
        let text = "### Login\n# @name login\n# @no-redirect\n# @timeout 2 m\n< {%\n  request.variables.set('user', 'ada')\n%}\nPOST http://localhost/login\nContent-Type: application/json\n\n{ \"user\": \"{{user}}\" }\n\n> {%\n  client.global.set('token', response.body.token);\n%}\n>>! out/login.json\n\n###\n# @no-cookie-jar\n< ./prepare.js\nGET http://localhost/me\nAuthorization: Bearer {{login.response.body.$.token}}\n\n> ./check.js\n>> me.json\n";
        let file = parse(text);
        assert_eq!(file.requests.len(), 2);
        let login = &file.requests[0];
        assert_eq!((login.name.as_deref(), login.no_redirect, login.no_cookie_jar, login.timeout_ms), (Some("login"), true, false, Some(120_000)));
        assert_eq!(login.pre_script, Some(Script::Inline("request.variables.set('user', 'ada')".into())));
        assert_eq!(login.response_script, Some(Script::Inline("client.global.set('token', response.body.token);".into())));
        assert_eq!(login.output, Some(("out/login.json".into(), true)));
        assert_eq!(login.body, "{ \"user\": \"{{user}}\" }");
        let me = &file.requests[1];
        assert_eq!((me.no_cookie_jar, me.pre_script.clone(), me.response_script.clone(), me.output.clone()), (true, Some(Script::File("./prepare.js".into())), Some(Script::File("./check.js".into())), Some(("me.json".into(), false))));
        assert!(me.body.is_empty());
        assert_eq!(referenced_requests(me), ["login"]);
        assert_eq!(parse_timeout(" 500 ms"), Some(500));
        assert_eq!(parse_timeout("30"), Some(30_000));
        // One-line handler.
        let one = parse("GET http://x\n\n> {% client.log(1) %}\n");
        assert_eq!(one.requests[0].response_script, Some(Script::Inline("client.log(1)".into())));

        let request = ResolvedRequest { method: "POST".into(), url: "http://x".into(), headers: vec![("X-A".into(), "1".into())], body: "{\"q\":1}".into(), bytes: None };
        let response = HttpResponse { status: "200 OK".into(), success: true, protocol: "HTTP/1.1".into(), headers: vec![("Location".into(), "/next".into())], body: r#"{"token":"abc","items":[{"id":7,"tags":["a"]}],"n":2}"#.into(), millis: 1, size: 1, binary: None };
        assert_eq!(request_variable("response.body.$.token", &request, &response).as_deref(), Some("abc"));
        assert_eq!(request_variable("response.body.$.items[0].id", &request, &response).as_deref(), Some("7"));
        assert_eq!(request_variable("response.body.$.items[0]['tags']", &request, &response).as_deref(), Some("[\"a\"]"));
        assert_eq!(request_variable("response.body.*", &request, &response).map(|b| b.len()), Some(response.body.len()));
        assert_eq!(request_variable("response.headers.location", &request, &response).as_deref(), Some("/next"));
        assert_eq!(request_variable("request.headers.X-A", &request, &response).as_deref(), Some("1"));
        assert_eq!(request_variable("request.body.$.q", &request, &response).as_deref(), Some("1"));
        assert_eq!(request_variable("response.body.$.missing", &request, &response), None);
    }

    #[test]
    fn multipart_bodies() {
        let dir = std::env::temp_dir().join(format!("nextide-multipart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), [0u8, 159, 146, 150]).unwrap();
        let text = "POST http://x/upload\nContent-Type: multipart/form-data; boundary=B\n\n--B\nContent-Disposition: form-data; name=\"title\"\n\n{{title}}\n--B\nContent-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\n\n< ./a.bin\n--B--\n";
        let request = parse(text).requests.remove(0);
        let resolved = resolve(&request, &dir.join("r.http"), &[("title".into(), "Hi".into())], &[]).unwrap();
        let bytes = resolved.bytes.unwrap();
        let expected: Vec<u8> = [b"--B\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nHi\r\n--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\r\n\r\n".as_slice(), &[0, 159, 146, 150], b"\r\n--B--\r\n"].concat();
        assert_eq!(bytes, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn colours() {
        let text = "@host = http://x\n### Get\nGET {{host}}/a HTTP/1.1\nAccept: */*\n\n{ \"id\": \"{{id}}\", \"n\": 2, \"ok\": true }\n";
        let tokens = tokens(text);
        let colour = |word: &str| {
            let at = text.find(word).unwrap();
            tokens.iter().find(|(r, _)| r.start == at).map(|(_, t)| *t)
        };
        assert_eq!(colour("@host"), Some(Token::Attribute));
        assert_eq!(colour("### Get"), Some(Token::Comment));
        assert_eq!(colour("GET"), Some(Token::Keyword));
        assert_eq!(colour("{{host}}"), Some(Token::Attribute));
        assert_eq!(colour("/a"), Some(Token::String));
        assert_eq!(colour("HTTP/1.1"), Some(Token::Constant));
        assert_eq!(colour("Accept"), Some(Token::Property));
        assert_eq!(colour("\"id\""), Some(Token::Property));
        assert_eq!(colour("{{id}}"), Some(Token::Attribute));
        assert_eq!(colour("2,"), Some(Token::Number));
        assert_eq!(colour("true"), Some(Token::Constant));
        assert!(tokens.windows(2).all(|w| w[0].0.end <= w[1].0.start), "sorted, not overlapping");
        assert_eq!(symbols(text).iter().map(|s| (s.name.as_str(), s.line)).collect::<Vec<_>>(), [("Get", 3)]);
    }

    #[test]
    fn grpc_requests() {
        assert_eq!(grpc_target("localhost:5001/greet.Greeter/SayHello"), Some(("localhost:5001".into(), true, "greet.Greeter".into(), "SayHello".into())));
        assert_eq!(grpc_target("grpcs://api.example.com:443/pkg.Svc/Do").map(|t| t.1), Some(false));
        assert_eq!(grpc_target("localhost:5001/greet.Greeter.SayHello").map(|t| (t.2, t.3)), Some(("greet.Greeter".into(), "SayHello".into())));
        assert!(grpc_target("localhost:5001").is_none());
        let request = ResolvedRequest { method: "GRPC".into(), url: "localhost:5001/greet.Greeter/SayHello".into(), headers: vec![("authorization".into(), "Bearer x".into())], body: "{ \"name\": \"Ada\" }".into(), bytes: None };
        let args = grpcurl_arguments(&request, &[(PathBuf::from("/p/Protos"), "greet.proto".into())]).unwrap();
        assert_eq!(args, ["-plaintext", "-emit-defaults", "-max-time", "60", "-H", "authorization: Bearer x", "-import-path", "/p/Protos", "-proto", "greet.proto", "-d", "{ \"name\": \"Ada\" }", "localhost:5001", "greet.Greeter/SayHello"]);

        let dir = std::env::temp_dir().join(format!("nextide-grpc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Api/Protos")).unwrap();
        std::fs::write(dir.join("Api/Protos/greet.proto"), "syntax = \"proto3\";\npackage greet;\nservice Greeter { rpc SayHello (HelloRequest) returns (HelloReply); }\nmessage HelloRequest { string name = 1; }\nmessage HelloReply { string message = 1; }\n").unwrap();
        assert_eq!(find_service_protos(&dir, "greet.Greeter"), [(dir.join("Api/Protos"), "greet.proto".to_string())]);
        assert!(find_service_protos(&dir, "other.Greeter").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
