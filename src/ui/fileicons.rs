//! File icons in the style of the VS Code icon themes: a coloured badge per kind of file, chosen
//! from its full name first (`Cargo.toml`, `package.json`, `Dockerfile`…) then its extension.
//! Painted with shapes and text, so they stay sharp at every size and need no image files.

use super::icons;
use super::theme::Theme;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Stroke};
use std::path::Path;

/// What a file icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Short text on a coloured badge ("C#", "TS", "{ }").
    Label(&'static str),
    /// A Material Symbols glyph in the badge colour, without a badge.
    Glyph(&'static str),
}

/// The icon of a file: what it shows and its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIcon {
    pub mark: Mark,
    pub color: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

const CSHARP: Color32 = rgb(0x9B, 0x6B, 0xDF);
const DOTNET: Color32 = rgb(0x7E, 0x57, 0xC2);
const RUST: Color32 = rgb(0xDE, 0x8A, 0x5A);
const GO: Color32 = rgb(0x00, 0xAD, 0xD8);
const JS: Color32 = rgb(0xF0, 0xD0, 0x30);
const TS: Color32 = rgb(0x31, 0x78, 0xC6);
const REACT: Color32 = rgb(0x4F, 0xC3, 0xE8);
const C_LANG: Color32 = rgb(0x5C, 0x8D, 0xD6);
const CPP: Color32 = rgb(0x00, 0x7A, 0xCC);
const HEADER: Color32 = rgb(0xA0, 0x74, 0xC4);
const PYTHON: Color32 = rgb(0x3D, 0x8B, 0xD0);
const JSON: Color32 = rgb(0xE8, 0xB9, 0x3A);
const YAML: Color32 = rgb(0xE0, 0x5A, 0x5A);
const TOML: Color32 = rgb(0x9C, 0x7A, 0x5B);
const XML: Color32 = rgb(0xE3, 0x79, 0x33);
const VUE: Color32 = Color32::from_rgb(0x41, 0xb8, 0x83);
const SVELTE: Color32 = Color32::from_rgb(0xff, 0x3e, 0x00);
const HTML: Color32 = rgb(0xE4, 0x4D, 0x26);
const CSS: Color32 = rgb(0x42, 0x8F, 0xDC);
const SCSS: Color32 = rgb(0xCD, 0x67, 0x99);
const MARKDOWN: Color32 = rgb(0x4A, 0x9F, 0xE8);
const SHELL: Color32 = rgb(0x6C, 0xB8, 0x5B);
const POWERSHELL: Color32 = rgb(0x3B, 0x7B, 0xBF);
const IMAGE: Color32 = rgb(0x26, 0xA6, 0x9A);
const AUDIO: Color32 = rgb(0xEC, 0x40, 0x7A);
const VIDEO: Color32 = rgb(0xFF, 0x70, 0x43);
const GIT: Color32 = rgb(0xF0, 0x50, 0x32);
const DOCKER: Color32 = rgb(0x24, 0x96, 0xED);
const NPM: Color32 = rgb(0xCB, 0x38, 0x37);
const SQL: Color32 = rgb(0xE8, 0x9F, 0x3C);
const LOCK: Color32 = rgb(0x90, 0x90, 0x98);
const TEXT: Color32 = rgb(0x9A, 0xA4, 0xB0);
const RAZOR: Color32 = rgb(0x6E, 0x7F, 0xE0);
const CMAKE: Color32 = rgb(0x3E, 0xA3, 0x4B);
const LICENSE: Color32 = rgb(0xD4, 0xB1, 0x06);
const ENV: Color32 = rgb(0xEC, 0xC9, 0x3F);
const MAKE: Color32 = rgb(0xA6, 0x8A, 0x64);
const KOTLIN: Color32 = rgb(0xA9, 0x7B, 0xFF);
const JAVA: Color32 = rgb(0xE7, 0x6F, 0x00);
const FSHARP: Color32 = rgb(0x37, 0x8B, 0xBA);
const VB: Color32 = rgb(0x5D, 0x6D, 0xC4);
const PROTO: Color32 = rgb(0x7C, 0xB3, 0x42);
const HTTP: Color32 = rgb(0x26, 0xA6, 0x9A);
const ARCHIVE: Color32 = rgb(0xAF, 0xB4, 0x2B);
const PDF: Color32 = rgb(0xE5, 0x39, 0x35);
const FONT: Color32 = rgb(0xEF, 0x53, 0x50);
const BINARY: Color32 = rgb(0x78, 0x90, 0x9C);
const EDITORCONFIG: Color32 = rgb(0xB0, 0xB8, 0xC0);
const SVG: Color32 = rgb(0xFF, 0xB1, 0x3B);

const fn label(text: &'static str, color: Color32) -> FileIcon {
    FileIcon { mark: Mark::Label(text), color }
}

const fn glyph(glyph: &'static str, color: Color32) -> FileIcon {
    FileIcon { mark: Mark::Glyph(glyph), color }
}

/// The icon of `path`.
pub fn icon(path: &Path) -> FileIcon {
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    // Well-known files first.
    let by_name = match name.as_str() {
        "cargo.toml" | "cargo.lock" | "rust-toolchain" | "rust-toolchain.toml" | "clippy.toml" | "rustfmt.toml" | ".rustfmt.toml" => Some(label("RS", RUST)),
        "package.json" | "package-lock.json" | ".npmrc" | "npm-shrinkwrap.json" => Some(label("npm", NPM)),
        "tsconfig.json" | "jsconfig.json" => Some(label("TS", TS)),
        "go.mod" | "go.sum" | "go.work" => Some(label("GO", GO)),
        "dockerfile" | ".dockerignore" | "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml" => Some(glyph(icons::DIRECTIONS_BOAT, DOCKER)),
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" => Some(glyph(icons::COMMIT, GIT)),
        "license" | "license.md" | "license.txt" | "licence" | "copying" => Some(glyph(icons::LICENSE, LICENSE)),
        "readme.md" | "readme" | "readme.txt" => Some(glyph(icons::INFO, MARKDOWN)),
        "cmakelists.txt" => Some(label("CM", CMAKE)),
        "makefile" | "gnumakefile" => Some(label("MK", MAKE)),
        ".editorconfig" => Some(glyph(icons::TUNE, EDITORCONFIG)),
        ".env" | ".env.local" | ".env.development" | ".env.production" => Some(glyph(icons::KEY, ENV)),
        "global.json" | "nuget.config" | "directory.build.props" | "directory.build.targets" | "directory.packages.props" => Some(label(".N", DOTNET)),
        "appsettings.json" | "launchsettings.json" => Some(glyph(icons::SETTINGS, DOTNET)),
        _ => None,
    };
    if let Some(icon) = by_name {
        return icon;
    }
    if name.starts_with("appsettings.") && name.ends_with(".json") {
        return glyph(icons::SETTINGS, DOTNET);
    }
    if name.starts_with(".env.") {
        return glyph(icons::KEY, ENV);
    }
    // Test files keep their language colour with a different mark, as in the icon themes.
    let extension = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match extension {
        "cs" | "csx" => label("C#", CSHARP),
        "razor" | "cshtml" => label("@", RAZOR),
        "csproj" => label("C#", DOTNET),
        "fsproj" | "vbproj" | "props" | "targets" | "proj" => label(".N", DOTNET),
        "sln" | "slnx" | "slnf" => glyph(icons::ACCOUNT_TREE, DOTNET),
        "fs" | "fsx" | "fsi" => label("F#", FSHARP),
        "vb" => label("VB", VB),
        "rs" => label("RS", RUST),
        "go" => label("GO", GO),
        "js" | "mjs" | "cjs" => label("JS", JS),
        "ts" | "mts" | "cts" => label("TS", TS),
        "jsx" => label("JSX", REACT),
        "tsx" => label("TSX", REACT),
        "c" => label("C", C_LANG),
        "cpp" | "cc" | "cxx" | "c++" | "ixx" | "cppm" => label("C++", CPP),
        "h" => label("H", HEADER),
        "hpp" | "hh" | "hxx" | "h++" | "ipp" | "inl" | "tpp" => label("H++", HEADER),
        "py" | "pyw" | "pyi" => label("PY", PYTHON),
        "java" => label("J", JAVA),
        "kt" | "kts" => label("KT", KOTLIN),
        "json" | "jsonc" | "json5" => label("{ }", JSON),
        "yml" | "yaml" => label("YML", YAML),
        "toml" => label("TML", TOML),
        "ini" | "cfg" | "conf" | "config" | "properties" => glyph(icons::TUNE, TEXT),
        "xml" | "xsd" | "xsl" | "xslt" | "resx" | "nuspec" | "manifest" | "plist" => label("<>", XML),
        "xaml" | "axaml" => label("<>", CSHARP),
        "html" | "htm" | "xhtml" => label("<>", HTML),
        "css" => label("#", CSS),
        "scss" | "sass" | "less" => label("#", SCSS),
        "vue" => label("V", VUE),
        "svelte" => label("S", SVELTE),
        "md" | "markdown" | "mdx" => label("M↓", MARKDOWN),
        "txt" | "log" | "text" => glyph(icons::NOTES, TEXT),
        "csv" | "tsv" => glyph(icons::TABLE, CMAKE),
        "sh" | "bash" | "zsh" | "fish" => label(">_", SHELL),
        "ps1" | "psm1" | "psd1" => label(">_", POWERSHELL),
        "bat" | "cmd" => label(">_", TEXT),
        "sql" | "db" | "sqlite" | "sqlite3" | "mdf" => glyph(icons::DATABASE, SQL),
        "svg" => label("SVG", SVG),
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "ico" | "webp" | "tif" | "tiff" | "icns" | "tga" | "qoi" => glyph(icons::IMAGE, IMAGE),
        "mp3" | "wav" | "ogg" | "oga" | "flac" | "m4a" | "aac" | "wma" | "opus" | "mid" | "midi" | "aif" | "aiff" => glyph(icons::MUSIC_NOTE, AUDIO),
        "mp4" | "m4v" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "mpg" | "mpeg" | "flv" | "3gp" => glyph(icons::MOVIE, VIDEO),
        "lock" => glyph(icons::LOCK, LOCK),
        "cmake" => label("CM", CMAKE),
        "mk" => label("MK", MAKE),
        "proto" => label("PB", PROTO),
        "http" | "rest" => glyph(icons::API, HTTP),
        "zip" | "gz" | "tgz" | "tar" | "7z" | "rar" | "xz" | "nupkg" | "crate" => glyph(icons::FOLDER_ZIP, ARCHIVE),
        "pdf" => glyph(icons::PICTURE_AS_PDF, PDF),
        "ttf" | "otf" | "woff" | "woff2" => glyph(icons::TEXT_FIELDS, FONT),
        "dll" | "exe" | "so" | "dylib" | "a" | "lib" | "o" | "obj" | "pdb" | "wasm" | "bin" => glyph(icons::MEMORY, BINARY),
        "env" => glyph(icons::KEY, ENV),
        "pem" | "crt" | "cer" | "key" | "pfx" | "p12" => glyph(icons::KEY, LICENSE),
        _ => glyph(icons::DESCRIPTION, TEXT),
    }
}

/// Paints the icon of `path` centred on `center`, `size` points tall. `muted` paints it in the
/// colour of the surrounding text (selected rows).
pub fn paint(painter: &Painter, center: Pos2, size: f32, path: &Path, muted: bool) {
    paint_icon(painter, center, size, icon(path), muted.then_some(Color32::WHITE));
}

/// Paints `icon`; `over` replaces its colour (rows drawn on a coloured selection).
pub fn paint_icon(painter: &Painter, center: Pos2, size: f32, icon: FileIcon, over: Option<Color32>) {
    let color = icon.color;
    match icon.mark {
        Mark::Glyph(glyph) => {
            painter.text(center, Align2::CENTER_CENTER, glyph, super::widgets::icon_font(size * 1.02), color);
        }
        Mark::Label(text) => {
            // A rounded badge, a little wider than tall for three-letter labels.
            let size = size * super::widgets::icon_scale();
            let chars = text.chars().count();
            let width = if chars >= 3 { size * 1.28 } else { size * 0.9 };
            let rect = Rect::from_center_size(center, vec2(width, size * 0.86));
            painter.rect_filled(rect, CornerRadius::same((size * 0.2) as u8), color);
            let font_size = match chars {
                1 => size * 0.62,
                2 => size * 0.5,
                _ => size * 0.44,
            };
            let ink = if luminance(color) > 0.6 { Color32::from_rgb(0x1E, 0x1E, 0x24) } else { Color32::WHITE };
            let font = FontId::new(font_size, FontFamily::Name("mono-bold".into()));
            painter.text(pos2(center.x, center.y + size * 0.02), Align2::CENTER_CENTER, text, font, ink);
            if let Some(over) = over {
                // A thin outline keeps the badge readable on a selected row.
                painter.rect_stroke(rect, CornerRadius::same((size * 0.2) as u8), Stroke::new(1.0, Theme::alpha(over, 0.35)), egui::StrokeKind::Outside);
            }
        }
    }
}

/// Relative luminance (0 = black, 1 = white), to pick dark or light text on a badge.
fn luminance(color: Color32) -> f32 {
    let channel = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

/// Folder colour by name, as in the icon themes (source, tests, build output…).
pub fn folder_color(name: &str, fallback: Color32) -> Color32 {
    match name.to_ascii_lowercase().as_str() {
        "src" | "source" | "sources" | "lib" => rgb(0x4C, 0x9A, 0xF0),
        "test" | "tests" | "spec" | "specs" | "__tests__" | "unittests" => rgb(0x5C, 0xB8, 0x5C),
        "bin" | "obj" | "target" | "dist" | "build" | "out" | "publish" => rgb(0x8A, 0x8F, 0x98),
        "docs" | "doc" | "documentation" => rgb(0x4A, 0x9F, 0xE8),
        "assets" | "images" | "img" | "icons" | "resources" | "res" | "wwwroot" | "public" | "static" => rgb(0x26, 0xA6, 0x9A),
        ".git" | ".github" => GIT,
        ".vscode" | ".idea" | ".vs" | "properties" | "config" | ".config" => rgb(0x7E, 0x87, 0x9C),
        "node_modules" | "packages" | "vendor" => rgb(0x8B, 0xC3, 0x4A),
        "scripts" | "tools" => SHELL,
        "components" | "pages" | "views" | "controllers" | "models" | "services" => rgb(0xF0, 0xA3, 0x3A),
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_follow_the_name_then_the_extension() {
        assert_eq!(icon(Path::new("src/Calculator.cs")).mark, Mark::Label("C#"));
        assert_eq!(icon(Path::new("Cargo.toml")).mark, Mark::Label("RS"));
        assert_eq!(icon(Path::new("config.toml")).mark, Mark::Label("TML"));
        assert_eq!(icon(Path::new("web/package.json")).mark, Mark::Label("npm"));
        assert_eq!(icon(Path::new("data.json")).mark, Mark::Label("{ }"));
        assert_eq!(icon(Path::new("appsettings.Development.json")).mark, Mark::Glyph(icons::SETTINGS));
        assert_eq!(icon(Path::new("App.tsx")).mark, Mark::Label("TSX"));
        assert_eq!(icon(Path::new("Dockerfile")).mark, Mark::Glyph(icons::DIRECTIONS_BOAT));
        assert_eq!(icon(Path::new("noextension")).mark, Mark::Glyph(icons::DESCRIPTION));
        assert!(luminance(JS) > 0.6 && luminance(TS) < 0.6);
        assert_ne!(folder_color("tests", Color32::RED), Color32::RED);
    }
}
