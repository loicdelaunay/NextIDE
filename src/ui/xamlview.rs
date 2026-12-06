//! XAML in the editor: the header chip that switches between `X.xaml` and `X.xaml.cs`, and
//! Ctrl+click (go to definition) on `x:Class` or an event handler's name, which opens the
//! code-behind at the class or method (found in the code-behind, else with the code index).

use super::app::App;
use crate::core::i18n::trf;
use crate::core::xaml::{self, Target};
use std::path::Path;

impl App {
    /// Go to definition in a XAML document; false when it is not one (the usual path runs).
    pub(super) fn xaml_go_to(&mut self, index: usize, at: usize) -> bool {
        let Some(doc) = self.docs.get(index) else { return false };
        if !xaml::is_xaml(&doc.path) {
            return false;
        }
        let path = doc.path.clone();
        let text = doc.buffer.text();
        let byte = doc.buffer.rope.char_to_byte(at.min(doc.buffer.len_chars()));
        let Some(target) = xaml::target_at(&text, byte) else {
            self.toast("Ctrl+click works on x:Class and on event handler names (Click=\"OnSave\").", None);
            return true;
        };
        let name = match &target {
            Target::Class(full) => full.rsplit('.').next().unwrap_or(full).to_string(),
            Target::Handler(method) => method.clone(),
        };
        // The code-behind first (MainPage.xaml.cs), then any C# file the index knows.
        if let Some(code) = xaml::counterpart(&path) {
            if let Some((line, column, length)) = std::fs::read_to_string(&code).ok().and_then(|source| xaml::find_member(&source, &name)) {
                self.open_at(&code, line, column, length);
                return true;
            }
        }
        if let Some(solution) = self.solution.clone() {
            let hits = self.index.search_symbols(&solution.root, &name, 50);
            if let Some(hit) = hits.into_iter().find(|h| h.name == name && h.path.extension().is_some_and(|e| e == "cs")) {
                let length = hit.name.chars().count();
                self.open_at(&hit.path, hit.line, hit.column.saturating_sub(1), length);
                return true;
            }
        }
        match target {
            Target::Class(full) => self.toast(trf("The class {0} was not found.", &[&full]), None),
            Target::Handler(method) => self.toast(trf("No method {0} in the code-behind.", &[&method]), None),
        }
        true
    }

    /// The header chip of a XAML file or of its code-behind.
    pub(super) fn xaml_counterpart_chip(&self, path: &Path) -> Option<super::tech::HeaderChip> {
        let other = xaml::counterpart(path)?;
        let to_code = xaml::is_xaml(path);
        Some(super::tech::HeaderChip {
            glyph: if to_code { super::icons::CODE } else { super::icons::WIDGETS },
            text: if to_code { "Code-behind".into() } else { "Markup".into() },
            tooltip: trf("Open {0}", &[&other.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()]),
            selected: false,
            action: super::tech::ChipAction::Open(other),
        })
    }
}
