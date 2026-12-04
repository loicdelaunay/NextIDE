//! Persistent code index backed by SQLite: file names, C# declarations and a trigram
//! full-text index of every text file. Re-indexing is incremental (mtime + size), so
//! reopening a large solution costs a directory walk and nothing else.

use super::db::Database;
use super::paths::is_ignored_dir;
use super::syntax::{self, Symbol, SymbolKind};
use super::{Res, err};
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_INDEXED_SIZE: u64 = 2 * 1024 * 1024;

const TEXT_EXTENSIONS: &[&str] = &[
    "cs", "csx", "razor", "cshtml", "xaml", "axaml", "csproj", "fsproj", "vbproj", "props", "targets", "sln", "slnx", "json", "xml",
    "config", "resx", "md", "txt", "yml", "yaml", "css", "scss", "js", "ts", "html", "htm", "sql", "editorconfig", "gitignore", "http", "rest",
    "proto", "sh", "ps1", "cmd", "bat", "fs", "vb", "toml", "ini", "env", "plist", "manifest", "svg", "jsonc", "rs", "go", "mod", "sum",
    "mjs", "cjs", "jsx", "mts", "cts", "tsx", "vue", "svelte", "c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx", "ipp", "inl", "ixx",
    "cppm", "cmake", "py", "lock", "vcxproj", "filters", "gradle", "kt", "java", "swift", "less",
];

pub fn is_text_file(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(extension) => TEXT_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()),
        None => matches!(
            path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
            "Dockerfile" | "Makefile" | "LICENSE" | "README" | ".editorconfig" | ".gitignore" | ".gitattributes" | ".clang-format" | ".clangd"
                | ".npmrc" | ".nvmrc" | ".prettierrc" | ".eslintrc" | ".babelrc" | "CMakeLists.txt" | "go.work"
        ),
    }
}

/// Every file under `root`, skipping build output and tool folders.
pub fn source_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !is_ignored_dir(&entry.file_name().to_string_lossy()) {
                    pending.push(entry.path());
                }
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileHit {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SymbolHit {
    pub name: String,
    pub kind: SymbolKind,
    pub container: String,
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextHit {
    pub path: PathBuf,
    /// 1-based line; `column` is a 0-based char offset in the line, `length` in chars.
    pub line: usize,
    pub column: usize,
    pub length: usize,
    pub text: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TextSearchOptions {
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct IndexStats {
    pub files: usize,
    pub symbols: usize,
    pub updated: usize,
    pub removed: usize,
    pub seconds: f32,
}

struct Prepared {
    path: String,
    mtime: i64,
    size: i64,
    content: Option<String>,
    symbols: Vec<Symbol>,
}

fn prepare(path: &Path, mtime: i64, size: u64) -> Prepared {
    let mut prepared = Prepared { path: path.to_string_lossy().to_string(), mtime, size: size as i64, content: None, symbols: vec![] };
    if size > MAX_INDEXED_SIZE || !is_text_file(path) {
        return prepared;
    }
    let Ok(bytes) = std::fs::read(path) else { return prepared };
    let content = String::from_utf8_lossy(&bytes).into_owned();
    prepared.symbols = syntax::extract_symbols(syntax::Language::from_path(path), &content);
    prepared.content = Some(content);
    prepared
}

fn file_stamp(path: &Path) -> Option<(i64, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let mtime = metadata.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i64;
    Some((mtime, metadata.len()))
}

#[derive(Clone)]
pub struct CodeIndex {
    db: Database,
}

impl CodeIndex {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// Brings the index of `root` up to date with the file system.
    pub fn update(&self, root: &Path, cancel: &AtomicBool, progress: &dyn Fn(usize, usize)) -> Res<IndexStats> {
        let started = std::time::Instant::now();
        let root_text = root.to_string_lossy().to_string();

        let known: HashMap<String, (i64, i64, i64)> = {
            let reader = self.db.reader();
            let mut statement = reader.prepare("SELECT id, path, mtime, size FROM files WHERE root = ?1").map_err(err)?;
            let rows = statement
                .query_map([&root_text], |r| Ok((r.get::<_, String>(1)?, (r.get::<_, i64>(0)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))))
                .map_err(err)?;
            rows.flatten().collect()
        };

        let on_disk: Vec<(PathBuf, i64, u64)> =
            source_files(root).into_iter().filter_map(|path| file_stamp(&path).map(|(mtime, size)| (path, mtime, size))).collect();
        let present: HashSet<String> = on_disk.iter().map(|f| f.0.to_string_lossy().to_string()).collect();
        let removed: Vec<i64> = known.iter().filter(|(path, _)| !present.contains(*path)).map(|(_, v)| v.0).collect();
        let changed: Vec<&(PathBuf, i64, u64)> = on_disk
            .iter()
            .filter(|(path, mtime, size)| match known.get(&*path.to_string_lossy()) {
                Some((_, known_mtime, known_size)) => known_mtime != mtime || *known_size != *size as i64,
                None => true,
            })
            .collect();

        // Read and parse on all cores, outside the write lock; commit in batches.
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
        let mut done = 0;
        for batch in changed.chunks(256) {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            let chunk_size = batch.len().div_ceil(workers).max(1);
            let prepared: Vec<Prepared> = std::thread::scope(|scope| {
                let handles: Vec<_> = batch
                    .chunks(chunk_size)
                    .map(|chunk| scope.spawn(move || chunk.iter().map(|(path, mtime, size)| prepare(path, *mtime, *size)).collect::<Vec<_>>()))
                    .collect();
                handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
            });

            let mut writer = self.db.writer();
            let tx = writer.transaction().map_err(err)?;
            for entry in &prepared {
                let existing = known.get(&entry.path).map(|v| v.0);
                upsert(&tx, &root_text, entry, existing)?;
            }
            tx.commit().map_err(err)?;
            done += batch.len();
            progress(done, changed.len());
        }

        if !removed.is_empty() {
            let mut writer = self.db.writer();
            let tx = writer.transaction().map_err(err)?;
            for id in &removed {
                delete(&tx, *id)?;
            }
            tx.commit().map_err(err)?;
        }

        let reader = self.db.reader();
        let (files, symbols): (i64, i64) = reader
            .query_row(
                "SELECT (SELECT COUNT(*) FROM files WHERE root = ?1),
                        (SELECT COUNT(*) FROM symbols s JOIN files f ON f.id = s.file_id WHERE f.root = ?1)",
                [&root_text],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(err)?;
        Ok(IndexStats { files: files as usize, symbols: symbols as usize, updated: changed.len(), removed: removed.len(), seconds: started.elapsed().as_secs_f32() })
    }

    /// Re-indexes a single file (called after a save, a creation or a deletion).
    pub fn update_file(&self, root: &Path, path: &Path) -> Res<()> {
        let root_text = root.to_string_lossy().to_string();
        let path_text = path.to_string_lossy().to_string();
        let prepared = file_stamp(path).filter(|_| path.is_file()).map(|(mtime, size)| prepare(path, mtime, size));
        let mut writer = self.db.writer();
        let tx = writer.transaction().map_err(err)?;
        let existing: Option<i64> = tx.query_row("SELECT id FROM files WHERE root = ?1 AND path = ?2", params![root_text, path_text], |r| r.get(0)).ok();
        match (prepared, existing) {
            (Some(entry), existing) => upsert(&tx, &root_text, &entry, existing)?,
            (None, Some(id)) => delete(&tx, id)?,
            (None, None) => {}
        }
        tx.commit().map_err(err)
    }

    /// File-name search. "usrsvc" matches "UserService.cs": every character in order.
    /// File-name search with fuzzy ranking (see [`match_score`]). A query containing `/` also
    /// filters on the folder: `Services/card` finds `Services/Game/CardController.cs`.
    pub fn search_files(&self, root: &Path, query: &str, limit: usize) -> Vec<FileHit> {
        let query = query.trim().replace('\\', "/");
        let (folder, name) = match query.rsplit_once('/') {
            Some((folder, name)) => (Some(folder.trim_matches('/').to_lowercase()), name.to_string()),
            None => (None, query.clone()),
        };
        let name: String = name.chars().filter(|c| !c.is_whitespace()).collect();
        if name.is_empty() && folder.is_none() {
            return vec![];
        }
        let reader = self.db.reader();
        let Ok(mut statement) = reader.prepare(r"SELECT path, name FROM files WHERE root = ?1 AND name LIKE ?2 ESCAPE '\' LIMIT 5000") else {
            return vec![];
        };
        let candidates: Vec<FileHit> = statement
            .query_map(params![root.to_string_lossy(), subsequence(&name)], |r| Ok(FileHit { path: PathBuf::from(r.get::<_, String>(0)?), name: r.get(1)? }))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        let mut scored: Vec<(i32, FileHit)> = candidates
            .into_iter()
            .filter(|hit| match &folder {
                Some(folder) => hit.path.parent().map(|p| p.to_string_lossy().replace('\\', "/").to_lowercase().contains(folder.as_str())).unwrap_or(false),
                None => true,
            })
            .filter_map(|hit| {
                let stem = hit.name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(&hit.name);
                let score = match_score(&name, stem).max(match_score(&name, &hit.name))?;
                Some((score, hit))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.len().cmp(&b.1.name.len())).then_with(|| a.1.path.cmp(&b.1.path)));
        scored.into_iter().take(limit).map(|(_, hit)| hit).collect()
    }

    /// Declaration search with fuzzy ranking. `Type.member` restricts members to a type:
    /// `Greeter.gr` finds `Greeter.Greet`, `Greeter.` lists every member of `Greeter`.
    pub fn search_symbols(&self, root: &Path, query: &str, limit: usize) -> Vec<SymbolHit> {
        let query = query.trim();
        let (container, name) = match query.rsplit_once('.') {
            Some((container, name)) if !container.trim().is_empty() => (Some(container.trim().to_string()), name.to_string()),
            _ => (None, query.trim_start_matches('.').to_string()),
        };
        let name: String = name.chars().filter(|c| !c.is_whitespace()).collect();
        if name.is_empty() && container.is_none() {
            return vec![];
        }
        let reader = self.db.reader();
        let Ok(mut statement) = reader.prepare(
            r"SELECT s.name, s.kind, s.container, f.path, s.line, s.col
              FROM symbols s JOIN files f ON f.id = s.file_id
              WHERE f.root = ?1 AND s.name LIKE ?2 ESCAPE '\' AND s.container LIKE ?3 ESCAPE '\'
              LIMIT 5000",
        ) else {
            return vec![];
        };
        let container_pattern = container.as_deref().map(|c| format!("%{}%", escape_like(c))).unwrap_or_else(|| "%".into());
        let candidates: Vec<SymbolHit> = statement
            .query_map(params![root.to_string_lossy(), subsequence(&name), container_pattern], |r| {
                Ok(SymbolHit {
                    name: r.get(0)?,
                    kind: SymbolKind::from_u8(r.get::<_, i64>(1)? as u8),
                    container: r.get(2)?,
                    path: PathBuf::from(r.get::<_, String>(3)?),
                    line: r.get::<_, i64>(4)? as usize,
                    column: r.get::<_, i64>(5)? as usize,
                })
            })
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        let mut scored: Vec<(i32, SymbolHit)> = candidates.into_iter().filter_map(|hit| Some((match_score(&name, &hit.name)?, hit))).collect();
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.kind.is_type().cmp(&a.1.kind.is_type()))
                .then_with(|| a.1.name.len().cmp(&b.1.name.len()))
                .then_with(|| a.1.name.cmp(&b.1.name))
                .then_with(|| a.1.path.cmp(&b.1.path))
        });
        scored.into_iter().take(limit).map(|(_, hit)| hit).collect()
    }

    /// Find in files. The trigram index narrows the candidates to the files that contain
    /// the text; only those are read from disk to produce line-accurate hits.
    pub fn search_text(&self, root: &Path, query: &str, options: TextSearchOptions, limit: usize) -> Vec<TextHit> {
        if query.is_empty() {
            return vec![];
        }
        let matcher = if options.regex || options.whole_word {
            let mut pattern = if options.regex { query.to_string() } else { regex::escape(query) };
            if options.whole_word {
                pattern = format!(r"\b(?:{pattern})\b");
            }
            match regex::RegexBuilder::new(&pattern).case_insensitive(!options.match_case).build() {
                Ok(regex) => Some(regex),
                Err(_) => return vec![],
            }
        } else {
            None
        };

        let candidates: Vec<String> = {
            let reader = self.db.reader();
            let root_text = root.to_string_lossy().to_string();
            let use_index = !options.regex && query.chars().count() >= 3;
            let collect = |sql: &str, values: &[&dyn rusqlite::ToSql]| -> Vec<String> {
                reader.prepare(sql).and_then(|mut s| s.query_map(values, |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect())).unwrap_or_default()
            };
            if use_index {
                let phrase = format!("\"{}\"", query.replace('"', "\"\""));
                collect(
                    "SELECT f.path FROM content_fts c JOIN files f ON f.id = c.rowid WHERE content_fts MATCH ?1 AND f.root = ?2 ORDER BY f.path",
                    &[&phrase, &root_text],
                )
            } else {
                collect("SELECT path FROM files WHERE root = ?1 ORDER BY path", &[&root_text])
            }
        };

        let needle_lower = query.to_lowercase();
        let mut hits = Vec::new();
        for path in candidates {
            let path = PathBuf::from(path);
            if !is_text_file(&path) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let content = String::from_utf8_lossy(&bytes);
            for (index, line) in content.lines().enumerate() {
                let mut push = |byte_start: usize, byte_len: usize| {
                    hits.push(TextHit {
                        path: path.clone(),
                        line: index + 1,
                        column: line[..byte_start].chars().count(),
                        length: line[byte_start..byte_start + byte_len].chars().count(),
                        text: line.chars().take(400).collect(),
                    });
                };
                if let Some(regex) = &matcher {
                    for found in regex.find_iter(line).filter(|m| !m.is_empty()) {
                        push(found.start(), found.len());
                    }
                } else if options.match_case {
                    for (start, _) in line.match_indices(query) {
                        push(start, query.len());
                    }
                } else if line.is_ascii() && query.is_ascii() {
                    let lower = line.to_ascii_lowercase();
                    for (start, _) in lower.match_indices(&needle_lower) {
                        push(start, query.len());
                    }
                } else if let Ok(regex) = regex::RegexBuilder::new(&regex::escape(query)).case_insensitive(true).build() {
                    for found in regex.find_iter(line) {
                        push(found.start(), found.len());
                    }
                }
                if hits.len() >= limit {
                    hits.truncate(limit);
                    return hits;
                }
            }
        }
        hits
    }
}

fn upsert(tx: &rusqlite::Transaction, root: &str, entry: &Prepared, existing: Option<i64>) -> Res<()> {
    let id = match existing {
        Some(id) => {
            tx.prepare_cached("UPDATE files SET mtime = ?1, size = ?2 WHERE id = ?3").and_then(|mut s| s.execute(params![entry.mtime, entry.size, id])).map_err(err)?;
            tx.prepare_cached("DELETE FROM symbols WHERE file_id = ?1").and_then(|mut s| s.execute([id])).map_err(err)?;
            tx.prepare_cached("DELETE FROM content_fts WHERE rowid = ?1").and_then(|mut s| s.execute([id])).map_err(err)?;
            id
        }
        None => {
            let path = Path::new(&entry.path);
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            tx.prepare_cached("INSERT INTO files(root, path, name, ext, mtime, size) VALUES(?1, ?2, ?3, ?4, ?5, ?6)")
                .and_then(|mut s| s.execute(params![root, entry.path, name, extension, entry.mtime, entry.size]))
                .map_err(err)?;
            tx.last_insert_rowid()
        }
    };
    if let Some(content) = &entry.content {
        tx.prepare_cached("INSERT INTO content_fts(rowid, body) VALUES(?1, ?2)").and_then(|mut s| s.execute(params![id, content])).map_err(err)?;
    }
    let mut insert = tx.prepare_cached("INSERT INTO symbols(file_id, name, kind, container, line, col) VALUES(?1, ?2, ?3, ?4, ?5, ?6)").map_err(err)?;
    for symbol in &entry.symbols {
        insert.execute(params![id, symbol.name, symbol.kind as u8 as i64, symbol.container, symbol.line as i64, symbol.column as i64]).map_err(err)?;
    }
    Ok(())
}

fn delete(tx: &rusqlite::Transaction, id: i64) -> Res<()> {
    tx.execute("DELETE FROM content_fts WHERE rowid = ?1", [id]).map_err(err)?;
    tx.execute("DELETE FROM files WHERE id = ?1", [id]).map_err(err)?; // symbols cascade
    Ok(())
}

/// How well `query` matches `candidate` (higher is better), or `None` when it does not.
///
/// Exact name > prefix > camel humps (`US` → `UserService`, `CaCon` → `CardController`)
/// > substring > any subsequence (`usrsvc` → `UserService`). Case is ignored for matching;
/// shorter names win ties.
pub fn match_score(query: &str, candidate: &str) -> Option<i32> {
    let query_text = query;
    let query: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if query.is_empty() {
        return Some(0);
    }
    let chars: Vec<char> = candidate.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let length = chars.len() as i32;

    if lower == query {
        return Some(10_000 - length);
    }
    let mut prefix = None;
    if lower.starts_with(&query) {
        // Upper-case letters in the query are hump hints: "US" means User·Service more than "Users".
        let original: Vec<char> = query_text.chars().filter(|c| !c.is_whitespace()).collect();
        let ignores_hints = original.iter().zip(&chars).any(|(q, c)| q.is_uppercase() && !c.is_uppercase());
        if !ignores_hints {
            return Some(8_000 - length);
        }
        prefix = Some(5_500 - length);
    }
    let boundaries: Vec<usize> = (0..chars.len())
        .filter(|&i| {
            i == 0
                || (chars[i].is_uppercase() && !chars[i - 1].is_uppercase())
                // End of an acronym: the `C` of `IController`, the `P` of `HTTPParser`.
                || (chars[i].is_uppercase() && chars.get(i + 1).map(|c| c.is_lowercase()).unwrap_or(false))
                || (chars[i].is_alphanumeric() && !chars[i - 1].is_alphanumeric())
                || (chars[i].is_ascii_digit() && !chars[i - 1].is_ascii_digit())
        })
        .collect();
    let original: Vec<char> = query_text.chars().filter(|c| !c.is_whitespace()).collect();
    if query.len() <= 64 && original.len() == query.len() && humps(&lower, &boundaries, &query, &original, 0, 0) {
        return Some(6_000 - length);
    }
    if prefix.is_some() {
        return prefix;
    }
    if let Some(position) = lower.windows(query.len()).position(|w| w == query.as_slice()) {
        return Some(5_000 - position as i32 * 10 - length);
    }
    let mut next = 0;
    let mut gaps = 0;
    let mut last: Option<usize> = None;
    for (i, c) in lower.iter().enumerate() {
        if next < query.len() && *c == query[next] {
            if let Some(previous) = last {
                gaps += (i - previous - 1) as i32;
            }
            last = Some(i);
            next += 1;
        }
    }
    (next == query.len()).then(|| 2_000 - gaps * 5 - length)
}

/// Whether the query can be split into pieces that each start a word of the candidate. An
/// upper-case letter typed in the query must start a piece ("US" is two words, not "Us…").
fn humps(lower: &[char], boundaries: &[usize], query: &[char], original: &[char], at: usize, from: usize) -> bool {
    if at == query.len() {
        return true;
    }
    for b in from..boundaries.len() {
        let start = boundaries[b];
        let end = boundaries.get(b + 1).copied().unwrap_or(lower.len());
        let mut matched = 0;
        while at + matched < query.len() && start + matched < end && lower[start + matched] == query[at + matched] {
            matched += 1;
        }
        for take in (1..=matched).rev() {
            if original[at + 1..at + take].iter().any(|c| c.is_uppercase()) {
                continue;
            }
            if humps(lower, boundaries, query, original, at + take, b + 1) {
                return true;
            }
        }
    }
    false
}

fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn subsequence(query: &str) -> String {
    let mut pattern = String::from("%");
    for c in query.chars() {
        pattern.push_str(&escape_like(&c.to_string()));
        pattern.push('%');
    }
    pattern
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn fuzzy_matching_ranks_like_an_ide() {
        let rank = |query: &str, names: &[&'static str]| {
            let mut scored: Vec<(i32, &str)> = names.iter().filter_map(|n| Some((match_score(query, n)?, *n))).collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0));
            scored.into_iter().map(|(_, n)| n).collect::<Vec<_>>()
        };
        assert_eq!(rank("cardcontroller", &["CardControllerTests", "CardController", "BorderController"]), ["CardController", "CardControllerTests"]);
        assert_eq!(rank("controller", &["CardController", "ControllerBase", "IController"]), ["ControllerBase", "IController", "CardController"]);
        assert_eq!(rank("US", &["UnusedSetting", "UserService", "Users"]), ["UserService", "UnusedSetting", "Users"]);
        assert_eq!(rank("CaCon", &["CardController", "CacheConfig", "Cancel"]), ["CacheConfig", "CardController"]);
        assert_eq!(rank("usrsvc", &["UserService", "UserSettings"]), ["UserService"]);
        assert!(match_score("xyz", "CardController").is_none());
        assert!(match_score("card ctrl", "CardController").is_some()); // spaces are ignored
    }

    #[test]
    fn index_finds_files_symbols_and_text_and_updates_incrementally() {
        let dir = TempDir::new();
        let root = dir.0.join("src");
        let service = dir.file(
            "src/App/Services/UserService.cs",
            "namespace App.Services;\n\npublic class UserService\n{\n    private readonly int _retryCount = 3;\n    public string DisplayName { get; set; } = \"\";\n    public void RegisterUser(string name) { var local = \"needle_in_haystack\"; }\n    public enum Mode { Fast, Slow }\n}\n",
        );
        let settings = dir.file("src/App/appsettings.json", r#"{ "ConnectionStrings": { "Default": "Data Source=app.db" } }"#);
        dir.file("src/App/bin/Debug/Ignored.cs", "class Ignored { string s = \"needle_in_haystack\"; }");
        dir.file("src/App/obj/Generated.cs", "class Generated {}");

        let index = CodeIndex::new(Database::open(dir.0.join("nextide.db")).unwrap());
        let never = AtomicBool::new(false);
        let stats = index.update(&root, &never, &|_, _| {}).unwrap();
        assert_eq!((stats.files, stats.updated), (2, 2)); // bin/ and obj/ are skipped

        assert_eq!(index.search_files(&root, "usrsvc", 10)[0].name, "UserService.cs"); // subsequence match

        let symbols = index.search_symbols(&root, "User", 20);
        assert_eq!((symbols[0].name.as_str(), symbols[0].kind), ("UserService", SymbolKind::Class));
        let register = symbols.iter().find(|s| s.name == "RegisterUser").unwrap();
        assert_eq!((register.kind, register.container.as_str(), register.line), (SymbolKind::Method, "App.Services.UserService", 7));
        assert_eq!(index.search_symbols(&root, "Fast", 5)[0].container, "App.Services.UserService.Mode");
        assert_eq!(index.search_symbols(&root, "_retry", 5)[0].kind, SymbolKind::Field);
        // `Type.member` narrows to one type; `Type.` lists its members.
        assert_eq!(index.search_symbols(&root, "UserService.reg", 5)[0].name, "RegisterUser");
        assert!(index.search_symbols(&root, "UserService.", 50).iter().any(|s| s.name == "DisplayName"));
        assert!(index.search_symbols(&root, "Mode.reg", 5).is_empty());
        // Folder-qualified file search.
        assert_eq!(index.search_files(&root, "services/usersvc", 5)[0].name, "UserService.cs");
        assert!(index.search_files(&root, "nothing/usersvc", 5).is_empty());

        let plain = TextSearchOptions::default();
        let hits = index.search_text(&root, "NEEDLE_in_haystack", plain, 100);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].path.as_path(), hits[0].line, hits[0].length), (service.as_path(), 7, 18));
        assert_eq!(&hits[0].text[hits[0].column..hits[0].column + 6], "needle");
        assert!(index.search_text(&root, "NEEDLE_in_haystack", TextSearchOptions { match_case: true, ..plain }, 100).is_empty());
        assert_eq!(index.search_text(&root, "Data Source", plain, 100).len(), 1);
        assert_eq!(index.search_text(&root, r"Regist\w+User", TextSearchOptions { regex: true, ..plain }, 100).len(), 1);
        assert!(index.search_text(&root, "Register", TextSearchOptions { whole_word: true, ..plain }, 100).is_empty());
        // Queries shorter than a trigram fall back to scanning every indexed file.
        assert_eq!(index.search_text(&root, "ss", plain, 100).iter().filter(|h| h.path == service).count(), 1);

        // Nothing changed → nothing re-indexed.
        assert_eq!(index.update(&root, &never, &|_, _| {}).unwrap().updated, 0);

        // Edit one file, delete the other.
        std::fs::write(&service, "namespace App.Services; public record Customer(string Name);").unwrap();
        std::fs::remove_file(&settings).unwrap();
        let second = index.update(&root, &never, &|_, _| {}).unwrap();
        assert_eq!((second.files, second.updated, second.removed), (1, 1, 1));
        assert!(index.search_symbols(&root, "UserService", 5).is_empty());
        assert_eq!(index.search_symbols(&root, "Customer", 5)[0].kind, SymbolKind::Record);
        assert!(index.search_text(&root, "needle_in_haystack", plain, 100).is_empty());
        assert!(index.search_text(&root, "Data Source", plain, 100).is_empty());

        // Single-file refresh after a save.
        let added = dir.file("src/App/Order.cs", "class Order { }");
        index.update_file(&root, &added).unwrap();
        assert_eq!(index.search_symbols(&root, "Order", 5).len(), 1);
        std::fs::remove_file(&added).unwrap();
        index.update_file(&root, &added).unwrap();
        assert!(index.search_symbols(&root, "Order", 5).is_empty());
    }
}
