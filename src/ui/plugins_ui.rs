//! Plugins in the interface: Settings > Plugins (list, enable, reload, new plugin, new external
//! tool), Tools > External Tools and the editor / explorer menus, running a tool (macros,
//! `$Prompt$`, save all, terminal or Tools log), the trust asked once for a solution's own
//! plugins, file templates, and the language servers plugins declare.

use super::app::{App, Log, LspState, Msg, Tool};
use super::icons;
use super::keymap::{self, Action, Command};
use super::servers::LangServer;
use super::theme::{Theme, ThemePreset};
use super::widgets::{self, Btn};
use crate::core::build::OutputKind;
use crate::core::db::keys;
use crate::core::lsp::{self, LspClient, LspLaunch};
use crate::core::plugins::{self, ExternalTool, MacroContext, Plugin, Quoting, RunIn, Source, ToolRef};
use crate::core::toolchain::{self, ServerKind};
use egui::{Align, Id, Key, Layout, Ui, vec2};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Asked from menus that have no access to the App (editor, explorer): picked up next frame.
enum Request {
    /// Run a tool, on this file rather than the active document's.
    Tool(String, Option<PathBuf>),
    /// Create a file from a template (plugin id, template index) in a folder.
    NewFile(PathBuf, String, usize),
}

static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());

fn request(request: Request) {
    if let Ok(mut list) = REQUESTS.lock() {
        list.push(request);
    }
}

/// The external tools a plugin offers in the editor's right-click menu.
pub fn editor_menu_tools(ui: &mut Ui, th: &Theme) {
    let tools: Vec<ToolRef> = plugins::tools(&plugins::registry()).into_iter().filter(|t| t.tool.in_menu("editor")).collect();
    if tools.is_empty() {
        return;
    }
    ui.separator();
    for tool in tools {
        if widgets::menu_item(ui, th, icons::BUILD, &tool.tool.name, "", true) {
            request(Request::Tool(tool.id.clone(), None));
        }
    }
}

/// The external tools offered in the explorer's right-click menu, for that file or folder.
pub fn explorer_menu_tools(ui: &mut Ui, th: &Theme, path: &Path) {
    let tools: Vec<ToolRef> = plugins::tools(&plugins::registry()).into_iter().filter(|t| t.tool.in_menu("explorer")).collect();
    if tools.is_empty() {
        return;
    }
    for tool in tools {
        if widgets::menu_item(ui, th, icons::BUILD, &tool.tool.name, "", true) {
            request(Request::Tool(tool.id.clone(), Some(path.to_path_buf())));
        }
    }
    ui.separator();
}

/// "New from template" in the explorer, when plugins bring file templates.
pub fn explorer_file_templates(ui: &mut Ui, th: &Theme, directory: &Path) {
    let registry = plugins::registry();
    let templates: Vec<(String, usize, String, String)> = registry
        .iter()
        .filter(|p| p.active())
        .flat_map(|p| p.manifest.file_templates.iter().enumerate().filter(|(_, t)| !t.name.trim().is_empty() && !t.extension.trim().is_empty()).map(move |(i, t)| (p.id.clone(), i, t.name.clone(), t.extension.clone())))
        .collect();
    if templates.is_empty() {
        return;
    }
    let icon = egui::RichText::new(icons::NOTE_ADD).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
    ui.menu_button((icon, egui::RichText::new(crate::core::i18n::tr("New from template")).font(widgets::body())), |ui| {
        ui.set_min_width(220.0);
        for (plugin, index, name, extension) in templates {
            if widgets::menu_item(ui, th, icons::DESCRIPTION, &format!("{name} (.{extension})"), "", true) {
                request(Request::NewFile(directory.to_path_buf(), plugin, index));
            }
        }
    });
}

/// A tool waiting for the user before it runs.
struct PendingRun {
    tool: ToolRef,
    file: Option<PathBuf>,
    /// The solution plugin is not trusted yet.
    trust: bool,
    /// `$Prompt$`: the value being typed (None when the tool has no prompt).
    prompt: Option<String>,
    /// Frames left during which the field is given the focus (the modal settles its position,
    /// and so its field's id, over the first frames).
    focus: u8,
}

/// A language server of a solution plugin that waits for the user's trust.
struct PendingServer {
    plugin_dir: PathBuf,
    fingerprint: String,
    name: String,
}

/// A file being created from a template: its folder, the template, the name typed.
struct NewFile {
    directory: PathBuf,
    extension: String,
    body: String,
    name: String,
    /// Frames left during which the field is given the focus (the modal settles its position,
    /// and so its field's id, over the first frames).
    focus: u8,
}

/// The external tool being written in Settings > Plugins.
#[derive(Default)]
struct ToolForm {
    tool: ExternalTool,
    editor_menu: bool,
    explorer_menu: bool,
    error: Option<String>,
}

#[derive(Default)]
pub struct PluginsState {
    /// The solution root the plugins were last read for (None: never read).
    loaded_for: Option<Option<PathBuf>>,
    loading: bool,
    pending: Option<PendingRun>,
    pending_server: Option<PendingServer>,
    new_file: Option<NewFile>,
    new_plugin: String,
    form: Option<ToolForm>,
}

impl App {
    fn solution_root(&self) -> Option<PathBuf> {
        self.solution.as_ref().map(|s| s.root.clone())
    }

    fn plugins_global_dir(&self) -> PathBuf {
        plugins::global_dir(&self.paths.base)
    }

    fn string_list(&self, key: &str) -> Vec<String> {
        serde_json::from_str(&self.db.setting_or(key, "[]")).unwrap_or_default()
    }

    /// Every frame: plugins are read again when the solution changes, and the requests of the
    /// editor and explorer menus are handled.
    pub(super) fn track_plugins(&mut self) {
        let root = self.solution_root();
        if !self.plugins.loading && self.plugins.loaded_for.as_ref() != Some(&root) {
            self.reload_plugins();
        }
        let requests: Vec<Request> = REQUESTS.lock().map(|mut list| std::mem::take(&mut *list)).unwrap_or_default();
        for request in requests {
            match request {
                Request::Tool(id, file) => self.run_external_tool(&id, file),
                Request::NewFile(directory, plugin, index) => {
                    let registry = plugins::registry();
                    if let Some(template) = registry.iter().find(|p| p.id == plugin).and_then(|p| p.manifest.file_templates.get(index)) {
                        self.plugins.new_file = Some(NewFile { directory, extension: template.extension.trim_start_matches('.').to_string(), body: template.body.clone(), name: String::new(), focus: 3 });
                    }
                }
            }
        }
    }

    /// Reads the plugin folders again, in the background.
    pub(super) fn reload_plugins(&mut self) {
        let root = self.solution_root();
        self.plugins.loading = true;
        self.plugins.loaded_for = Some(root.clone());
        let global = self.plugins_global_dir();
        let disabled = self.string_list(keys::PLUGINS_DISABLED);
        self.spawn(move |tx, ctx| {
            let list = plugins::scan(&global, root.as_deref(), &disabled);
            let _ = tx.send(Msg::PluginsLoaded(root, list));
            ctx.request_repaint();
        });
    }

    pub(super) fn on_plugins_loaded(&mut self, root: Option<PathBuf>, list: Vec<Plugin>) {
        self.plugins.loading = false;
        if self.solution_root() != root {
            return; // another solution meanwhile: read again
        }
        let changed = *plugins::registry() != list;
        plugins::set_registry(list);
        if !changed {
            return;
        }
        // Their servers are numbered by position: stopped, then started again as needed.
        let stale: Vec<ServerKind> = self.servers.keys().filter(|k| matches!(k, ServerKind::Plugin(_))).copied().collect();
        for kind in stale {
            self.servers.remove(&kind);
            self.pending.retain(|(k, _), _| *k != kind);
            self.workspace_diagnostics.retain(|(k, _), _| *k != kind);
        }
        for doc in self.docs.iter_mut().filter(|d| matches!(ServerKind::for_file(d.language, &d.path), Some(ServerKind::Plugin(_)))) {
            doc.synced_version = None;
            doc.diagnostics_pulled_version = None;
        }
        self.rebuild_keymap();
        super::editor_templates::load(&self.db);
        self.ensure_language_servers();
        // A plugin's theme chosen before: applied now that it is known (or again, if it changed).
        let saved = self.db.setting_or(keys::THEME_PRESET, "");
        if saved.starts_with("plugin:") || matches!(self.th.preset, ThemePreset::Plugin(_)) {
            let preset = ThemePreset::from_id(&saved);
            self.set_theme(preset, self.th.seed, self.th.dark);
        }
    }

    fn set_plugin_enabled(&mut self, id: &str, enabled: bool) {
        let mut disabled = self.string_list(keys::PLUGINS_DISABLED);
        disabled.retain(|d| d != id);
        if !enabled {
            disabled.push(id.to_string());
        }
        self.db.set_setting(keys::PLUGINS_DISABLED, &serde_json::to_string(&disabled).unwrap_or_default());
        self.reload_plugins();
    }

    fn trust_key(dir: &Path, fingerprint: &str) -> String {
        format!("{}#{fingerprint}", dir.display())
    }

    /// A solution plugin runs nothing before the user trusts it (again after its manifest changed).
    fn plugin_trusted(&self, source: Source, dir: &Path, fingerprint: &str) -> bool {
        source == Source::Global || self.string_list(keys::PLUGINS_TRUSTED).contains(&Self::trust_key(dir, fingerprint))
    }

    fn trust_plugin(&mut self, dir: &Path, fingerprint: &str) {
        let mut trusted = self.string_list(keys::PLUGINS_TRUSTED);
        let key = Self::trust_key(dir, fingerprint);
        // One entry per plugin folder: the last manifest trusted.
        let prefix = format!("{}#", dir.display());
        trusted.retain(|t| !t.starts_with(&prefix));
        trusted.push(key);
        self.db.set_setting(keys::PLUGINS_TRUSTED, &serde_json::to_string(&trusted).unwrap_or_default());
    }

    // -------------------------------------------------------------------- external tools

    /// Runs an external tool (menu, shortcut, command palette): asks first what must be asked.
    pub(super) fn run_external_tool(&mut self, id: &str, file: Option<PathBuf>) {
        let Some(tool) = plugins::tools(&plugins::registry()).into_iter().find(|t| t.id == id) else {
            self.error(crate::core::i18n::trf("The external tool {0} is not available any more", &[id]));
            return;
        };
        let trust = !self.plugin_trusted(tool.source, &tool.plugin_dir, &tool.fingerprint);
        let prompt = (tool.tool.command.contains("$Prompt$") || tool.tool.working_directory.contains("$Prompt$")).then(String::new);
        if trust || prompt.is_some() {
            self.plugins.pending = Some(PendingRun { tool, file, trust, prompt, focus: 3 });
            return;
        }
        self.launch_tool(tool, file, None);
    }

    fn macro_context(&self, file: Option<PathBuf>, prompt: Option<String>) -> MacroContext {
        let doc = self.docs.get(self.active);
        let from_doc = file.is_none();
        let file = file.or_else(|| doc.map(|d| d.path.clone()));
        let project_dir = file.as_ref().and_then(|f| self.solution.as_ref().and_then(|s| s.project_for_file(f)).map(|p| p.dir().to_path_buf()));
        let (line, column) = match doc.filter(|_| from_doc) {
            Some(d) => {
                let (line, column) = d.caret_line_col();
                (Some(line + 1), Some(column + 1))
            }
            None => (None, None),
        };
        MacroContext {
            file,
            solution_dir: self.solution_root(),
            project_dir,
            selected_text: doc.filter(|_| from_doc).map(|d| d.selected_text()),
            line,
            column,
            prompt,
        }
    }

    fn launch_tool(&mut self, tool: ToolRef, file: Option<PathBuf>, prompt: Option<String>) {
        let context = self.macro_context(file, prompt);
        let run_in = tool.tool.run_in;
        let quoting = match run_in {
            RunIn::Terminal => {
                let configured = self.db.setting_or(keys::TERMINAL_SHELL, "");
                let program = if configured.trim().is_empty() { crate::core::terminal::Shell::default_shell().program } else { configured };
                Quoting::for_shell(&program)
            }
            RunIn::Output => {
                if cfg!(windows) {
                    Quoting::Cmd
                } else {
                    Quoting::Posix
                }
            }
        };
        let command = match plugins::expand(&tool.tool.command, &context, quoting) {
            Ok(command) => command,
            Err(error) => {
                self.error(format!("{}: {error}", tool.tool.name));
                return;
            }
        };
        let cwd = if tool.tool.working_directory.trim().is_empty() {
            context.solution_dir.clone().or_else(|| context.file.as_ref().and_then(|f| f.parent().map(Path::to_path_buf)))
        } else {
            match plugins::expand(&tool.tool.working_directory, &context, Quoting::Raw) {
                Ok(dir) => Some(PathBuf::from(dir)),
                Err(error) => {
                    self.error(format!("{}: {error}", tool.tool.name));
                    return;
                }
            }
        };
        if tool.tool.save_all {
            self.save_all();
        }
        match run_in {
            RunIn::Terminal => self.run_in_terminal(&command, cwd.as_deref(), true),
            RunIn::Output => {
                self.show_tool(Tool::Tools);
                self.tools_log.push((format!("$ {command}"), OutputKind::Command));
                let env = toolchain::environment(&self.paths);
                let name = tool.tool.name.clone();
                self.spawn(move |tx, ctx| {
                    let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
                    let result = plugins::run_command_line(&command, cwd.as_deref(), &env, move |line, is_error| {
                        let _ = line_tx.send(Msg::Output(Log::Tools, line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard }));
                        line_ctx.request_repaint();
                    });
                    let _ = tx.send(Msg::ExternalToolDone(name, result));
                    ctx.request_repaint();
                });
            }
        }
    }

    pub(super) fn on_external_tool_done(&mut self, name: String, result: Result<i32, String>) {
        match result {
            Ok(0) => self.toast(crate::core::i18n::trf("{0} finished", &[&name]), None),
            Ok(code) => self.error(crate::core::i18n::trf("{0} exited with code {1} (output in the Tools window)", &[&name, &code.to_string()])),
            Err(error) => self.error(format!("{name}: {error}")),
        }
    }

    /// Tools > External Tools: returns the tool clicked.
    pub(super) fn external_tools_menu(&self, ui: &mut Ui, th: &Theme) -> (Option<String>, bool) {
        let tools = plugins::tools(&plugins::registry());
        let mut clicked = None;
        let mut configure = false;
        let icon = egui::RichText::new(icons::BUILD).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
        ui.menu_button((icon, egui::RichText::new(crate::core::i18n::tr("External tools")).font(widgets::body())), |ui| {
            ui.set_min_width(260.0);
            for tool in &tools {
                let shortcut = self.keymap.action_labels(&Action::Tool(tool.id.clone())).first().map(|l| keymap::display_shortcut(l)).unwrap_or_default();
                if widgets::menu_item(ui, th, icons::BUILD, &tool.tool.name, &shortcut, true) {
                    clicked = Some(tool.id.clone());
                }
            }
            if !tools.is_empty() {
                ui.separator();
            }
            if widgets::menu_item(ui, th, icons::EXTENSION, "Configure external tools…", "", true) {
                configure = true;
            }
        });
        (clicked, configure)
    }

    // ---------------------------------------------------------------- command palette

    /// Commands and external tools matching a search, best first (Search everywhere).
    pub(super) fn quick_actions(&self, query: &str) -> Vec<Action> {
        if query.is_empty() {
            return Vec::new();
        }
        // The title as shown matches too (the interface may be in another language).
        let mut scored: Vec<(i32, Action)> = Command::ALL.iter().filter_map(|c| Some((crate::core::index::match_score(query, c.title()).max(crate::core::index::match_score(query, crate::core::i18n::tr(c.title())))?, Action::Command(*c)))).collect();
        for tool in plugins::tools(&plugins::registry()) {
            if let Some(score) = crate::core::index::match_score(query, &tool.tool.name) {
                scored.push((score, Action::Tool(tool.id.clone())));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        scored.into_iter().map(|(_, a)| a).collect()
    }

    pub(super) fn action_icon(action: &Action) -> &'static str {
        match action {
            Action::Command(command) => command.icon(),
            Action::Tool(_) => icons::BUILD,
        }
    }

    pub(super) fn action_shortcut(&self, action: &Action) -> String {
        self.keymap.action_labels(action).first().map(|l| keymap::display_shortcut(l)).unwrap_or_default()
    }

    pub(super) fn run_action(&mut self, action: Action) {
        match action {
            Action::Command(command) => self.run_command(command),
            Action::Tool(id) => self.run_external_tool(&id, None),
        }
    }

    /// External tools for the keymap: their id and the shortcut their plugin suggests.
    pub(super) fn plugin_tool_keys(&self) -> Vec<keymap::ToolKey> {
        plugins::tools(&plugins::registry()).into_iter().map(|t| keymap::ToolKey { id: t.id, defaults: keymap::normalize_shortcut(t.tool.shortcut.trim()).into_iter().collect() }).collect()
    }

    pub(super) fn plugin_tool_titles(&self) -> Vec<(String, String)> {
        plugins::tools(&plugins::registry()).into_iter().map(|t| (t.id, t.tool.name)).collect()
    }

    // ---------------------------------------------------------------- language servers

    /// Starts the language server a plugin declares (a solution plugin's only once trusted).
    pub(super) fn start_plugin_server(&mut self, index: u8) {
        let kind = ServerKind::Plugin(index);
        let Some(plugins::ServerRef { server, source, fingerprint, plugin_dir }) = plugins::servers(&plugins::registry()).into_iter().nth(index as usize) else { return };
        if !self.plugin_trusted(source, &plugin_dir, &fingerprint) {
            self.servers.insert(kind, LangServer::off(crate::core::i18n::trf("{0} comes with this solution and waits for your permission to run.", &[&server.name])));
            if self.plugins.pending_server.is_none() {
                self.plugins.pending_server = Some(PendingServer { plugin_dir, fingerprint, name: server.name.clone() });
            }
            return;
        }
        let env = toolchain::environment(&self.paths);
        // A command with a path is relative to the plugin's folder; otherwise looked up on the PATH.
        let program = if server.command.contains('/') || server.command.contains('\\') {
            let path = PathBuf::from(&server.command);
            if path.is_absolute() { path } else { plugin_dir.join(path) }
        } else {
            toolchain::which(&server.command, env.get("PATH").map(String::as_str)).unwrap_or_else(|| PathBuf::from(&server.command))
        };
        let root = self
            .solution_root()
            .or_else(|| self.docs.iter().find(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)).and_then(|d| d.path.parent().map(Path::to_path_buf)))
            .unwrap_or_else(|| self.paths.projects.clone());
        let folders = vec![root.clone()];
        let settings = server.settings.clone();
        let ctx = self.ctx.clone();
        let launch = LspLaunch { program: &program, args: &server.args, env: &env, root: &root, folders: &folders, workspace: lsp::Workspace::Folders, init_options: &server.initialization_options, settings: &settings };
        match LspClient::start(launch, move || ctx.request_repaint()) {
            Ok(client) => {
                let mut state = LangServer::off(String::new());
                state.client = Some(client);
                state.base_settings = settings;
                state.state = LspState::Starting;
                state.status = crate::core::i18n::trf("Starting {0}…", &[&kind.label()]);
                self.servers.insert(kind, state);
                for doc in self.docs.iter_mut().filter(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)) {
                    doc.synced_version = None;
                    doc.diagnostics_pulled_version = None;
                }
            }
            Err(error) => {
                let mut state = LangServer::off(format!("{}: {error}", server.name));
                state.failed = true;
                self.servers.insert(kind, state);
            }
        }
    }

    // ------------------------------------------------------------------------ overlays

    /// The questions plugins ask: trust a solution plugin, a `$Prompt$` value, a file name.
    pub(super) fn plugins_overlays(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        if let Some(mut pending) = self.plugins.pending.take() {
            let mut keep = true;
            let mut run = false;
            let modal = egui::Modal::new(Id::unique("plugin-tool-run")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
                ui.set_width(520.0);
                ui.horizontal(|ui| {
                    widgets::icon(ui, if pending.trust { icons::SHIELD } else { icons::BUILD }, 24.0, c.secondary);
                    ui.label(egui::RichText::new(&pending.tool.tool.name).font(widgets::title_large()).color(c.on_surface));
                });
                ui.add_space(8.0);
                if pending.trust {
                    let message = crate::core::i18n::trf("This tool comes with the solution (.nextide/plugins/{0}). It runs a command on your computer:", &[pending.tool.plugin.trim_start_matches("solution.")]);
                    ui.add(egui::Label::new(egui::RichText::new(message).font(widgets::body()).color(c.on_surface_variant)).wrap());
                    widgets::card(ui, c.surface_container_highest, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(egui::RichText::new(&pending.tool.tool.command).font(widgets::mono(12.5)).color(c.on_surface)).wrap());
                    });
                    widgets::text(ui, "Run it only if you trust where this repository comes from. You are asked again if the plugin changes.", widgets::small(), c.on_surface_variant);
                    ui.add_space(6.0);
                }
                if let Some(value) = &mut pending.prompt {
                    let response = widgets::text_field(ui, th, value, "Value for $Prompt$", Some(icons::INPUT), 0.0, false);
                    if pending.focus > 0 {
                        response.request_focus();
                        pending.focus -= 1;
                    }
                    if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        run = true;
                    }
                }
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
                    let label = if pending.trust { "Trust and run" } else { "Run" };
                    if widgets::button(ui, th, Btn::Filled, Some(icons::PLAY_ARROW), label).clicked() {
                        run = true;
                    }
                    if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                        keep = false;
                    }
                });
            });
            if modal.should_close() {
                keep = false;
            }
            if run {
                if pending.trust {
                    self.trust_plugin(&pending.tool.plugin_dir, &pending.tool.fingerprint);
                }
                self.launch_tool(pending.tool, pending.file, pending.prompt);
            } else if keep {
                self.plugins.pending = Some(pending);
            }
        }

        if let Some(pending) = self.plugins.pending_server.take() {
            let mut answer: Option<bool> = None;
            let modal = egui::Modal::new(Id::unique("plugin-server-trust")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
                ui.set_width(520.0);
                ui.horizontal(|ui| {
                    widgets::icon(ui, icons::SHIELD, 24.0, c.secondary);
                    widgets::text(ui, crate::core::i18n::trf("Start {0}?", &[&pending.name]), widgets::title_large(), c.on_surface);
                });
                ui.add_space(8.0);
                let message = crate::core::i18n::trf("This language server is declared by the solution ({0}). Starting it runs a program on your computer. Start it only if you trust where this repository comes from.", &[&pending.plugin_dir.display().to_string()]);
                ui.add(egui::Label::new(egui::RichText::new(message).font(widgets::body()).color(c.on_surface_variant)).wrap());
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button(ui, th, Btn::Filled, Some(icons::PLAY_ARROW), "Trust and start").clicked() {
                        answer = Some(true);
                    }
                    if widgets::button(ui, th, Btn::Text, None, "Not now").clicked() {
                        answer = Some(false);
                    }
                });
            });
            if modal.should_close() && answer.is_none() {
                answer = Some(false);
            }
            match answer {
                Some(true) => {
                    self.trust_plugin(&pending.plugin_dir, &pending.fingerprint);
                    let waiting: Vec<ServerKind> = self.servers.iter().filter(|(k, s)| matches!(k, ServerKind::Plugin(_)) && s.client.is_none()).map(|(k, _)| *k).collect();
                    for kind in waiting {
                        self.servers.remove(&kind);
                    }
                    self.ensure_language_servers();
                }
                Some(false) => {}
                None => self.plugins.pending_server = Some(pending),
            }
        }

        if let Some(mut new_file) = self.plugins.new_file.take() {
            let mut keep = true;
            let mut create = false;
            let modal = egui::Modal::new(Id::unique("plugin-new-file")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
                ui.set_width(420.0);
                widgets::text(ui, crate::core::i18n::trf("New .{0} file", &[&new_file.extension]), widgets::title_large(), c.on_surface);
                ui.add_space(8.0);
                let response = widgets::text_field(ui, th, &mut new_file.name, "File name", Some(icons::DESCRIPTION), 0.0, false);
                if new_file.focus > 0 {
                    response.request_focus();
                    new_file.focus -= 1;
                }
                if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    create = true;
                }
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button(ui, th, Btn::Filled, None, "Create").clicked() {
                        create = true;
                    }
                    if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                        keep = false;
                    }
                });
            });
            if modal.should_close() {
                keep = false;
            }
            if create && !new_file.name.trim().is_empty() {
                let name = new_file.name.trim();
                let stem = name.strip_suffix(&format!(".{}", new_file.extension)).unwrap_or(name).to_string();
                let path = new_file.directory.join(format!("{stem}.{}", new_file.extension));
                if path.exists() {
                    self.error(crate::core::i18n::trf("{0} already exists", &[&path.display().to_string()]));
                    self.plugins.new_file = Some(new_file);
                } else {
                    match std::fs::write(&path, new_file.body.replace("$NAME$", &stem)) {
                        Ok(()) => {
                            self.explorer.refresh();
                            self.open_file(&path);
                        }
                        Err(error) => self.error(crate::core::i18n::trf("Cannot create {0}: {1}", &[&path.display().to_string(), &error.to_string()])),
                    }
                }
            } else if keep {
                self.plugins.new_file = Some(new_file);
            }
        }
    }

    // ------------------------------------------------------------------------ settings

    /// Settings > Plugins.
    pub(super) fn plugins_settings_page(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let global = self.plugins_global_dir();
        ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::trf("Plugins add external tools, language servers, live templates, file templates and colour themes, declared in a plugin.json file (JSON with comments). Put a plugin's folder in {0}, or in a solution's .nextide/plugins folder to share it with the repository (it runs nothing before you allow it).", &[&global.display().to_string()]))
            .font(widgets::small()).color(c.on_surface_variant)).wrap());
        ui.add_space(8.0);
        let mut reload = false;
        ui.horizontal(|ui| {
            if widgets::button(ui, th, Btn::Tonal, Some(icons::FOLDER_OPEN), "Open plugins folder").clicked() {
                let _ = std::fs::create_dir_all(&global);
                if let Err(error) = crate::core::media::open_with_default(&global) {
                    self.error(error);
                }
            }
            if widgets::button(ui, th, Btn::Text, Some(icons::REFRESH), "Reload").on_hover_text(crate::core::i18n::tr("Read the plugin folders again")).clicked() {
                reload = true;
            }
            if widgets::button(ui, th, Btn::Text, Some(icons::BUILD), "New external tool…").clicked() && self.plugins.form.is_none() {
                self.plugins.form = Some(ToolForm { tool: ExternalTool { run_in: RunIn::Terminal, ..Default::default() }, ..Default::default() });
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let mut name = std::mem::take(&mut self.plugins.new_plugin);
            let response = widgets::text_field(ui, th, &mut name, "New plugin name", Some(icons::EXTENSION), 260.0, false);
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (widgets::button(ui, th, Btn::Text, Some(icons::ADD), "New plugin…").on_hover_text(crate::core::i18n::tr("Creates the folder and a commented plugin.json, opened in the editor")).clicked() || enter) && !name.trim().is_empty() {
                match plugins::create_plugin(&global, &name) {
                    Ok(path) => {
                        name.clear();
                        reload = true;
                        self.open_file(&path);
                        self.toast(crate::core::i18n::trf("Plugin created: {0}", &[&path.display().to_string()]), None);
                    }
                    Err(error) => self.error(error),
                }
            }
            self.plugins.new_plugin = name;
        });
        if reload {
            self.reload_plugins();
        }
        ui.add_space(8.0);

        if self.plugins.form.is_some() {
            self.external_tool_form(ui, th);
            ui.add_space(8.0);
        }

        let list: Arc<Vec<Plugin>> = plugins::registry();
        if list.is_empty() {
            widgets::text(ui, if self.plugins.loading { "Reading the plugins…" } else { "No plugin installed." }, widgets::body(), c.on_surface_variant);
            return;
        }
        let mut toggle: Option<(String, bool)> = None;
        let mut open: Option<PathBuf> = None;
        for plugin in list.iter() {
            widgets::card(ui, c.surface_container, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    widgets::icon(ui, icons::EXTENSION, 20.0, if plugin.active() { c.primary } else { c.outline });
                    ui.label(egui::RichText::new(plugin.title()).font(widgets::label()).color(c.on_surface));
                    if !plugin.manifest.version.is_empty() {
                        ui.label(egui::RichText::new(&plugin.manifest.version).font(widgets::small()).color(c.on_surface_variant));
                    }
                    if plugin.source == Source::Solution {
                        widgets::badge(ui, crate::core::i18n::tr("this solution"), c.tertiary_container, c.on_tertiary_container);
                    }
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
                        let mut on = plugin.enabled;
                        if widgets::switch(ui, th, &mut on).on_hover_text(crate::core::i18n::tr(if on { "Disable this plugin" } else { "Enable this plugin" })).changed() {
                            toggle = Some((plugin.id.clone(), on));
                        }
                        if widgets::icon_button(ui, th, icons::EDIT, "Open plugin.json").clicked() {
                            open = Some(plugin.dir.join(plugins::MANIFEST));
                        }
                    });
                });
                if !plugin.manifest.description.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(&plugin.manifest.description).font(widgets::small()).color(c.on_surface_variant)).wrap());
                }
                if let Some(error) = &plugin.error {
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::ERROR, 16.0, c.error);
                        ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
                    });
                    return;
                }
                widgets::text(ui, plugin.summary_in(&crate::core::i18n::tr), widgets::small(), c.outline);
                for warning in &plugin.warnings {
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::WARNING, 16.0, c.warning);
                        widgets::text(ui, warning, widgets::small(), c.warning);
                    });
                }
                for tool in &plugin.manifest.external_tools {
                    let shortcut = self.keymap.action_labels(&Action::Tool(format!("{}/{}", plugin.id, tool.key()))).iter().map(|l| keymap::display_shortcut(l)).collect::<Vec<_>>().join(", ");
                    let detail = if shortcut.is_empty() { tool.command.clone() } else { format!("{}   ·   {shortcut}", tool.command) };
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::BUILD, 15.0, c.on_surface_variant);
                        ui.label(egui::RichText::new(&tool.name).font(widgets::body()).color(c.on_surface));
                        widgets::text(ui, detail, widgets::mono(11.5), c.on_surface_variant);
                    });
                }
                for server in &plugin.manifest.language_servers {
                    let state = plugins::servers(&list).iter().position(|s| s.server == *server && s.plugin_dir == plugin.dir).and_then(|i| self.servers.get(&ServerKind::Plugin(i as u8))).map(|s| match &s.state {
                        LspState::Ready => crate::core::i18n::tr("running").to_string(),
                        LspState::Off(reason) if !reason.is_empty() => crate::core::i18n::tr(reason).to_string(),
                        LspState::Off(_) => crate::core::i18n::tr("stopped").to_string(),
                        _ => crate::core::i18n::tr("starting").to_string(),
                    });
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::AUTO_AWESOME, 15.0, c.on_surface_variant);
                        ui.label(egui::RichText::new(&server.name).font(widgets::body()).color(c.on_surface));
                        let extensions = server.extensions.iter().map(|e| format!(".{}", e.trim_start_matches('.'))).collect::<Vec<_>>().join(" ");
                        let detail = match state {
                            Some(state) => format!("{extensions}   ·   {state}"),
                            None => format!("{extensions}   ·   {}", crate::core::i18n::tr("starts when such a file is opened")),
                        };
                        ui.add(egui::Label::new(egui::RichText::new(detail).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                }
            });
            ui.add_space(6.0);
        }
        if let Some((id, on)) = toggle {
            self.set_plugin_enabled(&id, on);
        }
        if let Some(path) = open {
            self.dialog = None;
            self.open_file(&path);
        }
    }

    /// The form that writes an external tool into the "user" plugin.
    fn external_tool_form(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let Some(mut form) = self.plugins.form.take() else { return };
        let mut keep = true;
        let mut save = false;
        widgets::card(ui, c.surface_container_highest, |ui| {
            ui.set_width(ui.available_width());
            widgets::text(ui, "New external tool", widgets::title(), c.on_surface);
            ui.add_space(6.0);
            let row = |ui: &mut Ui, label: &str, add: &mut dyn FnMut(&mut Ui)| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(130.0, 34.0), egui::Sense::hover());
                    ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, crate::core::i18n::tr(label), widgets::label(), c.on_surface);
                    add(ui);
                });
            };
            row(ui, "Name", &mut |ui| {
                widgets::text_field(ui, th, &mut form.tool.name, "Count lines", None, 0.0, false);
            });
            row(ui, "Command", &mut |ui| {
                widgets::text_field(ui, th, &mut form.tool.command, "wc -l $FilePath$", Some(icons::TERMINAL), 0.0, false);
            });
            row(ui, "Working folder", &mut |ui| {
                widgets::text_field(ui, th, &mut form.tool.working_directory, "$SolutionDir$ (default)", Some(icons::FOLDER), 0.0, false);
            });
            row(ui, "Runs in", &mut |ui| {
                let selected = usize::from(form.tool.run_in == RunIn::Output);
                if let Some(clicked) = widgets::segmented(ui, th, &[(icons::TERMINAL, "Terminal"), (icons::NOTES, "Tools log")], selected) {
                    form.tool.run_in = if clicked == 1 { RunIn::Output } else { RunIn::Terminal };
                }
            });
            row(ui, "Shortcut", &mut |ui| {
                widgets::text_field(ui, th, &mut form.tool.shortcut, "Ctrl+Alt+G (optional, also in Settings > Keymap)", Some(icons::KEYBOARD), 0.0, false);
            });
            row(ui, "Options", &mut |ui| {
                if widgets::chip(ui, th, form.tool.save_all.then_some(icons::CHECK), "Save all first", form.tool.save_all).clicked() {
                    form.tool.save_all = !form.tool.save_all;
                }
                if widgets::chip(ui, th, form.editor_menu.then_some(icons::CHECK), "Editor menu", form.editor_menu).clicked() {
                    form.editor_menu = !form.editor_menu;
                }
                if widgets::chip(ui, th, form.explorer_menu.then_some(icons::CHECK), "Explorer menu", form.explorer_menu).clicked() {
                    form.explorer_menu = !form.explorer_menu;
                }
            });
            let macros = plugins::MACROS.iter().map(|(m, _)| *m).collect::<Vec<_>>().join("  ");
            ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::trf("Macros: {0}. Values are quoted for the shell.", &[&macros])).font(widgets::small()).color(c.on_surface_variant)).wrap());
            if let Some(error) = &form.error {
                widgets::text(ui, error, widgets::small(), c.error);
            }
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, th, Btn::Filled, Some(icons::SAVE), "Save").clicked() {
                    save = true;
                }
                if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                    keep = false;
                }
            });
        });
        if save {
            let shortcut = form.tool.shortcut.trim().to_string();
            form.error = if form.tool.name.trim().is_empty() || form.tool.command.trim().is_empty() {
                Some("A name and a command are needed.".to_string())
            } else if !shortcut.is_empty() && keymap::normalize_shortcut(&shortcut).is_none() {
                Some(crate::core::i18n::trf("“{0}” is not a shortcut (examples: Ctrl+Alt+G, Ctrl+K G, F7).", &[&shortcut]))
            } else {
                None
            };
            if form.error.is_none() {
                let mut tool = form.tool.clone();
                tool.shortcut = keymap::normalize_shortcut(&shortcut).unwrap_or_default();
                tool.context_menus = [("editor", form.editor_menu), ("explorer", form.explorer_menu)].into_iter().filter(|(_, on)| *on).map(|(m, _)| m.to_string()).collect();
                match plugins::save_user_tool(&self.plugins_global_dir(), &tool) {
                    Ok(_) => {
                        self.toast(crate::core::i18n::trf("External tool “{0}” added to Tools > External tools", &[&tool.name]), None);
                        self.reload_plugins();
                        return;
                    }
                    Err(error) => form.error = Some(error),
                }
            }
        }
        if keep {
            self.plugins.form = Some(form);
        }
    }
}
