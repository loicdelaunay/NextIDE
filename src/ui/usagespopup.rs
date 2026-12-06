//! "Show usages" popup, as in Rider: the places found by Find usages, Go to definition or a
//! Code Vision hint are listed next to the pointer (or the caret) instead of the bottom panel.
//! Up/Down choose, Enter or a click opens, Escape or a click elsewhere closes; the pin button
//! moves the list to the Usages tool window.

use super::app::{App, Tool, Usage};
use super::icons;
use super::theme::Theme;
use super::widgets;
use egui::text::{LayoutJob, TextFormat};
use egui::{pos2, Event, Key, Pos2, Rect, Ui};
use std::path::Path;

const ROW_HEIGHT: f32 = 26.0;
const MAX_ROWS: usize = 14;
const WIDTH: f32 = 680.0;

pub struct UsagesPopup {
    pub title: String,
    pub items: Vec<Usage>,
    /// Top-left corner wanted for the popup (moved to stay on screen).
    pub anchor: Pos2,
    pub selected: usize,
    /// Scroll the selected row into view on the next frame.
    reveal: bool,
    /// Pass in which the popup opened: the click that opened it does not close it.
    opened_pass: u64,
    rect: Option<Rect>,
    /// Lines of the files shown in the preview, read once.
    files: std::collections::HashMap<std::path::PathBuf, std::sync::Arc<Vec<String>>>,
}

impl App {
    /// Shows `items`: one place opens directly, several go to the popup at `anchor` (the
    /// pointer, or the caret when the request came from the keyboard).
    pub(super) fn show_usages(&mut self, title: String, items: Vec<Usage>, anchor: Option<Pos2>) {
        match items.len() {
            0 => self.toast(crate::core::i18n::trf("{0}: nothing found", &[&title]), None),
            1 => {
                let one = &items[0];
                let (path, line, column, length) = (one.path.clone(), one.line, one.column, one.length);
                self.open_at(&path, line, column, length);
            }
            _ => {
                let anchor = anchor.or_else(|| self.caret_anchor()).or_else(|| self.ctx.pointer_latest_pos()).unwrap_or(pos2(200.0, 200.0));
                let opened_pass = self.ctx.cumulative_pass_nr();
                self.usages_popup = Some(UsagesPopup { title, items, anchor, selected: 0, reveal: true, opened_pass, rect: None, files: Default::default() });
            }
        }
    }

    /// Below the caret of the active editor.
    pub(super) fn caret_anchor(&self) -> Option<Pos2> {
        self.docs.get(self.active).and_then(|d| d.caret_rect()).map(|r| pos2(r.left(), r.bottom() + 2.0))
    }

    /// Keys of the popup, read before the editor so arrows and Enter do not move the caret.
    pub(super) fn usages_popup_keys(&mut self, ctx: &egui::Context) {
        let Some(popup) = self.usages_popup.as_mut() else { return };
        let count = popup.items.len();
        let (mut open, mut close) = (false, false);
        ctx.input_mut(|i| {
            i.events.retain(|event| {
                let Event::Key { key, pressed, modifiers, .. } = event else { return true };
                if !modifiers.is_none() {
                    return true;
                }
                let handled = matches!(key, Key::ArrowDown | Key::ArrowUp | Key::PageDown | Key::PageUp | Key::Home | Key::End | Key::Enter | Key::Escape);
                if handled && *pressed {
                    match key {
                        Key::ArrowDown => popup.selected = (popup.selected + 1) % count,
                        Key::ArrowUp => popup.selected = (popup.selected + count - 1) % count,
                        Key::PageDown => popup.selected = (popup.selected + MAX_ROWS).min(count - 1),
                        Key::PageUp => popup.selected = popup.selected.saturating_sub(MAX_ROWS),
                        Key::Home => popup.selected = 0,
                        Key::End => popup.selected = count - 1,
                        Key::Enter => open = true,
                        _ => close = true,
                    }
                    popup.reveal = true;
                }
                !handled
            });
        });
        if open {
            self.open_usage_popup_item();
        } else if close {
            self.usages_popup = None;
        }
    }

    fn open_usage_popup_item(&mut self) {
        if let Some(popup) = self.usages_popup.take() {
            if let Some(usage) = popup.items.get(popup.selected) {
                self.open_at(&usage.path, usage.line, usage.column, usage.length);
            }
        }
    }

    pub(super) fn usages_popup_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(popup) = self.usages_popup.as_mut() else { return };
        let c = th.c;
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let screen = ui.ctx().content_rect();
        let rows = popup.items.len().min(MAX_ROWS);
        let height = 40.0 + rows as f32 * ROW_HEIGHT + 16.0;
        let width = WIDTH.min(screen.width() - 16.0);
        // On screen: shifted left at the right edge, above the anchor at the bottom edge.
        let x = popup.anchor.x.clamp(screen.left() + 8.0, (screen.right() - width - 8.0).max(screen.left() + 8.0));
        let y = if popup.anchor.y + height > screen.bottom() - 8.0 { (popup.anchor.y - height - 24.0).max(screen.top() + 8.0) } else { popup.anchor.y };

        let mut action: Option<PopupAction> = None;
        let response = egui::Area::new(egui::Id::unique("nextide-usages-popup")).order(egui::Order::Foreground).fixed_pos(pos2(x, y)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(width - 12.0);
                // Header: what is listed, how many, and the pin to the tool window.
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(icons::MANAGE_SEARCH).font(widgets::icon_font(16.0)).color(c.primary));
                    widgets::text(ui, &popup.title, egui::FontId::proportional(13.0), c.on_surface);
                    widgets::text(ui, crate::core::i18n::trf("{0} results", &[&popup.items.len().to_string()]), widgets::small(), c.outline);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(ui, th, icons::CLOSE, "Close (Escape)").clicked() {
                            action = Some(PopupAction::Close);
                        }
                        if widgets::icon_button(ui, th, icons::PUSH_PIN, "Open in the Usages tool window").clicked() {
                            action = Some(PopupAction::Pin);
                        }
                    });
                });
                ui.add_space(2.0);
                widgets::divider(ui, th);
                ui.add_space(2.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                let reveal = std::mem::take(&mut popup.reveal);
                // Every row is laid out (not only the visible ones) so the keyboard selection
                // can always be scrolled into view.
                egui::ScrollArea::vertical().id_salt("usages-popup-list").max_height(rows as f32 * ROW_HEIGHT).auto_shrink([false, true]).show(ui, |ui| {
                    for index in 0..popup.items.len() {
                        let usage = &popup.items[index];
                        let (rect, row) = widgets::row(ui, th, ("usage-popup", index), ROW_HEIGHT, index == popup.selected);
                        if reveal && index == popup.selected {
                            ui.scroll_to_rect(rect, None);
                        }
                        if row.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            popup.selected = index;
                        }
                        paint_usage_row(ui, th, rect, usage, root.as_deref());
                        if row.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            popup.selected = index;
                            action = Some(PopupAction::Open);
                        }
                    }
                });
            });
        });
        popup.rect = Some(response.response.rect);

        // The code around the selected usage (hovered or chosen with the keys), beside the list.
        if let Some(usage) = popup.items.get(popup.selected).cloned() {
            let open = self.docs.iter().find(|d| crate::core::paths::same_path(&d.path, &usage.path)).map(|d| d.buffer.text());
            let popup = self.usages_popup.as_mut().expect("shown above");
            let lines = popup
                .files
                .entry(usage.path.clone())
                .or_insert_with(|| std::sync::Arc::new(open.or_else(|| std::fs::read_to_string(&usage.path).ok()).unwrap_or_default().lines().map(String::from).collect()))
                .clone();
            show_context(ui.ctx(), th, response.response.rect, &usage, &lines, root.as_deref());
        }
        let Some(popup) = self.usages_popup.as_mut() else { return };

        // A click elsewhere closes the popup (not the click that opened it).
        let clicked_outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !response.response.rect.contains(p)));
        if action.is_none() && clicked_outside && ui.ctx().cumulative_pass_nr() > popup.opened_pass + 1 {
            action = Some(PopupAction::Close);
        }
        match action {
            Some(PopupAction::Open) => self.open_usage_popup_item(),
            Some(PopupAction::Close) => self.usages_popup = None,
            Some(PopupAction::Pin) => {
                if let Some(popup) = self.usages_popup.take() {
                    self.usages = (popup.title, popup.items);
                    self.show_tool(Tool::Usages);
                }
            }
            None => {}
        }
    }
}

/// Lines around a usage, coloured like the code, the usage's line marked and its match
/// emphasised: beside the list (right, or left when there is no room).
fn show_context(ctx: &egui::Context, th: &Theme, list: Rect, usage: &Usage, lines: &[String], root: Option<&Path>) {
    let c = th.c;
    if lines.is_empty() || usage.line == 0 {
        return;
    }
    let screen = ctx.content_rect();
    // Beside the list where there is room (right first), else under it.
    let (room_right, room_left) = (screen.right() - list.right() - 16.0, list.left() - screen.left() - 16.0);
    let (x, y, width) = if room_right >= 360.0 {
        (list.right() + 8.0, list.top(), room_right.min(600.0))
    } else if room_left >= 360.0 {
        let width = room_left.min(600.0);
        (list.left() - 8.0 - width, list.top(), width)
    } else {
        (list.left(), list.bottom() + 8.0, list.width().min(700.0))
    };
    let center = usage.line - 1;
    let first = center.saturating_sub(6);
    let last = (center + 7).min(lines.len());
    // The snippet coloured at once (constructs over several lines stay right).
    let snippet: String = lines[first..last].iter().map(|l| l.replace('\t', "    ")).collect::<Vec<_>>().join("\n");
    let language = crate::core::syntax::Language::from_path(&usage.path);
    let spans = crate::core::syntax::Syntax::new(language)
        .map(|mut syntax| {
            let rope = ropey::Rope::from_str(&snippet);
            syntax.reparse(&rope);
            syntax.highlights(&rope, 0..snippet.len())
        })
        .unwrap_or_default();
    let font = widgets::mono(12.5);
    egui::Area::new(egui::Id::unique("nextide-usage-context")).order(egui::Order::Foreground).fixed_pos(pos2(x, y)).interactable(false).show(ctx, |ui| {
        widgets::popup_frame(th).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.set_width(width - 20.0);
            let file = usage.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let folder = usage.path.parent().and_then(|p| root.and_then(|r| p.strip_prefix(r).ok())).map(|p| p.display().to_string()).unwrap_or_default();
            ui.horizontal(|ui| {
                super::fileicons::paint(ui.painter(), ui.cursor().left_center() + egui::vec2(8.0, 0.0), 14.0, &usage.path, false);
                ui.add_space(18.0);
                widgets::text(ui, format!("{file}:{}", usage.line), widgets::label(), c.on_surface);
                ui.label(egui::RichText::new(folder).font(widgets::small()).color(c.outline)); // a path: not translated
            });
            ui.add_space(4.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut offset = 0;
            for (index, text) in snippet.split('\n').enumerate() {
                let number = first + index + 1;
                let current = number == usage.line;
                let mut job = LayoutJob::default();
                job.append(&format!("{number:>5}  "), 0.0, TextFormat { font_id: font.clone(), color: if current { c.primary } else { c.outline }, ..Default::default() });
                // The match on the usage's line: its chars (the tabs were widened above).
                let tabs = lines.get(first + index).map(|l| l.chars().take(usage.column).filter(|c| *c == '\t').count() * 3).unwrap_or(0);
                let (match_start, match_end) = if current { (usage.column + tabs, usage.column + tabs + usage.length.max(1)) } else { (usize::MAX, usize::MAX) };
                for (char_index, (byte, ch)) in text.char_indices().enumerate() {
                    let absolute = offset + byte;
                    let token = spans.iter().find(|(r, _)| r.start <= absolute && absolute < r.end).map(|(_, t)| *t);
                    let color = token.map(|t| th.syntax(t)).unwrap_or(c.on_surface);
                    let emphasised = char_index >= match_start && char_index < match_end;
                    let format = TextFormat {
                        font_id: if emphasised { egui::FontId::new(12.5, super::theme::mono_bold()) } else { font.clone() },
                        color,
                        background: if emphasised { Theme::alpha(c.primary, 0.25) } else { egui::Color32::TRANSPARENT },
                        ..Default::default()
                    };
                    job.append(&ch.to_string(), 0.0, format);
                }
                offset += text.len() + 1;
                job.wrap.max_width = width - 30.0;
                job.wrap.max_rows = 1;
                job.wrap.overflow_character = Some('…');
                let galley = ui.painter().layout_job(job);
                let (rect, _) = ui.allocate_exact_size(egui::vec2(width - 20.0, galley.size().y + 3.0), egui::Sense::hover());
                if current {
                    ui.painter().rect_filled(rect, 3.0, Theme::alpha(c.primary, 0.10));
                }
                ui.painter().galley(pos2(rect.left(), rect.top() + 1.5), galley, c.on_surface);
            }
        });
    });
}

enum PopupAction {
    Open,
    Close,
    Pin,
}

/// File icon, the line with the match highlighted, and the place on the right.
fn paint_usage_row(ui: &Ui, th: &Theme, rect: Rect, usage: &Usage, root: Option<&Path>) {
    let c = th.c;
    let painter = ui.painter();
    super::fileicons::paint(painter, pos2(rect.left() + 18.0, rect.center().y), 16.0, &usage.path, false);

    // Right: file name and line, then the folder, dimmed.
    let name = usage.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let place = format!("{name}:{}", usage.line);
    let folder = usage.path.parent().map(|p| match root {
        Some(root) => p.strip_prefix(root).map(|r| r.display().to_string()).unwrap_or_else(|_| p.display().to_string()),
        None => p.display().to_string(),
    }).unwrap_or_default();
    let place_width = widgets::text_width(ui, &place, &widgets::small()).min(220.0);
    let folder_width = if folder.is_empty() { 0.0 } else { widgets::text_width(ui, &folder, &widgets::small()).min(160.0) };
    let right = rect.right() - 10.0;
    if folder_width > 0.0 {
        widgets::paint_text_clipped(ui, pos2(right - folder_width, rect.center().y), folder_width, &folder, widgets::small(), c.outline);
    }
    let place_left = right - folder_width - if folder_width > 0.0 { 10.0 } else { 0.0 } - place_width;
    widgets::paint_text_clipped(ui, pos2(place_left, rect.center().y), place_width, &place, widgets::small(), c.on_surface_variant);

    // Left: the code, without its indentation, the match in bold on a tinted background.
    let text_left = rect.left() + 34.0;
    let max_width = (place_left - text_left - 16.0).max(40.0);
    let mut job = highlighted_line(&usage.text, usage.column, usage.length, th);
    job.wrap = egui::text::TextWrapping { max_width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = painter.layout_job(job);
    painter.galley(pos2(text_left, rect.center().y - galley.size().y / 2.0), galley, c.on_surface);
}

/// `text` without its leading blanks, with the characters `column..column + length` emphasised.
pub fn highlighted_line(text: &str, column: usize, length: usize, th: &Theme) -> LayoutJob {
    let c = th.c;
    let chars: Vec<char> = text.trim_end().chars().collect();
    let indent = chars.iter().take_while(|c| c.is_whitespace()).count();
    let start = column.max(indent).min(chars.len());
    let end = (column + length).max(start).min(chars.len());
    let plain = TextFormat { font_id: widgets::mono(12.5), color: c.on_surface, ..Default::default() };
    let strong = TextFormat { font_id: egui::FontId::new(12.5, super::theme::mono_bold()), color: c.on_surface, background: Theme::alpha(c.primary, 0.22), ..Default::default() };
    let mut job = LayoutJob::default();
    job.append(&chars[indent..start].iter().collect::<String>(), 0.0, plain.clone());
    if end > start {
        job.append(&chars[start..end].iter().collect::<String>(), 0.0, strong);
    }
    job.append(&chars[end..].iter().collect::<String>(), 0.0, plain);
    job
}
