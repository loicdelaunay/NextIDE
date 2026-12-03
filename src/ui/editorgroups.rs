//! Editor splits and editor windows, as in Rider: the editor area is a tree of groups split
//! side by side or one above the other, each group with its own tabs; a group can also live
//! in a window of its own. A file is in one group at a time. The documents themselves stay in
//! `App::docs`; groups only hold their paths, and are reconciled with the open documents and
//! the active one on every frame, so every place that opens, closes or activates a document
//! keeps working unchanged.

use egui::{Rect, pos2};
use std::path::{Path, PathBuf};

pub type GroupId = u32;

#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub id: GroupId,
    pub tabs: Vec<PathBuf>,
    pub active: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Split {
    Leaf(GroupId),
    /// `side_by_side`: first on the left, second on the right; else first above second.
    Node { side_by_side: bool, ratio: f32, first: Box<Split>, second: Box<Split> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditorLayout {
    pub groups: Vec<Group>,
    pub root: Split,
    /// Groups shown in windows of their own.
    pub floating: Vec<GroupId>,
    /// The group of the active document.
    pub focused: GroupId,
    next_id: GroupId,
}

impl Default for EditorLayout {
    fn default() -> Self {
        Self { groups: vec![Group { id: 0, tabs: vec![], active: None }], root: Split::Leaf(0), floating: vec![], focused: 0, next_id: 1 }
    }
}

impl Split {
    fn leaves(&self, out: &mut Vec<GroupId>) {
        match self {
            Split::Leaf(id) => out.push(*id),
            Split::Node { first, second, .. } => {
                first.leaves(out);
                second.leaves(out);
            }
        }
    }

    /// Replaces the leaf `target` with `with`; true when found.
    fn replace(&mut self, target: GroupId, with: &mut Option<Split>) -> bool {
        match self {
            Split::Leaf(id) if *id == target => {
                if let Some(new) = with.take() {
                    *self = new;
                }
                true
            }
            Split::Leaf(_) => false,
            Split::Node { first, second, .. } => first.replace(target, with) || second.replace(target, with),
        }
    }

    /// Removes the leaf `target`: its parent becomes its sibling. False when it is the root.
    fn remove(&mut self, target: GroupId) -> bool {
        let Split::Node { first, second, .. } = self else { return false };
        if **first == Split::Leaf(target) {
            *self = (**second).clone();
            return true;
        }
        if **second == Split::Leaf(target) {
            *self = (**first).clone();
            return true;
        }
        first.remove(target) || second.remove(target)
    }
}

impl EditorLayout {
    /// The groups of the main window, in reading order.
    pub fn main_groups(&self) -> Vec<GroupId> {
        let mut out = Vec::new();
        self.root.leaves(&mut out);
        out
    }

    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    fn group_mut(&mut self, id: GroupId) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    pub fn group_of(&self, path: &Path) -> Option<GroupId> {
        self.groups.iter().find(|g| g.tabs.iter().any(|t| t == path)).map(|g| g.id)
    }

    pub fn is_split(&self) -> bool {
        matches!(self.root, Split::Node { .. })
    }

    fn new_group(&mut self, tabs: Vec<PathBuf>) -> GroupId {
        let id = self.next_id;
        self.next_id += 1;
        let active = tabs.last().cloned();
        self.groups.push(Group { id, tabs, active });
        id
    }

    fn take_tab(&mut self, path: &Path) {
        for group in &mut self.groups {
            if let Some(position) = group.tabs.iter().position(|t| t == path) {
                group.tabs.remove(position);
                if group.active.as_deref() == Some(path) {
                    // The neighbour on the left, as when closing a tab.
                    group.active = group.tabs.get(position.saturating_sub(1)).or(group.tabs.first()).cloned();
                }
            }
        }
    }

    /// Follows the documents: closed ones leave their group, new ones join the focused group,
    /// the active one becomes its group's active tab and focuses it; empty groups go away.
    pub fn reconcile(&mut self, docs: &[PathBuf], active: Option<&Path>) {
        for group in &mut self.groups {
            group.tabs.retain(|t| docs.contains(t));
            if group.active.as_ref().is_some_and(|a| !group.tabs.contains(a)) {
                group.active = group.tabs.last().cloned();
            }
        }
        if self.group(self.focused).is_none() {
            self.focused = self.main_groups()[0];
        }
        for doc in docs {
            if self.group_of(doc).is_none() {
                let focused = self.focused;
                if let Some(group) = self.group_mut(focused) {
                    group.tabs.push(doc.clone());
                }
            }
        }
        if let Some(active) = active {
            if let Some(id) = self.group_of(active) {
                self.focused = id;
                if let Some(group) = self.group_mut(id) {
                    group.active = Some(active.to_path_buf());
                }
            }
        }
        self.prune();
    }

    /// Removes the empty groups (the main window always keeps one).
    fn prune(&mut self) {
        let empty: Vec<GroupId> = self.groups.iter().filter(|g| g.tabs.is_empty()).map(|g| g.id).collect();
        for id in empty {
            let floating = self.floating.contains(&id);
            if floating {
                self.floating.retain(|f| *f != id);
            } else if !self.root.remove(id) {
                continue; // the last group of the main window
            }
            self.groups.retain(|g| g.id != id);
            if self.focused == id {
                self.focused = self.main_groups()[0];
            }
        }
        for group in &mut self.groups {
            if group.active.is_none() {
                group.active = group.tabs.last().cloned();
            }
        }
    }

    /// Moves `path` into a new group on `side` of `target` (a group of the main window).
    pub fn split(&mut self, path: &Path, target: GroupId, side: Side) -> Option<GroupId> {
        if !self.main_groups().contains(&target) {
            return None;
        }
        // Splitting a group with its only tab: nothing would be left on the other side.
        if self.group(target).is_some_and(|g| g.tabs.len() == 1 && g.tabs[0] == path) {
            return None;
        }
        self.take_tab(path);
        let id = self.new_group(vec![path.to_path_buf()]);
        let (side_by_side, new_first) = match side {
            Side::Left => (true, true),
            Side::Right => (true, false),
            Side::Top => (false, true),
            Side::Bottom => (false, false),
        };
        let (first, second) = if new_first { (Split::Leaf(id), Split::Leaf(target)) } else { (Split::Leaf(target), Split::Leaf(id)) };
        let mut node = Some(Split::Node { side_by_side, ratio: 0.5, first: Box::new(first), second: Box::new(second) });
        self.root.replace(target, &mut node);
        self.focused = id;
        self.prune();
        Some(id)
    }

    /// Moves `path` into `target`, before the tab at `index` (at the end when None).
    pub fn move_to(&mut self, path: &Path, target: GroupId, index: Option<usize>) {
        if self.group(target).is_none() {
            return;
        }
        // Index counted before the tab leaves its place in the same group.
        let mut index = index;
        if let (Some(i), Some(group)) = (index, self.group(target)) {
            if let Some(current) = group.tabs.iter().position(|t| t == path) {
                index = Some(if current < i { i - 1 } else { i });
            }
        }
        self.take_tab(path);
        if let Some(group) = self.group_mut(target) {
            let at = index.unwrap_or(group.tabs.len()).min(group.tabs.len());
            group.tabs.insert(at, path.to_path_buf());
            group.active = Some(path.to_path_buf());
        }
        self.focused = target;
        self.prune();
    }

    /// Opens `path` in a window of its own.
    pub fn float(&mut self, path: &Path) -> GroupId {
        self.take_tab(path);
        let id = self.new_group(vec![path.to_path_buf()]);
        self.floating.push(id);
        self.focused = id;
        self.prune();
        id
    }

    /// Puts the tabs of a floating group back into the main window.
    pub fn dock(&mut self, id: GroupId) {
        let Some(group) = self.group(id).cloned() else { return };
        let target = if self.main_groups().contains(&self.focused) { self.focused } else { self.main_groups()[0] };
        for tab in &group.tabs {
            self.move_to(tab, target, None);
        }
        if let Some(target) = self.group_mut(target) {
            target.active = group.active.clone().or(target.active.clone());
        }
        self.floating.retain(|f| *f != id);
        self.groups.retain(|g| g.id != id);
        self.focused = target;
    }

    /// The rectangle of every group of the main window, and the sashes between them:
    /// (path to the split node, node rectangle, sash rectangle, side by side).
    pub fn rects(&self, area: Rect, gap: f32) -> (Vec<(GroupId, Rect)>, Vec<(Vec<bool>, Rect, Rect, bool)>) {
        fn walk(split: &Split, rect: Rect, gap: f32, path: &mut Vec<bool>, cells: &mut Vec<(GroupId, Rect)>, sashes: &mut Vec<(Vec<bool>, Rect, Rect, bool)>) {
            match split {
                Split::Leaf(id) => cells.push((*id, rect)),
                Split::Node { side_by_side, ratio, first, second } => {
                    let (a, sash, b) = if *side_by_side {
                        let x = rect.left() + (rect.width() * ratio).round();
                        (Rect::from_min_max(rect.min, pos2(x - gap / 2.0, rect.bottom())), Rect::from_min_max(pos2(x - gap / 2.0, rect.top()), pos2(x + gap / 2.0, rect.bottom())), Rect::from_min_max(pos2(x + gap / 2.0, rect.top()), rect.max))
                    } else {
                        let y = rect.top() + (rect.height() * ratio).round();
                        (Rect::from_min_max(rect.min, pos2(rect.right(), y - gap / 2.0)), Rect::from_min_max(pos2(rect.left(), y - gap / 2.0), pos2(rect.right(), y + gap / 2.0)), Rect::from_min_max(pos2(rect.left(), y + gap / 2.0), rect.max))
                    };
                    sashes.push((path.clone(), rect, sash, *side_by_side));
                    path.push(false);
                    walk(first, a, gap, path, cells, sashes);
                    path.pop();
                    path.push(true);
                    walk(second, b, gap, path, cells, sashes);
                    path.pop();
                }
            }
        }
        let (mut cells, mut sashes) = (Vec::new(), Vec::new());
        walk(&self.root, area, gap, &mut Vec::new(), &mut cells, &mut sashes);
        (cells, sashes)
    }

    /// Sets the ratio of the split node at `path` (false = first child, true = second).
    pub fn set_ratio(&mut self, path: &[bool], ratio: f32) {
        let mut node = &mut self.root;
        for step in path {
            match node {
                Split::Node { first, second, .. } => node = if *step { second } else { first },
                Split::Leaf(_) => return,
            }
        }
        if let Split::Node { ratio: r, .. } = node {
            *r = ratio.clamp(0.12, 0.88);
        }
    }

    /// The group next to `id` in the main window (for "Move to the other group").
    pub fn neighbour(&self, id: GroupId) -> Option<GroupId> {
        let groups = self.main_groups();
        let position = groups.iter().position(|g| *g == id)?;
        groups.get(position + 1).or_else(|| position.checked_sub(1).and_then(|p| groups.get(p))).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|n| PathBuf::from(format!("/s/{n}"))).collect()
    }

    #[test]
    fn documents_follow_groups_splits_and_windows() {
        let docs = paths(&["a.cs", "b.cs", "c.cs"]);
        let mut layout = EditorLayout::default();
        layout.reconcile(&docs, Some(&docs[2]));
        assert_eq!(layout.group(0).unwrap().tabs, docs);
        assert_eq!(layout.group(0).unwrap().active.as_ref(), Some(&docs[2]));

        // b goes to the right: two groups side by side, b's group focused.
        let right = layout.split(&docs[1], 0, Side::Right).unwrap();
        assert_eq!(layout.main_groups(), [0, right]);
        assert_eq!(layout.group(0).unwrap().tabs, [docs[0].clone(), docs[2].clone()]);
        assert_eq!(layout.focused, right);
        // A newly opened file joins the focused group; activating a file focuses its group.
        let docs = paths(&["a.cs", "b.cs", "c.cs", "d.cs"]);
        layout.reconcile(&docs, Some(&docs[3]));
        assert_eq!(layout.group(right).unwrap().tabs, [docs[1].clone(), docs[3].clone()]);
        layout.reconcile(&docs, Some(&docs[0]));
        assert_eq!(layout.focused, 0);

        // c below a: the left group splits vertically.
        let below = layout.split(&docs[2], 0, Side::Bottom).unwrap();
        assert_eq!(layout.main_groups(), [0, below, right]);
        let (cells, sashes) = layout.rects(Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0)), 4.0);
        assert_eq!(cells.len(), 3);
        assert_eq!(sashes.len(), 2);
        let cell = |id| cells.iter().find(|(g, _)| *g == id).unwrap().1;
        assert!(cell(0).right() < cell(right).left() && cell(0).bottom() < cell(below).top());
        layout.set_ratio(&[], 0.25);
        let (cells, _) = layout.rects(Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0)), 4.0);
        assert!((cells[2].1.left() - 252.0).abs() < 1.0, "{cells:?}");

        // Closing c (the only tab below) removes its group.
        let docs = paths(&["a.cs", "b.cs", "d.cs"]);
        layout.reconcile(&docs, Some(&docs[0]));
        assert_eq!(layout.main_groups(), [0, right]);

        // A window of its own, then back.
        let window = layout.float(&docs[1]);
        assert_eq!(layout.floating, [window]);
        assert_eq!(layout.group(right).unwrap().tabs, [docs[2].clone()]);
        layout.dock(window);
        assert!(layout.floating.is_empty());
        assert!(layout.group_of(&docs[1]).is_some_and(|g| layout.main_groups().contains(&g)));

        // Moving the last tab of a group into the other one merges them.
        let group = layout.group_of(&docs[2]).unwrap();
        let other = layout.neighbour(group).unwrap();
        layout.move_to(&docs[2], other, Some(0));
        assert_eq!(layout.main_groups().len(), 1);
        assert_eq!(layout.group(layout.main_groups()[0]).unwrap().tabs[0], docs[2]);
        // Splitting a group with its only tab does nothing.
        let single = EditorLayout::default();
        let mut single = single;
        single.reconcile(&docs[..1], Some(&docs[0]));
        assert_eq!(single.split(&docs[0], 0, Side::Right), None);
    }

    #[test]
    fn reordering_inside_a_group() {
        let docs = paths(&["a", "b", "c"]);
        let mut layout = EditorLayout::default();
        layout.reconcile(&docs, None);
        // a dropped before c (index 2) lands between b and c.
        layout.move_to(&docs[0], 0, Some(2));
        assert_eq!(layout.group(0).unwrap().tabs, [docs[1].clone(), docs[0].clone(), docs[2].clone()]);
        layout.move_to(&docs[2], 0, Some(0));
        assert_eq!(layout.group(0).unwrap().tabs, [docs[2].clone(), docs[1].clone(), docs[0].clone()]);
    }
}
