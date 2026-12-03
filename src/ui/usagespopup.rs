//! "Show usages" popup, as in Rider: the places found by Find usages, Go to definition or a
//! Code Vision hint are listed next to the pointer (or the caret) instead of the bottom panel.
//! Up/Down choose, Enter or a click opens, Escape or a click elsewhere closes; the pin button
//! moves the list to the Usages tool window.

use super::app::{App, Bottom, Usage};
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
}

impl App {
    /// Shows `items`: one place opens directly, several go to the popup at `anchor` (the
    /// pointer, or the caret when the request came from the keyboard).
    pub(super) fn show_usages(&mut self, title: String, items: Vec<Usage>, anchor: Option<Pos2>) {
        match items.len() {
            0 => self.toast(format!("{title}: nothing found"), None),
            1 => {
                let one = &items[0];
                let (path, line, column, length) = (one.path.clone(), one.line, one.column, one.length);
                self.open_at(&path, line, column, length);
            }
            _ => {
                let anchor = anchor.or_else(|| self.caret_anchor()).or_else(|| self.ctx.pointer_latest_pos()).unwrap_or(pos2(200.0, 200.0));
                let opened_pass = self.ctx.cumulative_pass_nr();
                self.usages_popup = Some(UsagesPopup { title, items, anchor, selected: 0, reveal: true, opened_pass, rect: None });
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
                    widgets::text(ui, format!("{} results", popup.items.len()), widgets::small(), c.outline);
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
                    self.bottom = Bottom::Usages;
                    self.bottom_open = true;
                }
            }
            None => {}
        }
    }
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
