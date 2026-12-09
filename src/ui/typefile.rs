//! File ⇄ type renames, as in Rider: renaming a C# file named after its type offers to rename
//! the type (through the language server, so usages follow); renaming such a type offers to
//! rename its file; moving a file to another folder ("Move to folder…" of Refactor This)
//! offers to change its namespace to the folder's. One question each time, with "Don't ask
//! again" kept in the settings.

use super::app::App;
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::refactor;
use egui::{Key, Ui};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub enum Offer {
    /// The file was renamed: rename its type `old` to `new` too.
    RenameType { file: PathBuf, old: String, new: String },
    /// The type was renamed to `name`: rename its file to `name.cs`.
    RenameFile { file: PathBuf, name: String },
    /// The file moved: its namespace becomes the folder's.
    Namespace { file: PathBuf, name: String },
}

impl Offer {
    /// The setting that remembers the answer ("ask", "always", "never").
    fn key(&self) -> &'static str {
        match self {
            Offer::RenameType { .. } => keys::RENAME_TYPE_WITH_FILE,
            Offer::RenameFile { .. } => keys::RENAME_FILE_WITH_TYPE,
            Offer::Namespace { .. } => keys::NAMESPACE_ON_MOVE,
        }
    }
}

pub struct OfferDialog {
    pub offer: Offer,
    pub dont_ask: bool,
}

/// "Move to folder…": the folder typed, relative to the project.
pub struct MoveDialog {
    pub file: PathBuf,
    pub project_dir: PathBuf,
    pub folder: String,
    pub focus: bool,
}

fn is_identifier(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn is_csharp(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cs"))
}

impl App {
    fn text_of_file(&self, path: &Path) -> Option<String> {
        match self.doc_index(path) {
            Some(index) => Some(self.docs[index].buffer.text()),
            None => std::fs::read_to_string(path).ok(),
        }
    }

    /// Asks, or does what was answered once and for all.
    fn offer(&mut self, offer: Offer) {
        match self.db.setting_or(offer.key(), "ask").as_str() {
            "always" => self.accept_offer(offer),
            "never" => {}
            _ => self.analysis.offer = Some(OfferDialog { offer, dont_ask: false }),
        }
    }

    /// A file was renamed (explorer): a C# file named after its type offers to rename the type.
    pub(super) fn analysis_file_renamed(&mut self, old: &Path, new: &Path) {
        if !is_csharp(old) || !is_csharp(new) {
            return;
        }
        let (old_stem, new_stem) = (stem(old), stem(new));
        if old_stem == new_stem || !is_identifier(&new_stem) {
            return;
        }
        let Some(text) = self.text_of_file(old).or_else(|| self.text_of_file(new)) else { return };
        if refactor::main_type(&text, &old_stem).is_some_and(|t| t.name == old_stem) {
            self.offer(Offer::RenameType { file: new.to_path_buf(), old: old_stem, new: new_stem });
        }
    }

    /// A symbol is being renamed (Rename dialog): when it is the type its file is named after,
    /// the file's rename is offered once the server has renamed it.
    pub(super) fn analysis_symbol_renamed(&mut self, path: &Path, at: usize, new_name: &str) {
        let Some(index) = self.doc_index(path).filter(|_| is_csharp(path)) else { return };
        let doc = &self.docs[index];
        let word = doc.buffer.slice(doc.buffer.word_range(at));
        let file_stem = stem(path);
        if word == file_stem && new_name != file_stem && refactor::main_type(&doc.buffer.text(), &file_stem).is_some_and(|t| t.name == word) {
            let now = self.ctx.input(|i| i.time);
            self.analysis.type_renamed = Some((path.to_path_buf(), new_name.to_string(), now));
        }
    }

    /// Waits for the type's rename to land in its file, then offers the file's rename.
    pub(super) fn pump_type_rename(&mut self, now: f64) {
        let Some((path, name, since)) = self.analysis.type_renamed.clone() else { return };
        if now - since > 30.0 {
            self.analysis.type_renamed = None;
            return;
        }
        let Some(index) = self.doc_index(&path) else { return };
        if refactor::csharp_top_types(&self.docs[index].buffer.text()).iter().any(|t| t.name == name) {
            self.analysis.type_renamed = None;
            if !path.with_file_name(format!("{name}.cs")).exists() {
                self.offer(Offer::RenameFile { file: path, name });
            }
        } else {
            self.ctx.request_repaint_after_secs(0.3);
        }
    }

    fn accept_offer(&mut self, offer: Offer) {
        match offer {
            Offer::RenameType { file, old, new } => {
                if !self.open_file(&file) {
                    return;
                }
                let Some(index) = self.doc_index(&file) else { return };
                let doc = &self.docs[index];
                let Some(top) = refactor::main_type(&doc.buffer.text(), &old).filter(|t| t.name == old) else { return };
                let at = doc.buffer.rope.byte_to_char(top.name_range.start);
                match self.server_kind(index).filter(|k| self.server_ready(*k)) {
                    Some(_) => self.rename_symbol(&file, at, &new, false),
                    None => self.toast(trf("Renaming {0} needs the C# language server (still loading or not installed): the type keeps its name.", &[&old]), None),
                }
            }
            Offer::RenameFile { file, name } => {
                let target = file.with_file_name(format!("{name}.cs"));
                self.rename_file(&file, &target);
            }
            Offer::Namespace { file, name } => self.change_namespace(&file, &name),
        }
    }

    /// The namespace of a moved file: the server's "Change namespace" refactoring when it offers
    /// one (it updates the usings of the other files), else the file's `namespace X;` line.
    fn change_namespace(&mut self, file: &Path, name: &str) {
        if !self.open_file(file) {
            return;
        }
        let Some(index) = self.doc_index(file) else { return };
        let text = self.docs[index].buffer.text();
        let Some((range, old)) = refactor::file_scoped_namespace_edit(&text, name) else {
            self.toast("The namespace was not changed: the file has no single `namespace X;` line.", None);
            return;
        };
        let kind = self.server_kind(index).filter(|k| self.server_ready(*k));
        if let Some(kind) = kind.filter(|k| self.client(*k).is_some()) {
            self.sync_doc(index);
            let Some(client) = self.client(kind) else { return };
            let doc = &self.docs[index];
            let start = Self::lsp_position(doc, doc.buffer.rope.byte_to_char(range.start));
            let end = Self::lsp_position(doc, doc.buffer.rope.byte_to_char(range.end));
            let id = client.code_actions(file, crate::core::lsp::LspRange { start, end }, &[]);
            let (file, name, version) = (file.to_path_buf(), name.to_string(), doc.buffer.version);
            self.lsp_then(
                kind,
                id,
                Box::new(move |app: &mut App, result| {
                    let Some(index) = app.doc_index(&file).filter(|&i| app.docs[i].buffer.version == version) else { return };
                    let actions = result.map(|v| crate::core::lsp::parse_code_actions(&v)).unwrap_or_default();
                    let wanted = format!("change namespace to '{}'", name.to_lowercase());
                    match actions.into_iter().find(|a| a.title.to_lowercase().starts_with(&wanted)) {
                        Some(action) => {
                            app.toast(trf("Namespace changed to {0} (usages updated by the language server).", &[&name]), None);
                            app.apply_code_action(index, action);
                        }
                        None => app.namespace_line_edit(index, &name),
                    }
                }),
            );
            return;
        }
        let _ = old;
        self.namespace_line_edit(index, name);
    }

    fn namespace_line_edit(&mut self, index: usize, name: &str) {
        let text = self.docs[index].buffer.text();
        let Some((range, old)) = refactor::file_scoped_namespace_edit(&text, name) else { return };
        let new_text = format!("{}{}{}", &text[..range.start], name, &text[range.end..]);
        self.replace_doc_text(index, &new_text);
        self.save_doc(index);
        self.toast(trf("Namespace {0} → {1} in this file (other files may need a using).", &[&old, name]), None);
    }

    /// "Move to folder…" of Refactor This: asks for the folder.
    pub(super) fn open_move_dialog(&mut self, file: &Path) {
        let Some(project) = self.solution.as_ref().and_then(|s| s.project_for_file(file)) else {
            self.toast("This file belongs to no project.", None);
            return;
        };
        let project_dir = project.dir().to_path_buf();
        let folder = file.parent().and_then(|p| p.strip_prefix(&project_dir).ok()).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        self.analysis.move_dialog = Some(MoveDialog { file: file.to_path_buf(), project_dir, folder, focus: true });
    }

    fn move_file_to_folder(&mut self, file: &Path, project_dir: &Path, folder: &str) {
        let relative = folder.trim().trim_matches(['/', '\\']);
        if relative.split(['/', '\\']).any(|part| part == ".." ) {
            self.error("The folder must be inside the project.");
            return;
        }
        let directory = if relative.is_empty() { project_dir.to_path_buf() } else { project_dir.join(relative) };
        let Some(name) = file.file_name() else { return };
        let target = directory.join(name);
        if crate::core::paths::same_path(&target, file) {
            return;
        }
        if let Err(error) = std::fs::create_dir_all(&directory) {
            self.error(trf("Could not create {0}: {1}", &[&directory.display().to_string(), &error.to_string()]));
            return;
        }
        if !self.rename_file(file, &target) || !is_csharp(&target) {
            return;
        }
        let Some(project) = self.solution.as_ref().and_then(|s| s.project_for_file(&target)).map(|p| p.path.clone()) else { return };
        let (dir, root) = refactor::root_namespace(&project);
        let Some(namespace) = refactor::namespace_for(&dir, &root, &target) else { return };
        let text = self.text_of_file(&target).unwrap_or_default();
        if refactor::file_scoped_namespace_edit(&text, &namespace).is_some() {
            self.offer(Offer::Namespace { file: target, name: namespace });
        }
    }

    /// The question and the "Move to folder…" dialog.
    pub(super) fn typefile_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        if let Some(dialog) = self.analysis.offer.as_mut() {
            let (title, message, yes) = match &dialog.offer {
                Offer::RenameType { old, new, .. } => (trf("Rename the type {0}?", &[old]), trf("The file is now {0}.cs. Rename the type {1} to {0} as well? Every usage follows (language server rename).", &[new, old]), "Rename the type"),
                Offer::RenameFile { file, name } => (trf("Rename {0}?", &[file.file_name().and_then(|n| n.to_str()).unwrap_or(tr("the file"))]), trf("The type is now {0}. Rename its file to {0}.cs as well?", &[name]), "Rename the file"),
                Offer::Namespace { name, .. } => (tr("Change the namespace?").to_string(), trf("The file moved to another folder. Change its namespace to {0}? The language server's refactoring updates the usages when it offers one; otherwise only this file's namespace line changes.", &[name]), "Change the namespace"),
            };
            let mut answer: Option<bool> = None;
            egui::Modal::new(egui::Id::unique("nextide-typefile-offer")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    widgets::icon(ui, icons::EDIT_NOTE, 20.0, c.primary);
                    widgets::text(ui, &title, widgets::title(), c.on_surface);
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(egui::RichText::new(&message).font(widgets::body()).color(c.on_surface_variant)).wrap());
                ui.add_space(6.0);
                ui.checkbox(&mut dialog.dont_ask, tr("Don't ask again (Settings > Inspections)"));
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::button(ui, th, widgets::Btn::Filled, None, yes).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                        answer = Some(true);
                    }
                    if widgets::button(ui, th, widgets::Btn::Text, None, "No").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        answer = Some(false);
                    }
                });
            });
            if let Some(yes) = answer {
                if let Some(dialog) = self.analysis.offer.take() {
                    if dialog.dont_ask {
                        self.db.set_setting(dialog.offer.key(), if yes { "always" } else { "never" });
                    }
                    if yes {
                        self.accept_offer(dialog.offer);
                    }
                }
            }
            return;
        }
        if let Some(dialog) = self.analysis.move_dialog.as_mut() {
            let mut answer: Option<bool> = None;
            egui::Modal::new(egui::Id::unique("nextide-move-to-folder")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    widgets::icon(ui, icons::SWAP_HORIZ, 20.0, c.primary);
                    widgets::text(ui, trf("Move {0}", &[dialog.file.file_name().and_then(|n| n.to_str()).unwrap_or("")]), widgets::title(), c.on_surface);
                });
                widgets::text(ui, "Folder, relative to the project (created if needed):", widgets::body(), c.on_surface_variant);
                ui.add_space(4.0);
                let response = widgets::text_field(ui, th, &mut dialog.folder, "Models/Shapes", Some(icons::FOLDER), 0.0, false);
                if dialog.focus {
                    response.request_focus();
                    dialog.focus = false;
                }
                let enter = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::button(ui, th, widgets::Btn::Filled, None, "Move").clicked() || enter {
                        answer = Some(true);
                    }
                    if widgets::button(ui, th, widgets::Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        answer = Some(false);
                    }
                });
            });
            if let Some(yes) = answer {
                if let Some(dialog) = self.analysis.move_dialog.take() {
                    if yes {
                        self.move_file_to_folder(&dialog.file, &dialog.project_dir, &dialog.folder);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_and_offer_settings() {
        assert!(is_identifier("Circle") && is_identifier("_x1") && !is_identifier("2D") && !is_identifier("My File"));
        assert_eq!(Offer::RenameFile { file: PathBuf::new(), name: String::new() }.key(), keys::RENAME_FILE_WITH_TYPE);
    }
}
