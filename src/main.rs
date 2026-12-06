//! NextIDE — a fast, standalone C# / .NET IDE.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use nextide::core::paths::WorkspacePaths;
use nextide::ui::app::{App, Startup};
use std::path::PathBuf;

fn parse_arguments() -> Startup {
    let mut startup = Startup { wait: 1.0, ..Default::default() };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_default();
        match arg.as_str() {
            "--open" => startup.open = Some(PathBuf::from(value())),
            "--file" => startup.files.push(PathBuf::from(value())),
            "--goto" => {
                let text = value();
                let mut parts = text.split(':').map(|p| p.parse::<usize>().unwrap_or(1));
                startup.goto = Some((parts.next().unwrap_or(1), parts.next().unwrap_or(1).saturating_sub(1)));
            }
            "--side" => startup.side = Some(value()),
            "--bottom" => startup.bottom = Some(value()),
            "--layout" => startup.layout = Some(value()),
            "--dialog" => startup.dialog = Some(value()),
            "--quick" => startup.quick = Some(value()),
            "--search" => startup.search = Some(value()),
            "--type" => startup.type_text = Some(value()),
            "--build" => startup.build = true,
            "--tests" => startup.tests = true,
            "--review" => startup.review = true,
            "--chat" => startup.chat = Some(value()),
            "--terminal-run" => startup.terminal_run = Some(value()),
            "--debug" => startup.debug = true,
            "--hover" => startup.hover = true,
            "--breakpoint" => startup.breakpoints.push(value().parse().unwrap_or(1)),
            "--light" => startup.light = true,
            "--seed" => startup.seed = Some(value()),
            "--theme" => startup.theme = Some(value()),
            "--keymap" => startup.keymap = Some(value()),
            "--lang" => startup.lang = Some(value()),
            "--dump-untranslated" => startup.dump_untranslated = Some(PathBuf::from(value())),
            "--screenshot" => startup.screenshot = Some(PathBuf::from(value())),
            "--wait" => startup.wait = value().parse().unwrap_or(1.0),
            "--bench-scroll" => nextide::ui::editor_folding::start_bench(value().parse().unwrap_or(300)),
            "--version" => {
                println!("NextIDE {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!("NextIDE {}\n\nUsage: NextIDE [PATH] [--open <solution|project|folder>] [--file <file>]…", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other if !other.starts_with("--") && startup.open.is_none() => startup.open = Some(PathBuf::from(other)),
            _ => {}
        }
    }
    startup
}

fn main() -> eframe::Result {
    let startup = parse_arguments();
    let paths = WorkspacePaths::for_current_process();

    let renderer = match std::env::var("NEXTIDE_RENDERER").as_deref() {
        Ok("glow") | Ok("opengl") => eframe::Renderer::Glow,
        _ => eframe::Renderer::Wgpu,
    };
    let options = eframe::NativeOptions {
        renderer,
        viewport: egui::ViewportBuilder::default()
            .with_title("NextIDE")
            .with_app_id("nextide")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([900.0, 560.0])
            // The top bar carries the window buttons and moves the window.
            .with_decorations(false)
            .with_resizable(true)
            .with_icon(std::sync::Arc::new(eframe::icon_data::from_png_bytes(nextide::ui::theme::LOGO_PNG).unwrap_or_default())),
        ..Default::default()
    };

    let result = eframe::run_native(
        "NextIDE",
        options,
        Box::new(move |creation| match App::new(&creation.egui_ctx, paths, startup) {
            Ok(app) => Ok(Box::new(app) as Box<dyn eframe::App>),
            Err(error) => Err(error.into()),
        }),
    );
    // A release build has no console on Windows: say why it could not start.
    if let Err(error) = &result {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("NextIDE could not start")
            .set_description(format!("{error}\n\nNextIDE stores its database and workspace next to the executable: put it in a folder you can write to."))
            .show();
    }
    result
}
