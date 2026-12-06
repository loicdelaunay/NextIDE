//! The merge tool, an editor tab for a conflicted file: each conflict with its two sides
//! (ours, theirs) side by side and a choice (one side, both in either order), the result
//! underneath (editable), then "Save and mark resolved". Follows FalconGit's
//! `src/ui/merge_tool.rs`, on the engine's `git/conflict.rs` (markers, or a 3-way merge of the
//! index stages when the file has none).

use super::app::App;
use super::git::{Act, send};
use super::git_changes::name_of;
use super::git_tabs::{GitTab, tab_path};
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::gitbridge::Done;
use crate::core::i18n::{tr, trf};
use crate::git::conflict::{self, Choice, Segment};
use egui::{Align, CornerRadius, Layout, Rect, Sense, Ui, pos2, vec2};
use std::path::PathBuf;

pub struct MergeTab {
    pub root: PathBuf,
    pub path: String,
    pub segments: Vec<Segment>,
    pub choices: Vec<Choice>,
    pub output: String,
    /// The result was typed in: the choices do not rewrite it any more.
    pub edited: bool,
    pub ours_label: String,
    pub theirs_label: String,
    pub binary: bool,
    pub loaded: bool,
    pub error: Option<String>,
    /// Height of the result, under the conflicts.
    pub output_height: Option<f32>,
}

impl App {
    pub(super) fn git_open_merge(&mut self, relative: &str) {
        let Some(root) = self.git.root.clone() else { return };
        let path = tab_path(&root, "merge", relative);
        let ours_label = self.git.snap.as_ref().map(|s| s.branch_label()).unwrap_or_else(|| tr("ours").into());
        let tab = MergeTab { root: root.clone(), path: relative.to_string(), segments: Vec::new(), choices: Vec::new(), output: String::new(), edited: false, ours_label, theirs_label: tr("theirs").into(), binary: false, loaded: false, error: None, output_height: None };
        self.git_open_tab(path.clone(), trf("{0} (merge)", &[name_of(relative)]), GitTab::Merge(Box::new(tab)));
        let file = relative.to_string();
        self.spawn(move |tx, ctx| {
            let result = (|| -> anyhow::Result<(Vec<Segment>, bool)> {
                let repo = crate::core::gitbridge::open(&root)?;
                let sides = crate::git::ops::conflict_sides(&repo, &file)?;
                if sides.binary {
                    return Ok((Vec::new(), true));
                }
                let text = std::fs::read_to_string(root.join(&file)).unwrap_or_default();
                Ok(if conflict::has_markers(&text) {
                    (conflict::parse(&text), false)
                } else {
                    (conflict::from_sides(sides.base.as_deref().unwrap_or(""), sides.ours.as_deref().unwrap_or(""), sides.theirs.as_deref().unwrap_or("")), false)
                })
            })()
            .map_err(|e| format!("{e:#}"));
            send(tx, ctx, move |app| {
                let Some(GitTab::Merge(tab)) = app.git.tabs.get_mut(&path) else { return };
                tab.loaded = true;
                match result {
                    Ok((segments, binary)) => {
                        let count = segments.iter().filter(|s| matches!(s, Segment::Conflict { .. })).count();
                        if let Some(Segment::Conflict { ours_label, theirs_label, .. }) = segments.iter().find(|s| matches!(s, Segment::Conflict { .. })) {
                            if !ours_label.is_empty() {
                                tab.ours_label = ours_label.clone();
                            }
                            if !theirs_label.is_empty() {
                                tab.theirs_label = theirs_label.clone();
                            }
                        }
                        tab.choices = vec![Choice::Unresolved; count];
                        tab.output = conflict::render(&segments, &tab.choices);
                        tab.segments = segments;
                        tab.binary = binary;
                    }
                    Err(error) => tab.error = Some(error),
                }
            });
        });
    }

    pub(super) fn git_merge_view(&mut self, ui: &mut Ui, th: &Theme, tab: &mut MergeTab, acts: &mut Vec<Act>) {
        let c = th.c;
        let unresolved = tab.choices.iter().filter(|x| **x == Choice::Unresolved).count();
        let mut resolve: Option<Option<String>> = None;
        let mut take_side: Option<bool> = None;
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 8, top: 4, bottom: 4 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::WARNING, 16.0, c.warning);
                widgets::text(ui, trf("Conflicts in {0}", &[&tab.path]), widgets::label(), c.on_surface);
                if tab.loaded && !tab.binary {
                    let text = if unresolved == 0 { tr("every conflict has a choice").to_string() } else { trf("{0} of {1} left", &[&unresolved.to_string(), &tab.choices.len().to_string()]) };
                    widgets::text(ui, text, widgets::small(), if unresolved == 0 { c.success } else { c.outline });
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ready = tab.loaded && !tab.binary && (unresolved == 0 || tab.edited);
                    ui.add_enabled_ui(ready && !self.git.busy(), |ui| {
                        if widgets::button(ui, th, Btn::Filled, Some(icons::CHECK), "Save and mark resolved").clicked() {
                            resolve = Some(Some(tab.output.clone()));
                        }
                    });
                    if widgets::button(ui, th, Btn::Text, None, "All theirs").on_hover_text(trf("Theirs: {0}", &[&tab.theirs_label])).clicked() {
                        if tab.binary {
                            take_side = Some(false);
                        } else {
                            tab.choices.iter_mut().for_each(|x| *x = Choice::Theirs);
                            tab.edited = false;
                        }
                    }
                    if widgets::button(ui, th, Btn::Text, None, "All ours").on_hover_text(trf("Ours: {0}", &[&tab.ours_label])).clicked() {
                        if tab.binary {
                            take_side = Some(true);
                        } else {
                            tab.choices.iter_mut().for_each(|x| *x = Choice::Ours);
                            tab.edited = false;
                        }
                    }
                });
            });
        });
        widgets::divider(ui, th);
        if let Some(error) = &tab.error {
            super::panels::empty_state(ui, th, icons::ERROR, "The conflict cannot be read", error);
        } else if !tab.loaded {
            super::panels::empty_state(ui, th, icons::HOURGLASS_EMPTY, "Reading the conflict…", "");
        } else if tab.binary {
            super::panels::empty_state(ui, th, icons::MEMORY, "Binary file", "Keep one side with \"All ours\" or \"All theirs\".");
        } else {
            let before = tab.choices.clone();
            let full = ui.available_rect_before_wrap();
            let height = tab.output_height.unwrap_or(full.height() * 0.4).clamp(80.0, (full.height() - 120.0).max(80.0));
            let split = full.bottom() - height;
            let (delta, _) = widgets::sash(ui, th, "git-merge-split", Rect::from_min_max(pos2(full.left(), split - 3.0), pos2(full.right(), split + 3.0)), false);
            if delta != 0.0 {
                tab.output_height = Some((height - delta).clamp(80.0, (full.height() - 120.0).max(80.0)));
            }
            let mut top = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(full.min, pos2(full.right(), split - 3.0)).shrink2(vec2(10.0, 4.0))).layout(Layout::top_down(Align::Min)));
            self.git_merge_segments(&mut top, th, tab);
            let bottom_rect = Rect::from_min_max(pos2(full.left(), split + 3.0), full.max).shrink2(vec2(10.0, 4.0));
            let mut bottom = ui.new_child(egui::UiBuilder::new().max_rect(bottom_rect).layout(Layout::top_down(Align::Min)));
            bottom.horizontal(|ui| {
                widgets::text(ui, "RESULT", widgets::label_small(), c.on_surface_variant);
                if tab.edited {
                    widgets::text(ui, "edited by hand", widgets::small(), c.warning);
                    if ui.add(egui::Button::new(egui::RichText::new(tr("Back to the choices")).font(widgets::small()).color(c.primary)).frame(false)).clicked() {
                        tab.edited = false;
                        tab.output = conflict::render(&tab.segments, &tab.choices);
                    }
                }
            });
            let font = widgets::mono(th.editor_font_size - 0.5);
            egui::ScrollArea::both().id_salt(("git-merge-output", &tab.path)).auto_shrink([false, false]).show(&mut bottom, |ui| {
                let response = ui.add(egui::TextEdit::multiline(&mut tab.output).font(font).text_color(c.on_surface).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
                if response.changed() {
                    tab.edited = true;
                }
            });
            ui.allocate_rect(full, Sense::hover());
            if before != tab.choices && !tab.edited {
                tab.output = conflict::render(&tab.segments, &tab.choices);
            }
        }
        let path = tab.path.clone();
        if let Some(content) = resolve {
            let doc = tab_path(&tab.root, "merge", &tab.path);
            acts.push(Box::new(move |app: &mut App| {
                app.git_op_then(tr("Resolve conflict"), move |repo, _| {
                    crate::git::ops::resolve_conflict(repo, &path, content.as_deref())?;
                    Ok(Done::msg(trf("{0} resolved", &[&path])))
                }, move |app: &mut App| {
                    if let Some(index) = app.docs.iter().position(|d| d.path == doc) {
                        app.close_doc(index);
                    }
                });
            }));
        } else if let Some(ours) = take_side {
            acts.push(Box::new(move |app: &mut App| app.git_take_side(path, ours)));
        }
    }

    fn git_merge_segments(&mut self, ui: &mut Ui, th: &Theme, tab: &mut MergeTab) {
        let c = th.c;
        let font = widgets::mono(th.editor_font_size - 0.5);
        egui::ScrollArea::vertical().id_salt(("git-merge-segments", &tab.path)).auto_shrink([false, false]).show(ui, |ui| {
            let mut index = 0;
            let half = ((ui.available_width() - 44.0) / 2.0).max(120.0);
            for segment in &tab.segments {
                match segment {
                    Segment::Common(lines) => {
                        let n = lines.len();
                        let shown: Vec<&String> = if n > 6 { lines.iter().take(2).chain(lines.iter().skip(n - 2)).collect() } else { lines.iter().collect() };
                        for (i, line) in shown.iter().enumerate() {
                            if n > 6 && i == 2 {
                                widgets::text(ui, trf("… {0} unchanged lines …", &[&(n - 4).to_string()]), widgets::small(), c.outline);
                            }
                            widgets::text(ui, line.trim_end_matches(['\n', '\r']).replace('\t', "    "), font.clone(), c.on_surface_variant);
                        }
                    }
                    Segment::Conflict { ours, theirs, .. } => {
                        let i = index;
                        index += 1;
                        let choice = tab.choices[i];
                        egui::Frame::NONE.stroke(egui::Stroke::new(1.0, if choice == Choice::Unresolved { c.warning } else { c.outline_variant })).corner_radius(CornerRadius::same(widgets::RADIUS_S)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                widgets::text(ui, trf("Conflict {0}", &[&(i + 1).to_string()]), widgets::label(), c.on_surface);
                                let options = [("", "Ours"), ("", "Theirs"), ("", "Both"), ("", "Both, theirs first")];
                                let selected = match choice {
                                    Choice::Ours => 0,
                                    Choice::Theirs => 1,
                                    Choice::OursThenTheirs => 2,
                                    Choice::TheirsThenOurs => 3,
                                    _ => usize::MAX,
                                };
                                if let Some(pick) = widgets::segmented(ui, th, &options, selected) {
                                    tab.choices[i] = [Choice::Ours, Choice::Theirs, Choice::OursThenTheirs, Choice::TheirsThenOurs][pick];
                                }
                            });
                            ui.horizontal_top(|ui| {
                                for (label, lines, color, kept) in [
                                    (trf("Ours: {0}", &[&tab.ours_label]), ours, c.info, matches!(choice, Choice::Ours | Choice::OursThenTheirs | Choice::TheirsThenOurs)),
                                    (trf("Theirs: {0}", &[&tab.theirs_label]), theirs, c.tertiary, matches!(choice, Choice::Theirs | Choice::OursThenTheirs | Choice::TheirsThenOurs)),
                                ] {
                                    ui.vertical(|ui| {
                                        ui.set_width(half);
                                        widgets::text(ui, label, widgets::small(), if kept { c.primary } else { c.outline });
                                        egui::Frame::NONE.fill(Theme::alpha(color, if kept { 0.18 } else { 0.07 })).corner_radius(CornerRadius::same(widgets::RADIUS_XS)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                                            ui.set_min_width(half - 12.0);
                                            if lines.is_empty() {
                                                widgets::text(ui, "(nothing)", widgets::small(), c.outline);
                                            }
                                            for line in lines.iter() {
                                                widgets::text(ui, line.trim_end_matches(['\n', '\r']).replace('\t', "    "), font.clone(), c.on_surface);
                                            }
                                        });
                                    });
                                }
                            });
                        });
                        ui.add_space(6.0);
                    }
                }
            }
        });
    }
}
