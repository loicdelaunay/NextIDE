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

#[cfg(test)]
mod tests {
    use super::*;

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
