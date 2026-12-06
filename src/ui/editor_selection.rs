//! Extend / shrink selection in the editor (the steps are computed by `core::selection`;
//! the editor remembers them so that shrinking walks them back).

use super::editor::Doc;
use crate::core::buffer::Selection;

impl Doc {
    /// The next larger syntactic unit around the selection (`Ctrl+W` in Rider).
    pub fn extend_selection(&mut self) {
        let current = self.sel;
        let version = self.buffer.version;
        // A selection changed since the last step starts a new series.
        if self.selection_steps.last().is_none_or(|(_, after, v)| *after != current || *v != version) {
            self.selection_steps.clear();
        }
        let (tree, buffer) = self.syntax_tree();
        let Some(next) = crate::core::selection::extend(&buffer.rope, tree, current.range()) else { return };
        let grown = Selection { anchor: next.start, head: next.end };
        self.selection_steps.push((current, grown, version));
        self.sel = grown;
        self.reveal = true;
    }

    /// The selection before the last extension (`Ctrl+Shift+W` in Rider).
    pub fn shrink_selection(&mut self) {
        match self.selection_steps.pop() {
            Some((before, after, version)) if after == self.sel && version == self.buffer.version => {
                self.sel = before;
                self.reveal = true;
            }
            _ => self.selection_steps.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn shrinking_walks_back_the_extensions() {
        let mut doc = Doc::from_text(Path::new("/tmp/A.cs"), "class A { void M() { Call(1, 2); } }");
        let at = doc.buffer.text().find("1, 2").unwrap();
        doc.sel = Selection::caret(at);
        doc.extend_selection();
        doc.extend_selection();
        doc.extend_selection();
        assert_eq!(doc.buffer.slice(doc.sel.range()), "(1, 2)");
        doc.shrink_selection();
        assert_eq!(doc.buffer.slice(doc.sel.range()), "1, 2");
        doc.shrink_selection();
        doc.shrink_selection();
        assert_eq!(doc.sel, Selection::caret(at));
        // A selection made otherwise is not shrunk to an old step.
        doc.extend_selection();
        doc.sel = Selection { anchor: 0, head: 5 };
        doc.shrink_selection();
        assert_eq!(doc.sel, Selection { anchor: 0, head: 5 });
    }
}
