//! Notes and clock stamps pinned into earlier messages of a chat, kept across restarts.
//!
//! These texts are sent to the model but are not part of the message rows, so a restarted
//! gateway could not rebuild the same request and the engine had to read the whole chat again.

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, OptionalExtension};

use super::SessionStore;

/// Largest pin record kept for one session, well above a full context window of ordinary
/// turns. A larger one is dropped, and the next restart reads that chat in full again.
pub(crate) const MAX_PROMPT_PINS_BYTES: usize = 256 * 1024;

/// `ON DELETE CASCADE` lets an older binary, which does not know this table, delete sessions.
pub(super) const PROMPT_PINS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS session_prompt_pins (
        session_id TEXT PRIMARY KEY,
        compaction_at TEXT,
        pins_json TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
    );";

impl SessionStore {
    /// Replace the pin record of a session. Does nothing if the session no longer exists.
    ///
    /// Pins point at positions in the history, and a compaction moves those positions. The
    /// record therefore names the compaction it belongs to.
    pub(crate) async fn save_prompt_pins(&self, session_id: &str, pins_json: String) -> Result<()> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            if pins_json.len() > MAX_PROMPT_PINS_BYTES {
                conn.execute(
                    "DELETE FROM session_prompt_pins WHERE session_id = ?1",
                    params![session_id],
                )?;
                return Ok(());
            }
            conn.prepare_cached(
                "INSERT INTO session_prompt_pins(session_id, compaction_at, pins_json, updated_at)
                 SELECT s.id,
                        (SELECT c.updated_at FROM session_compactions c WHERE c.session_id = s.id),
                        ?2, ?3
                 FROM sessions s WHERE s.id = ?1
                 ON CONFLICT(session_id) DO UPDATE SET
                     compaction_at = excluded.compaction_at,
                     pins_json = excluded.pins_json,
                     updated_at = excluded.updated_at",
            )?
            .execute(params![session_id, pins_json, Utc::now().to_rfc3339()])?;
            Ok(())
        })
        .await
    }

    /// Load the pin record of a session, unless the history was compacted after it was saved.
    pub(crate) async fn load_prompt_pins(&self, session_id: &str) -> Result<Option<String>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT p.pins_json FROM session_prompt_pins p
                     WHERE p.session_id = ?1
                       AND p.compaction_at IS
                           (SELECT c.updated_at FROM session_compactions c
                            WHERE c.session_id = p.session_id)",
                )?
                .query_row(params![session_id], |r| r.get(0))
                .optional()?)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use modesty_llm::ChatMessage;

    fn user(text: &str) -> ChatMessage {
        ChatMessage {
            role: "user".to_string(),
            content: text.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }
    }

    #[tokio::test]
    async fn pins_follow_the_session_and_its_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("sessions.db")).unwrap();
        let sid = store.create_session("pins").await.unwrap();
        let msg_id = store
            .append_message_returning_id(&sid, &user("hello"))
            .await
            .unwrap();
        assert_eq!(store.load_prompt_pins(&sid).await.unwrap(), None);

        store.save_prompt_pins(&sid, "one".into()).await.unwrap();
        store.save_prompt_pins(&sid, "two".into()).await.unwrap();
        assert_eq!(
            store.load_prompt_pins(&sid).await.unwrap().as_deref(),
            Some("two")
        );

        // A compaction moves history positions, so older pins no longer apply.
        store
            .save_session_compaction(&sid, msg_id, &[user("summary")])
            .await
            .unwrap();
        assert_eq!(store.load_prompt_pins(&sid).await.unwrap(), None);
        store.save_prompt_pins(&sid, "three".into()).await.unwrap();
        assert_eq!(
            store.load_prompt_pins(&sid).await.unwrap().as_deref(),
            Some("three")
        );

        // An oversized record is dropped rather than kept or truncated.
        store
            .save_prompt_pins(&sid, "x".repeat(MAX_PROMPT_PINS_BYTES + 1))
            .await
            .unwrap();
        assert_eq!(store.load_prompt_pins(&sid).await.unwrap(), None);

        // A missing session is not an error and leaves nothing behind.
        store.save_prompt_pins("gone", "x".into()).await.unwrap();
        assert_eq!(store.load_prompt_pins("gone").await.unwrap(), None);

        store.save_prompt_pins(&sid, "four".into()).await.unwrap();
        assert!(store.delete_session(&sid).await.unwrap());
        assert_eq!(pin_rows(&store).await, 0);
    }

    #[tokio::test]
    async fn older_binary_can_delete_a_session_that_has_pins() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("sessions.db")).unwrap();
        let sid = store.create_session("pins").await.unwrap();
        store.save_prompt_pins(&sid, "one".into()).await.unwrap();
        // The older delete knows nothing about the pin table.
        store
            .with_conn(move |conn| {
                conn.execute("DELETE FROM sessions WHERE id = ?1", params![sid])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(pin_rows(&store).await, 0);
    }

    async fn pin_rows(store: &SessionStore) -> i64 {
        store
            .with_conn(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM session_prompt_pins", [], |r| r.get(0))?)
            })
            .await
            .unwrap()
    }
}
