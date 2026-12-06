//! The Git window (left): the solution's repository through FalconGit's engine (`crate::git`)
//! and NextIDE's glue (`crate::core::gitbridge`). Its state is loaded off the UI thread and
//! refreshed after saves, after Git operations, when the window gets the focus back and on a
//! slow timer. Operations run on worker threads one after the other (a fetch alongside); each
//! one sends its result back as a closure applied to the app (`Msg::Git`).
//!
//! Pages: Changes and commit (`git_changes.rs`), Branches (`git_branches.rs`), Log
//! (`git_log.rs`). Diffs, blame, file history and the full log open as editor tabs
//! (`git_tabs.rs`); dialogs and the authentication prompts are in `git_dialogs.rs`.
//!
//! The operation runner (`git_op`, `Done`, follow-ups such as the force push offer) follows
//! FalconGit's `src/tab.rs` and `src/jobs.rs`; the prompt bridge follows its `src/app.rs`.

use super::app::{App, Msg, Tool};
use super::git_dialogs::GitDialog;
use super::icons;
use super::theme::Theme;
use super::widgets::{self, Btn};
use crate::core::build::Severity;
use crate::core::gitbridge::{self, Done, Snapshot};
use crate::core::i18n::{tr, trf};
use crate::git::remote::{AuthRequest, HostCredential};
use crossbeam_channel::Sender;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Ui, pos2, vec2};
use git2::Repository;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Work done off the UI thread hands its result back as a closure run on the app.
pub type GitApply = Box<dyn FnOnce(&mut App) + Send>;
/// Something to do once the widgets of the frame are drawn (they borrow the app).
pub(super) type Act = Box<dyn FnOnce(&mut App)>;
/// The body of an operation: runs on a worker thread with the repository and a progress sink.
type OpBody = Box<dyn FnOnce(&mut Repository, &(dyn Fn(String) + Sync)) -> anyhow::Result<Done> + Send>;

/// How often the state is re-read while nothing else asks for it (seconds).
const REFRESH_EVERY: f64 = 10.0;

pub(super) fn next_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Sends a closure to run on the app (from a worker thread).
pub(super) fn send(tx: &Sender<Msg>, ctx: &egui::Context, apply: impl FnOnce(&mut App) + Send + 'static) {
    let _ = tx.send(Msg::Git(Box::new(apply)));
    ctx.request_repaint();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Changes,
    Branches,
    Log,
}

/// The lists of the Changes page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Area {
    Conflicted,
    Staged,
    Unstaged,
}

/// An operation running.
pub struct Busy {
    pub id: u64,
    pub label: String,
    pub progress: String,
    /// Runs alongside the others (fetch).
    pub parallel: bool,
}

struct QueuedOp {
    label: String,
    parallel: bool,
    body: OpBody,
    on_success: Option<Act>,
}

/// A line of the Git log (operations, their messages and errors).
pub struct LogLine {
    pub time: String,
    pub text: String,
    pub error: bool,
}

/// A credential, passphrase or host-key question of the engine, waiting for the user.
pub struct AuthPrompt {
    pub request: AuthRequest,
    pub user: String,
    pub secret: String,
    pub remember: bool,
    pub focus: bool,
}

/// Changed-line marks of an open file: the HEAD text they are computed against.
#[derive(Default)]
pub(super) struct GutterEntry {
    /// Buffer version and HEAD the marks were computed for.
    pub version: Option<(u64, Option<git2::Oid>)>,
    pub pending: bool,
}

/// What the Git window shows and remembers.
#[derive(Default)]
pub struct GitView {
    /// The solution folder the repository was looked for from, and the repository found.
    pub discovered_for: Option<PathBuf>,
    pub discovering: bool,
    pub root: Option<PathBuf>,
    pub snap: Option<Arc<Snapshot>>,
    pub loading: bool,
    pub load_error: Option<String>,
    pub refresh_due: Option<f64>,
    pub last_load: f64,
    pub was_focused: bool,
    pub page: Page,
    // Commit box.
    pub summary: String,
    pub description: String,
    pub amend: bool,
    /// The message typed before "Amend" filled in the last one (restored when unticked).
    pub before_amend: Option<(String, String)>,
    pub focus_summary: bool,
    /// The repository state the merge message was filled in for.
    pub prefilled_for: Option<crate::git::RepoOpState>,
    /// Selected row of the Changes page.
    pub selected: Option<(Area, String)>,
    pub tree_view: bool,
    pub collapsed: HashSet<String>,
    // Branches page.
    pub branch_filter: String,
    // Operations.
    pub running: Vec<Busy>,
    queue: VecDeque<QueuedOp>,
    on_success: HashMap<u64, Act>,
    pub log: Vec<LogLine>,
    pub show_log: bool,
    pub dialog: Option<GitDialog>,
    pub auth: VecDeque<AuthPrompt>,
    /// User names and passwords typed this session ("remember"), tried before prompting again.
    pub credentials: Vec<HostCredential>,
    pub pull_rebase: bool,
    // Editor tabs (diff, blame, history, log) by the path of their document.
    pub tabs: HashMap<PathBuf, super::git_tabs::GitTab>,
    /// The diff tab opened by a single click, replaced by the next one.
    pub preview_tab: Option<PathBuf>,
    // Log.
    pub graph: Option<Arc<crate::git::Graph>>,
    pub graph_signature: u64,
    pub graph_loading: bool,
    pub history: super::git_log::LogUi,
    // Editor gutter.
    pub(super) gutter: HashMap<PathBuf, GutterEntry>,
    pub(super) heads: HashMap<PathBuf, (Option<git2::Oid>, Option<Arc<String>>)>,
    pub(super) mark_popup: Option<super::git_editor::MarkPopup>,
}

impl GitView {
    pub fn busy(&self) -> bool {
        !self.running.is_empty() || !self.queue.is_empty()
    }
}

impl App {
    // ------------------------------------------------------------------ state

    /// Per-frame: finds the repository of a newly opened solution, schedules refreshes,
    /// collects the engine's authentication questions, keeps the gutter marks current.
    pub(super) fn pump_git(&mut self, now: f64) {
        let solution_root = self.solution.as_ref().map(|s| s.root.clone());
        if solution_root != self.git.discovered_for {
            self.git_switch_solution(solution_root);
        }
        while let Ok(request) = crate::git::remote::auth_requests().try_recv() {
            let user = match &request {
                AuthRequest::UserPass { username, .. } => username.clone().unwrap_or_default(),
                _ => String::new(),
            };
            self.git.auth.push_back(AuthPrompt { request, user, secret: String::new(), remember: true, focus: true });
        }
        if self.git.root.is_none() {
            return;
        }
        let focused = self.ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.git.was_focused {
            self.git_refresh_soon(now + 0.2);
        }
        self.git.was_focused = focused;
        if focused && self.git.refresh_due.is_none() && !self.git.loading && now - self.git.last_load > REFRESH_EVERY {
            self.git.refresh_due = Some(now);
        }
        if let Some(due) = self.git.refresh_due {
            if now >= due && !self.git.loading {
                self.git.refresh_due = None;
                self.git_load();
            } else if now < due {
                self.ctx.request_repaint_after_secs((due - now) as f32);
            }
        }
        self.ctx.request_repaint_after_secs(REFRESH_EVERY as f32);
        // Tabs whose document was closed.
        let open: HashSet<&PathBuf> = self.docs.iter().map(|d| &d.path).collect();
        self.git.tabs.retain(|path, _| open.contains(path));
        self.git_pump_gutter(now);
    }

    /// A solution was opened (or closed): forget the previous repository, look for the new one.
    fn git_switch_solution(&mut self, solution_root: Option<PathBuf>) {
        let keep_rebase = self.git.pull_rebase;
        let log = std::mem::take(&mut self.git.log);
        let credentials = std::mem::take(&mut self.git.credentials);
        self.git = GitView { discovered_for: solution_root.clone(), pull_rebase: keep_rebase, log, credentials, ..Default::default() };
        self.explorer.vcs = Arc::new(HashMap::new());
        let Some(start) = solution_root else { return };
        self.git.discovering = true;
        self.spawn(move |tx, ctx| {
            let found = gitbridge::discover(&start);
            send(tx, ctx, move |app| {
                if app.git.discovered_for.as_ref() != Some(&start) {
                    return;
                }
                app.git.discovering = false;
                app.git.root = found;
                if app.git.root.is_some() {
                    app.git_load();
                }
            });
        });
    }

    /// Re-reads the state at `when` (seconds, the UI clock), unless a refresh comes sooner.
    pub(super) fn git_refresh_soon(&mut self, when: f64) {
        self.git.refresh_due = Some(self.git.refresh_due.map_or(when, |d| d.min(when)));
    }

    /// A file was saved: the state (and the diff tabs) may have changed.
    pub(super) fn git_file_saved(&mut self, path: &Path) {
        if self.git.root.as_ref().is_some_and(|root| path.starts_with(root)) {
            let now = self.ctx.input(|i| i.time);
            self.git_refresh_soon(now + 0.4);
        }
    }

    fn git_load(&mut self) {
        let Some(root) = self.git.root.clone() else { return };
        self.git.loading = true;
        self.spawn(move |tx, ctx| {
            let result = gitbridge::load(&root).map_err(|e| format!("{e:#}"));
            send(tx, ctx, move |app| app.git_loaded(root, result));
        });
    }

    fn git_loaded(&mut self, root: PathBuf, result: Result<Snapshot, String>) {
        if self.git.root.as_ref() != Some(&root) {
            return;
        }
        self.git.loading = false;
        self.git.last_load = self.ctx.input(|i| i.time);
        let snap = match result {
            Ok(snap) => snap,
            Err(error) => {
                // The repository may have been deleted: look again from the solution.
                if !root.join(".git").exists() {
                    let start = self.git.discovered_for.clone();
                    self.git.discovered_for = None;
                    self.git_switch_solution(start);
                } else {
                    self.git.load_error = Some(error);
                }
                return;
            }
        };
        self.git.load_error = None;
        let head_moved = self.git.snap.as_ref().map(|s| s.info.head_oid) != Some(snap.info.head_oid);
        // A merge, cherry-pick or revert prepared a message: the commit box starts with it.
        if snap.info.state != crate::git::RepoOpState::Clean {
            if self.git.prefilled_for != Some(snap.info.state) && self.git.summary.trim().is_empty() {
                if let Some(message) = &snap.merge_message {
                    let (summary, description) = split_message(message);
                    self.git.summary = summary;
                    self.git.description = description;
                }
                self.git.prefilled_for = Some(snap.info.state);
            }
        } else {
            self.git.prefilled_for = None;
        }
        self.explorer.vcs = Arc::new(gitbridge::file_states(&snap));
        if let Some((_, path)) = &self.git.selected {
            let path = path.clone();
            if !snap.status.unstaged.iter().chain(&snap.status.staged).chain(&snap.status.conflicted).any(|f| f.path == path) {
                self.git.selected = None;
            }
        }
        if head_moved {
            self.git.heads.clear();
            for entry in self.git.gutter.values_mut() {
                entry.version = None;
            }
        }
        let snap = Arc::new(snap);
        self.git.snap = Some(snap.clone());
        self.git_reload_tabs(&snap);
        self.git_graph_if_needed(false);
    }

    /// The commit graph, loaded when the log is shown and the references moved.
    pub(super) fn git_graph_if_needed(&mut self, force: bool) {
        let Some(snap) = self.git.snap.clone() else { return };
        let wanted = self.git.page == Page::Log || self.git.tabs.values().any(|t| matches!(t, super::git_tabs::GitTab::Log));
        if !wanted || self.git.graph_loading {
            return;
        }
        let signature = gitbridge::refs_signature(&snap.info);
        if !force && self.git.graph.is_some() && signature == self.git.graph_signature {
            return;
        }
        self.git.graph_loading = true;
        let root = snap.root.clone();
        let info = snap.info.clone();
        let max = self.git.history.max_commits();
        self.spawn(move |tx, ctx| {
            let result = gitbridge::load_graph(&root, &info, max).map_err(|e| format!("{e:#}"));
            send(tx, ctx, move |app| {
                app.git.graph_loading = false;
                match result {
                    Ok(graph) => {
                        app.git.graph = Some(Arc::new(graph));
                        app.git.graph_signature = signature;
                        app.git_history_search();
                    }
                    Err(error) => app.git_log(trf("Could not read the history: {0}", &[&error]), true),
                }
            });
        });
    }

    // ------------------------------------------------------------------ operations

    /// Runs a Git operation on a worker thread, after the ones already running; the state is
    /// re-read when it ends, its message goes to the log (errors also to a toast).
    pub(super) fn git_op(&mut self, label: impl Into<String>, body: impl FnOnce(&mut Repository, &(dyn Fn(String) + Sync)) -> anyhow::Result<Done> + Send + 'static) {
        self.git_queue(label.into(), false, Box::new(body), None);
    }

    /// The same, with something done on the UI thread when it succeeds.
    pub(super) fn git_op_then(&mut self, label: impl Into<String>, body: impl FnOnce(&mut Repository, &(dyn Fn(String) + Sync)) -> anyhow::Result<Done> + Send + 'static, on_success: impl FnOnce(&mut App) + 'static) {
        self.git_queue(label.into(), false, Box::new(body), Some(Box::new(on_success)));
    }

    fn git_queue(&mut self, label: String, parallel: bool, body: OpBody, on_success: Option<Act>) {
        if self.git.root.is_none() {
            return;
        }
        self.git.queue.push_back(QueuedOp { label, parallel, body, on_success });
        self.git_start_next();
    }

    fn git_start_next(&mut self) {
        while let Some(op) = self.git.queue.front() {
            if !op.parallel && self.git.running.iter().any(|b| !b.parallel) {
                return;
            }
            let Some(op) = self.git.queue.pop_front() else { return };
            let Some(root) = self.git.root.clone() else { return };
            let id = next_id();
            self.git.running.push(Busy { id, label: op.label.clone(), progress: String::new(), parallel: op.parallel });
            if let Some(after) = op.on_success {
                self.git.on_success.insert(id, after);
            }
            let (label, body) = (op.label, op.body);
            self.spawn(move |tx, ctx| {
                let (ptx, pctx) = (tx.clone(), ctx.clone());
                let last = std::sync::Mutex::new((std::time::Instant::now() - std::time::Duration::from_secs(1), String::new()));
                let progress = move |text: String| {
                    // At most ten updates a second while a transfer reports every object; a new
                    // step ("Fetching secure…") always shows.
                    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
                    let step = |t: &str| t.chars().filter(|c| !c.is_ascii_digit()).collect::<String>();
                    if last.0.elapsed().as_millis() < 100 && step(&last.1) == step(&text) {
                        return;
                    }
                    *last = (std::time::Instant::now(), text.clone());
                    send(&ptx, &pctx, move |app| {
                        if let Some(busy) = app.git.running.iter_mut().find(|b| b.id == id) {
                            busy.progress = text;
                        }
                    });
                };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gitbridge::open(&root).and_then(|mut repo| body(&mut repo, &progress))));
                let result = match result {
                    Ok(result) => result.map_err(|e| format!("{e:#}")),
                    Err(_) => Err(tr("internal error in the Git engine").to_string()),
                };
                send(tx, ctx, move |app| app.git_op_done(id, label, result));
            });
        }
    }

    fn git_op_done(&mut self, id: u64, label: String, result: Result<Done, String>) {
        self.git.running.retain(|b| b.id != id);
        let after = self.git.on_success.remove(&id);
        match result {
            Ok(done) => {
                if let Some(message) = &done.message {
                    self.git_log(message.clone(), false);
                    let severity = if done.conflicts { None } else { Some(Severity::Info) };
                    self.toast(message.clone(), severity);
                }
                if done.conflicts {
                    self.git.page = Page::Changes;
                    self.show_tool(Tool::Git);
                }
                if let Some((remote, local, remote_branch)) = done.offer_force {
                    self.git_log(trf("Push of {0} to {1}/{2} rejected: the remote has commits you do not have", &[&local, &remote, &remote_branch]), true);
                    self.git.dialog = Some(GitDialog::ForcePush { remote, local, remote_branch });
                } else if let Some(after) = after {
                    after(self);
                }
            }
            Err(error) => {
                self.git_log(trf("{0} failed: {1}", &[&label, &error]), true);
                self.error(trf("{0}: {1}", &[&label, tr(&gitbridge::friendly_error(&error))]));
            }
        }
        let now = self.ctx.input(|i| i.time);
        self.git_refresh_soon(now);
        self.git_start_next();
    }

    pub(super) fn git_log(&mut self, text: impl Into<String>, error: bool) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let time = format!("{:02}:{:02}:{:02}", (secs / 3600) % 24, (secs / 60) % 60, secs % 60);
        self.git.log.push(LogLine { time: format!("{time} UTC"), text: text.into(), error });
        if self.git.log.len() > 500 {
            self.git.log.remove(0);
        }
    }

    /// The network settings of an operation the user started (prompts allowed).
    pub(super) fn git_net(&self) -> crate::git::remote::NetConfig {
        gitbridge::net_config(&self.git.credentials, true)
    }

    pub(super) fn git_init(&mut self) {
        let Some(root) = self.git.discovered_for.clone() else { return };
        self.spawn(move |tx, ctx| {
            let result = gitbridge::init(&root).map_err(|e| format!("{e:#}"));
            send(tx, ctx, move |app| match result {
                Ok(()) => {
                    app.git_log(trf("Initialized a repository in {0}", &[&root.display().to_string()]), false);
                    app.toast("Git repository created", Some(Severity::Info));
                    let start = app.git.discovered_for.clone();
                    app.git.discovered_for = None;
                    app.git_switch_solution(start);
                }
                Err(error) => app.error(trf("Could not create the repository: {0}", &[&error])),
            });
        });
    }

    pub(super) fn git_fetch(&mut self) {
        let cfg = self.git_net();
        self.git_queue(tr("Fetch").into(), true, Box::new(move |repo, progress| {
            crate::git::remote::fetch_all(repo, &cfg, true, progress)?;
            Ok(Done::msg(tr("Fetched from every remote")))
        }), None);
    }

    pub(super) fn git_pull(&mut self, rebase: bool) {
        let cfg = self.git_net();
        let mode = if rebase { crate::git::remote::PullMode::Rebase } else { crate::git::remote::PullMode::Merge };
        self.git_op(tr("Pull"), move |repo, progress| Ok(gitbridge::outcome(crate::git::remote::pull(repo, &cfg, mode, None, progress)?, "Pull")));
    }

    /// Pushes the current branch (to its upstream, or to origin with the same name, which
    /// becomes the upstream).
    pub(super) fn git_push(&mut self) {
        let Some(snap) = self.git.snap.clone() else { return };
        let (remote, local, remote_branch, set_upstream) = match gitbridge::push_plan(&snap.info) {
            Ok(plan) => plan,
            Err(error) => return self.error(tr(&error.to_string()).to_string()),
        };
        let cfg = self.git_net();
        self.git_op(tr("Push"), move |repo, progress| gitbridge::push(repo, &cfg, &remote, &local, &remote_branch, set_upstream, progress));
    }

    pub(super) fn git_force_push(&mut self, remote: String, local: String, remote_branch: String) {
        let cfg = self.git_net();
        self.git_op(tr("Force push"), move |repo, progress| {
            gitbridge::push_force_with_lease(repo, &cfg, &remote, &local, &remote_branch, progress)?;
            Ok(Done::msg(trf("Force-pushed {0} to {1}/{2} (with lease)", &[&local, &remote, &remote_branch])))
        });
    }

    /// Checks out a local branch; with local changes, asks whether to carry them over.
    pub(super) fn git_checkout(&mut self, branch: String) {
        let dirty = self.git.snap.as_ref().is_some_and(|s| gitbridge::is_dirty(&s.status));
        if dirty {
            self.git.dialog = Some(GitDialog::CheckoutDirty { branch });
            return;
        }
        self.git_op(trf("Checkout {0}", &[&branch]), move |repo, _| gitbridge::checkout(repo, &branch, false));
    }

    pub(super) fn git_checkout_remote(&mut self, remote_branch: String) {
        self.git_op(trf("Checkout {0}", &[&remote_branch]), move |repo, _| {
            let local = crate::git::ops::checkout_remote_branch(repo, &remote_branch, None)?;
            Ok(Done::msg(trf("Checked out {0} (tracking {1})", &[&local, &remote_branch])))
        });
    }

    // ------------------------------------------------------------------ the window

    pub(super) fn git_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        if self.solution.is_none() {
            super::panels::empty_state(ui, &th, icons::ACCOUNT_TREE, "No solution open", "Open a solution or a folder to see its Git repository.");
            return;
        }
        let Some(snap) = self.git.snap.clone() else {
            if self.git.discovering || self.git.loading {
                super::panels::empty_state(ui, &th, icons::HOURGLASS_EMPTY, "Reading the repository…", "");
            } else if let Some(error) = self.git.load_error.clone() {
                super::panels::empty_state(ui, &th, icons::ERROR, "The repository cannot be read", &error);
            } else {
                super::panels::empty_state(ui, &th, icons::ACCOUNT_TREE, "Not a Git repository", "The solution's folder is not in a Git repository. Create one to track its changes.");
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    if widgets::button(ui, &th, Btn::Filled, Some(icons::ADD), "Initialize repository").on_hover_text(tr("git init in the solution's folder")).clicked() {
                        self.git_init();
                    }
                });
            }
            return;
        };
        let mut acts: Vec<Act> = Vec::new();
        self.git_header(ui, &th, &snap, &mut acts);
        self.git_operation_banner(ui, &th, &snap, &mut acts);
        // Tabs: Changes, Branches, Log.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(4.0);
            let changes = snap.status.total();
            for (page, glyph, text, badge) in [
                (Page::Changes, icons::EDIT_NOTE, "Changes", Some((changes, c.primary))),
                (Page::Branches, icons::ACCOUNT_TREE, "Branches", None),
                (Page::Log, icons::HISTORY, "Log", None),
            ] {
                let glyph = if ui.available_width() < 300.0 { None } else { Some(glyph) };
                if widgets::tab(ui, &th, glyph, text, badge, self.git.page == page).clicked() {
                    acts.push(Box::new(move |app: &mut App| {
                        app.git.page = page;
                        app.git_graph_if_needed(false);
                    }));
                }
            }
        });
        // What runs, or a plain divider.
        if let Some(busy) = self.git.running.first() {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
            widgets::paint_progress(ui, &th, rect, None);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                let text = if busy.progress.is_empty() { format!("{}…", busy.label) } else { trf("{0}: {1}", &[&busy.label, &busy.progress]) };
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width() - 12.0, 18.0), Sense::hover());
                widgets::paint_text_clipped(ui, pos2(rect.left(), rect.center().y), rect.width(), &text, widgets::small(), c.on_surface_variant);
            });
        } else {
            widgets::divider(ui, &th);
        }
        if self.git.show_log {
            self.git_log_console(ui, &th);
        }
        match self.git.page {
            Page::Changes => self.git_changes_page(ui, &th, &snap, &mut acts),
            Page::Branches => self.git_branches_page(ui, &th, &snap, &mut acts),
            Page::Log => self.git_log_page(ui, &th, &snap, &mut acts),
        }
        for act in acts {
            act(self);
        }
    }

    /// Branch (with ahead / behind) and the network buttons.
    fn git_header(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let c = th.c;
        let busy = self.git.busy();
        ui.horizontal(|ui| {
            ui.set_height(widgets::dense(34.0));
            ui.add_space(6.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            let buttons = 4.0 * (widgets::dense(32.0) + 2.0) + 8.0;
            let width = (ui.available_width() - buttons).max(60.0);
            let response = branch_chip(ui, th, snap, width);
            egui::Popup::menu(&response).show(|ui| {
                ui.set_min_width(240.0);
                self.git_branch_menu(ui, th, snap, acts);
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let more = widgets::icon_button(ui, th, icons::MORE_VERT, "More Git actions");
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(230.0);
                    if widgets::menu_item(ui, th, icons::REFRESH, "Refresh", "", true) {
                        acts.push(Box::new(|app: &mut App| app.git_refresh_soon(0.0)));
                    }
                    if widgets::menu_check(ui, th, self.git.pull_rebase, "Pull with rebase") {
                        acts.push(Box::new(|app: &mut App| app.git.pull_rebase = !app.git.pull_rebase));
                    }
                    ui.separator();
                    if widgets::menu_item(ui, th, icons::HISTORY, "Open the log in the editor", "", true) {
                        acts.push(Box::new(|app: &mut App| app.git_open_log_tab()));
                    }
                    if widgets::menu_item(ui, th, icons::INVENTORY_2, "Stash changes…", "", !snap.status.is_clean()) {
                        acts.push(Box::new(|app: &mut App| app.git.dialog = Some(GitDialog::stash())));
                    }
                    if widgets::menu_item(ui, th, icons::PERSON, "Name and e-mail…", "", true) {
                        let (name, email) = (snap.user_name.clone().unwrap_or_default(), snap.user_email.clone().unwrap_or_default());
                        acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::Identity { name, email, global: true, then_commit: false })));
                    }
                    if widgets::menu_check(ui, th, self.git.show_log, "Show the Git log") {
                        acts.push(Box::new(|app: &mut App| app.git.show_log = !app.git.show_log));
                    }
                });
                let (ahead, behind) = snap.tracking().unwrap_or((0, 0));
                let has_remote = !snap.info.remotes.is_empty();
                ui.add_enabled_ui(has_remote && !busy, |ui| {
                    let tip = if ahead > 0 { trf("Push {0} commit(s)", &[&ahead.to_string()]) } else { "Push".to_string() };
                    let color = if ahead > 0 { c.primary } else { c.on_surface_variant };
                    if widgets::icon_button_colored(ui, th, icons::UPLOAD, &tip, color, widgets::dense(32.0)).clicked() {
                        acts.push(Box::new(|app: &mut App| app.git_push()));
                    }
                    let tip = match (behind > 0, self.git.pull_rebase) {
                        (false, false) => "Pull".to_string(),
                        (true, false) => trf("Pull {0} commit(s)", &[&behind.to_string()]),
                        (false, true) => "Pull (rebase)".to_string(),
                        (true, true) => trf("Pull {0} commit(s) (rebase)", &[&behind.to_string()]),
                    };
                    let color = if behind > 0 { c.primary } else { c.on_surface_variant };
                    if widgets::icon_button_colored(ui, th, icons::DOWNLOAD, &tip, color, widgets::dense(32.0)).clicked() {
                        let rebase = self.git.pull_rebase;
                        acts.push(Box::new(move |app: &mut App| app.git_pull(rebase)));
                    }
                });
                ui.add_enabled_ui(has_remote && !self.git.running.iter().any(|b| b.parallel), |ui| {
                    if widgets::icon_button(ui, th, icons::CLOUD_DOWNLOAD, "Fetch from every remote").clicked() {
                        acts.push(Box::new(|app: &mut App| app.git_fetch()));
                    }
                });
            });
        });
    }

    /// Merge, rebase, cherry-pick or revert in progress: what to do next.
    fn git_operation_banner(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let state = snap.info.state;
        if state == crate::git::RepoOpState::Clean {
            return;
        }
        let c = th.c;
        let conflicts = snap.status.conflicted.len();
        egui::Frame::NONE.fill(c.tertiary_container).corner_radius(CornerRadius::same(widgets::RADIUS_M)).inner_margin(egui::Margin::symmetric(10, 8)).outer_margin(egui::Margin::symmetric(6, 4)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::WARNING, 18.0, c.on_tertiary_container);
                let detail = if conflicts > 0 { trf("{0} — {1} conflicted file(s)", &[tr(state.label()), &conflicts.to_string()]) } else { trf("{0} — no conflicts left", &[tr(state.label())]) };
                ui.add(egui::Label::new(egui::RichText::new(detail).font(widgets::label()).color(c.on_tertiary_container)).wrap());
            });
            ui.horizontal_wrapped(|ui| {
                let rebase = state == crate::git::RepoOpState::Rebase;
                ui.add_enabled_ui(conflicts == 0, |ui| {
                    let tip = if rebase { "Commit the resolved changes and apply the next commits" } else { "Commit the result (with the message of the commit box)" };
                    if widgets::button(ui, th, Btn::Filled, Some(icons::PLAY_ARROW), "Continue").on_hover_text(tr(tip)).clicked() {
                        acts.push(Box::new(|app: &mut App| app.git_continue()));
                    }
                });
                if rebase && widgets::button(ui, th, Btn::Tonal, Some(icons::LAST_PAGE), "Skip").on_hover_text(tr("Drop the commit being applied and go on")).clicked() {
                    acts.push(Box::new(|app: &mut App| {
                        app.git_op(tr("Skip commit"), |repo, _| Ok(gitbridge::outcome(crate::git::ops::rebase_skip(repo, None)?, "Rebase")));
                    }));
                }
                if widgets::button(ui, th, Btn::Text, Some(icons::BLOCK), "Abort").on_hover_text(tr("Go back to where you were before it started")).clicked() {
                    acts.push(Box::new(|app: &mut App| {
                        app.git.dialog = Some(GitDialog::confirm("Abort the operation?", "Your branch and files go back to their state before it started; resolved conflicts are lost.", "Abort", |app: &mut App| {
                            app.git.summary.clear();
                            app.git.description.clear();
                            app.git_op(tr("Abort"), |repo, _| {
                                crate::git::ops::abort_operation(repo)?;
                                Ok(Done::msg(tr("Operation aborted")))
                            });
                        }));
                    }));
                }
            });
        });
    }

    pub(super) fn git_continue(&mut self) {
        let message = commit_message(&self.git.summary, &self.git.description);
        self.git_op_then(tr("Continue"), move |repo, _| gitbridge::continue_operation(repo, &message), |app: &mut App| {
            app.git.summary.clear();
            app.git.description.clear();
        });
    }

    /// Local branches to switch to, and branch actions (the branch chip and the status bar).
    pub(super) fn git_branch_menu(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let head = snap.info.head_oid;
        if widgets::menu_item(ui, th, icons::ADD, "New branch…", "", head.is_some()) {
            let label = snap.branch_label();
            acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::new_branch(head, &label))));
        }
        if widgets::menu_item(ui, th, icons::CLOUD_DOWNLOAD, "Fetch", "", !snap.info.remotes.is_empty()) {
            acts.push(Box::new(|app: &mut App| app.git_fetch()));
        }
        if widgets::menu_item(ui, th, icons::ACCOUNT_TREE, "Open the Git window", "", true) {
            acts.push(Box::new(|app: &mut App| {
                app.git.page = Page::Branches;
                app.show_tool(Tool::Git);
            }));
        }
        let branches: Vec<&crate::git::BranchInfo> = snap.info.local.iter().filter(|b| !b.is_head).collect();
        if !branches.is_empty() {
            ui.separator();
            widgets::text(ui, "Switch to", widgets::label_small(), th.c.on_surface_variant);
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for branch in branches {
                    let name = branch.name.clone();
                    if widgets::menu_item(ui, th, icons::ACCOUNT_TREE, &branch.name, "", true) {
                        acts.push(Box::new(move |app: &mut App| app.git_checkout(name)));
                    }
                }
            });
        }
    }

    fn git_log_console(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let height = 130.0_f32.min(ui.available_height() * 0.4);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let inner = rect.shrink2(vec2(6.0, 2.0));
        ui.painter().rect_filled(inner, CornerRadius::same(widgets::RADIUS_S), c.surface_container);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner.shrink(6.0)).layout(Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().id_salt("git-log").auto_shrink([false, false]).stick_to_bottom(true).show(&mut child, |ui| {
            if self.git.log.is_empty() {
                widgets::text(ui, "Git operations and their errors show here.", widgets::small(), c.outline);
            }
            for line in &self.git.log {
                let color = if line.error { c.error } else { c.on_surface_variant };
                ui.add(egui::Label::new(egui::RichText::new(format!("{}  {}", line.time, line.text)).font(widgets::mono(11.5)).color(color)).wrap());
            }
        });
    }

    // ------------------------------------------------------------------ elsewhere

    /// The current branch in the status bar: a click opens the branch menu.
    pub(super) fn git_status_item(&mut self, ui: &mut Ui, th: &Theme) {
        let Some(snap) = self.git.snap.clone() else { return };
        let c = th.c;
        let mut text = snap.branch_label();
        if snap.info.state != crate::git::RepoOpState::Clean {
            text.push_str(&format!(" · {}", tr(snap.info.state.label())));
        }
        let (ahead, behind) = snap.tracking().unwrap_or((0, 0));
        let response = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                widgets::icon(ui, icons::ACCOUNT_TREE, 14.0, if self.git.busy() { c.primary } else { c.on_surface_variant });
                widgets::text(ui, text, widgets::small(), c.on_surface_variant);
                let width = tracking_width(ui, ahead, behind);
                if width > 0.0 {
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
                    paint_tracking(ui, rect.right(), rect.center().y, ahead, behind, c.on_surface_variant);
                }
            })
            .response
            .interact(Sense::click())
            .on_hover_text(trf("Git: {0} — click to switch branches", &[&snap.root.display().to_string()]));
        let mut acts: Vec<Act> = Vec::new();
        egui::Popup::menu(&response).show(|ui| {
            ui.set_min_width(240.0);
            self.git_branch_menu(ui, th, &snap, &mut acts);
        });
        for act in acts {
            act(self);
        }
        ui.add_space(8.0);
    }

    /// Number of changed files on the window's button.
    pub(super) fn git_badge(&self, th: &Theme) -> Option<(usize, Color32)> {
        let snap = self.git.snap.as_ref()?;
        let conflicts = snap.status.conflicted.len();
        if conflicts > 0 {
            return Some((conflicts, th.c.error));
        }
        let total = snap.status.total();
        (total > 0).then_some((total, th.c.primary))
    }

    /// Show the Git window on the Changes page with the commit message focused.
    pub(super) fn git_focus_commit(&mut self) {
        self.git.page = Page::Changes;
        self.git.focus_summary = true;
        self.show_tool(Tool::Git);
    }
}

/// Paints "↑2 ↓1" with arrow icons ending at `right`; returns its width.
pub(super) fn paint_tracking(ui: &Ui, right: f32, y: f32, ahead: usize, behind: usize, color: Color32) -> f32 {
    let mut x = right;
    for (glyph, count) in [(icons::ARROW_DOWNWARD, behind), (icons::ARROW_UPWARD, ahead)] {
        if count == 0 {
            continue;
        }
        let galley = ui.painter().layout_no_wrap(count.to_string(), widgets::small(), color);
        x -= galley.size().x;
        ui.painter().galley(pos2(x, y - galley.size().y / 2.0), galley, color);
        x -= 7.0;
        ui.painter().text(pos2(x, y), Align2::CENTER_CENTER, glyph, widgets::icon_font(12.0), color);
        x -= 9.0;
    }
    right - x
}

fn tracking_width(ui: &Ui, ahead: usize, behind: usize) -> f32 {
    [ahead, behind].iter().filter(|n| **n > 0).map(|n| widgets::text_width(ui, &n.to_string(), &widgets::small()) + 16.0).sum()
}

/// The current branch with ahead / behind counts, as a clickable chip.
fn branch_chip(ui: &mut Ui, th: &Theme, snap: &Snapshot, max_width: f32) -> egui::Response {
    let c = th.c;
    let label = snap.branch_label();
    let tracking = snap.tracking();
    let (ahead, behind) = tracking.unwrap_or((0, 0));
    let font = widgets::label();
    let counts_w = tracking_width(ui, ahead, behind);
    let width = (28.0 + widgets::text_width(ui, &label, &font) + counts_w + 26.0).min(max_width);
    let (rect, response) = ui.allocate_exact_size(vec2(width, widgets::dense(28.0)), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(widgets::RADIUS_S), c.secondary_container);
    if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(widgets::RADIUS_S), Theme::alpha(c.on_secondary_container, 0.08));
    }
    painter.text(pos2(rect.left() + 15.0, rect.center().y), Align2::CENTER_CENTER, icons::ACCOUNT_TREE, widgets::icon_font(16.0), c.on_secondary_container);
    let right = rect.right() - 22.0 - counts_w;
    widgets::paint_text_clipped(ui, pos2(rect.left() + 28.0, rect.center().y), right - rect.left() - 28.0, &label, font, c.on_secondary_container);
    paint_tracking(ui, rect.right() - 20.0, rect.center().y, ahead, behind, c.primary);
    ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::CENTER_CENTER, icons::ARROW_DROP_DOWN, widgets::icon_font(18.0), c.on_secondary_container);
    let upstream = snap.info.head_branch_info().and_then(|b| b.upstream.clone());
    let tip = match (upstream, tracking) {
        (Some(up), Some((a, b))) => trf("{0} tracks {1}: {2} to push, {3} to pull", &[&label, &up, &a.to_string(), &b.to_string()]),
        (Some(up), None) => trf("{0} tracks {1}", &[&label, &up]),
        _ => trf("{0} (no upstream: the first push sets it)", &[&label]),
    };
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip)
}

/// Splits a commit message into its summary (first line) and description.
pub(super) fn split_message(message: &str) -> (String, String) {
    let mut lines = message.lines();
    let summary = lines.next().unwrap_or_default().trim().to_string();
    let description = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    (summary, description)
}

pub(super) fn commit_message(summary: &str, description: &str) -> String {
    let mut message = summary.trim().to_string();
    if !description.trim().is_empty() {
        message.push_str("\n\n");
        message.push_str(description.trim());
    }
    message
}

/// Colour of a change letter.
pub(super) fn kind_color(th: &Theme, kind: crate::git::ChangeKind) -> Color32 {
    use crate::git::ChangeKind::*;
    match kind {
        Added | Copied => th.c.success,
        Untracked => Theme::alpha(th.c.success, 0.8),
        Deleted => th.c.error,
        Conflicted => th.c.error,
        Renamed | Typechange => th.c.tertiary,
        Modified | Unchanged => th.c.info,
    }
}

/// Colour of a file name in the explorer for its Git state.
pub fn state_color(th: &Theme, state: gitbridge::FileState) -> Color32 {
    match state {
        gitbridge::FileState::Modified => th.c.info,
        gitbridge::FileState::Added => th.c.success,
        gitbridge::FileState::Untracked => Theme::alpha(th.c.error, 0.85),
        gitbridge::FileState::Conflicted => th.c.error,
        gitbridge::FileState::Ignored => th.c.outline,
    }
}

/// "3 minutes ago", "yesterday", "12 Mar 2025": a commit date.
pub(super) fn relative_time(seconds: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let delta = (now - seconds).max(0);
    match delta {
        0..=59 => tr("just now").to_string(),
        60..=3599 => trf("{0} min ago", &[&(delta / 60).to_string()]),
        3600..=86_399 => trf("{0} h ago", &[&(delta / 3600).to_string()]),
        86_400..=172_799 => tr("yesterday").to_string(),
        172_800..=2_591_999 => trf("{0} days ago", &[&(delta / 86_400).to_string()]),
        _ => date(seconds),
    }
}

/// "2025-03-12 14:05" (UTC) for a Unix time.
pub(super) fn date(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let secs = seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", secs / 3600, (secs / 60) % 60)
}

/// A rectangle split at `y`: (top, bottom).
pub(super) fn split_at(rect: Rect, y: f32) -> (Rect, Rect) {
    (Rect::from_min_max(rect.min, pos2(rect.right(), y)), Rect::from_min_max(pos2(rect.left(), y), rect.max))
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates() {
        assert_eq!(super::date(0), "1970-01-01 00:00");
        assert_eq!(super::date(1_741_788_300), "2025-03-12 14:05");
        assert_eq!(super::split_message("Fix it\n\nBecause.\n"), ("Fix it".to_string(), "Because.".to_string()));
        assert_eq!(super::commit_message("Fix it ", " Because. "), "Fix it\n\nBecause.");
    }
}
