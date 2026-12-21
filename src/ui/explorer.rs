//! Solution explorer: solution folders, projects and their files as a virtualised tree.

use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::build::{BuildAction, BuildOptions};
use crate::core::paths::is_ignored_dir;
use crate::core::project::{Project, ProjectKind, Solution, SolutionSource};
use crate::core::syntax::{Language, Symbol, SymbolKind};
use crate::core::toolchain::Toolchain;
use egui::{Align2, Color32, Sense, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub enum ExplorerAction {
    Open(PathBuf),
    NewClass(PathBuf),
    NewFile(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
    Delete(PathBuf),
    SetStartup(PathBuf),
    ManagePackages(PathBuf),
    NewProject,
    CopyPath(PathBuf),
    /// Opened with the system's default application, or (`true`) its "Open with" chooser.
    OpenWith(PathBuf, bool),
    /// Shown in the system's file manager.
    RevealInSystem(PathBuf),
    /// A new terminal in this folder (folders, projects, the solution).
    OpenInTerminal(PathBuf),
    /// Dragged out, to another application or folder.
    DragOut(PathBuf),
    /// The unit tests of a project (its file) or, `None`, of the whole solution.
    RunTests(Option<PathBuf>),
    /// A member shown under its file: 1-based line, 0-based column, length of the name.
    OpenAt(PathBuf, usize, usize, usize),
    /// Build (rebuild, clean, pack…) a project (its file) or, `None`, the whole solution.
    Build { project: Option<PathBuf>, action: BuildAction, options: BuildOptions },
    /// Install the dependencies (restore) of a project or of the whole solution.
    InstallDependencies(Option<PathBuf>),
    /// A web page in the browser, reloading as it is edited.
    Preview(PathBuf),
    /// The projects a .NET project references (its file).
    ManageReferences(PathBuf),
    /// EF Core, user secrets, publish, Docker… of a project or file (`super::tech`).
    Tech(PathBuf, super::tech::TechAction),
    /// The documentation page of a C# file (its types and public members).
    Documentation(PathBuf),
    /// A .proto file in the Protobuf Explorer.
    ProtoExplorer(PathBuf),
}

/// The explorer's options, as in Rider (its ⋮ menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExplorerOptions {
    /// The tree follows the file shown in the editor.
    pub always_select_opened: bool,
    /// A click opens a file (else a double click does).
    pub single_click: bool,
    /// Files list their types and members.
    pub show_members: bool,
    /// Build output, hidden folders… are listed too.
    pub show_all_files: bool,
    pub folders_first: bool,
    /// The structure of the current file under the tree.
    pub structure: bool,
    /// The folders and files on disk (as the system's file explorer) instead of the solution
    /// and its projects.
    pub folder_view: bool,
}

impl ExplorerOptions {
    pub const DEFAULT: ExplorerOptions = ExplorerOptions { always_select_opened: false, single_click: true, show_members: false, show_all_files: false, folders_first: true, structure: true, folder_view: false };

    pub fn to_bits(self) -> u8 {
        [self.always_select_opened, self.single_click, self.show_members, self.show_all_files, self.folders_first, self.structure, self.folder_view].iter().enumerate().map(|(i, on)| u8::from(*on) << i).sum()
    }

    pub fn from_bits(bits: u8) -> Self {
        let on = |i: u8| bits & (1 << i) != 0;
        ExplorerOptions { always_select_opened: on(0), single_click: on(1), show_members: on(2), show_all_files: on(3), folders_first: on(4), structure: on(5), folder_view: on(6) }
    }
}

impl Default for ExplorerOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The key of a folder or file in the tree, the same however its path is written (Windows takes
/// `/` and `\\`, and any case: a path from a project file or a language server mixes them).
fn dir_key(path: &Path) -> String {
    let written: PathBuf = path.components().collect();
    let written = written.to_string_lossy();
    format!("dir:{}", if cfg!(windows) { written.to_lowercase() } else { written.to_string() })
}

/// The key of the solution's folder at the top of the folder view.
const FOLDER_ROOT: &str = "folder-root";

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

#[derive(Clone)]
enum RowKind {
    Solution,
    VirtualFolder,
    Project(usize),
    Dir,
    File,
    /// A type or member of the file `path` (Show members).
    Member { kind: SymbolKind, line: usize, column: usize },
}

struct Row {
    key: String,
    depth: usize,
    kind: RowKind,
    label: String,
    /// Shown dimmed after the label (a member's parameters and type).
    detail: String,
    path: PathBuf,
    expandable: bool,
    expanded: bool,
}

#[derive(Default)]
pub struct Explorer {
    solution: Option<Arc<Solution>>,
    expanded: HashSet<String>,
    listings: HashMap<PathBuf, Arc<Vec<Entry>>>,
    /// Members of files, with the file's modification time when read.
    members: HashMap<PathBuf, (Option<std::time::SystemTime>, Arc<Vec<(Symbol, String)>>)>,
    pub selected: Option<PathBuf>,
    pub options: ExplorerOptions,
    /// Scroll the selected row into view on the next frame.
    pub scroll_to_selected: bool,
    /// Git state of changed and ignored files and folders (their names are coloured).
    pub vcs: Arc<HashMap<PathBuf, crate::core::gitbridge::FileState>>,
}

pub fn project_icon(kind: ProjectKind) -> &'static str {
    match kind {
        ProjectKind::Console => icons::TERMINAL,
        ProjectKind::Library => icons::LIBRARY_BOOKS,
        ProjectKind::AspNetCore => icons::DNS,
        ProjectKind::Blazor | ProjectKind::BlazorWebAssembly => icons::WEB,
        ProjectKind::Maui | ProjectKind::MauiBlazor => icons::SMARTPHONE,
        ProjectKind::Worker => icons::SYNC,
        ProjectKind::Test => icons::SCIENCE,
        ProjectKind::Desktop => icons::DESKTOP_WINDOWS,
        ProjectKind::Other => icons::WIDGETS,
        ProjectKind::Native(Toolchain::Rust) => icons::SETTINGS_SUGGEST,
        ProjectKind::Native(Toolchain::Go) => icons::ROCKET_LAUNCH,
        ProjectKind::Native(Toolchain::Node) => icons::JAVASCRIPT,
        ProjectKind::Native(Toolchain::Cpp) => icons::MEMORY,
        ProjectKind::Native(Toolchain::Python) => icons::CODE_BLOCKS,
    }
}

impl Explorer {
    pub fn for_solution(solution: &Arc<Solution>) -> Self {
        let mut explorer = Self { solution: Some(solution.clone()), ..Default::default() };
        explorer.expanded.insert("sln".into());
        explorer.expanded.insert(FOLDER_ROOT.into());
        for project in &solution.projects {
            if !project.solution_folder.is_empty() {
                let mut prefix = String::new();
                for part in project.solution_folder.split('/') {
                    prefix = if prefix.is_empty() { part.to_string() } else { format!("{prefix}/{part}") };
                    explorer.expanded.insert(format!("vf:{prefix}"));
                }
            }
        }
        for project in solution.projects.iter().take(if solution.projects.len() <= 4 { 4 } else { 1 }) {
            explorer.expanded.insert(format!("proj:{}", project.path.display()));
        }
        if solution.source == SolutionSource::Folder && solution.projects.is_empty() {
            explorer.expanded.insert(dir_key(&solution.root));
        }
        explorer
    }

    pub fn with_options(options: ExplorerOptions) -> Self {
        Self { options, ..Default::default() }
    }

    pub fn set_solution(&mut self, solution: &Arc<Solution>) {
        self.solution = Some(solution.clone());
        self.refresh();
    }

    /// Forgets cached directory listings; they are re-read lazily.
    pub fn refresh(&mut self) {
        self.listings.clear();
        self.members.clear();
    }

    /// Folds everything but the solution itself (Rider's "Collapse All").
    pub fn collapse_all(&mut self) {
        self.expanded.retain(|key| key == "sln" || key == FOLDER_ROOT);
    }

    /// Types and members of a code file (read again when the file changed).
    fn members_of(&mut self, path: &Path) -> Arc<Vec<(Symbol, String)>> {
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some((when, members)) = self.members.get(path) {
            if *when == modified {
                return members.clone();
            }
        }
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let members = Arc::new(crate::core::syntax::extract_symbols_with_details(Language::from_path(path), &text));
        self.members.insert(path.to_path_buf(), (modified, members.clone()));
        members
    }

    /// Expands the tree down to `path` and selects it. False while no solution is shown.
    pub fn reveal(&mut self, path: &Path) -> bool {
        let Some(solution) = &self.solution else { return false };
        if self.options.folder_view {
            // The folders from the solution's down to the file.
            self.expanded.insert(FOLDER_ROOT.into());
            let mut dir = path.parent();
            while let Some(current) = dir.filter(|d| d.starts_with(&solution.root) && *d != solution.root) {
                self.expanded.insert(dir_key(current));
                dir = current.parent();
            }
        } else if let Some(project) = solution.project_for_file(path) {
            self.expanded.insert(format!("proj:{}", project.path.display()));
            let mut dir = path.parent();
            while let Some(current) = dir {
                if current == project.dir() {
                    break;
                }
                self.expanded.insert(dir_key(current));
                dir = current.parent();
            }
        }
        self.selected = Some(path.to_path_buf());
        true
    }

    fn listing(&mut self, dir: &Path) -> Arc<Vec<Entry>> {
        if let Some(cached) = self.listings.get(dir) {
            return cached.clone();
        }
        let mut entries: Vec<Entry> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                let is_dir = entry.file_type().ok()?.is_dir();
                if is_dir && !self.options.show_all_files && (is_ignored_dir(&name) || name.starts_with('.')) {
                    return None;
                }
                // Unity's .meta files are hidden (unless all files are shown).
                if !is_dir && !self.options.show_all_files && crate::core::engines::hide_file(&name) {
                    return None;
                }
                (name != ".DS_Store" && name != ".git").then(|| Entry { path: entry.path(), name, is_dir })
            })
            .collect();
        let folders_first = self.options.folders_first;
        entries.sort_by(|a, b| (if folders_first { b.is_dir.cmp(&a.is_dir) } else { std::cmp::Ordering::Equal }).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        let entries = Arc::new(entries);
        self.listings.insert(dir.to_path_buf(), entries.clone());
        entries
    }

    fn push_dir(&mut self, rows: &mut Vec<Row>, dir: &Path, depth: usize, skip: Option<&Path>) {
        for entry in self.listing(dir).iter() {
            if Some(entry.path.as_path()) == skip {
                continue;
            }
            let key = dir_key(&entry.path);
            let with_members = !entry.is_dir && self.options.show_members && has_members(&entry.path);
            let expanded = (entry.is_dir || with_members) && self.expanded.contains(&key);
            rows.push(Row {
                key,
                depth,
                kind: if entry.is_dir { RowKind::Dir } else { RowKind::File },
                label: entry.name.clone(),
                detail: String::new(),
                path: entry.path.clone(),
                expandable: entry.is_dir || with_members,
                expanded,
            });
            if expanded && entry.is_dir {
                self.push_dir(rows, &entry.path, depth + 1, None);
            } else if expanded {
                for (symbol, detail) in self.members_of(&entry.path).iter() {
                    rows.push(Row {
                        key: format!("member:{}:{}:{}", entry.path.display(), symbol.line, symbol.name),
                        depth: depth + 1 + symbol.depth,
                        kind: RowKind::Member { kind: symbol.kind, line: symbol.line, column: symbol.column },
                        label: symbol.name.clone(),
                        detail: detail.clone(),
                        path: entry.path.clone(),
                        expandable: false,
                        expanded: false,
                    });
                }
            }
        }
    }

    fn rows(&mut self) -> Vec<Row> {
        let Some(solution) = self.solution.clone() else { return vec![] };
        let mut rows = Vec::new();

        // The folder view: the solution's folder as on disk.
        if self.options.folder_view {
            let open = self.expanded.contains(FOLDER_ROOT);
            let label = solution.root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| solution.root.display().to_string());
            rows.push(Row { key: FOLDER_ROOT.into(), depth: 0, kind: RowKind::Dir, label, detail: String::new(), path: solution.root.clone(), expandable: true, expanded: open });
            if open {
                self.push_dir(&mut rows, &solution.root.clone(), 1, None);
            }
            return rows;
        }

        if solution.projects.is_empty() {
            self.push_dir(&mut rows, &solution.root.clone(), 0, None);
            return rows;
        }

        let title = match solution.source {
            SolutionSource::SolutionFile => crate::core::i18n::trf("Solution '{0}'", &[&solution.name]),
            _ => solution.name.clone(),
        };
        let open = self.expanded.contains("sln");
        rows.push(Row { key: "sln".into(), depth: 0, kind: RowKind::Solution, label: title, detail: String::new(), path: solution.path.clone(), expandable: true, expanded: open });
        if !open {
            return rows;
        }

        // Solution folders first, then the projects at the root.
        let mut folders: Vec<String> = Vec::new();
        for project in &solution.projects {
            let mut prefix = String::new();
            for part in project.solution_folder.split('/').filter(|p| !p.is_empty()) {
                prefix = if prefix.is_empty() { part.to_string() } else { format!("{prefix}/{part}") };
                if !folders.contains(&prefix) {
                    folders.push(prefix.clone());
                }
            }
        }
        folders.sort();
        self.push_solution_level(&mut rows, &solution, "", &folders, 1);
        if solution.source == SolutionSource::Folder {
            self.push_loose_entries(&mut rows, &solution);
        }
        rows
    }

    /// In an opened folder, what no project covers: root files (config.yaml, README.md…)
    /// and folders without projects inside (docs/, scripts/…).
    fn push_loose_entries(&mut self, rows: &mut Vec<Row>, solution: &Arc<Solution>) {
        let project_dirs: Vec<PathBuf> = solution.projects.iter().map(|p| p.dir().to_path_buf()).collect();
        if project_dirs.iter().any(|d| d == &solution.root) {
            return; // a project at the root already lists everything
        }
        for entry in self.listing(&solution.root).iter() {
            let covered = if entry.is_dir { project_dirs.iter().any(|d| d.starts_with(&entry.path)) } else { solution.projects.iter().any(|p| p.path == entry.path) };
            if covered {
                continue;
            }
            let key = dir_key(&entry.path);
            let expanded = entry.is_dir && self.expanded.contains(&key);
            rows.push(Row { key, depth: 1, kind: if entry.is_dir { RowKind::Dir } else { RowKind::File }, label: entry.name.clone(), detail: String::new(), path: entry.path.clone(), expandable: entry.is_dir, expanded });
            if expanded {
                self.push_dir(rows, &entry.path, 2, None);
            }
        }
    }

    fn push_solution_level(&mut self, rows: &mut Vec<Row>, solution: &Arc<Solution>, parent: &str, folders: &[String], depth: usize) {
        for folder in folders.iter().filter(|f| match f.rsplit_once('/') {
            Some((head, _)) => head == parent,
            None => parent.is_empty(),
        }) {
            let key = format!("vf:{folder}");
            let expanded = self.expanded.contains(&key);
            let label = folder.rsplit('/').next().unwrap_or(folder).to_string();
            rows.push(Row { key, depth, kind: RowKind::VirtualFolder, label, detail: String::new(), path: solution.root.clone(), expandable: true, expanded });
            if expanded {
                self.push_solution_level(rows, solution, folder, folders, depth + 1);
            }
        }
        for (index, project) in solution.projects.iter().enumerate().filter(|(_, p)| p.solution_folder == parent) {
            let key = format!("proj:{}", project.path.display());
            let expanded = self.expanded.contains(&key);
            rows.push(Row { key, depth, kind: RowKind::Project(index), label: project.name.clone(), detail: String::new(), path: project.path.clone(), expandable: true, expanded });
            if expanded {
                self.push_dir(rows, project.dir(), depth + 1, Some(&project.path));
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui, th: &Theme, startup: Option<&Path>, modified: &HashSet<PathBuf>) -> Vec<ExplorerAction> {
        let mut actions = Vec::new();
        let rows = self.rows();
        let c = th.c;
        let solution = self.solution.clone();
        let row_height = widgets::dense(26.0);
        ui.spacing_mut().item_spacing.y = 0.0;

        // Two projects in one folder (a Python project with a package.json) list the same files:
        // the second copy of a row gets its own widget id.
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let occurrence: Vec<usize> = rows.iter().map(|r| {
            let count = seen.entry(r.key.as_str()).or_insert(0);
            *count += 1;
            *count
        }).collect();
        let mut area = egui::ScrollArea::vertical().id_salt("explorer").auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_selected) {
            if let Some(index) = rows.iter().position(|r| self.selected.as_deref() == Some(r.path.as_path()) && matches!(r.kind, RowKind::File)) {
                area = area.vertical_scroll_offset((index as f32 * row_height - ui.available_height() / 2.0).max(0.0));
            }
        }
        area.show_rows(ui, row_height, rows.len(), |ui, range| {
            for (row, occurrence) in rows[range.clone()].iter().zip(&occurrence[range]) {
                let selected = self.selected.as_deref() == Some(row.path.as_path()) && matches!(row.kind, RowKind::Dir | RowKind::File | RowKind::Project(_));
                let (rect, response) = widgets::row(ui, th, (&row.key, *occurrence), 26.0, selected);
                // Files and folders can be dragged to other applications, as in the file explorer.
                let response = response.interact(Sense::drag());
                if response.drag_started() {
                    let target = match row.kind {
                        RowKind::File | RowKind::Dir => Some(row.path.clone()),
                        RowKind::Project(_) => row.path.parent().map(Path::to_path_buf),
                        RowKind::Solution => solution.as_ref().map(|s| s.root.clone()),
                        RowKind::VirtualFolder | RowKind::Member { .. } => None,
                    };
                    if let Some(target) = target {
                        actions.push(ExplorerAction::DragOut(target));
                    }
                }
                let git_state = if matches!(row.kind, RowKind::File | RowKind::Dir) { self.vcs.get(&row.path).copied() } else { None };
                let fg = if selected { c.on_secondary_container } else { git_state.map(|s| super::git::state_color(th, s)).unwrap_or(c.on_surface) };
                let mut x = rect.left() + 10.0 + row.depth as f32 * 14.0;
                let mid = rect.center().y;
                let chevron = egui::Rect::from_min_max(pos2(x - 2.0, rect.top()), pos2(x + 16.0, rect.bottom()));
                if row.expandable {
                    let glyph = if row.expanded { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                    ui.painter().text(pos2(x + 7.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                }
                x += 18.0;

                let project: Option<&Project> = match (&row.kind, &solution) {
                    (RowKind::Project(index), Some(solution)) => solution.projects.get(*index),
                    _ => None,
                };
                let folder = |expanded: bool| if expanded { icons::FOLDER_OPEN } else { icons::FOLDER };
                let folder_name = row.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let glyph: Option<(&str, Color32)> = match &row.kind {
                    RowKind::Solution => Some((icons::ACCOUNT_TREE, c.primary)),
                    RowKind::VirtualFolder => Some((folder(row.expanded), c.tertiary)),
                    RowKind::Project(_) => Some((project.map(|p| project_icon(p.kind)).unwrap_or(icons::WIDGETS), c.primary)),
                    RowKind::Dir => Some((folder(row.expanded), super::fileicons::folder_color(&folder_name, Theme::alpha(c.on_surface_variant, 0.9)))),
                    RowKind::Member { kind, .. } => Some((super::shell::symbol_icon(*kind), super::structure::kind_color(th, *kind))),
                    // Coloured badge per kind of file, as in the VS Code icon themes.
                    RowKind::File => None,
                };
                match glyph {
                    Some((glyph, color)) => {
                        ui.painter().text(pos2(x + 9.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(17.0), if selected && matches!(row.kind, RowKind::Solution | RowKind::Project(_)) { fg } else { color });
                    }
                    None => super::fileicons::paint(ui.painter(), pos2(x + 9.0, mid), 16.0, &row.path, selected),
                }
                x += 24.0;

                // Trailing decorations: framework badge, startup marker, unsaved dot.
                let mut right = rect.right() - 12.0;
                if let Some(project) = project {
                    if startup == Some(project.path.as_path()) {
                        ui.painter().text(pos2(right - 7.0, mid), Align2::CENTER_CENTER, icons::PLAY_ARROW, widgets::icon_font(15.0), c.success);
                        right -= 20.0;
                    }
                    let badge = project.framework_display();
                    if !badge.is_empty() && rect.width() > 230.0 {
                        let short = badge.split(" · ").next().unwrap_or(&badge);
                        right -= widgets::paint_badge(ui, pos2(right, mid), short, c.surface_container_highest, c.on_surface_variant) + 6.0;
                    }
                    if project.load_error.is_some() {
                        ui.painter().text(pos2(right - 7.0, mid), Align2::CENTER_CENTER, icons::ERROR, widgets::icon_font(15.0), c.error);
                        right -= 20.0;
                    }
                } else if modified.contains(&row.path) {
                    ui.painter().circle_filled(pos2(right - 4.0, mid), 3.5, c.primary);
                    right -= 14.0;
                }

                let font = if matches!(row.kind, RowKind::Solution | RowKind::Project(_)) { widgets::label() } else { widgets::body() };
                let used = widgets::paint_text_clipped(ui, pos2(x, mid), right - x, &row.label, font, fg);
                if !row.detail.is_empty() && x + used < right - 12.0 {
                    widgets::paint_text_clipped(ui, pos2(x + used, mid), right - x - used, &row.detail, widgets::body(), c.outline);
                }

                let on_chevron = row.expandable && response.interact_pointer_pos().is_some_and(|p| chevron.contains(p));
                if response.clicked() {
                    match row.kind {
                        RowKind::File if on_chevron => {
                            if !self.expanded.remove(&row.key) {
                                self.expanded.insert(row.key.clone());
                            }
                        }
                        RowKind::File => {
                            self.selected = Some(row.path.clone());
                            if self.options.single_click {
                                actions.push(ExplorerAction::Open(row.path.clone()));
                            }
                        }
                        RowKind::Member { line, column, .. } => {
                            actions.push(ExplorerAction::OpenAt(row.path.clone(), line, column.saturating_sub(1), row.label.chars().count()));
                        }
                        _ => {
                            if matches!(row.kind, RowKind::Dir | RowKind::Project(_)) {
                                self.selected = Some(row.path.clone());
                            }
                            if !self.expanded.remove(&row.key) {
                                self.expanded.insert(row.key.clone());
                            }
                        }
                    }
                }
                if response.double_clicked() && (matches!(row.kind, RowKind::Project(_)) || (matches!(row.kind, RowKind::File) && !self.options.single_click && !on_chevron)) {
                    actions.push(ExplorerAction::Open(row.path.clone()));
                }

                let directory = match row.kind {
                    RowKind::Dir => Some(row.path.clone()),
                    RowKind::Member { .. } => None,
                    RowKind::File | RowKind::Project(_) => row.path.parent().map(Path::to_path_buf),
                    RowKind::Solution | RowKind::VirtualFolder => solution.as_ref().map(|s| s.root.clone()),
                };
                let response = match project.and_then(|p| p.load_error.clone()) {
                    Some(error) => response.on_hover_text(error),
                    None => response,
                };
                response.context_menu(|ui| {
                    ui.set_min_width(210.0);
                    let item = |ui: &mut Ui, glyph: &str, text: &str| -> bool { widgets::menu_item(ui, th, glyph, text, "", true) };
                    if let Some(directory) = &directory {
                        if item(ui, icons::CODE, "New C# class…") {
                            actions.push(ExplorerAction::NewClass(directory.clone()));
                        }
                        if item(ui, icons::NOTE_ADD, "New file…") {
                            actions.push(ExplorerAction::NewFile(directory.clone()));
                        }
                        if item(ui, icons::CREATE_NEW_FOLDER, "New folder…") {
                            actions.push(ExplorerAction::NewFolder(directory.clone()));
                        }
                        super::plugins_ui::explorer_file_templates(ui, th, directory);
                    }
                    match row.kind {
                        RowKind::Project(_) => {
                            ui.separator();
                            let mut build: Option<(BuildAction, BuildOptions)> = None;
                            for (glyph, text, action) in [
                                (icons::CONSTRUCTION, "Build", BuildAction::Build),
                                (icons::REFRESH, "Rebuild", BuildAction::Rebuild),
                                (icons::CLEANING_SERVICES, "Clean", BuildAction::Clean),
                            ] {
                                if item(ui, glyph, text) {
                                    build = Some((action, BuildOptions::default()));
                                }
                            }
                            // Rider's advanced build actions.
                            if project.is_some_and(|p| p.is_dotnet()) {
                                let icon = egui::RichText::new(icons::TUNE).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
                                ui.menu_button((icon, egui::RichText::new(crate::core::i18n::tr("Advanced build")).font(widgets::body())), |ui| {
                                    ui.set_min_width(300.0);
                                    for (glyph, text, action, options) in [
                                        (icons::CONSTRUCTION, "Build only this project", BuildAction::Build, BuildOptions::ONLY_PROJECT),
                                        (icons::REFRESH, "Rebuild only this project", BuildAction::Rebuild, BuildOptions::ONLY_PROJECT),
                                        (icons::CLEANING_SERVICES, "Clean only this project", BuildAction::Clean, BuildOptions::ONLY_PROJECT),
                                    ] {
                                        if item(ui, glyph, text) {
                                            build = Some((action, options));
                                        }
                                    }
                                    ui.separator();
                                    if item(ui, icons::SUBJECT, "Build with a detailed log") {
                                        build = Some((BuildAction::Build, BuildOptions::DETAILED));
                                    }
                                    if item(ui, icons::SYNC, "Restore again (force)") {
                                        build = Some((BuildAction::Restore, BuildOptions::FORCE));
                                    }
                                    ui.separator();
                                    if item(ui, icons::INVENTORY_2, "Pack (NuGet package)") {
                                        build = Some((BuildAction::Pack, BuildOptions::default()));
                                    }
                                    if item(ui, icons::ROCKET_LAUNCH, "Publish") {
                                        build = Some((BuildAction::Publish, BuildOptions::default()));
                                    }
                                });
                            }
                            if let Some((action, options)) = build {
                                actions.push(ExplorerAction::Build { project: Some(row.path.clone()), action, options });
                            }
                            if item(ui, icons::DOWNLOAD, "Install dependencies (restore)") {
                                actions.push(ExplorerAction::InstallDependencies(Some(row.path.clone())));
                            }
                            ui.separator();
                            if item(ui, icons::PLAY_ARROW, "Set as startup project") {
                                actions.push(ExplorerAction::SetStartup(row.path.clone()));
                            }
                            if item(ui, icons::PACKAGE_2, "Manage NuGet packages") {
                                actions.push(ExplorerAction::ManagePackages(row.path.clone()));
                            }
                            if project.is_some_and(|p| p.is_dotnet()) && item(ui, icons::HUB, "Manage references…") {
                                actions.push(ExplorerAction::ManageReferences(row.path.clone()));
                            }
                            if let Some(project) = project {
                                actions.extend(super::tech::project_menu(ui, th, project).into_iter().map(|a| ExplorerAction::Tech(row.path.clone(), a)));
                            }
                            let file = row.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                            if item(ui, icons::EDIT, &crate::core::i18n::trf("Edit {0}", &[&file])) {
                                actions.push(ExplorerAction::Open(row.path.clone()));
                            }
                            if project.is_some_and(|p| crate::core::unittest::framework(p).is_some()) && item(ui, icons::SCIENCE, "Run unit tests") {
                                actions.push(ExplorerAction::RunTests(Some(row.path.clone())));
                            }
                        }
                        RowKind::Solution | RowKind::VirtualFolder => {
                            ui.separator();
                            // The .sln / .slnx itself, in an editor tab.
                            if let Some(file) = solution.as_ref().filter(|s| matches!(row.kind, RowKind::Solution) && s.path.is_file()).map(|s| s.path.clone()) {
                                let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                                if item(ui, icons::EDIT, &crate::core::i18n::trf("Edit {0}", &[&name])) {
                                    actions.push(ExplorerAction::Open(file));
                                }
                            }
                            if matches!(row.kind, RowKind::Solution) {
                                for (glyph, text, action) in [
                                    (icons::CONSTRUCTION, "Build solution", BuildAction::Build),
                                    (icons::REFRESH, "Rebuild solution", BuildAction::Rebuild),
                                    (icons::CLEANING_SERVICES, "Clean solution", BuildAction::Clean),
                                ] {
                                    if item(ui, glyph, text) {
                                        actions.push(ExplorerAction::Build { project: None, action, options: BuildOptions::default() });
                                    }
                                }
                                if item(ui, icons::DOWNLOAD, "Install dependencies of all projects") {
                                    actions.push(ExplorerAction::InstallDependencies(None));
                                }
                                ui.separator();
                            }
                            if item(ui, icons::ADD, "Add new project…") {
                                actions.push(ExplorerAction::NewProject);
                            }
                            if matches!(row.kind, RowKind::Solution) && item(ui, icons::SCIENCE, "Run all unit tests") {
                                actions.push(ExplorerAction::RunTests(None));
                            }
                        }
                        RowKind::Member { line, column, .. } => {
                            if item(ui, icons::OPEN_IN_NEW, "Go to the declaration") {
                                actions.push(ExplorerAction::OpenAt(row.path.clone(), line, column.saturating_sub(1), row.label.chars().count()));
                            }
                            if item(ui, icons::CONTENT_COPY, "Copy name") {
                                ui.ctx().copy_text(row.label.clone());
                            }
                        }
                        // The solution's own folder (top of the folder view) is not renamed or
                        // deleted from here.
                        RowKind::Dir if row.key == FOLDER_ROOT => {}
                        RowKind::Dir | RowKind::File => {
                            ui.separator();
                            if item(ui, icons::EDIT, "Rename…") {
                                actions.push(ExplorerAction::Rename(row.path.clone()));
                            }
                            if item(ui, icons::DELETE, "Delete") {
                                actions.push(ExplorerAction::Delete(row.path.clone()));
                            }
                        }
                    }
                    ui.separator();
                    if !matches!(row.kind, RowKind::Member { .. }) {
                        super::plugins_ui::explorer_menu_tools(ui, th, &row.path);
                    }
                    if matches!(row.kind, RowKind::File) {
                        actions.extend(super::tech::file_menu(ui, th, &row.path).into_iter().map(|a| ExplorerAction::Tech(row.path.clone(), a)));
                        if Language::from_path(&row.path) == Language::Html && item(ui, icons::OPEN_IN_BROWSER, "Open preview in browser") {
                            actions.push(ExplorerAction::Preview(row.path.clone()));
                        }
                        if super::apidoc::documentable(&row.path) && item(ui, icons::LIBRARY_BOOKS, "Documentation") {
                            actions.push(ExplorerAction::Documentation(row.path.clone()));
                        }
                        if row.path.extension().is_some_and(|e| e == "proto") && item(ui, icons::SCHEMA, "Show in the Protobuf Explorer") {
                            actions.push(ExplorerAction::ProtoExplorer(row.path.clone()));
                        }
                        if item(ui, icons::LAUNCH, "Open with the default application") {
                            actions.push(ExplorerAction::OpenWith(row.path.clone(), false));
                        }
                        if cfg!(windows) && item(ui, icons::APPS, "Open with…") {
                            actions.push(ExplorerAction::OpenWith(row.path.clone(), true));
                        }
                    }
                    if item(ui, icons::FOLDER_OPEN, if cfg!(windows) { "Reveal in File Explorer" } else if cfg!(target_os = "macos") { "Reveal in Finder" } else { "Reveal in the file manager" }) {
                        actions.push(ExplorerAction::RevealInSystem(row.path.clone()));
                    }
                    if let Some(directory) = directory.as_ref().filter(|_| !matches!(row.kind, RowKind::File | RowKind::Member { .. })) {
                        if item(ui, icons::TERMINAL, "Open in terminal") {
                            actions.push(ExplorerAction::OpenInTerminal(directory.clone()));
                        }
                    }
                    if item(ui, icons::CONTENT_COPY, "Copy path") {
                        actions.push(ExplorerAction::CopyPath(row.path.clone()));
                    }
                });
            }
            let (rest, _) = ui.allocate_exact_size(vec2(ui.available_width(), 12.0), Sense::hover());
            let _ = rest;
        });
        actions
    }
}

/// Whether a file's types and members can be listed (source code).
fn has_members(path: &Path) -> bool {
    let language = Language::from_path(path);
    !language.is_data() && !matches!(language, Language::Plain | Language::Xml | Language::Markdown)
}

/// Text of a new C# file: a class in the namespace implied by the folder.
pub fn class_template(solution: Option<&Solution>, directory: &Path, name: &str) -> String {
    let namespace = solution
        .and_then(|s| s.project_for_file(&directory.join("x.cs")))
        .map(|project| {
            let mut parts = vec![project.name.clone()];
            if let Ok(relative) = directory.strip_prefix(project.dir()) {
                parts.extend(relative.components().map(|c| c.as_os_str().to_string_lossy().replace([' ', '-'], "_")));
            }
            parts.join(".")
        })
        .unwrap_or_else(|| "App".to_string());
    format!("namespace {namespace};\n\npublic class {name}\n{{\n}}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn a_folder_has_one_key_however_its_path_is_written() {
        assert_eq!(dir_key(Path::new("/work//Shop/./Services/")), dir_key(Path::new("/work/Shop/Services")));
        if cfg!(windows) {
            assert_eq!(dir_key(Path::new(r"c:\work/Shop\Services")), dir_key(Path::new(r"C:\Work\Shop\Services")));
        } else {
            assert_ne!(dir_key(Path::new("/work/shop")), dir_key(Path::new("/work/Shop")));
        }
    }

    #[test]
    fn tree_lists_solution_folders_projects_and_files_without_build_output() {
        let dir = TempDir::new();
        const CONSOLE: &str = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>"#;
        dir.file("src/App/App.csproj", CONSOLE);
        dir.file("src/App/Program.cs", "");
        dir.file("src/App/Services/Greeter.cs", "");
        dir.file("src/App/bin/Debug/App.dll", "");
        dir.file("src/App/obj/project.assets.json", "{}");
        let slnx = dir.file("Demo.slnx", r#"<Solution><Folder Name="/src/"><Project Path="src/App/App.csproj" /></Folder></Solution>"#);
        let solution = Arc::new(Solution::load(&slnx).unwrap());

        let mut explorer = Explorer::for_solution(&solution);
        let labels = |explorer: &mut Explorer| explorer.rows().iter().map(|r| format!("{}{}", "  ".repeat(r.depth), r.label)).collect::<Vec<_>>();
        assert_eq!(labels(&mut explorer), ["Solution 'Demo'", "  src", "    App", "      Services", "      Program.cs"]);

        explorer.reveal(&dir.0.join("src/App/Services/Greeter.cs"));
        assert_eq!(labels(&mut explorer), ["Solution 'Demo'", "  src", "    App", "      Services", "        Greeter.cs", "      Program.cs"]);

        // New files show up after a refresh.
        dir.file("src/App/Services/Clock.cs", "");
        explorer.refresh();
        assert!(labels(&mut explorer).contains(&"        Clock.cs".to_string()));

        assert_eq!(class_template(Some(&solution), &dir.0.join("src/App/Services"), "Clock"), "namespace App.Services;\n\npublic class Clock\n{\n}\n");

        // The folder view: the folders and files on disk, the solution file and the project
        // files among them, without the build output.
        explorer.options.folder_view = true;
        explorer.collapse_all();
        let root = dir.0.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(labels(&mut explorer), [root.clone(), "  src".into(), "  Demo.slnx".into()]);
        explorer.reveal(&dir.0.join("src/App/Services/Greeter.cs"));
        assert_eq!(
            labels(&mut explorer),
            [root.as_str(), "  src", "    App", "      Services", "        Clock.cs", "        Greeter.cs", "      App.csproj", "      Program.cs", "  Demo.slnx"]
        );
        let roots = explorer.rows().into_iter().filter(|r| r.key == FOLDER_ROOT).count();
        assert_eq!(roots, 1);
        assert!(ExplorerOptions::from_bits(ExplorerOptions { folder_view: true, ..ExplorerOptions::DEFAULT }.to_bits()).folder_view, "the view is remembered");
        assert!(!ExplorerOptions::from_bits(ExplorerOptions::DEFAULT.to_bits()).folder_view, "projects by default");
    }

    #[test]
    fn opened_folder_also_lists_what_no_project_covers() {
        let dir = TempDir::new();
        dir.file("api/Cargo.toml", "[package]\nname = \"api\"\nversion = \"0.1.0\"\n");
        dir.file("api/src/main.rs", "fn main() {}");
        dir.file("tools/web/package.json", r#"{"name":"web"}"#);
        dir.file("docs/guide.md", "");
        dir.file("config.yaml", "a: 1");
        let solution = Arc::new(Solution::load(&dir.0).unwrap());
        let mut explorer = Explorer::for_solution(&solution);
        let labels: Vec<String> = explorer.rows().iter().map(|r| format!("{}{}", "  ".repeat(r.depth), r.label)).collect();
        // tools/ holds a project, so it is not repeated as a loose folder.
        assert_eq!(&labels[1..], ["  api", "    src", "  web", "  docs", "  config.yaml"]);
    }
}
