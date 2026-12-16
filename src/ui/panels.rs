//! Tool windows: the side panels (search, NuGet, SDK manager) and the bottom panels
//! (problems, build / run / tools output, usages).

use super::app::{App, Log, LspState, NuGetView, SdkLang, Usage};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::build::{OutputKind, Severity};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::paths::{format_size, same_path};
use crate::core::sdk::{self, Component, InstallProgress, KNOWN_WORKLOADS};
use crate::core::toolchain::{self, Component as ToolComponent, ServerKind, Toolchain};
use egui::{Align, Align2, Color32, Layout, Sense, Ui, pos2, vec2};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Files the Problems window lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemsScope {
    File,
    Project,
    All,
}

impl ProblemsScope {
    pub fn id(self) -> &'static str {
        match self {
            ProblemsScope::File => "file",
            ProblemsScope::Project => "project",
            ProblemsScope::All => "all",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "file" => ProblemsScope::File,
            "project" => ProblemsScope::Project,
            _ => ProblemsScope::All,
        }
    }
}

/// One entry of the Problems window.
pub(super) struct Problem<'a> {
    pub severity: Severity,
    pub code: &'a str,
    pub message: &'a str,
    pub path: Option<&'a Path>,
    /// The project of a build problem that names no file.
    pub project: Option<&'a Path>,
    /// 1-based; 0 when the problem has no line.
    pub line: usize,
    /// 0-based.
    pub column: usize,
    pub length: usize,
}

/// A problem as kept between frames (the list is computed again only when problems change).
pub(super) struct OwnedProblem {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub path: Option<PathBuf>,
    pub project: Option<PathBuf>,
    pub line: usize,
    pub column: usize,
    pub length: usize,
}

impl OwnedProblem {
    pub fn view(&self) -> Problem<'_> {
        Problem { severity: self.severity, code: &self.code, message: &self.message, path: self.path.as_deref(), project: self.project.as_deref(), line: self.line, column: self.column, length: self.length }
    }
}

/// The problems of the solution, sorted (severity, file, line), for a state of the documents,
/// the language servers and the last build; with the counts of the status bar.
pub(super) struct ProblemsCache {
    key: u64,
    items: std::sync::Arc<Vec<OwnedProblem>>,
    pub errors: usize,
    pub warnings: usize,
}

/// A path as a lookup key: Windows paths without regard to case or slash direction, as
/// `same_path` compares them.
fn path_key(path: &Path) -> Cow<'_, str> {
    if cfg!(windows) { Cow::Owned(path.to_string_lossy().replace('/', "\\").to_lowercase()) } else { path.to_string_lossy() }
}

fn relative(root: Option<&Path>, path: &Path) -> String {
    root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path).to_string_lossy().to_string()
}

fn panel_header(ui: &mut Ui, th: &Theme, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_height(widgets::dense(40.0));
        ui.add_space(14.0);
        widgets::text(ui, title, widgets::title(), th.c.on_surface);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(6.0);
            add(ui);
        });
    });
}

pub(super) fn empty_state(ui: &mut Ui, th: &Theme, glyph: &str, title: &str, detail: &str) {
    ui.add_space(28.0);
    ui.vertical_centered(|ui| {
        widgets::icon(ui, glyph, 40.0, th.c.outline);
        ui.add_space(6.0);
        widgets::text(ui, title, widgets::title(), th.c.on_surface_variant);
        if !detail.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr(detail)).font(widgets::small()).color(th.c.outline)).wrap());
        }
    });
}

impl App {
    // ------------------------------------------------------------ side: explorer

    pub(super) fn explorer_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let mut refresh = false;
        let mut new_project = false;
        let mut locate = false;
        let mut options = self.explorer.options;
        panel_header(ui, &th, "Explorer", |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let menu = widgets::icon_button(ui, &th, icons::MORE_VERT, "Options");
            egui::Popup::menu(&menu).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_min_width(250.0);
                let check = |ui: &mut Ui, on: &mut bool, text: &str| {
                    if widgets::menu_check(ui, &th, *on, text) {
                        *on = !*on;
                    }
                };
                widgets::section(ui, &th, "Behavior");
                check(ui, &mut options.always_select_opened, "Always select opened file");
                check(ui, &mut options.single_click, "Open files with single click");
                widgets::section(ui, &th, "Appearance");
                check(ui, &mut options.structure, "Show structure of the current file");
                check(ui, &mut options.show_members, "Show members");
                check(ui, &mut options.folders_first, "Folders always on top");
                check(ui, &mut options.show_all_files, "Show all files (bin, obj, hidden folders)");
            });
            refresh = widgets::icon_button(ui, &th, icons::REFRESH, "Refresh").clicked();
            new_project = widgets::icon_button(ui, &th, icons::ADD, "New project").clicked();
            if widgets::icon_button(ui, &th, icons::UNFOLD_LESS, "Collapse all").clicked() {
                self.explorer.collapse_all();
            }
            locate = widgets::icon_button(ui, &th, icons::FILTER_CENTER_FOCUS, "Select opened file").clicked();
        });
        // The solution and its projects, or the folders on disk (as the system's file explorer).
        if self.solution.as_ref().is_some_and(|s| !s.projects.is_empty()) {
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                if widgets::chip(ui, &th, Some(icons::ACCOUNT_TREE), "Projects", !options.folder_view).on_hover_text(tr("The solution and its projects")).clicked() {
                    options.folder_view = false;
                }
                if widgets::chip(ui, &th, Some(icons::FOLDER), "Folders", options.folder_view).on_hover_text(tr("The folders and files on disk")).clicked() {
                    options.folder_view = true;
                }
            });
            ui.add_space(4.0);
        }
        // Another view: the file shown in the editor is selected in it.
        if options.folder_view != self.explorer.options.folder_view {
            locate = true;
        }
        if refresh {
            self.reload_solution();
            self.explorer.refresh();
        }
        if new_project {
            self.dialog = Some(super::dialogs::Dialog::new_project(self));
        }
        if options != self.explorer.options {
            if options.show_all_files != self.explorer.options.show_all_files || options.folders_first != self.explorer.options.folders_first {
                self.explorer.refresh();
            }
            self.explorer.options = options;
            self.db.set_setting(keys::EXPLORER_OPTIONS, &options.to_bits().to_string());
        }
        // The file shown in the editor, selected in the tree on demand or as it changes.
        let active = self.docs.get(self.active).map(|d| d.path.clone());
        let follow = options.always_select_opened && active != self.explorer_followed;
        if let Some(path) = active.as_ref().filter(|_| locate || follow) {
            if self.explorer.reveal(path) {
                self.explorer.scroll_to_selected = true;
                self.explorer_followed = active.clone();
            }
        }

        let modified = self.docs.iter().filter(|d| d.buffer.is_modified()).map(|d| d.path.clone()).collect();
        let startup = self.startup_project.clone();
        self.engine_banner(ui, &th);
        let full = ui.available_rect_before_wrap();
        let structure_height = if options.structure { self.structure_height.clamp(80.0, (full.height() - 140.0).max(80.0)) } else { 0.0 };
        let tree_rect = egui::Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - structure_height));
        let mut tree = ui.new_child(egui::UiBuilder::new().max_rect(tree_rect).layout(Layout::top_down(Align::Min)));
        let actions = self.explorer.show(&mut tree, &th, startup.as_deref(), &modified);

        if options.structure {
            // The structure of the current file, under a draggable separator.
            let sash = egui::Rect::from_min_max(pos2(full.left(), tree_rect.bottom() - 3.0), pos2(full.right(), tree_rect.bottom() + 3.0));
            ui.painter().hline(full.x_range().shrink(8.0), tree_rect.bottom(), egui::Stroke::new(1.0, c.outline_variant));
            let (delta, released) = widgets::sash(ui, &th, "structure", sash, false);
            if delta != 0.0 {
                self.structure_height = (self.structure_height - delta).clamp(80.0, (full.height() - 140.0).max(80.0));
            }
            if released {
                self.db.set_setting(keys::STRUCTURE_HEIGHT, &self.structure_height.to_string());
            }
            let rect = egui::Rect::from_min_max(pos2(full.left(), tree_rect.bottom() + 1.0), full.max);
            let mut section = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
            let shown = self.docs.get_mut(self.active).filter(|d| d.media.is_none()).map(|doc| {
                let caret_line = doc.caret_line_col().0 + 1;
                (doc.path.clone(), doc.symbols(), doc.symbol_details(), caret_line)
            });
            let file = shown.as_ref().map(|(path, symbols, details, caret_line)| super::structure::StructureFile { path, symbols, details, caret_line: *caret_line });
            match super::structure::show(&mut section, &th, &mut self.structure, file) {
                Some(super::structure::StructureAction::Goto(line, column, length)) => {
                    if let Some((path, ..)) = &shown {
                        self.open_at(path, line, column, length);
                    }
                }
                Some(super::structure::StructureAction::Hide) => {
                    self.explorer.options.structure = false;
                    self.db.set_setting(keys::EXPLORER_OPTIONS, &self.explorer.options.to_bits().to_string());
                }
                Some(super::structure::StructureAction::ToggleSort) => {
                    self.structure.sort = !self.structure.sort;
                    self.db.set_setting_bool(keys::STRUCTURE_SORT, self.structure.sort);
                }
                None => {}
            }
        }
        ui.allocate_rect(full, egui::Sense::hover());
        for action in actions {
            self.handle_explorer_action(action);
        }
    }

    fn handle_explorer_action(&mut self, action: super::explorer::ExplorerAction) {
        use super::dialogs::{Dialog, InputKind};
        use super::explorer::ExplorerAction::*;
        match action {
            Open(path) => {
                self.open_file(&path);
            }
            NewClass(directory) => self.dialog = Some(Dialog::input(InputKind::NewClass(directory))),
            NewFile(directory) => self.dialog = Some(Dialog::input(InputKind::NewFile(directory))),
            NewFolder(directory) => self.dialog = Some(Dialog::input(InputKind::NewFolder(directory))),
            Rename(path) => self.dialog = Some(Dialog::input(InputKind::RenamePath(path))),
            Delete(path) => self.dialog = Some(Dialog::confirm_delete(&path)),
            SetStartup(path) => self.set_startup_project(path),
            ManagePackages(path) => {
                if let Some(solution) = &self.solution {
                    self.nuget.project = solution.projects.iter().position(|p| p.path == path).unwrap_or(0);
                }
                self.show_tool(super::app::Tool::NuGet);
            }
            NewProject => self.dialog = Some(Dialog::new_project(self)),
            CopyPath(path) => self.ctx.copy_text(path.to_string_lossy().to_string()),
            OpenInTerminal(dir) => self.open_terminal_in(&dir),
            OpenWith(path, chooser) => self.open_with(&path, chooser),
            RevealInSystem(path) => {
                if let Err(error) = crate::core::media::reveal(&path) {
                    self.error(error);
                }
            }
            DragOut(path) => self.drag_out(vec![path]),
            OpenAt(path, line, column, length) => self.open_at(&path, line, column, length),
            Build { project, action, options } => self.build_project_with(action, project, options),
            InstallDependencies(project) => self.build_project(crate::core::build::BuildAction::Restore, project),
            Preview(path) => self.open_preview(&path),
            Documentation(path) => self.open_api_doc(&path),
            ProtoExplorer(path) => self.open_proto_explorer(Some(&path)),
            ManageReferences(path) => {
                // The other .NET projects of the solution, ticked when referenced.
                let Some(solution) = self.solution.clone() else { return };
                let referenced: Vec<PathBuf> = solution.projects.iter().find(|p| p.path == path).map(|p| p.project_refs.clone()).unwrap_or_default();
                let others: Vec<(PathBuf, bool, bool)> = solution
                    .projects
                    .iter()
                    .filter(|p| p.is_dotnet() && p.path != path)
                    .map(|p| {
                        let on = referenced.iter().any(|r| crate::core::paths::same_path(r, &p.path) || std::fs::canonicalize(r).ok() == std::fs::canonicalize(&p.path).ok());
                        (p.path.clone(), on, on)
                    })
                    .collect();
                self.dialog = Some(Dialog::References { project: path, others });
            }
            Tech(path, action) => self.tech_action(path, action),
            RunTests(None) => self.run_tests(vec![]),
            RunTests(Some(project)) => {
                let ids: Vec<String> = self.tests.cases.iter().filter(|c| c.project == project).map(|c| c.id.clone()).collect();
                if ids.is_empty() {
                    self.toast("No tests found in this project yet.", None);
                } else {
                    self.run_tests(ids);
                }
            }
        }
    }

    // -------------------------------------------------------------- side: search

    pub(super) fn search_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let replacing = self.search.replace.text.is_some();
        let mut toggle_replace = false;
        panel_header(ui, &th, if replacing { "Replace in files" } else { "Find in files" }, |ui| {
            let (container, content) = super::search_replace::toggle_colors(&th, replacing);
            toggle_replace = widgets::icon_button_tonal(ui, &th, icons::FIND_REPLACE, "Replace in files", container, content).clicked();
        });
        if toggle_replace {
            self.search.replace.text = if replacing { None } else { Some(String::new()) };
            self.search.replace.focus = !replacing;
        }
        let mut run = false;
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let response = widgets::text_field(ui, &th, &mut self.search.query, "Search the solution", Some(icons::SEARCH), ui.available_width() - 10.0, true);
            if self.search.focus {
                response.request_focus();
                self.search.focus = false;
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                run = true;
                response.request_focus();
            }
        });
        self.search_replace_field(ui, &th);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let options = &mut self.search.options;
            for (flag, text, tip) in [(&mut options.match_case, "Aa", "Match case"), (&mut options.whole_word, "Word", "Whole word"), (&mut options.regex, ".*", "Regular expression")] {
                if widgets::chip(ui, &th, None, text, *flag).on_hover_text(tr(tip)).clicked() {
                    *flag = !*flag;
                    run = true;
                }
            }
        });
        if run && !self.search.query.is_empty() {
            self.search_in_files();
        }
        ui.add_space(2.0);

        if self.solution.is_none() {
            empty_state(ui, &th, icons::SEARCH, "No solution open", "");
            return;
        }
        if self.search.busy {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                widgets::progress(ui, &th, None, ui.available_width() - 12.0);
            });
        }
        if self.search.searched.is_empty() {
            empty_state(ui, &th, icons::MANAGE_SEARCH, "Search every file", "Backed by the trigram index in nextide.db — results are instant even on large solutions.");
            return;
        }
        let results = &self.search.results;
        let files = results.iter().map(|r| &r.path).collect::<std::collections::BTreeSet<_>>().len();
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            let summary = if results.is_empty() { trf("No results for “{0}”", &[&self.search.searched]) } else { trf("{0} result(s) in {1} file(s)", &[&results.len().to_string(), &files.to_string()]) };
            widgets::text(ui, summary, widgets::small(), c.on_surface_variant);
        });

        // Flatten into rows: a header per file, then its hits.
        enum Row<'a> {
            File(&'a Path, usize),
            Hit(&'a crate::core::index::TextHit),
        }
        let mut rows: Vec<Row> = Vec::new();
        let mut current: Option<&Path> = None;
        for hit in results {
            if current != Some(hit.path.as_path()) {
                current = Some(hit.path.as_path());
                rows.push(Row::File(&hit.path, results.iter().filter(|r| r.path == hit.path).count()));
            }
            rows.push(Row::Hit(hit));
        }
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let mut open: Option<(PathBuf, usize, usize, usize)> = None;
        // Replacing: each line as it will be, and Replace buttons on the rows.
        let preview = self.search.replace.preview(&self.search.searched).filter(|_| !self.search.replace.busy);
        let mut replace: Option<Vec<crate::core::index::TextHit>> = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("search-results").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
            for (index, row) in rows[range.clone()].iter().enumerate() {
                let (rect, response) = widgets::row(ui, &th, ("search", range.start + index), 24.0, false);
                match row {
                    Row::File(path, count) => {
                        super::fileicons::paint(ui.painter(), rect.min + vec2(20.0, 12.0), 15.0, path, false);
                        let mut width = widgets::paint_badge(ui, pos2(rect.right() - 12.0, rect.center().y), &count.to_string(), c.surface_container_highest, c.on_surface_variant);
                        if preview.is_some() && super::search_replace::row_button(ui, &th, rect, 16.0 + width, ("file", path), icons::FIND_REPLACE, &trf("Replace the {0} occurrence(s) of this file", &[&count.to_string()])) {
                            replace = Some(results.iter().filter(|h| h.path.as_path() == *path).cloned().collect());
                        }
                        if preview.is_some() {
                            width += 28.0;
                        }
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 34.0, rect.center().y), rect.width() - 54.0 - width, &relative(root.as_deref(), path), widgets::label(), c.on_surface);
                        if response.clicked() {
                            open = Some((path.to_path_buf(), 1, 0, 0));
                        }
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, &th, icons::OPEN_IN_NEW, "Open", "", true) {
                                open = Some((path.to_path_buf(), 1, 0, 0));
                            }
                            if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy path", "", true) {
                                ui.ctx().copy_text(path.to_string_lossy().to_string());
                            }
                        });
                    }
                    Row::Hit(hit) => {
                        let trimmed = hit.text.trim_start();
                        let offset = hit.text.chars().count() - trimmed.chars().count();
                        ui.painter().text(pos2(rect.left() + 56.0, rect.center().y), Align2::RIGHT_CENTER, hit.line.to_string(), widgets::mono(11.0), c.outline);
                        let mut job = egui::text::LayoutJob::default();
                        let plain = egui::TextFormat { font_id: widgets::mono(12.0), color: c.on_surface_variant, ..Default::default() };
                        let strong = egui::TextFormat { font_id: widgets::mono(12.0), color: c.on_primary_container, background: c.primary_container, ..Default::default() };
                        let chars: Vec<char> = trimmed.chars().collect();
                        let start = hit.column.saturating_sub(offset).min(chars.len());
                        let end = (start + hit.length).min(chars.len());
                        job.append(&chars[..start].iter().collect::<String>(), 0.0, plain.clone());
                        job.append(&chars[start..end].iter().collect::<String>(), 0.0, strong);
                        job.append(&chars[end..].iter().collect::<String>(), 0.0, plain);
                        job.wrap = egui::text::TextWrapping { max_width: rect.width() - 76.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                        if let Some((matcher, template)) = &preview {
                            job = super::search_replace::preview_job(&th, hit, trimmed, offset, matcher, template, rect.width() - 104.0);
                            if ui.rect_contains_pointer(rect) && super::search_replace::row_button(ui, &th, rect, 8.0, ("hit", range.start + index), icons::FIND_REPLACE, "Replace this occurrence") {
                                replace = Some(vec![(*hit).clone()]);
                            }
                        }
                        let galley = ui.painter().layout_job(job);
                        ui.painter().galley(pos2(rect.left() + 64.0, rect.center().y - galley.size().y / 2.0), galley, c.on_surface);
                        if response.clicked() {
                            open = Some((hit.path.clone(), hit.line, hit.column, hit.length));
                        }
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, &th, icons::OPEN_IN_NEW, "Open at this line", "", true) {
                                open = Some((hit.path.clone(), hit.line, hit.column, hit.length));
                            }
                            if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy line", "", true) {
                                ui.ctx().copy_text(hit.text.trim().to_string());
                            }
                            if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy location", "", true) {
                                ui.ctx().copy_text(format!("{}:{}", hit.path.display(), hit.line));
                            }
                        });
                    }
                }
            }
        });
        if let Some(hits) = replace {
            self.replace_hits(hits);
        } else if let Some((path, line, column, length)) = open {
            self.open_at(&path, line, column, length);
        }
    }

    // --------------------------------------------------------------- side: NuGet

    pub(super) fn nuget_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let mut recheck = false;
        panel_header(ui, &th, "Libs", |ui| {
            recheck = widgets::icon_button(ui, &th, icons::REFRESH, "Check for updates").clicked();
        });
        if recheck {
            self.check_nuget_updates();
        }
        let Some(solution) = self.solution.clone().filter(|s| !s.projects.is_empty()) else {
            empty_state(ui, &th, icons::PACKAGE_2, "No project open", "Open a solution to manage its packages.");
            return;
        };
        self.nuget.project = self.nuget.project.min(solution.projects.len() - 1);
        let project = solution.projects[self.nuget.project].clone();
        let updates: Vec<crate::core::nuget::PackageUpdate> = self.nuget.updates.get(&project.path).cloned().unwrap_or_default();

        ui.horizontal(|ui| {
            ui.add_space(12.0);
            egui::ComboBox::from_id_salt("nuget-project").width(ui.available_width() - 24.0).selected_text(egui::RichText::new(&project.name).font(widgets::label())).show_ui(ui, |ui| {
                for (index, candidate) in solution.projects.iter().enumerate() {
                    let count = self.nuget.updates.get(&candidate.path).map(Vec::len).unwrap_or(0);
                    let label = if count > 0 { if count > 1 { trf("{0}   ({1} updates)", &[&candidate.name, &count.to_string()]) } else { trf("{0}   (1 update)", &[&candidate.name]) } } else { candidate.name.clone() };
                    ui.selectable_value(&mut self.nuget.project, index, label);
                }
            });
        });
        ui.add_space(2.0);

        // Installed / Updates / Browse, like Visual Studio's package manager.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(6.0);
            let views = [
                (NuGetView::Installed, icons::INVENTORY_2, "Installed", Some((project.packages.len(), c.on_surface_variant))),
                (NuGetView::Updates, icons::UPGRADE, "Updates", (!updates.is_empty()).then_some((updates.len(), c.tertiary))),
                (NuGetView::Browse, icons::SEARCH, "Browse", None),
                (NuGetView::Check, icons::FACT_CHECK, "Check", {
                    let problems = self.nuget.checks.iter().filter(|c| c.state != crate::core::nuget::RestoreState::Ready).count();
                    (problems > 0).then_some((problems, c.error))
                }),
            ];
            // Icons only when the window is too narrow for the four titles.
            let compact = ui.available_width() < 470.0;
            for (view, glyph, title, badge) in views {
                let selected = self.nuget.view == view;
                let shown = if compact && !selected { "" } else { title };
                if widgets::tab(ui, &th, Some(glyph), shown, badge, selected).on_hover_text(tr(title)).clicked() {
                    self.nuget.view = view;
                }
            }
        });
        widgets::divider(ui, &th);
        ui.add_space(4.0);

        if self.nuget.busy || self.sdk.busy_tool.is_some() || self.nuget.updates_busy {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                widgets::progress(ui, &th, None, ui.available_width() - 12.0);
            });
        }

        let mut add: Option<(String, String)> = None;
        let mut remove: Option<String> = None;
        let mut update: Vec<(String, String)> = Vec::new();
        let mut restore: Option<Option<PathBuf>> = None;
        let mut recheck_restore = false;
        let open_page = |ui: &Ui, id: &str| ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://www.nuget.org/packages/{id}")));

        match self.nuget.view {
            NuGetView::Check => {
                use crate::core::nuget::RestoreState;
                let checks = self.nuget.checks.clone();
                let not_ready = checks.iter().filter(|c| c.state != RestoreState::Ready).count();
                let summary = if self.nuget.checking && checks.is_empty() {
                    tr("Checking the packages of every project…").to_string()
                } else if checks.is_empty() {
                    tr("No .NET project in this solution.").to_string()
                } else if not_ready == 0 {
                    trf("Every project is restored: its packages are downloaded and ready ({0}).", &[&checks.len().to_string()])
                } else {
                    trf("{0} of {1} projects need their dependencies installed.", &[&not_ready.to_string(), &checks.len().to_string()])
                };
                let wrapped = |ui: &mut Ui, indent: f32, text: String, font: egui::FontId, color: egui::Color32| {
                    ui.horizontal(|ui| {
                        ui.add_space(indent);
                        ui.vertical(|ui| {
                            ui.set_max_width((ui.available_width() - 10.0).max(60.0));
                            ui.add(egui::Label::new(egui::RichText::new(text).font(font).color(color)).wrap());
                        });
                    });
                };
                wrapped(ui, 12.0, summary, widgets::small(), if not_ready > 0 { c.error } else { c.on_surface_variant });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.add_enabled_ui(self.build_cancel.is_none(), |ui| {
                        if widgets::button(ui, &th, if not_ready > 0 { Btn::Filled } else { Btn::Tonal }, Some(icons::DOWNLOAD), "Install dependencies").on_hover_text(tr("Restore every project (dotnet restore, npm install…)")).clicked() {
                            restore = Some(None);
                        }
                    });
                    if widgets::icon_button(ui, &th, icons::REFRESH, "Check again").clicked() {
                        recheck_restore = true;
                    }
                    if widgets::icon_button(ui, &th, icons::FOLDER_OPEN, "Show the packages folder").clicked() {
                        let _ = crate::core::media::reveal(&self.paths.nuget_packages);
                    }
                });
                // Where the packages and NuGet caches are: all in the workspace folder.
                let root = self.paths.root.clone();
                let short = |p: &Path| p.strip_prefix(&root).map(|r| format!("workspace/{}", r.to_string_lossy().replace('\\', "/"))).unwrap_or_else(|_| p.to_string_lossy().to_string());
                wrapped(ui, 12.0, trf("Packages: {0}", &[&short(&self.paths.nuget_packages)]), widgets::small(), c.outline);
                wrapped(ui, 12.0, trf("Caches: {0}, {1}, {2}", &[&short(&self.paths.nuget_http_cache), &short(&self.paths.nuget_plugins_cache), &short(&self.paths.nuget_scratch)]), widgets::small(), c.outline);
                ui.add_space(4.0);
                egui::ScrollArea::vertical().id_salt("nuget-check").auto_shrink([false, false]).show(ui, |ui| {
                    for check in &checks {
                        let (glyph, color) = match check.state {
                            RestoreState::Ready => (icons::CHECK_CIRCLE, c.success),
                            RestoreState::NotRestored | RestoreState::Outdated => (icons::WARNING, c.warning),
                            RestoreState::Problems => (icons::ERROR, c.error),
                        };
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            widgets::icon(ui, glyph, 18.0, color);
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(&check.name).font(widgets::label()).color(c.on_surface));
                                widgets::text(ui, check.summary(), widgets::small(), c.on_surface_variant);
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.add_enabled_ui(self.build_cancel.is_none(), |ui| {
                                    if widgets::icon_button(ui, &th, icons::DOWNLOAD, &trf("Install the dependencies of {0}", &[&check.name])).clicked() {
                                        restore = Some(Some(check.project.clone()));
                                    }
                                });
                            });
                        });
                        // What is wrong, under the project.
                        let mut details: Vec<(String, egui::Color32)> = Vec::new();
                        if let Some(folder) = &check.other_folder {
                            details.push((trf("Restored by another tool into {0}: install again to use the workspace folder.", &[&folder.display().to_string()]), c.warning));
                        }
                        for missing in check.missing.iter().take(8) {
                            details.push((trf("Missing: {0}", &[missing]), c.error));
                        }
                        if check.missing.len() > 8 {
                            details.push((trf("… and {0} more", &[&(check.missing.len() - 8).to_string()]), c.error));
                        }
                        for message in check.messages.iter().take(5) {
                            let error = message.to_ascii_lowercase().starts_with("error");
                            details.push((message.clone(), if error { c.error } else { c.warning }));
                        }
                        for (text, color) in details {
                            let text = if text.chars().count() > 220 { format!("{}…", text.chars().take(220).collect::<String>()) } else { text };
                            wrapped(ui, 42.0, text, widgets::small(), color);
                        }
                        ui.add_space(6.0);
                    }
                    ui.add_space(12.0);
                });
            }
            NuGetView::Installed => {
                ui.spacing_mut().item_spacing.y = 2.0;
                egui::ScrollArea::vertical().id_salt("nuget-installed").auto_shrink([false, false]).show(ui, |ui| {
                    if project.packages.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(14.0);
                            widgets::text(ui, "No package references. Browse nuget.org to add one.", widgets::small(), c.outline);
                        });
                    }
                    for package in &project.packages {
                        let available = updates.iter().find(|u| u.id.eq_ignore_ascii_case(&package.id));
                        let (rect, response) = widgets::row(ui, &th, ("installed", &package.id), 34.0, false);
                        widgets::paint_icon(ui, egui::Rect::from_min_size(rect.min + vec2(10.0, 7.0), egui::Vec2::splat(20.0)), icons::PACKAGE_2, 17.0, c.tertiary);
                        let delete = egui::Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), egui::Vec2::splat(26.0));
                        let mut right = delete.left() - 4.0;
                        if let Some(available) = available {
                            let button = egui::Rect::from_center_size(pos2(right - 12.0, rect.center().y), egui::Vec2::splat(26.0));
                            let hit = ui.interact(button, ui.scope_id().with(("update", &package.id)), Sense::click());
                            if hit.hovered() {
                                ui.painter().circle_filled(button.center(), 13.0, Theme::alpha(c.tertiary, 0.16));
                            }
                            widgets::paint_icon(ui, button, icons::UPGRADE, 17.0, c.tertiary);
                            if hit.on_hover_text(trf("Update to {0}", &[&available.latest])).clicked() {
                                update.push((available.id.clone(), available.latest.clone()));
                            }
                            right = button.left() - 4.0;
                            right -= widgets::paint_badge(ui, pos2(right, rect.center().y), &available.latest, c.tertiary_container, c.on_tertiary_container) + 4.0;
                        }
                        right -= widgets::paint_badge(ui, pos2(right, rect.center().y), package.version.as_deref().unwrap_or(tr("central")), c.surface_container_highest, c.on_surface_variant);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.center().y), right - rect.left() - 44.0, &package.id, widgets::label(), c.on_surface);
                        let hit = ui.interact(delete, ui.scope_id().with(("remove", &package.id)), Sense::click());
                        widgets::paint_icon(ui, delete, icons::DELETE, 16.0, if hit.hovered() { c.error } else { c.outline });
                        if hit.on_hover_text(tr("Remove package")).clicked() {
                            remove = Some(package.id.clone());
                        }
                        response.context_menu(|ui| {
                            if let Some(available) = available {
                                if widgets::menu_item(ui, &th, icons::UPGRADE, &trf("Update to {0}", &[&available.latest]), "", true) {
                                    update.push((available.id.clone(), available.latest.clone()));
                                }
                            }
                            if widgets::menu_item(ui, &th, icons::OPEN_IN_BROWSER, "Open on nuget.org", "", true) {
                                open_page(ui, &package.id);
                            }
                            if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy package id", "", true) {
                                ui.ctx().copy_text(package.id.clone());
                            }
                            ui.separator();
                            if widgets::menu_item(ui, &th, icons::DELETE, "Remove", "", true) {
                                remove = Some(package.id.clone());
                            }
                        });
                    }
                    ui.add_space(12.0);
                });
            }
            NuGetView::Updates => {
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    let summary = if self.nuget.updates_busy && updates.is_empty() {
                        "Checking nuget.org for newer versions…".to_string()
                    } else if updates.is_empty() {
                        "Every package is up to date.".to_string()
                    } else {
                        trf("{0} package(s) can be updated.", &[&updates.len().to_string()])
                    };
                    widgets::text(ui, summary, widgets::small(), c.on_surface_variant);
                    if !updates.is_empty() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(8.0);
                            ui.add_enabled_ui(self.sdk.busy_tool.is_none(), |ui| {
                                if widgets::button(ui, &th, Btn::Tonal, Some(icons::UPGRADE), "Update all").clicked() {
                                    update.extend(updates.iter().map(|u| (u.id.clone(), u.latest.clone())));
                                }
                            });
                        });
                    }
                });
                ui.spacing_mut().item_spacing.y = 2.0;
                egui::ScrollArea::vertical().id_salt("nuget-updates").auto_shrink([false, false]).show(ui, |ui| {
                    for available in &updates {
                        let (rect, response) = widgets::row(ui, &th, ("update-row", &available.id), 44.0, false);
                        widgets::paint_icon(ui, egui::Rect::from_min_size(pos2(rect.left() + 10.0, rect.center().y - 10.0), egui::Vec2::splat(20.0)), icons::UPGRADE, 17.0, c.tertiary);
                        let button = egui::Rect::from_center_size(pos2(rect.right() - 26.0, rect.center().y), egui::Vec2::splat(30.0));
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + 14.0), rect.width() - 90.0, &available.id, widgets::label(), c.on_surface);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + 31.0), rect.width() - 90.0, &format!("{}  →  {}", available.current, available.latest), widgets::mono(11.5), c.on_surface_variant);
                        let hit = ui.interact(button, ui.scope_id().with(("update-one", &available.id)), Sense::click());
                        if hit.hovered() {
                            ui.painter().circle_filled(button.center(), 15.0, Theme::alpha(c.primary, 0.12));
                        }
                        widgets::paint_icon(ui, button, icons::DOWNLOAD, 19.0, c.primary);
                        if hit.on_hover_text(trf("Update to {0}", &[&available.latest])).clicked() {
                            update.push((available.id.clone(), available.latest.clone()));
                        }
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, &th, icons::UPGRADE, &trf("Update to {0}", &[&available.latest]), "", true) {
                                update.push((available.id.clone(), available.latest.clone()));
                            }
                            if widgets::menu_item(ui, &th, icons::OPEN_IN_BROWSER, "Release notes on nuget.org", "", true) {
                                open_page(ui, &format!("{}/{}", available.id, available.latest));
                            }
                        });
                    }
                    ui.add_space(12.0);
                });
            }
            NuGetView::Browse => {
                let mut run = false;
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    let response = widgets::text_field(ui, &th, &mut self.nuget.query, "Search nuget.org", Some(icons::SEARCH), ui.available_width() - 10.0, true);
                    run = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    if widgets::chip(ui, &th, None, "Include prerelease", self.nuget.prerelease).clicked() {
                        self.nuget.prerelease = !self.nuget.prerelease;
                        run = !self.nuget.query.is_empty();
                    }
                });
                if run {
                    self.search_nuget();
                }
                ui.spacing_mut().item_spacing.y = 2.0;
                egui::ScrollArea::vertical().id_salt("nuget-browse").auto_shrink([false, false]).show(ui, |ui| match &self.nuget.results {
                    None => {
                        ui.horizontal(|ui| {
                            ui.add_space(14.0);
                            widgets::text(ui, "Search nuget.org, then add a package with one click.", widgets::small(), c.outline);
                        });
                    }
                    Some(Err(error)) => {
                        ui.horizontal(|ui| {
                            ui.add_space(14.0);
                            ui.add(egui::Label::new(egui::RichText::new(trf("Search failed: {0}", &[&error.to_string()])).font(widgets::small()).color(c.error)).wrap());
                        });
                    }
                    Some(Ok(packages)) => {
                        if packages.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(14.0);
                                widgets::text(ui, "No packages found.", widgets::small(), c.outline);
                            });
                        }
                        for package in packages {
                            let installed = project.packages.iter().any(|p| p.id.eq_ignore_ascii_case(&package.id));
                            let (rect, response) = widgets::row(ui, &th, ("result", &package.id), 62.0, false);
                            let button = egui::Rect::from_center_size(pos2(rect.right() - 26.0, rect.top() + 20.0), egui::Vec2::splat(30.0));
                            let text_width = rect.width() - 70.0;
                            let mut x = rect.left() + 14.0;
                            x += widgets::paint_text_clipped(ui, pos2(x, rect.top() + 14.0), text_width - 80.0, &package.id, widgets::label(), c.on_surface) + 6.0;
                            if package.verified {
                                ui.painter().text(pos2(x + 6.0, rect.top() + 14.0), Align2::CENTER_CENTER, icons::VERIFIED, widgets::icon_font(14.0), c.primary);
                            }
                            widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.top() + 32.0), text_width, &package.description.replace('\n', " "), widgets::small(), c.on_surface_variant);
                            widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.top() + 49.0), text_width, &trf("{0} · {1} downloads · {2}", &[&package.version, &package.downloads_display(), &package.authors]), widgets::small(), c.outline);
                            let hit = ui.interact(button, ui.scope_id().with(("add", &package.id)), Sense::click());
                            let (glyph, color) = if installed { (icons::CHECK_CIRCLE, c.success) } else { (icons::DOWNLOAD, c.primary) };
                            if hit.hovered() && !installed {
                                ui.painter().circle_filled(button.center(), 15.0, Theme::alpha(c.primary, 0.12));
                            }
                            widgets::paint_icon(ui, button, glyph, 19.0, color);
                            if hit.on_hover_text(tr(if installed { "Already referenced" } else { "Add to project" })).clicked() && !installed {
                                add = Some((package.id.clone(), package.version.clone()));
                            }
                            response.context_menu(|ui| {
                                if widgets::menu_item(ui, &th, icons::ADD, &trf("Add {0} to {1}", &[&package.version, &project.name]), "", !installed) {
                                    add = Some((package.id.clone(), package.version.clone()));
                                }
                                if widgets::menu_item(ui, &th, icons::OPEN_IN_BROWSER, "Open on nuget.org", "", true) {
                                    open_page(ui, &package.id);
                                }
                            });
                        }
                        ui.add_space(12.0);
                    }
                });
            }
        }

        if let Some((id, version)) = add {
            self.add_package(project.path.clone(), id, Some(version));
        }
        if let Some(id) = remove {
            self.remove_package(project.path.clone(), id);
        }
        if !update.is_empty() {
            self.update_packages(project.path.clone(), update);
        }
        if let Some(target) = restore {
            self.build_project(crate::core::build::BuildAction::Restore, target);
        }
        if recheck_restore {
            self.check_restores(false);
        }
    }

    /// The "SDKs & tools" page of the settings.
    /// The SDK page: one tab per language family.
    pub(super) fn sdk_settings(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add_space(8.0);
            let tabs: [(SdkLang, &str, &str); 6] = [
                (SdkLang::Dotnet, icons::DEPLOYED_CODE, ".NET"),
                (SdkLang::Toolchain(Toolchain::Cpp), icons::MEMORY, "C / C++"),
                (SdkLang::Toolchain(Toolchain::Rust), icons::SETTINGS_SUGGEST, "Rust"),
                (SdkLang::Toolchain(Toolchain::Go), icons::ROCKET_LAUNCH, "Go"),
                (SdkLang::Toolchain(Toolchain::Node), icons::JAVASCRIPT, "JavaScript"),
                (SdkLang::Toolchain(Toolchain::Python), icons::CODE_BLOCKS, "Python"),
            ];
            for (lang, glyph, label) in tabs {
                let ready = match lang {
                    SdkLang::Dotnet => self.env.active().is_some(),
                    SdkLang::Toolchain(t) => self.toolchains.get(&t).map(|s| s.is_ready()).unwrap_or(false),
                };
                let badge = ready.then_some((0usize, th.c.success));
                if widgets::tab(ui, &th, Some(glyph), label, badge, self.sdk.lang == lang).clicked() {
                    self.sdk.lang = lang;
                }
            }
        });
        let separator = ui.available_rect_before_wrap();
        ui.painter().hline(separator.x_range(), separator.top(), egui::Stroke::new(1.0, th.c.outline_variant));
        ui.add_space(10.0);
        if self.toolchains.is_empty() && !self.toolchains_scanning {
            self.scan_toolchains();
        }
        match self.sdk.lang {
            SdkLang::Dotnet => self.dotnet_settings(ui),
            SdkLang::Toolchain(toolchain) => self.toolchain_settings(ui, toolchain),
        }
    }

    fn install_progress_rows(&self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        for (title, progress) in &self.sdk.installs {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    let (text, fraction) = match progress {
                        InstallProgress::Downloading { done, total } if *total > 0 => (trf("Downloading {0} — {1} / {2}", &[tr(title), &format_size(*done), &format_size(*total)]), Some(*done as f32 / *total as f32)),
                        InstallProgress::Downloading { done, .. } if *done > 0 => (trf("Downloading {0} — {1}", &[tr(title), &format_size(*done)]), None),
                        InstallProgress::Downloading { .. } => (trf("Installing {0}…", &[tr(title)]), None),
                        InstallProgress::Verifying => (trf("Verifying {0}…", &[tr(title)]), None),
                        InstallProgress::Extracting => (trf("Installing {0}…", &[tr(title)]), None),
                    };
                    widgets::text(ui, text, widgets::small(), c.on_surface);
                    widgets::progress(ui, &th, fraction, ui.available_width() - 14.0);
                });
            });
        }
    }

    /// C/C++, Rust, Go or JavaScript: what was found, what can be downloaded, the language server.
    fn toolchain_settings(&mut self, ui: &mut Ui, toolchain: Toolchain) {
        let th = self.th.clone();
        let c = th.c;
        let status = self.toolchains.get(&toolchain).cloned();
        let mut install: Option<ToolComponent> = None;
        let mut remove: Option<ToolComponent> = None;
        let mut rescan = false;

        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let intro = trf("{0} toolchains found on this machine are used as they are. Missing ones can be downloaded into the workspace folder next to NextIDE: nothing is installed system-wide.", &[toolchain.label()]);
            ui.add(egui::Label::new(egui::RichText::new(intro).font(widgets::small()).color(c.on_surface_variant)).wrap());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                rescan = widgets::icon_button(ui, &th, icons::REFRESH, "Look for the tools again").clicked();
            });
        });
        ui.spacing_mut().item_spacing.y = 4.0;
        self.install_progress_rows(ui);

        // What is installed.
        ui.add_space(6.0);
        widgets::section(ui, &th, "Toolchain");
        let Some(status) = status else {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                widgets::progress(ui, &th, None, 120.0);
                widgets::text(ui, "Looking for the tools…", widgets::small(), c.on_surface_variant);
            });
            if rescan {
                self.scan_toolchains();
            }
            return;
        };
        let tool_row = |ui: &mut Ui, tool: &toolchain::Tool, id: &str| {
            let (rect, _) = widgets::row(ui, &th, ("tool", id, &tool.name), 46.0, false);
            let (glyph, color) = if tool.found() { (icons::CHECK_CIRCLE, c.success) } else if tool.problem.is_some() { (icons::WARNING, c.warning) } else { (icons::RADIO_BUTTON_UNCHECKED, c.outline) };
            widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), egui::Vec2::splat(20.0)), glyph, 18.0, color);
            let title = match &tool.version {
                Some(version) => format!("{} {version}", tool.name),
                None => tool.name.clone(),
            };
            ui.painter().text(pos2(rect.left() + 42.0, rect.top() + 15.0), Align2::LEFT_CENTER, title, widgets::label(), c.on_surface);
            let detail = match (&tool.path, &tool.problem) {
                (Some(path), _) => path.display().to_string(),
                (None, Some(problem)) => problem.clone(),
                (None, None) => tr("Not found").to_string(),
            };
            widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.top() + 33.0), rect.width() - 140.0, &detail, widgets::mono(10.5), c.on_surface_variant);
            if tool.managed {
                widgets::paint_badge(ui, pos2(rect.right() - 12.0, rect.center().y), tr("workspace"), c.secondary_container, c.on_secondary_container);
            }
        };
        for tool in &status.tools {
            tool_row(ui, tool, "t");
        }
        if !status.is_ready() {
            let hint = match toolchain {
                Toolchain::Cpp if cfg!(windows) => "No C/C++ compiler was found. Download LLVM-MinGW below (self-contained clang), or install the Visual Studio Build Tools.",
                Toolchain::Cpp => "No C/C++ compiler was found. Install gcc or clang with the package manager (for example: sudo apt install build-essential cmake).",
                Toolchain::Rust => "Rust is not installed. Download it below: rustup installs the stable toolchain into the workspace folder.",
                Toolchain::Go => "Go is not installed. Download it below.",
                Toolchain::Node => "Node.js is not installed. Download the LTS release below.",
                Toolchain::Python => "Python is not installed. Download it below (a self-contained CPython with pip), or install it from python.org. Its language server, Pyright, runs on Node.js (JavaScript tab).",
            };
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                widgets::card(ui, c.surface_container_highest, |ui| {
                    ui.set_width(ui.available_width() - 12.0);
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::INFO, 17.0, c.primary);
                        ui.add(egui::Label::new(egui::RichText::new(tr(hint)).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                });
            });
        }

        // Downloads.
        ui.add_space(6.0);
        widgets::section(ui, &th, "Download into the workspace");
        for component in toolchain.components() {
            let installed = component.is_installed(&self.paths);
            let busy = self.sdk.installs.contains_key(&component.title());
            let (rect, _) = widgets::row(ui, &th, ("component", component.title()), 50.0, false);
            ui.painter().text(pos2(rect.left() + 14.0, rect.top() + 16.0), Align2::LEFT_CENTER, tr(&component.title()), widgets::label(), c.on_surface);
            widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.top() + 35.0), rect.width() - 130.0, tr(component.description()), widgets::small(), c.on_surface_variant);
            let mut right = rect.right() - 26.0;
            for (glyph, tip, action) in [(icons::DOWNLOAD, if installed { "Update" } else { "Download and install" }, 0), (icons::DELETE, "Remove from the workspace", 1)] {
                if action == 1 && !installed {
                    continue;
                }
                let button = egui::Rect::from_center_size(pos2(right, rect.center().y), egui::Vec2::splat(30.0));
                let response = ui.interact(button, ui.scope_id().with(("component-action", component.title(), action)), Sense::click());
                if response.hovered() && !busy {
                    ui.painter().circle_filled(button.center(), 15.0, Theme::alpha(if action == 1 { c.error } else { c.primary }, 0.12));
                }
                let color = if busy { c.outline } else if action == 1 { c.on_surface_variant } else { c.primary };
                widgets::paint_icon(ui, button, if action == 0 && installed { icons::UPDATE } else { glyph }, 19.0, color);
                if response.on_hover_text(tr(tip)).clicked() && !busy {
                    if action == 0 { install = Some(*component) } else { remove = Some(*component) }
                }
                right -= 34.0;
            }
            if installed {
                widgets::paint_badge(ui, pos2(right + 8.0, rect.center().y), tr("installed"), c.secondary_container, c.on_secondary_container);
            }
        }

        // Language servers.
        let mut restart_kind: Option<ServerKind> = None;
        for &kind in toolchain.servers() {
            let Some(server) = status.server_tool(kind).cloned() else { continue };
            ui.add_space(6.0);
            widgets::section(ui, &th, &trf("Language server — {0} ({1})", &[tr(kind.label()), kind.language_label()]));
            tool_row(ui, &server, "server");
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    let (state, line) = self.server_state(kind);
                    let (glyph, color, text) = match &state {
                        LspState::Ready => (icons::AUTO_AWESOME, c.success, tr("Running — completion, diagnostics, navigation, rename and formatting are available").to_string()),
                        LspState::Starting | LspState::Loading => (icons::HOURGLASS_EMPTY, c.primary, if line.is_empty() { tr("Starting…").to_string() } else { tr(&line).to_string() }),
                        LspState::Off(reason) => (icons::INFO, c.outline, tr(reason).to_string()),
                    };
                    ui.horizontal(|ui| {
                        widgets::icon(ui, glyph, 17.0, color);
                        ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                    ui.add(egui::Label::new(egui::RichText::new(tr(ToolComponent::Server(kind).description())).font(widgets::small()).color(c.outline)).wrap());
                    ui.horizontal(|ui| {
                        let component = ToolComponent::Server(kind);
                        let busy = self.sdk.installs.contains_key(&component.title());
                        ui.add_enabled_ui(!busy, |ui| {
                            if widgets::button(ui, &th, Btn::Tonal, Some(icons::DOWNLOAD), if server.found() { "Update" } else { "Install" }).clicked() {
                                install = Some(component);
                            }
                        });
                        if server.found() && widgets::button(ui, &th, Btn::Text, Some(icons::RESTART_ALT), "Restart").clicked() {
                            restart_kind = Some(kind);
                        }
                        if component.is_installed(&self.paths) && widgets::button(ui, &th, Btn::Danger, Some(icons::DELETE), "Remove").clicked() {
                            remove = Some(component);
                        }
                    });
                });
            });
        }
        ui.add_space(16.0);

        if rescan {
            self.toolchains.clear();
            self.scan_toolchains();
        }
        if let Some(component) = install {
            self.install_tool(component);
        }
        if let Some(component) = remove {
            self.remove_tool(component);
        }
        if let Some(kind) = restart_kind {
            self.restart_server(kind);
        }
    }

    fn dotnet_settings(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let mut reload = false;
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(egui::RichText::new(tr("SDKs, runtimes and tools are downloaded into the workspace folder next to NextIDE.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                reload = widgets::icon_button(ui, &th, icons::REFRESH, "Check for available versions").clicked();
            });
        });
        if self.sdk.channels.is_none() && !self.sdk.loading {
            reload = true;
        }
        if reload {
            self.load_channels();
            self.refresh_workloads();
            self.refresh_storage();
        }

        let active = self.env.active();
        let installed = self.env.all_sdks();
        let mut install: Option<(String, Component)> = None;
        let mut uninstall = None;
        let mut install_server = false;
        let mut restart_server = false;
        let mut install_workload: Option<String> = None;
        let mut install_debugger = false;
        let mut install_diagnostics = None;

        ui.spacing_mut().item_spacing.y = 4.0;
        ui.vertical(|ui| {
            // Active installation.
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() - 12.0);
                    widgets::card(ui, c.surface_container_highest, |ui| {
                        ui.set_width(ui.available_width());
                        match &active {
                            Some(installation) => {
                                ui.horizontal(|ui| {
                                    widgets::icon(ui, icons::CHECK_CIRCLE, 18.0, c.success);
                                    widgets::text(ui, if installation.in_workspace { "Using the workspace SDK" } else { "Using the system SDK" }, widgets::label(), c.on_surface);
                                });
                                ui.add(egui::Label::new(egui::RichText::new(installation.root.display().to_string()).font(widgets::mono(11.0)).color(c.on_surface_variant)).wrap());
                            }
                            None => {
                                ui.horizontal(|ui| {
                                    widgets::icon(ui, icons::WARNING, 18.0, c.warning);
                                    widgets::text(ui, "No .NET SDK found", widgets::label(), c.on_surface);
                                });
                                ui.add(egui::Label::new(egui::RichText::new(tr("Install one below: it is downloaded into workspace/sdks next to NextIDE, nothing is installed system-wide.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
                            }
                        }
                    });
                });
            });

            // Downloads in progress.
            self.install_progress_rows(ui);
            if let Some(tool) = &self.sdk.busy_tool {
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        widgets::text(ui, format!("{tool}…"), widgets::small(), c.on_surface);
                        widgets::progress(ui, &th, None, ui.available_width() - 14.0);
                    });
                });
            }

            // Installed SDKs.
            ui.add_space(6.0);
            widgets::section(ui, &th, "Installed SDKs");
            if installed.is_empty() {
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    widgets::text(ui, "None yet.", widgets::small(), c.outline);
                });
            }
            for sdk_version in &installed {
                let (rect, _) = widgets::row(ui, &th, ("sdk", &sdk_version.path), 32.0, false);
                widgets::paint_icon(ui, egui::Rect::from_min_size(rect.min + vec2(10.0, 6.0), egui::Vec2::splat(20.0)), icons::DEPLOYED_CODE, 17.0, c.primary);
                ui.painter().text(pos2(rect.left() + 36.0, rect.center().y), Align2::LEFT_CENTER, format!(".NET SDK {}", sdk_version.text), widgets::body(), c.on_surface);
                let mut right = rect.right() - 12.0;
                if sdk_version.in_workspace {
                    let delete = egui::Rect::from_center_size(pos2(right - 10.0, rect.center().y), egui::Vec2::splat(24.0));
                    let response = ui.interact(delete, ui.scope_id().with(("del-sdk", &sdk_version.text)), Sense::click());
                    widgets::paint_icon(ui, delete, icons::DELETE, 16.0, if response.hovered() { c.error } else { c.outline });
                    if response.on_hover_text(tr("Remove from the workspace")).clicked() {
                        uninstall = Some(sdk_version.clone());
                    }
                    right -= 28.0;
                }
                widgets::paint_badge(ui, pos2(right, rect.center().y), tr(if sdk_version.in_workspace { "workspace" } else { "system" }), if sdk_version.in_workspace { c.primary_container } else { c.surface_container_highest }, if sdk_version.in_workspace { c.on_primary_container } else { c.on_surface_variant });
            }

            // Available channels.
            ui.add_space(6.0);
            widgets::section(ui, &th, "Available from Microsoft");
            match &self.sdk.channels {
                None => {
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        widgets::progress(ui, &th, None, ui.available_width() - 14.0);
                    });
                }
                Some(Err(error)) => {
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(egui::RichText::new(trf("The release feed could not be reached: {0}", &[&error.to_string()])).font(widgets::small()).color(c.error)).wrap());
                            widgets::text(ui, "You can still install a channel directly:", widgets::small(), c.on_surface_variant);
                            ui.horizontal_wrapped(|ui| {
                                for major in [11, 10, 9, 8] {
                                    if widgets::chip(ui, &th, Some(icons::DOWNLOAD), &format!(".NET {major} SDK"), false).clicked() {
                                        install = Some((format!("{major}.0"), Component::Sdk));
                                    }
                                }
                            });
                        });
                    });
                }
                Some(Ok(channels)) => {
                    for channel in channels.iter().filter(|ch| !ch.is_eol()) {
                        let has_sdk = installed.iter().any(|s| s.text == channel.latest_sdk);
                        let has_any = installed.iter().any(|s| s.major == channel.major);
                        let (rect, _) = widgets::row(ui, &th, ("channel", &channel.version), 52.0, false);
                        ui.painter().text(pos2(rect.left() + 14.0, rect.top() + 17.0), Align2::LEFT_CENTER, format!(".NET {}", channel.major), widgets::title(), c.on_surface);
                        let lts = channel.support_label();
                        widgets::paint_badge(ui, pos2(rect.left() + 118.0, rect.top() + 17.0), lts, if lts == "LTS" { c.tertiary_container } else { c.surface_container_highest }, if lts == "LTS" { c.on_tertiary_container } else { c.on_surface_variant });
                        let detail = if channel.eol_date.is_empty() { format!("SDK {}", channel.latest_sdk) } else { trf("SDK {0} · supported until {1}", &[&channel.latest_sdk, &channel.eol_date]) };
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.top() + 37.0), rect.width() - 130.0, &detail, widgets::small(), c.on_surface_variant);
                        let sdk_button = egui::Rect::from_center_size(pos2(rect.right() - 26.0, rect.center().y), egui::Vec2::splat(30.0));
                        let runtime_button = egui::Rect::from_center_size(pos2(rect.right() - 60.0, rect.center().y), egui::Vec2::splat(30.0));
                        if has_sdk {
                            widgets::paint_icon(ui, sdk_button, icons::CHECK_CIRCLE, 19.0, c.success);
                            ui.interact(sdk_button, ui.scope_id().with(("ok", &channel.version)), Sense::hover()).on_hover_text(tr("The latest SDK of this channel is installed"));
                        } else {
                            let response = ui.interact(sdk_button, ui.scope_id().with(("get", &channel.version)), Sense::click());
                            if response.hovered() {
                                ui.painter().circle_filled(sdk_button.center(), 15.0, Theme::alpha(c.primary, 0.12));
                            }
                            widgets::paint_icon(ui, sdk_button, if has_any { icons::UPDATE } else { icons::DOWNLOAD }, 19.0, c.primary);
                            if response.on_hover_text(trf("Download SDK {0} into the workspace", &[&channel.latest_sdk])).clicked() {
                                install = Some((channel.version.clone(), Component::Sdk));
                            }
                            let response = ui.interact(runtime_button, ui.scope_id().with(("rt", &channel.version)), Sense::click());
                            if response.hovered() {
                                ui.painter().circle_filled(runtime_button.center(), 15.0, Theme::alpha(c.secondary, 0.12));
                            }
                            widgets::paint_icon(ui, runtime_button, icons::MEMORY, 18.0, c.secondary);
                            if response.on_hover_text(tr("Download only the runtime (to run apps targeting this version)")).clicked() {
                                install = Some((channel.version.clone(), Component::Runtime));
                            }
                        }
                    }
                }
            }

            // Language server.
            ui.add_space(6.0);
            widgets::section(ui, &th, "C# language server");
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    let server = sdk::language_server_executable(&self.paths);
                    let (glyph, color, text) = match (&self.lsp_state, &server) {
                        (LspState::Ready, _) => (icons::CHECK_CIRCLE, c.success, tr("Running — code intelligence is available").to_string()),
                        (LspState::Loading, _) | (LspState::Starting, _) => (icons::HOURGLASS_EMPTY, c.primary, if self.lsp_status.is_empty() { tr("Starting…").to_string() } else { tr(&self.lsp_status).to_string() }),
                        (LspState::Off(reason), _) => (icons::INFO, c.outline, tr(reason).to_string()),
                    };
                    let text = match sdk::language_server_version(&self.paths) {
                        Some(version) => trf("{0} · version {1}", &[&text, &version]),
                        None => text,
                    };
                    ui.horizontal(|ui| {
                        widgets::icon(ui, glyph, 17.0, color);
                        ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!self.sdk.installs.contains_key(super::app::LANGUAGE_SERVER_KEY), |ui| {
                            if widgets::button(ui, &th, Btn::Tonal, Some(icons::DOWNLOAD), if server.is_some() { "Update" } else { "Install" }).clicked() {
                                install_server = true;
                            }
                        });
                        if server.is_some() && self.solution.is_some() && widgets::button(ui, &th, Btn::Text, Some(icons::RESTART_ALT), "Restart").clicked() {
                            restart_server = true;
                        }
                    });
                });
            });

            // Debugger.
            ui.add_space(6.0);
            widgets::section(ui, &th, "Debugger");
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    let installed_debugger = sdk::debugger_executable(&self.paths).is_some();
                    ui.horizontal(|ui| {
                        widgets::icon(ui, if installed_debugger { icons::CHECK_CIRCLE } else { icons::INFO }, 17.0, if installed_debugger { c.success } else { c.outline });
                        ui.add(egui::Label::new(egui::RichText::new(tr(if installed_debugger { "netcoredbg is installed — breakpoints, stepping and variables are available" } else { "netcoredbg (open source) is downloaded from GitHub into workspace/tools" })).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                    ui.add_enabled_ui(!self.sdk.installs.contains_key(".NET debugger"), |ui| {
                        if widgets::button(ui, &th, Btn::Tonal, Some(icons::DOWNLOAD), if installed_debugger { "Update" } else { "Install" }).clicked() {
                            install_debugger = true;
                        }
                    });
                });
            });

            self.tech_sdk_section(ui, &th);
            install_diagnostics = self.diagnostic_tools_settings(ui);

            // Workloads.
            ui.add_space(6.0);
            widgets::section(ui, &th, "Workloads");
            let workloads = self.sdk.workloads.clone().unwrap_or_default();
            for (id, title, description) in KNOWN_WORKLOADS {
                let has = workloads.iter().any(|w| w == id) || (id != "maui" && id.starts_with("maui") && workloads.iter().any(|w| w == "maui"));
                let (rect, _) = widgets::row(ui, &th, ("workload", id), 46.0, false);
                ui.painter().text(pos2(rect.left() + 14.0, rect.top() + 15.0), Align2::LEFT_CENTER, tr(title), widgets::label(), c.on_surface);
                widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.top() + 33.0), rect.width() - 64.0, tr(description), widgets::small(), c.on_surface_variant);
                let button = egui::Rect::from_center_size(pos2(rect.right() - 26.0, rect.center().y), egui::Vec2::splat(30.0));
                if has {
                    widgets::paint_icon(ui, button, icons::CHECK_CIRCLE, 19.0, c.success);
                } else {
                    let response = ui.interact(button, ui.scope_id().with(("wl", id)), Sense::click());
                    if response.hovered() {
                        ui.painter().circle_filled(button.center(), 15.0, Theme::alpha(c.primary, 0.12));
                    }
                    widgets::paint_icon(ui, button, icons::DOWNLOAD, 19.0, if active.is_some() { c.primary } else { c.outline });
                    if response.on_hover_text(format!("dotnet workload install {id}")).clicked() && active.is_some() {
                        install_workload = Some(id.to_string());
                    }
                }
            }

            ui.add_space(16.0);
        });
        self.decompiler_settings(ui, &th);

        if let Some((channel, component)) = install {
            self.install_component(&channel, component);
        }
        if let Some(version) = uninstall {
            match sdk::uninstall_sdk(&version) {
                Ok(()) => {
                    self.toast(trf(".NET SDK {0} removed.", &[&version.text]), None);
                    self.refresh_resources(false);
                    self.refresh_storage();
                }
                Err(error) => self.error(error),
            }
        }
        if install_server {
            self.install_language_server();
        }
        if let Some(tool) = install_diagnostics {
            self.apply_diagnostic_tool_install(tool);
        }
        if install_debugger {
            self.install_debugger();
        }
        if restart_server {
            self.restart_language_server();
        }
        if let Some(id) = install_workload {
            self.install_workload(&id);
        }
    }

    /// Size of each workspace sub-folder (Workspace page of the settings).
    pub(super) fn storage_settings(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        if !self.sdk.sizes_requested {
            self.sdk.sizes_requested = true;
            self.refresh_storage();
        }
        widgets::section(ui, &th, "Workspace storage");
        let total: u64 = self.sdk.sizes.iter().map(|s| s.2).sum();
        for (title, folder, size) in &self.sdk.sizes {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
            ui.painter().text(pos2(rect.left() + 14.0, rect.center().y), Align2::LEFT_CENTER, tr(title), widgets::small(), c.on_surface);
            ui.painter().text(pos2(rect.right() - 14.0, rect.center().y), Align2::RIGHT_CENTER, format_size(*size), widgets::mono(11.0), c.on_surface_variant);
            ui.painter().text(pos2(rect.right() - 90.0, rect.center().y), Align2::RIGHT_CENTER, format!("workspace/{folder}"), widgets::mono(10.5), c.outline);
        }
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            ui.add(egui::Label::new(egui::RichText::new(trf("Total {0} · {1}", &[&format_size(total), &self.paths.root.display().to_string()])).font(widgets::small()).color(c.outline)).wrap());
        });
    }

    // ------------------------------------------------------------- bottom panels

    /// Every problem known, without repeats: the live ones of open files, what the servers
    /// analysing the whole solution say about the other files, and the last build for the rest.
    /// Every problem, computed again only when the documents' problems, the servers' or the
    /// last build's changed (thousands of them do not slow the frames down).
    pub(super) fn problems(&self) -> std::sync::Arc<Vec<OwnedProblem>> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.workspace_generation.hash(&mut hasher);
        self.build_diagnostics.len().hash(&mut hasher);
        (self.build_diagnostics.as_ptr() as usize).hash(&mut hasher);
        for doc in &self.docs {
            doc.path.hash(&mut hasher);
            doc.diagnostics_version.hash(&mut hasher);
            ServerKind::for_file(doc.language, &doc.path).is_some_and(|k| self.server_ready(k)).hash(&mut hasher);
        }
        let key = hasher.finish();
        if let Some(cache) = self.problems_cache.borrow().as_ref().filter(|c| c.key == key) {
            return cache.items.clone();
        }
        let mut items: Vec<OwnedProblem> = self
            .collect_problems()
            .into_iter()
            .map(|p| OwnedProblem { severity: p.severity, code: p.code.to_string(), message: p.message.to_string(), path: p.path.map(Path::to_path_buf), project: p.project.map(Path::to_path_buf), line: p.line, column: p.column, length: p.length })
            .collect();
        items.sort_by(|a, b| a.severity.cmp(&b.severity).then_with(|| a.path.cmp(&b.path)).then(a.line.cmp(&b.line)));
        let count = |severity: Severity| items.iter().filter(|p| p.severity == severity).count();
        let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
        let items = std::sync::Arc::new(items);
        *self.problems_cache.borrow_mut() = Some(ProblemsCache { key, items: items.clone(), errors, warnings });
        items
    }

    fn collect_problems(&self) -> Vec<Problem<'_>> {
        let mut problems: Vec<Problem> = Vec::new();
        let open: HashSet<Cow<str>> = self.docs.iter().map(|d| path_key(&d.path)).collect();
        for doc in &self.docs {
            for d in &doc.diagnostics {
                problems.push(Problem { severity: d.severity, code: &d.code, message: &d.message, path: Some(&doc.path), project: None, line: d.line, column: d.column.saturating_sub(1), length: d.range.len() });
            }
        }
        let mut covered: HashSet<Cow<str>> = HashSet::new();
        let mut analysed: HashSet<(Cow<str>, usize, &str)> = HashSet::new();
        for files in self.workspace_diagnostics.values() {
            for (path, items) in files {
                let key = path_key(path);
                if open.contains(&key) {
                    continue;
                }
                for d in items.iter().filter(|d| d.severity != Severity::Hint) {
                    let length = if d.range.end.line == d.range.start.line { d.range.end.character.saturating_sub(d.range.start.character) } else { 0 };
                    let line = d.range.start.line + 1;
                    problems.push(Problem { severity: d.severity, code: &d.code, message: &d.message, path: Some(path), project: None, line, column: d.range.start.character, length });
                    analysed.insert((key.clone(), line, &d.code));
                }
                covered.insert(key);
            }
        }
        if !self.build_diagnostics.is_empty() {
            let served: HashSet<Cow<str>> = self.docs.iter().filter(|d| ServerKind::for_file(d.language, &d.path).is_some_and(|k| self.server_ready(k))).map(|d| path_key(&d.path)).collect();
            for d in &self.build_diagnostics {
                if let Some(file) = &d.file {
                    let key = path_key(file);
                    // A file the solution-wide analysis covers: its compiler errors are live
                    // there; analyzer warnings (not analysed in closed files) come from the build.
                    let repeated = covered.contains(&key) && (d.code.starts_with("CS") || analysed.contains(&(key.clone(), d.line, d.code.as_str())));
                    if served.contains(&key) || repeated {
                        continue;
                    }
                }
                problems.push(Problem { severity: d.severity, code: &d.code, message: &d.message, path: d.file.as_deref(), project: d.project.as_deref().map(Path::new), line: d.line, column: d.column.saturating_sub(1), length: 0 });
            }
        }
        problems
    }

    pub(super) fn problems_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        self.problems_shown_at = ui.input(|i| i.time);
        let cached = self.problems();
        let mut problems: Vec<Problem> = cached.iter().map(OwnedProblem::view).collect();

        // Scopes, as in Rider: the current file, its project, every project.
        let active = self.docs.get(self.active).filter(|d| d.media.is_none()).map(|d| d.path.as_path());
        let project = active.and_then(|a| self.solution.as_ref()?.project_for_file(a));
        let in_file = |p: &Problem| p.path.zip(active).is_some_and(|(path, active)| same_path(path, active));
        let in_project = |p: &Problem| match (project, p.path, p.project) {
            (Some(project), Some(path), _) => path.starts_with(project.dir()),
            (Some(project), None, Some(owner)) => same_path(owner, &project.path),
            _ => false,
        };
        // Severities shown (errors, warnings, the rest), as toggles.
        let mut severities = self.problems_severities;
        let severity_bit = |severity: Severity| match severity {
            Severity::Error => 1u8,
            Severity::Warning => 2,
            _ => 4,
        };
        let in_scope = |p: &Problem| match self.problems_scope {
            ProblemsScope::File => in_file(p),
            ProblemsScope::Project => in_project(p),
            ProblemsScope::All => true,
        };
        let by_severity = [Severity::Error, Severity::Warning, Severity::Info].map(|s| problems.iter().filter(|p| in_scope(p) && severity_bit(p.severity) == severity_bit(s)).count());
        let shown = |p: &Problem| severities & severity_bit(p.severity) != 0;
        let counts = [problems.iter().filter(|p| shown(p) && in_file(p)).count(), problems.iter().filter(|p| shown(p) && in_project(p)).count(), problems.iter().filter(|p| shown(p)).count()];
        let file_name = active.and_then(|a| a.file_name()).map(|n| n.to_string_lossy().to_string());
        let mut scope = self.problems_scope;
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(10.0);
            let options = [
                (ProblemsScope::File, "Current file", file_name.as_ref().map(|n| trf("Problems of {0}", &[n])).unwrap_or_else(|| tr("No file is open").into())),
                (ProblemsScope::Project, "Project", project.map(|p| trf("Problems of the {0} project", &[&p.name])).unwrap_or_else(|| tr("The current file belongs to no project").into())),
                (ProblemsScope::All, "All projects", tr("Problems of every project of the solution").into()),
            ];
            for ((value, label, tip), count) in options.into_iter().zip(counts) {
                let text = if count > 0 { format!("{}  {count}", tr(label)) } else { label.to_string() };
                if widgets::chip(ui, &th, None, &text, scope == value).on_hover_text(tip).clicked() {
                    scope = value;
                }
            }
            ui.add_space(10.0);
            for ((bit, glyph, label), count) in [(1u8, icons::ERROR, "Errors"), (2, icons::WARNING, "Warnings"), (4, icons::INFO, "Infos")].into_iter().zip(by_severity) {
                let on = severities & bit != 0;
                let text = format!("{count}");
                if widgets::chip(ui, &th, Some(glyph), &text, on).on_hover_text(if on { trf("Hide the {0}", &[&tr(label).to_lowercase()]) } else { trf("Show the {0}", &[&tr(label).to_lowercase()]) }).clicked() {
                    severities ^= bit;
                }
            }
        });
        ui.add_space(4.0);
        match scope {
            ProblemsScope::File => problems.retain(|p| in_file(p)),
            ProblemsScope::Project => problems.retain(|p| in_project(p)),
            ProblemsScope::All => {}
        }
        problems.retain(|p| severities & severity_bit(p.severity) != 0);

        let mut open: Option<(PathBuf, usize, usize, usize)> = None;
        let mut analysis_action: Option<super::inspections::ProblemAction> = None;
        if problems.is_empty() {
            let detail = match scope {
                ProblemsScope::File => match &file_name {
                    Some(name) => trf("{0} has no errors or warnings.", &[name]),
                    None => "Open a file to see its problems.".into(),
                },
                ProblemsScope::Project => match project {
                    Some(project) => trf("The {0} project has no errors or warnings.", &[&project.name]),
                    None => "The current file belongs to no project.".into(),
                },
                ProblemsScope::All => "Errors and warnings of every project, from the editor, the language servers and builds, are listed here.".into(),
            };
            let detail = if severities != 7 { trf("{0} (Some severities are hidden: see the toggles above.)", &[tr(&detail)]) } else { detail };
            empty_state(ui, &th, icons::TASK_ALT, "No problems", &detail);
        } else {
            let root = self.solution.as_ref().map(|s| s.root.as_path());
            // Code column as wide as the longest code (CS0103, E0308, UnusedVariable…), within bounds.
            let longest = problems.iter().map(|p| p.code).max_by_key(|c| c.chars().count()).unwrap_or("");
            let code_width = ui.painter().layout_no_wrap(longest.to_string(), widgets::mono(11.5), c.on_surface_variant).size().x.clamp(52.0, 150.0);
            let message_x = 36.0 + code_width + 12.0;
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt("problems").auto_shrink([false, false]).show_rows(ui, widgets::dense(26.0), problems.len(), |ui, range| {
                for (index, problem) in problems[range.clone()].iter().enumerate() {
                    let (rect, response) = widgets::row(ui, &th, ("problem", range.start + index), 26.0, false);
                    let glyph = match problem.severity {
                        Severity::Error => icons::ERROR,
                        Severity::Warning => icons::WARNING,
                        _ => icons::INFO,
                    };
                    widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), egui::Vec2::splat(20.0)), glyph, 16.0, th.severity(problem.severity));
                    let location = match problem.path {
                        Some(path) if problem.line > 0 => format!("{}:{}", relative(root, path), problem.line),
                        Some(path) => relative(root, path),
                        None => String::new(),
                    };
                    let location_width = ui.painter().layout_no_wrap(location.clone(), widgets::small(), c.outline).size().x.min(rect.width() * 0.4);
                    widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.center().y), code_width, problem.code, widgets::mono(11.5), c.on_surface_variant);
                    widgets::paint_text_clipped(ui, pos2(rect.left() + message_x, rect.center().y), rect.width() - message_x - 24.0 - location_width, problem.message, widgets::body(), c.on_surface);
                    widgets::paint_text_clipped(ui, pos2(rect.right() - 12.0 - location_width, rect.center().y), location_width, &location, widgets::small(), c.outline);
                    let target = problem.path.map(|path| (path.to_path_buf(), problem.line.max(1), problem.column, problem.length));
                    let response = response.on_hover_text(problem.message);
                    if response.clicked() && target.is_some() {
                        open = target.clone();
                    }
                    response.context_menu(|ui| {
                        if widgets::menu_item(ui, &th, icons::OPEN_IN_NEW, "Go to the problem", "", target.is_some()) {
                            open = target.clone();
                        }
                        if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy message", "", true) {
                            ui.ctx().copy_text(problem.message.to_string());
                        }
                        if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy with code and location", "", true) {
                            ui.ctx().copy_text(format!("{} {}: {}", location, problem.code, problem.message));
                        }
                        if widgets::menu_item(ui, &th, icons::OPEN_IN_BROWSER, &trf("Look up {0} online", &[problem.code]), "", !problem.code.is_empty()) {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://www.bing.com/search?q={}+C%23", problem.code)));
                        }
                        if let Some(action) = super::inspections::problem_menu(ui, &th, problem.path, problem.code, problem.line) {
                            analysis_action = Some(action);
                        }
                    });
                }
            });
        }
        if severities != self.problems_severities {
            self.problems_severities = severities;
            self.db.set_setting(keys::PROBLEMS_SEVERITIES, &severities.to_string());
        }
        if scope != self.problems_scope {
            self.problems_scope = scope;
            self.db.set_setting(keys::PROBLEMS_SCOPE, scope.id());
            self.workspace_outdated = true;
        }
        if let Some((path, line, column, length)) = open {
            self.open_at(&path, line, column, length);
        }
        if let Some(action) = analysis_action {
            self.apply_problem_action(action);
        }
    }

    pub(super) fn log_panel(&mut self, ui: &mut Ui, log: Log) {
        let th = self.th.clone();
        let c = th.c;
        let lines = match log {
            Log::Build => &self.build_log,
            Log::Run => &self.run_log,
            Log::Tools => &self.tools_log,
        };
        if lines.is_empty() {
            let (glyph, title, detail) = match log {
                Log::Build => (icons::CONSTRUCTION, "Nothing built yet", "Build the solution with Ctrl+Shift+B."),
                Log::Run => (icons::PLAY_CIRCLE, "Nothing is running", "Start the startup project with F5."),
                Log::Tools => (icons::BUILD, "No tool output", "Restores, installations and project creation are logged here."),
            };
            empty_state(ui, &th, glyph, title, detail);
            return;
        }
        // Ctrl + mouse wheel: larger or smaller text, as in Rider's consoles.
        let step = widgets::ctrl_wheel_step(ui);
        let mut size = self.log_font_size;
        if step != 0 && ui.rect_contains_pointer(ui.max_rect()) {
            size = (size.round() + step as f32).clamp(8.0, 32.0);
        }
        let font = widgets::mono(size);
        let row = (size * 1.5).round();
        let mut open = None;
        let mut follow: Option<crate::core::logcolor::Link> = None;
        let mut copy_all = false;
        let mut copy_selection = false;
        let mut select_all = false;
        let mut clear = false;
        // The text selected with the mouse (line, char → line, char), as in a terminal.
        let mut selection = self.log_selection.filter(|s| s.log == log && s.anchor.0 < lines.len() && s.head.0 < lines.len());
        let selected = |s: &Option<LogSelection>| s.is_some_and(|s| s.anchor != s.head);
        // The program's output is coloured (levels, exceptions, links…) in the Run window.
        let colored = log == Log::Run;
        ui.spacing_mut().item_spacing.y = 0.0;
        let area = egui::ScrollArea::both().id_salt(("log", log as u8)).auto_shrink([false, false]).stick_to_bottom(true).show_rows(ui, row, lines.len(), |ui, range| {
            for (offset, (text, kind)) in lines[range.clone()].iter().enumerate() {
                let i = range.start + offset;
                let color = match kind {
                    OutputKind::Command => c.primary,
                    OutputKind::Error => c.error,
                    OutputKind::Warning => c.warning,
                    OutputKind::Success => c.success,
                    OutputKind::Info => c.on_surface_variant,
                    OutputKind::Standard => c.on_surface,
                };
                let (shown, spans) = if colored && matches!(kind, OutputKind::Standard | OutputKind::Error) { crate::core::logcolor::highlight(text) } else { (crate::core::logcolor::strip(text), Vec::new()) };
                let galley = ui.painter().layout_job(log_job(&th, &shown, &spans, font.clone(), color));
                let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 28.0, row), Sense::click_and_drag());
                let at = pos2(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0);
                let char_at = |p: egui::Pos2| galley.cursor_from_pos(p - at).index.0;
                // Selecting: a drag from this line (Shift extends), a double click takes the line.
                if response.drag_started() {
                    // Where the button went down, not where the drag was recognised.
                    if let Some(p) = ui.input(|input| input.pointer.press_origin()).or(response.interact_pointer_pos()) {
                        let point = (i, char_at(p));
                        let shift = ui.input(|input| input.modifiers.shift);
                        selection = Some(match selection {
                            Some(s) if shift => LogSelection { head: point, dragging: true, ..s },
                            _ => LogSelection { log, anchor: point, head: point, dragging: true },
                        });
                    }
                }
                if let Some(s) = selection.as_mut().filter(|s| s.dragging) {
                    if let Some(p) = ui.input(|input| input.pointer.latest_pos()).filter(|p| p.y >= rect.top() && p.y < rect.bottom()) {
                        s.head = (i, char_at(p));
                    }
                }
                if response.double_clicked() {
                    selection = Some(LogSelection { log, anchor: (i, 0), head: (i, shown.chars().count()), dragging: false });
                } else if response.clicked() {
                    match selection.as_mut() {
                        Some(s) if ui.input(|input| input.modifiers.shift) => s.head = (i, response.interact_pointer_pos().map_or(0, char_at)),
                        _ => selection = None,
                    }
                }
                // The part of this line selected.
                if let Some(s) = selection.filter(|s| s.anchor != s.head) {
                    let (start, end) = if s.anchor <= s.head { (s.anchor, s.head) } else { (s.head, s.anchor) };
                    if (start.0..=end.0).contains(&i) {
                        let length = shown.chars().count();
                        let from = if i == start.0 { start.1.min(length) } else { 0 };
                        let to = if i == end.0 { end.1.min(length) } else { length };
                        let x0 = at.x + galley.pos_from_cursor(egui::text::CCursor::new(from)).min.x;
                        let x1 = at.x + galley.pos_from_cursor(egui::text::CCursor::new(to)).min.x + if i < end.0 { 6.0 } else { 0.0 };
                        ui.painter().rect_filled(egui::Rect::from_min_max(pos2(x0, rect.top()), pos2(x1, rect.bottom())), 0.0, Theme::alpha(c.primary, 0.32));
                    }
                }
                // The link under the pointer: a URL or a file location.
                let link = response.hover_pos().filter(|p| p.x >= at.x && p.x <= at.x + galley.size().x).and_then(|p| {
                    let index = galley.cursor_from_pos(p - at).index.0;
                    let byte = shown.char_indices().nth(index).map_or(shown.len(), |(b, _)| b);
                    spans.iter().find(|s| s.link.is_some() && s.range.contains(&byte)).and_then(|s| s.link.clone())
                });
                ui.painter().galley(at, galley, color);
                let response = if link.is_some() { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response };
                if response.clicked() && link.is_some() {
                    follow = link;
                }
                response.context_menu(|ui| {
                    if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy selection", "Ctrl+C", selected(&selection)) {
                        copy_selection = true;
                    }
                    if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy line", "", true) {
                        ui.ctx().copy_text(shown.clone());
                    }
                    if widgets::menu_item(ui, &th, icons::SELECT_ALL, "Select all", "Ctrl+A", true) {
                        select_all = true;
                    }
                    if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy all", "", true) {
                        copy_all = true;
                    }
                    if widgets::menu_item(ui, &th, icons::DELETE_SWEEP, "Clear", "", true) {
                        clear = true;
                    }
                });
                // Diagnostics in build output are clickable.
                if matches!(kind, OutputKind::Error | OutputKind::Warning) {
                    if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        if let Some(diagnostic) = crate::core::build::parse_msbuild_line(text) {
                            if let Some(file) = diagnostic.file {
                                open = Some((file, diagnostic.line.max(1), diagnostic.column.saturating_sub(1)));
                            }
                        }
                    }
                }
            }
        });
        // The keys, the pointer over the window: Ctrl+C copies the selection, Ctrl+A selects all;
        // the drag ends with the button.
        let hovered = ui.rect_contains_pointer(area.inner_rect);
        let (copy, all, released) = ui.input(|i| (i.events.iter().any(|e| matches!(e, egui::Event::Copy)), i.modifiers.command && i.key_pressed(egui::Key::A), i.pointer.any_released()));
        if hovered && copy && selected(&selection) {
            copy_selection = true;
        }
        if (hovered && all) || select_all {
            let last = lines.len().saturating_sub(1);
            selection = Some(LogSelection { log, anchor: (0, 0), head: (last, lines.last().map_or(0, |l| crate::core::logcolor::strip(&l.0).chars().count())), dragging: false });
        }
        if released {
            if let Some(s) = selection.as_mut() {
                s.dragging = false;
            }
        }
        if copy_selection {
            if let Some(s) = selection {
                let (start, end) = if s.anchor <= s.head { (s.anchor, s.head) } else { (s.head, s.anchor) };
                let mut text = String::new();
                for i in start.0..=end.0.min(lines.len().saturating_sub(1)) {
                    let line: Vec<char> = crate::core::logcolor::strip(&lines[i].0).chars().collect();
                    let from = if i == start.0 { start.1.min(line.len()) } else { 0 };
                    let to = if i == end.0 { end.1.min(line.len()) } else { line.len() };
                    text.extend(&line[from..to.max(from)]);
                    if i < end.0 {
                        text.push('\n');
                    }
                }
                self.ctx.copy_text(text);
            }
        }
        self.log_selection = selection;
        if (size - self.log_font_size).abs() > 0.01 {
            self.log_font_size = size;
            self.db.set_setting(keys::LOG_FONT_SIZE, &format!("{size:.1}"));
        }
        if copy_all {
            let text = self.log(log).iter().map(|l| crate::core::logcolor::strip(&l.0)).collect::<Vec<_>>().join("\n");
            self.ctx.copy_text(text);
        }
        match follow {
            Some(crate::core::logcolor::Link::Url(url)) => self.ctx.open_url(egui::OpenUrl::new_tab(url)),
            Some(crate::core::logcolor::Link::File { path, line, column }) => {
                // Relative to the solution's folder when not absolute.
                let path = std::path::PathBuf::from(&path);
                let path = if path.is_absolute() { path } else { self.solution.as_ref().map(|s| s.root.join(&path)).filter(|p| p.exists()).unwrap_or(path) };
                if path.exists() {
                    self.open_at(&path, line.max(1), column.saturating_sub(1), 0);
                } else {
                    self.toast(trf("{0} is not found.", &[&path.display().to_string()]), None);
                }
            }
            None => {}
        }
        if clear {
            self.log(log).clear();
            self.log_selection = None;
        }
        if let Some((path, line, column)) = open {
            self.open_at(&path, line, column, 0);
        }
    }

    pub(super) fn usages_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        if self.usages.1.is_empty() {
            empty_state(ui, &th, icons::MANAGE_SEARCH, "No usages to show", "Place the caret on a symbol and press Shift+F12.");
            return;
        }
        let root = self.solution.as_ref().map(|s| s.root.clone());
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            // Code Vision titles say what they list ("Shape — 2 inheritors").
            let header = if self.usages.0.contains(" — ") { self.usages.0.clone() } else { trf("{0} usage(s) of “{1}”", &[&self.usages.1.len().to_string(), &self.usages.0]) };
            widgets::text(ui, header, widgets::small(), c.on_surface_variant);
        });
        let mut open: Option<Usage> = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        let usages = &self.usages.1;
        egui::ScrollArea::vertical().id_salt("usages").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), usages.len(), |ui, range| {
            for (index, usage) in usages[range.clone()].iter().enumerate() {
                let (rect, response) = widgets::row(ui, &th, ("usage", range.start + index), 24.0, false);
                let location = format!("{}:{}", relative(root.as_deref(), &usage.path), usage.line);
                let width = widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.center().y), rect.width() * 0.4, &location, widgets::small(), c.primary);
                widgets::paint_text_clipped(ui, pos2(rect.left() + 26.0 + width, rect.center().y), rect.width() - width - 40.0, usage.text.trim(), widgets::mono(12.0), c.on_surface);
                if response.clicked() {
                    open = Some(usage.clone());
                }
                response.context_menu(|ui| {
                    if widgets::menu_item(ui, &th, icons::OPEN_IN_NEW, "Open", "", true) {
                        open = Some(usage.clone());
                    }
                    if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy location", "", true) {
                        ui.ctx().copy_text(format!("{}:{}", usage.path.display(), usage.line));
                    }
                    if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy line", "", true) {
                        ui.ctx().copy_text(usage.text.trim().to_string());
                    }
                });
            }
        });
        if let Some(usage) = open {
            self.open_at(&usage.path, usage.line, usage.column, usage.length);
        }
    }
}

/// A line of a console with its colours (`core::logcolor`): levels, exceptions, links…
fn log_job(th: &Theme, text: &str, spans: &[crate::core::logcolor::Span], font: egui::FontId, base: Color32) -> egui::text::LayoutJob {
    use crate::core::logcolor::{AnsiColor, Level, Style};
    use crate::core::syntax::Token;
    let c = th.c;
    let format = |color: Color32| egui::TextFormat { font_id: font.clone(), color, ..Default::default() };
    let mut job = egui::text::LayoutJob::default();
    let mut at = 0;
    for span in spans {
        if span.range.start > at {
            job.append(&text[at..span.range.start], 0.0, format(base));
        }
        let mut f = format(base);
        match span.style {
            Style::Level(level) => {
                f.color = match level {
                    Level::Trace | Level::Debug => c.outline,
                    Level::Info => c.success,
                    Level::Warning => c.warning,
                    Level::Error => c.error,
                    Level::Critical => c.on_error,
                };
                if level == Level::Critical {
                    f.background = c.error;
                }
            }
            Style::Timestamp => f.color = th.syntax(Token::Comment),
            Style::Category => f.color = th.syntax(Token::Type),
            Style::ExceptionType => f.color = c.error,
            Style::Method => f.color = th.syntax(Token::Function),
            Style::Dim => f.color = c.outline,
            Style::Url | Style::Location => {
                f.color = c.primary;
                f.underline = egui::Stroke::new(1.0, Theme::alpha(c.primary, 0.6));
            }
            Style::String => f.color = th.syntax(Token::String),
            Style::Property => f.color = th.syntax(Token::Property),
            Style::Number => f.color = th.syntax(Token::Number),
            Style::Keyword => f.color = th.syntax(Token::Keyword),
            Style::Constant => f.color = th.syntax(Token::Constant),
            Style::Ansi(AnsiColor::Index(index)) => {
                f.color = match index {
                    0 | 8 => c.outline,
                    1 | 9 => c.error,
                    2 | 10 => c.success,
                    3 | 11 => c.warning,
                    4 | 12 => th.syntax(Token::Number),
                    5 | 13 => th.syntax(Token::Keyword),
                    6 | 14 => th.syntax(Token::Type),
                    7 => c.on_surface_variant,
                    15 => c.on_surface,
                    _ => {
                        let (r, g, b) = crate::core::logcolor::xterm_rgb(index);
                        Color32::from_rgb(r, g, b)
                    }
                }
            }
            Style::Ansi(AnsiColor::Rgb(r, g, b)) => f.color = Color32::from_rgb(r, g, b),
        }
        job.append(&text[span.range.clone()], 0.0, f);
        at = span.range.end;
    }
    if at < text.len() {
        job.append(&text[at..], 0.0, format(base));
    }
    job
}

/// Text selected with the mouse in a console (Build, Run, Tools): (line, char) to (line, char).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogSelection {
    pub log: Log,
    pub anchor: (usize, usize),
    pub head: (usize, usize),
    pub dragging: bool,
}
