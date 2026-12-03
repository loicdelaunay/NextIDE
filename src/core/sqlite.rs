//! SQLite databases, as in Rider's database tool window: the schema (tables, views, columns,
//! indexes, triggers), pages of a table's rows, and SQL run from a console. Everything opens
//! the file directly with the bundled SQLite; nothing to install.

use super::{Res, err};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::time::Instant;

/// Extensions of SQLite database files (the header is checked too).
const EXTENSIONS: [&str; 7] = ["db", "sqlite", "sqlite3", "db3", "s3db", "sl3", "sdb"];

/// A file that is an SQLite database: a known extension and the "SQLite format 3" header.
pub fn is_database(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    EXTENSIONS.contains(&extension.as_str()) && has_header(path)
}

fn has_header(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 16];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut header)).is_ok() && &header == b"SQLite format 3\0"
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub declared_type: String,
    pub not_null: bool,
    pub default: Option<String>,
    /// Position in the primary key (1-based), 0 when not part of it.
    pub primary_key: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    View,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub name: String,
    pub kind: ObjectKind,
    pub columns: Vec<Column>,
    /// The `CREATE` statement as stored.
    pub sql: String,
    /// Indexes and triggers on it: (name, CREATE statement).
    pub indexes: Vec<(String, String)>,
    pub triggers: Vec<(String, String)>,
    /// Foreign keys: (column, referenced table, referenced column).
    pub foreign_keys: Vec<(String, String, String)>,
    pub rows: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Schema {
    pub tables: Vec<Table>,
    /// File size in bytes, SQLite version, page size, journal mode.
    pub size: u64,
    pub sqlite_version: String,
    pub journal_mode: String,
}

/// One value of a result.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Cell {
    /// Shown in the grid: text on one line, blobs as their size.
    pub fn display(&self) -> String {
        match self {
            Cell::Null => "NULL".into(),
            Cell::Integer(value) => value.to_string(),
            Cell::Real(value) => value.to_string(),
            Cell::Text(text) => text.replace(['\n', '\r'], " ").replace('\t', "  "),
            Cell::Blob(bytes) => format!("<blob {} bytes>", bytes.len()),
        }
    }

    /// The full value, to copy: text as is, blobs in hexadecimal.
    pub fn copy_text(&self) -> String {
        match self {
            Cell::Text(text) => text.clone(),
            Cell::Blob(bytes) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
            other => other.display(),
        }
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Cell::Integer(_) | Cell::Real(_))
    }

    fn from_ref(value: ValueRef) -> Self {
        match value {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(v) => Cell::Integer(v),
            ValueRef::Real(v) => Cell::Real(v),
            ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).to_string()),
            ValueRef::Blob(b) => Cell::Blob(b.iter().take(4096).copied().collect()),
        }
    }
}

/// The result of one statement.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct QueryResult {
    /// The statement, as written.
    pub sql: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// More rows than the limit: the rest were not read.
    pub truncated: bool,
    /// Rows changed by an INSERT / UPDATE / DELETE.
    pub changes: usize,
    pub seconds: f64,
}

impl QueryResult {
    pub fn summary(&self) -> String {
        if self.columns.is_empty() {
            format!("{} row(s) affected in {:.0} ms", self.changes, self.seconds * 1000.0)
        } else {
            format!("{}{} row(s) in {:.0} ms", self.rows.len(), if self.truncated { "+" } else { "" }, self.seconds * 1000.0)
        }
    }
}

fn open(path: &Path, writable: bool) -> Res<Connection> {
    let flags = if writable { OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX } else { OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX };
    let connection = Connection::open_with_flags(path, flags).map_err(|e| format!("{}: {e}", path.display()))?;
    connection.busy_timeout(std::time::Duration::from_secs(3)).map_err(err)?;
    Ok(connection)
}

/// Quotes an identifier for SQL: `"my ""table"""`.
pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Reads the schema of a database (row counts of tables with fewer than a million rows'
/// worth of pages are counted exactly; the others are left unknown).
pub fn schema(path: &Path) -> Res<Schema> {
    let connection = open(path, false)?;
    let mut statement = connection
        .prepare("SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type DESC, name COLLATE NOCASE")
        .map_err(err)?;
    let objects: Vec<(String, String, String, String)> =
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(err)?.filter_map(Result::ok).collect();
    let mut tables: Vec<Table> = objects
        .iter()
        .filter(|(kind, ..)| kind == "table" || kind == "view")
        .map(|(kind, name, _, sql)| Table {
            name: name.clone(),
            kind: if kind == "view" { ObjectKind::View } else { ObjectKind::Table },
            columns: vec![],
            sql: sql.clone(),
            indexes: vec![],
            triggers: vec![],
            foreign_keys: vec![],
            rows: None,
        })
        .collect();
    tables.sort_by_key(|t| (t.kind == ObjectKind::View, t.name.to_lowercase()));
    for table in &mut tables {
        let mut info = connection.prepare(&format!("PRAGMA table_info({})", quote(&table.name))).map_err(err)?;
        table.columns = info
            .query_map([], |r| {
                Ok(Column { name: r.get(1)?, declared_type: r.get::<_, Option<String>>(2)?.unwrap_or_default(), not_null: r.get::<_, i64>(3)? != 0, default: r.get(4)?, primary_key: r.get::<_, i64>(5)? as u32 })
            })
            .map_err(err)?
            .filter_map(Result::ok)
            .collect();
        if table.kind == ObjectKind::Table {
            if let Ok(mut keys) = connection.prepare(&format!("PRAGMA foreign_key_list({})", quote(&table.name))) {
                table.foreign_keys = keys
                    .query_map([], |r| Ok((r.get::<_, String>(3)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(4)?.unwrap_or_default())))
                    .map(|rows| rows.filter_map(Result::ok).collect())
                    .unwrap_or_default();
            }
            table.rows = connection.query_row(&format!("SELECT count(*) FROM {}", quote(&table.name)), [], |r| r.get::<_, i64>(0)).ok().map(|n| n as u64);
        }
        for (kind, name, owner, sql) in &objects {
            if owner == &table.name && !sql.is_empty() {
                match kind.as_str() {
                    "index" => table.indexes.push((name.clone(), sql.clone())),
                    "trigger" => table.triggers.push((name.clone(), sql.clone())),
                    _ => {}
                }
            }
        }
    }
    let pragma = |name: &str| connection.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, String>(0)).unwrap_or_default();
    Ok(Schema {
        tables,
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        sqlite_version: connection.query_row("SELECT sqlite_version()", [], |r| r.get(0)).unwrap_or_default(),
        journal_mode: pragma("journal_mode"),
    })
}

/// A page of a table or view, optionally sorted by a column.
pub fn table_page(path: &Path, table: &str, offset: usize, limit: usize, order: Option<(&str, bool)>) -> Res<QueryResult> {
    let order = order.map(|(column, descending)| format!(" ORDER BY {}{}", quote(column), if descending { " DESC" } else { "" })).unwrap_or_default();
    let sql = format!("SELECT * FROM {}{order} LIMIT {limit} OFFSET {offset}", quote(table));
    let connection = open(path, false)?;
    let mut results = run_on(&connection, &sql, limit)?;
    let mut result = results.pop().unwrap_or_default();
    result.truncated = result.rows.len() == limit;
    Ok(result)
}

/// Splits a script into statements (`;` outside strings, comments and quoted names, and
/// outside `BEGIN … END` bodies of triggers).
pub fn split_statements(script: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = script.chars().collect();
    let mut i = 0;
    let mut depth = 0i32; // BEGIN … END of CREATE TRIGGER
    let mut word = String::new();
    let flush_word = |word: &mut String, depth: &mut i32, current: &str| {
        let lower = word.to_ascii_lowercase();
        if lower == "begin" && current.to_ascii_lowercase().contains("trigger") {
            *depth += 1;
        } else if lower == "end" && *depth > 0 {
            *depth -= 1;
        }
        word.clear();
    };
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
            current.push(c);
            i += 1;
            continue;
        }
        flush_word(&mut word, &mut depth, &current);
        match c {
            '\'' | '"' | '`' | '[' => {
                let close = if c == '[' { ']' } else { c };
                current.push(c);
                i += 1;
                while i < chars.len() {
                    current.push(chars[i]);
                    if chars[i] == close {
                        if close != ']' && chars.get(i + 1) == Some(&close) {
                            current.push(close);
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            '-' if chars.get(i + 1) == Some(&'-') => {
                while i < chars.len() && chars[i] != '\n' {
                    current.push(chars[i]);
                    i += 1;
                }
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    current.push(chars[i]);
                    i += 1;
                }
                current.push_str("*/");
                i += 2;
                continue;
            }
            ';' if depth == 0 => {
                let statement = current.trim().to_string();
                if !is_blank(&statement) {
                    statements.push(statement);
                }
                current.clear();
            }
            _ => current.push(c),
        }
        i += 1;
    }
    let statement = current.trim().to_string();
    if !is_blank(&statement) {
        statements.push(statement);
    }
    statements
}

/// Only comments and spaces.
fn is_blank(statement: &str) -> bool {
    let mut rest = String::new();
    let mut last = 0;
    for (range, token) in super::syntax::sql_tokens(statement) {
        if token == super::syntax::Token::Comment {
            rest.push_str(&statement[last..range.start]);
            last = range.end;
        }
    }
    rest.push_str(&statement[last..]);
    rest.trim().is_empty()
}

/// Runs a script; each statement gives a result (rows up to `limit`, or the changes).
/// Stops at the first error, which tells the statement that failed.
pub fn run_script(path: &Path, script: &str, limit: usize, writable: bool) -> Res<Vec<QueryResult>> {
    let connection = open(path, writable)?;
    run_on(&connection, script, limit)
}

fn run_on(connection: &Connection, script: &str, limit: usize) -> Res<Vec<QueryResult>> {
    let mut results = Vec::new();
    for sql in split_statements(script) {
        let started = Instant::now();
        let mut statement = connection.prepare(&sql).map_err(|e| describe(&sql, e))?;
        let columns: Vec<String> = statement.column_names().map(|c| c.to_string()).collect();
        let mut result = QueryResult { sql: sql.clone(), columns: columns.clone(), ..QueryResult::default() };
        if columns.is_empty() {
            result.changes = statement.execute([]).map_err(|e| describe(&sql, e))?;
        } else {
            let mut rows = statement.query([]).map_err(|e| describe(&sql, e))?;
            while let Some(row) = rows.next().map_err(|e| describe(&sql, e))? {
                if result.rows.len() == limit {
                    result.truncated = true;
                    break;
                }
                result.rows.push((0..columns.len()).map(|i| row.get_ref(i).map(Cell::from_ref).unwrap_or(Cell::Null)).collect());
            }
            result.changes = connection.changes() as usize;
        }
        result.seconds = started.elapsed().as_secs_f64();
        results.push(result);
    }
    Ok(results)
}

fn describe(sql: &str, error: rusqlite::Error) -> String {
    let first = sql.lines().next().unwrap_or(sql);
    let first = if first.chars().count() > 80 { format!("{}…", first.chars().take(80).collect::<String>()) } else { first.to_string() };
    format!("{error}\nin: {first}")
}

/// A statement that changes the database (anything but SELECT, EXPLAIN, PRAGMA reads, WITH … SELECT).
pub fn is_write(statement: &str) -> bool {
    let tokens: Vec<String> = super::syntax::sql_tokens(statement)
        .into_iter()
        .filter(|(_, t)| *t == super::syntax::Token::Keyword)
        .take(1)
        .map(|(r, _)| statement[r].to_ascii_lowercase())
        .collect();
    !matches!(tokens.first().map(String::as_str), Some("select" | "explain" | "with" | "values") | None)
        && !(tokens.first().map(String::as_str) == Some("pragma") && !statement.contains('='))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn statements_are_split_outside_strings_comments_and_triggers() {
        let script = "SELECT 'a;b' AS x; -- one; two\nINSERT INTO \"t;\" VALUES (1);\nCREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE t SET a = 1; DELETE FROM u; END;\n/* last; */ SELECT 2";
        let statements = split_statements(script);
        assert_eq!(statements.len(), 4, "{statements:?}");
        assert_eq!(statements[0], "SELECT 'a;b' AS x");
        assert!(statements[1].ends_with("INSERT INTO \"t;\" VALUES (1)"));
        assert!(statements[2].starts_with("CREATE TRIGGER") && statements[2].ends_with("END"));
        assert!(statements[3].ends_with("SELECT 2"));
        assert!(split_statements("-- nothing\n;  ;").is_empty());
        assert!(is_write("insert into t values (1)") && is_write("DROP TABLE t") && !is_write("  select * from t") && !is_write("PRAGMA table_info(t)") && is_write("PRAGMA user_version = 3"));
    }

    #[test]
    fn schema_pages_and_scripts() {
        let dir = TempDir::new();
        let path = dir.0.join("app.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, team_id INTEGER REFERENCES teams(id));
                     CREATE TABLE teams (id INTEGER PRIMARY KEY, title TEXT DEFAULT 'none');
                     CREATE INDEX users_name ON users(name);
                     CREATE VIEW named AS SELECT name FROM users;
                     INSERT INTO teams (title) VALUES ('core');
                     INSERT INTO users (name, team_id) VALUES ('ada', 1), ('linus', 1), ('grace', NULL);",
                )
                .unwrap();
        }
        assert!(is_database(&path));
        let text = dir.0.join("notes.db");
        std::fs::write(&text, "not a database").unwrap();
        assert!(!is_database(&text));

        let schema = schema(&path).unwrap();
        let names: Vec<&str> = schema.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["teams", "users", "named"]);
        let users = &schema.tables[1];
        assert_eq!(users.rows, Some(3));
        assert_eq!(users.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "name", "team_id"]);
        assert_eq!((users.columns[0].primary_key, users.columns[1].not_null), (1, true));
        assert_eq!(users.indexes.len(), 1);
        assert_eq!(users.foreign_keys, [("team_id".to_string(), "teams".to_string(), "id".to_string())]);
        assert_eq!(schema.tables[2].kind, ObjectKind::View);
        assert!(!schema.sqlite_version.is_empty());

        let page = table_page(&path, "users", 1, 1, Some(("name", false))).unwrap();
        assert_eq!(page.rows, [vec![Cell::Integer(3), Cell::Text("grace".into()), Cell::Null]]);
        assert!(page.truncated);

        // Writes are refused on a read-only connection, accepted otherwise.
        assert!(run_script(&path, "DELETE FROM users WHERE id = 1", 100, false).is_err());
        let results = run_script(&path, "UPDATE users SET name = upper(name) WHERE team_id = 1; SELECT name FROM users ORDER BY id", 1, true).unwrap();
        assert_eq!(results[0].changes, 2);
        assert_eq!((results[1].rows.clone(), results[1].truncated), (vec![vec![Cell::Text("ADA".into())]], true));
        let error = run_script(&path, "SELECT nope FROM users", 10, false).unwrap_err();
        assert!(error.contains("no such column") && error.contains("in: SELECT nope"), "{error}");
        assert_eq!(Cell::Blob(vec![1, 255]).copy_text(), "01ff");
    }
}
