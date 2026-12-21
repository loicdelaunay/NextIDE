//! The "Publish" window of a .NET project: its publish profiles
//! (`Properties/PublishProfiles/*.pubxml`), a form for a new folder profile, and
//! `dotnet publish -p:PublishProfile=…` with its output in the Build log. The last profile used
//! is remembered per project.

use super::app::{App, Log, Msg, Tool};
use super::icons;
use super::tech;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::build::OutputKind;
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::process::CancelToken;
use crate::core::publish::{self, Profile};
use egui::{Ui, pos2, vec2};
use std::path::PathBuf;

pub struct PublishWindow {
    pub project: PathBuf,
    pub profiles: Vec<Profile>,
    pub selected: Option<String>,
    pub form: Option<ProfileForm>,
    pub running: bool,
    /// The last publish: succeeded, and its output folder.
    pub last: Option<(bool, PathBuf)>,
}

pub struct ProfileForm {
    pub profile: Profile,
    /// The output folder was typed (else it follows the other choices).
    pub output_edited: bool,
    pub error: Option<String>,
}

impl App {
    pub(super) fn open_publish_window(&mut self, project: &std::path::Path) {
        let profiles = publish::list_profiles(project);
        let remembered = publish::last_profile(&self.db.setting_or(keys::PUBLISH_LAST_PROFILE, ""), project);
        let selected = remembered.filter(|r| profiles.iter().any(|p| p.name == *r)).or_else(|| profiles.first().map(|p| p.name.clone()));
        let form = profiles.is_empty().then(|| self.new_profile_form(project, &profiles));
        self.tech.publish = Some(PublishWindow { project: project.to_path_buf(), profiles, selected, form, running: false, last: None });
    }

    fn new_profile_form(&self, project: &std::path::Path, existing: &[Profile]) -> ProfileForm {
        let framework = self.solution.as_ref().and_then(|s| s.projects.iter().find(|p| p.path == project)).and_then(|p| p.target_frameworks.first().cloned()).unwrap_or_default();
        let mut name = "FolderProfile".to_string();
        let mut n = 2;
        while existing.iter().any(|p| p.name == name) {
            name = format!("FolderProfile{n}");
            n += 1;
        }
        ProfileForm { profile: Profile::new_folder(&name, &framework), output_edited: false, error: None }
    }

    fn publish_with_profile(&mut self, profile: Profile) {
        let Some(window) = self.tech.publish.as_mut() else { return };
        if self.build_cancel.is_some() {
            self.toast("A build is running: wait for it to finish (or stop it).", None);
            return;
        }
        window.running = true;
        window.last = None;
        let project = window.project.clone();
        let json = publish::remember_profile(&self.db.setting_or(keys::PUBLISH_LAST_PROFILE, ""), &project, &profile.name);
        self.db.set_setting(keys::PUBLISH_LAST_PROFILE, &json);
        self.save_all();
        self.build_log.clear();
        self.build_diagnostics.clear();
        self.show_tool(Tool::Build);
        let cancel = CancelToken::new();
        self.build_cancel = Some(cancel.clone());
        let env = self.env.clone();
        self.spawn_or(|e| Msg::BuildFinished(Err(e)), move |tx, ctx| {
            let output = {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                move |line: String, kind: OutputKind| {
                    let _ = tx.send(Msg::Output(Log::Build, line, kind));
                    ctx.request_repaint();
                }
            };
            let result = publish::run_publish(&env, &project, &profile, &cancel, output);
            let success = result.as_ref().is_ok_and(|r| r.success);
            let folder = profile.output_dir(project.parent().unwrap_or(std::path::Path::new(".")));
            let _ = tx.send(Msg::BuildFinished(result));
            tech::send(tx, move |app| {
                if let Some(window) = app.tech.publish.as_mut() {
                    window.running = false;
                    window.last = Some((success, folder));
                }
            });
        });
    }

    pub(super) fn publish_window_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut window) = self.tech.publish.take() else { return };
        let c = th.c;
        let mut open = true;
        let mut publish_now: Option<Profile> = None;
        let mut create = false;
        let mut new_form = false;
        let mut open_file: Option<PathBuf> = None;
        let mut reveal: Option<PathBuf> = None;
        let project = self.solution.as_ref().and_then(|s| s.projects.iter().find(|p| p.path == window.project)).cloned();
        let name = project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let frameworks = project.as_ref().map(|p| p.target_frameworks.clone()).unwrap_or_default();
        let building = self.build_cancel.is_some();

        egui::Window::new(trf("Publish — {0}", &[&name]))
            .id(egui::Id::unique("publish-window"))
            .open(&mut open)
            .collapsible(false)
            .default_size(vec2(620.0, 500.0))
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center())
            .frame(widgets::dialog_frame(th).inner_margin(egui::Margin::same(16)))
            .show(ui.ctx(), |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                widgets::section(ui, th, "Profiles");
                if window.profiles.is_empty() {
                    widgets::text(ui, "   No publish profile yet in Properties/PublishProfiles.", widgets::small(), c.on_surface_variant);
                }
                for profile in &window.profiles {
                    let selected = window.selected.as_ref() == Some(&profile.name);
                    let (rect, response) = widgets::row(ui, th, ("publish-profile", &profile.name), widgets::dense(42.0), selected);
                    widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0)), if selected { icons::RADIO_BUTTON_CHECKED } else { icons::RADIO_BUTTON_UNCHECKED }, 17.0, if selected { c.primary } else { c.outline });
                    ui.painter().text(pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.34), egui::Align2::LEFT_CENTER, &profile.name, widgets::label(), c.on_surface);
                    widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.72), rect.width() - 80.0, &format!("{}  ·  {}", profile.summary(), profile.output), widgets::small(), c.on_surface_variant);
                    if response.clicked() {
                        window.selected = Some(profile.name.clone());
                    }
                    if response.double_clicked() {
                        publish_now = Some(profile.clone());
                    }
                    response.context_menu(|ui| {
                        if widgets::menu_item(ui, th, icons::ROCKET_LAUNCH, "Publish", "", !building) {
                            publish_now = Some(profile.clone());
                        }
                        if widgets::menu_item(ui, th, icons::EDIT, "Edit the .pubxml", "", true) {
                            open_file = Some(profile.path.clone());
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if window.form.is_none() && widgets::button(ui, th, Btn::Text, Some(icons::ADD), "New folder profile…").clicked() {
                        new_form = true;
                    }
                    if let Some(profile) = window.selected.as_ref().and_then(|s| window.profiles.iter().find(|p| p.name == *s)) {
                        if widgets::button(ui, th, Btn::Text, Some(icons::EDIT), "Edit the .pubxml").clicked() {
                            open_file = Some(profile.path.clone());
                        }
                        if !profile.method.is_empty() && profile.method != "FileSystem" {
                            widgets::text(ui, trf("{0} profiles may need credentials that only Visual Studio asks for.", &[&profile.method]), widgets::small(), c.warning);
                        }
                    }
                });

                // A new folder profile.
                if let Some(form) = window.form.as_mut() {
                    ui.add_space(4.0);
                    widgets::section(ui, th, "New folder profile");
                    let width = 116.0;
                    let before = form.profile.clone();
                    let p = &mut form.profile;
                    tech::field(ui, th, "Name", width, |ui| {
                        widgets::text_field(ui, th, &mut p.name, "FolderProfile", None, 220.0, false);
                    });
                    tech::field(ui, th, "Configuration", width, |ui| {
                        egui::ComboBox::from_id_salt("publish-configuration").width(200.0).selected_text(p.configuration.clone()).show_ui(ui, |ui| {
                            for configuration in ["Release", "Debug"] {
                                if ui.selectable_label(p.configuration == configuration, configuration).clicked() {
                                    p.configuration = configuration.to_string();
                                }
                            }
                        });
                    });
                    tech::field(ui, th, "Target framework", width, |ui| {
                        let shown = if p.framework.is_empty() { tr("The project's").to_string() } else { p.framework.clone() };
                        egui::ComboBox::from_id_salt("publish-framework").width(200.0).selected_text(shown).show_ui(ui, |ui| {
                            for framework in &frameworks {
                                if ui.selectable_label(p.framework == *framework, framework).clicked() {
                                    p.framework = framework.clone();
                                }
                            }
                        });
                    });
                    tech::field(ui, th, "Target runtime", width, |ui| {
                        let label = |r: &str| if r.is_empty() { "Portable".to_string() } else { r.to_string() };
                        egui::ComboBox::from_id_salt("publish-runtime").width(200.0).selected_text(label(&p.runtime)).show_ui(ui, |ui| {
                            for runtime in publish::RUNTIMES {
                                if ui.selectable_label(p.runtime == *runtime, label(runtime)).clicked() {
                                    p.runtime = runtime.to_string();
                                }
                            }
                        });
                    });
                    let has_runtime = !p.runtime.is_empty();
                    ui.horizontal_wrapped(|ui| {
                        ui.add_space(width);
                        ui.add_enabled_ui(has_runtime, |ui| {
                            for (flag, text, tip) in [
                                (&mut p.self_contained, "Self-contained", "Include the .NET runtime: no .NET needed on the target machine"),
                                (&mut p.single_file, "Single file", "One executable file"),
                                (&mut p.ready_to_run, "ReadyToRun", "Precompile to native code for a faster start"),
                            ] {
                                if widgets::chip(ui, th, (*flag).then_some(icons::CHECK), text, *flag).on_hover_text(tr(tip)).clicked() {
                                    *flag = !*flag;
                                }
                            }
                        });
                        ui.add_enabled_ui(has_runtime && p.self_contained, |ui| {
                            if widgets::chip(ui, th, p.trimmed.then_some(icons::CHECK), "Trim unused code", p.trimmed).on_hover_text(tr("Remove unused framework code (self-contained only; test the result: reflection may break)")).clicked() {
                                p.trimmed = !p.trimmed;
                            }
                        });
                    });
                    if !has_runtime {
                        ui.horizontal(|ui| {
                            ui.add_space(width);
                            widgets::text(ui, "Portable output runs on any OS with the .NET runtime; pick a runtime for the other options.", widgets::small(), c.outline);
                        });
                    }
                    p.normalize();
                    if !form.output_edited && *p != before {
                        p.output = p.default_output();
                    }
                    tech::field(ui, th, "Output folder", width, |ui| {
                        if widgets::text_field(ui, th, &mut p.output, "bin\\Release\\publish\\", None, 340.0, false).changed() {
                            form.output_edited = true;
                        }
                    });
                    if let Some(error) = &form.error {
                        widgets::text(ui, error, widgets::small(), c.error);
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(width);
                        if widgets::button(ui, th, Btn::Tonal, Some(icons::SAVE), "Create profile").clicked() {
                            create = true;
                        }
                        if !window.profiles.is_empty() && widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                            window.form = None;
                        }
                    });
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let chosen = window.selected.as_ref().and_then(|s| window.profiles.iter().find(|p| p.name == *s)).cloned();
                    ui.add_enabled_ui(chosen.is_some() && !building && !window.running, |ui| {
                        if widgets::button(ui, th, Btn::Filled, Some(icons::ROCKET_LAUNCH), "Publish").on_hover_text(tr("dotnet publish -p:PublishProfile=… (output in the Build window)")).clicked() {
                            publish_now = chosen.clone();
                        }
                    });
                    if window.running {
                        widgets::progress(ui, th, None, 100.0);
                        widgets::text(ui, "Publishing…", widgets::small(), c.on_surface_variant);
                    }
                    match &window.last {
                        Some((true, folder)) => {
                            widgets::icon(ui, icons::CHECK_CIRCLE, 17.0, c.success);
                            if widgets::button(ui, th, Btn::Text, Some(icons::FOLDER_OPEN), "Open output folder").on_hover_text(folder.display().to_string()).clicked() {
                                reveal = Some(folder.clone());
                            }
                        }
                        Some((false, _)) => {
                            widgets::icon(ui, icons::ERROR, 17.0, c.error);
                            widgets::text(ui, "Publish failed — see the Build window", widgets::small(), c.error);
                        }
                        None => {}
                    }
                });
            });

        if new_form {
            window.form = Some(self.new_profile_form(&window.project, &window.profiles));
        }
        if create {
            if let Some(form) = window.form.as_mut() {
                form.profile.name = form.profile.name.trim().to_string();
                if window.profiles.iter().any(|p| p.name.eq_ignore_ascii_case(&form.profile.name)) {
                    form.error = Some(trf("A profile named {0} exists.", &[&form.profile.name]));
                } else {
                    match publish::write_profile(&window.project, &form.profile) {
                        Ok(_) => {
                            window.selected = Some(form.profile.name.clone());
                            window.profiles = publish::list_profiles(&window.project);
                            window.form = None;
                            self.explorer.refresh();
                        }
                        Err(error) => form.error = Some(error),
                    }
                }
            }
        }
        if open {
            self.tech.publish = Some(window);
        }
        if let Some(path) = open_file {
            self.open_file(&path);
        }
        if let Some(folder) = reveal {
            if let Err(error) = crate::core::media::reveal(&folder) {
                self.error(error);
            }
        }
        if let Some(profile) = publish_now {
            if let Some(window) = self.tech.publish.as_mut() {
                window.selected = Some(profile.name.clone());
            }
            self.publish_with_profile(profile);
        }
    }
}
