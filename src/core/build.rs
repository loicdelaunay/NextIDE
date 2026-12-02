//! Builds, tests and runs through the dotnet CLI, with MSBuild output turned into
//! structured diagnostics.

use super::process::{self, CancelToken};
use super::project::Project;
use super::sdk::DotnetEnv;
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
        }
    }
}

pub fn build_arguments(action: BuildAction, target: &Path, configuration: &str) -> Vec<String> {
    let mut args: Vec<String> = match action {
        BuildAction::Build => vec!["build".into()],
        BuildAction::Rebuild => vec!["build".into(), "--no-incremental".into()],
        BuildAction::Clean => vec!["clean".into()],
        BuildAction::Restore => vec!["restore".into()],
        BuildAction::Test => vec!["test".into()],
        BuildAction::Publish => vec!["publish".into()],
    };
    args.push(target.to_string_lossy().to_string());
    if action != BuildAction::Restore {
        args.extend(["-c".to_string(), configuration.to_string()]);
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
    cancel: &CancelToken,
    output: impl Fn(String, OutputKind) + Send + Sync + 'static,
) -> Res<BuildResult> {
    let started = std::time::Instant::now();
    let args = build_arguments(action, target, configuration);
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

/// Starts a project with `dotnet run` and streams its console until it exits or is stopped.
pub fn run_project(
    env: &DotnetEnv,
    project: &Project,
    configuration: &str,
    cancel: &CancelToken,
    output: impl Fn(String, OutputKind) + Send + Sync + 'static,
) -> Res<Option<i32>> {
    let path = project.path.to_string_lossy().to_string();
    let mut args = vec!["run", "--project", &path, "-c", configuration];
    let framework = project.default_run_framework();
    if let Some(framework) = &framework {
        args.extend(["-f", framework]);
    }
    let mut spec = env.dotnet(&args, Some(project.dir()))?;
    spec.env.insert("DOTNET_ENVIRONMENT".into(), "Development".into());
    spec.env.insert("ASPNETCORE_ENVIRONMENT".into(), "Development".into());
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

/// Asks MSBuild where the build output of a project is (the .dll the debugger launches).
pub fn resolve_target_path(env: &DotnetEnv, project: &Project, configuration: &str) -> Res<PathBuf> {
    let path = project.path.to_string_lossy().to_string();
    let configuration = format!("-p:Configuration={configuration}");
    let mut args = vec!["msbuild", path.as_str(), "-nologo", "-getProperty:TargetPath", configuration.as_str()];
    let framework = project.default_run_framework().map(|f| format!("-p:TargetFramework={f}"));
    if let Some(framework) = &framework {
        args.push(framework);
    }
    let output = process::capture(&env.dotnet(&args, Some(project.dir()))?)?;
    let target = output.stdout.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("").to_string();
    if !output.ok() || target.is_empty() {
        return Err(format!("Could not determine the output of {}.", project.name));
    }
    Ok(PathBuf::from(target))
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
        let args = build_arguments(BuildAction::Rebuild, Path::new("/s/Demo.sln"), "Release");
        assert_eq!(args, ["build", "--no-incremental", "/s/Demo.sln", "-c", "Release", "-nologo", "-tl:off", "-clp:NoSummary", "-p:GenerateFullPaths=true"]);
        assert!(!build_arguments(BuildAction::Restore, Path::new("/s"), "Debug").contains(&"-c".to_string()));
    }
}
