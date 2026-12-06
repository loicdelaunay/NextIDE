//! Code cleanup with profiles, as in Rider: built-in profiles ("Reformat code", "Reformat &
//! organize usings", "Full cleanup") and the user's own (a set of steps), run on a file through
//! the language server, or on a folder, a project or the solution with `dotnet format`
//! (whitespace, code style, analyzers at a chosen severity), `cargo fmt` or `gofmt`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Step {
    /// The language server's formatter (files) / whitespace formatting (`dotnet format whitespace`).
    Format,
    /// `source.organizeImports` (files) / unnecessary usings removed (IDE0005, `dotnet format style`).
    OrganizeImports,
    /// `dotnet format style`: code style fixes of the .editorconfig, at the chosen severity.
    Style,
    /// `dotnet format analyzers`: fixes of the analyzers, at the chosen severity.
    Analyzers,
}

impl Step {
    pub const ALL: [Step; 4] = [Step::Format, Step::OrganizeImports, Step::Style, Step::Analyzers];

    pub fn title(self) -> &'static str {
        match self {
            Step::Format => "Reformat code",
            Step::OrganizeImports => "Organize usings / imports",
            Step::Style => "Apply code style (.editorconfig)",
            Step::Analyzers => "Apply analyzer fixes",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Step::Format => "The language server's formatter; dotnet format whitespace, cargo fmt or gofmt for folders and projects.",
            Step::OrganizeImports => "Sorts and removes unnecessary usings (source.organizeImports; IDE0005 with dotnet format).",
            Step::Style => "dotnet format style: fixes the code style rules of the .editorconfig at the severity chosen (.NET only).",
            Step::Analyzers => "dotnet format analyzers: fixes reported by the analyzers at the severity chosen (.NET only).",
        }
    }

    /// Only `dotnet format` can do it (no language server request).
    pub fn needs_dotnet_format(self) -> bool {
        matches!(self, Step::Style | Step::Analyzers)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub steps: Vec<Step>,
    /// info, warn or error: the least severe diagnostics `dotnet format` fixes.
    pub severity: String,
    #[serde(skip)]
    pub builtin: bool,
}

impl Profile {
    pub fn has(&self, step: Step) -> bool {
        self.steps.contains(&step)
    }
}

pub fn builtin_profiles() -> Vec<Profile> {
    let profile = |name: &str, steps: &[Step]| Profile { name: name.to_string(), steps: steps.to_vec(), severity: "warn".to_string(), builtin: true };
    vec![
        profile("Reformat code", &[Step::Format]),
        profile("Reformat & organize usings", &[Step::Format, Step::OrganizeImports]),
        profile("Full cleanup", &Step::ALL),
    ]
}

/// The built-in profiles and the user's (saved as JSON in the settings).
pub fn profiles(saved: &str) -> Vec<Profile> {
    let mut all = builtin_profiles();
    let user: Vec<Profile> = serde_json::from_str(saved).unwrap_or_default();
    all.extend(user.into_iter().filter(|p| !p.name.trim().is_empty()));
    all
}

pub fn save_user_profiles(profiles: &[Profile]) -> String {
    let user: Vec<&Profile> = profiles.iter().filter(|p| !p.builtin).collect();
    serde_json::to_string(&user).unwrap_or_default()
}

/// What a cleanup runs on.
#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    File(PathBuf),
    Folder(PathBuf),
    Project(PathBuf),
    Solution,
}

impl Scope {
    pub fn label(&self, root: &Path) -> String {
        let relative = |p: &Path| p.strip_prefix(root).unwrap_or(p).display().to_string();
        match self {
            Scope::File(path) => format!("File {}", relative(path)),
            Scope::Folder(path) => format!("Folder {}", relative(path)),
            Scope::Project(path) => format!("Project {}", path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()),
            Scope::Solution => "The whole solution".to_string(),
        }
    }
}

/// One command of a cleanup: program, arguments, working folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// The `dotnet format` runs of a profile for a .NET scope: the project or solution to load
/// (`workspace`), the folder of the paths to `include` (empty: everything).
pub fn dotnet_format(profile: &Profile, workspace: &Path, include: &[PathBuf]) -> Vec<Command> {
    let cwd = workspace.parent().map(Path::to_path_buf).unwrap_or_default();
    let target = workspace.to_string_lossy().to_string();
    let includes: Vec<String> = include.iter().map(|p| p.strip_prefix(&cwd).unwrap_or(p).to_string_lossy().replace('\\', "/")).collect();
    let severity = if matches!(profile.severity.as_str(), "info" | "warn" | "error") { profile.severity.clone() } else { "warn".to_string() };
    let mut runs: Vec<Vec<String>> = Vec::new();
    let all = profile.has(Step::Format) && profile.has(Step::Style) && profile.has(Step::Analyzers);
    if all {
        // Everything at once: one load of the workspace.
        runs.push(vec!["format".into(), target.clone(), "--severity".into(), severity.clone()]);
    } else {
        if profile.has(Step::Format) {
            runs.push(vec!["format".into(), "whitespace".into(), target.clone()]);
        }
        if profile.has(Step::Style) {
            runs.push(vec!["format".into(), "style".into(), target.clone(), "--severity".into(), severity.clone()]);
        }
        if profile.has(Step::Analyzers) {
            runs.push(vec!["format".into(), "analyzers".into(), target.clone(), "--severity".into(), severity.clone()]);
        }
    }
    // Unnecessary usings: IDE0005 is a hidden diagnostic unless the .editorconfig says
    // otherwise, so it is fixed at the "hidden" severity.
    if profile.has(Step::OrganizeImports) {
        runs.push(vec!["format".into(), "style".into(), target.clone(), "--diagnostics".into(), "IDE0005".into(), "--severity".into(), "hidden".into()]);
    }
    runs.into_iter()
        .map(|mut args| {
            if !includes.is_empty() {
                args.push("--include".into());
                args.extend(includes.iter().cloned());
            }
            args.push("-v".into());
            args.push("minimal".into());
            Command { program: "dotnet".into(), args, cwd: cwd.clone() }
        })
        .collect()
}

/// Formatting of a Rust crate or Go module folder, when the profile formats: `cargo fmt` (the
/// crate of `manifest`), `gofmt -w` (the files or folder).
pub fn native_format(profile: &Profile, manifest: &Path, targets: &[PathBuf]) -> Option<Command> {
    if !profile.has(Step::Format) {
        return None;
    }
    let dir = manifest.parent().map(Path::to_path_buf).unwrap_or_default();
    match manifest.file_name().and_then(|n| n.to_str()) {
        Some("Cargo.toml") => Some(Command { program: "cargo".into(), args: vec!["fmt".into(), "--manifest-path".into(), manifest.to_string_lossy().to_string()], cwd: dir }),
        Some("go.mod") => {
            let mut args = vec!["-w".to_string()];
            if targets.is_empty() {
                args.push(".".into());
            } else {
                args.extend(targets.iter().map(|t| t.to_string_lossy().to_string()));
            }
            Some(Command { program: "gofmt".into(), args, cwd: dir })
        }
        _ => None,
    }
}

/// The edits `dotnet format` made: the files whose text differs from what they were.
pub fn changed_files(before: &[(PathBuf, String)]) -> Vec<PathBuf> {
    before.iter().filter(|(path, text)| std::fs::read_to_string(path).map(|now| now != *text).unwrap_or(false)).map(|(p, _)| p.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_and_user_profiles() {
        let builtin = builtin_profiles();
        assert_eq!(builtin.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Reformat code", "Reformat & organize usings", "Full cleanup"]);
        let mut all = profiles("");
        assert_eq!(all.len(), 3);
        all.push(Profile { name: "Mine".into(), steps: vec![Step::Format, Step::Style], severity: "info".into(), builtin: false });
        let saved = save_user_profiles(&all);
        let back = profiles(&saved);
        assert_eq!((back.len(), back[3].name.as_str(), back[3].builtin), (4, "Mine", false));
        assert!(back[3].has(Step::Style) && !back[3].has(Step::Analyzers));
        assert_eq!(profiles("not json").len(), 3);
    }

    #[test]
    fn dotnet_format_commands_follow_the_steps_and_scope() {
        let project = Path::new("/src/App/App.csproj");
        let full = &builtin_profiles()[2];
        let runs = dotnet_format(full, project, &[]);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].args, ["format", "/src/App/App.csproj", "--severity", "warn", "-v", "minimal"]);
        assert_eq!(runs[1].args[..5], ["format", "style", "/src/App/App.csproj", "--diagnostics", "IDE0005"]);
        assert_eq!(runs[0].cwd, Path::new("/src/App"));

        let format_only = &builtin_profiles()[0];
        let runs = dotnet_format(format_only, project, &[PathBuf::from("/src/App/Models/User.cs")]);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].args, ["format", "whitespace", "/src/App/App.csproj", "--include", "Models/User.cs", "-v", "minimal"]);

        let style = Profile { name: "Style".into(), steps: vec![Step::Style], severity: "bogus".into(), builtin: false };
        assert_eq!(dotnet_format(&style, project, &[])[0].args, ["format", "style", "/src/App/App.csproj", "--severity", "warn", "-v", "minimal"]);
    }

    #[test]
    fn native_formatters() {
        let format = &builtin_profiles()[0];
        let cargo = native_format(format, Path::new("/src/tool/Cargo.toml"), &[]).unwrap();
        assert_eq!((cargo.program.as_str(), cargo.args[0].as_str()), ("cargo", "fmt"));
        let go = native_format(format, Path::new("/src/svc/go.mod"), &[PathBuf::from("/src/svc/main.go")]).unwrap();
        assert_eq!(go.args, ["-w", "/src/svc/main.go"]);
        assert!(native_format(format, Path::new("/src/web/package.json"), &[]).is_none());
        let style = Profile { name: "Style".into(), steps: vec![Step::Style], severity: "warn".into(), builtin: false };
        assert!(native_format(&style, Path::new("/src/tool/Cargo.toml"), &[]).is_none());
    }
}
