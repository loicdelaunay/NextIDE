//! Debugging: sessions driven through the Debug Adapter Protocol (netcoredbg), breakpoints,
//! stepping, the call stack and the variables tree.

use super::app::{App, Log, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::build::{self, BuildAction, OutputKind, Severity};
use crate::core::dap::{self, DapClient, DapEvent, Frame, Scope, Variable};
use crate::core::process::CancelToken;
use crate::core::sdk::{self, MissingResource, ResourceKind};
use egui::{Align2, Frame as UiFrame, Sense, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugState {
    Starting,
    Running,
    Paused,
}

enum Pending {
    Initialize,
    Launch,
    Stack,
    Scopes,
    Variables(i64),
}

pub struct DebugSession {
    client: DapClient,
    pub state: DebugState,
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    environment: HashMap<String, String>,
    thread: i64,
    pub frames: Vec<Frame>,
    pub selected_frame: usize,
    pub scopes: Vec<Scope>,
    pub variables: HashMap<i64, Vec<Variable>>,
    pub expanded: HashSet<i64>,
    pending: HashMap<i64, Pending>,
    pub stop_reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Over,
    Into,
    Out,
}

impl App {
    pub(super) fn toggle_breakpoint(&mut self, path: &Path, line: usize) {
        let lines = self.breakpoints.entry(path.to_path_buf()).or_default();
        if !lines.remove(&line) {
            lines.insert(line);
        }
        let lines = lines.clone();
        if let Some(doc) = self.docs.iter_mut().find(|d| crate::core::paths::same_path(&d.path, &path)) {
            doc.breakpoints = lines.clone();
        }
        if let Some(session) = &self.debug {
            if session.state != DebugState::Starting {
                session.client.set_breakpoints(path, &lines.iter().copied().collect::<Vec<_>>());
            }
        }
    }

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
        let Some(project) = solution.projects.iter().find(|x| x.path == config.project).cloned() else {
            self.toast(format!("The project of the run configuration \"{}\" is not in the solution.", config.name), None);
            return;
        };
        if let Some(toolchain) = project.toolchain() {
            self.toast(format!("Step-by-step debugging is available for .NET projects. {} is started with Run instead.", toolchain.short()), None);
            self.run();
            return;
        }
        if self.env.active().is_none() {
            self.error(sdk::NO_SDK);
            return;
        }
        if sdk::debugger_executable(&self.paths).is_none() {
            let resource = MissingResource {
                kind: ResourceKind::Debugger,
                id: "netcoredbg".into(),
                title: ".NET debugger (netcoredbg)".into(),
                reason: "Needed for breakpoints, stepping and inspecting variables. Open-source, downloaded from GitHub into workspace/tools.".into(),
            };
            self.dialog = Some(super::dialogs::Dialog::resources(&[resource]));
            return;
        }

        self.save_all();
        self.run_log.clear();
        let env = self.env.clone();
        let configuration = self.configuration.clone();
        let launch = config.resolve();
        self.run_log.push((format!("Run configuration: {}", config.name), OutputKind::Info));
        if !launch.build {
            // Not built first: the output of the last build is launched.
            self.spawn(move |tx, _| {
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
        self.spawn(move |tx, ctx| {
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

    /// The build succeeded: start the adapter and launch the program under it, as its run
    /// configuration says (arguments, working directory, environment).
    pub(super) fn launch_debugger(&mut self, program: PathBuf, launch: crate::core::runconfig::Launch) {
        let (Some(debugger), Some(installation)) = (sdk::debugger_executable(&self.paths), self.env.active()) else { return };
        let mut environment = self.env.environment(Some(&installation));
        environment.insert("DOTNET_ENVIRONMENT".into(), "Development".into());
        environment.insert("ASPNETCORE_ENVIRONMENT".into(), "Development".into());
        environment.extend(launch.environment.iter().cloned());
        let cwd = launch.working_directory.clone();
        let ctx = self.ctx.clone();
        match DapClient::start(&debugger, &["--interpreter=vscode"], &environment, &cwd, move || ctx.request_repaint()) {
            Ok(client) => {
                let mut pending = HashMap::new();
                pending.insert(client.initialize(), Pending::Initialize);
                self.run_log.push((format!("Debugging {}", program.display()), OutputKind::Command));
                self.debug = Some(DebugSession {
                    client,
                    state: DebugState::Starting,
                    program,
                    args: launch.arguments.clone(),
                    cwd,
                    environment,
                    thread: 0,
                    frames: vec![],
                    selected_frame: 0,
                    scopes: vec![],
                    variables: HashMap::new(),
                    expanded: HashSet::new(),
                    pending,
                    stop_reason: String::new(),
                });
                self.show_tool(Tool::Run);
            }
            Err(error) => self.error(error),
        }
    }

    pub(super) fn stop_debugging(&mut self) {
        if self.debug.take().is_some() {
            self.run_log.push(("Debug session stopped.".into(), OutputKind::Info));
        }
        self.clear_execution_marker();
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
                session.client.pause(session.thread);
            }
        }
    }

    fn clear_execution_marker(&mut self) {
        for doc in &mut self.docs {
            doc.execution_line = None;
        }
    }

    fn show_frame(&mut self, frame: &Frame) {
        self.clear_execution_marker();
        let Some(path) = frame.path.clone().filter(|p| p.is_file()) else { return };
        self.open_at(&path, frame.line.max(1), 0, 0);
        if let Some(doc) = self.docs.iter_mut().find(|d| crate::core::paths::same_path(&d.path, &path)) {
            doc.execution_line = Some(frame.line);
        }
    }

    pub(super) fn handle_debug_events(&mut self) {
        let Some(mut session) = self.debug.take() else { return };
        let events: Vec<DapEvent> = session.client.events.try_iter().collect();
        let mut ended = false;
        for event in events {
            match event {
                DapEvent::Response { seq, success, message, body, .. } => match session.pending.remove(&seq) {
                    Some(Pending::Initialize) if success => {
                        let id = session.client.launch(&session.program, &session.args, &session.cwd, &session.environment);
                        session.pending.insert(id, Pending::Launch);
                    }
                    Some(Pending::Initialize) | Some(Pending::Launch) if !success => {
                        self.error(format!("The debugger could not start the program: {message}"));
                        ended = true;
                    }
                    Some(Pending::Stack) if success => {
                        session.frames = dap::parse_frames(&body);
                        // Show the innermost frame that has source code.
                        session.selected_frame = session.frames.iter().position(|f| f.path.as_ref().map(|p| p.is_file()).unwrap_or(false)).unwrap_or(0);
                        if let Some(frame) = session.frames.get(session.selected_frame).cloned() {
                            self.show_frame(&frame);
                            let id = session.client.scopes(frame.id);
                            session.pending.insert(id, Pending::Scopes);
                        }
                    }
                    Some(Pending::Scopes) if success => {
                        session.scopes = dap::parse_scopes(&body);
                        if let Some(scope) = session.scopes.iter().find(|s| !s.expensive && s.reference != 0) {
                            session.expanded.insert(scope.reference);
                            let id = session.client.variables(scope.reference);
                            session.pending.insert(id, Pending::Variables(scope.reference));
                        }
                    }
                    Some(Pending::Variables(reference)) if success => {
                        session.variables.insert(reference, dap::parse_variables(&body));
                    }
                    _ => {}
                },
                DapEvent::Initialized => {
                    for (path, lines) in &self.breakpoints {
                        if !lines.is_empty() {
                            session.client.set_breakpoints(path, &lines.iter().copied().collect::<Vec<_>>());
                        }
                    }
                    session.client.configuration_done();
                    session.state = DebugState::Running;
                }
                DapEvent::Stopped { reason, thread_id, text } => {
                    session.state = DebugState::Paused;
                    session.thread = thread_id;
                    session.stop_reason = if text.is_empty() { reason.clone() } else { format!("{reason}: {text}") };
                    session.frames.clear();
                    session.scopes.clear();
                    session.variables.clear();
                    session.expanded.clear();
                    let id = session.client.stack_trace(thread_id);
                    session.pending.insert(id, Pending::Stack);
                    self.show_tool(Tool::Debug);
                    if reason == "exception" {
                        self.toast(format!("Exception — {text}"), Some(Severity::Error));
                    }
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                DapEvent::Continued => {
                    session.state = DebugState::Running;
                    self.clear_execution_marker();
                }
                DapEvent::Output { category, text } => {
                    if category != "telemetry" {
                        let kind = if category == "stderr" { OutputKind::Error } else { OutputKind::Standard };
                        for line in text.trim_end_matches(['\r', '\n']).lines() {
                            self.run_log.push((line.to_string(), kind));
                        }
                    }
                }
                DapEvent::Exited(code) => {
                    self.run_log.push((format!("Process finished with exit code {code}."), if code == 0 { OutputKind::Success } else { OutputKind::Error }));
                }
                DapEvent::Terminated | DapEvent::Closed => ended = true,
            }
        }
        if ended {
            self.clear_execution_marker();
            if self.layout.visible(Tool::Debug) && !self.layout.is_floating(Tool::Debug) && self.layout.anchor(Tool::Debug) == self.layout.anchor(Tool::Run) {
                self.show_tool(Tool::Run);
            }
        } else {
            self.debug = Some(session);
        }
    }

    /// Debug controls shown in the top bar while a session is active (right-to-left layout).
    pub(super) fn debug_controls(&mut self, ui: &mut Ui, th: &Theme) {
        use super::keymap::Command;
        let c = th.c;
        let Some(state) = self.debug.as_ref().map(|s| s.state) else { return };
        let paused = state == DebugState::Paused;
        let tip = |title: &str, shortcut: String| if shortcut.is_empty() { title.to_string() } else { format!("{title} ({shortcut})") };
        if widgets::icon_button_colored(ui, th, icons::STOP, &tip("Stop debugging", self.keymap.label(Command::Stop)), c.error, 32.0).clicked() {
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
        } else if widgets::icon_button_tonal(ui, th, icons::HOURGLASS_EMPTY, "Pause", c.secondary_container, c.on_secondary_container).clicked() {
            self.debug_pause();
        }
        let label = match state {
            DebugState::Starting => "Starting debugger…",
            DebugState::Running => "Debugging",
            DebugState::Paused => "Paused",
        };
        widgets::badge(ui, label, if paused { c.tertiary_container } else { c.surface_container_highest }, if paused { c.on_tertiary_container } else { c.on_surface_variant });
    }

    pub(super) fn debug_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let Some(session) = &self.debug else {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                widgets::icon(ui, icons::BUG_REPORT, 40.0, c.outline);
                ui.add_space(6.0);
                widgets::text(ui, "No debug session", widgets::title(), c.on_surface_variant);
                let hint = format!("Click the gutter (or press {}) to set a breakpoint, then start debugging with {}.", self.keymap.label(super::keymap::Command::ToggleBreakpoint), self.keymap.label(super::keymap::Command::Debug));
                widgets::text(ui, hint, widgets::small(), c.outline);
            });
            return;
        };
        if session.state != DebugState::Paused {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                widgets::icon(ui, icons::PLAY_CIRCLE, 40.0, c.outline);
                ui.add_space(6.0);
                widgets::text(ui, "The program is running", widgets::title(), c.on_surface_variant);
                widgets::text(ui, "The call stack and variables appear when it stops on a breakpoint.", widgets::small(), c.outline);
            });
            return;
        }

        let mut select_frame = None;
        let mut expand: Option<i64> = None;
        egui::Panel::left("debug-stack").default_size(340.0).size_range(180.0..=700.0).resizable(true).show_separator_line(true).frame(UiFrame::NONE).show(ui, |ui| {
            ui.set_clip_rect(ui.max_rect());
            widgets::section(ui, &th, &format!("Call stack — {}", session.stop_reason));
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt("frames").auto_shrink([false, false]).show(ui, |ui| {
                for (index, frame) in session.frames.iter().enumerate() {
                    let selected = index == session.selected_frame;
                    let (rect, response) = widgets::row(ui, &th, ("frame", index), 26.0, selected);
                    let has_source = frame.path.is_some();
                    let fg = if selected { c.on_secondary_container } else if has_source { c.on_surface } else { c.outline };
                    let location = frame.path.as_ref().map(|p| format!("{}:{}", p.file_name().and_then(|n| n.to_str()).unwrap_or(""), frame.line)).unwrap_or_default();
                    let width = ui.painter().layout_no_wrap(location.clone(), widgets::small(), fg).size().x;
                    widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.center().y), rect.width() - width - 36.0, &frame.name, widgets::mono(12.0), fg);
                    ui.painter().text(pos2(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER, location, widgets::small(), Theme::alpha(fg, 0.7));
                    if response.clicked() && has_source {
                        select_frame = Some(index);
                    }
                }
            });
        });

        egui::CentralPanel::default().frame(UiFrame::NONE).show(ui, |ui| {
            ui.set_clip_rect(ui.max_rect());
            widgets::section(ui, &th, "Variables");
            ui.spacing_mut().item_spacing.y = 0.0;
            // Flatten the expanded part of the tree.
            struct Row<'a> {
                depth: usize,
                name: &'a str,
                value: &'a str,
                type_name: &'a str,
                reference: i64,
                expanded: bool,
                scope: bool,
            }
            fn push<'a>(session: &'a DebugSession, reference: i64, depth: usize, rows: &mut Vec<Row<'a>>) {
                let Some(variables) = session.variables.get(&reference) else { return };
                for variable in variables {
                    let expanded = variable.reference != 0 && session.expanded.contains(&variable.reference);
                    rows.push(Row { depth, name: &variable.name, value: &variable.value, type_name: &variable.type_name, reference: variable.reference, expanded, scope: false });
                    if expanded && depth < 24 {
                        push(session, variable.reference, depth + 1, rows);
                    }
                }
            }
            let mut rows: Vec<Row> = Vec::new();
            for scope in &session.scopes {
                let expanded = session.expanded.contains(&scope.reference);
                rows.push(Row { depth: 0, name: &scope.name, value: "", type_name: "", reference: scope.reference, expanded, scope: true });
                if expanded {
                    push(session, scope.reference, 1, &mut rows);
                }
            }
            egui::ScrollArea::vertical().id_salt("variables").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
                for (index, row) in rows[range.clone()].iter().enumerate() {
                    let (rect, response) = widgets::row(ui, &th, ("variable", range.start + index), 24.0, false);
                    let mut x = rect.left() + 10.0 + row.depth as f32 * 14.0;
                    if row.reference != 0 {
                        let glyph = if row.expanded { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                        ui.painter().text(pos2(x + 7.0, rect.center().y), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                    }
                    x += 18.0;
                    if row.scope {
                        ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, row.name, widgets::label(), c.on_surface);
                    } else {
                        let type_width = ui.painter().layout_no_wrap(row.type_name.to_string(), widgets::small(), c.outline).size().x.min(rect.width() * 0.3);
                        let name_width = widgets::paint_text_clipped(ui, pos2(x, rect.center().y), rect.width() * 0.35, row.name, widgets::mono(12.0), th.syntax(crate::core::syntax::Token::Property));
                        let value_color = if row.value.starts_with('"') { th.syntax(crate::core::syntax::Token::String) } else if row.value.chars().next().map(|ch| ch.is_ascii_digit() || ch == '-').unwrap_or(false) { th.syntax(crate::core::syntax::Token::Number) } else { c.on_surface };
                        widgets::paint_text_clipped(ui, pos2(x + name_width + 10.0, rect.center().y), rect.right() - x - name_width - type_width - 34.0, row.value, widgets::mono(12.0), value_color);
                        widgets::paint_text_clipped(ui, pos2(rect.right() - 12.0 - type_width, rect.center().y), type_width, row.type_name, widgets::small(), c.outline);
                    }
                    if response.clicked() && row.reference != 0 {
                        expand = Some(row.reference);
                    }
                }
                let _ = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
            });
        });

        if let Some(session) = &mut self.debug {
            if let Some(reference) = expand {
                if !session.expanded.remove(&reference) {
                    session.expanded.insert(reference);
                    if !session.variables.contains_key(&reference) {
                        let id = session.client.variables(reference);
                        session.pending.insert(id, Pending::Variables(reference));
                    }
                }
            }
            if let Some(index) = select_frame {
                session.selected_frame = index;
                session.scopes.clear();
                session.variables.clear();
                session.expanded.clear();
                let frame = session.frames[index].clone();
                let id = session.client.scopes(frame.id);
                session.pending.insert(id, Pending::Scopes);
                self.show_frame(&frame);
            }
        }
    }
}
