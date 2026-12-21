//! End-to-end test against the real C# language server.
//!
//! Needs a .NET SDK and the server; run with:
//! `NEXTIDE_TEST_LSP=/path/to/roslyn-language-server cargo test --test lsp_integration -- --nocapture`

use nextide::core::buffer::Buffer;
use nextide::core::build::Severity;
use nextide::core::lsp::*;
use nextide::core::paths::WorkspacePaths;
use nextide::core::process;
use nextide::core::sdk::DotnetEnv;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PROGRAM: &str = r#"using Demo.Lib;

var greeter = new Greeter("World");
Console.WriteLine(greeter.Greet());
var total = Calculator.Add(1, 2);
Console.WriteLine(total);

static class Calculator
{
    /// <summary>Adds two numbers.</summary>
    public static int Add(int left, int right) => left + right;
}
"#;

const GREETER: &str = r#"namespace Demo.Lib;

public class Greeter(string name)
{
    /// <summary>Builds the greeting.</summary>
    public string Greet() => $"Hello, {name}!";
}
"#;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn wait_for<T>(client: &LspClient, seconds: u64, what: &str, mut pick: impl FnMut(&LspEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        let remaining = deadline.checked_duration_since(Instant::now()).unwrap_or_else(|| panic!("timed out waiting for {what}"));
        match client.events.recv_timeout(remaining) {
            Ok(event) => {
                if let LspEvent::Log(line) = &event {
                    eprintln!("[server] {line}");
                }
                if let Some(value) = pick(&event) {
                    return value;
                }
            }
            Err(_) => panic!("timed out waiting for {what}"),
        }
    }
}

fn response(client: &LspClient, id: i64) -> serde_json::Value {
    wait_for(client, 60, "response", |event| match event {
        LspEvent::Response { id: got, result } if *got == id => Some(result.clone().expect("request failed")),
        _ => None,
    })
}

fn position(text: &str, needle: &str, offset: usize) -> LspPosition {
    let buffer = Buffer::from_text(text);
    let at = text.find(needle).unwrap_or_else(|| panic!("{needle} not in text")) + offset;
    let (line, character) = buffer.to_lsp(text[..at].chars().count());
    LspPosition { line, character }
}

#[test]
fn csharp_language_server_end_to_end() {
    let Some(server) = std::env::var_os("NEXTIDE_TEST_LSP").map(PathBuf::from) else {
        eprintln!("NEXTIDE_TEST_LSP not set: skipping");
        return;
    };

    let root = std::env::temp_dir().join(format!("nextide-lsp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let lib = root.join("Demo.Lib/Demo.Lib.csproj");
    let app = root.join("Demo.App/Demo.App.csproj");
    let program = root.join("Demo.App/Program.cs");
    let greeter = root.join("Demo.Lib/Greeter.cs");
    write(&lib, r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net10.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable></PropertyGroup></Project>"#);
    write(&app, r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net10.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable></PropertyGroup><ItemGroup><ProjectReference Include="..\Demo.Lib\Demo.Lib.csproj" /></ItemGroup></Project>"#);
    write(&program, PROGRAM);
    write(&greeter, GREETER);

    let env = DotnetEnv::new(WorkspacePaths::new(root.join("ide")));
    env.paths.ensure_created().unwrap();
    let restore = process::capture(&env.dotnet(&["restore", &app.to_string_lossy()], Some(&root)).unwrap()).unwrap();
    assert!(restore.ok(), "restore failed: {}{}", restore.stdout, restore.stderr);

    let variables = env.environment(env.active().as_ref());
    // A `.dll` is the unpacked package NextIDE installs: run it with the dotnet host.
    let (server, mut args) = if server.extension().map(|e| e == "dll").unwrap_or(false) {
        (env.active().expect("a .NET SDK").host(), vec![server.to_string_lossy().to_string()])
    } else {
        (server, Vec::new())
    };
    args.extend(["--stdio".to_string(), "--logLevel".into(), "Information".into(), "--extensionLogDirectory".into(), root.join("ide/logs").to_string_lossy().to_string()]);
    let client = LspClient::start(
        LspLaunch { program: &server, args: &args, env: &variables, root: &root, folders: &[], init_options: &serde_json::Value::Null, settings: &serde_json::Value::Null, workspace: Workspace::Projects(&[app.clone(), lib.clone()]) },
        || {},
    )
    .unwrap();

    wait_for(&client, 60, "initialize", |e| matches!(e, LspEvent::Initialized).then_some(()));
    wait_for(&client, 180, "projects to load", |e| matches!(e, LspEvent::ProjectsLoaded).then_some(()));

    // Live diagnostics on unsaved text.
    let broken = PROGRAM.replace("Console.WriteLine(total);", "Console.WriteLine(totl);");
    client.sync(&program, &broken);
    let deadline = Instant::now() + Duration::from_secs(90);
    let error = loop {
        assert!(Instant::now() < deadline, "no CS0103 diagnostic arrived");
        client.pull_diagnostics(&program);
        let found = client.events.recv_timeout(Duration::from_millis(1500)).ok().and_then(|event| match event {
            LspEvent::Diagnostics { path, items, .. } if path == program => items.into_iter().find(|d| d.code == "CS0103"),
            _ => None,
        });
        if let Some(found) = found {
            break found;
        }
    };
    assert_eq!((error.severity, error.range.start.line), (Severity::Error, 5));
    client.sync(&program, PROGRAM);

    // Completion after "greeter."
    let partial = PROGRAM.replace("greeter.Greet()", "greeter.");
    client.sync(&program, &partial);
    let items = parse_completion(&response(&client, client.completion(&program, position(&partial, "greeter.);", 8), Some('.'))));
    let greet = items.iter().find(|i| i.label == "Greet").expect("Greet offered");
    assert_eq!(completion_kind_label(greet.kind), "method");
    assert!(items.iter().any(|i| i.label == "ToString"));
    client.sync(&program, PROGRAM);

    // Hover shows the signature and the doc comment from the other project.
    let hover = parse_hover(&response(&client, client.hover(&program, position(PROGRAM, "Greet()", 1)))).expect("hover text");
    assert!(hover.contains("string Greeter.Greet()"), "{hover}");
    assert!(hover.contains("Builds the greeting."), "{hover}");

    // Go to definition crosses projects.
    let definition = parse_locations(&response(&client, client.definition(&program, position(PROGRAM, "Greet()", 1))));
    assert_eq!((definition[0].path.as_path(), definition[0].range.start.line), (greeter.as_path(), 5));

    // Find usages.
    let references = parse_locations(&response(&client, client.references(&program, position(PROGRAM, "Greet()", 1))));
    assert!(references.iter().any(|l| l.path == greeter));
    assert!(references.iter().any(|l| l.path == program && l.range.start.line == 3));

    // Rename updates both files.
    let edit = parse_workspace_edit(&response(&client, client.rename(&greeter, position(GREETER, "Greet()", 1), "SayHello")));
    assert!(edit.iter().any(|(path, edits)| path == &greeter && !edits.is_empty()));
    let (_, program_edits) = edit.iter().find(|(path, _)| path == &program).expect("Program.cs is edited");
    let mut buffer = Buffer::from_text(PROGRAM);
    apply_text_edits(&mut buffer, program_edits);
    assert!(buffer.text().contains("greeter.SayHello()"));

    // Signature help inside the call.
    let help = parse_signature_help(&response(&client, client.signature_help(&program, position(PROGRAM, "Add(1, 2)", 7)))).expect("signature help");
    assert!(help.signatures[help.active_signature].label.contains("Add(int left, int right)"));
    assert_eq!(help.active_parameter, 1);

    // Formatting.
    let messy_path = root.join("Demo.App/Messy.cs");
    let messy = "class   Messy{void M( ){int x=1;}}";
    write(&messy_path, messy);
    client.files_changed(std::slice::from_ref(&messy_path));
    client.sync(&messy_path, messy);
    let edits = parse_text_edits(&response(&client, client.formatting(&messy_path, 4, true, false, false)));
    let mut buffer = Buffer::from_text(messy);
    apply_text_edits(&mut buffer, &edits);
    assert!(buffer.text().contains("class Messy"), "{}", buffer.text());
    assert!(buffer.text().contains("int x = 1;"), "{}", buffer.text());

    client.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
