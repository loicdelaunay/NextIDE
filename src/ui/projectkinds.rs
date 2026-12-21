//! Project kinds beyond plain C#: game engines (a banner in the explorer: Unity, Godot, Unreal,
//! with their helpers), .NET MAUI devices (a device picker next to the run configuration,
//! workloads checked) and F# / Visual Basic file templates.

use super::app::{App, Tool};
use super::icons;
use super::tech;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::db::keys;
use crate::core::engines::{self, Engine};
use crate::core::i18n::{tr, trf};
use crate::core::mobile::{self, Device};
use egui::Ui;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct KindsState {
    /// The engine found in the solution's folder, for that folder.
    pub engine: Option<(PathBuf, Option<Engine>)>,
    pub devices: Option<Vec<Device>>,
    pub avds: Vec<String>,
    pub scanning: bool,
    /// The device MAUI apps start on (adb serial, simulator UDID).
    pub device: Option<String>,
    /// `dotnet workload list`, read once per session when a MAUI project is open.
    pub workloads: Option<Vec<String>>,
    pub workloads_asked: bool,
    pub new_file: Option<NewFile>,
}

pub struct NewFile {
    pub project: PathBuf,
    pub fsharp: bool,
    pub name: String,
}

impl App {
    /// Each frame: the engine of a newly opened folder; the MAUI workloads once.
    pub(super) fn kinds_frame(&mut self, ui: &mut Ui, th: &Theme) {
        let root = self.solution.as_ref().map(|s| s.root.clone());
        if self.tech.kinds.engine.as_ref().map(|(r, _)| r) != root.as_ref() {
            let engine = root.as_ref().and_then(|r| engines::detect(r));
            let unity = matches!(engine, Some(Engine::Unity { .. }));
            let was_unity = engines::unity_ignored("Library");
            engines::set_unity(unity);
            if unity != was_unity {
                self.explorer.refresh();
            }
            self.tech.kinds.engine = root.map(|r| (r, engine));
        }
        let maui = self.solution.as_ref().is_some_and(|s| s.projects.iter().any(mobile::is_maui));
        if maui && self.tech.kinds.workloads.is_none() && !self.tech.kinds.workloads_asked {
            self.tech.kinds.workloads_asked = true;
            let env = self.env.clone();
            self.spawn(move |tx, _| {
                let installed = env.dotnet(&["workload", "list"], None).and_then(|spec| crate::core::process::capture(&spec)).map(|out| mobile::parse_workloads(&out.stdout)).unwrap_or_default();
                tech::send(tx, move |app| app.tech.kinds.workloads = Some(installed));
            });
        }
        self.new_file_dialog(ui, th);
    }

    /// A slim banner at the top of the explorer for game engine projects.
    pub(super) fn engine_banner(&mut self, ui: &mut Ui, th: &Theme) {
        let Some((root, Some(engine))) = self.tech.kinds.engine.clone() else { return };
        let c = th.c;
        let mut open_solution: Option<PathBuf> = None;
        let mut godot = false;
        egui::Frame::NONE.fill(c.secondary_container).corner_radius(egui::CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 6)).outer_margin(egui::Margin::symmetric(8, 2)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::DEVELOPER_BOARD, 18.0, c.on_secondary_container);
                widgets::text(ui, engine.label(), widgets::label(), c.on_secondary_container);
            });
            ui.add(egui::Label::new(egui::RichText::new(tr(engine.note())).font(widgets::small()).color(c.on_secondary_container)).wrap());
            ui.horizontal_wrapped(|ui| match &engine {
                Engine::Unity { .. } => {
                    let current = self.solution.as_ref().map(|s| s.path.clone());
                    if let Some(sln) = engines::unity_solution(&root).filter(|s| current.as_ref() != Some(s)) {
                        if widgets::button(ui, th, Btn::Text, Some(icons::FOLDER_OPEN), &trf("Open {0}", &[&sln.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()])).clicked() {
                            open_solution = Some(sln);
                        }
                    }
                }
                Engine::Godot { .. } => {
                    if !self.run_configs.configs.iter().any(|c| c.name.starts_with("Godot:")) && widgets::button(ui, th, Btn::Text, Some(icons::PLAY_ARROW), "Add Godot run configurations").clicked() {
                        godot = true;
                    }
                }
                Engine::Unreal { modules, .. } => {
                    if !modules.is_empty() {
                        widgets::text(ui, trf("Modules: {0}", &[&modules.join(", ")]), widgets::small(), c.on_secondary_container);
                    }
                }
            });
        });
        if let Some(sln) = open_solution {
            self.pending_open = Some(sln);
        }
        if godot {
            let mut executable = self.db.setting_or(keys::GODOT_EXECUTABLE, "");
            if executable.is_empty() {
                if let Some(file) = rfd::FileDialog::new().set_title(tr("Godot's executable (Godot .NET for C# projects)")).pick_file() {
                    executable = file.to_string_lossy().to_string();
                    self.db.set_setting(keys::GODOT_EXECUTABLE, &executable);
                }
            }
            let mut configs = self.run_configs.clone();
            for config in engines::godot_run_configs(&root, &executable) {
                if !configs.configs.iter().any(|c| c.name == config.name) {
                    configs.configs.push(config);
                }
            }
            configs.selected = "Godot: run game".into();
            self.save_run_configs(configs);
            self.toast("Run configurations added: Godot: run game, Godot: run editor (edit them to change the executable).", Some(crate::core::build::Severity::Info));
        }
    }

    // ------------------------------------------------------------------- MAUI

    /// The MAUI platform the selected run configuration starts, when it needs a device.
    fn maui_target(&self) -> Option<(crate::core::project::Project, String)> {
        let config = self.run_config()?;
        if config.kind != crate::core::runconfig::RunKind::Project {
            return None;
        }
        let project = self.solution.as_ref()?.projects.iter().find(|p| p.path == config.project && mobile::is_maui(p))?.clone();
        let framework = config.framework.clone().or_else(|| project.default_run_framework())?;
        matches!(mobile::platform_of(&framework).as_str(), "android" | "ios" | "maccatalyst").then_some((project, framework))
    }

    fn scan_devices(&mut self) {
        if self.tech.kinds.scanning {
            return;
        }
        self.tech.kinds.scanning = true;
        self.spawn(move |tx, _| {
            let run = |program: Option<PathBuf>, args: &[&str]| -> String {
                let Some(program) = program else { return String::new() };
                let spec = crate::core::process::ProcessSpec { program, args: args.iter().map(|a| a.to_string()).collect(), cwd: None, env: Default::default() };
                crate::core::process::capture(&spec).map(|o| o.stdout).unwrap_or_default()
            };
            let mut devices = mobile::parse_adb_devices(&run(mobile::android_tool("adb"), &["devices", "-l"]));
            let avds = mobile::parse_avds(&run(mobile::android_tool("emulator"), &["-list-avds"]));
            if cfg!(target_os = "macos") {
                devices.extend(mobile::parse_simctl(&run(Some(PathBuf::from("xcrun")), &["simctl", "list", "devices", "--json"])));
            }
            tech::send(tx, move |app| {
                app.tech.kinds.scanning = false;
                if app.tech.kinds.device.is_none() {
                    app.tech.kinds.device = devices.iter().find(|d| d.ready()).map(|d| d.id.clone());
                }
                app.tech.kinds.devices = Some(devices);
                app.tech.kinds.avds = avds;
            });
        });
    }

    /// The device picker of the top bar, for a MAUI configuration that needs one.
    pub(super) fn maui_device_combo(&mut self, ui: &mut Ui, th: &Theme) {
        let Some((_, framework)) = self.maui_target() else { return };
        let c = th.c;
        if self.tech.kinds.devices.is_none() {
            self.scan_devices();
        }
        let platform = mobile::platform_of(&framework);
        let devices: Vec<Device> = self.tech.kinds.devices.clone().unwrap_or_default().into_iter().filter(|d| d.platform == platform).collect();
        let current = devices.iter().find(|d| Some(&d.id) == self.tech.kinds.device.as_ref()).map(|d| d.name.clone());
        let missing = self.tech.kinds.workloads.as_ref().and_then(|w| mobile::missing_workload(w, &framework));
        let mut choose: Option<String> = None;
        let mut rescan = false;
        let mut start_avd: Option<String> = None;
        let mut install: Option<&'static str> = None;
        let shown = if platform == "maccatalyst" { tr("This Mac").to_string() } else { current.unwrap_or_else(|| tr("No device").into()) };
        let icon = egui::RichText::new(icons::SMARTPHONE).font(widgets::icon_font(16.0)).color(if missing.is_some() { c.warning } else { c.primary });
        egui::ComboBox::from_id_salt("maui-device").width(130.0).selected_text((icon, egui::RichText::new(shown).font(widgets::label()))).show_ui(ui, |ui| {
            ui.set_min_width(260.0);
            if let Some(workload) = missing {
                if widgets::menu_item(ui, th, icons::DOWNLOAD, &trf("Install the {0} workload…", &[workload]), "", true) {
                    install = Some(workload);
                }
                ui.separator();
            }
            for device in &devices {
                let label = format!("{}{}", device.name, if device.ready() { String::new() } else { format!(" ({})", device.state) });
                if ui.selectable_label(Some(&device.id) == self.tech.kinds.device.as_ref(), label).clicked() {
                    choose = Some(device.id.clone());
                }
            }
            if devices.is_empty() && platform != "maccatalyst" {
                let hint = if platform == "android" { if mobile::android_tool("adb").is_none() { "adb was not found: install the Android SDK (or set ANDROID_HOME)." } else { "No device connected." } } else if cfg!(target_os = "macos") { "No simulator." } else { "iOS needs a Mac (Xcode)." };
                widgets::text(ui, hint, widgets::small(), c.outline);
            }
            if platform == "android" && !self.tech.kinds.avds.is_empty() {
                ui.separator();
                for avd in self.tech.kinds.avds.clone() {
                    if widgets::menu_item(ui, th, icons::PLAY_ARROW, &trf("Start emulator {0}", &[&avd]), "", true) {
                        start_avd = Some(avd);
                    }
                }
            }
            ui.separator();
            if widgets::menu_item(ui, th, icons::REFRESH, "Refresh devices", "", true) {
                rescan = true;
            }
        })
        .response
        .on_hover_text(tr("The device the MAUI app starts on (dotnet build -t:Run)"));
        if let Some(id) = choose {
            self.tech.kinds.device = Some(id);
        }
        if rescan {
            self.scan_devices();
        }
        if let Some(avd) = start_avd {
            if let Some(emulator) = mobile::android_tool("emulator") {
                let spec = crate::core::process::ProcessSpec { program: emulator, args: vec!["-avd".into(), avd], cwd: None, env: Default::default() };
                if let Err(error) = spec.command().spawn() {
                    self.error(trf("Could not start the emulator: {0}", &[&error.to_string()]));
                }
            }
        }
        if let Some(workload) = install {
            self.run_in_terminal(&format!("dotnet workload install {workload}"), None, false);
            self.tech.kinds.workloads = None;
            self.tech.kinds.workloads_asked = false;
        }
    }

    /// Run of a MAUI configuration on a device: `dotnet build -t:Run`, in the Run window.
    pub(super) fn run_maui(&mut self) -> bool {
        let Some((project, framework)) = self.maui_target() else { return false };
        let device = self.tech.kinds.devices.clone().unwrap_or_default().into_iter().find(|d| Some(&d.id) == self.tech.kinds.device.as_ref());
        let args = mobile::run_arguments(&project.path, &framework, &self.configuration, device.as_ref());
        let spec = match self.env.dotnet(&args.iter().map(String::as_str).collect::<Vec<_>>(), project.path.parent()) {
            Ok(spec) => spec,
            Err(error) => {
                self.error(error);
                return true;
            }
        };
        if self.run_cancel.is_some() {
            return true;
        }
        self.save_all();
        self.run_log.clear();
        self.show_tool(Tool::Run);
        let cancel = crate::core::process::CancelToken::new();
        self.run_cancel = Some(cancel.clone());
        self.spawn_or(|e| super::app::Msg::RunFinished(Err(e)), move |tx, ctx| {
            let _ = tx.send(super::app::Msg::Output(super::app::Log::Run, spec.display(), crate::core::build::OutputKind::Command));
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let result = crate::core::process::run(&spec, &cancel, move |line, is_error| {
                let _ = line_tx.send(super::app::Msg::Output(super::app::Log::Run, line.to_string(), if is_error { crate::core::build::OutputKind::Error } else { crate::core::build::OutputKind::Standard }));
                line_ctx.request_repaint();
            });
            let _ = tx.send(super::app::Msg::RunFinished(result));
        });
        true
    }

    // --------------------------------------------------------------- F# / VB files

    pub(super) fn new_dotnet_file(&mut self, project: &Path) {
        let fsharp = project.extension().is_some_and(|e| e == "fsproj");
        self.tech.kinds.new_file = Some(NewFile { project: project.to_path_buf(), fsharp, name: String::new() });
    }

    fn new_file_dialog(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut prompt) = self.tech.kinds.new_file.take() else { return };
        let mut answer = None;
        let keep = tech::modal(ui, th, "new-dotnet-file", 420.0, |ui| {
            tech::dialog_title(ui, th, icons::NOTE_ADD, if prompt.fsharp { "New F# module" } else { "New Visual Basic class" });
            let response = widgets::text_field(ui, th, &mut prompt.name, if prompt.fsharp { "Module name, e.g. Pricing" } else { "Class name, e.g. Customer" }, None, 0.0, false);
            if prompt.name.is_empty() && !response.has_focus() {
                response.request_focus();
            }
            if prompt.fsharp {
                widgets::text(ui, "Added to the .fsproj before the last file (F# compiles files in order).", widgets::small(), th.c.outline);
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                answer = Some(true);
            }
            let valid = prompt.name.trim().chars().next().is_some_and(|c| c.is_alphabetic()) && prompt.name.trim().chars().all(|c| c.is_alphanumeric() || c == '_');
            answer = tech::ok_cancel(ui, th, "Create", valid).or(answer.filter(|_| valid));
            answer.is_none()
        });
        match answer {
            Some(true) => {
                let name = prompt.name.trim().to_string();
                let result = if prompt.fsharp { crate::core::fsharp::add_module(&prompt.project, &name) } else { crate::core::langs::add_vb_class(&prompt.project, &name) };
                match result {
                    Ok(file) => {
                        self.files_changed(std::slice::from_ref(&file));
                        if prompt.fsharp {
                            self.reload_solution();
                        }
                        self.open_file(&file);
                    }
                    Err(error) => self.error(error),
                }
            }
            None if keep => self.tech.kinds.new_file = Some(prompt),
            _ => {}
        }
    }
}
