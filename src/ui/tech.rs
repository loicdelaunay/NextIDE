//! .NET technologies around the code (resources, EF Core, user secrets, publish profiles,
//! Docker, database servers…): their shared state, and the few hooks the shell calls — chips
//! in the editor's header, editors that replace the text view, windows drawn each frame.

use super::app::{App, Msg};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::i18n::{tr, trf};
use crossbeam_channel::Sender;
use egui::{Id, Ui};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct TechState {
    /// The `.resx` grids of the open resource files.
    pub resx: super::resxview::ResxState,
    /// The Entity Framework Core window, and the project whose window waits for dotnet-ef.
    pub ef: Option<super::efcore::EfWindow>,
    pub ef_after_install: Option<PathBuf>,
    /// The Publish window of a project.
    pub publish: Option<super::publish::PublishWindow>,
    /// The Docker tool window and its dialogs.
    pub docker: super::docker::DockerView,
    /// Game engines, MAUI devices, F# / VB templates.
    pub kinds: super::projectkinds::KindsState,
    /// FsAutoComplete is being installed: started once it is.
    pub fsac_installing: bool,
}

/// What the explorer's context menus ask of these features.
#[derive(Debug, Clone, PartialEq)]
pub enum TechAction {
    /// The EF Core window of a project (`true`: to add a migration).
    EfCore(bool),
    /// The project's secrets.json (initialized first when needed).
    UserSecrets,
    /// The Publish window (publish profiles) of a project.
    Publish,
    /// A Dockerfile and a .dockerignore for a .NET project.
    AddDocker,
    /// A Dockerfile: build its image, or run it (built first).
    DockerBuild,
    DockerRun,
    /// A Compose file: `docker compose …` with these arguments.
    Compose(Vec<String>),
    /// A new F# module (.fsproj) or Visual Basic class (.vbproj).
    NewDotnetFile,
}

/// Entries of a file's context menu.
pub fn file_menu(ui: &mut Ui, th: &Theme, path: &std::path::Path) -> Vec<TechAction> {
    let mut actions = Vec::new();
    let item = |ui: &mut Ui, glyph: &str, text: &str| widgets::menu_item(ui, th, glyph, text, "", true);
    if crate::core::docker::is_dockerfile(path) {
        if item(ui, icons::CONSTRUCTION, "Build image…") {
            actions.push(TechAction::DockerBuild);
        }
        if item(ui, icons::PLAY_ARROW, "Run… (build, then run)") {
            actions.push(TechAction::DockerRun);
        }
    }
    if crate::core::docker::is_compose_file(path) {
        for (glyph, text, verb) in [
            (icons::PLAY_ARROW, "Compose up", &["up"][..]),
            (icons::CONSTRUCTION, "Compose up (build)", &["up", "--build"][..]),
            (icons::STOP, "Compose down", &["down"][..]),
            (icons::SUBJECT, "Compose logs", &["logs", "--follow", "--tail", "200"][..]),
        ] {
            if item(ui, glyph, text) {
                actions.push(TechAction::Compose(verb.iter().map(|v| v.to_string()).collect()));
            }
        }
    }
    actions
}

/// Entries of a project's context menu.
pub fn project_menu(ui: &mut Ui, th: &Theme, project: &crate::core::project::Project) -> Vec<TechAction> {
    let mut actions = Vec::new();
    let item = |ui: &mut Ui, glyph: &str, text: &str| widgets::menu_item(ui, th, glyph, text, "", true);
    let extension = project.path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if extension == "fsproj" && item(ui, icons::NOTE_ADD, "New F# module…") {
        actions.push(TechAction::NewDotnetFile);
    }
    if extension == "vbproj" && item(ui, icons::NOTE_ADD, "New VB class…") {
        actions.push(TechAction::NewDotnetFile);
    }
    if project.is_dotnet() && item(ui, icons::ROCKET_LAUNCH, "Publish…") {
        actions.push(TechAction::Publish);
    }
    if project.is_dotnet() && item(ui, icons::DIRECTIONS_BOAT, "Add Docker support") {
        actions.push(TechAction::AddDocker);
    }
    if project.is_dotnet() && item(ui, icons::KEY, "Manage user secrets") {
        actions.push(TechAction::UserSecrets);
    }
    if crate::core::efcore::uses_ef(project) {
        let icon = egui::RichText::new(icons::DATABASE).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
        ui.menu_button((icon, egui::RichText::new("Entity Framework Core").font(widgets::body())), |ui| {
            ui.set_min_width(260.0);
            if item(ui, icons::ADD, "Add migration…") {
                actions.push(TechAction::EfCore(true));
            }
            if item(ui, icons::LIST_ALT, "Migrations, update, scripts…") {
                actions.push(TechAction::EfCore(false));
            }
        });
    }
    actions
}

/// A label and its field on one row of a form (the label is translated; one already
/// translated by the caller is drawn unchanged).
pub fn field(ui: &mut Ui, th: &Theme, label: &str, label_width: f32, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(label_width, widgets::dense(32.0)), egui::Sense::hover());
        ui.painter().text(egui::pos2(rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, tr(label), widgets::body(), th.c.on_surface_variant);
        add(ui);
    });
}

/// A chip of the editor's header (next to the breadcrumbs).
pub struct HeaderChip {
    pub glyph: &'static str,
    pub text: String,
    pub tooltip: String,
    pub selected: bool,
    pub action: ChipAction,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChipAction {
    /// A `.resx` file: the grid (`true`) or the XML text.
    ResxGrid(bool),
    /// Opens another file (code-behind, markup…).
    Open(PathBuf),
    /// Information only.
    None,
}

/// Paints the chips; returns the action of the one clicked.
pub fn header_chips(ui: &mut Ui, th: &Theme, chips: &[HeaderChip]) -> Option<ChipAction> {
    let mut clicked = None;
    for chip in chips {
        let response = widgets::chip(ui, th, Some(chip.glyph), &chip.text, chip.selected);
        let response = if chip.tooltip.is_empty() { response } else { response.on_hover_text(&chip.tooltip) };
        if response.clicked() && chip.action != ChipAction::None {
            clicked = Some(chip.action.clone());
        }
        ui.add_space(4.0);
    }
    if !chips.is_empty() {
        ui.add_space(6.0);
    }
    clicked
}

/// Sends work done off the UI thread back to the app.
pub fn send(tx: &Sender<Msg>, apply: impl FnOnce(&mut App) + Send + 'static) {
    let _ = tx.send(Msg::Analysis(Box::new(apply)));
}

/// The title row of a dialog.
pub fn dialog_title(ui: &mut Ui, th: &Theme, glyph: &str, title: &str) {
    ui.horizontal(|ui| {
        widgets::icon(ui, glyph, 24.0, th.c.secondary);
        ui.add_space(4.0);
        widgets::text(ui, title, widgets::title_large(), th.c.on_surface);
    });
    ui.add_space(6.0);
}

/// A wrapped paragraph in a dialog (translated like `field`).
pub fn paragraph(ui: &mut Ui, th: &Theme, text: &str) {
    ui.add(egui::Label::new(egui::RichText::new(tr(text)).font(widgets::body()).color(th.c.on_surface_variant)).wrap());
}

/// A modal dialog surface; `add` returns whether it stays open. Escape or a click outside
/// closes it too.
pub fn modal(ui: &Ui, th: &Theme, id: &str, width: f32, add: impl FnOnce(&mut Ui) -> bool) -> bool {
    let mut keep = true;
    let response = egui::Modal::new(Id::unique(("tech-modal", id)))
        .frame(widgets::dialog_frame(th))
        .backdrop_color(Theme::alpha(egui::Color32::BLACK, if th.dark { 0.6 } else { 0.4 }))
        .show(ui.ctx(), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 8.0;
            keep = add(ui);
        });
    keep && !response.should_close()
}

/// OK / Cancel buttons, right-aligned: `Some(true)` OK, `Some(false)` cancel.
pub fn ok_cancel(ui: &mut Ui, th: &Theme, ok: &str, enabled: bool) -> Option<bool> {
    let mut result = None;
    ui.add_space(4.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.add_enabled_ui(enabled, |ui| {
            if widgets::button(ui, th, Btn::Filled, None, ok).clicked() {
                result = Some(true);
            }
        });
        if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
            result = Some(false);
        }
    });
    result
}

impl App {
    /// The chips shown in the header of an editor tab.
    pub(super) fn tech_header_chips(&self, path: &Path) -> Vec<HeaderChip> {
        let mut chips = Vec::new();
        if crate::core::resx::is_resx(path) {
            let grid = self.resx_grid_shown(path);
            chips.push(HeaderChip { glyph: icons::TABLE, text: "Grid".into(), tooltip: tr("Edit the resources of every culture in a table").into(), selected: grid, action: ChipAction::ResxGrid(true) });
            chips.push(HeaderChip { glyph: icons::CODE, text: "XML".into(), tooltip: tr("Edit the XML of this file").into(), selected: !grid, action: ChipAction::ResxGrid(false) });
        }
        if let Some(chip) = self.xaml_counterpart_chip(path) {
            chips.push(chip);
        }
        if crate::core::usersecrets::is_secrets_file(path) {
            chips.push(HeaderChip {
                glyph: icons::KEY,
                text: "User secrets — outside the repository".into(),
                tooltip: trf("{0}\nStored in your user profile, never committed. The app reads it in the Development environment.", &[&path.display().to_string()]),
                selected: false,
                action: ChipAction::None,
            });
        }
        chips
    }

    pub(super) fn tech_header_clicked(&mut self, path: &Path, action: ChipAction) {
        match action {
            ChipAction::ResxGrid(grid) => self.resx_show_grid(path, grid),
            ChipAction::Open(file) => {
                self.open_file(&file);
            }
            ChipAction::None => {}
        }
    }

    /// Draws an editor that replaces the text view of the document (the `.resx` grid);
    /// returns false when the text editor is shown as usual.
    pub(super) fn tech_editor_view(&mut self, ui: &mut Ui, th: &Theme, active: usize) -> bool {
        let Some(path) = self.docs.get(active).map(|d| d.path.clone()) else { return false };
        if crate::core::resx::is_resx(&path) && self.resx_grid_shown(&path) {
            self.resx_view(ui, th, active);
            return true;
        }
        false
    }

    /// A document was written to disk.
    pub(super) fn tech_file_saved(&mut self, path: &Path) {
        if crate::core::resx::is_resx(path) {
            self.resx_saved(path);
        }
    }

    /// Changes kept outside the document's buffer (culture files of a `.resx` grid).
    pub(super) fn tech_unsaved(&self, path: &Path) -> bool {
        crate::core::resx::is_resx(path) && self.resx_pending(path)
    }

    /// Windows and dialogs of these features, drawn each frame.
    pub(super) fn tech_ui(&mut self, ui: &mut Ui, th: &Theme) {
        self.resx_frame(ui, th);
        self.ef_window_ui(ui, th);
        self.publish_window_ui(ui, th);
        self.docker_dialog_ui(ui, th);
        self.server_dialogs(ui, th);
        self.kinds_frame(ui, th);
        if self.tech.fsac_installing && self.sdk.busy_tool.is_none() {
            self.tech.fsac_installing = false;
            self.servers.remove(&crate::core::toolchain::ServerKind::FSharp);
            self.ensure_language_servers();
        }
    }

    /// An entry of an explorer context menu (`path`: the project or file).
    pub(super) fn tech_action(&mut self, path: PathBuf, action: TechAction) {
        match action {
            TechAction::EfCore(add) => self.open_ef_window(&path, add),
            TechAction::UserSecrets => self.manage_user_secrets(&path),
            TechAction::Publish => self.open_publish_window(&path),
            TechAction::AddDocker => self.add_docker_support(&path),
            TechAction::DockerBuild => self.docker_build_dialog(&path),
            TechAction::DockerRun => {
                let tag = crate::core::docker::default_tag(&path);
                self.docker_run_dialog(tag, Some(&path));
            }
            TechAction::NewDotnetFile => self.new_dotnet_file(&path),
            TechAction::Compose(verb) => {
                let verb: Vec<&str> = verb.iter().map(String::as_str).collect();
                self.compose_command(&path, &verb);
            }
        }
    }

    /// Settings > SDKs > .NET: the .NET tools these features install.
    pub(super) fn tech_sdk_section(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        ui.add_space(6.0);
        widgets::section(ui, th, ".NET tools");
        let mut install = None;
        for tool in [crate::core::efcore::TOOL, crate::core::dotnettool::FSAUTOCOMPLETE] {
            let (rect, _) = widgets::row(ui, th, ("dotnet-tool", tool.package), 46.0, false);
            let version = tool.version(&self.paths);
            let (glyph, color) = if version.is_some() { (icons::CHECK_CIRCLE, c.success) } else { (icons::RADIO_BUTTON_UNCHECKED, c.outline) };
            widgets::paint_icon(ui, egui::Rect::from_center_size(egui::pos2(rect.left() + 22.0, rect.center().y), egui::Vec2::splat(20.0)), glyph, 18.0, color);
            let title = match &version {
                Some(v) => format!("{} {v}", tr(tool.title)),
                None => tr(tool.title).to_string(),
            };
            ui.painter().text(egui::pos2(rect.left() + 42.0, rect.top() + 15.0), egui::Align2::LEFT_CENTER, title, widgets::label(), c.on_surface);
            let detail = if version.is_some() { tool.dir(&self.paths).display().to_string() } else { trf("Installed on demand from NuGet into {0}", &[&tool.dir(&self.paths).display().to_string()]) };
            widgets::paint_text_clipped(ui, egui::pos2(rect.left() + 42.0, rect.top() + 33.0), rect.width() - 100.0, &detail, widgets::mono(10.5), c.on_surface_variant);
            let button = egui::Rect::from_center_size(egui::pos2(rect.right() - 26.0, rect.center().y), egui::Vec2::splat(30.0));
            let response = ui.interact(button, ui.scope_id().with(("dotnet-tool-install", tool.package)), egui::Sense::click());
            if response.hovered() {
                ui.painter().circle_filled(button.center(), 15.0, Theme::alpha(c.primary, 0.12));
            }
            widgets::paint_icon(ui, button, if version.is_some() { icons::UPDATE } else { icons::DOWNLOAD }, 19.0, c.primary);
            if response.on_hover_text(tr(if version.is_some() { "Update" } else { "Install" })).clicked() {
                install = Some(tool);
            }
        }
        if let Some(tool) = install {
            if tool == crate::core::efcore::TOOL {
                self.install_ef_tool();
            } else {
                self.install_fsautocomplete();
                self.tech.fsac_installing = true;
            }
        }
    }
}
