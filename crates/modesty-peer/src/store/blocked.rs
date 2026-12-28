//! People the owner does not want to hear from.
//!
//! Blocking changes what this computer shows and does, and nothing for anybody else. What a
//! blocked person writes in a team stays in its log, because others read it and the numbers of
//! the log have to stay whole; it is left out wherever the owner or their Modesty reads. What
//! they send to the owner alone does not come in at all, see [`PeerStore::may_come_in`].
//!
//! [`PeerStore::get_contact`] and [`PeerStore::list_contacts`] give a blocked person the status
//! [`PeerStatus::Blocked`], so everything that asks for an active contact leaves them alone.
//! Only what keeps a team going asks for [`PeerStore::contact_in_teams`].

use std::collections::HashSet;

use rusqlite::{params, OptionalExtension};

use super::{row_to_contact, PeerContact, PeerStatus, PeerStore, ProjectState};
use crate::envelope::MessageKind;
use crate::error::{PeerError, Result};

pub(super) const BLOCKED_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS people_blocked (
        member TEXT PRIMARY KEY,
        name   TEXT NOT NULL,
        at     INTEGER NOT NULL
    );
";

/// Leaves out entries `e` of a project log that a blocked person wrote.
pub(super) const NOT_BLOCKED: &str = "e.author NOT IN (SELECT member FROM people_blocked)";

/// The columns of a contact, for [`row_to_contact`], with the owner's block as its status.
pub(super) const CONTACT_COLUMNS: &str =
    "peer_id, display_name, relay_url, id_pk, enc_pk, trust_tier, allowed_scope,
     CASE WHEN peer_id IN (SELECT member FROM people_blocked) THEN 'blocked' ELSE status END,
     max_auto_hops, created_at, last_seen_at";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedPerson {
    pub id: String,
    pub name: String,
    pub at: i64,
}

impl PeerStore {
    /// Stops hearing from somebody: a contact, or a person in a team the owner is in. Returns
    /// their name.
    pub fn block_person(&self, id: &str, now: i64) -> Result<String> {
        let name: Option<String> = self
            .conn
            .query_row(
                "SELECT display_name FROM peer_contacts WHERE peer_id = ?1
                 UNION ALL
                 SELECT name FROM project_members WHERE member = ?1 LIMIT 1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let name = name.ok_or_else(|| PeerError::ContactNotFound(id.to_string()))?;
        self.conn.execute(
            "INSERT OR IGNORE INTO people_blocked (member, name, at) VALUES (?1, ?2, ?3)",
            params![id, name, now],
        )?;
        Ok(name)
    }

    /// Hears from somebody again. Also undoes [`PeerStore::block_contact`]. `false` when they
    /// were not blocked.
    pub fn unblock_person(&self, id: &str) -> Result<bool> {
        let tx = self.write_tx()?;
        let listed = tx.execute("DELETE FROM people_blocked WHERE member = ?1", params![id])?;
        let contact = tx.execute(
            "UPDATE peer_contacts SET status = ?2 WHERE peer_id = ?1 AND status = ?3",
            params![
                id,
                PeerStatus::Active.as_str(),
                PeerStatus::Blocked.as_str()
            ],
        )?;
        tx.commit()?;
        Ok(listed + contact > 0)
    }

    /// Everybody the owner blocked, the latest first.
    pub fn blocked_people(&self) -> Result<Vec<BlockedPerson>> {
        let mut stmt = self.conn.prepare(
            "SELECT member, name, at FROM people_blocked
             UNION ALL
             SELECT peer_id, display_name, created_at FROM peer_contacts
             WHERE status = 'blocked' AND peer_id NOT IN (SELECT member FROM people_blocked)
             ORDER BY 3 DESC, 1",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(BlockedPerson {
                id: r.get(0)?,
                name: r.get(1)?,
                at: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn blocked_ids(&self) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT member FROM people_blocked")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn is_blocked(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM people_blocked WHERE member = ?1)",
            params![id],
            |r| r.get(0),
        )?)
    }

    /// A contact as the teams need it: somebody the owner blocked is still in them, or even
    /// keeps the log of one.
    pub fn contact_in_teams(&self, peer_id: &str) -> Result<Option<PeerContact>> {
        self.conn
            .query_row(
                "SELECT peer_id, display_name, relay_url, id_pk, enc_pk,
                        trust_tier, allowed_scope, status, max_auto_hops, created_at, last_seen_at
                 FROM peer_contacts WHERE peer_id = ?1",
                params![peer_id],
                row_to_contact,
            )
            .optional()?
            .transpose()
    }

    /// Whether something a blocked person sends still comes in: what keeps a team going that the
    /// owner is in already. No messages, no files, and no invitations to new places.
    pub fn may_come_in(&self, kind: MessageKind, thread_id: &str) -> Result<bool> {
        Ok(match kind {
            MessageKind::Ping | MessageKind::Pong => true,
            MessageKind::Project => self.get_project(thread_id)?.is_some_and(|p| {
                !p.pair && matches!(p.state, ProjectState::Active | ProjectState::Joining)
            }),
            _ => false,
        })
    }
}
