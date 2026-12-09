//! The AI chat, in a panel on the right like the chat of VS Code: conversations kept per
//! solution, answers streamed and rendered as Markdown with code blocks that can be copied or
//! inserted at the caret, slash commands (/explain, /fix, /tests, /doc…), the active file or
//! selection sent as context (a chip turns it off), `#` references to files, the selection,
//! the problems and the solution, a model picker and the history of the chats.

use super::ai::Provider;
use super::app::{App, Msg};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::ai::AiConfig;
use crate::core::build::Severity;
use crate::core::chat::{self, ContextItem, Conversation, Message, Reference, Role, SlashCommand};
use crate::core::db::keys;
use crate::core::docs::{Block, parse_markdown};
use crate::core::i18n::{tr, trf};
use crate::core::process::CancelToken;
use crate::core::syntax::Language;
use egui::text::{CCursor, CCursorRange};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Id, Key, Layout, Margin, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) const MIN_WIDTH: f32 = 300.0;
pub(super) const MAX_WIDTH: f32 = 900.0;
/// Conversations kept per solution.
const KEEP: usize = 50;

/// Context added to the next request with the paperclip.
#[derive(Debug, Clone, PartialEq)]
pub enum Attachment {
    File(PathBuf),
    Selection { path: PathBuf, first: usize, last: usize, text: String, fence: &'static str },
    Problems,
    Solution,
}

pub struct Stream {
    generation: u64,
    cancel: CancelToken,
}

struct Rendered {
    len: usize,
    at: Instant,
    blocks: Arc<Vec<Block>>,
}

/// An entry of the `/` and `#` completion list above the input.
struct Suggestion {
    glyph: &'static str,
    label: String,
    detail: String,
    insert: String,
}

pub struct ChatState {
    pub width: f32,
    loaded: bool,
    /// The solution whose conversations are shown ("" without one).
    solution_key: Option<String>,
    pub conversation: Conversation,
    pub input: String,
    pub streaming: Option<Stream>,
    generation: u64,
    /// The active file (or its selection) goes with each request.
    pub editor_context: bool,
    pub attached: Vec<Attachment>,
    pub focus_input: bool,
    input_height: f32,
    suggestion: usize,
    /// The completion list was closed with Escape for this word.
    dismissed: Option<(usize, String)>,
    rendered: RefCell<HashMap<usize, Rendered>>,
    /// Files of the solution, relative to its root, for `#file:`.
    files: Option<Arc<Vec<String>>>,
    scroll_to_bottom: bool,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            width: 400.0,
            loaded: false,
            solution_key: None,
            conversation: Conversation::default(),
            input: String::new(),
            streaming: None,
            generation: 0,
            editor_context: true,
            attached: vec![],
            focus_input: false,
            input_height: 118.0,
            suggestion: 0,
            dismissed: None,
            rendered: RefCell::new(HashMap::new()),
            files: None,
            scroll_to_bottom: false,
        }
    }
}

enum Action {
    Send(String),
    Stop,
    New,
    Load(i64),
    Delete(i64),
    Copy(String),
    Insert(String),
    Retry,
    Edit(usize),
    ToggleEditor,
    Detach(usize),
    Attach(Attachment),
    Type(String),
    SetModel(String),
    SetContext(u32),
    SetThinking(crate::core::ai::Thinking),
    RefreshModels,
    OpenSettings,
    Close,
}

fn ago(unix: i64) -> String {
    let seconds = (chat::now() - unix).max(0);
    match seconds {
        0..=59 => tr("just now").into(),
        60..=3599 => trf("{0} min ago", &[&(seconds / 60).to_string()]),
        3600..=86_399 => trf("{0} h ago", &[&(seconds / 3600).to_string()]),
        _ => trf("{0} d ago", &[&(seconds / 86_400).to_string()]),
    }
}

fn input_id() -> Id {
    Id::unique("chat-input")
}

impl App {
    // ------------------------------------------------------------------- state

    /// Settings on first use, and the conversations of the open solution: switching solution
    /// brings back its most recent chat.
    pub(super) fn chat_sync(&mut self) {
        if !self.chat.loaded {
            self.chat.loaded = true;
            self.chat.width = self.db.setting_f32(keys::CHAT_WIDTH, 400.0).clamp(MIN_WIDTH, MAX_WIDTH);
            self.chat.editor_context = self.db.setting_bool(keys::CHAT_EDITOR_CONTEXT, true);
        }
        let key = self.solution.as_ref().map(|s| s.path.to_string_lossy().to_string()).unwrap_or_default();
        if self.chat.solution_key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.chat_stop();
        self.chat.solution_key = Some(key.clone());
        self.chat.files = None;
        self.chat.attached.clear();
        let conversation = self
            .db
            .chat_sessions(&key)
            .first()
            .map(|(id, title, _)| Conversation { id: Some(*id), title: title.clone(), messages: Conversation::messages_from_json(&self.db.chat_messages(*id).unwrap_or_default()) })
            .unwrap_or_default();
        self.chat_set_conversation(conversation);
    }

    fn chat_set_conversation(&mut self, conversation: Conversation) {
        self.chat.conversation = conversation;
        self.chat.rendered.borrow_mut().clear();
        self.chat.scroll_to_bottom = true;
    }

    pub(super) fn toggle_chat(&mut self) {
        self.chat_sync();
        self.toggle_tool(super::app::Tool::Chat);
        self.chat.focus_input = self.layout.visible(super::app::Tool::Chat);
    }

    pub(super) fn chat_cursor_to_end(&self) {
        set_cursor(&self.ctx, self.chat.input.chars().count());
    }

    pub(super) fn show_chat(&mut self) {
        self.chat_sync();
        self.show_tool(super::app::Tool::Chat);
        self.chat.focus_input = true;
    }

    fn chat_new(&mut self) {
        self.chat_stop();
        self.chat_set_conversation(Conversation::default());
        self.chat.focus_input = true;
    }

    fn chat_save(&mut self) {
        if self.chat.conversation.messages.is_empty() {
            return;
        }
        let key = self.chat.solution_key.clone().unwrap_or_default();
        let conversation = &mut self.chat.conversation;
        if conversation.title.is_empty() {
            if let Some(first) = conversation.messages.iter().find(|m| m.role == Role::User) {
                conversation.title = match chat::slash_command(&first.text) {
                    Some((command, "")) if !first.context.is_empty() => format!("/{} {}", command.name, first.context.join(", ")),
                    _ => Conversation::title_from(&first.text),
                };
            }
        }
        if let Some(id) = self.db.save_chat(conversation.id, &key, &conversation.title, chat::now(), &conversation.to_json(), KEEP) {
            conversation.id = Some(id);
        }
    }

    pub(super) fn chat_stop(&mut self) {
        if let Some(stream) = self.chat.streaming.take() {
            stream.cancel.cancel();
            if let Some(last) = self.chat.conversation.messages.last_mut().filter(|m| m.role == Role::Assistant) {
                last.error.get_or_insert_with(|| "Stopped.".into());
            }
            self.chat_save();
        }
    }

    /// From the editor: run a slash command on the selection (or the active file), or add the
    /// selection to the next request when `command` is empty.
    pub(super) fn ask_ai(&mut self, command: &str) {
        self.show_chat();
        if command.is_empty() {
            if let Some(attachment) = self.selection_attachment() {
                if !self.chat.attached.contains(&attachment) {
                    self.chat.attached.push(attachment);
                }
            }
            return;
        }
        self.chat_send(format!("/{command}"), true);
    }

    fn selection_attachment(&self) -> Option<Attachment> {
        let doc = self.docs.get(self.active).filter(|d| !d.sel.is_empty())?;
        let range = doc.sel.range();
        let first = doc.buffer.line_col(range.start).0 + 1;
        let last = doc.buffer.line_col(range.end.saturating_sub(1).max(range.start)).0 + 1;
        let extension = doc.path.extension().and_then(|e| e.to_str()).unwrap_or("");
        Some(Attachment::Selection { path: doc.path.clone(), first, last, text: doc.buffer.slice(range), fence: chat::fence_for(extension) })
    }

    // ----------------------------------------------------------------- context

    fn chat_relative(&self, path: &Path) -> String {
        let root = self.solution.as_ref().map(|s| s.root.as_path());
        match root.and_then(|root| path.strip_prefix(root).ok()) {
            Some(relative) => relative.to_string_lossy().replace('\\', "/"),
            None => path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string_lossy().to_string()),
        }
    }

    fn chat_files(&mut self) -> Arc<Vec<String>> {
        if let Some(files) = &self.chat.files {
            return files.clone();
        }
        let mut files: Vec<String> = match &self.solution {
            Some(solution) => crate::core::index::source_files(&solution.root).iter().filter_map(|p| p.strip_prefix(&solution.root).ok().map(|r| r.to_string_lossy().replace('\\', "/"))).collect(),
            None => self.docs.iter().map(|d| d.path.to_string_lossy().to_string()).collect(),
        };
        files.sort_by_key(|f| (f.matches('/').count(), f.to_lowercase()));
        let files = Arc::new(files);
        self.chat.files = Some(files.clone());
        files
    }

    /// A file named in a `#file:` reference: relative to the solution, absolute, or the end of
    /// a path of the solution.
    fn chat_resolve(&mut self, name: &str) -> Option<PathBuf> {
        let path = PathBuf::from(name);
        if path.is_absolute() && path.is_file() {
            return Some(path);
        }
        let root = self.solution.as_ref().map(|s| s.root.clone())?;
        if root.join(&path).is_file() {
            return Some(root.join(path));
        }
        let wanted = name.replace('\\', "/").to_lowercase();
        let files = self.chat_files();
        files.iter().find(|f| f.to_lowercase() == wanted || f.to_lowercase().ends_with(&format!("/{wanted}"))).map(|f| root.join(f))
    }

    fn file_item(&self, path: &Path, label_prefix: &str) -> Option<ContextItem> {
        let text = match self.docs.iter().find(|d| d.path == path) {
            Some(doc) => doc.buffer.text(),
            None => std::fs::read_to_string(path).ok()?,
        };
        let relative = self.chat_relative(path);
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| relative.clone());
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        Some(ContextItem { label: name, title: format!("{label_prefix}{relative}"), fence: chat::fence_for(extension).into(), body: text })
    }

    fn selection_item(&self, attachment: &Attachment) -> Option<ContextItem> {
        let Attachment::Selection { path, first, last, text, fence } = attachment else { return None };
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let lines = if first == last { format!("{first}") } else { format!("{first}-{last}") };
        Some(ContextItem { label: format!("{name}:{lines}"), title: format!("Selection in {}, lines {lines}", self.chat_relative(path)), fence: (*fence).into(), body: text.clone() })
    }

    /// The problems of the build and of the open files (of one file when `only` is set).
    fn chat_problems(&self, only: Option<&Path>) -> String {
        let label = |severity: Severity| match severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
            Severity::Hint => "hint",
        };
        // Errors first, so that they survive the cut.
        let cached = self.problems();
        let mut problems: Vec<super::panels::Problem> = cached.iter().map(super::panels::OwnedProblem::view).collect();
        problems.retain(|p| only.is_none_or(|only| p.path.is_some_and(|path| crate::core::paths::same_path(path, only))));
        let mut lines: Vec<String> = Vec::new();
        for p in problems {
            let place = p.path.map(|f| format!("{}:{}:{} ", self.chat_relative(f), p.line, p.column + 1)).unwrap_or_default();
            lines.push(format!("{place}{} {}: {}", label(p.severity), p.code, p.message));
        }
        lines.dedup();
        lines.truncate(200);
        if lines.is_empty() { "No problems reported.".into() } else { lines.join("\n") }
    }

    fn solution_item(&mut self) -> Option<ContextItem> {
        let solution = self.solution.clone()?;
        let mut body = format!("Solution {}\nProjects:\n", solution.name);
        for project in &solution.projects {
            body.push_str(&format!("- {} ({}, {}) {}\n", project.name, project.kind.label(), project.target_frameworks.join(", "), self.chat_relative(&project.path)));
        }
        let files = self.chat_files();
        body.push_str(&format!("Files ({}):\n", files.len()));
        for file in files.iter().take(400) {
            body.push_str(file);
            body.push('\n');
        }
        Some(ContextItem { label: "Solution".into(), title: "Projects and files of the solution".into(), fence: String::new(), body })
    }

    /// What is sent with a request: its `#` references, the attachments and the active file or
    /// selection. Also returns what could not be found.
    fn chat_context(&mut self, text: &str, command: Option<&SlashCommand>, force_editor: bool) -> (Vec<ContextItem>, Vec<String>) {
        let mut items: Vec<ContextItem> = Vec::new();
        let mut missing = Vec::new();
        let references = chat::references(text);
        // The Protobuf Explorer's tab is an empty page: not sent.
        let active = self.docs.get(self.active).map(|d| d.path.clone()).filter(|p| self.protos.page.as_ref() != Some(p));
        let selection = self.selection_attachment();
        let explicit_editor = references.iter().any(|r| matches!(r, Reference::Selection | Reference::Editor));

        if (self.chat.editor_context || force_editor) && !explicit_editor {
            match (&selection, &active) {
                (Some(selection), _) => items.extend(self.selection_item(selection)),
                (None, Some(path)) => {
                    if let Some(mut item) = self.file_item(path, "Active file ") {
                        let line = self.docs[self.active].caret_line_col().0 + 1;
                        item.title.push_str(&format!(" (caret on line {line})"));
                        items.push(item);
                    }
                }
                _ => {}
            }
        }
        for reference in references {
            match reference {
                Reference::File(name) => match self.chat_resolve(&name).and_then(|p| self.file_item(&p, "File ")) {
                    Some(item) => items.push(item),
                    None => missing.push(trf("File not found: {0}", &[&name])),
                },
                Reference::Selection => match &selection {
                    Some(selection) => items.extend(self.selection_item(selection)),
                    None => missing.push(tr("Nothing is selected in the editor.").into()),
                },
                Reference::Editor => match &active {
                    Some(path) => items.extend(self.file_item(path, "Active file ")),
                    None => missing.push(tr("No file is open.").into()),
                },
                Reference::Problems => items.push(ContextItem { label: "Problems".into(), title: "Problems of the solution".into(), fence: String::new(), body: self.chat_problems(None) }),
                Reference::Solution => items.extend(self.solution_item()),
            }
        }
        for attachment in self.chat.attached.clone() {
            match &attachment {
                Attachment::File(path) => match self.file_item(path, "File ") {
                    Some(item) => items.push(item),
                    None => missing.push(trf("Cannot read {0}", &[&path.display().to_string()])),
                },
                Attachment::Selection { .. } => items.extend(self.selection_item(&attachment)),
                Attachment::Problems => items.push(ContextItem { label: "Problems".into(), title: "Problems of the solution".into(), fence: String::new(), body: self.chat_problems(None) }),
                Attachment::Solution => items.extend(self.solution_item()),
            }
        }
        // /fix also sends the problems of the file it fixes.
        if command.is_some_and(|c| c.name == "fix") {
            if let Some(path) = &active {
                let problems = self.chat_problems(Some(path));
                if !problems.starts_with("No problems") {
                    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    items.push(ContextItem { label: trf("Problems of {0}", &[&name]), title: format!("Problems of {}", self.chat_relative(path)), fence: String::new(), body: problems });
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        items.retain(|item| seen.insert(item.title.clone()));
        (items, missing)
    }

    fn chat_solution_summary(&self) -> Option<String> {
        let solution = self.solution.as_ref()?;
        let mut text = format!("{}\n", solution.name);
        for project in solution.projects.iter().take(40) {
            text.push_str(&format!("- {} ({}{})\n", project.name, project.kind.label(), if project.target_frameworks.is_empty() { String::new() } else { format!(", {}", project.target_frameworks.join(", ")) }));
        }
        if let Some(doc) = self.docs.get(self.active) {
            text.push_str(&format!("Active file: {}\n", self.chat_relative(&doc.path)));
        }
        Some(text)
    }

    // ---------------------------------------------------------------- requests

    pub(super) fn chat_send(&mut self, text: String, force_editor: bool) {
        self.chat_sync();
        let text = text.trim().to_string();
        if text.is_empty() || self.chat.streaming.is_some() {
            return;
        }
        let command = chat::slash_command(&text).map(|c| c.0);
        match command.map(|c| c.name) {
            Some("new" | "clear") => {
                self.chat.input.clear();
                self.chat_new();
                return;
            }
            Some("help") => {
                self.chat.input.clear();
                self.chat.conversation.messages.push(Message::user(&text, String::new(), vec![]));
                self.chat.conversation.messages.push(Message { text: chat::HELP.into(), ..Message::assistant("NextIDE") });
                self.chat.scroll_to_bottom = true;
                self.chat_save();
                return;
            }
            _ => {}
        }
        let Some(config) = self.ai_config() else {
            self.error("Connect an AI provider in Settings › AI to use the chat.");
            return;
        };
        let (context, missing) = self.chat_context(&text, command, force_editor);
        if !missing.is_empty() {
            self.toast(missing.join(" · "), Some(Severity::Warning));
        }
        // The command is replaced by its instructions; what follows it is the question.
        let question = chat::slash_command(&text).map(|c| c.1).unwrap_or(&text);
        let prompt = chat::user_prompt(question, command, &context);
        let labels = context.iter().map(|c| c.label.clone()).collect();
        self.chat.conversation.messages.push(Message::user(&text, prompt, labels));
        self.chat.input.clear();
        self.chat.attached.clear();
        self.chat.dismissed = None;
        self.chat_request(config);
    }

    /// Asks for the answer to the last request, streamed into a new message.
    fn chat_request(&mut self, config: AiConfig) {
        let local = self.ai_provider() == Provider::Local;
        let model = if local { "Local model".to_string() } else { config.chat_model().to_string() };
        // The model's context window (tokens, about 3.5 characters each) holds the answer too;
        // the longest answer as set for the model, else a quarter of the window.
        let (context, output) = self.ai_model_tokens();
        let (budget, max_tokens) = match context {
            0 if local => (14_000, if output > 0 { output } else { 1024 }),
            0 => (120_000, if output > 0 { output } else { 4096 }),
            tokens => {
                let answer = if output > 0 { output.min(tokens / 2).max(256) } else { (tokens / 4).clamp(256, 4096) };
                (((tokens.saturating_sub(answer)) as usize) * 7 / 2, answer)
            }
        };
        let system = chat::system_prompt(self.chat_solution_summary().as_deref(), &config.language);
        let turns = chat::build_messages(&system, &self.chat.conversation.messages, budget);
        self.chat.conversation.messages.push(Message::assistant(&model));
        self.chat.generation += 1;
        let generation = self.chat.generation;
        let cancel = CancelToken::new();
        self.chat.streaming = Some(Stream { generation, cancel: cancel.clone() });
        self.chat.scroll_to_bottom = true;
        self.chat_save();
        self.spawn(move |tx, ctx| {
            let pending = std::cell::RefCell::new((String::new(), String::new(), Instant::now()));
            // Sent every 40 ms at most: (answer, reasoning).
            let flush = |force: bool| {
                let mut pending = pending.borrow_mut();
                if !force && pending.2.elapsed() < Duration::from_millis(40) {
                    return;
                }
                if !pending.1.is_empty() {
                    let _ = tx.send(Msg::ChatReasoning { generation, text: std::mem::take(&mut pending.1) });
                }
                if !pending.0.is_empty() {
                    let _ = tx.send(Msg::ChatDelta { generation, text: std::mem::take(&mut pending.0) });
                }
                ctx.request_repaint();
                pending.2 = Instant::now();
            };
            let result = config.chat_stream(
                &turns,
                max_tokens,
                &|| cancel.is_cancelled(),
                &mut |text| {
                    pending.borrow_mut().0.push_str(text);
                    flush(false);
                },
                &mut |text| {
                    pending.borrow_mut().1.push_str(text);
                    flush(false);
                },
            );
            flush(true);
            let _ = tx.send(Msg::ChatDone { generation, error: result.err() });
        });
    }

    pub(super) fn on_chat_reasoning(&mut self, generation: u64, text: String) {
        if self.chat.streaming.as_ref().is_some_and(|s| s.generation == generation) {
            if let Some(last) = self.chat.conversation.messages.last_mut().filter(|m| m.role == Role::Assistant) {
                last.reasoning.push_str(&text);
            }
        }
    }

    pub(super) fn on_chat_delta(&mut self, generation: u64, text: String) {
        if self.chat.streaming.as_ref().is_some_and(|s| s.generation == generation) {
            if let Some(last) = self.chat.conversation.messages.last_mut().filter(|m| m.role == Role::Assistant) {
                last.text.push_str(&text);
            }
        }
    }

    pub(super) fn on_chat_done(&mut self, generation: u64, error: Option<String>) {
        if !self.chat.streaming.as_ref().is_some_and(|s| s.generation == generation) {
            return;
        }
        self.chat.streaming = None;
        if let Some(last) = self.chat.conversation.messages.last_mut().filter(|m| m.role == Role::Assistant) {
            last.error = error.or_else(|| last.text.trim().is_empty().then(|| "The model returned an empty answer.".to_string()));
        }
        self.chat_save();
    }

    fn chat_apply(&mut self, action: Action) {
        match action {
            Action::Send(text) => self.chat_send(text, false),
            Action::Stop => self.chat_stop(),
            Action::New => self.chat_new(),
            Action::Load(id) => {
                self.chat_stop();
                if let Some(json) = self.db.chat_messages(id) {
                    let title = self.db.chat_sessions(self.chat.solution_key.as_deref().unwrap_or("")).into_iter().find(|s| s.0 == id).map(|s| s.1).unwrap_or_default();
                    self.chat_set_conversation(Conversation { id: Some(id), title, messages: Conversation::messages_from_json(&json) });
                }
            }
            Action::Delete(id) => {
                if self.chat.conversation.id == Some(id) {
                    self.chat_stop();
                    self.chat_set_conversation(Conversation::default());
                }
                self.db.delete_chat(id);
            }
            Action::Copy(text) => {
                self.ctx.copy_text(text);
                self.toast("Copied to the clipboard", None);
            }
            Action::Insert(code) => match self.docs.get_mut(self.active).filter(|d| !d.read_only) {
                Some(doc) => {
                    doc.insert(&code, false);
                    doc.request_focus = true;
                    doc.reveal = true;
                    let name = doc.name.clone();
                    self.toast(trf("Inserted in {0}", &[&name]), None);
                }
                None => self.error("Open a file to insert the code."),
            },
            Action::Retry => {
                if self.chat.streaming.is_none() {
                    if self.chat.conversation.messages.last().is_some_and(|m| m.role == Role::Assistant) {
                        self.chat.conversation.messages.pop();
                    }
                    self.chat.rendered.borrow_mut().clear();
                    match self.ai_config() {
                        Some(config) if self.chat.conversation.messages.last().is_some_and(|m| m.role == Role::User) => self.chat_request(config),
                        Some(_) => {}
                        None => self.error("Connect an AI provider in Settings › AI to use the chat."),
                    }
                }
            }
            Action::Edit(index) => {
                if self.chat.streaming.is_none() && index < self.chat.conversation.messages.len() {
                    self.chat.input = self.chat.conversation.messages[index].text.clone();
                    self.chat.conversation.messages.truncate(index);
                    self.chat.rendered.borrow_mut().clear();
                    self.chat.focus_input = true;
                    if self.chat.conversation.messages.is_empty() {
                        if let Some(id) = self.chat.conversation.id.take() {
                            self.db.delete_chat(id);
                        }
                        self.chat.conversation.title.clear();
                    } else {
                        self.chat_save();
                    }
                }
            }
            Action::ToggleEditor => {
                self.chat.editor_context = !self.chat.editor_context;
                self.db.set_setting_bool(keys::CHAT_EDITOR_CONTEXT, self.chat.editor_context);
            }
            Action::Detach(index) => {
                if index < self.chat.attached.len() {
                    self.chat.attached.remove(index);
                }
            }
            Action::Attach(attachment) => {
                if !self.chat.attached.contains(&attachment) {
                    self.chat.attached.push(attachment);
                }
                self.chat.focus_input = true;
            }
            Action::Type(text) => {
                if !self.chat.input.is_empty() && !self.chat.input.ends_with(char::is_whitespace) {
                    self.chat.input.push(' ');
                }
                self.chat.input.push_str(&text);
                self.chat.dismissed = None;
                set_cursor(&self.ctx, self.chat.input.chars().count());
                self.chat.focus_input = true;
            }
            Action::SetModel(model) => self.db.set_setting(keys::AI_MODEL, &model),
            Action::SetContext(tokens) => self.set_ai_context(tokens),
            Action::SetThinking(thinking) => self.db.set_setting(keys::AI_THINKING, thinking.id()),
            Action::RefreshModels => self.fetch_ai_models(),
            Action::OpenSettings => self.open_settings(super::dialogs::SettingsTab::Ai),
            Action::Close => self.toggle_chat(),
        }
    }

    // --------------------------------------------------------------------- UI

    /// The chat panel, on the right of the editor. `GAP` is the space kept for the sash.
    pub(super) fn chat_panel(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let full = ui.max_rect();
        let mut actions: Vec<Action> = Vec::new();
        let config = self.ai_config();

        // Header: title, new chat, history, close.
        let header = Rect::from_min_max(full.min, pos2(full.right(), full.top() + 46.0));
        ui.scope_builder(UiBuilder::new().max_rect(header.shrink2(vec2(12.0, 0.0))).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            widgets::icon(ui, icons::SMART_TOY, 20.0, c.primary);
            widgets::text(ui, "Chat", FontId::new(14.5, super::theme::medium()), c.on_surface);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let close = trf("Close ({0})", &[&self.keymap.label(super::keymap::Command::ToggleChat)]);
                if widgets::icon_button(ui, th, icons::RIGHT_PANEL_CLOSE, &close).clicked() {
                    actions.push(Action::Close);
                }
                let history = widgets::icon_button(ui, th, icons::HISTORY, "Chat history");
                egui::Popup::menu(&history).width(330.0).show(|ui| {
                    ui.set_min_width(320.0);
                    let sessions = self.db.chat_sessions(self.chat.solution_key.as_deref().unwrap_or(""));
                    widgets::section(ui, th, if self.solution.is_some() { "Chats of this solution" } else { "Chats" });
                    if sessions.is_empty() {
                        widgets::text(ui, "   No chat yet.", widgets::small(), c.outline);
                    }
                    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                        for (id, title, updated) in sessions {
                            let current = self.chat.conversation.id == Some(id);
                            let (row, response) = widgets::row(ui, th, ("chat-session", id), 40.0, current);
                            ui.painter().text(pos2(row.left() + 20.0, row.center().y), Align2::CENTER_CENTER, icons::CHAT_BUBBLE, widgets::icon_font(16.0), if current { c.on_secondary_container } else { c.on_surface_variant });
                            let text_width = row.width() - 76.0;
                            widgets::paint_text_clipped(ui, pos2(row.left() + 36.0, row.center().y - 7.0), text_width, &title, widgets::body(), c.on_surface);
                            widgets::paint_text_clipped(ui, pos2(row.left() + 36.0, row.center().y + 9.0), text_width, &ago(updated), widgets::small(), c.outline);
                            let delete = Rect::from_center_size(pos2(row.right() - 22.0, row.center().y), vec2(28.0, 28.0));
                            let delete_response = ui.interact(delete, Id::unique(("chat-delete", id)), Sense::click()).on_hover_text(tr("Delete this chat"));
                            if response.hovered() || delete_response.hovered() {
                                if delete_response.hovered() {
                                    ui.painter().circle_filled(delete.center(), 14.0, Theme::alpha(c.on_surface, 0.1));
                                }
                                ui.painter().text(delete.center(), Align2::CENTER_CENTER, icons::DELETE, widgets::icon_font(17.0), c.on_surface_variant);
                            }
                            if delete_response.clicked() {
                                actions.push(Action::Delete(id));
                            } else if response.clicked() {
                                actions.push(Action::Load(id));
                                ui.close();
                            }
                        }
                    });
                });
                if widgets::icon_button(ui, th, icons::ADD_COMMENT, "New chat").clicked() {
                    actions.push(Action::New);
                }
                if !self.chat.conversation.title.is_empty() {
                    let width = ui.available_width() - 8.0;
                    if width > 40.0 {
                        let (rect, _) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
                        widgets::paint_text_clipped(ui, pos2(rect.left(), rect.center().y), width, &self.chat.conversation.title, widgets::small(), c.outline);
                    }
                }
            });
        });
        ui.painter().hline(full.left() + 12.0..=full.right() - 12.0, header.bottom(), Stroke::new(1.0, c.outline_variant));

        // Input at the bottom (its height is measured on the previous frame), messages between.
        let input_rect = Rect::from_min_max(pos2(full.left() + 10.0, full.bottom() - 10.0 - self.chat.input_height), pos2(full.right() - 10.0, full.bottom() - 10.0));
        let messages = Rect::from_min_max(pos2(full.left(), header.bottom() + 1.0), pos2(full.right(), input_rect.top() - 6.0));
        ui.scope_builder(UiBuilder::new().max_rect(messages), |ui| {
            ui.set_clip_rect(messages.intersect(ui.clip_rect()));
            self.chat_messages(ui, th, config.is_some(), &mut actions);
        });
        let used = ui
            .scope_builder(UiBuilder::new().max_rect(input_rect).layout(Layout::top_down(Align::Min)), |ui| self.chat_input(ui, th, config.as_ref(), input_rect, &mut actions))
            .response
            .rect
            .height();
        if (used - self.chat.input_height).abs() > 0.5 {
            self.chat.input_height = used.max(60.0);
            ui.ctx().request_repaint();
        }
        for action in actions {
            self.chat_apply(action);
        }
    }

    fn chat_messages(&mut self, ui: &mut Ui, th: &Theme, ready: bool, actions: &mut Vec<Action>) {
        let c = th.c;
        if self.chat.conversation.messages.is_empty() {
            ui.add_space((ui.available_height() * 0.16).min(80.0));
            ui.vertical_centered(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                ui.painter().circle_filled(rect.center(), 32.0, c.primary_container);
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::SMART_TOY, widgets::icon_font(34.0), c.on_primary_container);
                ui.add_space(12.0);
                widgets::text(ui, "Ask NextIDE AI", FontId::new(17.0, super::theme::medium()), c.on_surface);
                ui.add_space(4.0);
                if !ready {
                    widgets::text(ui, "Connect an AI provider to chat about your code:\nOpenAI, any compatible server (Ollama, LM Studio…) or the local model.", widgets::small(), c.on_surface_variant);
                    ui.add_space(12.0);
                    if widgets::button(ui, th, Btn::Filled, Some(icons::SETTINGS), "Set up AI").clicked() {
                        actions.push(Action::OpenSettings);
                    }
                    return;
                }
                widgets::text(ui, "Answers use the active file or selection.\nType / for commands and # to add context.", widgets::small(), c.on_surface_variant);
            });
            if !ready {
                return;
            }
            ui.add_space(18.0);
            let width = ui.available_width().min(340.0);
            for (glyph, title, detail, request) in [
                (icons::LIGHTBULB, "/explain", "Explain the selection or the active file", "/explain"),
                (icons::BUG_REPORT, "/fix", "Fix the problems of the code", "/fix"),
                (icons::SCIENCE, "/tests", "Generate unit tests", "/tests"),
                (icons::ARTICLE, "/doc", "Add documentation comments", "/doc"),
                (icons::WARNING, "#problems", "What is wrong in my code?", "#problems What is wrong and how do I fix it?"),
            ] {
                ui.horizontal(|ui| {
                    ui.add_space(((ui.available_width() - width) / 2.0).max(12.0));
                    let (rect, response) = ui.allocate_exact_size(vec2(width, 40.0), Sense::click());
                    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                    let painter = ui.painter();
                    painter.rect_filled(rect, CornerRadius::same(12), if response.hovered() { c.surface_container_highest } else { c.surface_container });
                    painter.text(pos2(rect.left() + 20.0, rect.center().y), Align2::CENTER_CENTER, glyph, widgets::icon_font(18.0), c.primary);
                    painter.text(pos2(rect.left() + 38.0, rect.center().y), Align2::LEFT_CENTER, title, FontId::new(12.5, super::theme::medium()), c.on_surface);
                    let x = rect.left() + 46.0 + widgets::text_width(ui, title, &FontId::new(12.5, super::theme::medium()));
                    widgets::paint_text_clipped(ui, pos2(x, rect.center().y), rect.right() - x - 10.0, tr(detail), widgets::small(), c.on_surface_variant);
                    if response.clicked() {
                        actions.push(Action::Send(request.to_string()));
                    }
                });
                ui.add_space(6.0);
            }
            return;
        }

        let streaming = self.chat.streaming.is_some();
        let scroll_to_bottom = std::mem::take(&mut self.chat.scroll_to_bottom);
        let count = self.chat.conversation.messages.len();
        egui::ScrollArea::vertical().id_salt("chat-messages").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            ui.add_space(10.0);
            let width = ui.available_width() - 28.0;
            for index in 0..count {
                let message = &self.chat.conversation.messages[index];
                let last = index + 1 == count;
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        match message.role {
                            Role::User => user_message(ui, th, message, index, width, !streaming, actions),
                            Role::Assistant => {
                                // NextIDE's own answers (/help) are interface text; the model's are not.
                                let text = if message.model == "NextIDE" { tr(&message.text) } else { message.text.as_str() };
                                let blocks = self.chat_blocks(index, text, last && streaming);
                                assistant_message(ui, th, message, index, &blocks, width, last, last && streaming, actions);
                            }
                        }
                    });
                });
                ui.add_space(14.0);
            }
            if scroll_to_bottom {
                ui.scroll_to_cursor(Some(Align::BOTTOM));
            }
        });
    }

    /// The Markdown of a message, parsed once (at most every 120 ms while it streams).
    fn chat_blocks(&self, index: usize, text: &str, streaming: bool) -> Arc<Vec<Block>> {
        let mut cache = self.chat.rendered.borrow_mut();
        if let Some(rendered) = cache.get(&index) {
            if rendered.len == text.len() || (streaming && rendered.at.elapsed() < Duration::from_millis(120)) {
                if streaming {
                    self.ctx.request_repaint_after(Duration::from_millis(120));
                }
                return rendered.blocks.clone();
            }
        }
        let blocks = Arc::new(parse_markdown(text, Language::Plain));
        cache.insert(index, Rendered { len: text.len(), at: Instant::now(), blocks: blocks.clone() });
        blocks
    }

    fn chat_input(&mut self, ui: &mut Ui, th: &Theme, config: Option<&AiConfig>, rect: Rect, actions: &mut Vec<Action>) {
        let c = th.c;
        let id = input_id();
        let streaming = self.chat.streaming.is_some();
        let focused = ui.memory(|m| m.has_focus(id));
        if std::mem::take(&mut self.chat.focus_input) {
            ui.memory_mut(|m| m.request_focus(id));
        }

        // Completion of `/` commands and `#` references, driven by the keyboard.
        let cursor = egui::text_edit::TextEditState::load(ui.ctx(), id).and_then(|s| s.cursor.char_range()).map(|r| r.primary.index.0).unwrap_or_else(|| self.chat.input.chars().count());
        let (start, suggestions) = self.chat_suggestions(cursor);
        let open_list = focused && !suggestions.is_empty();
        if open_list {
            self.chat.suggestion = self.chat.suggestion.min(suggestions.len() - 1);
            let (up, down, accept, escape) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab),
                    i.consume_key(Modifiers::NONE, Key::Escape),
                )
            });
            if up {
                self.chat.suggestion = (self.chat.suggestion + suggestions.len() - 1) % suggestions.len();
            }
            if down {
                self.chat.suggestion = (self.chat.suggestion + 1) % suggestions.len();
            }
            if escape {
                self.chat.dismissed = Some((start, self.chat.input.chars().skip(start).take(cursor - start).collect()));
            }
            if accept {
                let chosen = &suggestions[self.chat.suggestion];
                self.accept_suggestion(start, cursor, &chosen.insert);
            }
        } else if focused {
            self.chat.suggestion = 0;
            let (send, recall) = ui.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::Enter), self.chat.input.is_empty() && i.consume_key(Modifiers::NONE, Key::ArrowUp)));
            if send && !streaming && !self.chat.input.trim().is_empty() {
                actions.push(Action::Send(self.chat.input.clone()));
            }
            if recall {
                if let Some(previous) = self.chat.conversation.messages.iter().rev().find(|m| m.role == Role::User) {
                    self.chat.input = previous.text.clone();
                    set_cursor(ui.ctx(), self.chat.input.chars().count());
                }
            }
        }

        // The card.
        let width = rect.width();
        let frame_rect_start = ui.cursor().min;
        let response = egui::Frame::NONE
            .fill(c.surface_container_high)
            .corner_radius(CornerRadius::same(16))
            .stroke(Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { c.primary } else { c.outline_variant }))
            .inner_margin(Margin { left: 10, right: 8, top: 8, bottom: 6 })
            .show(ui, |ui| {
                ui.set_width(width - 20.0);
                // Context chips.
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    let attach = widgets::icon_button_colored(ui, th, icons::ATTACH_FILE, "Add context", c.on_surface_variant, 26.0);
                    self.attach_menu(&attach, th, actions);
                    if let Some(doc) = self.docs.get(self.active).filter(|d| self.protos.page.as_ref() != Some(&d.path)) {
                        let name = doc.name.clone();
                        let label = match self.selection_attachment() {
                            Some(Attachment::Selection { first, last, .. }) if first == last => format!("{name}:{first}"),
                            Some(Attachment::Selection { first, last, .. }) => format!("{name}:{first}-{last}"),
                            _ => name,
                        };
                        let on = self.chat.editor_context;
                        let tip = if on { "Sent with the request (the selection, else the whole file). Click to stop sending it." } else { "Not sent. Click to send the active file with the request." };
                        if context_chip(ui, th, if on { icons::VISIBILITY } else { icons::VISIBILITY_OFF }, &label, on, false).0.on_hover_text(tr(tip)).clicked() {
                            actions.push(Action::ToggleEditor);
                        }
                    }
                    for (index, attachment) in self.chat.attached.iter().enumerate() {
                        let (glyph, label) = match attachment {
                            Attachment::File(path) => (icons::DESCRIPTION, path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
                            Attachment::Selection { path, first, last, .. } => (icons::SEGMENT, format!("{}:{first}-{last}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())),
                            Attachment::Problems => (icons::WARNING, tr("Problems").to_string()),
                            Attachment::Solution => (icons::ACCOUNT_TREE, tr("Solution").to_string()),
                        };
                        if context_chip(ui, th, glyph, &label, true, true).1 {
                            actions.push(Action::Detach(index));
                        }
                    }
                });
                ui.add_space(2.0);
                let hint = if streaming { "Answering…" } else if config.is_some() { "Ask about your code. / for commands, # for context" } else { "Connect an AI provider in Settings › AI" };
                let output = egui::TextEdit::multiline(&mut self.chat.input)
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .hint_text(egui::RichText::new(tr(hint)).color(Theme::alpha(c.on_surface_variant, 0.7)))
                    .font(widgets::body())
                    .text_color(c.on_surface)
                    .desired_rows(2)
                    .desired_width(ui.available_width())
                    .return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                    .show(ui);
                if output.response.response.changed() {
                    self.chat.dismissed = None;
                }
                // Model and send.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    self.model_chip(ui, th, config, actions);
                    if config.is_some() {
                        self.chat_option_chips(ui, th, actions);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if streaming {
                            if widgets::icon_button_tonal(ui, th, icons::STOP, "Stop", c.error_container, c.on_error_container).clicked() {
                                actions.push(Action::Stop);
                            }
                        } else {
                            let can_send = config.is_some() && !self.chat.input.trim().is_empty();
                            ui.add_enabled_ui(can_send, |ui| {
                                if widgets::icon_button_tonal(ui, th, icons::ARROW_UPWARD_ALT, "Send (Enter)", c.primary, c.on_primary).clicked() {
                                    actions.push(Action::Send(self.chat.input.clone()));
                                }
                            });
                        }
                    });
                });
            });
        let _ = frame_rect_start;

        // The completion list floats above the card.
        if open_list {
            let card = response.response.rect;
            let mut chosen: Option<String> = None;
            egui::Area::new(Id::unique("chat-suggestions"))
                .order(egui::Order::Foreground)
                .pivot(Align2::LEFT_BOTTOM)
                .fixed_pos(pos2(card.left(), card.top() - 4.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::NONE
                        .fill(c.surface_container_highest)
                        .corner_radius(CornerRadius::same(12))
                        .stroke(Stroke::new(1.0, c.outline_variant))
                        .shadow(egui::Shadow { offset: [0, 2], blur: 10, spread: 0, color: Color32::from_black_alpha(40) })
                        .inner_margin(Margin::same(4))
                        .show(ui, |ui| {
                            ui.set_width(card.width() - 8.0);
                            egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                                for (index, item) in suggestions.iter().enumerate() {
                                    let (row, response) = ui.allocate_exact_size(vec2(card.width() - 8.0, 30.0), Sense::click());
                                    let selected = index == self.chat.suggestion;
                                    if selected || response.hovered() {
                                        ui.painter().rect_filled(row, CornerRadius::same(8), if selected { c.secondary_container } else { Theme::alpha(c.on_surface, 0.06) });
                                    }
                                    if selected {
                                        ui.scroll_to_rect(row, None);
                                    }
                                    ui.painter().text(pos2(row.left() + 16.0, row.center().y), Align2::CENTER_CENTER, item.glyph, widgets::icon_font(16.0), c.on_surface_variant);
                                    let label_font = FontId::new(12.5, super::theme::medium());
                                    let label_width = widgets::text_width(ui, &item.label, &label_font).min(row.width() * 0.6);
                                    widgets::paint_text_clipped(ui, pos2(row.left() + 32.0, row.center().y), row.width() * 0.6, &item.label, label_font, c.on_surface);
                                    let x = row.left() + 42.0 + label_width;
                                    widgets::paint_text_clipped(ui, pos2(x, row.center().y), row.right() - x - 8.0, &item.detail, widgets::small(), c.outline);
                                    if response.clicked() {
                                        chosen = Some(item.insert.clone());
                                    }
                                }
                            });
                        });
                });
            if let Some(insert) = chosen {
                self.accept_suggestion(start, cursor, &insert);
                ui.memory_mut(|m| m.request_focus(id));
            }
        }
    }

    /// The word being typed at `cursor` and what it can become.
    fn chat_suggestions(&mut self, cursor: usize) -> (usize, Vec<Suggestion>) {
        let chars: Vec<char> = self.chat.input.chars().collect();
        let cursor = cursor.min(chars.len());
        let start = chars[..cursor].iter().rposition(|c| c.is_whitespace()).map(|i| i + 1).unwrap_or(0);
        let word: String = chars[start..cursor].iter().collect();
        if word.is_empty() || self.chat.dismissed.as_ref().is_some_and(|(s, w)| *s == start && *w == word) {
            return (start, vec![]);
        }
        let mut items = Vec::new();
        if let Some(name) = word.strip_prefix('/').filter(|_| chars[..start].iter().all(|c| c.is_whitespace())) {
            let name = name.to_lowercase();
            for command in chat::COMMANDS.iter().filter(|c| c.name.starts_with(&name) && c.name != "clear") {
                items.push(Suggestion { glyph: icons::BOLT, label: format!("/{}", command.name), detail: tr(command.description).into(), insert: format!("/{} ", command.name) });
            }
        } else if let Some(reference) = word.strip_prefix('#') {
            if let Some(query) = reference.strip_prefix("file:") {
                let query = query.trim_matches('`').to_lowercase();
                let files = self.chat_files();
                let mut matches: Vec<(u8, &String)> = files
                    .iter()
                    .filter_map(|f| {
                        let lower = f.to_lowercase();
                        let name = lower.rsplit('/').next().unwrap_or(&lower);
                        if query.is_empty() || name.starts_with(&query) {
                            Some((0, f))
                        } else if name.contains(&query) {
                            Some((1, f))
                        } else if lower.contains(&query) {
                            Some((2, f))
                        } else {
                            None
                        }
                    })
                    .collect();
                matches.sort_by_key(|(rank, _)| *rank);
                for (_, file) in matches.into_iter().take(40) {
                    let (dir, name) = file.rsplit_once('/').unwrap_or(("", file));
                    items.push(Suggestion { glyph: icons::DESCRIPTION, label: name.to_string(), detail: dir.to_string(), insert: format!("{} ", chat::file_reference(file)) });
                }
            } else {
                let query = reference.to_lowercase();
                for (keyword, description) in Reference::KEYWORDS {
                    if keyword.starts_with(&query) && keyword != query.as_str() {
                        let glyph = match keyword {
                            "file:" => icons::DESCRIPTION,
                            "selection" => icons::SEGMENT,
                            "editor" => icons::CODE,
                            "problems" => icons::WARNING,
                            _ => icons::ACCOUNT_TREE,
                        };
                        let insert = if keyword.ends_with(':') { format!("#{keyword}") } else { format!("#{keyword} ") };
                        items.push(Suggestion { glyph, label: format!("#{}", keyword.trim_end_matches(':')), detail: tr(description).into(), insert });
                    }
                }
            }
        }
        (start, items)
    }

    fn accept_suggestion(&mut self, start: usize, end: usize, insert: &str) {
        let chars: Vec<char> = self.chat.input.chars().collect();
        let end = end.min(chars.len());
        let mut text: String = chars[..start.min(end)].iter().collect();
        text.push_str(insert);
        text.extend(&chars[end..]);
        self.chat.input = text;
        self.chat.suggestion = 0;
        self.chat.dismissed = None;
        set_cursor(&self.ctx, start + insert.chars().count());
    }

    fn attach_menu(&mut self, button: &egui::Response, th: &Theme, actions: &mut Vec<Action>) {
        let active = self.docs.get(self.active).map(|d| d.path.clone());
        let selection = self.selection_attachment();
        let has_solution = self.solution.is_some();
        egui::Popup::menu(button).width(250.0).show(|ui| {
            ui.set_min_width(240.0);
            if widgets::menu_item(ui, th, icons::DESCRIPTION, "File…", "#file", has_solution) {
                actions.push(Action::Type("#file:".into()));
            }
            if widgets::menu_item(ui, th, icons::CODE, "Active file", "", active.is_some()) {
                if let Some(path) = &active {
                    actions.push(Action::Attach(Attachment::File(path.clone())));
                }
            }
            if widgets::menu_item(ui, th, icons::SEGMENT, "Selection", "", selection.is_some()) {
                if let Some(selection) = &selection {
                    actions.push(Action::Attach(selection.clone()));
                }
            }
            if widgets::menu_item(ui, th, icons::WARNING, "Problems", "", true) {
                actions.push(Action::Attach(Attachment::Problems));
            }
            if widgets::menu_item(ui, th, icons::ACCOUNT_TREE, "Projects and files of the solution", "", has_solution) {
                actions.push(Action::Attach(Attachment::Solution));
            }
        });
    }

    /// Context size and thinking level, as in VS Code's chat: chips with their menu.
    fn chat_option_chips(&mut self, ui: &mut Ui, th: &Theme, actions: &mut Vec<Action>) {
        use crate::core::ai::{CONTEXT_SIZES, Thinking, context_label};
        let context = self.ai_context();
        let response = widgets::chip(ui, th, Some(icons::DATA_ARRAY), &context_label(context), false).on_hover_text(tr("Context size: how much of the conversation and code is sent"));
        egui::Popup::menu(&response).width(220.0).show(|ui| {
            widgets::section(ui, th, "Context size");
            for tokens in CONTEXT_SIZES {
                let label = if tokens == 0 { "Auto".to_string() } else { format!("{} tokens", context_label(tokens)) };
                if widgets::menu_item(ui, th, if tokens == context { icons::CHECK } else { icons::DATA_ARRAY }, &label, "", true) {
                    actions.push(Action::SetContext(tokens));
                }
            }
        });
        // Thinking, as the provider allows it: an effort, on / off, or nothing to choose.
        let style = self.ai_thinking_style();
        let levels = self.ai_thinking_levels();
        if levels.is_empty() {
            return;
        }
        let thinking = Thinking::from_id(&self.db.setting_or(keys::AI_THINKING, "default"));
        let label = super::ai::thinking_label(style, thinking);
        let text = if thinking == Thinking::Default { "Thinking".to_string() } else { trf("Thinking: {0}", &[tr(label)]) };
        let response = widgets::chip(ui, th, Some(icons::LIGHTBULB), &text, thinking != Thinking::Default).on_hover_text(tr("How much a reasoning model thinks before answering"));
        egui::Popup::menu(&response).width(220.0).show(|ui| {
            widgets::section(ui, th, "Thinking");
            for level in &levels {
                let current = level == &thinking || (level == &Thinking::High && style != crate::core::ai::ThinkingStyle::Effort && matches!(thinking, Thinking::Low | Thinking::Medium));
                if widgets::menu_item(ui, th, if current { icons::CHECK } else { icons::LIGHTBULB }, super::ai::thinking_label(style, *level), "", true) {
                    actions.push(Action::SetThinking(*level));
                }
            }
        });
    }

    fn model_chip(&mut self, ui: &mut Ui, th: &Theme, config: Option<&AiConfig>, actions: &mut Vec<Action>) {
        let c = th.c;
        let Some(config) = config else {
            if widgets::chip(ui, th, Some(icons::SETTINGS), "Set up AI", false).clicked() {
                actions.push(Action::OpenSettings);
            }
            return;
        };
        if self.ai_provider() == Provider::Local {
            widgets::chip(ui, th, Some(icons::MEMORY), "Local model", false).on_hover_text(tr("The local model of Settings › AI"));
            return;
        }
        let response = model_pill(ui, th, config.chat_model()).on_hover_text(tr("Model"));
        if response.clicked() && self.ai.models.is_none() && !self.ai.models_busy {
            actions.push(Action::RefreshModels);
        }
        egui::Popup::menu(&response).width(280.0).show(|ui| {
            ui.set_min_width(260.0);
            widgets::section(ui, th, "Model");
            match &self.ai.models {
                _ if self.ai.models_busy => {
                    widgets::text(ui, "   Loading the models…", widgets::small(), c.outline);
                }
                Some(Ok(models)) if !models.is_empty() => {
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for model in models {
                            let current = *model == config.model;
                            if widgets::menu_item(ui, th, if current { icons::CHECK } else { icons::AUTO_AWESOME }, model, "", true) {
                                actions.push(Action::SetModel(model.clone()));
                            }
                        }
                    });
                }
                Some(Err(error)) => {
                    widgets::text(ui, format!("   {error}"), widgets::small(), c.error);
                }
                _ => {
                    widgets::text(ui, "   The provider lists no model.", widgets::small(), c.outline);
                }
            }
            ui.separator();
            if widgets::menu_item(ui, th, icons::REFRESH, "Refresh the list", "", !self.ai.models_busy) {
                actions.push(Action::RefreshModels);
            }
            if widgets::menu_item(ui, th, icons::SETTINGS, "AI settings…", "", true) {
                actions.push(Action::OpenSettings);
            }
        });
    }
}

/// Moves the caret of the chat input.
fn set_cursor(ctx: &egui::Context, at: usize) {
    let id = input_id();
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(at))));
    state.store(ctx, id);
}

/// The model of the chat, with a drop-down arrow.
fn model_pill(ui: &mut Ui, th: &Theme, model: &str) -> egui::Response {
    let c = th.c;
    let font = FontId::new(12.0, super::theme::medium());
    let text_width = widgets::text_width(ui, model, &font).min(200.0);
    let (rect, response) = ui.allocate_exact_size(vec2(8.0 + 18.0 + text_width + 22.0, 28.0), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(8), Theme::alpha(c.on_surface, 0.08));
    }
    painter.text(pos2(rect.left() + 16.0, rect.center().y), Align2::CENTER_CENTER, icons::AUTO_AWESOME, widgets::icon_font(15.0), c.primary);
    widgets::paint_text_clipped(ui, pos2(rect.left() + 27.0, rect.center().y), text_width, model, font, c.on_surface_variant);
    ui.painter().text(pos2(rect.right() - 11.0, rect.center().y), Align2::CENTER_CENTER, icons::ARROW_DROP_DOWN, widgets::icon_font(18.0), c.on_surface_variant);
    response
}

/// A small outlined chip of the context row; returns (response, close clicked).
fn context_chip(ui: &mut Ui, th: &Theme, glyph: &str, label: &str, on: bool, closable: bool) -> (egui::Response, bool) {
    let c = th.c;
    let font = widgets::small();
    let text_width = widgets::text_width(ui, label, &font).min(180.0);
    let size = vec2(8.0 + 16.0 + 4.0 + text_width + if closable { 22.0 } else { 8.0 }, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let fg = if on { c.on_surface } else { c.outline };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), if on { c.surface_container_lowest } else { Color32::TRANSPARENT });
    painter.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, c.outline_variant), StrokeKind::Inside);
    if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(8), Theme::alpha(c.on_surface, 0.06));
    }
    painter.text(pos2(rect.left() + 16.0, rect.center().y), Align2::CENTER_CENTER, glyph, widgets::icon_font(15.0), if on { c.primary } else { c.outline });
    widgets::paint_text_clipped(ui, pos2(rect.left() + 28.0, rect.center().y), text_width, label, font, fg);
    let mut closed = false;
    if closable {
        let close = Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), vec2(18.0, 18.0));
        let close_response = ui.interact(close, response.id.with("close"), Sense::click()).on_hover_text(tr("Remove"));
        if close_response.hovered() {
            ui.painter().circle_filled(close.center(), 9.0, Theme::alpha(c.on_surface, 0.1));
        }
        ui.painter().text(close.center(), Align2::CENTER_CENTER, icons::CLOSE_SMALL, widgets::icon_font(15.0), c.on_surface_variant);
        closed = close_response.clicked();
    }
    (response, closed)
}

fn user_message(ui: &mut Ui, th: &Theme, message: &Message, index: usize, width: f32, editable: bool, actions: &mut Vec<Action>) {
    let c = th.c;
    let max = (width * 0.86).max(120.0);
    let galley = ui.painter().layout(message.text.clone(), widgets::body(), c.on_secondary_container, max - 24.0);
    let bubble_size = vec2(galley.size().x + 24.0, galley.size().y + 16.0);
    let chips_height = if message.context.is_empty() { 0.0 } else { 20.0 };
    let (row, response) = ui.allocate_exact_size(vec2(width, bubble_size.y + chips_height), Sense::hover());
    let bubble = Rect::from_min_size(pos2(row.right() - bubble_size.x, row.top()), bubble_size);
    let painter = ui.painter();
    painter.rect_filled(bubble, CornerRadius { nw: 16, ne: 4, sw: 16, se: 16 }, c.secondary_container);
    painter.galley(pos2(bubble.left() + 12.0, bubble.top() + 8.0), galley, c.on_secondary_container);
    if !message.context.is_empty() {
        let text = message.context.iter().map(|label| tr(label)).collect::<Vec<_>>().join(" · ");
        let font = widgets::small();
        let text_width = widgets::text_width(ui, &text, &font).min(width - 24.0);
        let y = bubble.bottom() + 3.0;
        ui.painter().text(pos2(row.right() - text_width - 18.0, y + 7.0), Align2::CENTER_CENTER, icons::ATTACH_FILE, widgets::icon_font(13.0), c.outline);
        widgets::paint_text_clipped(ui, pos2(row.right() - text_width, y + 7.0), text_width, &text, font, c.outline);
    }
    // Edit and copy appear next to the bubble on hover.
    if editable && (response.hovered() || ui.rect_contains_pointer(row)) {
        let buttons = Rect::from_min_size(pos2(bubble.left() - 60.0, bubble.top() + 2.0), vec2(58.0, 26.0));
        ui.scope_builder(UiBuilder::new().max_rect(buttons).layout(Layout::right_to_left(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if widgets::icon_button_colored(ui, th, icons::EDIT, "Edit and ask again", c.on_surface_variant, 26.0).clicked() {
                actions.push(Action::Edit(index));
            }
            if widgets::icon_button_colored(ui, th, icons::CONTENT_COPY, "Copy", c.on_surface_variant, 26.0).clicked() {
                actions.push(Action::Copy(message.text.clone()));
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn assistant_message(ui: &mut Ui, th: &Theme, message: &Message, index: usize, blocks: &[Block], width: f32, last: bool, streaming: bool, actions: &mut Vec<Action>) {
    let c = th.c;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), 11.0, c.primary_container);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::SMART_TOY, widgets::icon_font(14.0), c.on_primary_container);
        widgets::text(ui, "NextIDE AI", FontId::new(12.5, super::theme::medium()), c.on_surface);
        if !message.model.is_empty() {
            widgets::text(ui, &message.model, widgets::small(), c.outline);
        }
    });
    ui.add_space(6.0);
    // What a thinking model reasoned: folded once the answer comes, open while it thinks.
    if !message.reasoning.trim().is_empty() {
        let thinking_now = streaming && message.text.is_empty();
        let words = message.reasoning.split_whitespace().count();
        let title = if thinking_now { tr("Thinking…").to_string() } else { trf("Reasoning ({0} words)", &[&words.to_string()]) };
        egui::CollapsingHeader::new(egui::RichText::new(title).font(widgets::small()).color(c.on_surface_variant)).id_salt(("chat-reasoning", index, message.at)).default_open(false).open(thinking_now.then_some(true)).show(ui, |ui| {
            egui::Frame::NONE.fill(c.surface_container_low).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
                ui.set_width(width - 40.0);
                // The end of a long reasoning while it streams.
                let text = if thinking_now && message.reasoning.len() > 4000 { &message.reasoning[message.reasoning.char_indices().map(|(i, _)| i).find(|i| *i >= message.reasoning.len() - 4000).unwrap_or(0)..] } else { message.reasoning.as_str() };
                ui.add(egui::Label::new(egui::RichText::new(text.trim()).font(widgets::small()).color(c.on_surface_variant)).wrap());
            });
        });
        ui.add_space(4.0);
    }
    if streaming && message.text.is_empty() {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(14.0).color(c.primary));
            widgets::text(ui, "Thinking…", widgets::small(), c.on_surface_variant);
        });
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        return;
    }
    markdown(ui, th, blocks, width, actions);
    if streaming {
        let time = ui.input(|i| i.time);
        let (rect, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
        let alpha = 0.35 + 0.65 * (0.5 + 0.5 * (time * 5.0).sin()) as f32;
        ui.painter().rect_filled(Rect::from_min_size(rect.min + vec2(1.0, 1.0), vec2(7.0, 12.0)), CornerRadius::same(2), Theme::alpha(c.primary, alpha));
        ui.ctx().request_repaint_after(Duration::from_millis(60));
        return;
    }
    if let Some(error) = &message.error {
        ui.add_space(6.0);
        let stopped = error == "Stopped.";
        egui::Frame::NONE
            .fill(if stopped { c.surface_container } else { c.error_container })
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(width - 20.0);
                ui.horizontal_wrapped(|ui| {
                    let fg = if stopped { c.on_surface_variant } else { c.on_error_container };
                    widgets::icon(ui, if stopped { icons::STOP_CIRCLE } else { icons::ERROR }, 16.0, fg);
                    ui.add(egui::Label::new(egui::RichText::new(tr(error)).font(widgets::small()).color(fg)).wrap());
                });
            });
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if !message.text.is_empty() && widgets::icon_button_colored(ui, th, icons::CONTENT_COPY, "Copy the answer", c.on_surface_variant, 26.0).clicked() {
            actions.push(Action::Copy(message.text.clone()));
        }
        if last && message.model != "NextIDE" && widgets::icon_button_colored(ui, th, icons::REPLAY, "Ask again", c.on_surface_variant, 26.0).clicked() {
            actions.push(Action::Retry);
        }
    });
}

/// Markdown of an answer; code blocks get Copy and Insert at the caret.
fn markdown(ui: &mut Ui, th: &Theme, blocks: &[Block], width: f32, actions: &mut Vec<Action>) {
    let c = th.c;
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            ui.add_space(6.0);
        }
        match block {
            Block::Paragraph(inline) => {
                ui.add(egui::Label::new(super::hovercard::inline_job(th, inline, width, c.on_surface)).wrap());
            }
            Block::Heading(text) => {
                ui.add_space(2.0);
                ui.label(egui::RichText::new(text).font(FontId::new(14.0, super::theme::medium())).color(c.on_surface));
            }
            Block::Bullet(inline) => {
                // "1. " items (the parser keeps the number as the first piece) show the number.
                let number = inline.first().filter(|(text, style)| *style == crate::core::docs::Style::Plain && text.ends_with(". ") && text.trim_end_matches(". ").chars().all(|c| c.is_ascii_digit()));
                let (marker, rest) = match number {
                    Some((text, _)) => (text.trim_end().to_string(), &inline[1..]),
                    None => ("•".to_string(), &inline[..]),
                };
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 19.0), Sense::hover());
                    ui.painter().text(pos2(rect.right(), rect.center().y), Align2::RIGHT_CENTER, &marker, if number.is_some() { FontId::new(12.5, super::theme::medium()) } else { FontId::new(15.0, egui::FontFamily::Proportional) }, c.primary);
                    ui.add(egui::Label::new(super::hovercard::inline_job(th, rest, width - 24.0, c.on_surface)).wrap());
                });
            }
            Block::Code(code) => {
                egui::Frame::NONE.fill(c.surface_container_lowest).corner_radius(CornerRadius::same(10)).stroke(Stroke::new(1.0, c.outline_variant)).show(ui, |ui| {
                    ui.set_width(width);
                    ui.horizontal(|ui| {
                        ui.add_space(10.0);
                        let language = if code.language == Language::Plain { "text" } else { code.language.label() };
                        widgets::text(ui, language, widgets::small(), c.outline);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.add_space(4.0);
                            if widgets::icon_button_colored(ui, th, icons::INPUT, "Insert at the caret (replaces the selection)", c.on_surface_variant, 26.0).clicked() {
                                actions.push(Action::Insert(code.text.clone()));
                            }
                            if widgets::icon_button_colored(ui, th, icons::CONTENT_COPY, "Copy", c.on_surface_variant, 26.0).clicked() {
                                actions.push(Action::Copy(code.text.clone()));
                            }
                        });
                    });
                    egui::Frame::NONE.inner_margin(Margin { left: 10, right: 10, top: 0, bottom: 8 }).show(ui, |ui| {
                        ui.add(egui::Label::new(super::hovercard::code_job(th, code, 12.5, width - 20.0)).wrap());
                    });
                });
            }
            Block::Rule => {
                let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
                ui.painter().rect_filled(rect, 0.0, c.outline_variant);
            }
        }
    }
}
