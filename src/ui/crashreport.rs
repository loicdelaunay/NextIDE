//! When NextIDE crashes: the watchdog started with it (`NextIDE --watchdog <pid>`, a process
//! that only waits) sees it end without removing its record of `runs/`, and shows a window
//! with what happened (the exit code, the panics of `crash.log`), a way back to an earlier
//! version (downloaded from GitHub, verified, put in place) and a restart. The window is drawn
//! with OpenGL: the crash may come from the other renderer.

use crate::core::crash::{self, Run};
use crate::core::db::{Database, keys};
use crate::core::i18n::{self, Choice, Language, tr, trf};
use crate::core::paths::WorkspacePaths;
use crate::core::process::CancelToken;
use crate::core::sdk::InstallProgress;
use crate::core::update::{self, Release};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Starts the watchdog of this NextIDE.
pub fn spawn_watchdog() {
    let Ok(executable) = std::env::current_exe() else { return };
    let mut command = std::process::Command::new(executable);
    command.args(["--watchdog", &std::process::id().to_string()]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::core::process::hide_console(&mut command);
    let _ = command.spawn();
}

/// `NextIDE --watchdog <pid>`: waits for that NextIDE to end; when it crashed, the report.
pub fn run_watchdog(paths: WorkspacePaths, pid: u32) -> eframe::Result {
    let executable = std::env::current_exe().ok();
    let exit = crash::wait_for_exit(pid);
    let record = crash::record_of(&paths.root, pid);
    let Some(run) = crash::read(&record) else { return Ok(()) }; // it quit normally
    let _ = std::fs::remove_file(&record);
    // Ended from the task manager (exit code 1): not a crash.
    if exit.is_some_and(|code| !crash::is_crash_code(code)) {
        return Ok(());
    }
    let db = Database::open(&paths.database).ok();
    let choice = Choice::from_id(&db.as_ref().map(|db| db.setting_or(keys::UI_LANGUAGE, "system")).unwrap_or_default());
    i18n::set_language(match choice {
        Choice::English => Language::English,
        Choice::French => Language::French,
        Choice::System => i18n::system_language().unwrap_or(Language::English),
    });
    let report = Report::new(&paths, run, exit, executable, db);
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title(tr("NextIDE stopped"))
            .with_app_id("nextide-crash")
            .with_inner_size([700.0, 600.0])
            .with_min_inner_size([520.0, 420.0])
            .with_icon(Arc::new(eframe::icon_data::from_png_bytes(super::theme::LOGO_PNG).unwrap_or_default())),
        ..Default::default()
    };
    eframe::run_native("NextIDE crash report", options, Box::new(move |_| Ok(Box::new(report) as Box<dyn eframe::App>)))
}

/// The text of the report: the version, what the exit code means, the panics of the run.
fn details(run: &Run, exit: Option<u32>, panics: &str) -> String {
    let mut text = format!("NextIDE {} — {} {}\n", run.version, std::env::consts::OS, std::env::consts::ARCH);
    if let Some(code) = exit {
        text.push_str(&format!("Exit code: 0x{code:08X} ({})\n", crash::describe_code(code)));
    }
    if panics.is_empty() {
        text.push_str("No Rust panic was written in logs/crash.log");
        // An exception code: native code crashed (a driver, a system library, NextIDE's own).
        text.push_str(if exit.is_some() { ": the crash happened in native code (a driver, a system library, or NextIDE's own).\n" } else { ".\n" });
    } else {
        text.push('\n');
        text.push_str(panics);
    }
    text
}

enum Versions {
    NotAsked,
    Loading,
    Loaded(Result<Vec<Release>, String>),
}

enum Install {
    Idle,
    Running(String, f32),
    Done(String),
    Failed(String),
}

struct Report {
    run: Run,
    cause: String,
    details: String,
    executable: Option<PathBuf>,
    db: Option<Database>,
    versions: Arc<Mutex<Versions>>,
    install: Arc<Mutex<Install>>,
}

impl Report {
    fn new(paths: &WorkspacePaths, run: Run, exit: Option<u32>, executable: Option<PathBuf>, db: Option<Database>) -> Self {
        let panics = crash::panics_since(&paths.logs.join("crash.log"), run.started);
        let cause = match (exit, panics.is_empty()) {
            (_, false) => tr("An internal error stopped it (details below).").to_string(),
            (Some(code), true) => trf("It ended with the code 0x{0} ({1}).", &[&format!("{code:08X}"), crash::describe_code(code)]),
            (None, true) => tr("It ended without quitting normally.").to_string(),
        };
        let details = details(&run, exit, &panics);
        Report { run, cause, details, executable, db, versions: Arc::new(Mutex::new(Versions::NotAsked)), install: Arc::new(Mutex::new(Install::Idle)) }
    }

    fn load_versions(&self, ctx: &egui::Context) {
        *self.versions.lock().unwrap_or_else(|p| p.into_inner()) = Versions::Loading;
        let (versions, ctx) = (self.versions.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = update::releases();
            *versions.lock().unwrap_or_else(|p| p.into_inner()) = Versions::Loaded(result);
            ctx.request_repaint();
        });
    }

    fn install(&self, release: Release, ctx: &egui::Context) {
        let Some(executable) = self.executable.clone() else { return };
        *self.install.lock().unwrap_or_else(|p| p.into_inner()) = Install::Running(release.version.clone(), 0.0);
        // The version left is not offered again by the updates (a later one will be).
        if let Some(db) = &self.db {
            db.set_setting(keys::UPDATE_SKIP, &update::skipped_after_switch(&self.run.version, &release.version).unwrap_or_default());
        }
        let (install, ctx) = (self.install.clone(), ctx.clone());
        std::thread::spawn(move || {
            let version = release.version.clone();
            let (progress_state, progress_ctx, progress_version) = (install.clone(), ctx.clone(), version.clone());
            let result = update::install(&release, &executable, &CancelToken::new(), &move |progress| {
                let fraction = match progress {
                    InstallProgress::Downloading { done, total } if total > 0 => done as f32 / total as f32,
                    InstallProgress::Downloading { .. } => 0.0,
                    _ => 1.0,
                };
                *progress_state.lock().unwrap_or_else(|p| p.into_inner()) = Install::Running(progress_version.clone(), fraction);
                progress_ctx.request_repaint();
            });
            *install.lock().unwrap_or_else(|p| p.into_inner()) = match result {
                Ok(()) => Install::Done(version),
                Err(error) => Install::Failed(error),
            };
            ctx.request_repaint();
        });
    }

    fn restart(&self, ctx: &egui::Context) {
        if let Some(executable) = &self.executable {
            let _ = std::process::Command::new(executable).spawn();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

impl eframe::App for Report {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let error_color = egui::Color32::from_rgb(0xff, 0xb4, 0xab);
        egui::CentralPanel::default().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.add_space(6.0);
            ui.label(egui::RichText::new(trf("NextIDE {0} stopped unexpectedly", &[&self.run.version])).size(20.0).strong().color(error_color));
            ui.label(&self.cause);
            egui::CollapsingHeader::new(tr("Details")).default_open(true).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(170.0).show(ui, |ui| {
                    let mut text = self.details.as_str();
                    ui.add(egui::TextEdit::multiline(&mut text).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
                });
                if ui.button(tr("Copy the details")).clicked() {
                    ctx.copy_text(self.details.clone());
                }
            });
            ui.separator();
            ui.label(egui::RichText::new(tr("Go back to an earlier version")).size(16.0).strong());
            ui.label(tr("Installs the chosen version in place of this one (downloaded from GitHub, checked). The version left is no longer offered by the updates; a later one will be."));
            let installing = matches!(*self.install.lock().unwrap_or_else(|p| p.into_inner()), Install::Running(..));
            let mut chosen: Option<Release> = None;
            let mut load = false;
            match &*self.versions.lock().unwrap_or_else(|p| p.into_inner()) {
                Versions::NotAsked => load = ui.button(tr("Show the versions")).clicked(),
                Versions::Loading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr("Asking GitHub for the versions…"));
                    });
                }
                Versions::Loaded(Err(error)) => {
                    ui.colored_label(error_color, error);
                    ui.hyperlink_to(tr("Open the releases page"), format!("https://github.com/{}/releases", update::REPOSITORY));
                }
                Versions::Loaded(Ok(list)) => {
                    egui::ScrollArea::vertical().id_salt("versions").max_height(150.0).show(ui, |ui| {
                        for release in list.iter().take(15) {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&release.version).monospace().strong());
                                ui.label(egui::RichText::new(&release.published).weak());
                                if release.version == self.run.version {
                                    ui.label(egui::RichText::new(tr("the version that stopped")).weak());
                                } else if ui.add_enabled(!installing, egui::Button::new(tr("Install"))).clicked() {
                                    chosen = Some(release.clone());
                                }
                            });
                        }
                    });
                }
            }
            if load {
                self.load_versions(&ctx);
            }
            if let Some(release) = chosen {
                self.install(release, &ctx);
            }
            match &*self.install.lock().unwrap_or_else(|p| p.into_inner()) {
                Install::Idle => {}
                Install::Running(version, fraction) => {
                    ui.add(egui::ProgressBar::new(*fraction).text(trf("Installing NextIDE {0}…", &[version])));
                }
                Install::Done(version) => {
                    ui.colored_label(egui::Color32::from_rgb(0x9c, 0xd6, 0x7e), trf("NextIDE {0} is installed: restart it.", &[version]));
                }
                Install::Failed(error) => {
                    ui.colored_label(error_color, error);
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!installing && self.executable.is_some(), egui::Button::new(tr("Restart NextIDE"))).clicked() {
                    self.restart(&ctx);
                }
                if ui.button(tr("Close")).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_says_what_stopped_nextide() {
        let run = Run { pid: 1, version: "0.19.5".into(), started: 0 };
        let native = details(&run, Some(0xC000_0374), "");
        assert!(native.contains("0xC0000374 (heap corruption)") && native.contains("native code"), "{native}");
        let panic = details(&run, None, "=== NextIDE 0.19.5 — panic\nindex out of bounds");
        assert!(panic.contains("index out of bounds") && !panic.contains("Exit code"), "{panic}");
    }
}
