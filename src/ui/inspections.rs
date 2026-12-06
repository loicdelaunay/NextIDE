//! Inspections: Settings > Inspections (TODO patterns, the scope of Roslyn's analysis,
//! NextIDE's own inspections, code cleanup, file ⇄ type renames), NextIDE's inspections run on
//! the C# files no language server analyses, and the ways to quiet a diagnostic: its severity
//! written to `.editorconfig`, `#pragma warning disable` around its line (Problems window
//! context menu, Alt+Enter).

use super::app::App;
use super::editor::CodePreview;
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::build::Severity;
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::inspections::{self, INSPECTIONS};
use crate::core::lsp::CodeAction;
use egui::{Align, Layout, Ui};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

/// Scope of Roslyn's analyzers and compiler diagnostics: 0 open files, 1 whole solution, 2 off.
pub static ANALYZER_SCOPE: AtomicU8 = AtomicU8::new(0);
pub static COMPILER_SCOPE: AtomicU8 = AtomicU8::new(1);
/// NextIDE's inspections switched off (bit i for INSPECTIONS[i]).
pub static DISABLED: AtomicU32 = AtomicU32::new(0);

const SCOPES: [(&str, &str); 3] = [("openFiles", "Open files"), ("fullSolution", "Whole solution"), ("none", "Off")];

/// Reads the settings into the statics (at start-up, before the servers start).
pub fn load_settings(db: &crate::core::db::Database) {
    let scope = |key: &str, fallback: u8| SCOPES.iter().position(|(id, _)| db.setting(key).as_deref() == Some(id)).map(|i| i as u8).unwrap_or(fallback);
    ANALYZER_SCOPE.store(scope(keys::ANALYZER_SCOPE, 0), Ordering::Relaxed);
    COMPILER_SCOPE.store(scope(keys::COMPILER_SCOPE, 1), Ordering::Relaxed);
    DISABLED.store(db.setting(keys::DISABLED_INSPECTIONS).and_then(|v| v.parse().ok()).unwrap_or(0), Ordering::Relaxed);
}

/// Roslyn's `csharp|background_analysis` options, as chosen in Settings > Inspections.
pub fn background_analysis() -> Value {
    let id = |value: &AtomicU8| SCOPES[(value.load(Ordering::Relaxed) as usize).min(2)].0;
    json!({ "csharp|background_analysis": { "dotnet_analyzer_diagnostics_scope": id(&ANALYZER_SCOPE), "dotnet_compiler_diagnostics_scope": id(&COMPILER_SCOPE) } })
}

/// What the Problems window's menu asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum ProblemAction {
    Severity { file: PathBuf, code: String },
    Pragma { file: PathBuf, line: usize, code: String },
    Disable(String),
}

/// "Configure severity…", "Suppress with #pragma", "Disable inspection" in the context menu of
/// a problem (C# files; `line` 1-based).
pub fn problem_menu(ui: &mut Ui, th: &Theme, path: Option<&Path>, code: &str, line: usize) -> Option<ProblemAction> {
    let path = path.filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cs")))?;
    let mut chosen = None;
    if let Some(index) = INSPECTIONS.iter().position(|i| i.id == code) {
        ui.separator();
        if widgets::menu_item(ui, th, icons::VISIBILITY_OFF, &trf("Disable inspection {0} ({1})", &[code, tr(INSPECTIONS[index].title)]), "", true) {
            chosen = Some(ProblemAction::Disable(code.to_string()));
        }
    } else if inspections::configurable(code) {
        ui.separator();
        if widgets::menu_item(ui, th, icons::TUNE, &trf("Configure {0} severity (.editorconfig)…", &[code]), "", true) {
            chosen = Some(ProblemAction::Severity { file: path.to_path_buf(), code: code.to_string() });
        }
        if widgets::menu_item(ui, th, icons::CODE_OFF, &trf("Suppress {0} with #pragma", &[code]), "", line > 0) {
            chosen = Some(ProblemAction::Pragma { file: path.to_path_buf(), line, code: code.to_string() });
        }
    }
    chosen
}

/// The .editorconfig a severity goes to: the nearest one above the file inside the solution,
/// else (created) at the solution's root.
fn editorconfig_for(file: &Path, root: &Path) -> PathBuf {
    let mut dir = file.parent();
    while let Some(current) = dir {
        let candidate = current.join(".editorconfig");
        if candidate.is_file() {
            return candidate;
        }
        if current == root || !current.starts_with(root) {
            break;
        }
        dir = current.parent();
    }
    root.join(".editorconfig")
}

fn own_action(title: String, kind: &str, raw: Value) -> CodeAction {
    let mut raw = raw;
    raw["title"] = json!(title);
    raw["kind"] = json!(kind);
    CodeAction { title, kind: kind.to_string(), preferred: false, fixes_problem: true, raw }
}

impl App {
    /// NextIDE's entries of Alt+Enter at `at`: severity and #pragma for the C# problems of the
    /// line, "Disable inspection" for NextIDE's own.
    pub(super) fn own_code_actions(&self, index: usize, at: usize) -> Vec<CodeAction> {
        let Some(doc) = self.docs.get(index) else { return Vec::new() };
        let mut actions = Vec::new();
        let (line, _) = doc.buffer.line_col(at);
        let mut seen = Vec::new();
        for diagnostic in doc.diagnostics.iter().filter(|d| d.line == line + 1) {
            if seen.contains(&diagnostic.code) {
                continue;
            }
            seen.push(diagnostic.code.clone());
            let code = diagnostic.code.as_str();
            if let Some(inspection) = INSPECTIONS.iter().find(|i| i.id == code) {
                let raw = json!({ "nextide": { "action": "disable", "code": code, "preview": tr("Settings > Inspections") } });
                actions.push(own_action(trf("Disable inspection {0} ({1})", &[code, tr(inspection.title)]), "quickfix.nextide.configure", raw));
            } else if doc.is_csharp() && inspections::configurable(code) {
                let raw = json!({ "nextide": { "action": "severity", "code": code, "preview": ".editorconfig" } });
                actions.push(own_action(trf("Configure {0} severity (.editorconfig)…", &[code]), "quickfix.nextide.configure", raw));
                let text = doc.buffer.text();
                if let Some(((before_at, before), (after_at, after))) = inspections::pragma_edits(&text, line, code) {
                    let position = |byte: usize| {
                        let (l, c) = doc.buffer.to_lsp(doc.buffer.rope.byte_to_char(byte.min(text.len())));
                        json!({ "line": l, "character": c })
                    };
                    let uri = crate::core::lsp::path_to_uri(&doc.path);
                    let edit = json!({ "changes": { uri: [
                        { "range": { "start": position(before_at), "end": position(before_at) }, "newText": before },
                        { "range": { "start": position(after_at), "end": position(after_at) }, "newText": after },
                    ] } });
                    actions.push(own_action(trf("Suppress {0} with #pragma", &[code]), "quickfix.nextide.suppress", json!({ "edit": edit })));
                }
            }
        }
        actions.extend(self.spelling_actions(index, at));
        actions
    }

    /// An entry of `own_code_actions` chosen. False when it is not one of NextIDE's.
    pub(super) fn apply_own_action(&mut self, index: usize, action: &CodeAction) -> bool {
        if !action.kind.starts_with("quickfix.nextide") {
            return false;
        }
        if let Some(edit) = action.raw.get("edit") {
            self.apply_workspace_edit(&edit.clone());
            return true;
        }
        let Some(own) = action.raw.get("nextide") else { return true };
        let code = own.get("code").and_then(Value::as_str).unwrap_or("").to_string();
        match own.get("action").and_then(Value::as_str) {
            Some("severity") => {
                if let Some(path) = self.docs.get(index).map(|d| d.path.clone()) {
                    self.apply_problem_action(ProblemAction::Severity { file: path, code });
                }
            }
            Some("disable") => self.apply_problem_action(ProblemAction::Disable(code)),
            Some(_) => self.apply_spelling_action(index, own),
            None => {}
        }
        true
    }

    /// The preview of one of NextIDE's markers (what it changes, in words).
    pub(super) fn own_action_preview(action: &CodeAction) -> Option<CodePreview> {
        let note = action.raw.pointer("/nextide/preview").and_then(Value::as_str)?;
        Some(CodePreview::Ready { lines: Vec::new(), others: vec![(note.to_string(), 1)], resolved: action.raw.clone() })
    }

    pub(super) fn apply_problem_action(&mut self, action: ProblemAction) {
        match action {
            ProblemAction::Severity { file, code } => {
                let root = self.solution.as_ref().map(|s| s.root.clone()).or_else(|| file.parent().map(Path::to_path_buf)).unwrap_or_default();
                self.analysis.severity = Some((editorconfig_for(&file, &root), code));
            }
            ProblemAction::Pragma { file, line, code } => {
                if !self.open_file(&file) {
                    return;
                }
                let Some(index) = self.doc_index(&file) else { return };
                let text = self.docs[index].buffer.text();
                let Some(((before_at, before), (after_at, after))) = inspections::pragma_edits(&text, line.saturating_sub(1), &code) else { return };
                let new_text = format!("{}{}{}{}{}", &text[..before_at], before, &text[before_at..after_at], after, &text[after_at..]);
                self.replace_doc_text(index, &new_text);
                self.toast(trf("{0} suppressed on line {1} (#pragma warning disable / restore).", &[&code, &line.to_string()]), None);
            }
            ProblemAction::Disable(code) => {
                let Some(position) = INSPECTIONS.iter().position(|i| i.id == code) else { return };
                let bits = DISABLED.load(Ordering::Relaxed) | (1 << position);
                self.set_disabled_inspections(bits);
                self.toast(trf("Inspection {0} disabled (Settings > Inspections).", &[&code]), None);
            }
        }
    }

    fn set_disabled_inspections(&mut self, bits: u32) {
        DISABLED.store(bits, Ordering::Relaxed);
        self.db.set_setting(keys::DISABLED_INSPECTIONS, &bits.to_string());
        self.analysis.inspected.clear();
    }

    /// Writes the chosen severity of a diagnostic to its .editorconfig.
    fn write_severity(&mut self, editorconfig: &Path, code: &str, severity: &str) {
        let text = std::fs::read_to_string(editorconfig).unwrap_or_default();
        let updated = inspections::set_severity(&text, code, severity);
        if let Err(error) = std::fs::write(editorconfig, &updated) {
            self.error(trf("Could not write {0}: {1}", &[&editorconfig.display().to_string(), &error.to_string()]));
            return;
        }
        if let Some(index) = self.doc_index(editorconfig) {
            self.replace_doc_text(index, &updated);
            self.docs[index].buffer.mark_saved();
        }
        self.files_changed(&[editorconfig.to_path_buf()]);
        self.workspace_outdated = true;
        for doc in &mut self.docs {
            doc.diagnostics_pulled_version = None;
        }
        self.toast(trf("{0}: severity {1} in {2}.", &[code, severity, &editorconfig.display().to_string()]), None);
    }

    /// NextIDE's inspections of the open C# files that no language server analyses.
    pub(super) fn pump_inspections(&mut self, now: f64) {
        let disabled = DISABLED.load(Ordering::Relaxed);
        for index in 0..self.docs.len() {
            let doc = &self.docs[index];
            if !doc.is_csharp() || doc.media.is_some() || doc.read_only {
                continue;
            }
            let served = self.server_kind(index).is_some_and(|k| self.server_ready(k));
            if served || disabled == (1 << INSPECTIONS.len()) - 1 {
                // The server's analysis replaces NextIDE's.
                if self.docs[index].diagnostic_sources.remove(NEXTIDE_SOURCE).is_some() {
                    self.docs[index].resolve_diagnostics();
                }
                self.analysis.inspected.remove(&self.docs[index].path);
                continue;
            }
            let version = doc.buffer.version;
            if self.analysis.inspected.get(&doc.path) == Some(&version) {
                continue;
            }
            if now - doc.last_edit_time < 0.5 {
                self.ctx.request_repaint_after_secs(0.3);
                continue;
            }
            let path = doc.path.clone();
            let text = doc.buffer.text();
            self.analysis.inspected.insert(path.clone(), version);
            self.spawn(move |tx, _| {
                let found = inspections::inspect_csharp(&text, disabled);
                let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| {
                    if let Some(doc) = app.doc_index(&path).map(|i| &mut app.docs[i]).filter(|d| d.buffer.version == version) {
                        doc.diagnostic_sources.insert(NEXTIDE_SOURCE.to_string(), found);
                        doc.resolve_diagnostics();
                    }
                })));
            });
        }
    }

    /// The severity chooser (Alt+Enter or the Problems window's menu).
    pub(super) fn severity_dialog_ui(&mut self, ui: &mut Ui, th: &Theme) {
        let Some((editorconfig, code)) = self.analysis.severity.clone() else { return };
        let c = th.c;
        let mut chosen: Option<Option<&str>> = None;
        egui::Modal::new(egui::Id::unique("nextide-configure-severity")).frame(widgets::dialog_frame(th)).show(ui.ctx(), |ui| {
            ui.set_width(460.0);
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::TUNE, 20.0, c.primary);
                widgets::text(ui, trf("Severity of {0}", &[&code]), widgets::title(), c.on_surface);
            });
            ui.add(egui::Label::new(egui::RichText::new(trf("Written as dotnet_diagnostic.{0}.severity in {1}. The language server and builds follow it.", &[&code, &editorconfig.display().to_string()])).font(widgets::small()).color(c.on_surface_variant)).wrap());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for severity in inspections::SEVERITIES {
                    if widgets::button(ui, th, widgets::Btn::Tonal, None, severity).clicked() {
                        chosen = Some(Some(severity));
                    }
                }
            });
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, th, widgets::Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    chosen = Some(None);
                }
            });
        });
        match chosen {
            Some(Some(severity)) => {
                self.analysis.severity = None;
                self.write_severity(&editorconfig, &code, severity);
            }
            Some(None) => self.analysis.severity = None,
            None => {}
        }
    }

    pub(super) fn inspections_settings_page(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let heading = |ui: &mut Ui, text: &str, detail: &str| {
            widgets::text(ui, text, egui::FontId::new(14.0, super::theme::medium()), c.primary);
            if !detail.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(tr(detail)).font(widgets::small()).color(c.on_surface_variant)).wrap());
            }
            ui.add_space(6.0);
        };

        // TODO comments.
        heading(ui, "TODO comments", "Words listed by the TODO window and tinted in the editor: whole words, any case, inside comments only.");
        let mut patterns = self.db.setting_or(keys::TODO_PATTERNS, crate::core::todo::DEFAULT_PATTERNS);
        let before = patterns.clone();
        ui.horizontal(|ui| {
            widgets::text_field(ui, th, &mut patterns, "TODO, FIXME, HACK, BUG, NOTE", Some(super::icons::CHECKLIST), 360.0, false);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, th, widgets::Btn::Text, None, "Default").clicked() {
                    patterns = crate::core::todo::DEFAULT_PATTERNS.to_string();
                }
            });
        });
        if patterns != before {
            self.db.set_setting(keys::TODO_PATTERNS, &patterns);
            // Scanned again with the new words when the window is next shown.
            self.analysis.todo.root = None;
            self.analysis_marks_outdated();
        }
        ui.add_space(12.0);

        // Roslyn's analysis.
        heading(ui, ".NET analysis (C# language server)", "What Roslyn analyses in the background: the Problems window lists the problems of the whole solution only when the scope is the whole solution (slower on big solutions).");
        for (title, value, key) in [("Analyzers (code style, CA rules…)", &ANALYZER_SCOPE, keys::ANALYZER_SCOPE), ("Compiler errors and warnings", &COMPILER_SCOPE, keys::COMPILER_SCOPE)] {
            let current = value.load(Ordering::Relaxed) as usize;
            let mut selected = current;
            ui.horizontal(|ui| {
                ui.add_sized([260.0, 20.0], egui::Label::new(egui::RichText::new(tr(title)).font(widgets::label()).color(c.on_surface)));
                for (index, (_, label)) in SCOPES.iter().enumerate() {
                    ui.radio_value(&mut selected, index, tr(label));
                }
            });
            if selected != current {
                value.store(selected as u8, Ordering::Relaxed);
                self.db.set_setting(key, SCOPES[selected].0);
                if let Some(client) = &self.lsp {
                    client.change_settings(Self::with_inlay_settings(crate::core::toolchain::ServerKind::CSharp, Value::Null));
                }
                self.workspace_outdated = true;
            }
        }
        widgets::text(ui, "Severities of single diagnostics: right click a problem in the Problems window, or Alt+Enter on it.", widgets::small(), c.outline);
        ui.add_space(12.0);

        // NextIDE's inspections.
        heading(ui, "NextIDE inspections", "Computed from the syntax tree for C# files the language server does not analyse (not installed, still loading): listed in the Problems window with their NX code.");
        let mut bits = DISABLED.load(Ordering::Relaxed);
        for (index, inspection) in INSPECTIONS.iter().enumerate() {
            let mut on = inspections::enabled(bits, index);
            ui.horizontal(|ui| {
                if widgets::switch(ui, th, &mut on).changed() {
                    bits ^= 1 << index;
                }
                ui.add_space(6.0);
                widgets::text(ui, inspection.id, widgets::mono(12.0), c.on_surface_variant);
                widgets::text(ui, inspection.title, widgets::label(), c.on_surface);
                let (glyph, color) = match inspection.severity {
                    Severity::Error => (icons::ERROR, c.error),
                    Severity::Warning => (icons::WARNING, c.warning),
                    _ => (icons::INFO, c.primary),
                };
                widgets::icon(ui, glyph, 15.0, color);
            });
            ui.horizontal(|ui| {
                ui.add_space(52.0);
                ui.add(egui::Label::new(egui::RichText::new(tr(inspection.description)).font(widgets::small()).color(c.outline)).wrap());
            });
        }
        if bits != DISABLED.load(Ordering::Relaxed) {
            self.set_disabled_inspections(bits);
        }
        ui.add_space(12.0);

        self.spelling_settings(ui, th);

        // Code cleanup.
        heading(ui, "Code cleanup", "Profiles are chosen and made in the Code cleanup dialog (Edit menu). On save, a profile's editor steps run (organize usings, formatter, through the language server); dotnet format steps only run from the dialog.");
        let profiles = crate::core::cleanup::profiles(&self.db.setting_or(keys::CLEANUP_PROFILES, ""));
        let current = self.db.setting_or(keys::CLEANUP_ON_SAVE, "");
        let mut chosen = current.clone();
        ui.horizontal(|ui| {
            widgets::text(ui, "Run code cleanup on save", widgets::label(), c.on_surface);
            egui::ComboBox::from_id_salt("cleanup-on-save").selected_text(if chosen.is_empty() { tr("Off").to_string() } else { tr(&chosen).to_string() }).width(240.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut chosen, String::new(), tr("Off"));
                for profile in &profiles {
                    ui.selectable_value(&mut chosen, profile.name.clone(), tr(&profile.name));
                }
            });
        });
        if chosen != current {
            self.db.set_setting(keys::CLEANUP_ON_SAVE, &chosen);
        }
        ui.add_space(12.0);

        // File ⇄ type renames.
        heading(ui, "File and type renames", "Questions asked when a C# file named after its type is renamed (and the other way round), and when a file moves to another folder.");
        for (key, title) in [(keys::RENAME_TYPE_WITH_FILE, "Renaming a file renames its type"), (keys::RENAME_FILE_WITH_TYPE, "Renaming a type renames its file"), (keys::NAMESPACE_ON_MOVE, "Moving a file changes its namespace")] {
            let current = self.db.setting_or(key, "ask");
            let mut value = current.clone();
            ui.horizontal(|ui| {
                ui.add_sized([300.0, 20.0], egui::Label::new(egui::RichText::new(tr(title)).font(widgets::label()).color(c.on_surface)));
                for (option, label) in [("ask", "Ask"), ("always", "Always"), ("never", "Never")] {
                    ui.radio_value(&mut value, option.to_string(), tr(label));
                }
            });
            if value != current {
                self.db.set_setting(key, &value);
            }
        }
        ui.add_space(12.0);
    }
}

/// Source name of NextIDE's inspections among a document's diagnostics.
pub const NEXTIDE_SOURCE: &str = "nextide";
