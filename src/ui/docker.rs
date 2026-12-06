//! The Docker tool window (containers, images, volumes, networks, Compose projects through the
//! `docker` command line, refreshed every few seconds while it is shown, off the UI thread),
//! the Dockerfile / Compose entries of the explorer (build, run, up, down, logs: in the
//! integrated terminal) and "Add Docker support" for a .NET project.

use super::app::App;
use super::icons;
use super::tech;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::docker::{self, ComposeProject, Container, Image, Network, Problem, RunOptions, Volume};
use crate::core::i18n::{tr, trf};
use crate::core::process::{self, ProcessSpec};
use egui::{Align, Layout, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

const REFRESH_SECONDS: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DockerTab {
    #[default]
    Containers,
    Images,
    Volumes,
    Networks,
    Compose,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub volumes: Vec<Volume>,
    pub networks: Vec<Network>,
    pub compose: Vec<ComposeProject>,
}

pub enum DockerDialog {
    Build { dockerfile: PathBuf, context: String, tag: String },
    Run { image: String, name: String, ports: String, environment: String, remove: bool, detach: bool, build: Option<(PathBuf, PathBuf)> },
    Remove { what: &'static str, args: Vec<String>, label: String },
}

#[derive(Default)]
pub struct DockerView {
    pub tab: DockerTab,
    pub data: Option<Result<Snapshot, Problem>>,
    pub loading: bool,
    pub refreshed_at: Option<f64>,
    pub filter: String,
    pub dialog: Option<DockerDialog>,
    /// A command running (start, stop, remove…).
    pub busy: Option<String>,
}

/// `docker …` with the IDE's environment (DOCKER_HOST and friends are inherited).
fn docker_spec(args: &[String], cwd: Option<&Path>) -> ProcessSpec {
    let program = crate::core::toolchain::which("docker", std::env::var("PATH").ok().as_deref()).unwrap_or_else(|| PathBuf::from("docker"));
    ProcessSpec { program, args: args.to_vec(), cwd: cwd.map(Path::to_path_buf), env: Default::default() }
}

/// Runs `docker` and returns its standard output, or what went wrong.
fn docker_output(args: &[&str]) -> Result<String, Problem> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    match process::capture(&docker_spec(&args, None)) {
        Err(_) => Err(Problem::NoCli),
        Ok(out) if out.code == 0 => Ok(out.stdout),
        Ok(out) => Err(Problem::from_stderr(if out.stderr.trim().is_empty() { &out.stdout } else { &out.stderr })),
    }
}

fn read_snapshot() -> Result<Snapshot, Problem> {
    let containers = docker::parse_containers(&docker_output(&["ps", "--all", "--no-trunc=false", "--format", "{{json .}}"])?);
    let images = docker::parse_images(&docker_output(&["images", "--format", "{{json .}}"]).unwrap_or_default());
    let volumes = docker::parse_volumes(&docker_output(&["volume", "ls", "--format", "{{json .}}"]).unwrap_or_default());
    let networks = docker::parse_networks(&docker_output(&["network", "ls", "--format", "{{json .}}"]).unwrap_or_default());
    // Compose v2 is a plugin: absent on some installations.
    let compose = docker::parse_compose_projects(&docker_output(&["compose", "ls", "--all", "--format", "json"]).unwrap_or_default());
    Ok(Snapshot { containers, images, volumes, networks, compose })
}

impl App {
    fn docker_refresh(&mut self) {
        if self.tech.docker.loading {
            return;
        }
        self.tech.docker.loading = true;
        self.tech.docker.refreshed_at = Some(self.ctx.input(|i| i.time));
        self.spawn(move |tx, _| {
            let result = read_snapshot();
            tech::send(tx, move |app| {
                app.tech.docker.loading = false;
                app.tech.docker.data = Some(result);
            });
        });
    }

    /// A short `docker` command in the background, then a refresh.
    fn docker_action(&mut self, title: String, args: Vec<String>) {
        self.tech.docker.busy = Some(title.clone());
        self.spawn(move |tx, _| {
            let result = process::capture(&docker_spec(&args, None));
            tech::send(tx, move |app| {
                app.tech.docker.busy = None;
                match result {
                    Ok(out) if out.code == 0 => {}
                    Ok(out) => app.error(format!("{title}: {}", out.stderr.trim())),
                    Err(error) => app.error(format!("{title}: {error}")),
                }
                app.tech.docker.loading = false;
                app.docker_refresh();
            });
        });
    }

    /// A `docker …` command line in a new terminal (logs, exec, build, run, compose).
    fn docker_in_terminal(&mut self, args: &[String], cwd: Option<&Path>) {
        let line = docker::command_line(args);
        self.run_in_terminal(&line, cwd, false);
    }

    /// `docker inspect` in a read-only editor tab.
    fn docker_inspect(&mut self, id: String, name: String) {
        let dir = self.paths.cache.join("docker");
        self.spawn(move |tx, _| {
            let result = docker_output(&["inspect", &id]).map_err(|p| p.message()).and_then(|text| {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let file = dir.join(format!("{}.inspect.json", name.replace(['/', '\\', ':'], "_")));
                std::fs::write(&file, text).map_err(|e| e.to_string())?;
                Ok(file)
            });
            tech::send(tx, move |app| match result {
                Ok(file) => {
                    if app.open_file(&file) {
                        if let Some(doc) = app.docs.iter_mut().find(|d| d.path == file) {
                            doc.read_only = true;
                        }
                    }
                }
                Err(error) => app.error(error),
            });
        });
    }

    // -------------------------------------------------------------- explorer entries

    pub(super) fn docker_build_dialog(&mut self, dockerfile: &Path) {
        let context = self.solution.as_ref().map(|s| s.root.clone()).filter(|root| dockerfile.starts_with(root) && !dockerfile.parent().is_some_and(|p| p == root.as_path()) && dockerfile_copies_from_root(dockerfile)).unwrap_or_else(|| dockerfile.parent().unwrap_or(Path::new(".")).to_path_buf());
        self.tech.docker.dialog = Some(DockerDialog::Build { dockerfile: dockerfile.to_path_buf(), context: context.to_string_lossy().to_string(), tag: docker::default_tag(dockerfile) });
    }

    pub(super) fn docker_run_dialog(&mut self, image: String, dockerfile: Option<&Path>) {
        let (ports, build) = match dockerfile {
            Some(file) => {
                let text = std::fs::read_to_string(file).unwrap_or_default();
                let ports = docker::exposed_ports(&text).iter().map(|p| format!("{p}:{p}")).collect::<Vec<_>>().join(", ");
                let context = self.solution.as_ref().map(|s| s.root.clone()).filter(|root| file.starts_with(root) && dockerfile_copies_from_root(file)).unwrap_or_else(|| file.parent().unwrap_or(Path::new(".")).to_path_buf());
                (ports, Some((file.to_path_buf(), context)))
            }
            None => (String::new(), None),
        };
        let name = image.rsplit('/').next().unwrap_or(&image).split(':').next().unwrap_or("app").to_string();
        self.tech.docker.dialog = Some(DockerDialog::Run { image, name, ports, environment: String::new(), remove: true, detach: false, build });
    }

    pub(super) fn compose_command(&mut self, file: &Path, verb: &[&str]) {
        self.docker_in_terminal(&docker::compose_arguments(file, verb), file.parent());
        self.tech.docker.refreshed_at = None;
    }

    /// Writes a Dockerfile (and a .dockerignore at the build context) for a .NET project.
    pub(super) fn add_docker_support(&mut self, project_path: &Path) {
        let Some(solution) = self.solution.clone() else { return };
        let Some(project) = solution.projects.iter().find(|p| p.path == project_path) else { return };
        let dockerfile = project.dir().join("Dockerfile");
        if dockerfile.exists() {
            self.toast("The project already has a Dockerfile.", None);
            self.open_file(&dockerfile);
            return;
        }
        let context = solution.root.clone();
        let references = docker::transitive_references(project, &solution.projects);
        let text = docker::dotnet_dockerfile(project, &context, &references);
        if let Err(error) = std::fs::write(&dockerfile, text) {
            self.error(trf("Could not write {0}: {1}", &[&dockerfile.display().to_string(), &error.to_string()]));
            return;
        }
        let ignore = context.join(".dockerignore");
        if !ignore.exists() {
            let _ = std::fs::write(&ignore, docker::DOCKERIGNORE);
        }
        self.files_changed(&[dockerfile.clone(), ignore]);
        self.open_file(&dockerfile);
        self.toast(trf("Dockerfile added. Build it from the solution folder: right click > Build image… (context {0}).", &[&context.display().to_string()]), Some(crate::core::build::Severity::Info));
    }

    // ------------------------------------------------------------------ tool window

    pub(super) fn docker_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let now = ui.input(|i| i.time);
        if self.tech.docker.refreshed_at.is_none_or(|at| now - at > REFRESH_SECONDS) {
            self.docker_refresh();
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(REFRESH_SECONDS));
        let mut act: Option<PanelAct> = None;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            let counts = self.tech.docker.data.as_ref().and_then(|d| d.as_ref().ok()).map(|s| [s.containers.len(), s.images.len(), s.volumes.len(), s.networks.len(), s.compose.len()]).unwrap_or_default();
            for (index, (tab, glyph, label)) in [
                (DockerTab::Containers, icons::DEPLOYED_CODE, "Containers"),
                (DockerTab::Images, icons::INVENTORY_2, "Images"),
                (DockerTab::Volumes, icons::STORAGE, "Volumes"),
                (DockerTab::Networks, icons::LAN, "Networks"),
                (DockerTab::Compose, icons::WIDGETS, "Compose"),
            ]
            .into_iter()
            .enumerate()
            {
                let badge = (counts[index] > 0).then_some((counts[index], c.secondary));
                if widgets::tab(ui, &th, Some(glyph), label, badge, self.tech.docker.tab == tab).clicked() {
                    self.tech.docker.tab = tab;
                }
            }
            ui.add_space(8.0);
            widgets::text_field(ui, &th, &mut self.tech.docker.filter, "Filter", Some(icons::FILTER_LIST), 180.0, true);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                if self.tech.docker.loading || self.tech.docker.busy.is_some() {
                    widgets::progress(ui, &th, None, 50.0);
                } else if widgets::icon_button(ui, &th, icons::REFRESH, "Refresh").clicked() {
                    act = Some(PanelAct::Refresh);
                }
                if let Some(busy) = &self.tech.docker.busy {
                    widgets::text(ui, format!("{busy}…"), widgets::small(), c.on_surface_variant);
                }
            });
        });
        let snapshot = match &self.tech.docker.data {
            None => {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| widgets::text(ui, "Asking Docker…", widgets::body(), c.on_surface_variant));
                return;
            }
            Some(Err(problem)) => {
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    widgets::icon(ui, icons::DIRECTIONS_BOAT, 40.0, c.outline);
                    let title = match problem {
                        Problem::NoCli => "Docker is not installed",
                        Problem::NoDaemon(_) => "Docker is not running",
                        Problem::Other(_) => "Docker reported an error",
                    };
                    widgets::text(ui, title, widgets::title(), c.on_surface);
                    let message = match problem {
                        Problem::NoDaemon(detail) => trf("Docker is installed but its daemon does not answer: start Docker Desktop, or the docker service (sudo systemctl start docker).\n{0}", &[detail]),
                        _ => tr(&problem.message()).to_string(),
                    };
                    ui.add(egui::Label::new(egui::RichText::new(message).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    ui.add_space(6.0);
                    if widgets::button(ui, &th, Btn::Tonal, Some(icons::REFRESH), "Try again").clicked() {
                        act = Some(PanelAct::Refresh);
                    }
                });
                if let Some(PanelAct::Refresh) = act {
                    self.tech.docker.data = None;
                    self.docker_refresh();
                }
                return;
            }
            Some(Ok(snapshot)) => snapshot.clone(),
        };
        let filter = self.tech.docker.filter.to_lowercase();
        let matches = |parts: &[&str]| filter.is_empty() || parts.iter().any(|p| p.to_lowercase().contains(&filter));
        let row_height = widgets::dense(40.0);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            match self.tech.docker.tab {
                DockerTab::Containers => {
                    let list: Vec<&Container> = snapshot.containers.iter().filter(|x| matches(&[&x.name, &x.image, &x.ports, x.compose_project.as_deref().unwrap_or("")])).collect();
                    if list.is_empty() {
                        empty(ui, &th, "No container.");
                    }
                    for container in list {
                        let (rect, response) = widgets::row(ui, &th, ("docker-container", &container.id), row_height, false);
                        let (glyph, color) = if container.is_running() { (icons::PLAY_CIRCLE, c.success) } else if container.state == "paused" { (icons::PAUSE, c.warning) } else { (icons::STOP_CIRCLE, c.outline) };
                        widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0)), glyph, 17.0, color);
                        let title = match &container.compose_project {
                            Some(project) => format!("{}   ({project})", container.name),
                            None => container.name.clone(),
                        };
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.32), rect.width() * 0.45, &title, widgets::label(), c.on_surface);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.72), rect.width() * 0.45, &format!("{}  ·  {}", container.image, container.status), widgets::small(), c.on_surface_variant);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + rect.width() * 0.5, rect.center().y), rect.width() * 0.3, &container.ports, widgets::mono(11.0), c.on_surface_variant);
                        // Quick actions on the right.
                        let mut x = rect.right() - 20.0;
                        let quick: Vec<(&str, &str, &str)> = if container.is_running() {
                            vec![(icons::TERMINAL, "Shell in the container (docker exec)", "exec"), (icons::SUBJECT, "Logs (follow)", "logs"), (icons::RESTART_ALT, "Restart", "restart"), (icons::STOP, "Stop", "stop")]
                        } else {
                            vec![(icons::SUBJECT, "Logs", "logs"), (icons::PLAY_ARROW, "Start", "start")]
                        };
                        for (glyph, tip, action) in quick {
                            let button = egui::Rect::from_center_size(pos2(x, rect.center().y), vec2(26.0, 26.0));
                            let click = ui.interact(button, ui.scope_id().with(("docker-quick", &container.id, action)), egui::Sense::click());
                            if click.hovered() {
                                ui.painter().circle_filled(button.center(), 13.0, Theme::alpha(c.primary, 0.12));
                            }
                            widgets::paint_icon(ui, button, glyph, 17.0, c.on_surface_variant);
                            if click.on_hover_text(tr(tip)).clicked() {
                                act = Some(PanelAct::Container(action, container.clone()));
                            }
                            x -= 30.0;
                        }
                        response.context_menu(|ui| {
                            ui.set_min_width(230.0);
                            let running = container.is_running();
                            for (glyph, text, action, enabled) in [
                                (icons::PLAY_ARROW, "Start", "start", !running),
                                (icons::STOP, "Stop", "stop", running),
                                (icons::RESTART_ALT, "Restart", "restart", running),
                                (icons::SUBJECT, "Logs (in a terminal)", "logs", true),
                                (icons::TERMINAL, "Shell (docker exec -it)", "exec", running),
                                (icons::DATA_OBJECT, "Inspect", "inspect", true),
                                (icons::DELETE, "Remove…", "remove", true),
                            ] {
                                if widgets::menu_item(ui, &th, glyph, text, "", enabled) {
                                    act = Some(PanelAct::Container(action, container.clone()));
                                }
                            }
                            if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy the id", "", true) {
                                ui.ctx().copy_text(container.id.clone());
                            }
                        });
                    }
                }
                DockerTab::Images => {
                    let list: Vec<&Image> = snapshot.images.iter().filter(|x| matches(&[&x.repository, &x.tag, &x.id])).collect();
                    if list.is_empty() {
                        empty(ui, &th, "No image.");
                    }
                    for image in list {
                        let (rect, response) = widgets::row(ui, &th, ("docker-image", &image.id, &image.tag), row_height, false);
                        widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0)), icons::INVENTORY_2, 17.0, c.primary);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.32), rect.width() - 120.0, &image.reference(), widgets::label(), c.on_surface);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.72), rect.width() - 120.0, &format!("{}  ·  {}  ·  {}", image.id, image.size, image.created), widgets::small(), c.on_surface_variant);
                        let button = egui::Rect::from_center_size(pos2(rect.right() - 20.0, rect.center().y), vec2(26.0, 26.0));
                        let click = ui.interact(button, ui.scope_id().with(("docker-image-run", &image.id, &image.tag)), egui::Sense::click());
                        widgets::paint_icon(ui, button, icons::PLAY_ARROW, 18.0, if click.hovered() { c.primary } else { c.on_surface_variant });
                        if click.on_hover_text(tr("Run a container of this image…")).clicked() {
                            act = Some(PanelAct::RunImage(image.reference()));
                        }
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, &th, icons::PLAY_ARROW, "Run…", "", true) {
                                act = Some(PanelAct::RunImage(image.reference()));
                            }
                            if widgets::menu_item(ui, &th, icons::DATA_OBJECT, "Inspect", "", true) {
                                act = Some(PanelAct::Inspect(image.id.clone(), image.reference()));
                            }
                            if widgets::menu_item(ui, &th, icons::DELETE, "Remove…", "", true) {
                                act = Some(PanelAct::Remove("image", vec!["rmi".into(), image.reference()], image.reference()));
                            }
                        });
                    }
                }
                DockerTab::Volumes => {
                    let list: Vec<&Volume> = snapshot.volumes.iter().filter(|x| matches(&[&x.name, &x.driver])).collect();
                    if list.is_empty() {
                        empty(ui, &th, "No volume.");
                    }
                    for volume in list {
                        let (rect, response) = widgets::row(ui, &th, ("docker-volume", &volume.name), row_height, false);
                        widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0)), icons::STORAGE, 17.0, c.primary);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.32), rect.width() - 60.0, &volume.name, widgets::label(), c.on_surface);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.72), rect.width() - 60.0, &format!("{}  ·  {}", volume.driver, volume.mountpoint), widgets::small(), c.on_surface_variant);
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, &th, icons::DATA_OBJECT, "Inspect", "", true) {
                                act = Some(PanelAct::Inspect(volume.name.clone(), format!("volume-{}", volume.name)));
                            }
                            if widgets::menu_item(ui, &th, icons::DELETE, "Remove…", "", true) {
                                act = Some(PanelAct::Remove("volume", vec!["volume".into(), "rm".into(), volume.name.clone()], volume.name.clone()));
                            }
                        });
                    }
                }
                DockerTab::Networks => {
                    for network in snapshot.networks.iter().filter(|x| matches(&[&x.name, &x.driver])) {
                        let (rect, response) = widgets::row(ui, &th, ("docker-network", &network.id), row_height, false);
                        widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0)), icons::LAN, 17.0, c.primary);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.32), rect.width() - 60.0, &network.name, widgets::label(), c.on_surface);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.72), rect.width() - 60.0, &format!("{}  ·  {}  ·  {}", network.driver, network.scope, network.id), widgets::small(), c.on_surface_variant);
                        let builtin = matches!(network.name.as_str(), "bridge" | "host" | "none");
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, &th, icons::DATA_OBJECT, "Inspect", "", true) {
                                act = Some(PanelAct::Inspect(network.id.clone(), format!("network-{}", network.name)));
                            }
                            if widgets::menu_item(ui, &th, icons::DELETE, "Remove…", "", !builtin) {
                                act = Some(PanelAct::Remove("network", vec!["network".into(), "rm".into(), network.name.clone()], network.name.clone()));
                            }
                        });
                    }
                }
                DockerTab::Compose => {
                    if snapshot.compose.is_empty() {
                        empty(ui, &th, "No Compose project. Right click a compose.yaml in the explorer > Compose up.");
                    }
                    for project in snapshot.compose.iter().filter(|x| matches(&[&x.name])) {
                        let (rect, response) = widgets::row(ui, &th, ("docker-compose", &project.name), row_height, false);
                        let running = project.status.starts_with("running");
                        widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0)), icons::WIDGETS, 17.0, if running { c.success } else { c.outline });
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.32), rect.width() - 60.0, &format!("{}  ·  {}", project.name, project.status), widgets::label(), c.on_surface);
                        let files = project.config_files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ");
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 36.0, rect.top() + rect.height() * 0.72), rect.width() - 60.0, &files, widgets::small(), c.on_surface_variant);
                        let services: Vec<&Container> = snapshot.containers.iter().filter(|x| x.compose_project.as_deref() == Some(project.name.as_str())).collect();
                        let file = project.config_files.first().cloned();
                        response.on_hover_text(services.iter().map(|s| format!("{} — {}", s.compose_service.clone().unwrap_or_else(|| s.name.clone()), s.status)).collect::<Vec<_>>().join("\n")).context_menu(|ui| {
                            ui.set_min_width(220.0);
                            if let Some(file) = &file {
                                for (glyph, text, verb) in [(icons::PLAY_ARROW, "Up", &["up"][..]), (icons::CONSTRUCTION, "Up (build)", &["up", "--build"][..]), (icons::SUBJECT, "Logs", &["logs", "--follow", "--tail", "200"][..]), (icons::RESTART_ALT, "Restart", &["restart"][..]), (icons::STOP, "Down", &["down"][..])] {
                                    if widgets::menu_item(ui, &th, glyph, text, "", true) {
                                        act = Some(PanelAct::Compose(file.clone(), verb.iter().map(|v| v.to_string()).collect()));
                                    }
                                }
                                if widgets::menu_item(ui, &th, icons::EDIT, "Open the Compose file", "", true) {
                                    act = Some(PanelAct::Open(file.clone()));
                                }
                            }
                        });
                    }
                }
            }
        });
        match act {
            Some(PanelAct::Refresh) => {
                self.tech.docker.loading = false;
                self.docker_refresh();
            }
            Some(PanelAct::Container(action, container)) => match action {
                "logs" | "exec" => self.docker_in_terminal(&docker::container_command(action, &container.id), None),
                "inspect" => self.docker_inspect(container.id.clone(), container.name.clone()),
                "remove" => self.tech.docker.dialog = Some(DockerDialog::Remove { what: "container", args: docker::container_command("remove", &container.id), label: container.name.clone() }),
                other => self.docker_action(format!("docker {other} {}", container.name), docker::container_command(other, &container.id)),
            },
            Some(PanelAct::RunImage(image)) => self.docker_run_dialog(image, None),
            Some(PanelAct::Inspect(id, name)) => self.docker_inspect(id, name),
            Some(PanelAct::Remove(what, args, label)) => self.tech.docker.dialog = Some(DockerDialog::Remove { what, args, label }),
            Some(PanelAct::Compose(file, verb)) => {
                let verb: Vec<&str> = verb.iter().map(String::as_str).collect();
                self.compose_command(&file, &verb);
            }
            Some(PanelAct::Open(file)) => {
                self.open_file(&file);
            }
            None => {}
        }
    }

    /// The build, run and remove dialogs (drawn each frame).
    pub(super) fn docker_dialog_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut dialog) = self.tech.docker.dialog.take() else { return };
        let c = th.c;
        let mut result = None;
        let keep = match &mut dialog {
            DockerDialog::Build { dockerfile, context, tag } => tech::modal(ui, th, "docker-build", 520.0, |ui| {
                tech::dialog_title(ui, th, icons::CONSTRUCTION, "Build image");
                widgets::text(ui, dockerfile.display().to_string(), widgets::small(), c.on_surface_variant);
                tech::field(ui, th, "Tag", 110.0, |ui| {
                    widgets::text_field(ui, th, tag, "name:tag", None, 360.0, false);
                });
                tech::field(ui, th, "Context", 110.0, |ui| {
                    widgets::text_field(ui, th, context, "Folder sent to the daemon", None, 320.0, false);
                    if widgets::icon_button(ui, th, icons::FOLDER_OPEN, "Choose the folder").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().set_directory(context.as_str()).pick_folder() {
                            *context = folder.to_string_lossy().to_string();
                        }
                    }
                });
                widgets::text(ui, "Runs in a terminal: docker build -t <tag> -f <Dockerfile> <context>", widgets::small(), c.outline);
                result = tech::ok_cancel(ui, th, "Build", !context.trim().is_empty());
                result.is_none()
            }),
            DockerDialog::Run { image, name, ports, environment, remove, detach, build } => tech::modal(ui, th, "docker-run", 540.0, |ui| {
                tech::dialog_title(ui, th, icons::PLAY_ARROW, "Run a container");
                tech::field(ui, th, "Image", 110.0, |ui| {
                    widgets::text_field(ui, th, image, "name:tag", None, 380.0, false);
                });
                tech::field(ui, th, "Name", 110.0, |ui| {
                    widgets::text_field(ui, th, name, "Container name (optional)", None, 380.0, false);
                });
                tech::field(ui, th, "Ports", 110.0, |ui| {
                    widgets::text_field(ui, th, ports, "host:container, e.g. 8080:8080, 8443:443", None, 380.0, false);
                });
                ui.horizontal_top(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(110.0, 28.0), egui::Sense::hover());
                    ui.painter().text(pos2(rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, tr("Environment"), widgets::body(), c.on_surface_variant);
                    ui.add(egui::TextEdit::multiline(environment).font(widgets::mono(12.5)).desired_rows(3).desired_width(380.0).hint_text(tr("KEY=value, one per line")));
                });
                tech::field(ui, th, "Options", 110.0, |ui| {
                    if widgets::chip(ui, th, remove.then_some(icons::CHECK), "Remove when it stops (--rm)", *remove).clicked() {
                        *remove = !*remove;
                    }
                    if widgets::chip(ui, th, detach.then_some(icons::CHECK), "In the background (-d)", *detach).clicked() {
                        *detach = !*detach;
                    }
                });
                if let Some((file, context)) = build {
                    widgets::text(ui, trf("Built first from {0} (context {1}).", &[&file.display().to_string(), &context.display().to_string()]), widgets::small(), c.outline);
                }
                result = tech::ok_cancel(ui, th, "Run", !image.trim().is_empty());
                result.is_none()
            }),
            DockerDialog::Remove { what, label, .. } => tech::modal(ui, th, "docker-remove", 420.0, |ui| {
                tech::dialog_title(ui, th, icons::DELETE, &format!("Remove the {what}?"));
                tech::paragraph(ui, th, &trf("{0} will be removed (forced for a running container).", &[label.as_str()]));
                result = tech::ok_cancel(ui, th, "Remove", true);
                result.is_none()
            }),
        };
        match (result, dialog) {
            (Some(true), DockerDialog::Build { dockerfile, context, tag }) => {
                let args = docker::build_arguments(&dockerfile, Path::new(context.trim()), &tag);
                self.docker_in_terminal(&args, Some(Path::new(context.trim())));
            }
            (Some(true), DockerDialog::Run { image, name, ports, environment, remove, detach, build }) => {
                let options = RunOptions { image: image.clone(), name, ports: ports.split([',', ' ']).map(str::to_string).collect(), environment: environment.lines().map(str::to_string).collect(), remove, detach };
                let run = docker::command_line(&docker::run_arguments(&options));
                let line = match build {
                    Some((file, context)) => format!("{} && {run}", docker::command_line(&docker::build_arguments(&file, &context, &image))),
                    None => run,
                };
                self.run_in_terminal(&line, None, false);
            }
            (Some(true), DockerDialog::Remove { what, args, label }) => self.docker_action(trf(&format!("Remove {what} {{0}}"), &[&label]), args),
            (None, dialog) if keep => self.tech.docker.dialog = Some(dialog),
            _ => {}
        }
        self.tech.docker.refreshed_at = self.tech.docker.refreshed_at.map(|t| t - REFRESH_SECONDS / 2.0);
    }
}

/// A Dockerfile written for the solution's folder (it copies project paths with folders,
/// as generated by Visual Studio and "Add Docker support").
fn dockerfile_copies_from_root(dockerfile: &Path) -> bool {
    let text = std::fs::read_to_string(dockerfile).unwrap_or_default();
    text.lines().any(|l| {
        let l = l.trim();
        l.starts_with("COPY [\"") && l.split('"').nth(1).is_some_and(|src| src.contains('/') && src.ends_with("proj"))
    })
}

enum PanelAct {
    Refresh,
    Container(&'static str, Container),
    RunImage(String),
    Inspect(String, String),
    Remove(&'static str, Vec<String>, String),
    Compose(PathBuf, Vec<String>),
    Open(PathBuf),
}

fn empty(ui: &mut Ui, th: &Theme, text: &str) {
    ui.add_space(12.0);
    widgets::text(ui, format!("   {}", tr(text)), widgets::small(), th.c.on_surface_variant);
}
