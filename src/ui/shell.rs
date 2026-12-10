//! The application shell: top app bar, navigation rail, side and bottom panels, editor tabs,
//! status bar, welcome screen and the "search everywhere" overlay.

use super::app::{App, Anchor, LspState, Msg, QuickOpen, QuickTab, Tool};
use crate::core::toolchain::{ServerKind, Toolchain};
use super::dialogs::{Dialog, SettingsTab};
use super::editor;
use super::editorgroups::Side;
use super::explorer::project_icon;
use super::icons;
use super::keymap::Command;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::build::{BuildAction, OutputKind, Severity};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::syntax::SymbolKind;
use egui::{Align, Align2, CornerRadius, Frame, Id, Key, Layout, Margin, Modifiers, Rect, Sense, Ui, pos2, vec2};
use std::path::PathBuf;

const QUICK_LIMIT: usize = 200;

/// Commands of the editor tab context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabAction {
    Close,
    CloseOthers,
    CloseRight,
    CloseSaved,
    CloseAll,
    Save,
    Reveal,
    CopyPath,
    SplitRight,
    SplitDown,
    MoveToOther,
    Float,
    OpenWith(bool),
    /// The documentation page of a C# file.
    Documentation,
}

/// Where a dragged editor tab goes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TabDrop {
    Move(super::editorgroups::GroupId, Option<usize>),
    Split(super::editorgroups::GroupId, Side),
    Float,
}

/// Where tabs can be dropped on a group: the group, its tab strip and its tabs.
struct GroupTargets {
    group: super::editorgroups::GroupId,
    rect: Rect,
    strip: Rect,
    tabs: Vec<Rect>,
}

/// A line of the "search everywhere" list.
#[derive(Clone, Copy)]
enum QuickRow {
    Header(QuickTab, usize),
    Type(usize),
    Member(usize),
    File(usize),
    Action(usize),
    Text(usize),
    /// "Show all …" (switches to that tab).
    More(QuickTab, usize),
}

pub(super) fn symbol_icon(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Record | SymbolKind::TypeAlias => icons::DATA_OBJECT,
        SymbolKind::Interface => icons::HUB,
        SymbolKind::Enum | SymbolKind::EnumMember => icons::LIST,
        SymbolKind::Method | SymbolKind::Constructor | SymbolKind::Delegate | SymbolKind::Function => icons::FUNCTION,
        SymbolKind::Property | SymbolKind::Field => icons::LABEL,
        SymbolKind::Event => icons::BOLT,
        SymbolKind::Module => icons::CATEGORY,
        SymbolKind::Constant => icons::TAG,
        SymbolKind::Heading => icons::TITLE,
    }
}

/// `--bench-frames N`: the time of N frames, 8 s after the start (the scenario set up), printed
/// before quitting.
static FRAME_BENCH: std::sync::Mutex<Option<(usize, Vec<f64>)>> = std::sync::Mutex::new(None);

pub fn start_frame_bench(frames: usize) {
    *FRAME_BENCH.lock().unwrap_or_else(|p| p.into_inner()) = Some((frames.max(10), Vec::new()));
}

fn frame_bench(ctx: &egui::Context, started: std::time::Instant) {
    let mut guard = FRAME_BENCH.lock().unwrap_or_else(|p| p.into_inner());
    let Some((frames, times)) = guard.as_mut() else { return };
    ctx.request_repaint();
    if ctx.input(|i| i.time) < 8.0 {
        return;
    }
    times.push(started.elapsed().as_secs_f64() * 1000.0);
    if times.len() < *frames {
        return;
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let average = times.iter().sum::<f64>() / times.len() as f64;
    let p95 = times[times.len() * 95 / 100];
    println!("bench-frames: {} frames, {:.2} ms avg / {:.2} ms median / {:.2} ms p95 / {:.2} ms max", times.len(), average, times[times.len() / 2], p95, times[times.len() - 1]);
    *guard = None;
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        // Ctrl+Q is a shortcut of the editor (quick documentation in Rider), never "quit".
        if ui.input(|i| i.viewport().close_requested() && i.modifiers.command && i.key_down(egui::Key::Q)) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
        } else {
            // The close button hides the window: NextIDE waits in the background (Windows).
            self.close_to_background(ui.ctx());
        }
        self.track_window(frame);
        super::keymap::strip_modifier_keys(ui.ctx());
        // A bug in one frame must not close the IDE and lose the user's work: the panic is
        // written to logs/crash.log, the popups that may have caused it are closed, and the
        // next frame starts clean.
        let started = std::time::Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.frame(ui, frame)));
        frame_bench(ui.ctx(), started);
        self.note_frame(frame);
        if result.is_err() {
            self.recover_from_panic();
        }
    }
}

impl App {
    fn recover_from_panic(&mut self) {
        for doc in &mut self.docs {
            doc.close_popups();
        }
        self.quick = None;
        let crash = self.paths.logs.join("crash.log");
        self.error(trf("An internal error occurred; the IDE kept running. Details in {0}", &[&crash.display().to_string()]));
        self.ctx.request_repaint();
    }

    fn frame(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.run_drag_out(frame);
        if let Some(path) = self.pending_open.take() {
            self.open_solution(&path);
        }
        self.handle_dropped_files();
        self.chat_sync();
        self.tick();
        self.track_navigation(&ui.ctx().clone());
        self.track_recent_files();
        self.track_bookmarks(ui.input(|i| i.time));
        self.track_templates();
        self.track_plugins();
        self.shortcuts(ui);
        self.usages_popup_keys(&ui.ctx().clone());
        self.analysis_keys(&ui.ctx().clone());
        let th = self.th.clone();
        let c = th.c;

        egui::Panel::top("top-bar").exact_size(widgets::top_bar_height()).show_separator_line(false).frame(Frame::NONE.fill(c.surface_container).inner_margin(Margin { left: 10, right: 0, top: 0, bottom: 0 })).show(ui, |ui| self.top_bar(ui, &th));
        egui::Panel::bottom("status-bar").exact_size(widgets::status_bar_height()).show_separator_line(false).frame(Frame::NONE.fill(c.surface_container).inner_margin(Margin::symmetric(10, 0))).show(ui, |ui| self.status_bar(ui, &th));
        egui::Panel::left("rail").exact_size(widgets::rail_width()).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(c.surface_container)).show(ui, |ui| self.rail(ui, &th));
        let right_stripe = !self.layout.docked(Anchor::Right).is_empty();
        if right_stripe {
            egui::Panel::right("right-rail").exact_size(widgets::stripe_width()).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(c.surface_container)).show(ui, |ui| self.right_rail(ui, &th));
        }
        // Everything between the stripes, where tool windows can be dropped.
        let content = ui.available_rect_before_wrap();

        // Panels are rounded cards on the chrome colour, separated by gaps that can be dragged.
        const GAP: f32 = 6.0;
        if self.layout.is_open(Anchor::Left) {
            egui::Panel::left("side").exact_size(self.side_width + GAP).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(c.surface_container)).show(ui, |ui| {
                let full = ui.max_rect();
                let card = Rect::from_min_max(full.min, pos2(full.right() - GAP, full.bottom() - GAP));
                let (delta, released) = widgets::sash(ui, &th, "side", Rect::from_min_max(pos2(card.right(), card.top()), pos2(full.right(), card.bottom())), true);
                if delta != 0.0 {
                    self.side_width = (self.side_width + delta).clamp(200.0, 700.0);
                }
                if released {
                    self.db.set_setting(keys::SIDE_WIDTH, &self.side_width.to_string());
                }
                self.side_dock(ui, &th, Anchor::Left, card);
            });
        }

        let right_open = self.layout.is_open(Anchor::Right);
        if right_open {
            let edge = if right_stripe { 0.0 } else { 8.0 };
            egui::Panel::right("right").exact_size(self.chat.width + GAP + edge).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(c.surface_container)).show(ui, |ui| {
                let full = ui.max_rect();
                let card = Rect::from_min_max(pos2(full.left() + GAP, full.top()), pos2(full.right() - edge, full.bottom() - GAP));
                let (delta, released) = widgets::sash(ui, &th, "right", Rect::from_min_max(full.min, pos2(card.left(), card.bottom())), true);
                if delta != 0.0 {
                    self.chat.width = (self.chat.width - delta).clamp(super::chat::MIN_WIDTH, super::chat::MAX_WIDTH);
                }
                if released {
                    self.db.set_setting(keys::CHAT_WIDTH, &self.chat.width.to_string());
                }
                self.side_dock(ui, &th, Anchor::Right, card);
            });
        }

        egui::CentralPanel::default().frame(Frame::NONE.fill(c.surface_container)).show(ui, |ui| {
            let full = ui.max_rect();
            let right = full.right() - if right_open || right_stripe { 0.0 } else { 8.0 };
            let bottom = full.bottom() - GAP;
            let mut editor_rect = Rect::from_min_max(full.min, pos2(right, bottom));
            let halves: Vec<Anchor> = [Anchor::Bottom, Anchor::BottomRight].into_iter().filter(|a| self.layout.is_open(*a)).collect();
            if !halves.is_empty() {
                let height = self.bottom_height.clamp(90.0, (full.height() - 140.0).max(90.0));
                let tools = Rect::from_min_max(pos2(full.left(), bottom - height), pos2(right, bottom));
                editor_rect.max.y = tools.top() - GAP;
                let (delta, released) = widgets::sash(ui, &th, "bottom", Rect::from_min_max(pos2(full.left(), editor_rect.bottom()), pos2(right, tools.top())), false);
                if delta != 0.0 {
                    self.bottom_height = (height - delta).clamp(90.0, (full.height() - 140.0).max(90.0));
                }
                if released {
                    self.db.set_setting(keys::BOTTOM_HEIGHT, &self.bottom_height.to_string());
                }
                // Both halves open: side by side, the gap between them dragged.
                let mut cards = vec![(halves[0], tools)];
                if halves.len() == 2 {
                    let split = tools.left() + tools.width() * self.bottom_split.clamp(0.15, 0.85);
                    let left = Rect::from_min_max(tools.min, pos2(split - GAP / 2.0, tools.bottom()));
                    let right_half = Rect::from_min_max(pos2(split + GAP / 2.0, tools.top()), tools.max);
                    cards = vec![(Anchor::Bottom, left), (Anchor::BottomRight, right_half)];
                    let (delta, released) = widgets::sash(ui, &th, "bottom-split", Rect::from_min_max(pos2(left.right(), tools.top()), pos2(right_half.left(), tools.bottom())), true);
                    if delta != 0.0 {
                        self.bottom_split = (self.bottom_split + delta / tools.width().max(1.0)).clamp(0.15, 0.85);
                    }
                    if released {
                        self.db.set_setting(keys::BOTTOM_SPLIT, &self.bottom_split.to_string());
                    }
                }
                for (anchor, rect) in cards {
                    widgets::card_area(ui, rect, c.surface_container_low, |ui| {
                        self.bottom_tabs(ui, &th, anchor);
                        if let Some(tool) = self.layout.active(anchor) {
                            ui.push_id(("bottom-half", anchor), |ui| self.tool_body(ui, tool));
                        }
                    });
                }
            }
            widgets::card_area(ui, editor_rect, c.surface, |ui| {
                if self.docs.is_empty() {
                    self.welcome(ui, &th);
                } else {
                    self.editor_area(ui, &th);
                }
            });
        });

        self.floating_tools(&ui.ctx().clone());
        self.floating_editors(&ui.ctx().clone());
        self.tool_drop_zones(ui, &th, content);
        self.quick_open(ui, &th);
        self.recent_files_popup(ui, &th);
        self.bookmarks_popup(ui, &th);
        self.show_dialog(ui);
        self.plugins_overlays(ui, &th);
        self.git_dialog_ui(ui);
        self.http_dialog_ui(ui);
        self.usages_popup_ui(ui, &th);
        self.inline_rename_ui(ui, &th);
        self.analysis_ui(ui, &th);
        self.tech_ui(ui, &th);
        self.debug_overlays(ui, &th);
        self.update_notice(ui, &th);
        self.snackbar_ui(ui, &th);
        self.automation(ui);
        resize_edges(ui.ctx());
    }
}

/// Writes every panic (with its backtrace) to `logs/crash.log`, also in release builds where
/// there is no console to read it from.
pub fn install_crash_log(logs: std::path::PathBuf) {
    let default = std::panic::take_hook();
    static WRITTEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    std::panic::set_hook(Box::new(move |info| {
        // A bug hit on every frame would fill the disk: the first ones are enough.
        if WRITTEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 20 {
            return;
        }
        let backtrace = std::backtrace::Backtrace::force_capture();
        let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let entry = format!("=== NextIDE {} — panic at unix time {when} in thread '{thread}'\n{info}\n{backtrace}\n", env!("CARGO_PKG_VERSION"));
        let _ = std::fs::create_dir_all(&logs);
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(logs.join("crash.log")) {
            use std::io::Write;
            let _ = file.write_all(entry.as_bytes());
        }
        default(info);
    }));
}

impl App {
    fn shortcuts(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let started = *self.started_at.get_or_insert(now);

        // Scripted typing (smoke tests): injected before the widgets read this frame's events,
        // so it goes through the real editing path (auto-pairs, completion triggers).
        if now - started > self.startup.wait * 0.6 {
            if let Some(text) = self.startup.type_text.take() {
                ctx.input_mut(|i| i.events.extend(text.chars().map(|c| egui::Event::Text(c.to_string()))));
            }
        }

        if self.dialog.is_some() {
            super::keymap_editor::capture_keys(&ctx, &mut self.keymap_editor);
            return;
        }
        // A focused terminal keeps its keys (only its own shortcuts reach the IDE).
        if self.terminal_take_input(&ctx) {
            return;
        }
        let editor_focused = self.quick.is_none() && self.docs.get(self.active).map(|d| ctx.memory(|m| m.has_focus(editor::editor_id(&d.path)))).unwrap_or(false);
        // Markdown: Ctrl+B bold, Ctrl+I italic… before the keymap.
        if editor_focused {
            if let Some(doc) = self.docs.get_mut(self.active).filter(|d| d.language == crate::core::syntax::Language::Markdown && !d.read_only) {
                super::markdown_view::shortcuts(&ctx, doc, &self.keymap);
            }
        }
        for command in self.keymap.process(&ctx, editor_focused) {
            self.run_command(command);
        }
        for tool in self.keymap.take_fired_tools() {
            self.run_external_tool(&tool, None);
        }
    }

    fn tab_action(&mut self, index: usize, action: TabAction) {
        let Some(path) = self.docs.get(index).map(|d| d.path.clone()) else { return };
        // "Close others" and "to the right" stay within the tab's group.
        let group_tabs: Vec<PathBuf> = self.editors.group_of(&path).and_then(|g| self.editors.group(g)).map(|g| g.tabs.clone()).unwrap_or_default();
        let position_in_group = |p: &PathBuf| group_tabs.iter().position(|t| t == p);
        let own = position_in_group(&path).unwrap_or(0);
        // Closing goes through `request_close_doc` so unsaved changes are confirmed one by one.
        let close_where = |app: &mut Self, keep: &dyn Fn(usize, &super::editor::Doc) -> bool| {
            let targets: Vec<PathBuf> = app.docs.iter().enumerate().filter(|(i, d)| !keep(*i, d)).map(|(_, d)| d.path.clone()).collect();
            for target in targets.into_iter().rev() {
                if let Some(position) = app.docs.iter().position(|d| d.path == target) {
                    if app.docs[position].buffer.is_modified() {
                        app.active = position;
                        app.request_close_doc(position);
                        return; // the confirmation dialog takes over
                    }
                    app.close_doc(position);
                }
            }
        };
        match action {
            TabAction::Close => self.request_close_doc(index),
            TabAction::CloseOthers => close_where(self, &|i, d| i == index || position_in_group(&d.path).is_none()),
            TabAction::CloseRight => close_where(self, &|_, d| position_in_group(&d.path).is_none_or(|p| p <= own)),
            TabAction::SplitRight | TabAction::SplitDown => {
                if let Some(group) = self.editors.group_of(&path) {
                    let side = if action == TabAction::SplitRight { Side::Right } else { Side::Bottom };
                    self.editors.split(&path, group, side);
                    self.active = index;
                }
            }
            TabAction::MoveToOther => {
                if let Some(other) = self.editors.group_of(&path).and_then(|g| self.editors.neighbour(g)) {
                    self.editors.move_to(&path, other, None);
                    self.active = index;
                }
            }
            TabAction::Float => {
                self.editors.float(&path);
                self.active = index;
            }
            TabAction::OpenWith(chooser) => self.open_with(&path, chooser),
            TabAction::CloseSaved => close_where(self, &|_, d| d.buffer.is_modified()),
            TabAction::CloseAll => close_where(self, &|_, _| false),
            TabAction::Save => self.save_doc(index),
            TabAction::Reveal => {
                self.explorer.reveal(&path);
                self.show_tool(Tool::Explorer);
            }
            TabAction::CopyPath => self.ctx.copy_text(path.to_string_lossy().to_string()),
            TabAction::Documentation => self.open_api_doc(&path),
        }
        if !self.docs.is_empty() {
            self.active = self.active.min(self.docs.len() - 1);
        }
    }

    pub(super) fn pick_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().set_title(tr("Open a solution folder")).pick_folder() {
            self.request_open_solution(&folder);
        }
    }

    pub(super) fn pick_solution(&mut self) {
        if let Some(file) = rfd::FileDialog::new().set_title(tr("Open a solution or project")).add_filter(tr("Solutions and projects"), &["sln", "slnx", "csproj", "fsproj", "vbproj"]).pick_file() {
            self.request_open_solution(&file);
        }
    }

    // ------------------------------------------------------------------ top bar

    fn top_bar(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        // The top bar is the window's title bar: drag to move, double-click to maximize.
        // Registered first, so that every widget of the bar stays on top of it.
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        let bar = ui.interact(ui.max_rect().expand2(vec2(10.0, 0.0)), ui.scope_id().with("title-bar"), Sense::click_and_drag());
        if bar.double_clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        } else if bar.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // Brand mark.
            let (logo, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
            match super::theme::logo_texture(ui.ctx()) {
                Some(texture) => {
                    ui.painter().image(texture.id(), logo.shrink(1.0), egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
                }
                None => {
                    ui.painter().rect_filled(logo, CornerRadius::same(10), c.primary);
                    ui.painter().text(logo.center(), Align2::CENTER_CENTER, icons::CODE, widgets::icon_font(22.0), c.on_primary);
                }
            }
            ui.add_space(6.0);

            self.menus(ui, th);

            // The solution name opens a quick project switcher.
            ui.add_space(8.0);
            let name = self.solution.as_ref().map(|s| s.name.clone()).unwrap_or_else(|| "Open a project".to_string());
            let switcher = widgets::chip(ui, th, Some(icons::ACCOUNT_TREE), &name, self.solution.is_some()).on_hover_text(tr("Switch project"));
            let mut switch_to: Option<PathBuf> = None;
            let mut switch_other: Option<&'static str> = None;
            egui::Popup::menu(&switcher).width(360.0).show(|ui| {
                ui.set_min_width(340.0);
                widgets::section(ui, th, "Recent projects");
                let current = self.solution.as_ref().map(|s| s.path.to_string_lossy().to_string());
                let recents = self.db.recent_solutions(12);
                if recents.is_empty() {
                    widgets::text(ui, "   No recent project yet.", widgets::small(), c.outline);
                }
                for recent in recents {
                    let exists = std::path::Path::new(&recent.path).exists();
                    let is_current = current.as_deref() == Some(recent.path.as_str());
                    let glyph = if is_current { icons::CHECK } else if recent.pinned { icons::PUSH_PIN } else { icons::HISTORY };
                    let label = format!("{}   {}", recent.name, recent.path);
                    if widgets::menu_item(ui, th, glyph, &label, "", exists && !is_current) {
                        switch_to = Some(PathBuf::from(&recent.path));
                    }
                }
                ui.separator();
                if widgets::menu_item(ui, th, icons::FOLDER_OPEN, "Open folder…", "", true) {
                    switch_other = Some("folder");
                }
                if widgets::menu_item(ui, th, icons::ACCOUNT_TREE, "Open solution or project…", "", true) {
                    switch_other = Some("solution");
                }
                if widgets::menu_item(ui, th, icons::ADD, "New project…", "", true) {
                    switch_other = Some("new");
                }
            });
            if let Some(path) = switch_to {
                self.request_open_solution(&path);
            }
            match switch_other {
                Some("folder") => self.pick_folder(),
                Some("solution") => self.pick_solution(),
                Some("new") => self.dialog = Some(Dialog::new_project(self)),
                _ => {}
            }
            // Navigate back / forward, as in Rider's toolbar.
            ui.add_space(4.0);
            self.navigation_arrows(ui, th);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                window_buttons(ui, th, maximized);
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                let tip = |title: &str, shortcut: String| {
                    let title = crate::core::i18n::tr(title);
                    if shortcut.is_empty() { title.to_string() } else { format!("{title} ({shortcut})") }
                };
                if widgets::icon_button(ui, th, icons::SETTINGS, &tip("Settings", self.keymap.label(Command::Settings))).clicked() {
                    self.open_settings(self.settings_tab);
                }
                // A new version: the green download button, as in Discord.
                let update_tip = match &self.update {
                    super::app::UpdateState::Available(release) => Some(trf("NextIDE {0} is available — update now", &[&release.version])),
                    super::app::UpdateState::Downloading(release, fraction) => Some(trf("Downloading NextIDE {0} — {1}%", &[&release.version, &format!("{:.0}", fraction * 100.0)])),
                    super::app::UpdateState::Ready(release) => Some(trf("NextIDE {0} is installed — restart to use it", &[&release.version])),
                    _ => None,
                };
                if let Some(update_tip) = update_tip {
                    let green = c.success;
                    let glyph = if matches!(self.update, super::app::UpdateState::Ready(_)) { icons::RESTART_ALT } else { icons::DOWNLOAD };
                    if widgets::icon_button_tonal(ui, th, glyph, &update_tip, Theme::alpha(green, 0.22), green).clicked() {
                        self.update_notice_closed = None; // show the notification again
                    }
                }
                if widgets::icon_button(ui, th, if th.dark { icons::LIGHT_MODE } else { icons::DARK_MODE }, "Switch between light and dark").clicked() {
                    self.set_theme(th.preset, th.seed, !th.dark);
                }
                ui.add_space(6.0);

                // Run controls.
                let building = self.build_cancel.is_some();
                let running = self.run_cancel.is_some();
                let has_solution = self.solution.is_some();
                if self.debug.is_some() {
                    self.debug_controls(ui, th);
                } else {
                    ui.add_enabled_ui(running || building, |ui| {
                        if widgets::icon_button_colored(ui, th, icons::STOP, &tip("Stop", self.keymap.label(Command::Stop)), c.error, 32.0).clicked() {
                            self.stop();
                        }
                    });
                    if self.hot_reload_running() && widgets::icon_button(ui, th, icons::RESTART_ALT, "Restart (dotnet watch, Ctrl+R)").clicked() {
                        self.hot_reload_restart();
                    }
                    let can_start = has_solution && !running && !building && self.startup_project.is_some();
                    ui.add_enabled_ui(can_start, |ui| {
                        if widgets::icon_button_tonal(ui, th, icons::BUG_REPORT, &tip("Debug the startup project", self.keymap.label(Command::Debug)), c.tertiary_container, c.on_tertiary_container).clicked() {
                            self.debug_or_continue();
                        }
                        if widgets::icon_button_tonal(ui, th, icons::PLAY_ARROW, &tip("Run without debugging", self.keymap.label(Command::Run)), c.primary, c.on_primary).clicked() {
                            self.run();
                        }
                    });
                    ui.add_enabled_ui(has_solution && !building, |ui| {
                        if widgets::icon_button_tonal(ui, th, icons::CONSTRUCTION, &tip("Build solution", self.keymap.label(Command::Build)), c.secondary_container, c.on_secondary_container).clicked() {
                            self.build(BuildAction::Build);
                        }
                    });
                }
                ui.add_space(4.0);

                if let Some(solution) = self.solution.clone() {
                    // The run configuration Run and Debug start, as in Rider.
                    let runnable = solution.projects.iter().any(|p| p.is_runnable());
                    if runnable || !self.run_configs.configs.is_empty() {
                        let current = self.run_configs.selected().map(|c| c.name.clone());
                        let shown = current.clone().unwrap_or_else(|| tr("Add configuration…").into());
                        let mut choose: Option<String> = None;
                        let mut edit = false;
                        let kind_of = |config: &crate::core::runconfig::RunConfig| solution.projects.iter().find(|p| p.path == config.project).map(|p| super::explorer::project_icon(p.kind)).unwrap_or_else(|| super::compound::config_icon(config));
                        let glyph = self.run_configs.selected().map(kind_of).unwrap_or(icons::TUNE);
                        let icon = |glyph: &str| egui::RichText::new(glyph.to_string()).font(widgets::icon_font(16.0)).color(c.primary);
                        egui::ComboBox::from_id_salt("run-config").width(170.0).selected_text((icon(glyph), egui::RichText::new(shown).font(widgets::label()))).show_ui(ui, |ui| {
                            ui.set_min_width(240.0);
                            for config in &self.run_configs.configs {
                                let selected = current.as_ref() == Some(&config.name);
                                if ui.selectable_label(selected, (icon(kind_of(config)), egui::RichText::new(&config.name).font(widgets::body()))).clicked() {
                                    choose = Some(config.name.clone());
                                }
                            }
                            if !self.run_configs.configs.is_empty() {
                                ui.separator();
                            }
                            if widgets::menu_item(ui, th, icons::TUNE, "Edit configurations…", "", true) {
                                edit = true;
                            }
                        })
                        .response
                        .on_hover_text(tr("Run configuration: what Run and Debug start"));
                        if let Some(name) = choose {
                            self.select_run_config(&name);
                        }
                        if edit {
                            self.edit_run_configs();
                        }
                        // A MAUI app: the device it starts on.
                        self.maui_device_combo(ui, th);
                    }
                    egui::ComboBox::from_id_salt("configuration").width(86.0).selected_text(egui::RichText::new(&self.configuration).font(widgets::label())).show_ui(ui, |ui| {
                        for configuration in ["Debug", "Release"] {
                            if ui.selectable_label(self.configuration == configuration, configuration).clicked() {
                                self.configuration = configuration.to_string();
                                self.db.set_setting(keys::BUILD_CONFIGURATION, configuration);
                            }
                        }
                    });
                }

                // Search pill fills what is left.
                ui.add_space(8.0);
                let width = (ui.available_width() - 16.0).clamp(120.0, 460.0);
                let slack = ((ui.available_width() - width) / 2.0).max(0.0);
                ui.add_space(slack);
                let (pill, response) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
                ui.painter().rect_filled(pill, CornerRadius::same(17), c.surface_container_highest);
                if response.hovered() {
                    ui.painter().rect_filled(pill, CornerRadius::same(17), th.hover());
                }
                ui.painter().text(pos2(pill.left() + 22.0, pill.center().y), Align2::CENTER_CENTER, icons::SEARCH, widgets::icon_font(18.0), c.on_surface_variant);
                ui.painter().text(pos2(pill.left() + 40.0, pill.center().y), Align2::LEFT_CENTER, crate::core::i18n::tr("Search everywhere"), widgets::body(), c.on_surface_variant);
                if pill.width() > 300.0 {
                    widgets::paint_badge(ui, pos2(pill.right() - 12.0, pill.center().y), &self.keymap.label(Command::SearchEverywhere), c.surface_container, c.on_surface_variant);
                }
                if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.quick = Some(QuickOpen { focus: true, ..Default::default() });
                }
            });
        });
    }

    fn menus(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let title = |text: &str| egui::RichText::new(crate::core::i18n::tr(text)).font(widgets::body()).color(c.on_surface);
        let has_solution = self.solution.is_some();
        let has_doc = !self.docs.is_empty();
        let debugging = self.debug.is_some();
        // Every entry is a keymap command, so the shortcut shown always matches the preset.
        let labels: std::collections::HashMap<Command, String> = Command::ALL.iter().map(|command| (*command, self.keymap.label(*command))).collect();
        let mut run: Option<Command> = None;
        let mut entry = |ui: &mut Ui, enabled: bool, text: &str, command: Command| {
            if widgets::menu_item(ui, th, command.icon(), text, labels[&command].as_str(), enabled) {
                run = Some(command);
            }
        };
        let plain = |ui: &mut Ui, enabled: bool, glyph: &str, text: &str| -> bool { widgets::menu_item(ui, th, glyph, text, "", enabled) };
        let mut build: Option<BuildAction> = None;
        let mut other: Option<&'static str> = None;
        let mut external_tool: Option<String> = None;

        ui.menu_button(title("File"), |ui| {
            ui.set_min_width(270.0);
            entry(ui, true, "New project…", Command::NewProject);
            entry(ui, true, "Open folder…", Command::OpenFolder);
            if plain(ui, true, icons::ACCOUNT_TREE, "Open solution or project…") {
                other = Some("open-solution");
            }
            ui.separator();
            entry(ui, has_doc, "Save", Command::Save);
            entry(ui, has_doc, "Save all", Command::SaveAll);
            entry(ui, has_doc, "Close tab", Command::CloseTab);
            ui.separator();
            if plain(ui, has_solution, icons::CLOSE, "Close solution") {
                other = Some("close-solution");
            }
            entry(ui, true, "Settings…", Command::Settings);
            if plain(ui, true, icons::CANCEL, "Exit") {
                other = Some("exit");
            }
        });
        ui.menu_button(title("Edit"), |ui| {
            ui.set_min_width(270.0);
            entry(ui, has_doc, "Undo", Command::Undo);
            entry(ui, has_doc, "Redo", Command::Redo);
            ui.separator();
            entry(ui, has_doc, "Extend selection", Command::ExtendSelection);
            entry(ui, has_doc, "Shrink selection", Command::ShrinkSelection);
            entry(ui, has_doc, "Add caret above", Command::AddCaretAbove);
            entry(ui, has_doc, "Add caret below", Command::AddCaretBelow);
            entry(ui, has_doc, "Add next occurrence", Command::AddNextOccurrence);
            entry(ui, has_doc, "Select all occurrences", Command::SelectAllOccurrences);
            let column_mode = self.docs.get(self.active).is_some_and(|d| d.column_mode);
            entry(ui, has_doc, if column_mode { "Column selection mode (on)" } else { "Column selection mode" }, Command::ColumnSelectionMode);
            ui.separator();
            entry(ui, has_doc, "Fold", Command::FoldAtCaret);
            entry(ui, has_doc, "Unfold", Command::UnfoldAtCaret);
            entry(ui, has_doc, "Fold all (to definitions)", Command::FoldAll);
            entry(ui, has_doc, "Unfold all", Command::UnfoldAll);
            let wrapping = self.docs.get(self.active).is_some_and(|d| d.wrap_enabled());
            entry(ui, has_doc, if wrapping { "Word wrap (on)" } else { "Word wrap" }, Command::ToggleWordWrap);
            ui.separator();
            entry(ui, has_doc, "Find in file", Command::Find);
            entry(ui, has_doc, "Replace in file", Command::Replace);
            entry(ui, has_solution, "Find in files", Command::FindInFiles);
            entry(ui, has_solution, "Replace in files", Command::ReplaceInFiles);
            entry(ui, has_doc, "Go to line…", Command::GoToLine);
            ui.separator();
            entry(ui, has_doc, "Format document", Command::Format);
            entry(ui, has_doc, "Refactor this…", Command::RefactorThis);
            entry(ui, has_doc, "Generate…", Command::Generate);
            entry(ui, has_solution, "Code cleanup…", Command::CodeCleanup);
            entry(ui, has_doc, "Toggle line comment", Command::ToggleComment);
            entry(ui, has_doc, "Duplicate line", Command::DuplicateLine);
            entry(ui, has_doc, "Delete line", Command::DeleteLine);
            entry(ui, has_doc, "Move line up", Command::MoveLineUp);
            entry(ui, has_doc, "Move line down", Command::MoveLineDown);
        });
        ui.menu_button(title("Navigate"), |ui| {
            ui.set_min_width(270.0);
            entry(ui, self.nav.history.can_back(), "Back", Command::NavigateBack);
            entry(ui, self.nav.history.can_forward(), "Forward", Command::NavigateForward);
            ui.separator();
            entry(ui, has_solution, "Search everywhere", Command::SearchEverywhere);
            entry(ui, has_solution, "Recent files…", Command::RecentFiles);
            entry(ui, has_doc, "Go to definition", Command::GoToDefinition);
            entry(ui, has_doc, "Find usages", Command::FindUsages);
            entry(ui, has_doc, "Rename symbol…", Command::Rename);
            entry(ui, has_doc, "Type hierarchy", Command::TypeHierarchy);
            entry(ui, has_doc, "Call hierarchy", Command::CallHierarchy);
            entry(ui, has_solution, "TODO comments", Command::ShowTodo);
            ui.separator();
            entry(ui, true, "Next tab", Command::NextTab);
            entry(ui, true, "Previous tab", Command::PreviousTab);
            ui.separator();
            entry(ui, has_doc, "Toggle bookmark", Command::ToggleBookmark);
            entry(ui, has_solution, "Next bookmark", Command::NextBookmark);
            entry(ui, has_solution, "Previous bookmark", Command::PreviousBookmark);
            entry(ui, has_solution, "Bookmarks…", Command::ShowBookmarks);
        });
        ui.menu_button(title("Build"), |ui| {
            ui.set_min_width(270.0);
            let idle = has_solution && self.build_cancel.is_none();
            entry(ui, idle, "Build solution", Command::Build);
            for (action, glyph, text) in [
                (BuildAction::Rebuild, icons::REFRESH, "Rebuild solution"),
                (BuildAction::Clean, icons::CLEANING_SERVICES, "Clean solution"),
                (BuildAction::Restore, icons::DOWNLOAD, "Restore NuGet packages"),
            ] {
                if plain(ui, idle, glyph, text) {
                    build = Some(action);
                }
            }
        });
        ui.menu_button(title("Run"), |ui| {
            ui.set_min_width(270.0);
            let idle = has_solution && self.run_cancel.is_none() && self.build_cancel.is_none();
            entry(ui, idle || debugging, if debugging { "Continue" } else { "Debug" }, Command::Debug);
            entry(ui, idle && !debugging, "Run without debugging", Command::Run);
            if plain(ui, idle && !debugging && self.can_hot_reload(), icons::BOLT, "Run with hot reload") {
                other = Some("hot-reload");
            }
            if self.hot_reload_running() && plain(ui, true, icons::RESTART_ALT, "Restart (hot reload)") {
                other = Some("hot-reload-restart");
            }
            entry(ui, self.run_cancel.is_some() || self.build_cancel.is_some() || debugging, "Stop", Command::Stop);
            if plain(ui, has_solution, icons::TUNE, "Edit configurations…") {
                other = Some("run-configs");
            }
            ui.separator();
            entry(ui, debugging, "Step over", Command::StepOver);
            entry(ui, debugging, "Step into", Command::StepInto);
            entry(ui, debugging, "Step out", Command::StepOut);
            entry(ui, has_doc && has_solution, "Run to cursor", Command::RunToCursor);
            entry(ui, debugging, "Evaluate expression…", Command::Evaluate);
            entry(ui, has_doc, "Toggle breakpoint", Command::ToggleBreakpoint);
            if plain(ui, has_solution, icons::FIBER_MANUAL_RECORD, "View breakpoints") {
                other = Some("breakpoints");
            }
            if plain(ui, has_solution && !debugging, icons::LAN, "Attach to process…") {
                other = Some("attach");
            }
            ui.separator();
            let tests_idle = has_solution && self.tests.running.is_none();
            let file_has_tests = self.docs.get(self.active).is_some_and(|d| !d.test_marks.is_empty());
            let any_failed = self.tests.results.values().any(|r| r.outcome == crate::core::unittest::Outcome::Failed);
            for (id, glyph, text, enabled) in [
                ("tests-all", icons::SCIENCE, "Run all tests", tests_idle),
                ("tests-file", icons::PLAY_CIRCLE, "Run the tests of this file", tests_idle && file_has_tests),
                ("tests-failed", icons::RESTART_ALT, "Run the failed tests", tests_idle && any_failed),
                ("tests-window", icons::SCIENCE, "Show the tests", has_solution),
            ] {
                if plain(ui, enabled, glyph, text) {
                    other = Some(id);
                }
            }
        });
        ui.menu_button(title("Tools"), |ui| {
            ui.set_min_width(270.0);
            entry(ui, true, "Terminal", Command::ToggleTerminal);
            let (tool, configure) = self.external_tools_menu(ui, th);
            external_tool = tool;
            if configure {
                other = Some("plugins");
            }
            for (id, glyph, text, enabled) in [
                ("sdk", icons::DEPLOYED_CODE, "SDKs & tools", true),
                ("chat", icons::SMART_TOY, "AI chat", true),
                ("ai", icons::AUTO_AWESOME, "AI assistance", true),
                ("nuget", icons::PACKAGE_2, "Libs (NuGet packages)", has_solution),
                ("security", icons::SHIELD, "Check for vulnerabilities (CVE)", has_solution),
                ("security-ai", icons::AUTO_AWESOME, "Security review with AI", has_solution),
                ("reindex", icons::DATABASE, "Rebuild the code index", has_solution),
                ("protobuf", icons::SCHEMA, "Protobuf Explorer", has_solution && self.protos.count > 0),
                ("restart-lsp", icons::RESTART_ALT, "Restart the language server", has_solution),
                ("update", icons::SYSTEM_UPDATE_ALT, "Check for updates…", true),
            ] {
                if plain(ui, enabled, glyph, text) {
                    other = Some(id);
                }
            }
        });

        if let Some(command) = run {
            self.run_command(command);
        }
        if let Some(tool) = external_tool {
            self.run_external_tool(&tool, None);
        }
        if let Some(action) = build {
            self.build(action);
        }
        match other {
            Some("open-solution") => self.pick_solution(),
            Some("close-solution") => {
                self.close_solution();
                self.db.set_setting(keys::LAST_SOLUTION, "");
            }
            Some("exit") => self.quit(),
            Some("sdk") => self.open_settings(SettingsTab::Sdk),
            Some("plugins") => self.open_settings(SettingsTab::Plugins),
            Some("ai") => self.open_settings(SettingsTab::Ai),
            Some("protobuf") => self.open_proto_explorer(None),
            Some("chat") => self.show_chat(),
            Some("nuget") => {
                self.show_tool(Tool::NuGet);
            }
            Some("security") => {
                self.show_tool(Tool::Security);
                self.check_security();
            }
            Some("security-ai") => self.review_security(None),
            Some("reindex") => self.reindex(),
            Some("restart-lsp") => self.restart_language_server(),
            Some("update") => self.check_for_updates(true),
            Some("run-configs") => self.edit_run_configs(),
            Some("breakpoints") => self.show_breakpoints(),
            Some("attach") => self.open_attach_dialog(),
            Some("hot-reload") => self.run_hot_reload(),
            Some("hot-reload-restart") => self.hot_reload_restart(),
            Some("tests-all") => self.run_tests(vec![]),
            Some("tests-file") => {
                // Every test of the file: the run icons hold them (class marks repeat ids).
                let mut ids: Vec<String> = self.docs.get(self.active).map(|d| d.test_marks.iter().flat_map(|m| m.ids.clone()).collect()).unwrap_or_default();
                ids.sort();
                ids.dedup();
                self.run_tests(ids);
            }
            Some("tests-failed") => {
                let ids = self.tests.results.iter().filter(|(_, r)| r.outcome == crate::core::unittest::Outcome::Failed).map(|(id, _)| id.clone()).collect();
                self.run_tests(ids);
            }
            Some("tests-window") => {
                self.show_tool(Tool::Tests);
            }
            _ => {}
        }
    }

    // --------------------------------------------------------------------- rail

    // --------------------------------------------------------------- status bar

    fn status_bar(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let (errors, warnings) = self.problem_counts();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let problems = ui
                .horizontal(|ui| {
                    widgets::icon(ui, icons::ERROR, 14.0, if errors > 0 { c.error } else { c.outline });
                    widgets::text(ui, errors.to_string(), widgets::small(), if errors > 0 { c.error } else { c.on_surface_variant });
                    widgets::icon(ui, icons::WARNING, 14.0, if warnings > 0 { c.warning } else { c.outline });
                    widgets::text(ui, warnings.to_string(), widgets::small(), if warnings > 0 { c.warning } else { c.on_surface_variant });
                })
                .response
                .interact(Sense::click());
            if problems.on_hover_text(tr("Open the problems list")).clicked() {
                self.toggle_tool(Tool::Problems);
            }
            ui.add_space(8.0);
            self.git_status_item(ui, th);
            self.tools_status_items(ui, th);

            // What is happening in the background.
            let activity = if self.build_cancel.is_some() {
                Some("Building…".to_string())
            } else if self.run_cancel.is_some() {
                Some("Running".to_string())
            } else if let Some((done, total)) = self.index_progress {
                Some(if total > 0 { trf("Indexing {0}/{1}", &[&done.to_string(), &total.to_string()]) } else { "Indexing…".to_string() })
            } else if let Some(tool) = &self.sdk.busy_tool {
                Some(format!("{tool}…"))
            } else if !self.sdk.installs.is_empty() {
                Some(trf("Downloading {0}…", &[tr(&self.sdk.installs.keys().next().cloned().unwrap_or_default())]))
            } else if matches!(self.lsp_state, LspState::Starting | LspState::Loading) {
                Some(if self.lsp_status.is_empty() { "Loading projects…".to_string() } else { self.lsp_status.clone() })
            } else if let Some(server) = self.servers.values().find(|s| s.client.is_some() && s.state == LspState::Starting) {
                Some(server.status.clone())
            } else if let Some(status) = self.servers.values().map(|s| s.status.clone()).find(|s| !s.is_empty()) {
                Some(status)
            } else {
                None
            };
            if let Some(chord) = self.keymap.pending_label() {
                widgets::badge(ui, &chord, c.tertiary_container, c.on_tertiary_container);
                ui.ctx().request_repaint_after_secs(0.5);
            }
            if let Some(activity) = activity {
                let (bar, _) = ui.allocate_exact_size(vec2(60.0, 4.0), Sense::hover());
                widgets::paint_progress(ui, th, bar, None);
                widgets::text(ui, activity, widgets::small(), c.on_surface_variant);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                match &self.update {
                    super::app::UpdateState::Available(release) | super::app::UpdateState::Ready(release) => {
                        if widgets::chip(ui, th, Some(icons::SYSTEM_UPDATE_ALT), &trf("Update {0}", &[&release.version]), true).clicked() {
                            self.dialog = Some(Dialog::Update);
                        }
                    }
                    super::app::UpdateState::Downloading(_, fraction) => {
                        widgets::text(ui, trf("Updating… {0}%", &[&format!("{:.0}", fraction * 100.0)]), widgets::small(), c.primary);
                    }
                    _ => {}
                }
                // The toolchain of the active file (or of the solution) and its code intelligence.
                let kind = self.server_kind(self.active).unwrap_or(ServerKind::CSharp);
                let toolchain = kind.toolchain().or_else(|| {
                    let solution = self.solution.as_ref()?;
                    if solution.projects.iter().any(|p| p.is_dotnet()) { None } else { solution.projects.iter().find_map(|p| p.toolchain()) }
                });
                let kind = toolchain.map(Toolchain::server).unwrap_or(kind);
                let (sdk_text, sdk_ok) = match toolchain {
                    Some(toolchain) => match self.toolchains.get(&toolchain) {
                        Some(status) => {
                            let main = status.tools.iter().find(|t| t.found());
                            (main.map(|t| format!("{} {}", t.name, t.version.clone().unwrap_or_default())).unwrap_or_else(|| trf("No {0} toolchain", &[toolchain.short()])), status.is_ready())
                        }
                        None => (toolchain.short().to_string(), true),
                    },
                    None => match self.env.active() {
                        Some(installation) => (installation.sdks().first().map(|s| format!(".NET SDK {}", s.text)).unwrap_or_default(), true),
                        None => ("No .NET SDK".to_string(), false),
                    },
                };
                let response = widgets::text(ui, sdk_text, widgets::small(), if sdk_ok { c.on_surface_variant } else { c.error }).interact(Sense::click());
                if response.on_hover_text(tr("Manage SDKs and toolchains")).clicked() {
                    if let Some(toolchain) = toolchain {
                        self.sdk.lang = super::app::SdkLang::Toolchain(toolchain);
                    }
                    self.open_settings(SettingsTab::Sdk);
                }
                let (state, _) = self.server_state(kind);
                let language = kind.language_label();
                let (glyph, color, tip) = match &state {
                    LspState::Ready => (icons::AUTO_AWESOME, c.primary, trf("{0} code intelligence is ready ({1})", &[language, tr(kind.label())])),
                    LspState::Starting | LspState::Loading => (icons::HOURGLASS_EMPTY, c.on_surface_variant, trf("{0} code intelligence is loading", &[language])),
                    LspState::Off(reason) => (icons::AUTO_AWESOME, c.outline, tr(reason).to_string()),
                };
                widgets::icon(ui, glyph, 14.0, color).on_hover_text(tip);
                if let Some(doc) = self.docs.get(self.active) {
                    let (line, column) = doc.caret_line_col();
                    widgets::text(ui, doc.language.label(), widgets::small(), c.on_surface_variant);
                    widgets::text(ui, match doc.buffer.line_ending { "\r\n" => "CRLF", "\r" => "CR", _ => "LF" }, widgets::small(), c.on_surface_variant);
                    widgets::text(ui, if doc.bom { "UTF-8 BOM" } else { "UTF-8" }, widgets::small(), c.on_surface_variant);
                    // Indentation, and where it comes from (.editorconfig or the default).
                    let indent = if doc.indent == "\t" { trf("Tab {0}", &[&doc.config.tab_width().to_string()]) } else { trf("Spaces {0}", &[&doc.indent.len().to_string()]) };
                    let source = if doc.config.files.is_empty() {
                        tr("Default indentation (no .editorconfig applies to this file)").to_string()
                    } else {
                        let files: Vec<String> = doc.config.files.iter().map(|f| f.display().to_string()).collect();
                        trf("From .editorconfig:\n{0}", &[&files.join("\n")])
                    };
                    let color = if doc.config.files.is_empty() { c.on_surface_variant } else { c.primary };
                    widgets::text(ui, indent, widgets::small(), color).on_hover_text(source);
                    let selected = doc.sel.range().len();
                    let mut position = if selected > 0 { trf("Ln {0}, Col {1} ({2} selected)", &[&(line + 1).to_string(), &(column + 1).to_string(), &selected.to_string()]) } else { trf("Ln {0}, Col {1}", &[&(line + 1).to_string(), &(column + 1).to_string()]) };
                    // Multiple carets: how many, and what they select together.
                    if doc.caret_count() > 1 {
                        let selected: usize = doc.all_carets().0.iter().map(|s| s.range().len()).sum();
                        position = if selected > 0 { trf("{0} carets ({1} selected)", &[&doc.caret_count().to_string(), &selected.to_string()]) } else { trf("{0} carets", &[&doc.caret_count().to_string()]) };
                    }
                    widgets::text(ui, position, widgets::small(), c.on_surface_variant);
                }
                if let Some(stats) = &self.index_stats {
                    widgets::text(ui, trf("{0} files · {1} symbols", &[&stats.files.to_string(), &stats.symbols.to_string()]), widgets::small(), c.outline).on_hover_text(trf("Code index up to date ({0}s, {1} file(s) re-indexed)", &[&format!("{:.2}", stats.seconds), &stats.updated.to_string()]));
                }
            });
        });
    }

    // ------------------------------------------------------------- bottom tabs

    // -------------------------------------------------------------- editor area

    /// The editor area: the groups of the main window (split side by side or stacked), the
    /// sashes between them, and the drop zones while a tab is dragged.
    fn editor_area(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        self.active = self.active.min(self.docs.len() - 1);
        let paths: Vec<PathBuf> = self.docs.iter().map(|d| d.path.clone()).collect();
        let active_path = self.docs[self.active].path.clone();
        self.editors.reconcile(&paths, Some(&active_path));
        let area = ui.available_rect_before_wrap();
        let (cells, sashes) = self.editors.rects(area, 6.0);
        let mut targets = Vec::new();
        for (group, rect) in cells {
            let inner = ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)), |ui| {
                ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                self.editor_group(ui, th, group, false)
            });
            targets.extend(inner.inner);
        }
        // Sashes between the groups: drag to resize.
        for (path, node, sash, side_by_side) in sashes {
            let response = ui.interact(sash, ui.scope_id().with(("editor-sash", &path)), Sense::drag());
            ui.painter().rect_filled(sash, 0.0, c.surface_container);
            if response.hovered() || response.dragged() {
                let line = if side_by_side { Rect::from_center_size(sash.center(), vec2(2.0, sash.height())) } else { Rect::from_center_size(sash.center(), vec2(sash.width(), 2.0)) };
                ui.painter().rect_filled(line, 0.0, Theme::alpha(c.primary, 0.7));
                ui.ctx().set_cursor_icon(if side_by_side { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
            }
            if response.dragged() {
                if let Some(pointer) = ui.ctx().pointer_latest_pos() {
                    let ratio = if side_by_side { (pointer.x - node.left()) / node.width() } else { (pointer.y - node.top()) / node.height() };
                    self.editors.set_ratio(&path, ratio);
                }
            }
        }
        ui.allocate_rect(area, Sense::hover());
        self.editor_tab_drop(ui, th, &targets);
    }

    /// While an editor tab is dragged: where it would go (another place in a tab strip, a
    /// side of a group to split it, the middle of another group, or outside the window for a
    /// window of its own), and the drop.
    fn editor_tab_drop(&mut self, ui: &mut Ui, th: &Theme, targets: &[GroupTargets]) {
        let Some(from) = self.tab_drag else { return };
        let c = th.c;
        let Some(path) = self.docs.get(from).map(|d| d.path.clone()) else {
            self.tab_drag = None;
            return;
        };
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.tab_drag = None;
            return;
        }
        let pointer = ctx.pointer_latest_pos();
        let window = ctx.content_rect();
        let source = self.editors.group_of(&path);
        let mut drop: Option<TabDrop> = None;
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("editor-tab-drop")));
        match pointer {
            Some(p) if window.shrink(2.0).contains(p) => {
                for target in targets {
                    if target.strip.contains(p) {
                        let index = target.tabs.iter().position(|r| p.x < r.center().x).unwrap_or(target.tabs.len());
                        let x = target.tabs.get(index).map(|r| r.left()).or(target.tabs.last().map(|r| r.right())).unwrap_or(target.strip.left() + 4.0);
                        painter.rect_filled(Rect::from_min_max(pos2(x - 1.5, target.strip.top() + 6.0), pos2(x + 1.5, target.strip.bottom())), CornerRadius::same(2), c.primary);
                        drop = Some(TabDrop::Move(target.group, Some(index)));
                        break;
                    }
                    if target.rect.contains(p) {
                        let r = target.rect;
                        let (fx, fy) = ((p.x - r.left()) / r.width(), (p.y - r.top()) / r.height());
                        let side = if fx < 0.25 { Some(Side::Left) } else if fx > 0.75 { Some(Side::Right) } else if fy < 0.25 { Some(Side::Top) } else if fy > 0.75 { Some(Side::Bottom) } else { None };
                        let alone = self.editors.group(target.group).is_some_and(|g| g.tabs.len() == 1 && g.tabs[0] == path);
                        let (zone, label, action) = match side {
                            Some(_) if alone => break,
                            Some(Side::Left) => (Rect::from_min_max(r.min, pos2(r.center().x, r.bottom())), "Split left", TabDrop::Split(target.group, Side::Left)),
                            Some(Side::Right) => (Rect::from_min_max(pos2(r.center().x, r.top()), r.max), "Split right", TabDrop::Split(target.group, Side::Right)),
                            Some(Side::Top) => (Rect::from_min_max(r.min, pos2(r.right(), r.center().y)), "Split up", TabDrop::Split(target.group, Side::Top)),
                            Some(Side::Bottom) => (Rect::from_min_max(pos2(r.left(), r.center().y), r.max), "Split down", TabDrop::Split(target.group, Side::Bottom)),
                            None if source != Some(target.group) => (r, "Move to this group", TabDrop::Move(target.group, None)),
                            None => break,
                        };
                        painter.rect(zone.shrink(4.0), CornerRadius::same(10), Theme::alpha(c.primary_container, 0.55), egui::Stroke::new(2.0, c.primary), egui::StrokeKind::Inside);
                        painter.text(zone.center(), Align2::CENTER_CENTER, tr(label), egui::FontId::new(14.0, super::theme::medium()), c.on_primary_container);
                        drop = Some(action);
                        break;
                    }
                }
            }
            // Out of the window (or lost by the window while dragging): a window of its own.
            _ => drop = Some(TabDrop::Float),
        }
        // What is dragged follows the pointer.
        if let Some(p) = pointer {
            let name = self.docs[from].name.clone();
            let hint = match drop {
                Some(TabDrop::Float) => trf("  {0}  ·  new window  ", &[&name]),
                _ => format!("  {name}  "),
            };
            let galley = painter.layout_no_wrap(hint, widgets::label(), c.on_primary);
            let at = pos2(p.x.min(window.right() - galley.size().x - 30.0), p.y.min(window.bottom() - 30.0));
            let rect = Rect::from_min_size(at + vec2(14.0, 10.0), galley.size() + vec2(24.0, 10.0));
            painter.rect_filled(rect, CornerRadius::same(8), c.primary);
            super::fileicons::paint(&painter, pos2(rect.left() + 12.0, rect.center().y), 13.0, &path, true);
            painter.galley(pos2(rect.left() + 20.0, rect.center().y - galley.size().y / 2.0), galley, c.on_primary);
        }
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        if ctx.input(|i| i.pointer.any_released() || !i.pointer.any_down()) {
            self.tab_drag = None;
            match drop {
                Some(TabDrop::Move(group, index)) => self.editors.move_to(&path, group, index),
                Some(TabDrop::Split(group, side)) => {
                    self.editors.split(&path, group, side);
                }
                Some(TabDrop::Float) => {
                    self.editors.float(&path);
                }
                None => {}
            }
            self.docs[from].request_focus = true;
            self.active = from;
        }
    }

    /// The editor windows: groups of tabs in windows of their own.
    pub(super) fn floating_editors(&mut self, ctx: &egui::Context) {
        let th = self.th.clone();
        let main = ctx.input(|i| i.viewport().outer_rect);
        for (index, group) in self.editors.floating.clone().into_iter().enumerate() {
            let Some(info) = self.editors.group(group).cloned() else { continue };
            let title = info.active.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let origin = main.map(|r| r.center() - vec2(420.0, 300.0)).unwrap_or(pos2(100.0, 100.0)) + vec2(36.0, 36.0) * index as f32;
            let builder = egui::ViewportBuilder::default()
                .with_title(format!("{title} — NextIDE"))
                .with_position(origin)
                .with_inner_size([860.0, 620.0])
                .with_min_inner_size([360.0, 240.0])
                .with_icon(super::toolwin::window_icon());
            let mut dock = false;
            ctx.show_viewport_immediate(egui::ViewportId::from_hash_of(("nextide-editor-window", group)), builder, |ui, class| {
                if ui.input(|i| i.viewport().close_requested()) {
                    dock = true;
                }
                let c = th.c;
                let body = |app: &mut App, ui: &mut Ui| {
                    // Shortcuts (save, search…) work in an editor window too.
                    app.shortcuts(ui);
                    app.editor_group(ui, &th, group, true);
                };
                if class == egui::ViewportClass::EmbeddedWindow {
                    body(self, ui);
                } else {
                    egui::CentralPanel::default().frame(Frame::NONE.fill(c.surface).inner_margin(Margin::ZERO)).show(ui, |ui| body(self, ui));
                }
            });
            if dock || self.editor_dock_requested == Some(group) {
                self.editor_dock_requested = None;
                self.editors.dock(group);
            }
        }
    }

    /// One group of tabs: its tab strip, the breadcrumb and the editor of its active file.
    /// Returns where tabs can be dropped on it.
    fn editor_group(&mut self, ui: &mut Ui, th: &Theme, group: super::editorgroups::GroupId, floating: bool) -> Vec<GroupTargets> {
        let c = th.c;
        let Some(info) = self.editors.group(group).cloned() else { return vec![] };
        let tabs: Vec<usize> = info.tabs.iter().filter_map(|t| self.docs.iter().position(|d| d.path == *t)).collect();
        let Some(active) = info.active.as_ref().and_then(|a| self.docs.iter().position(|d| d.path == *a)).or(tabs.last().copied()) else { return vec![] };
        let focused = self.editors.focused == group;
        let group_rect = ui.max_rect();
        // A click in a group that is not focused makes its file the active one.
        if !focused && ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| group_rect.contains(p))) && self.tab_drag.is_none() {
            self.active = active;
        }
        let split = self.editors.is_split() || floating || !self.editors.floating.is_empty();
        let neighbour = self.editors.neighbour(group);

        // Tab strip.
        let strip = Frame::NONE.fill(c.surface_container_low).corner_radius(if floating { CornerRadius::ZERO } else { CornerRadius { nw: widgets::RADIUS_L, ne: widgets::RADIUS_L, sw: 0, se: 0 } });
        let mut activate = None;
        let mut close = None;
        let mut tab_rects: Vec<Rect> = Vec::new();
        let mut drag_start: Option<usize> = None;
        let mut tab_action: Option<(usize, TabAction)> = None;
        let mut dock = false;
        let strip_response = strip.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let buttons = if floating { 34.0 } else { 0.0 };
            let width = ui.available_width() - buttons;
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(vec2(width, 38.0), Layout::left_to_right(Align::Center), |ui| {
                    egui::ScrollArea::horizontal().id_salt(("tabs", group)).auto_shrink([false, true]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.add_space(4.0);
                            for &index in &tabs {
                                let doc = &self.docs[index];
                                let selected = index == active;
                                let font = widgets::body();
                                let name_width = ui.painter().layout_no_wrap(doc.name.clone(), font.clone(), c.on_surface).size().x;
                                let (rect, response) = ui.allocate_exact_size(vec2(34.0 + name_width + 34.0, 38.0), if floating { Sense::click() } else { Sense::click_and_drag() });
                                tab_rects.push(rect);
                                if response.drag_started() {
                                    drag_start = Some(index);
                                }
                                // The active tab is scrolled into view when it changes.
                                if selected {
                                    let key = egui::Id::unique(("editor-tab-revealed", group));
                                    if ui.data(|d| d.get_temp::<PathBuf>(key)).as_ref() != Some(&doc.path) {
                                        response.scroll_to_me(None);
                                        ui.data_mut(|d| d.insert_temp(key, doc.path.clone()));
                                    }
                                }
                                if self.tab_drag == Some(index) {
                                    ui.painter().rect_stroke(rect.shrink2(vec2(1.0, 0.0)).with_min_y(rect.top() + 4.0), CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, egui::Stroke::new(1.5, c.primary), egui::StrokeKind::Inside);
                                }
                                let radius = CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 };
                                if selected {
                                    ui.painter().rect_filled(rect.shrink2(vec2(1.0, 0.0)).with_min_y(rect.top() + 4.0), radius, c.surface);
                                } else if response.hovered() {
                                    ui.painter().rect_filled(rect.shrink2(vec2(1.0, 0.0)).with_min_y(rect.top() + 4.0), radius, th.hover());
                                }
                                let fg = if selected { c.on_surface } else { c.on_surface_variant };
                                let worst = doc.diagnostics.iter().map(|d| d.severity).min();
                                // The file's icon; problems in the file put a dot on its corner.
                                let icon_center = pos2(rect.left() + 20.0, rect.center().y + 2.0);
                                super::fileicons::paint(ui.painter(), icon_center, 15.0, &doc.path, false);
                                if let Some(dot) = match worst {
                                    Some(Severity::Error) => Some(c.error),
                                    Some(Severity::Warning) => Some(c.warning),
                                    _ => None,
                                } {
                                    ui.painter().circle(icon_center + vec2(7.0, 6.0), 3.5, dot, egui::Stroke::new(1.5, c.surface_container_low));
                                }
                                ui.painter().text(pos2(rect.left() + 34.0, rect.center().y + 2.0), Align2::LEFT_CENTER, &doc.name, font, fg);
                                if selected {
                                    // The group with the focus underlines its tab in the accent colour.
                                    let underline = if focused || !split { c.primary } else { c.outline };
                                    ui.painter().rect_filled(egui::Rect::from_min_max(pos2(rect.left() + 12.0, rect.bottom() - 3.0), pos2(rect.right() - 12.0, rect.bottom())), CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, underline);
                                }
                                // Close button, or the unsaved dot.
                                let close_rect = egui::Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y + 2.0), vec2(20.0, 20.0));
                                let close_response = ui.interact(close_rect, ui.scope_id().with(("close", index)), Sense::click());
                                if close_response.hovered() {
                                    ui.painter().circle_filled(close_rect.center(), 10.0, th.pressed());
                                    ui.painter().text(close_rect.center(), Align2::CENTER_CENTER, icons::CLOSE, widgets::icon_font(14.0), c.on_surface);
                                } else if doc.buffer.is_modified() {
                                    ui.painter().circle_filled(close_rect.center(), 4.0, c.primary);
                                } else if selected || response.hovered() {
                                    ui.painter().text(close_rect.center(), Align2::CENTER_CENTER, icons::CLOSE, widgets::icon_font(14.0), c.outline);
                                }
                                if close_response.clicked() || response.middle_clicked() {
                                    close = Some(index);
                                } else if response.clicked() {
                                    activate = Some(index);
                                }
                                let response = response.on_hover_text(doc.path.display().to_string());
                                response.context_menu(|ui| {
                                    ui.set_min_width(230.0);
                                    for (glyph, text, action) in [
                                        (icons::CLOSE, "Close", TabAction::Close),
                                        (icons::TAB_CLOSE, "Close others", TabAction::CloseOthers),
                                        (icons::KEYBOARD_ARROW_RIGHT, "Close tabs to the right", TabAction::CloseRight),
                                        (icons::CLOSE_SMALL, "Close saved tabs", TabAction::CloseSaved),
                                        (icons::DELETE_SWEEP, "Close all", TabAction::CloseAll),
                                    ] {
                                        if widgets::menu_item(ui, th, glyph, text, "", true) {
                                            tab_action = Some((index, action));
                                        }
                                    }
                                    ui.separator();
                                    let alone = tabs.len() == 1;
                                    if !floating {
                                        if widgets::menu_item(ui, th, icons::RIGHT_PANEL_OPEN, "Split right", "", !alone) {
                                            tab_action = Some((index, TabAction::SplitRight));
                                        }
                                        if widgets::menu_item(ui, th, icons::DOCK_TO_BOTTOM, "Split down", "", !alone) {
                                            tab_action = Some((index, TabAction::SplitDown));
                                        }
                                        if let Some(_) = neighbour {
                                            if widgets::menu_item(ui, th, icons::SWAP_HORIZ, "Move to the other group", "", true) {
                                                tab_action = Some((index, TabAction::MoveToOther));
                                            }
                                        }
                                        if widgets::menu_item(ui, th, icons::OPEN_IN_NEW, "Open in a new window", "", true) {
                                            tab_action = Some((index, TabAction::Float));
                                        }
                                    } else if widgets::menu_item(ui, th, icons::DOCK_TO_BOTTOM, "Dock back into the main window", "", true) {
                                        dock = true;
                                    }
                                    ui.separator();
                                    if widgets::menu_item(ui, th, icons::SAVE, "Save", "", doc.buffer.is_modified()) {
                                        tab_action = Some((index, TabAction::Save));
                                    }
                                    if widgets::menu_item(ui, th, icons::ACCOUNT_TREE, "Reveal in explorer", "", true) {
                                        tab_action = Some((index, TabAction::Reveal));
                                    }
                                    if super::apidoc::documentable(&doc.path) && widgets::menu_item(ui, th, icons::LIBRARY_BOOKS, "Documentation", "", true) {
                                        tab_action = Some((index, TabAction::Documentation));
                                    }
                                    if widgets::menu_item(ui, th, icons::LAUNCH, "Open with the default application", "", true) {
                                        tab_action = Some((index, TabAction::OpenWith(false)));
                                    }
                                    if cfg!(windows) && widgets::menu_item(ui, th, icons::APPS, "Open with…", "", true) {
                                        tab_action = Some((index, TabAction::OpenWith(true)));
                                    }
                                    if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy path", "", true) {
                                        tab_action = Some((index, TabAction::CopyPath));
                                    }
                                });
                            }
                        });
                    });
                });
                if floating {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(4.0);
                        if widgets::icon_button(ui, th, icons::DOCK_TO_BOTTOM, "Dock back into the main window").clicked() {
                            dock = true;
                        }
                    });
                }
            });
        });
        let strip_rect = strip_response.response.rect;
        if dock {
            self.editor_dock_requested = Some(group);
        }
        if let Some(index) = drag_start {
            self.tab_drag = Some(index);
        }
        if let Some((index, action)) = tab_action {
            self.tab_action(index, action);
            if self.docs.is_empty() {
                return vec![];
            }
            return vec![];
        }
        if let Some(index) = activate {
            self.active = index;
            self.docs[index].request_focus = true;
        }
        if let Some(index) = close {
            self.request_close_doc(index);
            return vec![];
        }
        let Some(active) = info.active.as_ref().and_then(|a| self.docs.iter().position(|d| d.path == *a)).or(tabs.last().copied()) else { return vec![] };
        let active = if activate.is_some() { self.active } else { active };
        let targets = vec![GroupTargets { group, rect: group_rect, strip: strip_rect, tabs: tab_rects }];
        // A diff, blame, history or log tab of the Git window.
        if self.git.tabs.contains_key(&self.docs[active].path) {
            self.git_tab_view(ui, th, active);
            return targets;
        }

        // Breadcrumb: project › folders › file › enclosing symbols.
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let project = self.solution.as_ref().and_then(|s| s.project_for_file(&self.docs[active].path)).map(|p| (p.name.clone(), p.dir().to_path_buf(), p.kind));
        let doc = &mut self.docs[active];
        let caret_line = doc.caret_line_col().0 + 1;
        let symbols = doc.symbols();
        // Text, icon glyph, and whether the file icon is shown instead.
        let mut crumbs: Vec<(String, Option<&'static str>, bool)> = Vec::new();
        let base = match &project {
            Some((name, dir, kind)) => {
                crumbs.push((name.clone(), Some(project_icon(*kind)), false));
                Some(dir.clone())
            }
            None => root,
        };
        // Pages NextIDE generates (documentation views) by their name only.
        let generated = doc.path.starts_with(&self.paths.cache).then(|| doc.path.file_name().map(PathBuf::from)).flatten();
        let relative = generated.unwrap_or_else(|| base.as_ref().and_then(|b| doc.path.strip_prefix(b).ok()).unwrap_or(&doc.path).to_path_buf());
        let parts: Vec<String> = relative.components().map(|p| p.as_os_str().to_string_lossy().to_string()).collect();
        for (index, part) in parts.iter().enumerate() {
            crumbs.push((part.clone(), None, index == parts.len() - 1));
        }
        // Enclosing declarations: the last symbol of each depth that starts before the caret.
        let mut chain: Vec<&crate::core::syntax::Symbol> = Vec::new();
        for symbol in symbols.iter().filter(|s| s.line <= caret_line) {
            chain.truncate(symbol.depth);
            if chain.len() == symbol.depth {
                chain.push(symbol);
            }
        }
        for symbol in chain {
            crumbs.push((symbol.name.clone(), Some(symbol_icon(symbol.kind)), false));
        }
        let read_only = doc.read_only && doc.media.is_none();
        let doc_path = doc.path.clone();
        let previewable = doc.media.is_none() && doc.language == crate::core::syntax::Language::Html;
        let http_file = doc.language == crate::core::syntax::Language::Http;
        let markdown = doc.media.is_none() && doc.language == crate::core::syntax::Language::Markdown;
        let caret_line = doc.caret_line_col().0;
        let mut preview = false;
        // An .http file: its environment (http-client.env.json) and a send button.
        let environments = if http_file { self.http_environment_names(&doc_path) } else { Vec::new() };
        let mut environment = self.http.environments.get(&doc_path).cloned();
        let tech_chips = self.tech_header_chips(&doc_path);
        let mut tech_clicked = None;
        let mut send = false;
        let mut decompile = false;
        Frame::NONE.fill(c.surface).inner_margin(Margin::symmetric(14, 0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_height(26.0);
                ui.spacing_mut().item_spacing.x = 2.0;
                // Chips of the .NET features (resx Grid / XML, code-behind, user secrets), first so
                // a long path does not push them out.
                tech_clicked = super::tech::header_chips(ui, th, &tech_chips);
                for (index, (text, glyph, file)) in crumbs.iter().enumerate() {
                    if index > 0 {
                        widgets::icon(ui, icons::CHEVRON_RIGHT, 14.0, c.outline);
                    }
                    if let Some(glyph) = glyph {
                        widgets::icon(ui, glyph, 14.0, c.on_surface_variant);
                    } else if *file {
                        let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                        super::fileicons::paint(ui.painter(), rect.center(), 12.5, &doc_path, false);
                    }
                    ui.label(egui::RichText::new(text.as_str()).font(widgets::small()).color(c.on_surface_variant)); // names: not translated
                }
                if read_only {
                    ui.add_space(8.0);
                    widgets::badge(ui, tr("read-only"), c.tertiary_container, c.on_tertiary_container);
                    // Metadata of a framework or package type: ILSpy's decompilation instead.
                    if doc_path.extension().is_some_and(|e| e == "cs") && widgets::chip(ui, th, Some(icons::LIBRARY_BOOKS), "Decompile with ILSpy", false).on_hover_text(tr("Decompile this type with ILSpy (Assembly Explorer)")).clicked() {
                        decompile = true;
                    }
                }
                if http_file {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.http_editor_bar(ui, th, &doc_path);
                        if widgets::chip(ui, th, Some(icons::SEND), "Send", false).on_hover_text(tr("Send the request under the caret (Ctrl+Enter)")).clicked() {
                            send = true;
                        }
                        let label = match &environment {
                            Some(name) => trf("Env: {0}", &[name]),
                            None => "No environment".to_string(),
                        };
                        let response = widgets::chip(ui, th, Some(icons::TUNE), &label, environment.is_some())
                            .on_hover_text(tr("The variables of http-client.env.json (and http-client.private.env.json) used by {{name}}"));
                        egui::Popup::menu(&response).show(|ui| {
                            ui.set_min_width(200.0);
                            if widgets::menu_check(ui, th, environment.is_none(), "No environment") {
                                environment = None;
                            }
                            for name in &environments {
                                if widgets::menu_check(ui, th, environment.as_ref() == Some(name), name) {
                                    environment = Some(name.clone());
                                }
                            }
                            if environments.is_empty() {
                                ui.add(egui::Label::new(egui::RichText::new(tr("Add an http-client.env.json next to the file:\n{ \"dev\": { \"host\": \"http://localhost:5000\" } }")).font(widgets::small()).color(c.outline)));
                            }
                        });
                    });
                }
                // A Markdown file: editor, preview or both, as in JetBrains IDEs.
                if markdown {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.markdown_header(ui, th, &doc_path);
                    });
                }
                // A web page: its live preview in the browser.
                if previewable {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::chip(ui, th, Some(icons::OPEN_IN_BROWSER), "Preview", false).on_hover_text(tr("Open the page in the browser; it reloads as you type")).clicked() {
                            preview = true;
                        }
                    });
                }
            });
        });
        if preview {
            self.open_preview(&doc_path);
        }
        if decompile {
            self.decompile_metadata_doc(&doc_path);
        }
        if let Some(action) = tech_clicked {
            self.tech_header_clicked(&doc_path, action);
        }
        if http_file {
            match environment {
                Some(name) => self.http.environments.insert(doc_path.clone(), name),
                None => self.http.environments.remove(&doc_path),
            };
            if send {
                self.send_http_request(&doc_path, caret_line);
            }
        }

        if self.docs[active].media.is_some() {
            self.media_view(ui, th, active);
            return targets;
        }
        if self.tech_editor_view(ui, th, active) {
            return targets;
        }
        if self.proto_explorer_view(ui, th, active) {
            return targets;
        }
        let lsp_ready = self.doc_server_usable(active);
        let actions = if markdown { self.markdown_area(ui, th, active, lsp_ready) } else { editor::show(ui, th, &mut self.docs[active], lsp_ready) };
        if !actions.is_empty() {
            // The actions apply to this group's document, focused or not.
            let before = self.active;
            self.active = active;
            self.handle_editor_actions(actions);
            if self.active == active && before < self.docs.len() && !focused {
                self.active = before;
            }
        }
        targets
    }

    // ------------------------------------------------------------------ welcome

    fn welcome(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        if self.solution.is_some() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.28);
                widgets::icon(ui, icons::CODE, 56.0, c.outline_variant);
                ui.add_space(8.0);
                widgets::text(ui, "Open a file from the explorer", widgets::title_large(), c.on_surface_variant);
                ui.add_space(12.0);
                let hints = [
                    (self.keymap.label(Command::SearchEverywhere), "Search files and symbols"),
                    (self.keymap.label(Command::FindInFiles), "Find in files"),
                    (self.keymap.label(Command::Build), "Build the solution"),
                    (self.keymap.label(Command::Debug), "Debug the startup project"),
                    (self.keymap.label(Command::Run), "Run without debugging"),
                ];
                for (keys_text, action) in hints.iter().map(|(k, a)| (k.as_str(), *a)) {
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - 300.0).max(0.0) / 2.0);
                        let (rect, _) = ui.allocate_exact_size(vec2(300.0, 26.0), Sense::hover());
                        ui.painter().text(pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER, crate::core::i18n::tr(action), widgets::body(), c.on_surface_variant);
                        widgets::paint_badge(ui, pos2(rect.right(), rect.center().y), keys_text, c.surface_container_high, c.on_surface);
                    });
                }
            });
            return;
        }

        let recents = self.db.recent_solutions(8);
        let mut open: Option<PathBuf> = None;
        let mut forget: Option<String> = None;
        let mut pin: Option<(String, bool)> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width().min(860.0);
            let margin = ((ui.available_width() - width) / 2.0).max(24.0);
            ui.add_space((ui.available_height() * 0.10).clamp(24.0, 90.0));
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(width - 48.0);
                    ui.horizontal(|ui| {
                        if let Some(texture) = super::theme::logo_texture(ui.ctx()) {
                            ui.add(egui::Image::new((texture.id(), vec2(56.0, 56.0))));
                            ui.add_space(8.0);
                        }
                        widgets::text(ui, "NextIDE", widgets::headline(), c.on_surface);
                    });
                    ui.add_space(4.0);
                    widgets::text(ui, "A fast, standalone IDE for C#, ASP.NET Core, Blazor and .NET MAUI — .NET 8 to .NET 11.", widgets::body(), c.on_surface_variant);
                    ui.add_space(18.0);
                    ui.horizontal(|ui| {
                        if widgets::button(ui, th, Btn::Filled, Some(icons::ADD), "New project").clicked() {
                            self.dialog = Some(Dialog::new_project(self));
                        }
                        if widgets::button(ui, th, Btn::Tonal, Some(icons::FOLDER_OPEN), "Open folder").clicked() {
                            self.pick_folder();
                        }
                        if widgets::button(ui, th, Btn::Outlined, Some(icons::ACCOUNT_TREE), "Open solution").clicked() {
                            self.pick_solution();
                        }
                        if widgets::button(ui, th, Btn::Text, Some(icons::DEPLOYED_CODE), "Manage .NET SDKs").clicked() {
                            self.open_settings(SettingsTab::Sdk);
                        }
                    });
                    ui.add_space(26.0);

                    widgets::text(ui, "RECENT", widgets::label_small(), c.primary);
                    ui.add_space(4.0);
                    if recents.is_empty() {
                        widgets::card(ui, c.surface_container_low, |ui| {
                            ui.set_width(ui.available_width());
                            widgets::text(ui, "Solutions you open will appear here.", widgets::body(), c.on_surface_variant);
                        });
                    }
                    for recent in &recents {
                        let exists = std::path::Path::new(&recent.path).exists();
                        let (rect, response) = widgets::row(ui, th, ("recent", &recent.path), 54.0, false);
                        ui.painter().rect_filled(egui::Rect::from_center_size(pos2(rect.left() + 34.0, rect.center().y), vec2(36.0, 36.0)), CornerRadius::same(10), c.secondary_container);
                        ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), Align2::CENTER_CENTER, icons::ACCOUNT_TREE, widgets::icon_font(20.0), c.on_secondary_container);
                        ui.painter().text(pos2(rect.left() + 64.0, rect.top() + 18.0), Align2::LEFT_CENTER, &recent.name, widgets::title(), if exists { c.on_surface } else { c.outline });
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 64.0, rect.top() + 37.0), rect.width() - 120.0, &recent.path, widgets::small(), c.on_surface_variant);
                        let remove = egui::Rect::from_center_size(pos2(rect.right() - 26.0, rect.center().y), vec2(26.0, 26.0));
                        let remove_response = ui.interact(remove, ui.scope_id().with(("forget", &recent.path)), Sense::click());
                        if response.hovered() || remove_response.hovered() {
                            widgets::paint_icon(ui, remove, icons::CLOSE, 16.0, if remove_response.hovered() { c.error } else { c.outline });
                        }
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, th, icons::FOLDER_OPEN, "Open", "", exists) {
                                open = Some(PathBuf::from(&recent.path));
                            }
                            if widgets::menu_item(ui, th, icons::PUSH_PIN, if recent.pinned { "Unpin" } else { "Pin to the top" }, "", true) {
                                pin = Some((recent.path.clone(), !recent.pinned));
                            }
                            if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy path", "", true) {
                                ui.ctx().copy_text(recent.path.clone());
                            }
                            if widgets::menu_item(ui, th, icons::DELETE, "Remove from the list", "", true) {
                                forget = Some(recent.path.clone());
                            }
                        });
                        if recent.pinned {
                            widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.right() - 54.0, rect.center().y), vec2(20.0, 20.0)), icons::PUSH_PIN, 15.0, c.primary);
                        }
                        if remove_response.on_hover_text(tr("Remove from the list")).clicked() {
                            forget = Some(recent.path.clone());
                        } else if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            if exists {
                                open = Some(PathBuf::from(&recent.path));
                            } else {
                                forget = Some(recent.path.clone());
                            }
                        }
                    }

                    ui.add_space(22.0);
                    widgets::text(ui, "WORKSPACE", widgets::label_small(), c.primary);
                    ui.add_space(4.0);
                    widgets::card(ui, c.surface_container_low, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            widgets::icon(ui, icons::STORAGE, 20.0, c.secondary);
                            ui.vertical(|ui| {
                                widgets::text(ui, "Everything stays next to the executable", widgets::label(), c.on_surface);
                                ui.add(egui::Label::new(egui::RichText::new(trf("SDKs, NuGet packages, the language server and caches are downloaded on demand into\n{0}\nSettings, history and the code index live in {1}", &[&self.paths.root.display().to_string(), &self.paths.database.display().to_string()])).font(widgets::small()).color(c.on_surface_variant)).wrap());
                            });
                        });
                    });
                    ui.add_space(24.0);
                });
            });
        });
        if let Some(path) = forget {
            self.db.remove_recent(&path);
            self.refresh_jump_list();
        }
        if let Some((path, pinned)) = pin {
            self.db.set_recent_pinned(&path, pinned);
            self.refresh_jump_list();
        }
        if let Some(path) = open {
            self.request_open_solution(&path);
        }
    }

    // ------------------------------------------------------- search everywhere

    fn quick_open(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(mut quick) = self.quick.take() else { return };
        let c = th.c;
        let root = self.solution.as_ref().map(|s| s.root.clone());

        // ------------------------------------------------------------ results
        let query = quick.query.trim().to_string();
        if quick.searched.as_deref() != Some(query.as_str()) || quick.searched_case != quick.match_case {
            quick.searched_case = quick.match_case;
            quick.text_searched = None;
            quick.types.clear();
            quick.members.clear();
            quick.files.clear();
            quick.near = None;
            if let (Some(root), false) = (&root, query.is_empty()) {
                // Typo tolerance: when nothing matches, retry without the last letters typed.
                let mut used = query.clone();
                loop {
                    let symbols = self.index.search_symbols(root, &used, QUICK_LIMIT * 2);
                    let (types, members): (Vec<_>, Vec<_>) = symbols.into_iter().partition(|s| s.kind.is_type());
                    quick.types = types.into_iter().take(QUICK_LIMIT).collect();
                    quick.members = members.into_iter().take(QUICK_LIMIT).collect();
                    quick.files = self.index.search_files(root, &used, QUICK_LIMIT);
                    if used != query {
                        // Near matches only when they are close (word starts or substring), not any scattered letters.
                        let close = |name: &str| crate::core::index::match_score(&used, name).map(|s| s >= 4_000).unwrap_or(false);
                        quick.types.retain(|s| close(&s.name));
                        quick.members.retain(|s| close(&s.name));
                        quick.files.retain(|f| close(f.name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(&f.name)));
                    }
                    let found = !quick.types.is_empty() || !quick.members.is_empty() || !quick.files.is_empty();
                    if found || used.chars().count() <= 3 {
                        break;
                    }
                    used.pop();
                    quick.near = Some(used.clone());
                }
                if quick.types.is_empty() && quick.members.is_empty() && quick.files.is_empty() {
                    quick.near = None;
                }
                if quick.match_case {
                    let wanted = quick.near.clone().unwrap_or_else(|| query.clone());
                    quick.types.retain(|s| case_match(&wanted, &s.name));
                    quick.members.retain(|s| case_match(&wanted, &s.name));
                    quick.files.retain(|f| case_match(&wanted, &f.name));
                }
            }
            // All: one list, the best matches first, and among them the ones closest to the file
            // being edited (same file, folder, project).
            let used = quick.near.clone().unwrap_or_else(|| query.clone());
            let here = self.docs.get(self.active).map(|d| d.path.clone());
            let project = here.as_ref().and_then(|h| self.solution.as_ref()?.project_for_file(h)).map(|p| p.dir().to_path_buf());
            let closeness = |path: &std::path::Path| -> i32 {
                match &here {
                    Some(h) if h == path => 3_000,
                    Some(h) if h.parent() == path.parent() => 1_800,
                    _ if project.as_ref().is_some_and(|p| path.starts_with(p)) => 900,
                    Some(h) => {
                        // Folders in common with the current file.
                        let common = h.components().zip(path.components()).take_while(|(a, b)| a == b).count() as i32;
                        (common * 60).min(600)
                    }
                    None => 0,
                }
            };
            let score = |name: &str| crate::core::index::match_score(&used, name).unwrap_or(0);
            let mut ranked: Vec<(i32, u8, usize)> = Vec::new();
            ranked.extend(quick.types.iter().enumerate().map(|(i, s)| (score(&s.name) + closeness(&s.path) + 400, 0u8, i)));
            ranked.extend(quick.members.iter().enumerate().map(|(i, s)| (score(&s.name) + closeness(&s.path), 1u8, i)));
            ranked.extend(quick.files.iter().enumerate().map(|(i, f)| (score(f.name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(&f.name)) + closeness(&f.path) + 200, 2u8, i)));
            ranked.sort_by(|a, b| b.0.cmp(&a.0));
            quick.ranked = ranked.into_iter().map(|(_, kind, index)| (kind, index)).collect();
            quick.actions = self.quick_actions(&query);
            quick.selected = 0;
            quick.searched = Some(query.clone());
        }
        // Full-text search runs in the background (it reads files).
        if quick.tab == QuickTab::Text && query.chars().count() >= 2 && quick.text_searched.as_deref() != Some(query.as_str()) {
            if let Some(root) = root.clone() {
                quick.text_generation += 1;
                quick.text_busy = true;
                quick.text_searched = Some(query.clone());
                let (generation, index, text, match_case) = (quick.text_generation, self.index.clone(), query.clone(), quick.match_case);
                self.spawn(move |tx, _| {
                    let _ = tx.send(Msg::QuickText(generation, index.search_text(&root, &text, crate::core::index::TextSearchOptions { match_case, ..Default::default() }, 300)));
                });
            }
        }
        if let Some((generation, hits)) = self.quick_text.take() {
            if generation == quick.text_generation {
                quick.text = hits;
                quick.text_busy = false;
            }
        }

        // --------------------------------------------------------------- rows
        let counts = |tab: QuickTab, quick: &QuickOpen| match tab {
            QuickTab::All => quick.types.len() + quick.members.len() + quick.files.len() + quick.actions.len(),
            QuickTab::Types => quick.types.len(),
            QuickTab::Members => quick.members.len(),
            QuickTab::Files => quick.files.len(),
            QuickTab::Text => quick.text.len(),
            QuickTab::Actions => quick.actions.len(),
        };
        let mut rows: Vec<QuickRow> = Vec::new();
        match quick.tab {
            QuickTab::All => {
                rows.extend(quick.ranked.iter().map(|(kind, index)| match kind {
                    0 => QuickRow::Type(*index),
                    1 => QuickRow::Member(*index),
                    _ => QuickRow::File(*index),
                }));
                if !quick.actions.is_empty() {
                    rows.push(QuickRow::Header(QuickTab::Actions, quick.actions.len()));
                    rows.extend((0..quick.actions.len().min(3)).map(QuickRow::Action));
                    if quick.actions.len() > 3 {
                        rows.push(QuickRow::More(QuickTab::Actions, quick.actions.len()));
                    }
                }
                if self.solution.is_some() && query.chars().count() >= 2 {
                    rows.push(QuickRow::More(QuickTab::Text, 0));
                }
            }
            QuickTab::Types => rows.extend((0..quick.types.len()).map(QuickRow::Type)),
            QuickTab::Members => rows.extend((0..quick.members.len()).map(QuickRow::Member)),
            QuickTab::Files => rows.extend((0..quick.files.len()).map(QuickRow::File)),
            QuickTab::Text => rows.extend((0..quick.text.len()).map(QuickRow::Text)),
            QuickTab::Actions => rows.extend((0..quick.actions.len()).map(QuickRow::Action)),
        }
        let selectable: Vec<usize> = (0..rows.len()).filter(|i| !matches!(rows[*i], QuickRow::Header(..))).collect();

        // ----------------------------------------------------------- keyboard
        let mut keep = true;
        let mut activate: Option<usize> = None;
        let mut moved = false;
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            keep = false;
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::ALT, Key::C)) {
            quick.match_case = !quick.match_case;
        }
        let switch = if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab)) {
            -1
        } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
            1
        } else {
            0
        };
        if switch != 0 {
            let position = QuickTab::ALL.iter().position(|t| *t == quick.tab).unwrap_or(0) as i32;
            quick.tab = QuickTab::ALL[(position + switch).rem_euclid(QuickTab::ALL.len() as i32) as usize];
            quick.selected = 0;
            quick.focus = true;
        }
        if !selectable.is_empty() {
            let count = selectable.len();
            quick.selected = quick.selected.min(count - 1);
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                quick.selected = (quick.selected + 1) % count;
                moved = true;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                quick.selected = (quick.selected + count - 1) % count;
                moved = true;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::PageDown)) {
                quick.selected = (quick.selected + 10).min(count - 1);
                moved = true;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::PageUp)) {
                quick.selected = quick.selected.saturating_sub(10);
                moved = true;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                activate = Some(selectable[quick.selected]);
            }
        }

        // ---------------------------------------------------------------- UI
        let screen = ui.ctx().content_rect();
        let scrim = egui::Area::new(Id::unique("quick-scrim")).order(egui::Order::Middle).fixed_pos(screen.min).show(ui.ctx(), |ui| {
            let (rect, response) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(rect, 0.0, Theme::alpha(egui::Color32::BLACK, 0.32));
            response.clicked()
        });
        if scrim.inner {
            keep = false;
        }

        let width = 760.0_f32.min(screen.width() - 40.0);
        let mut switch_to: Option<QuickTab> = None;
        egui::Area::new(Id::unique("quick-open")).order(egui::Order::Foreground).fixed_pos(pos2(screen.center().x - width / 2.0, screen.top() + 70.0)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).corner_radius(CornerRadius::same(widgets::RADIUS_XL)).inner_margin(Margin::same(10)).show(ui, |ui| {
                ui.set_width(width - 20.0);
                let response = widgets::text_field(ui, th, &mut quick.query, "Search types, members, files, text and actions", Some(icons::SEARCH), 0.0, true);
                if quick.focus || (!response.has_focus() && keep) {
                    response.request_focus();
                    quick.focus = false;
                }

                // Category tabs (Tab / Shift+Tab to switch).
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for tab in QuickTab::ALL {
                        let count = counts(tab, &quick);
                        let badge = (count > 0 && tab != QuickTab::All).then_some((count, c.primary));
                        if widgets::tab(ui, th, Some(tab.icon()), tab.title(), badge, quick.tab == tab).clicked() {
                            switch_to = Some(tab);
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Match case (Alt+C).
                        let (container, content) = if quick.match_case { (c.primary_container, c.on_primary_container) } else { (c.surface_container_highest, c.on_surface_variant) };
                        let toggle = widgets::icon_button_tonal(ui, th, icons::MATCH_CASE, "Match case (Alt+C)", container, content);
                        if toggle.clicked() {
                            quick.match_case = !quick.match_case;
                            quick.focus = true;
                        }
                    });
                });
                widgets::divider(ui, th);
                ui.add_space(4.0);

                if let Some(near) = &quick.near {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        widgets::icon(ui, icons::TIPS_AND_UPDATES, 14.0, c.tertiary);
                        widgets::text(ui, trf("No exact match — showing results for “{0}”", &[near]), widgets::small(), c.on_surface_variant);
                    });
                }
                let message = if self.solution.is_none() && quick.tab != QuickTab::Actions {
                    Some("Open a solution to search it. Actions are always available.".to_string())
                } else if query.is_empty() {
                    Some("Type to search. “usrsvc” or “US” find UserService · “Greeter.” lists its members · “Services/card” filters by folder.".to_string())
                } else if quick.tab == QuickTab::Text && quick.text_busy && quick.text.is_empty() {
                    Some("Searching…".to_string())
                } else if quick.tab == QuickTab::Text && query.chars().count() < 2 {
                    Some("Type at least two characters.".to_string())
                } else if rows.is_empty() {
                    Some("Nothing found.".to_string())
                } else {
                    None
                };
                if let Some(message) = message {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.add(egui::Label::new(egui::RichText::new(tr(&message)).font(widgets::small()).color(c.outline)).wrap());
                    });
                }

                ui.spacing_mut().item_spacing.y = 0.0;
                let selected_row = selectable.get(quick.selected).copied();
                let list_height = (screen.height() - 230.0).clamp(160.0, 620.0);
                let content_height: f32 = rows.iter().map(|r| match r { QuickRow::Header(..) => 26.0, QuickRow::Text(_) => 40.0, _ => 34.0 }).sum();
                egui::ScrollArea::vertical().id_salt(("quick-list", quick.tab as u8)).min_scrolled_height(content_height.min(list_height)).max_height(list_height).auto_shrink([false, true]).show(ui, |ui| {
                    for (index, row) in rows.iter().enumerate() {
                        if let QuickRow::Header(tab, count) = row {
                            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                            ui.painter().text(pos2(rect.left() + 10.0, rect.center().y + 2.0), Align2::LEFT_CENTER, tr(tab.title()).to_uppercase(), widgets::label_small(), c.primary);
                            ui.painter().text(pos2(rect.right() - 10.0, rect.center().y + 2.0), Align2::RIGHT_CENTER, count.to_string(), widgets::label_small(), c.outline);
                            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                switch_to = Some(*tab);
                            }
                            continue;
                        }
                        let selected = Some(index) == selected_row;
                        let height = if matches!(row, QuickRow::Text(_)) { 40.0 } else { 34.0 };
                        let (rect, response) = widgets::row(ui, th, ("quick", index), height, selected);
                        let fg = if selected { c.on_secondary_container } else { c.on_surface };
                        let muted = Theme::alpha(fg, 0.65);
                        let icon_rect = egui::Rect::from_min_size(pos2(rect.left() + 12.0, rect.center().y - 10.0), egui::Vec2::splat(20.0));
                        match row {
                            QuickRow::Type(i) | QuickRow::Member(i) => {
                                let symbol = if matches!(row, QuickRow::Type(_)) { &quick.types[*i] } else { &quick.members[*i] };
                                widgets::paint_icon(ui, icon_rect, symbol_icon(symbol.kind), 18.0, if selected { fg } else { c.primary });
                                let name_width = widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.center().y), rect.width() * 0.45, &symbol.name, widgets::label(), fg);
                                let kind_width = widgets::paint_badge(ui, pos2(rect.right() - 12.0, rect.center().y), tr(symbol.kind.label()), c.surface_container_highest, c.on_surface_variant);
                                let file = symbol.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                                let location = if symbol.container.is_empty() { format!("{file}:{}", symbol.line) } else { format!("{} · {file}:{}", symbol.container, symbol.line) };
                                widgets::paint_text_clipped(ui, pos2(rect.left() + 52.0 + name_width, rect.center().y), rect.width() - name_width - kind_width - 76.0, &location, widgets::small(), muted);
                            }
                            QuickRow::File(i) => {
                                let file = &quick.files[*i];
                                super::fileicons::paint(ui.painter(), icon_rect.center(), 16.0, &file.path, selected);
                                let name_width = widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.center().y), rect.width() * 0.5, &file.name, widgets::label(), fg);
                                let directory = root.as_ref().and_then(|r| file.path.parent()?.strip_prefix(r).ok()).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
                                widgets::paint_text_clipped(ui, pos2(rect.left() + 52.0 + name_width, rect.center().y), rect.width() - name_width - 70.0, &directory, widgets::small(), muted);
                            }
                            QuickRow::Action(i) => {
                                let action = &quick.actions[*i];
                                widgets::paint_icon(ui, icon_rect, Self::action_icon(action), 18.0, if selected { fg } else { c.tertiary });
                                widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.center().y), rect.width() - 200.0, &self.action_title(action), widgets::label(), fg);
                                let shortcut = self.action_shortcut(action);
                                if !shortcut.is_empty() {
                                    widgets::paint_badge(ui, pos2(rect.right() - 12.0, rect.center().y), &shortcut, c.surface_container_highest, c.on_surface);
                                }
                            }
                            QuickRow::Text(i) => {
                                let hit = &quick.text[*i];
                                widgets::paint_icon(ui, icon_rect, icons::NOTES, 18.0, if selected { fg } else { c.on_surface_variant });
                                let location = format!("{}:{}", root.as_ref().and_then(|r| hit.path.strip_prefix(r).ok()).unwrap_or(&hit.path).display(), hit.line);
                                widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.top() + 12.0), rect.width() - 56.0, &location, widgets::small(), muted);
                                let line = hit.text.trim();
                                widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.top() + 28.0), rect.width() - 56.0, line, widgets::mono(12.0), fg);
                            }
                            QuickRow::More(tab, count) => {
                                widgets::paint_icon(ui, icon_rect, if *tab == QuickTab::Text { icons::MANAGE_SEARCH } else { icons::EXPAND_MORE }, 18.0, c.primary);
                                let text = if *tab == QuickTab::Text { trf("Search “{0}” in the content of every file", &[&query]) } else { trf("Show all {0} {1}", &[&count.to_string(), &tr(tab.title()).to_lowercase()]) };
                                widgets::paint_text_clipped(ui, pos2(rect.left() + 42.0, rect.center().y), rect.width() - 56.0, &text, widgets::label(), c.primary);
                            }
                            QuickRow::Header(..) => {}
                        }
                        if selected && moved {
                            ui.scroll_to_rect(rect, None);
                        }
                        if response.clicked() {
                            activate = Some(index);
                        }
                    }
                });
            });
        });

        if let Some(tab) = switch_to {
            quick.tab = tab;
            quick.selected = 0;
            quick.focus = true;
        }

        // ----------------------------------------------------------- activate
        let mut command: Option<super::keymap::Action> = None;
        if let Some(index) = activate {
            match rows[index] {
                QuickRow::Type(i) | QuickRow::Member(i) => {
                    let symbol = if matches!(rows[index], QuickRow::Type(_)) { quick.types[i].clone() } else { quick.members[i].clone() };
                    self.open_at(&symbol.path, symbol.line, symbol.column.saturating_sub(1), symbol.name.chars().count());
                    self.explorer.reveal(&symbol.path);
                    keep = false;
                }
                QuickRow::File(i) => {
                    let path = quick.files[i].path.clone();
                    self.open_file(&path);
                    self.explorer.reveal(&path);
                    keep = false;
                }
                QuickRow::Text(i) => {
                    let hit = quick.text[i].clone();
                    self.open_at(&hit.path, hit.line, hit.column, hit.length);
                    self.explorer.reveal(&hit.path);
                    keep = false;
                }
                QuickRow::Action(i) => {
                    command = Some(quick.actions[i].clone());
                    keep = false;
                }
                QuickRow::More(tab, _) => {
                    quick.tab = tab;
                    quick.selected = 0;
                    quick.focus = true;
                }
                QuickRow::Header(..) => {}
            }
        }
        if keep {
            self.quick = Some(quick);
        } else if let Some(doc) = self.active_doc() {
            doc.request_focus = true;
        }
        if let Some(command) = command {
            self.run_action(command);
        }
    }

    // ----------------------------------------------------------------- snackbar

    /// The notification of a new version in the top right corner: update now (download,
    /// then restart), or later. Checked at start and every hour.
    fn update_notice(&mut self, ui: &mut Ui, th: &Theme) {
        let now = ui.input(|i| i.time);
        if self.update_checked_at.is_none_or(|at| now - at > 3600.0) && matches!(self.update, super::app::UpdateState::Idle | super::app::UpdateState::Available(_)) {
            self.check_for_updates(false);
        }
        ui.ctx().request_repaint_after_secs(60.0);
        let c = th.c;
        let (release, ready, progress) = match &self.update {
            super::app::UpdateState::Available(release) => (release.clone(), false, None),
            super::app::UpdateState::Downloading(release, fraction) => (release.clone(), false, Some(*fraction)),
            super::app::UpdateState::Ready(release) => (release.clone(), true, None),
            _ => return,
        };
        if self.update_notice_closed.as_deref() == Some(release.version.as_str()) {
            return;
        }
        let screen = ui.ctx().content_rect();
        let width = 340.0;
        let mut action: Option<&str> = None;
        egui::Area::new(Id::unique("update-notice")).order(egui::Order::Foreground).fixed_pos(pos2(screen.right() - width - 14.0, screen.top() + 60.0)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).inner_margin(Margin::same(14)).show(ui, |ui| {
                ui.set_width(width - 28.0);
                ui.horizontal(|ui| {
                    let (circle, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                    ui.painter().circle_filled(circle.center(), 20.0, Theme::alpha(c.success, 0.2));
                    ui.painter().text(circle.center(), Align2::CENTER_CENTER, if ready { icons::RESTART_ALT } else { icons::DOWNLOAD }, widgets::icon_font(22.0), c.success);
                    ui.vertical(|ui| {
                        let title = if ready { "Update ready" } else if progress.is_some() { "Downloading the update…" } else { "Update available" };
                        widgets::text(ui, title, egui::FontId::new(15.0, super::theme::medium()), c.on_surface);
                        let detail = if ready { trf("NextIDE {0} is installed. Restart to use it.", &[&release.version]) } else { trf("NextIDE {0} (you have {1}).", &[&release.version, crate::core::update::CURRENT_VERSION]) };
                        widgets::text(ui, detail, widgets::small(), c.on_surface_variant);
                    });
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        if progress.is_none() && widgets::icon_button(ui, th, icons::CLOSE, "Later").clicked() {
                            action = Some("later");
                        }
                    });
                });
                // What is new: the first lines of the release notes.
                let notes: Vec<&str> = release.notes.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).take(3).collect();
                if !notes.is_empty() && !ready {
                    ui.add_space(6.0);
                    for note in notes {
                        ui.add(egui::Label::new(egui::RichText::new(note.trim_start_matches(['-', '*', ' '])).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    }
                }
                ui.add_space(10.0);
                match progress {
                    Some(fraction) => widgets::progress(ui, th, (fraction > 0.0).then_some(fraction), ui.available_width()),
                    None => {
                        ui.horizontal(|ui| {
                            let label = if ready { "Restart now" } else { "Update now" };
                            let glyph = if ready { icons::RESTART_ALT } else { icons::DOWNLOAD };
                            let icon = egui::RichText::new(glyph).font(widgets::icon_font(17.0)).color(egui::Color32::WHITE);
                            let button = egui::Button::new((icon, egui::RichText::new(tr(label)).font(widgets::label()).color(egui::Color32::WHITE))).fill(c.success).corner_radius(CornerRadius::same(18)).min_size(vec2(140.0, 34.0));
                            if ui.add(button).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                action = Some(if ready { "restart" } else { "update" });
                            }
                            if widgets::button(ui, th, Btn::Text, None, "Later").clicked() {
                                action = Some("later");
                            }
                        });
                    }
                }
            });
        });
        match action {
            Some("update") => self.install_update(release),
            Some("restart") => self.restart_into_update(),
            Some("later") => self.update_notice_closed = Some(release.version.clone()),
            _ => {}
        }
    }

    fn snackbar_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(snackbar) = &self.snackbar else { return };
        let c = th.c;
        let screen = ui.ctx().content_rect();
        let mut dismiss = false;
        egui::Area::new(Id::unique("snackbar")).order(egui::Order::Tooltip).pivot(Align2::CENTER_BOTTOM).fixed_pos(pos2(screen.center().x, screen.bottom() - 44.0)).show(ui.ctx(), |ui| {
            Frame::NONE.fill(c.inverse_surface).corner_radius(CornerRadius::same(widgets::RADIUS_S)).inner_margin(Margin::symmetric(16, 10)).shadow(egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: egui::Color32::from_black_alpha(90) }).show(ui, |ui| {
                ui.set_max_width(640.0);
                ui.horizontal(|ui| {
                    match snackbar.severity {
                        Some(Severity::Error) => {
                            widgets::icon(ui, icons::ERROR, 18.0, th.c.error_container);
                        }
                        Some(Severity::Info) => {
                            widgets::icon(ui, icons::CHECK_CIRCLE, 18.0, c.inverse_primary);
                        }
                        _ => {}
                    }
                    ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr(&snackbar.text)).font(widgets::body()).color(c.inverse_on_surface)).wrap());
                    if ui.add(egui::Button::new(egui::RichText::new(tr("Dismiss")).font(widgets::label()).color(c.inverse_primary)).frame(false)).clicked() {
                        dismiss = true;
                    }
                });
            });
        });
        ui.ctx().request_repaint_after_secs(0.5);
        if dismiss {
            self.snackbar = None;
        }
    }

    // --------------------------------------------------------------- automation

    /// Scripted start-up actions and the `--screenshot` capture (used for smoke tests).
    fn automation(&mut self, ui: &mut Ui) {
        let now = ui.input(|i| i.time);
        let started = *self.started_at.get_or_insert(now);

        if let Some(side) = self.startup.side.take() {
            match side.as_str() {
                "search" => self.layout.show(Tool::Search),
                "nuget" => self.layout.show(Tool::NuGet),
                "git" => self.layout.show(Tool::Git),
                "assemblies" => self.layout.show(Tool::Assemblies),
                "none" => self.layout.set_open(Anchor::Left, false),
                _ => self.layout.show(Tool::Explorer),
            }
        }
        if let Some(bottom) = self.startup.bottom.take() {
            self.layout.show(match bottom.as_str() {
                "build" => Tool::Build,
                "run" => Tool::Run,
                "usages" => Tool::Usages,
                "tools" => Tool::Tools,
                "tests" => Tool::Tests,
                "coverage" => Tool::Coverage,
                "profiler" => Tool::Profiler,
                "cve" | "security" => Tool::Security,
                "database" | "db" => Tool::Database,
                "docker" => Tool::Docker,
                "http" | "rest" => Tool::Http,
                "endpoints" => Tool::Endpoints,
                "remote" => Tool::Remote,
                "terminal" => Tool::Terminal,
                "todo" => Tool::Todo,
                "hierarchy" => Tool::Hierarchy,
                "debug" => Tool::Debug,
                _ => Tool::Problems,
            });
        }
        // "Problems:right,Tests:float": tool windows moved or detached (layout smoke tests).
        if let Some(spec) = self.startup.layout.take() {
            for item in spec.split(',') {
                let Some((name, place)) = item.split_once(':') else { continue };
                let Some(tool) = Tool::ALL.into_iter().find(|t| t.title().eq_ignore_ascii_case(name.trim()) || format!("{t:?}").eq_ignore_ascii_case(name.trim())) else { continue };
                match place.trim() {
                    "left" => self.layout.move_to(tool, Anchor::Left, None),
                    "right" => self.layout.move_to(tool, Anchor::Right, None),
                    "bottom" => self.layout.move_to(tool, Anchor::Bottom, None),
                    "bottom-right" => self.layout.move_to(tool, Anchor::BottomRight, None),
                    "float" => self.layout.float(tool),
                    _ => {}
                }
            }
        }
        if let Some(dialog) = self.startup.dialog.take() {
            self.dialog = match dialog.as_str() {
                "new" => Some(Dialog::new_project(self)),
                "settings" => Some(Dialog::Settings(self.settings_tab)),
                other if other.starts_with("settings-") => {
                    let id = &other["settings-".len()..];
                    // settings-sdk-rust, settings-sdk-cpp, … open one language of the SDK page.
                    if let Some(lang) = id.strip_prefix("sdk-") {
                        self.sdk.lang = match lang {
                            "cpp" | "c" => super::app::SdkLang::Toolchain(Toolchain::Cpp),
                            "rust" => super::app::SdkLang::Toolchain(Toolchain::Rust),
                            "go" => super::app::SdkLang::Toolchain(Toolchain::Go),
                            "node" | "js" | "javascript" => super::app::SdkLang::Toolchain(Toolchain::Node),
                            "python" | "py" => super::app::SdkLang::Toolchain(Toolchain::Python),
                            _ => super::app::SdkLang::Dotnet,
                        };
                    }
                    Some(Dialog::Settings(SettingsTab::from_id(id.split('-').next().unwrap_or(id))))
                }
                "resources" => Some(Dialog::resources(&self.missing)),
                // protobuf, protobuf:<query>, protobuf@<type>: the Protobuf Explorer (its search
                // filled, or a message or enum selected).
                other if other.starts_with("protobuf") => {
                    let select = self.startup.files.first().filter(|p| p.extension().is_some_and(|e| e == "proto")).cloned();
                    self.open_proto_explorer(select.as_deref());
                    self.protos.query = other.strip_prefix("protobuf:").unwrap_or("").to_string();
                    self.protos.select_type = other.strip_prefix("protobuf@").map(str::to_string);
                    None
                }
                "open-where" => self.startup.files.first().cloned().or_else(|| self.solution.as_ref().map(|s| s.path.clone())).map(|path| Dialog::OpenWhere { path, remember: false }),
                _ => None,
            };
        }
        if let Some(query) = self.startup.quick.take() {
            self.quick = Some(QuickOpen { query, focus: true, ..Default::default() });
        }
        if let Some(query) = self.startup.search.take() {
            self.show_tool(Tool::Search);
            self.search.query = query;
            self.search_in_files();
        }
        if !self.startup.breakpoints.is_empty() {
            if let Some(path) = self.docs.get(self.active).map(|d| d.path.clone()) {
                for line in std::mem::take(&mut self.startup.breakpoints) {
                    self.toggle_breakpoint(&path, line);
                }
            }
        }
        if self.startup.debug && now - started > 0.3 {
            self.startup.debug = false;
            self.debug_or_continue();
        }
        if self.startup.hover && now - started > (self.startup.wait - 1.5).max(0.5) {
            self.startup.hover = false;
            if let Some(at) = self.docs.get(self.active).map(|d| d.sel.head) {
                self.hover_at(self.active, at, true);
            }
        }
        if self.startup.tests && self.tests.scanning == 0 && !self.tests.cases.is_empty() && now - started > 0.3 {
            self.startup.tests = false;
            self.run_tests(vec![]);
        }
        if self.startup.chat.is_some() && now - started > 0.4 {
            let text = self.startup.chat.take().unwrap_or_default();
            self.show_chat();
            match text.strip_prefix("draft:") {
                Some(draft) => {
                    self.chat.input = draft.to_string();
                    self.chat_cursor_to_end();
                }
                None if !text.is_empty() => self.chat_send(text, false),
                None => {}
            }
        }
        if let Some(path) = self.startup.run_log.take() {
            for line in std::fs::read_to_string(&path).unwrap_or_default().lines() {
                let line = line.replace("\\e", "\u{1b}");
                match line.strip_prefix('!') {
                    Some(error) => self.run_log.push((error.to_string(), OutputKind::Error)),
                    None => self.run_log.push((line, OutputKind::Standard)),
                }
            }
            self.show_tool(Tool::Run);
        }
        if let Some(command) = self.startup.terminal_run.take() {
            self.run_in_terminal(&command, None, true);
        }
        if self.startup.review && now - started > 0.5 {
            self.startup.review = false;
            self.review_security(None);
        }
        if self.startup.build && now - started > 0.3 {
            self.startup.build = false;
            self.build(BuildAction::Build);
        }
        let Some(path) = self.startup.screenshot.clone() else { return };
        ui.ctx().request_repaint_after_secs(0.1);
        if self.screenshot_done.load(std::sync::atomic::Ordering::Relaxed) {
            self.quit();
            return;
        }
        if now - started >= self.startup.wait.max(0.6) && !self.screenshot_requested {
            self.screenshot_requested = true;
            let done = self.screenshot_done.clone();
            let ctx = ui.ctx().clone();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                let size = image.resolution();
                let pixels: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_array()).collect();
                if let Some(buffer) = image::RgbaImage::from_raw(size[0] as u32, size[1] as u32, pixels) {
                    if let Err(error) = buffer.save(&path) {
                        eprintln!("screenshot failed: {error}");
                    }
                }
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                ctx.request_repaint();
            })));
        }
    }
}

/// Minimize, maximize / restore and close, drawn like the system's caption buttons.
fn window_buttons(ui: &mut Ui, th: &Theme, maximized: bool) {
    let c = th.c;
    let height = ui.max_rect().height();
    for (index, tip) in [(0, "Close"), (1, if maximized { "Restore" } else { "Maximize" }), (2, "Minimize")] {
        let (rect, response) = ui.allocate_exact_size(vec2(46.0, height), Sense::click());
        let response = response.on_hover_text(tr(tip));
        let close = index == 0;
        let hovered = response.hovered();
        if hovered || response.is_pointer_button_down_on() {
            let fill = if close { egui::Color32::from_rgb(0xC4, 0x2B, 0x1C) } else { th.hover() };
            ui.painter().rect_filled(rect, CornerRadius::ZERO, fill);
        }
        let color = if close && hovered { egui::Color32::WHITE } else { c.on_surface };
        let stroke = egui::Stroke::new(1.0, color);
        let center = rect.center();
        let painter = ui.painter();
        let half = 5.0;
        match index {
            0 => {
                painter.line_segment([center + vec2(-half, -half), center + vec2(half, half)], stroke);
                painter.line_segment([center + vec2(-half, half), center + vec2(half, -half)], stroke);
            }
            1 if maximized => {
                // Two overlapping windows.
                let back = Rect::from_center_size(center + vec2(1.5, -1.5), vec2(8.0, 8.0));
                let front = Rect::from_center_size(center + vec2(-1.0, 1.0), vec2(8.0, 8.0));
                painter.line_segment([pos2(back.left(), back.top()), pos2(back.right(), back.top())], stroke);
                painter.line_segment([pos2(back.right(), back.top()), pos2(back.right(), back.bottom())], stroke);
                painter.rect_stroke(front, CornerRadius::same(1), stroke, egui::StrokeKind::Inside);
            }
            1 => {
                painter.rect_stroke(Rect::from_center_size(center, vec2(10.0, 10.0)), CornerRadius::same(1), stroke, egui::StrokeKind::Inside);
            }
            _ => {
                painter.line_segment([center + vec2(-half, 0.0), center + vec2(half, 0.0)], stroke);
            }
        }
        if response.clicked() {
            let command = match index {
                0 => egui::ViewportCommand::Close,
                1 => egui::ViewportCommand::Maximized(!maximized),
                _ => egui::ViewportCommand::Minimized(true),
            };
            ui.ctx().send_viewport_cmd(command);
        }
    }
}

/// Without the system frame, the window is resized from its edges and corners.
pub(super) fn resize_edges(ctx: &egui::Context) {
    use egui::{CursorIcon, ResizeDirection as D};
    let (maximized, fullscreen) = ctx.input(|i| (i.viewport().maximized.unwrap_or(false), i.viewport().fullscreen.unwrap_or(false)));
    if maximized || fullscreen {
        return;
    }
    let Some(pos) = ctx.input(|i| i.pointer.latest_pos()) else { return };
    let rect = ctx.content_rect();
    const EDGE: f32 = 5.0;
    let (left, right, top, bottom) = (pos.x - rect.left() < EDGE, rect.right() - pos.x < EDGE, pos.y - rect.top() < EDGE, rect.bottom() - pos.y < EDGE);
    let direction = match (left, right, top, bottom) {
        (true, _, true, _) => D::NorthWest,
        (_, true, true, _) => D::NorthEast,
        (true, _, _, true) => D::SouthWest,
        (_, true, _, true) => D::SouthEast,
        (true, ..) => D::West,
        (_, true, ..) => D::East,
        (_, _, true, _) => D::North,
        (_, _, _, true) => D::South,
        _ => return,
    };
    let icon = match direction {
        D::North | D::South => CursorIcon::ResizeVertical,
        D::East | D::West => CursorIcon::ResizeHorizontal,
        D::NorthWest | D::SouthEast => CursorIcon::ResizeNwSe,
        D::NorthEast | D::SouthWest => CursorIcon::ResizeNeSw,
    };
    ctx.set_cursor_icon(icon);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
}

/// With "match case": the name contains the query as typed, or its capitals spell it ("US" →
/// UserService).
fn case_match(query: &str, name: &str) -> bool {
    let query: String = query.chars().filter(|c| !c.is_whitespace()).collect();
    let query = query.rsplit(['.', '/']).next().unwrap_or(&query).to_string();
    if query.is_empty() || name.contains(&query) {
        return true;
    }
    let capitals: String = name.chars().filter(|c| c.is_uppercase()).collect();
    query.chars().all(char::is_uppercase) && capitals.contains(&query)
}
