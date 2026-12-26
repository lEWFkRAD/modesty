//! Durable subagent run persistence repository over [`SessionStore`].

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::subagents::{
    subagent_is_active_status, SubagentDetail, SubagentInfo, SubagentTraceEvent,
};

use super::subagent_owner::SubagentOwners;
use super::{ChatMessage, SessionStore};

/// How long a deleted chat is remembered. No subagent runs nearly that long.
const DELETED_CHAT_DAYS: i64 = 30;

/// The full state of a subagent, as it is stored.
pub(crate) struct SubagentSnapshot {
    pub(crate) info: SubagentInfo,
    pub(crate) events: Vec<SubagentTraceEvent>,
    pub(crate) messages: Vec<ChatMessage>,
}

/// Inside `delete_session`'s transaction: drop what the subagents of the chat did.
pub(super) fn delete_subagent_runs(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
) -> Result<usize> {
    for table in ["subagent_requests", "subagent_messages"] {
        tx.execute(
            &format!(
                "DELETE FROM {table} WHERE subagent_id IN
                    (SELECT id FROM subagent_runs WHERE parent_session_id = ?1)"
            ),
            params![session_id],
        )?;
    }
    Ok(tx.execute(
        "DELETE FROM subagent_runs WHERE parent_session_id = ?1",
        params![session_id],
    )?)
}

pub(super) fn write_subagent_run(
    conn: &Connection,
    owners: &SubagentOwners,
    run: &SubagentSnapshot,
) -> Result<()> {
    let info = &run.info;
    let updated_at = if info.updated_at.is_empty() {
        Utc::now().to_rfc3339()
    } else {
        info.updated_at.clone()
    };
    let owner_id = if subagent_is_active_status(&info.status) {
        owners.claim()
    } else {
        None
    };
    // Writes can arrive out of order, for example a snapshot with status "running" after the end
    // of the run, so an older one never replaces a newer one. A subagent that ends after its chat
    // was deleted must not come back.
    conn.execute(
        "INSERT INTO subagent_runs(id, parent_session_id, scope, info_json, events_json, messages_json, updated_at, owner_id)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
         WHERE NOT EXISTS (SELECT 1 FROM deleted_sessions WHERE session_id = ?2)
            OR EXISTS (SELECT 1 FROM sessions WHERE id = ?2)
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
            info.id,
            info.parent_session_id,
            info.scope,
            serde_json::to_string(info)?,
            serde_json::to_string(&run.events)?,
            serde_json::to_string(&run.messages)?,
            updated_at,
            owner_id
        ],
    )?;
    Ok(())
}

/// A subagent this process has taken over to run it. Dropping the claim before [`Self::keep`] gives
/// the row back, also when the caller goes away while the claim is being written.
pub(crate) struct SubagentClaim {
    /// The stored run as it was before the claim.
    pub(crate) info: SubagentInfo,
    pub(crate) messages: Vec<ChatMessage>,
    undo: Option<ClaimUndo>,
}

struct ClaimUndo {
    store: SessionStore,
    info_json: String,
    updated_at: String,
    owner_id: Option<String>,
    claimed_at: String,
}

impl SubagentClaim {
    /// The subagent has started, so the row stays with this process.
    pub(crate) fn keep(mut self) {
        self.undo = None;
    }
}

impl Drop for SubagentClaim {
    fn drop(&mut self) {
        let Some(undo) = self.undo.take() else {
            return;
        };
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let id = self.info.id.clone();
        rt.spawn(async move {
            let store = undo.store.clone();
            let released = store.with_conn(move |conn| {
                // A newer write means that the subagent runs after all.
                conn.execute(
                    "UPDATE subagent_runs SET info_json = ?1, updated_at = ?2, owner_id = ?3
                     WHERE id = ?4 AND updated_at = ?5",
                    params![
                        undo.info_json,
                        undo.updated_at,
                        undo.owner_id,
                        id,
                        undo.claimed_at
                    ],
                )?;
                Ok(())
            });
            if let Err(e) = released.await {
                tracing::warn!("could not give a subagent back after a failed resume: {e}");
            }
        });
    }
}

impl SessionStore {
    /// Take over a stored subagent so that this process may run it. Fails while another live
    /// process runs it. The check and the change are one write transaction, so only one of several
    /// processes that resume the same subagent at the same moment gets it. `None` when the
    /// subagent is not stored.
    pub(crate) async fn claim_subagent_run(&self, id: &str) -> Result<Option<SubagentClaim>> {
        let id = id.to_string();
        let store = self.clone();
        self.with_conn(move |conn| {
            let owners = Arc::clone(&store.subagent_owners);
            let me = owners.claim();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row = tx
                .query_row(
                    "SELECT info_json, messages_json, updated_at, owner_id FROM subagent_runs WHERE id = ?1",
                    params![id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((info_json, messages_json, updated_at, owner_id)) = row else {
                return Ok(None);
            };
            let info = serde_json::from_str::<SubagentInfo>(&info_json)?;
            if subagent_is_active_status(&info.status)
                && owner_id.as_deref() != me
                && !owners.has_ended(owner_id.as_deref())
            {
                anyhow::bail!(
                    "subagent {id} belongs to another Modesty process that is still open (status={}), so the message was not delivered and nothing was started. Send it from the window or app that started the subagent, or send it again after the subagent has finished.",
                    info.status
                );
            }
            let claimed_at = Utc::now().to_rfc3339();
            let mut claimed = info.clone();
            claimed.status = "running".to_string();
            claimed.last_activity = "resuming".to_string();
            claimed.updated_at = claimed_at.clone();
            tx.execute(
                "UPDATE subagent_runs SET info_json = ?1, updated_at = ?2, owner_id = ?3 WHERE id = ?4",
                params![serde_json::to_string(&claimed)?, claimed_at, me, id],
            )?;
            // A request to an earlier run must not reach this one.
            tx.execute(
                "DELETE FROM subagent_requests WHERE subagent_id = ?1",
                params![id],
            )?;
            tx.commit()?;
            Ok(Some(SubagentClaim {
                info,
                messages: serde_json::from_str(&messages_json).unwrap_or_default(),
                undo: Some(ClaimUndo {
                    store,
                    info_json,
                    updated_at,
                    owner_id,
                    claimed_at,
                }),
            }))
        })
        .await
    }

    pub async fn save_subagent_run(
        &self,
        info: &SubagentInfo,
        events: &[SubagentTraceEvent],
        messages: &[ChatMessage],
    ) -> Result<()> {
        let run = SubagentSnapshot {
            info: info.clone(),
            events: events.to_vec(),
            messages: messages.to_vec(),
        };
        self.save_subagent_snapshot(run).await
    }

    pub(crate) async fn save_subagent_snapshot(&self, run: SubagentSnapshot) -> Result<()> {
        let owners = Arc::clone(&self.subagent_owners);
        self.with_conn(move |conn| write_subagent_run(conn, &owners, &run))
            .await
    }

    /// The chats that were deleted, for a process that still holds their subagents in memory.
    pub(crate) async fn deleted_sessions(&self) -> Result<HashSet<String>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT session_id FROM deleted_sessions
                 WHERE session_id NOT IN (SELECT id FROM sessions)",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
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
            super::subagent_requests::sweep_requests(conn, &owners)?;
            let forget = Utc::now() - chrono::Duration::days(DELETED_CHAT_DAYS);
            conn.execute(
                "DELETE FROM deleted_sessions WHERE deleted_at < ?1",
                params![forget.to_rfc3339()],
            )?;
            owners.sweep()?;
            Ok(count)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::subagents::requests::tests::process;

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

    async fn claim(store: &SessionStore, id: &str) -> Result<Option<SubagentClaim>> {
        store.claim_subagent_run(id).await
    }

    fn refusal<T>(result: Result<T>) -> String {
        result.err().expect("must be refused").to_string()
    }

    async fn steer(rt: &crate::ModestyRuntime, id: &str) -> Result<(bool, SubagentInfo)> {
        rt.steer_subagent(id, "human", "one more thing", false, None, None)
            .await
    }

    #[tokio::test]
    async fn steering_from_another_process_never_starts_a_second_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let gateway = open(tmp.path());
        save(&gateway, "sub-run", "running").await;
        save(&gateway, "sub-pause", "paused").await;
        let tui = process(tmp.path()).await;

        for (id, state) in [("sub-run", "running"), ("sub-pause", "paused")] {
            let error = refusal(steer(&tui, id).await);
            assert!(error.contains("another Modesty process"), "got: {error}");
            assert!(error.contains("not delivered"), "got: {error}");
            assert_eq!(status(&gateway, id).await, state);
        }
        assert_eq!(tui.subagents.active_count().await, 0);

        // The owner finishes one subagent and ends without finishing the other.
        save(&gateway, "sub-run", "done").await;
        drop(gateway);
        for id in ["sub-run", "sub-pause"] {
            let (resumed, info) = steer(&tui, id).await.unwrap();
            assert!(resumed);
            assert_eq!(info.steering_count, 1);
        }
        assert_eq!(tui.subagents.active_count().await, 2);

        // The process that runs it steers it as before.
        let (resumed, info) = steer(&tui, "sub-run").await.unwrap();
        assert!(!resumed);
        assert_eq!(info.steering_count, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_processes_that_resume_together_yield_one_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (process(tmp.path()).await, process(tmp.path()).await);
        for round in 0..6 {
            let id = format!("sub-{round}");
            save(&a.sessions, &id, "done").await;
            let (x, y) = tokio::join!(steer(&a, &id), steer(&b, &id));
            // One of them resumes it, and the message of the other goes there.
            let ((x, _), (y, _)) = (x.unwrap(), y.unwrap());
            assert_ne!(x, y);
            let owner = if x { &a } else { &b };
            let list = owner.subagents.list().await;
            let info = list.into_iter().find(|i| i.id == id).unwrap();
            assert_eq!((info.status.as_str(), info.steering_count), ("running", 2));
        }
        let active = a.subagents.active_count().await + b.subagents.active_count().await;
        assert_eq!(active, 6);
    }

    #[tokio::test]
    async fn a_process_that_ran_a_subagent_before_does_not_trust_its_old_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let first = process(tmp.path()).await;
        save(&first.sessions, "sub-1", "done").await;
        steer(&first, "sub-1").await.unwrap();
        first.subagents.kill("sub-1", None).await.unwrap();
        while status(&first.sessions, "sub-1").await != "killed" {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let second = open(tmp.path());
        claim(&second, "sub-1").await.unwrap().unwrap().keep();
        let error = refusal(steer(&first, "sub-1").await);
        assert!(error.contains("another Modesty process"), "got: {error}");

        // The second process did more work, and the first one continues from there.
        let mut newer = info("sub-1", "done");
        newer.updated_at = Utc::now().to_rfc3339();
        newer.step = 7;
        newer.steering_count = 4;
        second.save_subagent_run(&newer, &[], &[]).await.unwrap();
        let (resumed, info) = steer(&first, "sub-1").await.unwrap();
        assert!(resumed);
        assert_eq!((info.step, info.steering_count), (7, 5));
    }

    #[tokio::test]
    async fn a_claim_that_starts_nothing_is_given_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (open(tmp.path()), open(tmp.path()));
        save(&a, "sub-1", "done").await;
        let claimed = claim(&a, "sub-1").await.unwrap().unwrap();
        assert_eq!(status(&b, "sub-1").await, "running");
        refusal(claim(&b, "sub-1").await);

        drop(claimed);
        while status(&b, "sub-1").await != "done" {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(claim(&b, "sub-1").await.unwrap().is_some());
        assert!(claim(&b, "sub-missing").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn subagents_of_a_crashed_process_or_an_older_build_can_be_resumed() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        // A crash leaves the file behind without a lock. An older build writes no owner.
        let crashed = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(tmp.path().join("subagent-owners")).unwrap();
        let file = tmp.path().join(format!("subagent-owners/{crashed}.lock"));
        std::fs::write(file, b"").unwrap();
        for (id, owner) in [("sub-crash", Some(crashed)), ("sub-old", None)] {
            save(&store, id, "running").await;
            store
                .with_conn(move |conn| {
                    conn.execute(
                        "UPDATE subagent_runs SET owner_id = ?1 WHERE id = ?2",
                        params![owner, id],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            let next = open(tmp.path());
            claim(&next, id).await.unwrap().unwrap().keep();
            refusal(claim(&store, id).await);
        }
    }
}
