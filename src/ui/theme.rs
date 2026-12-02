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
    pub dark: bool,
    pub seed: Color32,
    pub c: Roles,
    syntax: [Color32; 15],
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
        let mut syntax = [c.on_surface; 15];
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

        Self { dark, seed, c, syntax, editor_font_size: 13.5 }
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

        ctx.set_visuals(visuals);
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

/// Registers the bundled fonts: Roboto for the UI, JetBrains Mono for code, Material Symbols for icons.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut add = |name: &str, bytes: &'static [u8]| {
        fonts.font_data.insert(name.to_string(), Arc::new(egui::FontData::from_static(bytes)));
    };
    add("roboto", include_bytes!("../../assets/fonts/Roboto-Regular.ttf"));
    add("roboto-medium", include_bytes!("../../assets/fonts/Roboto-Medium.ttf"));
    add("jetbrains-mono", include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf"));
    add("jetbrains-mono-bold", include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf"));
    add("material-symbols", include_bytes!("../../assets/fonts/MaterialSymbolsRounded.ttf"));

    let fallback: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let with_fallback = |first: &[&str]| first.iter().map(|s| s.to_string()).chain(fallback.iter().cloned()).collect::<Vec<_>>();
    fonts.families.insert(FontFamily::Proportional, with_fallback(&["roboto"]));
    fonts.families.insert(FontFamily::Monospace, with_fallback(&["jetbrains-mono"]));
    fonts.families.insert(medium(), with_fallback(&["roboto-medium"]));
    fonts.families.insert(mono_bold(), with_fallback(&["jetbrains-mono-bold"]));
    fonts.families.insert(icon_family(), vec!["material-symbols".to_string()]);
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
                for token in [Token::Keyword, Token::Type, Token::Function, Token::String, Token::Number, Token::Property, Token::Constant] {
                    assert!(contrast(theme.syntax(token), c.surface) >= 4.0, "{name} dark={dark} {token:?}: {:.2}", contrast(theme.syntax(token), c.surface));
                }
                assert!(contrast(theme.syntax(Token::Comment), c.surface) >= 3.0);
            }
        }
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
}
