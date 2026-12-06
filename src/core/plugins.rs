//! Declarative plugins ("plugins-lite"): a folder with a `plugin.json` manifest (JSON with
//! comments) that adds external tools, language servers, live templates, file templates and
//! colour themes. No code of a plugin is loaded into the IDE: it only runs the commands it
//! declares, when the user triggers a tool or opens a file of a server's extension.
//!
//! Plugins live in `<NEXTIDE_HOME>/plugins/<name>/plugin.json`, and in a solution's
//! `.nextide/plugins/<name>/plugin.json` (shared with the repository; such a plugin runs
//! nothing before the user trusts it once).

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

pub const MANIFEST: &str = "plugin.json";
/// The plugin the "New external tool" form writes to.
pub const USER_PLUGIN: &str = "user";

/// The global plugins folder, next to the database.
pub fn global_dir(base: &Path) -> PathBuf {
    base.join("plugins")
}

/// A solution's own plugins folder.
pub fn solution_dir(root: &Path) -> PathBuf {
    root.join(".nextide").join("plugins")
}

// ------------------------------------------------------------------------------ manifest

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub external_tools: Vec<ExternalTool>,
    pub language_servers: Vec<LanguageServer>,
    pub live_templates: Vec<LiveTemplate>,
    pub file_templates: Vec<FileTemplate>,
    pub themes: Vec<ThemeDef>,
}

/// Where an external tool's output goes.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RunIn {
    /// Typed in the integrated terminal (interactive programs work).
    #[default]
    Terminal,
    /// Run in the background, its output in the Tools log and a notification at the end.
    Output,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ExternalTool {
    /// Stable id inside the plugin (shortcuts are saved by it); the name made into an id if absent.
    pub id: String,
    pub name: String,
    pub description: String,
    /// A command line, with macros (`$FilePath$`…) replaced and quoted for the shell.
    pub command: String,
    pub working_directory: String,
    pub run_in: RunIn,
    pub save_all: bool,
    /// Suggested shortcut ("Ctrl+Alt+G"); the user can change it in Settings > Keymap.
    pub shortcut: String,
    /// "editor" and/or "explorer": also offered in those right-click menus.
    pub context_menus: Vec<String>,
}

impl ExternalTool {
    pub fn key(&self) -> String {
        if self.id.trim().is_empty() { slug(&self.name) } else { slug(&self.id) }
    }

    pub fn in_menu(&self, menu: &str) -> bool {
        self.context_menus.iter().any(|m| m.eq_ignore_ascii_case(menu))
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct LanguageServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// File extensions without the dot ("lua", "zig").
    pub extensions: Vec<String>,
    /// The LSP language id sent with the documents ("lua").
    pub language_id: String,
    pub initialization_options: serde_json::Value,
    /// Answered to `workspace/configuration` and sent with `didChangeConfiguration`.
    pub settings: serde_json::Value,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct LiveTemplate {
    pub abbreviation: String,
    pub description: String,
    pub body: String,
    /// csharp, javascript, python, rust, go or html.
    pub language: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct FileTemplate {
    pub name: String,
    /// The extension of the files it creates, without the dot.
    pub extension: String,
    /// The content; `$NAME$` is the file name without its extension.
    pub body: String,
}

/// A colour theme: the interface and syntax colours, as `#RRGGBB`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ThemeDef {
    pub name: String,
    pub dark: bool,
    pub colors: std::collections::BTreeMap<String, String>,
}

/// Makes a name usable as an id: "Grep TODO!" → "grep-todo".
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Reads a manifest. Unknown fields are ignored and missing ones take their default, so a
/// partial manifest works; the problems that make parts of it useless are listed in `warnings`.
pub fn parse_manifest(text: &str) -> Result<(Manifest, Vec<String>), String> {
    let clean = super::runconfig::strip_jsonc(text);
    let manifest: Manifest = serde_json::from_str(&clean).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let mut warnings = Vec::new();
    for tool in &manifest.external_tools {
        if tool.name.trim().is_empty() || tool.command.trim().is_empty() {
            warnings.push(format!("An external tool needs a name and a command (\"{}\")", if tool.name.is_empty() { &tool.command } else { &tool.name }));
        }
    }
    for server in &manifest.language_servers {
        if server.command.trim().is_empty() || server.extensions.is_empty() {
            warnings.push(format!("The language server \"{}\" needs a command and extensions", server.name));
        }
    }
    for template in &manifest.live_templates {
        if template.abbreviation.trim().is_empty() || template.body.is_empty() {
            warnings.push("A live template needs an abbreviation and a body".to_string());
        }
    }
    for template in &manifest.file_templates {
        if template.name.trim().is_empty() || template.extension.trim().is_empty() {
            warnings.push("A file template needs a name and an extension".to_string());
        }
    }
    Ok((manifest, warnings))
}

// ------------------------------------------------------------------------------- plugins

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// In the user's plugins folder.
    Global,
    /// In the open solution's `.nextide/plugins`.
    Solution,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plugin {
    /// The folder name; solution plugins are prefixed with `solution.`.
    pub id: String,
    pub dir: PathBuf,
    pub source: Source,
    pub manifest: Manifest,
    /// The manifest could not be read: nothing of the plugin is used.
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub enabled: bool,
    /// For a solution plugin: a fingerprint of its manifest, trusted once by the user.
    pub fingerprint: String,
}

impl Plugin {
    pub fn title(&self) -> &str {
        if self.manifest.name.trim().is_empty() { &self.id } else { &self.manifest.name }
    }

    /// Usable: read without error and switched on.
    pub fn active(&self) -> bool {
        self.enabled && self.error.is_none()
    }

    /// What it adds, for the plugins list ("2 tools, 1 language server").
    pub fn summary(&self) -> String {
        self.summary_in(&|text| text)
    }

    /// The summary with its words translated by `tr`.
    pub fn summary_in(&self, tr: &dyn Fn(&str) -> &str) -> String {
        let m = &self.manifest;
        let mut parts = Vec::new();
        let mut count = |n: usize, one: &str, many: &str| {
            if n > 0 {
                parts.push(format!("{n} {}", tr(if n == 1 { one } else { many })));
            }
        };
        count(m.external_tools.len(), "external tool", "external tools");
        count(m.language_servers.len(), "language server", "language servers");
        count(m.live_templates.len(), "live template", "live templates");
        count(m.file_templates.len(), "file template", "file templates");
        count(m.themes.len(), "theme", "themes");
        if parts.is_empty() { tr("Nothing yet").to_string() } else { parts.join(", ") }
    }
}

fn fingerprint(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// Reads one plugin folder; a missing or broken manifest is reported, never an error.
pub fn load(dir: &Path, source: Source, disabled: &[String]) -> Plugin {
    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("plugin").to_string();
    let id = match source {
        Source::Global => folder,
        Source::Solution => format!("solution.{folder}"),
    };
    let mut plugin = Plugin { enabled: !disabled.contains(&id), id, dir: dir.to_path_buf(), source, manifest: Manifest::default(), error: None, warnings: Vec::new(), fingerprint: String::new() };
    match std::fs::read_to_string(dir.join(MANIFEST)) {
        Ok(text) => {
            plugin.fingerprint = fingerprint(&text);
            match parse_manifest(&text) {
                Ok((manifest, warnings)) => {
                    plugin.manifest = manifest;
                    plugin.warnings = warnings;
                }
                Err(error) => plugin.error = Some(error),
            }
        }
        Err(error) => plugin.error = Some(format!("{MANIFEST}: {error}")),
    }
    plugin
}

/// Every plugin folder of the global folder and of the solution, by name.
pub fn scan(global: &Path, solution_root: Option<&Path>, disabled: &[String]) -> Vec<Plugin> {
    let mut plugins = Vec::new();
    let mut folders = |dir: PathBuf, source: Source| {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dir).map(|entries| entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default();
        dirs.sort();
        plugins.extend(dirs.iter().filter(|d| !d.file_name().and_then(|n| n.to_str()).unwrap_or("").starts_with('.')).map(|d| load(d, source, disabled)));
    };
    folders(global.to_path_buf(), Source::Global);
    if let Some(root) = solution_root {
        folders(solution_dir(root), Source::Solution);
    }
    plugins
}

/// The plugins in use, readable from anywhere (templates, servers, menus).
pub fn registry() -> Arc<Vec<Plugin>> {
    store().read().map(|p| p.clone()).unwrap_or_default()
}

pub fn set_registry(plugins: Vec<Plugin>) {
    if let Ok(mut current) = store().write() {
        *current = Arc::new(plugins);
    }
}

fn store() -> &'static RwLock<Arc<Vec<Plugin>>> {
    static STORE: OnceLock<RwLock<Arc<Vec<Plugin>>>> = OnceLock::new();
    STORE.get_or_init(Default::default)
}

/// An external tool with its plugin: `id` is `<plugin>/<tool>`, as the keymap knows it.
#[derive(Debug, Clone)]
pub struct ToolRef {
    pub id: String,
    pub plugin: String,
    pub source: Source,
    pub fingerprint: String,
    pub plugin_dir: PathBuf,
    pub tool: ExternalTool,
}

/// The external tools of the active plugins.
pub fn tools(plugins: &[Plugin]) -> Vec<ToolRef> {
    plugins
        .iter()
        .filter(|p| p.active())
        .flat_map(|p| {
            p.manifest.external_tools.iter().filter(|t| !t.name.trim().is_empty() && !t.command.trim().is_empty()).map(move |t| ToolRef {
                id: format!("{}/{}", p.id, t.key()),
                plugin: p.id.clone(),
                source: p.source,
                fingerprint: p.fingerprint.clone(),
                plugin_dir: p.dir.clone(),
                tool: t.clone(),
            })
        })
        .collect()
}

/// A language server with its plugin.
#[derive(Debug, Clone)]
pub struct ServerRef {
    pub server: LanguageServer,
    pub source: Source,
    pub fingerprint: String,
    pub plugin_dir: PathBuf,
}

/// The language servers of the active plugins, in order (their index is their identity).
pub fn servers(plugins: &[Plugin]) -> Vec<ServerRef> {
    plugins
        .iter()
        .filter(|p| p.active())
        .flat_map(|p| {
            p.manifest.language_servers.iter().filter(|s| !s.command.trim().is_empty() && !s.extensions.is_empty()).map(move |s| ServerRef { server: s.clone(), source: p.source, fingerprint: p.fingerprint.clone(), plugin_dir: p.dir.clone() })
        })
        .collect()
}

/// The index of the plugin language server for a file, by its extension.
pub fn server_index(plugins: &[Plugin], path: &Path) -> Option<usize> {
    let extension = path.extension().and_then(|e| e.to_str())?;
    // Asked for documents every frame: the same order as `servers`, without copies.
    plugins
        .iter()
        .filter(|p| p.active())
        .flat_map(|p| p.manifest.language_servers.iter().filter(|s| !s.command.trim().is_empty() && !s.extensions.is_empty()))
        .position(|s| s.extensions.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(extension)))
}

/// A string that lives as long as the program (labels asked for every frame): each distinct
/// text is leaked once.
fn intern(text: &str) -> &'static str {
    static TABLE: OnceLock<std::sync::Mutex<std::collections::HashSet<&'static str>>> = OnceLock::new();
    let mut table = TABLE.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
    if let Some(known) = table.get(text) {
        return known;
    }
    let leaked: &'static str = Box::leak(text.to_string().into_boxed_str());
    table.insert(leaked);
    leaked
}

/// The name of a plugin language server ("Lua language server").
pub fn server_label(index: usize) -> &'static str {
    let name = servers(&registry()).get(index).map(|s| if s.server.name.trim().is_empty() { s.server.command.clone() } else { s.server.name.clone() }).unwrap_or_else(|| "Plugin language server".into());
    intern(&name)
}

/// The language a plugin server is for, as shown in the status bar ("lua").
pub fn server_language(index: usize) -> &'static str {
    let name = servers(&registry()).get(index).map(|s| if s.server.language_id.is_empty() { s.server.extensions.join(", ") } else { s.server.language_id.clone() }).unwrap_or_default();
    intern(&name)
}

/// The LSP language id of a file a plugin server handles.
pub fn language_id(path: &Path) -> Option<&'static str> {
    let registry = registry();
    let index = server_index(&registry, path)?;
    let server = &servers(&registry)[index].server;
    let id = if server.language_id.is_empty() { path.extension()?.to_str()?.to_ascii_lowercase() } else { server.language_id.clone() };
    Some(intern(&id))
}

/// The colour themes of the active plugins, with their ids (`plugin:<plugin>/<theme>`).
pub fn themes(plugins: &[Plugin]) -> Vec<(String, ThemeDef)> {
    plugins
        .iter()
        .filter(|p| p.active())
        .flat_map(|p| p.manifest.themes.iter().filter(|t| !t.name.trim().is_empty()).map(move |t| (format!("plugin:{}/{}", p.id, slug(&t.name)), t.clone())))
        .collect()
}

/// The saved id of a plugin theme, or the default theme's when the plugin is gone.
pub fn theme_id(index: usize) -> &'static str {
    themes(&registry()).get(index).map(|(id, _)| intern(id)).unwrap_or("material")
}

/// A theme's index from its saved id (only while its plugin is loaded and on).
pub fn theme_index(id: &str) -> Option<usize> {
    if !id.starts_with("plugin:") {
        return None;
    }
    themes(&registry()).iter().position(|(theme, _)| theme == id)
}

pub fn theme_title(index: usize) -> &'static str {
    themes(&registry()).get(index).map(|(_, t)| intern(&t.name)).unwrap_or("Plugin theme")
}

pub fn theme_def(index: usize) -> Option<ThemeDef> {
    themes(&registry()).into_iter().nth(index).map(|(_, t)| t)
}

/// Runs a command line through the system shell (`sh -c`, `cmd /C`), calling `on_line(text,
/// is_stderr)` for every line of output. Returns the exit code.
pub fn run_command_line(line: &str, cwd: Option<&Path>, env: &std::collections::HashMap<String, String>, on_line: impl Fn(&str, bool) + Send + Sync + 'static) -> Result<i32, String> {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command, Stdio};
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("cmd");
        // Given as is: cmd's quoting is not the one Rust applies to arguments.
        command.raw_arg(format!("/D /S /C \"{line}\""));
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = Command::new("sh");
        command.arg("-c").arg(line);
        command
    };
    command.envs(env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    super::process::hide_console(&mut command);
    let mut child = command.spawn().map_err(|e| format!("Could not start the shell: {e}"))?;
    let sink: Arc<dyn Fn(&str, bool) + Send + Sync> = Arc::new(on_line);
    let pump = |reader: Box<dyn std::io::Read + Send>, is_error: bool| {
        let sink = sink.clone();
        std::thread::spawn(move || {
            let (mut reader, mut buffer) = (BufReader::new(reader), Vec::new());
            while reader.read_until(b'\n', &mut buffer).map(|n| n > 0).unwrap_or(false) {
                sink(String::from_utf8_lossy(&buffer).trim_end_matches(['\r', '\n']), is_error);
                buffer.clear();
            }
        })
    };
    let out = child.stdout.take().map(|s| pump(Box::new(s), false));
    let errs = child.stderr.take().map(|s| pump(Box::new(s), true));
    let status = child.wait().map_err(|e| e.to_string())?;
    for handle in [out, errs].into_iter().flatten() {
        let _ = handle.join();
    }
    Ok(status.code().unwrap_or(-1))
}

// ------------------------------------------------------------------------------- macros

/// What the macros of a tool stand for at the moment it runs.
#[derive(Debug, Clone, Default)]
pub struct MacroContext {
    pub file: Option<PathBuf>,
    pub solution_dir: Option<PathBuf>,
    pub project_dir: Option<PathBuf>,
    pub selected_text: Option<String>,
    /// 1-based.
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub prompt: Option<String>,
}

pub const MACROS: [(&str, &str); 10] = [
    ("$FilePath$", "The current file, full path"),
    ("$FileDir$", "The folder of the current file"),
    ("$FileName$", "The current file's name"),
    ("$FileNameWithoutExtension$", "The current file's name without its extension"),
    ("$SolutionDir$", "The folder of the solution"),
    ("$ProjectDir$", "The folder of the current file's project"),
    ("$SelectedText$", "The text selected in the editor"),
    ("$LineNumber$", "The caret's line (from 1)"),
    ("$ColumnNumber$", "The caret's column (from 1)"),
    ("$Prompt$", "A value asked when the tool runs"),
];

/// How values are quoted for the shell that reads the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quoting {
    /// sh, bash, zsh, fish, Git Bash: single quotes.
    Posix,
    /// Windows' cmd.exe: double quotes.
    Cmd,
    /// PowerShell: single quotes, without variable expansion.
    PowerShell,
    /// Not quoted (working directory).
    Raw,
}

impl Quoting {
    /// The quoting for a shell, from its program name.
    pub fn for_shell(program: &str) -> Self {
        let name = Path::new(&program.replace('\\', "/")).file_stem().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
        match name.as_str() {
            "cmd" => Quoting::Cmd,
            "pwsh" | "powershell" => Quoting::PowerShell,
            _ => Quoting::Posix,
        }
    }

    pub fn quote(self, value: &str) -> String {
        let plain = !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:=@+,".contains(c) || (c == '\\' && self != Quoting::Posix));
        if plain || self == Quoting::Raw {
            return value.to_string();
        }
        match self {
            Quoting::Posix => format!("'{}'", value.replace('\'', r"'\''")),
            Quoting::PowerShell => format!("'{}'", value.replace('\'', "''")),
            Quoting::Cmd => format!("\"{}\"", value.replace('"', "\"\"")),
            Quoting::Raw => value.to_string(),
        }
    }
}

/// The macros a command line uses (`$Prompt$` asks a value, `$FilePath$` needs a file…).
pub fn macros_used(template: &str) -> Vec<&'static str> {
    MACROS.iter().map(|(m, _)| *m).filter(|m| template.contains(m)).collect()
}

/// Replaces the macros, each value quoted for the shell. A macro without a value (no file
/// open for `$FilePath$`) is an error that names it.
pub fn expand(template: &str, context: &MacroContext, quoting: Quoting) -> Result<String, String> {
    let path_text = |p: &Path| p.to_string_lossy().to_string();
    let mut out = template.to_string();
    for name in macros_used(template) {
        let value: Option<String> = match name {
            "$FilePath$" => context.file.as_deref().map(path_text),
            "$FileDir$" => context.file.as_deref().and_then(Path::parent).map(path_text),
            "$FileName$" => context.file.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().to_string()),
            "$FileNameWithoutExtension$" => context.file.as_deref().and_then(Path::file_stem).map(|n| n.to_string_lossy().to_string()),
            "$SolutionDir$" => context.solution_dir.as_deref().map(path_text),
            "$ProjectDir$" => context.project_dir.as_deref().or(context.solution_dir.as_deref()).map(path_text),
            "$SelectedText$" => Some(context.selected_text.clone().unwrap_or_default()),
            "$LineNumber$" => context.line.map(|l| l.to_string()),
            "$ColumnNumber$" => context.column.map(|c| c.to_string()),
            "$Prompt$" => context.prompt.clone(),
            _ => None,
        };
        let Some(value) = value else {
            return Err(match name {
                "$FilePath$" | "$FileDir$" | "$FileName$" | "$FileNameWithoutExtension$" | "$LineNumber$" | "$ColumnNumber$" => format!("{name} needs a file open in the editor"),
                "$SolutionDir$" | "$ProjectDir$" => format!("{name} needs an open solution or folder"),
                _ => format!("{name} has no value"),
            });
        };
        out = out.replace(name, &quoting.quote(&value));
    }
    Ok(out)
}

// ------------------------------------------------------------------------------ writing

/// The commented manifest of a new plugin.
pub fn scaffold(name: &str) -> String {
    let name = name.replace('"', "'");
    format!(
        r##"// NextIDE plugin manifest (JSON with comments and trailing commas).
// Every section is optional. Reload from Settings > Plugins after editing this file.
{{
  "name": "{name}",
  "version": "1.0.0",
  "description": "What this plugin adds.",
  "author": "",

  // External tools: Tools > External Tools, the command palette (Search everywhere), and a
  // shortcut in Settings > Keymap. Macros in "command" and "workingDirectory":
  //   $FilePath$ $FileDir$ $FileName$ $FileNameWithoutExtension$ $SolutionDir$ $ProjectDir$
  //   $SelectedText$ $LineNumber$ $ColumnNumber$ $Prompt$ (asked when the tool runs)
  // Values are quoted for the shell (paths with spaces are safe).
  "externalTools": [
    {{
      "id": "hello",                       // stable id (shortcuts are saved by it)
      "name": "Say hello",
      "description": "Prints the current file name.",
      "command": "echo Hello from $FileName$",
      "workingDirectory": "$SolutionDir$",
      "runIn": "output",                   // "terminal" (integrated terminal) or "output" (Tools log)
      "saveAll": false,                    // save every file first
      "shortcut": "",                      // e.g. "Ctrl+Alt+H" or a chord "Ctrl+K H"
      "contextMenus": ["editor"]           // also in the "editor" and/or "explorer" right-click menus
    }}
  ],

  // Language servers for file extensions NextIDE does not know: diagnostics, completion,
  // hover, go to definition… through the Language Server Protocol (stdio).
  "languageServers": [
    // {{
    //   "name": "Lua language server",
    //   "command": "lua-language-server",   // a program on the PATH, or a full path
    //   "args": [],
    //   "extensions": ["lua"],
    //   "languageId": "lua",
    //   "initializationOptions": {{}},
    //   "settings": {{}}
    // }}
  ],

  // Live templates: type the abbreviation and press Tab. Language: csharp, javascript,
  // python, rust, go or html. $name=default$ are placeholders, $END$ is where the caret ends.
  "liveTemplates": [
    // {{ "abbreviation": "todo", "description": "TODO comment", "body": "// TODO: $END$", "language": "csharp" }}
  ],

  // File templates, offered by New > File from template in the explorer. $NAME$ is the file
  // name without its extension.
  "fileTemplates": [
    // {{ "name": "Markdown note", "extension": "md", "body": "# $NAME$\n\n" }}
  ],

  // Colour themes (Settings > Appearance). Missing colours are taken from the built-in theme
  // of the same mode. Keys: background, side, bars, raised, raisedHigh, lowest, text, muted,
  // outline, outlineVariant, accent, onAccent, accentContainer, onAccentContainer, selected,
  // onSelected, tertiary, error, warning, success, info, keyword, type, function, string,
  // number, comment, constant, property, parameter, variable, operator, punctuation,
  // attribute, tag, namespace.
  "themes": [
    // {{ "name": "Solarized dark", "dark": true, "colors": {{ "background": "#002B36", "text": "#93A1A1", "accent": "#268BD2", "keyword": "#859900" }} }}
  ],
}}
"##
    )
}

/// Adds (or replaces, same id) an external tool in the user's plugin, creating it if needed.
/// The manifest is rewritten as plain JSON: comments of that file are not kept.
pub fn save_user_tool(global: &Path, tool: &ExternalTool) -> Result<PathBuf, String> {
    let dir = global.join(USER_PLUGIN);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let path = dir.join(MANIFEST);
    let mut root: serde_json::Value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&super::runconfig::strip_jsonc(&text)).map_err(|e| format!("{} cannot be read: {e}", path.display()))?,
        Err(_) => serde_json::json!({ "name": "My tools", "version": "1.0.0", "description": "External tools created in Settings > Plugins." }),
    };
    let entry = serde_json::json!({
        "id": tool.key(),
        "name": tool.name,
        "description": tool.description,
        "command": tool.command,
        "workingDirectory": tool.working_directory,
        "runIn": if tool.run_in == RunIn::Output { "output" } else { "terminal" },
        "saveAll": tool.save_all,
        "shortcut": tool.shortcut,
        "contextMenus": tool.context_menus,
    });
    let object = root.as_object_mut().ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    let tools = object.entry("externalTools").or_insert_with(|| serde_json::json!([]));
    let list = tools.as_array_mut().ok_or_else(|| "\"externalTools\" is not a list".to_string())?;
    let key = tool.key();
    match list.iter().position(|t| t.get("id").and_then(|v| v.as_str()).map(slug).as_deref() == Some(key.as_str())) {
        Some(index) => list[index] = entry,
        None => list.push(entry),
    }
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    std::fs::write(&path, text + "\n").map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    Ok(path)
}

/// Creates `plugins/<name>/plugin.json` from the commented scaffold.
pub fn create_plugin(global: &Path, name: &str) -> Result<PathBuf, String> {
    let folder = slug(name);
    if folder.is_empty() {
        return Err("Give the plugin a name made of letters or digits".to_string());
    }
    let dir = global.join(&folder);
    if dir.exists() {
        return Err(format!("A plugin folder named {folder} already exists"));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let path = dir.join(MANIFEST);
    std::fs::write(&path, scaffold(name.trim())).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scaffold_parses_and_partial_or_bad_manifests_are_reported() {
        let (manifest, warnings) = parse_manifest(&scaffold("My \"tools\"")).unwrap();
        assert_eq!(manifest.name, "My 'tools'");
        assert_eq!(manifest.external_tools.len(), 1);
        let tool = &manifest.external_tools[0];
        assert_eq!((tool.key().as_str(), tool.run_in, tool.in_menu("Editor"), tool.in_menu("explorer")), ("hello", RunIn::Output, true, false));
        assert!(manifest.language_servers.is_empty() && warnings.is_empty());

        // Partial: only a server, unknown fields ignored, defaults for the rest.
        let (manifest, warnings) = parse_manifest(r#"{ "languageServers": [{ "command": "lua-ls", "extensions": ["lua"], "future": 1 }], "other": true }"#).unwrap();
        assert_eq!(manifest.language_servers[0].command, "lua-ls");
        assert_eq!(manifest.language_servers[0].initialization_options, serde_json::Value::Null);
        assert!(manifest.name.is_empty() && warnings.is_empty());
        // Incomplete entries are warnings, not errors.
        let (_, warnings) = parse_manifest(r#"{ "externalTools": [{ "name": "No command" }], "languageServers": [{ "name": "x", "command": "y" }] }"#).unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        // Broken JSON or a wrong type: an error with its position.
        let error = parse_manifest("{ \"name\": \"x\",\n  \"externalTools\": 3 }").unwrap_err();
        assert!(error.contains("line 2"), "{error}");
        assert!(parse_manifest("{ name: x }").is_err());
        assert_eq!(slug("Grep TODO!"), "grep-todo");
    }

    #[test]
    fn macros_are_quoted_for_each_shell() {
        let context = MacroContext {
            file: Some(PathBuf::from("/home/me/My Project/src/main file.rs")),
            solution_dir: Some(PathBuf::from("/home/me/My Project")),
            selected_text: Some("it's $HOME".into()),
            line: Some(12),
            ..Default::default()
        };
        assert_eq!(expand("wc -l $FilePath$", &context, Quoting::Posix).unwrap(), "wc -l '/home/me/My Project/src/main file.rs'");
        assert_eq!(expand("grep $SelectedText$ .", &context, Quoting::Posix).unwrap(), r"grep 'it'\''s $HOME' .");
        assert_eq!(expand("echo $FileName$:$LineNumber$", &context, Quoting::Posix).unwrap(), "echo 'main file.rs':12");
        assert_eq!(expand("$ProjectDir$", &context, Quoting::Raw).unwrap(), "/home/me/My Project", "falls back to the solution");
        let windows = MacroContext { file: Some(PathBuf::from(r"C:\Users\Me\My Docs\a.cs")), selected_text: Some(r#"say "hi""#.into()), ..Default::default() };
        assert_eq!(expand("type $FilePath$", &windows, Quoting::Cmd).unwrap(), r#"type "C:\Users\Me\My Docs\a.cs""#);
        assert_eq!(expand("echo $SelectedText$", &windows, Quoting::Cmd).unwrap(), r#"echo "say ""hi""""#);
        assert_eq!(expand("Get-Content $FilePath$", &windows, Quoting::PowerShell).unwrap(), r"Get-Content 'C:\Users\Me\My Docs\a.cs'");
        let plain = MacroContext { file: Some(PathBuf::from(r"C:\src\a.cs")), ..Default::default() };
        assert_eq!(expand("type $FilePath$", &plain, Quoting::Cmd).unwrap(), r"type C:\src\a.cs", "no quotes when not needed");
        // A macro without a value names itself; an empty selection is an empty argument.
        assert_eq!(expand("cat $FilePath$", &MacroContext::default(), Quoting::Posix).unwrap_err(), "$FilePath$ needs a file open in the editor");
        assert_eq!(expand("echo $SelectedText$", &MacroContext::default(), Quoting::Posix).unwrap(), "echo ''");
        assert_eq!(macros_used("x $Prompt$ $FilePath$"), ["$FilePath$", "$Prompt$"]);
        assert_eq!((Quoting::for_shell(r"C:\Windows\System32\cmd.exe"), Quoting::for_shell("pwsh.exe"), Quoting::for_shell("/bin/zsh")), (Quoting::Cmd, Quoting::PowerShell, Quoting::Posix));
    }

    #[test]
    fn plugins_are_scanned_enabled_or_not_and_tools_written_from_the_form() {
        let dir = crate::core::db::tests::TempDir::new();
        let global = dir.file("plugins/.keep", "");
        let global = global.parent().unwrap().to_path_buf();
        create_plugin(&global, "Lua support").unwrap();
        assert!(create_plugin(&global, "Lua support").is_err(), "the folder exists");
        dir.file("plugins/broken/plugin.json", "{ \"name\": ");
        dir.file("project/.nextide/plugins/team/plugin.json", r#"{ "name": "Team", "externalTools": [{ "name": "Lint", "command": "make lint", "shortcut": "Ctrl+Alt+L" }] }"#);
        let mut tool = ExternalTool { name: "Count lines".into(), command: "wc -l $FilePath$".into(), run_in: RunIn::Output, ..Default::default() };
        save_user_tool(&global, &tool).unwrap();
        tool.command = "wc -w $FilePath$".into();
        save_user_tool(&global, &tool).unwrap(); // same id: replaced

        let project = dir.0.join("project");
        let plugins = scan(&global, Some(&project), &["lua-support".to_string()]);
        let ids: Vec<&str> = plugins.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["broken", "lua-support", "user", "solution.team"]);
        assert!(plugins[0].error.is_some() && !plugins[0].active());
        assert!(!plugins[1].enabled && plugins[1].error.is_none());
        assert_eq!(plugins[2].manifest.external_tools.len(), 1);
        assert_eq!(plugins[2].manifest.external_tools[0].command, "wc -w $FilePath$");
        assert_eq!(plugins[3].source, Source::Solution);
        assert!(!plugins[3].fingerprint.is_empty());
        let tools = tools(&plugins);
        assert_eq!(tools.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["user/count-lines", "solution.team/lint"]);
        assert_eq!(plugins[3].summary(), "1 external tool");

        // Servers by extension and themes, of enabled plugins only.
        dir.file("plugins/zig/plugin.json", r##"{ "languageServers": [{ "name": "zls", "command": "zls", "extensions": [".zig", "zon"] }], "themes": [{ "name": "Night Owl", "dark": true, "colors": { "background": "#011627" } }] }"##);
        let plugins = scan(&global, None, &[]);
        assert_eq!(server_index(&plugins, Path::new("/x/main.zig")), Some(0));
        assert_eq!(server_index(&plugins, Path::new("/x/build.ZON")), Some(0));
        assert_eq!(server_index(&plugins, Path::new("/x/main.rs")), None);
        assert_eq!(themes(&plugins).iter().map(|(id, t)| (id.as_str(), t.dark)).collect::<Vec<_>>(), [("plugin:zig/night-owl", true)]);
        assert!(server_index(&scan(&global, None, &["zig".to_string()]), Path::new("/x/main.zig")).is_none(), "disabled");
    }

    #[cfg(unix)]
    #[test]
    fn command_lines_run_through_the_shell_and_stream_their_output() {
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = lines.clone();
        let code = run_command_line("echo one; echo two >&2; exit 3", None, &Default::default(), move |line, is_error| sink.lock().unwrap().push((line.to_string(), is_error))).unwrap();
        assert_eq!(code, 3);
        let mut got = lines.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, [("one".to_string(), false), ("two".to_string(), true)]);
        let context = MacroContext { file: Some(PathBuf::from("/tmp/a b/it's.txt")), ..Default::default() };
        let line = expand("printf '%s' $FilePath$", &context, Quoting::Posix).unwrap();
        let out = Arc::new(std::sync::Mutex::new(String::new()));
        let sink = out.clone();
        run_command_line(&line, None, &Default::default(), move |text, _| sink.lock().unwrap().push_str(text)).unwrap();
        assert_eq!(*out.lock().unwrap(), "/tmp/a b/it's.txt", "the quoted path reaches the program whole");
    }
}
