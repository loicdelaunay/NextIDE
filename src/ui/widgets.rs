//! Material Design 3 components, painted by hand on top of egui's layout and input.
//!
//! Shapes follow the M3 shape scale (4 / 8 / 12 / 16 / 28 / full), interaction feedback uses
//! state layers (8 % hover, 12 % pressed) and sizes use a compact desktop density.

use super::theme::{Theme, icon_family, medium};
use crate::core::i18n::tr;
use egui::{Align2, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, vec2};

pub const RADIUS_XS: u8 = 4;
pub const RADIUS_S: u8 = 8;
pub const RADIUS_M: u8 = 12;
pub const RADIUS_L: u8 = 16;
pub const RADIUS_XL: u8 = 28;

pub fn body() -> FontId {
    FontId::new(13.0, FontFamily::Proportional)
}
pub fn small() -> FontId {
    FontId::new(11.5, FontFamily::Proportional)
}
pub fn label() -> FontId {
    FontId::new(13.0, medium())
}
pub fn label_small() -> FontId {
    FontId::new(11.0, medium())
}
pub fn title() -> FontId {
    FontId::new(15.0, medium())
}
pub fn title_large() -> FontId {
    FontId::new(20.0, FontFamily::Proportional)
}
pub fn headline() -> FontId {
    FontId::new(26.0, FontFamily::Proportional)
}
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}
pub fn icon_font(size: f32) -> FontId {
    FontId::new((size * icon_scale()).round(), icon_family())
}

/// Colour of the state layer for a response, over content of colour `content`.
fn state_layer(response: &Response, content: Color32) -> Color32 {
    if response.is_pointer_button_down_on() {
        Theme::alpha(content, 0.14)
    } else if response.hovered() || response.has_focus() {
        Theme::alpha(content, 0.08)
    } else {
        Color32::TRANSPARENT
    }
}

pub fn text_width(ui: &Ui, text: &str, font: &FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE).size().x
}

/// Paints an icon glyph centred in `rect`.
pub fn paint_icon(ui: &Ui, rect: Rect, glyph: &str, size: f32, color: Color32) {
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, icon_font(size), color);
}

/// A standalone, non-interactive icon.
pub fn icon(ui: &mut Ui, glyph: &str, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size + 2.0), Sense::hover());
    paint_icon(ui, rect, glyph, size, color);
    response
}

/// Standard icon button: 32 dp target with a circular state layer.
pub fn icon_button(ui: &mut Ui, th: &Theme, glyph: &str, tooltip: &str) -> Response {
    icon_button_colored(ui, th, glyph, tooltip, th.c.on_surface_variant, dense(32.0))
}

pub fn icon_button_colored(ui: &mut Ui, _th: &Theme, glyph: &str, tooltip: &str, color: Color32, size: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let enabled = ui.is_enabled();
    let color = if enabled { color } else { Theme::alpha(color, 0.38) };
    if enabled {
        ui.painter().rect_filled(rect, CornerRadius::same((size / 2.0) as u8), state_layer(&response, color));
    }
    paint_icon(ui, rect, glyph, (size * 0.6).max(16.0), color);
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if tooltip.is_empty() { response } else { response.on_hover_text(tr(tooltip)) }
}

/// Icon button with a filled tonal container (toolbar primary actions).
pub fn icon_button_tonal(ui: &mut Ui, th: &Theme, glyph: &str, tooltip: &str, container: Color32, content: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(if super_compact() { 26.0 } else { 32.0 }), Sense::click());
    let enabled = ui.is_enabled();
    let (bg, fg) = if enabled { (container, content) } else { (Theme::alpha(th.c.on_surface, 0.12), Theme::alpha(th.c.on_surface, 0.38)) };
    ui.painter().rect_filled(rect, CornerRadius::same(16), bg);
    if enabled {
        ui.painter().rect_filled(rect, CornerRadius::same(16), state_layer(&response, fg));
    }
    paint_icon(ui, rect, glyph, 20.0, fg);
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr(tooltip))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    Filled,
    Tonal,
    Outlined,
    Text,
    Danger,
}

/// M3 common button (pill shaped) with an optional leading icon.
pub fn button(ui: &mut Ui, th: &Theme, kind: Btn, glyph: Option<&str>, text: &str) -> Response {
    let text = tr(text);
    let font = label();
    let text_w = text_width(ui, text, &font);
    let icon_w = if glyph.is_some() { 18.0 + 8.0 } else { 0.0 };
    let pad = if kind == Btn::Text { 12.0 } else { 20.0 };
    let pad_left = if glyph.is_some() { pad - 4.0 } else { pad };
    let size = vec2(pad_left + icon_w + text_w + pad, 34.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    let c = &th.c;
    let (bg, fg, border) = match kind {
        Btn::Filled => (c.primary, c.on_primary, None),
        Btn::Tonal => (c.secondary_container, c.on_secondary_container, None),
        Btn::Outlined => (Color32::TRANSPARENT, c.primary, Some(c.outline)),
        Btn::Text => (Color32::TRANSPARENT, c.primary, None),
        Btn::Danger => (Color32::TRANSPARENT, c.error, None),
    };
    let (bg, fg) = if enabled {
        (bg, fg)
    } else {
        (if bg == Color32::TRANSPARENT { bg } else { Theme::alpha(c.on_surface, 0.12) }, Theme::alpha(c.on_surface, 0.38))
    };
    let radius = CornerRadius::same(17);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, bg);
    if let Some(border) = border {
        painter.rect_stroke(rect, radius, Stroke::new(1.0, if enabled { border } else { Theme::alpha(c.on_surface, 0.12) }), StrokeKind::Inside);
    }
    if enabled {
        painter.rect_filled(rect, radius, state_layer(&response, fg));
    }
    let mut x = rect.left() + pad_left;
    if let Some(glyph) = glyph {
        painter.text(Pos2::new(x + 9.0, rect.center().y), Align2::CENTER_CENTER, glyph, icon_font(18.0), fg);
        x += icon_w;
    }
    painter.text(Pos2::new(x, rect.center().y), Align2::LEFT_CENTER, text, font, fg);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Ctrl + mouse wheel this frame: +1 a notch up, -1 down, 0 without (one step a frame, so
/// that a notch spread over several frames counts once).
pub fn ctrl_wheel_step(ui: &Ui) -> i32 {
    ui.input(|i| {
        let delta: f32 = i.events.iter().filter_map(|e| match e {
            egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.command || modifiers.ctrl => Some(delta.y),
            _ => None,
        }).sum();
        if delta > 0.0 { 1 } else if delta < 0.0 { -1 } else { 0 }
    })
}

/// How dense the interface is (Settings > Appearance): 0 compact, 1 normal, 2 large,
/// 3 super compact (the values are saved: super compact came last).
pub static DENSITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
pub const SUPER_COMPACT: u8 = 3;

/// Super compact: smaller icons and narrow stripes of icons without labels, too.
pub fn super_compact() -> bool {
    DENSITY.load(std::sync::atomic::Ordering::Relaxed) == SUPER_COMPACT
}

/// A height of the normal density at the chosen density (rows, tabs, chips, menus, headers).
pub fn dense(height: f32) -> f32 {
    match DENSITY.load(std::sync::atomic::Ordering::Relaxed) {
        0 => (height * 0.84).round(),
        2 => (height * 1.18).round(),
        SUPER_COMPACT => (height * 0.72).round(),
        _ => height,
    }
}

/// Space added below each line of code, by density.
pub fn code_line_gap() -> f32 {
    match DENSITY.load(std::sync::atomic::Ordering::Relaxed) {
        0 => 1.0,
        2 => 7.0,
        SUPER_COMPACT => 0.0,
        _ => 3.0,
    }
}

/// The size of every icon, relative to the normal one.
pub fn icon_scale() -> f32 {
    if super_compact() { 0.84 } else { 1.0 }
}

/// Width of the stripe of tool window buttons on the left (icons alone when super compact).
pub fn rail_width() -> f32 {
    if super_compact() { 38.0 } else { 72.0 }
}

/// Width of the stripe of tool window buttons on the right.
pub fn stripe_width() -> f32 {
    if super_compact() { 34.0 } else { 48.0 }
}

/// Heights of the top bar and of the status bar.
pub fn top_bar_height() -> f32 {
    if super_compact() { 40.0 } else { 52.0 }
}
pub fn status_bar_height() -> f32 {
    if super_compact() { 22.0 } else { 26.0 }
}

/// Assist / filter chip.
pub fn chip(ui: &mut Ui, th: &Theme, glyph: Option<&str>, text: &str, selected: bool) -> Response {
    let text = tr(text);
    let font = FontId::new(12.0, medium());
    let icon_w = if glyph.is_some() { 20.0 } else { 0.0 };
    let size = vec2(10.0 + icon_w + text_width(ui, text, &font) + 12.0, dense(28.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let c = &th.c;
    let radius = CornerRadius::same(RADIUS_S);
    let (bg, fg) = if selected { (c.secondary_container, c.on_secondary_container) } else { (Color32::TRANSPARENT, c.on_surface_variant) };
    let painter = ui.painter();
    painter.rect_filled(rect, radius, bg);
    if !selected {
        painter.rect_stroke(rect, radius, Stroke::new(1.0, c.outline_variant), StrokeKind::Inside);
    }
    painter.rect_filled(rect, radius, state_layer(&response, fg));
    let mut x = rect.left() + 10.0;
    if let Some(glyph) = glyph {
        painter.text(Pos2::new(x + 7.0, rect.center().y), Align2::CENTER_CENTER, glyph, icon_font(16.0), fg);
        x += icon_w;
    }
    painter.text(Pos2::new(x, rect.center().y), Align2::LEFT_CENTER, text, font, fg);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Navigation rail destination: icon inside a pill indicator, label underneath.
pub fn rail_item(ui: &mut Ui, th: &Theme, glyph: &str, text: &str, selected: bool) -> Response {
    let text = tr(text);
    let c = &th.c;
    if super_compact() {
        // The icon alone in a small rounded square; its name is the tooltip.
        let (rect, response) = ui.allocate_exact_size(vec2(30.0, 26.0), Sense::click());
        let fg = if selected { c.on_secondary_container } else { c.on_surface_variant };
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, CornerRadius::same(RADIUS_S), c.secondary_container);
        }
        painter.rect_filled(rect, CornerRadius::same(RADIUS_S), state_layer(&response, c.on_surface));
        painter.text(rect.center(), Align2::CENTER_CENTER, glyph, icon_font(21.0), fg);
        return response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(text);
    }
    let (rect, response) = ui.allocate_exact_size(vec2(64.0, dense(54.0)), Sense::click());
    let pill = Rect::from_center_size(Pos2::new(rect.center().x, rect.top() + dense(18.0)), vec2(52.0, 30.0));
    let t = ui.ctx().animate_bool_with_time(response.id.with("sel"), selected, 0.15);
    let painter = ui.painter();
    if t > 0.0 {
        let width = 24.0 + 28.0 * t;
        painter.rect_filled(Rect::from_center_size(pill.center(), vec2(width, 30.0)), CornerRadius::same(15), Theme::alpha(c.secondary_container, t));
    }
    let fg = if selected { c.on_secondary_container } else { c.on_surface_variant };
    painter.rect_filled(pill, CornerRadius::same(15), state_layer(&response, c.on_surface));
    painter.text(pill.center(), Align2::CENTER_CENTER, glyph, icon_font(21.0), fg);
    painter.text(Pos2::new(rect.center().x, rect.top() + dense(43.0)), Align2::CENTER_CENTER, text, label_small(), if selected { c.on_surface } else { c.on_surface_variant });
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Primary tab: label (and optional count badge) with an active indicator line.
pub fn tab(ui: &mut Ui, th: &Theme, glyph: Option<&str>, text: &str, badge: Option<(usize, Color32)>, selected: bool) -> Response {
    let text = tr(text);
    let font = FontId::new(12.5, medium());
    let icon_w = if glyph.is_some() { 22.0 } else { 0.0 };
    let badge_text = badge.filter(|b| b.0 > 0).map(|b| (b.0.to_string(), b.1));
    let badge_w = badge_text.as_ref().map(|b| text_width(ui, &b.0, &label_small()) + 12.0 + 6.0).unwrap_or(0.0);
    let text_w = text_width(ui, text, &font);
    let (rect, response) = ui.allocate_exact_size(vec2(14.0 + icon_w + text_w + badge_w + 14.0, dense(34.0)), Sense::click());
    let c = &th.c;
    let fg = if selected { c.primary } else { c.on_surface_variant };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, state_layer(&response, c.on_surface));
    let mut x = rect.left() + 14.0;
    if let Some(glyph) = glyph {
        painter.text(Pos2::new(x + 8.0, rect.center().y), Align2::CENTER_CENTER, glyph, icon_font(17.0), fg);
        x += icon_w;
    }
    painter.text(Pos2::new(x, rect.center().y), Align2::LEFT_CENTER, text, font, fg);
    x += text_w + 6.0;
    if let Some((count, color)) = badge_text {
        let w = badge_w - 6.0;
        let pill = Rect::from_min_size(Pos2::new(x, rect.center().y - 8.0), vec2(w, 16.0));
        painter.rect_filled(pill, CornerRadius::same(8), Theme::alpha(color, 0.22));
        painter.text(pill.center(), Align2::CENTER_CENTER, count, label_small(), color);
    }
    if selected {
        let line = Rect::from_min_max(Pos2::new(rect.left() + 10.0, rect.bottom() - 3.0), Pos2::new(rect.right() - 10.0, rect.bottom()));
        painter.rect_filled(line, CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, c.primary);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// M3 switch.
pub fn switch(ui: &mut Ui, th: &Theme, on: &mut bool) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(44.0, 26.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(response.id, *on, 0.12);
    let c = &th.c;
    let track = Rect::from_center_size(rect.center(), vec2(44.0, 24.0));
    let painter = ui.painter();
    let lerp = |a: Color32, b: Color32| a.lerp_to_gamma(b, t);
    painter.rect_filled(track, CornerRadius::same(12), lerp(c.surface_container_highest, c.primary));
    if t < 1.0 {
        painter.rect_stroke(track, CornerRadius::same(12), Stroke::new(2.0, Theme::alpha(c.outline, 1.0 - t)), StrokeKind::Inside);
    }
    let radius = 6.0 + 4.0 * t + if response.is_pointer_button_down_on() { 2.0 } else { 0.0 };
    let x = egui::lerp(track.left() + 12.0..=track.right() - 12.0, t);
    if response.hovered() {
        painter.circle_filled(Pos2::new(x, track.center().y), 17.0, Theme::alpha(lerp(c.on_surface, c.primary), 0.08));
    }
    painter.circle_filled(Pos2::new(x, track.center().y), radius, lerp(c.outline, c.on_primary));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Segmented button. Returns the index that was clicked, if any.
pub fn segmented(ui: &mut Ui, th: &Theme, options: &[(&str, &str)], selected: usize) -> Option<usize> {
    let font = label();
    let widths: Vec<f32> = options.iter().map(|(glyph, text)| 16.0 + if glyph.is_empty() { 0.0 } else { 24.0 } + text_width(ui, tr(text), &font) + 16.0).collect();
    let total: f32 = widths.iter().sum();
    // Its own ids: two lists with the same first label on a page must not share them.
    let base = ui.next_auto_id();
    let (rect, _) = ui.allocate_exact_size(vec2(total, 34.0), Sense::hover());
    let c = &th.c;
    let mut clicked = None;
    let mut x = rect.left();
    for (index, ((glyph, text), width)) in options.iter().zip(&widths).enumerate() {
        let segment = Rect::from_min_size(Pos2::new(x, rect.top()), vec2(*width, 34.0));
        let response = ui.interact(segment, base.with(("segment", *text, index)), Sense::click());
        let radius = CornerRadius {
            nw: if index == 0 { 17 } else { 0 },
            sw: if index == 0 { 17 } else { 0 },
            ne: if index == options.len() - 1 { 17 } else { 0 },
            se: if index == options.len() - 1 { 17 } else { 0 },
        };
        let active = index == selected;
        let fg = if active { c.on_secondary_container } else { c.on_surface };
        let painter = ui.painter();
        painter.rect_filled(segment, radius, if active { c.secondary_container } else { Color32::TRANSPARENT });
        painter.rect_filled(segment, radius, state_layer(&response, fg));
        painter.rect_stroke(segment, radius, Stroke::new(1.0, c.outline), StrokeKind::Inside);
        let mut tx = segment.left() + 16.0;
        if !glyph.is_empty() {
            painter.text(Pos2::new(tx + 8.0, segment.center().y), Align2::CENTER_CENTER, *glyph, icon_font(17.0), fg);
            tx += 24.0;
        }
        painter.text(Pos2::new(tx, segment.center().y), Align2::LEFT_CENTER, tr(text), font.clone(), fg);
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            clicked = Some(index);
        }
        x += width;
    }
    clicked
}

/// Outlined text field with an optional leading icon. `width` of 0 fills the available width.
pub fn text_field(ui: &mut Ui, th: &Theme, text: &mut String, hint: &str, glyph: Option<&str>, width: f32, pill: bool) -> Response {
    let width = if width <= 0.0 { ui.available_width() } else { width };
    let (rect, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
    let c = &th.c;
    let radius = CornerRadius::same(if pill { 17 } else { RADIUS_S });
    let id = ui.scope_id().with(("field", hint, rect.min.x as i32, rect.min.y as i32));
    let focused = ui.memory(|m| m.has_focus(id));
    let painter = ui.painter();
    painter.rect_filled(rect, radius, if pill { c.surface_container_high } else { Color32::TRANSPARENT });
    if focused {
        painter.rect_stroke(rect, radius, Stroke::new(2.0, c.primary), StrokeKind::Inside);
    } else if !pill {
        painter.rect_stroke(rect, radius, Stroke::new(1.0, c.outline), StrokeKind::Inside);
    }
    let mut inner = rect.shrink2(vec2(if pill { 14.0 } else { 12.0 }, 0.0));
    if let Some(glyph) = glyph {
        painter.text(Pos2::new(inner.left() + 8.0, rect.center().y), Align2::CENTER_CENTER, glyph, icon_font(18.0), c.on_surface_variant);
        inner.min.x += 26.0;
    }
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .hint_text(egui::RichText::new(tr(hint)).color(Theme::alpha(c.on_surface_variant, 0.7)))
        .frame(egui::Frame::NONE)
        .text_color(c.on_surface)
        .font(body())
        .desired_width(inner.width())
        .align(egui::Align2::LEFT_CENTER);
    ui.put(inner, edit)
}

/// A rounded surface (M3 "card" container) covering `rect`; `add` lays out inside it.
pub fn card_area<R>(ui: &mut Ui, rect: Rect, fill: Color32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.painter().rect_filled(rect, CornerRadius::same(RADIUS_L), fill);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    add(&mut child)
}

/// A draggable gap between two panels. Returns the drag movement along the resize axis
/// and whether the drag just ended (time to save the new size).
pub fn sash(ui: &mut Ui, th: &Theme, id: &str, rect: Rect, resize_width: bool) -> (f32, bool) {
    let grab = if resize_width { rect.expand2(vec2(2.0, 0.0)) } else { rect.expand2(vec2(0.0, 2.0)) };
    let response = ui.interact(grab, ui.scope_id().with(("sash", id)), Sense::drag());
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(if resize_width { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
        let pill = if resize_width { Rect::from_center_size(rect.center(), vec2(3.0, 56.0_f32.min(rect.height()))) } else { Rect::from_center_size(rect.center(), vec2(56.0_f32.min(rect.width()), 3.0)) };
        ui.painter().rect_filled(pill, CornerRadius::same(2), if response.dragged() { th.c.primary } else { th.c.outline });
    }
    let delta = response.drag_delta();
    (if resize_width { delta.x } else { delta.y }, response.drag_stopped())
}

/// A menu entry that can be checked: a check mark when on, the same room when off. Returns
/// whether it was clicked (the menu stays open).
pub fn menu_check(ui: &mut Ui, th: &Theme, on: bool, text: &str) -> bool {
    let mark = egui::RichText::new(super::icons::CHECK).font(icon_font(17.0)).color(if on { th.c.primary } else { Color32::TRANSPARENT });
    let button = egui::Button::new((mark, egui::RichText::new(tr(text)).font(body()))).min_size(vec2(0.0, dense(28.0)));
    ui.add(button).clicked()
}

/// A menu entry with a leading icon and an optional shortcut. Closes the menu when clicked.
/// A menu entry whose response is kept (to show something while it is hovered).
pub fn menu_item_response(ui: &mut Ui, th: &Theme, glyph: &str, text: &str, enabled: bool) -> Response {
    let icon_color = if enabled { th.c.on_surface_variant } else { Theme::alpha(th.c.on_surface_variant, 0.38) };
    let icon = egui::RichText::new(glyph).font(icon_font(17.0)).color(icon_color);
    let button = egui::Button::new((icon, egui::RichText::new(tr(text)).font(body()))).min_size(vec2(0.0, dense(28.0)));
    let response = ui.add_enabled(enabled, button);
    if response.clicked() {
        ui.close();
    }
    response
}

pub fn menu_item(ui: &mut Ui, th: &Theme, glyph: &str, text: &str, shortcut: &str, enabled: bool) -> bool {
    let icon_color = if enabled { th.c.on_surface_variant } else { Theme::alpha(th.c.on_surface_variant, 0.38) };
    let icon = egui::RichText::new(glyph).font(icon_font(17.0)).color(icon_color);
    let mut button = egui::Button::new((icon, egui::RichText::new(tr(text)).font(body()))).min_size(vec2(0.0, dense(28.0)));
    if !shortcut.is_empty() {
        button = button.shortcut_text(egui::RichText::new(shortcut).font(small()));
    }
    let clicked = ui.add_enabled(enabled, button).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// Outlined field whose content is masked (API keys).
pub fn secret_field(ui: &mut Ui, th: &Theme, text: &mut String, hint: &str) -> Response {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
    let c = &th.c;
    let id = ui.scope_id().with(("secret", hint, rect.min.x as i32, rect.min.y as i32));
    let focused = ui.memory(|m| m.has_focus(id));
    ui.painter().rect_stroke(rect, CornerRadius::same(RADIUS_S), Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { c.primary } else { c.outline }), StrokeKind::Inside);
    let mut inner = rect.shrink2(vec2(12.0, 0.0));
    ui.painter().text(Pos2::new(inner.left() + 8.0, rect.center().y), Align2::CENTER_CENTER, super::icons::KEY, icon_font(18.0), c.on_surface_variant);
    inner.min.x += 26.0;
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .password(true)
        .hint_text(egui::RichText::new(tr(hint)).color(Theme::alpha(c.on_surface_variant, 0.7)))
        .frame(egui::Frame::NONE)
        .text_color(c.on_surface)
        .font(body())
        .desired_width(inner.width())
        .align(egui::Align2::LEFT_CENTER);
    ui.put(inner, edit)
}

/// A row in a list: full-width, rounded state layer, selected state uses the secondary container.
pub fn row(ui: &mut Ui, th: &Theme, id: impl std::hash::Hash + std::fmt::Debug, height: f32, selected: bool) -> (Rect, Response) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), dense(height)), Sense::hover());
    let response = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    let visible = rect.shrink2(vec2(4.0, 0.5));
    let c = &th.c;
    let painter = ui.painter();
    if selected {
        painter.rect_filled(visible, CornerRadius::same(RADIUS_S), c.secondary_container);
    }
    painter.rect_filled(visible, CornerRadius::same(RADIUS_S), state_layer(&response, c.on_surface));
    (rect, response)
}

/// Text that is cut with an ellipsis when it does not fit `max_width`. Line breaks (multi-line
/// compiler messages) are joined so the text stays on one line.
pub fn paint_text_clipped(ui: &Ui, pos: Pos2, max_width: f32, text: &str, font: FontId, color: Color32) -> f32 {
    let text = if text.contains('\n') { text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" — ") } else { text.to_string() };
    let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
    job.wrap = egui::text::TextWrapping { max_width: max_width.max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = ui.painter().layout_job(job);
    let width = galley.size().x;
    ui.painter().galley(Pos2::new(pos.x, pos.y - galley.size().y / 2.0), galley, color);
    width
}

pub fn text(ui: &mut Ui, text: impl Into<String>, font: FontId, color: Color32) -> Response {
    let text: String = text.into();
    ui.label(egui::RichText::new(tr(&text)).font(font).color(color))
}

pub fn divider(ui: &mut Ui, th: &Theme) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, th.c.outline_variant);
}

/// Linear progress indicator; `None` animates as indeterminate.
pub fn progress(ui: &mut Ui, th: &Theme, fraction: Option<f32>, width: f32) {
    let width = if width <= 0.0 { ui.available_width() } else { width };
    let (rect, _) = ui.allocate_exact_size(vec2(width, 4.0), Sense::hover());
    paint_progress(ui, th, rect, fraction);
}

pub fn paint_progress(ui: &Ui, th: &Theme, rect: Rect, fraction: Option<f32>) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(2), th.c.secondary_container);
    match fraction {
        Some(fraction) => {
            let filled = Rect::from_min_size(rect.min, vec2(rect.width() * fraction.clamp(0.0, 1.0), rect.height()));
            painter.rect_filled(filled, CornerRadius::same(2), th.c.primary);
        }
        None => {
            let t = (ui.input(|i| i.time) * 0.8).fract() as f32;
            let start = rect.left() + rect.width() * (t * 1.4 - 0.4).max(0.0);
            let end = rect.left() + rect.width() * (t * 1.4).min(1.0);
            painter.rect_filled(Rect::from_min_max(Pos2::new(start, rect.top()), Pos2::new(end, rect.bottom())), CornerRadius::same(2), th.c.primary);
            ui.ctx().request_repaint();
        }
    }
}

/// Small rounded label ("LTS", ".NET 10", "Blazor").
pub fn badge(ui: &mut Ui, text: &str, bg: Color32, fg: Color32) -> Response {
    let font = label_small();
    let (rect, response) = ui.allocate_exact_size(vec2(text_width(ui, text, &font) + 12.0, 18.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, font, fg);
    response
}

pub fn paint_badge(ui: &Ui, right_center: Pos2, text: &str, bg: Color32, fg: Color32) -> f32 {
    let font = label_small();
    let width = text_width(ui, text, &font) + 12.0;
    let rect = Rect::from_min_size(Pos2::new(right_center.x - width, right_center.y - 9.0), vec2(width, 18.0));
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, font, fg);
    width
}

/// Filled card container.
pub fn card<R>(ui: &mut Ui, fill: Color32, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::NONE.fill(fill).corner_radius(CornerRadius::same(RADIUS_M)).inner_margin(egui::Margin::same(16)).show(ui, add).inner
}

/// Section header inside side panels.
pub fn section(ui: &mut Ui, th: &Theme, text: &str) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        self::text(ui, tr(text).to_uppercase(), label_small(), th.c.on_surface_variant);
    });
}

/// Popup surface for menus, completion lists and tooltips.
pub fn popup_frame(th: &Theme) -> egui::Frame {
    egui::Frame::NONE
        .fill(th.c.surface_container_high)
        .stroke(Stroke::new(1.0, th.c.outline_variant))
        .corner_radius(CornerRadius::same(RADIUS_M))
        .inner_margin(egui::Margin::same(6))
        .shadow(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(90) })
}

/// Dialog surface (extra-large shape, elevated).
pub fn dialog_frame(th: &Theme) -> egui::Frame {
    egui::Frame::NONE
        .fill(th.c.surface_container_high)
        .corner_radius(CornerRadius::same(RADIUS_XL))
        .inner_margin(egui::Margin::same(24))
        .shadow(egui::Shadow { offset: [0, 8], blur: 32, spread: 0, color: Color32::from_black_alpha(110) })
}
