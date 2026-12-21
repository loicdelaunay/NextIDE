//! Run with hot reload (.NET): `dotnet watch run` for the selected run configuration, its
//! output in the Run console, and Restart (Ctrl+R typed into dotnet watch).

use super::app::{App, Log, Msg, Tool};
use crate::core::build::OutputKind;
use crate::core::hotreload;
use crate::core::process::CancelToken;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A `dotnet watch` run: where its keys go, and whether it still runs.
pub struct HotReload {
    input: crossbeam_channel::Sender<Vec<u8>>,
    alive: Arc<AtomicBool>,
}

impl App {
    /// The selected run configuration is a .NET project that hot reload can run.
    pub(super) fn can_hot_reload(&self) -> bool {
        let Some(config) = self.run_configs.selected() else { return false };
        self.solution.as_ref().is_some_and(|s| s.projects.iter().any(|p| p.path == config.project && p.is_dotnet() && p.is_runnable()))
    }

    pub(super) fn hot_reload_running(&self) -> bool {
        self.run_cancel.is_some() && self.debugger.hot_reload.as_ref().is_some_and(|h| h.alive.load(Ordering::Relaxed))
    }

    /// Run › Run with hot reload.
    pub(super) fn run_hot_reload(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        if self.run_cancel.is_some() || self.build_cancel.is_some() || self.debug.is_some() {
            self.toast("A build, a run or a debug session is already in progress.", None);
            return;
        }
        let Some(config) = self.run_config() else { return };
        let Some(project) = solution.projects.iter().find(|p| p.path == config.project && p.is_dotnet()).cloned() else {
            self.toast("Hot reload runs .NET projects.", None);
            return;
        };
        let launch = config.resolve();
        let args = hotreload::watch_arguments(&project, &self.configuration, &launch);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut spec = match self.env.dotnet(&refs, Some(&launch.working_directory)) {
            Ok(spec) => spec,
            Err(error) => return self.error(error),
        };
        spec.env.insert("DOTNET_WATCH_SUPPRESS_EMOJIS".into(), "1".into());
        spec.env.insert("DOTNET_ENVIRONMENT".into(), "Development".into());
        spec.env.insert("ASPNETCORE_ENVIRONMENT".into(), "Development".into());
        spec.env.extend(launch.environment.iter().cloned());
        self.save_all();
        self.run_log.clear();
        self.run_log.push((format!("Run configuration: {} — hot reload (dotnet watch). Restart: Run › Restart, or the restart button.", config.name), OutputKind::Info));
        self.run_log.push((spec.display(), OutputKind::Command));
        self.show_tool(Tool::Run);
        let cancel = CancelToken::new();
        self.run_cancel = Some(cancel.clone());
        let (input, keys) = crossbeam_channel::unbounded();
        let alive = Arc::new(AtomicBool::new(true));
        self.debugger.hot_reload = Some(HotReload { input, alive: alive.clone() });
        self.spawn_or(|e| Msg::RunFinished(Err(e)), move |tx, ctx| {
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let result = hotreload::run_in_terminal(&spec, &cancel, keys, move |line| {
                let kind = if line.starts_with("dotnet watch") { if line.contains("error") || line.contains("failed") { OutputKind::Error } else { OutputKind::Info } } else { OutputKind::Standard };
                let _ = line_tx.send(Msg::Output(Log::Run, line.to_string(), kind));
                line_ctx.request_repaint();
            });
            alive.store(false, Ordering::Relaxed);
            let _ = tx.send(Msg::RunFinished(result));
        });
    }

    /// Restart of the hot reload run (what Ctrl+R does in dotnet watch).
    pub(super) fn hot_reload_restart(&mut self) {
        if let Some(hot) = self.debugger.hot_reload.as_ref().filter(|h| h.alive.load(Ordering::Relaxed)) {
            let _ = hot.input.send(vec![hotreload::RESTART]);
            self.run_log.push(("Restart requested.".into(), OutputKind::Info));
        }
    }
}
