//! .NET SDK management: which installation the IDE drives, what Microsoft publishes,
//! downloading SDKs/runtimes into `workspace/sdks/dotnet`, workloads, and the analysis of
//! what a solution needs that is not installed yet.

use super::paths::WorkspacePaths;
use super::process::{self, CancelToken, ProcessSpec};
use super::project::{ProjectKind, Solution, TargetFramework};
use super::{Res, err};
use sha2::Digest;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const MIN_MAJOR: u32 = 8;
pub const DEFAULT_FEED: &str = "https://builds.dotnet.microsoft.com/dotnet/release-metadata";
/// Environment variable that points the catalog at another feed (mirrors, tests).
pub const FEED_OVERRIDE: &str = "NEXTIDE_DOTNET_FEED";

// ------------------------------------------------------------------ installations

#[derive(Debug, Clone, PartialEq)]
pub struct InstalledVersion {
    pub text: String,
    pub major: u32,
    pub path: PathBuf,
    pub in_workspace: bool,
}

/// A dotnet installation: the folder that contains the `dotnet` host.
#[derive(Debug, Clone, PartialEq)]
pub struct Installation {
    pub root: PathBuf,
    pub in_workspace: bool,
}

impl Installation {
    pub fn host(&self) -> PathBuf {
        self.root.join(if cfg!(windows) { "dotnet.exe" } else { "dotnet" })
    }

    fn versions(&self, dir: &Path) -> Vec<InstalledVersion> {
        let mut result: Vec<InstalledVersion> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| {
                let text = e.file_name().to_string_lossy().to_string();
                let major = parse_major(&text)?;
                Some(InstalledVersion { text, major, path: e.path(), in_workspace: self.in_workspace })
            })
            .collect();
        result.sort_by(|a, b| version_key(&b.text).cmp(&version_key(&a.text)));
        result
    }

    pub fn sdks(&self) -> Vec<InstalledVersion> {
        self.versions(&self.root.join("sdk"))
    }

    /// Versions of a shared framework ("Microsoft.NETCore.App", "Microsoft.AspNetCore.App").
    pub fn runtimes(&self, framework: &str) -> Vec<InstalledVersion> {
        self.versions(&self.root.join("shared").join(framework))
    }

    pub fn is_usable(&self) -> bool {
        self.host().is_file() && !self.sdks().is_empty()
    }
}

fn parse_major(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

/// Sort key for versions such as "10.0.115" or "11.0.100-preview.3".
fn version_key(version: &str) -> (Vec<u32>, bool, String) {
    let (core, pre) = version.split_once('-').map(|(c, p)| (c, p.to_string())).unwrap_or((version, String::new()));
    (core.split('.').map(|p| p.parse().unwrap_or(0)).collect(), pre.is_empty(), pre)
}

/// Chooses which dotnet installation the IDE drives and builds the environment for child
/// processes so that everything they download (NuGet packages, workloads, first-run files)
/// lands in the workspace folder next to the executable.
#[derive(Debug, Clone)]
pub struct DotnetEnv {
    pub paths: WorkspacePaths,
    pub prefer_workspace: bool,
}

impl DotnetEnv {
    pub fn new(paths: WorkspacePaths) -> Self {
        Self { paths, prefer_workspace: true }
    }

    pub fn workspace_installation(&self) -> Installation {
        Installation { root: self.paths.dotnet_root.clone(), in_workspace: true }
    }

    pub fn system_installation(&self) -> Option<Installation> {
        let host = if cfg!(windows) { "dotnet.exe" } else { "dotnet" };
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(root) = std::env::var_os("DOTNET_ROOT") {
            candidates.push(root.into());
        }
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            let candidate = dir.join(host);
            if candidate.is_file() {
                // Follow symlinks (/usr/bin/dotnet → /usr/lib/dotnet/dotnet).
                let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
                if let Some(parent) = resolved.parent() {
                    candidates.push(parent.to_path_buf());
                }
            }
        }
        if cfg!(windows) {
            if let Some(program_files) = std::env::var_os("ProgramFiles") {
                candidates.push(PathBuf::from(program_files).join("dotnet"));
            }
        } else {
            for dir in ["/usr/local/share/dotnet", "/usr/share/dotnet", "/usr/lib/dotnet", "/usr/lib64/dotnet"] {
                candidates.push(dir.into());
            }
            if let Some(home) = std::env::var_os("HOME") {
                candidates.push(PathBuf::from(home).join(".dotnet"));
            }
        }
        candidates
            .into_iter()
            .filter(|c| *c != self.paths.dotnet_root)
            .map(|root| Installation { root, in_workspace: false })
            .find(Installation::is_usable)
    }

    /// The installation used for builds: the workspace one as soon as it holds an SDK.
    pub fn active(&self) -> Option<Installation> {
        let workspace = self.workspace_installation();
        let workspace_usable = workspace.is_usable();
        let system = self.system_installation();
        if workspace_usable && (self.prefer_workspace || system.is_none()) {
            return Some(workspace);
        }
        system.or(workspace_usable.then_some(workspace))
    }

    pub fn all_sdks(&self) -> Vec<InstalledVersion> {
        let mut all = self.workspace_installation().sdks();
        if let Some(system) = self.system_installation() {
            all.extend(system.sdks());
        }
        all.sort_by(|a, b| version_key(&b.text).cmp(&version_key(&a.text)));
        all
    }

    /// Environment variables for every dotnet/msbuild/nuget child process.
    pub fn environment(&self, installation: Option<&Installation>) -> HashMap<String, String> {
        let text = |p: &Path| p.to_string_lossy().to_string();
        let mut env: HashMap<String, String> = [
            ("DOTNET_CLI_TELEMETRY_OPTOUT", "1".to_string()),
            ("DOTNET_NOLOGO", "1".to_string()),
            ("DOTNET_SKIP_FIRST_TIME_EXPERIENCE", "1".to_string()),
            ("DOTNET_GENERATE_ASPNET_CERTIFICATE", "false".to_string()),
            ("DOTNET_CLI_UI_LANGUAGE", "en".to_string()),
            ("DOTNET_CLI_HOME", text(&self.paths.dotnet_home)),
            ("NUGET_PACKAGES", text(&self.paths.nuget_packages)),
            ("NUGET_HTTP_CACHE_PATH", text(&self.paths.nuget_http_cache)),
            ("NUGET_PLUGINS_CACHE_PATH", text(&self.paths.nuget_plugins_cache)),
            ("NUGET_SCRATCH", text(&self.paths.nuget_scratch)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();

        super::net::child_environment(&mut env);
        if let Some(installation) = installation {
            env.insert("DOTNET_ROOT".into(), text(&installation.root));
            env.insert("DOTNET_MULTILEVEL_LOOKUP".into(), "0".into());
            env.insert("DOTNET_HOST_PATH".into(), text(&installation.host()));
            let mut path = vec![installation.root.clone()];
            path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
            if let Ok(joined) = std::env::join_paths(path) {
                env.insert("PATH".into(), joined.to_string_lossy().to_string());
            }
        }
        env
    }

    /// Creates a `dotnet …` invocation bound to the active installation.
    pub fn dotnet(&self, args: &[&str], cwd: Option<&Path>) -> Res<ProcessSpec> {
        let installation = self.active().ok_or_else(|| NO_SDK.to_string())?;
        Ok(ProcessSpec {
            program: installation.host(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: cwd.map(Path::to_path_buf),
            env: self.environment(Some(&installation)),
        })
    }
}

pub const NO_SDK: &str = "No .NET SDK is available. Install one from the SDK manager — it is downloaded into the workspace folder.";

// ------------------------------------------------------------------------ catalog

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Component {
    Sdk,
    Runtime,
    AspNetCoreRuntime,
}

impl Component {
    fn json_key(self) -> &'static str {
        match self {
            Self::Sdk => "sdk",
            Self::Runtime => "runtime",
            Self::AspNetCoreRuntime => "aspnetcore-runtime",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Sdk => ".NET SDK",
            Self::Runtime => ".NET Runtime",
            Self::AspNetCoreRuntime => "ASP.NET Core Runtime",
        }
    }
}

/// One .NET release channel (8.0, 9.0, 10.0, 11.0…) as published by Microsoft.
#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub version: String,
    pub major: u32,
    pub latest_release: String,
    pub latest_sdk: String,
    pub release_type: String,
    pub support_phase: String,
    pub eol_date: String,
    pub releases_url: String,
}

impl Channel {
    pub fn support_label(&self) -> &str {
        match self.support_phase.as_str() {
            "active" if self.release_type == "lts" => "LTS",
            "active" => "STS",
            "maintenance" => "Maintenance",
            "preview" => "Preview",
            "go-live" => "Release candidate",
            "eol" => "End of life",
            other => other,
        }
    }

    pub fn is_eol(&self) -> bool {
        self.support_phase == "eol"
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Download {
    pub component: Component,
    pub version: String,
    pub file_name: String,
    pub url: String,
    pub sha512: Option<String>,
}

impl Download {
    pub fn title(&self) -> String {
        format!("{} {}", self.component.title(), self.version)
    }
}

/// Runtime identifier of the archives to download for this machine.
pub fn current_rid() -> String {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86" => "x86",
        "arm" => "arm",
        _ => "x64",
    };
    match std::env::consts::OS {
        "windows" => format!("win-{arch}"),
        "macos" => format!("osx-{arch}"),
        _ if Path::new("/etc/alpine-release").exists() => format!("linux-musl-{arch}"),
        _ => format!("linux-{arch}"),
    }
}

pub fn archive_extension() -> &'static str {
    if cfg!(windows) { ".zip" } else { ".tar.gz" }
}

pub fn feed() -> String {
    std::env::var(FEED_OVERRIDE).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_FEED.to_string()).trim_end_matches('/').to_string()
}

fn http_agent() -> Res<ureq::Agent> {
    super::net::agent()
}

pub fn http_get_json(url: &str) -> Res<serde_json::Value> {
    let text = http_get_text(url)?;
    serde_json::from_str(&text).map_err(|e| format!("{url}: {e}"))
}

pub fn http_get_text(url: &str) -> Res<String> {
    let mut response = http_agent()?.get(url).call().map_err(|e| super::net::describe(url, &e))?;
    response.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(err)
}

fn text(value: &serde_json::Value, key: &str) -> String {
    value.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// Reads Microsoft's release index: every supported channel from .NET 8 upwards.
pub fn fetch_channels() -> Res<Vec<Channel>> {
    Ok(parse_channels(&http_get_json(&format!("{}/releases-index.json", feed()))?))
}

pub fn parse_channels(root: &serde_json::Value) -> Vec<Channel> {
    let mut channels: Vec<Channel> = root
        .get("releases-index")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let version = text(entry, "channel-version");
            let major = parse_major(&version)?;
            (major >= MIN_MAJOR).then(|| Channel {
                major,
                latest_release: text(entry, "latest-release"),
                latest_sdk: text(entry, "latest-sdk"),
                release_type: text(entry, "release-type"),
                support_phase: text(entry, "support-phase"),
                eol_date: text(entry, "eol-date"),
                releases_url: text(entry, "releases.json"),
                version,
            })
        })
        .collect();
    channels.sort_by(|a, b| b.major.cmp(&a.major));
    channels
}

/// Finds the archive of the latest release of a channel for this machine.
pub fn resolve_download(channel: &Channel, component: Component) -> Res<Download> {
    let url = if channel.releases_url.is_empty() { format!("{}/{}/releases.json", feed(), channel.version) } else { channel.releases_url.clone() };
    let root = http_get_json(&url)?;
    parse_download(&root, component, &current_rid(), archive_extension())
        .ok_or_else(|| format!("No {} archive for {} was published in channel {}.", component.title(), current_rid(), channel.version))
}

/// Microsoft's permanent "latest of a channel" links. Used when the release metadata cannot
/// be reached; these carry no checksum, so the metadata route is preferred.
pub fn fallback_download(channel: &str, component: Component) -> Download {
    let product = match component {
        Component::Sdk => "dotnet-sdk",
        Component::Runtime => "dotnet-runtime",
        Component::AspNetCoreRuntime => "aspnetcore-runtime",
    };
    let file_name = format!("{product}-{}{}", current_rid(), archive_extension());
    Download { component, version: channel.to_string(), url: format!("https://aka.ms/dotnet/{channel}/{file_name}"), file_name, sha512: None }
}

pub fn parse_download(root: &serde_json::Value, component: Component, rid: &str, extension: &str) -> Option<Download> {
    // Releases are listed newest first; take the first one that ships the component for this RID.
    for release in root.get("releases")?.as_array()? {
        let Some(node) = release.get(component.json_key()).filter(|n| n.is_object()) else { continue };
        let Some(files) = node.get("files").and_then(|f| f.as_array()) else { continue };
        for file in files {
            let name = text(file, "name");
            if text(file, "rid") == rid && name.ends_with(extension) {
                let hash = text(file, "hash");
                return Some(Download {
                    component,
                    version: text(node, "version"),
                    file_name: name,
                    url: text(file, "url"),
                    sha512: (!hash.is_empty()).then_some(hash),
                });
            }
        }
    }
    None
}

// ---------------------------------------------------------------------- installer

#[derive(Debug, Clone, PartialEq)]
pub enum InstallProgress {
    Downloading { done: u64, total: u64 },
    Verifying,
    Extracting,
}

/// Downloads `url` to `target`, hashing while streaming. Returns the lowercase hex SHA-512
/// and SHA-256 of what was written.
pub fn download_file(url: &str, target: &Path, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<(String, String)> {
    let mut sha512 = sha2::Sha512::new();
    let mut sha256 = sha2::Sha256::new();
    let mut response = http_agent()?.get(url).call().map_err(|e| super::net::describe(url, &e))?;
    let total = response.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let mut reader = response.body_mut().with_config().limit(4 * 1024 * 1024 * 1024).reader();
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    let mut file = std::fs::File::create(target).map_err(err)?;
    let mut buffer = vec![0u8; 1 << 17];
    let mut done = 0u64;
    let mut last = std::time::Instant::now();
    progress(InstallProgress::Downloading { done, total });
    loop {
        if cancel.is_cancelled() {
            return Err("Cancelled.".to_string());
        }
        let read = reader.read(&mut buffer).map_err(err)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read]).map_err(err)?;
        sha512.update(&buffer[..read]);
        sha256.update(&buffer[..read]);
        done += read as u64;
        if last.elapsed().as_millis() >= 100 {
            last = std::time::Instant::now();
            progress(InstallProgress::Downloading { done, total });
        }
    }
    file.flush().map_err(err)?;
    progress(InstallProgress::Downloading { done, total: total.max(done) });
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok((hex(&sha512.finalize()), hex(&sha256.finalize())))
}

/// Downloads an archive and unpacks it into `workspace/sdks/dotnet`. SDKs of different
/// versions live side by side in that single dotnet root, exactly like a regular
/// installation, so `global.json` and roll-forward keep working.
pub fn install(paths: &WorkspacePaths, download: &Download, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<()> {
    paths.ensure_created().map_err(err)?;
    let partial = paths.downloads.join(format!("{}.partial", download.file_name));
    let result = (|| {
        let (sha512, _) = download_file(&download.url, &partial, cancel, progress)?;
        if let Some(expected) = &download.sha512 {
            progress(InstallProgress::Verifying);
            if !sha512.eq_ignore_ascii_case(expected) {
                return Err(format!("Checksum mismatch for {}. The download was discarded.", download.file_name));
            }
        }
        progress(InstallProgress::Extracting);
        extract(&partial, &paths.dotnet_root, download.file_name.ends_with(".zip"), cancel)
    })();
    let _ = std::fs::remove_file(&partial);
    result
}

pub fn extract(archive: &Path, destination: &Path, is_zip: bool, cancel: &CancelToken) -> Res<()> {
    std::fs::create_dir_all(destination).map_err(err)?;
    let file = std::fs::File::open(archive).map_err(err)?;
    if is_zip {
        let mut zip = zip::ZipArchive::new(file).map_err(err)?;
        for index in 0..zip.len() {
            if cancel.is_cancelled() {
                return Err("Cancelled.".to_string());
            }
            let mut entry = zip.by_index(index).map_err(err)?;
            // `enclosed_name` rejects entries that would escape the destination.
            let Some(relative) = entry.enclosed_name() else { return Err("The archive contains an entry that escapes the destination folder.".to_string()) };
            let target = destination.join(relative);
            if entry.is_dir() {
                std::fs::create_dir_all(&target).map_err(err)?;
            } else {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(err)?;
                }
                let mut out = std::fs::File::create(&target).map_err(err)?;
                std::io::copy(&mut entry, &mut out).map_err(err)?;
            }
        }
        Ok(())
    } else {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        archive.set_preserve_permissions(true);
        archive.set_overwrite(true);
        archive.unpack(destination).map_err(err)
    }
}

/// Removes one SDK version from the workspace installation.
pub fn uninstall_sdk(sdk: &InstalledVersion) -> Res<()> {
    if !sdk.in_workspace {
        return Err("Only SDKs installed in the workspace folder can be removed from NextIDE.".into());
    }
    std::fs::remove_dir_all(&sdk.path).map_err(err)
}

// ---------------------------------------------------------------------- workloads

pub const KNOWN_WORKLOADS: [(&str, &str, &str); 4] = [
    ("maui", ".NET MAUI", "Android, iOS, Mac Catalyst and Windows apps from one project"),
    ("maui-android", ".NET MAUI (Android only)", "MAUI targeting Android"),
    ("maui-windows", ".NET MAUI (Windows only)", "MAUI targeting WinUI"),
    ("wasm-tools", "WebAssembly build tools", "AOT and native dependencies for Blazor WebAssembly"),
];

pub fn installed_workloads(env: &DotnetEnv) -> Vec<String> {
    let Ok(spec) = env.dotnet(&["workload", "list"], None) else { return vec![] };
    match process::capture(&spec) {
        Ok(output) if output.ok() => parse_workload_list(&output.stdout),
        _ => vec![],
    }
}

pub fn parse_workload_list(output: &str) -> Vec<String> {
    let mut in_table = false;
    let mut result = Vec::new();
    for line in output.lines() {
        if line.starts_with("---") {
            in_table = true;
        } else if in_table {
            if line.trim().is_empty() {
                break;
            }
            if let Some(id) = line.split_whitespace().next() {
                result.push(id.to_string());
            }
        }
    }
    result
}

// ----------------------------------------------------------------------- advisor

#[derive(Debug, Clone, PartialEq)]
pub enum ResourceKind {
    Sdk,
    Runtime,
    AspNetCoreRuntime,
    Workload,
    LanguageServer,
    Debugger,
    /// grpcurl, for the gRPC requests of .http files.
    Grpcurl,
}

/// Something a solution needs that is not on this machine yet.
#[derive(Debug, Clone, PartialEq)]
pub struct MissingResource {
    pub kind: ResourceKind,
    /// Channel ("9.0") or workload id ("maui").
    pub id: String,
    pub title: String,
    pub reason: String,
}

impl MissingResource {
    /// Stable key, used to remember "don't ask again" choices.
    pub fn key(&self) -> String {
        format!("{:?}:{}", self.kind, self.id)
    }
}

/// Compares what the projects of a solution target with what is installed and lists the
/// SDKs, runtimes and workloads the IDE should offer to download into the workspace.
pub fn analyze(solution: &Solution, installation: Option<&Installation>, workloads: Option<&[String]>) -> Vec<MissingResource> {
    let mut missing = Vec::new();
    let sdks = installation.map(|i| i.sdks()).unwrap_or_default();
    let core = installation.map(|i| i.runtimes("Microsoft.NETCore.App")).unwrap_or_default();
    let aspnet = installation.map(|i| i.runtimes("Microsoft.AspNetCore.App")).unwrap_or_default();

    let frameworks: Vec<(&super::project::Project, TargetFramework)> = solution
        .projects
        .iter()
        .flat_map(|p| p.target_frameworks.iter().map(move |f| (p, TargetFramework::parse(f))))
        .filter(|(_, f)| f.required_major().is_some())
        .collect();
    let names = |projects: Vec<&str>| {
        let mut unique: Vec<&str> = Vec::new();
        for name in projects {
            if !unique.contains(&name) {
                unique.push(name);
            }
        }
        unique.truncate(3);
        unique.join(", ")
    };

    // 1. An SDK at least as new as the newest target framework.
    let highest = frameworks.iter().map(|(_, f)| f.major).max().unwrap_or(0);
    let highest_sdk = sdks.iter().map(|s| s.major).max().unwrap_or(0);
    let mut sdk_missing = false;
    if solution.projects.iter().any(|p| p.is_dotnet()) && (sdks.is_empty() || highest_sdk < highest) {
        sdk_missing = true;
        let major = highest.max(MIN_MAJOR);
        let users = names(frameworks.iter().filter(|(_, f)| f.major == highest).map(|(p, _)| p.name.as_str()).collect());
        let reason = if sdks.is_empty() {
            "No .NET SDK was found on this machine. It is required to build, run and analyse the solution.".to_string()
        } else {
            format!("{users} targets .NET {highest} but the newest installed SDK is {highest_sdk}.")
        };
        missing.push(MissingResource { kind: ResourceKind::Sdk, id: format!("{major}.0"), title: format!(".NET {major} SDK"), reason });
    }

    // 2. A runtime for every framework that actually runs (apps and tests).
    let mut majors: Vec<u32> = frameworks
        .iter()
        .filter(|(p, f)| f.platform.is_empty() && (p.is_runnable() || p.kind == ProjectKind::Test))
        .map(|(_, f)| f.major)
        .collect();
    majors.sort_unstable();
    majors.dedup();
    for major in majors {
        if sdk_missing && major == highest {
            continue; // the SDK brings its runtime
        }
        let group: Vec<&super::project::Project> =
            frameworks.iter().filter(|(p, f)| f.major == major && f.platform.is_empty() && (p.is_runnable() || p.kind == ProjectKind::Test)).map(|(p, _)| *p).collect();
        if !core.iter().any(|r| r.major == major) {
            missing.push(MissingResource {
                kind: ResourceKind::Runtime,
                id: format!("{major}.0"),
                title: format!(".NET {major} Runtime"),
                reason: format!("Needed to run {} (targets net{major}.0).", names(group.iter().map(|p| p.name.as_str()).collect())),
            });
        }
        let web: Vec<&str> = group.iter().filter(|p| p.is_web()).map(|p| p.name.as_str()).collect();
        if !web.is_empty() && !aspnet.iter().any(|r| r.major == major) {
            missing.push(MissingResource {
                kind: ResourceKind::AspNetCoreRuntime,
                id: format!("{major}.0"),
                title: format!("ASP.NET Core {major} Runtime"),
                reason: format!("Needed to run the web project {}.", names(web)),
            });
        }
    }

    // 3. Workloads.
    if let Some(workloads) = workloads {
        let maui: Vec<&str> =
            solution.projects.iter().filter(|p| matches!(p.kind, ProjectKind::Maui | ProjectKind::MauiBlazor)).map(|p| p.name.as_str()).collect();
        if !maui.is_empty() && !workloads.iter().any(|w| w.starts_with("maui")) {
            missing.push(MissingResource {
                kind: ResourceKind::Workload,
                id: "maui".into(),
                title: ".NET MAUI workload".into(),
                reason: format!("Required to build {}.", names(maui)),
            });
        }
    }
    missing
}

// ------------------------------------------------------------- language server

/// The C# language server is Microsoft's Roslyn server. It is published on nuget.org as a
/// .NET tool whose real payload lives in one package per platform
/// (`roslyn-language-server.win-x64`…). NextIDE downloads that package directly and unpacks
/// its tool folder into `workspace/tools/roslyn-language-server`: no `dotnet tool install`,
/// so it works with any SDK version and does not depend on how a given SDK creates tool shims.
pub const LANGUAGE_SERVER_PACKAGE: &str = "roslyn-language-server";
const NUGET_FLAT_CONTAINER: &str = "https://api.nuget.org/v3-flatcontainer";

pub fn language_server_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join(LANGUAGE_SERVER_PACKAGE)
}

/// How to start the language server.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerLaunch {
    /// A framework-dependent assembly, run with `dotnet <dll>`.
    Assembly(PathBuf),
    /// A native launcher (layout left by older NextIDE versions that used `dotnet tool install`).
    Executable(PathBuf),
}

/// The server assembly itself. (`roslyn-language-server.dll` in the same package is only a
/// thin client that spawns it as a native child process; starting the server directly
/// removes that indirection.)
pub const LANGUAGE_SERVER_ASSEMBLY: &str = "Microsoft.CodeAnalysis.LanguageServer.dll";

pub fn language_server(paths: &WorkspacePaths) -> Option<ServerLaunch> {
    let dir = language_server_dir(paths);
    let assembly = dir.join(LANGUAGE_SERVER_ASSEMBLY);
    if assembly.is_file() {
        return Some(ServerLaunch::Assembly(assembly));
    }
    let shim = dir.join(if cfg!(windows) { "roslyn-language-server.exe" } else { "roslyn-language-server" });
    shim.is_file().then_some(ServerLaunch::Executable(shim))
}

pub fn language_server_executable(paths: &WorkspacePaths) -> Option<PathBuf> {
    language_server(paths).map(|launch| match launch {
        ServerLaunch::Assembly(path) | ServerLaunch::Executable(path) => path,
    })
}

/// The newest published version of a NuGet package (prereleases included).
pub fn latest_package_version(package: &str) -> Res<String> {
    let index = http_get_json(&format!("{NUGET_FLAT_CONTAINER}/{}/index.json", package.to_lowercase()))?;
    index
        .get("versions")
        .and_then(|v| v.as_array())
        .and_then(|versions| versions.last())
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("{package} is not published on nuget.org."))
}

/// Downloads the language server for this platform into the workspace. Returns its version.
pub fn install_language_server(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<String> {
    let package = format!("{LANGUAGE_SERVER_PACKAGE}.{}", current_rid()).to_lowercase();
    let version = latest_package_version(&package)?;
    let url = format!("{NUGET_FLAT_CONTAINER}/{package}/{version}/{package}.{version}.nupkg");
    paths.ensure_created().map_err(err)?;
    let archive = paths.downloads.join(format!("{package}.{version}.nupkg.partial"));
    let staging = paths.tools.join(format!("{LANGUAGE_SERVER_PACKAGE}.new"));
    let result = (|| {
        download_file(&url, &archive, cancel, progress)?;
        progress(InstallProgress::Extracting);
        let _ = std::fs::remove_dir_all(&staging);
        extract_tool_folder(&archive, &staging, cancel)?;
        if !staging.join(LANGUAGE_SERVER_ASSEMBLY).is_file() {
            return Err(format!("{package} {version} does not contain {LANGUAGE_SERVER_ASSEMBLY}."));
        }
        std::fs::write(staging.join("version.txt"), &version).map_err(err)?;
        // Swap in the new version (the old folder may hold a previous install or a broken one).
        let target = language_server_dir(paths);
        if target.exists() {
            std::fs::remove_dir_all(&target).map_err(|e| format!("Could not replace {}: {e}. Is the language server still running?", target.display()))?;
        }
        std::fs::rename(&staging, &target).map_err(err)?;
        Ok(version.clone())
    })();
    let _ = std::fs::remove_file(&archive);
    let _ = std::fs::remove_dir_all(&staging);
    result
}

pub fn language_server_version(paths: &WorkspacePaths) -> Option<String> {
    std::fs::read_to_string(language_server_dir(paths).join("version.txt")).ok().map(|v| v.trim().to_string())
}

/// Unpacks the tool folder of a .NET tool package (the folder that holds
/// `DotnetToolSettings.xml`, e.g. `tools/net10.0/win-x64/`) into `destination`.
pub fn extract_tool_folder(archive: &Path, destination: &Path, cancel: &CancelToken) -> Res<()> {
    let file = std::fs::File::open(archive).map_err(err)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("The package is not a valid archive: {e}"))?;
    let settings = (0..zip.len())
        .filter_map(|index| zip.by_index(index).ok().and_then(|entry| entry.name().ok().map(|n| n.replace('\\', "/"))))
        .filter(|name| name.starts_with("tools/") && name.ends_with("/DotnetToolSettings.xml"))
        .min_by_key(|name| name.len())
        .ok_or("The package does not contain a .NET tool.")?;
    let prefix = settings.trim_end_matches("DotnetToolSettings.xml").to_string();

    std::fs::create_dir_all(destination).map_err(err)?;
    for index in 0..zip.len() {
        if cancel.is_cancelled() {
            return Err("Cancelled.".into());
        }
        let mut entry = zip.by_index(index).map_err(err)?;
        let name = entry.name().map_err(err)?.replace('\\', "/");
        let Some(relative) = name.strip_prefix(&prefix) else { continue };
        if relative.is_empty() {
            continue;
        }
        // Refuse anything that would escape the destination.
        let mut target = destination.to_path_buf();
        for part in relative.split('/').filter(|p| !p.is_empty()) {
            if part == ".." || part.contains(':') {
                return Err("The package contains an unsafe path.".into());
            }
            target.push(part);
        }
        if name.ends_with('/') {
            std::fs::create_dir_all(&target).map_err(err)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        let mut out = std::fs::File::create(&target).map_err(err)?;
        std::io::copy(&mut entry, &mut out).map_err(err)?;
        // Packages built on Windows carry no Unix permissions: native launchers (files without
        // an extension, like `Microsoft.CodeAnalysis.LanguageServer`) must be executable.
        #[cfg(unix)]
        if target.extension().is_none() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------- debugger

/// The debugger is netcoredbg (MIT, by Samsung), installed on demand into
/// `workspace/tools/netcoredbg` from its GitHub releases.
pub fn debugger_executable(paths: &WorkspacePaths) -> Option<PathBuf> {
    let path = paths.tools.join("netcoredbg").join(if cfg!(windows) { "netcoredbg.exe" } else { "netcoredbg" });
    path.is_file().then_some(path)
}

pub fn debugger_archive_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("netcoredbg-win64.zip"),
        ("linux", "x86_64") => Some("netcoredbg-linux-amd64.tar.gz"),
        ("linux", "aarch64") => Some("netcoredbg-linux-arm64.tar.gz"),
        ("macos", _) => Some("netcoredbg-osx-amd64.tar.gz"),
        _ => None,
    }
}

/// Downloads and unpacks the debugger (the archive contains a top-level `netcoredbg` folder).
pub fn install_debugger(paths: &WorkspacePaths, cancel: &CancelToken, progress: &dyn Fn(InstallProgress)) -> Res<()> {
    let name = debugger_archive_name().ok_or("No debugger build is published for this platform.")?;
    let url = std::env::var("NEXTIDE_DEBUGGER_URL").unwrap_or_else(|_| format!("https://github.com/Samsung/netcoredbg/releases/latest/download/{name}"));
    paths.ensure_created().map_err(err)?;
    let partial = paths.downloads.join(format!("{name}.partial"));
    let result = (|| {
        download_file(&url, &partial, cancel, progress)?;
        progress(InstallProgress::Extracting);
        extract(&partial, &paths.tools, name.ends_with(".zip"), cancel)?;
        debugger_executable(paths).map(|_| ()).ok_or_else(|| "The debugger archive did not contain netcoredbg.".to_string())
    })();
    let _ = std::fs::remove_file(&partial);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;
    use crate::core::project::read_project;

    fn fake_installation(dir: &TempDir, sdks: &[&str], runtimes: &[&str], aspnet: &[&str]) -> Installation {
        let root = dir.0.join("dotnet");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(if cfg!(windows) { "dotnet.exe" } else { "dotnet" }), "").unwrap();
        for v in sdks {
            std::fs::create_dir_all(root.join("sdk").join(v)).unwrap();
        }
        for v in runtimes {
            std::fs::create_dir_all(root.join("shared/Microsoft.NETCore.App").join(v)).unwrap();
        }
        for v in aspnet {
            std::fs::create_dir_all(root.join("shared/Microsoft.AspNetCore.App").join(v)).unwrap();
        }
        Installation { root, in_workspace: true }
    }

    fn solution(dir: &TempDir, projects: &[(&str, &str)]) -> Solution {
        let projects = projects.iter().map(|(name, xml)| read_project(&dir.file(&format!("{name}/{name}.csproj"), xml), "")).collect();
        Solution { name: "S".into(), path: dir.0.clone(), root: dir.0.clone(), source: crate::core::project::SolutionSource::Folder, projects }
    }

    #[test]
    fn installed_versions_are_listed_newest_first() {
        let dir = TempDir::new();
        let installation = fake_installation(&dir, &["8.0.404", "10.0.115", "11.0.100-preview.3.26207.1", "10.0.20"], &["10.0.15"], &[]);
        assert!(installation.is_usable());
        assert_eq!(installation.sdks().iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["11.0.100-preview.3.26207.1", "10.0.115", "10.0.20", "8.0.404"]);
        assert_eq!(installation.runtimes("Microsoft.NETCore.App")[0].major, 10);
    }

    #[test]
    fn child_processes_keep_everything_inside_the_workspace() {
        let dir = TempDir::new();
        let env = DotnetEnv::new(WorkspacePaths::new(&dir.0));
        let installation = Installation { root: dir.0.join("workspace/sdks/dotnet"), in_workspace: true };
        let vars = env.environment(Some(&installation));
        assert_eq!(vars["NUGET_PACKAGES"], dir.0.join("workspace/packages/nuget").to_string_lossy());
        assert_eq!(vars["NUGET_PLUGINS_CACHE_PATH"], dir.0.join("workspace/packages/plugins-cache").to_string_lossy());
        assert_eq!(vars["NUGET_SCRATCH"], dir.0.join("workspace/cache/nuget-scratch").to_string_lossy());
        assert_eq!(vars["DOTNET_CLI_HOME"], dir.0.join("workspace/cache/dotnet-home").to_string_lossy());
        assert_eq!(vars["DOTNET_ROOT"], installation.root.to_string_lossy());
        assert!(vars["PATH"].starts_with(&*installation.root.to_string_lossy()));
        assert_eq!(vars["DOTNET_CLI_TELEMETRY_OPTOUT"], "1");
    }

    #[test]
    fn release_metadata_is_parsed() {
        let index = serde_json::json!({ "releases-index": [
            { "channel-version": "11.0", "latest-release": "11.0.0", "latest-sdk": "11.0.100", "release-type": "sts", "support-phase": "active", "eol-date": "2028-05-12", "releases.json": "https://x/11.0/releases.json" },
            { "channel-version": "8.0", "latest-release": "8.0.22", "latest-sdk": "8.0.416", "release-type": "lts", "support-phase": "active", "releases.json": "https://x/8.0/releases.json" },
            { "channel-version": "10.0", "latest-release": "10.0.5", "latest-sdk": "10.0.105", "release-type": "lts", "support-phase": "active" },
            { "channel-version": "7.0", "latest-release": "7.0.20", "latest-sdk": "7.0.410", "release-type": "sts", "support-phase": "eol" },
        ]});
        let channels = parse_channels(&index);
        assert_eq!(channels.iter().map(|c| c.version.as_str()).collect::<Vec<_>>(), ["11.0", "10.0", "8.0"]);
        assert_eq!(channels[0].support_label(), "STS");
        assert_eq!(channels[2].support_label(), "LTS");

        let releases = serde_json::json!({ "releases": [
            { "release-version": "9.0.9", "sdk": { "version": "9.0.305", "files": [
                { "name": "dotnet-sdk-linux-x64.tar.gz", "rid": "linux-x64", "url": "https://x/sdk-linux.tar.gz", "hash": "abc" },
                { "name": "dotnet-sdk-win-x64.exe", "rid": "win-x64", "url": "https://x/sdk-win.exe", "hash": "def" },
                { "name": "dotnet-sdk-win-x64.zip", "rid": "win-x64", "url": "https://x/sdk-win.zip", "hash": "0123" },
            ]}, "aspnetcore-runtime": { "version": "9.0.9", "files": [
                { "name": "aspnetcore-runtime-win-x64.zip", "rid": "win-x64", "url": "https://x/aspnet-win.zip", "hash": "" },
            ]}},
            { "release-version": "9.0.8", "sdk": { "version": "9.0.304", "files": [] } },
        ]});
        let sdk = parse_download(&releases, Component::Sdk, "win-x64", ".zip").unwrap();
        assert_eq!((sdk.version.as_str(), sdk.url.as_str(), sdk.sha512.as_deref()), ("9.0.305", "https://x/sdk-win.zip", Some("0123")));
        assert_eq!(sdk.title(), ".NET SDK 9.0.305");
        assert_eq!(parse_download(&releases, Component::Sdk, "linux-x64", ".tar.gz").unwrap().file_name, "dotnet-sdk-linux-x64.tar.gz");
        assert_eq!(parse_download(&releases, Component::AspNetCoreRuntime, "win-x64", ".zip").unwrap().sha512, None);
        assert!(parse_download(&releases, Component::Runtime, "win-x64", ".zip").is_none());

        let fallback = fallback_download("9.0", Component::AspNetCoreRuntime);
        assert!(fallback.url.starts_with("https://aka.ms/dotnet/9.0/aspnetcore-runtime-"));
        assert!(fallback.url.ends_with(archive_extension()) && fallback.sha512.is_none());
    }

    #[test]
    fn missing_resources_are_proposed_for_what_the_solution_targets() {
        const WEB9: &str = r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup><TargetFramework>net9.0</TargetFramework></PropertyGroup></Project>"#;
        const LIB8: &str = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>"#;
        const APP11: &str = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net11.0</TargetFramework></PropertyGroup></Project>"#;
        const MAUI: &str = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFrameworks>net10.0-android</TargetFrameworks><OutputType>Exe</OutputType><UseMaui>true</UseMaui></PropertyGroup></Project>"#;

        let dir = TempDir::new();
        let sln = solution(&dir, &[("Shop.Web", WEB9), ("Shop.Core", LIB8)]);

        // Nothing installed: one SDK (the newest needed) covers build and run.
        let none = analyze(&sln, None, None);
        assert_eq!(none.len(), 1);
        assert_eq!((none[0].kind.clone(), none[0].id.as_str(), none[0].title.as_str()), (ResourceKind::Sdk, "9.0", ".NET 9 SDK"));

        // SDK 10 builds net9.0, but running the web app needs the 9.0 runtimes. The net8.0 library needs nothing.
        let sdk10 = fake_installation(&dir, &["10.0.115"], &["10.0.15"], &["10.0.15"]);
        let partial = analyze(&sln, Some(&sdk10), Some(&[]));
        assert_eq!(partial.iter().map(|m| m.key()).collect::<Vec<_>>(), ["Runtime:9.0", "AspNetCoreRuntime:9.0"]);
        assert!(partial[1].reason.contains("Shop.Web"));

        // Everything present.
        let dir2 = TempDir::new();
        let full = fake_installation(&dir2, &["10.0.115"], &["9.0.9", "10.0.15"], &["9.0.9"]);
        assert!(analyze(&sln, Some(&full), Some(&[])).is_empty());

        // A newer target framework than any SDK, and a MAUI app without the workload.
        let sln2 = solution(&dir2, &[("Next", APP11), ("Mobile", MAUI)]);
        let needs = analyze(&sln2, Some(&full), Some(&["wasm-tools".to_string()]));
        assert_eq!(needs.iter().map(|m| m.key()).collect::<Vec<_>>(), ["Sdk:11.0", "Workload:maui"]);
        assert!(needs[0].reason.contains("Next targets .NET 11"));
        assert!(analyze(&sln2, Some(&full), Some(&["maui-android".to_string()])).iter().all(|m| m.kind != ResourceKind::Workload));
    }

    #[test]
    fn workload_list_output_is_parsed() {
        let output = "\nInstalled Workload Id      Manifest Version       Installation Source\n--------------------------------------------------------------------\nmaui-android               10.0.1/10.0.100        SDK 10.0.100\nwasm-tools                 10.0.1/10.0.100        SDK 10.0.100\n\nUse `dotnet workload search` to find additional workloads to install.\n";
        assert_eq!(parse_workload_list(output), ["maui-android", "wasm-tools"]);
        assert!(parse_workload_list("No workloads installed.").is_empty());
    }

    #[test]
    fn tool_packages_are_unpacked_from_their_tool_folder() {
        let dir = TempDir::new();
        let archive = dir.0.join("tool.nupkg");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            for (name, body) in [
                ("roslyn-language-server.win-x64.nuspec", "<package/>"),
                ("tools/net10.0/win-x64/DotnetToolSettings.xml", "<DotNetCliTool/>"),
                ("tools/net10.0/win-x64/Microsoft.CodeAnalysis.LanguageServer.dll", "server"),
                ("tools/net10.0/win-x64/BuildHost-netcore/BuildHost.dll", "host"),
                ("_rels/.rels", "x"),
            ] {
                writer.start_file(name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        let out = dir.0.join("server");
        extract_tool_folder(&archive, &out, &CancelToken::new()).unwrap();
        assert_eq!(std::fs::read_to_string(out.join(LANGUAGE_SERVER_ASSEMBLY)).unwrap(), "server");
        assert_eq!(std::fs::read_to_string(out.join("BuildHost-netcore/BuildHost.dll")).unwrap(), "host");
        assert!(!out.join("_rels").exists() && !out.join("roslyn-language-server.win-x64.nuspec").exists());

        // Detection: the unpacked assembly is preferred over a legacy launcher.
        let paths = WorkspacePaths::new(&dir.0);
        assert!(language_server(&paths).is_none());
        std::fs::create_dir_all(language_server_dir(&paths)).unwrap();
        std::fs::write(language_server_dir(&paths).join(LANGUAGE_SERVER_ASSEMBLY), "").unwrap();
        assert!(matches!(language_server(&paths), Some(ServerLaunch::Assembly(_))));
    }

    /// Downloads the real server from nuget.org: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn downloads_the_real_language_server() {
        let dir = TempDir::new();
        let paths = WorkspacePaths::new(&dir.0);
        let version = install_language_server(&paths, &CancelToken::new(), &|_| {}).unwrap();
        assert!(!version.is_empty());
        assert_eq!(language_server_version(&paths).as_deref(), Some(version.as_str()));
        assert!(matches!(language_server(&paths), Some(ServerLaunch::Assembly(_))));
    }

    #[test]
    fn archives_are_extracted_into_the_dotnet_root() {
        let dir = TempDir::new();
        let archive = dir.0.join("sdk.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            writer.add_directory("sdk/9.0.305/", options).unwrap();
            writer.start_file("sdk/9.0.305/dotnet.dll", options).unwrap();
            writer.write_all(b"sdk").unwrap();
            writer.start_file("dotnet.exe", options).unwrap();
            writer.write_all(b"host").unwrap();
            writer.finish().unwrap();
        }
        let root = dir.0.join("workspace/sdks/dotnet");
        extract(&archive, &root, true, &CancelToken::new()).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("sdk/9.0.305/dotnet.dll")).unwrap(), "sdk");
        assert!(root.join("dotnet.exe").is_file());
    }
}
