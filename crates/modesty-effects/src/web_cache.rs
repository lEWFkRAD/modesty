//! SQLite 15-minute web search and fetch cache (`~/.modesty/web_cache.db`).

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
#[cfg(unix)]
use std::fs;
use std::path::Path;
use std::sync::Mutex;

// ---------------------------------------------------------------------------
// SQLite 15-Minute Web Cache (~/.modesty/web_cache.db)
// ---------------------------------------------------------------------------

pub const WEB_CACHE_TTL_SECS: i64 = 900;
const WEB_CACHE_PRUNE_AGE_SECS: i64 = 86_400;

pub struct WebCache {
    conn: Mutex<Connection>,
}

impl WebCache {
    fn init(conn: Connection) -> Result<Self> {
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS web_cache (
                cache_key TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_web_cache_created_at ON web_cache(created_at);",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let p = path.as_ref();
        let conn = Connection::open(p).context("opening web cache")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
        }
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("opening in-memory web cache")?;
        Self::init(conn)
    }

    pub fn get(&self, key: &str, ttl_secs: i64) -> Option<String> {
        if ttl_secs <= 0 {
            return None;
        }
        let now = Utc::now().timestamp();
        let cutoff = now.saturating_sub(ttl_secs);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare_cached("SELECT payload, created_at FROM web_cache WHERE cache_key = ?1")
            .ok()?;
        let row: Option<(String, i64)> = stmt
            .query_row(params![key], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok();
        match row {
            Some((payload, created_at)) if created_at > cutoff => Some(payload),
            _ => None,
        }
    }

    pub fn put(&self, key: &str, kind: &str, payload: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        let prune_before = now.saturating_sub(WEB_CACHE_PRUNE_AGE_SECS);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT OR REPLACE INTO web_cache (cache_key, kind, payload, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![key, kind, payload, now],
        )?;
        if let Err(err) = conn.execute(
            "DELETE FROM web_cache WHERE created_at < ?1",
            params![prune_before],
        ) {
            eprintln!("modesty-effects: web_cache age prune failed: {err}");
        }
        // Cap total web_cache rows to prevent unbounded disk growth.
        if let Err(err) = conn.execute(
            "DELETE FROM web_cache WHERE cache_key NOT IN (SELECT cache_key FROM web_cache ORDER BY created_at DESC LIMIT 2000)",
            [],
        ) {
            eprintln!("modesty-effects: web_cache size-cap prune failed: {err}");
        }
        Ok(())
    }

    pub fn prune_older_than(&self, max_age_secs: i64) -> Result<usize> {
        let cutoff = Utc::now().timestamp().saturating_sub(max_age_secs);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let deleted = conn.execute(
            "DELETE FROM web_cache WHERE created_at < ?1",
            params![cutoff],
        )?;
        Ok(deleted)
    }

    #[cfg(test)]
    pub(crate) fn put_with_timestamp(
        &self,
        key: &str,
        kind: &str,
        payload: &str,
        created_at: i64,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT OR REPLACE INTO web_cache (cache_key, kind, payload, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![key, kind, payload, created_at],
        )?;
        Ok(())
    }
}
