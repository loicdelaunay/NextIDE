//! FsAutoComplete, the F# language server: started like the other servers once an F# file is
//! open (completion, hover, diagnostics, navigation through the usual LSP paths), installed
//! on demand as a .NET tool into `workspace/tools/fsautocomplete` (Settings > SDKs > .NET).

use super::app::{App, LspState};
use super::servers::LangServer;
use crate::core::dotnettool::FSAUTOCOMPLETE;
use crate::core::i18n::tr;
use crate::core::lsp::{self, LspClient, LspLaunch};
use crate::core::toolchain::{self, ServerKind};
use std::path::PathBuf;

impl App {
    pub(super) fn start_fsharp_server(&mut self) {
        let kind = ServerKind::FSharp;
        let Some(executable) = FSAUTOCOMPLETE.executable(&self.paths) else {
            self.servers.insert(kind, LangServer::off(tr("FsAutoComplete is not installed: Settings > SDKs > .NET > .NET tools.").into()));
            return;
        };
        let Some(installation) = self.env.active() else {
            self.servers.insert(kind, LangServer::off(crate::core::sdk::NO_SDK.into()));
            return;
        };
        let Some(command) = toolchain::server_command(&self.paths, kind, &executable) else { return };
        // The solution's folder: FsAutoComplete finds the .fsproj files in it.
        let root = self.solution.as_ref().map(|s| s.root.clone()).or_else(|| self.docs.iter().find(|d| ServerKind::for_language(d.language) == Some(kind)).and_then(|d| d.path.parent().map(|p| p.to_path_buf()))).unwrap_or_else(|| self.paths.projects.clone());
        let folders: Vec<PathBuf> = vec![root.clone()];
        let mut env = self.env.environment(Some(&installation));
        // The tool may target an older .NET than the one installed.
        env.insert("DOTNET_ROLL_FORWARD".into(), "Major".into());
        let settings = serde_json::json!({ "FSharp": { "enableAnalyzers": false, "inlayHints": { "enabled": true } } });
        let ctx = self.ctx.clone();
        let launch = LspLaunch { program: &command.program, args: &command.args, env: &env, root: &root, folders: &folders, workspace: lsp::Workspace::Folders, init_options: &command.init_options, settings: &settings };
        match LspClient::start(launch, move || ctx.request_repaint()) {
            Ok(client) => {
                let mut server = LangServer::off(String::new());
                server.client = Some(client);
                server.base_settings = settings.clone();
                server.state = LspState::Starting;
                server.status = tr("Starting FsAutoComplete (loading the F# projects)…").into();
                self.servers.insert(kind, server);
                for doc in self.docs.iter_mut().filter(|d| ServerKind::for_language(d.language) == Some(kind)) {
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

    pub(super) fn install_fsautocomplete(&mut self) {
        self.servers.remove(&ServerKind::FSharp);
        self.run_tool(tr(&format!("Install {}", FSAUTOCOMPLETE.title)), false, move |env, sink| FSAUTOCOMPLETE.install(env, None, &crate::core::process::CancelToken::new(), sink));
        self.show_tool(super::app::Tool::Tools);
    }
}
