//! Images, sounds and videos: what kind a file is, opening it with the system's default
//! application or the "Open with" chooser, and (Windows) playing sounds and videos with the
//! system's media player (MCI), without any extra component.

use super::Res;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Audio,
    Video,
    /// Not text: shown as bytes (hexadecimal and characters).
    Binary,
}

impl MediaKind {
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        Some(match extension.as_str() {
            "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" | "ico" | "tif" | "tiff" | "tga" | "qoi" | "pnm" | "ppm" | "pgm" => MediaKind::Image,
            "mp3" | "wav" | "ogg" | "oga" | "flac" | "m4a" | "aac" | "wma" | "opus" | "mid" | "midi" | "aif" | "aiff" => MediaKind::Audio,
            "mp4" | "m4v" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "mpg" | "mpeg" | "flv" | "3gp" => MediaKind::Video,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            MediaKind::Image => "Image",
            MediaKind::Audio => "Audio",
            MediaKind::Video => "Video",
            MediaKind::Binary => "Binary",
        }
    }
}

fn spawn(program: &str, args: &[&str]) -> Res<()> {
    let mut command = std::process::Command::new(program);
    command.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.spawn().map(|_| ()).map_err(|e| format!("Could not start {program}: {e}"))
}

/// Opens the file with the application the system associates with it.
pub fn open_with_default(path: &Path) -> Res<()> {
    let target = path.to_string_lossy().to_string();
    if cfg!(windows) {
        spawn("explorer.exe", &[&target])
    } else if cfg!(target_os = "macos") {
        spawn("open", &[&target])
    } else {
        spawn("xdg-open", &[&target])
    }
}

/// The system's "Open with" chooser (Windows); elsewhere the default application, as there is
/// no standard chooser. Returns whether a chooser was shown.
pub fn open_with_chooser(path: &Path) -> Res<bool> {
    let target = path.to_string_lossy().to_string();
    if cfg!(windows) {
        spawn("rundll32.exe", &["shell32.dll,OpenAs_RunDLL", &target]).map(|_| true)
    } else {
        open_with_default(path).map(|_| false)
    }
}

/// Shows the file in the system's file manager, selected when the system allows it.
pub fn reveal(path: &Path) -> Res<()> {
    let target = path.to_string_lossy().to_string();
    if cfg!(windows) {
        spawn("explorer.exe", &[&format!("/select,{target}")])
    } else if cfg!(target_os = "macos") {
        spawn("open", &["-R", &target])
    } else {
        let folder = path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or(target);
        spawn("xdg-open", &[&folder])
    }
}

/// Width and height of an image from its header, without decoding it.
pub fn image_size(path: &Path) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

/// Plays a sound or a video with Windows' media control interface. A video plays in a window
/// of its own. Elsewhere, `Player::open` fails and the default application is offered.
pub struct Player {
    alias: String,
    pub length_ms: u64,
}

#[cfg(windows)]
fn mci(command: &str) -> Res<String> {
    use windows_sys::Win32::Media::Multimedia::{mciGetErrorStringW, mciSendStringW};
    let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let mut answer = [0u16; 512];
    // SAFETY: both buffers live for the call; lengths are given in u16 units.
    let code = unsafe { mciSendStringW(wide.as_ptr(), answer.as_mut_ptr(), answer.len() as u32, std::ptr::null_mut()) };
    if code != 0 {
        let mut message = [0u16; 256];
        // SAFETY: as above.
        unsafe { mciGetErrorStringW(code, message.as_mut_ptr(), message.len() as u32) };
        let end = message.iter().position(|c| *c == 0).unwrap_or(message.len());
        return Err(String::from_utf16_lossy(&message[..end]));
    }
    let end = answer.iter().position(|c| *c == 0).unwrap_or(answer.len());
    Ok(String::from_utf16_lossy(&answer[..end]))
}

#[cfg(not(windows))]
fn mci(_: &str) -> Res<String> {
    Err("Playing media inside NextIDE needs Windows; open it with the default application.".into())
}

impl Player {
    pub fn open(path: &Path) -> Res<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let alias = format!("nextide{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let kind = match MediaKind::of(path) {
            Some(MediaKind::Audio) if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) => "waveaudio",
            Some(MediaKind::Audio) if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mid") || e.eq_ignore_ascii_case("midi")) => "sequencer",
            _ => "mpegvideo",
        };
        mci(&format!("open \"{}\" type {kind} alias {alias}", path.display()))?;
        let _ = mci(&format!("set {alias} time format milliseconds"));
        let length_ms = mci(&format!("status {alias} length")).ok().and_then(|l| l.trim().parse().ok()).unwrap_or(0);
        Ok(Self { alias, length_ms })
    }

    pub fn play(&self) -> Res<()> {
        mci(&format!("play {}", self.alias)).map(|_| ())
    }

    pub fn pause(&self) -> Res<()> {
        mci(&format!("pause {}", self.alias)).map(|_| ())
    }

    pub fn seek(&self, ms: u64) -> Res<()> {
        mci(&format!("seek {} to {ms}", self.alias))?;
        self.play()
    }

    pub fn position_ms(&self) -> u64 {
        mci(&format!("status {} position", self.alias)).ok().and_then(|p| p.trim().parse().ok()).unwrap_or(0)
    }

    /// "playing", "paused", "stopped".
    pub fn mode(&self) -> String {
        mci(&format!("status {} mode", self.alias)).unwrap_or_default()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = mci(&format!("close {}", self.alias));
    }
}

/// 83_000 → "1:23".
pub fn format_ms(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds >= 3600 { format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60) } else { format!("{}:{:02}", seconds / 60, seconds % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_times() {
        assert_eq!(MediaKind::of(Path::new("/a/logo.PNG")), Some(MediaKind::Image));
        assert_eq!(MediaKind::of(Path::new("song.mp3")), Some(MediaKind::Audio));
        assert_eq!(MediaKind::of(Path::new("clip.webm")), Some(MediaKind::Video));
        assert_eq!(MediaKind::of(Path::new("icon.svg")), None, "SVG opens as text");
        assert_eq!(format_ms(83_000), "1:23");
        assert_eq!(format_ms(3_723_000), "1:02:03");
        if !cfg!(windows) {
            assert!(Player::open(Path::new("song.mp3")).is_err());
        }
    }
}
