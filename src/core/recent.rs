//! The files opened recently in a solution (Rider's "Recent Files", `Ctrl+E`): most recent
//! first, with the time each was last edited. Stored as JSON in a setting of the solution.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Files kept per solution.
const LIMIT: usize = 60;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentFile {
    pub path: PathBuf,
    /// When it was last the active file, and last edited (Unix milliseconds).
    pub opened: i64,
    #[serde(default)]
    pub edited: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecentFiles {
    /// Most recent first.
    pub files: Vec<RecentFile>,
}

impl RecentFiles {
    pub fn from_json(text: &str) -> Self {
        Self { files: serde_json::from_str(text).unwrap_or_default() }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.files).unwrap_or_else(|_| "[]".into())
    }

    /// A file became the active one: first in the list.
    pub fn touch(&mut self, path: &Path, now: i64) {
        let edited = self.files.iter().position(|f| f.path == path).map(|index| self.files.remove(index)).and_then(|f| f.edited);
        self.files.insert(0, RecentFile { path: path.to_path_buf(), opened: now, edited });
        self.files.truncate(LIMIT);
    }

    /// A file was edited (it is added when it is not in the list yet).
    pub fn mark_edited(&mut self, path: &Path, now: i64) {
        match self.files.iter_mut().find(|f| f.path == path) {
            Some(file) => file.edited = Some(now),
            None => {
                self.touch(path, now);
                self.files[0].edited = Some(now);
            }
        }
    }

    pub fn was_edited(&self, path: &Path) -> bool {
        self.files.iter().any(|f| f.path == path && f.edited.is_some())
    }

    /// What the popup lists: every file but `current`, those that still exist, the edited
    /// ones only if asked, matching `query` (fuzzy, on the name then on the path).
    pub fn list(&self, current: Option<&Path>, query: &str, edited_only: bool, exists: impl Fn(&Path) -> bool) -> Vec<&RecentFile> {
        let query = query.trim();
        let mut scored: Vec<(i32, usize, &RecentFile)> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| current != Some(f.path.as_path()) && (!edited_only || f.edited.is_some()) && exists(&f.path))
            .filter_map(|(index, file)| {
                if query.is_empty() {
                    return Some((0, index, file));
                }
                let name = file.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let score = super::index::match_score(query, name).or_else(|| super::index::match_score(query, &file.path.to_string_lossy()).map(|s| s / 2))?;
                Some((score, index, file))
            })
            .collect();
        // Best match first; equal matches (and no query) keep the order of use.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, f)| f).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_recent_first_current_skipped_edited_marked() {
        let mut recent = RecentFiles::default();
        for (index, name) in ["/s/A.cs", "/s/B.cs", "/s/Program.cs", "/s/A.cs"].iter().enumerate() {
            recent.touch(Path::new(name), index as i64);
        }
        recent.mark_edited(Path::new("/s/B.cs"), 9);
        let names = |list: Vec<&RecentFile>| list.iter().map(|f| f.path.to_string_lossy().to_string()).collect::<Vec<_>>();
        let all = |_: &Path| true;
        assert_eq!(names(recent.list(Some(Path::new("/s/A.cs")), "", false, all)), ["/s/Program.cs", "/s/B.cs"]);
        assert_eq!(names(recent.list(None, "", true, all)), ["/s/B.cs"]);
        assert_eq!(names(recent.list(None, "prg", false, all)), ["/s/Program.cs"]);
        assert_eq!(names(recent.list(None, "", false, |p| p != Path::new("/s/B.cs"))), ["/s/A.cs", "/s/Program.cs"], "files gone are not listed");
        // Opening keeps the edit mark; the list survives a round trip.
        recent.touch(Path::new("/s/B.cs"), 20);
        assert!(recent.was_edited(Path::new("/s/B.cs")));
        assert_eq!(RecentFiles::from_json(&recent.to_json()), recent);
        assert_eq!(RecentFiles::from_json("not json"), RecentFiles::default());
    }
}
