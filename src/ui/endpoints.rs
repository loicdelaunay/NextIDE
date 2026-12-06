//! The "Endpoints" tool window, as in Rider: the HTTP endpoints of the solution (controller
//! actions, minimal APIs, gRPC rpcs) with their method, route, handler and project, a filter,
//! and per endpoint "Generate request" (into the project's .http file, against the address of
//! its launch profile) and "Send".

use super::app::App;
use super::httpclient::send;
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::endpoints::{self, Endpoint, EndpointKind};
use crate::core::i18n::{tr, trf};
use egui::{Align, Align2, Color32, Layout, Rect, Sense, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct EndpointsView {
    pub list: Vec<Endpoint>,
    /// Projects being scanned.
    scanning: usize,
    /// The solution the list was made for.
    scanned_for: Option<PathBuf>,
    pub filter: String,
    /// Only one kind of endpoint.
    pub kind: Option<EndpointKind>,
    selected: Option<usize>,
}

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

/// The address a project listens on, from its launch profiles (http first).
pub(super) fn project_base_url(project: &Path) -> String {
    crate::core::runconfig::launch_profiles(project)
        .into_iter()
        .find_map(|profile| profile.application_url)
        .and_then(|urls| {
            let urls: Vec<String> = urls.split(';').map(|u| u.trim().trim_end_matches('/').to_string()).filter(|u| !u.is_empty()).collect();
            urls.iter().find(|u| u.starts_with("http://")).or(urls.first()).cloned()
        })
        .map(|url| url.replace("://*", "://localhost").replace("://+", "://localhost").replace("://0.0.0.0", "://localhost"))
        .unwrap_or_else(|| "http://localhost:5000".into())
}

/// The run icons of a C# file's endpoints (one per line: "PUT, PATCH /api/items/{id}").
pub fn run_marks(text: &str, path: &Path) -> Vec<super::editor::RunMark> {
    let (found, _) = endpoints::scan_csharp(text, path, path);
    let mut marks: Vec<super::editor::RunMark> = Vec::new();
    for endpoint in found {
        let line = endpoint.line.saturating_sub(1);
        match marks.iter_mut().find(|m| m.line == line) {
            Some(mark) => {
                let (methods, route) = mark.title.split_once(' ').map(|(m, r)| (m.to_string(), r.to_string())).unwrap_or_default();
                if !methods.split(", ").any(|m| m == endpoint.method) && route == endpoint.route {
                    mark.title = format!("{methods}, {} {route}", endpoint.method);
                }
            }
            None => marks.push(super::editor::RunMark { line, title: format!("{} {}", endpoint.method, endpoint.route), rpc: false }),
        }
    }
    marks
}

enum Action {
    Open(PathBuf, usize),
    Generate(usize, bool),
    Select(usize),
}

impl App {
    /// Scans the .NET projects of the solution for endpoints, in the background.
    pub(super) fn scan_endpoints(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        self.endpoints.scanned_for = Some(solution.path.clone());
        self.endpoints.list.clear();
        self.endpoints.selected = None;
        for project in solution.projects.iter().filter(|p| p.is_dotnet()).cloned() {
            self.endpoints.scanning += 1;
            self.spawn(move |tx, ctx| {
                let found = endpoints::scan_project(&project);
                let path = project.path.clone();
                send(tx, ctx, move |app| {
                    app.endpoints.scanning = app.endpoints.scanning.saturating_sub(1);
                    app.endpoints.list.retain(|e| e.project != path);
                    app.endpoints.list.extend(found);
                    app.endpoints.list.sort_by(|a, b| a.project.cmp(&b.project).then_with(|| a.route.cmp(&b.route)));
                });
            });
        }
    }

    /// A file was saved: its project's endpoints may have changed.
    pub(super) fn endpoints_file_saved(&mut self, path: &Path) {
        if self.endpoints.scanned_for.is_none() || !matches!(path.extension().and_then(|e| e.to_str()), Some("cs" | "proto")) {
            return;
        }
        let Some(project) = self.solution.as_ref().and_then(|s| s.projects.iter().filter(|p| p.is_dotnet() && path.starts_with(p.dir())).max_by_key(|p| p.dir().components().count()).cloned()) else { return };
        self.endpoints.scanning += 1;
        self.spawn(move |tx, ctx| {
            let found = endpoints::scan_project(&project);
            let path = project.path.clone();
            send(tx, ctx, move |app| {
                app.endpoints.scanning = app.endpoints.scanning.saturating_sub(1);
                app.endpoints.list.retain(|e| e.project != path);
                app.endpoints.list.extend(found);
                app.endpoints.list.sort_by(|a, b| a.project.cmp(&b.project).then_with(|| a.route.cmp(&b.route)));
            });
        });
    }

    /// "Generate request" (and send it): a request for the endpoint in its project's .http
    /// file, or the one already there.
    fn generate_endpoint_request(&mut self, endpoint: &Endpoint, send_it: bool) {
        let project = self.solution.as_ref().and_then(|s| s.projects.iter().find(|p| p.path == endpoint.project).cloned());
        let target = match &project {
            Some(project) => project.dir().join(format!("{}.http", project.name)),
            None => endpoint.file.with_file_name("requests.http"),
        };
        let base = project_base_url(&endpoint.project);
        let block = endpoints::request_block(endpoint, &base);
        let request_line = block.lines().find(|l| crate::core::httpfile::METHODS.iter().any(|m| l.starts_with(&format!("{m} ")))).unwrap_or("").to_string();
        let existing = self.current_text(&target).unwrap_or_default();
        let line = match existing.lines().position(|l| l.trim() == request_line) {
            Some(line) => {
                self.open_at(&target, line + 1, 0, 0);
                if !send_it {
                    self.toast(trf("The request is already in {0}.", &[&target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]), None);
                }
                Some(line)
            }
            None => {
                if !self.append_to_http_file(&target, &block, &request_line) {
                    return;
                }
                if !send_it {
                    self.toast(trf("Request added to {0}: send it with its run icon or Ctrl+Enter.", &[&target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]), None);
                }
                self.current_text(&target).and_then(|t| t.lines().enumerate().filter(|(_, l)| l.trim() == request_line).map(|(i, _)| i).last())
            }
        };
        if let (true, Some(line)) = (send_it, line) {
            self.send_http_request(&target, line);
        }
    }

    /// The run icon of an endpoint in a C# file: send a request to it.
    pub(super) fn send_endpoint_at(&mut self, file: &Path, line: usize) {
        let Some(text) = self.current_text(file) else { return };
        let project = self.solution.as_ref().and_then(|s| s.projects.iter().filter(|p| file.starts_with(p.dir())).max_by_key(|p| p.dir().components().count()).map(|p| p.path.clone())).unwrap_or_default();
        let (found, _) = endpoints::scan_csharp(&text, file, &project);
        let mut at_line: Vec<Endpoint> = found.into_iter().filter(|e| e.line == line + 1).collect();
        at_line.sort_by_key(|e| e.method != "GET");
        match at_line.into_iter().next() {
            Some(endpoint) => self.generate_endpoint_request(&endpoint, true),
            None => self.toast("No endpoint on this line.", None),
        }
    }

    pub(super) fn endpoints_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let solution = self.solution.as_ref().map(|s| s.path.clone());
        if solution.is_some() && self.endpoints.scanned_for != solution && self.endpoints.scanning == 0 {
            self.scan_endpoints();
        }
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            if widgets::icon_button(ui, &th, icons::REFRESH, "Look for endpoints again").clicked() {
                self.scan_endpoints();
            }
            ui.add_space(6.0);
            widgets::text_field(ui, &th, &mut self.endpoints.filter, "Filter: method, route, handler", Some(icons::SEARCH), 260.0, true);
            ui.add_space(6.0);
            for (kind, label) in [(None, "All"), (Some(EndpointKind::Controller), "Controllers"), (Some(EndpointKind::MinimalApi), "Minimal APIs"), (Some(EndpointKind::Grpc), "gRPC")] {
                if widgets::chip(ui, &th, None, label, self.endpoints.kind == kind).clicked() {
                    self.endpoints.kind = kind;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                if self.endpoints.scanning > 0 {
                    ui.spinner();
                } else {
                    widgets::text(ui, trf("{0} endpoint(s)", &[&self.endpoints.list.len().to_string()]), widgets::small(), c.outline);
                }
            });
        });
        widgets::divider(ui, &th);
        let words: Vec<String> = self.endpoints.filter.to_lowercase().split_whitespace().map(str::to_string).collect();
        let visible: Vec<usize> = (0..self.endpoints.list.len())
            .filter(|&i| {
                let e = &self.endpoints.list[i];
                let haystack = format!("{} {} {}", e.method, e.route, e.handler).to_lowercase();
                self.endpoints.kind.is_none_or(|k| k == e.kind) && words.iter().all(|w| haystack.contains(w))
            })
            .collect();
        if visible.is_empty() {
            let (title, detail) = if solution.is_none() {
                ("No project open", "Open a solution with an ASP.NET Core project.")
            } else if self.endpoints.scanning > 0 {
                ("Looking for endpoints…", "")
            } else if self.endpoints.list.is_empty() {
                ("No endpoint found", "Controller actions ([HttpGet]…), minimal APIs (app.MapGet…) and gRPC services (MapGrpcService) show here.")
            } else {
                ("No endpoint matches the filter", "")
            };
            super::panels::empty_state(ui, &th, icons::LAN, title, detail);
            return;
        }
        let full = ui.available_rect_before_wrap();
        let width = full.width();
        let columns = [8.0, 78.0, 78.0 + width * 0.38, 78.0 + width * 0.38 + width * 0.32];
        // Header.
        let (header, _) = ui.allocate_exact_size(vec2(width, widgets::dense(22.0)), Sense::hover());
        for (x, label) in columns.iter().zip(["Method", "Route", "Handler", "Project"]) {
            ui.painter().text(pos2(header.left() + x, header.center().y), Align2::LEFT_CENTER, tr(label), widgets::label_small(), c.on_surface_variant);
        }
        let names: std::collections::HashMap<PathBuf, String> = self.solution.as_ref().map(|s| s.projects.iter().map(|p| (p.path.clone(), p.name.clone())).collect()).unwrap_or_default();
        let mut action: Option<Action> = None;
        egui::ScrollArea::vertical().id_salt("endpoints").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), visible.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for &index in &visible[range] {
                let endpoint = &self.endpoints.list[index];
                let selected = self.endpoints.selected == Some(index);
                let (rect, response) = widgets::row(ui, &th, ("endpoint", index), 24.0, selected);
                let mid = rect.center().y;
                let painter = ui.painter();
                painter.text(pos2(rect.left() + columns[0], mid), Align2::LEFT_CENTER, &endpoint.method, widgets::mono(11.5), method_color(&th, &endpoint.method));
                let route_width = columns[2] - columns[1] - 8.0;
                widgets::paint_text_clipped(ui, pos2(rect.left() + columns[1], mid), route_width, &endpoint.route, widgets::mono(12.0), c.on_surface);
                // The handler is a link to the source.
                let handler_rect = Rect::from_min_max(pos2(rect.left() + columns[2], rect.top()), pos2(rect.left() + columns[3] - 8.0, rect.bottom()));
                let handler_hit = ui.interact(handler_rect, ui.scope_id().with(("endpoint-handler", index)), Sense::click());
                let handler_color = if handler_hit.hovered() { c.primary } else { c.on_surface_variant };
                let label = if endpoint.handler.is_empty() { "—" } else { endpoint.handler.as_str() };
                widgets::paint_text_clipped(ui, pos2(handler_rect.left(), mid), handler_rect.width(), label, widgets::body(), handler_color);
                if handler_hit.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("{}:{}", endpoint.file.display(), endpoint.line)).clicked() {
                    action = Some(Action::Open(endpoint.file.clone(), endpoint.line));
                }
                let project = names.get(&endpoint.project).cloned().unwrap_or_default();
                let mut right = rect.right() - 8.0;
                let mut on_button = None;
                if response.hovered() || selected {
                    for (glyph, tip, send_it) in [(icons::SEND, "Send a request", true), (icons::NOTE_ADD, "Generate a request in the project's .http file", false)] {
                        let button = Rect::from_center_size(pos2(right - 11.0, mid), vec2(22.0, 22.0));
                        let hit = ui.interact(button, ui.scope_id().with(("endpoint-action", index, send_it)), Sense::click());
                        if hit.hovered() {
                            ui.painter().rect_filled(button, 6.0, Theme::alpha(c.on_surface, 0.10));
                        }
                        ui.painter().text(button.center(), Align2::CENTER_CENTER, glyph, widgets::icon_font(17.0), if send_it { c.success } else { c.primary });
                        // The row lies under the button: its click counts where the pointer is.
                        let pressed_here = response.clicked() && response.interact_pointer_pos().is_some_and(|p| button.contains(p));
                        if hit.on_hover_text(tr(tip)).clicked() || pressed_here {
                            on_button = Some(send_it);
                        }
                        right -= 26.0;
                    }
                }
                widgets::paint_text_clipped(ui, pos2(rect.left() + columns[3], mid), (right - rect.left() - columns[3]).max(10.0), &project, widgets::small(), c.outline);
                if let Some(send_it) = on_button {
                    action = Some(Action::Generate(index, send_it));
                } else if response.double_clicked() {
                    action = Some(Action::Open(endpoint.file.clone(), endpoint.line));
                } else if response.clicked() {
                    action = Some(Action::Select(index));
                }
                response.context_menu(|ui| {
                    if widgets::menu_item(ui, &th, icons::SEND, "Send a request", "", true) {
                        action = Some(Action::Generate(index, true));
                    }
                    if widgets::menu_item(ui, &th, icons::NOTE_ADD, "Generate a request", "", true) {
                        action = Some(Action::Generate(index, false));
                    }
                    if widgets::menu_item(ui, &th, icons::OPEN_IN_NEW, "Go to the source", "", true) {
                        action = Some(Action::Open(endpoint.file.clone(), endpoint.line));
                    }
                    if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy the route", "", true) {
                        ui.ctx().copy_text(endpoint.route.clone());
                    }
                });
            }
        });
        match action {
            Some(Action::Open(file, line)) => {
                self.open_at(&file, line, 0, 0);
            }
            Some(Action::Generate(index, send_it)) => {
                if let Some(endpoint) = self.endpoints.list.get(index).cloned() {
                    self.generate_endpoint_request(&endpoint, send_it);
                }
            }
            Some(Action::Select(index)) => self.endpoints.selected = Some(index),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls() {
        let dir = std::env::temp_dir().join(format!("nextide-endpoint-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Properties")).unwrap();
        std::fs::write(dir.join("Properties/launchSettings.json"), r#"{ "profiles": { "https": { "commandName": "Project", "applicationUrl": "https://localhost:7080;http://localhost:5080/" } } }"#).unwrap();
        assert_eq!(project_base_url(&dir.join("Api.csproj")), "http://localhost:5080");
        assert_eq!(project_base_url(&dir.join("none/X.csproj")), "http://localhost:5000");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
