//! Working directory status.

use super::model::*;
use anyhow::Result;
use git2::{Repository, Status, StatusOptions};

pub fn load_status(repo: &Repository) -> Result<WorkStatus> {
    if repo.is_bare() {
        return Ok(WorkStatus::default());
    }
    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .renames_head_to_index(true)
        .renames_index_to_workdir(true)
        .exclude_submodules(false);
    let statuses = repo.statuses(Some(&mut opts))?;
    let mut st = WorkStatus::default();
    for e in statuses.iter() {
        let s = e.status();
        if s.contains(Status::IGNORED) {
            continue;
        }
        if s.contains(Status::CONFLICTED) {
            st.conflicted.push(FileChange {
                path: e.path().unwrap_or_default().to_string(),
                old_path: None,
                kind: ChangeKind::Conflicted,
                additions: 0,
                deletions: 0,
            });
            continue;
        }
        // index (staged)
        if s.intersects(
            Status::INDEX_NEW | Status::INDEX_MODIFIED | Status::INDEX_DELETED | Status::INDEX_RENAMED | Status::INDEX_TYPECHANGE,
        ) {
            let kind = if s.contains(Status::INDEX_NEW) {
                ChangeKind::Added
            } else if s.contains(Status::INDEX_DELETED) {
                ChangeKind::Deleted
            } else if s.contains(Status::INDEX_RENAMED) {
                ChangeKind::Renamed
            } else if s.contains(Status::INDEX_TYPECHANGE) {
                ChangeKind::Typechange
            } else {
                ChangeKind::Modified
            };
            let (path, old_path) = match e.head_to_index() {
                Some(d) => {
                    let np = d.new_file().path().map(|p| p.to_string_lossy().replace('\\', "/"));
                    let op = d.old_file().path().map(|p| p.to_string_lossy().replace('\\', "/"));
                    let path = np.clone().or(op.clone()).unwrap_or_default();
                    (path, if kind == ChangeKind::Renamed { op } else { None })
                }
                None => (e.path().unwrap_or_default().to_string(), None),
            };
            st.staged.push(FileChange { path, old_path, kind, additions: 0, deletions: 0 });
        }
        if s.intersects(
            Status::WT_NEW | Status::WT_MODIFIED | Status::WT_DELETED | Status::WT_RENAMED | Status::WT_TYPECHANGE,
        ) {
            let kind = if s.contains(Status::WT_NEW) {
                ChangeKind::Untracked
            } else if s.contains(Status::WT_DELETED) {
                ChangeKind::Deleted
            } else if s.contains(Status::WT_RENAMED) {
                ChangeKind::Renamed
            } else if s.contains(Status::WT_TYPECHANGE) {
                ChangeKind::Typechange
            } else {
                ChangeKind::Modified
            };
            let (path, old_path) = match e.index_to_workdir() {
                Some(d) => {
                    let np = d.new_file().path().map(|p| p.to_string_lossy().replace('\\', "/"));
                    let op = d.old_file().path().map(|p| p.to_string_lossy().replace('\\', "/"));
                    let path = np.clone().or(op.clone()).unwrap_or_default();
                    (path, if kind == ChangeKind::Renamed { op } else { None })
                }
                None => (e.path().unwrap_or_default().to_string(), None),
            };
            st.unstaged.push(FileChange { path, old_path, kind, additions: 0, deletions: 0 });
        }
    }
    st.unstaged.sort_by(|a, b| a.path.cmp(&b.path));
    st.staged.sort_by(|a, b| a.path.cmp(&b.path));
    st.conflicted.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(st)
}

pub fn stage_paths(repo: &Repository, paths: &[String]) -> Result<()> {
    let mut index = repo.index()?;
    let workdir = repo.workdir().ok_or_else(|| anyhow::anyhow!("bare repository"))?.to_path_buf();
    for p in paths {
        let full = workdir.join(p);
        if full.exists() || full.symlink_metadata().is_ok() {
            index.add_path(std::path::Path::new(p))?;
        } else {
            index.remove_path(std::path::Path::new(p))?;
        }
    }
    index.write()?;
    Ok(())
}

pub fn stage_all(repo: &Repository) -> Result<()> {
    let mut index = repo.index()?;
    index.add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)?;
    index.update_all(["*"].iter(), None)?;
    index.write()?;
    Ok(())
}

pub fn unstage_paths(repo: &Repository, paths: &[String]) -> Result<()> {
    match repo.head().ok().and_then(|h| h.peel_to_commit().ok()) {
        Some(head) => {
            let objs: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
            repo.reset_default(Some(head.as_object()), objs.iter())?;
        }
        None => {
            // unborn branch: remove from index
            let mut index = repo.index()?;
            for p in paths {
                let _ = index.remove_path(std::path::Path::new(p));
            }
            index.write()?;
        }
    }
    Ok(())
}

pub fn unstage_all(repo: &Repository) -> Result<()> {
    match repo.head().ok().and_then(|h| h.peel_to_commit().ok()) {
        Some(head) => {
            repo.reset(head.as_object(), git2::ResetType::Mixed, None)?;
        }
        None => {
            let mut index = repo.index()?;
            index.clear()?;
            index.write()?;
        }
    }
    Ok(())
}

/// Discards working directory changes of the given paths (restores from index,
/// removes untracked files).
pub fn discard_paths(repo: &Repository, changes: &[FileChange]) -> Result<()> {
    let workdir = repo.workdir().ok_or_else(|| anyhow::anyhow!("bare repository"))?.to_path_buf();
    let mut checkout_paths = Vec::new();
    for c in changes {
        if c.kind == ChangeKind::Untracked {
            let p = workdir.join(&c.path);
            if p.is_dir() {
                std::fs::remove_dir_all(&p)?;
            } else if p.exists() {
                std::fs::remove_file(&p)?;
            }
        } else {
            checkout_paths.push(c.path.clone());
            if let Some(o) = &c.old_path {
                checkout_paths.push(o.clone());
            }
        }
    }
    if !checkout_paths.is_empty() {
        let mut cb = git2::build::CheckoutBuilder::new();
        cb.force();
        for p in &checkout_paths {
            cb.path(p);
        }
        repo.checkout_index(None, Some(&mut cb))?;
    }
    Ok(())
}

/// Appends a pattern to .gitignore.
pub fn ignore_pattern(repo: &Repository, pattern: &str) -> Result<()> {
    let workdir = repo.workdir().ok_or_else(|| anyhow::anyhow!("bare repository"))?;
    let path = workdir.join(".gitignore");
    let mut content = std::fs::read_to_string(&path).unwrap_or_default();
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(pattern);
    content.push('\n');
    std::fs::write(path, content)?;
    Ok(())
}
