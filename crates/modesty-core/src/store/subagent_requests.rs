//! Requests to subagents that another process runs.
//!
//! Only the process that runs a subagent can pause or stop it, but every process on the same data
//! directory lists it. The others write here what they want, and the owner carries it out.

use std::sync::Arc;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use crate::subagents::{subagent_is_active_status, SubagentInfo};

use super::subagent_owner::SubagentOwners;
use super::SessionStore;

pub(super) const SUBAGENT_REQUESTS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS subagent_requests (
        subagent_id TEXT PRIMARY KEY,
        owner_id TEXT NOT NULL,
        action TEXT NOT NULL
    );";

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
}

/// Remove requests that no process will carry out any more.
pub(super) fn sweep_requests(conn: &Connection, owners: &SubagentOwners) -> Result<()> {
    let mut stmt = conn.prepare("SELECT DISTINCT owner_id FROM subagent_requests")?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids.iter().filter(|id| owners.has_ended(Some(id))) {
        conn.execute(
            "DELETE FROM subagent_requests WHERE owner_id = ?1",
            params![id],
        )?;
    }
    Ok(())
}
