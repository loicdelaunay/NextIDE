//! Local processes, for "Attach to process…" (.NET processes first), and the process id of a
//! .NET test host waiting for a debugger (`VSTEST_HOST_DEBUG=1`).

use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    /// Command line (Linux, macOS) or executable path (Windows).
    pub command: String,
    /// Runs the .NET runtime (coreclr loaded, or started by `dotnet`).
    pub dotnet: bool,
}

/// A process of the .NET runtime, from its memory map (`libcoreclr.so` loaded) or its command
/// line (`dotnet App.dll`).
pub fn is_dotnet(maps: &str, command: &str) -> bool {
    if maps.contains("libcoreclr.so") || maps.contains("libcoreclr.dylib") {
        return true;
    }
    let mut words = command.split_whitespace();
    let program = words.next().map(|p| Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p)).unwrap_or("");
    program == "dotnet" || program == "dotnet.exe" || (program.starts_with("dotnet") && words.next().is_some_and(|w| w.ends_with(".dll")))
}

/// `/proc/<pid>/cmdline`: arguments separated by NUL bytes.
pub fn parse_cmdline(bytes: &[u8]) -> String {
    bytes.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect::<Vec<_>>().join(" ")
}

/// .NET processes first, then by name, then by pid.
pub fn sort(list: &mut [ProcessInfo]) {
    list.sort_by(|a, b| b.dotnet.cmp(&a.dotnet).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then(a.pid.cmp(&b.pid)));
}

/// Whether a process matches the filter typed (name, command line or pid; every word).
pub fn matches(process: &ProcessInfo, filter: &str) -> bool {
    let haystack = format!("{} {} {}", process.pid, process.name, process.command).to_lowercase();
    filter.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
}

/// "Process Id: 12345, Name: testhost" (or "Name: dotnet"), printed by `dotnet test` when
/// `VSTEST_HOST_DEBUG=1` makes the test host wait for a debugger.
pub fn test_host_pid(line: &str) -> Option<u32> {
    let rest = line.split_once("Process Id:")?.1;
    let (pid, name) = rest.split_once(',')?;
    let name = name.trim().strip_prefix("Name:")?.trim();
    if name.is_empty() {
        return None;
    }
    pid.trim().parse().ok()
}

/// The processes of this machine (blocking: call from a worker thread), sorted.
pub fn list() -> Vec<ProcessInfo> {
    let own = std::process::id();
    let mut list: Vec<ProcessInfo> = platform::list().into_iter().filter(|p| p.pid != own && p.pid != 0).collect();
    sort(&mut list);
    list
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    pub fn list() -> Vec<ProcessInfo> {
        let Ok(entries) = std::fs::read_dir("/proc") else { return vec![] };
        let mut list = Vec::new();
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let dir = entry.path();
            let command = std::fs::read(dir.join("cmdline")).map(|b| parse_cmdline(&b)).unwrap_or_default();
            // Kernel threads have no command line and cannot be debugged.
            if command.is_empty() {
                continue;
            }
            let name = std::fs::read_to_string(dir.join("comm")).map(|n| n.trim().to_string()).unwrap_or_default();
            let maps = std::fs::read_to_string(dir.join("maps")).unwrap_or_default();
            list.push(ProcessInfo { pid, dotnet: is_dotnet(&maps, &command), name, command });
        }
        list
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
    };

    fn wide(text: &[u16]) -> String {
        String::from_utf16_lossy(&text[..text.iter().position(|c| *c == 0).unwrap_or(text.len())])
    }

    /// The executable path of a process and whether it loaded the .NET runtime, from its
    /// modules (fails for processes of other users and protected ones).
    fn modules(pid: u32) -> (String, bool) {
        // SAFETY: a module snapshot read with its documented API, then closed.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid);
            if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
                return (String::new(), false);
            }
            let mut entry: MODULEENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
            let (mut path, mut dotnet) = (String::new(), false);
            let mut more = Module32FirstW(snapshot, &mut entry) != 0;
            while more {
                if path.is_empty() {
                    path = wide(&entry.szExePath);
                }
                let module = wide(&entry.szModule).to_lowercase();
                if module == "coreclr.dll" || module == "clr.dll" {
                    dotnet = true;
                    break;
                }
                more = Module32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            (path, dotnet)
        }
    }

    pub fn list() -> Vec<ProcessInfo> {
        let mut list = Vec::new();
        // SAFETY: a process snapshot read with its documented API, then closed.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
                return list;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let name = wide(&entry.szExeFile);
                list.push(ProcessInfo { pid: entry.th32ProcessID, name, command: String::new(), dotnet: false });
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        for process in &mut list {
            let (path, dotnet) = modules(process.pid);
            process.command = if path.is_empty() { process.name.clone() } else { path };
            process.dotnet = dotnet || process.name.eq_ignore_ascii_case("dotnet.exe");
        }
        list
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::*;

    /// macOS and the BSDs: `ps` (no memory maps to look at: .NET is told by the command line).
    pub fn list() -> Vec<ProcessInfo> {
        let spec = crate::core::process::ProcessSpec { program: "ps".into(), args: vec!["-axo".into(), "pid=,command=".into()], ..Default::default() };
        let Ok(output) = crate::core::process::capture(&spec) else { return vec![] };
        output
            .stdout
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let (pid, command) = line.split_once(' ')?;
                let command = command.trim().to_string();
                let name = command.split_whitespace().next().map(|p| Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p).to_string()).unwrap_or_default();
                Some(ProcessInfo { pid: pid.parse().ok()?, dotnet: is_dotnet("", &command), name, command })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_pids_are_read_from_the_output() {
        assert_eq!(test_host_pid("Process Id: 12345, Name: testhost"), Some(12345));
        assert_eq!(test_host_pid("  Process Id: 77, Name: dotnet"), Some(77));
        assert_eq!(test_host_pid("Host debugging is enabled. Please attach debugger to testhost process to continue."), None);
        assert_eq!(test_host_pid("Process Id: abc, Name: testhost"), None);
        assert_eq!(test_host_pid("Process Id: 5"), None);
    }

    #[test]
    fn dotnet_processes_are_recognized_and_listed_first() {
        assert!(is_dotnet("7f00-7f10 r-xp 0 08:01 1 /usr/share/dotnet/shared/Microsoft.NETCore.App/10.0.0/libcoreclr.so", "/w/bin/App"));
        assert!(is_dotnet("", "/usr/bin/dotnet /w/bin/App.dll --urls http://localhost:5000"));
        assert!(is_dotnet("", "dotnet exec testhost.dll"));
        assert!(!is_dotnet("", "/usr/bin/python3 main.py"));
        assert!(!is_dotnet("", "/opt/dotnet-monitor/bin/tool"));
        assert_eq!(parse_cmdline(b"/usr/bin/dotnet\0App.dll\0--port\x005000\0"), "/usr/bin/dotnet App.dll --port 5000");

        let process = |pid, name: &str, dotnet| ProcessInfo { pid, name: name.into(), command: format!("/bin/{name}"), dotnet };
        let mut list = vec![process(30, "bash", false), process(12, "Api", true), process(4, "Xorg", false), process(9, "Tool", true)];
        sort(&mut list);
        assert_eq!(list.iter().map(|p| p.pid).collect::<Vec<_>>(), [12, 9, 30, 4]);
        assert!(matches(&list[0], "api"));
        assert!(matches(&list[0], "12 bin"));
        assert!(!matches(&list[0], "tool"));

        // This test process itself is left out, but the list is not empty on a real system.
        assert!(super::list().iter().all(|p| p.pid != std::process::id()));
    }
}
