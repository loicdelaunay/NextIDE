//! Child processes with line streaming and tree-kill cancellation.

use super::{Res, err};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: HashMap<String, String>,
}

impl ProcessSpec {
    pub fn display(&self) -> String {
        let program = self.program.file_stem().and_then(|s| s.to_str()).unwrap_or("?").to_string();
        std::iter::once(program)
            .chain(self.args.iter().map(|a| if a.is_empty() || a.contains([' ', '"']) { format!("\"{}\"", a.replace('"', "\\\"")) } else { a.clone() }))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).envs(&self.env);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        hide_console(&mut command);
        command
    }
}

/// Prevents a console window from flashing for every child process on Windows.
pub fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0); // own group, so the whole tree can be signalled
    }
    let _ = command;
}

/// Cooperative cancellation shared between the UI and a running process.
#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<u32>>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(pid) = *self.child.lock().unwrap_or_else(|p| p.into_inner()) {
            kill_tree(pid);
        }
    }

    fn attach(&self, pid: Option<u32>) {
        *self.child.lock().unwrap_or_else(|p| p.into_inner()) = pid;
    }
}

/// Kills a process and everything it spawned (`dotnet run` → the app, MSBuild nodes…).
pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut command = Command::new("taskkill");
        command.args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null());
        hide_console(&mut command);
        let _ = command.status();
    }
    #[cfg(unix)]
    {
        // The child was started in its own process group (see `hide_console`).
        let _ = Command::new("kill").args(["-TERM", &format!("-{pid}")]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

fn pump<R: std::io::Read + Send + 'static>(reader: R, sink: Arc<dyn Fn(&str, bool) + Send + Sync>, is_error: bool) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buffer);
                    sink(line.trim_end_matches(['\r', '\n']), is_error);
                }
            }
        }
    })
}

/// Runs a process to completion, calling `on_line(text, is_stderr)` for every output line.
/// Returns the exit code, or `None` when the run was cancelled.
pub fn run(spec: &ProcessSpec, cancel: &CancelToken, on_line: impl Fn(&str, bool) + Send + Sync + 'static) -> Res<Option<i32>> {
    let mut child: Child = spec
        .command()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start '{}': {e}", spec.program.display()))?;
    cancel.attach(Some(child.id()));
    if cancel.is_cancelled() {
        kill_tree(child.id());
    }

    let sink: Arc<dyn Fn(&str, bool) + Send + Sync> = Arc::new(on_line);
    let out = child.stdout.take().map(|s| pump(s, sink.clone(), false));
    let errs = child.stderr.take().map(|s| pump(s, sink.clone(), true));
    let status = child.wait().map_err(err);
    for handle in [out, errs].into_iter().flatten() {
        let _ = handle.join();
    }
    cancel.attach(None);
    if cancel.is_cancelled() {
        return Ok(None);
    }
    Ok(Some(status?.code().unwrap_or(-1)))
}

pub struct Captured {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Captured {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
}

/// Runs a process and collects its output.
pub fn capture(spec: &ProcessSpec) -> Res<Captured> {
    let output = spec.command().stdin(Stdio::null()).output().map_err(|e| format!("Could not start '{}': {e}", spec.program.display()))?;
    Ok(Captured {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}
