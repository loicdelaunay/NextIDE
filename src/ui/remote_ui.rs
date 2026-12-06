//! The Remote tool window: SSH hosts (from ~/.ssh/config or added by hand), WSL distributions
//! and running Docker containers. A target's folders can be browsed, its files opened in the
//! editor (a local copy, written back on save), a terminal opened on it, and a command (build,
//! run…) run in its folder in the integrated terminal. Everything that talks to the target runs
//! in the background.

use super::app::{App, Msg};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::db::keys;
use crate::core::plugins::Quoting;
use crate::core::remote::{self, Entry, Kind, Target};
use egui::{Align2, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A target added by hand, being typed.
struct AddForm {
    kind: Kind,
    name: String,
    user: String,
    port: String,
}

#[derive(Default)]
pub struct RemoteState {
    /// Found on the machine (SSH configuration, WSL, Docker), and whether the search ran.
    discovered: Vec<Target>,
    discovering: bool,
    searched: bool,
    current: Option<Target>,
    /// The folder shown (absolute, on the target) and what is in it.
    folder: String,
    path_input: String,
    entries: Vec<Entry>,
    loading: bool,
    error: Option<String>,
    add: Option<AddForm>,
    /// The command run in the folder (build, run, tests…).
    command: String,
    /// Remote files open in the editor: the local copy → (target, remote path).
    open_files: HashMap<PathBuf, (Target, String)>,
    downloading: HashSet<String>,
}

impl App {
    fn manual_targets(&self) -> Vec<Target> {
        serde_json::from_str(&self.db.setting_or(keys::REMOTE_TARGETS, "[]")).unwrap_or_default()
    }

    fn remote_targets(&self) -> Vec<Target> {
        let mut all = self.manual_targets();
        for target in &self.remote.discovered {
            if !all.contains(target) {
                all.push(target.clone());
            }
        }
        all
    }

    /// Looks for SSH hosts, WSL distributions and containers in the background.
    fn discover_targets(&mut self) {
        if self.remote.discovering {
            return;
        }
        self.remote.discovering = true;
        self.spawn(|tx, ctx| {
            let found = remote::discover();
            let _ = tx.send(Msg::Remote(Box::new(move |app: &mut App| {
                app.remote.discovering = false;
                app.remote.searched = true;
                app.remote.discovered = found;
            })));
            ctx.request_repaint();
        });
    }

    /// Lists a folder of the current target in the background ("" or "~": its home folder).
    fn remote_open_folder(&mut self, folder: String) {
        let Some(target) = self.remote.current.clone() else { return };
        self.remote.loading = true;
        self.remote.error = None;
        self.spawn(move |tx, ctx| {
            let result = target.list(&folder);
            let _ = tx.send(Msg::Remote(Box::new(move |app: &mut App| {
                if app.remote.current.as_ref() != Some(&target) {
                    return;
                }
                app.remote.loading = false;
                match result {
                    Ok((path, entries)) => {
                        app.remote.folder = path.clone();
                        app.remote.path_input = path.clone();
                        app.remote.entries = entries;
                        app.db.set_setting(keys::REMOTE_LAST, &serde_json::json!({ "target": target, "folder": path }).to_string());
                    }
                    Err(error) => app.remote.error = Some(error),
                }
            })));
            ctx.request_repaint();
        });
    }

    fn select_target(&mut self, target: Target, folder: String) {
        self.remote.current = Some(target);
        self.remote.entries.clear();
        self.remote.folder.clear();
        self.remote_open_folder(folder);
    }

    /// The local copy of a remote file: under the workspace cache, by target and path.
    fn remote_cache_path(&self, target: &Target, path: &str) -> PathBuf {
        let mut local = self.paths.cache.join("remote").join(target.key());
        for part in path.split('/').filter(|p| !p.is_empty() && *p != "." && *p != "..") {
            local.push(part);
        }
        local
    }

    /// Downloads a remote file and opens it in the editor (its tab names the target).
    fn remote_open_file(&mut self, target: Target, path: String) {
        if !self.remote.downloading.insert(path.clone()) {
            return;
        }
        let local = self.remote_cache_path(&target, &path);
        self.spawn(move |tx, ctx| {
            let result = target.read(&path).and_then(|bytes| {
                if let Some(parent) = local.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(&local, bytes).map_err(|e| crate::core::i18n::trf("Cannot write the local copy: {0}", &[&e.to_string()]))
            });
            let _ = tx.send(Msg::Remote(Box::new(move |app: &mut App| {
                app.remote.downloading.remove(&path);
                match result {
                    Ok(()) => {
                        // A copy already open is replaced by what is on the target now.
                        if let Some(index) = app.docs.iter().position(|d| d.path == local) {
                            app.close_doc(index);
                        }
                        if app.open_file(&local) {
                            if let Some(doc) = app.docs.iter_mut().find(|d| d.path == local) {
                                doc.name = format!("{} — {}", doc.name, target.label());
                            }
                            app.remote.open_files.insert(local, (target, path));
                        }
                    }
                    Err(error) => app.error(crate::core::i18n::trf("Cannot open {0} on {1}: {2}", &[&path, &target.label(), &error])),
                }
            })));
            ctx.request_repaint();
        });
    }

    /// After a save: a remote file's copy is written back to its target.
    pub(super) fn remote_file_saved(&mut self, path: &Path) {
        let Some((target, remote_path)) = self.remote.open_files.get(path).cloned() else { return };
        let local = path.to_path_buf();
        self.spawn(move |tx, ctx| {
            let result = std::fs::read(&local).map_err(|e| e.to_string()).and_then(|bytes| target.write(&remote_path, &bytes));
            let _ = tx.send(Msg::Remote(Box::new(move |app: &mut App| match result {
                Ok(()) => app.toast(crate::core::i18n::trf("Saved to {0}", &[&format!("{}:{remote_path}", target.label())]), None),
                Err(error) => app.error(crate::core::i18n::trf("Not saved to {0} — {1}. The local copy is kept: save again to retry.", &[&format!("{}:{remote_path}", target.label()), &error])),
            })));
            ctx.request_repaint();
        });
    }

    /// Quoting for the shell of the integrated terminal (the command is typed there).
    fn local_quoting(&self) -> Quoting {
        let configured = self.db.setting_or(keys::TERMINAL_SHELL, "");
        Quoting::for_shell(&if configured.trim().is_empty() { crate::core::terminal::Shell::default_shell().program } else { configured })
    }

    fn remote_terminal(&mut self, run: Option<&str>) {
        let Some(target) = self.remote.current.clone() else { return };
        let quoting = self.local_quoting();
        let folder = (!self.remote.folder.is_empty()).then_some(self.remote.folder.as_str());
        let line = target.terminal_line(folder, run, &|text| quoting.quote(text));
        self.run_in_terminal(&line, None, false);
    }

    /// The Remote tool window.
    pub(super) fn remote_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        if !self.remote.searched && !self.remote.discovering {
            self.discover_targets();
            // The target used last, back in its folder.
            if self.remote.current.is_none() {
                if let Ok(last) = serde_json::from_str::<serde_json::Value>(&self.db.setting_or(keys::REMOTE_LAST, "{}")) {
                    if let Some(target) = last.get("target").and_then(|t| serde_json::from_value::<Target>(t.clone()).ok()) {
                        let folder = last.get("folder").and_then(|f| f.as_str()).unwrap_or("").to_string();
                        self.select_target(target, folder);
                    }
                }
            }
        }
        ui.add_space(4.0);
        // Targets.
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let targets = self.remote_targets();
            let selected = self.remote.current.as_ref().map(|t| t.label()).unwrap_or_else(|| crate::core::i18n::tr("Choose a target").to_string());
            let mut chosen: Option<Target> = None;
            egui::ComboBox::from_id_salt("remote-target").width((ui.available_width() - 90.0).max(120.0)).selected_text(egui::RichText::new(selected).font(widgets::body())).show_ui(ui, |ui| {
                if targets.is_empty() {
                    ui.label(egui::RichText::new(crate::core::i18n::tr(if self.remote.discovering { "Looking for hosts…" } else { "No host found: add one with +." })).font(widgets::small()));
                }
                for target in &targets {
                    let icon = match target.kind {
                        Kind::Ssh => icons::DNS,
                        Kind::Wsl => icons::TERMINAL,
                        Kind::Docker => icons::DEPLOYED_CODE,
                    };
                    // The kind's icon (icon font), then the target.
                    let color = ui.visuals().text_color();
                    let mut text = egui::text::LayoutJob::default();
                    text.append(icon, 0.0, egui::TextFormat { font_id: widgets::icon_font(16.0), color, valign: egui::Align::Center, ..Default::default() });
                    text.append(&format!("  {}", target.label()), 0.0, egui::TextFormat { font_id: widgets::body(), color, valign: egui::Align::Center, ..Default::default() });
                    if ui.selectable_label(self.remote.current.as_ref() == Some(target), text).clicked() {
                        chosen = Some(target.clone());
                    }
                }
            });
            if let Some(target) = chosen {
                self.select_target(target, String::new());
            }
            if widgets::icon_button(ui, &th, icons::ADD, "Add an SSH host").clicked() && self.remote.add.is_none() {
                self.remote.add = Some(AddForm { kind: Kind::Ssh, name: String::new(), user: String::new(), port: String::new() });
            }
            let refresh = if self.remote.discovering { icons::HOURGLASS_EMPTY } else { icons::REFRESH };
            if widgets::icon_button(ui, &th, refresh, "Look for SSH hosts, WSL distributions and containers again").clicked() {
                self.remote.searched = false;
                self.discover_targets();
            }
        });
        self.remote_add_form(ui, &th);

        let Some(target) = self.remote.current.clone() else {
            super::panels::empty_state(ui, &th, icons::DNS, "No remote target", "Pick an SSH host, a WSL distribution or a Docker container above to browse its files, open a terminal on it or run a command there.");
            return;
        };
        ui.add_space(4.0);
        // Folder bar.
        let mut go: Option<String> = None;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            if widgets::icon_button(ui, &th, icons::ARROW_UPWARD, "Parent folder").clicked() && !self.remote.folder.is_empty() {
                go = Some(remote::parent(&self.remote.folder));
            }
            if widgets::icon_button(ui, &th, icons::HOME, "Home folder").clicked() {
                go = Some(String::new());
            }
            let response = widgets::text_field(ui, &th, &mut self.remote.path_input, "Folder on the target", Some(icons::FOLDER), (ui.available_width() - 76.0).max(80.0), false);
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = Some(self.remote.path_input.clone());
            }
            if widgets::icon_button(ui, &th, icons::TERMINAL, "Open a terminal on the target, in this folder").clicked() {
                self.remote_terminal(None);
            }
            if widgets::icon_button(ui, &th, icons::REFRESH, "List the folder again").clicked() {
                go = Some(self.remote.folder.clone());
            }
        });
        // A command run in the folder (build, run, tests).
        let mut run = false;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            // Room for the button, whose label is longer in some languages.
            let button = widgets::text_width(ui, crate::core::i18n::tr("Run"), &widgets::label()) + 52.0;
            let response = widgets::text_field(ui, &th, &mut self.remote.command, "Command to run in this folder (dotnet build, make…)", Some(icons::PLAY_ARROW), (ui.available_width() - button).max(80.0), false);
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                run = true;
            }
            ui.add_enabled_ui(!self.remote.command.trim().is_empty(), |ui| {
                if widgets::button(ui, &th, Btn::Tonal, None, "Run").on_hover_text(crate::core::i18n::tr("Runs in the integrated terminal, on the target")).clicked() {
                    run = true;
                }
            });
        });
        if run && !self.remote.command.trim().is_empty() {
            let command = self.remote.command.trim().to_string();
            self.db.set_setting(keys::REMOTE_COMMAND, &command);
            self.remote_terminal(Some(&command));
        }
        if let Some(folder) = go {
            self.remote_open_folder(folder);
        }
        ui.add_space(2.0);
        if self.remote.loading {
            widgets::progress(ui, &th, None, 0.0);
        }
        if let Some(error) = self.remote.error.clone() {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                widgets::icon(ui, icons::ERROR, 16.0, c.error);
                ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
            });
            if target.kind == Kind::Ssh {
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr("Files are read with ssh without a terminal: the host must accept your key (ssh-agent or ~/.ssh). Open a terminal on it once to accept its host key.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
                });
            }
        }
        // The folder's entries.
        let mut open: Option<Entry> = None;
        let row_height = widgets::dense(26.0);
        egui::ScrollArea::vertical().id_salt("remote-files").auto_shrink([false, false]).show_rows(ui, row_height, self.remote.entries.len(), |ui, range| {
            for entry in &self.remote.entries[range] {
                let (rect, response) = widgets::row(ui, &th, ("remote-entry", &entry.name), 26.0, false);
                let glyph = if entry.is_dir { icons::FOLDER } else { icons::DESCRIPTION };
                ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), Align2::CENTER_CENTER, glyph, widgets::icon_font(17.0), if entry.is_dir { c.primary } else { c.on_surface_variant });
                let busy = self.remote.downloading.contains(&remote::join(&self.remote.folder, &entry.name));
                widgets::paint_text_clipped(ui, pos2(rect.left() + 34.0, rect.center().y), rect.width() - 40.0, &entry.name, widgets::body(), if busy { c.outline } else { c.on_surface });
                let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                if response.clicked() {
                    open = Some(entry.clone());
                }
            }
        });
        if let Some(entry) = open {
            let path = remote::join(&self.remote.folder, &entry.name);
            if entry.is_dir {
                self.remote_open_folder(path);
            } else {
                self.remote_open_file(target, path);
            }
        }
        if self.remote.command.is_empty() {
            self.remote.command = self.db.setting_or(keys::REMOTE_COMMAND, "");
        }
    }

    /// The form that adds an SSH host by hand.
    fn remote_add_form(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut form) = self.remote.add.take() else { return };
        let mut keep = true;
        let mut save = false;
        ui.add_space(4.0);
        widgets::card(ui, th.c.surface_container_high, |ui| {
            ui.set_width(ui.available_width());
            widgets::text(ui, "Add an SSH host", widgets::label(), th.c.on_surface);
            ui.add_space(4.0);
            widgets::text_field(ui, th, &mut form.name, "Host name or address", Some(icons::DNS), 0.0, false);
            ui.horizontal(|ui| {
                widgets::text_field(ui, th, &mut form.user, "User (optional)", Some(icons::PERSON), (ui.available_width() - 100.0).max(80.0), false);
                widgets::text_field(ui, th, &mut form.port, "Port", None, 90.0, false);
            });
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(ui, th, Btn::Filled, None, "Add").clicked() {
                    save = true;
                }
                if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                    keep = false;
                }
            });
        });
        if save && !form.name.trim().is_empty() {
            let target = Target { kind: form.kind, name: form.name.trim().to_string(), user: form.user.trim().to_string(), port: form.port.trim().parse().ok() };
            let mut manual = self.manual_targets();
            if !manual.contains(&target) {
                manual.push(target.clone());
                self.db.set_setting(keys::REMOTE_TARGETS, &serde_json::to_string(&manual).unwrap_or_default());
            }
            self.select_target(target, String::new());
            return;
        }
        if keep {
            self.remote.add = Some(form);
        }
    }
}
