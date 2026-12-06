//! The Database tool window, as in Rider, for SQLite files: the databases opened (from the
//! explorer, or found in the solution) with their tables and views, a page of rows of the
//! selected table (sortable, paged), its schema, and an SQL console with highlighting whose
//! results show in the same grid. Queries run on a worker thread.

use super::app::{App, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::i18n::{tr, trf};
use crate::core::sqlite::{self, Cell, ObjectKind, QueryResult, Schema};
use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Align2, CornerRadius, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

const PAGE: usize = 200;
const CONSOLE_LIMIT: usize = 1000;
const ROW_HEIGHT: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DbTab {
    #[default]
    Data,
    Schema,
    Console,
}

pub struct OpenDatabase {
    pub path: PathBuf,
    pub schema: Option<Result<Schema, String>>,
    pub expanded: bool,
}

#[derive(Default)]
pub struct DatabaseView {
    pub databases: Vec<OpenDatabase>,
    /// Databases found in the solution's folder, offered when none is open.
    pub found: Option<Vec<PathBuf>>,
    pub selected: Option<(PathBuf, String)>,
    pub tab: DbTab,
    pub page: Option<Result<QueryResult, String>>,
    pub offset: usize,
    pub order: Option<(String, bool)>,
    pub loading: bool,
    pub console: String,
    pub console_db: Option<PathBuf>,
    pub results: Option<Result<Vec<QueryResult>, String>>,
    pub result_index: usize,
    pub running: bool,
    /// The console may change the database (INSERT, UPDATE, DROP…).
    pub writable: bool,
    pub cell: Option<(usize, usize)>,
    generation: u64,
    /// PostgreSQL servers, next to the SQLite files (`super::dbservers`).
    pub servers: super::dbservers::ServersState,
}

impl App {
    /// Opens an SQLite file in the Database tool window (from the explorer or Open file).
    pub(super) fn open_database(&mut self, path: &Path) {
        if !self.database.databases.iter().any(|d| d.path == path) {
            self.database.databases.push(OpenDatabase { path: path.to_path_buf(), schema: None, expanded: true });
            self.load_database_schema(path);
        }
        self.database.console_db = Some(path.to_path_buf());
        self.show_tool(Tool::Database);
    }

    fn load_database_schema(&mut self, path: &Path) {
        if let Some(db) = self.database.databases.iter_mut().find(|d| d.path == path) {
            db.schema = None;
        }
        let path = path.to_path_buf();
        self.spawn(move |tx, _| {
            let result = sqlite::schema(&path);
            let _ = tx.send(Msg::DbSchema(path, result));
        });
    }

    pub(super) fn on_database_schema(&mut self, path: PathBuf, result: Result<Schema, String>) {
        let first_table = result.as_ref().ok().and_then(|s| s.tables.first()).map(|t| t.name.clone());
        if let Some(db) = self.database.databases.iter_mut().find(|d| d.path == path) {
            db.schema = Some(result);
        }
        // A database just opened shows its first table.
        if self.database.selected.is_none() {
            if let Some(table) = first_table {
                self.select_table(&path, &table);
            }
        }
    }

    fn select_table(&mut self, path: &Path, table: &str) {
        self.database.servers.active = None;
        let same = self.database.selected.as_ref().is_some_and(|(p, t)| p == path && t == table);
        if !same {
            self.database.selected = Some((path.to_path_buf(), table.to_string()));
            self.database.offset = 0;
            self.database.order = None;
            self.database.cell = None;
        }
        self.database.console_db = Some(path.to_path_buf());
        if self.database.tab == DbTab::Console {
            self.database.tab = DbTab::Data;
        }
        self.load_page();
    }

    fn load_page(&mut self) {
        let Some((path, table)) = self.database.selected.clone() else { return };
        self.database.generation += 1;
        self.database.loading = true;
        let (generation, offset, order) = (self.database.generation, self.database.offset, self.database.order.clone());
        self.spawn(move |tx, _| {
            let result = sqlite::table_page(&path, &table, offset, PAGE, order.as_ref().map(|(c, d)| (c.as_str(), *d)));
            let _ = tx.send(Msg::DbPage(generation, result));
        });
    }

    pub(super) fn on_database_page(&mut self, generation: u64, result: Result<QueryResult, String>) {
        if generation == self.database.generation {
            self.database.loading = false;
            self.database.page = Some(result);
        }
    }

    /// "Run in the database" from an SQL file: the console of the current database runs it.
    pub(super) fn run_sql_in_console(&mut self, sql: String) {
        self.show_tool(Tool::Database);
        if self.database.databases.is_empty() {
            self.toast("Open an SQLite database first (from the explorer, or + in the Database window).", Some(crate::core::build::Severity::Info));
            self.database.console = sql;
            self.database.tab = DbTab::Console;
            return;
        }
        self.database.console = sql;
        self.database.tab = DbTab::Console;
        self.run_console();
    }

    fn run_console(&mut self) {
        let Some(path) = self.database.console_db.clone().or_else(|| self.database.databases.first().map(|d| d.path.clone())) else { return };
        let script = self.database.console.clone();
        if script.trim().is_empty() {
            return;
        }
        self.database.generation += 1;
        self.database.running = true;
        self.database.cell = None;
        let (generation, writable) = (self.database.generation, self.database.writable);
        let changes = sqlite::split_statements(&script).iter().any(|s| sqlite::is_write(s));
        self.spawn(move |tx, _| {
            let result = sqlite::run_script(&path, &script, CONSOLE_LIMIT, writable);
            let _ = tx.send(Msg::DbScript { generation, path, changed: changes && writable, result });
        });
    }

    pub(super) fn on_database_script(&mut self, generation: u64, path: PathBuf, changed: bool, result: Result<Vec<QueryResult>, String>) {
        if generation != self.database.generation {
            return;
        }
        self.database.running = false;
        let ok = result.is_ok();
        let error = result.as_ref().err().cloned();
        self.database.result_index = result.as_ref().map(|r| r.iter().rposition(|q| !q.columns.is_empty()).unwrap_or(r.len().saturating_sub(1))).unwrap_or(0);
        self.database.results = Some(result);
        if ok && changed {
            // The schema or the rows may have changed.
            self.load_database_schema(&path);
            self.load_page();
        }
        if let Some(error) = error.filter(|e| e.contains("readonly") || e.contains("read-only")) {
            let _ = error;
            self.toast("The console is read-only: turn on \"Allow changes\" to modify the database.", Some(crate::core::build::Severity::Warning));
        }
    }

    /// Looks for SQLite files in the solution folder (once per solution).
    fn find_databases(&mut self) {
        let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else {
            self.database.found = Some(vec![]);
            return;
        };
        self.database.found = Some(vec![]);
        self.spawn(move |tx, _| {
            let mut found: Vec<PathBuf> = crate::core::index::source_files(&root).into_iter().filter(|p| sqlite::is_database(p)).take(50).collect();
            found.sort();
            let _ = tx.send(Msg::DbFound(found));
        });
    }

    // ------------------------------------------------------------------------------ UI

    pub(super) fn database_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        if self.database.found.is_none() {
            self.find_databases();
        }
        let full = ui.available_rect_before_wrap();
        let list_width = (full.width() * 0.26).clamp(170.0, 280.0);
        let list = Rect::from_min_size(full.min, vec2(list_width, full.height()));
        let content = Rect::from_min_max(pos2(list.right() + 1.0, full.top()), full.max);
        ui.painter().vline(list.right(), full.y_range(), Stroke::new(1.0, c.outline_variant));
        let mut action: Option<DbAction> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(list.shrink2(vec2(4.0, 4.0))), |ui| self.database_list(ui, &th, &mut action));
        ui.scope_builder(egui::UiBuilder::new().max_rect(content.shrink2(vec2(8.0, 4.0))).layout(Layout::top_down(Align::Min)), |ui| self.database_content(ui, &th, &mut action));
        ui.allocate_rect(full, Sense::hover());
        match action {
            Some(DbAction::Select(path, table)) => self.select_table(&path, &table),
            Some(DbAction::Open(path)) => self.open_database(&path),
            Some(DbAction::Close(path)) => {
                self.database.databases.retain(|d| d.path != path);
                if self.database.selected.as_ref().is_some_and(|(p, _)| *p == path) {
                    self.database.selected = None;
                    self.database.page = None;
                }
                if self.database.console_db.as_ref() == Some(&path) {
                    self.database.console_db = self.database.databases.first().map(|d| d.path.clone());
                }
            }
            Some(DbAction::Refresh(path)) => {
                self.load_database_schema(&path);
                self.load_page();
            }
            Some(DbAction::Browse) => {
                if let Some(path) = rfd::FileDialog::new().add_filter(tr("SQLite database"), &["db", "sqlite", "sqlite3", "db3", "s3db", "sl3", "sdb"]).add_filter(tr("All files"), &["*"]).pick_file() {
                    if sqlite::is_database(&path) {
                        self.open_database(&path);
                    } else {
                        self.toast(trf("{0} is not an SQLite database.", &[&path.display().to_string()]), Some(crate::core::build::Severity::Warning));
                    }
                }
            }
            Some(DbAction::Page(offset)) => {
                self.database.offset = offset;
                self.load_page();
            }
            Some(DbAction::Sort(column)) => {
                self.database.order = match self.database.order.take() {
                    Some((current, false)) if current == column => Some((column, true)),
                    Some((current, true)) if current == column => None,
                    _ => Some((column, false)),
                };
                self.database.offset = 0;
                self.load_page();
            }
            Some(DbAction::Run) => self.run_console(),
            Some(DbAction::Query(sql)) => {
                self.database.console = sql;
                self.database.tab = DbTab::Console;
                self.run_console();
            }
            None => {}
        }
        let _ = c;
    }

    fn database_list(&mut self, ui: &mut Ui, th: &Theme, action: &mut Option<DbAction>) {
        let c = th.c;
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            widgets::text(ui, "Databases", widgets::label(), c.on_surface_variant);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::icon_button(ui, th, icons::ADD, "Open an SQLite file…").clicked() {
                    *action = Some(DbAction::Browse);
                }
            });
        });
        egui::ScrollArea::vertical().id_salt("db-list").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.server_list(ui, th);
            if self.database.databases.is_empty() {
                ui.add_space(6.0);
                ui.add(egui::Label::new(egui::RichText::new(tr("Open a .db / .sqlite file from the explorer, or with +.")).font(widgets::small()).color(c.outline)).wrap());
                let found = self.database.found.clone().unwrap_or_default();
                if !found.is_empty() {
                    ui.add_space(8.0);
                    widgets::text(ui, "In the solution", widgets::small(), c.on_surface_variant);
                    let root = self.solution.as_ref().map(|s| s.root.clone());
                    for path in found {
                        let label = root.as_ref().and_then(|r| path.strip_prefix(r).ok()).map(|p| p.display().to_string()).unwrap_or_else(|| path.display().to_string());
                        let (rect, row) = widgets::row(ui, th, ("db-found", &path), 26.0, false);
                        widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(18.0, 18.0)), icons::DATABASE, 15.0, c.primary);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 30.0, rect.center().y), rect.width() - 36.0, &label, widgets::small(), c.on_surface);
                        if row.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            *action = Some(DbAction::Open(path.clone()));
                        }
                    }
                }
                return;
            }
            let selected = self.database.selected.clone();
            for db in &mut self.database.databases {
                let name = db.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let (rect, row) = widgets::row(ui, th, ("db", &db.path), 28.0, false);
                let chevron = if db.expanded { icons::EXPAND_MORE } else { icons::CHEVRON_RIGHT };
                widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 12.0, rect.center().y), vec2(16.0, 16.0)), chevron, 16.0, c.on_surface_variant);
                widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 30.0, rect.center().y), vec2(18.0, 18.0)), icons::DATABASE, 16.0, c.primary);
                widgets::paint_text_clipped(ui, pos2(rect.left() + 44.0, rect.center().y), rect.width() - 100.0, &name, widgets::label(), c.on_surface);
                let row = row.on_hover_text(db.path.display().to_string());
                if row.clicked() {
                    db.expanded = !db.expanded;
                }
                row.context_menu(|ui| {
                    if widgets::menu_item(ui, th, icons::REFRESH, "Refresh", "", true) {
                        *action = Some(DbAction::Refresh(db.path.clone()));
                    }
                    if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy path", "", true) {
                        ui.ctx().copy_text(db.path.display().to_string());
                    }
                    if widgets::menu_item(ui, th, icons::CLOSE, "Close", "", true) {
                        *action = Some(DbAction::Close(db.path.clone()));
                    }
                });
                if row.hovered() {
                    let close = Rect::from_center_size(pos2(rect.right() - 16.0, rect.center().y), vec2(20.0, 20.0));
                    widgets::paint_icon(ui, close, icons::CLOSE, 15.0, c.on_surface_variant);
                    if ui.input(|i| i.pointer.primary_clicked() && i.pointer.interact_pos().is_some_and(|p| close.contains(p))) {
                        *action = Some(DbAction::Close(db.path.clone()));
                    }
                }
                if !db.expanded {
                    continue;
                }
                match &db.schema {
                    None => {
                        ui.horizontal(|ui| {
                            ui.add_space(30.0);
                            widgets::progress(ui, th, None, 80.0);
                        });
                    }
                    Some(Err(error)) => {
                        ui.horizontal(|ui| {
                            ui.add_space(30.0);
                            ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
                        });
                    }
                    Some(Ok(schema)) => {
                        if schema.tables.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(30.0);
                                widgets::text(ui, "No table", widgets::small(), c.outline);
                            });
                        }
                        for table in &schema.tables {
                            let is_selected = selected.as_ref().is_some_and(|(p, t)| *p == db.path && *t == table.name);
                            let (rect, row) = widgets::row(ui, th, ("db-table", &db.path, &table.name), 24.0, is_selected);
                            let glyph = if table.kind == ObjectKind::View { icons::VISIBILITY } else { icons::TABLE };
                            widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 34.0, rect.center().y), vec2(16.0, 16.0)), glyph, 14.0, if table.kind == ObjectKind::View { c.tertiary } else { c.secondary });
                            let count = table.rows.map(format_count).unwrap_or_default();
                            let count_width = if count.is_empty() { 0.0 } else { widgets::text_width(ui, &count, &widgets::small()) + 8.0 };
                            widgets::paint_text_clipped(ui, pos2(rect.left() + 48.0, rect.center().y), rect.width() - 56.0 - count_width, &table.name, widgets::body(), c.on_surface);
                            if !count.is_empty() {
                                ui.painter().text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, &count, widgets::small(), c.outline);
                            }
                            let row = row.on_hover_cursor(egui::CursorIcon::PointingHand);
                            if row.clicked() {
                                *action = Some(DbAction::Select(db.path.clone(), table.name.clone()));
                            }
                            row.context_menu(|ui| {
                                let quoted = sqlite::quote(&table.name);
                                if widgets::menu_item(ui, th, icons::TABLE_ROWS, "Open data", "", true) {
                                    *action = Some(DbAction::Select(db.path.clone(), table.name.clone()));
                                }
                                if widgets::menu_item(ui, th, icons::TERMINAL, "Query in the console", "", true) {
                                    *action = Some(DbAction::Query(format!("SELECT * FROM {quoted} LIMIT 100;")));
                                }
                                if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy name", "", true) {
                                    ui.ctx().copy_text(table.name.clone());
                                }
                                if widgets::menu_item(ui, th, icons::CODE, "Copy CREATE statement", "", !table.sql.is_empty()) {
                                    ui.ctx().copy_text(format!("{};", table.sql));
                                }
                            });
                        }
                    }
                }
            }
        });
    }

    fn database_content(&mut self, ui: &mut Ui, th: &Theme, action: &mut Option<DbAction>) {
        let c = th.c;
        if self.server_content(ui, th) {
            return;
        }
        if self.database.databases.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                widgets::icon(ui, icons::DATABASE, 40.0, c.outline);
                widgets::text(ui, "No database open", widgets::title(), c.on_surface);
                widgets::text(ui, "SQLite files open here: their tables, rows and schema, and an SQL console.", widgets::small(), c.on_surface_variant);
                ui.add_space(8.0);
                if widgets::button(ui, th, Btn::Tonal, Some(icons::FOLDER_OPEN), "Open an SQLite file…").clicked() {
                    *action = Some(DbAction::Browse);
                }
            });
            return;
        }
        // Tabs: Data | Schema | Console.
        ui.horizontal(|ui| {
            let tabs = [(DbTab::Data, icons::TABLE_ROWS, "Data"), (DbTab::Schema, icons::SCHEMA, "Schema"), (DbTab::Console, icons::TERMINAL, "Console")];
            for (tab, glyph, label) in tabs {
                if widgets::tab(ui, th, Some(glyph), label, None, self.database.tab == tab).clicked() {
                    self.database.tab = tab;
                }
            }
            if let Some((_, table)) = &self.database.selected {
                if self.database.tab != DbTab::Console {
                    ui.add_space(8.0);
                    widgets::text(ui, table, egui::FontId::new(13.0, super::theme::medium()), c.on_surface);
                }
            }
        });
        ui.add_space(4.0);
        match self.database.tab {
            DbTab::Data => self.database_data(ui, th, action),
            DbTab::Schema => self.database_schema_view(ui, th),
            DbTab::Console => self.database_console(ui, th, action),
        }
    }

    fn selected_table(&self) -> Option<(&Schema, &sqlite::Table)> {
        let (path, name) = self.database.selected.as_ref()?;
        let db = self.database.databases.iter().find(|d| d.path == *path)?;
        let schema = db.schema.as_ref()?.as_ref().ok()?;
        Some((schema, schema.tables.iter().find(|t| t.name == *name)?))
    }

    fn database_data(&mut self, ui: &mut Ui, th: &Theme, action: &mut Option<DbAction>) {
        let c = th.c;
        if self.database.selected.is_none() {
            widgets::text(ui, "Select a table on the left.", widgets::small(), c.outline);
            return;
        }
        let total = self.selected_table().and_then(|(_, t)| t.rows);
        let path = self.database.selected.as_ref().map(|(p, _)| p.clone()).unwrap_or_default();
        // Pager.
        ui.horizontal(|ui| {
            let offset = self.database.offset;
            let shown = self.database.page.as_ref().and_then(|p| p.as_ref().ok()).map(|p| p.rows.len()).unwrap_or(0);
            let range = if shown == 0 { tr("No rows").to_string() } else { format!("{}–{}", offset + 1, offset + shown) };
            let range = match total {
                Some(t) => trf("{0} of {1}", &[&range, &format_count(t)]),
                None => range,
            };
            ui.add_enabled_ui(offset > 0, |ui| {
                if widgets::icon_button(ui, th, icons::FIRST_PAGE, "First page").clicked() {
                    *action = Some(DbAction::Page(0));
                }
                if widgets::icon_button(ui, th, icons::CHEVRON_LEFT, "Previous page").clicked() {
                    *action = Some(DbAction::Page(offset.saturating_sub(PAGE)));
                }
            });
            widgets::text(ui, range, widgets::small(), c.on_surface_variant);
            let more = self.database.page.as_ref().and_then(|p| p.as_ref().ok()).is_some_and(|p| p.truncated);
            ui.add_enabled_ui(more, |ui| {
                if widgets::icon_button(ui, th, icons::CHEVRON_RIGHT, "Next page").clicked() {
                    *action = Some(DbAction::Page(offset + PAGE));
                }
                if let Some(total) = total {
                    if widgets::icon_button(ui, th, icons::LAST_PAGE, "Last page").clicked() {
                        *action = Some(DbAction::Page((total as usize).saturating_sub(1) / PAGE * PAGE));
                    }
                }
            });
            if widgets::icon_button(ui, th, icons::REFRESH, "Reload").clicked() {
                *action = Some(DbAction::Refresh(path.clone()));
            }
            if self.database.loading {
                widgets::progress(ui, th, None, 60.0);
            }
        });
        let order = self.database.order.clone();
        match self.database.page.clone() {
            None => {}
            Some(Err(error)) => {
                ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::mono(12.0)).color(c.error)).wrap());
            }
            Some(Ok(page)) => {
                let selected = self.database.cell;
                if let Some(event) = result_grid(ui, th, &page, ("db-page", &path, self.database.offset), order.as_ref(), selected, true) {
                    match event {
                        GridEvent::Sort(column) => *action = Some(DbAction::Sort(column)),
                        GridEvent::Select(cell) => self.database.cell = Some(cell),
                    }
                }
            }
        }
    }

    fn database_schema_view(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let Some((schema, table)) = self.selected_table() else {
            widgets::text(ui, "Select a table on the left.", widgets::small(), c.outline);
            return;
        };
        let (schema, table) = (schema.clone(), table.clone());
        egui::ScrollArea::vertical().id_salt("db-schema").auto_shrink([false, false]).show(ui, |ui| {
            // Columns.
            let header = ["Column", "Type", "Key", "Null", "Default"];
            let widths = [0.28, 0.2, 0.2, 0.1, 0.22];
            let width = ui.available_width() - 8.0;
            let (rect, _) = ui.allocate_exact_size(vec2(width, 24.0), Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(6), c.surface_container_high);
            let mut x = rect.left() + 8.0;
            for (title, w) in header.iter().zip(widths) {
                ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, tr(title), widgets::label_small(), c.on_surface_variant);
                x += width * w;
            }
            for column in &table.columns {
                let (rect, _) = ui.allocate_exact_size(vec2(width, 24.0), Sense::hover());
                let reference = table.foreign_keys.iter().find(|(from, _, _)| *from == column.name).map(|(_, t, col)| format!("→ {t}.{col}"));
                let key = match (column.primary_key > 0, reference) {
                    (true, _) => "PRIMARY KEY".to_string(),
                    (false, Some(r)) => r,
                    _ => String::new(),
                };
                let cells = [column.name.clone(), column.declared_type.clone(), key, if column.not_null { "NOT NULL".into() } else { String::new() }, column.default.clone().unwrap_or_default()];
                let mut x = rect.left() + 8.0;
                for (index, (text, w)) in cells.iter().zip(widths).enumerate() {
                    let color = match index {
                        0 if column.primary_key > 0 => c.primary,
                        0 => c.on_surface,
                        1 => th.syntax(crate::core::syntax::Token::Type),
                        _ => c.on_surface_variant,
                    };
                    widgets::paint_text_clipped(ui, pos2(x, rect.center().y), width * w - 8.0, text, widgets::mono(12.0), color);
                    x += width * w;
                }
                ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.5)));
            }
            ui.add_space(10.0);
            let mut sql = format!("{};", table.sql);
            for (_, index) in &table.indexes {
                sql.push_str(&format!("\n{index};"));
            }
            for (_, trigger) in &table.triggers {
                sql.push_str(&format!("\n{trigger};"));
            }
            widgets::section(ui, th, "Definition");
            egui::Frame::NONE.fill(c.surface_container_lowest).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(sql_job(&sql, th, f32::INFINITY)).selectable(true));
            });
            ui.add_space(6.0);
            widgets::text(ui, format!("SQLite {} · {} · journal {}", schema.sqlite_version, crate::core::paths::format_size(schema.size), schema.journal_mode), widgets::small(), c.outline);
        });
    }

    fn database_console(&mut self, ui: &mut Ui, th: &Theme, action: &mut Option<DbAction>) {
        let c = th.c;
        // Which database, Run, Allow changes.
        ui.horizontal(|ui| {
            let current = self.database.console_db.clone().or_else(|| self.database.databases.first().map(|d| d.path.clone()));
            let name = current.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            egui::ComboBox::from_id_salt("db-console-target").width(170.0).selected_text(egui::RichText::new(name).font(widgets::small())).show_ui(ui, |ui| {
                for db in &self.database.databases {
                    let label = db.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    if ui.selectable_label(current.as_ref() == Some(&db.path), label).clicked() {
                        self.database.console_db = Some(db.path.clone());
                    }
                }
            });
            let run = ui.add_enabled_ui(!self.database.running, |ui| widgets::button(ui, th, Btn::Filled, Some(icons::PLAY_ARROW), "Run")).inner;
            if run.on_hover_text(tr("Run the statements (Ctrl+Enter)")).clicked() {
                *action = Some(DbAction::Run);
            }
            ui.add_space(6.0);
            widgets::switch(ui, th, &mut self.database.writable).on_hover_text(tr("Off: the console opens the database read-only, so nothing can be changed by mistake."));
            widgets::text(ui, "Allow changes", widgets::small(), c.on_surface_variant);
            if self.database.running {
                widgets::progress(ui, th, None, 60.0);
            }
        });
        ui.add_space(4.0);
        // The SQL, highlighted.
        let editor_height = (ui.available_height() * 0.38).clamp(70.0, 260.0);
        let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, wrap: f32| {
            let mut job = sql_job(text.as_str(), th, wrap);
            job.wrap.max_width = wrap;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let frame = egui::Frame::NONE.fill(c.surface_container_lowest).stroke(Stroke::new(1.0, c.outline_variant)).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::same(6));
        frame.show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("db-console-editor").max_height(editor_height).min_scrolled_height(editor_height).show(ui, |ui| {
                let edit = egui::TextEdit::multiline(&mut self.database.console)
                    .id_salt("db-console")
                    .font(widgets::mono(th.editor_font_size))
                    .hint_text(tr("SELECT * FROM … ;   Ctrl+Enter runs"))
                    .desired_width(f32::INFINITY)
                    .desired_rows(5)
                    .frame(egui::Frame::NONE)
                    .lock_focus(true)
                    .layouter(&mut layouter);
                let response = ui.add(edit);
                if response.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)) {
                    *action = Some(DbAction::Run);
                }
            });
        });
        ui.add_space(6.0);
        // Results.
        match self.database.results.clone() {
            None => {
                widgets::text(ui, "Results of the statements show here.", widgets::small(), c.outline);
            }
            Some(Err(error)) => {
                egui::Frame::NONE.fill(Theme::alpha(c.error, 0.1)).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::ERROR, 16.0, c.error);
                        ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::mono(12.0)).color(c.on_surface)).wrap());
                    });
                });
            }
            Some(Ok(results)) => {
                if results.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        for (index, result) in results.iter().enumerate() {
                            let label = if result.columns.is_empty() { trf("{0} · {1} changed", &[&(index + 1).to_string(), &result.changes.to_string()]) } else { trf("{0} · {1} rows", &[&(index + 1).to_string(), &result.rows.len().to_string()]) };
                            if widgets::chip(ui, th, None, &label, self.database.result_index == index).on_hover_text(&result.sql).clicked() {
                                self.database.result_index = index;
                                self.database.cell = None;
                            }
                        }
                    });
                }
                let index = self.database.result_index.min(results.len().saturating_sub(1));
                if let Some(result) = results.get(index) {
                    widgets::text(ui, result.summary(), widgets::small(), c.on_surface_variant);
                    if !result.columns.is_empty() {
                        let selected = self.database.cell;
                        if let Some(GridEvent::Select(cell)) = result_grid(ui, th, result, ("db-console-result", index, self.database.generation), None, selected, false) {
                            self.database.cell = Some(cell);
                        }
                    }
                }
            }
        }
    }
}

enum DbAction {
    Select(PathBuf, String),
    Open(PathBuf),
    Close(PathBuf),
    Refresh(PathBuf),
    Browse,
    Page(usize),
    Sort(String),
    Run,
    Query(String),
}

pub(super) enum GridEvent {
    Sort(String),
    Select((usize, usize)),
}

/// 12345 → "12,345".
fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// SQL coloured with the editor's theme.
pub(super) fn sql_job(text: &str, th: &Theme, wrap: f32) -> LayoutJob {
    let base = TextFormat { font_id: widgets::mono(th.editor_font_size), color: th.c.on_surface, ..Default::default() };
    let mut job = LayoutJob::default();
    let mut last = 0;
    for (range, token) in crate::core::syntax::sql_tokens(text) {
        if range.start > last {
            job.append(&text[last..range.start], 0.0, base.clone());
        }
        job.append(&text[range.clone()], 0.0, TextFormat { color: th.syntax(token), ..base.clone() });
        last = range.end;
    }
    if last < text.len() {
        job.append(&text[last..], 0.0, base);
    }
    job.wrap.max_width = wrap;
    job
}

/// A grid of rows: a header (click to sort when `sortable`), virtualized rows, the selected
/// cell's full value below with a copy button, and a context menu to copy values or rows.
pub(super) fn result_grid(ui: &mut Ui, th: &Theme, result: &QueryResult, id: impl std::hash::Hash + std::fmt::Debug, order: Option<&(String, bool)>, selected: Option<(usize, usize)>, sortable: bool) -> Option<GridEvent> {
    let c = th.c;
    let mut event = None;
    let font = widgets::mono(12.0);
    // Column widths from the header and the first rows.
    let char_width = widgets::text_width(ui, "0", &font).max(6.0);
    let widths: Vec<f32> = (0..result.columns.len())
        .map(|col| {
            let longest = result.rows.iter().take(100).map(|r| r.get(col).map(|v| v.display().chars().count()).unwrap_or(0)).max().unwrap_or(0).max(result.columns[col].chars().count() + 2);
            (longest as f32 * char_width + 20.0).clamp(60.0, 360.0)
        })
        .collect();
    let index_width = (result.rows.len().max(1).to_string().len() as f32 * char_width + 16.0).max(34.0);
    let total_width: f32 = index_width + widths.iter().sum::<f32>();
    let detail_height = if selected.is_some() { 30.0 } else { 0.0 };
    let height = (ui.available_height() - detail_height - 4.0).max(60.0);
    let id = ui.scope_id().with(id);

    egui::ScrollArea::horizontal().id_salt(id.with("h")).max_height(height).auto_shrink([false, true]).show(ui, |ui| {
        ui.set_min_width(total_width);
        ui.spacing_mut().item_spacing.y = 0.0;
        // Header.
        let (header, _) = ui.allocate_exact_size(vec2(total_width, ROW_HEIGHT + 2.0), Sense::hover());
        ui.painter().rect_filled(header, CornerRadius::same(4), c.surface_container_high);
        let mut x = header.left() + index_width;
        for (col, name) in result.columns.iter().enumerate() {
            let cell = Rect::from_min_size(pos2(x, header.top()), vec2(widths[col], header.height()));
            let response = ui.interact(cell, id.with(("header", col)), if sortable { Sense::click() } else { Sense::hover() });
            if sortable && response.hovered() {
                ui.painter().rect_filled(cell, 0.0, Theme::alpha(c.on_surface, 0.06));
            }
            let arrow = order.filter(|(o, _)| o == name).map(|(_, descending)| if *descending { icons::ARROW_DOWNWARD } else { icons::ARROW_UPWARD });
            let text_width = cell.width() - 14.0 - if arrow.is_some() { 16.0 } else { 0.0 };
            widgets::paint_text_clipped(ui, pos2(cell.left() + 8.0, cell.center().y), text_width, name, egui::FontId::new(12.0, super::theme::medium()), c.on_surface);
            if let Some(arrow) = arrow {
                widgets::paint_icon(ui, Rect::from_center_size(pos2(cell.right() - 12.0, cell.center().y), vec2(14.0, 14.0)), arrow, 13.0, c.primary);
            }
            ui.painter().vline(cell.right(), cell.y_range(), Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.6)));
            if sortable && response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Sort (click again: descending, then unsorted)")).clicked() {
                event = Some(GridEvent::Sort(name.clone()));
            }
            x += widths[col];
        }
        // Rows.
        egui::ScrollArea::vertical().id_salt(id.with("v")).auto_shrink([false, false]).max_height(height - ROW_HEIGHT - 2.0).show_rows(ui, ROW_HEIGHT, result.rows.len(), |ui, range| {
            for index in range {
                let row = &result.rows[index];
                let (rect, _) = ui.allocate_exact_size(vec2(total_width, ROW_HEIGHT), Sense::hover());
                if index % 2 == 1 {
                    ui.painter().rect_filled(rect, 0.0, Theme::alpha(c.on_surface, 0.025));
                }
                ui.painter().text(pos2(rect.left() + index_width - 8.0, rect.center().y), Align2::RIGHT_CENTER, (index + 1).to_string(), widgets::small(), c.outline);
                let mut x = rect.left() + index_width;
                for (col, value) in row.iter().enumerate() {
                    let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(widths[col], rect.height()));
                    let response = ui.interact(cell, id.with(("cell", index, col)), Sense::click());
                    let is_selected = selected == Some((index, col));
                    if is_selected {
                        ui.painter().rect(cell.shrink(1.0), CornerRadius::same(3), Theme::alpha(c.primary, 0.16), Stroke::new(1.0, c.primary), egui::StrokeKind::Inside);
                    } else if response.hovered() {
                        ui.painter().rect_filled(cell, 0.0, Theme::alpha(c.on_surface, 0.05));
                    }
                    let (text, color) = match value {
                        Cell::Null => ("NULL".to_string(), c.outline),
                        Cell::Blob(_) => (value.display(), c.tertiary),
                        Cell::Integer(_) | Cell::Real(_) => (value.display(), th.syntax(crate::core::syntax::Token::Number)),
                        Cell::Text(_) => (value.display(), c.on_surface),
                    };
                    if value.is_number() {
                        let galley_width = widgets::text_width(ui, &text, &font).min(cell.width() - 12.0);
                        widgets::paint_text_clipped(ui, pos2(cell.right() - 8.0 - galley_width, cell.center().y), cell.width() - 12.0, &text, font.clone(), color);
                    } else {
                        widgets::paint_text_clipped(ui, pos2(cell.left() + 8.0, cell.center().y), cell.width() - 14.0, &text, if matches!(value, Cell::Null) { egui::FontId::new(11.5, egui::FontFamily::Proportional) } else { font.clone() }, color);
                    }
                    ui.painter().vline(cell.right(), cell.y_range(), Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.35)));
                    if response.clicked() || response.secondary_clicked() {
                        event = Some(GridEvent::Select((index, col)));
                    }
                    response.context_menu(|ui| {
                        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy value", "", true) {
                            ui.ctx().copy_text(value.copy_text());
                        }
                        if widgets::menu_item(ui, th, icons::TABLE_ROWS, "Copy row (tab-separated)", "", true) {
                            ui.ctx().copy_text(row.iter().map(Cell::copy_text).collect::<Vec<_>>().join("\t"));
                        }
                        if widgets::menu_item(ui, th, icons::DATA_OBJECT, "Copy row as JSON", "", true) {
                            ui.ctx().copy_text(row_json(&result.columns, row));
                        }
                        if widgets::menu_item(ui, th, icons::TABLE, "Copy all rows (tab-separated)", "", true) {
                            let mut text = result.columns.join("\t");
                            for row in &result.rows {
                                text.push('\n');
                                text.push_str(&row.iter().map(Cell::copy_text).collect::<Vec<_>>().join("\t"));
                            }
                            ui.ctx().copy_text(text);
                        }
                    });
                    x += widths[col];
                }
            }
        });
    });
    // The selected value in full.
    if let Some((row, col)) = selected {
        if let (Some(value), Some(column)) = (result.rows.get(row).and_then(|r| r.get(col)), result.columns.get(col)) {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                widgets::text(ui, format!("{column}:"), widgets::label_small(), c.on_surface_variant);
                let text = value.copy_text();
                let shown: String = text.chars().take(400).collect();
                widgets::paint_text_clipped(ui, ui.cursor().left_center() + vec2(0.0, 0.0), ui.available_width() - 40.0, &shown.replace('\n', " ⏎ "), widgets::mono(12.0), if matches!(value, Cell::Null) { c.outline } else { c.on_surface });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::icon_button(ui, th, icons::CONTENT_COPY, "Copy the value").clicked() {
                        ui.ctx().copy_text(text.clone());
                    }
                });
            });
        }
    }
    event
}

fn row_json(columns: &[String], row: &[Cell]) -> String {
    let mut map = serde_json::Map::new();
    for (name, value) in columns.iter().zip(row) {
        let json = match value {
            Cell::Null => serde_json::Value::Null,
            Cell::Integer(v) => serde_json::json!(v),
            Cell::Real(v) => serde_json::json!(v),
            Cell::Text(t) => serde_json::Value::String(t.clone()),
            Cell::Blob(_) => serde_json::Value::String(value.copy_text()),
        };
        map.insert(name.clone(), json);
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap_or_default()
}
