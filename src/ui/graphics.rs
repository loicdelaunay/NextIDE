//! The graphics card NextIDE draws its window with (Settings > Advanced): automatic (the
//! dedicated card when there are two, as before), power saving (the integrated card), high
//! performance, or one of the cards found. Read before the window is created: a change takes
//! effect at the next start. A start that fails with the card chosen goes back to automatic.
//! Also how often the window is drawn: VSync (one image per refresh of the screen it is on, the
//! default), no VSync, or a limit of images per second; with the measured rate.

use super::app::App;
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::db::{Database, keys};
use crate::core::i18n::{tr, trf};
use crate::core::paths::WorkspacePaths;
use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
use eframe::wgpu;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Set in the environment of the start that follows a failed one: it does not try again.
const FALLBACK_ENV: &str = "NEXTIDE_GPU_FALLBACK";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GpuChoice {
    #[default]
    Auto,
    LowPower,
    HighPerformance,
    /// A card by its name.
    Adapter(String),
}

impl GpuChoice {
    pub fn id(&self) -> String {
        match self {
            GpuChoice::Auto => "auto".into(),
            GpuChoice::LowPower => "low-power".into(),
            GpuChoice::HighPerformance => "high-performance".into(),
            GpuChoice::Adapter(name) => format!("adapter:{name}"),
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "low-power" => GpuChoice::LowPower,
            "high-performance" => GpuChoice::HighPerformance,
            _ => match id.strip_prefix("adapter:") {
                Some(name) if !name.is_empty() => GpuChoice::Adapter(name.to_string()),
                _ => GpuChoice::Auto,
            },
        }
    }

    fn title(&self) -> String {
        match self {
            GpuChoice::Auto => tr("Automatic").to_string(),
            GpuChoice::LowPower => tr("Power saving (integrated graphics)").to_string(),
            GpuChoice::HighPerformance => tr("High performance (dedicated graphics)").to_string(),
            GpuChoice::Adapter(name) => name.clone(),
        }
    }
}

/// A graphics card as wgpu reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub name: String,
    /// Dedicated, integrated, virtual, software…
    pub kind: &'static str,
    /// Vulkan, DirectX 12, Metal, OpenGL.
    pub api: &'static str,
}

impl Card {
    fn from_info(info: &wgpu::AdapterInfo) -> Self {
        let kind = match info.device_type {
            wgpu::DeviceType::DiscreteGpu => "dedicated",
            wgpu::DeviceType::IntegratedGpu => "integrated",
            wgpu::DeviceType::VirtualGpu => "virtual",
            wgpu::DeviceType::Cpu => "software",
            wgpu::DeviceType::Other => "other",
        };
        let api = match info.backend {
            wgpu::Backend::Vulkan => "Vulkan",
            wgpu::Backend::Dx12 => "DirectX 12",
            wgpu::Backend::Metal => "Metal",
            wgpu::Backend::Gl => "OpenGL",
            _ => "other",
        };
        Card { name: info.name.clone(), kind, api }
    }
}

/// How often the window is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameRate {
    /// Each image waits for the screen: as many as its refresh rate, without tearing.
    #[default]
    Vsync,
    /// As many as the computer can draw.
    Unlimited,
    /// At most this many a second (with VSync).
    Cap(u32),
}

impl FrameRate {
    pub const CAPS: [u32; 6] = [30, 60, 90, 120, 144, 240];

    pub fn id(self) -> String {
        match self {
            FrameRate::Vsync => "vsync".into(),
            FrameRate::Unlimited => "unlimited".into(),
            FrameRate::Cap(n) => n.to_string(),
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "unlimited" => FrameRate::Unlimited,
            other => other.parse::<u32>().ok().filter(|n| (10..=1000).contains(n)).map(FrameRate::Cap).unwrap_or_default(),
        }
    }

    fn title(self) -> String {
        match self {
            FrameRate::Vsync => tr("VSync: the refresh rate of the screen").to_string(),
            FrameRate::Unlimited => tr("No VSync: as many as possible").to_string(),
            FrameRate::Cap(n) => trf("At most {0} images per second", &[&n.to_string()]),
        }
    }

    /// What the graphics card is asked for (fixed when the window is created).
    pub fn present_mode(self) -> wgpu::PresentMode {
        match self {
            FrameRate::Unlimited => wgpu::PresentMode::AutoNoVsync,
            _ => wgpu::PresentMode::AutoVsync,
        }
    }
}

/// What the settings show: the choice NextIDE started with, the card it draws with, the cards
/// found, and the rate the window is drawn at.
#[derive(Default)]
pub struct Graphics {
    pub at_start: GpuChoice,
    pub current: Option<Card>,
    pub cards: Vec<Card>,
    /// The window is drawn with OpenGL (`NEXTIDE_RENDERER=glow`): the system picks the card.
    pub opengl: bool,
    /// The rate NextIDE started with (VSync or not is fixed at the start).
    pub frames_at_start: FrameRate,
    /// The rate chosen now (a limit applies at once).
    pub frames: FrameRate,
    /// When the last frames started (the last second): the measured rate.
    frame_times: VecDeque<f64>,
    /// When the previous frame ended (the limit of images per second).
    last_frame: Option<Instant>,
    /// Processor time of a frame, smoothed (milliseconds).
    cpu_ms: f32,
    /// How long the previous frame waited for the limit (seconds): not processor time.
    slept: f32,
}

/// The rate saved in the settings, read before the window exists.
pub fn saved_frame_rate(paths: &WorkspacePaths) -> FrameRate {
    if !paths.database.exists() {
        return FrameRate::Vsync;
    }
    Database::open(&paths.database).ok().and_then(|db| db.setting(keys::RENDER_FRAMES)).map(|id| FrameRate::from_id(&id)).unwrap_or_default()
}

/// The refresh rate of the screen a window is on (Windows), in hertz.
pub fn screen_refresh(window: isize) -> Option<u32> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow};
        if window == 0 {
            return None;
        }
        // SAFETY: plain structures filled by the system for a valid window handle.
        unsafe {
            let monitor = MonitorFromWindow(window as _, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut _) == 0 {
                return None;
            }
            let mut mode: DEVMODEW = std::mem::zeroed();
            mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
                return None;
            }
            (mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// The choice saved in the settings, read before the window exists.
pub fn saved_choice(paths: &WorkspacePaths) -> GpuChoice {
    if std::env::var_os(FALLBACK_ENV).is_some() || !paths.database.exists() {
        return GpuChoice::Auto;
    }
    Database::open(&paths.database).ok().and_then(|db| db.setting(keys::RENDER_GPU)).map(|id| GpuChoice::from_id(&id)).unwrap_or_default()
}

/// The wgpu configuration for a choice of card (automatic leaves eframe's) and of rate.
pub fn configure(config: &mut WgpuConfiguration, choice: &GpuChoice, frames: FrameRate) {
    config.surface.present_mode = frames.present_mode();
    let WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup else { return };
    match choice {
        GpuChoice::Auto => {}
        GpuChoice::LowPower => setup.power_preference = wgpu::PowerPreference::LowPower,
        GpuChoice::HighPerformance => setup.power_preference = wgpu::PowerPreference::HighPerformance,
        GpuChoice::Adapter(name) => {
            let name = name.clone();
            setup.native_adapter_selector = Some(Arc::new(move |adapters: &[wgpu::Adapter], surface: Option<&wgpu::Surface<'_>>| {
                let usable: Vec<&wgpu::Adapter> = adapters.iter().filter(|a| surface.is_none_or(|s| a.is_surface_supported(s))).collect();
                let infos: Vec<wgpu::AdapterInfo> = usable.iter().map(|a| a.get_info()).collect();
                pick(&infos, &name).map(|index| usable[index].clone()).ok_or_else(|| "No graphics card can draw NextIDE's window.".to_string())
            }));
        }
    }
}

/// The card named `name` (with the API wgpu prefers for it); when it is gone, the one
/// automatic would take: dedicated, then integrated, then the others.
fn pick(infos: &[wgpu::AdapterInfo], name: &str) -> Option<usize> {
    let api = |info: &wgpu::AdapterInfo| match info.backend {
        wgpu::Backend::Vulkan | wgpu::Backend::Metal => 0,
        wgpu::Backend::Dx12 => 1,
        wgpu::Backend::Gl => 2,
        _ => 3,
    };
    let kind = |info: &wgpu::AdapterInfo| match info.device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    };
    let named = infos.iter().enumerate().filter(|(_, i)| i.name == name).min_by_key(|(_, i)| api(i));
    named.or_else(|| infos.iter().enumerate().min_by_key(|(_, i)| (kind(i), api(i)))).map(|(index, _)| index)
}

/// NextIDE could not start with the card chosen: back to automatic, and started again (once).
/// True when a new start was launched.
pub fn recover_failed_start(paths: &WorkspacePaths, choice: &GpuChoice) -> bool {
    if *choice == GpuChoice::Auto || std::env::var_os(FALLBACK_ENV).is_some() {
        return false;
    }
    if let Ok(db) = Database::open(&paths.database) {
        db.set_setting(keys::RENDER_GPU, "auto");
    }
    let Ok(executable) = std::env::current_exe() else { return false };
    std::process::Command::new(executable).args(std::env::args_os().skip(1)).env(FALLBACK_ENV, "1").spawn().is_ok()
}

impl App {
    /// The card the window is drawn with and the cards found, from the window's creation.
    pub fn read_graphics(&mut self, creation: &eframe::CreationContext<'_>) {
        let at_start = GpuChoice::from_id(&self.db.setting_or(keys::RENDER_GPU, "auto"));
        let frames = FrameRate::from_id(&self.db.setting_or(keys::RENDER_FRAMES, "vsync"));
        let mut graphics = Graphics { at_start, opengl: creation.wgpu_render_state.is_none(), frames_at_start: frames, frames, ..Default::default() };
        if let Some(state) = &creation.wgpu_render_state {
            graphics.current = Some(Card::from_info(&state.adapter.get_info()));
            for adapter in &state.available_adapters {
                let card = Card::from_info(&adapter.get_info());
                if !graphics.cards.iter().any(|c| c.name == card.name) {
                    graphics.cards.push(card);
                }
            }
        }
        self.graphics = graphics;
    }

    /// Once a frame: the measured rate, and the limit of images per second (the frame waits
    /// when it comes sooner).
    pub(super) fn note_frame(&mut self, frame: &eframe::Frame) {
        let now = self.ctx.input(|i| i.time);
        let graphics = &mut self.graphics;
        graphics.frame_times.push_back(now);
        while graphics.frame_times.front().is_some_and(|t| now - t > 1.0) {
            graphics.frame_times.pop_front();
        }
        // The time eframe gives is the previous frame's, its wait for the limit included.
        if let Some(cpu) = frame.info().cpu_usage {
            let ms = (cpu - graphics.slept).max(0.0) * 1000.0;
            graphics.cpu_ms = if graphics.cpu_ms == 0.0 { ms } else { graphics.cpu_ms * 0.9 + ms * 0.1 };
        }
        graphics.slept = 0.0;
        if let FrameRate::Cap(n) = graphics.frames {
            let interval = Duration::from_secs_f64(1.0 / n as f64);
            if let Some(elapsed) = graphics.last_frame.map(|last| last.elapsed()).filter(|e| *e < interval) {
                std::thread::sleep(interval - elapsed);
                graphics.slept = (interval - elapsed).as_secs_f32();
            }
        }
        graphics.last_frame = Some(Instant::now());
    }

    /// Settings > Advanced.
    pub(super) fn advanced_settings(&mut self, ui: &mut egui::Ui, th: &Theme) {
        let c = th.c;
        ui.add_space(6.0);
        widgets::text(ui, "GRAPHICS", widgets::label_small(), c.primary);
        let saved = GpuChoice::from_id(&self.db.setting_or(keys::RENDER_GPU, "auto"));
        let mut chosen = saved.clone();
        let kind_title = |kind: &str| match kind {
            "dedicated" => tr("dedicated"),
            "integrated" => tr("integrated"),
            "virtual" => tr("virtual"),
            "software" => tr("software, no graphics card"),
            _ => tr("other"),
        };
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(270.0);
                widgets::text(ui, "Graphics card", widgets::label(), c.on_surface);
                ui.add(egui::Label::new(egui::RichText::new(tr("The card NextIDE draws its window with. Automatic takes the dedicated card when there are two; power saving keeps a laptop's battery longer.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!self.graphics.opengl, |ui| {
                    egui::ComboBox::from_id_salt("graphics-card").width(300.0).selected_text(egui::RichText::new(chosen.title()).font(widgets::body())).show_ui(ui, |ui| {
                        for option in [GpuChoice::Auto, GpuChoice::LowPower, GpuChoice::HighPerformance] {
                            if ui.selectable_label(chosen == option, option.title()).clicked() {
                                chosen = option;
                            }
                        }
                        if !self.graphics.cards.is_empty() {
                            ui.separator();
                        }
                        for card in &self.graphics.cards {
                            let option = GpuChoice::Adapter(card.name.clone());
                            let label = format!("{} — {}", card.name, kind_title(card.kind));
                            if ui.selectable_label(chosen == option, label).clicked() {
                                chosen = option;
                            }
                        }
                    });
                });
            });
        });
        if chosen != saved {
            self.db.set_setting(keys::RENDER_GPU, &chosen.id());
        }
        // What is in use, and whether a restart is due.
        let mut lines = Vec::new();
        if self.graphics.opengl {
            lines.push(tr("Drawn with OpenGL (NEXTIDE_RENDERER): the system chooses the card.").to_string());
        } else if let Some(card) = &self.graphics.current {
            lines.push(trf("In use: {0} ({1}, {2})", &[&card.name, &kind_title(card.kind), card.api]));
        }
        if let GpuChoice::Adapter(name) = &chosen {
            if !self.graphics.cards.iter().any(|c| c.name == *name) && !self.graphics.cards.is_empty() {
                lines.push(trf("{0} is not found: the automatic choice is used.", &[name]));
            }
        }
        for line in lines {
            ui.add(egui::Label::new(egui::RichText::new(line).font(widgets::small()).color(c.outline)).wrap());
        }
        // How often the window is drawn.
        ui.add_space(16.0);
        widgets::text(ui, "FRAME RATE", widgets::label_small(), c.primary);
        let mut frames = self.graphics.frames;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(270.0);
                widgets::text(ui, "Images per second", widgets::label(), c.on_surface);
                ui.add(egui::Label::new(egui::RichText::new(tr("VSync draws one image per refresh of the screen NextIDE is on (60, 120, 144 Hz…), without tearing. Without it, as many as the computer can, for more power. A limit saves a laptop's battery.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::ComboBox::from_id_salt("frame-rate").width(300.0).selected_text(egui::RichText::new(frames.title()).font(widgets::body())).show_ui(ui, |ui| {
                    for option in [FrameRate::Vsync, FrameRate::Unlimited] {
                        if ui.selectable_label(frames == option, option.title()).clicked() {
                            frames = option;
                        }
                    }
                    ui.separator();
                    for n in FrameRate::CAPS {
                        let option = FrameRate::Cap(n);
                        if ui.selectable_label(frames == option, option.title()).clicked() {
                            frames = option;
                        }
                    }
                });
            });
        });
        if frames != self.graphics.frames {
            self.graphics.frames = frames;
            self.db.set_setting(keys::RENDER_FRAMES, &frames.id());
        }
        // Measured while this page is open: it is drawn continuously.
        ui.ctx().request_repaint();
        let mut parts = Vec::new();
        if let Some(hz) = screen_refresh(self.background.window.load(std::sync::atomic::Ordering::Relaxed)) {
            parts.push(trf("Screen: {0} Hz", &[&hz.to_string()]));
        }
        if self.graphics.frame_times.len() > 5 {
            parts.push(trf("measured: {0} images per second", &[&self.graphics.frame_times.len().to_string()]));
        }
        if self.graphics.cpu_ms > 0.0 {
            parts.push(trf("{0} ms of processor per image", &[&format!("{:.1}", self.graphics.cpu_ms)]));
        }
        if !parts.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(parts.join(" · ")).font(widgets::small()).color(c.outline)).wrap());
        }
        let restart = (chosen != self.graphics.at_start || frames.present_mode() != self.graphics.frames_at_start.present_mode()) && !self.graphics.opengl;
        if restart {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(icons::INFO).font(widgets::icon_font(16.0)).color(c.primary));
                widgets::text(ui, "Takes effect when NextIDE restarts.", widgets::small(), c.on_surface_variant);
                if widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::RESTART_ALT), "Restart now").clicked() {
                    self.relaunch(|executable| std::process::Command::new(executable).spawn().map(|_| ()).map_err(|e| trf("NextIDE could not restart: {0}", &[&e.to_string()])));
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, device_type: wgpu::DeviceType, backend: wgpu::Backend) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo { name: name.into(), ..wgpu::AdapterInfo::new(device_type, backend) }
    }

    #[test]
    fn the_frame_rate_is_saved_by_id() {
        for rate in [FrameRate::Vsync, FrameRate::Unlimited, FrameRate::Cap(60), FrameRate::Cap(144)] {
            assert_eq!(FrameRate::from_id(&rate.id()), rate);
        }
        assert_eq!(FrameRate::from_id(""), FrameRate::Vsync, "VSync by default");
        assert_eq!(FrameRate::from_id("3"), FrameRate::Vsync, "a limit too low is not taken");
        assert_eq!(FrameRate::Cap(60).present_mode(), wgpu::PresentMode::AutoVsync, "a limit keeps VSync");
        assert_eq!(FrameRate::Unlimited.present_mode(), wgpu::PresentMode::AutoNoVsync);
    }

    #[test]
    fn choices_are_saved_by_id() {
        for choice in [GpuChoice::Auto, GpuChoice::LowPower, GpuChoice::HighPerformance, GpuChoice::Adapter("NVIDIA GeForce RTX 4070".into())] {
            assert_eq!(GpuChoice::from_id(&choice.id()), choice);
        }
        assert_eq!(GpuChoice::from_id("adapter:"), GpuChoice::Auto);
        assert_eq!(GpuChoice::from_id("nonsense"), GpuChoice::Auto);
    }

    #[test]
    fn the_card_named_is_picked_else_the_automatic_one() {
        let cards = [
            info("Intel(R) UHD Graphics 630", wgpu::DeviceType::IntegratedGpu, wgpu::Backend::Dx12),
            info("Intel(R) UHD Graphics 630", wgpu::DeviceType::IntegratedGpu, wgpu::Backend::Vulkan),
            info("NVIDIA GeForce RTX 4070", wgpu::DeviceType::DiscreteGpu, wgpu::Backend::Dx12),
            info("Microsoft Basic Render Driver", wgpu::DeviceType::Cpu, wgpu::Backend::Dx12),
        ];
        assert_eq!(pick(&cards, "Intel(R) UHD Graphics 630"), Some(1), "the integrated card, with Vulkan as wgpu prefers");
        assert_eq!(pick(&cards, "Microsoft Basic Render Driver"), Some(3));
        assert_eq!(pick(&cards, "A card unplugged since"), Some(2), "gone: the dedicated card");
        assert_eq!(pick(&[], "Anything"), None);
    }
}
