//! Session todos persistence repository over [`SessionStore`].

use anyhow::Result;
use chrono::{Duration, Utc};
use rusqlite::params;

use crate::events::TodoItem;

use super::SessionStore;

/// Unfinished todo items left open in an idle session (used by `TodosSensor`).
#[derive(Debug, Clone)]
pub struct IdleSessionTodos {
    pub session_id: String,
    pub session_title: String,
    pub scope: String,
    pub updated_at: String,
    pub pending_items: Vec<TodoItem>,
}

impl SessionStore {
    pub async fn save_session_todos(&self, session_id: &str, items: &[TodoItem]) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let items_json = serde_json::to_string(items)?;
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO session_todos(session_id, items_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(session_id) DO UPDATE SET items_json = excluded.items_json, updated_at = excluded.updated_at",
                params![session_id, items_json, now],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_session_todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let res = conn.query_row(
                "SELECT items_json FROM session_todos WHERE session_id = ?1",
                params![session_id],
                |r| r.get::<_, String>(0),
            );
            match res {
                Ok(raw) => Ok(serde_json::from_str::<Vec<TodoItem>>(&raw).unwrap_or_default()),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Vec::new()),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn clear_session_todos(&self, session_id: &str) -> Result<()> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM session_todos WHERE session_id = ?1",
                params![session_id],
            )?;
            Ok(())
        })
        .await
    }

    /// Find sessions idle for at least `idle_hours` that still have unfinished (`pending`/`in_progress`) todos.
    pub async fn list_idle_unfinished_todos(
        &self,
        idle_hours: i64,
        limit: usize,
    ) -> Result<Vec<IdleSessionTodos>> {
        let cutoff = (Utc::now() - Duration::hours(idle_hours.max(1))).to_rfc3339();
        let lim = limit.clamp(1, 50) as i64;
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT t.session_id, COALESCE(s.title, t.session_id), COALESCE(s.scope, 'default'),
                        t.items_json, t.updated_at
                 FROM session_todos t
                 LEFT JOIN sessions s ON s.id = t.session_id
                 WHERE t.updated_at < ?1
                 ORDER BY t.updated_at DESC
                 LIMIT ?2",
            )?;
            let mut out = Vec::new();
            let rows = stmt.query_map(params![cutoff, lim], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for row in rows {
                let (session_id, session_title, scope, items_json, updated_at) = row?;
                let items: Vec<TodoItem> =
                    serde_json::from_str(&items_json).unwrap_or_default();
                let pending: Vec<TodoItem> = items
                    .into_iter()
                    .filter(|i| {
                        let st = i.status.trim().to_ascii_lowercase();
                        st != "done" && st != "completed" && st != "skipped"
                    })
                    .collect();
                if !pending.is_empty() {
                    out.push(IdleSessionTodos {
                        session_id,
                        session_title,
                        scope,
                        updated_at,
                        pending_items: pending,
                    });
                }
            }
            Ok(out)
        })
        .await
    }

    /// Run SQLite `PRAGMA integrity_check` on `sessions.db` (used by Tier-2 `backup_verify`).
    pub async fn check_integrity(&self) -> Result<(bool, String)> {
        self.with_conn(move |conn| {
            let msg: String = conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
            let ok = msg.trim().eq_ignore_ascii_case("ok");
            Ok((ok, msg))
        })
        .await
    }

    /// Run `PRAGMA optimize` and rebuild FTS5 integrity check (used by Tier-2 `index_refresh`).
    pub async fn optimize_and_verify_fts(&self) -> Result<String> {
        self.with_conn(move |conn| {
            conn.execute_batch(
                "INSERT INTO messages_fts(messages_fts) VALUES('integrity-check');
                 PRAGMA optimize;",
            )?;
            Ok("FTS5 integrity-check + PRAGMA optimize ok".to_string())
        })
        .await
    }
}
