//! Helpers to run external programs (system git, git-lfs, editors...) without
//! flashing console windows on Windows.

use anyhow::{bail, Result};
use std::process::Command;

pub fn command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

pub fn git_available() -> bool {
    command("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

pub fn lfs_available() -> bool {
    command("git").args(["lfs", "version"]).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Runs `git <args>` in `cwd` and returns stdout. Errors include stderr.
pub fn git(cwd: &str, args: &[&str]) -> Result<String> {
    let out = command("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let msg = if err.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { err };
        bail!("git {}: {}", args.join(" "), msg);
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Runs git with progress lines (stderr) forwarded to a callback.
pub fn git_with_progress(cwd: &str, args: &[&str], mut progress: impl FnMut(&str)) -> Result<String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = command("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stderr = child.stderr.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let out_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let mut all_err = String::new();
    let mut buf = [0u8; 1024];
    let mut line = String::new();
    loop {
        let n = stderr.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        let chunk = String::from_utf8_lossy(&buf[..n]);
        all_err.push_str(&chunk);
        for ch in chunk.chars() {
            if ch == '\r' || ch == '\n' {
                if !line.trim().is_empty() {
                    progress(line.trim());
                }
                line.clear();
            } else {
                line.push(ch);
            }
        }
    }
    let status = child.wait()?;
    let out = out_thread.join().unwrap_or_default();
    if !status.success() {
        let tail: Vec<&str> = all_err.lines().rev().take(6).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        bail!("git {} failed:\n{}", args.first().unwrap_or(&""), tail.join("\n"));
    }
    Ok(out)
}

/// Splits a user command line (very small shell-like parser honoring quotes).
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for ch in s.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"') | (None, '\'') => {
                quote = Some(ch);
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Launches an external program with `{file}`-style placeholders substituted.
pub fn launch_template(template: &str, cwd: &str, vars: &[(&str, &str)]) -> Result<()> {
    let mut parts = split_args(template);
    if parts.is_empty() {
        bail!("No command configured");
    }
    let mut used_placeholder = false;
    for p in parts.iter_mut() {
        for (k, v) in vars {
            let ph = format!("{{{k}}}");
            if p.contains(&ph) {
                *p = p.replace(&ph, v);
                used_placeholder = true;
            }
        }
    }
    if !used_placeholder {
        if let Some((_, v)) = vars.first() {
            parts.push(v.to_string());
        }
    }
    let prog = parts.remove(0);
    Command::new(prog).args(parts).current_dir(cwd).spawn()?;
    Ok(())
}

/// Opens a system terminal in `cwd`.
pub fn open_terminal(cwd: &str, custom: &str) -> Result<()> {
    if !custom.trim().is_empty() {
        let parts = split_args(&custom.replace("{dir}", cwd));
        let (prog, args) = parts.split_first().ok_or_else(|| anyhow::anyhow!("empty command"))?;
        Command::new(prog).args(args).current_dir(cwd).spawn()?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        if Command::new("wt.exe").args(["-d", cwd]).spawn().is_ok() {
            return Ok(());
        }
        Command::new("cmd.exe").args(["/c", "start", "cmd.exe"]).current_dir(cwd).spawn()?;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").args(["-a", "Terminal", cwd]).spawn()?;
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for t in ["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "alacritty", "kitty", "xterm"] {
            if Command::new(t).current_dir(cwd).spawn().is_ok() {
                return Ok(());
            }
        }
        bail!("No terminal emulator found");
    }
    #[allow(unreachable_code)]
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn split() {
        assert_eq!(super::split_args(r#"code -g "a b" c"#), vec!["code", "-g", "a b", "c"]);
    }
}
