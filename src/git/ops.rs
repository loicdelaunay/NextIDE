//! Local repository operations: commits, branches, merges, rebases, tags, stashes...

use super::model::*;
use super::util::StrExt;
use anyhow::{anyhow, bail, Context as _, Result};
use git2::{build::CheckoutBuilder, BranchType, Oid, Repository, ResetType};

#[derive(Clone, Debug, Default)]
pub struct SignConfig {
    /// "openpgp" or "ssh"
    pub format: String,
    pub program: String,
    pub key: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    UpToDate,
    FastForward,
    Merged(Oid),
    Conflicts,
}

pub fn update_head_to(repo: &Repository, oid: Oid, reflog: &str) -> Result<()> {
    match repo.head() {
        Ok(h) if h.is_branch() => {
            let name = h.name().map_err(|_| anyhow!("invalid HEAD"))?.to_string();
            repo.reference(&name, oid, true, reflog)?;
        }
        Ok(_) => repo.set_head_detached(oid)?,
        Err(_) => {
            // unborn branch
            let head = repo.find_reference("HEAD")?;
            let target = head.symbolic_target().ok().flatten().unwrap_or("refs/heads/main").to_string();
            repo.reference(&target, oid, true, reflog)?;
        }
    }
    Ok(())
}

fn sign_buffer(buf: &str, sign: &SignConfig) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut cmd = if sign.format == "ssh" {
        let prog = if sign.program.is_empty() { "ssh-keygen" } else { &sign.program };
        let keyfile = std::env::temp_dir().join(format!("falcongit-sign-{}.pub", std::process::id()));
        let key = if std::path::Path::new(&sign.key).exists() {
            sign.key.clone()
        } else {
            std::fs::write(&keyfile, &sign.key)?;
            keyfile.to_string_lossy().to_string()
        };
        let mut c = super::cli::command(prog);
        c.args(["-Y", "sign", "-n", "git", "-f", &key]);
        c
    } else {
        let prog = if sign.program.is_empty() { "gpg" } else { &sign.program };
        let mut c = super::cli::command(prog);
        c.args(["--status-fd=2", "-bsa"]);
        if !sign.key.is_empty() {
            c.args(["-u", &sign.key]);
        }
        c
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to start signing program")?;
    child.stdin.take().unwrap().write_all(buf.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("Signing failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Creates a commit from the current index (handles amend and merge states).
pub fn commit(
    repo: &Repository,
    message: &str,
    amend: bool,
    identity: Option<(&str, &str)>,
    sign: Option<&SignConfig>,
) -> Result<Oid> {
    let sig = super::repo::signature(repo, identity)?;
    let mut index = repo.index()?;
    if index.has_conflicts() {
        bail!("Resolve all conflicts before committing");
    }
    let tree_id = index.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    let head_commit = repo.head().ok().and_then(|h| h.peel_to_commit().ok());

    let (parents, author): (Vec<git2::Commit>, git2::Signature) = if amend {
        let hc = head_commit.as_ref().ok_or_else(|| anyhow!("Nothing to amend"))?;
        (hc.parents().collect(), hc.author().to_owned())
    } else {
        let mut ps = Vec::new();
        if let Some(h) = &head_commit {
            ps.push(h.clone());
        }
        for m in merge_heads(repo) {
            ps.push(repo.find_commit(m)?);
        }
        (ps, sig.clone())
    };
    let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
    let message = git2::message_prettify(message, None).unwrap_or_else(|_| message.to_string());
    if message.trim().is_empty() {
        bail!("Commit message is empty");
    }

    let oid = if let Some(sign) = sign {
        let buf = repo.commit_create_buffer(&author, &sig, &message, &tree, &parent_refs)?;
        let buf = buf.as_str().map_err(|_| anyhow!("invalid commit buffer"))?.to_string();
        let signature = sign_buffer(&buf, sign)?;
        repo.commit_signed(&buf, &signature, None)?
    } else {
        repo.commit(None, &author, &sig, &message, &tree, &parent_refs)?
    };
    let first_line = message.lines().next().unwrap_or_default();
    let reflog = if amend {
        format!("commit (amend): {first_line}")
    } else if parents.len() > 1 {
        format!("commit (merge): {first_line}")
    } else if parents.is_empty() {
        format!("commit (initial): {first_line}")
    } else {
        format!("commit: {first_line}")
    };
    update_head_to(repo, oid, &reflog)?;
    if !amend && repo.state() != git2::RepositoryState::Clean {
        repo.cleanup_state()?;
    }
    Ok(oid)
}

pub fn reword_head(repo: &Repository, message: &str) -> Result<Oid> {
    let head = repo.head()?.peel_to_commit()?;
    let oid = head.amend(None, None, None, None, Some(message), None)?;
    update_head_to(repo, oid, "commit (amend): reword")?;
    Ok(oid)
}

fn safe_checkout(force: bool) -> CheckoutBuilder<'static> {
    let mut cb = CheckoutBuilder::new();
    if force {
        cb.force();
    } else {
        cb.safe();
    }
    cb
}

pub fn checkout_branch(repo: &Repository, name: &str, force: bool) -> Result<()> {
    let refname = format!("refs/heads/{name}");
    let obj = repo.revparse_single(&refname)?;
    repo.checkout_tree(&obj, Some(&mut safe_checkout(force)))
        .map_err(|e| anyhow!("Checkout of '{name}' failed: {}", e.message()))?;
    repo.set_head(&refname)?;
    Ok(())
}

/// Checks out a remote-tracking branch, creating (or fast-forwarding) a local tracking branch.
pub fn checkout_remote_branch(repo: &Repository, remote_branch: &str, local_name: Option<&str>) -> Result<String> {
    let rb = repo.find_branch(remote_branch, BranchType::Remote)?;
    let target = rb.get().peel_to_commit()?;
    let short = local_name
        .map(|s| s.to_string())
        .unwrap_or_else(|| remote_branch.split_once('/').map(|x| x.1).unwrap_or(remote_branch).to_string());
    match repo.find_branch(&short, BranchType::Local) {
        Ok(_) => {
            checkout_branch(repo, &short, false)?;
        }
        Err(_) => {
            let mut b = repo.branch(&short, &target, false)?;
            b.set_upstream(Some(remote_branch))?;
            checkout_branch(repo, &short, false)?;
        }
    }
    Ok(short)
}

pub fn checkout_commit(repo: &Repository, oid: Oid, force: bool) -> Result<()> {
    let obj = repo.find_object(oid, None)?;
    repo.checkout_tree(&obj, Some(&mut safe_checkout(force)))?;
    repo.set_head_detached(oid)?;
    Ok(())
}

pub fn create_branch(repo: &Repository, name: &str, at: Oid, checkout: bool) -> Result<()> {
    let c = repo.find_commit(at)?;
    repo.branch(name, &c, false).with_context(|| format!("Cannot create branch '{name}'"))?;
    if checkout {
        checkout_branch(repo, name, false)?;
    }
    Ok(())
}

pub fn delete_branch(repo: &Repository, name: &str) -> Result<Oid> {
    let mut b = repo.find_branch(name, BranchType::Local)?;
    let oid = b.get().target().unwrap_or(Oid::ZERO_SHA1);
    if b.is_head() {
        bail!("Cannot delete the checked out branch");
    }
    b.delete()?;
    Ok(oid)
}

pub fn rename_branch(repo: &Repository, old: &str, new: &str) -> Result<()> {
    let mut b = repo.find_branch(old, BranchType::Local)?;
    b.rename(new, false)?;
    Ok(())
}

pub fn set_upstream(repo: &Repository, branch: &str, upstream: Option<&str>) -> Result<()> {
    let mut b = repo.find_branch(branch, BranchType::Local)?;
    b.set_upstream(upstream)?;
    Ok(())
}

/// Moves a local branch pointer (not checked out) to another commit, e.g. fast-forward.
pub fn move_branch(repo: &Repository, name: &str, to: Oid, msg: &str) -> Result<()> {
    let refname = format!("refs/heads/{name}");
    let is_head = repo.head().ok().and_then(|h| h.name().opt()) == Some(refname.clone());
    if is_head {
        let obj = repo.find_object(to, None)?;
        repo.checkout_tree(&obj, Some(&mut safe_checkout(false)))?;
    }
    repo.reference(&refname, to, true, msg)?;
    Ok(())
}

fn annotated_from<'r>(repo: &'r Repository, rev: &str) -> Result<git2::AnnotatedCommit<'r>> {
    if let Ok(r) = repo.resolve_reference_from_short_name(rev) {
        return Ok(repo.reference_to_annotated_commit(&r)?);
    }
    let obj = repo.revparse_single(rev)?;
    let c = obj.peel_to_commit()?;
    Ok(repo.find_annotated_commit(c.id())?)
}

pub fn merge(repo: &Repository, rev: &str, no_ff: bool, ff_only: bool, identity: Option<(&str, &str)>) -> Result<MergeOutcome> {
    let theirs = annotated_from(repo, rev)?;
    let (analysis, _pref) = repo.merge_analysis(&[&theirs])?;
    if analysis.is_up_to_date() {
        return Ok(MergeOutcome::UpToDate);
    }
    if analysis.is_unborn() || (analysis.is_fast_forward() && !no_ff) {
        let target = theirs.id();
        let obj = repo.find_object(target, None)?;
        repo.checkout_tree(&obj, Some(&mut safe_checkout(false)))?;
        update_head_to(repo, target, &format!("merge {rev}: Fast-forward"))?;
        return Ok(MergeOutcome::FastForward);
    }
    if ff_only {
        bail!("Cannot fast-forward: branches have diverged");
    }
    let mut mo = git2::MergeOptions::new();
    mo.find_renames(true);
    let mut co = CheckoutBuilder::new();
    co.safe().allow_conflicts(true).conflict_style_merge(true);
    repo.merge(&[&theirs], Some(&mut mo), Some(&mut co))?;
    let index = repo.index()?;
    if index.has_conflicts() {
        return Ok(MergeOutcome::Conflicts);
    }
    let head_name = repo.head().ok().and_then(|h| h.shorthand().opt()).unwrap_or_else(|| "HEAD".into());
    let msg = read_merge_msg(repo).unwrap_or_else(|| format!("Merge {rev} into {head_name}"));
    let oid = commit(repo, &msg, false, identity, None)?;
    Ok(MergeOutcome::Merged(oid))
}

pub fn merge_heads(repo: &Repository) -> Vec<Oid> {
    std::fs::read_to_string(repo.path().join("MERGE_HEAD"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| Oid::from_str(l.trim()).ok())
        .collect()
}

pub fn read_merge_msg(repo: &Repository) -> Option<String> {
    let p = repo.path().join("MERGE_MSG");
    std::fs::read_to_string(p).ok().map(|s| {
        s.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>().join("\n").trim().to_string()
    })
}

pub fn rebase_onto(repo: &Repository, upstream: &str, identity: Option<(&str, &str)>) -> Result<MergeOutcome> {
    let head = repo.head()?;
    let branch = repo.reference_to_annotated_commit(&head)?;
    let up = annotated_from(repo, upstream)?;
    let mut opts = git2::RebaseOptions::new();
    let mut rebase = repo.rebase(Some(&branch), Some(&up), None, Some(&mut opts))?;
    drive_rebase(repo, &mut rebase, identity)
}

fn drive_rebase(repo: &Repository, rebase: &mut git2::Rebase, identity: Option<(&str, &str)>) -> Result<MergeOutcome> {
    let sig = super::repo::signature(repo, identity)?;
    while let Some(op) = rebase.next() {
        op?;
        if repo.index()?.has_conflicts() {
            return Ok(MergeOutcome::Conflicts);
        }
        match rebase.commit(None, &sig, None) {
            Ok(_) => {}
            Err(e) if e.code() == git2::ErrorCode::Applied => {}
            Err(e) => return Err(e.into()),
        }
    }
    rebase.finish(Some(&sig))?;
    Ok(MergeOutcome::Merged(repo.head()?.target().unwrap_or(Oid::ZERO_SHA1)))
}

pub fn rebase_continue(repo: &Repository, identity: Option<(&str, &str)>) -> Result<MergeOutcome> {
    let mut rebase = repo.open_rebase(None)?;
    if repo.index()?.has_conflicts() {
        bail!("Resolve all conflicts before continuing the rebase");
    }
    let sig = super::repo::signature(repo, identity)?;
    if rebase.operation_current().is_some() {
        match rebase.commit(None, &sig, None) {
            Ok(_) => {}
            Err(e) if e.code() == git2::ErrorCode::Applied => {}
            Err(e) => return Err(e.into()),
        }
    }
    drive_rebase(repo, &mut rebase, identity)
}

pub fn rebase_skip(repo: &Repository, identity: Option<(&str, &str)>) -> Result<MergeOutcome> {
    let mut rebase = repo.open_rebase(None)?;
    let head = repo.head()?.peel_to_commit()?;
    repo.reset(head.as_object(), ResetType::Hard, None)?;
    drive_rebase(repo, &mut rebase, identity)
}

pub fn rebase_abort(repo: &Repository) -> Result<()> {
    let mut rebase = repo.open_rebase(None)?;
    rebase.abort()?;
    Ok(())
}

/// Aborts merge / cherry-pick / revert: hard reset to HEAD and clean the state.
pub fn abort_operation(repo: &Repository) -> Result<()> {
    if matches!(
        repo.state(),
        git2::RepositoryState::Rebase | git2::RepositoryState::RebaseInteractive | git2::RepositoryState::RebaseMerge
    ) {
        return rebase_abort(repo);
    }
    let head = repo.head()?.peel_to_commit()?;
    repo.reset(head.as_object(), ResetType::Hard, None)?;
    repo.cleanup_state()?;
    Ok(())
}

pub fn cherry_pick(repo: &Repository, oid: Oid, identity: Option<(&str, &str)>, commit_now: bool) -> Result<MergeOutcome> {
    let c = repo.find_commit(oid)?;
    let mut opts = git2::CherrypickOptions::new();
    if c.parent_count() > 1 {
        opts.mainline(1);
    }
    repo.cherrypick(&c, Some(&mut opts))?;
    if repo.index()?.has_conflicts() {
        return Ok(MergeOutcome::Conflicts);
    }
    if !commit_now {
        return Ok(MergeOutcome::UpToDate);
    }
    let sig = super::repo::signature(repo, identity)?;
    let mut index = repo.index()?;
    let tree = repo.find_tree(index.write_tree()?)?;
    let head = repo.head()?.peel_to_commit()?;
    let msg = c.message().unwrap_or_default();
    let new = repo.commit(None, &c.author(), &sig, msg, &tree, &[&head])?;
    update_head_to(repo, new, &format!("cherry-pick: {}", c.summary().s()))?;
    repo.cleanup_state()?;
    Ok(MergeOutcome::Merged(new))
}

pub fn revert(repo: &Repository, oid: Oid, identity: Option<(&str, &str)>, commit_now: bool) -> Result<MergeOutcome> {
    let c = repo.find_commit(oid)?;
    let mut opts = git2::RevertOptions::new();
    if c.parent_count() > 1 {
        opts.mainline(1);
    }
    repo.revert(&c, Some(&mut opts))?;
    if repo.index()?.has_conflicts() {
        return Ok(MergeOutcome::Conflicts);
    }
    if !commit_now {
        return Ok(MergeOutcome::UpToDate);
    }
    let msg = format!(
        "Revert \"{}\"\n\nThis reverts commit {}.\n",
        c.summary().s(),
        oid
    );
    let new = commit(repo, &msg, false, identity, None)?;
    repo.cleanup_state()?;
    Ok(MergeOutcome::Merged(new))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

pub fn reset(repo: &Repository, oid: Oid, mode: ResetMode) -> Result<()> {
    let obj = repo.find_object(oid, None)?;
    let t = match mode {
        ResetMode::Soft => ResetType::Soft,
        ResetMode::Mixed => ResetType::Mixed,
        ResetMode::Hard => ResetType::Hard,
    };
    let mut cb = CheckoutBuilder::new();
    cb.force();
    repo.reset(&obj, t, if mode == ResetMode::Hard { Some(&mut cb) } else { None })?;
    Ok(())
}

/// Restores a file to its content at a given commit (and stages it).
pub fn checkout_file_at(repo: &Repository, oid: Oid, path: &str) -> Result<()> {
    let c = repo.find_commit(oid)?;
    let tree = c.tree()?;
    let mut cb = CheckoutBuilder::new();
    cb.force().path(path).update_index(true);
    repo.checkout_tree(tree.as_object(), Some(&mut cb))?;
    Ok(())
}

pub fn create_tag(repo: &Repository, name: &str, at: Oid, message: Option<&str>, identity: Option<(&str, &str)>) -> Result<()> {
    let obj = repo.find_object(at, None)?;
    match message.filter(|m| !m.trim().is_empty()) {
        Some(m) => {
            let sig = super::repo::signature(repo, identity)?;
            repo.tag(name, &obj, &sig, m, false)?;
        }
        None => {
            repo.tag_lightweight(name, &obj, false)?;
        }
    }
    Ok(())
}

pub fn delete_tag(repo: &Repository, name: &str) -> Result<()> {
    repo.tag_delete(name)?;
    Ok(())
}

pub fn stash_save(repo: &mut Repository, message: &str, include_untracked: bool, keep_index: bool, paths: &[String], identity: Option<(&str, &str)>) -> Result<Oid> {
    let sig = super::repo::signature(repo, identity)?;
    let mut flags = git2::StashFlags::DEFAULT;
    if include_untracked {
        flags |= git2::StashFlags::INCLUDE_UNTRACKED;
    }
    if keep_index {
        flags |= git2::StashFlags::KEEP_INDEX;
    }
    if paths.is_empty() {
        let msg = if message.is_empty() { None } else { Some(message) };
        return Ok(repo.stash_save2(&sig, msg, Some(flags))?);
    }
    let mut opts = git2::StashSaveOptions::new(sig);
    opts.flags(Some(flags));
    for p in paths {
        opts.pathspec(p.as_str());
    }
    Ok(repo.stash_save_ext(Some(&mut opts))?)
}

pub fn stash_apply(repo: &mut Repository, index: usize, pop: bool) -> Result<()> {
    let mut opts = git2::StashApplyOptions::new();
    opts.reinstantiate_index();
    let res = if pop { repo.stash_pop(index, Some(&mut opts)) } else { repo.stash_apply(index, Some(&mut opts)) };
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.code() == git2::ErrorCode::Conflict || e.class() == git2::ErrorClass::Checkout => {
            // retry without index reinstatement
            let mut opts = git2::StashApplyOptions::new();
            if pop { repo.stash_pop(index, Some(&mut opts))? } else { repo.stash_apply(index, Some(&mut opts))? };
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

pub fn stash_drop(repo: &mut Repository, index: usize) -> Result<()> {
    repo.stash_drop(index)?;
    Ok(())
}

/// Rewrites a stash entry message by re-storing the same commit.
pub fn stash_rename(repo: &mut Repository, index: usize, message: &str) -> Result<()> {
    let mut oid = None;
    repo.stash_foreach(|i, _, o| {
        if i == index {
            oid = Some(*o);
            false
        } else {
            true
        }
    })?;
    let oid = oid.ok_or_else(|| anyhow!("stash not found"))?;
    // only supported for the top entry: drop & store again
    if index != 0 {
        bail!("Only the most recent stash can be renamed");
    }
    repo.stash_drop(0)?;
    repo.reference_ensure_log("refs/stash")?;
    repo.reference("refs/stash", oid, true, message)?;
    Ok(())
}

pub fn add_remote(repo: &Repository, name: &str, url: &str, push_url: Option<&str>) -> Result<()> {
    repo.remote(name, url)?;
    if let Some(p) = push_url.filter(|s| !s.is_empty()) {
        repo.remote_set_pushurl(name, Some(p))?;
    }
    Ok(())
}

pub fn remove_remote(repo: &Repository, name: &str) -> Result<()> {
    repo.remote_delete(name)?;
    Ok(())
}

pub fn edit_remote(repo: &Repository, old: &str, new_name: &str, url: &str, push_url: Option<&str>) -> Result<()> {
    if old != new_name {
        repo.remote_rename(old, new_name)?;
    }
    repo.remote_set_url(new_name, url)?;
    repo.remote_set_pushurl(new_name, push_url.filter(|s| !s.is_empty()))?;
    Ok(())
}

pub fn init_repo(path: &str, default_branch: &str, gitignore: Option<&str>, license: Option<&str>, readme: bool) -> Result<()> {
    std::fs::create_dir_all(path)?;
    let mut opts = git2::RepositoryInitOptions::new();
    if !default_branch.is_empty() {
        opts.initial_head(default_branch);
    }
    let repo = Repository::init_opts(path, &opts)?;
    let wd = repo.workdir().unwrap().to_path_buf();
    let mut files = Vec::new();
    if let Some(g) = gitignore.filter(|s| !s.is_empty()) {
        std::fs::write(wd.join(".gitignore"), g)?;
        files.push(".gitignore".to_string());
    }
    if let Some(l) = license.filter(|s| !s.is_empty()) {
        std::fs::write(wd.join("LICENSE"), l)?;
        files.push("LICENSE".to_string());
    }
    if readme {
        let name = super::repo::repo_name(path);
        std::fs::write(wd.join("README.md"), format!("# {name}\n"))?;
        files.push("README.md".to_string());
    }
    if !files.is_empty() {
        super::status::stage_paths(&repo, &files)?;
        if repo.signature().is_ok() {
            commit(&repo, "Initial commit", false, None, None)?;
        }
    }
    Ok(())
}

pub fn submodule_update(repo: &Repository, name: &str, init: bool) -> Result<()> {
    let mut sm = repo.find_submodule(name)?;
    let mut opts = git2::SubmoduleUpdateOptions::new();
    sm.update(init, Some(&mut opts))?;
    Ok(())
}

pub fn submodule_sync(repo: &Repository, name: &str) -> Result<()> {
    let mut sm = repo.find_submodule(name)?;
    sm.sync()?;
    Ok(())
}

pub fn submodule_add(repo: &Repository, url: &str, path: &str) -> Result<()> {
    let mut sm = repo.submodule(url, std::path::Path::new(path), true)?;
    sm.clone(None)?;
    sm.add_finalize()?;
    Ok(())
}

pub fn worktree_add(repo: &Repository, name: &str, path: &str, branch: Option<&str>) -> Result<()> {
    let mut opts = git2::WorktreeAddOptions::new();
    let reference;
    if let Some(b) = branch.filter(|s| !s.is_empty()) {
        let br = match repo.find_branch(b, BranchType::Local) {
            Ok(br) => br,
            Err(_) => {
                let head = repo.head()?.peel_to_commit()?;
                repo.branch(b, &head, false)?
            }
        };
        reference = br.into_reference();
        opts.reference(Some(&reference));
    }
    repo.worktree(name, std::path::Path::new(path), Some(&opts))?;
    Ok(())
}

pub fn worktree_remove(repo: &Repository, name: &str) -> Result<()> {
    let wt = repo.find_worktree(name)?;
    let path = wt.path().to_path_buf();
    let mut opts = git2::WorktreePruneOptions::new();
    opts.valid(true).working_tree(true).locked(false);
    wt.prune(Some(&mut opts))?;
    if path.exists() {
        let _ = std::fs::remove_dir_all(path);
    }
    Ok(())
}

// ---------------------------------------------------------------- git flow

pub fn gitflow_init(repo: &Repository, cfg: &GitFlowConfig) -> Result<()> {
    let mut c = repo.config()?;
    c.set_str("gitflow.branch.master", &cfg.master)?;
    c.set_str("gitflow.branch.develop", &cfg.develop)?;
    c.set_str("gitflow.prefix.feature", &cfg.feature)?;
    c.set_str("gitflow.prefix.release", &cfg.release)?;
    c.set_str("gitflow.prefix.hotfix", &cfg.hotfix)?;
    c.set_str("gitflow.prefix.support", &cfg.support)?;
    c.set_str("gitflow.prefix.versiontag", &cfg.version_tag)?;
    if repo.find_branch(&cfg.develop, BranchType::Local).is_err() {
        let base = repo
            .find_branch(&cfg.master, BranchType::Local)
            .ok()
            .and_then(|b| b.get().peel_to_commit().ok())
            .or_else(|| repo.head().ok().and_then(|h| h.peel_to_commit().ok()))
            .ok_or_else(|| anyhow!("Repository has no commits"))?;
        repo.branch(&cfg.develop, &base, false)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowKind {
    Feature,
    Release,
    Hotfix,
}

impl FlowKind {
    pub fn label(&self) -> &'static str {
        match self {
            FlowKind::Feature => "feature",
            FlowKind::Release => "release",
            FlowKind::Hotfix => "hotfix",
        }
    }
}

pub fn gitflow_start(repo: &Repository, cfg: &GitFlowConfig, kind: FlowKind, name: &str) -> Result<String> {
    let (prefix, base) = match kind {
        FlowKind::Feature => (&cfg.feature, &cfg.develop),
        FlowKind::Release => (&cfg.release, &cfg.develop),
        FlowKind::Hotfix => (&cfg.hotfix, &cfg.master),
    };
    let branch = format!("{prefix}{name}");
    let base_commit = repo.find_branch(base, BranchType::Local)?.get().peel_to_commit()?;
    repo.branch(&branch, &base_commit, false)?;
    checkout_branch(repo, &branch, false)?;
    Ok(branch)
}

pub fn gitflow_finish(
    repo: &Repository,
    cfg: &GitFlowConfig,
    kind: FlowKind,
    branch: &str,
    tag_message: Option<&str>,
    delete_branch: bool,
    identity: Option<(&str, &str)>,
) -> Result<()> {
    let prefix = match kind {
        FlowKind::Feature => &cfg.feature,
        FlowKind::Release => &cfg.release,
        FlowKind::Hotfix => &cfg.hotfix,
    };
    let name = branch.strip_prefix(prefix.as_str()).unwrap_or(branch).to_string();
    let targets: Vec<&String> = match kind {
        FlowKind::Feature => vec![&cfg.develop],
        _ => vec![&cfg.master, &cfg.develop],
    };
    for (i, t) in targets.iter().enumerate() {
        checkout_branch(repo, t, false)?;
        let outcome = merge(repo, &format!("refs/heads/{branch}"), true, false, identity)?;
        if outcome == MergeOutcome::Conflicts {
            bail!("Merge conflicts while merging {branch} into {t}. Resolve them and finish manually.");
        }
        if i == 0 && kind != FlowKind::Feature {
            let tag = format!("{}{}", cfg.version_tag, name);
            let head = repo.head()?.target().unwrap();
            create_tag(repo, &tag, head, Some(tag_message.unwrap_or(&tag)), identity)?;
        }
    }
    if delete_branch {
        delete_branch_force(repo, branch)?;
    }
    Ok(())
}

fn delete_branch_force(repo: &Repository, name: &str) -> Result<()> {
    let mut b = repo.find_branch(name, BranchType::Local)?;
    b.delete()?;
    Ok(())
}

// ---------------------------------------------------------- conflict helpers

#[derive(Clone, Debug, Default)]
pub struct ConflictSides {
    pub path: String,
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
    pub binary: bool,
}

pub fn conflict_sides(repo: &Repository, path: &str) -> Result<ConflictSides> {
    let index = repo.index()?;
    let mut out = ConflictSides { path: path.to_string(), ..Default::default() };
    let read = |e: &Option<git2::IndexEntry>, binary: &mut bool| -> Option<String> {
        let e = e.as_ref()?;
        let blob = repo.find_blob(e.id).ok()?;
        if blob.is_binary() {
            *binary = true;
        }
        Some(String::from_utf8_lossy(blob.content()).to_string())
    };
    for c in index.conflicts()? {
        let c = c?;
        let p = c
            .our
            .as_ref()
            .or(c.their.as_ref())
            .or(c.ancestor.as_ref())
            .map(|e| String::from_utf8_lossy(&e.path).to_string())
            .unwrap_or_default();
        if p == path {
            out.base = read(&c.ancestor, &mut out.binary);
            out.ours = read(&c.our, &mut out.binary);
            out.theirs = read(&c.their, &mut out.binary);
            return Ok(out);
        }
    }
    bail!("No conflict found for {path}")
}

/// Writes the resolved content and marks the file as resolved.
pub fn resolve_conflict(repo: &Repository, path: &str, content: Option<&str>) -> Result<()> {
    let wd = repo.workdir().ok_or_else(|| anyhow!("bare repository"))?;
    let full = wd.join(path);
    let mut index = repo.index()?;
    match content {
        Some(c) => {
            std::fs::write(&full, c)?;
            index.add_path(std::path::Path::new(path))?;
        }
        None => {
            // resolve as deleted
            if full.exists() {
                std::fs::remove_file(&full)?;
            }
            index.remove_path(std::path::Path::new(path))?;
        }
    }
    index.write()?;
    Ok(())
}

/// Takes one side ("ours" / "theirs") of a conflicted file entirely.
pub fn resolve_take_side(repo: &Repository, path: &str, ours: bool) -> Result<()> {
    let sides = conflict_sides(repo, path)?;
    let content = if ours { sides.ours } else { sides.theirs };
    if sides.binary {
        // write raw blob
        let index = repo.index()?;
        for c in index.conflicts()? {
            let c = c?;
            let e = if ours { c.our } else { c.their };
            if let Some(e) = e {
                if String::from_utf8_lossy(&e.path) == path {
                    let blob = repo.find_blob(e.id)?;
                    let wd = repo.workdir().unwrap();
                    std::fs::write(wd.join(path), blob.content())?;
                    let mut index = repo.index()?;
                    index.add_path(std::path::Path::new(path))?;
                    index.write()?;
                    return Ok(());
                }
            }
        }
    }
    resolve_conflict(repo, path, content.as_deref())
}

pub fn branch_exists(repo: &Repository, name: &str) -> bool {
    repo.find_branch(name, BranchType::Local).is_ok()
}

pub fn commit_message(repo: &Repository, oid: Oid) -> Result<String> {
    Ok(repo.find_commit(oid)?.message().unwrap_or_default().to_string())
}

pub fn head_info(repo: &Repository) -> Option<(String, Oid)> {
    let h = repo.head().ok()?;
    Some((h.name().ok()?.to_string(), h.target()?))
}

pub fn info_ref_exists(info: &RepoInfo, name: &str) -> bool {
    info.local.iter().any(|b| b.name == name)
}
