//! The "Tests" tool window, like Rider's unit test explorer: the tests of every project in a
//! tree (project › namespace / module / file › class / describe › test), run all, a group, a
//! test or the failed ones, live status, durations, failure message, stack trace with links,
//! output; run icons in the editor gutter.

use super::app::{App, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::i18n::{tr, trf};
use crate::core::process::CancelToken;
use crate::core::unittest::{self, Event, Outcome, RunPlan, TestCase, TestResult};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct TestsState {
    /// Every test found, per project, in source order.
    pub cases: Vec<TestCase>,
    pub results: HashMap<String, TestResult>,
    pub running: Option<CancelToken>,
    /// Tests of the current run that have no result yet.
    pub pending: HashSet<String>,
    /// Selected row: a test id or a group key.
    pub selected: Option<String>,
    pub filter: String,
    pub failed_only: bool,
    pub collapsed: HashSet<String>,
    pub output: Vec<(String, bool)>,
    pub summary: Option<Summary>,
    pub scanning: usize,
    pub started: f64,
    /// Width of the tree, the details take the rest.
    pub tree_width: Option<f32>,
    /// Source locations found in the lines of stack traces and output (computed once).
    links: std::cell::RefCell<HashMap<String, Option<(PathBuf, usize)>>>,
    files: std::cell::OnceCell<Vec<PathBuf>>,
    /// The kind of the current (or last) run, and the tests it runs.
    pub mode: RunMode,
    run_ids: Vec<String>,
    /// "Run tests on save" and the result of the last continuous run.
    pub continuous: Continuous,
    continuous_loaded: bool,
    pub continuous_status: Option<ContinuousStatus>,
    /// A save asked for a continuous run: when (UI time) and which projects.
    continuous_due: Option<(f64, Vec<PathBuf>)>,
    /// How the tree is grouped.
    pub group: Grouping,
}

/// What a run is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunMode {
    #[default]
    Normal,
    /// With code coverage (Coverage window, gutter).
    Coverage,
    /// Started by a save: quiet, cancelled by the next save.
    Continuous,
}

/// "Run tests on save".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Continuous {
    #[default]
    Off,
    /// The test projects of the saved file's project and of the projects that reference it.
    Affected,
    All,
}

impl Continuous {
    fn key(self) -> &'static str {
        match self {
            Continuous::Off => "off",
            Continuous::Affected => "affected",
            Continuous::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Continuous::Off => "Off",
            Continuous::Affected => "Affected projects",
            Continuous::All => "All tests",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContinuousStatus {
    pub passed: usize,
    pub failed: usize,
    pub error: Option<String>,
    pub cancelled: bool,
}

/// How the tests tree is grouped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Grouping {
    /// Project › namespace › class (Rider's default).
    #[default]
    Project,
    /// Failed, passed, skipped, not run.
    Outcome,
    /// Slowest first, in duration bands.
    Duration,
}

/// Settings key: "Run tests on save" (off, affected, all).
pub const KEY_CONTINUOUS: &str = "tests.continuous";

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub not_run: usize,
    pub seconds: f64,
    pub cancelled: bool,
    pub error: Option<String>,
}

/// A line of the tree.
struct Row {
    key: String,
    depth: usize,
    label: String,
    /// The test, for test rows.
    case: Option<usize>,
    /// Test ids under this row.
    ids: Vec<String>,
    outcome: Outcome,
    duration: Option<f64>,
    expandable: bool,
    expanded: bool,
}

/// Gutter mark of the editor: a test or a class of tests on this line.
#[derive(Debug, Clone, PartialEq)]
pub struct TestMark {
    /// 1-based line.
    pub line: usize,
    pub ids: Vec<String>,
    pub outcome: Outcome,
    pub title: String,
}

pub fn outcome_glyph(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Failed => icons::CANCEL,
        Outcome::Running => icons::SYNC,
        Outcome::Passed => icons::CHECK_CIRCLE,
        Outcome::Skipped => icons::BLOCK,
        Outcome::NotRun => icons::RADIO_BUTTON_UNCHECKED,
    }
}

pub fn outcome_color(th: &Theme, outcome: Outcome) -> Color32 {
    match outcome {
        Outcome::Failed => th.c.error,
        Outcome::Running => th.c.primary,
        Outcome::Passed => th.c.success,
        Outcome::Skipped => th.c.warning,
        Outcome::NotRun => th.c.outline,
    }
}

/// Worst outcome of a set of tests: failed, running, passed (skipped ones aside), skipped, not run.
fn combine(outcomes: impl Iterator<Item = Outcome>) -> Outcome {
    let mut seen: Vec<Outcome> = outcomes.collect();
    seen.sort();
    seen.dedup();
    match seen.as_slice() {
        [] => Outcome::NotRun,
        list if list.contains(&Outcome::Failed) => Outcome::Failed,
        list if list.contains(&Outcome::Running) => Outcome::Running,
        list if list.contains(&Outcome::NotRun) && !list.contains(&Outcome::Passed) => Outcome::NotRun,
        list if list.contains(&Outcome::Passed) => Outcome::Passed,
        _ => Outcome::Skipped,
    }
}

fn format_duration(seconds: f64) -> String {
    if seconds < 1.0 {
        format!("{} ms", (seconds * 1000.0).round() as u64)
    } else if seconds < 60.0 {
        format!("{seconds:.2} s")
    } else {
        format!("{}:{:02} min", (seconds / 60.0) as u64, (seconds % 60.0) as u64)
    }
}

/// "file.cs:line 14", "at path/file.ts:12:5", "src/lib.rs:9:9", "calc_test.go:9:": a source
/// location in a stack trace or a failure message. `files`: the source files of the solution,
/// for paths relative to a project folder.
pub fn find_location(line: &str, root: Option<&Path>, files: &[PathBuf]) -> Option<(PathBuf, usize)> {
    for (written, number) in written_locations(line) {
        let path = PathBuf::from(written.trim_start_matches("file://"));
        let resolved = if path.is_absolute() { path } else { root.map(|r| r.join(&path)).unwrap_or(path) };
        if resolved.is_file() {
            return Some((resolved, number));
        }
        // Relative to a project folder below the root.
        let written = Path::new(written.trim_start_matches("./"));
        if written.is_relative() {
            if let Some(found) = files.iter().find(|p| p.ends_with(written)) {
                return Some((found.clone(), number));
            }
        }
    }
    None
}

/// The locations a line writes, as they are written: .NET's "in <path>:line N" (a drive and
/// spaces allowed), then "<path>:N".
fn written_locations(line: &str) -> Vec<(&str, usize)> {
    static PATTERNS: std::sync::OnceLock<[regex::Regex; 2]> = std::sync::OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            regex::Regex::new(r"in (?P<path>(?:[A-Za-z]:)?[^\s:][^:]*?\.[A-Za-z]+):line (?P<line>\d+)").expect("valid"),
            regex::Regex::new(r"(?P<path>(?:[A-Za-z]:)?[\w./\\~@+-]+\.(?:rs|go|ts|tsx|js|jsx|mjs|cjs|cs|fs|vb|cpp|cc|c|h|hpp|py)):(?P<line>\d+)").expect("valid"),
        ]
    });
    patterns.iter().filter_map(|p| p.captures(line)).filter_map(|c| Some((c.name("path")?.as_str(), c.name("line")?.as_str().parse().ok()?))).collect()
}

impl App {
    /// Looks for tests in the projects of the solution (or in one project), in the background.
    pub(super) fn discover_tests(&mut self, only: Option<PathBuf>) {
        let Some(solution) = self.solution.clone() else { return };
        let projects: Vec<_> = solution.projects.iter().filter(|p| only.as_ref().is_none_or(|o| &p.path == o)).filter(|p| unittest::framework(p).is_some()).cloned().collect();
        for project in projects {
            self.tests.scanning += 1;
            self.spawn(move |tx, _| {
                let cases = unittest::discover(&project);
                let _ = tx.send(Msg::TestsDiscovered(project.path.clone(), cases));
            });
        }
    }

    pub(super) fn on_tests_discovered(&mut self, project: PathBuf, cases: Vec<TestCase>) {
        self.tests.scanning = self.tests.scanning.saturating_sub(1);
        // Tests reported by the runner but not found in the source stay (data-driven ones…).
        let runtime: Vec<TestCase> = self.tests.cases.iter().filter(|c| c.project == project && c.line == 0 && !cases.iter().any(|n| n.id == c.id)).cloned().collect();
        self.tests.cases.retain(|c| c.project != project);
        self.tests.cases.extend(cases);
        self.tests.cases.extend(runtime);
        self.refresh_test_marks();
    }

    /// The project a file belongs to, among those with tests.
    fn test_project_of(&self, path: &Path) -> Option<PathBuf> {
        let solution = self.solution.as_ref()?;
        solution.projects.iter().filter(|p| unittest::framework(p).is_some() && path.starts_with(p.dir())).max_by_key(|p| p.dir().components().count()).map(|p| p.path.clone())
    }

    /// A file was saved: its project's tests may have changed.
    pub(super) fn tests_file_saved(&mut self, path: &Path) {
        if let Some(project) = self.test_project_of(path) {
            self.discover_tests(Some(project));
        }
    }

    /// Runs the given tests (empty: every test of the solution), project after project.
    pub(super) fn run_tests(&mut self, ids: Vec<String>) {
        self.run_tests_in(ids, RunMode::Normal, None);
    }

    /// `run_tests` with coverage, or as a continuous run (after a save: it does not take the
    /// focus and only runs `projects` when given).
    pub(super) fn run_tests_in(&mut self, ids: Vec<String>, mode: RunMode, projects: Option<Vec<PathBuf>>) {
        if self.tests.running.is_some() {
            if mode != RunMode::Continuous {
                self.toast("Tests are already running.", None);
            }
            return;
        }
        let Some(solution) = self.solution.clone() else { return };
        if mode != RunMode::Continuous {
            self.save_all();
        }
        let wanted: HashSet<&String> = ids.iter().collect();
        let mut plans: Vec<RunPlan> = Vec::new();
        for project in solution.projects.iter().filter(|p| projects.as_ref().is_none_or(|list| list.contains(&p.path))) {
            let Some(framework) = unittest::framework(project) else { continue };
            let known: Vec<TestCase> = self.tests.cases.iter().filter(|c| c.project == project.path).cloned().collect();
            let selected: Vec<TestCase> = known.iter().filter(|c| wanted.contains(&c.id)).cloned().collect();
            let all = ids.is_empty() || (!selected.is_empty() && selected.len() == known.len());
            if !all && selected.is_empty() {
                continue;
            }
            if all && known.is_empty() && !ids.is_empty() {
                continue;
            }
            plans.push(RunPlan { project: project.path.clone(), framework, dir: project.dir().to_path_buf(), tests: if all { vec![] } else { selected }, known, configuration: self.configuration.clone() });
        }
        if plans.is_empty() {
            if mode != RunMode::Continuous {
                self.toast("No tests to run.", None);
            }
            return;
        }
        // Everything that will run shows as running.
        self.tests.pending.clear();
        self.tests.run_ids.clear();
        for plan in &plans {
            let targets: Vec<&TestCase> = if plan.tests.is_empty() { plan.known.iter().collect() } else { plan.tests.iter().collect() };
            for case in targets {
                self.tests.run_ids.push(case.id.clone());
                self.tests.pending.insert(case.id.clone());
                self.tests.results.insert(case.id.clone(), TestResult::new(Outcome::Running));
            }
        }
        let cancel = CancelToken::new();
        self.tests.running = Some(cancel.clone());
        self.tests.output.clear();
        self.tests.summary = None;
        self.tests.links.borrow_mut().clear();
        self.tests.files = Default::default();
        self.tests.started = self.ctx.input(|i| i.time);
        self.tests.mode = mode;
        if mode == RunMode::Continuous {
            self.tests.continuous_status = None;
        } else {
            self.show_tool(Tool::Tests);
        }
        if mode == RunMode::Coverage {
            self.coverage_started();
        }
        self.refresh_test_marks();
        let (paths, env) = (self.paths.clone(), self.env.clone());
        self.spawn_or(|e| Msg::TestsFinished { cancelled: false, error: Some(e) }, move |tx, ctx| {
            let mut failure = None;
            let mut coverage = crate::core::coverage::CoverageReport::default();
            let mut without_collector: Vec<PathBuf> = Vec::new();
            for plan in plans {
                if cancel.is_cancelled() {
                    break;
                }
                let (out_tx, out_ctx) = (tx.clone(), ctx.clone());
                let (event_tx, event_ctx) = (tx.clone(), ctx.clone());
                let output = move |line, is_error| {
                    let _ = out_tx.send(Msg::TestOutput(line, is_error));
                    out_ctx.request_repaint();
                };
                let event = move |event| {
                    let _ = event_tx.send(Msg::TestEvent(event));
                    event_ctx.request_repaint();
                };
                let result = if mode == RunMode::Coverage && crate::core::coverage::supported(plan.framework) {
                    crate::core::coverage::run(&paths, &env, &plan, &cancel, output, event).map(|(code, outcome)| {
                        if outcome.reports == 0 && !cancel.is_cancelled() {
                            without_collector.push(plan.project.clone());
                        }
                        coverage.merge(outcome.report);
                        code
                    })
                } else {
                    unittest::run(&paths, &env, &plan, &cancel, output, event)
                };
                if let Err(error) = result {
                    failure = Some(error);
                    break;
                }
            }
            if mode == RunMode::Coverage {
                super::httpclient::send(tx, ctx, move |app| app.coverage_finished(coverage, without_collector));
            }
            let _ = tx.send(Msg::TestsFinished { cancelled: cancel.is_cancelled(), error: failure });
        });
    }

    pub(super) fn stop_tests(&mut self) {
        if let Some(cancel) = &self.tests.running {
            cancel.cancel();
        }
    }

    pub(super) fn on_test_event(&mut self, event: Event) {
        match event {
            Event::Discovered(case) => {
                if !self.tests.cases.iter().any(|c| c.id == case.id) {
                    self.tests.cases.push(case);
                }
            }
            Event::Result { id, result } => {
                // A sub-test (Go) arrives before its test: gather the cases.
                let entry = self.tests.results.entry(id.clone()).or_insert_with(|| TestResult::new(Outcome::Running));
                if result.outcome == Outcome::Running {
                    entry.cases.extend(result.cases);
                } else {
                    let cases = if result.cases.is_empty() { std::mem::take(&mut entry.cases) } else { result.cases.clone() };
                    let live_only = result.message.is_empty() && result.duration.is_none() && result.output.is_empty();
                    // A live console line ("Passed X") must not erase the details of the report.
                    if !(live_only && entry.outcome != Outcome::Running) {
                        *entry = TestResult { cases, ..result };
                    }
                    self.tests.pending.remove(&id);
                }
                self.refresh_test_marks();
            }
        }
    }

    pub(super) fn on_tests_finished(&mut self, cancelled: bool, error: Option<String>) {
        self.tests.running = None;
        // Tests the runner did not report (build failed, cancelled, filtered out).
        for id in std::mem::take(&mut self.tests.pending) {
            if let Some(result) = self.tests.results.get_mut(&id) {
                if result.outcome == Outcome::Running {
                    *result = TestResult::new(Outcome::NotRun);
                    result.message = if cancelled { tr("The run was stopped.").into() } else { tr("No result: the project may not have built, see the output.").into() };
                }
            }
        }
        let now = self.ctx.input(|i| i.time);
        let mut summary = Summary { seconds: now - self.tests.started, cancelled, error: error.clone(), ..Default::default() };
        for result in self.tests.results.values() {
            match result.outcome {
                Outcome::Passed => summary.passed += 1,
                Outcome::Failed => summary.failed += 1,
                Outcome::Skipped => summary.skipped += 1,
                _ => summary.not_run += 1,
            }
        }
        if self.tests.mode == RunMode::Continuous {
            // Quiet: a status in the status bar, no dialog, no focus taken.
            let outcome = |id: &String| self.tests.results.get(id).map(|r| r.outcome);
            self.tests.continuous_status = Some(ContinuousStatus {
                passed: self.tests.run_ids.iter().filter(|id| outcome(id) == Some(Outcome::Passed)).count(),
                failed: self.tests.run_ids.iter().filter(|id| outcome(id) == Some(Outcome::Failed)).count(),
                error: error.clone(),
                cancelled,
            });
        } else if let Some(error) = &error {
            self.error(error.clone());
        } else if summary.failed > 0 {
            // Rider selects the first failure.
            let first = self.tests.cases.iter().find(|c| self.tests.results.get(&c.id).is_some_and(|r| r.outcome == Outcome::Failed)).map(|c| c.id.clone());
            if first.is_some() {
                self.tests.selected = first;
            }
        }
        self.tests.summary = Some(summary);
        self.refresh_test_marks();
    }

    /// Run icons of the editor gutter, for the open documents.
    pub(super) fn refresh_test_marks(&mut self) {
        let cases = &self.tests.cases;
        let results = &self.tests.results;
        let outcome = |id: &str| results.get(id).map(|r| r.outcome).unwrap_or(Outcome::NotRun);
        for doc in self.docs.iter_mut() {
            let in_file: Vec<&TestCase> = cases.iter().filter(|c| c.line > 0 && crate::core::paths::same_path(&c.file, &doc.path)).collect();
            let mut marks: Vec<TestMark> = in_file.iter().map(|c| TestMark { line: c.line, ids: vec![c.id.clone()], outcome: outcome(&c.id), title: c.name.clone() }).collect();
            if !in_file.is_empty() {
                // Classes (and Rust test modules) whose tests are all here: run them together.
                for symbol in doc.symbols().iter().filter(|s| s.kind.is_type() || s.kind == crate::core::syntax::SymbolKind::Module) {
                    let prefix = if symbol.container.is_empty() { symbol.name.clone() } else { format!("{}.{}", symbol.container, symbol.name) };
                    let rust_prefix = prefix.replace('.', "::");
                    let ids: Vec<String> = in_file
                        .iter()
                        .filter(|c| c.runner_name.starts_with(&format!("{prefix}.")) || c.runner_name.starts_with(&format!("{rust_prefix}::")) || c.runner_name.contains(&format!("::{rust_prefix}::")))
                        .map(|c| c.id.clone())
                        .collect();
                    if !ids.is_empty() && !marks.iter().any(|m| m.line == symbol.line) {
                        let combined = combine(ids.iter().map(|id| outcome(id)));
                        marks.push(TestMark { line: symbol.line, ids, outcome: combined, title: symbol.name.clone() });
                    }
                }
            }
            marks.sort_by_key(|m| m.line);
            doc.test_marks = marks;
        }
    }

    /// The rows of the tree, with the filter applied.
    fn test_rows(&self) -> Vec<Row> {
        let solution = self.solution.as_ref();
        let filter = self.tests.filter.to_lowercase();
        let results = &self.tests.results;
        let outcome = |id: &str| results.get(id).map(|r| r.outcome).unwrap_or(Outcome::NotRun);
        let visible: Vec<(usize, &TestCase)> = self
            .tests
            .cases
            .iter()
            .enumerate()
            .filter(|(_, c)| filter.is_empty() || c.name.to_lowercase().contains(&filter) || c.groups.iter().any(|g| g.to_lowercase().contains(&filter)))
            .filter(|(_, c)| !self.tests.failed_only || outcome(&c.id) == Outcome::Failed)
            .collect();
        let mut rows = Vec::new();
        if self.tests.group != Grouping::Project {
            self.flat_group_rows(&mut rows, &visible, &filter, &outcome);
            return rows;
        }
        // Projects in the solution's order.
        let mut projects: Vec<PathBuf> = Vec::new();
        for (_, case) in &visible {
            if !projects.contains(&case.project) {
                projects.push(case.project.clone());
            }
        }
        for project in projects {
            let name = solution.and_then(|s| s.projects.iter().find(|p| p.path == project)).map(|p| p.name.clone()).unwrap_or_else(|| project.display().to_string());
            let in_project: Vec<(usize, &TestCase)> = visible.iter().filter(|(_, c)| c.project == project).cloned().collect();
            let key = format!("p|{}", project.display());
            let expanded = !self.tests.collapsed.contains(&key) || !filter.is_empty();
            let ids: Vec<String> = in_project.iter().map(|(_, c)| c.id.clone()).collect();
            rows.push(Row { key: key.clone(), depth: 0, label: format!("{name}  ·  {}", in_project.first().map(|(_, c)| c.framework.label()).unwrap_or("")), case: None, outcome: combine(ids.iter().map(|id| outcome(id))), duration: sum_durations(results, &ids), ids, expandable: true, expanded });
            if !expanded {
                continue;
            }
            self.group_rows(&mut rows, &key, 1, &in_project, &filter, &outcome);
        }
        rows
    }

    /// Grouped by outcome (failed first) or by duration (slowest first): one level of groups,
    /// the tests under them with their class.
    fn flat_group_rows(&self, rows: &mut Vec<Row>, visible: &[(usize, &TestCase)], filter: &str, outcome: &dyn Fn(&str) -> Outcome) {
        let results = &self.tests.results;
        let duration = |id: &str| results.get(id).and_then(|r| r.duration);
        let group_of = |case: &TestCase| -> (usize, &'static str) {
            match self.tests.group {
                Grouping::Outcome => match outcome(&case.id) {
                    Outcome::Failed => (0, "Failed"),
                    Outcome::Running => (1, "Running"),
                    Outcome::Passed => (2, "Passed"),
                    Outcome::Skipped => (3, "Skipped"),
                    Outcome::NotRun => (4, "Not run"),
                },
                _ => match duration(&case.id) {
                    Some(d) if d >= 1.0 => (0, "Slow (1 s and more)"),
                    Some(d) if d >= 0.1 => (1, "Medium (100 ms to 1 s)"),
                    Some(_) => (2, "Fast (under 100 ms)"),
                    None => (3, "No duration"),
                },
            }
        };
        let mut groups: Vec<(usize, &'static str)> = visible.iter().map(|(_, c)| group_of(c)).collect();
        groups.sort();
        groups.dedup();
        for (order, label) in groups {
            let mut inside: Vec<(usize, &TestCase)> = visible.iter().filter(|(_, c)| group_of(c).0 == order).cloned().collect();
            if self.tests.group == Grouping::Duration {
                inside.sort_by(|a, b| duration(&b.1.id).unwrap_or(0.0).total_cmp(&duration(&a.1.id).unwrap_or(0.0)));
            }
            let key = format!("g|{label}");
            let expanded = !self.tests.collapsed.contains(&key) || !filter.is_empty();
            let ids: Vec<String> = inside.iter().map(|(_, c)| c.id.clone()).collect();
            rows.push(Row { key: key.clone(), depth: 0, label: format!("{}  ·  {}", tr(label), inside.len()), case: None, outcome: combine(ids.iter().map(|id| outcome(id))), duration: sum_durations(results, &ids), ids, expandable: true, expanded });
            if !expanded {
                continue;
            }
            for (index, case) in inside {
                let class = case.groups.last().map(|g| format!("  ·  {g}")).unwrap_or_default();
                rows.push(Row { key: case.id.clone(), depth: 1, label: format!("{}{class}", case.name), case: Some(index), ids: vec![case.id.clone()], outcome: outcome(&case.id), duration: duration(&case.id), expandable: false, expanded: false });
            }
        }
    }

    /// "Export the results": a JUnit XML file of the last results, for CI tools and reports.
    fn export_test_results(&mut self) {
        let Some(path) = rfd::FileDialog::new().set_title(tr("Export the test results")).set_file_name("test-results.xml").add_filter("JUnit XML", &["xml"]).save_file() else { return };
        let xml = junit_xml(&self.tests.cases, &self.tests.results);
        match std::fs::write(&path, xml) {
            Ok(()) => self.toast(trf("Results written to {0}.", &[&path.display().to_string()]), None),
            Err(error) => self.error(trf("{0} could not be written: {1}", &[&path.display().to_string(), &error.to_string()])),
        }
    }

    fn group_rows(&self, rows: &mut Vec<Row>, parent: &str, depth: usize, cases: &[(usize, &TestCase)], filter: &str, outcome: &dyn Fn(&str) -> Outcome) {
        let level = depth - 1;
        // Tests directly at this level, then the sub-groups, in source order.
        let mut groups: Vec<String> = Vec::new();
        for (_, case) in cases {
            if let Some(group) = case.groups.get(level) {
                if !groups.contains(group) {
                    groups.push(group.clone());
                }
            }
        }
        for (index, case) in cases.iter().filter(|(_, c)| c.groups.len() == level) {
            let result = self.tests.results.get(&case.id);
            rows.push(Row { key: case.id.clone(), depth, label: case.name.clone(), case: Some(*index), ids: vec![case.id.clone()], outcome: outcome(&case.id), duration: result.and_then(|r| r.duration), expandable: false, expanded: false });
        }
        for group in groups {
            let inside: Vec<(usize, &TestCase)> = cases.iter().filter(|(_, c)| c.groups.get(level) == Some(&group)).cloned().collect();
            let key = format!("{parent}|{group}");
            let expanded = !self.tests.collapsed.contains(&key) || !filter.is_empty();
            let ids: Vec<String> = inside.iter().map(|(_, c)| c.id.clone()).collect();
            // Go: the package at the root of the module.
            let label = if group == "." { tr("(root package)").to_string() } else { group.clone() };
            rows.push(Row { key: key.clone(), depth, label, case: None, outcome: combine(ids.iter().map(|id| outcome(id))), duration: sum_durations(&self.tests.results, &ids), ids, expandable: true, expanded });
            if expanded {
                self.group_rows(rows, &key, depth + 1, &inside, filter, outcome);
            }
        }
    }

    pub(super) fn tests_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let running = self.tests.running.is_some();
        let has_solution = self.solution.is_some();

        // Toolbar.
        let mut run: Option<Vec<String>> = None;
        let mut run_coverage: Option<Vec<String>> = None;
        let mut continuous: Option<Continuous> = None;
        let mut export = false;
        self.load_continuous();
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add_enabled_ui(has_solution && !running, |ui| {
                if widgets::icon_button_colored(ui, &th, icons::PLAY_ARROW, "Run all tests", c.success, 30.0).clicked() {
                    run = Some(vec![]);
                }
                let failed: Vec<String> = self.tests.results.iter().filter(|(_, r)| r.outcome == Outcome::Failed).map(|(id, _)| id.clone()).collect();
                ui.add_enabled_ui(!failed.is_empty(), |ui| {
                    if widgets::icon_button_colored(ui, &th, icons::RESTART_ALT, "Run the failed tests", c.error, 30.0).clicked() {
                        run = Some(failed.clone());
                    }
                });
                let selected = self.tests.selected.clone();
                let selected_ids: Vec<String> = selected.as_ref().map(|key| self.ids_of(key)).unwrap_or_default();
                ui.add_enabled_ui(!selected_ids.is_empty(), |ui| {
                    if widgets::icon_button(ui, &th, icons::PLAY_CIRCLE, "Run the selection").clicked() {
                        run = Some(selected_ids.clone());
                    }
                });
                let tip = if selected_ids.is_empty() { "Run all tests with coverage" } else { "Run the selection with coverage" };
                if widgets::icon_button(ui, &th, icons::FACT_CHECK, tip).clicked() {
                    run_coverage = Some(selected_ids.clone());
                }
            });
            ui.add_enabled_ui(running, |ui| {
                if widgets::icon_button_colored(ui, &th, icons::STOP, "Stop", c.error, 30.0).clicked() {
                    self.stop_tests();
                }
            });
            if widgets::icon_button(ui, &th, icons::REFRESH, "Look for tests again").clicked() {
                self.discover_tests(None);
            }
            ui.add_space(6.0);
            widgets::text_field(ui, &th, &mut self.tests.filter, "Filter tests", Some(icons::SEARCH), 200.0, true);
            ui.add_space(4.0);
            if widgets::chip(ui, &th, Some(icons::CANCEL), "Failed only", self.tests.failed_only).clicked() {
                self.tests.failed_only = !self.tests.failed_only;
            }
            if widgets::icon_button(ui, &th, icons::UNFOLD_LESS, "Collapse all").clicked() {
                let keys: Vec<String> = self.test_rows().into_iter().filter(|r| r.expandable).map(|r| r.key).collect();
                self.tests.collapsed.extend(keys);
            }
            if widgets::icon_button(ui, &th, icons::UNFOLD_MORE, "Expand all").clicked() {
                self.tests.collapsed.clear();
            }
            // Grouping, "Run tests on save", export.
            let on_save = self.tests.continuous;
            let response = widgets::chip(ui, &th, Some(icons::SYNC), if on_save == Continuous::Off { "On save: off" } else if on_save == Continuous::All { "On save: all" } else { "On save: affected" }, on_save != Continuous::Off)
                .on_hover_text(tr("Run tests on save (continuous testing), group the tree, export the results"));
            egui::Popup::menu(&response).show(|ui| {
                ui.set_min_width(240.0);
                widgets::section(ui, &th, "Run tests on save");
                for mode in [Continuous::Off, Continuous::Affected, Continuous::All] {
                    if widgets::menu_check(ui, &th, on_save == mode, mode.label()) {
                        continuous = Some(mode);
                    }
                }
                widgets::section(ui, &th, "Group by");
                for (group, label) in [(Grouping::Project, "Project and namespace"), (Grouping::Outcome, "Outcome"), (Grouping::Duration, "Duration")] {
                    if widgets::menu_check(ui, &th, self.tests.group == group, label) {
                        self.tests.group = group;
                    }
                }
                ui.separator();
                if widgets::menu_item(ui, &th, icons::FILE_DOWNLOAD, "Export the results (JUnit XML)…", "", !self.tests.results.is_empty()) {
                    export = true;
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                self.tests_summary(ui, &th);
                ui.add_space(8.0);
                self.coverage_chip(ui, &th);
            });
        });
        if let Some(ids) = run {
            self.run_tests(ids);
        }
        if let Some(ids) = run_coverage {
            self.run_tests_in(ids, RunMode::Coverage, None);
        }
        if let Some(mode) = continuous {
            self.set_continuous(mode);
        }
        if export {
            self.export_test_results();
        }
        if running {
            let fraction = {
                let total = self.tests.results.values().filter(|r| r.outcome != Outcome::NotRun).count().max(1);
                let done = total - self.tests.pending.len().min(total);
                Some(done as f32 / total as f32)
            };
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
            widgets::paint_progress(ui, &th, rect, if self.tests.pending.is_empty() { None } else { fraction });
            ui.ctx().request_repaint_after_secs(0.2);
        } else {
            widgets::divider(ui, &th);
        }

        if self.tests.cases.is_empty() {
            let (title, detail) = if !has_solution {
                ("No project open", "Open a solution with test projects.")
            } else if self.tests.scanning > 0 {
                ("Looking for tests…", "")
            } else {
                ("No tests found", "Test projects (xUnit, NUnit, MSTest), #[test] functions, Go TestX functions and Vitest / Jest files show here.")
            };
            super::panels::empty_state(ui, &th, icons::SCIENCE, title, detail);
            return;
        }

        // Tree on the left, details on the right.
        let full = ui.available_rect_before_wrap();
        let tree_width = self.tests.tree_width.unwrap_or(full.width() * 0.55).clamp(240.0, (full.width() - 240.0).max(240.0));
        let tree_rect = Rect::from_min_size(full.min, vec2(tree_width, full.height()));
        let details_rect = Rect::from_min_max(pos2(full.min.x + tree_width + 6.0, full.min.y), full.max);
        let (delta, _) = widgets::sash(ui, &th, "tests-split", Rect::from_min_max(pos2(tree_rect.right(), full.top()), pos2(tree_rect.right() + 6.0, full.bottom())), true);
        if delta != 0.0 {
            self.tests.tree_width = Some((tree_width + delta).clamp(240.0, full.width() - 240.0));
        }
        let rows = self.test_rows();
        let mut action: Option<TreeAction> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(tree_rect), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt("tests-tree").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
                for row in &rows[range] {
                    let selected = self.tests.selected.as_deref() == Some(row.key.as_str());
                    let (rect, response) = widgets::row(ui, &th, ("test-row", &row.key), 24.0, selected);
                    let mut x = rect.left() + 8.0 + row.depth as f32 * 16.0;
                    let mid = rect.center().y;
                    if row.expandable {
                        let glyph = if row.expanded { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                        ui.painter().text(pos2(x + 7.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                    }
                    x += 18.0;
                    ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, outcome_glyph(row.outcome), widgets::icon_font(16.0), outcome_color(&th, row.outcome));
                    x += 22.0;
                    let mut right = rect.right() - 10.0;
                    if let Some(duration) = row.duration.filter(|_| row.outcome != Outcome::Running) {
                        let text = format_duration(duration);
                        let galley = ui.painter().layout_no_wrap(text, widgets::small(), c.outline);
                        right -= galley.size().x;
                        ui.painter().galley(pos2(right, mid - galley.size().y / 2.0), galley, c.outline);
                        right -= 10.0;
                    }
                    // Run button on the hovered row.
                    if response.hovered() && !running {
                        let button = Rect::from_center_size(pos2(right - 10.0, mid), vec2(20.0, 20.0));
                        let hit = ui.interact(button, ui.scope_id().with(("run-row", &row.key)), Sense::click());
                        let color = if hit.hovered() { c.success } else { c.on_surface_variant };
                        ui.painter().text(button.center(), Align2::CENTER_CENTER, icons::PLAY_ARROW, widgets::icon_font(18.0), color);
                        if hit.on_hover_text(tr("Run")).clicked() {
                            action = Some(TreeAction::Run(row.ids.clone()));
                        }
                        right -= 24.0;
                    }
                    let font = if row.depth == 0 { widgets::label() } else { widgets::body() };
                    widgets::paint_text_clipped(ui, pos2(x, mid), right - x, &row.label, font, c.on_surface);
                    if response.clicked() {
                        action = Some(TreeAction::Select(row.key.clone(), row.expandable));
                    }
                    if response.double_clicked() {
                        if let Some(index) = row.case {
                            action = Some(TreeAction::Open(index));
                        }
                    }
                    response.context_menu(|ui| {
                        if widgets::menu_item(ui, &th, icons::PLAY_ARROW, "Run", "", !running) {
                            action = Some(TreeAction::Run(row.ids.clone()));
                        }
                        if widgets::menu_item(ui, &th, icons::FACT_CHECK, "Run with coverage", "", !running) {
                            action = Some(TreeAction::Coverage(row.ids.clone()));
                        }
                        let dotnet = self.tests.cases.iter().any(|c| c.framework == unittest::Framework::DotNet && row.ids.contains(&c.id));
                        if widgets::menu_item(ui, &th, icons::BUG_REPORT, "Debug", "", !running && dotnet && self.debug.is_none()) {
                            action = Some(TreeAction::Debug(row.ids.clone()));
                        }
                        if let Some(index) = row.case {
                            if widgets::menu_item(ui, &th, icons::OPEN_IN_NEW, "Go to the test", "", true) {
                                action = Some(TreeAction::Open(index));
                            }
                            if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy the name", "", true) {
                                ui.ctx().copy_text(self.tests.cases[index].runner_name.clone());
                            }
                        }
                    });
                }
            });
        });
        match action {
            Some(TreeAction::Select(key, expandable)) => {
                if expandable && self.tests.selected.as_deref() == Some(key.as_str()) {
                    if !self.tests.collapsed.remove(&key) {
                        self.tests.collapsed.insert(key.clone());
                    }
                }
                self.tests.selected = Some(key);
            }
            Some(TreeAction::Open(index)) => {
                if let Some(case) = self.tests.cases.get(index).cloned() {
                    if case.line > 0 {
                        self.open_at(&case.file, case.line, 0, 0);
                    }
                }
            }
            Some(TreeAction::Run(ids)) => self.run_tests(ids),
            Some(TreeAction::Coverage(ids)) => self.run_tests_in(ids, RunMode::Coverage, None),
            Some(TreeAction::Debug(ids)) => self.debug_tests(ids),
            None => {}
        }

        let mut open: Option<(PathBuf, usize)> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(details_rect.shrink2(vec2(6.0, 4.0))), |ui| {
            egui::ScrollArea::vertical().id_salt(("tests-details", self.tests.selected.clone())).auto_shrink([false, false]).show(ui, |ui| {
                open = self.test_details(ui, &th);
            });
        });
        if let Some((path, line)) = open {
            self.open_at(&path, line, 0, 0);
        }
    }

    fn tests_summary(&self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let results = &self.tests.results;
        let count = |o: Outcome| results.values().filter(|r| r.outcome == o).count();
        if self.tests.running.is_some() {
            let done = results.len().saturating_sub(self.tests.pending.len());
            widgets::text(ui, trf("Running… {0} / {1}", &[&done.to_string(), &results.len().to_string()]), widgets::small(), c.primary);
            return;
        }
        let Some(summary) = &self.tests.summary else {
            widgets::text(ui, trf("{0} test(s)", &[&self.tests.cases.len().to_string()]), widgets::small(), c.outline);
            return;
        };
        widgets::text(ui, format_duration(summary.seconds), widgets::small(), c.outline);
        for (outcome, value) in [(Outcome::NotRun, count(Outcome::NotRun)), (Outcome::Skipped, count(Outcome::Skipped)), (Outcome::Failed, count(Outcome::Failed)), (Outcome::Passed, count(Outcome::Passed))] {
            if value > 0 {
                ui.add_space(8.0);
                let text = match outcome {
                    Outcome::NotRun => trf("{0} not run", &[&value.to_string()]),
                    Outcome::Skipped => trf("{0} skipped", &[&value.to_string()]),
                    Outcome::Failed => trf("{0} failed", &[&value.to_string()]),
                    Outcome::Passed => trf("{0} passed", &[&value.to_string()]),
                    Outcome::Running => format!("{value} {}", outcome.label().to_lowercase()),
                };
                widgets::text(ui, text, widgets::small(), outcome_color(th, outcome));
                widgets::icon(ui, outcome_glyph(outcome), 14.0, outcome_color(th, outcome));
            }
        }
        if summary.cancelled {
            widgets::text(ui, "Stopped  ·", widgets::small(), c.warning);
        }
    }

    /// Badge of the tab: failures, or the number of tests running.
    pub(super) fn tests_badge(&self, th: &Theme) -> Option<(usize, Color32)> {
        if self.tests.running.is_some() {
            return Some((self.tests.pending.len(), th.c.primary)).filter(|(n, _)| *n > 0);
        }
        let failed = self.tests.results.values().filter(|r| r.outcome == Outcome::Failed).count();
        (failed > 0).then_some((failed, th.c.error))
    }

    /// Test ids under a row key (a test id or a group key).
    fn ids_of(&self, key: &str) -> Vec<String> {
        if self.tests.cases.iter().any(|c| c.id == key) {
            return vec![key.to_string()];
        }
        self.test_rows().into_iter().find(|r| r.key == key).map(|r| r.ids).unwrap_or_else(|| {
            // A collapsed group's rows are not built: gather by key prefix.
            let rows = self.all_rows_unfiltered();
            rows.into_iter().find(|r| r.key == key).map(|r| r.ids).unwrap_or_default()
        })
    }

    fn all_rows_unfiltered(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let results = &self.tests.results;
        let outcome = |id: &str| results.get(id).map(|r| r.outcome).unwrap_or(Outcome::NotRun);
        let mut projects: Vec<PathBuf> = Vec::new();
        for case in &self.tests.cases {
            if !projects.contains(&case.project) {
                projects.push(case.project.clone());
            }
        }
        for project in projects {
            let in_project: Vec<(usize, &TestCase)> = self.tests.cases.iter().enumerate().filter(|(_, c)| c.project == project).collect();
            let key = format!("p|{}", project.display());
            rows.push(Row { key: key.clone(), depth: 0, label: String::new(), case: None, ids: in_project.iter().map(|(_, c)| c.id.clone()).collect(), outcome: Outcome::NotRun, duration: None, expandable: true, expanded: true });
            self.group_rows(&mut rows, &key, 1, &in_project, "*", &outcome);
        }
        rows
    }

    /// The right side: the selected test's result, or the run's output.
    fn test_details(&self, ui: &mut Ui, th: &Theme) -> Option<(PathBuf, usize)> {
        let c = th.c;
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let mut open = None;
        let selected = self.tests.selected.as_ref();
        let case = selected.and_then(|key| self.tests.cases.iter().find(|c| &c.id == key));
        match case {
            Some(case) => {
                let result = self.tests.results.get(&case.id);
                let outcome = result.map(|r| r.outcome).unwrap_or(Outcome::NotRun);
                ui.horizontal(|ui| {
                    widgets::icon(ui, outcome_glyph(outcome), 20.0, outcome_color(th, outcome));
                    widgets::text(ui, &case.name, widgets::title(), c.on_surface);
                    if let Some(duration) = result.and_then(|r| r.duration) {
                        widgets::badge(ui, &format_duration(duration), c.surface_container_highest, c.on_surface_variant);
                    }
                });
                ui.horizontal(|ui| {
                    widgets::text(ui, outcome.label(), widgets::small(), outcome_color(th, outcome));
                    widgets::text(ui, "·", widgets::small(), c.outline);
                    widgets::text(ui, &case.runner_name, widgets::mono(11.5), c.on_surface_variant);
                });
                if case.line > 0 {
                    let label = format!("{}:{}", case.file.strip_prefix(root.as_deref().unwrap_or(Path::new(""))).unwrap_or(&case.file).display(), case.line);
                    if ui.link(egui::RichText::new(label).font(widgets::small())).clicked() {
                        open = Some((case.file.clone(), case.line));
                    }
                }
                if let Some(result) = result {
                    if !result.message.is_empty() {
                        ui.add_space(6.0);
                        egui::Frame::NONE.fill(Theme::alpha(c.error, 0.10)).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(egui::Label::new(egui::RichText::new(&result.message).font(widgets::mono(12.0)).color(if result.outcome == Outcome::Failed { c.error } else { c.on_surface_variant })).wrap());
                        });
                    }
                    if !result.cases.is_empty() {
                        ui.add_space(8.0);
                        widgets::section(ui, th, "Cases");
                        for case_result in &result.cases {
                            ui.horizontal(|ui| {
                                widgets::icon(ui, outcome_glyph(case_result.outcome), 15.0, outcome_color(th, case_result.outcome));
                                widgets::text(ui, &case_result.name, widgets::mono(12.0), c.on_surface);
                                if let Some(duration) = case_result.duration {
                                    widgets::text(ui, format_duration(duration), widgets::small(), c.outline);
                                }
                            });
                            if !case_result.message.is_empty() && case_result.outcome == Outcome::Failed {
                                ui.horizontal(|ui| {
                                    ui.add_space(22.0);
                                    ui.add(egui::Label::new(egui::RichText::new(&case_result.message).font(widgets::mono(11.5)).color(c.error)).wrap());
                                });
                            }
                        }
                    }
                    if !result.stack.is_empty() {
                        ui.add_space(8.0);
                        widgets::section(ui, th, "Stack trace");
                        if let Some(target) = trace_lines(ui, th, &self.tests, &result.stack, root.as_deref()) {
                            open = Some(target);
                        }
                    }
                    if !result.output.trim().is_empty() && result.output.trim() != result.stack.trim() {
                        ui.add_space(8.0);
                        widgets::section(ui, th, "Output");
                        if let Some(target) = trace_lines(ui, th, &self.tests, &result.output, root.as_deref()) {
                            open = Some(target);
                        }
                    }
                }
            }
            None => {
                // A group, or nothing: the console of the last run.
                if self.tests.output.is_empty() {
                    widgets::text(ui, "Select a test to see its result. The output of a run shows here.", widgets::small(), c.outline);
                } else {
                    let output = &self.tests.output;
                    let text: String = output[output.len().saturating_sub(2000)..].iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join("\n");
                    if let Some(target) = trace_lines(ui, th, &self.tests, &text, root.as_deref()) {
                        open = Some(target);
                    }
                    if self.tests.running.is_some() {
                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                    }
                }
            }
        }
        open
    }

    // ------------------------------------------------------------------ continuous testing

    fn load_continuous(&mut self) {
        if !self.tests.continuous_loaded {
            self.tests.continuous_loaded = true;
            self.tests.continuous = match self.db.setting(KEY_CONTINUOUS).as_deref() {
                Some("affected") => Continuous::Affected,
                Some("all") => Continuous::All,
                _ => Continuous::Off,
            };
        }
    }

    pub(super) fn set_continuous(&mut self, mode: Continuous) {
        self.load_continuous();
        self.tests.continuous = mode;
        self.tests.continuous_status = None;
        self.tests.continuous_due = None;
        self.db.set_setting(KEY_CONTINUOUS, mode.key());
    }

    /// The test projects to run after a save of `path`.
    fn continuous_projects(&self, path: &Path) -> Vec<PathBuf> {
        let Some(solution) = self.solution.as_ref() else { return vec![] };
        let testable = |p: &crate::core::project::Project| unittest::framework(p).is_some();
        if self.tests.continuous == Continuous::All {
            return solution.projects.iter().filter(|p| testable(p)).map(|p| p.path.clone()).collect();
        }
        let Some(owner) = solution.projects.iter().filter(|p| path.starts_with(p.dir())).max_by_key(|p| p.dir().components().count()) else { return vec![] };
        affected_projects(&solution.projects, &owner.path).into_iter().filter(|p| solution.projects.iter().any(|q| &q.path == p && testable(q))).collect()
    }

    /// A save: with "Run tests on save" on, a continuous run soon (a running one is stopped).
    pub(super) fn continuous_file_saved(&mut self, path: &Path) {
        self.load_continuous();
        if self.tests.continuous == Continuous::Off || matches!(crate::core::syntax::Language::from_path(path), crate::core::syntax::Language::Plain | crate::core::syntax::Language::Markdown) {
            return;
        }
        let projects = self.continuous_projects(path);
        if projects.is_empty() {
            return;
        }
        let now = self.ctx.input(|i| i.time);
        let mut list = self.tests.continuous_due.take().map(|(_, l)| l).unwrap_or_default();
        for project in projects {
            if !list.contains(&project) {
                list.push(project);
            }
        }
        self.tests.continuous_due = Some((now + 0.8, list));
        if self.tests.mode == RunMode::Continuous {
            self.stop_tests();
        }
        self.ctx.request_repaint_after_secs(0.9);
    }

    /// Starts a due continuous run once the debounce is over, no build or other run is going.
    fn continuous_tick(&mut self) {
        let Some((due, _)) = &self.tests.continuous_due else { return };
        let now = self.ctx.input(|i| i.time);
        if now < *due || self.tests.running.is_some() || self.build_cancel.is_some() {
            self.ctx.request_repaint_after_secs(0.5);
            return;
        }
        let Some((_, projects)) = self.tests.continuous_due.take() else { return };
        self.run_tests_in(vec![], RunMode::Continuous, Some(projects));
    }

    /// The status bar's item: "Continuous: 42 passed, 1 failed"; a click opens the Tests window.
    pub(super) fn continuous_status_item(&mut self, ui: &mut Ui, th: &Theme) {
        self.load_continuous();
        // Nothing to say in a solution without tests.
        if self.tests.continuous == Continuous::Off || self.tests.cases.is_empty() {
            return;
        }
        self.continuous_tick();
        let c = th.c;
        let running = self.tests.running.is_some() && self.tests.mode == RunMode::Continuous;
        let (glyph, text, color) = if running || self.tests.continuous_due.is_some() {
            (icons::SYNC, "Continuous: running…".to_string(), c.primary)
        } else {
            match &self.tests.continuous_status {
                None => (icons::SYNC, "Continuous: on".to_string(), c.on_surface_variant),
                Some(status) if status.error.is_some() => (icons::ERROR, "Continuous: failed to run".to_string(), c.error),
                Some(status) if status.cancelled => (icons::BLOCK, "Continuous: stopped".to_string(), c.on_surface_variant),
                Some(status) if status.failed > 0 => (icons::CANCEL, trf("Continuous: {0} passed, {1} failed", &[&status.passed.to_string(), &status.failed.to_string()]), c.error),
                Some(status) => (icons::CHECK_CIRCLE, trf("Continuous: {0} passed", &[&status.passed.to_string()]), c.success),
            }
        };
        let response = ui
            .horizontal(|ui| {
                widgets::icon(ui, glyph, 14.0, color);
                widgets::text(ui, text, widgets::small(), color);
            })
            .response
            .interact(Sense::click());
        let tip = trf("Run tests on save: {0}. Click to open the Tests window.", &[&tr(self.tests.continuous.label()).to_lowercase()]);
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() {
            self.show_tool(Tool::Tests);
        }
    }
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// JUnit XML of results: one `testsuite` per project, `testcase` per test that has a result.
pub fn junit_xml(cases: &[TestCase], results: &HashMap<String, TestResult>) -> String {
    let mut projects: Vec<&PathBuf> = Vec::new();
    for case in cases {
        if !projects.contains(&&case.project) {
            projects.push(&case.project);
        }
    }
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n");
    for project in projects {
        let in_project: Vec<(&TestCase, &TestResult)> = cases.iter().filter(|c| &c.project == project).filter_map(|c| results.get(&c.id).filter(|r| r.outcome != Outcome::Running).map(|r| (c, r))).collect();
        if in_project.is_empty() {
            continue;
        }
        let failures = in_project.iter().filter(|(_, r)| r.outcome == Outcome::Failed).count();
        let skipped = in_project.iter().filter(|(_, r)| matches!(r.outcome, Outcome::Skipped | Outcome::NotRun)).count();
        let time: f64 = in_project.iter().filter_map(|(_, r)| r.duration).sum();
        let name = project.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        out.push_str(&format!("  <testsuite name=\"{}\" tests=\"{}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{time:.3}\">\n", xml_escape(&name), in_project.len()));
        for (case, result) in in_project {
            let class = case.runner_name.rsplit_once(['.', ':']).map(|(c, _)| c.trim_end_matches(':')).unwrap_or("");
            out.push_str(&format!("    <testcase classname=\"{}\" name=\"{}\" time=\"{:.3}\"", xml_escape(class), xml_escape(&case.name), result.duration.unwrap_or(0.0)));
            match result.outcome {
                Outcome::Failed => out.push_str(&format!(">\n      <failure message=\"{}\">{}</failure>\n    </testcase>\n", xml_escape(result.message.lines().next().unwrap_or("")), xml_escape(&result.stack))),
                Outcome::Skipped | Outcome::NotRun => out.push_str(">\n      <skipped/>\n    </testcase>\n"),
                _ => out.push_str("/>\n"),
            }
        }
        out.push_str("  </testsuite>\n");
    }
    out.push_str("</testsuites>\n");
    out
}

/// A project and the projects that reference it, directly or through others.
pub fn affected_projects(projects: &[crate::core::project::Project], changed: &Path) -> Vec<PathBuf> {
    let mut affected: Vec<PathBuf> = vec![changed.to_path_buf()];
    loop {
        let before = affected.len();
        for project in projects {
            if affected.contains(&project.path) {
                continue;
            }
            if project.project_refs.iter().any(|r| affected.iter().any(|a| crate::core::paths::same_path(r, a))) {
                affected.push(project.path.clone());
            }
        }
        if affected.len() == before {
            return affected;
        }
    }
}

enum TreeAction {
    Select(String, bool),
    Open(usize),
    Run(Vec<String>),
    Coverage(Vec<String>),
    Debug(Vec<String>),
}

fn sum_durations(results: &HashMap<String, TestResult>, ids: &[String]) -> Option<f64> {
    let durations: Vec<f64> = ids.iter().filter_map(|id| results.get(id).and_then(|r| r.duration)).collect();
    (!durations.is_empty()).then(|| durations.iter().sum())
}

/// Monospaced lines; those that name a source location are links.
fn trace_lines(ui: &mut Ui, th: &Theme, state: &TestsState, text: &str, root: Option<&Path>) -> Option<(PathBuf, usize)> {
    let c = th.c;
    let mut open = None;
    let lines: Vec<&str> = text.lines().collect();
    // The end of a long output matters most.
    for line in &lines[lines.len().saturating_sub(2000)..] {
        let location = state.links.borrow().get(*line).cloned();
        let location = location.unwrap_or_else(|| {
            let files = state.files.get_or_init(|| root.map(crate::core::index::source_files).unwrap_or_default());
            let found = find_location(line, root, files);
            state.links.borrow_mut().insert(line.to_string(), found.clone());
            found
        });
        match location {
            Some(target) => {
                let response = ui.add(egui::Label::new(egui::RichText::new(*line).font(widgets::mono(11.5)).color(c.primary)).wrap().sense(Sense::click()));
                if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    open = Some(target);
                }
            }
            None => {
                ui.add(egui::Label::new(egui::RichText::new(*line).font(widgets::mono(11.5)).color(c.on_surface_variant)).wrap());
            }
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_outcomes_and_locations() {
        assert_eq!(combine([Outcome::Passed, Outcome::Failed].into_iter()), Outcome::Failed);
        assert_eq!(combine([Outcome::Passed, Outcome::Skipped].into_iter()), Outcome::Passed);
        assert_eq!(combine([Outcome::NotRun, Outcome::Skipped].into_iter()), Outcome::NotRun);
        assert_eq!(combine([Outcome::Passed, Outcome::NotRun].into_iter()), Outcome::Passed);
        assert_eq!(format_duration(0.0123), "12 ms");
        let dir = std::env::temp_dir().join(format!("nextide-trace-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        let file = dir.join("src/lib.rs");
        assert_eq!(find_location("thread 'x' panicked at src/lib.rs:9:9:", Some(&dir), &[]), Some((file.clone(), 9)));
        assert_eq!(find_location(&format!("   at Calc.Add() in {}:line 14", file.display()), None, &[]), Some((file.clone(), 14)));
        // Relative to a project below the root.
        assert_eq!(find_location("--> lib.rs:3:1", Some(Path::new("/nowhere")), std::slice::from_ref(&file)), Some((file.clone(), 3)));
        assert_eq!(find_location("no location here", Some(&dir), &[]), None);
        // Windows paths: a drive, spaces, a short name.
        assert_eq!(written_locations(r"   at Calc.Add() in C:\Users\Jane Doe\Calc\Add.cs:line 14"), [(r"C:\Users\Jane Doe\Calc\Add.cs", 14)]);
        assert_eq!(written_locations(r"panicked at C:\Users\JANEDO~1\calc\src\lib.rs:9:9:"), [(r"C:\Users\JANEDO~1\calc\src\lib.rs", 9)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn project(path: &str, refs: &[&str]) -> crate::core::project::Project {
        let mut project = crate::core::project::read_project(Path::new("/nowhere/X.csproj"), "");
        project.path = PathBuf::from(path);
        project.project_refs = refs.iter().map(PathBuf::from).collect();
        project
    }

    #[test]
    fn affected_projects_follow_references() {
        let projects = vec![
            project("/s/Core/Core.csproj", &[]),
            project("/s/Api/Api.csproj", &["/s/Core/Core.csproj"]),
            project("/s/Core.Tests/Core.Tests.csproj", &["/s/Core/Core.csproj"]),
            project("/s/Api.Tests/Api.Tests.csproj", &["/s/Api/Api.csproj"]),
            project("/s/Other/Other.csproj", &[]),
        ];
        let mut affected = affected_projects(&projects, Path::new("/s/Core/Core.csproj"));
        affected.sort();
        assert_eq!(affected, [PathBuf::from("/s/Api/Api.csproj"), PathBuf::from("/s/Api.Tests/Api.Tests.csproj"), PathBuf::from("/s/Core/Core.csproj"), PathBuf::from("/s/Core.Tests/Core.Tests.csproj")]);
        assert_eq!(affected_projects(&projects, Path::new("/s/Api/Api.csproj")).len(), 2);
    }

    #[test]
    fn junit_export() {
        let case = |id: &str, name: &str| TestCase { id: id.into(), name: name.into(), groups: vec![], runner_name: format!("Calc.Tests.CalculatorTests.{name}"), file: PathBuf::new(), line: 1, project: PathBuf::from("/s/Calc.Tests.csproj"), framework: unittest::Framework::DotNet };
        let cases = vec![case("a", "Adds"), case("b", "Fails <x>"), case("c", "Later"), case("d", "NeverRun")];
        let mut results = HashMap::new();
        results.insert("a".to_string(), TestResult { duration: Some(0.012), ..TestResult::new(Outcome::Passed) });
        results.insert("b".to_string(), TestResult { message: "Expected 5 & got 4".into(), stack: "at X".into(), ..TestResult::new(Outcome::Failed) });
        results.insert("c".to_string(), TestResult::new(Outcome::Skipped));
        let xml = junit_xml(&cases, &results);
        let document = roxmltree::Document::parse(&xml).unwrap();
        let suite = document.descendants().find(|n| n.has_tag_name("testsuite")).unwrap();
        assert_eq!((suite.attribute("name"), suite.attribute("tests"), suite.attribute("failures"), suite.attribute("skipped")), (Some("Calc.Tests"), Some("3"), Some("1"), Some("1")));
        let failure = document.descendants().find(|n| n.has_tag_name("failure")).unwrap();
        assert_eq!(failure.attribute("message"), Some("Expected 5 & got 4"));
        assert_eq!(document.descendants().filter(|n| n.has_tag_name("testcase")).next().unwrap().attribute("classname"), Some("Calc.Tests.CalculatorTests"));
    }
}
