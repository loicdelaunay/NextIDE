//! The Debug tool window: a "Debugger" tab (exception banner, threads, call stack, the
//! evaluate field, watches and variables with set value) and a "Breakpoints" tab.

use super::app::{App, Tool};
use super::debug::{DebugSession, DebugState, DebugTab, Pending, VariableEdit};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use egui::{Align2, Frame as UiFrame, Sense, Ui, pos2, vec2};

/// A line of the Evaluate / Watches / Variables tree.
struct Row {
    depth: usize,
    name: String,
    value: String,
    type_name: String,
    /// Children reference (0: none).
    reference: i64,
    expanded: bool,
    kind: RowKind,
    error: bool,
    /// The expression that reads the value (for "Add to watches").
    expression: String,
}

#[derive(Clone, Copy, PartialEq)]
enum RowKind {
    Header,
    Scope,
    /// A variable of the container (`variablesReference`) it was read from.
    Variable(i64),
    Watch(usize),
    Evaluation,
    NewWatch,
}

enum Action {
    Toggle(i64),
    RemoveWatch(usize),
    EditWatch(usize, String),
    CommitWatch(usize, String),
    AddWatch(String),
    StartEdit(i64, String, String),
    CommitEdit,
    CancelEdit,
    Select(i64, String),
    CopyValue(String),
    Evaluate,
}

fn value_color(th: &Theme, value: &str) -> egui::Color32 {
    if value.starts_with('"') || value.starts_with('\'') {
        th.syntax(crate::core::syntax::Token::String)
    } else if value.chars().next().is_some_and(|ch| ch.is_ascii_digit() || ch == '-') {
        th.syntax(crate::core::syntax::Token::Number)
    } else {
        th.c.on_surface
    }
}

/// The children of `reference` already read, flattened (expanded ones recursively).
fn push_children(session: &DebugSession, reference: i64, depth: usize, rows: &mut Vec<Row>) {
    let Some(variables) = session.variables.get(&reference) else {
        if session.expanded.contains(&reference) {
            rows.push(Row { depth, name: "…".into(), value: String::new(), type_name: String::new(), reference: 0, expanded: false, kind: RowKind::Header, error: false, expression: String::new() });
        }
        return;
    };
    for variable in variables {
        let expanded = variable.reference != 0 && session.expanded.contains(&variable.reference);
        rows.push(Row {
            depth,
            name: variable.name.clone(),
            value: variable.value.clone(),
            type_name: variable.type_name.clone(),
            reference: variable.reference,
            expanded,
            kind: RowKind::Variable(reference),
            error: false,
            expression: if variable.evaluate_name.is_empty() { variable.name.clone() } else { variable.evaluate_name.clone() },
        });
        if expanded && depth < 24 {
            push_children(session, variable.reference, depth + 1, rows);
        }
    }
}

impl App {
    pub(super) fn debug_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(6.0);
            let title = self.debug.as_ref().map(|s| trf("Debugger — {0}", &[&s.title])).unwrap_or_else(|| "Debugger".into());
            if widgets::tab(ui, &th, Some(icons::BUG_REPORT), &title, None, self.debugger.tab == DebugTab::Session).clicked() {
                self.debugger.tab = DebugTab::Session;
            }
            let count = self.breakpoints.count();
            if widgets::tab(ui, &th, Some(icons::FIBER_MANUAL_RECORD), "Breakpoints", Some((count, c.error)), self.debugger.tab == DebugTab::Breakpoints).clicked() {
                self.debugger.tab = DebugTab::Breakpoints;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(6.0);
                let response = widgets::icon_button(ui, &th, icons::MORE_VERT, "Options");
                egui::Popup::menu(&response).show(|ui| {
                    ui.set_min_width(240.0);
                    let inline = self.inline_values_enabled();
                    if widgets::menu_check(ui, &th, inline, "Show values in the editor") {
                        self.debugger.inline_values = Some(!inline);
                        self.db.set_setting_bool(keys::DEBUG_INLINE_VALUES, !inline);
                        self.refresh_inline_values();
                    }
                    if widgets::menu_item(ui, &th, icons::LAN, "Attach to process…", "", self.debug.is_none()) {
                        self.open_attach_dialog();
                    }
                });
            });
        });
        ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), egui::Stroke::new(1.0, c.outline_variant));
        match self.debugger.tab {
            DebugTab::Breakpoints => self.breakpoints_tab(ui, &th),
            DebugTab::Session => self.session_tab(ui, &th),
        }
    }

    fn placeholder(ui: &mut Ui, th: &Theme, glyph: &str, title: &str, hint: &str) {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            widgets::icon(ui, glyph, 40.0, th.c.outline);
            ui.add_space(6.0);
            widgets::text(ui, title, widgets::title(), th.c.on_surface_variant);
            widgets::text(ui, hint, widgets::small(), th.c.outline);
        });
    }

    fn session_tab(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        // A missing adapter: what to install, and the button that does it.
        if let Some(missing) = self.debugger.missing.clone() {
            ui.add_space(8.0);
            let mut install = false;
            let mut dismiss = false;
            UiFrame::NONE.fill(c.error_container).corner_radius(8).inner_margin(egui::Margin::same(12)).outer_margin(egui::Margin::symmetric(10, 0)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    widgets::icon(ui, icons::WARNING, 20.0, c.on_error_container);
                    ui.add(egui::Label::new(egui::RichText::new(&missing.message).font(widgets::body()).color(c.on_error_container)).wrap());
                });
                ui.horizontal(|ui| {
                    if let Some(spec) = &missing.install {
                        ui.add_enabled_ui(!self.debugger.installing, |ui| {
                            if widgets::button(ui, th, Btn::Filled, Some(icons::DOWNLOAD), if self.debugger.installing { "Installing…" } else { "Install" }).on_hover_text(spec.display()).clicked() {
                                install = true;
                            }
                        });
                    }
                    if widgets::button(ui, th, Btn::Text, None, "Dismiss").clicked() {
                        dismiss = true;
                    }
                });
            });
            if install {
                self.install_missing_adapter();
            }
            if dismiss {
                self.debugger.missing = None;
            }
        }
        let Some(state) = self.debug.as_ref().map(|s| s.state) else {
            let hint = trf(
                "Click the gutter (or press {0}) to set a breakpoint, then start debugging with {1}. Run › Attach to process… debugs a running program.",
                &[&self.keymap.label(super::keymap::Command::ToggleBreakpoint), &self.keymap.label(super::keymap::Command::Debug)],
            );
            Self::placeholder(ui, th, icons::BUG_REPORT, "No debug session", &hint);
            return;
        };
        if state != DebugState::Paused {
            let (title, hint) = if state == DebugState::Starting { ("Starting the debugger…", "The adapter is starting the program.") } else { ("The program is running", "The call stack and variables appear when it stops on a breakpoint (or press Pause).") };
            Self::placeholder(ui, th, icons::PLAY_CIRCLE, title, hint);
            return;
        }

        // The exception the program stopped on.
        if let Some(exception) = self.debug.as_ref().and_then(|s| s.exception.clone()) {
            ui.add_space(6.0);
            let response = UiFrame::NONE.fill(c.error_container).corner_radius(8).inner_margin(egui::Margin::symmetric(12, 8)).outer_margin(egui::Margin::symmetric(8, 0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    widgets::icon(ui, icons::ERROR, 18.0, c.on_error_container);
                    ui.add(egui::Label::new(egui::RichText::new(exception.summary()).font(widgets::body()).color(c.on_error_container)).wrap());
                });
            });
            if !exception.stack_trace.is_empty() {
                response.response.on_hover_text(&exception.stack_trace);
            }
        }

        let mut select_frame = None;
        let mut select_thread = None;
        egui::Panel::left("debug-stack").default_size(340.0).size_range(180.0..=700.0).resizable(true).show_separator_line(true).frame(UiFrame::NONE).show(ui, |ui| {
            let Some(session) = &self.debug else { return };
            ui.set_clip_rect(ui.max_rect());
            ui.spacing_mut().item_spacing.y = 0.0;
            if session.threads.len() > 1 {
                widgets::section(ui, th, &trf("Threads ({0})", &[&session.threads.len().to_string()]));
                let height = (session.threads.len().min(5) as f32) * widgets::dense(24.0) + 2.0;
                egui::ScrollArea::vertical().id_salt("threads").max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                    for thread in &session.threads {
                        let selected = thread.id == session.thread;
                        let (rect, response) = widgets::row(ui, th, ("thread", thread.id), 24.0, selected);
                        let fg = if selected { c.on_secondary_container } else { c.on_surface };
                        if thread.id == session.stopped_thread {
                            ui.painter().text(pos2(rect.left() + 14.0, rect.center().y), Align2::CENTER_CENTER, icons::ARROW_RIGHT, widgets::icon_font(18.0), c.warning);
                        }
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 26.0, rect.center().y), rect.width() - 80.0, &thread.name, widgets::body(), fg);
                        ui.painter().text(pos2(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER, format!("#{}", thread.id), widgets::small(), Theme::alpha(fg, 0.6));
                        if response.on_hover_text(tr(if thread.id == session.stopped_thread { "Stopped here — click to show its stack" } else { "Click to show its stack (stepping applies to it)" })).clicked() {
                            select_thread = Some(thread.id);
                        }
                    }
                });
            }
            let reason: String = session.stop_reason.chars().take(48).collect();
            widgets::section(ui, th, &trf("Call stack — {0}", &[&reason]));
            egui::ScrollArea::vertical().id_salt("frames").auto_shrink([false, false]).show(ui, |ui| {
                for (index, frame) in session.frames.iter().enumerate() {
                    let selected = index == session.selected_frame;
                    let (rect, response) = widgets::row(ui, th, ("frame", index), 26.0, selected);
                    let has_source = frame.path.is_some();
                    let fg = if selected { c.on_secondary_container } else if has_source { c.on_surface } else { c.outline };
                    let location = frame.path.as_ref().map(|p| format!("{}:{}", p.file_name().and_then(|n| n.to_str()).unwrap_or(""), frame.line)).unwrap_or_default();
                    let width = ui.painter().layout_no_wrap(location.clone(), widgets::small(), fg).size().x;
                    widgets::paint_text_clipped(ui, pos2(rect.left() + 14.0, rect.center().y), rect.width() - width - 36.0, &frame.name, widgets::mono(12.0), fg);
                    ui.painter().text(pos2(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER, location, widgets::small(), Theme::alpha(fg, 0.7));
                    if response.clicked() && has_source {
                        select_frame = Some(index);
                    }
                }
            });
        });

        egui::CentralPanel::default().frame(UiFrame::NONE).show(ui, |ui| {
            ui.set_clip_rect(ui.max_rect());
            self.values_view(ui, th);
        });

        if let Some(thread) = select_thread {
            self.select_thread(thread);
        }
        if let Some(index) = select_frame {
            self.select_frame(index);
        }
    }

    /// The evaluate field, the watches and the variables.
    fn values_view(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let mut actions: Vec<Action> = Vec::new();
        // Evaluate field (history with Up / Down).
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let mut text = std::mem::take(&mut self.debugger.evaluate);
            let response = widgets::text_field(ui, th, &mut text, "Evaluate expression (Enter)", Some(icons::FUNCTION), (ui.available_width() - 110.0).max(120.0), true);
            if std::mem::take(&mut self.debugger.evaluate_focus) {
                response.request_focus();
            }
            if response.has_focus() {
                let (up, down) = ui.input(|i| (i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown)));
                let position = self.debugger.history.iter().position(|h| *h == text);
                if up {
                    if let Some(next) = self.debugger.history.get(position.map(|p| p + 1).unwrap_or(0)) {
                        text = next.clone();
                    }
                } else if down {
                    text = position.and_then(|p| p.checked_sub(1)).and_then(|p| self.debugger.history.get(p)).cloned().unwrap_or_default();
                }
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                actions.push(Action::Evaluate);
                self.debugger.evaluate_focus = true;
            }
            self.debugger.evaluate = text;
            if widgets::button(ui, th, Btn::Tonal, None, "Evaluate").clicked() {
                actions.push(Action::Evaluate);
            }
        });
        ui.add_space(4.0);

        let Some(session) = &self.debug else { return };
        let watches = self.debugger.saved.watches.clone();
        let mut rows: Vec<Row> = Vec::new();
        let header = |name: &str| Row { depth: 0, name: name.to_string(), value: String::new(), type_name: String::new(), reference: 0, expanded: false, kind: RowKind::Header, error: false, expression: String::new() };
        if let Some((expression, result)) = &session.evaluation {
            rows.push(header("Evaluation"));
            let (value, type_name, reference, error) = match result {
                Ok(v) => (v.value.clone(), v.type_name.clone(), v.reference, false),
                Err(e) => (e.clone(), String::new(), 0, true),
            };
            let expanded = reference != 0 && session.expanded.contains(&reference);
            rows.push(Row { depth: 0, name: expression.clone(), value, type_name, reference, expanded, kind: RowKind::Evaluation, error, expression: expression.clone() });
            if expanded {
                push_children(session, reference, 1, &mut rows);
            }
        }
        rows.push(header("Watches"));
        for (index, expression) in watches.iter().enumerate() {
            let (value, type_name, reference, error) = match session.watch_values.get(expression) {
                Some(Ok(v)) => (v.value.clone(), v.type_name.clone(), v.reference, false),
                Some(Err(e)) => (e.clone(), String::new(), 0, true),
                None => ("…".into(), String::new(), 0, false),
            };
            let expanded = reference != 0 && session.expanded.contains(&reference);
            rows.push(Row { depth: 0, name: expression.clone(), value, type_name, reference, expanded, kind: RowKind::Watch(index), error, expression: expression.clone() });
            if expanded {
                push_children(session, reference, 1, &mut rows);
            }
        }
        rows.push(Row { kind: RowKind::NewWatch, ..header("") });
        rows.push(header("Variables"));
        for scope in &session.scopes {
            let expanded = session.expanded.contains(&scope.reference);
            rows.push(Row { depth: 0, name: scope.name.clone(), value: String::new(), type_name: String::new(), reference: scope.reference, expanded, kind: RowKind::Scope, error: false, expression: String::new() });
            if expanded {
                push_children(session, scope.reference, 1, &mut rows);
            }
        }

        let can_set = session.caps.set_variable;
        let mut editing = session.editing.clone();
        let selected = session.selected_variable.clone();
        let mut watch_edit = self.debugger.watch_edit.clone();
        let mut new_watch = std::mem::take(&mut self.debugger.new_watch);
        let any_focus = ui.ctx().memory(|m| m.focused().is_some());
        if !any_focus && editing.is_none() && can_set && ui.input(|i| i.key_pressed(egui::Key::F2)) {
            if let Some((container, name)) = &selected {
                let value = session.variables.get(container).and_then(|l| l.iter().find(|v| &v.name == name)).map(|v| v.value.clone()).unwrap_or_default();
                actions.push(Action::StartEdit(*container, name.clone(), value));
            }
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("variables").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
            for (offset, row) in rows[range.clone()].iter().enumerate() {
                let index = range.start + offset;
                if row.kind == RowKind::Header {
                    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), widgets::dense(24.0)), Sense::hover());
                    ui.painter().text(pos2(rect.left() + 12.0 + row.depth as f32 * 14.0, rect.center().y), Align2::LEFT_CENTER, tr(&row.name).to_uppercase(), widgets::label_small(), c.on_surface_variant);
                    continue;
                }
                let is_selected = matches!(row.kind, RowKind::Variable(container) if selected.as_ref().is_some_and(|(c, n)| *c == container && *n == row.name));
                let (rect, response) = widgets::row(ui, th, ("value-row", index, &row.name), 24.0, is_selected);
                let y = rect.center().y;
                let mut x = rect.left() + 10.0 + row.depth as f32 * 14.0;
                // New watch: a field.
                if row.kind == RowKind::NewWatch {
                    let field = egui::Rect::from_min_max(pos2(x + 18.0, rect.top() + 1.0), pos2(rect.right() - 10.0, rect.bottom() - 1.0));
                    ui.painter().text(pos2(x + 7.0, y), Align2::CENTER_CENTER, icons::ADD, widgets::icon_font(16.0), c.primary);
                    let edit = ui.put(field, egui::TextEdit::singleline(&mut new_watch).hint_text(tr("Add a watch (Enter)")).frame(UiFrame::NONE).font(widgets::mono(12.0)));
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !new_watch.trim().is_empty() {
                        actions.push(Action::AddWatch(std::mem::take(&mut new_watch)));
                    }
                    continue;
                }
                if row.reference != 0 {
                    let glyph = if row.expanded { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                    ui.painter().text(pos2(x + 7.0, y), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                }
                x += 18.0;
                if row.kind == RowKind::Scope {
                    ui.painter().text(pos2(x, y), Align2::LEFT_CENTER, &row.name, widgets::label(), c.on_surface);
                    if response.clicked() {
                        actions.push(Action::Toggle(row.reference));
                    }
                    continue;
                }
                if let RowKind::Watch(watch) = row.kind {
                    ui.painter().text(pos2(x - 2.0, y), Align2::LEFT_CENTER, icons::VISIBILITY, widgets::icon_font(14.0), c.outline);
                    x += 16.0;
                    if let Some((editing_index, text)) = watch_edit.as_mut().filter(|(i, _)| *i == watch) {
                        let field = egui::Rect::from_min_max(pos2(x, rect.top() + 1.0), pos2(rect.right() - 10.0, rect.bottom() - 1.0));
                        let edit = ui.put(field, egui::TextEdit::singleline(text).frame(UiFrame::NONE).font(widgets::mono(12.0)));
                        edit.request_focus();
                        if edit.lost_focus() {
                            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                actions.push(Action::EditWatch(usize::MAX, String::new()));
                            } else {
                                actions.push(Action::CommitWatch(*editing_index, text.clone()));
                            }
                        }
                        continue;
                    }
                }
                let type_width = ui.painter().layout_no_wrap(row.type_name.clone(), widgets::small(), c.outline).size().x.min(rect.width() * 0.3);
                let name_color = if row.kind == RowKind::Evaluation || matches!(row.kind, RowKind::Watch(_)) { c.on_surface } else { th.syntax(crate::core::syntax::Token::Property) };
                let name_width = widgets::paint_text_clipped(ui, pos2(x, y), rect.width() * 0.35, &row.name, widgets::mono(12.0), name_color);
                let value_x = x + name_width + 16.0;
                ui.painter().text(pos2(x + name_width + 8.0, y), Align2::CENTER_CENTER, "=", widgets::mono(12.0), c.outline);
                let editing_here = matches!(row.kind, RowKind::Variable(container) if editing.as_ref().is_some_and(|e| e.container == container && e.name == row.name));
                if editing_here {
                    let edit_state = editing.as_mut().unwrap();
                    let field = egui::Rect::from_min_max(pos2(value_x + 4.0, rect.top() + 1.0), pos2(rect.right() - type_width - 24.0, rect.bottom() - 1.0));
                    ui.painter().rect_stroke(field, 4.0, egui::Stroke::new(1.0, if edit_state.error.is_some() { c.error } else { c.primary }), egui::StrokeKind::Inside);
                    let edit = ui.put(field.shrink2(vec2(4.0, 0.0)), egui::TextEdit::singleline(&mut edit_state.text).frame(UiFrame::NONE).font(widgets::mono(12.0)));
                    if std::mem::take(&mut edit_state.focus) {
                        edit.request_focus();
                    }
                    if let Some(error) = &edit_state.error {
                        edit.clone().on_hover_text(error);
                    }
                    if edit.lost_focus() {
                        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            actions.push(Action::CommitEdit);
                        } else {
                            actions.push(Action::CancelEdit);
                        }
                    }
                } else {
                    let color = if row.error { c.error } else { value_color(th, &row.value) };
                    widgets::paint_text_clipped(ui, pos2(value_x + 4.0, y), rect.right() - value_x - type_width - 30.0, &row.value, widgets::mono(12.0), color);
                }
                widgets::paint_text_clipped(ui, pos2(rect.right() - 12.0 - type_width, y), type_width, &row.type_name, widgets::small(), c.outline);
                if let Some(error) = editing.as_ref().filter(|_| editing_here).and_then(|e| e.error.clone()) {
                    ui.painter().text(pos2(rect.right() - 14.0 - type_width, y), Align2::RIGHT_CENTER, icons::ERROR, widgets::icon_font(14.0), c.error);
                    response.clone().on_hover_text(error);
                }
                if let RowKind::Watch(watch) = row.kind {
                    let delete = egui::Rect::from_center_size(pos2(rect.right() - 16.0, y), vec2(20.0, 20.0));
                    let hit = ui.interact(delete, ui.scope_id().with(("watch-delete", watch)), Sense::click());
                    if response.hovered() || hit.hovered() {
                        ui.painter().rect_filled(delete, 4.0, c.surface_container_high);
                        ui.painter().text(delete.center(), Align2::CENTER_CENTER, icons::CLOSE, widgets::icon_font(15.0), if hit.hovered() { c.error } else { c.on_surface_variant });
                    }
                    if hit.on_hover_text(tr("Remove the watch")).clicked() {
                        actions.push(Action::RemoveWatch(watch));
                        continue;
                    }
                }
                if response.double_clicked() {
                    match row.kind {
                        RowKind::Watch(watch) => actions.push(Action::EditWatch(watch, row.name.clone())),
                        RowKind::Variable(container) if can_set && row.reference == 0 => actions.push(Action::StartEdit(container, row.name.clone(), row.value.clone())),
                        _ => {}
                    }
                } else if response.clicked() {
                    if let RowKind::Variable(container) = row.kind {
                        actions.push(Action::Select(container, row.name.clone()));
                    }
                    if row.reference != 0 {
                        actions.push(Action::Toggle(row.reference));
                    }
                }
                if !row.value.is_empty() && !row.error {
                    response.clone().on_hover_text(format!("{} = {}{}", row.name, row.value, if row.type_name.is_empty() { String::new() } else { format!("  ({})", row.type_name) }));
                }
                response.context_menu(|ui| {
                    ui.set_min_width(200.0);
                    if !matches!(row.kind, RowKind::Watch(_)) && widgets::menu_item(ui, th, icons::VISIBILITY, "Add to watches", "", !row.expression.is_empty()) {
                        actions.push(Action::AddWatch(row.expression.clone()));
                    }
                    if let RowKind::Variable(container) = row.kind {
                        let response = widgets::menu_item_response(ui, th, icons::EDIT, "Set value…", can_set);
                        if response.clicked() {
                            actions.push(Action::StartEdit(container, row.name.clone(), row.value.clone()));
                        }
                        if !can_set {
                            response.on_disabled_hover_text(tr("The debugger of this session cannot change values."));
                        }
                    }
                    if let RowKind::Watch(watch) = row.kind {
                        if widgets::menu_item(ui, th, icons::EDIT, "Edit the expression", "", true) {
                            actions.push(Action::EditWatch(watch, row.name.clone()));
                        }
                        if widgets::menu_item(ui, th, icons::DELETE, "Remove the watch", "", true) {
                            actions.push(Action::RemoveWatch(watch));
                        }
                    }
                    if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy the value", "", true) {
                        actions.push(Action::CopyValue(row.value.clone()));
                    }
                });
            }
            let _ = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
        });
        self.debugger.new_watch = new_watch;
        self.debugger.watch_edit = watch_edit;
        if let Some(session) = &mut self.debug {
            session.editing = editing;
        }

        for action in actions {
            match action {
                Action::Evaluate => self.run_evaluation(),
                Action::AddWatch(expression) => self.add_watch(expression),
                Action::RemoveWatch(index) => {
                    if index < self.debugger.saved.watches.len() {
                        self.debugger.saved.watches.remove(index);
                        self.save_debug_state();
                    }
                }
                Action::EditWatch(index, text) => self.debugger.watch_edit = (index != usize::MAX).then_some((index, text)),
                Action::CommitWatch(index, text) => {
                    self.debugger.watch_edit = None;
                    let text = text.trim().to_string();
                    if index < self.debugger.saved.watches.len() {
                        if text.is_empty() {
                            self.debugger.saved.watches.remove(index);
                        } else {
                            self.debugger.saved.watches[index] = text;
                        }
                        self.save_debug_state();
                        let watches = self.debugger.saved.watches.clone();
                        if let Some(session) = self.debug.as_mut().filter(|s| s.paused()) {
                            session.refresh_watches(&watches);
                        }
                    }
                }
                Action::CopyValue(value) => ui.ctx().copy_text(value),
                Action::Toggle(reference) => {
                    if let Some(session) = &mut self.debug {
                        if !session.expanded.remove(&reference) {
                            session.expanded.insert(reference);
                            session.request_variables(reference);
                        }
                    }
                }
                Action::Select(container, name) => {
                    if let Some(session) = &mut self.debug {
                        session.selected_variable = Some((container, name));
                    }
                }
                Action::StartEdit(container, name, value) => {
                    if let Some(session) = &mut self.debug {
                        session.selected_variable = Some((container, name.clone()));
                        session.editing = Some(VariableEdit { container, name, text: value, error: None, focus: true });
                    }
                }
                Action::CancelEdit => {
                    if let Some(session) = &mut self.debug {
                        session.editing = None;
                    }
                }
                Action::CommitEdit => {
                    if let Some(session) = &mut self.debug {
                        if let Some(edit) = session.editing.as_mut() {
                            edit.error = None;
                            edit.focus = true;
                            let id = session.client.set_variable(edit.container, &edit.name, &edit.text);
                            let pending = Pending::SetVariable { container: edit.container, name: edit.name.clone() };
                            session.pending.insert(id, pending);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn inline_values_enabled(&mut self) -> bool {
        if self.debugger.inline_values.is_none() {
            self.debugger.inline_values = Some(self.db.setting_bool(keys::DEBUG_INLINE_VALUES, true));
        }
        self.debugger.inline_values.unwrap_or(true)
    }

    /// Shows the Debug window on its Breakpoints tab (Run menu).
    pub(super) fn show_breakpoints(&mut self) {
        self.debugger.tab = DebugTab::Breakpoints;
        self.show_tool(Tool::Debug);
    }
}
