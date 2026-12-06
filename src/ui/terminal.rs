//! The Terminal window (bottom): shells in tabs, started in the solution's folder with the
//! IDE's tools on the PATH (see `core::terminal` for the sessions themselves).
//!
//! The screen is painted from the emulator's cells: only the visible rows, each laid out again
//! only when it changed. While the terminal has the keyboard focus, every key goes to the shell
//! — `Esc` too — except the shortcut that shows / hides the terminal and the IDE shortcuts
//! chosen in Settings > Terminal (only those with Ctrl or Alt: function keys always reach the
//! program). Copy: Ctrl+Shift+C, or Ctrl+C with a selection (otherwise Ctrl+C interrupts).
//! Paste: Ctrl+Shift+V, Ctrl+V, Shift+Insert, middle click (Linux).

use super::app::{App, Tool};
use super::icons;
use super::keymap::Command;
use super::theme::{Roles, Theme};
use super::toolwin::ToolAction;
use super::widgets;
use crate::core::db::{Database, keys};
use crate::core::i18n::{tr, trf};
use crate::core::terminal::{self as term, CursorShape, LinkTarget, Mods, MouseAction, MouseButton, MouseEvent, Session, Shell, SpawnOptions};
use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Align2, Color32, CornerRadius, Event, FontId, Galley, Id, Layout, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// IDE shortcuts that can be let through while the terminal has the keyboard focus.
pub const PASSTHROUGH_CHOICES: [Command; 14] = [
    Command::SearchEverywhere,
    Command::FindInFiles,
    Command::Build,
    Command::Run,
    Command::Debug,
    Command::Stop,
    Command::Save,
    Command::SaveAll,
    Command::Settings,
    Command::ToggleExplorer,
    Command::ToggleToolWindows,
    Command::ToggleChat,
    Command::NextTab,
    Command::PreviousTab,
];

/// The ones let through until the user chooses: shortcuts shells and full-screen programs
/// hardly use.
const PASSTHROUGH_DEFAULT: [Command; 5] = [Command::Build, Command::Settings, Command::ToggleChat, Command::FindInFiles, Command::ToggleToolWindows];

const SCROLLBAR: f32 = 10.0;
const MIN_FONT: f32 = 8.0;
const MAX_FONT: f32 = 32.0;

/// Settings > Terminal.
#[derive(Debug, Clone)]
pub struct TerminalSettings {
    /// The shell chosen; `None` for the default one.
    pub shell: Option<Shell>,
    pub font_size: f32,
    pub scrollback: usize,
    pub cursor_blink: bool,
    pub passthrough: Vec<Command>,
}

impl TerminalSettings {
    fn load(db: &Database, editor_font_size: f32) -> Self {
        let program = db.setting_or(keys::TERMINAL_SHELL, "");
        let shell = (!program.trim().is_empty()).then(|| Shell::new(&program, &db.setting_or(keys::TERMINAL_SHELL_ARGS, "")));
        let passthrough = match db.setting(keys::TERMINAL_PASSTHROUGH) {
            Some(list) => list.split(',').filter_map(|name| PASSTHROUGH_CHOICES.into_iter().find(|c| format!("{c:?}") == name.trim())).collect(),
            None => PASSTHROUGH_DEFAULT.to_vec(),
        };
        Self {
            shell,
            font_size: db.setting_f32(keys::TERMINAL_FONT_SIZE, editor_font_size.round()).clamp(MIN_FONT, MAX_FONT),
            scrollback: db.setting(keys::TERMINAL_SCROLLBACK).and_then(|v| v.parse().ok()).unwrap_or(term::DEFAULT_SCROLLBACK).clamp(100, 1_000_000),
            cursor_blink: db.setting_bool(keys::TERMINAL_CURSOR_BLINK, true),
            passthrough,
        }
    }
}

/// The open terminals.
#[derive(Default)]
pub struct TerminalView {
    tabs: Vec<TermTab>,
    active: usize,
    next_id: u64,
    /// Keyboard input taken for the focused terminal before the IDE's shortcuts saw it.
    queue: Vec<Event>,
    settings: Option<TerminalSettings>,
    /// The active terminal's screen widget (it may have the keyboard focus).
    focus_id: Option<Id>,
    request_focus: bool,
    /// A dialog opened while the terminal had the focus: it gets it back when the dialog closes.
    refocus_after_dialog: bool,
    renaming: Option<(u64, String, bool)>,
    /// A terminal whose closing waits for a confirmation (a program runs in it).
    confirm_close: Option<u64>,
    shells: Option<Vec<Shell>>,
    palette: Option<(Roles, Palette)>,
    palette_generation: u64,
    glyphs: Glyphs,
    /// Rows and columns that fit the window, for terminals started before it is painted.
    grid: Option<(u16, u16)>,
    /// The X11 primary selection (select to copy, middle click to paste).
    #[cfg(all(unix, not(target_os = "macos")))]
    primary: Option<arboard::Clipboard>,
}

impl TerminalView {
    /// Ends every terminal (closing the solution or the window).
    pub fn close_all(&mut self) {
        self.tabs.clear();
        self.active = 0;
        self.confirm_close = None;
        self.renaming = None;
    }
}

struct TermTab {
    id: u64,
    session: Option<Session>,
    error: Option<String>,
    shell: Shell,
    cwd: PathBuf,
    /// Name given by the user (double click on the tab).
    name: Option<String>,
    selection: Option<Selection>,
    rows: Vec<RowCache>,
    painted: Option<PaintKey>,
    pending_size: Option<((u16, u16), f64)>,
    /// Last key press (the cursor stays visible while typing).
    typed_at: f64,
    /// An Alt+key was sent with its ESC prefix: the text egui reports for it is not typed again.
    skip_text: bool,
    wheel: f32,
    /// Mouse button held while the program receives mouse reports.
    mouse_down: Option<MouseButton>,
    mouse_cell: Option<(u16, u16)>,
    /// Command lines to type once the shell is ready (its prompt out), and since when they
    /// wait.
    pending_commands: Vec<String>,
    pending_since: Option<f64>,
    /// The session's generation last seen, and since when it has not changed.
    quiet: (u64, f64),
}

impl TermTab {
    fn title(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        let title = self.session.as_ref().map(|s| s.title()).unwrap_or_default();
        if title.trim().is_empty() { self.shell.name.clone() } else { title }
    }
}

/// A selection between two cell boundaries (line from the top of the screen, negative in the
/// scrollback; column).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Selection {
    anchor: (i64, u16),
    head: (i64, u16),
}

impl Selection {
    fn ordered(&self) -> ((i64, u16), (i64, u16)) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// What the screen was last painted from: when it is unchanged, nothing is laid out again.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PaintKey {
    generation: u64,
    offset: usize,
    size: (u16, u16),
    palette: u64,
    font: u32,
}

/// A row laid out: background runs (columns) and text pieces (x offset, galley).
#[derive(Default)]
struct RowCache {
    hash: u64,
    backgrounds: Vec<(u16, u16, Color32)>,
    texts: Vec<(f32, Arc<Galley>)>,
}

/// Which characters the monospace font draws one cell wide (others are placed one by one).
#[derive(Default)]
struct Glyphs {
    size: f32,
    fits: HashMap<char, bool>,
}

impl Glyphs {
    fn fits(&mut self, ui: &Ui, c: char, font: &FontId, cell: f32) -> bool {
        if c.is_ascii() {
            return true;
        }
        *self.fits.entry(c).or_insert_with(|| ui.ctx().fonts_mut(|f| (f.glyph_width(font, c) - cell).abs() < 0.6))
    }
}

/// Colours of the terminal, from the theme.
#[derive(Debug, Clone, Copy)]
struct Palette {
    fg: Color32,
    bg: Color32,
    ansi: [Color32; 16],
    cursor: Color32,
    selection: Color32,
    link: Color32,
    generation: u64,
}

impl Palette {
    /// VS Code's terminal colours for dark and light themes; the theme's own error, success,
    /// warning, info and tertiary colours replace red, green, yellow, blue and magenta.
    fn from_theme(th: &Theme, generation: u64) -> Self {
        const DARK: [u32; 16] = [0x000000, 0xCD3131, 0x0DBC79, 0xE5E510, 0x2472C8, 0xBC3FBC, 0x11A8CD, 0xE5E5E5, 0x666666, 0xF14C4C, 0x23D18B, 0xF5F543, 0x3B8EEA, 0xD670D6, 0x29B8DB, 0xE5E5E5];
        const LIGHT: [u32; 16] = [0x000000, 0xCD3131, 0x00BC00, 0x949800, 0x0451A5, 0xBC05BC, 0x0598BC, 0x555555, 0x666666, 0xCD3131, 0x14CE14, 0xB5BA00, 0x0451A5, 0xBC05BC, 0x0598BC, 0xA5A5A5];
        let c = th.c;
        let base = if th.dark { DARK } else { LIGHT };
        let mut ansi = base.map(|v| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
        for (index, color) in [(1, c.error), (2, c.success), (3, c.warning), (4, c.info), (5, c.tertiary)] {
            ansi[index] = color;
            ansi[index + 8] = mix(color, Color32::WHITE, if th.dark { 0.22 } else { 0.1 });
        }
        if th.dark {
            ansi[7] = c.on_surface_variant;
            ansi[15] = mix(c.on_surface, Color32::WHITE, 0.5);
        }
        ansi[8] = c.outline;
        Self { fg: c.on_surface, bg: c.surface, ansi, cursor: c.on_surface, selection: Theme::alpha(c.primary, 0.32), link: c.primary, generation }
    }

    fn indexed(&self, index: u8) -> Color32 {
        match index {
            0..=15 => self.ansi[usize::from(index)],
            16..=231 => {
                let i = index - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Color32::from_rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
            }
            _ => {
                let v = 8 + (index - 232) * 10;
                Color32::from_rgb(v, v, v)
            }
        }
    }

    /// Text and background colours of a cell: bold makes the 8 base colours bright, inverse
    /// swaps, text is kept readable on its background (as VS Code's minimum contrast), dim
    /// fades it.
    fn cell(&self, cell: &vt100::Cell) -> (Color32, Option<Color32>) {
        let mut fg = match cell.fgcolor() {
            vt100::Color::Default => self.fg,
            vt100::Color::Idx(i) => self.indexed(if cell.bold() && i < 8 { i + 8 } else { i }),
            vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        };
        let mut bg = match cell.bgcolor() {
            vt100::Color::Default => None,
            vt100::Color::Idx(i) => Some(self.indexed(i)),
            vt100::Color::Rgb(r, g, b) => Some(Color32::from_rgb(r, g, b)),
        };
        if cell.inverse() {
            let text = bg.unwrap_or(self.bg);
            bg = Some(fg);
            fg = text;
        }
        let behind = bg.unwrap_or(self.bg);
        if fg != self.fg || bg.is_some() {
            fg = ensure_contrast(fg, behind, 4.5);
        }
        if cell.dim() {
            fg = mix(fg, behind, 0.45);
        }
        (fg, bg)
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let channel = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(channel(a.r(), b.r()), channel(a.g(), b.g()), channel(a.b(), b.b()))
}

fn luminance(c: Color32) -> f32 {
    let channel = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `fg`, lightened or darkened just enough to reach `ratio` against `bg`.
fn ensure_contrast(fg: Color32, bg: Color32, ratio: f32) -> Color32 {
    if contrast(fg, bg) >= ratio {
        return fg;
    }
    let toward = if contrast(Color32::WHITE, bg) >= contrast(Color32::BLACK, bg) { Color32::WHITE } else { Color32::BLACK };
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..10 {
        let middle = (low + high) / 2.0;
        if contrast(mix(fg, toward, middle), bg) >= ratio {
            high = middle;
        } else {
            low = middle;
        }
    }
    mix(fg, toward, high)
}

fn color_bits(color: vt100::Color) -> u64 {
    match color {
        vt100::Color::Default => 0,
        vt100::Color::Idx(i) => 0x100 | u64::from(i),
        vt100::Color::Rgb(r, g, b) => 0x0100_0000 | (u64::from(r) << 16) | (u64::from(g) << 8) | u64::from(b),
    }
}

/// A cheap fingerprint of a row's cells (text, colours, attributes).
fn row_hash(screen: &vt100::Screen, row: u16, cols: u16) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |value: u64| hash = (hash ^ value).wrapping_mul(0x0100_0000_01b3);
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else {
            mix(0xffff);
            continue;
        };
        for byte in cell.contents().bytes() {
            mix(u64::from(byte));
        }
        mix(color_bits(cell.fgcolor()));
        mix(color_bits(cell.bgcolor()) << 1);
        let flags = u64::from(cell.bold()) | u64::from(cell.dim()) << 1 | u64::from(cell.italic()) << 2 | u64::from(cell.underline()) << 3 | u64::from(cell.inverse()) << 4 | u64::from(cell.is_wide()) << 5 | u64::from(cell.is_wide_continuation()) << 6;
        mix(flags | 0x80);
    }
    hash
}

/// The cell width, the line height, the area inside the margins, the text area (without the
/// scroll bar) and the rows and columns that fit in a terminal's area.
fn grid_size(ui: &Ui, font_size: f32, area: Rect) -> (f32, f32, Rect, Rect, (u16, u16)) {
    let font = FontId::monospace(font_size);
    let (row_height, cell) = ui.ctx().fonts_mut(|f| (f.row_height(&font), f.glyph_width(&font, 'M')));
    let line = row_height.ceil();
    let inner = area.shrink2(vec2(8.0, 5.0));
    let text = Rect::from_min_max(inner.min, pos2(inner.right() - SCROLLBAR, inner.bottom()));
    let cols = (text.width() / cell).floor().clamp(10.0, 2000.0) as u16;
    let rows = (text.height() / line).floor().clamp(2.0, 1000.0) as u16;
    (cell, line, inner, text, (rows, cols))
}

struct Fonts {
    regular: FontId,
    bold: FontId,
    cell: f32,
}

/// Lays out a row: runs of cells the font draws one cell wide go in one galley, other
/// characters (wide, combining, from fallback fonts) are placed on their own cells.
fn layout_row(ui: &Ui, screen: &vt100::Screen, row: u16, cols: u16, fonts: &Fonts, palette: &Palette, glyphs: &mut Glyphs) -> RowCache {
    let mut cache = RowCache::default();
    let mut job: Option<(u16, LayoutJob, bool)> = None;
    let flush = |job: &mut Option<(u16, LayoutJob, bool)>, cache: &mut RowCache| {
        if let Some((col, job, visible)) = job.take() {
            if visible {
                cache.texts.push((col as f32 * fonts.cell, ui.painter().layout_job(job)));
            }
        }
    };
    let mut background: Option<(u16, Color32)> = None;
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else { break };
        let (fg, bg) = palette.cell(cell);
        // Background runs.
        match (background, bg) {
            (Some((_, current)), Some(color)) if current == color => {}
            (current, next) => {
                if let Some((start, color)) = current {
                    cache.backgrounds.push((start, col, color));
                }
                background = next.map(|color| (col, color));
            }
        }
        if cell.is_wide_continuation() {
            continue;
        }
        let text = if cell.has_contents() { cell.contents() } else { " " };
        let mut chars = text.chars();
        let first = chars.next().unwrap_or(' ');
        let single = chars.next().is_none();
        let font = if cell.bold() { fonts.bold.clone() } else { fonts.regular.clone() };
        let format = TextFormat {
            font_id: font.clone(),
            color: fg,
            italics: cell.italic(),
            underline: if cell.underline() { Stroke::new(1.0, fg) } else { Stroke::NONE },
            ..Default::default()
        };
        let visible = !text.trim().is_empty() || cell.underline();
        if single && !cell.is_wide() && glyphs.fits(ui, first, &fonts.regular, fonts.cell) {
            let (_, current, any) = job.get_or_insert_with(|| (col, LayoutJob::default(), false));
            current.append(text, 0.0, format);
            *any |= visible;
        } else {
            flush(&mut job, &mut cache);
            if visible {
                let mut single_job = LayoutJob::default();
                single_job.append(text, 0.0, format);
                let galley = ui.painter().layout_job(single_job);
                let slot = if cell.is_wide() { 2.0 } else { 1.0 } * fonts.cell;
                let x = col as f32 * fonts.cell + ((slot - galley.size().x) / 2.0).max(0.0);
                cache.texts.push((x, galley));
            }
        }
    }
    flush(&mut job, &mut cache);
    if let Some((start, color)) = background {
        cache.backgrounds.push((start, cols, color));
    }
    cache
}

/// egui's key as the terminal's.
fn term_key(key: egui::Key) -> Option<term::Key> {
    use egui::Key as K;
    use term::Key as T;
    Some(match key {
        K::Enter => T::Enter,
        K::Tab => T::Tab,
        K::Backspace => T::Backspace,
        K::Escape => T::Escape,
        K::ArrowUp => T::Up,
        K::ArrowDown => T::Down,
        K::ArrowLeft => T::Left,
        K::ArrowRight => T::Right,
        K::Home => T::Home,
        K::End => T::End,
        K::PageUp => T::PageUp,
        K::PageDown => T::PageDown,
        K::Insert => T::Insert,
        K::Delete => T::Delete,
        K::F1 => T::F(1),
        K::F2 => T::F(2),
        K::F3 => T::F(3),
        K::F4 => T::F(4),
        K::F5 => T::F(5),
        K::F6 => T::F(6),
        K::F7 => T::F(7),
        K::F8 => T::F(8),
        K::F9 => T::F(9),
        K::F10 => T::F(10),
        K::F11 => T::F(11),
        K::F12 => T::F(12),
        K::Space => T::Char(' '),
        // egui shows Minus as the Unicode minus sign.
        K::Minus => T::Char('-'),
        other => {
            let symbol = other.symbol_or_name();
            let mut chars = symbol.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            T::Char(c.to_ascii_lowercase())
        }
    })
}

/// The clipboard object kept for the X11 primary selection, made on first use.
#[cfg(all(unix, not(target_os = "macos")))]
fn primary_clipboard(slot: &mut Option<arboard::Clipboard>) -> Option<&mut arboard::Clipboard> {
    if slot.is_none() {
        *slot = arboard::Clipboard::new().ok();
    }
    slot.as_mut()
}

fn home_dir() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// Something to do once the borrows of a frame end.
enum Action {
    New(Option<PathBuf>, Option<Shell>),
    Select(usize),
    Close(u64, bool),
    Restart(usize),
    Rename(u64),
    Settings,
    OpenFile(PathBuf, usize, usize),
}

impl App {
    fn terminal_settings(&mut self) -> &TerminalSettings {
        if self.terminal.settings.is_none() {
            self.terminal.settings = Some(TerminalSettings::load(&self.db, self.th.editor_font_size));
        }
        self.terminal.settings.as_ref().expect("loaded")
    }

    fn terminal_palette(&mut self, th: &Theme) -> Palette {
        match &self.terminal.palette {
            Some((roles, palette)) if *roles == th.c => *palette,
            _ => {
                self.terminal.palette_generation += 1;
                let palette = Palette::from_theme(th, self.terminal.palette_generation);
                self.terminal.palette = Some((th.c, palette));
                let colors = (palette.fg.to_array(), palette.bg.to_array());
                for session in self.terminal.tabs.iter().filter_map(|t| t.session.as_ref()) {
                    session.set_colors([colors.0[0], colors.0[1], colors.0[2]], [colors.1[0], colors.1[1], colors.1[2]]);
                }
                palette
            }
        }
    }

    /// The environment of the terminals: the workspace's .NET SDK, the toolchains and the
    /// proxy settings, as for builds.
    fn terminal_environment(&self) -> HashMap<String, String> {
        let installation = self.env.active();
        term::environment(&[self.env.environment(installation.as_ref()), crate::core::toolchain::environment(&self.paths)])
    }

    fn terminal_spawn(&mut self, shell: &Shell, cwd: &Path) -> Result<Session, String> {
        let scrollback = self.terminal_settings().scrollback;
        let (rows, cols) = self.terminal.grid.unwrap_or((24, 80));
        let options = SpawnOptions { shell: shell.clone(), cwd: cwd.to_path_buf(), env: self.terminal_environment(), rows, cols, scrollback };
        let ctx = self.ctx.clone();
        let session = Session::spawn(options, Arc::new(move || ctx.request_repaint()))?;
        if let Some((_, palette)) = &self.terminal.palette {
            let (fg, bg) = (palette.fg.to_array(), palette.bg.to_array());
            session.set_colors([fg[0], fg[1], fg[2]], [bg[0], bg[1], bg[2]]);
        }
        Ok(session)
    }

    /// Opens a new terminal (in `cwd`, else the solution's folder, else the home folder) and
    /// makes it the active one. Returns its index.
    fn terminal_new(&mut self, cwd: Option<PathBuf>, shell: Option<Shell>) -> usize {
        let shell = shell.or_else(|| self.terminal_settings().shell.clone()).unwrap_or_else(Shell::default_shell);
        let cwd = cwd.filter(|d| d.is_dir()).or_else(|| self.solution.as_ref().map(|s| s.root.clone()).filter(|d| d.is_dir())).unwrap_or_else(home_dir);
        let (session, error) = match self.terminal_spawn(&shell, &cwd) {
            Ok(session) => (Some(session), None),
            Err(error) => (None, Some(error)),
        };
        self.terminal.next_id += 1;
        let tab = TermTab {
            id: self.terminal.next_id,
            session,
            error,
            shell,
            cwd,
            name: None,
            selection: None,
            rows: Vec::new(),
            painted: None,
            pending_size: None,
            typed_at: 0.0,
            skip_text: false,
            wheel: 0.0,
            mouse_down: None,
            mouse_cell: None,
            pending_commands: Vec::new(),
            pending_since: None,
            quiet: (0, 0.0),
        };
        self.terminal.tabs.push(tab);
        self.terminal.active = self.terminal.tabs.len() - 1;
        self.terminal.request_focus = true;
        self.terminal.active
    }

    /// Starts the shell of a terminal again (after it exited, or from its menu).
    fn terminal_restart(&mut self, index: usize) {
        let Some((shell, cwd)) = self.terminal.tabs.get(index).map(|t| (t.shell.clone(), t.cwd.clone())) else { return };
        // The old session ends first (its programs with it).
        if let Some(tab) = self.terminal.tabs.get_mut(index) {
            tab.session = None;
        }
        let result = self.terminal_spawn(&shell, &cwd);
        if let Some(tab) = self.terminal.tabs.get_mut(index) {
            match result {
                Ok(session) => {
                    tab.session = Some(session);
                    tab.error = None;
                }
                Err(error) => tab.error = Some(error),
            }
            tab.selection = None;
            tab.rows.clear();
            tab.painted = None;
        }
        self.terminal.request_focus = true;
    }

    /// Closes a terminal; asks first when a program still runs in it (unless `force`).
    fn terminal_close(&mut self, id: u64, force: bool) {
        let Some(index) = self.terminal.tabs.iter().position(|t| t.id == id) else { return };
        if !force && self.terminal.tabs[index].session.as_ref().is_some_and(|s| s.has_running_program()) {
            self.terminal.confirm_close = Some(id);
            return;
        }
        self.terminal.tabs.remove(index);
        if self.terminal.active >= index && self.terminal.active > 0 {
            self.terminal.active -= 1;
        }
        if self.terminal.tabs.is_empty() {
            // As in Rider: closing the last terminal hides the window.
            self.apply_tool_action(ToolAction::Hide(Tool::Terminal));
        } else {
            self.terminal.request_focus = true;
        }
    }

    fn terminal_has_focus(&self) -> bool {
        self.terminal.focus_id.is_some_and(|id| self.ctx.memory(|m| m.has_focus(id)))
    }

    /// Show / hide the terminal (Ctrl+` or Alt+F12): shows and focuses it; when it already has
    /// the focus, hides it and gives the focus back to the editor.
    pub(super) fn toggle_terminal(&mut self) {
        if self.layout.visible(Tool::Terminal) && self.terminal_has_focus() {
            self.apply_tool_action(ToolAction::Hide(Tool::Terminal));
            if let Some(doc) = self.docs.get_mut(self.active) {
                doc.request_focus = true;
            }
        } else {
            self.show_tool(Tool::Terminal);
            self.terminal.request_focus = true;
        }
    }

    /// Explorer › Open in terminal: a new terminal in that folder.
    pub(super) fn open_terminal_in(&mut self, dir: &Path) {
        let dir = if dir.is_file() { dir.parent().map(Path::to_path_buf).unwrap_or_else(home_dir) } else { dir.to_path_buf() };
        self.show_tool(Tool::Terminal);
        self.terminal_new(Some(dir), None);
    }

    /// Runs a command line in a terminal, shown and focused: in the active terminal when
    /// `reuse` is set and it waits at its prompt in the same folder, else in a new one (in
    /// `cwd`, else the solution's folder).
    pub fn run_in_terminal(&mut self, command: &str, cwd: Option<&Path>, reuse: bool) {
        self.show_tool(Tool::Terminal);
        let reusable = reuse
            && self.terminal.tabs.get(self.terminal.active).is_some_and(|t| {
                t.session.as_ref().is_some_and(|s| !s.ended() && !s.has_running_program()) && cwd.is_none_or(|d| crate::core::paths::same_path(&t.cwd, d))
            });
        let index = if reusable { self.terminal.active } else { self.terminal_new(cwd.map(Path::to_path_buf), None) };
        // Typed once the shell is ready: a new shell prints its prompt first.
        if let Some(tab) = self.terminal.tabs.get_mut(index).filter(|t| t.session.is_some()) {
            tab.pending_commands.push(command.to_string());
        }
        self.terminal.request_focus = true;
    }

    /// Types the command lines waiting for new shells once they are ready: some output came
    /// (the prompt) and then nothing for a moment, or after 3 seconds anyway.
    fn terminal_send_pending(&mut self, now: f64) {
        for tab in &mut self.terminal.tabs {
            let Some(session) = tab.session.as_ref().filter(|_| !tab.pending_commands.is_empty()) else { continue };
            let queued = *tab.pending_since.get_or_insert(now);
            let generation = session.generation();
            if generation != tab.quiet.0 {
                tab.quiet = (generation, now);
            }
            if (generation > 0 && now - tab.quiet.1 > 0.15) || now - queued > 3.0 {
                for command in std::mem::take(&mut tab.pending_commands) {
                    session.write(format!("{command}\r").as_bytes());
                }
                tab.pending_since = None;
            } else {
                self.ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
    }

    /// Called before the IDE's shortcuts: while a terminal has the keyboard focus, its keys,
    /// text and clipboard events are taken for it (the shortcuts chosen in the settings still
    /// run). Returns whether the terminal has the focus.
    pub(super) fn terminal_take_input(&mut self, ctx: &egui::Context) -> bool {
        let Some(id) = self.terminal.focus_id else { return false };
        // Dialogs, search everywhere and menus over the terminal keep their keys (Esc closes them).
        let covered = self.dialog.is_some() || self.quick.is_some() || self.terminal.confirm_close.is_some() || egui::Popup::is_any_open(ctx);
        if covered || !ctx.memory(|m| m.has_focus(id)) {
            return false;
        }
        let passthrough = self.terminal_settings().passthrough.clone();
        let keymap = &self.keymap;
        let queue = &mut self.terminal.queue;
        let mut commands = Vec::new();
        ctx.input_mut(|input| {
            input.events.retain(|event| match event {
                Event::Key { key, pressed, modifiers, .. } => {
                    if let Some(command) = keymap.command_for(*key, *modifiers) {
                        let allowed = command == Command::ToggleTerminal || ((modifiers.ctrl || modifiers.alt || modifiers.command) && passthrough.contains(&command));
                        if allowed {
                            if *pressed {
                                commands.push(command);
                            }
                            return false;
                        }
                    }
                    queue.push(event.clone());
                    false
                }
                Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut => {
                    queue.push(event.clone());
                    false
                }
                _ => true,
            });
        });
        for command in commands {
            self.run_command(command);
        }
        true
    }

    pub(super) fn terminal_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let full = ui.available_rect_before_wrap();
        let strip = Rect::from_min_size(full.min, vec2(full.width(), widgets::dense(34.0)));
        let area = Rect::from_min_max(pos2(full.left() + 6.0, strip.bottom() + 2.0), pos2(full.right() - 6.0, full.bottom() - 6.0));
        if self.terminal.tabs.is_empty() {
            // The first shell starts with the size it will have.
            let font_size = self.terminal_settings().font_size;
            self.terminal.grid = Some(grid_size(ui, font_size, area).4);
            self.terminal_new(None, None);
        }
        self.terminal.active = self.terminal.active.min(self.terminal.tabs.len().saturating_sub(1));
        // In a window of its own, the keys arrive there.
        self.terminal_take_input(&ui.ctx().clone());
        self.terminal_send_pending(ui.input(|i| i.time));

        ui.allocate_rect(full, Sense::hover());
        let mut actions = self.terminal_strip(ui, &th, strip);
        if area.height() > 10.0 && area.width() > 40.0 {
            let index = self.terminal.active;
            if let Some(error) = self.terminal.tabs.get(index).and_then(|t| t.error.clone()) {
                ui.scope_builder(UiBuilder::new().max_rect(area.shrink(12.0)).layout(Layout::top_down(Align::Min)), |ui| {
                    widgets::text(ui, "The terminal could not start", widgets::title(), c.error);
                    ui.add(egui::Label::new(egui::RichText::new(&error).font(widgets::body()).color(c.on_surface_variant)).wrap());
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if widgets::button(ui, &th, widgets::Btn::Tonal, Some(icons::RESTART_ALT), "Try again").clicked() {
                            actions.push(Action::Restart(index));
                        }
                        if widgets::button(ui, &th, widgets::Btn::Text, Some(icons::SETTINGS), "Terminal settings").clicked() {
                            actions.push(Action::Settings);
                        }
                    });
                });
            } else {
                actions.extend(self.terminal_screen(ui, &th, area));
            }
        }
        self.terminal_confirm_close(ui, &th);
        for action in actions {
            match action {
                Action::New(cwd, shell) => {
                    self.terminal_new(cwd, shell);
                }
                Action::Select(index) => {
                    self.terminal.active = index.min(self.terminal.tabs.len().saturating_sub(1));
                    self.terminal.request_focus = true;
                }
                Action::Close(id, force) => self.terminal_close(id, force),
                Action::Restart(index) => self.terminal_restart(index),
                Action::Rename(id) => {
                    let name = self.terminal.tabs.iter().find(|t| t.id == id).map(|t| t.title()).unwrap_or_default();
                    self.terminal.renaming = Some((id, name, true));
                }
                Action::Settings => self.open_settings(super::dialogs::SettingsTab::Terminal),
                Action::OpenFile(path, line, column) => self.open_at(&path, line, column, 0),
            }
        }
    }

    /// The tabs of the terminals, the new terminal button and its menu of shells.
    fn terminal_strip(&mut self, ui: &mut Ui, th: &Theme, rect: Rect) -> Vec<Action> {
        let c = th.c;
        let mut actions = Vec::new();
        let titles: Vec<(u64, String, Option<i32>, bool)> = self.terminal.tabs.iter().map(|t| (t.id, t.title(), t.session.as_ref().filter(|s| s.ended()).and_then(|s| s.exit_code()), t.error.is_some())).collect();
        let active = self.terminal.active;
        ui.scope_builder(UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 3.0))).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (index, (id, title, exit, failed)) in titles.iter().enumerate() {
                let selected = index == active;
                if let Some((rename_id, text, focus)) = self.terminal.renaming.as_mut().filter(|r| r.0 == *id) {
                    let edit_id = Id::unique(("terminal-rename", *rename_id));
                    let response = ui.add(egui::TextEdit::singleline(text).id(edit_id).font(widgets::small()).desired_width(140.0));
                    if *focus {
                        response.request_focus();
                        *focus = false;
                    }
                    let (enter, escape) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
                    if escape {
                        self.terminal.renaming = None;
                    } else if enter || response.lost_focus() {
                        let name = text.trim().to_string();
                        if let Some(tab) = self.terminal.tabs.iter_mut().find(|t| t.id == *id) {
                            tab.name = (!name.is_empty()).then_some(name);
                        }
                        self.terminal.renaming = None;
                        self.terminal.request_focus = true;
                    }
                    continue;
                }
                let shown: String = if title.chars().count() > 28 { format!("{}…", title.chars().take(27).collect::<String>()) } else { title.clone() };
                let font = widgets::small();
                let text_width = widgets::text_width(ui, &shown, &font);
                let height = widgets::dense(26.0);
                let (tab_rect, response) = ui.allocate_exact_size(vec2(text_width + 56.0, height), Sense::click());
                let close_rect = Rect::from_center_size(pos2(tab_rect.right() - 13.0, tab_rect.center().y), vec2(18.0, 18.0));
                let close = ui.interact(close_rect, Id::unique(("terminal-tab-close", *id)), Sense::click());
                let painter = ui.painter();
                let fill = if selected { c.secondary_container } else if response.hovered() { Theme::alpha(c.on_surface, 0.08) } else { Color32::TRANSPARENT };
                painter.rect_filled(tab_rect, CornerRadius::same(8), fill);
                let fg = if selected { c.on_secondary_container } else { c.on_surface_variant };
                // Red when it failed or exited with an error, grey when it exited.
                let icon_color = if *failed || exit.is_some_and(|code| code != 0) {
                    c.error
                } else if exit.is_some() {
                    c.outline
                } else if selected {
                    c.primary
                } else {
                    fg
                };
                painter.text(pos2(tab_rect.left() + 15.0, tab_rect.center().y), Align2::CENTER_CENTER, icons::TERMINAL, widgets::icon_font(15.0), icon_color);
                painter.text(pos2(tab_rect.left() + 28.0, tab_rect.center().y), Align2::LEFT_CENTER, &shown, font, if exit.is_some() { c.outline } else { fg });
                if close.hovered() {
                    painter.circle_filled(close_rect.center(), 9.0, Theme::alpha(c.on_surface, 0.1));
                }
                painter.text(close_rect.center(), Align2::CENTER_CENTER, icons::CLOSE, widgets::icon_font(14.0), fg);
                if close.on_hover_text(tr("Close")).clicked() || response.middle_clicked() {
                    actions.push(Action::Close(*id, false));
                } else if response.double_clicked() {
                    actions.push(Action::Rename(*id));
                } else if response.clicked() {
                    actions.push(Action::Select(index));
                }
                let response = response.on_hover_text(trf("{0}\nDouble click to rename", &[&title]));
                response.context_menu(|ui| {
                    if widgets::menu_item(ui, th, icons::EDIT, "Rename…", "", true) {
                        actions.push(Action::Rename(*id));
                    }
                    if widgets::menu_item(ui, th, icons::RESTART_ALT, "Restart", "", true) {
                        actions.push(Action::Restart(index));
                    }
                    if widgets::menu_item(ui, th, icons::CLOSE, "Close", "", true) {
                        actions.push(Action::Close(*id, false));
                    }
                });
            }
            if widgets::icon_button_colored(ui, th, icons::ADD, "New terminal", c.on_surface_variant, widgets::dense(28.0)).clicked() {
                actions.push(Action::New(None, None));
            }
            let menu = widgets::icon_button_colored(ui, th, icons::EXPAND_MORE, "New terminal with…", c.on_surface_variant, widgets::dense(28.0));
            egui::Popup::menu(&menu).show(|ui| {
                ui.set_min_width(240.0);
                let shells = self.terminal.shells.get_or_insert_with(term::detect_shells).clone();
                for shell in shells {
                    let detail = if shell.args.is_empty() { shell.program.clone() } else { format!("{} {}", shell.program, shell.args_line()) };
                    if widgets::menu_item_response(ui, th, icons::TERMINAL, &shell.name, true).on_hover_text(detail).clicked() {
                        actions.push(Action::New(None, Some(shell)));
                    }
                }
                ui.separator();
                if widgets::menu_item(ui, th, icons::SETTINGS, "Terminal settings…", "", true) {
                    actions.push(Action::Settings);
                }
            });
        });
        actions
    }

    fn terminal_confirm_close(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(id) = self.terminal.confirm_close else { return };
        let Some(title) = self.terminal.tabs.iter().find(|t| t.id == id).map(|t| t.title()) else {
            self.terminal.confirm_close = None;
            return;
        };
        let mut answer: Option<bool> = None;
        let modal = egui::Modal::new(Id::unique("terminal-confirm-close")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::TERMINAL, 22.0, th.c.secondary);
                widgets::text(ui, "Close the terminal?", widgets::title_large(), th.c.on_surface);
            });
            ui.add_space(6.0);
            ui.add(egui::Label::new(egui::RichText::new(trf("A program is still running in “{0}”. Closing the terminal ends it.", &[&title])).font(widgets::body()).color(th.c.on_surface_variant)).wrap());
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, th, widgets::Btn::Danger, None, "Close").clicked() {
                    answer = Some(true);
                }
                if widgets::button(ui, th, widgets::Btn::Text, None, "Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        if let Some(close) = answer {
            self.terminal.confirm_close = None;
            if close {
                self.terminal_close(id, true);
            } else {
                self.terminal.request_focus = true;
            }
        }
    }

    /// The screen of the active terminal: input, mouse, resizing, painting.
    fn terminal_screen(&mut self, ui: &mut Ui, th: &Theme, area: Rect) -> Vec<Action> {
        let mut actions = Vec::new();
        let settings = self.terminal_settings().clone();
        let palette = self.terminal_palette(th);
        let now = ui.input(|i| i.time);
        let index = self.terminal.active;
        let Some(tab_id) = self.terminal.tabs.get(index).map(|t| t.id) else { return actions };
        let solution_root = self.solution.as_ref().map(|s| s.root.clone());
        let blocked = self.dialog.is_some() || self.quick.is_some() || self.terminal.confirm_close.is_some();

        // Cell metrics.
        let mut font_size = settings.font_size;
        let (cell, line, inner, text_rect, (rows, cols)) = grid_size(ui, font_size, area);
        let fonts = Fonts { regular: FontId::monospace(font_size), bold: FontId::new(font_size, super::theme::mono_bold()), cell };
        if self.terminal.glyphs.size != font_size {
            self.terminal.glyphs = Glyphs { size: font_size, fits: HashMap::new() };
        }
        self.terminal.grid = Some((rows, cols));
        let origin = text_rect.min;

        // Focus: a click in the terminal gives it the keys.
        let id = Id::unique(("terminal-screen", tab_id));
        self.terminal.focus_id = Some(id);
        if self.dialog.is_some() {
            self.terminal.refocus_after_dialog |= ui.memory(|m| m.has_focus(id));
        } else if std::mem::take(&mut self.terminal.refocus_after_dialog) {
            self.terminal.request_focus = true;
        }
        let response = ui.interact(area, id, Sense::click_and_drag());
        // (A quick click can press and release within one frame: `clicked` covers it.)
        let pressed = response.is_pointer_button_down_on() || response.clicked() || response.secondary_clicked() || response.middle_clicked() || response.drag_started();
        if self.terminal.request_focus || pressed {
            ui.memory_mut(|m| m.request_focus(id));
            self.terminal.request_focus = false;
        }
        let focused = ui.memory(|m| m.has_focus(id));
        if focused {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
        }
        let hovered = response.contains_pointer();

        // Ctrl + mouse wheel: the terminal's font size, saved.
        let step = widgets::ctrl_wheel_step(ui);
        if step != 0 && hovered {
            font_size = (font_size.round() + step as f32).clamp(MIN_FONT, MAX_FONT);
            if let Some(settings) = self.terminal.settings.as_mut() {
                settings.font_size = font_size;
            }
            self.db.set_setting(keys::TERMINAL_FONT_SIZE, &format!("{font_size:.0}"));
        }

        let events = std::mem::take(&mut self.terminal.queue);
        let pointer_events: Vec<Event> = ui.input(|i| i.events.iter().filter(|e| matches!(e, Event::PointerButton { .. } | Event::PointerMoved(_) | Event::MouseWheel { .. })).cloned().collect());
        let (modifiers, pointer, primary_down, any_down) = ui.input(|i| (i.modifiers, i.pointer.hover_pos(), i.pointer.primary_down(), i.pointer.any_down()));
        let mut copy = false;
        let mut paste: Option<String> = None;
        let mut select_all = false;
        let mut clear = false;
        let mut kill = false;
        let mut open_link: Option<LinkTarget> = None;

        let view = &mut self.terminal;
        let glyphs = &mut view.glyphs;
        #[cfg(all(unix, not(target_os = "macos")))]
        let primary = &mut view.primary;
        let tab = &mut view.tabs[index];
        let Some(session) = tab.session.as_mut() else { return actions };
        let ended = session.ended();
        let (app_cursor, alternate, mouse_mode, mouse_encoding) = {
            let parser = session.lock();
            let screen = parser.screen();
            (screen.application_cursor(), screen.alternate_screen(), screen.mouse_protocol_mode(), screen.mouse_protocol_encoding())
        };

        // ---------------------------------------------------------------- keyboard
        let mut typed = false;
        let send = |session: &Session, bytes: &[u8], typed: &mut bool| {
            session.write(bytes);
            *typed = true;
        };
        tab.skip_text = false;
        if focused && !blocked {
            for event in events {
                match event {
                    Event::Text(text) => {
                        if std::mem::take(&mut tab.skip_text) {
                            continue;
                        }
                        send(session, text.as_bytes(), &mut typed);
                    }
                    Event::Paste(text) => paste = Some(text),
                    Event::Copy => {
                        if tab.selection.is_some_and(|s| !s.is_empty()) {
                            copy = true;
                        } else {
                            send(session, &[0x03], &mut typed);
                        }
                    }
                    Event::Cut => send(session, &[0x18], &mut typed),
                    Event::Key { key, pressed: true, modifiers: m, .. } => {
                        tab.skip_text = false;
                        let ctrl = m.ctrl || (m.command && !cfg!(target_os = "macos"));
                        if key == egui::Key::C && ctrl && m.shift {
                            copy = true;
                            continue;
                        }
                        if ended {
                            if key == egui::Key::Enter {
                                actions.push(Action::Restart(index));
                            }
                            continue;
                        }
                        match key {
                            egui::Key::V if ctrl && m.shift => {
                                paste = arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok();
                                continue;
                            }
                            egui::Key::Insert if m.shift && !ctrl => {
                                paste = arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok();
                                continue;
                            }
                            egui::Key::PageUp | egui::Key::PageDown if m.shift && !ctrl && !m.alt && !alternate => {
                                let mut parser = session.lock();
                                let screen = parser.screen_mut();
                                let page = usize::from(rows.saturating_sub(1).max(1));
                                let offset = screen.scrollback();
                                screen.set_scrollback(if key == egui::Key::PageUp { offset + page } else { offset.saturating_sub(page) });
                                continue;
                            }
                            _ => {}
                        }
                        let Some(term_key) = term_key(key) else { continue };
                        let mods = Mods { shift: m.shift, alt: m.alt, ctrl };
                        if let term::Key::Char(_) = term_key {
                            // Plain typing arrives as text; on macOS Option composes characters.
                            if (!ctrl && !m.alt) || (m.alt && !ctrl && cfg!(target_os = "macos")) {
                                continue;
                            }
                        }
                        if let Some(bytes) = term::encode_key(term_key, mods, app_cursor) {
                            send(session, &bytes, &mut typed);
                            tab.skip_text = m.alt && matches!(term_key, term::Key::Char(_));
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(text) = paste.take().filter(|t| !t.is_empty()) {
            session.paste(&text);
            typed = true;
        }
        if typed {
            tab.typed_at = now;
            tab.selection = None;
            session.lock().screen_mut().set_scrollback(0);
        }

        // ---------------------------------------------------------------- mouse
        let cell_at = |pos: Pos2| -> (u16, u16) {
            let col = ((pos.x - origin.x) / cell).floor().clamp(0.0, f32::from(cols - 1)) as u16;
            let row = ((pos.y - origin.y) / line).floor().clamp(0.0, f32::from(rows - 1)) as u16;
            (row, col)
        };
        let boundary_at = |pos: Pos2, offset: usize| -> (i64, u16) {
            let col = ((pos.x - origin.x) / cell).round().clamp(0.0, f32::from(cols)) as u16;
            let row = ((pos.y - origin.y) / line).floor().clamp(0.0, f32::from(rows - 1)) as i64;
            (row - offset as i64, col)
        };
        let reporting = mouse_mode != vt100::MouseProtocolMode::None && !modifiers.shift && !ended;
        let mods = Mods { shift: modifiers.shift, alt: modifiers.alt, ctrl: modifiers.ctrl };
        for event in &pointer_events {
            match event {
                Event::MouseWheel { unit, delta, modifiers: m, .. } if hovered && !(m.ctrl || m.command) => {
                    let lines = match unit {
                        egui::MouseWheelUnit::Line => delta.y * 3.0,
                        egui::MouseWheelUnit::Point => delta.y / line,
                        egui::MouseWheelUnit::Page => delta.y * f32::from(rows),
                    };
                    tab.wheel += lines;
                    let whole = tab.wheel.trunc();
                    tab.wheel -= whole;
                    let count = whole.abs() as usize;
                    if count == 0 {
                        continue;
                    }
                    let up = whole > 0.0;
                    if reporting {
                        let (row, col) = pointer.map(cell_at).unwrap_or((0, 0));
                        let button = if up { MouseButton::WheelUp } else { MouseButton::WheelDown };
                        if let Some(bytes) = term::encode_mouse(MouseEvent { button, action: MouseAction::Press, row, col, mods }, mouse_mode, mouse_encoding) {
                            for _ in 0..count.min(10) {
                                session.write(&bytes);
                            }
                        }
                    } else if alternate {
                        // Full-screen programs without mouse support scroll with the arrows.
                        if let Some(bytes) = term::encode_key(if up { term::Key::Up } else { term::Key::Down }, Mods::default(), app_cursor) {
                            for _ in 0..count.min(30) {
                                session.write(&bytes);
                            }
                        }
                    } else {
                        let mut parser = session.lock();
                        let screen = parser.screen_mut();
                        let offset = screen.scrollback();
                        screen.set_scrollback(if up { offset + count } else { offset.saturating_sub(count) });
                    }
                }
                Event::PointerButton { pos, button, pressed, .. } if reporting => {
                    let button = match button {
                        PointerButton::Primary => MouseButton::Left,
                        PointerButton::Middle => MouseButton::Middle,
                        PointerButton::Secondary => MouseButton::Right,
                        _ => continue,
                    };
                    let inside = text_rect.contains(*pos);
                    if *pressed && !inside {
                        continue;
                    }
                    if !*pressed && tab.mouse_down != Some(button) {
                        continue;
                    }
                    let (row, col) = cell_at(*pos);
                    let action = if *pressed { MouseAction::Press } else { MouseAction::Release };
                    tab.mouse_down = if *pressed { Some(button) } else { None };
                    tab.mouse_cell = Some((row, col));
                    if let Some(bytes) = term::encode_mouse(MouseEvent { button, action, row, col, mods }, mouse_mode, mouse_encoding) {
                        session.write(&bytes);
                    }
                }
                Event::PointerMoved(pos) if reporting && (text_rect.contains(*pos) || tab.mouse_down.is_some()) => {
                    let (row, col) = cell_at(*pos);
                    if tab.mouse_cell == Some((row, col)) {
                        continue;
                    }
                    tab.mouse_cell = Some((row, col));
                    let button = tab.mouse_down.unwrap_or(MouseButton::None);
                    if let Some(bytes) = term::encode_mouse(MouseEvent { button, action: MouseAction::Motion, row, col, mods }, mouse_mode, mouse_encoding) {
                        session.write(&bytes);
                    }
                }
                _ => {}
            }
        }

        // Selection with the mouse (Shift bypasses a program's mouse reporting).
        if !reporting {
            let offset = session.lock().screen().scrollback();
            if response.triple_clicked() {
                if let Some(pos) = response.interact_pointer_pos() {
                    let (line_index, _) = boundary_at(pos, offset);
                    let mut parser = session.lock();
                    let screen = parser.screen_mut();
                    let (mut first, mut last) = (line_index, line_index);
                    while term::line_cells(screen, first - 1).1 && first > -(term::scrollback_len(screen) as i64) {
                        first -= 1;
                    }
                    while term::line_cells(screen, last).1 && last < i64::from(rows) - 1 {
                        last += 1;
                    }
                    tab.selection = Some(Selection { anchor: (first, 0), head: (last, cols) });
                }
            } else if response.double_clicked() {
                if let Some(pos) = response.interact_pointer_pos() {
                    let (row, col) = cell_at(pos);
                    let line_index = i64::from(row) - offset as i64;
                    let cells = term::line_cells(session.lock().screen_mut(), line_index).0;
                    let (start, end) = term::word_bounds(&cells, usize::from(col));
                    tab.selection = Some(Selection { anchor: (line_index, start as u16), head: (line_index, end.min(usize::from(cols)) as u16) });
                }
            } else if response.drag_started_by(PointerButton::Primary) {
                if let Some(origin_pos) = ui.input(|i| i.pointer.press_origin()) {
                    let at = boundary_at(origin_pos, offset);
                    tab.selection = Some(Selection { anchor: at, head: at });
                }
            } else if response.dragged_by(PointerButton::Primary) && primary_down {
                if let (Some(selection), Some(pos)) = (tab.selection.as_mut(), response.interact_pointer_pos()) {
                    // Above or below the screen: scroll while selecting.
                    let mut offset = offset;
                    if pos.y < text_rect.top() || pos.y > text_rect.bottom() {
                        let mut parser = session.lock();
                        let screen = parser.screen_mut();
                        screen.set_scrollback(if pos.y < text_rect.top() { offset + 1 } else { offset.saturating_sub(1) });
                        offset = screen.scrollback();
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
                    }
                    selection.head = boundary_at(pos, offset);
                }
            } else if response.clicked_by(PointerButton::Primary) && !(modifiers.ctrl || modifiers.command) {
                tab.selection = None;
            }
            if response.drag_stopped() {
                // Linux: what is selected becomes the primary selection (middle click pastes it).
                #[cfg(all(unix, not(target_os = "macos")))]
                if let Some(selection) = tab.selection.filter(|s| !s.is_empty()) {
                    let (start, end) = selection.ordered();
                    let text = term::text_between(session.lock().screen_mut(), start, end);
                    if let Some(clipboard) = primary_clipboard(primary) {
                        use arboard::{LinuxClipboardKind, SetExtLinux};
                        let _ = clipboard.set().clipboard(LinuxClipboardKind::Primary).text(text);
                    }
                }
            }
            if response.middle_clicked() && !ended {
                #[cfg(all(unix, not(target_os = "macos")))]
                let text = primary_clipboard(primary).and_then(|c| {
                    use arboard::{GetExtLinux, LinuxClipboardKind};
                    c.get().clipboard(LinuxClipboardKind::Primary).text().ok()
                });
                #[cfg(not(all(unix, not(target_os = "macos"))))]
                let text: Option<String> = None;
                if let Some(text) = text.or_else(|| arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok()).filter(|t| !t.is_empty()) {
                    session.paste(&text);
                    tab.typed_at = now;
                    session.lock().screen_mut().set_scrollback(0);
                }
            }
        }

        // Ctrl + click: links (URLs, files with a line) under the pointer.
        let link_modifier = modifiers.ctrl || modifiers.command;
        let mut hovered_link: Option<(u16, usize, usize)> = None;
        if link_modifier && !reporting {
            if let Some(pos) = pointer.filter(|p| text_rect.contains(*p)) {
                let (row, col) = cell_at(pos);
                let mut parser = session.lock();
                let screen = parser.screen_mut();
                let offset = screen.scrollback();
                let (cells, _) = term::line_cells(screen, i64::from(row) - offset as i64);
                drop(parser);
                // Character index → column (wide characters have an empty second cell).
                let mut text = String::new();
                let mut columns = Vec::new();
                for (column, content) in cells.iter().enumerate() {
                    for ch in content.chars() {
                        text.push(ch);
                        columns.push(column);
                    }
                }
                columns.push(cells.len());
                let cwd = session.cwd();
                for link in term::find_links(&text) {
                    let (start, end) = (columns.get(link.start).copied().unwrap_or(0), columns.get(link.end).copied().unwrap_or(cells.len()));
                    if !(start..end).contains(&usize::from(col)) {
                        continue;
                    }
                    let target = match link.target {
                        LinkTarget::File { path, line: number, column } => {
                            let candidate = PathBuf::from(&path);
                            let found = [Some(cwd.clone()), solution_root.clone()].into_iter().flatten().map(|base| base.join(&candidate)).chain(std::iter::once(candidate.clone()).filter(|p| p.is_absolute())).find(|p| p.is_file());
                            match found {
                                Some(file) => LinkTarget::File { path: file.to_string_lossy().to_string(), line: number, column },
                                None => continue,
                            }
                        }
                        url => url,
                    };
                    hovered_link = Some((row, start, end));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    if response.clicked_by(PointerButton::Primary) {
                        open_link = Some(target);
                    }
                    break;
                }
            }
        }
        match open_link {
            Some(LinkTarget::Url(url)) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
            Some(LinkTarget::File { path, line: number, column }) => actions.push(Action::OpenFile(PathBuf::from(path), number.unwrap_or(1).max(1), column.unwrap_or(1).saturating_sub(1))),
            None => {}
        }

        // Right click: the terminal's menu (Shift + right click when the program wants the mouse).
        let has_selection = tab.selection.is_some_and(|s| !s.is_empty());
        let running = session.has_running_program();
        if !reporting {
            response.context_menu(|ui| {
                ui.set_min_width(220.0);
                if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy", "Ctrl+Shift+C", has_selection) {
                    copy = true;
                }
                if widgets::menu_item(ui, th, icons::CONTENT_PASTE, "Paste", "Ctrl+Shift+V", !ended) {
                    if let Ok(text) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                        paste = Some(text);
                    }
                }
                if widgets::menu_item(ui, th, icons::SELECT_ALL, "Select all", "", true) {
                    select_all = true;
                }
                if widgets::menu_item(ui, th, icons::DELETE_SWEEP, "Clear", "", true) {
                    clear = true;
                }
                ui.separator();
                if widgets::menu_item(ui, th, icons::ADD, "New terminal", "", true) {
                    actions.push(Action::New(None, None));
                }
                if widgets::menu_item(ui, th, icons::EDIT, "Rename…", "", true) {
                    actions.push(Action::Rename(tab_id));
                }
                if widgets::menu_item(ui, th, icons::STOP, if running { "Kill the running program" } else { "Kill the shell" }, "", !ended) {
                    kill = true;
                }
                if widgets::menu_item(ui, th, icons::RESTART_ALT, "Restart", "", true) {
                    actions.push(Action::Restart(index));
                }
                if widgets::menu_item(ui, th, icons::CLOSE, "Close", "", true) {
                    actions.push(Action::Close(tab_id, false));
                }
            });
        }
        if let Some(text) = paste.take().filter(|t| !t.is_empty()) {
            session.paste(&text);
            tab.typed_at = now;
            session.lock().screen_mut().set_scrollback(0);
        }
        if kill {
            session.kill();
        }
        if select_all {
            let scrollback = term::scrollback_len(session.lock().screen_mut()) as i64;
            tab.selection = Some(Selection { anchor: (-scrollback, 0), head: (i64::from(rows) - 1, cols) });
        }
        if copy {
            if let Some(selection) = tab.selection.filter(|s| !s.is_empty()) {
                let (start, end) = selection.ordered();
                let text = term::text_between(session.lock().screen_mut(), start, end);
                ui.ctx().copy_text(text);
            }
        }
        if clear {
            // A fresh screen with the program's input modes and the cursor's line (the prompt).
            let mut parser = session.lock();
            let screen = parser.screen();
            let (cursor_row, cursor_col) = screen.cursor_position();
            let (screen_rows, screen_cols) = screen.size();
            let modes = screen.input_mode_formatted();
            let current = screen.rows_formatted(0, screen_cols).nth(usize::from(cursor_row)).unwrap_or_default();
            let mut fresh = vt100::Parser::new(screen_rows, screen_cols, settings.scrollback);
            fresh.process(&modes);
            fresh.process(&current);
            fresh.process(format!("\x1b[1;{}H", cursor_col + 1).as_bytes());
            // The emulator keeps its events (title, colours); only the screen is replaced.
            *parser.screen_mut() = fresh.screen().clone();
            tab.selection = None;
            tab.rows.clear();
            tab.painted = None;
        }

        // ---------------------------------------------------------------- size
        // Applied once the size settles (no resize storm while a separator is dragged).
        let desired = (rows, cols);
        if session.size() != desired {
            match tab.pending_size {
                Some((size, since)) if size == desired => {
                    if now - since > 0.12 && !any_down {
                        session.resize(rows, cols);
                        tab.pending_size = None;
                    } else {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
                    }
                }
                _ => {
                    tab.pending_size = Some((desired, now));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(130));
                }
            }
        } else {
            tab.pending_size = None;
        }

        // ---------------------------------------------------------------- paint
        let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
        painter.rect_filled(area, CornerRadius::same(8), palette.bg);
        if focused {
            painter.rect_stroke(area, CornerRadius::same(8), Stroke::new(1.0, Theme::alpha(th.c.primary, 0.55)), StrokeKind::Inside);
        }
        let generation = session.generation();
        let mut parser = session.lock();
        let (screen_rows, screen_cols) = parser.screen().size();
        let offset = parser.screen().scrollback();
        let scrollback = if alternate { 0 } else { term::scrollback_len(parser.screen_mut()) };
        let screen = parser.screen();
        let key = PaintKey { generation, offset, size: (screen_rows, screen_cols), palette: palette.generation, font: font_size.to_bits() };
        if tab.painted != Some(key) {
            // Only the rows whose cells changed are laid out again.
            tab.rows.resize_with(usize::from(screen_rows), RowCache::default);
            for row in 0..screen_rows {
                let hash = row_hash(screen, row, screen_cols) ^ (palette.generation << 1) ^ u64::from(font_size.to_bits()).rotate_left(17);
                if tab.rows[usize::from(row)].hash != hash {
                    let mut built = layout_row(ui, screen, row, screen_cols, &fonts, &palette, glyphs);
                    built.hash = hash;
                    tab.rows[usize::from(row)] = built;
                }
            }
            tab.painted = Some(key);
        }
        for (row, cache) in tab.rows.iter().enumerate().take(usize::from(screen_rows)) {
            let y = origin.y + row as f32 * line;
            for (start, end, color) in &cache.backgrounds {
                painter.rect_filled(Rect::from_min_max(pos2(origin.x + f32::from(*start) * cell, y), pos2(origin.x + f32::from(*end) * cell, y + line)), CornerRadius::ZERO, *color);
            }
        }
        if let Some(selection) = tab.selection.filter(|s| !s.is_empty()) {
            let (start, end) = selection.ordered();
            for row in 0..screen_rows {
                let line_index = i64::from(row) - offset as i64;
                if line_index < start.0 || line_index > end.0 {
                    continue;
                }
                let from = if line_index == start.0 { start.1 } else { 0 };
                let to = if line_index == end.0 { end.1 } else { screen_cols };
                if to > from {
                    let y = origin.y + f32::from(row) * line;
                    painter.rect_filled(Rect::from_min_max(pos2(origin.x + f32::from(from) * cell, y), pos2(origin.x + f32::from(to) * cell, y + line)), CornerRadius::ZERO, palette.selection);
                }
            }
        }
        for (row, cache) in tab.rows.iter().enumerate().take(usize::from(screen_rows)) {
            let y = origin.y + row as f32 * line;
            for (x, galley) in &cache.texts {
                painter.galley(pos2(origin.x + x, y), galley.clone(), palette.fg);
            }
        }
        if let Some((row, start, end)) = hovered_link {
            let y = origin.y + f32::from(row) * line + line - 1.5;
            painter.line_segment([pos2(origin.x + start as f32 * cell, y), pos2(origin.x + end as f32 * cell, y)], Stroke::new(1.0, palette.link));
        }

        // The cursor: a block (blinking) with the focus, an outline without.
        let events = parser.callbacks();
        let (shape, steady) = (events.cursor_shape, events.cursor_steady);
        let (cursor_row, cursor_col) = screen.cursor_position();
        let visible_row = usize::from(cursor_row) + offset;
        if !screen.hide_cursor() && !ended && visible_row < usize::from(screen_rows) {
            let wide = screen.cell(visible_row as u16, cursor_col).is_some_and(|c| c.is_wide());
            let rect = Rect::from_min_size(pos2(origin.x + f32::from(cursor_col) * cell, origin.y + visible_row as f32 * line), vec2(if wide { 2.0 } else { 1.0 } * cell, line));
            let blink = focused && settings.cursor_blink && !steady;
            let phase = ((now - tab.typed_at) / 0.55).floor() as i64;
            let shown = !blink || phase % 2 == 0;
            if blink {
                let next = tab.typed_at + (phase + 1) as f64 * 0.55;
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((next - now).max(0.02)));
            }
            if !focused {
                painter.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.0, palette.cursor), StrokeKind::Inside);
            } else if shown {
                match shape {
                    CursorShape::Block => {
                        painter.rect_filled(rect, CornerRadius::ZERO, palette.cursor);
                        if let Some(cell_under) = screen.cell(visible_row as u16, cursor_col).filter(|c| c.has_contents() && !c.contents().trim().is_empty()) {
                            let font = if cell_under.bold() { fonts.bold.clone() } else { fonts.regular.clone() };
                            painter.text(rect.left_top(), Align2::LEFT_TOP, cell_under.contents(), font, palette.bg);
                        }
                    }
                    CursorShape::Underline => {
                        painter.rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.max), CornerRadius::ZERO, palette.cursor);
                    }
                    CursorShape::Bar => {
                        painter.rect_filled(Rect::from_min_size(rect.min, vec2(2.0, rect.height())), CornerRadius::ZERO, palette.cursor);
                    }
                }
            }
        }
        drop(parser);

        // The scroll bar of the scrollback.
        if scrollback > 0 {
            let track = Rect::from_min_max(pos2(inner.right() - SCROLLBAR + 3.0, inner.top()), pos2(inner.right(), inner.bottom()));
            // Easy to grab: up to the edge of the terminal.
            let grab = Rect::from_min_max(pos2(inner.right() - SCROLLBAR, inner.top()), pos2(area.right(), inner.bottom()));
            let bar = ui.interact(grab, id.with("scrollbar"), Sense::click_and_drag());
            let total = scrollback as f32 + f32::from(screen_rows);
            let thumb_height = (track.height() * f32::from(screen_rows) / total).clamp(24.0_f32.min(track.height()), track.height());
            let travel = (track.height() - thumb_height).max(1.0);
            if let Some(pos) = bar.interact_pointer_pos().filter(|_| bar.dragged() || bar.clicked()) {
                let fraction = ((pos.y - track.top() - thumb_height / 2.0) / travel).clamp(0.0, 1.0);
                let target = ((1.0 - fraction) * scrollback as f32).round() as usize;
                session.lock().screen_mut().set_scrollback(target);
            }
            let offset = session.lock().screen().scrollback();
            let top = track.top() + travel * (1.0 - offset as f32 / scrollback as f32);
            let thumb = Rect::from_min_size(pos2(track.left(), top), vec2(track.width(), thumb_height));
            let strong = bar.hovered() || bar.dragged() || offset > 0;
            painter.rect_filled(thumb, CornerRadius::same(3), Theme::alpha(th.c.on_surface_variant, if strong { 0.45 } else { 0.18 }));
        }
        actions
    }
}

impl App {
    /// Settings > Terminal.
    pub(super) fn terminal_settings_page(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let row = |ui: &mut Ui, title: &str, detail: &str, add: &mut dyn FnMut(&mut Ui)| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(270.0);
                    widgets::text(ui, title, widgets::label(), c.on_surface);
                    if !detail.is_empty() {
                        ui.add(egui::Label::new(egui::RichText::new(tr(detail)).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| add(ui));
            });
            ui.add_space(4.0);
        };
        let before = self.terminal_settings().clone();
        let mut settings = before.clone();
        let shells = self.terminal.shells.get_or_insert_with(term::detect_shells).clone();
        let default = shells.first().cloned().unwrap_or_else(Shell::default_shell);

        widgets::text(ui, "Shell", egui::FontId::new(14.0, super::theme::medium()), c.primary);
        ui.add(egui::Label::new(egui::RichText::new(tr("Used by new terminals. They start in the solution's folder, with the workspace's .NET SDK, toolchains and proxy settings in their environment.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
        ui.add_space(8.0);
        let current = settings.shell.clone();
        let label = match &current {
            None => trf("Default ({0})", &[&default.name]),
            Some(shell) => shells.iter().find(|s| s.program == shell.program && s.args == shell.args).map(|s| s.name.clone()).unwrap_or_else(|| tr("Custom").to_string()),
        };
        let mut choice: Option<Option<Shell>> = None;
        row(ui, "Shell", "Detected on this machine, or any program below.", &mut |ui| {
            egui::ComboBox::from_id_salt("terminal-shell").selected_text(label.clone()).width(240.0).show_ui(ui, |ui| {
                if ui.selectable_label(current.is_none(), trf("Default ({0})", &[&default.name])).clicked() {
                    choice = Some(None);
                }
                for shell in &shells {
                    let selected = current.as_ref().is_some_and(|s| s.program == shell.program && s.args == shell.args);
                    if ui.selectable_label(selected, &shell.name).on_hover_text(&shell.program).clicked() {
                        choice = Some(Some(shell.clone()));
                    }
                }
            });
        });
        if let Some(choice) = choice {
            settings.shell = choice;
        }
        let mut program = settings.shell.as_ref().map(|s| s.program.clone()).unwrap_or_default();
        let mut args = settings.shell.as_ref().map(|s| s.args_line()).unwrap_or_default();
        let (program_before, args_before) = (program.clone(), args.clone());
        row(ui, "Program", "Path of the shell; empty for the default one.", &mut |ui| {
            widgets::text_field(ui, th, &mut program, &default.program, None, 300.0, false);
        });
        row(ui, "Arguments", "Passed to the shell, e.g. --login -i.", &mut |ui| {
            widgets::text_field(ui, th, &mut args, &default.args_line(), None, 300.0, false);
        });
        if program != program_before || args != args_before {
            settings.shell = (!program.trim().is_empty()).then(|| Shell::new(&program, &args));
        }

        ui.add_space(10.0);
        widgets::text(ui, "Display", egui::FontId::new(14.0, super::theme::medium()), c.primary);
        ui.add_space(4.0);
        row(ui, "Font size", "The editor's font. Ctrl + mouse wheel over a terminal changes it too.", &mut |ui| {
            if widgets::icon_button(ui, th, icons::ADD, "Larger").clicked() {
                settings.font_size = (settings.font_size + 1.0).min(MAX_FONT);
            }
            widgets::text(ui, format!("{:.0}", settings.font_size), widgets::mono(13.0), c.on_surface);
            if widgets::icon_button(ui, th, icons::REMOVE, "Smaller").clicked() {
                settings.font_size = (settings.font_size - 1.0).max(MIN_FONT);
            }
        });
        let mut lines = settings.scrollback as f32;
        row(ui, "Scrollback", "Lines kept above the screen (new terminals).", &mut |ui| {
            ui.add(egui::Slider::new(&mut lines, 1000.0..=100_000.0).logarithmic(true).step_by(500.0).suffix(tr(" lines")));
        });
        settings.scrollback = lines.round() as usize;
        row(ui, "Blinking cursor", "While the terminal has the keyboard focus.", &mut |ui| {
            widgets::switch(ui, th, &mut settings.cursor_blink);
        });

        ui.add_space(10.0);
        widgets::text(ui, "Keyboard", egui::FontId::new(14.0, super::theme::medium()), c.primary);
        let toggle = self.keymap.label(Command::ToggleTerminal);
        ui.add(egui::Label::new(egui::RichText::new(trf("While a terminal has the keyboard focus, keys go to the shell (Esc too). {0} always shows / hides the terminal; the shortcuts switched on below reach the IDE as well (only with Ctrl or Alt: function keys always go to the program). Copy: Ctrl+Shift+C, or Ctrl+C when text is selected (otherwise Ctrl+C interrupts the program). Paste: Ctrl+Shift+V, Ctrl+V, Shift+Insert or a middle click.", &[&toggle])).font(widgets::small()).color(c.on_surface_variant)).wrap());
        ui.add_space(6.0);
        for command in PASSTHROUGH_CHOICES {
            let shortcuts = self.keymap.labels(command).into_iter().filter(|l| !l.contains(' ')).collect::<Vec<_>>().join(", ");
            if shortcuts.is_empty() {
                continue;
            }
            let mut on = settings.passthrough.contains(&command);
            row(ui, command.title(), &shortcuts, &mut |ui| {
                widgets::switch(ui, th, &mut on);
            });
            if on != settings.passthrough.contains(&command) {
                if on {
                    settings.passthrough.push(command);
                } else {
                    settings.passthrough.retain(|c| *c != command);
                }
            }
        }

        if settings.shell != before.shell {
            let (program, args) = settings.shell.as_ref().map(|s| (s.program.clone(), s.args_line())).unwrap_or_default();
            self.db.set_setting(keys::TERMINAL_SHELL, &program);
            self.db.set_setting(keys::TERMINAL_SHELL_ARGS, &args);
        }
        if settings.font_size != before.font_size {
            self.db.set_setting(keys::TERMINAL_FONT_SIZE, &format!("{:.0}", settings.font_size));
        }
        if settings.scrollback != before.scrollback {
            self.db.set_setting(keys::TERMINAL_SCROLLBACK, &settings.scrollback.to_string());
        }
        if settings.cursor_blink != before.cursor_blink {
            self.db.set_setting_bool(keys::TERMINAL_CURSOR_BLINK, settings.cursor_blink);
        }
        if settings.passthrough != before.passthrough {
            self.db.set_setting(keys::TERMINAL_PASSTHROUGH, &settings.passthrough.iter().map(|c| format!("{c:?}")).collect::<Vec<_>>().join(","));
        }
        self.terminal.settings = Some(settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_stay_readable_in_light_and_dark_themes() {
        for dark in [true, false] {
            for preset in super::super::theme::ThemePreset::ALL {
                let th = Theme::with_preset(preset, Color32::from_rgb(0x67, 0x50, 0xA4), dark);
                let palette = Palette::from_theme(&th, 1);
                for index in 0..16u8 {
                    let mut parser = vt100::Parser::new(1, 4, 0);
                    parser.process(format!("\x1b[38;5;{index}mx").as_bytes());
                    let (fg, bg) = palette.cell(parser.screen().cell(0, 0).unwrap());
                    assert!(bg.is_none());
                    assert!(contrast(fg, palette.bg) >= 4.4, "{preset:?} dark={dark} colour {index}: {:.2}", contrast(fg, palette.bg));
                }
            }
        }
    }

    #[test]
    fn indexed_and_true_colours_and_inverse() {
        let th = Theme::with_preset(super::super::theme::ThemePreset::VsCode, Color32::BLACK, true);
        let palette = Palette::from_theme(&th, 1);
        assert_eq!(palette.indexed(16), Color32::from_rgb(0, 0, 0));
        assert_eq!(palette.indexed(196), Color32::from_rgb(255, 0, 0));
        assert_eq!(palette.indexed(232), Color32::from_rgb(8, 8, 8));
        let mut parser = vt100::Parser::new(1, 10, 0);
        parser.process(b"\x1b[48;2;10;20;30ma\x1b[0m\x1b[7mb");
        let (_, bg) = palette.cell(parser.screen().cell(0, 0).unwrap());
        assert_eq!(bg, Some(Color32::from_rgb(10, 20, 30)));
        let (fg, bg) = palette.cell(parser.screen().cell(0, 1).unwrap());
        assert_eq!((fg, bg), (palette.bg, Some(palette.fg)));
    }

    #[test]
    fn egui_keys_map_to_terminal_keys() {
        assert_eq!(term_key(egui::Key::A), Some(term::Key::Char('a')));
        assert_eq!(term_key(egui::Key::OpenBracket), Some(term::Key::Char('[')));
        assert_eq!(term_key(egui::Key::Num2), Some(term::Key::Char('2')));
        assert_eq!(term_key(egui::Key::F7), Some(term::Key::F(7)));
        assert_eq!(term_key(egui::Key::ArrowLeft), Some(term::Key::Left));
        assert_eq!(term_key(egui::Key::Space), Some(term::Key::Char(' ')));
        assert_eq!(term_key(egui::Key::Copy), None);
    }
}
