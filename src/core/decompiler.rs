//! Assemblies and decompilation for the Assembly Explorer: the assemblies a .NET project
//! references (its NuGet packages from `obj/project.assets.json`, the framework reference packs
//! of the SDK), and ILSpy's command line (`ilspycmd`, a .NET tool installed on demand into
//! `workspace/tools/ilspycmd`) to list their types and decompile one to C#.

use super::paths::WorkspacePaths;
use super::process::{CancelToken, ProcessSpec};
use super::sdk::DotnetEnv;
use super::{Res, err};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// An assembly referenced by a project.
#[derive(Debug, Clone, PartialEq)]
pub struct Assembly {
    /// File name without extension ("Newtonsoft.Json").
    pub name: String,
    pub path: PathBuf,
    /// The NuGet package and version, or the framework ("Microsoft.NETCore.App 10.0.15").
    pub origin: String,
    pub framework: bool,
}

/// A type listed by `ilspycmd -l`: kind (Class, Interface, Struct, Delegate, Enum) and full
/// name (`System.Collections.Generic.Stack`1`, nested ones `Outer+Inner`).
#[derive(Debug, Clone, PartialEq)]
pub struct TypeEntry {
    pub kind: String,
    pub full_name: String,
}

impl TypeEntry {
    pub fn namespace(&self) -> &str {
        let top = self.full_name.split('+').next().unwrap_or(&self.full_name);
        top.rsplit_once('.').map(|(ns, _)| ns).unwrap_or("")
    }

    /// `Stack<T>`-like display name: `Stack`1` → `Stack<>`, nested `Outer.Inner`.
    pub fn display_name(&self) -> String {
        let local = self.full_name.strip_prefix(self.namespace()).unwrap_or(&self.full_name).trim_start_matches('.');
        local
            .split('+')
            .map(|part| match part.split_once('`') {
                Some((name, arity)) => format!("{name}<{}>", ",".repeat(arity.parse::<usize>().unwrap_or(1).saturating_sub(1))),
                None => part.to_string(),
            })
            .collect::<Vec<_>>()
            .join(".")
    }

    /// The type `ilspycmd -t` decompiles for this one (nested types: their outermost type).
    pub fn top_level(&self) -> &str {
        self.full_name.split('+').next().unwrap_or(&self.full_name)
    }
}

/// The lines of `ilspycmd -l cisde`.
pub fn parse_type_list(output: &str) -> Vec<TypeEntry> {
    let mut types: Vec<TypeEntry> = output
        .lines()
        .filter_map(|line| {
            let (kind, name) = line.trim().split_once(' ')?;
            matches!(kind, "Class" | "Interface" | "Struct" | "Delegate" | "Enum").then(|| TypeEntry { kind: kind.to_string(), full_name: name.trim().to_string() })
        })
        .filter(|t| !t.full_name.starts_with('<') && !t.full_name.contains("<>") && !t.full_name.contains("<PrivateImplementationDetails>"))
        .collect();
    types.sort_by(|a, b| a.namespace().cmp(b.namespace()).then_with(|| a.full_name.cmp(&b.full_name)));
    types
}

/// The assemblies of a restored project: its packages (compile assets) and the reference packs
/// of its frameworks under `dotnet_root/packs`.
pub fn project_assemblies(project: &Path, dotnet_root: Option<&Path>) -> Res<Vec<Assembly>> {
    let assets_path = project.parent().unwrap_or(Path::new(".")).join("obj/project.assets.json");
    let text = std::fs::read_to_string(&assets_path).map_err(|e| format!("{} is not restored yet ({e}): run Install dependencies.", project.file_name().and_then(|n| n.to_str()).unwrap_or("The project")))?;
    let assets: Value = serde_json::from_str(&text).map_err(err)?;
    Ok(assemblies_from_assets(&assets, dotnet_root))
}

pub fn assemblies_from_assets(assets: &Value, dotnet_root: Option<&Path>) -> Vec<Assembly> {
    let mut found: Vec<Assembly> = Vec::new();
    let folders: Vec<PathBuf> = assets.get("packageFolders").and_then(Value::as_object).map(|m| m.keys().map(PathBuf::from).collect()).unwrap_or_default();
    // The first target framework (the project's first TFM).
    if let Some((_, libraries)) = assets.get("targets").and_then(Value::as_object).and_then(|t| t.iter().next()) {
        for (key, library) in libraries.as_object().into_iter().flatten() {
            if library.get("type").and_then(Value::as_str) == Some("project") {
                continue;
            }
            let Some((id, version)) = key.split_once('/') else { continue };
            for file in library.get("compile").and_then(Value::as_object).map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                if !file.ends_with(".dll") {
                    continue;
                }
                let Some(path) = folders.iter().map(|f| f.join(id.to_lowercase()).join(version).join(&file)).find(|p| p.is_file()).or_else(|| folders.first().map(|f| f.join(id.to_lowercase()).join(version).join(&file))) else { continue };
                let name = Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                found.push(Assembly { name, path, origin: format!("{id} {version}"), framework: false });
            }
        }
    }
    // Framework reference packs: packs/<Framework>.Ref/<version>/ref/<tfm>/*.dll.
    if let (Some(root), Some(frameworks)) = (dotnet_root, assets.pointer("/project/frameworks").and_then(Value::as_object)) {
        if let Some((tfm, framework)) = frameworks.iter().next() {
            let major = tfm.trim_start_matches("net").split(['.', '-']).next().unwrap_or("").to_string();
            for name in framework.get("frameworkReferences").and_then(Value::as_object).map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                let pack = root.join("packs").join(format!("{name}.Ref"));
                let mut versions: Vec<String> = std::fs::read_dir(&pack).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|v| v.split('.').next() == Some(major.as_str())).collect();
                versions.sort_by(|a, b| super::nuget::compare_versions(a, b));
                let Some(version) = versions.last() else { continue };
                let dir = pack.join(version).join("ref").join(tfm.split('-').next().unwrap_or(tfm));
                let mut dlls: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "dll")).collect();
                dlls.sort();
                for dll in dlls {
                    let assembly = dll.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    found.push(Assembly { name: assembly, path: dll, origin: format!("{name} {version}"), framework: true });
                }
            }
        }
    }
    found.sort_by(|a, b| a.framework.cmp(&b.framework).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    found.dedup_by(|a, b| a.path == b.path);
    found
}

// ------------------------------------------------------------------ ilspycmd

pub fn ilspy_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.tools.join("ilspycmd")
}

/// `workspace/tools/ilspycmd/ilspycmd(.exe)` when installed.
pub fn ilspy_executable(paths: &WorkspacePaths) -> Option<PathBuf> {
    let file = ilspy_dir(paths).join(if cfg!(windows) { "ilspycmd.exe" } else { "ilspycmd" });
    file.is_file().then_some(file)
}

/// Installs (or updates) ILSpy's command line from nuget.org with the .NET SDK.
pub fn install_ilspy(env: &DotnetEnv, paths: &WorkspacePaths, output: impl Fn(&str, bool) + Send + Sync + 'static) -> Res<()> {
    let dir = ilspy_dir(paths);
    let dir_text = dir.to_string_lossy().to_string();
    let verb = if ilspy_executable(paths).is_some() { "update" } else { "install" };
    let spec = env.dotnet(&["tool", verb, "ilspycmd", "--tool-path", &dir_text], None)?;
    output(&format!("$ {}", spec.display()), false);
    match super::process::run(&spec, &CancelToken::new(), output)? {
        Some(0) => Ok(()),
        Some(code) => Err(format!("dotnet tool {verb} ilspycmd failed (exit code {code}).")),
        None => Err("Cancelled.".into()),
    }
}

fn ilspy_spec(env: &DotnetEnv, ilspy: &Path, args: Vec<String>) -> ProcessSpec {
    let mut environment = env.environment(env.active().as_ref());
    // ilspycmd targets one runtime: newer ones run it too.
    environment.insert("DOTNET_ROLL_FORWARD".into(), "Major".into());
    ProcessSpec { program: ilspy.to_path_buf(), args, cwd: None, env: environment }
}

/// The types of an assembly (`ilspycmd -l cisde`).
pub fn list_types(env: &DotnetEnv, ilspy: &Path, assembly: &Path) -> Res<Vec<TypeEntry>> {
    let captured = super::process::capture(&ilspy_spec(env, ilspy, vec!["-l".into(), "cisde".into(), assembly.to_string_lossy().to_string()]))?;
    if !captured.ok() {
        return Err(format!("ilspycmd could not read {}: {}", assembly.display(), captured.stderr.lines().chain(captured.stdout.lines()).find(|l| !l.trim().is_empty()).unwrap_or("unknown error")));
    }
    Ok(parse_type_list(&captured.stdout))
}

/// One type decompiled to C# (`ilspycmd -t <type>`).
pub fn decompile(env: &DotnetEnv, ilspy: &Path, assembly: &Path, type_name: &str) -> Res<String> {
    let captured = super::process::capture(&ilspy_spec(env, ilspy, vec!["-t".into(), type_name.to_string(), assembly.to_string_lossy().to_string()]))?;
    if !captured.ok() || captured.stdout.trim().is_empty() {
        return Err(format!("ilspycmd could not decompile {type_name}: {}", captured.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("no output")));
    }
    Ok(captured.stdout)
}

/// Where a decompiled type is kept: one file per (assembly, its modification time, type), so a
/// rebuilt or updated assembly is decompiled again.
pub fn cache_file(paths: &WorkspacePaths, assembly: &Path, type_name: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    assembly.hash(&mut hasher);
    std::fs::metadata(assembly).and_then(|m| m.modified()).ok().hash(&mut hasher);
    let file: String = type_name.chars().map(|c| if c.is_alphanumeric() || c == '.' { c } else { '_' }).collect();
    paths.cache.join("decompiled").join(format!("{:016x}", hasher.finish())).join(format!("{file}.cs"))
}

/// A type name from a metadata-as-source file Roslyn opened (`Stack`1.cs`, a path under its
/// metadata folder), with the assembly named in its header comment (`// System.Collections.dll`
/// or `#region Assembly System.Collections, Version=…` and `// /path/System.Collections.dll`).
pub fn metadata_source_info(text: &str) -> Option<(PathBuf, String)> {
    let mut assembly: Option<PathBuf> = None;
    for line in text.lines().take(12) {
        let line = line.trim().trim_start_matches("//").trim();
        if line.ends_with(".dll") && (line.starts_with('/') || line.chars().nth(1) == Some(':')) {
            assembly = Some(PathBuf::from(line));
        }
    }
    let types = super::hierarchy::csharp_types(text);
    let first = types.first()?;
    // Generic types are named with their arity in metadata (`Stack`1`).
    let tree = super::refactor::parse(super::syntax::Language::CSharp, text)?;
    let mut stack = vec![tree.root_node()];
    let mut arity = 0;
    while let Some(node) = stack.pop() {
        if node.kind().ends_with("_declaration") && node.child_by_field_name("name").is_some_and(|n| super::refactor::text_of(n, text) == first.name) {
            arity = node.named_children(&mut node.walk()).find(|c| c.kind() == "type_parameter_list").map(|list| list.named_children(&mut list.walk()).filter(|p| p.kind() == "type_parameter").count()).unwrap_or(0);
            break;
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    let name = if arity > 0 { format!("{}`{arity}", first.name) } else { first.name.clone() };
    let full = if first.container.is_empty() { name } else { format!("{}.{name}", first.container) };
    Some((assembly?, full))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ilspy_type_lists_are_parsed() {
        let output = "Class <Module>\nClass System.Collections.Generic.Stack`1\nStruct System.Collections.Generic.Stack`1+Enumerator\nInterface System.IShape\nEnum Demo.Color\nClass <PrivateImplementationDetails>\nnoise\n";
        let types = parse_type_list(output);
        assert_eq!(types.len(), 4);
        let stack = types.iter().find(|t| t.full_name.ends_with("Stack`1")).unwrap();
        assert_eq!((stack.namespace(), stack.display_name().as_str(), stack.top_level()), ("System.Collections.Generic", "Stack<>", "System.Collections.Generic.Stack`1"));
        let nested = types.iter().find(|t| t.full_name.ends_with("Enumerator")).unwrap();
        assert_eq!((nested.display_name().as_str(), nested.top_level()), ("Stack<>.Enumerator", "System.Collections.Generic.Stack`1"));
        assert_eq!(types[0].namespace(), "Demo");
        assert_eq!(TypeEntry { kind: "Class".into(), full_name: "Dictionary`2".into() }.display_name(), "Dictionary<,>");
    }

    #[test]
    fn assemblies_come_from_the_assets_and_the_packs() {
        let dir = super::super::db::tests::TempDir::new();
        let packages = dir.0.join("packages");
        std::fs::create_dir_all(packages.join("newtonsoft.json/13.0.3/lib/net6.0")).unwrap();
        std::fs::write(packages.join("newtonsoft.json/13.0.3/lib/net6.0/Newtonsoft.Json.dll"), "x").unwrap();
        let pack = dir.0.join("dotnet/packs/Microsoft.NETCore.App.Ref/10.0.2/ref/net10.0");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::create_dir_all(dir.0.join("dotnet/packs/Microsoft.NETCore.App.Ref/9.0.1")).unwrap();
        std::fs::write(pack.join("System.Runtime.dll"), "x").unwrap();
        std::fs::write(pack.join("System.Collections.dll"), "x").unwrap();
        let assets = json!({
            "packageFolders": { packages.to_string_lossy(): {} },
            "targets": { "net10.0": {
                "Newtonsoft.Json/13.0.3": { "type": "package", "compile": { "lib/net6.0/Newtonsoft.Json.dll": { "related": ".xml" } } },
                "Placeholder/1.0.0": { "type": "package", "compile": { "lib/net6.0/_._": {} } },
                "Other.Project/1.0.0": { "type": "project", "compile": { "bin/placeholder/Other.Project.dll": {} } },
            } },
            "project": { "frameworks": { "net10.0": { "frameworkReferences": { "Microsoft.NETCore.App": { "privateAssets": "all" } } } } },
        });
        let found = assemblies_from_assets(&assets, Some(&dir.0.join("dotnet")));
        let shown: Vec<(&str, &str, bool)> = found.iter().map(|a| (a.name.as_str(), a.origin.as_str(), a.framework)).collect();
        assert_eq!(shown, [("Newtonsoft.Json", "Newtonsoft.Json 13.0.3", false), ("System.Collections", "Microsoft.NETCore.App 10.0.2", true), ("System.Runtime", "Microsoft.NETCore.App 10.0.2", true)]);
        assert!(found[0].path.is_file());
    }

    #[test]
    fn metadata_files_name_their_assembly_and_type() {
        let text = "#region Assembly System.Collections, Version=10.0.0.0\n// /usr/lib/dotnet/packs/Microsoft.NETCore.App.Ref/10.0.15/ref/net10.0/System.Collections.dll\n#endregion\n\nnamespace System.Collections.Generic;\n\npublic class Stack<T> { }\n";
        let (assembly, name) = metadata_source_info(text).unwrap();
        assert!(assembly.ends_with("System.Collections.dll"));
        assert_eq!(name, "System.Collections.Generic.Stack`1");
        assert!(metadata_source_info("class A { }").is_none());
    }
}
