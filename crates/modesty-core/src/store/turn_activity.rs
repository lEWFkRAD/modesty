//! What every chat on this data directory is doing, so that one chat can be told about the others.
//!
//! One row per turn. The process that runs the turn writes it and every process reads it, because
//! the gateway, the TUI and `modesty ask` share one database. A turn without an outcome is still
//! running, unless its process has ended: then it was cut off.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::subagents::{subagent_is_active_status, SubagentInfo};

use super::SessionStore;

const KEEP_DAYS: i64 = 7;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `own_app` marks a turn that the user started in one of their own apps. `told` marks a turn that
/// was itself told about the others, so the next one starts from there.
pub(super) const TURN_ACTIVITY_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS turn_activity (
        turn_id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        owner_id TEXT NOT NULL,
        own_app INTEGER NOT NULL,
        told INTEGER NOT NULL DEFAULT 0,
        ask TEXT NOT NULL,
        doing TEXT NOT NULL DEFAULT '',
        steps INTEGER NOT NULL DEFAULT 0,
        files_json TEXT NOT NULL DEFAULT '[]',
        started_ms INTEGER NOT NULL,
        updated_ms INTEGER NOT NULL,
        outcome TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_turn_activity_session ON turn_activity(session_id, started_ms);
    CREATE INDEX IF NOT EXISTS idx_turn_activity_updated ON turn_activity(updated_ms);";

/// Outcome given to a turn whose process ended before the turn did.
pub(crate) const CUT_OFF: &str = "cut_off";

/// A turn of any chat, as another chat sees it.
#[derive(Debug, Clone)]
pub(crate) struct TurnRecord {
    pub(crate) turn_id: String,
    pub(crate) session_id: String,
    pub(crate) title: String,
    pub(crate) scope: Option<String>,
    pub(crate) own_app: bool,
    pub(crate) ask: String,
    pub(crate) doing: String,
    pub(crate) steps: u32,
    pub(crate) files: Vec<String>,
    pub(crate) started_ms: i64,
    /// When the turn ended, or its last sign of life.
    pub(crate) updated_ms: i64,
    /// `None` while the turn runs.
    pub(crate) outcome: Option<String>,
    /// Whether this process runs it.
    pub(crate) here: bool,
}

/// A stored subagent together with the chat it works for.
#[derive(Debug, Clone)]
pub(crate) struct SubagentRecord {
    pub(crate) info: SubagentInfo,
    pub(crate) running: bool,
    pub(crate) title: String,
    pub(crate) scope: Option<String>,
    pub(crate) own_app: bool,
    pub(crate) updated_ms: i64,
}

fn rfc3339_ms(text: &str) -> i64 {
    DateTime::parse_from_rfc3339(text).map_or(0, |t| t.timestamp_millis())
}

impl SessionStore {
    /// Record that a turn has started and return its id. `ask` is `None` when a turn goes on after
    /// an approval: it is then the same request, from the same app, as the chat's last turn.
    /// Returns `None` when this process has no owner id, because no other process could then tell
    /// a running turn from one that was cut off.
    pub(crate) async fn begin_turn_activity(
        &self,
        session_id: &str,
        ask: Option<String>,
        own_app: bool,
    ) -> Result<Option<(String, bool)>> {
        let session_id = session_id.to_string();
        let owners = Arc::clone(&self.subagent_owners);
        self.with_conn(move |conn| {
            let Some(owner) = owners.claim() else {
                return Ok(None);
            };
            let now = Utc::now().timestamp_millis();
            conn.execute(
                "DELETE FROM turn_activity WHERE updated_ms < ?1",
                params![now - KEEP_DAYS * DAY_MS],
            )?;
            let (ask, own_app) = match ask {
                Some(ask) => (ask, own_app),
                None => conn
                    .query_row(
                        "SELECT ask, own_app FROM turn_activity WHERE session_id = ?1
                         ORDER BY started_ms DESC LIMIT 1",
                        params![session_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
                    .unwrap_or((String::new(), own_app)),
            };
            let turn_id = Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO turn_activity(turn_id, session_id, owner_id, own_app, ask, started_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![turn_id, session_id, owner, own_app, ask, now],
            )?;
            Ok(Some((turn_id, own_app)))
        })
        .await
    }

    pub(crate) async fn note_turn_step(&self, turn_id: &str, doing: String) -> Result<()> {
        let turn_id = turn_id.to_string();
        self.with_conn(move |conn| {
            conn.prepare_cached(
                "UPDATE turn_activity SET doing = ?2, steps = steps + 1, updated_ms = ?3
                 WHERE turn_id = ?1",
            )?
            .execute(params![turn_id, doing, Utc::now().timestamp_millis()])?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn note_turn_files(&self, turn_id: &str, files: &[String]) -> Result<()> {
        let turn_id = turn_id.to_string();
        let files = serde_json::to_string(files)?;
        self.with_conn(move |conn| {
            conn.prepare_cached(
                "UPDATE turn_activity SET files_json = ?2, updated_ms = ?3 WHERE turn_id = ?1",
            )?
            .execute(params![turn_id, files, Utc::now().timestamp_millis()])?;
            Ok(())
        })
        .await
    }

    /// The first outcome stays.
    pub(crate) async fn end_turn_activity(&self, turn_id: &str, outcome: &str) -> Result<()> {
        let (turn_id, outcome) = (turn_id.to_string(), outcome.to_string());
        self.with_conn(move |conn| {
            conn.prepare_cached(
                "UPDATE turn_activity SET outcome = ?2, updated_ms = ?3
                 WHERE turn_id = ?1 AND outcome IS NULL",
            )?
            .execute(params![turn_id, outcome, Utc::now().timestamp_millis()])?;
            Ok(())
        })
        .await
    }

    /// Mark `turn_id` as told about the other chats. Returns when the chat's last told turn began.
    pub(crate) async fn mark_turn_told(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<Option<i64>> {
        let (session_id, turn_id) = (session_id.to_string(), turn_id.to_string());
        self.with_conn(move |conn| {
            let before = conn
                .prepare_cached(
                    "SELECT started_ms FROM turn_activity
                     WHERE session_id = ?1 AND turn_id <> ?2 AND told = 1
                     ORDER BY started_ms DESC LIMIT 1",
                )?
                .query_row(params![session_id, turn_id], |r| r.get(0))
                .optional()?;
            conn.prepare_cached("UPDATE turn_activity SET told = 1 WHERE turn_id = ?1")?
                .execute(params![turn_id])?;
            Ok(before)
        })
        .await
    }

    /// The turn of `session_id` that runs in this process, when the user started it in one of
    /// their own apps.
    pub(crate) async fn own_app_turn(&self, session_id: &str) -> Result<Option<String>> {
        let session_id = session_id.to_string();
        let owners = Arc::clone(&self.subagent_owners);
        self.with_reader(move |conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT turn_id FROM turn_activity
                     WHERE session_id = ?1 AND owner_id = ?2 AND outcome IS NULL AND own_app = 1
                     ORDER BY started_ms DESC LIMIT 1",
                )?
                .query_row(params![session_id, owners.claim()], |r| r.get(0))
                .optional()?)
        })
        .await
    }

    /// Whether the user ever wrote in this chat from one of their own apps.
    pub(crate) async fn is_own_app_chat(&self, session_id: &str) -> Result<bool> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM turn_activity WHERE session_id = ?1 AND own_app = 1)",
                )?
                .query_row(params![session_id], |r| r.get(0))?)
        })
        .await
    }

    /// All turns except `turn_id` that still run or ended after `since_ms`, newest first.
    pub(crate) async fn other_turns(
        &self,
        turn_id: &str,
        since_ms: i64,
    ) -> Result<Vec<TurnRecord>> {
        let turn_id = turn_id.to_string();
        let owners = Arc::clone(&self.subagent_owners);
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT t.turn_id, t.session_id, s.title, s.scope, t.own_app, t.ask, t.doing,
                        t.steps, t.files_json, t.started_ms, t.updated_ms, t.outcome, t.owner_id
                 FROM turn_activity t JOIN sessions s ON s.id = t.session_id
                 WHERE t.turn_id <> ?1 AND (t.outcome IS NULL OR t.updated_ms > ?2)
                 ORDER BY t.updated_ms DESC",
            )?;
            let rows = stmt.query_map(params![turn_id, since_ms], |r| {
                let record = TurnRecord {
                    turn_id: r.get(0)?,
                    session_id: r.get(1)?,
                    title: r.get(2)?,
                    scope: r.get(3)?,
                    own_app: r.get(4)?,
                    ask: r.get(5)?,
                    doing: r.get(6)?,
                    steps: r.get(7)?,
                    files: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                    started_ms: r.get(9)?,
                    updated_ms: r.get(10)?,
                    outcome: r.get(11)?,
                    here: false,
                };
                Ok((record, r.get::<_, String>(12)?))
            })?;
            let mut ended_owners: HashMap<String, bool> = HashMap::new();
            let mut turns = Vec::new();
            for row in rows {
                let (mut turn, owner) = row?;
                turn.here = owners.claim() == Some(owner.as_str());
                if turn.outcome.is_none() {
                    let ended = *ended_owners
                        .entry(owner)
                        .or_insert_with_key(|owner| owners.has_ended(Some(owner)));
                    if ended {
                        turn.outcome = Some(CUT_OFF.to_string());
                    }
                }
                if turn.outcome.is_none() || turn.updated_ms > since_ms {
                    turns.push(turn);
                }
            }
            Ok(turns)
        })
        .await
    }

    /// The subagents that run now, of every chat, and those of `session_id` that ended after
    /// `since_ms`.
    pub(crate) async fn working_subagents(
        &self,
        session_id: &str,
        since_ms: i64,
    ) -> Result<Vec<SubagentRecord>> {
        let session_id = session_id.to_string();
        let since = DateTime::from_timestamp_millis(since_ms)
            .unwrap_or_default()
            .to_rfc3339();
        let owners = Arc::clone(&self.subagent_owners);
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT r.info_json, r.owner_id, r.updated_at, s.title, s.scope,
                        COALESCE((SELECT t.own_app FROM turn_activity t
                                  WHERE t.session_id = r.parent_session_id
                                  ORDER BY t.started_ms DESC LIMIT 1), 0)
                 FROM subagent_runs r JOIN sessions s ON s.id = r.parent_session_id
                 WHERE r.owner_id IS NOT NULL
                    OR (r.parent_session_id = ?1 AND r.updated_at > ?2)
                 ORDER BY r.updated_at DESC",
            )?;
            let rows = stmt.query_map(params![session_id, since], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            })?;
            let mut records = Vec::new();
            for row in rows {
                let (info, owner, updated_at, title, scope, own_app) = row?;
                let Ok(info) = serde_json::from_str::<SubagentInfo>(&info) else {
                    continue;
                };
                let running = subagent_is_active_status(&info.status);
                if running && owners.has_ended(owner.as_deref()) {
                    continue;
                }
                records.push(SubagentRecord {
                    info,
                    running,
                    title,
                    scope,
                    own_app,
                    updated_ms: rfc3339_ms(&updated_at),
                });
            }
            Ok(records)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(dir: &tempfile::TempDir) -> SessionStore {
        SessionStore::open(&dir.path().join("sessions.db")).unwrap()
    }

    #[tokio::test]
    async fn another_process_sees_a_turn_run_end_and_get_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        // Two stores on one directory stand in for two processes.
        let (window, gateway) = (open(&dir), open(&dir));
        let chat = window.create_session("Relay fix").await.unwrap();
        let start = Utc::now().timestamp_millis() - 1;

        let (turn, _) = window
            .begin_turn_activity(&chat, Some("fix the relay".into()), true)
            .await
            .unwrap()
            .unwrap();
        window
            .note_turn_step(&turn, "terminal cargo test".into())
            .await
            .unwrap();
        window
            .note_turn_files(&turn, &["/src/relay.rs".to_string()])
            .await
            .unwrap();
        let seen = gateway.other_turns("mine", start).await.unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].outcome, None);
        assert_eq!(seen[0].title, "Relay fix");
        assert_eq!(seen[0].ask, "fix the relay");
        assert_eq!(seen[0].doing, "terminal cargo test");
        assert_eq!(seen[0].steps, 1);
        assert_eq!(seen[0].files, ["/src/relay.rs"]);
        // A turn is never told about itself.
        assert!(gateway.other_turns(&turn, start).await.unwrap().is_empty());

        window.end_turn_activity(&turn, "success").await.unwrap();
        window.end_turn_activity(&turn, "cancelled").await.unwrap();
        let ended = gateway.other_turns("mine", start).await.unwrap();
        assert_eq!(ended[0].outcome.as_deref(), Some("success"));
        assert!(gateway
            .other_turns("mine", ended[0].updated_ms)
            .await
            .unwrap()
            .is_empty());

        window
            .begin_turn_activity(&chat, Some("one more".into()), true)
            .await
            .unwrap()
            .unwrap();
        drop(window);
        let cut = gateway.other_turns("mine", start).await.unwrap();
        assert_eq!(cut[0].ask, "one more");
        assert_eq!(cut[0].outcome.as_deref(), Some(CUT_OFF));
    }

    #[tokio::test]
    async fn a_resumed_turn_keeps_its_request_and_deleting_a_chat_removes_its_turns() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let chat = store.create_session("Release").await.unwrap();
        let (first, _) = store
            .begin_turn_activity(&chat, Some("publish it".into()), true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store.own_app_turn(&chat).await.unwrap().as_ref(),
            Some(&first)
        );
        store.end_turn_activity(&first, "approval").await.unwrap();
        assert_eq!(store.own_app_turn(&chat).await.unwrap(), None);

        let (_, own_app) = store
            .begin_turn_activity(&chat, None, false)
            .await
            .unwrap()
            .unwrap();
        assert!(own_app);
        let turns = store.other_turns("mine", 0).await.unwrap();
        assert_eq!(turns.len(), 2);
        assert!(turns.iter().all(|t| t.ask == "publish it"));

        assert!(store.delete_session(&chat).await.unwrap());
        assert!(store.other_turns("mine", 0).await.unwrap().is_empty());
        let left = store
            .with_conn(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM turn_activity", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
