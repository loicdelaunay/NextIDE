//! Builds, tests and runs: .NET through the dotnet CLI, other projects through cargo, go,
//! npm and CMake. Compiler output is turned into structured diagnostics.

use super::paths::WorkspacePaths;
use super::i18n::{tr, trf};
use super::process::{self, CancelToken, ProcessSpec};
use super::project::Project;
use super::runconfig::Launch;
use super::sdk::DotnetEnv;
use super::toolchain::{self, Toolchain};
use super::Res;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

/// An error or warning, reported by a build or by the language server.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub file: Option<PathBuf>,
    /// 1-based; 0 when the diagnostic has no location.
    pub line: usize,
    pub column: usize,
    pub project: Option<String>,
}

/// Parses one line of MSBuild output, e.g.
/// `Program.cs(12,5): error CS1002: ; expected [/src/App/App.csproj]`.
pub fn parse_msbuild_line(line: &str) -> Option<Diagnostic> {
    static LOCATED: OnceLock<Regex> = OnceLock::new();
    static UNLOCATED: OnceLock<Regex> = OnceLock::new();
    let located = LOCATED.get_or_init(|| {
        Regex::new(r"^\s*(?P<file>(?:[A-Za-z]:)?[^:(]+?)\((?P<line>\d+)(?:,(?P<col>\d+))?(?:,\d+,\d+)?\)\s*:\s*(?P<sev>error|warning)\s+(?P<code>[A-Za-z]+\d+)\s*:\s*(?P<msg>.*?)(?:\s+\[(?P<proj>[^\]]+)\])?\s*$").unwrap()
    });
    let unlocated = UNLOCATED.get_or_init(|| {
        Regex::new(r"^\s*(?P<file>(?:[A-Za-z]:)?[^:]*?)\s*:\s*(?P<sev>error|warning)\s+(?P<code>[A-Za-z]+\d+)\s*:\s*(?P<msg>.*?)(?:\s+\[(?P<proj>[^\]]+)\])?\s*$").unwrap()
    });
    let severity = |c: &regex::Captures| if &c["sev"] == "error" { Severity::Error } else { Severity::Warning };
    let project = |c: &regex::Captures| c.name("proj").map(|m| m.as_str().to_string());

    if let Some(c) = located.captures(line) {
        return Some(Diagnostic {
            severity: severity(&c),
            code: c["code"].to_string(),
            message: c["msg"].trim().to_string(),
            file: Some(PathBuf::from(c["file"].trim())),
            line: c["line"].parse().unwrap_or(0),
            column: c.name("col").and_then(|m| m.as_str().parse().ok()).unwrap_or(1),
            project: project(&c),
        });
    }
    let c = unlocated.captures(line)?;
    let file = c["file"].trim();
    Some(Diagnostic {
        severity: severity(&c),
        code: c["code"].to_string(),
        message: c["msg"].trim().to_string(),
        file: (!matches!(file, "" | "MSBUILD" | "CSC" | "NETSDK")).then(|| PathBuf::from(file)),
        line: 0,
        column: 0,
        project: project(&c),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildAction {
    Build,
    Rebuild,
    Clean,
    Restore,
    Test,
    Publish,
    /// A NuGet package of the project (`dotnet pack`).
    Pack,
}

impl BuildAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "Build",
            Self::Rebuild => "Rebuild",
            Self::Clean => "Clean",
            Self::Restore => "Restore",
            Self::Test => "Test",
            Self::Publish => "Publish",
            Self::Pack => "Pack",
        }
    }
}

/// How a .NET build runs beyond its action: Rider's advanced build actions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildOptions {
    /// The project only, not the projects it references.
    pub no_dependencies: bool,
    /// The packages are resolved again, even when the last restore succeeded.
    pub force: bool,
    /// MSBuild's detailed log.
    pub detailed: bool,
}

impl BuildOptions {
    pub const ONLY_PROJECT: Self = Self { no_dependencies: true, force: false, detailed: false };
    pub const FORCE: Self = Self { no_dependencies: false, force: true, detailed: false };
    pub const DETAILED: Self = Self { no_dependencies: false, force: false, detailed: true };
}

pub fn build_arguments(action: BuildAction, target: &Path, configuration: &str, options: BuildOptions) -> Vec<String> {
    let mut args: Vec<String> = match action {
        BuildAction::Build => vec!["build".into()],
        BuildAction::Rebuild => vec!["build".into(), "--no-incremental".into()],
        BuildAction::Clean => vec!["clean".into()],
        BuildAction::Restore => vec!["restore".into()],
        BuildAction::Test => vec!["test".into()],
        BuildAction::Publish => vec!["publish".into()],
        BuildAction::Pack => vec!["pack".into()],
    };
    args.push(target.to_string_lossy().to_string());
    if action != BuildAction::Restore {
        args.extend(["-c".to_string(), configuration.to_string()]);
    }
    if options.no_dependencies {
        // `dotnet clean` has no such switch: MSBuild then leaves the referenced projects alone.
        args.push(if action == BuildAction::Clean { "-p:BuildProjectReferences=false" } else { "--no-dependencies" }.into());
    }
    if options.force && matches!(action, BuildAction::Restore | BuildAction::Build | BuildAction::Rebuild) {
        args.push("--force".into());
    }
    if options.detailed {
        args.push("-v:detailed".into());
    }
    // Stable, parseable output: no live terminal logger, one diagnostic per line, full paths.
    args.extend(["-nologo", "-tl:off", "-clp:NoSummary", "-p:GenerateFullPaths=true"].map(String::from));
    args
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputKind {
    Command,
    Standard,
    Error,
    Warning,
    Success,
    Info,
}

#[derive(Debug, Clone)]
pub struct BuildResult {
    pub action: BuildAction,
    pub success: bool,
    pub cancelled: bool,
    pub seconds: f32,
    pub diagnostics: Vec<Diagnostic>,
}

impl BuildResult {
    pub fn errors(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.severity == Severity::Error).count()
    }
    pub fn warnings(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.severity == Severity::Warning).count()
    }
}

/// Runs a build action to completion (blocking: call from a worker thread).
pub fn run_build(
    env: &DotnetEnv,
    action: BuildAction,
    target: &Path,
    configuration: &str,
    options: BuildOptions,
    cancel: &CancelToken,
    output: impl Fn(String, OutputKind) + Send + Sync + 'static,
) -> Res<BuildResult> {
    let started = std::time::Instant::now();
    let args = build_arguments(action, target, configuration, options);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let cwd = if target.is_dir() { Some(target) } else { target.parent() };
    let spec = env.dotnet(&arg_refs, cwd)?;
    let output = Arc::new(output);
    output(spec.display(), OutputKind::Command);

    let diagnostics: Arc<Mutex<Vec<Diagnostic>>> = Default::default();
    let sink = diagnostics.clone();
    let line_output = output.clone();
    let code = process::run(&spec, cancel, move |line, _| match parse_msbuild_line(line) {
        Some(diagnostic) => {
            let kind = if diagnostic.severity == Severity::Error { OutputKind::Error } else { OutputKind::Warning };
            // MSBuild repeats a diagnostic once per project that references the faulty one.
            let mut list = sink.lock().unwrap_or_else(|p| p.into_inner());
            if !list.contains(&diagnostic) {
                list.push(diagnostic);
            }
            line_output(line.to_string(), kind);
        }
        None => line_output(line.to_string(), OutputKind::Standard),
    })?;

    let diagnostics = std::mem::take(&mut *diagnostics.lock().unwrap_or_else(|p| p.into_inner()));
    let result = BuildResult { action, success: code == Some(0), cancelled: code.is_none(), seconds: started.elapsed().as_secs_f32(), diagnostics };
    let label = action.label();
    match code {
        None => output(format!("{label} cancelled."), OutputKind::Info),
        Some(0) => output(format!("{label} succeeded in {:.1}s — {} warning(s)", result.seconds, result.warnings()), OutputKind::Success),
        Some(_) => output(format!("{label} failed in {:.1}s — {} error(s), {} warning(s)", result.seconds, result.errors(), result.warnings()), OutputKind::Error),
    }
    Ok(result)
}

/// The `dotnet run` arguments of a run configuration.
pub fn run_arguments(project: &Project, configuration: &str, launch: &Launch) -> Vec<String> {
    let mut args: Vec<String> = vec!["run".into(), "--project".into(), project.path.to_string_lossy().to_string(), "-c".into(), configuration.into()];
    if let Some(framework) = launch.framework.clone().or_else(|| project.default_run_framework()) {
        args.extend(["-f".into(), framework]);
    }
    match &launch.launch_profile {
        Some(profile) => args.extend(["--launch-profile".into(), profile.clone()]),
        None => args.push("--no-launch-profile".into()),
    }
    if !launch.build {
        args.push("--no-build".into());
    }
    if !launch.arguments.is_empty() {
        args.push("--".into());
        args.extend(launch.arguments.iter().cloned());
    }
    args
}

/// Starts a project with `dotnet run` as its run configuration says, and streams its console
/// until it exits or is stopped.
pub fn run_project(
    env: &DotnetEnv,
    project: &Project,
    configuration: &str,
    launch: &Launch,
    cancel: &CancelToken,
    output: impl Fn(String, OutputKind) + Send + Sync + 'static,
) -> Res<Option<i32>> {
    let args = run_arguments(project, configuration, launch);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut spec = env.dotnet(&arg_refs, Some(&launch.working_directory))?;
    spec.env.insert("DOTNET_ENVIRONMENT".into(), "Development".into());
    spec.env.insert("ASPNETCORE_ENVIRONMENT".into(), "Development".into());
    spec.env.extend(launch.environment.iter().cloned());
    let output = Arc::new(output);
    output(spec.display(), OutputKind::Command);
    let line_output = output.clone();
    let code = process::run(&spec, cancel, move |line, is_error| {
        line_output(line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard })
    })?;
    match code {
        None => output("Process stopped.".into(), OutputKind::Info),
        Some(0) => output("Process finished with exit code 0.".into(), OutputKind::Success),
        Some(code) => output(format!("Process finished with exit code {code}."), OutputKind::Error),
    }
    Ok(code)
}

/// Builds a packaged Windows app (MAUI or WinUI 3, MSIX), registers its layout with Windows,
/// starts it by its application id and follows its process until it exits or is stopped:
/// started from its .exe, such an app stops at once (0xC000027B). `started` receives the
/// process id (the debugger attaches to it).
#[allow(clippy::too_many_arguments)]
pub fn run_packaged_windows(
    env: &DotnetEnv,
    project: &Project,
    configuration: &str,
    framework: &str,
    build: bool,
    cancel: &CancelToken,
    output: impl Fn(String, OutputKind) + Send + Sync + 'static,
    started: impl FnOnce(u32),
) -> Res<Option<i32>> {
    use super::winapp;
    let output = Arc::new(output);
    if build {
        let path = project.path.to_string_lossy().to_string();
        let args = ["build", path.as_str(), "-c", configuration, "-f", framework, "-nologo", "-tl:off", "-clp:NoSummary", "-p:GenerateFullPaths=true"];
        let spec = env.dotnet(&args, Some(project.dir()))?;
        output(spec.display(), OutputKind::Command);
        let line_output = output.clone();
        let code = process::run(&spec, cancel, move |line, _| {
            let kind = match parse_msbuild_line(line) {
                Some(d) if d.severity == Severity::Error => OutputKind::Error,
                Some(_) => OutputKind::Warning,
                None => OutputKind::Standard,
            };
            line_output(line.to_string(), kind)
        })?;
        match code {
            None => {
                output("Build cancelled.".into(), OutputKind::Info);
                return Ok(None);
            }
            Some(0) => {}
            Some(code) => return Err(trf("Build failed (exit code {0}): the app was not started.", &[&code.to_string()])),
        }
    }
    let manifest = winapp::find_manifest(project.dir(), configuration, framework)
        .ok_or_else(|| trf("No AppxManifest.xml under bin\\{0}\\{1}: the build did not produce the app's package layout.", &[configuration, framework]))?;
    let identity = std::fs::read_to_string(&manifest).ok().as_deref().and_then(winapp::manifest_identity).ok_or_else(|| trf("Could not read the package identity in {0}.", &[&manifest.to_string_lossy()]))?;
    output(trf("Registering the package {0} (MSIX layout of {1}) and starting the app…", &[&identity.name, &manifest.parent().unwrap_or(&manifest).to_string_lossy()]), OutputKind::Info);
    let spec = ProcessSpec { program: PathBuf::from("powershell"), args: winapp::powershell_args(&winapp::launch_script(&manifest, &identity)), cwd: Some(project.dir().to_path_buf()), env: Default::default() };
    let printed: Arc<Mutex<String>> = Default::default();
    let sink = printed.clone();
    let line_output = output.clone();
    let code = process::run(&spec, cancel, move |line, is_error| {
        let mut all = sink.lock().unwrap_or_else(|p| p.into_inner());
        all.push_str(line);
        all.push('\n');
        if !line.trim_start().starts_with("PID=") && !line.trim().is_empty() {
            line_output(line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard });
        }
    })?;
    let printed = std::mem::take(&mut *printed.lock().unwrap_or_else(|p| p.into_inner()));
    if code.is_none() {
        output("Process stopped.".into(), OutputKind::Info);
        return Ok(None);
    }
    let Some(pid) = winapp::parse_pid(&printed).filter(|_| code == Some(0)) else {
        if winapp::needs_developer_mode(&printed) {
            return Err(tr("Windows refused to register the app: turn on the developer mode (Settings > System > For developers), or make the app unpackaged with <WindowsPackageType>None</WindowsPackageType> in the project.").to_string());
        }
        return Err(tr("The packaged app could not be started (see the Run window).").to_string());
    };
    output(trf("App started (process {0}). Its console output is not captured: a packaged app has no console.", &[&pid.to_string()]), OutputKind::Info);
    cancel.watch(Some(pid));
    started(pid);
    let exit = process::wait_pid(pid, cancel);
    cancel.watch(None);
    match exit {
        None => {
            output("Process stopped.".into(), OutputKind::Info);
            Ok(None)
        }
        Some(None) => {
            output("Process finished.".into(), OutputKind::Info);
            Ok(Some(0))
        }
        Some(Some(0)) => {
            output("Process finished with exit code 0.".into(), OutputKind::Success);
            Ok(Some(0))
        }
        Some(Some(code)) => {
            output(format!("Process finished with exit code {code}."), OutputKind::Error);
            Ok(Some(code))
        }
    }
}

/// Asks MSBuild where the build output of a project is (the .dll the debugger launches).
pub fn resolve_target_path(env: &DotnetEnv, project: &Project, configuration: &str, framework: Option<&str>) -> Res<PathBuf> {
    let path = project.path.to_string_lossy().to_string();
    let configuration = format!("-p:Configuration={configuration}");
    let mut args = vec!["msbuild", path.as_str(), "-nologo", "-getProperty:TargetPath", configuration.as_str()];
    let framework = framework.map(str::to_string).or_else(|| project.default_run_framework()).map(|f| format!("-p:TargetFramework={f}"));
    if let Some(framework) = &framework {
        args.push(framework);
    }
    let output = process::capture(&env.dotnet(&args, Some(project.dir()))?)?;
    let target = output.stdout.lines().map(str::trim).filter(|l| !l.is_empty()).next_back().unwrap_or("").to_string();
    if !output.ok() || target.is_empty() {
        return Err(format!("Could not determine the output of {}.", project.name));
    }
    Ok(PathBuf::from(target))
}

// ------------------------------------------------------------- other toolchains

/// Parses a compiler line in the `file:line:col: severity: message` family: rustc
/// (`--message-format=short`), gcc, clang, Go (no severity: always an error) and tsc's
/// `file:line:col - error TS1234: message`. MSBuild-style lines (MSVC, classic tsc) are
/// handled by `parse_msbuild_line`.
pub fn parse_compiler_line(line: &str, toolchain: Toolchain) -> Option<Diagnostic> {
    if toolchain == Toolchain::Python {
        // compileall: `  File "app/models.py", line 12` then the code and `SyntaxError: …`.
        static PYTHON: OnceLock<Regex> = OnceLock::new();
        let regex = PYTHON.get_or_init(|| Regex::new(r#"^\s*File "(?P<file>[^"]+\.pyw?)", line (?P<line>\d+)"#).unwrap());
        let c = regex.captures(line)?;
        return Some(Diagnostic {
            severity: Severity::Error,
            code: "SyntaxError".into(),
            message: "Syntax error (the Build output shows the line)".into(),
            file: Some(PathBuf::from(&c["file"])),
            line: c["line"].parse().unwrap_or(0),
            column: 1,
            project: None,
        });
    }
    if let Some(diagnostic) = parse_msbuild_line(line) {
        return Some(diagnostic);
    }
    static LINE: OnceLock<Regex> = OnceLock::new();
    let regex = LINE.get_or_init(|| {
        Regex::new(r"^\s*(?P<file>(?:[A-Za-z]:)?[^:\s<>][^:<>]*?):(?P<line>\d+):(?:(?P<col>\d+):?)?\s*(?:-\s*)?(?:(?P<sev>fatal error|error|warning|note|help)(?:\[(?P<code>[^\]]+)\])?(?:\s+(?P<ts>TS\d+))?\s*:\s*)?(?P<msg>.*?)\s*$").unwrap()
    });
    let c = regex.captures(line)?;
    let file = c["file"].trim();
    let message = c["msg"].trim();
    let severity = match c.name("sev").map(|m| m.as_str()) {
        Some("error") | Some("fatal error") => Severity::Error,
        Some("warning") => Severity::Warning,
        Some(_) => return None,
        // Go reports `file.go:3:5: undefined: x` without a severity.
        None if toolchain == Toolchain::Go && file.ends_with(".go") && !message.is_empty() => Severity::Error,
        None => return None,
    };
    let code = c.name("code").or(c.name("ts")).map(|m| m.as_str().to_string()).unwrap_or_default();
    if toolchain == Toolchain::Python {
        return None;
    }
    Some(Diagnostic {
        severity,
        code,
        message: message.to_string(),
        file: Some(PathBuf::from(file)),
        line: c["line"].parse().unwrap_or(0),
        column: c.name("col").and_then(|m| m.as_str().parse().ok()).unwrap_or(1),
        project: None,
    })
}

/// Compilers print paths relative to where they ran (cargo: the workspace root). Finds the
/// file by trying the project folder and its parents.
fn resolve_reported_path(file: &Path, project_dir: &Path) -> PathBuf {
    if file.is_absolute() {
        return file.to_path_buf();
    }
    let mut dir = Some(project_dir);
    while let Some(current) = dir {
        let candidate = super::project::normalize(&current.join(file));
        if candidate.is_file() {
            return candidate;
        }
        dir = current.parent();
    }
    super::project::normalize(&project_dir.join(file))
}

/// One step of a native build: program name (looked up on the toolchain PATH) and arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub program: String,
    pub args: Vec<String>,
}

fn step(program: &str, args: &[&str]) -> Step {
    Step { program: program.to_string(), args: args.iter().map(|a| a.to_string()).collect() }
}

fn package_scripts(project: &Project) -> Vec<String> {
    std::fs::read_to_string(&project.path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| json.get("scripts").and_then(|s| s.as_object()).map(|m| m.keys().cloned().collect()))
        .unwrap_or_default()
}

/// The interpreter of a Python project: its virtual environment, else the one on the PATH.
pub fn python_program(project_dir: &Path) -> String {
    match toolchain::find_virtualenv(project_dir) {
        Some(python) => python.to_string_lossy().to_string(),
        None => (if cfg!(windows) { "python" } else { "python3" }).to_string(),
    }
}

/// Python tests run with pytest when the project uses it, else with unittest.
pub fn uses_pytest(project: &Project) -> bool {
    project.packages.iter().any(|p| p.id.eq_ignore_ascii_case("pytest"))
        || ["pytest.ini", "conftest.py"].iter().any(|f| project.dir().join(f).is_file())
        || std::fs::read_to_string(project.dir().join("pyproject.toml")).map(|t| t.contains("[tool.pytest")).unwrap_or(false)
}

/// The commands a build action runs for a non-.NET project, in order.
pub fn native_steps(project: &Project, action: BuildAction, configuration: &str) -> Vec<Step> {
    let release = configuration.eq_ignore_ascii_case("Release");
    let Some(toolchain) = project.toolchain() else { return vec![] };
    match toolchain {
        Toolchain::Rust => {
            let mut build = step("cargo", &["build", "--message-format=short"]);
            if release || matches!(action, BuildAction::Publish | BuildAction::Pack) {
                build.args.push("--release".into());
            }
            match action {
                BuildAction::Build | BuildAction::Publish | BuildAction::Pack => vec![build],
                BuildAction::Rebuild => vec![step("cargo", &["clean"]), build],
                BuildAction::Clean => vec![step("cargo", &["clean"])],
                BuildAction::Restore => vec![step("cargo", &["fetch"])],
                BuildAction::Test => {
                    let mut test = step("cargo", &["test", "--message-format=short"]);
                    if release {
                        test.args.push("--release".into());
                    }
                    vec![test]
                }
            }
        }
        Toolchain::Go => match action {
            BuildAction::Build => vec![step("go", &["build", "./..."])],
            BuildAction::Rebuild => vec![step("go", &["build", "-a", "./..."])],
            BuildAction::Clean => vec![step("go", &["clean", "-cache"])],
            BuildAction::Restore => vec![step("go", &["mod", "download"])],
            BuildAction::Test => vec![step("go", &["test", "./..."])],
            BuildAction::Publish | BuildAction::Pack => vec![step("go", &["build", "-trimpath", "-ldflags=-s -w", "-o", "bin/", "./..."])],
        },
        Toolchain::Node => {
            let scripts = package_scripts(project);
            let has = |name: &str| scripts.iter().any(|s| s == name);
            let install = step("npm", &["install", "--no-audit", "--no-fund"]);
            let needs_install = !project.dir().join("node_modules").is_dir();
            let mut steps: Vec<Step> = Vec::new();
            match action {
                BuildAction::Restore => steps.push(install),
                BuildAction::Build | BuildAction::Rebuild | BuildAction::Publish | BuildAction::Pack => {
                    if needs_install || action == BuildAction::Rebuild {
                        steps.push(install);
                    }
                    if has("build") {
                        steps.push(step("npm", &["run", "build"]));
                    } else if project.dir().join("tsconfig.json").is_file() {
                        steps.push(step("npm", &["exec", "--", "tsc", "--pretty", "false"]));
                    }
                }
                BuildAction::Clean => {
                    if has("clean") {
                        steps.push(step("npm", &["run", "clean"]));
                    }
                }
                BuildAction::Test => {
                    if needs_install {
                        steps.push(install);
                    }
                    steps.push(step("npm", &["test"]));
                }
            }
            steps
        }
        Toolchain::Python => {
            let dir = project.dir();
            let venv = toolchain::find_virtualenv(dir);
            // Without a virtual environment, Restore creates `.venv` and installs into it.
            let venv_python = if cfg!(windows) { dir.join(".venv").join("Scripts").join("python.exe") } else { dir.join(".venv").join("bin").join("python") };
            let system = if cfg!(windows) { "python" } else { "python3" };
            let python = python_program(dir);
            let install = |python: &str| {
                if dir.join("requirements.txt").is_file() {
                    Some(step(python, &["-m", "pip", "install", "-r", "requirements.txt"]))
                } else if dir.join("pyproject.toml").is_file() || dir.join("setup.py").is_file() {
                    Some(step(python, &["-m", "pip", "install", "-e", "."]))
                } else {
                    None
                }
            };
            let compile = step(&python, &["-m", "compileall", "-q", "-x", r"[\\/](\.?venv|env|node_modules|\.git|build|dist)[\\/]", "."]);
            match action {
                BuildAction::Restore => {
                    let mut steps = Vec::new();
                    let target = match &venv {
                        Some(existing) => existing.to_string_lossy().to_string(),
                        None => {
                            steps.push(step(system, &["-m", "venv", ".venv"]));
                            venv_python.to_string_lossy().to_string()
                        }
                    };
                    steps.push(step(&target, &["-m", "pip", "install", "--upgrade", "pip"]));
                    steps.extend(install(&target));
                    steps
                }
                BuildAction::Build => vec![compile],
                BuildAction::Rebuild => vec![step(&python, &["-c", PYCACHE_CLEAN]), compile],
                BuildAction::Clean => vec![step(&python, &["-c", PYCACHE_CLEAN])],
                BuildAction::Test if uses_pytest(project) => vec![step(&python, &["-m", "pytest", "-q"])],
                BuildAction::Test => vec![step(&python, &["-m", "unittest", "discover", "-v"])],
                BuildAction::Publish | BuildAction::Pack => vec![step(&python, &["-m", "pip", "wheel", ".", "--no-deps", "-w", "dist"])],
            }
        }
        Toolchain::Cpp => {
            let config = if release || matches!(action, BuildAction::Publish | BuildAction::Pack) { "Release" } else { "Debug" };
            let configure_type = format!("-DCMAKE_BUILD_TYPE={config}");
            let configure = step("cmake", &["-S", ".", "-B", "build", &configure_type, "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON"]);
            let configured = project.dir().join("build").join("CMakeCache.txt").is_file();
            let build = step("cmake", &["--build", "build", "--config", config]);
            let mut steps = Vec::new();
            if !configured || action == BuildAction::Restore {
                steps.push(configure);
            }
            match action {
                BuildAction::Build | BuildAction::Publish | BuildAction::Pack => steps.push(build),
                BuildAction::Rebuild => steps.push(step("cmake", &["--build", "build", "--config", config, "--clean-first"])),
                BuildAction::Clean => {
                    if configured {
                        steps = vec![step("cmake", &["--build", "build", "--target", "clean"])];
                    }
                }
                BuildAction::Restore => {}
                BuildAction::Test => {
                    steps.push(build);
                    steps.push(step("ctest", &["--test-dir", "build", "-C", config, "--output-on-failure"]));
                }
            }
            steps
        }
    }
}

/// Removes the `__pycache__` folders of a Python project (outside virtual environments).
const PYCACHE_CLEAN: &str = "import pathlib, shutil\nfor p in list(pathlib.Path('.').rglob('__pycache__')):\n    if not any(x in ('.venv', 'venv', 'env', 'node_modules') for x in p.parts):\n        shutil.rmtree(p, ignore_errors=True)";

/// Resolves a step to a process: npm goes through node, everything else is looked up on
/// the toolchain PATH (managed installations first).
pub(crate) fn step_process(paths: &WorkspacePaths, step: &Step, cwd: &Path) -> Res<ProcessSpec> {
    let env = toolchain::environment(paths);
    let mut spec = if step.program == "npm" {
        toolchain::npm_command(&env).ok_or("npm was not found. Install Node.js from Settings > SDKs > JavaScript.")?
    } else {
        let program = toolchain::which(&step.program, env.get("PATH").map(String::as_str))
            .ok_or_else(|| format!("'{}' was not found. Install it from Settings > SDKs.", step.program))?;
        ProcessSpec { program, args: vec![], cwd: None, env: env.clone() }
    };
    spec.args.extend(step.args.iter().cloned());
    spec.cwd = Some(cwd.to_path_buf());
    spec.env.insert("CARGO_TERM_COLOR".into(), "never".into());
    spec.env.insert("NO_COLOR".into(), "1".into());
    spec.env.insert("FORCE_COLOR".into(), "0".into());
    Ok(spec)
}

/// Builds a non-.NET project (blocking: call from a worker thread).
/// A project whose dependencies were never installed: `node_modules` missing next to a
/// `package.json`, no virtual environment for a Python project with requirements. (Rust and Go
/// fetch theirs while building.)
pub fn needs_install(project: &super::project::Project) -> bool {
    let dir = project.dir();
    match project.toolchain() {
        Some(Toolchain::Node) => dir.join("package.json").is_file() && !dir.join("node_modules").is_dir(),
        Some(Toolchain::Python) => {
            let wants = ["requirements.txt", "pyproject.toml", "Pipfile", "setup.py"].iter().any(|f| dir.join(f).is_file());
            wants && ![".venv", "venv", "env"].iter().any(|v| dir.join(v).join("pyvenv.cfg").is_file())
        }
        _ => false,
    }
}

pub fn run_native_build(
    paths: &WorkspacePaths,
    project: &Project,
    action: BuildAction,
    configuration: &str,
    cancel: &CancelToken,
    output: impl Fn(String, OutputKind) + Send + Sync + 'static,
) -> Res<BuildResult> {
    let started = std::time::Instant::now();
    let toolchain = project.toolchain().ok_or("Not a native project.")?;
    let output = Arc::new(output);
    let diagnostics: Arc<Mutex<Vec<Diagnostic>>> = Default::default();
    let dir = project.dir().to_path_buf();
    let mut code = Some(0);
    for step in native_steps(project, action, configuration) {
        let spec = step_process(paths, &step, &dir)?;
        output(spec.display(), OutputKind::Command);
        let sink = diagnostics.clone();
        let line_output = output.clone();
        let (project_dir, project_name) = (dir.clone(), project.name.clone());
        code = process::run(&spec, cancel, move |line, _| match parse_compiler_line(line, toolchain) {
            Some(mut diagnostic) => {
                diagnostic.file = diagnostic.file.map(|f| resolve_reported_path(&f, &project_dir));
                diagnostic.project = Some(project_name.clone());
                let kind = if diagnostic.severity == Severity::Error { OutputKind::Error } else { OutputKind::Warning };
                let mut list = sink.lock().unwrap_or_else(|p| p.into_inner());
                if !list.contains(&diagnostic) {
                    list.push(diagnostic);
                }
                line_output(line.to_string(), kind);
            }
            None => line_output(line.to_string(), OutputKind::Standard),
        })?;
        if code != Some(0) {
            break;
        }
    }
    let diagnostics = std::mem::take(&mut *diagnostics.lock().unwrap_or_else(|p| p.into_inner()));
    let result = BuildResult { action, success: code == Some(0), cancelled: code.is_none(), seconds: started.elapsed().as_secs_f32(), diagnostics };
    let label = format!("{} {}", action.label(), project.name);
    match code {
        None => output(format!("{label} cancelled."), OutputKind::Info),
        Some(0) => output(format!("{label} succeeded in {:.1}s — {} warning(s)", result.seconds, result.warnings()), OutputKind::Success),
        Some(_) => output(format!("{label} failed in {:.1}s — {} error(s), {} warning(s)", result.seconds, result.errors(), result.warnings()), OutputKind::Error),
    }
    Ok(result)
}

/// The command that starts a non-.NET project.
pub fn native_run_step(project: &Project, configuration: &str) -> Res<Step> {
    let release = configuration.eq_ignore_ascii_case("Release");
    match project.toolchain().ok_or("Not a native project.")? {
        Toolchain::Rust => {
            let mut run = step("cargo", &["run"]);
            if release {
                run.args.push("--release".into());
            }
            Ok(run)
        }
        Toolchain::Go => Ok(step("go", &["run", "."])),
        Toolchain::Node => {
            let scripts = package_scripts(project);
            if let Some(script) = ["start", "dev", "serve"].iter().find(|s| scripts.iter().any(|x| x == *s)) {
                return Ok(if *script == "start" { step("npm", &["start"]) } else { step("npm", &["run", script]) });
            }
            let main = std::fs::read_to_string(&project.path)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|j| j.get("main").and_then(|m| m.as_str()).map(str::to_string))
                .unwrap_or_else(|| "index.js".into());
            Ok(step("node", &[&main]))
        }
        Toolchain::Python => {
            let dir = project.dir();
            let python = python_program(dir);
            match super::project::python_entry(dir) {
                Some(entry) if entry == "manage.py" => Ok(step(&python, &["manage.py", "runserver"])),
                Some(entry) if entry == "__main__.py" => Ok(step(&python, &["."])),
                Some(entry) => Ok(step(&python, &["-u", &entry])),
                None => Err("No main.py, app.py, manage.py or __main__.py was found in the project folder.".into()),
            }
        }
        Toolchain::Cpp => {
            let config = if release { "Release" } else { "Debug" };
            let build = project.dir().join("build");
            let name = if cfg!(windows) { format!("{}.exe", project.name) } else { project.name.clone() };
            [build.join(&name), build.join(config).join(&name), build.join("bin").join(&name), build.join("bin").join(config).join(&name)]
                .into_iter()
                .find(|p| p.is_file())
                .map(|p| Step { program: p.to_string_lossy().to_string(), args: vec![] })
                .ok_or_else(|| format!("No executable named {name} was found in the build folder. Build the project first."))
        }
    }
}

/// Runs a non-.NET project (building it first for CMake) and streams its console.
pub fn run_native_project(
    paths: &WorkspacePaths,
    project: &Project,
    configuration: &str,
    launch: &Launch,
    cancel: &CancelToken,
    output: impl Fn(String, OutputKind) + Send + Sync + 'static,
) -> Res<Option<i32>> {
    let output = Arc::new(output);
    if project.toolchain() == Some(Toolchain::Cpp) && launch.build {
        let build_output = output.clone();
        let result = run_native_build(paths, project, BuildAction::Build, configuration, cancel, move |line, kind| build_output(line, kind))?;
        if !result.success {
            return Ok(if result.cancelled { None } else { Some(1) });
        }
    }
    let mut step = native_run_step(project, configuration)?;
    if !launch.arguments.is_empty() {
        // cargo run and npm pass what follows `--` to the program.
        if step.program == "cargo" || step.program == "npm" {
            step.args.push("--".into());
        }
        step.args.extend(launch.arguments.iter().cloned());
    }
    let mut spec = if Path::new(&step.program).is_absolute() {
        ProcessSpec { program: PathBuf::from(&step.program), args: step.args.clone(), cwd: Some(project.dir().to_path_buf()), env: toolchain::environment(paths) }
    } else {
        step_process(paths, &step, project.dir())?
    };
    spec.cwd = Some(launch.working_directory.clone());
    spec.env.extend(launch.environment.iter().cloned());
    output(spec.display(), OutputKind::Command);
    let line_output = output.clone();
    let code = process::run(&spec, cancel, move |line, is_error| line_output(line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard }))?;
    match code {
        None => output("Process stopped.".into(), OutputKind::Info),
        Some(0) => output("Process finished with exit code 0.".into(), OutputKind::Success),
        Some(code) => output(format!("Process finished with exit code {code}."), OutputKind::Error),
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msbuild_diagnostics_are_parsed() {
        let cases: [(&str, Severity, &str, &str, Option<&str>, usize, usize); 5] = [
            ("/src/App/Program.cs(12,5): error CS1002: ; expected [/src/App/App.csproj]", Severity::Error, "CS1002", "; expected", Some("/src/App/Program.cs"), 12, 5),
            (r"C:\src\App\Program.cs(3,17): warning CS0219: The variable 'x' is assigned but its value is never used [C:\src\App\App.csproj]", Severity::Warning, "CS0219", "The variable 'x' is assigned but its value is never used", Some(r"C:\src\App\Program.cs"), 3, 17),
            ("/src/App/App.csproj : error NU1101: Unable to find package Foo. [/src/Demo.sln]", Severity::Error, "NU1101", "Unable to find package Foo.", Some("/src/App/App.csproj"), 0, 0),
            ("MSBUILD : error MSB1009: Project file does not exist.", Severity::Error, "MSB1009", "Project file does not exist.", None, 0, 0),
            ("/src/Pages/Index.razor(4,9): error RZ1006: The code block is missing a closing \"}\" [/src/Web.csproj]", Severity::Error, "RZ1006", "The code block is missing a closing \"}\"", Some("/src/Pages/Index.razor"), 4, 9),
        ];
        for (line, severity, code, message, file, line_number, column) in cases {
            let d = parse_msbuild_line(line).unwrap_or_else(|| panic!("not parsed: {line}"));
            assert_eq!((d.severity, d.code.as_str(), d.message.as_str(), d.file.as_deref(), d.line, d.column), (severity, code, message, file.map(Path::new), line_number, column));
        }
    }

    #[test]
    fn ordinary_output_is_not_a_diagnostic() {
        for line in [
            "  Demo.App -> /src/Demo.App/bin/Debug/net10.0/Demo.App.dll",
            "Build succeeded.",
            "info: Microsoft.Hosting.Lifetime[14] Now listening on: http://localhost:5000",
        ] {
            assert!(parse_msbuild_line(line).is_none(), "{line}");
        }
    }

    #[test]
    fn build_command_lines_are_parseable_by_design() {
        let args = build_arguments(BuildAction::Rebuild, Path::new("/s/Demo.sln"), "Release", BuildOptions::default());
        assert_eq!(args, ["build", "--no-incremental", "/s/Demo.sln", "-c", "Release", "-nologo", "-tl:off", "-clp:NoSummary", "-p:GenerateFullPaths=true"]);
        assert!(!build_arguments(BuildAction::Restore, Path::new("/s"), "Debug", BuildOptions::default()).contains(&"-c".to_string()));
    }

    #[test]
    fn run_configuration_arguments() {
        let project = Project {
            name: "Api".into(),
            path: PathBuf::from("/s/Api/Api.csproj"),
            sdk: "Microsoft.NET.Sdk.Web".into(),
            target_frameworks: vec!["net8.0".into(), "net10.0".into()],
            output_type: "Exe".into(),
            kind: crate::core::project::ProjectKind::AspNetCore,
            packages: vec![],
            project_refs: vec![],
            solution_folder: String::new(),
            load_error: None,
        };
        let launch = Launch { arguments: vec!["--port".into(), "5001".into()], working_directory: PathBuf::from("/s/Api"), environment: vec![], launch_profile: Some("https".into()), framework: Some("net8.0".into()), build: false };
        let args = run_arguments(&project, "Debug", &launch);
        assert_eq!(args, ["run", "--project", "/s/Api/Api.csproj", "-c", "Debug", "-f", "net8.0", "--launch-profile", "https", "--no-build", "--", "--port", "5001"]);
        let plain = Launch { arguments: vec![], launch_profile: None, framework: None, build: true, ..launch };
        let args = run_arguments(&project, "Release", &plain);
        assert_eq!(args, ["run", "--project", "/s/Api/Api.csproj", "-c", "Release", "-f", "net10.0", "--no-launch-profile"]);
    }

    #[test]
    fn advanced_build_actions() {
        let project = Path::new("/s/App/App.csproj");
        let has = |args: &[String], wanted: &str| args.iter().any(|a| a == wanted);
        let only = build_arguments(BuildAction::Rebuild, project, "Debug", BuildOptions::ONLY_PROJECT);
        assert!(has(&only, "--no-dependencies") && has(&only, "--no-incremental"));
        let clean = build_arguments(BuildAction::Clean, project, "Debug", BuildOptions::ONLY_PROJECT);
        assert!(has(&clean, "-p:BuildProjectReferences=false") && !has(&clean, "--no-dependencies"));
        assert!(has(&build_arguments(BuildAction::Restore, project, "Debug", BuildOptions::FORCE), "--force"));
        assert!(!has(&build_arguments(BuildAction::Clean, project, "Debug", BuildOptions::FORCE), "--force"));
        assert!(has(&build_arguments(BuildAction::Build, project, "Debug", BuildOptions::DETAILED), "-v:detailed"));
        let pack = build_arguments(BuildAction::Pack, project, "Release", BuildOptions::default());
        assert_eq!(&pack[..4], ["pack", "/s/App/App.csproj", "-c", "Release"]);
    }
    #[test]
    fn compiler_diagnostics_are_parsed() {
        let rust = parse_compiler_line("src/main.rs:3:5: error[E0425]: cannot find value `x` in this scope", Toolchain::Rust).unwrap();
        assert_eq!((rust.severity, rust.code.as_str(), rust.line, rust.column, rust.file.as_deref()), (Severity::Error, "E0425", 3, 5, Some(Path::new("src/main.rs"))));
        let warning = parse_compiler_line("src/lib.rs:2:9: warning: unused variable: `y`", Toolchain::Rust).unwrap();
        assert_eq!((warning.severity, warning.message.as_str()), (Severity::Warning, "unused variable: `y`"));
        let gcc = parse_compiler_line("/src/app/main.cpp:10:5: error: 'x' was not declared in this scope", Toolchain::Cpp).unwrap();
        assert_eq!((gcc.severity, gcc.line, gcc.file.as_deref()), (Severity::Error, 10, Some(Path::new("/src/app/main.cpp"))));
        let fatal = parse_compiler_line("main.c:1:10: fatal error: missing.h: No such file or directory", Toolchain::Cpp).unwrap();
        assert_eq!(fatal.severity, Severity::Error);
        let msvc = parse_compiler_line(r"C:\src\main.cpp(10,5): error C2065: 'x': undeclared identifier [C:\src\build\app.vcxproj]", Toolchain::Cpp).unwrap();
        assert_eq!((msvc.code.as_str(), msvc.line), ("C2065", 10));
        let go = parse_compiler_line("./main.go:7:2: undefined: fmt.Printn", Toolchain::Go).unwrap();
        assert_eq!((go.severity, go.line, go.column, go.message.as_str()), (Severity::Error, 7, 2, "undefined: fmt.Printn"));
        let tsc = parse_compiler_line("src/index.ts:4:7 - error TS2322: Type 'string' is not assignable to type 'number'.", Toolchain::Node).unwrap();
        assert_eq!((tsc.code.as_str(), tsc.line, tsc.column), ("TS2322", 4, 7));
        let classic = parse_compiler_line("src/index.ts(4,7): error TS2322: Type 'string' is not assignable.", Toolchain::Node).unwrap();
        assert_eq!(classic.code, "TS2322");

        for line in [
            "   Compiling demo v0.1.0 (/src/demo)",
            "src/main.rs:3:5: note: required by a bound",
            "# example.com/app",
            "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.31s",
            "http://localhost:3000",
            "at Object.<anonymous> (/src/index.js:3:9)",
        ] {
            assert!(parse_compiler_line(line, Toolchain::Rust).is_none(), "{line}");
        }
    }

    #[test]
    fn native_build_steps_follow_the_toolchain() {
        use crate::core::db::tests::TempDir;
        let dir = TempDir::new();
        let manifest = |name: &str, text: &str| {
            let path = dir.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            crate::core::project::read_manifest(&path, "")
        };
        let crate_project = manifest("app/Cargo.toml", "[package]\nname = \"demo\"\nedition = \"2021\"\n");
        assert_eq!(native_steps(&crate_project, BuildAction::Build, "Release"), [step("cargo", &["build", "--message-format=short", "--release"])]);
        assert_eq!(native_run_step(&crate_project, "Debug").unwrap(), step("cargo", &["run"]));
        let go = manifest("svc/go.mod", "module example.com/svc\n\ngo 1.22\n");
        assert_eq!(native_steps(&go, BuildAction::Test, "Debug"), [step("go", &["test", "./..."])]);
        let node = manifest("web/package.json", r#"{ "name": "web", "scripts": { "build": "vite build", "dev": "vite" } }"#);
        assert_eq!(native_steps(&node, BuildAction::Build, "Debug"), [step("npm", &["install", "--no-audit", "--no-fund"]), step("npm", &["run", "build"])]);
        assert_eq!(native_run_step(&node, "Debug").unwrap(), step("npm", &["run", "dev"]));
        let cmake = manifest("native/CMakeLists.txt", "cmake_minimum_required(VERSION 3.20)\nproject(engine CXX)\nadd_executable(engine main.cpp)\n");
        let steps = native_steps(&cmake, BuildAction::Build, "Debug");
        assert_eq!(steps.len(), 2, "configure, then build");
        assert_eq!(steps[1], step("cmake", &["--build", "build", "--config", "Debug"]));
        assert!(native_run_step(&cmake, "Debug").is_err(), "nothing built yet");
    }

    #[test]
    fn reported_paths_are_resolved_from_the_project_or_its_parents() {
        use crate::core::db::tests::TempDir;
        let dir = TempDir::new();
        std::fs::create_dir_all(dir.0.join("crates/core/src")).unwrap();
        std::fs::write(dir.0.join("crates/core/src/lib.rs"), "").unwrap();
        // cargo reports paths relative to the workspace root, the member runs in its own folder.
        let resolved = resolve_reported_path(Path::new("crates/core/src/lib.rs"), &dir.0.join("crates/core"));
        assert_eq!(resolved, dir.0.join("crates/core/src/lib.rs"));
    }
}
