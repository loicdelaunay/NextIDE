//! Dialogs of the Git window (new branch, tag, stash, identity, confirmations…) and the
//! questions the engine asks while it talks to a remote (user name and password, SSH key
//! passphrase, unknown host key), answered here on the UI thread.

use super::app::App;
use super::git::Act;
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::gitbridge::{self, Done};
use crate::core::i18n::{tr, trf};
use crate::git::remote::{AuthRequest, HostCredential};
use egui::{Align, Id, Key, Layout, Ui};
use git2::Oid;

pub enum GitDialog {
    Confirm { title: String, text: String, ok: String, danger: bool, action: Option<Act> },
    ForcePush { remote: String, local: String, remote_branch: String },
    CheckoutDirty { branch: String },
    NewBranch { at: Option<Oid>, from: String, name: String, checkout: bool },
    RenameBranch { old: String, new: String },
    DeleteBranch { name: String, upstream: Option<String>, delete_remote: bool },
    NewTag { at: Oid, name: String, message: String, push: bool },
    Stash { message: String, untracked: bool },
    Identity { name: String, email: String, global: bool, then_commit: bool },
    SetUpstream { branch: String, choices: Vec<String>, selected: String },
}

impl GitDialog {
    /// A question before something that loses work (red button).
    pub fn confirm(title: &str, text: &str, ok: &str, action: impl FnOnce(&mut App) + 'static) -> Self {
        GitDialog::Confirm { title: title.into(), text: text.into(), ok: ok.into(), danger: true, action: Some(Box::new(action)) }
    }

    /// A question before something harmless.
    pub fn ask(title: &str, text: &str, ok: &str, action: impl FnOnce(&mut App) + 'static) -> Self {
        GitDialog::Confirm { title: title.into(), text: text.into(), ok: ok.into(), danger: false, action: Some(Box::new(action)) }
    }

    pub fn new_branch(at: Option<Oid>, from: &str) -> Self {
        GitDialog::NewBranch { at, from: from.to_string(), name: String::new(), checkout: true }
    }

    pub fn stash() -> Self {
        GitDialog::Stash { message: String::new(), untracked: true }
    }
}

fn valid_branch(name: &str) -> bool {
    !name.trim().is_empty() && git2::Reference::is_valid_name(&format!("refs/heads/{}", name.trim()))
}

fn title(ui: &mut Ui, th: &Theme, glyph: &str, text: &str) {
    ui.horizontal(|ui| {
        widgets::icon(ui, glyph, 24.0, th.c.secondary);
        ui.add_space(4.0);
        widgets::text(ui, text, widgets::title_large(), th.c.on_surface);
    });
    ui.add_space(6.0);
}

fn paragraph(ui: &mut Ui, th: &Theme, text: &str) {
    ui.add(egui::Label::new(egui::RichText::new(tr(text)).font(widgets::body()).color(th.c.on_surface_variant)).wrap());
}

fn label(ui: &mut Ui, th: &Theme, text: &str) {
    widgets::text(ui, text, widgets::label_small(), th.c.on_surface_variant);
}

fn check(ui: &mut Ui, th: &Theme, on: &mut bool, text: &str) {
    ui.horizontal(|ui| {
        widgets::switch(ui, th, on);
        widgets::text(ui, text, widgets::body(), th.c.on_surface_variant);
    });
}

/// Cancel and OK buttons at the bottom right; returns Some(true) for OK, Some(false) to close.
fn buttons(ui: &mut Ui, th: &Theme, ok: &str, enabled: bool, danger: bool) -> Option<bool> {
    let enter = ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
    let mut out = None;
    ui.add_space(6.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.add_enabled_ui(enabled, |ui| {
            let kind = if danger { Btn::Danger } else { Btn::Filled };
            if widgets::button(ui, th, kind, None, ok).clicked() || (enter && enabled) {
                out = Some(true);
            }
        });
        if widgets::button(ui, th, Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
            out = Some(false);
        }
    });
    out
}

/// An outlined text field with an id that does not depend on its place (a modal moves on
/// its first frames, which would lose the focus asked for).
fn input(ui: &mut Ui, th: &Theme, text: &mut String, hint: &str, password: bool, focus: bool) -> egui::Response {
    let c = th.c;
    let id = Id::unique(("git-dialog-input", hint));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::hover());
    let focused = ui.memory(|m| m.has_focus(id));
    let stroke = if focused { egui::Stroke::new(2.0, c.primary) } else { egui::Stroke::new(1.0, c.outline) };
    ui.painter().rect_stroke(rect, egui::CornerRadius::same(widgets::RADIUS_S), stroke, egui::StrokeKind::Inside);
    let mut inner = rect.shrink2(egui::vec2(12.0, 0.0));
    if password {
        ui.painter().text(egui::pos2(inner.left() + 8.0, rect.center().y), egui::Align2::CENTER_CENTER, icons::KEY, widgets::icon_font(18.0), c.on_surface_variant);
        inner.min.x += 26.0;
    }
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .password(password)
        .hint_text(egui::RichText::new(tr(hint)).color(Theme::alpha(c.on_surface_variant, 0.7)))
        .frame(egui::Frame::NONE)
        .text_color(c.on_surface)
        .font(widgets::body())
        .desired_width(inner.width())
        .align(egui::Align2::LEFT_CENTER);
    let response = ui.put(inner, edit);
    if focus {
        response.request_focus();
    }
    response
}

fn field(ui: &mut Ui, th: &Theme, text: &mut String, hint: &str, focus: bool) -> egui::Response {
    input(ui, th, text, hint, false, focus)
}

impl App {
    /// The Git dialog of the moment, and the engine's authentication questions (first).
    pub(super) fn git_dialog_ui(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        self.git_mark_popup_ui(ui, &th);
        if !self.git.auth.is_empty() {
            self.git_auth_ui(ui);
            return;
        }
        let Some(mut dialog) = self.git.dialog.take() else { return };
        let th = self.th.clone();
        let c = th.c;
        let mut keep = true;
        let mut acts: Vec<Act> = Vec::new();
        let first = !ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("git-dialog-shown")).unwrap_or(false));
        let modal = egui::Modal::new(Id::unique("git-dialog")).frame(widgets::dialog_frame(&th)).backdrop_color(Theme::alpha(egui::Color32::BLACK, if th.dark { 0.6 } else { 0.4 })).show(ui.ctx(), |ui| {
            ui.set_width(440.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            match &mut dialog {
                GitDialog::Confirm { title: heading, text, ok, danger, action } => {
                    title(ui, &th, if *danger { icons::WARNING } else { icons::HELP }, heading);
                    paragraph(ui, &th, text);
                    match buttons(ui, &th, ok, true, *danger) {
                        Some(true) => {
                            if let Some(action) = action.take() {
                                acts.push(action);
                            }
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
                GitDialog::ForcePush { remote, local, remote_branch } => {
                    title(ui, &th, icons::UPLOAD, "Push rejected");
                    paragraph(ui, &th, &trf("{0}/{1} has commits that {2} does not have (someone pushed, or you rewrote commits that were already pushed).", &[remote, remote_branch, local]));
                    paragraph(ui, &th, "Pull first to integrate them, or force the push. The force push is \"with lease\": it is cancelled if the remote branch moved since your last fetch.");
                    let mut out = None;
                    ui.add_space(6.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, &th, Btn::Danger, Some(icons::UPLOAD), "Force push").clicked() {
                            out = Some(1);
                        }
                        if widgets::button(ui, &th, Btn::Filled, Some(icons::DOWNLOAD), "Pull").clicked() {
                            out = Some(2);
                        }
                        if widgets::button(ui, &th, Btn::Text, None, "Cancel").clicked() {
                            out = Some(0);
                        }
                    });
                    match out {
                        Some(1) => {
                            let (r, l, b) = (remote.clone(), local.clone(), remote_branch.clone());
                            acts.push(Box::new(move |app: &mut App| app.git_force_push(r, l, b)));
                            keep = false;
                        }
                        Some(2) => {
                            let rebase = self.git.pull_rebase;
                            acts.push(Box::new(move |app: &mut App| app.git_pull(rebase)));
                            keep = false;
                        }
                        Some(_) => keep = false,
                        None => {}
                    }
                }
                GitDialog::CheckoutDirty { branch } => {
                    title(ui, &th, icons::ACCOUNT_TREE, &trf("Checkout {0}", &[branch]));
                    paragraph(ui, &th, "You have local changes. Git can stash them, switch, and apply them again on the branch (they stay in the stash if they conflict), or try to switch keeping them as they are (refused when the branch changes the same files).");
                    let mut out = None;
                    ui.add_space(6.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, &th, Btn::Filled, Some(icons::INVENTORY_2), "Stash and switch").clicked() {
                            out = Some(1);
                        }
                        if widgets::button(ui, &th, Btn::Tonal, None, "Switch").clicked() {
                            out = Some(2);
                        }
                        if widgets::button(ui, &th, Btn::Text, None, "Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            out = Some(0);
                        }
                    });
                    if let Some(choice) = out {
                        if choice > 0 {
                            let (name, stash) = (branch.clone(), choice == 1);
                            acts.push(Box::new(move |app: &mut App| app.git_op(trf("Checkout {0}", &[&name]), move |repo, _| gitbridge::checkout(repo, &name, stash))));
                        }
                        keep = false;
                    }
                }
                GitDialog::NewBranch { at, from, name, checkout } => {
                    title(ui, &th, icons::ADD, "New branch");
                    label(ui, &th, &trf("From {0}", &[from]));
                    field(ui, &th, name, "Branch name (feature/my-change)", first);
                    check(ui, &th, checkout, "Check it out");
                    let valid = valid_branch(name) && at.is_some();
                    if !name.is_empty() && !valid_branch(name) {
                        widgets::text(ui, "Not a valid branch name", widgets::small(), c.error);
                    }
                    match buttons(ui, &th, "Create", valid, false) {
                        Some(true) => {
                            let (name, at, checkout) = (name.trim().to_string(), at.unwrap_or(Oid::ZERO_SHA1), *checkout);
                            acts.push(Box::new(move |app: &mut App| {
                                app.git_op(trf("New branch {0}", &[&name]), move |repo, _| {
                                    crate::git::ops::create_branch(repo, &name, at, checkout)?;
                                    Ok(Done::msg(if checkout { trf("Created and checked out {0}", &[&name]) } else { trf("Created branch {0}", &[&name]) }))
                                })
                            }));
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
                GitDialog::RenameBranch { old, new } => {
                    title(ui, &th, icons::EDIT, &trf("Rename {0}", &[old]));
                    field(ui, &th, new, "New name", first);
                    let valid = valid_branch(new) && new.trim() != old;
                    match buttons(ui, &th, "Rename", valid, false) {
                        Some(true) => {
                            let (old, new) = (old.clone(), new.trim().to_string());
                            acts.push(Box::new(move |app: &mut App| {
                                app.git_op(tr("Rename branch"), move |repo, _| {
                                    crate::git::ops::rename_branch(repo, &old, &new)?;
                                    Ok(Done::msg(trf("Renamed {0} to {1}", &[&old, &new])))
                                })
                            }));
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
                GitDialog::DeleteBranch { name, upstream, delete_remote } => {
                    title(ui, &th, icons::DELETE, &trf("Delete {0}", &[name]));
                    paragraph(ui, &th, "The branch is deleted even if it has commits merged nowhere else (they stay reachable from the reflog for a while).");
                    if let Some(up) = upstream.as_ref() {
                        check(ui, &th, delete_remote, &trf("Also delete {0} on the remote", &[up]));
                    }
                    match buttons(ui, &th, "Delete", true, true) {
                        Some(true) => {
                            let (name, remote) = (name.clone(), upstream.clone().filter(|_| *delete_remote));
                            let cfg = self.git_net();
                            acts.push(Box::new(move |app: &mut App| {
                                app.git_op(trf("Delete {0}", &[&name]), move |repo, progress| {
                                    crate::git::ops::delete_branch(repo, &name)?;
                                    if let Some((remote, branch)) = remote.as_deref().and_then(|u| u.split_once('/')) {
                                        crate::git::remote::delete_remote_branch(repo, &cfg, remote, branch, progress)?;
                                    }
                                    Ok(Done::msg(trf("Deleted branch {0}", &[&name])))
                                })
                            }));
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
                GitDialog::NewTag { at, name, message, push } => {
                    title(ui, &th, icons::TAG, &trf("New tag on {0}", &[&gitbridge::short(*at)]));
                    field(ui, &th, name, "Tag name (v1.2.0)", first);
                    field(ui, &th, message, "Message (optional: an annotated tag)", false);
                    let remotes = self.git.snap.as_ref().map(|s| s.info.remotes.iter().map(|r| r.name.clone()).collect::<Vec<_>>()).unwrap_or_default();
                    let remote = remotes.iter().find(|r| *r == "origin").or(remotes.first()).cloned();
                    if let Some(remote) = &remote {
                        check(ui, &th, push, &trf("Push it to {0}", &[remote]));
                    }
                    let valid = !name.trim().is_empty() && git2::Reference::is_valid_name(&format!("refs/tags/{}", name.trim()));
                    match buttons(ui, &th, "Create", valid, false) {
                        Some(true) => {
                            let (name, message, at) = (name.trim().to_string(), message.clone(), *at);
                            let push_to = remote.filter(|_| *push);
                            let cfg = self.git_net();
                            acts.push(Box::new(move |app: &mut App| {
                                app.git_op(trf("Tag {0}", &[&name]), move |repo, progress| {
                                    crate::git::ops::create_tag(repo, &name, at, Some(&message), None)?;
                                    if let Some(remote) = push_to {
                                        crate::git::remote::push_tag(repo, &cfg, &remote, &name, false, progress)?;
                                        return Ok(Done::msg(trf("Created tag {0} and pushed it to {1}", &[&name, &remote])));
                                    }
                                    Ok(Done::msg(trf("Created tag {0}", &[&name])))
                                })
                            }));
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
                GitDialog::Stash { message, untracked } => {
                    title(ui, &th, icons::INVENTORY_2, "Stash changes");
                    paragraph(ui, &th, "Your local changes are put aside and the files come back to the last commit. Apply or pop the stash later from the Branches page.");
                    field(ui, &th, message, "Message (optional)", first);
                    check(ui, &th, untracked, "Include untracked files");
                    match buttons(ui, &th, "Stash", true, false) {
                        Some(true) => {
                            let (message, untracked) = (message.trim().to_string(), *untracked);
                            acts.push(Box::new(move |app: &mut App| {
                                app.git_op(tr("Stash"), move |repo, _| {
                                    let oid = crate::git::ops::stash_save(repo, &message, untracked, false, &[], None)?;
                                    Ok(Done::msg(trf("Stashed your changes ({0})", &[&gitbridge::short(oid)])))
                                })
                            }));
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
                GitDialog::Identity { name, email, global, then_commit } => {
                    title(ui, &th, icons::PERSON, "Your name and e-mail");
                    paragraph(ui, &th, "Git records them in every commit (user.name and user.email).");
                    field(ui, &th, name, "Name", first);
                    field(ui, &th, email, "E-mail", false);
                    check(ui, &th, global, "For every repository (global Git configuration)");
                    let valid = !name.trim().is_empty() && email.contains('@');
                    match buttons(ui, &th, if *then_commit { "Save and commit" } else { "Save" }, valid, false) {
                        Some(true) => {
                            let (name, email, global, then_commit) = (name.clone(), email.clone(), *global, *then_commit);
                            let root = self.git.root.clone();
                            acts.push(Box::new(move |app: &mut App| match gitbridge::set_identity(root.as_deref(), &name, &email, global) {
                                Ok(()) => {
                                    app.git_log(trf(if global { "Git identity set to {0} <{1}> (global)" } else { "Git identity set to {0} <{1}>" }, &[&name, &email]), false);
                                    app.git_refresh_soon(0.0);
                                    if then_commit {
                                        app.git_commit_with(false, false);
                                    }
                                }
                                Err(error) => app.error(trf("Could not save the identity: {0}", &[&error.to_string()])),
                            }));
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
                GitDialog::SetUpstream { branch, choices, selected } => {
                    title(ui, &th, icons::CLOUD_SYNC, &trf("Upstream of {0}", &[branch]));
                    paragraph(ui, &th, "The remote branch that pull and push use, and that ahead / behind counts compare with.");
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        for choice in choices.iter() {
                            if widgets::menu_check(ui, &th, selected == choice, choice) {
                                *selected = choice.clone();
                            }
                        }
                    });
                    match buttons(ui, &th, "Set upstream", !selected.is_empty(), false) {
                        Some(true) => {
                            let (branch, upstream) = (branch.clone(), selected.clone());
                            acts.push(Box::new(move |app: &mut App| {
                                app.git_op(tr("Set upstream"), move |repo, _| {
                                    crate::git::ops::set_upstream(repo, &branch, Some(&upstream))?;
                                    Ok(Done::msg(trf("{0} now tracks {1}", &[&branch, &upstream])))
                                })
                            }));
                            keep = false;
                        }
                        Some(false) => keep = false,
                        None => {}
                    }
                }
            }
        });
        ui.ctx().data_mut(|d| d.insert_temp(Id::unique("git-dialog-shown"), keep));
        if modal.should_close() {
            keep = false;
        }
        if keep && self.git.dialog.is_none() {
            self.git.dialog = Some(dialog);
        }
        for act in acts {
            act(self);
        }
    }

    /// A question of the engine during a fetch, pull or push.
    fn git_auth_ui(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let Some(mut prompt) = self.git.auth.pop_front() else { return };
        let mut answered: Option<bool> = None;
        egui::Modal::new(Id::unique("git-auth")).frame(widgets::dialog_frame(&th)).backdrop_color(Theme::alpha(egui::Color32::BLACK, if th.dark { 0.6 } else { 0.4 })).show(ui.ctx(), |ui| {
            ui.set_width(440.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            let focus = std::mem::take(&mut prompt.focus);
            match &prompt.request {
                AuthRequest::UserPass { url, .. } => {
                    title(ui, &th, icons::KEY, "Sign in to the remote");
                    paragraph(ui, &th, &trf("{0} asks for a user name and a password (or an access token).", &[url]));
                    let empty = prompt.user.is_empty();
                    field(ui, &th, &mut prompt.user, "User name", focus && empty);
                    input(ui, &th, &mut prompt.secret, "Password or token", true, focus && !empty);
                    check(ui, &th, &mut prompt.remember, "Remember until NextIDE is closed");
                    answered = buttons(ui, &th, "Sign in", !prompt.user.trim().is_empty() && !prompt.secret.is_empty(), false);
                }
                AuthRequest::Passphrase { key_path, .. } => {
                    title(ui, &th, icons::KEY, "SSH key passphrase");
                    paragraph(ui, &th, &trf("The key {0} is protected by a passphrase.", &[key_path]));
                    input(ui, &th, &mut prompt.secret, "Passphrase", true, focus);
                    answered = buttons(ui, &th, "Unlock", !prompt.secret.is_empty(), false);
                }
                AuthRequest::HostKey { host, fingerprint, .. } => {
                    title(ui, &th, icons::SECURITY, "Unknown SSH host");
                    paragraph(ui, &th, &trf("The authenticity of {0} cannot be established. Its key fingerprint is:", &[host]));
                    ui.add(egui::Label::new(egui::RichText::new(fingerprint).font(widgets::mono(12.0)).color(th.c.on_surface)).wrap());
                    paragraph(ui, &th, "Trust it only if it is the fingerprint published by the server's owner. It is then added to ~/.ssh/known_hosts.");
                    answered = buttons(ui, &th, "Trust and connect", true, false);
                }
            }
        });
        let Some(ok) = answered else {
            self.git.auth.push_front(prompt);
            return;
        };
        match prompt.request {
            AuthRequest::UserPass { url, reply, .. } => {
                let answer = ok.then(|| (prompt.user.trim().to_string(), prompt.secret.clone(), prompt.remember));
                if let Some((user, secret, true)) = &answer {
                    let host = crate::git::remote::url_host(&url);
                    self.git.credentials.retain(|c| !c.host.eq_ignore_ascii_case(&host));
                    self.git.credentials.push(HostCredential { host, username: user.clone(), secret: secret.clone() });
                }
                let _ = reply.send(answer);
            }
            AuthRequest::Passphrase { reply, .. } => {
                let _ = reply.send(ok.then(|| prompt.secret.clone()));
            }
            AuthRequest::HostKey { reply, .. } => {
                let _ = reply.send(ok);
            }
        }
    }
}
