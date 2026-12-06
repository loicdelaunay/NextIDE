//! Docker through its command line: containers, images, volumes, networks and Compose projects
//! read from `--format json` output, the command lines of the actions (start, stop, logs, exec,
//! build, run, compose up/down…), Compose file detection, and a multi-stage Dockerfile and
//! `.dockerignore` generated for a .NET project.

use super::project::{Project, TargetFramework};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    /// running, exited, paused, created, restarting, dead.
    pub state: String,
    /// "Up 5 minutes", "Exited (0) 2 hours ago".
    pub status: String,
    pub ports: String,
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
}

impl Container {
    pub fn is_running(&self) -> bool {
        self.state == "running" || self.state == "restarting"
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Image {
    pub id: String,
    pub repository: String,
    pub tag: String,
    pub size: String,
    pub created: String,
}

impl Image {
    /// `repo:tag`, or the id for dangling images.
    pub fn reference(&self) -> String {
        if self.repository.is_empty() || self.repository == "<none>" {
            self.id.clone()
        } else if self.tag.is_empty() || self.tag == "<none>" {
            self.repository.clone()
        } else {
            format!("{}:{}", self.repository, self.tag)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Network {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComposeProject {
    pub name: String,
    /// "running(2)", "exited(1)".
    pub status: String,
    pub config_files: Vec<PathBuf>,
}

/// One JSON object per line (`docker ps --format '{{json .}}'`), or a JSON array.
fn json_items(text: &str) -> Vec<Value> {
    let trimmed = text.trim();
    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<Value>>(trimmed).unwrap_or_default();
    }
    trimmed.lines().filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok()).filter(|v| v.is_object()).collect()
}

fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// `a=1,b=2` labels.
fn label(labels: &str, key: &str) -> Option<String> {
    labels.split(',').find_map(|pair| pair.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.to_string()))
}

pub fn parse_containers(output: &str) -> Vec<Container> {
    json_items(output)
        .iter()
        .map(|v| {
            let labels = text(v, "Labels");
            Container {
                id: text(v, "ID"),
                name: text(v, "Names"),
                image: text(v, "Image"),
                state: text(v, "State").to_lowercase(),
                status: text(v, "Status"),
                ports: text(v, "Ports"),
                compose_project: label(&labels, "com.docker.compose.project"),
                compose_service: label(&labels, "com.docker.compose.service"),
            }
        })
        .collect()
}

pub fn parse_images(output: &str) -> Vec<Image> {
    json_items(output)
        .iter()
        .map(|v| Image { id: text(v, "ID"), repository: text(v, "Repository"), tag: text(v, "Tag"), size: text(v, "Size"), created: text(v, "CreatedSince") })
        .collect()
}

pub fn parse_volumes(output: &str) -> Vec<Volume> {
    json_items(output).iter().map(|v| Volume { name: text(v, "Name"), driver: text(v, "Driver"), mountpoint: text(v, "Mountpoint") }).collect()
}

pub fn parse_networks(output: &str) -> Vec<Network> {
    json_items(output).iter().map(|v| Network { id: text(v, "ID"), name: text(v, "Name"), driver: text(v, "Driver"), scope: text(v, "Scope") }).collect()
}

pub fn parse_compose_projects(output: &str) -> Vec<ComposeProject> {
    json_items(output)
        .iter()
        .map(|v| ComposeProject {
            name: text(v, "Name"),
            status: text(v, "Status"),
            config_files: text(v, "ConfigFiles").split(',').map(str::trim).filter(|f| !f.is_empty()).map(PathBuf::from).collect(),
        })
        .collect()
}

/// What went wrong when the CLI failed: no daemon, or something else.
#[derive(Debug, Clone, PartialEq)]
pub enum Problem {
    /// The `docker` command is not installed.
    NoCli,
    /// The CLI is there but the daemon does not answer (Docker Desktop not started…).
    NoDaemon(String),
    Other(String),
}

impl Problem {
    pub fn from_stderr(stderr: &str) -> Self {
        let lower = stderr.to_lowercase();
        if lower.contains("cannot connect to the docker daemon") || lower.contains("is the docker daemon running") || lower.contains("error during connect") || lower.contains("docker_engine") || lower.contains("permission denied while trying to connect") {
            Problem::NoDaemon(stderr.trim().to_string())
        } else {
            Problem::Other(stderr.trim().to_string())
        }
    }

    pub fn message(&self) -> String {
        match self {
            Problem::NoCli => "The docker command was not found. Install Docker Desktop (Windows, macOS) or Docker Engine (Linux) and open the window again.".into(),
            Problem::NoDaemon(detail) => format!("Docker is installed but its daemon does not answer: start Docker Desktop, or the docker service (sudo systemctl start docker).\n{detail}"),
            Problem::Other(detail) => detail.clone(),
        }
    }
}

/// A Compose file: `compose.yaml`, `docker-compose.yml`, `docker-compose.override.yml`…
pub fn is_compose_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    (name.starts_with("docker-compose") || name.starts_with("compose")) && (name.ends_with(".yml") || name.ends_with(".yaml"))
}

/// A Dockerfile: `Dockerfile`, `Dockerfile.dev`, `api.Dockerfile`, `*.dockerfile`.
pub fn is_dockerfile(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name == "dockerfile" || name.starts_with("dockerfile.") || name.ends_with(".dockerfile")
}

/// The services of a Compose file (top-level `services:` keys) with their 0-based line.
pub fn compose_services(text: &str) -> Vec<(String, usize)> {
    let mut services = Vec::new();
    let mut inside = false;
    let mut indent: Option<usize> = None;
    for (line_number, line) in text.lines().enumerate() {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() || trimmed.trim_start().starts_with('#') {
            continue;
        }
        let depth = trimmed.len() - trimmed.trim_start().len();
        if depth == 0 {
            inside = trimmed.starts_with("services:");
            indent = None;
            continue;
        }
        if !inside {
            continue;
        }
        let level = *indent.get_or_insert(depth);
        if depth == level {
            if let Some(name) = trimmed.trim().strip_suffix(':').or_else(|| trimmed.trim().split_once(':').map(|(k, _)| k)) {
                let name = name.trim().trim_matches(|c| c == '"' || c == '\'');
                if !name.is_empty() {
                    services.push((name.to_string(), line_number));
                }
            }
        }
    }
    services
}

// ------------------------------------------------------------------ command lines

/// Arguments of `docker` for an action on a container.
pub fn container_command(action: &str, id: &str) -> Vec<String> {
    let s = |v: &str| v.to_string();
    match action {
        "logs" => vec![s("logs"), s("--follow"), s("--tail"), s("200"), s(id)],
        "exec" => vec![s("exec"), s("-it"), s(id), s("sh"), s("-c"), s("command -v bash >/dev/null && exec bash || exec sh")],
        "remove" => vec![s("rm"), s("--force"), s(id)],
        other => vec![s(other), s(id)],
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunOptions {
    pub image: String,
    pub name: String,
    /// `8080:80` each.
    pub ports: Vec<String>,
    /// `KEY=value` each.
    pub environment: Vec<String>,
    pub remove: bool,
    pub detach: bool,
}

pub fn run_arguments(options: &RunOptions) -> Vec<String> {
    let mut args = vec!["run".to_string()];
    if options.remove {
        args.push("--rm".into());
    }
    args.push(if options.detach { "-d" } else { "-it" }.into());
    if !options.name.trim().is_empty() {
        args.extend(["--name".into(), options.name.trim().to_string()]);
    }
    for port in options.ports.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        args.extend(["-p".into(), port.to_string()]);
    }
    for variable in options.environment.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        args.extend(["-e".into(), variable.to_string()]);
    }
    args.push(options.image.trim().to_string());
    args
}

pub fn build_arguments(dockerfile: &Path, context: &Path, tag: &str) -> Vec<String> {
    let mut args = vec!["build".to_string()];
    if !tag.trim().is_empty() {
        args.extend(["-t".into(), tag.trim().to_string()]);
    }
    args.extend(["-f".into(), dockerfile.to_string_lossy().to_string(), context.to_string_lossy().to_string()]);
    args
}

/// `docker compose -f <file> <verb…>`.
pub fn compose_arguments(file: &Path, verb: &[&str]) -> Vec<String> {
    let mut args = vec!["compose".to_string(), "-f".to_string(), file.to_string_lossy().to_string()];
    args.extend(verb.iter().map(|v| v.to_string()));
    args
}

/// A command line for the integrated terminal (quoted where needed).
pub fn command_line(args: &[String]) -> String {
    std::iter::once("docker".to_string()).chain(args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ")
}

pub fn quote(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=,@%+".contains(c)) {
        arg.to_string()
    } else if cfg!(windows) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// A default image tag for a Dockerfile: its folder's name, lower case.
pub fn default_tag(dockerfile: &Path) -> String {
    let folder = dockerfile.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("app");
    let tag: String = folder.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' }).collect();
    format!("{}:dev", tag.trim_matches('-'))
}

/// The ports a Dockerfile exposes (`EXPOSE 8080 8081/tcp`).
pub fn exposed_ports(dockerfile_text: &str) -> Vec<String> {
    dockerfile_text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("EXPOSE ").or_else(|| l.trim().strip_prefix("expose ")))
        .flat_map(|rest| rest.split_whitespace().map(|p| p.split('/').next().unwrap_or(p).to_string()).collect::<Vec<_>>())
        .filter(|p| p.chars().all(|c| c.is_ascii_digit()))
        .collect()
}

// ------------------------------------------------------------- Dockerfile generation

/// The newest modern .NET version a project targets (8 when unknown).
fn dotnet_major(project: &Project) -> u32 {
    project.target_frameworks.iter().filter_map(|f| TargetFramework::parse(f).required_major()).max().unwrap_or(8)
}

/// A multi-stage Dockerfile for a .NET project. `context` is the build context (the
/// solution's folder), so that referenced projects can be copied; `references` are the
/// project files the project depends on, transitively.
pub fn dotnet_dockerfile(project: &Project, context: &Path, references: &[PathBuf]) -> String {
    let major = dotnet_major(project);
    let relative = |path: &Path| path.strip_prefix(context).unwrap_or(path).to_string_lossy().replace('\\', "/");
    let project_file = relative(&project.path);
    let project_dir = relative(project.dir());
    let runtime = if project.is_web() { "aspnet" } else { "runtime" };
    let name = project.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let assembly = project.path.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let dir_of = |file: &str| file.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_default();
    let mut out = String::new();
    out.push_str(&format!("# Build: docker build -t {} -f {}/Dockerfile .   (from {})\n", assembly.to_lowercase(), if project_dir.is_empty() { "." } else { &project_dir }, context.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| ".".into())));
    out.push_str(&format!("FROM mcr.microsoft.com/dotnet/sdk:{major}.0 AS build\nARG BUILD_CONFIGURATION=Release\nWORKDIR /src\n"));
    out.push_str("# The project files first: the restore layer stays cached until one of them changes.\n");
    out.push_str(&format!("COPY [\"{project_file}\", \"{}\"]\n", dir_of(&project_file)));
    for reference in references {
        let file = relative(reference);
        out.push_str(&format!("COPY [\"{file}\", \"{}\"]\n", dir_of(&file)));
    }
    out.push_str(&format!("RUN dotnet restore \"{project_file}\"\n"));
    out.push_str("COPY . .\n");
    out.push_str(&format!("WORKDIR \"/src/{project_dir}\"\n"));
    // A multi-targeted project needs -f to publish (NETSDK1129): the image runs the newest one.
    let framework = match project.target_frameworks.as_slice() {
        [_, _, ..] => project.target_frameworks.iter().max_by_key(|f| TargetFramework::parse(f).required_major().unwrap_or(0)).map(|f| format!(" -f {f}")).unwrap_or_default(),
        _ => String::new(),
    };
    out.push_str(&format!("RUN dotnet publish \"{name}\"{framework} -c $BUILD_CONFIGURATION -o /app/publish /p:UseAppHost=false\n\n"));
    out.push_str(&format!("FROM mcr.microsoft.com/dotnet/{runtime}:{major}.0 AS final\nWORKDIR /app\n"));
    if project.is_web() {
        out.push_str(if major >= 8 { "EXPOSE 8080\n" } else { "EXPOSE 80\n" });
    }
    out.push_str("COPY --from=build /app/publish .\n");
    if major >= 8 {
        // The .NET 8+ images have a non-root user, `app`.
        out.push_str("USER $APP_UID\n");
    } else {
        out.push_str("RUN adduser --disabled-password --gecos \"\" app && chown -R app /app\nUSER app\n");
    }
    out.push_str(&format!("ENTRYPOINT [\"dotnet\", \"{assembly}.dll\"]\n"));
    out
}

pub const DOCKERIGNORE: &str = "**/.classpath
**/.dockerignore
**/.env
**/.git
**/.gitignore
**/.project
**/.settings
**/.toolstarget
**/.vs
**/.vscode
**/.idea
**/*.*proj.user
**/*.dbmdl
**/*.jfm
**/azds.yaml
**/bin
**/charts
**/docker-compose*
**/compose*
**/Dockerfile*
**/node_modules
**/npm-debug.log
**/obj
**/secrets.dev.yaml
**/values.dev.yaml
LICENSE
README.md
";

/// The project files a project references, transitively (for the restore layer).
pub fn transitive_references(project: &Project, all: &[Project]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<PathBuf> = project.project_refs.clone();
    while let Some(next) = pending.pop() {
        if found.iter().any(|f| super::paths::same_path(f, &next)) || super::paths::same_path(&next, &project.path) {
            continue;
        }
        if let Some(p) = all.iter().find(|p| super::paths::same_path(&p.path, &next)) {
            pending.extend(p.project_refs.iter().cloned());
        }
        found.push(next);
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::project::ProjectKind;

    const PS: &str = r#"{"Command":"\"sleep 3000\"","CreatedAt":"2026-12-06 15:37:40 +0000 UTC","HealthStatus":"none","ID":"f88b751bb8bd","Image":"alpine:3.20","Labels":"com.docker.compose.config-hash=1860a3,com.docker.compose.container-number=1,com.docker.compose.project=compose,com.docker.compose.service=cache,com.docker.compose.version=5.7.1","LocalVolumes":"0","Mounts":"","Names":"compose-cache-1","Networks":"host","Platform":null,"Ports":"","RunningFor":"Less than a second ago","Size":"0B (virtual 7.8MB)","State":"running","Status":"Up Less than a second"}
{"Command":"\"docker-entrypoint.s…\"","CreatedAt":"2026-12-01 10:00:00 +0000 UTC","ID":"0a1b2c3d4e5f","Image":"postgres:16","Labels":"","Names":"db","Ports":"0.0.0.0:5432->5432/tcp, [::]:5432->5432/tcp","State":"exited","Status":"Exited (0) 2 hours ago"}
"#;

    #[test]
    fn cli_json_output_is_parsed() {
        let containers = parse_containers(PS);
        assert_eq!(containers.len(), 2);
        assert_eq!((containers[0].name.as_str(), containers[0].compose_project.as_deref(), containers[0].compose_service.as_deref()), ("compose-cache-1", Some("compose"), Some("cache")));
        assert!(containers[0].is_running() && !containers[1].is_running());
        assert_eq!(containers[1].ports, "0.0.0.0:5432->5432/tcp, [::]:5432->5432/tcp");

        let images = parse_images(r#"{"Containers":"1","CreatedAt":"2026-04-16 23:53:26 +0000 UTC","CreatedSince":"7 months ago","Digest":"<none>","ID":"bf8527eb54c3","Repository":"alpine","SharedSize":"N/A","Size":"7.8MB","Tag":"3.20","UniqueSize":"N/A"}
{"ID":"1234abcd","Repository":"<none>","Tag":"<none>","Size":"120MB","CreatedSince":"2 days ago"}"#);
        assert_eq!(images[0].reference(), "alpine:3.20");
        assert_eq!(images[1].reference(), "1234abcd");
        let volumes = parse_volumes(r#"{"Availability":"N/A","Driver":"local","Group":"N/A","Labels":"","Mountpoint":"/var/lib/docker/volumes/data1/_data","Name":"data1","Scope":"local"}"#);
        assert_eq!((volumes[0].name.as_str(), volumes[0].driver.as_str()), ("data1", "local"));
        let networks = parse_networks(r#"{"CreatedAt":"2026-12-06 15:36:38 +0000 UTC","Driver":"host","ID":"5492c35c651a","IPv4":"true","Name":"host","Scope":"local"}"#);
        assert_eq!(networks[0].name, "host");
        let compose = parse_compose_projects(r#"[{"Name":"shop","Status":"running(2)","ConfigFiles":"/src/shop/compose.yaml,/src/shop/compose.override.yaml"}]"#);
        assert_eq!(compose[0].config_files.len(), 2);
        assert_eq!(compose[0].status, "running(2)");
        assert!(parse_compose_projects("[]").is_empty());
        assert!(parse_containers("").is_empty());

        assert!(matches!(Problem::from_stderr("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"), Problem::NoDaemon(_)));
        assert!(matches!(Problem::from_stderr("error during connect: Get \"http://%2F%2F.%2Fpipe%2FdockerDesktopLinuxEngine/v1.47/containers/json\""), Problem::NoDaemon(_)));
        assert!(matches!(Problem::from_stderr("Error: No such container: x"), Problem::Other(_)));
    }

    #[test]
    fn files_and_command_lines() {
        assert!(is_compose_file(Path::new("/s/docker-compose.yml")) && is_compose_file(Path::new("compose.yaml")) && is_compose_file(Path::new("docker-compose.override.yaml")));
        assert!(!is_compose_file(Path::new("composer.json")) && !is_compose_file(Path::new("app.yml")));
        assert!(is_dockerfile(Path::new("/s/Api/Dockerfile")) && is_dockerfile(Path::new("Dockerfile.dev")) && is_dockerfile(Path::new("api.dockerfile")));
        assert!(!is_dockerfile(Path::new("Dockerfiles.md")));

        let compose = "version: '3.8'\nservices:\n  # the API\n  api:\n    build: .\n    ports:\n      - \"8080:8080\"\n  db:\n    image: postgres\nvolumes:\n  data:\n";
        assert_eq!(compose_services(compose), [("api".to_string(), 3), ("db".to_string(), 7)]);

        let run = run_arguments(&RunOptions { image: "api:dev".into(), name: "api".into(), ports: vec!["8080:8080".into(), " ".into()], environment: vec!["ASPNETCORE_ENVIRONMENT=Development".into()], remove: true, detach: false });
        assert_eq!(run, ["run", "--rm", "-it", "--name", "api", "-p", "8080:8080", "-e", "ASPNETCORE_ENVIRONMENT=Development", "api:dev"]);
        assert_eq!(build_arguments(Path::new("/s/Api/Dockerfile"), Path::new("/s"), "api:dev"), ["build", "-t", "api:dev", "-f", "/s/Api/Dockerfile", "/s"]);
        assert_eq!(compose_arguments(Path::new("/s/compose.yaml"), &["up", "--build"]), ["compose", "-f", "/s/compose.yaml", "up", "--build"]);
        assert_eq!(container_command("logs", "abc"), ["logs", "--follow", "--tail", "200", "abc"]);
        if !cfg!(windows) {
            assert_eq!(command_line(&["run".into(), "-e".into(), "A=b c".into(), "x:1".into()]), "docker run -e 'A=b c' x:1");
        }
        assert_eq!(default_tag(Path::new("/s/My Api/Dockerfile")), "my-api:dev");
        assert_eq!(exposed_ports("FROM x\nEXPOSE 8080 8081/tcp\n"), ["8080", "8081"]);
    }

    #[test]
    fn dockerfile_for_a_dotnet_project() {
        let project = |name: &str, dir: &str, sdk: &str, tfm: &str, refs: Vec<PathBuf>| Project {
            name: name.into(),
            path: PathBuf::from(format!("/s/{dir}/{name}.csproj")),
            sdk: sdk.into(),
            target_frameworks: vec![tfm.into()],
            output_type: "Exe".into(),
            kind: if sdk.ends_with("Web") { ProjectKind::AspNetCore } else { ProjectKind::Console },
            packages: vec![],
            project_refs: refs,
            solution_folder: String::new(),
            load_error: None,
        };
        let lib = project("Core", "src/Core", "Microsoft.NET.Sdk", "net10.0", vec![PathBuf::from("/s/src/Shared/Shared.csproj")]);
        let shared = project("Shared", "src/Shared", "Microsoft.NET.Sdk", "net10.0", vec![]);
        let api = project("Api", "src/Api", "Microsoft.NET.Sdk.Web", "net10.0", vec![PathBuf::from("/s/src/Core/Core.csproj")]);
        let all = [api.clone(), lib, shared];
        let references = transitive_references(&api, &all);
        assert_eq!(references, [PathBuf::from("/s/src/Core/Core.csproj"), PathBuf::from("/s/src/Shared/Shared.csproj")]);
        let text = dotnet_dockerfile(&api, Path::new("/s"), &references);
        assert!(text.contains("FROM mcr.microsoft.com/dotnet/sdk:10.0 AS build"));
        assert!(text.contains("COPY [\"src/Api/Api.csproj\", \"src/Api/\"]\nCOPY [\"src/Core/Core.csproj\", \"src/Core/\"]\nCOPY [\"src/Shared/Shared.csproj\", \"src/Shared/\"]\nRUN dotnet restore \"src/Api/Api.csproj\""));
        assert!(text.contains("FROM mcr.microsoft.com/dotnet/aspnet:10.0 AS final") && text.contains("EXPOSE 8080") && text.contains("USER $APP_UID"));
        assert!(text.ends_with("ENTRYPOINT [\"dotnet\", \"Api.dll\"]\n"));
        assert_eq!(exposed_ports(&text), ["8080"]);

        let old = project("Tool", "Tool", "Microsoft.NET.Sdk", "net6.0", vec![]);
        let text = dotnet_dockerfile(&old, Path::new("/s"), &[]);
        assert!(text.contains("dotnet/runtime:6.0") && text.contains("USER app") && !text.contains("EXPOSE"));
        assert!(text.contains("RUN dotnet publish \"Tool.csproj\" -c $BUILD_CONFIGURATION"));

        let mut multi = project("Web", "Web", "Microsoft.NET.Sdk.Web", "net8.0", vec![]);
        multi.target_frameworks = vec!["net10.0".into(), "net8.0".into()];
        let text = dotnet_dockerfile(&multi, Path::new("/s"), &[]);
        assert!(text.contains("sdk:10.0 AS build") && text.contains("RUN dotnet publish \"Web.csproj\" -f net10.0 -c $BUILD_CONFIGURATION"));
    }
}
