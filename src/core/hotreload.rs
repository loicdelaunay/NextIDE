//! "Run with hot reload" for .NET: `dotnet watch run` with the run configuration's launch
//! profile, target framework and arguments. Code changes are applied to the running program
//! (hot reload); Ctrl+R restarts it. `dotnet watch` reads its keys from a console only, so it
//! runs in a pseudo-terminal whose output is streamed, as lines, to the Run console. Hot reload
//! while debugging (Edit and Continue) is not something netcoredbg offers.

use super::process::{CancelToken, ProcessSpec, kill_tree};
use super::project::Project;
use super::runconfig::Launch;
use super::{Res, err};
use crossbeam_channel::Receiver;
use portable_pty::{CommandBuilder, PtySize};
use std::io::{Read, Write};

/// What `dotnet watch` reads as "restart" (Ctrl+R).
pub const RESTART: u8 = 0x12;

/// The arguments of `dotnet watch run` for a project and its run configuration.
pub fn watch_arguments(project: &Project, configuration: &str, launch: &Launch) -> Vec<String> {
    let mut args: Vec<String> = vec!["watch".into(), "run".into(), "--project".into(), project.path.to_string_lossy().to_string(), "-c".into(), configuration.into()];
    if let Some(framework) = launch.framework.clone().or_else(|| project.default_run_framework()) {
        args.extend(["-f".into(), framework]);
    }
    match &launch.launch_profile {
        Some(profile) => args.extend(["--launch-profile".into(), profile.clone()]),
        None => args.push("--no-launch-profile".into()),
    }
    if !launch.arguments.is_empty() {
        args.push("--".into());
        args.extend(launch.arguments.iter().cloned());
    }
    args
}

/// A terminal's output as plain text: escape sequences (colors, cursor moves, titles) and
/// carriage returns removed.
pub fn strip_terminal(text: &str) -> String {
    static ESCAPES: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let regex = ESCAPES.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b[()][0-9A-Za-z]|\x1b[=>78]").unwrap());
    regex.replace_all(text, "").replace('\r', "")
}

/// Runs a process in a pseudo-terminal, streaming its output as lines; bytes received on
/// `input` are typed into it (Ctrl+R). Returns the exit code, or `None` when cancelled.
pub fn run_in_terminal(spec: &ProcessSpec, cancel: &CancelToken, input: Receiver<Vec<u8>>, on_line: impl Fn(&str) + Send + Sync + 'static) -> Res<Option<i32>> {
    let pair = portable_pty::native_pty_system().openpty(PtySize { rows: 50, cols: 400, pixel_width: 0, pixel_height: 0 }).map_err(|e| format!("Cannot open a pseudo terminal: {e}"))?;
    let mut command = CommandBuilder::new(&spec.program);
    command.args(&spec.args);
    if let Some(cwd) = spec.cwd.as_ref().filter(|c| c.is_dir()) {
        command.cwd(cwd);
    }
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    let mut child = pair.slave.spawn_command(command).map_err(|e| format!("Could not start '{}': {e}", spec.program.display()))?;
    drop(pair.slave);
    let pid = child.process_id();
    let mut reader = pair.master.try_clone_reader().map_err(err)?;
    let mut writer = pair.master.take_writer().map_err(err)?;
    std::thread::spawn(move || {
        let mut buffer = vec![0u8; 16 * 1024];
        let mut pending = String::new();
        while let Ok(n) = reader.read(&mut buffer) {
            if n == 0 {
                break;
            }
            pending.push_str(&String::from_utf8_lossy(&buffer[..n]));
            while let Some(end) = pending.find('\n') {
                let line: String = pending.drain(..=end).collect();
                on_line(strip_terminal(line.trim_end_matches(['\r', '\n'])).as_str());
            }
        }
        if !pending.trim().is_empty() {
            on_line(strip_terminal(&pending).as_str());
        }
    });
    let status = loop {
        if cancel.is_cancelled() {
            if let Some(pid) = pid {
                kill_tree(pid);
            }
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        if let Some(status) = child.try_wait().map_err(err)? {
            break Some(status.exit_code() as i32);
        }
        while let Ok(bytes) = input.try_recv() {
            let _ = writer.write_all(&bytes);
            let _ = writer.flush();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    drop(pair.master);
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn watch_follows_the_run_configuration() {
        let project = Project {
            name: "Api".into(),
            path: PathBuf::from("/w/Api/Api.csproj"),
            sdk: "Microsoft.NET.Sdk.Web".into(),
            target_frameworks: vec!["net10.0".into(), "net8.0".into()],
            output_type: "Exe".into(),
            kind: crate::core::project::ProjectKind::AspNetCore,
            packages: vec![],
            project_refs: vec![],
            solution_folder: String::new(),
            load_error: None,
        };
        let launch = Launch { arguments: vec!["--port".into(), "5001".into()], working_directory: PathBuf::from("/w/Api"), environment: vec![], launch_profile: Some("http".into()), framework: None, build: true };
        assert_eq!(watch_arguments(&project, "Debug", &launch).join(" "), "watch run --project /w/Api/Api.csproj -c Debug -f net10.0 --launch-profile http -- --port 5001");
        let launch = Launch { arguments: vec![], launch_profile: None, framework: Some("net8.0".into()), ..launch };
        assert_eq!(watch_arguments(&project, "Release", &launch).join(" "), "watch run --project /w/Api/Api.csproj -c Release -f net8.0 --no-launch-profile");
    }

    #[test]
    fn terminal_output_becomes_plain_lines() {
        assert_eq!(strip_terminal("\x1b[39;49m\x1b[30mdotnet watch : \x1b[39;49mRestart requested.\r"), "dotnet watch : Restart requested.");
        assert_eq!(strip_terminal("\x1b]0;title\x07\x1b[?25lready\x1b[0m"), "ready");
        assert_eq!(strip_terminal("plain text"), "plain text");
    }

    #[test]
    fn keys_reach_the_program_through_the_terminal() {
        if !cfg!(unix) {
            return;
        }
        // A raw terminal hands Ctrl+R over as a byte (as it does to dotnet watch).
        let spec = ProcessSpec { program: "sh".into(), args: vec!["-c".into(), "stty raw -echo; head -c 1 | od -An -tx1".into()], ..Default::default() };
        let (sender, receiver) = crossbeam_channel::unbounded();
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = lines.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let _ = sender.send(vec![RESTART]);
        });
        let code = run_in_terminal(&spec, &CancelToken::new(), receiver, move |line| sink.lock().unwrap().push(line.trim().to_string())).unwrap();
        assert_eq!(code, Some(0));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(lines.lock().unwrap().iter().any(|l| l == "12"), "{:?}", lines.lock().unwrap());
    }
}
