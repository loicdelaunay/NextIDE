//! Breakpoints in the UI: toggling from the gutter, the popup of a breakpoint (enabled,
//! condition, hit count, log message, suspend), the Breakpoints list of the Debug window with
//! the exception filters, glyphs of the editor, and saving them with the solution.

use super::app::App;
use super::debug::Pending;
use super::debug_editor::Mark;
use super::editor::Doc;
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::breakpoints::{Breakpoint, DebugState, Kind, Verification};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use egui::{Align2, Pos2, Sense, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

/// The popup of a breakpoint, opened by a right click on the gutter.
#[derive(Debug, Clone)]
pub struct BreakpointPopup {
    pub path: PathBuf,
    pub draft: Breakpoint,
    /// The line had a breakpoint (else "Done" adds one).
    pub existed: bool,
    pub pos: Pos2,
    pub opened_at: f64,
}

/// The glyph and tooltip of a breakpoint.
pub fn mark_of(path: &Path, breakpoint: &Breakpoint) -> Mark {
    let kind = breakpoint.kind();
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let what = match kind {
        Kind::Logpoint => "Logpoint",
        Kind::Conditional => "Conditional breakpoint",
        Kind::Disabled => "Disabled breakpoint",
        _ => "Breakpoint",
    };
    let mut tooltip = format!("{} — {name}:{}", tr(what), breakpoint.line);
    let details = breakpoint.describe();
    if !details.is_empty() {
        tooltip.push_str(&format!("\n{details}"));
    }
    match &breakpoint.status {
        Verification::Unverified(message) => tooltip.push_str(&format!("\n{}", trf("Not verified: {0}", &[message]))),
        Verification::Verified => tooltip.push_str(&format!("\n{}", tr("Verified by the debugger"))),
        Verification::Unknown => {}
    }
    tooltip.push_str(&format!("\n{}", tr("Right click to edit")));
    Mark { kind, diamond: breakpoint.is_logpoint(), tooltip }
}

impl App {
    /// A click in the gutter (or the shortcut): adds or removes the line's breakpoint.
    pub(super) fn toggle_breakpoint(&mut self, path: &Path, line: usize) {
        // A temporary (run to cursor) breakpoint is replaced by a real one.
        if self.breakpoints.get(path, line).is_some_and(|b| b.temporary) {
            self.breakpoints.set(path, Breakpoint::at(line));
        } else {
            self.breakpoints.toggle(path, line);
        }
        self.breakpoints_changed(path);
    }

    /// Saves, redraws and sends the breakpoints of a file to the running session.
    pub(super) fn breakpoints_changed(&mut self, path: &Path) {
        self.save_debug_state();
        self.refresh_breakpoint_marks();
        self.send_breakpoints(path);
    }

    pub(super) fn send_breakpoints(&mut self, path: &Path) {
        let Some(session) = &mut self.debug else { return };
        if session.state == super::debug::DebugState::Starting {
            return; // all of them are sent once the adapter is initialized
        }
        let list = self.breakpoints.dap_breakpoints(path, &session.caps);
        let id = session.client.set_breakpoints(path, list);
        session.pending.insert(id, Pending::Breakpoints(path.to_path_buf()));
    }

    /// The gutter of every open file follows the breakpoints.
    pub(super) fn refresh_breakpoint_marks(&mut self) {
        let store = &self.breakpoints;
        for doc in &mut self.docs {
            apply_marks(store, doc);
        }
    }

    pub(super) fn load_debug_state(&mut self) {
        let Some(solution) = &self.solution else { return };
        let text = self.db.setting(&format!("{}{}", keys::DEBUG_STATE_PREFIX, solution.path.to_string_lossy())).unwrap_or_default();
        let mut state = DebugState::from_json(&text, &solution.root);
        self.breakpoints = std::mem::take(&mut state.breakpoints);
        self.debugger.known_filters = state.known_filters.iter().map(|(id, label, default)| crate::core::dap::ExceptionFilter { id: id.clone(), label: label.clone(), description: String::new(), default: *default }).collect();
        self.debugger.saved = state;
        self.refresh_breakpoint_marks();
    }

    pub(super) fn save_debug_state(&mut self) {
        let Some(solution) = &self.solution else { return };
        self.debugger.saved.breakpoints = self.breakpoints.clone();
        let json = self.debugger.saved.to_json(&solution.root);
        self.debugger.saved.breakpoints = Default::default();
        self.db.set_setting(&format!("{}{}", keys::DEBUG_STATE_PREFIX, solution.path.to_string_lossy()), &json);
    }

    pub(super) fn open_breakpoint_popup(&mut self, path: &Path, line: usize, pos: Pos2) {
        let existing = self.breakpoints.get(path, line).filter(|b| !b.temporary).cloned();
        let now = self.ctx.input(|i| i.time);
        self.debugger.popup = Some(BreakpointPopup { path: path.to_path_buf(), existed: existing.is_some(), draft: existing.unwrap_or_else(|| Breakpoint::at(line)), pos, opened_at: now });
    }

    /// Exception filter switched on or off in the Breakpoints list.
    pub(super) fn set_exception_filter(&mut self, id: &str, on: bool) {
        self.debugger.saved.exception_filters.insert(id.to_string(), on);
        self.save_debug_state();
        if let Some(session) = &mut self.debug {
            if session.state != super::debug::DebugState::Starting && !session.caps.exception_filters.is_empty() {
                let filters = self.debugger.saved.enabled_filters(&session.caps);
                let request = session.client.set_exception_breakpoints(&filters);
                session.pending.insert(request, Pending::Ignore);
            }
        }
    }

    /// The breakpoint popup, drawn over everything.
    pub(super) fn breakpoint_popup_ui(&mut self, ctx: &egui::Context, th: &Theme) {
        let Some(mut popup) = self.debugger.popup.take() else { return };
        let c = th.c;
        let caps = self.debug.as_ref().filter(|s| s.state != super::debug::DebugState::Starting).map(|s| s.caps.clone());
        let adapter = self.debug.as_ref().map(|s| s.adapter.kind.label()).unwrap_or("");
        let name = popup.path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let mut done = false;
        let mut remove = false;
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let area = egui::Area::new(egui::Id::unique("breakpoint-popup")).order(egui::Order::Foreground).fixed_pos(popup.pos + vec2(8.0, 4.0)).show(ctx, |ui| {
            widgets::popup_frame(th).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
                ui.set_width(340.0);
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.horizontal(|ui| {
                    super::debug_editor::paint_breakpoint(ui.painter(), ui.cursor().min + vec2(8.0, 10.0), th, Some(&mark_of(&popup.path, &popup.draft)));
                    ui.add_space(20.0);
                    widgets::text(ui, format!("{name}:{}", popup.draft.line), widgets::title(), c.on_surface);
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut popup.draft.enabled, tr("Enabled"));
                    ui.add_space(12.0);
                    ui.checkbox(&mut popup.draft.suspend, tr("Suspend")).on_hover_text(tr("Stop the program when the breakpoint is reached. Unchecked: it only logs (a logpoint)."));
                });
                let unsupported = |supported: Option<bool>| supported == Some(false);
                let field = |ui: &mut Ui, label: &str, text: &mut String, hint: &str, supported: Option<bool>, help: &str| -> egui::Response {
                    widgets::text(ui, label, widgets::label_small(), c.on_surface_variant);
                    let response = ui.add_enabled_ui(!unsupported(supported), |ui| widgets::text_field(ui, th, text, hint, None, 0.0, false)).inner;
                    if unsupported(supported) {
                        response.clone().on_disabled_hover_text(trf("{0} does not support this.", &[adapter]));
                    } else {
                        response.clone().on_hover_text(tr(help));
                    }
                    response
                };
                let condition = field(ui, "Condition", &mut popup.draft.condition, "e.g. count > 3", caps.as_ref().map(|c| c.conditional_breakpoints), "Stops only when this expression is true.");
                let hits = field(ui, "Hit count", &mut popup.draft.hit_condition, "e.g. 5, >= 5, %2", caps.as_ref().map(|c| c.hit_conditional_breakpoints), "Stops when the hit count matches (syntax of the debugger).");
                let log = field(ui, "Log message", &mut popup.draft.log_message, "e.g. total = {total}", None, "Written to the console when reached; {expression} is replaced by its value.");
                if popup.opened_at + 0.05 > ui.input(|i| i.time) {
                    condition.request_focus();
                }
                let enter = [condition, hits, log].iter().any(|r| r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if !popup.draft.suspend && popup.draft.log_message.trim().is_empty() {
                    widgets::text(ui, trf("Logs \"Breakpoint reached: {0}\" without stopping.", &[&format!("{name}:{}", popup.draft.line)]), widgets::small(), c.outline);
                }
                if let Verification::Unverified(message) = &popup.draft.status {
                    widgets::text(ui, trf("Not verified: {0}", &[message]), widgets::small(), c.warning);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if popup.existed && widgets::button(ui, th, Btn::Danger, Some(icons::DELETE), "Remove").clicked() {
                        remove = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(ui, th, Btn::Filled, None, if popup.existed { "Done" } else { "Add" }).clicked() || enter {
                            done = true;
                        }
                        if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            });
        });
        // A click elsewhere closes it, as Rider's popup does (keeping the changes).
        let clicked_outside = ctx.input(|i| i.pointer.any_pressed()) && ctx.pointer_interact_pos().is_some_and(|p| !area.response.rect.contains(p)) && ctx.input(|i| i.time) > popup.opened_at + 0.2;
        if clicked_outside && popup.existed {
            done = true;
        } else if clicked_outside {
            close = true;
        }
        let path = popup.path.clone();
        if remove {
            self.breakpoints.remove(&path, popup.draft.line);
            self.breakpoints_changed(&path);
        } else if done {
            popup.draft.temporary = false;
            self.breakpoints.set(&path, popup.draft);
            self.breakpoints_changed(&path);
        } else if !close {
            self.debugger.popup = Some(popup);
        }
    }

    /// The Breakpoints tab of the Debug window: every breakpoint of the solution, and the
    /// exception filters of the debugger.
    pub(super) fn breakpoints_tab(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let all = self.breakpoints.all();
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let mut open: Option<(PathBuf, usize)> = None;
        let mut toggle: Option<(PathBuf, usize)> = None;
        let mut remove: Option<(PathBuf, usize)> = None;
        let mut edit: Option<(PathBuf, usize, Pos2)> = None;
        let mut remove_all = false;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.add_enabled_ui(!all.is_empty(), |ui| {
                if widgets::button(ui, th, Btn::Text, Some(icons::DELETE_SWEEP), "Remove all").clicked() {
                    remove_all = true;
                }
            });
            let enabled = all.iter().filter(|(_, b)| b.enabled).count();
            widgets::text(ui, trf("{0} breakpoint(s), {1} enabled", &[&all.len().to_string(), &enabled.to_string()]), widgets::small(), c.outline);
        });

        // Exception breakpoints: the filters of the debugger.
        let filters = self.debug.as_ref().map(|s| s.caps.exception_filters.clone()).filter(|f| !f.is_empty()).unwrap_or_else(|| self.debugger.known_filters.clone());
        widgets::section(ui, th, "Exception breakpoints");
        let mut changed_filter: Option<(String, bool)> = None;
        if filters.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                widgets::text(ui, "The debugger's exception filters are listed once a debug session has started.", widgets::small(), c.outline);
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(10.0);
                for filter in &filters {
                    let mut on = self.debugger.saved.exception_filters.get(&filter.id).copied().unwrap_or(filter.default);
                    let response = ui.checkbox(&mut on, &filter.label);
                    let response = if filter.description.is_empty() { response } else { response.on_hover_text(&filter.description) };
                    if response.changed() {
                        changed_filter = Some((filter.id.clone(), on));
                    }
                    ui.add_space(10.0);
                }
            });
        }
        widgets::section(ui, th, "Line breakpoints");
        if all.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                widgets::text(ui, "Click the gutter of the editor to add one; right click it for a condition, a hit count or a log message.", widgets::small(), c.outline);
            });
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("breakpoint-list").auto_shrink([false, false]).show_rows(ui, widgets::dense(26.0), all.len(), |ui, range| {
            for (path, breakpoint) in &all[range] {
                let (rect, response) = widgets::row(ui, th, ("breakpoint", path, breakpoint.line), 26.0, false);
                let y = rect.center().y;
                // Checkbox: enabled.
                let check = egui::Rect::from_center_size(pos2(rect.left() + 18.0, y), vec2(20.0, 20.0));
                let check_hit = ui.interact(check, ui.scope_id().with(("bp-check", path, breakpoint.line)), Sense::click());
                ui.painter().text(check.center(), Align2::CENTER_CENTER, if breakpoint.enabled { icons::CHECK_BOX } else { icons::CHECK_BOX_OUTLINE_BLANK }, widgets::icon_font(18.0), if breakpoint.enabled { c.primary } else { c.outline });
                if check_hit.on_hover_text(tr(if breakpoint.enabled { "Disable" } else { "Enable" })).clicked() {
                    toggle = Some((path.clone(), breakpoint.line));
                }
                super::debug_editor::paint_breakpoint(ui.painter(), pos2(rect.left() + 40.0, y), th, Some(&mark_of(path, breakpoint)));
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let location = format!("{name}:{}", breakpoint.line);
                let x = rect.left() + 54.0;
                let width = widgets::paint_text_clipped(ui, pos2(x, y), 220.0, &location, widgets::mono(12.0), if breakpoint.enabled { c.on_surface } else { c.outline });
                let folder = path.parent().map(|p| root.as_ref().and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p).to_string_lossy().to_string()).unwrap_or_default();
                let mut details = breakpoint.describe();
                if let Verification::Unverified(message) = &breakpoint.status {
                    let unverified = trf("not verified: {0}", &[message]);
                    details = if details.is_empty() { unverified } else { format!("{details} · {unverified}") };
                }
                let details_color = if matches!(breakpoint.status, Verification::Unverified(_)) { c.warning } else { c.on_surface_variant };
                let right = rect.right() - 34.0;
                let details_width = if details.is_empty() { 0.0 } else { widgets::paint_text_clipped(ui, pos2(x + width + 12.0, y), (right - x - width - 12.0) * 0.6, &details, widgets::small(), details_color) };
                widgets::paint_text_clipped(ui, pos2(x + width + 24.0 + details_width, y), right - (x + width + 24.0 + details_width), &folder, widgets::small(), c.outline);
                let delete = egui::Rect::from_center_size(pos2(rect.right() - 18.0, y), vec2(22.0, 22.0));
                let delete_hit = ui.interact(delete, ui.scope_id().with(("bp-delete", path, breakpoint.line)), Sense::click());
                if response.hovered() || delete_hit.hovered() {
                    ui.painter().text(delete.center(), Align2::CENTER_CENTER, icons::CLOSE, widgets::icon_font(16.0), if delete_hit.hovered() { c.error } else { c.on_surface_variant });
                }
                if delete_hit.on_hover_text(tr("Remove")).clicked() {
                    remove = Some((path.clone(), breakpoint.line));
                } else if response.clicked() {
                    open = Some((path.clone(), breakpoint.line));
                }
                response.context_menu(|ui| {
                    if widgets::menu_item(ui, th, icons::EDIT, "Edit…", "", true) {
                        edit = Some((path.clone(), breakpoint.line, ui.ctx().pointer_latest_pos().unwrap_or(rect.left_bottom())));
                    }
                    if widgets::menu_item(ui, th, icons::OPEN_IN_NEW, "Go to the line", "", true) {
                        open = Some((path.clone(), breakpoint.line));
                    }
                    if widgets::menu_item(ui, th, icons::DELETE, "Remove", "", true) {
                        remove = Some((path.clone(), breakpoint.line));
                    }
                });
            }
        });

        if let Some((id, on)) = changed_filter {
            self.set_exception_filter(&id, on);
        }
        if let Some((path, line)) = toggle {
            if let Some(breakpoint) = self.breakpoints.get_mut(&path, line) {
                breakpoint.enabled = !breakpoint.enabled;
            }
            self.breakpoints_changed(&path);
        }
        if let Some((path, line)) = remove {
            self.breakpoints.remove(&path, line);
            self.breakpoints_changed(&path);
        }
        if remove_all {
            let files: Vec<PathBuf> = self.breakpoints.files.keys().cloned().collect();
            self.breakpoints.clear();
            self.save_debug_state();
            self.refresh_breakpoint_marks();
            for path in files {
                self.send_breakpoints(&path);
            }
        }
        if let Some((path, line)) = open {
            self.open_at(&path, line, 0, 0);
        }
        if let Some((path, line, pos)) = edit {
            self.open_breakpoint_popup(&path, line, pos);
        }
    }
}

/// The breakpoint lines and glyphs of one document.
pub fn apply_marks(store: &crate::core::breakpoints::Breakpoints, doc: &mut Doc) {
    let list = store.files.iter().find(|(p, _)| crate::core::paths::same_path(p, &doc.path)).map(|(p, l)| (p.clone(), l.clone()));
    doc.breakpoints.clear();
    doc.breakpoint_marks.clear();
    if let Some((path, list)) = list {
        for breakpoint in list.iter().filter(|b| !b.temporary) {
            doc.breakpoints.insert(breakpoint.line);
            doc.breakpoint_marks.insert(breakpoint.line, mark_of(&path, breakpoint));
        }
    }
}
