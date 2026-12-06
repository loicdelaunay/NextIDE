//! Publish profiles (`Properties/PublishProfiles/*.pubxml`): listed, read, written for a new
//! folder profile, and `dotnet publish -p:PublishProfile=<name>` with its output parsed like a
//! build.

use super::build::{self, BuildAction, BuildResult, Diagnostic, OutputKind, Severity};
use super::process::{self, CancelToken};
use super::sdk::DotnetEnv;
use super::Res;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Runtime identifiers offered for a folder profile; "" is portable (framework-dependent, any OS).
pub const RUNTIMES: &[&str] = &["", "win-x64", "win-x86", "win-arm64", "linux-x64", "linux-arm64", "linux-musl-x64", "osx-x64", "osx-arm64"];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Profile {
    /// The file name without `.pubxml`.
    pub name: String,
    pub path: PathBuf,
    pub configuration: String,
    pub framework: String,
    /// Empty: portable.
    pub runtime: String,
    pub self_contained: bool,
    pub single_file: bool,
    pub ready_to_run: bool,
    pub trimmed: bool,
    /// As written in the profile (relative to the project folder, may use `\`).
    pub output: String,
    /// `FileSystem` for folder profiles; others (Azure, FTP, MSDeploy, ZIP…) publish with
    /// `dotnet publish` too but may need credentials NextIDE does not ask for.
    pub method: String,
}

impl Profile {
    /// A folder profile with Visual Studio's defaults.
    pub fn new_folder(name: &str, framework: &str) -> Self {
        let mut profile = Self { name: name.to_string(), configuration: "Release".into(), framework: framework.to_string(), method: "FileSystem".into(), ..Default::default() };
        profile.output = profile.default_output();
        profile
    }

    /// `bin\Release\net10.0\publish\linux-x64\`.
    pub fn default_output(&self) -> String {
        let mut output = format!("bin\\{}\\", if self.configuration.is_empty() { "Release" } else { &self.configuration });
        if !self.framework.is_empty() {
            output.push_str(&format!("{}\\", self.framework));
        }
        output.push_str("publish\\");
        if !self.runtime.is_empty() {
            output.push_str(&format!("{}\\", self.runtime));
        }
        output
    }

    /// The output folder on disk.
    pub fn output_dir(&self, project_dir: &Path) -> PathBuf {
        let relative = self.output.replace('\\', std::path::MAIN_SEPARATOR_STR).replace('/', std::path::MAIN_SEPARATOR_STR);
        let relative = relative.trim_end_matches(std::path::MAIN_SEPARATOR);
        if relative.is_empty() {
            return project_dir.join("bin").join("publish");
        }
        let path = Path::new(relative);
        super::project::normalize(&if path.is_absolute() { path.to_path_buf() } else { project_dir.join(path) })
    }

    pub fn summary(&self) -> String {
        let mut parts = vec![if self.configuration.is_empty() { "Release".to_string() } else { self.configuration.clone() }];
        if !self.framework.is_empty() {
            parts.push(self.framework.clone());
        }
        parts.push(if self.runtime.is_empty() { "portable".to_string() } else { self.runtime.clone() });
        if self.self_contained {
            parts.push("self-contained".into());
        }
        if self.single_file {
            parts.push("single file".into());
        }
        if self.ready_to_run {
            parts.push("ReadyToRun".into());
        }
        if self.trimmed {
            parts.push("trimmed".into());
        }
        if !self.method.is_empty() && self.method != "FileSystem" {
            parts.push(self.method.clone());
        }
        parts.join(" · ")
    }

    /// The `.pubxml` of a folder profile, as Visual Studio writes it.
    pub fn to_pubxml(&self) -> String {
        let flag = |b: bool| if b { "true" } else { "false" };
        let mut lines = vec![
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>".to_string(),
            "<!--".into(),
            "https://go.microsoft.com/fwlink/?LinkID=208121.".into(),
            "-->".into(),
            "<Project>".into(),
            "  <PropertyGroup>".into(),
            format!("    <Configuration>{}</Configuration>", escape(if self.configuration.is_empty() { "Release" } else { &self.configuration })),
            "    <Platform>Any CPU</Platform>".into(),
            format!("    <PublishDir>{}</PublishDir>", escape(&self.output)),
            "    <PublishProtocol>FileSystem</PublishProtocol>".into(),
            "    <_TargetId>Folder</_TargetId>".into(),
        ];
        if !self.framework.is_empty() {
            lines.push(format!("    <TargetFramework>{}</TargetFramework>", escape(&self.framework)));
        }
        if !self.runtime.is_empty() {
            lines.push(format!("    <RuntimeIdentifier>{}</RuntimeIdentifier>", escape(&self.runtime)));
            lines.push(format!("    <SelfContained>{}</SelfContained>", flag(self.self_contained)));
            lines.push(format!("    <PublishSingleFile>{}</PublishSingleFile>", flag(self.single_file)));
            lines.push(format!("    <PublishReadyToRun>{}</PublishReadyToRun>", flag(self.ready_to_run)));
            if self.self_contained {
                lines.push(format!("    <PublishTrimmed>{}</PublishTrimmed>", flag(self.trimmed)));
            }
        }
        lines.push("  </PropertyGroup>".into());
        lines.push("</Project>".into());
        lines.join("\n") + "\n"
    }

    /// The options a runtime-less (portable) profile cannot have are switched off.
    pub fn normalize(&mut self) {
        if self.runtime.is_empty() {
            self.self_contained = false;
            self.single_file = false;
            self.ready_to_run = false;
        }
        if !self.self_contained {
            self.trimmed = false;
        }
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn profiles_dir(project: &Path) -> PathBuf {
    project.parent().unwrap_or(Path::new(".")).join("Properties").join("PublishProfiles")
}

/// Reads a `.pubxml`.
pub fn read_profile(path: &Path) -> Res<Profile> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_profile(&text, path)
}

pub fn parse_profile(text: &str, path: &Path) -> Res<Profile> {
    let document = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: {e}", path.display()))?;
    let value = |name: &str| -> String {
        document
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == name && n.parent().is_some_and(|p| p.tag_name().name() == "PropertyGroup"))
            .filter_map(|n| n.text())
            .map(|t| t.trim().to_string())
            .next_back()
            .unwrap_or_default()
    };
    let flag = |name: &str| value(name).eq_ignore_ascii_case("true");
    let output = [value("PublishDir"), value("PublishUrl")].into_iter().find(|v| !v.is_empty()).unwrap_or_default();
    let method = [value("PublishProtocol"), value("WebPublishMethod")].into_iter().find(|v| !v.is_empty()).unwrap_or_default();
    let name = path.file_name().and_then(|n| n.to_str()).map(|n| n.trim_end_matches(".pubxml").to_string()).unwrap_or_default();
    Ok(Profile {
        name,
        path: path.to_path_buf(),
        configuration: value("Configuration"),
        framework: value("TargetFramework"),
        runtime: value("RuntimeIdentifier"),
        self_contained: flag("SelfContained"),
        single_file: flag("PublishSingleFile"),
        ready_to_run: flag("PublishReadyToRun"),
        trimmed: flag("PublishTrimmed"),
        output,
        method,
    })
}

/// The profiles of a project, sorted by name (unreadable files are skipped).
pub fn list_profiles(project: &Path) -> Vec<Profile> {
    let mut profiles: Vec<Profile> = std::fs::read_dir(profiles_dir(project))
        .map(|entries| entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pubxml"))).filter_map(|p| read_profile(&p).ok()).collect())
        .unwrap_or_default();
    profiles.sort_by_key(|p| p.name.to_lowercase());
    profiles
}

/// Writes a new folder profile; returns its path.
pub fn write_profile(project: &Path, profile: &Profile) -> Res<PathBuf> {
    let name = profile.name.trim();
    if name.is_empty() || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
        return Err("The profile name is empty or has characters a file name cannot have.".into());
    }
    let dir = profiles_dir(project);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.pubxml"));
    std::fs::write(&path, profile.to_pubxml()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

pub fn publish_arguments(project: &Path, profile: &Profile) -> Vec<String> {
    let mut args = build::build_arguments(BuildAction::Publish, project, if profile.configuration.is_empty() { "Release" } else { &profile.configuration }, build::BuildOptions::default());
    // The CLI does not take the configuration from the profile: it is passed above. The
    // framework and runtime are passed too: a multi-targeted project needs them before the
    // profile is imported (NETSDK1129), and restore needs the runtime.
    args.insert(2, format!("-p:PublishProfile={}", profile.name));
    let mut extra = Vec::new();
    if !profile.framework.is_empty() {
        extra.extend(["-f".to_string(), profile.framework.clone()]);
    }
    if !profile.runtime.is_empty() {
        extra.extend(["-r".to_string(), profile.runtime.clone(), "--self-contained".to_string(), profile.self_contained.to_string()]);
    }
    args.splice(5..5, extra);
    args
}

/// `dotnet publish` with a profile (blocking: call from a worker thread).
pub fn run_publish(env: &DotnetEnv, project: &Path, profile: &Profile, cancel: &CancelToken, output: impl Fn(String, OutputKind) + Send + Sync + 'static) -> Res<BuildResult> {
    let started = std::time::Instant::now();
    let args = publish_arguments(project, profile);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let spec = env.dotnet(&refs, project.parent())?;
    let output = Arc::new(output);
    output(spec.display(), OutputKind::Command);
    let diagnostics: Arc<Mutex<Vec<Diagnostic>>> = Default::default();
    let (sink, line_output) = (diagnostics.clone(), output.clone());
    let code = process::run(&spec, cancel, move |line, _| match build::parse_msbuild_line(line) {
        Some(diagnostic) => {
            let kind = if diagnostic.severity == Severity::Error { OutputKind::Error } else { OutputKind::Warning };
            let mut list = sink.lock().unwrap_or_else(|p| p.into_inner());
            if !list.contains(&diagnostic) {
                list.push(diagnostic);
            }
            line_output(line.to_string(), kind);
        }
        None => line_output(line.to_string(), OutputKind::Standard),
    })?;
    let diagnostics = std::mem::take(&mut *diagnostics.lock().unwrap_or_else(|p| p.into_inner()));
    let result = BuildResult { action: BuildAction::Publish, success: code == Some(0), cancelled: code.is_none(), seconds: started.elapsed().as_secs_f32(), diagnostics };
    match code {
        None => output("Publish cancelled.".into(), OutputKind::Info),
        Some(0) => output(format!("Publish ({}) succeeded in {:.1}s — output in {}", profile.name, result.seconds, profile.output_dir(project.parent().unwrap_or(Path::new("."))).display()), OutputKind::Success),
        Some(_) => output(format!("Publish ({}) failed in {:.1}s — {} error(s)", profile.name, result.seconds, result.errors()), OutputKind::Error),
    }
    Ok(result)
}

/// The last profile used per project, kept as JSON in one setting.
pub fn last_profile(json: &str, project: &Path) -> Option<String> {
    serde_json::from_str::<std::collections::HashMap<String, String>>(json).ok()?.get(&project.to_string_lossy().to_string()).cloned()
}

pub fn remember_profile(json: &str, project: &Path, profile: &str) -> String {
    let mut map: std::collections::HashMap<String, String> = serde_json::from_str(json).unwrap_or_default();
    map.insert(project.to_string_lossy().to_string(), profile.to_string());
    serde_json::to_string(&map).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn folder_profiles_round_trip() {
        let dir = TempDir::new();
        let project = dir.file("Api/Api.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\" />");
        let mut profile = Profile::new_folder("LinuxSingle", "net10.0");
        profile.runtime = "linux-x64".into();
        profile.self_contained = true;
        profile.single_file = true;
        profile.trimmed = true;
        profile.output = profile.default_output();
        assert_eq!(profile.output, "bin\\Release\\net10.0\\publish\\linux-x64\\");
        let path = write_profile(&project, &profile).unwrap();
        assert_eq!(path, dir.0.join("Api/Properties/PublishProfiles/LinuxSingle.pubxml"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("<RuntimeIdentifier>linux-x64</RuntimeIdentifier>") && text.contains("<PublishSingleFile>true</PublishSingleFile>") && text.contains("<_TargetId>Folder</_TargetId>"));
        let read = read_profile(&path).unwrap();
        assert_eq!(read, Profile { path: path.clone(), ..profile.clone() });
        assert_eq!(read.output_dir(&dir.0.join("Api")), dir.0.join("Api/bin/Release/net10.0/publish/linux-x64"));
        assert_eq!(read.summary(), "Release · net10.0 · linux-x64 · self-contained · single file · trimmed");

        // Portable: no runtime options.
        let mut portable = Profile::new_folder("Portable", "");
        portable.single_file = true;
        portable.normalize();
        assert!(!portable.single_file);
        assert!(!portable.to_pubxml().contains("RuntimeIdentifier"));
        write_profile(&project, &portable).unwrap();
        assert_eq!(list_profiles(&project).iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["LinuxSingle", "Portable"]);
        assert!(write_profile(&project, &Profile::new_folder("a/b", "")).is_err());
    }

    #[test]
    fn visual_studio_profiles_and_arguments() {
        // A profile written by Visual Studio for Azure (MSDeploy) keeps its method.
        let azure = r#"<?xml version="1.0" encoding="utf-8"?>
<Project ToolsVersion="4.0" xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <PropertyGroup>
    <WebPublishMethod>MSDeploy</WebPublishMethod>
    <LastUsedBuildConfiguration>Release</LastUsedBuildConfiguration>
    <PublishUrl>https://demo.scm.azurewebsites.net</PublishUrl>
  </PropertyGroup>
</Project>"#;
        let profile = parse_profile(azure, Path::new("/s/Properties/PublishProfiles/demo - Web Deploy.pubxml")).unwrap();
        assert_eq!((profile.name.as_str(), profile.method.as_str(), profile.configuration.as_str()), ("demo - Web Deploy", "MSDeploy", ""));
        let args = publish_arguments(Path::new("/s/Api.csproj"), &profile);
        assert_eq!(&args[..5], ["publish", "/s/Api.csproj", "-p:PublishProfile=demo - Web Deploy", "-c", "Release"]);

        let mut linux = Profile::new_folder("Linux", "net10.0");
        linux.runtime = "linux-x64".into();
        linux.self_contained = true;
        let args = publish_arguments(Path::new("/s/Api.csproj"), &linux);
        assert_eq!(&args[..11], ["publish", "/s/Api.csproj", "-p:PublishProfile=Linux", "-c", "Release", "-f", "net10.0", "-r", "linux-x64", "--self-contained", "true"]);

        let json = remember_profile("", Path::new("/s/Api.csproj"), "FolderProfile");
        let json = remember_profile(&json, Path::new("/s/Web.csproj"), "Linux");
        assert_eq!(last_profile(&json, Path::new("/s/Api.csproj")).as_deref(), Some("FolderProfile"));
        assert_eq!(last_profile(&json, Path::new("/s/Other.csproj")), None);
    }
}
