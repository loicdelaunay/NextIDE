//! Language servers and toolchains of the other languages: clangd (C/C++), rust-analyzer,
//! gopls and the TypeScript language server, started on demand when a file of their language
//! is opened or the solution contains one of their projects.

use super::app::{App, Log, LspState, Msg, Tool};
use crate::core::build::{OutputKind, Severity};
use crate::core::i18n::{tr, trf};
use crate::core::lsp::{self, LspClient, LspEvent, LspLaunch};
use crate::core::process::CancelToken;
use crate::core::toolchain::{self, Component, ServerKind, Toolchain};
use std::collections::VecDeque;
use std::path::PathBuf;

/// One running (or stopped) language server.
pub struct LangServer {
    pub client: Option<LspClient>,
    pub state: LspState,
    pub status: String,
    /// It crashed: not restarted automatically (the user restarts it from the settings).
    pub failed: bool,
    /// The last lines it logged, shown when it stops unexpectedly.
    recent: VecDeque<String>,
    /// Its settings without the inlay hint options (added to them when those change).
    pub base_settings: serde_json::Value,
}

impl LangServer {
    pub(super) fn off(reason: String) -> Self {
        Self { client: None, state: LspState::Off(reason), status: String::new(), failed: false, recent: VecDeque::new(), base_settings: serde_json::Value::Null }
    }
}

impl App {
    /// The server for a document's language, if any.
    pub(super) fn server_kind(&self, index: usize) -> Option<ServerKind> {
        self.docs.get(index).and_then(|d| ServerKind::for_file(d.language, &d.path))
    }

    pub(super) fn client(&self, kind: ServerKind) -> Option<&LspClient> {
        match kind {
            ServerKind::CSharp => self.lsp.as_ref(),
            other => self.servers.get(&other).and_then(|s| s.client.as_ref()),
        }
    }

    pub(super) fn all_clients(&self) -> Vec<(ServerKind, &LspClient)> {
        let mut clients: Vec<(ServerKind, &LspClient)> = self.lsp.iter().map(|c| (ServerKind::CSharp, c)).collect();
        clients.extend(self.servers.iter().filter_map(|(k, s)| s.client.as_ref().map(|c| (*k, c))));
        clients
    }

    /// The server answers every request (C#: projects are loaded).
    pub(super) fn server_ready(&self, kind: ServerKind) -> bool {
        match kind {
            ServerKind::CSharp => self.lsp.is_some() && self.lsp_state == LspState::Ready,
            other => self.servers.get(&other).map(|s| s.client.is_some() && s.state == LspState::Ready).unwrap_or(false),
        }
    }

    /// Whether the editor may ask the server of this document for hovers and completions.
    pub(super) fn doc_server_usable(&self, index: usize) -> bool {
        match self.server_kind(index) {
            Some(ServerKind::CSharp) => self.lsp.is_some() && matches!(self.lsp_state, LspState::Ready | LspState::Loading),
            Some(other) => self.server_ready(other),
            None => false,
        }
    }

    /// State and status line of the server of a document (for the status bar).
    pub(super) fn server_state(&self, kind: ServerKind) -> (LspState, String) {
        match kind {
            ServerKind::CSharp => (self.lsp_state.clone(), self.lsp_status.clone()),
            other => match self.servers.get(&other) {
                Some(server) => (server.state.clone(), server.status.clone()),
                None if matches!(other, ServerKind::Plugin(_)) => (LspState::Off(trf("{0} starts when a file of its extension is open.", &[tr(other.label())])), String::new()),
                None => {
                    let toolchain = other.toolchain().map(|t| t.short()).unwrap_or("");
                    let installed = other.toolchain().and_then(|t| self.toolchains.get(&t)).and_then(|s| s.server_tool(other)).map(|t| t.found()).unwrap_or(false);
                    let reason = if installed { trf("{0} starts when a file of its language is open.", &[tr(other.label())]) } else { trf("{0} is not installed (Settings > SDKs > {1}).", &[tr(other.label()), toolchain]) };
                    (LspState::Off(reason), String::new())
                }
            },
        }
    }

    // ------------------------------------------------------------------ toolchains

    /// Looks for compilers and language servers in the background.
    pub(super) fn scan_toolchains(&mut self) {
        if self.toolchains_scanning {
            return;
        }
        self.toolchains_scanning = true;
        let paths = self.paths.clone();
        self.spawn(move |tx, _| {
            let statuses = std::thread::scope(|scope| {
                let handles: Vec<_> = Toolchain::ALL.iter().map(|t| scope.spawn(|| toolchain::detect(&paths, *t))).collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect::<Vec<_>>()
            });
            let _ = tx.send(Msg::Toolchains(statuses));
        });
    }

    pub(super) fn on_toolchains(&mut self, statuses: Vec<toolchain::Status>) {
        self.toolchains_scanning = false;
        for status in statuses {
            self.toolchains.insert(status.toolchain, status);
        }
        // Servers that were missing may have been installed meanwhile.
        self.servers.retain(|_, s| s.client.is_some() || s.failed);
        self.ensure_language_servers();
    }

    /// Starts the servers of the languages in use: open documents and projects of the solution.
    pub(super) fn ensure_language_servers(&mut self) {
        let mut wanted: Vec<ServerKind> = self.docs.iter().filter_map(|d| ServerKind::for_file(d.language, &d.path)).filter(|k| *k != ServerKind::CSharp).collect();
        if let Some(solution) = &self.solution {
            wanted.extend(solution.projects.iter().filter_map(|p| p.toolchain()).map(Toolchain::server));
        }
        wanted.sort();
        wanted.dedup();
        if wanted.is_empty() {
            return;
        }
        // Plugin servers need no toolchain scan.
        for kind in wanted.iter().copied().filter(|k| matches!(k, ServerKind::Plugin(_))) {
            if !self.servers.contains_key(&kind) {
                self.start_server(kind);
            }
        }
        if self.toolchains.is_empty() {
            self.scan_toolchains(); // starts them once the scan is done
            return;
        }
        for kind in wanted {
            if !self.servers.contains_key(&kind) {
                self.start_server(kind);
            }
        }
    }

    fn start_server(&mut self, kind: ServerKind) {
        if let ServerKind::Plugin(index) = kind {
            self.start_plugin_server(index);
            return;
        }
        if kind == ServerKind::FSharp {
            self.start_fsharp_server();
            return;
        }
        let Some(toolchain) = kind.toolchain() else { return };
        let Some(executable) = self.toolchains.get(&toolchain).and_then(|s| s.server_tool(kind)).and_then(|t| t.path.clone()) else {
            let tab = if kind.is_npm() { "JavaScript" } else { toolchain.short() };
            let reason = trf("{0} is not installed. Install it from Settings > SDKs > {1}.", &[tr(kind.label()), if kind == ServerKind::Pyright { "Python" } else { tab }]);
            self.servers.insert(kind, LangServer::off(reason));
            return;
        };
        let Some(command) = toolchain::server_command(&self.paths, kind, &executable) else {
            self.servers.insert(kind, LangServer::off(trf("{0} needs Node.js. Install it from Settings > SDKs > Node.js.", &[tr(kind.label())])));
            return;
        };

        // Workspace folders: the project folders of this toolchain (outermost only).
        let mut folders: Vec<PathBuf> = self.solution.iter().flat_map(|s| s.projects.iter()).filter(|p| p.toolchain() == Some(toolchain)).map(|p| p.dir().to_path_buf()).collect();
        folders.sort_by_key(|f| f.components().count());
        let mut outermost: Vec<PathBuf> = Vec::new();
        for folder in folders {
            if !outermost.iter().any(|o| folder.starts_with(o)) {
                outermost.push(folder);
            }
        }
        let root = self
            .solution
            .as_ref()
            .map(|s| s.root.clone())
            .or_else(|| self.docs.iter().find(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)).and_then(|d| d.path.parent().map(|p| p.to_path_buf())))
            .unwrap_or_else(|| self.paths.projects.clone());
        let root = if outermost.len() == 1 { outermost[0].clone() } else { root };

        let env = toolchain::environment(&self.paths);
        let ctx = self.ctx.clone();
        let python = self.toolchains.get(&Toolchain::Python).and_then(|s| s.python()).and_then(|t| t.path.clone());
        let base_settings = toolchain::server_settings(kind, outermost.first().unwrap_or(&root), python.as_deref());
        let settings = Self::with_inlay_settings(kind, base_settings.clone());
        let launch = LspLaunch { program: &command.program, args: &command.args, env: &env, root: &root, folders: &outermost, workspace: lsp::Workspace::Folders, init_options: &command.init_options, settings: &settings };
        match LspClient::start(launch, move || ctx.request_repaint()) {
            Ok(client) => {
                let mut server = LangServer::off(String::new());
                server.client = Some(client);
                server.base_settings = base_settings;
                server.state = LspState::Starting;
                server.status = trf("Starting {0}…", &[tr(kind.label())]);
                self.servers.insert(kind, server);
                for doc in self.docs.iter_mut().filter(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)) {
                    doc.synced_version = None;
                    doc.diagnostics_pulled_version = None;
                }
            }
            Err(error) => {
                let mut server = LangServer::off(error);
                server.failed = true;
                self.servers.insert(kind, server);
            }
        }
    }

    /// A server's settings with the inlay hint options of Settings > Features.
    pub(super) fn with_inlay_settings(kind: ServerKind, base: serde_json::Value) -> serde_json::Value {
        let options = crate::core::inlay::InlayOptions::from_bits(super::editor::INLAY_HINTS.load(std::sync::atomic::Ordering::Relaxed));
        let extra = match kind {
            ServerKind::CSharp => crate::core::inlay::merge(options.csharp(), super::inspections::background_analysis()),
            ServerKind::TypeScript => options.typescript(),
            ServerKind::Gopls => options.go(),
            _ => serde_json::Value::Null,
        };
        crate::core::inlay::merge(base, extra)
    }

    /// The inlay hint options changed: every server is told, and the hints asked again.
    pub(super) fn inlay_options_changed(&mut self) {
        if let Some(client) = &self.lsp {
            client.change_settings(Self::with_inlay_settings(ServerKind::CSharp, serde_json::Value::Null));
        }
        for (kind, server) in &self.servers {
            if let Some(client) = &server.client {
                client.change_settings(Self::with_inlay_settings(*kind, server.base_settings.clone()));
            }
        }
        for doc in &mut self.docs {
            doc.inlay_requested = None;
            doc.inlay_version = None;
            doc.inlay_hints.clear();
        }
    }

    pub(super) fn restart_server(&mut self, kind: ServerKind) {
        if kind == ServerKind::CSharp {
            self.restart_language_server();
            return;
        }
        self.servers.remove(&kind);
        self.pending.retain(|(k, _), _| *k != kind);
        for doc in self.docs.iter_mut().filter(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)) {
            doc.diagnostic_sources.clear();
            doc.diagnostics.clear();
            doc.diagnostics_version += 1;
        }
        self.start_server(kind);
    }

    /// Starts again the servers that stopped on their own (a crash, a kill), a few times at
    /// most: a server that keeps stopping stays off, with how to restart it.
    pub(super) fn restart_stopped_servers(&mut self) {
        let mut stopped = std::mem::take(&mut self.stopped_servers);
        stopped.sort();
        stopped.dedup();
        for kind in stopped {
            if self.server_restarts.entry(kind).or_default().allow(std::time::Instant::now()) {
                self.tools_log.push((format!("{} stopped: starting it again.", kind.label()), OutputKind::Warning));
                self.toast(trf("{0} stopped: it is started again.", &[tr(kind.label())]), None);
                self.restart_server(kind);
            } else {
                self.error(trf("{0} keeps stopping: it is left off. Restart it from Settings > SDKs.", &[tr(kind.label())]));
            }
        }
    }

    /// Handles the lifecycle events of a non-C# server. Returns false for the events shared
    /// with the C# server (diagnostics, responses), handled by the caller.
    pub(super) fn handle_server_event(&mut self, kind: ServerKind, event: &LspEvent) -> bool {
        let Some(server) = self.servers.get_mut(&kind) else { return true };
        match event {
            LspEvent::Initialized => {
                server.state = LspState::Ready;
                server.status.clear();
                self.workspace_outdated = true;
                for doc in self.docs.iter_mut().filter(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)) {
                    doc.diagnostics_pulled_version = None;
                }
                true
            }
            LspEvent::ProjectsLoaded => true,
            LspEvent::Status(status) => {
                server.status = status.clone();
                true
            }
            LspEvent::Log(line) => {
                server.recent.push_back(line.clone());
                if server.recent.len() > 8 {
                    server.recent.pop_front();
                }
                true
            }
            LspEvent::Exited => {
                if server.client.is_none() {
                    return true; // already reported
                }
                server.client = None;
                server.failed = true;
                let refused = server.recent.iter().rev().find(|l| l.starts_with("The server refused to start")).cloned();
                // One that refused to start would refuse again.
                if refused.is_none() {
                    self.stopped_servers.push(kind);
                }
                server.state = LspState::Off(refused.unwrap_or_else(|| trf("{0} stopped. Restart it from Settings > SDKs.", &[tr(kind.label())])));
                let recent: Vec<String> = server.recent.drain(..).collect();
                self.tools_log.push((format!("{} stopped.", kind.label()), OutputKind::Error));
                self.tools_log.extend(recent.into_iter().map(|line| (line, OutputKind::Standard)));
                self.pending.retain(|(k, _), _| *k != kind);
                self.workspace_diagnostics.retain(|(k, _), _| *k != kind);
                self.workspace_generation += 1;
                true
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------------- installing

    pub(super) fn install_tool(&mut self, component: Component) {
        let key = component.title();
        if self.sdk.installs.contains_key(&key) {
            return;
        }
        // A running server keeps its files open (and locked on Windows).
        match component {
            Component::Server(kind) => {
                self.servers.remove(&kind);
            }
            Component::Rust => {
                self.servers.remove(&ServerKind::RustAnalyzer);
            }
            Component::Node => {
                self.servers.remove(&ServerKind::TypeScript);
            }
            _ => {}
        }
        self.sdk.installs.insert(key.clone(), crate::core::sdk::InstallProgress::Downloading { done: 0, total: 0 });
        self.tools_log.push((format!("Installing {key}…"), OutputKind::Command));
        let paths = self.paths.clone();
        self.spawn(move |tx, ctx| {
            let (progress_tx, progress_ctx, progress_key) = (tx.clone(), ctx.clone(), key.clone());
            let progress = move |progress| {
                let _ = progress_tx.send(Msg::InstallProgress(progress_key.clone(), progress));
                progress_ctx.request_repaint();
            };
            let (log_tx, log_ctx) = (tx.clone(), ctx.clone());
            let log = move |line: String| {
                let _ = log_tx.send(Msg::Output(Log::Tools, line, OutputKind::Standard));
                log_ctx.request_repaint();
            };
            let result = toolchain::install(&paths, component, &CancelToken::new(), &progress, &log);
            let _ = tx.send(Msg::ToolchainInstalled(component, result));
        });
    }

    pub(super) fn on_component_installed(&mut self, component: Component, result: Result<String, String>) {
        let title = component.title();
        self.sdk.installs.remove(&title);
        match result {
            Ok(version) => {
                self.tools_log.push((format!("{title} {version} installed."), OutputKind::Success));
                self.toast(trf("{0} {1} installed in the workspace folder.", &[tr(&title), &version]), Some(Severity::Info));
                if let Component::Server(kind) = component {
                    self.servers.remove(&kind);
                }
            }
            Err(error) => {
                self.tools_log.push((format!("{title}: {error}"), OutputKind::Error));
                self.error(format!("{title}: {error}"));
                self.show_tool(Tool::Tools);
            }
        }
        self.toolchains.clear();
        self.scan_toolchains();
        self.refresh_storage();
    }

    pub(super) fn remove_tool(&mut self, component: Component) {
        if let Component::Server(kind) = component {
            self.servers.remove(&kind);
        }
        if component == Component::Rust {
            self.servers.remove(&ServerKind::RustAnalyzer);
        }
        match toolchain::uninstall(&self.paths, component) {
            Ok(()) => self.toast(trf("{0} removed.", &[tr(&component.title())]), None),
            Err(error) => self.error(error),
        }
        self.scan_toolchains();
        self.refresh_storage();
    }
}
