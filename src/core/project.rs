//! Solution and project model. Project files are read without evaluating MSBuild so the
//! solution explorer appears instantly; precise semantics come from the language server.

use super::paths::is_ignored_dir;
use super::toolchain::Toolchain;
use super::{Res, err};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectKind {
    Library,
    Console,
    AspNetCore,
    Blazor,
    BlazorWebAssembly,
    Maui,
    MauiBlazor,
    Worker,
    Test,
    Desktop,
    Other,
    /// A Cargo crate, Go module, npm package or CMake project.
    Native(Toolchain),
}

impl ProjectKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Library => "Class library",
            Self::Console => "Console",
            Self::AspNetCore => "ASP.NET Core",
            Self::Blazor => "Blazor",
            Self::BlazorWebAssembly => "Blazor WebAssembly",
            Self::Maui => ".NET MAUI",
            Self::MauiBlazor => "MAUI Blazor Hybrid",
            Self::Worker => "Worker service",
            Self::Test => "Tests",
            Self::Desktop => "Desktop",
            Self::Other => "Project",
            Self::Native(Toolchain::Rust) => "Cargo crate",
            Self::Native(Toolchain::Go) => "Go module",
            Self::Native(Toolchain::Node) => "npm package",
            Self::Native(Toolchain::Cpp) => "CMake project",
            Self::Native(Toolchain::Python) => "Python project",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackageRef {
    pub id: String,
    pub version: Option<String>,
}

/// What NextIDE knows about a project from reading the project file.
#[derive(Debug, Clone)]
pub struct Project {
    pub name: String,
    pub path: PathBuf,
    pub sdk: String,
    pub target_frameworks: Vec<String>,
    pub output_type: String,
    pub kind: ProjectKind,
    pub packages: Vec<PackageRef>,
    pub project_refs: Vec<PathBuf>,
    /// Solution folder path such as "src/Services", empty at the solution root.
    pub solution_folder: String,
    pub load_error: Option<String>,
}

impl Project {
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    pub fn is_runnable(&self) -> bool {
        use ProjectKind::*;
        match self.kind {
            Native(_) => self.output_type == "Exe",
            kind => matches!(kind, Console | AspNetCore | Blazor | BlazorWebAssembly | Worker | Desktop | Maui | MauiBlazor),
        }
    }

    /// The toolchain of a non-.NET project.
    pub fn toolchain(&self) -> Option<Toolchain> {
        match self.kind {
            ProjectKind::Native(toolchain) => Some(toolchain),
            _ => None,
        }
    }

    pub fn is_dotnet(&self) -> bool {
        self.toolchain().is_none()
    }

    pub fn is_web(&self) -> bool {
        matches!(self.kind, ProjectKind::AspNetCore | ProjectKind::Blazor | ProjectKind::BlazorWebAssembly)
    }

    /// ".NET 8", ".NET 10 · Android, iOS", "Rust 2021", "React"… for display.
    pub fn framework_display(&self) -> String {
        if !self.is_dotnet() {
            return self.sdk.clone();
        }
        let parsed: Vec<_> = self.target_frameworks.iter().map(|f| TargetFramework::parse(f)).collect();
        let mut versions: Vec<String> = Vec::new();
        let mut platforms: Vec<&str> = Vec::new();
        for tfm in &parsed {
            let version = tfm.display_version();
            if !version.is_empty() && !versions.contains(&version) {
                versions.push(version);
            }
            let platform = tfm.platform_display();
            if !platform.is_empty() && !platforms.contains(&platform) {
                platforms.push(platform);
            }
        }
        let text = versions.join(", ");
        if platforms.is_empty() { text } else { format!("{text} · {}", platforms.join(", ")) }
    }

    /// The framework passed to `dotnet run -f` for multi-targeted projects: the newest
    /// platform-neutral one, else the one matching this OS.
    pub fn default_run_framework(&self) -> Option<String> {
        if self.target_frameworks.len() < 2 {
            return None;
        }
        let parsed: Vec<_> = self.target_frameworks.iter().map(|f| TargetFramework::parse(f)).collect();
        let neutral = parsed.iter().filter(|f| f.platform.is_empty() && f.family == "net").max_by_key(|f| f.major);
        if let Some(tfm) = neutral {
            return Some(tfm.moniker.clone());
        }
        let host = if cfg!(windows) { "windows" } else if cfg!(target_os = "macos") { "maccatalyst" } else { "android" };
        parsed.iter().find(|f| f.platform == host).or(parsed.first()).map(|f| f.moniker.clone())
    }
}

/// Parsed target framework moniker (net8.0, net10.0-android, netstandard2.0…).
#[derive(Debug, Clone, PartialEq)]
pub struct TargetFramework {
    pub moniker: String,
    pub family: String,
    pub major: u32,
    pub minor: u32,
    pub platform: String,
}

impl TargetFramework {
    pub fn parse(moniker: &str) -> Self {
        let moniker = moniker.trim();
        let lower = moniker.to_ascii_lowercase();
        let (head, platform) = match lower.split_once('-') {
            Some((head, rest)) => (head.to_string(), rest.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>()),
            None => (lower.clone(), String::new()),
        };
        let (family, version) = if let Some(v) = head.strip_prefix("netstandard") {
            ("netstandard", v.to_string())
        } else if let Some(v) = head.strip_prefix("netcoreapp") {
            ("netcoreapp", v.to_string())
        } else if let Some(v) = head.strip_prefix("net") {
            // net48 / net472 are .NET Framework; net5.0+ always contain a dot.
            if v.contains('.') { ("net", v.to_string()) } else { ("netframework", v.chars().map(String::from).collect::<Vec<_>>().join(".")) }
        } else {
            ("", String::new())
        };
        let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        Self {
            moniker: moniker.to_string(),
            family: if family.is_empty() { head } else { family.to_string() },
            major: parts.next().unwrap_or(0),
            minor: parts.next().unwrap_or(0),
            platform,
        }
    }

    /// The .NET major version needed to build this framework, when it is modern .NET.
    pub fn required_major(&self) -> Option<u32> {
        (self.family == "net" && self.major >= 5).then_some(self.major)
    }

    pub fn display_version(&self) -> String {
        match self.family.as_str() {
            "net" => format!(".NET {}", self.major),
            "netstandard" => format!(".NET Standard {}.{}", self.major, self.minor),
            "netcoreapp" => format!(".NET Core {}.{}", self.major, self.minor),
            "netframework" => format!(".NET Framework {}.{}", self.major, self.minor),
            _ => self.moniker.clone(),
        }
    }

    pub fn platform_display(&self) -> &str {
        match self.platform.as_str() {
            "android" => "Android",
            "ios" => "iOS",
            "maccatalyst" => "Mac Catalyst",
            "macos" => "macOS",
            "windows" => "Windows",
            "tizen" => "Tizen",
            "browser" => "Browser",
            other => other,
        }
    }
}

/// Whether a path given to NextIDE opens as the solution (a solution, a project, a manifest
/// such as Cargo.toml) rather than as a file in a tab.
pub fn opens_as_solution(path: &Path) -> bool {
    matches!(extension(path).as_str(), "sln" | "slnx") || is_project_file(path) || manifest_toolchain(path).is_some()
}

pub fn is_project_file(path: &Path) -> bool {
    matches!(extension(path).as_str(), "csproj" | "fsproj" | "vbproj")
}

pub fn is_solution_file(path: &Path) -> bool {
    matches!(extension(path).as_str(), "sln" | "slnx")
}

/// The project file of another ecosystem: Cargo.toml, go.mod, package.json, CMakeLists.txt,
/// pyproject.toml (or setup.py, Pipfile, requirements.txt).
pub fn manifest_toolchain(path: &Path) -> Option<Toolchain> {
    match path.file_name()?.to_str()? {
        "Cargo.toml" => Some(Toolchain::Rust),
        "go.mod" => Some(Toolchain::Go),
        "package.json" => Some(Toolchain::Node),
        "CMakeLists.txt" => Some(Toolchain::Cpp),
        name if python_manifest_rank(name).is_some() => Some(Toolchain::Python),
        _ => None,
    }
}

/// Python projects can have several of these: the first one names the project.
fn python_manifest_rank(name: &str) -> Option<usize> {
    ["pyproject.toml", "setup.py", "Pipfile", "requirements.txt"].iter().position(|n| *n == name)
}

/// The script a Python project starts with, relative to its folder.
pub fn python_entry(dir: &Path) -> Option<String> {
    ["manage.py", "main.py", "app.py", "run.py", "__main__.py", "src/main.py", "src/app.py"].iter().find(|f| dir.join(f).is_file()).map(|f| f.to_string())
}

/// Quoted strings of the TOML array `key = [ … ]` in `section` (one level, enough for
/// `[project] dependencies`).
fn toml_array(text: &str, section: &str, key: &str) -> Vec<String> {
    let mut current = String::new();
    let mut collecting = false;
    let mut items = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !collecting && trimmed.starts_with('[') && !trimmed.starts_with("[[") && trimmed.ends_with(']') {
            current = trimmed.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            continue;
        }
        if !collecting && current == section {
            if let Some((k, value)) = trimmed.split_once('=') {
                if k.trim() == key && value.trim_start().starts_with('[') {
                    collecting = true;
                }
            }
        }
        if collecting {
            for part in trimmed.split(['"', '\'']).skip(1).step_by(2) {
                if !part.is_empty() {
                    items.push(part.to_string());
                }
            }
            // The array ends at a `]` outside the strings (`"uvicorn[standard]"` is one).
            let outside: String = trimmed.split(['"', '\'']).step_by(2).collect();
            if outside.contains(']') {
                collecting = false;
            }
        }
    }
    items
}

/// A value `key = "…"` of a TOML section.
fn toml_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            current = line.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            continue;
        }
        if current == section {
            if let Some((k, value)) = line.split_once('=') {
                if k.trim() == key {
                    return Some(value.trim().trim_matches(|c| c == '"' || c == '\'').to_string());
                }
            }
        }
    }
    None
}

/// `requests>=2.31 ; python_version > "3.8"` → ("requests", Some(">=2.31")).
fn python_requirement(line: &str) -> Option<PackageRef> {
    let line = line.split(['#', ';']).next()?.trim();
    if line.is_empty() || line.starts_with('-') || line.contains("://") {
        return None;
    }
    let split = line.find(|c: char| matches!(c, '=' | '<' | '>' | '~' | '!' | '[' | ' ' | '(')).unwrap_or(line.len());
    let id = line[..split].trim().to_string();
    let rest = line[split..].trim();
    let rest = if rest.starts_with('[') { rest.split_once(']').map(|(_, r)| r.trim()).unwrap_or("") } else { rest };
    (!id.is_empty()).then(|| PackageRef { id, version: (!rest.is_empty()).then(|| rest.trim_matches(|c| c == '(' || c == ')').to_string()) })
}

/// Reads a Cargo.toml, go.mod, package.json or CMakeLists.txt.
pub fn read_manifest(path: &Path, solution_folder: &str) -> Project {
    let toolchain = manifest_toolchain(path).unwrap_or(Toolchain::Cpp);
    let dir = path.parent().unwrap_or(Path::new("."));
    let folder_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("project").to_string();
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut project = Project {
        name: folder_name.clone(),
        path: path.to_path_buf(),
        sdk: toolchain.short().to_string(),
        target_frameworks: vec![],
        output_type: "Library".into(),
        kind: ProjectKind::Native(toolchain),
        packages: vec![],
        project_refs: vec![],
        solution_folder: solution_folder.to_string(),
        load_error: None,
    };
    let exe = |runnable: bool| if runnable { "Exe".to_string() } else { "Library".to_string() };
    match toolchain {
        Toolchain::Rust => {
            let mut section = String::new();
            let mut has_package = false;
            let mut edition = None;
            let mut bins = false;
            for line in text.lines().map(str::trim) {
                if line.starts_with('[') {
                    section = line.trim_matches(|c| c == '[' || c == ']').trim().to_string();
                    has_package |= section == "package";
                    bins |= section == "bin";
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else { continue };
                let value = value.trim().trim_matches('"').to_string();
                if section == "package" {
                    match key.trim() {
                        "name" => project.name = value,
                        "edition" => edition = Some(value),
                        _ => {}
                    }
                }
            }
            if !has_package && text.contains("[workspace]") {
                project.sdk = "Cargo workspace".into();
            } else {
                project.sdk = edition.map(|e| format!("Rust {e}")).unwrap_or_else(|| "Rust".into());
                project.output_type = exe(bins || dir.join("src").join("main.rs").is_file() || dir.join("src").join("bin").is_dir());
            }
        }
        Toolchain::Go => {
            for line in text.lines().map(str::trim) {
                if let Some(module) = line.strip_prefix("module ") {
                    project.name = module.trim().trim_matches('"').rsplit('/').next().unwrap_or(&folder_name).to_string();
                } else if let Some(version) = line.strip_prefix("go ") {
                    project.sdk = format!("Go {}", version.trim());
                }
            }
            let has_main = std::fs::read_dir(dir)
                .map(|entries| {
                    entries.flatten().take(200).any(|e| {
                        let path = e.path();
                        path.extension().map(|x| x == "go").unwrap_or(false)
                            && std::fs::read_to_string(&path).map(|t| t.lines().any(|l| l.trim() == "package main")).unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            project.output_type = exe(has_main);
        }
        Toolchain::Node => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(json) => {
                if let Some(name) = json.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()) {
                    project.name = name.to_string();
                }
                let has_dependency = |name: &str| ["dependencies", "devDependencies"].iter().any(|key| json.get(key).and_then(|d| d.get(name)).is_some());
                project.sdk = [
                    ("next", "Next.js"),
                    ("nuxt", "Nuxt"),
                    ("@angular/core", "Angular"),
                    ("svelte", "Svelte"),
                    ("vue", "Vue"),
                    ("react", "React"),
                    ("electron", "Electron"),
                    ("express", "Express"),
                    ("vite", "Vite"),
                    ("typescript", "TypeScript"),
                ]
                .iter()
                .find(|(package, _)| has_dependency(package))
                .map(|(_, label)| label.to_string())
                .unwrap_or_else(|| "Node.js".into());
                let script = |name: &str| json.get("scripts").and_then(|s| s.get(name)).is_some();
                project.output_type = exe(script("start") || script("dev") || script("serve") || json.get("main").is_some());
                for key in ["dependencies", "devDependencies"] {
                    if let Some(map) = json.get(key).and_then(|d| d.as_object()) {
                        project.packages.extend(map.iter().map(|(id, v)| PackageRef { id: id.clone(), version: v.as_str().map(str::to_string) }));
                    }
                }
            }
            Err(e) => project.load_error = Some(format!("package.json: {e}")),
        },
        Toolchain::Cpp => {
            let lower = text.to_ascii_lowercase();
            let name = regex::Regex::new(r"(?i)\bproject\s*\(\s*([A-Za-z0-9_.+-]+)").ok().and_then(|r| r.captures(&text).map(|c| c[1].to_string()));
            if let Some(name) = name {
                project.name = name;
            }
            project.sdk = "CMake".into();
            project.output_type = exe(lower.contains("add_executable"));
        }
        Toolchain::Python => {
            let pyproject = std::fs::read_to_string(dir.join("pyproject.toml")).unwrap_or_default();
            if let Some(name) = toml_value(&pyproject, "project", "name").or_else(|| toml_value(&pyproject, "tool.poetry", "name")).filter(|n| !n.is_empty()) {
                project.name = name;
            }
            let mut requirements: Vec<PackageRef> = toml_array(&pyproject, "project", "dependencies").iter().filter_map(|d| python_requirement(d)).collect();
            for (section, skip) in [("tool.poetry.dependencies", "python")] {
                let mut current = String::new();
                for line in pyproject.lines().map(str::trim) {
                    if line.starts_with('[') {
                        current = line.trim_matches(|c| c == '[' || c == ']').to_string();
                    } else if current == section {
                        if let Some((key, value)) = line.split_once('=') {
                            let key = key.trim().trim_matches('"');
                            if key != skip && !key.is_empty() {
                                requirements.push(PackageRef { id: key.to_string(), version: Some(value.trim().trim_matches('"').to_string()) });
                            }
                        }
                    }
                }
            }
            if let Ok(text) = std::fs::read_to_string(dir.join("requirements.txt")) {
                requirements.extend(text.lines().filter_map(python_requirement));
            }
            requirements.dedup_by(|a, b| a.id.eq_ignore_ascii_case(&b.id));
            let has = |name: &str| requirements.iter().any(|p| p.id.eq_ignore_ascii_case(name));
            let framework = [("django", "Django"), ("fastapi", "FastAPI"), ("flask", "Flask"), ("streamlit", "Streamlit"), ("pytest", "")].iter().find(|(id, label)| !label.is_empty() && has(id)).map(|(_, label)| *label);
            let version = toml_value(&pyproject, "project", "requires-python").map(|v| format!("Python {v}"));
            project.sdk = match (framework, version) {
                (Some(framework), _) => framework.to_string(),
                (None, Some(version)) => version,
                (None, None) => "Python".into(),
            };
            project.output_type = exe(python_entry(dir).is_some() || pyproject.contains("[project.scripts]"));
            project.packages = requirements;
        }
    }
    project
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn resolve(base: &Path, relative: &str) -> PathBuf {
    let normalized = relative.replace('\\', std::path::MAIN_SEPARATOR_STR).replace('/', std::path::MAIN_SEPARATOR_STR);
    normalize(&base.join(normalized))
}

/// Lexically removes `.` and `..` components (the file may not exist yet).
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Reads an SDK-style project file.
pub fn read_project(path: &Path, solution_folder: &str) -> Project {
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("project").to_string();
    let failed = |error: String| Project {
        name: name.clone(),
        path: path.to_path_buf(),
        sdk: String::new(),
        target_frameworks: vec![],
        output_type: "Library".into(),
        kind: ProjectKind::Other,
        packages: vec![],
        project_refs: vec![],
        solution_folder: solution_folder.to_string(),
        load_error: Some(error),
    };

    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => return failed(e.to_string()),
    };
    let document = match roxmltree::Document::parse(&text) {
        Ok(document) => document,
        Err(e) => return failed(e.to_string()),
    };
    let root = document.root_element();
    let elements = |name: &'static str| root.descendants().filter(move |n| n.is_element() && n.tag_name().name() == name);
    let property = |name: &'static str| -> Option<String> {
        elements(name)
            .filter(|n| n.parent().map(|p| p.tag_name().name() == "PropertyGroup").unwrap_or(false))
            .filter_map(|n| n.text().map(|t| t.trim().to_string()))
            .filter(|t| !t.is_empty())
            .last()
    };
    let is_true = |value: Option<String>| value.map(|v| v.eq_ignore_ascii_case("true")).unwrap_or(false);

    let sdk = root
        .attribute("Sdk")
        .map(str::to_string)
        .or_else(|| elements("Sdk").find_map(|n| n.attribute("Name").map(str::to_string)))
        .or_else(|| elements("Import").find_map(|n| n.attribute("Sdk").map(str::to_string)))
        .unwrap_or_default();

    // Multi-targeted projects often append to TargetFrameworks conditionally
    // (MAUI: "$(TargetFrameworks);net10.0-windows10.0.19041.0"), so collect every occurrence.
    let mut frameworks: Vec<String> = Vec::new();
    for node in elements("TargetFrameworks") {
        for tfm in node.text().unwrap_or("").split(';').map(str::trim) {
            if !tfm.is_empty() && !tfm.starts_with("$(") && !frameworks.iter().any(|f| f.eq_ignore_ascii_case(tfm)) {
                frameworks.push(tfm.to_string());
            }
        }
    }
    if frameworks.is_empty() {
        if let Some(single) = property("TargetFramework") {
            frameworks.push(single);
        }
    }

    let packages: Vec<PackageRef> = elements("PackageReference")
        .filter_map(|n| {
            let id = n.attribute("Include").or(n.attribute("Update"))?.to_string();
            let version = n
                .attribute("Version")
                .map(str::to_string)
                .or_else(|| n.children().find(|c| c.tag_name().name() == "Version").and_then(|c| c.text()).map(str::to_string));
            Some(PackageRef { id, version })
        })
        .collect();

    let dir = path.parent().unwrap_or(Path::new("."));
    let project_refs: Vec<PathBuf> =
        elements("ProjectReference").filter_map(|n| n.attribute("Include")).map(|include| resolve(dir, include)).collect();

    let output_type = property("OutputType").unwrap_or_else(|| "Library".into());
    let is_exe = output_type.eq_ignore_ascii_case("Exe") || output_type.eq_ignore_ascii_case("WinExe");
    let has = |prefix: &str| packages.iter().any(|p| p.id.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()));
    let sdk_lower = sdk.to_ascii_lowercase();

    let mut kind = if is_true(property("UseMaui")) {
        if sdk_lower.contains("razor") || has("Microsoft.AspNetCore.Components.WebView.Maui") { ProjectKind::MauiBlazor } else { ProjectKind::Maui }
    } else if sdk_lower.contains("blazorwebassembly") {
        ProjectKind::BlazorWebAssembly
    } else if has("Microsoft.NET.Test.Sdk") || has("xunit") || has("NUnit") || has("MSTest") || is_true(property("IsTestProject")) {
        ProjectKind::Test
    } else if sdk_lower.contains("microsoft.net.sdk.web") {
        ProjectKind::AspNetCore
    } else if sdk_lower.contains("microsoft.net.sdk.razor") {
        ProjectKind::Blazor
    } else if sdk_lower.contains("microsoft.net.sdk.worker") {
        ProjectKind::Worker
    } else if is_true(property("UseWPF")) || is_true(property("UseWindowsForms")) || has("Avalonia") {
        if is_exe { ProjectKind::Desktop } else { ProjectKind::Library }
    } else if is_exe {
        ProjectKind::Console
    } else if sdk.is_empty() {
        ProjectKind::Other
    } else {
        ProjectKind::Library
    };

    // Web projects that contain Razor components are shown as Blazor apps.
    if kind == ProjectKind::AspNetCore && (dir.join("Components").is_dir() || dir.join("App.razor").is_file()) {
        kind = ProjectKind::Blazor;
    }

    Project {
        name,
        path: path.to_path_buf(),
        sdk,
        target_frameworks: frameworks,
        output_type,
        kind,
        packages,
        project_refs,
        solution_folder: solution_folder.to_string(),
        load_error: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolutionSource {
    SolutionFile,
    ProjectFile,
    Folder,
}

/// A loaded solution: a .sln / .slnx file, a single project, or a plain folder.
#[derive(Debug, Clone)]
pub struct Solution {
    pub name: String,
    /// The file or folder the user opened; the identity of the solution.
    pub path: PathBuf,
    pub root: PathBuf,
    pub source: SolutionSource,
    pub projects: Vec<Project>,
}

impl Solution {
    /// Opens a .sln, .slnx, project file or folder.
    pub fn load(path: &Path) -> Res<Self> {
        let path = std::path::absolute(path).map_err(err)?;
        if path.is_dir() {
            return Self::load_folder(&path);
        }
        if !path.is_file() {
            return Err(format!("'{}' does not exist.", path.display()));
        }
        match extension(&path).as_str() {
            "sln" => Self::load_sln(&path),
            "slnx" => Self::load_slnx(&path),
            _ if manifest_toolchain(&path).is_some() => Self::load_folder(path.parent().unwrap_or(Path::new("."))),
            _ if is_project_file(&path) => {
                let project = read_project(&path, "");
                Ok(Self {
                    name: project.name.clone(),
                    root: project.dir().to_path_buf(),
                    path,
                    source: SolutionSource::ProjectFile,
                    projects: vec![project],
                })
            }
            _ => Err(format!("'{}' is not a solution or project file.", path.display())),
        }
    }

    /// The file or folder to hand to `dotnet build`.
    pub fn build_target(&self) -> &Path {
        &self.path
    }

    pub fn project_for_file(&self, file: &Path) -> Option<&Project> {
        self.projects.iter().filter(|p| file.starts_with(p.dir())).max_by_key(|p| p.dir().as_os_str().len())
    }

    fn load_folder(dir: &Path) -> Res<Self> {
        // A folder containing exactly one solution opens that solution, like `dotnet build` does.
        let solutions: Vec<PathBuf> = std::fs::read_dir(dir)
            .map_err(err)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_solution_file(p))
            .collect();
        if solutions.len() == 1 {
            return Self::load(&solutions[0]);
        }

        let mut files = Vec::new();
        let mut manifests: Vec<PathBuf> = Vec::new();
        let mut pending = vec![(dir.to_path_buf(), 0)];
        while let Some((current, depth)) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if path.is_dir() {
                    if depth < 6 && !is_ignored_dir(&name) && !name.starts_with('.') && !name.starts_with("cmake-build-") {
                        pending.push((path, depth + 1));
                    }
                } else if is_project_file(&path) {
                    files.push(path);
                } else if manifest_toolchain(&path).is_some() {
                    manifests.push(path);
                }
            }
        }
        // CMake projects are trees of CMakeLists.txt, and a Python project has several files
        // (pyproject.toml, requirements.txt, docs/requirements.txt…): only the top-most is a project.
        let rank = |p: &PathBuf| p.file_name().and_then(|n| n.to_str()).and_then(python_manifest_rank).unwrap_or(0);
        manifests.sort_by_key(|p| (p.components().count(), rank(p)));
        let mut kept: Vec<PathBuf> = Vec::new();
        for manifest in manifests {
            let toolchain = manifest_toolchain(&manifest);
            let nested = matches!(toolchain, Some(Toolchain::Cpp | Toolchain::Python))
                && kept.iter().any(|k| manifest_toolchain(k) == toolchain && manifest.starts_with(k.parent().unwrap_or(Path::new("/"))));
            if !nested {
                kept.push(manifest);
            }
        }
        let mut projects: Vec<Project> = files.iter().map(|f| read_project(f, "")).chain(kept.iter().map(|m| read_manifest(m, ""))).collect();
        projects.sort_by_key(|p| p.name.to_ascii_lowercase());
        Ok(Self {
            name: dir.file_name().and_then(|n| n.to_str()).unwrap_or("folder").to_string(),
            path: dir.to_path_buf(),
            root: dir.to_path_buf(),
            source: SolutionSource::Folder,
            projects,
        })
    }

    fn load_sln(file: &Path) -> Res<Self> {
        const FOLDER_TYPE: &str = "2150E333-8FDC-42A3-9474-1A3956D46DE8";
        let dir = file.parent().unwrap_or(Path::new("."));
        let text = std::fs::read_to_string(file).map_err(err)?;
        let project_line = regex::Regex::new(r#"^Project\("\{([^}]+)\}"\)\s*=\s*"([^"]*)"\s*,\s*"([^"]*)"\s*,\s*"\{([^}]+)\}""#).unwrap();
        let nested_line = regex::Regex::new(r"^\{([^}]+)\}\s*=\s*\{([^}]+)\}").unwrap();

        let mut entries: Vec<(String, String, String, String)> = Vec::new(); // type, name, path, id
        let mut parents: std::collections::HashMap<String, String> = Default::default();
        let mut in_nested = false;
        for line in text.lines().map(str::trim) {
            if let Some(c) = project_line.captures(line) {
                entries.push((c[1].to_uppercase(), c[2].to_string(), c[3].to_string(), c[4].to_uppercase()));
            } else if line.starts_with("GlobalSection(NestedProjects)") {
                in_nested = true;
            } else if line.starts_with("EndGlobalSection") {
                in_nested = false;
            } else if in_nested {
                if let Some(c) = nested_line.captures(line) {
                    parents.insert(c[1].to_uppercase(), c[2].to_uppercase());
                }
            }
        }

        let folder_names: std::collections::HashMap<&str, &str> =
            entries.iter().filter(|e| e.0 == FOLDER_TYPE).map(|e| (e.3.as_str(), e.1.as_str())).collect();
        let folder_path = |id: &str| {
            let mut parts = Vec::new();
            let mut current = id.to_string();
            for _ in 0..32 {
                let Some(parent) = parents.get(&current) else { break };
                if let Some(name) = folder_names.get(parent.as_str()) {
                    parts.insert(0, *name);
                }
                current = parent.clone();
            }
            parts.join("/")
        };

        let projects = entries
            .iter()
            .filter(|e| e.0 != FOLDER_TYPE)
            .map(|e| (resolve(dir, &e.2), folder_path(&e.3)))
            .filter(|(path, _)| is_project_file(path))
            .map(|(path, folder)| read_project(&path, &folder))
            .collect();

        Ok(Self {
            name: file.file_stem().and_then(|s| s.to_str()).unwrap_or("solution").to_string(),
            path: file.to_path_buf(),
            root: dir.to_path_buf(),
            source: SolutionSource::SolutionFile,
            projects,
        })
    }

    fn load_slnx(file: &Path) -> Res<Self> {
        let dir = file.parent().unwrap_or(Path::new("."));
        let text = std::fs::read_to_string(file).map_err(err)?;
        let document = roxmltree::Document::parse(&text).map_err(|e| format!("Invalid .slnx file: {e}"))?;
        let projects = document
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Project")
            .filter_map(|n| {
                let relative = n.attribute("Path")?;
                let folder = n
                    .parent()
                    .filter(|p| p.tag_name().name() == "Folder")
                    .and_then(|p| p.attribute("Name"))
                    .unwrap_or("")
                    .trim_matches('/');
                Some(read_project(&resolve(dir, relative), folder))
            })
            .collect();
        Ok(Self {
            name: file.file_stem().and_then(|s| s.to_str()).unwrap_or("solution").to_string(),
            path: file.to_path_buf(),
            root: dir.to_path_buf(),
            source: SolutionSource::SolutionFile,
            projects,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    const CONSOLE: &str = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>"#;
    const LIBRARY: &str = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>"#;

    #[test]
    fn target_frameworks_are_parsed() {
        let cases = [
            ("net8.0", "net", 8, "", Some(8)),
            ("net11.0", "net", 11, "", Some(11)),
            ("net10.0-android", "net", 10, "android", Some(10)),
            ("net9.0-windows10.0.19041.0", "net", 9, "windows", Some(9)),
            ("netstandard2.0", "netstandard", 2, "", None),
            ("net48", "netframework", 4, "", None),
        ];
        for (moniker, family, major, platform, required) in cases {
            let tfm = TargetFramework::parse(moniker);
            assert_eq!((tfm.family.as_str(), tfm.major, tfm.platform.as_str(), tfm.required_major()), (family, major, platform, required), "{moniker}");
        }
    }

    #[test]
    fn project_kinds_are_detected() {
        let dir = TempDir::new();
        let web = dir.file("Web/Web.csproj", r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup><TargetFramework>net9.0</TargetFramework></PropertyGroup></Project>"#);
        let blazor = dir.file("Blazor/Blazor.csproj", r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>"#);
        dir.file("Blazor/Components/App.razor", "<h1>Hi</h1>");
        let wasm = dir.file("Wasm/Wasm.csproj", r#"<Project Sdk="Microsoft.NET.Sdk.BlazorWebAssembly"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>"#);
        let maui = dir.file(
            "Mobile/Mobile.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
              <PropertyGroup>
                <TargetFrameworks>net10.0-android;net10.0-ios;net10.0-maccatalyst</TargetFrameworks>
                <TargetFrameworks Condition="$([MSBuild]::IsOSPlatform('windows'))">$(TargetFrameworks);net10.0-windows10.0.19041.0</TargetFrameworks>
                <OutputType>Exe</OutputType>
                <UseMaui>true</UseMaui>
              </PropertyGroup>
            </Project>"#,
        );
        let tests = dir.file(
            "Tests/Tests.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
              <PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>
              <ItemGroup>
                <PackageReference Include="xunit" Version="2.9.3" />
                <ProjectReference Include="..\Web\Web.csproj" />
              </ItemGroup>
            </Project>"#,
        );
        let console = dir.file("Cli/Cli.csproj", CONSOLE);

        assert_eq!(read_project(&web, "").kind, ProjectKind::AspNetCore);
        assert_eq!(read_project(&blazor, "").kind, ProjectKind::Blazor);
        assert_eq!(read_project(&wasm, "").kind, ProjectKind::BlazorWebAssembly);
        assert_eq!(read_project(&console, "").kind, ProjectKind::Console);

        let mobile = read_project(&maui, "");
        assert_eq!(mobile.kind, ProjectKind::Maui);
        assert_eq!(mobile.target_frameworks, ["net10.0-android", "net10.0-ios", "net10.0-maccatalyst", "net10.0-windows10.0.19041.0"]);
        assert_eq!(mobile.framework_display(), ".NET 10 · Android, iOS, Mac Catalyst, Windows");

        let test = read_project(&tests, "");
        assert_eq!(test.kind, ProjectKind::Test);
        assert_eq!(test.packages, [PackageRef { id: "xunit".into(), version: Some("2.9.3".into()) }]);
        assert_eq!(test.project_refs, [web]);
    }

    #[test]
    fn sln_files_are_parsed_with_solution_folders() {
        let dir = TempDir::new();
        dir.file("src/App/App.csproj", CONSOLE);
        dir.file("src/Lib/Lib.csproj", LIBRARY);
        let sln = dir.file(
            "Demo.sln",
            r#"Microsoft Visual Studio Solution File, Format Version 12.00
Project("{2150E333-8FDC-42A3-9474-1A3956D46DE8}") = "src", "src", "{11111111-1111-1111-1111-111111111111}"
EndProject
Project("{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}") = "App", "src\App\App.csproj", "{22222222-2222-2222-2222-222222222222}"
EndProject
Project("{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}") = "Lib", "src\Lib\Lib.csproj", "{33333333-3333-3333-3333-333333333333}"
EndProject
Global
	GlobalSection(NestedProjects) = preSolution
		{22222222-2222-2222-2222-222222222222} = {11111111-1111-1111-1111-111111111111}
	EndGlobalSection
EndGlobal
"#,
        );
        let solution = Solution::load(&sln).unwrap();
        assert_eq!(solution.name, "Demo");
        assert_eq!(solution.projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["App", "Lib"]);
        assert_eq!(solution.projects[0].solution_folder, "src");
        assert_eq!(solution.projects[1].solution_folder, "");
        assert_eq!(solution.projects[0].kind, ProjectKind::Console);
        assert_eq!(solution.project_for_file(&dir.0.join("src/App/Program.cs")).map(|p| p.name.as_str()), Some("App"));
    }

    #[test]
    fn slnx_files_and_folders_are_supported() {
        let dir = TempDir::new();
        dir.file("src/App/App.csproj", CONSOLE);
        dir.file("tests/App.Tests/App.Tests.csproj", LIBRARY);
        let slnx = dir.file(
            "Demo.slnx",
            r#"<Solution><Folder Name="/tests/"><Project Path="tests/App.Tests/App.Tests.csproj" /></Folder><Project Path="src/App/App.csproj" /></Solution>"#,
        );
        let solution = Solution::load(&slnx).unwrap();
        assert_eq!(solution.projects.len(), 2);
        assert_eq!(solution.projects.iter().find(|p| p.name == "App.Tests").unwrap().solution_folder, "tests");

        // Opening the folder that contains a single solution opens that solution.
        assert_eq!(Solution::load(&dir.0).unwrap().path, slnx);

        // Without a solution the projects are discovered (bin/obj excluded).
        std::fs::remove_file(&slnx).unwrap();
        dir.file("src/App/obj/Fake.csproj", "<Project/>");
        let folder = Solution::load(&dir.0).unwrap();
        assert_eq!(folder.source, SolutionSource::Folder);
        assert_eq!(folder.projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["App", "App.Tests"]);
    }
}
