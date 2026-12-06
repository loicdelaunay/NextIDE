//! Settings > Keymap: the preset, and every command (and external tool) with its shortcuts,
//! as in Rider. Shortcuts can be added (the next key press, or two for a chord), removed and
//! reset; a shortcut already used elsewhere is shown with the action that has it, to reassign
//! or cancel. Changes are saved per preset and applied at once to every menu, tooltip and list.

use super::app::App;
use super::icons;
use super::keymap::{self, Action, Command, Keymap, Preset};
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::keybindings::{self, KeyOverrides};
use egui::{Align2, CornerRadius, Event, Sense, Ui, pos2, vec2};

/// The keymap page's state: the search, "find by shortcut" and the shortcut being captured.
#[derive(Default)]
pub struct KeymapEditor {
    query: String,
    /// Find by shortcut: on, and the strokes pressed so far.
    find_mode: bool,
    find: Vec<String>,
    /// A new shortcut being captured for an action, its strokes so far.
    capture: Option<(Action, Vec<String>)>,
}

impl KeymapEditor {
    fn capturing(&self) -> bool {
        self.capture.is_some() || self.find_mode
    }
}

/// While a shortcut is being captured, this frame's key presses are taken before any widget
/// (or the keymap) sees them: Escape, Tab or Ctrl+S become the shortcut instead of acting.
pub(super) fn capture_keys(ctx: &egui::Context, editor: &mut KeymapEditor) {
    if !editor.capturing() {
        return;
    }
    let strokes: Vec<String> = ctx.input_mut(|input| {
        let strokes = input.events.iter().filter_map(|e| match e {
            Event::Key { key, pressed: true, repeat: false, modifiers, .. } => keymap::stroke_label(*key, *modifiers),
            _ => None,
        }).collect();
        input.events.retain(|e| !matches!(e, Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Cut | Event::Paste(_)));
        strokes
    });
    for stroke in strokes {
        // Two strokes make a chord; a third starts again.
        let list = match &mut editor.capture {
            Some((_, list)) => list,
            None => &mut editor.find,
        };
        if list.len() >= 2 {
            list.clear();
        }
        list.push(stroke);
    }
}

/// Groups of the list, in order; a command no group names goes to "Other".
const GROUPS: &[(&str, &[Command])] = {
    use Command::*;
    &[
        ("File", &[NewProject, OpenFolder, Save, SaveAll, CloseTab, Settings]),
        ("Navigation", &[SearchEverywhere, RecentFiles, GoToLine, GoToDefinition, FindUsages, NavigateBack, NavigateForward, NextTab, PreviousTab, TypeHierarchy, CallHierarchy]),
        ("Bookmarks", &[ToggleBookmark, NextBookmark, PreviousBookmark, ShowBookmarks]),
        ("Find and replace", &[Find, Replace, FindNext, FindPrevious, FindInFiles, ReplaceInFiles]),
        ("Editing", &[Undo, Redo, SelectAll, ExtendSelection, ShrinkSelection, DuplicateLine, DeleteLine, ToggleComment, MoveLineUp, MoveLineDown, Format, Complete, ParameterInfo, QuickDocumentation]),
        ("Carets and selection", &[AddCaretAbove, AddCaretBelow, AddNextOccurrence, SkipOccurrence, RemoveLastCaret, SelectAllOccurrences, ColumnSelectUp, ColumnSelectDown, ColumnSelectLeft, ColumnSelectRight, ColumnSelectionMode]),
        ("Folding and view", &[FoldAtCaret, UnfoldAtCaret, ToggleFold, FoldAll, UnfoldAll, ToggleWordWrap]),
        ("Refactoring", &[Rename, ShowActions, RefactorThis, Generate, CodeCleanup]),
        ("Build and run", &[Build, Run, Stop]),
        ("Debugging", &[Debug, StepOver, StepInto, StepOut, RunToCursor, ToggleBreakpoint, Evaluate]),
        ("Tool windows", &[ToggleExplorer, ToggleToolWindows, ToggleTerminal, ToggleChat, GitCommit, ShowTodo]),
    ]
};

const EXTERNAL_TOOLS: &str = "External tools";

/// The actions of the list by group, in display order: (group, actions).
pub(super) fn grouped_actions(tools: &[(String, String)]) -> Vec<(&'static str, Vec<Action>)> {
    let mut groups: Vec<(&'static str, Vec<Action>)> = GROUPS.iter().map(|(title, list)| (*title, list.iter().map(|c| Action::Command(*c)).collect())).collect();
    let other: Vec<Action> = Command::ALL.into_iter().filter(|c| !GROUPS.iter().any(|(_, list)| list.contains(c))).map(Action::Command).collect();
    if !other.is_empty() {
        groups.push(("Other", other));
    }
    if !tools.is_empty() {
        groups.push((EXTERNAL_TOOLS, tools.iter().map(|(id, _)| Action::Tool(id.clone())).collect()));
    }
    groups
}

/// Whether a search ("format doc") matches a title: every word, in any order.
fn matches_query(query: &str, haystack: &str) -> bool {
    let haystack = haystack.to_lowercase();
    query.to_lowercase().split_whitespace().all(|word| haystack.contains(word))
}

/// Whether one of the shortcuts starts with the strokes pressed in "find by shortcut".
fn matches_strokes(strokes: &[String], labels: &[String]) -> bool {
    let wanted = strokes.join(" ");
    labels.iter().any(|label| *label == wanted || label.starts_with(&format!("{wanted} ")))
}

enum Row {
    Header(&'static str),
    Item(Action),
}

enum Change {
    StartCapture(Action),
    Remove(Action, String),
    Reset(Action),
}

impl App {
    /// The keymap with the user's shortcuts of its preset and the external tools; every place
    /// that shows or reads a shortcut goes through it.
    pub(super) fn rebuild_keymap(&mut self) {
        let preset = self.keymap.preset;
        let overrides = KeyOverrides::from_json(&self.db.setting(&keybindings::settings_key(preset.id())).unwrap_or_default());
        self.keymap = Keymap::with_overrides(preset, overrides, self.tool_keys());
        super::editor_replace::set_bar_keys(self.keymap.shortcut(Command::Find), self.keymap.shortcut(Command::Replace));
    }

    /// External tools that can have a shortcut: (id, default shortcuts).
    pub(super) fn tool_keys(&self) -> Vec<keymap::ToolKey> {
        self.plugin_tool_keys()
    }

    /// External tools for the keymap page: (id, title).
    fn tool_titles(&self) -> Vec<(String, String)> {
        let titles = self.plugin_tool_titles();
        self.keymap.tools().iter().map(|t| (t.id.clone(), titles.iter().find(|(id, _)| *id == t.id).map(|(_, title)| title.clone()).unwrap_or_else(|| t.id.clone()))).collect()
    }

    fn save_key_overrides(&mut self, overrides: KeyOverrides) {
        self.db.set_setting(&keybindings::settings_key(self.keymap.preset.id()), &overrides.to_json());
        self.rebuild_keymap();
    }

    /// The name of an action as the keymap page and conflicts show it.
    pub(super) fn action_title(&self, action: &Action) -> String {
        match action {
            Action::Command(command) => crate::core::i18n::tr(command.title()).to_string(),
            Action::Tool(id) => self.tool_titles().into_iter().find(|(i, _)| i == id).map(|(_, t)| t).unwrap_or_else(|| id.clone()),
        }
    }

    pub(super) fn keymap_settings_page(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let mut editor = std::mem::take(&mut self.keymap_editor);

        // The preset.
        let mut preset = self.keymap.preset;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(270.0);
                widgets::text(ui, "Keymap", widgets::label(), c.on_surface);
                ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr("Shortcuts follow the conventions of the selected editor. Your changes are kept for each of them.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let options: Vec<(&str, &str)> = Preset::ALL.iter().map(|p| ("", p.title())).collect();
                let selected = Preset::ALL.iter().position(|p| *p == preset).unwrap_or(0);
                if let Some(clicked) = widgets::segmented(ui, th, &options, selected) {
                    preset = Preset::ALL[clicked];
                }
            });
        });
        if preset != self.keymap.preset {
            editor.capture = None;
            self.set_keymap(preset);
        }
        ui.add_space(8.0);

        // Search by name, find by shortcut, reset all.
        let overridden = !self.keymap.overrides.is_empty();
        let mut reset_all = false;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 270.0).max(160.0);
            if editor.find_mode {
                let (rect, response) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
                ui.painter().rect_stroke(rect, CornerRadius::same(widgets::RADIUS_S), egui::Stroke::new(2.0, c.primary), egui::StrokeKind::Inside);
                ui.painter().text(pos2(rect.left() + 20.0, rect.center().y), Align2::CENTER_CENTER, icons::KEYBOARD, widgets::icon_font(18.0), c.primary);
                let text = if editor.find.is_empty() { crate::core::i18n::tr("Press a shortcut to find its command…").to_string() } else { editor.find.iter().map(|s| keymap::display_shortcut(s)).collect::<Vec<_>>().join(", ") };
                let color = if editor.find.is_empty() { c.on_surface_variant } else { c.on_surface };
                widgets::paint_text_clipped(ui, pos2(rect.left() + 38.0, rect.center().y), rect.width() - 46.0, &text, widgets::body(), color);
                let _ = response.on_hover_text(crate::core::i18n::tr("Every key goes here while this is on, Escape too."));
            } else {
                widgets::text_field(ui, th, &mut editor.query, "Search commands", Some(icons::SEARCH), width, false);
            }
            ui.add_space(6.0);
            let tip = if editor.find_mode { "Back to searching by name" } else { "Find by shortcut: press the keys" };
            if widgets::chip(ui, th, Some(icons::KEYBOARD), "Find by shortcut", editor.find_mode).on_hover_text(crate::core::i18n::tr(tip)).clicked() {
                editor.find_mode = !editor.find_mode;
                editor.find.clear();
                editor.capture = None;
            }
            if editor.find_mode && !editor.find.is_empty() && widgets::icon_button(ui, th, icons::CLOSE, "Clear the keys").clicked() {
                editor.find.clear();
            }
            ui.add_enabled_ui(overridden, |ui| {
                if widgets::button(ui, th, Btn::Text, Some(icons::RESTART_ALT), "Reset all").on_hover_text(crate::core::i18n::trf("Every shortcut back to the {0} keymap", &[self.keymap.preset.title()])).clicked() {
                    reset_all = true;
                }
            });
        });
        if reset_all {
            editor.capture = None;
            self.save_key_overrides(KeyOverrides::default());
            self.toast(crate::core::i18n::trf("Shortcuts reset to the {0} keymap", &[self.keymap.preset.title()]), None);
        }
        ui.add_space(6.0);

        // The shortcut being captured, and its conflicts.
        if let Some((action, strokes)) = editor.capture.clone() {
            let shortcut = strokes.join(" ");
            let conflicts = if strokes.is_empty() { Vec::new() } else { self.keymap.conflicts(&shortcut, &action) };
            let already = self.keymap.action_labels(&action).contains(&shortcut);
            let mut finish: Option<bool> = None; // Some(true) adds, Some(false) cancels
            widgets::card(ui, c.surface_container_highest, |ui| {
                ui.set_width(ui.available_width());
                widgets::text(ui, crate::core::i18n::trf("New shortcut for “{0}”", &[&self.action_title(&action)]), widgets::label(), c.on_surface);
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if strokes.is_empty() {
                        widgets::text(ui, "Press the keys…", widgets::body(), c.primary);
                    }
                    for (index, stroke) in strokes.iter().enumerate() {
                        if index > 0 {
                            widgets::text(ui, "then", widgets::small(), c.on_surface_variant);
                        }
                        widgets::badge(ui, &keymap::display_shortcut(stroke), c.primary_container, c.on_primary_container);
                    }
                });
                ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr("One key with its modifiers, or two in a row for a chord (Ctrl+K Ctrl+D). Escape, Enter and Backspace are keys too: finish with the buttons.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
                if already {
                    widgets::text(ui, "This command already has this shortcut.", widgets::small(), c.on_surface_variant);
                }
                for (other, label) in &conflicts {
                    ui.horizontal(|ui| {
                        widgets::icon(ui, icons::WARNING, 16.0, c.error);
                        widgets::text(ui, crate::core::i18n::trf("{0} is used by “{1}”", &[&keymap::display_shortcut(label), &self.action_title(other)]), widgets::small(), c.error);
                    });
                }
                ui.add_space(4.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok = if conflicts.is_empty() { "Add" } else { "Reassign" };
                    let tip = if conflicts.is_empty() { "Add this shortcut" } else { "Take the shortcut from the other commands and give it to this one" };
                    if ui.add_enabled_ui(!strokes.is_empty() && !already, |ui| widgets::button(ui, th, Btn::Filled, None, ok)).inner.on_hover_text(crate::core::i18n::tr(tip)).clicked() {
                        finish = Some(true);
                    }
                    if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() {
                        finish = Some(false);
                    }
                    if !strokes.is_empty() && widgets::button(ui, th, Btn::Text, None, "Clear").clicked() {
                        if let Some((_, list)) = &mut editor.capture {
                            list.clear();
                        }
                    }
                });
            });
            match finish {
                Some(true) => {
                    let mut overrides = self.keymap.overrides.clone();
                    for (other, label) in &conflicts {
                        overrides.remove(&other.id(), label, &self.keymap.action_labels(other), &self.keymap.default_labels(other));
                    }
                    overrides.add(&action.id(), &shortcut, &self.keymap.action_labels(&action), &self.keymap.default_labels(&action));
                    editor.capture = None;
                    self.save_key_overrides(overrides);
                }
                Some(false) => editor.capture = None,
                None => {}
            }
            ui.add_space(6.0);
        }

        // The list, by group.
        let tools = self.tool_titles();
        let mut rows: Vec<Row> = Vec::new();
        for (group, actions) in grouped_actions(&tools) {
            let shown: Vec<Action> = actions
                .into_iter()
                .filter(|action| {
                    let labels = self.keymap.action_labels(action);
                    if editor.find_mode {
                        editor.find.is_empty() || matches_strokes(&editor.find, &labels)
                    } else {
                        let title = self.action_title(action);
                        matches_query(&editor.query, &format!("{title} {group} {}", labels.join(" ")))
                    }
                })
                .collect();
            if !shown.is_empty() {
                rows.push(Row::Header(group));
                rows.extend(shown.into_iter().map(Row::Item));
            }
        }
        let screen = ui.ctx().content_rect();
        let list_height = ((screen.height() - 240.0).clamp(260.0, 620.0) - if editor.capture.is_some() { 300.0 } else { 170.0 }).max(160.0);
        let mut change: Option<Change> = None;
        if rows.is_empty() {
            ui.add_space(12.0);
            widgets::text(ui, "No command matches.", widgets::body(), c.on_surface_variant);
        }
        let row_height = widgets::dense(30.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("keymap-list").max_height(list_height).auto_shrink([false, true]).show_rows(ui, row_height, rows.len(), |ui, range| {
            for row in &rows[range] {
                match row {
                    Row::Header(group) => {
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_height), Sense::hover());
                        ui.painter().text(pos2(rect.left() + 6.0, rect.bottom() - 6.0), Align2::LEFT_BOTTOM, crate::core::i18n::tr(group).to_uppercase(), widgets::label_small(), c.primary);
                    }
                    Row::Item(action) => {
                        let capturing = editor.capture.as_ref().map(|(a, _)| a == action).unwrap_or(false);
                        let (rect, response) = widgets::row(ui, th, ("keymap-row", action.id()), 30.0, capturing);
                        let modified = self.keymap.overrides.is_overridden(&action.id());
                        let (glyph, editor_only) = match action {
                            Action::Command(command) => (command.icon(), command.is_editor()),
                            Action::Tool(_) => (icons::BUILD, false),
                        };
                        ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), Align2::CENTER_CENTER, glyph, widgets::icon_font(17.0), c.on_surface_variant);
                        let title = self.action_title(action);
                        // Buttons on the right: reset (when changed), add.
                        let mut right = rect.right() - 6.0;
                        let button = |ui: &mut Ui, right: f32, glyph: &str, tip: &str| {
                            let button_rect = egui::Rect::from_center_size(pos2(right - 13.0, rect.center().y), vec2(26.0, 26.0));
                            let response = ui.interact(button_rect, ui.scope_id().with((action.id(), glyph)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(crate::core::i18n::tr(tip));
                            if response.hovered() {
                                ui.painter().rect_filled(button_rect, CornerRadius::same(13), Theme::alpha(c.on_surface, 0.08));
                            }
                            ui.painter().text(button_rect.center(), Align2::CENTER_CENTER, glyph, widgets::icon_font(17.0), c.on_surface_variant);
                            response.clicked()
                        };
                        if button(ui, right, icons::ADD, "Add a shortcut") {
                            change = Some(Change::StartCapture(action.clone()));
                        }
                        right -= 28.0;
                        if modified {
                            if button(ui, right, icons::RESTART_ALT, "Reset to the keymap's shortcuts") {
                                change = Some(Change::Reset(action.clone()));
                            }
                            right -= 28.0;
                        }
                        right -= 4.0;
                        // The shortcuts, each removable with a click.
                        for label in self.keymap.action_labels(action).iter().rev() {
                            let shown = keymap::display_shortcut(label);
                            let width = widgets::text_width(ui, &shown, &widgets::label_small()) + 12.0;
                            let badge = egui::Rect::from_min_size(pos2(right - width, rect.center().y - 10.0), vec2(width, 20.0));
                            let response = ui.interact(badge, ui.scope_id().with((action.id(), label.as_str())), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(crate::core::i18n::trf("Remove {0}", &[&shown]));
                            let (bg, fg) = if response.hovered() { (c.error_container, c.on_error_container) } else { (c.surface_container_highest, c.on_surface) };
                            ui.painter().rect_filled(badge, CornerRadius::same(6), bg);
                            ui.painter().text(badge.center(), Align2::CENTER_CENTER, &shown, widgets::label_small(), fg);
                            if response.clicked() {
                                change = Some(Change::Remove(action.clone(), label.clone()));
                            }
                            right -= width + 6.0;
                        }
                        let title_color = if modified { c.primary } else { c.on_surface };
                        let left = rect.left() + 36.0;
                        widgets::paint_text_clipped(ui, pos2(left, rect.center().y), (right - left - 8.0).max(40.0), &title, widgets::body(), title_color);
                        let scope = if editor_only { "Works while the code editor has the keyboard focus." } else { "Works everywhere in the IDE." };
                        let tip = if modified { crate::core::i18n::trf("{0}\nChanged from the keymap's shortcuts.", &[crate::core::i18n::tr(scope)]) } else { crate::core::i18n::tr(scope).to_string() };
                        let _ = response.on_hover_text(tip);
                    }
                }
            }
        });

        match change {
            Some(Change::StartCapture(action)) => {
                editor.find_mode = false;
                editor.capture = Some((action, Vec::new()));
            }
            Some(Change::Remove(action, label)) => {
                let mut overrides = self.keymap.overrides.clone();
                overrides.remove(&action.id(), &label, &self.keymap.action_labels(&action), &self.keymap.default_labels(&action));
                self.save_key_overrides(overrides);
            }
            Some(Change::Reset(action)) => {
                let mut overrides = self.keymap.overrides.clone();
                overrides.reset(&action.id());
                self.save_key_overrides(overrides);
            }
            None => {}
        }
        if editor.capturing() {
            ui.ctx().request_repaint();
        }
        self.keymap_editor = editor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_is_listed_once_and_searches_match() {
        let groups = grouped_actions(&[("user/grep".into(), "Grep".into())]);
        let listed: Vec<&Action> = groups.iter().flat_map(|(_, actions)| actions).collect();
        for command in Command::ALL {
            assert_eq!(listed.iter().filter(|a| ***a == Action::Command(command)).count(), 1, "{command:?}");
        }
        assert_eq!(groups.last().map(|g| g.0), Some(EXTERNAL_TOOLS));
        assert!(matches_query("doc format", "Format document Editing Shift+Alt+F"));
        assert!(!matches_query("format line", "Format document"));
        let labels = vec!["Ctrl+K Ctrl+D".to_string(), "F7".to_string()];
        assert!(matches_strokes(&["Ctrl+K".into()], &labels));
        assert!(matches_strokes(&["Ctrl+K".into(), "Ctrl+D".into()], &labels));
        assert!(!matches_strokes(&["Ctrl+D".into()], &labels));
        assert!(matches_strokes(&["F7".into()], &labels));
    }
}
