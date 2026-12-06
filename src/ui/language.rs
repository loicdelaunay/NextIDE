//! Settings > Appearance > Language: English, Français or the system's, applied at once.

use super::app::App;
use super::theme::Theme;
use super::widgets;
use crate::core::db::keys;
use crate::core::i18n::{self, Choice, Language};
use egui::Ui;

impl App {
    /// The interface language from the settings (or `--lang`), the system's being looked up.
    pub(super) fn apply_language(&self) {
        let choice = Choice::from_id(&self.startup.lang.clone().unwrap_or_else(|| self.db.setting_or(keys::UI_LANGUAGE, "system")));
        match choice {
            Choice::English => i18n::set_language(Language::English),
            Choice::French => i18n::set_language(Language::French),
            Choice::System => match i18n::system_language() {
                Some(language) => i18n::set_language(language),
                None => {
                    // macOS without locale variables: asked to `defaults`, off this thread.
                    i18n::set_language(Language::English);
                    let ctx = self.ctx.clone();
                    std::thread::spawn(move || {
                        i18n::set_language(i18n::system_language_slow());
                        ctx.request_repaint();
                    });
                }
            },
        }
        self.ctx.request_repaint();
    }

    /// `--dump-untranslated <file>`: the texts shown without a French entry, written every few
    /// seconds (one per line) for completing the table.
    pub(super) fn start_untranslated_dump(&self) {
        let Some(path) = self.startup.dump_untranslated.clone() else { return };
        i18n::record_untranslated(true);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let _ = std::fs::write(&path, i18n::untranslated().join("\n") + "\n");
            }
        });
    }

    /// The language row of Settings > Appearance.
    pub(super) fn language_setting(&mut self, ui: &mut Ui, th: &Theme, setting_row: &dyn Fn(&mut Ui, &str, &str, &mut dyn FnMut(&mut Ui))) {
        let current = Choice::from_id(&self.db.setting_or(keys::UI_LANGUAGE, "system"));
        let mut chosen = current;
        setting_row(ui, "Language", "The language of the interface. System follows the language of the operating system.", &mut |ui| {
            let options: Vec<(&str, &str)> = Choice::ALL.iter().map(|c| ("", c.title())).collect();
            let selected = Choice::ALL.iter().position(|c| *c == current).unwrap_or(0);
            if let Some(clicked) = widgets::segmented(ui, th, &options, selected) {
                chosen = Choice::ALL[clicked];
            }
        });
        if chosen != current {
            self.db.set_setting(keys::UI_LANGUAGE, chosen.id());
            self.startup.lang = None;
            self.apply_language();
        }
    }
}
