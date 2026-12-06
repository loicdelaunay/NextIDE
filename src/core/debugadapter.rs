//! Debug adapters by language: which program speaks DAP for a project, how it is started, the
//! `launch` / `attach` arguments it expects, and what to install when it is missing.
//!
//! | Project        | Adapter                                   | Transport |
//! | -------------- | ----------------------------------------- | --------- |
//! | .NET           | netcoredbg `--interpreter=vscode`         | stdio     |
//! | Python         | debugpy (`python -m debugpy.adapter`)      | stdio     |
//! | Go             | Delve (`dlv dap`)                          | TCP       |
//! | Rust, C, C++   | lldb-dap, else gdb ≥ 14 (`gdb -i dap`)     | stdio     |

use super::dap::Transport;
use super::paths::WorkspacePaths;
use super::process::{self, ProcessSpec};
use super::toolchain::{self, Toolchain};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterKind {
    NetCoreDbg,
    Debugpy,
    Delve,
    LldbDap,
    Gdb,
}

impl AdapterKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::NetCoreDbg => "netcoredbg",
            Self::Debugpy => "debugpy",
            Self::Delve => "Delve",
            Self::LldbDap => "lldb-dap",
            Self::Gdb => "gdb",
        }
    }

    /// `adapterID` of the `initialize` request.
    pub fn adapter_id(self) -> &'static str {
        match self {
            Self::NetCoreDbg => "coreclr",
            Self::Debugpy => "debugpy",
            Self::Delve => "go",
            Self::LldbDap => "lldb-dap",
            Self::Gdb => "gdb",
        }
    }

    /// The adapter of a project: netcoredbg for .NET (`None`), else by toolchain.
    pub fn for_toolchain(toolchain: Option<Toolchain>) -> Option<Self> {
        match toolchain {
            None => Some(Self::NetCoreDbg),
            Some(Toolchain::Python) => Some(Self::Debugpy),
            Some(Toolchain::Go) => Some(Self::Delve),
            Some(Toolchain::Rust | Toolchain::Cpp) => Some(Self::LldbDap),
            Some(Toolchain::Node) => None,
        }
    }
}

/// A located adapter: how to start it.
#[derive(Debug, Clone, PartialEq)]
pub struct DebugAdapter {
    pub kind: AdapterKind,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub transport: Transport,
    /// The Python interpreter debugpy runs the program with.
    pub python: Option<PathBuf>,
}

/// What to start under the debugger.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaunchSpec {
    /// The .dll, the script, the Go package folder or the native executable.
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// Django's manage.py: debugpy's Django support (templates).
    pub django: bool,
}

/// What a session debugs.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Launch(LaunchSpec),
    Attach { pid: u32 },
}

impl DebugAdapter {
    pub fn netcoredbg(program: PathBuf) -> Self {
        Self { kind: AdapterKind::NetCoreDbg, program, args: vec!["--interpreter=vscode".into()], transport: Transport::Stdio, python: None }
    }

    pub fn debugpy(python: PathBuf) -> Self {
        Self { kind: AdapterKind::Debugpy, program: python.clone(), args: vec!["-m".into(), "debugpy.adapter".into()], transport: Transport::Stdio, python: Some(python) }
    }

    pub fn delve(program: PathBuf) -> Self {
        // The latest Delve refuses a Go older than the last two releases; it still debugs them.
        Self { kind: AdapterKind::Delve, program, args: vec!["dap".into(), "--listen=127.0.0.1:0".into(), "--check-go-version=false".into()], transport: Transport::Tcp, python: None }
    }

    pub fn lldb_dap(program: PathBuf) -> Self {
        Self { kind: AdapterKind::LldbDap, program, args: vec![], transport: Transport::Stdio, python: None }
    }

    pub fn gdb(program: PathBuf) -> Self {
        Self { kind: AdapterKind::Gdb, program, args: vec!["-i".into(), "dap".into(), "-q".into()], transport: Transport::Stdio, python: None }
    }

    /// The `launch` request's arguments, in the adapter's dialect.
    pub fn launch_arguments(&self, spec: &LaunchSpec) -> Value {
        let program = spec.program.to_string_lossy().to_string();
        let cwd = spec.cwd.to_string_lossy().to_string();
        let env: HashMap<&str, &str> = spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        match self.kind {
            AdapterKind::NetCoreDbg => json!({
                "name": ".NET Launch", "type": "coreclr", "request": "launch", "program": program, "args": spec.args, "cwd": cwd, "env": env,
                "stopAtEntry": false, "justMyCode": true, "console": "internalConsole",
            }),
            AdapterKind::Debugpy => {
                let mut arguments = json!({
                    "name": "Python", "type": "debugpy", "request": "launch", "program": program, "args": spec.args, "cwd": cwd, "env": env,
                    "console": "internalConsole", "redirectOutput": true, "justMyCode": true, "showReturnValue": true,
                });
                if let Some(python) = &self.python {
                    arguments["python"] = json!([python.to_string_lossy()]);
                }
                if spec.django {
                    arguments["django"] = json!(true);
                }
                arguments
            }
            // The program's output comes as `output` events ("remote"); the binary Delve builds
            // goes to the temporary folder instead of the project.
            AdapterKind::Delve => json!({
                "name": "Go", "type": "go", "request": "launch", "mode": "debug", "program": program, "args": spec.args, "cwd": cwd, "env": env, "outputMode": "remote",
                "output": std::env::temp_dir().join(exe(&format!("nextide-debug-{}", std::process::id()))).to_string_lossy(),
            }),
            // lldb-dap 18 reads the environment as "NAME=value" strings.
            AdapterKind::LldbDap => json!({
                "name": "Native", "type": "lldb-dap", "request": "launch", "program": program, "args": spec.args, "cwd": cwd,
                "env": spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(), "stopOnEntry": false,
            }),
            AdapterKind::Gdb => json!({ "name": "Native", "type": "gdb", "request": "launch", "program": program, "args": spec.args, "cwd": cwd, "env": env, "stopAtBeginningOfMainSubprogram": false }),
        }
    }

    /// The `attach` request's arguments for a local process.
    pub fn attach_arguments(&self, pid: u32) -> Value {
        match self.kind {
            AdapterKind::NetCoreDbg => json!({ "name": ".NET Attach", "type": "coreclr", "request": "attach", "processId": pid, "justMyCode": true }),
            AdapterKind::Debugpy => json!({ "name": "Python Attach", "type": "debugpy", "request": "attach", "processId": pid, "justMyCode": true }),
            AdapterKind::Delve => json!({ "name": "Go Attach", "type": "go", "request": "attach", "mode": "local", "processId": pid }),
            AdapterKind::LldbDap | AdapterKind::Gdb => json!({ "name": "Native Attach", "request": "attach", "pid": pid }),
        }
    }
}

/// An adapter that is not installed: what to tell the user, and what NextIDE can run to
/// install it.
#[derive(Debug, Clone)]
pub struct Missing {
    pub kind: AdapterKind,
    pub message: String,
    pub install: Option<ProcessSpec>,
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

/// Where `go install` puts Delve: the folder of the managed Go tools (gopls lives there too).
pub fn go_tools_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("go-bin")
}

fn path_var(env: &HashMap<String, String>) -> Option<&str> {
    env.get("PATH").map(String::as_str)
}

/// The Python interpreter of a project: its virtual environment, else the managed or system
/// one.
pub fn python_for(paths: &WorkspacePaths, project_dir: &Path, env: &HashMap<String, String>) -> Option<PathBuf> {
    if let Some(venv) = toolchain::find_virtualenv(project_dir) {
        return Some(venv);
    }
    let managed = if cfg!(windows) { toolchain::python_root(paths).join("python.exe") } else { toolchain::python_root(paths).join("bin").join("python3") };
    if managed.is_file() {
        return Some(managed);
    }
    let names: &[&str] = if cfg!(windows) { &["python", "py"] } else { &["python3", "python"] };
    names.iter().find_map(|name| toolchain::which(name, path_var(env)))
}

/// `python -c "import debugpy"` succeeds (blocking).
fn has_debugpy(python: &Path, env: &HashMap<String, String>) -> bool {
    let spec = ProcessSpec { program: python.to_path_buf(), args: vec!["-c".into(), "import debugpy".into()], cwd: None, env: env.clone() };
    process::capture(&spec).map(|o| o.ok()).unwrap_or(false)
}

/// "GNU gdb (Ubuntu 15.1-1ubuntu1~24.04.1) 15.1" → 15.
pub fn gdb_major_version(output: &str) -> Option<u32> {
    let line = output.lines().next()?;
    let version = line.split_whitespace().rev().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    version.split('.').next()?.parse().ok()
}

/// lldb-dap under its usual names: `lldb-dap`, versioned (`lldb-dap-18`), the former
/// `lldb-vscode`, or in an LLVM installation folder.
pub fn find_lldb_dap(path: Option<&str>) -> Option<PathBuf> {
    for name in ["lldb-dap", "lldb-vscode"] {
        if let Some(found) = toolchain::which(name, path) {
            return Some(found);
        }
    }
    // Versioned names on PATH, newest first.
    let dirs: Vec<PathBuf> = path.map(|p| std::env::split_paths(p).collect()).unwrap_or_default();
    let mut versioned: Vec<(u32, PathBuf)> = Vec::new();
    for dir in &dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(version) = name.strip_prefix("lldb-dap-").and_then(|v| v.trim_end_matches(".exe").parse::<u32>().ok()) {
                versioned.push((version, entry.path()));
            }
        }
    }
    versioned.sort_by(|a, b| b.0.cmp(&a.0));
    if let Some((_, path)) = versioned.into_iter().next() {
        return Some(path);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\Program Files\LLVM\bin\lldb-dap.exe"));
    } else if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from("/Library/Developer/CommandLineTools/usr/bin/lldb-dap"));
        candidates.push(PathBuf::from("/Applications/Xcode.app/Contents/Developer/usr/bin/lldb-dap"));
        candidates.push(PathBuf::from("/opt/homebrew/opt/llvm/bin/lldb-dap"));
    } else if let Ok(entries) = std::fs::read_dir("/usr/lib") {
        let mut llvm: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("llvm-"))).collect();
        llvm.sort();
        candidates.extend(llvm.into_iter().rev().map(|dir| dir.join("bin").join("lldb-dap")));
    }
    candidates.into_iter().find(|c| c.is_file())
}

/// Finds the adapter for a toolchain (blocking: runs `--version` checks; call it from a
/// worker thread). `project_dir` picks the Python virtual environment.
pub fn locate(paths: &WorkspacePaths, kind: AdapterKind, project_dir: &Path) -> Result<DebugAdapter, Missing> {
    let env = toolchain::environment(paths);
    match kind {
        AdapterKind::NetCoreDbg => super::sdk::debugger_executable(paths)
            .map(DebugAdapter::netcoredbg)
            .ok_or_else(|| Missing { kind, message: "The .NET debugger (netcoredbg) is not installed: install it from Settings › SDKs & tools.".into(), install: None }),
        AdapterKind::Debugpy => {
            let Some(python) = python_for(paths, project_dir, &env) else {
                return Err(Missing { kind, message: "No Python interpreter was found: install Python from Settings › SDKs & tools.".into(), install: None });
            };
            if has_debugpy(&python, &env) {
                return Ok(DebugAdapter::debugpy(python));
            }
            // pip installs into a virtual environment or NextIDE's own Python, never into the
            // system's interpreter.
            let private = toolchain::find_virtualenv(project_dir).is_some() || python.starts_with(&paths.root);
            let install = private.then(|| ProcessSpec { program: python.clone(), args: ["-m", "pip", "install", "--disable-pip-version-check", "debugpy"].map(String::from).to_vec(), cwd: None, env: env.clone() });
            let message = if private {
                format!("debugpy is not installed for {}. Install it (pip install debugpy).", python.display())
            } else {
                format!("debugpy is not installed for {}. Create a virtual environment for the project (python -m venv .venv) and run: .venv/bin/python -m pip install debugpy", python.display())
            };
            Err(Missing { kind, message, install })
        }
        AdapterKind::Delve => {
            let mut candidates = vec![go_tools_dir(paths).join(exe("dlv"))];
            if let Some(gopath) = env.get("GOPATH").cloned().or_else(|| std::env::var("GOPATH").ok()) {
                candidates.extend(std::env::split_paths(&gopath).map(|p| p.join("bin").join(exe("dlv"))));
            }
            if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
                candidates.push(PathBuf::from(home).join("go").join("bin").join(exe("dlv")));
            }
            if let Some(found) = candidates.into_iter().find(|c| c.is_file()).or_else(|| toolchain::which("dlv", path_var(&env))) {
                return Ok(DebugAdapter::delve(found));
            }
            let install = toolchain::which("go", path_var(&env)).map(|go| {
                let mut env = env.clone();
                env.insert("GOBIN".into(), go_tools_dir(paths).to_string_lossy().to_string());
                ProcessSpec { program: go, args: ["install", "github.com/go-delve/delve/cmd/dlv@latest"].map(String::from).to_vec(), cwd: None, env }
            });
            let message = if install.is_some() { "Delve (dlv) is not installed. Install it (go install github.com/go-delve/delve/cmd/dlv@latest).".to_string() } else { "Delve (dlv) is not installed, and Go is needed to install it.".to_string() };
            Err(Missing { kind, message, install })
        }
        AdapterKind::LldbDap | AdapterKind::Gdb => {
            if kind == AdapterKind::LldbDap {
                if let Some(found) = find_lldb_dap(path_var(&env)) {
                    return Ok(DebugAdapter::lldb_dap(found));
                }
            }
            // gdb speaks DAP from version 14.
            if let Some(gdb) = toolchain::which("gdb", path_var(&env)) {
                let spec = ProcessSpec { program: gdb.clone(), args: vec!["--version".into()], cwd: None, env: env.clone() };
                let major = process::capture(&spec).ok().and_then(|o| gdb_major_version(&o.stdout));
                if major.is_some_and(|m| m >= 14) {
                    return Ok(DebugAdapter::gdb(gdb));
                }
            }
            let hint = if cfg!(windows) {
                "Install LLVM (it includes lldb-dap) from llvm.org, or a gdb 14 or newer."
            } else if cfg!(target_os = "macos") {
                "Install the Xcode command line tools (xcode-select --install), which include lldb-dap."
            } else {
                "Install lldb (for example: sudo apt install lldb), or gdb 14 or newer."
            };
            Err(Missing { kind: AdapterKind::LldbDap, message: format!("No native debugger was found (lldb-dap, or gdb ≥ 14). {hint}"), install: None })
        }
    }
}

/// The package name of a Cargo.toml (`[package] name`).
pub fn cargo_package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package {
            if let Some(value) = line.strip_prefix("name").map(str::trim_start).and_then(|r| r.strip_prefix('=')) {
                return Some(value.trim().trim_matches('"').trim_matches('\'').to_string());
            }
        }
    }
    None
}

/// The executable `cargo build` produced for a crate: `<target>/<debug|release>/<name>`,
/// looking up the folders above for a workspace's target folder.
pub fn cargo_executable(project_dir: &Path, release: bool) -> Option<PathBuf> {
    let manifest = std::fs::read_to_string(project_dir.join("Cargo.toml")).ok()?;
    let name = cargo_package_name(&manifest)?;
    let profile = if release { "release" } else { "debug" };
    let target_dirs: Vec<PathBuf> = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).into_iter().chain(project_dir.ancestors().map(|a| a.join("target"))).collect();
    target_dirs.into_iter().map(|t| t.join(profile).join(exe(&name))).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> LaunchSpec {
        LaunchSpec { program: PathBuf::from("/w/app/main.py"), args: vec!["--fast".into()], cwd: PathBuf::from("/w/app"), env: vec![("MODE".into(), "dev".into())], django: false }
    }

    #[test]
    fn launch_and_attach_arguments_follow_each_adapter() {
        let python = DebugAdapter::debugpy(PathBuf::from("/w/app/.venv/bin/python"));
        assert_eq!((python.program.to_str(), python.args.join(" ")), (Some("/w/app/.venv/bin/python"), "-m debugpy.adapter".to_string()));
        let launch = python.launch_arguments(&spec());
        assert_eq!((launch["program"].as_str(), launch["console"].as_str(), launch["env"]["MODE"].as_str()), (Some("/w/app/main.py"), Some("internalConsole"), Some("dev")));
        assert_eq!(launch["python"], json!(["/w/app/.venv/bin/python"]));
        assert_eq!(launch["args"], json!(["--fast"]));

        let dotnet = DebugAdapter::netcoredbg(PathBuf::from("/tools/netcoredbg/netcoredbg"));
        let launch = dotnet.launch_arguments(&LaunchSpec { program: PathBuf::from("/w/bin/App.dll"), ..spec() });
        assert_eq!((launch["type"].as_str(), launch["program"].as_str(), launch["stopAtEntry"].as_bool()), (Some("coreclr"), Some("/w/bin/App.dll"), Some(false)));
        assert_eq!(dotnet.attach_arguments(4242)["processId"], 4242);

        let delve = DebugAdapter::delve(PathBuf::from("/go/bin/dlv"));
        assert_eq!(delve.transport, Transport::Tcp);
        assert_eq!(delve.launch_arguments(&LaunchSpec { program: PathBuf::from("/w/hello"), ..spec() })["mode"], "debug");
        assert_eq!(delve.attach_arguments(7)["mode"], "local");

        let lldb = DebugAdapter::lldb_dap(PathBuf::from("/usr/bin/lldb-dap"));
        assert_eq!(lldb.launch_arguments(&spec())["env"], json!(["MODE=dev"]));
        assert_eq!(lldb.attach_arguments(9)["pid"], 9);
        let gdb = DebugAdapter::gdb(PathBuf::from("/usr/bin/gdb"));
        assert_eq!(gdb.args, ["-i", "dap", "-q"]);
        assert_eq!(gdb.launch_arguments(&spec())["env"]["MODE"], "dev");

        assert_eq!(AdapterKind::for_toolchain(None), Some(AdapterKind::NetCoreDbg));
        assert_eq!(AdapterKind::for_toolchain(Some(Toolchain::Rust)), Some(AdapterKind::LldbDap));
        assert_eq!(AdapterKind::for_toolchain(Some(Toolchain::Node)), None);
    }

    #[test]
    fn versions_names_and_cargo_executables_are_found() {
        assert_eq!(gdb_major_version("GNU gdb (Ubuntu 15.1-1ubuntu1~24.04.1) 15.1\nCopyright"), Some(15));
        assert_eq!(gdb_major_version("GNU gdb (GDB) 13.2"), Some(13));
        assert_eq!(gdb_major_version("nothing"), None);
        assert_eq!(cargo_package_name("[package]\nname = \"hello-world\"\nversion = \"0.1.0\"\n[dependencies]\nname = \"x\""), Some("hello-world".into()));
        assert_eq!(cargo_package_name("[workspace]\nmembers = []"), None);

        let dir = crate::core::db::tests::TempDir::new();
        let bin = dir.file("tools/lldb-dap-17", "");
        dir.file("tools/lldb-dap-19", "");
        dir.file("tools/lldb-dap-x", "");
        let path = bin.parent().unwrap().to_string_lossy().to_string();
        assert_eq!(find_lldb_dap(Some(&path)).and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string())).as_deref(), Some("lldb-dap-19"));

        dir.file("crate/Cargo.toml", "[package]\nname = \"demo\"\n");
        dir.file(&format!("crate/target/debug/{}", exe("demo")), "");
        assert_eq!(cargo_executable(&dir.0.join("crate"), false), Some(dir.0.join("crate/target/debug").join(exe("demo"))));
        assert_eq!(cargo_executable(&dir.0.join("crate"), true), None);
    }
}
