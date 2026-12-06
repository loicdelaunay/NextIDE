//! Integrated terminal sessions: a shell in a pseudo terminal (ConPTY on Windows), its output
//! parsed by a VT100 emulator on a reader thread, and the bytes the keyboard, the mouse and the
//! clipboard send to it. No user interface here (see `ui::terminal`).

use crossbeam_channel::{Sender, unbounded};
use parking_lot::{Mutex, MutexGuard};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Lines kept above the screen when the settings say nothing (about 20 MB at 120 columns).
pub const DEFAULT_SCROLLBACK: usize = 5_000;

// ------------------------------------------------------------------------- shells

/// A shell to start: program and arguments, with the name shown on its tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shell {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
}

impl Shell {
    /// A shell from a program path and an argument line (`--login -i`, quotes allowed).
    pub fn new(program: &str, args: &str) -> Self {
        let program = program.trim().to_string();
        Self { name: shell_name(&program), args: split_command_line(args), program }
    }

    /// The shell of the user: `$SHELL` (or bash, sh) on Unix; PowerShell 7, Windows PowerShell
    /// or cmd on Windows.
    pub fn default_shell() -> Self {
        detect_shells().into_iter().next().unwrap_or_else(|| if cfg!(windows) { Self::new("cmd.exe", "") } else { Self::new("/bin/sh", "") })
    }

    /// The program and its arguments as one line (for a settings field).
    pub fn args_line(&self) -> String {
        self.args.iter().map(|a| if a.is_empty() || a.contains(char::is_whitespace) { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ")
    }
}

/// "bash", "zsh", "PowerShell", "Windows PowerShell", "Command Prompt", "Git Bash"…
pub fn shell_name(program: &str) -> String {
    let lower = program.trim().to_lowercase().replace('\\', "/");
    let file = lower.rsplit('/').next().unwrap_or_default();
    let stem = file.strip_suffix(".exe").unwrap_or(file);
    match stem {
        "pwsh" => "PowerShell".into(),
        "powershell" => "Windows PowerShell".into(),
        "cmd" => "Command Prompt".into(),
        "wsl" => "WSL".into(),
        "bash" if lower.contains("/git/") => "Git Bash".into(),
        "" => "Terminal".into(),
        other => other.to_string(),
    }
}

/// Splits an argument line: spaces separate, double or single quotes group.
pub fn split_command_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started || !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => current.push(c),
        }
    }
    if started || !current.is_empty() {
        out.push(current);
    }
    out
}

/// The shells found on this machine, the default one first.
pub fn detect_shells() -> Vec<Shell> {
    let mut found: Vec<Shell> = Vec::new();
    let mut add = |shell: Shell| {
        if !found.iter().any(|s| s.program.eq_ignore_ascii_case(&shell.program)) {
            found.push(shell);
        }
    };
    #[cfg(windows)]
    {
        let env = |key: &str| std::env::var_os(key).map(PathBuf::from);
        let program_files: Vec<PathBuf> = ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"].iter().filter_map(|k| env(k)).collect();
        let system_root = env("SystemRoot").unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        // PowerShell 7 (on the PATH or in Program Files), then Windows PowerShell, then cmd.
        let pwsh = super::toolchain::which("pwsh.exe", None)
            .or_else(|| program_files.iter().flat_map(|p| [p.join(r"PowerShell\7\pwsh.exe"), p.join(r"PowerShell\7-preview\pwsh.exe")]).find(|p| p.is_file()));
        if let Some(pwsh) = pwsh {
            add(Shell { name: "PowerShell".into(), program: pwsh.to_string_lossy().to_string(), args: vec!["-NoLogo".into()] });
        }
        let windows_powershell = system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if windows_powershell.is_file() {
            add(Shell { name: "Windows PowerShell".into(), program: windows_powershell.to_string_lossy().to_string(), args: vec!["-NoLogo".into()] });
        }
        let cmd = env("ComSpec").filter(|p| p.is_file()).unwrap_or_else(|| system_root.join(r"System32\cmd.exe"));
        add(Shell { name: "Command Prompt".into(), program: cmd.to_string_lossy().to_string(), args: vec![] });
        // Git Bash: next to git.exe (…\Git\cmd\git.exe) or in the usual folders.
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(git) = super::toolchain::which("git.exe", None) {
            if let Some(root) = git.parent().and_then(Path::parent) {
                candidates.push(root.join(r"bin\bash.exe"));
            }
        }
        candidates.extend(program_files.iter().map(|p| p.join(r"Git\bin\bash.exe")));
        if let Some(local) = env("LOCALAPPDATA") {
            candidates.push(local.join(r"Programs\Git\bin\bash.exe"));
        }
        if let Some(bash) = candidates.into_iter().find(|p| p.is_file()) {
            add(Shell { name: "Git Bash".into(), program: bash.to_string_lossy().to_string(), args: vec!["--login".into(), "-i".into()] });
        }
        let wsl = system_root.join(r"System32\wsl.exe");
        if wsl.is_file() {
            add(Shell { name: "WSL".into(), program: wsl.to_string_lossy().to_string(), args: vec![] });
        }
    }
    #[cfg(not(windows))]
    {
        // macOS terminals start login shells; on Linux an interactive shell reads ~/.bashrc.
        let args: Vec<String> = if cfg!(target_os = "macos") { vec!["-l".into()] } else { vec![] };
        let usable = |p: &str| !p.is_empty() && is_executable(Path::new(p));
        if let Some(shell) = std::env::var("SHELL").ok().filter(|s| usable(s)) {
            add(Shell { name: shell_name(&shell), program: shell, args: args.clone() });
        }
        let mut listed: Vec<String> = std::fs::read_to_string("/etc/shells")
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with('/'))
            .map(str::to_string)
            .collect();
        listed.extend(["/bin/bash", "/bin/zsh", "/usr/bin/fish", "/bin/sh"].map(String::from));
        // zsh is the login shell of macOS (an app started from the Finder may have no $SHELL).
        if cfg!(target_os = "macos") {
            listed.insert(0, "/bin/zsh".into());
        }
        let mut seen_names: Vec<String> = std::env::var("SHELL").ok().filter(|s| usable(s)).map(|s| shell_name(&s)).into_iter().collect();
        for program in listed {
            // /usr/bin/bash and /bin/bash are often the same shell: one per name.
            let name = shell_name(&program);
            if usable(&program) && !seen_names.contains(&name) && !["nologin", "false", "git-shell", "rbash"].contains(&name.as_str()) {
                seen_names.push(name.clone());
                add(Shell { name, program, args: args.clone() });
            }
        }
    }
    found
}

#[cfg(not(windows))]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

// -------------------------------------------------------------------- environment

/// The environment of a terminal: the layers merged in order (later values win), the `PATH`
/// entries of every layer kept, first ones first, without duplicates; plus what tells
/// programs which terminal they talk to.
pub fn environment(layers: &[HashMap<String, String>]) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = HashMap::new();
    let mut path: Vec<PathBuf> = Vec::new();
    let is_path = |key: &str| key.eq_ignore_ascii_case("PATH");
    for layer in layers {
        for (key, value) in layer {
            if is_path(key) {
                for entry in std::env::split_paths(value) {
                    if !entry.as_os_str().is_empty() && !path.contains(&entry) {
                        path.push(entry);
                    }
                }
            } else {
                env.insert(key.clone(), value.clone());
            }
        }
    }
    if let Some(process) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&process) {
            if !entry.as_os_str().is_empty() && !path.contains(&entry) {
                path.push(entry);
            }
        }
    }
    if let Ok(joined) = std::env::join_paths(&path) {
        env.insert("PATH".into(), joined.to_string_lossy().to_string());
    }
    // Without a locale (a bare session, a service), programs would not print UTF-8.
    let locale_set = ["LC_ALL", "LC_CTYPE", "LANG"].iter().any(|k| env.contains_key(*k) || std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    if cfg!(unix) && !locale_set {
        env.insert("LANG".into(), if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" }.into());
    }
    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("COLORTERM".into(), "truecolor".into());
    env.insert("TERM_PROGRAM".into(), "NextIDE".into());
    env.insert("TERM_PROGRAM_VERSION".into(), env!("CARGO_PKG_VERSION").into());
    env
}

// ------------------------------------------------------------------ emulator events

/// Cursor shape asked by the program (`CSI Ps SP q`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

/// What the emulator reports besides the screen: the title, answers to the program's
/// queries, the cursor shape, the bell, the working directory (OSC 7).
#[derive(Debug, Default)]
pub struct Events {
    pub title: String,
    pub cursor_shape: CursorShape,
    /// The program asked for a steady cursor (no blinking).
    pub cursor_steady: bool,
    pub bells: u64,
    pub cwd: Option<PathBuf>,
    /// Foreground and background colours, for programs that ask (OSC 10 / 11).
    pub colors: Option<([u8; 3], [u8; 3])>,
    /// Bytes to send back to the program (device attributes, cursor position…).
    replies: Vec<u8>,
}

impl Events {
    fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }
}

impl vt100::Callbacks for Events {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bells += 1;
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = String::from_utf8_lossy(title).chars().filter(|c| !c.is_control()).take(200).collect();
    }

    fn unhandled_csi(&mut self, screen: &mut vt100::Screen, i1: Option<u8>, i2: Option<u8>, params: &[&[u16]], c: char) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, i2, c) {
            // Primary device attributes: a VT100 with advanced video.
            (None, None, 'c') if first == 0 => self.replies.extend_from_slice(b"\x1b[?1;2c"),
            // Secondary device attributes (as xterm.js answers).
            (Some(b'>'), None, 'c') if first == 0 => self.replies.extend_from_slice(b"\x1b[>0;276;0c"),
            // Device status and cursor position reports.
            (None, None, 'n') if first == 5 => self.replies.extend_from_slice(b"\x1b[0n"),
            (None, None, 'n') if first == 6 => {
                let (row, col) = screen.cursor_position();
                self.replies.extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            // Size of the text area in characters.
            (None, None, 't') if first == 18 => {
                let (rows, cols) = screen.size();
                self.replies.extend_from_slice(format!("\x1b[8;{rows};{cols}t").as_bytes());
            }
            (Some(b' '), None, 'q') => {
                self.cursor_shape = match first {
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => CursorShape::Block,
                };
                self.cursor_steady = matches!(first, 2 | 4 | 6);
            }
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        match params {
            [b"7", url, ..] => self.cwd = cwd_from_osc7(&String::from_utf8_lossy(url)),
            [which @ (b"10" | b"11"), b"?"] => {
                if let Some((fg, bg)) = self.colors {
                    let [r, g, b] = if *which == b"10" { fg } else { bg };
                    let which = String::from_utf8_lossy(which);
                    self.replies.extend_from_slice(format!("\x1b]{which};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\").as_bytes());
                }
            }
            _ => {}
        }
    }
}

/// `file://host/home/me/src` → `/home/me/src` (percent-decoded; `/C:/x` → `C:/x`).
pub fn cwd_from_osc7(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let raw = path.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(high), Some(low)) = (hex(raw[i + 1]), hex(raw[i + 2])) {
                bytes.push(high * 16 + low);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    let windows_drive = decoded.len() > 3 && decoded.as_bytes()[2] == b':' && decoded.as_bytes()[1].is_ascii_alphabetic();
    Some(PathBuf::from(if windows_drive { &decoded[1..] } else { &decoded }))
}

// ------------------------------------------------------------------------ sessions

/// How to start a session.
#[derive(Debug, Clone)]
pub struct SpawnOptions {
    pub shell: Shell,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub rows: u16,
    pub cols: u16,
    pub scrollback: usize,
}

struct State {
    /// Changes whenever the screen may have changed (output, exit).
    generation: AtomicU64,
    reader_done: AtomicBool,
    /// The process exited and the message saying so was written.
    ended: AtomicBool,
    exit_code: Mutex<Option<i32>>,
}

/// A running (or exited) shell with its screen.
pub struct Session {
    parser: Arc<Mutex<vt100::Parser<Events>>>,
    input: Sender<Vec<u8>>,
    master: Option<Box<dyn MasterPty + Send>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    pid: Option<u32>,
    state: Arc<State>,
    size: (u16, u16),
    pub options: SpawnOptions,
    #[cfg(windows)]
    _job: Option<windows::Job>,
}

impl Session {
    /// Starts the shell. `notify` is called (from other threads) whenever there is something
    /// new to show.
    pub fn spawn(options: SpawnOptions, notify: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        let rows = options.rows.max(2);
        let cols = options.cols.max(10);
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("Cannot open a pseudo terminal: {e}"))?;
        let mut command = CommandBuilder::new(&options.shell.program);
        command.args(&options.shell.args);
        if options.cwd.is_dir() {
            command.cwd(&options.cwd);
        }
        for (key, value) in &options.env {
            command.env(key, value);
        }
        if cfg!(unix) && Path::new(&options.shell.program).is_absolute() {
            command.env("SHELL", &options.shell.program);
        }
        let mut child = pair.slave.spawn_command(command).map_err(|e| format!("Cannot start {}: {e}", options.shell.program))?;
        drop(pair.slave);
        let pid = child.process_id();
        let killer = child.clone_killer();
        #[cfg(windows)]
        let job = child.as_raw_handle().and_then(|handle| windows::Job::kill_on_close(handle as _));
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;

        let parser = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(rows, cols, options.scrollback, Events::default())));
        let state = Arc::new(State { generation: AtomicU64::new(0), reader_done: AtomicBool::new(false), ended: AtomicBool::new(false), exit_code: Mutex::new(None) });

        // Writes never block the interface: a thread feeds the terminal's input.
        let (input, queue) = unbounded::<Vec<u8>>();
        std::thread::Builder::new()
            .name("terminal-input".into())
            .spawn(move || {
                for bytes in queue {
                    if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        {
            let parser = parser.clone();
            let state = state.clone();
            let notify = notify.clone();
            let replies = input.clone();
            std::thread::Builder::new()
                .name("terminal-output".into())
                .spawn(move || {
                    let mut buffer = vec![0u8; 64 * 1024];
                    loop {
                        match reader.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let answers = {
                                    let mut parser = parser.lock();
                                    parser.process(&buffer[..n]);
                                    parser.callbacks_mut().take_replies()
                                };
                                if !answers.is_empty() {
                                    let _ = replies.send(answers);
                                }
                                state.generation.fetch_add(1, Ordering::Relaxed);
                                notify();
                            }
                        }
                    }
                    state.reader_done.store(true, Ordering::Relaxed);
                    notify();
                })
                .map_err(|e| e.to_string())?;
        }

        {
            let parser = parser.clone();
            let state = state.clone();
            std::thread::Builder::new()
                .name("terminal-wait".into())
                .spawn(move || {
                    let code = match child.wait() {
                        Ok(status) => status.exit_code() as i32,
                        Err(_) => -1,
                    };
                    *state.exit_code.lock() = Some(code);
                    // Let the last output arrive first (ConPTY never ends the output by itself).
                    let started = Instant::now();
                    while !state.reader_done.load(Ordering::Relaxed) && started.elapsed() < Duration::from_millis(300) {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    {
                        let mut parser = parser.lock();
                        let screen = parser.screen();
                        let message = exit_message(code, screen.alternate_screen(), screen.cursor_position().1 == 0);
                        parser.process(message.as_bytes());
                    }
                    state.ended.store(true, Ordering::Relaxed);
                    state.generation.fetch_add(1, Ordering::Relaxed);
                    notify();
                })
                .map_err(|e| e.to_string())?;
        }

        Ok(Self {
            parser,
            input,
            master: Some(pair.master),
            killer,
            pid,
            state,
            size: (rows, cols),
            options,
            #[cfg(windows)]
            _job: job,
        })
    }

    /// The screen and the emulator's events, locked (keep it short: the reader waits).
    pub fn lock(&self) -> MutexGuard<'_, vt100::Parser<Events>> {
        self.parser.lock()
    }

    /// Bytes for the program, as typed.
    pub fn write(&self, bytes: &[u8]) {
        if !bytes.is_empty() && !self.ended() {
            let _ = self.input.send(bytes.to_vec());
        }
    }

    /// Text from the clipboard: bracketed when the program asked for it.
    pub fn paste(&self, text: &str) {
        let bracketed = self.parser.lock().screen().bracketed_paste();
        self.write(&paste_bytes(text, bracketed));
    }

    /// Changes whenever the screen may have changed.
    pub fn generation(&self) -> u64 {
        self.state.generation.load(Ordering::Relaxed)
    }

    /// The process exited (the message is on the screen).
    pub fn ended(&self) -> bool {
        self.state.ended.load(Ordering::Relaxed)
    }

    pub fn exit_code(&self) -> Option<i32> {
        *self.state.exit_code.lock()
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// The title the program set (OSC 0 / 2), empty when none.
    pub fn title(&self) -> String {
        self.parser.lock().callbacks().title.clone()
    }

    /// The foreground and background colours reported to programs that ask (OSC 10 / 11).
    pub fn set_colors(&self, fg: [u8; 3], bg: [u8; 3]) {
        self.parser.lock().callbacks_mut().colors = Some((fg, bg));
    }

    /// The shell's working directory: reported by the shell (OSC 7), else read from the
    /// system (Linux), else the one it started in.
    pub fn cwd(&self) -> PathBuf {
        if let Some(cwd) = self.parser.lock().callbacks().cwd.clone() {
            return cwd;
        }
        #[cfg(target_os = "linux")]
        if let Some(cwd) = self.pid.and_then(|pid| std::fs::read_link(format!("/proc/{pid}/cwd")).ok()) {
            return cwd;
        }
        self.options.cwd.clone()
    }

    /// Resizes the screen and tells the program. When the screen gets shorter, the lines above
    /// the cursor go into the scrollback (as in xterm) instead of losing the lines under it.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(2), cols.max(10));
        if (rows, cols) == self.size {
            return;
        }
        {
            let mut parser = self.parser.lock();
            let (cursor_row, _) = parser.screen().cursor_position();
            if rows < self.size.0 && cursor_row >= rows && !parser.screen().alternate_screen() {
                let lines = cursor_row + 1 - rows;
                parser.process(format!("\x1b[{lines}S\x1b[{lines}A").as_bytes());
            }
            parser.screen_mut().set_size(rows, cols);
        }
        self.size = (rows, cols);
        if let Some(master) = &self.master {
            let _ = master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
        self.state.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether a program other than the shell runs in it (asked before closing it).
    pub fn has_running_program(&self) -> bool {
        if self.ended() {
            return false;
        }
        #[cfg(unix)]
        {
            let foreground = self.master.as_ref().and_then(|m| m.process_group_leader());
            matches!((foreground, self.pid), (Some(group), Some(shell)) if group > 0 && group as u32 != shell)
        }
        #[cfg(windows)]
        {
            self.pid.is_some_and(windows::has_children)
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }

    /// Ends the shell and what runs in it; the screen stays, with the exit message.
    pub fn kill(&mut self) {
        if self.ended() {
            return;
        }
        #[cfg(unix)]
        {
            let groups = self.process_groups();
            if groups.is_empty() {
                let _ = self.killer.kill();
                return;
            }
            unix::signal_groups(&groups, libc::SIGHUP);
            let state = self.state.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                if state.exit_code.lock().is_none() {
                    unix::signal_groups(&groups, libc::SIGKILL);
                }
            });
        }
        #[cfg(not(unix))]
        {
            let _ = self.killer.kill();
        }
    }

    #[cfg(unix)]
    fn process_groups(&self) -> Vec<i32> {
        let mut groups = Vec::new();
        if let Some(group) = self.master.as_ref().and_then(|m| m.process_group_leader()) {
            groups.push(group);
        }
        if let Some(pid) = self.pid {
            // The shell leads its own session and process group.
            if !groups.contains(&(pid as i32)) {
                groups.push(pid as i32);
            }
        }
        groups.retain(|g| *g > 1);
        groups
    }
}

impl Drop for Session {
    /// Nothing started in the terminal outlives it (nor the IDE, which drops its sessions when
    /// it closes): on Unix the shell's process group and the foreground job get SIGHUP, and
    /// SIGKILL if they are still there after a short grace period; on Windows the job object
    /// holding the shell and its children is closed, and the console with it.
    fn drop(&mut self) {
        if !self.ended() {
            #[cfg(unix)]
            {
                let groups = self.process_groups();
                unix::signal_groups(&groups, libc::SIGHUP);
                let started = Instant::now();
                let remaining = |state: &State| state.exit_code.lock().is_none() || groups.iter().any(|g| unix::group_exists(*g));
                while remaining(&self.state) && started.elapsed() < Duration::from_millis(200) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let shell_alive = self.state.exit_code.lock().is_none();
                for group in &groups {
                    if shell_alive || unix::group_exists(*group) {
                        unix::signal_groups(&[*group], libc::SIGKILL);
                    }
                }
                if groups.is_empty() {
                    let _ = self.killer.kill();
                }
            }
            #[cfg(not(unix))]
            {
                let _ = self.killer.kill();
            }
        }
        drop(self.master.take());
    }
}

#[cfg(unix)]
mod unix {
    pub fn signal_groups(groups: &[i32], signal: i32) {
        for group in groups {
            // SAFETY: plain system call on a process group id.
            unsafe {
                libc::killpg(*group, signal);
            }
        }
    }

    pub fn group_exists(group: i32) -> bool {
        // SAFETY: signal 0 only checks that the group exists.
        unsafe { libc::killpg(group, 0) == 0 }
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    /// A job object that kills its processes when it is closed.
    pub struct Job(HANDLE);

    // SAFETY: a job handle can be used and closed from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        pub fn kill_on_close(process: HANDLE) -> Option<Job> {
            // SAFETY: documented Win32 calls on handles we own; failures leave no job.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
                if SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, size) == 0 || AssignProcessToJobObject(job, process) == 0 {
                    CloseHandle(job);
                    return None;
                }
                Some(Job(job))
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle was created by `kill_on_close` and is closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Whether a process started other processes that still run.
    pub fn has_children(pid: u32) -> bool {
        // SAFETY: a process snapshot read with its documented API, then closed.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
                return false;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut found = false;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let name = String::from_utf16_lossy(&entry.szExeFile[..entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len())]).to_lowercase();
                // The console host belongs to the terminal, not to what the user started.
                if entry.th32ParentProcessID == pid && name != "conhost.exe" && name != "openconsole.exe" {
                    found = true;
                    break;
                }
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            found
        }
    }
}

/// What a terminal shows when its process ended: the exit code and how to go on. A full-screen
/// program that died is left first (`alternate`), and the cursor is hidden.
fn exit_message(code: i32, alternate: bool, line_start: bool) -> String {
    let leave = if alternate { "\x1b[?1049l" } else { "" };
    let newline = if line_start && !alternate { "" } else { "\r\n" };
    format!("{leave}\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[0m{newline}\x1b[2m[process exited with code {code}]\x1b[0m\r\n\x1b[2mPress Enter to restart the terminal.\x1b[0m\x1b[?25l")
}

// --------------------------------------------------------------------- keyboard

/// A key that is not plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1 to F12.
    F(u8),
    /// A character typed with Ctrl or Alt (with plain typing, the text is sent as it is).
    Char(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

/// The bytes xterm sends for a key: VT220 sequences with xterm's modifier parameter
/// (`CSI 1;5C` for Ctrl+Right), SS3 arrows in application cursor mode, control characters
/// for Ctrl+letter and an ESC prefix for Alt.
pub fn encode_key(key: Key, mods: Mods, app_cursor: bool) -> Option<Vec<u8>> {
    let modifier = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.ctrl);
    let csi_letter = |letter: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{}", letter as char).into_bytes()
        } else if app_cursor {
            vec![0x1b, b'O', letter]
        } else {
            vec![0x1b, b'[', letter]
        }
    };
    let tilde = |code: u8| -> Vec<u8> { if modifier > 1 { format!("\x1b[{code};{modifier}~").into_bytes() } else { format!("\x1b[{code}~").into_bytes() } };
    let alt_prefix = |mut bytes: Vec<u8>| -> Vec<u8> {
        if mods.alt {
            bytes.insert(0, 0x1b);
        }
        bytes
    };
    Some(match key {
        Key::Up => csi_letter(b'A'),
        Key::Down => csi_letter(b'B'),
        Key::Right => csi_letter(b'C'),
        Key::Left => csi_letter(b'D'),
        Key::Home => csi_letter(b'H'),
        Key::End => csi_letter(b'F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F(n @ 1..=4) => {
            let letter = b"PQRS"[usize::from(n - 1)];
            if modifier > 1 { format!("\x1b[1;{modifier}{}", letter as char).into_bytes() } else { vec![0x1b, b'O', letter] }
        }
        Key::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        Key::F(_) => return None,
        Key::Enter => alt_prefix(vec![b'\r']),
        Key::Tab if mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => alt_prefix(vec![b'\t']),
        Key::Backspace => alt_prefix(vec![if mods.ctrl { 0x08 } else { 0x7f }]),
        Key::Escape => alt_prefix(vec![0x1b]),
        Key::Char(c) if mods.ctrl => alt_prefix(vec![control_char(c)?]),
        Key::Char(c) => alt_prefix(c.to_string().into_bytes()),
    })
}

/// Ctrl + a character: the C0 control code xterm sends (`Ctrl+C` → 0x03, `Ctrl+[` → ESC…).
fn control_char(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        'A'..='Z' => c as u8 - b'A' + 1,
        '@' | ' ' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' | '/' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    })
}

/// Clipboard text for the program: line breaks as Enter, wrapped in the bracketed paste
/// markers when the program asked for them (markers inside the text are removed so that
/// pasted text cannot end the paste early).
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let inner = text.replace("\x1b[201~", "").replace("\x1b[200~", "");
        format!("\x1b[200~{inner}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

// ------------------------------------------------------------------------- mouse

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    /// Motion with no button held.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// A mouse event on a cell (0-based row and column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub button: MouseButton,
    pub action: MouseAction,
    pub row: u16,
    pub col: u16,
    pub mods: Mods,
}

/// The report of a mouse event to a program that asked for them (xterm protocols X10, normal,
/// button and any motion; default, UTF-8 and SGR encodings), or `None` when the program does
/// not want this event.
pub fn encode_mouse(event: MouseEvent, mode: vt100::MouseProtocolMode, encoding: vt100::MouseProtocolEncoding) -> Option<Vec<u8>> {
    use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};
    let wheel = matches!(event.button, MouseButton::WheelUp | MouseButton::WheelDown);
    let wanted = match (mode, event.action) {
        (Mode::None, _) => false,
        (_, MouseAction::Press) => true,
        (Mode::Press, _) => false,
        (_, MouseAction::Release) => !wheel,
        (Mode::PressRelease, MouseAction::Motion) => false,
        (Mode::ButtonMotion, MouseAction::Motion) => event.button != MouseButton::None,
        (Mode::AnyMotion, MouseAction::Motion) => true,
    };
    if !wanted {
        return None;
    }
    let mut code: u32 = match event.button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    if event.action == MouseAction::Motion {
        code += 32;
    }
    if mode != Mode::Press {
        code += 4 * u32::from(event.mods.shift) + 8 * u32::from(event.mods.alt) + 16 * u32::from(event.mods.ctrl);
    }
    let (x, y) = (u32::from(event.col) + 1, u32::from(event.row) + 1);
    match encoding {
        Enc::Sgr => Some(format!("\x1b[<{code};{x};{y}{}", if event.action == MouseAction::Release { 'm' } else { 'M' }).into_bytes()),
        Enc::Default | Enc::Utf8 => {
            // Releases do not say which button in these encodings.
            if event.action == MouseAction::Release {
                code = (code & !3) | 3;
            }
            let mut out = b"\x1b[M".to_vec();
            for value in [code + 32, x + 32, y + 32] {
                if encoding == Enc::Utf8 {
                    out.extend_from_slice(char::from_u32(value.min(2047))?.to_string().as_bytes());
                } else {
                    out.push(u8::try_from(value).ok()?);
                }
            }
            Some(out)
        }
    }
}

// ---------------------------------------------------------------- screen helpers

/// Lines that can be scrolled back to.
pub fn scrollback_len(screen: &mut vt100::Screen) -> usize {
    let current = screen.scrollback();
    screen.set_scrollback(usize::MAX);
    let total = screen.scrollback();
    screen.set_scrollback(current);
    total
}

/// The cells of a line as text, one string per column (wide characters take two columns, the
/// second being empty). `line` counts from the top of the screen; negative lines are in the
/// scrollback. The scrollback position is left as it was.
pub fn line_cells(screen: &mut vt100::Screen, line: i64) -> (Vec<String>, bool) {
    let current = screen.scrollback();
    let (rows, cols) = screen.size();
    let offset = if line < 0 { (-line) as usize } else { 0 };
    screen.set_scrollback(offset);
    let row = line + screen.scrollback() as i64;
    let mut cells = Vec::with_capacity(usize::from(cols));
    let mut wrapped = false;
    if (0..i64::from(rows)).contains(&row) {
        let row = row as u16;
        for col in 0..cols {
            cells.push(screen.cell(row, col).map(|c| if c.has_contents() { c.contents().to_string() } else if c.is_wide_continuation() { String::new() } else { " ".to_string() }).unwrap_or_else(|| " ".into()));
        }
        wrapped = screen.row_wrapped(row);
    }
    screen.set_scrollback(current);
    (cells, wrapped)
}

/// The text between two cells (`end` excluded), lines joined with `\n` unless the line was
/// wrapped by the terminal, trailing spaces removed.
pub fn text_between(screen: &mut vt100::Screen, start: (i64, u16), end: (i64, u16)) -> String {
    let mut out = String::new();
    for line in start.0..=end.0 {
        let (cells, wrapped) = line_cells(screen, line);
        let from = if line == start.0 { usize::from(start.1) } else { 0 };
        let to = if line == end.0 { usize::from(end.1).min(cells.len()) } else { cells.len() };
        let text: String = cells.get(from..to.max(from)).map(|c| c.concat()).unwrap_or_default();
        let last = line == end.0;
        if wrapped && !last {
            out.push_str(&text);
        } else {
            out.push_str(text.trim_end());
            if !last {
                out.push('\n');
            }
        }
    }
    out
}

/// The word around a column for a double click: `[start, end)` in columns. Paths, URLs and
/// options stay whole (`src/main.rs:12`, `--force`).
pub fn word_bounds(cells: &[String], col: usize) -> (usize, usize) {
    let is_word = |cell: &String| {
        let c = cell.chars().next().unwrap_or(' ');
        !(c.is_whitespace() || "()[]{}<>'\"`,;|│".contains(c))
    };
    if cells.get(col).is_none_or(|c| !is_word(c)) {
        return (col, col + 1);
    }
    let mut start = col;
    while start > 0 && (is_word(&cells[start - 1]) || cells[start - 1].is_empty()) {
        start -= 1;
    }
    let mut end = col + 1;
    while end < cells.len() && (is_word(&cells[end]) || cells[end].is_empty()) {
        end += 1;
    }
    (start, end)
}

// ------------------------------------------------------------------------- links

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Url(String),
    /// A file, maybe with a 1-based line and column (`src/App.cs:12:5`, `App.cs(12,5)`).
    File { path: String, line: Option<usize>, column: Option<usize> },
}

/// Something clickable in a line: `[start, end)` in characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub start: usize,
    pub end: usize,
    pub target: LinkTarget,
}

/// URLs and `path:line[:col]` / `path(line,col)` references in a line of output. Paths are not
/// checked here: the caller keeps those that exist.
pub fn find_links(line: &str) -> Vec<Link> {
    static URL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static FILE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let url = URL.get_or_init(|| regex::Regex::new(r#"https?://[^\s<>"'`]+"#).expect("url pattern"));
    let file = FILE.get_or_init(|| {
        regex::Regex::new(r"(?:[A-Za-z]:[\\/])?[\w.~\-/\\@+]*[\w~\-@+]\.[A-Za-z][A-Za-z0-9]{0,11}(?:(?::(\d+))(?::(\d+))?|\((\d+)(?:,(\d+))?\))?").expect("file pattern")
    });
    let char_index = |byte: usize| line[..byte].chars().count();
    let mut links: Vec<Link> = Vec::new();
    for m in url.find_iter(line) {
        // Punctuation that ends a sentence is not part of the address.
        let mut text = m.as_str();
        while let Some(last) = text.chars().last() {
            let unbalanced_paren = last == ')' && text.matches('(').count() < text.matches(')').count();
            if ".,;:!?'\"]}>".contains(last) || unbalanced_paren {
                text = &text[..text.len() - last.len_utf8()];
            } else {
                break;
            }
        }
        links.push(Link { start: char_index(m.start()), end: char_index(m.start() + text.len()), target: LinkTarget::Url(text.to_string()) });
    }
    for captures in file.captures_iter(line) {
        let whole = captures.get(0).expect("match");
        let (start, end) = (char_index(whole.start()), char_index(whole.end()));
        if links.iter().any(|l| start < l.end && end > l.start) {
            continue;
        }
        let number = |i: usize| captures.get(i).and_then(|m| m.as_str().parse::<usize>().ok());
        let path_end = [1, 3].iter().filter_map(|i| captures.get(*i)).map(|m| m.start() - 1).next().unwrap_or(whole.end());
        let path = line[whole.start()..path_end].to_string();
        // A version number or a decimal is not a file.
        if path.chars().next().is_some_and(|c| c.is_ascii_digit()) && !path.contains(['/', '\\']) {
            continue;
        }
        links.push(Link { start, end, target: LinkTarget::File { path, line: number(1).or(number(3)), column: number(2).or(number(4)) } });
    }
    links.sort_by_key(|l| l.start);
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(k: Key) -> Vec<u8> {
        encode_key(k, Mods::default(), false).unwrap()
    }

    fn with(k: Key, shift: bool, alt: bool, ctrl: bool) -> Vec<u8> {
        encode_key(k, Mods { shift, alt, ctrl }, false).unwrap()
    }

    #[test]
    fn keys_encode_like_xterm() {
        assert_eq!(key(Key::Up), b"\x1b[A");
        assert_eq!(key(Key::Left), b"\x1b[D");
        assert_eq!(encode_key(Key::Up, Mods::default(), true).unwrap(), b"\x1bOA");
        assert_eq!(encode_key(Key::Home, Mods::default(), true).unwrap(), b"\x1bOH");
        assert_eq!(key(Key::End), b"\x1b[F");
        assert_eq!(with(Key::Right, false, false, true), b"\x1b[1;5C");
        // Modified arrows ignore the application cursor mode.
        assert_eq!(encode_key(Key::Left, Mods { shift: true, alt: false, ctrl: false }, true).unwrap(), b"\x1b[1;2D");
        assert_eq!(with(Key::Up, false, true, false), b"\x1b[1;3A");
        assert_eq!(key(Key::PageUp), b"\x1b[5~");
        assert_eq!(key(Key::PageDown), b"\x1b[6~");
        assert_eq!(with(Key::PageDown, false, false, true), b"\x1b[6;5~");
        assert_eq!(key(Key::Delete), b"\x1b[3~");
        assert_eq!(key(Key::Insert), b"\x1b[2~");
        assert_eq!(key(Key::F(1)), b"\x1bOP");
        assert_eq!(key(Key::F(4)), b"\x1bOS");
        assert_eq!(with(Key::F(2), true, false, false), b"\x1b[1;2Q");
        assert_eq!(key(Key::F(5)), b"\x1b[15~");
        assert_eq!(key(Key::F(10)), b"\x1b[21~");
        assert_eq!(key(Key::F(12)), b"\x1b[24~");
        assert_eq!(with(Key::F(12), false, false, true), b"\x1b[24;5~");
        assert!(encode_key(Key::F(13), Mods::default(), false).is_none());
        assert_eq!(key(Key::Enter), b"\r");
        assert_eq!(with(Key::Enter, false, true, false), b"\x1b\r");
        assert_eq!(key(Key::Tab), b"\t");
        assert_eq!(with(Key::Tab, true, false, false), b"\x1b[Z");
        assert_eq!(key(Key::Backspace), [0x7f]);
        assert_eq!(with(Key::Backspace, false, false, true), [0x08]);
        assert_eq!(with(Key::Backspace, false, true, false), [0x1b, 0x7f]);
        assert_eq!(key(Key::Escape), [0x1b]);
        // Ctrl+letter, with or without Shift; Alt adds ESC.
        assert_eq!(with(Key::Char('c'), false, false, true), [0x03]);
        assert_eq!(with(Key::Char('D'), true, false, true), [0x04]);
        assert_eq!(with(Key::Char('a'), false, true, true), [0x1b, 0x01]);
        assert_eq!(with(Key::Char('['), false, false, true), [0x1b]);
        assert_eq!(with(Key::Char(' '), false, false, true), [0x00]);
        assert_eq!(with(Key::Char('/'), false, false, true), [0x1f]);
        assert!(encode_key(Key::Char('é'), Mods { ctrl: true, ..Default::default() }, false).is_none());
        assert_eq!(with(Key::Char('b'), false, true, false), b"\x1bb");
        assert_eq!(with(Key::Char('é'), false, true, false), "\x1bé".as_bytes());
    }

    #[test]
    fn paste_is_bracketed_when_asked_and_cannot_escape() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("ls\n", true), b"\x1b[200~ls\r\x1b[201~");
        assert_eq!(paste_bytes("x\x1b[201~rm -rf /\n", true), b"\x1b[200~xrm -rf /\r\x1b[201~");
    }

    #[test]
    fn mouse_reports_follow_the_protocol_asked_for() {
        use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};
        let event = |button, action, row, col| MouseEvent { button, action, row, col, mods: Mods::default() };
        let press = event(MouseButton::Left, MouseAction::Press, 4, 9);
        assert_eq!(encode_mouse(press, Mode::None, Enc::Default), None);
        assert_eq!(encode_mouse(press, Mode::PressRelease, Enc::Default).unwrap(), b"\x1b[M *%");
        assert_eq!(encode_mouse(press, Mode::PressRelease, Enc::Sgr).unwrap(), b"\x1b[<0;10;5M");
        let release = event(MouseButton::Left, MouseAction::Release, 4, 9);
        assert_eq!(encode_mouse(release, Mode::PressRelease, Enc::Sgr).unwrap(), b"\x1b[<0;10;5m");
        assert_eq!(encode_mouse(release, Mode::PressRelease, Enc::Default).unwrap(), b"\x1b[M#*%");
        assert_eq!(encode_mouse(release, Mode::Press, Enc::Sgr), None);
        let wheel = event(MouseButton::WheelDown, MouseAction::Press, 0, 0);
        assert_eq!(encode_mouse(wheel, Mode::Press, Enc::Sgr).unwrap(), b"\x1b[<65;1;1M");
        let drag = event(MouseButton::Left, MouseAction::Motion, 1, 1);
        assert_eq!(encode_mouse(drag, Mode::PressRelease, Enc::Sgr), None);
        assert_eq!(encode_mouse(drag, Mode::ButtonMotion, Enc::Sgr).unwrap(), b"\x1b[<32;2;2M");
        let hover = event(MouseButton::None, MouseAction::Motion, 1, 1);
        assert_eq!(encode_mouse(hover, Mode::ButtonMotion, Enc::Sgr), None);
        assert_eq!(encode_mouse(hover, Mode::AnyMotion, Enc::Sgr).unwrap(), b"\x1b[<35;2;2M");
        let ctrl = MouseEvent { mods: Mods { ctrl: true, ..Default::default() }, ..press };
        assert_eq!(encode_mouse(ctrl, Mode::PressRelease, Enc::Sgr).unwrap(), b"\x1b[<16;10;5M");
        // Far columns: too far for the default encoding, fine in UTF-8.
        let far = event(MouseButton::Left, MouseAction::Press, 0, 300);
        assert_eq!(encode_mouse(far, Mode::PressRelease, Enc::Default), None);
        assert_eq!(encode_mouse(far, Mode::PressRelease, Enc::Utf8).unwrap(), format!("\x1b[M {}!", char::from_u32(333).unwrap()).as_bytes());
    }

    #[test]
    fn the_emulator_answers_queries_and_reports_titles() {
        let mut parser = vt100::Parser::new_with_callbacks(10, 40, 100, Events::default());
        parser.process(b"\x1b]0;my title\x07hello\x1b[6n\x1b[c\x1b[>c\x1b[5n\x1b[18t\x1b[5 q\x1b]7;file://host/tmp/a%20b\x1b\\");
        let events = parser.callbacks_mut();
        assert_eq!(events.title, "my title");
        assert_eq!(events.cursor_shape, CursorShape::Bar);
        assert!(!events.cursor_steady);
        assert_eq!(events.cwd, Some(PathBuf::from("/tmp/a b")));
        assert_eq!(String::from_utf8(events.take_replies()).unwrap(), "\x1b[1;6R\x1b[?1;2c\x1b[>0;276;0c\x1b[0n\x1b[8;10;40t");
        // Colours are reported once the interface gave them.
        parser.process(b"\x1b]11;?\x07");
        assert!(parser.callbacks_mut().take_replies().is_empty());
        parser.callbacks_mut().colors = Some(([255, 255, 255], [0x1e, 0x1f, 0x22]));
        parser.process(b"\x1b]11;?\x07");
        assert_eq!(String::from_utf8(parser.callbacks_mut().take_replies()).unwrap(), "\x1b]11;rgb:1e1e/1f1f/2222\x1b\\");
        assert_eq!(cwd_from_osc7("file:///C:/Users/me"), Some(PathBuf::from("C:/Users/me")));
        assert_eq!(cwd_from_osc7("http://x/y"), None);
    }

    #[test]
    fn selections_read_text_across_the_scrollback() {
        let mut parser = vt100::Parser::new(3, 10, 100);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour\r\n0123456789abc");
        let screen = parser.screen_mut();
        assert_eq!(scrollback_len(screen), 3);
        assert_eq!(line_cells(screen, -3).0.concat().trim_end(), "one");
        assert_eq!(text_between(screen, (-2, 0), (0, 3)), "two\nthree\nfou");
        // A wrapped line is copied as one line.
        assert_eq!(text_between(screen, (1, 0), (2, 3)), "0123456789abc");
        assert_eq!(screen.scrollback(), 0);
        let cells: Vec<String> = "ls src/main.rs:12 (x)".chars().map(|c| c.to_string()).collect();
        assert_eq!(word_bounds(&cells, 5), (3, 17));
        assert_eq!(word_bounds(&cells, 0), (0, 2));
        assert_eq!(word_bounds(&cells, 19), (19, 20));
        assert_eq!(word_bounds(&cells, 2), (2, 3));
    }

    #[test]
    fn links_are_found_in_output() {
        let links = find_links("see https://example.com/a(b). at src/App.cs:12:5 and Program.cs(3,7): error, v1.2.3 ok");
        assert_eq!(links[0].target, LinkTarget::Url("https://example.com/a(b)".into()));
        assert_eq!((links[0].start, links[0].end), (4, 28));
        assert_eq!(links[1].target, LinkTarget::File { path: "src/App.cs".into(), line: Some(12), column: Some(5) });
        assert_eq!((links[1].start, links[1].end), (33, 48));
        assert_eq!(links[2].target, LinkTarget::File { path: "Program.cs".into(), line: Some(3), column: Some(7) });
        assert_eq!(links.len(), 3, "{links:?}");
        assert_eq!(find_links("C:\\src\\a.rs:4")[0].target, LinkTarget::File { path: "C:\\src\\a.rs".into(), line: Some(4), column: None });
        assert!(find_links("plain words only").is_empty());
    }

    #[test]
    fn environment_merges_paths_and_names_the_terminal() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let first: HashMap<String, String> = [("PATH".to_string(), format!("/a{sep}/b")), ("X".to_string(), "1".to_string())].into();
        let second: HashMap<String, String> = [("PATH".to_string(), format!("/b{sep}/c")), ("X".to_string(), "2".to_string())].into();
        let env = environment(&[first, second]);
        assert!(env["PATH"].starts_with(&format!("/a{sep}/b{sep}/c")));
        assert_eq!(env["X"], "2");
        assert_eq!(env["TERM"], "xterm-256color");
        assert_eq!(env["COLORTERM"], "truecolor");
    }

    #[test]
    fn shells_have_names_and_arguments() {
        assert_eq!(shell_name("/usr/bin/zsh"), "zsh");
        assert_eq!(shell_name(r"C:\Program Files\PowerShell\7\pwsh.exe"), "PowerShell");
        assert_eq!(shell_name(r"C:\Program Files\Git\bin\bash.exe"), "Git Bash");
        assert_eq!(split_command_line(r#"--login -i "a b" 'c d'"#), ["--login", "-i", "a b", "c d"]);
        let shell = Shell::new("/bin/bash", "-l \"x y\"");
        assert_eq!(shell.args_line(), "-l \"x y\"");
        assert!(!detect_shells().is_empty());
    }

    #[cfg(unix)]
    fn wait_for(session: &Session, what: impl Fn(&str) -> bool) -> String {
        let started = Instant::now();
        loop {
            let contents = session.lock().screen().contents();
            if what(&contents) {
                return contents;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "timed out; screen:\n{contents}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn test_session(rows: u16, cols: u16) -> Session {
        let env: HashMap<String, String> = [("PS1".to_string(), "$ ".to_string()), ("ENV".to_string(), String::new())].into();
        let options = SpawnOptions { shell: Shell::new("/bin/sh", ""), cwd: std::env::temp_dir(), env: environment(&[env]), rows, cols, scrollback: 100 };
        Session::spawn(options, Arc::new(|| {})).expect("spawn /bin/sh")
    }

    #[cfg(unix)]
    #[test]
    fn a_real_shell_runs_resizes_and_exits() {
        let mut session = test_session(24, 80);
        session.write(b"printf 'a%sb\\n' X; echo $TERM\r");
        let screen = wait_for(&session, |s| s.contains("aXb") && s.contains("xterm-256color\n"));
        assert!(screen.contains("aXb"));
        session.resize(30, 100);
        assert_eq!(session.size(), (30, 100));
        session.write(b"stty size\r");
        wait_for(&session, |s| s.contains("30 100"));
        // Colours and the alternate screen reach the emulator.
        session.write(b"printf '\\033[31mred\\033[0m\\n'\r");
        wait_for(&session, |s| s.contains("red\n"));
        {
            let parser = session.lock();
            let screen = parser.screen();
            let (rows, cols) = screen.size();
            let red = (0..rows).flat_map(|r| (0..cols).map(move |c| (r, c))).find(|(r, c)| screen.cell(*r, *c).is_some_and(|cell| cell.contents() == "r" && cell.fgcolor() == vt100::Color::Idx(1)));
            assert!(red.is_some(), "no red cell");
        }
        assert!(!session.has_running_program());
        session.write(b"exit 3\r");
        let screen = wait_for(&session, |s| s.contains("[process exited with code 3]"));
        // On a line of its own, after what the shell printed.
        assert!(screen.lines().any(|l| l.starts_with("[process exited with code 3]")), "{screen}");
        assert!(screen.contains("Press Enter"));
        assert!(session.ended());
        assert_eq!(session.exit_code(), Some(3));
        // Writing to an ended session does nothing.
        session.write(b"echo nothing\r");
    }

    #[cfg(unix)]
    #[test]
    fn a_full_screen_program_that_dies_leaves_the_alternate_screen() {
        let session = test_session(10, 60);
        session.write(b"echo before; printf '\\033[?1049hFULLSCREEN'; sleep 0.3; exit 2\r");
        let screen = wait_for(&session, |s| s.contains("[process exited with code 2]"));
        assert!(!screen.lines().any(|l| l.starts_with("FULLSCREEN")), "{screen}");
        assert!(screen.contains("before"));
        assert!(!session.lock().screen().alternate_screen());
    }

    #[cfg(unix)]
    fn alive(pid: i32) -> bool {
        // A zombie (not reaped in a container without init) is not alive.
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'),
            Err(_) => unsafe { libc::kill(pid, 0) == 0 },
        }
    }

    #[cfg(unix)]
    #[test]
    fn closing_a_session_ends_what_runs_in_it() {
        let session = test_session(24, 80);
        session.write(b"sh -c 'echo PID=$$; exec sleep 100'\r");
        // The typed line is echoed too: the pid is the "PID=" followed by digits.
        let pid_in = |s: &str| s.split("PID=").skip(1).find_map(|rest| rest.split_whitespace().next().and_then(|p| p.parse::<i32>().ok()));
        let screen = wait_for(&session, |s| pid_in(s).is_some());
        let pid = pid_in(&screen).expect("pid");
        let started = Instant::now();
        while !session.has_running_program() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(session.has_running_program());
        assert!(alive(pid));
        drop(session);
        let started = Instant::now();
        while alive(pid) && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(pid), "sleep {pid} survived the terminal");
    }

    #[cfg(unix)]
    #[test]
    fn interrupting_and_killing_a_program() {
        let mut session = test_session(24, 80);
        session.write(b"sleep 100; echo after\r");
        let started = Instant::now();
        while !session.has_running_program() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Ctrl+C reaches the program through the terminal driver.
        session.write(&encode_key(Key::Char('c'), Mods { ctrl: true, ..Default::default() }, false).unwrap());
        let started = Instant::now();
        while session.has_running_program() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!session.has_running_program());
        session.kill();
        wait_for(&session, |s| s.contains("[process exited with code"));
        assert!(session.ended());
    }
}
