//! The hooks the test, coverage, HTTP and profiler tools need from the rest of the IDE: what
//! happens after a file is saved, and what they show (and check) in the status bar each frame.

use super::app::App;
use super::theme::Theme;
use egui::Ui;
use std::path::Path;

impl App {
    /// After a save: endpoints scanned again, stale coverage dropped, tests run on save.
    pub(super) fn testing_file_saved(&mut self, path: &Path) {
        self.endpoints_file_saved(path);
        self.coverage_file_saved(path);
        self.continuous_file_saved(path);
    }

    /// The status bar's items of these tools (continuous testing), and their background checks
    /// (the profiler waiting for the startup project's process).
    pub(super) fn tools_status_items(&mut self, ui: &mut Ui, th: &Theme) {
        self.continuous_status_item(ui, th);
        self.profiler_tick();
    }
}
