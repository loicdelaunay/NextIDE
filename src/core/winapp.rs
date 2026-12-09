//! Packaged Windows apps (.NET MAUI and WinUI 3, MSIX). Such an app cannot start from its .exe
//! (it stops at once with 0xC000027B: it has no package identity). As Visual Studio does, the
//! build's layout is registered with Windows (`Add-AppxPackage -Register AppxManifest.xml`,
//! which needs Windows' developer mode), the app is started by its id (package family name and
//! application id), and its process is followed (to stop it, or to attach the debugger).
//! Unpackaged apps (`<WindowsPackageType>None</WindowsPackageType>`) start from their .exe.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A Windows target framework (`net9.0-windows10.0.19041.0`) of a MAUI or WinUI project
/// packaged as MSIX (the default for both).
pub fn is_packaged(project_text: &str, framework: &str) -> bool {
    if !framework.to_ascii_lowercase().contains("-windows") {
        return false;
    }
    static USES: OnceLock<regex::Regex> = OnceLock::new();
    static UNPACKAGED: OnceLock<regex::Regex> = OnceLock::new();
    let uses = USES.get_or_init(|| regex::Regex::new(r"(?is)<\s*(UseMaui|UseWinUI)\s*>\s*true\s*<").unwrap());
    let unpackaged = UNPACKAGED.get_or_init(|| regex::Regex::new(r"(?is)<\s*WindowsPackageType\s*>\s*None\s*<").unwrap());
    uses.is_match(project_text) && !unpackaged.is_match(project_text)
}

/// The Windows framework a run of this project starts, when the app is packaged (MSIX). Only
/// on Windows: elsewhere a Windows framework does not build.
pub fn packaged_framework(project: &super::project::Project, framework: Option<&str>) -> Option<String> {
    if !cfg!(windows) || !project.is_dotnet() {
        return None;
    }
    let framework = framework.map(str::to_string).or_else(|| project.default_run_framework()).or_else(|| project.target_frameworks.first().cloned())?;
    let text = std::fs::read_to_string(&project.path).ok()?;
    is_packaged(&text, &framework).then_some(framework)
}

/// What the manifest names: the package, the application and its executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub app_id: String,
    pub executable: String,
}

/// The identity of an `AppxManifest.xml`.
pub fn manifest_identity(xml: &str) -> Option<Identity> {
    static IDENTITY: OnceLock<regex::Regex> = OnceLock::new();
    static APPLICATION: OnceLock<regex::Regex> = OnceLock::new();
    let identity = IDENTITY.get_or_init(|| regex::Regex::new(r#"(?s)<Identity\b[^>]*?\bName\s*=\s*"([^"]+)""#).unwrap());
    let application = APPLICATION.get_or_init(|| regex::Regex::new(r#"(?s)<Application\b([^>]*)>"#).unwrap());
    let name = identity.captures(xml)?.get(1)?.as_str().to_string();
    let attributes = application.captures(xml)?.get(1)?.as_str().to_string();
    let attribute = |key: &str| regex::Regex::new(&format!(r#"\b{key}\s*=\s*"([^"]+)""#)).ok()?.captures(&attributes)?.get(1).map(|m| m.as_str().to_string());
    Some(Identity { name, app_id: attribute("Id")?, executable: attribute("Executable")? })
}

/// The `AppxManifest.xml` the build wrote under `bin/<configuration>/<framework>/`, or
/// `bin/<platform>/<configuration>/<framework>/` (a WinUI project built for x64): the most
/// recent when there are several runtimes or platforms.
pub fn find_manifest(project_dir: &Path, configuration: &str, framework: &str) -> Option<PathBuf> {
    let bin = project_dir.join("bin");
    let platforms = std::fs::read_dir(&bin).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir());
    let roots = std::iter::once(bin.clone()).chain(platforms).map(|dir| (dir.join(configuration).join(framework), 0));
    let mut found: Vec<PathBuf> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if path.is_dir() && depth < 3 && name != "apppackages" {
                stack.push((path, depth + 1));
            } else if name == "appxmanifest.xml" {
                found.push(path);
            }
        }
    }
    found.into_iter().max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// The PowerShell that registers the layout, starts the app and prints `PID=<id>` once its
/// process is up. A package of the same name installed from elsewhere (another folder, a
/// higher version) is removed first, as Visual Studio does.
pub fn launch_script(manifest: &Path, identity: &Identity) -> String {
    let quote = |text: &str| text.replace('\'', "''");
    let dir = manifest.parent().unwrap_or(Path::new("."));
    let executable = dir.join(&identity.executable);
    let stem = Path::new(&identity.executable).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let (manifest, name, app, exe, stem) = (quote(&manifest.to_string_lossy()), quote(&identity.name), quote(&identity.app_id), quote(&executable.to_string_lossy()), quote(&stem));
    [
        "$ErrorActionPreference = 'Stop'".to_string(),
        "$ProgressPreference = 'SilentlyContinue'".to_string(),
        format!("try {{ Add-AppxPackage -Register '{manifest}' -ForceApplicationShutdown }}"),
        "catch {".to_string(),
        "    if (\"$_\" -notmatch '0x80073CFB|0x80073D06|0x80073CF3|0x80073CF9') { throw }".to_string(),
        format!("    Get-AppxPackage -Name '{name}' | Remove-AppxPackage"),
        format!("    Add-AppxPackage -Register '{manifest}' -ForceApplicationShutdown"),
        "}".to_string(),
        format!("$family = (Get-AppxPackage -Name '{name}' | Select-Object -First 1).PackageFamilyName"),
        "$start = (Get-Date).AddSeconds(-2)".to_string(),
        format!("Start-Process \"shell:AppsFolder\\$family!{app}\""),
        "for ($i = 0; $i -lt 150; $i++) {".to_string(),
        format!("    $all = @(Get-Process -Name '{stem}' -ErrorAction SilentlyContinue)"),
        format!("    $p = $all | Where-Object {{ $_.Path -eq '{exe}' }} | Select-Object -First 1"),
        "    if (-not $p) { $p = $all | Where-Object { $_.StartTime -ge $start } | Sort-Object StartTime -Descending | Select-Object -First 1 }".to_string(),
        "    if ($p) { \"PID=$($p.Id)\"; exit 0 }".to_string(),
        "    Start-Sleep -Milliseconds 200".to_string(),
        "}".to_string(),
        "Write-Error 'The app started but its process was not found.'".to_string(),
    ]
    .join("\n")
        + "\n"
}

/// The arguments of `powershell.exe` that run a script: encoded, so that no quote of the script
/// goes through the command line.
pub fn powershell_args(script: &str) -> Vec<String> {
    use base64::Engine as _;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"].into_iter().map(String::from).chain([base64::engine::general_purpose::STANDARD.encode(utf16)]).collect()
}

/// The process id the launch script printed.
pub fn parse_pid(output: &str) -> Option<u32> {
    output.lines().find_map(|line| line.trim().strip_prefix("PID=")?.trim().parse().ok())
}

/// The registration failed because Windows' developer mode is off.
pub fn needs_developer_mode(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("0x80073cff") || error.contains("developer mode") || error.contains("mode développeur") || error.contains("developer license")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAUI: &str = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFrameworks>net10.0-android;net10.0-ios</TargetFrameworks>
    <TargetFrameworks Condition="$([MSBuild]::IsOSPlatform('windows'))">$(TargetFrameworks);net10.0-windows10.0.19041.0</TargetFrameworks>
    <UseMaui>true</UseMaui>
  </PropertyGroup>
</Project>"#;

    #[test]
    fn packaged_projects_are_told_apart() {
        assert!(is_packaged(MAUI, "net10.0-windows10.0.19041.0"));
        assert!(!is_packaged(MAUI, "net10.0-android"), "only the Windows target");
        let unpackaged = MAUI.replace("<UseMaui>true</UseMaui>", "<UseMaui>true</UseMaui>\n    <WindowsPackageType>None</WindowsPackageType>");
        assert!(!is_packaged(&unpackaged, "net10.0-windows10.0.19041.0"), "unpackaged: the .exe starts");
        let winui = "<Project><PropertyGroup><UseWinUI>true</UseWinUI><TargetFramework>net8.0-windows10.0.19041.0</TargetFramework></PropertyGroup></Project>";
        assert!(is_packaged(winui, "net8.0-windows10.0.19041.0"));
        let wpf = "<Project><PropertyGroup><UseWPF>true</UseWPF></PropertyGroup></Project>";
        assert!(!is_packaged(wpf, "net8.0-windows"), "WPF and WinForms start from their .exe");
    }

    #[test]
    fn manifest_identity_and_launch() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="com.companyname.shop" Publisher="CN=User" Version="1.0.0.1" />
  <Applications>
    <Application Id="App" Executable="Shop.exe" EntryPoint="Windows.FullTrustApplication">
    </Application>
  </Applications>
</Package>"#;
        let identity = manifest_identity(xml).unwrap();
        assert_eq!(identity, Identity { name: "com.companyname.shop".into(), app_id: "App".into(), executable: "Shop.exe".into() });
        let script = launch_script(Path::new("C:/dev/O'Neil/Shop/bin/Debug/net10.0-windows10.0.19041.0/win10-x64/AppxManifest.xml"), &identity);
        assert!(script.contains("Add-AppxPackage -Register 'C:/dev/O''Neil/Shop/bin/Debug/net10.0-windows10.0.19041.0/win10-x64/AppxManifest.xml'"));
        assert!(script.contains("shell:AppsFolder\\$family!App"));
        assert!(script.contains("Get-Process -Name 'Shop'"));
        let args = powershell_args("'é'");
        assert_eq!(args.last().unwrap(), "JwDpACcA", "UTF-16LE, base64");
        assert_eq!(parse_pid("Deployment...\nPID=4242\n"), Some(4242));
        assert_eq!(parse_pid("nothing"), None);
        assert!(needs_developer_mode("Add-AppxPackage : Deployment failed with HRESULT: 0x80073CFF"));
    }

    #[test]
    fn the_manifest_of_the_build_is_found() {
        let dir = std::env::temp_dir().join(format!("nextide-winapp-{}", std::process::id()));
        let layout = dir.join("bin/Debug/net10.0-windows10.0.19041.0/win10-x64");
        std::fs::create_dir_all(&layout).unwrap();
        std::fs::write(layout.join("AppxManifest.xml"), "<Package/>").unwrap();
        assert_eq!(find_manifest(&dir, "Debug", "net10.0-windows10.0.19041.0"), Some(layout.join("AppxManifest.xml")));
        assert_eq!(find_manifest(&dir, "Release", "net10.0-windows10.0.19041.0"), None);
        let x64 = dir.join("bin/x64/Release/net10.0-windows10.0.19041.0/win-x64");
        std::fs::create_dir_all(&x64).unwrap();
        std::fs::write(x64.join("AppxManifest.xml"), "<Package/>").unwrap();
        assert_eq!(find_manifest(&dir, "Release", "net10.0-windows10.0.19041.0"), Some(x64.join("AppxManifest.xml")), "a platform folder");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
