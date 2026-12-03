//! How text is rasterized: hinting, snapping glyphs to whole pixels and contrast, with a mode
//! that follows the font smoothing of Windows (ClearType by default there).
//!
//! egui draws text in grayscale: the coloured sub-pixels of real ClearType are out of reach,
//! but its look comes from the rest — outlines fitted to the pixel grid, glyphs placed on
//! whole pixels and a contrast curve — which is what these modes set.

use std::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The setting of the operating system (Windows: ClearType, standard or off).
    #[default]
    System,
    /// Crisp, ClearType-like: outlines fitted to the pixel grid, glyphs on whole pixels.
    ClearType,
    /// Soft grayscale, faithful to the font's shapes (macOS-like).
    Grayscale,
    /// Strongest grid fitting: stems one pixel wide, the sharpest text at small sizes.
    Sharp,
    /// The outlines as designed, no hinting.
    Outline,
}

impl Mode {
    pub const ALL: [Mode; 5] = [Mode::System, Mode::ClearType, Mode::Grayscale, Mode::Sharp, Mode::Outline];

    pub fn id(self) -> &'static str {
        match self {
            Mode::System => "system",
            Mode::ClearType => "cleartype",
            Mode::Grayscale => "grayscale",
            Mode::Sharp => "sharp",
            Mode::Outline => "outline",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|m| m.id() == id).unwrap_or_default()
    }

    pub fn title(self) -> &'static str {
        match self {
            Mode::System => "Follow the system",
            Mode::ClearType => "ClearType (crisp)",
            Mode::Grayscale => "Grayscale (smooth)",
            Mode::Sharp => "Pixel sharp",
            Mode::Outline => "No hinting",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Mode::System => "Uses the font smoothing of the system: on Windows ClearType, standard or off, with its ClearType contrast.",
            Mode::ClearType => "Outlines fitted to the pixel grid and glyphs on whole pixels, like ClearType on Windows.",
            Mode::Grayscale => "Light hinting and sub-pixel positioning: smoother, closer to the font's design.",
            Mode::Sharp => "Strongest grid fitting: one-pixel stems, the sharpest result at small sizes.",
            Mode::Outline => "The font's outlines as designed, without any grid fitting.",
        }
    }
}

/// Grid fitting of the outlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hinting {
    None,
    Light,
    Normal,
    Mono,
}

/// What the renderer is told.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rendering {
    pub hinting: Hinting,
    /// Glyphs at fractional horizontal positions (smoother spacing, softer text).
    pub subpixel: bool,
    /// 0–100, 50 = the theme's default curve.
    pub contrast: u8,
}

/// The user's choice: a mode, and a contrast (`None` = automatic).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Settings {
    pub mode: Mode,
    pub contrast: Option<u8>,
}

/// Font smoothing of the system, when it can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemSmoothing {
    Off,
    Standard,
    ClearType { contrast: u32 },
}

impl Settings {
    pub fn resolve(&self) -> Rendering {
        self.resolve_with(system_smoothing())
    }

    pub fn resolve_with(&self, system: Option<SystemSmoothing>) -> Rendering {
        let (mode, system_contrast) = match self.mode {
            Mode::System => match system {
                Some(SystemSmoothing::Off) => (Mode::Sharp, None),
                Some(SystemSmoothing::Standard) => (Mode::Grayscale, None),
                Some(SystemSmoothing::ClearType { contrast }) => (Mode::ClearType, Some(contrast_from_windows(contrast))),
                // Other systems: ClearType-like, the crispest on ordinary screens.
                None => (Mode::ClearType, None),
            },
            other => (other, None),
        };
        let (hinting, subpixel, default_contrast) = match mode {
            Mode::ClearType | Mode::System => (Hinting::Normal, false, 55),
            Mode::Grayscale => (Hinting::Light, true, 50),
            Mode::Sharp => (Hinting::Mono, false, 65),
            Mode::Outline => (Hinting::None, true, 50),
        };
        Rendering { hinting, subpixel, contrast: self.contrast.or(system_contrast).unwrap_or(default_contrast).min(100) }
    }
}

/// Windows' ClearType contrast (1000–2200, 1200 by default) on the 0–100 scale.
pub fn contrast_from_windows(value: u32) -> u8 {
    (55.0 + (value as f32 - 1200.0) / 1000.0 * 45.0).round().clamp(0.0, 100.0) as u8
}

/// Exponent applied to the glyph coverage (`alpha = coverage ^ gamma`): below 1 thickens and
/// darkens text, above 1 thins it. Light text on a dark background needs a lower exponent
/// for the same perceived weight.
pub fn gamma(contrast: u8, dark: bool) -> f32 {
    let base = if dark { 0.5 } else { 1.0 };
    base * 2f32.powf((50.0 - contrast as f32) / 50.0)
}

static CURRENT: RwLock<Option<Rendering>> = RwLock::new(None);

/// The rendering in use (set at start-up and from the settings).
pub fn current() -> Rendering {
    CURRENT.read().ok().and_then(|r| *r).unwrap_or_else(|| Settings::default().resolve())
}

pub fn set(rendering: Rendering) {
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(rendering);
    }
}

#[cfg(windows)]
pub fn system_smoothing() -> Option<SystemSmoothing> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETFONTSMOOTHING, SPI_GETFONTSMOOTHINGCONTRAST, SPI_GETFONTSMOOTHINGTYPE, SystemParametersInfoW};
    const FE_FONTSMOOTHINGCLEARTYPE: u32 = 2;
    let query = |action| {
        let mut value: u32 = 0;
        // SAFETY: these actions write one UINT / BOOL into `value`.
        let ok = unsafe { SystemParametersInfoW(action, 0, (&mut value as *mut u32).cast(), 0) };
        (ok != 0).then_some(value)
    };
    let enabled = query(SPI_GETFONTSMOOTHING)?;
    if enabled == 0 {
        return Some(SystemSmoothing::Off);
    }
    Some(match query(SPI_GETFONTSMOOTHINGTYPE) {
        Some(FE_FONTSMOOTHINGCLEARTYPE) => SystemSmoothing::ClearType { contrast: query(SPI_GETFONTSMOOTHINGCONTRAST).unwrap_or(1200) },
        _ => SystemSmoothing::Standard,
    })
}

#[cfg(not(windows))]
pub fn system_smoothing() -> Option<SystemSmoothing> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_system() {
        let system = Settings::default();
        // Windows' defaults: ClearType at contrast 1200.
        let clear = system.resolve_with(Some(SystemSmoothing::ClearType { contrast: 1200 }));
        assert_eq!((clear.hinting, clear.subpixel, clear.contrast), (Hinting::Normal, false, 55));
        assert_eq!(system.resolve_with(Some(SystemSmoothing::ClearType { contrast: 2200 })).contrast, 100);
        assert_eq!(system.resolve_with(Some(SystemSmoothing::Standard)).hinting, Hinting::Light);
        assert_eq!(system.resolve_with(Some(SystemSmoothing::Off)).hinting, Hinting::Mono);
        assert_eq!(system.resolve_with(None).hinting, Hinting::Normal);
        // An explicit contrast wins over the system's.
        let fixed = Settings { mode: Mode::System, contrast: Some(20) };
        assert_eq!(fixed.resolve_with(Some(SystemSmoothing::ClearType { contrast: 2200 })).contrast, 20);
        let outline = Settings { mode: Mode::Outline, contrast: None }.resolve_with(None);
        assert_eq!((outline.hinting, outline.subpixel), (Hinting::None, true));
        for mode in Mode::ALL {
            assert_eq!(Mode::from_id(mode.id()), mode);
        }
        // More contrast: a lower exponent; dark themes start lower.
        assert!(gamma(80, true) < gamma(50, true) && gamma(50, true) < gamma(50, false));
        assert!((gamma(50, false) - 1.0).abs() < 1e-6);
    }
}
