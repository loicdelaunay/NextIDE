//! Game engine projects: Unity (`Assets/` + `ProjectSettings/ProjectVersion.txt`), Godot
//! (`project.godot`) and Unreal (`*.uproject`), detected in the opened folder, with what NextIDE
//! does for them: Unity's generated folders and `.meta` files kept out of the way, Godot's
//! run configurations (the game or the editor through its executable), the engine version
//! shown.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq)]
pub enum Engine {
    Unity { version: String },
    Godot { name: String, version: String, csharp: bool },
    Unreal { name: String, association: String, modules: Vec<String> },
}

impl Engine {
    pub fn label(&self) -> String {
        match self {
            Engine::Unity { version } => format!("Unity {version}"),
            Engine::Godot { version, csharp, .. } => format!("Godot {version}{}", if *csharp { " (C#)" } else { "" }),
            Engine::Unreal { association, .. } => format!("Unreal Engine {association}"),
        }
    }

    pub fn note(&self) -> &'static str {
        match self {
            Engine::Unity { .. } => "Library, Temp, Logs and .meta files are hidden. Attaching the debugger to the Unity Editor is not possible: Unity uses the Mono debugger protocol, which netcoredbg does not speak.",
            Engine::Godot { .. } => "Run configurations \"Godot: run game\" and \"Godot: run editor\" start Godot with --path on this project (set the executable in them).",
            Engine::Unreal { .. } => "C++ sources are coloured and indexed; generating project files and building with the engine's scripts is not done by NextIDE.",
        }
    }
}

/// Unity is open: its generated folders are not listed, indexed or searched.
static UNITY: AtomicBool = AtomicBool::new(false);

pub fn set_unity(on: bool) {
    UNITY.store(on, Ordering::Relaxed);
}

/// Folders Unity generates (only while a Unity project is open).
pub fn unity_ignored(name: &str) -> bool {
    UNITY.load(Ordering::Relaxed) && matches!(name, "Library" | "Temp" | "Logs" | "UserSettings" | "MemoryCaptures")
}

/// Unity's `.meta` files, hidden in the explorer while a Unity project is open.
pub fn hide_file(name: &str) -> bool {
    UNITY.load(Ordering::Relaxed) && name.ends_with(".meta")
}

pub fn detect(root: &Path) -> Option<Engine> {
    let unity_version = root.join("ProjectSettings").join("ProjectVersion.txt");
    if root.join("Assets").is_dir() && unity_version.is_file() {
        let text = std::fs::read_to_string(&unity_version).unwrap_or_default();
        return Some(Engine::Unity { version: unity_editor_version(&text).unwrap_or_else(|| "?".into()) });
    }
    let godot = root.join("project.godot");
    if godot.is_file() {
        let text = std::fs::read_to_string(&godot).unwrap_or_default();
        let (name, version, csharp) = godot_info(&text);
        return Some(Engine::Godot { name, version, csharp: csharp || std::fs::read_dir(root).map(|e| e.flatten().any(|f| f.path().extension().is_some_and(|x| x == "csproj"))).unwrap_or(false) });
    }
    let uproject = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("uproject")))?;
    let text = std::fs::read_to_string(&uproject).unwrap_or_default();
    let (association, modules) = unreal_info(&text);
    Some(Engine::Unreal { name: uproject.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), association, modules })
}

/// `m_EditorVersion: 2022.3.10f1`.
pub fn unity_editor_version(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.trim().strip_prefix("m_EditorVersion:")).map(|v| v.trim().to_string())
}

/// `config/name="Game"`, `config/features=PackedStringArray("4.3", "C#", "Forward Plus")`.
pub fn godot_info(text: &str) -> (String, String, bool) {
    let value = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)).map(|v| v.trim_start_matches('=').trim().to_string());
    let name = value("config/name").map(|v| v.trim_matches('"').to_string()).unwrap_or_default();
    let features = value("config/features").unwrap_or_default();
    let quoted: Vec<&str> = features.split('"').skip(1).step_by(2).collect();
    let version = quoted.iter().find(|f| f.chars().next().is_some_and(|c| c.is_ascii_digit())).map(|v| v.to_string()).unwrap_or_else(|| match value("config_version").as_deref() {
        Some("5") => "4.x".into(),
        Some("4") => "3.x".into(),
        _ => "?".into(),
    });
    (name, version, quoted.contains(&"C#") || text.contains("[dotnet]"))
}

/// `"EngineAssociation": "5.3"` and the modules of a .uproject.
pub fn unreal_info(text: &str) -> (String, Vec<String>) {
    let json: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let association = json.get("EngineAssociation").and_then(|v| v.as_str()).map(|v| if v.starts_with('{') { format!("(source build {v})") } else { v.to_string() }).unwrap_or_else(|| "?".into());
    let modules = json.get("Modules").and_then(|m| m.as_array()).map(|m| m.iter().filter_map(|x| x.get("Name").and_then(|n| n.as_str()).map(str::to_string)).collect()).unwrap_or_default();
    (association, modules)
}

/// The Unity solution to open in a Unity folder (the one Unity generates, named after it).
pub fn unity_solution(root: &Path) -> Option<PathBuf> {
    let folder = root.file_name()?.to_string_lossy().to_string();
    let mut solutions: Vec<PathBuf> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "sln" || e == "slnx")).collect();
    solutions.sort_by_key(|p| p.file_stem().map(|s| s.to_string_lossy() != folder).unwrap_or(true));
    solutions.into_iter().next()
}

/// The two Godot run configurations: the game, and the editor, on this project.
pub fn godot_run_configs(root: &Path, executable: &str) -> Vec<super::runconfig::RunConfig> {
    let project = root.to_string_lossy().to_string();
    let program = if executable.trim().is_empty() { if cfg!(windows) { "godot.exe" } else { "godot" }.to_string() } else { executable.to_string() };
    let config = |name: &str, extra: &str| super::runconfig::RunConfig {
        name: name.to_string(),
        kind: super::runconfig::RunKind::Executable,
        program: program.clone(),
        arguments: format!("{extra}--path \"{project}\""),
        working_directory: project.clone(),
        build_before: false,
        ..Default::default()
    };
    vec![config("Godot: run game", ""), config("Godot: run editor", "--editor ")]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn engines_are_detected() {
        let dir = TempDir::new();
        dir.file("Unity/Assets/Scripts/Player.cs", "");
        dir.file("Unity/ProjectSettings/ProjectVersion.txt", "m_EditorVersion: 2022.3.10f1\nm_EditorVersionWithRevision: 2022.3.10f1 (ff3792e53c62)\n");
        dir.file("Unity/Unity.sln", "");
        dir.file("Unity/Other.sln", "");
        assert_eq!(detect(&dir.0.join("Unity")), Some(Engine::Unity { version: "2022.3.10f1".into() }));
        assert_eq!(unity_solution(&dir.0.join("Unity")), Some(dir.0.join("Unity/Unity.sln")));

        dir.file("Godot/project.godot", "config_version=5\n\n[application]\n\nconfig/name=\"Dodge\"\nconfig/features=PackedStringArray(\"4.3\", \"C#\", \"Forward Plus\")\n");
        assert_eq!(detect(&dir.0.join("Godot")), Some(Engine::Godot { name: "Dodge".into(), version: "4.3".into(), csharp: true }));
        assert_eq!(godot_info("config_version=5\nconfig/name=\"X\"\n"), ("X".into(), "4.x".into(), false));

        dir.file("Unreal/Shooter.uproject", r#"{ "FileVersion": 3, "EngineAssociation": "5.3", "Modules": [ { "Name": "Shooter", "Type": "Runtime" } ] }"#);
        let unreal = detect(&dir.0.join("Unreal")).unwrap();
        assert_eq!(unreal.label(), "Unreal Engine 5.3");
        assert_eq!(unreal, Engine::Unreal { name: "Shooter".into(), association: "5.3".into(), modules: vec!["Shooter".into()] });
        assert_eq!(detect(&dir.0), None);

        let configs = godot_run_configs(Path::new("/g/Dodge"), "/opt/godot/godot");
        assert_eq!(configs[1].arguments, "--editor --path \"/g/Dodge\"");
        assert_eq!(configs[0].program, "/opt/godot/godot");
    }

    #[test]
    fn unity_folders_are_ignored_only_for_unity() {
        set_unity(false);
        assert!(!unity_ignored("Library") && !hide_file("Player.cs.meta"));
        set_unity(true);
        assert!(unity_ignored("Library") && unity_ignored("Temp") && !unity_ignored("Assets") && hide_file("Player.cs.meta"));
        set_unity(false);
    }
}
