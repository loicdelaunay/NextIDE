//! The documentation view of a C# file (explorer and tab context menus): its types and public
//! members as a read-only Markdown page shown in the preview, completed by the AI when it is on
//! (an overview of each type, descriptions of the undocumented members).

use super::app::{App, Msg};
use super::markdown_view::Layout;
use crate::core::apidoc::{self, AiStatus};
use crate::core::buffer::Selection;
use crate::core::i18n::trf;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Whether a file gets the "Documentation" entry (C# sources).
pub fn documentable(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cs"))
}

impl App {
    /// Opens (or refreshes) the documentation page of a C# file.
    pub(super) fn open_api_doc(&mut self, source: &Path) {
        // The text as edited when the file is open.
        let text = match self.docs.iter().find(|d| d.path == source) {
            Some(doc) => doc.buffer.text(),
            None => match std::fs::read_to_string(source) {
                Ok(text) => text,
                Err(error) => {
                    self.error(trf("Could not read {0}: {1}", &[&source.display().to_string(), &error.to_string()]));
                    return;
                }
            },
        };
        let name = source.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let types = apidoc::csharp_api(&text);
        let keys = apidoc::ai_keys(&types);
        let config = self.ai_config().filter(|_| !keys.is_empty());
        let status = if config.is_some() { AiStatus::Writing } else { AiStatus::Off };
        let page = api_doc_path(&self.paths.cache, source);
        self.show_api_doc(&page, &apidoc::to_markdown(&name, &types, &HashMap::new(), &status));
        let Some(config) = config else { return };
        let request = apidoc::ai_request(&name, &text, &keys);
        self.spawn(move |tx, _| {
            let answer = config.chat(apidoc::AI_INSTRUCTIONS, &request, 8000, Duration::from_secs(300));
            let _ = tx.send(Msg::Analysis(Box::new(move |app: &mut App| {
                let (ai, status) = match answer {
                    Ok(answer) => {
                        let ai = apidoc::parse_ai_answer(&answer);
                        let status = if ai.is_empty() { AiStatus::Failed(crate::core::i18n::tr("the answer was not the expected JSON").to_string()) } else { AiStatus::Done };
                        (ai, status)
                    }
                    Err(error) => (HashMap::new(), AiStatus::Failed(error)),
                };
                // Only while the page is still open.
                if app.docs.iter().any(|d| d.path == page) {
                    app.show_api_doc(&page, &apidoc::to_markdown(&name, &types, &ai, &status));
                }
            })));
        });
    }

    /// Writes the page and shows it read-only in the Markdown preview.
    fn show_api_doc(&mut self, page: &Path, markdown: &str) {
        if let Some(parent) = page.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(error) = std::fs::write(page, markdown) {
            self.error(trf("Could not write {0}: {1}", &[&page.display().to_string(), &error.to_string()]));
            return;
        }
        if let Some(doc) = self.docs.iter_mut().find(|d| d.path == page) {
            doc.buffer.set_text(markdown, Selection::caret(0));
            doc.buffer.mark_saved();
        } else if !self.open_file(page) {
            return;
        }
        if let Some(index) = self.docs.iter().position(|d| d.path == page) {
            self.docs[index].read_only = true;
            self.active = index;
        }
        self.markdown_set_layout(page, Layout::Preview);
    }
}

/// Where the page of a source file is written: the cache, a folder per source folder.
fn api_doc_path(cache: &Path, source: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.parent().unwrap_or(source).hash(&mut hasher);
    let name = source.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
    cache.join("api-docs").join(format!("{:016x}", hasher.finish())).join(format!("{name} (API).md"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_kept_apart_by_folder() {
        let cache = Path::new("/cache");
        let a = api_doc_path(cache, Path::new("/src/a/Calculator.cs"));
        let b = api_doc_path(cache, Path::new("/src/b/Calculator.cs"));
        assert_ne!(a, b);
        assert!(a.to_string_lossy().ends_with("Calculator.cs (API).md"));
        assert!(documentable(Path::new("X.CS")) && !documentable(Path::new("x.md")));
    }
}
