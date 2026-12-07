//! Preview of images, sounds and videos in an editor tab: an image fits the tab (or shows at
//! its real size) and zooms with the wheel around the pointer, pans with a drag, over a
//! checkerboard for transparency; a sound or video plays in place on Windows (system media
//! player), and every kind opens with the default application or the "Open with" chooser.

use super::app::App;
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::media::{self, MediaKind, Player};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Ui, Vec2, pos2, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Decoded images, view state and players, per file.
#[derive(Default)]
pub struct MediaCache {
    images: HashMap<PathBuf, Result<(egui::TextureHandle, [usize; 2], String), String>>,
    /// Zoom (None: fit the tab) and pan offset of each image.
    views: HashMap<PathBuf, (Option<f32>, Vec2)>,
    players: HashMap<PathBuf, Result<Player, String>>,
    /// Binary files: their bytes (small files) or their length (read by range), and the byte
    /// selected.
    hex: HashMap<PathBuf, HexView>,
}

struct HexView {
    data: Option<std::sync::Arc<Vec<u8>>>,
    len: u64,
    selected: Option<u64>,
}

/// Files up to this size are read once; larger ones a screen at a time.
const HEX_IN_MEMORY: u64 = 16 * 1024 * 1024;
const HEX_ROW: u64 = 16;

/// Largest side sent to the GPU; bigger images are scaled down for display.
const MAX_TEXTURE: u32 = 8192;

impl MediaCache {
    /// Forgets what belongs to files no longer open (stops their playback).
    pub fn retain(&mut self, open: &[PathBuf]) {
        self.images.retain(|p, _| open.contains(p));
        self.views.retain(|p, _| open.contains(p));
        self.players.retain(|p, _| open.contains(p));
        self.hex.retain(|p, _| open.contains(p));
    }
}

fn load_image(ctx: &egui::Context, path: &Path) -> Result<(egui::TextureHandle, [usize; 2], String), String> {
    let decoded = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    let format = decoded.format().map(|f| format!("{f:?}").to_uppercase()).unwrap_or_default();
    let image = decoded.decode().map_err(|e| crate::core::i18n::trf("This image could not be decoded: {0}", &[&e.to_string()]))?;
    let size = [image.width() as usize, image.height() as usize];
    let image = if image.width() > MAX_TEXTURE || image.height() > MAX_TEXTURE { image.thumbnail(MAX_TEXTURE, MAX_TEXTURE) } else { image };
    let rgba = image.to_rgba8();
    let color = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
    let texture = ctx.load_texture(path.to_string_lossy(), color, egui::TextureOptions::LINEAR);
    Ok((texture, size, format))
}

impl App {
    /// Opens a file with the default application or (Windows) the "Open with" chooser.
    /// The live preview of a web page in the browser: the folder of the solution (or of the
    /// page) served on 127.0.0.1, the page reloading as it is edited.
    pub(super) fn open_preview(&mut self, path: &Path) {
        let root = self.solution.as_ref().map(|s| s.root.clone()).filter(|r| path.starts_with(r)).or_else(|| path.parent().map(Path::to_path_buf)).unwrap_or_default();
        if self.preview.as_ref().is_some_and(|p| !path.starts_with(p.root())) {
            self.preview = None;
        }
        if self.preview.is_none() {
            match crate::core::preview::PreviewServer::start(&root) {
                Ok(server) => {
                    self.preview = Some(server);
                    self.preview_versions.clear();
                }
                Err(error) => {
                    self.error(error);
                    return;
                }
            }
        }
        self.pump_preview(f64::INFINITY);
        if let Some(url) = self.preview.as_ref().and_then(|p| p.url(path)) {
            self.ctx.open_url(egui::OpenUrl::new_tab(url.clone()));
            self.toast(crate::core::i18n::trf("Preview at {0}: it reloads as you type.", &[&url]), Some(crate::core::build::Severity::Info));
        }
    }

    /// Keeps the preview in step with the editor: the text of modified documents (a moment
    /// after typing pauses), the disk's once saved or closed.
    pub(super) fn pump_preview(&mut self, now: f64) {
        let Some(preview) = &self.preview else { return };
        for doc in &self.docs {
            if doc.media.is_some() || !doc.path.starts_with(preview.root()) {
                continue;
            }
            if self.preview_versions.get(&doc.path) == Some(&doc.buffer.version) || now - doc.last_edit_time < 0.25 {
                continue;
            }
            if doc.buffer.is_modified() {
                preview.set_text(&doc.path, doc.buffer.text());
            } else {
                preview.forget(&doc.path);
                preview.changed();
            }
            self.preview_versions.insert(doc.path.clone(), doc.buffer.version);
        }
        let closed: Vec<PathBuf> = self.preview_versions.keys().filter(|p| !self.docs.iter().any(|d| &d.path == *p)).cloned().collect();
        for path in closed {
            preview.forget(&path);
            self.preview_versions.remove(&path);
        }
    }

    pub(super) fn open_with(&mut self, path: &Path, chooser: bool) {
        let result = if chooser { media::open_with_chooser(path).map(|_| ()) } else { media::open_with_default(path) };
        if let Err(error) = result {
            self.error(error);
        }
    }

    pub(super) fn media_view(&mut self, ui: &mut Ui, th: &Theme, index: usize) {
        let Some(doc) = self.docs.get(index) else { return };
        let (path, kind) = (doc.path.clone(), doc.media.unwrap_or(MediaKind::Image));
        let open: Vec<PathBuf> = self.docs.iter().map(|d| d.path.clone()).collect();
        self.media.retain(&open);
        self.markdown.retain(&open);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        match kind {
            MediaKind::Image => self.image_view(ui, th, &path, size),
            MediaKind::Audio | MediaKind::Video => self.player_view(ui, th, &path, kind, size),
            MediaKind::Binary => self.hex_view(ui, th, &path, size),
        }
    }

    /// A binary file as rows of 16 bytes: offset, hexadecimal, characters. A click selects a
    /// byte; its offset and value show in the toolbar.
    fn hex_view(&mut self, ui: &mut Ui, th: &Theme, path: &Path, size: u64) {
        let c = th.c;
        if !self.media.hex.contains_key(path) {
            let data = (size <= HEX_IN_MEMORY).then(|| std::fs::read(path).ok().map(std::sync::Arc::new)).flatten();
            let len = data.as_ref().map(|d| d.len() as u64).unwrap_or(size);
            self.media.hex.insert(path.to_path_buf(), HexView { data, len, selected: None });
        }
        let Some(view) = self.media.hex.get(path) else { return };
        let (len, selected, data) = (view.len, view.selected, view.data.clone());
        // The bytes of a range, from memory or from the file.
        let read = |start: u64, count: u64| -> Vec<u8> {
            let end = (start + count).min(len);
            if start >= end {
                return Vec::new();
            }
            match &data {
                Some(bytes) => bytes[start as usize..end as usize].to_vec(),
                None => {
                    use std::io::{Read, Seek, SeekFrom};
                    let mut buffer = vec![0u8; (end - start) as usize];
                    let ok = std::fs::File::open(path).and_then(|mut f| f.seek(SeekFrom::Start(start)).and_then(|_| f.read_exact(&mut buffer)));
                    if ok.is_ok() { buffer } else { Vec::new() }
                }
            }
        };

        ui.horizontal(|ui| {
            ui.set_height(36.0);
            ui.add_space(10.0);
            widgets::icon(ui, icons::DATA_ARRAY, 16.0, c.primary);
            widgets::text(ui, crate::core::i18n::trf("Binary · {0} · {1} bytes", &[&crate::core::paths::format_size(size), &len.to_string()]), widgets::small(), c.on_surface);
            if let Some(offset) = selected.filter(|o| *o < len) {
                let byte = read(offset, 1).first().copied().unwrap_or(0);
                let shown = if byte.is_ascii_graphic() || byte == b' ' { format!(" '{}'", byte as char) } else { String::new() };
                widgets::text(ui, crate::core::i18n::trf("·  offset {0}", &[&format!("0x{offset:08X} ({offset})  ·  0x{byte:02X} = {byte}{shown}")]), widgets::small(), c.primary);
            }
            self.media_toolbar_end(ui, th, path);
        });
        widgets::divider(ui, th);

        let font = widgets::mono(th.editor_font_size.min(14.0));
        let (row_height, char_width) = ui.ctx().fonts_mut(|f| (f.row_height(&font) + 4.0, f.glyph_width(&font, '0')));
        let rows = len.div_ceil(HEX_ROW) as usize;
        // Columns, in characters: offset, the bytes (a gap after the eighth), the characters.
        let hex_start = 10.0;
        let byte_x = |i: u64| hex_start + (i * 3) as f32 + if i >= 8 { 1.0 } else { 0.0 };
        let ascii_start = byte_x(16) + 2.0;
        let mut clicked: Option<u64> = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::both().id_salt(("hex", path)).auto_shrink([false, false]).show_rows(ui, row_height, rows, |ui, range| {
            let first = range.start as u64 * HEX_ROW;
            let bytes = read(first, (range.end - range.start) as u64 * HEX_ROW);
            for (index, row) in range.clone().enumerate() {
                let (rect, response) = ui.allocate_exact_size(egui::vec2((ascii_start + 18.0) * char_width + 24.0, row_height), Sense::click());
                let left = rect.left() + 12.0;
                let mid = rect.center().y;
                let offset = row as u64 * HEX_ROW;
                let chunk: &[u8] = bytes.get(index * HEX_ROW as usize..).map(|b| &b[..b.len().min(HEX_ROW as usize)]).unwrap_or(&[]);
                let painter = ui.painter();
                painter.text(pos2(left, mid), Align2::LEFT_CENTER, format!("{offset:08X}"), font.clone(), c.outline);
                for (i, byte) in chunk.iter().enumerate() {
                    let i = i as u64;
                    let at = offset + i;
                    let x_hex = left + byte_x(i) * char_width;
                    let x_char = left + (ascii_start + i as f32) * char_width;
                    if selected == Some(at) {
                        for (x, w) in [(x_hex - 1.0, char_width * 2.0 + 2.0), (x_char - 1.0, char_width + 2.0)] {
                            painter.rect_filled(Rect::from_min_size(pos2(x, rect.top() + 1.0), egui::vec2(w, row_height - 2.0)), CornerRadius::same(3), Theme::alpha(c.primary, 0.3));
                        }
                    }
                    let color = if *byte == 0 { Theme::alpha(c.on_surface_variant, 0.45) } else { c.on_surface };
                    painter.text(pos2(x_hex, mid), Align2::LEFT_CENTER, format!("{byte:02X}"), font.clone(), color);
                    let shown = if byte.is_ascii_graphic() || *byte == b' ' { *byte as char } else { '.' };
                    painter.text(pos2(x_char, mid), Align2::LEFT_CENTER, shown.to_string(), font.clone(), if shown == '.' && *byte != b'.' { c.outline } else { c.on_surface_variant });
                }
                if let Some(pos) = response.interact_pointer_pos().filter(|_| response.clicked()) {
                    let column = (pos.x - left) / char_width;
                    let index = if column >= ascii_start {
                        Some((column - ascii_start) as u64)
                    } else if column >= hex_start {
                        (0..16u64).find(|i| column >= byte_x(*i) && column < byte_x(*i) + 3.0)
                    } else {
                        None
                    };
                    clicked = index.filter(|i| *i < chunk.len() as u64).map(|i| offset + i);
                }
            }
        });
        if let Some(offset) = clicked {
            if let Some(view) = self.media.hex.get_mut(path) {
                view.selected = Some(offset);
            }
        }
    }

    fn media_toolbar_end(&mut self, ui: &mut Ui, th: &Theme, path: &Path) {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(6.0);
            if widgets::icon_button(ui, th, icons::FOLDER_OPEN, if cfg!(windows) { "Reveal in File Explorer" } else if cfg!(target_os = "macos") { "Reveal in Finder" } else { "Reveal in the file manager" }).clicked() {
                if let Err(error) = media::reveal(path) {
                    self.error(error);
                }
            }
            if cfg!(windows) && widgets::icon_button(ui, th, icons::APPS, "Open with…").clicked() {
                self.open_with(path, true);
            }
            if widgets::icon_button(ui, th, icons::LAUNCH, "Open with the default application").clicked() {
                self.open_with(path, false);
            }
        });
    }

    fn image_view(&mut self, ui: &mut Ui, th: &Theme, path: &Path, size: u64) {
        let c = th.c;
        if !self.media.images.contains_key(path) {
            let loaded = load_image(ui.ctx(), path);
            self.media.images.insert(path.to_path_buf(), loaded);
        }
        let (zoom, offset) = self.media.views.get(path).copied().unwrap_or((None, Vec2::ZERO));
        let image = match self.media.images.get(path) {
            Some(Ok((texture, dims, format))) => Some((texture.id(), *dims, format.clone())),
            Some(Err(error)) => {
                let error = error.clone();
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    widgets::icon(ui, icons::IMAGE, 40.0, c.outline);
                    ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
                    ui.add_space(8.0);
                    if widgets::button(ui, th, Btn::Tonal, Some(icons::LAUNCH), "Open with the default application").clicked() {
                        self.open_with(path, false);
                    }
                });
                None
            }
            None => None,
        };
        let Some((texture, dims, format)) = image else { return };

        // Toolbar: size, zoom, open with.
        let area = ui.available_rect_before_wrap();
        let canvas = Rect::from_min_max(pos2(area.left(), area.top() + 36.0), area.max);
        let fit = ((canvas.width() - 32.0) / dims[0] as f32).min((canvas.height() - 32.0) / dims[1] as f32).min(1.0).max(0.01);
        let scale = zoom.unwrap_or(fit);
        let mut new_zoom = zoom;
        let mut new_offset = offset;
        ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_min_max(area.min, pos2(area.right(), area.top() + 36.0))), |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(10.0);
                widgets::text(ui, format!("{} × {} px", dims[0], dims[1]), widgets::small(), c.on_surface);
                widgets::text(ui, format!("· {format} · {}", crate::core::paths::format_size(size)), widgets::small(), c.on_surface_variant);
                ui.add_space(12.0);
                if widgets::icon_button(ui, th, icons::ZOOM_OUT, "Zoom out").clicked() {
                    new_zoom = Some((scale / 1.25).max(0.02));
                }
                widgets::text(ui, format!("{:.0}%", scale * 100.0), widgets::small(), c.on_surface_variant);
                if widgets::icon_button(ui, th, icons::ZOOM_IN, "Zoom in").clicked() {
                    new_zoom = Some((scale * 1.25).min(64.0));
                }
                if widgets::button(ui, th, if zoom.is_none() { Btn::Tonal } else { Btn::Text }, Some(icons::FIT_SCREEN), "Fit").clicked() {
                    new_zoom = None;
                    new_offset = Vec2::ZERO;
                }
                if widgets::button(ui, th, if zoom == Some(1.0) { Btn::Tonal } else { Btn::Text }, None, "100%").clicked() {
                    new_zoom = Some(1.0);
                    new_offset = Vec2::ZERO;
                }
                self.media_toolbar_end(ui, th, path);
            });
        });

        // Canvas: checkerboard, the image, wheel zoom around the pointer, drag to pan.
        let response = ui.interact(canvas, ui.scope_id().with(("image-canvas", path)), Sense::click_and_drag());
        let painter = ui.painter().with_clip_rect(canvas);
        painter.rect_filled(canvas, CornerRadius::ZERO, c.surface_container_lowest);
        let shown = vec2(dims[0] as f32, dims[1] as f32) * scale;
        let center = canvas.center() + new_offset;
        let rect = Rect::from_center_size(center, shown);
        let tile = 10.0;
        let (light, dark) = if th.dark { (Color32::from_gray(58), Color32::from_gray(44)) } else { (Color32::from_gray(250), Color32::from_gray(228)) };
        let visible = rect.intersect(canvas);
        if visible.is_positive() && visible.area() < 4_000_000.0 {
            painter.rect_filled(visible, CornerRadius::ZERO, light);
            let mut y = (visible.top() - rect.top()).div_euclid(tile) * tile + rect.top();
            while y < visible.bottom() {
                let mut x = (visible.left() - rect.left()).div_euclid(tile) * tile + rect.left();
                while x < visible.right() {
                    if (((x - rect.left()) / tile).round() as i64 + ((y - rect.top()) / tile).round() as i64) % 2 == 0 {
                        painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(tile, tile)).intersect(visible), CornerRadius::ZERO, dark);
                    }
                    x += tile;
                }
                y += tile;
            }
        }
        painter.image(texture, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        painter.rect_stroke(rect, CornerRadius::ZERO, egui::Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.6)), egui::StrokeKind::Outside);
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                let factor = (scroll / 300.0).exp();
                let target = (scale * factor).clamp(0.02, 64.0);
                if let Some(pointer) = response.hover_pos() {
                    // Keep the point under the pointer in place.
                    let from_center = pointer - center;
                    new_offset += from_center - from_center * (target / scale);
                }
                new_zoom = Some(target);
            }
        }
        if response.dragged() {
            new_offset += response.drag_delta();
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if response.double_clicked() {
            new_zoom = if zoom.is_none() { Some(1.0) } else { None };
            new_offset = Vec2::ZERO;
        }
        if new_zoom.is_none() && zoom.is_none() && !response.dragged() {
            new_offset = Vec2::ZERO;
        }
        self.media.views.insert(path.to_path_buf(), (new_zoom, new_offset));
        ui.allocate_rect(area, Sense::hover());
    }

    fn player_view(&mut self, ui: &mut Ui, th: &Theme, path: &Path, kind: MediaKind, size: u64) {
        let c = th.c;
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let extension = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
        ui.add_space((ui.available_height() * 0.18).min(90.0));
        let mut action: Option<&str> = None;
        ui.vertical_centered(|ui| {
            let glyph = if kind == MediaKind::Audio { icons::MUSIC_NOTE } else { icons::MOVIE };
            let (circle, _) = ui.allocate_exact_size(vec2(96.0, 96.0), Sense::hover());
            ui.painter().circle_filled(circle.center(), 48.0, c.primary_container);
            ui.painter().text(circle.center(), Align2::CENTER_CENTER, glyph, widgets::icon_font(48.0), c.on_primary_container);
            ui.add_space(10.0);
            widgets::text(ui, &name, widgets::title(), c.on_surface);
            let mut details = format!("{} · {extension} · {}", crate::core::i18n::tr(kind.label()), crate::core::paths::format_size(size));
            if let Some(Ok(player)) = self.media.players.get(path) {
                if player.length_ms > 0 {
                    details.push_str(&format!(" · {}", media::format_ms(player.length_ms)));
                }
            }
            widgets::text(ui, details, widgets::small(), c.on_surface_variant);
            ui.add_space(16.0);

            if cfg!(windows) {
                let state = self.media.players.get(path).map(|p| p.as_ref().map(|p| (p.mode(), p.position_ms(), p.length_ms)).map_err(|e| e.clone()));
                match state {
                    Some(Err(error)) => {
                        ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::trf("This file cannot be played here: {0}", &[&error.to_string()])).font(widgets::small()).color(c.error)).wrap());
                    }
                    Some(Ok((mode, position, length))) => {
                        let playing = mode.starts_with("playing");
                        ui.horizontal(|ui| {
                            let width = 420.0_f32.min(ui.available_width() - 40.0);
                            ui.add_space((ui.available_width() - width) / 2.0);
                            let glyph = if playing { icons::PAUSE } else { icons::PLAY_ARROW };
                            if widgets::icon_button_tonal(ui, th, glyph, if playing { "Pause" } else { "Play" }, c.primary_container, c.on_primary_container).clicked() {
                                action = Some(if playing { "pause" } else { "play" });
                            }
                            widgets::text(ui, media::format_ms(position), widgets::mono(12.0), c.on_surface_variant);
                            if length > 0 {
                                let mut value = position as f32 / length as f32;
                                let slider = ui.add_sized(vec2(width - 140.0, 18.0), egui::Slider::new(&mut value, 0.0..=1.0).show_value(false));
                                if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
                                    if let Some(Ok(player)) = self.media.players.get(path) {
                                        let _ = player.seek((value as f64 * length as f64) as u64);
                                    }
                                }
                                widgets::text(ui, media::format_ms(length), widgets::mono(12.0), c.on_surface_variant);
                            }
                        });
                        if playing {
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                        }
                        if kind == MediaKind::Video {
                            ui.add_space(6.0);
                            widgets::text(ui, "The video plays in the system's player window.", widgets::small(), c.outline);
                        }
                    }
                    None => {
                        if widgets::button(ui, th, Btn::Filled, Some(icons::PLAY_ARROW), "Play").clicked() {
                            action = Some("start");
                        }
                    }
                }
            } else {
                widgets::text(ui, "Playback inside NextIDE uses the media player of Windows.", widgets::small(), c.outline);
                ui.add_space(6.0);
                if widgets::button(ui, th, Btn::Filled, Some(icons::PLAY_ARROW), "Play with the default application").clicked() {
                    self.open_with(path, false);
                }
            }
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - 340.0).max(0.0) / 2.0);
                if widgets::button(ui, th, Btn::Text, Some(icons::LAUNCH), "Default application").clicked() {
                    self.open_with(path, false);
                }
                if cfg!(windows) && widgets::button(ui, th, Btn::Text, Some(icons::APPS), "Open with…").clicked() {
                    self.open_with(path, true);
                }
                if widgets::button(ui, th, Btn::Text, Some(icons::FOLDER_OPEN), "Reveal").clicked() {
                    if let Err(error) = media::reveal(path) {
                        self.error(error);
                    }
                }
            });
        });
        match action {
            Some("start") => {
                let player = Player::open(path);
                if let Ok(player) = &player {
                    let _ = player.play();
                }
                self.media.players.insert(path.to_path_buf(), player);
            }
            Some("play") | Some("pause") => {
                if let Some(Ok(player)) = self.media.players.get(path) {
                    let at_end = player.length_ms > 0 && player.position_ms() + 200 >= player.length_ms;
                    let _ = if action == Some("pause") { player.pause() } else if at_end { player.seek(0) } else { player.play() };
                }
            }
            _ => {}
        }
    }
}
