//! Run configurations, as in Rider: which project to start and how (launch profile, target
//! framework, program arguments, working directory, environment variables, build first or
//! not). A solution's configurations are kept in NextIDE's database; until some are saved, one
//! is offered per runnable project and per launch profile of its launchSettings.json.

use super::project::Project;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunConfig {
    pub name: String,
    /// The project file.
    pub project: PathBuf,
    /// A profile of Properties/launchSettings.json (.NET).
    pub launch_profile: Option<String>,
    /// The target framework of a multi-targeted project; None for the default one.
    pub framework: Option<String>,
    /// Program arguments, as typed in a shell ("quotes" group words).
    pub arguments: String,
    /// Empty for the project's folder; relative paths start there.
    pub working_directory: String,
    pub environment: Vec<(String, String)>,
    /// Build the project before starting it.
    pub build_before: bool,
    /// What it starts: the project, several configurations, or a program.
    pub kind: RunKind,
    /// A compound: the names of the configurations it starts, in this order.
    pub members: Vec<String>,
    /// A compound: milliseconds to wait before starting the next one.
    pub delay_ms: u64,
    /// A program: its path (Godot's executable…); `arguments` and `working_directory` apply.
    pub program: String,
}

/// The kinds of run configurations (older saved ones are all projects).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunKind {
    #[default]
    Project,
    /// Rider's "Compound": several configurations started together.
    Compound,
    /// Any program with arguments.
    Executable,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self { name: String::new(), project: PathBuf::new(), launch_profile: None, framework: None, arguments: String::new(), working_directory: String::new(), environment: Vec::new(), build_before: true, kind: RunKind::Project, members: Vec::new(), delay_ms: 0, program: String::new() }
    }
}

impl RunConfig {
    pub fn compound(name: &str, members: Vec<String>) -> Self {
        Self { name: name.to_string(), kind: RunKind::Compound, members, build_before: false, ..Default::default() }
    }

    pub fn is_compound(&self) -> bool {
        self.kind == RunKind::Compound
    }
}

/// A solution's configurations and the one selected, as saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunConfigs {
    pub configs: Vec<RunConfig>,
    /// The name of the selected configuration.
    pub selected: String,
}

impl RunConfigs {
    pub fn from_json(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn selected(&self) -> Option<&RunConfig> {
        self.configs.iter().find(|c| c.name == self.selected).or(self.configs.first())
    }

    /// The configurations a compound starts, in order: unknown names, compounds (no nesting)
    /// and repeats are left out.
    pub fn members_of(&self, compound: &RunConfig) -> Vec<RunConfig> {
        let mut members: Vec<RunConfig> = Vec::new();
        for name in &compound.members {
            if let Some(config) = self.configs.iter().find(|c| c.name == *name && !c.is_compound()) {
                if !members.iter().any(|m| m.name == config.name) {
                    members.push(config.clone());
                }
            }
        }
        members
    }

    /// A name not used yet: "Name", then "Name (2)", "Name (3)"…
    pub fn unique_name(&self, base: &str) -> String {
        let taken = |name: &str| self.configs.iter().any(|c| c.name == name);
        if !taken(base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base} ({n})")).find(|name| !taken(name)).unwrap_or_default()
    }
}

/// A profile of launchSettings.json that `dotnet run` can use (commandName "Project").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchProfile {
    pub name: String,
    pub arguments: String,
    pub working_directory: Option<String>,
    pub environment: Vec<(String, String)>,
    pub application_url: Option<String>,
}

pub fn launch_settings_path(project: &Path) -> PathBuf {
    project.parent().unwrap_or(Path::new(".")).join("Properties").join("launchSettings.json")
}

/// The profiles of a project's Properties/launchSettings.json, in their order. IIS Express,
/// Docker and other kinds that `dotnet run` cannot start are left out.
pub fn launch_profiles(project: &Path) -> Vec<LaunchProfile> {
    let Ok(text) = std::fs::read_to_string(launch_settings_path(project)) else { return vec![] };
    parse_launch_profiles(&text)
}

pub fn parse_launch_profiles(text: &str) -> Vec<LaunchProfile> {
    // launchSettings.json may hold comments and trailing commas.
    let Some(json) = parse_jsonc(text) else { return vec![] };
    let Some(profiles) = json.get("profiles").and_then(|p| p.as_object()) else { return vec![] };
    let string = |value: &serde_json::Value, key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_string).filter(|s| !s.trim().is_empty());
    profiles
        .iter()
        .filter(|(_, profile)| profile.get("commandName").and_then(|c| c.as_str()).is_none_or(|c| c == "Project"))
        .map(|(name, profile)| LaunchProfile {
            name: name.clone(),
            arguments: string(profile, "commandLineArgs").unwrap_or_default(),
            working_directory: string(profile, "workingDirectory"),
            environment: profile
                .get("environmentVariables")
                .and_then(|e| e.as_object())
                .map(|vars| vars.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect())
                .unwrap_or_default(),
            application_url: string(profile, "applicationUrl"),
        })
        .collect()
}

/// JSON with comments and trailing commas, as Visual Studio writes it.
pub fn parse_jsonc(text: &str) -> Option<serde_json::Value> {
    serde_json::from_str(&strip_jsonc(text)).ok()
}

/// The plain JSON of a JSONC text: comments and trailing commas removed, line breaks kept (the
/// positions of parse errors still match the file).
pub fn strip_jsonc(text: &str) -> String {
    // Visual Studio writes a byte order mark first.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        if in_string {
            clean.push(ch);
            match ch {
                '\\' => clean.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (ch, chars.peek()) {
            ('"', _) => {
                in_string = true;
                clean.push(ch);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        clean.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    if c == '\n' {
                        clean.push('\n');
                    }
                    last = c;
                }
            }
            (',', _) => {
                // A comma before a closing bracket is dropped.
                let rest: String = chars.clone().collect();
                let next = rest.trim_start();
                let next = next.strip_prefix("//").map(|r| r.split_once('\n').map(|x| x.1).unwrap_or("")).unwrap_or(next).trim_start();
                if !(next.starts_with('}') || next.starts_with(']')) {
                    clean.push(ch);
                }
            }
            _ => clean.push(ch),
        }
    }
    clean
}

/// The configurations offered before any is saved: one per runnable project, or one per
/// launch profile of a .NET project ("Api: https").
pub fn defaults(projects: &[Project]) -> Vec<RunConfig> {
    let mut configs = Vec::new();
    for project in projects.iter().filter(|p| p.is_runnable()) {
        let profiles = if project.is_dotnet() { launch_profiles(&project.path) } else { vec![] };
        if profiles.is_empty() {
            configs.push(RunConfig { name: project.name.clone(), project: project.path.clone(), ..Default::default() });
        }
        for profile in &profiles {
            let name = if profiles.len() == 1 { project.name.clone() } else { format!("{}: {}", project.name, profile.name) };
            configs.push(RunConfig { name, project: project.path.clone(), launch_profile: Some(profile.name.clone()), ..Default::default() });
        }
    }
    configs
}

/// What a run needs: the configuration over its launch profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
    pub environment: Vec<(String, String)>,
    pub launch_profile: Option<String>,
    pub framework: Option<String>,
    pub build: bool,
}

impl RunConfig {
    pub fn resolve(&self) -> Launch {
        let dir = self.project.parent().unwrap_or(Path::new(".")).to_path_buf();
        let profile = self.launch_profile.as_ref().and_then(|name| launch_profiles(&self.project).into_iter().find(|p| &p.name == name));
        let mut environment: Vec<(String, String)> = Vec::new();
        let mut set = |key: &str, value: &str| match environment.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1 = value.to_string(),
            None => environment.push((key.to_string(), value.to_string())),
        };
        if let Some(profile) = &profile {
            for (key, value) in &profile.environment {
                set(key, value);
            }
            // What `dotnet run` does with the profile's addresses; the debugger needs it too.
            if let Some(urls) = &profile.application_url {
                if !profile.environment.iter().any(|(k, _)| k == "ASPNETCORE_URLS") {
                    set("ASPNETCORE_URLS", urls);
                }
            }
        }
        for (key, value) in &self.environment {
            set(key, value);
        }
        let arguments = if self.arguments.trim().is_empty() { profile.as_ref().map(|p| p.arguments.clone()).unwrap_or_default() } else { self.arguments.clone() };
        let working = Some(self.working_directory.trim()).filter(|w| !w.is_empty()).map(str::to_string).or_else(|| profile.as_ref().and_then(|p| p.working_directory.clone()));
        let working_directory = match working {
            Some(path) => {
                let path = PathBuf::from(path.replace("$(ProjectDir)", &format!("{}/", dir.display())));
                if path.is_absolute() { path } else { dir.join(path) }
            }
            None => dir,
        };
        Launch { arguments: split_arguments(&arguments), working_directory, environment, launch_profile: profile.map(|p| p.name), framework: self.framework.clone(), build: self.build_before }
    }
}

/// Splits program arguments as a shell does: spaces separate them, "double" or 'single'
/// quotes group words, a backslash before a quote keeps the quote.
pub fn split_arguments(text: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match (ch, quote) {
            ('\\', _) if chars.peek().is_some_and(|next| *next == '"' || *next == '\'') => {
                current.push(chars.next().unwrap_or('"'));
                started = true;
            }
            ('"' | '\'', None) => {
                quote = Some(ch);
                started = true;
            }
            (c, Some(q)) if c == q => quote = None,
            (c, None) if c.is_whitespace() => {
                if started {
                    arguments.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (c, _) => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        arguments.push(current);
    }
    arguments
}

/// "NAME=value" lines (empty lines and lines without a name are skipped).
pub fn parse_environment(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=').unwrap_or((line, ""));
            let key = key.trim();
            (!key.is_empty()).then(|| (key.to_string(), value.trim().to_string()))
        })
        .collect()
}

pub fn format_environment(environment: &[(String, String)]) -> String {
    environment.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_split_like_a_shell() {
        assert_eq!(split_arguments(r#"--port 5000  "a b" 'c d' e\"f """#), ["--port", "5000", "a b", "c d", "e\"f", ""]);
        assert!(split_arguments("   ").is_empty());
        assert_eq!(parse_environment("A=1\n\n B = x=y \n=nope\nFLAG"), [("A".into(), "1".into()), ("B".into(), "x=y".into()), ("FLAG".into(), String::new())]);
        assert_eq!(format_environment(&parse_environment("A=1\nB=2")), "A=1\nB=2");
    }

    #[test]
    fn launch_profiles_and_resolution() {
        let text = r#"{
          // comments are allowed
          "profiles": {
            "http": { "commandName": "Project", "applicationUrl": "http://localhost:5000", "environmentVariables": { "ASPNETCORE_ENVIRONMENT": "Development" }, },
            "IIS Express": { "commandName": "IISExpress" },
            "args": { "commandName": "Project", "commandLineArgs": "--seed \"demo data\"", "workingDirectory": "data" }
          }
        }"#;
        let profiles = parse_launch_profiles(text);
        assert_eq!(parse_launch_profiles(&format!("\u{feff}{text}")).len(), 2, "a byte order mark is skipped");
        assert_eq!(profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["http", "args"]);
        assert_eq!(profiles[0].application_url.as_deref(), Some("http://localhost:5000"));

        let dir = std::env::temp_dir().join(format!("nextide-runconfig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Properties")).unwrap();
        std::fs::write(dir.join("Properties/launchSettings.json"), text).unwrap();
        let project = dir.join("Api.csproj");

        let http = RunConfig { name: "Api: http".into(), project: project.clone(), launch_profile: Some("http".into()), environment: vec![("ASPNETCORE_ENVIRONMENT".into(), "Staging".into())], ..Default::default() };
        let launch = http.resolve();
        assert_eq!(launch.working_directory, dir);
        assert!(launch.environment.contains(&("ASPNETCORE_ENVIRONMENT".into(), "Staging".into())), "the configuration wins over the profile");
        assert!(launch.environment.contains(&("ASPNETCORE_URLS".into(), "http://localhost:5000".into())));
        assert!(launch.build && launch.arguments.is_empty());

        let args = RunConfig { project: project.clone(), launch_profile: Some("args".into()), ..Default::default() }.resolve();
        assert_eq!(args.arguments, ["--seed", "demo data"]);
        assert_eq!(args.working_directory, dir.join("data"));
        let elsewhere = std::env::temp_dir();
        let own = RunConfig { project, launch_profile: Some("args".into()), arguments: "--fast".into(), working_directory: elsewhere.to_string_lossy().to_string(), ..Default::default() }.resolve();
        assert_eq!((own.arguments, own.working_directory), (vec!["--fast".to_string()], elsewhere));
        let _ = std::fs::remove_dir_all(&dir);

        let mut saved = RunConfigs { configs: vec![http.clone()], selected: "Api: http".into() };
        assert_eq!(saved.unique_name("Api: http"), "Api: http (2)");
        saved.configs.push(RunConfig { name: "Other".into(), ..Default::default() });
        assert_eq!(RunConfigs::from_json(&saved.to_json()), saved);
        assert_eq!(RunConfigs::from_json("garbage").configs.len(), 0);
    }

    #[test]
    fn compounds_and_older_data() {
        // Saved before compounds existed: still read, as project configurations.
        let old = r#"{"configs":[{"name":"Api","project":"/s/Api/Api.csproj","launch_profile":null,"framework":null,"arguments":"","working_directory":"","environment":[],"build_before":true}],"selected":"Api"}"#;
        let configs = RunConfigs::from_json(old);
        assert_eq!(configs.configs[0].kind, RunKind::Project);
        assert!(configs.configs[0].members.is_empty());

        let mut configs = RunConfigs {
            configs: vec![
                RunConfig { name: "Api".into(), project: PathBuf::from("/s/Api/Api.csproj"), ..Default::default() },
                RunConfig { name: "Worker".into(), project: PathBuf::from("/s/Worker/Worker.csproj"), ..Default::default() },
            ],
            selected: String::new(),
        };
        let mut all = RunConfig::compound("All", vec!["Worker".into(), "Missing".into(), "Api".into(), "Worker".into(), "All".into()]);
        all.delay_ms = 1500;
        configs.configs.push(all.clone());
        assert_eq!(configs.members_of(&all).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Worker", "Api"]);
        let read = RunConfigs::from_json(&configs.to_json());
        assert_eq!(read, configs);
        assert!(read.configs[2].is_compound() && read.configs[2].delay_ms == 1500);
    }
}
