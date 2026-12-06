//! Entity Framework Core: the `dotnet ef` commands (migrations, database update, SQL scripts,
//! DbContext scaffolding) and the parsing of their JSON output. `dotnet-ef` is a .NET tool
//! installed on demand into `workspace/tools/dotnet-ef`.

use super::dotnettool::DotnetTool;
use super::project::Project;
use std::path::{Path, PathBuf};

pub const TOOL: DotnetTool = DotnetTool { package: "dotnet-ef", command: "dotnet-ef", title: "Entity Framework Core tools (dotnet-ef)" };

pub const DESIGN_PACKAGE: &str = "Microsoft.EntityFrameworkCore.Design";

/// The project uses EF Core (a `Microsoft.EntityFrameworkCore*` package).
pub fn uses_ef(project: &Project) -> bool {
    project.is_dotnet() && project.packages.iter().any(|p| p.id.to_ascii_lowercase().starts_with("microsoft.entityframeworkcore"))
}

pub fn has_design_package(project: &Project) -> bool {
    project.packages.iter().any(|p| p.id.eq_ignore_ascii_case(DESIGN_PACKAGE))
}

/// The version of EF Core a project references (for a matching Design package / tool).
pub fn ef_version(project: &Project) -> Option<String> {
    project.packages.iter().filter(|p| p.id.to_ascii_lowercase().starts_with("microsoft.entityframeworkcore")).find_map(|p| p.version.clone())
}

/// The project (migrations), the startup project and the DbContext a command works on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Target {
    pub project: PathBuf,
    pub startup: PathBuf,
    /// Empty: the only context of the project.
    pub context: String,
    pub configuration: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    ListContexts,
    ListMigrations,
    AddMigration { name: String, output_dir: String },
    RemoveMigration,
    /// To a migration, or the latest when `None` (`"0"` reverts every migration).
    UpdateDatabase(Option<String>),
    Script { from: Option<String>, to: Option<String>, idempotent: bool, output: PathBuf },
    DropDatabase,
    Scaffold { connection: String, provider: String, output_dir: String, context_name: String, force: bool },
}

impl Command {
    pub fn title(&self) -> String {
        match self {
            Command::ListContexts => "List DbContexts".into(),
            Command::ListMigrations => "List migrations".into(),
            Command::AddMigration { name, .. } => format!("Add migration {name}"),
            Command::RemoveMigration => "Remove last migration".into(),
            Command::UpdateDatabase(None) => "Update database".into(),
            Command::UpdateDatabase(Some(to)) => format!("Update database to {to}"),
            Command::Script { .. } => "Generate SQL script".into(),
            Command::DropDatabase => "Drop database".into(),
            Command::Scaffold { .. } => "Scaffold DbContext".into(),
        }
    }

    /// The command changes the project's files (the solution is read again afterwards).
    pub fn changes_files(&self) -> bool {
        matches!(self, Command::AddMigration { .. } | Command::RemoveMigration | Command::Scaffold { .. })
    }
}

/// The arguments given to `dotnet-ef`.
pub fn arguments(command: &Command, target: &Target) -> Vec<String> {
    let s = |v: &str| v.to_string();
    let mut args: Vec<String> = match command {
        Command::ListContexts => vec![s("dbcontext"), s("list"), s("--json")],
        Command::ListMigrations => vec![s("migrations"), s("list"), s("--json")],
        Command::AddMigration { name, output_dir } => {
            let mut a = vec![s("migrations"), s("add"), name.clone()];
            if !output_dir.is_empty() {
                a.extend([s("--output-dir"), output_dir.clone()]);
            }
            a
        }
        Command::RemoveMigration => vec![s("migrations"), s("remove"), s("--force")],
        Command::UpdateDatabase(to) => {
            let mut a = vec![s("database"), s("update")];
            a.extend(to.clone());
            a
        }
        Command::Script { from, to, idempotent, output } => {
            let mut a = vec![s("migrations"), s("script")];
            // `to` needs a `from`: 0 is the empty database.
            match (from, to) {
                (Some(from), Some(to)) => a.extend([from.clone(), to.clone()]),
                (Some(from), None) => a.push(from.clone()),
                (None, Some(to)) => a.extend([s("0"), to.clone()]),
                (None, None) => {}
            }
            if *idempotent {
                a.push(s("--idempotent"));
            }
            a.extend([s("--output"), output.to_string_lossy().to_string()]);
            a
        }
        Command::DropDatabase => vec![s("database"), s("drop"), s("--force")],
        Command::Scaffold { connection, provider, output_dir, context_name, force } => {
            let mut a = vec![s("dbcontext"), s("scaffold"), connection.clone(), provider.clone()];
            if !output_dir.is_empty() {
                a.extend([s("--output-dir"), output_dir.clone()]);
            }
            if !context_name.is_empty() {
                a.extend([s("--context"), context_name.clone()]);
            }
            if *force {
                a.push(s("--force"));
            }
            a
        }
    };
    args.extend([s("--project"), target.project.to_string_lossy().to_string()]);
    if !target.startup.as_os_str().is_empty() && target.startup != target.project {
        args.extend([s("--startup-project"), target.startup.to_string_lossy().to_string()]);
    }
    // Scaffolding names the new context with --context; the others pick an existing one.
    if !target.context.is_empty() && !matches!(command, Command::Scaffold { .. }) {
        args.extend([s("--context"), target.context.clone()]);
    }
    if !target.configuration.is_empty() {
        args.extend([s("--configuration"), target.configuration.clone()]);
    }
    args.push(s("--prefix-output"));
    args
}

/// One line of `--prefix-output` output: its level and text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Data,
    Info,
    Warning,
    Error,
    Verbose,
    Other,
}

pub fn split_prefixed(line: &str) -> (Level, &str) {
    for (prefix, level) in [("data:", Level::Data), ("info:", Level::Info), ("warn:", Level::Warning), ("error:", Level::Error), ("verbose:", Level::Verbose)] {
        if let Some(rest) = line.strip_prefix(prefix) {
            // The text is aligned after the prefix with spaces (`data:    [`).
            return (level, rest.strip_prefix("    ").or_else(|| rest.strip_prefix(' ')).unwrap_or(rest).trim_end_matches('\r'));
        }
    }
    (Level::Other, line)
}

/// The JSON printed on the `data:` lines.
pub fn data_of(output: &str) -> String {
    output.lines().filter_map(|l| match split_prefixed(l) {
        (Level::Data, text) => Some(text),
        _ => None,
    }).collect::<Vec<_>>().join("\n")
}

#[derive(Debug, Clone, PartialEq)]
pub struct DbContextInfo {
    pub name: String,
    pub full_name: String,
}

pub fn parse_contexts(output: &str) -> Result<Vec<DbContextInfo>, String> {
    let json: serde_json::Value = serde_json::from_str(&data_of(output)).map_err(|e| format!("Unexpected output of dotnet ef dbcontext list: {e}"))?;
    Ok(json
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let full_name = item.get("fullName").and_then(|v| v.as_str())?.to_string();
                    let name = item.get("safeName").or(item.get("name")).and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| full_name.rsplit('.').next().unwrap_or("").to_string());
                    Some(DbContextInfo { name, full_name })
                })
                .collect()
        })
        .unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Migration {
    /// `20240101120000_Initial`.
    pub id: String,
    pub name: String,
    /// `None` when the database could not be reached.
    pub applied: Option<bool>,
}

impl Migration {
    /// `2024-01-01 12:00:00` from the id's timestamp.
    pub fn created(&self) -> String {
        let t = self.id.split('_').next().unwrap_or("");
        if t.len() == 14 && t.chars().all(|c| c.is_ascii_digit()) {
            format!("{}-{}-{} {}:{}:{}", &t[0..4], &t[4..6], &t[6..8], &t[8..10], &t[10..12], &t[12..14])
        } else {
            String::new()
        }
    }
}

pub fn parse_migrations(output: &str) -> Result<Vec<Migration>, String> {
    let json: serde_json::Value = serde_json::from_str(&data_of(output)).map_err(|e| format!("Unexpected output of dotnet ef migrations list: {e}"))?;
    Ok(json
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(|v| v.as_str())?.to_string();
                    let name = item.get("name").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| id.split_once('_').map(|(_, n)| n.to_string()).unwrap_or_else(|| id.clone()));
                    Some(Migration { id, name, applied: item.get("applied").and_then(|v| v.as_bool()) })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// The providers offered for scaffolding: (label, NuGet package).
pub const PROVIDERS: &[(&str, &str)] = &[
    ("SQL Server", "Microsoft.EntityFrameworkCore.SqlServer"),
    ("SQLite", "Microsoft.EntityFrameworkCore.Sqlite"),
    ("PostgreSQL (Npgsql)", "Npgsql.EntityFrameworkCore.PostgreSQL"),
    ("MySQL / MariaDB (Pomelo)", "Pomelo.EntityFrameworkCore.MySql"),
    ("Oracle", "Oracle.EntityFrameworkCore"),
];

/// Where a generated script goes: `obj/ef-scripts/<context>-<from>-<to>.sql`.
pub fn script_path(project_dir: &Path, context: &str, from: Option<&str>, to: Option<&str>) -> PathBuf {
    let part = |v: Option<&str>, default: &str| v.map(|s| s.split('_').next_back().unwrap_or(s).to_string()).unwrap_or_else(|| default.to_string());
    let context = if context.is_empty() { "migrations".to_string() } else { context.rsplit('.').next().unwrap_or(context).to_string() };
    project_dir.join("obj").join("ef-scripts").join(format!("{context}-{}-{}.sql", part(from, "start"), part(to, "latest")))
}

/// A migration name EF accepts (a C# identifier).
pub fn valid_migration_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_') && chars.all(|c| c.is_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::project::{PackageRef, ProjectKind};

    const CONTEXTS: &str = "info:    Build started...\ninfo:    Build succeeded.\ndata:    [\ndata:      {\ndata:         \"fullName\": \"Shop.Data.ShopContext\",\ndata:         \"safeName\": \"ShopContext\",\ndata:         \"name\": \"ShopContext\",\ndata:         \"assemblyQualifiedName\": \"Shop.Data.ShopContext, Shop, Version=1.0.0.0, Culture=neutral, PublicKeyToken=null\"\ndata:      },\ndata:      {\ndata:         \"fullName\": \"Shop.Data.AuditContext\",\ndata:         \"safeName\": \"AuditContext\",\ndata:         \"name\": \"AuditContext\",\ndata:         \"assemblyQualifiedName\": \"Shop.Data.AuditContext, Shop\"\ndata:      }\ndata:    ]\n";

    const MIGRATIONS: &str = "info:    Build started...\r\ninfo:    Build succeeded.\r\ndata:    [\r\ndata:      {\r\ndata:        \"id\": \"20261206144010_Initial\",\r\ndata:        \"name\": \"Initial\",\r\ndata:        \"safeName\": \"Initial\",\r\ndata:        \"applied\": true\r\ndata:      },\r\ndata:      {\r\ndata:        \"id\": \"20261206144012_AddPrice\",\r\ndata:        \"name\": \"AddPrice\",\r\ndata:        \"safeName\": \"AddPrice\",\r\ndata:        \"applied\": false\r\ndata:      }\r\ndata:    ]\r\n";

    #[test]
    fn json_output_of_the_tool_is_parsed() {
        let contexts = parse_contexts(CONTEXTS).unwrap();
        assert_eq!(contexts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["ShopContext", "AuditContext"]);
        assert_eq!(contexts[0].full_name, "Shop.Data.ShopContext");
        let migrations = parse_migrations(MIGRATIONS).unwrap();
        assert_eq!(migrations.len(), 2);
        assert_eq!((migrations[0].name.as_str(), migrations[0].applied), ("Initial", Some(true)));
        assert_eq!(migrations[1].applied, Some(false));
        assert_eq!(migrations[1].created(), "2026-12-06 14:40:12");
        // No database: `applied` is null.
        let offline = parse_migrations("data:    [{\"id\":\"20240101000000_Init\",\"name\":\"Init\",\"applied\":null}]").unwrap();
        assert_eq!(offline[0].applied, None);
        assert!(parse_migrations("data:    [\ndata:    ]").unwrap().is_empty());
        assert!(parse_migrations("error:    Build failed.").is_err());
        assert_eq!(split_prefixed("warn:    No migrations were found"), (Level::Warning, "No migrations were found"));
        assert_eq!(split_prefixed("Build started"), (Level::Other, "Build started"));
    }

    #[test]
    fn command_lines() {
        let target = Target { project: PathBuf::from("/s/Data/Data.csproj"), startup: PathBuf::from("/s/Web/Web.csproj"), context: "ShopContext".into(), configuration: "Debug".into() };
        assert_eq!(
            arguments(&Command::AddMigration { name: "Initial".into(), output_dir: String::new() }, &target),
            ["migrations", "add", "Initial", "--project", "/s/Data/Data.csproj", "--startup-project", "/s/Web/Web.csproj", "--context", "ShopContext", "--configuration", "Debug", "--prefix-output"]
        );
        let same = Target { startup: target.project.clone(), context: String::new(), configuration: String::new(), ..target.clone() };
        assert_eq!(arguments(&Command::UpdateDatabase(Some("Initial".into())), &same), ["database", "update", "Initial", "--project", "/s/Data/Data.csproj", "--prefix-output"]);
        assert_eq!(arguments(&Command::DropDatabase, &same)[..3], ["database", "drop", "--force"]);
        let script = arguments(&Command::Script { from: None, to: Some("AddPrice".into()), idempotent: true, output: PathBuf::from("/tmp/a.sql") }, &same);
        assert_eq!(script[..7], ["migrations", "script", "0", "AddPrice", "--idempotent", "--output", "/tmp/a.sql"]);
        let scaffold = arguments(&Command::Scaffold { connection: "Data Source=shop.db".into(), provider: "Microsoft.EntityFrameworkCore.Sqlite".into(), output_dir: "Models".into(), context_name: "ShopDb".into(), force: false }, &target);
        assert_eq!(scaffold[..8], ["dbcontext", "scaffold", "Data Source=shop.db", "Microsoft.EntityFrameworkCore.Sqlite", "--output-dir", "Models", "--context", "ShopDb"]);
        assert!(!scaffold.contains(&"ShopContext".to_string()), "the existing context is not passed when scaffolding");
        assert!(valid_migration_name("AddPrice_2") && !valid_migration_name("2Add") && !valid_migration_name("Add price"));
        assert_eq!(script_path(Path::new("/s/Data"), "Shop.Data.ShopContext", Some("20240101_Init"), None), PathBuf::from("/s/Data/obj/ef-scripts/ShopContext-Init-latest.sql"));
    }

    #[test]
    fn projects_using_ef_core() {
        let mut project = crate::core::project::Project {
            name: "Shop".into(),
            path: PathBuf::from("/s/Shop.csproj"),
            sdk: "Microsoft.NET.Sdk".into(),
            target_frameworks: vec!["net10.0".into()],
            output_type: "Exe".into(),
            kind: ProjectKind::Console,
            packages: vec![PackageRef { id: "Microsoft.EntityFrameworkCore.Sqlite".into(), version: Some("10.0.*".into()) }],
            project_refs: vec![],
            solution_folder: String::new(),
            load_error: None,
        };
        assert!(uses_ef(&project) && !has_design_package(&project));
        assert_eq!(ef_version(&project).as_deref(), Some("10.0.*"));
        project.packages.push(PackageRef { id: "Microsoft.EntityFrameworkCore.Design".into(), version: None });
        assert!(has_design_package(&project));
        project.packages.clear();
        assert!(!uses_ef(&project));
    }
}
