//! The Git window (left): the solution's repository through FalconGit's engine (`crate::git`).

use super::app::App;
use super::widgets;
use egui::Ui;

/// What the Git window shows and remembers.
#[derive(Default)]
pub struct GitView {}

impl App {
    pub(super) fn git_panel(&mut self, ui: &mut Ui) {
        let c = self.th.c;
        let _ = &self.git;
        widgets::text(ui, "Git", widgets::title(), c.on_surface);
    }
}
