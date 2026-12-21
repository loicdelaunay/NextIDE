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
    /// How much the model reasons before answering (the chat), as VS Code lets choose it.
    pub thinking: Thinking,
    /// How the provider turns reasoning on and off, and the model that reasons when it is a
    /// separate one (DeepSeek: deepseek-reasoner beside deepseek-chat).
    pub thinking_style: ThinkingStyle,
    pub thinking_model: String,
    /// The language answers are written in ("French"); empty: the language of the request.
    pub language: String,
}

/// How a provider switches a model's reasoning on and off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingStyle {
    /// `reasoning_effort` low / medium / high (OpenAI's reasoning models, many compatible servers).
    #[default]
    Effort,
    /// One model reasons, another does not: thinking chooses the model (DeepSeek).
    Models,
    /// `chat_template_kwargs.enable_thinking` (Qwen3 and other hybrid models on vLLM, SGLang,
    /// llama.cpp, LM Studio).
    Switch,
    /// The model does not reason, or decides alone.
    None,
}

impl ThinkingStyle {
    pub const ALL: [ThinkingStyle; 4] = [ThinkingStyle::Effort, ThinkingStyle::Models, ThinkingStyle::Switch, ThinkingStyle::None];

    pub fn id(self) -> &'static str {
        match self {
            ThinkingStyle::Effort => "effort",
            ThinkingStyle::Models => "models",
            ThinkingStyle::Switch => "switch",
            ThinkingStyle::None => "none",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|s| s.id() == id).unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            ThinkingStyle::Effort => "Reasoning effort",
            ThinkingStyle::Models => "Separate model",
            ThinkingStyle::Switch => "enable_thinking",
            ThinkingStyle::None => "None",
        }
    }

    /// The thinking levels that mean something with this style: low to high for an effort, on
    /// and off for a switch or a second model (On is stored as `High`), none otherwise.
    pub fn levels(self) -> &'static [Thinking] {
        match self {
            ThinkingStyle::Effort => &Thinking::ALL,
            ThinkingStyle::Models | ThinkingStyle::Switch => &[Thinking::Default, Thinking::Off, Thinking::High],
            ThinkingStyle::None => &[],
        }
    }
}

/// What NextIDE knows of a model: the tokens of its context window and of an answer at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: &'static str,
    pub context: u32,
    pub max_output: u32,
    /// It reasons before answering.
    pub thinks: bool,
}

/// A provider set up in one click: its address, its models and how it reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    pub base_url: &'static str,
    /// The model without reasoning, and the one with (empty when the same).
    pub model: &'static str,
    pub thinking_model: &'static str,
    pub style: ThinkingStyle,
    pub models: &'static [ModelInfo],
    /// Where to get an API key.
    pub keys_page: &'static str,
}

/// DeepSeek: deepseek-chat answers at once, deepseek-reasoner thinks first (the same model in
/// its two modes); 128K tokens of context, answers up to 8K and 64K tokens (thinking included).
pub const DEEPSEEK: Preset = Preset {
    base_url: "https://api.deepseek.com",
    model: "deepseek-chat",
    thinking_model: "deepseek-reasoner",
    style: ThinkingStyle::Models,
    models: &[
        ModelInfo { id: "deepseek-chat", context: 131_072, max_output: 8_192, thinks: false },
        ModelInfo { id: "deepseek-reasoner", context: 131_072, max_output: 65_536, thinks: true },
    ],
    keys_page: "https://platform.deepseek.com/api_keys",
};

/// The limits of a known model (its id as the provider names it).
pub fn known_model(id: &str) -> Option<ModelInfo> {
    DEEPSEEK.models.iter().find(|m| m.id.eq_ignore_ascii_case(id.trim())).copied()
}

/// The languages answers can be asked in, named in English (as the model is told; the
/// interface translates the names).
pub const LANGUAGES: [&str; 16] = [
    "English", "French", "Spanish", "German", "Italian", "Portuguese", "Dutch", "Polish", "Russian", "Ukrainian", "Turkish", "Arabic", "Hindi", "Chinese", "Japanese", "Korean",
];

/// The reasoning effort asked of the model: its default, none, or low to high
/// (`reasoning_effort`; `enable_thinking` for the local model's chat template).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Thinking {
    #[default]
    Default,
    Off,
    Low,
    Medium,
    High,
    /// `xhigh`: more than high, for the models that offer it.
    XHigh,
    /// `max`: as much as the model can.
    Max,
}

impl Thinking {
    pub const ALL: [Thinking; 7] = [Thinking::Default, Thinking::Off, Thinking::Low, Thinking::Medium, Thinking::High, Thinking::XHigh, Thinking::Max];

    pub fn id(self) -> &'static str {
        match self {
            Thinking::Default => "default",
            Thinking::Off => "off",
            Thinking::Low => "low",
            Thinking::Medium => "medium",
            Thinking::High => "high",
            Thinking::XHigh => "xhigh",
            Thinking::Max => "max",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|t| t.id() == id).unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            Thinking::Default => "Model default",
            Thinking::Off => "Off",
            Thinking::Low => "Low",
            Thinking::Medium => "Medium",
            Thinking::High => "High",
            Thinking::XHigh => "Extra high",
            Thinking::Max => "Max",
        }
    }

    /// Fields added to a chat request (none for the model's default). The local model gets
    /// both the effort and the switch of its chat template.
    fn request_fields(self, style: ThinkingStyle, local: bool) -> Vec<(&'static str, Value)> {
        let effort = match self {
            Thinking::Default => return Vec::new(),
            Thinking::Off => "minimal",
            Thinking::Low => "low",
            Thinking::Medium => "medium",
            Thinking::High => "high",
            Thinking::XHigh => "xhigh",
            Thinking::Max => "max",
        };
        let switch = ("chat_template_kwargs", json!({ "enable_thinking": self != Thinking::Off }));
        match style {
            _ if local => vec![("reasoning_effort", json!(effort)), switch],
            ThinkingStyle::Effort => vec![("reasoning_effort", json!(effort))],
            ThinkingStyle::Switch => vec![switch],
            ThinkingStyle::Models | ThinkingStyle::None => Vec::new(),
        }
    }
}

/// Context sizes offered (tokens); 0 lets NextIDE choose (4K / 8K local, 32K otherwise).
pub const CONTEXT_SIZES: [u32; 7] = [0, 4096, 8192, 16384, 32768, 65536, 131072];

/// "8K", "128K", "Auto".
pub fn context_label(tokens: u32) -> String {
    if tokens == 0 { "Auto".into() } else { format!("{}K", tokens / 1024) }
}

impl AiConfig {
    /// The model a chat request goes to: the reasoning one when thinking is on and the provider
    /// has a separate model for it.
    pub fn chat_model(&self) -> &str {
        let thinking = !matches!(self.thinking, Thinking::Default | Thinking::Off);
        if self.thinking_style == ThinkingStyle::Models && thinking && !self.thinking_model.trim().is_empty() { self.thinking_model.trim() } else { &self.model }
    }

    /// The instruction that makes the model answer in the chosen language ("" for none).
    pub fn language_instruction(&self) -> String {
        let language = self.language.trim();
        if language.is_empty() { String::new() } else { format!("Always write your answer (the text meant for the user) in {language}, whatever the language of the request; keep code, identifiers and quoted text as they are.") }
    }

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
        let system = format!("{EXPLAIN_INSTRUCTIONS} {}", self.language_instruction());
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system.trim_end() },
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
    /// stream answers at once. The reasoning of a thinking model (`reasoning_content`, or
    /// `reasoning`) goes to `on_reasoning`. `stop()` ends the reading early.
    pub fn chat_stream(&self, messages: &[ChatTurn], max_tokens: u32, stop: &dyn Fn() -> bool, on_text: &mut dyn FnMut(&str), on_reasoning: &mut dyn FnMut(&str)) -> Res<()> {
        let thinking = self.thinking.request_fields(self.thinking_style, self.is_local());
        match self.chat_stream_with(messages, max_tokens, &thinking, stop, on_text, on_reasoning) {
            // A provider that does not know the thinking fields: asked again without them.
            Err(error) if !thinking.is_empty() && error.starts_with("HTTP 4") && (error.contains("reasoning") || error.contains("chat_template") || error.contains("nsupported") || error.contains("nrecognized")) => {
                self.chat_stream_with(messages, max_tokens, &[], stop, on_text, on_reasoning)
            }
            other => other,
        }
    }

    fn chat_stream_with(&self, messages: &[ChatTurn], max_tokens: u32, extra: &[(&'static str, Value)], stop: &dyn Fn() -> bool, on_text: &mut dyn FnMut(&str), on_reasoning: &mut dyn FnMut(&str)) -> Res<()> {
        use std::io::{BufRead, Read};
        let reasoning_model = self.chat_model() != self.model;
        let mut body = json!({
            "model": self.chat_model(),
            "messages": messages.iter().map(|m| json!({ "role": m.role, "content": m.content })).collect::<Vec<_>>(),
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "stream": true,
        });
        for (key, value) in extra {
            body[*key] = value.clone();
        }
        // Reasoning models refuse a temperature (and take max_completion_tokens).
        if (!extra.is_empty() || reasoning_model) && !self.is_local() {
            if let Some(object) = body.as_object_mut() {
                object.remove("temperature");
            }
        }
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
            if let Some(reasoning) = value.pointer("/choices/0/message/reasoning_content").or_else(|| value.pointer("/choices/0/message/reasoning")).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                on_reasoning(reasoning);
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
            if let Some(text) = value.pointer("/choices/0/delta/reasoning_content").or_else(|| value.pointer("/choices/0/delta/reasoning")).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                on_reasoning(text);
            }
            if let Some(text) = value.pointer("/choices/0/delta/content").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                on_text(text);
            }
        }
        Ok(())
    }

    /// One chat request: instructions and a message, the whole answer back.
    pub fn chat(&self, system: &str, user: &str, max_tokens: u32, timeout: Duration) -> Res<String> {
        let system = format!("{system}\n{}", self.language_instruction());
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system.trim_end() },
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

/// A coding model NextIDE can download and run locally (GGUF for llama.cpp).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalModel {
    pub id: &'static str,
    pub title: &'static str,
    pub detail: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub size_mb: u32,
    /// Video memory it needs to run entirely on the graphics card (0: made for the CPU).
    pub min_vram_mb: u32,
}

/// From the smallest to the strongest: the small ones for the CPU, the larger ones for a
/// graphics card with enough memory. All complete code in the middle of a line (FIM).
pub const LOCAL_MODELS: [LocalModel; 7] = [
    LocalModel {
        id: "qwen2.5-coder-0.5b",
        title: "Qwen2.5-Coder 0.5B",
        detail: "Fast on any CPU · good single-line suggestions",
        file: "qwen2.5-coder-0.5b-instruct-q8_0.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF/resolve/main/qwen2.5-coder-0.5b-instruct-q8_0.gguf",
        size_mb: 531,
        min_vram_mb: 0,
    },
    LocalModel {
        id: "qwen2.5-coder-1.5b",
        title: "Qwen2.5-Coder 1.5B",
        detail: "Better multi-line suggestions · needs a recent CPU",
        file: "qwen2.5-coder-1.5b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-1.5B-Instruct-GGUF/resolve/main/qwen2.5-coder-1.5b-instruct-q4_k_m.gguf",
        size_mb: 1120,
        min_vram_mb: 0,
    },
    LocalModel {
        id: "qwen2.5-coder-3b",
        title: "Qwen2.5-Coder 3B",
        detail: "Whole lines and blocks · graphics card with 4 GB",
        file: "qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-3B-Instruct-GGUF/resolve/main/qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        size_mb: 2007,
        min_vram_mb: 3_500,
    },
    LocalModel {
        id: "qwen2.5-coder-7b",
        title: "Qwen2.5-Coder 7B",
        detail: "Good suggestions and chat · graphics card with 6–8 GB",
        file: "qwen2.5-coder-7b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-7B-Instruct-GGUF/resolve/main/qwen2.5-coder-7b-instruct-q4_k_m.gguf",
        size_mb: 4466,
        min_vram_mb: 6_000,
    },
    LocalModel {
        id: "qwen2.5-coder-14b",
        title: "Qwen2.5-Coder 14B",
        detail: "Very good code and explanations · graphics card with 12 GB",
        file: "qwen2.5-coder-14b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-14B-Instruct-GGUF/resolve/main/qwen2.5-coder-14b-instruct-q4_k_m.gguf",
        size_mb: 8572,
        min_vram_mb: 11_000,
    },
    LocalModel {
        id: "qwen3-coder-30b-a3b",
        title: "Qwen3-Coder 30B-A3B",
        detail: "The strongest, and fast (mixture of experts) · graphics card with 24 GB",
        file: "Qwen3-Coder-30B-A3B-Instruct-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF/resolve/main/Qwen3-Coder-30B-A3B-Instruct-Q4_K_M.gguf",
        size_mb: 17_697,
        min_vram_mb: 21_000,
    },
    LocalModel {
        id: "qwen2.5-coder-32b",
        title: "Qwen2.5-Coder 32B",
        detail: "Dense 32B, the most careful · graphics card with 24 GB",
        file: "qwen2.5-coder-32b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-32B-Instruct-GGUF/resolve/main/qwen2.5-coder-32b-instruct-q4_k_m.gguf",
        size_mb: 18_932,
        min_vram_mb: 22_000,
    },
];

pub fn local_model(id: &str) -> LocalModel {
    LOCAL_MODELS.into_iter().find(|m| m.id == id).unwrap_or(LOCAL_MODELS[0])
}

/// The model to recommend: the strongest that fits in the graphics card's memory (with room
/// for the context), else for the CPU by the machine's memory.
pub fn recommended_model(vram_mb: Option<u64>, ram_mb: Option<u64>) -> LocalModel {
    if let Some(vram) = vram_mb {
        // The MoE model is preferred to the dense 32B: as good for code, much faster.
        let fitting = LOCAL_MODELS.iter().filter(|m| m.min_vram_mb > 0 && (m.min_vram_mb as u64) <= vram && m.id != "qwen2.5-coder-32b");
        if let Some(model) = fitting.max_by_key(|m| m.min_vram_mb) {
            return *model;
        }
    }
    if ram_mb.is_some_and(|ram| ram < 6_000) { LOCAL_MODELS[0] } else { LOCAL_MODELS[1] }
}

/// Which build of llama.cpp runs the model: on the CPU, or on the graphics card through CUDA
/// (NVIDIA, Windows) or Vulkan (any card, Linux).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Cpu,
    Cuda,
    Vulkan,
}

impl Runtime {
    pub fn id(self) -> &'static str {
        match self {
            Runtime::Cpu => "cpu",
            Runtime::Cuda => "cuda",
            Runtime::Vulkan => "vulkan",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Runtime::Cpu => "CPU",
            Runtime::Cuda => "CUDA (NVIDIA graphics card)",
            Runtime::Vulkan => "Vulkan (graphics card)",
        }
    }

    pub fn uses_gpu(self) -> bool {
        self != Runtime::Cpu
    }
}

/// The build installed in the workspace.
pub fn installed_runtime(paths: &WorkspacePaths) -> Option<Runtime> {
    server_executable(paths)?;
    let id = std::fs::read_to_string(runtime_dir(paths).join("runtime.txt")).unwrap_or_default();
    Some(match id.trim() {
        "cuda" => Runtime::Cuda,
        "vulkan" => Runtime::Vulkan,
        _ => Runtime::Cpu,
    })
}

/// The build wanted for this machine: CUDA for an NVIDIA card on Windows (llama.cpp
/// publishes it there), Vulkan for a graphics card elsewhere, the CPU otherwise.
pub fn wanted_runtime(gpu: Option<&super::gpu::Gpu>) -> Runtime {
    match gpu {
        Some(_) if cfg!(windows) => Runtime::Cuda,
        Some(_) if cfg!(target_os = "linux") => Runtime::Vulkan,
        _ => Runtime::Cpu,
    }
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
    pick_runtime_assets(names, Runtime::Cpu, None).map(|(_, assets)| assets[0].clone())
}

/// The archives of the wanted build (CUDA comes with its runtime libraries, `cudart-…`), the
/// newest CUDA the driver supports; else Vulkan, else the CPU build. Returns the build
/// chosen and its archives.
pub fn pick_runtime_assets(names: &[String], wanted: Runtime, cuda: Option<(u32, u32)>) -> Option<(Runtime, Vec<String>)> {
    let os_tag = match std::env::consts::OS {
        "windows" => "bin-win",
        "macos" => "bin-macos",
        _ => "bin-ubuntu",
    };
    let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "x64" };
    let archive = |n: &str| n.ends_with(".zip") || n.ends_with(".tar.gz");
    let platform = |n: &str| {
        let lower = n.to_lowercase();
        lower.contains(os_tag) && lower.contains(arch) && archive(&lower)
    };
    let version_of = |n: &str| -> Option<(u32, u32)> {
        let rest = n.to_lowercase().split("cuda-").nth(1)?.to_string();
        let mut parts = rest.split(['.', '-']);
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    };
    if wanted == Runtime::Cuda {
        let mut builds: Vec<&String> = names.iter().filter(|n| platform(n) && n.to_lowercase().contains("cuda") && !n.to_lowercase().starts_with("cudart")).collect();
        builds.retain(|n| match (version_of(n), cuda) {
            (Some(build), Some(driver)) => build <= driver,
            _ => true,
        });
        builds.sort_by_key(|n| std::cmp::Reverse(version_of(n)));
        if let Some(build) = builds.first() {
            let version = version_of(build);
            let runtime = names.iter().find(|n| n.to_lowercase().starts_with("cudart") && platform(n) && version_of(n) == version);
            let mut assets = vec![build.to_string()];
            assets.extend(runtime.cloned());
            return Some((Runtime::Cuda, assets));
        }
    }
    if wanted.uses_gpu() {
        if let Some(build) = names.iter().filter(|n| platform(n) && n.to_lowercase().contains("vulkan")).min_by_key(|n| n.len()) {
            return Some((Runtime::Vulkan, vec![build.clone()]));
        }
    }
    let gpu = ["cuda", "vulkan", "hip", "sycl", "kompute", "opencl", "rocm", "cudart", "musa", "openvino", "s390x"];
    let mut candidates: Vec<&String> = names.iter().filter(|n| platform(n) && !gpu.iter().any(|g| n.to_lowercase().contains(g))).collect();
    // Prefer the explicit CPU build, then zip archives.
    candidates.sort_by_key(|n| (!n.to_lowercase().contains("cpu"), !n.ends_with(".zip"), n.len()));
    candidates.first().map(|n| (Runtime::Cpu, vec![n.to_string()]))
}

/// Downloads llama.cpp's server for this platform into `workspace/tools/llama.cpp`.
pub fn install_runtime(paths: &WorkspacePaths, gpu: Option<&super::gpu::Gpu>, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<Runtime> {
    let (runtime, downloads): (Runtime, Vec<(String, String)>) = match std::env::var("NEXTIDE_LLAMA_URL") {
        Ok(url) if !url.is_empty() => (Runtime::Cpu, vec![(url.rsplit('/').next().unwrap_or("llama.zip").to_string(), url)]),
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
            let (runtime, chosen) = pick_runtime_assets(&names, wanted_runtime(gpu), gpu.and_then(|g| g.cuda)).ok_or("llama.cpp publishes no build for this platform.")?;
            (runtime, chosen.iter().filter_map(|c| assets.iter().find(|a| &a.0 == c).cloned()).collect())
        }
    };
    paths.ensure_created().map_err(err)?;
    let target = runtime_dir(paths);
    let _ = std::fs::remove_dir_all(&target);
    for (index, (name, url)) in downloads.iter().enumerate() {
        let archive = paths.downloads.join(format!("{name}.partial"));
        let result = (|| {
            download_file(url, &archive, cancel, progress)?;
            progress(InstallProgress::Extracting);
            // The CUDA libraries go next to llama-server.
            let into = if index == 0 { target.clone() } else { server_executable(paths).and_then(|s| s.parent().map(Path::to_path_buf)).unwrap_or(target.clone()) };
            extract(&archive, &into, name.ends_with(".zip"), cancel)
        })();
        let _ = std::fs::remove_file(&archive);
        result?;
    }
    let server = server_executable(paths).ok_or("The llama.cpp archive does not contain llama-server.")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755));
    }
    let _ = server;
    std::fs::write(target.join("runtime.txt"), runtime.id()).map_err(err)?;
    Ok(runtime)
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
    /// With `gpu`, every layer goes to the graphics card (`-ngl 999`) and the context is larger.
    pub fn start(server: &Path, model: &Path, log: &Path, timeout: Duration, gpu: bool, context: u32) -> Res<Self> {
        let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).map_err(err)?;
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
        let log_file = std::fs::File::create(log).map_err(err)?;
        let mut command = Command::new(server);
        // The context chosen in the chat (tokens), else 8K on a graphics card and 4K otherwise.
        let context = if context > 0 { context.to_string() } else if gpu { "8192".into() } else { "4096".into() };
        command.args(["-m", &model.to_string_lossy(), "--host", "127.0.0.1", "--port", &port.to_string(), "-c", &context, "-t", &threads.to_string()]);
        if gpu {
            command.args(["-ngl", "999"]);
        }
        command
            .current_dir(server.parent().unwrap_or(Path::new(".")))
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file.try_clone().map_err(err)?))
            .stderr(Stdio::from(log_file));
        hide_console(&mut command);
        let child = command.spawn().map_err(|e| format!("Could not start llama-server: {e}"))?;
        let mut server = Self { child, port };

        let config = AiConfig { base_url: server.base_url(), api_key: String::new(), model: String::new(), mode: ApiMode::Completions, fim: FimTemplate::Qwen, max_tokens: 1, thinking: Thinking::Default, thinking_style: ThinkingStyle::Switch, thinking_model: String::new(), language: String::new() };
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

    #[test]
    fn thinking_and_context_options() {
        assert!(Thinking::Default.request_fields(ThinkingStyle::Effort, false).is_empty());
        let fields = Thinking::High.request_fields(ThinkingStyle::Effort, false);
        assert_eq!(fields, vec![("reasoning_effort", json!("high"))]);
        let local = Thinking::Off.request_fields(ThinkingStyle::Effort, true);
        assert_eq!(local[1], ("chat_template_kwargs", json!({ "enable_thinking": false })));
        assert_eq!(Thinking::from_id(Thinking::Medium.id()), Thinking::Medium);
        assert_eq!((context_label(0).as_str(), context_label(131072).as_str()), ("Auto", "128K"));
    }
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
                if body["model"] == "coder-reasoner":
                    for piece in ["Let me ", "think."]:
                        self.wfile.write(("data: " + json.dumps({"choices": [{"delta": {"reasoning_content": piece, "content": None}}]}) + "\n\n").encode()); self.wfile.flush()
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
    fn thinking_styles_choose_fields_and_models() {
        let fields = |thinking: Thinking, style: ThinkingStyle, local: bool| thinking.request_fields(style, local).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>();
        assert_eq!(fields(Thinking::High, ThinkingStyle::Effort, false), ["reasoning_effort=\"high\""]);
        assert_eq!(fields(Thinking::XHigh, ThinkingStyle::Effort, false), ["reasoning_effort=\"xhigh\""]);
        assert_eq!(fields(Thinking::Max, ThinkingStyle::Effort, false), ["reasoning_effort=\"max\""]);
        assert_eq!(Thinking::from_id("xhigh"), Thinking::XHigh);
        assert_eq!(fields(Thinking::Off, ThinkingStyle::Switch, false), ["chat_template_kwargs={\"enable_thinking\":false}"]);
        assert!(fields(Thinking::High, ThinkingStyle::Models, false).is_empty());
        assert!(fields(Thinking::Default, ThinkingStyle::Effort, false).is_empty());
        assert_eq!(fields(Thinking::Low, ThinkingStyle::None, true).len(), 2, "the local model gets both");
        let mut config = AiConfig { base_url: DEEPSEEK.base_url.into(), api_key: String::new(), model: DEEPSEEK.model.into(), mode: ApiMode::Chat, fim: FimTemplate::Qwen, max_tokens: 64, thinking: Thinking::Default, thinking_style: DEEPSEEK.style, thinking_model: DEEPSEEK.thinking_model.into(), language: String::new() };
        assert_eq!(config.chat_model(), "deepseek-chat");
        config.thinking = Thinking::High;
        assert_eq!(config.chat_model(), "deepseek-reasoner");
        config.thinking_style = ThinkingStyle::Effort;
        assert_eq!(config.chat_model(), "deepseek-chat", "one model with an effort");
        assert_eq!(known_model("deepseek-reasoner").map(|m| (m.context, m.max_output, m.thinks)), Some((131_072, 65_536, true)));
        assert_eq!(known_model("gpt-unknown"), None);
        assert_eq!(ThinkingStyle::Models.levels(), &[Thinking::Default, Thinking::Off, Thinking::High]);
        assert!(config.language_instruction().is_empty());
        config.language = "French".into();
        assert!(config.language_instruction().contains("in French"));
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
        // An NVIDIA card: the newest CUDA build the driver supports, with its libraries (Windows);
        // Vulkan where there is no CUDA build.
        let more: Vec<String> = names.iter().cloned().chain(["llama-b6123-bin-win-cuda-13.1-x64.zip", "cudart-llama-bin-win-cuda-13.1-x64.zip"].map(String::from)).collect();
        if cfg!(windows) && std::env::consts::ARCH == "x86_64" {
            assert_eq!(pick_runtime_assets(&more, Runtime::Cuda, Some((12, 8))).unwrap(), (Runtime::Cuda, vec!["llama-b6123-bin-win-cuda-12.4-x64.zip".to_string(), "cudart-llama-bin-win-cuda-12.4-x64.zip".to_string()]));
            assert_eq!(pick_runtime_assets(&more, Runtime::Cuda, Some((13, 2))).unwrap().1[0], "llama-b6123-bin-win-cuda-13.1-x64.zip");
        }
        if cfg!(target_os = "linux") && std::env::consts::ARCH == "x86_64" {
            assert_eq!(pick_runtime_assets(&more, Runtime::Vulkan, None).unwrap(), (Runtime::Vulkan, vec!["llama-b6123-bin-ubuntu-vulkan-x64.zip".to_string()]));
            assert_eq!(pick_runtime_assets(&more, Runtime::Cuda, Some((12, 8))).unwrap().0, Runtime::Vulkan, "no CUDA build for Linux: Vulkan");
        }
        // Recommendations by video memory, else by the machine's memory.
        assert_eq!(recommended_model(Some(12_282), None).id, "qwen2.5-coder-14b");
        assert_eq!(recommended_model(Some(8_192), None).id, "qwen2.5-coder-7b");
        assert_eq!(recommended_model(Some(24_576), None).id, "qwen3-coder-30b-a3b");
        assert_eq!(recommended_model(Some(2_048), Some(16_000)).id, "qwen2.5-coder-1.5b");
        assert_eq!(recommended_model(None, Some(4_000)).id, "qwen2.5-coder-0.5b");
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
        let mut config = AiConfig { base_url: base, api_key: "sk-test".into(), model: "coder-mini".into(), mode: ApiMode::Chat, fim: FimTemplate::Qwen, max_tokens: 64, thinking: Thinking::Default, thinking_style: ThinkingStyle::Effort, thinking_model: String::new(), language: String::new() };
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
        config.chat_stream(&turns, 64, &|| false, &mut |t| pieces.push(t.to_string()), &mut |_| {}).unwrap();
        assert_eq!(pieces, ["Hel", "lo ", "world"]);
        let failing = [ChatTurn { role: "user", content: "fail".into() }];
        assert_eq!(config.chat_stream(&failing, 64, &|| false, &mut |_| {}, &mut |_| {}).unwrap_err(), "HTTP 500: model overloaded");
        // A separate reasoning model (DeepSeek): thinking on asks it, its reasoning streams apart.
        config.thinking_style = ThinkingStyle::Models;
        config.thinking_model = "coder-reasoner".into();
        config.thinking = Thinking::High;
        let (mut text, mut reasoning) = (String::new(), String::new());
        config.chat_stream(&turns, 64, &|| false, &mut |t| text.push_str(t), &mut |t| reasoning.push_str(t)).unwrap();
        assert_eq!((text.as_str(), reasoning.as_str()), ("Hello world", "Let me think."));
        config.thinking = Thinking::Off;
        let mut text = String::new();
        config.chat_stream(&turns, 64, &|| false, &mut |t| text.push_str(t), &mut |_| {}).unwrap();
        assert_eq!(text, "Hello world");

        config.api_key = "wrong".into();
        assert_eq!(config.list_models().unwrap_err(), "HTTP 401: Incorrect API key provided");
        let _ = child.kill();
        let _ = child.wait();
    }

    // The stand-in for the server is a shell script.
    #[cfg(unix)]
    #[test]
    fn the_local_server_is_started_and_stopped() {
        if !python() {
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
        let mut local = LocalServer::start(&server, &model, &dir.0.join("server.log"), Duration::from_secs(15), false, 0).unwrap();
        assert!(local.is_running());
        let config = AiConfig { base_url: local.base_url(), api_key: String::new(), model: "local".into(), mode: ApiMode::Completions, fim: FimTemplate::Qwen, max_tokens: 32, thinking: Thinking::Default, thinking_style: ThinkingStyle::Switch, thinking_model: String::new(), language: String::new() };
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
        let error = LocalServer::start(&broken, &model, &dir.0.join("broken.log"), Duration::from_secs(5), false, 0).err().unwrap();
        assert!(error.contains("unknown model format"), "{error}");
    }
}
