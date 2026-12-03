//! Code Vision in the editor: the hints above declarations are computed in the background for
//! the active file once typing pauses, and again when another file is saved.

use super::app::{App, Msg, Usage};
use crate::core::codevision::{self, Lens, Location};
use crate::core::db::keys;
use std::path::PathBuf;
use std::sync::Arc;

impl App {
    pub(super) fn code_vision_enabled(&self) -> bool {
        self.db.setting_bool(keys::EDITOR_CODE_VISION, true)
    }

    /// Asks for the hints of the active file when they are out of date and typing paused.
    pub(super) fn pump_code_vision(&mut self, now: f64) {
        if self.vision_busy || !super::editor::CODE_VISION.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let Some(doc) = self.docs.get(self.active) else { return };
        let version = doc.buffer.version;
        if !codevision::supported(doc.language) || doc.lenses_version == Some(version) || doc.lenses_requested == Some(version) || now - doc.last_edit_time < 0.7 {
            return;
        }
        let path = doc.path.clone();
        let language = doc.language;
        let text = doc.buffer.text();
        // Unsaved changes of the other open files count too.
        let open: Vec<(PathBuf, String)> = self.docs.iter().filter(|d| d.path != path && d.buffer.is_modified()).map(|d| (d.path.clone(), d.buffer.text())).chain(std::iter::once((path.clone(), text.clone()))).collect();
        self.docs[self.active].lenses_requested = Some(version);
        self.vision_busy = true;
        self.spawn(move |tx, _| {
            let corpus = match &root {
                Some(root) if path.starts_with(root) => codevision::corpus(root, language, &open),
                _ => vec![],
            };
            let file = corpus.iter().find(|f| f.path == path).cloned().unwrap_or_else(|| Arc::new(codevision::SourceFile::new(path.clone(), language, text)));
            let lenses = codevision::compute(&file, &corpus);
            let _ = tx.send(Msg::CodeVision { path, version, lenses });
        });
    }

    pub(super) fn on_code_vision(&mut self, path: PathBuf, version: u64, lenses: Vec<Lens>) {
        self.vision_busy = false;
        if let Some(doc) = self.docs.iter_mut().find(|d| d.path == path) {
            doc.lenses = Arc::new(lenses);
            doc.lenses_version = Some(version);
            doc.lenses_requested = None;
        }
    }

    /// Another file changed on disk: the counts of the open files may have changed.
    pub(super) fn code_vision_outdated(&mut self) {
        for doc in &mut self.docs {
            doc.lenses_version = None;
            doc.lenses_requested = None;
        }
    }

    /// A hint was clicked: one place opens, several go to the Usages tool window.
    pub(super) fn show_locations(&mut self, title: String, targets: Arc<Vec<Location>>) {
        match targets.as_slice() {
            [] => self.toast(format!("{title}: nothing found in the solution"), None),
            [one] => self.open_at(&one.path, one.line, one.column, one.length),
            many => {
                let usages = many.iter().map(|l| Usage { path: l.path.clone(), line: l.line, column: l.column, length: l.length, text: l.text.clone() }).collect();
                self.usages = (title, usages);
                self.bottom = super::app::Bottom::Usages;
                self.bottom_open = true;
            }
        }
    }
}
