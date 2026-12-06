//! The editor's find bar and its replace row: match case, whole word, regular expression and
//! "in selection" options, the match count, next / previous, replace (then the next match)
//! and replace all (one undo step). The matching itself is `core::replace`.

use super::editor::{Doc, Find};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::buffer::Selection;
use crate::core::index::TextSearchOptions;
use crate::core::i18n::trf;
use crate::core::replace::Matcher;
use egui::{Key, KeyboardShortcut, Modifiers, Ui};
use std::ops::Range;
use std::sync::Mutex;

/// Matches highlighted and counted at most.
const MATCH_LIMIT: usize = 5000;

/// The keymap's shortcuts of Find and Replace: inside the bar's fields (where editor commands
/// do not fire) they show or hide the replace row.
static BAR_KEYS: Mutex<(Option<KeyboardShortcut>, Option<KeyboardShortcut>)> = Mutex::new((None, None));

/// Called when the keymap changes.
pub fn set_bar_keys(find: Option<KeyboardShortcut>, replace: Option<KeyboardShortcut>) {
    *BAR_KEYS.lock().unwrap_or_else(|p| p.into_inner()) = (find, replace);
}

fn bar_keys() -> (Option<KeyboardShortcut>, Option<KeyboardShortcut>) {
    *BAR_KEYS.lock().unwrap_or_else(|p| p.into_inner())
}

fn options_key(options: &TextSearchOptions) -> u8 {
    u8::from(options.match_case) | u8::from(options.whole_word) << 1 | u8::from(options.regex) << 2
}

/// Opens the find bar (with its replace row for Replace), keeping the query and options of
/// the previous search. A one-line selection becomes the query; a selection over several
/// lines becomes the scope ("in selection").
pub fn open(doc: &mut Doc, replace: bool) {
    let previous = doc.find.take().unwrap_or_default();
    let selection = doc.sel.range();
    let selected = doc.buffer.slice(selection.clone());
    let multi_line = selected.contains('\n');
    let query = if !selected.is_empty() && !multi_line { selected } else { previous.query.clone() };
    let replace_text = if replace { Some(previous.replace.clone().unwrap_or_default()) } else { None };
    let focus_replace = replace && !query.is_empty();
    doc.find = Some(Find {
        query,
        focus: !focus_replace,
        focus_replace,
        replace: replace_text,
        options: previous.options,
        scope: multi_line.then_some(selection.clone()),
        origin: selection.start,
        ..Default::default()
    });
}

/// Recomputes the matches when the text, the query, the options or the scope changed.
pub fn update(doc: &mut Doc) {
    let Some(find) = &mut doc.find else { return };
    let key = (doc.buffer.version, find.query.clone(), options_key(&find.options), find.scope.clone());
    if find.computed_for == key {
        return;
    }
    find.matches.clear();
    find.error = None;
    if let Some(scope) = &mut find.scope {
        let len = doc.buffer.len_chars();
        *scope = scope.start.min(len)..scope.end.min(len);
    }
    if !find.query.is_empty() {
        match Matcher::new(&find.query, find.options) {
            Ok(matcher) => {
                let rope = &doc.buffer.rope;
                let text = doc.buffer.text();
                let within = match &find.scope {
                    Some(scope) => rope.char_to_byte(scope.start)..rope.char_to_byte(scope.end),
                    None => 0..text.len(),
                };
                find.matches = matcher.find_all(&text, within, MATCH_LIMIT).into_iter().map(|r| rope.byte_to_char(r.start)..rope.byte_to_char(r.end)).collect();
            }
            Err(error) => find.error = Some(error),
        }
    }
    find.computed_for = (doc.buffer.version, find.query.clone(), options_key(&find.options), find.scope.clone());
}

/// Selects the next (or previous) match from the caret, wrapping around.
pub fn step(doc: &mut Doc, forward: bool) {
    update(doc);
    let Some(find) = &doc.find else { return };
    if find.matches.is_empty() {
        return;
    }
    let caret = doc.sel.range();
    let target = if forward {
        find.matches.iter().find(|m| m.start >= caret.end && **m != caret).or(find.matches.first())
    } else {
        find.matches.iter().rev().find(|m| m.end <= caret.start).or(find.matches.last())
    };
    if let Some(target) = target.cloned() {
        doc.sel = Selection { anchor: target.start, head: target.end };
        doc.reveal = true;
    }
}

/// Selects the first match at or after where the search started (while the query is typed).
fn select_from_origin(doc: &mut Doc) {
    update(doc);
    let Some(find) = &doc.find else { return };
    if let Some(target) = find.matches.iter().find(|m| m.start >= find.origin).or(find.matches.first()).cloned() {
        doc.sel = Selection { anchor: target.start, head: target.end };
        doc.reveal = true;
    }
}

/// The matcher of the bar and the replacement text, when both are usable.
fn matcher_and_template(doc: &Doc) -> Option<(Matcher, String)> {
    let find = doc.find.as_ref()?;
    let template = find.replace.clone()?;
    Some((Matcher::new(&find.query, find.options).ok()?, template))
}

/// Replaces the selected match, then selects the next one; when the selection is not a match,
/// only goes to the next one.
pub fn replace_current(doc: &mut Doc) {
    update(doc);
    if doc.read_only {
        return;
    }
    let Some((matcher, template)) = matcher_and_template(doc) else { return };
    let selection = doc.sel.range();
    let is_match = doc.find.as_ref().is_some_and(|f| f.matches.contains(&selection));
    if !is_match {
        step(doc, true);
        return;
    }
    let text = doc.buffer.text();
    let rope = &doc.buffer.rope;
    let bytes = rope.char_to_byte(selection.start)..rope.char_to_byte(selection.end);
    let replacement = matcher.replacement(&text, bytes, &template);
    let inserted = replacement.replace("\r\n", "\n").chars().count();
    let before = doc.sel;
    doc.buffer.begin(before);
    doc.buffer.replace(selection.clone(), &replacement);
    let caret = Selection::caret(selection.start + inserted);
    doc.buffer.commit(caret, false);
    doc.sel = caret;
    shift_scope(doc, selection.end, inserted as isize - selection.len() as isize);
    if let Some(find) = &mut doc.find {
        find.notice = None;
    }
    // The next match after the replacement (never inside the text just inserted).
    update(doc);
    let next = doc.find.as_ref().and_then(|f| f.matches.iter().find(|m| m.start >= caret.head).or(f.matches.first()).cloned());
    if let Some(next) = next {
        doc.sel = Selection { anchor: next.start, head: next.end };
    }
    doc.reveal = true;
}

/// Replaces every match (in the scope) as one undo step. Returns how many were replaced.
pub fn replace_all(doc: &mut Doc) -> usize {
    update(doc);
    if doc.read_only {
        return 0;
    }
    let Some((matcher, template)) = matcher_and_template(doc) else { return 0 };
    let text = doc.buffer.text();
    let rope = &doc.buffer.rope;
    let within = match doc.find.as_ref().and_then(|f| f.scope.clone()) {
        Some(scope) => rope.char_to_byte(scope.start)..rope.char_to_byte(scope.end),
        None => 0..text.len(),
    };
    let edits: Vec<(Range<usize>, String)> = matcher.replace_all(&text, within, &template).into_iter().map(|(r, new)| (rope.byte_to_char(r.start)..rope.byte_to_char(r.end), new)).collect();
    if edits.is_empty() {
        return 0;
    }
    let before = doc.sel;
    let shift = |position: usize| -> usize {
        let delta: isize = edits.iter().filter(|(r, _)| r.end <= position).map(|(r, new)| new.replace("\r\n", "\n").chars().count() as isize - r.len() as isize).sum();
        (position as isize + delta).max(0) as usize
    };
    let after = Selection { anchor: shift(before.anchor), head: shift(before.head) };
    let total: isize = edits.iter().map(|(r, new)| new.replace("\r\n", "\n").chars().count() as isize - r.len() as isize).sum();
    let scope_end = doc.find.as_ref().and_then(|f| f.scope.as_ref().map(|s| s.end));
    doc.buffer.begin(before);
    for (range, new) in edits.iter().rev() {
        doc.buffer.replace(range.clone(), new);
    }
    doc.buffer.commit(after, false);
    doc.sel = Selection::caret(after.head.min(doc.buffer.len_chars()));
    if let Some(end) = scope_end {
        shift_scope(doc, end, total);
    }
    doc.reveal = true;
    edits.len()
}

/// The scope follows an edit that ends at `at` and changes the length by `delta`.
fn shift_scope(doc: &mut Doc, at: usize, delta: isize) {
    if let Some(scope) = doc.find.as_mut().and_then(|f| f.scope.as_mut()) {
        if at <= scope.end {
            scope.end = (scope.end as isize + delta).max(scope.start as isize) as usize;
        }
    }
}

/// An option of the bar: an icon that is filled while on.
fn toggle(ui: &mut Ui, th: &Theme, glyph: &str, tip: &str, on: bool) -> bool {
    let (container, content) = if on { (th.c.primary_container, th.c.on_primary_container) } else { (egui::Color32::TRANSPARENT, th.c.on_surface_variant) };
    widgets::icon_button_tonal(ui, th, glyph, tip, container, content).clicked()
}

/// A field of the bar keeps the focus on Tab (it moves between the two fields instead).
/// True while it has the focus.
fn keep_tab(ui: &Ui, response: &egui::Response) -> bool {
    if !response.has_focus() {
        return false;
    }
    ui.memory_mut(|m| m.set_focus_lock_filter(response.id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false }));
    true
}

/// What a shortcut of the bar was pressed for (inside its fields).
fn pressed(ui: &Ui, shortcut: Option<KeyboardShortcut>) -> bool {
    shortcut.is_some_and(|s| ui.input_mut(|i| i.consume_shortcut(&s)))
}

/// The find bar above the code (and its replace row).
pub fn bar(ui: &mut Ui, th: &Theme, doc: &mut Doc) {
    update(doc);
    let c = th.c;
    let mut close = false;
    let mut step_to = None;
    let mut replace_one = false;
    let mut replace_every = false;
    let mut typed = false;
    let read_only = doc.read_only;
    let multi_line_selection = doc.buffer.slice(doc.sel.range()).contains('\n');
    let selection = doc.sel.range();
    let (find_key, replace_key) = bar_keys();
    let shortcut_text = |s: Option<KeyboardShortcut>| s.map(|s| format!(" ({})", ui.ctx().format_shortcut(&s))).unwrap_or_default();
    let replace_tip = trf("Toggle replace{0}", &[&shortcut_text(replace_key)]);
    egui::Frame::NONE.fill(c.surface_container).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        let Some(find) = &mut doc.find else { return };
        let mut any_focus = false;
        // Escape takes the focus away before the widgets run: the field just left counts.
        let mut left = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let shown = find.replace.is_some();
            if widgets::icon_button(ui, th, if shown { icons::EXPAND_MORE } else { icons::CHEVRON_RIGHT }, &replace_tip).clicked() {
                find.replace = if shown { None } else { Some(String::new()) };
                find.focus_replace = !shown;
                find.focus = shown;
            }
            let response = widgets::text_field(ui, th, &mut find.query, "Find", Some(icons::SEARCH), 300.0, true);
            if find.focus {
                response.request_focus();
                find.focus = false;
            }
            typed = response.changed();
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                step_to = Some(!ui.input(|i| i.modifiers.shift));
                response.request_focus();
            }
            // Tab goes to the replace field (not through the buttons).
            if keep_tab(ui, &response) && find.replace.is_some() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
                find.focus_replace = true;
            }
            any_focus |= response.has_focus();
            left |= response.lost_focus();
            ui.add_space(2.0);
            let mut changed = false;
            if toggle(ui, th, icons::MATCH_CASE, "Match case (Alt+C)", find.options.match_case) {
                find.options.match_case = !find.options.match_case;
                changed = true;
            }
            if toggle(ui, th, icons::MATCH_WORD, "Whole word (Alt+W)", find.options.whole_word) {
                find.options.whole_word = !find.options.whole_word;
                changed = true;
            }
            if toggle(ui, th, icons::REGULAR_EXPRESSION, "Regular expression (Alt+R)", find.options.regex) {
                find.options.regex = !find.options.regex;
                changed = true;
            }
            if find.scope.is_some() || multi_line_selection {
                if toggle(ui, th, icons::SELECT_ALL, "In selection (Alt+L)", find.scope.is_some()) {
                    find.scope = if find.scope.is_some() { None } else { Some(selection.clone()) };
                    changed = true;
                }
            }
            if changed {
                find.focus = true;
                typed = true;
            }
            ui.add_space(4.0);
            let current = find.matches.iter().position(|m| *m == selection).map(|i| i + 1);
            let total = if find.matches.len() >= MATCH_LIMIT { format!("{MATCH_LIMIT}+") } else { find.matches.len().to_string() };
            let (status, color) = if find.query.is_empty() {
                (String::new(), c.on_surface_variant)
            } else if find.error.is_some() {
                ("Invalid".to_string(), c.error)
            } else if find.matches.is_empty() {
                ("No results".to_string(), c.error)
            } else {
                match current {
                    Some(current) => (trf("{0} of {1}", &[&current.to_string(), &total]), c.on_surface_variant),
                    None => (if find.matches.len() == 1 { "1 match".to_string() } else { trf("{0} matches", &[&total]) }, c.on_surface_variant),
                }
            };
            widgets::text(ui, status, widgets::small(), color);
            if widgets::icon_button(ui, th, icons::ARROW_UPWARD, "Previous match (Shift+Enter)").clicked() {
                step_to = Some(false);
            }
            if widgets::icon_button(ui, th, icons::ARROW_DOWNWARD, "Next match (Enter)").clicked() {
                step_to = Some(true);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::icon_button(ui, th, icons::CLOSE, "Close (Esc)").clicked() {
                    close = true;
                }
            });
        });
        if let Some(template) = &mut find.replace {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_space(widgets::dense(32.0) + 4.0);
                let hint = if find.options.regex { "Replace ($1, ${name} for groups)" } else { "Replace" };
                let response = ui.add_enabled_ui(!read_only, |ui| widgets::text_field(ui, th, template, hint, Some(icons::FIND_REPLACE), 300.0, true)).inner;
                if find.focus_replace {
                    response.request_focus();
                    find.focus_replace = false;
                }
                if keep_tab(ui, &response) && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab) || i.consume_key(Modifiers::NONE, Key::Tab)) {
                    find.focus = true;
                }
                if response.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::Enter)) {
                    replace_every = true;
                } else if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    replace_one = true;
                    response.request_focus();
                }
                any_focus |= response.has_focus();
                left |= response.lost_focus();
                ui.add_space(4.0);
                let usable = !read_only && find.error.is_none() && !find.matches.is_empty();
                ui.add_enabled_ui(usable, |ui| {
                    if widgets::button(ui, th, widgets::Btn::Tonal, None, "Replace").on_hover_text("Replace this match and go to the next one (Enter)").clicked() {
                        replace_one = true;
                    }
                    let all = if find.scope.is_some() { "Replace all in selection" } else { "Replace all" };
                    if widgets::button(ui, th, widgets::Btn::Text, None, all).on_hover_text("Replace every match, as one undo step (Ctrl+Alt+Enter)").clicked() {
                        replace_every = true;
                    }
                });
                if read_only {
                    widgets::text(ui, "Read-only: nothing can be replaced", widgets::small(), c.outline);
                } else if let Some(notice) = &find.notice {
                    widgets::text(ui, notice, widgets::small(), c.on_surface_variant);
                }
            });
        }
        if let Some(error) = &find.error {
            ui.horizontal(|ui| {
                ui.add_space(widgets::dense(32.0) + 18.0);
                widgets::icon(ui, icons::ERROR, 14.0, c.error);
                widgets::text(ui, error, widgets::small(), c.error);
            });
        }
        // Keys of the fields: Escape closes; the options; Find / Replace show or hide the row.
        if (any_focus || left) && ui.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        if any_focus {
            let mut changed = true;
            if ui.input_mut(|i| i.consume_key(Modifiers::ALT, Key::C)) {
                find.options.match_case = !find.options.match_case;
            } else if ui.input_mut(|i| i.consume_key(Modifiers::ALT, Key::W)) {
                find.options.whole_word = !find.options.whole_word;
            } else if ui.input_mut(|i| i.consume_key(Modifiers::ALT, Key::R)) {
                find.options.regex = !find.options.regex;
            } else if ui.input_mut(|i| i.consume_key(Modifiers::ALT, Key::L)) && (find.scope.is_some() || multi_line_selection) {
                find.scope = if find.scope.is_some() { None } else { Some(selection.clone()) };
            } else if pressed(ui, replace_key) {
                let shown = find.replace.is_some();
                find.replace = if shown { None } else { Some(String::new()) };
                find.focus_replace = !shown;
                find.focus = shown;
                changed = false;
            } else if pressed(ui, find_key) {
                find.replace = None;
                find.focus = true;
                changed = false;
            } else {
                changed = false;
            }
            typed |= changed;
        }
    });
    if typed {
        select_from_origin(doc);
    }
    if let Some(forward) = step_to {
        step(doc, forward);
    }
    if replace_one {
        replace_current(doc);
    }
    if replace_every {
        let count = replace_all(doc);
        if let Some(find) = &mut doc.find {
            find.notice = Some(match count {
                0 => "Nothing replaced".to_string(),
                1 => "1 occurrence replaced".to_string(),
                n => trf("{0} occurrences replaced", &[&n.to_string()]),
            });
        }
    }
    if close {
        doc.find = None;
        doc.request_focus = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn doc(text: &str) -> Doc {
        Doc::from_text(Path::new("/tmp/Test.cs"), text)
    }

    fn find(doc: &mut Doc, query: &str, replace: &str, options: TextSearchOptions) {
        doc.find = Some(Find { query: query.into(), replace: Some(replace.into()), options, ..Default::default() });
    }

    #[test]
    fn replace_goes_match_by_match_then_all_in_one_undo_step() {
        let mut d = doc("int a = 1; int b = a + a;");
        find(&mut d, "a", "x", TextSearchOptions { whole_word: true, ..Default::default() });
        step(&mut d, true);
        assert_eq!(d.sel.range(), 4..5);
        replace_current(&mut d);
        assert_eq!(d.buffer.text(), "int x = 1; int b = a + a;");
        assert_eq!(d.sel.range(), 19..20, "the next match is selected");
        assert_eq!(replace_all(&mut d), 2);
        assert_eq!(d.buffer.text(), "int x = 1; int b = x + x;");
        d.undo();
        assert_eq!(d.buffer.text(), "int x = 1; int b = a + a;", "replace all is one step");
    }

    #[test]
    fn regex_groups_scope_and_read_only() {
        let mut d = doc("f(1)\nf(2)\nf(3)\n");
        find(&mut d, r"f\((\d)\)", "g($1, $1)", TextSearchOptions { regex: true, ..Default::default() });
        d.find.as_mut().unwrap().scope = Some(5..14);
        update(&mut d);
        assert_eq!(d.find.as_ref().unwrap().matches.len(), 2, "only the selection");
        assert_eq!(replace_all(&mut d), 2);
        assert_eq!(d.buffer.text(), "f(1)\ng(2, 2)\ng(3, 3)\n");
        assert_eq!(d.find.as_ref().unwrap().scope, Some(5..20), "the scope follows the replacement");
        // An invalid pattern is shown, nothing is replaced.
        d.find.as_mut().unwrap().query = "f(".into();
        update(&mut d);
        assert!(d.find.as_ref().unwrap().error.is_some());
        assert_eq!(replace_all(&mut d), 0);
        let mut d = doc("a a");
        d.read_only = true;
        find(&mut d, "a", "b", TextSearchOptions::default());
        assert_eq!(replace_all(&mut d), 0);
        assert_eq!(d.buffer.text(), "a a");
    }

    #[test]
    fn opening_keeps_options_and_takes_the_selection() {
        let mut d = doc("one two\nthree");
        d.sel = Selection { anchor: 4, head: 7 };
        open(&mut d, false);
        assert_eq!(d.find.as_ref().unwrap().query, "two");
        assert!(d.find.as_ref().unwrap().replace.is_none());
        d.find.as_mut().unwrap().options.match_case = true;
        d.sel = Selection { anchor: 0, head: 10 };
        open(&mut d, true);
        let f = d.find.as_ref().unwrap();
        assert_eq!((f.query.as_str(), f.scope.clone(), f.options.match_case, f.replace.as_deref()), ("two", Some(0..10), true, Some("")));
    }
}
