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
}
