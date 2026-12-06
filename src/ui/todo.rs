//! The TODO tool window, as in Rider: every TODO / FIXME / HACK / BUG / NOTE comment of the
//! solution (patterns in Settings > Inspections), grouped by project and file, with a filter,
//! a toggle per pattern and their counts. Scanned off the UI thread, refreshed on save.

use super::app::App;
use super::icons;
use super::panels::empty_state;
use super::theme::Theme;
use super::widgets;
use crate::core::db::keys;
use crate::core::i18n::{tr, trf};
use crate::core::todo::{self, TodoItem};
use egui::{Color32, Ui, pos2, vec2};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Default)]
pub struct TodoView {
    pub items: Arc<Vec<TodoItem>>,
    pub scanning: bool,
    /// The solution folder the items were found in.
    pub root: Option<PathBuf>,
    pub filter: String,
    /// Patterns switched off (lower case).
    pub hidden: BTreeSet<String>,
    /// Projects (their folder) and files folded.
    pub collapsed: HashSet<PathBuf>,
    pub selected: Option<usize>,
    cancel: Arc<AtomicBool>,
}

enum Row {
    Project { name: String, dir: PathBuf, count: usize },
    File { path: PathBuf, count: usize },
    Item(usize),
}

/// Colour of a pattern's badge: FIXME and BUG as errors, HACK as a warning, NOTE quieter.
pub fn kind_color(th: &Theme, kind: &str) -> Color32 {
    match kind.to_ascii_uppercase().as_str() {
        "FIXME" | "BUG" => th.c.error,
        "HACK" | "XXX" => th.c.warning,
        "NOTE" => th.c.tertiary,
        _ => th.c.primary,
    }
}

impl App {
    pub(super) fn todo_patterns(&self) -> Vec<String> {
        todo::parse_patterns(&self.db.setting_or(keys::TODO_PATTERNS, todo::DEFAULT_PATTERNS))
    }

    /// Scans the whole solution again (off the UI thread).
    pub(super) fn scan_todos(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        let view = &mut self.analysis.todo;
        view.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        view.cancel = Arc::new(AtomicBool::new(false));
        view.scanning = true;
        view.root = Some(solution.root.clone());
        let cancel = view.cancel.clone();
        let patterns = self.todo_patterns();
        self.spawn(move |tx, _| {
            let items = todo::scan(&solution.root, &patterns, &cancel);
            if !cancel.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| {
                    app.analysis.todo.items = Arc::new(items);
                    app.analysis.todo.scanning = false;
                    app.analysis.todo.selected = None;
                })));
            }
        });
    }

    /// A file was saved: its TODO comments are read again.
    pub(super) fn todo_file_saved(&mut self, path: &Path) {
        let root = self.solution.as_ref().map(|s| s.root.clone());
        if self.analysis.todo.root.is_none() || self.analysis.todo.root != root || self.analysis.todo.scanning {
            return;
        }
        let patterns = self.todo_patterns();
        let path = path.to_path_buf();
        self.spawn(move |tx, _| {
            let found = todo::scan_file(&path, &patterns);
            let _ = tx.send(super::app::Msg::Analysis(Box::new(move |app: &mut App| {
                let mut items: Vec<TodoItem> = app.analysis.todo.items.iter().filter(|i| !crate::core::paths::same_path(&i.path, &path)).cloned().collect();
                items.extend(found);
                items.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
                app.analysis.todo.items = Arc::new(items);
                app.analysis.todo.selected = None;
            })));
        });
    }

    pub(super) fn todo_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let Some(solution) = self.solution.clone() else {
            empty_state(ui, &th, icons::CHECKLIST, "No solution is open", "TODO, FIXME, HACK, BUG and NOTE comments of the solution are listed here.");
            return;
        };
        if self.analysis.todo.root.as_deref() != Some(solution.root.as_path()) && !self.analysis.todo.scanning {
            self.scan_todos();
        }
        let patterns = self.todo_patterns();
        let items = self.analysis.todo.items.clone();
        let mut rescan = false;
        let mut settings = false;

        // Header: filter, a toggle per pattern with its count, refresh.
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(10.0);
            let view = &mut self.analysis.todo;
            widgets::text_field(ui, &th, &mut view.filter, "Filter", Some(icons::FILTER_LIST), 220.0, false);
            ui.add_space(6.0);
            for pattern in &patterns {
                let count = items.iter().filter(|i| i.kind.eq_ignore_ascii_case(pattern)).count();
                let key = pattern.to_ascii_lowercase();
                let on = !view.hidden.contains(&key);
                if widgets::chip(ui, &th, None, &format!("{pattern}  {count}"), on).on_hover_text(if on { trf("Hide the {0} comments", &[pattern]) } else { trf("Show the {0} comments", &[pattern]) }).clicked() {
                    if on {
                        view.hidden.insert(key);
                    } else {
                        view.hidden.remove(&key);
                    }
                }
            }
            if view.scanning {
                ui.spinner();
            }
            if widgets::icon_button(ui, &th, icons::REFRESH, "Scan the solution again").clicked() {
                rescan = true;
            }
            if widgets::icon_button(ui, &th, icons::TUNE, "Patterns (Settings > Inspections)").clicked() {
                settings = true;
            }
        });
        ui.add_space(4.0);

        let view = &self.analysis.todo;
        let filter = view.filter.trim().to_lowercase();
        let visible: Vec<usize> = (0..items.len())
            .filter(|&i| {
                let item = &items[i];
                !view.hidden.contains(&item.kind.to_ascii_lowercase())
                    && (filter.is_empty() || item.text.to_lowercase().contains(&filter) || item.path.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains(&filter)))
            })
            .collect();

        if visible.is_empty() {
            let detail = if view.scanning {
                "Looking for TODO comments…".to_string()
            } else if items.is_empty() {
                trf("No {0} comment in the solution.", &[&patterns.join(", ")])
            } else {
                "No comment matches the filter or the patterns shown.".to_string()
            };
            empty_state(ui, &th, icons::CHECKLIST, "No TODO comments", &detail);
        } else {
            // Project › file › comment, with counts; folded groups keep their header.
            let mut rows: Vec<Row> = Vec::new();
            let project_of = |path: &Path| solution.project_for_file(path).map(|p| (p.name.clone(), p.dir().to_path_buf())).unwrap_or_else(|| (tr("Other files").to_string(), solution.root.clone()));
            let mut groups: Vec<((String, PathBuf), Vec<usize>)> = Vec::new();
            for &i in &visible {
                let key = project_of(&items[i].path);
                match groups.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, list)) => list.push(i),
                    None => groups.push((key, vec![i])),
                }
            }
            groups.sort_by(|a, b| a.0.0.cmp(&b.0.0));
            for ((name, dir), list) in groups {
                rows.push(Row::Project { name, dir: dir.clone(), count: list.len() });
                if view.collapsed.contains(&dir) {
                    continue;
                }
                let mut index = 0;
                while index < list.len() {
                    let path = items[list[index]].path.clone();
                    let count = list[index..].iter().take_while(|&&i| items[i].path == path).count();
                    let folded = view.collapsed.contains(&path);
                    rows.push(Row::File { path, count });
                    if !folded {
                        rows.extend(list[index..index + count].iter().map(|&i| Row::Item(i)));
                    }
                    index += count;
                }
            }

            let mut open: Option<usize> = None;
            let mut toggle: Option<PathBuf> = None;
            let selected = view.selected;
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt("todo-list").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
                for (offset, row) in rows[range.clone()].iter().enumerate() {
                    match row {
                        Row::Project { name, dir, count } => {
                            let (rect, response) = widgets::row(ui, &th, ("todo-project", range.start + offset), 24.0, false);
                            let folded = view.collapsed.contains(dir);
                            widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(18.0, 18.0)), if folded { icons::CHEVRON_RIGHT } else { icons::EXPAND_MORE }, 16.0, c.on_surface_variant);
                            widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 36.0, rect.center().y), vec2(18.0, 18.0)), icons::DEPLOYED_CODE, 16.0, c.primary);
                            let width = widgets::paint_text_clipped(ui, pos2(rect.left() + 50.0, rect.center().y), rect.width() - 120.0, name, widgets::label(), c.on_surface);
                            widgets::paint_text_clipped(ui, pos2(rect.left() + 58.0 + width, rect.center().y), 80.0, &count.to_string(), widgets::small(), c.outline);
                            if response.clicked() {
                                toggle = Some(dir.clone());
                            }
                        }
                        Row::File { path, count } => {
                            let (rect, response) = widgets::row(ui, &th, ("todo-file", range.start + offset), 24.0, false);
                            let folded = view.collapsed.contains(path);
                            widgets::paint_icon(ui, egui::Rect::from_center_size(pos2(rect.left() + 34.0, rect.center().y), vec2(18.0, 18.0)), if folded { icons::CHEVRON_RIGHT } else { icons::EXPAND_MORE }, 16.0, c.on_surface_variant);
                            super::fileicons::paint(ui.painter(), pos2(rect.left() + 54.0, rect.center().y), 15.0, path, false);
                            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                            let width = widgets::paint_text_clipped(ui, pos2(rect.left() + 68.0, rect.center().y), rect.width() * 0.4, &name, widgets::body(), c.on_surface);
                            let folder = path.parent().and_then(|p| p.strip_prefix(&solution.root).ok()).map(|p| p.display().to_string()).unwrap_or_default();
                            let count_text = format!("{count}  {folder}");
                            widgets::paint_text_clipped(ui, pos2(rect.left() + 76.0 + width, rect.center().y), rect.width() - width - 90.0, &count_text, widgets::small(), c.outline);
                            if response.clicked() {
                                toggle = Some(path.clone());
                            }
                        }
                        Row::Item(index) => {
                            let item = &items[*index];
                            let (rect, response) = widgets::row(ui, &th, ("todo-item", *index), 24.0, selected == Some(*index));
                            let color = kind_color(&th, &item.kind);
                            ui.painter().circle_filled(pos2(rect.left() + 58.0, rect.center().y), 3.5, color);
                            let location = format!(":{}", item.line);
                            let width = widgets::paint_text_clipped(ui, pos2(rect.left() + 70.0, rect.center().y), rect.width() - 140.0, &item.text, widgets::mono(12.0), color);
                            widgets::paint_text_clipped(ui, pos2(rect.left() + 80.0 + width, rect.center().y), 70.0, &location, widgets::small(), c.outline);
                            let response = response.on_hover_text(format!("{}:{}\n{}", item.path.display(), item.line, item.text));
                            if response.clicked() {
                                open = Some(*index);
                            }
                            response.context_menu(|ui| {
                                if widgets::menu_item(ui, &th, icons::OPEN_IN_NEW, "Go to the comment", "", true) {
                                    open = Some(*index);
                                }
                                if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy text", "", true) {
                                    ui.ctx().copy_text(item.text.clone());
                                }
                                if widgets::menu_item(ui, &th, icons::CONTENT_COPY, "Copy location", "", true) {
                                    ui.ctx().copy_text(format!("{}:{}", item.path.display(), item.line));
                                }
                            });
                        }
                    }
                }
            });
            if let Some(key) = toggle {
                let collapsed = &mut self.analysis.todo.collapsed;
                if !collapsed.remove(&key) {
                    collapsed.insert(key);
                }
            }
            if let Some(index) = open {
                self.analysis.todo.selected = Some(index);
                let item = items[index].clone();
                self.open_at(&item.path, item.line, item.column, item.length);
            }
        }
        if rescan {
            self.scan_todos();
        }
        if settings {
            self.open_settings(super::dialogs::SettingsTab::Inspections);
        }
    }
}
