//! Project creation with `dotnet new`, for every framework from .NET 8 to .NET 11.

use super::process::{self, CancelToken};
use super::project::ProjectKind;
use super::sdk::DotnetEnv;
use super::Res;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const FRAMEWORKS: [&str; 4] = ["net11.0", "net10.0", "net9.0", "net8.0"];

#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    pub id: &'static str,
    pub short_name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub kind: ProjectKind,
    pub workload: Option<&'static str>,
    pub extra_args: &'static [&'static str],
}

const fn template(id: &'static str, short_name: &'static str, title: &'static str, description: &'static str, category: &'static str, kind: ProjectKind) -> Template {
    Template { id, short_name, title, description, category, kind, workload: None, extra_args: &[] }
}

pub const TEMPLATES: &[Template] = &[
    template("console", "console", "Console App", "Command-line application with top-level statements", "General", ProjectKind::Console),
    template("classlib", "classlib", "Class Library", "Reusable library of types and logic", "General", ProjectKind::Library),
    template("worker", "worker", "Worker Service", "Long-running background service on the generic host", "General", ProjectKind::Worker),
    template("webapi", "webapi", "ASP.NET Core Web API", "Minimal API with OpenAPI", "ASP.NET Core", ProjectKind::AspNetCore),
    Template { extra_args: &["--use-controllers"], ..template("webapi-controllers", "webapi", "Web API (controllers)", "REST API built with MVC controllers", "ASP.NET Core", ProjectKind::AspNetCore) },
    template("mvc", "mvc", "ASP.NET Core MVC", "Web app with Models, Views and Controllers", "ASP.NET Core", ProjectKind::AspNetCore),
    template("razor", "webapp", "Razor Pages", "Page-focused server-rendered web app", "ASP.NET Core", ProjectKind::AspNetCore),
    template("web", "web", "ASP.NET Core Empty", "Empty web host to build on", "ASP.NET Core", ProjectKind::AspNetCore),
    template("grpc", "grpc", "gRPC Service", "High-performance RPC service", "ASP.NET Core", ProjectKind::AspNetCore),
    template("blazor", "blazor", "Blazor Web App", "Full-stack web UI with server and WebAssembly interactivity", "Blazor", ProjectKind::Blazor),
    template("blazorwasm", "blazorwasm", "Blazor WebAssembly", "Standalone client-side app running on WebAssembly", "Blazor", ProjectKind::BlazorWebAssembly),
    template("razorclasslib", "razorclasslib", "Razor Class Library", "Shareable Razor components", "Blazor", ProjectKind::Library),
    Template { workload: Some("maui"), ..template("maui", "maui", ".NET MAUI App", "Native Android, iOS, macOS and Windows app", ".NET MAUI", ProjectKind::Maui) },
    Template { workload: Some("maui"), ..template("maui-blazor", "maui-blazor", "MAUI Blazor Hybrid", "Native app whose UI is built with Blazor", ".NET MAUI", ProjectKind::MauiBlazor) },
    Template { workload: Some("maui"), ..template("mauilib", "mauilib", "MAUI Class Library", "Library shared between MAUI apps", ".NET MAUI", ProjectKind::Library) },
    template("xunit", "xunit", "xUnit Tests", "Unit tests with xUnit", "Tests", ProjectKind::Test),
    template("nunit", "nunit", "NUnit Tests", "Unit tests with NUnit", "Tests", ProjectKind::Test),
    template("mstest", "mstest", "MSTest Tests", "Unit tests with MSTest", "Tests", ProjectKind::Test),
];

pub fn categories() -> Vec<&'static str> {
    let mut result: Vec<&str> = Vec::new();
    for t in TEMPLATES {
        if !result.contains(&t.category) {
            result.push(t.category);
        }
    }
    result
}

#[derive(Debug, Clone)]
pub struct NewProject {
    pub template: Template,
    pub name: String,
    pub location: PathBuf,
    pub framework: String,
    /// Create a new solution around the project…
    pub create_solution: bool,
    /// …or add the project to this existing solution.
    pub add_to_solution: Option<PathBuf>,
}

/// Checks a project name the way the CLI would reject it, before running anything.
pub fn validate_name(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("Enter a project name.");
    }
    if !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')) {
        return Some("Use letters, digits, dots, dashes and underscores only.");
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Some("The name cannot start or end with a dot.");
    }
    None
}

pub struct Plan {
    pub commands: Vec<Vec<String>>,
    /// What to open afterwards: the solution when there is one, else the project.
    pub solution: Option<PathBuf>,
    pub project: PathBuf,
}

pub fn plan(request: &NewProject) -> Plan {
    let text = |p: &Path| p.to_string_lossy().to_string();
    let mut commands = Vec::new();
    let (solution, project_dir) = if let Some(existing) = &request.add_to_solution {
        (Some(existing.clone()), existing.parent().unwrap_or(Path::new(".")).join(&request.name))
    } else if request.create_solution {
        let dir = request.location.join(&request.name);
        commands.push(vec!["new".into(), "sln".into(), "-n".into(), request.name.clone(), "-o".into(), text(&dir), "--format".into(), "sln".into()]);
        (Some(dir.join(format!("{}.sln", request.name))), dir.join(&request.name))
    } else {
        (None, request.location.join(&request.name))
    };

    let project = project_dir.join(format!("{}.csproj", request.name));
    let mut create = vec!["new".to_string(), request.template.short_name.to_string(), "-n".into(), request.name.clone(), "-o".into(), text(&project_dir), "-f".into(), request.framework.clone()];
    create.extend(request.template.extra_args.iter().map(|a| a.to_string()));
    commands.push(create);
    if let Some(solution) = &solution {
        commands.push(vec!["sln".into(), text(solution), "add".into(), text(&project)]);
    }
    Plan { commands, solution, project }
}

/// Runs the plan (blocking). Returns the path to open.
pub fn create(env: &DotnetEnv, request: &NewProject, cancel: &CancelToken, output: impl Fn(String) + Send + Sync + 'static) -> Res<PathBuf> {
    let plan = plan(request);
    std::fs::create_dir_all(&request.location).map_err(super::err)?;
    let output = Arc::new(output);
    for command in &plan.commands {
        let mut args: Vec<&str> = command.iter().map(String::as_str).collect();
        let mut code = run(env, &args, &request.location, cancel, output.clone())?;
        // SDK 8 does not know `dotnet new sln --format`; retry without it.
        if code != Some(0) && args.contains(&"--format") {
            args.truncate(args.len() - 2);
            code = run(env, &args, &request.location, cancel, output.clone())?;
        }
        match code {
            Some(0) => {}
            Some(code) => return Err(format!("`dotnet {}` failed with exit code {code}.", args.join(" "))),
            None => return Err("Cancelled.".into()),
        }
    }
    Ok(plan.solution.unwrap_or(plan.project))
}

fn run(env: &DotnetEnv, args: &[&str], cwd: &Path, cancel: &CancelToken, output: Arc<dyn Fn(String) + Send + Sync>) -> Res<Option<i32>> {
    let spec = env.dotnet(args, Some(cwd))?;
    output(format!("> {}", spec.display()));
    process::run(&spec, cancel, move |line, _| output(line.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_creates_solution_project_and_links_them() {
        let template = TEMPLATES.iter().find(|t| t.id == "webapi-controllers").unwrap().clone();
        let location = PathBuf::from("/work/projects");
        let plan = plan(&NewProject { template, name: "Shop.Api".into(), location: location.clone(), framework: "net9.0".into(), create_solution: true, add_to_solution: None });
        assert_eq!(plan.solution.as_deref(), Some(Path::new("/work/projects/Shop.Api/Shop.Api.sln")));
        assert_eq!(plan.project, Path::new("/work/projects/Shop.Api/Shop.Api/Shop.Api.csproj"));
        assert_eq!(plan.commands.len(), 3);
        // Compared as paths: Windows writes its own separators.
        let words = |command: &[String]| command.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(words(&plan.commands[1]), ["new", "webapi", "-n", "Shop.Api", "-o", "/work/projects/Shop.Api/Shop.Api", "-f", "net9.0", "--use-controllers"].map(PathBuf::from));
        assert_eq!(words(&plan.commands[2]), ["sln", "/work/projects/Shop.Api/Shop.Api.sln", "add", "/work/projects/Shop.Api/Shop.Api/Shop.Api.csproj"].map(PathBuf::from));
    }

    #[test]
    fn projects_can_be_added_to_an_existing_solution() {
        let template = TEMPLATES.iter().find(|t| t.id == "classlib").unwrap().clone();
        let plan = plan(&NewProject { template, name: "Shop.Core".into(), location: "/ignored".into(), framework: "net11.0".into(), create_solution: false, add_to_solution: Some("/work/Shop/Shop.sln".into()) });
        assert_eq!(plan.commands.len(), 2);
        assert_eq!(plan.project, Path::new("/work/Shop/Shop.Core/Shop.Core.csproj"));
        assert_eq!(plan.commands[1][0], "sln");
    }

    #[test]
    fn names_and_catalog_are_validated() {
        assert!(validate_name("Shop.Api").is_none());
        assert!(validate_name("Shop Api").is_some());
        assert!(validate_name("").is_some());
        assert!(validate_name(".hidden").is_some());
        for framework in ["net8.0", "net9.0", "net10.0", "net11.0"] {
            assert!(FRAMEWORKS.contains(&framework));
        }
        assert_eq!(categories(), ["General", "ASP.NET Core", "Blazor", ".NET MAUI", "Tests"]);
        assert!(TEMPLATES.iter().filter(|t| t.category == ".NET MAUI").all(|t| t.workload == Some("maui")));
    }
}
