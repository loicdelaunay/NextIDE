//! Material Design 3 dynamic colour.
//!
//! A single seed colour is expanded into the five M3 tonal palettes; the colour roles
//! (primary, surface containers, outline…) are read from fixed tones of those palettes for
//! the light and the dark scheme. Syntax colours are "custom colours" harmonised towards
//! the primary hue, as the M3 guidelines recommend.

use crate::core::syntax::Token;
use egui::{Color32, FontFamily, FontId};
use material_colors::blend::harmonize;
use material_colors::color::Rgb;
use material_colors::hct::Hct;
use material_colors::palette::TonalPalette;
use std::sync::Arc;

pub const DEFAULT_SEED: &str = "#6750A4";
pub const SEED_PRESETS: [(&str, &str); 8] = [
    ("Violet", "#6750A4"),
    ("Indigo", "#4355B9"),
    ("Azure", "#0B6BCB"),
    ("Teal", "#006A6A"),
    ("Forest", "#386A20"),
    ("Amber", "#8B5000"),
    ("Coral", "#B3261E"),
    ("Rose", "#984061"),
];

/// Colour themes. `Material` derives everything from a seed colour; the others reproduce
/// the palettes of well-known editors on top of the same Material components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemePreset {
    Material,
    VsCode,
    VisualStudio,
    Rider,
    /// A colour theme of a plugin (`plugins::themes`), by its index.
    Plugin(u8),
}

impl ThemePreset {
    pub const ALL: [ThemePreset; 4] = [ThemePreset::Material, ThemePreset::VsCode, ThemePreset::VisualStudio, ThemePreset::Rider];

    pub fn id(self) -> &'static str {
        match self {
            Self::Material => "material",
            Self::VsCode => "vscode",
            Self::VisualStudio => "visualstudio",
            Self::Rider => "rider",
            Self::Plugin(index) => crate::core::plugins::theme_id(index as usize),
        }
    }

    pub fn from_id(id: &str) -> Self {
        if let Some(index) = crate::core::plugins::theme_index(id).and_then(|i| u8::try_from(i).ok()) {
            return Self::Plugin(index);
        }
        Self::ALL.into_iter().find(|p| p.id() == id).unwrap_or(Self::Material)
    }

    /// A plugin's theme is light or dark by itself.
    pub fn forced_dark(self) -> Option<bool> {
        match self {
            Self::Plugin(index) => crate::core::plugins::theme_def(index as usize).map(|t| t.dark),
            _ => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Material => "Material You",
            Self::VsCode => "VS Code",
            Self::VisualStudio => "Visual Studio",
            Self::Rider => "Rider",
            Self::Plugin(index) => crate::core::plugins::theme_title(index as usize),
        }
    }
}

/// A fixed palette (0xRRGGBB values) for the editor-inspired themes.
struct Palette {
    background: u32,
    side: u32,
    bars: u32,
    raised: u32,
    raised_high: u32,
    lowest: u32,
    text: u32,
    muted: u32,
    outline: u32,
    outline_variant: u32,
    accent: u32,
    on_accent: u32,
    accent_container: u32,
    on_accent_container: u32,
    selected: u32,
    on_selected: u32,
    tertiary: u32,
    error: u32,
    warning: u32,
    success: u32,
    info: u32,
    /// In `Token` order: keyword, type, function, string, number, comment, constant,
    /// property, parameter, variable, operator, punctuation, attribute, tag, namespace, then
    /// the semantic ones: struct, interface, enum, type parameter, field, event, extension method.
    syntax: [u32; 22],
}

/// A plugin theme's colours ("background": "#002B36", "keyword": "#859900"…) over a palette;
/// unknown keys and unreadable values are ignored.
fn apply_theme_colors(p: &mut Palette, colors: &std::collections::BTreeMap<String, String>) {
    const SYNTAX: [&str; 22] = [
        "keyword", "type", "function", "string", "number", "comment", "constant", "property", "parameter", "variable", "operator", "punctuation", "attribute", "tag", "namespace",
        "struct", "interface", "enum", "typeParameter", "field", "event", "extensionMethod",
    ];
    for (key, value) in colors {
        let Some(color) = parse_hex(value).map(|c| (u32::from(c.r()) << 16) | (u32::from(c.g()) << 8) | u32::from(c.b())) else { continue };
        let field = match key.as_str() {
            "background" => &mut p.background,
            "side" => &mut p.side,
            "bars" => &mut p.bars,
            "raised" => &mut p.raised,
            "raisedHigh" => &mut p.raised_high,
            "lowest" => &mut p.lowest,
            "text" => &mut p.text,
            "muted" => &mut p.muted,
            "outline" => &mut p.outline,
            "outlineVariant" => &mut p.outline_variant,
            "accent" => &mut p.accent,
            "onAccent" => &mut p.on_accent,
            "accentContainer" => &mut p.accent_container,
            "onAccentContainer" => &mut p.on_accent_container,
            "selected" => &mut p.selected,
            "onSelected" => &mut p.on_selected,
            "tertiary" => &mut p.tertiary,
            "error" => &mut p.error,
            "warning" => &mut p.warning,
            "success" => &mut p.success,
            "info" => &mut p.info,
            other => match SYNTAX.iter().position(|s| *s == other) {
                Some(index) => &mut p.syntax[index],
                None => continue,
            },
        };
        *field = color;
    }
}

fn palette_for(preset: ThemePreset, dark: bool) -> Option<Palette> {
    Some(match (preset, dark) {
        (ThemePreset::Plugin(index), _) => {
            let theme = crate::core::plugins::theme_def(index as usize)?;
            let mut palette = palette_for(ThemePreset::VsCode, theme.dark)?;
            apply_theme_colors(&mut palette, &theme.colors);
            palette
        }
        (ThemePreset::Material, _) => return None,
        (ThemePreset::VsCode, true) => Palette {
            background: 0x1E1E1E, side: 0x252526, bars: 0x2C2C2C, raised: 0x37373D, raised_high: 0x45454B, lowest: 0x181818,
            text: 0xD4D4D4, muted: 0xA6A6A6, outline: 0x858585, outline_variant: 0x454545,
            accent: 0x3794FF, on_accent: 0x001D36, accent_container: 0x094771, on_accent_container: 0xFFFFFF,
            selected: 0x04395E, on_selected: 0xFFFFFF,
            tertiary: 0xC586C0, error: 0xF14C4C, warning: 0xCCA700, success: 0x89D185, info: 0x3794FF,
            syntax: [0x569CD6, 0x4EC9B0, 0xDCDCAA, 0xCE9178, 0xB5CEA8, 0x6A9955, 0x4FC1FF, 0x9CDCFE, 0x9CDCFE, 0x9CDCFE, 0xD4D4D4, 0xD4D4D4, 0x4EC9B0, 0x569CD6, 0x4EC9B0, 0x86C691, 0xB8D7A3, 0xB8D7A3, 0xB8D7A3, 0x9CDCFE, 0xE0A3F0, 0xE2E29A],
        },
        (ThemePreset::VsCode, false) => Palette {
            background: 0xFFFFFF, side: 0xF3F3F3, bars: 0xE8E8E8, raised: 0xE5E5E5, raised_high: 0xD6D6D6, lowest: 0xFFFFFF,
            text: 0x1F1F1F, muted: 0x4D4D4D, outline: 0x767676, outline_variant: 0xCECECE,
            accent: 0x005FB8, on_accent: 0xFFFFFF, accent_container: 0xCCE4F7, on_accent_container: 0x00315C,
            selected: 0xCCE2F8, on_selected: 0x0B2A45,
            tertiary: 0xAF00DB, error: 0xC72E2E, warning: 0x8A6100, success: 0x2E7D32, info: 0x005FB8,
            syntax: [0x0000FF, 0x267F99, 0x795E26, 0xA31515, 0x098658, 0x008000, 0x0070C1, 0x001080, 0x001080, 0x001080, 0x000000, 0x000000, 0x267F99, 0x800000, 0x267F99, 0x1B7F5B, 0x2B7A8F, 0x2B7A8F, 0x2B7A8F, 0x0F5296, 0x8F2B8F, 0x9A6A1A],
        },
        (ThemePreset::VisualStudio, true) => Palette {
            background: 0x1E1E1E, side: 0x252526, bars: 0x2D2D30, raised: 0x333337, raised_high: 0x3F3F46, lowest: 0x1B1B1C,
            text: 0xDCDCDC, muted: 0xB4B4B4, outline: 0x8A8A8A, outline_variant: 0x3F3F46,
            accent: 0x9A8CF8, on_accent: 0x1B1340, accent_container: 0x3D3477, on_accent_container: 0xE6E1FF,
            selected: 0x403C66, on_selected: 0xFFFFFF,
            tertiary: 0xD8A0DF, error: 0xF14C4C, warning: 0xDDB100, success: 0x89D185, info: 0x75BEFF,
            syntax: [0x569CD6, 0x4EC9B0, 0xDCDCAA, 0xD69D85, 0xB5CEA8, 0x57A64A, 0xB8D7A3, 0xDCDCDC, 0x9CDCFE, 0xDCDCDC, 0xB4B4B4, 0xDCDCDC, 0x4EC9B0, 0x569CD6, 0xDCDCDC, 0x86C691, 0xB8D7A3, 0xB8D7A3, 0xB8D7A3, 0xDCDCDC, 0xE4A9E4, 0xE2E29A],
        },
        (ThemePreset::VisualStudio, false) => Palette {
            background: 0xFFFFFF, side: 0xF5F5F5, bars: 0xEEEEF2, raised: 0xE6E7ED, raised_high: 0xD8D9E0, lowest: 0xFFFFFF,
            text: 0x1E1E1E, muted: 0x4B4B50, outline: 0x717171, outline_variant: 0xCCCEDB,
            accent: 0x5649B0, on_accent: 0xFFFFFF, accent_container: 0xE0DCFA, on_accent_container: 0x1F1654,
            selected: 0xDDDAF7, on_selected: 0x1E1E1E,
            tertiary: 0x8F08C4, error: 0xC42B1C, warning: 0x8A6100, success: 0x107C10, info: 0x005FB8,
            syntax: [0x0000FF, 0x2B91AF, 0x74531F, 0xA31515, 0x000000, 0x008000, 0x2F4F4F, 0x000000, 0x1F377F, 0x000000, 0x000000, 0x000000, 0x2B91AF, 0x800000, 0x000000, 0x1E7C66, 0x2B7F9E, 0x2B7F9E, 0x2B91AF, 0x1B4E7F, 0x8F1D7E, 0x7E5B14],
        },
        (ThemePreset::Rider, true) => Palette {
            background: 0x1E1F22, side: 0x26282C, bars: 0x2B2D30, raised: 0x393B40, raised_high: 0x43454A, lowest: 0x191A1C,
            text: 0xDFE1E5, muted: 0x9DA0A8, outline: 0x7A7E85, outline_variant: 0x43454A,
            accent: 0x548AF7, on_accent: 0x06163A, accent_container: 0x2E436E, on_accent_container: 0xDCE6FF,
            selected: 0x2E436E, on_selected: 0xDFE1E5,
            tertiary: 0xC77DBB, error: 0xF75464, warning: 0xF2C55C, success: 0x6AAB73, info: 0x548AF7,
            syntax: [0x6C95EB, 0xC191FF, 0x39CC8F, 0xC9A26D, 0xED94C0, 0x85C46C, 0x66C3CC, 0x66C3CC, 0xBDBDBD, 0xBDBDBD, 0xBDBDBD, 0xBDBDBD, 0xC191FF, 0x6C95EB, 0xC191FF, 0xE1BFFF, 0xC191FF, 0xE1BFFF, 0xC191FF, 0x66C3CC, 0xED94C0, 0x8CDBB0],
        },
        (ThemePreset::Rider, false) => Palette {
            background: 0xFFFFFF, side: 0xF7F8FA, bars: 0xEBECF0, raised: 0xE3E5EA, raised_high: 0xD3D5DB, lowest: 0xFFFFFF,
            text: 0x1E1F22, muted: 0x4C4F56, outline: 0x6E7179, outline_variant: 0xC9CCD6,
            accent: 0x3574F0, on_accent: 0xFFFFFF, accent_container: 0xD4E2FF, on_accent_container: 0x0A2A6B,
            selected: 0xD4E2FF, on_selected: 0x1E1F22,
            tertiary: 0x871094, error: 0xCC2D3D, warning: 0x8A5A00, success: 0x1F7536, info: 0x3574F0,
            syntax: [0x0F54D6, 0x6B2FBA, 0x00855F, 0x8C6C41, 0xAB2F6B, 0x248700, 0x0093A1, 0x0093A1, 0x383838, 0x383838, 0x383838, 0x383838, 0x6B2FBA, 0x0F54D6, 0x6B2FBA, 0x8A3FB8, 0x6B2FBA, 0x8A3FB8, 0x6B2FBA, 0x0093A1, 0xAB2F6B, 0x2E7D5B],
        },
    })
}

fn hex(value: u32) -> Color32 {
    Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// Linear blend of two colours (`t` = share of `b`).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let channel = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(channel(a.r(), b.r()), channel(a.g(), b.g()), channel(a.b(), b.b()))
}

/// The M3 colour roles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Roles {
    pub primary: Color32,
    pub on_primary: Color32,
    pub primary_container: Color32,
    pub on_primary_container: Color32,
    pub secondary: Color32,
    pub on_secondary: Color32,
    pub secondary_container: Color32,
    pub on_secondary_container: Color32,
    pub tertiary: Color32,
    pub on_tertiary: Color32,
    pub tertiary_container: Color32,
    pub on_tertiary_container: Color32,
    pub error: Color32,
    pub on_error: Color32,
    pub error_container: Color32,
    pub on_error_container: Color32,
    pub surface: Color32,
    pub on_surface: Color32,
    pub on_surface_variant: Color32,
    pub outline: Color32,
    pub outline_variant: Color32,
    pub inverse_surface: Color32,
    pub inverse_on_surface: Color32,
    pub inverse_primary: Color32,
    pub surface_container_lowest: Color32,
    pub surface_container_low: Color32,
    pub surface_container: Color32,
    pub surface_container_high: Color32,
    pub surface_container_highest: Color32,
    // Extended colours.
    pub success: Color32,
    pub warning: Color32,
    pub info: Color32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub preset: ThemePreset,
    pub dark: bool,
    pub seed: Color32,
    pub c: Roles,
    syntax: [Color32; 22],
    pub editor_font_size: f32,
}

pub fn parse_hex(hex: &str) -> Option<Color32> {
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some(Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8))
}

pub fn to_hex(color: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b())
}

fn rgb(color: Color32) -> Rgb {
    Rgb::new(color.r(), color.g(), color.b())
}

fn color(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.red, rgb.green, rgb.blue)
}

fn palette(source: Color32, chroma: Option<f64>) -> TonalPalette {
    let hct = Hct::new(rgb(source));
    TonalPalette::of(hct.get_hue(), chroma.unwrap_or_else(|| hct.get_chroma()))
}

impl Theme {
    /// Builds a theme: dynamic Material colours, or one of the editor-inspired palettes.
    pub fn with_preset(preset: ThemePreset, seed: Color32, dark: bool) -> Self {
        let dark = preset.forced_dark().unwrap_or(dark);
        let Some(p) = palette_for(preset, dark) else { return Self::new(seed, dark) };
        let (background, text, error, tertiary) = (hex(p.background), hex(p.text), hex(p.error), hex(p.tertiary));
        let contrast_ink = if dark { hex(p.lowest) } else { Color32::WHITE };
        let c = Roles {
            primary: hex(p.accent),
            on_primary: hex(p.on_accent),
            primary_container: hex(p.accent_container),
            on_primary_container: hex(p.on_accent_container),
            secondary: hex(p.accent),
            on_secondary: hex(p.on_accent),
            secondary_container: hex(p.selected),
            on_secondary_container: hex(p.on_selected),
            tertiary,
            on_tertiary: contrast_ink,
            tertiary_container: mix(tertiary, background, 0.74),
            on_tertiary_container: text,
            error,
            on_error: contrast_ink,
            error_container: mix(error, background, 0.74),
            on_error_container: text,
            surface: background,
            on_surface: text,
            on_surface_variant: hex(p.muted),
            outline: hex(p.outline),
            outline_variant: hex(p.outline_variant),
            inverse_surface: text,
            inverse_on_surface: background,
            inverse_primary: if dark { mix(hex(p.accent), Color32::BLACK, 0.5) } else { mix(hex(p.accent), Color32::WHITE, 0.55) },
            surface_container_lowest: hex(p.lowest),
            surface_container_low: hex(p.side),
            surface_container: hex(p.bars),
            surface_container_high: hex(p.raised),
            surface_container_highest: hex(p.raised_high),
            success: hex(p.success),
            warning: hex(p.warning),
            info: hex(p.info),
        };
        Self { preset, dark, seed, c, syntax: p.syntax.map(hex), editor_font_size: 13.5 }
    }

    pub fn new(seed: Color32, dark: bool) -> Self {
        // TonalSpot scheme: the reference M3 mapping from one source colour to the palettes.
        let hue = Hct::new(rgb(seed)).get_hue();
        let p = TonalPalette::of(hue, 48.0);
        let s = TonalPalette::of(hue, 16.0);
        let t = TonalPalette::of((hue + 60.0) % 360.0, 24.0);
        let n = TonalPalette::of(hue, 6.0);
        let nv = TonalPalette::of(hue, 8.0);
        let e = TonalPalette::of(25.0, 84.0);
        let tone = |palette: &TonalPalette, tone: i32| color(palette.tone(tone));
        let primary = if dark { tone(&p, 80) } else { tone(&p, 40) };
        let custom = |source: u32, dark_tone: i32, light_tone: i32| {
            let harmonised = harmonize(Rgb::from_u32(source), rgb(primary));
            tone(&palette(color(harmonised), None), if dark { dark_tone } else { light_tone })
        };

        let c = if dark {
            Roles {
                primary,
                on_primary: tone(&p, 20),
                primary_container: tone(&p, 30),
                on_primary_container: tone(&p, 90),
                secondary: tone(&s, 80),
                on_secondary: tone(&s, 20),
                secondary_container: tone(&s, 30),
                on_secondary_container: tone(&s, 90),
                tertiary: tone(&t, 80),
                on_tertiary: tone(&t, 20),
                tertiary_container: tone(&t, 30),
                on_tertiary_container: tone(&t, 90),
                error: tone(&e, 80),
                on_error: tone(&e, 20),
                error_container: tone(&e, 30),
                on_error_container: tone(&e, 90),
                surface: tone(&n, 6),
                on_surface: tone(&n, 90),
                on_surface_variant: tone(&nv, 80),
                outline: tone(&nv, 60),
                outline_variant: tone(&nv, 30),
                inverse_surface: tone(&n, 90),
                inverse_on_surface: tone(&n, 20),
                inverse_primary: tone(&p, 40),
                surface_container_lowest: tone(&n, 4),
                surface_container_low: tone(&n, 10),
                surface_container: tone(&n, 12),
                surface_container_high: tone(&n, 17),
                surface_container_highest: tone(&n, 22),
                success: custom(0xFF2E7D32, 80, 40),
                warning: custom(0xFFED9B00, 80, 45),
                info: custom(0xFF0B6BCB, 80, 40),
            }
        } else {
            Roles {
                primary,
                on_primary: tone(&p, 100),
                primary_container: tone(&p, 90),
                on_primary_container: tone(&p, 10),
                secondary: tone(&s, 40),
                on_secondary: tone(&s, 100),
                secondary_container: tone(&s, 90),
                on_secondary_container: tone(&s, 10),
                tertiary: tone(&t, 40),
                on_tertiary: tone(&t, 100),
                tertiary_container: tone(&t, 90),
                on_tertiary_container: tone(&t, 10),
                error: tone(&e, 40),
                on_error: tone(&e, 100),
                error_container: tone(&e, 90),
                on_error_container: tone(&e, 10),
                surface: tone(&n, 98),
                on_surface: tone(&n, 10),
                on_surface_variant: tone(&nv, 30),
                outline: tone(&nv, 50),
                outline_variant: tone(&nv, 80),
                inverse_surface: tone(&n, 20),
                inverse_on_surface: tone(&n, 95),
                inverse_primary: tone(&p, 80),
                surface_container_lowest: tone(&n, 100),
                surface_container_low: tone(&n, 96),
                surface_container: tone(&n, 94),
                surface_container_high: tone(&n, 92),
                surface_container_highest: tone(&n, 90),
                success: custom(0xFF2E7D32, 80, 40),
                warning: custom(0xFFED9B00, 80, 45),
                info: custom(0xFF0B6BCB, 80, 40),
            }
        };

        let (bright, deep) = (76, 40);
        let mut syntax = [c.on_surface; 22];
        let mut set = |token: Token, value: Color32| syntax[token as usize] = value;
        set(Token::Keyword, custom(0xFF7C4DFF, bright, deep));
        set(Token::Type, custom(0xFF00897B, bright, 36));
        set(Token::Function, custom(0xFFF9A825, 84, 36));
        set(Token::String, custom(0xFFE65100, 78, deep));
        set(Token::Number, custom(0xFF1E88E5, bright, deep));
        set(Token::Comment, c.outline);
        set(Token::Constant, custom(0xFFAD1457, bright, deep));
        set(Token::Property, custom(0xFF5C6BC0, 84, 36));
        set(Token::Parameter, c.on_surface_variant);
        set(Token::Variable, c.on_surface);
        set(Token::Operator, c.on_surface_variant);
        set(Token::Punctuation, c.on_surface_variant);
        set(Token::Attribute, custom(0xFF00ACC1, bright, 36));
        set(Token::Tag, custom(0xFF7C4DFF, bright, deep));
        set(Token::Namespace, c.on_surface_variant);
        set(Token::Struct, custom(0xFF2E7D32, bright, 36));
        set(Token::Interface, custom(0xFF00838F, 80, 36));
        set(Token::Enum, custom(0xFF558B2F, bright, 36));
        set(Token::TypeParameter, custom(0xFF00897B, 84, 32));
        set(Token::Field, custom(0xFF3949AB, 80, 36));
        set(Token::Event, custom(0xFFC2185B, bright, deep));
        set(Token::ExtensionMethod, custom(0xFFF57F17, 80, 34));

        Self { preset: ThemePreset::Material, dark, seed, c, syntax, editor_font_size: 13.5 }
    }

    pub fn syntax(&self, token: Token) -> Color32 {
        self.syntax[token as usize]
    }

    /// A role colour at a given opacity (state layers, scrims, selection).
    pub fn alpha(color: Color32, opacity: f32) -> Color32 {
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (opacity * 255.0).round() as u8)
    }

    pub fn hover(&self) -> Color32 {
        Self::alpha(self.c.on_surface, 0.08)
    }

    pub fn pressed(&self) -> Color32 {
        Self::alpha(self.c.on_surface, 0.12)
    }

    pub fn severity(&self, severity: crate::core::build::Severity) -> Color32 {
        use crate::core::build::Severity::*;
        match severity {
            Error => self.c.error,
            Warning => self.c.warning,
            Info => self.c.info,
            Hint => self.c.outline,
        }
    }

    /// Pushes the scheme into egui's own widgets (text fields, scroll bars, menus).
    pub fn apply(&self, ctx: &egui::Context) {
        let c = &self.c;
        let mut visuals = if self.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        visuals.panel_fill = c.surface;
        visuals.window_fill = c.surface_container_high;
        visuals.extreme_bg_color = c.surface_container_lowest;
        visuals.faint_bg_color = c.surface_container_low;
        visuals.hyperlink_color = c.primary;
        visuals.error_fg_color = c.error;
        visuals.warn_fg_color = c.warning;
        visuals.override_text_color = None;
        visuals.selection.bg_fill = Self::alpha(c.primary, if self.dark { 0.35 } else { 0.25 });
        visuals.selection.stroke = egui::Stroke::new(1.0, c.primary);
        visuals.window_stroke = egui::Stroke::new(1.0, c.outline_variant);
        visuals.window_corner_radius = egui::CornerRadius::same(16);
        visuals.menu_corner_radius = egui::CornerRadius::same(12);
        visuals.text_cursor.stroke = egui::Stroke::new(2.0, c.primary);

        let widgets = &mut visuals.widgets;
        let radius = egui::CornerRadius::same(8);
        widgets.noninteractive.bg_fill = c.surface;
        widgets.noninteractive.weak_bg_fill = c.surface;
        widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, c.outline_variant);
        widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, c.on_surface);
        widgets.noninteractive.corner_radius = radius;
        widgets.inactive.bg_fill = c.surface_container_highest;
        widgets.inactive.weak_bg_fill = c.surface_container_high;
        widgets.inactive.bg_stroke = egui::Stroke::NONE;
        widgets.inactive.fg_stroke = egui::Stroke::new(1.0, c.on_surface_variant);
        widgets.inactive.corner_radius = radius;
        widgets.hovered.bg_fill = c.surface_container_highest;
        widgets.hovered.weak_bg_fill = c.surface_container_highest;
        widgets.hovered.bg_stroke = egui::Stroke::new(1.0, c.outline);
        widgets.hovered.fg_stroke = egui::Stroke::new(1.0, c.on_surface);
        widgets.hovered.corner_radius = radius;
        widgets.active.bg_fill = c.secondary_container;
        widgets.active.weak_bg_fill = c.secondary_container;
        widgets.active.bg_stroke = egui::Stroke::new(1.0, c.primary);
        widgets.active.fg_stroke = egui::Stroke::new(1.0, c.on_secondary_container);
        widgets.active.corner_radius = radius;
        widgets.open.bg_fill = c.surface_container_highest;
        widgets.open.weak_bg_fill = c.surface_container_highest;
        widgets.open.fg_stroke = egui::Stroke::new(1.0, c.on_surface);
        widgets.open.corner_radius = radius;

        // Text rendering: hinting, glyphs on whole pixels, contrast (Settings > Appearance).
        let rendering = crate::core::textrender::current();
        visuals.text_options.font_hinting = rendering.hinting != crate::core::textrender::Hinting::None;
        visuals.text_options.subpixel_binning = rendering.subpixel;
        let gamma = crate::core::textrender::gamma(rendering.contrast, self.dark);
        visuals.text_options.color_transfer_function = if rendering.contrast == 50 {
            if self.dark { egui::epaint::FontColorTransferFunction::DARK_MODE_DEFAULT } else { egui::epaint::FontColorTransferFunction::LIGHT_MODE_DEFAULT }
        } else {
            egui::epaint::FontColorTransferFunction::Gamma(gamma)
        };
        // egui keeps a style per theme and follows the system's theme by default: at startup it
        // could switch to the other style (egui's own colours: menus and buttons of the top bar
        // in the wrong theme until the theme was toggled). Both styles get the scheme, and the
        // theme no longer follows the system.
        ctx.set_theme(if self.dark { egui::Theme::Dark } else { egui::Theme::Light });
        ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
        ctx.set_visuals_of(egui::Theme::Light, visuals);
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(12.0, 6.0);
            style.spacing.menu_margin = egui::Margin::same(6);
            style.spacing.scroll.bar_width = 8.0;
            style.spacing.scroll.floating = true;
            style.spacing.interact_size.y = 28.0;
            style.interaction.selectable_labels = false;
            style.text_styles = [
                (egui::TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
                (egui::TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
                (egui::TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
                (egui::TextStyle::Heading, FontId::new(22.0, FontFamily::Proportional)),
                (egui::TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
            ]
            .into();
        });
    }
}

pub fn medium() -> FontFamily {
    FontFamily::Name("medium".into())
}

pub fn icon_family() -> FontFamily {
    FontFamily::Name("icons".into())
}

pub fn mono_bold() -> FontFamily {
    FontFamily::Name("mono-bold".into())
}

/// Registers the fonts: Roboto for the UI and JetBrains Mono for code (or the fonts the user
/// picked, already validated), plus Material Symbols for icons.
/// The application logo (also the window icon; the Windows executable embeds the .ico).
pub const LOGO_PNG: &[u8] = include_bytes!("../../assets/icon/nextide-256.png");

/// The logo as a texture, decoded once.
pub fn logo_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::unique("nextide-logo");
    if let Some(texture) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(texture);
    }
    let image = image::load_from_memory_with_format(LOGO_PNG, image::ImageFormat::Png).ok()?.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    // Mipmaps: drawn at 34 points from 256 pixels, it must not shimmer.
    let options = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
    let texture = ctx.load_texture("nextide-logo", color, options);
    ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
    Some(texture)
}

pub fn install_fonts(ctx: &egui::Context, ui_font: Option<Vec<u8>>, code_font: Option<Vec<u8>>) {
    let mut fonts = egui::FontDefinitions::default();
    let mut add_static = |name: &str, bytes: &'static [u8]| {
        fonts.font_data.insert(name.to_string(), Arc::new(egui::FontData::from_static(bytes)));
    };
    add_static("roboto", include_bytes!("../../assets/fonts/Roboto-Regular.ttf"));
    add_static("roboto-medium", include_bytes!("../../assets/fonts/Roboto-Medium.ttf"));
    add_static("jetbrains-mono", include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf"));
    add_static("jetbrains-mono-bold", include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf"));
    add_static("material-symbols", include_bytes!("../../assets/fonts/MaterialSymbolsRounded.ttf"));
    let custom_ui = ui_font.is_some();
    let custom_code = code_font.is_some();
    if let Some(bytes) = ui_font {
        fonts.font_data.insert("custom-ui".into(), Arc::new(egui::FontData::from_owned(bytes)));
    }
    if let Some(bytes) = code_font {
        fonts.font_data.insert("custom-code".into(), Arc::new(egui::FontData::from_owned(bytes)));
    }

    // The bundled fonts stay as fallbacks so that no glyph goes missing.
    let fallback: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let chain = |first: &[&str]| first.iter().map(|s| s.to_string()).chain(fallback.iter().cloned()).collect::<Vec<_>>();
    let (regular, medium_face): (&[&str], &[&str]) = if custom_ui { (&["custom-ui", "roboto"], &["custom-ui", "roboto-medium"]) } else { (&["roboto"], &["roboto-medium"]) };
    let (code, code_bold): (&[&str], &[&str]) = if custom_code { (&["custom-code", "jetbrains-mono"], &["custom-code", "jetbrains-mono-bold"]) } else { (&["jetbrains-mono"], &["jetbrains-mono-bold"]) };
    fonts.families.insert(FontFamily::Proportional, chain(regular));
    fonts.families.insert(medium(), chain(medium_face));
    fonts.families.insert(FontFamily::Monospace, chain(code));
    fonts.families.insert(mono_bold(), chain(code_bold));
    fonts.families.insert(icon_family(), vec!["material-symbols".to_string()]);

    // Grid fitting of the text faces (the icons keep egui's default).
    use crate::core::textrender::Hinting;
    let rendering = crate::core::textrender::current();
    // Normal (ClearType-like) also fits horizontally, advances included, as GDI does.
    let smooth = |light: bool| egui::epaint::text::HintingTarget::Smooth(egui::epaint::text::SmoothHinting { light, symmetric_rendering: light, preserve_linear_metrics: light });
    let (hinting, target) = match rendering.hinting {
        Hinting::None => (Some(false), egui::epaint::text::HintingTarget::default()),
        Hinting::Light => (Some(true), smooth(true)),
        Hinting::Normal => (Some(true), smooth(false)),
        Hinting::Mono => (Some(true), egui::epaint::text::HintingTarget::Mono),
    };
    for (name, data) in fonts.font_data.iter_mut() {
        if name != "material-symbols" && !name.starts_with("emoji") && !name.contains("Emoji") {
            let mut tweaked = (**data).clone();
            tweaked.tweak.hinting = hinting;
            tweaked.tweak.hinting_target = target;
            *data = Arc::new(tweaked);
        }
    }
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f32 {
        let channel = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    /// The system's theme known after the scheme was applied (Windows in light mode, NextIDE
    /// in dark) must not bring egui's own colours back.
    #[test]
    fn scheme_survives_the_system_theme() {
        for (dark, system) in [(true, egui::Theme::Light), (false, egui::Theme::Dark)] {
            let ctx = egui::Context::default();
            let theme = Theme::new(Color32::from_rgb(0x67, 0x50, 0xa4), dark);
            theme.apply(&ctx);
            // The window reports the system's theme with its first frame.
            let mut output = ctx.run_ui(egui::RawInput { system_theme: Some(system), ..Default::default() }, |_| {});
            output.textures_delta.clear();
            let style = ctx.global_style();
            assert_eq!(style.visuals.panel_fill, theme.c.surface);
            assert_eq!(style.visuals.widgets.inactive.weak_bg_fill, theme.c.surface_container_high);
            assert_eq!(style.visuals.dark_mode, dark);
        }
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (hi, lo) = if luminance(a) > luminance(b) { (luminance(a), luminance(b)) } else { (luminance(b), luminance(a)) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn every_scheme_keeps_text_readable() {
        for (name, hex) in SEED_PRESETS {
            for dark in [true, false] {
                let theme = Theme::new(parse_hex(hex).unwrap(), dark);
                let c = &theme.c;
                let pairs = [
                    ("on_surface/surface", c.on_surface, c.surface),
                    ("on_surface_variant/surface_container", c.on_surface_variant, c.surface_container),
                    ("on_primary/primary", c.on_primary, c.primary),
                    ("on_primary_container/primary_container", c.on_primary_container, c.primary_container),
                    ("on_secondary_container/secondary_container", c.on_secondary_container, c.secondary_container),
                    ("on_error/error", c.on_error, c.error),
                    ("inverse_on_surface/inverse_surface", c.inverse_on_surface, c.inverse_surface),
                ];
                for (pair, fg, bg) in pairs {
                    assert!(contrast(fg, bg) >= 4.5, "{name} dark={dark} {pair}: {:.2}", contrast(fg, bg));
                }
                // Code must stay readable on the editor background.
                for token in [Token::Keyword, Token::Type, Token::Function, Token::String, Token::Number, Token::Property, Token::Constant, Token::Struct, Token::Interface, Token::Enum, Token::TypeParameter, Token::Field, Token::Event, Token::ExtensionMethod] {
                    assert!(contrast(theme.syntax(token), c.surface) >= 4.0, "{name} dark={dark} {token:?}: {:.2}", contrast(theme.syntax(token), c.surface));
                }
                assert!(contrast(theme.syntax(Token::Comment), c.surface) >= 3.0);
            }
        }
    }

    #[test]
    fn editor_inspired_presets_are_readable_and_distinct() {
        let seed = parse_hex(DEFAULT_SEED).unwrap();
        let mut backgrounds = Vec::new();
        for preset in ThemePreset::ALL {
            for dark in [true, false] {
                let theme = Theme::with_preset(preset, seed, dark);
                assert_eq!((theme.preset, theme.dark), (preset, dark));
                let c = &theme.c;
                let pairs = [
                    ("on_surface/surface", c.on_surface, c.surface),
                    ("on_surface/surface_container_low", c.on_surface, c.surface_container_low),
                    ("on_surface_variant/surface_container", c.on_surface_variant, c.surface_container),
                    ("primary/surface", c.primary, c.surface),
                    ("on_primary/primary", c.on_primary, c.primary),
                    ("on_primary_container/primary_container", c.on_primary_container, c.primary_container),
                    ("on_secondary_container/secondary_container", c.on_secondary_container, c.secondary_container),
                    ("on_error/error", c.on_error, c.error),
                    ("on_error_container/error_container", c.on_error_container, c.error_container),
                    ("inverse_primary/inverse_surface", c.inverse_primary, c.inverse_surface),
                    ("error/surface", c.error, c.surface),
                    ("warning/surface", c.warning, c.surface),
                ];
                for (pair, fg, bg) in pairs {
                    assert!(contrast(fg, bg) >= 4.2, "{preset:?} dark={dark} {pair}: {:.2}", contrast(fg, bg));
                }
                assert!(contrast(c.outline, c.surface) >= 3.0, "{preset:?} dark={dark} outline");
                for token in [Token::Keyword, Token::Type, Token::Function, Token::String, Token::Number, Token::Comment, Token::Property, Token::Variable, Token::Struct, Token::Interface, Token::Enum, Token::TypeParameter, Token::Field, Token::Event, Token::ExtensionMethod] {
                    assert!(contrast(theme.syntax(token), c.surface) >= 3.4, "{preset:?} dark={dark} {token:?}: {:.2}", contrast(theme.syntax(token), c.surface));
                }
                backgrounds.push((preset, dark, theme.syntax(Token::Keyword), theme.syntax(Token::String)));
            }
        }
        // The signature colours of each editor are really there.
        let keyword = |preset, dark| backgrounds.iter().find(|b| b.0 == preset && b.1 == dark).unwrap().2;
        assert_eq!(to_hex(keyword(ThemePreset::VsCode, true)), "#569CD6");
        assert_eq!(to_hex(keyword(ThemePreset::Rider, true)), "#6C95EB");
        assert_eq!(to_hex(keyword(ThemePreset::VisualStudio, false)), "#0000FF");
        assert_eq!(ThemePreset::from_id("rider"), ThemePreset::Rider);
        assert_eq!(ThemePreset::from_id("?"), ThemePreset::Material);
    }

    #[test]
    fn schemes_follow_the_m3_tone_mapping() {
        let dark = Theme::new(parse_hex(DEFAULT_SEED).unwrap(), true);
        let light = Theme::new(parse_hex(DEFAULT_SEED).unwrap(), false);
        // Dark surfaces are near black and get lighter with elevation; light ones the reverse.
        let d = [dark.c.surface_container_lowest, dark.c.surface_container_low, dark.c.surface_container, dark.c.surface_container_high, dark.c.surface_container_highest];
        assert!(d.windows(2).all(|w| luminance(w[0]) < luminance(w[1])));
        let l = [light.c.surface_container_lowest, light.c.surface_container_low, light.c.surface_container, light.c.surface_container_high, light.c.surface_container_highest];
        assert!(l.windows(2).all(|w| luminance(w[0]) > luminance(w[1])));
        assert!(luminance(dark.c.surface) < 0.02 && luminance(light.c.surface) > 0.9);
        assert_eq!(to_hex(parse_hex("#0b6bcb").unwrap()), "#0B6BCB");
        assert!(parse_hex("nope").is_none());
    }

    #[test]
    fn plugin_theme_colours_override_the_base_palette() {
        let mut palette = palette_for(ThemePreset::VsCode, true).unwrap();
        let colors: std::collections::BTreeMap<String, String> =
            [("background", "#002B36"), ("keyword", "#859900"), ("extensionMethod", "#B58900"), ("unknown", "#FFFFFF"), ("text", "not a colour")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        apply_theme_colors(&mut palette, &colors);
        assert_eq!((palette.background, palette.syntax[0], palette.syntax[21]), (0x002B36, 0x859900, 0xB58900));
        assert_eq!(palette.text, 0xD4D4D4, "an unreadable value keeps the base colour");
        assert_eq!(ThemePreset::from_id("plugin:none/theme"), ThemePreset::Material, "a theme whose plugin is not loaded");
    }
}
