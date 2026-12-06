//! The HTTP Client window, as in Rider: the requests sent from .http files (REST and gRPC),
//! kept per solution, and for the selected one its status, time, size, headers, body, the
//! tests and logs of its response handler and the request as sent. Also the environment chosen
//! for each .http file, `client.global` variables, cookie jars, "Run all requests in file",
//! and the gRPC requests made from a .proto file's rpcs.

use super::app::{App, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::httpfile::{self, HttpFile, HttpResponse, ResolvedRequest};
use crate::core::httphistory::{self, Filter, Record};
use crate::core::i18n::{tr, trf};
use crate::core::httprun::{self, CookieJar, Exchange, ExchangeInput, Named};
use crate::core::httpscript::ScriptOutput;
use crate::core::process::CancelToken;
use crate::core::sdk::{MissingResource, ResourceKind};
use egui::{Align, Align2, Color32, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Work done off the UI thread, applied to the app.
pub type HttpApply = Box<dyn FnOnce(&mut App) + Send>;

pub(super) fn send(tx: &crossbeam_channel::Sender<Msg>, ctx: &egui::Context, apply: impl FnOnce(&mut App) + Send + 'static) {
    let _ = tx.send(Msg::Http(Box::new(apply)));
    ctx.request_repaint();
}

/// What the list shows of a finished exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub status: String,
    pub success: bool,
    /// Successful and no test failed.
    pub passed: bool,
    pub millis: u128,
    pub size: usize,
    /// (passed, total) tests of the response handler.
    pub tests: (usize, usize),
}

/// The whole exchange, for the details (read back from disk for older entries).
#[derive(Debug, Clone)]
pub struct Details {
    pub request: Option<ResolvedRequest>,
    pub result: Result<HttpResponse, String>,
    pub script: ScriptOutput,
    pub saved: Option<PathBuf>,
    /// The body was cut in the history.
    pub cut: bool,
}

/// A request sent, and its response once it came.
pub struct HttpEntry {
    pub id: u64,
    /// Its id in the persisted history.
    pub stored: Option<i64>,
    pub title: String,
    pub method: String,
    /// The address, variables replaced once sent.
    pub url: String,
    pub file: PathBuf,
    /// 0-based line of the request in its file.
    pub line: usize,
    /// Unix milliseconds.
    pub time: i64,
    /// Set while it runs.
    pub started: Option<Instant>,
    pub summary: Option<Summary>,
    pub details: Option<Arc<Details>>,
    loading: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum HttpTab {
    #[default]
    Body,
    Headers,
    Tests,
    Log,
    Request,
}

/// "Run all requests in file" in progress.
pub struct RunAll {
    pub id: u64,
    pub file: PathBuf,
    pub total: usize,
    pub done: usize,
    pub passed: usize,
    pub started: Instant,
    pub cancel: CancelToken,
}

/// The result of the last "Run all".
#[derive(Debug, Clone)]
pub struct RunSummary {
    pub file: PathBuf,
    pub total: usize,
    pub sent: usize,
    pub passed: usize,
    pub seconds: f32,
    pub stopped: bool,
}

#[derive(Default)]
pub struct HttpView {
    /// Newest first: this session's requests, then the persisted ones.
    pub history: Vec<HttpEntry>,
    pub selected: Option<u64>,
    next_id: Arc<AtomicU64>,
    /// The environment chosen for each .http file.
    pub environments: HashMap<PathBuf, String>,
    /// The environments of an .http file, read again every few seconds.
    names: HashMap<PathBuf, (Instant, Vec<String>)>,
    pub tab: HttpTab,
    /// `client.global` variables, for this session.
    pub globals: Vec<(String, String)>,
    /// One cookie jar per environment ("" without one).
    jars: Arc<Mutex<HashMap<String, CookieJar>>>,
    /// The last exchange of each named request, per file.
    named: HashMap<(PathBuf, String), Named>,
    pub run: Option<RunAll>,
    pub last_run: Option<RunSummary>,
    /// "Run all" stops at the first failure.
    pub stop_on_failure: bool,
    /// The solution whose persisted history is in the list.
    loaded_for: Option<String>,
    pub filter: Filter,
    /// An entry marked to be compared with the next one chosen.
    compare_with: Option<u64>,
    /// Two entries whose bodies are compared in the details.
    pub comparing: Option<(u64, u64)>,
    /// "Paste cURL" or "Import OpenAPI" open.
    pub dialog: Option<HttpDialog>,
}

pub enum HttpDialog {
    /// A cURL command to add as a request to `target` (an .http file).
    Curl { text: String, target: PathBuf },
    /// A Swagger / OpenAPI document: a file or an address.
    OpenApi { source: String, error: Option<String>, busy: bool },
}

/// Entries kept in the list (older ones stay on disk).
const HISTORY: usize = 500;

fn method_color(th: &Theme, method: &str) -> Color32 {
    match method {
        "GET" => th.c.success,
        "POST" => th.c.warning,
        "PUT" | "PATCH" => th.c.primary,
        "DELETE" => th.c.error,
        "GRPC" => th.c.tertiary,
        _ => th.c.secondary,
    }
}

pub(super) fn format_size(bytes: usize) -> String {
    if bytes < 1024 { trf("{0} B", &[&bytes.to_string()]) } else if bytes < 1024 * 1024 { trf("{0} KB", &[&format!("{:.1}", bytes as f64 / 1024.0)]) } else { trf("{0} MB", &[&format!("{:.1}", bytes as f64 / 1024.0 / 1024.0)]) }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// "14:03:22" today, "12 Mar 14:03" before.
fn format_time(ms: i64) -> String {
    let secs = ms / 1000;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let clock = format!("{:02}:{:02}:{:02}", rest / 3600, rest % 3600 / 60, rest % 60);
    if days == now_ms() / 1000 / 86_400 {
        return clock;
    }
    let z = days + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(m - 1).clamp(0, 11) as usize];
    format!("{d} {month} {}", &clock[..5])
}

fn summary_of(exchange: &Exchange) -> Summary {
    let (status, success, millis, size) = match &exchange.result {
        Ok(r) => (r.status.clone(), r.success, r.millis, r.size),
        Err(_) => ("Failed".to_string(), false, 0, 0),
    };
    let total = exchange.script.tests.len();
    Summary { status, success, passed: exchange.passed(), millis, size, tests: (total - exchange.script.failed_tests(), total) }
}

/// The requests to send before one, so that its `{{name.response…}}` variables resolve: the
/// named requests of the file it uses that were not sent yet (and theirs), in file order.
fn dependencies(file: &HttpFile, index: usize, sent: &dyn Fn(&str) -> bool) -> Vec<usize> {
    let mut wanted: Vec<usize> = Vec::new();
    let mut stack = vec![index];
    while let Some(at) = stack.pop() {
        for name in httpfile::referenced_requests(&file.requests[at]) {
            if sent(&name) {
                continue;
            }
            if let Some(found) = file.requests.iter().position(|r| r.name.as_deref() == Some(name.as_str())) {
                if found != index && !wanted.contains(&found) {
                    wanted.push(found);
                    stack.push(found);
                }
            }
        }
    }
    wanted.sort();
    wanted
}

impl App {
    /// The environments of http-client.env.json for an .http file (cached a few seconds).
    pub(super) fn http_environment_names(&mut self, path: &Path) -> Vec<String> {
        let fresh = self.http.names.get(path).is_some_and(|(at, _)| at.elapsed().as_secs() < 3);
        if !fresh {
            let root = self.solution.as_ref().map(|s| s.root.clone());
            let names = httpfile::environments(path, root.as_deref()).into_iter().map(|(n, _)| n).collect();
            self.http.names.insert(path.to_path_buf(), (Instant::now(), names));
        }
        self.http.names.get(path).map(|(_, n)| n.clone()).unwrap_or_default()
    }

    /// The text of a file: the editor's when it is open.
    pub(super) fn current_text(&self, path: &Path) -> Option<String> {
        match self.docs.iter().find(|d| crate::core::paths::same_path(&d.path, path)) {
            Some(doc) => Some(doc.buffer.text()),
            None => std::fs::read_to_string(path).ok(),
        }
    }

    /// The key of the persisted history: the solution, or the folder of the file.
    fn http_history_key(&self, file: &Path) -> String {
        match &self.solution {
            Some(solution) => solution.path.to_string_lossy().to_string(),
            None => file.parent().unwrap_or(file).to_string_lossy().to_string(),
        }
    }

    fn http_cap_mb(&self) -> u64 {
        self.db.setting(KEY_HISTORY_CAP).and_then(|v| v.parse().ok()).unwrap_or(httphistory::DEFAULT_CAP_MB)
    }

    /// The environment of an .http file, by name ("" for none) and values.
    fn http_environment(&self, path: &Path) -> (String, Vec<(String, String)>) {
        let root = self.solution.as_ref().map(|s| s.root.clone()).or_else(|| path.parent().map(Path::to_path_buf));
        let name = self.http.environments.get(path).cloned().unwrap_or_default();
        let values = if name.is_empty() { Vec::new() } else { httpfile::environments(path, root.as_deref()).into_iter().find(|(n, _)| *n == name).map(|(_, v)| v).unwrap_or_default() };
        (name, values)
    }

    /// grpcurl is needed and missing: offer to download it.
    fn http_needs_grpcurl(&mut self) -> bool {
        if crate::core::toolchain::grpcurl_executable(&self.paths).is_some() {
            return false;
        }
        let resource = MissingResource {
            kind: ResourceKind::Grpcurl,
            id: "grpcurl".into(),
            title: "grpcurl".into(),
            reason: tr("Sends the gRPC requests of .http files. Open-source (MIT), downloaded from GitHub into workspace/tools.").into(),
        };
        self.dialog = Some(super::dialogs::Dialog::resources(&[resource]));
        true
    }

    /// Sends the request of an .http file's line (0-based) and shows it in the HTTP Client. The
    /// named requests it uses (`{{login.response.body.$.token}}`) are sent first if needed.
    pub(super) fn send_http_request(&mut self, path: &Path, line: usize) {
        // The run icon of an endpoint in C# code.
        if path.extension().is_some_and(|e| e == "cs") {
            self.send_endpoint_at(path, line);
            return;
        }
        let Some(text) = self.current_text(path) else { return };
        let file = httpfile::parse(&text);
        let Some(index) = file.requests.iter().position(|r| r.lines.contains(&line)) else {
            self.toast("No request here: put the caret on a request (GET https://…).", None);
            return;
        };
        let named = &self.http.named;
        let mut order = dependencies(&file, index, &|name| named.contains_key(&(path.to_path_buf(), name.to_string())));
        order.push(index);
        if order.iter().any(|i| file.requests[*i].is_grpc()) && self.http_needs_grpcurl() {
            return;
        }
        self.http_run_sequence(path, file, order, false);
    }

    /// "Run all requests in file": one after another, in the file's order.
    pub(super) fn run_all_http_requests(&mut self, path: &Path) {
        if self.http.run.is_some() {
            self.toast("Requests are already running: stop them first.", None);
            return;
        }
        let Some(text) = self.current_text(path) else { return };
        let file = httpfile::parse(&text);
        if file.requests.is_empty() {
            self.toast("This file has no request.", None);
            return;
        }
        if file.requests.iter().any(|r| r.is_grpc()) && self.http_needs_grpcurl() {
            return;
        }
        let order: Vec<usize> = (0..file.requests.len()).collect();
        self.http_run_sequence(path, file, order, true);
    }

    pub(super) fn stop_http_run(&mut self) {
        if let Some(run) = &self.http.run {
            run.cancel.cancel();
        }
    }

    /// Sends requests of a file in order on a worker thread; each one sees the globals and
    /// named responses the previous ones left.
    fn http_run_sequence(&mut self, path: &Path, file: HttpFile, order: Vec<usize>, run_all: bool) {
        let root = self.solution.as_ref().map(|s| s.root.clone()).or_else(|| path.parent().map(Path::to_path_buf));
        let (environment_name, environment) = self.http_environment(path);
        let base = ExchangeInput {
            request: file.requests[order[0]].clone(),
            http_file: path.to_path_buf(),
            file_variables: file.variables.clone(),
            environment,
            globals: self.http.globals.clone(),
            named: self.http.named.iter().filter(|((f, _), _)| f == path).map(|((_, n), v)| (n.clone(), v.clone())).collect(),
            grpcurl: crate::core::toolchain::grpcurl_executable(&self.paths),
            root,
        };
        let cancel = CancelToken::new();
        let run_id = self.http.next_id.fetch_add(1, Ordering::Relaxed) + 1_000_000;
        if run_all {
            self.http.run = Some(RunAll { id: run_id, file: path.to_path_buf(), total: order.len(), done: 0, passed: 0, started: Instant::now(), cancel: cancel.clone() });
            self.http.last_run = None;
        }
        self.show_tool(Tool::Http);
        let (next_id, jars, stop_on_failure) = (self.http.next_id.clone(), self.http.jars.clone(), self.http.stop_on_failure && run_all);
        let path = path.to_path_buf();
        self.spawn(move |tx, ctx| {
            let mut input = base;
            let mut sent = 0;
            let mut stopped = false;
            for index in order {
                if cancel.is_cancelled() {
                    stopped = true;
                    break;
                }
                let request = file.requests[index].clone();
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let entry = HttpEntry {
                    id,
                    stored: None,
                    title: request.title(),
                    method: request.method.clone(),
                    url: request.url.clone(),
                    file: path.clone(),
                    line: request.line,
                    time: now_ms(),
                    started: Some(Instant::now()),
                    summary: None,
                    details: None,
                    loading: false,
                };
                send(tx, ctx, move |app| app.http_started(entry));
                input.request = request.clone();
                let mut jar = jars.lock().unwrap_or_else(|p| p.into_inner()).get(&environment_name).cloned().unwrap_or_default();
                let exchange = httprun::exchange(&input, Some(&mut jar));
                if !request.no_cookie_jar {
                    jars.lock().unwrap_or_else(|p| p.into_inner()).insert(environment_name.clone(), jar);
                }
                httprun::apply_globals(&mut input.globals, &exchange.script.globals);
                if let (Some(name), Some(resolved), Ok(response)) = (&request.name, &exchange.request, &exchange.result) {
                    input.named.insert(name.clone(), Named { request: resolved.clone(), response: response.clone() });
                }
                sent += 1;
                let passed = exchange.passed();
                let (file_path, name) = (path.clone(), request.name.clone());
                send(tx, ctx, move |app| app.http_finished(id, file_path, name, exchange, run_all.then_some(run_id)));
                if !passed && stop_on_failure {
                    stopped = true;
                    break;
                }
            }
            if run_all {
                send(tx, ctx, move |app| app.http_run_finished(run_id, sent, stopped || cancel.is_cancelled()));
            }
        });
    }

    fn http_started(&mut self, entry: HttpEntry) {
        self.http.selected = Some(entry.id);
        self.http.comparing = None;
        self.http.history.insert(0, entry);
        self.http.history.truncate(HISTORY);
    }

    fn http_finished(&mut self, id: u64, file: PathBuf, name: Option<String>, exchange: Exchange, run: Option<u64>) {
        httprun::apply_globals(&mut self.http.globals, &exchange.script.globals);
        if let (Some(name), Some(request), Ok(response)) = (&name, &exchange.request, &exchange.result) {
            self.http.named.insert((file.clone(), name.clone()), Named { request: request.clone(), response: response.clone() });
        }
        let summary = summary_of(&exchange);
        if let Some(state) = self.http.run.as_mut().filter(|r| Some(r.id) == run) {
            state.done += 1;
            state.passed += usize::from(summary.passed);
        }
        let Some(entry) = self.http.history.iter_mut().find(|e| e.id == id) else { return };
        if let Some(request) = &exchange.request {
            entry.url = request.url.clone();
        }
        entry.started = None;
        let record = Record::new(&entry.title, &entry.file, entry.line, entry.time, exchange.request.as_ref(), &exchange.result, &exchange.script);
        entry.summary = Some(summary);
        entry.details = Some(Arc::new(Details { request: exchange.request, result: exchange.result, script: exchange.script, saved: exchange.saved.clone(), cut: false }));
        if let Some(saved) = exchange.saved {
            self.toast(trf("Response saved to {0}", &[&saved.display().to_string()]), None);
            self.explorer.refresh();
        }
        // Persisted off the UI thread.
        let (db, root, key, cap) = (self.db.clone(), self.paths.root.clone(), self.http_history_key(&file), self.http_cap_mb());
        self.spawn(move |tx, ctx| {
            if let Ok(stored) = httphistory::add(&db, &root, &key, &record, cap) {
                send(tx, ctx, move |app| {
                    if let Some(entry) = app.http.history.iter_mut().find(|e| e.id == id) {
                        entry.stored = Some(stored);
                    }
                });
            }
        });
    }

    fn http_run_finished(&mut self, run_id: u64, sent: usize, stopped: bool) {
        let Some(run) = self.http.run.take_if(|r| r.id == run_id) else { return };
        let summary = RunSummary { file: run.file, total: run.total, sent, passed: run.passed, seconds: run.started.elapsed().as_secs_f32(), stopped };
        let failed = summary.sent - summary.passed;
        let text = trf("Run all: {0} of {1} request(s) sent, {2} passed, {3} failed.", &[&summary.sent.to_string(), &summary.total.to_string(), &summary.passed.to_string(), &failed.to_string()]);
        self.toast(text, if failed > 0 { Some(crate::core::build::Severity::Warning) } else { None });
        self.http.last_run = Some(summary);
    }

    /// The persisted history of the solution, read once.
    fn http_load_history(&mut self) {
        let key = match &self.solution {
            Some(solution) => solution.path.to_string_lossy().to_string(),
            None => return,
        };
        if self.http.loaded_for.as_deref() == Some(key.as_str()) {
            return;
        }
        self.http.loaded_for = Some(key.clone());
        let (db, next_id) = (self.db.clone(), self.http.next_id.clone());
        self.spawn(move |tx, ctx| {
            let rows = httphistory::list(&db, &key, HISTORY);
            send(tx, ctx, move |app| {
                // Entries of another solution go; this session's stay first.
                app.http.history.retain(|e| e.stored.is_none() || e.started.is_some());
                for row in rows {
                    if app.http.history.iter().any(|e| e.stored == Some(row.id)) {
                        continue;
                    }
                    app.http.history.push(HttpEntry {
                        id: next_id.fetch_add(1, Ordering::Relaxed),
                        stored: Some(row.id),
                        title: row.title,
                        method: row.method,
                        url: row.url,
                        file: PathBuf::from(row.file),
                        line: row.line,
                        time: row.time,
                        started: None,
                        summary: Some(Summary { status: row.status, success: row.success, passed: row.passed, millis: row.millis.max(0) as u128, size: row.size.max(0) as usize, tests: (0, 0) }),
                        details: None,
                        loading: false,
                    });
                }
                app.http.history.truncate(HISTORY);
            });
        });
    }

    /// Reads an older entry's exchange from disk.
    fn http_load_details(&mut self, id: u64) {
        let Some(file) = self.http.history.iter().find(|e| e.id == id).map(|e| e.file.clone()) else { return };
        let key = self.http_history_key(&file);
        let Some(entry) = self.http.history.iter_mut().find(|e| e.id == id) else { return };
        let Some(stored) = entry.stored.filter(|_| entry.details.is_none() && !entry.loading && entry.started.is_none()) else { return };
        entry.loading = true;
        let root = self.paths.root.clone();
        self.spawn(move |tx, ctx| {
            let record = httphistory::load(&root, &key, stored);
            send(tx, ctx, move |app| {
                let Some(entry) = app.http.history.iter_mut().find(|e| e.id == id) else { return };
                entry.loading = false;
                entry.details = Some(Arc::new(match record {
                    Some(record) => {
                        if let Some(summary) = &mut entry.summary {
                            let total = record.tests.len();
                            summary.tests = (record.tests.iter().filter(|t| t.1).count(), total);
                        }
                        Details { request: Some(record.request()), result: record.response(), script: record.script(), saved: None, cut: record.cut }
                    }
                    None => Details { request: None, result: Err(tr("This entry of the history could not be read.").into()), script: ScriptOutput::default(), saved: None, cut: false },
                }));
            });
        });
    }

    pub(super) fn clear_http_history(&mut self) {
        let keys: Vec<String> = match &self.solution {
            Some(solution) => vec![solution.path.to_string_lossy().to_string()],
            None => Vec::new(),
        };
        let mut folders: Vec<String> = self.http.history.iter().map(|e| self.http_history_key(&e.file)).collect();
        folders.extend(keys);
        folders.sort();
        folders.dedup();
        self.http.history.retain(|e| e.started.is_some());
        self.http.selected = None;
        self.http.comparing = None;
        self.http.last_run = None;
        let (db, root) = (self.db.clone(), self.paths.root.clone());
        self.spawn(move |_, _| {
            for key in folders {
                httphistory::clear(&db, &root, &key);
            }
        });
    }

    /// "Send again": the request of the file when it is still there, otherwise the request as
    /// it was sent.
    fn http_resend(&mut self, id: u64) {
        let Some(entry) = self.http.history.iter().find(|e| e.id == id) else { return };
        let (file, line, title) = (entry.file.clone(), entry.line, entry.title.clone());
        let still_there = self.current_text(&file).map(|t| httpfile::parse(&t)).and_then(|f| f.requests.into_iter().find(|r| r.line == line)).is_some_and(|r| r.title() == title || r.method == entry.method);
        if still_there {
            self.send_http_request(&file, line);
            return;
        }
        let Some(request) = entry.details.as_ref().and_then(|d| d.request.clone()) else {
            self.toast("The request is no longer in its file.", None);
            return;
        };
        let scratch = self.http_scratch(&title, &request);
        if let Some(path) = scratch {
            self.send_http_request(&path, 0);
        }
    }

    /// The request as an .http file of its own in `workspace/scratches`.
    fn http_scratch(&mut self, title: &str, request: &ResolvedRequest) -> Option<PathBuf> {
        let dir = self.paths.root.join("scratches");
        let name: String = title.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect::<String>().trim_matches('-').chars().take(40).collect();
        let name = if name.is_empty() { "request".to_string() } else { name };
        let path = (1..1000).map(|n| dir.join(if n == 1 { format!("{name}.http") } else { format!("{name}-{n}.http") })).find(|p| !p.exists())?;
        let text = format!("### {title}\n{}\n", request.summary().trim_end());
        if let Err(error) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, text)) {
            self.error(trf("{0} could not be written: {1}", &[&path.display().to_string(), &error.to_string()]));
            return None;
        }
        Some(path)
    }

    /// A .proto rpc's run icon: a gRPC request for it, added to the project's .http file (made
    /// if needed), with a JSON body to fill.
    pub(super) fn new_grpc_request(&mut self, proto: &Path, line: usize) {
        let Some(text) = self.current_text(proto) else { return };
        let outline = crate::core::proto::outline(&text);
        let Some((service, method, input, _)) = outline.methods.iter().find(|(.., l)| *l == line).cloned() else { return };
        let full_service = match &outline.package {
            Some(package) => format!("{package}.{service}"),
            None => service.clone(),
        };
        // The project the .proto belongs to: its .http file, and its address from launchSettings.
        let project = self.solution.as_ref().and_then(|s| s.projects.iter().filter(|p| proto.starts_with(p.dir())).max_by_key(|p| p.dir().components().count()).cloned());
        let address = project
            .as_ref()
            .and_then(|p| crate::core::runconfig::launch_profiles(&p.path).into_iter().find_map(|profile| profile.application_url))
            .and_then(|urls| {
                let urls: Vec<&str> = urls.split(';').map(str::trim).collect();
                let url = urls.iter().find(|u| u.starts_with("http://")).or(urls.first()).copied()?;
                Some(match url.strip_prefix("https://") {
                    Some(rest) => format!("grpcs://{}", rest.trim_end_matches('/')),
                    None => url.trim_start_matches("http://").trim_end_matches('/').to_string(),
                })
            })
            .unwrap_or_else(|| "localhost:5000".into());
        let target = match &project {
            Some(project) => project.dir().join(format!("{}.http", project.name)),
            None => proto.with_file_name("requests.http"),
        };
        let body = crate::core::proto::json_template(&outline, &input, 0);
        let block = format!("### {service}.{method}\nGRPC {address}/{full_service}/{method}\n\n{body}\n");
        let request_line = format!("GRPC {address}/{full_service}/{method}");
        if self.append_to_http_file(&target, &block, &request_line) {
            self.toast(trf("gRPC request for {0} added to {1}. Send it with its run icon or Ctrl+Enter.", &[&format!("{service}.{method}"), &target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]), None);
        }
    }

    /// Adds a block of requests at the end of an .http file (open or not, made if needed),
    /// opens it and puts the caret on the last line that starts with `caret_on`.
    pub(super) fn append_to_http_file(&mut self, target: &Path, block: &str, caret_on: &str) -> bool {
        let open = self.docs.iter().position(|d| crate::core::paths::same_path(&d.path, target));
        match open {
            Some(index) => {
                let doc = &mut self.docs[index];
                let end = doc.buffer.len_chars();
                let text = doc.buffer.text();
                let separator = if text.is_empty() || text.ends_with("\n\n") { "" } else if text.ends_with('\n') { "\n" } else { "\n\n" };
                doc.goto_char_range(end..end);
                doc.insert(&format!("{separator}{block}"), false);
            }
            None => {
                let existing = std::fs::read_to_string(target).unwrap_or_default();
                let separator = if existing.is_empty() || existing.ends_with("\n\n") { "" } else if existing.ends_with('\n') { "\n" } else { "\n\n" };
                if let Some(parent) = target.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(error) = std::fs::write(target, format!("{existing}{separator}{block}")) {
                    self.error(trf("{0} could not be written: {1}", &[&target.display().to_string(), &error.to_string()]));
                    return false;
                }
                self.explorer.refresh();
            }
        }
        if self.open_file(target) {
            if let Some(doc) = self.active_doc() {
                let text = doc.buffer.text();
                let line = text.lines().enumerate().filter(|(_, l)| l.starts_with(caret_on)).map(|(i, _)| i).last().unwrap_or(0);
                doc.goto(line + 1, 0, 0);
            }
        }
        true
    }

    /// A first .http file for the solution, with an example of each kind of request.
    fn create_http_file(&mut self) {
        let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else { return };
        let path = root.join("requests.http");
        if !path.exists() {
            let sample = "@host = http://localhost:5000\n\n### A GET request, with tests\nGET {{host}}/\nAccept: application/json\n\n> {%\n    client.test(\"Request executed successfully\", function () {\n        client.assert(response.status === 200, \"Response status is not 200\");\n    });\n%}\n\n### A POST request with a JSON body\nPOST {{host}}/items\nContent-Type: application/json\n\n{\n  \"id\": \"{{$uuid}}\",\n  \"name\": \"Example\"\n}\n\n### A gRPC request (package.Service/Method)\nGRPC localhost:5000/greet.Greeter/SayHello\n\n{\n  \"name\": \"World\"\n}\n";
            if let Err(error) = std::fs::write(&path, sample) {
                self.error(trf("{0} could not be written: {1}", &[&path.display().to_string(), &error.to_string()]));
                return;
            }
            self.explorer.refresh();
        }
        self.open_file(&path);
    }

    /// The chips of an .http file's editor bar after "Send": a menu (cURL, OpenAPI) and
    /// "Run all".
    pub(super) fn http_editor_bar(&mut self, ui: &mut Ui, th: &Theme, path: &Path) {
        let response = widgets::icon_button(ui, th, icons::MORE_VERT, "cURL and OpenAPI");
        egui::Popup::menu(&response).show(|ui| {
            ui.set_min_width(240.0);
            if widgets::menu_item(ui, th, icons::CONTENT_PASTE, "Paste cURL as a request…", "", true) {
                self.open_paste_curl(Some(path.to_path_buf()));
            }
            if widgets::menu_item(ui, th, icons::TERMINAL, "Copy the request as cURL", "", true) {
                self.copy_request_as_curl(path);
            }
            if widgets::menu_item(ui, th, icons::FILE_OPEN, "Import OpenAPI…", "", true) {
                self.http.dialog = Some(HttpDialog::OpenApi { source: String::new(), error: None, busy: false });
            }
        });
        let running = self.http.run.as_ref().is_some_and(|r| crate::core::paths::same_path(&r.file, path));
        if running {
            if widgets::chip(ui, th, Some(icons::STOP), "Stop", true).on_hover_text(tr("Stop running the requests of the file")).clicked() {
                self.stop_http_run();
            }
        } else if widgets::chip(ui, th, Some(icons::PLAYLIST_PLAY), "Run all", false).on_hover_text(tr("Send every request of the file, one after another")).clicked() {
            self.run_all_http_requests(path);
        }
    }

    /// "Paste cURL": the dialog, filled with the clipboard when it holds a command. Without a
    /// target the request goes to the active .http file, or a scratch one.
    pub(super) fn open_paste_curl(&mut self, target: Option<PathBuf>) {
        let target = target
            .or_else(|| self.docs.get(self.active).filter(|d| d.language == crate::core::syntax::Language::Http).map(|d| d.path.clone()))
            .unwrap_or_else(|| self.paths.root.join("scratches").join("requests.http"));
        let clipboard = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
        let text = if clipboard.trim_start().starts_with("curl") { clipboard } else { String::new() };
        self.http.dialog = Some(HttpDialog::Curl { text, target });
    }

    /// The request under the caret as a cURL command, its variables replaced when they are known.
    fn copy_request_as_curl(&mut self, path: &Path) {
        let Some(text) = self.current_text(path) else { return };
        let line = self.docs.iter().find(|d| crate::core::paths::same_path(&d.path, path)).map(|d| d.caret_line_col().0).unwrap_or(0);
        let file = httpfile::parse(&text);
        let Some(request) = httpfile::request_at(&file, line).cloned() else {
            self.toast("No request here: put the caret on a request.", None);
            return;
        };
        let (_, environment) = self.http_environment(path);
        let named: HashMap<String, Named> = self.http.named.iter().filter(|((f, _), _)| f == path).map(|((_, n), v)| (n.clone(), v.clone())).collect();
        let globals = self.http.globals.clone();
        let lookup = |name: &str| -> Option<String> {
            let find = |list: &[(String, String)]| list.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone());
            find(&file.variables).or_else(|| find(&globals)).or_else(|| find(&environment)).or_else(|| {
                let (request_name, rest) = name.split_once('.')?;
                let named = named.get(request_name)?;
                httpfile::request_variable(rest, &named.request, &named.response)
            })
        };
        let (resolved, complete) = match httpfile::resolve_with(&request, path, &lookup) {
            Ok(resolved) => (resolved, true),
            Err(_) => (ResolvedRequest { method: request.method.clone(), url: request.url.clone(), headers: request.headers.clone(), body: request.body.clone(), bytes: None }, false),
        };
        self.ctx.copy_text(crate::core::curl::to_curl(&resolved));
        self.toast(if complete { "Copied as a cURL command." } else { "Copied as a cURL command; some {{variables}} are unknown and stay as they are." }, None);
    }

    /// Reads an OpenAPI document (a file or an address) and writes its .http file.
    fn import_openapi(&mut self, source: String) {
        let source = source.trim().trim_matches('"').to_string();
        let is_url = source.starts_with("http://") || source.starts_with("https://");
        let solution_root = self.solution.as_ref().map(|s| s.root.clone());
        let scratches = self.paths.root.join("scratches");
        self.spawn(move |tx, ctx| {
            let result = (|| -> Result<PathBuf, String> {
                let text = if is_url {
                    let request = ResolvedRequest { method: "GET".into(), url: source.clone(), headers: vec![("Accept".into(), "application/json, application/yaml, */*".into())], ..Default::default() };
                    let response = httpfile::send(&request)?;
                    if !response.status.starts_with('2') {
                        return Err(trf("{0} answered {1}.", &[&source, &response.status]));
                    }
                    response.body
                } else {
                    std::fs::read_to_string(&source).map_err(|e| trf("{0} could not be read: {1}", &[&source, &e.to_string()]))?
                };
                let document = crate::core::openapi::read_document(&text)?;
                let http = crate::core::openapi::to_http(&document, is_url.then_some(source.as_str()))?;
                let (dir, stem) = if is_url {
                    let title = document.pointer("/info/title").and_then(|t| t.as_str()).unwrap_or("api");
                    let stem: String = title.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect::<String>().trim_matches('-').to_string();
                    (solution_root.unwrap_or(scratches), if stem.is_empty() { "api".to_string() } else { stem })
                } else {
                    let path = Path::new(&source);
                    (path.parent().unwrap_or(Path::new(".")).to_path_buf(), path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "api".into()))
                };
                let target = (1..1000).map(|n| dir.join(if n == 1 { format!("{stem}.http") } else { format!("{stem}-{n}.http") })).find(|p| !p.exists()).ok_or(tr("No free file name."))?;
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                std::fs::write(&target, http).map_err(|e| trf("{0} could not be written: {1}", &[&target.display().to_string(), &e.to_string()]))?;
                Ok(target)
            })();
            send(tx, ctx, move |app| match result {
                Ok(target) => {
                    app.http.dialog = None;
                    app.explorer.refresh();
                    app.open_file(&target);
                    let count = app.current_text(&target).map(|t| httpfile::parse(&t).requests.len()).unwrap_or(0);
                    app.toast(trf("{0} request(s) written to {1}. Choose the values of the @variables at the top.", &[&count.to_string(), &target.display().to_string()]), None);
                }
                Err(error) => {
                    if let Some(HttpDialog::OpenApi { error: slot, busy, .. }) = &mut app.http.dialog {
                        *slot = Some(error);
                        *busy = false;
                    } else {
                        app.error(error);
                    }
                }
            });
        });
    }

    /// The "Paste cURL" and "Import OpenAPI" dialogs.
    pub(super) fn http_dialog_ui(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.http.dialog.take() else { return };
        let th = self.th.clone();
        let c = th.c;
        let mut keep = true;
        let mut add_curl: Option<(String, PathBuf)> = None;
        let mut import: Option<String> = None;
        let modal = egui::Modal::new(egui::Id::unique("http-dialog")).frame(widgets::dialog_frame(&th)).backdrop_color(Theme::alpha(Color32::BLACK, if th.dark { 0.6 } else { 0.4 })).show(ui.ctx(), |ui| {
            ui.set_width(560.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            match &mut dialog {
                HttpDialog::Curl { text, target } => {
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::CONTENT_PASTE, 22.0, c.primary);
                        widgets::text(ui, "Paste cURL", widgets::title(), c.on_surface);
                    });
                    widgets::text(ui, trf("The command becomes a request at the end of {0}.", &[&target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]), widgets::small(), c.on_surface_variant);
                    egui::ScrollArea::vertical().id_salt("curl-text").max_height(160.0).show(ui, |ui| {
                        ui.add(egui::TextEdit::multiline(text).font(widgets::mono(12.0)).desired_rows(6).desired_width(f32::INFINITY).hint_text("curl 'https://api.example.com/items' -H 'accept: application/json'"));
                    });
                    let parsed = if text.trim().is_empty() { None } else { Some(crate::core::curl::parse(text)) };
                    match &parsed {
                        Some(Ok(request)) => {
                            widgets::section(ui, &th, "Request");
                            egui::ScrollArea::vertical().id_salt("curl-preview").max_height(160.0).show(ui, |ui| {
                                ui.add(egui::Label::new(egui::RichText::new(request.to_http(None)).font(widgets::mono(12.0)).color(c.on_surface_variant)).wrap());
                            });
                        }
                        Some(Err(error)) => {
                            widgets::text(ui, error, widgets::small(), c.error);
                        }
                        None => {}
                    }
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_enabled_ui(matches!(parsed, Some(Ok(_))), |ui| {
                                if widgets::button(ui, &th, widgets::Btn::Filled, Some(icons::ADD), "Add the request").clicked() {
                                    add_curl = Some((text.clone(), target.clone()));
                                }
                            });
                            if widgets::button(ui, &th, widgets::Btn::Text, None, "Cancel").clicked() {
                                keep = false;
                            }
                        });
                    });
                }
                HttpDialog::OpenApi { source, error, busy } => {
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::FILE_OPEN, 22.0, c.primary);
                        widgets::text(ui, "Import OpenAPI", widgets::title(), c.on_surface);
                    });
                    widgets::text(ui, "A Swagger 2 or OpenAPI 3 document (JSON or YAML), on disk or at an address: one request per operation, grouped by tag, in a new .http file.", widgets::small(), c.on_surface_variant);
                    ui.horizontal(|ui| {
                        let response = widgets::text_field(ui, &th, source, "swagger.json, openapi.yaml or https://…/openapi.json", Some(icons::PUBLIC), ui.available_width() - 110.0, false);
                        if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !source.trim().is_empty() {
                            import = Some(source.clone());
                        }
                        if widgets::button(ui, &th, widgets::Btn::Tonal, Some(icons::FOLDER_OPEN), "Browse…").clicked() {
                            if let Some(file) = rfd::FileDialog::new().set_title(tr("OpenAPI document")).add_filter("OpenAPI / Swagger", &["json", "yaml", "yml"]).add_filter(tr("All files"), &["*"]).pick_file() {
                                *source = file.display().to_string();
                            }
                        }
                    });
                    if let Some(error) = error {
                        ui.add(egui::Label::new(egui::RichText::new(error.as_str()).font(widgets::small()).color(c.error)).wrap());
                    }
                    ui.horizontal(|ui| {
                        if *busy {
                            ui.spinner();
                            widgets::text(ui, "Reading the document…", widgets::small(), c.on_surface_variant);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_enabled_ui(!*busy && !source.trim().is_empty(), |ui| {
                                if widgets::button(ui, &th, widgets::Btn::Filled, Some(icons::DOWNLOAD), "Import").clicked() {
                                    import = Some(source.clone());
                                }
                            });
                            if widgets::button(ui, &th, widgets::Btn::Text, None, "Cancel").clicked() {
                                keep = false;
                            }
                        });
                    });
                }
            }
        });
        if modal.should_close() {
            keep = false;
        }
        if let Some(source) = import {
            if let HttpDialog::OpenApi { busy, error, .. } = &mut dialog {
                *busy = true;
                *error = None;
            }
            self.import_openapi(source);
        }
        if let Some((text, target)) = add_curl {
            keep = false;
            if let Ok(request) = crate::core::curl::parse(&text) {
                let title = format!("{} {}", request.method, httphistory::host_of(&request.url));
                let block = request.to_http(Some(&title));
                let caret = format!("{} {}", request.method, request.url);
                if self.append_to_http_file(&target, &block, &caret) {
                    self.toast("Request added: send it with its run icon or Ctrl+Enter.", None);
                }
            }
        }
        if keep {
            self.http.dialog = Some(dialog);
        }
    }

    // ------------------------------------------------------------------------- UI

    pub(super) fn http_panel(&mut self, ui: &mut Ui) {
        self.http_load_history();
        let th = self.th.clone();
        let c = th.c;
        let full = ui.available_rect_before_wrap();
        if self.http.history.is_empty() && self.http.run.is_none() {
            ui.vertical_centered(|ui| {
                ui.add_space((full.height() * 0.22).max(8.0));
                widgets::icon(ui, icons::API, 36.0, c.outline);
                ui.add_space(4.0);
                widgets::text(ui, "No request sent yet", widgets::title(), c.on_surface);
                widgets::text(ui, "In an .http file, send a request with the run icon next to it or Ctrl+Enter (REST and gRPC).", widgets::small(), c.on_surface_variant);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let width = 3.0 * 170.0;
                    ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
                    if self.solution.is_some() && widgets::button(ui, &th, widgets::Btn::Tonal, Some(icons::NOTE_ADD), "Open requests.http").clicked() {
                        self.create_http_file();
                    }
                    if widgets::button(ui, &th, widgets::Btn::Text, Some(icons::CONTENT_PASTE), "Paste cURL…").clicked() {
                        self.open_paste_curl(None);
                    }
                    if widgets::button(ui, &th, widgets::Btn::Text, Some(icons::FILE_OPEN), "Import OpenAPI…").clicked() {
                        self.http.dialog = Some(HttpDialog::OpenApi { source: String::new(), error: None, busy: false });
                    }
                });
            });
            return;
        }
        let list_width = (full.width() * 0.32).clamp(220.0, 360.0);
        let list = Rect::from_min_size(full.min, vec2(list_width, full.height()));
        let content = Rect::from_min_max(pos2(list.right() + 1.0, full.top()), full.max);
        ui.painter().vline(list.right(), full.y_range(), Stroke::new(1.0, c.outline_variant));
        let mut action: Option<ListAction> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(list.shrink2(vec2(4.0, 4.0))), |ui| {
            self.http_list(ui, &th, &mut action);
        });
        if self.http.run.is_some() || self.http.history.iter().any(|e| e.started.is_some()) {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        let mut detail_action: Option<ListAction> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(content.shrink2(vec2(10.0, 6.0))).layout(Layout::top_down(Align::Min)), |ui| {
            if let Some((a, b)) = self.http.comparing {
                self.http_compare_view(ui, &th, a, b, &mut detail_action);
            } else {
                self.http_details(ui, &th, &mut detail_action);
            }
        });
        ui.allocate_rect(full, Sense::hover());
        for action in [action, detail_action].into_iter().flatten() {
            self.http_apply(action);
        }
    }

    fn http_apply(&mut self, action: ListAction) {
        match action {
            ListAction::Select(id) => {
                self.http.selected = Some(id);
                self.http.comparing = None;
                self.http_load_details(id);
            }
            ListAction::Resend(id) => self.http_resend(id),
            ListAction::GoTo(file, line) => {
                self.open_at(&file, line + 1, 0, 0);
            }
            ListAction::Scratch(id) => {
                let found = self.http.history.iter().find(|e| e.id == id).and_then(|e| e.details.as_ref().and_then(|d| d.request.clone()).map(|r| (e.title.clone(), r)));
                if let Some((title, request)) = found {
                    if let Some(path) = self.http_scratch(&title, &request) {
                        self.open_file(&path);
                    }
                }
            }
            ListAction::Remove(id) => {
                if let Some(index) = self.http.history.iter().position(|e| e.id == id) {
                    let entry = self.http.history.remove(index);
                    if let Some(stored) = entry.stored {
                        let (db, root, key) = (self.db.clone(), self.paths.root.clone(), self.http_history_key(&entry.file));
                        self.spawn(move |_, _| httphistory::remove(&db, &root, &key, stored));
                    }
                }
            }
            ListAction::MarkCompare(id) => {
                self.http.compare_with = Some(id);
                self.http_load_details(id);
                self.toast("Now choose \"Compare with marked\" on another request.", None);
            }
            ListAction::Compare(a, b) => {
                self.http_load_details(a);
                self.http_load_details(b);
                self.http.comparing = Some((a, b));
            }
            ListAction::ClearHistory => self.clear_http_history(),
            ListAction::ClearGlobals(name) => match name {
                Some(name) => self.http.globals.retain(|(k, _)| *k != name),
                None => self.http.globals.clear(),
            },
            ListAction::ClearCookies => self.http.jars.lock().unwrap_or_else(|p| p.into_inner()).clear(),
            ListAction::StopRun => self.stop_http_run(),
            ListAction::PasteCurl => self.open_paste_curl(None),
            ListAction::ImportOpenApi => self.http.dialog = Some(HttpDialog::OpenApi { source: String::new(), error: None, busy: false }),
            ListAction::SetCap(mb) => {
                self.db.set_setting(KEY_HISTORY_CAP, &mb.to_string());
                if let Some(solution) = &self.solution {
                    let (db, root, key) = (self.db.clone(), self.paths.root.clone(), solution.path.to_string_lossy().to_string());
                    self.spawn(move |_, _| httphistory::enforce_cap(&db, &root, &key, mb));
                }
            }
            ListAction::CopyCurl(id) => {
                let request = self.http.history.iter().find(|e| e.id == id).and_then(|e| e.details.as_ref().and_then(|d| d.request.clone()));
                if let Some(request) = request {
                    self.ctx.copy_text(crate::core::curl::to_curl(&request));
                    self.toast("Copied as a cURL command.", None);
                }
            }
        }
    }

    /// The history: toolbar, filters, "Run all" progress, entries.
    fn http_list(&mut self, ui: &mut Ui, th: &Theme, action: &mut Option<ListAction>) {
        let c = th.c;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            widgets::text_field(ui, th, &mut self.http.filter.text, "Search the history", Some(icons::SEARCH), (ui.available_width() - 112.0).max(80.0), true);
            let filtering = self.http.filter.method.is_some() || self.http.filter.status.is_some() || self.http.filter.host.is_some();
            let response = widgets::icon_button_colored(ui, th, icons::FILTER_LIST, "Filter by method, status or host", if filtering { c.primary } else { c.on_surface_variant }, 26.0);
            let mut hosts: Vec<String> = self.http.history.iter().map(|e| httphistory::host_of(&e.url)).filter(|h| !h.is_empty()).collect();
            hosts.sort();
            hosts.dedup();
            egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_min_width(220.0);
                widgets::section(ui, th, "Method");
                ui.horizontal_wrapped(|ui| {
                    for method in [None, Some("GET"), Some("POST"), Some("PUT"), Some("PATCH"), Some("DELETE"), Some("GRPC")] {
                        let selected = self.http.filter.method.as_deref() == method;
                        if widgets::chip(ui, th, None, method.unwrap_or("All"), selected).clicked() {
                            self.http.filter.method = method.map(str::to_string);
                        }
                    }
                });
                widgets::section(ui, th, "Status");
                ui.horizontal_wrapped(|ui| {
                    for (status, label) in [(None, "All"), (Some('2'), "2xx"), (Some('3'), "3xx"), (Some('4'), "4xx"), (Some('5'), "5xx"), (Some('f'), "Failed")] {
                        if widgets::chip(ui, th, None, label, self.http.filter.status == status).clicked() {
                            self.http.filter.status = status;
                        }
                    }
                });
                widgets::section(ui, th, "Host");
                if widgets::menu_check(ui, th, self.http.filter.host.is_none(), "All hosts") {
                    self.http.filter.host = None;
                }
                for host in hosts {
                    if widgets::menu_check(ui, th, self.http.filter.host.as_deref() == Some(host.as_str()), &host) {
                        self.http.filter.host = Some(host.clone());
                    }
                }
            });
            // client.global variables.
            let globals = self.http.globals.len();
            let response = widgets::icon_button_colored(ui, th, icons::DATA_OBJECT, &trf("client.global variables ({0})", &[&globals.to_string()]), if globals > 0 { c.tertiary } else { c.on_surface_variant }, 26.0);
            egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_min_width(260.0);
                widgets::section(ui, th, "Variables set by client.global.set");
                if self.http.globals.is_empty() {
                    widgets::text(ui, "None yet: a response handler sets them, {{name}} uses them.", widgets::small(), c.outline);
                }
                for (name, value) in &self.http.globals {
                    ui.horizontal(|ui| {
                        if widgets::icon_button(ui, th, icons::CLOSE, "Clear").clicked() {
                            *action = Some(ListAction::ClearGlobals(Some(name.clone())));
                        }
                        widgets::text(ui, name, widgets::mono(12.0), th.syntax(crate::core::syntax::Token::Attribute));
                        let shown: String = value.chars().take(60).collect();
                        widgets::text(ui, shown, widgets::mono(12.0), c.on_surface_variant).on_hover_text(value);
                    });
                }
                if !self.http.globals.is_empty() && widgets::menu_item(ui, th, icons::DELETE_SWEEP, "Clear all", "", true) {
                    *action = Some(ListAction::ClearGlobals(None));
                }
            });
            // Cookie jars.
            let jars = self.http.jars.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let cookies: usize = jars.values().map(|j| j.cookies.len()).sum();
            let response = widgets::icon_button_colored(ui, th, icons::TOKEN, &trf("Cookies ({0})", &[&cookies.to_string()]), if cookies > 0 { c.tertiary } else { c.on_surface_variant }, 26.0);
            egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_min_width(260.0);
                widgets::section(ui, th, "Cookie jars (one per environment)");
                if cookies == 0 {
                    widgets::text(ui, "No cookie received yet. # @no-cookie-jar turns it off for a request.", widgets::small(), c.outline);
                }
                let mut names: Vec<&String> = jars.keys().collect();
                names.sort();
                for env in names {
                    let jar = &jars[env];
                    if jar.cookies.is_empty() {
                        continue;
                    }
                    widgets::text(ui, if env.is_empty() { "No environment" } else { env.as_str() }, widgets::label(), c.on_surface);
                    for cookie in &jar.cookies {
                        widgets::text(ui, format!("{}={}  ·  {}{}", cookie.name, cookie.value.chars().take(40).collect::<String>(), cookie.domain, cookie.path), widgets::mono(11.5), c.on_surface_variant);
                    }
                }
                if cookies > 0 && widgets::menu_item(ui, th, icons::DELETE_SWEEP, "Clear the cookies", "", true) {
                    *action = Some(ListAction::ClearCookies);
                }
            });
            let response = widgets::icon_button(ui, th, icons::MORE_VERT, "More");
            egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_min_width(250.0);
                if widgets::menu_item(ui, th, icons::CONTENT_PASTE, "Paste cURL as a request…", "", true) {
                    *action = Some(ListAction::PasteCurl);
                }
                if widgets::menu_item(ui, th, icons::FILE_OPEN, "Import OpenAPI…", "", true) {
                    *action = Some(ListAction::ImportOpenApi);
                }
                ui.separator();
                if widgets::menu_item(ui, th, icons::DELETE_SWEEP, "Clear the history", "", true) {
                    *action = Some(ListAction::ClearHistory);
                }
                widgets::section(ui, th, "History kept per solution");
                let cap = self.http_cap_mb();
                ui.horizontal_wrapped(|ui| {
                    for mb in [20, 50, 200, 1000] {
                        let label = if mb >= 1000 { tr("1 GB").to_string() } else { trf("{0} MB", &[&mb.to_string()]) };
                        if widgets::chip(ui, th, None, &label, cap == mb).clicked() {
                            *action = Some(ListAction::SetCap(mb));
                        }
                    }
                });
            });
        });
        // "Run all" in progress, or its result.
        if let Some(run) = &self.http.run {
            ui.horizontal(|ui| {
                ui.spinner();
                widgets::text(ui, trf("Running {0} / {1}…", &[&(run.done + 1).min(run.total).to_string(), &run.total.to_string()]), widgets::small(), c.primary);
                if widgets::icon_button_colored(ui, th, icons::STOP, "Stop", c.error, 24.0).clicked() {
                    *action = Some(ListAction::StopRun);
                }
            });
        } else if let Some(summary) = &self.http.last_run {
            let failed = summary.sent - summary.passed;
            let color = if failed > 0 { c.error } else { c.success };
            ui.horizontal(|ui| {
                widgets::icon(ui, if failed > 0 { icons::CANCEL } else { icons::CHECK_CIRCLE }, 15.0, color);
                let name = summary.file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let mut text = if summary.stopped || summary.sent < summary.total {
                    trf("{0}: {1} passed, {2} failed, {3} not sent", &[&name, &summary.passed.to_string(), &failed.to_string(), &(summary.total - summary.sent).to_string()])
                } else {
                    trf("{0}: {1} passed, {2} failed", &[&name, &summary.passed.to_string(), &failed.to_string()])
                };
                text.push_str(&format!("  ·  {:.1} s", summary.seconds));
                widgets::text(ui, text, widgets::small(), color);
            });
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let mut stop = self.http.stop_on_failure;
            if ui.checkbox(&mut stop, egui::RichText::new(tr("Run all stops at the first failure")).font(widgets::small()).color(c.on_surface_variant)).changed() {
                self.http.stop_on_failure = stop;
            }
        });
        let filter = self.http.filter.clone();
        let visible: Vec<usize> = (0..self.http.history.len())
            .filter(|&i| {
                let e = &self.http.history[i];
                let row = httphistory::Row {
                    id: 0,
                    time: e.time,
                    title: e.title.clone(),
                    method: e.method.clone(),
                    url: e.url.clone(),
                    host: httphistory::host_of(&e.url),
                    status: e.summary.as_ref().map(|s| s.status.clone()).unwrap_or_default(),
                    success: e.summary.as_ref().is_some_and(|s| s.success),
                    passed: e.summary.as_ref().is_none_or(|s| s.passed),
                    millis: 0,
                    size: 0,
                    file: String::new(),
                    line: 0,
                };
                filter.matches(&row)
            })
            .collect();
        let compare_with = self.http.compare_with;
        egui::ScrollArea::vertical().id_salt("http-history").auto_shrink([false, false]).show_rows(ui, widgets::dense(40.0), visible.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for &index in &visible[range] {
                let entry = &self.http.history[index];
                let selected = self.http.selected == Some(entry.id) || self.http.comparing.is_some_and(|(a, b)| a == entry.id || b == entry.id);
                let (rect, row) = widgets::row(ui, th, ("http", entry.id), 40.0, selected);
                let fg = if selected { c.on_secondary_container } else { c.on_surface };
                let method = if entry.method == "DELETE" { "DEL" } else { entry.method.as_str() };
                let top = rect.top() + rect.height() * 0.32;
                let bottom = rect.top() + rect.height() * 0.72;
                ui.painter().text(pos2(rect.left() + 8.0, top), Align2::LEFT_CENTER, method, widgets::mono(11.0), method_color(th, &entry.method));
                let time = format_time(entry.time);
                let time_width = widgets::text_width(ui, &time, &widgets::small());
                ui.painter().text(pos2(rect.right() - 6.0, top), Align2::RIGHT_CENTER, &time, widgets::small(), c.outline);
                widgets::paint_text_clipped(ui, pos2(rect.left() + 50.0, top), rect.width() - 62.0 - time_width, &entry.title, widgets::label(), fg);
                let (status, color) = match (&entry.started, &entry.summary) {
                    (Some(started), _) => (trf("Sending… {0}s", &[&format!("{:.1}", started.elapsed().as_secs_f32())]), c.on_surface_variant),
                    (None, Some(summary)) => {
                        let mut text = if summary.status == "Failed" { tr("Failed").to_string() } else { format!("{}  ·  {} ms  ·  {}", summary.status, summary.millis, format_size(summary.size)) };
                        let (passed, total) = summary.tests;
                        if total > 0 {
                            text.push_str(&format!("  ·  {}", trf("tests {0}/{1}", &[&passed.to_string(), &total.to_string()])));
                        }
                        (text, if summary.passed { c.success } else { c.error })
                    }
                    (None, None) => (String::new(), c.outline),
                };
                widgets::paint_text_clipped(ui, pos2(rect.left() + 50.0, bottom), rect.width() - 56.0, &status, widgets::small(), color);
                if compare_with == Some(entry.id) {
                    ui.painter().text(pos2(rect.left() + 8.0, bottom), Align2::LEFT_CENTER, icons::DIFFERENCE, widgets::icon_font(13.0), c.tertiary);
                }
                if row.clicked() {
                    *action = Some(ListAction::Select(entry.id));
                }
                if row.double_clicked() {
                    *action = Some(ListAction::GoTo(entry.file.clone(), entry.line));
                }
                let (id, file, line) = (entry.id, entry.file.clone(), entry.line);
                let done = entry.started.is_none();
                row.context_menu(|ui| {
                    if widgets::menu_item(ui, th, icons::REFRESH, "Send again", "", done) {
                        *action = Some(ListAction::Resend(id));
                    }
                    if widgets::menu_item(ui, th, icons::OPEN_IN_NEW, "Go to the request", "", file.is_file()) {
                        *action = Some(ListAction::GoTo(file.clone(), line));
                    }
                    if widgets::menu_item(ui, th, icons::NOTE_ADD, "Open in a scratch .http file", "", done) {
                        *action = Some(ListAction::Scratch(id));
                    }
                    if widgets::menu_item(ui, th, icons::TERMINAL, "Copy as cURL", "", done) {
                        *action = Some(ListAction::CopyCurl(id));
                    }
                    ui.separator();
                    if widgets::menu_item(ui, th, icons::DIFFERENCE, "Mark for comparison", "", done) {
                        *action = Some(ListAction::MarkCompare(id));
                    }
                    if let Some(other) = compare_with.filter(|o| *o != id) {
                        if widgets::menu_item(ui, th, icons::DIFFERENCE, "Compare with marked", "", done) {
                            *action = Some(ListAction::Compare(other, id));
                        }
                    }
                    ui.separator();
                    if widgets::menu_item(ui, th, icons::DELETE, "Remove from the history", "", done) {
                        *action = Some(ListAction::Remove(id));
                    }
                });
            }
        });
    }

    /// The selected exchange: status line, then Body / Headers / Tests / Log / Request.
    fn http_details(&mut self, ui: &mut Ui, th: &Theme, action: &mut Option<ListAction>) {
        let c = th.c;
        let Some(entry) = self.http.selected.and_then(|id| self.http.history.iter().find(|e| e.id == id)) else {
            widgets::text(ui, "Choose a request.", widgets::body(), c.outline);
            return;
        };
        if entry.details.is_none() && entry.stored.is_some() && entry.started.is_none() && !entry.loading {
            *action = Some(ListAction::Select(entry.id));
        }
        let details = entry.details.clone();
        ui.horizontal(|ui| {
            widgets::text(ui, &entry.method, widgets::mono(13.0), method_color(th, &entry.method));
            ui.add_space(4.0);
            let width = (ui.available_width() - 360.0).max(80.0);
            let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
            widgets::paint_text_clipped(ui, pos2(rect.left(), rect.center().y), rect.width(), &entry.url, widgets::mono(13.0), c.on_surface);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::icon_button(ui, th, icons::OPEN_IN_NEW, "Go to the request").clicked() {
                    *action = Some(ListAction::GoTo(entry.file.clone(), entry.line));
                }
                ui.add_enabled_ui(entry.started.is_none(), |ui| {
                    if widgets::icon_button(ui, th, icons::REFRESH, "Send again").clicked() {
                        *action = Some(ListAction::Resend(entry.id));
                    }
                    if widgets::icon_button(ui, th, icons::NOTE_ADD, "Open in a scratch .http file").clicked() {
                        *action = Some(ListAction::Scratch(entry.id));
                    }
                    if widgets::icon_button(ui, th, icons::TERMINAL, "Copy as cURL").clicked() {
                        *action = Some(ListAction::CopyCurl(entry.id));
                    }
                });
                if let Some(Ok(response)) = details.as_ref().map(|d| &d.result) {
                    if widgets::icon_button(ui, th, icons::CONTENT_COPY, "Copy the body").clicked() {
                        ui.ctx().copy_text(response.pretty_body());
                    }
                    widgets::text(ui, format!("{} ms  ·  {}", response.millis, format_size(response.size)), widgets::small(), c.on_surface_variant);
                    let color = if entry.summary.as_ref().is_none_or(|s| s.passed) { c.success } else { c.error };
                    widgets::badge(ui, &response.status, Theme::alpha(color, 0.18), color);
                }
            });
        });
        ui.add_space(2.0);
        let headers = match details.as_ref().map(|d| &d.result) {
            Some(Ok(response)) => response.headers.len(),
            _ => 0,
        };
        let script = details.as_ref().map(|d| d.script.clone()).unwrap_or_default();
        let failed_tests = script.failed_tests();
        ui.horizontal(|ui| {
            let tests_label = if script.tests.is_empty() { "Tests".to_string() } else { trf("Tests {0}/{1}", &[&(script.tests.len() - failed_tests).to_string(), &script.tests.len().to_string()]) };
            let log_label = if script.logs.is_empty() { "Log".to_string() } else { trf("Log ({0})", &[&script.logs.len().to_string()]) };
            for (tab, label) in [(HttpTab::Body, "Body".to_string()), (HttpTab::Headers, trf("Headers ({0})", &[&headers.to_string()])), (HttpTab::Tests, tests_label), (HttpTab::Log, log_label), (HttpTab::Request, "Request".to_string())] {
                let glyph = match tab {
                    HttpTab::Tests if failed_tests > 0 || script.error.is_some() => Some(icons::CANCEL),
                    HttpTab::Tests if !script.tests.is_empty() => Some(icons::CHECK_CIRCLE),
                    _ => None,
                };
                if widgets::chip(ui, th, glyph, &label, self.http.tab == tab).clicked() {
                    self.http.tab = tab;
                }
            }
            if let Some(saved) = details.as_ref().and_then(|d| d.saved.clone()) {
                ui.add_space(8.0);
                if ui.link(egui::RichText::new(trf("Saved to {0}", &[&saved.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()])).font(widgets::small())).clicked() {
                    *action = Some(ListAction::GoTo(saved, 0));
                }
            }
        });
        ui.add_space(4.0);
        let mono = widgets::mono(13.0);
        let tab = self.http.tab;
        egui::ScrollArea::both().id_salt(("http-body", entry.id, tab as u8)).auto_shrink([false, false]).show(ui, |ui| {
            let Some(details) = details else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    widgets::text(ui, if entry.started.is_some() { "Waiting for the response…" } else { "Reading the history…" }, widgets::body(), c.on_surface_variant);
                });
                return;
            };
            match (tab, &details.result) {
                (HttpTab::Request, _) => match &details.request {
                    Some(request) => {
                        let text = request.summary();
                        let mut shown = text.as_str();
                        ui.add(egui::TextEdit::multiline(&mut shown).font(mono).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
                    }
                    None => {
                        widgets::text(ui, "The request was not sent.", widgets::small(), c.outline);
                    }
                },
                (HttpTab::Tests, _) => tests_view(ui, th, &script),
                (HttpTab::Log, _) => {
                    if script.logs.is_empty() {
                        widgets::text(ui, "Nothing logged. client.log(…) in a handler writes here.", widgets::small(), c.outline);
                    }
                    for line in &script.logs {
                        ui.add(egui::Label::new(egui::RichText::new(line).font(widgets::mono(12.0)).color(c.on_surface)).wrap().selectable(true));
                    }
                }
                (_, Err(error)) => {
                    ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::body()).color(c.error)).wrap());
                    if let Some(script_error) = &script.error {
                        ui.add(egui::Label::new(egui::RichText::new(script_error).font(widgets::small()).color(c.error)).wrap());
                    }
                }
                (HttpTab::Headers, Ok(response)) => {
                    egui::Grid::new(("http-headers", entry.id)).num_columns(2).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
                        for (key, value) in &response.headers {
                            ui.label(egui::RichText::new(key).font(mono.clone()).color(th.syntax(crate::core::syntax::Token::Property)));
                            ui.add(egui::Label::new(egui::RichText::new(value).font(mono.clone()).color(c.on_surface)).selectable(true));
                            ui.end_row();
                        }
                    });
                    if response.headers.is_empty() {
                        widgets::text(ui, "No headers.", widgets::small(), c.outline);
                    }
                }
                (_, Ok(response)) => {
                    if script.error.is_some() || failed_tests > 0 {
                        let text = match &script.error {
                            Some(error) => trf("Response handler: {0}", &[error]),
                            None => trf("{0} test(s) failed: see Tests.", &[&failed_tests.to_string()]),
                        };
                        ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::small()).color(c.error)).wrap());
                        ui.add_space(4.0);
                    }
                    let body = response.pretty_body();
                    if response.binary.is_some() {
                        widgets::text(ui, trf("Binary body ({0}). Save it with >> file after the request.", &[&format_size(response.size)]), widgets::small(), c.outline);
                    } else if body.is_empty() {
                        widgets::text(ui, "Empty body.", widgets::small(), c.outline);
                    } else {
                        // Very large bodies are cut: the copy button gives all of it.
                        const SHOWN: usize = 400 * 1024;
                        let cut = body.len() > SHOWN;
                        let end = (0..=SHOWN.min(body.len())).rev().find(|&i| body.is_char_boundary(i)).unwrap_or(0);
                        let mut text = if cut { &body[..end] } else { body.as_str() };
                        ui.add(egui::TextEdit::multiline(&mut text).font(mono).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
                        if cut {
                            widgets::text(ui, trf("Showing the first {0} of {1}. Copy the body to get all of it.", &[&format_size(SHOWN), &format_size(body.len())]), widgets::small(), c.outline);
                        }
                    }
                    if details.cut {
                        widgets::text(ui, trf("The history keeps the first {0} of a body.", &[&format_size(httphistory::MAX_BODY)]), widgets::small(), c.outline);
                    }
                }
            }
        });
    }

    /// Two responses side by side: status, then a line diff of their bodies.
    fn http_compare_view(&mut self, ui: &mut Ui, th: &Theme, a: u64, b: u64, action: &mut Option<ListAction>) {
        let c = th.c;
        let find = |id: u64| self.http.history.iter().find(|e| e.id == id);
        let (Some(left), Some(right)) = (find(a), find(b)) else {
            self.http.comparing = None;
            return;
        };
        ui.horizontal(|ui| {
            widgets::icon(ui, icons::DIFFERENCE, 18.0, c.tertiary);
            widgets::text(ui, "Compare responses", widgets::title(), c.on_surface);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::icon_button(ui, th, icons::CLOSE, "Close the comparison").clicked() {
                    *action = Some(ListAction::Select(b));
                }
            });
        });
        let describe = |entry: &HttpEntry| -> String {
            let status = entry.summary.as_ref().map(|s| s.status.clone()).unwrap_or_default();
            format!("{} {}  ·  {}  ·  {}", entry.method, entry.url, status, format_time(entry.time))
        };
        widgets::text(ui, format!("−  {}", describe(left)), widgets::small(), c.error);
        widgets::text(ui, format!("+  {}", describe(right)), widgets::small(), c.success);
        ui.add_space(4.0);
        let body = |entry: &HttpEntry| -> Option<String> {
            let details = entry.details.as_ref()?;
            Some(match &details.result {
                Ok(response) => response.pretty_body(),
                Err(error) => error.clone(),
            })
        };
        let (Some(old), Some(new)) = (body(left), body(right)) else {
            ui.horizontal(|ui| {
                ui.spinner();
                widgets::text(ui, "Reading the history…", widgets::body(), c.on_surface_variant);
            });
            return;
        };
        let lines = diff_lines(&old, &new);
        if lines.iter().all(|(kind, _)| *kind == ' ') {
            widgets::text(ui, "The bodies are identical.", widgets::small(), c.success);
        }
        let mono = widgets::mono(12.0);
        egui::ScrollArea::both().id_salt(("http-compare", a, b)).auto_shrink([false, false]).show_rows(ui, widgets::dense(18.0), lines.len(), |ui, range| {
            for (kind, text) in &lines[range] {
                let (bg, fg) = match kind {
                    '-' => (Theme::alpha(c.error, 0.14), c.on_surface),
                    '+' => (Theme::alpha(c.success, 0.14), c.on_surface),
                    _ => (Color32::TRANSPARENT, c.on_surface_variant),
                };
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().max(400.0), widgets::dense(18.0)), Sense::hover());
                ui.painter().rect_filled(rect, 0.0, bg);
                ui.painter().text(pos2(rect.left() + 4.0, rect.center().y), Align2::LEFT_CENTER, format!("{kind} {text}"), mono.clone(), fg);
            }
        });
    }
}

/// Lines of a diff: (' ', '-' or '+', text).
fn diff_lines(old: &str, new: &str) -> Vec<(char, String)> {
    let diff = similar::TextDiff::from_lines(old, new);
    diff.iter_all_changes()
        .map(|change| {
            let kind = match change.tag() {
                similar::ChangeTag::Delete => '-',
                similar::ChangeTag::Insert => '+',
                similar::ChangeTag::Equal => ' ',
            };
            (kind, change.value().trim_end_matches(['\n', '\r']).to_string())
        })
        .collect()
}

/// The tests of the response handler, and its error.
fn tests_view(ui: &mut Ui, th: &Theme, script: &ScriptOutput) {
    let c = th.c;
    if let Some(error) = &script.error {
        egui::Frame::NONE.fill(Theme::alpha(c.error, 0.10)).corner_radius(egui::CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::mono(12.0)).color(c.error)).wrap());
        });
        ui.add_space(6.0);
    }
    if script.tests.is_empty() && script.error.is_none() {
        widgets::text(ui, "No test. In a response handler: client.test(\"name\", function () { client.assert(response.status === 200, \"…\"); });", widgets::small(), c.outline);
    }
    for test in &script.tests {
        ui.horizontal(|ui| {
            let (glyph, color) = if test.passed { (icons::CHECK_CIRCLE, c.success) } else { (icons::CANCEL, c.error) };
            widgets::icon(ui, glyph, 16.0, color);
            widgets::text(ui, &test.name, widgets::body(), c.on_surface);
        });
        if !test.passed && !test.message.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.add(egui::Label::new(egui::RichText::new(&test.message).font(widgets::mono(11.5)).color(c.error)).wrap());
            });
        }
    }
}

/// Settings key: size of the persisted history of a solution, in MB.
pub const KEY_HISTORY_CAP: &str = "http.history.capMb";

enum ListAction {
    Select(u64),
    Resend(u64),
    GoTo(PathBuf, usize),
    Scratch(u64),
    Remove(u64),
    MarkCompare(u64),
    Compare(u64, u64),
    ClearHistory,
    ClearGlobals(Option<String>),
    ClearCookies,
    StopRun,
    CopyCurl(u64),
    PasteCurl,
    ImportOpenApi,
    SetCap(u64),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependencies_and_diffs() {
        let file = httpfile::parse("### a\n# @name login\nPOST http://x/login\n\n###\n# @name me\nGET http://x/me\nAuthorization: {{login.response.body.$.token}}\n\n###\nGET http://x/orders?user={{me.response.body.$.id}}\nX: {{login.response.headers.X}}\n");
        assert_eq!(dependencies(&file, 2, &|_| false), [0, 1]);
        assert_eq!(dependencies(&file, 2, &|n| n == "me"), [0]);
        assert!(dependencies(&file, 0, &|_| false).is_empty());
        assert_eq!(diff_lines("a\nb\nc\n", "a\nc\nd\n"), [(' ', "a".to_string()), ('-', "b".to_string()), (' ', "c".to_string()), ('+', "d".to_string())]);
        assert_eq!(format_time(now_ms()).len(), 8);
        assert_eq!(format_time(1_445_412_480_000), "21 Oct 07:28");
    }
}
