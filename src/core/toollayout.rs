//! Layout of the tool windows, as in Rider: each one is docked on the left, on the right, at
//! the bottom or at the bottom right (the bottom then splits in two, side by side), or floats
//! in a window of its own. Every docked side shows one of its tool windows at a time. Saved as
//! JSON in the settings.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tool {
    Explorer,
    Search,
    NuGet,
    Chat,
    Problems,
    Build,
    Run,
    Debug,
    Usages,
    Tests,
    /// Code coverage of the last test run with coverage.
    Coverage,
    /// Counters, CPU sampling and heap snapshots of a .NET process.
    Profiler,
    Security,
    Tools,
    Database,
    /// The responses of the requests sent from .http files.
    Http,
    /// The HTTP endpoints of the solution (controllers, minimal APIs, gRPC).
    Endpoints,
    /// Changes, branches and history of the solution's Git repository.
    Git,
    /// Shells running in the solution's folder.
    Terminal,
    /// TODO / FIXME / HACK… comments of the solution.
    Todo,
    /// Type hierarchy and call hierarchy of a symbol.
    Hierarchy,
    /// The assemblies a .NET project references, decompiled with ILSpy.
    Assemblies,
    /// SSH hosts, WSL distributions and containers: their files, a terminal, commands.
    Remote,
    /// Containers, images, volumes, networks and Compose projects of the local Docker.
    Docker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Anchor {
    Left,
    Right,
    Bottom,
    /// The right half of the bottom, next to the bottom tool windows.
    BottomRight,
}

impl Anchor {
    pub const ALL: [Anchor; 4] = [Anchor::Left, Anchor::Right, Anchor::Bottom, Anchor::BottomRight];

    fn index(self) -> usize {
        match self {
            Anchor::Left => 0,
            Anchor::Right => 1,
            Anchor::Bottom => 2,
            Anchor::BottomRight => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Anchor::Left => "Left",
            Anchor::Right => "Right",
            Anchor::Bottom => "Bottom",
            Anchor::BottomRight => "Bottom right",
        }
    }

    /// One of the two halves of the bottom.
    pub fn is_bottom(self) -> bool {
        matches!(self, Anchor::Bottom | Anchor::BottomRight)
    }
}

impl Tool {
    pub const ALL: [Tool; 24] = [
        Tool::Explorer,
        Tool::Search,
        Tool::Git,
        Tool::NuGet,
        Tool::Assemblies,
        Tool::Remote,
        Tool::Problems,
        Tool::Build,
        Tool::Run,
        Tool::Debug,
        Tool::Usages,
        Tool::Todo,
        Tool::Hierarchy,
        Tool::Tests,
        Tool::Coverage,
        Tool::Profiler,
        Tool::Security,
        Tool::Tools,
        Tool::Database,
        Tool::Docker,
        Tool::Http,
        Tool::Endpoints,
        Tool::Terminal,
        Tool::Chat,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tool::Explorer => "Explorer",
            Tool::Search => "Search",
            Tool::NuGet => "Libs",
            Tool::Chat => "AI chat",
            Tool::Problems => "Problems",
            Tool::Build => "Build",
            Tool::Run => "Run",
            Tool::Debug => "Debug",
            Tool::Usages => "Usages",
            Tool::Tests => "Tests",
            Tool::Coverage => "Coverage",
            Tool::Profiler => "Profiler",
            Tool::Security => "CVE",
            Tool::Tools => "Tools",
            Tool::Database => "Database",
            Tool::Http => "HTTP Client",
            Tool::Endpoints => "Endpoints",
            Tool::Git => "Git",
            Tool::Terminal => "Terminal",
            Tool::Todo => "TODO",
            Tool::Hierarchy => "Hierarchy",
            Tool::Assemblies => "Assemblies",
            Tool::Remote => "Remote",
            Tool::Docker => "Docker",
        }
    }

    pub fn default_anchor(self) -> Anchor {
        match self {
            Tool::Explorer | Tool::Search | Tool::NuGet | Tool::Git | Tool::Assemblies | Tool::Remote => Anchor::Left,
            Tool::Chat => Anchor::Right,
            _ => Anchor::Bottom,
        }
    }
}

/// Position and size of a floating tool window, in points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolLayout {
    /// Every tool window and its side, in the order of the buttons of that side.
    placements: Vec<(Tool, Anchor)>,
    /// Tool windows in a window of their own (they keep their side for when they are docked).
    floating: Vec<Tool>,
    /// The tool window each side shows, and whether the side is open (by `Anchor::index`;
    /// layouts saved before the bottom right have three).
    active: Vec<Option<Tool>>,
    open: Vec<bool>,
    /// Last place of the floating windows.
    #[serde(default)]
    geometry: Vec<(Tool, Geometry)>,
}

impl Default for ToolLayout {
    fn default() -> Self {
        Self {
            placements: Tool::ALL.iter().map(|t| (*t, t.default_anchor())).collect(),
            floating: Vec::new(),
            active: vec![Some(Tool::Explorer), Some(Tool::Chat), Some(Tool::Problems), None],
            open: vec![true, false, false, false],
            geometry: Vec::new(),
        }
    }
}

impl ToolLayout {
    /// Reads a saved layout; tool windows added since (or unknown) get their default side.
    pub fn from_json(text: &str) -> Self {
        let mut layout: ToolLayout = serde_json::from_str(text).unwrap_or_default();
        for tool in Tool::ALL {
            if !layout.placements.iter().any(|(t, _)| *t == tool) {
                layout.placements.push((tool, tool.default_anchor()));
            }
        }
        layout.placements.dedup_by_key(|(t, _)| *t);
        layout.active.resize(Anchor::ALL.len(), None);
        layout.open.resize(Anchor::ALL.len(), false);
        layout
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn anchor(&self, tool: Tool) -> Anchor {
        self.placements.iter().find(|(t, _)| *t == tool).map(|(_, a)| *a).unwrap_or(tool.default_anchor())
    }

    pub fn is_floating(&self, tool: Tool) -> bool {
        self.floating.contains(&tool)
    }

    pub fn floating(&self) -> Vec<Tool> {
        self.floating.clone()
    }

    /// The tool windows docked on `anchor`, in button order.
    pub fn docked(&self, anchor: Anchor) -> Vec<Tool> {
        self.placements.iter().filter(|(t, a)| *a == anchor && !self.is_floating(*t)).map(|(t, _)| *t).collect()
    }

    /// The tool window `anchor` shows (when open).
    pub fn active(&self, anchor: Anchor) -> Option<Tool> {
        let docked = self.docked(anchor);
        self.active[anchor.index()].filter(|t| docked.contains(t)).or_else(|| docked.first().copied())
    }

    pub fn is_open(&self, anchor: Anchor) -> bool {
        self.open[anchor.index()] && self.active(anchor).is_some()
    }

    pub fn set_open(&mut self, anchor: Anchor, open: bool) {
        self.open[anchor.index()] = open;
    }

    /// On screen: floating, or the open tool window of its side.
    pub fn visible(&self, tool: Tool) -> bool {
        if self.is_floating(tool) {
            return true;
        }
        let anchor = self.anchor(tool);
        self.is_open(anchor) && self.active(anchor) == Some(tool)
    }

    /// Brings `tool` on screen (a floating one is already).
    pub fn show(&mut self, tool: Tool) {
        if self.is_floating(tool) {
            return;
        }
        let anchor = self.anchor(tool);
        self.active[anchor.index()] = Some(tool);
        self.open[anchor.index()] = true;
    }

    /// The button of a tool window: shows it, or hides its side when it is the one shown.
    /// A floating tool window goes back to its side, hidden.
    pub fn toggle(&mut self, tool: Tool) {
        let side = self.anchor(tool).index();
        if self.is_floating(tool) {
            self.floating.retain(|t| *t != tool);
            self.active[side] = Some(tool);
            self.open[side] = false;
        } else if self.visible(tool) {
            self.open[side] = false;
        } else {
            self.show(tool);
        }
    }

    /// Docks `tool` on `anchor` (at the end of its buttons, or before `before`) and shows it.
    pub fn move_to(&mut self, tool: Tool, anchor: Anchor, before: Option<Tool>) {
        let from = self.anchor(tool);
        let was_visible = self.visible(tool);
        self.floating.retain(|t| *t != tool);
        self.placements.retain(|(t, _)| *t != tool);
        let index = before.and_then(|b| self.placements.iter().position(|(t, _)| *t == b)).unwrap_or(self.placements.len());
        self.placements.insert(index, (tool, anchor));
        if from != anchor && self.active[from.index()] == Some(tool) {
            // The side it left closes if it was showing it, and will show its first window;
            // from one half of the bottom to the other, the half left stays open: side by side.
            self.active[from.index()] = self.docked(from).first().copied();
            if was_visible && !(from.is_bottom() && anchor.is_bottom()) {
                self.open[from.index()] = false;
            }
        }
        self.show(tool);
    }

    /// Detaches `tool` into a window of its own.
    pub fn float(&mut self, tool: Tool) {
        if self.is_floating(tool) {
            return;
        }
        let anchor = self.anchor(tool);
        self.floating.push(tool);
        if self.active[anchor.index()] == Some(tool) || self.active[anchor.index()].is_none() {
            self.active[anchor.index()] = self.docked(anchor).first().copied();
            if self.active[anchor.index()].is_none() {
                self.open[anchor.index()] = false;
            }
        }
    }

    /// Docks a floating tool window back on its side and shows it.
    pub fn dock(&mut self, tool: Tool) {
        self.floating.retain(|t| *t != tool);
        self.show(tool);
    }

    pub fn geometry(&self, tool: Tool) -> Option<Geometry> {
        self.geometry.iter().find(|(t, _)| *t == tool).map(|(_, g)| *g)
    }

    /// Remembers where a floating window is; true when it changed.
    pub fn set_geometry(&mut self, tool: Tool, geometry: Geometry) -> bool {
        match self.geometry.iter_mut().find(|(t, _)| *t == tool) {
            Some((_, g)) if *g == geometry => false,
            Some((_, g)) => {
                *g = geometry;
                true
            }
            None => {
                self.geometry.push((tool, geometry));
                true
            }
        }
    }

    /// Back to the default layout (sides, nothing floating), keeping what is open.
    pub fn reset(&mut self) {
        let open = std::mem::take(&mut self.open);
        *self = Self::default();
        self.open = open;
        self.open.resize(Anchor::ALL.len(), false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_windows_move_float_and_dock() {
        let mut layout = ToolLayout::default();
        assert!(layout.visible(Tool::Explorer));
        assert!(!layout.visible(Tool::Problems));
        assert_eq!(layout.docked(Anchor::Bottom).first(), Some(&Tool::Problems));

        layout.show(Tool::Build);
        assert!(layout.visible(Tool::Build) && !layout.visible(Tool::Problems));
        layout.toggle(Tool::Build);
        assert!(!layout.is_open(Anchor::Bottom));

        // Problems moves to the right, before the chat; the bottom keeps its other windows.
        layout.move_to(Tool::Problems, Anchor::Right, Some(Tool::Chat));
        assert_eq!(layout.docked(Anchor::Right), vec![Tool::Problems, Tool::Chat]);
        assert!(layout.visible(Tool::Problems));
        assert!(!layout.docked(Anchor::Bottom).contains(&Tool::Problems));

        // Floating: visible, out of its side; the side shows another tool window.
        layout.float(Tool::Problems);
        assert!(layout.is_floating(Tool::Problems) && layout.visible(Tool::Problems));
        assert_eq!(layout.docked(Anchor::Right), vec![Tool::Chat]);
        assert_eq!(layout.active(Anchor::Right), Some(Tool::Chat));
        layout.dock(Tool::Problems);
        assert!(!layout.is_floating(Tool::Problems) && layout.visible(Tool::Problems));
        assert_eq!(layout.anchor(Tool::Problems), Anchor::Right);

        // Saved and read back; a layout from an older version gets the new tool windows.
        assert!(layout.set_geometry(Tool::Problems, Geometry { x: 10.0, y: 20.0, width: 500.0, height: 300.0 }));
        let back = ToolLayout::from_json(&layout.to_json());
        assert_eq!(back, layout);
        let old = ToolLayout::from_json(r#"{"placements":[["Explorer","Bottom"]],"floating":[],"active":[null,null,null],"open":[false,false,true]}"#);
        assert_eq!(old.anchor(Tool::Explorer), Anchor::Bottom);
        assert_eq!(old.anchor(Tool::Chat), Anchor::Right);
        assert_eq!(ToolLayout::from_json("not json"), ToolLayout::default());
    }

    #[test]
    fn the_bottom_splits_left_and_right() {
        let mut layout = ToolLayout::default();
        layout.show(Tool::Problems);
        layout.show(Tool::Run);
        // Run to the right half: the left half keeps showing a tool window, side by side.
        layout.move_to(Tool::Run, Anchor::BottomRight, None);
        assert_eq!(layout.docked(Anchor::BottomRight), vec![Tool::Run]);
        assert!(layout.visible(Tool::Run));
        assert!(layout.is_open(Anchor::Bottom) && layout.is_open(Anchor::BottomRight));
        assert_eq!(layout.active(Anchor::Bottom), Some(Tool::Problems));
        // Hiding one half leaves the other.
        layout.set_open(Anchor::BottomRight, false);
        assert!(layout.is_open(Anchor::Bottom) && !layout.visible(Tool::Run));
        // Back to the left half: the right one is empty, so closed.
        layout.move_to(Tool::Run, Anchor::Bottom, None);
        assert!(layout.visible(Tool::Run) && !layout.is_open(Anchor::BottomRight));
        // Saved and read back.
        layout.move_to(Tool::Terminal, Anchor::BottomRight, None);
        assert_eq!(ToolLayout::from_json(&layout.to_json()), layout);
    }
}
