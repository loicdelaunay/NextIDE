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

    /// A process that is not a child (an app Windows started): stopping kills it.
    pub fn watch(&self, pid: Option<u32>) {
        self.attach(pid);
        if let Some(pid) = pid.filter(|_| self.is_cancelled()) {
            kill_tree(pid);
        }
    }
}

/// Waits for a process that is not a child to exit. Returns its exit code (when the system
/// gives it), or `None` when the wait was cancelled.
pub fn wait_pid(pid: u32, cancel: &CancelToken) -> Option<Option<i32>> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: a handle opened here, waited on and closed here.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return Some(None);
            }
            while WaitForSingleObject(handle, 200) == WAIT_TIMEOUT {
                if cancel.is_cancelled() {
                    CloseHandle(handle);
                    return None;
                }
            }
            let mut code = 0u32;
            let known = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            Some(known.then_some(code as i32))
        }
    }
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else { return Some(None) };
        // SAFETY: signal 0 only checks that the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            if cancel.is_cancelled() {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        Some(None)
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
        // The child was started in its own process group (see `hide_console`): the group gets
        // SIGTERM, the process itself SIGKILL. The system calls are made directly: the `kill`
        // program of procps reads `-1234` as options and signals every process (`kill(-1)`).
        let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 1) else { return };
        // SAFETY: plain system calls on a process group id and a process id.
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
            libc::kill(pid, libc::SIGKILL);
        }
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::time::{Duration, Instant};

    #[test]
    fn killing_a_tree_ends_the_process_and_what_it_started() {
        // The shell leads its own group and starts a program that would outlive it; both hold
        // the pipe, which therefore closes only when both are gone.
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30 & echo started; wait"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        hide_console(&mut command);
        let mut child = command.spawn().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "started");

        let started = Instant::now();
        kill_tree(child.id());
        assert!(child.wait().unwrap().signal().is_some());
        let mut rest = String::new();
        output.read_to_string(&mut rest).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10), "the program started by the shell was left running");
    }

    #[test]
    fn process_ids_that_name_everything_are_never_signalled() {
        // 0 would be the caller's own group (and 1, negated, every process): refused, like an
        // id that is no process id at all.
        kill_tree(0);
        kill_tree(u32::MAX);
    }
}
