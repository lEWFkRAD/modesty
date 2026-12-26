//! Requests to subagents that another process runs.
//!
//! Only the process that runs a subagent can pause or stop it, but every process on the same data
//! directory lists it. The others write here what they want, and the owner carries it out.

use std::sync::Arc;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::subagents::{subagent_is_active_status, SubagentInfo};

use super::subagent_owner::SubagentOwners;
use super::subagents::{write_subagent_run, SubagentSnapshot};
use super::SessionStore;

pub(super) const SUBAGENT_REQUESTS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS subagent_requests (
        subagent_id TEXT PRIMARY KEY,
        owner_id TEXT NOT NULL,
        action TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS subagent_messages (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        subagent_id TEXT NOT NULL,
        owner_id TEXT NOT NULL,
        sender TEXT NOT NULL,
        text TEXT NOT NULL,
        interrupt INTEGER NOT NULL
    );";

/// A message to a subagent that another process runs.
pub(crate) struct SubagentMessage {
    pub(crate) subagent_id: String,
    pub(crate) sender: String,
    pub(crate) text: String,
    pub(crate) interrupt: bool,
}

/// The process that a stored subagent belongs to.
pub(crate) enum RunOwner {
    Here,
    Elsewhere(String),
    Ended,
}

impl SessionStore {
    pub(crate) async fn subagent_run_owner(
        &self,
        id: &str,
    ) -> Result<Option<(SubagentInfo, RunOwner)>> {
        let id = id.to_string();
        let owners = Arc::clone(&self.subagent_owners);
        self.with_conn(move |conn| {
            let row = conn
                .query_row(
                    "SELECT info_json, owner_id FROM subagent_runs WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            let Some((info_json, owner_id)) = row else {
                return Ok(None);
            };
            let owner = match owner_id {
                Some(owner) if owners.claim() == Some(owner.as_str()) => RunOwner::Here,
                Some(owner) if !owners.has_ended(Some(&owner)) => RunOwner::Elsewhere(owner),
                _ => RunOwner::Ended,
            };
            Ok(Some((serde_json::from_str(&info_json)?, owner)))
        })
        .await
    }

    /// The stored subagents of a chat that have not finished.
    pub(crate) async fn active_subagent_runs(&self, session_id: &str) -> Result<Vec<SubagentInfo>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt =
                conn.prepare("SELECT info_json FROM subagent_runs WHERE parent_session_id = ?1")?;
            let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
            let mut active = Vec::new();
            for raw in rows {
                match serde_json::from_str::<SubagentInfo>(&raw?) {
                    Ok(info) if subagent_is_active_status(&info.status) => active.push(info),
                    _ => {}
                }
            }
            Ok(active)
        })
        .await
    }

    /// Ask `owner_id` to carry out `action`. A newer request replaces an older one, but nothing
    /// replaces a kill.
    pub(crate) async fn post_subagent_request(
        &self,
        id: &str,
        owner_id: &str,
        action: &str,
    ) -> Result<()> {
        let (id, owner_id, action) = (id.to_string(), owner_id.to_string(), action.to_string());
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO subagent_requests(subagent_id, owner_id, action) VALUES (?1, ?2, ?3)
                 ON CONFLICT(subagent_id) DO UPDATE SET
                   owner_id = excluded.owner_id, action = excluded.action
                 WHERE subagent_requests.action <> 'kill'
                    OR subagent_requests.owner_id <> excluded.owner_id",
                params![id, owner_id, action],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn subagent_request_is_open(&self, id: &str) -> Result<bool> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            Ok(conn
                .prepare("SELECT 1 FROM subagent_requests WHERE subagent_id = ?1")?
                .exists(params![id])?)
        })
        .await
    }

    /// Remove a request that was carried out or given up. False when it was already gone.
    pub(crate) async fn close_subagent_request(&self, id: &str, action: &str) -> Result<bool> {
        let (id, action) = (id.to_string(), action.to_string());
        self.with_conn(move |conn| {
            let closed = conn.execute(
                "DELETE FROM subagent_requests WHERE subagent_id = ?1 AND action = ?2",
                params![id, action],
            )?;
            Ok(closed > 0)
        })
        .await
    }

    /// The requests to subagents of this process, as subagent id and action.
    pub(crate) async fn subagent_requests_for_me(&self) -> Result<Vec<(String, String)>> {
        let owners = Arc::clone(&self.subagent_owners);
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT subagent_id, action FROM subagent_requests WHERE owner_id = ?1",
            )?;
            let rows = stmt.query_map(params![owners.claim()], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// Leave a message for `owner_id` and return its number.
    pub(crate) async fn post_subagent_message(
        &self,
        owner_id: &str,
        message: SubagentMessage,
    ) -> Result<i64> {
        let owner_id = owner_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO subagent_messages(subagent_id, owner_id, sender, text, interrupt)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    message.subagent_id,
                    owner_id,
                    message.sender,
                    message.text,
                    message.interrupt
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
    }

    pub(crate) async fn subagent_message_is_open(&self, seq: i64) -> Result<bool> {
        self.with_conn(move |conn| {
            Ok(conn
                .prepare("SELECT 1 FROM subagent_messages WHERE seq = ?1")?
                .exists(params![seq])?)
        })
        .await
    }

    /// Take back a message. False when it was already delivered.
    pub(crate) async fn withdraw_subagent_message(&self, seq: i64) -> Result<bool> {
        self.with_conn(move |conn| {
            let taken =
                conn.execute("DELETE FROM subagent_messages WHERE seq = ?1", params![seq])?;
            Ok(taken > 0)
        })
        .await
    }

    /// Hand the messages for this process to `deliver`, oldest first. It returns the new state of
    /// the subagent, or `None` when the subagent does not run, and then the message stays. All of
    /// it is one write transaction, so a message is either delivered or can be withdrawn.
    pub(crate) async fn deliver_subagent_messages(
        &self,
        deliver: impl Fn(&SubagentMessage) -> Option<SubagentSnapshot> + Send + 'static,
    ) -> Result<()> {
        let owners = Arc::clone(&self.subagent_owners);
        let waiting = self.with_reader(move |conn| {
            let mut stmt =
                conn.prepare_cached("SELECT 1 FROM subagent_messages WHERE owner_id = ?1")?;
            Ok(stmt.exists(params![owners.claim()])?)
        });
        if !waiting.await? {
            return Ok(());
        }
        let owners = Arc::clone(&self.subagent_owners);
        self.with_conn(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let messages = {
                let mut stmt = tx.prepare(
                    "SELECT seq, subagent_id, sender, text, interrupt FROM subagent_messages
                     WHERE owner_id = ?1 ORDER BY seq",
                )?;
                let rows = stmt.query_map(params![owners.claim()], |r| {
                    let message = SubagentMessage {
                        subagent_id: r.get(1)?,
                        sender: r.get(2)?,
                        text: r.get(3)?,
                        interrupt: r.get(4)?,
                    };
                    Ok((r.get::<_, i64>(0)?, message))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (seq, message) in messages {
                if let Some(run) = deliver(&message) {
                    tx.execute("DELETE FROM subagent_messages WHERE seq = ?1", params![seq])?;
                    write_subagent_run(&tx, &owners, &run)?;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }
}

/// Remove requests and messages that no process will take any more.
pub(super) fn sweep_requests(conn: &Connection, owners: &SubagentOwners) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT owner_id FROM subagent_requests UNION SELECT owner_id FROM subagent_messages",
    )?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids.iter().filter(|id| owners.has_ended(Some(id))) {
        for table in ["subagent_requests", "subagent_messages"] {
            conn.execute(
                &format!("DELETE FROM {table} WHERE owner_id = ?1"),
                params![id],
            )?;
        }
    }
    Ok(())
}
