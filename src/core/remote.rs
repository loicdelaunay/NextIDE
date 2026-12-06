//! Remote development, the light way: SSH hosts, WSL distributions and Docker containers are
//! reached through the system's `ssh`, `wsl.exe` and `docker` programs. A target can open a
//! terminal, list a folder, read a file, write it back and run a command; the IDE's editor and
//! terminal do the rest. No server is installed on the target.

use super::process::ProcessSpec;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Ssh,
    Wsl,
    Docker,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Kind::Ssh => "SSH",
            Kind::Wsl => "WSL",
            Kind::Docker => "Docker",
        }
    }
}

/// A machine or container files can be read from and commands run on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Target {
    pub kind: Kind,
    /// SSH: the host (an alias of ~/.ssh/config or a name); WSL: the distribution; Docker:
    /// the container's name or id.
    pub name: String,
    /// SSH only: `user@` and `-p port` when not in the SSH configuration.
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub port: Option<u16>,
}

impl Target {
    pub fn ssh(name: &str) -> Self {
        Self { kind: Kind::Ssh, name: name.to_string(), user: String::new(), port: None }
    }

    /// "ssh: dev-box", "wsl: Ubuntu", "docker: api".
    pub fn label(&self) -> String {
        let name = if self.user.is_empty() { self.name.clone() } else { format!("{}@{}", self.user, self.name) };
        format!("{}: {name}", self.kind.title().to_lowercase())
    }

    /// A stable key (settings, the cache folder of its files).
    pub fn key(&self) -> String {
        let raw = format!("{}-{}{}{}", self.kind.title().to_lowercase(), self.user, if self.user.is_empty() { "" } else { "@" }, self.name);
        raw.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.@".contains(c) { c } else { '_' }).collect()
    }

    fn ssh_destination(&self) -> String {
        if self.user.is_empty() { self.name.clone() } else { format!("{}@{}", self.user, self.name) }
    }

    /// The command line typed in the integrated terminal to reach the target: an interactive
    /// shell in `folder`, or `run` executed there. `quote` quotes for the local shell.
    pub fn terminal_line(&self, folder: Option<&str>, run: Option<&str>, quote: &dyn Fn(&str) -> String) -> String {
        const SHELL: &str = "command -v bash >/dev/null && exec bash -l || exec sh -l";
        match self.kind {
            Kind::Ssh => {
                let port = self.port.map(|p| format!(" -p {p}")).unwrap_or_default();
                let script = match (folder, run) {
                    (Some(folder), Some(run)) => Some(format!("cd {} && {run}", posix_quote(folder))),
                    (Some(folder), None) => Some(format!("cd {} && exec \"$SHELL\" -l", posix_quote(folder))),
                    (None, Some(run)) => Some(run.to_string()),
                    (None, None) => None,
                };
                match script {
                    Some(script) => format!("ssh -t{port} {} {}", quote(&self.ssh_destination()), quote(&script)),
                    None => format!("ssh{port} {}", quote(&self.ssh_destination())),
                }
            }
            Kind::Wsl => {
                let mut line = format!("wsl.exe -d {}", quote(&self.name));
                if let Some(folder) = folder {
                    line.push_str(&format!(" --cd {}", quote(folder)));
                }
                if let Some(run) = run {
                    line.push_str(&format!(" -- sh -c {}", quote(run)));
                }
                line
            }
            Kind::Docker => {
                let workdir = folder.map(|f| format!(" -w {}", quote(f))).unwrap_or_default();
                format!("docker exec -it{workdir} {} sh -c {}", quote(&self.name), quote(run.unwrap_or(SHELL)))
            }
        }
    }

    /// Runs a POSIX shell command line on the target (no terminal: never asks a password).
    pub fn exec(&self, script: &str) -> ProcessSpec {
        match self.kind {
            Kind::Ssh => {
                let mut args = vec!["-o".to_string(), "BatchMode=yes".into(), "-o".into(), "ConnectTimeout=10".into()];
                if let Some(port) = self.port {
                    args.extend(["-p".to_string(), port.to_string()]);
                }
                // ssh joins its arguments into one command line for the remote shell.
                args.extend([self.ssh_destination(), "--".into(), format!("sh -c {}", posix_quote(script))]);
                ProcessSpec { program: "ssh".into(), args, ..Default::default() }
            }
            Kind::Wsl => ProcessSpec { program: "wsl.exe".into(), args: vec!["-d".into(), self.name.clone(), "--".into(), "sh".into(), "-c".into(), script.to_string()], ..Default::default() },
            Kind::Docker => ProcessSpec { program: "docker".into(), args: vec!["exec".into(), "-i".into(), self.name.clone(), "sh".into(), "-c".into(), script.to_string()], ..Default::default() },
        }
    }

    /// Lists a folder: the home folder for `~` or an empty path.
    pub fn list(&self, folder: &str) -> Result<(String, Vec<Entry>), String> {
        let target = if folder.trim().is_empty() || folder == "~" { "$HOME".to_string() } else { posix_quote(folder) };
        // The absolute path first, then one entry per line, folders ending with "/".
        let output = run(&self.exec(&format!("cd {target} && pwd && ls -1Ap")), None)?;
        let mut lines = output.lines();
        let path = lines.next().unwrap_or("").trim().to_string();
        Ok((path, parse_listing(&lines.collect::<Vec<_>>().join("\n"))))
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        run_bytes(&self.exec(&format!("cat {}", posix_quote(path))), None)
    }

    pub fn write(&self, path: &str, content: &[u8]) -> Result<(), String> {
        run(&self.exec(&format!("cat > {}", posix_quote(path))), Some(content)).map(|_| ())
    }
}

/// One entry of a remote folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
}

/// `ls -1Ap` output: folders end with "/"; folders first, then by name.
pub fn parse_listing(output: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = output
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
        .map(|l| match l.strip_suffix('/') {
            Some(name) => Entry { name: name.to_string(), is_dir: true },
            None => Entry { name: l.to_string(), is_dir: false },
        })
        .collect();
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    entries
}

/// Joins a remote folder and a name with "/" (remote paths are POSIX).
pub fn join(folder: &str, name: &str) -> String {
    if folder.ends_with('/') { format!("{folder}{name}") } else { format!("{folder}/{name}") }
}

/// The parent of a remote folder ("/" stays "/").
pub fn parent(folder: &str) -> String {
    let trimmed = folder.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => trimmed[..index].to_string(),
    }
}

/// Single quotes for a POSIX shell: `it's` → `'it'\''s'`.
pub fn posix_quote(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:=@+,~%".contains(c)) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The hosts of an SSH configuration (`Host` lines, without patterns), in order.
pub fn parse_ssh_config(text: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let mut words = line.split_whitespace();
        if !words.next().is_some_and(|w| w.eq_ignore_ascii_case("host")) {
            continue;
        }
        for host in words {
            if host.starts_with('#') {
                break;
            }
            if !host.contains(['*', '?', '!']) && !hosts.iter().any(|h| h == host) {
                hosts.push(host.to_string());
            }
        }
    }
    hosts
}

/// `wsl.exe -l -q` writes UTF-16 (little endian); one distribution per line.
pub fn parse_wsl_list(output: &[u8]) -> Vec<String> {
    let text = if output.len() >= 2 && output.iter().skip(1).step_by(2).take(16).all(|b| *b == 0) {
        let units: Vec<u16> = output.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).to_string()
    };
    text.lines().map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0').to_string()).filter(|l| !l.is_empty()).collect()
}

/// `docker ps --format '{{.Names}}\t{{.Image}}\t{{.Status}}'`: (name, image, status).
pub fn parse_docker_ps(output: &str) -> Vec<(String, String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let name = parts.next()?.trim().to_string();
            (!name.is_empty()).then(|| (name, parts.next().unwrap_or("").trim().to_string(), parts.next().unwrap_or("").trim().to_string()))
        })
        .collect()
}

/// The targets found on this machine: hosts of ~/.ssh/config, WSL distributions (Windows),
/// running Docker containers. Runs programs: call it off the interface thread.
pub fn discover() -> Vec<Target> {
    let mut targets = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from) {
        if let Ok(text) = std::fs::read_to_string(home.join(".ssh").join("config")) {
            targets.extend(parse_ssh_config(&text).iter().map(|h| Target::ssh(h)));
        }
    }
    if cfg!(windows) {
        if let Ok(bytes) = run_bytes(&ProcessSpec { program: "wsl.exe".into(), args: vec!["-l".into(), "-q".into()], ..Default::default() }, None) {
            targets.extend(parse_wsl_list(&bytes).into_iter().map(|name| Target { kind: Kind::Wsl, name, user: String::new(), port: None }));
        }
    }
    let docker = ProcessSpec { program: "docker".into(), args: vec!["ps".into(), "--format".into(), "{{.Names}}\t{{.Image}}\t{{.Status}}".into()], ..Default::default() };
    if let Ok(output) = run(&docker, None) {
        targets.extend(parse_docker_ps(&output).into_iter().map(|(name, _, _)| Target { kind: Kind::Docker, name, user: String::new(), port: None }));
    }
    targets
}

/// Runs a program, optionally feeding `input` to its standard input; its output as text.
pub fn run(spec: &ProcessSpec, input: Option<&[u8]>) -> Result<String, String> {
    run_bytes(spec, input).map(|b| String::from_utf8_lossy(&b).to_string())
}

fn run_bytes(spec: &ProcessSpec, input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let mut command: Command = spec.command();
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("Could not start {}: {e}", spec.program.display()))?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(data).map_err(|e| format!("Could not send the file: {e}"))?;
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let (out, err) = (child.stdout.take(), child.stderr.take());
    // Both pipes are read at once so that a full one never blocks the other.
    let reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut err) = err {
            let _ = err.read_to_end(&mut buffer);
        }
        buffer
    });
    if let Some(mut out) = out {
        let _ = out.read_to_end(&mut stdout);
    }
    stderr.extend(reader.join().unwrap_or_default());
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(stdout)
    } else {
        let message = String::from_utf8_lossy(&stderr).trim().to_string();
        Err(if message.is_empty() { format!("{} exited with code {}", spec.program.display(), status.code().unwrap_or(-1)) } else { message })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::plugins::Quoting;

    #[test]
    fn ssh_config_wsl_and_docker_lists_are_read() {
        let config = "Host dev-box build\n  HostName 10.0.0.2\n  User me\nHost *.internal !bad\nhost pi # the Raspberry\nMatch all\nHost dev-box\n";
        assert_eq!(parse_ssh_config(config), ["dev-box", "build", "pi"]);
        let utf16: Vec<u8> = "Ubuntu-24.04\r\ndocker-desktop\r\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(parse_wsl_list(&utf16), ["Ubuntu-24.04", "docker-desktop"]);
        assert_eq!(parse_wsl_list(b"Debian\n"), ["Debian"]);
        assert_eq!(parse_docker_ps("api\tmyapp:1.0\tUp 3 minutes\ndb\tpostgres:17\tUp 1 hour\n"), [("api".into(), "myapp:1.0".into(), "Up 3 minutes".into()), ("db".into(), "postgres:17".into(), "Up 1 hour".into())]);
    }

    #[test]
    fn listings_and_paths() {
        let entries = parse_listing("b.txt\nsrc/\n.git/\nA.md\n");
        assert_eq!(entries.iter().map(|e| (e.name.as_str(), e.is_dir)).collect::<Vec<_>>(), [(".git", true), ("src", true), ("A.md", false), ("b.txt", false)]);
        assert_eq!((join("/home/me", "a"), join("/", "etc")), ("/home/me/a".to_string(), "/etc".to_string()));
        assert_eq!((parent("/home/me/"), parent("/home"), parent("/")), ("/home".to_string(), "/".to_string(), "/".to_string()));
    }

    #[test]
    fn commands_for_each_kind_quote_their_arguments() {
        let mut ssh = Target::ssh("dev-box");
        let posix = |t: &str| posix_quote(t);
        assert_eq!(ssh.terminal_line(None, None, &posix), "ssh dev-box");
        assert_eq!(ssh.terminal_line(Some("/srv/my app"), None, &posix), r#"ssh -t dev-box 'cd '\''/srv/my app'\'' && exec "$SHELL" -l'"#);
        assert_eq!(ssh.terminal_line(Some("/srv/app"), Some("dotnet build"), &posix), "ssh -t dev-box 'cd /srv/app && dotnet build'");
        // Typed in cmd.exe: double quotes around each argument.
        let cmd = |t: &str| Quoting::Cmd.quote(t);
        assert_eq!(ssh.terminal_line(Some("/srv/app"), Some("make"), &cmd), r#"ssh -t dev-box "cd /srv/app && make""#);
        ssh.user = "me".into();
        ssh.port = Some(2222);
        assert_eq!(ssh.label(), "ssh: me@dev-box");
        let spec = ssh.exec("cat '/a b'");
        assert_eq!(spec.program, PathBuf::from("ssh"));
        assert_eq!(spec.args, ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-p", "2222", "me@dev-box", "--", r"sh -c 'cat '\''/a b'\'''"]);
        let wsl = Target { kind: Kind::Wsl, name: "Ubuntu".into(), user: String::new(), port: None };
        assert_eq!(wsl.terminal_line(Some("/home/me"), Some("ls -la"), &posix), "wsl.exe -d Ubuntu --cd /home/me -- sh -c 'ls -la'");
        assert_eq!(wsl.exec("ls").args, ["-d", "Ubuntu", "--", "sh", "-c", "ls"]);
        let docker = Target { kind: Kind::Docker, name: "api".into(), user: String::new(), port: None };
        assert_eq!(docker.terminal_line(Some("/app"), Some("npm test"), &posix), "docker exec -it -w /app api sh -c 'npm test'");
        assert!(docker.terminal_line(None, None, &posix).starts_with("docker exec -it api sh -c 'command -v bash"));
        assert_eq!(docker.exec("pwd").args, ["exec", "-i", "api", "sh", "-c", "pwd"]);
        assert_eq!(docker.key(), "docker-api");
        assert_eq!(ssh.key(), "ssh-me@dev-box");
        assert_eq!(posix_quote("it's"), r"'it'\''s'");
    }

    #[cfg(unix)]
    #[test]
    fn files_go_through_a_shell_both_ways() {
        // A "docker" that is only `sh -c`: what remains is the remote side.
        let dir = crate::core::db::tests::TempDir::new();
        let fake = dir.file("bin/docker", "#!/bin/sh\nshift 3\nexec \"$@\"\n");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir.file("data/sub/x.txt", "x");
        let target = Target { kind: Kind::Docker, name: "c".into(), user: String::new(), port: None };
        let with_fake = |mut spec: ProcessSpec| {
            spec.program = fake.clone();
            spec
        };
        let folder = dir.0.join("data").to_string_lossy().to_string();
        let output = run(&with_fake(target.exec(&format!("cd {} && pwd && ls -1Ap", posix_quote(&folder)))), None).unwrap();
        assert!(output.contains("sub/"), "{output}");
        let file = join(&folder, "new file.txt");
        run(&with_fake(target.exec(&format!("cat > {}", posix_quote(&file)))), Some(b"hello\n")).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\n");
        assert!(run(&with_fake(target.exec("echo oops >&2; exit 4")), None).unwrap_err().contains("oops"));
    }
}
