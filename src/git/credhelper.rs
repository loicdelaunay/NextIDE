//! Reuses credentials already known to the system, like git / GitKraken do:
//! the configured git credential helpers (`git credential fill`, e.g. Git
//! Credential Manager) and, on Windows, the Windows Credential Manager vault.

use std::io::Write;
use std::process::Stdio;

/// Splits a remote URL into (protocol, host[:port], path).
fn parts(url: &str) -> Option<(String, String, String)> {
    let u = url::Url::parse(url).ok()?;
    let host = match u.port() {
        Some(p) => format!("{}:{}", u.host_str()?, p),
        None => u.host_str()?.to_string(),
    };
    Some((u.scheme().to_string(), host, u.path().trim_start_matches('/').to_string()))
}

/// Asks the git credential helpers configured for the user (`git credential fill`).
/// `interactive` allows helpers such as Git Credential Manager to show their own UI.
pub fn git_fill(url: &str, username: Option<&str>, interactive: bool) -> Option<(String, String)> {
    let (proto, host, path) = parts(url)?;
    let mut input = format!("protocol={proto}\nhost={host}\n");
    if !path.is_empty() {
        input.push_str(&format!("path={path}\n"));
    }
    if let Some(u) = username.filter(|u| !u.is_empty()) {
        input.push_str(&format!("username={u}\n"));
    }
    input.push('\n');
    let mut cmd = super::cli::command("git");
    cmd.args(["credential", "fill"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if !interactive {
        cmd.env("GCM_INTERACTIVE", "never").env("GIT_ASKPASS", "").env("SSH_ASKPASS", "");
    }
    let mut child = cmd.spawn().ok()?;
    child.stdin.take()?.write_all(input.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut user = None;
    let mut pass = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("username=") {
            user = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("password=") {
            pass = Some(v.to_string());
        }
    }
    match (user, pass) {
        (Some(u), Some(p)) if !p.is_empty() => Some((u, p)),
        (None, Some(p)) if !p.is_empty() => Some((username.unwrap_or("git").to_string(), p)),
        _ => None,
    }
}

/// Tells the credential helpers whether the credentials worked (`approve` / `reject`).
pub fn git_report(url: &str, username: &str, password: &str, ok: bool) {
    let Some((proto, host, path)) = parts(url) else { return };
    let input = format!("protocol={proto}\nhost={host}\npath={path}\nusername={username}\npassword={password}\n\n");
    if let Ok(mut child) = super::cli::command("git")
        .args(["credential", if ok { "approve" } else { "reject" }])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(input.as_bytes());
        }
        let _ = child.wait();
    }
}

/// Reads `git:<protocol>://<host>` entries stored in the Windows Credential Manager
/// (written by Git Credential Manager, git-credential-wincred, GitKraken...).
#[cfg(windows)]
pub fn windows_vault(url: &str) -> Option<(String, String)> {
    use windows_sys::Win32::Security::Credentials::{CredEnumerateW, CredFree, CREDENTIALW};
    let (proto, host, _) = parts(url)?;
    let wide = |p: *const u16| -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        unsafe {
            while *p.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        }
    };
    let filter: Vec<u16> = "git:*".encode_utf16().chain(std::iter::once(0)).collect();
    let mut count = 0u32;
    let mut creds: *mut *mut CREDENTIALW = std::ptr::null_mut();
    let ok = unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut creds) };
    if ok == 0 || creds.is_null() {
        return None;
    }
    let mut best: Option<(u8, String, String)> = None;
    for i in 0..count as usize {
        let c = unsafe { &**creds.add(i) };
        let target = wide(c.TargetName).to_lowercase();
        let want_exact = format!("git:{proto}://{}", host.to_lowercase());
        let score = if target == want_exact {
            3
        } else if target.starts_with(&want_exact) || target.contains(&format!("@{}", host.to_lowercase())) {
            2
        } else if target.contains(&format!("//{}", host.to_lowercase())) {
            1
        } else {
            0
        };
        if score == 0 || best.as_ref().map(|b| b.0 >= score).unwrap_or(false) {
            continue;
        }
        // A credential without a secret has no blob (a null pointer, which no slice may hold).
        if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
            continue;
        }
        // SAFETY: the blob of a credential CredEnumerateW returned, of its stated size.
        let blob = unsafe { std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize) };
        // Git Credential Manager stores UTF-8, git-credential-wincred stores UTF-16
        let looks_utf16 = blob.len() >= 2 && blob.len() % 2 == 0 && blob.iter().skip(1).step_by(2).all(|b| *b == 0);
        let pass = if looks_utf16 {
            let w: Vec<u16> = blob.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&w)
        } else {
            String::from_utf8_lossy(blob).into_owned()
        };
        let user = wide(c.UserName);
        if !pass.is_empty() {
            best = Some((score, user, pass));
        }
    }
    unsafe { CredFree(creds as *const _) };
    best.map(|(_, u, p)| (if u.is_empty() { "git".into() } else { u }, p))
}

#[cfg(not(windows))]
pub fn windows_vault(_url: &str) -> Option<(String, String)> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn url_parts() {
        let (p, h, path) = super::parts("http://192.168.1.215:30010/loicd/OhMyGatcha2.git").unwrap();
        assert_eq!((p.as_str(), h.as_str(), path.as_str()), ("http", "192.168.1.215:30010", "loicd/OhMyGatcha2.git"));
    }
}
