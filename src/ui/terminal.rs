//! The Terminal window (bottom): shells running in the solution's folder.

use super::app::App;
use super::widgets;
use egui::Ui;

/// The open terminals.
#[derive(Default)]
pub struct TerminalView {}

impl App {
    pub(super) fn terminal_panel(&mut self, ui: &mut Ui) {
        let c = self.th.c;
        let _ = &self.terminal;
        widgets::text(ui, "Terminal", widgets::title(), c.on_surface);
    }
}
