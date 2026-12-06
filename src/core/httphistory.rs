//! The persisted history of the HTTP Client: every request sent, with its response (body cut
//! at a few MB), per solution. One JSON file per exchange under `workspace/http-history`,
//! an index in the database for listing and filtering without reading the files.

use super::db::Database;
use super::httpfile::{HttpResponse, ResolvedRequest};
use super::httpscript::{ScriptOutput, ScriptTest};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bodies longer than this are cut in the history.
pub const MAX_BODY: usize = 2 * 1024 * 1024;
/// Default size of a solution's history on disk.
pub const DEFAULT_CAP_MB: u64 = 200;

const TABLE: &str = "CREATE TABLE IF NOT EXISTS http_history(
    id INTEGER PRIMARY KEY,
    solution TEXT NOT NULL,
    time INTEGER NOT NULL,
    title TEXT NOT NULL,
    method TEXT NOT NULL,
    url TEXT NOT NULL,
    host TEXT NOT NULL,
    status TEXT NOT NULL,
    success INTEGER NOT NULL,
    passed INTEGER NOT NULL,
    millis INTEGER NOT NULL,
    size INTEGER NOT NULL,
    file TEXT NOT NULL,
    line INTEGER NOT NULL,
    bytes INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS http_history_solution ON http_history(solution, time);";

/// A line of the history list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: i64,
    /// Unix milliseconds.
    pub time: i64,
    pub title: String,
    pub method: String,
    pub url: String,
    pub host: String,
    /// "200 OK", a gRPC status, or "Failed" when no response came.
    pub status: String,
    pub success: bool,
    /// Successful and every test passed.
    pub passed: bool,
    pub millis: i64,
    pub size: i64,
    pub file: String,
    pub line: usize,
}

/// Everything kept of an exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub title: String,
    pub file: String,
    pub line: usize,
    pub time: i64,
    pub method: String,
    pub url: String,
    pub request_headers: Vec<(String, String)>,
    pub request_body: String,
    pub status: String,
    pub success: bool,
    pub protocol: String,
    pub millis: i64,
    pub size: i64,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// The body was longer than `MAX_BODY`.
    pub cut: bool,
    pub error: Option<String>,
    pub tests: Vec<(String, bool, String)>,
    pub logs: Vec<String>,
    pub script_error: Option<String>,
}

impl Record {
    pub fn new(title: &str, file: &Path, line: usize, time: i64, request: Option<&ResolvedRequest>, result: &Result<HttpResponse, String>, script: &ScriptOutput) -> Self {
        let mut record = Record {
            title: title.to_string(),
            file: file.to_string_lossy().to_string(),
            line,
            time,
            tests: script.tests.iter().map(|t| (t.name.clone(), t.passed, t.message.clone())).collect(),
            logs: script.logs.clone(),
            script_error: script.error.clone(),
            ..Default::default()
        };
        if let Some(request) = request {
            record.method = request.method.clone();
            record.url = request.url.clone();
            record.request_headers = request.headers.clone();
            record.request_body = cut(&request.body).0;
        }
        match result {
            Ok(response) => {
                record.status = response.status.clone();
                record.success = response.success;
                record.protocol = response.protocol.clone();
                record.millis = response.millis as i64;
                record.size = response.size as i64;
                record.headers = response.headers.clone();
                (record.body, record.cut) = cut(&response.body);
            }
            Err(error) => {
                record.status = "Failed".into();
                record.error = Some(error.clone());
            }
        }
        record
    }

    pub fn passed(&self) -> bool {
        self.success && self.error.is_none() && self.script_error.is_none() && self.tests.iter().all(|t| t.1)
    }

    pub fn host(&self) -> String {
        host_of(&self.url)
    }

    /// Back to what the HTTP Client shows.
    pub fn response(&self) -> Result<HttpResponse, String> {
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(HttpResponse {
                status: self.status.clone(),
                success: self.success,
                protocol: self.protocol.clone(),
                headers: self.headers.clone(),
                body: self.body.clone(),
                millis: self.millis.max(0) as u128,
                size: self.size.max(0) as usize,
                binary: None,
            }),
        }
    }

    pub fn request(&self) -> ResolvedRequest {
        ResolvedRequest { method: self.method.clone(), url: self.url.clone(), headers: self.request_headers.clone(), body: self.request_body.clone(), bytes: None }
    }

    pub fn script(&self) -> ScriptOutput {
        ScriptOutput {
            tests: self.tests.iter().map(|(name, passed, message)| ScriptTest { name: name.clone(), passed: *passed, message: message.clone() }).collect(),
            logs: self.logs.clone(),
            error: self.script_error.clone(),
            ..Default::default()
        }
    }
}

fn cut(text: &str) -> (String, bool) {
    if text.len() <= MAX_BODY {
        return (text.to_string(), false);
    }
    let end = (0..=MAX_BODY).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    (text[..end].to_string(), true)
}

pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or("").to_string()
}

/// Where the records of a solution go.
pub fn folder(root: &Path, solution: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    solution.hash(&mut hasher);
    root.join("http-history").join(format!("{:016x}", hasher.finish()))
}

fn record_path(dir: &Path, id: i64) -> PathBuf {
    dir.join(format!("{id}.json"))
}

fn ensure_table(db: &Database) {
    let _ = db.writer().execute_batch(TABLE);
}

/// Stores an exchange; returns its id. Older entries go when the history is over `cap_mb`.
pub fn add(db: &Database, root: &Path, solution: &str, record: &Record, cap_mb: u64) -> Result<i64, String> {
    ensure_table(db);
    let json = serde_json::to_string(record).map_err(|e| e.to_string())?;
    let id = {
        let writer = db.writer();
        writer
            .execute(
                "INSERT INTO http_history(solution, time, title, method, url, host, status, success, passed, millis, size, file, line, bytes) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                rusqlite::params![solution, record.time, record.title, record.method, record.url, record.host(), record.status, record.success, record.passed(), record.millis, record.size, record.file, record.line as i64, json.len() as i64],
            )
            .map_err(|e| e.to_string())?;
        writer.last_insert_rowid()
    };
    let dir = folder(root, solution);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(record_path(&dir, id), json).map_err(|e| e.to_string())?;
    enforce_cap(db, root, solution, cap_mb);
    Ok(id)
}

/// The newest `limit` rows of a solution.
pub fn list(db: &Database, solution: &str, limit: usize) -> Vec<Row> {
    ensure_table(db);
    let reader = db.reader();
    let Ok(mut statement) = reader.prepare("SELECT id, time, title, method, url, host, status, success, passed, millis, size, file, line FROM http_history WHERE solution = ?1 ORDER BY time DESC, id DESC LIMIT ?2") else { return vec![] };
    let rows = statement.query_map(rusqlite::params![solution, limit as i64], |r| {
        Ok(Row {
            id: r.get(0)?,
            time: r.get(1)?,
            title: r.get(2)?,
            method: r.get(3)?,
            url: r.get(4)?,
            host: r.get(5)?,
            status: r.get(6)?,
            success: r.get(7)?,
            passed: r.get(8)?,
            millis: r.get(9)?,
            size: r.get(10)?,
            file: r.get(11)?,
            line: r.get::<_, i64>(12)?.max(0) as usize,
        })
    });
    rows.map(|rows| rows.flatten().collect()).unwrap_or_default()
}

pub fn load(root: &Path, solution: &str, id: i64) -> Option<Record> {
    let text = std::fs::read_to_string(record_path(&folder(root, solution), id)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn remove(db: &Database, root: &Path, solution: &str, id: i64) {
    ensure_table(db);
    let _ = db.writer().execute("DELETE FROM http_history WHERE id = ?1 AND solution = ?2", rusqlite::params![id, solution]);
    let _ = std::fs::remove_file(record_path(&folder(root, solution), id));
}

pub fn clear(db: &Database, root: &Path, solution: &str) {
    ensure_table(db);
    let _ = db.writer().execute("DELETE FROM http_history WHERE solution = ?1", rusqlite::params![solution]);
    let _ = std::fs::remove_dir_all(folder(root, solution));
}

/// Removes the oldest entries while the solution's history takes more than `cap_mb`.
pub fn enforce_cap(db: &Database, root: &Path, solution: &str, cap_mb: u64) {
    let cap = cap_mb.max(1) as i64 * 1024 * 1024;
    let sizes: Vec<(i64, i64)> = {
        let reader = db.reader();
        let Ok(mut statement) = reader.prepare("SELECT id, bytes FROM http_history WHERE solution = ?1 ORDER BY time DESC, id DESC") else { return };
        statement.query_map(rusqlite::params![solution], |r| Ok((r.get(0)?, r.get(1)?))).map(|rows| rows.flatten().collect()).unwrap_or_default()
    };
    let mut total = 0;
    for (id, bytes) in sizes {
        total += bytes;
        if total > cap {
            remove(db, root, solution, id);
        }
    }
}

/// Filters of the history list: free text (title, address), method, status class, host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    pub method: Option<String>,
    /// '2', '3', '4', '5' (status classes), 'f' (failed: no response or a failed test).
    pub status: Option<char>,
    pub host: Option<String>,
}

impl Filter {
    pub fn matches(&self, row: &Row) -> bool {
        let text = self.text.to_lowercase();
        let text_ok = text.is_empty() || text.split_whitespace().all(|w| row.title.to_lowercase().contains(w) || row.url.to_lowercase().contains(w) || row.status.to_lowercase().contains(w));
        let method_ok = self.method.as_ref().is_none_or(|m| m.eq_ignore_ascii_case(&row.method));
        let host_ok = self.host.as_ref().is_none_or(|h| *h == row.host);
        let status_ok = match self.status {
            None => true,
            Some('f') => !row.passed,
            Some(class) => row.status.starts_with(class),
        };
        text_ok && method_ok && host_ok && status_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_lists_and_caps() {
        let dir = std::env::temp_dir().join(format!("nextide-httphistory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Database::open(dir.join("test.db")).unwrap();
        let request = ResolvedRequest { method: "GET".into(), url: "http://localhost:5000/items?x=1".into(), headers: vec![("Accept".into(), "*/*".into())], body: String::new(), bytes: None };
        let ok = HttpResponse { status: "200 OK".into(), success: true, protocol: "HTTP/1.1".into(), headers: vec![("A".into(), "b".into())], body: "x".repeat(MAX_BODY + 10), millis: 12, size: MAX_BODY + 10, binary: None };
        let mut script = ScriptOutput::default();
        script.tests.push(ScriptTest { name: "status".into(), passed: false, message: "no".into() });
        let record = Record::new("List", Path::new("/s/api.http"), 3, 1000, Some(&request), &Ok(ok), &script);
        assert!(record.cut && record.body.len() == MAX_BODY && !record.passed());
        let first = add(&db, &dir, "/s/S.sln", &record, 100).unwrap();
        let failed = Record::new("Down", Path::new("/s/api.http"), 9, 2000, None, &Err("refused".into()), &ScriptOutput::default());
        let second = add(&db, &dir, "/s/S.sln", &failed, 100).unwrap();
        add(&db, &dir, "/other.sln", &failed, 100).unwrap();
        let rows = list(&db, "/s/S.sln", 50);
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [second, first]);
        assert_eq!((rows[1].host.as_str(), rows[1].status.as_str(), rows[1].passed, rows[0].status.as_str()), ("localhost:5000", "200 OK", false, "Failed"));
        let loaded = load(&dir, "/s/S.sln", first).unwrap();
        assert_eq!(loaded.request(), request);
        assert_eq!(loaded.script().tests.len(), 1);
        assert_eq!(load(&dir, "/s/S.sln", second).unwrap().response(), Err("refused".to_string()));

        let mut filter = Filter { text: "items".into(), ..Default::default() };
        assert_eq!(rows.iter().filter(|r| filter.matches(r)).count(), 1);
        filter = Filter { status: Some('f'), ..Default::default() };
        assert_eq!(rows.iter().filter(|r| filter.matches(r)).count(), 2);
        filter = Filter { status: Some('2'), method: Some("get".into()), host: Some("localhost:5000".into()), ..Default::default() };
        assert_eq!(rows.iter().filter(|r| filter.matches(r)).count(), 1);

        // A 1 MB cap keeps only the newest entry that fits.
        enforce_cap(&db, &dir, "/s/S.sln", 1);
        assert_eq!(list(&db, "/s/S.sln", 50).iter().map(|r| r.id).collect::<Vec<_>>(), [second]);
        assert!(load(&dir, "/s/S.sln", first).is_none());
        clear(&db, &dir, "/s/S.sln");
        assert!(list(&db, "/s/S.sln", 50).is_empty());
        assert_eq!(list(&db, "/other.sln", 50).len(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
