//! nuget.org search plus package add/remove through the dotnet CLI.

use super::process::{self, CancelToken};
use super::sdk::{DotnetEnv, http_get_json};
use super::Res;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub id: String,
    pub version: String,
    pub description: String,
    pub authors: String,
    pub downloads: u64,
    pub verified: bool,
}

impl Package {
    pub fn downloads_display(&self) -> String {
        match self.downloads {
            n if n >= 1_000_000_000 => format!("{:.1}B", n as f64 / 1e9),
            n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
            n if n >= 1_000 => format!("{:.1}K", n as f64 / 1e3),
            n => n.to_string(),
        }
    }
}

fn search_endpoint() -> Res<String> {
    static ENDPOINT: OnceLock<String> = OnceLock::new();
    if let Some(endpoint) = ENDPOINT.get() {
        return Ok(endpoint.clone());
    }
    let index = http_get_json("https://api.nuget.org/v3/index.json")?;
    let endpoint = index
        .get("resources")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .find(|r| r.get("@type").and_then(|t| t.as_str()).map(|t| t.starts_with("SearchQueryService")).unwrap_or(false))
        .and_then(|r| r.get("@id").and_then(|i| i.as_str()))
        .ok_or("nuget.org did not advertise a search endpoint.")?
        .to_string();
    Ok(ENDPOINT.get_or_init(|| endpoint).clone())
}

fn url_encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// Searches nuget.org (blocking).
pub fn search(query: &str, prerelease: bool, take: usize) -> Res<Vec<Package>> {
    let url = format!("{}?q={}&take={take}&prerelease={prerelease}&semVerLevel=2.0.0", search_endpoint()?, url_encode(query));
    Ok(parse_search(&http_get_json(&url)?))
}

pub fn parse_search(root: &serde_json::Value) -> Vec<Package> {
    let text = |v: &serde_json::Value, key: &str| v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string();
    root.get("data")
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
        .map(|item| Package {
            id: text(item, "id"),
            version: text(item, "version"),
            description: text(item, "description"),
            authors: match item.get("authors") {
                Some(serde_json::Value::Array(list)) => list.iter().filter_map(|a| a.as_str()).collect::<Vec<_>>().join(", "),
                Some(serde_json::Value::String(s)) => s.clone(),
                _ => String::new(),
            },
            downloads: item.get("totalDownloads").and_then(|d| d.as_u64()).unwrap_or(0),
            verified: item.get("verified").and_then(|v| v.as_bool()).unwrap_or(false),
        })
        .collect()
}

pub fn add_package(env: &DotnetEnv, project: &Path, id: &str, version: Option<&str>, cancel: &CancelToken, output: impl Fn(&str, bool) + Send + Sync + 'static) -> Res<Option<i32>> {
    let project_text = project.to_string_lossy().to_string();
    let mut args = vec!["add", project_text.as_str(), "package", id];
    if let Some(version) = version {
        args.extend(["--version", version]);
    }
    process::run(&env.dotnet(&args, project.parent())?, cancel, output)
}

pub fn remove_package(env: &DotnetEnv, project: &Path, id: &str, cancel: &CancelToken, output: impl Fn(&str, bool) + Send + Sync + 'static) -> Res<Option<i32>> {
    let project_text = project.to_string_lossy().to_string();
    process::run(&env.dotnet(&["remove", &project_text, "package", id], project.parent())?, cancel, output)
}

/// Adds and removes project references of a .NET project (`dotnet add/remove reference`).
pub fn set_references(env: &DotnetEnv, project: &Path, add: &[std::path::PathBuf], remove: &[std::path::PathBuf], cancel: &CancelToken, output: impl Fn(&str, bool) + Send + Sync + Clone + 'static) -> Res<()> {
    let project_text = project.to_string_lossy().to_string();
    for (verb, list) in [("add", add), ("remove", remove)] {
        if list.is_empty() {
            continue;
        }
        let paths: Vec<String> = list.iter().map(|p| p.to_string_lossy().to_string()).collect();
        let mut args = vec![verb, project_text.as_str(), "reference"];
        args.extend(paths.iter().map(String::as_str));
        match process::run(&env.dotnet(&args, project.parent())?, cancel, output.clone())? {
            Some(0) => {}
            Some(code) => return Err(format!("dotnet {verb} reference exited with code {code}.")),
            None => return Err("Cancelled.".into()),
        }
    }
    Ok(())
}

// ------------------------------------------------------------------- updates

/// Compares two NuGet versions (`1.2.10` > `1.2.9`, `2.0.0` > `2.0.0-rc.1`).
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn split(version: &str) -> (Vec<u64>, Option<&str>) {
        let version = version.split('+').next().unwrap_or(version);
        let (core, pre) = match version.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (version, None),
        };
        let mut numbers: Vec<u64> = core.split('.').map(|p| p.parse().unwrap_or(0)).collect();
        while numbers.len() < 4 {
            numbers.push(0);
        }
        (numbers, pre)
    }
    let (a_core, a_pre) = split(a);
    let (b_core, b_pre) = split(b);
    a_core.cmp(&b_core).then_with(|| match (a_pre, b_pre) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        // SemVer: dot-separated identifiers, numeric ones compared as numbers and before text.
        (Some(x), Some(y)) => {
            let mut left = x.split('.');
            let mut right = y.split('.');
            loop {
                match (left.next(), right.next()) {
                    (None, None) => break std::cmp::Ordering::Equal,
                    (None, Some(_)) => break std::cmp::Ordering::Less,
                    (Some(_), None) => break std::cmp::Ordering::Greater,
                    (Some(l), Some(r)) => {
                        let order = match (l.parse::<u64>(), r.parse::<u64>()) {
                            (Ok(l), Ok(r)) => l.cmp(&r),
                            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                            (Err(_), Err(_)) => l.to_ascii_lowercase().cmp(&r.to_ascii_lowercase()),
                        };
                        if order != std::cmp::Ordering::Equal {
                            break order;
                        }
                    }
                }
            }
        }
    })
}

/// The version to propose for `current`: the newest stable one, or the newest prerelease
/// when the project already uses a prerelease. `None` when up to date.
pub fn pick_update(current: &str, published: &[String]) -> Option<String> {
    let allow_prerelease = current.contains('-');
    published
        .iter()
        .filter(|v| allow_prerelease || !v.contains('-'))
        .max_by(|a, b| compare_versions(a, b))
        .filter(|latest| compare_versions(latest, current) == std::cmp::Ordering::Greater)
        .cloned()
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackageUpdate {
    pub id: String,
    pub current: String,
    pub latest: String,
}

/// Every published version of a package (nuget.org flat container).
pub fn published_versions(id: &str) -> Res<Vec<String>> {
    let index = http_get_json(&format!("https://api.nuget.org/v3-flatcontainer/{}/index.json", id.to_lowercase()))?;
    Ok(index.get("versions").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect())
}

/// Looks up newer versions for the given `(id, current version)` pairs, a few at a time.
pub fn check_updates(packages: &[(String, String)]) -> Vec<PackageUpdate> {
    let mut unique: Vec<(String, String)> = Vec::new();
    for (id, version) in packages {
        if !version.is_empty() && !version.contains('$') && !version.contains('[') && !version.contains('*') && !unique.iter().any(|(i, v)| i.eq_ignore_ascii_case(id) && v == version) {
            unique.push((id.clone(), version.clone()));
        }
    }
    let mut updates = Vec::new();
    for chunk in unique.chunks(8) {
        let found: Vec<Option<PackageUpdate>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|(id, current)| {
                    scope.spawn(move || {
                        let versions = published_versions(id).ok()?;
                        Some(PackageUpdate { id: id.clone(), current: current.clone(), latest: pick_update(current, &versions)? })
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        updates.extend(found.into_iter().flatten());
    }
    updates.sort_by(|a, b| a.id.to_lowercase().cmp(&b.id.to_lowercase()));
    updates
}

/// Whether the packages of a .NET project are restored and ready (`obj/project.assets.json`
/// written by the last restore, every package extracted in the packages folder).
#[derive(Debug, Clone, PartialEq)]
pub struct RestoreCheck {
    pub project: std::path::PathBuf,
    pub name: String,
    pub state: RestoreState,
    /// Packages (direct and transitive) the restore resolved.
    pub packages: usize,
    /// "Id 1.2.3" of the packages whose folder is missing or incomplete.
    pub missing: Vec<String>,
    /// Errors and warnings the restore recorded (NU1101 unknown package…).
    pub messages: Vec<String>,
    /// The packages folder the restore used, when it is not the workspace's (restored by
    /// another IDE or the command line outside NextIDE).
    pub other_folder: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreState {
    /// Everything is there.
    Ready,
    /// Never restored (no assets file).
    NotRestored,
    /// The project file changed since the last restore.
    Outdated,
    /// Restored, but packages are missing or the restore reported errors.
    Problems,
}

impl RestoreCheck {
    pub fn summary(&self) -> String {
        match self.state {
            RestoreState::Ready => format!("{} package{} ready", self.packages, if self.packages == 1 { "" } else { "s" }),
            RestoreState::NotRestored => "Not restored yet".into(),
            RestoreState::Outdated => "Changed since the last restore".into(),
            RestoreState::Problems if !self.missing.is_empty() => format!("{} of {} packages missing", self.missing.len(), self.packages),
            RestoreState::Problems => format!("{} problem{} reported by the restore", self.messages.len(), if self.messages.len() == 1 { "" } else { "s" }),
        }
    }
}

/// Checks the restore of one project (file reads only: call it from a worker thread).
/// `packages_folder` is the IDE's NuGet folder (workspace/packages/nuget).
pub fn check_restore(project: &std::path::Path, packages_folder: &std::path::Path) -> RestoreCheck {
    let name = project.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let dir = project.parent().unwrap_or(std::path::Path::new("."));
    let assets = dir.join("obj").join("project.assets.json");
    let mut check = RestoreCheck { project: project.to_path_buf(), name, state: RestoreState::Ready, packages: 0, missing: Vec::new(), messages: Vec::new(), other_folder: None };
    let Ok(text) = std::fs::read_to_string(&assets) else {
        check.state = RestoreState::NotRestored;
        return check;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        check.state = RestoreState::NotRestored;
        return check;
    };
    let folder = json.get("packageFolders").and_then(|f| f.as_object()).and_then(|f| f.keys().next().cloned()).map(std::path::PathBuf::from).unwrap_or_else(|| packages_folder.to_path_buf());
    let same = |a: &std::path::Path, b: &std::path::Path| super::paths::same_path(&a.components().collect::<std::path::PathBuf>(), &b.components().collect::<std::path::PathBuf>());
    if !same(&folder, packages_folder) {
        check.other_folder = Some(folder.clone());
    }
    for (key, library) in json.get("libraries").and_then(|l| l.as_object()).into_iter().flatten() {
        if library.get("type").and_then(|t| t.as_str()) != Some("package") {
            continue;
        }
        check.packages += 1;
        let path = library.get("path").and_then(|p| p.as_str()).map(str::to_string).unwrap_or_else(|| key.to_lowercase());
        // `.nupkg.metadata` (or the `.sha512` of older versions) is written last, once a
        // package is fully extracted.
        let extracted = folder.join(&path);
        let complete = extracted.join(".nupkg.metadata").is_file()
            || std::fs::read_dir(&extracted).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".nupkg.sha512"));
        if !complete {
            check.missing.push(key.replace('/', " "));
        }
    }
    for log in json.get("logs").and_then(|l| l.as_array()).into_iter().flatten() {
        let level = log.get("level").and_then(|l| l.as_str()).unwrap_or("");
        if level.eq_ignore_ascii_case("error") || level.eq_ignore_ascii_case("warning") {
            let code = log.get("code").and_then(|c| c.as_str()).unwrap_or("");
            let message = log.get("message").and_then(|m| m.as_str()).unwrap_or("").lines().next().unwrap_or("");
            check.messages.push(format!("{level} {code}: {message}"));
        }
    }
    let changed = |file: &std::path::Path| -> bool {
        let (Ok(a), Ok(b)) = (std::fs::metadata(file).and_then(|m| m.modified()), std::fs::metadata(&assets).and_then(|m| m.modified())) else { return false };
        a > b
    };
    let errors = check.messages.iter().any(|m| m.to_ascii_lowercase().starts_with("error"));
    check.state = if !check.missing.is_empty() || errors {
        RestoreState::Problems
    } else if changed(project) {
        RestoreState::Outdated
    } else {
        RestoreState::Ready
    };
    check
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_like_nuget() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("1.2.10", "1.2.9"), Greater);
        assert_eq!(compare_versions("2.0.0", "2.0.0-rc.1"), Greater);
        assert_eq!(compare_versions("2.0", "2.0.0"), Equal);
        assert_eq!(compare_versions("10.0.0-preview.2", "10.0.0-preview.10"), Less);
        assert_eq!(compare_versions("1.0.0-rc.1", "1.0.0-beta.9"), Greater);
        assert_eq!(compare_versions("1.0.0-alpha", "1.0.0-alpha.1"), Less);
        let published: Vec<String> = ["3.18.0", "3.19.0", "3.19.1", "4.0.0-beta.1"].map(String::from).to_vec();
        assert_eq!(pick_update("3.19.0", &published).as_deref(), Some("3.19.1"));
        assert_eq!(pick_update("3.19.1", &published), None);
        assert_eq!(pick_update("4.0.0-alpha", &published).as_deref(), Some("4.0.0-beta.1"));
    }

    #[test]
    fn search_results_are_parsed() {
        let json = serde_json::json!({ "totalHits": 2, "data": [
            { "id": "Newtonsoft.Json", "version": "13.0.4", "description": "Json.NET", "authors": ["James Newton-King"], "totalDownloads": 6_500_000_000u64, "verified": true },
            { "id": "Tiny", "version": "0.1.0-beta", "authors": "someone", "totalDownloads": 1234 },
        ]});
        let packages = parse_search(&json);
        assert_eq!(packages.len(), 2);
        assert_eq!((packages[0].id.as_str(), packages[0].authors.as_str(), packages[0].verified), ("Newtonsoft.Json", "James Newton-King", true));
        assert_eq!(packages[0].downloads_display(), "6.5B");
        assert_eq!(packages[1].downloads_display(), "1.2K");
        assert_eq!(url_encode("entity framework+core"), "entity%20framework%2Bcore");
    }

    #[test]
    fn restores_are_checked_against_the_packages_folder() {
        let dir = std::env::temp_dir().join(format!("nextide-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let packages = dir.join("packages");
        let project = dir.join("App").join("App.csproj");
        std::fs::create_dir_all(project.parent().unwrap().join("obj")).unwrap();
        std::fs::write(&project, "<Project Sdk=\"Microsoft.NET.Sdk\" />").unwrap();
        assert_eq!(check_restore(&project, &packages).state, RestoreState::NotRestored);

        std::fs::create_dir_all(packages.join("serilog/4.0.0")).unwrap();
        std::fs::write(packages.join("serilog/4.0.0/.nupkg.metadata"), "{}").unwrap();
        let assets = serde_json::json!({
            "packageFolders": { (packages.to_string_lossy().to_string()): {} },
            "libraries": {
                "Serilog/4.0.0": { "type": "package", "path": "serilog/4.0.0" },
                "Newtonsoft.Json/13.0.3": { "type": "package", "path": "newtonsoft.json/13.0.3" },
                "Lib/1.0.0": { "type": "project", "path": "../Lib/Lib.csproj" },
            },
            "logs": [{ "code": "NU1603", "level": "Warning", "message": "Approximate best match" }],
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(project.parent().unwrap().join("obj/project.assets.json"), assets.to_string()).unwrap();
        let check = check_restore(&project, &packages);
        assert_eq!((check.state, check.packages, check.missing.clone()), (RestoreState::Problems, 2, vec!["Newtonsoft.Json 13.0.3".to_string()]));
        assert_eq!(check.messages, vec!["Warning NU1603: Approximate best match".to_string()]);
        assert!(check.other_folder.is_none());

        std::fs::create_dir_all(packages.join("newtonsoft.json/13.0.3")).unwrap();
        assert_eq!(check_restore(&project, &packages).missing.len(), 1, "a folder being extracted is not ready");
        std::fs::write(packages.join("newtonsoft.json/13.0.3/newtonsoft.json.13.0.3.nupkg.sha512"), "x").unwrap();
        let ready = check_restore(&project, &packages);
        assert_eq!(ready.state, RestoreState::Ready);
        assert_eq!(ready.summary(), "2 packages ready");
        assert!(check_restore(&project, &dir.join("elsewhere")).other_folder.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
