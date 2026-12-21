//! Debugging: sessions driven through the Debug Adapter Protocol (netcoredbg for .NET,
//! debugpy, Delve, lldb-dap or gdb for the other languages), launch or attach, breakpoints of
//! every kind, stepping, threads, the call stack, variables, watches and evaluation.
//!
//! The Debug tool window is drawn by `debug_panel.rs`, breakpoints are managed by
//! `debug_breakpoints.rs`, values in the editor and the attach dialog by `debug_tools.rs`.

use super::app::{App, Log, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::breakpoints::{DebugState as SavedDebug, PendingLog};
use crate::core::build::{self, BuildAction, OutputKind, Severity};
use crate::core::dap::{self, Capabilities, DapClient, DapEvent, ExceptionInfo, Frame, Scope, Thread, Variable};
use crate::core::debugadapter::{self, AdapterKind, DebugAdapter, LaunchSpec, Missing, Target};
use crate::core::i18n::{tr, trf};
use crate::core::process::CancelToken;
use crate::core::sdk::{self, MissingResource, ResourceKind};
use crate::core::toolchain::Toolchain;
use egui::Ui;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugState {
    Starting,
    Running,
    Paused,
}

/// What a request was for, to read its response (matched by `request_seq`).
pub(super) enum Pending {
    Initialize,
    /// `launch` or `attach`.
    Start,
    Breakpoints(PathBuf),
    Ignore,
    Threads,
    /// `fresh`: the first stack of a stop (it decides what the stop shows).
    Stack { fresh: bool },
    Scopes,
    Variables(i64),
    Watch(String),
    Evaluate(String),
    Hover(String),
    ExceptionInfo,
    SetVariable { container: i64, name: String },
    GotoTargets,
    /// A value of a log message the client formats itself (`id` of the message).
    Log { id: usize, index: usize },
}

/// A value being edited in the Variables tree (set value).
#[derive(Debug, Clone, PartialEq)]
pub struct VariableEdit {
    pub container: i64,
    pub name: String,
    pub text: String,
    pub error: Option<String>,
    pub focus: bool,
}

pub struct DebugSession {
    pub(super) client: DapClient,
    pub adapter: DebugAdapter,
    target: Target,
    pub caps: Capabilities,
    pub state: DebugState,
    /// What the window title says: "App.dll", "process 4242"…
    pub title: String,
    /// The thread shown and stepped.
    pub thread: i64,
    pub threads: Vec<Thread>,
    /// The thread the program stopped on.
    pub stopped_thread: i64,
    pub frames: Vec<Frame>,
    pub selected_frame: usize,
    pub scopes: Vec<Scope>,
    pub variables: HashMap<i64, Vec<Variable>>,
    pub expanded: HashSet<i64>,
    pub(super) pending: HashMap<i64, Pending>,
    pub stop_reason: String,
    pub exception: Option<ExceptionInfo>,
    pub watch_values: HashMap<String, Result<Variable, String>>,
    /// The last expression evaluated in the window, and its value.
    pub evaluation: Option<(String, Result<Variable, String>)>,
    pub editing: Option<VariableEdit>,
    /// The selected row of the Variables tree: (container reference, name).
    pub selected_variable: Option<(i64, String)>,
    /// Breakpoints of the current stop (adapter ids), and whether it was a breakpoint stop.
    stop_hits: Vec<i64>,
    stop_on_breakpoint: bool,
    logs: HashMap<usize, PendingLog>,
    next_log: usize,
    /// The locals' scope of the selected frame, whose values are shown in the editor.
    pub(super) inline_scope: i64,
}

impl DebugSession {
    pub fn paused(&self) -> bool {
        self.state == DebugState::Paused
    }

    pub fn frame_id(&self) -> i64 {
        self.frames.get(self.selected_frame).map(|f| f.id).unwrap_or(0)
    }

    pub(super) fn request_variables(&mut self, reference: i64) {
        if reference != 0 && !self.variables.contains_key(&reference) {
            let id = self.client.variables(reference);
            self.pending.insert(id, Pending::Variables(reference));
        }
    }

    /// Evaluates every watch in the selected frame.
    pub(super) fn refresh_watches(&mut self, watches: &[String]) {
        self.watch_values.clear();
        let frame = self.frame_id();
        for expression in watches {
            let id = self.client.evaluate(expression, frame, "watch");
            self.pending.insert(id, Pending::Watch(expression.clone()));
        }
    }

    fn clear_stop(&mut self) {
        self.frames.clear();
        self.scopes.clear();
        self.variables.clear();
        self.expanded.clear();
        self.watch_values.clear();
        self.editing = None;
        self.exception = None;
        self.inline_scope = 0;
    }
}

/// UI state of the debugger that outlives sessions.
#[derive(Default)]
pub struct Debugger {
    /// What is saved per solution (watches, exception filters).
    pub saved: SavedDebug,
    pub tab: DebugTab,
    pub evaluate: String,
    pub evaluate_focus: bool,
    pub history: Vec<String>,
    pub new_watch: String,
    /// A watch being edited: (index, text).
    pub watch_edit: Option<(usize, String)>,
    /// Exception filters of the last adapter (shown before a session starts).
    pub known_filters: Vec<dap::ExceptionFilter>,
    /// The adapter that is missing, with how to install it.
    pub missing: Option<Missing>,
    pub installing: bool,
    pub popup: Option<super::debug_breakpoints::BreakpointPopup>,
    pub hover: Option<super::debug_tools::HoverValue>,
    /// The next hover must not be answered by the debugger (its evaluation failed).
    pub skip_hover: bool,
    pub attach: Option<super::debug_tools::AttachDialog>,
    /// Values of the locals at the end of the lines (Rider's inline values).
    pub inline_values: Option<bool>,
    /// A test run waiting for its test host to attach to.
    pub test_host_wanted: bool,
    /// The "Run with hot reload" run (dotnet watch).
    pub hot_reload: Option<super::hotreload::HotReload>,
    /// The size of the value popup while its grip is dragged (saved when it is released).
    pub hover_resize: Option<egui::Vec2>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugTab {
    #[default]
    Session,
    Breakpoints,
}

/// Results of the debugger's background work.
pub enum DebugMsg {
    /// The adapter was found and the program built: start the session.
    Ready { adapter: DebugAdapter, target: Target, title: String },
    Missing(Missing),
    Failed(String),
    Installed(Result<(), String>),
    Processes(Vec<crate::core::processes::ProcessInfo>),
    /// The .NET test host waits for a debugger (`VSTEST_HOST_DEBUG=1`).
    TestHost(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Over,
    Into,
    Out,
}

impl App {
    /// F5: start a debug session, or continue the paused one.
    pub(super) fn debug_or_continue(&mut self) {
        match &mut self.debug {
            Some(session) if session.state == DebugState::Paused => {
                session.client.resume(session.thread);
                session.state = DebugState::Running;
                self.clear_execution_marker();
            }
            Some(_) => {}
            None => self.start_debugging(),
        }
    }

    fn start_debugging(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        if self.build_cancel.is_some() || self.run_cancel.is_some() {
            self.toast("A build or a run is already in progress.", None);
            return;
        }
        let Some(config) = self.run_config() else {
            self.toast("No runnable project in this solution.", None);
            return;
        };
        // A compound: the first project is debugged, the others run.
        let Some(config) = self.debug_target(config) else { return };
        let Some(project) = solution.projects.iter().find(|x| x.path == config.project).cloned() else {
            self.toast(trf("The project of the run configuration \"{0}\" is not in the solution.", &[&config.name]), None);
            return;
        };
        if let Some(toolchain) = project.toolchain() {
            self.start_native_debugging(project, toolchain, config.resolve(), config.name.clone());
            return;
        }
        if self.env.active().is_none() {
            self.error(sdk::NO_SDK);
            return;
        }
        if !self.ensure_netcoredbg() {
            return;
        }

        self.save_all();
        self.run_log.clear();
        self.debugger.missing = None;
        let env = self.env.clone();
        let configuration = self.configuration.clone();
        let launch = config.resolve();
        self.run_log.push((format!("Run configuration: {}", config.name), OutputKind::Info));
        if let Some(framework) = crate::core::winapp::packaged_framework(&project, launch.framework.as_deref()) {
            self.debug_packaged_app(project, framework, launch);
            return;
        }
        if !launch.build {
            // Not built first: the output of the last build is launched.
            self.spawn_or(|e| Msg::DebugReady(Err(e)), move |tx, _| {
                let target = build::resolve_target_path(&env, &project, &configuration, launch.framework.as_deref()).map(|dll| (dll, launch));
                let _ = tx.send(Msg::DebugReady(target));
            });
            return;
        }
        self.build_log.clear();
        self.build_diagnostics.clear();
        self.show_tool(Tool::Build);
        let cancel = CancelToken::new();
        self.build_cancel = Some(cancel.clone());
        self.spawn_or(|e| Msg::BuildFinished(Err(e)), move |tx, ctx| {
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let result = build::run_build(&env, BuildAction::Build, &project.path, &configuration, Default::default(), &cancel, move |line, kind| {
                let _ = line_tx.send(Msg::Output(Log::Build, line, kind));
                line_ctx.request_repaint();
            });
            let built = matches!(&result, Ok(r) if r.success);
            let _ = tx.send(Msg::BuildFinished(result));
            if built {
                let target = build::resolve_target_path(&env, &project, &configuration, launch.framework.as_deref()).map(|dll| (dll, launch));
                let _ = tx.send(Msg::DebugReady(target));
            }
        });
    }

    /// Debug of a packaged Windows app (MAUI or WinUI 3, MSIX): it is built, registered and
    /// started by its id in the Run window, then the debugger attaches to its process.
    fn debug_packaged_app(&mut self, project: crate::core::project::Project, framework: String, launch: crate::core::runconfig::Launch) {
        self.show_tool(Tool::Run);
        self.run_log.push((tr("Packaged Windows app: it is started by Windows, then the debugger attaches to it (code that runs before the attach does not stop at breakpoints).").to_string(), OutputKind::Info));
        let cancel = CancelToken::new();
        self.run_cancel = Some(cancel.clone());
        let env = self.env.clone();
        let configuration = self.configuration.clone();
        let name = project.name.clone();
        self.spawn_or(|e| Msg::RunFinished(Err(e)), move |tx, ctx| {
            let (line_tx, line_ctx, attach_tx) = (tx.clone(), ctx.clone(), tx.clone());
            let output = move |line, kind| {
                let _ = line_tx.send(Msg::Output(Log::Run, line, kind));
                line_ctx.request_repaint();
            };
            let started = move |pid: u32| {
                super::tech::send(&attach_tx, move |app| {
                    let process = crate::core::processes::ProcessInfo { pid, name, command: String::new(), dotnet: true };
                    app.attach_debugger(process, false);
                });
            };
            let result = build::run_packaged_windows(&env, &project, &configuration, &framework, launch.build, &cancel, output, started);
            let _ = tx.send(Msg::RunFinished(result));
        });
    }

    /// netcoredbg is installed; else the dialog that installs it is shown.
    pub(super) fn ensure_netcoredbg(&mut self) -> bool {
        if sdk::debugger_executable(&self.paths).is_some() {
            return true;
        }
        let resource = MissingResource {
            kind: ResourceKind::Debugger,
            id: "netcoredbg".into(),
            title: tr(".NET debugger (netcoredbg)").into(),
            reason: tr("Needed for breakpoints, stepping and inspecting variables. Open-source, downloaded from GitHub into workspace/tools.").into(),
        };
        self.dialog = Some(super::dialogs::Dialog::resources(&[resource]));
        false
    }

    /// Python, Go, Rust, C and C++: find the adapter (and build a native program) in the
    /// background, then start the session.
    fn start_native_debugging(&mut self, project: crate::core::project::Project, toolchain: Toolchain, launch: crate::core::runconfig::Launch, config_name: String) {
        let Some(kind) = AdapterKind::for_toolchain(Some(toolchain)) else {
            self.toast(trf("Step-by-step debugging is not available for {0} yet: the project is started with Run.", &[toolchain.short()]), None);
            self.run();
            return;
        };
        self.save_all();
        self.run_log.clear();
        self.debugger.missing = None;
        self.run_log.push((format!("Run configuration: {config_name}"), OutputKind::Info));
        let native = matches!(toolchain, Toolchain::Rust | Toolchain::Cpp);
        let cancel = CancelToken::new();
        if native && launch.build {
            self.build_log.clear();
            self.build_diagnostics.clear();
            self.show_tool(Tool::Build);
            self.build_cancel = Some(cancel.clone());
        }
        let (paths, configuration) = (self.paths.clone(), self.configuration.clone());
        // A panic while building ends the build (when one was started) and says so.
        let building = native && launch.build;
        self.spawn_or(move |e| building.then(|| Msg::BuildFinished(Err(e))), move |tx, ctx| {
            let send = |msg: DebugMsg| {
                let _ = tx.send(Msg::Debug(msg));
            };
            let adapter = match debugadapter::locate(&paths, kind, project.dir()) {
                Ok(adapter) => adapter,
                Err(missing) => {
                    if native && launch.build {
                        let _ = tx.send(Msg::BuildFinished(Err(missing.message.clone())));
                    }
                    return send(DebugMsg::Missing(missing));
                }
            };
            let dir = project.dir().to_path_buf();
            let mut spec = LaunchSpec { program: dir.clone(), args: launch.arguments.clone(), cwd: launch.working_directory.clone(), env: launch.environment.clone(), django: false };
            match toolchain {
                Toolchain::Python => match crate::core::project::python_entry(&dir) {
                    Some(entry) => {
                        spec.program = dir.join(&entry);
                        if entry == "manage.py" {
                            // The reloader would start the server in a child the debugger does not follow.
                            spec.args = ["runserver", "--noreload"].iter().map(|s| s.to_string()).chain(launch.arguments.iter().cloned()).collect();
                            spec.django = true;
                        }
                    }
                    None => return send(DebugMsg::Failed("No main.py, app.py, manage.py or __main__.py was found in the project folder.".into())),
                },
                Toolchain::Go => {} // Delve builds the package itself.
                _ => {
                    if launch.build {
                        let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
                        let result = build::run_native_build(&paths, &project, BuildAction::Build, &configuration, &cancel, move |line, kind| {
                            let _ = line_tx.send(Msg::Output(Log::Build, line, kind));
                            line_ctx.request_repaint();
                        });
                        let built = matches!(&result, Ok(r) if r.success);
                        let _ = tx.send(Msg::BuildFinished(result));
                        if !built {
                            return;
                        }
                    }
                    let release = configuration.eq_ignore_ascii_case("Release");
                    let program = if toolchain == Toolchain::Rust {
                        debugadapter::cargo_executable(&dir, release).ok_or_else(|| "The executable built by cargo was not found in the target folder.".to_string())
                    } else {
                        build::native_run_step(&project, &configuration).map(|step| PathBuf::from(step.program))
                    };
                    match program {
                        Ok(program) => spec.program = program,
                        Err(error) => return send(DebugMsg::Failed(error)),
                    }
                }
            }
            let title = spec.program.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| project.name.clone());
            send(DebugMsg::Ready { adapter, target: Target::Launch(spec), title });
        });
    }

    /// The .NET build succeeded: launch the program under netcoredbg, as its run configuration
    /// says (arguments, working directory, environment).
    pub(super) fn launch_debugger(&mut self, program: PathBuf, launch: crate::core::runconfig::Launch) {
        let Some(debugger) = sdk::debugger_executable(&self.paths) else { return };
        let mut env = launch.environment.clone();
        for (key, value) in [("DOTNET_ENVIRONMENT", "Development"), ("ASPNETCORE_ENVIRONMENT", "Development")] {
            if !env.iter().any(|(k, _)| k == key) {
                env.insert(0, (key.to_string(), value.to_string()));
            }
        }
        let title = program.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let spec = LaunchSpec { program, args: launch.arguments.clone(), cwd: launch.working_directory.clone(), env, django: false };
        self.start_session(DebugAdapter::netcoredbg(debugger), Target::Launch(spec), title);
    }

    /// Starts the adapter and sends `initialize`; the rest follows its answers.
    pub(super) fn start_session(&mut self, adapter: DebugAdapter, target: Target, title: String) {
        if self.debug.is_some() {
            self.stop_debugging();
        }
        // The adapter's environment: the .NET one for netcoredbg, the toolchains' otherwise.
        let mut environment = if adapter.kind == AdapterKind::NetCoreDbg {
            let installation = self.env.active();
            self.env.environment(installation.as_ref())
        } else {
            crate::core::toolchain::environment(&self.paths)
        };
        let cwd = match &target {
            Target::Launch(spec) => {
                if adapter.kind == AdapterKind::NetCoreDbg {
                    environment.extend(spec.env.iter().cloned());
                }
                spec.cwd.clone()
            }
            Target::Attach { .. } => self.solution.as_ref().map(|s| s.root.clone()).unwrap_or_else(|| std::env::temp_dir()),
        };
        let cwd = if cwd.is_dir() { cwd } else { std::env::temp_dir() };
        let ctx = self.ctx.clone();
        let args: Vec<&str> = adapter.args.iter().map(String::as_str).collect();
        match DapClient::start_with(&adapter.program, &args, &environment, &cwd, adapter.transport, move || ctx.request_repaint()) {
            Ok(client) => {
                let mut pending = HashMap::new();
                pending.insert(client.initialize(adapter.kind.adapter_id()), Pending::Initialize);
                let what = match &target {
                    Target::Launch(spec) => format!("Debugging {} with {}", spec.program.display(), adapter.kind.label()),
                    Target::Attach { pid } => format!("Attaching {} to process {pid}", adapter.kind.label()),
                };
                self.run_log.push((what, OutputKind::Command));
                self.debug = Some(DebugSession {
                    client,
                    adapter,
                    target,
                    caps: Capabilities::default(),
                    state: DebugState::Starting,
                    title,
                    thread: 0,
                    threads: vec![],
                    stopped_thread: 0,
                    frames: vec![],
                    selected_frame: 0,
                    scopes: vec![],
                    variables: HashMap::new(),
                    expanded: HashSet::new(),
                    pending,
                    stop_reason: String::new(),
                    exception: None,
                    watch_values: HashMap::new(),
                    evaluation: None,
                    editing: None,
                    selected_variable: None,
                    stop_hits: vec![],
                    stop_on_breakpoint: false,
                    logs: HashMap::new(),
                    next_log: 0,
                    inline_scope: 0,
                });
                self.show_tool(Tool::Run);
            }
            Err(error) => {
                self.run_log.push((error.clone(), OutputKind::Error));
                self.error(error);
            }
        }
    }

    pub(super) fn on_debug_msg(&mut self, msg: DebugMsg) {
        match msg {
            DebugMsg::Ready { adapter, target, title } => self.start_session(adapter, target, title),
            DebugMsg::Missing(missing) => {
                self.run_log.push((missing.message.clone(), OutputKind::Error));
                self.error(missing.message.clone());
                self.debugger.tab = DebugTab::Session;
                self.debugger.missing = Some(missing);
                self.debugger.test_host_wanted = false;
                self.show_tool(Tool::Debug);
            }
            DebugMsg::Failed(error) => {
                self.run_log.push((error.clone(), OutputKind::Error));
                self.error(error);
            }
            DebugMsg::Installed(result) => {
                self.debugger.installing = false;
                match result {
                    Ok(()) => {
                        self.debugger.missing = None;
                        self.toast("Debugger installed. Start debugging again.", Some(Severity::Info));
                    }
                    Err(error) => {
                        self.run_log.push((error.clone(), OutputKind::Error));
                        self.error(trf("The debugger could not be installed: {0}", &[&error]));
                    }
                }
            }
            DebugMsg::Processes(list) => {
                if let Some(dialog) = &mut self.debugger.attach {
                    dialog.processes = Some(list);
                }
            }
            DebugMsg::TestHost(pid) => self.attach_test_host(pid),
        }
    }

    /// Installs the missing adapter with the command `debugadapter::locate` proposed.
    pub(super) fn install_missing_adapter(&mut self) {
        let Some(spec) = self.debugger.missing.as_ref().and_then(|m| m.install.clone()) else { return };
        self.debugger.installing = true;
        self.run_log.push((spec.display(), OutputKind::Command));
        self.show_tool(Tool::Run);
        self.spawn(move |tx, ctx| {
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let result = crate::core::process::run(&spec, &CancelToken::new(), move |line, is_error| {
                let _ = line_tx.send(Msg::Output(Log::Run, line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard }));
                line_ctx.request_repaint();
            });
            let result = match result {
                Ok(Some(0)) => Ok(()),
                Ok(code) => Err(format!("{} exited with code {}", spec.display(), code.unwrap_or(-1))),
                Err(error) => Err(error),
            };
            let _ = tx.send(Msg::Debug(DebugMsg::Installed(result)));
        });
    }

    pub(super) fn stop_debugging(&mut self) {
        if let Some(session) = self.debug.take() {
            let detached = session.client.is_attached();
            drop(session);
            self.run_log.push((if detached { "Detached from the process." } else { "Debug session stopped." }.into(), OutputKind::Info));
        }
        self.session_ended();
    }

    /// Clears what a session showed (execution point, values, verification of breakpoints).
    fn session_ended(&mut self) {
        self.clear_execution_marker();
        self.debugger.hover = None;
        self.breakpoints.remove_temporary();
        self.breakpoints.reset_status();
        self.refresh_breakpoint_marks();
        super::debug_editor::PAUSED.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn debug_step(&mut self, step: Step) {
        let Some(session) = &mut self.debug else { return };
        if session.state != DebugState::Paused {
            return;
        }
        match step {
            Step::Over => session.client.step_over(session.thread),
            Step::Into => session.client.step_in(session.thread),
            Step::Out => session.client.step_out(session.thread),
        };
        session.state = DebugState::Running;
        self.clear_execution_marker();
    }

    pub(super) fn debug_pause(&mut self) {
        if let Some(session) = &self.debug {
            if session.state == DebugState::Running {
                // Any thread will do: the adapter stops them all.
                let thread = if session.thread != 0 { session.thread } else { session.threads.first().map(|t| t.id).unwrap_or(1) };
                session.client.pause(thread);
            }
        }
    }

    pub(super) fn clear_execution_marker(&mut self) {
        for doc in &mut self.docs {
            doc.execution_line = None;
            doc.inline_values.clear();
        }
        self.debugger.hover = None;
        super::debug_editor::PAUSED.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn show_frame(&mut self, frame: &Frame) {
        self.clear_execution_marker();
        super::debug_editor::PAUSED.store(true, std::sync::atomic::Ordering::Relaxed);
        let Some(path) = frame.path.clone().filter(|p| p.is_file()) else { return };
        self.open_at(&path, frame.line.max(1), 0, 0);
        if let Some(doc) = self.docs.iter_mut().find(|d| crate::core::paths::same_path(&d.path, &path)) {
            doc.execution_line = Some(frame.line);
        }
    }

    /// Shows another frame of the stack: its scopes, watches and values.
    pub(super) fn select_frame(&mut self, index: usize) {
        let watches = self.debugger.saved.watches.clone();
        let Some(session) = &mut self.debug else { return };
        let Some(frame) = session.frames.get(index).cloned() else { return };
        session.selected_frame = index;
        session.scopes.clear();
        session.variables.clear();
        session.expanded.clear();
        session.editing = None;
        session.inline_scope = 0;
        let id = session.client.scopes(frame.id);
        session.pending.insert(id, Pending::Scopes);
        session.refresh_watches(&watches);
        self.show_frame(&frame);
        self.refresh_inline_values();
    }

    /// Shows the stack of another thread.
    pub(super) fn select_thread(&mut self, thread: i64) {
        let Some(session) = &mut self.debug else { return };
        if !session.paused() || session.thread == thread {
            return;
        }
        session.thread = thread;
        session.clear_stop();
        let id = session.client.stack_trace(thread);
        session.pending.insert(id, Pending::Stack { fresh: false });
    }

    pub(super) fn handle_debug_events(&mut self) {
        let Some(mut session) = self.debug.take() else { return };
        let events: Vec<DapEvent> = session.client.events.try_iter().collect();
        let mut ended = false;
        for event in events {
            match event {
                DapEvent::Response { seq, success, message, body, command } => {
                    let Some(pending) = session.pending.remove(&seq) else { continue };
                    if self.on_debug_response(&mut session, pending, success, message, body, &command) {
                        ended = true;
                    }
                }
                DapEvent::Initialized => {
                    let paths: Vec<PathBuf> = self.breakpoints.files.keys().cloned().collect();
                    for path in paths {
                        let list = self.breakpoints.dap_breakpoints(&path, &session.caps);
                        if !list.is_empty() {
                            let id = session.client.set_breakpoints(&path, list);
                            session.pending.insert(id, Pending::Breakpoints(path));
                        }
                    }
                    if !session.caps.exception_filters.is_empty() {
                        let id = session.client.set_exception_breakpoints(&self.debugger.saved.enabled_filters(&session.caps));
                        session.pending.insert(id, Pending::Ignore);
                    }
                    if session.caps.configuration_done {
                        let id = session.client.configuration_done();
                        session.pending.insert(id, Pending::Ignore);
                    }
                    session.state = DebugState::Running;
                }
                DapEvent::Stopped { reason, thread_id, text, hit_breakpoints, .. } => {
                    session.state = DebugState::Paused;
                    if thread_id != 0 {
                        session.thread = thread_id;
                        session.stopped_thread = thread_id;
                    }
                    session.stop_reason = if text.is_empty() { reason.clone() } else { format!("{reason}: {text}") };
                    session.clear_stop();
                    session.stop_hits = hit_breakpoints;
                    session.stop_on_breakpoint = reason.contains("breakpoint");
                    // Run to cursor: its breakpoint goes at the first stop, wherever it is.
                    for path in self.breakpoints.remove_temporary() {
                        let list = self.breakpoints.dap_breakpoints(&path, &session.caps);
                        let id = session.client.set_breakpoints(&path, list);
                        session.pending.insert(id, Pending::Breakpoints(path));
                    }
                    self.refresh_breakpoint_marks();
                    let id = session.client.threads();
                    session.pending.insert(id, Pending::Threads);
                    let id = session.client.stack_trace(session.thread);
                    session.pending.insert(id, Pending::Stack { fresh: true });
                    if reason == "exception" && session.caps.exception_info {
                        let id = session.client.exception_info(session.thread);
                        session.pending.insert(id, Pending::ExceptionInfo);
                    }
                    if reason == "exception" && !session.caps.exception_info {
                        session.exception = Some(ExceptionInfo { description: text.clone(), ..Default::default() });
                    }
                }
                DapEvent::Continued => {
                    session.state = DebugState::Running;
                    self.clear_execution_marker();
                }
                DapEvent::Output { category, text } => {
                    if category != "telemetry" {
                        let kind = if category == "stderr" { OutputKind::Error } else if category == "console" || category == "important" { OutputKind::Info } else { OutputKind::Standard };
                        for line in text.trim_end_matches(['\r', '\n']).lines() {
                            self.run_log.push((line.to_string(), kind));
                        }
                    }
                }
                DapEvent::Breakpoint(answer) => {
                    self.breakpoints.apply_event(&answer);
                    self.refresh_breakpoint_marks();
                }
                DapEvent::Thread { .. } => {
                    if session.paused() {
                        let id = session.client.threads();
                        session.pending.insert(id, Pending::Threads);
                    }
                }
                DapEvent::ReverseRequest { seq, command } => session.client.decline(seq, &command),
                DapEvent::Exited(code) => {
                    self.run_log.push((format!("Process finished with exit code {code}."), if code == 0 { OutputKind::Success } else { OutputKind::Error }));
                }
                DapEvent::Terminated | DapEvent::Closed => ended = true,
            }
        }
        if ended {
            drop(session);
            self.session_ended();
            if self.layout.visible(Tool::Debug) && !self.layout.is_floating(Tool::Debug) && self.layout.anchor(Tool::Debug) == self.layout.anchor(Tool::Run) {
                self.show_tool(Tool::Run);
            }
        } else {
            self.debug = Some(session);
        }
    }

    /// Reads one response. Returns true when the session cannot go on.
    fn on_debug_response(&mut self, session: &mut DebugSession, pending: Pending, success: bool, message: String, body: serde_json::Value, command: &str) -> bool {
        match pending {
            Pending::Initialize if success => {
                session.caps = dap::parse_capabilities(&body);
                if !session.caps.exception_filters.is_empty() {
                    self.debugger.known_filters = session.caps.exception_filters.clone();
                    self.debugger.saved.known_filters = self.debugger.known_filters.iter().map(|f| (f.id.clone(), f.label.clone(), f.default)).collect();
                    self.save_debug_state();
                }
                super::debug_editor::GOTO.store(session.caps.goto_targets, std::sync::atomic::Ordering::Relaxed);
                let id = match &session.target {
                    Target::Launch(spec) => session.client.launch(session.adapter.launch_arguments(spec)),
                    Target::Attach { pid } => session.client.attach(session.adapter.attach_arguments(*pid)),
                };
                session.pending.insert(id, Pending::Start);
            }
            Pending::Initialize | Pending::Start if !success => {
                let what = if command == "attach" { "attach to the process" } else { "start the program" };
                let error = format!("The debugger ({}) could not {what}: {message}", session.adapter.kind.label());
                self.run_log.push((error, OutputKind::Error));
                let template = if command == "attach" { "The debugger ({0}) could not attach to the process: {1}" } else { "The debugger ({0}) could not start the program: {1}" };
                self.error(trf(template, &[session.adapter.kind.label(), &message]));
                return true;
            }
            Pending::Breakpoints(path) => {
                if success {
                    self.breakpoints.apply_response(&path, &body);
                } else {
                    for breakpoint in self.breakpoints.files.get_mut(&path).into_iter().flatten().filter(|b| b.enabled) {
                        breakpoint.status = crate::core::breakpoints::Verification::Unverified(message.clone());
                    }
                }
                self.refresh_breakpoint_marks();
            }
            Pending::Threads if success => {
                session.threads = dap::parse_threads(&body);
                if session.thread == 0 {
                    session.thread = session.threads.first().map(|t| t.id).unwrap_or(0);
                }
            }
            Pending::Stack { fresh } if success => {
                session.frames = dap::parse_frames(&body);
                // Show the innermost frame that has source code.
                session.selected_frame = session.frames.iter().position(|f| f.path.as_ref().map(|p| p.is_file()).unwrap_or(false)).unwrap_or(0);
                if fresh && self.log_at_stop(session) {
                    // A breakpoint that only logs: on with the program.
                    session.client.resume(session.thread);
                    session.state = DebugState::Running;
                    return false;
                }
                if let Some(frame) = session.frames.get(session.selected_frame).cloned() {
                    self.show_frame(&frame);
                    let id = session.client.scopes(frame.id);
                    session.pending.insert(id, Pending::Scopes);
                }
                session.refresh_watches(&self.debugger.saved.watches);
                if fresh {
                    self.show_tool(Tool::Debug);
                    self.debugger.tab = DebugTab::Session;
                    if session.stop_reason.starts_with("exception") && session.exception.is_none() && !session.caps.exception_info {
                        self.toast(trf("Exception — {0}", &[&session.stop_reason]), Some(Severity::Error));
                    }
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            }
            Pending::Scopes if success => {
                session.scopes = dap::parse_scopes(&body);
                if let Some(scope) = session.scopes.iter().find(|s| !s.expensive && s.reference != 0) {
                    let reference = scope.reference;
                    session.expanded.insert(reference);
                    session.inline_scope = reference;
                    session.request_variables(reference);
                }
            }
            Pending::Variables(reference) if success => {
                session.variables.insert(reference, dap::parse_variables(&body));
                if reference == session.inline_scope {
                    self.inline_values_for(session);
                }
            }
            Pending::Watch(expression) => {
                session.watch_values.insert(expression.clone(), if success { Ok(dap::parse_value(&body, &expression)) } else { Err(message) });
            }
            Pending::Evaluate(expression) => {
                session.evaluation = Some((expression.clone(), if success { Ok(dap::parse_value(&body, &expression)) } else { Err(message) }));
            }
            Pending::Hover(expression) => self.on_hover_value(&expression, if success { Ok(dap::parse_value(&body, &expression)) } else { Err(message) }),
            Pending::ExceptionInfo if success => {
                let info = dap::parse_exception_info(&body);
                self.run_log.push((format!("Exception: {}", info.summary()), OutputKind::Error));
                session.exception = Some(info);
                self.inline_values_for(session);
            }
            Pending::SetVariable { container, name } => {
                if success {
                    let updated = dap::parse_value(&body, &name);
                    if let Some(variable) = session.variables.get_mut(&container).and_then(|list| list.iter_mut().find(|v| v.name == name)) {
                        variable.value = updated.value;
                        if !updated.type_name.is_empty() {
                            variable.type_name = updated.type_name;
                        }
                        if updated.reference != 0 {
                            variable.reference = updated.reference;
                        }
                    }
                    session.editing = None;
                    session.refresh_watches(&self.debugger.saved.watches);
                    self.inline_values_for(session);
                } else if let Some(edit) = session.editing.as_mut().filter(|e| e.container == container && e.name == name) {
                    edit.error = Some(if message.is_empty() { tr("The value could not be set.").into() } else { message });
                }
            }
            Pending::GotoTargets => match dap::parse_goto_targets(&body).first() {
                Some(target) if success => {
                    let id = session.client.goto(session.thread, target.id);
                    session.pending.insert(id, Pending::Ignore);
                }
                _ => self.toast(if message.is_empty() { tr("The execution point cannot move there.").to_string() } else { trf("The execution point cannot move there: {0}", &[&message]) }, None),
            },
            Pending::Log { id, index } => {
                if let Some(log) = session.logs.get_mut(&id) {
                    log.values.insert(index, if success { dap::parse_value(&body, "").value } else { format!("<{message}>") });
                    if log.complete() {
                        let text = log.text();
                        session.logs.remove(&id);
                        self.run_log.push((text, OutputKind::Info));
                    }
                }
            }
            _ => {}
        }
        false
    }

    /// At a breakpoint stop: the breakpoint's log message when the client writes it (the
    /// adapter has no logpoints, or the breakpoint also stops). True when the breakpoint
    /// does not suspend (the program goes on).
    fn log_at_stop(&mut self, session: &mut DebugSession) -> bool {
        if !session.stop_on_breakpoint {
            return false;
        }
        let top = session.frames.first().cloned();
        let found = session.stop_hits.iter().find_map(|id| self.breakpoints.by_adapter_id(*id)).or_else(|| {
            let top = top.as_ref()?;
            let path = top.path.as_ref()?;
            let (file, list) = self.breakpoints.files.iter().find(|(p, _)| crate::core::paths::same_path(p, path))?;
            list.iter().find(|b| b.line == top.line && b.enabled).map(|b| (file.clone(), b.clone()))
        });
        let Some((path, breakpoint)) = found else { return false };
        if !breakpoint.logs_locally(&path, &session.caps) {
            return false;
        }
        let log = PendingLog::new(&breakpoint.message(&path));
        let expressions = crate::core::breakpoints::log_expressions(&log.segments);
        if expressions.is_empty() {
            self.run_log.push((log.text(), OutputKind::Info));
        } else {
            let id = session.next_log;
            session.next_log += 1;
            let frame = top.map(|f| f.id).unwrap_or(0);
            for (index, expression) in expressions.iter().enumerate() {
                let request = session.client.evaluate(expression, frame, "watch");
                session.pending.insert(request, Pending::Log { id, index });
            }
            session.logs.insert(id, log);
        }
        !breakpoint.suspend
    }

    /// Debug controls shown in the top bar while a session is active (right-to-left layout).
    pub(super) fn debug_controls(&mut self, ui: &mut Ui, th: &Theme) {
        use super::keymap::Command;
        let c = th.c;
        let Some(state) = self.debug.as_ref().map(|s| s.state) else { return };
        let attached = self.debug.as_ref().is_some_and(|s| s.client.is_attached());
        let paused = state == DebugState::Paused;
        let tip = |title: &str, shortcut: String| {
            let title = crate::core::i18n::tr(title);
            if shortcut.is_empty() { title.to_string() } else { format!("{title} ({shortcut})") }
        };
        let stop = if attached { "Detach from the process" } else { "Stop debugging" };
        if widgets::icon_button_colored(ui, th, icons::STOP, &tip(stop, self.keymap.label(Command::Stop)), c.error, 32.0).clicked() {
            self.stop_debugging();
        }
        ui.add_enabled_ui(paused, |ui| {
            if widgets::icon_button(ui, th, icons::ARROW_UPWARD, &tip("Step out", self.keymap.label(Command::StepOut))).clicked() {
                self.debug_step(Step::Out);
            }
            if widgets::icon_button(ui, th, icons::ARROW_DOWNWARD, &tip("Step into", self.keymap.label(Command::StepInto))).clicked() {
                self.debug_step(Step::Into);
            }
            if widgets::icon_button(ui, th, icons::ARROW_FORWARD, &tip("Step over", self.keymap.label(Command::StepOver))).clicked() {
                self.debug_step(Step::Over);
            }
        });
        if paused {
            if widgets::icon_button_tonal(ui, th, icons::PLAY_ARROW, &tip("Continue", self.keymap.label(Command::Debug)), c.primary, c.on_primary).clicked() {
                self.debug_or_continue();
            }
        } else if widgets::icon_button_tonal(ui, th, icons::PAUSE, "Pause", c.secondary_container, c.on_secondary_container).clicked() {
            self.debug_pause();
        }
        let label = match state {
            DebugState::Starting => "Starting debugger…",
            DebugState::Running => "Debugging",
            DebugState::Paused => "Paused",
        };
        widgets::badge(ui, tr(label), if paused { c.tertiary_container } else { c.surface_container_highest }, if paused { c.on_tertiary_container } else { c.on_surface_variant });
    }

    /// Ctrl+R-like actions of the editor and the menus that need the debugger.
    pub(super) fn debug_request(&mut self, index: usize, request: super::debug_editor::DebugRequest) {
        use super::debug_editor::DebugRequest;
        let path = self.docs.get(index).map(|d| d.path.clone());
        match request {
            DebugRequest::BreakpointMenu { line, pos } => {
                if let Some(path) = path {
                    self.open_breakpoint_popup(&path, line, pos);
                }
            }
            DebugRequest::AddWatch(expression) => self.add_watch(expression),
            DebugRequest::Evaluate(expression) => self.evaluate_expression(expression),
            DebugRequest::RunToCursor { line } => {
                if let Some(path) = path {
                    self.run_to_cursor(&path, line);
                }
            }
            DebugRequest::SetNextStatement { line } => {
                if let Some(path) = path {
                    self.set_next_statement(&path, line);
                }
            }
            DebugRequest::DebugTests { ids } => self.debug_tests(ids),
        }
    }

    pub(super) fn add_watch(&mut self, expression: String) {
        let expression = expression.trim().to_string();
        if expression.is_empty() {
            return;
        }
        if !self.debugger.saved.watches.contains(&expression) {
            self.debugger.saved.watches.push(expression.clone());
            self.save_debug_state();
        }
        if let Some(session) = self.debug.as_mut().filter(|s| s.paused()) {
            let id = session.client.evaluate(&expression, session.frame_id(), "watch");
            session.pending.insert(id, Pending::Watch(expression));
        }
        self.debugger.tab = DebugTab::Session;
        self.show_tool(Tool::Debug);
    }

    /// Evaluate expression (Rider's Alt+F8): in the Debug window's field, evaluated at once
    /// when there is an expression.
    pub(super) fn evaluate_expression(&mut self, expression: String) {
        self.debugger.tab = DebugTab::Session;
        self.show_tool(Tool::Debug);
        self.debugger.evaluate_focus = true;
        if !expression.trim().is_empty() {
            self.debugger.evaluate = expression;
            self.run_evaluation();
        }
    }

    pub(super) fn run_evaluation(&mut self) {
        let expression = self.debugger.evaluate.trim().to_string();
        if expression.is_empty() {
            return;
        }
        self.debugger.history.retain(|e| e != &expression);
        self.debugger.history.insert(0, expression.clone());
        self.debugger.history.truncate(30);
        let Some(session) = self.debug.as_mut().filter(|s| s.paused()) else {
            self.toast("Expressions are evaluated while the program is paused.", None);
            return;
        };
        let id = session.client.evaluate(&expression, session.frame_id(), "repl");
        session.pending.insert(id, Pending::Evaluate(expression));
    }

    /// Run to cursor: a temporary breakpoint at the line, removed at the next stop.
    pub(super) fn run_to_cursor(&mut self, path: &Path, line: usize) {
        if self.breakpoints.get(path, line).is_none_or(|b| !b.enabled) {
            self.breakpoints.set(path, crate::core::breakpoints::Breakpoint { line, temporary: true, ..Default::default() });
        }
        match &mut self.debug {
            Some(session) => {
                if session.state != DebugState::Starting {
                    let list = self.breakpoints.dap_breakpoints(path, &session.caps);
                    let id = session.client.set_breakpoints(path, list);
                    session.pending.insert(id, Pending::Breakpoints(path.to_path_buf()));
                }
                if session.paused() {
                    session.client.resume(session.thread);
                    session.state = DebugState::Running;
                    self.clear_execution_marker();
                }
            }
            None => self.start_debugging(),
        }
    }

    pub(super) fn set_next_statement(&mut self, path: &Path, line: usize) {
        let Some(session) = self.debug.as_mut().filter(|s| s.paused()) else { return };
        if !session.caps.goto_targets {
            let label = session.adapter.kind.label();
            self.toast(trf("{0} cannot move the execution point.", &[label]), None);
            return;
        }
        let id = session.client.goto_targets(path, line);
        session.pending.insert(id, Pending::GotoTargets);
    }
}
