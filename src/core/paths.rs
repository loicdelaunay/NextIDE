//! Layout of everything NextIDE stores on disk. Nothing is written outside the folder
//! that contains the executable:
//!
//! ```text
//! NextIDE.exe
//! nextide.db                 SQLite database (settings, history, code index)
//! workspace/
//!   sdks/dotnet/             private .NET installation (SDKs 8 → 11, workloads)
//!   packages/nuget/          NuGet global packages folder
//!   packages/http-cache/     NuGet HTTP cache
//!   packages/plugins-cache/  NuGet credential-provider plugins cache
//!   cache/nuget-scratch/     NuGet temporary files
//!   tools/                   language server and other downloaded tools
//!   templates/               `dotnet new` template packages
//!   cache/downloads/         archives being downloaded
//!   cache/dotnet-home/       DOTNET_CLI_HOME (first-run sentinels, workload metadata)
//!   logs/                    IDE and language-server logs
//!   projects/                default location for new solutions
//! ```

use std::path::{Path, PathBuf};

/// Environment variable that relocates the whole layout (used by tests and dev builds).
pub const HOME_OVERRIDE: &str = "NEXTIDE_HOME";

#[derive(Debug, Clone)]
pub struct WorkspacePaths {
    /// Folder that contains the executable (or the override).
    pub base: PathBuf,
    pub root: PathBuf,
    pub database: PathBuf,
    pub sdks: PathBuf,
    pub dotnet_root: PathBuf,
    pub packages: PathBuf,
    pub nuget_packages: PathBuf,
    pub nuget_http_cache: PathBuf,
    pub nuget_plugins_cache: PathBuf,
    pub nuget_scratch: PathBuf,
    pub tools: PathBuf,
    pub templates: PathBuf,
    pub cache: PathBuf,
    pub downloads: PathBuf,
    pub dotnet_home: PathBuf,
    pub logs: PathBuf,
    pub projects: PathBuf,
}

impl WorkspacePaths {
    pub fn new(base: impl AsRef<Path>) -> Self {
        let base = base.as_ref().to_path_buf();
        let root = base.join("workspace");
        let sdks = root.join("sdks");
        let packages = root.join("packages");
        let cache = root.join("cache");
        Self {
            database: base.join("nextide.db"),
            dotnet_root: sdks.join("dotnet"),
            nuget_packages: packages.join("nuget"),
            nuget_http_cache: packages.join("http-cache"),
            nuget_plugins_cache: packages.join("plugins-cache"),
            nuget_scratch: cache.join("nuget-scratch"),
            tools: root.join("tools"),
            templates: root.join("templates"),
            downloads: cache.join("downloads"),
            dotnet_home: cache.join("dotnet-home"),
            logs: root.join("logs"),
            projects: root.join("projects"),
            sdks,
            packages,
            cache,
            root,
            base,
        }
    }

    /// Resolves the layout next to the running executable.
    pub fn for_current_process() -> Self {
        if let Some(home) = std::env::var_os(HOME_OVERRIDE).filter(|v| !v.is_empty()) {
            return Self::new(PathBuf::from(home));
        }
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let bundle = if cfg!(target_os = "macos") { bundle_data_dir(&exe_dir, home.as_deref()) } else { None };
        Self::new(bundle.unwrap_or(exe_dir))
    }

    pub fn all_directories(&self) -> Vec<&Path> {
        vec![
            &self.root, &self.sdks, &self.dotnet_root, &self.packages, &self.nuget_packages,
            &self.nuget_http_cache, &self.nuget_plugins_cache, &self.nuget_scratch, &self.tools, &self.templates, &self.cache, &self.downloads,
            &self.dotnet_home, &self.logs, &self.projects,
        ]
    }

    pub fn ensure_created(&self) -> std::io::Result<()> {
        for dir in self.all_directories() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// The sub-folders shown in the "Workspace storage" settings page.
    pub fn storage_sections(&self) -> Vec<(&'static str, &'static str, &Path)> {
        vec![
            (".NET SDKs and runtimes", "sdks", &self.sdks),
            ("NuGet packages", "packages", &self.packages),
            ("Tools (language server…)", "tools", &self.tools),
            ("Templates", "templates", &self.templates),
            ("Caches and downloads", "cache", &self.cache),
            ("Logs", "logs", &self.logs),
            ("Projects", "projects", &self.projects),
        ]
    }
}

/// Inside a macOS application bundle (`NextIDE.app/Contents/MacOS`), nothing is written next to
/// the executable (the bundle may be read-only, or moved by Gatekeeper): the data goes to
/// `~/Library/Application Support/NextIDE`. A bare executable keeps everything beside it.
pub fn bundle_data_dir(exe_dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let contents = exe_dir.parent().filter(|_| exe_dir.file_name().is_some_and(|n| n == "MacOS"))?;
    let bundle = contents.parent().filter(|_| contents.file_name().is_some_and(|n| n == "Contents"))?;
    bundle.extension().filter(|e| *e == "app")?;
    Some(home?.join("Library").join("Application Support").join("NextIDE"))
}

/// Total size in bytes of a directory tree (best effort, symlinks not followed).
pub fn directory_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

/// Whether two paths name the same file. Windows paths are compared without regard to case
/// or slash direction: tools report `c:/Users/…` for what the IDE opened as `C:\Users\…`.
pub fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if cfg!(windows) {
        let normalize = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
        return normalize(a) == normalize(b);
    }
    false
}

/// Folders that are never shown, indexed or searched.
pub fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "bin" | "obj" | ".git" | ".vs" | ".idea" | ".vscode" | "node_modules" | "packages" | "testresults" | "artifacts" | "target"
            // Python: virtual environments and caches.
            | ".venv" | "venv" | "__pycache__" | ".mypy_cache" | ".pytest_cache" | ".ruff_cache" | ".tox" | "site-packages"
    ) || super::engines::unity_ignored(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_lives_next_to_the_executable() {
        let paths = WorkspacePaths::new("/opt/ide");
        assert_eq!(paths.database, Path::new("/opt/ide/nextide.db"));
        assert_eq!(paths.dotnet_root, Path::new("/opt/ide/workspace/sdks/dotnet"));
        assert_eq!(paths.nuget_packages, Path::new("/opt/ide/workspace/packages/nuget"));
        assert!(paths.all_directories().iter().all(|d| d.starts_with("/opt/ide/workspace")));
    }

    #[test]
    fn a_macos_bundle_keeps_its_data_in_application_support() {
        let home = Path::new("/Users/me");
        assert_eq!(bundle_data_dir(Path::new("/Applications/NextIDE.app/Contents/MacOS"), Some(home)), Some(PathBuf::from("/Users/me/Library/Application Support/NextIDE")));
        assert_eq!(bundle_data_dir(Path::new("/Users/me/Downloads"), Some(home)), None, "a bare executable is portable");
        assert_eq!(bundle_data_dir(Path::new("/opt/Contents/MacOS"), Some(home)), None, "not in a .app");
        assert_eq!(bundle_data_dir(Path::new("/Applications/NextIDE.app/Contents/MacOS"), None), None);
    }

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }
}
