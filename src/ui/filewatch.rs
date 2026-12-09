//! The open files and the disk (Settings > Editor): saving automatically — after a delay
//! without typing, or when NextIDE loses the focus — and the files another program changes:
//! reloaded, kept, or asked about, with a choice to remember. A tab with unsaved changes is
//! always asked about; a reload is one undo step (Ctrl+Z brings the tab's text back).

use super::app::App;
use super::dialogs::Dialog;
use super::editor::disk_stamp;
use crate::core::db::keys;
use crate::core::i18n::trf;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoSave {
    Off,
    /// After some seconds without typing.
    Delay,
    /// When NextIDE loses the focus (another application, the desktop).
    Focus,
}

impl AutoSave {
    pub const ALL: [AutoSave; 3] = [AutoSave::Off, AutoSave::Delay, AutoSave::Focus];

    pub fn id(self) -> &'static str {
        match self {
            AutoSave::Off => "off",
            AutoSave::Delay => "delay",
            AutoSave::Focus => "focus",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            AutoSave::Off => "Off",
            AutoSave::Delay => "After a delay",
            AutoSave::Focus => "When NextIDE loses the focus",
        }
    }
}

/// What happens to a tab whose file another program changed (and the tab has no unsaved changes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum External {
    Ask,
    Reload,
    Keep,
}

impl External {
    pub const ALL: [External; 3] = [External::Ask, External::Reload, External::Keep];

    pub fn id(self) -> &'static str {
        match self {
            External::Ask => "ask",
            External::Reload => "reload",
            External::Keep => "keep",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            External::Ask => "Ask",
            External::Reload => "Reload",
            External::Keep => "Keep NextIDE's version",
        }
    }
}

#[derive(Default)]
pub struct DiskWatch {
    last_check: f64,
    focused: bool,
    /// Files to ask about once the dialog in the way is closed.
    pending: Vec<PathBuf>,
}

impl App {
    pub(super) fn auto_save(&self) -> AutoSave {
        match self.db.setting_or(keys::AUTO_SAVE, "off").as_str() {
            "delay" => AutoSave::Delay,
            "focus" => AutoSave::Focus,
            _ => AutoSave::Off,
        }
    }

    pub(super) fn auto_save_delay(&self) -> f64 {
        self.db.setting_f32(keys::AUTO_SAVE_DELAY, 2.0).clamp(0.5, 600.0) as f64
    }

    pub(super) fn external_changes(&self) -> External {
        match self.db.setting_or(keys::EXTERNAL_CHANGES, "ask").as_str() {
            "reload" => External::Reload,
            "keep" => External::Keep,
            _ => External::Ask,
        }
    }

    /// A tab saved by itself: a file of the disk, not a generated page or a preview.
    fn auto_saved(&self, index: usize) -> bool {
        let doc = &self.docs[index];
        doc.buffer.is_modified() && !doc.read_only && doc.media.is_none() && !doc.path.starts_with(&self.paths.cache) && doc.path.parent().is_some_and(|p| p.exists())
    }

    /// Each frame: the automatic saves, and a look at the files on disk (every 2 seconds, and
    /// when NextIDE gets the focus back).
    pub(super) fn pump_disk(&mut self, now: f64) {
        let focused = self.ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let (gained, lost) = (focused && !self.disk.focused, !focused && self.disk.focused);
        self.disk.focused = focused;
        match self.auto_save() {
            AutoSave::Focus if lost => {
                for index in 0..self.docs.len() {
                    if self.auto_saved(index) {
                        self.write_doc(index);
                    }
                }
            }
            AutoSave::Delay => {
                let delay = self.auto_save_delay();
                for index in 0..self.docs.len() {
                    if !self.auto_saved(index) {
                        continue;
                    }
                    let waited = now - self.docs[index].last_edit_time;
                    if waited >= delay {
                        self.write_doc(index);
                    } else {
                        self.ctx.request_repaint_after_secs((delay - waited) as f32 + 0.05);
                    }
                }
            }
            _ => {}
        }
        if gained || now - self.disk.last_check > 2.0 {
            self.disk.last_check = now;
            self.check_disk();
        }
        if focused && !self.docs.is_empty() {
            self.ctx.request_repaint_after_secs(2.0);
        }
        if self.dialog.is_none() && !self.disk.pending.is_empty() {
            let files = std::mem::take(&mut self.disk.pending);
            self.dialog = Some(Dialog::ExternalChanges { files, remember: false });
        }
    }

    /// The open files another program changed (or removed) since the tab last matched them.
    fn check_disk(&mut self) {
        let mode = self.external_changes();
        let mut ask = Vec::new();
        for index in 0..self.docs.len() {
            let doc = &self.docs[index];
            if doc.media.is_some() || doc.disk_stamp.is_none() || doc.path.starts_with(&self.paths.cache) {
                continue;
            }
            let path = doc.path.clone();
            let Some(stamp) = disk_stamp(&path) else {
                if !self.docs[index].disk_missing {
                    let doc = &mut self.docs[index];
                    doc.disk_missing = true;
                    doc.buffer.mark_unsaved();
                    let name = doc.name.clone();
                    self.toast(trf("{0} was deleted from the disk: saving it writes it again.", &[&name]), None);
                }
                continue;
            };
            if Some(stamp) == doc.disk_stamp {
                continue;
            }
            let Some(text) = read_text(&path) else { continue };
            let doc = &mut self.docs[index];
            doc.disk_stamp = Some(stamp);
            doc.disk_missing = false;
            // Written by NextIDE itself, or the same text: nothing to do.
            if text == doc.buffer.text() {
                if doc.buffer.is_modified() && !doc.read_only {
                    doc.buffer.mark_saved();
                }
                continue;
            }
            match (doc.buffer.is_modified(), mode) {
                (false, External::Reload) => self.reload_from_disk(index),
                (false, External::Keep) => self.docs[index].buffer.mark_unsaved(),
                _ => ask.push(path),
            }
        }
        if ask.is_empty() {
            return;
        }
        match &mut self.dialog {
            Some(Dialog::ExternalChanges { files, .. }) => {
                for path in ask {
                    if !files.contains(&path) {
                        files.push(path);
                    }
                }
            }
            Some(_) => {
                for path in ask {
                    if !self.disk.pending.contains(&path) {
                        self.disk.pending.push(path);
                    }
                }
            }
            None => self.dialog = Some(Dialog::ExternalChanges { files: ask, remember: false }),
        }
    }

    /// The tab takes the file's text, as one undo step.
    pub(super) fn reload_from_disk(&mut self, index: usize) {
        let Some(path) = self.docs.get(index).map(|d| d.path.clone()) else { return };
        let Some(text) = read_text(&path) else { return };
        self.replace_doc_text(index, &text);
        let doc = &mut self.docs[index];
        doc.buffer.mark_saved();
        doc.disk_stamp = disk_stamp(&path);
        doc.disk_missing = false;
    }

    /// The answer of the dialog: the files reloaded, or NextIDE's version kept (shown as
    /// modified: saving writes it over the file); remembered for the next ones if asked.
    pub(super) fn answer_external_changes(&mut self, files: &[PathBuf], reload: bool, remember: bool) {
        for path in files {
            let Some(index) = self.doc_index(path) else { continue };
            if reload {
                self.reload_from_disk(index);
            } else {
                self.docs[index].buffer.mark_unsaved();
            }
        }
        if remember {
            self.db.set_setting(keys::EXTERNAL_CHANGES, if reload { External::Reload.id() } else { External::Keep.id() });
        }
        if reload {
            self.code_vision_outdated();
            self.workspace_outdated = true;
        }
    }
}

/// A file's text as a tab holds it: no byte order mark, `\n` line endings.
fn read_text(path: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n"))
}
