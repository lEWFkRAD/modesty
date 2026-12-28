//! Conversations as a person sees them: one entry per thread, how much of it is unread,
//! and the reply Modesty suggests.
//!
//! A thread belongs to one contact. The thread id is chosen by whoever starts it, so every
//! query here also names the contact: one contact can never reach another one's messages by
//! using the same id.

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{row_to_message, PeerMessageRow, PeerStore};
use crate::error::Result;

/// Most replies Modesty writes as suggestions in one hour, over all contacts.
pub const MAX_HOURLY_SUGGESTIONS: u32 = 20;

/// Status of an outbound message that waits for the owner.
pub const STATUS_DRAFT: &str = "draft_pending_approval";
/// Status of a suggestion that is out of date: the owner wrote back, or a newer message came.
pub const STATUS_REPLACED: &str = "replaced";

/// Tables for reading state and suggestions. They stand beside the older tables, so a
/// `peers.db` from an earlier version needs no conversion and an earlier version can still
/// open this one.
pub(super) const THREAD_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS peer_thread_reads (
        peer_id    TEXT NOT NULL,
        thread_id  TEXT NOT NULL,
        last_rowid INTEGER NOT NULL,
        PRIMARY KEY (peer_id, thread_id)
    );

    CREATE TABLE IF NOT EXISTS peer_suggestions (
        msg_id      TEXT PRIMARY KEY,
        in_reply_to TEXT NOT NULL,
        created_at  INTEGER NOT NULL
    );
";

/// One conversation with one contact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerThread {
    pub thread_id: String,
    pub peer_id: String,
    /// The first subject anyone gave the conversation.
    pub subject: Option<String>,
    pub message_count: u32,
    pub unread: u32,
    pub last_message: PeerMessageRow,
    /// The reply Modesty suggests to the last message, if one is waiting.
    pub suggestion: Option<PeerMessageRow>,
}

impl PeerStore {
    /// Lists conversations with active contacts, the latest first.
    pub fn list_threads(&self, limit: usize) -> Result<Vec<PeerThread>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.peer_id, m.thread_id, COUNT(*),
                    COALESCE(SUM(m.direction = 'inbound' AND m.rowid > COALESCE(r.last_rowid, 0)), 0),
                    MAX(m.rowid)
             FROM peer_messages m
             JOIN peer_contacts c ON c.peer_id = m.peer_id AND c.status = 'active'
              AND c.peer_id NOT IN (SELECT member FROM people_blocked)
             LEFT JOIN peer_thread_reads r
                    ON r.peer_id = m.peer_id AND r.thread_id = m.thread_id
             WHERE m.kind IN ('question', 'reply', 'task_handoff', 'artifact')
               AND (m.direction = 'inbound' OR m.status = 'sent')
             GROUP BY m.peer_id, m.thread_id
             ORDER BY MAX(m.rowid) DESC
             LIMIT ?1",
        )?;
        let heads = stmt
            .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut out = Vec::with_capacity(heads.len());
        for (peer_id, thread_id, message_count, unread, last_rowid) in heads {
            let last_message = self.conn.query_row(
                "SELECT msg_id, thread_id, peer_id, direction, kind, hop, status,
                        subject, body, artifacts_json, created_at, delivered_at
                 FROM peer_messages WHERE rowid = ?1",
                params![last_rowid],
                row_to_message,
            )??;
            let subject = self
                .conn
                .query_row(
                    "SELECT subject FROM peer_messages
                     WHERE peer_id = ?1 AND thread_id = ?2 AND TRIM(COALESCE(subject, '')) <> ''
                     ORDER BY rowid ASC LIMIT 1",
                    params![peer_id, thread_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            let suggestion = self.pending_suggestion(&peer_id, &thread_id)?;
            out.push(PeerThread {
                thread_id,
                peer_id,
                subject,
                message_count,
                unread,
                last_message,
                suggestion,
            });
        }
        Ok(out)
    }

    /// Messages from active contacts that the owner has not opened yet.
    pub fn count_unread(&self) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*)
             FROM peer_messages m
             JOIN peer_contacts c ON c.peer_id = m.peer_id AND c.status = 'active'
              AND c.peer_id NOT IN (SELECT member FROM people_blocked)
             LEFT JOIN peer_thread_reads r
                    ON r.peer_id = m.peer_id AND r.thread_id = m.thread_id
             WHERE m.kind IN ('question', 'reply', 'task_handoff', 'artifact')
               AND m.direction = 'inbound'
               AND m.rowid > COALESCE(r.last_rowid, 0)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Marks a conversation read up to `up_to_msg_id`, or to its end when that is `None`.
    /// The app names the last message it showed, so one that arrives meanwhile stays unread.
    /// Never moves backwards. Returns `false` when there is no such message.
    pub fn mark_thread_read(
        &self,
        peer_id: &str,
        thread_id: &str,
        up_to_msg_id: Option<&str>,
    ) -> Result<bool> {
        let changed = self.conn.execute(
            "INSERT INTO peer_thread_reads (peer_id, thread_id, last_rowid)
             SELECT peer_id, thread_id, MAX(rowid) FROM peer_messages
             WHERE peer_id = ?1 AND thread_id = ?2 AND (?3 IS NULL OR msg_id = ?3)
             GROUP BY peer_id, thread_id
             ON CONFLICT(peer_id, thread_id) DO UPDATE
                SET last_rowid = MAX(last_rowid, excluded.last_rowid)",
            params![peer_id, thread_id, up_to_msg_id],
        )?;
        Ok(changed > 0)
    }

    /// Marks everything from one contact read up to `up_to_msg_id`, over all conversations.
    /// Returns `false` when there is no such message.
    pub fn mark_person_read(&self, peer_id: &str, up_to_msg_id: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "INSERT INTO peer_thread_reads (peer_id, thread_id, last_rowid)
             SELECT peer_id, thread_id, MAX(rowid) FROM peer_messages
             WHERE peer_id = ?1 AND rowid <= (
                 SELECT rowid FROM peer_messages WHERE peer_id = ?1 AND msg_id = ?2)
             GROUP BY peer_id, thread_id
             ON CONFLICT(peer_id, thread_id) DO UPDATE
                SET last_rowid = MAX(last_rowid, excluded.last_rowid)",
            params![peer_id, up_to_msg_id],
        )?;
        Ok(changed > 0)
    }

    /// Unread messages of one conversation, oldest first.
    pub fn unread_messages(&self, peer_id: &str, thread_id: &str) -> Result<Vec<PeerMessageRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.msg_id, m.thread_id, m.peer_id, m.direction, m.kind, m.hop, m.status,
                    m.subject, m.body, m.artifacts_json, m.created_at, m.delivered_at
             FROM peer_messages m
             LEFT JOIN peer_thread_reads r
                    ON r.peer_id = m.peer_id AND r.thread_id = m.thread_id
             WHERE m.peer_id = ?1 AND m.thread_id = ?2 AND m.direction = 'inbound'
               AND m.kind IN ('question', 'reply', 'task_handoff', 'artifact')
               AND m.rowid > COALESCE(r.last_rowid, 0)
             ORDER BY m.rowid",
        )?;
        let rows = stmt.query_map(params![peer_id, thread_id], row_to_message)?;
        rows.map(|row| row?).collect()
    }

    /// Saves a reply Modesty suggests to `in_reply_to`, taking the place of an older one.
    ///
    /// Returns `false` and saves nothing when the conversation moved on while the reply was
    /// being written: the owner answered, or the contact wrote again or stopped it.
    pub fn save_suggestion(&self, reply: &PeerMessageRow, in_reply_to: &str) -> Result<bool> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if !is_last_word(&tx, &reply.peer_id, &reply.thread_id, in_reply_to)? {
            return Ok(false);
        }
        replace_pending(&tx, &reply.peer_id, &reply.thread_id)?;
        self.save_message(reply)?;
        tx.execute(
            "INSERT OR REPLACE INTO peer_suggestions (msg_id, in_reply_to, created_at)
             VALUES (?1, ?2, ?3)",
            params![reply.msg_id, in_reply_to, reply.created_at],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// `true` while nothing was sent or received in the conversation after `msg_id`.
    pub fn is_last_word(&self, peer_id: &str, thread_id: &str, msg_id: &str) -> Result<bool> {
        is_last_word(&self.conn, peer_id, thread_id, msg_id)
    }

    /// The suggestion waiting in a conversation, if any.
    pub fn pending_suggestion(
        &self,
        peer_id: &str,
        thread_id: &str,
    ) -> Result<Option<PeerMessageRow>> {
        self.conn
            .query_row(
                "SELECT m.msg_id, m.thread_id, m.peer_id, m.direction, m.kind, m.hop, m.status,
                        m.subject, m.body, m.artifacts_json, m.created_at, m.delivered_at
                 FROM peer_messages m JOIN peer_suggestions s ON s.msg_id = m.msg_id
                 WHERE m.peer_id = ?1 AND m.thread_id = ?2 AND m.status = ?3
                 ORDER BY m.rowid DESC LIMIT 1",
                params![peer_id, thread_id, STATUS_DRAFT],
                row_to_message,
            )
            .optional()?
            .transpose()
    }

    /// Takes back the suggestion waiting in a conversation, because the owner wrote back.
    /// Drafts that the owner or a chat queued are left alone.
    pub fn replace_suggestions(&self, peer_id: &str, thread_id: &str) -> Result<usize> {
        replace_pending(&self.conn, peer_id, thread_id)
    }

    /// The message a suggestion answers, or `None` when `msg_id` is not a suggestion.
    pub fn suggestion_reply_to(&self, msg_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT in_reply_to FROM peer_suggestions WHERE msg_id = ?1",
                params![msg_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Counts suggestions written at or after `cutoff_unix`.
    pub fn count_suggestions_since(&self, cutoff_unix: i64) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM peer_suggestions WHERE created_at >= ?1",
            params![cutoff_unix],
            |r| r.get(0),
        )?)
    }

    /// Changes the text of a message that still waits for the owner.
    pub fn edit_draft(&self, msg_id: &str, body: &str) -> Result<bool> {
        let updated = self.conn.execute(
            "UPDATE peer_messages SET body = ?1
             WHERE msg_id = ?2 AND direction = 'outbound' AND status = ?3",
            params![body, msg_id, STATUS_DRAFT],
        )?;
        Ok(updated > 0)
    }
}

fn is_last_word(
    conn: &rusqlite::Connection,
    peer_id: &str,
    thread_id: &str,
    msg_id: &str,
) -> Result<bool> {
    let last: Option<String> = conn
        .query_row(
            "SELECT msg_id FROM peer_messages
             WHERE peer_id = ?1 AND thread_id = ?2
               AND (direction = 'inbound' OR status IN ('sent', 'sending'))
             ORDER BY rowid DESC LIMIT 1",
            params![peer_id, thread_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(last.as_deref() == Some(msg_id))
}

fn replace_pending(conn: &rusqlite::Connection, peer_id: &str, thread_id: &str) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE peer_messages SET status = ?1
         WHERE peer_id = ?2 AND thread_id = ?3 AND status = ?4
           AND msg_id IN (SELECT msg_id FROM peer_suggestions)",
        params![STATUS_REPLACED, peer_id, thread_id, STATUS_DRAFT],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::MessageKind;
    use crate::store::{MessageDirection, PeerContact, PeerStatus};

    fn store_with(contacts: &[&str]) -> PeerStore {
        let store = PeerStore::open_in_memory().unwrap();
        for id in contacts {
            store
                .upsert_contact(&PeerContact::new(
                    *id,
                    *id,
                    "https://relay.example.com",
                    "ik",
                    "ek",
                    PeerStatus::Active,
                ))
                .unwrap();
        }
        store
    }

    fn msg(
        id: &str,
        peer: &str,
        thread: &str,
        direction: MessageDirection,
        status: &str,
    ) -> PeerMessageRow {
        PeerMessageRow {
            msg_id: id.to_string(),
            thread_id: thread.to_string(),
            peer_id: peer.to_string(),
            direction,
            kind: MessageKind::Question,
            hop: 0,
            status: status.to_string(),
            subject: None,
            body: format!("text of {id}"),
            artifacts_json: "[]".to_string(),
            // All in one second: order and unread must not depend on the clock.
            created_at: 1_000,
            delivered_at: None,
        }
    }

    fn inbound(id: &str, peer: &str, thread: &str) -> PeerMessageRow {
        msg(id, peer, thread, MessageDirection::Inbound, "received")
    }

    fn outbound(id: &str, peer: &str, thread: &str, status: &str) -> PeerMessageRow {
        msg(id, peer, thread, MessageDirection::Outbound, status)
    }

    #[test]
    fn threads_show_the_latest_first_and_count_what_is_unread() {
        let store = store_with(&["bob", "eve"]);
        store.save_message(&inbound("b1", "bob", "t1")).unwrap();
        store.save_message(&inbound("e1", "eve", "t2")).unwrap();
        store.save_message(&inbound("b2", "bob", "t1")).unwrap();
        // A handshake is not a conversation.
        let mut hello = inbound("h1", "bob", "hello");
        hello.kind = MessageKind::Hello;
        store.save_message(&hello).unwrap();

        let threads = store.list_threads(50).unwrap();
        let seen: Vec<_> = threads
            .iter()
            .map(|t| {
                (
                    t.thread_id.as_str(),
                    t.unread,
                    t.last_message.msg_id.as_str(),
                )
            })
            .collect();
        assert_eq!(seen, [("t1", 2, "b2"), ("t2", 1, "e1")]);
        assert_eq!(store.count_unread().unwrap(), 3);

        // The app showed b1; b2 came in while it was open.
        assert!(store.mark_thread_read("bob", "t1", Some("b1")).unwrap());
        assert_eq!(store.list_threads(50).unwrap()[0].unread, 1);
        assert!(store.mark_thread_read("bob", "t1", None).unwrap());
        assert_eq!(store.count_unread().unwrap(), 1);
        // An older position never makes messages unread again.
        store.mark_thread_read("bob", "t1", Some("b1")).unwrap();
        assert_eq!(store.count_unread().unwrap(), 1);
        assert!(!store.mark_thread_read("bob", "no such", None).unwrap());

        store.block_contact("eve").unwrap();
        assert_eq!(store.count_unread().unwrap(), 0);
        assert_eq!(store.list_threads(50).unwrap().len(), 1);
    }

    #[test]
    fn a_suggestion_waits_and_goes_when_the_owner_writes_back() {
        let store = store_with(&["bob"]);
        store.save_message(&inbound("b1", "bob", "t1")).unwrap();
        let first = outbound("s1", "bob", "t1", STATUS_DRAFT);
        assert!(store.save_suggestion(&first, "b1").unwrap());

        let thread = &store.list_threads(50).unwrap()[0];
        assert_eq!(thread.suggestion.as_ref().unwrap().msg_id, "s1");
        assert_eq!(
            thread.last_message.msg_id, "b1",
            "a draft is not a message yet"
        );
        assert_eq!(
            store.suggestion_reply_to("s1").unwrap().as_deref(),
            Some("b1")
        );

        assert!(store.edit_draft("s1", "better words").unwrap());
        assert_eq!(
            store.get_message("s1").unwrap().unwrap().body,
            "better words"
        );

        // A draft the owner queued stays when suggestions are taken back.
        store
            .save_message(&outbound("own", "bob", "t1", STATUS_DRAFT))
            .unwrap();
        assert_eq!(store.replace_suggestions("bob", "t1").unwrap(), 1);
        assert_eq!(
            store.get_message("s1").unwrap().unwrap().status,
            STATUS_REPLACED
        );
        assert_eq!(
            store.get_message("own").unwrap().unwrap().status,
            STATUS_DRAFT
        );
        assert!(!store.edit_draft("s1", "too late").unwrap());
    }

    #[test]
    fn a_late_suggestion_is_dropped() {
        let store = store_with(&["bob"]);
        store.save_message(&inbound("b1", "bob", "t1")).unwrap();
        store
            .save_message(&outbound("mine", "bob", "t1", "sent"))
            .unwrap();
        let late = outbound("s1", "bob", "t1", STATUS_DRAFT);
        assert!(!store.save_suggestion(&late, "b1").unwrap());
        assert!(store.get_message("s1").unwrap().is_none());
        assert_eq!(store.count_suggestions_since(0).unwrap(), 0);

        // A newer message takes the place of the older suggestion.
        store.save_message(&inbound("b2", "bob", "t1")).unwrap();
        assert!(store
            .save_suggestion(&outbound("s2", "bob", "t1", STATUS_DRAFT), "b2")
            .unwrap());
        store.save_message(&inbound("b3", "bob", "t1")).unwrap();
        assert!(store
            .save_suggestion(&outbound("s3", "bob", "t1", STATUS_DRAFT), "b3")
            .unwrap());
        assert_eq!(
            store.get_message("s2").unwrap().unwrap().status,
            STATUS_REPLACED
        );
        assert_eq!(store.count_suggestions_since(0).unwrap(), 2);
    }

    #[test]
    fn two_contacts_with_the_same_thread_id_stay_apart() {
        let store = store_with(&["bob", "eve"]);
        store.save_message(&inbound("b1", "bob", "same")).unwrap();
        store.save_message(&inbound("e1", "eve", "same")).unwrap();
        assert_eq!(store.list_threads(50).unwrap().len(), 2);

        assert!(store
            .save_suggestion(&outbound("s1", "bob", "same", STATUS_DRAFT), "b1")
            .unwrap());
        assert!(store.pending_suggestion("eve", "same").unwrap().is_none());
        store.mark_thread_read("eve", "same", None).unwrap();
        assert_eq!(store.count_unread().unwrap(), 1);
        assert!(!store.is_last_word("bob", "same", "e1").unwrap());
    }

    #[test]
    fn removing_a_contact_removes_its_suggestions_and_reading_state() {
        let store = store_with(&["bob"]);
        store.save_message(&inbound("b1", "bob", "t1")).unwrap();
        store
            .save_suggestion(&outbound("s1", "bob", "t1", STATUS_DRAFT), "b1")
            .unwrap();
        store.mark_thread_read("bob", "t1", None).unwrap();
        store.delete_contact("bob").unwrap();
        for table in ["peer_suggestions", "peer_thread_reads", "peer_messages"] {
            let left: i64 = store
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(left, 0, "{table}");
        }
    }
}
