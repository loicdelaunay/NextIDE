//! Tool windows, as in Rider: docked on the left, on the right or at the bottom, or detached
//! into windows of their own. A right click on a tool window's button, tab or header moves it,
//! detaches it or docks it back; dragging a button or a tab onto a side of the window moves it
//! there, dropping it in the middle detaches it. Closing a detached window docks it back.

use super::app::{App, Log};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::db::keys;
use crate::core::toollayout::{Anchor, Geometry, Tool};
use egui::{pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Layout, Margin, Rect, Response, Sense, Stroke, Ui, UiBuilder};

/// Something to do with a tool window, picked in its menu or by a drop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ToolAction {
    Show(Tool),
    Hide(Tool),
    Move(Tool, Anchor),
    Float(Tool),
    Dock(Tool),
    Reset,
}

pub fn tool_icon(tool: Tool) -> &'static str {
    match tool {
        Tool::Explorer => icons::FOLDER,
        Tool::Search => icons::SEARCH,
        Tool::NuGet => icons::PACKAGE_2,
        Tool::Chat => icons::SMART_TOY,
        Tool::Problems => icons::ERROR,
        Tool::Build => icons::CONSTRUCTION,
        Tool::Run => icons::PLAY_ARROW,
        Tool::Debug => icons::BUG_REPORT,
        Tool::Usages => icons::MANAGE_SEARCH,
        Tool::Tests => icons::SCIENCE,
        Tool::Coverage => icons::FACT_CHECK,
        Tool::Profiler => icons::SPEED,
        Tool::Security => icons::SHIELD,
        Tool::Tools => icons::BUILD,
        Tool::Database => icons::DATABASE,
        Tool::Docker => icons::DIRECTIONS_BOAT,
        Tool::Http => icons::API,
        Tool::Endpoints => icons::LAN,
        Tool::Remote => icons::DNS,
        Tool::Git => icons::ACCOUNT_TREE,
        Tool::Terminal => icons::TERMINAL,
        Tool::Todo => icons::CHECKLIST,
        Tool::Hierarchy => icons::SCHEMA,
        Tool::Assemblies => icons::LIBRARY_BOOKS,
    }
}

/// Tool windows that paint their own title bar (the others get one when they are not tabs).
fn has_own_header(tool: Tool) -> bool {
    matches!(tool, Tool::Explorer | Tool::Search | Tool::NuGet | Tool::Chat)
}

const FLOATING_MIN: [f32; 2] = [300.0, 200.0];

impl App {
    // ------------------------------------------------------------------- state

    pub(super) fn show_tool(&mut self, tool: Tool) {
        self.layout.show(tool);
        if tool == Tool::Search {
            self.search.focus = true;
        }
        if self.layout.is_floating(tool) {
            // Already in its own window: bring that window to the front.
            self.ctx.send_viewport_cmd_to(floating_id(tool), egui::ViewportCommand::Focus);
        }
        self.save_layout();
    }

    pub(super) fn toggle_tool(&mut self, tool: Tool) {
        self.layout.toggle(tool);
        if tool == Tool::Search && self.layout.visible(tool) {
            self.search.focus = true;
        }
        self.save_layout();
    }

    /// The bottom, both halves: hidden when one is shown, else shown (the halves that have
    /// tool windows).
    pub(super) fn toggle_bottom(&mut self) {
        let open = self.layout.is_open(Anchor::Bottom) || self.layout.is_open(Anchor::BottomRight);
        for anchor in [Anchor::Bottom, Anchor::BottomRight] {
            self.layout.set_open(anchor, !open && !self.layout.docked(anchor).is_empty());
        }
        self.save_layout();
    }

    pub(super) fn save_layout(&mut self) {
        self.db.set_setting(keys::TOOL_LAYOUT, &self.layout.to_json());
        self.layout_saved_at = None;
    }

    pub(super) fn apply_tool_action(&mut self, action: ToolAction) {
        match action {
            ToolAction::Show(tool) => self.show_tool(tool),
            ToolAction::Hide(tool) => {
                if self.layout.is_floating(tool) {
                    self.layout.toggle(tool);
                } else if self.layout.visible(tool) {
                    self.layout.set_open(self.layout.anchor(tool), false);
                }
                self.save_layout();
            }
            ToolAction::Move(tool, anchor) => {
                self.layout.move_to(tool, anchor, None);
                self.save_layout();
            }
            ToolAction::Float(tool) => {
                self.layout.float(tool);
                self.save_layout();
            }
            ToolAction::Dock(tool) => {
                self.layout.dock(tool);
                self.save_layout();
            }
            ToolAction::Reset => {
                self.layout.reset();
                self.save_layout();
            }
        }
    }

    /// Number shown on a tool window's button (problems, usages, failed tests…).
    pub(super) fn tool_badge(&self, th: &Theme, tool: Tool) -> Option<(usize, Color32)> {
        match tool {
            Tool::Problems => {
                let (errors, warnings) = self.problem_counts();
                if errors > 0 {
                    Some((errors, th.c.error))
                } else if warnings > 0 {
                    Some((warnings, th.c.warning))
                } else {
                    None
                }
            }
            Tool::Usages => (!self.usages.1.is_empty()).then_some((self.usages.1.len(), th.c.primary)),
            Tool::Tests => self.tests_badge(th),
            Tool::Security => self.security_badge(th),
            Tool::Git => self.git_badge(th),
            Tool::NuGet => {
                let updates: usize = self.nuget.updates.values().map(Vec::len).sum();
                (updates > 0).then_some((updates, th.c.error))
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------------ content

    /// The content of a tool window, wherever it is.
    pub(super) fn tool_body(&mut self, ui: &mut Ui, tool: Tool) {
        let th = self.th.clone();
        match tool {
            Tool::Explorer => self.explorer_panel(ui),
            Tool::Search => self.search_panel(ui),
            Tool::NuGet => self.nuget_panel(ui),
            Tool::Chat => self.chat_panel(ui, &th),
            Tool::Problems => self.problems_panel(ui),
            Tool::Build => self.log_panel(ui, Log::Build),
            Tool::Run => self.log_panel(ui, Log::Run),
            Tool::Tools => self.log_panel(ui, Log::Tools),
            Tool::Usages => self.usages_panel(ui),
            Tool::Debug => self.debug_panel(ui),
            Tool::Tests => self.tests_panel(ui),
            Tool::Coverage => self.coverage_panel(ui),
            Tool::Profiler => self.profiler_panel(ui),
            Tool::Security => self.security_panel(ui),
            Tool::Database => self.database_panel(ui),
            Tool::Docker => self.docker_panel(ui),
            Tool::Http => self.http_panel(ui),
            Tool::Endpoints => self.endpoints_panel(ui),
            Tool::Remote => self.remote_panel(ui),
            Tool::Git => self.git_panel(ui),
            Tool::Terminal => self.terminal_panel(ui),
            Tool::Todo => self.todo_panel(ui),
            Tool::Hierarchy => self.hierarchy_panel(ui),
            Tool::Assemblies => self.assemblies_panel(ui),
        }
    }

    /// Buttons at the right of a tool window's title bar: its own actions, the layout menu, hide.
    fn tool_header_actions(&mut self, ui: &mut Ui, th: &Theme, tool: Tool, actions: &mut Vec<ToolAction>) {
        if widgets::icon_button(ui, th, icons::REMOVE, "Hide").clicked() {
            actions.push(ToolAction::Hide(tool));
        }
        let options = widgets::icon_button(ui, th, icons::MORE_VERT, "Move, detach…");
        egui::Popup::menu(&options).show(|ui| self.tool_menu_items(ui, th, tool, actions));
        let log = match tool {
            Tool::Build => Some(Log::Build),
            Tool::Run => Some(Log::Run),
            Tool::Tools => Some(Log::Tools),
            _ => None,
        };
        if let Some(log) = log {
            if widgets::icon_button(ui, th, icons::DELETE_SWEEP, "Clear").clicked() {
                self.log(log).clear();
            }
            if widgets::icon_button(ui, th, icons::CONTENT_COPY, "Copy all").clicked() {
                let text = self.log(log).iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join("\n");
                ui.ctx().copy_text(text);
            }
        }
    }

    /// "Move to", "Detach", "Dock"… for `tool`.
    pub(super) fn tool_menu_items(&self, ui: &mut Ui, th: &Theme, tool: Tool, actions: &mut Vec<ToolAction>) {
        ui.set_min_width(230.0);
        let floating = self.layout.is_floating(tool);
        let anchor = self.layout.anchor(tool);
        if floating {
            if widgets::menu_item(ui, th, icons::DOCK_TO_BOTTOM, "Dock", "", true) {
                actions.push(ToolAction::Dock(tool));
                ui.close();
            }
        } else if widgets::menu_item(ui, th, icons::OPEN_IN_NEW, "Detach into a window", "", true) {
            actions.push(ToolAction::Float(tool));
            ui.close();
        }
        for (target, glyph) in [(Anchor::Left, icons::LEFT_PANEL_OPEN), (Anchor::Right, icons::RIGHT_PANEL_OPEN), (Anchor::Bottom, icons::DOCK_TO_BOTTOM), (Anchor::BottomRight, icons::VERTICAL_SPLIT)] {
            let here = anchor == target && !floating;
            if widgets::menu_item(ui, th, glyph, &format!("Move to the {}", target.label().to_lowercase()), "", !here) {
                actions.push(ToolAction::Move(tool, target));
                ui.close();
            }
        }
        if self.layout.visible(tool) && widgets::menu_item(ui, th, icons::REMOVE, "Hide", "", true) {
            actions.push(ToolAction::Hide(tool));
            ui.close();
        }
        ui.separator();
        if widgets::menu_item(ui, th, icons::RESTART_ALT, "Reset the tool window layout", "", true) {
            actions.push(ToolAction::Reset);
            ui.close();
        }
    }

    /// A tool window's button or tab: right click for its menu, drag to move it.
    fn tool_handle(&self, ui: &mut Ui, th: &Theme, tool: Tool, response: &Response, actions: &mut Vec<ToolAction>) {
        // The same widget also senses drags, so its clicks and right clicks keep working.
        let response = response.interact(Sense::click_and_drag());
        response.context_menu(|ui| self.tool_menu_items(ui, th, tool, actions));
        if response.drag_started() || response.dragged() {
            egui::DragAndDrop::set_payload(ui.ctx(), tool);
        }
    }

    // ------------------------------------------------------------------- stripes

    /// Left stripe: the tool windows docked on the left, then a button for the bottom ones.
    pub(super) fn rail(&mut self, ui: &mut Ui, th: &Theme) {
        let mut actions = Vec::new();
        ui.add_space(if widgets::super_compact() { 4.0 } else { 8.0 });
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            for tool in self.layout.docked(Anchor::Left) {
                let response = widgets::rail_item(ui, th, tool_icon(tool), tool.title(), self.layout.visible(tool));
                self.paint_rail_badge(ui, th, tool, &response);
                if response.clicked() {
                    actions.push(if self.layout.visible(tool) { ToolAction::Hide(tool) } else { ToolAction::Show(tool) });
                }
                self.tool_handle(ui, th, tool, &response, &mut actions);
            }
            if !self.missing.is_empty() {
                ui.add_space(8.0);
                if widgets::icon_button_tonal(ui, th, icons::CLOUD_DOWNLOAD, &crate::core::i18n::trf("{0} resource(s) needed by this solution", &[&self.missing.len().to_string()]), th.c.tertiary_container, th.c.on_tertiary_container).clicked() {
                    self.dialog = Some(super::dialogs::Dialog::resources(&self.missing));
                }
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            ui.add_space(10.0);
            if !self.layout.docked(Anchor::Bottom).is_empty() || !self.layout.docked(Anchor::BottomRight).is_empty() {
                let open = self.layout.is_open(Anchor::Bottom) || self.layout.is_open(Anchor::BottomRight);
                let glyph = if open { icons::KEYBOARD_ARROW_DOWN } else { icons::DOCK_TO_BOTTOM };
                if widgets::icon_button(ui, th, glyph, "Toggle the tool windows").clicked() {
                    self.toggle_bottom();
                }
            }
        });
        for action in actions {
            self.apply_tool_action(action);
        }
    }

    fn paint_rail_badge(&self, ui: &Ui, th: &Theme, tool: Tool, response: &Response) {
        let Some((count, color)) = self.tool_badge(th, tool).filter(|b| b.0 > 0) else { return };
        // Problems and tests already show colours in their tabs; on a stripe only counts that
        // ask for attention are shown.
        if widgets::super_compact() {
            // No room for a count on the narrow stripe: a dot.
            ui.painter().circle_filled(response.rect.right_top() + vec2(-4.0, 4.0), 3.5, color);
            return;
        }
        let center = pos2(response.rect.center().x + 14.0, response.rect.top() + 7.0);
        let label = if count > 99 { "99+".to_string() } else { count.to_string() };
        let width = (label.len() as f32 * 6.5 + 8.0).max(16.0);
        ui.painter().rect_filled(Rect::from_center_size(center, vec2(width, 16.0)), CornerRadius::same(8), color);
        ui.painter().text(center, Align2::CENTER_CENTER, label, widgets::label_small(), th.c.on_error);
    }

    /// Right stripe: icon buttons of the tool windows docked on the right.
    pub(super) fn right_rail(&mut self, ui: &mut Ui, th: &Theme) {
        let mut actions = Vec::new();
        ui.add_space(if widgets::super_compact() { 4.0 } else { 8.0 });
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = if widgets::super_compact() { 4.0 } else { 6.0 };
            for tool in self.layout.docked(Anchor::Right) {
                let visible = self.layout.visible(tool);
                let tip = match tool {
                    Tool::Chat => format!("{} ({})", crate::core::i18n::tr(tool.title()), self.keymap.label(super::keymap::Command::ToggleChat)),
                    _ => tool.title().to_string(),
                };
                let response = if visible {
                    widgets::icon_button_tonal(ui, th, tool_icon(tool), &tip, th.c.secondary_container, th.c.on_secondary_container)
                } else {
                    widgets::icon_button(ui, th, tool_icon(tool), &tip)
                };
                if let Some((count, color)) = self.tool_badge(th, tool).filter(|b| b.0 > 0) {
                    ui.painter().circle_filled(response.rect.right_top() + vec2(-5.0, 5.0), 4.0, color);
                    let _ = count;
                }
                if response.clicked() {
                    actions.push(if visible { ToolAction::Hide(tool) } else { ToolAction::Show(tool) });
                }
                self.tool_handle(ui, th, tool, &response, &mut actions);
            }
        });
        for action in actions {
            self.apply_tool_action(action);
        }
    }

    // ------------------------------------------------------------------- panels

    /// The tool window shown on the left or on the right, with its title bar when it has none.
    pub(super) fn side_dock(&mut self, ui: &mut Ui, th: &Theme, anchor: Anchor, card: Rect) {
        let Some(tool) = self.layout.active(anchor) else { return };
        let mut actions = Vec::new();
        widgets::card_area(ui, card, th.c.surface_container_low, |ui| {
            if has_own_header(tool) {
                // Its own header; the layout menu on a right click at its top.
                let top = Rect::from_min_size(card.min, vec2(card.width(), 40.0));
                let response = ui.interact(top, Id::unique(("tool-header", tool)), Sense::click());
                response.context_menu(|ui| self.tool_menu_items(ui, th, tool, &mut actions));
                self.tool_body(ui, tool);
            } else {
                self.tool_title_bar(ui, th, tool, &mut actions);
                self.tool_body(ui, tool);
            }
        });
        for action in actions {
            self.apply_tool_action(action);
        }
    }

    fn tool_title_bar(&mut self, ui: &mut Ui, th: &Theme, tool: Tool, actions: &mut Vec<ToolAction>) {
        let c = th.c;
        let response = ui
            .horizontal(|ui| {
                ui.set_height(widgets::dense(40.0));
                ui.add_space(12.0);
                widgets::icon(ui, tool_icon(tool), 17.0, c.primary);
                widgets::text(ui, tool.title(), FontId::new(14.0, super::theme::medium()), c.on_surface);
                if let Some((count, color)) = self.tool_badge(th, tool).filter(|b| b.0 > 0) {
                    widgets::badge(ui, &count.to_string(), color, c.surface);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(6.0);
                    ui.spacing_mut().item_spacing.x = 2.0;
                    self.tool_header_actions(ui, th, tool, actions);
                });
            })
            .response;
        let header = ui.interact(response.rect, Id::unique(("tool-title", tool)), Sense::click());
        header.context_menu(|ui| self.tool_menu_items(ui, th, tool, actions));
        widgets::divider(ui, th);
    }

    /// Tabs of the tool windows docked on a half of the bottom, with the actions of the one
    /// shown and the button that moves it to the other half (side by side).
    pub(super) fn bottom_tabs(&mut self, ui: &mut Ui, th: &Theme, anchor: Anchor) {
        let mut actions = Vec::new();
        let shown = self.layout.active(anchor);
        // Room for the buttons on the right: split, hide, menu, and clear / copy for the logs.
        let buttons = match shown {
            Some(Tool::Build | Tool::Run | Tool::Tools) => 5.0,
            Some(_) => 3.0,
            None => 0.0,
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(6.0);
            let tabs_width = (ui.available_width() - buttons * 34.0 - 16.0).max(60.0);
            ui.allocate_ui_with_layout(vec2(tabs_width, 34.0), Layout::left_to_right(Align::Center), |ui| {
                egui::ScrollArea::horizontal().id_salt(("bottom-tool-tabs", anchor)).auto_shrink([false, true]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for tool in self.layout.docked(anchor) {
                            let badge = self.tool_badge(th, tool);
                            let response = widgets::tab(ui, th, Some(tool_icon(tool)), tool.title(), badge, shown == Some(tool));
                            if response.clicked() {
                                actions.push(ToolAction::Show(tool));
                            }
                            // The tab shown is scrolled into view when it changes (many tabs overflow).
                            if shown == Some(tool) {
                                let key = egui::Id::unique(("bottom-tool-tabs-revealed", anchor));
                                if ui.data(|d| d.get_temp::<Tool>(key)) != Some(tool) {
                                    response.scroll_to_me(None);
                                    ui.data_mut(|d| d.insert_temp(key, tool));
                                }
                            }
                            self.tool_handle(ui, th, tool, &response, &mut actions);
                        }
                    });
                });
            });
            if let Some(tool) = shown {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(6.0);
                    self.tool_header_actions(ui, th, tool, &mut actions);
                    // To the other half: the two shown side by side.
                    let (target, glyph, tip) = if anchor == Anchor::Bottom { (Anchor::BottomRight, icons::VERTICAL_SPLIT, "Split: show it on the right, beside the others") } else { (Anchor::Bottom, icons::DOCK_TO_BOTTOM, "Back to the left half") };
                    if widgets::icon_button(ui, th, glyph, tip).clicked() {
                        actions.push(ToolAction::Move(tool, target));
                    }
                });
            }
        });
        widgets::divider(ui, th);
        for action in actions {
            self.apply_tool_action(action);
        }
    }

    // ----------------------------------------------------------------- floating

    /// The detached tool windows, each in a window of its own.
    pub(super) fn floating_tools(&mut self, ctx: &egui::Context) {
        let th = self.th.clone();
        let now = ctx.input(|i| i.time);
        let main = ctx.input(|i| i.viewport().outer_rect);
        for (index, tool) in self.layout.floating().into_iter().enumerate() {
            let geometry = self.layout.geometry(tool).unwrap_or_else(|| {
                // First time: next to the middle of the main window, a little apart from the others.
                let origin = main.map(|r| r.center() - vec2(260.0, 200.0)).unwrap_or(pos2(120.0, 120.0)) + vec2(30.0, 30.0) * index as f32;
                Geometry { x: origin.x, y: origin.y, width: 560.0, height: 420.0 }
            });
            let builder = egui::ViewportBuilder::default()
                .with_title(format!("{} — NextIDE", crate::core::i18n::tr(tool.title())))
                .with_position([geometry.x, geometry.y])
                .with_inner_size([geometry.width, geometry.height])
                .with_min_inner_size(FLOATING_MIN)
                .with_icon(window_icon());
            let mut actions: Vec<ToolAction> = Vec::new();
            let mut moved: Option<Geometry> = None;
            ctx.show_viewport_immediate(floating_id(tool), builder, |ui, class| {
                let (close, outer, inner) = ui.input(|i| (i.viewport().close_requested(), i.viewport().outer_rect, i.viewport().inner_rect));
                if close {
                    actions.push(ToolAction::Dock(tool));
                }
                if let (Some(outer), Some(inner)) = (outer, inner) {
                    moved = Some(Geometry { x: outer.left(), y: outer.top(), width: inner.width(), height: inner.height() });
                }
                let c = th.c;
                let body = |app: &mut App, ui: &mut Ui, actions: &mut Vec<ToolAction>| {
                    app.floating_title_bar(ui, &th, tool, actions);
                    app.tool_body(ui, tool);
                };
                if class == egui::ViewportClass::EmbeddedWindow {
                    // No second native window on this platform: drawn inside the main window.
                    body(self, ui, &mut actions);
                } else {
                    egui::CentralPanel::default().frame(Frame::NONE.fill(c.surface_container_low).inner_margin(Margin::ZERO)).show(ui, |ui| {
                        let full = ui.max_rect();
                        ui.scope_builder(UiBuilder::new().max_rect(full).layout(Layout::top_down(Align::Min)), |ui| body(self, ui, &mut actions));
                    });
                }
            });
            if let Some(geometry) = moved {
                if self.layout.set_geometry(tool, geometry) {
                    self.layout_saved_at.get_or_insert(now);
                }
            }
            for action in actions {
                self.apply_tool_action(action);
            }
        }
        // Window moves are saved once they settle.
        if self.layout_saved_at.is_some_and(|since| now - since > 1.0) {
            self.save_layout();
        }
    }

    fn floating_title_bar(&mut self, ui: &mut Ui, th: &Theme, tool: Tool, actions: &mut Vec<ToolAction>) {
        let c = th.c;
        ui.horizontal(|ui| {
            ui.set_height(widgets::dense(40.0));
            ui.add_space(12.0);
            widgets::icon(ui, tool_icon(tool), 17.0, c.primary);
            widgets::text(ui, tool.title(), FontId::new(14.0, super::theme::medium()), c.on_surface);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing.x = 2.0;
                if widgets::icon_button(ui, th, icons::DOCK_TO_BOTTOM, "Dock back into the main window").clicked() {
                    actions.push(ToolAction::Dock(tool));
                }
                let options = widgets::icon_button(ui, th, icons::MORE_VERT, "Move, dock…");
                egui::Popup::menu(&options).show(|ui| self.tool_menu_items(ui, th, tool, actions));
                if !has_own_header(tool) {
                    let log = match tool {
                        Tool::Build => Some(Log::Build),
                        Tool::Run => Some(Log::Run),
                        Tool::Tools => Some(Log::Tools),
                        _ => None,
                    };
                    if let Some(log) = log {
                        if widgets::icon_button(ui, th, icons::DELETE_SWEEP, "Clear").clicked() {
                            self.log(log).clear();
                        }
                    }
                }
            });
        });
        widgets::divider(ui, th);
    }

    // ---------------------------------------------------------------- drag & drop

    /// While a tool window's button or tab is dragged: the places it can go, and the drop.
    pub(super) fn tool_drop_zones(&mut self, ui: &mut Ui, th: &Theme, content: Rect) {
        let ctx = ui.ctx().clone();
        let Some(tool) = egui::DragAndDrop::payload::<Tool>(&ctx).map(|t| *t) else { return };
        let c = th.c;
        let pointer = ctx.pointer_latest_pos();
        let zones = drop_zones(content);
        let hovered = pointer.and_then(|p| zones.iter().find(|(_, rect)| rect.contains(p)).map(|(target, _)| *target));
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("tool-drop-zones")));
        // The content is dimmed so the zones read clearly over the code and the panels.
        painter.rect_filled(content, CornerRadius::ZERO, Theme::alpha(c.surface_container_lowest, 0.72));
        for (target, rect) in &zones {
            let active = hovered == Some(*target);
            let zone = rect.shrink(6.0);
            let fill = if active { Theme::alpha(c.primary_container, 0.92) } else { Theme::alpha(c.surface_container_high, 0.78) };
            let stroke = Stroke::new(if active { 2.0 } else { 1.0 }, if active { c.primary } else { Theme::alpha(c.outline, 0.7) });
            painter.rect(zone, CornerRadius::same(12), fill, stroke, egui::StrokeKind::Inside);
            let (glyph, text) = match target {
                Some(Anchor::Left) => (icons::LEFT_PANEL_OPEN, "Dock on the left"),
                Some(Anchor::Right) => (icons::RIGHT_PANEL_OPEN, "Dock on the right"),
                Some(Anchor::Bottom) => (icons::DOCK_TO_BOTTOM, "Dock at the bottom"),
                Some(Anchor::BottomRight) => (icons::VERTICAL_SPLIT, "Dock at the bottom right"),
                None => (icons::OPEN_IN_NEW, "Detach into a window"),
            };
            let color = if active { c.on_primary_container } else { c.on_surface };
            let glyph_color = if active { c.primary } else { c.on_surface_variant };
            painter.text(zone.center() - vec2(0.0, 14.0), Align2::CENTER_CENTER, glyph, widgets::icon_font(28.0), glyph_color);
            painter.text(zone.center() + vec2(0.0, 16.0), Align2::CENTER_CENTER, crate::core::i18n::tr(text), FontId::new(13.0, super::theme::medium()), color);
        }
        if let Some(p) = pointer {
            // The dragged tool window follows the pointer.
            let label = format!("  {}  ", crate::core::i18n::tr(tool.title()));
            let galley = painter.layout_no_wrap(label, widgets::label(), c.on_primary);
            let rect = Rect::from_min_size(p + vec2(14.0, 10.0), galley.size() + vec2(24.0, 10.0));
            painter.rect_filled(rect, CornerRadius::same(8), c.primary);
            painter.text(rect.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, tool_icon(tool), widgets::icon_font(15.0), c.on_primary);
            painter.galley(pos2(rect.left() + 18.0, rect.center().y - galley.size().y / 2.0), galley, c.on_primary);
        }
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        if ctx.input(|i| i.pointer.any_released()) {
            egui::DragAndDrop::clear_payload(&ctx);
            match hovered {
                Some(Some(anchor)) => self.apply_tool_action(ToolAction::Move(tool, anchor)),
                Some(None) => self.apply_tool_action(ToolAction::Float(tool)),
                None => {}
            }
        }
    }
}

/// Drop zones over the content of the main window: left, right, bottom, and the middle to detach.
fn drop_zones(content: Rect) -> Vec<(Option<Anchor>, Rect)> {
    let side = (content.width() * 0.22).clamp(140.0, 320.0);
    let bottom = (content.height() * 0.28).clamp(110.0, 260.0);
    let left = Rect::from_min_max(content.min, pos2(content.left() + side, content.bottom()));
    let right = Rect::from_min_max(pos2(content.right() - side, content.top()), content.max);
    let low = Rect::from_min_max(pos2(left.right(), content.bottom() - bottom), pos2(right.left(), content.bottom()));
    // The bottom in two halves: left, and right (side by side with the bottom tool windows).
    let low_left = Rect::from_min_max(low.min, pos2(low.center().x, low.bottom()));
    let low_right = Rect::from_min_max(pos2(low.center().x, low.top()), low.max);
    let middle = Rect::from_min_max(pos2(left.right(), content.top()), pos2(right.left(), low.top())).shrink2(vec2(content.width() * 0.08, content.height() * 0.12));
    vec![(Some(Anchor::Left), left), (Some(Anchor::Right), right), (Some(Anchor::Bottom), low_left), (Some(Anchor::BottomRight), low_right), (None, middle)]
}

fn floating_id(tool: Tool) -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("nextide-tool-window", tool))
}

pub(super) fn window_icon() -> std::sync::Arc<egui::IconData> {
    static ICON: std::sync::OnceLock<std::sync::Arc<egui::IconData>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| std::sync::Arc::new(eframe::icon_data::from_png_bytes(super::theme::LOGO_PNG).unwrap_or_default())).clone()
}
