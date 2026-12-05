//! Reading repository metadata (refs, remotes, stashes, ...).

use super::model::*;
use super::util::StrExt;
use anyhow::{Context as _, Result};
use git2::{BranchType, Oid, Repository, RepositoryState};

pub fn open(path: &str) -> Result<Repository> {
    Repository::open(path).with_context(|| format!("Cannot open repository at {path}"))
}

pub fn discover(path: &str) -> Result<String> {
    let repo = Repository::discover(path)?;
    let p = match repo.workdir() {
        Some(w) => w.to_path_buf(),
        None => repo.path().to_path_buf(),
    };
    Ok(normalize_path(&p.to_string_lossy()))
}

pub fn normalize_path(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    s
}

pub fn repo_name(path: &str) -> String {
    let p = normalize_path(path);
    let p = p.trim_end_matches("/.git");
    p.rsplit('/').next().unwrap_or(p).to_string()
}

pub fn load_info(repo: &mut Repository) -> Result<RepoInfo> {
    let mut stashes = Vec::new();
    let _ = repo.stash_foreach(|index, message, oid| {
        stashes.push(StashInfo { index, message: message.to_string(), oid: *oid });
        true
    });
    let head = repo.head().ok();
    let unborn = matches!(repo.head(), Err(ref e) if e.code() == git2::ErrorCode::UnbornBranch);
    let detached = repo.head_detached().unwrap_or(false);
    let head_oid = head.as_ref().and_then(|h| h.target());
    let head_branch = if detached {
        None
    } else if let Some(h) = &head {
        h.shorthand().opt()
    } else if unborn {
        // read symbolic HEAD target
        repo.find_reference("HEAD")
            .ok()
            .and_then(|r| r.symbolic_target().opt().map(|s| s.trim_start_matches("refs/heads/").to_string()))
    } else {
        None
    };

    let state = match repo.state() {
        RepositoryState::Clean => RepoOpState::Clean,
        RepositoryState::Merge => RepoOpState::Merge,
        RepositoryState::Revert | RepositoryState::RevertSequence => RepoOpState::Revert,
        RepositoryState::CherryPick | RepositoryState::CherryPickSequence => RepoOpState::CherryPick,
        RepositoryState::Bisect => RepoOpState::Bisect,
        RepositoryState::Rebase | RepositoryState::RebaseInteractive | RepositoryState::RebaseMerge => {
            RepoOpState::Rebase
        }
        RepositoryState::ApplyMailbox | RepositoryState::ApplyMailboxOrRebase => RepoOpState::ApplyMailbox,
    };

    let mut local = Vec::new();
    if let Ok(branches) = repo.branches(Some(BranchType::Local)) {
        for (b, _) in branches.flatten() {
            let name = match b.name() {
                Ok(Some(n)) => n.to_string(),
                _ => continue,
            };
            let full_name = b.get().name().unwrap_or_default().to_string();
            let oid = b.get().target();
            let is_head = b.is_head();
            let mut upstream = None;
            let mut ahead = 0;
            let mut behind = 0;
            let mut upstream_gone = false;
            if let Ok(up_name) = repo.branch_upstream_name(&full_name) {
                let up_full = up_name.as_str().unwrap_or_default().to_string();
                let short = up_full.trim_start_matches("refs/remotes/").to_string();
                match repo.find_reference(&up_full) {
                    Ok(up_ref) => {
                        if let (Some(l), Some(u)) = (oid, up_ref.target()) {
                            if let Ok((a, b2)) = repo.graph_ahead_behind(l, u) {
                                ahead = a;
                                behind = b2;
                            }
                        }
                    }
                    Err(_) => upstream_gone = true,
                }
                upstream = Some(short);
            }
            local.push(BranchInfo {
                name,
                full_name,
                oid,
                is_head,
                upstream,
                ahead,
                behind,
                remote: None,
                upstream_gone,
            });
        }
    }
    local.sort_by(|a, b| natural_cmp(&a.name, &b.name));

    let mut remote_branches = Vec::new();
    if let Ok(branches) = repo.branches(Some(BranchType::Remote)) {
        for (b, _) in branches.flatten() {
            let name = match b.name() {
                Ok(Some(n)) => n.to_string(),
                _ => continue,
            };
            if name.ends_with("/HEAD") {
                continue;
            }
            let full_name = b.get().name().unwrap_or_default().to_string();
            let remote = repo
                .branch_remote_name(&full_name)
                .ok()
                .and_then(|r| r.as_str().opt())
                .or_else(|| name.split('/').next().map(|s| s.to_string()));
            remote_branches.push(BranchInfo {
                name,
                full_name,
                oid: b.get().target(),
                is_head: false,
                upstream: None,
                ahead: 0,
                behind: 0,
                remote,
                upstream_gone: false,
            });
        }
    }
    remote_branches.sort_by(|a, b| natural_cmp(&a.name, &b.name));

    let mut remotes = Vec::new();
    if let Ok(names) = repo.remotes() {
        for name in names.iter().flatten().flatten() {
            if let Ok(r) = repo.find_remote(name) {
                remotes.push(RemoteInfo {
                    name: name.to_string(),
                    url: r.url().unwrap_or_default().to_string(),
                    push_url: r.pushurl().opt(),
                });
            }
        }
    }

    let mut tags = Vec::new();
    let _ = repo.tag_foreach(|oid, name| {
        let name = String::from_utf8_lossy(name).trim_start_matches("refs/tags/").to_string();
        let (target, annotated, message) = match repo.find_tag(oid) {
            Ok(t) => {
                let target = t.target().ok().and_then(|o| o.peel_to_commit().ok()).map(|c| c.id());
                (target.unwrap_or(t.target_id()), true, t.message().opt())
            }
            Err(_) => (oid, false, None),
        };
        tags.push(TagInfo { name, oid, target, annotated, message });
        true
    });
    tags.sort_by(|a, b| natural_cmp(&b.name, &a.name));


    let mut submodules = Vec::new();
    if let Ok(subs) = repo.submodules() {
        for s in subs {
            submodules.push(SubmoduleInfo {
                name: s.name().unwrap_or_default().to_string(),
                path: s.path().to_string_lossy().replace('\\', "/"),
                url: s.url().s(),
                head: s.head_id(),
                workdir_head: s.workdir_id(),
                initialized: s.workdir_id().is_some(),
            });
        }
    }

    let mut worktrees = Vec::new();
    if let Some(wd) = repo.workdir() {
        if !repo.is_worktree() {
            worktrees.push(WorktreeInfo {
                name: "(main)".into(),
                path: normalize_path(&wd.to_string_lossy()),
                locked: false,
                valid: true,
                is_main: true,
            });
        }
    }
    if let Ok(names) = repo.worktrees() {
        for name in names.iter().flatten().flatten() {
            if let Ok(wt) = repo.find_worktree(name) {
                worktrees.push(WorktreeInfo {
                    name: name.to_string(),
                    path: normalize_path(&wt.path().to_string_lossy()),
                    locked: !matches!(wt.is_locked(), Ok(git2::WorktreeLockStatus::Unlocked)),
                    valid: wt.validate().is_ok(),
                    is_main: false,
                });
            }
        }
    }

    let gitflow = read_gitflow(repo);
    let lfs_enabled = repo
        .workdir()
        .map(|w| {
            std::fs::read_to_string(w.join(".gitattributes"))
                .map(|s| s.contains("filter=lfs"))
                .unwrap_or(false)
        })
        .unwrap_or(false);

    let has_identity = repo.signature().is_ok();
    Ok(RepoInfo {
        has_identity,
        workdir: repo.workdir().map(|p| normalize_path(&p.to_string_lossy())),
        git_dir: normalize_path(&repo.path().to_string_lossy()),
        is_bare: repo.is_bare(),
        head_branch,
        head_oid,
        detached,
        unborn,
        state,
        local,
        remote_branches,
        remotes,
        tags,
        stashes,
        submodules,
        worktrees,
        gitflow,
        lfs_enabled,
    })
}

pub fn read_gitflow(repo: &Repository) -> Option<GitFlowConfig> {
    let cfg = repo.config().ok()?;
    let master = cfg.get_string("gitflow.branch.master").ok()?;
    let develop = cfg.get_string("gitflow.branch.develop").ok()?;
    let get = |k: &str, d: &str| cfg.get_string(k).unwrap_or_else(|_| d.to_string());
    Some(GitFlowConfig {
        master,
        develop,
        feature: get("gitflow.prefix.feature", "feature/"),
        release: get("gitflow.prefix.release", "release/"),
        hotfix: get("gitflow.prefix.hotfix", "hotfix/"),
        support: get("gitflow.prefix.support", "support/"),
        version_tag: get("gitflow.prefix.versiontag", ""),
    })
}

/// Collects ref labels keyed by the commit they point to.
pub fn collect_refs(repo: &Repository, info: &RepoInfo, include_remote: bool, include_tags: bool) -> std::collections::HashMap<Oid, Vec<RefLabel>> {
    let mut map: std::collections::HashMap<Oid, Vec<RefLabel>> = std::collections::HashMap::new();
    if info.detached {
        if let Some(oid) = info.head_oid {
            map.entry(oid).or_default().push(RefLabel {
                name: "HEAD".into(),
                full: "HEAD".into(),
                kind: RefKind::Head,
                is_head: true,
            });
        }
    }
    for b in &info.local {
        if let Some(oid) = b.oid {
            map.entry(oid).or_default().push(RefLabel {
                name: b.name.clone(),
                full: b.full_name.clone(),
                kind: RefKind::LocalBranch,
                is_head: b.is_head,
            });
        }
    }
    if include_remote {
        for b in &info.remote_branches {
            if let Some(oid) = b.oid {
                map.entry(oid).or_default().push(RefLabel {
                    name: b.name.clone(),
                    full: b.full_name.clone(),
                    kind: RefKind::RemoteBranch,
                    is_head: false,
                });
            }
        }
    }
    if include_tags {
        for t in &info.tags {
            map.entry(t.target).or_default().push(RefLabel {
                name: t.name.clone(),
                full: format!("refs/tags/{}", t.name),
                kind: RefKind::Tag,
                is_head: false,
            });
        }
    }
    let _ = repo;
    map
}

/// Natural ordering so that `v2` < `v10`.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let mut na = String::new();
                    while let Some(c) = ai.peek().filter(|c| c.is_ascii_digit()) {
                        na.push(*c);
                        ai.next();
                    }
                    let mut nb = String::new();
                    while let Some(c) = bi.peek().filter(|c| c.is_ascii_digit()) {
                        nb.push(*c);
                        bi.next();
                    }
                    let x: u128 = na.parse().unwrap_or(0);
                    let y: u128 = nb.parse().unwrap_or(0);
                    if x != y {
                        return x.cmp(&y);
                    }
                } else {
                    let la = ca.to_ascii_lowercase();
                    let lb = cb.to_ascii_lowercase();
                    if la != lb {
                        return la.cmp(&lb);
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

pub fn signature(repo: &Repository, profile: Option<(&str, &str)>) -> Result<git2::Signature<'static>> {
    if let Some((name, email)) = profile {
        if !name.is_empty() && !email.is_empty() {
            return Ok(git2::Signature::now(name, email)?);
        }
    }
    match repo.signature() {
        Ok(s) => Ok(s.to_owned()),
        Err(_) => anyhow::bail!(
            "No Git identity configured. Set your name and email in Preferences > Profiles (or git config user.name / user.email)."
        ),
    }
}

pub fn reflog(repo: &Repository, refname: &str, limit: usize) -> Result<Vec<ReflogEntry>> {
    let log = repo.reflog(refname)?;
    let mut out = Vec::new();
    for e in log.iter().take(limit) {
        out.push(ReflogEntry {
            old: e.id_old(),
            new: e.id_new(),
            message: e.message().s(),
            committer: e.committer().name().unwrap_or_default().to_string(),
            time: e.committer().when().seconds(),
        });
    }
    Ok(out)
}
