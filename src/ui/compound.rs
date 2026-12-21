//! Run configurations beyond one project: compounds (Rider's "Compound": several
//! configurations started together, in order, with an optional delay; Stop stops them all)
//! and programs (any executable with arguments, e.g. a game engine). Their consoles share the
//! Run window, each line prefixed with the configuration's name.

use super::app::{App, Log, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::build::{self, OutputKind};
use crate::core::i18n::{tr, trf};
use crate::core::process::{self, CancelToken, ProcessSpec};
use crate::core::project::Project;
use crate::core::runconfig::{RunConfig, RunKind};
use egui::Ui;
use std::path::PathBuf;

/// The icon of a configuration that is not a project.
pub fn config_icon(config: &RunConfig) -> &'static str {
    match config.kind {
        RunKind::Compound => icons::PLAYLIST_PLAY,
        RunKind::Executable => icons::TERMINAL,
        RunKind::Project => icons::ERROR,
    }
}

impl App {
    /// Run: a compound or a program configuration (false for a project, run as before).
    pub(super) fn run_special(&mut self, config: &RunConfig) -> bool {
        match config.kind {
            // A MAUI app on an Android device or an iOS simulator.
            RunKind::Project => self.run_maui(),
            RunKind::Compound => {
                let members = self.run_configs.members_of(config);
                if members.is_empty() {
                    self.toast(trf("The compound \"{0}\" has no configuration to start: edit it.", &[&config.name]), None);
                } else {
                    let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
                    let intro = format!("Compound {}: {}", config.name, names.join(", "));
                    self.start_runs(members, config.delay_ms, intro);
                }
                true
            }
            RunKind::Executable => {
                self.start_runs(vec![config.clone()], 0, format!("Run configuration: {}", config.name));
                true
            }
        }
    }

    /// Debug: for a compound, the first project configuration is debugged and the others run
    /// (the debugger handles one session at a time). Returns the configuration to debug.
    pub(super) fn debug_target(&mut self, config: RunConfig) -> Option<RunConfig> {
        match config.kind {
            RunKind::Project => Some(config),
            RunKind::Executable => {
                self.toast("A program configuration cannot be debugged: it is run instead.", None);
                self.run_special(&config);
                None
            }
            RunKind::Compound => {
                let members = self.run_configs.members_of(&config);
                let Some(index) = members.iter().position(|m| m.kind == RunKind::Project) else {
                    self.run_special(&config);
                    return None;
                };
                let mut others = members.clone();
                let debugged = others.remove(index);
                if !others.is_empty() {
                    let names: Vec<&str> = others.iter().map(|m| m.name.as_str()).collect();
                    let intro = format!("Compound {}: {} is debugged; {} run without the debugger", config.name, debugged.name, names.join(", "));
                    self.start_runs(others, config.delay_ms, intro);
                }
                Some(debugged)
            }
        }
    }

    /// Starts configurations one after the other (`delay_ms` apart), each on its own thread,
    /// with one Stop for all. Their output goes to the Run window with a `[name]` prefix.
    fn start_runs(&mut self, members: Vec<RunConfig>, delay_ms: u64, intro: String) {
        let Some(solution) = self.solution.clone() else { return };
        if self.run_cancel.is_some() {
            self.toast("Something is already running: stop it first.", None);
            return;
        }
        let needs_sdk = members.iter().any(|m| m.kind == RunKind::Project && solution.projects.iter().any(|p| p.path == m.project && p.is_dotnet()));
        if needs_sdk && self.env.active().is_none() {
            self.error(crate::core::sdk::NO_SDK);
            return;
        }
        self.save_all();
        self.run_log.clear();
        self.show_tool(Tool::Run);
        self.run_log.push((intro, OutputKind::Info));
        let master = CancelToken::new();
        self.run_cancel = Some(master.clone());
        let env = self.env.clone();
        let paths = self.paths.clone();
        let configuration = self.configuration.clone();
        let projects = solution.projects.clone();
        let prefixed = members.len() > 1;
        self.spawn_or(|e| Msg::RunFinished(Err(e)), move |tx, ctx| {
            let mut handles = Vec::new();
            let mut tokens: Vec<CancelToken> = Vec::new();
            for (index, member) in members.into_iter().enumerate() {
                if index > 0 && delay_ms > 0 {
                    let until = std::time::Instant::now() + std::time::Duration::from_millis(delay_ms);
                    while std::time::Instant::now() < until && !master.is_cancelled() {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
                if master.is_cancelled() {
                    break;
                }
                let token = CancelToken::new();
                tokens.push(token.clone());
                let prefix = if prefixed { format!("[{}] ", member.name) } else { String::new() };
                let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
                let output = move |line: String, kind: OutputKind| {
                    let _ = line_tx.send(Msg::Output(Log::Run, format!("{prefix}{line}"), kind));
                    line_ctx.request_repaint();
                };
                let (env, paths, configuration, projects) = (env.clone(), paths.clone(), configuration.clone(), projects.clone());
                let name = member.name.clone();
                handles.push((name, std::thread::spawn(move || run_member(&env, &paths, &projects, &member, &configuration, &token, output))));
            }
            // One Stop for all of them.
            while !handles.iter().all(|(_, h)| h.is_finished()) {
                if master.is_cancelled() {
                    for token in &tokens {
                        token.cancel();
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let mut errors = Vec::new();
            let mut code = Some(0);
            for (name, handle) in handles {
                match handle.join() {
                    Ok(Ok(Some(0))) => {}
                    Ok(Ok(Some(c))) => code = code.filter(|v| *v != 0).or(Some(c)),
                    Ok(Ok(None)) => code = None,
                    Ok(Err(error)) => errors.push(format!("{name}: {error}")),
                    Err(_) => errors.push(trf("{0}: the run stopped unexpectedly", &[&name])),
                }
            }
            let result = if errors.is_empty() { Ok(if master.is_cancelled() { None } else { code }) } else { Err(errors.join("\n")) };
            let _ = tx.send(Msg::RunFinished(result));
        });
    }
}

/// Runs one configuration to its end (blocking).
fn run_member(env: &crate::core::sdk::DotnetEnv, paths: &crate::core::paths::WorkspacePaths, projects: &[Project], config: &RunConfig, configuration: &str, cancel: &CancelToken, output: impl Fn(String, OutputKind) + Send + Sync + 'static) -> Result<Option<i32>, String> {
    match config.kind {
        RunKind::Project => {
            let project = projects.iter().find(|p| p.path == config.project).ok_or_else(|| trf("{0} is not in the solution.", &[&config.project.display().to_string()]))?;
            let launch = config.resolve();
            if project.is_dotnet() { build::run_project(env, project, configuration, &launch, cancel, output) } else { build::run_native_project(paths, project, configuration, &launch, cancel, output) }
        }
        RunKind::Executable => {
            let program = PathBuf::from(config.program.trim());
            if config.program.trim().is_empty() {
                return Err(tr("No program is set: edit the run configuration.").into());
            }
            let working = if config.working_directory.trim().is_empty() { std::env::current_dir().unwrap_or_default() } else { PathBuf::from(config.working_directory.trim()) };
            let mut env_vars = crate::core::toolchain::environment(paths);
            env_vars.extend(config.environment.iter().cloned());
            let spec = ProcessSpec { program, args: crate::core::runconfig::split_arguments(&config.arguments), cwd: Some(working), env: env_vars };
            let output = std::sync::Arc::new(output);
            output(spec.display(), OutputKind::Command);
            let line_output = output.clone();
            let code = process::run(&spec, cancel, move |line, is_error| line_output(line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard }))?;
            match code {
                None => output("Process stopped.".into(), OutputKind::Info),
                Some(0) => output("Process finished with exit code 0.".into(), OutputKind::Success),
                Some(c) => output(format!("Process finished with exit code {c}."), OutputKind::Error),
            }
            Ok(code)
        }
        RunKind::Compound => Err(tr("Compounds cannot contain compounds.").into()),
    }
}

/// The right side of the run configurations dialog for a compound or a program.
pub fn special_editor(ui: &mut Ui, th: &Theme, config: &mut RunConfig, others: &[(String, &'static str)], label_width: f32, field_width: f32) {
    let c = th.c;
    match config.kind {
        RunKind::Compound => {
            super::tech::field(ui, th, "Starts", label_width, |ui| {
                widgets::text(ui, "These configurations, in this order (Stop stops them all)", widgets::small(), c.on_surface_variant);
            });
            let mut move_up: Option<usize> = None;
            let mut remove: Option<usize> = None;
            for (index, name) in config.members.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.add_space(label_width);
                    let glyph = others.iter().find(|(n, _)| n == name).map(|(_, g)| *g).unwrap_or(icons::ERROR);
                    widgets::icon(ui, glyph, 16.0, c.primary);
                    widgets::text(ui, format!("{}. {name}", index + 1), widgets::body(), if others.iter().any(|(n, _)| n == name) { c.on_surface } else { c.error });
                    if index > 0 && widgets::icon_button(ui, th, icons::ARROW_UPWARD, "Start it earlier").clicked() {
                        move_up = Some(index);
                    }
                    if widgets::icon_button(ui, th, icons::CLOSE, "Remove from the compound").clicked() {
                        remove = Some(index);
                    }
                });
            }
            if let Some(index) = move_up {
                config.members.swap(index - 1, index);
            }
            if let Some(index) = remove {
                config.members.remove(index);
            }
            let available: Vec<&(String, &'static str)> = others.iter().filter(|(n, _)| !config.members.contains(n)).collect();
            ui.horizontal(|ui| {
                ui.add_space(label_width);
                egui::ComboBox::from_id_salt("compound-add").width(field_width.min(260.0)).selected_text(tr("Add a configuration…")).show_ui(ui, |ui| {
                    for (name, glyph) in &available {
                        let icon = egui::RichText::new(glyph.to_string()).font(widgets::icon_font(15.0)).color(c.primary);
                        if ui.selectable_label(false, (icon, egui::RichText::new(name).font(widgets::body()))).clicked() {
                            config.members.push(name.clone());
                        }
                    }
                    if available.is_empty() {
                        widgets::text(ui, "Every configuration is in it.", widgets::small(), c.outline);
                    }
                });
            });
            super::tech::field(ui, th, "Delay between", label_width, |ui| {
                let mut seconds = config.delay_ms as f32 / 1000.0;
                if ui.add(egui::DragValue::new(&mut seconds).range(0.0..=120.0).speed(0.1).suffix(" s")).changed() {
                    config.delay_ms = (seconds * 1000.0).round() as u64;
                }
                widgets::text(ui, "before starting the next one", widgets::small(), c.on_surface_variant);
            });
            ui.horizontal(|ui| {
                ui.add_space(label_width);
                widgets::icon(ui, icons::INFO, 15.0, c.outline);
                ui.add(egui::Label::new(egui::RichText::new(tr("Debug debugs the first project configuration and runs the others without the debugger: the debugger handles one session at a time.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            });
        }
        RunKind::Executable => {
            super::tech::field(ui, th, "Program", label_width, |ui| {
                widgets::text_field(ui, th, &mut config.program, "Path of the executable", None, field_width - 44.0, false);
                if widgets::icon_button(ui, th, icons::FOLDER_OPEN, "Choose the program").clicked() {
                    if let Some(file) = rfd::FileDialog::new().set_title(tr("Choose the program")).pick_file() {
                        config.program = file.to_string_lossy().to_string();
                    }
                }
            });
            super::tech::field(ui, th, "Arguments", label_width, |ui| {
                widgets::text_field(ui, th, &mut config.arguments, "--path \"my project\"", None, field_width, false);
            });
            super::tech::field(ui, th, "Working directory", label_width, |ui| {
                widgets::text_field(ui, th, &mut config.working_directory, "The IDE's folder", None, field_width, false);
            });
        }
        RunKind::Project => {}
    }
}
