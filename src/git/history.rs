//! File history, blame and interactive rebase sequencing.

use super::model::*;
use super::util::StrExt;
use anyhow::{anyhow, bail, Result};
use git2::{DiffOptions, Oid, Repository, Sort};

pub fn file_history(repo: &Repository, path: &str, limit: usize) -> Result<Vec<HistoryEntry>> {
    let mut walk = repo.revwalk()?;
    walk.set_sorting(Sort::TIME)?;
    walk.push_head()?;
    let mut out = Vec::new();
    let mut current_path = path.to_string();
    for oid in walk {
        let oid = oid?;
        let c = repo.find_commit(oid)?;
        let tree = c.tree()?;
        let entry_id = tree.get_path(std::path::Path::new(&current_path)).ok().map(|e| e.id());
        let parent_entry = c
            .parent(0)
            .ok()
            .and_then(|p| p.tree().ok())
            .and_then(|t| t.get_path(std::path::Path::new(&current_path)).ok().map(|e| e.id()));
        if c.parent_count() > 1 {
            // only record merges if the file differs from all parents
            let differs_all = c.parents().all(|p| {
                p.tree().ok().and_then(|t| t.get_path(std::path::Path::new(&current_path)).ok().map(|e| e.id())) != entry_id
            });
            if !differs_all {
                continue;
            }
        } else if entry_id == parent_entry {
            continue;
        }
        if entry_id.is_none() && parent_entry.is_none() {
            continue;
        }
        out.push(HistoryEntry {
            oid,
            summary: c.summary().s(),
            author: c.author().name().unwrap_or_default().to_string(),
            time: c.time().seconds(),
            path: current_path.clone(),
        });
        // follow renames: if file added here, look for rename source in parent
        if parent_entry.is_none() && entry_id.is_some() {
            if let Ok(p) = c.parent(0) {
                let mut opts = DiffOptions::new();
                let mut diff = repo.diff_tree_to_tree(Some(&p.tree()?), Some(&tree), Some(&mut opts))?;
                let mut fo = git2::DiffFindOptions::new();
                fo.renames(true);
                diff.find_similar(Some(&mut fo))?;
                for d in diff.deltas() {
                    if d.status() == git2::Delta::Renamed
                        && d.new_file().path().map(|p| p.to_string_lossy().replace('\\', "/")) == Some(current_path.clone())
                    {
                        if let Some(op) = d.old_file().path() {
                            current_path = op.to_string_lossy().replace('\\', "/");
                        }
                    }
                }
            }
        }
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

pub fn blame(repo: &Repository, path: &str, at: Option<Oid>) -> Result<Vec<BlameLine>> {
    let mut opts = git2::BlameOptions::new();
    if let Some(o) = at {
        opts.newest_commit(o);
    }
    let blame = repo.blame_file(std::path::Path::new(path), Some(&mut opts))?;
    let content = super::diff::file_at(repo, at, path)?;
    let text = String::from_utf8_lossy(&content);
    let mut out = Vec::new();
    let mut cache: std::collections::HashMap<Oid, (String, i64, String)> = std::collections::HashMap::new();
    let mut last: Option<Oid> = None;
    for (i, line) in text.lines().enumerate() {
        let lineno = i + 1;
        let (oid, author, time, summary) = match blame.get_line(lineno) {
            Some(h) => {
                let oid = h.final_commit_id();
                let entry = cache.entry(oid).or_insert_with(|| {
                    match repo.find_commit(oid) {
                        Ok(c) => (
                            c.author().name().unwrap_or_default().to_string(),
                            c.time().seconds(),
                            c.summary().s(),
                        ),
                        Err(_) => (
                            h.final_signature().map(|s| s.name().s()).unwrap_or_else(|| "Not committed".into()),
                            0,
                            "Uncommitted changes".to_string(),
                        ),
                    }
                });
                (oid, entry.0.clone(), entry.1, entry.2.clone())
            }
            None => (Oid::ZERO_SHA1, String::new(), 0, String::new()),
        };
        out.push(BlameLine {
            oid,
            author,
            time,
            summary,
            line_no: lineno,
            content: line.to_string(),
            first_in_hunk: last != Some(oid),
        });
        last = Some(oid);
    }
    Ok(out)
}

/// Lists all files of the tree at HEAD (for the fuzzy file finder).
pub fn list_files(repo: &Repository) -> Result<Vec<String>> {
    let mut out = Vec::new();
    if let Ok(index) = repo.index() {
        for e in index.iter() {
            out.push(String::from_utf8_lossy(&e.path).to_string());
        }
    }
    Ok(out)
}

// ------------------------------------------------------ interactive rebase

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebaseAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    pub fn label(&self) -> &'static str {
        match self {
            RebaseAction::Pick => "Pick",
            RebaseAction::Reword => "Reword",
            RebaseAction::Squash => "Squash",
            RebaseAction::Fixup => "Fixup",
            RebaseAction::Drop => "Drop",
        }
    }
    pub const ALL: [RebaseAction; 5] = [
        RebaseAction::Pick,
        RebaseAction::Reword,
        RebaseAction::Squash,
        RebaseAction::Fixup,
        RebaseAction::Drop,
    ];
}

#[derive(Clone, Debug)]
pub struct RebaseItem {
    pub oid: Oid,
    pub action: RebaseAction,
    pub message: String,
    pub summary: String,
    pub author: String,
}

/// Commits between `base` (exclusive) and HEAD, oldest first.
pub fn rebase_todo(repo: &Repository, base: Oid) -> Result<Vec<RebaseItem>> {
    let mut walk = repo.revwalk()?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::REVERSE)?;
    walk.push_head()?;
    walk.hide(base)?;
    let mut out = Vec::new();
    for oid in walk {
        let oid = oid?;
        let c = repo.find_commit(oid)?;
        if c.parent_count() > 1 {
            bail!("Interactive rebase over merge commits is not supported (commit {})", &oid.to_string()[..8]);
        }
        out.push(RebaseItem {
            oid,
            action: RebaseAction::Pick,
            message: c.message().unwrap_or_default().to_string(),
            summary: c.summary().s(),
            author: c.author().name().unwrap_or_default().to_string(),
        });
    }
    Ok(out)
}

/// Performs an interactive rebase entirely in memory. The repository is
/// only modified when every step succeeds, so a conflict leaves it untouched.
pub fn run_interactive_rebase(repo: &Repository, base: Oid, items: &[RebaseItem], identity: Option<(&str, &str)>) -> Result<Oid> {
    let head = repo.head()?;
    if !head.is_branch() {
        bail!("Interactive rebase requires a checked out branch");
    }
    let branch_ref = head.name().unwrap_or_default().to_string();
    let statuses = super::status::load_status(repo)?;
    if !statuses.staged.is_empty() || statuses.unstaged.iter().any(|f| f.kind != ChangeKind::Untracked) {
        bail!("Commit or stash your changes before rebasing");
    }
    let committer = super::repo::signature(repo, identity)?;
    let mut tip = repo.find_commit(base)?;
    // pending squash: (author, accumulated message)
    let mut i = 0;
    while i < items.len() {
        let it = &items[i];
        if it.action == RebaseAction::Drop {
            i += 1;
            continue;
        }
        if matches!(it.action, RebaseAction::Squash | RebaseAction::Fixup) && i == 0 {
            bail!("The first commit cannot be squashed");
        }
        let commit = repo.find_commit(it.oid)?;
        let mut index = repo.cherrypick_commit(&commit, &tip, 0, None)?;
        if index.has_conflicts() {
            bail!(
                "Conflict while applying {} \"{}\". The rebase was cancelled and nothing was changed.",
                &it.oid.to_string()[..8],
                it.summary
            );
        }
        let tree_id = index.write_tree_to(repo)?;
        let tree = repo.find_tree(tree_id)?;
        match it.action {
            RebaseAction::Squash | RebaseAction::Fixup => {
                // amend the previous rewritten commit
                let parents: Vec<git2::Commit> = tip.parents().collect();
                let prefs: Vec<&git2::Commit> = parents.iter().collect();
                let msg = if it.action == RebaseAction::Squash {
                    format!("{}\n\n{}", tip.message().unwrap_or_default().trim_end(), it.message.trim_end())
                } else {
                    tip.message().unwrap_or_default().to_string()
                };
                let oid = repo.commit(None, &tip.author(), &committer, &msg, &tree, &prefs)?;
                tip = repo.find_commit(oid)?;
            }
            _ => {
                let msg = if it.action == RebaseAction::Reword { it.message.clone() } else { commit.message().unwrap_or_default().to_string() };
                // keep the original commit if nothing changed (same parent, same tree, same message)
                if commit.parent_id(0).ok() == Some(tip.id()) && msg == commit.message().unwrap_or_default() {
                    tip = commit;
                } else {
                    let oid = repo.commit(None, &commit.author(), &committer, &msg, &tree, &[&tip])?;
                    tip = repo.find_commit(oid)?;
                }
            }
        }
        i += 1;
    }
    let new_tip = tip.id();
    let obj = repo.find_object(new_tip, None)?;
    let mut cb = git2::build::CheckoutBuilder::new();
    cb.safe();
    repo.checkout_tree(&obj, Some(&mut cb))?;
    repo.reference(&branch_ref, new_tip, true, "rebase (interactive): finish")
        .map_err(|e| anyhow!("Failed to update branch: {e}"))?;
    Ok(new_tip)
}

/// Searches commit messages / authors / SHAs across all history (not only the loaded graph).
pub fn search_commits(repo: &Repository, query: &str, limit: usize) -> Result<Vec<Oid>> {
    let q = query.to_lowercase();
    let mut walk = repo.revwalk()?;
    walk.set_sorting(Sort::TIME)?;
    walk.push_glob("refs/*")?;
    let mut out = Vec::new();
    for oid in walk {
        let oid = oid?;
        let c = repo.find_commit(oid)?;
        let hit = oid.to_string().starts_with(&q)
            || c.message().map(|m| m.to_lowercase().contains(&q)).unwrap_or(false)
            || c.author().name().map(|m| m.to_lowercase().contains(&q)).unwrap_or(false)
            || c.author().email().map(|m| m.to_lowercase().contains(&q)).unwrap_or(false);
        if hit {
            out.push(oid);
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}
