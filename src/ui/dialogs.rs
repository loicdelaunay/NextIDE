//! Modal dialogs: missing resources, new project, rename, settings, confirmations.

use super::app::App;
use super::explorer::{class_template, project_icon};
use super::app::UpdateState;
use super::icons;
use super::keymap::Command;
use super::theme::{self, Theme, ThemePreset};
use super::widgets::{self, Btn};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::paths::format_size;
use crate::core::runconfig::{self, RunConfig, RunConfigs};
use crate::core::sdk::{MissingResource, ResourceKind};
use crate::core::templates::{self, NewProject, TEMPLATES};
use egui::{Align, CornerRadius, Id, Key, Layout, Sense, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

pub enum InputKind {
    NewClass(PathBuf),
    NewFile(PathBuf),
    NewFolder(PathBuf),
    RenamePath(PathBuf),
    GoToLine,
}

pub enum ConfirmAction {
    CloseDoc(usize),
    DeletePath(PathBuf),
    /// Every result of the Search window replaced.
    ReplaceInFiles,
}

pub struct NewProjectState {
    pub category: &'static str,
    pub template: usize,
    pub name: String,
    pub location: String,
    pub framework: usize,
    pub add_to_solution: bool,
    pub focus: bool,
}

/// Pages of the settings dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Appearance,
    Editor,
    Terminal,
    Features,
    /// TODO patterns, analyzers, NextIDE's inspections, spell checking, code cleanup.
    Inspections,
    Keyboard,
    /// Installed plugins, external tools.
    Plugins,
    Sdk,
    Ai,
    Network,
    Updates,
    Workspace,
    /// The graphics card.
    Advanced,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 13] = [SettingsTab::Appearance, SettingsTab::Editor, SettingsTab::Terminal, SettingsTab::Features, SettingsTab::Inspections, SettingsTab::Keyboard, SettingsTab::Plugins, SettingsTab::Sdk, SettingsTab::Ai, SettingsTab::Network, SettingsTab::Updates, SettingsTab::Workspace, SettingsTab::Advanced];

    pub fn title(self) -> &'static str {
        match self {
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Editor => "Editor",
            SettingsTab::Terminal => "Terminal",
            SettingsTab::Features => "Features",
            SettingsTab::Inspections => "Inspections",
            SettingsTab::Keyboard => "Keymap",
            SettingsTab::Plugins => "Plugins",
            SettingsTab::Sdk => "SDKs & tools",
            SettingsTab::Ai => "AI",
            SettingsTab::Network => "Network",
            SettingsTab::Updates => "Updates",
            SettingsTab::Workspace => "Workspace",
            SettingsTab::Advanced => "Advanced",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            SettingsTab::Appearance => icons::PALETTE,
            SettingsTab::Editor => icons::CODE,
            SettingsTab::Terminal => icons::TERMINAL,
            SettingsTab::Features => icons::TUNE,
            SettingsTab::Inspections => icons::RULE,
            SettingsTab::Keyboard => icons::KEYBOARD,
            SettingsTab::Plugins => icons::EXTENSION,
            SettingsTab::Sdk => icons::DEPLOYED_CODE,
            SettingsTab::Ai => icons::AUTO_AWESOME,
            SettingsTab::Network => icons::PUBLIC,
            SettingsTab::Updates => icons::SYSTEM_UPDATE_ALT,
            SettingsTab::Workspace => icons::STORAGE,
            SettingsTab::Advanced => icons::SETTINGS_SUGGEST,
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|t| t.title().to_lowercase().starts_with(&id.to_lowercase())).unwrap_or(SettingsTab::Appearance)
    }
}

pub enum Dialog {
    Resources { items: Vec<(MissingResource, bool)>, dont_ask: bool },
    NewProject(NewProjectState),
    Input { title: String, hint: String, value: String, kind: InputKind, focus: bool },
    Confirm { title: String, message: String, confirm: String, action: ConfirmAction },
    Settings(SettingsTab),
    /// Shows the state of the self-update (available, downloading, ready to restart).
    Update,
    /// A solution is open and another one is being opened: here or in a new window?
    OpenWhere { path: PathBuf, remember: bool },
    /// The projects a .NET project references: (other project, referenced now, at the start).
    References { project: PathBuf, others: Vec<(PathBuf, bool, bool)> },
    /// Rider's Run/Debug Configurations.
    RunConfigs(RunConfigsState),
    /// What a refactoring is going to change, before it does (Rider's refactoring preview).
    RefactorPreview(Box<super::refactorpreview::RefactorPreview>),
    /// Open files another program changed: reload them or keep NextIDE's version.
    ExternalChanges { files: Vec<PathBuf>, remember: bool },
}

/// A runnable project, as the run configurations dialog offers it.
pub struct RunnableProject {
    pub name: String,
    pub path: PathBuf,
    pub kind: crate::core::project::ProjectKind,
    pub frameworks: Vec<String>,
    pub dotnet: bool,
}

/// The run configurations being edited.
pub struct RunConfigsState {
    pub configs: Vec<RunConfig>,
    /// Their environment variables as typed, "NAME=value" lines.
    pub environments: Vec<String>,
    /// The configuration shown on the right; it is the selected one once saved.
    pub current: usize,
    pub projects: Vec<RunnableProject>,
    /// The launch profiles of each project, read once.
    pub profiles: std::collections::HashMap<PathBuf, Vec<String>>,
}

impl Dialog {
    pub fn run_configs(configs: &RunConfigs, solution: &crate::core::project::Solution) -> Self {
        let projects: Vec<RunnableProject> = solution
            .projects
            .iter()
            .filter(|p| p.is_runnable())
            .map(|p| RunnableProject { name: p.name.clone(), path: p.path.clone(), kind: p.kind, frameworks: p.target_frameworks.clone(), dotnet: p.is_dotnet() })
            .collect();
        let profiles = projects.iter().filter(|p| p.dotnet).map(|p| (p.path.clone(), runconfig::launch_profiles(&p.path).into_iter().map(|l| l.name).collect())).collect();
        let current = configs.selected().and_then(|s| configs.configs.iter().position(|c| c.name == s.name)).unwrap_or(0);
        Self::RunConfigs(RunConfigsState {
            environments: configs.configs.iter().map(|c| runconfig::format_environment(&c.environment)).collect(),
            configs: configs.configs.clone(),
            current,
            projects,
            profiles,
        })
    }

    pub fn resources(missing: &[MissingResource]) -> Self {
        Self::Resources { items: missing.iter().cloned().map(|m| (m, true)).collect(), dont_ask: false }
    }

    pub fn confirm_close(index: usize, name: &str) -> Self {
        Self::Confirm {
            title: "Unsaved changes".into(),
            message: trf("{0} has unsaved changes. Close it and lose them?", &[name]),
            confirm: "Discard changes".into(),
            action: ConfirmAction::CloseDoc(index),
        }
    }

    pub fn confirm_delete(path: &Path) -> Self {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(tr("this item"));
        let what = tr(if path.is_dir() { "the folder and everything in it" } else { "the file" });
        Self::Confirm {
            title: trf("Delete {0}?", &[name]),
            message: trf("This permanently deletes {0} from disk.", &[what]),
            confirm: "Delete".into(),
            action: ConfirmAction::DeletePath(path.to_path_buf()),
        }
    }

    pub fn input(kind: InputKind) -> Self {
        let (title, hint, value) = match &kind {
            InputKind::NewClass(_) => ("New C# class", "Class name", String::new()),
            InputKind::NewFile(_) => ("New file", "File name, e.g. appsettings.json", String::new()),
            InputKind::NewFolder(_) => ("New folder", "Folder name", String::new()),
            InputKind::RenamePath(path) => ("Rename", "New name", path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string()),
            InputKind::GoToLine => ("Go to line", "Line number", String::new()),
        };
        Self::Input { title: title.into(), hint: hint.into(), value, kind, focus: true }
    }

    pub fn new_project(app: &App) -> Self {
        let location = app.solution.as_ref().map(|s| s.root.clone()).unwrap_or_else(|| app.paths.projects.clone());
        // Default to the newest framework an installed SDK can build.
        let newest = app.env.active().map(|i| i.sdks().iter().map(|s| s.major).max().unwrap_or(0)).unwrap_or(0);
        let framework = templates::FRAMEWORKS.iter().position(|f| f.trim_start_matches("net").split('.').next().and_then(|v| v.parse::<u32>().ok()).map(|major| major <= newest).unwrap_or(false)).unwrap_or(1);
        Self::NewProject(NewProjectState {
            category: "General",
            template: 0,
            name: String::new(),
            location: location.to_string_lossy().to_string(),
            framework,
            add_to_solution: app.solution.as_ref().map(|s| crate::core::project::is_solution_file(&s.path)).unwrap_or(false),
            focus: true,
        })
    }
}

fn resource_icon(kind: &ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Sdk => icons::DEPLOYED_CODE,
        ResourceKind::Runtime | ResourceKind::AspNetCoreRuntime => icons::MEMORY,
        ResourceKind::Workload => icons::EXTENSION,
        ResourceKind::LanguageServer => icons::AUTO_AWESOME,
        ResourceKind::Debugger => icons::BUG_REPORT,
        ResourceKind::Grpcurl => icons::API,
    }
}

pub(super) fn dialog_title(ui: &mut Ui, th: &Theme, glyph: &str, title: &str) {
    ui.horizontal(|ui| {
        widgets::icon(ui, glyph, 24.0, th.c.secondary);
        ui.add_space(4.0);
        widgets::text(ui, title, widgets::title_large(), th.c.on_surface);
    });
    ui.add_space(8.0);
}

impl App {
    pub(super) fn show_dialog(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let th = self.th.clone();
        let c = th.c;
        let mut keep = true;
        let mut apply_preview = false;

        let modal = egui::Modal::new(Id::unique("nextide-dialog")).frame(widgets::dialog_frame(&th)).backdrop_color(Theme::alpha(egui::Color32::BLACK, if th.dark { 0.6 } else { 0.4 })).show(ui.ctx(), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            match &mut dialog {
                Dialog::Resources { items, dont_ask } => {
                    ui.set_width(560.0);
                    dialog_title(ui, &th, icons::CLOUD_DOWNLOAD, "Resources needed");
                    let workspace = self.paths.root.display().to_string();
                    ui.add(egui::Label::new(egui::RichText::new(trf("This solution needs components that are not on this machine. NextIDE can download them into its workspace folder:\n{0}", &[&workspace])).font(widgets::body()).color(c.on_surface_variant)).wrap());
                    ui.add_space(4.0);
                    for (resource, checked) in items.iter_mut() {
                        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::click());
                        let painter = ui.painter();
                        painter.rect_filled(rect, CornerRadius::same(widgets::RADIUS_M), if *checked { c.surface_container_highest } else { c.surface_container });
                        if response.hovered() {
                            painter.rect_filled(rect, CornerRadius::same(widgets::RADIUS_M), th.hover());
                        }
                        let box_glyph = if *checked { icons::CHECK_BOX } else { icons::CHECK_BOX_OUTLINE_BLANK };
                        painter.text(pos2(rect.left() + 24.0, rect.center().y), egui::Align2::CENTER_CENTER, box_glyph, widgets::icon_font(22.0), if *checked { c.primary } else { c.outline });
                        painter.text(pos2(rect.left() + 58.0, rect.center().y), egui::Align2::CENTER_CENTER, resource_icon(&resource.kind), widgets::icon_font(22.0), c.secondary);
                        painter.text(pos2(rect.left() + 82.0, rect.top() + 19.0), egui::Align2::LEFT_CENTER, tr(&resource.title), widgets::title(), c.on_surface);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 82.0, rect.top() + 40.0), rect.width() - 94.0, tr(&resource.reason), widgets::small(), c.on_surface_variant);
                        if response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr(&resource.reason)).clicked() {
                            *checked = !*checked;
                        }
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        widgets::switch(ui, &th, dont_ask);
                        widgets::text(ui, "Don't ask again for these", widgets::body(), c.on_surface_variant);
                    });
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let chosen: Vec<MissingResource> = items.iter().filter(|(_, checked)| *checked).map(|(m, _)| m.clone()).collect();
                        ui.add_enabled_ui(!chosen.is_empty(), |ui| {
                            if widgets::button(ui, &th, Btn::Filled, Some(icons::DOWNLOAD), "Download into workspace").clicked() {
                                self.install_resources(&chosen);
                                keep = false;
                            }
                        });
                        if widgets::button(ui, &th, Btn::Text, None, "Not now").clicked() {
                            keep = false;
                        }
                        if !keep && *dont_ask {
                            let keys_text = items.iter().map(|(m, _)| m.key()).collect::<Vec<_>>().join("|");
                            self.db.set_setting(keys::DISMISSED_RESOURCES, &keys_text);
                        }
                    });
                }

                Dialog::NewProject(state) => {
                    ui.set_width(760.0);
                    dialog_title(ui, &th, icons::ROCKET_LAUNCH, "New project");
                    ui.horizontal(|ui| {
                        for category in templates::categories() {
                            if widgets::chip(ui, &th, None, category, state.category == category).clicked() {
                                state.category = category;
                                state.template = TEMPLATES.iter().position(|t| t.category == category).unwrap_or(0);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical().max_height(236.0).auto_shrink([false, true]).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (index, template) in TEMPLATES.iter().enumerate().filter(|(_, t)| t.category == state.category) {
                            let (rect, response) = widgets::row(ui, &th, ("template", template.id), 52.0, state.template == index);
                            let fg = if state.template == index { c.on_secondary_container } else { c.on_surface };
                            ui.painter().text(pos2(rect.left() + 30.0, rect.center().y), egui::Align2::CENTER_CENTER, project_icon(template.kind), widgets::icon_font(24.0), if state.template == index { fg } else { c.primary });
                            ui.painter().text(pos2(rect.left() + 58.0, rect.top() + 17.0), egui::Align2::LEFT_CENTER, tr(template.title), widgets::title(), fg);
                            ui.painter().text(pos2(rect.left() + 58.0, rect.top() + 36.0), egui::Align2::LEFT_CENTER, tr(template.description), widgets::small(), Theme::alpha(fg, 0.75));
                            if let Some(workload) = template.workload {
                                widgets::paint_badge(ui, pos2(rect.right() - 16.0, rect.center().y), &trf("needs {0} workload", &[workload]), c.tertiary_container, c.on_tertiary_container);
                            }
                            if response.clicked() {
                                state.template = index;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            widgets::text(ui, "Project name", widgets::label_small(), c.on_surface_variant);
                            let response = widgets::text_field(ui, &th, &mut state.name, "MyApp", None, 300.0, false);
                            if state.focus {
                                response.request_focus();
                                state.focus = false;
                            }
                        });
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            widgets::text(ui, "Target framework", widgets::label_small(), c.on_surface_variant);
                            let options: Vec<(&str, &str)> = templates::FRAMEWORKS.iter().map(|f| ("", *f)).collect();
                            if let Some(clicked) = widgets::segmented(ui, &th, &options, state.framework) {
                                state.framework = clicked;
                            }
                        });
                    });
                    let in_solution = self.solution.as_ref().filter(|s| crate::core::project::is_solution_file(&s.path)).cloned();
                    if let Some(solution) = &in_solution {
                        ui.horizontal(|ui| {
                            widgets::switch(ui, &th, &mut state.add_to_solution);
                            widgets::text(ui, trf("Add to solution '{0}'", &[&solution.name]), widgets::body(), c.on_surface);
                        });
                    }
                    if in_solution.is_none() || !state.add_to_solution {
                        widgets::text(ui, "Location", widgets::label_small(), c.on_surface_variant);
                        ui.horizontal(|ui| {
                            widgets::text_field(ui, &th, &mut state.location, "Folder", Some(icons::FOLDER), 560.0, false);
                            if widgets::button(ui, &th, Btn::Tonal, None, "Browse…").clicked() {
                                if let Some(folder) = rfd::FileDialog::new().set_directory(&state.location).pick_folder() {
                                    state.location = folder.to_string_lossy().to_string();
                                }
                            }
                        });
                    }

                    let template = TEMPLATES[state.template].clone();
                    let framework = templates::FRAMEWORKS[state.framework];
                    let name_error = (!state.name.is_empty()).then(|| templates::validate_name(&state.name)).flatten();
                    let major: u32 = framework.trim_start_matches("net").split('.').next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    let newest_sdk = self.env.active().map(|i| i.sdks().iter().map(|s| s.major).max().unwrap_or(0)).unwrap_or(0);
                    let warning = if let Some(error) = name_error {
                        Some(error.to_string())
                    } else if newest_sdk == 0 {
                        Some("No .NET SDK is installed yet — install one from the SDK panel first.".to_string())
                    } else if major > newest_sdk {
                        Some(trf("{0} needs the .NET {1} SDK (newest installed: {2}). Install it from the SDK panel.", &[framework, &major.to_string(), &newest_sdk.to_string()]))
                    } else {
                        None
                    };
                    if let Some(warning) = &warning {
                        ui.horizontal(|ui| {
                            widgets::icon(ui, icons::WARNING, 16.0, c.error);
                            widgets::text(ui, warning, widgets::small(), c.error);
                        });
                    }
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let ready = warning.is_none() && templates::validate_name(&state.name).is_none() && !state.location.trim().is_empty();
                        ui.add_enabled_ui(ready, |ui| {
                            if widgets::button(ui, &th, Btn::Filled, Some(icons::ADD), "Create").clicked() {
                                let add_to = in_solution.as_ref().filter(|_| state.add_to_solution).map(|s| s.path.clone());
                                self.create_project(NewProject {
                                    template,
                                    name: state.name.trim().to_string(),
                                    location: PathBuf::from(state.location.trim()),
                                    framework: framework.to_string(),
                                    create_solution: add_to.is_none(),
                                    add_to_solution: add_to,
                                });
                                keep = false;
                            }
                        });
                        if widgets::button(ui, &th, Btn::Text, None, "Cancel").clicked() {
                            keep = false;
                        }
                    });
                }

                Dialog::ExternalChanges { files, remember } => {
                    ui.set_width(540.0);
                    let title = if files.len() == 1 { trf("{0} changed on disk", &[&files[0].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]) } else { trf("{0} files changed on disk", &[&files.len().to_string()]) };
                    dialog_title(ui, &th, icons::SYNC, &title);
                    ui.add(egui::Label::new(egui::RichText::new(tr("Another program changed these files. Reload them in NextIDE, or keep NextIDE's version (saving it then writes it over the file).")).font(widgets::body()).color(c.on_surface_variant)).wrap());
                    let root = self.solution.as_ref().map(|s| s.root.clone());
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        for path in files.iter() {
                            let unsaved = self.doc_index(path).is_some_and(|i| self.docs[i].buffer.is_modified());
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                                super::fileicons::paint(ui.painter(), rect.center(), 15.0, path, false);
                                let shown = root.as_ref().and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path).display().to_string();
                                widgets::text(ui, shown, widgets::body(), c.on_surface);
                            });
                            if unsaved {
                                widgets::text(ui, "     Unsaved changes here: reloading replaces them (Ctrl+Z brings them back).", widgets::small(), c.warning);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        widgets::switch(ui, &th, remember);
                        ui.add(egui::Label::new(egui::RichText::new(tr("Remember my choice (Settings > Editor); a tab with unsaved changes is always asked about.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, &th, Btn::Filled, Some(icons::REFRESH), "Reload").clicked() {
                            let (files, remember) = (files.clone(), *remember);
                            self.answer_external_changes(&files, true, remember);
                            keep = false;
                        }
                        if widgets::button(ui, &th, Btn::Text, None, "Keep NextIDE's version").clicked() {
                            let (files, remember) = (files.clone(), *remember);
                            self.answer_external_changes(&files, false, remember);
                            keep = false;
                        }
                    });
                }

                Dialog::RefactorPreview(preview) => match self.refactor_preview_ui(ui, &th, preview) {
                    super::refactorpreview::Outcome::Keep => {}
                    super::refactorpreview::Outcome::Cancel => keep = false,
                    super::refactorpreview::Outcome::Apply => apply_preview = true,
                },

                Dialog::Input { title, hint, value, kind, focus } => {
                    ui.set_width(420.0);
                    dialog_title(ui, &th, icons::EDIT, title);
                    let response = widgets::text_field(ui, &th, value, hint, None, 0.0, false);
                    if *focus {
                        response.request_focus();
                        *focus = false;
                    }
                    let enter = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let valid = !value.trim().is_empty() && !value.contains(['/', '\\']);
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let clicked = ui.add_enabled_ui(valid, |ui| widgets::button(ui, &th, Btn::Filled, None, "OK").clicked()).inner;
                        if (clicked || enter) && valid {
                            self.apply_input(kind, value.trim());
                            keep = false;
                        }
                        if widgets::button(ui, &th, Btn::Text, None, "Cancel").clicked() {
                            keep = false;
                        }
                    });
                }

                Dialog::Confirm { title, message, confirm, action } => {
                    ui.set_width(400.0);
                    dialog_title(ui, &th, icons::WARNING, title);
                    ui.add(egui::Label::new(egui::RichText::new(tr(message)).font(widgets::body()).color(c.on_surface_variant)).wrap());
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, &th, Btn::Danger, None, confirm).clicked() {
                            match action {
                                ConfirmAction::CloseDoc(index) => self.close_doc(*index),
                                ConfirmAction::ReplaceInFiles => self.replace_all_in_solution(),
                                ConfirmAction::DeletePath(path) => {
                                    let result = if path.is_dir() { std::fs::remove_dir_all(&*path) } else { std::fs::remove_file(&*path) };
                                    match result {
                                        Ok(()) => {
                                            while let Some(index) = self.docs.iter().position(|d| d.path.starts_with(&*path)) {
                                                self.close_doc(index);
                                            }
                                            self.files_changed(std::slice::from_ref(path));
                                        }
                                        Err(error) => self.error(trf("Could not delete: {0}", &[&error.to_string()])),
                                    }
                                }
                            }
                            keep = false;
                        }
                        if widgets::button(ui, &th, Btn::Text, None, "Cancel").clicked() {
                            keep = false;
                        }
                    });
                }

                Dialog::References { project, others } => {
                    ui.set_width(520.0);
                    let name = project.file_stem().and_then(|n| n.to_str()).unwrap_or("project").to_string();
                    dialog_title(ui, &th, icons::HUB, &trf("References of {0}", &[&name]));
                    ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr("The projects of the solution it uses (ProjectReference). NuGet packages are managed in the Libs window.")).font(widgets::body()).color(c.on_surface_variant)).wrap());
                    ui.add_space(4.0);
                    if others.is_empty() {
                        widgets::text(ui, "No other .NET project in this solution.", widgets::small(), c.outline);
                    }
                    egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                        let root = self.solution.as_ref().map(|s| s.root.clone());
                        for (other, on, _) in others.iter_mut() {
                            ui.horizontal(|ui| {
                                widgets::switch(ui, &th, on);
                                ui.add_space(6.0);
                                let label = other.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                                ui.label(egui::RichText::new(&label).font(widgets::label()).color(c.on_surface));
                                let shown = root.as_ref().and_then(|r| other.strip_prefix(r).ok()).unwrap_or(other).display().to_string();
                                widgets::text(ui, shown, widgets::small(), c.outline);
                            });
                        }
                    });
                    ui.add_space(8.0);
                    let mut apply = false;
                    let mut edit = false;
                    let mut packages = false;
                    ui.horizontal(|ui| {
                        if widgets::button(ui, &th, Btn::Text, Some(icons::EDIT), &trf("Edit {0}", &[project.file_name().and_then(|n| n.to_str()).unwrap_or("project")])).clicked() {
                            edit = true;
                        }
                        if widgets::button(ui, &th, Btn::Text, Some(icons::PACKAGE_2), "Packages").clicked() {
                            packages = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let changed = others.iter().any(|(_, on, was)| on != was);
                            ui.add_enabled_ui(changed, |ui| {
                                if widgets::button(ui, &th, Btn::Filled, Some(icons::CHECK), "Apply").clicked() {
                                    apply = true;
                                }
                            });
                            if widgets::button(ui, &th, Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                                keep = false;
                            }
                        });
                    });
                    if edit {
                        keep = false;
                        let path = project.clone();
                        self.open_file(&path);
                    }
                    if packages {
                        keep = false;
                        let path = project.clone();
                        if let Some(solution) = &self.solution {
                            self.nuget.project = solution.projects.iter().position(|p| p.path == path).unwrap_or(0);
                        }
                        self.show_tool(super::app::Tool::NuGet);
                    }
                    if apply {
                        keep = false;
                        let add: Vec<PathBuf> = others.iter().filter(|(_, on, was)| *on && !*was).map(|(p, ..)| p.clone()).collect();
                        let remove: Vec<PathBuf> = others.iter().filter(|(_, on, was)| !*on && *was).map(|(p, ..)| p.clone()).collect();
                        let project = project.clone();
                        self.run_tool(&trf("References of {0}", &[&name]), true, move |env, sink| {
                            let sink: std::sync::Arc<dyn Fn(&str, bool) + Send + Sync> = std::sync::Arc::from(sink);
                            crate::core::nuget::set_references(env, &project, &add, &remove, &crate::core::process::CancelToken::new(), move |line: &str, error: bool| sink(line, error))
                        });
                    }
                }

                Dialog::RunConfigs(state) => {
                    keep = self.run_configs_dialog(ui, &th, state);
                }

                Dialog::OpenWhere { path, remember } => {
                    ui.set_width(460.0);
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(tr("the solution")).to_string();
                    dialog_title(ui, &th, icons::FOLDER_OPEN, &trf("Open {0}", &[&name]));
                    let current = self.solution.as_ref().map(|s| s.name.clone()).unwrap_or_default();
                    ui.add(egui::Label::new(egui::RichText::new(trf("{0} is open. Open {1} in this window (closing {0}) or in a new window?", &[&current, &name])).font(widgets::body()).color(c.on_surface_variant)).wrap());
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        widgets::switch(ui, &th, remember);
                        ui.add_space(4.0);
                        widgets::text(ui, "Remember my choice (Settings › Workspace)", widgets::body(), c.on_surface);
                    });
                    ui.add_space(8.0);
                    let mut choice: Option<&str> = None;
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, &th, Btn::Filled, Some(icons::OPEN_IN_NEW), "New window").clicked() {
                            choice = Some("new");
                        }
                        if widgets::button(ui, &th, Btn::Tonal, None, "This window").clicked() {
                            choice = Some("this");
                        }
                        if widgets::button(ui, &th, Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            keep = false;
                        }
                    });
                    if let Some(choice) = choice {
                        if *remember {
                            self.db.set_setting(keys::OPEN_SOLUTION_IN, choice);
                        }
                        let path = path.clone();
                        keep = false;
                        if choice == "new" {
                            self.open_in_new_window(&path);
                        } else {
                            self.pending_open = Some(path);
                        }
                    }
                }

                Dialog::Settings(tab) => {
                    let screen = ui.ctx().content_rect();
                    let width = (screen.width() - 80.0).clamp(560.0, 980.0);
                    let height = (screen.height() - 240.0).clamp(260.0, 620.0);
                    ui.set_width(width);
                    dialog_title(ui, &th, icons::SETTINGS, "Settings");
                    ui.horizontal_top(|ui| {
                        // Navigation between pages.
                        ui.vertical(|ui| {
                            ui.set_width(200.0);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for page in SettingsTab::ALL {
                                let selected = *tab == page;
                                let (rect, response) = widgets::row(ui, &th, ("settings-page", page.title()), 40.0, selected);
                                let fg = if selected { c.on_secondary_container } else { c.on_surface_variant };
                                ui.painter().text(pos2(rect.left() + 26.0, rect.center().y), egui::Align2::CENTER_CENTER, page.icon(), widgets::icon_font(20.0), fg);
                                ui.painter().text(pos2(rect.left() + 48.0, rect.center().y), egui::Align2::LEFT_CENTER, crate::core::i18n::tr(page.title()), widgets::label(), if selected { fg } else { c.on_surface });
                                if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    *tab = page;
                                    self.settings_tab = page;
                                }
                            }
                        });
                        ui.add_space(8.0);
                        let (line, _) = ui.allocate_exact_size(vec2(1.0, height), Sense::hover());
                        ui.painter().rect_filled(line, 0.0, c.outline_variant);
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            widgets::text(ui, tab.title(), widgets::title_large(), c.on_surface);
                            ui.add_space(6.0);
                            egui::ScrollArea::vertical().id_salt(("settings", tab.title())).min_scrolled_height(height - 40.0).max_height(height - 40.0).auto_shrink([false, false]).show(ui, |ui| {
                                ui.set_width(ui.available_width() - 14.0);
                                match *tab {
                                    SettingsTab::Sdk => self.sdk_settings(ui),
                                    SettingsTab::Ai => self.ai_settings_page(ui, &th),
                                    SettingsTab::Network => self.network_settings_page(ui, &th),
                                    SettingsTab::Terminal => self.terminal_settings_page(ui, &th),
                                    SettingsTab::Inspections => self.inspections_settings_page(ui, &th),
                                    SettingsTab::Keyboard => self.keymap_settings_page(ui, &th),
                                    SettingsTab::Plugins => self.plugins_settings_page(ui, &th),
                                    page => self.settings_content(ui, &th, page),
                                }
                                ui.add_space(12.0);
                            });
                        });
                    });
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, &th, Btn::Filled, None, "Done").clicked() {
                            keep = false;
                        }
                    });
                }

                Dialog::Update => {
                    ui.set_width(520.0);
                    let state = self.update.clone();
                    match state {
                        UpdateState::Available(release) => {
                            dialog_title(ui, &th, icons::SYSTEM_UPDATE_ALT, &trf("NextIDE {0} is available", &[&release.version]));
                            widgets::text(ui, trf("You are using version {0}.", &[crate::core::update::CURRENT_VERSION]), widgets::body(), c.on_surface_variant);
                            if !release.notes.trim().is_empty() {
                                widgets::card(ui, c.surface_container, |ui| {
                                    ui.set_width(ui.available_width());
                                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                                        ui.add(egui::Label::new(egui::RichText::new(release.notes.trim()).font(widgets::small()).color(c.on_surface)).wrap());
                                    });
                                });
                            }
                            widgets::text(ui, "The update replaces the executable only. Your workspace folder and settings are kept.", widgets::small(), c.outline);
                            ui.add_space(8.0);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::button(ui, &th, Btn::Filled, Some(icons::DOWNLOAD), "Update now").clicked() {
                                    self.install_update(release.clone());
                                }
                                if widgets::button(ui, &th, Btn::Text, None, "Later").clicked() {
                                    keep = false;
                                }
                                if widgets::button(ui, &th, Btn::Text, None, "Skip this version").clicked() {
                                    self.db.set_setting(keys::UPDATE_SKIPPED, &release.version);
                                    keep = false;
                                }
                            });
                        }
                        UpdateState::Downloading(release, fraction) => {
                            dialog_title(ui, &th, icons::SYSTEM_UPDATE_ALT, &trf("Downloading NextIDE {0}", &[&release.version]));
                            widgets::progress(ui, &th, if fraction > 0.0 { Some(fraction) } else { None }, 0.0);
                            widgets::text(ui, trf("{0}% of {1}", &[&format!("{:.0}", fraction * 100.0), &format_size(release.asset_size)]), widgets::small(), c.on_surface_variant);
                            ui.add_space(8.0);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::button(ui, &th, Btn::Text, None, "Hide").clicked() {
                                    keep = false;
                                }
                            });
                        }
                        UpdateState::Ready(release) => {
                            dialog_title(ui, &th, icons::CHECK_CIRCLE, &trf("NextIDE {0} is installed", &[&release.version]));
                            widgets::text(ui, "Restart to start using the new version. Unsaved files are saved first.", widgets::body(), c.on_surface_variant);
                            ui.add_space(8.0);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::button(ui, &th, Btn::Filled, Some(icons::RESTART_ALT), "Restart now").clicked() {
                                    self.restart_into_update();
                                    keep = false;
                                }
                                if widgets::button(ui, &th, Btn::Text, None, "Later").clicked() {
                                    keep = false;
                                }
                            });
                        }
                        UpdateState::Idle | UpdateState::Checking => keep = false,
                    }
                }
            }
        });

        if modal.should_close() {
            keep = false;
        }
        if apply_preview {
            if let Dialog::RefactorPreview(preview) = dialog {
                let preview = *preview;
                self.apply_refactor_plan(preview.plan, preview.rename, preview.then);
            }
            return;
        }
        if keep && self.dialog.is_none() {
            self.dialog = Some(dialog);
        }
    }

    fn settings_content(&mut self, ui: &mut Ui, th: &Theme, page: SettingsTab) {
        let c = th.c;
        let setting_row = |ui: &mut Ui, title: &str, detail: &str, add: &mut dyn FnMut(&mut Ui)| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(270.0);
                    widgets::text(ui, title, widgets::label(), c.on_surface);
                    if !detail.is_empty() {
                        ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr(detail)).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| add(ui));
            });
            ui.add_space(4.0);
        };

        if page == SettingsTab::Appearance {
            let mut preset = th.preset;
            setting_row(ui, "Colour theme", "Material You follows the accent colour; the others use the palettes of those editors.", &mut |ui| {
                for candidate in ThemePreset::ALL.iter().rev() {
                    if widgets::chip(ui, th, None, candidate.title(), preset == *candidate).clicked() {
                        preset = *candidate;
                    }
        }
                // The themes of plugins (Settings > Plugins).
                for (index, (_, theme)) in crate::core::plugins::themes(&crate::core::plugins::registry()).iter().enumerate().rev() {
                    let candidate = ThemePreset::Plugin(index as u8);
                    if widgets::chip(ui, th, Some(icons::EXTENSION), &theme.name, preset == candidate).clicked() {
                        preset = candidate;
                    }
                }
        });
        let mut dark = th.dark;
        setting_row(ui, "Mode", "", &mut |ui| {
            if let Some(clicked) = widgets::segmented(ui, th, &[(icons::LIGHT_MODE, "Light"), (icons::DARK_MODE, "Dark")], usize::from(dark)) {
                dark = clicked == 1;
            }
        });
        let mut seed = th.seed;
        ui.add_enabled_ui(preset == ThemePreset::Material, |ui| setting_row(ui, "Accent colour", "Material You derives every colour of the interface from this seed.", &mut |ui| {
            for (name, hex) in theme::SEED_PRESETS.iter().rev() {
                let color = theme::parse_hex(hex).unwrap_or(seed);
                let (rect, response) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
                ui.painter().circle_filled(rect.center(), 11.0, color);
                if color == seed {
                    ui.painter().circle_stroke(rect.center(), 13.0, egui::Stroke::new(2.0, c.on_surface));
                }
                if response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr(name)).clicked() {
                    seed = color;
                }
            }
        }));
        if dark != th.dark || seed != th.seed || preset != th.preset {
            self.set_theme(preset, seed, dark);
        }
        self.language_setting(ui, th, &setting_row);

        // Fonts: bundled ones, or any regular font installed on the machine.
        self.scan_fonts();
        let fonts = self.system_fonts.clone().unwrap_or_default();
        for (key, title, detail, builtin, monospace_only) in [
            (keys::UI_FONT, "Interface font", "Menus, panels and dialogs.", "Roboto (built-in)", false),
            (keys::EDITOR_FONT, "Editor font", "Monospaced fonts are listed first.", "JetBrains Mono (built-in)", true),
        ] {
            let current = self.db.setting(key).filter(|p| !p.is_empty());
            let current_name = current
                .as_ref()
                .map(|path| fonts.iter().find(|f| f.path.to_string_lossy() == path.as_str()).map(|f| f.family.clone()).unwrap_or_else(|| std::path::Path::new(path).file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string()))
                .unwrap_or_else(|| tr(builtin).to_string());
            let mut chosen: Option<Option<std::path::PathBuf>> = None;
            setting_row(ui, title, detail, &mut |ui| {
                egui::ComboBox::from_id_salt(("font", key)).width(240.0).selected_text(egui::RichText::new(&current_name).font(widgets::body())).height(420.0).show_ui(ui, |ui| {
                    if ui.selectable_label(current.is_none(), tr(builtin)).clicked() {
                        chosen = Some(None);
                    }
                    if self.fonts_scanning {
                        ui.label(egui::RichText::new(tr("Looking for installed fonts…")).font(widgets::small()).color(c.outline));
                    }
                    let mut list: Vec<&crate::core::fonts::SystemFont> = fonts.iter().collect();
                    if monospace_only {
                        list.sort_by_key(|f| (!f.monospace, f.family.to_lowercase()));
                    }
                    for font in list {
                        let label = if monospace_only && font.monospace { trf("{0}  ·  monospace", &[&font.family]) } else { font.family.clone() };
                        let selected = current.as_deref() == Some(font.path.to_string_lossy().as_ref());
                        if ui.selectable_label(selected, label).clicked() {
                            chosen = Some(Some(font.path.clone()));
                        }
                    }
                });
            });
            if let Some(choice) = chosen {
                self.set_font(key, choice.as_deref());
            }
        }

        // Text rendering: hinting, glyphs on whole pixels, contrast.
        {
            use crate::core::textrender::{Mode, SystemSmoothing};
            let mut settings = self.text_rendering_settings();
            let before = settings;
            let system = crate::core::textrender::system_smoothing();
            let system_name = match system {
                Some(SystemSmoothing::ClearType { contrast }) => trf("Windows: ClearType, contrast {0}", &[&contrast.to_string()]),
                Some(SystemSmoothing::Standard) => tr("Windows: standard smoothing").to_string(),
                Some(SystemSmoothing::Off) => tr("Windows: smoothing off").to_string(),
                None => tr("ClearType-like on this system").to_string(),
            };
            let detail = if settings.mode == Mode::System { format!("{} ({system_name}).", tr(settings.mode.description()).trim_end_matches('.')) } else { settings.mode.description().to_string() };
            setting_row(ui, "Text rendering", &detail, &mut |ui| {
                egui::ComboBox::from_id_salt("text-rendering").width(240.0).selected_text(egui::RichText::new(tr(settings.mode.title())).font(widgets::body())).show_ui(ui, |ui| {
                    for mode in Mode::ALL {
                        if ui.selectable_label(settings.mode == mode, tr(mode.title())).on_hover_text(tr(mode.description())).clicked() {
                            settings.mode = mode;
                        }
                    }
                });
            });
            let resolved = settings.resolve();
            setting_row(ui, "Text contrast", "Higher draws thicker, darker strokes; Auto takes the value of the mode (or of Windows).", &mut |ui| {
                let mut auto = settings.contrast.is_none();
                if widgets::chip(ui, th, None, "Auto", auto).clicked() {
                    auto = !auto;
                    settings.contrast = if auto { None } else { Some(resolved.contrast) };
                }
                let mut value = resolved.contrast as f32;
                let slider = ui.add_enabled(!auto, egui::Slider::new(&mut value, 0.0..=100.0).step_by(5.0).show_value(true));
                if slider.changed() {
                    settings.contrast = Some(value as u8);
                }
            });
            // Preview with the editor font, at the editor size.
            egui::Frame::NONE.fill(c.surface_container_lowest).corner_radius(CornerRadius::same(10)).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (text, font) in [
                    ("fn main() { let total: u32 = items.iter().sum(); } // 0O 1lI |", widgets::mono(th.editor_font_size)),
                    ("The quick brown fox jumps over the lazy dog — 0123456789", widgets::body()),
                ] {
                    widgets::text(ui, text, font, c.on_surface);
                }
            });
            ui.add_space(6.0);
            if settings != before {
                self.set_text_rendering(settings);
            }
        }

        let mut scale = self.db.setting_f32(keys::UI_SCALE, 1.0);
        setting_row(ui, "Interface scale", "", &mut |ui| {
            let options = [("", "90%"), ("", "100%"), ("", "110%"), ("", "125%"), ("", "150%")];
            let values = [0.9, 1.0, 1.1, 1.25, 1.5];
            let selected = values.iter().position(|v| (v - scale).abs() < 0.01).unwrap_or(1);
            if let Some(clicked) = widgets::segmented(ui, th, &options, selected) {
                scale = values[clicked];
            }
        });
        if (scale - self.db.setting_f32(keys::UI_SCALE, 1.0)).abs() > 0.001 {
            self.db.set_setting(keys::UI_SCALE, &scale.to_string());
            self.ctx.set_zoom_factor(scale);
        }

        // Density, as JetBrains' compact mode: the height of rows, tabs, menus and lines of code.
        let density = widgets::DENSITY.load(std::sync::atomic::Ordering::Relaxed);
        let mut chosen = density;
        // In the order shown; the saved values are older than "Super compact".
        const DENSITIES: [u8; 4] = [widgets::SUPER_COMPACT, 0, 1, 2];
        setting_row(ui, "Density", "Compact fits more rows, tabs and lines of code on the screen; large gives them more room. Super compact also makes the icons smaller and the side bars narrow (icons without labels). The text keeps its size.", &mut |ui| {
            let selected = DENSITIES.iter().position(|d| *d == density).unwrap_or(2);
            if let Some(clicked) = widgets::segmented(ui, th, &[("", "Super compact"), ("", "Compact"), ("", "Normal"), ("", "Large")], selected) {
                chosen = DENSITIES[clicked];
            }
        });
        if chosen != density {
            widgets::DENSITY.store(chosen, std::sync::atomic::Ordering::Relaxed);
            self.db.set_setting(keys::UI_DENSITY, &chosen.to_string());
        }

        ui.add_space(4.0);
        }
        if page == SettingsTab::Editor {
            // Saving and the files changed by other programs.
            {
                use super::filewatch::{AutoSave, External};
                let mode = self.auto_save();
                let mut picked = None;
                setting_row(ui, "Save automatically", "After some seconds without typing, or when NextIDE loses the focus (another application, the desktop). Generated pages and previews are not saved.", &mut |ui| {
                    let labels: Vec<(&str, &str)> = AutoSave::ALL.iter().map(|m| ("", m.title())).collect();
                    picked = widgets::segmented(ui, th, &labels, AutoSave::ALL.iter().position(|m| *m == mode).unwrap_or(0));
                });
                if let Some(index) = picked {
                    self.db.set_setting(keys::AUTO_SAVE, AutoSave::ALL[index].id());
                }
                if mode == AutoSave::Delay {
                    let mut delay = self.auto_save_delay();
                    setting_row(ui, "Delay before saving", "Seconds without typing.", &mut |ui| {
                        ui.add(egui::DragValue::new(&mut delay).range(0.5..=600.0).speed(0.5).suffix(" s"));
                    });
                    if (delay - self.auto_save_delay()).abs() > f64::EPSILON {
                        self.db.set_setting(keys::AUTO_SAVE_DELAY, &delay.to_string());
                    }
                }
                let external = self.external_changes();
                let mut picked = None;
                setting_row(ui, "Files changed by another program", "An open file changed on disk (Git, a generator, another editor): ask, reload it, or keep NextIDE's version. A tab with unsaved changes is always asked about; a reload is undone with Ctrl+Z.", &mut |ui| {
                    let labels: Vec<(&str, &str)> = External::ALL.iter().map(|m| ("", m.title())).collect();
                    picked = widgets::segmented(ui, th, &labels, External::ALL.iter().position(|m| *m == external).unwrap_or(0));
                });
                if let Some(index) = picked {
                    self.db.set_setting(keys::EXTERNAL_CHANGES, External::ALL[index].id());
                }
                ui.add_space(6.0);
            }
            let mut size = self.th.editor_font_size;
            setting_row(ui, "Font size", "JetBrains Mono", &mut |ui| {
                if widgets::icon_button(ui, th, icons::ADD, "Larger").clicked() {
                    size = (size + 0.5).min(40.0);
        }
            widgets::text(ui, format!("{size:.1}"), widgets::mono(13.0), c.on_surface);
            if widgets::icon_button(ui, th, icons::REMOVE, "Smaller").clicked() {
                size = (size - 0.5).max(8.0);
            }
        });
        if size != self.th.editor_font_size {
            self.th.editor_font_size = size;
            self.db.set_setting(keys::EDITOR_FONT_SIZE, &size.to_string());
        }
        let mut format_on_save = self.db.setting_bool(keys::EDITOR_FORMAT_ON_SAVE, false);
        setting_row(ui, "Format on save", "Reformat C# files with the language server before saving.", &mut |ui| {
            widgets::switch(ui, th, &mut format_on_save);
        });
        self.db.set_setting_bool(keys::EDITOR_FORMAT_ON_SAVE, format_on_save);

        let mut vision = self.code_vision_enabled();
        let before = vision;
        setting_row(ui, "Code Vision", "Shows above each type and member its usages, implementations, overrides, inheritors and extension methods, as in Rider. Click one to go there.", &mut |ui| {
            widgets::switch(ui, th, &mut vision);
        });
        if vision != before {
            self.db.set_setting_bool(keys::EDITOR_CODE_VISION, vision);
            super::editor::CODE_VISION.store(vision, std::sync::atomic::Ordering::Relaxed);
        }
        // How Markdown files open, as JetBrains IDEs' "Default layout".
        let layout = super::markdown_view::DEFAULT_LAYOUT.load(std::sync::atomic::Ordering::Relaxed) as usize;
        let mut chosen = None;
        setting_row(ui, "Markdown files", "How a Markdown file opens: the editor, the editor and its preview side by side, or the preview. The buttons at the top right of the file switch it.", &mut |ui| {
            chosen = widgets::segmented(ui, th, &[("", "Editor"), ("", "Both"), ("", "Preview")], layout.min(2));
        });
        if let Some(value) = chosen.filter(|v| *v != layout) {
            super::markdown_view::DEFAULT_LAYOUT.store(value as u8, std::sync::atomic::Ordering::Relaxed);
            self.db.set_setting(keys::EDITOR_MARKDOWN_LAYOUT, &value.to_string());
        }
        let mut minimap = super::editor::MINIMAP.load(std::sync::atomic::Ordering::Relaxed);
        let before = minimap;
        setting_row(ui, "Minimap", "The whole file in small over the right edge of the code, the part on screen framed and the problems marked; click or drag it to move.", &mut |ui| {
            widgets::switch(ui, th, &mut minimap);
        });
        if minimap != before {
            self.db.set_setting_bool(keys::EDITOR_MINIMAP, minimap);
            super::editor::MINIMAP.store(minimap, std::sync::atomic::Ordering::Relaxed);
        }
        if minimap {
            let saved = super::editor::MINIMAP_OPACITY.load(std::sync::atomic::Ordering::Relaxed);
            let mut opacity = saved as f32;
            setting_row(ui, "Minimap opacity", "Lower it to see the code behind the minimap.", &mut |ui| {
                ui.add(egui::Slider::new(&mut opacity, 10.0..=100.0).step_by(5.0).suffix(" %"));
            });
            let value = opacity.round().clamp(10.0, 100.0) as u8;
            if value != saved {
                self.db.set_setting(keys::EDITOR_MINIMAP_OPACITY, &value.to_string());
                super::editor::MINIMAP_OPACITY.store(value, std::sync::atomic::Ordering::Relaxed);
            }
        }

        super::editor_folding::settings_rows(ui, th, &self.db, &mut |ui, title, detail, add| setting_row(ui, title, detail, add));

        let mut usages = super::usage_highlight::HIGHLIGHT_USAGES.load(std::sync::atomic::Ordering::Relaxed);
        let before = usages;
        setting_row(ui, "Highlight usages", "When the caret rests on a name, every place of the file that uses it gets a light background (writes in red), as in Rider; marked in the minimap too.", &mut |ui| {
            widgets::switch(ui, th, &mut usages);
        });
        if usages != before {
            self.db.set_setting_bool(keys::EDITOR_HIGHLIGHT_USAGES, usages);
            super::usage_highlight::HIGHLIGHT_USAGES.store(usages, std::sync::atomic::Ordering::Relaxed);
        }
        let mut semantic = super::semantic_tokens::SEMANTIC_COLORING.load(std::sync::atomic::Ordering::Relaxed);
        let before = semantic;
        setting_row(ui, "Semantic colouring", "The language server tells classes, structs, interfaces, enums, fields, properties, events, methods and extension methods, parameters and locals apart, as in Rider; static members in italics.", &mut |ui| {
            widgets::switch(ui, th, &mut semantic);
        });
        if semantic != before {
            self.db.set_setting_bool(keys::EDITOR_SEMANTIC_COLORS, semantic);
            super::semantic_tokens::SEMANTIC_COLORING.store(semantic, std::sync::atomic::Ordering::Relaxed);
        }

        // Documentation on hover, as in Rider: on/off and how long the pointer must rest.
        let saved = self.db.setting(keys::EDITOR_HOVER_DELAY).and_then(|v| v.parse::<u32>().ok()).unwrap_or(600);
        let mut enabled = saved > 0;
        let mut delay = if saved > 0 { saved } else { self.db.setting(keys::EDITOR_HOVER_DELAY_LAST).and_then(|v| v.parse::<u32>().ok()).unwrap_or(600) } as f32;
        let quick = self.keymap.label(Command::QuickDocumentation);
        setting_row(ui, "Documentation on hover", &trf("Shows the documentation card when the pointer rests on a word. Always available with {0}.", &[&quick]), &mut |ui| {
            widgets::switch(ui, th, &mut enabled);
        });
        if enabled {
            setting_row(ui, "Hover delay", "How long the pointer must rest still on a word, in milliseconds.", &mut |ui| {
                ui.add(egui::Slider::new(&mut delay, 200.0..=2000.0).step_by(50.0).suffix(" ms"));
            });
        }
        let value = if enabled { delay.round() as u32 } else { 0 };
        if value != saved {
            self.db.set_setting(keys::EDITOR_HOVER_DELAY, &value.to_string());
            if value > 0 {
                self.db.set_setting(keys::EDITOR_HOVER_DELAY_LAST, &value.to_string());
            }
            super::editor::HOVER_DELAY_MS.store(value, std::sync::atomic::Ordering::Relaxed);
        }

        ui.add_space(4.0);
        }
        if page == SettingsTab::Features {
            use crate::core::completion::Options;
            use std::sync::atomic::Ordering;
            widgets::text(ui, "Refactoring", egui::FontId::new(14.0, super::theme::medium()), c.primary);
            use super::refactorpreview::PreviewMode;
            let mode = self.preview_mode();
            let mut picked = None;
            setting_row(ui, "Preview refactorings", "As in Rider: every change file by file and line by line, to untick, and for a rename the old name the language server leaves (comments, strings, other files) to tick. When needed: only when there is such a choice to make; Always: also before refactorings that change several files. Checked once applied either way.", &mut |ui| {
                let labels: Vec<(&str, &str)> = PreviewMode::ALL.iter().map(|m| ("", m.title())).collect();
                picked = widgets::segmented(ui, th, &labels, PreviewMode::ALL.iter().position(|m| *m == mode).unwrap_or(0));
            });
            if let Some(index) = picked {
                self.set_preview_mode(PreviewMode::ALL[index]);
            }
            ui.add_space(8.0);
            widgets::text(ui, "Completion", egui::FontId::new(14.0, super::theme::medium()), c.primary);
            ui.add(egui::Label::new(egui::RichText::new(tr("What NextIDE adds after the item you accept with Enter or Tab, as in Rider. Nothing is added in the middle of a line.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            ui.add_space(8.0);
            let before = Options::from_bits(super::editor::COMPLETION_SUFFIX.load(Ordering::Relaxed));
            let mut options = before;
            setting_row(ui, "Space after keywords", "public → \"public \", return → \"return \", def → \"def \": keywords that are always followed by something.", &mut |ui| {
                widgets::switch(ui, th, &mut options.space_after_keywords);
            });
            setting_row(ui, "Parentheses after methods", "Greet → \"Greet(|)\" with the caret inside when it takes arguments, after them when it takes none; also new Type().", &mut |ui| {
                widgets::switch(ui, th, &mut options.method_parentheses);
            });
            setting_row(ui, "Parentheses after statements", "if → \"if (|)\", and while, for, foreach, switch, catch, using, lock; nameof → \"nameof(|)\" (C#, JavaScript, TypeScript, C/C++).", &mut |ui| {
                widgets::switch(ui, th, &mut options.statement_parentheses);
            });
            setting_row(ui, "New line after block keywords", "Python: else → \"else:\" and a new indented line (also try, finally); try, finally, do → a block with the caret inside.", &mut |ui| {
                widgets::switch(ui, th, &mut options.newline_after_blocks);
            });
            if options != before {
                super::editor::COMPLETION_SUFFIX.store(options.to_bits(), Ordering::Relaxed);
                self.db.set_setting(keys::COMPLETION_SUFFIX, &options.to_bits().to_string());
            }

            // Inlay hints, as in Rider.
            use crate::core::inlay::InlayOptions;
            ui.add_space(14.0);
            widgets::text(ui, "Inlay hints", egui::FontId::new(14.0, super::theme::medium()), c.primary);
            ui.add(egui::Label::new(egui::RichText::new(tr("Types and parameter names shown inside the code by the language server (C#, TypeScript, Go, Rust, C/C++), dimmed. They are not part of the file.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            ui.add_space(8.0);
            let before = InlayOptions::from_bits(super::editor::INLAY_HINTS.load(Ordering::Relaxed));
            let mut inlay = before;
            setting_row(ui, "Show inlay hints", "All of them at once; the kinds below can be chosen one by one.", &mut |ui| {
                widgets::switch(ui, th, &mut inlay.enabled);
            });
            ui.add_enabled_ui(inlay.enabled, |ui| {
                setting_row(ui, "Types of implicit variables", "var days → var days: int, and the types of deconstructions, foreach and collection expressions.", &mut |ui| {
                    widgets::switch(ui, th, &mut inlay.types);
                });
                setting_row(ui, "Types of lambda parameters", "(x, y) => … → (int x, string y) => …, and the return types of functions (TypeScript).", &mut |ui| {
                    widgets::switch(ui, th, &mut inlay.lambda_types);
                });
                setting_row(ui, "Type of new()", "Customer c = new() → new Customer().", &mut |ui| {
                    widgets::switch(ui, th, &mut inlay.object_creation);
                });
                setting_row(ui, "Parameter names", "Send(\"hi\", true) → Send(text: \"hi\", urgent: true): literals, new objects, indexers and other arguments.", &mut |ui| {
                    widgets::switch(ui, th, &mut inlay.parameters);
                });
                setting_row(ui, "Hide obvious parameter names", "Not when the argument has the parameter's name (Send(text)) or the method says it (SetName(\"x\")).", &mut |ui| {
                    widgets::switch(ui, th, &mut inlay.hide_redundant);
                });
            });
            if inlay != before {
                super::editor::INLAY_HINTS.store(inlay.to_bits(), Ordering::Relaxed);
                self.db.set_setting(keys::INLAY_HINTS, &inlay.to_bits().to_string());
                self.inlay_options_changed();
            }

            self.live_template_settings(ui, th, &setting_row);

            // Dependencies of the projects.
            ui.add_space(14.0);
            widgets::text(ui, "Dependencies", egui::FontId::new(14.0, super::theme::medium()), c.primary);
            ui.add(egui::Label::new(egui::RichText::new(tr("NuGet packages, npm modules and Python environments of the projects. They can always be installed from a project's right-click menu or the NuGet window (Check).")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            ui.add_space(8.0);
            let mut auto = self.db.setting_bool(keys::AUTO_RESTORE, true);
            let was = auto;
            setting_row(ui, "Install dependencies on first opening", "The first time a solution is opened, its packages are checked and installed when some are missing (dotnet restore, npm install, Python virtual environment).", &mut |ui| {
                widgets::switch(ui, th, &mut auto);
            });
            if auto != was {
                self.db.set_setting_bool(keys::AUTO_RESTORE, auto);
            }
            ui.add_space(4.0);
        }
        if page == SettingsTab::Updates {
            let mut auto_update = self.db.setting_bool(keys::UPDATE_AUTO_CHECK, true);
            let mut check_now = false;
            setting_row(ui, "Check for updates automatically", &trf("NextIDE {0} — new versions are downloaded from GitHub releases.", &[crate::core::update::CURRENT_VERSION]), &mut |ui| {
                widgets::switch(ui, th, &mut auto_update);
                if widgets::button(ui, th, Btn::Text, None, if self.update == UpdateState::Checking { "Checking…" } else { "Check now" }).clicked() {
                    check_now = true;
        }
        });
        self.db.set_setting_bool(keys::UPDATE_AUTO_CHECK, auto_update);
        if check_now {
            self.check_for_updates(true);
        }
        // Another version, an earlier one included (when this one misbehaves).
        let busy = matches!(self.update, UpdateState::Downloading(..));
        let mut show_versions = false;
        setting_row(ui, "Other versions", "Install another published version, an earlier one included. The version left is no longer offered by the updates; a later one will be.", &mut |ui| {
            if widgets::button(ui, th, Btn::Text, None, "Show the versions").clicked() {
                show_versions = true;
            }
        });
        if show_versions {
            self.versions = Some(None);
            self.spawn(|tx, _| {
                let result = crate::core::update::releases();
                super::tech::send(&tx, move |app| app.versions = Some(Some(result)));
            });
        }
        let mut install: Option<crate::core::update::Release> = None;
        match &self.versions {
            None => {}
            Some(None) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    widgets::text(ui, "Asking GitHub for the versions…", widgets::small(), th.c.on_surface_variant);
                });
            }
            Some(Some(Err(error))) => {
                ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(th.c.error)).wrap());
            }
            Some(Some(Ok(list))) => {
                for release in list.iter().take(15) {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(&release.version).font(widgets::mono(13.0)).color(th.c.on_surface));
                        ui.label(egui::RichText::new(&release.published).font(widgets::small()).color(th.c.outline));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if release.version == crate::core::update::CURRENT_VERSION {
                                widgets::text(ui, "This version", widgets::small(), th.c.outline);
                            } else {
                                let label = if crate::core::update::is_newer(&release.version, crate::core::update::CURRENT_VERSION) { "Install" } else { "Go back to it" };
                                if ui.add_enabled_ui(!busy, |ui| widgets::button(ui, th, Btn::Text, None, label)).inner.clicked() {
                                    install = Some(release.clone());
                                }
                            }
                        });
                    });
                }
            }
        }
        if let Some(release) = install {
            self.install_update(release);
        }

        ui.add_space(4.0);
        }
        if page == SettingsTab::Workspace {
            let mut prefer = self.env.prefer_workspace;
            setting_row(ui, "Prefer the workspace SDK", "Use the .NET SDK downloaded next to NextIDE rather than a system-wide installation.", &mut |ui| {
                widgets::switch(ui, th, &mut prefer);
            });
            if prefer != self.env.prefer_workspace {
                self.env.prefer_workspace = prefer;
                self.db.set_setting_bool(keys::PREFER_WORKSPACE_SDK, prefer);
                self.refresh_resources(false);
            }
            let mut reopen = self.db.setting_bool(keys::REOPEN_LAST, true);
            setting_row(ui, "Reopen the last solution on startup", "", &mut |ui| {
                widgets::switch(ui, th, &mut reopen);
            });
            self.db.set_setting_bool(keys::REOPEN_LAST, reopen);
            let open_in = self.db.setting_or(keys::OPEN_SOLUTION_IN, "ask");
            let options = [("ask", "Ask"), ("this", "This window"), ("new", "New window")];
            let selected = options.iter().position(|(id, _)| *id == open_in).unwrap_or(0);
            let mut picked = None;
            setting_row(ui, "Open another solution in", "When a solution is already open.", &mut |ui| {
                let labels: Vec<(&str, &str)> = options.iter().map(|(_, title)| ("", *title)).collect();
                picked = widgets::segmented(ui, th, &labels, selected);
            });
            if let Some(index) = picked {
                self.db.set_setting(keys::OPEN_SOLUTION_IN, options[index].0);
            }
            self.system_settings(ui, th);

            ui.add_space(4.0);
            let database_size = std::fs::metadata(self.db.path()).map(|m| m.len()).unwrap_or(0);
            ui.add(egui::Label::new(egui::RichText::new(trf("Workspace: {0}\nDatabase: {1} ({2})", &[&self.paths.root.display().to_string(), &self.db.path().display().to_string(), &format_size(database_size)])).font(widgets::small()).color(c.outline)).wrap());
        }
        if page == SettingsTab::Workspace {
                ui.add_space(8.0);
                self.storage_settings(ui);
        }
        if page == SettingsTab::Advanced {
            self.advanced_settings(ui, th);
        }
    }

    fn apply_input(&mut self, kind: &InputKind, value: &str) {
        match kind {
            InputKind::GoToLine => {
                if let (Ok(line), Some(doc)) = (value.parse::<usize>(), self.active_doc()) {
                    doc.goto(line.max(1), 0, 0);
                }
            }
            InputKind::NewFolder(directory) => {
                let path = directory.join(value);
                match std::fs::create_dir_all(&path) {
                    Ok(()) => self.files_changed(&[path]),
                    Err(error) => self.error(trf("Could not create the folder: {0}", &[&error.to_string()])),
                }
            }
            InputKind::NewClass(directory) | InputKind::NewFile(directory) => {
                let is_class = matches!(kind, InputKind::NewClass(_));
                let name = value.trim_end_matches(".cs");
                let (file_name, content) = if is_class {
                    (format!("{name}.cs"), class_template(self.solution.as_deref(), directory, name))
                } else {
                    (value.to_string(), String::new())
                };
                let path = directory.join(file_name);
                if path.exists() {
                    self.error(trf("{0} already exists.", &[&path.display().to_string()]));
                    return;
                }
                match std::fs::write(&path, content) {
                    Ok(()) => {
                        self.files_changed(std::slice::from_ref(&path));
                        self.explorer.reveal(&path);
                        self.open_file(&path);
                        if is_class {
                            if let Some(doc) = self.active_doc() {
                                doc.goto(5, 0, 0);
                            }
                        }
                    }
                    Err(error) => self.error(trf("Could not create the file: {0}", &[&error.to_string()])),
                }
            }
            InputKind::RenamePath(path) => {
                let target = path.with_file_name(value);
                if target.exists() {
                    self.error(trf("{0} already exists.", &[value]));
                    return;
                }
                match std::fs::rename(path, &target) {
                    Ok(()) => {
                        for doc in self.docs.iter_mut().filter(|d| d.path.starts_with(path)) {
                            if let Ok(relative) = doc.path.strip_prefix(path) {
                                let new_path = if relative.as_os_str().is_empty() { target.clone() } else { target.join(relative) };
                                doc.name = new_path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                                doc.path = new_path;
                                doc.synced_version = None;
                            }
                        }
                        self.analysis_file_renamed(path, &target);
                        self.files_changed(&[path.clone(), target]);
                    }
                    Err(error) => self.error(trf("Could not rename: {0}", &[&error.to_string()])),
                }
            }
        }
    }
}

impl App {
    /// Rider's Run/Debug Configurations: the list at the left, the one chosen at the right.
    /// Returns false once closed.
    fn run_configs_dialog(&mut self, ui: &mut Ui, th: &Theme, state: &mut RunConfigsState) -> bool {
        let c = th.c;
        ui.set_width(860.0);
        dialog_title(ui, th, icons::TUNE, "Run configurations");
        ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr("What Run and Debug start: the project, its launch profile, the program's arguments, working directory and environment. The selected configuration is the one in the top bar.")).font(widgets::body()).color(c.on_surface_variant)).wrap());
        ui.add_space(4.0);
        let mut keep = true;
        let mut remove: Option<usize> = None;
        let mut add: Option<RunConfig> = None;
        ui.horizontal_top(|ui| {
            // The list.
            ui.vertical(|ui| {
                ui.set_width(250.0);
                egui::ScrollArea::vertical().id_salt("run-configs").max_height(330.0).min_scrolled_height(330.0).auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if state.configs.is_empty() {
                        widgets::text(ui, "No configuration: add one with +.", widgets::small(), c.outline);
                    }
                    for (index, config) in state.configs.iter().enumerate() {
                        let selected = index == state.current;
                        let (rect, response) = widgets::row(ui, th, ("run-config", index), 40.0, selected);
                        let fg = if selected { c.on_secondary_container } else { c.on_surface };
                        let kind = state.projects.iter().find(|p| p.path == config.project).map(|p| project_icon(p.kind)).unwrap_or_else(|| super::compound::config_icon(config));
                        ui.painter().text(pos2(rect.left() + 20.0, rect.center().y), egui::Align2::CENTER_CENTER, kind, widgets::icon_font(18.0), if selected { fg } else { c.primary });
                        let name = if config.name.trim().is_empty() { tr("(no name)") } else { config.name.as_str() };
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 38.0, rect.top() + 13.0), rect.width() - 46.0, name, widgets::label(), fg);
                        let detail = match config.kind {
                            runconfig::RunKind::Compound => trf("compound of {0}", &[&config.members.len().to_string()]),
                            runconfig::RunKind::Executable => Path::new(&config.program).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| tr("program").into()),
                            runconfig::RunKind::Project => config.launch_profile.as_ref().map(|p| trf("profile {0}", &[p])).unwrap_or_else(|| config.project.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
                        };
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 38.0, rect.top() + 29.0), rect.width() - 46.0, &detail, widgets::small(), Theme::alpha(fg, 0.7));
                        if response.clicked() {
                            state.current = index;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let icon = egui::RichText::new(icons::ADD).font(widgets::icon_font(20.0)).color(c.on_surface_variant);
                    ui.menu_button(icon, |ui| {
                        ui.set_min_width(220.0);
                        for project in &state.projects {
                            if widgets::menu_item(ui, th, project_icon(project.kind), &project.name, "", true) {
                                let names = RunConfigs { configs: state.configs.clone(), selected: String::new() };
                                add = Some(RunConfig { name: names.unique_name(&project.name), project: project.path.clone(), ..Default::default() });
                            }
                        }
                        if state.projects.is_empty() {
                            widgets::text(ui, "No runnable project in the solution.", widgets::small(), c.outline);
                        }
                        ui.separator();
                        let names = RunConfigs { configs: state.configs.clone(), selected: String::new() };
                        if widgets::menu_item(ui, th, icons::PLAYLIST_PLAY, "Compound (several together)", "", true) {
                            add = Some(RunConfig::compound(&names.unique_name(tr("Compound")), vec![]));
                        }
                        if widgets::menu_item(ui, th, icons::TERMINAL, "Program", "", true) {
                            add = Some(RunConfig { name: names.unique_name(tr("Program")), kind: runconfig::RunKind::Executable, build_before: false, ..Default::default() });
                        }
                    })
                    .response
                    .on_hover_text(tr("Add a configuration"));
                    let has = state.current < state.configs.len();
                    ui.add_enabled_ui(has, |ui| {
                        if widgets::icon_button(ui, th, icons::CONTENT_COPY, "Copy this configuration").clicked() {
                            let mut copy = state.configs[state.current].clone();
                            let names = RunConfigs { configs: state.configs.clone(), selected: String::new() };
                            copy.name = names.unique_name(&copy.name);
                            add = Some(copy);
                        }
                        if widgets::icon_button(ui, th, icons::DELETE, "Remove this configuration").clicked() {
                            remove = Some(state.current);
                        }
                    });
                });
            });
            ui.add_space(12.0);

            // The configuration.
            ui.vertical(|ui| {
                // What a compound can start: the other configurations, with their icon.
                let others: Vec<(String, &'static str)> = state.configs.iter().enumerate().filter(|(i, x)| *i != state.current && !x.is_compound()).map(|(_, x)| (x.name.clone(), state.projects.iter().find(|p| p.path == x.project).map(|p| project_icon(p.kind)).unwrap_or_else(|| super::compound::config_icon(x)))).collect();
                let Some(config) = state.configs.get_mut(state.current) else {
                    widgets::text(ui, "Choose or add a configuration.", widgets::body(), c.outline);
                    return;
                };
                let label_width = 150.0;
                let field_width = ui.available_width() - label_width - 8.0;
                let field = |ui: &mut Ui, label: &str, add: &mut dyn FnMut(&mut Ui)| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(label_width, 32.0), Sense::hover());
                        ui.painter().text(pos2(rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, tr(label), widgets::body(), c.on_surface_variant);
                        add(ui);
                    });
                };
                field(ui, "Name", &mut |ui| {
                    widgets::text_field(ui, th, &mut config.name, "Configuration name", None, field_width, false);
                });
                if config.kind != runconfig::RunKind::Project {
                    super::compound::special_editor(ui, th, config, &others, label_width, field_width);
                    return;
                }
                let project = state.projects.iter().find(|p| p.path == config.project);
                field(ui, "Project", &mut |ui| {
                    let shown = project.map(|p| p.name.clone()).unwrap_or_else(|| trf("{0} (not in the solution)", &[&config.project.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]));
                    egui::ComboBox::from_id_salt("run-config-project").width(field_width - 8.0).selected_text(shown).show_ui(ui, |ui| {
                        for candidate in &state.projects {
                            if ui.selectable_label(candidate.path == config.project, &candidate.name).clicked() && candidate.path != config.project {
                                config.project = candidate.path.clone();
                                config.launch_profile = None;
                                config.framework = None;
                            }
                        }
                    });
                });
                if project.is_some_and(|p| p.dotnet) {
                    let profiles = state.profiles.get(&config.project).cloned().unwrap_or_default();
                    field(ui, "Launch profile", &mut |ui| {
                        let shown = config.launch_profile.clone().unwrap_or_else(|| tr("None").into());
                        egui::ComboBox::from_id_salt("run-config-profile").width(field_width - 8.0).selected_text(shown).show_ui(ui, |ui| {
                            if ui.selectable_label(config.launch_profile.is_none(), tr("None")).clicked() {
                                config.launch_profile = None;
                            }
                            for profile in &profiles {
                                if ui.selectable_label(config.launch_profile.as_ref() == Some(profile), profile).clicked() {
                                    config.launch_profile = Some(profile.clone());
                                }
                            }
                        });
                    });
                    if profiles.is_empty() {
                        field(ui, "", &mut |ui| {
                            widgets::text(ui, "No profile in Properties/launchSettings.json.", widgets::small(), c.outline);
                        });
                    }
                }
                if let Some(project) = project.filter(|p| p.frameworks.len() > 1) {
                    field(ui, "Target framework", &mut |ui| {
                        let shown = config.framework.clone().unwrap_or_else(|| tr("Default").into());
                        egui::ComboBox::from_id_salt("run-config-framework").width(field_width - 8.0).selected_text(shown).show_ui(ui, |ui| {
                            if ui.selectable_label(config.framework.is_none(), tr("Default")).clicked() {
                                config.framework = None;
                            }
                            for framework in &project.frameworks {
                                if ui.selectable_label(config.framework.as_ref() == Some(framework), framework).clicked() {
                                    config.framework = Some(framework.clone());
                                }
                            }
                        });
                    });
                }
                field(ui, "Program arguments", &mut |ui| {
                    let hint = if config.launch_profile.is_some() { "The profile's, or: --port 5001 \"a b\"" } else { "--port 5001 \"a b\"" };
                    widgets::text_field(ui, th, &mut config.arguments, hint, None, field_width, false);
                });
                field(ui, "Working directory", &mut |ui| {
                    widgets::text_field(ui, th, &mut config.working_directory, "The project's folder", None, field_width, false);
                });
                let environment = &mut state.environments[state.current];
                ui.horizontal_top(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(label_width, 32.0), Sense::hover());
                    ui.painter().text(pos2(rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, tr("Environment"), widgets::body(), c.on_surface_variant);
                    ui.add(egui::TextEdit::multiline(environment).font(widgets::mono(13.0)).desired_rows(4).desired_width(field_width - 8.0).hint_text(tr("NAME=value, one per line")));
                });
                field(ui, "Build before launch", &mut |ui| {
                    widgets::switch(ui, th, &mut config.build_before);
                });
            });
        });
        if let Some(index) = remove {
            state.configs.remove(index);
            state.environments.remove(index);
            state.current = state.current.min(state.configs.len().saturating_sub(1));
        }
        if let Some(config) = add {
            state.environments.push(runconfig::format_environment(&config.environment));
            state.configs.push(config);
            state.current = state.configs.len() - 1;
        }

        // Names must be given and different.
        let mut names = std::collections::HashSet::new();
        let problem = if state.configs.iter().any(|c| c.name.trim().is_empty()) {
            Some("Every configuration needs a name.")
        } else if !state.configs.iter().all(|c| names.insert(c.name.trim().to_string())) {
            Some("Two configurations have the same name.")
        } else {
            None
        };
        ui.add_space(8.0);
        let mut save = false;
        let mut open: Option<PathBuf> = None;
        ui.horizontal(|ui| {
            if let Some(project) = state.configs.get(state.current).map(|c| c.project.clone()) {
                let settings = runconfig::launch_settings_path(&project);
                if settings.is_file() && widgets::button(ui, th, Btn::Text, Some(icons::EDIT), "Edit launchSettings.json").clicked() {
                    open = Some(settings);
                }
            }
            if let Some(problem) = problem {
                widgets::text(ui, problem, widgets::small(), c.error);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(problem.is_none(), |ui| {
                    if widgets::button(ui, th, Btn::Filled, Some(icons::CHECK), "Save").clicked() {
                        save = true;
                    }
                });
                if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    keep = false;
                }
            });
        });
        if save {
            let mut configs = std::mem::take(&mut state.configs);
            for (config, environment) in configs.iter_mut().zip(&state.environments) {
                config.name = config.name.trim().to_string();
                config.environment = runconfig::parse_environment(environment);
            }
            let selected = configs.get(state.current).map(|c| c.name.clone()).unwrap_or_default();
            self.save_run_configs(RunConfigs { configs, selected });
            keep = false;
        }
        if let Some(path) = open {
            keep = false;
            self.open_file(&path);
        }
        keep
    }
}
