//! Code coverage of a test run: .NET with coverlet (`dotnet test --collect "XPlat Code
//! Coverage"`, Cobertura XML) and Go (`go test -coverprofile`). Reports are read into one model
//! (assembly › namespace › class › method, lines with their hits and branches) and into a map
//! of each file's lines (covered, partly covered, not covered) for the editor's gutter.

use super::unittest::{Collector, Event, Framework, RunPlan};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// One line of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineHit {
    /// 1-based.
    pub line: usize,
    pub hits: u64,
    /// Branches (covered, total) when the line has any.
    pub branches: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineState {
    Covered,
    Partial,
    Uncovered,
}

impl LineHit {
    pub fn state(&self) -> LineState {
        match (self.hits, self.branches) {
            (0, _) => LineState::Uncovered,
            (_, Some((covered, total))) if covered < total => LineState::Partial,
            _ => LineState::Covered,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodCoverage {
    /// "Sign", "SlowAddAsync", "Describe (lambda)".
    pub name: String,
    pub signature: String,
    pub lines: Vec<LineHit>,
}

impl MethodCoverage {
    /// Its first line, where "go to" opens.
    pub fn line(&self) -> usize {
        self.lines.iter().map(|l| l.line).min().unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassCoverage {
    /// "Calc.Calculator".
    pub name: String,
    pub file: PathBuf,
    pub methods: Vec<MethodCoverage>,
    pub lines: Vec<LineHit>,
}

impl ClassCoverage {
    pub fn namespace(&self) -> &str {
        self.name.rsplit_once('.').map(|(n, _)| n).unwrap_or("")
    }

    pub fn short_name(&self) -> &str {
        self.name.rsplit_once('.').map(|(_, n)| n).unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyCoverage {
    pub name: String,
    pub classes: Vec<ClassCoverage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverageReport {
    pub assemblies: Vec<AssemblyCoverage>,
}

/// Covered and coverable lines and branches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub lines_covered: usize,
    pub lines: usize,
    pub branches_covered: usize,
    pub branches: usize,
}

impl Counts {
    pub fn of<'a>(lines: impl IntoIterator<Item = &'a LineHit>) -> Self {
        let mut counts = Counts::default();
        for line in lines {
            counts.lines += 1;
            counts.lines_covered += usize::from(line.hits > 0);
            if let Some((covered, total)) = line.branches {
                counts.branches += total as usize;
                counts.branches_covered += covered as usize;
            }
        }
        counts
    }

    pub fn add(&mut self, other: Counts) {
        self.lines_covered += other.lines_covered;
        self.lines += other.lines;
        self.branches_covered += other.branches_covered;
        self.branches += other.branches;
    }

    /// Line coverage in percent (100 when nothing is coverable).
    pub fn line_percent(&self) -> f32 {
        if self.lines == 0 { 100.0 } else { self.lines_covered as f32 * 100.0 / self.lines as f32 }
    }

    pub fn branch_percent(&self) -> f32 {
        if self.branches == 0 { 100.0 } else { self.branches_covered as f32 * 100.0 / self.branches as f32 }
    }
}

/// Adds the hits of `line` to the line of the same number in `lines` (sorted by line).
fn merge_line(lines: &mut Vec<LineHit>, line: LineHit) {
    match lines.binary_search_by_key(&line.line, |l| l.line) {
        Ok(at) => {
            let existing = &mut lines[at];
            existing.hits += line.hits;
            existing.branches = match (existing.branches, line.branches) {
                (Some((a, at)), Some((b, bt))) => Some((a.max(b), at.max(bt))),
                (a, b) => a.or(b),
            };
        }
        Err(at) => lines.insert(at, line),
    }
}

impl CoverageReport {
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for assembly in &self.assemblies {
            for class in &assembly.classes {
                counts.add(Counts::of(&class.lines));
            }
        }
        counts
    }

    /// Adds another report (another test project covering the same code): hits add up.
    pub fn merge(&mut self, other: CoverageReport) {
        for assembly in other.assemblies {
            let target = match self.assemblies.iter_mut().position(|a| a.name == assembly.name) {
                Some(at) => &mut self.assemblies[at],
                None => {
                    self.assemblies.push(AssemblyCoverage { name: assembly.name.clone(), classes: Vec::new() });
                    self.assemblies.last_mut().expect("pushed")
                }
            };
            for class in assembly.classes {
                match target.classes.iter_mut().find(|c| c.name == class.name && c.file == class.file) {
                    Some(existing) => {
                        for line in class.lines {
                            merge_line(&mut existing.lines, line);
                        }
                        for method in class.methods {
                            match existing.methods.iter_mut().find(|m| m.name == method.name && m.signature == method.signature) {
                                Some(m) => {
                                    for line in method.lines {
                                        merge_line(&mut m.lines, line);
                                    }
                                }
                                None => existing.methods.push(method),
                            }
                        }
                    }
                    None => target.classes.push(class),
                }
            }
        }
        self.assemblies.sort_by(|a, b| a.name.cmp(&b.name));
    }

    /// Each file's lines, sorted.
    pub fn file_lines(&self) -> HashMap<PathBuf, Vec<LineHit>> {
        let mut files: HashMap<PathBuf, Vec<LineHit>> = HashMap::new();
        for assembly in &self.assemblies {
            for class in &assembly.classes {
                let lines = files.entry(class.file.clone()).or_default();
                for line in &class.lines {
                    merge_line(lines, *line);
                }
            }
        }
        files
    }

    /// Forgets a file (it changed: its line numbers mean nothing any more).
    pub fn drop_file(&mut self, file: &Path) -> bool {
        let mut dropped = false;
        for assembly in &mut self.assemblies {
            let before = assembly.classes.len();
            assembly.classes.retain(|c| c.file != file);
            dropped |= assembly.classes.len() != before;
        }
        self.assemblies.retain(|a| !a.classes.is_empty());
        dropped
    }
}

// ------------------------------------------------------------------------------ Cobertura

/// "50% (1/2)" → (1, 2).
fn condition_coverage(text: &str) -> Option<(u32, u32)> {
    let inside = text.split_once('(')?.1.split_once(')')?.0;
    let (covered, total) = inside.split_once('/')?;
    Some((covered.trim().parse().ok()?, total.trim().parse().ok()?))
}

fn read_lines(node: roxmltree::Node) -> Vec<LineHit> {
    let mut lines = Vec::new();
    if let Some(list) = node.children().find(|n| n.has_tag_name("lines")) {
        for line in list.children().filter(|n| n.has_tag_name("line")) {
            let Some(number) = line.attribute("number").and_then(|n| n.parse::<usize>().ok()) else { continue };
            let hits = line.attribute("hits").and_then(|h| h.parse::<u64>().ok()).unwrap_or(0);
            let branch = line.attribute("branch").is_some_and(|b| b.eq_ignore_ascii_case("true"));
            let branches = if branch { line.attribute("condition-coverage").and_then(condition_coverage) } else { None };
            merge_line(&mut lines, LineHit { line: number, hits, branches });
        }
    }
    lines
}

/// The method a compiler-generated type stands for: `<SlowAddAsync>d__3` → `SlowAddAsync`,
/// a lambda `<Describe>b__0_0` → `Describe (lambda)`.
fn generated_name(class_suffix: &str, method: &str) -> String {
    let inner = |text: &str| text.strip_prefix('<').and_then(|t| t.split_once('>')).map(|(name, rest)| (name.to_string(), rest.to_string()));
    if let Some((name, rest)) = inner(method) {
        if !name.is_empty() {
            return if rest.starts_with("b__") { format!("{name} (lambda)") } else { name };
        }
    }
    if let Some((name, _)) = inner(class_suffix) {
        if !name.is_empty() && method == "MoveNext" {
            return name;
        }
    }
    method.to_string()
}

/// A Cobertura report (coverlet's, or any tool's).
pub fn parse_cobertura(xml: &str) -> Result<CoverageReport, String> {
    let document = roxmltree::Document::parse(xml).map_err(|e| format!("The coverage report could not be read: {e}"))?;
    let root = document.root_element();
    if !root.has_tag_name("coverage") {
        return Err("This is not a Cobertura coverage report.".into());
    }
    let sources: Vec<PathBuf> = root.descendants().filter(|n| n.has_tag_name("source")).filter_map(|n| n.text()).map(|t| PathBuf::from(t.trim())).collect();
    let resolve = |file: &str| -> PathBuf {
        let path = PathBuf::from(file);
        if path.is_absolute() {
            return path;
        }
        sources.iter().map(|s| s.join(&path)).find(|p| p.exists()).or_else(|| sources.first().map(|s| s.join(&path))).unwrap_or(path)
    };
    let mut report = CoverageReport::default();
    for package in root.descendants().filter(|n| n.has_tag_name("package")) {
        let mut assembly = AssemblyCoverage { name: package.attribute("name").unwrap_or("").to_string(), classes: Vec::new() };
        for class in package.descendants().filter(|n| n.has_tag_name("class")) {
            let full = class.attribute("name").unwrap_or("");
            // Nested and compiler-generated types belong to their outer class.
            let (outer, suffix) = full.split_once('/').unwrap_or((full, ""));
            let file = resolve(class.attribute("filename").unwrap_or(""));
            let lines = read_lines(class);
            let mut methods: Vec<MethodCoverage> = Vec::new();
            if let Some(list) = class.children().find(|n| n.has_tag_name("methods")) {
                for method in list.children().filter(|n| n.has_tag_name("method")) {
                    let name = generated_name(suffix, method.attribute("name").unwrap_or(""));
                    let signature = method.attribute("signature").unwrap_or("").to_string();
                    let method_lines = read_lines(method);
                    match methods.iter_mut().find(|m| m.name == name && m.signature == signature) {
                        Some(existing) => method_lines.into_iter().for_each(|l| merge_line(&mut existing.lines, l)),
                        None => methods.push(MethodCoverage { name, signature, lines: method_lines }),
                    }
                }
            }
            match assembly.classes.iter_mut().find(|c| c.name == outer && c.file == file) {
                Some(existing) => {
                    lines.into_iter().for_each(|l| merge_line(&mut existing.lines, l));
                    for method in methods {
                        match existing.methods.iter_mut().find(|m| m.name == method.name) {
                            Some(m) => method.lines.into_iter().for_each(|l| merge_line(&mut m.lines, l)),
                            None => existing.methods.push(method),
                        }
                    }
                }
                None => assembly.classes.push(ClassCoverage { name: outer.to_string(), file, methods, lines }),
            }
        }
        for class in &mut assembly.classes {
            class.methods.sort_by_key(|m| m.line());
        }
        assembly.classes.sort_by(|a, b| a.name.cmp(&b.name));
        report.assemblies.push(assembly);
    }
    report.assemblies.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(report)
}

// ------------------------------------------------------------------------------------- Go

/// The module path of a Go module (`module example.com/calc` in go.mod).
fn go_module(module_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(module_dir.join("go.mod")).ok()?;
    text.lines().find_map(|l| l.trim().strip_prefix("module ")).map(|m| m.trim().trim_matches('"').to_string())
}

/// A `go test -coverprofile` file: `example.com/calc/calc.go:3.24,5.2 1 1` blocks. Files are
/// grouped by package (namespace) under the module (assembly); lines covered by some blocks
/// and not others count as partly covered. Functions come from the sources.
pub fn parse_go_profile(text: &str, module_dir: &Path) -> CoverageReport {
    let module = go_module(module_dir).unwrap_or_default();
    // file → line → (blocks covering it, blocks with hits, max hits)
    let mut files: BTreeMap<String, BTreeMap<usize, (u32, u32, u64)>> = BTreeMap::new();
    for line in text.lines().skip_while(|l| l.starts_with("mode:")) {
        let Some((location, numbers)) = line.rsplit_once(':').and_then(|(file, rest)| Some((file, rest))) else { continue };
        let mut parts = numbers.split_whitespace();
        let (Some(range), Some(_statements), Some(count)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Some((start, end)) = range.split_once(',') else { continue };
        let (Some(start), Some(end)) = (start.split('.').next().and_then(|n| n.parse::<usize>().ok()), end.split('.').next().and_then(|n| n.parse::<usize>().ok())) else { continue };
        let Ok(count) = count.parse::<u64>() else { continue };
        let entry = files.entry(location.to_string()).or_default();
        for number in start..=end.max(start) {
            let state = entry.entry(number).or_insert((0, 0, 0));
            state.0 += 1;
            state.1 += u32::from(count > 0);
            state.2 = state.2.max(count);
        }
    }
    let mut assembly = AssemblyCoverage { name: if module.is_empty() { "module".into() } else { module.clone() }, classes: Vec::new() };
    for (file, lines) in files {
        let relative = file.strip_prefix(&module).map(|r| r.trim_start_matches('/')).unwrap_or(&file);
        let path = module_dir.join(relative);
        let package = Path::new(relative).parent().map(|p| p.to_string_lossy().replace('/', ".")).filter(|p| !p.is_empty()).unwrap_or_else(|| "(root)".into());
        // "pkg.sub.calc": the package as the namespace, the file (without .go) as the class.
        let name = format!("{package}.{}", Path::new(relative).file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        let hits: Vec<LineHit> = lines
            .into_iter()
            .map(|(line, (blocks, covered, max))| LineHit { line, hits: max, branches: (blocks > 1 && covered > 0 && covered < blocks).then_some((covered, blocks)) })
            .collect();
        // Functions: the lines from one `func` to the next.
        let mut methods: Vec<MethodCoverage> = Vec::new();
        if let Ok(source) = std::fs::read_to_string(&path) {
            let mut functions: Vec<(usize, String)> = super::syntax::extract_symbols(super::syntax::Language::Go, &source)
                .into_iter()
                .filter(|s| matches!(s.kind, super::syntax::SymbolKind::Function | super::syntax::SymbolKind::Method))
                .map(|s| (s.line, if s.container.is_empty() { s.name } else { format!("{}.{}", s.container, s.name) }))
                .collect();
            functions.sort();
            for (index, (start, function)) in functions.iter().enumerate() {
                let end = functions.get(index + 1).map(|(l, _)| *l).unwrap_or(usize::MAX);
                let inside: Vec<LineHit> = hits.iter().filter(|h| h.line >= *start && h.line < end).copied().collect();
                if !inside.is_empty() {
                    methods.push(MethodCoverage { name: function.clone(), signature: String::new(), lines: inside });
                }
            }
        }
        assembly.classes.push(ClassCoverage { name, file: path, methods, lines: hits });
    }
    CoverageReport { assemblies: if assembly.classes.is_empty() { vec![] } else { vec![assembly] } }
}

// --------------------------------------------------------------------------------- running

/// What a run with coverage gave besides the test results.
#[derive(Debug, Clone, Default)]
pub struct CoverageOutcome {
    pub report: CoverageReport,
    /// How many reports were read (0: the collector did not run).
    pub reports: usize,
}

/// Which projects can be run with coverage.
pub fn supported(framework: Framework) -> bool {
    matches!(framework, Framework::DotNet | Framework::Go)
}

/// `coverage.cobertura.xml` files under a folder.
fn find_reports(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == "coverage.cobertura.xml") {
                found.push(path);
            }
        }
    }
    found
}

/// Runs a plan with coverage (blocking, like `unittest::run`): the test results go to `event`,
/// the coverage comes back.
pub fn run(
    paths: &super::paths::WorkspacePaths,
    env: &super::sdk::DotnetEnv,
    plan: &RunPlan,
    cancel: &super::process::CancelToken,
    output: impl Fn(String, bool) + Send + Sync + 'static,
    event: impl Fn(Event) + Send + Sync + 'static,
) -> super::Res<(Option<i32>, CoverageOutcome)> {
    use std::sync::{Arc, Mutex};
    if !supported(plan.framework) {
        return Err(format!("Coverage is collected for .NET and Go tests, not for {}.", plan.framework.label()));
    }
    static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let run_dir = paths.cache.join("coverage").join(format!("{}-{}", std::process::id(), RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&run_dir);
    std::fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    let report = run_dir.join(if plan.framework == Framework::DotNet { "results.trx" } else { "results.json" });
    let profile = run_dir.join("cover.out");
    let mut command = super::unittest::command(plan, &report);
    let spec = match plan.framework {
        Framework::DotNet => {
            command.args.extend(["--collect".to_string(), "XPlat Code Coverage".to_string()]);
            let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
            env.dotnet(&args, Some(&plan.dir))?
        }
        _ => {
            // go test -json -count=1 -coverprofile=… ./…
            command.args.insert(3, format!("-coverprofile={}", profile.to_string_lossy()));
            super::build::step_process(paths, &super::build::Step { program: command.program.clone(), args: command.args.clone() }, &plan.dir)?
        }
    };
    output(spec.display(), false);
    let collector = Arc::new(Mutex::new(Collector::default()));
    let (sink, line_plan) = (collector.clone(), Arc::new(plan.clone()));
    let event = Arc::new(event);
    let line_event = event.clone();
    let code = super::process::run(&spec, cancel, move |line, is_error| {
        if line_plan.framework == Framework::Go {
            match serde_json::from_str::<serde_json::Value>(line).ok().and_then(|j| j.get("Output").and_then(|o| o.as_str()).map(str::to_string)) {
                Some(text) => output(text.trim_end_matches('\n').to_string(), false),
                None => output(line.to_string(), is_error),
            }
        } else {
            output(line.to_string(), is_error);
        }
        let events = sink.lock().unwrap_or_else(|p| p.into_inner()).line(&line_plan, line);
        for e in events {
            line_event(e);
        }
    })?;
    for e in collector.lock().unwrap_or_else(|p| p.into_inner()).finish(plan, &report) {
        event(e);
    }
    let mut outcome = CoverageOutcome::default();
    match plan.framework {
        Framework::DotNet => {
            for file in find_reports(&run_dir) {
                if let Ok(parsed) = std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|xml| parse_cobertura(&xml)) {
                    outcome.report.merge(parsed);
                    outcome.reports += 1;
                }
            }
        }
        _ => {
            if let Ok(text) = std::fs::read_to_string(&profile) {
                outcome.report = parse_go_profile(&text, &plan.dir);
                outcome.reports = 1;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&run_dir);
    Ok((code, outcome))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from a report coverlet wrote for a small library.
    const COBERTURA: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<coverage line-rate="0.275" branch-rate="0.125" version="1.9" timestamp="1796565347" lines-covered="11" lines-valid="40" branches-covered="1" branches-valid="8">
  <sources>
    <source>/src/Calc/</source>
  </sources>
  <packages>
    <package name="Calc" line-rate="0.275" branch-rate="0.125" complexity="22">
      <classes>
        <class name="Calc.Calculator" filename="Calculator.cs" line-rate="0.6363" branch-rate="0.25" complexity="6">
          <methods>
            <method name="Add" signature="(System.Int32,System.Int32)" line-rate="1" branch-rate="1" complexity="1">
              <lines><line number="5" hits="4" branch="False" /></lines>
            </method>
            <method name="Sign" signature="(System.Int32)" line-rate="0.5555" branch-rate="0.25" complexity="4">
              <lines>
                <line number="9" hits="1" branch="False" />
                <line number="10" hits="1" branch="True" condition-coverage="50% (1/2)"><conditions><condition number="7" type="jump" coverage="50%" /></conditions></line>
                <line number="14" hits="0" branch="True" condition-coverage="0% (0/2)" />
                <line number="15" hits="0" branch="False" />
              </lines>
            </method>
          </methods>
          <lines>
            <line number="5" hits="4" branch="False" />
            <line number="9" hits="1" branch="False" />
            <line number="10" hits="1" branch="True" condition-coverage="50% (1/2)" />
            <line number="14" hits="0" branch="True" condition-coverage="0% (0/2)" />
            <line number="15" hits="0" branch="False" />
          </lines>
        </class>
        <class name="Calc.Calculator/&lt;SlowAddAsync&gt;d__3" filename="Calculator.cs" line-rate="1" branch-rate="1" complexity="1">
          <methods>
            <method name="MoveNext" signature="()" line-rate="1" branch-rate="1" complexity="1">
              <lines><line number="22" hits="1" branch="False" /><line number="23" hits="1" branch="False" /></lines>
            </method>
          </methods>
          <lines><line number="22" hits="1" branch="False" /><line number="23" hits="1" branch="False" /></lines>
        </class>
        <class name="Calc.Hints/&lt;&gt;c" filename="Hints.cs" line-rate="0" branch-rate="1" complexity="1">
          <methods>
            <method name="&lt;Describe&gt;b__0_0" signature="(System.Int32,System.Int32)" line-rate="0" branch-rate="1" complexity="1">
              <lines><line number="11" hits="0" branch="False" /></lines>
            </method>
          </methods>
          <lines><line number="11" hits="0" branch="False" /></lines>
        </class>
      </classes>
    </package>
  </packages>
</coverage>"#;

    #[test]
    fn cobertura_reports() {
        let report = parse_cobertura(COBERTURA).unwrap();
        assert_eq!(report.assemblies.len(), 1);
        let classes: Vec<&str> = report.assemblies[0].classes.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(classes, ["Calc.Calculator", "Calc.Hints"], "nested and generated types go to their outer class");
        let calculator = &report.assemblies[0].classes[0];
        assert_eq!((calculator.namespace(), calculator.short_name(), calculator.file.clone()), ("Calc", "Calculator", PathBuf::from("/src/Calc/Calculator.cs")));
        let methods: Vec<(&str, usize)> = calculator.methods.iter().map(|m| (m.name.as_str(), m.line())).collect();
        assert_eq!(methods, [("Add", 5), ("Sign", 9), ("SlowAddAsync", 22)]);
        assert_eq!(report.assemblies[0].classes[1].methods[0].name, "Describe (lambda)");
        let counts = Counts::of(&calculator.lines);
        assert_eq!(counts, Counts { lines_covered: 5, lines: 7, branches_covered: 1, branches: 4 });
        assert_eq!(format!("{:.1}", counts.line_percent()), "71.4");
        assert_eq!(report.counts().lines, 8);
        // The gutter's view.
        let files = report.file_lines();
        let states: Vec<(usize, LineState)> = files[Path::new("/src/Calc/Calculator.cs")].iter().map(|l| (l.line, l.state())).collect();
        assert_eq!(states, [(5, LineState::Covered), (9, LineState::Covered), (10, LineState::Partial), (14, LineState::Uncovered), (15, LineState::Uncovered), (22, LineState::Covered), (23, LineState::Covered)]);
        assert!(parse_cobertura("<other/>").is_err() && parse_cobertura("not xml").is_err());
    }

    #[test]
    fn merging_and_dropping() {
        let mut report = parse_cobertura(COBERTURA).unwrap();
        // A second test project runs line 15.
        let other = COBERTURA.replace(r#"<line number="15" hits="0" branch="False" />"#, r#"<line number="15" hits="2" branch="False" />"#).replace(r#"condition-coverage="0% (0/2)""#, r#"condition-coverage="50% (1/2)""#);
        report.merge(parse_cobertura(&other).unwrap());
        let calculator = &report.assemblies[0].classes[0];
        let line = |n: usize| *calculator.lines.iter().find(|l| l.line == n).unwrap();
        assert_eq!((line(5).hits, line(15).hits, line(14).branches), (8, 2, Some((1, 2))));
        assert_eq!(calculator.methods.iter().find(|m| m.name == "Sign").unwrap().lines.iter().find(|l| l.line == 15).unwrap().hits, 2);
        assert!(report.drop_file(Path::new("/src/Calc/Calculator.cs")));
        assert_eq!(report.assemblies[0].classes.len(), 1);
        assert!(!report.drop_file(Path::new("/nowhere.cs")));
    }

    #[test]
    fn go_profiles() {
        let dir = std::env::temp_dir().join(format!("nextide-gocover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("calc")).unwrap();
        std::fs::write(dir.join("go.mod"), "module example.com/demo\n\ngo 1.22\n").unwrap();
        std::fs::write(dir.join("calc/calc.go"), "package calc\n\nfunc Add(a, b int) int {\n\treturn a + b\n}\n\nfunc Sign(v int) string {\n\tif v > 0 {\n\t\treturn \"positive\"\n\t}\n\treturn \"other\"\n}\n").unwrap();
        let profile = "mode: set\nexample.com/demo/calc/calc.go:3.24,5.2 1 1\nexample.com/demo/calc/calc.go:7.25,8.11 1 1\nexample.com/demo/calc/calc.go:8.11,10.3 1 1\nexample.com/demo/calc/calc.go:11.2,11.16 1 0\n";
        let report = parse_go_profile(profile, &dir);
        assert_eq!(report.assemblies[0].name, "example.com/demo");
        let class = &report.assemblies[0].classes[0];
        assert_eq!((class.name.as_str(), class.namespace(), class.short_name(), class.file.clone()), ("calc.calc", "calc", "calc", dir.join("calc/calc.go")));
        let states: Vec<(usize, LineState)> = class.lines.iter().map(|l| (l.line, l.state())).collect();
        assert_eq!(states, [(3, LineState::Covered), (4, LineState::Covered), (5, LineState::Covered), (7, LineState::Covered), (8, LineState::Covered), (9, LineState::Covered), (10, LineState::Covered), (11, LineState::Uncovered)]);
        assert_eq!(class.methods.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Add", "Sign"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
