//! AI assistance for completion: an OpenAI-compatible (`/v1`) client, a fill-in-the-middle
//! inline suggestion engine, and a local model runtime (llama.cpp `llama-server` + a small
//! GGUF coding model) that NextIDE downloads into the workspace in one click.
//!
//! Every provider — OpenAI, Ollama, LM Studio, vLLM, llama.cpp — is reached through the
//! same OpenAI v1 protocol, so the local model is simply a provider on `127.0.0.1`.

use super::paths::WorkspacePaths;
use super::process::{CancelToken, hide_console, kill_tree};
use super::sdk::{InstallProgress, download_file, extract};
use super::{Res, err};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Which OpenAI endpoint completions use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiMode {
    /// `POST /chat/completions` with an instruction prompt. Works with every chat model.
    Chat,
    /// `POST /completions` with a fill-in-the-middle prompt. Best with coding models.
    Completions,
}

impl ApiMode {
    pub fn id(self) -> &'static str {
        match self {
            ApiMode::Chat => "chat",
            ApiMode::Completions => "completions",
        }
    }

    pub fn from_id(id: &str) -> Self {
        if id == "completions" { ApiMode::Completions } else { ApiMode::Chat }
    }
}

/// Fill-in-the-middle prompt formats for `/completions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FimTemplate {
    /// Qwen2.5-Coder, CodeQwen: `<|fim_prefix|>…<|fim_suffix|>…<|fim_middle|>`.
    Qwen,
    /// StarCoder, DeepSeek-Coder-like: `<fim_prefix>…<fim_suffix>…<fim_middle>`.
    StarCoder,
    /// No FIM tokens: the model continues the text before the cursor.
    Plain,
}

impl FimTemplate {
    pub const ALL: [FimTemplate; 3] = [FimTemplate::Qwen, FimTemplate::StarCoder, FimTemplate::Plain];

    pub fn id(self) -> &'static str {
        match self {
            FimTemplate::Qwen => "qwen",
            FimTemplate::StarCoder => "starcoder",
            FimTemplate::Plain => "plain",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            FimTemplate::Qwen => "Qwen-Coder",
            FimTemplate::StarCoder => "StarCoder",
            FimTemplate::Plain => "Plain",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|t| t.id() == id).unwrap_or(FimTemplate::Qwen)
    }

    pub fn prompt(self, prefix: &str, suffix: &str) -> String {
        match self {
            FimTemplate::Qwen => format!("<|fim_prefix|>{prefix}<|fim_suffix|>{suffix}<|fim_middle|>"),
            FimTemplate::StarCoder => format!("<fim_prefix>{prefix}<fim_suffix>{suffix}<fim_middle>"),
            FimTemplate::Plain => prefix.to_string(),
        }
    }

    fn stops(self) -> Vec<&'static str> {
        match self {
            FimTemplate::Qwen => vec!["<|endoftext|>", "<|fim_pad|>", "<|file_sep|>", "<|im_end|>", "<|fim_prefix|>", "\n\n\n"],
            FimTemplate::StarCoder => vec!["<|endoftext|>", "<file_sep>", "<fim_prefix>", "\n\n\n"],
            FimTemplate::Plain => vec!["\n\n\n"],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiConfig {
    /// e.g. `https://api.openai.com/v1`, `http://localhost:11434/v1`.
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub mode: ApiMode,
    pub fim: FimTemplate,
    pub max_tokens: u32,
}

impl AiConfig {
    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), path.trim_start_matches('/'))
    }

    fn is_local(&self) -> bool {
        let host = self.base_url.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("");
        matches!(host, "127.0.0.1" | "localhost" | "[::1]")
    }

    /// Certificates and proxy follow Settings > Network (a self-signed or company-signed
    /// AI server is accepted the same way as a download).
    fn agent(&self, timeout: Duration) -> Res<ureq::Agent> {
        let mut config = super::net::config_builder()?.timeout_global(Some(timeout)).http_status_as_error(false);
        if self.is_local() {
            // Never send local traffic through a corporate proxy.
            config = config.proxy(None);
        }
        Ok(config.build().into())
    }

    fn send(&self, path: &str, body: Option<Value>, timeout: Duration) -> Res<Value> {
        let agent = self.agent(timeout)?;
        let url = self.url(path);
        let result = match body {
            Some(body) => {
                let mut request = agent.post(&url).header("Content-Type", "application/json");
                if !self.api_key.trim().is_empty() {
                    request = request.header("Authorization", &format!("Bearer {}", self.api_key.trim()));
                }
                request.send(body.to_string())
            }
            None => {
                let mut request = agent.get(&url);
                if !self.api_key.trim().is_empty() {
                    request = request.header("Authorization", &format!("Bearer {}", self.api_key.trim()));
                }
                request.call()
            }
        };
        let mut response = result.map_err(|e| super::net::describe(&url, &e))?;
        let status = response.status().as_u16();
        let text = response.body_mut().with_config().limit(16 * 1024 * 1024).read_to_string().map_err(err)?;
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::String(text.clone()));
        if status >= 400 {
            let message = value.get("error").and_then(|e| e.get("message").and_then(Value::as_str).or(e.as_str())).map(str::to_string).unwrap_or_else(|| text.chars().take(300).collect());
            return Err(format!("HTTP {status}: {message}"));
        }
        Ok(value)
    }

    /// `GET /models`: the model ids the provider offers.
    pub fn list_models(&self) -> Res<Vec<String>> {
        let value = self.send("models", None, Duration::from_secs(15))?;
        let mut models: Vec<String> = value.get("data").and_then(Value::as_array).into_iter().flatten().filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string)).collect();
        models.sort();
        Ok(models)
    }

    /// Asks for the code to insert at the cursor. Returns cleaned text (possibly empty).
    pub fn inline_completion(&self, request: &InlineRequest) -> Res<String> {
        let raw = match self.mode {
            ApiMode::Completions => {
                let body = json!({
                    "model": self.model,
                    "prompt": self.fim.prompt(&request.prefix, &request.suffix),
                    "max_tokens": self.max_tokens,
                    "temperature": 0.1,
                    "stop": self.fim.stops(),
                    "stream": false,
                });
                let value = self.send("completions", Some(body), Duration::from_secs(30))?;
                value.pointer("/choices/0/text").and_then(Value::as_str).unwrap_or("").to_string()
            }
            ApiMode::Chat => {
                let body = json!({
                    "model": self.model,
                    "messages": [
                        { "role": "system", "content": CHAT_INSTRUCTIONS },
                        { "role": "user", "content": format!("File: {}\nLanguage: {}\n\n{}<CURSOR>{}", request.file_name, request.language, request.prefix, request.suffix) },
                    ],
                    "max_tokens": self.max_tokens,
                    "temperature": 0.1,
                    "stream": false,
                });
                let value = self.send("chat/completions", Some(body), Duration::from_secs(30))?;
                value.pointer("/choices/0/message/content").and_then(Value::as_str).unwrap_or("").to_string()
            }
        };
        Ok(clean_suggestion(&raw, &request.prefix, &request.suffix))
    }
}

impl AiConfig {
    /// A short explanation of `symbol` for the hover card, from the code around it.
    pub fn explain(&self, symbol: &str, language: &str, context: &str, known: &str) -> Res<String> {
        let known = if known.trim().is_empty() { String::new() } else { format!("\n\nWhat the IDE already knows about it:\n{known}") };
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": EXPLAIN_INSTRUCTIONS },
                { "role": "user", "content": format!("Language: {language}\nExplain `{symbol}` as used here:\n\n{context}{known}") },
            ],
            "max_tokens": 350,
            "temperature": 0.2,
            "stream": false,
        });
        let value = self.send("chat/completions", Some(body), Duration::from_secs(60))?;
        let text = value.pointer("/choices/0/message/content").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if text.is_empty() {
            return Err("The model returned no explanation.".into());
        }
        Ok(text)
    }
}

/// One message of a conversation sent to the provider ("system", "user" or "assistant").
#[derive(Debug, Clone, PartialEq)]
pub struct ChatTurn {
    pub role: &'static str,
    pub content: String,
}

impl AiConfig {
    /// A chat answer streamed piece by piece (server-sent events); a provider that does not
    /// stream answers at once. `stop()` ends the reading early.
    pub fn chat_stream(&self, messages: &[ChatTurn], max_tokens: u32, stop: &dyn Fn() -> bool, on_text: &mut dyn FnMut(&str)) -> Res<()> {
        use std::io::{BufRead, Read};
        let body = json!({
            "model": self.model,
            "messages": messages.iter().map(|m| json!({ "role": m.role, "content": m.content })).collect::<Vec<_>>(),
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "stream": true,
        });
        let agent = self.agent(Duration::from_secs(900))?;
        let url = self.url("chat/completions");
        let mut request = agent.post(&url).header("Content-Type", "application/json").header("Accept", "text/event-stream");
        if !self.api_key.trim().is_empty() {
            request = request.header("Authorization", &format!("Bearer {}", self.api_key.trim()));
        }
        let response = request.send(body.to_string()).map_err(|e| super::net::describe(&url, &e))?;
        let status = response.status().as_u16();
        let streamed = response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.contains("event-stream"));
        let mut reader = std::io::BufReader::new(response.into_body().into_reader());
        if status >= 400 || !streamed {
            let mut text = String::new();
            reader.read_to_string(&mut text).map_err(err)?;
            let value: Value = serde_json::from_str(&text).unwrap_or(Value::String(text.clone()));
            if status >= 400 {
                let message = value.get("error").and_then(|e| e.get("message").and_then(Value::as_str).or(e.as_str())).map(str::to_string).unwrap_or_else(|| text.chars().take(300).collect());
                return Err(format!("HTTP {status}: {message}"));
            }
            on_text(value.pointer("/choices/0/message/content").and_then(Value::as_str).unwrap_or(""));
            return Ok(());
        }
        let mut line = String::new();
        while !stop() {
            line.clear();
            if reader.read_line(&mut line).map_err(err)? == 0 {
                break;
            }
            let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else { continue };
            if data == "[DONE]" {
                break;
            }
            let Ok(value) = serde_json::from_str::<Value>(data) else { continue };
            if let Some(error) = value.get("error") {
                return Err(error.get("message").and_then(Value::as_str).unwrap_or("The provider reported an error.").to_string());
            }
            if let Some(text) = value.pointer("/choices/0/delta/content").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                on_text(text);
            }
        }
        Ok(())
    }

    /// One chat request: instructions and a message, the whole answer back.
    pub fn chat(&self, system: &str, user: &str, max_tokens: u32, timeout: Duration) -> Res<String> {
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "max_tokens": max_tokens,
            "temperature": 0.1,
            "stream": false,
        });
        let value = self.send("chat/completions", Some(body), timeout)?;
        Ok(value.pointer("/choices/0/message/content").and_then(Value::as_str).unwrap_or("").to_string())
    }
}

const EXPLAIN_INSTRUCTIONS: &str = "You explain code inside an IDE documentation popup. Explain what the requested symbol or keyword is and does \
in this code, its parameters and return value when relevant, and one pitfall or tip if useful. At most 6 short sentences or bullets of Markdown, \
inline code in backticks, no headings, no introduction, no repetition of the whole code.";

const CHAT_INSTRUCTIONS: &str = "You are a code completion engine inside an IDE. The user sends a source file in which <CURSOR> marks the caret. \
Reply with ONLY the code to insert at <CURSOR>: no explanation, no markdown fences, no repetition of the code before or after the cursor. \
Prefer completing the current statement or line; never more than a few lines. If nothing sensible can be inserted, reply with nothing.";

#[derive(Debug, Clone, PartialEq)]
pub struct InlineRequest {
    pub file_name: String,
    pub language: String,
    /// Text before the caret (already truncated to a reasonable window).
    pub prefix: String,
    /// Text after the caret.
    pub suffix: String,
}

/// Turns a raw model answer into text that can be inserted at the caret.
pub fn clean_suggestion(raw: &str, prefix: &str, suffix: &str) -> String {
    // Drop markdown fences a chat model may add anyway.
    let mut lines: Vec<&str> = raw.lines().filter(|l| !l.trim_start().starts_with("```")).collect();
    while lines.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
        lines.pop();
    }
    lines.truncate(8);
    let mut text = lines.join("\n");
    if raw.starts_with('\n') && !text.starts_with('\n') && !text.is_empty() {
        text.insert(0, '\n');
    }
    text = text.replace("<CURSOR>", "");

    // The model sometimes repeats the start of the current line: keep only what is new.
    let line_start = prefix.rsplit('\n').next().unwrap_or("");
    let typed = line_start.trim_start();
    if !typed.is_empty() {
        if let Some(rest) = text.trim_start().strip_prefix(typed) {
            if text.trim_start().len() > typed.len() {
                text = rest.to_string();
            }
        }
    }

    // ...and sometimes the end of the line that is already after the caret.
    let line_end = suffix.split('\n').next().unwrap_or("").trim_end();
    if !line_end.is_empty() {
        let first_line = text.split('\n').next().unwrap_or("").to_string();
        for take in (1..=line_end.len().min(first_line.len())).rev() {
            if line_end.is_char_boundary(take) && first_line.ends_with(&line_end[..take]) {
                let cut = first_line.len() - take;
                if first_line.is_char_boundary(cut) {
                    text = format!("{}{}", &first_line[..cut], &text[first_line.len()..]);
                }
                break;
            }
        }
    }
    if text.trim().is_empty() { String::new() } else { text.trim_end().to_string() }
}

// ------------------------------------------------------------------ local model

/// A small coding model NextIDE can download and run locally.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalModel {
    pub id: &'static str,
    pub title: &'static str,
    pub detail: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub size_mb: u32,
}

pub const LOCAL_MODELS: [LocalModel; 2] = [
    LocalModel {
        id: "qwen2.5-coder-0.5b",
        title: "Qwen2.5-Coder 0.5B",
        detail: "Fast on any CPU · good single-line suggestions",
        file: "qwen2.5-coder-0.5b-instruct-q8_0.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF/resolve/main/qwen2.5-coder-0.5b-instruct-q8_0.gguf",
        size_mb: 531,
    },
    LocalModel {
        id: "qwen2.5-coder-1.5b",
        title: "Qwen2.5-Coder 1.5B",
        detail: "Better multi-line suggestions · needs a recent CPU",
        file: "qwen2.5-coder-1.5b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-1.5B-Instruct-GGUF/resolve/main/qwen2.5-coder-1.5b-instruct-q4_k_m.gguf",
        size_mb: 1120,
    },
];

pub fn local_model(id: &str) -> LocalModel {
    LOCAL_MODELS.into_iter().find(|m| m.id == id).unwrap_or(LOCAL_MODELS[0])
}

pub fn models_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.root.join("models")
}

pub fn model_path(paths: &WorkspacePaths, model: &LocalModel) -> Option<PathBuf> {
    let path = models_dir(paths).join(model.file);
    path.is_file().then_some(path)
}

pub fn runtime_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("llama.cpp")
}

/// The `llama-server` executable, wherever the release archive put it.
pub fn server_executable(paths: &WorkspacePaths) -> Option<PathBuf> {
    let name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
    let mut pending = vec![runtime_dir(paths)];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some(name) {
                return Some(path);
            }
        }
    }
    None
}

/// Picks the CPU build of llama.cpp for this platform among the assets of a release.
pub fn pick_runtime_asset(names: &[String]) -> Option<String> {
    let os_tag = match std::env::consts::OS {
        "windows" => "bin-win",
        "macos" => "bin-macos",
        _ => "bin-ubuntu",
    };
    let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "x64" };
    let gpu = ["cuda", "vulkan", "hip", "sycl", "kompute", "opencl", "rocm", "cudart", "musa", "openvino", "s390x"];
    let mut candidates: Vec<&String> = names
        .iter()
        .filter(|n| {
            let lower = n.to_lowercase();
            lower.contains(os_tag) && lower.contains(arch) && (lower.ends_with(".zip") || lower.ends_with(".tar.gz")) && !gpu.iter().any(|g| lower.contains(g))
        })
        .collect();
    // Prefer the explicit CPU build, then zip archives.
    candidates.sort_by_key(|n| (!n.to_lowercase().contains("cpu"), !n.ends_with(".zip"), n.len()));
    candidates.first().map(|n| n.to_string())
}

/// Downloads llama.cpp's server for this platform into `workspace/tools/llama.cpp`.
pub fn install_runtime(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<()> {
    let (name, url) = match std::env::var("NEXTIDE_LLAMA_URL") {
        Ok(url) if !url.is_empty() => (url.rsplit('/').next().unwrap_or("llama.zip").to_string(), url),
        _ => {
            let release = super::sdk::http_get_json("https://api.github.com/repos/ggml-org/llama.cpp/releases/latest")?;
            let assets: Vec<(String, String)> = release
                .get("assets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|a| Some((a.get("name")?.as_str()?.to_string(), a.get("browser_download_url")?.as_str()?.to_string())))
                .collect();
            let names: Vec<String> = assets.iter().map(|a| a.0.clone()).collect();
            let chosen = pick_runtime_asset(&names).ok_or("llama.cpp publishes no CPU build for this platform.")?;
            assets.into_iter().find(|a| a.0 == chosen).ok_or("asset vanished")?
        }
    };
    paths.ensure_created().map_err(err)?;
    let archive = paths.downloads.join(format!("{name}.partial"));
    let target = runtime_dir(paths);
    let result = (|| {
        download_file(&url, &archive, cancel, progress)?;
        progress(InstallProgress::Extracting);
        let _ = std::fs::remove_dir_all(&target);
        extract(&archive, &target, name.ends_with(".zip"), cancel)?;
        let server = server_executable(paths).ok_or("The llama.cpp archive does not contain llama-server.")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755));
        }
        let _ = server;
        Ok(())
    })();
    let _ = std::fs::remove_file(&archive);
    result
}

/// Downloads a model file into `workspace/models`.
pub fn install_model(paths: &WorkspacePaths, model: &LocalModel, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<()> {
    let dir = models_dir(paths);
    std::fs::create_dir_all(&dir).map_err(err)?;
    let partial = dir.join(format!("{}.partial", model.file));
    let url = std::env::var("NEXTIDE_MODEL_URL").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| model.url.to_string());
    let result = download_file(&url, &partial, cancel, progress).and_then(|_| {
        let size = std::fs::metadata(&partial).map_err(err)?.len();
        if size < 1024 * 1024 && std::env::var("NEXTIDE_MODEL_URL").is_err() {
            return Err("The model download is incomplete.".into());
        }
        std::fs::rename(&partial, dir.join(model.file)).map_err(err)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

pub fn delete_model(paths: &WorkspacePaths, model: &LocalModel) -> Res<()> {
    std::fs::remove_file(models_dir(paths).join(model.file)).map_err(err)
}

/// A running `llama-server` serving the OpenAI API on 127.0.0.1.
pub struct LocalServer {
    child: Child,
    pub port: u16,
}

impl LocalServer {
    /// Starts the server and waits until the model is loaded (or the timeout expires).
    pub fn start(server: &Path, model: &Path, log: &Path, timeout: Duration) -> Res<Self> {
        let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).map_err(err)?;
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
        let log_file = std::fs::File::create(log).map_err(err)?;
        let mut command = Command::new(server);
        command
            .args(["-m", &model.to_string_lossy(), "--host", "127.0.0.1", "--port", &port.to_string(), "-c", "4096", "-t", &threads.to_string()])
            .current_dir(server.parent().unwrap_or(Path::new(".")))
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file.try_clone().map_err(err)?))
            .stderr(Stdio::from(log_file));
        hide_console(&mut command);
        let child = command.spawn().map_err(|e| format!("Could not start llama-server: {e}"))?;
        let mut server = Self { child, port };

        let config = AiConfig { base_url: server.base_url(), api_key: String::new(), model: String::new(), mode: ApiMode::Completions, fim: FimTemplate::Qwen, max_tokens: 1 };
        let health = format!("http://127.0.0.1:{port}/health");
        let agent = config.agent(Duration::from_secs(2))?;
        let started = std::time::Instant::now();
        loop {
            if let Ok(Some(status)) = server.child.try_wait() {
                let tail: String = std::fs::read_to_string(log).unwrap_or_default().lines().rev().take(3).collect::<Vec<_>>().join(" | ");
                return Err(format!("llama-server exited ({status}): {tail}"));
            }
            if let Ok(response) = agent.get(&health).call() {
                if response.status().as_u16() == 200 {
                    return Ok(server);
                }
            }
            if started.elapsed() > timeout {
                return Err("The local model did not finish loading in time.".into());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        kill_tree(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    /// A tiny OpenAI-compatible server (and llama-server look-alike) written in Python.
    pub const FAKE_SERVER: &str = r#"
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
port = int(sys.argv[sys.argv.index("--port") + 1]) if "--port" in sys.argv else int(sys.argv[1])
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def reply(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(data))); self.end_headers(); self.wfile.write(data)
    def do_GET(self):
        if self.path == "/health": self.reply(200, {"status": "ok"})
        elif self.path == "/v1/models":
            if self.headers.get("Authorization") == "Bearer wrong": self.reply(401, {"error": {"message": "Incorrect API key provided"}})
            else: self.reply(200, {"object": "list", "data": [{"id": "gpt-test"}, {"id": "coder-mini"}]})
        else: self.reply(404, {"error": "not found"})
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v1/completions":
            prompt = body["prompt"]
            assert prompt.startswith("<|fim_prefix|>") and "<|fim_middle|>" in prompt, prompt
            self.reply(200, {"choices": [{"text": "Calculator.Add(1, 2);<|endoftext|>" if False else "Calculator.Add(1, 2);", "index": 0}]})
        elif self.path == "/v1/chat/completions":
            user = body["messages"][-1]["content"]
            if body.get("stream"):
                if user == "fail": self.reply(500, {"error": {"message": "model overloaded"}}); return
                self.send_response(200); self.send_header("Content-Type", "text/event-stream"); self.end_headers()
                for piece in ["Hel", "lo ", "world"]:
                    self.wfile.write(("data: " + json.dumps({"choices": [{"delta": {"content": piece}}]}) + "\n\n").encode()); self.wfile.flush()
                self.wfile.write(b"data: [DONE]\n\n"); return
            assert "<CURSOR>" in user
            self.reply(200, {"choices": [{"message": {"role": "assistant", "content": "```csharp\nvar total = Calculator.Add(1, 2);\n```"}}]})
        else: self.reply(404, {"error": "not found"})
HTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#;

    fn python() -> bool {
        Command::new("python3").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
    }

    #[test]
    fn fim_prompts_and_suggestion_cleanup() {
        assert_eq!(FimTemplate::Qwen.prompt("a(", ")"), "<|fim_prefix|>a(<|fim_suffix|>)<|fim_middle|>");
        assert_eq!(FimTemplate::Plain.prompt("abc", "def"), "abc");
        // Fences dropped, repeated line start removed, overlap with the rest of the line removed.
        assert_eq!(clean_suggestion("```csharp\nvar total = Calculator.Add(1, 2);\n```", "class A {\n    var total = ", ""), "Calculator.Add(1, 2);");
        // `Console.WriteLine(x = Calculator.|);` — the model repeated the `);` already after the caret.
        assert_eq!(clean_suggestion("Add(1, 2));", "Console.WriteLine(x = Calculator.", ");"), "Add(1, 2)");
        assert_eq!(clean_suggestion("   \n\n", "a", "b"), "");
        assert_eq!(clean_suggestion("\n    return x;\n}", "int F() {", ""), "\n    return x;\n}");
        let many = (0..20).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(clean_suggestion(&many, "", "").lines().count(), 8);
    }

    #[test]
    fn runtime_assets_are_chosen_for_the_cpu() {
        let names: Vec<String> = [
            "cudart-llama-bin-win-cuda-12.4-x64.zip",
            "llama-b6123-bin-macos-arm64.zip",
            "llama-b6123-bin-ubuntu-vulkan-x64.zip",
            "llama-b6123-bin-ubuntu-x64.zip",
            "llama-b6123-bin-win-cpu-arm64.zip",
            "llama-b6123-bin-win-cpu-x64.zip",
            "llama-b6123-bin-win-cuda-12.4-x64.zip",
            "llama-b6123-bin-win-vulkan-x64.zip",
            "llama-b6123-xcframework.zip",
        ]
        .map(String::from)
        .to_vec();
        let expected = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("windows", "x86_64") => Some("llama-b6123-bin-win-cpu-x64.zip"),
            ("linux", "x86_64") => Some("llama-b6123-bin-ubuntu-x64.zip"),
            ("macos", "aarch64") => Some("llama-b6123-bin-macos-arm64.zip"),
            _ => None,
        };
        if let Some(expected) = expected {
            assert_eq!(pick_runtime_asset(&names).as_deref(), Some(expected));
        }
        assert!(pick_runtime_asset(&["source.tar.gz".to_string()]).is_none());
        assert_eq!(local_model("nope").id, LOCAL_MODELS[0].id);
    }

    #[test]
    fn openai_compatible_providers_are_driven() {
        if !python() {
            return;
        }
        let dir = TempDir::new();
        let script = dir.file("fake_openai.py", FAKE_SERVER);
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut child = Command::new("python3").arg(&script).arg(port.to_string()).spawn().unwrap();
        let base = format!("http://127.0.0.1:{port}/v1/");
        let mut config = AiConfig { base_url: base, api_key: "sk-test".into(), model: "coder-mini".into(), mode: ApiMode::Chat, fim: FimTemplate::Qwen, max_tokens: 64 };
        let started = std::time::Instant::now();
        let models = loop {
            match config.list_models() {
                Ok(models) => break models,
                Err(_) if started.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => panic!("{e}"),
            }
        };
        assert_eq!(models, ["coder-mini", "gpt-test"]);

        let request = InlineRequest { file_name: "Program.cs".into(), language: "C#".into(), prefix: "var total = ".into(), suffix: "\nConsole.WriteLine(total);".into() };
        assert_eq!(config.inline_completion(&request).unwrap(), "Calculator.Add(1, 2);");
        config.mode = ApiMode::Completions;
        assert_eq!(config.inline_completion(&request).unwrap(), "Calculator.Add(1, 2);");

        // The chat streams its answer piece by piece; errors keep the provider's message.
        let turns = [ChatTurn { role: "system", content: "Be brief.".into() }, ChatTurn { role: "user", content: "hi".into() }];
        let mut pieces = Vec::new();
        config.chat_stream(&turns, 64, &|| false, &mut |t| pieces.push(t.to_string())).unwrap();
        assert_eq!(pieces, ["Hel", "lo ", "world"]);
        let failing = [ChatTurn { role: "user", content: "fail".into() }];
        assert_eq!(config.chat_stream(&failing, 64, &|| false, &mut |_| {}).unwrap_err(), "HTTP 500: model overloaded");

        config.api_key = "wrong".into();
        assert_eq!(config.list_models().unwrap_err(), "HTTP 401: Incorrect API key provided");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_local_server_is_started_and_stopped() {
        if !python() || cfg!(windows) {
            return;
        }
        let dir = TempDir::new();
        let script = dir.file("fake_openai.py", FAKE_SERVER);
        // A stand-in for llama-server: same arguments, same /health and /v1 endpoints.
        let server = dir.file("llama-server", &format!("#!/bin/sh\nexec python3 {} \"$@\"\n", script.display()));
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let model = dir.file("model.gguf", "weights");
        let mut local = LocalServer::start(&server, &model, &dir.0.join("server.log"), Duration::from_secs(15)).unwrap();
        assert!(local.is_running());
        let config = AiConfig { base_url: local.base_url(), api_key: String::new(), model: "local".into(), mode: ApiMode::Completions, fim: FimTemplate::Qwen, max_tokens: 32 };
        let request = InlineRequest { file_name: "A.cs".into(), language: "C#".into(), prefix: "var total = ".into(), suffix: String::new() };
        assert_eq!(config.inline_completion(&request).unwrap(), "Calculator.Add(1, 2);");
        let port = local.port;
        drop(local);
        std::thread::sleep(Duration::from_millis(300));
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err(), "the server must be stopped");

        // A server that cannot start reports why.
        let broken = dir.file("broken-server", "#!/bin/sh\necho 'error: unknown model format' >&2\nexit 3\n");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let error = LocalServer::start(&broken, &model, &dir.0.join("broken.log"), Duration::from_secs(5)).err().unwrap();
        assert!(error.contains("unknown model format"), "{error}");
    }
}
