//! Navigate back / forward. The caret's place is watched once a frame: jumps (another file,
//! a definition, a usage, a search result, a member clicked in the structure, a tab switch, a
//! move of more than ten lines) are recorded by `core::navhistory`. The commands, the mouse's
//! back / forward buttons and two arrows in the top bar go through it.

use super::app::App;
use super::keymap::Command;
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::navhistory::{History, Location};
use egui::Ui;
use std::path::PathBuf;

#[derive(Default)]
pub struct NavState {
    pub history: History,
    /// The solution the history belongs to (another one starts a new history).
    solution: Option<PathBuf>,
    /// The active document last frame: path, buffer version, line count.
    last: Option<(PathBuf, u64, usize)>,
}

impl App {
    /// Follows the caret of the active document (called once a frame, before the shortcuts).
    pub(super) fn track_navigation(&mut self, ctx: &egui::Context) {
        let solution = self.solution.as_ref().map(|s| s.path.clone());
        if self.nav.solution != solution {
            self.nav.history.clear();
            self.nav.solution = solution;
            self.nav.last = None;
        }
        // The mouse's back and forward buttons, anywhere in the window.
        let (back, forward) = ctx.input(|i| (i.pointer.button_pressed(egui::PointerButton::Extra1), i.pointer.button_pressed(egui::PointerButton::Extra2)));
        if back || forward {
            self.navigate(back);
        }
        let Some(doc) = self.docs.get(self.active).filter(|d| d.media.is_none()) else { return };
        let (line, column) = doc.caret_line_col();
        let (path, version, lines) = (doc.path.clone(), doc.buffer.version, doc.buffer.line_count());
        let location = Location::new(path.clone(), line, column);
        let edited = self.nav.last.as_ref().filter(|(p, v, _)| *p == path && *v != version).map(|(_, _, l)| *l);
        match edited {
            // An edit moves the caret with the text (a paste, an undo): not a jump. Lines
            // added or removed move the places below the caret.
            Some(last_lines) => {
                if last_lines != lines {
                    let delta = lines as isize - last_lines as isize;
                    let from = if delta > 0 { line.saturating_sub(delta as usize) } else { line };
                    self.nav.history.shift_lines(&path, from, delta);
                }
                self.nav.history.arrived(location);
            }
            None => self.nav.history.observe(location),
        }
        self.nav.last = Some((path, version, lines));
    }

    /// Goes back (or forward) to the previous place.
    pub(super) fn navigate(&mut self, back: bool) {
        let exists = |p: &std::path::Path| p.is_file();
        let target = if back { self.nav.history.back(exists) } else { self.nav.history.forward(exists) };
        let Some(target) = target else { return };
        if !self.open_file(&target.path) {
            self.nav.history.forget(&target.path);
            return;
        }
        let Some(doc) = self.docs.get_mut(self.active) else { return };
        doc.goto(target.line + 1, target.column, 0);
        let (line, column) = doc.caret_line_col();
        let state = (doc.path.clone(), doc.buffer.version, doc.buffer.line_count());
        self.nav.history.arrived(Location::new(state.0.clone(), line, column));
        self.nav.last = Some(state);
    }

    /// The back and forward arrows of the top bar.
    pub(super) fn navigation_arrows(&mut self, ui: &mut Ui, th: &Theme) {
        let tip = |title: &str, command: Command| {
            let (shortcut, title) = (self.keymap.label(command), crate::core::i18n::tr(title));
            if shortcut.is_empty() { title.to_string() } else { format!("{title} ({shortcut})") }
        };
        let (back_tip, forward_tip) = (tip("Back", Command::NavigateBack), tip("Forward", Command::NavigateForward));
        let size = widgets::dense(28.0);
        let mut go = None;
        ui.add_enabled_ui(self.nav.history.can_back(), |ui| {
            if widgets::icon_button_colored(ui, th, icons::ARROW_BACK, &back_tip, th.c.on_surface_variant, size).clicked() {
                go = Some(true);
            }
        });
        ui.add_enabled_ui(self.nav.history.can_forward(), |ui| {
            if widgets::icon_button_colored(ui, th, icons::ARROW_FORWARD, &forward_tip, th.c.on_surface_variant, size).clicked() {
                go = Some(false);
            }
        });
        if let Some(back) = go {
            self.navigate(back);
        }
    }
}
