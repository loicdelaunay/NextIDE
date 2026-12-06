//! The spell checker in the editor: typos of comments, string literals (and identifiers when
//! asked) get a discreet wavy line of their own colour (not counted as problems); Alt+Enter and
//! the context menu offer "Change to …" and "Add to dictionary" (the user's, or the solution's
//! `.nextide/dictionary.dic`). Settings > Inspections switches it on and off.

use super::app::App;
use super::analysis::MarkKind;
use super::editor::{Doc, EditorAction};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::lsp::CodeAction;
use egui::Ui;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub static SPELL_CHECK: AtomicBool = AtomicBool::new(true);
pub static SPELL_IDENTIFIERS: AtomicBool = AtomicBool::new(false);

pub fn load_settings(db: &crate::core::db::Database) {
    SPELL_CHECK.store(db.setting_bool(keys::SPELL_CHECK, true), Ordering::Relaxed);
    SPELL_IDENTIFIERS.store(db.setting_bool(keys::SPELL_IDENTIFIERS, false), Ordering::Relaxed);
}

/// The solution's dictionary file.
pub fn solution_dictionary(root: &Path) -> PathBuf {
    root.join(".nextide").join("dictionary.dic")
}

/// The spelling mark around `at`, and its word.
fn typo_at(doc: &Doc, at: usize) -> Option<(std::ops::Range<usize>, String)> {
    doc.marks.iter().find(|m| m.kind == MarkKind::Spelling && m.range.start <= at && at <= m.range.end).map(|m| (m.range.clone(), doc.buffer.slice(m.range.clone())))
}

/// "Change to …" and "Add to dictionary" in the editor's context menu, on a typo.
pub fn context_menu(ui: &mut Ui, th: &Theme, doc: &Doc, actions: &mut Vec<EditorAction>) {
    let Some((range, word)) = typo_at(doc, doc.sel.head) else { return };
    ui.label(egui::RichText::new(trf("  SPELLING: {0}", &[&word])).font(widgets::label_small()).color(th.c.primary));
    for suggestion in crate::core::spell::suggestions(&word, 3) {
        let replacement = match_case(&word, &suggestion);
        if widgets::menu_item(ui, th, icons::ABC, &trf("Change to '{0}'", &[&replacement]), "", !doc.read_only) {
            actions.push(EditorAction::Spelling { range: range.clone(), replacement: Some(replacement), solution: false });
        }
    }
    if widgets::menu_item(ui, th, icons::ADD, &trf("Add '{0}' to the dictionary", &[&word]), "", true) {
        actions.push(EditorAction::Spelling { range: range.clone(), replacement: None, solution: false });
    }
    if widgets::menu_item(ui, th, icons::ADD, &trf("Add '{0}' to the solution's dictionary", &[&word]), "", true) {
        actions.push(EditorAction::Spelling { range, replacement: None, solution: true });
    }
    ui.separator();
}

/// A suggestion written like the word it replaces (`Teh` → `The`).
fn match_case(word: &str, suggestion: &str) -> String {
    if word.chars().all(|c| c.is_uppercase()) {
        suggestion.to_uppercase()
    } else if word.chars().next().is_some_and(char::is_uppercase) {
        let mut chars = suggestion.chars();
        chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
    } else {
        suggestion.to_string()
    }
}

impl App {
    /// The words of the user's and the solution's dictionaries.
    pub(super) fn spelling_words(&mut self) -> Arc<HashSet<String>> {
        let root = self.solution.as_ref().map(|s| s.root.clone());
        if let Some((cached_root, words)) = &self.analysis.spell_words {
            if *cached_root == root {
                return words.clone();
            }
        }
        let mut words = crate::core::spell::parse_dictionary(&self.db.setting_or(keys::SPELL_WORDS, ""));
        if let Some(root) = &root {
            words.extend(crate::core::spell::parse_dictionary(&std::fs::read_to_string(solution_dictionary(root)).unwrap_or_default()));
        }
        let words = Arc::new(words);
        self.analysis.spell_words = Some((root, words.clone()));
        words
    }

    /// Alt+Enter on a typo.
    pub(super) fn spelling_actions(&self, index: usize, at: usize) -> Vec<CodeAction> {
        let Some(doc) = self.docs.get(index) else { return Vec::new() };
        let Some((range, word)) = typo_at(doc, at) else { return Vec::new() };
        let action = |title: String, kind: &str, raw: Value| {
            let mut raw = raw;
            raw["title"] = json!(title);
            raw["kind"] = json!(kind);
            CodeAction { title, kind: kind.to_string(), preferred: false, fixes_problem: true, raw }
        };
        let mut actions = Vec::new();
        let uri = crate::core::lsp::path_to_uri(&doc.path);
        let (start, end) = (doc.buffer.to_lsp(range.start), doc.buffer.to_lsp(range.end));
        for suggestion in crate::core::spell::suggestions(&word, 3) {
            let replacement = match_case(&word, &suggestion);
            let edit = json!({ "changes": { uri.clone(): [{ "range": { "start": { "line": start.0, "character": start.1 }, "end": { "line": end.0, "character": end.1 } }, "newText": replacement }] } });
            actions.push(action(trf("Typo: change to '{0}'", &[&replacement]), "quickfix.nextide.spelling", json!({ "edit": edit })));
        }
        actions.push(action(trf("Typo: add '{0}' to the dictionary", &[&word]), "quickfix.nextide.spelling", json!({ "nextide": { "action": "spell-add", "word": word, "solution": false, "preview": tr("your dictionary (Settings > Inspections)") } })));
        actions.push(action(trf("Typo: add '{0}' to the solution's dictionary", &[&word]), "quickfix.nextide.spelling", json!({ "nextide": { "action": "spell-add", "word": word, "solution": true, "preview": ".nextide/dictionary.dic" } })));
        actions
    }

    pub(super) fn apply_spelling_action(&mut self, _index: usize, own: &Value) {
        if own.get("action").and_then(Value::as_str) == Some("spell-add") {
            let word = own.get("word").and_then(Value::as_str).unwrap_or("").to_string();
            let solution = own.get("solution").and_then(Value::as_bool).unwrap_or(false);
            self.add_to_dictionary(&word, solution);
        }
    }

    /// The context menu's spelling entries.
    pub(super) fn spelling_editor_action(&mut self, index: usize, range: std::ops::Range<usize>, replacement: Option<String>, solution: bool) {
        match replacement {
            Some(text) => {
                let Some(doc) = self.docs.get_mut(index) else { return };
                let before = doc.sel;
                doc.buffer.begin(before);
                doc.buffer.replace(range.clone(), &text);
                let caret = range.start + text.chars().count();
                doc.buffer.commit(crate::core::buffer::Selection::caret(caret), false);
                doc.sel = crate::core::buffer::Selection::caret(caret);
            }
            None => {
                let word = self.docs.get(index).map(|d| d.buffer.slice(range)).unwrap_or_default();
                self.add_to_dictionary(&word, solution);
            }
        }
    }

    fn add_to_dictionary(&mut self, word: &str, solution: bool) {
        let word = word.trim().to_lowercase();
        if word.is_empty() {
            return;
        }
        if solution {
            let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) else { return };
            let file = solution_dictionary(&root);
            let mut text = std::fs::read_to_string(&file).unwrap_or_default();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&word);
            text.push('\n');
            if let Err(error) = std::fs::create_dir_all(file.parent().unwrap_or(&root)).and_then(|_| std::fs::write(&file, text)) {
                self.error(trf("Could not write {0}: {1}", &[&file.display().to_string(), &error.to_string()]));
                return;
            }
            self.toast(trf("'{0}' added to {1}.", &[&word, &file.display().to_string()]), None);
        } else {
            let mut words = self.db.setting_or(keys::SPELL_WORDS, "");
            if !words.is_empty() && !words.ends_with('\n') {
                words.push('\n');
            }
            words.push_str(&word);
            self.db.set_setting(keys::SPELL_WORDS, &words);
            self.toast(trf("'{0}' added to your dictionary.", &[&word]), None);
        }
        self.analysis.spell_words = None;
        self.analysis_marks_outdated();
    }

    /// Settings > Inspections: the spell checker.
    pub(super) fn spelling_settings(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        widgets::text(ui, "Spell checker", egui::FontId::new(14.0, super::theme::medium()), c.primary);
        ui.add(egui::Label::new(egui::RichText::new(tr("English words of comments and strings (SCOWL word list, ~77,000 words, with suffix rules and programming terms), underlined with a discreet wavy line — not problems. Alt+Enter or a right click on a typo: suggestions, Add to dictionary. Only English is included.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
        ui.add_space(6.0);
        let mut changed = false;
        for (key, title, value, default) in [(keys::SPELL_CHECK, "Check spelling", &SPELL_CHECK, true), (keys::SPELL_IDENTIFIERS, "Also check identifiers (camelCase and snake_case words; noisier)", &SPELL_IDENTIFIERS, false)] {
            let mut on = self.db.setting_bool(key, default);
            ui.horizontal(|ui| {
                if widgets::switch(ui, th, &mut on).changed() {
                    self.db.set_setting_bool(key, on);
                    value.store(on, Ordering::Relaxed);
                    changed = true;
                }
                ui.add_space(6.0);
                widgets::text(ui, title, widgets::label(), c.on_surface);
            });
        }
        ui.add_space(4.0);
        widgets::text(ui, "Your dictionary (one word per line)", widgets::label(), c.on_surface);
        let mut words = self.db.setting_or(keys::SPELL_WORDS, "");
        let response = ui.add(egui::TextEdit::multiline(&mut words).desired_rows(4).desired_width(360.0).font(widgets::mono(12.0)));
        if response.changed() {
            self.db.set_setting(keys::SPELL_WORDS, &words);
            self.analysis.spell_words = None;
            changed = true;
        }
        if let Some(root) = self.solution.as_ref().map(|s| s.root.clone()) {
            widgets::text(ui, trf("The solution's words: {0}", &[&solution_dictionary(&root).display().to_string()]), widgets::small(), c.outline);
        }
        if changed {
            self.analysis_marks_outdated();
        }
        ui.add_space(12.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_keep_the_case() {
        assert_eq!((match_case("Teh", "the"), match_case("TEH", "the"), match_case("teh", "the")), ("The".to_string(), "THE".to_string(), "the".to_string()));
    }
}
