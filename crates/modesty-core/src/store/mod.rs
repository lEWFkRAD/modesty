//! Async-safe SQLite + FTS5 session store organized into logical repositories:
//! - [`sessions`]: session lifecycle, messages, FTS5 search, scope/persona/external_key
//! - [`sentinel`]: ambient sentinel cases, deduplication, and dismissal suppression
//! - [`loops`]: scoped open loops, commitments, and automatic staleness decay
//! - [`todos`]: per-session todo checklist persistence
//! - [`prompt_pins`]: notes pinned into earlier messages, kept across restarts
//! - [`project_work`]: the goal, the steps and the notes of projects that Modesty works on
//! - [`assets`]: the pieces of work Modesty makes, with versions and stored copies
//! - [`transcript`]: the chat view of a session, in pages, with pictures as references
//! - [`widgets`]: what the widgets on the user's phones show
//! - [`subagents`]: durable subagent run trace & restart reconciliation
//!
//! All synchronous `rusqlite` calls run on Tokio's blocking thread pool via
//! [`SessionStore::with_conn`] so async worker threads are never blocked by WAL
//! checkpoints or `busy_timeout`.

mod assets;
mod loops;
mod project_work;
mod prompt_pins;
mod sentinel;
mod sessions;
mod subagent_owner;
mod subagent_requests;
mod subagents;
mod todos;
mod transcript;
mod turn_activity;
mod widgets;

pub use assets::{
    asset_group_for_kind, legacy_artifact_id, Asset, AssetBody, AssetContent, AssetCraft,
    AssetQuery, AssetVersion, CraftSource, CraftStep, CraftUse, MAX_ASSET_BLOB_BYTES,
};
pub use loops::{NewOpenLoop, OpenLoop};
pub use project_work::{Step, StepState, Work, WorkNote, WorkState};
pub use sentinel::SentinelSuppressionRule;
pub(crate) use sessions::derive_session_title_from_prompt;
pub(crate) use subagent_requests::{RunOwner, SubagentMessage};
pub(crate) use subagents::SubagentSnapshot;
pub use transcript::{
    ChatAttachment, ChatImage, ChatPage, ChatPageRequest, ChatRow, ChatSummary, MessageImage,
};
pub(crate) use turn_activity::{SubagentRecord, TurnRecord, CUT_OFF};
pub use widgets::{WidgetInfo, WidgetRecord};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use subagent_owner::SubagentOwners;

/// Add a column to an existing table, tolerating only the expected "duplicate column name"
/// error from re-running schema initialization. Every other SQLite error is propagated so real
/// migration failures are never silently swallowed.
fn migrate_add_column(conn: &Connection, table: &str, column: &str, col_type: &str) -> Result<()> {
    let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {col_type}");
    match conn.execute(&sql, []) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("duplicate column name") => Ok(()),
        Err(e) => Err(e.into()),
    }
}

// ---------------------------------------------------------------------------
// Messages / sessions
// ---------------------------------------------------------------------------

pub use modesty_llm::ChatMessage;

/// Maximum length (in Unicode scalar values) stored for a session's client origin label.
pub(crate) const MAX_SESSION_ORIGIN_CHARS: usize = 128;

/// Clean an optional client-supplied session origin label (e.g. machine hostname).
/// Strips control characters, collapses whitespace, caps length, and returns `None` when empty.
pub fn normalize_session_origin(raw: Option<&str>) -> Option<String> {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw?.chars() {
        if ch.is_control() {
            if ch.is_whitespace() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        out.push(ch);
        prev_space = false;
    }
    let capped: String = out.trim().chars().take(MAX_SESSION_ORIGIN_CHARS).collect();
    let trimmed = capped.trim_end();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// External key of the one persistent chat that the apps pin and open to.
pub const MAIN_SESSION_KEY: &str = "modesty:main";
/// Title the Main chat is created with.
pub const MAIN_SESSION_TITLE: &str = "Main";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: usize,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    /// Put away by the owner: kept in full, but out of the lists of chats.
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSearchHit {
    pub turn: usize,
    pub message_index: usize,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub created_at: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTurnTocEntry {
    pub turn: usize,
    pub created_at: String,
    pub user_preview: String,
    pub assistant_preview: String,
    pub tool_outputs: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMessageEntry {
    pub index: usize,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub created_at: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTurnEntry {
    pub turn: usize,
    pub created_at: String,
    pub messages: Vec<SessionMessageEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReadResult {
    pub mode: String,
    pub total_turns: usize,
    pub total_messages: usize,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toc: Vec<SessionTurnTocEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<SessionTurnEntry>,
}

// ---------------------------------------------------------------------------
// Session store (SQLite + FTS5) backed by spawn_blocking
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct SessionStore {
    pub(crate) conn: Arc<Mutex<Connection>>,
    /// Dedicated read-only WAL connection used for read-heavy queries (session lists,
    /// FTS search, message hydration) so they never contend with appends on `conn`.
    /// `None` for `:memory:` stores and whenever the read-only open fails.
    pub(crate) reader: Option<Arc<Mutex<Connection>>>,
    /// Base data directory (parent of `sessions.db`); image attachments are offloaded under
    /// `<data_dir>/attachments/<session_id>/`. `None` for in-memory stores.
    pub(crate) data_dir: Arc<Option<PathBuf>>,
    /// Marks the subagent rows this process runs, and tells whether another row's owner is alive.
    pub(crate) subagent_owners: Arc<SubagentOwners>,
}

impl SessionStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        Self::init_schema(&conn)?;
        let reader = match Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(rconn) => {
                // Read-only pragmas only: journal_mode / checkpoints would fail on a RO handle.
                let _ = rconn.execute_batch(
                    "PRAGMA busy_timeout = 5000;
                     PRAGMA temp_store = MEMORY;
                     PRAGMA cache_size = -8000;",
                );
                Some(Arc::new(Mutex::new(rconn)))
            }
            Err(_) => None,
        };
        let data_dir = path.parent().map(|p| {
            if p.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                p.to_path_buf()
            }
        });
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            reader,
            subagent_owners: Arc::new(SubagentOwners::new(data_dir.as_deref())),
            data_dir: Arc::new(data_dir),
        })
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            reader: None,
            data_dir: Arc::new(None),
            subagent_owners: Arc::new(SubagentOwners::new(None)),
        })
    }

    /// Execute a synchronous SQLite closure on Tokio's blocking pool so async worker
    /// threads are never stalled by SQLite I/O or `busy_timeout`.
    pub(crate) async fn with_conn<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut guard)
        })
        .await
        .context("session store blocking task panicked")?
    }

    /// Execute a read-only SQLite closure on the dedicated WAL reader connection (falling
    /// back to the writer for `:memory:` DBs) so long FTS/list queries never block appends.
    pub(crate) async fn with_reader<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        match &self.reader {
            Some(reader) => {
                let conn = Arc::clone(reader);
                tokio::task::spawn_blocking(move || {
                    let mut guard = conn.lock().unwrap_or_else(|e| e.into_inner());
                    f(&mut guard)
                })
                .await
                .context("session store reader task panicked")?
            }
            None => self.with_conn(f).await,
        }
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -8000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                reasoning_content TEXT,
                tool_call_id TEXT,
                name TEXT,
                tool_calls TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id)
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session_id ON messages(session_id, id);
            CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC);
            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                content,
                content='messages',
                content_rowid='id'
            );
            CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
            END;
            CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
            END;
            CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
                INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
            END;
            CREATE TABLE IF NOT EXISTS sentinel_cases (
                id TEXT PRIMARY KEY,
                issue_hash TEXT NOT NULL,
                source TEXT NOT NULL,
                title TEXT NOT NULL,
                summary TEXT NOT NULL,
                proof TEXT NOT NULL,
                repo_path TEXT,
                diff TEXT,
                severity TEXT NOT NULL DEFAULT 'warn',
                status TEXT NOT NULL DEFAULT 'open',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                resolution_note TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_sentinel_hash ON sentinel_cases(issue_hash, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sentinel_status ON sentinel_cases(status, updated_at DESC);
            CREATE TABLE IF NOT EXISTS session_todos (
                session_id TEXT PRIMARY KEY,
                items_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS deleted_sessions (
                session_id TEXT PRIMARY KEY,
                deleted_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS session_compactions (
                session_id TEXT PRIMARY KEY,
                through_message_id INTEGER NOT NULL,
                messages_json TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );
            CREATE TABLE IF NOT EXISTS subagent_runs (
                id TEXT PRIMARY KEY,
                parent_session_id TEXT NOT NULL,
                scope TEXT,
                info_json TEXT NOT NULL,
                events_json TEXT NOT NULL,
                messages_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_subagent_runs_session ON subagent_runs(parent_session_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_subagent_runs_updated ON subagent_runs(updated_at DESC);
            CREATE TABLE IF NOT EXISTS open_loops (
                id TEXT PRIMARY KEY,
                dedupe_key TEXT NOT NULL,
                owner TEXT,
                scope TEXT NOT NULL DEFAULT 'default',
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                detail TEXT NOT NULL,
                source_session_id TEXT,
                priority TEXT NOT NULL DEFAULT 'normal',
                status TEXT NOT NULL DEFAULT 'open',
                due_at TEXT,
                stale_after TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_open_loops_status ON open_loops(status, scope, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_open_loops_dedupe ON open_loops(dedupe_key, status);
            CREATE TABLE IF NOT EXISTS sentinel_suppression (
                rule_key TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                dismiss_count INTEGER NOT NULL DEFAULT 0,
                approve_count INTEGER NOT NULL DEFAULT 0,
                last_dismissed_at TEXT,
                last_approved_at TEXT,
                muted_until TEXT,
                auto_demoted INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );",
        )?;
        conn.execute_batch(assets::ASSETS_SCHEMA)?;
        conn.execute_batch(widgets::WIDGETS_SCHEMA)?;
        conn.execute_batch(project_work::PROJECT_WORK_SCHEMA)?;
        conn.execute_batch(prompt_pins::PROMPT_PINS_SCHEMA)?;
        conn.execute_batch(subagent_requests::SUBAGENT_REQUESTS_SCHEMA)?;
        conn.execute_batch(turn_activity::TURN_ACTIVITY_SCHEMA)?;
        migrate_add_column(conn, "messages", "reasoning_content", "TEXT")?;
        migrate_add_column(conn, "messages", "images", "TEXT")?;
        migrate_add_column(conn, "sessions", "scope", "TEXT")?;
        migrate_add_column(conn, "sessions", "persona", "TEXT")?;
        migrate_add_column(conn, "sessions", "external_key", "TEXT")?;
        migrate_add_column(conn, "sessions", "origin", "TEXT")?;
        migrate_add_column(conn, "sessions", "archived_at", "TEXT")?;
        migrate_add_column(conn, "messages", "tir_hops", "TEXT")?;
        transcript::init_schema(conn)?;
        migrate_add_column(conn, "subagent_runs", "owner_id", "TEXT")?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_sessions_external_key ON sessions(external_key)",
            [],
        )?;
        // Only names: whatever goes wrong here must not keep the chats closed.
        match sessions::name_chats_after_their_subject(conn) {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} chats called after a greeting have a real name now"),
            Err(e) => tracing::warn!("could not rename chats called after a greeting: {e:#}"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_add_column_is_idempotent_on_duplicate_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE sample (id INTEGER PRIMARY KEY)", [])
            .unwrap();
        migrate_add_column(&conn, "sample", "extra", "TEXT").unwrap();
        migrate_add_column(&conn, "sample", "extra", "TEXT").unwrap();
        let mut stmt = conn.prepare("PRAGMA table_info(sample)").unwrap();
        let columns: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(columns.contains(&"extra".to_string()));
    }

    #[test]
    fn migrate_add_column_surfaces_real_sqlite_errors() {
        let conn = Connection::open_in_memory().unwrap();
        let err = migrate_add_column(&conn, "missing_table", "extra", "TEXT").unwrap_err();
        assert!(
            err.to_string().contains("no such table"),
            "unexpected error: {err}"
        );
    }
}
