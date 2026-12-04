//! The HTTP Client window, as in Rider: the requests sent from .http files (REST and gRPC), and
//! for the selected one its status, time, size, headers and body. Also the environment chosen
//! for each .http file, and the gRPC requests made from a .proto file's rpcs.

use super::app::{App, Msg, Tool};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::httpfile::{self, HttpResponse};
use crate::core::sdk::{MissingResource, ResourceKind};
use egui::{Align, Align2, Color32, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// A request sent, and its response once it came.
pub struct HttpEntry {
    pub id: u64,
    pub title: String,
    pub method: String,
    /// The address, variables replaced.
    pub url: String,
    pub file: PathBuf,
    /// 0-based line of the request in its file.
    pub line: usize,
    /// The request as sent (method, address, headers, body).
    pub request: String,
    pub sent: Instant,
    /// None while it runs.
    pub result: Option<Result<HttpResponse, String>>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum HttpTab {
    #[default]
    Body,
    Headers,
    Request,
}

#[derive(Default)]
pub struct HttpView {
    /// Newest first.
    pub history: Vec<HttpEntry>,
    pub selected: Option<u64>,
    next_id: u64,
    /// The environment chosen for each .http file.
    pub environments: HashMap<PathBuf, String>,
    /// The environments of an .http file, read again every few seconds.
    names: HashMap<PathBuf, (Instant, Vec<String>)>,
    pub tab: HttpTab,
}

const HISTORY: usize = 60;

fn method_color(th: &Theme, method: &str) -> Color32 {
    match method {
        "GET" => th.c.success,
        "POST" => th.c.warning,
        "PUT" | "PATCH" => th.c.primary,
        "DELETE" => th.c.error,
        "GRPC" => th.c.tertiary,
        _ => th.c.secondary,
    }
}

fn format_size(bytes: usize) -> String {
    if bytes < 1024 { format!("{bytes} B") } else if bytes < 1024 * 1024 { format!("{:.1} KB", bytes as f64 / 1024.0) } else { format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0) }
}

impl App {
    /// The environments of http-client.env.json for an .http file (cached a few seconds).
    pub(super) fn http_environment_names(&mut self, path: &Path) -> Vec<String> {
        let fresh = self.http.names.get(path).is_some_and(|(at, _)| at.elapsed().as_secs() < 3);
        if !fresh {
            let root = self.solution.as_ref().map(|s| s.root.clone());
            let names = httpfile::environments(path, root.as_deref()).into_iter().map(|(n, _)| n).collect();
            self.http.names.insert(path.to_path_buf(), (Instant::now(), names));
        }
        self.http.names.get(path).map(|(_, n)| n.clone()).unwrap_or_default()
    }

    /// The text of a file: the editor's when it is open.
    fn current_text(&self, path: &Path) -> Option<String> {
        match self.docs.iter().find(|d| crate::core::paths::same_path(&d.path, path)) {
            Some(doc) => Some(doc.buffer.text()),
            None => std::fs::read_to_string(path).ok(),
        }
    }

    /// Sends the request of an .http file's line (0-based) and shows it in the HTTP Client.
    pub(super) fn send_http_request(&mut self, path: &Path, line: usize) {
        let Some(text) = self.current_text(path) else { return };
        let file = httpfile::parse(&text);
        let Some(request) = httpfile::request_at(&file, line).cloned() else {
            self.toast("No request here: put the caret on a request (GET https://…).", None);
            return;
        };
        let root = self.solution.as_ref().map(|s| s.root.clone()).or_else(|| path.parent().map(Path::to_path_buf));
        let environment_name = self.http.environments.get(path).cloned();
        let environment = environment_name
            .as_ref()
            .and_then(|name| httpfile::environments(path, root.as_deref()).into_iter().find(|(n, _)| n == name))
            .map(|(_, values)| values)
            .unwrap_or_default();
        let grpcurl = crate::core::toolchain::grpcurl_executable(&self.paths);
        if request.is_grpc() && grpcurl.is_none() {
            let resource = MissingResource {
                kind: ResourceKind::Grpcurl,
                id: "grpcurl".into(),
                title: "grpcurl".into(),
                reason: "Sends the gRPC requests of .http files. Open-source (MIT), downloaded from GitHub into workspace/tools.".into(),
            };
            self.dialog = Some(super::dialogs::Dialog::resources(&[resource]));
            return;
        }
        let id = self.http.next_id;
        self.http.next_id += 1;
        let resolved = httpfile::resolve(&request, path, &file.variables, &environment);
        let summary = |r: &httpfile::ResolvedRequest| {
            let mut text = format!("{} {}\n", r.method, r.url);
            for (key, value) in &r.headers {
                text.push_str(&format!("{key}: {value}\n"));
            }
            if !r.body.is_empty() {
                text.push('\n');
                text.push_str(&r.body);
            }
            text
        };
        let entry = HttpEntry {
            id,
            title: request.title(),
            method: request.method.clone(),
            url: resolved.as_ref().map(|r| r.url.clone()).unwrap_or_else(|_| request.url.clone()),
            file: path.to_path_buf(),
            line: request.line,
            request: resolved.as_ref().map(summary).unwrap_or_default(),
            sent: Instant::now(),
            result: None,
        };
        self.http.history.insert(0, entry);
        self.http.history.truncate(HISTORY);
        self.http.selected = Some(id);
        self.show_tool(Tool::Http);
        let resolved = match resolved {
            Ok(resolved) => resolved,
            Err(error) => {
                if let Some(entry) = self.http.history.first_mut() {
                    entry.result = Some(Err(error));
                }
                return;
            }
        };
        if resolved.method == "GRPC" {
            let service = httpfile::grpc_target(&resolved.url).map(|(_, _, service, _)| service).unwrap_or_default();
            self.spawn(move |tx, ctx| {
                let protos = root.as_deref().map(|root| httpfile::find_service_protos(root, &service)).unwrap_or_default();
                let result = httpfile::send_grpc(grpcurl.as_deref().unwrap_or(Path::new("grpcurl")), &resolved, &protos);
                let _ = tx.send(Msg::HttpDone(id, result));
                ctx.request_repaint();
            });
        } else {
            self.spawn(move |tx, ctx| {
                let _ = tx.send(Msg::HttpDone(id, httpfile::send(&resolved)));
                ctx.request_repaint();
            });
        }
    }

    pub(super) fn http_done(&mut self, id: u64, result: Result<HttpResponse, String>) {
        if let Some(entry) = self.http.history.iter_mut().find(|e| e.id == id) {
            entry.result = Some(result);
        }
    }

    /// A .proto rpc's run icon: a gRPC request for it, added to the project's .http file (made
    /// if needed), with a JSON body to fill.
    pub(super) fn new_grpc_request(&mut self, proto: &Path, line: usize) {
        let Some(text) = self.current_text(proto) else { return };
        let outline = crate::core::proto::outline(&text);
        let Some((service, method, input, _)) = outline.methods.iter().find(|(.., l)| *l == line).cloned() else { return };
        let full_service = match &outline.package {
            Some(package) => format!("{package}.{service}"),
            None => service.clone(),
        };
        // The project the .proto belongs to: its .http file, and its address from launchSettings.
        let project = self.solution.as_ref().and_then(|s| s.projects.iter().filter(|p| proto.starts_with(p.dir())).max_by_key(|p| p.dir().components().count()).cloned());
        let address = project
            .as_ref()
            .and_then(|p| crate::core::runconfig::launch_profiles(&p.path).into_iter().find_map(|profile| profile.application_url))
            .and_then(|urls| {
                let urls: Vec<&str> = urls.split(';').map(str::trim).collect();
                let url = urls.iter().find(|u| u.starts_with("http://")).or(urls.first()).copied()?;
                Some(match url.strip_prefix("https://") {
                    Some(rest) => format!("grpcs://{}", rest.trim_end_matches('/')),
                    None => url.trim_start_matches("http://").trim_end_matches('/').to_string(),
                })
            })
            .unwrap_or_else(|| "localhost:5000".into());
        let target = match &project {
            Some(project) => project.dir().join(format!("{}.http", project.name)),
            None => proto.with_file_name("requests.http"),
        };
        let body = crate::core::proto::json_template(&outline, &input, 0);
        let block = format!("### {service}.{method}\nGRPC {address}/{full_service}/{method}\n\n{body}\n");
        let open = self.docs.iter().position(|d| crate::core::paths::same_path(&d.path, &target));
        match open {
            Some(index) => {
                let doc = &mut self.docs[index];
                let end = doc.buffer.len_chars();
                let text = doc.buffer.text();
                let separator = if text.is_empty() { "" } else if text.ends_with("\n\n") { "" } else if text.ends_with('\n') { "\n" } else { "\n\n" };
                doc.goto_char_range(end..end);
                doc.insert(&format!("{separator}{block}"), false);
            }
            None => {
                let existing = std::fs::read_to_string(&target).unwrap_or_default();
                let separator = if existing.is_empty() || existing.ends_with("\n\n") { "" } else if existing.ends_with('\n') { "\n" } else { "\n\n" };
                if let Err(error) = std::fs::write(&target, format!("{existing}{separator}{block}")) {
                    self.error(format!("{} could not be written: {error}", target.display()));
                    return;
                }
            }
        }
        if self.open_file(&target) {
            if let Some(doc) = self.active_doc() {
                let text = doc.buffer.text();
                let line = text.lines().enumerate().filter(|(_, l)| l.starts_with(&format!("GRPC {address}/{full_service}/{method}"))).map(|(i, _)| i).last().unwrap_or(0);
                doc.goto(line + 1, 0, 0);
            }
        }
        self.toast(format!("gRPC request for {service}.{method} added to {}. Send it with its run icon or Ctrl+Enter.", target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), None);
    }

    /// A first .http file for the solution, with an example of each kind of request.
    fn create_http_file(&mut self) {
        let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else { return };
        let path = root.join("requests.http");
        if !path.exists() {
            let sample = "@host = http://localhost:5000\n\n### A GET request\nGET {{host}}/\nAccept: application/json\n\n### A POST request with a JSON body\nPOST {{host}}/items\nContent-Type: application/json\n\n{\n  \"id\": \"{{$uuid}}\",\n  \"name\": \"Example\"\n}\n\n### A gRPC request (package.Service/Method)\nGRPC localhost:5000/greet.Greeter/SayHello\n\n{\n  \"name\": \"World\"\n}\n";
            if let Err(error) = std::fs::write(&path, sample) {
                self.error(format!("{} could not be written: {error}", path.display()));
                return;
            }
            self.explorer.refresh();
        }
        self.open_file(&path);
    }

    // ------------------------------------------------------------------------- UI

    pub(super) fn http_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let full = ui.available_rect_before_wrap();
        if self.http.history.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space((full.height() * 0.22).max(8.0));
                widgets::icon(ui, icons::API, 36.0, c.outline);
                ui.add_space(4.0);
                widgets::text(ui, "No request sent yet", widgets::title(), c.on_surface);
                widgets::text(ui, "In an .http file, send a request with the run icon next to it or Ctrl+Enter (REST and gRPC).", widgets::small(), c.on_surface_variant);
                ui.add_space(8.0);
                if self.solution.is_some() && widgets::button(ui, &th, widgets::Btn::Tonal, Some(icons::NOTE_ADD), "Open requests.http").clicked() {
                    self.create_http_file();
                }
            });
            return;
        }
        let list_width = (full.width() * 0.3).clamp(190.0, 320.0);
        let list = Rect::from_min_size(full.min, vec2(list_width, full.height()));
        let content = Rect::from_min_max(pos2(list.right() + 1.0, full.top()), full.max);
        ui.painter().vline(list.right(), full.y_range(), Stroke::new(1.0, c.outline_variant));
        let mut resend: Option<(PathBuf, usize)> = None;
        let mut go_to: Option<(PathBuf, usize)> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(list.shrink2(vec2(4.0, 4.0))), |ui| {
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                widgets::text(ui, "History", widgets::label(), c.on_surface_variant);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::icon_button(ui, &th, icons::DELETE_SWEEP, "Clear the history").clicked() {
                        self.http.history.clear();
                        self.http.selected = None;
                    }
                });
            });
            egui::ScrollArea::vertical().id_salt("http-history").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for entry in &self.http.history {
                    let selected = self.http.selected == Some(entry.id);
                    let (rect, row) = widgets::row(ui, &th, ("http", entry.id), 40.0, selected);
                    let fg = if selected { c.on_secondary_container } else { c.on_surface };
                    let method = if entry.method == "DELETE" { "DEL" } else { entry.method.as_str() };
                    ui.painter().text(pos2(rect.left() + 8.0, rect.top() + 13.0), Align2::LEFT_CENTER, method, widgets::mono(11.0), method_color(&th, &entry.method));
                    widgets::paint_text_clipped(ui, pos2(rect.left() + 50.0, rect.top() + 13.0), rect.width() - 56.0, &entry.title, widgets::label(), fg);
                    let (status, color) = match &entry.result {
                        None => (format!("Sending… {:.1}s", entry.sent.elapsed().as_secs_f32()), c.on_surface_variant),
                        Some(Ok(response)) => (format!("{}  ·  {} ms  ·  {}", response.status, response.millis, format_size(response.size)), if response.success { c.success } else { c.error }),
                        Some(Err(_)) => ("Failed".to_string(), c.error),
                    };
                    widgets::paint_text_clipped(ui, pos2(rect.left() + 50.0, rect.top() + 29.0), rect.width() - 56.0, &status, widgets::small(), color);
                    if row.clicked() {
                        self.http.selected = Some(entry.id);
                    }
                    if row.double_clicked() {
                        go_to = Some((entry.file.clone(), entry.line));
                    }
                }
            });
        });
        let running = self.http.history.iter().any(|e| e.result.is_none());
        if running {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(content.shrink2(vec2(10.0, 6.0))).layout(Layout::top_down(Align::Min)), |ui| {
            let Some(entry) = self.http.selected.and_then(|id| self.http.history.iter().find(|e| e.id == id)) else {
                widgets::text(ui, "Choose a request.", widgets::body(), c.outline);
                return;
            };
            // The request and its status.
            ui.horizontal(|ui| {
                widgets::text(ui, &entry.method, widgets::mono(13.0), method_color(&th, &entry.method));
                ui.add_space(4.0);
                let width = (ui.available_width() - 330.0).max(80.0);
                let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
                widgets::paint_text_clipped(ui, pos2(rect.left(), rect.center().y), rect.width(), &entry.url, widgets::mono(13.0), c.on_surface);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::icon_button(ui, &th, icons::OPEN_IN_NEW, "Go to the request").clicked() {
                        go_to = Some((entry.file.clone(), entry.line));
                    }
                    ui.add_enabled_ui(entry.result.is_some(), |ui| {
                        if widgets::icon_button(ui, &th, icons::REFRESH, "Send again").clicked() {
                            resend = Some((entry.file.clone(), entry.line));
                        }
                    });
                    if let Some(Ok(response)) = &entry.result {
                        if widgets::icon_button(ui, &th, icons::CONTENT_COPY, "Copy the body").clicked() {
                            ui.ctx().copy_text(response.pretty_body());
                        }
                        widgets::text(ui, format!("{} ms  ·  {}", response.millis, format_size(response.size)), widgets::small(), c.on_surface_variant);
                        let color = if response.success { c.success } else { c.error };
                        widgets::badge(ui, &response.status, Theme::alpha(color, 0.18), color);
                    }
                });
            });
            ui.add_space(2.0);
            let headers = match &entry.result {
                Some(Ok(response)) => response.headers.len(),
                _ => 0,
            };
            ui.horizontal(|ui| {
                for (tab, label) in [(HttpTab::Body, "Body".to_string()), (HttpTab::Headers, format!("Headers ({headers})")), (HttpTab::Request, "Request".to_string())] {
                    if widgets::chip(ui, &th, None, &label, self.http.tab == tab).clicked() {
                        self.http.tab = tab;
                    }
                }
            });
            ui.add_space(4.0);
            let mono = widgets::mono(13.0);
            egui::ScrollArea::both().id_salt(("http-body", entry.id)).auto_shrink([false, false]).show(ui, |ui| match (&entry.result, self.http.tab) {
                (_, HttpTab::Request) => {
                    let mut text = entry.request.as_str();
                    ui.add(egui::TextEdit::multiline(&mut text).font(mono).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
                }
                (None, _) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        widgets::text(ui, "Waiting for the response…", widgets::body(), c.on_surface_variant);
                    });
                }
                (Some(Err(error)), _) => {
                    ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::body()).color(c.error)).wrap());
                }
                (Some(Ok(response)), HttpTab::Headers) => {
                    egui::Grid::new(("http-headers", entry.id)).num_columns(2).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
                        for (key, value) in &response.headers {
                            ui.label(egui::RichText::new(key).font(mono.clone()).color(th.syntax(crate::core::syntax::Token::Property)));
                            ui.add(egui::Label::new(egui::RichText::new(value).font(mono.clone()).color(c.on_surface)).selectable(true));
                            ui.end_row();
                        }
                    });
                    if response.headers.is_empty() {
                        widgets::text(ui, "No headers.", widgets::small(), c.outline);
                    }
                }
                (Some(Ok(response)), HttpTab::Body) => {
                    let body = response.pretty_body();
                    if body.is_empty() {
                        widgets::text(ui, "Empty body.", widgets::small(), c.outline);
                    } else {
                        // Very large bodies are cut: the copy button gives all of it.
                        const SHOWN: usize = 400 * 1024;
                        let cut = body.len() > SHOWN;
                        let end = (0..=SHOWN.min(body.len())).rev().find(|&i| body.is_char_boundary(i)).unwrap_or(0);
                        let mut text = if cut { &body[..end] } else { body.as_str() };
                        ui.add(egui::TextEdit::multiline(&mut text).font(mono).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
                        if cut {
                            widgets::text(ui, format!("Showing the first {} of {}. Copy the body to get all of it.", format_size(SHOWN), format_size(body.len())), widgets::small(), c.outline);
                        }
                    }
                }
            });
        });
        ui.allocate_rect(full, Sense::hover());
        if let Some((path, line)) = resend {
            self.send_http_request(&path, line);
        }
        if let Some((path, line)) = go_to {
            self.open_at(&path, line + 1, 0, 0);
        }
    }
}
