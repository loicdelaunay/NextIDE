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
            "--run-log" => startup.run_log = Some(PathBuf::from(value())),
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
            "--background" => startup.background = true,
            "--new-window" => startup.new_window = true,
            "--quit-others" => {}
            "--bench-frames" => nextide::ui::shell::start_frame_bench(value().parse().unwrap_or(300)),
            "--bench-scroll" => nextide::ui::editor_folding::start_bench(value().parse().unwrap_or(300)),
            "--version" => {
                println!("NextIDE {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!("NextIDE {}\n\nUsage: NextIDE [PATH…] [--open <solution|project|folder>] [--file <file>]… [--new-window] [--background]", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            // A path: a solution, project or folder opens as the solution, another file in a tab
            // (what "Open with" passes).
            other if !other.starts_with("--") => {
                let path = PathBuf::from(other);
                if (path.is_dir() || nextide::core::project::opens_as_solution(&path)) && startup.open.is_none() {
                    startup.open = Some(path);
                } else {
                    startup.files.push(path);
                }
            }
            _ => {}
        }
    }
    startup
}

fn main() -> eframe::Result {
    let paths = WorkspacePaths::for_current_process();
    // The watchdog of a NextIDE: it waits for it to end, and reports a crash.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--watchdog") {
        let pid = args.get(2).and_then(|p| p.parse().ok()).unwrap_or(0);
        return nextide::ui::crashreport::run_watchdog(paths, pid);
    }
    let startup = parse_arguments();
    // `--quit-others`: what an update does first — every running NextIDE saves and quits.
    if std::env::args().any(|a| a == "--quit-others") {
        let count = nextide::core::instance::quit_others(&paths.root, std::time::Duration::from_secs(10));
        println!("{count} NextIDE asked to quit");
        return Ok(());
    }
    // NextIDE already runs: it shows itself and opens what was asked, at once; this process ends.
    if !startup.new_window && !startup.automated() && nextide::core::instance::forward(&paths.root, &startup.request()) {
        return Ok(());
    }
    // Started at login: hidden in the background where NextIDE can wait there (Windows).
    let hidden = startup.background && nextide::ui::background::supported();
    // A crash is reported by a watchdog: this run leaves a record it removes when it quits.
    let watched = !startup.automated();
    if watched {
        nextide::core::crash::forget_stale(&paths.root);
        nextide::core::crash::begin(&paths.root);
        nextide::ui::crashreport::spawn_watchdog();
    }
    let run_root = paths.root.clone();

    // The graphics card chosen in Settings > Advanced.
    let gpu = nextide::ui::graphics::saved_choice(&paths);
    let frames = nextide::ui::graphics::saved_frame_rate(&paths);
    let recovery_paths = paths.clone();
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
            .with_visible(!hidden)
            .with_resizable(true)
            .with_icon(std::sync::Arc::new(eframe::icon_data::from_png_bytes(nextide::ui::theme::LOGO_PNG).unwrap_or_default())),
        ..Default::default()
    };
    let mut options = options;
    // VSync, unless turned off in Settings > Advanced (OpenGL here; wgpu: its present mode).
    options.glow_options.vsync = frames != nextide::ui::graphics::FrameRate::Unlimited;
    nextide::ui::graphics::configure(&mut options.wgpu_options, &gpu, frames);

    let result = eframe::run_native(
        "NextIDE",
        options,
        Box::new(move |creation| match App::new(&creation.egui_ctx, paths, startup) {
            Ok(mut app) => {
                app.track_window(creation);
                app.read_graphics(creation);
                Ok(Box::new(app) as Box<dyn eframe::App>)
            }
            Err(error) => Err(error.into()),
        }),
    );
    // Quitting normally (or failing to start, said below): not a crash.
    if watched {
        nextide::core::crash::end(&run_root);
    }
    // A release build has no console on Windows: say why it could not start.
    if let Err(error) = &result {
        // The graphics card chosen could not draw the window: NextIDE starts again with the
        // automatic choice.
        if matches!(error, eframe::Error::Wgpu(_)) && nextide::ui::graphics::recover_failed_start(&recovery_paths, &gpu) {
            return Ok(());
        }
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("NextIDE could not start")
            .set_description(format!("{error}\n\nNextIDE stores its database and workspace next to the executable: put it in a folder you can write to."))
            .show();
    }
    result
}
