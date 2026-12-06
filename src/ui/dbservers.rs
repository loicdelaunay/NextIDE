//! Database servers in the Database window (PostgreSQL), next to the SQLite files: the
//! connections of the solution (saved without their password, which is kept for the session
//! only), connection strings found in appsettings*.json, the schema tree, pages of a table's
//! rows (sort, filter), and a console whose query can be cancelled and whose results export
//! to CSV. Every server call runs on a worker thread.

use super::app::App;
use super::icons;
use super::tech;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::db::keys;
use crate::core::dbserver::{self, Canceller, Connection, Engine, Found, ServerSchema, SslMode};
use crate::core::i18n::{tr, trf};
use crate::core::sqlite::QueryResult;
use egui::{Align, Align2, CornerRadius, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

const PAGE: usize = 200;
const CONSOLE_LIMIT: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServerTab {
    #[default]
    Data,
    Schema,
    Console,
}

pub struct ConnectionDialog {
    pub connection: Connection,
    pub editing: bool,
    pub test: Option<Result<String, String>>,
    pub testing: bool,
}

#[derive(Default)]
pub struct ServersState {
    pub connections: Vec<Connection>,
    /// The solution they were read for.
    pub loaded_for: Option<PathBuf>,
    /// Passwords typed this session, by connection id.
    pub passwords: HashMap<String, String>,
    pub schemas: HashMap<String, Result<ServerSchema, String>>,
    pub loading: HashSet<String>,
    pub expanded: HashSet<String>,
    /// The connection, schema and table shown on the right (a server is shown at all).
    pub active: Option<(String, String, String)>,
    pub tab: ServerTab,
    pub page: Option<Result<QueryResult, String>>,
    pub count: Option<u64>,
    pub offset: usize,
    pub order: Option<(String, bool)>,
    pub filter: String,
    pub applied_filter: String,
    pub page_loading: bool,
    pub cell: Option<(usize, usize)>,
    pub console: String,
    pub console_connection: Option<String>,
    pub results: Option<Result<Vec<QueryResult>, String>>,
    pub result_index: usize,
    pub running: Option<Canceller>,
    pub dialog: Option<ConnectionDialog>,
    /// Connection strings of appsettings*.json: (file, name, what it is), and chosen.
    pub found: Option<Vec<(PathBuf, String, Found, bool)>>,
    generation: u64,
}

impl App {
    fn servers_key(&self) -> Option<String> {
        self.solution.as_ref().map(|s| format!("{}{}", keys::DB_CONNECTIONS_PREFIX, s.path.to_string_lossy()))
    }

    /// Reads the solution's connections the first time the window shows them.
    fn servers_load(&mut self) {
        let solution = self.solution.as_ref().map(|s| s.path.clone());
        if self.database.servers.loaded_for == solution {
            return;
        }
        self.database.servers.loaded_for = solution;
        self.database.servers.connections = self.servers_key().and_then(|k| self.db.setting(&k)).map(|json| dbserver::load_connections(&json)).unwrap_or_default();
        self.database.servers.schemas.clear();
        self.database.servers.active = None;
    }

    fn servers_save(&mut self) {
        if let Some(key) = self.servers_key() {
            self.db.set_setting(&key, &dbserver::save_connections(&self.database.servers.connections));
        }
    }

    /// The connection with this session's password.
    fn connection(&self, id: &str) -> Option<Connection> {
        let mut connection = self.database.servers.connections.iter().find(|c| c.id == id)?.clone();
        connection.password = self.database.servers.passwords.get(id).cloned().unwrap_or_default();
        Some(connection)
    }

    fn server_load_schema(&mut self, id: &str) {
        let Some(connection) = self.connection(id) else { return };
        let state = &mut self.database.servers;
        if !state.loading.insert(id.to_string()) {
            return;
        }
        state.schemas.remove(id);
        let id = id.to_string();
        self.spawn(move |tx, _| {
            let result = dbserver::connect(&connection).and_then(|mut client| client.schema());
            tech::send(tx, move |app| {
                app.database.servers.loading.remove(&id);
                app.database.servers.schemas.insert(id, result);
            });
        });
    }

    fn server_select(&mut self, id: &str, schema: &str, table: &str) {
        let state = &mut self.database.servers;
        let same = state.active.as_ref().is_some_and(|(c, s, t)| c == id && s == schema && t == table);
        if !same {
            state.offset = 0;
            state.order = None;
            state.filter.clear();
            state.applied_filter.clear();
            state.cell = None;
            state.count = None;
        }
        state.active = Some((id.to_string(), schema.to_string(), table.to_string()));
        state.console_connection = Some(id.to_string());
        if state.tab == ServerTab::Console {
            state.tab = ServerTab::Data;
        }
        // The SQLite side steps back.
        self.database.selected = None;
        self.server_load_page();
    }

    fn server_load_page(&mut self) {
        let Some((id, schema, table)) = self.database.servers.active.clone() else { return };
        if table.is_empty() {
            return;
        }
        let Some(connection) = self.connection(&id) else { return };
        let state = &mut self.database.servers;
        state.generation += 1;
        state.page_loading = true;
        let (generation, offset, order, filter) = (state.generation, state.offset, state.order.clone(), state.applied_filter.clone());
        let need_count = state.count.is_none();
        self.spawn(move |tx, _| {
            let result = dbserver::connect(&connection).and_then(|mut client| {
                let page = client.page(&schema, &table, &filter, order.as_ref().map(|(c, d)| (c.as_str(), *d)), offset, PAGE)?;
                let count = if need_count { client.count(&schema, &table, &filter).ok() } else { None };
                Ok((page, count))
            });
            tech::send(tx, move |app| {
                let state = &mut app.database.servers;
                if state.generation != generation {
                    return;
                }
                state.page_loading = false;
                match result {
                    Ok((page, count)) => {
                        state.page = Some(Ok(page));
                        if count.is_some() {
                            state.count = count;
                        }
                    }
                    Err(error) => state.page = Some(Err(error)),
                }
            });
        });
    }

    fn server_run_console(&mut self) {
        let Some(id) = self.database.servers.console_connection.clone().or_else(|| self.database.servers.connections.first().map(|c| c.id.clone())) else { return };
        let Some(connection) = self.connection(&id) else { return };
        let script = self.database.servers.console.clone();
        if script.trim().is_empty() || self.database.servers.running.is_some() {
            return;
        }
        let canceller = Canceller::default();
        let state = &mut self.database.servers;
        state.running = Some(canceller.clone());
        state.cell = None;
        state.generation += 1;
        let generation = state.generation;
        self.spawn(move |tx, _| {
            let result = dbserver::connect(&connection).and_then(|mut client| client.run_script(&script, CONSOLE_LIMIT, &canceller));
            tech::send(tx, move |app| {
                let state = &mut app.database.servers;
                state.running = None;
                if state.generation != generation {
                    return;
                }
                state.result_index = result.as_ref().map(|r| r.iter().rposition(|q| !q.columns.is_empty()).unwrap_or(r.len().saturating_sub(1))).unwrap_or(0);
                let changed = result.as_ref().is_ok_and(|r| r.iter().any(|q| q.columns.is_empty()));
                state.results = Some(result);
                if changed {
                    app.server_load_schema(&id);
                }
            });
        });
    }

    /// appsettings*.json of the solution: the connection strings, to add as connections.
    fn server_scan_appsettings(&mut self) {
        let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else { return };
        self.spawn(move |tx, _| {
            let found: Vec<(PathBuf, String, Found, bool)> = dbserver::appsettings_connection_strings(&root)
                .into_iter()
                .map(|(file, name, text)| {
                    let base = file.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                    let what = dbserver::read_connection_string(&name, &text, &base);
                    let chosen = matches!(what, Found::Server(_) | Found::Sqlite(_));
                    (file, name, what, chosen)
                })
                .collect();
            tech::send(tx, move |app| app.database.servers.found = Some(found));
        });
    }

    // ------------------------------------------------------------------- left list

    /// The Servers section at the top of the Database window's list.
    pub(super) fn server_list(&mut self, ui: &mut Ui, th: &Theme) {
        self.servers_load();
        let c = th.c;
        let mut new = false;
        let mut scan = false;
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            widgets::text(ui, "Servers", widgets::label_small(), c.on_surface_variant);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::icon_button(ui, th, icons::ADD, "New connection (PostgreSQL)…").clicked() {
                    new = true;
                }
                if self.solution.is_some() && widgets::icon_button(ui, th, icons::MANAGE_SEARCH, "Add from appsettings*.json…").clicked() {
                    scan = true;
                }
            });
        });
        if new {
            self.database.servers.dialog = Some(ConnectionDialog { connection: Connection::new(Engine::Postgres), editing: false, test: None, testing: false });
        }
        if scan {
            self.server_scan_appsettings();
        }
        let connections = self.database.servers.connections.clone();
        if connections.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                widgets::text(ui, "No server yet (+, or from appsettings).", widgets::small(), c.outline);
            });
        }
        let mut select: Option<(String, String, String)> = None;
        let mut toggle: Option<String> = None;
        let mut refresh: Option<String> = None;
        let mut edit: Option<String> = None;
        let mut remove: Option<String> = None;
        let mut console: Option<(String, String)> = None;
        for connection in &connections {
            let open = self.database.servers.expanded.contains(&connection.id);
            let (rect, row) = widgets::row(ui, th, ("db-server", &connection.id), 28.0, false);
            widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 12.0, rect.center().y), vec2(16.0, 16.0)), if open { icons::EXPAND_MORE } else { icons::CHEVRON_RIGHT }, 16.0, c.on_surface_variant);
            widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 30.0, rect.center().y), vec2(18.0, 18.0)), icons::DNS, 16.0, c.tertiary);
            widgets::paint_text_clipped(ui, pos2(rect.left() + 44.0, rect.center().y), rect.width() - 52.0, &connection.title(), widgets::label(), c.on_surface);
            let row = row.on_hover_text(format!("{} {}@{}:{}/{}", connection.engine.label(), connection.user, connection.host, connection.port, connection.database));
            if row.clicked() {
                toggle = Some(connection.id.clone());
            }
            row.context_menu(|ui| {
                if widgets::menu_item(ui, th, icons::REFRESH, "Refresh", "", true) {
                    refresh = Some(connection.id.clone());
                }
                if widgets::menu_item(ui, th, icons::TERMINAL, "Open a console", "", true) {
                    console = Some((connection.id.clone(), String::new()));
                }
                if widgets::menu_item(ui, th, icons::EDIT, "Edit the connection…", "", true) {
                    edit = Some(connection.id.clone());
                }
                if widgets::menu_item(ui, th, icons::DELETE, "Remove", "", true) {
                    remove = Some(connection.id.clone());
                }
            });
            if !open {
                continue;
            }
            match self.database.servers.schemas.get(&connection.id) {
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
                    if error.to_lowercase().contains("password") {
                        ui.horizontal(|ui| {
                            ui.add_space(26.0);
                            if widgets::button(ui, th, Btn::Text, Some(icons::KEY), "Enter the password…").clicked() {
                                edit = Some(connection.id.clone());
                            }
                        });
                    }
                }
                Some(Ok(schema)) => {
                    for name in &schema.schemas {
                        let key = format!("{}/{name}", connection.id);
                        let schema_open = self.database.servers.expanded.contains(&key) || (schema.schemas.len() == 1);
                        let tables: Vec<&dbserver::ServerTable> = schema.tables_of(name).collect();
                        let (rect, row) = widgets::row(ui, th, ("db-schema-node", &key), 24.0, false);
                        widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 28.0, rect.center().y), vec2(14.0, 14.0)), if schema_open { icons::EXPAND_MORE } else { icons::CHEVRON_RIGHT }, 14.0, c.on_surface_variant);
                        widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 44.0, rect.center().y), vec2(16.0, 16.0)), icons::FOLDER, 14.0, c.secondary);
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 56.0, rect.center().y), rect.width() - 90.0, name, widgets::body(), c.on_surface);
                        ui.painter().text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, tables.len().to_string(), widgets::small(), c.outline);
                        if row.clicked() {
                            toggle = Some(key.clone());
                        }
                        if !schema_open {
                            continue;
                        }
                        for table in tables {
                            let selected = self.database.servers.active.as_ref().is_some_and(|(cid, s, t)| *cid == connection.id && s == name && *t == table.name);
                            let (rect, row) = widgets::row(ui, th, ("db-server-table", &key, &table.name), 24.0, selected);
                            let glyph = if table.view { icons::VISIBILITY } else { icons::TABLE };
                            widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 50.0, rect.center().y), vec2(16.0, 16.0)), glyph, 14.0, if table.view { c.tertiary } else { c.secondary });
                            widgets::paint_text_clipped(ui, pos2(rect.left() + 64.0, rect.center().y), rect.width() - 70.0, &table.name, widgets::body(), c.on_surface);
                            let row = row.on_hover_cursor(egui::CursorIcon::PointingHand);
                            if row.clicked() {
                                select = Some((connection.id.clone(), name.clone(), table.name.clone()));
                            }
                            row.context_menu(|ui| {
                                if widgets::menu_item(ui, th, icons::TABLE_ROWS, "Open data", "", true) {
                                    select = Some((connection.id.clone(), name.clone(), table.name.clone()));
                                }
                                if widgets::menu_item(ui, th, icons::TERMINAL, "Query in the console", "", true) {
                                    console = Some((connection.id.clone(), format!("SELECT * FROM {} LIMIT 100;", dbserver::qualified(name, &table.name))));
                                }
                                if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy the name", "", true) {
                                    ui.ctx().copy_text(dbserver::qualified(name, &table.name));
                                }
                            });
                        }
                    }
                }
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            widgets::text(ui, "SQLite", widgets::label_small(), c.on_surface_variant);
        });
        if let Some(key) = toggle {
            let state = &mut self.database.servers;
            if !state.expanded.remove(&key) {
                state.expanded.insert(key.clone());
                if !key.contains('/') && !state.schemas.contains_key(&key) {
                    self.server_load_schema(&key);
                }
            }
        }
        if let Some(id) = refresh {
            self.server_load_schema(&id);
            if self.database.servers.active.as_ref().is_some_and(|(c, _, _)| *c == id) {
                self.server_load_page();
            }
        }
        if let Some(id) = edit {
            if let Some(connection) = self.connection(&id) {
                self.database.servers.dialog = Some(ConnectionDialog { connection, editing: true, test: None, testing: false });
            }
        }
        if let Some(id) = remove {
            self.database.servers.connections.retain(|c| c.id != id);
            self.database.servers.schemas.remove(&id);
            if self.database.servers.active.as_ref().is_some_and(|(c, _, _)| *c == id) {
                self.database.servers.active = None;
            }
            self.servers_save();
        }
        if let Some((id, schema, table)) = select {
            self.server_select(&id, &schema, &table);
        }
        if let Some((id, sql)) = console {
            let state = &mut self.database.servers;
            state.active = Some((id.clone(), String::new(), String::new()));
            state.console_connection = Some(id);
            state.tab = ServerTab::Console;
            if !sql.is_empty() {
                state.console = sql;
                self.server_run_console();
            }
            self.database.selected = None;
        }
    }

    // -------------------------------------------------------------------- content

    /// The right side when a server is shown; false when the SQLite side is.
    pub(super) fn server_content(&mut self, ui: &mut Ui, th: &Theme) -> bool {
        let Some((id, schema_name, table)) = self.database.servers.active.clone() else { return false };
        let c = th.c;
        ui.horizontal(|ui| {
            for (tab, glyph, label) in [(ServerTab::Data, icons::TABLE_ROWS, "Data"), (ServerTab::Schema, icons::SCHEMA, "Schema"), (ServerTab::Console, icons::TERMINAL, "Console")] {
                if widgets::tab(ui, th, Some(glyph), label, None, self.database.servers.tab == tab).clicked() {
                    self.database.servers.tab = tab;
                }
            }
            if !table.is_empty() && self.database.servers.tab != ServerTab::Console {
                ui.add_space(8.0);
                widgets::text(ui, format!("{schema_name}.{table}"), egui::FontId::new(13.0, super::theme::medium()), c.on_surface);
            }
        });
        ui.add_space(4.0);
        match self.database.servers.tab {
            ServerTab::Data if table.is_empty() => {
                widgets::text(ui, "Select a table on the left.", widgets::small(), c.outline);
            }
            ServerTab::Data => self.server_data(ui, th),
            ServerTab::Schema => {
                let schema = self.database.servers.schemas.get(&id).and_then(|s| s.as_ref().ok()).cloned();
                let found = schema.as_ref().and_then(|s| s.tables.iter().find(|t| t.schema == schema_name && t.name == table).cloned());
                match (schema, found) {
                    (Some(schema), Some(table)) => server_schema_view(ui, th, &schema, &table),
                    _ => {
                        widgets::text(ui, "Select a table on the left.", widgets::small(), c.outline);
                    }
                }
            }
            ServerTab::Console => self.server_console(ui, th),
        }
        true
    }

    fn server_data(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let mut page_to: Option<usize> = None;
        let mut reload = false;
        let mut apply_filter = false;
        let mut export = false;
        ui.horizontal(|ui| {
            let state = &self.database.servers;
            let offset = state.offset;
            let shown = state.page.as_ref().and_then(|p| p.as_ref().ok()).map(|p| p.rows.len()).unwrap_or(0);
            let range = if shown == 0 { tr("No rows").to_string() } else { format!("{}–{}", offset + 1, offset + shown) };
            let range = match state.count {
                Some(t) => trf("{0} of {1}", &[&range, &t.to_string()]),
                None => range,
            };
            ui.add_enabled_ui(offset > 0, |ui| {
                if widgets::icon_button(ui, th, icons::FIRST_PAGE, "First page").clicked() {
                    page_to = Some(0);
                }
                if widgets::icon_button(ui, th, icons::CHEVRON_LEFT, "Previous page").clicked() {
                    page_to = Some(offset.saturating_sub(PAGE));
                }
            });
            widgets::text(ui, range, widgets::small(), c.on_surface_variant);
            let more = state.page.as_ref().and_then(|p| p.as_ref().ok()).is_some_and(|p| p.truncated);
            let count = state.count;
            ui.add_enabled_ui(more, |ui| {
                if widgets::icon_button(ui, th, icons::CHEVRON_RIGHT, "Next page").clicked() {
                    page_to = Some(offset + PAGE);
                }
                if let Some(total) = count {
                    if widgets::icon_button(ui, th, icons::LAST_PAGE, "Last page").clicked() {
                        page_to = Some((total as usize).saturating_sub(1) / PAGE * PAGE);
                    }
                }
            });
            if widgets::icon_button(ui, th, icons::REFRESH, "Reload").clicked() {
                reload = true;
            }
            if widgets::icon_button(ui, th, icons::FILE_DOWNLOAD, "Export this page as CSV…").clicked() {
                export = true;
            }
            if state.page_loading {
                widgets::progress(ui, th, None, 60.0);
            }
        });
        ui.horizontal(|ui| {
            let response = widgets::text_field(ui, th, &mut self.database.servers.filter, "WHERE …  e.g. total > 100 AND placed >= '2026-01-01'   (Enter)", Some(icons::FILTER_LIST), ui.available_width() - 4.0, false);
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                apply_filter = true;
            }
        });
        let order = self.database.servers.order.clone();
        match self.database.servers.page.clone() {
            None => {}
            Some(Err(error)) => {
                ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::mono(12.0)).color(c.error)).wrap());
            }
            Some(Ok(page)) => {
                let selected = self.database.servers.cell;
                if let Some(event) = super::database::result_grid(ui, th, &page, ("db-server-page", self.database.servers.offset), order.as_ref(), selected, true) {
                    match event {
                        super::database::GridEvent::Sort(column) => {
                            let state = &mut self.database.servers;
                            state.order = match state.order.take() {
                                Some((current, false)) if current == column => Some((column, true)),
                                Some((current, true)) if current == column => None,
                                _ => Some((column, false)),
                            };
                            state.offset = 0;
                            reload = true;
                        }
                        super::database::GridEvent::Select(cell) => self.database.servers.cell = Some(cell),
                    }
                }
                if export {
                    self.export_csv(&page);
                }
            }
        }
        if apply_filter {
            let state = &mut self.database.servers;
            state.applied_filter = state.filter.clone();
            state.offset = 0;
            state.count = None;
            reload = true;
        }
        if let Some(offset) = page_to {
            self.database.servers.offset = offset;
            reload = true;
        }
        if reload {
            self.server_load_page();
        }
    }

    fn export_csv(&mut self, result: &QueryResult) {
        if let Some(path) = rfd::FileDialog::new().set_title(tr("Export as CSV")).add_filter("CSV", &["csv"]).set_file_name("results.csv").save_file() {
            match std::fs::write(&path, dbserver::to_csv(result)) {
                Ok(()) => self.toast(trf("{0} rows written to {1}", &[&result.rows.len().to_string(), &path.display().to_string()]), Some(crate::core::build::Severity::Info)),
                Err(error) => self.error(trf("Could not write {0}: {1}", &[&path.display().to_string(), &error.to_string()])),
            }
        }
    }

    fn server_console(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let mut run = false;
        let mut cancel = false;
        let mut export: Option<QueryResult> = None;
        ui.horizontal(|ui| {
            let state = &self.database.servers;
            let current = state.console_connection.clone().or_else(|| state.connections.first().map(|x| x.id.clone()));
            let name = state.connections.iter().find(|x| Some(&x.id) == current.as_ref()).map(|x| x.title()).unwrap_or_default();
            let mut chosen = None;
            egui::ComboBox::from_id_salt("db-server-console-target").width(200.0).selected_text(egui::RichText::new(name).font(widgets::small())).show_ui(ui, |ui| {
                for connection in &state.connections {
                    if ui.selectable_label(current.as_ref() == Some(&connection.id), connection.title()).clicked() {
                        chosen = Some(connection.id.clone());
                    }
                }
            });
            let running = state.running.is_some();
            if running {
                widgets::progress(ui, th, None, 60.0);
                if widgets::button(ui, th, Btn::Danger, Some(icons::STOP), "Cancel").on_hover_text(tr("Cancel the running statement (pg_cancel_backend)")).clicked() {
                    cancel = true;
                }
            } else if widgets::button(ui, th, Btn::Filled, Some(icons::PLAY_ARROW), "Run").on_hover_text(tr("Run the statements (Ctrl+Enter)")).clicked() {
                run = true;
            }
            widgets::text(ui, trf("At most {0} rows per statement are read.", &[&CONSOLE_LIMIT.to_string()]), widgets::small(), c.outline);
            if let Some(id) = chosen {
                self.database.servers.console_connection = Some(id);
            }
        });
        ui.add_space(4.0);
        let editor_height = (ui.available_height() * 0.38).clamp(70.0, 260.0);
        let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, wrap: f32| {
            let mut job = super::database::sql_job(text.as_str(), th, wrap);
            job.wrap.max_width = wrap;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let frame = egui::Frame::NONE.fill(c.surface_container_lowest).stroke(Stroke::new(1.0, c.outline_variant)).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::same(6));
        frame.show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("db-server-console-editor").max_height(editor_height).min_scrolled_height(editor_height).show(ui, |ui| {
                let edit = egui::TextEdit::multiline(&mut self.database.servers.console)
                    .id_salt("db-server-console")
                    .font(widgets::mono(th.editor_font_size))
                    .hint_text(tr("SELECT * FROM … ;   Ctrl+Enter runs"))
                    .desired_width(f32::INFINITY)
                    .desired_rows(5)
                    .frame(egui::Frame::NONE)
                    .lock_focus(true)
                    .layouter(&mut layouter);
                let response = ui.add(edit);
                if response.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)) {
                    run = true;
                }
            });
        });
        ui.add_space(6.0);
        match self.database.servers.results.clone() {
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
                ui.horizontal_wrapped(|ui| {
                    if results.len() > 1 {
                        for (index, result) in results.iter().enumerate() {
                            let label = if result.columns.is_empty() { trf("{0} · {1} changed", &[&(index + 1).to_string(), &result.changes.to_string()]) } else { trf("{0} · {1} rows", &[&(index + 1).to_string(), &result.rows.len().to_string()]) };
                            if widgets::chip(ui, th, None, &label, self.database.servers.result_index == index).on_hover_text(&result.sql).clicked() {
                                self.database.servers.result_index = index;
                                self.database.servers.cell = None;
                            }
                        }
                    }
                });
                let index = self.database.servers.result_index.min(results.len().saturating_sub(1));
                if let Some(result) = results.get(index) {
                    ui.horizontal(|ui| {
                        widgets::text(ui, result.summary(), widgets::small(), c.on_surface_variant);
                        if !result.columns.is_empty() && widgets::icon_button(ui, th, icons::FILE_DOWNLOAD, "Export as CSV…").clicked() {
                            export = Some(result.clone());
                        }
                    });
                    if !result.columns.is_empty() {
                        let selected = self.database.servers.cell;
                        if let Some(super::database::GridEvent::Select(cell)) = super::database::result_grid(ui, th, result, ("db-server-result", index, self.database.servers.generation), None, selected, false) {
                            self.database.servers.cell = Some(cell);
                        }
                    }
                }
            }
        }
        if run {
            self.server_run_console();
        }
        if cancel {
            if let Some(canceller) = self.database.servers.running.clone() {
                std::thread::spawn(move || canceller.cancel());
            }
        }
        if let Some(result) = export {
            self.export_csv(&result);
        }
    }

    // --------------------------------------------------------------------- dialogs

    pub(super) fn server_dialogs(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        if let Some(mut dialog) = self.database.servers.dialog.take() {
            let mut result = None;
            let mut test = false;
            let keep = tech::modal(ui, th, "db-connection", 520.0, |ui| {
                tech::dialog_title(ui, th, icons::DNS, if dialog.editing { "Edit connection" } else { "New connection" });
                let x = &mut dialog.connection;
                let width = 110.0;
                tech::field(ui, th, tr("Engine"), width, |ui| {
                    egui::ComboBox::from_id_salt("db-engine").width(200.0).selected_text(x.engine.label()).show_ui(ui, |ui| {
                        for engine in Engine::ALL {
                            if ui.selectable_label(x.engine == engine, engine.label()).clicked() {
                                x.engine = engine;
                            }
                        }
                    });
                    widgets::text(ui, "MySQL and SQL Server are not supported yet", widgets::small(), c.outline);
                });
                tech::field(ui, th, tr("Name"), width, |ui| {
                    widgets::text_field(ui, th, &mut x.name, "Optional, e.g. Shop (dev)", None, 360.0, false);
                });
                tech::field(ui, th, tr("Host"), width, |ui| {
                    widgets::text_field(ui, th, &mut x.host, "localhost", None, 260.0, false);
                    let mut port = x.port.to_string();
                    if widgets::text_field(ui, th, &mut port, "5432", None, 90.0, false).changed() {
                        x.port = port.trim().parse().unwrap_or(x.port);
                    }
                });
                tech::field(ui, th, tr("Database"), width, |ui| {
                    widgets::text_field(ui, th, &mut x.database, "postgres", None, 360.0, false);
                });
                tech::field(ui, th, tr("User"), width, |ui| {
                    widgets::text_field(ui, th, &mut x.user, "postgres", None, 360.0, false);
                });
                tech::field(ui, th, tr("Password"), width, |ui| {
                    widgets::secret_field(ui, th, &mut x.password, "Kept for this session only");
                });
                tech::field(ui, th, tr("SSL mode"), width, |ui| {
                    egui::ComboBox::from_id_salt("db-ssl").width(200.0).selected_text(x.ssl.label()).show_ui(ui, |ui| {
                        for mode in SslMode::ALL {
                            if ui.selectable_label(x.ssl == mode, mode.label()).clicked() {
                                x.ssl = mode;
                            }
                        }
                    });
                });
                widgets::text(ui, "The password is not saved: it is asked again after a restart (no system keyring is used).", widgets::small(), c.outline);
                ui.horizontal(|ui| {
                    if dialog.testing {
                        widgets::progress(ui, th, None, 80.0);
                    } else if widgets::button(ui, th, Btn::Outlined, Some(icons::LAN), "Test connection").clicked() {
                        test = true;
                    }
                    match &dialog.test {
                        Some(Ok(text)) => {
                            widgets::icon(ui, icons::CHECK_CIRCLE, 16.0, c.success);
                            widgets::text(ui, text, widgets::small(), c.on_surface_variant);
                        }
                        Some(Err(error)) => {
                            widgets::icon(ui, icons::ERROR, 16.0, c.error);
                            ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
                        }
                        None => {}
                    }
                });
                let valid = !dialog.connection.host.trim().is_empty() && !dialog.connection.user.trim().is_empty();
                result = tech::ok_cancel(ui, th, if dialog.editing { "Save" } else { "Add" }, valid);
                result.is_none()
            });
            if test {
                dialog.testing = true;
                dialog.test = None;
                let connection = dialog.connection.clone();
                self.spawn(move |tx, _| {
                    let started = std::time::Instant::now();
                    let result = dbserver::connect(&connection).and_then(|mut client| client.schema()).map(|s| format!("PostgreSQL {} · {} tables · {:.0} ms", s.version, s.tables.len(), started.elapsed().as_secs_f64() * 1000.0));
                    tech::send(tx, move |app| {
                        if let Some(dialog) = app.database.servers.dialog.as_mut() {
                            dialog.testing = false;
                            dialog.test = Some(result);
                        }
                    });
                });
            }
            match result {
                Some(true) => {
                    let connection = dialog.connection.clone();
                    let state = &mut self.database.servers;
                    state.passwords.insert(connection.id.clone(), connection.password.clone());
                    match state.connections.iter_mut().find(|x| x.id == connection.id) {
                        Some(existing) => *existing = connection.clone(),
                        None => state.connections.push(connection.clone()),
                    }
                    state.expanded.insert(connection.id.clone());
                    self.servers_save();
                    self.server_load_schema(&connection.id);
                }
                Some(false) => {}
                None if keep => self.database.servers.dialog = Some(dialog),
                None => {}
            }
        }
        if let Some(mut found) = self.database.servers.found.take() {
            let mut result = None;
            let keep = tech::modal(ui, th, "db-appsettings", 600.0, |ui| {
                tech::dialog_title(ui, th, icons::MANAGE_SEARCH, "Connection strings of appsettings*.json");
                if found.is_empty() {
                    tech::paragraph(ui, th, tr("No ConnectionStrings section was found in the appsettings*.json files of the solution."));
                }
                let root = self.solution.as_ref().map(|s| s.root.clone()).unwrap_or_default();
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (file, name, what, chosen) in found.iter_mut() {
                        let supported = matches!(what, Found::Server(_) | Found::Sqlite(_));
                        ui.horizontal(|ui| {
                            ui.add_enabled_ui(supported, |ui| {
                                widgets::switch(ui, th, chosen);
                            });
                            ui.vertical(|ui| {
                                let detail = match what {
                                    Found::Server(x) => format!("PostgreSQL {}@{}:{}/{}", x.user, x.host, x.port, x.database),
                                    Found::Sqlite(path) => format!("SQLite {}", path.display()),
                                    Found::Unsupported(kind) => trf("{0}: not supported", &[kind]),
                                };
                                widgets::text(ui, format!("{name}  —  {}", file.strip_prefix(&root).unwrap_or(file).display()), widgets::label(), c.on_surface);
                                widgets::text(ui, detail, widgets::small(), if supported { c.on_surface_variant } else { c.outline });
                            });
                        });
                    }
                });
                result = tech::ok_cancel(ui, th, "Add", found.iter().any(|f| f.3));
                result.is_none()
            });
            match result {
                Some(true) => {
                    for (_, _, what, chosen) in found {
                        if !chosen {
                            continue;
                        }
                        match what {
                            Found::Server(connection) => {
                                let state = &mut self.database.servers;
                                let exists = state.connections.iter().any(|x| x.host == connection.host && x.port == connection.port && x.database == connection.database && x.user == connection.user);
                                if !exists {
                                    state.passwords.insert(connection.id.clone(), connection.password.clone());
                                    state.connections.push(connection);
                                }
                            }
                            Found::Sqlite(path) => {
                                if path.is_file() {
                                    self.open_database(&path);
                                } else {
                                    self.toast(trf("{0} does not exist yet.", &[&path.display().to_string()]), None);
                                }
                            }
                            Found::Unsupported(_) => {}
                        }
                    }
                    self.servers_save();
                }
                None if keep => self.database.servers.found = Some(found),
                _ => {}
            }
        }
    }
}

/// The columns, keys and indexes of a server table.
fn server_schema_view(ui: &mut Ui, th: &Theme, schema: &ServerSchema, table: &dbserver::ServerTable) {
    let c = th.c;
    egui::ScrollArea::vertical().id_salt("db-server-schema").auto_shrink([false, false]).show(ui, |ui| {
        let header = ["Column", "Type", "Key", "Null", "Default"];
        let widths = [0.26, 0.22, 0.22, 0.1, 0.2];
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
            let key = match (column.primary_key, reference) {
                (true, _) => "PRIMARY KEY".to_string(),
                (false, Some(r)) => r,
                _ => String::new(),
            };
            let cells = [column.name.clone(), column.data_type.clone(), key, if column.nullable { String::new() } else { "NOT NULL".into() }, column.default.clone().unwrap_or_default()];
            let mut x = rect.left() + 8.0;
            for (index, (text, w)) in cells.iter().zip(widths).enumerate() {
                let color = match index {
                    0 if column.primary_key => c.primary,
                    0 => c.on_surface,
                    1 => th.syntax(crate::core::syntax::Token::Type),
                    _ => c.on_surface_variant,
                };
                widgets::paint_text_clipped(ui, pos2(x, rect.center().y), width * w - 8.0, text, widgets::mono(12.0), color);
                x += width * w;
            }
            ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.5)));
        }
        if !table.indexes.is_empty() {
            ui.add_space(10.0);
            widgets::section(ui, th, "Indexes");
            let sql: Vec<String> = table.indexes.iter().map(|(_, definition)| format!("{definition};")).collect();
            egui::Frame::NONE.fill(c.surface_container_lowest).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(super::database::sql_job(&sql.join("\n"), th, f32::INFINITY)).selectable(true));
            });
        }
        ui.add_space(6.0);
        widgets::text(ui, format!("PostgreSQL {} · {}", schema.version, tr(if table.view { "view" } else { "table" })), widgets::small(), c.outline);
    });
}
