//! Telling that NextIDE stopped abnormally. Each NextIDE writes a record in `runs/` when it
//! starts and removes it when it quits normally; a small watchdog process started with it
//! waits for it to end: a record left behind (with, on Windows, a crash exit code) means it
//! crashed, and the watchdog shows what happened, with a way back to an earlier version.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// What a running NextIDE leaves in `runs/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub pid: u32,
    pub version: String,
    /// Unix time it started (seconds).
    pub started: u64,
}

const RUNS: &str = "runs";

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The record of the process `pid` in the workspace `root`.
pub fn record_of(root: &Path, pid: u32) -> PathBuf {
    root.join(RUNS).join(format!("{pid}.json"))
}

/// This NextIDE starts: its record is written.
pub fn begin(root: &Path) {
    let run = Run { pid: std::process::id(), version: env!("CARGO_PKG_VERSION").to_string(), started: now() };
    let _ = std::fs::create_dir_all(root.join(RUNS));
    if let Ok(text) = serde_json::to_string(&run) {
        let _ = std::fs::write(record_of(root, run.pid), text);
    }
}

/// This NextIDE quits normally: its record goes.
pub fn end(root: &Path) {
    let _ = std::fs::remove_file(record_of(root, std::process::id()));
}

pub fn read(record: &Path) -> Option<Run> {
    std::fs::read_to_string(record).ok().and_then(|t| serde_json::from_str(&t).ok())
}

/// Records left by NextIDE processes that are gone and that no watchdog reported (it went
/// with them): removed, a minute after they started at least.
pub fn forget_stale(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root.join(RUNS)) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        match read(&path) {
            Some(run) if run.pid == std::process::id() || alive(run.pid) || now().saturating_sub(run.started) < 60 => {}
            _ => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// An exit code that means a crash (Windows): an exception (0xC…), a Rust panic (101) or an
/// abort (3). A process ended from the task manager exits with 1: not a crash.
pub fn is_crash_code(code: u32) -> bool {
    code >= 0xC000_0000 || code == 101 || code == 3
}

/// What a crash exit code means.
pub fn describe_code(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "access violation",
        0xC000_0374 => "heap corruption",
        0xC000_0409 => "fail-fast (security check or abort)",
        0xC000_00FD => "stack overflow",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "integer division by zero",
        0xC000_0135 => "a DLL was not found",
        0xC000_0142 => "a DLL could not initialize",
        0xC000_027B => "application-internal exception",
        101 => "Rust panic",
        3 => "abort",
        _ => "crash",
    }
}

/// The panics `crash.log` holds since `since` (unix time), for the report.
pub fn panics_since(crash_log: &Path, since: u64) -> String {
    let Ok(text) = std::fs::read_to_string(crash_log) else { return String::new() };
    let mut kept = Vec::new();
    for entry in text.split("=== NextIDE ").filter(|e| !e.trim().is_empty()) {
        let when = entry.split("unix time ").nth(1).and_then(|rest| rest.split_whitespace().next()).and_then(|t| t.parse::<u64>().ok());
        if when.is_some_and(|t| t >= since) {
            kept.push(format!("=== NextIDE {}", entry.trim_end()));
        }
    }
    let joined = kept.join("\n\n");
    // The first panic matters; a backtrace repeated on every frame does not.
    match joined.char_indices().nth(12_000) {
        Some((cut, _)) => format!("{}\n…", &joined[..cut]),
        None => joined,
    }
}

/// Whether the process `pid` still runs.
pub fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        // SAFETY: a handle opened, read and closed here.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0u32;
            let running = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
            CloseHandle(handle);
            running
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the process exists.
        i32::try_from(pid).is_ok_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
    }
}

/// Waits for the process `pid` to end. Returns its exit code where the system gives it
/// (Windows); elsewhere `None`.
pub fn wait_for_exit(pid: u32) -> Option<u32> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: a handle opened, waited on and closed here.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            WaitForSingleObject(handle, INFINITE);
            let mut code = 0u32;
            let known = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            known.then_some(code)
        }
    }
    #[cfg(unix)]
    {
        while alive(pid) {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_leaves_a_record_until_it_ends() {
        let root = std::env::temp_dir().join(format!("nextide-runs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        begin(&root);
        let run = read(&record_of(&root, std::process::id())).expect("record");
        assert_eq!(run.version, env!("CARGO_PKG_VERSION"));
        // A NextIDE gone long ago, and one that has just crashed (its watchdog reports it).
        std::fs::write(record_of(&root, 1), serde_json::to_string(&Run { pid: u32::MAX - 1, version: "0.1.0".into(), started: 10 }).unwrap()).unwrap();
        std::fs::write(record_of(&root, 2), serde_json::to_string(&Run { pid: u32::MAX - 2, version: "0.1.0".into(), started: now() }).unwrap()).unwrap();
        forget_stale(&root);
        assert!(!record_of(&root, 1).exists(), "a stale record goes");
        assert!(record_of(&root, 2).exists(), "a fresh one stays for its watchdog");
        assert!(record_of(&root, std::process::id()).exists(), "this one runs");
        end(&root);
        assert!(!record_of(&root, std::process::id()).exists());
        assert!(alive(std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn crash_codes_and_the_panics_of_the_run() {
        assert!(is_crash_code(0xC000_0374) && is_crash_code(101));
        assert!(!is_crash_code(0) && !is_crash_code(1), "a normal end, the task manager");
        assert_eq!(describe_code(0xC000_0005), "access violation");
        let log = std::env::temp_dir().join(format!("nextide-crashlog-{}.log", std::process::id()));
        std::fs::write(&log, "=== NextIDE 0.19.4 — panic at unix time 100 in thread 'main'\nold\n=== NextIDE 0.19.5 — panic at unix time 200 in thread 'main'\nindex out of bounds\n").unwrap();
        let text = panics_since(&log, 150);
        assert!(text.contains("index out of bounds") && !text.contains("old"), "{text}");
        assert!(panics_since(&log, 300).is_empty());
        let _ = std::fs::remove_file(&log);
    }
}
