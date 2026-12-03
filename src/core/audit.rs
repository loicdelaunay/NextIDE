//! Known vulnerabilities of the packages a project uses: NuGet (project.assets.json or the
//! project file), crates.io (Cargo.lock), Go modules (go.mod) and npm (package-lock.json),
//! checked against OSV (https://osv.dev), which gathers the CVEs, the GitHub advisories,
//! RustSec and the Go vulnerability database.

use super::project::{Project, ProjectKind};
use super::toolchain::Toolchain;
use super::{Res, err};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const OSV: &str = "https://api.osv.dev/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ecosystem {
    NuGet,
    Crates,
    Go,
    Npm,
    PyPI,
}

impl Ecosystem {
    /// The name OSV uses.
    pub fn osv(self) -> &'static str {
        match self {
            Ecosystem::NuGet => "NuGet",
            Ecosystem::Crates => "crates.io",
            Ecosystem::Go => "Go",
            Ecosystem::Npm => "npm",
            Ecosystem::PyPI => "PyPI",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Ecosystem::NuGet => "NuGet",
            Ecosystem::Crates => "crates.io",
            Ecosystem::Go => "Go module",
            Ecosystem::Npm => "npm",
            Ecosystem::PyPI => "PyPI",
        }
    }

    /// Package names compare without case on NuGet (and npm names are lower-case anyway).
    fn same_name(self, a: &str, b: &str) -> bool {
        match self {
            Ecosystem::NuGet | Ecosystem::Npm => a.eq_ignore_ascii_case(b),
            // PEP 503: case, `-`, `_` and `.` do not matter.
            Ecosystem::PyPI => normalize_python_name(a) == normalize_python_name(b),
            _ => a == b,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Dependency {
    pub ecosystem: Ecosystem,
    pub name: String,
    pub version: String,
    /// Declared by the project itself (else brought in by another package).
    pub direct: bool,
    /// The project file (.csproj, Cargo.toml, go.mod, package.json).
    pub project: PathBuf,
    /// Where the package is declared, 1-based line (0: not declared there, a transitive one).
    pub manifest: PathBuf,
    pub line: usize,
}

/// The packages of a project, and what kept the list incomplete.
#[derive(Debug, Clone, Default)]
pub struct Inventory {
    pub dependencies: Vec<Dependency>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    Unknown,
}

impl Severity {
    pub const ALL: [Severity; 5] = [Severity::Critical, Severity::High, Severity::Medium, Severity::Low, Severity::Unknown];

    pub fn label(self) -> &'static str {
        match self {
            Severity::Critical => "Critical",
            Severity::High => "High",
            Severity::Medium => "Medium",
            Severity::Low => "Low",
            Severity::Unknown => "Unrated",
        }
    }

    pub fn from_text(text: &str) -> Option<Self> {
        match text.trim().to_ascii_uppercase().as_str() {
            "CRITICAL" => Some(Severity::Critical),
            "HIGH" => Some(Severity::High),
            "MODERATE" | "MEDIUM" => Some(Severity::Medium),
            "LOW" | "INFO" | "INFORMATIONAL" => Some(Severity::Low),
            _ => None,
        }
    }

    /// CVSS rating scale.
    pub fn from_score(score: f32) -> Self {
        match score {
            s if s >= 9.0 => Severity::Critical,
            s if s >= 7.0 => Severity::High,
            s if s >= 4.0 => Severity::Medium,
            s if s > 0.0 => Severity::Low,
            _ => Severity::Unknown,
        }
    }
}

/// The versions of one package an advisory is about.
#[derive(Debug, Clone, PartialEq)]
struct Affected {
    ecosystem: String,
    name: String,
    fixed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Advisory {
    pub id: String,
    pub aliases: Vec<String>,
    pub summary: String,
    pub details: String,
    pub severity: Severity,
    /// CVSS v3 base score, when the advisory has a vector.
    pub score: Option<f32>,
    pub vector: Option<String>,
    pub published: String,
    pub references: Vec<String>,
    affected: Vec<Affected>,
}

impl Advisory {
    /// The CVE identifier, when the advisory has one.
    pub fn cve(&self) -> Option<&str> {
        std::iter::once(&self.id).chain(&self.aliases).map(String::as_str).find(|a| a.starts_with("CVE-"))
    }

    /// One line: the summary, else the start of the details.
    pub fn title(&self) -> String {
        if !self.summary.trim().is_empty() {
            return self.summary.trim().to_string();
        }
        let first = self.details.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        let mut title: String = first.chars().take(140).collect();
        if first.chars().count() > 140 {
            title.push('…');
        }
        title
    }

    /// The first version that fixes it for this package, above the one in use.
    pub fn fixed_for(&self, dependency: &Dependency) -> Option<String> {
        let mut fixed: Vec<&String> = self
            .affected
            .iter()
            .filter(|a| a.ecosystem.eq_ignore_ascii_case(dependency.ecosystem.osv()) && dependency.ecosystem.same_name(&a.name, &dependency.name))
            .flat_map(|a| &a.fixed)
            .collect();
        fixed.sort_by(|a, b| compare_versions(a, b));
        fixed.dedup();
        fixed.iter().find(|f| compare_versions(f, &dependency.version) == Ordering::Greater).or(fixed.last()).map(|f| f.to_string())
    }

    /// Reads an OSV record (`GET /v1/vulns/{id}`).
    pub fn from_osv(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let aliases = value.get("aliases").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let mut vector = None;
        let mut score = None;
        for entry in value.get("severity").and_then(Value::as_array).into_iter().flatten() {
            let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
            let text = entry.get("score").and_then(Value::as_str).unwrap_or("");
            if kind == "CVSS_V3" {
                if let Some(value) = cvss3_score(text) {
                    score = Some(value);
                    vector = Some(text.to_string());
                }
            } else if vector.is_none() && !text.is_empty() {
                vector = Some(text.to_string());
            }
        }
        // The rating of the source database (GitHub: database_specific.severity), else the
        // CVSS score, else what an affected package says.
        let rated = value.pointer("/database_specific/severity").and_then(Value::as_str).and_then(Severity::from_text);
        let ecosystem_rated = value.get("affected").and_then(Value::as_array).into_iter().flatten().find_map(|a| {
            a.pointer("/ecosystem_specific/severity").or_else(|| a.pointer("/database_specific/severity")).and_then(Value::as_str).and_then(Severity::from_text)
        });
        let severity = rated.or(score.map(Severity::from_score)).or(ecosystem_rated).unwrap_or(Severity::Unknown);
        let affected = value
            .get("affected")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|a| Affected {
                ecosystem: a.pointer("/package/ecosystem").and_then(Value::as_str).unwrap_or("").to_string(),
                name: a.pointer("/package/name").and_then(Value::as_str).unwrap_or("").to_string(),
                fixed: a
                    .get("ranges")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|r| r.get("type").and_then(Value::as_str) != Some("GIT"))
                    .flat_map(|r| r.get("events").and_then(Value::as_array).into_iter().flatten())
                    .filter_map(|e| e.get("fixed").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect(),
            })
            .collect();
        let references = value.get("references").and_then(Value::as_array).into_iter().flatten().filter_map(|r| r.get("url").and_then(Value::as_str)).map(str::to_string).collect();
        Some(Advisory { id, aliases, summary: text("summary"), details: text("details"), severity, score, vector, published: text("published"), references, affected })
    }
}

/// A package in use that an advisory is about.
#[derive(Debug, Clone, PartialEq)]
pub struct Vulnerability {
    pub dependency: Dependency,
    pub advisory: Arc<Advisory>,
    pub fixed: Option<String>,
}

// --------------------------------------------------------------------------- inventory

/// The packages of a project, direct and transitive when a lock file says which versions.
pub fn inventory(project: &Project) -> Inventory {
    let mut inventory = match project.kind {
        ProjectKind::Native(Toolchain::Rust) => cargo_inventory(project),
        ProjectKind::Native(Toolchain::Go) => go_inventory(project),
        ProjectKind::Native(Toolchain::Node) => npm_inventory(project),
        ProjectKind::Native(Toolchain::Python) => python_inventory(project),
        ProjectKind::Native(_) => Inventory::default(),
        _ => nuget_inventory(project),
    };
    // One entry per package and version; direct wins.
    let mut seen: HashMap<(Ecosystem, String, String), usize> = HashMap::new();
    let mut unique: Vec<Dependency> = Vec::new();
    for dependency in inventory.dependencies.drain(..) {
        let key = (dependency.ecosystem, dependency.name.to_ascii_lowercase(), dependency.version.clone());
        match seen.get(&key) {
            Some(&index) => {
                if dependency.direct && !unique[index].direct {
                    unique[index] = dependency;
                }
            }
            None => {
                seen.insert(key, unique.len());
                unique.push(dependency);
            }
        }
    }
    inventory.dependencies = unique;
    inventory
}

/// 1-based line of the first line containing `needle` (case-insensitive), 0 if none.
fn line_of(text: &str, needle: &str) -> usize {
    let needle = needle.to_ascii_lowercase();
    text.lines().position(|l| l.to_ascii_lowercase().contains(&needle)).map(|i| i + 1).unwrap_or(0)
}

/// A file in `dir` or one of its parents (workspaces keep the lock file at the root).
fn find_up(dir: &Path, name: &str, levels: usize) -> Option<PathBuf> {
    dir.ancestors().take(levels + 1).map(|d| d.join(name)).find(|p| p.is_file())
}

/// An exact version ("1.2.3", "[1.2.3]"), not a range or a property.
fn exact_version(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_start_matches('[').trim_end_matches(']').trim();
    (trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) && !trimmed.contains([',', '*', '$', ' '])).then(|| trimmed.to_string())
}

fn nuget_inventory(project: &Project) -> Inventory {
    let mut inventory = Inventory::default();
    let project_text = std::fs::read_to_string(&project.path).unwrap_or_default();
    let line = |name: &str| line_of(&project_text, &format!("\"{name}\""));
    let assets = project.dir().join("obj").join("project.assets.json");
    if let Some(json) = std::fs::read_to_string(&assets).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        let direct: HashSet<String> = json
            .pointer("/project/frameworks")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|frameworks| frameworks.values())
            .filter_map(|f| f.get("dependencies").and_then(Value::as_object))
            .flat_map(|d| d.keys())
            .map(|k| k.to_ascii_lowercase())
            .collect();
        for (key, library) in json.get("libraries").and_then(Value::as_object).into_iter().flatten() {
            if library.get("type").and_then(Value::as_str) != Some("package") {
                continue;
            }
            let Some((name, version)) = key.split_once('/') else { continue };
            let is_direct = direct.contains(&name.to_ascii_lowercase());
            inventory.dependencies.push(Dependency {
                ecosystem: Ecosystem::NuGet,
                name: name.to_string(),
                version: version.to_string(),
                direct: is_direct,
                project: project.path.clone(),
                manifest: project.path.clone(),
                line: if is_direct { line(name) } else { 0 },
            });
        }
        return inventory;
    }
    // Not restored yet: the versions written in the project (or Directory.Packages.props).
    let central = central_versions(project.dir());
    for package in &project.packages {
        let version = package.version.as_deref().and_then(exact_version).or_else(|| central.get(&package.id.to_ascii_lowercase()).cloned());
        if let Some(version) = version {
            inventory.dependencies.push(Dependency { ecosystem: Ecosystem::NuGet, name: package.id.clone(), version, direct: true, project: project.path.clone(), manifest: project.path.clone(), line: line(&package.id) });
        }
    }
    if !project.packages.is_empty() {
        inventory.notes.push(format!("{}: restore the project to check the packages it brings in indirectly too.", project.name));
    }
    inventory
}

/// Central package management: `<PackageVersion Include="X" Version="1.2.3" />`.
fn central_versions(dir: &Path) -> HashMap<String, String> {
    let Some(path) = find_up(dir, "Directory.Packages.props", 8) else { return HashMap::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return HashMap::new() };
    let Ok(document) = roxmltree::Document::parse(&text) else { return HashMap::new() };
    document
        .descendants()
        .filter(|n| n.has_tag_name("PackageVersion"))
        .filter_map(|n| Some((n.attribute("Include")?.to_ascii_lowercase(), exact_version(n.attribute("Version")?)?)))
        .collect()
}

fn cargo_inventory(project: &Project) -> Inventory {
    let mut inventory = Inventory::default();
    let manifest_text = std::fs::read_to_string(&project.path).unwrap_or_default();
    let direct = cargo_direct(&manifest_text);
    let Some(lock) = find_up(project.dir(), "Cargo.lock", 6) else {
        if !direct.is_empty() {
            inventory.notes.push(format!("{}: no Cargo.lock yet, build the crate once to check its packages.", project.name));
        }
        return inventory;
    };
    let text = std::fs::read_to_string(&lock).unwrap_or_default();
    for block in text.split("[[package]]").skip(1) {
        let field = |key: &str| block.lines().find_map(|l| l.trim().strip_prefix(key).map(str::trim_start).and_then(|r| r.strip_prefix('=')).map(|v| v.trim().trim_matches('"').to_string()));
        let (Some(name), Some(version)) = (field("name"), field("version")) else { continue };
        // Workspace members and git / path crates are not on crates.io.
        if !field("source").is_some_and(|s| s.contains("crates.io")) {
            continue;
        }
        let is_direct = direct.contains(&name);
        let line = if is_direct { manifest_text.lines().position(|l| cargo_key(l).as_deref() == Some(name.as_str())).map(|i| i + 1).unwrap_or(0) } else { 0 };
        inventory.dependencies.push(Dependency { ecosystem: Ecosystem::Crates, name, version, direct: is_direct, project: project.path.clone(), manifest: project.path.clone(), line });
    }
    inventory
}

/// The crate a Cargo.toml dependency line names: `serde = "1"`, `serde.workspace = true`,
/// `x = { package = "serde" }`.
fn cargo_key(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let (key, value) = trimmed.split_once('=')?;
    let key = key.trim().split('.').next()?.trim().trim_matches('"');
    if key.is_empty() || key.starts_with('#') || key.starts_with('[') {
        return None;
    }
    if let Some(position) = value.find("package") {
        let rest = &value[position + "package".len()..];
        if let Some(name) = rest.trim_start().strip_prefix('=').map(str::trim_start).and_then(|r| r.strip_prefix('"')).and_then(|r| r.split('"').next()) {
            return Some(name.to_string());
        }
    }
    Some(key.to_string())
}

fn cargo_direct(manifest: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut in_dependencies = false;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            let header = trimmed.trim_matches(['[', ']']);
            // [dependencies], [dev-dependencies], [target.'cfg(x)'.dependencies], [dependencies.serde]
            match header.split_once("dependencies.") {
                Some((_, name)) if !name.contains('.') => {
                    names.insert(name.trim_matches('"').to_string());
                    in_dependencies = false;
                }
                _ => in_dependencies = header.ends_with("dependencies"),
            }
            continue;
        }
        if in_dependencies {
            if let Some(name) = cargo_key(trimmed) {
                names.insert(name);
            }
        }
    }
    names
}

fn go_inventory(project: &Project) -> Inventory {
    let mut inventory = Inventory::default();
    let text = std::fs::read_to_string(&project.path).unwrap_or_default();
    let mut in_block = false;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        let entry = if in_block {
            if trimmed.starts_with(')') {
                in_block = false;
                continue;
            }
            trimmed
        } else if trimmed == "require (" || trimmed.starts_with("require (") {
            in_block = true;
            continue;
        } else if let Some(rest) = trimmed.strip_prefix("require ") {
            rest.trim()
        } else {
            continue;
        };
        let indirect = entry.contains("// indirect");
        let mut parts = entry.split("//").next().unwrap_or("").split_whitespace();
        let (Some(name), Some(version)) = (parts.next(), parts.next()) else { continue };
        inventory.dependencies.push(Dependency {
            ecosystem: Ecosystem::Go,
            name: name.to_string(),
            version: version.to_string(),
            direct: !indirect,
            project: project.path.clone(),
            manifest: project.path.clone(),
            line: index + 1,
        });
    }
    inventory
}

fn normalize_python_name(name: &str) -> String {
    name.to_ascii_lowercase().replace(['_', '.'], "-")
}

/// Python packages with an exact version: a lock file (uv.lock, poetry.lock, pdm.lock),
/// else the `name==version` lines of requirements.txt.
fn python_inventory(project: &Project) -> Inventory {
    let mut inventory = Inventory::default();
    let dir = project.dir();
    let direct: HashSet<String> = project.packages.iter().map(|p| normalize_python_name(&p.id)).collect();
    let manifest = if dir.join("pyproject.toml").is_file() { dir.join("pyproject.toml") } else { dir.join("requirements.txt") };
    let manifest_text = std::fs::read_to_string(&manifest).unwrap_or_default();
    let mut push = |name: &str, version: &str| {
        let is_direct = direct.contains(&normalize_python_name(name));
        inventory.dependencies.push(Dependency {
            ecosystem: Ecosystem::PyPI,
            name: name.to_string(),
            version: version.to_string(),
            direct: is_direct,
            project: project.path.clone(),
            manifest: manifest.clone(),
            line: if is_direct { line_of(&manifest_text, name) } else { 0 },
        });
    };
    let lock = ["uv.lock", "poetry.lock", "pdm.lock"].iter().map(|f| dir.join(f)).find(|p| p.is_file());
    if let Some(lock) = lock {
        // `[[package]]` tables with `name = "…"` and `version = "…"`.
        let text = std::fs::read_to_string(lock).unwrap_or_default();
        let (mut name, mut version) = (None::<String>, None::<String>);
        let mut flush = |name: &mut Option<String>, version: &mut Option<String>| {
            if let (Some(n), Some(v)) = (name.take(), version.take()) {
                push(&n, &v);
            }
        };
        for line in text.lines().map(str::trim) {
            if line == "[[package]]" {
                flush(&mut name, &mut version);
                continue;
            }
            if line.starts_with('[') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim().trim_matches('"').to_string();
                match key.trim() {
                    "name" if name.is_none() => name = Some(value),
                    "version" if version.is_none() => version = Some(value),
                    _ => {}
                }
            }
        }
        flush(&mut name, &mut version);
        return inventory;
    }
    let requirements = std::fs::read_to_string(dir.join("requirements.txt")).unwrap_or_default();
    let mut unpinned = 0;
    for line in requirements.lines() {
        let line = line.split(['#', ';']).next().unwrap_or("").trim();
        match line.split_once("==") {
            Some((name, version)) => {
                let name = name.split('[').next().unwrap_or(name).trim();
                push(name, version.trim());
            }
            None if !line.is_empty() && !line.starts_with('-') => unpinned += 1,
            None => {}
        }
    }
    if unpinned > 0 || (inventory.dependencies.is_empty() && !project.packages.is_empty()) {
        inventory.notes.push(format!("{}: only exact versions (name==1.2.3, or a uv/poetry lock file) can be checked; pip freeze > requirements.txt pins them.", project.name));
    }
    inventory
}

fn npm_inventory(project: &Project) -> Inventory {
    let mut inventory = Inventory::default();
    let manifest_text = std::fs::read_to_string(&project.path).unwrap_or_default();
    let manifest: Value = serde_json::from_str(&manifest_text).unwrap_or(Value::Null);
    let direct: HashSet<String> = ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"]
        .iter()
        .filter_map(|key| manifest.get(*key).and_then(Value::as_object))
        .flat_map(|d| d.keys().cloned())
        .collect();
    let Some(lock) = find_up(project.dir(), "package-lock.json", 3) else {
        if !direct.is_empty() {
            inventory.notes.push(format!("{}: no package-lock.json, run npm install to check its packages.", project.name));
        }
        return inventory;
    };
    let lock: Value = std::fs::read_to_string(&lock).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let mut push = |name: &str, version: &str, top_level: bool| {
        let is_direct = top_level && direct.contains(name);
        inventory.dependencies.push(Dependency {
            ecosystem: Ecosystem::Npm,
            name: name.to_string(),
            version: version.to_string(),
            direct: is_direct,
            project: project.path.clone(),
            manifest: project.path.clone(),
            line: if is_direct { line_of(&manifest_text, &format!("\"{name}\"")) } else { 0 },
        });
    };
    if let Some(packages) = lock.get("packages").and_then(Value::as_object) {
        // Lock file v2 / v3: "node_modules/a/node_modules/b": { "version": … }
        for (key, entry) in packages {
            let Some(position) = key.rfind("node_modules/") else { continue };
            if entry.get("link").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(version) = entry.get("version").and_then(Value::as_str) else { continue };
            let name = &key[position + "node_modules/".len()..];
            push(name, version, position == 0);
        }
    } else if let Some(dependencies) = lock.get("dependencies").and_then(Value::as_object) {
        // Lock file v1: nested "dependencies".
        fn walk(dependencies: &serde_json::Map<String, Value>, top_level: bool, push: &mut dyn FnMut(&str, &str, bool)) {
            for (name, entry) in dependencies {
                if let Some(version) = entry.get("version").and_then(Value::as_str).filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit())) {
                    push(name, version, top_level);
                }
                if let Some(inner) = entry.get("dependencies").and_then(Value::as_object) {
                    walk(inner, false, push);
                }
            }
        }
        walk(dependencies, true, &mut push);
    }
    inventory
}

// --------------------------------------------------------------------------------- OSV

/// Advisories already read, by id with their modification date: a new scan only fetches the
/// new or changed ones.
static CACHE: Mutex<Option<HashMap<String, (String, Arc<Advisory>)>>> = Mutex::new(None);

/// The version as OSV knows it (Go: without the "v").
fn osv_version(dependency: &Dependency) -> String {
    match dependency.ecosystem {
        Ecosystem::Go => dependency.version.trim_start_matches('v').split("+incompatible").next().unwrap_or("").to_string(),
        _ => dependency.version.clone(),
    }
}

fn post_json(agent: &ureq::Agent, url: &str, body: &Value) -> Res<Value> {
    let mut response = agent.post(url).header("Content-Type", "application/json").send(body.to_string()).map_err(|e| super::net::describe(url, &e))?;
    let text = response.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(err)?;
    serde_json::from_str(&text).map_err(|e| format!("{url}: {e}"))
}

fn get_json(agent: &ureq::Agent, url: &str) -> Res<Value> {
    let mut response = agent.get(url).call().map_err(|e| super::net::describe(url, &e))?;
    let text = response.body_mut().with_config().limit(16 * 1024 * 1024).read_to_string().map_err(err)?;
    serde_json::from_str(&text).map_err(|e| format!("{url}: {e}"))
}

/// Checks the packages against OSV. `progress(done, total)` follows the advisories read.
pub fn check(dependencies: &[Dependency], cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(usize, usize) + Sync)) -> Res<Vec<Vulnerability>> {
    let agent: ureq::Agent = super::net::config_builder()?.timeout_connect(Some(Duration::from_secs(20))).timeout_global(Some(Duration::from_secs(90))).build().into();
    // One query per package and version.
    let mut queries: Vec<(Ecosystem, String, String)> = Vec::new();
    for dependency in dependencies {
        let key = (dependency.ecosystem, dependency.name.clone(), osv_version(dependency));
        if !key.2.is_empty() && !queries.contains(&key) {
            queries.push(key);
        }
    }
    // Ids (with their modification date) per query.
    let mut found: Vec<Vec<(String, String)>> = Vec::with_capacity(queries.len());
    for chunk in queries.chunks(500) {
        if cancelled() {
            return Err("Cancelled.".into());
        }
        let body = json!({ "queries": chunk.iter().map(|(ecosystem, name, version)| json!({ "package": { "name": name, "ecosystem": ecosystem.osv() }, "version": version })).collect::<Vec<_>>() });
        let answer = post_json(&agent, &format!("{OSV}/querybatch"), &body)?;
        let results = answer.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        for index in 0..chunk.len() {
            let ids = results
                .get(index)
                .and_then(|r| r.get("vulns"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| Some((v.get("id")?.as_str()?.to_string(), v.get("modified").and_then(Value::as_str).unwrap_or("").to_string())))
                .collect();
            found.push(ids);
        }
    }
    // The advisories themselves, a few at a time.
    let mut wanted: Vec<(String, String)> = found.iter().flatten().cloned().collect();
    wanted.sort();
    wanted.dedup_by(|a, b| a.0 == b.0);
    let mut advisories: HashMap<String, Arc<Advisory>> = HashMap::new();
    let mut missing: Vec<String> = Vec::new();
    {
        let cache = CACHE.lock().map_err(err)?;
        for (id, modified) in &wanted {
            match cache.as_ref().and_then(|c| c.get(id)).filter(|(m, _)| m == modified) {
                Some((_, advisory)) => {
                    advisories.insert(id.clone(), advisory.clone());
                }
                None => missing.push(id.clone()),
            }
        }
    }
    let total = wanted.len();
    progress(advisories.len(), total);
    let fetched: Mutex<Vec<(String, Arc<Advisory>)>> = Mutex::new(Vec::new());
    let failure: Mutex<Option<String>> = Mutex::new(None);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let cached = advisories.len();
    std::thread::scope(|scope| {
        for _ in 0..missing.len().min(8) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(id) = missing.get(index) else { break };
                    if cancelled() || failure.lock().map(|f| f.is_some()).unwrap_or(true) {
                        break;
                    }
                    match get_json(&agent, &format!("{OSV}/vulns/{id}")) {
                        Ok(value) => {
                            if let Some(advisory) = Advisory::from_osv(&value) {
                                if let Ok(mut list) = fetched.lock() {
                                    list.push((id.clone(), Arc::new(advisory)));
                                    progress(cached + list.len(), total);
                                }
                            }
                        }
                        Err(error) => {
                            if let Ok(mut slot) = failure.lock() {
                                slot.get_or_insert(error);
                            }
                        }
                    }
                }
            });
        }
    });
    if let Some(error) = failure.into_inner().map_err(err)? {
        return Err(error);
    }
    if cancelled() {
        return Err("Cancelled.".into());
    }
    {
        let mut cache = CACHE.lock().map_err(err)?;
        let cache = cache.get_or_insert_with(HashMap::new);
        let modified: HashMap<&String, &String> = wanted.iter().map(|(id, m)| (id, m)).collect();
        for (id, advisory) in fetched.into_inner().map_err(err)? {
            cache.insert(id.clone(), (modified.get(&id).map(|m| m.to_string()).unwrap_or_default(), advisory.clone()));
            advisories.insert(id, advisory);
        }
    }
    // Every package in use that an advisory is about.
    let mut vulnerabilities = Vec::new();
    for dependency in dependencies {
        let key = (dependency.ecosystem, dependency.name.clone(), osv_version(dependency));
        let Some(index) = queries.iter().position(|q| *q == key) else { continue };
        for (id, _) in &found[index] {
            if let Some(advisory) = advisories.get(id) {
                vulnerabilities.push(Vulnerability { dependency: dependency.clone(), fixed: advisory.fixed_for(dependency), advisory: advisory.clone() });
            }
        }
    }
    vulnerabilities.sort_by(|a, b| a.advisory.severity.cmp(&b.advisory.severity).then(b.advisory.score.partial_cmp(&a.advisory.score).unwrap_or(Ordering::Equal)).then(a.dependency.name.cmp(&b.dependency.name)));
    Ok(vulnerabilities)
}

// ------------------------------------------------------------------------------ helpers

/// Compares versions such as "1.2.10" > "1.2.9", "2.0.0" > "2.0.0-rc.1", "v1.4" = "1.4.0".
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    fn split(version: &str) -> (Vec<&str>, Option<&str>) {
        let version = version.trim().trim_start_matches('v');
        let version = version.split('+').next().unwrap_or("");
        let (core, pre) = match version.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (version, None),
        };
        (core.split('.').collect(), pre)
    }
    let (core_a, pre_a) = split(a);
    let (core_b, pre_b) = split(b);
    for index in 0..core_a.len().max(core_b.len()) {
        let x = core_a.get(index).copied().unwrap_or("0");
        let y = core_b.get(index).copied().unwrap_or("0");
        let ordering = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => x.cmp(y),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    match (pre_a, pre_b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => x.cmp(y),
    }
}

/// CVSS 3.0 / 3.1 base score of a vector ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H").
pub fn cvss3_score(vector: &str) -> Option<f32> {
    if !vector.starts_with("CVSS:3") {
        return None;
    }
    let metrics: HashMap<&str, &str> = vector.split('/').skip(1).filter_map(|m| m.split_once(':')).collect();
    let changed = *metrics.get("S")? == "C";
    let av = match *metrics.get("AV")? {
        "N" => 0.85,
        "A" => 0.62,
        "L" => 0.55,
        "P" => 0.2,
        _ => return None,
    };
    let ac = match *metrics.get("AC")? {
        "L" => 0.77,
        "H" => 0.44,
        _ => return None,
    };
    let pr = match (*metrics.get("PR")?, changed) {
        ("N", _) => 0.85,
        ("L", false) => 0.62,
        ("L", true) => 0.68,
        ("H", false) => 0.27,
        ("H", true) => 0.5,
        _ => return None,
    };
    let ui = match *metrics.get("UI")? {
        "N" => 0.85,
        "R" => 0.62,
        _ => return None,
    };
    let cia = |key: &str| -> Option<f64> {
        match *metrics.get(key)? {
            "H" => Some(0.56),
            "L" => Some(0.22),
            "N" => Some(0.0),
            _ => None,
        }
    };
    let iss = 1.0 - (1.0 - cia("C")?) * (1.0 - cia("I")?) * (1.0 - cia("A")?);
    let impact = if changed { 7.52 * (iss - 0.029) - 3.25 * (iss - 0.02f64).powi(15) } else { 6.42 * iss };
    if impact <= 0.0 {
        return Some(0.0);
    }
    let exploitability = 8.22 * av * ac * pr * ui;
    let raw = if changed { (1.08 * (impact + exploitability)).min(10.0) } else { (impact + exploitability).min(10.0) };
    // CVSS 3.1 "round up" to one decimal.
    let integer = (raw * 100_000.0).round() as i64;
    let rounded = if integer % 10_000 == 0 { integer as f64 / 100_000.0 } else { ((integer / 10_000) + 1) as f64 / 10.0 };
    Some(rounded as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::project::PackageRef;

    fn project(kind: ProjectKind, path: PathBuf) -> Project {
        Project { name: "p".into(), path, sdk: String::new(), target_frameworks: vec![], output_type: String::new(), kind, packages: vec![], project_refs: vec![], solution_folder: String::new(), load_error: None }
    }

    #[test]
    fn scores_and_versions() {
        assert_eq!(cvss3_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"), Some(9.8));
        assert_eq!(cvss3_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N"), Some(6.1));
        assert_eq!(cvss3_score("CVSS:3.0/AV:L/AC:H/PR:H/UI:R/S:U/C:N/I:N/A:L"), Some(1.8));
        assert_eq!(cvss3_score("CVSS:4.0/AV:N"), None);
        assert_eq!(Severity::from_score(9.8), Severity::Critical);
        assert_eq!(compare_versions("1.2.10", "1.2.9"), Ordering::Greater);
        assert_eq!(compare_versions("2.0.0", "2.0.0-rc.1"), Ordering::Greater);
        assert_eq!(compare_versions("v1.4", "1.4.0"), Ordering::Equal);
    }

    #[test]
    fn reads_an_osv_record() {
        let record = json!({
            "id": "GHSA-5crp-9r3c-p9vr",
            "aliases": ["CVE-2024-21907"],
            "summary": "Improper Handling of Exceptional Conditions in Newtonsoft.Json",
            "database_specific": { "severity": "HIGH" },
            "severity": [{ "type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H" }],
            "affected": [{ "package": { "ecosystem": "NuGet", "name": "Newtonsoft.Json" }, "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "13.0.1" }] }] }],
            "references": [{ "type": "ADVISORY", "url": "https://nvd.nist.gov/vuln/detail/CVE-2024-21907" }]
        });
        let advisory = Advisory::from_osv(&record).unwrap();
        assert_eq!(advisory.cve(), Some("CVE-2024-21907"));
        assert_eq!(advisory.severity, Severity::High);
        assert_eq!(advisory.score, Some(7.5));
        let dependency = Dependency { ecosystem: Ecosystem::NuGet, name: "newtonsoft.json".into(), version: "12.0.1".into(), direct: true, project: "/p.csproj".into(), manifest: "/p.csproj".into(), line: 3 };
        assert_eq!(advisory.fixed_for(&dependency).as_deref(), Some("13.0.1"));
    }

    #[test]
    fn lists_packages_of_every_ecosystem() {
        let dir = std::env::temp_dir().join(format!("nextide-audit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotnet/obj")).unwrap();
        std::fs::create_dir_all(dir.join("rust")).unwrap();
        std::fs::create_dir_all(dir.join("go")).unwrap();
        std::fs::create_dir_all(dir.join("node")).unwrap();

        // .NET, restored.
        std::fs::write(dir.join("dotnet/App.csproj"), "<Project>\n  <ItemGroup>\n    <PackageReference Include=\"Newtonsoft.Json\" Version=\"12.0.1\" />\n  </ItemGroup>\n</Project>\n").unwrap();
        std::fs::write(
            dir.join("dotnet/obj/project.assets.json"),
            r#"{"libraries":{"Newtonsoft.Json/12.0.1":{"type":"package"},"System.Text.Encodings.Web/4.5.0":{"type":"package"},"Lib/1.0.0":{"type":"project"}},
               "project":{"frameworks":{"net8.0":{"dependencies":{"Newtonsoft.Json":{"version":"[12.0.1, )"}}}}}}"#,
        )
        .unwrap();
        let dotnet = inventory(&project(ProjectKind::Console, dir.join("dotnet/App.csproj")));
        assert_eq!(dotnet.dependencies.len(), 2, "{:?}", dotnet.dependencies);
        let newtonsoft = dotnet.dependencies.iter().find(|d| d.name == "Newtonsoft.Json").unwrap();
        assert!(newtonsoft.direct && newtonsoft.line == 3);
        assert!(!dotnet.dependencies.iter().find(|d| d.name == "System.Text.Encodings.Web").unwrap().direct);

        // .NET, not restored: the project file.
        std::fs::remove_file(dir.join("dotnet/obj/project.assets.json")).unwrap();
        let mut unrestored = project(ProjectKind::Console, dir.join("dotnet/App.csproj"));
        unrestored.packages = vec![PackageRef { id: "Newtonsoft.Json".into(), version: Some("12.0.1".into()) }, PackageRef { id: "Floating".into(), version: Some("1.*".into()) }];
        let listed = inventory(&unrestored);
        assert_eq!(listed.dependencies.len(), 1);
        assert_eq!(listed.notes.len(), 1);

        // Rust: Cargo.lock, crates.io only.
        std::fs::write(dir.join("rust/Cargo.toml"), "[package]\nname = \"app\"\n\n[dependencies]\nsmallvec = \"1\"\nmy-time = { package = \"time\", version = \"0.1\" }\n").unwrap();
        std::fs::write(
            dir.join("rust/Cargo.lock"),
            "version = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"smallvec\"\nversion = \"1.6.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"time\"\nversion = \"0.1.43\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"libc\"\nversion = \"0.2.1\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        )
        .unwrap();
        let rust = inventory(&project(ProjectKind::Native(Toolchain::Rust), dir.join("rust/Cargo.toml")));
        assert_eq!(rust.dependencies.len(), 3);
        assert!(rust.dependencies.iter().find(|d| d.name == "time").unwrap().direct);
        assert_eq!(rust.dependencies.iter().find(|d| d.name == "smallvec").unwrap().line, 5);
        assert!(!rust.dependencies.iter().find(|d| d.name == "libc").unwrap().direct);

        // Go: go.mod.
        std::fs::write(dir.join("go/go.mod"), "module example.com/app\n\ngo 1.21\n\nrequire (\n\tgolang.org/x/text v0.3.7\n\tgolang.org/x/net v0.7.0 // indirect\n)\n\nrequire github.com/gin-gonic/gin v1.6.0\n").unwrap();
        let go = inventory(&project(ProjectKind::Native(Toolchain::Go), dir.join("go/go.mod")));
        assert_eq!(go.dependencies.len(), 3);
        assert_eq!(osv_version(&go.dependencies[0]), "0.3.7");
        assert!(!go.dependencies[1].direct && go.dependencies[2].line == 10);

        // npm: package-lock v3.
        std::fs::write(dir.join("node/package.json"), "{\n  \"dependencies\": {\n    \"lodash\": \"^4.17.0\"\n  }\n}\n").unwrap();
        std::fs::write(dir.join("node/package-lock.json"), r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},"node_modules/lodash":{"version":"4.17.15"},"node_modules/a/node_modules/lodash":{"version":"4.17.4"},"node_modules/local":{"link":true}}}"#).unwrap();
        let node = inventory(&project(ProjectKind::Native(Toolchain::Node), dir.join("node/package.json")));
        assert_eq!(node.dependencies.len(), 2);
        let top = node.dependencies.iter().find(|d| d.version == "4.17.15").unwrap();
        assert!(top.direct && top.line == 3);
        let _ = std::fs::remove_dir_all(dir);
    }
}
