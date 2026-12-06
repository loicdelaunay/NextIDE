//! Files dragged between NextIDE and the rest of the system, like in the file explorer:
//! explorer items dragged out of the window (to a browser upload, a folder, the desktop…),
//! and files dropped onto the window.

use super::app::App;
use std::path::PathBuf;

impl App {
    /// An explorer item started being dragged: hand it to the system's drag and drop.
    pub(super) fn drag_out(&mut self, paths: Vec<PathBuf>) {
        if cfg!(windows) {
            // Started at the beginning of the next frame, where the window handle is at hand.
            self.drag_out = Some(paths);
        }
    }

    /// Runs the pending system drag (Windows: OLE drag and drop, as Explorer does). The call
    /// returns once the files are dropped or the drag is cancelled.
    pub(super) fn run_drag_out(&mut self, frame: &eframe::Frame) {
        let Some(paths) = self.drag_out.take() else { return };
        if let Err(error) = start(frame, paths) {
            self.toast(crate::core::i18n::trf("Could not start the drag: {0}", &[crate::core::i18n::tr(&error)]), None);
        }
        // The mouse button was released outside: egui must not keep a drag going.
        self.ctx.stop_dragging();
    }

    /// Files dropped onto the window: a solution, project or folder opens as the solution,
    /// any other file opens in the editor.
    pub(super) fn handle_dropped_files(&mut self) {
        let dropped: Vec<PathBuf> = self.ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        for path in dropped {
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if path.is_dir() || matches!(extension.as_str(), "sln" | "slnx" | "csproj" | "fsproj" | "vbproj") {
                self.request_open_solution(&path);
            } else if path.is_file() {
                self.open_file(&path);
            }
        }
    }
}

#[cfg(windows)]
fn start(frame: &eframe::Frame, paths: Vec<PathBuf>) -> Result<(), String> {
    let image = drag::Image::Raw(drag_image(paths.len()));
    drag::start_drag(frame, drag::DragItem::Files(paths), image, |_, _| {}, drag::Options::default()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn start(_frame: &eframe::Frame, _paths: Vec<PathBuf>) -> Result<(), String> {
    Err("only available on Windows".into())
}

/// The picture under the pointer while dragging: a document, stacked when there are several.
#[cfg_attr(not(windows), allow(dead_code))]
fn drag_image(count: usize) -> Vec<u8> {
    let (width, height) = (56u32, 64u32);
    let mut image = image::RgbaImage::new(width, height);
    let pages = count.clamp(1, 3) as u32;
    for page in (0..pages).rev() {
        let (ox, oy) = (page * 5, page * 5);
        let (w, h, fold) = (40u32, 50u32, 12u32);
        for y in 0..h {
            for x in 0..w {
                if x >= w - fold && y < fold && x - (w - fold) > y {
                    continue; // the folded corner
                }
                let edge = x == 0 || y == h - 1 || x == w - 1 || y == 0 || (x >= w - fold && y == fold) || (y < fold && x == w - fold);
                let color = if edge { [103, 80, 164, 255] } else { [250, 248, 255, 235] };
                if let Some(pixel) = image.get_pixel_mut_checked(x + ox, y + oy) {
                    *pixel = image::Rgba(color);
                }
            }
        }
    }
    let mut bytes = Vec::new();
    let _ = image.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png);
    bytes
}

#[cfg(test)]
mod tests {
    #[test]
    fn drag_image_is_a_png() {
        let bytes = super::drag_image(2);
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
