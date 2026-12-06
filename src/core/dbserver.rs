//! Database servers in the Database window, next to SQLite: connections (saved per solution,
//! without their password), connection strings found in `appsettings*.json`, the schema
//! (schemas › tables / views › columns, keys, indexes), pages of rows and an SQL console.
//! PostgreSQL through the synchronous `postgres` crate (TLS with rustls), on worker threads.

use super::sqlite::{Cell, QueryResult};
use super::Res;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Engine {
    #[default]
    Postgres,
}

impl Engine {
    pub const ALL: [Engine; 1] = [Engine::Postgres];

    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgres => "PostgreSQL",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Engine::Postgres => 5432,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SslMode {
    Disable,
    /// TLS when the server offers it (no certificate check, like libpq's `prefer`).
    #[default]
    Prefer,
    /// TLS or nothing (no certificate check, like libpq's `require`).
    Require,
    /// TLS with a certificate signed by a public authority, for this host.
    VerifyFull,
}

impl SslMode {
    pub const ALL: [SslMode; 4] = [SslMode::Disable, SslMode::Prefer, SslMode::Require, SslMode::VerifyFull];

    pub fn label(self) -> &'static str {
        match self {
            SslMode::Disable => "Disable",
            SslMode::Prefer => "Prefer",
            SslMode::Require => "Require",
            SslMode::VerifyFull => "Verify (full)",
        }
    }
}

/// A saved connection (the password is never saved: it is asked once per session).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub engine: Engine,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub ssl: SslMode,
    #[serde(skip)]
    pub password: String,
}

impl Connection {
    pub fn new(engine: Engine) -> Self {
        let id = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        Self { id, engine, host: "localhost".into(), port: engine.default_port(), ..Default::default() }
    }

    pub fn title(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        format!("{}@{}:{}/{}", self.user, self.host, self.port, self.database)
    }
}

pub fn load_connections(json: &str) -> Vec<Connection> {
    serde_json::from_str(json).unwrap_or_default()
}

pub fn save_connections(connections: &[Connection]) -> String {
    serde_json::to_string(connections).unwrap_or_default()
}

// ------------------------------------------------------------- connection strings

/// What an ADO.NET connection string points at.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    Server(Connection),
    /// A SQLite file (opened as a file in the Database window).
    Sqlite(PathBuf),
    /// A server NextIDE does not connect to (SQL Server, MySQL…): its kind.
    Unsupported(&'static str),
}

/// `Key=Value;…` (keys case-insensitive, quoted values allowed).
pub fn parse_connection_string(text: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let Some((key, after)) = rest.split_once('=') else { break };
        let after = after.trim_start();
        let (value, next) = if let Some(quoted) = after.strip_prefix('"').or_else(|| after.strip_prefix('\'')) {
            let quote = after.chars().next().unwrap_or('"');
            match quoted.find(quote) {
                Some(end) => (&quoted[..end], quoted[end + 1..].trim_start().strip_prefix(';').unwrap_or(&quoted[end + 1..])),
                None => (quoted, ""),
            }
        } else {
            match after.find(';') {
                Some(end) => (&after[..end], &after[end + 1..]),
                None => (after, ""),
            }
        };
        let key = key.trim().to_ascii_lowercase();
        if !key.is_empty() {
            pairs.push((key, value.trim().to_string()));
        }
        rest = next.trim_start();
    }
    pairs
}

/// Reads an ADO.NET connection string (Npgsql, SqlClient, MySqlConnector, Microsoft.Data.Sqlite).
pub fn read_connection_string(name: &str, text: &str, base: &Path) -> Found {
    let pairs = parse_connection_string(text);
    let get = |keys: &[&str]| pairs.iter().find(|(k, _)| keys.contains(&k.as_str())).map(|(_, v)| v.clone());
    let has = |keys: &[&str]| get(keys).is_some();
    // SQLite: `Data Source=app.db` (no server).
    if let Some(source) = get(&["data source", "datasource", "filename"]) {
        let lower = source.to_ascii_lowercase();
        if !has(&["initial catalog", "database", "user id", "uid", "integrated security", "trusted_connection"]) && (lower.ends_with(".db") || lower.ends_with(".sqlite") || lower.ends_with(".sqlite3") || lower.ends_with(".db3")) {
            let path = Path::new(&source);
            return Found::Sqlite(if path.is_absolute() { path.to_path_buf() } else { base.join(path) });
        }
    }
    let host = get(&["host", "server", "data source", "datasource", "address", "addr", "network address"]).unwrap_or_default();
    let sql_server = has(&["initial catalog", "trusted_connection", "integrated security", "trustservercertificate", "multipleactiveresultsets", "encrypt"]) || host.contains('\\') || host.starts_with("tcp:") || host.to_ascii_lowercase().contains("(localdb)");
    if sql_server && !has(&["host"]) {
        return Found::Unsupported("SQL Server");
    }
    let port = get(&["port"]).and_then(|p| p.parse::<u16>().ok());
    let mysql = port == Some(3306) || has(&["uid", "pwd", "sslmode"]) && !has(&["host"]) && !text.to_ascii_lowercase().contains("npgsql");
    if mysql && !has(&["host"]) {
        return Found::Unsupported("MySQL / MariaDB");
    }
    if host.is_empty() {
        return Found::Unsupported("unknown");
    }
    let (host, port) = match host.rsplit_once(':').or_else(|| host.rsplit_once(',')) {
        Some((h, p)) if port.is_none() && p.chars().all(|c| c.is_ascii_digit()) => (h.to_string(), p.parse().ok()),
        _ => (host.clone(), port),
    };
    let ssl = match get(&["ssl mode", "sslmode"]).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("disable") => SslMode::Disable,
        Some("require") => SslMode::Require,
        Some("verifyfull") | Some("verify-full") | Some("verifyca") | Some("verify-ca") => SslMode::VerifyFull,
        _ => SslMode::Prefer,
    };
    let mut connection = Connection::new(Engine::Postgres);
    connection.name = name.to_string();
    connection.host = host;
    connection.port = port.unwrap_or(5432);
    connection.database = get(&["database", "db"]).unwrap_or_else(|| "postgres".into());
    connection.user = get(&["username", "user id", "userid", "user", "uid"]).unwrap_or_default();
    connection.password = get(&["password", "pwd"]).unwrap_or_default();
    connection.ssl = ssl;
    Found::Server(connection)
}

/// The `ConnectionStrings` of every `appsettings*.json` in a folder tree (bin/obj skipped):
/// (file, name, connection string).
pub fn appsettings_connection_strings(root: &Path) -> Vec<(PathBuf, String, String)> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if depth < 5 && !super::paths::is_ignored_dir(&name) && !name.starts_with('.') {
                    pending.push((path, depth + 1));
                }
            } else if name.to_ascii_lowercase().starts_with("appsettings") && name.to_ascii_lowercase().ends_with(".json") {
                let Some(json) = std::fs::read_to_string(&path).ok().and_then(|t| super::runconfig::parse_jsonc(&t)) else { continue };
                if let Some(map) = json.get("ConnectionStrings").and_then(|c| c.as_object()) {
                    for (key, value) in map {
                        if let Some(text) = value.as_str().filter(|t| !t.trim().is_empty()) {
                            found.push((path.clone(), key.clone(), text.to_string()));
                        }
                    }
                }
            }
        }
    }
    // Per folder, appsettings.json before appsettings.<Environment>.json.
    found.sort_by(|a, b| {
        let key = |(file, name, _): &(PathBuf, String, String)| (file.parent().map(Path::to_path_buf), file.file_name().is_none_or(|n| !n.eq_ignore_ascii_case("appsettings.json")), file.clone(), name.clone());
        key(a).cmp(&key(b))
    });
    found
}

// ----------------------------------------------------------------------- schema

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerTable {
    pub schema: String,
    pub name: String,
    pub view: bool,
    pub columns: Vec<ServerColumn>,
    /// (column, referenced "schema.table", referenced column).
    pub foreign_keys: Vec<(String, String, String)>,
    /// (name, definition).
    pub indexes: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerSchema {
    pub version: String,
    /// Schema names, in order, then their tables and views.
    pub schemas: Vec<String>,
    pub tables: Vec<ServerTable>,
}

impl ServerSchema {
    pub fn tables_of<'a>(&'a self, schema: &'a str) -> impl Iterator<Item = &'a ServerTable> + 'a {
        self.tables.iter().filter(move |t| t.schema == schema)
    }
}

/// `"schema"."table"` with double quotes doubled.
pub fn qualified(schema: &str, table: &str) -> String {
    format!("{}.{}", quote_ident(schema), quote_ident(table))
}

pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The query of a page of rows; `filter` is a condition as typed (`total > 100`).
pub fn page_sql(schema: &str, table: &str, filter: &str, order: Option<(&str, bool)>, offset: usize, limit: usize) -> String {
    let mut sql = format!("SELECT * FROM {}", qualified(schema, table));
    let filter = filter.trim().trim_start_matches("WHERE ").trim_start_matches("where ").trim();
    if !filter.is_empty() {
        sql.push_str(&format!(" WHERE {filter}"));
    }
    if let Some((column, descending)) = order {
        sql.push_str(&format!(" ORDER BY {}{}", quote_ident(column), if descending { " DESC" } else { "" }));
    }
    sql.push_str(&format!(" LIMIT {limit} OFFSET {offset}"));
    sql
}

/// Splits a script into statements: `;` outside quotes, dollar-quoted bodies (`$$ … $$`,
/// `$fn$ … $fn$`) and comments.
pub fn split_statements(script: &str) -> Vec<String> {
    let bytes = script.as_bytes();
    let mut statements = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == quote {
                        if i + 1 < bytes.len() && bytes[i + 1] == quote {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'$' => {
                // $tag$ … $tag$
                let tag_end = script[i + 1..].find('$').map(|e| i + 1 + e);
                if let Some(end) = tag_end.filter(|e| script[i + 1..*e].chars().all(|c| c.is_alphanumeric() || c == '_')) {
                    let tag = &script[i..=end];
                    if let Some(close) = script[end + 1..].find(tag) {
                        i = end + 1 + close + tag.len() - 1;
                    } else {
                        i = bytes.len();
                    }
                }
            }
            b';' => {
                let statement = script[start..i].trim();
                if !statement.is_empty() {
                    statements.push(statement.to_string());
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let last = script[start.min(script.len())..].trim();
    if !last.is_empty() && !is_only_comments(last) {
        statements.push(last.to_string());
    }
    statements
}

fn is_only_comments(text: &str) -> bool {
    text.lines().all(|l| l.trim().is_empty() || l.trim().starts_with("--"))
}

/// A statement returning rows (fetched through a cursor, so a big table is not read whole).
pub fn returns_rows(statement: &str) -> bool {
    let first = statement.trim_start().split(|c: char| c.is_whitespace() || c == '(').next().unwrap_or("").to_ascii_uppercase();
    matches!(first.as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE")
}

/// A text value of the server: integers without leading zeros become numbers (right
/// aligned in the grid), everything else stays text as the server wrote it.
pub fn cell(value: Option<&str>) -> Cell {
    match value {
        None => Cell::Null,
        Some(text) => {
            let digits = text.strip_prefix('-').unwrap_or(text);
            if !digits.is_empty() && digits.len() < 19 && digits.chars().all(|c| c.is_ascii_digit()) && (digits == "0" || !digits.starts_with('0')) {
                text.parse::<i64>().map(Cell::Integer).unwrap_or_else(|_| Cell::Text(text.to_string()))
            } else {
                Cell::Text(text.to_string())
            }
        }
    }
}

/// Results as CSV (RFC 4180: quotes doubled, fields with separators quoted).
pub fn to_csv(result: &QueryResult) -> String {
    let field = |text: &str| if text.contains([',', '"', '\n', '\r']) { format!("\"{}\"", text.replace('"', "\"\"")) } else { text.to_string() };
    let mut out = result.columns.iter().map(|c| field(c)).collect::<Vec<_>>().join(",");
    out.push_str("\r\n");
    for row in &result.rows {
        out.push_str(&row.iter().map(|c| if matches!(c, Cell::Null) { String::new() } else { field(&c.copy_text()) }).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

// ----------------------------------------------------------------- PostgreSQL

/// Stops the query running on a connection (from another thread).
#[derive(Clone, Default)]
pub struct Canceller(Arc<Mutex<Option<postgres::CancelToken>>>);

impl Canceller {
    pub fn cancel(&self) {
        let token = self.0.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(token) = token {
            let _ = token.cancel_query(postgres::NoTls);
        }
    }

    fn set(&self, token: Option<postgres::CancelToken>) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = token;
    }
}

mod tls {
    //! TLS for PostgreSQL with rustls (ring), as `prefer` / `require` (encrypted, any
    //! certificate) or `verify-full` (public authorities, host name checked).
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use std::sync::Arc;

    #[derive(Debug)]
    struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

    impl ServerCertVerifier for AnyCertificate {
        fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
        }
        fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    pub fn connector(verify: bool) -> Result<tokio_postgres_rustls::MakeRustlsConnect, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(|e| e.to_string())?;
        let config = if verify {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            builder.with_root_certificates(roots).with_no_client_auth()
        } else {
            builder.dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate(provider))).with_no_client_auth()
        };
        Ok(tokio_postgres_rustls::MakeRustlsConnect::new(config))
    }
}

pub struct Client {
    inner: postgres::Client,
}

pub fn connect(connection: &Connection) -> Res<Client> {
    let mut config = postgres::Config::new();
    config
        .host(connection.host.trim())
        .port(connection.port)
        .dbname(connection.database.trim())
        .user(connection.user.trim())
        .application_name("NextIDE")
        .connect_timeout(std::time::Duration::from_secs(10));
    if !connection.password.is_empty() {
        config.password(&connection.password);
    }
    let result = match connection.ssl {
        SslMode::Disable => {
            config.ssl_mode(postgres::config::SslMode::Disable);
            config.connect(postgres::NoTls)
        }
        mode => {
            config.ssl_mode(if mode == SslMode::Prefer { postgres::config::SslMode::Prefer } else { postgres::config::SslMode::Require });
            config.connect(tls::connector(mode == SslMode::VerifyFull)?)
        }
    };
    let inner = result.map_err(|e| describe(&e))?;
    Ok(Client { inner })
}

fn describe(error: &postgres::Error) -> String {
    match error.as_db_error() {
        Some(db) => format!("{}: {}{}", db.severity(), db.message(), db.detail().map(|d| format!(" ({d})")).unwrap_or_default()),
        None => {
            let text = error.to_string();
            match std::error::Error::source(error) {
                Some(source) if !text.contains(&source.to_string()) => format!("{text}: {source}"),
                _ => text,
            }
        }
    }
}

/// The rows of a simple (text protocol) query.
fn simple_rows(client: &mut postgres::Client, sql: &str) -> Res<(Vec<String>, Vec<Vec<Cell>>, u64)> {
    let messages = client.simple_query(sql).map_err(|e| describe(&e))?;
    let mut columns = Vec::new();
    let mut rows = Vec::new();
    let mut changed = 0;
    for message in messages {
        match message {
            postgres::SimpleQueryMessage::RowDescription(description) => columns = description.iter().map(|c| c.name().to_string()).collect(),
            postgres::SimpleQueryMessage::Row(row) => {
                if columns.is_empty() {
                    columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                }
                rows.push((0..row.len()).map(|i| cell(row.get(i))).collect());
            }
            postgres::SimpleQueryMessage::CommandComplete(n) => changed = n,
            _ => {}
        }
    }
    Ok((columns, rows, changed))
}

fn text_rows(client: &mut postgres::Client, sql: &str) -> Res<Vec<Vec<String>>> {
    let (_, rows, _) = simple_rows(client, sql)?;
    Ok(rows.into_iter().map(|row| row.into_iter().map(|c| if matches!(c, Cell::Null) { String::new() } else { c.copy_text() }).collect()).collect())
}

const SYSTEM_SCHEMAS: &str = "('pg_catalog', 'information_schema', 'pg_toast')";

impl Client {
    pub fn schema(&mut self) -> Res<ServerSchema> {
        let c = &mut self.inner;
        let version = text_rows(c, "SHOW server_version")?.first().and_then(|r| r.first().cloned()).unwrap_or_default();
        let schemas: Vec<String> = text_rows(c, &format!("SELECT nspname FROM pg_namespace WHERE nspname NOT IN {SYSTEM_SCHEMAS} AND nspname NOT LIKE 'pg_temp%' AND nspname NOT LIKE 'pg_toast_temp%' ORDER BY nspname <> 'public', nspname"))?.into_iter().filter_map(|r| r.into_iter().next()).collect();
        let mut tables: Vec<ServerTable> = text_rows(c, &format!("SELECT table_schema, table_name, table_type FROM information_schema.tables WHERE table_schema NOT IN {SYSTEM_SCHEMAS} ORDER BY table_schema, table_name"))?
            .into_iter()
            .map(|r| ServerTable { schema: r[0].clone(), name: r[1].clone(), view: r[2] == "VIEW", ..Default::default() })
            .collect();
        // Materialized views are not in information_schema.tables.
        for r in text_rows(c, &format!("SELECT schemaname, matviewname FROM pg_matviews WHERE schemaname NOT IN {SYSTEM_SCHEMAS}"))? {
            tables.push(ServerTable { schema: r[0].clone(), name: r[1].clone(), view: true, ..Default::default() });
        }
        let find = |tables: &mut Vec<ServerTable>, schema: &str, name: &str| tables.iter().position(|t| t.schema == schema && t.name == name);
        for r in text_rows(c, &format!("SELECT table_schema, table_name, column_name, data_type, is_nullable, column_default, udt_name, character_maximum_length FROM information_schema.columns WHERE table_schema NOT IN {SYSTEM_SCHEMAS} ORDER BY table_schema, table_name, ordinal_position"))? {
            if let Some(index) = find(&mut tables, &r[0], &r[1]) {
                let data_type = match (r[3].as_str(), r[7].as_str()) {
                    ("USER-DEFINED", _) | ("ARRAY", _) => r[6].clone(),
                    (kind, length) if !length.is_empty() => format!("{kind}({length})"),
                    (kind, _) => kind.to_string(),
                };
                tables[index].columns.push(ServerColumn { name: r[2].clone(), data_type, nullable: r[4] == "YES", default: (!r[5].is_empty()).then(|| r[5].clone()), primary_key: false });
            }
        }
        let keys = "SELECT tc.table_schema, tc.table_name, tc.constraint_type, kcu.column_name, ccu.table_schema, ccu.table_name, ccu.column_name \
            FROM information_schema.table_constraints tc \
            JOIN information_schema.key_column_usage kcu ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema AND tc.table_name = kcu.table_name \
            LEFT JOIN information_schema.constraint_column_usage ccu ON tc.constraint_type = 'FOREIGN KEY' AND tc.constraint_name = ccu.constraint_name AND tc.constraint_schema = ccu.constraint_schema \
            WHERE tc.constraint_type IN ('PRIMARY KEY', 'FOREIGN KEY')";
        for r in text_rows(c, keys)? {
            let Some(index) = find(&mut tables, &r[0], &r[1]) else { continue };
            if r[2] == "PRIMARY KEY" {
                if let Some(column) = tables[index].columns.iter_mut().find(|col| col.name == r[3]) {
                    column.primary_key = true;
                }
            } else if !r[5].is_empty() {
                tables[index].foreign_keys.push((r[3].clone(), format!("{}.{}", r[4], r[5]), r[6].clone()));
            }
        }
        for r in text_rows(c, &format!("SELECT schemaname, tablename, indexname, indexdef FROM pg_indexes WHERE schemaname NOT IN {SYSTEM_SCHEMAS} ORDER BY indexname"))? {
            if let Some(index) = find(&mut tables, &r[0], &r[1]) {
                tables[index].indexes.push((r[2].clone(), r[3].clone()));
            }
        }
        tables.sort_by(|a, b| (a.schema.as_str(), a.view, a.name.to_lowercase()).cmp(&(b.schema.as_str(), b.view, b.name.to_lowercase())));
        Ok(ServerSchema { version, schemas, tables })
    }

    /// A page of a table's rows (and whether there are more).
    pub fn page(&mut self, schema: &str, table: &str, filter: &str, order: Option<(&str, bool)>, offset: usize, limit: usize) -> Res<QueryResult> {
        let sql = page_sql(schema, table, filter, order, offset, limit + 1);
        let started = std::time::Instant::now();
        let (columns, mut rows, _) = simple_rows(&mut self.inner, &sql)?;
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        Ok(QueryResult { sql, columns, rows, truncated, changes: 0, seconds: started.elapsed().as_secs_f64() })
    }

    pub fn count(&mut self, schema: &str, table: &str, filter: &str) -> Res<u64> {
        let mut sql = format!("SELECT count(*) FROM {}", qualified(schema, table));
        let filter = filter.trim();
        if !filter.is_empty() {
            sql.push_str(&format!(" WHERE {}", filter.trim_start_matches("WHERE ").trim_start_matches("where ")));
        }
        Ok(text_rows(&mut self.inner, &sql)?.first().and_then(|r| r.first()).and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// Runs a script statement by statement; row-returning statements are read through a
    /// cursor, at most `limit` rows. `canceller` can stop the running statement.
    pub fn run_script(&mut self, script: &str, limit: usize, canceller: &Canceller) -> Res<Vec<QueryResult>> {
        canceller.set(Some(self.inner.cancel_token()));
        let result = (|| {
            let mut results = Vec::new();
            for statement in split_statements(script) {
                let started = std::time::Instant::now();
                let result = if returns_rows(&statement) {
                    let mut transaction = self.inner.transaction().map_err(|e| describe(&e))?;
                    transaction.batch_execute(&format!("DECLARE nextide_cursor NO SCROLL CURSOR FOR {statement}")).map_err(|e| describe(&e))?;
                    let messages = transaction.simple_query(&format!("FETCH {} FROM nextide_cursor", limit + 1)).map_err(|e| describe(&e))?;
                    let mut columns = Vec::new();
                    let mut rows: Vec<Vec<Cell>> = Vec::new();
                    for message in messages {
                        match message {
                            postgres::SimpleQueryMessage::RowDescription(d) => columns = d.iter().map(|c| c.name().to_string()).collect(),
                            postgres::SimpleQueryMessage::Row(row) => rows.push((0..row.len()).map(|i| cell(row.get(i))).collect()),
                            _ => {}
                        }
                    }
                    transaction.batch_execute("CLOSE nextide_cursor").map_err(|e| describe(&e))?;
                    transaction.commit().map_err(|e| describe(&e))?;
                    let truncated = rows.len() > limit;
                    rows.truncate(limit);
                    QueryResult { sql: statement.clone(), columns, rows, truncated, changes: 0, seconds: started.elapsed().as_secs_f64() }
                } else {
                    let (columns, rows, changed) = simple_rows(&mut self.inner, &statement)?;
                    QueryResult { sql: statement.clone(), columns, rows, truncated: false, changes: changed as usize, seconds: started.elapsed().as_secs_f64() }
                };
                results.push(result);
            }
            Ok(results)
        })();
        canceller.set(None);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_strings_are_read() {
        let base = Path::new("/s/Api");
        match read_connection_string("Default", "Host=db.local;Port=5433;Database=shop;Username=app;Password=p@ss;SSL Mode=Require", base) {
            Found::Server(c) => {
                assert_eq!((c.host.as_str(), c.port, c.database.as_str(), c.user.as_str(), c.password.as_str(), c.ssl), ("db.local", 5433, "shop", "app", "p@ss", SslMode::Require));
                assert_eq!(c.name, "Default");
            }
            other => panic!("{other:?}"),
        }
        match read_connection_string("Pg", "Server=localhost:5432;User Id=postgres;Password='a;b';Database=demo", base) {
            Found::Server(c) => assert_eq!((c.host.as_str(), c.port, c.password.as_str(), c.database.as_str()), ("localhost", 5432, "a;b", "demo")),
            other => panic!("{other:?}"),
        }
        assert_eq!(read_connection_string("Sqlite", "Data Source=app.db", base), Found::Sqlite(PathBuf::from("/s/Api/app.db")));
        assert_eq!(read_connection_string("Mssql", "Server=(localdb)\\mssqllocaldb;Database=Shop;Trusted_Connection=True;MultipleActiveResultSets=true", base), Found::Unsupported("SQL Server"));
        assert_eq!(read_connection_string("Azure", "Server=tcp:x.database.windows.net,1433;Initial Catalog=db;Encrypt=True", base), Found::Unsupported("SQL Server"));
        assert_eq!(read_connection_string("My", "Server=localhost;Port=3306;Database=shop;Uid=root;Pwd=x", base), Found::Unsupported("MySQL / MariaDB"));
        assert_eq!(parse_connection_string("A=1; b = two ;C=\"x;y\""), [("a".to_string(), "1".to_string()), ("b".into(), "two".into()), ("c".into(), "x;y".into())]);
    }

    #[test]
    fn appsettings_are_scanned() {
        let dir = crate::core::db::tests::TempDir::new();
        dir.file("Api/appsettings.json", "{\n  // comment\n  \"ConnectionStrings\": { \"Default\": \"Host=localhost;Database=shop\", \"Empty\": \"\" }\n}");
        dir.file("Api/appsettings.Development.json", "{ \"ConnectionStrings\": { \"Dev\": \"Data Source=dev.db\" } }");
        dir.file("Api/bin/Debug/appsettings.json", "{ \"ConnectionStrings\": { \"Copy\": \"Host=x\" } }");
        let found = appsettings_connection_strings(&dir.0);
        assert_eq!(found.iter().map(|(_, n, _)| n.as_str()).collect::<Vec<_>>(), ["Default", "Dev"]);
    }

    #[test]
    fn sql_helpers() {
        assert_eq!(page_sql("sales", "or\"ders", "total > 100", Some(("total", true)), 200, 201), "SELECT * FROM \"sales\".\"or\"\"ders\" WHERE total > 100 ORDER BY \"total\" DESC LIMIT 201 OFFSET 200");
        let script = "SELECT 1; -- a; comment\nCREATE FUNCTION f() RETURNS int AS $$ SELECT 1; $$ LANGUAGE sql;\nINSERT INTO t VALUES ('a;b');\n-- trailing comment";
        assert_eq!(split_statements(script), ["SELECT 1", "-- a; comment\nCREATE FUNCTION f() RETURNS int AS $$ SELECT 1; $$ LANGUAGE sql", "INSERT INTO t VALUES ('a;b')"]);
        assert!(returns_rows("  with x as (select 1) select * from x") && returns_rows("SELECT(1)") && !returns_rows("UPDATE t SET a = 1"));
        assert_eq!(cell(Some("42")), Cell::Integer(42));
        assert_eq!(cell(Some("007")), Cell::Text("007".into()));
        assert_eq!(cell(Some("10.50")), Cell::Text("10.50".into()));
        assert_eq!(cell(None), Cell::Null);
        let result = QueryResult { sql: String::new(), columns: vec!["id".into(), "name".into()], rows: vec![vec![Cell::Integer(1), Cell::Text("a, \"b\"".into())], vec![Cell::Integer(2), Cell::Null]], truncated: false, changes: 0, seconds: 0.0 };
        assert_eq!(to_csv(&result), "id,name\r\n1,\"a, \"\"b\"\"\"\r\n2,\r\n");
        let connections = vec![Connection { password: "secret".into(), ..Connection::new(Engine::Postgres) }];
        let json = save_connections(&connections);
        assert!(!json.contains("secret"), "passwords are not saved");
        assert_eq!(load_connections(&json)[0].port, 5432);
    }

    /// Against a real server: `NEXTIDE_TEST_PG=host:port:db:user:password cargo test dbserver`.
    #[test]
    fn live_postgres_when_available() {
        let Ok(spec) = std::env::var("NEXTIDE_TEST_PG") else { return };
        let parts: Vec<&str> = spec.split(':').collect();
        let connection = Connection { host: parts[0].into(), port: parts[1].parse().unwrap(), database: parts[2].into(), user: parts[3].into(), password: parts.get(4).unwrap_or(&"").to_string(), ssl: SslMode::Prefer, ..Connection::new(Engine::Postgres) };
        let mut client = connect(&connection).unwrap();
        let schema = client.schema().unwrap();
        assert!(!schema.version.is_empty());
        let results = client.run_script("SELECT 1 AS one, 'x' AS two; SELECT generate_series(1, 5000)", 1000, &Canceller::default()).unwrap();
        assert_eq!(results[0].rows[0], [Cell::Integer(1), Cell::Text("x".into())]);
        assert!(results[1].truncated && results[1].rows.len() == 1000);
    }
}
