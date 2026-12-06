//! The Assembly Explorer tool window: the assemblies a .NET project references (its NuGet
//! packages and the framework's reference assemblies), expandable to namespaces › types ›
//! members; a type opens decompiled to C# in a read-only tab. Decompilation is ILSpy's command
//! line (`ilspycmd`), installed on demand into `workspace/tools/ilspycmd` (Settings > SDKs >
//! .NET too); listings and decompiled types are cached per assembly and modification time.

use super::app::{App, Msg};
use super::icons;
use super::panels::empty_state;
use super::theme::Theme;
use super::widgets;
use crate::core::decompiler::{self, Assembly, TypeEntry};
use crate::core::i18n::{tr, trf};
use crate::core::syntax::{Language, SymbolKind};
use egui::{Rect, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A member of a decompiled type: name, kind, 1-based line in the decompiled file.
type Member = (String, SymbolKind, usize);

#[derive(Default)]
pub struct AssembliesView {
    pub project: Option<PathBuf>,
    pub assemblies: Option<Result<Vec<Assembly>, String>>,
    pub loading: bool,
    pub filter: String,
    /// Keys of the expanded rows ("a|<dll>", "n|<dll>|<namespace>", "t|<dll>|<type>").
    pub expanded: HashSet<String>,
    /// Types of each assembly, listed by ilspycmd (cached by path and modification time).
    pub types: HashMap<PathBuf, (Option<std::time::SystemTime>, Result<Vec<TypeEntry>, String>)>,
    pub listing: HashSet<PathBuf>,
    /// Decompiled types: the cache file and its members.
    pub decompiled: HashMap<(PathBuf, String), (PathBuf, Vec<Member>)>,
    pub decompiling: HashSet<(PathBuf, String)>,
}

enum Row {
    Assembly(usize),
    Namespace { dll: PathBuf, name: String, count: usize },
    Type { dll: PathBuf, entry: TypeEntry },
    Member { dll: PathBuf, entry: TypeEntry, member: Member },
    Note(String),
}

fn mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

impl App {
    pub(super) fn install_decompiler(&mut self) {
        let paths = self.paths.clone();
        self.run_tool(tr("Install ILSpy (ilspycmd)"), false, move |env, sink| decompiler::install_ilspy(env, &paths, move |line, is_error| sink(line, is_error)));
    }

    fn load_assemblies(&mut self, project: PathBuf) {
        let view = &mut self.analysis.assemblies;
        view.project = Some(project.clone());
        view.loading = true;
        let root = self.env.active().map(|i| i.root);
        self.spawn(move |tx, _| {
            let result = decompiler::project_assemblies(&project, root.as_deref());
            let _ = tx.send(Msg::Analysis(Box::new(move |app: &mut App| {
                let view = &mut app.analysis.assemblies;
                if view.project.as_deref() == Some(project.as_path()) {
                    view.assemblies = Some(result);
                    view.loading = false;
                }
            })));
        });
    }

    fn list_assembly_types(&mut self, dll: PathBuf) {
        let Some(ilspy) = decompiler::ilspy_executable(&self.paths) else { return };
        let view = &mut self.analysis.assemblies;
        if view.listing.contains(&dll) || view.types.get(&dll).is_some_and(|(time, _)| *time == mtime(&dll)) {
            return;
        }
        view.listing.insert(dll.clone());
        let env = self.env.clone();
        self.spawn(move |tx, _| {
            let result = decompiler::list_types(&env, &ilspy, &dll);
            let _ = tx.send(Msg::Analysis(Box::new(move |app: &mut App| {
                let view = &mut app.analysis.assemblies;
                view.listing.remove(&dll);
                view.types.insert(dll.clone(), (mtime(&dll), result));
            })));
        });
    }

    /// Decompiles a type (cached) and opens it in a read-only tab, at `line` when given.
    pub(super) fn decompile_type(&mut self, dll: PathBuf, type_name: String, line: Option<usize>) {
        let key = (dll.clone(), type_name.clone());
        if let Some((file, _)) = self.analysis.assemblies.decompiled.get(&key).filter(|(f, _)| f.is_file()).cloned() {
            self.open_decompiled(&file, line);
            return;
        }
        let Some(ilspy) = decompiler::ilspy_executable(&self.paths) else {
            self.toast("ILSpy's command line is not installed: Install it in the Assembly Explorer or Settings > SDKs > .NET.", None);
            return;
        };
        if !self.analysis.assemblies.decompiling.insert(key.clone()) {
            return;
        }
        let env = self.env.clone();
        let file = decompiler::cache_file(&self.paths, &dll, &type_name);
        self.toast(trf("Decompiling {0}…", &[&type_name]), None);
        self.spawn(move |tx, _| {
            let result = if file.is_file() {
                std::fs::read_to_string(&file).map_err(|e| e.to_string())
            } else {
                decompiler::decompile(&env, &ilspy, &dll, &type_name).and_then(|text| {
                    let header = format!("// Decompiled with ILSpy (ilspycmd) from {}\n", dll.display());
                    let text = format!("{header}{text}");
                    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
                    std::fs::write(&file, &text).map_err(|e| e.to_string())?;
                    Ok(text)
                })
            };
            let members: Vec<Member> = result.as_ref().map(|text| crate::core::syntax::extract_symbols(Language::CSharp, text).into_iter().filter(|s| !s.kind.is_type() || s.depth > 0).map(|s| (s.name, s.kind, s.line)).collect()).unwrap_or_default();
            let _ = tx.send(Msg::Analysis(Box::new(move |app: &mut App| {
                app.analysis.assemblies.decompiling.remove(&key);
                match result {
                    Ok(_) => {
                        app.analysis.assemblies.decompiled.insert(key, (file.clone(), members));
                        app.open_decompiled(&file, line);
                    }
                    Err(error) => app.error(error),
                }
            })));
        });
    }

    fn open_decompiled(&mut self, file: &Path, line: Option<usize>) {
        if self.open_file(file) {
            if let Some(doc) = self.active_doc() {
                doc.read_only = true;
                if let Some(line) = line {
                    doc.goto(line, 0, 0);
                }
            }
        }
    }

    /// "Decompile with ILSpy" in the header of a metadata tab (Go to definition on a framework
    /// or package type): the same type decompiled by ILSpy.
    pub(super) fn decompile_metadata_doc(&mut self, path: &Path) {
        let Some(index) = self.doc_index(path) else { return };
        match decompiler::metadata_source_info(&self.docs[index].buffer.text()) {
            Some((dll, type_name)) if dll.is_file() => self.decompile_type(dll, type_name, None),
            Some((dll, _)) => self.toast(trf("{0} is not on this machine.", &[&dll.display().to_string()]), None),
            None => self.toast("This file does not say which assembly it comes from.", None),
        }
    }

    pub(super) fn assemblies_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        let Some(solution) = self.solution.clone() else {
            empty_state(ui, &th, icons::LIBRARY_BOOKS, "No solution is open", "The assemblies of a .NET project are listed here, and their types decompiled with ILSpy.");
            return;
        };
        let projects: Vec<PathBuf> = solution.projects.iter().filter(|p| p.is_dotnet() && p.path.extension().is_some_and(|e| e == "csproj" || e == "fsproj" || e == "vbproj")).map(|p| p.path.clone()).collect();
        if projects.is_empty() {
            empty_state(ui, &th, icons::LIBRARY_BOOKS, "No .NET project", "The Assembly Explorer lists the assemblies of .NET projects.");
            return;
        }
        // The project of the active file, else the first.
        if self.analysis.assemblies.project.is_none() && !self.analysis.assemblies.loading {
            let active = self.docs.get(self.active).and_then(|d| solution.project_for_file(&d.path)).map(|p| p.path.clone()).filter(|p| projects.contains(p));
            self.load_assemblies(active.unwrap_or_else(|| projects[0].clone()));
        }
        let installed = decompiler::ilspy_executable(&self.paths).is_some();
        let mut chosen: Option<PathBuf> = None;
        let mut install = false;
        let mut refresh = false;
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(10.0);
            let current = self.analysis.assemblies.project.clone();
            let label = current.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            egui::ComboBox::from_id_salt("assemblies-project").selected_text(label).width(200.0).show_ui(ui, |ui| {
                for project in &projects {
                    let name = project.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    if ui.selectable_label(current.as_ref() == Some(project), name).clicked() {
                        chosen = Some(project.clone());
                    }
                }
            });
            let width = (ui.available_width() - 40.0).clamp(140.0, 260.0);
            widgets::text_field(ui, &th, &mut self.analysis.assemblies.filter, "Filter", Some(icons::FILTER_LIST), width, false);
            if widgets::icon_button(ui, &th, icons::REFRESH, "Read the project's assemblies again").clicked() {
                refresh = true;
            }
            if self.analysis.assemblies.loading {
                ui.spinner();
            }
        });
        if !installed {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                widgets::icon(ui, icons::INFO, 16.0, c.primary);
                ui.add(egui::Label::new(egui::RichText::new(tr("Types are listed and decompiled by ILSpy's command line (ilspycmd), not installed yet.")).font(widgets::small()).color(c.on_surface_variant)).wrap());
            });
            ui.horizontal(|ui| {
                ui.add_space(34.0);
                let busy = self.sdk.busy_tool.is_some();
                if ui.add_enabled_ui(!busy, |ui| widgets::button(ui, &th, widgets::Btn::Tonal, Some(icons::DOWNLOAD), "Install")).inner.on_hover_text(tr("dotnet tool install ilspycmd --tool-path workspace/tools/ilspycmd (from nuget.org)")).clicked() {
                    install = true;
                }
                if busy {
                    ui.spinner();
                }
            });
        }
        ui.add_space(4.0);
        let view = &self.analysis.assemblies;
        let filter = view.filter.trim().to_lowercase();
        let mut rows: Vec<Row> = Vec::new();
        let mut wanted_listings: Vec<PathBuf> = Vec::new();
        match &view.assemblies {
            None => {}
            Some(Err(error)) => rows.push(Row::Note(error.clone())),
            Some(Ok(assemblies)) => {
                for (index, assembly) in assemblies.iter().enumerate() {
                    let key = format!("a|{}", assembly.path.display());
                    let types = view.types.get(&assembly.path).map(|(_, t)| t);
                    let type_match = |t: &TypeEntry| filter.is_empty() || t.full_name.to_lowercase().contains(&filter);
                    let name_match = filter.is_empty() || assembly.name.to_lowercase().contains(&filter) || types.is_some_and(|t| t.as_ref().is_ok_and(|t| t.iter().any(type_match)));
                    if !name_match {
                        continue;
                    }
                    rows.push(Row::Assembly(index));
                    if !view.expanded.contains(&key) {
                        continue;
                    }
                    match types {
                        None if !installed => rows.push(Row::Note("Install ILSpy's command line to list the types.".into())),
                        None => {
                            wanted_listings.push(assembly.path.clone());
                            rows.push(Row::Note("Listing the types…".into()));
                        }
                        Some(Err(error)) => rows.push(Row::Note(error.clone())),
                        Some(Ok(types)) => {
                            let types: Vec<&TypeEntry> = types.iter().filter(|t| type_match(t) || assembly.name.to_lowercase().contains(&filter)).collect();
                            let mut start = 0;
                            while start < types.len() {
                                let namespace = types[start].namespace().to_string();
                                let count = types[start..].iter().take_while(|t| t.namespace() == namespace).count();
                                let ns_key = format!("n|{}|{namespace}", assembly.path.display());
                                rows.push(Row::Namespace { dll: assembly.path.clone(), name: namespace.clone(), count });
                                if view.expanded.contains(&ns_key) || !filter.is_empty() {
                                    for entry in &types[start..start + count] {
                                        rows.push(Row::Type { dll: assembly.path.clone(), entry: (*entry).clone() });
                                        let type_key = format!("t|{}|{}", assembly.path.display(), entry.full_name);
                                        if view.expanded.contains(&type_key) {
                                            match view.decompiled.get(&(assembly.path.clone(), entry.top_level().to_string())) {
                                                Some((_, members)) => {
                                                    for member in members {
                                                        rows.push(Row::Member { dll: assembly.path.clone(), entry: (*entry).clone(), member: member.clone() });
                                                    }
                                                }
                                                None => rows.push(Row::Note("Decompiling…".into())),
                                            }
                                        }
                                    }
                                }
                                start += count;
                            }
                        }
                    }
                }
            }
        }
        let mut toggle: Option<String> = None;
        let mut open: Option<(PathBuf, String, Option<usize>)> = None;
        let assemblies = match &view.assemblies {
            Some(Ok(list)) => list.clone(),
            _ => Vec::new(),
        };
        if rows.is_empty() && !view.loading {
            empty_state(ui, &th, icons::LIBRARY_BOOKS, "No assembly", if filter.is_empty() { "The project references no assembly (or is not restored)." } else { "Nothing matches the filter." });
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("assemblies-tree").auto_shrink([false, false]).show_rows(ui, widgets::dense(24.0), rows.len(), |ui, range| {
            for (offset, row) in rows[range.clone()].iter().enumerate() {
                let (rect, response) = widgets::row(ui, &th, ("assembly-row", range.start + offset), 24.0, false);
                let chevron = |depth: f32, expanded: bool, ui: &Ui| {
                    widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 16.0 + depth * 18.0, rect.center().y), vec2(18.0, 18.0)), if expanded { icons::EXPAND_MORE } else { icons::CHEVRON_RIGHT }, 16.0, c.on_surface_variant);
                };
                let label = |depth: f32, glyph: &str, color: egui::Color32, text: &str, detail: &str, ui: &Ui| {
                    let x = rect.left() + 34.0 + depth * 18.0;
                    widgets::paint_icon(ui, Rect::from_center_size(pos2(x, rect.center().y), vec2(18.0, 18.0)), glyph, 15.0, color);
                    let width = widgets::paint_text_clipped(ui, pos2(x + 14.0, rect.center().y), rect.right() - x - 40.0, text, widgets::body(), c.on_surface);
                    widgets::paint_text_clipped(ui, pos2(x + 24.0 + width, rect.center().y), (rect.right() - x - width - 50.0).max(0.0), detail, widgets::small(), c.outline);
                };
                match row {
                    Row::Assembly(index) => {
                        let assembly = &assemblies[*index];
                        let key = format!("a|{}", assembly.path.display());
                        chevron(0.0, view.expanded.contains(&key), ui);
                        label(0.0, icons::LIBRARY_BOOKS, if assembly.framework { c.tertiary } else { c.primary }, &assembly.name, &assembly.origin, ui);
                        if response.on_hover_text(assembly.path.display().to_string()).clicked() {
                            toggle = Some(key);
                        }
                    }
                    Row::Namespace { dll, name, count } => {
                        let key = format!("n|{}|{name}", dll.display());
                        chevron(1.0, view.expanded.contains(&key) || !filter.is_empty(), ui);
                        label(1.0, icons::DATA_ARRAY, c.on_surface_variant, if name.is_empty() { tr("(global namespace)") } else { name }, &count.to_string(), ui);
                        if response.clicked() {
                            toggle = Some(key);
                        }
                    }
                    Row::Type { dll, entry } => {
                        let key = format!("t|{}|{}", dll.display(), entry.full_name);
                        chevron(2.0, view.expanded.contains(&key), ui);
                        let glyph = match entry.kind.as_str() {
                            "Interface" => icons::DATA_OBJECT,
                            "Enum" => icons::LIST,
                            "Delegate" => icons::FUNCTION,
                            _ => icons::CATEGORY,
                        };
                        label(2.0, glyph, c.primary, &entry.display_name(), &entry.kind.to_lowercase(), ui);
                        let chevron_hit = ui.interact(Rect::from_center_size(pos2(rect.left() + 52.0, rect.center().y), vec2(18.0, 18.0)), ui.scope_id().with(("asm-type", &key)), egui::Sense::click());
                        if chevron_hit.clicked() {
                            toggle = Some(key.clone());
                            if !view.decompiled.contains_key(&(dll.clone(), entry.top_level().to_string())) {
                                open = Some((dll.clone(), entry.top_level().to_string(), None));
                            }
                        } else if response.on_hover_text(trf("{0} — click to decompile", &[&entry.full_name])).clicked() {
                            open = Some((dll.clone(), entry.top_level().to_string(), None));
                        }
                    }
                    Row::Member { dll, entry, member } => {
                        let glyph = super::shell::symbol_icon(member.1);
                        label(3.0, glyph, c.on_surface_variant, &member.0, tr(member.1.label()), ui);
                        if response.clicked() {
                            open = Some((dll.clone(), entry.top_level().to_string(), Some(member.2)));
                        }
                    }
                    Row::Note(text) => {
                        widgets::paint_text_clipped(ui, pos2(rect.left() + 40.0, rect.center().y), rect.width() - 50.0, tr(text), widgets::small(), c.outline);
                    }
                }
            }
        });
        for dll in wanted_listings {
            self.list_assembly_types(dll);
        }
        if let Some(key) = toggle {
            let expanded = &mut self.analysis.assemblies.expanded;
            if !expanded.remove(&key) {
                expanded.insert(key);
            }
        }
        if let Some((dll, type_name, line)) = open {
            self.decompile_type(dll, type_name, line);
        }
        if let Some(project) = chosen {
            self.analysis.assemblies.expanded.clear();
            self.load_assemblies(project);
        } else if refresh {
            if let Some(project) = self.analysis.assemblies.project.clone() {
                self.load_assemblies(project);
            }
        }
        if install {
            self.install_decompiler();
        }
    }

    /// Settings > SDKs > .NET: ILSpy's command line.
    pub(super) fn decompiler_settings(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        ui.add_space(6.0);
        widgets::section(ui, th, "Decompiler");
        let mut install = false;
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            ui.vertical(|ui| {
                let installed = decompiler::ilspy_executable(&self.paths).is_some();
                ui.horizontal(|ui| {
                    widgets::icon(ui, if installed { icons::CHECK_CIRCLE } else { icons::INFO }, 17.0, if installed { c.success } else { c.outline });
                    let text = if installed { "ILSpy's command line (ilspycmd) is installed — the Assembly Explorer decompiles types to C#" } else { "ILSpy's command line (ilspycmd, MIT) is installed from nuget.org into workspace/tools/ilspycmd" };
                    ui.add(egui::Label::new(egui::RichText::new(tr(text)).font(widgets::small()).color(c.on_surface_variant)).wrap());
                });
                ui.add_enabled_ui(self.sdk.busy_tool.is_none() && self.env.active().is_some(), |ui| {
                    if widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::DOWNLOAD), if installed { "Update" } else { "Install" }).clicked() {
                        install = true;
                    }
                });
            });
        });
        if install {
            self.install_decompiler();
        }
    }
}
