//! Bookmarks: lines marked in files (`F11` in Rider, `Ctrl+K Ctrl+K` in Visual Studio), kept
//! per solution, gone through with next / previous across files. The lines of an open file
//! follow its edits (`follow_edit`, fed with the buffer's edits).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tree_sitter::InputEdit;

/// Moves 0-based marked lines after an edit of the text. Lines below the edit move with the
/// lines added or removed; a line inside a removed range lands on the edit's first line; a
/// line break typed at the very start of a marked line pushes the mark down with its text.
pub fn follow_edit(lines: &mut BTreeSet<usize>, edit: &InputEdit) {
    let (start, old_end, new_end) = (edit.start_position.row, edit.old_end_position.row, edit.new_end_position.row);
    if old_end == new_end && start == old_end {
        return; // within one line, no line break added or removed
    }
    let delta = new_end as isize - old_end as isize;
    let insertion = edit.old_end_byte == edit.start_byte;
    let moved: BTreeSet<usize> = lines
        .iter()
        .map(|&line| {
            if line > old_end || (line == start && insertion && edit.start_position.column == 0 && start == old_end) {
                (line as isize + delta).max(start as isize) as usize
            } else if line > start {
                start
            } else {
                line
            }
        })
        .collect();
    *lines = moved;
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bookmarks {
    pub files: BTreeMap<PathBuf, BTreeSet<usize>>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    path: PathBuf,
    lines: Vec<usize>,
}

impl Bookmarks {
    pub fn from_json(text: &str) -> Self {
        let stored: Vec<Stored> = serde_json::from_str(text).unwrap_or_default();
        Self { files: stored.into_iter().filter(|s| !s.lines.is_empty()).map(|s| (s.path, s.lines.into_iter().collect())).collect() }
    }

    pub fn to_json(&self) -> String {
        let stored: Vec<Stored> = self.files.iter().filter(|(_, l)| !l.is_empty()).map(|(path, lines)| Stored { path: path.clone(), lines: lines.iter().copied().collect() }).collect();
        serde_json::to_string(&stored).unwrap_or_else(|_| "[]".into())
    }

    pub fn lines_of(&self, path: &Path) -> BTreeSet<usize> {
        self.files.get(path).cloned().unwrap_or_default()
    }

    /// Replaces the lines of a file; true when they changed.
    pub fn set(&mut self, path: &Path, lines: &BTreeSet<usize>) -> bool {
        let current = self.files.get(path);
        if current.map(|c| c == lines).unwrap_or(lines.is_empty()) {
            return false;
        }
        if lines.is_empty() {
            self.files.remove(path);
        } else {
            self.files.insert(path.to_path_buf(), lines.clone());
        }
        true
    }

    /// Every bookmark, by file then line.
    pub fn all(&self) -> Vec<(PathBuf, usize)> {
        self.files.iter().flat_map(|(path, lines)| lines.iter().map(move |line| (path.clone(), *line))).collect()
    }

    /// The bookmark after (or before) a place, across files, wrapping around.
    pub fn next(&self, path: &Path, line: usize, forward: bool) -> Option<(PathBuf, usize)> {
        let all = self.all();
        let here = (path.to_path_buf(), line);
        if forward {
            all.iter().find(|b| **b > here).or(all.first()).cloned()
        } else {
            all.iter().rev().find(|b| **b < here).or(all.last()).cloned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree_sitter::Point;

    fn edit(start: (usize, usize), old_end: (usize, usize), new_end: (usize, usize), removed: bool) -> InputEdit {
        InputEdit {
            start_byte: 100,
            old_end_byte: if removed { 150 } else { 100 },
            new_end_byte: 120,
            start_position: Point { row: start.0, column: start.1 },
            old_end_position: Point { row: old_end.0, column: old_end.1 },
            new_end_position: Point { row: new_end.0, column: new_end.1 },
        }
    }

    #[test]
    fn marks_follow_lines_added_and_removed() {
        let mut lines: BTreeSet<usize> = [2, 5, 9].into();
        // Enter at the end of line 5: the mark stays, the one below moves.
        follow_edit(&mut lines, &edit((5, 12), (5, 12), (6, 4), false));
        assert_eq!(lines, [2, 5, 10].into());
        // Enter at the start of line 5: its text (and mark) goes down.
        follow_edit(&mut lines, &edit((5, 0), (5, 0), (6, 0), false));
        assert_eq!(lines, [2, 6, 11].into());
        // Lines 3 to 7 deleted: the mark inside lands on line 3, the one below moves up.
        follow_edit(&mut lines, &edit((3, 0), (8, 0), (3, 0), true));
        assert_eq!(lines, [2, 3, 6].into());
        // Typing within a line changes nothing.
        follow_edit(&mut lines, &edit((6, 3), (6, 3), (6, 4), false));
        assert_eq!(lines, [2, 3, 6].into());
    }

    #[test]
    fn next_and_previous_go_across_files_and_wrap() {
        let mut bookmarks = Bookmarks::default();
        assert!(bookmarks.set(Path::new("/s/A.cs"), &[4, 20].into()));
        assert!(bookmarks.set(Path::new("/s/B.cs"), &[1].into()));
        assert!(!bookmarks.set(Path::new("/s/B.cs"), &[1].into()));
        assert!(!bookmarks.set(Path::new("/s/C.cs"), &BTreeSet::new()));
        let at = |p: &str, l: usize| Some((PathBuf::from(p), l));
        assert_eq!(bookmarks.next(Path::new("/s/A.cs"), 4, true), at("/s/A.cs", 20));
        assert_eq!(bookmarks.next(Path::new("/s/A.cs"), 20, true), at("/s/B.cs", 1));
        assert_eq!(bookmarks.next(Path::new("/s/B.cs"), 1, true), at("/s/A.cs", 4), "wraps around");
        assert_eq!(bookmarks.next(Path::new("/s/A.cs"), 10, false), at("/s/A.cs", 4));
        assert_eq!(bookmarks.next(Path::new("/s/A.cs"), 0, false), at("/s/B.cs", 1));
        assert_eq!(Bookmarks::from_json(&bookmarks.to_json()), bookmarks);
        assert!(bookmarks.set(Path::new("/s/B.cs"), &BTreeSet::new()));
        assert_eq!(bookmarks.all().len(), 2);
    }
}
