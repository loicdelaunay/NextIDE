//! The Branches page of the Git window: local branches (folders such as `feature/…` as a
//! tree), remote branches by remote, tags and stashes in collapsible sections with a filter.
//! A double click checks out (local, remote → tracking branch, tag → detached); the context
//! menus hold the rest (merge, rebase, upstream, push, fast-forward, rename, delete, tags,
//! stash apply / pop / drop and its files). Menus follow FalconGit's `src/ui/menus.rs`.

use super::app::App;
use super::git::{Act, paint_tracking};
use super::git_changes::row_button;
use super::git_dialogs::GitDialog;
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::gitbridge::{self, Done, Snapshot};
use crate::core::i18n::{tr, trf};
use crate::git::BranchInfo;
use egui::{Align2, Ui, pos2};
use std::sync::Arc;

#[derive(Clone)]
enum Kind {
    Section(&'static str, usize),
    Folder { key: String, label: String },
    Local(usize),
    Remote(String),
    RemoteBranch(usize),
    Tag(usize),
    Stash(usize),
    StashFile(usize, usize),
    Note(String),
}

struct Row {
    kind: Kind,
    depth: usize,
}

fn matches(filter: &str, text: &str) -> bool {
    filter.is_empty() || text.to_lowercase().contains(filter)
}

impl App {
    fn branch_rows(&self, snap: &Snapshot) -> Vec<Row> {
        let filter = self.git.branch_filter.trim().to_lowercase();
        let collapsed = |key: &str| filter.is_empty() && self.git.collapsed.contains(key);
        let info = &snap.info;
        let mut rows = Vec::new();
        // Local branches, folders as a tree.
        let locals: Vec<usize> = (0..info.local.len()).filter(|i| matches(&filter, &info.local[*i].name)).collect();
        if !locals.is_empty() || filter.is_empty() {
            rows.push(Row { kind: Kind::Section("Local", locals.len()), depth: 0 });
        }
        if !collapsed("section:Local") {
            let mut open: Vec<String> = Vec::new();
            for i in locals {
                let name = &info.local[i].name;
                let parts: Vec<&str> = name.split('/').collect();
                let folders = &parts[..parts.len() - 1];
                // Close the folders this branch is not in, open the new ones.
                let common = open.iter().zip(folders).take_while(|(a, b)| a == *b).count();
                open.truncate(common);
                let mut hidden = (0..open.len()).any(|d| collapsed(&format!("folder:{}", open[..=d].join("/"))));
                for folder in &folders[common..] {
                    open.push(folder.to_string());
                    let key = format!("folder:{}", open.join("/"));
                    if !hidden {
                        rows.push(Row { kind: Kind::Folder { key: key.clone(), label: folder.to_string() }, depth: open.len() });
                    }
                    hidden = hidden || collapsed(&key);
                }
                if !hidden {
                    rows.push(Row { kind: Kind::Local(i), depth: open.len() + 1 });
                }
            }
        }
        // Remote branches by remote.
        let remotes: Vec<usize> = (0..info.remote_branches.len()).filter(|i| matches(&filter, &info.remote_branches[*i].name)).collect();
        if !info.remotes.is_empty() && (!remotes.is_empty() || filter.is_empty()) {
            rows.push(Row { kind: Kind::Section("Remote", remotes.len()), depth: 0 });
            if !collapsed("section:Remote") {
                for remote in &info.remotes {
                    let of_remote: Vec<usize> = remotes.iter().copied().filter(|i| info.remote_branches[*i].remote.as_deref() == Some(remote.name.as_str())).collect();
                    if of_remote.is_empty() && !filter.is_empty() {
                        continue;
                    }
                    rows.push(Row { kind: Kind::Remote(remote.name.clone()), depth: 1 });
                    if !collapsed(&format!("remote:{}", remote.name)) {
                        rows.extend(of_remote.into_iter().map(|i| Row { kind: Kind::RemoteBranch(i), depth: 2 }));
                    }
                }
            }
        }
        // Tags.
        let tags: Vec<usize> = (0..info.tags.len()).filter(|i| matches(&filter, &info.tags[*i].name)).collect();
        if !tags.is_empty() {
            rows.push(Row { kind: Kind::Section("Tags", tags.len()), depth: 0 });
            if !collapsed("section:Tags") {
                rows.extend(tags.into_iter().map(|i| Row { kind: Kind::Tag(i), depth: 1 }));
            }
        }
        // Stashes, with their files when opened.
        let stashes: Vec<usize> = (0..info.stashes.len()).filter(|i| matches(&filter, &info.stashes[*i].message)).collect();
        if !stashes.is_empty() {
            rows.push(Row { kind: Kind::Section("Stashes", stashes.len()), depth: 0 });
            if !collapsed("section:Stashes") {
                for i in stashes {
                    rows.push(Row { kind: Kind::Stash(i), depth: 1 });
                    let oid = info.stashes[i].oid;
                    if self.git.collapsed.contains(&format!("stash-open:{oid}")) {
                        match self.git.history.details.get(&oid) {
                            Some(details) => rows.extend((0..details.files.len()).map(|f| Row { kind: Kind::StashFile(i, f), depth: 2 })),
                            None => rows.push(Row { kind: Kind::Note("Reading…".into()), depth: 2 }),
                        }
                    }
                }
            }
        }
        rows
    }

    pub(super) fn git_branches_page(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let c = th.c;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let width = ui.available_width() - 44.0;
            widgets::text_field(ui, th, &mut self.git.branch_filter, "Filter branches, tags, stashes", Some(icons::FILTER_LIST), width, true);
            ui.add_enabled_ui(snap.info.head_oid.is_some(), |ui| {
                if widgets::icon_button(ui, th, icons::ADD, "New branch from the current one").clicked() {
                    let (head, label) = (snap.info.head_oid, snap.branch_label());
                    acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::new_branch(head, &label))));
                }
            });
        });
        ui.add_space(4.0);
        let rows = self.branch_rows(snap);
        if rows.is_empty() {
            super::panels::empty_state(ui, th, icons::FILTER_LIST, "Nothing matches the filter", "");
            return;
        }
        let busy = self.git.busy();
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("git-branches").auto_shrink([false, false]).show_rows(ui, widgets::dense(26.0), rows.len(), |ui, range| {
            for (n, row) in rows[range.clone()].iter().enumerate() {
                let (rect, response) = widgets::row(ui, th, ("git-branch-row", range.start + n), 26.0, false);
                let mid = rect.center().y;
                let mut x = rect.left() + 10.0 + row.depth as f32 * 14.0;
                let mut right = rect.right() - 12.0;
                let toggle = |key: String| -> Act {
                    Box::new(move |app: &mut App| {
                        if !app.git.collapsed.remove(&key) {
                            app.git.collapsed.insert(key);
                        }
                    })
                };
                let chevron = |ui: &Ui, x: f32, key: &str| {
                    let glyph = if self.git.collapsed.contains(key) { icons::KEYBOARD_ARROW_RIGHT } else { icons::KEYBOARD_ARROW_DOWN };
                    ui.painter().text(pos2(x + 7.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                };
                match &row.kind {
                    Kind::Section(title, count) => {
                        let key = format!("section:{title}");
                        chevron(ui, x, &key);
                        ui.painter().text(pos2(x + 18.0, mid), Align2::LEFT_CENTER, format!("{}  {count}", tr(title).to_uppercase()), widgets::label_small(), c.on_surface_variant);
                        if response.clicked() {
                            acts.push(toggle(key));
                        }
                    }
                    Kind::Folder { key, label } => {
                        chevron(ui, x - 16.0, key);
                        let glyph = if self.git.collapsed.contains(key) { icons::FOLDER } else { icons::FOLDER_OPEN };
                        ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                        widgets::paint_text_clipped(ui, pos2(x + 22.0, mid), right - x - 22.0, label, widgets::body(), c.on_surface);
                        if response.clicked() {
                            acts.push(toggle(key.clone()));
                        }
                    }
                    Kind::Remote(name) => {
                        let key = format!("remote:{name}");
                        chevron(ui, x - 16.0, &key);
                        ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, icons::CLOUD, widgets::icon_font(16.0), c.on_surface_variant);
                        let url = snap.info.remotes.iter().find(|r| &r.name == name).map(|r| r.url.clone()).unwrap_or_default();
                        let used = widgets::paint_text_clipped(ui, pos2(x + 22.0, mid), right - x - 22.0, name, widgets::label(), c.on_surface);
                        widgets::paint_text_clipped(ui, pos2(x + 30.0 + used, mid), right - x - 30.0 - used, &url, widgets::small(), c.outline);
                        if response.clicked() {
                            acts.push(toggle(key));
                        }
                        let (name, url) = (name.clone(), url.clone());
                        response.context_menu(|ui| {
                            ui.set_min_width(220.0);
                            if widgets::menu_item(ui, th, icons::CLOUD_DOWNLOAD, &trf("Fetch {0}", &[&name]), "", !busy) {
                                let (name, cfg) = (name.clone(), self.git_net());
                                acts.push(Box::new(move |app: &mut App| app.git_op(trf("Fetch {0}", &[&name]), move |repo, progress| {
                                    crate::git::remote::fetch_remote(repo, &name, &cfg, true, progress)?;
                                    Ok(Done::msg(trf("Fetched {0}", &[&name])))
                                })));
                            }
                            if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy URL", "", true) {
                                ui.ctx().copy_text(url.clone());
                            }
                        });
                    }
                    Kind::Local(i) => {
                        let branch = &snap.info.local[*i];
                        let glyph = if branch.is_head { icons::CHECK } else { icons::ACCOUNT_TREE };
                        ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), if branch.is_head { c.primary } else { c.on_surface_variant });
                        x += 22.0;
                        if branch.upstream_gone {
                            right -= widgets::paint_badge(ui, pos2(right, mid), tr("gone"), c.error_container, c.on_error_container) + 6.0;
                        } else {
                            right -= paint_tracking(ui, right, mid, branch.ahead, branch.behind, c.primary) + 4.0;
                        }
                        let label = branch.name.rsplit('/').next().unwrap_or(&branch.name);
                        let font = if branch.is_head { widgets::label() } else { widgets::body() };
                        let used = widgets::paint_text_clipped(ui, pos2(x, mid), right - x, label, font, if branch.is_head { c.primary } else { c.on_surface });
                        if let Some(up) = &branch.upstream {
                            if x + used + 12.0 < right {
                                widgets::paint_text_clipped(ui, pos2(x + used + 8.0, mid), right - x - used - 8.0, up, widgets::small(), c.outline);
                            }
                        }
                        let tip = match &branch.upstream {
                            Some(up) => trf("{0} tracks {1}\n{2} to push, {3} to pull\nDouble click to check out", &[&branch.name, up, &branch.ahead.to_string(), &branch.behind.to_string()]),
                            None => trf("{0} (no upstream)\nDouble click to check out", &[&branch.name]),
                        };
                        let response = response.on_hover_text(tip);
                        if response.double_clicked() && !branch.is_head && !busy {
                            let name = branch.name.clone();
                            acts.push(Box::new(move |app: &mut App| app.git_checkout(name)));
                        }
                        let branch = branch.clone();
                        response.context_menu(|ui| {
                            ui.set_min_width(260.0);
                            self.git_local_menu(ui, th, snap, &branch, busy, acts);
                        });
                    }
                    Kind::RemoteBranch(i) => {
                        let branch = &snap.info.remote_branches[*i];
                        ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, icons::ACCOUNT_TREE, widgets::icon_font(16.0), c.outline);
                        x += 22.0;
                        let label = branch.remote.as_ref().and_then(|r| branch.name.strip_prefix(&format!("{r}/"))).unwrap_or(&branch.name);
                        let tracked = snap.info.local.iter().any(|l| l.upstream.as_deref() == Some(branch.name.as_str()));
                        widgets::paint_text_clipped(ui, pos2(x, mid), right - x, label, widgets::body(), if tracked { c.on_surface } else { c.on_surface_variant });
                        let response = response.on_hover_text(trf("{0}\nDouble click to check out as a local branch", &[&branch.name]));
                        if response.double_clicked() && !busy {
                            let name = branch.name.clone();
                            acts.push(Box::new(move |app: &mut App| app.git_checkout_remote(name)));
                        }
                        let branch = branch.clone();
                        response.context_menu(|ui| {
                            ui.set_min_width(260.0);
                            self.git_remote_menu(ui, th, snap, &branch, busy, acts);
                        });
                    }
                    Kind::Tag(i) => {
                        let tag = &snap.info.tags[*i];
                        ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, icons::TAG, widgets::icon_font(16.0), c.tertiary);
                        x += 22.0;
                        let short = gitbridge::short(tag.target);
                        right -= widgets::paint_badge(ui, pos2(right, mid), &short, c.surface_container_highest, c.on_surface_variant) + 6.0;
                        widgets::paint_text_clipped(ui, pos2(x, mid), right - x, &tag.name, widgets::body(), c.on_surface);
                        let tip = match &tag.message {
                            Some(m) => trf("{0} (annotated) on {1}\n{2}", &[&tag.name, &short, m.trim()]),
                            None => trf("{0} on {1}", &[&tag.name, &short]),
                        };
                        let response = response.on_hover_text(tip);
                        if response.double_clicked() && !busy {
                            let (name, target) = (tag.name.clone(), tag.target);
                            acts.push(Box::new(move |app: &mut App| app.git_checkout_detached(target, &name)));
                        }
                        let tag = tag.clone();
                        response.context_menu(|ui| {
                            ui.set_min_width(240.0);
                            self.git_tag_menu(ui, th, snap, &tag, busy, acts);
                        });
                    }
                    Kind::Stash(i) => {
                        let stash = &snap.info.stashes[*i];
                        let key = format!("stash-open:{}", stash.oid);
                        let open = self.git.collapsed.contains(&key);
                        ui.painter().text(pos2(x - 9.0, mid), Align2::CENTER_CENTER, if open { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT }, widgets::icon_font(16.0), c.on_surface_variant);
                        ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, icons::INVENTORY_2, widgets::icon_font(16.0), c.secondary);
                        x += 22.0;
                        let index = stash.index;
                        if response.hovered() && !busy {
                            if row_button(ui, th, ("stash-pop", index), pos2(right - 8.0, mid), icons::UPLOAD, "Pop (apply and drop)") {
                                acts.push(Box::new(move |app: &mut App| app.git_stash_apply(index, true)));
                            }
                            right -= 24.0;
                            if row_button(ui, th, ("stash-apply", index), pos2(right - 8.0, mid), icons::DOWNLOAD, "Apply (keep the stash)") {
                                acts.push(Box::new(move |app: &mut App| app.git_stash_apply(index, false)));
                            }
                            right -= 24.0;
                        }
                        let message = stash.message.strip_prefix("On ").and_then(|m| m.split_once(": ")).map(|(_, m)| m).unwrap_or(&stash.message);
                        widgets::paint_text_clipped(ui, pos2(x, mid), right - x, message, widgets::body(), c.on_surface);
                        let response = response.on_hover_text(trf("{0}: {1}\nClick to see its files", &[&format!("stash@{{{index}}}"), &stash.message]));
                        if response.clicked() {
                            let oid = stash.oid;
                            acts.push(Box::new(move |app: &mut App| {
                                if !app.git.collapsed.remove(&key) {
                                    app.git.collapsed.insert(key);
                                    app.git_ensure_details(oid);
                                }
                            }));
                        }
                        let stash = stash.clone();
                        response.context_menu(|ui| {
                            ui.set_min_width(200.0);
                            if widgets::menu_item(ui, th, icons::DOWNLOAD, "Apply", "", !busy) {
                                acts.push(Box::new(move |app: &mut App| app.git_stash_apply(index, false)));
                            }
                            if widgets::menu_item(ui, th, icons::UPLOAD, "Pop (apply and drop)", "", !busy) {
                                acts.push(Box::new(move |app: &mut App| app.git_stash_apply(index, true)));
                            }
                            if widgets::menu_item(ui, th, icons::DELETE, "Drop…", "", !busy) {
                                let message = stash.message.clone();
                                acts.push(Box::new(move |app: &mut App| {
                                    app.git.dialog = Some(GitDialog::confirm("Drop the stash?", &trf("\"{0}\" is deleted with its changes.", &[&message]), "Drop", move |app: &mut App| {
                                        app.git_op(tr("Drop stash"), move |repo, _| {
                                            crate::git::ops::stash_drop(repo, index)?;
                                            Ok(Done::msg(tr("Stash dropped")))
                                        });
                                    }));
                                }));
                            }
                        });
                    }
                    Kind::StashFile(s, f) => {
                        let stash = &snap.info.stashes[*s];
                        let Some(details) = self.git.history.details.get(&stash.oid) else { continue };
                        let file = &details.files[*f];
                        let full = snap.absolute(&file.path);
                        super::fileicons::paint(ui.painter(), pos2(x + 8.0, mid), 14.0, &full, false);
                        x += 22.0;
                        ui.painter().text(pos2(right - 4.0, mid), Align2::CENTER_CENTER, file.kind.letter(), widgets::label(), super::git::kind_color(th, file.kind));
                        right -= 18.0;
                        let name = super::git_changes::name_of(&file.path);
                        let used = widgets::paint_text_clipped(ui, pos2(x, mid), right - x, name, widgets::body(), c.on_surface);
                        let folder = super::git_changes::folder_of(&file.path);
                        if x + used + 8.0 < right {
                            widgets::paint_text_clipped(ui, pos2(x + used + 6.0, mid), right - x - used - 6.0, folder, widgets::small(), c.outline);
                        }
                        if response.on_hover_text(&file.path).clicked() {
                            let (oid, summary, file) = (stash.oid, format!("stash@{{{}}}", stash.index), file.clone());
                            acts.push(Box::new(move |app: &mut App| app.git_open_commit_file(oid, &summary, &file)));
                        }
                    }
                    Kind::Note(text) => {
                        widgets::paint_text_clipped(ui, pos2(x, mid), right - x, tr(text), widgets::small(), c.outline);
                    }
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn git_local_menu(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, branch: &BranchInfo, busy: bool, acts: &mut Vec<Act>) {
        let name = branch.name.clone();
        let current = snap.branch_label();
        if branch.is_head {
            if widgets::menu_item(ui, th, icons::DOWNLOAD, "Pull", "", !busy && branch.upstream.is_some()) {
                let rebase = self.git.pull_rebase;
                acts.push(Box::new(move |app: &mut App| app.git_pull(rebase)));
            }
            if widgets::menu_item(ui, th, icons::UPLOAD, "Push", "", !busy && !snap.info.remotes.is_empty()) {
                acts.push(Box::new(|app: &mut App| app.git_push()));
            }
        } else {
            if widgets::menu_item(ui, th, icons::CHECK, &trf("Checkout {0}", &[&name]), "", !busy) {
                let name = name.clone();
                acts.push(Box::new(move |app: &mut App| app.git_checkout(name)));
            }
            if widgets::menu_item(ui, th, icons::SCHEMA, &trf("Merge {0} into {1}", &[&name, &current]), "", !busy && snap.info.head_branch.is_some()) {
                let rev = format!("refs/heads/{name}");
                acts.push(Box::new(move |app: &mut App| app.git_merge(rev)));
            }
            if widgets::menu_item(ui, th, icons::CONVERSION_PATH, &trf("Rebase {0} onto {1}", &[&current, &name]), "", !busy && snap.info.head_branch.is_some()) {
                let upstream = name.clone();
                acts.push(Box::new(move |app: &mut App| app.git_rebase(upstream)));
            }
            if let Some(up) = &branch.upstream {
                let target = snap.info.remote_branches.iter().find(|r| &r.name == up).and_then(|r| r.oid);
                if let (Some(target), true) = (target, branch.behind > 0 && branch.ahead == 0) {
                    if widgets::menu_item(ui, th, icons::KEYBOARD_DOUBLE_ARROW_DOWN, &trf("Fast-forward to {0}", &[up]), "", !busy) {
                        let name = name.clone();
                        acts.push(Box::new(move |app: &mut App| app.git_fast_forward(name, target)));
                    }
                }
            }
            if widgets::menu_item(ui, th, icons::UPLOAD, &trf("Push {0}", &[&name]), "", !busy && !snap.info.remotes.is_empty()) {
                let plan = match branch.upstream.as_deref().and_then(|u| u.split_once('/')) {
                    Some((remote, rb)) => (remote.to_string(), rb.to_string(), false),
                    None => {
                        let remote = snap.info.remotes.iter().find(|r| r.name == "origin").or(snap.info.remotes.first()).map(|r| r.name.clone()).unwrap_or_default();
                        (remote, name.clone(), true)
                    }
                };
                let (name, cfg) = (name.clone(), self.git_net());
                acts.push(Box::new(move |app: &mut App| app.git_op(trf("Push {0}", &[&name]), move |repo, progress| gitbridge::push(repo, &cfg, &plan.0, &name, &plan.1, plan.2, progress))));
            }
        }
        if widgets::menu_item(ui, th, icons::CLOUD_SYNC, "Set upstream…", "", !busy && !snap.info.remote_branches.is_empty()) {
            let choices: Vec<String> = snap.info.remote_branches.iter().map(|r| r.name.clone()).collect();
            let selected = branch.upstream.clone().or_else(|| choices.iter().find(|c| c.ends_with(&format!("/{name}"))).cloned()).unwrap_or_default();
            let name = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::SetUpstream { branch: name, choices, selected })));
        }
        if branch.upstream.is_some() && widgets::menu_item(ui, th, icons::CLOSE, "Unset upstream", "", !busy) {
            let name = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git_op(tr("Unset upstream"), move |repo, _| {
                crate::git::ops::set_upstream(repo, &name, None)?;
                Ok(Done::msg(trf("{0} has no upstream any more", &[&name])))
            })));
        }
        ui.separator();
        if widgets::menu_item(ui, th, icons::ADD, "New branch from here…", "", branch.oid.is_some()) {
            let (at, from) = (branch.oid, name.clone());
            acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::new_branch(at, &from))));
        }
        if let Some(oid) = branch.oid {
            if widgets::menu_item(ui, th, icons::TAG, "Create tag here…", "", true) {
                acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::NewTag { at: oid, name: String::new(), message: String::new(), push: false })));
            }
        }
        ui.separator();
        if widgets::menu_item(ui, th, icons::EDIT, "Rename…", "", !busy) {
            let old = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::RenameBranch { new: old.clone(), old })));
        }
        if !branch.is_head && widgets::menu_item(ui, th, icons::DELETE, "Delete…", "", !busy) {
            let upstream = branch.upstream.clone().filter(|_| !branch.upstream_gone);
            let name = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::DeleteBranch { name, upstream, delete_remote: false })));
        }
        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy name", "", true) {
            ui.ctx().copy_text(name.clone());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn git_remote_menu(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, branch: &BranchInfo, busy: bool, acts: &mut Vec<Act>) {
        let name = branch.name.clone();
        let current = snap.branch_label();
        if widgets::menu_item(ui, th, icons::CHECK, "Checkout as a local branch", "", !busy) {
            let name = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git_checkout_remote(name)));
        }
        if widgets::menu_item(ui, th, icons::ADD, "New branch from here…", "", branch.oid.is_some()) {
            let (at, from) = (branch.oid, name.clone());
            acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::new_branch(at, &from))));
        }
        if widgets::menu_item(ui, th, icons::SCHEMA, &trf("Merge {0} into {1}", &[&name, &current]), "", !busy && snap.info.head_branch.is_some()) {
            let rev = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git_merge(rev)));
        }
        if widgets::menu_item(ui, th, icons::CONVERSION_PATH, &trf("Rebase {0} onto {1}", &[&current, &name]), "", !busy && snap.info.head_branch.is_some()) {
            let upstream = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git_rebase(upstream)));
        }
        ui.separator();
        if let Some((remote, short)) = name.split_once('/') {
            if widgets::menu_item(ui, th, icons::DELETE, &trf("Delete {0} on {1}…", &[short, remote]), "", !busy) {
                let (remote, short, cfg) = (remote.to_string(), short.to_string(), self.git_net());
                acts.push(Box::new(move |app: &mut App| {
                    let text = trf("The branch {0} is deleted on the remote {1} for everyone. This cannot be undone from here.", &[&short, &remote]);
                    app.git.dialog = Some(GitDialog::confirm("Delete the remote branch?", &text, "Delete", move |app: &mut App| {
                        app.git_op(trf("Delete {0}", &[&format!("{remote}/{short}")]), move |repo, progress| {
                            crate::git::remote::delete_remote_branch(repo, &cfg, &remote, &short, progress)?;
                            Ok(Done::msg(trf("Deleted {0}", &[&format!("{remote}/{short}")])))
                        });
                    }));
                }));
            }
        }
        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy name", "", true) {
            ui.ctx().copy_text(name.clone());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn git_tag_menu(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, tag: &crate::git::TagInfo, busy: bool, acts: &mut Vec<Act>) {
        let (name, target) = (tag.name.clone(), tag.target);
        if widgets::menu_item(ui, th, icons::CHECK, "Checkout (detached)", "", !busy) {
            let name = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git_checkout_detached(target, &name)));
        }
        if widgets::menu_item(ui, th, icons::ADD, "New branch from here…", "", true) {
            let from = name.clone();
            acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::new_branch(Some(target), &from))));
        }
        let remote = snap.info.remotes.iter().find(|r| r.name == "origin").or(snap.info.remotes.first()).map(|r| r.name.clone());
        if let Some(remote) = remote {
            if widgets::menu_item(ui, th, icons::UPLOAD, &trf("Push to {0}", &[&remote]), "", !busy) {
                let (name, remote, cfg) = (name.clone(), remote.clone(), self.git_net());
                acts.push(Box::new(move |app: &mut App| app.git_op(trf("Push tag {0}", &[&name]), move |repo, progress| {
                    crate::git::remote::push_tag(repo, &cfg, &remote, &name, false, progress)?;
                    Ok(Done::msg(trf("Pushed tag {0} to {1}", &[&name, &remote])))
                })));
            }
            if widgets::menu_item(ui, th, icons::DELETE, &trf("Delete (here and on {0})…", &[&remote]), "", !busy) {
                let (name, cfg) = (name.clone(), self.git_net());
                acts.push(Box::new(move |app: &mut App| {
                    app.git.dialog = Some(GitDialog::confirm("Delete the tag?", &trf("{0} is deleted here and on {1}.", &[&name, &remote]), "Delete", move |app: &mut App| {
                        app.git_op(trf("Delete tag {0}", &[&name]), move |repo, progress| {
                            crate::git::remote::push_tag(repo, &cfg, &remote, &name, true, progress)?;
                            crate::git::ops::delete_tag(repo, &name)?;
                            Ok(Done::msg(trf("Deleted tag {0}", &[&name])))
                        });
                    }));
                }));
            }
        }
        if widgets::menu_item(ui, th, icons::DELETE, "Delete here…", "", !busy) {
            let name = name.clone();
            acts.push(Box::new(move |app: &mut App| {
                app.git.dialog = Some(GitDialog::confirm("Delete the tag?", &trf("{0} is deleted from this repository (not from the remote).", &[&name]), "Delete", move |app: &mut App| {
                    app.git_op(trf("Delete tag {0}", &[&name]), move |repo, _| {
                        crate::git::ops::delete_tag(repo, &name)?;
                        Ok(Done::msg(trf("Deleted tag {0}", &[&name])))
                    });
                }));
            }));
        }
        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy name", "", true) {
            ui.ctx().copy_text(name.clone());
        }
    }

    // ------------------------------------------------------------------ operations

    pub(super) fn git_merge(&mut self, rev: String) {
        let label = rev.trim_start_matches("refs/heads/").to_string();
        self.git_op(trf("Merge {0}", &[&label]), move |repo, _| Ok(gitbridge::outcome(crate::git::ops::merge(repo, &rev, false, false, None)?, &format!("Merge {label}"))));
    }

    pub(super) fn git_rebase(&mut self, upstream: String) {
        if self.git.snap.as_ref().is_some_and(|s| gitbridge::is_dirty(&s.status)) {
            return self.error("Commit or stash your changes before rebasing.");
        }
        self.git_op(trf("Rebase onto {0}", &[&upstream]), move |repo, _| Ok(gitbridge::outcome(crate::git::ops::rebase_onto(repo, &upstream, None)?, &format!("Rebase onto {upstream}"))));
    }

    pub(super) fn git_fast_forward(&mut self, branch: String, to: git2::Oid) {
        self.git_op(trf("Fast-forward {0}", &[&branch]), move |repo, _| {
            let current = repo.find_branch(&branch, git2::BranchType::Local)?.get().target().ok_or_else(|| anyhow::anyhow!(trf("{0} points nowhere", &[&branch])))?;
            if !repo.graph_descendant_of(to, current)? {
                anyhow::bail!(trf("{0} cannot be fast-forwarded: it has commits of its own", &[&branch]));
            }
            crate::git::ops::move_branch(repo, &branch, to, "fast-forward")?;
            Ok(Done::msg(trf("Fast-forwarded {0}", &[&branch])))
        });
    }

    pub(super) fn git_checkout_detached(&mut self, oid: git2::Oid, what: &str) {
        if self.git.snap.as_ref().is_some_and(|s| gitbridge::is_dirty(&s.status)) {
            return self.error("Commit or stash your changes before checking out a commit.");
        }
        let what = what.to_string();
        self.git_op(trf("Checkout {0}", &[&what]), move |repo, _| {
            crate::git::ops::checkout_commit(repo, oid, false)?;
            Ok(Done::msg(trf("Checked out {0} ({1}, detached HEAD)", &[&what, &gitbridge::short(oid)])))
        });
    }

    pub(super) fn git_stash_apply(&mut self, index: usize, pop: bool) {
        self.git_op(tr(if pop { "Pop stash" } else { "Apply stash" }), move |repo, _| {
            let conflicts = if pop {
                gitbridge::stash_pop(repo, index)?
            } else {
                crate::git::ops::stash_apply(repo, index, false)?;
                repo.index()?.has_conflicts()
            };
            let message = match (pop, conflicts) {
                (true, false) => "Stash popped",
                (true, true) => "Stash applied with conflicts (kept in the list until you drop it)",
                (false, false) => "Stash applied",
                (false, true) => "Stash applied with conflicts",
            };
            Ok(Done { message: Some(tr(message).to_string()), conflicts, ..Default::default() })
        });
    }
}

