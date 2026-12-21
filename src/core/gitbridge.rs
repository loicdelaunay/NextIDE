//! Glue between NextIDE and the Git engine shared with FalconGit (`crate::git`, copied as it
//! is from FalconGit's `src/git`, see `scripts/sync-falcongit.sh`). What the IDE needs and the
//! engine does not do by itself lives here: finding the repository of a solution, a snapshot of
//! its state for the UI, diffs with syntax colours, changed lines for the editor gutter, the Git
//! identity, push plans and force-with-lease. No UI; everything here runs off the UI thread.
//!
//! Only the engine's public API is used, so that a sync from FalconGit needs few fixes here.

use crate::core::syntax::{Language, Syntax, Token};
use crate::git::diff::DiffSource;
use crate::git::ops::MergeOutcome;
use crate::git::remote::NetConfig;
use crate::git::{ChangeKind, FileChange, FileDiff, Graph, RepoInfo, WorkStatus};
use anyhow::{Result, anyhow, bail};
use git2::{Oid, Repository};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// The working folder of the repository containing `start` (the solution's folder or one of
/// its parents). None outside a repository and for bare repositories.
pub fn discover(start: &Path) -> Option<PathBuf> {
    let repo = Repository::discover(start).ok()?;
    let workdir = repo.workdir()?;
    // The same folder spelled as the solution's path (symbolic links, case), so that the
    // paths of open files start with it.
    let canonical = std::fs::canonicalize(workdir).ok();
    if let Some(canonical) = &canonical {
        for ancestor in start.ancestors() {
            if std::fs::canonicalize(ancestor).ok().as_ref() == Some(canonical) {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    Some(PathBuf::from(crate::git::repo::normalize_path(&workdir.to_string_lossy())))
}

pub fn open(root: &Path) -> Result<Repository> {
    crate::git::repo::open(&root.to_string_lossy())
}

/// What a new repository ignores when the folder has no `.gitignore` yet: build output and
/// the files of IDEs and package managers.
const DEFAULT_GITIGNORE: &str = "bin/\nobj/\n.vs/\n.idea/\n*.user\n*.suo\nTestResults/\nnode_modules/\ntarget/\n__pycache__/\n.venv/\n";

/// Creates a repository in `root` (branch `main`, nothing committed), with a `.gitignore` for
/// build output when there is none.
pub fn init(root: &Path) -> Result<()> {
    crate::git::ops::init_repo(&root.to_string_lossy(), "main", None, None, false)?;
    let ignore = root.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(ignore, DEFAULT_GITIGNORE)?;
    }
    Ok(())
}

/// What the Git window, the status bar, the explorer and the gutter show of a repository.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub root: PathBuf,
    pub info: RepoInfo,
    pub status: WorkStatus,
    /// `user.name` and `user.email` from the Git configuration (repository, then global).
    pub user_name: Option<String>,
    pub user_email: Option<String>,
    /// The message of the HEAD commit (to amend it).
    pub head_message: Option<String>,
    /// The message prepared by a merge, cherry-pick or revert in progress.
    pub merge_message: Option<String>,
    /// Ignored files and folders (folders end with `/`), relative to the root.
    pub ignored: Vec<String>,
}

impl Snapshot {
    pub fn branch_label(&self) -> String {
        match (&self.info.head_branch, self.info.head_oid) {
            (Some(branch), _) if !self.info.detached => branch.clone(),
            (_, Some(oid)) => format!("HEAD ({})", short(oid)),
            _ => "HEAD".to_string(),
        }
    }

    /// Ahead / behind of the current branch against its upstream, when it has one.
    pub fn tracking(&self) -> Option<(usize, usize)> {
        crate::git::remote::branch_tracking(&self.info)
    }

    pub fn has_identity(&self) -> bool {
        self.info.has_identity
    }

    pub fn absolute(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// The path of a file of the repository relative to its root, with `/`.
    pub fn relative(&self, path: &Path) -> Option<String> {
        relative_to(&self.root, path)
    }
}

pub fn relative_to(root: &Path, path: &Path) -> Option<String> {
    let text = match path.strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => {
            // Windows: the same folder written with another case or other separators.
            let (r, p) = (root.to_string_lossy().replace('\\', "/").to_lowercase(), path.to_string_lossy().replace('\\', "/"));
            if !p.to_lowercase().starts_with(&format!("{r}/")) {
                return None;
            }
            p[r.len() + 1..].to_string()
        }
    };
    (!text.is_empty()).then_some(text)
}

pub fn short(oid: Oid) -> String {
    oid.to_string()[..7].to_string()
}

/// Reads everything the UI shows of the repository at `root`.
pub fn load(root: &Path) -> Result<Snapshot> {
    let mut repo = open(root)?;
    let info = crate::git::repo::load_info(&mut repo)?;
    let status = crate::git::status::load_status(&repo)?;
    let config = repo.config().ok();
    let get = |key: &str| config.as_ref().and_then(|c| c.get_string(key).ok()).filter(|v| !v.trim().is_empty());
    let head_message = info.head_oid.and_then(|oid| crate::git::ops::commit_message(&repo, oid).ok());
    let merge_message = if info.state == crate::git::RepoOpState::Clean { None } else { crate::git::ops::read_merge_msg(&repo).filter(|m| !m.is_empty()) };
    Ok(Snapshot { root: root.to_path_buf(), user_name: get("user.name"), user_email: get("user.email"), ignored: ignored(&repo), info, status, head_message, merge_message })
}

/// Ignored files and folders (not descending into ignored folders), at most a few thousand.
fn ignored(repo: &Repository) -> Vec<String> {
    let mut options = git2::StatusOptions::new();
    options.include_ignored(true).include_untracked(true).recurse_ignored_dirs(false).recurse_untracked_dirs(false).exclude_submodules(true);
    let Ok(statuses) = repo.statuses(Some(&mut options)) else { return Vec::new() };
    statuses.iter().filter(|e| e.status().contains(git2::Status::IGNORED)).filter_map(|e| e.path().ok().map(str::to_string)).take(5000).collect()
}

/// A number that changes when a branch, tag, stash or HEAD moves: the graph is reloaded then.
pub fn refs_signature(info: &RepoInfo) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    info.head_oid.hash(&mut h);
    info.head_branch.hash(&mut h);
    for b in info.local.iter().chain(info.remote_branches.iter()) {
        b.full_name.hash(&mut h);
        b.oid.hash(&mut h);
    }
    for t in &info.tags {
        t.name.hash(&mut h);
        t.target.hash(&mut h);
    }
    for s in &info.stashes {
        s.oid.hash(&mut h);
    }
    h.finish().max(1)
}

/// The commit graph of every branch, tag and stash (newest first), at most `max` commits.
pub fn load_graph(root: &Path, info: &RepoInfo, max: usize) -> Result<Graph> {
    let repo = open(root)?;
    let options = crate::git::graph::GraphOptions { max_commits: max, ..Default::default() };
    crate::git::graph::load_graph(&repo, info, &options)
}

/// Local changes that a checkout could lose or carry over (untracked files aside).
pub fn is_dirty(status: &WorkStatus) -> bool {
    !status.staged.is_empty() || !status.conflicted.is_empty() || status.unstaged.iter().any(|f| f.kind != ChangeKind::Untracked)
}

// ------------------------------------------------------------------ diffs

/// Syntax colours of one line: byte ranges in the line and their token.
pub type Spans = Vec<(Range<usize>, Token)>;

/// A file's diff, with the syntax colours of the lines of both sides.
#[derive(Clone, Debug, Default)]
pub struct DiffData {
    pub file: FileDiff,
    /// Colours of the old side's lines, by 0-based line number (empty when not coloured).
    pub old_spans: Vec<Spans>,
    pub new_spans: Vec<Spans>,
}

impl DiffData {
    /// Colours of a line by its 1-based number on one side.
    pub fn spans(&self, new_side: bool, line: Option<u32>) -> &[(Range<usize>, Token)] {
        let lines = if new_side { &self.new_spans } else { &self.old_spans };
        line.and_then(|n| lines.get((n as usize).wrapping_sub(1))).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// The diff of one file between the two sides of `source`, coloured in the file's language.
pub fn load_diff(root: &Path, source: &DiffSource, path: &str, old_path: Option<&str>, context: u32) -> Result<DiffData> {
    let repo = open(root)?;
    let file = crate::git::diff::file_diff(&repo, source, path, old_path, context)?;
    let mut data = DiffData { file, ..Default::default() };
    if data.file.binary || data.file.too_large || data.file.hunks.is_empty() {
        return Ok(data);
    }
    let language = Language::from_path(Path::new(path));
    if language == Language::Plain {
        return Ok(data);
    }
    let old_name = old_path.unwrap_or(path);
    let (old, new) = sides(&repo, source, old_name, path);
    data.old_spans = old.map(|t| line_spans(language, &t)).unwrap_or_default();
    data.new_spans = new.map(|t| line_spans(language, &t)).unwrap_or_default();
    Ok(data)
}

/// The full text of a file on both sides of a diff (None where it does not exist or is binary).
fn sides(repo: &Repository, source: &DiffSource, old_path: &str, path: &str) -> (Option<String>, Option<String>) {
    let tree_text = |tree: Option<git2::Tree>, p: &str| -> Option<String> {
        let entry = tree?.get_path(Path::new(p)).ok()?;
        blob_text(repo, entry.id())
    };
    let commit_tree = |oid: Oid| repo.find_commit(oid).ok().and_then(|c| c.tree().ok());
    let head_tree = || repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let index_text = |p: &str| -> Option<String> {
        let index = repo.index().ok()?;
        let entry = index.get_path(Path::new(p), 0)?;
        blob_text(repo, entry.id)
    };
    let workdir_text = |p: &str| -> Option<String> {
        let bytes = std::fs::read(repo.workdir()?.join(p)).ok()?;
        text_of(&bytes)
    };
    match source {
        DiffSource::Unstaged => (index_text(old_path), workdir_text(path)),
        DiffSource::Staged => (tree_text(head_tree(), old_path), index_text(path)),
        DiffSource::Commit(oid) => {
            let parent = repo.find_commit(*oid).ok().and_then(|c| c.parent(0).ok()).and_then(|p| p.tree().ok());
            (tree_text(parent, old_path), tree_text(commit_tree(*oid), path))
        }
        DiffSource::Range(a, b) => (tree_text(commit_tree(*a), old_path), tree_text(commit_tree(*b), path)),
    }
}

fn blob_text(repo: &Repository, oid: Oid) -> Option<String> {
    let blob = repo.find_blob(oid).ok()?;
    if blob.is_binary() {
        return None;
    }
    text_of(blob.content())
}

fn text_of(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 2 * 1024 * 1024 || bytes.iter().take(8000).any(|b| *b == 0) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// Syntax colours of every line of a text: spans relative to the start of each line.
pub fn line_spans(language: Language, text: &str) -> Vec<Spans> {
    let Some(mut syntax) = Syntax::new(language) else { return Vec::new() };
    let rope = ropey::Rope::from_str(text);
    syntax.reparse(&rope);
    let spans = syntax.highlights(&rope, 0..text.len());
    let mut out: Vec<Spans> = Vec::new();
    let mut start = 0usize;
    let mut next = 0usize;
    for line in text.split('\n') {
        let end = start + line.len();
        let mut row = Spans::new();
        // Spans are sorted: skip those that ended before this line, keep the ones crossing it.
        while next < spans.len() && spans[next].0.end <= start {
            next += 1;
        }
        let mut i = next;
        while i < spans.len() && spans[i].0.start < end {
            let (range, token) = &spans[i];
            let (s, e) = (range.start.max(start) - start, range.end.min(end) - start);
            if s < e {
                row.push((s..e, *token));
            }
            i += 1;
        }
        out.push(row);
        start = end + 1;
    }
    out
}

// ------------------------------------------------------------------ editor gutter

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineChangeKind {
    Added,
    Modified,
    /// Lines removed before `line` (a mark between two lines).
    Deleted,
}

/// A block of lines of the editor that differs from HEAD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineChange {
    pub kind: LineChangeKind,
    /// First 0-based line in the editor, and how many (0 for a deletion).
    pub line: usize,
    pub count: usize,
    /// The lines of HEAD this block replaces.
    pub old_lines: Vec<String>,
}

/// The text of a file in HEAD (None when it is not committed, or not text).
pub fn head_text(root: &Path, relative: &str) -> Option<String> {
    let repo = open(root).ok()?;
    let tree = repo.head().ok()?.peel_to_tree().ok()?;
    let entry = tree.get_path(Path::new(relative)).ok()?;
    blob_text(&repo, entry.id())
}

/// The blocks of `current` that differ from `base`, line by line (line endings ignored).
pub fn line_changes(base: &str, current: &str) -> Vec<LineChange> {
    use similar::{DiffOp, TextDiff};
    let base = base.replace("\r\n", "\n");
    let current = current.replace("\r\n", "\n");
    let diff = TextDiff::configure().algorithm(similar::Algorithm::Myers).timeout(std::time::Duration::from_millis(300)).diff_lines(&base, &current);
    let old: Vec<&str> = base.split_inclusive('\n').collect();
    let old_lines = |start: usize, len: usize| old.iter().skip(start).take(len).map(|l| l.trim_end_matches('\n').to_string()).collect::<Vec<_>>();
    let mut out = Vec::new();
    for op in diff.ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete { old_index, old_len, new_index } => out.push(LineChange { kind: LineChangeKind::Deleted, line: new_index, count: 0, old_lines: old_lines(old_index, old_len) }),
            DiffOp::Insert { new_index, new_len, .. } => out.push(LineChange { kind: LineChangeKind::Added, line: new_index, count: new_len, old_lines: Vec::new() }),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => out.push(LineChange { kind: LineChangeKind::Modified, line: new_index, count: new_len, old_lines: old_lines(old_index, old_len) }),
        }
    }
    out
}

// ------------------------------------------------------------------ identity

/// Writes `user.name` and `user.email` in the repository's configuration, or in the user's
/// global one (`~/.gitconfig`) when `global`.
pub fn set_identity(root: Option<&Path>, name: &str, email: &str, global: bool) -> Result<()> {
    let mut config = if global {
        let path = git2::Config::find_global().unwrap_or_else(|_| crate::git::remote::home_dir().join(".gitconfig"));
        if !path.exists() {
            std::fs::write(&path, "")?;
        }
        git2::Config::open(&path)?
    } else {
        let root = root.ok_or_else(|| anyhow!("No repository"))?;
        open(root)?.config()?.open_level(git2::ConfigLevel::Local)?
    };
    config.set_str("user.name", name.trim())?;
    config.set_str("user.email", email.trim())?;
    Ok(())
}

// ------------------------------------------------------------------ operations

/// What an operation run off the UI thread reports.
#[derive(Debug, Default)]
pub struct Done {
    pub message: Option<String>,
    /// The operation stopped on conflicts (merge, rebase, cherry-pick, stash apply).
    pub conflicts: bool,
    /// A push was rejected: offer to force it (remote, local branch, remote branch).
    pub offer_force: Option<(String, String, String)>,
}

impl Done {
    pub fn msg(text: impl Into<String>) -> Self {
        Done { message: Some(text.into()), ..Default::default() }
    }
    pub fn silent() -> Self {
        Done::default()
    }
}

/// A message for the outcome of a merge, rebase, pull, cherry-pick or revert.
pub fn outcome(result: MergeOutcome, what: &str) -> Done {
    match result {
        MergeOutcome::UpToDate => Done::msg(format!("{what}: already up to date")),
        MergeOutcome::FastForward => Done::msg(format!("{what}: fast-forwarded")),
        MergeOutcome::Merged(_) => Done::msg(format!("{what}: done")),
        MergeOutcome::Conflicts => Done { message: Some(format!("{what}: conflicts — resolve them, then continue")), conflicts: true, ..Default::default() },
    }
}

/// Network settings for operations the user started: the engine's authentication chain (SSH
/// agent, keys of ~/.ssh, credential helpers, then a prompt answered by the UI).
pub fn net_config(credentials: &[crate::git::remote::HostCredential], interactive: bool) -> NetConfig {
    NetConfig { use_agent: true, interactive, credentials: credentials.to_vec(), ..Default::default() }
}

/// Where the current branch is pushed: (remote, local branch, remote branch, set upstream).
pub fn push_plan(info: &RepoInfo) -> Result<(String, String, String, bool)> {
    let head = info.head_branch_info().ok_or_else(|| anyhow!("No branch is checked out (detached HEAD): create a branch to push."))?;
    if let Some(upstream) = &head.upstream {
        if let Some((remote, branch)) = upstream.split_once('/') {
            if info.remotes.iter().any(|r| r.name == remote) {
                return Ok((remote.to_string(), head.name.clone(), branch.to_string(), false));
            }
        }
    }
    let remote = info.remotes.iter().find(|r| r.name == "origin").or(info.remotes.first()).ok_or_else(|| anyhow!("This repository has no remote to push to (git remote add origin <url>)."))?;
    Ok((remote.name.clone(), head.name.clone(), head.name.clone(), true))
}

/// Whether a push error means the remote has commits the local branch does not.
pub fn is_rejected(error: &str) -> bool {
    let e = error.to_lowercase();
    e.contains("rejected") || e.contains("non-fast-forward") || e.contains("fetch first") || e.contains("non-fastforwardable") || e.contains("not present locally")
}

/// Pushes a branch, setting its upstream on the first push; a rejection is reported as an
/// offer to force the push instead of an error.
pub fn push(repo: &Repository, cfg: &NetConfig, remote: &str, local: &str, remote_branch: &str, set_upstream: bool, progress: &(dyn Fn(String) + Sync)) -> Result<Done> {
    match crate::git::remote::push(repo, cfg, remote, local, remote_branch, false, set_upstream, progress) {
        Ok(()) => Ok(Done::msg(format!("Pushed {local} to {remote}/{remote_branch}"))),
        Err(e) if is_rejected(&e.to_string()) => Ok(Done { offer_force: Some((remote.to_string(), local.to_string(), remote_branch.to_string())), ..Default::default() }),
        Err(e) => Err(e),
    }
}

/// Force push that only overwrites what was already known: the remote branch is fetched first
/// and the push is cancelled when it moved since the last fetch (someone else pushed).
pub fn push_force_with_lease(repo: &Repository, cfg: &NetConfig, remote: &str, local: &str, remote_branch: &str, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    let tracking = format!("refs/remotes/{remote}/{remote_branch}");
    let expected = repo.refname_to_id(&tracking).ok();
    crate::git::remote::fetch_remote(repo, remote, cfg, false, progress)?;
    let current = repo.refname_to_id(&tracking).ok();
    if current.is_some() && expected != current {
        bail!("{remote}/{remote_branch} received new commits since your last fetch: the force push was cancelled so that they are not lost. Look at them (pull or merge) first.");
    }
    crate::git::remote::push(repo, cfg, remote, local, remote_branch, true, false, progress)
}

/// Checks out a local branch; with `stash`, local changes are stashed first and re-applied on
/// the branch (they stay in the stash if they conflict there).
pub fn checkout(repo: &mut Repository, branch: &str, stash: bool) -> Result<Done> {
    if !stash {
        crate::git::ops::checkout_branch(repo, branch, false)?;
        return Ok(Done::msg(format!("Checked out {branch}")));
    }
    let message = format!("NextIDE: changes before checkout of {branch}");
    crate::git::ops::stash_save(repo, &message, true, false, &[], None)?;
    if let Err(e) = crate::git::ops::checkout_branch(repo, branch, false) {
        // Put the changes back where they were.
        let _ = crate::git::ops::stash_apply(repo, 0, true);
        return Err(e);
    }
    match stash_pop(repo, 0) {
        Ok(false) => Ok(Done::msg(format!("Checked out {branch} with your changes"))),
        Ok(true) => Ok(Done { message: Some(format!("Checked out {branch}: some of your changes conflict with it (resolve them; a copy stays in the stash \"{message}\")")), conflicts: true, ..Default::default() }),
        Err(e) => Ok(Done::msg(format!("Checked out {branch}; your changes could not be applied and stay in the stash \"{message}\" ({e})"))),
    }
}

/// Applies a stash and drops it, unless applying it left conflicts (it is kept then, so that
/// nothing is lost). Returns whether there are conflicts.
pub fn stash_pop(repo: &mut Repository, index: usize) -> Result<bool> {
    crate::git::ops::stash_apply(repo, index, false)?;
    let conflicts = repo.index()?.has_conflicts();
    if !conflicts {
        crate::git::ops::stash_drop(repo, index)?;
    }
    Ok(conflicts)
}

/// Discards local changes of files: staged ones are unstaged first, so the file comes back to
/// its HEAD content (an added file is deleted, like an untracked one).
pub fn discard(repo: &Repository, files: &[FileChange], staged: bool) -> Result<()> {
    if staged {
        let paths: Vec<String> = files.iter().flat_map(|f| std::iter::once(f.path.clone()).chain(f.old_path.clone())).collect();
        crate::git::status::unstage_paths(repo, &paths)?;
        let status = crate::git::status::load_status(repo)?;
        let unstaged: Vec<FileChange> = status.unstaged.into_iter().filter(|u| paths.contains(&u.path)).collect();
        return crate::git::status::discard_paths(repo, &unstaged);
    }
    crate::git::status::discard_paths(repo, files)
}

/// Discards every local change, untracked files included.
pub fn discard_all(repo: &Repository) -> Result<()> {
    crate::git::status::unstage_all(repo)?;
    let status = crate::git::status::load_status(repo)?;
    crate::git::status::discard_paths(repo, &status.unstaged)
}

/// Continues the operation in progress: the next commits of a rebase, or the commit that
/// concludes a merge, cherry-pick or revert (with `message`, or the prepared one).
pub fn continue_operation(repo: &Repository, message: &str) -> Result<Done> {
    if repo.index()?.has_conflicts() {
        bail!("Some files still have conflicts: resolve them (or mark them resolved) first.");
    }
    use git2::RepositoryState::{Rebase, RebaseInteractive, RebaseMerge};
    if matches!(repo.state(), Rebase | RebaseInteractive | RebaseMerge) {
        return Ok(outcome(crate::git::ops::rebase_continue(repo, None)?, "Rebase"));
    }
    let message = if message.trim().is_empty() { crate::git::ops::read_merge_msg(repo).unwrap_or_else(|| "Merge".to_string()) } else { message.to_string() };
    let oid = crate::git::ops::commit(repo, &message, false, None, None)?;
    Ok(Done::msg(format!("Committed {}", short(oid))))
}

// ------------------------------------------------------------------ explorer colours

/// How a file of the explorer stands in Git (folders take the state of what they contain).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileState {
    Ignored,
    Untracked,
    Modified,
    Added,
    Conflicted,
}

/// The state of every changed or ignored file, by absolute path, and of the folders above
/// changed files.
pub fn file_states(snap: &Snapshot) -> std::collections::HashMap<PathBuf, FileState> {
    let mut out = std::collections::HashMap::new();
    let mut mark = |path: &str, state: FileState, folders: bool| {
        let full = snap.root.join(path.trim_end_matches('/'));
        let slot = out.entry(full.clone()).or_insert(state);
        *slot = (*slot).max(state);
        if folders {
            let mut dir = full.parent();
            while let Some(d) = dir.filter(|d| d.starts_with(&snap.root) && *d != snap.root.as_path()) {
                let folder_state = if state == FileState::Untracked { FileState::Untracked } else { FileState::Modified };
                let slot = out.entry(d.to_path_buf()).or_insert(folder_state);
                *slot = (*slot).max(folder_state);
                dir = d.parent();
            }
        }
    };
    for f in &snap.status.conflicted {
        mark(&f.path, FileState::Conflicted, true);
    }
    for f in snap.status.staged.iter().chain(&snap.status.unstaged) {
        let state = match f.kind {
            ChangeKind::Untracked => FileState::Untracked,
            ChangeKind::Added | ChangeKind::Copied => FileState::Added,
            ChangeKind::Deleted => continue,
            _ => FileState::Modified,
        };
        mark(&f.path, state, true);
    }
    for path in &snap.ignored {
        mark(path, FileState::Ignored, false);
    }
    out
}

/// A Git error in plain words (the original text stays in the Git log).
pub fn friendly_error(error: &str) -> String {
    let e = error.to_lowercase();
    let plain = if e.contains("cancelled") || e.contains("canceled") {
        "Cancelled."
    } else if e.contains("conflict prevents checkout") || e.contains("conflicts prevent checkout") || e.contains("would be overwritten") {
        "Your local changes to some files would be overwritten. Commit or stash them first."
    } else if e.contains("authentication") || e.contains("401") || e.contains("403") || e.contains("credentials") {
        "The remote refused the credentials. Check your user name and password (or token), or your SSH key."
    } else if e.contains("failed to resolve address") || e.contains("could not resolve") || e.contains("failed to connect") || e.contains("timed out") {
        "The remote server cannot be reached: check the network connection and the remote's address."
    } else if e.contains("index.lock") {
        "Another Git program is using this repository (index.lock exists). Wait for it to finish, or delete .git/index.lock if none is running."
    } else if e.contains("unknown remote ssh hostkey") || e.contains("host key") {
        "The SSH host key of the remote is not trusted."
    } else if e.contains("unborn") || e.contains("reference 'refs/heads/") && e.contains("not found") {
        "The branch has no commit yet."
    } else {
        return error.lines().next().unwrap_or(error).to_string();
    };
    plain.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::PatchMode;

    struct TempRepo {
        dir: PathBuf,
        repo: Repository,
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl TempRepo {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nextide-gitbridge-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut options = git2::RepositoryInitOptions::new();
            options.initial_head("main");
            let repo = Repository::init_opts(&dir, &options).unwrap();
            // Whatever Git's settings on this machine (Windows often turns \n into \r\n).
            repo.config().unwrap().set_str("core.autocrlf", "false").unwrap();
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "test@example.com").unwrap();
            TempRepo { dir, repo }
        }

        fn write(&self, path: &str, text: &str) {
            let full = self.dir.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }

        fn commit_all(&self, message: &str) -> Oid {
            crate::git::status::stage_all(&self.repo).unwrap();
            crate::git::ops::commit(&self.repo, message, false, None, None).unwrap()
        }
    }

    #[test]
    fn discovers_the_repository_of_a_sub_folder() {
        let t = TempRepo::new("discover");
        t.write("src/app/Program.cs", "class P {}\n");
        let found = discover(&t.dir.join("src/app")).unwrap();
        assert_eq!(std::fs::canonicalize(found).unwrap(), std::fs::canonicalize(&t.dir).unwrap());
        let outside = std::env::temp_dir().join(format!("nextide-gitbridge-none-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        // The temporary folder itself is not in a repository on a test machine.
        if Repository::discover(&outside).is_err() {
            assert!(discover(&outside).is_none());
        }
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn snapshot_has_branch_status_and_identity() {
        let t = TempRepo::new("snapshot");
        t.write("a.txt", "one\n");
        t.commit_all("first");
        t.write("a.txt", "one\ntwo\n");
        t.write("new.txt", "new\n");
        t.write("bin/out.dll", "x");
        t.write(".gitignore", "bin/\n");
        let snap = load(&t.dir).unwrap();
        assert_eq!(snap.branch_label(), "main");
        assert_eq!(snap.user_name.as_deref(), Some("Test"));
        assert_eq!(snap.head_message.as_deref(), Some("first\n"));
        let unstaged: Vec<&str> = snap.status.unstaged.iter().map(|f| f.path.as_str()).collect();
        assert!(unstaged.contains(&"a.txt") && unstaged.contains(&"new.txt"), "{unstaged:?}");
        assert!(snap.ignored.iter().any(|p| p == "bin/"), "{:?}", snap.ignored);
        assert!(is_dirty(&snap.status));
    }

    #[test]
    fn stage_a_hunk_then_commit_and_branch() {
        let t = TempRepo::new("hunk");
        t.write("f.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n");
        t.commit_all("init");
        t.write("f.txt", "1\nX\n3\n4\n5\n6\n7\n8\nY\n10\n");
        let root = t.dir.clone();
        let diff = load_diff(&root, &DiffSource::Unstaged, "f.txt", None, 1).unwrap();
        assert_eq!(diff.file.hunks.len(), 2);
        crate::git::diff::apply_partial(&t.repo, "f.txt", &diff.file.hunks[0], None, PatchMode::Stage).unwrap();
        let snap = load(&root).unwrap();
        assert_eq!(snap.status.staged.len(), 1);
        assert_eq!(snap.status.unstaged.len(), 1);
        let oid = crate::git::ops::commit(&t.repo, "only X", false, None, None).unwrap();
        assert_eq!(head_text(&root, "f.txt").unwrap(), "1\nX\n3\n4\n5\n6\n7\n8\n9\n10\n");
        crate::git::ops::create_branch(&t.repo, "feature/x", oid, false).unwrap();
        let snap = load(&root).unwrap();
        assert!(snap.info.local.iter().any(|b| b.name == "feature/x"));
        // The remaining change is still there, and the graph has both commits.
        let graph = load_graph(&root, &snap.info, 100).unwrap();
        assert_eq!(graph.commits.len(), 2);
    }

    #[test]
    fn stash_and_checkout_carry_changes() {
        let mut t = TempRepo::new("stash");
        t.write("a.txt", "a\n");
        let first = t.commit_all("first");
        crate::git::ops::create_branch(&t.repo, "other", first, false).unwrap();
        t.write("a.txt", "a\nchanged\n");
        let done = checkout(&mut t.repo, "other", true).unwrap();
        assert!(!done.conflicts);
        assert_eq!(std::fs::read_to_string(t.dir.join("a.txt")).unwrap(), "a\nchanged\n");
        assert_eq!(load(&t.dir).unwrap().info.head_branch.as_deref(), Some("other"));
        // Stash save / pop through the engine.
        crate::git::ops::stash_save(&mut t.repo, "wip", true, false, &[], None).unwrap();
        assert_eq!(std::fs::read_to_string(t.dir.join("a.txt")).unwrap(), "a\n");
        assert_eq!(load(&t.dir).unwrap().info.stashes.len(), 1);
        crate::git::ops::stash_apply(&mut t.repo, 0, true).unwrap();
        assert_eq!(std::fs::read_to_string(t.dir.join("a.txt")).unwrap(), "a\nchanged\n");
        assert!(load(&t.dir).unwrap().info.stashes.is_empty());
    }

    #[test]
    fn a_conflicting_stash_is_kept() {
        let mut t = TempRepo::new("stashkeep");
        t.write("a.txt", "a\n");
        let first = t.commit_all("first");
        crate::git::ops::create_branch(&t.repo, "other", first, false).unwrap();
        t.write("b.txt", "b\n");
        t.commit_all("b on main");
        t.write("b.txt", "b changed\n");
        // b.txt does not exist on "other": the changes conflict there and stay in the stash.
        let done = checkout(&mut t.repo, "other", true).unwrap();
        assert!(done.conflicts, "{done:?}");
        assert_eq!(load(&t.dir).unwrap().info.stashes.len(), 1);
    }

    #[test]
    fn discard_staged_and_untracked() {
        let t = TempRepo::new("discard");
        t.write("a.txt", "a\n");
        t.commit_all("first");
        t.write("a.txt", "b\n");
        t.write("u.txt", "u\n");
        crate::git::status::stage_paths(&t.repo, &["a.txt".to_string()]).unwrap();
        let snap = load(&t.dir).unwrap();
        discard(&t.repo, &snap.status.staged, true).unwrap();
        assert_eq!(std::fs::read_to_string(t.dir.join("a.txt")).unwrap(), "a\n");
        let snap = load(&t.dir).unwrap();
        discard(&t.repo, &snap.status.unstaged, false).unwrap();
        assert!(!t.dir.join("u.txt").exists());
        assert!(load(&t.dir).unwrap().status.is_clean());
    }

    #[test]
    fn push_to_a_bare_remote_and_force_with_lease() {
        let t = TempRepo::new("push");
        let bare = t.dir.with_extension("remote.git");
        let _ = std::fs::remove_dir_all(&bare);
        Repository::init_bare(&bare).unwrap();
        t.repo.remote("origin", &bare.to_string_lossy()).unwrap();
        t.write("a.txt", "a\n");
        t.commit_all("first");
        let snap = load(&t.dir).unwrap();
        let (remote, local, branch, upstream) = push_plan(&snap.info).unwrap();
        assert_eq!((remote.as_str(), local.as_str(), branch.as_str(), upstream), ("origin", "main", "main", true));
        let cfg = net_config(&[], false);
        let quiet = |_: String| {};
        let done = push(&t.repo, &cfg, &remote, &local, &branch, true, &quiet).unwrap();
        assert!(done.offer_force.is_none(), "{done:?}");
        let snap = load(&t.dir).unwrap();
        assert_eq!(snap.info.head_branch_info().unwrap().upstream.as_deref(), Some("origin/main"));
        assert_eq!(snap.tracking(), Some((0, 0)));
        // Rewrite the pushed commit: a plain push is rejected, force-with-lease goes through.
        t.write("a.txt", "a2\n");
        crate::git::status::stage_all(&t.repo).unwrap();
        crate::git::ops::commit(&t.repo, "first, amended", true, None, None).unwrap();
        let done = push(&t.repo, &cfg, "origin", "main", "main", false, &quiet).unwrap();
        assert!(done.offer_force.is_some(), "{done:?}");
        push_force_with_lease(&t.repo, &cfg, "origin", "main", "main", &quiet).unwrap();
        let remote_head = Repository::open_bare(&bare).unwrap().refname_to_id("refs/heads/main").unwrap();
        assert_eq!(Some(remote_head), t.repo.head().unwrap().target());
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn explorer_states_and_plain_errors() {
        let t = TempRepo::new("states");
        t.write("src/a.txt", "a\n");
        t.commit_all("first");
        t.write("src/a.txt", "b\n");
        t.write("docs/new.md", "n\n");
        t.write(".gitignore", "obj/\n");
        t.write("obj/x.o", "o");
        let states = file_states(&load(&t.dir).unwrap());
        assert_eq!(states.get(&t.dir.join("src/a.txt")), Some(&FileState::Modified));
        assert_eq!(states.get(&t.dir.join("src")), Some(&FileState::Modified));
        assert_eq!(states.get(&t.dir.join("docs/new.md")), Some(&FileState::Untracked));
        assert_eq!(states.get(&t.dir.join("obj")), Some(&FileState::Ignored));
        assert!(friendly_error("1 conflict prevents checkout").contains("Commit or stash"));
        assert_eq!(friendly_error("something else\ndetails"), "something else");
    }

    #[test]
    fn init_ignores_build_output() {
        let dir = std::env::temp_dir().join(format!("nextide-gitbridge-init-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("App/bin")).unwrap();
        std::fs::write(dir.join("App/bin/App.dll"), "x").unwrap();
        std::fs::write(dir.join("App/Program.cs"), "class P {}").unwrap();
        init(&dir).unwrap();
        let snap = load(&dir).unwrap();
        let paths: Vec<&str> = snap.status.unstaged.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec![".gitignore", "App/Program.cs"]);
        assert_eq!(snap.info.head_branch.as_deref(), Some("main"));
        assert!(snap.info.unborn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_in_the_repository_config() {
        let t = TempRepo::new("identity");
        set_identity(Some(&t.dir), "Ada", "ada@example.com", false).unwrap();
        let snap = load(&t.dir).unwrap();
        assert_eq!(snap.user_name.as_deref(), Some("Ada"));
        assert_eq!(snap.user_email.as_deref(), Some("ada@example.com"));
    }

    #[test]
    fn changed_lines_against_head() {
        let base = "a\nb\nc\nd\n";
        let changes = line_changes(base, "a\nB\nc\nd\ne\n");
        assert_eq!(changes.len(), 2);
        assert_eq!((changes[0].kind, changes[0].line, changes[0].count), (LineChangeKind::Modified, 1, 1));
        assert_eq!(changes[0].old_lines, vec!["b".to_string()]);
        assert_eq!((changes[1].kind, changes[1].line, changes[1].count), (LineChangeKind::Added, 4, 1));
        let deleted = line_changes(base, "a\nd\n");
        assert_eq!(deleted.len(), 1);
        assert_eq!((deleted[0].kind, deleted[0].line), (LineChangeKind::Deleted, 1));
        assert_eq!(deleted[0].old_lines, vec!["b".to_string(), "c".to_string()]);
        // CRLF on one side only is no change.
        assert!(line_changes("a\r\nb\r\n", "a\nb\n").is_empty());
    }

    #[test]
    fn diff_lines_are_coloured() {
        let t = TempRepo::new("colours");
        t.write("Program.cs", "class A\n{\n    // old\n}\n");
        t.commit_all("first");
        t.write("Program.cs", "class A\n{\n    /* new\n       comment */\n}\n");
        let diff = load_diff(&t.dir, &DiffSource::Unstaged, "Program.cs", None, 3).unwrap();
        // The second line of the block comment is coloured as a comment although it is alone.
        let spans = diff.spans(true, Some(4));
        assert!(spans.iter().any(|(_, token)| *token == Token::Comment), "{spans:?}");
        assert!(diff.spans(false, Some(1)).iter().any(|(_, token)| *token == Token::Keyword));
    }

    #[test]
    fn conflicts_then_take_a_side_and_continue() {
        let t = TempRepo::new("conflict");
        t.write("a.txt", "base\n");
        let first = t.commit_all("first");
        crate::git::ops::create_branch(&t.repo, "other", first, false).unwrap();
        t.write("a.txt", "main side\n");
        t.commit_all("main change");
        crate::git::ops::checkout_branch(&t.repo, "other", false).unwrap();
        t.write("a.txt", "other side\n");
        t.commit_all("other change");
        crate::git::ops::checkout_branch(&t.repo, "main", false).unwrap();
        let result = crate::git::ops::merge(&t.repo, "other", false, false, None).unwrap();
        assert_eq!(result, MergeOutcome::Conflicts);
        let snap = load(&t.dir).unwrap();
        assert_eq!(snap.info.state, crate::git::RepoOpState::Merge);
        assert_eq!(snap.status.conflicted.len(), 1);
        assert!(snap.merge_message.is_some());
        crate::git::ops::resolve_take_side(&t.repo, "a.txt", false).unwrap();
        assert_eq!(std::fs::read_to_string(t.dir.join("a.txt")).unwrap(), "other side\n");
        continue_operation(&t.repo, "").unwrap();
        let snap = load(&t.dir).unwrap();
        assert_eq!(snap.info.state, crate::git::RepoOpState::Clean);
        assert!(snap.status.is_clean());
    }
}
