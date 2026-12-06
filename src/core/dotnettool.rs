//! .NET tools from NuGet (dotnet-ef, FsAutoComplete…), installed on demand with
//! `dotnet tool install <package> --tool-path workspace/tools/<package>` and started with the
//! workspace's .NET environment.

use super::paths::WorkspacePaths;
use super::process::{self, CancelToken, ProcessSpec};
use super::sdk::DotnetEnv;
use super::Res;
use std::path::{Path, PathBuf};

/// The F# language server.
pub const FSAUTOCOMPLETE: DotnetTool = DotnetTool { package: "fsautocomplete", command: "fsautocomplete", title: "FsAutoComplete (F# language server)" };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DotnetTool {
    /// The NuGet package.
    pub package: &'static str,
    /// The command it installs.
    pub command: &'static str,
    pub title: &'static str,
}

impl DotnetTool {
    pub fn dir(&self, paths: &WorkspacePaths) -> PathBuf {
        paths.tools.join(self.package)
    }

    pub fn executable(&self, paths: &WorkspacePaths) -> Option<PathBuf> {
        let name = if cfg!(windows) { format!("{}.exe", self.command) } else { self.command.to_string() };
        Some(self.dir(paths).join(name)).filter(|p| p.is_file())
    }

    /// The version installed: `<tool-path>/.store/<package>/<version>/`.
    pub fn version(&self, paths: &WorkspacePaths) -> Option<String> {
        installed_version(&self.dir(paths), self.package)
    }

    /// `dotnet tool install` (or `update` when present) into the workspace.
    pub fn install_arguments(&self, paths: &WorkspacePaths, version: Option<&str>) -> Vec<String> {
        let verb = if self.executable(paths).is_some() { "update" } else { "install" };
        let mut args = vec!["tool".to_string(), verb.to_string(), self.package.to_string(), "--tool-path".to_string(), self.dir(paths).to_string_lossy().to_string()];
        if let Some(version) = version.filter(|v| !v.is_empty()) {
            args.extend(["--version".to_string(), version.to_string()]);
        }
        args
    }

    /// Installs or updates the tool (blocking: call from a worker thread).
    pub fn install(&self, env: &DotnetEnv, version: Option<&str>, cancel: &CancelToken, sink: impl Fn(&str, bool) + Send + Sync + 'static) -> Res<()> {
        let args = self.install_arguments(&env.paths, version);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let spec = env.dotnet(&refs, None)?;
        sink(&spec.display(), false);
        match process::run(&spec, cancel, sink)? {
            Some(0) => Ok(()),
            Some(code) => Err(format!("dotnet tool {} {} exited with code {code}.", args[1], self.package)),
            None => Err("Cancelled.".into()),
        }
    }

    /// The tool started with the workspace's .NET (DOTNET_ROOT, PATH…).
    pub fn spec(&self, env: &DotnetEnv, args: &[String], cwd: Option<&Path>) -> Res<ProcessSpec> {
        let program = self.executable(&env.paths).ok_or_else(|| format!("{} is not installed.", self.title))?;
        let installation = env.active().ok_or_else(|| super::sdk::NO_SDK.to_string())?;
        Ok(ProcessSpec { program, args: args.to_vec(), cwd: cwd.map(Path::to_path_buf), env: env.environment(Some(&installation)) })
    }
}

fn installed_version(dir: &Path, package: &str) -> Option<String> {
    let store = dir.join(".store").join(package.to_ascii_lowercase());
    let mut versions: Vec<String> = std::fs::read_dir(store).ok()?.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit())).collect();
    versions.sort_by_key(|v| v.split(['.', '-']).map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>());
    versions.pop()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn version_is_read_from_the_tool_store() {
        let dir = TempDir::new();
        dir.file("tools/dotnet-ef/.store/dotnet-ef/9.0.2/x", "");
        dir.file("tools/dotnet-ef/.store/dotnet-ef/10.0.15/x", "");
        dir.file("tools/dotnet-ef/.store/dotnet-ef/.stage/x", "");
        assert_eq!(installed_version(&dir.0.join("tools/dotnet-ef"), "dotnet-ef").as_deref(), Some("10.0.15"));
        assert_eq!(installed_version(&dir.0.join("tools/none"), "none"), None);
    }
}
