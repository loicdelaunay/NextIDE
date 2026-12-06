//! .NET MAUI targets: the Android devices and emulators (`adb devices -l`,
//! `emulator -list-avds`), the iOS simulators on macOS (`xcrun simctl list devices --json`),
//! the workloads installed (`dotnet workload list`), and the command that builds and starts
//! the app on a device (`dotnet build -t:Run -f net10.0-android -p:AdbTarget=-s <serial>`).

use super::project::{Project, ProjectKind, TargetFramework};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// adb serial, simulator UDID, or "" for the local machine.
    pub id: String,
    pub name: String,
    /// android, ios, maccatalyst, windows.
    pub platform: String,
    /// "device", "offline", "unauthorized", "Booted", "Shutdown"…
    pub state: String,
    pub emulator: bool,
}

impl Device {
    pub fn ready(&self) -> bool {
        matches!(self.state.as_str(), "device" | "Booted" | "local")
    }
}

pub fn is_maui(project: &Project) -> bool {
    matches!(project.kind, ProjectKind::Maui | ProjectKind::MauiBlazor)
}

/// The platform of a target framework (`net10.0-android` → android).
pub fn platform_of(framework: &str) -> String {
    TargetFramework::parse(framework).platform
}

/// `adb devices -l`.
pub fn parse_adb_devices(output: &str) -> Vec<Device> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("List of devices") && !l.starts_with('*'))
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?.to_string();
            let state = parts.next()?.to_string();
            let fields: Vec<(&str, &str)> = parts.filter_map(|p| p.split_once(':')).collect();
            let field = |key: &str| fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v.replace('_', " "));
            let name = field("model").or_else(|| field("device")).unwrap_or_else(|| serial.clone());
            Some(Device { emulator: serial.starts_with("emulator-"), id: serial, name, platform: "android".into(), state })
        })
        .collect()
}

/// `emulator -list-avds`: the virtual devices that can be started.
pub fn parse_avds(output: &str) -> Vec<String> {
    output.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("INFO") && !l.starts_with("WARNING") && !l.contains(' ')).map(str::to_string).collect()
}

/// `xcrun simctl list devices --json`: the available simulators, booted first.
pub fn parse_simctl(json: &str) -> Vec<Device> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else { return vec![] };
    let mut devices = Vec::new();
    if let Some(runtimes) = value.get("devices").and_then(|d| d.as_object()) {
        for (runtime, list) in runtimes {
            // com.apple.CoreSimulator.SimRuntime.iOS-17-2 → iOS 17.2
            let version = runtime.rsplit('.').next().unwrap_or("").replacen('-', " ", 1).replace('-', ".");
            if !version.starts_with("iOS") {
                continue;
            }
            for device in list.as_array().into_iter().flatten() {
                if device.get("isAvailable").and_then(|a| a.as_bool()) == Some(false) {
                    continue;
                }
                let text = |key: &str| device.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
                devices.push(Device { id: text("udid"), name: format!("{} ({version})", text("name")), platform: "ios".into(), state: text("state"), emulator: true });
            }
        }
    }
    devices.sort_by_key(|d| (d.state != "Booted", d.name.clone()));
    devices
}

/// `dotnet workload list`: the ids installed.
pub fn parse_workloads(output: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut table = false;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("---") {
            table = true;
            continue;
        }
        if !table || trimmed.is_empty() {
            if table && trimmed.is_empty() && !ids.is_empty() {
                break;
            }
            continue;
        }
        if trimmed.starts_with("Use `dotnet workload") {
            break;
        }
        if let Some(id) = trimmed.split_whitespace().next() {
            ids.push(id.to_string());
        }
    }
    ids
}

/// The workloads a MAUI project needs for a target framework.
pub fn missing_workload(installed: &[String], framework: &str) -> Option<&'static str> {
    let has = |id: &str| installed.iter().any(|w| w == id || w == "maui");
    match platform_of(framework).as_str() {
        "android" if !has("maui-android") && !installed.iter().any(|w| w == "android") => Some("maui-android"),
        "ios" if !has("maui-ios") => Some("maui-ios"),
        "maccatalyst" if !has("maui-maccatalyst") => Some("maui-maccatalyst"),
        "windows" if !has("maui-windows") => Some("maui-windows"),
        _ if installed.is_empty() => Some("maui"),
        _ => None,
    }
}

/// `dotnet build -t:Run` for a device (the way MAUI apps are deployed and started).
pub fn run_arguments(project: &Path, framework: &str, configuration: &str, device: Option<&Device>) -> Vec<String> {
    let mut args = vec!["build".to_string(), project.to_string_lossy().to_string(), "-t:Run".into(), "-f".into(), framework.to_string(), "-c".into(), configuration.to_string()];
    match device {
        Some(d) if d.platform == "android" && !d.id.is_empty() => args.push(format!("-p:AdbTarget=-s {}", d.id)),
        Some(d) if d.platform == "ios" && !d.id.is_empty() => args.push(format!("-p:_DeviceName=:v2:udid={}", d.id)),
        _ => {}
    }
    args.extend(["-nologo".into(), "-tl:off".into()]);
    args
}

/// The Android SDK's folder (ANDROID_HOME / ANDROID_SDK_ROOT, else the usual places).
pub fn android_sdk() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().filter_map(|v| std::env::var_os(v)).map(PathBuf::from).collect();
    if let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()) {
        candidates.push(home.join("Android").join("Sdk"));
        candidates.push(home.join("Library").join("Android").join("sdk"));
        candidates.push(home.join("AppData").join("Local").join("Android").join("Sdk"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("Android").join("Sdk"));
    }
    candidates.into_iter().find(|p| p.join("platform-tools").is_dir())
}

/// A tool of the Android SDK (`platform-tools/adb`, `emulator/emulator`), else on the PATH.
pub fn android_tool(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let folder = if name == "adb" { "platform-tools" } else { "emulator" };
    android_sdk().map(|sdk| sdk.join(folder).join(&exe)).filter(|p| p.is_file()).or_else(|| super::toolchain::which(name, std::env::var("PATH").ok().as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_lists_are_parsed() {
        let adb = "List of devices attached\nemulator-5554          device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 device:emu64xa transport_id:1\nR58M123ABC             unauthorized usb:1-1 transport_id:2\n\n";
        let devices = parse_adb_devices(adb);
        assert_eq!(devices.len(), 2);
        assert_eq!((devices[0].id.as_str(), devices[0].name.as_str(), devices[0].emulator, devices[0].ready()), ("emulator-5554", "sdk gphone64 x86 64", true, true));
        assert_eq!((devices[1].state.as_str(), devices[1].ready()), ("unauthorized", false));
        assert!(parse_adb_devices("* daemon not running; starting now at tcp:5037\n* daemon started successfully\nList of devices attached\n").is_empty());
        assert_eq!(parse_avds("Pixel_7_API_34\nINFO    | Storing crashdata\nMedium_Phone\n"), ["Pixel_7_API_34", "Medium_Phone"]);

        let simctl = r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-17-2":[{"udid":"A1","name":"iPhone 15","state":"Shutdown","isAvailable":true},{"udid":"B2","name":"iPhone 15 Pro","state":"Booted","isAvailable":true},{"udid":"C3","name":"Old","state":"Shutdown","isAvailable":false}],"com.apple.CoreSimulator.SimRuntime.watchOS-10-2":[{"udid":"W","name":"Watch","state":"Shutdown","isAvailable":true}]}}"#;
        let sims = parse_simctl(simctl);
        assert_eq!(sims.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["iPhone 15 Pro (iOS 17.2)", "iPhone 15 (iOS 17.2)"]);
    }

    #[test]
    fn workloads_and_commands() {
        let output = "\nInstalled Workload Id      Manifest Version      Installation Source\n--------------------------------------------------------------------\nmaui-android               10.0.1/10.0.100       SDK 10.0.100\nwasm-tools                 10.0.1/10.0.100       SDK 10.0.100\n\nUse `dotnet workload search` to find additional workloads to install.\n";
        let installed = parse_workloads(output);
        assert_eq!(installed, ["maui-android", "wasm-tools"]);
        assert_eq!(missing_workload(&installed, "net10.0-android"), None);
        assert_eq!(missing_workload(&installed, "net10.0-ios"), Some("maui-ios"));
        assert_eq!(missing_workload(&[], "net10.0-android"), Some("maui-android"));
        assert!(parse_workloads("\nInstalled Workload Id      Manifest Version      Installation Source\n---------------------------------\n\nUse `dotnet workload search` to find additional workloads to install.\n").is_empty());

        let device = Device { id: "emulator-5554".into(), name: "Pixel".into(), platform: "android".into(), state: "device".into(), emulator: true };
        let args = run_arguments(Path::new("/s/App/App.csproj"), "net10.0-android", "Debug", Some(&device));
        assert_eq!(args[..7], ["build", "/s/App/App.csproj", "-t:Run", "-f", "net10.0-android", "-c", "Debug"]);
        assert!(args.contains(&"-p:AdbTarget=-s emulator-5554".to_string()));
        let sim = Device { id: "B2".into(), platform: "ios".into(), ..device };
        assert!(run_arguments(Path::new("/s/App/App.csproj"), "net10.0-ios", "Debug", Some(&sim)).contains(&"-p:_DeviceName=:v2:udid=B2".to_string()));
        assert_eq!(platform_of("net10.0-windows10.0.19041.0"), "windows");
    }
}
