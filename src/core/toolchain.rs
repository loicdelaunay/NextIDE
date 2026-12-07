//! Toolchains and language servers for C/C++, Rust, Go, JavaScript/TypeScript, Python and
//! JSON (schemas).
//!
//! Each tool is looked up on the machine (PATH and usual install folders) and can also be
//! installed by NextIDE into the workspace folder next to the executable:
//! `workspace/sdks/{rust,go,node,cmake,llvm-mingw}` for compilers and runtimes,
//! `workspace/tools/…` for the language servers. Managed installations come first on the
//! PATH of builds, runs and language servers, and never touch the system configuration.

use super::paths::WorkspacePaths;
use super::process::{self, CancelToken, ProcessSpec};
use super::sdk::{self, InstallProgress};
use super::syntax::Language;
use super::{Res, err};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Toolchain {
    Cpp,
    Rust,
    Go,
    Node,
    Python,
}

impl Toolchain {
    pub const ALL: [Toolchain; 5] = [Self::Cpp, Self::Rust, Self::Go, Self::Node, Self::Python];

    pub fn label(self) -> &'static str {
        match self {
            Self::Cpp => "C / C++",
            Self::Rust => "Rust",
            Self::Go => "Go",
            Self::Node => "JavaScript / TypeScript",
            Self::Python => "Python",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Cpp => "C++",
            Self::Rust => "Rust",
            Self::Go => "Go",
            Self::Node => "Node.js",
            Self::Python => "Python",
        }
    }

    pub fn for_language(language: Language) -> Option<Self> {
        match language {
            Language::C | Language::Cpp => Some(Self::Cpp),
            Language::Rust => Some(Self::Rust),
            Language::Go => Some(Self::Go),
            Language::JavaScript | Language::TypeScript | Language::Tsx => Some(Self::Node),
            Language::Python => Some(Self::Python),
            _ => None,
        }
    }

    pub fn server(self) -> ServerKind {
        match self {
            Self::Cpp => ServerKind::Clangd,
            Self::Rust => ServerKind::RustAnalyzer,
            Self::Go => ServerKind::Gopls,
            Self::Node => ServerKind::TypeScript,
            Self::Python => ServerKind::Pyright,
        }
    }

    /// Every language server of the toolchain: its own, then the ones it runs for other
    /// languages (Node.js runs the JSON server).
    pub fn servers(self) -> &'static [ServerKind] {
        match self {
            Self::Cpp => &[ServerKind::Clangd],
            Self::Rust => &[ServerKind::RustAnalyzer],
            Self::Go => &[ServerKind::Gopls],
            Self::Node => &[ServerKind::TypeScript, ServerKind::Json, ServerKind::Html, ServerKind::Css],
            Self::Python => &[ServerKind::Pyright],
        }
    }

    /// What NextIDE can install for this toolchain, besides its language server.
    pub fn components(self) -> &'static [Component] {
        match self {
            Self::Cpp if cfg!(windows) => &[Component::Compiler, Component::CMake],
            Self::Cpp => &[Component::CMake],
            Self::Rust => &[Component::Rust],
            Self::Go => &[Component::Go],
            Self::Node => &[Component::Node],
            Self::Python => &[Component::Python],
        }
    }
}

/// Language servers. C# (Roslyn) is managed by the .NET side (`sdk.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ServerKind {
    CSharp,
    /// FsAutoComplete, a .NET tool from NuGet (`core::dotnettool`).
    FSharp,
    Clangd,
    RustAnalyzer,
    Gopls,
    TypeScript,
    Pyright,
    Json,
    Html,
    Css,
    /// A server declared by a plugin: its index in `plugins::servers` (`ui/plugins_ui.rs`).
    Plugin(u8),
}

impl ServerKind {
    pub fn for_language(language: Language) -> Option<Self> {
        match language {
            Language::CSharp => Some(Self::CSharp),
            Language::FSharp => Some(Self::FSharp),
            // Visual Basic has no server: the Roslyn server NextIDE runs does not answer for
            // .vb documents (checked: no diagnostics, no hover).
            Language::Json => Some(Self::Json),
            Language::Html => Some(Self::Html),
            Language::Css => Some(Self::Css),
            other => Toolchain::for_language(other).map(Toolchain::server),
        }
    }

    /// The server of a file: its language's, or for a file of no known language, the one a
    /// plugin declares for its extension.
    pub fn for_file(language: Language, path: &Path) -> Option<Self> {
        match Self::for_language(language) {
            // A plugin's server (Marksman for Markdown, a new language…) where NextIDE has none.
            None if matches!(language, Language::Plain | Language::Markdown) => super::plugins::server_index(&super::plugins::registry(), path).and_then(|i| u8::try_from(i).ok()).map(Self::Plugin),
            kind => kind,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CSharp => "Roslyn",
            Self::FSharp => "FsAutoComplete",
            Self::Clangd => "clangd",
            Self::RustAnalyzer => "rust-analyzer",
            Self::Gopls => "gopls",
            Self::TypeScript => "TypeScript language server",
            Self::Pyright => "Pyright",
            Self::Json => "JSON language server",
            Self::Html => "HTML language server",
            Self::Css => "CSS language server",
            Self::Plugin(index) => super::plugins::server_label(index as usize),
        }
    }

    pub fn language_label(self) -> &'static str {
        match self {
            Self::CSharp => "C#",
            Self::FSharp => "F#",
            Self::Clangd => "C/C++",
            Self::RustAnalyzer => "Rust",
            Self::Gopls => "Go",
            Self::TypeScript => "JavaScript/TypeScript",
            Self::Pyright => "Python",
            Self::Json => "JSON",
            Self::Html => "HTML",
            Self::Css => "CSS (SCSS, Less)",
            Self::Plugin(index) => super::plugins::server_language(index as usize),
        }
    }

    pub fn toolchain(self) -> Option<Toolchain> {
        match self {
            Self::CSharp | Self::FSharp => None,
            Self::Clangd => Some(Toolchain::Cpp),
            Self::RustAnalyzer => Some(Toolchain::Rust),
            Self::Gopls => Some(Toolchain::Go),
            Self::TypeScript | Self::Json | Self::Html | Self::Css => Some(Toolchain::Node),
            Self::Pyright => Some(Toolchain::Python),
            Self::Plugin(_) => None,
        }
    }

    /// Runs on Node.js (installed with npm).
    pub fn is_npm(self) -> bool {
        matches!(self, Self::TypeScript | Self::Pyright | Self::Json | Self::Html | Self::Css)
    }
}

/// Something NextIDE downloads into the workspace folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Component {
    Rust,
    Go,
    Node,
    Python,
    /// LLVM-MinGW: clang, lld and the MinGW headers in one folder (Windows).
    Compiler,
    CMake,
    Server(ServerKind),
}

impl Component {
    pub fn title(self) -> String {
        match self {
            Self::Rust => "Rust (rustup, stable toolchain)".into(),
            Self::Go => "Go".into(),
            Self::Node => "Node.js LTS".into(),
            Self::Python => "Python 3".into(),
            Self::Compiler => "LLVM-MinGW (clang, C/C++ compiler)".into(),
            Self::CMake => "CMake".into(),
            Self::Server(kind) => kind.label().into(),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Rust => "rustc, cargo, clippy, rustfmt and rust-analyzer, from static.rust-lang.org.",
            Self::Go => "The latest stable Go release from go.dev.",
            Self::Node => "Node.js and npm (latest LTS) from nodejs.org.",
            Self::Python => "CPython with pip and venv, from github.com/astral-sh/python-build-standalone (the builds uv uses).",
            Self::Compiler => "A self-contained clang toolchain for Windows, from github.com/mstorsjo/llvm-mingw.",
            Self::CMake => "The latest CMake release from github.com/Kitware/CMake.",
            Self::Server(ServerKind::Clangd) => "The clangd release from github.com/clangd/clangd.",
            Self::Server(ServerKind::RustAnalyzer) => "Installed with rustup when available, else from GitHub.",
            Self::Server(ServerKind::Gopls) => "Built with `go install golang.org/x/tools/gopls@latest`.",
            Self::Server(ServerKind::TypeScript) => "typescript-language-server and typescript, installed with npm.",
            Self::Server(ServerKind::Pyright) => "Microsoft's Pyright (types, completion, navigation), installed with npm: it needs Node.js (Settings > SDKs > JavaScript).",
            Self::Server(ServerKind::Json) => "vscode-json-language-server, installed with npm: completion, hover and validation from JSON schemas (package.json, tsconfig, appsettings, launchSettings…).",
            Self::Server(ServerKind::Html) => "vscode-html-language-server (installed with the JSON one): tags, attributes, CSS and JavaScript inside the page, formatting.",
            Self::Server(ServerKind::Css) => "vscode-css-language-server (installed with the JSON one): properties, values, colours and validation for CSS, SCSS and Less.",
            Self::Server(ServerKind::CSharp) => "Microsoft's Roslyn language server from nuget.org.",
            Self::Server(ServerKind::Plugin(_)) => "A language server declared by a plugin (Settings > Plugins).",
            Self::Server(ServerKind::FSharp) => "FsAutoComplete, the F# language server, installed with dotnet tool install from nuget.org.",
        }
    }

    /// The folder the component occupies in the workspace (removed on uninstall).
    pub fn folder(self, paths: &WorkspacePaths) -> PathBuf {
        match self {
            Self::Rust => rust_home(paths),
            Self::Go => go_root(paths),
            Self::Node => node_root(paths),
            Self::Python => python_root(paths),
            Self::Compiler => paths.sdks.join("llvm-mingw"),
            Self::CMake => paths.sdks.join("cmake"),
            Self::Server(ServerKind::Clangd) => paths.tools.join("clangd"),
            Self::Server(ServerKind::RustAnalyzer) => paths.tools.join("rust-analyzer"),
            Self::Server(ServerKind::Gopls) => go_bin_dir(paths),
            Self::Server(ServerKind::TypeScript) => paths.tools.join("typescript-language-server"),
            Self::Server(ServerKind::Pyright) => paths.tools.join("pyright"),
            // The HTML and CSS servers come in the same npm package as the JSON one.
            Self::Server(ServerKind::Json | ServerKind::Html | ServerKind::Css) => paths.tools.join("json-language-server"),
            Self::Server(ServerKind::CSharp) => sdk::language_server_dir(paths),
            // Installed by the user, never by NextIDE.
            Self::Server(ServerKind::Plugin(_)) => paths.tools.join("plugin-servers"),
            Self::Server(ServerKind::FSharp) => super::dotnettool::FSAUTOCOMPLETE.dir(paths),
        }
    }

    pub fn is_installed(self, paths: &WorkspacePaths) -> bool {
        let folder = self.folder(paths);
        match self {
            Self::Server(ServerKind::RustAnalyzer) => folder.join(exe("rust-analyzer")).is_file() || cargo_home(paths).join("bin").join(exe("rust-analyzer")).is_file(),
            _ => folder.is_dir() && std::fs::read_dir(&folder).map(|mut d| d.next().is_some()).unwrap_or(false),
        }
    }
}

// --------------------------------------------------------------------- locations

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

pub fn rust_home(paths: &WorkspacePaths) -> PathBuf {
    paths.sdks.join("rust")
}

fn cargo_home(paths: &WorkspacePaths) -> PathBuf {
    rust_home(paths).join("cargo")
}

fn rustup_home(paths: &WorkspacePaths) -> PathBuf {
    rust_home(paths).join("rustup")
}

pub fn go_root(paths: &WorkspacePaths) -> PathBuf {
    paths.sdks.join("go")
}

pub fn node_root(paths: &WorkspacePaths) -> PathBuf {
    paths.sdks.join("node")
}

pub fn python_root(paths: &WorkspacePaths) -> PathBuf {
    paths.sdks.join("python")
}

fn pyright_script(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("pyright").join("node_modules").join("pyright").join("langserver.index.js")
}

fn json_server_script(paths: &WorkspacePaths) -> PathBuf {
    extracted_server_script(paths, "vscode-json-language-server")
}

/// A server of the vscode-langservers-extracted package (JSON, HTML, CSS).
fn extracted_server_script(paths: &WorkspacePaths, name: &str) -> PathBuf {
    paths.tools.join("json-language-server").join("node_modules").join("vscode-langservers-extracted").join("bin").join(name)
}

fn go_bin_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("go-bin")
}

fn ts_server_script(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("typescript-language-server").join("node_modules").join("typescript-language-server").join("lib").join("cli.mjs")
}

fn ts_server_lib(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("typescript-language-server").join("node_modules").join("typescript").join("lib").join("tsserver.js")
}

/// Folders holding managed executables, in lookup order.
pub fn managed_bin_dirs(paths: &WorkspacePaths) -> Vec<PathBuf> {
    let node = if cfg!(windows) { node_root(paths) } else { node_root(paths).join("bin") };
    let python = python_root(paths);
    let cmake = if cfg!(target_os = "macos") { paths.sdks.join("cmake").join("CMake.app").join("Contents").join("bin") } else { paths.sdks.join("cmake").join("bin") };
    vec![
        cargo_home(paths).join("bin"),
        go_root(paths).join("bin"),
        node,
        paths.sdks.join("llvm-mingw").join("bin"),
        cmake,
        paths.tools.join("clangd").join("bin"),
        go_bin_dir(paths),
        paths.tools.join("rust-analyzer"),
        if cfg!(windows) { python.clone() } else { python.join("bin") },
        python.join("Scripts"),
    ]
}

/// The environment of builds, runs and language servers: managed toolchains first on PATH.
pub fn environment(paths: &WorkspacePaths) -> HashMap<String, String> {
    let mut env = HashMap::new();
    let mut dirs: Vec<PathBuf> = managed_bin_dirs(paths).into_iter().filter(|d| d.is_dir()).collect();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if let Ok(joined) = std::env::join_paths(dirs) {
        env.insert("PATH".into(), joined.to_string_lossy().to_string());
    }
    if rustup_home(paths).is_dir() {
        env.insert("RUSTUP_HOME".into(), rustup_home(paths).to_string_lossy().to_string());
        env.insert("CARGO_HOME".into(), cargo_home(paths).to_string_lossy().to_string());
    }
    super::net::child_environment(&mut env);
    env
}

/// Finds an executable on a PATH value (the process PATH when `None`).
pub fn which(name: &str, path: Option<&str>) -> Option<PathBuf> {
    let value = match path {
        Some(path) => std::ffi::OsString::from(path),
        None => std::env::var_os("PATH")?,
    };
    let has_extension = Path::new(name).extension().is_some();
    let extensions: &[&str] = if cfg!(windows) && !has_extension { &["exe", "cmd", "bat"] } else { &[""] };
    for dir in std::env::split_paths(&value) {
        for extension in extensions {
            let candidate = if extension.is_empty() { dir.join(name) } else { dir.join(format!("{name}.{extension}")) };
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// "rustc 1.83.0 (90b35a623 2024-11-26)" → "1.83.0"; "go version go1.23.4 linux/amd64" → "1.23.4".
pub fn parse_version(output: &str) -> Option<String> {
    static VERSION: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let regex = VERSION.get_or_init(|| regex::Regex::new(r"(\d+\.\d+(?:\.\d+)?)").unwrap());
    let line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    regex.captures(line).map(|c| c[1].to_string()).or_else(|| Some(line.chars().take(40).collect()))
}

fn version_of(program: &Path, args: &[&str], env: &HashMap<String, String>) -> Option<String> {
    let spec = ProcessSpec { program: program.to_path_buf(), args: args.iter().map(|a| a.to_string()).collect(), cwd: None, env: env.clone() };
    let output = process::capture(&spec).ok()?;
    if !output.ok() {
        return None;
    }
    let text = if output.stdout.trim().is_empty() { output.stderr } else { output.stdout };
    parse_version(&text)
}

// --------------------------------------------------------------------- detection

/// One executable of a toolchain, as found on this machine.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tool {
    pub name: String,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    /// Lives in the workspace folder (installed by NextIDE).
    pub managed: bool,
    /// Found, but it did not start (e.g. a rustup proxy whose component is missing).
    pub problem: Option<String>,
}

impl Tool {
    pub fn found(&self) -> bool {
        self.path.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct Status {
    pub toolchain: Toolchain,
    pub tools: Vec<Tool>,
    pub server: Tool,
    /// The other servers it runs (Node.js: the JSON server).
    pub others: Vec<(ServerKind, Tool)>,
}

impl Status {
    /// The executable (or script) of one of the toolchain's servers.
    pub fn server_tool(&self, kind: ServerKind) -> Option<&Tool> {
        if self.toolchain.server() == kind {
            return Some(&self.server);
        }
        self.others.iter().find(|(k, _)| *k == kind).map(|(_, t)| t)
    }

    /// The Python interpreter found.
    pub fn python(&self) -> Option<&Tool> {
        self.tools.iter().find(|t| t.found() && t.name.starts_with("py"))
    }

    pub fn tool(&self, name: &str) -> Option<&Tool> {
        self.tools.iter().find(|t| t.name == name && t.found())
    }

    /// The main executable is available (compiler or runtime).
    pub fn is_ready(&self) -> bool {
        match self.toolchain {
            Toolchain::Cpp => self.tools.iter().any(|t| t.found() && t.name != "cmake" && t.name != "ninja" && t.name != "make"),
            Toolchain::Rust => self.tool("cargo").is_some(),
            Toolchain::Go => self.tool("go").is_some(),
            Toolchain::Node => self.tool("node").is_some(),
            Toolchain::Python => self.python().is_some(),
        }
    }
}

fn probe(paths: &WorkspacePaths, env: &HashMap<String, String>, name: &str, candidates: &[PathBuf], args: &[&str]) -> Tool {
    let path_var = env.get("PATH").map(String::as_str);
    let found = candidates.iter().find(|c| c.is_file()).cloned().or_else(|| which(name, path_var));
    let Some(path) = found else { return Tool { name: name.to_string(), ..Tool::default() } };
    let managed = path.starts_with(&paths.root);
    match version_of(&path, args, env) {
        Some(version) => Tool { name: name.to_string(), path: Some(path), version: Some(version), managed, problem: None },
        None => Tool { name: name.to_string(), path: None, version: None, managed, problem: Some(format!("{} did not start", path.display())) },
    }
}

/// Looks for the toolchain's executables and language server. Runs `--version` commands:
/// call it from a worker thread.
pub fn detect(paths: &WorkspacePaths, toolchain: Toolchain) -> Status {
    let env = environment(paths);
    let tool = |name: &str, candidates: &[PathBuf], args: &[&str]| probe(paths, &env, name, candidates, args);
    let home = home_dir();
    let mut others = Vec::new();
    let (tools, server) = match toolchain {
        Toolchain::Cpp => {
            let mut tools = Vec::new();
            if cfg!(windows) {
                if let Some(msvc) = detect_msvc() {
                    tools.push(msvc);
                }
            }
            for name in ["g++", "clang++", "gcc", "clang"] {
                let found = tool(name, &[], &["--version"]);
                if found.found() || found.problem.is_some() {
                    tools.push(found);
                }
            }
            tools.push(tool("cmake", &[], &["--version"]));
            for name in ["ninja", if cfg!(windows) { "mingw32-make" } else { "make" }] {
                let found = tool(name, &[], &["--version"]);
                if found.found() {
                    tools.push(found);
                }
            }
            let llvm = if cfg!(windows) { vec![PathBuf::from(r"C:\Program Files\LLVM\bin\clangd.exe")] } else { vec![] };
            (tools, tool("clangd", &llvm, &["--version"]))
        }
        Toolchain::Rust => {
            let user_bin = home.as_ref().map(|h| h.join(".cargo").join("bin"));
            let in_user = |name: &str| user_bin.iter().map(|b| b.join(exe(name))).collect::<Vec<_>>();
            let tools = vec![tool("rustc", &in_user("rustc"), &["--version"]), tool("cargo", &in_user("cargo"), &["--version"]), tool("rustup", &in_user("rustup"), &["--version"])];
            let mut candidates = vec![paths.tools.join("rust-analyzer").join(exe("rust-analyzer"))];
            candidates.extend(in_user("rust-analyzer"));
            // A rustup proxy without the component is on PATH but does not start: try the rest.
            let mut server = tool("rust-analyzer", &[], &["--version"]);
            if !server.found() {
                for candidate in candidates.iter().filter(|c| c.is_file()) {
                    let other = tool("rust-analyzer", std::slice::from_ref(candidate), &["--version"]);
                    if other.found() {
                        server = other;
                        break;
                    }
                }
            }
            (tools, server)
        }
        Toolchain::Go => {
            let mut gopls = vec![go_bin_dir(paths).join(exe("gopls"))];
            gopls.extend(home.as_ref().map(|h| h.join("go").join("bin").join(exe("gopls"))));
            (vec![tool("go", &[], &["version"])], tool("gopls", &gopls, &["version"]))
        }
        Toolchain::Node => {
            let tools = vec![tool("node", &[], &["--version"]), npm_tool(paths, &env)];
            let script = ts_server_script(paths);
            let server = if script.is_file() {
                let version = std::fs::read_to_string(script.parent().and_then(Path::parent).map(|p| p.join("package.json")).unwrap_or_default())
                    .ok()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .and_then(|json| json.get("version").and_then(|v| v.as_str()).map(str::to_string));
                Tool { name: "typescript-language-server".into(), path: Some(script), version, managed: true, problem: None }
            } else {
                tool("typescript-language-server", &[], &["--version"])
            };
            others.push((ServerKind::Json, npm_script_tool("vscode-json-language-server", &json_server_script(paths), "vscode-langservers-extracted", path_var(&env))));
            for (kind, name) in [(ServerKind::Html, "vscode-html-language-server"), (ServerKind::Css, "vscode-css-language-server")] {
                others.push((kind, npm_script_tool(name, &extracted_server_script(paths, name), "vscode-langservers-extracted", path_var(&env))));
            }
            (tools, server)
        }
        Toolchain::Python => {
            // The interpreter: python3, python, or the Windows launcher (the Microsoft Store
            // stub named python.exe does not start, and is reported as such).
            let managed = if cfg!(windows) { python_root(paths).join("python.exe") } else { python_root(paths).join("bin").join("python3") };
            let names: &[&str] = if cfg!(windows) { &["python", "python3", "py"] } else { &["python3", "python"] };
            let (mut interpreter, mut problem) = (None, None);
            for name in names {
                let candidates = if *name == "py" { vec![] } else { vec![managed.clone()] };
                let probe = tool(name, &candidates, &["--version"]);
                if probe.found() {
                    interpreter = Some(probe);
                    break;
                }
                if probe.problem.is_some() && problem.is_none() {
                    problem = Some(probe);
                }
            }
            let mut tools = vec![interpreter.or(problem).unwrap_or(Tool { name: "python".into(), ..Tool::default() })];
            let pip_candidates = if cfg!(windows) { vec![python_root(paths).join("Scripts").join("pip.exe")] } else { vec![python_root(paths).join("bin").join("pip3")] };
            let pip = tool(if cfg!(windows) { "pip" } else { "pip3" }, &pip_candidates, &["--version"]);
            tools.push(Tool { name: "pip".into(), ..pip });
            let script = pyright_script(paths);
            let server = if script.is_file() {
                npm_script_tool("pyright", &script, "pyright", path_var(&env))
            } else {
                match which("pyright-langserver", path_var(&env)) {
                    Some(path) => Tool { name: "pyright".into(), path: Some(path), version: None, managed: false, problem: None },
                    None => Tool { name: "pyright".into(), ..Tool::default() },
                }
            };
            (tools, server)
        }
    };
    Status { toolchain, tools, server, others }
}

fn path_var(env: &HashMap<String, String>) -> Option<&str> {
    env.get("PATH").map(String::as_str)
}

/// A language server installed with npm into the workspace: found when its script is there
/// (its version read from the package.json of `package`).
fn npm_script_tool(name: &str, script: &Path, package: &str, _path: Option<&str>) -> Tool {
    if !script.is_file() {
        return Tool { name: name.into(), ..Tool::default() };
    }
    let package_json = script.ancestors().find(|a| a.file_name().map(|n| n == package).unwrap_or(false)).map(|dir| dir.join("package.json"));
    let version = package_json
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| json.get("version").and_then(|v| v.as_str()).map(str::to_string));
    Tool { name: name.into(), path: Some(script.to_path_buf()), version, managed: true, problem: None }
}

fn npm_tool(paths: &WorkspacePaths, env: &HashMap<String, String>) -> Tool {
    match npm_command(env) {
        Some(spec) => {
            let mut probe = spec.clone();
            probe.args.push("--version".into());
            let version = process::capture(&probe).ok().filter(|o| o.ok()).and_then(|o| parse_version(&o.stdout));
            let path = spec.args.first().map(PathBuf::from).filter(|p| p.extension().map(|e| e == "js").unwrap_or(false)).unwrap_or(spec.program.clone());
            let managed = path.starts_with(&paths.root);
            match version {
                Some(version) => Tool { name: "npm".into(), path: Some(path), version: Some(version), managed, problem: None },
                None => Tool { name: "npm".into(), problem: Some("npm did not start".into()), ..Tool::default() },
            }
        }
        None => Tool { name: "npm".into(), ..Tool::default() },
    }
}

/// Visual Studio's C++ build tools, located with vswhere.
fn detect_msvc() -> Option<Tool> {
    let program_files = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from)?;
    let vswhere = program_files.join("Microsoft Visual Studio").join("Installer").join("vswhere.exe");
    if !vswhere.is_file() {
        return None;
    }
    let query = |property: &str| {
        let spec = ProcessSpec {
            program: vswhere.clone(),
            args: ["-latest", "-products", "*", "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", property].map(String::from).to_vec(),
            ..ProcessSpec::default()
        };
        process::capture(&spec).ok().map(|o| o.stdout.trim().to_string()).filter(|s| !s.is_empty())
    };
    let path = query("installationPath")?;
    Some(Tool { name: "MSVC (Visual Studio)".into(), path: Some(PathBuf::from(path)), version: query("catalog_productDisplayVersion"), managed: false, problem: None })
}

/// How to run npm: through node and `npm-cli.js` (no shell shims), else the `npm` command.
pub fn npm_command(env: &HashMap<String, String>) -> Option<ProcessSpec> {
    let path_var = env.get("PATH").map(String::as_str);
    if let Some(node) = which("node", path_var) {
        let dir = node.parent().unwrap_or(Path::new("."));
        let candidates = [
            dir.join("node_modules").join("npm").join("bin").join("npm-cli.js"),
            dir.join("..").join("lib").join("node_modules").join("npm").join("bin").join("npm-cli.js"),
            PathBuf::from("/usr/share/nodejs/npm/bin/npm-cli.js"),
            PathBuf::from("/usr/lib/node_modules/npm/bin/npm-cli.js"),
        ];
        if let Some(script) = candidates.iter().find(|c| c.is_file()) {
            return Some(ProcessSpec { program: node, args: vec![script.to_string_lossy().to_string()], cwd: None, env: env.clone() });
        }
    }
    which("npm", path_var).map(|npm| ProcessSpec { program: npm, args: vec![], cwd: None, env: env.clone() })
}

// ---------------------------------------------------------------- language servers

#[derive(Debug, Clone, PartialEq)]
pub struct ServerCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// `initializationOptions` of the LSP handshake (null when none).
    pub init_options: Value,
}

/// clangd's arguments. On Windows, the MinGW compilers named in a `compile_commands.json`
/// (NextIDE's llvm-mingw, MSYS2) may be run by clangd to learn their target and standard
/// headers; without it clangd assumes MSVC and finds no `<vector>`. Only those folders,
/// never a project's own, so that opening a repository cannot run its programs.
fn clangd_args(paths: &WorkspacePaths, windows: bool) -> Vec<String> {
    let mut args = vec!["--background-index".to_string(), "--header-insertion=never".to_string()];
    if windows {
        let llvm_mingw = paths.sdks.join("llvm-mingw").join("bin").to_string_lossy().replace('\\', "/");
        args.push(format!("--query-driver={llvm_mingw}/*,C:/msys64/*/bin/*"));
    }
    args
}

/// The command line that starts a language server found by `detect`.
pub fn server_command(paths: &WorkspacePaths, kind: ServerKind, executable: &Path) -> Option<ServerCommand> {
    let env = environment(paths);
    match kind {
        ServerKind::CSharp | ServerKind::Plugin(_) => None,
        ServerKind::FSharp => Some(ServerCommand { program: executable.to_path_buf(), args: vec![], init_options: serde_json::json!({ "AutomaticWorkspaceInit": true }) }),
        ServerKind::Clangd => Some(ServerCommand { program: executable.to_path_buf(), args: clangd_args(paths, cfg!(windows)), init_options: Value::Null }),
        ServerKind::RustAnalyzer | ServerKind::Gopls => Some(ServerCommand { program: executable.to_path_buf(), args: vec![], init_options: Value::Null }),
        ServerKind::Pyright | ServerKind::Json | ServerKind::Html | ServerKind::Css => {
            let init_options = match kind {
                ServerKind::Json | ServerKind::Css => serde_json::json!({ "provideFormatter": true }),
                ServerKind::Html => serde_json::json!({ "provideFormatter": true, "embeddedLanguages": { "css": true, "javascript": true } }),
                _ => Value::Null,
            };
            let is_script = executable.extension().map(|e| e == "js").unwrap_or(false) || executable.extension().is_none() && executable.starts_with(&paths.tools);
            if is_script {
                let node = which("node", env.get("PATH").map(String::as_str))?;
                Some(ServerCommand { program: node, args: vec![executable.to_string_lossy().to_string(), "--stdio".into()], init_options })
            } else {
                Some(ServerCommand { program: executable.to_path_buf(), args: vec!["--stdio".into()], init_options })
            }
        }
        ServerKind::TypeScript => {
            // typescript-language-server drives tsserver.js, which TypeScript 7 (the native
            // compiler) no longer ships: point it at the TypeScript 5 installed beside it, so a
            // project with TypeScript 7 in its node_modules still works.
            let tsserver = ts_server_lib(paths);
            let init_options = if tsserver.is_file() { serde_json::json!({ "tsserver": { "path": tsserver.to_string_lossy() } }) } else { Value::Null };
            if executable.extension().map(|e| e == "mjs" || e == "js").unwrap_or(false) {
                let node = which("node", env.get("PATH").map(String::as_str))?;
                Some(ServerCommand { program: node, args: vec![executable.to_string_lossy().to_string(), "--stdio".into()], init_options })
            } else {
                Some(ServerCommand { program: executable.to_path_buf(), args: vec!["--stdio".into()], init_options })
            }
        }
    }
}

/// The LSP language identifier of a file.
pub fn language_id(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match Language::from_path(path) {
        Language::CSharp => "csharp",
        Language::FSharp => "fsharp",
        Language::VisualBasic => "vb",
        Language::Razor => "razor",
        Language::Dockerfile => "dockerfile",
        Language::GdScript => "gdscript",
        Language::Rust => "rust",
        Language::Go => "go",
        Language::JavaScript if extension == "jsx" => "javascriptreact",
        Language::JavaScript => "javascript",
        Language::TypeScript => "typescript",
        Language::Tsx => "typescriptreact",
        Language::C => "c",
        Language::Cpp => "cpp",
        // JSON with comments: the server accepts comments there instead of reporting them.
        Language::Json if extension == "jsonc" || is_jsonc_file(path) => "jsonc",
        Language::Json => "json",
        Language::Yaml => "yaml",
        Language::Toml => "toml",
        Language::Xml => "xml",
        Language::Python => "python",
        Language::Sql => "sql",
        Language::Proto => "proto",
        Language::Http => "http",
        Language::Html => "html",
        Language::Css if extension == "scss" => "scss",
        Language::Css if extension == "less" => "less",
        Language::Css => "css",
        Language::Vue if extension == "svelte" => "svelte",
        Language::Vue => "vue",
        Language::Markdown => "markdown",
        Language::Plain => super::plugins::language_id(path).unwrap_or("plaintext"),
    }
}

/// Well-known JSON files that allow comments (tsconfig, VS Code settings, devcontainer…).
fn is_jsonc_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.starts_with("tsconfig") || name.starts_with("jsconfig") || name.starts_with(".eslintrc") || name.ends_with(".code-workspace")
        || matches!(name.as_str(), "devcontainer.json" | ".devcontainer.json" | "launch.json" | "tasks.json" | "settings.json" | "extensions.json" | "keybindings.json" | "deno.jsonc" | ".babelrc" | "turbo.json")
}

// --------------------------------------------------------------------- installing

fn os_arch() -> (&'static str, &'static str) {
    let os = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "darwin",
        _ => "linux",
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "amd64",
    };
    (os, arch)
}

fn rust_triple() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "aarch64") => "aarch64-pc-windows-msvc",
        ("windows", _) => "x86_64-pc-windows-msvc",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", _) => "x86_64-apple-darwin",
        (_, "aarch64") => "aarch64-unknown-linux-gnu",
        _ => "x86_64-unknown-linux-gnu",
    }
}

/// Installs a component. `log` receives the output of the tools that run during the install.
pub fn install(paths: &WorkspacePaths, component: Component, cancel: &CancelToken, progress: &dyn Fn(InstallProgress), log: &(dyn Fn(String) + Send + Sync)) -> Res<String> {
    paths.ensure_created().map_err(err)?;
    match component {
        Component::Rust => install_rust(paths, cancel, progress, log),
        Component::Go => install_go(paths, cancel, progress),
        Component::Node => install_node(paths, cancel, progress),
        Component::Python => install_python(paths, cancel, progress),
        Component::Compiler => install_github_folder(paths, "mstorsjo/llvm-mingw", &llvm_mingw_asset, &component.folder(paths), cancel, progress),
        Component::CMake => install_github_folder(paths, "Kitware/CMake", &cmake_asset, &component.folder(paths), cancel, progress),
        Component::Server(ServerKind::Clangd) => install_github_folder(paths, "clangd/clangd", &clangd_asset, &component.folder(paths), cancel, progress),
        Component::Server(ServerKind::RustAnalyzer) => install_rust_analyzer(paths, cancel, progress, log),
        Component::Server(ServerKind::Gopls) => install_gopls(paths, cancel, log),
        Component::Server(ServerKind::TypeScript) => install_typescript_server(paths, cancel, log),
        Component::Server(ServerKind::Pyright) => install_npm_server(paths, ServerKind::Pyright, &["pyright"], &pyright_script(paths), cancel, log),
        Component::Server(ServerKind::Json) => install_npm_server(paths, ServerKind::Json, &["vscode-langservers-extracted"], &json_server_script(paths), cancel, log),
        Component::Server(ServerKind::Html) => install_npm_server(paths, ServerKind::Html, &["vscode-langservers-extracted"], &extracted_server_script(paths, "vscode-html-language-server"), cancel, log),
        Component::Server(ServerKind::Css) => install_npm_server(paths, ServerKind::Css, &["vscode-langservers-extracted"], &extracted_server_script(paths, "vscode-css-language-server"), cancel, log),
        Component::Server(ServerKind::CSharp) => sdk::install_language_server(paths, cancel, progress),
        Component::Server(ServerKind::Plugin(_)) => Err("A plugin's language server is installed by the user.".into()),
        Component::Server(ServerKind::FSharp) => {
            let env = sdk::DotnetEnv::new(paths.clone());
            let sink = move |line: &str, _: bool| log(line.to_string());
            let _ = progress;
            // A Fn + Send + Sync sink for the tool installer, forwarding to `log`.
            let lines: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
            let collected = lines.clone();
            let result = super::dotnettool::FSAUTOCOMPLETE.install(&env, None, cancel, move |line, _| collected.lock().unwrap_or_else(|p| p.into_inner()).push(line.to_string()));
            for line in lines.lock().unwrap_or_else(|p| p.into_inner()).iter() {
                sink(line, false);
            }
            result.map(|_| super::dotnettool::FSAUTOCOMPLETE.version(paths).unwrap_or_default())
        }
    }
}

/// Removes a component installed by NextIDE.
pub fn uninstall(paths: &WorkspacePaths, component: Component) -> Res<()> {
    let folder = component.folder(paths);
    if !folder.starts_with(&paths.root) {
        return Err("Only components installed in the workspace folder can be removed.".into());
    }
    if folder.exists() {
        std::fs::remove_dir_all(&folder).map_err(|e| format!("Could not remove {}: {e}. Is it still running?", folder.display()))?;
    }
    Ok(())
}

fn streamed(spec: &ProcessSpec, cancel: &CancelToken, log: &(dyn Fn(String) + Send + Sync)) -> Res<()> {
    log(spec.display());
    let (sender, receiver) = crossbeam_channel::unbounded::<String>();
    let code = std::thread::scope(|scope| {
        let pump = scope.spawn(|| {
            for line in receiver.iter() {
                log(line);
            }
        });
        let code = process::run(spec, cancel, move |line, _| {
            let _ = sender.send(line.to_string());
        });
        let _ = pump.join();
        code
    })?;
    match code {
        Some(0) => Ok(()),
        None => Err("Cancelled.".into()),
        Some(code) => Err(format!("{} exited with code {code}.", spec.display())),
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
}

#[cfg(not(unix))]
fn make_executable(_: &Path) {}

/// Unpacks an archive whose content sits in one top-level folder, and moves that folder
/// to `target` (replacing a previous version).
fn unpack_single_folder(archive: &Path, target: &Path, is_zip: bool, cancel: &CancelToken) -> Res<()> {
    let staging = target.with_extension("new");
    let _ = std::fs::remove_dir_all(&staging);
    let result = (|| {
        sdk::extract(archive, &staging, is_zip, cancel)?;
        let entries: Vec<PathBuf> = std::fs::read_dir(&staging).map_err(err)?.flatten().map(|e| e.path()).collect();
        let source = match entries.as_slice() {
            [single] if single.is_dir() => single.clone(),
            _ => staging.clone(),
        };
        if target.exists() {
            std::fs::remove_dir_all(target).map_err(|e| format!("Could not replace {}: {e}. Is it still running?", target.display()))?;
        }
        std::fs::rename(&source, target).map_err(err)?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// Zip archives carry no Unix permissions: mark the binaries of a `bin` folder executable.
fn fix_permissions(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                make_executable(&entry.path());
            }
        }
    }
}

fn download_verified(url: &str, file_name: &str, expected_sha256: Option<&str>, paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<PathBuf> {
    let partial = paths.downloads.join(format!("{file_name}.partial"));
    let (_, sha256) = sdk::download_file(url, &partial, cancel, progress).inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })?;
    if let Some(expected) = expected_sha256 {
        progress(InstallProgress::Verifying);
        if !sha256.eq_ignore_ascii_case(expected.trim()) {
            let _ = std::fs::remove_file(&partial);
            return Err(format!("Checksum mismatch for {file_name}. The download was discarded."));
        }
    }
    Ok(partial)
}

// Node.js ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct NodeRelease {
    pub version: String,
    pub file_name: String,
}

/// Picks the newest LTS release from `https://nodejs.org/dist/index.json`.
pub fn pick_node_release(index: &serde_json::Value, os: &str, arch: &str) -> Option<NodeRelease> {
    let (platform, extension) = match os {
        "windows" => (format!("win-{}", if arch == "arm64" { "arm64" } else { "x64" }), "zip"),
        "darwin" => (format!("darwin-{}", if arch == "arm64" { "arm64" } else { "x64" }), "tar.gz"),
        _ => (format!("linux-{}", if arch == "arm64" { "arm64" } else { "x64" }), "tar.gz"),
    };
    let file_key = if os == "windows" { format!("{platform}-zip") } else { platform.clone() };
    index.as_array()?.iter().find_map(|release| {
        let lts = release.get("lts").map(|l| !matches!(l, serde_json::Value::Bool(false) | serde_json::Value::Null)).unwrap_or(false);
        let files = release.get("files")?.as_array()?;
        if !lts || !files.iter().any(|f| f.as_str() == Some(file_key.as_str())) {
            return None;
        }
        let version = release.get("version")?.as_str()?.to_string();
        Some(NodeRelease { file_name: format!("node-{version}-{platform}.{extension}"), version })
    })
}

fn sha256_from_sums(sums: &str, file_name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        (parts.next()?.trim_start_matches('*') == file_name).then(|| hash.to_string())
    })
}

fn install_node(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<String> {
    let mirror = std::env::var("NEXTIDE_NODE_MIRROR").unwrap_or_else(|_| "https://nodejs.org/dist".into());
    let (os, arch) = os_arch();
    let index = sdk::http_get_json(&format!("{mirror}/index.json"))?;
    let release = pick_node_release(&index, os, arch).ok_or("No Node.js LTS build is published for this platform.")?;
    let sums = sdk::http_get_text(&format!("{mirror}/{}/SHASUMS256.txt", release.version)).ok();
    let expected = sums.as_deref().and_then(|s| sha256_from_sums(s, &release.file_name));
    let archive = download_verified(&format!("{mirror}/{}/{}", release.version, release.file_name), &release.file_name, expected.as_deref(), paths, cancel, progress)?;
    progress(InstallProgress::Extracting);
    let result = unpack_single_folder(&archive, &node_root(paths), release.file_name.ends_with(".zip"), cancel);
    let _ = std::fs::remove_file(&archive);
    result.map(|_| release.version.trim_start_matches('v').to_string())
}

// Go --------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct GoRelease {
    pub version: String,
    pub file_name: String,
    pub sha256: String,
}

/// Picks the newest stable archive from `https://go.dev/dl/?mode=json`.
pub fn pick_go_release(releases: &serde_json::Value, os: &str, arch: &str) -> Option<GoRelease> {
    releases.as_array()?.iter().filter(|r| r.get("stable").and_then(|s| s.as_bool()).unwrap_or(false)).find_map(|release| {
        release.get("files")?.as_array()?.iter().find_map(|file| {
            let text = |key: &str| file.get(key).and_then(|v| v.as_str()).unwrap_or("");
            (text("os") == os && text("arch") == arch && text("kind") == "archive").then(|| GoRelease {
                version: text("version").trim_start_matches("go").to_string(),
                file_name: text("filename").to_string(),
                sha256: text("sha256").to_string(),
            })
        })
    })
}

fn install_go(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<String> {
    let mirror = std::env::var("NEXTIDE_GO_MIRROR").unwrap_or_else(|_| "https://go.dev/dl".into());
    let (os, arch) = os_arch();
    let releases = sdk::http_get_json(&format!("{mirror}/?mode=json"))?;
    let release = pick_go_release(&releases, os, arch).ok_or("No Go build is published for this platform.")?;
    let expected = (!release.sha256.is_empty()).then_some(release.sha256.as_str());
    let archive = download_verified(&format!("{mirror}/{}", release.file_name), &release.file_name, expected, paths, cancel, progress)?;
    progress(InstallProgress::Extracting);
    let result = unpack_single_folder(&archive, &go_root(paths), release.file_name.ends_with(".zip"), cancel);
    let _ = std::fs::remove_file(&archive);
    result.map(|_| release.version)
}

// Rust ------------------------------------------------------------------------------

fn install_rust(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress), log: &(dyn Fn(String) + Send + Sync)) -> Res<String> {
    let mirror = std::env::var("NEXTIDE_RUSTUP_MIRROR").unwrap_or_else(|_| "https://static.rust-lang.org/rustup/dist".into());
    let name = exe("rustup-init");
    let url = format!("{mirror}/{}/{name}", rust_triple());
    let expected = sdk::http_get_text(&format!("{url}.sha256")).ok().and_then(|t| t.split_whitespace().next().map(str::to_string));
    let partial = download_verified(&url, &name, expected.as_deref(), paths, cancel, progress)?;
    let installer = paths.downloads.join(&name);
    std::fs::rename(&partial, &installer).map_err(err)?;
    make_executable(&installer);
    progress(InstallProgress::Extracting);

    let mut env = environment(paths);
    env.insert("RUSTUP_HOME".into(), rustup_home(paths).to_string_lossy().to_string());
    env.insert("CARGO_HOME".into(), cargo_home(paths).to_string_lossy().to_string());
    env.insert("RUSTUP_INIT_SKIP_PATH_CHECK".into(), "yes".into());
    let args = ["-y", "--no-modify-path", "--profile", "minimal", "--default-toolchain", "stable", "-c", "rust-analyzer", "-c", "rust-src", "-c", "clippy", "-c", "rustfmt"];
    let spec = ProcessSpec { program: installer.clone(), args: args.map(String::from).to_vec(), cwd: Some(paths.downloads.clone()), env: env.clone() };
    let result = streamed(&spec, cancel, log);
    let _ = std::fs::remove_file(&installer);
    result?;
    let rustc = cargo_home(paths).join("bin").join(exe("rustc"));
    Ok(version_of(&rustc, &["--version"], &env).unwrap_or_else(|| "stable".into()))
}

fn install_rust_analyzer(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress), log: &(dyn Fn(String) + Send + Sync)) -> Res<String> {
    let env = environment(paths);
    if let Some(rustup) = which("rustup", env.get("PATH").map(String::as_str)) {
        let spec = ProcessSpec { program: rustup, args: ["component", "add", "rust-analyzer"].map(String::from).to_vec(), cwd: None, env: env.clone() };
        if streamed(&spec, cancel, log).is_ok() {
            return Ok("rustup component".into());
        }
        log("rustup could not add the component; downloading the standalone build instead.".into());
    }
    let triple = rust_triple();
    let (name, zipped) = if cfg!(windows) { (format!("rust-analyzer-{triple}.zip"), true) } else { (format!("rust-analyzer-{triple}.gz"), false) };
    let (url, digest) = github_latest_asset("rust-lang/rust-analyzer", &|asset: &str| asset == name)?;
    let archive = download_verified(&url, &name, digest.as_deref(), paths, cancel, progress)?;
    progress(InstallProgress::Extracting);
    let folder = Component::Server(ServerKind::RustAnalyzer).folder(paths);
    let result = (|| {
        std::fs::create_dir_all(&folder).map_err(err)?;
        let target = folder.join(exe("rust-analyzer"));
        if zipped {
            sdk::extract(&archive, &folder, true, cancel)?;
        } else {
            let mut decoder = flate2::read::GzDecoder::new(std::fs::File::open(&archive).map_err(err)?);
            let mut bytes = Vec::new();
            decoder.read_to_end(&mut bytes).map_err(err)?;
            std::fs::write(&target, bytes).map_err(err)?;
        }
        make_executable(&target);
        target.is_file().then(|| "standalone".to_string()).ok_or_else(|| "The archive did not contain rust-analyzer.".to_string())
    })();
    let _ = std::fs::remove_file(&archive);
    result
}

// Go and npm based servers ----------------------------------------------------------

fn install_gopls(paths: &WorkspacePaths, cancel: &CancelToken, log: &(dyn Fn(String) + Send + Sync)) -> Res<String> {
    let mut env = environment(paths);
    let go = which("go", env.get("PATH").map(String::as_str)).ok_or("gopls is built with Go: install Go first.")?;
    let bin = go_bin_dir(paths);
    std::fs::create_dir_all(&bin).map_err(err)?;
    env.insert("GOBIN".into(), bin.to_string_lossy().to_string());
    let spec = ProcessSpec { program: go, args: ["install", "golang.org/x/tools/gopls@latest"].map(String::from).to_vec(), cwd: Some(bin.clone()), env: env.clone() };
    streamed(&spec, cancel, log)?;
    let gopls = bin.join(exe("gopls"));
    if !gopls.is_file() {
        return Err("go install finished but gopls was not produced.".into());
    }
    Ok(version_of(&gopls, &["version"], &env).unwrap_or_else(|| "latest".into()))
}

fn install_typescript_server(paths: &WorkspacePaths, cancel: &CancelToken, log: &(dyn Fn(String) + Send + Sync)) -> Res<String> {
    let env = environment(paths);
    let mut npm = npm_command(&env).ok_or("The TypeScript language server is installed with npm: install Node.js first.")?;
    let prefix = Component::Server(ServerKind::TypeScript).folder(paths);
    std::fs::create_dir_all(&prefix).map_err(err)?;
    npm.args.extend(
        ["install", "--prefix", &prefix.to_string_lossy(), "--no-audit", "--no-fund", "--loglevel=error", "typescript-language-server", "typescript@5"].map(String::from),
    );
    npm.cwd = Some(prefix.clone());
    streamed(&npm, cancel, log)?;
    let script = ts_server_script(paths);
    if !script.is_file() {
        return Err("npm finished but typescript-language-server was not installed.".into());
    }
    if !ts_server_lib(paths).is_file() {
        return Err("npm finished but TypeScript (tsserver.js) was not installed.".into());
    }
    let status = detect(paths, Toolchain::Node);
    Ok(status.server.version.unwrap_or_else(|| "latest".into()))
}

/// Installs a language server with npm into its folder of the workspace.
fn install_npm_server(paths: &WorkspacePaths, kind: ServerKind, packages: &[&str], script: &Path, cancel: &CancelToken, log: &(dyn Fn(String) + Send + Sync)) -> Res<String> {
    let env = environment(paths);
    let mut npm = npm_command(&env).ok_or_else(|| format!("The {} is installed with npm: install Node.js first (Settings > SDKs > JavaScript).", kind.label()))?;
    let prefix = Component::Server(kind).folder(paths);
    std::fs::create_dir_all(&prefix).map_err(err)?;
    // npm wants a package.json in the prefix it installs into.
    if !prefix.join("package.json").is_file() {
        std::fs::write(prefix.join("package.json"), "{ \"private\": true }\n").map_err(err)?;
    }
    npm.args.extend(["install", "--prefix", &prefix.to_string_lossy(), "--no-audit", "--no-fund", "--loglevel=error"].map(String::from));
    npm.args.extend(packages.iter().map(|p| p.to_string()));
    npm.cwd = Some(prefix.clone());
    streamed(&npm, cancel, log)?;
    if !script.is_file() {
        return Err(format!("npm finished but the {} was not installed.", kind.label()));
    }
    let status = detect(paths, kind.toolchain().unwrap_or(Toolchain::Node));
    Ok(status.server_tool(kind).and_then(|t| t.version.clone()).unwrap_or_else(|| "latest".into()))
}

/// Settings the server asks for (`workspace/configuration`) or is told about
/// (`workspace/didChangeConfiguration`), by section.
pub fn server_settings(kind: ServerKind, root: &Path, python: Option<&Path>) -> Value {
    match kind {
        ServerKind::Pyright => {
            let interpreter = find_virtualenv(root).or_else(|| python.map(Path::to_path_buf));
            let mut python = serde_json::json!({ "analysis": { "autoSearchPaths": true, "useLibraryCodeForTypes": true, "diagnosticMode": "openFilesOnly", "typeCheckingMode": "standard" } });
            if let Some(interpreter) = interpreter {
                python["pythonPath"] = Value::String(interpreter.to_string_lossy().to_string());
            }
            serde_json::json!({ "python": python })
        }
        ServerKind::Html => serde_json::json!({
            "html": { "format": { "enable": true, "wrapLineLength": 120 }, "suggest": { "html5": true }, "validate": { "scripts": true, "styles": true }, "hover": { "documentation": true, "references": true }, "autoClosingTags": true },
            "css": { "validate": true },
            "javascript": { "validate": { "enable": true } },
        }),
        ServerKind::Css => {
            let lint = serde_json::json!({ "validate": true, "completion": { "triggerPropertyValueCompletion": true, "completePropertyWithSemicolon": true }, "hover": { "documentation": true, "references": true } });
            serde_json::json!({ "css": lint.clone(), "scss": lint.clone(), "less": lint })
        }
        ServerKind::Json => {
            let schemas: Vec<Value> = JSON_SCHEMAS.iter().map(|(files, url)| serde_json::json!({ "fileMatch": files, "url": url })).collect();
            serde_json::json!({ "json": { "validate": { "enable": true }, "format": { "enable": true }, "schemas": schemas }, "http": { "proxyStrictSSL": true } })
        }
        _ => Value::Null,
    }
}

/// Schemas of well-known JSON files, from schemastore.org (files with a `$schema` property
/// use theirs).
const JSON_SCHEMAS: &[(&[&str], &str)] = &[
    (&["package.json"], "https://json.schemastore.org/package.json"),
    (&["tsconfig.json", "tsconfig.*.json", "jsconfig.json"], "https://json.schemastore.org/tsconfig.json"),
    (&["appsettings.json", "appsettings.*.json"], "https://json.schemastore.org/appsettings.json"),
    (&["launchSettings.json"], "https://json.schemastore.org/launchsettings.json"),
    (&["global.json"], "https://json.schemastore.org/global.json"),
    (&[".eslintrc", ".eslintrc.json"], "https://json.schemastore.org/eslintrc.json"),
    (&[".prettierrc", ".prettierrc.json"], "https://json.schemastore.org/prettierrc.json"),
    (&[".babelrc", "babel.config.json"], "https://json.schemastore.org/babelrc.json"),
    (&["composer.json"], "https://getcomposer.org/schema.json"),
    (&["*.code-workspace"], "https://json.schemastore.org/code-workspace.json"),
    (&["renovate.json"], "https://docs.renovatebot.com/renovate-schema.json"),
    (&[".vscode/settings.json"], "https://json.schemastore.org/vscode-settings.json"),
    (&["dotnet-tools.json"], "https://json.schemastore.org/dotnet-tools.json"),
    (&["nuget.json", "project.json"], "https://json.schemastore.org/project.json"),
    (&["vercel.json"], "https://openapi.vercel.sh/vercel.json"),
    (&["turbo.json"], "https://turbo.build/schema.json"),
    (&["deno.json", "deno.jsonc"], "https://raw.githubusercontent.com/denoland/deno/main/cli/schemas/config-file.v1.json"),
    (&[".swcrc"], "https://json.schemastore.org/swcrc.json"),
    (&["lerna.json"], "https://json.schemastore.org/lerna.json"),
    (&["nest-cli.json"], "https://json.schemastore.org/nest-cli.json"),
    (&["angular.json"], "https://raw.githubusercontent.com/angular/angular-cli/main/packages/angular/cli/lib/config/workspace-schema.json"),
];

/// The interpreter of a virtual environment of the project (`.venv`, `venv`, `env`).
pub fn find_virtualenv(root: &Path) -> Option<PathBuf> {
    for name in [".venv", "venv", "env", ".env"] {
        let dir = root.join(name);
        let python = if cfg!(windows) { dir.join("Scripts").join("python.exe") } else { dir.join("bin").join("python") };
        if dir.join("pyvenv.cfg").is_file() && python.is_file() {
            return Some(python);
        }
    }
    None
}

// Python ----------------------------------------------------------------------------

/// The python-build-standalone target of this machine.
fn python_triple() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "aarch64") => "aarch64-pc-windows-msvc",
        ("windows", _) => "x86_64-pc-windows-msvc",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", _) => "x86_64-apple-darwin",
        (_, "aarch64") => "aarch64-unknown-linux-gnu",
        _ => "x86_64-unknown-linux-gnu",
    }
}

/// `cpython-3.13.1+20241206-x86_64-pc-windows-msvc-install_only_stripped.tar.gz` → (3, 13, 1).
pub fn python_asset_version(name: &str, triple: &str) -> Option<(u32, u32, u32)> {
    let rest = name.strip_prefix("cpython-")?;
    let (version, tail) = rest.split_once('+')?;
    if !tail.ends_with(&format!("-{triple}-install_only_stripped.tar.gz")) {
        return None;
    }
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Picks the build to install: the latest 3.13 (well supported by packages), else the newest.
pub fn pick_python_asset<'a>(names: impl Iterator<Item = &'a str>, triple: &str) -> Option<(&'a str, (u32, u32, u32))> {
    let all: Vec<(&str, (u32, u32, u32))> = names.filter_map(|n| python_asset_version(n, triple).map(|v| (n, v))).collect();
    all.iter().filter(|(_, v)| v.0 == 3 && v.1 == 13).max_by_key(|(_, v)| *v).or_else(|| all.iter().max_by_key(|(_, v)| *v)).copied()
}

fn install_python(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<String> {
    let api = std::env::var("NEXTIDE_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into());
    let repository = "astral-sh/python-build-standalone";
    let release = sdk::http_get_json(&format!("{api}/repos/{repository}/releases/latest"))?;
    let triple = python_triple();
    let mut assets: Vec<Value> = release.get("assets").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    // The release has hundreds of assets: list them page by page when the release is cut short.
    if pick_python_asset(assets.iter().filter_map(|a| a.get("name")?.as_str()), triple).is_none() {
        let id = release.get("id").and_then(|i| i.as_u64()).ok_or("The Python release could not be read.")?;
        for page in 1..=40 {
            if cancel.is_cancelled() {
                return Err("Cancelled".into());
            }
            let batch = sdk::http_get_json(&format!("{api}/repos/{repository}/releases/{id}/assets?per_page=100&page={page}"))?;
            let batch = batch.as_array().cloned().unwrap_or_default();
            let last = batch.len() < 100;
            assets.extend(batch);
            if last {
                break;
            }
        }
    }
    let (name, version) = pick_python_asset(assets.iter().filter_map(|a| a.get("name")?.as_str()), triple).ok_or("No Python build is published for this platform.")?;
    let asset = assets.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(name)).ok_or("No Python build is published for this platform.")?;
    let url = asset.get("browser_download_url").and_then(|u| u.as_str()).ok_or("The Python download address is missing.")?.to_string();
    let digest = asset.get("digest").and_then(|d| d.as_str()).and_then(|d| d.strip_prefix("sha256:")).map(str::to_string);
    let file_name = name.to_string();
    let archive = download_verified(&url, &file_name, digest.as_deref(), paths, cancel, progress)?;
    progress(InstallProgress::Extracting);
    let target = python_root(paths);
    let result = unpack_single_folder(&archive, &target, false, cancel);
    let _ = std::fs::remove_file(&archive);
    result?;
    fix_permissions(&target.join("bin"));
    Ok(format!("{}.{}.{}", version.0, version.1, version.2))
}

// GitHub releases -------------------------------------------------------------------

// ------------------------------------------------------------------- grpcurl

/// grpcurl, which sends the gRPC requests of .http files (downloaded into workspace/tools).
pub fn grpcurl_executable(paths: &WorkspacePaths) -> Option<PathBuf> {
    let file = paths.tools.join("grpcurl").join(if cfg!(windows) { "grpcurl.exe" } else { "grpcurl" });
    file.is_file().then_some(file)
}

/// `grpcurl_1.9.3_linux_x86_64.tar.gz`, `…_windows_x86_64.zip`, `…_osx_arm64.tar.gz`.
fn grpcurl_asset(name: &str) -> bool {
    let os = if cfg!(windows) { "windows" } else if cfg!(target_os = "macos") { "osx" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
    name.starts_with("grpcurl_") && name.contains(&format!("_{os}_{arch}.")) && (name.ends_with(".tar.gz") || name.ends_with(".zip"))
}

pub fn install_grpcurl(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<String> {
    let target = paths.tools.join("grpcurl");
    let version = install_github_folder(paths, "fullstorydev/grpcurl", &grpcurl_asset, &target, cancel, progress)?;
    let program = grpcurl_executable(paths).ok_or("grpcurl was downloaded, but its program is not in the archive.")?;
    make_executable(&program);
    Ok(version)
}

/// The download URL (and SHA-256, when GitHub publishes it) of an asset of the latest release.
fn github_latest_asset(repository: &str, matches: &dyn Fn(&str) -> bool) -> Res<(String, Option<String>)> {
    let api = std::env::var("NEXTIDE_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into());
    let release = sdk::http_get_json(&format!("{api}/repos/{repository}/releases/latest"))?;
    release
        .get("assets")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .find_map(|asset| {
            let name = asset.get("name")?.as_str()?;
            if !matches(name) {
                return None;
            }
            let url = asset.get("browser_download_url")?.as_str()?.to_string();
            let digest = asset.get("digest").and_then(|d| d.as_str()).and_then(|d| d.strip_prefix("sha256:")).map(str::to_string);
            Some((url, digest))
        })
        .ok_or_else(|| format!("The latest {repository} release has no build for this platform."))
}

fn install_github_folder(
    paths: &WorkspacePaths,
    repository: &str,
    matches: &dyn Fn(&str) -> bool,
    target: &Path,
    cancel: &CancelToken,
    progress: &dyn Fn(InstallProgress),
) -> Res<String> {
    let (url, digest) = github_latest_asset(repository, matches)?;
    let file_name = url.rsplit('/').next().unwrap_or("download").to_string();
    let archive = download_verified(&url, &file_name, digest.as_deref(), paths, cancel, progress)?;
    progress(InstallProgress::Extracting);
    let result = unpack_single_folder(&archive, target, file_name.ends_with(".zip"), cancel);
    let _ = std::fs::remove_file(&archive);
    result?;
    fix_permissions(&target.join("bin"));
    Ok(parse_version(&file_name.replace(['-', '_'], " ")).unwrap_or_else(|| "latest".into()))
}

pub fn clangd_asset(name: &str) -> bool {
    let platform = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "mac",
        _ => "linux",
    };
    name.starts_with(&format!("clangd-{platform}-")) && name.ends_with(".zip")
}

pub fn cmake_asset(name: &str) -> bool {
    let suffix = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "aarch64") => "-windows-arm64.zip",
        ("windows", _) => "-windows-x86_64.zip",
        ("macos", _) => "-macos-universal.tar.gz",
        (_, "aarch64") => "-linux-aarch64.tar.gz",
        _ => "-linux-x86_64.tar.gz",
    };
    name.starts_with("cmake-") && name.ends_with(suffix) && !name.contains("-rc")
}

pub fn llvm_mingw_asset(name: &str) -> bool {
    let arch = if std::env::consts::ARCH == "aarch64" { "aarch64" } else { "x86_64" };
    name.starts_with("llvm-mingw-") && name.ends_with(&format!("-ucrt-{arch}.zip"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn versions_are_read_from_tool_output() {
        assert_eq!(parse_version("rustc 1.83.0 (90b35a623 2024-11-26)").as_deref(), Some("1.83.0"));
        assert_eq!(parse_version("go version go1.23.4 linux/amd64").as_deref(), Some("1.23.4"));
        assert_eq!(parse_version("v22.11.0\n").as_deref(), Some("22.11.0"));
        assert_eq!(parse_version("\nclangd version 19.1.2\nFeatures: linux").as_deref(), Some("19.1.2"));
        assert_eq!(parse_version("golang.org/x/tools/gopls v0.17.1").as_deref(), Some("0.17.1"));
        assert_eq!(parse_version("").as_deref(), None);
    }

    #[test]
    fn executables_are_found_on_a_path_and_managed_dirs_come_first() {
        let dir = TempDir::new();
        let bin = dir.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let name = if cfg!(windows) { "tool.exe" } else { "tool" };
        std::fs::write(bin.join(name), "").unwrap();
        let path = std::env::join_paths([dir.0.join("missing"), bin.clone()]).unwrap();
        assert_eq!(which("tool", path.to_str()), Some(bin.join(name)));
        assert_eq!(which("other", path.to_str()), None);

        let paths = WorkspacePaths::new(&dir.0);
        std::fs::create_dir_all(go_root(&paths).join("bin")).unwrap();
        let env = environment(&paths);
        let first = std::env::split_paths(env.get("PATH").unwrap()).next().unwrap();
        assert_eq!(first, go_root(&paths).join("bin"));
        assert!(!env.contains_key("RUSTUP_HOME"), "no managed Rust yet");
    }

    #[test]
    fn node_and_go_releases_are_picked_for_the_platform() {
        let index = serde_json::json!([
            { "version": "v25.0.0", "lts": false, "files": ["linux-x64", "win-x64-zip"] },
            { "version": "v24.11.1", "lts": "Krypton", "files": ["linux-x64", "linux-arm64", "win-x64-zip", "darwin-arm64"] },
            { "version": "v22.20.0", "lts": "Jod", "files": ["linux-x64", "win-x64-zip"] }
        ]);
        assert_eq!(pick_node_release(&index, "linux", "amd64"), Some(NodeRelease { version: "v24.11.1".into(), file_name: "node-v24.11.1-linux-x64.tar.gz".into() }));
        assert_eq!(pick_node_release(&index, "windows", "amd64").unwrap().file_name, "node-v24.11.1-win-x64.zip");
        assert_eq!(pick_node_release(&index, "darwin", "arm64").unwrap().file_name, "node-v24.11.1-darwin-arm64.tar.gz");
        let sums = "abc123  node-v24.11.1-linux-x64.tar.gz\ndef456  node-v24.11.1-win-x64.zip\n";
        assert_eq!(sha256_from_sums(sums, "node-v24.11.1-win-x64.zip").as_deref(), Some("def456"));

        let go = serde_json::json!([
            { "version": "go1.26rc1", "stable": false, "files": [{ "filename": "go1.26rc1.linux-amd64.tar.gz", "os": "linux", "arch": "amd64", "kind": "archive", "version": "go1.26rc1", "sha256": "x" }] },
            { "version": "go1.25.4", "stable": true, "files": [
                { "filename": "go1.25.4.src.tar.gz", "os": "", "arch": "", "kind": "source", "version": "go1.25.4", "sha256": "s" },
                { "filename": "go1.25.4.windows-amd64.msi", "os": "windows", "arch": "amd64", "kind": "installer", "version": "go1.25.4", "sha256": "m" },
                { "filename": "go1.25.4.windows-amd64.zip", "os": "windows", "arch": "amd64", "kind": "archive", "version": "go1.25.4", "sha256": "w" },
                { "filename": "go1.25.4.linux-amd64.tar.gz", "os": "linux", "arch": "amd64", "kind": "archive", "version": "go1.25.4", "sha256": "l" }
            ] }
        ]);
        assert_eq!(pick_go_release(&go, "windows", "amd64"), Some(GoRelease { version: "1.25.4".into(), file_name: "go1.25.4.windows-amd64.zip".into(), sha256: "w".into() }));
        assert_eq!(pick_go_release(&go, "linux", "amd64").unwrap().sha256, "l");
        assert_eq!(pick_go_release(&go, "linux", "arm64"), None);
    }

    #[test]
    fn release_assets_are_matched() {
        if cfg!(target_os = "linux") && std::env::consts::ARCH == "x86_64" {
            assert!(clangd_asset("clangd-linux-19.1.2.zip"));
            assert!(!clangd_asset("clangd-windows-19.1.2.zip"));
            assert!(!clangd_asset("clangd_indexing_tools-linux-19.1.2.zip"));
            assert!(cmake_asset("cmake-4.2.0-linux-x86_64.tar.gz"));
            assert!(!cmake_asset("cmake-4.2.0-rc1-linux-x86_64.tar.gz"));
            assert!(!cmake_asset("cmake-4.2.0-linux-x86_64.sh"));
        }
        assert!(llvm_mingw_asset(&format!("llvm-mingw-20251118-ucrt-{}.zip", if std::env::consts::ARCH == "aarch64" { "aarch64" } else { "x86_64" })));
        assert!(!llvm_mingw_asset("llvm-mingw-20251118-msvcrt-x86_64.zip"));
    }

    #[test]
    fn language_ids_and_server_kinds_follow_the_file_type() {
        assert_eq!(language_id(Path::new("main.rs")), "rust");
        assert_eq!(language_id(Path::new("App.jsx")), "javascriptreact");
        assert_eq!(language_id(Path::new("view.tsx")), "typescriptreact");
        assert_eq!(language_id(Path::new("lib.hpp")), "cpp");
        assert_eq!(language_id(Path::new("Program.cs")), "csharp");
        assert_eq!(ServerKind::for_language(Language::Tsx), Some(ServerKind::TypeScript));
        assert_eq!(ServerKind::for_language(Language::C), Some(ServerKind::Clangd));
        assert_eq!(ServerKind::for_language(Language::Yaml), None);
        assert_eq!(ServerKind::for_language(Language::CSharp), Some(ServerKind::CSharp));
    }

    #[test]
    fn the_typescript_server_runs_through_node() {
        let dir = TempDir::new();
        let paths = WorkspacePaths::new(&dir.0);
        let script = ts_server_script(&paths);
        if which("node", None).is_some() {
            let command = server_command(&paths, ServerKind::TypeScript, &script).unwrap();
            assert_eq!(command.args, [script.to_string_lossy().to_string(), "--stdio".to_string()]);
        }
        let native = server_command(&paths, ServerKind::Clangd, Path::new("/usr/bin/clangd")).unwrap();
        assert_eq!(native.program, Path::new("/usr/bin/clangd"));
        // clangd may query the MinGW compilers of NextIDE and MSYS2 on Windows, nothing else.
        assert_eq!(clangd_args(&paths, false), ["--background-index", "--header-insertion=never"]);
        let windows = clangd_args(&paths, true);
        let query = windows.last().unwrap();
        assert!(query.starts_with("--query-driver=") && query.ends_with("/llvm-mingw/bin/*,C:/msys64/*/bin/*") && !query.contains('\\'), "{query}");
    }

    /// Real downloads, run on demand: `NEXTIDE_TEST_INSTALL=1 cargo test toolchain -- --ignored`.
    #[test]
    #[ignore]
    fn real_installs_work() {
        if std::env::var("NEXTIDE_TEST_INSTALL").is_err() {
            return;
        }
        let dir = TempDir::new();
        let paths = WorkspacePaths::new(&dir.0);
        let log = |line: String| eprintln!("  {line}");
        let none = |_: InstallProgress| {};
        let version = install(&paths, Component::Node, &CancelToken::new(), &none, &log).unwrap();
        eprintln!("node {version}");
        let status = detect(&paths, Toolchain::Node);
        assert!(status.tool("node").map(|t| t.managed).unwrap_or(false), "{status:?}");
        install(&paths, Component::Server(ServerKind::TypeScript), &CancelToken::new(), &none, &log).unwrap();
        assert!(detect(&paths, Toolchain::Node).server.found());
        if which("go", None).is_some() {
            install(&paths, Component::Server(ServerKind::Gopls), &CancelToken::new(), &none, &log).unwrap();
            assert!(detect(&paths, Toolchain::Go).server.managed);
        }
    }
}
