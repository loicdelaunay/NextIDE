//! Diff generation and partial (hunk / line) staging.

use super::model::*;
use anyhow::{anyhow, Result};
use git2::{Diff, DiffFindOptions, DiffOptions, Oid, Patch, Repository};
use std::collections::HashSet;

const MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffSource {
    /// index -> workdir
    Unstaged,
    /// HEAD -> index
    Staged,
    /// first parent -> commit
    Commit(Oid),
    /// a -> b
    Range(Oid, Oid),
}

fn base_opts(path: &str, context: u32) -> DiffOptions {
    let mut o = DiffOptions::new();
    o.pathspec(path)
        .disable_pathspec_match(true)
        .context_lines(context)
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true)
        .ignore_submodules(false);
    o
}

fn commit_tree<'r>(repo: &'r Repository, oid: Oid) -> Result<git2::Tree<'r>> {
    Ok(repo.find_commit(oid)?.tree()?)
}

fn parent_tree<'r>(repo: &'r Repository, oid: Oid) -> Option<git2::Tree<'r>> {
    repo.find_commit(oid).ok()?.parent(0).ok()?.tree().ok()
}

fn head_tree(repo: &Repository) -> Option<git2::Tree<'_>> {
    repo.head().ok()?.peel_to_tree().ok()
}

pub fn file_diff(repo: &Repository, src: &DiffSource, path: &str, old_path: Option<&str>, context: u32) -> Result<FileDiff> {
    let mut opts = base_opts(path, context);
    if let Some(op) = old_path {
        opts.pathspec(op);
    }
    let mut diff = match src {
        DiffSource::Unstaged => repo.diff_index_to_workdir(None, Some(&mut opts))?,
        DiffSource::Staged => {
            let t = head_tree(repo);
            repo.diff_tree_to_index(t.as_ref(), None, Some(&mut opts))?
        }
        DiffSource::Commit(oid) => {
            let new = commit_tree(repo, *oid)?;
            let old = parent_tree(repo, *oid);
            repo.diff_tree_to_tree(old.as_ref(), Some(&new), Some(&mut opts))?
        }
        DiffSource::Range(a, b) => {
            let old = commit_tree(repo, *a)?;
            let new = commit_tree(repo, *b)?;
            repo.diff_tree_to_tree(Some(&old), Some(&new), Some(&mut opts))?
        }
    };
    if old_path.is_some() {
        let mut fo = DiffFindOptions::new();
        fo.renames(true);
        diff.find_similar(Some(&mut fo))?;
    }
    let mut out = None;
    for i in 0..diff.deltas().len() {
        let delta = diff.get_delta(i).unwrap();
        let np = delta.new_file().path().map(|p| p.to_string_lossy().replace('\\', "/"));
        let op = delta.old_file().path().map(|p| p.to_string_lossy().replace('\\', "/"));
        if np.as_deref() == Some(path) || op.as_deref() == Some(path) {
            out = Some(patch_to_file_diff(&diff, i)?);
            break;
        }
    }
    let mut fd = out.unwrap_or_else(|| FileDiff { path: path.to_string(), ..Default::default() });
    if fd.path.is_empty() {
        fd.path = path.to_string();
    }
    Ok(fd)
}

pub fn patch_to_file_diff(diff: &Diff, idx: usize) -> Result<FileDiff> {
    let delta = diff.get_delta(idx).ok_or_else(|| anyhow!("missing delta"))?;
    let path = delta
        .new_file()
        .path()
        .or(delta.old_file().path())
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let old_path = if delta.status() == git2::Delta::Renamed || delta.status() == git2::Delta::Copied {
        delta.old_file().path().map(|p| p.to_string_lossy().replace('\\', "/"))
    } else {
        None
    };
    let submodule = delta.new_file().mode() == git2::FileMode::Commit || delta.old_file().mode() == git2::FileMode::Commit;
    let mut fd = FileDiff { path, old_path, submodule, ..Default::default() };
    if delta.new_file().size() as usize > MAX_DIFF_BYTES || delta.old_file().size() as usize > MAX_DIFF_BYTES {
        fd.too_large = true;
        return Ok(fd);
    }
    let patch = match Patch::from_diff(diff, idx)? {
        Some(p) => p,
        None => {
            fd.binary = true;
            return Ok(fd);
        }
    };
    if delta.flags().is_binary() {
        fd.binary = true;
        return Ok(fd);
    }
    for h in 0..patch.num_hunks() {
        let (hunk, nlines) = patch.hunk(h)?;
        let mut lines = Vec::with_capacity(nlines);
        for l in 0..nlines {
            let line = patch.line_in_hunk(h, l)?;
            let kind = match line.origin() {
                '+' => LineKind::Add,
                '-' => LineKind::Del,
                '=' | '>' | '<' => LineKind::NoNewline,
                _ => LineKind::Context,
            };
            let raw = line.content();
            let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
            let content = match std::str::from_utf8(raw) {
                Ok(s) => s.to_string(),
                Err(_) => {
                    fd.lossy = true;
                    String::from_utf8_lossy(raw).into_owned()
                }
            };
            match kind {
                LineKind::Add => fd.additions += 1,
                LineKind::Del => fd.deletions += 1,
                _ => {}
            }
            if kind == LineKind::NoNewline {
                lines.push(DiffLine { kind, old_no: None, new_no: None, content: "\\ No newline at end of file".into() });
            } else {
                lines.push(DiffLine { kind, old_no: line.old_lineno(), new_no: line.new_lineno(), content });
            }
        }
        if !fd.lfs_pointer {
            fd.lfs_pointer = lines.iter().any(|l| l.content.starts_with("version https://git-lfs.github.com/spec/"));
        }
        fd.hunks.push(Hunk {
            header: String::from_utf8_lossy(hunk.header()).trim_end().to_string(),
            old_start: hunk.old_start(),
            old_lines: hunk.old_lines(),
            new_start: hunk.new_start(),
            new_lines: hunk.new_lines(),
            lines,
        });
    }
    Ok(fd)
}

fn delta_kind(d: git2::Delta) -> ChangeKind {
    match d {
        git2::Delta::Added => ChangeKind::Added,
        git2::Delta::Deleted => ChangeKind::Deleted,
        git2::Delta::Renamed => ChangeKind::Renamed,
        git2::Delta::Copied => ChangeKind::Copied,
        git2::Delta::Typechange => ChangeKind::Typechange,
        git2::Delta::Untracked => ChangeKind::Untracked,
        git2::Delta::Conflicted => ChangeKind::Conflicted,
        _ => ChangeKind::Modified,
    }
}

/// Lists changed files of a diff with line statistics.
pub fn diff_files(diff: &mut Diff, with_stats: bool) -> Result<Vec<FileChange>> {
    let mut fo = DiffFindOptions::new();
    fo.renames(true).copies(false);
    diff.find_similar(Some(&mut fo))?;
    let n = diff.deltas().len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let d = diff.get_delta(i).unwrap();
        let path = d
            .new_file()
            .path()
            .or(d.old_file().path())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let kind = delta_kind(d.status());
        let old_path = if kind == ChangeKind::Renamed || kind == ChangeKind::Copied {
            d.old_file().path().map(|p| p.to_string_lossy().replace('\\', "/"))
        } else {
            None
        };
        let (mut additions, mut deletions) = (0, 0);
        if with_stats && n <= 3000 {
            if let Ok(Some(p)) = Patch::from_diff(diff, i) {
                if let Ok((_, a, dl)) = p.line_stats() {
                    additions = a;
                    deletions = dl;
                }
            }
        }
        out.push(FileChange { path, old_path, kind, additions, deletions });
    }
    Ok(out)
}

pub fn commit_details(repo: &Repository, oid: Oid) -> Result<CommitDetails> {
    let c = repo.find_commit(oid)?;
    let new = c.tree()?;
    let old = c.parent(0).ok().and_then(|p| p.tree().ok());
    let mut opts = DiffOptions::new();
    opts.ignore_submodules(false);
    let mut diff = repo.diff_tree_to_tree(old.as_ref(), Some(&new), Some(&mut opts))?;
    let files = diff_files(&mut diff, true)?;
    let msg = String::from_utf8_lossy(c.message_bytes()).to_string();
    let mut it = msg.splitn(2, '\n');
    let summary = it.next().unwrap_or_default().trim_end().to_string();
    let body = it.next().unwrap_or_default().trim().to_string();
    let a = c.author();
    let cm = c.committer();
    let signature = repo.extract_signature(&oid, None).ok().map(|(s, _)| String::from_utf8_lossy(&s).to_string()).filter(|s| !s.trim().is_empty());
    Ok(CommitDetails {
        oid,
        parents: c.parent_ids().collect(),
        summary,
        body,
        author: String::from_utf8_lossy(a.name_bytes()).into(),
        author_email: String::from_utf8_lossy(a.email_bytes()).into(),
        author_time: a.when().seconds(),
        author_offset: a.when().offset_minutes(),
        committer: String::from_utf8_lossy(cm.name_bytes()).into(),
        committer_email: String::from_utf8_lossy(cm.email_bytes()).into(),
        committer_time: cm.when().seconds(),
        committer_offset: cm.when().offset_minutes(),
        files,
        signature,
    })
}

/// All file paths of the tree of a commit.
pub fn tree_files(repo: &Repository, oid: Oid) -> Result<Vec<String>> {
    let tree = repo.find_commit(oid)?.tree()?;
    let mut out = Vec::new();
    tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob) || entry.kind() == Some(git2::ObjectType::Commit) {
            out.push(format!("{root}{}", String::from_utf8_lossy(entry.name_bytes())));
        }
        git2::TreeWalkResult::Ok
    })?;
    Ok(out)
}

pub fn compare_commits(repo: &Repository, a: Oid, b: Oid) -> Result<Vec<FileChange>> {
    let old = commit_tree(repo, a)?;
    let new = commit_tree(repo, b)?;
    let mut diff = repo.diff_tree_to_tree(Some(&old), Some(&new), None)?;
    diff_files(&mut diff, true)
}

/// Returns the content of a file at a commit (or the working copy when `oid` is None).
pub fn file_at(repo: &Repository, oid: Option<Oid>, path: &str) -> Result<Vec<u8>> {
    match oid {
        Some(o) => {
            let tree = commit_tree(repo, o)?;
            let entry = tree.get_path(std::path::Path::new(path))?;
            let blob = repo.find_blob(entry.id())?;
            Ok(blob.content().to_vec())
        }
        None => {
            let wd = repo.workdir().ok_or_else(|| anyhow!("bare repository"))?;
            Ok(std::fs::read(wd.join(path))?)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchMode {
    /// stage selected lines (unstaged diff -> index)
    Stage,
    /// unstage selected lines (staged diff -> index, reversed)
    Unstage,
    /// discard selected lines (unstaged diff -> workdir, reversed)
    Discard,
}

/// Builds a single-hunk unified patch containing only the selected lines.
/// `selected == None` means the whole hunk.
pub fn build_partial_patch(path: &str, hunk: &Hunk, selected: Option<&HashSet<usize>>, mode: PatchMode) -> Option<String> {
    let reverse = mode != PatchMode::Stage;
    let is_sel = |i: usize| selected.map(|s| s.contains(&i)).unwrap_or(true);
    let mut body = String::new();
    let (mut old_n, mut new_n) = (0u32, 0u32);
    let mut changed = false;
    let mut last_emitted = false;
    for (i, l) in hunk.lines.iter().enumerate() {
        let emit = |body: &mut String, prefix: char| {
            body.push(prefix);
            body.push_str(&l.content);
            body.push('\n');
        };
        match l.kind {
            LineKind::Context => {
                emit(&mut body, ' ');
                old_n += 1;
                new_n += 1;
                last_emitted = true;
            }
            LineKind::NoNewline => {
                if last_emitted {
                    body.push_str("\\ No newline at end of file\n");
                }
            }
            LineKind::Add => {
                let sel = is_sel(i);
                if !reverse {
                    if sel {
                        emit(&mut body, '+');
                        new_n += 1;
                        changed = true;
                        last_emitted = true;
                    } else {
                        last_emitted = false;
                    }
                } else if sel {
                    emit(&mut body, '-');
                    old_n += 1;
                    changed = true;
                    last_emitted = true;
                } else {
                    emit(&mut body, ' ');
                    old_n += 1;
                    new_n += 1;
                    last_emitted = true;
                }
            }
            LineKind::Del => {
                let sel = is_sel(i);
                if !reverse {
                    if sel {
                        emit(&mut body, '-');
                        old_n += 1;
                        changed = true;
                    } else {
                        emit(&mut body, ' ');
                        old_n += 1;
                        new_n += 1;
                    }
                    last_emitted = true;
                } else if sel {
                    emit(&mut body, '+');
                    new_n += 1;
                    changed = true;
                    last_emitted = true;
                } else {
                    last_emitted = false;
                }
            }
        }
    }
    if !changed {
        return None;
    }
    // position of the preimage in the target file (0-based)
    let pos = if !reverse {
        if hunk.old_lines == 0 { hunk.old_start } else { hunk.old_start.saturating_sub(1) }
    } else if hunk.new_lines == 0 {
        hunk.new_start
    } else {
        hunk.new_start.saturating_sub(1)
    };
    let new_file = old_n == 0 && pos == 0 && !reverse && hunk.old_start == 0;
    let old_start = if old_n == 0 { pos } else { pos + 1 };
    let new_start = pos + 1;
    let mut patch = String::new();
    patch.push_str(&format!("diff --git a/{path} b/{path}\n"));
    if new_file {
        patch.push_str("new file mode 100644\n");
        patch.push_str("--- /dev/null\n");
    } else {
        patch.push_str(&format!("--- a/{path}\n"));
    }
    patch.push_str(&format!("+++ b/{path}\n"));
    patch.push_str(&format!("@@ -{old_start},{old_n} +{new_start},{new_n} @@\n"));
    patch.push_str(&body);
    Some(patch)
}

pub fn apply_partial(repo: &Repository, path: &str, hunk: &Hunk, selected: Option<&HashSet<usize>>, mode: PatchMode) -> Result<()> {
    let patch = build_partial_patch(path, hunk, selected, mode).ok_or_else(|| anyhow!("Nothing selected"))?;
    let diff = Diff::from_buffer(patch.as_bytes())?;
    let loc = match mode {
        PatchMode::Stage | PatchMode::Unstage => git2::ApplyLocation::Index,
        PatchMode::Discard => git2::ApplyLocation::WorkDir,
    };
    repo.apply(&diff, loc, None)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk() -> Hunk {
        Hunk {
            header: String::new(),
            old_start: 1,
            old_lines: 3,
            new_start: 1,
            new_lines: 3,
            lines: vec![
                DiffLine { kind: LineKind::Context, old_no: Some(1), new_no: Some(1), content: "a".into() },
                DiffLine { kind: LineKind::Del, old_no: Some(2), new_no: None, content: "b".into() },
                DiffLine { kind: LineKind::Add, old_no: None, new_no: Some(2), content: "B".into() },
                DiffLine { kind: LineKind::Context, old_no: Some(3), new_no: Some(3), content: "c".into() },
            ],
        }
    }

    #[test]
    fn stage_only_addition() {
        let sel: HashSet<usize> = [2].into_iter().collect();
        let p = build_partial_patch("f.txt", &hunk(), Some(&sel), PatchMode::Stage).unwrap();
        assert!(p.contains("@@ -1,3 +1,4 @@"));
        assert!(p.contains("\n b\n+B\n"));
    }

    #[test]
    fn unstage_only_deletion() {
        let sel: HashSet<usize> = [1].into_iter().collect();
        let p = build_partial_patch("f.txt", &hunk(), Some(&sel), PatchMode::Unstage).unwrap();
        // reverse: deletion re-added, unselected addition kept as context
        assert!(p.contains("@@ -1,3 +1,4 @@"));
        assert!(p.contains("+b\n B\n"));
    }

    #[test]
    fn real_apply_roundtrip() {
        let dir = std::env::temp_dir().join(format!("fg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Repository::init(&dir).unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("user.name", "t").unwrap();
        cfg.set_str("user.email", "t@t").unwrap();
        cfg.set_str("core.autocrlf", "false").unwrap();
        std::fs::write(dir.join("f.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
        super::super::status::stage_all(&repo).unwrap();
        super::super::ops::commit(&repo, "init", false, None, None).unwrap();
        std::fs::write(dir.join("f.txt"), "1\nX\n3\n4\n5\n6\n7\n8\nY\n10\n").unwrap();
        let fd = file_diff(&repo, &DiffSource::Unstaged, "f.txt", None, 1).unwrap();
        assert_eq!(fd.hunks.len(), 2);
        // stage only the second hunk
        apply_partial(&repo, "f.txt", &fd.hunks[1], None, PatchMode::Stage).unwrap();
        let staged = file_diff(&repo, &DiffSource::Staged, "f.txt", None, 1).unwrap();
        assert_eq!(staged.hunks.len(), 1);
        assert!(staged.hunks[0].lines.iter().any(|l| l.content == "Y"));
        // unstage it again
        apply_partial(&repo, "f.txt", &staged.hunks[0], None, PatchMode::Unstage).unwrap();
        let staged = file_diff(&repo, &DiffSource::Staged, "f.txt", None, 1).unwrap();
        assert!(staged.hunks.is_empty());
        // discard first hunk from workdir
        let fd = file_diff(&repo, &DiffSource::Unstaged, "f.txt", None, 1).unwrap();
        apply_partial(&repo, "f.txt", &fd.hunks[0], None, PatchMode::Discard).unwrap();
        let content = std::fs::read_to_string(dir.join("f.txt")).unwrap();
        assert_eq!(content, "1\n2\n3\n4\n5\n6\n7\n8\nY\n10\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
