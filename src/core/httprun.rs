//! Sending a request of an .http file from start to end, as JetBrains' HTTP Client does: the
//! pre-request script, the variables (the file's, `client.global`, the environment's, other
//! requests' responses), the request with its cookie jar and options, the response handler
//! with its tests, and the body saved to a file (`>> file`).

use super::httpfile::{self, HttpRequest, HttpResponse, ResolvedRequest, Script, SendOptions};
use super::httpscript::{self, Phase, ScriptOutput};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------------------- cookies

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// Lower case, without a leading dot.
    pub domain: String,
    /// Set without a Domain attribute: only for that very host.
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    /// Unix seconds; `None` for a session cookie.
    pub expires: Option<u64>,
}

/// The cookies received, sent back with the next requests (one jar per environment).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CookieJar {
    pub cookies: Vec<Cookie>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "Wed, 21 Oct 2015 07:28:00 GMT" (and the dashed "Wed, 21-Oct-2015" form) → Unix seconds.
fn parse_http_date(text: &str) -> Option<u64> {
    let text = text.split_once(',').map(|(_, r)| r).unwrap_or(text).trim().replace('-', " ");
    let mut parts = text.split_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let month = parts.next()?.to_ascii_lowercase();
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|m| month.starts_with(m))? as i64 + 1;
    let mut year: i64 = parts.next()?.parse().ok()?;
    if year < 100 {
        year += if year < 70 { 2000 } else { 1900 };
    }
    let mut clock = parts.next()?.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (clock.next()??, clock.next()??, clock.next().flatten().unwrap_or(0));
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + m * 60 + s).ok()
}

fn url_parts(url: &str) -> Option<(String, String, bool)> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some((host, parsed.path().to_string(), parsed.scheme() == "https"))
}

impl CookieJar {
    /// A `Set-Cookie` header received from `url`.
    pub fn store(&mut self, url: &str, header: &str) {
        let Some((host, path, _)) = url_parts(url) else { return };
        let mut attributes = header.split(';');
        let Some((name, value)) = attributes.next().and_then(|pair| pair.split_once('=')) else { return };
        let (name, value) = (name.trim().to_string(), value.trim().trim_matches('"').to_string());
        if name.is_empty() {
            return;
        }
        let default_path = match path.rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(at) => path[..at].to_string(),
        };
        let mut cookie = Cookie { name, value, domain: host.clone(), host_only: true, path: default_path, secure: false, expires: None };
        let mut max_age: Option<i64> = None;
        for attribute in attributes {
            let (key, value) = attribute.split_once('=').map(|(k, v)| (k.trim(), v.trim())).unwrap_or((attribute.trim(), ""));
            match key.to_ascii_lowercase().as_str() {
                "domain" if !value.is_empty() => {
                    let domain = value.trim_start_matches('.').to_ascii_lowercase();
                    // A server may only set cookies for itself or a parent domain.
                    if host == domain || host.ends_with(&format!(".{domain}")) {
                        cookie.domain = domain;
                        cookie.host_only = false;
                    } else {
                        return;
                    }
                }
                "path" if value.starts_with('/') => cookie.path = value.to_string(),
                "secure" => cookie.secure = true,
                "max-age" => max_age = value.parse().ok(),
                "expires" => cookie.expires = cookie.expires.or_else(|| parse_http_date(value)),
                _ => {}
            }
        }
        if let Some(seconds) = max_age {
            cookie.expires = Some(if seconds <= 0 { 0 } else { now_secs() + seconds as u64 });
        }
        self.cookies.retain(|c| !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path));
        if cookie.expires.is_none_or(|at| at > now_secs()) {
            self.cookies.push(cookie);
        }
    }

    /// The `Cookie` header for a request to `url`, if any cookie matches.
    pub fn header_for(&self, url: &str) -> Option<String> {
        let (host, path, https) = url_parts(url)?;
        let now = now_secs();
        let local = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
        let mut matching: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|c| c.expires.is_none_or(|at| at > now))
            .filter(|c| !c.secure || https || local)
            .filter(|c| host == c.domain || (!c.host_only && host.ends_with(&format!(".{}", c.domain))))
            .filter(|c| path == c.path || (path.starts_with(&c.path) && (c.path.ends_with('/') || path[c.path.len()..].starts_with('/'))))
            .collect();
        // Longer paths first, as browsers do.
        matching.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        (!matching.is_empty()).then(|| matching.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; "))
    }
}

// ----------------------------------------------------------------------------- exchange

/// The last exchange of a named request, for `{{name.response.body.$.x}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub request: ResolvedRequest,
    pub response: HttpResponse,
}

/// Everything a request needs to be sent, gathered on the UI thread.
#[derive(Debug, Clone)]
pub struct ExchangeInput {
    pub request: HttpRequest,
    pub http_file: PathBuf,
    pub file_variables: Vec<(String, String)>,
    pub environment: Vec<(String, String)>,
    /// `client.global` variables.
    pub globals: Vec<(String, String)>,
    /// The other requests of the file sent before, by name.
    pub named: HashMap<String, Named>,
    pub grpcurl: Option<PathBuf>,
    /// Where the .proto files of gRPC requests are looked for.
    pub root: Option<PathBuf>,
}

/// What came of a request.
#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    /// None when the variables could not be resolved.
    pub request: Option<ResolvedRequest>,
    pub result: Result<HttpResponse, String>,
    /// The pre-request script's and the response handler's tests, logs and variables.
    pub script: ScriptOutput,
    /// `>> file`: where the body was written.
    pub saved: Option<PathBuf>,
}

impl Exchange {
    /// A request is green when it got a successful response and none of its tests failed.
    pub fn passed(&self) -> bool {
        self.result.as_ref().is_ok_and(|r| r.success) && self.script.error.is_none() && self.script.tests.iter().all(|t| t.passed)
    }
}

/// Upper bound of a script's run.
pub const SCRIPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn script_source(script: &Script, http_file: &Path) -> Result<String, String> {
    match script {
        Script::Inline(text) => Ok(text.clone()),
        Script::File(path) => {
            let full = http_file.parent().unwrap_or(Path::new(".")).join(path);
            std::fs::read_to_string(&full).map_err(|e| format!("The script {path} could not be read: {e}"))
        }
    }
}

/// Applies `client.global` changes to a list of variables.
pub fn apply_globals(globals: &mut Vec<(String, String)>, changes: &[(String, Option<String>)]) {
    for (name, value) in changes {
        if name == "*" && value.is_none() {
            globals.clear();
            continue;
        }
        globals.retain(|(k, _)| k != name);
        if let Some(value) = value {
            globals.push((name.clone(), value.clone()));
        }
    }
}

/// `>> file` or `>>! file`: the body written next to the .http file. Without `!`, an existing
/// file is kept and the body goes to `name-1.ext`, `name-2.ext`…
fn save_body(http_file: &Path, target: &str, overwrite: bool, response: &HttpResponse) -> Result<PathBuf, String> {
    let dir = http_file.parent().unwrap_or(Path::new("."));
    let mut path = dir.join(target);
    if !overwrite && path.exists() {
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let extension = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let parent = path.parent().unwrap_or(dir).to_path_buf();
        path = (1..10_000).map(|n| parent.join(format!("{stem}-{n}{extension}"))).find(|p| !p.exists()).unwrap_or(path);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let data: &[u8] = match &response.binary {
        Some(bytes) => bytes,
        None => response.body.as_bytes(),
    };
    std::fs::write(&path, data).map_err(|e| format!("The body could not be written to {}: {e}", path.display()))?;
    Ok(path)
}

/// Sends a request from start to end (blocking: call from a worker thread).
pub fn exchange(input: &ExchangeInput, jar: Option<&mut CookieJar>) -> Exchange {
    let request = &input.request;
    let mut script = ScriptOutput::default();
    let mut globals = input.globals.clone();
    let mut request_variables: Vec<(String, String)> = Vec::new();
    let failed = |script: ScriptOutput, error: String| Exchange { request: None, result: Err(error), script, saved: None };

    // The pre-request script.
    if let Some(pre) = &request.pre_script {
        let source = match script_source(pre, &input.http_file) {
            Ok(source) => source,
            Err(error) => return failed(script, error),
        };
        let raw = ResolvedRequest { method: request.method.clone(), url: request.url.clone(), headers: request.headers.clone(), body: request.body.clone(), bytes: None };
        let out = httpscript::run(&httpscript::ScriptInput { phase: Phase::PreRequest, source: &source, globals: &globals, environment: &input.environment, request: &raw, response: None, timeout: SCRIPT_TIMEOUT });
        apply_globals(&mut globals, &out.globals);
        request_variables.extend(out.request_variables.iter().cloned());
        let error = out.error.clone();
        script.merge(out);
        if let Some(error) = error {
            return failed(script, format!("The pre-request script failed: {error}"));
        }
    }

    // The variables: the script's, the file's, client.global, the environment, other
    // requests' responses.
    let lookup = |name: &str| -> Option<String> {
        let find = |list: &[(String, String)]| list.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        find(&request_variables).or_else(|| find(&input.file_variables)).or_else(|| find(&globals)).or_else(|| find(&input.environment)).or_else(|| {
            let (request_name, path) = name.split_once('.')?;
            let named = input.named.get(request_name)?;
            httpfile::request_variable(path, &named.request, &named.response)
        })
    };
    let resolved = match httpfile::resolve_with(request, &input.http_file, &lookup) {
        Ok(resolved) => resolved,
        Err(error) => {
            // A request variable of a request not sent yet says so.
            let hint = httpfile::referenced_requests(request).into_iter().find(|n| !input.named.contains_key(n)).map(|n| format!(" Send the request named '{n}' first."));
            return failed(script, format!("{error}{}", hint.unwrap_or_default()));
        }
    };

    let result = if resolved.method == "GRPC" {
        let service = httpfile::grpc_target(&resolved.url).map(|(_, _, service, _)| service).unwrap_or_default();
        let protos = input.root.as_deref().map(|root| httpfile::find_service_protos(root, &service)).unwrap_or_default();
        httpfile::send_grpc(input.grpcurl.as_deref().unwrap_or(Path::new("grpcurl")), &resolved, &protos)
    } else {
        let options = SendOptions { follow_redirects: !request.no_redirect, timeout_ms: request.timeout_ms };
        httpfile::send_with(&resolved, &options, if request.no_cookie_jar { None } else { jar })
    };

    let mut saved = None;
    if let Ok(response) = &result {
        // The response handler.
        if let Some(handler) = &request.response_script {
            match script_source(handler, &input.http_file) {
                Ok(source) => {
                    let out = httpscript::run(&httpscript::ScriptInput { phase: Phase::Response, source: &source, globals: &globals, environment: &input.environment, request: &resolved, response: Some(response), timeout: SCRIPT_TIMEOUT });
                    script.merge(out);
                }
                Err(error) => script.error = Some(error),
            }
        }
        if let Some((target, overwrite)) = &request.output {
            let (target, _) = httpfile::substitute_with(target, &lookup);
            match save_body(&input.http_file, &target, *overwrite, response) {
                Ok(path) => saved = Some(path),
                Err(error) => script.logs.push(error),
            }
        }
    }
    Exchange { request: Some(resolved), result, script, saved }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_jar() {
        let mut jar = CookieJar::default();
        jar.store("http://localhost:8080/login", "session=abc; Path=/; HttpOnly");
        jar.store("http://localhost:8080/api/x", "scoped=1");
        jar.store("https://api.example.com/", "wide=2; Domain=example.com; Secure");
        jar.store("https://api.example.com/", "evil=3; Domain=other.com");
        jar.store("http://localhost:8080/", "gone=1; Max-Age=0");
        assert_eq!(jar.header_for("http://localhost:8080/items").as_deref(), Some("session=abc"));
        assert_eq!(jar.header_for("http://localhost:8080/api/x/y").as_deref(), Some("scoped=1; session=abc"));
        assert_eq!(jar.header_for("https://www.example.com/a").as_deref(), Some("wide=2"));
        assert_eq!(jar.header_for("http://www.example.com/a"), None, "secure cookies only over https");
        assert!(!jar.cookies.iter().any(|c| c.name == "evil" || c.name == "gone"));
        // Replaced, then deleted.
        jar.store("http://localhost:8080/", "session=def; Path=/");
        assert_eq!(jar.header_for("http://localhost:8080/").as_deref(), Some("session=def"));
        jar.store("http://localhost:8080/", "session=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(jar.header_for("http://localhost:8080/"), None);
        assert_eq!(parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1_445_412_480));
        assert_eq!(parse_http_date("Wed, 21-Oct-15 07:28:00 GMT"), Some(1_445_412_480));
    }

    #[test]
    fn globals_and_saved_bodies() {
        let mut globals = vec![("a".to_string(), "1".to_string())];
        apply_globals(&mut globals, &[("b".into(), Some("2".into())), ("a".into(), Some("3".into()))]);
        assert_eq!(globals, [("b".to_string(), "2".to_string()), ("a".to_string(), "3".to_string())]);
        apply_globals(&mut globals, &[("b".into(), None)]);
        assert_eq!(globals.len(), 1);
        apply_globals(&mut globals, &[("*".into(), None)]);
        assert!(globals.is_empty());

        let dir = std::env::temp_dir().join(format!("nextide-httprun-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("api.http");
        let response = HttpResponse { status: "200 OK".into(), success: true, protocol: "HTTP/1.1".into(), headers: vec![], body: "{}".into(), millis: 1, size: 2, binary: None };
        assert_eq!(save_body(&file, "out/r.json", false, &response).unwrap(), dir.join("out/r.json"));
        assert_eq!(save_body(&file, "out/r.json", false, &response).unwrap(), dir.join("out/r-1.json"));
        assert_eq!(save_body(&file, "out/r.json", true, &response).unwrap(), dir.join("out/r.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
