//! Debug Adapter Protocol client, used to drive netcoredbg (`--interpreter=vscode`).
//!
//! Like the LSP client it never blocks the UI: requests return their sequence number and
//! everything the adapter says arrives as [`DapEvent`]s on a channel.

use super::lsp::read_message;
use super::process::{hide_console, kill_tree};
use super::Res;
use crossbeam_channel::{Receiver, unbounded};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
pub enum DapEvent {
    /// The adapter is ready to receive breakpoints.
    Initialized,
    Stopped { reason: String, thread_id: i64, text: String },
    Continued,
    Output { category: String, text: String },
    Exited(i64),
    Terminated,
    Response { seq: i64, command: String, success: bool, message: String, body: Value },
    /// The adapter process went away.
    Closed,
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
        .map(|variable| Variable { name: text(variable, "name"), value: text(variable, "value"), type_name: text(variable, "type"), reference: number(variable, "variablesReference") })
        .collect()
}

/// Translates one adapter message into an event.
pub fn parse_message(message: &Value) -> Option<DapEvent> {
    let body = message.get("body").cloned().unwrap_or(Value::Null);
    match message.get("type").and_then(Value::as_str)? {
        "response" => Some(DapEvent::Response {
            seq: number(message, "request_seq"),
            command: text(message, "command"),
            success: message.get("success").and_then(Value::as_bool).unwrap_or(false),
            message: text(message, "message"),
            body,
        }),
        "event" => match message.get("event").and_then(Value::as_str)? {
            "initialized" => Some(DapEvent::Initialized),
            "stopped" => Some(DapEvent::Stopped {
                reason: text(&body, "reason"),
                thread_id: number(&body, "threadId"),
                text: [text(&body, "description"), text(&body, "text")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" — "),
            }),
            "continued" => Some(DapEvent::Continued),
            "output" => Some(DapEvent::Output { category: text(&body, "category"), text: text(&body, "output") }),
            "exited" => Some(DapEvent::Exited(number(&body, "exitCode"))),
            "terminated" => Some(DapEvent::Terminated),
            _ => None,
        },
        _ => None,
    }
}

pub struct DapClient {
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    next_seq: AtomicI64,
    pub events: Receiver<DapEvent>,
}

impl DapClient {
    pub fn start(program: &Path, args: &[&str], env: &HashMap<String, String>, cwd: &Path, wake: impl Fn() + Send + Sync + 'static) -> Res<Self> {
        let mut command = Command::new(program);
        command.args(args).envs(env).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        hide_console(&mut command);
        let mut child = command.spawn().map_err(|e| format!("Could not start the debugger: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (sender, events) = unbounded();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(message) = read_message(&mut reader) {
                if let Some(event) = parse_message(&message) {
                    let _ = sender.send(event);
                    wake();
                }
            }
            let _ = sender.send(DapEvent::Closed);
            wake();
        });
        Ok(Self { stdin: Mutex::new(stdin), child: Mutex::new(child), next_seq: AtomicI64::new(1), events })
    }

    pub fn request(&self, command: &str, arguments: Value) -> i64 {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let body = json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }).to_string();
        let mut stdin = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        let _ = write!(stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = stdin.flush();
        seq
    }

    pub fn initialize(&self) -> i64 {
        self.request(
            "initialize",
            json!({ "clientID": "nextide", "clientName": "NextIDE", "adapterID": "coreclr", "pathFormat": "path", "linesStartAt1": true, "columnsStartAt1": true, "supportsVariableType": true, "supportsRunInTerminalRequest": false }),
        )
    }

    pub fn launch(&self, program: &Path, args: &[String], cwd: &Path, env: &HashMap<String, String>) -> i64 {
        self.request(
            "launch",
            json!({ "name": ".NET Launch", "type": "coreclr", "request": "launch", "program": program.to_string_lossy(), "args": args, "cwd": cwd.to_string_lossy(), "env": env, "stopAtEntry": false, "justMyCode": true, "console": "internalConsole" }),
        )
    }

    /// Replaces the breakpoints of one source file (1-based lines).
    pub fn set_breakpoints(&self, path: &Path, lines: &[usize]) -> i64 {
        self.request(
            "setBreakpoints",
            json!({
                "source": { "name": path.file_name().and_then(|n| n.to_str()).unwrap_or(""), "path": path.to_string_lossy() },
                "breakpoints": lines.iter().map(|line| json!({ "line": line })).collect::<Vec<_>>(),
                "sourceModified": false,
            }),
        )
    }

    pub fn configuration_done(&self) -> i64 {
        self.request("configurationDone", json!({}))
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

    /// Ends the debuggee and the adapter.
    pub fn terminate(&self) {
        self.request("disconnect", json!({ "restart": false, "terminateDebuggee": true }));
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        for _ in 0..20 {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        kill_tree(child.id());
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
        assert_eq!(parse_message(&stopped), Some(DapEvent::Stopped { reason: "breakpoint".into(), thread_id: 4242, text: String::new() }));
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

        response(&client, client.initialize());
        client.launch(Path::new("/app/Demo.dll"), &["--demo".to_string()], Path::new("/app"), &HashMap::new());
        loop {
            if next(&client) == DapEvent::Initialized {
                break;
            }
        }
        let breakpoints = response(&client, client.set_breakpoints(Path::new("/src/Program.cs"), &[7, 12]));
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
