//! Fonts installed on the machine, offered as interface and editor fonts.

use skrifa::instance::{LocationRef, Size};
use skrifa::raw::TableProvider;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct SystemFont {
    pub family: String,
    pub path: PathBuf,
    pub monospace: bool,
}

/// Checks that `bytes` is a usable font (parsable, upright, regular weight, with Latin
/// letters). Returns its family name and whether it is monospaced.
pub fn inspect(bytes: &[u8]) -> Option<(String, bool)> {
    let font = FontRef::new(bytes).ok()?;
    let _ = font.head().ok()?;
    let attributes = font.attributes();
    if attributes.style != skrifa::attribute::Style::Normal || (attributes.weight.value() - 400.0).abs() > 50.0 {
        return None;
    }
    let charmap = font.charmap();
    let (i, m, a) = (charmap.map('i')?, charmap.map('M')?, charmap.map('a')?);
    let _ = a;
    let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    let monospace = match (metrics.advance_width(i), metrics.advance_width(m)) {
        (Some(narrow), Some(wide)) => (narrow - wide).abs() < 0.5,
        _ => false,
    };
    let family = font.localized_strings(StringId::TYPOGRAPHIC_FAMILY_NAME).english_or_first().or_else(|| font.localized_strings(StringId::FAMILY_NAME).english_or_first())?.chars().collect::<String>();
    let family = family.trim().to_string();
    (!family.is_empty()).then_some((family, monospace))
}

/// Reads and validates a font file.
pub fn load(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    inspect(&bytes).map(|_| bytes)
}

fn font_directories() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        if let Some(windir) = env("WINDIR") {
            dirs.push(windir.join("Fonts"));
        }
        if let Some(local) = env("LOCALAPPDATA") {
            dirs.push(local.join("Microsoft").join("Windows").join("Fonts"));
        }
    } else if cfg!(target_os = "macos") {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        if let Some(home) = env("HOME") {
            dirs.push(home.join("Library/Fonts"));
        }
    } else {
        dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        if let Some(home) = env("HOME") {
            dirs.push(home.join(".local/share/fonts"));
            dirs.push(home.join(".fonts"));
        }
    }
    dirs
}

/// Every regular, upright font installed on the machine (one entry per family).
pub fn scan() -> Vec<SystemFont> {
    let mut found: Vec<SystemFont> = Vec::new();
    let mut pending = font_directories();
    let mut visited = 0;
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if extension != "ttf" && extension != "otf" {
                continue;
            }
            visited += 1;
            if visited > 4_000 {
                break;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            if let Some((family, monospace)) = inspect(&bytes) {
                if !found.iter().any(|f| f.family == family) {
                    found.push(SystemFont { family, path, monospace });
                }
            }
        }
    }
    found.sort_by_key(|f| f.family.to_lowercase());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_fonts_are_recognised() {
        let (family, monospace) = inspect(include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf")).unwrap();
        assert_eq!((family.as_str(), monospace), ("JetBrains Mono", true));
        let (family, monospace) = inspect(include_bytes!("../../assets/fonts/Roboto-Regular.ttf")).unwrap();
        assert_eq!((family.as_str(), monospace), ("Roboto", false));
        // Bold faces and garbage are rejected.
        assert!(inspect(include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf")).is_none());
        assert!(inspect(b"not a font").is_none());
    }

    #[test]
    fn system_fonts_can_be_listed() {
        // Whatever is installed: every entry must load back.
        for font in scan().into_iter().take(20) {
            assert!(load(&font.path).is_some(), "{}", font.path.display());
        }
    }
}
