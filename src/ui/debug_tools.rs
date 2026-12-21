//! The debugger beyond its window: values in the editor (hover popup, inline values of the
//! current frame), "Attach to process…", debugging a .NET test (the test host waits for the
//! debugger with `VSTEST_HOST_DEBUG=1`) and the popups drawn over the window.

use super::app::{App, Msg, Tool};
use super::debug::{DebugMsg, DebugSession, Pending};
use super::debug_editor::{InlineValue, expression_at};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::dap::Variable;
use crate::core::i18n::trf;
use crate::core::debugadapter::{self, AdapterKind, DebugAdapter, Target};
use crate::core::process::CancelToken;
use crate::core::processes::{self, ProcessInfo};
use crate::core::syntax::SymbolKind;
use crate::core::unittest::{self, Framework, Outcome, RunPlan, TestResult};
use egui::{Align2, Rect, Sense, Ui, pos2, vec2};
use std::ops::Range;
use std::path::PathBuf;

/// Height of the value popup's list before it scrolls, when no size was chosen.
const HOVER_HEIGHT: f32 = 480.0;
/// Widest the value popup grows to fit its values, when no size was chosen.
const HOVER_WIDTH: f32 = 560.0;
/// Smallest size of the value popup's list.
const HOVER_MIN: egui::Vec2 = egui::Vec2::new(240.0, 100.0);

/// A size saved as "width,height".
fn parse_size(text: &str) -> Option<egui::Vec2> {
    let (w, h) = text.split_once(',')?;
    let (w, h) = (w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then(|| vec2(w, h))
}

/// The value popup of the editor while paused.
#[derive(Debug, Clone)]
pub struct HoverValue {
    pub path: PathBuf,
    pub at: usize,
    pub range: Range<usize>,
    pub expression: String,
    /// The word on screen: the popup opens under it.
    pub anchor: Option<Rect>,
    pub result: Option<Result<Variable, String>>,
    /// When the pointer left the word and the popup.
    pub left_at: Option<f64>,
    /// Asked from the keyboard (quick documentation): stays until the caret moves.
    pub pinned: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct AttachDialog {
    pub filter: String,
    pub processes: Option<Vec<ProcessInfo>>,
    pub selected: Option<u32>,
    pub focus: bool,
}

/// The adapter that can attach to a process: netcoredbg for .NET, debugpy for Python, the
/// native debugger otherwise.
pub fn adapter_for_process(process: &ProcessInfo) -> AdapterKind {
    let command = process.command.to_lowercase();
    if process.dotnet {
        AdapterKind::NetCoreDbg
    } else if process.name.to_lowercase().starts_with("python") || command.split_whitespace().next().is_some_and(|p| p.contains("python")) {
        AdapterKind::Debugpy
    } else {
        AdapterKind::LldbDap
    }
}

/// The values of the locals shown after the lines of the frame, from its first line (the
/// function's) to the current one: each local named on a line (not as a member `x.name`),
/// once per line, in order.
pub fn inline_values(lines: &[(usize, String)], locals: &[(String, String)]) -> Vec<InlineValue> {
    let mut values = Vec::new();
    for (line, text) in lines {
        let chars: Vec<char> = text.chars().collect();
        let mut seen: Vec<&str> = Vec::new();
        let mut i = 0;
        // A line comment ends what is looked at.
        let end = text.find("//").or_else(|| text.find('#')).map(|b| text[..b].chars().count()).unwrap_or(chars.len());
        let mut quote: Option<char> = None;
        while i < end {
            let ch = chars[i];
            if let Some(q) = quote {
                if ch == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if ch == '"' || ch == '\'' {
                quote = Some(ch);
                i += 1;
                continue;
            }
            if ch.is_alphabetic() || ch == '_' {
                let start = i;
                while i < end && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                let member = start > 0 && chars[start - 1] == '.';
                if !member {
                    if let Some((name, value)) = locals.iter().find(|(n, _)| *n == word) {
                        if !seen.contains(&name.as_str()) {
                            seen.push(name.as_str());
                            let value = if value.chars().count() > 40 { format!("{}…", value.chars().take(40).collect::<String>()) } else { value.clone() };
                            values.push(InlineValue { line: *line, text: format!("{name} = {value}"), error: false });
                        }
                    }
                }
                continue;
            }
            i += 1;
        }
    }
    values
}

impl App {
    /// Recomputes the values shown in the editor for the current frame.
    pub(super) fn refresh_inline_values(&mut self) {
        match self.debug.take() {
            Some(session) => {
                self.inline_values_for(&session);
                self.debug = Some(session);
            }
            None => self.docs.iter_mut().for_each(|d| d.inline_values.clear()),
        }
    }

    pub(super) fn inline_values_for(&mut self, session: &DebugSession) {
        for doc in &mut self.docs {
            doc.inline_values.clear();
        }
        if !session.paused() {
            return;
        }
        let Some(frame) = session.frames.get(session.selected_frame) else { return };
        let Some(path) = frame.path.clone() else { return };
        let enabled = self.inline_values_enabled();
        let Some(doc) = self.docs.iter_mut().find(|d| crate::core::paths::same_path(&d.path, &path)) else { return };
        let line = frame.line.max(1);
        let mut values = Vec::new();
        if enabled {
            if let Some(locals) = session.variables.get(&session.inline_scope) {
                // From the function's first line (or a few lines above) to the current one.
                let symbols = doc.symbols();
                let start = symbols
                    .iter()
                    .filter(|s| s.line <= line && matches!(s.kind, SymbolKind::Method | SymbolKind::Function | SymbolKind::Constructor | SymbolKind::Property))
                    .map(|s| s.line)
                    .max()
                    .unwrap_or(line.saturating_sub(20))
                    .max(line.saturating_sub(60))
                    .max(1);
                let lines: Vec<(usize, String)> = (start..=line).filter(|l| *l <= doc.buffer.line_count()).map(|l| (l, doc.buffer.line(l - 1))).collect();
                let locals: Vec<(String, String)> = locals.iter().filter(|v| !v.value.is_empty()).map(|v| (v.name.clone(), v.value.clone())).collect();
                values = inline_values(&lines, &locals);
            }
        }
        if let Some(exception) = &session.exception {
            if session.thread == session.stopped_thread && session.frames.iter().position(|f| f.path.is_some()) == Some(session.selected_frame) {
                values.insert(0, InlineValue { line, text: exception.summary(), error: true });
            }
        }
        doc.inline_values = values;
    }

    /// The pointer rests on a word while paused (or quick documentation is asked at the
    /// caret, as VS Code's "show hover" does while debugging): its value instead of the
    /// documentation. False when the debugger has nothing to say (the card shows).
    pub(super) fn debug_hover(&mut self, index: usize, at: usize, pinned: bool) -> bool {
        if std::mem::take(&mut self.debugger.skip_hover) {
            return false;
        }
        let Some(session) = self.debug.as_mut().filter(|s| s.paused()) else { return false };
        let Some(doc) = self.docs.get_mut(index) else { return false };
        let Some((range, expression)) = expression_at(doc, at) else { return false };
        if self.debugger.hover.as_ref().is_some_and(|h| h.expression == expression && h.range == range && crate::core::paths::same_path(&h.path, &doc.path)) {
            return true;
        }
        let anchor = doc.probe_rect(range.start).or_else(|| doc.caret_rect().filter(|_| pinned));
        let context = if session.caps.evaluate_for_hovers { "hover" } else { "watch" };
        let id = session.client.evaluate(&expression, session.frame_id(), context);
        session.pending.insert(id, Pending::Hover(expression.clone()));
        self.debugger.hover = Some(HoverValue { path: doc.path.clone(), at, range, expression, anchor, result: None, left_at: None, pinned: pinned.then_some(doc.sel.head) });
        doc.hover = None;
        true
    }

    /// The value of a hovered expression arrived. When it cannot be evaluated (a type, a
    /// method), the documentation card shows instead.
    pub(super) fn on_hover_value(&mut self, expression: &str, result: Result<Variable, String>) {
        let Some(hover) = self.debugger.hover.as_mut().filter(|h| h.expression == expression) else { return };
        match result {
            Ok(value) => hover.result = Some(Ok(value)),
            Err(_) => {
                let (path, at, hover_pinned) = (hover.path.clone(), hover.at, hover.pinned.is_some());
                self.debugger.hover = None;
                if let Some(index) = self.docs.iter().position(|d| crate::core::paths::same_path(&d.path, &path)) {
                    self.debugger.skip_hover = true;
                    self.hover_at(index, at, hover_pinned);
                    self.debugger.skip_hover = false;
                }
            }
        }
    }

    /// Popups of the debugger over the window: breakpoint, value under the pointer, attach.
    pub(super) fn debug_overlays(&mut self, ui: &mut Ui, th: &Theme) {
        let ctx = ui.ctx().clone();
        self.breakpoint_popup_ui(&ctx, th);
        self.hover_value_ui(&ctx, th);
        self.attach_dialog_ui(&ctx, th);
    }

    fn hover_value_ui(&mut self, ctx: &egui::Context, th: &Theme) {
        let Some(mut hover) = self.debugger.hover.take() else { return };
        let Some(Ok(value)) = hover.result.clone() else {
            self.debugger.hover = Some(hover);
            return;
        };
        let Some(anchor) = hover.anchor else { return };
        let Some(session) = self.debug.as_ref().filter(|s| s.paused()) else { return };
        let c = th.c;
        let mut toggle: Option<i64> = None;
        let mut watch: Option<String> = None;
        // The value, then its expanded children.
        struct Line {
            depth: usize,
            name: String,
            value: String,
            type_name: String,
            reference: i64,
            expression: String,
        }
        let mut lines = vec![Line { depth: 0, name: value.name.clone(), value: value.value.clone(), type_name: value.type_name.clone(), reference: value.reference, expression: hover.expression.clone() }];
        fn children(session: &DebugSession, reference: i64, depth: usize, lines: &mut Vec<Line>) {
            if !session.expanded.contains(&reference) || depth > 6 {
                return;
            }
            for variable in session.variables.get(&reference).into_iter().flatten().take(200) {
                lines.push(Line { depth, name: variable.name.clone(), value: variable.value.clone(), type_name: variable.type_name.clone(), reference: variable.reference, expression: if variable.evaluate_name.is_empty() { variable.name.clone() } else { variable.evaluate_name.clone() } });
                children(session, variable.reference, depth + 1, lines);
            }
        }
        children(session, value.reference, 1, &mut lines);
        // The size chosen with the grip (bottom right), else the values decide the width.
        let screen = ctx.content_rect();
        let largest = vec2((screen.width() - 40.0).max(HOVER_MIN.x), (screen.height() - 80.0).max(HOVER_MIN.y));
        let size = self.debugger.hover_resize.or_else(|| self.db.setting(crate::core::db::keys::DEBUG_HOVER_SIZE).as_deref().and_then(parse_size)).map(|s| s.clamp(HOVER_MIN, largest));
        let grip_id = egui::Id::unique("debug-hover-value-grip");
        let mut grip_dragged: Option<egui::Vec2> = None;
        let (mut grip_dragging, mut grip_reset, mut grip_active) = (false, false, false);
        let area = egui::Area::new(egui::Id::unique("debug-hover-value")).order(egui::Order::Tooltip).fixed_pos(anchor.left_bottom() + vec2(-6.0, 4.0)).show(ctx, |ui| {
            let frame = widgets::popup_frame(th).show(ui, |ui| {
                match size {
                    Some(size) => {
                        ui.set_min_width(size.x);
                        ui.set_max_width(size.x);
                    }
                    None => ui.set_max_width(HOVER_WIDTH),
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                // At least this height once the values need it: an area only offers the room of
                // its last frame, so without it the list stayed as small as when it opened.
                let height = size.map_or(HOVER_HEIGHT, |s| s.y);
                let viewport = egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height).show(ui, |ui| {
                    let name_room = size.map_or(200.0, |s| (s.x * 0.4).max(200.0));
                    for (index, line) in lines.iter().enumerate() {
                        let width = match size {
                            Some(_) => ui.available_width(),
                            None => (widgets::text_width(ui, &format!("{} = {}  {}", line.name, line.value, line.type_name), &widgets::mono(12.0)) + 40.0 + line.depth as f32 * 14.0).clamp(200.0, HOVER_WIDTH),
                        };
                        let (rect, response) = ui.allocate_exact_size(vec2(width, widgets::dense(22.0)), Sense::click());
                        if response.hovered() {
                            ui.painter().rect_filled(rect, 4.0, th.hover());
                        }
                        let mut x = rect.left() + 4.0 + line.depth as f32 * 14.0;
                        if line.reference != 0 {
                            let glyph = if session.expanded.contains(&line.reference) { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                            ui.painter().text(pos2(x + 7.0, rect.center().y), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                        }
                        x += 18.0;
                        let name_color = if index == 0 { c.on_surface } else { th.syntax(crate::core::syntax::Token::Property) };
                        let name_width = widgets::paint_text_clipped(ui, pos2(x, rect.center().y), name_room, &line.name, widgets::mono(12.0), name_color);
                        let text = format!(" = {}", line.value);
                        let value_width = widgets::paint_text_clipped(ui, pos2(x + name_width, rect.center().y), rect.right() - x - name_width - 8.0, &text, widgets::mono(12.0), c.on_surface);
                        if !line.type_name.is_empty() {
                            widgets::paint_text_clipped(ui, pos2(x + name_width + value_width + 10.0, rect.center().y), (rect.right() - x - name_width - value_width - 12.0).max(0.0), &line.type_name, widgets::small(), c.outline);
                        }
                        if response.clicked() && line.reference != 0 {
                            toggle = Some(line.reference);
                        }
                        response.context_menu(|ui| {
                            if widgets::menu_item(ui, th, icons::VISIBILITY, "Add to watches", "", true) {
                                watch = Some(line.expression.clone());
                            }
                            if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy the value", "", true) {
                                ui.ctx().copy_text(line.value.clone());
                            }
                        });
                    }
                })
                .inner_rect
                .size();
                ui.add_space(8.0); // room for the grip under the last value
                viewport
            });
            // The grip in the bottom right corner: drag to resize, double-click for the default.
            let corner = frame.response.rect.right_bottom();
            let grip_rect = Rect::from_min_max(corner - vec2(16.0, 16.0), corner);
            let grip = ui.interact(grip_rect, grip_id, Sense::click_and_drag()).on_hover_text(crate::core::i18n::tr("Drag to resize · double-click: default size"));
            grip_active = grip.hovered() || grip.dragged();
            if grip_active {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
            }
            let color = if grip_active { c.primary } else { c.outline };
            for step in [4.0, 8.0, 12.0] {
                ui.painter().line_segment([corner - vec2(step + 2.0, 3.0), corner - vec2(3.0, step + 2.0)], egui::Stroke::new(1.2, color));
            }
            if grip.dragged() {
                grip_dragged = Some(size.unwrap_or(frame.inner) + grip.drag_delta());
            }
            grip_dragging = grip.dragged();
            grip_reset = grip.double_clicked();
        });
        if let Some(new_size) = grip_dragged {
            self.debugger.hover_resize = Some(new_size.clamp(HOVER_MIN, largest));
        }
        // Released (or the popup went away during the drag): the size is kept for next time.
        if !grip_dragging {
            if let Some(chosen) = self.debugger.hover_resize.take() {
                self.db.set_setting(crate::core::db::keys::DEBUG_HOVER_SIZE, &format!("{:.0},{:.0}", chosen.x, chosen.y));
            }
        }
        if grip_reset {
            self.debugger.hover_resize = None;
            self.db.set_setting(crate::core::db::keys::DEBUG_HOVER_SIZE, "");
        }
        // Closes when the pointer has left both the word and the popup for a moment.
        let now = ctx.input(|i| i.time);
        let pointer = ctx.pointer_hover_pos();
        let inside = pointer.is_some_and(|p| anchor.expand(2.0).contains(p) || area.response.rect.expand(6.0).contains(p)) || area.response.context_menu_opened() || grip_active || self.debugger.hover_resize.is_some();
        let caret = self.docs.iter().find(|d| crate::core::paths::same_path(&d.path, &hover.path)).map(|d| d.sel.head);
        if let Some(head) = hover.pinned {
            // Asked from the keyboard: stays while the caret does.
            hover.left_at = if caret == Some(head) { None } else { Some(now - 1.0) };
        } else if inside {
            hover.left_at = None;
        } else if hover.left_at.is_none() {
            hover.left_at = Some(now);
        }
        let gone = hover.left_at.is_some_and(|t| now - t > 0.35) || ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.events.iter().any(|e| matches!(e, egui::Event::Text(_))));
        if !gone {
            ctx.request_repaint_after_secs(0.1);
            self.debugger.hover = Some(hover);
        }
        if let Some(reference) = toggle {
            if let Some(session) = &mut self.debug {
                if !session.expanded.remove(&reference) {
                    session.expanded.insert(reference);
                    session.request_variables(reference);
                }
            }
        }
        if let Some(expression) = watch {
            self.add_watch(expression);
        }
    }

    pub(super) fn open_attach_dialog(&mut self) {
        self.debugger.attach = Some(AttachDialog { focus: true, ..Default::default() });
        self.refresh_processes();
    }

    fn refresh_processes(&mut self) {
        if let Some(dialog) = &mut self.debugger.attach {
            dialog.processes = None;
        }
        self.spawn(move |tx, _| {
            let _ = tx.send(Msg::Debug(DebugMsg::Processes(processes::list())));
        });
    }

    /// Attaches the right adapter to a local process.
    pub(super) fn attach_to_process(&mut self, process: ProcessInfo) {
        self.attach_debugger(process, true);
    }

    /// Attaches the debugger to a process; `clear_log` empties the Run window first (not when
    /// the process is an app NextIDE just started there).
    pub(super) fn attach_debugger(&mut self, process: ProcessInfo, clear_log: bool) {
        let kind = adapter_for_process(&process);
        if kind == AdapterKind::NetCoreDbg && !self.ensure_netcoredbg() {
            return;
        }
        let paths = self.paths.clone();
        let dir = self.solution.as_ref().map(|s| s.root.clone()).unwrap_or_else(std::env::temp_dir);
        if clear_log {
            self.run_log.clear();
        }
        self.debugger.missing = None;
        self.spawn(move |tx, _| {
            let msg = match debugadapter::locate(&paths, kind, &dir) {
                Ok(adapter) => DebugMsg::Ready { adapter, target: Target::Attach { pid: process.pid }, title: format!("{} ({})", process.name, process.pid) },
                Err(missing) => DebugMsg::Missing(missing),
            };
            let _ = tx.send(Msg::Debug(msg));
        });
    }

    fn attach_dialog_ui(&mut self, ctx: &egui::Context, th: &Theme) {
        let Some(mut dialog) = self.debugger.attach.take() else { return };
        let c = th.c;
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut attach: Option<ProcessInfo> = None;
        let mut refresh = false;
        let screen = ctx.content_rect();
        let size = vec2(720.0_f32.min(screen.width() - 40.0), 520.0_f32.min(screen.height() - 60.0));
        // A scrim under the dialog.
        egui::Area::new(egui::Id::unique("attach-scrim")).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
            let response = ui.allocate_rect(screen, Sense::click());
            ui.ctx().layer_painter(ui.layer_id()).rect_filled(screen, 0.0, egui::Color32::from_black_alpha(90));
            if response.clicked() {
                close = true;
            }
        });
        egui::Area::new(egui::Id::unique("attach-dialog")).order(egui::Order::Foreground).fixed_pos(screen.center() - size / 2.0).show(ctx, |ui| {
            widgets::dialog_frame(th).show(ui, |ui| {
                ui.set_width(size.x - 48.0);
                ui.set_height(size.y - 48.0);
                widgets::text(ui, "Attach to process", widgets::title_large(), c.on_surface);
                ui.add_space(4.0);
                widgets::text(ui, ".NET processes are listed first. The debugger is chosen from the process: netcoredbg for .NET, debugpy for Python, lldb-dap or gdb otherwise.", widgets::small(), c.on_surface_variant);
                ui.add_space(8.0);
                let response = widgets::text_field(ui, th, &mut dialog.filter, "Filter by name, command line or id", Some(icons::SEARCH), 0.0, true);
                if std::mem::take(&mut dialog.focus) {
                    response.request_focus();
                }
                ui.add_space(6.0);
                let list: Vec<ProcessInfo> = dialog.processes.as_ref().map(|all| all.iter().filter(|p| processes::matches(p, &dialog.filter)).cloned().collect()).unwrap_or_default();
                if dialog.selected.is_none_or(|pid| !list.iter().any(|p| p.pid == pid)) {
                    dialog.selected = list.first().map(|p| p.pid);
                }
                if (response.has_focus() || response.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    attach = list.iter().find(|p| Some(p.pid) == dialog.selected).cloned();
                }
                let list_height = (ui.available_height() - 50.0).max(80.0);
                egui::ScrollArea::vertical().max_height(list_height).auto_shrink([false, false]).show_rows(ui, widgets::dense(28.0), list.len(), |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for process in &list[range] {
                        let selected = dialog.selected == Some(process.pid);
                        let (rect, row) = widgets::row(ui, th, ("process", process.pid), 28.0, selected);
                        let fg = if selected { c.on_secondary_container } else { c.on_surface };
                        ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, process.pid.to_string(), widgets::mono(12.0), Theme::alpha(fg, 0.7));
                        let mut x = rect.left() + 76.0;
                        if process.dotnet {
                            x += widgets::paint_badge(ui, pos2(x + 34.0, rect.center().y), ".NET", c.tertiary_container, c.on_tertiary_container).max(30.0) - 26.0;
                        }
                        let width = widgets::paint_text_clipped(ui, pos2(x, rect.center().y), 200.0, &process.name, widgets::body(), fg);
                        widgets::paint_text_clipped(ui, pos2(x + width + 12.0, rect.center().y), rect.right() - x - width - 24.0, &process.command, widgets::small(), c.outline);
                        if row.double_clicked() {
                            attach = Some(process.clone());
                        } else if row.clicked() {
                            dialog.selected = Some(process.pid);
                        }
                    }
                });
                if dialog.processes.is_none() {
                    widgets::text(ui, "Listing the processes…", widgets::small(), c.outline);
                } else if list.is_empty() {
                    widgets::text(ui, "No process matches.", widgets::small(), c.outline);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if widgets::button(ui, th, Btn::Text, Some(icons::REFRESH), "Refresh").clicked() {
                        refresh = true;
                    }
                    let chosen = list.iter().find(|p| Some(p.pid) == dialog.selected).cloned();
                    if let Some(process) = &chosen {
                        widgets::text(ui, trf("Debugger: {0}", &[adapter_for_process(process).label()]), widgets::small(), c.on_surface_variant);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(chosen.is_some(), |ui| {
                            if widgets::button(ui, th, Btn::Filled, Some(icons::BUG_REPORT), "Attach").clicked() {
                                attach = chosen.clone();
                            }
                        });
                        if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            });
        });
        if let Some(process) = attach {
            self.attach_to_process(process);
        } else if !close {
            self.debugger.attach = Some(dialog);
            if refresh {
                self.refresh_processes();
            }
        }
    }

    /// Debug a .NET test: `dotnet test` with `VSTEST_HOST_DEBUG=1` makes the test host wait
    /// and print its process id; the debugger then attaches to it.
    pub(super) fn debug_tests(&mut self, ids: Vec<String>) {
        if self.tests.running.is_some() {
            self.toast("Tests are already running.", None);
            return;
        }
        if self.debug.is_some() {
            self.toast("A debug session is already running.", None);
            return;
        }
        let Some(solution) = self.solution.clone() else { return };
        let wanted: Vec<_> = self.tests.cases.iter().filter(|c| ids.is_empty() || ids.contains(&c.id)).cloned().collect();
        let Some(project) = solution.projects.iter().find(|p| unittest::framework(p) == Some(Framework::DotNet) && wanted.iter().any(|c| c.project == p.path)).cloned() else {
            self.toast("Debugging tests is available for .NET tests.", None);
            return;
        };
        if !self.ensure_netcoredbg() {
            return;
        }
        self.save_all();
        let known: Vec<_> = self.tests.cases.iter().filter(|c| c.project == project.path).cloned().collect();
        let selected: Vec<_> = wanted.into_iter().filter(|c| c.project == project.path).collect();
        let all = ids.is_empty() || selected.len() == known.len();
        let plan = RunPlan { project: project.path.clone(), framework: Framework::DotNet, dir: project.dir().to_path_buf(), tests: if all { vec![] } else { selected.clone() }, known: known.clone(), configuration: self.configuration.clone() };
        self.tests.pending.clear();
        for case in if all { &known } else { &selected } {
            self.tests.pending.insert(case.id.clone());
            self.tests.results.insert(case.id.clone(), TestResult::new(Outcome::Running));
        }
        let cancel = CancelToken::new();
        self.tests.running = Some(cancel.clone());
        self.tests.output.clear();
        self.tests.summary = None;
        self.tests.started = self.ctx.input(|i| i.time);
        self.show_tool(Tool::Tests);
        self.refresh_test_marks();
        self.debugger.test_host_wanted = true;
        self.run_log.clear();
        let (paths, env) = (self.paths.clone(), self.env.clone());
        self.spawn_or(|e| Msg::TestsFinished { cancelled: false, error: Some(e) }, move |tx, ctx| {
            let (out_tx, out_ctx) = (tx.clone(), ctx.clone());
            let (event_tx, event_ctx) = (tx.clone(), ctx.clone());
            let attached = std::sync::atomic::AtomicBool::new(false);
            let result = unittest::run_with_env(
                &paths,
                &env,
                &plan,
                &[("VSTEST_HOST_DEBUG".to_string(), "1".to_string())],
                &cancel,
                move |line, is_error| {
                    if let Some(pid) = processes::test_host_pid(&line) {
                        if !attached.swap(true, std::sync::atomic::Ordering::Relaxed) {
                            let _ = out_tx.send(Msg::Debug(DebugMsg::TestHost(pid)));
                        }
                    }
                    let _ = out_tx.send(Msg::TestOutput(line, is_error));
                    out_ctx.request_repaint();
                },
                move |event| {
                    let _ = event_tx.send(Msg::TestEvent(event));
                    event_ctx.request_repaint();
                },
            );
            let _ = tx.send(Msg::TestsFinished { cancelled: cancel.is_cancelled(), error: result.err() });
        });
    }

    /// The test host printed its process id: attach netcoredbg to it.
    pub(super) fn attach_test_host(&mut self, pid: u32) {
        if !std::mem::take(&mut self.debugger.test_host_wanted) {
            return;
        }
        let Some(debugger) = crate::core::sdk::debugger_executable(&self.paths) else { return };
        self.run_log.push((format!("The test host (process {pid}) waits for the debugger."), crate::core::build::OutputKind::Info));
        self.start_session(DebugAdapter::netcoredbg(debugger), Target::Attach { pid }, format!("testhost ({pid})"));
    }
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn the_value_popup_size_is_read_back() {
        assert_eq!(parse_size("640,480"), Some(egui::vec2(640.0, 480.0)));
        assert_eq!(parse_size(" 700 , 300 "), Some(egui::vec2(700.0, 300.0)));
        assert_eq!(parse_size(""), None, "default size");
        assert_eq!(parse_size("640"), None);
        assert_eq!(parse_size("-5,10"), None);
        assert_eq!(parse_size("NaN,10"), None);
    }

    use super::*;

    #[test]
    fn inline_values_follow_the_locals_named_on_each_line() {
        let lines = vec![
            (10, "def main():".to_string()),
            (11, "    stock = Inventory()".to_string()),
            (12, "    total = stock.total() + count  # count of items".to_string()),
            (13, "    print(\"total\", total, total)".to_string()),
            (14, "    self.total = 2".to_string()),
        ];
        let locals = vec![("stock".to_string(), "Inventory(items=[])".to_string()), ("total".to_string(), "15.0".to_string()), ("count".to_string(), "3".to_string())];
        let values: Vec<(usize, String)> = inline_values(&lines, &locals).into_iter().map(|v| (v.line, v.text)).collect();
        assert_eq!(values, [
            (11, "stock = Inventory(items=[])".to_string()),
            (12, "total = 15.0".to_string()),
            (12, "stock = Inventory(items=[])".to_string()),
            (12, "count = 3".to_string()),
            (13, "total = 15.0".to_string()),
        ]);
        let long = vec![("text".to_string(), "x".repeat(100))];
        assert!(inline_values(&[(1, "print(text)".into())], &long)[0].text.ends_with('…'));
    }

    #[test]
    fn processes_get_the_debugger_that_can_attach() {
        let process = |name: &str, command: &str, dotnet| ProcessInfo { pid: 1, name: name.into(), command: command.into(), dotnet };
        assert_eq!(adapter_for_process(&process("Api", "/w/bin/Api", true)), AdapterKind::NetCoreDbg);
        assert_eq!(adapter_for_process(&process("python3", "/usr/bin/python3 main.py", false)), AdapterKind::Debugpy);
        assert_eq!(adapter_for_process(&process("app", "/w/target/debug/app", false)), AdapterKind::LldbDap);
    }
}
