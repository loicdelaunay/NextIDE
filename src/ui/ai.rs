//! AI assistance in the IDE: smart (context-aware) ranking of completion items, inline
//! suggestions accepted with Tab, the connection to an OpenAI-compatible provider, and the
//! one-click local model.

use super::app::{App, Msg};
use super::editor::Ghost;
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::ai::{self, AiConfig, ApiMode, FimTemplate, InlineRequest, LocalServer, ThinkingStyle};
use crate::core::buffer::Buffer;
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::lsp::CompletionItem;
use crate::core::paths::format_size;
use crate::core::process::CancelToken;
use crate::core::sdk::InstallProgress;
use egui::{Align, Layout, Ui};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Where the AI provider stands.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum LocalStatus {
    #[default]
    Off,
    Starting,
    Ready,
    Failed(String),
}

#[derive(Default)]
pub struct AiState {
    pub local: Option<LocalServer>,
    pub local_status: LocalStatus,
    pub inflight: bool,
    pub generation: u64,
    pub last_error: Option<String>,
    pub models: Option<Result<Vec<String>, String>>,
    pub models_busy: bool,
    pub test: Option<Result<(String, f32), String>>,
    pub test_busy: bool,
    /// What the model predicts for the identifier being typed: (file, word start, word).
    pub prediction: Option<(PathBuf, usize, String)>,
    pub usage: HashMap<String, (u32, i64)>,
    pub usage_loaded: bool,
    last_local_check: Option<Instant>,
    /// The NVIDIA card (None inside: none found) and the machine's memory, once looked for.
    pub gpu: Option<Option<crate::core::gpu::Gpu>>,
    pub ram_mb: Option<u64>,
    gpu_detecting: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Local,
    OpenAi,
    /// DeepSeek's API, its chat and reasoner models chosen by the thinking setting.
    DeepSeek,
    Compatible,
}

impl Provider {
    pub const ALL: [Provider; 4] = [Provider::Local, Provider::OpenAi, Provider::DeepSeek, Provider::Compatible];

    pub fn id(self) -> &'static str {
        match self {
            Provider::Local => "local",
            Provider::OpenAi => "openai",
            Provider::DeepSeek => "deepseek",
            Provider::Compatible => "custom",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "openai" => Provider::OpenAi,
            "deepseek" => Provider::DeepSeek,
            "custom" => Provider::Compatible,
            _ => Provider::Local,
        }
    }

    /// The address a provider starts with.
    pub fn default_url(self) -> &'static str {
        match self {
            Provider::OpenAi => OPENAI_URL,
            Provider::DeepSeek => ai::DEEPSEEK.base_url,
            Provider::Local | Provider::Compatible => COMPATIBLE_URL,
        }
    }
}

pub const OPENAI_URL: &str = "https://api.openai.com/v1";
pub const COMPATIBLE_URL: &str = "http://localhost:11434/v1";
const LOCAL_AI_KEY: &str = "Local AI model";

/// Keywords that start a statement (favoured at the beginning of a line).
const STATEMENT_KEYWORDS: &[&str] = &["var", "if", "foreach", "for", "return", "while", "using", "await", "try", "switch", "throw", "public", "private", "protected", "internal", "static", "const", "else"];

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl App {
    pub(super) fn ai_enabled(&self) -> bool {
        self.db.setting_bool(keys::AI_ENABLED, false)
    }

    /// The chat's context size (tokens) for the model it uses now, 0 for automatic.
    pub(super) fn ai_context(&self) -> u32 {
        self.ai_model_tokens().0
    }

    /// A new context size for the chat's model; the local model starts again with it.
    pub(super) fn set_ai_context(&mut self, tokens: u32) {
        let output = self.ai_model_tokens().1;
        self.set_ai_model_tokens(tokens, output);
    }

    /// The tokens set in Settings for each model: (context window, longest answer).
    fn ai_token_table(&self) -> HashMap<String, (u32, u32)> {
        let value: serde_json::Value = self.db.setting(keys::AI_MODEL_TOKENS).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        value
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(model, pair)| Some((model.clone(), (pair.get(0)?.as_u64()? as u32, pair.get(1)?.as_u64()? as u32))))
            .collect()
    }

    /// The model the chat talks to now (the local model as `local/<id>`; the reasoning model
    /// when thinking picks it).
    pub(super) fn ai_chat_model(&self) -> String {
        match self.ai_provider() {
            Provider::Local => format!("local/{}", self.db.setting_or(keys::AI_LOCAL_MODEL, ai::LOCAL_MODELS[0].id)),
            provider => {
                let model = self.db.setting_or(keys::AI_MODEL, if provider == Provider::DeepSeek { ai::DEEPSEEK.model } else { "" }).trim().to_string();
                let config = AiConfig {
                    base_url: String::new(),
                    api_key: String::new(),
                    model,
                    mode: ApiMode::Chat,
                    fim: FimTemplate::Qwen,
                    max_tokens: 0,
                    thinking: ai::Thinking::from_id(&self.db.setting_or(keys::AI_THINKING, "default")),
                    thinking_style: self.ai_thinking_style(),
                    thinking_model: self.ai_thinking_model(),
                    language: String::new(),
                };
                config.chat_model().to_string()
            }
        }
    }

    /// The context window and longest answer of the chat's model (tokens, 0: automatic): as
    /// set in Settings for that model, else as known for it, else the general context size.
    pub(super) fn ai_model_tokens(&self) -> (u32, u32) {
        let model = self.ai_chat_model();
        if let Some(tokens) = self.ai_token_table().get(&model) {
            return *tokens;
        }
        if let Some(known) = ai::known_model(&model) {
            return (known.context, known.max_output);
        }
        (self.db.setting(keys::AI_CONTEXT).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0), 0)
    }

    /// The tokens of the chat's model; the local model starts again with a new context.
    pub(super) fn set_ai_model_tokens(&mut self, context: u32, output: u32) {
        let before = self.ai_model_tokens();
        let mut table = self.ai_token_table();
        table.insert(self.ai_chat_model(), (context, output));
        let value: serde_json::Map<String, serde_json::Value> = table.into_iter().map(|(model, (c, o))| (model, serde_json::json!([c, o]))).collect();
        self.db.set_setting(keys::AI_MODEL_TOKENS, &serde_json::Value::Object(value).to_string());
        if before.0 != context && self.ai_provider() == Provider::Local && self.ai.local.is_some() {
            self.start_local_ai();
        }
    }

    /// The thinking levels offered for the chat's model: those of the provider's style; for a
    /// reasoning effort, the ones set for this model (Settings > AI), all by default.
    pub(super) fn ai_thinking_levels(&self) -> Vec<ai::Thinking> {
        let style = self.ai_thinking_style();
        let levels = style.levels().to_vec();
        if style != ThinkingStyle::Effort {
            return levels;
        }
        match self.ai_level_table().get(&self.ai_chat_model()) {
            Some(offered) => levels.into_iter().filter(|l| *l == ai::Thinking::Default || offered.contains(l)).collect(),
            None => levels,
        }
    }

    fn ai_level_table(&self) -> HashMap<String, Vec<ai::Thinking>> {
        let value: serde_json::Value = self.db.setting(keys::AI_MODEL_LEVELS).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        value.as_object().into_iter().flatten().map(|(model, ids)| (model.clone(), ids.as_array().into_iter().flatten().filter_map(|id| id.as_str()).map(ai::Thinking::from_id).collect())).collect()
    }

    /// The levels offered for the chat's model.
    fn set_ai_thinking_levels(&mut self, levels: Vec<ai::Thinking>) {
        let mut table = self.ai_level_table();
        table.insert(self.ai_chat_model(), levels);
        let value: serde_json::Map<String, serde_json::Value> = table.into_iter().map(|(model, levels)| (model, serde_json::json!(levels.iter().map(|l| l.id()).collect::<Vec<_>>()))).collect();
        self.db.set_setting(keys::AI_MODEL_LEVELS, &serde_json::Value::Object(value).to_string());
    }

    /// The chat's model back to its known (or automatic) tokens.
    fn reset_ai_model_tokens(&mut self) {
        let mut table = self.ai_token_table();
        if table.remove(&self.ai_chat_model()).is_some() {
            let value: serde_json::Map<String, serde_json::Value> = table.into_iter().map(|(model, (c, o))| (model, serde_json::json!([c, o]))).collect();
            self.db.set_setting(keys::AI_MODEL_TOKENS, &serde_json::Value::Object(value).to_string());
        }
    }

    /// How the provider turns reasoning on: DeepSeek by model, OpenAI by effort, the local
    /// model by its chat template, an OpenAI-compatible server as set.
    pub(super) fn ai_thinking_style(&self) -> ThinkingStyle {
        match self.ai_provider() {
            Provider::Local => ThinkingStyle::Switch,
            Provider::OpenAi => ThinkingStyle::Effort,
            Provider::DeepSeek => ai::DEEPSEEK.style,
            Provider::Compatible => ThinkingStyle::from_id(&self.db.setting_or(keys::AI_THINKING_STYLE, "effort")),
        }
    }

    fn ai_thinking_model(&self) -> String {
        match self.ai_provider() {
            Provider::DeepSeek => self.db.setting_or(keys::AI_THINKING_MODEL, ai::DEEPSEEK.thinking_model).trim().to_string(),
            Provider::Compatible => self.db.setting_or(keys::AI_THINKING_MODEL, "").trim().to_string(),
            _ => String::new(),
        }
    }

    /// The language answers are written in: the interface's by default, none ("the language
    /// of the message"), or the one chosen.
    pub(super) fn ai_language(&self) -> String {
        match self.db.setting_or(keys::AI_LANGUAGE, "ide").as_str() {
            "ide" => match crate::core::i18n::current() {
                crate::core::i18n::Language::French => "French".into(),
                crate::core::i18n::Language::English => "English".into(),
            },
            "message" => String::new(),
            other => other.to_string(),
        }
    }

    pub(super) fn ai_provider(&self) -> Provider {
        Provider::from_id(&self.db.setting_or(keys::AI_PROVIDER, "local"))
    }

    /// The provider to talk to right now, if AI is enabled and reachable.
    pub(super) fn ai_config(&self) -> Option<AiConfig> {
        if !self.ai_enabled() {
            return None;
        }
        match self.ai_provider() {
            Provider::Local => self.ai.local.as_ref().filter(|_| self.ai.local_status == LocalStatus::Ready).map(|server| AiConfig {
                base_url: server.base_url(),
                api_key: String::new(),
                model: "local".into(),
                mode: ApiMode::Completions,
                fim: FimTemplate::Qwen,
                max_tokens: 64,
                thinking: ai::Thinking::from_id(&self.db.setting_or(keys::AI_THINKING, "default")),
                thinking_style: ThinkingStyle::Switch,
                thinking_model: String::new(),
                language: self.ai_language(),
            }),
            provider => {
                let base_url = self.db.setting_or(keys::AI_BASE_URL, provider.default_url());
                let model = self.db.setting_or(keys::AI_MODEL, if provider == Provider::DeepSeek { ai::DEEPSEEK.model } else { "" });
                (!base_url.trim().is_empty() && !model.trim().is_empty()).then(|| AiConfig {
                    base_url: base_url.trim().to_string(),
                    api_key: self.db.setting_or(keys::AI_API_KEY, ""),
                    model: model.trim().to_string(),
                    mode: ApiMode::from_id(&self.db.setting_or(keys::AI_MODE, "chat")),
                    fim: FimTemplate::from_id(&self.db.setting_or(keys::AI_FIM, "qwen")),
                    max_tokens: 96,
                    thinking: ai::Thinking::from_id(&self.db.setting_or(keys::AI_THINKING, "default")),
                    thinking_style: self.ai_thinking_style(),
                    thinking_model: self.ai_thinking_model(),
                    language: self.ai_language(),
                })
            }
        }
    }

    // ------------------------------------------------------------- smart ranking

    /// Installs a completion list, ranked with the usage statistics and the context.
    pub(super) fn apply_completion(&mut self, index: usize, items: Vec<CompletionItem>) {
        let smart = self.db.setting_bool(keys::COMPLETION_SMART, true);
        let boosts = if smart { self.completion_boosts(index, &items) } else { HashMap::new() };
        let ai_pick = self.ai_pick(index, &items);
        if let Some(doc) = self.docs.get_mut(index) {
            doc.set_completion_ranked(items, boosts, smart, ai_pick);
        }
    }

    /// Extra score per item: how often it was picked, whether it appears near the caret,
    /// and what the code before the word asks for (a type after `new`, an async method
    /// after `await`, a statement keyword at the start of a line).
    fn completion_boosts(&mut self, index: usize, items: &[CompletionItem]) -> HashMap<String, i32> {
        if !self.ai.usage_loaded {
            self.ai.usage = self.db.completion_usage();
            self.ai.usage_loaded = true;
        }
        let Some(doc) = self.docs.get(index) else { return HashMap::new() };
        let (line, _) = doc.caret_line_col();
        let word_start = doc.buffer.word_range(doc.sel.head).start;
        let before = doc.buffer.slice(doc.buffer.line_start(line)..word_start);
        let before = before.trim_end();
        let after_new = before.ends_with("new") && !before.ends_with(".new");
        let after_await = before.ends_with("await");
        let statement_start = before.is_empty() || before.ends_with('{') || before.ends_with('}') || before.ends_with(';');

        let mut nearby: HashSet<String> = HashSet::new();
        let first = line.saturating_sub(40);
        let last = (line + 40).min(doc.buffer.line_count().saturating_sub(1));
        for number in first..=last {
            for word in doc.buffer.line(number).split(|c: char| !Buffer::is_word_char(c)) {
                if word.len() > 1 {
                    nearby.insert(word.to_string());
                }
            }
        }

        let now = unix_now();
        let mut boosts = HashMap::new();
        for item in items {
            let mut boost = 0;
            if let Some((uses, last_used)) = self.ai.usage.get(&item.label) {
                boost += (*uses).min(20) as i32 * 25;
                boost += if now - last_used < 3_600 { 120 } else if now - last_used < 86_400 { 60 } else { 0 };
            }
            if nearby.contains(&item.label) {
                boost += 150;
            }
            let is_type = matches!(item.kind, 7 | 8 | 13 | 22 | 25);
            if after_new {
                boost += if is_type { 500 } else { -300 };
            }
            if after_await && item.label.ends_with("Async") {
                boost += 400;
            }
            if statement_start && item.kind == 14 && STATEMENT_KEYWORDS.contains(&item.label.as_str()) {
                boost += 200;
            }
            if boost != 0 {
                boosts.insert(item.label.clone(), boost);
            }
        }
        boosts
    }

    /// The item the model predicted for the word being typed, if it is in the list.
    fn ai_pick(&self, index: usize, items: &[CompletionItem]) -> Option<String> {
        if !self.db.setting_bool(keys::AI_RANK, true) {
            return None;
        }
        let doc = self.docs.get(index)?;
        let (path, start, word) = self.ai.prediction.as_ref()?;
        let word_start = doc.buffer.word_range(doc.sel.head).start;
        (path == &doc.path && *start == word_start && items.iter().any(|i| &i.label == word)).then(|| word.clone())
    }

    /// Saves the items the user picked, for the usage ranking.
    fn record_accepted(&mut self) {
        let now = unix_now();
        for index in 0..self.docs.len() {
            if let Some(label) = self.docs[index].accepted.take() {
                self.db.record_completion(&label, now);
                let entry = self.ai.usage.entry(label).or_insert((0, now));
                entry.0 += 1;
                entry.1 = now;
            }
        }
    }

    // ---------------------------------------------------------------- inline AI

    /// Called every frame: asks the model for a suggestion once the user pauses typing.
    pub(super) fn pump_ai(&mut self, now: f64) {
        self.record_accepted();
        self.auto_start_local();
        if self.ai.inflight || !self.ai_enabled() {
            return;
        }
        let inline = self.db.setting_bool(keys::AI_INLINE, true);
        let rank = self.db.setting_bool(keys::AI_RANK, true);
        if !inline && !rank {
            return;
        }
        let Some(config) = self.ai_config() else { return };
        let index = self.active;
        let Some(doc) = self.docs.get_mut(index) else { return };
        if doc.read_only || !doc.completes_while_typing() || doc.last_edit_time <= 0.0 || !doc.sel.is_empty() {
            return;
        }
        let version = doc.buffer.version;
        if doc.ghost_requested == Some(version) {
            return;
        }
        let idle = now - doc.last_edit_time;
        if idle < 0.35 {
            self.ctx.request_repaint_after_secs(0.1);
            return;
        }
        doc.ghost_requested = Some(version);
        // Only where an insertion makes sense: at the end of the line, before closing characters.
        let (line, column) = doc.caret_line_col();
        let rest: String = doc.buffer.line(line).chars().skip(column).collect();
        if !rest.chars().all(|c| c.is_whitespace() || ")]};,\"'".contains(c)) {
            return;
        }
        if !inline && doc.completion.is_none() {
            return;
        }
        let at = doc.sel.head;
        let prefix = doc.buffer.slice(at.saturating_sub(3_000)..at);
        let suffix = doc.buffer.slice(at..(at + 1_000).min(doc.buffer.len_chars()));
        let request = InlineRequest { file_name: doc.name.clone(), language: doc.language.label().to_string(), prefix, suffix };
        let path = doc.path.clone();
        self.ai.inflight = true;
        self.ai.generation += 1;
        let generation = self.ai.generation;
        self.spawn(move |tx, _| {
            let result = config.inline_completion(&request);
            let _ = tx.send(Msg::AiSuggestion { generation, path, version, at, result });
        });
    }

    pub(super) fn handle_ai_suggestion(&mut self, generation: u64, path: PathBuf, version: u64, at: usize, result: Result<String, String>) {
        if generation == self.ai.generation {
            self.ai.inflight = false;
        }
        let text = match result {
            Ok(text) => {
                self.ai.last_error = None;
                text
            }
            Err(error) => {
                self.ai.last_error = Some(error);
                return;
            }
        };
        let Some(index) = self.docs.iter().position(|d| d.path == path) else { return };
        let inline = self.db.setting_bool(keys::AI_INLINE, true);
        let doc = &mut self.docs[index];
        if doc.buffer.version != version || doc.sel.head != at || text.is_empty() {
            return;
        }
        // The identifier the model is completing: what is typed of it + the start of the suggestion.
        let word_start = doc.buffer.word_range(at).start;
        let typed = doc.buffer.slice(word_start..at);
        let continuation: String = text.chars().take_while(|c| Buffer::is_word_char(*c)).collect();
        let predicted = format!("{typed}{continuation}");
        if !predicted.is_empty() {
            self.ai.prediction = Some((path.clone(), word_start, predicted.clone()));
        }
        if inline {
            doc.ghost = Some(Ghost { at, version, text });
        }
        if doc.completion.is_some() && self.db.setting_bool(keys::AI_RANK, true) {
            let doc = &mut self.docs[index];
            let has = doc.completion.as_ref().map(|c| c.items.iter().any(|i| i.label == predicted)).unwrap_or(false);
            doc.set_ai_pick(has.then_some(predicted));
        }
    }

    // ---------------------------------------------------------------- local model

    fn auto_start_local(&mut self) {
        if !self.ai_enabled() || self.ai_provider() != Provider::Local || self.ai.local_status != LocalStatus::Off || self.sdk.installs.contains_key(LOCAL_AI_KEY) {
            return;
        }
        // Looking for the files costs a directory walk: do it every few seconds only.
        if self.ai.last_local_check.map(|t| t.elapsed() < Duration::from_secs(3)).unwrap_or(false) {
            return;
        }
        self.ai.last_local_check = Some(Instant::now());
        self.start_local_ai();
    }

    pub(super) fn start_local_ai(&mut self) {
        let model = ai::local_model(&self.db.setting_or(keys::AI_LOCAL_MODEL, ai::LOCAL_MODELS[0].id));
        let (Some(server), Some(weights)) = (ai::server_executable(&self.paths), ai::model_path(&self.paths, &model)) else {
            return; // nothing downloaded yet: the settings page offers the download
        };
        self.ai.local = None;
        self.ai.local_status = LocalStatus::Starting;
        let log = self.paths.logs.join("llama-server.log");
        let gpu = ai::installed_runtime(&self.paths).is_some_and(|r| r.uses_gpu());
        let context = self.ai_context();
        self.spawn(move |tx, _| {
            let _ = tx.send(Msg::LocalAiStarted(LocalServer::start(&server, &weights, &log, Duration::from_secs(300), gpu, context)));
        });
    }

    pub(super) fn stop_local_ai(&mut self) {
        self.ai.local = None;
        self.ai.local_status = LocalStatus::Off;
    }

    pub(super) fn handle_local_started(&mut self, result: Result<LocalServer, String>) {
        match result {
            Ok(server) if self.ai_enabled() && self.ai_provider() == Provider::Local => {
                self.ai.local = Some(server);
                self.ai.local_status = LocalStatus::Ready;
            }
            Ok(_) => self.ai.local_status = LocalStatus::Off, // settings changed meanwhile: drop it
            Err(error) => self.ai.local_status = LocalStatus::Failed(error),
        }
    }

    /// Downloads llama.cpp (when missing) and the model, then starts it.
    pub(super) fn install_local_ai(&mut self, model_id: &str) {
        let key = LOCAL_AI_KEY.to_string();
        if self.sdk.installs.contains_key(&key) {
            return;
        }
        let model = ai::local_model(model_id);
        self.db.set_setting(keys::AI_LOCAL_MODEL, model.id);
        self.db.set_setting(keys::AI_PROVIDER, Provider::Local.id());
        self.db.set_setting_bool(keys::AI_ENABLED, true);
        self.stop_local_ai();
        self.sdk.installs.insert(key.clone(), InstallProgress::Downloading { done: 0, total: 0 });
        let paths = self.paths.clone();
        let gpu = self.ai.gpu.clone().flatten();
        self.spawn_or({ let key = key.clone(); move |e| Msg::InstallDone(key, Err(e)) }, move |tx, ctx| {
            let report = |progress: InstallProgress| {
                let _ = tx.send(Msg::InstallProgress(key.clone(), progress));
                ctx.request_repaint();
            };
            let result = (|| {
                // The runtime for this machine: CUDA / Vulkan with a graphics card, else the CPU
                // (a CPU runtime installed before the card was used is replaced).
                let wanted = ai::wanted_runtime(gpu.as_ref());
                if ai::installed_runtime(&paths) != Some(wanted) {
                    ai::install_runtime(&paths, gpu.as_ref(), &CancelToken::new(), &report)?;
                }
                if ai::model_path(&paths, &model).is_none() {
                    ai::install_model(&paths, &model, &CancelToken::new(), &report)?;
                }
                Ok(())
            })();
            let _ = tx.send(Msg::InstallDone(key.clone(), result));
        });
    }

    // ------------------------------------------------------------- settings page

    pub(super) fn ai_settings_page(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let row = |ui: &mut Ui, title: &str, detail: &str, add: &mut dyn FnMut(&mut Ui)| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(330.0);
                    widgets::text(ui, title, widgets::label(), c.on_surface);
                    if !detail.is_empty() {
                        ui.add(egui::Label::new(egui::RichText::new(tr(detail)).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| add(ui));
            });
            ui.add_space(6.0);
        };

        widgets::text(ui, "COMPLETION", widgets::label_small(), c.primary);
        let mut smart = self.db.setting_bool(keys::COMPLETION_SMART, true);
        row(ui, "Smart ranking", "Orders suggestions by what you use most, what is near the caret and what the code expects (a type after new, an async method after await). Works without AI.", &mut |ui| {
            widgets::switch(ui, th, &mut smart);
        });
        self.db.set_setting_bool(keys::COMPLETION_SMART, smart);

        let mut enabled = self.ai_enabled();
        row(ui, "AI assistance", "A language model suggests the rest of the line (Tab to accept) and promotes the item it predicts in the completion list.", &mut |ui| {
            widgets::switch(ui, th, &mut enabled);
        });
        if enabled != self.ai_enabled() {
            self.db.set_setting_bool(keys::AI_ENABLED, enabled);
            if !enabled {
                self.stop_local_ai();
            }
        }

        ui.add_enabled_ui(enabled, |ui| {
            let mut inline = self.db.setting_bool(keys::AI_INLINE, true);
            row(ui, "Inline suggestions", "Grey text after the caret. Tab inserts it, Esc dismisses it, typing the same characters keeps it.", &mut |ui| {
                widgets::switch(ui, th, &mut inline);
            });
            self.db.set_setting_bool(keys::AI_INLINE, inline);
            let mut rank = self.db.setting_bool(keys::AI_RANK, true);
            row(ui, "AI-assisted ranking", "The item the model predicts is moved to the top of the completion list, with a sparkle.", &mut |ui| {
                widgets::switch(ui, th, &mut rank);
            });
            self.db.set_setting_bool(keys::AI_RANK, rank);

            ui.add_space(6.0);
            widgets::text(ui, "PROVIDER", widgets::label_small(), c.primary);
            let provider = self.ai_provider();
            let options = [(icons::MEMORY, "Local model"), (icons::CLOUD, "OpenAI"), (icons::TIPS_AND_UPDATES, "DeepSeek"), (icons::HUB, "OpenAI-compatible")];
            let selected = Provider::ALL.iter().position(|p| *p == provider).unwrap_or(0);
            if let Some(clicked) = widgets::segmented(ui, th, &options, selected) {
                let chosen = Provider::ALL[clicked];
                if chosen != provider {
                    self.db.set_setting(keys::AI_PROVIDER, chosen.id());
                    self.db.set_setting(keys::AI_BASE_URL, chosen.default_url());
                    self.db.set_setting(keys::AI_MODE, "chat");
                    // A preset brings its models (DeepSeek: chat, and reasoner for thinking).
                    if chosen == Provider::DeepSeek {
                        self.db.set_setting(keys::AI_MODEL, ai::DEEPSEEK.model);
                        self.db.set_setting(keys::AI_THINKING_MODEL, ai::DEEPSEEK.thinking_model);
                    } else if provider == Provider::DeepSeek {
                        self.db.set_setting(keys::AI_MODEL, "");
                        self.db.set_setting(keys::AI_THINKING_MODEL, "");
                    }
                    self.ai.models = None;
                    self.ai.test = None;
                    if chosen != Provider::Local {
                        self.stop_local_ai();
                    }
                }
            }
            ui.add_space(8.0);
            match self.ai_provider() {
                Provider::Local => self.local_model_settings(ui, th),
                provider => self.remote_settings(ui, th, provider),
            }

            // The chat: its language, the model's tokens and thinking, as in VS Code (also in the chat).
            ui.add_space(8.0);
            widgets::text(ui, "CHAT", widgets::label_small(), c.primary);
            let language = self.db.setting_or(keys::AI_LANGUAGE, "ide");
            let mut chosen_language = None;
            let ide_language = self.ai_language_label("ide");
            row(ui, "Answer language", "The language the AI writes its answers in (chat, explanations, security review). By default the language of the IDE.", &mut |ui| {
                let response = widgets::chip(ui, th, Some(icons::LANGUAGE), &self.ai_language_label(&language), false);
                egui::Popup::menu(&response).width(240.0).show(|ui| {
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        if widgets::menu_check(ui, th, language == "ide", &ide_language) {
                            chosen_language = Some("ide".to_string());
                        }
                        if widgets::menu_check(ui, th, language == "message", "Language of my message") {
                            chosen_language = Some("message".to_string());
                        }
                        ui.separator();
                        for name in ai::LANGUAGES {
                            if widgets::menu_check(ui, th, language == name, name) {
                                chosen_language = Some(name.to_string());
                            }
                        }
                    });
                });
            });
            if let Some(chosen) = chosen_language {
                self.db.set_setting(keys::AI_LANGUAGE, &chosen);
            }

            // The tokens of the model in use, as set here or known for it.
            let model = self.ai_chat_model();
            let (context, output) = self.ai_model_tokens();
            let (mut new_context, mut new_output) = (context, output);
            let known = ai::known_model(&model);
            let custom = self.ai_token_table().contains_key(&model);
            let model_label = model.strip_prefix("local/").unwrap_or(&model).to_string();
            let detail = match known {
                Some(known) => trf("For {0} (known: {1} of context, answers up to {2}). 0 lets NextIDE choose.", &[&model_label, &ai::context_label(known.context), &ai::context_label(known.max_output)]),
                None if model_label.is_empty() => tr("For the model in use. 0 lets NextIDE choose.").to_string(),
                None => trf("For {0}. 0 lets NextIDE choose. For the local model, the context it is started with.", &[&model_label]),
            };
            row(ui, "Context window", &detail, &mut |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if custom && widgets::icon_button(ui, th, icons::RESTART_ALT, "Back to the known values of the model").clicked() {
                    new_context = u32::MAX;
                }
                ui.add(egui::DragValue::new(&mut new_context).range(0..=4_000_000).speed(512.0).suffix(tr(" tokens")).custom_formatter(|v, _| if v == 0.0 { tr("Auto").to_string() } else { format!("{v:.0}") }));
                let response = widgets::icon_button(ui, th, icons::ARROW_DROP_DOWN, "Common sizes");
                egui::Popup::menu(&response).width(160.0).show(|ui| {
                    for tokens in ai::CONTEXT_SIZES.into_iter().chain([262_144, 1_048_576]) {
                        let label = if tokens == 0 { tr("Auto").to_string() } else { format!("{} tokens", ai::context_label(tokens)) };
                        if widgets::menu_check(ui, th, tokens == context, &label) {
                            new_context = tokens;
                        }
                    }
                });
            });
            row(ui, "Longest answer", "The most tokens an answer may take (the reasoning of a thinking model counts). 0 lets NextIDE choose.", &mut |ui| {
                ui.add(egui::DragValue::new(&mut new_output).range(0..=1_000_000).speed(256.0).suffix(tr(" tokens")).custom_formatter(|v, _| if v == 0.0 { tr("Auto").to_string() } else { format!("{v:.0}") }));
            });
            if new_context == u32::MAX {
                self.reset_ai_model_tokens();
            } else if (new_context, new_output) != (context, output) {
                self.set_ai_model_tokens(new_context, new_output);
            }

            let style = self.ai_thinking_style();
            let levels = self.ai_thinking_levels();
            let levels = levels.as_slice();
            if !levels.is_empty() {
                let thinking = ai::Thinking::from_id(&self.db.setting_or(keys::AI_THINKING, "default"));
                let mut chosen_thinking = thinking;
                let detail = match style {
                    ThinkingStyle::Models => trf("On, the reasoning model answers ({0}); off, the chat model ({1}).", &[&self.ai_thinking_model(), &self.db.setting_or(keys::AI_MODEL, ai::DEEPSEEK.model)]),
                    ThinkingStyle::Switch => tr("Turns the model's thinking on or off (enable_thinking of its chat template).").to_string(),
                    _ => tr("How much a reasoning model thinks before answering (reasoning effort). Models that do not reason ignore it.").to_string(),
                };
                row(ui, "Thinking", &detail, &mut |ui| {
                    let selected = levels.iter().position(|t| *t == thinking).or_else(|| (thinking != ai::Thinking::Off && thinking != ai::Thinking::Default).then(|| levels.len() - 1)).unwrap_or(0);
                    if levels.len() <= 4 {
                        let options: Vec<(&str, &str)> = levels.iter().map(|t| ("", thinking_label(style, *t))).collect();
                        if let Some(clicked) = widgets::segmented(ui, th, &options, selected) {
                            chosen_thinking = levels[clicked];
                        }
                    } else {
                        // Many levels (up to xhigh and max): a list.
                        egui::ComboBox::from_id_salt("ai-thinking").width(180.0).selected_text(egui::RichText::new(tr(thinking_label(style, levels[selected]))).font(widgets::body())).show_ui(ui, |ui| {
                            for level in levels {
                                if ui.selectable_label(*level == levels[selected], tr(thinking_label(style, *level))).clicked() {
                                    chosen_thinking = *level;
                                }
                            }
                        });
                    }
                });
                if chosen_thinking != thinking {
                    self.db.set_setting(keys::AI_THINKING, chosen_thinking.id());
                }
                // The levels this model offers (an effort): xhigh and max for the models that take them.
                if style == ThinkingStyle::Effort {
                    let offered = levels.to_vec();
                    let mut toggled = None;
                    row(ui, "Levels of this model", "The thinking levels offered for this model (sent as its reasoning effort): untick those it does not accept.", &mut |ui| {
                        ui.horizontal_wrapped(|ui| {
                            // Laid out from the right: the levels in reverse, to read low to max.
                            for level in ai::Thinking::ALL.into_iter().rev().filter(|l| *l != ai::Thinking::Default) {
                                if widgets::chip(ui, th, None, level.label(), offered.contains(&level)).clicked() {
                                    toggled = Some(level);
                                }
                            }
                        });
                    });
                    if let Some(level) = toggled {
                        let mut next: Vec<ai::Thinking> = offered.into_iter().filter(|l| *l != ai::Thinking::Default).collect();
                        if let Some(at) = next.iter().position(|l| *l == level) {
                            next.remove(at);
                        } else {
                            next.push(level);
                        }
                        next.sort_by_key(|l| ai::Thinking::ALL.iter().position(|a| a == l));
                        self.set_ai_thinking_levels(next);
                    }
                }
            }

            ui.add_space(8.0);
            widgets::text(ui, "TRY IT", widgets::label_small(), c.primary);
            ui.horizontal(|ui| {
                let ready = self.ai_config().is_some();
                ui.add_enabled_ui(ready && !self.ai.test_busy, |ui| {
                    if widgets::button(ui, th, Btn::Tonal, Some(icons::AUTO_AWESOME), if self.ai.test_busy { "Asking…" } else { "Test a completion" }).clicked() {
                        self.test_ai();
                    }
                });
                if !ready {
                    widgets::text(ui, "Finish the provider setup first.", widgets::small(), c.outline);
                }
            });
            match &self.ai.test {
                Some(Ok((text, seconds))) => {
                    widgets::card(ui, c.surface_container_highest, |ui| {
                        ui.set_width(ui.available_width());
                        widgets::text(ui, trf("var total = Calculator.Add(1, 2);\nConsole.WriteLine(  ← suggested in {0}s:", &[&format!("{seconds:.2}")]), widgets::small(), c.on_surface_variant);
                        ui.label(egui::RichText::new(if text.is_empty() { tr("(nothing)") } else { text.as_str() }).font(widgets::mono(12.5)).color(c.on_surface));
                    });
                }
                Some(Err(error)) => {
                    ui.add(egui::Label::new(egui::RichText::new(error.as_str()).font(widgets::small()).color(c.error)).wrap());
                }
                None => {}
            }
            if let Some(error) = &self.ai.last_error {
                ui.add(egui::Label::new(egui::RichText::new(trf("Last request failed: {0}", &[error])).font(widgets::small()).color(c.error)).wrap());
            }
        });

        ui.add_space(10.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new(tr("Privacy: the code around the caret is sent to the provider you choose. The local model keeps everything on this machine. The API key is stored in nextide.db next to the executable."))
                    .font(widgets::small())
                    .color(c.outline),
            )
            .wrap(),
        );
    }

    /// The label of an answer-language setting ("Same as the IDE (French)").
    pub(super) fn ai_language_label(&self, id: &str) -> String {
        match id {
            "ide" => trf("Same as the IDE ({0})", &[tr(match crate::core::i18n::current() {
                crate::core::i18n::Language::French => "French",
                crate::core::i18n::Language::English => "English",
            })]),
            "message" => tr("Language of my message").to_string(),
            other => tr(other).to_string(),
        }
    }

    /// Looks for an NVIDIA card (once, in the background).
    pub(super) fn detect_gpu(&mut self) {
        if self.ai.gpu.is_some() || self.ai.gpu_detecting {
            return;
        }
        self.ai.gpu_detecting = true;
        self.spawn(move |tx, _| {
            let _ = tx.send(Msg::GpuDetected(crate::core::gpu::detect_nvidia(), crate::core::gpu::system_memory_mb()));
        });
    }

    pub(super) fn on_gpu_detected(&mut self, gpu: Option<crate::core::gpu::Gpu>, ram_mb: Option<u64>) {
        self.ai.gpu_detecting = false;
        self.ai.gpu = Some(gpu);
        self.ai.ram_mb = ram_mb;
    }

    fn local_model_settings(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        self.detect_gpu();
        let gpu = self.ai.gpu.clone().flatten();
        let recommended = ai::recommended_model(gpu.as_ref().map(|g| g.vram_mb), self.ai.ram_mb);
        let runtime = ai::installed_runtime(&self.paths);
        let wanted = ai::wanted_runtime(gpu.as_ref());
        // The machine: graphics card, where the model runs.
        widgets::card(ui, c.surface_container, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                widgets::icon(ui, if gpu.is_some() { icons::DEVELOPER_BOARD } else { icons::MEMORY }, 22.0, if gpu.is_some() { c.success } else { c.on_surface_variant });
                ui.vertical(|ui| {
                    match (&self.ai.gpu, &gpu) {
                        (None, _) => {
                            widgets::text(ui, "Looking for a graphics card…", widgets::label(), c.on_surface);
                        }
                        (Some(_), Some(card)) => {
                            widgets::text(ui, card.summary(), widgets::label(), c.on_surface);
                            let place = match runtime {
                                Some(r) if r.uses_gpu() => trf("Models run on the graphics card ({0}).", &[tr(r.label())]),
                                Some(_) => trf("The runtime installed uses the CPU: download a model (or click Use the graphics card) to switch to {0}.", &[tr(wanted.label())]),
                                None => trf("Models will run on the graphics card ({0}): all their layers in its memory.", &[tr(wanted.label())]),
                            };
                            ui.add(egui::Label::new(egui::RichText::new(place).font(widgets::small()).color(c.on_surface_variant)).wrap());
                        }
                        (Some(_), None) => {
                            widgets::text(ui, "No NVIDIA graphics card found", widgets::label(), c.on_surface);
                            let memory = self.ai.ram_mb.map(|m| trf(" ({0} GB of memory)", &[&format!("{:.0}", m as f64 / 1024.0)])).unwrap_or_default();
                            ui.add(egui::Label::new(egui::RichText::new(trf("Models run on the CPU{0}: the small ones are recommended.", &[&memory])).font(widgets::small()).color(c.on_surface_variant)).wrap());
                        }
                    }
                });
                if gpu.is_some() && runtime.is_some_and(|r| !r.uses_gpu()) {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let busy = self.sdk.installs.contains_key(LOCAL_AI_KEY);
                        ui.add_enabled_ui(!busy, |ui| {
                            if widgets::button(ui, th, Btn::Tonal, Some(icons::BOLT), "Use the graphics card").clicked() {
                                let current = self.db.setting_or(keys::AI_LOCAL_MODEL, ai::LOCAL_MODELS[0].id);
                                self.install_local_ai(&current);
                            }
                        });
                    });
                }
            });
        });
        ui.add_space(6.0);
        let current = self.db.setting_or(keys::AI_LOCAL_MODEL, recommended.id);
        let installing = self.sdk.installs.get(LOCAL_AI_KEY).cloned();
        let mut install: Option<&'static str> = None;
        let mut delete: Option<&'static str> = None;
        let mut select: Option<&'static str> = None;
        for model in ai::LOCAL_MODELS {
            let downloaded = ai::model_path(&self.paths, &model).is_some();
            let chosen = current == model.id;
            widgets::card(ui, if chosen { c.secondary_container } else { c.surface_container_highest }, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    widgets::icon(ui, if model.min_vram_mb > 0 { icons::DEVELOPER_BOARD } else { icons::MEMORY }, 22.0, if chosen { c.on_secondary_container } else { c.primary });
                    let too_big = model.min_vram_mb > 0 && gpu.as_ref().is_none_or(|g| (model.min_vram_mb as u64) > g.vram_mb);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            widgets::text(ui, model.title, widgets::title(), if chosen { c.on_secondary_container } else { c.on_surface });
                            if model.id == recommended.id {
                                widgets::badge(ui, tr(if gpu.is_some() { "Recommended for your graphics card" } else { "Recommended for your computer" }), c.success, c.surface);
                            }
                        });
                        widgets::text(ui, format!("{} · {}", tr(model.detail), format_size(model.size_mb as u64 * 1024 * 1024)), widgets::small(), c.on_surface_variant);
                        if too_big {
                            let need = trf("Needs {0} GB of video memory to run fast; on the CPU it is slow.", &[&format!("{:.0}", model.min_vram_mb as f64 / 1024.0)]);
                            widgets::text(ui, need, widgets::small(), c.warning);
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if downloaded {
                            if widgets::icon_button(ui, th, icons::DELETE, "Delete the model file").clicked() {
                                delete = Some(model.id);
                            }
                            if !chosen && widgets::button(ui, th, Btn::Text, None, "Use").clicked() {
                                select = Some(model.id);
                            }
                            widgets::badge(ui, tr("downloaded"), c.tertiary_container, c.on_tertiary_container);
                        } else {
                            ui.add_enabled_ui(installing.is_none(), |ui| {
                                if widgets::button(ui, th, Btn::Filled, Some(icons::DOWNLOAD), "Download").clicked() {
                                    install = Some(model.id);
                                }
                            });
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
        if let Some(progress) = installing {
            let (text, fraction) = match progress {
                InstallProgress::Downloading { done, total } if total > 0 => (trf("Downloading… {0} / {1}", &[&format_size(done), &format_size(total)]), Some(done as f32 / total as f32)),
                InstallProgress::Downloading { done, .. } => (trf("Downloading… {0}", &[&format_size(done)]), None),
                InstallProgress::Verifying => ("Verifying…".to_string(), None),
                InstallProgress::Extracting => ("Unpacking the llama.cpp runtime…".to_string(), None),
            };
            widgets::text(ui, text, widgets::small(), c.on_surface);
            widgets::progress(ui, th, fraction, 0.0);
        }

        let runtime = ai::server_executable(&self.paths).is_some();
        let (glyph, color, status) = match &self.ai.local_status {
            LocalStatus::Ready => (icons::CHECK_CIRCLE, c.success, trf("Running on {0}", &[&self.ai.local.as_ref().map(|s| s.base_url()).unwrap_or_default()])),
            LocalStatus::Starting => (icons::HOURGLASS_EMPTY, c.primary, tr("Loading the model…").to_string()),
            LocalStatus::Failed(error) => (icons::ERROR, c.error, trf("Could not start: {0}", &[error])),
            LocalStatus::Off if !runtime => (icons::INFO, c.outline, tr("The llama.cpp runtime (≈ 20–40 MB, from GitHub) is downloaded with the first model.").to_string()),
            LocalStatus::Off => (icons::INFO, c.outline, tr("Stopped. It starts automatically when AI assistance is on.").to_string()),
        };
        ui.horizontal(|ui| {
            widgets::icon(ui, glyph, 16.0, color);
            ui.add(egui::Label::new(egui::RichText::new(status).font(widgets::small()).color(c.on_surface_variant)).wrap());
        });
        ui.horizontal(|ui| {
            let can_start = runtime && ai::model_path(&self.paths, &ai::local_model(&current)).is_some();
            if matches!(self.ai.local_status, LocalStatus::Ready | LocalStatus::Starting) {
                if widgets::button(ui, th, Btn::Text, Some(icons::STOP), "Stop").clicked() {
                    self.stop_local_ai();
                    self.ai.local_status = LocalStatus::Failed(tr("Stopped by the user.").into());
                }
            } else if can_start && widgets::button(ui, th, Btn::Tonal, Some(icons::PLAY_ARROW), "Start").clicked() {
                self.start_local_ai();
            }
        });

        if let Some(id) = install {
            self.install_local_ai(id);
        }
        if let Some(id) = select {
            self.db.set_setting(keys::AI_LOCAL_MODEL, id);
            self.stop_local_ai();
        }
        if let Some(id) = delete {
            if current == id {
                self.stop_local_ai();
            }
            if let Err(error) = ai::delete_model(&self.paths, &ai::local_model(id)) {
                self.error(error);
            }
        }
    }

    fn remote_settings(&mut self, ui: &mut Ui, th: &Theme, provider: Provider) {
        let c = th.c;
        let default_url = provider.default_url();
        let mut base_url = self.db.setting_or(keys::AI_BASE_URL, default_url);
        let mut api_key = self.db.setting_or(keys::AI_API_KEY, "");
        let mut model = self.db.setting_or(keys::AI_MODEL, if provider == Provider::DeepSeek { ai::DEEPSEEK.model } else { "" });

        widgets::text(ui, "Base URL (OpenAI API v1)", widgets::label_small(), c.on_surface_variant);
        if widgets::text_field(ui, th, &mut base_url, default_url, Some(icons::LANGUAGE), 0.0, false).changed() {
            self.db.set_setting(keys::AI_BASE_URL, base_url.trim());
        }
        if provider == Provider::Compatible {
            widgets::text(ui, "Ollama: http://localhost:11434/v1 · LM Studio: http://localhost:1234/v1 · vLLM / llama.cpp: http://host:8000/v1", widgets::small(), c.outline);
        }
        ui.add_space(4.0);
        widgets::text(ui, "API key", widgets::label_small(), c.on_surface_variant);
        if widgets::secret_field(ui, th, &mut api_key, if provider == Provider::Compatible { "Optional" } else { "sk-…" }).changed() {
            self.db.set_setting(keys::AI_API_KEY, api_key.trim());
        }
        if provider == Provider::DeepSeek {
            ui.horizontal(|ui| {
                widgets::text(ui, "A key from the DeepSeek platform:", widgets::small(), c.outline);
                ui.hyperlink_to(egui::RichText::new(ai::DEEPSEEK.keys_page).font(widgets::small()), ai::DEEPSEEK.keys_page);
            });
        }
        ui.add_space(4.0);
        widgets::text(ui, "Model", widgets::label_small(), c.on_surface_variant);
        ui.horizontal(|ui| {
            let hint = match provider {
                Provider::OpenAi => "gpt-4o-mini",
                Provider::DeepSeek => ai::DEEPSEEK.model,
                _ => "qwen2.5-coder:1.5b",
            };
            if widgets::text_field(ui, th, &mut model, hint, Some(icons::MEMORY), ui.available_width() - 150.0, false).changed() {
                self.db.set_setting(keys::AI_MODEL, model.trim());
            }
            ui.add_enabled_ui(!self.ai.models_busy && !base_url.trim().is_empty(), |ui| {
                if widgets::button(ui, th, Btn::Tonal, Some(icons::REFRESH), "List models").clicked() {
                    self.fetch_ai_models();
                }
            });
        });
        match &self.ai.models {
            Some(Ok(models)) if !models.is_empty() => {
                let mut picked = None;
                ui.horizontal_wrapped(|ui| {
                    for name in models.iter().take(60) {
                        if widgets::chip(ui, th, None, name, *name == model).clicked() {
                            picked = Some(name.clone());
                        }
                    }
                });
                if let Some(name) = picked {
                    self.db.set_setting(keys::AI_MODEL, &name);
                }
            }
            Some(Ok(_)) => {
                widgets::text(ui, "The provider lists no models.", widgets::small(), c.outline);
            }
            Some(Err(error)) => {
                ui.add(egui::Label::new(egui::RichText::new(error.as_str()).font(widgets::small()).color(c.error)).wrap());
            }
            None => {}
        }

        // How thinking is turned on: DeepSeek by its reasoner model; an OpenAI-compatible server
        // as its models need.
        if provider == Provider::Compatible {
            ui.add_space(6.0);
            let style = self.ai_thinking_style();
            ui.horizontal(|ui| {
                widgets::text(ui, "Thinking", widgets::small(), c.on_surface_variant);
                let options: Vec<(&str, &str)> = ThinkingStyle::ALL.iter().map(|s| ("", s.label())).collect();
                if let Some(clicked) = widgets::segmented(ui, th, &options, ThinkingStyle::ALL.iter().position(|s| *s == style).unwrap_or(0)) {
                    self.db.set_setting(keys::AI_THINKING_STYLE, ThinkingStyle::ALL[clicked].id());
                }
            });
            let help = match style {
                ThinkingStyle::Effort => "reasoning_effort low / medium / high / xhigh / max: OpenAI-style reasoning models (o-series, GPT-5, gpt-oss…).",
                ThinkingStyle::Models => "One model reasons and another answers at once (like deepseek-reasoner and deepseek-chat): thinking picks the model.",
                ThinkingStyle::Switch => "chat_template_kwargs.enable_thinking: hybrid models such as Qwen3 on vLLM, SGLang, llama.cpp or LM Studio.",
                ThinkingStyle::None => "The model does not reason, or decides alone: no thinking setting is sent.",
            };
            widgets::text(ui, help, widgets::small(), c.outline);
        }
        if matches!(provider, Provider::DeepSeek | Provider::Compatible) && self.ai_thinking_style() == ThinkingStyle::Models {
            ui.add_space(4.0);
            let mut thinking_model = self.ai_thinking_model();
            widgets::text(ui, "Thinking model (used when thinking is on)", widgets::label_small(), c.on_surface_variant);
            let hint = if provider == Provider::DeepSeek { ai::DEEPSEEK.thinking_model } else { "deepseek-r1:14b" };
            if widgets::text_field(ui, th, &mut thinking_model, hint, Some(icons::TIPS_AND_UPDATES), ui.available_width() - 150.0, false).changed() {
                self.db.set_setting(keys::AI_THINKING_MODEL, thinking_model.trim());
            }
            if let Some(Ok(models)) = &self.ai.models {
                let mut picked = None;
                ui.horizontal_wrapped(|ui| {
                    for name in models.iter().take(60) {
                        if widgets::chip(ui, th, None, name, *name == thinking_model).clicked() {
                            picked = Some(name.clone());
                        }
                    }
                });
                if let Some(name) = picked {
                    self.db.set_setting(keys::AI_THINKING_MODEL, &name);
                }
            }
        }

        ui.add_space(6.0);
        let mode = ApiMode::from_id(&self.db.setting_or(keys::AI_MODE, "chat"));
        row_mode(ui, th, mode, |chosen| self.db.set_setting(keys::AI_MODE, chosen.id()));
        if mode == ApiMode::Completions {
            let fim = FimTemplate::from_id(&self.db.setting_or(keys::AI_FIM, "qwen"));
            let options: Vec<(&str, &str)> = FimTemplate::ALL.iter().map(|t| ("", t.title())).collect();
            ui.horizontal(|ui| {
                widgets::text(ui, "Fill-in-the-middle format", widgets::small(), c.on_surface_variant);
                if let Some(clicked) = widgets::segmented(ui, th, &options, FimTemplate::ALL.iter().position(|t| *t == fim).unwrap_or(0)) {
                    self.db.set_setting(keys::AI_FIM, FimTemplate::ALL[clicked].id());
                }
            });
        }
    }

    pub(super) fn fetch_ai_models(&mut self) {
        let provider = self.ai_provider();
        let config = AiConfig {
            base_url: self.db.setting_or(keys::AI_BASE_URL, provider.default_url()),
            api_key: self.db.setting_or(keys::AI_API_KEY, ""),
            model: String::new(),
            mode: ApiMode::Chat,
            fim: FimTemplate::Qwen,
            max_tokens: 1,
            thinking: ai::Thinking::Default,
            thinking_style: ThinkingStyle::None,
            thinking_model: String::new(),
            language: String::new(),
        };
        self.ai.models_busy = true;
        self.spawn(move |tx, _| {
            let _ = tx.send(Msg::AiModels(config.list_models()));
        });
    }

    pub(super) fn handle_ai_models(&mut self, result: Result<Vec<String>, String>) {
        self.ai.models_busy = false;
        self.ai.models = Some(result);
    }

    fn test_ai(&mut self) {
        let Some(config) = self.ai_config() else { return };
        self.ai.test_busy = true;
        self.ai.test = None;
        self.spawn(move |tx, _| {
            let request = InlineRequest {
                file_name: "Program.cs".into(),
                language: "C#".into(),
                prefix: "using System;\n\nvar total = Calculator.Add(1, 2);\nConsole.WriteLine(".into(),
                suffix: ");\n\nstatic class Calculator\n{\n    public static int Add(int left, int right) => left + right;\n}\n".into(),
            };
            let started = Instant::now();
            let result = config.inline_completion(&request).map(|text| (text, started.elapsed().as_secs_f32()));
            let _ = tx.send(Msg::AiTest(result));
        });
    }

    pub(super) fn handle_ai_test(&mut self, result: Result<(String, f32), String>) {
        self.ai.test_busy = false;
        self.ai.test = Some(result);
    }
}

/// A thinking level as the provider's style names it (On / Off for a switch or a second model).
pub(super) fn thinking_label(style: ThinkingStyle, level: ai::Thinking) -> &'static str {
    match (style, level) {
        (_, ai::Thinking::Default) => "Default",
        (ThinkingStyle::Models | ThinkingStyle::Switch, ai::Thinking::Off) => "Off",
        (ThinkingStyle::Models | ThinkingStyle::Switch, _) => "On",
        (_, level) => level.label(),
    }
}

fn row_mode(ui: &mut Ui, th: &Theme, mode: ApiMode, mut set: impl FnMut(ApiMode)) {
    ui.horizontal(|ui| {
        widgets::text(ui, "Endpoint", widgets::small(), th.c.on_surface_variant);
        let options = [("", "Chat completions"), ("", "Completions (FIM)")];
        if let Some(clicked) = widgets::segmented(ui, th, &options, if mode == ApiMode::Chat { 0 } else { 1 }) {
            set(if clicked == 0 { ApiMode::Chat } else { ApiMode::Completions });
        }
    });
}
