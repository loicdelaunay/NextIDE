//! The "CVE" tool window: known vulnerabilities of the packages of the solution (OSV: CVE,
//! GitHub advisories, RustSec, Go) and security findings in the code, from rules and from
//! a review by the AI provider.

use super::app::{App, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::audit::{self, Dependency, Ecosystem, Severity, Vulnerability};
use crate::core::codescan::{self, CodeFinding, Source};
use crate::core::i18n::{tr, trf};
use crate::core::process::CancelToken;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Ui, pos2, vec2};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Dependencies,
    Code,
}

#[derive(Default)]
pub struct SecurityState {
    pub view: View,
    pub dependencies: Vec<Dependency>,
    pub notes: Vec<String>,
    pub vulnerabilities: Vec<Vulnerability>,
    pub code: Vec<CodeFinding>,
    pub scanning: Option<CancelToken>,
    /// Advisories read / to read.
    pub progress: Option<(usize, usize)>,
    pub reviewing: Option<CancelToken>,
    /// Requests answered / sent, for the AI review.
    pub review_progress: (usize, usize),
    pub review_errors: Vec<String>,
    pub checked_at: Option<Instant>,
    pub error: Option<String>,
    pub selected: Option<usize>,
    /// Severities hidden by the filter chips.
    pub hidden: Vec<Severity>,
    pub filter: String,
    pub direct_only: bool,
    pub list_width: Option<f32>,
}

pub fn severity_colors(th: &Theme, severity: Severity) -> (Color32, Color32) {
    let c = th.c;
    match severity {
        Severity::Critical => (c.error, c.on_error),
        Severity::High => (Theme::alpha(c.error, 0.22), c.error),
        Severity::Medium => (Theme::alpha(c.warning, 0.22), c.warning),
        Severity::Low => (Theme::alpha(c.primary, 0.18), c.primary),
        Severity::Unknown => (c.surface_container_highest, c.on_surface_variant),
    }
}

/// The command that moves a package to a fixed version.
pub fn fix_command(dependency: &Dependency, version: &str) -> String {
    match dependency.ecosystem {
        Ecosystem::NuGet => {
            let project = dependency.project.file_name().and_then(|n| n.to_str()).unwrap_or("");
            format!("dotnet add {project} package {} --version {version}", dependency.name)
        }
        Ecosystem::Crates => format!("cargo update -p {}@{} --precise {version}", dependency.name, dependency.version),
        Ecosystem::Go => format!("go get {}@v{}", dependency.name, version.trim_start_matches('v')),
        Ecosystem::Npm => format!("npm install {}@{version}", dependency.name),
        Ecosystem::PyPI => format!("python -m pip install \"{}=={version}\"", dependency.name),
    }
}

fn ago(instant: Instant) -> String {
    let seconds = instant.elapsed().as_secs();
    match seconds {
        0..=59 => tr("just now").into(),
        60..=3599 => trf("{0} min ago", &[&(seconds / 60).to_string()]),
        _ => trf("{0} h ago", &[&(seconds / 3600).to_string()]),
    }
}

impl App {
    /// Lists the packages, checks the code with the rules, then asks OSV about the packages.
    pub(super) fn check_security(&mut self) {
        let Some(solution) = self.solution.clone() else {
            self.toast("Open a solution first.", None);
            return;
        };
        if self.security.scanning.is_some() {
            return;
        }
        let cancel = CancelToken::new();
        self.security.scanning = Some(cancel.clone());
        self.security.progress = None;
        self.security.error = None;
        self.spawn(move |tx, ctx| {
            let mut dependencies = Vec::new();
            let mut notes = Vec::new();
            for project in &solution.projects {
                let inventory = audit::inventory(project);
                dependencies.extend(inventory.dependencies);
                notes.extend(inventory.notes);
            }
            let files = crate::core::index::source_files(&solution.root);
            let rules = codescan::check_files(&files);
            let _ = tx.send(Msg::SecurityInventory { dependencies: dependencies.clone(), notes, rules });
            ctx.request_repaint();
            let progress_tx = tx.clone();
            let progress_ctx = ctx.clone();
            let progress = move |done: usize, total: usize| {
                let _ = progress_tx.send(Msg::SecurityProgress(done, total));
                progress_ctx.request_repaint();
            };
            let check_cancel = cancel.clone();
            let result = audit::check(&dependencies, &move || check_cancel.is_cancelled(), &progress);
            let _ = tx.send(Msg::SecurityChecked(result));
            ctx.request_repaint();
        });
    }

    pub(super) fn on_security_inventory(&mut self, dependencies: Vec<Dependency>, notes: Vec<String>, rules: Vec<CodeFinding>) {
        self.security.dependencies = dependencies;
        self.security.notes = notes;
        // The AI's findings stay; the rules' are replaced.
        self.security.code.retain(|f| f.source == Source::Ai);
        self.security.code.extend(rules);
        sort_code(&mut self.security.code);
    }

    pub(super) fn on_security_checked(&mut self, result: Result<Vec<Vulnerability>, String>) {
        self.security.scanning = None;
        self.security.progress = None;
        match result {
            Ok(vulnerabilities) => {
                self.security.vulnerabilities = vulnerabilities;
                self.security.checked_at = Some(Instant::now());
                if self.security.view == View::Dependencies {
                    self.security.selected = None;
                }
            }
            Err(error) => self.security.error = Some(error),
        }
    }

    /// Sends the code (one file, or the riskiest files of the solution) to the AI provider.
    pub(super) fn review_security(&mut self, file: Option<PathBuf>) {
        let Some(config) = self.ai_config() else {
            self.toast("Connect an AI provider in Settings > AI first.", None);
            return;
        };
        let Some(solution) = self.solution.clone() else { return };
        if self.security.reviewing.is_some() {
            return;
        }
        // Unsaved changes are part of what is reviewed.
        self.save_all();
        let files = match &file {
            Some(file) => vec![file.clone()],
            None => crate::core::index::source_files(&solution.root),
        };
        let chunks = codescan::plan_review(&solution.root, &files, if file.is_some() { 60_000 } else { 160_000 }, 24_000);
        if chunks.is_empty() {
            self.toast("No source file to review.", None);
            return;
        }
        // The previous AI findings of what is reviewed again go away.
        let reviewed: Vec<PathBuf> = chunks.iter().flat_map(|c| c.files.iter().map(|(p, _)| p.clone())).collect();
        self.security.code.retain(|f| f.source != Source::Ai || !reviewed.contains(&f.file));
        let cancel = CancelToken::new();
        self.security.reviewing = Some(cancel.clone());
        self.security.review_progress = (0, chunks.len());
        self.security.review_errors.clear();
        self.security.view = View::Code;
        self.show_tool(Tool::Security);
        self.spawn(move |tx, ctx| {
            let total = chunks.len();
            for (index, chunk) in chunks.iter().enumerate() {
                if cancel.is_cancelled() {
                    break;
                }
                let answer = config.chat(codescan::REVIEW_INSTRUCTIONS, &chunk.prompt, 3000, Duration::from_secs(240));
                let findings = answer.and_then(|text| codescan::parse_review(&text, chunk));
                let _ = tx.send(Msg::SecurityReview { findings, done: index + 1, total, last: index + 1 == total });
                ctx.request_repaint();
            }
            if cancel.is_cancelled() {
                let _ = tx.send(Msg::SecurityReview { findings: Ok(vec![]), done: total, total, last: true });
            }
        });
    }

    pub(super) fn on_security_review(&mut self, findings: Result<Vec<CodeFinding>, String>, done: usize, total: usize, last: bool) {
        match findings {
            Ok(findings) => {
                self.security.code.extend(findings);
                sort_code(&mut self.security.code);
            }
            Err(error) => self.security.review_errors.push(error),
        }
        self.security.review_progress = (done, total);
        if last {
            self.security.reviewing = None;
            let found = self.security.code.iter().filter(|f| f.source == Source::Ai).count();
            if let Some(error) = self.security.review_errors.first().cloned() {
                self.error(trf("AI review: {0}", &[&error]));
            } else {
                self.toast(trf("AI review done: {0} finding(s).", &[&found.to_string()]), None);
            }
        }
    }

    /// Badge of the tab: critical and high vulnerabilities and findings.
    pub(super) fn security_badge(&self, th: &Theme) -> Option<(usize, Color32)> {
        let serious = |s: Severity| matches!(s, Severity::Critical | Severity::High);
        let count = self.security.vulnerabilities.iter().filter(|v| serious(v.advisory.severity)).count() + self.security.code.iter().filter(|f| serious(f.severity)).count();
        (count > 0).then_some((count, th.c.error))
    }

    fn visible_vulnerabilities(&self) -> Vec<usize> {
        let filter = self.security.filter.to_lowercase();
        self.security
            .vulnerabilities
            .iter()
            .enumerate()
            .filter(|(_, v)| !self.security.hidden.contains(&v.advisory.severity))
            .filter(|(_, v)| !self.security.direct_only || v.dependency.direct)
            .filter(|(_, v)| {
                filter.is_empty()
                    || v.dependency.name.to_lowercase().contains(&filter)
                    || v.advisory.id.to_lowercase().contains(&filter)
                    || v.advisory.aliases.iter().any(|a| a.to_lowercase().contains(&filter))
                    || v.advisory.title().to_lowercase().contains(&filter)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn visible_code(&self) -> Vec<usize> {
        let filter = self.security.filter.to_lowercase();
        self.security
            .code
            .iter()
            .enumerate()
            .filter(|(_, f)| !self.security.hidden.contains(&f.severity))
            .filter(|(_, f)| filter.is_empty() || f.title.to_lowercase().contains(&filter) || f.file.to_string_lossy().to_lowercase().contains(&filter) || f.reference.to_lowercase().contains(&filter))
            .map(|(i, _)| i)
            .collect()
    }

    pub(super) fn security_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let has_solution = self.solution.is_some();
        // First visit: check right away.
        if has_solution && self.security.checked_at.is_none() && self.security.scanning.is_none() && self.security.error.is_none() && self.security.dependencies.is_empty() {
            self.check_security();
        }
        let scanning = self.security.scanning.is_some();
        let reviewing = self.security.reviewing.is_some();
        let ai_ready = self.ai_config().is_some();
        let active_file = self.docs.get(self.active).filter(|d| !d.read_only).map(|d| d.path.clone());

        // Toolbar.
        let mut action: Option<&str> = None;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            let views = [("", "Dependencies"), ("", "Code")];
            let labels = [trf("Dependencies  {0}", &[&self.security.vulnerabilities.len().to_string()]), format!("Code  {}", self.security.code.len())];
            let options: Vec<(&str, &str)> = views.iter().zip(&labels).map(|((g, _), l)| (*g, l.as_str())).collect();
            let selected = if self.security.view == View::Dependencies { 0 } else { 1 };
            if let Some(index) = widgets::segmented(ui, &th, &options, selected) {
                self.security.view = if index == 0 { View::Dependencies } else { View::Code };
                self.security.selected = None;
            }
            ui.add_space(6.0);
            ui.add_enabled_ui(has_solution && !scanning, |ui| {
                if widgets::icon_button(ui, &th, icons::SHIELD, "Check the packages and the code again").clicked() {
                    action = Some("scan");
                }
            });
            ui.add_enabled_ui(has_solution && !reviewing, |ui| {
                let tip = if ai_ready { "Review the code with AI" } else { "Review the code with AI (connect a provider in Settings > AI)" };
                let response = widgets::icon_button(ui, &th, icons::AUTO_AWESOME, tip);
                egui::Popup::menu(&response).show(|ui| {
                    ui.set_min_width(260.0);
                    if widgets::menu_item(ui, &th, icons::ACCOUNT_TREE, "Review the solution", "", true) {
                        action = Some("review-all");
                    }
                    if widgets::menu_item(ui, &th, icons::CODE, "Review the current file", "", active_file.is_some()) {
                        action = Some("review-file");
                    }
                });
            });
            ui.add_enabled_ui(scanning || reviewing, |ui| {
                if widgets::icon_button_colored(ui, &th, icons::STOP, "Stop", c.error, 30.0).clicked() {
                    action = Some("stop");
                }
            });
            ui.add_space(6.0);
            widgets::text_field(ui, &th, &mut self.security.filter, "Filter", Some(icons::SEARCH), 160.0, true);
            for severity in [Severity::Critical, Severity::High, Severity::Medium, Severity::Low] {
                let count = match self.security.view {
                    View::Dependencies => self.security.vulnerabilities.iter().filter(|v| v.advisory.severity == severity).count(),
                    View::Code => self.security.code.iter().filter(|f| f.severity == severity).count(),
                };
                let shown = !self.security.hidden.contains(&severity);
                if widgets::chip(ui, &th, None, &format!("{} {count}", tr(severity.label())), shown && count > 0).clicked() {
                    if shown {
                        self.security.hidden.push(severity);
                    } else {
                        self.security.hidden.retain(|s| *s != severity);
                    }
                }
            }
            if self.security.view == View::Dependencies && widgets::chip(ui, &th, None, "Direct only", self.security.direct_only).clicked() {
                self.security.direct_only = !self.security.direct_only;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                let status = if reviewing {
                    let (done, total) = self.security.review_progress;
                    trf("AI review… {0} / {1}", &[&done.to_string(), &total.to_string()])
                } else if scanning {
                    match self.security.progress {
                        Some((done, total)) if total > 0 => trf("Reading advisories… {0} / {1}", &[&done.to_string(), &total.to_string()]),
                        _ => trf("Checking {0} packages…", &[&self.security.dependencies.len().to_string()]),
                    }
                } else if let Some(at) = self.security.checked_at {
                    trf("{0} packages checked {1}", &[&self.security.dependencies.len().to_string(), &ago(at)])
                } else {
                    String::new()
                };
                widgets::text(ui, status, widgets::small(), c.outline);
            });
        });
        match action {
            Some("scan") => self.check_security(),
            Some("review-all") => self.review_security(None),
            Some("review-file") => self.review_security(active_file.clone()),
            Some("stop") => {
                if let Some(cancel) = &self.security.scanning {
                    cancel.cancel();
                }
                if let Some(cancel) = &self.security.reviewing {
                    cancel.cancel();
                }
            }
            _ => {}
        }
        if scanning || reviewing {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
            let fraction = if reviewing {
                let (done, total) = self.security.review_progress;
                (total > 0).then(|| done as f32 / total as f32).filter(|f| *f > 0.0)
            } else {
                self.security.progress.filter(|(_, t)| *t > 0).map(|(d, t)| d as f32 / t as f32)
            };
            widgets::paint_progress(ui, &th, rect, fraction);
            ui.ctx().request_repaint_after_secs(0.25);
        } else {
            widgets::divider(ui, &th);
        }

        if !has_solution {
            super::panels::empty_state(ui, &th, icons::SHIELD, "No project open", "Open a solution to check its packages and its code.");
            return;
        }
        if let Some(error) = self.security.error.clone() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                widgets::icon(ui, icons::ERROR, 18.0, c.error);
                ui.add(egui::Label::new(egui::RichText::new(trf("The vulnerability database could not be reached: {0}", &[&error])).font(widgets::body()).color(c.error)).wrap());
            });
        }

        let rows = match self.security.view {
            View::Dependencies => self.visible_vulnerabilities(),
            View::Code => self.visible_code(),
        };
        if rows.is_empty() {
            let (glyph, title, detail) = match self.security.view {
                View::Dependencies if scanning => (icons::SHIELD, "Checking the packages…", String::new()),
                View::Dependencies if self.security.vulnerabilities.is_empty() && self.security.checked_at.is_some() => {
                    let mut detail = trf("{0} package(s) checked against OSV (CVE, GitHub advisories, RustSec, Go).", &[&self.security.dependencies.len().to_string()]);
                    for note in &self.security.notes {
                        detail.push('\n');
                        detail.push_str(note);
                    }
                    (icons::GPP_GOOD, "No known vulnerability", detail)
                }
                View::Code if reviewing => (icons::AUTO_AWESOME, "The AI is reviewing the code…", String::new()),
                View::Code if self.security.code.is_empty() => (
                    icons::GPP_GOOD,
                    "No finding in the code",
                    if ai_ready { "The rules found nothing. Use the AI button for a deeper review.".to_string() } else { "The rules found nothing. Connect an AI provider in Settings > AI for a deeper review.".to_string() },
                ),
                _ => (icons::FILTER_LIST, "Nothing matches the filter", String::new()),
            };
            super::panels::empty_state(ui, &th, glyph, title, &detail);
            return;
        }

        // List on the left, details on the right.
        let full = ui.available_rect_before_wrap();
        let list_width = self.security.list_width.unwrap_or(full.width() * 0.55).clamp(280.0, (full.width() - 260.0).max(280.0));
        let list_rect = Rect::from_min_size(full.min, vec2(list_width, full.height()));
        let details_rect = Rect::from_min_max(pos2(full.min.x + list_width + 6.0, full.min.y), full.max);
        let (delta, _) = widgets::sash(ui, &th, "security-split", Rect::from_min_max(pos2(list_rect.right(), full.top()), pos2(list_rect.right() + 6.0, full.bottom())), true);
        if delta != 0.0 {
            self.security.list_width = Some((list_width + delta).clamp(280.0, full.width() - 260.0));
        }
        let root = self.solution.as_ref().map(|s| s.root.clone()).unwrap_or_default();
        let mut clicked: Option<usize> = None;
        let mut open: Option<(PathBuf, usize)> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(list_rect), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt(("security-list", self.security.view == View::Code)).auto_shrink([false, false]).show_rows(ui, widgets::dense(44.0), rows.len(), |ui, range| {
                for &index in &rows[range] {
                    let selected = self.security.selected == Some(index);
                    let (rect, response) = widgets::row(ui, &th, ("security-row", self.security.view == View::Code, index), 44.0, selected);
                    let (severity, first, second) = match self.security.view {
                        View::Dependencies => {
                            let v = &self.security.vulnerabilities[index];
                            let id = v.advisory.cve().unwrap_or(&v.advisory.id).to_string();
                            let fixed = v.fixed.as_ref().map(|f| trf(", fixed in {0}", &[f])).unwrap_or_default();
                            let project = v.dependency.project.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("");
                            let how = tr(if v.dependency.direct { "direct" } else { "transitive" });
                            (v.advisory.severity, format!("{id}  ·  {}", v.advisory.title()), format!("{} {}{fixed}   ·   {how}, {project}", v.dependency.name, v.dependency.version))
                        }
                        View::Code => {
                            let f = &self.security.code[index];
                            let shown = f.file.strip_prefix(&root).unwrap_or(&f.file).display().to_string();
                            let source = tr(if f.source == Source::Ai { "AI" } else { "Rule" });
                            (f.severity, f.title.clone(), format!("{shown}:{}   ·   {source}", f.line))
                        }
                    };
                    let (bg, fg) = severity_colors(&th, severity);
                    let pill = Rect::from_min_size(pos2(rect.left() + 10.0, rect.center().y - 10.0), vec2(64.0, 20.0));
                    ui.painter().rect_filled(pill, CornerRadius::same(10), bg);
                    ui.painter().text(pill.center(), Align2::CENTER_CENTER, tr(severity.label()), widgets::label_small(), fg);
                    let x = pill.right() + 10.0;
                    let width = rect.right() - x - 10.0;
                    widgets::paint_text_clipped(ui, pos2(x, rect.top() + 14.0), width, &first, widgets::body(), c.on_surface);
                    widgets::paint_text_clipped(ui, pos2(x, rect.top() + 31.0), width, &second, widgets::small(), c.on_surface_variant);
                    if response.clicked() {
                        clicked = Some(index);
                    }
                    if response.double_clicked() {
                        open = match self.security.view {
                            View::Dependencies => {
                                let d = &self.security.vulnerabilities[index].dependency;
                                Some((d.manifest.clone(), d.line.max(1)))
                            }
                            View::Code => {
                                let f = &self.security.code[index];
                                Some((f.file.clone(), f.line))
                            }
                        };
                    }
                }
            });
        });
        if let Some(index) = clicked {
            self.security.selected = Some(index);
        }

        ui.scope_builder(egui::UiBuilder::new().max_rect(details_rect.shrink2(vec2(6.0, 4.0))), |ui| {
            egui::ScrollArea::vertical().id_salt(("security-details", self.security.view == View::Code, self.security.selected)).auto_shrink([false, false]).show(ui, |ui| {
                let target = match (self.security.view, self.security.selected) {
                    (View::Dependencies, Some(index)) => self.security.vulnerabilities.get(index).and_then(|v| vulnerability_details(ui, &th, v)),
                    (View::Code, Some(index)) => self.security.code.get(index).and_then(|f| finding_details(ui, &th, f, &root)),
                    _ => {
                        widgets::text(ui, "Select an entry to see its details. Double-click opens the file.", widgets::small(), c.outline);
                        for note in &self.security.notes {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                widgets::icon(ui, icons::INFO, 15.0, c.on_surface_variant);
                                ui.add(egui::Label::new(egui::RichText::new(note).font(widgets::small()).color(c.on_surface_variant)).wrap());
                            });
                        }
                        None
                    }
                };
                if target.is_some() {
                    open = target;
                }
            });
        });
        if let Some((path, line)) = open {
            self.open_at(&path, line, 0, 0);
        }
    }
}

/// Most severe first; one finding per line and weakness (CWE): the AI's, which explains the
/// case, over a rule's, and the most severe of the rules'.
fn sort_code(code: &mut Vec<CodeFinding>) {
    code.sort_by(|a, b| a.severity.cmp(&b.severity).then((a.source == Source::Rule).cmp(&(b.source == Source::Rule))).then(a.file.cmp(&b.file)).then(a.line.cmp(&b.line)));
    let cwe = |f: &CodeFinding| f.reference.split(" · ").next().unwrap_or("").trim().to_ascii_uppercase();
    let mut seen: Vec<(PathBuf, usize, String)> = Vec::new();
    code.retain(|f| {
        let key = (f.file.clone(), f.line, cwe(f));
        if !key.2.is_empty() && seen.contains(&key) {
            return false;
        }
        seen.push(key);
        true
    });
}

fn severity_line(ui: &mut Ui, th: &Theme, severity: Severity, extra: &str) {
    ui.horizontal(|ui| {
        let (bg, fg) = severity_colors(th, severity);
        widgets::badge(ui, tr(severity.label()), bg, fg);
        if !extra.is_empty() {
            widgets::text(ui, extra, widgets::small(), th.c.on_surface_variant);
        }
    });
}

fn paragraph(ui: &mut Ui, th: &Theme, text: &str) {
    ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::body()).color(th.c.on_surface)).wrap());
}

/// Details of a package advisory; returns where to go when a link is clicked.
fn vulnerability_details(ui: &mut Ui, th: &Theme, vulnerability: &Vulnerability) -> Option<(PathBuf, usize)> {
    let c = th.c;
    let advisory = &vulnerability.advisory;
    let dependency = &vulnerability.dependency;
    let mut open = None;
    ui.add(egui::Label::new(egui::RichText::new(advisory.title()).font(widgets::title()).color(c.on_surface)).wrap());
    ui.add_space(4.0);
    let score = advisory.score.map(|s| format!("CVSS {s:.1}")).unwrap_or_default();
    severity_line(ui, th, advisory.severity, &score);
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        for id in std::iter::once(&advisory.id).chain(&advisory.aliases) {
            let url = if id.starts_with("CVE-") { format!("https://nvd.nist.gov/vuln/detail/{id}") } else { format!("https://osv.dev/vulnerability/{id}") };
            ui.hyperlink_to(egui::RichText::new(id).font(widgets::mono(12.0)), url);
        }
    });
    ui.add_space(8.0);
    widgets::section(ui, th, "Package");
    let kind = tr(if dependency.direct { "direct dependency" } else { "transitive dependency (brought in by another package)" });
    widgets::text(ui, format!("{} {} {} — {kind}", dependency.ecosystem.label(), dependency.name, dependency.version), widgets::body(), c.on_surface);
    let manifest = dependency.manifest.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let label = if dependency.line > 0 { format!("{manifest}:{}", dependency.line) } else { manifest };
    if ui.link(egui::RichText::new(label).font(widgets::small())).clicked() {
        open = Some((dependency.manifest.clone(), dependency.line.max(1)));
    }
    ui.add_space(8.0);
    widgets::section(ui, th, "Fix");
    match &vulnerability.fixed {
        Some(version) => {
            widgets::text(ui, trf("Update to {0} or later.", &[version]), widgets::body(), c.success);
            let command = fix_command(dependency, version);
            ui.horizontal(|ui| {
                egui::Frame::NONE.fill(c.surface_container_highest).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                    widgets::text(ui, &command, widgets::mono(12.0), c.on_surface);
                });
                if widgets::icon_button(ui, th, icons::CONTENT_COPY, "Copy the command").clicked() {
                    ui.ctx().copy_text(command.clone());
                }
            });
            if !dependency.direct {
                widgets::text(ui, "It is transitive: update the package that brings it in, or reference the fixed version directly.", widgets::small(), c.on_surface_variant);
            }
        }
        None => {
            widgets::text(ui, "No fixed version is known yet.", widgets::body(), c.warning);
        }
    }
    if !advisory.details.trim().is_empty() {
        ui.add_space(8.0);
        widgets::section(ui, th, "Details");
        let details: String = advisory.details.chars().take(6000).collect();
        paragraph(ui, th, details.trim());
    }
    if let Some(vector) = &advisory.vector {
        ui.add_space(6.0);
        widgets::text(ui, vector, widgets::mono(11.5), c.outline);
    }
    if !advisory.published.is_empty() {
        widgets::text(ui, trf("Published {0}", &[advisory.published.split('T').next().unwrap_or("")]), widgets::small(), c.outline);
    }
    if !advisory.references.is_empty() {
        ui.add_space(8.0);
        widgets::section(ui, th, "References");
        for url in advisory.references.iter().take(12) {
            ui.hyperlink_to(egui::RichText::new(url).font(widgets::small()), url);
        }
    }
    open
}

fn finding_details(ui: &mut Ui, th: &Theme, finding: &CodeFinding, root: &Path) -> Option<(PathBuf, usize)> {
    let c = th.c;
    let mut open = None;
    ui.add(egui::Label::new(egui::RichText::new(&finding.title).font(widgets::title()).color(c.on_surface)).wrap());
    ui.add_space(4.0);
    let source = tr(if finding.source == Source::Ai { "found by the AI review" } else { "found by a rule" });
    severity_line(ui, th, finding.severity, &format!("{}  ·  {source}", finding.reference));
    ui.add_space(4.0);
    let shown = finding.file.strip_prefix(root).unwrap_or(&finding.file).display().to_string();
    if ui.link(egui::RichText::new(format!("{shown}:{}", finding.line)).font(widgets::small())).clicked() {
        open = Some((finding.file.clone(), finding.line));
    }
    if !finding.snippet.is_empty() {
        ui.add_space(4.0);
        egui::Frame::NONE.fill(c.surface_container_highest).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(egui::RichText::new(&finding.snippet).font(widgets::mono(12.0)).color(c.on_surface)).wrap());
        });
    }
    if !finding.detail.is_empty() {
        ui.add_space(8.0);
        widgets::section(ui, th, "Why it matters");
        paragraph(ui, th, &finding.detail);
    }
    if !finding.fix.is_empty() {
        ui.add_space(8.0);
        widgets::section(ui, th, "Fix");
        paragraph(ui, th, &finding.fix);
    }
    if finding.source == Source::Ai {
        ui.add_space(8.0);
        widgets::text(ui, "AI findings can be wrong: check the code before changing it.", widgets::small(), c.outline);
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_finding_per_line_and_weakness() {
        let finding = |source, severity, reference: &str| CodeFinding { file: "/s/a.cs".into(), line: 9, severity, title: String::new(), detail: String::new(), fix: String::new(), reference: reference.into(), source, snippet: String::new() };
        let mut code = vec![
            finding(Source::Rule, Severity::High, "CWE-89 · sql-concatenation"),
            finding(Source::Ai, Severity::Critical, "CWE-89"),
            finding(Source::Rule, Severity::High, "CWE-798 · cloud-key"),
            finding(Source::Rule, Severity::High, "CWE-798 · hardcoded-secret"),
        ];
        sort_code(&mut code);
        assert_eq!(code.len(), 2);
        assert_eq!(code[0].source, Source::Ai);
    }

    #[test]
    fn fix_commands() {
        let dependency = Dependency { ecosystem: Ecosystem::NuGet, name: "Newtonsoft.Json".into(), version: "12.0.1".into(), direct: true, project: "/s/App/App.csproj".into(), manifest: "/s/App/App.csproj".into(), line: 3 };
        assert_eq!(fix_command(&dependency, "13.0.1"), "dotnet add App.csproj package Newtonsoft.Json --version 13.0.1");
        let go = Dependency { ecosystem: Ecosystem::Go, name: "golang.org/x/text".into(), version: "v0.3.7".into(), ..dependency.clone() };
        assert_eq!(fix_command(&go, "0.3.8"), "go get golang.org/x/text@v0.3.8");
        let crate_ = Dependency { ecosystem: Ecosystem::Crates, name: "smallvec".into(), version: "1.6.0".into(), ..dependency };
        assert_eq!(fix_command(&crate_, "1.6.1"), "cargo update -p smallvec@1.6.0 --precise 1.6.1");
    }
}
