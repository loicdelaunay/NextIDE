//! Debug Adapter Protocol client, used to drive netcoredbg (`--interpreter=vscode`), debugpy,
//! Delve (`dlv dap`), lldb-dap and gdb (`-i dap`).
//!
//! Like the LSP client it never blocks the UI: requests return their sequence number and
//! everything the adapter says arrives as [`DapEvent`]s on a channel. Adapters speak over
//! stdin/stdout, or over a TCP port they print at start-up (Delve).

use super::lsp::read_message;
use super::process::{hide_console, kill_tree};
use super::Res;
use crossbeam_channel::{Receiver, Sender, unbounded};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
pub enum DapEvent {
    /// The adapter is ready to receive breakpoints.
    Initialized,
    Stopped { reason: String, thread_id: i64, text: String, hit_breakpoints: Vec<i64>, all_threads: bool },
    Continued,
    Output { category: String, text: String },
    Exited(i64),
    Terminated,
    /// A breakpoint changed (verified later, moved, removed): the breakpoint object.
    Breakpoint(Value),
    /// A thread started or exited.
    Thread { reason: String, thread_id: i64 },
    /// The adapter asks something of the client (runInTerminal, startDebugging…).
    ReverseRequest { seq: i64, command: String },
    Response { seq: i64, command: String, success: bool, message: String, body: Value },
    /// The adapter process went away.
    Closed,
}

/// What the adapter says it supports, from the `initialize` response.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capabilities {
    pub configuration_done: bool,
    pub conditional_breakpoints: bool,
    pub hit_conditional_breakpoints: bool,
    pub log_points: bool,
    pub set_variable: bool,
    pub goto_targets: bool,
    pub exception_info: bool,
    pub evaluate_for_hovers: bool,
    pub exception_filters: Vec<ExceptionFilter>,
}

/// An exception breakpoint filter offered by the adapter ("all", "user-unhandled"…).
#[derive(Debug, Clone, PartialEq)]
pub struct ExceptionFilter {
    pub id: String,
    pub label: String,
    pub description: String,
    pub default: bool,
}

pub fn parse_capabilities(body: &Value) -> Capabilities {
    let flag = |key: &str| body.get(key).and_then(Value::as_bool).unwrap_or(false);
    Capabilities {
        configuration_done: flag("supportsConfigurationDoneRequest"),
        conditional_breakpoints: flag("supportsConditionalBreakpoints"),
        hit_conditional_breakpoints: flag("supportsHitConditionalBreakpoints"),
        log_points: flag("supportsLogPoints"),
        set_variable: flag("supportsSetVariable"),
        goto_targets: flag("supportsGotoTargetsRequest"),
        exception_info: flag("supportsExceptionInfoRequest"),
        evaluate_for_hovers: flag("supportsEvaluateForHovers"),
        exception_filters: body
            .get("exceptionBreakpointFilters")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|f| ExceptionFilter {
                id: text(f, "filter"),
                label: Some(text(f, "label")).filter(|l| !l.is_empty()).unwrap_or_else(|| text(f, "filter")),
                description: text(f, "description"),
                default: f.get("default").and_then(Value::as_bool).unwrap_or(false),
            })
            .filter(|f| !f.id.is_empty())
            .collect(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    pub path: Option<PathBuf>,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub name: String,
    pub reference: i64,
    pub expensive: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub type_name: String,
    /// Non-zero when the value has children that can be fetched with `variables`.
    pub reference: i64,
    /// The expression that reads it (`evaluateName`), when the adapter gives one.
    pub evaluate_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    pub id: i64,
    pub name: String,
}

/// What `exceptionInfo` says about the exception the program stopped on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExceptionInfo {
    pub id: String,
    pub description: String,
    pub type_name: String,
    pub message: String,
    pub stack_trace: String,
}

impl ExceptionInfo {
    /// "System.InvalidOperationException: Sequence contains no elements".
    pub fn summary(&self) -> String {
        let kind = [&self.type_name, &self.id].into_iter().find(|t| !t.is_empty()).cloned().unwrap_or_else(|| "Exception".into());
        let message = [&self.message, &self.description].into_iter().find(|m| !m.is_empty() && **m != kind).cloned().unwrap_or_default();
        if message.is_empty() { kind } else { format!("{kind}: {message}") }
    }
}

/// A place `goto` can jump to (set next statement).
#[derive(Debug, Clone, PartialEq)]
pub struct GotoTarget {
    pub id: i64,
    pub label: String,
    pub line: usize,
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn number(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub fn parse_frames(body: &Value) -> Vec<Frame> {
    body.get("stackFrames")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|frame| Frame {
            id: number(frame, "id"),
            name: text(frame, "name"),
            path: frame.get("source").and_then(|s| s.get("path")).and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from),
            line: number(frame, "line").max(0) as usize,
            column: number(frame, "column").max(0) as usize,
        })
        .collect()
}

pub fn parse_scopes(body: &Value) -> Vec<Scope> {
    body.get("scopes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|scope| Scope { name: text(scope, "name"), reference: number(scope, "variablesReference"), expensive: scope.get("expensive").and_then(Value::as_bool).unwrap_or(false) })
        .collect()
}

pub fn parse_variables(body: &Value) -> Vec<Variable> {
    body.get("variables")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|variable| Variable { name: text(variable, "name"), value: text(variable, "value"), type_name: text(variable, "type"), reference: number(variable, "variablesReference"), evaluate_name: text(variable, "evaluateName") })
        .collect()
}

pub fn parse_threads(body: &Value) -> Vec<Thread> {
    body.get("threads").and_then(Value::as_array).into_iter().flatten().map(|t| Thread { id: number(t, "id"), name: text(t, "name") }).collect()
}

/// The answer of `evaluate` (`result`) or `setVariable` (`value`), as a variable named `name`.
pub fn parse_value(body: &Value, name: &str) -> Variable {
    let value = if body.get("result").is_some() { text(body, "result") } else { text(body, "value") };
    Variable { name: name.to_string(), value, type_name: text(body, "type"), reference: number(body, "variablesReference"), evaluate_name: name.to_string() }
}

pub fn parse_exception_info(body: &Value) -> ExceptionInfo {
    let details = body.get("details").cloned().unwrap_or(Value::Null);
    ExceptionInfo {
        id: text(body, "exceptionId"),
        description: text(body, "description"),
        type_name: [text(&details, "fullTypeName"), text(&details, "typeName")].into_iter().find(|t| !t.is_empty()).unwrap_or_default(),
        message: text(&details, "message"),
        stack_trace: text(&details, "stackTrace"),
    }
}

pub fn parse_goto_targets(body: &Value) -> Vec<GotoTarget> {
    body.get("targets").and_then(Value::as_array).into_iter().flatten().map(|t| GotoTarget { id: number(t, "id"), label: text(t, "label"), line: number(t, "line").max(0) as usize }).collect()
}

/// Translates one adapter message into an event.
pub fn parse_message(message: &Value) -> Option<DapEvent> {
    let body = message.get("body").cloned().unwrap_or(Value::Null);
    match message.get("type").and_then(Value::as_str)? {
        "response" => Some(DapEvent::Response {
            seq: number(message, "request_seq"),
            command: text(message, "command"),
            success: message.get("success").and_then(Value::as_bool).unwrap_or(false),
            // The readable error is in body.error.format when there is one.
            message: [body.get("error").map(|e| text(e, "format")).unwrap_or_default(), text(message, "message")].into_iter().find(|m| !m.is_empty()).unwrap_or_default(),
            body,
        }),
        "request" => Some(DapEvent::ReverseRequest { seq: number(message, "seq"), command: text(message, "command") }),
        "event" => match message.get("event").and_then(Value::as_str)? {
            "initialized" => Some(DapEvent::Initialized),
            "stopped" => Some(DapEvent::Stopped {
                reason: text(&body, "reason"),
                thread_id: number(&body, "threadId"),
                text: [text(&body, "description"), text(&body, "text")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" — "),
                hit_breakpoints: body.get("hitBreakpointIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_i64).collect(),
                all_threads: body.get("allThreadsStopped").and_then(Value::as_bool).unwrap_or(false),
            }),
            "continued" => Some(DapEvent::Continued),
            "output" => Some(DapEvent::Output { category: text(&body, "category"), text: text(&body, "output") }),
            "exited" => Some(DapEvent::Exited(number(&body, "exitCode"))),
            "terminated" => Some(DapEvent::Terminated),
            "breakpoint" => Some(DapEvent::Breakpoint(body.get("breakpoint").cloned().unwrap_or(Value::Null))),
            "thread" => Some(DapEvent::Thread { reason: text(&body, "reason"), thread_id: number(&body, "threadId") }),
            _ => None,
        },
        _ => None,
    }
}

/// "DAP server listening at: 127.0.0.1:38479" (Delve) → the address.
pub fn listening_address(line: &str) -> Option<String> {
    let rest = line.split_once("listening at:")?.1.trim();
    let address = rest.split_whitespace().next()?;
    address.rsplit_once(':').filter(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok()).map(|_| address.to_string())
}

/// How the client talks to the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Stdio,
    /// The adapter prints "… listening at: host:port" and waits for a connection.
    Tcp,
}

/// Where requests go: queued until a TCP adapter is connected.
enum Writer {
    Pending(Vec<Vec<u8>>),
    Ready(Box<dyn Write + Send>),
    Closed,
}

pub struct DapClient {
    writer: Arc<Mutex<Writer>>,
    child: Mutex<Child>,
    next_seq: AtomicI64,
    /// Attached to a process: stopping detaches instead of ending it.
    attached: AtomicBool,
    pub events: Receiver<DapEvent>,
}

/// Reads messages until the stream ends, then reports `Closed`.
fn pump(reader: impl std::io::Read, sender: Sender<DapEvent>, wake: Arc<dyn Fn() + Send + Sync>) {
    let mut reader = BufReader::new(reader);
    while let Some(message) = read_message(&mut reader) {
        if let Some(event) = parse_message(&message) {
            let _ = sender.send(event);
            wake();
        }
    }
    let _ = sender.send(DapEvent::Closed);
    wake();
}

/// Connects to a TCP adapter once it printed its address, then sends what was queued.
fn connect(stdin: std::process::ChildStdin, stdout: std::process::ChildStdout, shared: Arc<Mutex<Writer>>, sender: Sender<DapEvent>, wake: Arc<dyn Fn() + Send + Sync>) {
    let _stdin = stdin; // kept open: some adapters end when stdin closes
    let mut lines = BufReader::new(stdout).lines();
    let address = lines.by_ref().map_while(Result::ok).find_map(|line| listening_address(&line));
    // The rest of stdout is the adapter's log: drained so it never blocks.
    std::thread::spawn(move || lines.map_while(Result::ok).for_each(drop));
    let stream = address.and_then(|address| {
        (0..50).find_map(|_| {
            std::net::TcpStream::connect(&address).ok().or_else(|| {
                std::thread::sleep(std::time::Duration::from_millis(100));
                None
            })
        })
    });
    let Some((stream, reader)) = stream.and_then(|s| s.try_clone().ok().map(|r| (s, r))) else {
        *shared.lock().unwrap_or_else(|p| p.into_inner()) = Writer::Closed;
        let _ = sender.send(DapEvent::Output { category: "stderr".into(), text: "The debugger did not open its port.\n".into() });
        let _ = sender.send(DapEvent::Closed);
        wake();
        return;
    };
    let _ = stream.set_nodelay(true);
    {
        let mut writer = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stream: Box<dyn Write + Send> = Box::new(stream);
        if let Writer::Pending(queued) = std::mem::replace(&mut *writer, Writer::Closed) {
            for bytes in queued {
                let _ = stream.write_all(&bytes);
            }
            let _ = stream.flush();
        }
        *writer = Writer::Ready(stream);
    }
    pump(reader, sender, wake);
}

impl DapClient {
    pub fn start(program: &Path, args: &[&str], env: &HashMap<String, String>, cwd: &Path, wake: impl Fn() + Send + Sync + 'static) -> Res<Self> {
        Self::start_with(program, args, env, cwd, Transport::Stdio, wake)
    }

    pub fn start_with(program: &Path, args: &[&str], env: &HashMap<String, String>, cwd: &Path, transport: Transport, wake: impl Fn() + Send + Sync + 'static) -> Res<Self> {
        let mut command = Command::new(program);
        command.args(args).envs(env).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hide_console(&mut command);
        let mut child = command.spawn().map_err(|e| format!("Could not start the debugger {}: {e}", program.display()))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stderr = child.stderr.take().ok_or("no stderr")?;
        let (sender, events) = unbounded();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        // What the adapter prints on stderr shows in the console (a missing module, a crash).
        let (err_sender, err_wake) = (sender.clone(), wake.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = err_sender.send(DapEvent::Output { category: "stderr".into(), text: format!("{line}\n") });
                err_wake();
            }
        });
        let writer = match transport {
            Transport::Stdio => {
                std::thread::spawn(move || pump(stdout, sender, wake));
                Arc::new(Mutex::new(Writer::Ready(Box::new(stdin))))
            }
            Transport::Tcp => {
                let writer = Arc::new(Mutex::new(Writer::Pending(Vec::new())));
                let shared = writer.clone();
                std::thread::spawn(move || connect(stdin, stdout, shared, sender, wake));
                writer
            }
        };
        Ok(Self { writer, child: Mutex::new(child), next_seq: AtomicI64::new(1), attached: AtomicBool::new(false), events })
    }

    fn send(&self, message: Value) {
        let body = message.to_string();
        let bytes = format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes();
        let mut writer = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *writer {
            Writer::Pending(queued) => queued.push(bytes),
            Writer::Ready(stream) => {
                let _ = stream.write_all(&bytes);
                let _ = stream.flush();
            }
            Writer::Closed => {}
        }
    }

    pub fn request(&self, command: &str, arguments: Value) -> i64 {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        self.send(json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }));
        seq
    }

    /// Answers a reverse request the client does not implement.
    pub fn decline(&self, request_seq: i64, command: &str) {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        self.send(json!({ "seq": seq, "type": "response", "request_seq": request_seq, "command": command, "success": false, "message": "Not supported by NextIDE" }));
    }

    pub fn initialize(&self, adapter_id: &str) -> i64 {
        self.request(
            "initialize",
            json!({ "clientID": "nextide", "clientName": "NextIDE", "adapterID": adapter_id, "pathFormat": "path", "linesStartAt1": true, "columnsStartAt1": true, "supportsVariableType": true, "supportsRunInTerminalRequest": false, "locale": "en-US" }),
        )
    }

    /// `launch` with the adapter's own arguments (see `debugadapter`).
    pub fn launch(&self, arguments: Value) -> i64 {
        self.request("launch", arguments)
    }

    pub fn attach(&self, arguments: Value) -> i64 {
        self.attached.store(true, Ordering::Relaxed);
        self.request("attach", arguments)
    }

    /// Replaces the breakpoints of one source file (`SourceBreakpoint` objects).
    pub fn set_breakpoints(&self, path: &Path, breakpoints: Vec<Value>) -> i64 {
        self.request(
            "setBreakpoints",
            json!({
                "source": { "name": path.file_name().and_then(|n| n.to_str()).unwrap_or(""), "path": path.to_string_lossy() },
                "lines": breakpoints.iter().filter_map(|b| b.get("line").cloned()).collect::<Vec<_>>(),
                "breakpoints": breakpoints,
                "sourceModified": false,
            }),
        )
    }

    pub fn set_exception_breakpoints(&self, filters: &[String]) -> i64 {
        self.request("setExceptionBreakpoints", json!({ "filters": filters }))
    }

    pub fn configuration_done(&self) -> i64 {
        self.request("configurationDone", json!({}))
    }
    pub fn threads(&self) -> i64 {
        self.request("threads", json!({}))
    }
    pub fn stack_trace(&self, thread_id: i64) -> i64 {
        self.request("stackTrace", json!({ "threadId": thread_id, "startFrame": 0, "levels": 64 }))
    }
    pub fn scopes(&self, frame_id: i64) -> i64 {
        self.request("scopes", json!({ "frameId": frame_id }))
    }
    pub fn variables(&self, reference: i64) -> i64 {
        self.request("variables", json!({ "variablesReference": reference }))
    }
    /// `context`: "watch", "repl", "hover"…; `frame_id` 0: the adapter's default frame.
    pub fn evaluate(&self, expression: &str, frame_id: i64, context: &str) -> i64 {
        let mut arguments = json!({ "expression": expression, "context": context });
        if frame_id != 0 {
            arguments["frameId"] = json!(frame_id);
        }
        self.request("evaluate", arguments)
    }
    pub fn set_variable(&self, container: i64, name: &str, value: &str) -> i64 {
        self.request("setVariable", json!({ "variablesReference": container, "name": name, "value": value }))
    }
    pub fn exception_info(&self, thread_id: i64) -> i64 {
        self.request("exceptionInfo", json!({ "threadId": thread_id }))
    }
    pub fn goto_targets(&self, path: &Path, line: usize) -> i64 {
        self.request("gotoTargets", json!({ "source": { "path": path.to_string_lossy() }, "line": line }))
    }
    pub fn goto(&self, thread_id: i64, target_id: i64) -> i64 {
        self.request("goto", json!({ "threadId": thread_id, "targetId": target_id }))
    }
    pub fn resume(&self, thread_id: i64) -> i64 {
        self.request("continue", json!({ "threadId": thread_id }))
    }
    pub fn step_over(&self, thread_id: i64) -> i64 {
        self.request("next", json!({ "threadId": thread_id }))
    }
    pub fn step_in(&self, thread_id: i64) -> i64 {
        self.request("stepIn", json!({ "threadId": thread_id }))
    }
    pub fn step_out(&self, thread_id: i64) -> i64 {
        self.request("stepOut", json!({ "threadId": thread_id }))
    }
    pub fn pause(&self, thread_id: i64) -> i64 {
        self.request("pause", json!({ "threadId": thread_id }))
    }

    pub fn is_attached(&self) -> bool {
        self.attached.load(Ordering::Relaxed)
    }

    /// Ends the debuggee (or detaches from it) and the adapter.
    pub fn terminate(&self) {
        let attached = self.is_attached();
        self.request("disconnect", json!({ "restart": false, "terminateDebuggee": !attached }));
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        for _ in 0..20 {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        // Killing the tree of an attached adapter could take the process it attached to.
        if !attached {
            kill_tree(child.id());
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for DapClient {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_messages_become_events() {
        let stopped = json!({ "seq": 9, "type": "event", "event": "stopped", "body": { "reason": "breakpoint", "threadId": 4242, "allThreadsStopped": true } });
        assert_eq!(parse_message(&stopped), Some(DapEvent::Stopped { reason: "breakpoint".into(), thread_id: 4242, text: String::new(), hit_breakpoints: vec![], all_threads: true }));
        let exception = json!({ "type": "event", "event": "stopped", "body": { "reason": "exception", "threadId": 1, "description": "Exception thrown", "text": "System.InvalidOperationException" } });
        assert!(matches!(parse_message(&exception), Some(DapEvent::Stopped { text, .. }) if text == "Exception thrown — System.InvalidOperationException"));
        assert_eq!(parse_message(&json!({ "type": "event", "event": "initialized" })), Some(DapEvent::Initialized));
        assert_eq!(parse_message(&json!({ "type": "event", "event": "exited", "body": { "exitCode": 3 } })), Some(DapEvent::Exited(3)));
        assert_eq!(parse_message(&json!({ "type": "event", "event": "output", "body": { "category": "stdout", "output": "Hello\n" } })), Some(DapEvent::Output { category: "stdout".into(), text: "Hello\n".into() }));
        assert_eq!(parse_message(&json!({ "type": "event", "event": "module" })), None);
        let failed = json!({ "type": "response", "request_seq": 3, "command": "launch", "success": false, "message": "file not found" });
        assert!(matches!(parse_message(&failed), Some(DapEvent::Response { seq: 3, success: false, message, .. }) if message == "file not found"));
    }

    #[test]
    fn capabilities_and_other_answers_are_parsed() {
        // What netcoredbg answers to `initialize` (abridged).
        let caps = parse_capabilities(&json!({
            "supportsConfigurationDoneRequest": true, "supportsConditionalBreakpoints": true, "supportsSetVariable": true,
            "supportsExceptionInfoRequest": true, "supportsHitConditionalBreakpoints": true,
            "exceptionBreakpointFilters": [{ "filter": "all", "label": "all" }, { "filter": "user-unhandled", "label": "user-unhandled", "default": true }, { "label": "no id" }]
        }));
        assert!(caps.conditional_breakpoints && caps.hit_conditional_breakpoints && caps.set_variable && caps.exception_info);
        assert!(!caps.log_points && !caps.goto_targets);
        assert_eq!(caps.exception_filters.iter().map(|f| (f.id.as_str(), f.default)).collect::<Vec<_>>(), [("all", false), ("user-unhandled", true)]);

        let stopped = json!({ "type": "event", "event": "stopped", "body": { "reason": "breakpoint", "threadId": 2, "hitBreakpointIds": [4, 5] } });
        assert!(matches!(parse_message(&stopped), Some(DapEvent::Stopped { hit_breakpoints, all_threads: false, .. }) if hit_breakpoints == [4, 5]));
        let event = json!({ "type": "event", "event": "breakpoint", "body": { "reason": "changed", "breakpoint": { "id": 4, "verified": true, "line": 9 } } });
        assert!(matches!(parse_message(&event), Some(DapEvent::Breakpoint(b)) if b["line"] == 9));
        assert_eq!(parse_message(&json!({ "type": "event", "event": "thread", "body": { "reason": "started", "threadId": 7 } })), Some(DapEvent::Thread { reason: "started".into(), thread_id: 7 }));
        assert_eq!(parse_message(&json!({ "type": "request", "seq": 12, "command": "runInTerminal" })), Some(DapEvent::ReverseRequest { seq: 12, command: "runInTerminal".into() }));
        // debugpy puts the readable error in body.error.format.
        let failed = json!({ "type": "response", "request_seq": 8, "command": "evaluate", "success": false, "message": "evaluate failed", "body": { "error": { "format": "NameError: name 'x' is not defined" } } });
        assert!(matches!(parse_message(&failed), Some(DapEvent::Response { message, .. }) if message == "NameError: name 'x' is not defined"));

        let threads = parse_threads(&json!({ "threads": [{ "id": 1, "name": "Main Thread" }, { "id": 9, "name": ".NET ThreadPool Worker" }] }));
        assert_eq!(threads, [Thread { id: 1, name: "Main Thread".into() }, Thread { id: 9, name: ".NET ThreadPool Worker".into() }]);
        let value = parse_value(&json!({ "result": "{Item}", "type": "Item", "variablesReference": 31 }), "stock.items[0]");
        assert_eq!((value.value.as_str(), value.type_name.as_str(), value.reference), ("{Item}", "Item", 31));
        assert_eq!(parse_value(&json!({ "value": "42", "type": "int" }), "total").value, "42");

        let exception = parse_exception_info(&json!({ "exceptionId": "System.InvalidOperationException", "description": "Sequence contains no elements", "breakMode": "always",
            "details": { "message": "Sequence contains no elements", "typeName": "InvalidOperationException", "fullTypeName": "System.InvalidOperationException", "stackTrace": "   at Program.Main()" } }));
        assert_eq!(exception.summary(), "System.InvalidOperationException: Sequence contains no elements");
        assert_eq!(parse_exception_info(&json!({ "exceptionId": "AttributeError", "description": "'Inventory' object has no attribute 'x'" })).summary(), "AttributeError: 'Inventory' object has no attribute 'x'");

        assert_eq!(parse_goto_targets(&json!({ "targets": [{ "id": 3, "label": "Line 12", "line": 12 }] })), [GotoTarget { id: 3, label: "Line 12".into(), line: 12 }]);
        assert_eq!(listening_address("DAP server listening at: 127.0.0.1:38479").as_deref(), Some("127.0.0.1:38479"));
        assert_eq!(listening_address("DAP server listening at: [::1]:4000").as_deref(), Some("[::1]:4000"));
        assert_eq!(listening_address("Type 'dlv help' for list of commands."), None);
    }

    #[test]
    fn stack_scopes_and_variables_are_parsed() {
        let frames = parse_frames(&json!({ "stackFrames": [
            { "id": 1000, "name": "Calculator.Add(int left, int right)", "source": { "name": "Program.cs", "path": "/src/App/Program.cs" }, "line": 18, "column": 51 },
            { "id": 1001, "name": "[External Code]", "line": 0, "column": 0 },
        ], "totalFrames": 2 }));
        assert_eq!(frames.len(), 2);
        assert_eq!((frames[0].id, frames[0].path.as_deref(), frames[0].line), (1000, Some(Path::new("/src/App/Program.cs")), 18));
        assert!(frames[1].path.is_none());

        let scopes = parse_scopes(&json!({ "scopes": [{ "name": "Locals", "variablesReference": 7, "expensive": false }] }));
        assert_eq!(scopes, [Scope { name: "Locals".into(), reference: 7, expensive: false }]);

        let variables = parse_variables(&json!({ "variables": [
            { "name": "left", "value": "1", "type": "int", "variablesReference": 0 },
            { "name": "greeter", "value": "{Demo.Lib.Greeter}", "type": "Demo.Lib.Greeter", "variablesReference": 12 },
        ]}));
        assert_eq!((variables[0].name.as_str(), variables[0].value.as_str(), variables[0].reference), ("left", "1", 0));
        assert_eq!(variables[1].reference, 12);
    }

    /// Drives the client against a scripted adapter (a tiny Python DAP server) to check the
    /// framing and a whole breakpoint → inspect → continue → exit round trip.
    #[test]
    fn full_session_against_a_scripted_adapter() {
        let Ok(python) = std::process::Command::new("python3").arg("--version").output() else { return };
        if !python.status.success() {
            return;
        }
        let dir = crate::core::db::tests::TempDir::new();
        let script = dir.file("fake_dap.py", FAKE_ADAPTER);
        let client = DapClient::start(Path::new("python3"), &[&script.to_string_lossy()], &HashMap::new(), &dir.0, || {}).unwrap();
        let next = |client: &DapClient| client.events.recv_timeout(std::time::Duration::from_secs(10)).expect("adapter answered");
        let response = |client: &DapClient, seq: i64| loop {
            if let DapEvent::Response { seq: got, success, body, .. } = next(client) {
                if got == seq {
                    assert!(success);
                    return body;
                }
            }
        };

        response(&client, client.initialize("coreclr"));
        client.launch(json!({ "program": "/app/Demo.dll", "args": ["--demo"], "cwd": "/app" }));
        loop {
            if next(&client) == DapEvent::Initialized {
                break;
            }
        }
        let breakpoints = response(&client, client.set_breakpoints(Path::new("/src/Program.cs"), vec![json!({ "line": 7 }), json!({ "line": 12, "condition": "total > 2" })]));
        assert_eq!(breakpoints["breakpoints"].as_array().unwrap().len(), 2);
        client.configuration_done();

        let thread = loop {
            match next(&client) {
                DapEvent::Stopped { reason, thread_id, .. } => {
                    assert_eq!(reason, "breakpoint");
                    break thread_id;
                }
                DapEvent::Output { text, .. } => assert_eq!(text, "Hello from the debuggee\n"),
                _ => {}
            }
        };
        let frames = parse_frames(&response(&client, client.stack_trace(thread)));
        assert_eq!((frames[0].name.as_str(), frames[0].line), ("Program.Main()", 7));
        let scopes = parse_scopes(&response(&client, client.scopes(frames[0].id)));
        let variables = parse_variables(&response(&client, client.variables(scopes[0].reference)));
        assert_eq!(variables.iter().map(|v| format!("{}={}", v.name, v.value)).collect::<Vec<_>>(), ["total=3", "greeter={Greeter}"]);
        let children = parse_variables(&response(&client, client.variables(variables[1].reference)));
        assert_eq!(children[0].value, "\"World\"");

        client.step_over(thread);
        loop {
            if let DapEvent::Stopped { reason, .. } = next(&client) {
                assert_eq!(reason, "step");
                break;
            }
        }
        client.resume(thread);
        let mut exited = None;
        loop {
            match next(&client) {
                DapEvent::Exited(code) => exited = Some(code),
                DapEvent::Terminated | DapEvent::Closed => break,
                _ => {}
            }
        }
        assert_eq!(exited, Some(0));
    }

    const FAKE_ADAPTER: &str = r#"
import sys, json
def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def read():
    length = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line: return None
        line = line.strip()
        if not line: break
        if line.lower().startswith(b"content-length:"): length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length))
def reply(req, body=None):
    send({"type": "response", "request_seq": req["seq"], "command": req["command"], "success": True, "body": body or {}})
def event(name, body=None):
    send({"type": "event", "event": name, "body": body or {}})
while True:
    req = read()
    if req is None: break
    c = req["command"]
    if c == "initialize": reply(req, {"supportsConfigurationDoneRequest": True})
    elif c == "launch": reply(req); event("initialized")
    elif c == "setBreakpoints": reply(req, {"breakpoints": [{"verified": True, "line": b["line"]} for b in req["arguments"]["breakpoints"]]})
    elif c == "configurationDone":
        reply(req); event("output", {"category": "stdout", "output": "Hello from the debuggee\n"})
        event("stopped", {"reason": "breakpoint", "threadId": 7})
    elif c == "stackTrace": reply(req, {"stackFrames": [{"id": 1, "name": "Program.Main()", "source": {"path": "/src/Program.cs"}, "line": 7, "column": 1}]})
    elif c == "scopes": reply(req, {"scopes": [{"name": "Locals", "variablesReference": 100, "expensive": False}]})
    elif c == "variables":
        if req["arguments"]["variablesReference"] == 100:
            reply(req, {"variables": [{"name": "total", "value": "3", "type": "int", "variablesReference": 0}, {"name": "greeter", "value": "{Greeter}", "type": "Greeter", "variablesReference": 101}]})
        else:
            reply(req, {"variables": [{"name": "Name", "value": "\"World\"", "type": "string", "variablesReference": 0}]})
    elif c == "next": reply(req); event("stopped", {"reason": "step", "threadId": 7})
    elif c == "continue": reply(req); event("exited", {"exitCode": 0}); event("terminated"); break
    elif c == "disconnect": reply(req); break
    else: reply(req)
"#;
}
