//! Self-update from GitHub releases.
//!
//! The latest release of the repository is compared with the running version; when it is
//! newer, its executable asset is downloaded next to the running one, verified against the
//! SHA-256 digest GitHub publishes, and swapped in. The workspace folder and the database
//! are untouched: they live next to the executable, not inside it.

use super::process::CancelToken;
use super::sdk::{InstallProgress, download_file, http_get_json};
use super::{Res, err};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const REPOSITORY: &str = "loicdelaunay/NextIDE";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Overrides the "latest release" endpoint (mirrors, tests).
pub const ENDPOINT_OVERRIDE: &str = "NEXTIDE_UPDATE_URL";

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    pub name: String,
    pub notes: String,
    pub page: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub sha256: Option<String>,
    /// The day it was published (YYYY-MM-DD).
    pub published: String,
}

/// Name of the release asset for this platform.
pub fn asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("NextIDE-windows-x64.exe"),
        ("linux", "x86_64") => Some("NextIDE-linux-x64"),
        // Apple silicon only: the release has no Intel Mac build.
        ("macos", "aarch64") => Some("NextIDE-macos-arm64"),
        _ => None,
    }
}

fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.trim().trim_start_matches(['v', 'V']).split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>());
    Some((parts.next()?.ok()?, parts.next().unwrap_or(Ok(0)).ok()?, parts.next().unwrap_or(Ok(0)).ok()?))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

/// Reads a GitHub "release" object; `None` when it has no asset for this platform.
pub fn parse_release(release: &Value, asset: &str) -> Option<Release> {
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    if release.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let tag = text(release, "tag_name");
    parse_version(&tag)?;
    let found = release.get("assets")?.as_array()?.iter().find(|a| a.get("name").and_then(Value::as_str) == Some(asset))?;
    Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        name: text(release, "name"),
        notes: text(release, "body"),
        page: text(release, "html_url"),
        asset_url: text(found, "browser_download_url"),
        asset_size: found.get("size").and_then(Value::as_u64).unwrap_or(0),
        sha256: found.get("digest").and_then(Value::as_str).and_then(|d| d.strip_prefix("sha256:")).map(str::to_string),
        published: text(release, "published_at").chars().take(10).collect(),
    })
}

/// Whether the latest release is offered: newer than this version, and than the version the
/// user went back from (`skipped`: it is not offered again, a later one is).
pub fn worth_offering(version: &str, skipped: Option<&str>) -> bool {
    is_newer(version, CURRENT_VERSION) && skipped.is_none_or(|skipped| is_newer(version, skipped))
}

/// Asks GitHub for the latest release; `Ok(None)` when already up to date (or when it is the
/// version the user went back from, `skipped`).
pub fn check(skipped: Option<&str>) -> Res<Option<Release>> {
    let Some(asset) = asset_name() else { return Ok(None) };
    let url = std::env::var(ENDPOINT_OVERRIDE).unwrap_or_else(|_| format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"));
    let json = http_get_json(&url)?;
    Ok(parse_release(&json, asset).filter(|release| worth_offering(&release.version, skipped)))
}

/// The published versions that have an executable for this system, newest first (to go back
/// to an earlier one).
pub fn releases() -> Res<Vec<Release>> {
    let Some(asset) = asset_name() else { return Ok(vec![]) };
    let json = http_get_json(&format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=40"))?;
    Ok(parse_releases(&json, asset))
}

fn parse_releases(json: &Value, asset: &str) -> Vec<Release> {
    let mut list: Vec<Release> = json.as_array().into_iter().flatten().filter_map(|release| parse_release(release, asset)).collect();
    list.sort_by(|a, b| parse_version(&b.version).cmp(&parse_version(&a.version)));
    list
}

/// Going from version `from` to `to`: when it is back to an earlier one, `from` is not offered
/// again by the update check (only a later one); going forward forgets it.
pub fn skipped_after_switch(from: &str, to: &str) -> Option<String> {
    is_newer(from, to).then(|| from.to_string())
}

/// Downloads the release next to `executable`, verifies it and swaps it in. The previous
/// executable is kept as `<name>.old` until the next start (Windows cannot delete a running
/// program, but it can rename it).
pub fn install(release: &Release, executable: &Path, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<()> {
    let staged = sibling(executable, "new");
    let result = (|| {
        let (_, sha256) = download_file(&release.asset_url, &staged, cancel, progress)?;
        progress(InstallProgress::Verifying);
        if let Some(expected) = &release.sha256 {
            if !sha256.eq_ignore_ascii_case(expected) {
                return Err("The downloaded update does not match the checksum published on GitHub. It was discarded.".to_string());
            }
        }
        let size = std::fs::metadata(&staged).map_err(err)?.len();
        if size < 1024 * 1024 || (release.asset_size > 0 && size != release.asset_size) {
            return Err("The downloaded update is incomplete. It was discarded.".to_string());
        }
        swap(&staged, executable)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}

fn sibling(executable: &Path, suffix: &str) -> PathBuf {
    let mut name = executable.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(format!(".{suffix}"));
    executable.with_file_name(name)
}

/// Replaces `executable` with `staged`, keeping the old file as `<name>.old`.
pub fn swap(staged: &Path, executable: &Path) -> Res<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(staged, std::fs::Permissions::from_mode(0o755)).map_err(err)?;
    }
    let old = sibling(executable, "old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(executable, &old).map_err(|e| format!("Could not replace the executable ({e}). Is the folder writable?"))?;
    if let Err(error) = std::fs::rename(staged, executable) {
        let _ = std::fs::rename(&old, executable); // roll back
        return Err(format!("Could not install the update: {error}"));
    }
    Ok(())
}

/// Removes what a previous update left behind. Called at start-up.
pub fn cleanup(executable: &Path) {
    let _ = std::fs::remove_file(sibling(executable, "old"));
    let _ = std::fs::remove_file(sibling(executable, "new"));
}

/// Starts the (updated) executable again with the same arguments.
pub fn restart(executable: &Path, arguments: &[String]) -> Res<()> {
    let mut command = std::process::Command::new(executable);
    command.args(arguments);
    command.spawn().map(|_| ()).map_err(|e| format!("The update is installed but NextIDE could not restart: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;
    use sha2::Digest;
    use std::io::{Read, Write};

    #[test]
    fn going_back_skips_the_version_left() {
        assert_eq!(skipped_after_switch("0.19.5", "0.19.4"), Some("0.19.5".to_string()));
        assert_eq!(skipped_after_switch("0.19.4", "0.19.5"), None, "going forward offers every version again");
        let next = format!("{}.{}.{}", 99, 0, 0);
        assert!(worth_offering(&next, None));
        assert!(!worth_offering(&next, Some(&next)), "the version gone back from is not offered");
        assert!(worth_offering(&next, Some("98.0.0")), "a later one is");
        assert!(!worth_offering(CURRENT_VERSION, None));
        let list = serde_json::json!([
            release_json("0.19.4", "https://x/a", 2_000_000, "sha256:aa"),
            release_json("0.19.5", "https://x/b", 2_000_000, "sha256:bb"),
            release_json("0.18.0", "https://x/c", 2_000_000, "sha256:cc"),
        ]);
        let versions: Vec<String> = parse_releases(&list, "NextIDE-linux-x64").into_iter().map(|r| r.version).collect();
        assert_eq!(versions, ["0.19.5", "0.19.4", "0.18.0"], "newest first");
    }

    #[test]
    fn versions_are_compared_numerically() {
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("0.10.0", "0.9.3"));
        assert!(is_newer("1.0", "0.99.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(is_newer("v1.2.3-beta.1", "1.2.2"));
    }

    fn release_json(version: &str, url: &str, size: u64, digest: &str) -> Value {
        serde_json::json!({
            "tag_name": format!("v{version}"), "name": format!("NextIDE {version}"), "body": "- Faster indexing\n- Debugger", "draft": false,
            "html_url": format!("https://github.com/{REPOSITORY}/releases/tag/v{version}"),
            "assets": [
                { "name": "NextIDE-windows-x64.exe", "browser_download_url": url, "size": size, "digest": format!("sha256:{digest}") },
                { "name": "NextIDE-linux-x64", "browser_download_url": url, "size": size, "digest": format!("sha256:{digest}") },
            ],
        })
    }

    #[test]
    fn github_releases_are_parsed() {
        let json = release_json("0.4.2", "https://example.invalid/NextIDE.exe", 42, "abc123");
        let release = parse_release(&json, "NextIDE-windows-x64.exe").unwrap();
        assert_eq!((release.version.as_str(), release.asset_size, release.sha256.as_deref()), ("0.4.2", 42, Some("abc123")));
        assert!(release.notes.contains("Debugger"));
        assert!(parse_release(&json, "NextIDE-macos-arm64").is_none());
        let mut draft = json.clone();
        draft["draft"] = serde_json::json!(true);
        assert!(parse_release(&draft, "NextIDE-windows-x64.exe").is_none());
    }

    /// Serves `body` once per connection on a local port; returns the base URL.
    fn serve(body: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(4) {
                let mut stream = stream;
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        format!("http://{address}")
    }

    #[test]
    fn an_update_is_downloaded_verified_and_swapped_in() {
        let dir = TempDir::new();
        let executable = dir.file("NextIDE.exe", "old program");
        let new_program = vec![7u8; 2 * 1024 * 1024];
        let digest: String = sha2::Sha256::digest(&new_program).iter().map(|b| format!("{b:02x}")).collect();
        let url = format!("{}/NextIDE.exe", serve(new_program.clone()));

        let mut release = parse_release(&release_json("9.9.9", &url, new_program.len() as u64, &digest), "NextIDE-linux-x64").unwrap();
        install(&release, &executable, &CancelToken::new(), &|_| {}).unwrap();
        assert_eq!(std::fs::read(&executable).unwrap(), new_program);
        assert_eq!(std::fs::read_to_string(dir.0.join("NextIDE.exe.old")).unwrap(), "old program");
        cleanup(&executable);
        assert!(!dir.0.join("NextIDE.exe.old").exists());

        // A corrupted download is rejected and the current executable is left alone.
        release.sha256 = Some("0".repeat(64));
        let error = install(&release, &executable, &CancelToken::new(), &|_| {}).unwrap_err();
        assert!(error.contains("checksum"), "{error}");
        assert_eq!(std::fs::read(&executable).unwrap(), new_program);
        assert!(!dir.0.join("NextIDE.exe.new").exists());
    }
}
