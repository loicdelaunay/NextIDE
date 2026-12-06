//! User secrets (`dotnet user-secrets`): the `UserSecretsId` of a project file and where its
//! `secrets.json` lives — outside the repository, in the user's profile, exactly where
//! `Microsoft.Extensions.Configuration.UserSecrets` reads it.

use std::path::{Path, PathBuf};

/// The `<UserSecretsId>` of a project file's text.
pub fn secrets_id(project_text: &str) -> Option<String> {
    let document = roxmltree::Document::parse(project_text).ok()?;
    document
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "UserSecretsId")
        .filter_map(|n| n.text().map(|t| t.trim().to_string()))
        .find(|t| !t.is_empty())
}

/// The folder holding every project's secrets: `%APPDATA%\Microsoft\UserSecrets` on Windows,
/// `~/.microsoft/usersecrets` elsewhere (APPDATA wins when set, as in .NET's PathHelper).
pub fn root(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(app_data) = var("APPDATA").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(app_data).join("Microsoft").join("UserSecrets"));
    }
    var("HOME").filter(|v| !v.is_empty()).map(|home| PathBuf::from(home).join(".microsoft").join("usersecrets"))
}

/// The process's own root (what `dotnet user-secrets` and the app use: the IDE does not
/// redirect HOME or APPDATA for its child processes).
pub fn system_root() -> Option<PathBuf> {
    root(|name| std::env::var(name).ok()).or_else(|| directories::BaseDirs::new().map(|d| if cfg!(windows) { d.config_dir().join("Microsoft").join("UserSecrets") } else { d.home_dir().join(".microsoft").join("usersecrets") }))
}

pub fn secrets_file(root: &Path, id: &str) -> PathBuf {
    root.join(id).join("secrets.json")
}

/// A file of the user secrets store (shown with a note that it is not in the repository).
pub fn is_secrets_file(path: &Path) -> bool {
    system_root().is_some_and(|root| path.starts_with(&root)) && path.file_name().is_some_and(|n| n == "secrets.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_and_location() {
        let project = r#"<Project Sdk="Microsoft.NET.Sdk.Web">
  <PropertyGroup>
    <TargetFramework>net10.0</TargetFramework>
    <UserSecretsId>aspnet-Api-1b2c3d4e</UserSecretsId>
  </PropertyGroup>
</Project>"#;
        assert_eq!(secrets_id(project).as_deref(), Some("aspnet-Api-1b2c3d4e"));
        assert_eq!(secrets_id("<Project><PropertyGroup><UserSecretsId> </UserSecretsId></PropertyGroup></Project>"), None);
        assert_eq!(secrets_id("not xml"), None);

        let unix = root(|name| (name == "HOME").then(|| "/home/ann".to_string())).unwrap();
        assert_eq!(secrets_file(&unix, "abc"), PathBuf::from("/home/ann/.microsoft/usersecrets/abc/secrets.json"));
        let windows = root(|name| match name {
            "APPDATA" => Some(r"C:\Users\ann\AppData\Roaming".to_string()),
            "HOME" => Some("/ignored".to_string()),
            _ => None,
        })
        .unwrap();
        assert!(windows.starts_with(r"C:\Users\ann\AppData\Roaming") && windows.ends_with("UserSecrets"));
        assert_eq!(root(|_| None), None);
    }
}
