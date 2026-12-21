//! .NET performance profiling with Microsoft's diagnostic tools, installed on demand into
//! `workspace/tools/dotnet-diagnostics` (`dotnet tool install … --tool-path`):
//! `dotnet-counters` (live metrics, read from the CSV it writes), `dotnet-trace` (CPU sampling,
//! read back from its Speedscope export into hot spots and a call tree), `dotnet-gcdump` (heap
//! by type) and `dotnet-stack` (the stacks of every thread). Snapshots are kept under the IDE
//! home, per solution.

use super::Res;
use super::paths::WorkspacePaths;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagTool {
    Counters,
    Trace,
    GcDump,
    Stack,
}

impl DiagTool {
    pub const ALL: [DiagTool; 4] = [DiagTool::Counters, DiagTool::Trace, DiagTool::GcDump, DiagTool::Stack];

    /// The NuGet package and the command.
    pub fn package(self) -> &'static str {
        match self {
            DiagTool::Counters => "dotnet-counters",
            DiagTool::Trace => "dotnet-trace",
            DiagTool::GcDump => "dotnet-gcdump",
            DiagTool::Stack => "dotnet-stack",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            DiagTool::Counters => "Live metrics of a .NET process: CPU, GC heap, allocations, exceptions, thread pool, requests.",
            DiagTool::Trace => "CPU sampling of a .NET process: hot spots and call tree.",
            DiagTool::GcDump => "Heap snapshot of a .NET process: objects by type, count and size.",
            DiagTool::Stack => "The managed stacks of every thread of a .NET process.",
        }
    }
}

pub fn tools_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("dotnet-diagnostics")
}

/// The installed command of a tool.
pub fn executable(paths: &WorkspacePaths, tool: DiagTool) -> Option<PathBuf> {
    let file = tools_dir(paths).join(if cfg!(windows) { format!("{}.exe", tool.package()) } else { tool.package().to_string() });
    file.is_file().then_some(file)
}

/// `dotnet tool install` (or `update` when it is there) into the workspace (blocking).
pub fn install(env: &super::sdk::DotnetEnv, paths: &WorkspacePaths, tool: DiagTool) -> Res<String> {
    let dir = tools_dir(paths);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let verb = if executable(paths, tool).is_some() { "update" } else { "install" };
    let dir_text = dir.to_string_lossy().to_string();
    let spec = env.dotnet(&["tool", verb, tool.package(), "--tool-path", &dir_text], Some(&dir))?;
    let output = super::process::capture(&spec)?;
    if output.ok() && executable(paths, tool).is_some() {
        Ok(output.stdout.lines().find(|l| l.contains("installed") || l.contains("updated")).unwrap_or("").trim().to_string())
    } else {
        Err(format!("{} could not be installed: {}", tool.package(), output.stdout.lines().chain(output.stderr.lines()).filter(|l| !l.trim().is_empty()).next_back().unwrap_or("dotnet tool failed")))
    }
}

/// The diagnostic tools are .NET programs: they run on the IDE's .NET installation.
fn tool_process(env: &super::sdk::DotnetEnv, exe: &Path, args: Vec<String>, cwd: &Path) -> super::process::ProcessSpec {
    let mut spec = super::process::ProcessSpec { program: exe.to_path_buf(), args, cwd: Some(cwd.to_path_buf()), env: HashMap::new() };
    if let Some(installation) = env.active() {
        spec.env.insert("DOTNET_ROOT".into(), installation.root.to_string_lossy().to_string());
    }
    spec
}

// -------------------------------------------------------------------------------- counters

/// The metrics drawn as charts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metric {
    Cpu,
    Heap,
    Allocations,
    WorkingSet,
    Exceptions,
    Threads,
    Queue,
    Requests,
}

impl Metric {
    pub const ALL: [Metric; 8] = [Metric::Cpu, Metric::Heap, Metric::Allocations, Metric::WorkingSet, Metric::Requests, Metric::Exceptions, Metric::Threads, Metric::Queue];

    pub fn title(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Heap => "GC heap",
            Metric::Allocations => "Allocation rate",
            Metric::WorkingSet => "Working set",
            Metric::Exceptions => "Exceptions",
            Metric::Threads => "Thread pool threads",
            Metric::Queue => "Thread pool queue",
            Metric::Requests => "Requests",
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            Metric::Cpu => "%",
            Metric::Heap | Metric::WorkingSet => "MB",
            Metric::Allocations => "MB/s",
            Metric::Exceptions | Metric::Requests => "/s",
            Metric::Threads | Metric::Queue => "",
        }
    }
}

/// One refresh of the counters.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    /// "12/06/2026 14:50:44", as dotnet-counters writes it.
    pub timestamp: String,
    pub values: HashMap<Metric, f64>,
}

/// Reads dotnet-counters' CSV line by line (both the .NET 9+ metric names and the older
/// EventCounters names) into samples.
#[derive(Debug, Default)]
pub struct CounterParser {
    current: Option<String>,
    rows: Vec<(String, f64)>,
}

const MIB: f64 = 1024.0 * 1024.0;

fn sample_of(timestamp: String, rows: &[(String, f64)]) -> Sample {
    let mut values: HashMap<Metric, f64> = HashMap::new();
    let (mut cpu_time, mut cpus, mut heap_bytes) = (None::<f64>, None::<f64>, None::<f64>);
    let mut add = |metric: Metric, value: f64| *values.entry(metric).or_insert(0.0) += value;
    for (name, value) in rows {
        let name = name.to_ascii_lowercase();
        let value = *value;
        if name.starts_with("cpu usage (%)") {
            add(Metric::Cpu, value);
        } else if name.starts_with("dotnet.process.cpu.time") {
            *cpu_time.get_or_insert(0.0) += value;
        } else if name.starts_with("dotnet.process.cpu.count") {
            cpus = Some(value);
        } else if name.starts_with("gc heap size (mb)") {
            add(Metric::Heap, value);
        } else if name.starts_with("dotnet.gc.last_collection.heap.size") {
            *heap_bytes.get_or_insert(0.0) += value;
        } else if name.starts_with("allocation rate") || name.starts_with("dotnet.gc.heap.total_allocated") {
            add(Metric::Allocations, value / MIB);
        } else if name.starts_with("working set (mb)") {
            add(Metric::WorkingSet, value);
        } else if name.starts_with("dotnet.process.memory.working_set") {
            add(Metric::WorkingSet, value / MIB);
        } else if name.starts_with("exception count") || name.starts_with("dotnet.exceptions") {
            add(Metric::Exceptions, value);
        } else if name.starts_with("threadpool thread count") || name.starts_with("dotnet.thread_pool.thread.count") {
            add(Metric::Threads, value);
        } else if name.starts_with("threadpool queue length") || name.starts_with("dotnet.thread_pool.queue.length") {
            add(Metric::Queue, value);
        } else if name.starts_with("request rate") {
            add(Metric::Requests, value);
        }
    }
    if let Some(seconds) = cpu_time {
        values.insert(Metric::Cpu, seconds / cpus.unwrap_or(1.0).max(1.0) * 100.0);
    }
    if let Some(bytes) = heap_bytes {
        values.entry(Metric::Heap).or_insert(bytes / MIB);
    }
    Sample { timestamp, values }
}

impl CounterParser {
    /// A line of the CSV; returns the sample a new timestamp completes.
    pub fn line(&mut self, line: &str) -> Option<Sample> {
        let line = line.trim_end_matches(['\r', '\n']);
        let (timestamp, rest) = line.split_once(',')?;
        if timestamp == "Timestamp" {
            return None;
        }
        let (_provider, rest) = rest.split_once(',')?;
        let (rest, value) = rest.rsplit_once(',')?;
        let (name, _kind) = rest.rsplit_once(',')?;
        let value: f64 = value.trim().parse().ok()?;
        let mut done = None;
        if self.current.as_deref() != Some(timestamp) {
            if let Some(previous) = self.current.take() {
                done = Some(sample_of(previous, &self.rows));
            }
            self.rows.clear();
            self.current = Some(timestamp.to_string());
        }
        self.rows.push((name.to_string(), value));
        done
    }

    /// The last sample, at the end of the file.
    pub fn finish(&mut self) -> Option<Sample> {
        let timestamp = self.current.take()?;
        Some(sample_of(timestamp, &std::mem::take(&mut self.rows)))
    }
}

/// The counters collected: the runtime's and ASP.NET Core's, as EventCounters (absolute values
/// such as "ThreadPool Thread Count", on every runtime from .NET Core 3 on; the newer metrics
/// report up-down counters as rates).
pub fn counters_arguments(pid: u32, output: &Path) -> Vec<String> {
    vec![
        "collect".into(),
        "-p".into(),
        pid.to_string(),
        "--format".into(),
        "csv".into(),
        "--refresh-interval".into(),
        "1".into(),
        "-o".into(),
        output.to_string_lossy().to_string(),
        "--counters".into(),
        "EventCounters\\System.Runtime,EventCounters\\Microsoft.AspNetCore.Hosting".into(),
    ]
}

/// Asks a process to stop as Ctrl+C would (the tools then write what they hold); on Windows,
/// where that cannot be sent to a process without a console, it is ended.
pub fn interrupt(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, libc::SIGINT);
    }
    #[cfg(not(unix))]
    super::process::kill_tree(pid);
}

/// Collects counters until `stop` is set (blocking): the samples go to `on_sample` as
/// dotnet-counters writes them (it writes its file in blocks of about 10 KB).
pub fn monitor_counters(
    env: &super::sdk::DotnetEnv,
    exe: &Path,
    pid: u32,
    output: &Path,
    stop: &std::sync::atomic::AtomicBool,
    on_sample: &dyn Fn(Sample),
    on_error: &dyn Fn(String),
) -> Res<()> {
    use std::io::{Read, Seek, SeekFrom};
    use std::sync::atomic::Ordering;
    let _ = std::fs::remove_file(output);
    let dir = output.parent().unwrap_or(Path::new("."));
    let spec = tool_process(env, exe, counters_arguments(pid, output), dir);
    let mut child = spec.command().stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().map_err(|e| format!("dotnet-counters could not start: {e}"))?;
    let child_pid = child.id();
    let mut parser = CounterParser::default();
    let mut offset = 0u64;
    let mut partial = String::new();
    let read_more = |parser: &mut CounterParser, partial: &mut String, offset: &mut u64| {
        let Ok(mut file) = std::fs::File::open(output) else { return };
        if file.seek(SeekFrom::Start(*offset)).is_err() {
            return;
        }
        let mut text = String::new();
        if let Ok(read) = file.read_to_string(&mut text) {
            *offset += read as u64;
            partial.push_str(&text);
            while let Some(newline) = partial.find('\n') {
                let line: String = partial.drain(..=newline).collect();
                if let Some(sample) = parser.line(&line) {
                    on_sample(sample);
                }
            }
        }
    };
    loop {
        std::thread::sleep(std::time::Duration::from_millis(400));
        read_more(&mut parser, &mut partial, &mut offset);
        if let Ok(Some(status)) = child.try_wait() {
            if !stop.load(Ordering::Relaxed) {
                let mut message = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut message);
                }
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut message);
                }
                let last = message.lines().filter(|l| !l.trim().is_empty()).next_back().unwrap_or("").to_string();
                on_error(format!("dotnet-counters stopped ({status}): {last}"));
            }
            break;
        }
        if stop.load(Ordering::Relaxed) {
            interrupt(child_pid);
            // Let it write what it holds, then make sure it is gone.
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            read_more(&mut parser, &mut partial, &mut offset);
            if let Some(sample) = parser.finish() {
                on_sample(sample);
            }
            break;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------- CPU

/// A method's share of the samples.
#[derive(Debug, Clone, PartialEq)]
pub struct HotSpot {
    pub frame: usize,
    pub self_ms: f64,
    pub total_ms: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallNode {
    /// None for the root.
    pub frame: Option<usize>,
    pub total_ms: f64,
    pub self_ms: f64,
    pub children: Vec<CallNode>,
}

impl CallNode {
    fn child(&mut self, frame: usize) -> &mut CallNode {
        let at = match self.children.iter().position(|c| c.frame == Some(frame)) {
            Some(at) => at,
            None => {
                self.children.push(CallNode { frame: Some(frame), total_ms: 0.0, self_ms: 0.0, children: Vec::new() });
                self.children.len() - 1
            }
        };
        &mut self.children[at]
    }

    fn sort(&mut self) {
        self.children.sort_by(|a, b| b.total_ms.total_cmp(&a.total_ms));
        for child in &mut self.children {
            child.sort();
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CpuProfile {
    /// Method names ("Api!Work.IsPrime(int32)").
    pub frames: Vec<String>,
    /// Time measured (all threads), in ms.
    pub total_ms: f64,
    /// Sorted by self time.
    pub hot: Vec<HotSpot>,
    pub tree: CallNode,
    pub threads: usize,
}

/// Frames TraceEvent adds around the real stacks.
fn synthetic(name: &str) -> bool {
    name.starts_with("Process32 ") || name.starts_with("Process64 ") || name.starts_with("Thread (") || matches!(name, "(Non-Activities)" | "Threads" | "CPU_TIME" | "UNMANAGED_CODE_TIME" | "BLOCKED_TIME" | "Activities")
}

/// A Speedscope file from `dotnet-trace --format Speedscope` (evented profiles, one per
/// thread). With `cpu_only`, time spent waiting (stacks ending in `UNMANAGED_CODE_TIME`, as the
/// sampled-thread-time profile marks them) is left out.
pub fn parse_speedscope(json: &str, cpu_only: bool) -> Res<CpuProfile> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("The trace could not be read: {e}"))?;
    let frames: Vec<String> = value.pointer("/shared/frames").and_then(|f| f.as_array()).ok_or("The trace has no frames.")?.iter().map(|f| f.get("name").and_then(|n| n.as_str()).unwrap_or("?").to_string()).collect();
    let synthetic_frames: Vec<bool> = frames.iter().map(|n| synthetic(n)).collect();
    let waiting: Vec<bool> = frames.iter().map(|n| n == "UNMANAGED_CODE_TIME" || n == "BLOCKED_TIME").collect();
    let mut self_ms = vec![0.0f64; frames.len()];
    let mut total_ms = vec![0.0f64; frames.len()];
    let mut tree = CallNode { frame: None, total_ms: 0.0, self_ms: 0.0, children: Vec::new() };
    let mut measured = 0.0;
    let mut threads = 0;
    for profile in value.get("profiles").and_then(|p| p.as_array()).into_iter().flatten() {
        let Some(events) = profile.get("events").and_then(|e| e.as_array()) else { continue };
        threads += 1;
        let mut stack: Vec<usize> = Vec::new();
        let mut last_at: Option<f64> = None;
        for event in events {
            let at = event.get("at").and_then(|a| a.as_f64()).unwrap_or(0.0);
            let frame = event.get("frame").and_then(|f| f.as_u64()).unwrap_or(0) as usize;
            if frame >= frames.len() {
                continue;
            }
            // The time since the last event belongs to the current stack.
            if let (Some(last), Some(&leaf)) = (last_at, stack.last()) {
                let duration = at - last;
                if duration > 0.0 && !(cpu_only && waiting[leaf]) {
                    let real: Vec<usize> = stack.iter().copied().filter(|f| !synthetic_frames[*f]).collect();
                    if let Some(&top) = real.last() {
                        measured += duration;
                        self_ms[top] += duration;
                        let mut seen: Vec<usize> = Vec::new();
                        for f in &real {
                            if !seen.contains(f) {
                                total_ms[*f] += duration;
                                seen.push(*f);
                            }
                        }
                        let mut node = &mut tree;
                        node.total_ms += duration;
                        for f in &real {
                            node = node.child(*f);
                            node.total_ms += duration;
                        }
                        node.self_ms += duration;
                    }
                }
            }
            last_at = Some(at);
            match event.get("type").and_then(|t| t.as_str()) {
                Some("O") => stack.push(frame),
                Some("C") => {
                    if let Some(at) = stack.iter().rposition(|f| *f == frame) {
                        stack.truncate(at);
                    }
                }
                _ => {}
            }
        }
    }
    tree.sort();
    let mut hot: Vec<HotSpot> = (0..frames.len()).filter(|i| total_ms[*i] > 0.0).map(|i| HotSpot { frame: i, self_ms: self_ms[i], total_ms: total_ms[i] }).collect();
    hot.sort_by(|a, b| b.self_ms.total_cmp(&a.self_ms).then_with(|| b.total_ms.total_cmp(&a.total_ms)));
    Ok(CpuProfile { frames, total_ms: measured, hot, tree, threads })
}

/// "Api!Work.IsPrime(int32)" → ("Work.IsPrime(int32)", "Api").
pub fn split_frame(name: &str) -> (&str, &str) {
    match name.split_once('!') {
        Some((module, method)) => (method, module),
        None => (name, ""),
    }
}

/// Records CPU samples for `seconds` (blocking). `stop` set early ends the recording (with its
/// data on Linux and macOS). Returns the Speedscope file.
pub fn record_cpu(env: &super::sdk::DotnetEnv, exe: &Path, pid: u32, seconds: u32, output: &Path, stop: &std::sync::atomic::AtomicBool, log: &dyn Fn(String)) -> Res<PathBuf> {
    use std::io::Read;
    use std::sync::atomic::Ordering;
    let dir = output.parent().unwrap_or(Path::new(".")).to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let speedscope = output.with_extension("speedscope.json");
    let duration = format!("00:00:{:02}:{:02}", seconds / 60, seconds % 60);
    // dotnet-trace 10 calls the profile dotnet-sampled-thread-time; older ones cpu-sampling.
    for profile in ["dotnet-sampled-thread-time", "cpu-sampling"] {
        let args: Vec<String> = ["collect", "-p", &pid.to_string(), "--profile", profile, "--format", "Speedscope", "--duration", &duration, "-o", &output.to_string_lossy()].iter().map(|s| s.to_string()).collect();
        let spec = tool_process(env, exe, args, &dir);
        log(spec.display());
        let mut child = spec.command().stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().map_err(|e| format!("dotnet-trace could not start: {e}"))?;
        let child_pid = child.id();
        let mut interrupted = false;
        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break status;
            }
            if stop.load(Ordering::Relaxed) && !interrupted {
                interrupted = true;
                interrupt(child_pid);
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        };
        let mut text = String::new();
        if let Some(mut out) = child.stdout.take() {
            let _ = out.read_to_string(&mut text);
        }
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_string(&mut text);
        }
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            log(line.trim().to_string());
        }
        let unknown_profile = text.contains("does not apply") || text.contains("Invalid profile") || text.contains("is not a valid profile");
        if unknown_profile && profile != "cpu-sampling" {
            continue;
        }
        if speedscope.is_file() {
            // The raw trace is large and no longer needed.
            let _ = std::fs::remove_file(output);
            return Ok(speedscope);
        }
        if interrupted && cfg!(windows) {
            return Err("The recording was stopped: on Windows a recording only keeps its data when it runs for its whole duration.".into());
        }
        let last = text.lines().filter(|l| !l.trim().is_empty()).next_back().unwrap_or("no output").trim().to_string();
        return Err(format!("dotnet-trace failed ({status}): {last}"));
    }
    Err("dotnet-trace knows no CPU sampling profile.".into())
}

// ---------------------------------------------------------------------------------- memory

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapType {
    pub name: String,
    pub assembly: String,
    pub count: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeapReport {
    pub total_bytes: u64,
    pub total_objects: u64,
    /// Largest first.
    pub types: Vec<HeapType>,
}

fn number(text: &str) -> Option<u64> {
    text.replace([',', '.', '\u{a0}', ' '], "").parse().ok()
}

/// `dotnet-gcdump report`: "  Object Bytes  Count  Type" rows; the size classes it splits a
/// type into ("(Bytes > 10K)") are added up.
pub fn parse_gcdump_report(text: &str) -> HeapReport {
    let mut report = HeapReport::default();
    let mut types: Vec<HeapType> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(bytes) = trimmed.strip_suffix("GC Heap bytes") {
            report.total_bytes = number(bytes.trim()).unwrap_or(0);
            continue;
        }
        if let Some(objects) = trimmed.strip_suffix("GC Heap objects") {
            report.total_objects = number(objects.trim()).unwrap_or(0);
            continue;
        }
        let mut parts = trimmed.splitn(3, char::is_whitespace).filter(|p| !p.is_empty());
        let (Some(bytes), rest) = (parts.next().and_then(number), trimmed.split_once(char::is_whitespace).map(|(_, r)| r.trim_start())) else { continue };
        let Some(rest) = rest else { continue };
        let Some((count, rest)) = rest.split_once(char::is_whitespace) else { continue };
        let Some(count) = number(count) else { continue };
        let mut name = rest.trim().to_string();
        let mut assembly = String::new();
        if let Some(open) = name.rfind("  [") {
            assembly = name[open + 3..].trim_end_matches(']').trim_end_matches(".dll").to_string();
            name.truncate(open);
        }
        if let Some(open) = name.find(" (Bytes > ") {
            name.truncate(open);
        }
        let name = name.trim().to_string();
        match types.iter_mut().find(|t| t.name == name && t.assembly == assembly) {
            Some(existing) => {
                existing.bytes += bytes;
                existing.count += count;
            }
            None => types.push(HeapType { name, assembly, count, bytes }),
        }
    }
    types.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    report.types = types;
    report
}

/// Takes a heap snapshot and reads its report (blocking).
pub fn heap_snapshot(env: &super::sdk::DotnetEnv, exe: &Path, pid: u32, output: &Path) -> Res<HeapReport> {
    let dir = output.parent().unwrap_or(Path::new(".")).to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let collect = tool_process(env, exe, vec!["collect".into(), "-p".into(), pid.to_string(), "-o".into(), output.to_string_lossy().to_string()], &dir);
    let result = super::process::capture(&collect)?;
    if !output.is_file() {
        return Err(format!("dotnet-gcdump failed: {}", result.stdout.lines().chain(result.stderr.lines()).filter(|l| !l.trim().is_empty()).next_back().unwrap_or("no output")));
    }
    heap_report(env, exe, output)
}

/// The report of a saved .gcdump (blocking).
pub fn heap_report(env: &super::sdk::DotnetEnv, exe: &Path, file: &Path) -> Res<HeapReport> {
    let dir = file.parent().unwrap_or(Path::new(".")).to_path_buf();
    let spec = tool_process(env, exe, vec!["report".into(), file.to_string_lossy().to_string()], &dir);
    let output = super::process::capture(&spec)?;
    let report = parse_gcdump_report(&output.stdout);
    if report.types.is_empty() {
        return Err(format!("The heap report is empty: {}", output.stderr.lines().last().unwrap_or("")));
    }
    Ok(report)
}

/// `dotnet-stack report -p <pid>` (blocking).
pub fn thread_stacks(env: &super::sdk::DotnetEnv, exe: &Path, pid: u32) -> Res<String> {
    let spec = tool_process(env, exe, vec!["report".into(), "-p".into(), pid.to_string()], Path::new("."));
    let output = super::process::capture(&spec)?;
    if output.ok() { Ok(output.stdout) } else { Err(format!("dotnet-stack failed: {}", output.stderr.lines().chain(output.stdout.lines()).last().unwrap_or(""))) }
}

// ------------------------------------------------------------------------------- snapshots

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Cpu,
    Heap,
    Counters,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub path: PathBuf,
    pub kind: SnapshotKind,
    /// "20261206-145044 Api".
    pub label: String,
}

/// Where a solution's snapshots go.
pub fn snapshots_dir(paths: &WorkspacePaths, solution: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    solution.hash(&mut hasher);
    paths.root.join("profiles").join(format!("{:016x}", hasher.finish()))
}

/// A new file name in the snapshots folder: "20261206-145044-Api.cpu".
pub fn snapshot_stem(dir: &Path, process: &str, kind: &str) -> PathBuf {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let name: String = process.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
    dir.join(format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}-{name}.{kind}", rest / 3600, rest % 3600 / 60, rest % 60))
}

/// The snapshots of a folder, newest first.
pub fn list_snapshots(dir: &Path) -> Vec<Snapshot> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut list: Vec<Snapshot> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_string_lossy().to_string();
            let (stem, kind) = if let Some(stem) = name.strip_suffix(".cpu.speedscope.json") {
                (stem, SnapshotKind::Cpu)
            } else if let Some(stem) = name.strip_suffix(".gcdump") {
                (stem, SnapshotKind::Heap)
            } else if let Some(stem) = name.strip_suffix(".counters.csv") {
                (stem, SnapshotKind::Counters)
            } else {
                return None;
            };
            let label = match stem.splitn(3, '-').collect::<Vec<_>>().as_slice() {
                [date, time, process] if date.len() == 8 && time.len() == 6 => format!("{}-{}-{} {}:{}:{}  {process}", &date[..4], &date[4..6], &date[6..], &time[..2], &time[2..4], &time[4..]),
                _ => stem.to_string(),
            };
            Some(Snapshot { path, kind, label })
        })
        .collect();
    list.sort_by(|a, b| b.path.file_name().cmp(&a.path.file_name()));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_csv() {
        let csv = "Timestamp,Provider,Counter Name,Counter Type,Mean/Increment\n\
12/06/2026 14:50:44,System.Runtime,dotnet.process.cpu.count ({cpu}),Metric,4\n\
12/06/2026 14:50:44,System.Runtime,dotnet.process.cpu.time (s / 1 sec)[cpu.mode=user],Rate,0.6\n\
12/06/2026 14:50:44,System.Runtime,dotnet.process.cpu.time (s / 1 sec)[cpu.mode=system],Rate,0.2\n\
12/06/2026 14:50:44,System.Runtime,dotnet.gc.last_collection.heap.size (By)[gc.heap.generation=gen0],Metric,1048576\n\
12/06/2026 14:50:44,System.Runtime,dotnet.gc.last_collection.heap.size (By)[gc.heap.generation=gen2],Metric,2097152\n\
12/06/2026 14:50:44,System.Runtime,dotnet.gc.heap.total_allocated (By / 1 sec),Rate,5242880\n\
12/06/2026 14:50:44,System.Runtime,dotnet.thread_pool.thread.count ({thread}),Metric,5\n\
12/06/2026 14:50:44,Microsoft.AspNetCore.Hosting,Request Rate (Count / 1 sec),Rate,32\n\
12/06/2026 14:50:45,System.Runtime,CPU Usage (%),Metric,12.5\n\
12/06/2026 14:50:45,System.Runtime,GC Heap Size (MB),Metric,40\n\
12/06/2026 14:50:45,System.Runtime,Exception Count (Count / 1 sec),Rate,3\n";
        let mut parser = CounterParser::default();
        let mut samples: Vec<Sample> = csv.lines().filter_map(|l| parser.line(l)).collect();
        samples.extend(parser.finish());
        assert_eq!(samples.len(), 2);
        let first = &samples[0].values;
        assert_eq!(samples[0].timestamp, "12/06/2026 14:50:44");
        assert!((first[&Metric::Cpu] - 20.0).abs() < 1e-9, "{first:?}");
        assert_eq!((first[&Metric::Heap], first[&Metric::Allocations], first[&Metric::Threads], first[&Metric::Requests]), (3.0, 5.0, 5.0, 32.0));
        let second = &samples[1].values;
        assert_eq!((second[&Metric::Cpu], second[&Metric::Heap], second[&Metric::Exceptions]), (12.5, 40.0, 3.0));
        assert!(!second.contains_key(&Metric::Requests));
        let args = counters_arguments(42, Path::new("/t/c.csv"));
        assert!(args.windows(2).any(|w| w == ["-p", "42"]) && args.contains(&"csv".to_string()));
    }

    #[test]
    fn speedscope_profiles() {
        // Thread 1: Main → Work → IsPrime on CPU 30 ms; Main waiting 50 ms.
        let json = r#"{
          "shared": { "frames": [
            { "name": "Process64 Api (1)" }, { "name": "Thread (1)" }, { "name": "Api!Program.Main()" },
            { "name": "Api!Work.Primes(int32)" }, { "name": "Api!Work.IsPrime(int32)" }, { "name": "CPU_TIME" }, { "name": "UNMANAGED_CODE_TIME" }
          ] },
          "profiles": [
            { "type": "evented", "name": "Thread (1)", "unit": "milliseconds", "startValue": 0, "endValue": 100, "events": [
              { "type": "O", "frame": 0, "at": 0 }, { "type": "O", "frame": 1, "at": 0 }, { "type": "O", "frame": 2, "at": 0 },
              { "type": "O", "frame": 3, "at": 0 }, { "type": "O", "frame": 5, "at": 0 },
              { "type": "C", "frame": 5, "at": 10 },
              { "type": "O", "frame": 4, "at": 10 }, { "type": "O", "frame": 5, "at": 10 },
              { "type": "C", "frame": 5, "at": 30 }, { "type": "C", "frame": 4, "at": 30 }, { "type": "C", "frame": 3, "at": 30 },
              { "type": "O", "frame": 6, "at": 30 }, { "type": "C", "frame": 6, "at": 80 },
              { "type": "C", "frame": 2, "at": 80 }, { "type": "C", "frame": 1, "at": 80 }, { "type": "C", "frame": 0, "at": 80 }
            ] }
          ]
        }"#;
        let profile = parse_speedscope(json, true).unwrap();
        assert_eq!((profile.threads, profile.total_ms), (1, 30.0));
        let name = |h: &HotSpot| profile.frames[h.frame].clone();
        assert_eq!(profile.hot.iter().map(|h| (name(h), h.self_ms, h.total_ms)).collect::<Vec<_>>(), [("Api!Work.IsPrime(int32)".to_string(), 20.0, 20.0), ("Api!Work.Primes(int32)".to_string(), 10.0, 30.0), ("Api!Program.Main()".to_string(), 0.0, 30.0)]);
        let main = &profile.tree.children[0];
        assert_eq!((main.frame, main.total_ms, main.children[0].total_ms, main.children[0].children[0].self_ms), (Some(2), 30.0, 30.0, 20.0));
        // With the waiting time.
        let all = parse_speedscope(json, false).unwrap();
        assert_eq!(all.total_ms, 80.0);
        assert_eq!(all.hot[0].self_ms, 50.0, "Main waits 50 ms");
        assert_eq!(split_frame("Api!Work.IsPrime(int32)"), ("Work.IsPrime(int32)", "Api"));
        assert!(parse_speedscope("{}", true).is_err());
    }

    #[test]
    fn heap_reports_and_snapshots() {
        let text = "      1,809,010  GC Heap bytes\n         22,837  GC Heap objects\n\n   Object Bytes     Count  Type\n         98,352         1  System.Int32[] (Bytes > 10K)  [System.Private.CoreLib.dll]\n         16,408         4  System.Char[] (Bytes > 10K)  [System.Private.CoreLib.dll]\n          8,216         9  System.Char[] (Bytes > 1K)  [System.Private.CoreLib.dll]\n          7,904         1  Entry<A,B>[] (Bytes > 1K)  [System.Private.CoreLib.dll]\n            480        20  Item  [Api.dll]\n";
        let report = parse_gcdump_report(text);
        assert_eq!((report.total_bytes, report.total_objects), (1_809_010, 22_837));
        assert_eq!(report.types.iter().map(|t| (t.name.as_str(), t.assembly.as_str(), t.count, t.bytes)).collect::<Vec<_>>(), [("System.Int32[]", "System.Private.CoreLib", 1, 98_352), ("System.Char[]", "System.Private.CoreLib", 13, 24_624), ("Entry<A,B>[]", "System.Private.CoreLib", 1, 7_904), ("Item", "Api", 20, 480)]);

        let dir = std::env::temp_dir().join(format!("nextide-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stem = snapshot_stem(&dir, "My Api", "cpu");
        assert!(stem.file_name().unwrap().to_string_lossy().ends_with("-My_Api.cpu"));
        std::fs::write(format!("{}.speedscope.json", stem.display()), "{}").unwrap();
        std::fs::write(dir.join("20261206-145044-Api.gcdump"), "").unwrap();
        std::fs::write(dir.join("other.txt"), "").unwrap();
        let list = list_snapshots(&dir);
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|s| s.kind == SnapshotKind::Heap && s.label == "2026-12-06 14:50:44  Api"));
        assert!(list.iter().any(|s| s.kind == SnapshotKind::Cpu));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
