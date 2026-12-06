//! The "Entity Framework Core" window of a project (its context menu): migrations with their
//! state in the database, add / remove a migration, update or drop the database, SQL scripts
//! (opened in a tab) and DbContext scaffolding. Commands run `dotnet-ef` on a worker thread;
//! their output goes to the Tools log.

use super::app::{App, Log, Msg, Tool};
use super::icons;
use super::tech;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::build::OutputKind;
use crate::core::efcore::{self, Command, DbContextInfo, Migration, Target};
use crate::core::i18n::{tr, trf};
use crate::core::process::{self, CancelToken};
use egui::{Align, Layout, Sense, Ui, pos2, vec2};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct EfWindow {
    /// The project holding the DbContext and the migrations.
    pub project: PathBuf,
    pub startup: PathBuf,
    pub contexts: Option<Result<Vec<DbContextInfo>, String>>,
    pub context: String,
    pub migrations: Option<Result<Vec<Migration>, String>>,
    /// Listing contexts or migrations.
    pub loading: bool,
    /// The command running, and how to stop it.
    pub busy: Option<String>,
    pub cancel: Option<CancelToken>,
    pub new_name: String,
    pub focus_name: bool,
    pub output_dir: String,
    pub idempotent: bool,
    pub confirm_drop: bool,
    pub scaffold: Option<Scaffold>,
    pub last_error: Option<String>,
}

pub struct Scaffold {
    pub connection: String,
    pub provider: usize,
    pub output_dir: String,
    pub context_name: String,
    pub force: bool,
}

impl App {
    /// Opens the EF Core window of a project; `add` focuses the new migration's name.
    pub(super) fn open_ef_window(&mut self, project: &Path, add: bool) {
        let Some(solution) = self.solution.clone() else { return };
        // The startup project when it can start EF (it needs the Design package), else the
        // project itself.
        let startup = self
            .startup_project
            .clone()
            .filter(|s| s != project && solution.projects.iter().any(|p| p.path == *s && p.is_dotnet() && efcore::has_design_package(p) && p.project_refs.iter().any(|r| crate::core::paths::same_path(r, project))))
            .unwrap_or_else(|| project.to_path_buf());
        let same = self.tech.ef.as_ref().is_some_and(|w| w.project == project);
        if !same {
            self.tech.ef = Some(EfWindow {
                project: project.to_path_buf(),
                startup,
                contexts: None,
                context: String::new(),
                migrations: None,
                loading: false,
                busy: None,
                cancel: None,
                new_name: String::new(),
                focus_name: add,
                output_dir: String::new(),
                idempotent: false,
                confirm_drop: false,
                scaffold: None,
                last_error: None,
            });
            if efcore::TOOL.executable(&self.paths).is_some() {
                self.ef_list_contexts();
            }
        } else if let Some(window) = self.tech.ef.as_mut() {
            window.focus_name |= add;
        }
    }

    fn ef_target(&self) -> Option<Target> {
        let window = self.tech.ef.as_ref()?;
        Some(Target { project: window.project.clone(), startup: window.startup.clone(), context: window.context.clone(), configuration: self.configuration.clone() })
    }

    pub(super) fn install_ef_tool(&mut self) {
        // The tool of the EF version the projects use, else of the newest SDK.
        let major = self
            .solution
            .as_ref()
            .and_then(|s| s.projects.iter().filter_map(efcore::ef_version).find_map(|v| v.split('.').next().and_then(|m| m.parse::<u32>().ok())))
            .or_else(|| self.env.active().and_then(|i| i.sdks().iter().map(|s| s.major).max()));
        let version = major.map(|m| format!("{m}.0.*"));
        let reopen = self.tech.ef.as_ref().map(|w| w.project.clone());
        self.run_tool(tr(&format!("Install {}", efcore::TOOL.title)), false, move |env, sink| efcore::TOOL.install(env, version.as_deref(), &CancelToken::new(), sink));
        self.show_tool(Tool::Tools);
        self.tech.ef_after_install = reopen;
    }

    /// `dotnet add package Microsoft.EntityFrameworkCore.Design` in the startup project.
    pub(super) fn add_ef_design_package(&mut self, project: &Path) {
        let Some(solution) = self.solution.clone() else { return };
        let version = solution.projects.iter().find(|p| p.path == project).and_then(efcore::ef_version).or_else(|| solution.projects.iter().find_map(efcore::ef_version));
        let project = project.to_path_buf();
        self.run_tool(&trf("Add {0}", &[efcore::DESIGN_PACKAGE]), true, move |env, sink| {
            let path = project.to_string_lossy().to_string();
            let mut args = vec!["add", path.as_str(), "package", efcore::DESIGN_PACKAGE];
            if let Some(version) = &version {
                args.extend(["--version", version.as_str()]);
            }
            let spec = env.dotnet(&args, project.parent())?;
            sink(&spec.display(), false);
            match process::run(&spec, &CancelToken::new(), sink)? {
                Some(0) => Ok(()),
                Some(code) => Err(trf("dotnet add package exited with code {0}.", &[&code.to_string()])),
                None => Err("Cancelled.".into()),
            }
        });
        self.show_tool(Tool::Tools);
    }

    fn ef_list_contexts(&mut self) {
        self.ef_command(Command::ListContexts, false);
    }

    fn ef_list_migrations(&mut self) {
        self.ef_command(Command::ListMigrations, false);
    }

    /// Runs a `dotnet ef` command for the window's project; `log` shows the Tools window.
    fn ef_command(&mut self, command: Command, log: bool) {
        let Some(target) = self.ef_target() else { return };
        let listing = matches!(command, Command::ListContexts | Command::ListMigrations);
        let cancel = CancelToken::new();
        if let Some(window) = self.tech.ef.as_mut() {
            if listing {
                window.loading = true;
            } else {
                if window.busy.is_some() {
                    return;
                }
                window.busy = Some(command.title());
                window.cancel = Some(cancel.clone());
            }
            window.last_error = None;
        }
        let args = efcore::arguments(&command, &target);
        let spec = match efcore::TOOL.spec(&self.env, &args, target.project.parent()) {
            Ok(spec) => spec,
            Err(error) => {
                self.ef_finished(command, Err(error));
                return;
            }
        };
        if log || !listing {
            self.tools_log.push((format!("— {} —", command.title()), OutputKind::Command));
            self.show_tool(Tool::Tools);
        }
        self.spawn(move |tx, ctx| {
            let output = Arc::new(Mutex::new(String::new()));
            let (sink, line_tx, line_ctx) = (output.clone(), tx.clone(), ctx.clone());
            let quiet = listing && !log;
            if !quiet {
                let _ = tx.send(Msg::Output(Log::Tools, spec.display(), OutputKind::Command));
            }
            let result = process::run(&spec, &cancel, move |line, is_error| {
                {
                    let mut all = sink.lock().unwrap_or_else(|p| p.into_inner());
                    all.push_str(line);
                    all.push('\n');
                }
                let (level, text) = efcore::split_prefixed(line);
                let kind = match level {
                    efcore::Level::Error => OutputKind::Error,
                    efcore::Level::Warning => OutputKind::Warning,
                    _ if is_error => OutputKind::Error,
                    _ => OutputKind::Standard,
                };
                // Listings print their JSON on data lines: not worth showing.
                if !(quiet || level == efcore::Level::Data && listing) {
                    let _ = line_tx.send(Msg::Output(Log::Tools, text.to_string(), kind));
                    line_ctx.request_repaint();
                }
            });
            let output = std::mem::take(&mut *output.lock().unwrap_or_else(|p| p.into_inner()));
            let result = match result {
                Ok(Some(0)) => Ok(output),
                Ok(Some(code)) => {
                    // The reason is on the error lines.
                    let reason: Vec<&str> = output.lines().filter_map(|l| match efcore::split_prefixed(l) {
                        (efcore::Level::Error, text) => Some(text),
                        _ => None,
                    }).collect();
                    Err(if reason.is_empty() { trf("dotnet ef exited with code {0} (see the Tools log).", &[&code.to_string()]) } else { reason.iter().map(|r| r.trim()).collect::<Vec<_>>().join(" ") })
                }
                Ok(None) => Err(tr("Cancelled.").to_string()),
                Err(error) => Err(error),
            };
            tech::send(tx, move |app| app.ef_finished(command, result));
        });
    }

    fn ef_finished(&mut self, command: Command, result: Result<String, String>) {
        let Some(window) = self.tech.ef.as_mut() else { return };
        let listing = matches!(command, Command::ListContexts | Command::ListMigrations);
        if listing {
            window.loading = false;
        } else {
            window.busy = None;
            window.cancel = None;
        }
        let ok = result.is_ok();
        match (&command, result) {
            (Command::ListContexts, result) => {
                let contexts = result.and_then(|out| efcore::parse_contexts(&out));
                let first = contexts.as_ref().ok().and_then(|c| (c.len() == 1).then(|| c[0].name.clone()));
                let keep = contexts.as_ref().ok().is_some_and(|c| c.iter().any(|x| x.name == window.context));
                if !keep {
                    window.context = first.unwrap_or_default();
                }
                let several = contexts.as_ref().is_ok_and(|c| c.len() > 1);
                window.contexts = Some(contexts);
                // With several contexts, one is chosen before the migrations are listed.
                if ok && (!several || !window.context.is_empty()) {
                    self.ef_list_migrations();
                }
            }
            (Command::ListMigrations, result) => window.migrations = Some(result.and_then(|out| efcore::parse_migrations(&out))),
            (Command::Script { output, .. }, Ok(_)) => {
                let output = output.clone();
                self.tools_log.push((format!("Script written to {}", output.display()), OutputKind::Success));
                self.open_file(&output);
            }
            (_, Ok(_)) => {
                self.tools_log.push((format!("{} succeeded.", command.title()), OutputKind::Success));
                if command.changes_files() {
                    self.reload_solution();
                    self.explorer.refresh();
                }
                if let Some(window) = self.tech.ef.as_mut() {
                    if matches!(command, Command::AddMigration { .. }) {
                        window.new_name.clear();
                    }
                    if matches!(command, Command::Scaffold { .. }) {
                        window.scaffold = None;
                    }
                }
                if !matches!(command, Command::Scaffold { .. }) {
                    self.ef_list_migrations();
                }
            }
            (_, Err(error)) => {
                self.tools_log.push((format!("{} failed: {error}", command.title()), OutputKind::Error));
                if let Some(window) = self.tech.ef.as_mut() {
                    window.last_error = Some(error);
                }
            }
        }
    }

    pub(super) fn ef_window_ui(&mut self, ui: &mut Ui, th: &Theme) {
        // The tool was just installed: list the contexts.
        if self.sdk.busy_tool.is_none() {
            if let Some(project) = self.tech.ef_after_install.take() {
                if efcore::TOOL.executable(&self.paths).is_some() && self.tech.ef.as_ref().is_some_and(|w| w.project == project && w.contexts.is_none()) {
                    self.ef_list_contexts();
                }
            }
        }
        let Some(mut window) = self.tech.ef.take() else { return };
        let Some(solution) = self.solution.clone() else { return };
        let c = th.c;
        let mut open = true;
        let mut run: Option<Command> = None;
        let mut refresh = false;
        let mut install = false;
        let mut add_design: Option<PathBuf> = None;
        let project = solution.projects.iter().find(|p| p.path == window.project).cloned();
        let name = project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let tool = efcore::TOOL.executable(&self.paths).is_some();
        let installing = self.sdk.busy_tool.as_deref().is_some_and(|t| t.contains("dotnet-ef"));

        egui::Window::new(format!("Entity Framework Core — {name}"))
            .id(egui::Id::unique("ef-core-window"))
            .open(&mut open)
            .collapsible(false)
            .default_size(vec2(700.0, 580.0))
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center())
            .min_width(520.0)
            .frame(widgets::dialog_frame(th).inner_margin(egui::Margin::same(16)))
            .show(ui.ctx(), |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                if !tool {
                    tech::paragraph(ui, th, "The EF Core commands need the dotnet-ef tool. NextIDE installs it from NuGet into the workspace folder (workspace/tools/dotnet-ef); nothing is installed system-wide.");
                    ui.add_enabled_ui(!installing, |ui| {
                        if widgets::button(ui, th, Btn::Filled, Some(icons::DOWNLOAD), if installing { "Installing dotnet-ef…" } else { "Install dotnet-ef" }).clicked() {
                            install = true;
                        }
                    });
                    return;
                }
                let label_width = 130.0;
                let dotnet: Vec<&crate::core::project::Project> = solution.projects.iter().filter(|p| p.is_dotnet()).collect();
                tech::field(ui, th, "Migrations in", label_width, |ui| {
                    ui.label(egui::RichText::new(&name).font(widgets::body()).color(c.on_surface));
                    if let Some(version) = efcore::TOOL.version(&self.paths) {
                        widgets::text(ui, format!("  ·  dotnet-ef {version}"), widgets::small(), c.outline);
                    }
                });
                tech::field(ui, th, "Startup project", label_width, |ui| {
                    let shown = dotnet.iter().find(|p| p.path == window.startup).map(|p| p.name.clone()).unwrap_or_default();
                    egui::ComboBox::from_id_salt("ef-startup").width(260.0).selected_text(shown).show_ui(ui, |ui| {
                        for candidate in &dotnet {
                            if ui.selectable_label(candidate.path == window.startup, &candidate.name).clicked() && candidate.path != window.startup {
                                window.startup = candidate.path.clone();
                                refresh = true;
                            }
                        }
                    });
                });
                let contexts = window.contexts.as_ref().and_then(|c| c.as_ref().ok()).cloned().unwrap_or_default();
                tech::field(ui, th, "DbContext", label_width, |ui| {
                    match &window.contexts {
                        None => {
                            widgets::progress(ui, th, None, 80.0);
                            widgets::text(ui, "Building the project to find its DbContext classes…", widgets::small(), c.on_surface_variant);
                        }
                        Some(Err(_)) => {
                            widgets::text(ui, "Not found (see below)", widgets::small(), c.error);
                        }
                        Some(Ok(list)) if list.is_empty() => {
                            widgets::text(ui, "No DbContext in the project", widgets::small(), c.on_surface_variant);
                        }
                        Some(Ok(list)) => {
                            let shown = if window.context.is_empty() { tr("Choose one").to_string() } else { window.context.clone() };
                            egui::ComboBox::from_id_salt("ef-context").width(260.0).selected_text(shown).show_ui(ui, |ui| {
                                for context in list {
                                    if ui.selectable_label(context.name == window.context, &context.name).on_hover_text(&context.full_name).clicked() && context.name != window.context {
                                        window.context = context.name.clone();
                                        window.migrations = None;
                                        run = Some(Command::ListMigrations);
                                    }
                                }
                            });
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if window.loading {
                            widgets::progress(ui, th, None, 60.0);
                        } else if widgets::icon_button(ui, th, icons::REFRESH, "Build and list the contexts and migrations again").clicked() {
                            refresh = true;
                        }
                    });
                });
                // dotnet ef runs the startup project: it needs the Design package.
                if let Some(startup) = solution.projects.iter().find(|p| p.path == window.startup).filter(|p| !efcore::has_design_package(p)) {
                    ui.horizontal(|ui| {
                        widgets::card(ui, c.surface_container_highest, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                widgets::icon(ui, icons::WARNING, 17.0, c.warning);
                                ui.add(egui::Label::new(egui::RichText::new(trf("{0} does not reference {1}: dotnet ef needs it in the startup project.", &[&startup.name, efcore::DESIGN_PACKAGE])).font(widgets::small()).color(c.on_surface_variant)).wrap());
                            });
                            if widgets::button(ui, th, Btn::Tonal, Some(icons::ADD), "Add the package").on_hover_text(format!("dotnet add {} package {}", startup.name, efcore::DESIGN_PACKAGE)).clicked() {
                                add_design = Some(startup.path.clone());
                            }
                        });
                    });
                }
                let ready = !(contexts.len() > 1 && window.context.is_empty());
                let busy = window.busy.is_some();

                // Add a migration.
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let response = widgets::text_field(ui, th, &mut window.new_name, "New migration name, e.g. AddOrders", Some(icons::ADD), 300.0, false);
                    if window.focus_name {
                        response.request_focus();
                        window.focus_name = false;
                    }
                    let valid = efcore::valid_migration_name(window.new_name.trim());
                    let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_enabled_ui(valid && ready && !busy, |ui| {
                        if widgets::button(ui, th, Btn::Filled, None, "Add migration").clicked() || (enter && valid && ready && !busy) {
                            run = Some(Command::AddMigration { name: window.new_name.trim().to_string(), output_dir: window.output_dir.trim().to_string() });
                        }
                    });
                    widgets::text_field(ui, th, &mut window.output_dir, "Folder (Migrations)", None, 150.0, false);
                });
                // The other commands.
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled_ui(ready && !busy, |ui| {
                        if widgets::button(ui, th, Btn::Tonal, Some(icons::UPGRADE), "Update database").on_hover_text(tr("Apply every pending migration (dotnet ef database update)")).clicked() {
                            run = Some(Command::UpdateDatabase(None));
                        }
                        if widgets::button(ui, th, Btn::Outlined, Some(icons::UNDO), "Remove last migration").on_hover_text(tr("dotnet ef migrations remove --force (reverts it in the database first when applied)")).clicked() {
                            run = Some(Command::RemoveMigration);
                        }
                        if widgets::button(ui, th, Btn::Outlined, Some(icons::DESCRIPTION), "SQL script").on_hover_text(tr("Generate the SQL of every migration and open it in a tab")).clicked() {
                            let output = efcore::script_path(&window.project.parent().unwrap_or(Path::new(".")).to_path_buf(), &window.context, None, None);
                            run = Some(Command::Script { from: None, to: None, idempotent: window.idempotent, output });
                        }
                        if widgets::button(ui, th, Btn::Danger, Some(icons::DELETE_SWEEP), "Drop database…").clicked() {
                            window.confirm_drop = true;
                        }
                        if widgets::button(ui, th, Btn::Text, Some(icons::SCHEMA), "Scaffold…").on_hover_text(tr("Generate a DbContext and entities from an existing database")).clicked() {
                            window.scaffold = Some(Scaffold { connection: String::new(), provider: 0, output_dir: "Models".into(), context_name: String::new(), force: false });
                        }
                    });
                    ui.horizontal(|ui| {
                        widgets::switch(ui, th, &mut window.idempotent);
                        widgets::text(ui, "Idempotent scripts", widgets::small(), c.on_surface_variant);
                    });
                });
                if let Some(title) = &window.busy {
                    ui.horizontal(|ui| {
                        widgets::progress(ui, th, None, 120.0);
                        widgets::text(ui, trf("{0}… (output in the Tools window)", &[tr(title)]), widgets::small(), c.on_surface_variant);
                        if widgets::button(ui, th, Btn::Text, Some(icons::STOP), "Stop").clicked() {
                            if let Some(cancel) = &window.cancel {
                                cancel.cancel();
                            }
                        }
                    });
                }
                if let Some(error) = window.last_error.clone().or_else(|| window.contexts.as_ref().and_then(|c| c.as_ref().err().cloned())) {
                    ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
                }

                // The migrations.
                ui.add_space(4.0);
                widgets::section(ui, th, "Migrations");
                match &window.migrations {
                    None if !ready => widgets::text(ui, "   Choose a DbContext.", widgets::small(), c.on_surface_variant),
                    None => widgets::text(ui, "   Listing…", widgets::small(), c.on_surface_variant),
                    Some(Err(error)) => widgets::text(ui, format!("   {error}"), widgets::small(), c.error),
                    Some(Ok(list)) if list.is_empty() => widgets::text(ui, "   No migration yet: add one above.", widgets::small(), c.on_surface_variant),
                    Some(Ok(list)) => {
                        let applied = list.iter().filter(|m| m.applied == Some(true)).count();
                        let unknown = list.iter().any(|m| m.applied.is_none());
                        let summary = if unknown { trf("   {0} migrations — the database could not be reached, their state is unknown", &[&list.len().to_string()]) } else { trf("   {0} migrations — {1} applied, {2} pending", &[&list.len().to_string(), &applied.to_string(), &(list.len() - applied).to_string()]) };
                        widgets::text(ui, summary, widgets::small(), c.on_surface_variant)
                    }
                };
                let list = window.migrations.as_ref().and_then(|m| m.as_ref().ok()).cloned().unwrap_or_default();
                egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(ui.available_height().max(120.0)).show(ui, |ui| {
                    for (index, migration) in list.iter().enumerate().rev() {
                        let (rect, response) = widgets::row(ui, th, ("ef-migration", &migration.id), widgets::dense(40.0), false);
                        let (glyph, color, state) = match migration.applied {
                            Some(true) => (icons::CHECK_CIRCLE, c.success, "applied"),
                            Some(false) => (icons::RADIO_BUTTON_UNCHECKED, c.warning, "pending"),
                            None => (icons::HELP, c.outline, "unknown"),
                        };
                        widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0)), glyph, 17.0, color);
                        ui.painter().text(pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.34), egui::Align2::LEFT_CENTER, &migration.name, widgets::label(), c.on_surface);
                        ui.painter().text(pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.72), egui::Align2::LEFT_CENTER, format!("{}  ·  {}", migration.created(), tr(state)), widgets::small(), c.on_surface_variant);
                        let previous = index.checked_sub(1).map(|i| list[i].id.clone());
                        response.context_menu(|ui| {
                            ui.set_min_width(260.0);
                            if widgets::menu_item(ui, th, icons::UPGRADE, "Update the database to this migration", "", !busy) {
                                run = Some(Command::UpdateDatabase(Some(migration.id.clone())));
                            }
                            if widgets::menu_item(ui, th, icons::DESCRIPTION, "SQL script of this migration", "", !busy) {
                                let output = efcore::script_path(window.project.parent().unwrap_or(Path::new(".")), &window.context, previous.as_deref(), Some(&migration.id));
                                run = Some(Command::Script { from: Some(previous.clone().unwrap_or_else(|| "0".into())), to: Some(migration.id.clone()), idempotent: window.idempotent, output });
                            }
                            if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy the id", "", true) {
                                ui.ctx().copy_text(migration.id.clone());
                            }
                        });
                        let button = egui::Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), vec2(28.0, 28.0));
                        if response.hovered() || ui.rect_contains_pointer(button) {
                            let click = ui.interact(button, ui.scope_id().with(("ef-to", &migration.id)), Sense::click());
                            widgets::paint_icon(ui, button, icons::UPGRADE, 18.0, if click.hovered() { c.primary } else { c.on_surface_variant });
                            if click.on_hover_text(tr("Update the database to this migration")).clicked() && !busy {
                                run = Some(Command::UpdateDatabase(Some(migration.id.clone())));
                            }
                        }
                    }
                    if !list.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(8.0);
                            if widgets::button(ui, th, Btn::Text, Some(icons::UNDO), "Revert every migration (update to 0)").clicked() && !busy {
                                run = Some(Command::UpdateDatabase(Some("0".into())));
                            }
                        });
                    }
                });
            });

        // Drop: confirmed first.
        if window.confirm_drop {
            let mut answer = None;
            let keep = tech::modal(ui, th, "ef-drop", 420.0, |ui| {
                tech::dialog_title(ui, th, icons::WARNING, "Drop the database?");
                tech::paragraph(ui, th, &trf("dotnet ef database drop deletes the database of {0} and all its data. This cannot be undone.", &[if window.context.is_empty() { &name } else { &window.context }]));
                answer = tech::ok_cancel(ui, th, "Drop database", true);
                answer.is_none()
            });
            if answer == Some(true) {
                run = Some(Command::DropDatabase);
            }
            window.confirm_drop = keep && answer.is_none();
        }
        // Scaffold: connection string and provider.
        if let Some(mut form) = window.scaffold.take() {
            let mut answer = None;
            let keep = tech::modal(ui, th, "ef-scaffold", 560.0, |ui| {
                tech::dialog_title(ui, th, icons::SCHEMA, "Scaffold a DbContext");
                tech::paragraph(ui, th, "Generates a DbContext and entity classes from an existing database (dotnet ef dbcontext scaffold). The provider's package must be referenced by the project.");
                tech::field(ui, th, "Connection", 110.0, |ui| {
                    widgets::text_field(ui, th, &mut form.connection, "Data Source=app.db  ·  Host=localhost;Database=shop;Username=…", None, 400.0, false);
                });
                tech::field(ui, th, "Provider", 110.0, |ui| {
                    egui::ComboBox::from_id_salt("ef-provider").width(390.0).selected_text(efcore::PROVIDERS[form.provider].0).show_ui(ui, |ui| {
                        for (index, (label, package)) in efcore::PROVIDERS.iter().enumerate() {
                            if ui.selectable_label(form.provider == index, *label).on_hover_text(*package).clicked() {
                                form.provider = index;
                            }
                        }
                    });
                });
                tech::field(ui, th, "Output folder", 110.0, |ui| {
                    widgets::text_field(ui, th, &mut form.output_dir, "Models", None, 180.0, false);
                    widgets::text_field(ui, th, &mut form.context_name, "Context name (optional)", None, 210.0, false);
                });
                tech::field(ui, th, "Overwrite", 110.0, |ui| {
                    widgets::switch(ui, th, &mut form.force);
                    widgets::text(ui, "Replace files that exist (--force)", widgets::small(), c.on_surface_variant);
                });
                let has_package = project.as_ref().is_some_and(|p| p.packages.iter().any(|x| x.id.eq_ignore_ascii_case(efcore::PROVIDERS[form.provider].1)));
                if !has_package {
                    widgets::text(ui, trf("{0} is not referenced by {1}: add it with Manage NuGet packages first.", &[efcore::PROVIDERS[form.provider].1, &name]), widgets::small(), c.warning);
                }
                answer = tech::ok_cancel(ui, th, "Scaffold", !form.connection.trim().is_empty());
                answer.is_none()
            });
            match answer {
                Some(true) => {
                    run = Some(Command::Scaffold { connection: form.connection.trim().to_string(), provider: efcore::PROVIDERS[form.provider].1.to_string(), output_dir: form.output_dir.trim().to_string(), context_name: form.context_name.trim().to_string(), force: form.force });
                }
                None if keep => window.scaffold = Some(form),
                _ => {}
            }
        }

        let project_path = window.project.clone();
        if open {
            self.tech.ef = Some(window);
        } else if let Some(cancel) = &window.cancel {
            cancel.cancel();
        }
        if install {
            self.install_ef_tool();
        }
        if let Some(path) = add_design {
            self.add_ef_design_package(&path);
        }
        if refresh && open {
            if let Some(window) = self.tech.ef.as_mut() {
                window.contexts = None;
                window.migrations = None;
            }
            self.ef_list_contexts();
        }
        if let Some(command) = run {
            if open && self.tech.ef.as_ref().is_some_and(|w| w.project == project_path) {
                self.ef_command(command, true);
            }
        }
    }
}
