//! AI chat conversations: what is stored, the slash commands, the `#` context references and
//! how a conversation becomes the messages sent to the provider.

use super::ai::ChatTurn;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    /// What the user typed, or the answer of the model.
    pub text: String,
    /// Labels of the context sent with a request ("Program.cs", "Program.cs:12-30").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
    /// The request as sent to the model: instructions of the slash command, the attached
    /// context and the text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// Why the answer stopped (network error, stopped by the user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The model that answered.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// What a thinking model reasoned before answering (shown folded, never sent back).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning: String,
    /// Unix seconds.
    #[serde(default)]
    pub at: i64,
}

impl Message {
    pub fn user(text: &str, prompt: String, context: Vec<String>) -> Self {
        Self { role: Role::User, text: text.to_string(), context, prompt, error: None, model: String::new(), reasoning: String::new(), at: now() }
    }

    pub fn assistant(model: &str) -> Self {
        Self { role: Role::Assistant, text: String::new(), context: vec![], prompt: String::new(), error: None, model: model.to_string(), reasoning: String::new(), at: now() }
    }
}

/// A conversation; `id` is its row in the database once saved.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    pub id: Option<i64>,
    pub title: String,
    pub messages: Vec<Message>,
}

impl Conversation {
    /// The first request, on one line, as the title shown in the history.
    pub fn title_from(text: &str) -> String {
        let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("New chat");
        let mut title: String = line.chars().take(60).collect();
        if line.chars().count() > 60 {
            title.push('…');
        }
        title
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.messages).unwrap_or_else(|_| "[]".into())
    }

    pub fn messages_from_json(json: &str) -> Vec<Message> {
        serde_json::from_str(json).unwrap_or_default()
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ------------------------------------------------------------------ slash commands

pub struct SlashCommand {
    pub name: &'static str,
    pub description: &'static str,
    /// Prepended to the request; empty for the commands handled by the IDE itself.
    pub instruction: &'static str,
}

pub const COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "explain",
        description: "Explain how the selected code or the active file works",
        instruction: "Explain how the code in the context works: its purpose, the main steps and anything surprising. Stay concise and refer to names in the code.",
    },
    SlashCommand {
        name: "fix",
        description: "Propose a fix for the problems in the selected code",
        instruction: "Find the bugs and problems in the code in the context (the compiler problems are listed when there are some) and propose a fix. Show the corrected code in a fenced code block and explain each change in one sentence.",
    },
    SlashCommand {
        name: "tests",
        description: "Generate unit tests for the selected code",
        instruction: "Write unit tests for the code in the context with the test framework the project already uses (xUnit, NUnit or MSTest for C#, #[test] for Rust, the testing package for Go, Vitest or Jest for JavaScript and TypeScript). Cover the normal cases, the edge cases and the errors. Reply with the complete test code in one fenced code block, then one sentence per test group.",
    },
    SlashCommand {
        name: "doc",
        description: "Add documentation comments to the selected code",
        instruction: "Add documentation comments to the code in the context in the idiomatic format of its language (XML doc comments for C#, /// for Rust, // Name ... for Go, JSDoc for JavaScript and TypeScript). Reply with the documented code in one fenced code block and do not change the code itself.",
    },
    SlashCommand {
        name: "optimize",
        description: "Improve the performance or readability of the selected code",
        instruction: "Suggest improvements to the performance and readability of the code in the context without changing its behaviour. Show the improved code in a fenced code block and explain each change briefly.",
    },
    SlashCommand { name: "new", description: "Start a new chat", instruction: "" },
    SlashCommand { name: "clear", description: "Start a new chat", instruction: "" },
    SlashCommand { name: "help", description: "What the chat can do", instruction: "" },
];

/// The slash command a request starts with, and the rest of the request.
pub fn slash_command(text: &str) -> Option<(&'static SlashCommand, &str)> {
    let rest = text.trim_start().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let command = COMMANDS.iter().find(|c| c.name.eq_ignore_ascii_case(&rest[..end]))?;
    Some((command, rest[end..].trim()))
}

pub const HELP: &str = "Ask anything about your code. The active file (or its selection) is sent with the request: turn it off with the eye of its chip.\n\n\
**Commands**\n\
- `/explain` explain the selection or the active file\n\
- `/fix` propose a fix, with the problems of the file\n\
- `/tests` generate unit tests\n\
- `/doc` add documentation comments\n\
- `/optimize` improve performance or readability\n\
- `/new` start a new chat\n\n\
**Context**\n\
- `#file:path` a file of the solution\n\
- `#selection` the selected code\n\
- `#editor` the active file\n\
- `#problems` the problems of the build and of the open files\n\
- `#solution` the projects and files of the solution\n\n\
Enter sends, Shift+Enter starts a new line, Up recalls the last request. Code blocks of the answer can be copied or inserted at the caret.";

// --------------------------------------------------------------- context references

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reference {
    /// A path relative to the solution root (or absolute).
    File(String),
    Selection,
    Editor,
    Problems,
    Solution,
}

impl Reference {
    pub const KEYWORDS: [(&'static str, &'static str); 5] = [
        ("file:", "A file of the solution"),
        ("selection", "The selected code"),
        ("editor", "The active file"),
        ("problems", "Build and editor problems"),
        ("solution", "Projects and files of the solution"),
    ];
}

static REFERENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|\s)#(file:(?:`([^`]+)`|(\S+))|selection\b|editor\b|problems\b|solution\b|codebase\b)").unwrap());

/// The `#` references of a request, in order and without repetitions.
pub fn references(text: &str) -> Vec<Reference> {
    let mut found = Vec::new();
    for captures in REFERENCE.captures_iter(text) {
        let word = captures.get(1).map(|m| m.as_str()).unwrap_or("");
        let reference = if let Some(path) = captures.get(2).or(captures.get(3)) {
            Reference::File(path.as_str().trim_end_matches(['.', ',', ';', ':', ')', '?', '!']).to_string())
        } else {
            match word {
                "selection" => Reference::Selection,
                "editor" => Reference::Editor,
                "problems" => Reference::Problems,
                _ => Reference::Solution,
            }
        };
        if !found.contains(&reference) {
            found.push(reference);
        }
    }
    found
}

/// How a path is written in a `#file:` reference (backquoted when it has spaces).
pub fn file_reference(relative: &str) -> String {
    let relative = relative.replace('\\', "/");
    if relative.contains(char::is_whitespace) { format!("#file:`{relative}`") } else { format!("#file:{relative}") }
}

/// A piece of context sent with a request.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextItem {
    /// Shown on the chip of the message, e.g. "Program.cs:10-24".
    pub label: String,
    /// Title of the section in the prompt, e.g. "File src/Program.cs, lines 10-24".
    pub title: String,
    /// Fence language ("csharp", "rust"...); empty for prose.
    pub fence: String,
    pub body: String,
}

/// Longest context item sent, in characters (the start of a long file is kept).
pub const MAX_ITEM_CHARS: usize = 40_000;

pub fn truncate(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((at, _)) => format!("{}\n… (truncated, {} more characters)", &text[..at], text[at..].chars().count()),
        None => text.to_string(),
    }
}

/// The request as sent to the model.
pub fn user_prompt(text: &str, command: Option<&SlashCommand>, context: &[ContextItem]) -> String {
    let mut prompt = String::new();
    if !context.is_empty() {
        prompt.push_str("Context from the IDE:\n\n");
        for item in context {
            prompt.push_str(&format!("### {}\n", item.title));
            let body = truncate(&item.body, MAX_ITEM_CHARS);
            if item.fence.is_empty() {
                prompt.push_str(&body);
            } else {
                let fence = if body.contains("```") { "````" } else { "```" };
                prompt.push_str(&format!("{fence}{}\n{body}\n{fence}", item.fence));
            }
            prompt.push_str("\n\n");
        }
    }
    if let Some(command) = command.filter(|c| !c.instruction.is_empty()) {
        prompt.push_str(command.instruction);
        prompt.push_str("\n\n");
    }
    if !text.trim().is_empty() {
        prompt.push_str(text.trim());
    }
    prompt.trim_end().to_string()
}

/// The fence name of a language label for Markdown code blocks.
pub fn fence_for(extension: &str) -> &'static str {
    match extension.to_ascii_lowercase().as_str() {
        "cs" | "csx" => "csharp",
        "rs" => "rust",
        "go" => "go",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "xml" | "csproj" | "fsproj" | "vbproj" | "props" | "targets" | "xaml" | "axaml" | "resx" | "config" => "xml",
        "md" => "markdown",
        "sh" | "bash" => "bash",
        "ps1" => "powershell",
        "py" => "python",
        "sql" => "sql",
        "html" | "htm" | "razor" | "cshtml" => "html",
        "css" => "css",
        _ => "text",
    }
}

// ------------------------------------------------------------------------ prompt

/// What the assistant knows of the IDE and the open solution; `language` is the one answers
/// are written in (empty: the language of the user's message).
pub fn system_prompt(solution: Option<&str>, language: &str) -> String {
    let answer = if language.trim().is_empty() {
        "- Answer in the language of the user's last message.\n".to_string()
    } else {
        format!("- Always answer in {}, whatever the language of the question; keep code, identifiers and quoted text as they are.\n", language.trim())
    };
    let mut prompt = String::from(
        "You are the AI assistant of NextIDE, an IDE for C#/.NET, Rust, Go, JavaScript, TypeScript and C/C++. \
You are an expert programmer who helps the user with their code: explain, write, fix, test and document it.\n",
    );
    prompt.push_str(&answer);
    prompt.push_str(
        "\
- Use Markdown. Put code in fenced code blocks that name their language (```csharp, ```rust...). \
The user can insert a code block at the caret of the editor: when you change existing code, show the complete changed member or block, not a diff.\n\
- Be concise and precise; do not repeat the question or the whole context. Say so when something is uncertain instead of inventing APIs.\n\
- The context sent by the IDE (files, selection, problems) is the current state of the user's files.",
    );
    if let Some(solution) = solution.filter(|s| !s.trim().is_empty()) {
        prompt.push_str("\n\nThe open solution:\n");
        prompt.push_str(solution.trim());
    }
    prompt
}

/// The conversation as sent to the provider, the most recent turns first within
/// `budget_chars` (the last request is always sent whole). Failed or empty answers are left out.
pub fn build_messages(system: &str, history: &[Message], budget_chars: usize) -> Vec<ChatTurn> {
    let mut kept: Vec<ChatTurn> = Vec::new();
    let mut used = system.len();
    let last_user = history.iter().rposition(|m| m.role == Role::User);
    for (index, message) in history.iter().enumerate().rev() {
        let content = match message.role {
            Role::User if Some(index) == last_user => if message.prompt.is_empty() { message.text.clone() } else { message.prompt.clone() },
            Role::User => {
                // Older requests: their context only while it fits, else what the user typed.
                if !message.prompt.is_empty() && used + message.prompt.len() <= budget_chars / 2 { message.prompt.clone() } else { message.text.clone() }
            }
            Role::Assistant => {
                if message.text.trim().is_empty() {
                    continue;
                }
                message.text.clone()
            }
        };
        if Some(index) != last_user && used + content.len() > budget_chars {
            break;
        }
        used += content.len();
        kept.push(ChatTurn { role: if message.role == Role::User { "user" } else { "assistant" }, content });
    }
    // A conversation must alternate and start with the user.
    kept.reverse();
    let mut turns = vec![ChatTurn { role: "system", content: system.to_string() }];
    for turn in kept {
        let previous = turns.len() - 1;
        if turns[previous].role == turn.role {
            turns[previous].content.push_str("\n\n");
            turns[previous].content.push_str(&turn.content);
        } else if !(previous == 0 && turn.role == "assistant") {
            turns.push(turn);
        }
    }
    turns
}

/// Fenced code blocks of an answer: (fence language, code).
pub fn code_blocks(text: &str) -> Vec<(String, String)> {
    let mut blocks = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let Some(fence) = trimmed.strip_prefix("```") else { continue };
        let language = fence.trim().to_string();
        let mut code = Vec::new();
        for inner in lines.by_ref() {
            if inner.trim_start().starts_with("```") {
                break;
            }
            code.push(inner);
        }
        blocks.push((language, code.join("\n")));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_commands_and_references_are_recognised() {
        let (command, rest) = slash_command("/fix why does it crash?").unwrap();
        assert_eq!((command.name, rest), ("fix", "why does it crash?"));
        assert_eq!(slash_command("  /TESTS").unwrap().0.name, "tests");
        assert!(slash_command("/unknown x").is_none());
        assert!(slash_command("fix /explain").is_none());

        let found = references("look at #file:src/Calc.cs and #selection, also #file:`My Dir/A.cs`. #problems #selection #codebase x#editor");
        assert_eq!(
            found,
            vec![Reference::File("src/Calc.cs".into()), Reference::Selection, Reference::File("My Dir/A.cs".into()), Reference::Problems, Reference::Solution]
        );
        assert_eq!(file_reference("My Dir\\A.cs"), "#file:`My Dir/A.cs`");
        assert_eq!(file_reference("src/A.cs"), "#file:src/A.cs");
    }

    #[test]
    fn requests_carry_their_context_and_instructions() {
        let context = vec![ContextItem { label: "Calc.cs:3-4".into(), title: "Selection of src/Calc.cs, lines 3-4".into(), fence: "csharp".into(), body: "int Add(int a, int b)\n    => a - b;".into() }];
        let prompt = user_prompt("it returns 0 for (2, 2)", slash_command("/fix").map(|c| c.0), &context);
        assert!(prompt.starts_with("Context from the IDE:\n\n### Selection of src/Calc.cs, lines 3-4\n```csharp\nint Add"));
        assert!(prompt.contains("Find the bugs"));
        assert!(prompt.ends_with("it returns 0 for (2, 2)"));
        assert_eq!(user_prompt("hello", None, &[]), "hello");
        assert!(truncate(&"x".repeat(50), 10).starts_with("xxxxxxxxxx\n… (truncated, 40 more"));
    }

    #[test]
    fn the_answer_language_is_asked_in_the_instructions() {
        assert!(system_prompt(None, "").contains("language of the user's last message"));
        let french = system_prompt(Some("Calc.slnx"), "French");
        assert!(french.contains("Always answer in French") && !french.contains("last message") && french.ends_with("Calc.slnx"));
    }

    #[test]
    fn conversations_are_trimmed_to_the_budget() {
        let mut history = vec![
            Message::user("first", "CONTEXT ".repeat(200) + "first", vec!["A.cs".into()]),
            Message { text: "answer one".into(), ..Message::assistant("m") },
            Message::user("second", String::new(), vec![]),
            Message { error: Some("network".into()), ..Message::assistant("m") },
            Message::user("third", "ctx third".into(), vec![]),
        ];
        let turns = build_messages("SYSTEM", &history, 10_000);
        let roles: Vec<_> = turns.iter().map(|t| t.role).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        assert!(turns[1].content.contains("CONTEXT"), "an old request keeps its context while it fits");
        assert_eq!(turns[3].content, "second\n\nctx third", "two requests in a row are merged");

        let turns = build_messages("SYSTEM", &history, 18);
        assert_eq!(turns.len(), 2, "only the last request fits");
        assert_eq!(turns[1].content, "ctx third");

        history.truncate(2);
        let json = Conversation { id: None, title: "t".into(), messages: history.clone() }.to_json();
        assert_eq!(Conversation::messages_from_json(&json), history);
        assert_eq!(Conversation::title_from("\n  How do I parse JSON?\nmore"), "How do I parse JSON?");
    }

    #[test]
    fn code_blocks_are_extracted() {
        let blocks = code_blocks("Try:\n```csharp\nvar x = 1;\nConsole.WriteLine(x);\n```\nthen\n```\nplain\n```");
        assert_eq!(blocks, vec![("csharp".into(), "var x = 1;\nConsole.WriteLine(x);".into()), (String::new(), "plain".into())]);
    }
}
