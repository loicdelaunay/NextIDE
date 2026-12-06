//! Settings > Network: which certificates HTTPS servers are checked against, and the proxy.
//! Applies to downloads (SDKs, tools, NuGet, updates) and to the AI provider.

use super::app::{App, Msg};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::net::{self, CertMode, NetworkSettings};
use egui::{Align, Layout, Sense, Ui, pos2, vec2};
use std::path::PathBuf;

/// What "Test the connection" reached: (address, result).
#[derive(Default)]
pub struct NetworkState {
    pub testing: bool,
    pub results: Vec<(String, Result<String, String>)>,
    /// Proxy being typed (saved as it changes).
    pub proxy: Option<String>,
}

impl App {
    pub(super) fn network_settings(&self) -> NetworkSettings {
        NetworkSettings {
            certs: CertMode::from_id(&self.db.setting(keys::NET_CERTS).unwrap_or_default()),
            cert_file: self.db.setting(keys::NET_CERT_FILE).filter(|f| !f.is_empty()).map(PathBuf::from),
            proxy: self.db.setting(keys::NET_PROXY).unwrap_or_default(),
        }
    }

    /// Makes every later request (and every started tool) follow the saved settings.
    pub(super) fn apply_network_settings(&self) {
        net::set(self.network_settings());
    }

    fn save_network_settings(&mut self, settings: &NetworkSettings) {
        self.db.set_setting(keys::NET_CERTS, settings.certs.id());
        self.db.set_setting(keys::NET_CERT_FILE, &settings.cert_file.as_ref().map(|f| f.to_string_lossy().to_string()).unwrap_or_default());
        self.db.set_setting(keys::NET_PROXY, &settings.proxy);
        net::set(settings.clone());
        self.network.results.clear();
    }

    fn test_network(&mut self) {
        let mut targets = vec!["https://api.nuget.org/v3/index.json".to_string(), "https://api.github.com/".to_string()];
        if let Some(config) = self.ai_config() {
            if config.base_url.starts_with("https://") {
                targets.push(format!("{}/models", config.base_url.trim_end_matches('/')));
            }
        }
        self.network.testing = true;
        self.network.results.clear();
        self.spawn(move |tx, _| {
            let results = targets.into_iter().map(|url| {
                let result = net::test_connection(&url);
                (url, result)
            });
            let _ = tx.send(Msg::NetworkTested(results.collect()));
        });
    }

    pub(super) fn handle_network_test(&mut self, results: Vec<(String, Result<String, String>)>) {
        self.network.testing = false;
        self.network.results = results;
    }

    pub(super) fn network_settings_page(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let mut settings = self.network_settings();
        let before = settings.clone();

        widgets::text(ui, "HTTPS CERTIFICATES", widgets::label_small(), c.primary);
        ui.add(egui::Label::new(egui::RichText::new(tr("Used for SDK and tool downloads, NuGet, updates and the AI provider. Behind a company proxy or an antivirus that inspects HTTPS, servers are signed by an authority that only this computer knows: that is what \"invalid peer certificate\" means.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
        ui.add_space(6.0);
        for mode in CertMode::ALL {
            let selected = settings.certs == mode;
            let height = 58.0;
            let (rect, response) = widgets::row(ui, th, ("net-mode", mode.id()), height, selected);
            let danger = mode == CertMode::Insecure;
            let glyph = if selected { icons::RADIO_BUTTON_CHECKED } else { icons::RADIO_BUTTON_UNCHECKED };
            let accent = if danger && selected { c.error } else if selected { c.primary } else { c.on_surface_variant };
            widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 20.0, rect.top() + 18.0), vec2(20.0, 20.0)), glyph, 20.0, accent);
            let title_color = if danger { c.error } else { c.on_surface };
            ui.painter().text(pos2(rect.left() + 40.0, rect.top() + 18.0), egui::Align2::LEFT_CENTER, tr(mode.title()), widgets::label(), title_color);
            if mode == CertMode::System {
                let width = ui.painter().layout_no_wrap(tr(mode.title()).to_string(), widgets::label(), c.on_surface).size().x;
                widgets::paint_badge(ui, pos2(rect.left() + 40.0 + width + 8.0 + 80.0, rect.top() + 18.0), tr("recommended"), c.secondary_container, c.on_secondary_container);
            }
            let galley = ui.painter().layout(tr(mode.description()).to_string(), widgets::small(), c.on_surface_variant, rect.width() - 52.0);
            ui.painter().galley(pos2(rect.left() + 40.0, rect.top() + 29.0), galley, c.on_surface_variant);
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                settings.certs = mode;
            }
            ui.add_space(2.0);
            if mode == CertMode::Custom && settings.certs == mode {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_space(40.0);
                    let label = settings.cert_file.as_ref().map(|f| f.display().to_string()).unwrap_or_else(|| tr("No file selected").into());
                    widgets::icon(ui, icons::VERIFIED, 18.0, c.primary);
                    widgets::paint_text_clipped(ui, ui.cursor().min + vec2(4.0, 10.0), ui.available_width() - 260.0, &label, widgets::mono(11.5), c.on_surface);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if settings.cert_file.is_some() && widgets::button(ui, th, Btn::Text, None, "Clear").clicked() {
                            settings.cert_file = None;
                        }
                        if widgets::button(ui, th, Btn::Tonal, Some(icons::FILE_OPEN), "Choose a certificate…").clicked() {
                            if let Some(file) = rfd::FileDialog::new().set_title(tr("Root certificate of the proxy")).add_filter(tr("Certificates"), &["pem", "crt", "cer", "der"]).add_filter(tr("All files"), &["*"]).pick_file() {
                                settings.cert_file = Some(file);
                            }
                        }
                    });
                });
                if let Some(file) = &settings.cert_file {
                    let (glyph, color, text) = match net::load_certificates(file) {
                        Ok(certificates) => (icons::CHECK_CIRCLE, c.success, trf("{0} certificate(s) read from the file.", &[&certificates.len().to_string()])),
                        Err(error) => (icons::ERROR, c.error, error),
                    };
                    ui.horizontal(|ui| {
                        ui.add_space(40.0);
                        widgets::icon(ui, glyph, 16.0, color);
                        ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::small()).color(color)).wrap());
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.add_space(40.0);
                        ui.add(egui::Label::new(egui::RichText::new(tr("Ask IT for the root certificate of the proxy, or export it from your browser: padlock > certificate > the top of the chain > Export (Base-64 / PEM).")).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                }
            }
            if mode == CertMode::Insecure && settings.certs == mode {
                ui.add_space(6.0);
                widgets::card(ui, c.error_container, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::WARNING, 18.0, c.on_error_container);
                        ui.add(egui::Label::new(egui::RichText::new(tr("Certificates are not checked: anyone on the network path can impersonate the servers. Prefer the certificates of this computer or the certificate file of your proxy.")).font(widgets::small()).color(c.on_error_container)).wrap());
                    });
                });
            }
        }

        ui.add_space(14.0);
        widgets::text(ui, "PROXY", widgets::label_small(), c.primary);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(270.0);
                widgets::text(ui, "Proxy server", widgets::label(), c.on_surface);
                ui.add(egui::Label::new(egui::RichText::new(tr(if cfg!(windows) { "Empty: HTTPS_PROXY, else the proxy of the Windows settings." } else { "Empty: the HTTPS_PROXY / HTTP_PROXY variables." })).font(widgets::small()).color(c.on_surface_variant)).wrap());
            });
            let draft = self.network.proxy.get_or_insert_with(|| settings.proxy.clone());
            if widgets::text_field(ui, th, draft, "http://proxy.company:3128", Some(icons::DNS), ui.available_width(), false).changed() {
                settings.proxy = draft.trim().to_string();
            }
        });

        ui.add_space(14.0);
        let mut start_test = false;
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!self.network.testing, |ui| {
                if widgets::button(ui, th, Btn::Filled, Some(icons::PUBLIC), if self.network.testing { "Testing…" } else { "Test the connection" }).clicked() {
                    start_test = true;
                }
            });
            if self.network.testing {
                widgets::progress(ui, th, None, 120.0);
            }
        });
        for (url, result) in &self.network.results {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let (glyph, color, text) = match result {
                    Ok(text) => (icons::CHECK_CIRCLE, c.success, text.clone()),
                    Err(error) => (icons::ERROR, c.error, error.clone()),
                };
                widgets::icon(ui, glyph, 16.0, color);
                ui.vertical(|ui| {
                    widgets::text(ui, url, widgets::mono(11.5), c.on_surface);
                    ui.add(egui::Label::new(egui::RichText::new(text).font(widgets::small()).color(color)).wrap());
                });
            });
        }
        let (_, _) = ui.allocate_exact_size(vec2(1.0, 4.0), Sense::hover());

        if settings != before {
            self.save_network_settings(&settings);
        }
        if start_test {
            self.test_network();
        }
    }
}
