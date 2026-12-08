//! The Protobuf Explorer (Tools menu, when the folder has .proto files): every message, enum,
//! service and rpc of the folder in a tab — a tree to browse, a search, the details of what is
//! selected (fields with their numbers, types that lead to their declaration, options,
//! comments, what uses it), a click to open the file at the declaration; with AI on, the
//! declarations without a comment described (and written as comments if wanted), and
//! questions asked in the chat.

use super::app::App;
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::i18n::{tr, trf};
use crate::core::protoschema::{self as schema, Item, Workspace};
use egui::{Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
pub struct ProtoExplorer {
    /// .proto files found in the solution's folder (the Tools menu offers the explorer then).
    pub count: usize,
    pub workspace: Option<Arc<Workspace>>,
    pub loading: bool,
    pub query: String,
    pub selected: Option<Item>,
    /// Items selected before, for Back.
    history: Vec<Item>,
    /// Packages and files whose folding is not the default one (folded when the folder has
    /// many of them).
    toggled: HashSet<String>,
    /// The tree's rows for a query, built again only when the query, the folding or the files
    /// change.
    rows: Option<(String, Arc<Vec<Row>>)>,
    /// The item to bring into view in the tree.
    reveal: Option<Item>,
    /// Entries shown beyond the first ones of long lists (fields, uses…), back to 0 on each
    /// selection.
    more: usize,
    /// A message or enum to select once the files are read (startup scenario).
    pub(super) select_type: Option<String>,
    /// The AI's descriptions of each file's declarations, by the keys of `schema::ai_keys`.
    ai: HashMap<PathBuf, HashMap<String, String>>,
    ai_busy: Option<PathBuf>,
    ai_error: Option<String>,
    /// The tab's (empty, read-only) file.
    pub(super) page: Option<PathBuf>,
}

/// A row of the tree.
#[derive(Clone)]
enum Row {
    Package(String, usize),
    File(usize),
    Item(Item, usize),
}

impl App {
    /// Counts the .proto files of the solution's folder (in the background): the Tools menu
    /// offers the explorer when there are some.
    pub(super) fn scan_protos(&mut self) {
        let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else {
            self.protos.count = 0;
            return;
        };
        self.protos = ProtoExplorer { toggled: std::mem::take(&mut self.protos.toggled), ..Default::default() };
        self.spawn(move |tx, _| {
            let count = schema::find_files(&root, MAX_FILES).len();
            let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| app.protos.count = count)));
        });
    }

    /// Opens the explorer in a tab (and reads the folder's .proto files), `select` chosen.
    pub(super) fn open_proto_explorer(&mut self, select: Option<&Path>) {
        let page = self.paths.cache.join("proto-explorer").join(tr("Protobuf Explorer"));
        if let Some(parent) = page.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if !page.exists() {
            let _ = std::fs::write(&page, "");
        }
        if !self.open_file(&page) {
            return;
        }
        if let Some(doc) = self.docs.iter_mut().find(|d| d.path == page) {
            doc.read_only = true;
        }
        self.protos.page = Some(page);
        let wanted = select.map(Path::to_path_buf);
        if self.protos.workspace.is_none() || wanted.is_some() {
            self.load_protos(wanted);
        }
    }

    fn load_protos(&mut self, select: Option<PathBuf>) {
        let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else { return };
        self.protos.loading = true;
        // Unsaved .proto files are read as edited.
        let open: HashMap<PathBuf, String> = self.docs.iter().filter(|d| d.path.extension().is_some_and(|e| e == "proto")).map(|d| (d.path.clone(), d.buffer.text())).collect();
        self.spawn(move |tx, _| {
            let paths = schema::find_files(&root, MAX_FILES);
            let files = schema::parse_all(&paths, &|p: &Path| open.get(p).cloned().or_else(|| std::fs::read_to_string(p).ok()));
            let workspace = Arc::new(Workspace::new(files));
            let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| {
                app.protos.loading = false;
                app.protos.count = workspace.files.len();
                let select = select.and_then(|path| workspace.files.iter().position(|f| crate::core::paths::same_path(&f.path, &path)));
                app.set_proto_workspace(workspace);
                if let Some(index) = select {
                    app.protos.selected = Some(Item::File(index));
                    app.protos.reveal = Some(Item::File(index));
                }
                if let Some(workspace) = app.protos.workspace.clone() {
                    if let Some(item) = app.protos.select_type.take().and_then(|name| workspace.resolve(0, &name)) {
                        app.proto_actions(vec![Action::Go(item)], &workspace);
                    }
                }
            })));
        });
    }

    /// The explorer shows these files: what was selected is kept when it still exists.
    fn set_proto_workspace(&mut self, workspace: Arc<Workspace>) {
        let protos = &mut self.protos;
        protos.selected = protos.selected.and_then(|item| valid(&workspace, item));
        protos.history.retain(|item| valid(&workspace, *item).is_some());
        if protos.selected.is_none() && !workspace.files.is_empty() {
            protos.selected = Some(Item::File(0));
        }
        protos.rows = None;
        protos.workspace = Some(workspace);
    }

    /// A .proto file was saved: the explorer reads it again (it alone).
    pub(super) fn proto_saved(&mut self, path: &Path) {
        if path.extension().is_some_and(|e| e == "proto") && self.protos.workspace.is_some() {
            let text = self.docs.iter().find(|d| d.path == path).map(|d| d.buffer.text()).or_else(|| std::fs::read_to_string(path).ok());
            if let Some(text) = text {
                self.reload_proto_file(path.to_path_buf(), text);
            }
        }
    }

    /// Parses one file again (its text as edited) and indexes the folder again, in the background.
    fn reload_proto_file(&mut self, path: PathBuf, text: String) {
        let Some(workspace) = self.protos.workspace.clone() else { return };
        self.spawn(move |tx, _| {
            let workspace = Arc::new(workspace.with_file(schema::parse(&path, &text)));
            let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| {
                app.protos.count = workspace.files.len();
                app.set_proto_workspace(workspace);
            })));
        });
    }

    /// Draws the explorer when `active` is its tab; false for other tabs.
    pub(super) fn proto_explorer_view(&mut self, ui: &mut Ui, th: &Theme, active: usize) -> bool {
        let is_page = self.protos.page.as_ref().is_some_and(|p| self.docs.get(active).is_some_and(|d| d.path == *p));
        if !is_page {
            return false;
        }
        let c = th.c;
        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(rect, 0.0, c.surface);
        let mut view = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(16.0, 10.0))).layout(egui::Layout::top_down(Align::Min)));
        let ui = &mut view;
        let mut actions: Vec<Action> = Vec::new();
        self.proto_header(ui, th, &mut actions);
        ui.add_space(8.0);
        let Some(workspace) = self.protos.workspace.clone() else {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                if self.protos.loading {
                    ui.add(egui::Spinner::new().size(22.0).color(c.primary));
                    widgets::text(ui, "Reading the .proto files…", widgets::body(), c.on_surface_variant);
                } else {
                    widgets::text(ui, "No .proto file in this folder.", widgets::body(), c.on_surface_variant);
                }
            });
            ui.allocate_rect(rect, Sense::hover());
            return true;
        };
        let body = ui.available_rect_before_wrap();
        let tree_width = (body.width() * 0.32).clamp(240.0, 380.0);
        let tree_rect = egui::Rect::from_min_size(body.min, vec2(tree_width, body.height()));
        let detail_rect = egui::Rect::from_min_max(egui::pos2(body.left() + tree_width + 14.0, body.top()), body.max);
        // The tree, on its card.
        ui.painter().rect_filled(tree_rect, CornerRadius::same(12), c.surface_container_low);
        let mut tree_ui = ui.new_child(egui::UiBuilder::new().max_rect(tree_rect.shrink(6.0)).layout(egui::Layout::top_down(Align::Min)));
        self.proto_tree(&mut tree_ui, th, &workspace, &mut actions);
        let mut detail_ui = ui.new_child(egui::UiBuilder::new().max_rect(detail_rect).layout(egui::Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().id_salt("proto-detail").auto_shrink([false, false]).show(&mut detail_ui, |ui| {
            ui.set_width(ui.available_width() - 12.0);
            match self.protos.selected {
                Some(item) => self.proto_detail(ui, th, &workspace, item, &mut actions),
                None => {
                    widgets::text(ui, "Select a file, a message, an enum or a service.", widgets::body(), c.outline);
                }
            }
        });
        ui.allocate_rect(rect, Sense::hover());
        self.proto_actions(actions, &workspace);
        true
    }

    fn proto_header(&mut self, ui: &mut Ui, th: &Theme, actions: &mut Vec<Action>) {
        let c = th.c;
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(10), c.primary_container);
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, icons::SCHEMA, widgets::icon_font(20.0), c.on_primary_container);
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(tr("Protobuf Explorer")).font(FontId::new(18.0, super::theme::medium())).color(c.on_surface));
                if let Some(workspace) = &self.protos.workspace {
                    let (files, messages, enums, services, rpcs) = workspace.counts();
                    widgets::text(ui, trf("{0} files · {1} services · {2} rpcs · {3} messages · {4} enums", &[&files.to_string(), &services.to_string(), &rpcs.to_string(), &messages.to_string(), &enums.to_string()]), widgets::small(), c.on_surface_variant);
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::icon_button(ui, th, icons::REFRESH, "Read the .proto files again").clicked() {
                    actions.push(Action::Reload);
                }
                if !self.protos.history.is_empty() && widgets::icon_button(ui, th, icons::ARROW_BACK, "Back").clicked() {
                    actions.push(Action::Back);
                }
                ui.add_space(6.0);
                let width = (ui.available_width() - 20.0).clamp(160.0, 360.0);
                widgets::text_field(ui, th, &mut self.protos.query, "Search messages, fields, services, rpcs…", Some(icons::SEARCH), width, true);
            });
        });
    }

    fn proto_tree(&mut self, ui: &mut Ui, th: &Theme, workspace: &Workspace, actions: &mut Vec<Action>) {
        let c = th.c;
        let rows = match &self.protos.rows {
            Some((query, rows)) if *query == self.protos.query => rows.clone(),
            _ => {
                let rows = Arc::new(self.proto_rows(workspace));
                self.protos.rows = Some((self.protos.query.clone(), rows.clone()));
                rows
            }
        };
        if rows.is_empty() {
            ui.add_space(12.0);
            widgets::text(ui, "Nothing matches the search.", widgets::small(), c.outline);
            return;
        }
        let height = 26.0;
        let mut scroll = egui::ScrollArea::vertical().id_salt("proto-tree").auto_shrink([false, false]);
        // An item chosen from the details: its row in view.
        if let Some(item) = self.protos.reveal.take() {
            let index = rows.iter().position(|row| match row {
                Row::File(f) => Item::File(*f) == item,
                Row::Item(i, _) => *i == item,
                Row::Package(..) => false,
            });
            if let Some(index) = index {
                let step = widgets::dense(height) + ui.spacing().item_spacing.y;
                scroll = scroll.vertical_scroll_offset((index as f32 - 4.0).max(0.0) * step);
            }
        }
        scroll.show_rows(ui, widgets::dense(height), rows.len(), |ui, range| {
            for row in &rows[range] {
                let (depth, glyph, color, label, detail, item, key) = match row {
                    Row::Package(name, depth) => (*depth, icons::CATEGORY, c.on_surface_variant, if name.is_empty() { tr("(no package)").to_string() } else { name.clone() }, String::new(), None, format!("pkg:{name}")),
                    Row::File(index) => {
                        let file = &workspace.files[*index];
                        let name = file.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        (1, icons::DESCRIPTION, c.on_surface_variant, name, String::new(), Some(Item::File(*index)), format!("file:{}", file.path.display()))
                    }
                    Row::Item(item, depth) => {
                        let (glyph, color, label, detail) = item_look(th, workspace, *item);
                        (*depth, glyph, color, label, detail, Some(*item), String::new())
                    }
                };
                let selected = item.is_some() && item == self.protos.selected;
                let (rect, response) = widgets::row(ui, th, ("proto-row", &key, &label, depth, item.map(|i| format!("{i:?}"))), height, selected);
                let x = rect.left() + 8.0 + depth as f32 * 14.0;
                let foldable = matches!(row, Row::Package(..) | Row::File(..)) && self.protos.query.trim().is_empty();
                if foldable {
                    let folded = self.proto_folded(workspace, &key);
                    ui.painter().text(egui::pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, if folded { icons::CHEVRON_RIGHT } else { icons::EXPAND_MORE }, widgets::icon_font(14.0), c.outline);
                }
                ui.painter().text(egui::pos2(x + 16.0, rect.center().y), egui::Align2::LEFT_CENTER, glyph, widgets::icon_font(16.0), color);
                let text_x = x + 38.0;
                let used = widgets::paint_text_clipped(ui, egui::pos2(text_x, rect.center().y), rect.right() - text_x - 8.0, &label, if matches!(row, Row::Package(..)) { FontId::new(12.5, super::theme::medium()) } else { widgets::body() }, c.on_surface);
                if !detail.is_empty() {
                    widgets::paint_text_clipped(ui, egui::pos2(text_x + used + 8.0, rect.center().y + 0.5), rect.right() - text_x - used - 16.0, &detail, widgets::small(), c.outline);
                }
                if response.clicked() {
                    if foldable && (matches!(row, Row::Package(..)) || ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| p.x < x + 14.0)) {
                        actions.push(Action::Fold(key.clone()));
                    }
                    if let Some(item) = item {
                        actions.push(Action::Select(item));
                    }
                }
                if response.double_clicked() {
                    if let Some(item) = item {
                        actions.push(Action::Open(item));
                    }
                }
            }
        });
    }

    /// The rows of the tree: packages, their files and declarations (search results when there
    /// is a query).
    fn proto_rows(&self, workspace: &Workspace) -> Vec<Row> {
        let query = self.protos.query.trim();
        let mut rows = Vec::new();
        if !query.is_empty() {
            let mut last_file = None;
            for item in workspace.search(query) {
                let file = schema::item_file(item);
                if last_file != Some(file) {
                    rows.push(Row::File(file));
                    last_file = Some(file);
                }
                if !matches!(item, Item::File(_)) {
                    rows.push(Row::Item(item, 2));
                }
            }
            return rows;
        }
        for (package, files) in workspace.packages() {
            rows.push(Row::Package(package.clone(), 0));
            if self.proto_folded(workspace, &format!("pkg:{package}")) {
                continue;
            }
            for &fi in files {
                let file = &workspace.files[fi];
                rows.push(Row::File(fi));
                if self.proto_folded(workspace, &format!("file:{}", file.path.display())) {
                    continue;
                }
                for (si, service) in file.services.iter().enumerate() {
                    rows.push(Row::Item(Item::Service(fi, si), 2));
                    for ri in 0..service.rpcs.len() {
                        rows.push(Row::Item(Item::Rpc(fi, si, ri), 3));
                    }
                }
                for (mi, message) in file.messages.iter().enumerate() {
                    rows.push(Row::Item(Item::Message(fi, mi), 2 + message.name.matches('.').count()));
                }
                for (ei, e) in file.enums.iter().enumerate() {
                    rows.push(Row::Item(Item::Enum(fi, ei), 2 + e.name.matches('.').count()));
                }
            }
        }
        rows
    }

    /// Whether a package (`pkg:` key) or a file (`file:` key) is folded: by default when the
    /// folder has many of them, unless toggled.
    fn proto_folded(&self, workspace: &Workspace, key: &str) -> bool {
        let default = if key.starts_with("pkg:") { workspace.packages().len() > 30 } else { workspace.files.len() > 60 };
        default != self.protos.toggled.contains(key)
    }

    fn proto_detail(&mut self, ui: &mut Ui, th: &Theme, workspace: &Workspace, item: Item, actions: &mut Vec<Action>) {
        let c = th.c;
        let fi = schema::item_file(item);
        let Some(file) = workspace.files.get(fi) else { return };
        let ai_on = self.ai_config().is_some();
        let more = self.protos.more;
        let ai_docs = self.protos.ai.get(&file.path).cloned().unwrap_or_default();
        let file_name = file.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let (kind, title, doc, line, ai_key) = match item {
            Item::File(_) => ("FILE", file_name.clone(), file.doc.clone(), 1, None),
            Item::Message(_, m) => ("MESSAGE", file.messages[m].name.clone(), file.messages[m].doc.clone(), file.messages[m].line, Some(format!("message {}", file.messages[m].name))),
            Item::Enum(_, e) => ("ENUM", file.enums[e].name.clone(), file.enums[e].doc.clone(), file.enums[e].line, Some(format!("enum {}", file.enums[e].name))),
            Item::Service(_, s) => ("SERVICE", file.services[s].name.clone(), file.services[s].doc.clone(), file.services[s].line, Some(format!("service {}", file.services[s].name))),
            Item::Rpc(_, s, r) => ("RPC", file.services[s].rpcs[r].name.clone(), file.services[s].rpcs[r].doc.clone(), file.services[s].rpcs[r].line, Some(format!("rpc {}.{}", file.services[s].name, file.services[s].rpcs[r].name))),
        };
        // Title card.
        egui::Frame::NONE.fill(c.surface_container_low).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let buttons = |ui: &mut Ui, actions: &mut Vec<Action>| {
                if widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::OPEN_IN_NEW), "Open").on_hover_text(trf("{0}, line {1}", &[&file_name, &line.to_string()])).clicked() {
                    actions.push(Action::Open(item));
                }
                if ai_on && widgets::button(ui, th, widgets::Btn::Text, Some(icons::SMART_TOY), "Ask the AI").on_hover_text(tr("Ask about it in the AI chat, the file attached")).clicked() {
                    actions.push(Action::Ask(item));
                }
                if let Item::Rpc(_, _, _) = item {
                    if widgets::button(ui, th, widgets::Btn::Text, Some(icons::SEND), "New gRPC request").on_hover_text(tr("A request for this rpc in an .http file")).clicked() {
                        actions.push(Action::Grpc(item));
                    }
                }
            };
            // The buttons beside the name when there is room, under it otherwise.
            let wide = ui.available_width() > 640.0;
            ui.horizontal(|ui| {
                let (fill, ink) = kind_colors(th, kind);
                egui::Frame::NONE.fill(fill).corner_radius(CornerRadius::same(6)).inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
                    ui.label(RichText::new(tr(kind)).font(FontId::new(11.0, super::theme::medium())).color(ink));
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(&title).font(FontId::new(20.0, super::theme::medium())).color(c.on_surface)).truncate());
                if wide {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| buttons(ui, actions));
                }
            });
            if !wide {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| buttons(ui, actions));
            }
            ui.add_space(6.0);
            let full = match item {
                Item::File(_) => {
                    let root = self.solution.as_ref().map(|s| s.root.clone()).unwrap_or_default();
                    file.path.strip_prefix(&root).unwrap_or(&file.path).display().to_string()
                }
                // The rpc's gRPC path.
                Item::Rpc(_, s, _) if file.package.is_empty() => format!("/{}/{title}", file.services[s].name),
                Item::Rpc(_, s, _) => format!("/{}.{}/{title}", file.package, file.services[s].name),
                _ if file.package.is_empty() => title.clone(),
                _ => format!("{}.{title}", file.package),
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(full).font(widgets::mono(12.0)).color(c.on_surface_variant));
                if !matches!(item, Item::File(_)) {
                    widgets::text(ui, format!("·  {file_name}:{line}"), widgets::small(), c.outline);
                }
            });
            ui.add_space(8.0);
            if !matches!(item, Item::File(_)) || !doc.trim().is_empty() {
                doc_block(ui, th, &doc, ai_key.as_ref().and_then(|k| ai_docs.get(k)).map(String::as_str), 15.0);
            }
        });
        ui.add_space(12.0);
        // AI over the file.
        if ai_on {
            // The declarations without a comment nor a description yet.
            let keys: Vec<String> = schema::ai_keys(file).into_iter().filter(|k| !ai_docs.contains_key(k)).collect();
            ui.horizontal_wrapped(|ui| {
                let busy = self.protos.ai_busy.as_ref() == Some(&file.path);
                if busy {
                    ui.add(egui::Spinner::new().size(14.0).color(c.primary));
                    widgets::text(ui, trf("The AI is describing {0}…", &[&file_name]), widgets::small(), c.on_surface_variant);
                } else if !keys.is_empty() {
                    let label = trf("Describe {0} declarations with AI", &[&keys.len().to_string()]);
                    if widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::AUTO_AWESOME), &label).on_hover_text(tr("The declarations of this file that have no comment")).clicked() {
                        actions.push(Action::Document(fi));
                    }
                }
                if !ai_docs.is_empty() && !busy && widgets::button(ui, th, widgets::Btn::Text, Some(icons::EDIT_NOTE), "Write them as comments").on_hover_text(tr("Adds the AI's descriptions as // comments in the .proto file (to save)")).clicked() {
                    actions.push(Action::InsertComments(fi));
                }
            });
            if let Some(error) = &self.protos.ai_error {
                widgets::text(ui, error.clone(), widgets::small(), c.error);
            }
            ui.add_space(8.0);
        }
        match item {
            Item::File(_) => file_body(ui, th, workspace, fi, more, actions),
            Item::Message(_, m) => message_body(ui, th, workspace, fi, m, &ai_docs, more, actions),
            Item::Enum(_, e) => enum_body(ui, th, workspace, fi, e, &ai_docs, more, actions),
            Item::Service(_, s) => service_body(ui, th, workspace, fi, s, &ai_docs, more, actions),
            Item::Rpc(_, s, r) => rpc_body(ui, th, workspace, fi, s, r, actions),
        }
    }

    fn proto_actions(&mut self, actions: Vec<Action>, workspace: &Arc<Workspace>) {
        for action in actions {
            match action {
                Action::Select(item) => self.proto_select(item),
                Action::Go(item) => {
                    self.proto_select(item);
                    // Its package and file unfolded, its row brought into view.
                    let file = &workspace.files[schema::item_file(item)];
                    let mut keys = vec![format!("pkg:{}", file.package)];
                    if !matches!(item, Item::File(_)) {
                        keys.push(format!("file:{}", file.path.display()));
                    }
                    for key in keys {
                        if self.proto_folded(workspace, &key) {
                            self.proto_toggle(key);
                        }
                    }
                    self.protos.reveal = Some(item);
                }
                Action::Back => {
                    self.protos.selected = self.protos.history.pop().or(self.protos.selected);
                    self.protos.more = 0;
                }
                Action::Fold(key) => self.proto_toggle(key),
                Action::More => self.protos.more += 500,
                Action::Reload => self.load_protos(None),
                Action::Open(item) => {
                    let (_, line) = workspace.label(item);
                    let path = workspace.files[schema::item_file(item)].path.clone();
                    self.open_at(&path, line, 0, 0);
                }
                Action::Grpc(item) => {
                    let (_, line) = workspace.label(item);
                    let path = workspace.files[schema::item_file(item)].path.clone();
                    self.new_grpc_request(&path, line.saturating_sub(1));
                }
                Action::Ask(item) => {
                    let (name, _) = workspace.label(item);
                    let path = workspace.files[schema::item_file(item)].path.clone();
                    let question = match item {
                        Item::File(_) => trf("Explain the API of {0}: its services and how to call them.", &[&name]),
                        Item::Service(..) => trf("Explain the gRPC service {0} and how to call its rpcs.", &[&name]),
                        Item::Rpc(..) => trf("Explain the rpc {0}: what it does, its request and response, and an example call.", &[&name]),
                        Item::Enum(..) => trf("Explain the enum {0} and when each value is used.", &[&name]),
                        Item::Message(..) => trf("Explain the message {0}: what each field means and an example in JSON.", &[&name]),
                    };
                    self.chat.attached.retain(|a| !matches!(a, super::chat::Attachment::File(p) if *p == path));
                    self.chat.attached.push(super::chat::Attachment::File(path));
                    self.chat.input = question;
                    self.show_chat();
                }
                Action::Document(fi) => self.proto_document(workspace, fi),
                Action::InsertComments(fi) => self.proto_insert_comments(workspace, fi),
            }
        }
    }

    fn proto_select(&mut self, item: Item) {
        if self.protos.selected != Some(item) {
            if let Some(previous) = self.protos.selected {
                self.protos.history.push(previous);
            }
            self.protos.selected = Some(item);
            self.protos.more = 0;
        }
    }

    fn proto_toggle(&mut self, key: String) {
        if !self.protos.toggled.remove(&key) {
            self.protos.toggled.insert(key);
        }
        self.protos.rows = None;
    }

    /// Asks the AI to describe the file's declarations without a comment.
    fn proto_document(&mut self, workspace: &Arc<Workspace>, fi: usize) {
        let Some(config) = self.ai_config() else { return };
        let file = workspace.files[fi].clone();
        let described = self.protos.ai.get(&file.path).cloned().unwrap_or_default();
        let keys: Vec<String> = schema::ai_keys(&file).into_iter().filter(|k| !described.contains_key(k)).collect();
        if keys.is_empty() {
            return;
        }
        let text = self.docs.iter().find(|d| d.path == file.path).map(|d| d.buffer.text()).or_else(|| std::fs::read_to_string(&file.path).ok()).unwrap_or_default();
        let request = schema::ai_request(&file, &text, &keys);
        self.protos.ai_busy = Some(file.path.clone());
        self.protos.ai_error = None;
        let path = file.path.clone();
        self.spawn(move |tx, _| {
            let answer = config.chat(schema::AI_INSTRUCTIONS, &request, 6000, Duration::from_secs(300));
            let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| {
                app.protos.ai_busy = None;
                match answer.map(|a| crate::core::apidoc::parse_ai_answer(&a)) {
                    Ok(docs) if !docs.is_empty() => {
                        app.protos.ai.entry(path).or_default().extend(docs);
                    }
                    Ok(_) => app.protos.ai_error = Some(tr("The AI's answer was not the expected JSON.").to_string()),
                    Err(error) => app.protos.ai_error = Some(error),
                }
            })));
        });
    }

    /// Writes the AI's descriptions as comments in the .proto file (opened, left to save).
    fn proto_insert_comments(&mut self, workspace: &Arc<Workspace>, fi: usize) {
        let file = workspace.files[fi].clone();
        let Some(docs) = self.protos.ai.get(&file.path).cloned() else { return };
        if !self.open_file(&file.path) {
            return;
        }
        let Some(doc) = self.docs.iter_mut().find(|d| d.path == file.path) else { return };
        // The declarations' lines of the text as it is now.
        let current = schema::parse(&file.path, &doc.buffer.text());
        let text = schema::insert_comments(&current, &doc.buffer.text(), &docs);
        let caret = doc.sel;
        doc.buffer.set_text(&text, caret);
        self.protos.ai.remove(&file.path);
        self.toast(tr("The descriptions were added as comments: save the file to keep them."), None);
        self.reload_proto_file(file.path, text);
    }
}

/// What the views ask for.
enum Action {
    /// From the tree.
    Select(Item),
    /// From the details: also brought into view in the tree.
    Go(Item),
    /// Longer lists.
    More,
    Back,
    Fold(String),
    Reload,
    Open(Item),
    Grpc(Item),
    Ask(Item),
    Document(usize),
    InsertComments(usize),
}

/// "1 field" or "3 fields".
fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 { tr(one).to_string() } else { trf(many, &[&n.to_string()]) }
}

/// The most .proto files read.
const MAX_FILES: usize = 20_000;

/// The entries of a long list shown before "Show more".
const SHOWN: usize = 150;

/// The item, or its file when the item is no longer in it (after the file was read again).
fn valid(workspace: &Workspace, item: Item) -> Option<Item> {
    let file = workspace.files.get(schema::item_file(item))?;
    let exists = match item {
        Item::File(_) => true,
        Item::Message(_, m) => m < file.messages.len(),
        Item::Enum(_, e) => e < file.enums.len(),
        Item::Service(_, s) => s < file.services.len(),
        Item::Rpc(_, s, r) => file.services.get(s).is_some_and(|service| r < service.rpcs.len()),
    };
    Some(if exists { item } else { Item::File(schema::item_file(item)) })
}

/// How many of `len` entries are shown.
fn shown(len: usize, more: usize) -> usize {
    len.min(SHOWN + more)
}

/// "Show more" under a list cut at `shown` entries.
fn more_button(ui: &mut Ui, th: &Theme, len: usize, shown: usize, actions: &mut Vec<Action>) {
    if shown < len && widgets::button(ui, th, widgets::Btn::Text, Some(icons::EXPAND_MORE), &trf("Show more ({0} not shown)", &[&(len - shown).to_string()])).clicked() {
        actions.push(Action::More);
    }
}

/// The icon, colour, name and detail of an item in the tree.
fn item_look(th: &Theme, workspace: &Workspace, item: Item) -> (&'static str, Color32, String, String) {
    use crate::core::syntax::Token;
    let file = &workspace.files[schema::item_file(item)];
    match item {
        Item::File(_) => (icons::DESCRIPTION, th.c.on_surface_variant, file.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), String::new()),
        Item::Message(_, m) => {
            let message = &file.messages[m];
            (icons::DATA_OBJECT, th.syntax(Token::Type), message.name.rsplit('.').next().unwrap_or(&message.name).to_string(), count(message.fields.len(), "1 field", "{0} fields"))
        }
        Item::Enum(_, e) => (icons::LIST, th.syntax(Token::Constant), file.enums[e].name.rsplit('.').next().unwrap_or(&file.enums[e].name).to_string(), count(file.enums[e].values.len(), "1 value", "{0} values")),
        Item::Service(_, s) => (icons::HUB, th.c.tertiary, file.services[s].name.clone(), count(file.services[s].rpcs.len(), "1 rpc", "{0} rpcs")),
        Item::Rpc(_, s, r) => {
            let rpc = &file.services[s].rpcs[r];
            (icons::FUNCTION, th.syntax(Token::Function), rpc.name.clone(), format!("{} -> {}", rpc.request, rpc.response))
        }
    }
}

fn kind_colors(th: &Theme, kind: &str) -> (Color32, Color32) {
    let c = th.c;
    match kind {
        "MESSAGE" => (c.primary_container, c.on_primary_container),
        "ENUM" => (c.secondary_container, c.on_secondary_container),
        "SERVICE" => (c.tertiary_container, c.on_tertiary_container),
        "RPC" => (c.surface_container_highest, c.on_surface),
        _ => (c.surface_container_high, c.on_surface_variant),
    }
}

/// A comment, or the AI's description (marked), or a note that there is none.
fn doc_block(ui: &mut Ui, th: &Theme, doc: &str, ai: Option<&str>, size: f32) {
    let c = th.c;
    if !doc.trim().is_empty() {
        ui.add(egui::Label::new(RichText::new(doc.trim()).font(FontId::new(size * 0.9, egui::FontFamily::Proportional)).color(c.on_surface)).wrap());
    } else if let Some(ai) = ai {
        ui.horizontal_top(|ui| {
            egui::Frame::NONE.fill(c.tertiary_container).corner_radius(CornerRadius::same(4)).inner_margin(Margin::symmetric(5, 1)).show(ui, |ui| {
                ui.label(RichText::new(tr("AI")).font(FontId::new(10.0, super::theme::medium())).color(c.on_tertiary_container));
            });
            ui.add(egui::Label::new(RichText::new(ai).font(FontId::new(size * 0.9, egui::FontFamily::Proportional)).color(c.on_surface_variant)).wrap());
        });
    } else {
        widgets::text(ui, "No comment.", FontId::new(size * 0.85, egui::FontFamily::Proportional), c.outline);
    }
}

fn section(ui: &mut Ui, th: &Theme, title: &str, count: usize) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        widgets::text(ui, title, widgets::label_small(), th.c.primary);
        if count > 0 {
            widgets::text(ui, count.to_string(), widgets::label_small(), th.c.outline);
        }
    });
    ui.add_space(4.0);
}

/// A type that leads to its declaration when the folder declares it.
fn type_link(ui: &mut Ui, th: &Theme, workspace: &Workspace, fi: usize, type_name: &str, actions: &mut Vec<Action>) {
    use crate::core::syntax::Token;
    match workspace.resolve(fi, type_name) {
        Some(target) => {
            let response = ui.add(egui::Label::new(RichText::new(type_name).font(widgets::mono(12.5)).color(th.syntax(Token::Type)).underline()).sense(Sense::click()));
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked() {
                actions.push(Action::Go(target));
            }
        }
        None => {
            let scalar = crate::core::proto::SCALARS.contains(&type_name);
            ui.label(RichText::new(type_name).font(widgets::mono(12.5)).color(if scalar { th.syntax(Token::Keyword) } else { th.c.on_surface_variant }));
        }
    }
}

/// A small label on a tinted background (sized first, so that a wrapped row moves it whole to
/// the next line).
fn badge(ui: &mut Ui, th: &Theme, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_string(), widgets::small(), th.c.on_surface_variant);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(10.0, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(4), th.c.surface_container_high);
    ui.painter().galley(rect.min + vec2(5.0, 2.0), galley, th.c.on_surface_variant);
}

/// A card per entry: its head (a line of widgets) and its comment.
fn entry_card(ui: &mut Ui, th: &Theme, head: impl FnOnce(&mut Ui), doc: &str, ai: Option<&str>) {
    egui::Frame::NONE.fill(th.c.surface_container_lowest).stroke(Stroke::new(1.0, th.c.outline_variant)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(12, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            head(ui);
        });
        if !doc.trim().is_empty() || ai.is_some() {
            ui.add_space(2.0);
            doc_block(ui, th, doc, ai, 13.5);
        }
    });
    ui.add_space(4.0);
}

fn uses_section(ui: &mut Ui, th: &Theme, workspace: &Workspace, target: Item, more: usize, actions: &mut Vec<Action>) {
    let uses = workspace.used_by(target);
    section(ui, th, "USED BY", uses.len());
    if uses.is_empty() {
        widgets::text(ui, "Nothing in this folder uses it.", widgets::small(), th.c.outline);
        return;
    }
    let count = shown(uses.len(), more);
    ui.horizontal_wrapped(|ui| {
        for (item, text) in &uses[..count] {
            if widgets::chip(ui, th, Some(if matches!(item, Item::Rpc(..)) { icons::FUNCTION } else { icons::DATA_OBJECT }), text, false).clicked() {
                actions.push(Action::Go(*item));
            }
        }
    });
    more_button(ui, th, uses.len(), count, actions);
}

fn file_body(ui: &mut Ui, th: &Theme, workspace: &Workspace, fi: usize, more: usize, actions: &mut Vec<Action>) {
    let c = th.c;
    let file = &workspace.files[fi];
    ui.horizontal_wrapped(|ui| {
        if !file.syntax.is_empty() {
            badge(ui, th, &file.syntax);
        }
        if !file.package.is_empty() {
            badge(ui, th, &trf("package {0}", &[&file.package]));
        }
        for option in &file.options {
            badge(ui, th, option);
        }
    });
    if !file.imports.is_empty() {
        section(ui, th, "IMPORTS", file.imports.len());
        ui.horizontal_wrapped(|ui| {
            for (index, import) in file.imports.iter().enumerate() {
                match workspace.import_target(fi, index) {
                    Some(index) => {
                        if widgets::chip(ui, th, Some(icons::DESCRIPTION), import, false).clicked() {
                            actions.push(Action::Go(Item::File(index)));
                        }
                    }
                    None => badge(ui, th, import),
                }
            }
        });
    }
    let lists: [(&str, Vec<Item>); 3] = [
        ("SERVICES", (0..file.services.len()).map(|s| Item::Service(fi, s)).collect()),
        ("MESSAGES", (0..file.messages.len()).map(|m| Item::Message(fi, m)).collect()),
        ("ENUMS", (0..file.enums.len()).map(|e| Item::Enum(fi, e)).collect()),
    ];
    for (title, items) in lists {
        if items.is_empty() {
            continue;
        }
        section(ui, th, title, items.len());
        let count = shown(items.len(), more);
        ui.horizontal_wrapped(|ui| {
            for &item in &items[..count] {
                let (glyph, _, label, _) = item_look(th, workspace, item);
                let label = match item {
                    Item::Message(_, m) => workspace.files[fi].messages[m].name.clone(),
                    Item::Enum(_, e) => workspace.files[fi].enums[e].name.clone(),
                    _ => label,
                };
                if widgets::chip(ui, th, Some(glyph), &label, false).clicked() {
                    actions.push(Action::Go(item));
                }
            }
        });
        more_button(ui, th, items.len(), count, actions);
    }
    let _ = c;
}

fn message_body(ui: &mut Ui, th: &Theme, workspace: &Workspace, fi: usize, mi: usize, ai: &HashMap<String, String>, more: usize, actions: &mut Vec<Action>) {
    use crate::core::syntax::Token;
    let message = &workspace.files[fi].messages[mi];
    section(ui, th, "FIELDS", message.fields.len());
    if message.fields.is_empty() {
        widgets::text(ui, "No field.", widgets::small(), th.c.outline);
    }
    let count = shown(message.fields.len(), more);
    for field in &message.fields[..count] {
        let key = format!("field {}.{}", message.name, field.name);
        entry_card(
            ui,
            th,
            |ui| {
                egui::Frame::NONE.fill(th.c.surface_container_high).corner_radius(CornerRadius::same(4)).inner_margin(Margin::symmetric(6, 1)).show(ui, |ui| {
                    ui.label(RichText::new(&field.number).font(widgets::mono(12.0)).color(th.syntax(Token::Number)));
                });
                ui.label(RichText::new(&field.name).font(FontId::new(14.0, super::theme::medium())).color(th.c.on_surface));
                if let Some(key_type) = &field.map_key {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(RichText::new("map<").font(widgets::mono(12.5)).color(th.syntax(Token::Keyword)));
                    type_link(ui, th, workspace, fi, key_type, actions);
                    ui.label(RichText::new(", ").font(widgets::mono(12.5)).color(th.c.outline));
                    type_link(ui, th, workspace, fi, &field.type_name, actions);
                    ui.label(RichText::new(">").font(widgets::mono(12.5)).color(th.syntax(Token::Keyword)));
                    ui.spacing_mut().item_spacing.x = 6.0;
                } else {
                    if !field.label.is_empty() {
                        ui.label(RichText::new(&field.label).font(widgets::mono(12.5)).color(th.syntax(Token::Keyword)));
                    }
                    type_link(ui, th, workspace, fi, &field.type_name, actions);
                }
                if let Some(oneof) = &field.oneof {
                    badge(ui, th, &trf("oneof {0}", &[oneof]));
                }
                if field.options.contains("deprecated") {
                    badge(ui, th, &tr("deprecated"));
                }
                if !field.options.is_empty() {
                    ui.label(RichText::new(format!("[{}]", field.options)).font(widgets::mono(11.5)).color(th.c.outline));
                }
            },
            &field.doc,
            ai.get(&key).map(String::as_str),
        );
    }
    more_button(ui, th, message.fields.len(), count, actions);
    let nested: Vec<usize> = workspace.files[fi].messages.iter().enumerate().filter(|(_, m)| m.name.strip_prefix(&format!("{}.", message.name)).is_some_and(|rest| !rest.contains('.'))).map(|(i, _)| i).collect();
    let nested_enums: Vec<usize> = workspace.files[fi].enums.iter().enumerate().filter(|(_, e)| e.name.strip_prefix(&format!("{}.", message.name)).is_some_and(|rest| !rest.contains('.'))).map(|(i, _)| i).collect();
    if !nested.is_empty() || !nested_enums.is_empty() {
        section(ui, th, "NESTED TYPES", nested.len() + nested_enums.len());
        ui.horizontal_wrapped(|ui| {
            for m in nested {
                if widgets::chip(ui, th, Some(icons::DATA_OBJECT), &workspace.files[fi].messages[m].name, false).clicked() {
                    actions.push(Action::Go(Item::Message(fi, m)));
                }
            }
            for e in nested_enums {
                if widgets::chip(ui, th, Some(icons::LIST), &workspace.files[fi].enums[e].name, false).clicked() {
                    actions.push(Action::Go(Item::Enum(fi, e)));
                }
            }
        });
    }
    if !message.reserved.is_empty() || !message.options.is_empty() {
        section(ui, th, "OPTIONS AND RESERVED", 0);
        ui.horizontal_wrapped(|ui| {
            for text in message.options.iter().chain(&message.reserved) {
                badge(ui, th, text);
            }
        });
    }
    uses_section(ui, th, workspace, Item::Message(fi, mi), more, actions);
}

fn enum_body(ui: &mut Ui, th: &Theme, workspace: &Workspace, fi: usize, ei: usize, ai: &HashMap<String, String>, more: usize, actions: &mut Vec<Action>) {
    use crate::core::syntax::Token;
    let e = &workspace.files[fi].enums[ei];
    section(ui, th, "VALUES", e.values.len());
    let count = shown(e.values.len(), more);
    for value in &e.values[..count] {
        let key = format!("value {}.{}", e.name, value.name);
        entry_card(
            ui,
            th,
            |ui| {
                egui::Frame::NONE.fill(th.c.surface_container_high).corner_radius(CornerRadius::same(4)).inner_margin(Margin::symmetric(6, 1)).show(ui, |ui| {
                    ui.label(RichText::new(&value.number).font(widgets::mono(12.0)).color(th.syntax(Token::Number)));
                });
                ui.label(RichText::new(&value.name).font(widgets::mono(13.0)).color(th.syntax(Token::Constant)));
                if !value.options.is_empty() {
                    ui.label(RichText::new(format!("[{}]", value.options)).font(widgets::mono(11.5)).color(th.c.outline));
                }
            },
            &value.doc,
            ai.get(&key).map(String::as_str),
        );
    }
    more_button(ui, th, e.values.len(), count, actions);
    uses_section(ui, th, workspace, Item::Enum(fi, ei), more, actions);
}

fn rpc_signature(ui: &mut Ui, th: &Theme, workspace: &Workspace, fi: usize, rpc: &schema::Rpc, actions: &mut Vec<Action>) {
    use crate::core::syntax::Token;
    if rpc.client_streaming {
        ui.label(RichText::new("stream").font(widgets::mono(12.5)).color(th.syntax(Token::Keyword)));
    }
    type_link(ui, th, workspace, fi, &rpc.request, actions);
    ui.label(RichText::new(icons::ARROW_FORWARD).font(widgets::icon_font(14.0)).color(th.c.outline));
    if rpc.server_streaming {
        ui.label(RichText::new("stream").font(widgets::mono(12.5)).color(th.syntax(Token::Keyword)));
    }
    type_link(ui, th, workspace, fi, &rpc.response, actions);
}

fn service_body(ui: &mut Ui, th: &Theme, workspace: &Workspace, fi: usize, si: usize, ai: &HashMap<String, String>, more: usize, actions: &mut Vec<Action>) {
    use crate::core::syntax::Token;
    let service = &workspace.files[fi].services[si];
    section(ui, th, "RPCS", service.rpcs.len());
    let count = shown(service.rpcs.len(), more);
    for (ri, rpc) in service.rpcs.iter().enumerate().take(count) {
        let key = format!("rpc {}.{}", service.name, rpc.name);
        entry_card(
            ui,
            th,
            |ui| {
                let response = ui.add(egui::Label::new(RichText::new(&rpc.name).font(FontId::new(14.0, super::theme::medium())).color(th.syntax(Token::Function))).sense(Sense::click()));
                if response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if response.clicked() {
                    actions.push(Action::Go(Item::Rpc(fi, si, ri)));
                }
                rpc_signature(ui, th, workspace, fi, rpc, actions);
                for option in &rpc.options {
                    badge(ui, th, option);
                }
            },
            &rpc.doc,
            ai.get(&key).map(String::as_str),
        );
    }
    more_button(ui, th, service.rpcs.len(), count, actions);
}

fn rpc_body(ui: &mut Ui, th: &Theme, workspace: &Workspace, fi: usize, si: usize, ri: usize, actions: &mut Vec<Action>) {
    let file = &workspace.files[fi];
    let service = &file.services[si];
    let rpc = &service.rpcs[ri];
    section(ui, th, "SIGNATURE", 0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        rpc_signature(ui, th, workspace, fi, rpc, actions);
        let kind = match (rpc.client_streaming, rpc.server_streaming) {
            (false, false) => "Unary",
            (true, false) => "Client streaming",
            (false, true) => "Server streaming",
            (true, true) => "Bidirectional streaming",
        };
        badge(ui, th, tr(kind));
    });
    ui.horizontal_wrapped(|ui| {
        if widgets::chip(ui, th, Some(icons::HUB), &trf("service {0}", &[&service.name]), false).clicked() {
            actions.push(Action::Go(Item::Service(fi, si)));
        }
    });
    if !rpc.options.is_empty() {
        section(ui, th, "OPTIONS", rpc.options.len());
        for option in &rpc.options {
            ui.label(RichText::new(option).font(widgets::mono(12.0)).color(th.c.on_surface_variant));
        }
    }
    // The request and the response, their fields at a glance.
    for (title, type_name) in [("REQUEST", &rpc.request), ("RESPONSE", &rpc.response)] {
        section(ui, th, title, 0);
        match workspace.resolve(fi, type_name) {
            Some(Item::Message(f, m)) => {
                let message = &workspace.files[f].messages[m];
                entry_card(
                    ui,
                    th,
                    |ui| {
                        type_link(ui, th, workspace, fi, type_name, actions);
                        for field in message.fields.iter().take(12) {
                            badge(ui, th, &format!("{} {}", field.declared_type(), field.name));
                        }
                        if message.fields.len() > 12 {
                            badge(ui, th, &trf("+{0} more", &[&(message.fields.len() - 12).to_string()]));
                        }
                    },
                    &message.doc,
                    None,
                );
            }
            _ => {
                ui.horizontal(|ui| type_link(ui, th, workspace, fi, type_name, actions));
            }
        }
    }
}
