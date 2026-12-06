//! Live templates in the editor: Tab after an abbreviation (or the template chosen in the
//! completion list, where templates show with their own icon and a preview) expands it; Tab
//! and Shift+Tab then go from one placeholder to the next, a placeholder used twice is edited
//! in both places, Enter or Escape ends the session with the caret at the template's end.
//! The templates and their syntax are `core::livetemplates`; the settings (Features page)
//! turn them off, disable built-in ones and keep the user's own in the database.

use super::app::App;
use super::editor::Doc;
use super::theme::Theme;
use super::{icons, widgets};
use crate::core::buffer::Selection;
use crate::core::db::keys;
use crate::core::livetemplates::{self, Context, Session, Template};
use crate::core::lsp::CompletionItem;
use egui::{Key, Ui};
use std::ops::Range;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Settings > Features.
pub static LIVE_TEMPLATES: AtomicBool = AtomicBool::new(true);

/// The templates in use: the built-in ones not disabled, then the user's.
static TEMPLATES: RwLock<Vec<Template>> = RwLock::new(Vec::new());

/// Marks a completion item as a template (its `raw` value).
const TEMPLATE_KEY: &str = "nextideTemplate";

pub fn set_templates(list: Vec<Template>) {
    *TEMPLATES.write().unwrap_or_else(|p| p.into_inner()) = list;
}

/// The templates offered in a language (none when they are turned off).
pub fn templates_for(language: crate::core::syntax::Language) -> Vec<Template> {
    let Some(key) = livetemplates::language_key(language).filter(|_| LIVE_TEMPLATES.load(Ordering::Relaxed)) else { return Vec::new() };
    TEMPLATES.read().unwrap_or_else(|p| p.into_inner()).iter().filter(|t| t.language == key).cloned().collect()
}

/// The template of a completion item, if it is one.
pub fn template_of(item: &CompletionItem) -> Option<String> {
    item.raw.get(TEMPLATE_KEY).and_then(|v| v.as_str()).map(str::to_string)
}

/// Template items for a completion list (the list filters them as the user types).
pub fn completion_items(language: crate::core::syntax::Language) -> Vec<CompletionItem> {
    templates_for(language)
        .into_iter()
        .map(|t| {
            let preview = livetemplates::expand(&t.body, &Context { indent: String::new(), unit: "    ".into(), class_name: None, test_attribute: String::new() }).text;
            CompletionItem {
                label: t.abbreviation.clone(),
                kind: 15,
                detail: preview,
                // After the server's items of the same rank.
                sort_text: format!("~{}", t.abbreviation),
                filter_text: t.abbreviation.clone(),
                insert_text: t.abbreviation.clone(),
                range: None,
                preselect: false,
                raw: serde_json::json!({ TEMPLATE_KEY: t.abbreviation, "description": t.description }),
            }
        })
        .collect()
}

/// Smart ranking: a template whose abbreviation is exactly what is typed comes first, the
/// others after the code's names.
pub fn ranking_bonus(item: &CompletionItem, typed: &str) -> i32 {
    match template_of(item) {
        Some(abbreviation) if abbreviation == typed => 3_000,
        Some(_) => -400,
        None => 0,
    }
}

/// What the completion list shows at the right of a template.
pub fn description(item: &CompletionItem) -> Option<String> {
    template_of(item)?;
    Some(crate::core::i18n::tr_in("template", item.raw.get("description").and_then(|v| v.as_str()).unwrap_or("Live template")).to_string())
}

impl Doc {
    /// What a template needs to know of the caret's place.
    fn template_context(&mut self, at: usize) -> Context {
        let line = self.buffer.line_col(at).0;
        let indent = self.buffer.indent_of(line);
        let unit = self.indent.clone();
        let text = self.buffer.text();
        let test_attribute = if text.contains("using NUnit") {
            "[Test]".to_string()
        } else if text.contains("Microsoft.VisualStudio.TestTools") {
            "[TestMethod]".to_string()
        } else if text.contains("using Xunit") {
            "[Fact]".to_string()
        } else {
            self.test_attribute.clone().unwrap_or_else(|| "[Fact]".into())
        };
        let (tree, buffer) = self.syntax_tree();
        let class_name = tree.and_then(|tree| livetemplates::enclosing_type(&buffer.rope, tree, at));
        Context { indent, unit, class_name, test_attribute }
    }

    /// Replaces `range` (the abbreviation) with the template and starts filling its
    /// placeholders.
    pub fn expand_template(&mut self, range: Range<usize>, template: &Template) {
        if self.read_only {
            return;
        }
        let context = self.template_context(range.start);
        let expansion = livetemplates::expand(&template.body, &context);
        let before = self.sel;
        self.buffer.begin(before);
        self.buffer.replace(range.clone(), &expansion.text);
        let mut session = Session::new(&expansion, range.start, 0);
        let selection = match session.primary() {
            Some(first) => Selection { anchor: first.start, head: first.end },
            None => Selection::caret(session.end),
        };
        self.buffer.commit(selection, false);
        session.version = self.buffer.version;
        self.sel = selection;
        self.template = (!session.fields.is_empty()).then_some(session);
        self.completion = None;
        self.reveal = true;
    }

    /// Tab after an abbreviation: expands its template. False when there is none.
    pub fn expand_template_at_caret(&mut self) -> bool {
        if !self.sel.is_empty() || self.read_only {
            return false;
        }
        let caret = self.sel.head;
        let word = self.buffer.word_range(caret);
        if word.is_empty() || word.end != caret {
            return false;
        }
        // Not after a member access (`x.for`).
        if word.start > 0 && matches!(self.buffer.char(word.start - 1), Some('.' | ':' | '>')) {
            return false;
        }
        let typed = self.buffer.slice(word.clone());
        let Some(template) = templates_for(self.language).into_iter().find(|t| t.abbreviation == typed) else { return false };
        self.expand_template(word, &template);
        true
    }

    /// Tab, Shift+Tab, Enter and Escape while placeholders are filled. False when the key is
    /// not for the session.
    pub fn template_key(&mut self, key: Key, shift: bool) -> bool {
        let Some(session) = self.template.as_mut() else { return false };
        if session.version != self.buffer.version {
            self.template = None;
            return false;
        }
        match key {
            Key::Tab => {
                let next = if shift { session.current.checked_sub(1) } else { Some(session.current + 1) };
                match next {
                    Some(index) if index < session.fields.len() => {
                        session.current = index;
                        if let Some(range) = session.primary() {
                            self.sel = Selection { anchor: range.start, head: range.end };
                        }
                    }
                    Some(_) => {
                        self.sel = Selection::caret(session.end.min(self.buffer.len_chars()));
                        self.template = None;
                    }
                    None => {}
                }
            }
            Key::Enter | Key::Escape => {
                self.sel = Selection::caret(session.end.min(self.buffer.len_chars()));
                self.template = None;
            }
            _ => return false,
        }
        self.reveal = true;
        true
    }

    /// The keys changed the text: the placeholder being filled follows (its other places are
    /// rewritten); an edit elsewhere ends the session.
    pub fn template_after_edit(&mut self, before: Selection, len_before: usize) {
        let Some(mut session) = self.template.take() else { return };
        if session.version == self.buffer.version {
            self.template = Some(session);
            return;
        }
        let delta = self.buffer.len_chars() as isize - len_before as isize;
        if let Some(selection) = session.follow(&mut self.buffer, before.range(), delta, self.sel) {
            self.sel = selection;
            self.template = Some(session);
        }
    }

    /// The placeholders to paint, while they match the text.
    pub fn template_ranges(&self) -> Vec<(Range<usize>, bool)> {
        self.template.as_ref().filter(|s| s.version == self.buffer.version).map(|s| s.ranges()).unwrap_or_default()
    }
}

/// The colour of a placeholder: the current one stands out.
pub fn placeholder_color(th: &Theme, current: bool) -> egui::Color32 {
    if current { Theme::alpha(th.c.tertiary, 0.30) } else { Theme::alpha(th.c.outline, 0.22) }
}

/// The templates in use, from the settings (built-in ones not disabled, then the user's).
pub fn load(db: &crate::core::db::Database) {
    LIVE_TEMPLATES.store(db.setting_bool(keys::LIVE_TEMPLATES, true), Ordering::Relaxed);
    let disabled: Vec<String> = serde_json::from_str(&db.setting_or(keys::TEMPLATES_DISABLED, "[]")).unwrap_or_default();
    let user: Vec<Template> = serde_json::from_str(&db.setting_or(keys::TEMPLATES_USER, "[]")).unwrap_or_default();
    let mut list: Vec<Template> = livetemplates::builtin().into_iter().filter(|t| !disabled.contains(&format!("{}:{}", t.language, t.abbreviation))).collect();
    // A user template replaces a built-in one with the same abbreviation.
    list.retain(|t| !user.iter().any(|u| u.language == t.language && u.abbreviation == t.abbreviation));
    list.extend(user.into_iter().map(|t| Template { user: true, ..t }));
    // Those of the plugins, unless one of the above has the abbreviation.
    for template in crate::core::plugins::registry().iter().filter(|p| p.active()).flat_map(|p| p.manifest.live_templates.iter()) {
        let template = Template { abbreviation: template.abbreviation.clone(), description: template.description.clone(), body: template.body.clone(), language: template.language.clone(), user: false };
        if !template.abbreviation.is_empty() && !list.iter().any(|t| t.language == template.language && t.abbreviation == template.abbreviation) {
            list.push(template);
        }
    }
    set_templates(list);
}

/// The template being written in the settings.
#[derive(Default)]
pub struct TemplateEditor {
    pub language: usize,
    /// The user template being edited (its index in the user list), or a new one.
    pub editing: Option<(Option<usize>, Template)>,
}

impl App {
    /// The test attribute of the active document's project (xUnit, NUnit, MSTest).
    pub(super) fn track_templates(&mut self) {
        let Some(doc) = self.docs.get(self.active).filter(|d| d.test_attribute.is_none() && d.is_csharp()) else { return };
        let packages: Vec<String> = self.solution.as_ref().and_then(|s| s.project_for_file(&doc.path)).map(|p| p.packages.iter().map(|p| p.id.to_ascii_lowercase()).collect()).unwrap_or_default();
        let attribute = if packages.iter().any(|p| p == "nunit") {
            "[Test]"
        } else if packages.iter().any(|p| p == "mstest.testframework" || p == "mstest") {
            "[TestMethod]"
        } else {
            "[Fact]"
        };
        if let Some(doc) = self.docs.get_mut(self.active) {
            doc.test_attribute = Some(attribute.to_string());
        }
    }

    /// Settings > Features > Live templates.
    pub(super) fn live_template_settings(&mut self, ui: &mut Ui, th: &Theme, setting_row: &dyn Fn(&mut Ui, &str, &str, &mut dyn FnMut(&mut Ui))) {
        let c = th.c;
        ui.add_space(14.0);
        widgets::text(ui, "Live templates", egui::FontId::new(14.0, super::theme::medium()), c.primary);
        ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr("Type an abbreviation and press Tab (or pick it in the completion list, where templates have their own icon): the code is written with placeholders to fill, Tab goes to the next one, Enter or Escape ends.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
        ui.add_space(8.0);
        let mut enabled = LIVE_TEMPLATES.load(Ordering::Relaxed);
        setting_row(ui, "Live templates", "prop, ctor, for, foreach, if, try, test… in C#; fn, log, for in JavaScript; def in Python; and your own.", &mut |ui| {
            widgets::switch(ui, th, &mut enabled);
        });
        if enabled != LIVE_TEMPLATES.load(Ordering::Relaxed) {
            self.db.set_setting_bool(keys::LIVE_TEMPLATES, enabled);
            LIVE_TEMPLATES.store(enabled, Ordering::Relaxed);
        }
        if !enabled {
            return;
        }
        let mut editor = std::mem::take(&mut self.template_editor);
        let (language, language_title) = livetemplates::LANGUAGES[editor.language.min(livetemplates::LANGUAGES.len() - 1)];
        ui.horizontal(|ui| {
            for (index, (_, title)) in livetemplates::LANGUAGES.iter().enumerate() {
                if widgets::chip(ui, th, None, title, index == editor.language).clicked() {
                    editor.language = index;
                    editor.editing = None;
                }
            }
        });
        ui.add_space(6.0);
        let mut disabled: Vec<String> = serde_json::from_str(&self.db.setting_or(keys::TEMPLATES_DISABLED, "[]")).unwrap_or_default();
        let mut user: Vec<Template> = serde_json::from_str(&self.db.setting_or(keys::TEMPLATES_USER, "[]")).unwrap_or_default();
        let mut changed = false;
        let mut remove: Option<usize> = None;
        // The user's templates first, then the built-in ones (each can be turned off).
        let mut rows: Vec<(Template, Option<usize>)> = user.iter().enumerate().filter(|(_, t)| t.language == language).map(|(i, t)| (Template { user: true, ..t.clone() }, Some(i))).collect();
        rows.extend(livetemplates::builtin().into_iter().filter(|t| t.language == language).map(|t| (t, None)));
        egui::ScrollArea::vertical().id_salt("live-templates").min_scrolled_height(300.0).max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
        for (template, user_index) in &rows {
            ui.horizontal(|ui| {
                let key = format!("{}:{}", template.language, template.abbreviation);
                let mut on = !disabled.contains(&key);
                if user_index.is_none() {
                    if widgets::switch(ui, th, &mut on).changed() {
                        if on {
                            disabled.retain(|d| *d != key);
                        } else {
                            disabled.push(key.clone());
                        }
                        changed = true;
                    }
                } else {
                    ui.add_space(4.0);
                    widgets::icon(ui, icons::PERSON, 16.0, c.tertiary).on_hover_text(crate::core::i18n::tr("Your template"));
                }
                ui.add_space(4.0);
                // The abbreviation, what it is, and the first line of the code (all on hover).
                let (rect, response) = ui.allocate_exact_size(egui::vec2((ui.available_width() - if user_index.is_some() { 80.0 } else { 0.0 }).max(100.0), 24.0), egui::Sense::hover());
                let y = rect.center().y;
                let abbreviation_width = widgets::paint_text_clipped(ui, egui::pos2(rect.left(), y), 110.0, &template.abbreviation, widgets::mono(13.0), if on { c.primary } else { c.outline });
                let left = rect.left() + abbreviation_width.max(70.0) + 10.0;
                let description_width = widgets::paint_text_clipped(ui, egui::pos2(left, y), 230.0, crate::core::i18n::tr_in("template", &template.description), widgets::small(), c.on_surface_variant);
                let preview = livetemplates::expand(&template.body, &Context { indent: String::new(), unit: "    ".into(), class_name: None, test_attribute: String::new() }).text;
                let first = preview.lines().next().unwrap_or("").to_string();
                let more = if preview.lines().count() > 1 { " …" } else { "" };
                let code_left = left + description_width + 12.0;
                widgets::paint_text_clipped(ui, egui::pos2(code_left, y), (rect.right() - code_left).max(0.0), &format!("{first}{more}"), widgets::mono(11.5), c.outline);
                response.on_hover_ui(|ui| {
                    ui.label(egui::RichText::new(&preview).font(widgets::mono(12.0)));
                });
                if let Some(index) = user_index {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(ui, th, icons::DELETE, "Remove this template").clicked() {
                            remove = Some(*index);
                        }
                        if widgets::icon_button(ui, th, icons::EDIT, "Edit this template").clicked() {
                            editor.editing = Some((Some(*index), user[*index].clone()));
                        }
                    });
                }
            });
        }
        });
        if let Some(index) = remove {
            user.remove(index);
            editor.editing = None;
            changed = true;
        }
        ui.add_space(6.0);
        match &mut editor.editing {
            None => {
                if widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::ADD), &crate::core::i18n::trf("New {0} template", &[language_title])).clicked() {
                    editor.editing = Some((None, Template { abbreviation: String::new(), description: String::new(), body: String::new(), language: language.to_string(), user: true }));
                }
            }
            Some((index, template)) => {
                let mut save = false;
                let mut cancel = false;
                widgets::card(ui, c.surface_container_high, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        widgets::text_field(ui, th, &mut template.abbreviation, "Abbreviation", None, 140.0, false);
                        widgets::text_field(ui, th, &mut template.description, "Description", None, 320.0, false);
                    });
                    ui.add_space(4.0);
                    ui.add(egui::TextEdit::multiline(&mut template.body).font(widgets::mono(12.5)).desired_rows(5).desired_width(f32::INFINITY).hint_text("for (var $i$ = 0; $i$ < $n=10$; $i$++)\n{\n\t$END$\n}"));
                    ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr("$name$ is a placeholder (its default text is its name), $name=text$ one with another default; the same name twice is edited in both places. $END$ is where the caret ends, $CLASS$ the enclosing type, a tab one indentation step.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    let valid = !template.abbreviation.is_empty() && template.abbreviation.chars().all(|c| c.is_alphanumeric() || c == '_') && !template.body.is_empty();
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(valid, |ui| {
                            if widgets::button(ui, th, widgets::Btn::Filled, None, "Save").clicked() {
                                save = true;
                            }
                        });
                        if widgets::button(ui, th, widgets::Btn::Text, None, "Cancel").clicked() {
                            cancel = true;
                        }
                        if !valid && !template.abbreviation.is_empty() {
                            widgets::text(ui, "The abbreviation is letters, digits or _; the text cannot be empty.", widgets::small(), c.error);
                        }
                    });
                });
                if save {
                    let saved = Template { user: true, ..template.clone() };
                    match index {
                        Some(index) if *index < user.len() => user[*index] = saved,
                        _ => user.push(saved),
                    }
                    changed = true;
                }
                if save || cancel {
                    editor.editing = None;
                }
            }
        }
        if changed {
            self.db.set_setting(keys::TEMPLATES_DISABLED, &serde_json::to_string(&disabled).unwrap_or_default());
            self.db.set_setting(keys::TEMPLATES_USER, &serde_json::to_string(&user).unwrap_or_default());
            load(&self.db);
        }
        self.template_editor = editor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn doc(text: &str) -> Doc {
        set_templates(livetemplates::builtin());
        Doc::from_text(Path::new("/tmp/Greeter.cs"), text)
    }

    #[test]
    fn tab_expands_and_walks_the_placeholders() {
        let mut d = doc("class Greeter\n{\n    void M()\n    {\n        for\n    }\n}\n");
        d.sel = Selection::caret(d.buffer.text().find("for\n").unwrap() + 3);
        assert!(d.expand_template_at_caret());
        assert!(d.buffer.text().contains("        for (var i = 0; i < length; i++)\n        {\n            \n        }\n"), "{}", d.buffer.text());
        assert_eq!(d.buffer.slice(d.sel.range()), "i", "the first placeholder is selected");
        // Typing over it edits its three places.
        let (before, length) = (d.sel, d.buffer.len_chars());
        d.insert("k", true);
        d.template_after_edit(before, length);
        assert!(d.buffer.text().contains("for (var k = 0; k < length; k++)"), "{}", d.buffer.text());
        assert!(d.template_key(Key::Tab, false));
        assert_eq!(d.buffer.slice(d.sel.range()), "length");
        assert!(d.template_key(Key::Tab, true), "Shift+Tab goes back");
        assert_eq!(d.buffer.slice(d.sel.range()), "k");
        // Enter ends with the caret in the loop's block.
        assert!(d.template_key(Key::Enter, false));
        assert!(d.template.is_none());
        let (line, column) = d.caret_line_col();
        assert_eq!((d.buffer.line(line), column), ("            ".to_string(), 12));
        assert!(!d.template_key(Key::Tab, false), "no session any more");
    }

    #[test]
    fn ctor_uses_the_type_name_and_unknown_words_do_nothing() {
        let mut d = doc("public class Greeter\n{\n    ctor\n}\n");
        d.sel = Selection::caret(d.buffer.text().find("ctor").unwrap() + 4);
        assert!(d.expand_template_at_caret());
        assert!(d.buffer.text().contains("    public Greeter()\n    {\n        \n    }"), "{}", d.buffer.text());
        assert!(d.template.is_none(), "no placeholder: the caret is at the end marker");
        let mut d = doc("var x = nothing");
        d.sel = Selection::caret(15);
        assert!(!d.expand_template_at_caret());
        let mut d = doc("x.for");
        d.sel = Selection::caret(5);
        assert!(!d.expand_template_at_caret(), "not after a member access");
    }

    #[test]
    fn completion_items_are_marked_and_ranked() {
        set_templates(livetemplates::builtin());
        let items = completion_items(crate::core::syntax::Language::CSharp);
        let prop = items.iter().find(|i| i.label == "prop").unwrap();
        assert_eq!(template_of(prop).as_deref(), Some("prop"));
        assert_eq!(prop.detail, "public int Name { get; set; }");
        assert_eq!(description(prop).as_deref(), Some("Property with get and set"));
        assert!(ranking_bonus(prop, "prop") > 0 && ranking_bonus(prop, "pr") < 0);
        assert!(completion_items(crate::core::syntax::Language::Json).is_empty());
    }
}
