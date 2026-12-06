//! Unit tests, per project, like the unit test explorer of Rider: tests are found in the
//! source (no build needed), run with the project's own runner, and their results read back
//! from the runner's report.
//!
//! | Projects            | Found by                                    | Run with                    | Results from        |
//! | ------------------- | ------------------------------------------- | --------------------------- | ------------------- |
//! | .NET                | `[Fact]` `[Theory]` `[Test]` `[TestMethod]`… | `dotnet test --filter`      | TRX report          |
//! | Rust                | `#[test]`, `#[tokio::test]`…                | `cargo test -- --exact`     | console output      |
//! | Go                  | `func TestX(t *testing.T)` in `_test.go`    | `go test -json -run`        | JSON events         |
//! | JavaScript / TS     | `describe` / `it` / `test` in test files    | `vitest run` / `jest`       | JSON report         |
//! | Python (pytest)     | `test_*` functions, `Test*` classes         | `python -m pytest`          | JUnit XML report    |
//! | Python (unittest)   | `test*` methods of `TestCase` classes        | `python -m unittest -v`     | console output      |

use super::project::{Project, ProjectKind};
use super::syntax::{Language, SymbolKind, extract_symbols};
use super::toolchain::Toolchain;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Framework {
    DotNet,
    Rust,
    Go,
    Vitest,
    Jest,
    Pytest,
    Unittest,
}

impl Framework {
    pub fn label(self) -> &'static str {
        match self {
            Framework::DotNet => "dotnet test",
            Framework::Rust => "cargo test",
            Framework::Go => "go test",
            Framework::Vitest => "Vitest",
            Framework::Jest => "Jest",
            Framework::Pytest => "pytest",
            Framework::Unittest => "unittest",
        }
    }
}

/// One test found in the source.
#[derive(Debug, Clone, PartialEq)]
pub struct TestCase {
    /// Unique among the tests of the solution.
    pub id: String,
    /// The method / function / `it` title.
    pub name: String,
    /// Grouping under the project: namespace and class, module path, or file and `describe`s.
    pub groups: Vec<String>,
    /// What the runner calls it (fully qualified name, module path, `TestName`, full title).
    pub runner_name: String,
    pub file: PathBuf,
    /// 1-based line of the declaration.
    pub line: usize,
    pub project: PathBuf,
    pub framework: Framework,
}

/// Outcome of a test (or of a group: the worst of its tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outcome {
    Failed,
    Running,
    Passed,
    Skipped,
    NotRun,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Failed => "Failed",
            Outcome::Running => "Running",
            Outcome::Passed => "Passed",
            Outcome::Skipped => "Skipped",
            Outcome::NotRun => "Not run",
        }
    }
}

/// One execution of a test; data-driven tests (theories, test cases, sub-tests) also list
/// their cases.
#[derive(Debug, Clone, PartialEq)]
pub struct TestResult {
    pub outcome: Outcome,
    /// Seconds.
    pub duration: Option<f64>,
    pub message: String,
    pub stack: String,
    pub output: String,
    pub cases: Vec<CaseResult>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaseResult {
    pub name: String,
    pub outcome: Outcome,
    pub duration: Option<f64>,
    pub message: String,
    pub stack: String,
}

impl TestResult {
    pub fn new(outcome: Outcome) -> Self {
        Self { outcome, duration: None, message: String::new(), stack: String::new(), output: String::new(), cases: Vec::new() }
    }

    /// Adds a data-driven case: the test fails when any case fails.
    fn add_case(&mut self, case: CaseResult) {
        self.duration = Some(self.duration.unwrap_or(0.0) + case.duration.unwrap_or(0.0));
        if case.outcome == Outcome::Failed && self.message.is_empty() {
            self.message = format!("{}: {}", case.name, case.message);
            self.stack = case.stack.clone();
        }
        self.outcome = match (self.outcome, case.outcome) {
            (Outcome::Failed, _) | (_, Outcome::Failed) => Outcome::Failed,
            (Outcome::Passed, _) | (_, Outcome::Passed) => Outcome::Passed,
            (a, _) => a,
        };
        self.cases.push(case);
    }
}

// ------------------------------------------------------------------------------- discovery

/// How the tests of a project are run, when it has any.
pub fn framework(project: &Project) -> Option<Framework> {
    match project.kind {
        ProjectKind::Native(Toolchain::Rust) => Some(Framework::Rust),
        ProjectKind::Native(Toolchain::Go) => Some(Framework::Go),
        ProjectKind::Native(Toolchain::Node) => node_framework(&project.path),
        ProjectKind::Native(Toolchain::Python) => Some(if super::build::uses_pytest(project) { Framework::Pytest } else { Framework::Unittest }),
        ProjectKind::Native(_) => None,
        ProjectKind::Test => Some(Framework::DotNet),
        _ => {
            let test_package = project.packages.iter().any(|p| {
                let id = p.id.to_ascii_lowercase();
                id == "microsoft.net.test.sdk" || id == "xunit" || id.starts_with("xunit.v3") || id == "nunit" || id == "mstest" || id == "mstest.testframework"
            });
            test_package.then_some(Framework::DotNet)
        }
    }
}

/// Vitest or Jest, from package.json (dependencies or the test script).
fn node_framework(package_json: &Path) -> Option<Framework> {
    let text = std::fs::read_to_string(package_json).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let has = |name: &str| ["dependencies", "devDependencies"].iter().any(|key| json.get(key).and_then(|d| d.get(name)).is_some());
    let script = json.pointer("/scripts/test").and_then(|s| s.as_str()).unwrap_or("");
    if has("vitest") || script.contains("vitest") {
        Some(Framework::Vitest)
    } else if has("jest") || script.contains("jest") {
        Some(Framework::Jest)
    } else {
        None
    }
}

/// The tests of a project, found in its source files.
pub fn discover(project: &Project) -> Vec<TestCase> {
    let Some(framework) = framework(project) else { return vec![] };
    let dir = project.dir();
    let mut files: Vec<PathBuf> = super::index::source_files(dir);
    files.sort();
    let mut tests = Vec::new();
    for file in files {
        let wanted = match framework {
            Framework::DotNet => file.extension().is_some_and(|e| e == "cs"),
            Framework::Rust => file.extension().is_some_and(|e| e == "rs"),
            Framework::Go => file.to_string_lossy().ends_with("_test.go"),
            Framework::Vitest | Framework::Jest => is_js_test_file(&file),
            Framework::Pytest | Framework::Unittest => is_python_test_file(&file, framework),
        };
        if !wanted {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(&file) else { continue };
        let found = match framework {
            Framework::DotNet => dotnet_tests(&source),
            Framework::Rust => rust_tests(&source, &rust_module_path(dir, &file)),
            Framework::Go => go_tests(&source),
            Framework::Vitest | Framework::Jest => js_tests(&source),
            Framework::Pytest | Framework::Unittest => {
                let relative = file.strip_prefix(dir).unwrap_or(&file).to_string_lossy().replace('\\', "/");
                python_tests(&source, &relative, framework)
            }
        };
        let relative = file.strip_prefix(dir).unwrap_or(&file).to_string_lossy().replace('\\', "/");
        for found in found {
            let groups = match framework {
                Framework::DotNet => found.groups,
                Framework::Rust => {
                    let mut groups = vec![rust_target(&relative)];
                    groups.extend(found.groups);
                    groups
                }
                Framework::Go => vec![Path::new(&relative).parent().map(|p| p.to_string_lossy().to_string()).filter(|p| !p.is_empty()).unwrap_or_else(|| ".".into())],
                Framework::Vitest | Framework::Jest | Framework::Pytest | Framework::Unittest => std::iter::once(relative.clone()).chain(found.groups).collect(),
            };
            let id = match framework {
                // Fully qualified names are unique in .NET; a project prefix keeps two
                // projects apart.
                Framework::DotNet => format!("{}|{}", project.path.display(), found.runner_name),
                _ => format!("{}|{}|{}|{}", project.path.display(), relative, found.runner_name, found.line),
            };
            tests.push(TestCase { id, name: found.name, groups, runner_name: found.runner_name, file: file.clone(), line: found.line, project: project.path.clone(), framework });
        }
    }
    tests
}

struct Found {
    name: String,
    groups: Vec<String>,
    runner_name: String,
    line: usize,
}

const DOTNET_ATTRIBUTES: [&str; 8] = ["Fact", "Theory", "Test", "TestCase", "TestCaseSource", "TestMethod", "DataTestMethod", "SkippableFact"];

/// The attributes written just above (or on the line of) a declaration.
fn attributes_before(lines: &[&str], line: usize) -> Vec<String> {
    let mut found = Vec::new();
    let mut collect = |text: &str| {
        let mut rest = text;
        while let Some(open) = rest.find('[') {
            let name: String = rest[open + 1..].trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.' || *c == ':').collect();
            if !name.is_empty() {
                found.push(name);
            }
            rest = &rest[open + 1..];
        }
    };
    if let Some(own) = lines.get(line.saturating_sub(1)) {
        // `[Fact] public void X()` on one line.
        if let Some(close) = own.rfind(']') {
            collect(&own[..close + 1]);
        }
    }
    let mut index = line.saturating_sub(1);
    // Inside an attribute written on several lines (seen from its last line, going up).
    let mut open = false;
    while index > 0 {
        index -= 1;
        let text = lines[index].trim();
        if text.is_empty() || text.starts_with("//") || text.starts_with("///") {
            continue;
        }
        let starts = text.starts_with('[') || text.starts_with("#[");
        if open {
            if starts {
                collect(text);
                open = false;
            }
            continue;
        }
        if starts && text.ends_with(']') {
            collect(text);
            continue;
        }
        // The last line of a multi-line attribute: `2)]`.
        if !starts && text.ends_with(']') && !text.contains(';') && !text.contains('{') {
            open = true;
            continue;
        }
        // Anything else (a declaration, `[Fact] void X() { }`…) belongs to another member.
        break;
    }
    found
}

fn dotnet_tests(source: &str) -> Vec<Found> {
    let lines: Vec<&str> = source.lines().collect();
    extract_symbols(Language::CSharp, source)
        .into_iter()
        .filter(|s| s.kind == SymbolKind::Method)
        .filter(|s| {
            attributes_before(&lines, s.line).iter().any(|a| {
                let short = a.rsplit('.').next().unwrap_or(a);
                let short = short.strip_suffix("Attribute").unwrap_or(short);
                DOTNET_ATTRIBUTES.contains(&short)
            })
        })
        .map(|s| {
            let groups: Vec<String> = if s.container.is_empty() { vec![] } else { split_dotnet_container(&s.container) };
            let runner_name = if s.container.is_empty() { s.name.clone() } else { format!("{}.{}", s.container, s.name) };
            Found { name: s.name, groups, runner_name, line: s.line }
        })
        .collect()
}

/// "App.Tests.Math.CalculatorTests" → ["App.Tests.Math", "CalculatorTests"]: the namespace
/// and the class (nested classes keep their own level).
fn split_dotnet_container(container: &str) -> Vec<String> {
    let parts: Vec<&str> = container.split('.').collect();
    // Types start with an upper-case letter like namespaces do: the last part is the class,
    // the rest the namespace.
    match parts.len() {
        0 => vec![],
        1 => vec![parts[0].to_string()],
        n => vec![parts[..n - 1].join("."), parts[n - 1].to_string()],
    }
}

/// Module path of a Rust file inside its crate: src/lib.rs → "", src/net/http.rs → "net::http".
fn rust_module_path(crate_dir: &Path, file: &Path) -> String {
    let relative = file.strip_prefix(crate_dir).unwrap_or(file).to_string_lossy().replace('\\', "/");
    let Some(inside) = relative.strip_prefix("src/") else { return String::new() };
    if inside.starts_with("bin/") {
        return String::new();
    }
    let inside = inside.trim_end_matches(".rs");
    let parts: Vec<&str> = inside.split('/').filter(|p| !p.is_empty()).collect();
    let parts: Vec<&str> = match parts.as_slice() {
        ["lib"] | ["main"] => vec![],
        [rest @ .., "mod"] => rest.to_vec(),
        all => all.to_vec(),
    };
    parts.join("::")
}

/// The test binary a Rust file belongs to: "src" (unit tests) or "tests/<name>.rs".
fn rust_target(relative: &str) -> String {
    match relative.strip_prefix("tests/") {
        Some(rest) => format!("tests/{}", rest.split('/').next().unwrap_or(rest)),
        None => "src".into(),
    }
}

fn rust_tests(source: &str, module: &str) -> Vec<Found> {
    let lines: Vec<&str> = source.lines().collect();
    extract_symbols(Language::Rust, source)
        .into_iter()
        .filter(|s| matches!(s.kind, SymbolKind::Function | SymbolKind::Method))
        .filter(|s| attributes_before(&lines, s.line).iter().any(|a| a == "test" || a.ends_with("::test") || a == "rstest" || a == "test_case" || a == "quickcheck"))
        .map(|s| {
            let mut path: Vec<String> = module.split("::").filter(|p| !p.is_empty()).map(String::from).collect();
            path.extend(s.container.split('.').filter(|p| !p.is_empty()).map(String::from));
            let runner_name = path.iter().cloned().chain(std::iter::once(s.name.clone())).collect::<Vec<_>>().join("::");
            Found { name: s.name, groups: if path.is_empty() { vec![] } else { vec![path.join("::")] }, runner_name, line: s.line }
        })
        .collect()
}

fn go_tests(source: &str) -> Vec<Found> {
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let Some(rest) = line.strip_prefix("func Test") else { continue };
        let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        // TestMain is the package's setup, not a test; a test takes *testing.T.
        if name == "Main" && rest.contains("testing.M") || !rest.contains("*testing.T") {
            continue;
        }
        if name.chars().next().is_some_and(|c| c.is_lowercase()) {
            continue; // `Testable` is not a test: the name must not continue in lower case
        }
        let full = format!("Test{name}");
        found.push(Found { name: full.clone(), groups: vec![], runner_name: full, line: index + 1 });
    }
    found
}

/// pytest collects `test_*.py` and `*_test.py`; unittest discovers `test*.py`.
fn is_python_test_file(path: &Path, framework: Framework) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some(stem) = name.strip_suffix(".py") else { return false };
    let ignored = path.components().any(|c| matches!(c.as_os_str().to_str(), Some(".venv" | "venv" | "env" | "site-packages" | "node_modules")));
    !ignored && match framework {
        Framework::Pytest => stem.starts_with("test_") || stem.ends_with("_test"),
        _ => stem.starts_with("test"),
    }
}

/// `tests/test_calc.py` → `tests.test_calc`.
fn python_module(relative: &str) -> String {
    relative.trim_end_matches(".py").replace('/', ".")
}

/// Test functions and methods of a Python file. pytest: `test*` functions, and `test*`
/// methods of `Test*` classes or of `TestCase` subclasses; unittest: methods of `TestCase`
/// subclasses only. Runner names are pytest node ids or unittest dotted names.
fn python_tests(source: &str, relative: &str, framework: Framework) -> Vec<Found> {
    let lines: Vec<&str> = source.lines().collect();
    let symbols = extract_symbols(Language::Python, source);
    let test_case_class = |name: &str| {
        symbols.iter().find(|s| s.kind == SymbolKind::Class && s.name == name).and_then(|s| lines.get(s.line - 1)).is_some_and(|line| line.contains("TestCase") || line.contains("unittest."))
    };
    let module = python_module(relative);
    symbols
        .iter()
        .filter(|s| s.name.starts_with("test"))
        .filter_map(|s| {
            let class = s.container.rsplit('.').next().unwrap_or("").to_string();
            let wanted = match (s.kind, framework) {
                (SymbolKind::Function, Framework::Pytest) => s.container.is_empty(),
                (SymbolKind::Method, Framework::Pytest) => class.starts_with("Test") || test_case_class(&class),
                (SymbolKind::Method, _) => test_case_class(&class),
                _ => false,
            };
            if !wanted {
                return None;
            }
            let runner_name = match framework {
                Framework::Pytest if class.is_empty() => format!("{relative}::{}", s.name),
                Framework::Pytest => format!("{relative}::{}::{}", s.container.replace('.', "::"), s.name),
                _ => format!("{module}.{}.{}", s.container, s.name),
            };
            let groups = if s.container.is_empty() { vec![] } else { vec![s.container.clone()] };
            Some(Found { name: s.name.clone(), groups, runner_name, line: s.line })
        })
        .collect()
}

fn is_js_test_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let script = ["js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts"].iter().any(|e| name.ends_with(&format!(".{e}")));
    script && (name.contains(".test.") || name.contains(".spec.") || path.components().any(|c| c.as_os_str() == "__tests__"))
}

/// `describe` / `it` / `test` calls, with the titles of the enclosing `describe`s. A small
/// scanner that skips comments and strings, enough for test files.
fn js_tests(source: &str) -> Vec<Found> {
    let chars: Vec<char> = source.chars().collect();
    let mut found = Vec::new();
    // Open describe blocks: (title, paren depth inside the call).
    let mut describes: Vec<(String, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut line = 1usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\n' => line += 1,
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    if chars[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
                i += 2;
                continue;
            }
            '\'' | '"' | '`' => {
                let quote = c;
                i += 1;
                while i < chars.len() && chars[i] != quote {
                    if chars[i] == '\\' {
                        i += 1;
                    } else if chars[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                while describes.last().is_some_and(|(_, d)| depth < *d) {
                    describes.pop();
                }
            }
            c if c.is_alphabetic() && (i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_' || chars[i - 1] == '.' || chars[i - 1] == '$')) => {
                let word: String = chars[i..].iter().take_while(|c| c.is_alphanumeric() || **c == '_').collect();
                let mut j = i + word.chars().count();
                if matches!(word.as_str(), "describe" | "it" | "test" | "suite") {
                    // Modifiers: describe.only(, it.skip(, test.concurrent(…
                    while chars.get(j) == Some(&'.') {
                        j += 1;
                        while chars.get(j).is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                            j += 1;
                        }
                    }
                    while chars.get(j).is_some_and(|c| *c == ' ') {
                        j += 1;
                    }
                    if chars.get(j) == Some(&'(') {
                        let mut k = j + 1;
                        while chars.get(k).is_some_and(|c| c.is_whitespace()) {
                            k += 1;
                        }
                        if let Some(&quote) = chars.get(k).filter(|q| matches!(q, '\'' | '"' | '`')) {
                            let mut end = k + 1;
                            let mut title = String::new();
                            while end < chars.len() && chars[end] != quote {
                                if chars[end] == '\\' && end + 1 < chars.len() {
                                    end += 1;
                                }
                                title.push(chars[end]);
                                end += 1;
                            }
                            if matches!(word.as_str(), "describe" | "suite") {
                                describes.push((title, depth + 1));
                            } else {
                                let groups: Vec<String> = describes.iter().map(|(t, _)| t.clone()).collect();
                                let runner_name = groups.iter().cloned().chain(std::iter::once(title.clone())).collect::<Vec<_>>().join(" ");
                                found.push(Found { name: title, groups, runner_name, line });
                            }
                        }
                    }
                }
                i = j.max(i + 1);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    found
}

// ------------------------------------------------------------------------------- running

/// What to run in one project: every test, or the selected ones.
#[derive(Debug, Clone)]
pub struct RunPlan {
    pub project: PathBuf,
    pub framework: Framework,
    pub dir: PathBuf,
    /// Empty: all the tests of the project.
    pub tests: Vec<TestCase>,
    /// Every known test of the project, to match the results against.
    pub known: Vec<TestCase>,
    pub configuration: String,
}

/// A command: program (looked up on the toolchain PATH, or "dotnet") and arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
}

/// Escapes a value for `dotnet test --filter` (`\`, `(`, `)`, `&`, `|`, `=`, `!`, `~`, `,`).
fn filter_value(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        if matches!(c, '\\' | '(' | ')' | '&' | '|' | '=' | '!' | '~' | ',') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn regex_escape(text: &str) -> String {
    regex::escape(text)
}

/// The command for a plan; `report` is where the runner writes its report (TRX / JSON).
pub fn command(plan: &RunPlan, report: &Path) -> Command {
    let names: Vec<&str> = plan.tests.iter().map(|t| t.runner_name.as_str()).collect();
    match plan.framework {
        Framework::DotNet => {
            let report_dir = report.parent().unwrap_or(Path::new(".")).to_string_lossy().to_string();
            let report_name = report.file_name().and_then(|n| n.to_str()).unwrap_or("results.trx").to_string();
            let mut args = vec![
                "test".to_string(),
                plan.project.to_string_lossy().to_string(),
                "--nologo".into(),
                "-c".into(),
                plan.configuration.clone(),
                "--results-directory".into(),
                report_dir,
                "--logger".into(),
                format!("trx;LogFileName={report_name}"),
                "--logger".into(),
                "console;verbosity=normal".into(),
            ];
            if !names.is_empty() {
                // Exact name, or a data-driven case of it (NUnit adds the arguments).
                let filter = names.iter().map(|n| format!("FullyQualifiedName={0}|FullyQualifiedName~{0}\\(", filter_value(n))).collect::<Vec<_>>().join("|");
                args.push("--filter".into());
                args.push(filter);
            }
            Command { program: "dotnet".into(), args }
        }
        Framework::Rust => {
            let mut args: Vec<String> = vec!["test".into(), "--no-fail-fast".into(), "--color=never".into()];
            if plan.configuration.eq_ignore_ascii_case("Release") {
                args.push("--release".into());
            }
            args.push("--".into());
            args.push("--color=never".into());
            if names.len() == 1 {
                args.push("--exact".into());
                args.push(names[0].to_string());
            } else if !names.is_empty() {
                // Several names: no --exact (it takes one filter); results of others are ignored.
                args.extend(names.iter().map(|n| n.to_string()));
            }
            Command { program: "cargo".into(), args }
        }
        Framework::Go => {
            let mut args: Vec<String> = vec!["test".into(), "-json".into(), "-count=1".into()];
            if names.is_empty() {
                args.push("./...".into());
            } else {
                let mut unique: Vec<&str> = names.clone();
                unique.sort();
                unique.dedup();
                args.push("-run".into());
                args.push(format!("^({})$", unique.join("|")));
                let mut packages: Vec<String> = plan.tests.iter().map(|t| go_package_arg(&plan.dir, &t.file)).collect();
                packages.sort();
                packages.dedup();
                args.extend(packages);
            }
            Command { program: "go".into(), args }
        }
        Framework::Vitest | Framework::Jest => {
            let report = report.to_string_lossy().to_string();
            let mut args: Vec<String> = match plan.framework {
                Framework::Vitest => vec!["exec".into(), "--".into(), "vitest".into(), "run".into(), "--reporter=default".into(), "--reporter=json".into(), format!("--outputFile={report}")],
                _ => vec!["exec".into(), "--".into(), "jest".into(), "--json".into(), format!("--outputFile={report}")],
            };
            if !plan.tests.is_empty() {
                let mut files: Vec<String> = plan.tests.iter().map(|t| t.file.strip_prefix(&plan.dir).unwrap_or(&t.file).to_string_lossy().replace('\\', "/")).collect();
                files.sort();
                files.dedup();
                args.extend(files);
                let pattern = plan.tests.iter().map(|t| format!("^{}$", regex_escape(&t.runner_name))).collect::<Vec<_>>().join("|");
                args.push("-t".into());
                args.push(pattern);
            }
            Command { program: "npm".into(), args }
        }
        Framework::Pytest => {
            let mut args: Vec<String> = vec!["-m".into(), "pytest".into(), "-v".into(), "--tb=short".into(), "-p".into(), "no:cacheprovider".into(), format!("--junitxml={}", report.to_string_lossy())];
            args.extend(names.iter().map(|n| n.to_string()));
            Command { program: super::build::python_program(&plan.dir), args }
        }
        Framework::Unittest => {
            let mut args: Vec<String> = vec!["-m".into(), "unittest".into(), "-v".into()];
            args.extend(names.iter().map(|n| n.to_string()));
            Command { program: super::build::python_program(&plan.dir), args }
        }
    }
}

fn go_package_arg(module_dir: &Path, file: &Path) -> String {
    let dir = file.parent().unwrap_or(module_dir);
    let relative = dir.strip_prefix(module_dir).unwrap_or(dir).to_string_lossy().replace('\\', "/");
    if relative.is_empty() { ".".into() } else { format!("./{relative}") }
}

/// What the runner reports while it runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A result for a known test (`id`), or for one the source scan did not see.
    Result { id: String, result: TestResult },
    Discovered(TestCase),
}

/// Reads the results of a run: the console output (Rust, Go, live .NET lines) and the report.
#[derive(Default)]
pub struct Collector {
    /// Rust: the test binary whose results are being printed ("src" or "tests/x.rs").
    rust_target: String,
    rust_failure: Option<(String, String)>,
    rust_outputs: HashMap<(String, String), String>,
    rust_results: Vec<(String, String, Outcome)>,
    /// Go: output per (package, test).
    go_output: HashMap<(String, String), String>,
    /// unittest: outcomes by dotted name, and the traceback being read (name, text).
    unittest_results: Vec<(String, Outcome)>,
    unittest_failure: Option<(String, String)>,
    unittest_tracebacks: HashMap<String, String>,
}

impl Collector {
    /// One line of console output; returns the results it completes (Go, .NET live lines).
    pub fn line(&mut self, plan: &RunPlan, line: &str) -> Vec<Event> {
        match plan.framework {
            Framework::Rust => {
                self.rust_line(line);
                vec![]
            }
            Framework::Go => self.go_line(plan, line),
            Framework::DotNet => dotnet_live_line(plan, line),
            Framework::Unittest => {
                self.unittest_line(line);
                vec![]
            }
            Framework::Vitest | Framework::Jest | Framework::Pytest => vec![],
        }
    }

    /// `test_add (tests.test_calc.CalcTests.test_add) ... ok`, then the failure blocks
    /// `FAIL: test_add (tests.test_calc.CalcTests.test_add)` with their traceback.
    fn unittest_line(&mut self, line: &str) {
        let trimmed = line.trim_end();
        let dotted = |text: &str| -> Option<String> {
            let (method, rest) = text.split_once(" (")?;
            let inside = rest.split(')').next()?;
            // Python < 3.11 prints the class only: `test_add (tests.test_calc.CalcTests)`.
            Some(if inside.ends_with(&format!(".{method}")) { inside.to_string() } else { format!("{inside}.{method}") })
        };
        if let Some((head, status)) = trimmed.rsplit_once(" ... ") {
            let outcome = match status.trim() {
                "ok" => Some(Outcome::Passed),
                "FAIL" | "ERROR" => Some(Outcome::Failed),
                s if s.starts_with("skipped") || s == "expected failure" => Some(Outcome::Skipped),
                "unexpected success" => Some(Outcome::Failed),
                _ => None,
            };
            if let (Some(outcome), Some(name)) = (outcome, dotted(head)) {
                self.unittest_results.push((name, outcome));
            }
            return;
        }
        for prefix in ["FAIL: ", "ERROR: "] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                self.flush_unittest_failure();
                self.unittest_failure = dotted(rest).map(|name| (name, String::new()));
                return;
            }
        }
        if trimmed.starts_with("======") || trimmed.starts_with("Ran ") {
            self.flush_unittest_failure();
            return;
        }
        if let Some((_, text)) = &mut self.unittest_failure {
            if !(text.is_empty() && trimmed.starts_with("------")) {
                text.push_str(line);
                text.push('\n');
            }
        }
    }

    fn flush_unittest_failure(&mut self) {
        if let Some((name, text)) = self.unittest_failure.take() {
            let text = text.trim_end().trim_end_matches(|c| c == '-').trim_end().to_string();
            self.unittest_tracebacks.insert(name, text);
        }
    }

    fn rust_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Running ") {
            // "Running unittests src/lib.rs (target/…)" / "Running tests/api.rs (target/…)"
            let source = rest.trim_start_matches("unittests ").split(" (").next().unwrap_or("").replace('\\', "/");
            self.rust_target = rust_target(&source);
            self.rust_failure = None;
            return;
        }
        if let Some(rest) = trimmed.strip_prefix("test ") {
            if let Some((name, status)) = rest.rsplit_once(" ... ") {
                let outcome = match status.trim() {
                    "ok" => Some(Outcome::Passed),
                    "FAILED" => Some(Outcome::Failed),
                    s if s.starts_with("ignored") => Some(Outcome::Skipped),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    // "tests::by_zero - should panic ... ok"
                    let name = name.trim().trim_end_matches(" - should panic").trim_end_matches(" - should panic with message");
                    self.rust_results.push((self.rust_target.clone(), name.to_string(), outcome));
                }
                return;
            }
        }
        // "---- module::name stdout ----" starts the captured output of a failed test.
        if let Some(name) = trimmed.strip_prefix("---- ").and_then(|r| r.strip_suffix(" stdout ----")) {
            self.rust_failure = Some((self.rust_target.clone(), name.to_string()));
            return;
        }
        if trimmed == "failures:" || trimmed.starts_with("test result:") {
            self.rust_failure = None;
            return;
        }
        if let Some(key) = &self.rust_failure {
            let entry = self.rust_outputs.entry(key.clone()).or_default();
            entry.push_str(line);
            entry.push('\n');
        }
    }

    fn go_line(&mut self, plan: &RunPlan, line: &str) -> Vec<Event> {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else { return vec![] };
        let action = event.get("Action").and_then(|a| a.as_str()).unwrap_or("");
        let package = event.get("Package").and_then(|a| a.as_str()).unwrap_or("").to_string();
        let Some(test) = event.get("Test").and_then(|a| a.as_str()) else { return vec![] };
        let key = (package.clone(), test.to_string());
        match action {
            "output" => {
                let text = event.get("Output").and_then(|o| o.as_str()).unwrap_or("");
                // The "=== RUN" / "--- PASS" lines are the runner's, not the test's.
                if !text.starts_with("=== ") && !text.trim_start().starts_with("--- ") {
                    self.go_output.entry(key).or_default().push_str(text);
                }
                vec![]
            }
            "pass" | "fail" | "skip" => {
                let outcome = match action {
                    "pass" => Outcome::Passed,
                    "fail" => Outcome::Failed,
                    _ => Outcome::Skipped,
                };
                let elapsed = event.get("Elapsed").and_then(|e| e.as_f64());
                let output = self.go_output.remove(&key).unwrap_or_default();
                let (top, sub) = match test.split_once('/') {
                    Some((top, sub)) => (top, Some(sub)),
                    None => (test, None),
                };
                let Some(case) = go_match(plan, &package, top) else { return vec![] };
                let mut result = TestResult::new(outcome);
                result.duration = elapsed;
                if outcome == Outcome::Failed {
                    result.message = output.lines().map(str::trim).filter(|l| !l.is_empty()).take(3).collect::<Vec<_>>().join("\n");
                }
                match sub {
                    // A sub-test: reported as a case of its test (the test's own line comes later).
                    Some(sub) => {
                        let mut parent = TestResult::new(Outcome::Running);
                        parent.cases.push(CaseResult { name: sub.to_string(), outcome, duration: elapsed, message: result.message.clone(), stack: output.clone() });
                        vec![Event::Result { id: case.id.clone(), result: parent }]
                    }
                    None => {
                        result.output = output;
                        vec![Event::Result { id: case.id.clone(), result }]
                    }
                }
            }
            _ => vec![],
        }
    }

    /// Results that only the end of the run gives: Rust's summary, the TRX or JSON report.
    pub fn finish(&mut self, plan: &RunPlan, report: &Path) -> Vec<Event> {
        match plan.framework {
            Framework::Rust => {
                let mut events = Vec::new();
                for (target, name, outcome) in std::mem::take(&mut self.rust_results) {
                    let matches: Vec<&TestCase> = plan.known.iter().filter(|t| t.runner_name == name && t.groups.first().map(|g| *g == target).unwrap_or(true)).collect();
                    let output = self.rust_outputs.remove(&(target.clone(), name.clone())).unwrap_or_default();
                    let mut result = TestResult::new(outcome);
                    if outcome == Outcome::Failed {
                        result.message = rust_panic_message(&output);
                        result.stack = output.clone();
                    }
                    result.output = output;
                    if matches.is_empty() {
                        // Generated by a macro, or a doc test: shown all the same.
                        let case = runtime_case(plan, &name, vec![target.clone()]);
                        events.push(Event::Discovered(case.clone()));
                        events.push(Event::Result { id: case.id, result });
                    } else {
                        events.extend(matches.into_iter().map(|case| Event::Result { id: case.id.clone(), result: result.clone() }));
                    }
                }
                events
            }
            Framework::DotNet => std::fs::read_to_string(report).map(|xml| trx_events(plan, &xml)).unwrap_or_default(),
            Framework::Vitest | Framework::Jest => std::fs::read_to_string(report).map(|json| jest_events(plan, &json)).unwrap_or_default(),
            Framework::Pytest => std::fs::read_to_string(report).map(|xml| junit_events(plan, &xml)).unwrap_or_default(),
            Framework::Unittest => {
                self.flush_unittest_failure();
                let mut events = Vec::new();
                for (name, outcome) in std::mem::take(&mut self.unittest_results) {
                    let mut result = TestResult::new(outcome);
                    if let Some(traceback) = self.unittest_tracebacks.remove(&name) {
                        result.message = traceback.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
                        result.stack = traceback;
                    }
                    match plan.known.iter().find(|t| t.runner_name == name) {
                        Some(case) => events.push(Event::Result { id: case.id.clone(), result }),
                        None => {
                            let case = runtime_case(plan, &name, vec![]);
                            events.push(Event::Discovered(case.clone()));
                            events.push(Event::Result { id: case.id, result });
                        }
                    }
                }
                events
            }
            Framework::Go => vec![],
        }
    }
}

/// A test the source scan did not find, reported by the runner.
fn runtime_case(plan: &RunPlan, runner_name: &str, groups: Vec<String>) -> TestCase {
    let name = runner_name.rsplit(['.', ':']).next().unwrap_or(runner_name).to_string();
    TestCase {
        id: format!("{}|runtime|{runner_name}", plan.project.display()),
        name,
        groups,
        runner_name: runner_name.to_string(),
        file: PathBuf::new(),
        line: 0,
        project: plan.project.clone(),
        framework: plan.framework,
    }
}

fn rust_panic_message(output: &str) -> String {
    let mut lines = output.lines().skip_while(|l| !l.contains("panicked at"));
    let _location = lines.next();
    // The message ends at the note, a blank line or the backtrace (RUST_BACKTRACE set).
    let message: Vec<&str> = lines.take_while(|l| !l.starts_with("note:") && !l.trim().is_empty() && !l.starts_with("stack backtrace:")).collect();
    if message.is_empty() { output.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string() } else { message.join("\n") }
}

fn go_match<'a>(plan: &'a RunPlan, package: &str, test: &str) -> Option<&'a TestCase> {
    let candidates: Vec<&TestCase> = plan.known.iter().filter(|t| t.runner_name == test).collect();
    if candidates.len() <= 1 {
        return candidates.into_iter().next();
    }
    // Same name in several packages: the package path ends with the folder.
    candidates.iter().copied().find(|t| {
        let folder = t.groups.first().map(String::as_str).unwrap_or(".");
        folder == "." && !package.contains('/') || package.ends_with(&format!("/{folder}"))
    })
}

/// .NET console lines "  Passed Name [12 ms]" / "  Failed Name [1 s]" show progress before
/// the report is written.
fn dotnet_live_line(plan: &RunPlan, line: &str) -> Vec<Event> {
    let trimmed = line.trim();
    let (outcome, rest) = if let Some(rest) = trimmed.strip_prefix("Passed ") {
        (Outcome::Passed, rest)
    } else if let Some(rest) = trimmed.strip_prefix("Failed ") {
        (Outcome::Failed, rest)
    } else if let Some(rest) = trimmed.strip_prefix("Skipped ") {
        (Outcome::Skipped, rest)
    } else {
        return vec![];
    };
    let Some(open) = rest.rfind(" [") else { return vec![] };
    let name = &rest[..open];
    let base = name.split('(').next().unwrap_or(name);
    plan.known
        .iter()
        .filter(|t| t.runner_name == base || t.runner_name.ends_with(&format!(".{base}")) && !base.contains('.'))
        .take(1)
        .map(|case| Event::Result { id: case.id.clone(), result: TestResult::new(outcome) })
        .collect()
}

/// "00:00:01.2345678" → seconds.
fn trx_duration(text: &str) -> Option<f64> {
    let mut parts = text.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// Results of a TRX report (Visual Studio test results), merged per test method.
pub fn trx_events(plan: &RunPlan, xml: &str) -> Vec<Event> {
    let Ok(document) = roxmltree::Document::parse(xml) else { return vec![] };
    // testId → fully qualified method name.
    let mut methods: HashMap<String, String> = HashMap::new();
    for test in document.descendants().filter(|n| n.has_tag_name("UnitTest")) {
        let id = test.attribute("id").unwrap_or("").to_string();
        if let Some(method) = test.children().find(|n| n.has_tag_name("TestMethod")) {
            let class = method.attribute("className").unwrap_or("");
            // The class name may carry the assembly: "Ns.Class, Assembly".
            let class = class.split(',').next().unwrap_or(class).trim();
            let name = method.attribute("name").unwrap_or("");
            methods.insert(id, format!("{class}.{name}"));
        }
    }
    let mut merged: Vec<(String, TestResult)> = Vec::new();
    for result in document.descendants().filter(|n| n.has_tag_name("UnitTestResult")) {
        let test_id = result.attribute("testId").unwrap_or("");
        let display = result.attribute("testName").unwrap_or("").to_string();
        let Some(method) = methods.get(test_id).cloned() else { continue };
        let outcome = match result.attribute("outcome").unwrap_or("") {
            "Passed" => Outcome::Passed,
            "Failed" | "Error" | "Timeout" | "Aborted" => Outcome::Failed,
            _ => Outcome::Skipped,
        };
        let duration = result.attribute("duration").and_then(trx_duration);
        let text_of = |tag: &str| result.descendants().find(|n| n.has_tag_name(tag)).and_then(|n| n.text()).unwrap_or("").trim().to_string();
        let (message, stack, output) = (text_of("Message"), text_of("StackTrace"), text_of("StdOut"));
        let entry = match merged.iter_mut().position(|(m, _)| *m == method) {
            Some(index) => &mut merged[index].1,
            None => {
                merged.push((method.clone(), TestResult::new(Outcome::NotRun)));
                &mut merged.last_mut().expect("pushed").1
            }
        };
        // A data-driven test has one result per case, named with its arguments.
        let short_display = display.rsplit('.').next().unwrap_or(&display).to_string();
        let data_driven = display.contains('(');
        if data_driven {
            if entry.outcome == Outcome::NotRun {
                entry.outcome = outcome;
            }
            entry.add_case(CaseResult { name: short_display, outcome, duration, message, stack });
            if !output.is_empty() {
                entry.output.push_str(&output);
                entry.output.push('\n');
            }
        } else {
            *entry = TestResult { outcome, duration, message, stack, output, cases: vec![] };
        }
    }
    let mut events = Vec::new();
    for (method, result) in merged {
        let id = format!("{}|{}", plan.project.display(), method);
        if !plan.known.iter().any(|t| t.id == id) {
            let parts: Vec<&str> = method.rsplitn(2, '.').collect();
            let container = parts.get(1).copied().unwrap_or("");
            let mut case = runtime_case(plan, &method, split_dotnet_container(container));
            case.id = id.clone();
            events.push(Event::Discovered(case));
        }
        events.push(Event::Result { id, result });
    }
    events
}

/// Results of a JUnit XML report (pytest `--junitxml`): `<testcase classname="tests.test_calc.
/// CalcTests" name="test_add[1-2]" time="0.01">` with `<failure>`, `<error>` or `<skipped>`.
/// Parametrized cases are merged into their test.
pub fn junit_events(plan: &RunPlan, xml: &str) -> Vec<Event> {
    let Ok(document) = roxmltree::Document::parse(xml) else { return vec![] };
    // The pytest node id of each known test, as "module.Class::name" to match classname.
    let key_of = |t: &TestCase| -> String {
        let mut parts = t.runner_name.split("::");
        let file = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        let (classes, name) = rest.split_at(rest.len().saturating_sub(1));
        let mut dotted = python_module(file);
        for class in classes {
            dotted.push('.');
            dotted.push_str(class);
        }
        format!("{dotted}::{}", name.first().unwrap_or(&""))
    };
    let mut merged: Vec<(String, TestResult)> = Vec::new();
    for case in document.descendants().filter(|n| n.has_tag_name("testcase")) {
        let class = case.attribute("classname").unwrap_or("");
        let full = case.attribute("name").unwrap_or("");
        let (base, parameters) = match full.split_once('[') {
            Some((base, rest)) => (base, Some(rest.trim_end_matches(']'))),
            None => (full, None),
        };
        let duration = case.attribute("time").and_then(|t| t.parse::<f64>().ok());
        let problem = case.children().find(|n| n.has_tag_name("failure") || n.has_tag_name("error"));
        let skipped = case.children().any(|n| n.has_tag_name("skipped"));
        let outcome = if problem.is_some() { Outcome::Failed } else if skipped { Outcome::Skipped } else { Outcome::Passed };
        let message = problem.and_then(|p| p.attribute("message")).unwrap_or("").to_string();
        let stack = problem.and_then(|p| p.text()).unwrap_or("").trim().to_string();
        let output = case.children().filter(|n| n.has_tag_name("system-out") || n.has_tag_name("system-err")).filter_map(|n| n.text()).collect::<Vec<_>>().join("\n");
        let key = format!("{class}::{base}");
        let index = match merged.iter().position(|(k, _)| *k == key) {
            Some(index) => index,
            None => {
                merged.push((key.clone(), TestResult::new(Outcome::NotRun)));
                merged.len() - 1
            }
        };
        let entry = &mut merged[index].1;
        match parameters {
            Some(parameters) => {
                if entry.outcome == Outcome::NotRun {
                    entry.outcome = outcome;
                }
                entry.add_case(CaseResult { name: format!("[{parameters}]"), outcome, duration, message, stack });
            }
            None => *entry = TestResult { outcome, duration, message, stack, output, cases: vec![] },
        }
    }
    let mut events = Vec::new();
    for (key, result) in merged {
        match plan.known.iter().find(|t| key_of(t) == key) {
            Some(case) => events.push(Event::Result { id: case.id.clone(), result }),
            None => {
                let (class, name) = key.split_once("::").unwrap_or(("", &key));
                let mut case = runtime_case(plan, &key, vec![class.to_string()]);
                case.name = name.to_string();
                events.push(Event::Discovered(case.clone()));
                events.push(Event::Result { id: case.id, result });
            }
        }
    }
    events
}

/// Results of a Jest / Vitest JSON report.
pub fn jest_events(plan: &RunPlan, json: &str) -> Vec<Event> {
    let Ok(report) = serde_json::from_str::<serde_json::Value>(json) else { return vec![] };
    let mut events = Vec::new();
    for file in report.get("testResults").and_then(|r| r.as_array()).into_iter().flatten() {
        let path = PathBuf::from(file.get("name").and_then(|n| n.as_str()).unwrap_or(""));
        let file_failure = file.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string();
        for assertion in file.get("assertionResults").and_then(|a| a.as_array()).into_iter().flatten() {
            let title = assertion.get("title").and_then(|t| t.as_str()).unwrap_or("").to_string();
            let ancestors: Vec<String> = assertion.get("ancestorTitles").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
            let runner_name = ancestors.iter().cloned().chain(std::iter::once(title.clone())).collect::<Vec<_>>().join(" ");
            let outcome = match assertion.get("status").and_then(|s| s.as_str()).unwrap_or("") {
                "passed" => Outcome::Passed,
                "failed" => Outcome::Failed,
                _ => Outcome::Skipped,
            };
            let mut result = TestResult::new(outcome);
            result.duration = assertion.get("duration").and_then(|d| d.as_f64()).map(|ms| ms / 1000.0);
            let failures: Vec<String> = assertion.get("failureMessages").and_then(|f| f.as_array()).into_iter().flatten().filter_map(|m| m.as_str().map(String::from)).collect();
            if outcome == Outcome::Failed {
                let text = failures.join("\n");
                result.message = text.lines().take_while(|l| !l.trim_start().starts_with("at ")).collect::<Vec<_>>().join("\n").trim().to_string();
                result.stack = text;
            }
            let same_file = |t: &&TestCase| path.as_os_str().is_empty() || t.file == path || path.ends_with(t.file.strip_prefix(&plan.dir).unwrap_or(&t.file));
            let case = plan.known.iter().filter(same_file).find(|t| t.runner_name == runner_name).cloned();
            let case = match case {
                Some(case) => case,
                None => {
                    let relative = path.strip_prefix(&plan.dir).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                    let mut case = runtime_case(plan, &runner_name, std::iter::once(relative).chain(ancestors).collect());
                    case.name = title;
                    case.file = path.clone();
                    events.push(Event::Discovered(case.clone()));
                    case
                }
            };
            events.push(Event::Result { id: case.id, result });
        }
        // A file that did not even load (syntax error, missing module): its tests failed.
        if file.get("assertionResults").and_then(|a| a.as_array()).is_none_or(|a| a.is_empty()) && !file_failure.is_empty() {
            for case in plan.known.iter().filter(|t| t.file == path) {
                let mut result = TestResult::new(Outcome::Failed);
                result.message = file_failure.lines().next().unwrap_or("").to_string();
                result.stack = file_failure.clone();
                events.push(Event::Result { id: case.id.clone(), result });
            }
        }
    }
    events
}

/// Runs a plan to completion (blocking: call from a worker thread). `output` gets the
/// runner's console, `event` the results as they come.
pub fn run(
    paths: &super::paths::WorkspacePaths,
    env: &super::sdk::DotnetEnv,
    plan: &RunPlan,
    cancel: &super::process::CancelToken,
    output: impl Fn(String, bool) + Send + Sync + 'static,
    event: impl Fn(Event) + Send + Sync + 'static,
) -> super::Res<Option<i32>> {
    run_with_env(paths, env, plan, &[], cancel, output, event)
}

/// `run` with more environment variables (`VSTEST_HOST_DEBUG=1` to debug the tests).
pub fn run_with_env(
    paths: &super::paths::WorkspacePaths,
    env: &super::sdk::DotnetEnv,
    plan: &RunPlan,
    extra_env: &[(String, String)],
    cancel: &super::process::CancelToken,
    output: impl Fn(String, bool) + Send + Sync + 'static,
    event: impl Fn(Event) + Send + Sync + 'static,
) -> super::Res<Option<i32>> {
    use std::sync::{Arc, Mutex};
    let run_dir = paths.cache.join("test-results").join(format!("{}", std::process::id()));
    let _ = std::fs::create_dir_all(&run_dir);
    let report = run_dir.join(match plan.framework {
        Framework::DotNet => "results.trx",
        Framework::Pytest => "results.xml",
        _ => "results.json",
    });
    let _ = std::fs::remove_file(&report);
    let command = command(plan, &report);
    let spec = match plan.framework {
        Framework::DotNet => {
            let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
            env.dotnet(&args, Some(&plan.dir))?
        }
        _ => super::build::step_process(paths, &super::build::Step { program: command.program.clone(), args: command.args.clone() }, &plan.dir)?,
    };
    let mut spec = spec;
    spec.env.extend(extra_env.iter().cloned());
    output(spec.display(), false);
    let collector = Arc::new(Mutex::new(Collector::default()));
    let (sink, line_plan) = (collector.clone(), Arc::new(plan.clone()));
    let event = Arc::new(event);
    let line_event = event.clone();
    let code = super::process::run(&spec, cancel, move |line, is_error| {
        // Go prints JSON events: their "output" text is what a person wants to read.
        if line_plan.framework == Framework::Go {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(line) {
                if let Some(text) = json.get("Output").and_then(|o| o.as_str()) {
                    output(text.trim_end_matches('\n').to_string(), false);
                }
            } else {
                output(line.to_string(), is_error);
            }
        } else {
            output(line.to_string(), is_error);
        }
        let events = sink.lock().unwrap_or_else(|p| p.into_inner()).line(&line_plan, line);
        for e in events {
            line_event(e);
        }
    })?;
    let events = collector.lock().unwrap_or_else(|p| p.into_inner()).finish(plan, &report);
    for e in events {
        event(e);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(framework: Framework, known: Vec<TestCase>) -> RunPlan {
        RunPlan { project: PathBuf::from("/p/App.Tests.csproj"), framework, dir: PathBuf::from("/p"), tests: vec![], known, configuration: "Debug".into() }
    }

    #[test]
    fn finds_dotnet_tests() {
        let source = r#"
using Xunit;
namespace App.Tests.Math;

public class CalculatorTests
{
    [Fact]
    public void Adds() { }

    [Theory]
    [InlineData(1, 2)]
    [InlineData(3, 4)]
    public void Compares(int a, int b) { }

    [Fact(Skip = "later")] public void Later() { }

    public void Helper() { }

    [NUnit.Framework.TestCase(1,
        2)]
    public void Cases(int a, int b) { }
}
"#;
        let found = dotnet_tests(source);
        let names: Vec<&str> = found.iter().map(|f| f.runner_name.as_str()).collect();
        assert_eq!(names, ["App.Tests.Math.CalculatorTests.Adds", "App.Tests.Math.CalculatorTests.Compares", "App.Tests.Math.CalculatorTests.Later", "App.Tests.Math.CalculatorTests.Cases"]);
        assert_eq!(found[0].groups, ["App.Tests.Math", "CalculatorTests"]);
        assert_eq!(found[0].line, 8);
    }

    #[test]
    fn finds_rust_go_and_js_tests() {
        let rust = "fn helper() {}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn adds() {}\n\n    #[tokio::test]\n    async fn fetches() {}\n}\n";
        let found = rust_tests(rust, "net::http");
        let names: Vec<&str> = found.iter().map(|f| f.runner_name.as_str()).collect();
        assert_eq!(names, ["net::http::tests::adds", "net::http::tests::fetches"]);
        assert_eq!(rust_module_path(Path::new("/c"), Path::new("/c/src/net/mod.rs")), "net");
        assert_eq!(rust_module_path(Path::new("/c"), Path::new("/c/src/lib.rs")), "");
        assert_eq!(rust_target("tests/api.rs"), "tests/api.rs");

        let go = "package calc\n\nfunc TestAdd(t *testing.T) {}\nfunc TestMain(m *testing.M) {}\nfunc Testable(t *testing.T) {}\nfunc helper() {}\n";
        let names: Vec<String> = go_tests(go).into_iter().map(|f| f.runner_name).collect();
        assert_eq!(names, ["TestAdd"]);

        let js = "import { describe, it, expect } from 'vitest'\n// it('not a test')\ndescribe('Store', () => {\n  it(\"adds (a) user\", () => { expect(f('x)')).toBe(1) })\n  describe.skip('find', () => {\n    test.each([1])('by id', () => {})\n  })\n})\ntest(`top`, () => {})\n";
        let found = js_tests(js);
        let names: Vec<(&str, usize)> = found.iter().map(|f| (f.runner_name.as_str(), f.line)).collect();
        assert_eq!(names, [("Store adds (a) user", 4), ("top", 9)]);
        assert!(is_js_test_file(Path::new("/w/src/store.test.ts")) && !is_js_test_file(Path::new("/w/src/store.ts")));
    }

    #[test]
    fn finds_and_reads_python_tests() {
        let source = "import unittest\n\ndef test_adds():\n    assert 1 + 1 == 2\n\ndef helper():\n    pass\n\nclass TestStore:\n    def test_finds(self):\n        pass\n\n    def setup_method(self):\n        pass\n\nclass CalcTests(unittest.TestCase):\n    def test_divides(self):\n        pass\n";
        let pytest: Vec<(String, usize)> = python_tests(source, "tests/test_calc.py", Framework::Pytest).into_iter().map(|f| (f.runner_name, f.line)).collect();
        assert_eq!(pytest, [("tests/test_calc.py::test_adds".to_string(), 3), ("tests/test_calc.py::TestStore::test_finds".to_string(), 10), ("tests/test_calc.py::CalcTests::test_divides".to_string(), 17)]);
        let unittest: Vec<String> = python_tests(source, "tests/test_calc.py", Framework::Unittest).into_iter().map(|f| f.runner_name).collect();
        assert_eq!(unittest, ["tests.test_calc.CalcTests.test_divides"]);
        assert!(is_python_test_file(Path::new("/p/tests/test_calc.py"), Framework::Pytest));
        assert!(!is_python_test_file(Path::new("/p/.venv/lib/test_x.py"), Framework::Pytest));
        assert!(!is_python_test_file(Path::new("/p/testing.py"), Framework::Pytest));

        // pytest's JUnit report, with a parametrized test and a failure.
        let case = |runner: &str, name: &str| TestCase { id: runner.into(), name: name.into(), groups: vec![], runner_name: runner.into(), file: "/p/tests/test_calc.py".into(), line: 1, project: "/p/pyproject.toml".into(), framework: Framework::Pytest };
        let known = vec![case("tests/test_calc.py::test_adds", "test_adds"), case("tests/test_calc.py::TestStore::test_finds", "test_finds")];
        let xml = r#"<?xml version="1.0"?><testsuites><testsuite name="pytest">
            <testcase classname="tests.test_calc" name="test_adds[1-2]" time="0.001"/>
            <testcase classname="tests.test_calc" name="test_adds[2-3]" time="0.002"><failure message="assert 5 == 4">tests/test_calc.py:4: AssertionError</failure></testcase>
            <testcase classname="tests.test_calc.TestStore" name="test_finds" time="0.01"><skipped message="later"/></testcase>
        </testsuite></testsuites>"#;
        let events = junit_events(&plan(Framework::Pytest, known), xml);
        let result = |id: &str| events.iter().find_map(|e| match e { Event::Result { id: i, result } if i == id => Some(result.clone()), _ => None }).unwrap();
        let adds = result("tests/test_calc.py::test_adds");
        assert_eq!((adds.outcome, adds.cases.len()), (Outcome::Failed, 2));
        assert!(adds.message.contains("assert 5 == 4"), "{}", adds.message);
        assert_eq!(result("tests/test_calc.py::TestStore::test_finds").outcome, Outcome::Skipped);

        // unittest's console.
        let known = vec![TestCase { framework: Framework::Unittest, ..case("tests.test_calc.CalcTests.test_divides", "test_divides") }];
        let plan = plan(Framework::Unittest, known);
        let mut collector = Collector::default();
        for line in ["test_divides (tests.test_calc.CalcTests.test_divides) ... FAIL", "", "======================================================================", "FAIL: test_divides (tests.test_calc.CalcTests.test_divides)", "----------------------------------------------------------------------", "Traceback (most recent call last):", "  File \"tests/test_calc.py\", line 18, in test_divides", "AssertionError: 1 != 2", "", "----------------------------------------------------------------------", "Ran 1 test in 0.001s"] {
            collector.line(&plan, line);
        }
        let events = collector.finish(&plan, Path::new("/none"));
        let Event::Result { result, .. } = &events[0] else { panic!("{events:?}") };
        assert_eq!(result.outcome, Outcome::Failed);
        assert_eq!(result.message, "AssertionError: 1 != 2");
        assert!(result.stack.starts_with("Traceback"));
    }

    #[test]
    fn commands_and_filters() {
        let case = TestCase { id: "x".into(), name: "Adds".into(), groups: vec![], runner_name: "App.Tests.CalculatorTests.Adds".into(), file: "/p/A.cs".into(), line: 3, project: "/p/App.Tests.csproj".into(), framework: Framework::DotNet };
        let mut plan = plan(Framework::DotNet, vec![case.clone()]);
        plan.tests = vec![case];
        let command = command(&plan, Path::new("/tmp/run/results.trx"));
        assert_eq!(command.program, "dotnet");
        let filter = command.args.iter().skip_while(|a| *a != "--filter").nth(1).unwrap();
        assert_eq!(filter, "FullyQualifiedName=App.Tests.CalculatorTests.Adds|FullyQualifiedName~App.Tests.CalculatorTests.Adds\\(");
        assert!(command.args.contains(&"trx;LogFileName=results.trx".to_string()));
    }

    #[test]
    fn reads_trx() {
        let known = vec![TestCase { id: "/p/App.Tests.csproj|App.Tests.CalcTests.Adds".into(), name: "Adds".into(), groups: vec![], runner_name: "App.Tests.CalcTests.Adds".into(), file: "/p/A.cs".into(), line: 3, project: "/p/App.Tests.csproj".into(), framework: Framework::DotNet }];
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<TestRun xmlns="http://microsoft.com/schemas/VisualStudio/TeamTest/2010">
  <Results>
    <UnitTestResult testId="a" testName="App.Tests.CalcTests.Adds" outcome="Passed" duration="00:00:00.0123000" />
    <UnitTestResult testId="b" testName="App.Tests.CalcTests.Compares(a: 1, b: 2)" outcome="Passed" duration="00:00:00.0010000" />
    <UnitTestResult testId="c" testName="App.Tests.CalcTests.Compares(a: 3, b: 4)" outcome="Failed" duration="00:00:00.0020000">
      <Output><StdOut>hello</StdOut><ErrorInfo><Message>Assert.Equal() Failure</Message><StackTrace>at App.Tests.CalcTests.Compares() in /p/A.cs:line 14</StackTrace></ErrorInfo></Output>
    </UnitTestResult>
  </Results>
  <TestDefinitions>
    <UnitTest name="Adds" id="a"><TestMethod className="App.Tests.CalcTests" name="Adds" /></UnitTest>
    <UnitTest name="Compares(a: 1, b: 2)" id="b"><TestMethod className="App.Tests.CalcTests, App.Tests" name="Compares" /></UnitTest>
    <UnitTest name="Compares(a: 3, b: 4)" id="c"><TestMethod className="App.Tests.CalcTests" name="Compares" /></UnitTest>
  </TestDefinitions>
</TestRun>"#;
        let events = trx_events(&plan(Framework::DotNet, known), xml);
        let results: Vec<(&str, Outcome, usize)> = events.iter().filter_map(|e| match e {
            Event::Result { id, result } => Some((id.as_str(), result.outcome, result.cases.len())),
            _ => None,
        }).collect();
        assert_eq!(results, [("/p/App.Tests.csproj|App.Tests.CalcTests.Adds", Outcome::Passed, 0), ("/p/App.Tests.csproj|App.Tests.CalcTests.Compares", Outcome::Failed, 2)]);
        // Compares was not found by the scan: it is added.
        assert!(events.iter().any(|e| matches!(e, Event::Discovered(c) if c.name == "Compares" && c.groups == ["App", "Tests"] || matches!(e, Event::Discovered(c) if c.groups.last().map(String::as_str) == Some("CalcTests")))));
        let failed = events.iter().find_map(|e| match e {
            Event::Result { result, .. } if result.outcome == Outcome::Failed => Some(result.clone()),
            _ => None,
        }).unwrap();
        assert!(failed.message.contains("Assert.Equal() Failure") && failed.stack.contains("line 14") && failed.output.contains("hello"));
        assert_eq!(trx_duration("00:01:02.5"), Some(62.5));
    }

    #[test]
    fn reads_cargo_and_go_output() {
        let adds = TestCase { id: "r1".into(), name: "adds".into(), groups: vec!["src".into(), "tests".into()], runner_name: "tests::adds".into(), file: "/p/src/lib.rs".into(), line: 8, project: "/p/Cargo.toml".into(), framework: Framework::Rust };
        let panics = TestCase { id: "r2".into(), name: "panics".into(), runner_name: "tests::panics".into(), line: 14, ..adds.clone() };
        let plan_rust = plan(Framework::Rust, vec![adds, panics]);
        let mut collector = Collector::default();
        for line in [
            "     Running unittests src/lib.rs (target/debug/deps/calc-1234)",
            "running 2 tests",
            "test tests::adds ... FAILED",
            "test tests::generated ... ok",
            "test tests::panics - should panic ... ok",
            "",
            "failures:",
            "",
            "---- tests::adds stdout ----",
            "",
            "thread 'tests::adds' panicked at src/lib.rs:9:9:",
            "assertion `left == right` failed",
            "  left: 3",
            "stack backtrace:",
            "   0: rust_begin_unwind",
            "",
            "failures:",
            "    tests::adds",
            "test result: FAILED. 1 passed; 1 failed",
        ] {
            collector.line(&plan_rust, line);
        }
        let events = collector.finish(&plan_rust, Path::new("/none"));
        let adds = events.iter().find_map(|e| match e {
            Event::Result { id, result } if id == "r1" => Some(result.clone()),
            _ => None,
        }).unwrap();
        assert_eq!(adds.outcome, Outcome::Failed);
        assert!(adds.message.contains("assertion `left == right` failed") && !adds.message.contains("backtrace"), "{}", adds.message);
        assert!(events.iter().any(|e| matches!(e, Event::Result { id, result } if id == "r2" && result.outcome == Outcome::Passed)));
        assert!(!events.iter().any(|e| matches!(e, Event::Discovered(c) if c.runner_name.contains("should panic"))));
        assert!(events.iter().any(|e| matches!(e, Event::Discovered(c) if c.runner_name == "tests::generated")));

        let known = vec![TestCase { id: "g1".into(), name: "TestAdd".into(), groups: vec![".".into()], runner_name: "TestAdd".into(), file: "/p/calc_test.go".into(), line: 3, project: "/p/go.mod".into(), framework: Framework::Go }];
        let plan_go = plan(Framework::Go, known);
        let mut collector = Collector::default();
        let mut events = Vec::new();
        for line in [
            r#"{"Action":"run","Package":"example.com/calc","Test":"TestAdd"}"#,
            r#"{"Action":"output","Package":"example.com/calc","Test":"TestAdd","Output":"=== RUN   TestAdd\n"}"#,
            r#"{"Action":"output","Package":"example.com/calc","Test":"TestAdd/negative","Output":"    calc_test.go:9: got 1, want 2\n"}"#,
            r#"{"Action":"fail","Package":"example.com/calc","Test":"TestAdd/negative","Elapsed":0.01}"#,
            r#"{"Action":"fail","Package":"example.com/calc","Test":"TestAdd","Elapsed":0.02}"#,
        ] {
            events.extend(collector.line(&plan_go, line));
        }
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], Event::Result { id, result } if id == "g1" && result.cases[0].name == "negative" && result.cases[0].stack.contains("got 1")));
        assert!(matches!(&events[1], Event::Result { result, .. } if result.outcome == Outcome::Failed && result.duration == Some(0.02)));
    }

    #[test]
    fn reads_jest_json() {
        let known = vec![TestCase { id: "j1".into(), name: "adds a user".into(), groups: vec!["src/store.test.ts".into(), "Store".into()], runner_name: "Store adds a user".into(), file: "/p/src/store.test.ts".into(), line: 4, project: "/p/package.json".into(), framework: Framework::Vitest }];
        let json = r#"{"testResults":[{"name":"/p/src/store.test.ts","message":"","assertionResults":[
            {"ancestorTitles":["Store"],"title":"adds a user","status":"failed","duration":12,"failureMessages":["AssertionError: expected 1 to be 2\n    at /p/src/store.test.ts:5:20"]},
            {"ancestorTitles":["Store"],"title":"finds","status":"passed","duration":3,"failureMessages":[]}]}]}"#;
        let events = jest_events(&plan(Framework::Vitest, known), json);
        assert!(matches!(&events[0], Event::Result { id, result } if id == "j1" && result.message == "AssertionError: expected 1 to be 2" && result.duration == Some(0.012)));
        assert!(events.iter().any(|e| matches!(e, Event::Discovered(c) if c.name == "finds" && c.groups == ["src/store.test.ts", "Store"])));
    }
}
