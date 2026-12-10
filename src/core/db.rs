//! The single SQLite database that sits next to the executable.
//!
//! Tuned for an IDE workload: WAL journal (readers never block the writer), one long-lived
//! writer connection behind a mutex, a dedicated reader connection for searches,
//! memory-mapped I/O and batched transactions for the code index.

use super::{Res, err};
use rusqlite::{Connection, OpenFlags, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

const SCHEMA_VERSION: i64 = 3;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS settings(
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS recent_solutions(
    path        TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    last_opened INTEGER NOT NULL,
    pinned      INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS editor_tabs(
    solution  TEXT NOT NULL,
    path      TEXT NOT NULL,
    position  INTEGER NOT NULL,
    caret     INTEGER NOT NULL DEFAULT 0,
    is_active INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(solution, path)
) WITHOUT ROWID;

-- Completion items the user picked (smart ranking).
CREATE TABLE IF NOT EXISTS completion_usage(
    label     TEXT PRIMARY KEY,
    uses      INTEGER NOT NULL,
    last_used INTEGER NOT NULL
) WITHOUT ROWID;

-- AI chat conversations, per solution ("" without one); messages as JSON.
CREATE TABLE IF NOT EXISTS chat_sessions(
    id       INTEGER PRIMARY KEY,
    solution TEXT NOT NULL,
    title    TEXT NOT NULL,
    updated  INTEGER NOT NULL,
    messages TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_chat_sessions ON chat_sessions(solution, updated);

-- Code index ----------------------------------------------------------------
CREATE TABLE IF NOT EXISTS files(
    id    INTEGER PRIMARY KEY,
    root  TEXT NOT NULL,
    path  TEXT NOT NULL,
    name  TEXT NOT NULL,
    ext   TEXT NOT NULL,
    mtime INTEGER NOT NULL,
    size  INTEGER NOT NULL,
    UNIQUE(root, path)
);
CREATE INDEX IF NOT EXISTS ix_files_name ON files(name COLLATE NOCASE);

CREATE TABLE IF NOT EXISTS symbols(
    id        INTEGER PRIMARY KEY,
    file_id   INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    name      TEXT NOT NULL,
    kind      INTEGER NOT NULL,
    container TEXT NOT NULL,
    line      INTEGER NOT NULL,
    col       INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_symbols_file ON symbols(file_id);
CREATE INDEX IF NOT EXISTS ix_symbols_name ON symbols(name COLLATE NOCASE);

-- Trigram full-text index of file contents (substring search).
-- Contentless: the text itself stays on disk, only the index is stored.
CREATE VIRTUAL TABLE IF NOT EXISTS content_fts USING fts5(
    body, tokenize='trigram', content='', contentless_delete=1
);
"#;

const PRAGMAS: &str = "
PRAGMA synchronous=NORMAL;
PRAGMA temp_store=MEMORY;
PRAGMA cache_size=-65536;
PRAGMA mmap_size=268435456;
PRAGMA foreign_keys=ON;
PRAGMA busy_timeout=5000;
";

/// Cheaply cloneable handle to the database.
#[derive(Clone)]
pub struct Database {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    writer: Mutex<Connection>,
    reader: Mutex<Connection>,
    settings: Mutex<HashMap<String, String>>,
}

impl Database {
    pub fn open(path: impl AsRef<Path>) -> Res<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        let writer = Connection::open(&path).map_err(err)?;
        writer.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
        writer.execute_batch(PRAGMAS).map_err(err)?;

        let version: i64 = writer.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(err)?;
        if version < SCHEMA_VERSION {
            writer
                .execute_batch(&format!("BEGIN; {SCHEMA} PRAGMA user_version={SCHEMA_VERSION}; COMMIT;"))
                .map_err(err)?;
        }

        let reader = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(err)?;
        reader.execute_batch(PRAGMAS).map_err(err)?;

        let mut settings = HashMap::new();
        {
            let mut statement = writer.prepare("SELECT key, value FROM settings").map_err(err)?;
            let rows = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(err)?;
            for row in rows.flatten() {
                settings.insert(row.0, row.1);
            }
        }

        Ok(Self {
            inner: Arc::new(Inner { path, writer: Mutex::new(writer), reader: Mutex::new(reader), settings: Mutex::new(settings) }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// The writer connection. Hold it only for the duration of one transaction.
    pub fn writer(&self) -> MutexGuard<'_, Connection> {
        self.inner.writer.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The read-only connection: thanks to WAL it never waits for the writer.
    pub fn reader(&self) -> MutexGuard<'_, Connection> {
        self.inner.reader.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Refreshes planner statistics and truncates the WAL. Cheap enough to run on exit.
    pub fn optimize(&self) {
        let _ = self.writer().execute_batch("PRAGMA optimize; PRAGMA wal_checkpoint(TRUNCATE);");
    }

    // ---------------------------------------------------------------- settings

    pub fn setting(&self, key: &str) -> Option<String> {
        self.inner.settings.lock().unwrap_or_else(|p| p.into_inner()).get(key).cloned()
    }

    pub fn setting_or(&self, key: &str, fallback: &str) -> String {
        self.setting(key).unwrap_or_else(|| fallback.to_string())
    }

    pub fn setting_bool(&self, key: &str, fallback: bool) -> bool {
        self.setting(key).map(|v| v == "1").unwrap_or(fallback)
    }

    pub fn setting_f32(&self, key: &str, fallback: f32) -> f32 {
        self.setting(key).and_then(|v| v.parse().ok()).unwrap_or(fallback)
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        {
            let mut cache = self.inner.settings.lock().unwrap_or_else(|p| p.into_inner());
            if cache.get(key).map(String::as_str) == Some(value) {
                return;
            }
            cache.insert(key.to_string(), value.to_string());
        }
        let _ = self.writer().execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        );
    }

    pub fn set_setting_bool(&self, key: &str, value: bool) {
        self.set_setting(key, if value { "1" } else { "0" });
    }

    // -------------------------------------------------------- recent solutions

    pub fn recent_solutions(&self, limit: usize) -> Vec<RecentSolution> {
        let reader = self.reader();
        let Ok(mut statement) = reader.prepare(
            "SELECT path, name, last_opened, pinned FROM recent_solutions ORDER BY pinned DESC, last_opened DESC LIMIT ?1",
        ) else {
            return vec![];
        };
        statement
            .query_map([limit as i64], |r| {
                Ok(RecentSolution { path: r.get(0)?, name: r.get(1)?, last_opened: r.get(2)?, pinned: r.get::<_, i64>(3)? != 0 })
            })
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    pub fn touch_recent(&self, path: &str, name: &str) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let _ = self.writer().execute(
            "INSERT INTO recent_solutions(path, name, last_opened) VALUES(?1, ?2, ?3)
             ON CONFLICT(path) DO UPDATE SET name = excluded.name, last_opened = excluded.last_opened",
            params![path, name, now],
        );
    }

    pub fn remove_recent(&self, path: &str) {
        let _ = self.writer().execute("DELETE FROM recent_solutions WHERE path = ?1", [path]);
    }

    pub fn set_recent_pinned(&self, path: &str, pinned: bool) {
        let _ = self.writer().execute("UPDATE recent_solutions SET pinned = ?2 WHERE path = ?1", params![path, pinned as i64]);
    }

    // -------------------------------------------------------- completion usage

    /// How often (and when, in Unix seconds) each completion item was accepted.
    pub fn completion_usage(&self) -> HashMap<String, (u32, i64)> {
        let reader = self.reader();
        let Ok(mut statement) = reader.prepare("SELECT label, uses, last_used FROM completion_usage ORDER BY last_used DESC LIMIT 5000") else {
            return HashMap::new();
        };
        statement
            .query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)? as u32, r.get::<_, i64>(2)?))))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    pub fn record_completion(&self, label: &str, now: i64) {
        let _ = self.writer().execute(
            "INSERT INTO completion_usage(label, uses, last_used) VALUES(?1, 1, ?2)
             ON CONFLICT(label) DO UPDATE SET uses = uses + 1, last_used = excluded.last_used",
            params![label, now],
        );
    }

    // ------------------------------------------------------------ chat sessions

    /// Conversations of a solution, most recent first: (id, title, updated).
    pub fn chat_sessions(&self, solution: &str) -> Vec<(i64, String, i64)> {
        let reader = self.reader();
        let Ok(mut statement) = reader.prepare("SELECT id, title, updated FROM chat_sessions WHERE solution = ?1 ORDER BY updated DESC, id DESC") else {
            return vec![];
        };
        statement.query_map([solution], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// The messages (JSON) of a conversation.
    pub fn chat_messages(&self, id: i64) -> Option<String> {
        self.reader().query_row("SELECT messages FROM chat_sessions WHERE id = ?1", [id], |r| r.get(0)).ok()
    }

    /// Saves a conversation (a new one when `id` is None) and keeps the `keep` most recent of
    /// the solution. Returns its id.
    pub fn save_chat(&self, id: Option<i64>, solution: &str, title: &str, updated: i64, messages: &str, keep: usize) -> Option<i64> {
        let writer = self.writer();
        let id = match id {
            Some(id) => {
                writer.execute("UPDATE chat_sessions SET title = ?2, updated = ?3, messages = ?4 WHERE id = ?1", params![id, title, updated, messages]).ok()?;
                id
            }
            None => {
                writer.execute("INSERT INTO chat_sessions(solution, title, updated, messages) VALUES(?1, ?2, ?3, ?4)", params![solution, title, updated, messages]).ok()?;
                writer.last_insert_rowid()
            }
        };
        let _ = writer.execute(
            "DELETE FROM chat_sessions WHERE solution = ?1 AND id NOT IN (SELECT id FROM chat_sessions WHERE solution = ?1 ORDER BY updated DESC, id DESC LIMIT ?2)",
            params![solution, keep as i64],
        );
        Some(id)
    }

    pub fn delete_chat(&self, id: i64) {
        let _ = self.writer().execute("DELETE FROM chat_sessions WHERE id = ?1", [id]);
    }

    // ------------------------------------------------------------- editor tabs

    pub fn load_tabs(&self, solution: &str) -> Vec<SavedTab> {
        let reader = self.reader();
        let Ok(mut statement) = reader.prepare("SELECT path, caret, is_active FROM editor_tabs WHERE solution = ?1 ORDER BY position") else {
            return vec![];
        };
        statement
            .query_map([solution], |r| Ok(SavedTab { path: r.get(0)?, caret: r.get::<_, i64>(1)? as usize, active: r.get::<_, i64>(2)? != 0 }))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    pub fn save_tabs(&self, solution: &str, tabs: &[SavedTab]) {
        let mut writer = self.writer();
        let Ok(tx) = writer.transaction() else { return };
        let _ = tx.execute("DELETE FROM editor_tabs WHERE solution = ?1", [solution]);
        for (index, tab) in tabs.iter().enumerate() {
            let _ = tx.execute(
                "INSERT OR REPLACE INTO editor_tabs(solution, path, position, caret, is_active) VALUES(?1, ?2, ?3, ?4, ?5)",
                params![solution, tab.path, index as i64, tab.caret as i64, tab.active as i64],
            );
        }
        let _ = tx.commit();
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecentSolution {
    pub path: String,
    pub name: String,
    pub last_opened: i64,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SavedTab {
    pub path: String,
    pub caret: usize,
    pub active: bool,
}

/// Well-known setting keys.
pub mod keys {
    pub const THEME_DARK: &str = "ui.theme.dark";
    pub const THEME_SEED: &str = "ui.theme.seed";
    pub const UI_SCALE: &str = "ui.scale";
    /// Density of the interface: 0 compact, 1 normal, 2 large.
    pub const UI_DENSITY: &str = "ui.density";
    pub const EDITOR_FONT_SIZE: &str = "editor.font.size";
    pub const EDITOR_FORMAT_ON_SAVE: &str = "editor.formatOnSave";
    pub const PREFER_WORKSPACE_SDK: &str = "sdk.preferWorkspace";
    pub const LAST_SOLUTION: &str = "session.lastSolution";
    pub const REOPEN_LAST: &str = "session.reopenLast";
    /// Opening a solution while one is open: "ask", "this" (window) or "new" (window).
    pub const OPEN_SOLUTION_IN: &str = "session.openIn";
    pub const BUILD_CONFIGURATION: &str = "build.configuration";
    /// The publish profile used last, per project (JSON map, `core::publish`).
    pub const PUBLISH_LAST_PROFILE: &str = "publish.lastProfile";
    /// The database server connections of a solution (JSON, no passwords), by its path.
    pub const DB_CONNECTIONS_PREFIX: &str = "db.connections:";
    /// Godot's executable, for the Godot run configurations.
    pub const GODOT_EXECUTABLE: &str = "engines.godot";
    pub const SIDE_WIDTH: &str = "layout.side.width";
    pub const BOTTOM_HEIGHT: &str = "layout.bottom.height";
    /// Save automatically: off, delay (after `AUTO_SAVE_DELAY` seconds without typing), focus
    /// (when NextIDE loses the focus).
    pub const AUTO_SAVE: &str = "files.autoSave";
    pub const AUTO_SAVE_DELAY: &str = "files.autoSaveDelay";
    /// A file changed by another program: ask, reload, keep (NextIDE's version).
    pub const EXTERNAL_CHANGES: &str = "files.externalChanges";
    /// Refactorings (renames, changes of several files) are shown before they are applied.
    pub const REFACTOR_PREVIEW: &str = "refactor.preview";
    /// Where the bottom splits when both of its halves are open (0..1 of its width).
    pub const BOTTOM_SPLIT: &str = "layout.bottom.split";
    /// Size of the debugger's value popup chosen with its grip ("width,height"; empty: default).
    pub const DEBUG_HOVER_SIZE: &str = "debug.hoverSize";
    pub const DISMISSED_RESOURCES: &str = "resources.dismissed";
    pub const THEME_PRESET: &str = "ui.theme.preset";
    pub const COMPLETION_SMART: &str = "editor.completion.smart";
    /// Install the dependencies of a solution (restore) the first time it is opened.
    pub const AUTO_RESTORE: &str = "build.autoRestore";
    /// Prefix of the per-solution flag "its dependencies were installed once".
    pub const RESTORED_PREFIX: &str = "build.restored:";
    /// The run configurations of a solution (JSON), by its path.
    pub const RUN_CONFIGS_PREFIX: &str = "run.configs:";
    /// The name of a solution's selected run configuration, by its path.
    pub const RUN_SELECTED_PREFIX: &str = "run.selected:";
    /// The files opened recently in a solution (JSON, `core::recent`), by its path.
    pub const RECENT_FILES_PREFIX: &str = "recent.files:";
    /// The bookmarks of a solution (JSON, `core::bookmarks`), by its path.
    pub const BOOKMARKS_PREFIX: &str = "bookmarks:";
    /// The folded regions of a solution's files (JSON, `core::folding::SavedFolds`), by its path.
    pub const FOLDS_PREFIX: &str = "folds:";
    /// Soft word wrap: "off", "on" or "prose" (Markdown and text files); fold chevrons in the
    /// gutter: "hover" or "always".
    pub const EDITOR_WORD_WRAP: &str = "editor.wordWrap";
    pub const EDITOR_FOLD_CHEVRONS: &str = "editor.foldChevrons";
    /// Breakpoints, watches and exception filters of a solution (JSON), by its path.
    pub const DEBUG_STATE_PREFIX: &str = "debug.state:";
    /// Values of the locals shown after the lines while debugging (Rider's inline values).
    pub const DEBUG_INLINE_VALUES: &str = "debug.inlineValues";
    pub const UI_FONT: &str = "ui.font";
    pub const EDITOR_FONT: &str = "editor.font";
    pub const TEXT_RENDERING: &str = "text.rendering";
    pub const EDITOR_HOVER_DELAY: &str = "editor.hover.delayMs";
    /// Usages, implementations… above declarations, as in Rider.
    pub const EDITOR_CODE_VISION: &str = "editor.codeVision";
    /// The minimap at the right of the code.
    pub const EDITOR_MINIMAP: &str = "editor.minimap";
    /// The usages of the symbol at the caret get a background.
    pub const EDITOR_HIGHLIGHT_USAGES: &str = "editor.highlightUsages";
    /// The language server's semantic tokens colour the code (over tree-sitter's).
    pub const EDITOR_SEMANTIC_COLORS: &str = "editor.semanticColors";
    /// How opaque the minimap is over the code, in percent.
    pub const EDITOR_MINIMAP_OPACITY: &str = "editor.minimapOpacity";
    /// How a Markdown file opens: 0 editor, 1 editor and preview, 2 preview.
    pub const EDITOR_MARKDOWN_LAYOUT: &str = "editor.markdownLayout";
    /// Font size of the Build, Run and Tools logs (Ctrl + mouse wheel).
    pub const LOG_FONT_SIZE: &str = "ui.log.fontSize";
    /// The integrated terminal: shell program (empty: the default one) and its arguments,
    /// font size, scrollback lines, blinking cursor, IDE shortcuts let through (command names).
    pub const TERMINAL_SHELL: &str = "terminal.shell";
    pub const TERMINAL_SHELL_ARGS: &str = "terminal.shellArgs";
    pub const TERMINAL_FONT_SIZE: &str = "terminal.fontSize";
    pub const TERMINAL_SCROLLBACK: &str = "terminal.scrollback";
    pub const TERMINAL_CURSOR_BLINK: &str = "terminal.cursorBlink";
    pub const TERMINAL_PASSTHROUGH: &str = "terminal.passthrough";
    /// Live templates on; the built-in ones turned off ("language:abbreviation", JSON) and
    /// the user's own (JSON, `core::livetemplates::Template`).
    pub const LIVE_TEMPLATES: &str = "editor.liveTemplates";
    pub const TEMPLATES_DISABLED: &str = "templates.disabled";
    pub const TEMPLATES_USER: &str = "templates.user";
    /// What follows an accepted completion: bits of `completion::Options`.
    pub const COMPLETION_SUFFIX: &str = "editor.completion.suffix";
    /// Inlay hints: bits of `inlay::InlayOptions`.
    pub const INLAY_HINTS: &str = "editor.inlayHints";
    /// The explorer's options: bits of `ExplorerOptions`.
    pub const EXPLORER_OPTIONS: &str = "ui.explorer.options";
    /// Height of the structure under the explorer, and its order (by name or as in the file).
    pub const STRUCTURE_HEIGHT: &str = "ui.structure.height";
    pub const STRUCTURE_SORT: &str = "ui.structure.sort";
    /// Files the Problems window lists: "file", "project" or "all".
    pub const PROBLEMS_SCOPE: &str = "ui.problems.scope";
    /// Severities the Problems window shows (bits: 1 errors, 2 warnings, 4 infos).
    pub const PROBLEMS_SEVERITIES: &str = "ui.problems.severities";
    /// Words of the TODO window ("TODO, FIXME, HACK, BUG, NOTE").
    pub const TODO_PATTERNS: &str = "analysis.todoPatterns";
    /// File ⇄ type renames and namespaces of moved files: "ask", "always" or "never".
    pub const RENAME_TYPE_WITH_FILE: &str = "analysis.renameTypeWithFile";
    pub const RENAME_FILE_WITH_TYPE: &str = "analysis.renameFileWithType";
    pub const NAMESPACE_ON_MOVE: &str = "analysis.namespaceOnMove";
    /// Code cleanup: the user's profiles (JSON), the profile used last, the one run on save.
    pub const CLEANUP_PROFILES: &str = "analysis.cleanupProfiles";
    pub const CLEANUP_LAST_PROFILE: &str = "analysis.cleanupLastProfile";
    pub const CLEANUP_ON_SAVE: &str = "analysis.cleanupOnSave";
    /// Roslyn's background analysis scopes ("openFiles", "fullSolution", "none") and NextIDE's
    /// inspections switched off (bits).
    pub const ANALYZER_SCOPE: &str = "analysis.analyzerScope";
    pub const COMPILER_SCOPE: &str = "analysis.compilerScope";
    pub const DISABLED_INSPECTIONS: &str = "analysis.disabledInspections";
    /// Spell checker: on, identifiers too, the user's words (one per line).
    pub const SPELL_CHECK: &str = "analysis.spellCheck";
    pub const SPELL_IDENTIFIERS: &str = "analysis.spellIdentifiers";
    pub const SPELL_WORDS: &str = "analysis.spellWords";
    pub const EDITOR_HOVER_DELAY_LAST: &str = "editor.hover.lastDelayMs";
    pub const TEXT_CONTRAST: &str = "text.contrast";
    pub const AI_ENABLED: &str = "ai.enabled";
    pub const AI_PROVIDER: &str = "ai.provider";
    pub const AI_BASE_URL: &str = "ai.baseUrl";
    pub const AI_API_KEY: &str = "ai.apiKey";
    pub const AI_MODEL: &str = "ai.model";
    pub const AI_MODE: &str = "ai.mode";
    /// Context size of the chat (tokens, 0 automatic) and the model's thinking level.
    pub const AI_CONTEXT: &str = "ai.context";
    pub const AI_THINKING: &str = "ai.thinking";
    /// The thinking levels offered for each model (JSON: model → ["low", "xhigh"…]).
    pub const AI_MODEL_LEVELS: &str = "ai.modelLevels";
    /// How the OpenAI-compatible provider turns reasoning on (`ai::ThinkingStyle` id), and the
    /// model that reasons when it is a separate one.
    pub const AI_THINKING_STYLE: &str = "ai.thinkingStyle";
    pub const AI_THINKING_MODEL: &str = "ai.thinkingModel";
    /// The context window and longest answer of each model, in tokens: JSON `{ "model": [context, answer] }`.
    pub const AI_MODEL_TOKENS: &str = "ai.modelTokens";
    /// The language AI answers are written in: "ide" (the interface's), "message", or a language name.
    pub const AI_LANGUAGE: &str = "ai.language";
    /// Closing the window keeps NextIDE running in the background (Windows notification area).
    pub const SYSTEM_BACKGROUND: &str = "system.background";
    /// The graphics card the window is drawn with: auto, low-power, high-performance, adapter:<name>.
    pub const RENDER_GPU: &str = "render.gpu";
    /// How often the window is drawn: vsync (the screen's refresh rate), unlimited, or at most
    /// N images per second.
    pub const RENDER_FRAMES: &str = "render.frames";
    /// NextIDE offered in the system's "Open with" for the files it supports.
    pub const SYSTEM_OPEN_WITH: &str = "system.openWith";
    pub const AI_FIM: &str = "ai.fim";
    pub const AI_INLINE: &str = "ai.inline";
    pub const AI_RANK: &str = "ai.rank";
    pub const AI_LOCAL_MODEL: &str = "ai.localModel";
    pub const CHAT_OPEN: &str = "chat.open";
    pub const CHAT_WIDTH: &str = "layout.chat.width";
    /// Sides and floating windows of the tool windows (JSON, see `toollayout`).
    pub const TOOL_LAYOUT: &str = "layout.toolWindows";
    /// The active file is sent with chat requests.
    pub const CHAT_EDITOR_CONTEXT: &str = "chat.editorContext";
    pub const KEYMAP: &str = "ui.keymap";
    /// Interface language: system, en or fr (`i18n::Choice`).
    pub const UI_LANGUAGE: &str = "ui.language";
    /// The user's shortcuts of a keymap preset (`keybindings::settings_key`), JSON.
    pub const KEYMAP_OVERRIDES_PREFIX: &str = "ui.keymap.overrides:";
    /// Plugins switched off (ids), and the solution plugins the user trusts (`dir#fingerprint`), JSON lists.
    pub const PLUGINS_DISABLED: &str = "plugins.disabled";
    pub const PLUGINS_TRUSTED: &str = "plugins.trusted";
    /// Remote window: SSH hosts added by hand (JSON list of `remote::Target`), the target and
    /// folder shown last, the command last run there.
    pub const REMOTE_TARGETS: &str = "remote.targets";
    pub const REMOTE_LAST: &str = "remote.last";
    pub const REMOTE_COMMAND: &str = "remote.command";
    pub const UPDATE_AUTO_CHECK: &str = "update.autoCheck";
    pub const UPDATE_LAST_CHECK: &str = "update.lastCheck";
    /// The version the user went back from: not offered again by the updates (a later one is).
    pub const UPDATE_SKIP: &str = "update.skip";
    pub const UPDATE_SKIPPED: &str = "update.skippedVersion";
    pub const NET_CERTS: &str = "network.certificates";
    pub const NET_CERT_FILE: &str = "network.certificateFile";
    pub const NET_PROXY: &str = "network.proxy";
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A throw-away directory removed when dropped.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let unique = format!(
                "nextide-test-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn file(&self, relative: &str, content: &str) -> PathBuf {
            let full = self.0.join(relative);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, content).unwrap();
            full
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn settings_survive_a_restart() {
        let dir = TempDir::new();
        let file = dir.0.join("nextide.db");
        {
            let db = Database::open(&file).unwrap();
            db.set_setting(keys::THEME_SEED, "#006A6A");
            db.set_setting_bool(keys::THEME_DARK, false);
            db.set_setting(keys::EDITOR_FONT_SIZE, "15.5");
        }
        let db = Database::open(&file).unwrap();
        assert_eq!(db.setting(keys::THEME_SEED).as_deref(), Some("#006A6A"));
        assert!(!db.setting_bool(keys::THEME_DARK, true));
        assert_eq!(db.setting_f32(keys::EDITOR_FONT_SIZE, 0.0), 15.5);
        assert_eq!(db.setting_or("missing", "fallback"), "fallback");
    }

    #[test]
    fn recent_solutions_put_pinned_first_then_most_recent() {
        let dir = TempDir::new();
        let db = Database::open(dir.0.join("nextide.db")).unwrap();
        db.touch_recent("/a/A.sln", "A");
        std::thread::sleep(std::time::Duration::from_millis(5));
        db.touch_recent("/b/B.sln", "B");
        assert_eq!(db.recent_solutions(10).iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["B", "A"]);
        db.set_recent_pinned("/a/A.sln", true);
        let list = db.recent_solutions(10);
        assert_eq!(list[0].name, "A");
        assert!(list[0].pinned);
        db.remove_recent("/a/A.sln");
        assert_eq!(db.recent_solutions(10).len(), 1);
    }

    #[test]
    fn completion_usage_is_counted() {
        let dir = TempDir::new();
        let db = Database::open(dir.0.join("nextide.db")).unwrap();
        db.record_completion("WriteLine", 10);
        db.record_completion("WriteLine", 20);
        db.record_completion("Greet", 15);
        let usage = db.completion_usage();
        assert_eq!(usage["WriteLine"], (2, 20));
        assert_eq!(usage["Greet"], (1, 15));
    }

    #[test]
    fn databases_from_older_versions_are_upgraded() {
        let dir = TempDir::new();
        let file = dir.0.join("nextide.db");
        {
            let connection = Connection::open(&file).unwrap();
            connection.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID; INSERT INTO settings VALUES('ui.theme.dark', '0'); PRAGMA user_version=1;").unwrap();
        }
        let db = Database::open(&file).unwrap();
        assert!(!db.setting_bool(keys::THEME_DARK, true));
        db.record_completion("x", 1);
        assert_eq!(db.completion_usage().len(), 1);
    }

    #[test]
    fn editor_tabs_round_trip_in_order() {
        let dir = TempDir::new();
        let db = Database::open(dir.0.join("nextide.db")).unwrap();
        db.save_tabs("/s.sln", &[
            SavedTab { path: "/b.cs".into(), caret: 10, active: false },
            SavedTab { path: "/a.cs".into(), caret: 3, active: true },
        ]);
        db.save_tabs("/other.sln", &[SavedTab { path: "/z.cs".into(), caret: 0, active: true }]);
        let tabs = db.load_tabs("/s.sln");
        assert_eq!(tabs.iter().map(|t| t.path.as_str()).collect::<Vec<_>>(), ["/b.cs", "/a.cs"]);
        assert!(tabs[1].active);
        assert_eq!(tabs[1].caret, 3);
    }

    #[test]
    fn chat_sessions_are_kept_per_solution() {
        let dir = TempDir::new();
        let db = Database::open(dir.0.join("nextide.db")).unwrap();
        let first = db.save_chat(None, "/s.sln", "First", 10, "[]", 2).unwrap();
        let second = db.save_chat(None, "/s.sln", "Second", 20, "[1]", 2).unwrap();
        db.save_chat(None, "/other.sln", "Elsewhere", 5, "[]", 2).unwrap();
        assert_eq!(db.chat_sessions("/s.sln").iter().map(|s| s.1.as_str()).collect::<Vec<_>>(), ["Second", "First"]);
        assert_eq!(db.save_chat(Some(first), "/s.sln", "First again", 30, "[2]", 2), Some(first));
        assert_eq!(db.chat_sessions("/s.sln")[0], (first, "First again".to_string(), 30));
        assert_eq!(db.chat_messages(first).as_deref(), Some("[2]"));
        db.save_chat(None, "/s.sln", "Third", 40, "[]", 2).unwrap();
        let titles: Vec<_> = db.chat_sessions("/s.sln").into_iter().map(|s| s.1).collect();
        assert_eq!(titles, ["Third", "First again"], "only the most recent are kept");
        assert!(db.chat_messages(second).is_none());
        db.delete_chat(first);
        assert_eq!(db.chat_sessions("/s.sln").len(), 1);
        assert_eq!(db.chat_sessions("/other.sln").len(), 1);
    }
}
