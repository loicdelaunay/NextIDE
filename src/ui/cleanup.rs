//! The "Code cleanup" dialog, as in Rider: a profile (built-in or the user's own steps) run on
//! the current file, the item selected in the explorer, or the solution. A file goes through
//! the language server (organize usings, formatter) and, for the steps only `dotnet format`
//! does, `dotnet format --include <file>`; folders, projects and the solution through
//! `dotnet format`, `cargo fmt` or `gofmt`, off the UI thread, with the output in the Tools
//! log; open files changed on disk are reloaded. "Run code cleanup on save" runs a profile's
//! editor steps before each save.

use super::app::{App, Log, Msg};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::build::OutputKind;
use crate::core::cleanup::{self, Profile, Scope, Step};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::lsp;
use crate::core::syntax::Language;
use egui::{Key, Ui};
use serde_json::json;
use std::path::{Path, PathBuf};

pub struct CleanupDialog {
    pub scopes: Vec<Scope>,
    pub scope: usize,
    pub profiles: Vec<Profile>,
    pub profile: usize,
    pub new_name: String,
}

/// A file being cleaned up through the language server, step by step.
#[derive(Clone)]
struct FileJob {
    path: PathBuf,
    profile: Profile,
    /// 0 organize imports, 1 format, 2 write and run what is left with `dotnet format`.
    stage: u8,
    /// On save: only the editor steps, then the file is written.
    on_save: bool,
    /// The server had no "organize imports" action: `dotnet format` removes the unnecessary
    /// usings instead (C#).
    organize_with_tool: bool,
}

impl App {
    fn cleanup_profiles(&self) -> Vec<Profile> {
        cleanup::profiles(&self.db.setting_or(keys::CLEANUP_PROFILES, ""))
    }

    pub(super) fn open_cleanup_dialog(&mut self) {
        let Some(solution) = self.solution.clone() else {
            self.toast("Open a solution or a folder first.", None);
            return;
        };
        let mut scopes = Vec::new();
        if let Some(doc) = self.docs.get(self.active).filter(|d| d.media.is_none() && !d.read_only) {
            scopes.push(Scope::File(doc.path.clone()));
        }
        if let Some(selected) = self.explorer.selected.clone() {
            let scope = if crate::core::project::is_project_file(&selected) {
                Scope::Project(selected)
            } else if selected.is_dir() {
                match solution.projects.iter().find(|p| crate::core::paths::same_path(p.dir(), &selected)) {
                    Some(project) => Scope::Project(project.path.clone()),
                    None => Scope::Folder(selected),
                }
            } else {
                Scope::File(selected)
            };
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        scopes.push(Scope::Solution);
        let profiles = self.cleanup_profiles();
        let last = self.db.setting_or(keys::CLEANUP_LAST_PROFILE, "Reformat & organize usings");
        let profile = profiles.iter().position(|p| p.name == last).unwrap_or(1.min(profiles.len() - 1));
        self.analysis.cleanup = Some(CleanupDialog { scopes, scope: 0, profiles, profile, new_name: String::new() });
    }

    /// Before a save (Settings > Inspections): the editor steps of the chosen profile, then the
    /// file is written. False when nothing runs (the save goes on as usual).
    pub(super) fn cleanup_on_save(&mut self, index: usize) -> bool {
        let name = self.db.setting_or(keys::CLEANUP_ON_SAVE, "");
        if name.is_empty() || self.analysis.cleanup_saving.is_some() {
            return false;
        }
        let Some(profile) = self.cleanup_profiles().into_iter().find(|p| p.name == name) else { return false };
        let Some(doc) = self.docs.get(index).filter(|d| !d.read_only && d.media.is_none()) else { return false };
        if !self.server_kind(index).is_some_and(|k| self.server_ready(k)) || !(profile.has(Step::Format) || profile.has(Step::OrganizeImports)) {
            return false;
        }
        let path = doc.path.clone();
        self.analysis.cleanup_saving = Some(path.clone());
        self.cleanup_file_step(FileJob { path, profile, stage: 0, on_save: true, organize_with_tool: false });
        true
    }

    fn run_cleanup(&mut self, profile: Profile, scope: Scope) {
        self.db.set_setting(keys::CLEANUP_LAST_PROFILE, &profile.name);
        match scope {
            Scope::File(path) => {
                if !self.open_file(&path) {
                    return;
                }
                self.cleanup_file_step(FileJob { path, profile, stage: 0, on_save: false, organize_with_tool: false });
            }
            other => self.cleanup_with_tools(profile, other),
        }
    }

    /// One step of a file's cleanup; each language server answer runs the next.
    fn cleanup_file_step(&mut self, mut job: FileJob) {
        let Some(index) = self.doc_index(&job.path) else {
            self.analysis.cleanup_saving = None;
            return;
        };
        let kind = self.server_kind(index).filter(|k| self.server_ready(*k));
        match (job.stage, kind) {
            (0, Some(kind)) if job.profile.has(Step::OrganizeImports) => {
                self.sync_doc(index);
                let doc = &self.docs[index];
                let end = Self::lsp_position(doc, doc.buffer.len_chars());
                let params = json!({
                    "textDocument": { "uri": lsp::path_to_uri(&job.path) },
                    "range": { "start": { "line": 0, "character": 0 }, "end": { "line": end.line, "character": end.character } },
                    "context": { "diagnostics": [], "only": ["source.organizeImports"], "triggerKind": 1 },
                });
                let Some(client) = self.client(kind) else { return };
                let id = client.request("textDocument/codeAction", params);
                job.stage = 1;
                self.lsp_then(
                    kind,
                    id,
                    Box::new(move |app: &mut App, result| {
                        let action = result.ok().map(|v| lsp::parse_code_actions(&v)).unwrap_or_default().into_iter().find(|a| a.kind.starts_with("source.organizeImports"));
                        match action {
                            Some(action) if action.raw.get("edit").is_none() && action.raw.get("data").is_some() => {
                                let Some(client) = app.client(kind) else { return };
                                let id = client.resolve_code_action(&action.raw);
                                app.lsp_then(
                                    kind,
                                    id,
                                    Box::new(move |app: &mut App, resolved| {
                                        if let Ok(resolved) = resolved {
                                            app.run_code_action(kind, &resolved, tr("Organize usings"));
                                        }
                                        app.cleanup_file_step(job);
                                    }),
                                );
                            }
                            Some(action) => {
                                app.run_code_action(kind, &action.raw, tr("Organize usings"));
                                app.cleanup_file_step(job);
                            }
                            None => {
                                let mut job = job;
                                job.organize_with_tool = true;
                                app.cleanup_file_step(job);
                            }
                        }
                    }),
                );
            }
            (0, _) => {
                job.stage = 1;
                self.cleanup_file_step(job);
            }
            (1, Some(kind)) if job.profile.has(Step::Format) => {
                self.sync_doc(index);
                let doc = &self.docs[index];
                let size = if doc.indent == "\t" { doc.config.tab_width() } else { doc.indent.len() };
                let Some(client) = self.client(kind) else { return };
                let id = client.formatting(&doc.path, size, doc.indent != "\t", doc.config.trim_trailing_whitespace == Some(true), doc.config.insert_final_newline == Some(true));
                let version = doc.buffer.version;
                job.stage = 2;
                self.lsp_then(
                    kind,
                    id,
                    Box::new(move |app: &mut App, result| {
                        if let (Ok(value), Some(index)) = (result, app.doc_index(&job.path)) {
                            let edits = lsp::parse_text_edits(&value);
                            let doc = &mut app.docs[index];
                            if doc.buffer.version == version && !edits.is_empty() {
                                let before = doc.sel;
                                let (line, column) = doc.buffer.line_col(before.head);
                                doc.buffer.begin(before);
                                lsp::apply_text_edits(&mut doc.buffer, &edits);
                                let caret = doc.buffer.char_at(line, column);
                                doc.buffer.commit(crate::core::buffer::Selection::caret(caret), false);
                                doc.sel = crate::core::buffer::Selection::caret(caret);
                            }
                        }
                        app.cleanup_file_step(job);
                    }),
                );
            }
            (1, _) => {
                job.stage = 2;
                self.cleanup_file_step(job);
            }
            _ => {
                self.write_doc(index);
                self.analysis.cleanup_saving = None;
                if job.on_save {
                    return;
                }
                // What the language server could not do: `dotnet format` on this file.
                let csharp = self.docs[index].language == Language::CSharp;
                let mut rest = job.profile.clone();
                rest.steps.retain(|s| s.needs_dotnet_format() || kind.is_none() || (*s == Step::OrganizeImports && job.organize_with_tool));
                if csharp && !rest.steps.is_empty() {
                    let project = self.solution.as_ref().and_then(|s| s.project_for_file(&job.path)).map(|p| p.path.clone());
                    match project {
                        Some(project) => {
                            let commands = cleanup::dotnet_format(&rest, &project, std::slice::from_ref(&job.path));
                            self.run_cleanup_commands(commands, vec![job.path.clone()], trf("Code cleanup of {0}", &[&self.docs[index].name]));
                        }
                        None => self.toast("dotnet format needs the file's project: only the editor steps ran.", None),
                    }
                } else if kind.is_none() && !csharp {
                    self.toast("No language server for this file: nothing to clean up.", None);
                } else {
                    self.toast(trf("“{0}” done on {1}.", &[tr(&job.profile.name), &self.docs[index].name]), None);
                }
            }
        }
    }

    /// Folders, projects and the solution: `dotnet format` for .NET projects, `cargo fmt` and
    /// `gofmt` for Rust and Go ones.
    fn cleanup_with_tools(&mut self, profile: Profile, scope: Scope) {
        let Some(solution) = self.solution.clone() else { return };
        self.save_all();
        let (projects, include, files_root): (Vec<&crate::core::project::Project>, Vec<PathBuf>, PathBuf) = match &scope {
            Scope::Project(path) => (solution.projects.iter().filter(|p| crate::core::paths::same_path(&p.path, path)).collect(), Vec::new(), path.parent().map(Path::to_path_buf).unwrap_or_default()),
            Scope::Folder(folder) => {
                let owner: Vec<_> = solution.project_for_file(&folder.join("x")).into_iter().collect();
                (owner, vec![folder.clone()], folder.clone())
            }
            _ => (solution.projects.iter().collect(), Vec::new(), solution.root.clone()),
        };
        let mut commands = Vec::new();
        let dotnet: Vec<&&crate::core::project::Project> = projects.iter().filter(|p| p.is_dotnet()).collect();
        if !dotnet.is_empty() {
            if matches!(scope, Scope::Solution) && crate::core::project::is_solution_file(&solution.path) && dotnet.len() > 1 {
                commands.extend(cleanup::dotnet_format(&profile, &solution.path, &[]));
            } else {
                for project in &dotnet {
                    commands.extend(cleanup::dotnet_format(&profile, &project.path, &include));
                }
            }
        }
        for project in projects.iter().filter(|p| !p.is_dotnet()) {
            if let Some(command) = cleanup::native_format(&profile, &project.path, &include) {
                commands.push(command);
            }
        }
        if commands.is_empty() {
            self.toast(trf("“{0}” has nothing to run on {1} (dotnet format, cargo fmt and gofmt cover .NET, Rust and Go projects).", &[tr(&profile.name), &scope_label(&scope, &solution.root)]), None);
            return;
        }
        let files: Vec<PathBuf> = crate::core::index::source_files(&files_root).into_iter().filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("cs" | "rs" | "go" | "vb"))).take(20_000).collect();
        self.run_cleanup_commands(commands, files, trf("Code cleanup ({0}) of {1}", &[tr(&profile.name), &scope_label(&scope, &solution.root)]));
    }

    /// Runs the commands one after the other off the UI thread (output in the Tools log), then
    /// reloads the open files they changed.
    fn run_cleanup_commands(&mut self, commands: Vec<cleanup::Command>, watched: Vec<PathBuf>, title: String) {
        if self.analysis.cleanup_running {
            self.toast("A code cleanup is already running.", None);
            return;
        }
        self.analysis.cleanup_running = true;
        self.show_tool(super::app::Tool::Tools);
        self.tools_log.push((format!("— {title} —"), OutputKind::Command));
        let env = self.env.clone();
        self.spawn(move |tx, ctx| {
            let before: Vec<(PathBuf, String)> = watched.iter().filter_map(|p| std::fs::read_to_string(p).ok().map(|t| (p.clone(), t))).collect();
            let mut failed = None;
            for command in commands {
                let spec = if command.program == "dotnet" {
                    let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
                    match env.dotnet(&args, Some(&command.cwd)) {
                        Ok(spec) => spec,
                        Err(error) => {
                            failed = Some(error);
                            break;
                        }
                    }
                } else {
                    crate::core::process::ProcessSpec { program: PathBuf::from(&command.program), args: command.args.clone(), cwd: Some(command.cwd.clone()), env: Default::default() }
                };
                let _ = tx.send(Msg::Output(Log::Tools, format!("$ {}", spec.display()), OutputKind::Command));
                let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
                let result = crate::core::process::run(&spec, &crate::core::process::CancelToken::new(), move |line, is_error| {
                    let _ = line_tx.send(Msg::Output(Log::Tools, line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard }));
                    line_ctx.request_repaint();
                });
                match result {
                    Ok(Some(0)) => {}
                    Ok(Some(code)) => {
                        failed = Some(trf("{0} exited with code {1}", &[&command.program, &code.to_string()]));
                        break;
                    }
                    Ok(None) => break,
                    Err(error) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            let changed: Vec<(PathBuf, String)> = cleanup::changed_files(&before).into_iter().filter_map(|p| before.iter().find(|(b, _)| *b == p).cloned()).collect();
            let _ = tx.send(Msg::Analysis(Box::new(move |app: &mut App| app.cleanup_finished(title, changed, failed))));
        });
    }

    fn cleanup_finished(&mut self, title: String, before: Vec<(PathBuf, String)>, failed: Option<String>) {
        self.analysis.cleanup_running = false;
        let changed: Vec<PathBuf> = before.iter().map(|(p, _)| p.clone()).collect();
        // One refactoring Ctrl+Z undoes: the open tabs reloaded as a step, the others on disk.
        let (mut tabs, mut disk) = (Vec::new(), Vec::new());
        for (path, old) in &before {
            let Ok(raw) = std::fs::read_to_string(path) else { continue };
            match self.doc_index(path) {
                Some(index) if !self.docs[index].buffer.is_modified() => {
                    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw).replace("\r\n", "\n");
                    let previous = self.docs[index].buffer.text();
                    self.replace_doc_text(index, &text);
                    self.docs[index].buffer.mark_saved();
                    tabs.push((path.clone(), previous));
                    // Undone in the tab, the file on disk follows it.
                    disk.push((path.clone(), Some(old.clone()), Some(raw)));
                }
                Some(_) => {}
                None => disk.push((path.clone(), Some(old.clone()), Some(raw))),
            }
        }
        self.journal_changes(&title, tabs, disk);
        if !changed.is_empty() {
            self.files_changed(&changed);
        }
        let summary = trf("{0}: {1} file(s) changed.", &[&title, &changed.len().to_string()]);
        self.tools_log.push((summary.clone(), if failed.is_some() { OutputKind::Error } else { OutputKind::Success }));
        match failed {
            Some(error) => self.error(trf("{0} failed: {1} (see the Tools log)", &[&title, &error])),
            None => self.toast(summary, None),
        }
    }

    pub(super) fn cleanup_dialog_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(dialog) = self.analysis.cleanup.as_mut() else { return };
        let c = th.c;
        let root = self.solution.as_ref().map(|s| s.root.clone()).unwrap_or_default();
        let mut run = false;
        let mut close = false;
        let mut save_profiles = false;
        egui::Modal::new(egui::Id::unique("nextide-code-cleanup")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
            ui.set_width(560.0);
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::CLEANING_SERVICES, 20.0, c.primary);
                widgets::text(ui, "Code cleanup", widgets::title(), c.on_surface);
            });
            ui.add_space(6.0);
            widgets::text(ui, "Scope", widgets::label(), c.on_surface);
            for (index, scope) in dialog.scopes.iter().enumerate() {
                ui.radio_value(&mut dialog.scope, index, scope_label(scope, &root));
            }
            ui.add_space(6.0);
            widgets::text(ui, "Profile", widgets::label(), c.on_surface);
            ui.horizontal_wrapped(|ui| {
                for (index, profile) in dialog.profiles.iter().enumerate() {
                    if widgets::chip(ui, th, if profile.builtin { None } else { Some(icons::PERSON) }, &profile.name, dialog.profile == index).clicked() {
                        dialog.profile = index;
                    }
                }
            });
            ui.add_space(4.0);
            let profile = &mut dialog.profiles[dialog.profile];
            let editable = !profile.builtin;
            for step in Step::ALL {
                let mut on = profile.has(step);
                ui.horizontal(|ui| {
                    let response = ui.add_enabled(editable, egui::Checkbox::new(&mut on, tr(step.title())));
                    if response.changed() {
                        if on {
                            profile.steps.push(step);
                        } else {
                            profile.steps.retain(|s| *s != step);
                        }
                        save_profiles = true;
                    }
                });
                ui.add(egui::Label::new(egui::RichText::new(tr(step.detail())).font(widgets::small()).color(c.outline)).wrap());
            }
            ui.horizontal(|ui| {
                widgets::text(ui, "Severity of the fixes (dotnet format)", widgets::small(), c.on_surface_variant);
                for severity in ["info", "warn", "error"] {
                    if ui.add_enabled(editable, egui::RadioButton::new(profile.severity == severity, severity)).clicked() {
                        profile.severity = severity.to_string();
                        save_profiles = true;
                    }
                }
            });
            if !editable {
                widgets::text(ui, "Built-in profile: make your own below to choose the steps.", widgets::small(), c.outline);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                widgets::text_field(ui, th, &mut dialog.new_name, "New profile name", Some(icons::ADD), 220.0, false);
                let name = dialog.new_name.trim().to_string();
                let valid = !name.is_empty() && !dialog.profiles.iter().any(|p| p.name == name);
                if ui.add_enabled_ui(valid, |ui| widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::ADD), "Create from this one")).inner.clicked() {
                    let mut copy = dialog.profiles[dialog.profile].clone();
                    copy.name = name;
                    copy.builtin = false;
                    dialog.profiles.push(copy);
                    dialog.profile = dialog.profiles.len() - 1;
                    dialog.new_name.clear();
                    save_profiles = true;
                }
                if editable && widgets::button(ui, th, widgets::Btn::Text, Some(icons::DELETE), "Delete").clicked() {
                    dialog.profiles.remove(dialog.profile);
                    dialog.profile = 0;
                    save_profiles = true;
                }
            });
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy = self.analysis.cleanup_running;
                let enter = ui.input(|i| i.key_pressed(Key::Enter)) && !ui.memory(|m| m.focused().is_some());
                if ui.add_enabled_ui(!busy, |ui| widgets::button(ui, th, widgets::Btn::Filled, Some(icons::CLEANING_SERVICES), "Run")).inner.clicked() || (enter && !busy) {
                    run = true;
                }
                if widgets::button(ui, th, widgets::Btn::Text, None, "Close").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    close = true;
                }
                if busy {
                    ui.spinner();
                    widgets::text(ui, "A cleanup is running…", widgets::small(), c.outline);
                }
            });
        });
        if save_profiles {
            if let Some(dialog) = self.analysis.cleanup.as_ref() {
                self.db.set_setting(keys::CLEANUP_PROFILES, &cleanup::save_user_profiles(&dialog.profiles));
            }
        }
        if run {
            if let Some(dialog) = self.analysis.cleanup.take() {
                let profile = dialog.profiles[dialog.profile].clone();
                let scope = dialog.scopes[dialog.scope].clone();
                self.run_cleanup(profile, scope);
            }
        } else if close {
            self.analysis.cleanup = None;
        }
    }
}

/// A scope's label in the interface language (`Scope::label` writes it in English).
fn scope_label(scope: &Scope, root: &Path) -> String {
    let label = scope.label(root);
    let (template, prefix) = match scope {
        Scope::File(_) => ("File {0}", "File "),
        Scope::Folder(_) => ("Folder {0}", "Folder "),
        Scope::Project(_) => ("Project {0}", "Project "),
        Scope::Solution => return tr("The whole solution").to_string(),
    };
    trf(template, &[label.strip_prefix(prefix).unwrap_or(&label)])
}
