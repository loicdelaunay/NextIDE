//! Code coverage, as in Rider's Unit Test Coverage window: "Run with coverage" from the Tests
//! window, a Coverage tool window (assembly › namespace › class › method, line and branch
//! percentages, sorting, filter, click → source), a thin stripe in the editor's gutter
//! (covered, partly covered, not covered) and "Clear coverage". Results stay until the next run;
//! the lines of a file are dropped when the file changes.

use super::app::App;
use super::httpclient::send;
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::coverage::{Counts, CoverageReport, LineHit, LineState};
use crate::core::i18n::{tr, trf};
use egui::{Align, Align2, Color32, Layout, Painter, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The lines of each covered file, for the gutter, and the buffer version they were first shown
/// at (an edit after that makes them stale).
struct GutterFile {
    lines: Arc<Vec<LineHit>>,
    version: Option<u64>,
}

static GUTTER: Mutex<BTreeMap<PathBuf, GutterFile>> = Mutex::new(BTreeMap::new());

fn gutter() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, GutterFile>> {
    GUTTER.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum CoverageSort {
    #[default]
    Name,
    /// Least covered first.
    Coverage,
}

#[derive(Default)]
pub struct CoverageView {
    pub report: Option<Arc<CoverageReport>>,
    pub running: bool,
    /// Unix seconds of the run.
    finished_at: Option<u64>,
    /// .NET test projects that gave no report (coverlet.collector missing).
    pub without_collector: Vec<PathBuf>,
    pub filter: String,
    pub sort: CoverageSort,
    collapsed: HashSet<String>,
    adding: bool,
}

fn state_color(th: &Theme, state: LineState) -> Color32 {
    match state {
        LineState::Covered => Theme::alpha(th.c.success, 0.75),
        LineState::Partial => th.c.warning,
        LineState::Uncovered => Theme::alpha(th.c.error, 0.8),
    }
}

/// Green above 80 %, amber above 50 %, red below.
fn percent_color(th: &Theme, percent: f32) -> Color32 {
    if percent >= 80.0 {
        th.c.success
    } else if percent >= 50.0 {
        th.c.warning
    } else {
        th.c.error
    }
}

/// The editor's hook: the coverage stripe of the visible lines (0-based `first..=last`), between
/// the fold chevrons and the Git change bars. `place` gives a line's top and height, or None
/// when it is folded away.
#[allow(clippy::too_many_arguments)]
pub fn paint_gutter(ui: &Ui, painter: &Painter, th: &Theme, doc: &super::editor::Doc, gutter_rect: Rect, first: usize, last: usize, place: &dyn Fn(usize) -> Option<(f32, f32)>) {
    let lines = {
        let mut map = gutter();
        let Some(file) = map.get_mut(&doc.path) else { return };
        match file.version {
            None => file.version = Some(doc.buffer.version),
            Some(version) if version != doc.buffer.version => {
                map.remove(&doc.path);
                return;
            }
            Some(_) => {}
        }
        file.lines.clone()
    };
    let x = gutter_rect.right() - 11.0;
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let start = lines.partition_point(|l| l.line < first + 1);
    for hit in lines[start..].iter().take_while(|l| l.line <= last + 1) {
        let Some((top, height)) = place(hit.line - 1) else { continue };
        let rect = Rect::from_min_max(pos2(x, top + 1.0), pos2(x + 3.0, top + height - 1.0));
        let state = hit.state();
        painter.rect_filled(rect, 1.0, state_color(th, state));
        if pointer.is_some_and(|p| rect.expand2(vec2(1.0, 0.0)).contains(p)) {
            let text = match (state, hit.branches) {
                (LineState::Uncovered, _) => tr("Not covered by the tests").to_string(),
                (LineState::Partial, Some((covered, total))) => trf("Partly covered: {0} of {1} branches ({2} hits)", &[&covered.to_string(), &total.to_string(), &hit.hits.to_string()]),
                (_, Some((covered, total))) => trf("Covered: {0} hits, {1} of {2} branches", &[&hit.hits.to_string(), &covered.to_string(), &total.to_string()]),
                _ => trf("Covered: {0} hits", &[&hit.hits.to_string()]),
            };
            egui::Tooltip::always_open(ui.ctx().clone(), ui.layer_id(), egui::Id::unique("coverage-tip"), egui::PopupAnchor::Pointer).gap(12.0).show(|ui| {
                ui.label(egui::RichText::new(text).font(widgets::small()));
            });
        }
    }
}

/// A line of the coverage tree.
struct Row {
    key: String,
    depth: usize,
    label: String,
    glyph: &'static str,
    counts: Counts,
    target: Option<(PathBuf, usize)>,
    expandable: bool,
    expanded: bool,
}

impl App {
    pub(super) fn coverage_started(&mut self) {
        self.coverage.running = true;
        self.coverage.without_collector.clear();
    }

    pub(super) fn coverage_finished(&mut self, report: CoverageReport, without_collector: Vec<PathBuf>) {
        self.coverage.running = false;
        self.coverage.finished_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs());
        // Projects without coverlet: only those that do not reference it (a failed build also
        // gives no report).
        let missing: Vec<PathBuf> = without_collector
            .into_iter()
            .filter(|p| self.solution.as_ref().and_then(|s| s.projects.iter().find(|q| &q.path == p)).is_some_and(|q| q.is_dotnet() && !q.packages.iter().any(|r| r.id.eq_ignore_ascii_case("coverlet.collector"))))
            .collect();
        self.coverage.without_collector = missing;
        let files = report.file_lines();
        {
            let mut map = gutter();
            map.clear();
            for (path, lines) in files {
                map.insert(path, GutterFile { lines: Arc::new(lines), version: None });
            }
        }
        let empty = report.assemblies.is_empty();
        self.coverage.report = Some(Arc::new(report));
        if !empty || !self.coverage.without_collector.is_empty() {
            self.show_tool(super::app::Tool::Coverage);
        }
    }

    pub(super) fn clear_coverage(&mut self) {
        self.coverage.report = None;
        self.coverage.without_collector.clear();
        gutter().clear();
    }

    /// A saved file's lines are stale: dropped from the report and the gutter.
    pub(super) fn coverage_file_saved(&mut self, path: &Path) {
        gutter().remove(path);
        if let Some(report) = &self.coverage.report {
            if report.file_lines().contains_key(path) {
                let mut report = (**report).clone();
                report.drop_file(path);
                self.coverage.report = Some(Arc::new(report));
            }
        }
    }

    /// `dotnet add <project> package coverlet.collector`, then the projects are read again.
    fn add_coverlet(&mut self, projects: Vec<PathBuf>) {
        self.coverage.adding = true;
        let env = self.env.clone();
        self.spawn(move |tx, ctx| {
            let mut errors = Vec::new();
            for project in &projects {
                let path = project.to_string_lossy().to_string();
                let result = env.dotnet(&["add", &path, "package", "coverlet.collector"], project.parent()).and_then(|spec| crate::core::process::capture(&spec));
                match result {
                    Ok(output) if output.ok() => {}
                    Ok(output) => errors.push(format!("{}: {}", project.display(), output.stdout.lines().chain(output.stderr.lines()).filter(|l| l.contains("error")).collect::<Vec<_>>().join(" "))),
                    Err(error) => errors.push(error),
                }
            }
            send(tx, ctx, move |app| {
                app.coverage.adding = false;
                if errors.is_empty() {
                    app.coverage.without_collector.clear();
                    app.toast("coverlet.collector added. Run with coverage again.", None);
                    app.reload_solution();
                } else {
                    app.error(trf("coverlet.collector could not be added: {0}", &[&errors.join("; ")]));
                }
            });
        });
    }

    /// The chip of the Tests window: total line coverage of the last run.
    pub(super) fn coverage_chip(&mut self, ui: &mut Ui, th: &Theme) {
        if self.coverage.running {
            widgets::text(ui, "Coverage…", widgets::small(), th.c.primary);
            return;
        }
        let Some(report) = &self.coverage.report else { return };
        let counts = report.counts();
        if counts.lines == 0 {
            return;
        }
        let percent = counts.line_percent();
        let label = trf("Coverage {0}%", &[&format!("{percent:.0}")]);
        if widgets::chip(ui, th, Some(icons::FACT_CHECK), &label, false).on_hover_text(trf("{0} of {1} lines, {2} of {3} branches. Open the Coverage window.", &[&counts.lines_covered.to_string(), &counts.lines.to_string(), &counts.branches_covered.to_string(), &counts.branches.to_string()])).clicked() {
            self.show_tool(super::app::Tool::Coverage);
        }
    }

    fn coverage_rows(&self, report: &CoverageReport) -> Vec<Row> {
        let filter = self.coverage.filter.to_lowercase();
        let sort = self.coverage.sort;
        let mut rows = Vec::new();
        let expanded = |key: &str| !self.coverage.collapsed.contains(key) || !filter.is_empty();
        let order = |a: &(String, Counts), b: &(String, Counts)| match sort {
            CoverageSort::Name => a.0.to_lowercase().cmp(&b.0.to_lowercase()),
            CoverageSort::Coverage => a.1.line_percent().total_cmp(&b.1.line_percent()).then_with(|| a.0.cmp(&b.0)),
        };
        for assembly in &report.assemblies {
            let matches = |class: &crate::core::coverage::ClassCoverage| filter.is_empty() || class.name.to_lowercase().contains(&filter) || class.methods.iter().any(|m| m.name.to_lowercase().contains(&filter));
            let classes: Vec<&crate::core::coverage::ClassCoverage> = assembly.classes.iter().filter(|c| matches(c)).collect();
            if classes.is_empty() {
                continue;
            }
            let mut total = Counts::default();
            classes.iter().for_each(|c| total.add(Counts::of(&c.lines)));
            let key = format!("a|{}", assembly.name);
            let open = expanded(&key);
            rows.push(Row { key: key.clone(), depth: 0, label: assembly.name.clone(), glyph: icons::DEPLOYED_CODE, counts: total, target: None, expandable: true, expanded: open });
            if !open {
                continue;
            }
            let mut namespaces: Vec<(String, Counts)> = Vec::new();
            for class in &classes {
                let counts = Counts::of(&class.lines);
                match namespaces.iter_mut().find(|(n, _)| n == class.namespace()) {
                    Some((_, total)) => total.add(counts),
                    None => namespaces.push((class.namespace().to_string(), counts)),
                }
            }
            namespaces.sort_by(order);
            for (namespace, counts) in namespaces {
                let ns_key = format!("{key}|{namespace}");
                let open = expanded(&ns_key);
                rows.push(Row { key: ns_key.clone(), depth: 1, label: if namespace.is_empty() { tr("(global)").into() } else { namespace.clone() }, glyph: icons::DATA_OBJECT, counts, target: None, expandable: true, expanded: open });
                if !open {
                    continue;
                }
                let mut in_namespace: Vec<(String, Counts)> = classes.iter().filter(|c| c.namespace() == namespace).map(|c| (c.name.clone(), Counts::of(&c.lines))).collect();
                in_namespace.sort_by(order);
                for (name, counts) in in_namespace {
                    let Some(class) = classes.iter().find(|c| c.name == name) else { continue };
                    let class_key = format!("{ns_key}|{name}|{}", class.file.display());
                    let open = self.coverage_class_open(&class_key) || (!filter.is_empty() && class.methods.iter().any(|m| m.name.to_lowercase().contains(&filter)));
                    let first = class.lines.first().map(|l| l.line).unwrap_or(1);
                    rows.push(Row { key: class_key.clone(), depth: 2, label: class.short_name().to_string(), glyph: icons::CATEGORY, counts, target: Some((class.file.clone(), first)), expandable: !class.methods.is_empty(), expanded: open });
                    if !open {
                        continue;
                    }
                    let mut methods: Vec<(String, Counts, usize)> = class.methods.iter().map(|m| (m.name.clone(), Counts::of(&m.lines), m.line())).collect();
                    match sort {
                        CoverageSort::Name => methods.sort_by_key(|m| m.2),
                        CoverageSort::Coverage => methods.sort_by(|a, b| a.1.line_percent().total_cmp(&b.1.line_percent())),
                    }
                    for (index, (method, counts, line)) in methods.into_iter().enumerate() {
                        rows.push(Row { key: format!("{class_key}|{index}"), depth: 3, label: method, glyph: icons::FUNCTION, counts, target: Some((class.file.clone(), line)), expandable: false, expanded: false });
                    }
                }
            }
        }
        rows
    }

    /// Classes start collapsed (their methods show on demand).
    fn coverage_class_open(&self, key: &str) -> bool {
        self.coverage.collapsed.contains(&format!("open|{key}"))
    }

    pub(super) fn coverage_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let running_tests = self.tests.running.is_some();
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add_enabled_ui(!running_tests && self.solution.is_some(), |ui| {
                if widgets::icon_button_colored(ui, &th, icons::FACT_CHECK, "Run all tests with coverage", c.success, 30.0).clicked() {
                    self.run_tests_in(vec![], super::unittests::RunMode::Coverage, None);
                }
            });
            ui.add_enabled_ui(self.coverage.report.is_some(), |ui| {
                if widgets::icon_button(ui, &th, icons::DELETE_SWEEP, "Clear coverage").clicked() {
                    self.clear_coverage();
                }
            });
            ui.add_space(6.0);
            widgets::text_field(ui, &th, &mut self.coverage.filter, "Filter classes and methods", Some(icons::SEARCH), 220.0, true);
            ui.add_space(6.0);
            for (sort, label) in [(CoverageSort::Name, "By name"), (CoverageSort::Coverage, "Least covered first")] {
                if widgets::chip(ui, &th, Some(icons::SORT), label, self.coverage.sort == sort).clicked() {
                    self.coverage.sort = sort;
                }
            }
            if widgets::icon_button(ui, &th, icons::UNFOLD_LESS, "Collapse all").clicked() {
                self.coverage.collapsed.retain(|k| !k.starts_with("open|"));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                if self.coverage.running {
                    ui.spinner();
                    widgets::text(ui, "Running the tests with coverage…", widgets::small(), c.primary);
                } else if let Some(report) = &self.coverage.report {
                    let counts = report.counts();
                    let when = self.coverage.finished_at.map(|s| {
                        let rest = s % 86_400;
                        format!("  ·  {:02}:{:02} UTC", rest / 3600, rest % 3600 / 60)
                    });
                    widgets::text(
                        ui,
                        format!(
                            "{}  ·  {}{}",
                            trf("Lines {0}% ({1})", &[&format!("{:.1}", counts.line_percent()), &format!("{}/{}", counts.lines_covered, counts.lines)]),
                            trf("Branches {0}% ({1})", &[&format!("{:.1}", counts.branch_percent()), &format!("{}/{}", counts.branches_covered, counts.branches)]),
                            when.unwrap_or_default()
                        ),
                        widgets::small(),
                        percent_color(&th, counts.line_percent()),
                    );
                }
            });
        });
        widgets::divider(ui, &th);
        if !self.coverage.without_collector.is_empty() {
            let names: Vec<String> = self.coverage.without_collector.iter().map(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()).collect();
            let mut add = false;
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                widgets::card(ui, Theme::alpha(c.warning, 0.12), |ui| {
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::WARNING, 18.0, c.warning);
                        ui.add(egui::Label::new(egui::RichText::new(trf("No coverage from {0}: the project does not reference coverlet.collector, which collects it.", &[&names.join(", ")])).font(widgets::small()).color(c.on_surface)).wrap());
                        ui.add_enabled_ui(!self.coverage.adding, |ui| {
                            if widgets::button(ui, &th, widgets::Btn::Tonal, Some(icons::ADD), "Add coverlet.collector").clicked() {
                                add = true;
                            }
                        });
                    });
                });
            });
            if add {
                let projects = self.coverage.without_collector.clone();
                self.add_coverlet(projects);
            }
        }
        let Some(report) = self.coverage.report.clone() else {
            let detail = if self.coverage.running { "" } else { "Run tests with coverage from here or from the Tests window (.NET with coverlet, Go). Covered lines get a stripe in the editor's gutter." };
            super::panels::empty_state(ui, &th, icons::FACT_CHECK, if self.coverage.running { "Collecting coverage…" } else { "No coverage yet" }, detail);
            return;
        };
        let rows = self.coverage_rows(&report);
        if rows.is_empty() {
            super::panels::empty_state(ui, &th, icons::FACT_CHECK, "Nothing to show", if report.assemblies.is_empty() { "The run gave no coverage." } else { "No class matches the filter." });
            return;
        }
        let width = ui.available_width();
        let bar_x = width - 330.0;
        let mut toggle: Option<(String, bool)> = None;
        let mut open: Option<(PathBuf, usize)> = None;
        // Header.
        let (header, _) = ui.allocate_exact_size(vec2(width, widgets::dense(20.0)), Sense::hover());
        for (x, label) in [(12.0, "Element"), (bar_x, "Lines"), (bar_x + 170.0, "Branches"), (bar_x + 250.0, "Covered")] {
            ui.painter().text(pos2(header.left() + x, header.center().y), Align2::LEFT_CENTER, tr(label), widgets::label_small(), c.on_surface_variant);
        }
        egui::ScrollArea::vertical().id_salt("coverage-tree").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in &rows[range] {
                let (rect, response) = widgets::row(ui, &th, ("coverage", &row.key), 24.0, false);
                let mid = rect.center().y;
                let mut x = rect.left() + 8.0 + row.depth as f32 * 16.0;
                if row.expandable {
                    let glyph = if row.expanded { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                    ui.painter().text(pos2(x + 7.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                }
                x += 18.0;
                ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, row.glyph, widgets::icon_font(15.0), c.on_surface_variant);
                x += 22.0;
                let font = if row.depth == 0 { widgets::label() } else { widgets::body() };
                widgets::paint_text_clipped(ui, pos2(x, mid), (rect.left() + bar_x - 12.0 - x).max(20.0), &row.label, font, c.on_surface);
                // Line coverage: bar and percentage.
                let percent = row.counts.line_percent();
                let bar = Rect::from_min_size(pos2(rect.left() + bar_x, mid - 4.0), vec2(110.0, 8.0));
                ui.painter().rect_filled(bar, 3.0, Theme::alpha(c.error, 0.25));
                ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * percent / 100.0, bar.height())), 3.0, percent_color(&th, percent));
                ui.painter().rect_stroke(bar, 3.0, Stroke::new(1.0, c.outline_variant), egui::StrokeKind::Inside);
                ui.painter().text(pos2(bar.right() + 8.0, mid), Align2::LEFT_CENTER, format!("{percent:.0}%"), widgets::small(), percent_color(&th, percent));
                let branches = if row.counts.branches == 0 { "—".to_string() } else { format!("{:.0}%", row.counts.branch_percent()) };
                ui.painter().text(pos2(rect.left() + bar_x + 170.0, mid), Align2::LEFT_CENTER, branches, widgets::small(), c.on_surface_variant);
                ui.painter().text(pos2(rect.left() + bar_x + 250.0, mid), Align2::LEFT_CENTER, format!("{}/{}", row.counts.lines_covered, row.counts.lines), widgets::small(), c.outline);
                if response.clicked() {
                    if row.expandable && (row.target.is_none() || ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| p.x < rect.left() + 26.0 + row.depth as f32 * 16.0)) {
                        toggle = Some((row.key.clone(), row.expanded));
                    } else if let Some(target) = &row.target {
                        open = Some(target.clone());
                        if row.expandable && !row.expanded {
                            toggle = Some((row.key.clone(), false));
                        }
                    }
                }
                if response.double_clicked() {
                    if let Some(target) = &row.target {
                        open = Some(target.clone());
                    }
                }
            }
        });
        if let Some((key, expanded)) = toggle {
            if key.matches('|').count() >= 3 {
                // A class: remembered as open.
                let marker = format!("open|{key}");
                if expanded {
                    self.coverage.collapsed.remove(&marker);
                } else {
                    self.coverage.collapsed.insert(marker);
                }
            } else if expanded {
                self.coverage.collapsed.insert(key);
            } else {
                self.coverage.collapsed.remove(&key);
            }
        }
        if let Some((file, line)) = open {
            self.open_at(&file, line, 0, 0);
        }
    }
}
