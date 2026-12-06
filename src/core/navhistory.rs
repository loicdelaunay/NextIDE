//! Navigation history (Navigate back / forward), as in Rider: the caret's place is recorded
//! when it jumps (another file, or more than a few lines away); small moves only update the
//! current place. Places follow the edits of their file loosely (by lines) and are dropped
//! once their file is gone.

use std::path::{Path, PathBuf};

/// A caret place: file, 0-based line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
}

impl Location {
    pub fn new(path: impl Into<PathBuf>, line: usize, column: usize) -> Self {
        Self { path: path.into(), line, column }
    }

    /// Close enough to count as the same place (one entry, not two).
    fn near(&self, other: &Location) -> bool {
        self.path == other.path && self.line.abs_diff(other.line) <= 1
    }
}

/// A caret move of more than this many lines is a jump.
pub const JUMP_LINES: usize = 10;
/// Places kept on each side.
const LIMIT: usize = 100;

#[derive(Debug, Default)]
pub struct History {
    back: Vec<Location>,
    forward: Vec<Location>,
    /// Where the caret is (the last place observed).
    current: Option<Location>,
}

impl History {
    /// The caret's place, observed once a frame. A jump records the place left and forgets
    /// the forward places.
    pub fn observe(&mut self, location: Location) {
        let Some(current) = self.current.take() else {
            self.current = Some(location);
            return;
        };
        let jump = current.path != location.path || current.line.abs_diff(location.line) > JUMP_LINES;
        if jump {
            self.push_back(current);
            self.forward.clear();
        }
        self.current = Some(location);
    }

    fn push_back(&mut self, location: Location) {
        if self.back.last().is_some_and(|last| last.near(&location)) {
            self.back.pop();
        }
        self.back.push(location);
        if self.back.len() > LIMIT {
            self.back.remove(0);
        }
    }

    /// The place to go back to (places whose file is gone are dropped on the way).
    pub fn back(&mut self, exists: impl Fn(&Path) -> bool) -> Option<Location> {
        self.step(true, &exists)
    }

    pub fn forward(&mut self, exists: impl Fn(&Path) -> bool) -> Option<Location> {
        self.step(false, &exists)
    }

    fn step(&mut self, back: bool, exists: &dyn Fn(&Path) -> bool) -> Option<Location> {
        loop {
            let target = if back { self.back.pop() } else { self.forward.pop() }?;
            if !exists(&target.path) || self.current.as_ref().is_some_and(|c| c.near(&target)) {
                continue;
            }
            if let Some(current) = self.current.take() {
                let other = if back { &mut self.forward } else { &mut self.back };
                other.push(current);
                if other.len() > LIMIT {
                    other.remove(0);
                }
            }
            self.current = Some(target.clone());
            return Some(target);
        }
    }

    /// The caret landed after `back` / `forward` (maybe not exactly on the place, a line
    /// that no longer exists): this is the current place, not a jump.
    pub fn arrived(&mut self, location: Location) {
        self.current = Some(location);
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Lines were added (`delta` > 0) or removed after `line` in a file: its places below
    /// move with them.
    pub fn shift_lines(&mut self, path: &Path, line: usize, delta: isize) {
        for place in self.back.iter_mut().chain(self.forward.iter_mut()).chain(self.current.iter_mut()) {
            if place.path == path && place.line > line {
                place.line = (place.line as isize + delta).max(line as isize) as usize;
            }
        }
    }

    /// The places of a file that no longer exists.
    pub fn forget(&mut self, path: &Path) {
        self.back.retain(|p| p.path != path);
        self.forward.retain(|p| p.path != path);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str, line: usize) -> Location {
        Location::new(path, line, 0)
    }

    #[test]
    fn jumps_are_recorded_small_moves_are_not() {
        let mut history = History::default();
        history.observe(at("a.cs", 10));
        history.observe(at("a.cs", 12)); // typing, arrows
        history.observe(at("a.cs", 15));
        assert!(!history.can_back());
        history.observe(at("a.cs", 80)); // go to definition in the same file
        history.observe(at("b.cs", 3)); // another file
        history.observe(at("b.cs", 4));
        let all = |_: &Path| true;
        assert_eq!(history.back(all), Some(at("a.cs", 80)));
        assert_eq!(history.back(all), Some(at("a.cs", 15)), "the place left, with its last small move");
        assert_eq!(history.back(all), None);
        assert_eq!(history.forward(all), Some(at("a.cs", 80)));
        assert_eq!(history.forward(all), Some(at("b.cs", 4)));
        assert!(!history.can_forward());
    }

    #[test]
    fn a_new_jump_forgets_the_forward_places() {
        let mut history = History::default();
        let all = |_: &Path| true;
        history.observe(at("a.cs", 0));
        history.observe(at("b.cs", 0));
        history.observe(at("c.cs", 0));
        assert_eq!(history.back(all), Some(at("b.cs", 0)));
        history.arrived(at("b.cs", 0));
        assert!(history.can_forward());
        history.observe(at("b.cs", 0)); // the frame after arriving: not a jump
        assert!(history.can_forward());
        history.observe(at("d.cs", 0));
        assert!(!history.can_forward());
        assert_eq!(history.back(all), Some(at("b.cs", 0)));
        assert_eq!(history.back(all), Some(at("a.cs", 0)));
    }

    #[test]
    fn places_follow_edits_and_vanish_with_their_file() {
        let mut history = History::default();
        history.observe(at("a.cs", 50));
        history.observe(at("b.cs", 0));
        history.observe(at("gone.cs", 7));
        history.observe(at("c.cs", 0));
        history.shift_lines(Path::new("a.cs"), 20, 3); // three lines added above line 50
        history.shift_lines(Path::new("a.cs"), 60, -5); // below it: no effect
        let exists = |p: &Path| p != Path::new("gone.cs");
        assert_eq!(history.back(exists), Some(at("b.cs", 0)), "the deleted file is skipped");
        assert_eq!(history.back(exists), Some(at("a.cs", 53)));
        // Places next to each other are one entry.
        let mut history = History::default();
        history.observe(at("a.cs", 0));
        history.observe(at("b.cs", 5));
        history.observe(at("a.cs", 1));
        history.observe(at("b.cs", 5));
        history.observe(at("c.cs", 0));
        history.forget(Path::new("b.cs"));
        assert_eq!(history.back(|_| true), Some(at("a.cs", 1)));
        assert_eq!(history.back(|_| true), None, "line 0 is next to line 1: the same place");
    }
}
