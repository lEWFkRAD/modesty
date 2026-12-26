//! Durable subagent run persistence repository over [`SessionStore`].

use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use rusqlite::params;

use crate::subagents::{
    subagent_is_active_status, SubagentDetail, SubagentInfo, SubagentTraceEvent,
};

use super::{ChatMessage, SessionStore};

impl SessionStore {
    pub async fn save_subagent_run(
        &self,
        info: &SubagentInfo,
        events: &[SubagentTraceEvent],
        messages: &[ChatMessage],
    ) -> Result<()> {
        let now = if info.updated_at.is_empty() {
            Utc::now().to_rfc3339()
        } else {
            info.updated_at.clone()
        };
        let info_json = serde_json::to_string(info)?;
        let events_json = serde_json::to_string(events)?;
        let messages_json = serde_json::to_string(messages)?;
        let id = info.id.clone();
        let parent_session_id = info.parent_session_id.clone();
        let scope = info.scope.clone();
        let active = subagent_is_active_status(&info.status);
        let owners = Arc::clone(&self.subagent_owners);
        self.with_conn(move |conn| {
            let owner_id = if active { owners.claim() } else { None };
            // Guard against out-of-order async tokio::spawn persists (e.g., an earlier
            // sync_messages snapshot with status="running" landing after finish() already
            // wrote status="done" with a newer updated_at timestamp).
            conn.execute(
                "INSERT INTO subagent_runs(id, parent_session_id, scope, info_json, events_json, messages_json, updated_at, owner_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                   parent_session_id = excluded.parent_session_id,
                   scope = excluded.scope,
                   info_json = excluded.info_json,
                   events_json = excluded.events_json,
                   messages_json = excluded.messages_json,
                   updated_at = excluded.updated_at,
                   owner_id = excluded.owner_id
                 WHERE excluded.updated_at >= subagent_runs.updated_at",
                params![
                    id,
                    parent_session_id,
                    scope,
                    info_json,
                    events_json,
                    messages_json,
                    now,
                    owner_id
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn load_subagent_run(&self, id: &str) -> Result<Option<SubagentDetail>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let res = conn.query_row(
                "SELECT info_json, events_json, messages_json FROM subagent_runs WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            );
            match res {
                Ok((info_raw, events_raw, msgs_raw)) => {
                    let info = serde_json::from_str::<SubagentInfo>(&info_raw)?;
                    let events = serde_json::from_str::<Vec<SubagentTraceEvent>>(&events_raw)
                        .unwrap_or_default();
                    let messages =
                        serde_json::from_str::<Vec<ChatMessage>>(&msgs_raw).unwrap_or_default();
                    Ok(Some(SubagentDetail {
                        info,
                        events,
                        messages,
                        live_reasoning: String::new(),
                        live_content: String::new(),
                    }))
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn list_subagent_runs(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SubagentInfo>> {
        let session_id = session_id.map(ToString::to_string);
        let lim = limit.clamp(1, 200) as i64;
        self.with_conn(move |conn| {
            let mut out = Vec::new();
            if let Some(sid) = session_id {
                let mut stmt = conn.prepare(
                    "SELECT info_json FROM subagent_runs WHERE parent_session_id = ?1 ORDER BY updated_at DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![sid, lim], |r| r.get::<_, String>(0))?;
                for raw in rows.flatten() {
                    if let Ok(info) = serde_json::from_str::<SubagentInfo>(&raw) {
                        out.push(info);
                    }
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT info_json FROM subagent_runs ORDER BY updated_at DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![lim], |r| r.get::<_, String>(0))?;
                for raw in rows.flatten() {
                    if let Ok(info) = serde_json::from_str::<SubagentInfo>(&raw) {
                        out.push(info);
                    }
                }
            }
            Ok(out)
        })
        .await
    }

    /// Mark subagents as interrupted when the process that ran them has ended. Rows of a process
    /// that is still alive, such as the gateway while `modesty ask` starts, stay as they are.
    pub async fn reconcile_interrupted_subagents(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let owners = Arc::clone(&self.subagent_owners);
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, info_json, owner_id FROM subagent_runs WHERE info_json LIKE '%\"status\":\"running\"%' OR info_json LIKE '%\"status\":\"paused\"%'",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<(String, String, Option<String>)>>>()?;
            drop(stmt);
            let mut count = 0usize;
            for (id, raw, owner_id) in rows {
                let Ok(mut info) = serde_json::from_str::<SubagentInfo>(&raw) else {
                    continue;
                };
                if !subagent_is_active_status(&info.status)
                    || !owners.has_ended(owner_id.as_deref())
                {
                    continue;
                }
                info.status = "interrupted".to_string();
                info.last_activity = "interrupted by restart".to_string();
                info.updated_at = now.clone();
                if info.summary.is_empty() {
                    info.summary = "Subagent was interrupted when Modesty restarted. Send a follow-up message to resume it.".to_string();
                }
                // Write only if the row is unchanged, because another process may have resumed
                // this subagent since the row was read.
                count += conn.execute(
                    "UPDATE subagent_runs SET info_json = ?1, updated_at = ?2, owner_id = NULL
                     WHERE id = ?3 AND info_json = ?4 AND owner_id IS ?5",
                    params![serde_json::to_string(&info)?, now, id, raw, owner_id],
                )?;
            }
            owners.sweep()?;
            Ok(count)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rusqlite::Connection;

    use super::*;

    // Locks belong to an open file, not to a process, so two stores on one data directory behave
    // like two processes, and dropping a store behaves like the end of its process.
    fn open(dir: &Path) -> SessionStore {
        SessionStore::open(&dir.join("sessions.db")).unwrap()
    }

    fn info(id: &str, status: &str) -> SubagentInfo {
        serde_json::from_value(serde_json::json!({
            "id": id, "parent_session_id": "sess-1", "role": "research", "persona": "research",
            "read_only": true, "status": status, "elapsed_ms": 1, "tir_hops": 0,
            "prompt_preview": "", "summary": "",
        }))
        .unwrap()
    }

    async fn save(store: &SessionStore, id: &str, status: &str) {
        store
            .save_subagent_run(&info(id, status), &[], &[])
            .await
            .unwrap();
    }

    async fn status(store: &SessionStore, id: &str) -> String {
        let run = store.load_subagent_run(id).await.unwrap();
        run.unwrap().info.status
    }

    fn owner_files(dir: &Path) -> usize {
        std::fs::read_dir(dir.join("subagent-owners")).map_or(0, |d| d.count())
    }

    #[tokio::test]
    async fn reconcile_leaves_subagents_of_a_live_process_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let gateway = open(tmp.path());
        save(&gateway, "sub-run", "running").await;
        save(&gateway, "sub-pause", "paused").await;

        let ask = open(tmp.path());
        assert_eq!(ask.reconcile_interrupted_subagents().await.unwrap(), 0);
        assert_eq!(gateway.reconcile_interrupted_subagents().await.unwrap(), 0);
        assert_eq!(status(&ask, "sub-run").await, "running");
        assert_eq!(status(&ask, "sub-pause").await, "paused");
        assert_eq!(owner_files(tmp.path()), 1);

        save(&gateway, "sub-run", "done").await;
        assert_eq!(status(&ask, "sub-run").await, "done");
    }

    #[tokio::test]
    async fn reconcile_marks_subagents_of_an_ended_process_only() {
        let tmp = tempfile::tempdir().unwrap();
        let tui = open(tmp.path());
        save(&tui, "sub-tui", "running").await;
        let gateway = open(tmp.path());
        save(&gateway, "sub-old", "running").await;
        drop(gateway);

        let restarted = open(tmp.path());
        save(&restarted, "sub-new", "running").await;
        assert_eq!(
            restarted.reconcile_interrupted_subagents().await.unwrap(),
            1
        );
        assert_eq!(status(&restarted, "sub-old").await, "interrupted");
        assert_eq!(status(&restarted, "sub-new").await, "running");
        assert_eq!(status(&restarted, "sub-tui").await, "running");
    }

    #[tokio::test]
    async fn reconcile_marks_a_crashed_owner_and_removes_its_file() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        save(&store, "sub-crash", "running").await;
        // A crash leaves the file behind without a lock.
        let crashed = uuid::Uuid::new_v4().to_string();
        let file = tmp
            .path()
            .join("subagent-owners")
            .join(format!("{crashed}.lock"));
        std::fs::write(&file, b"").unwrap();
        store
            .with_conn(move |conn| {
                conn.execute("UPDATE subagent_runs SET owner_id = ?1", params![crashed])?;
                Ok(())
            })
            .await
            .unwrap();

        // Two processes that start together: each row is marked once, by either of them.
        let (a, b) = (open(tmp.path()), open(tmp.path()));
        let (x, y) = tokio::join!(
            a.reconcile_interrupted_subagents(),
            b.reconcile_interrupted_subagents()
        );
        assert_eq!(x.unwrap() + y.unwrap(), 1);
        assert_eq!(status(&a, "sub-crash").await, "interrupted");
        assert!(!file.exists());
        assert_eq!(owner_files(tmp.path()), 1);
    }

    #[tokio::test]
    async fn subagent_rows_stay_compatible_with_older_builds() {
        let tmp = tempfile::tempdir().unwrap();
        let old = Connection::open(tmp.path().join("sessions.db")).unwrap();
        old.execute_batch(
            "CREATE TABLE subagent_runs (
                id TEXT PRIMARY KEY, parent_session_id TEXT NOT NULL, scope TEXT,
                info_json TEXT NOT NULL, events_json TEXT NOT NULL,
                messages_json TEXT NOT NULL, updated_at TEXT NOT NULL
            );",
        )
        .unwrap();
        let old_save = |id: &str| {
            old.execute(
                "INSERT INTO subagent_runs(id, parent_session_id, scope, info_json, events_json, messages_json, updated_at)
                 VALUES (?1, 'sess-1', NULL, ?2, '[]', '[]', '')",
                params![id, serde_json::to_string(&info(id, "running")).unwrap()],
            )
            .unwrap();
        };
        old_save("sub-before-upgrade");
        let store = open(tmp.path());
        // The older build still writes to the upgraded database.
        old_save("sub-after-upgrade");

        assert_eq!(store.reconcile_interrupted_subagents().await.unwrap(), 2);
        assert_eq!(status(&store, "sub-before-upgrade").await, "interrupted");
        assert_eq!(status(&store, "sub-after-upgrade").await, "interrupted");
    }
}
