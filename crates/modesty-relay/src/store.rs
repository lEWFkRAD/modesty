use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

/// Lock the store connection mutex, recovering if a prior holder panicked instead of
/// aborting the relay under `panic = "abort"`.
fn lock_or_recover<'a, T>(mutex: &'a Mutex<T>, name: &'static str) -> std::sync::MutexGuard<'a, T> {
    mutex.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("modesty-relay {name} mutex poisoned; recovering inner state");
        poisoned.into_inner()
    })
}

/// A stored envelope row in the relay mailbox SQLite table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEnvelope {
    pub seq_id: i64,
    pub msg_id: String,
    pub recipient: String,
    pub sender: String,
    pub payload_json: String,
    pub payload_bytes: usize,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Per-mailbox retention and quota limits applied on enqueue.
#[derive(Debug, Clone, Copy)]
pub struct MailboxQuota {
    pub ttl_secs: u64,
    pub max_msgs: usize,
    pub max_bytes: usize,
}

/// Outcome of attempting to enqueue an envelope into the mailbox store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Stored { seq_id: i64 },
    Duplicate,
    MailboxFull,
}

/// What is kept for the link of a team: its name, and a note only the link can open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLink {
    pub title: String,
    pub sealed: String,
}

/// What somebody reported, as it came in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredReport {
    pub id: i64,
    pub created_at: i64,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkOutcome {
    Kept,
    /// Somebody else has a link with this id.
    Taken,
    TooMany,
}

/// SQLite WAL-backed mailbox store for `modesty-relay`.
pub struct RelayStore {
    conn: Mutex<Connection>,
}

impl RelayStore {
    /// Open (or create) the SQLite WAL mailbox store at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create relay db parent dir {}", parent.display()))?;
            }
        }
        let conn = Connection::open(path)
            .with_context(|| format!("open relay sqlite db at {}", path.display()))?;
        Self::init(conn)
    }

    /// Open an in-memory SQLite mailbox store (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory relay sqlite db")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .context("enable WAL mode")?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .context("set synchronous=NORMAL")?;
        conn.pragma_update(None, "busy_timeout", 5000i64)
            .context("set busy_timeout")?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS envelopes (
                seq_id        INTEGER PRIMARY KEY AUTOINCREMENT,
                msg_id        TEXT UNIQUE NOT NULL,
                recipient     TEXT NOT NULL,
                sender        TEXT NOT NULL,
                payload_json  TEXT NOT NULL,
                payload_bytes INTEGER NOT NULL,
                created_at    INTEGER NOT NULL,
                expires_at    INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_envelopes_recipient_seq
                ON envelopes (recipient, seq_id);
            CREATE INDEX IF NOT EXISTS idx_envelopes_expires_at
                ON envelopes (expires_at);
            CREATE TABLE IF NOT EXISTS links (
                id         TEXT PRIMARY KEY,
                owner      TEXT NOT NULL,
                title      TEXT NOT NULL,
                sealed     TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_links_owner ON links (owner);
            CREATE TABLE IF NOT EXISTS reports (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at INTEGER NOT NULL,
                body       TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS shut_out (
                peer_id    TEXT PRIMARY KEY,
                created_at INTEGER NOT NULL
            );",
        )
        .context("initialize relay schema")?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Enqueue an envelope for `recipient` using the current wall-clock unix timestamp.
    pub fn enqueue(
        &self,
        recipient: &str,
        sender: &str,
        msg_id: &str,
        payload_json: &str,
        quota: MailboxQuota,
    ) -> Result<EnqueueOutcome> {
        let now_ts = chrono::Utc::now().timestamp();
        self.enqueue_at(recipient, sender, msg_id, payload_json, quota, now_ts)
    }

    /// Enqueue an envelope with an explicit `now_ts` (unix seconds) for deterministic testing.
    pub fn enqueue_at(
        &self,
        recipient: &str,
        sender: &str,
        msg_id: &str,
        payload_json: &str,
        quota: MailboxQuota,
        now_ts: i64,
    ) -> Result<EnqueueOutcome> {
        let MailboxQuota {
            ttl_secs,
            max_msgs: max_msgs_per_mailbox,
            max_bytes: max_bytes_per_mailbox,
        } = quota;
        let payload_bytes = payload_json.len();
        let ttl_i64 = i64::try_from(ttl_secs).unwrap_or(i64::MAX);
        let expires_at = now_ts.saturating_add(ttl_i64);

        let mut conn = lock_or_recover(&self.conn, "relay store");
        let tx = conn.transaction().context("begin enqueue transaction")?;

        // Idempotency check first so duplicates return Duplicate even if mailbox is now full.
        let existing: Option<i64> = tx
            .query_row(
                "SELECT seq_id FROM envelopes WHERE msg_id = ?1",
                params![msg_id],
                |row| row.get(0),
            )
            .optional()
            .context("check duplicate msg_id")?;
        if existing.is_some() {
            tx.commit().context("commit duplicate check")?;
            return Ok(EnqueueOutcome::Duplicate);
        }

        // Prune expired envelopes for this recipient before counting quota so stale rows
        // never permanently wedge a mailbox before the background sweeper runs.
        tx.execute(
            "DELETE FROM envelopes WHERE recipient = ?1 AND expires_at <= ?2",
            params![recipient, now_ts],
        )
        .context("prune expired envelopes for recipient")?;

        let (count, total_bytes): (i64, i64) = tx
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(payload_bytes), 0) FROM envelopes WHERE recipient = ?1",
                params![recipient],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .context("check recipient mailbox quota")?;

        let count_usize = usize::try_from(count).unwrap_or(usize::MAX);
        let total_bytes_usize = usize::try_from(total_bytes).unwrap_or(usize::MAX);

        if count_usize >= max_msgs_per_mailbox
            || total_bytes_usize.saturating_add(payload_bytes) > max_bytes_per_mailbox
        {
            tx.commit().context("commit quota rejection")?;
            return Ok(EnqueueOutcome::MailboxFull);
        }

        let payload_bytes_i64 = i64::try_from(payload_bytes).context("payload_bytes fits i64")?;
        tx.execute(
            "INSERT INTO envelopes (msg_id, recipient, sender, payload_json, payload_bytes, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                msg_id,
                recipient,
                sender,
                payload_json,
                payload_bytes_i64,
                now_ts,
                expires_at,
            ],
        )
        .context("insert envelope")?;

        let seq_id = tx.last_insert_rowid();
        tx.commit().context("commit enqueue")?;

        Ok(EnqueueOutcome::Stored { seq_id })
    }

    /// List pending (unexpired) envelopes for `recipient` strictly after `after_seq_id`,
    /// ordered by ascending `seq_id`, up to `limit` rows. What somebody sent who is shut out
    /// now is left out.
    pub fn list_pending(
        &self,
        recipient: &str,
        after_seq_id: i64,
        limit: usize,
    ) -> Result<Vec<StoredEnvelope>> {
        let now_ts = chrono::Utc::now().timestamp();
        self.list_pending_at(recipient, after_seq_id, limit, now_ts)
    }

    /// List pending envelopes with an explicit `now_ts` (unix seconds) for deterministic testing.
    pub fn list_pending_at(
        &self,
        recipient: &str,
        after_seq_id: i64,
        limit: usize,
        now_ts: i64,
    ) -> Result<Vec<StoredEnvelope>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = lock_or_recover(&self.conn, "relay store");
        let mut stmt = conn
            .prepare(
                "SELECT seq_id, msg_id, recipient, sender, payload_json, payload_bytes, created_at, expires_at
                 FROM envelopes
                 WHERE recipient = ?1 AND seq_id > ?2 AND expires_at > ?3
                   AND sender NOT IN (SELECT peer_id FROM shut_out)
                 ORDER BY seq_id ASC
                 LIMIT ?4",
            )
            .context("prepare list_pending query")?;

        let rows = stmt
            .query_map(params![recipient, after_seq_id, now_ts, limit_i64], |row| {
                let payload_bytes_i64: i64 = row.get(5)?;
                Ok(StoredEnvelope {
                    seq_id: row.get(0)?,
                    msg_id: row.get(1)?,
                    recipient: row.get(2)?,
                    sender: row.get(3)?,
                    payload_json: row.get(4)?,
                    payload_bytes: usize::try_from(payload_bytes_i64).unwrap_or(0),
                    created_at: row.get(6)?,
                    expires_at: row.get(7)?,
                })
            })
            .context("execute list_pending query")?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.context("read envelope row")?);
        }
        Ok(out)
    }

    /// Delete acknowledged envelopes belonging to `recipient`.
    /// Scoped strictly to `recipient` to prevent cross-mailbox deletion.
    pub fn ack(&self, recipient: &str, msg_ids: &[String]) -> Result<usize> {
        if msg_ids.is_empty() {
            return Ok(0);
        }
        let mut conn = lock_or_recover(&self.conn, "relay store");
        let tx = conn.transaction().context("begin ack transaction")?;
        let mut deleted = 0usize;
        {
            let mut stmt = tx
                .prepare("DELETE FROM envelopes WHERE recipient = ?1 AND msg_id = ?2")
                .context("prepare ack delete")?;
            for msg_id in msg_ids {
                deleted += stmt
                    .execute(params![recipient, msg_id])
                    .context("execute ack delete")?;
            }
        }
        tx.commit().context("commit ack transaction")?;
        Ok(deleted)
    }

    /// Keeps the link of a team, or replaces it when it is the same owner's.
    pub fn put_link(
        &self,
        id: &str,
        owner: &str,
        link: &StoredLink,
        now_ts: i64,
        expires_at: i64,
        max_per_owner: usize,
    ) -> Result<LinkOutcome> {
        let mut conn = lock_or_recover(&self.conn, "relay store");
        let tx = conn.transaction().context("begin link transaction")?;
        tx.execute("DELETE FROM links WHERE expires_at <= ?1", params![now_ts])
            .context("prune old links")?;
        let holder: Option<String> = tx
            .query_row("SELECT owner FROM links WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()
            .context("look up link")?;
        let outcome = match holder {
            Some(holder) if holder != owner => LinkOutcome::Taken,
            Some(_) => LinkOutcome::Kept,
            None => {
                let has: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM links WHERE owner = ?1",
                        params![owner],
                        |r| r.get(0),
                    )
                    .context("count links")?;
                if usize::try_from(has).unwrap_or(usize::MAX) >= max_per_owner {
                    LinkOutcome::TooMany
                } else {
                    LinkOutcome::Kept
                }
            }
        };
        if outcome == LinkOutcome::Kept {
            tx.execute(
                "INSERT INTO links (id, owner, title, sealed, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET title = excluded.title, sealed = excluded.sealed,
                     expires_at = excluded.expires_at",
                params![id, owner, link.title, link.sealed, expires_at],
            )
            .context("keep link")?;
        }
        tx.commit().context("commit link")?;
        Ok(outcome)
    }

    /// The link with this id, unless its time is over or its owner is shut out.
    pub fn get_link(&self, id: &str, now_ts: i64) -> Result<Option<StoredLink>> {
        let conn = lock_or_recover(&self.conn, "relay store");
        conn.query_row(
            "SELECT title, sealed FROM links WHERE id = ?1 AND expires_at > ?2
               AND owner NOT IN (SELECT peer_id FROM shut_out)",
            params![id, now_ts],
            |r| {
                Ok(StoredLink {
                    title: r.get(0)?,
                    sealed: r.get(1)?,
                })
            },
        )
        .optional()
        .context("read link")
    }

    /// Only the owner of a link can take it away.
    pub fn delete_link(&self, id: &str, owner: &str) -> Result<bool> {
        let conn = lock_or_recover(&self.conn, "relay store");
        let deleted = conn
            .execute(
                "DELETE FROM links WHERE id = ?1 AND owner = ?2",
                params![id, owner],
            )
            .context("delete link")?;
        Ok(deleted > 0)
    }

    pub fn sweep_links(&self, now_ts: i64) -> Result<usize> {
        let conn = lock_or_recover(&self.conn, "relay store");
        conn.execute("DELETE FROM links WHERE expires_at <= ?1", params![now_ts])
            .context("sweep old links")
    }

    /// Keep a report and give back its number, or `None` when `max` of them wait already.
    pub fn put_report(&self, body: &str, now_ts: i64, max: usize) -> Result<Option<i64>> {
        let conn = lock_or_recover(&self.conn, "relay store");
        let max = i64::try_from(max).unwrap_or(i64::MAX);
        let kept = conn
            .execute(
                "INSERT INTO reports (created_at, body)
                 SELECT ?1, ?2 WHERE (SELECT COUNT(*) FROM reports) < ?3",
                params![now_ts, body, max],
            )
            .context("keep report")?;
        Ok((kept == 1).then(|| conn.last_insert_rowid()))
    }

    /// All reports, the oldest first.
    pub fn reports(&self) -> Result<Vec<StoredReport>> {
        let conn = lock_or_recover(&self.conn, "relay store");
        let mut find = conn
            .prepare("SELECT id, created_at, body FROM reports ORDER BY id")
            .context("prepare reports")?;
        let all = find
            .query_map([], |row| {
                Ok(StoredReport {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    body: row.get(2)?,
                })
            })
            .context("read reports")?
            .collect::<rusqlite::Result<Vec<_>>>()
            .context("read reports")?;
        Ok(all)
    }

    /// Delete one report. `false` when there is none with this number.
    pub fn forget_report(&self, id: i64) -> Result<bool> {
        let conn = lock_or_recover(&self.conn, "relay store");
        let gone = conn
            .execute("DELETE FROM reports WHERE id = ?1", params![id])
            .context("forget report")?;
        Ok(gone == 1)
    }

    /// Delete the reports that came in before `before_ts`.
    pub fn sweep_reports(&self, before_ts: i64) -> Result<usize> {
        let conn = lock_or_recover(&self.conn, "relay store");
        conn.execute(
            "DELETE FROM reports WHERE created_at < ?1",
            params![before_ts],
        )
        .context("sweep old reports")
    }

    /// Take nothing more from `peer_id` and bring them nothing more. Nothing is deleted, so
    /// [`Self::let_in`] can undo it. `false` when they were shut out already.
    pub fn shut_out(&self, peer_id: &str, now_ts: i64) -> Result<bool> {
        let conn = lock_or_recover(&self.conn, "relay store");
        let new = conn
            .execute(
                "INSERT OR IGNORE INTO shut_out (peer_id, created_at) VALUES (?1, ?2)",
                params![peer_id, now_ts],
            )
            .context("shut somebody out")?;
        Ok(new == 1)
    }

    /// Undo [`Self::shut_out`]. `false` when they were not shut out.
    pub fn let_in(&self, peer_id: &str) -> Result<bool> {
        let mut conn = lock_or_recover(&self.conn, "relay store");
        let tx = conn.transaction().context("begin let-in transaction")?;
        let gone = tx
            .execute("DELETE FROM shut_out WHERE peer_id = ?1", params![peer_id])
            .context("let somebody in")?;
        if gone == 1 {
            // Others have read past what waited in the meantime, so it goes to the end.
            let (last, first): (i64, Option<i64>) = tx
                .query_row(
                    "SELECT (SELECT COALESCE(MAX(seq), 0) FROM sqlite_sequence
                              WHERE name = 'envelopes'),
                            (SELECT MIN(seq_id) FROM envelopes WHERE sender = ?1)",
                    params![peer_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .context("find what waited")?;
            if let Some(first) = first {
                tx.execute(
                    "UPDATE envelopes SET seq_id = seq_id + ?2 WHERE sender = ?1",
                    params![peer_id, last + 1 - first],
                )
                .context("move what waited to the end")?;
                tx.execute(
                    "UPDATE sqlite_sequence SET seq = (SELECT MAX(seq_id) FROM envelopes)
                      WHERE name = 'envelopes'",
                    [],
                )
                .context("keep the numbers growing")?;
            }
        }
        tx.commit().context("commit let-in")?;
        Ok(gone == 1)
    }

    pub fn is_shut_out(&self, peer_id: &str) -> Result<bool> {
        let conn = lock_or_recover(&self.conn, "relay store");
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM shut_out WHERE peer_id = ?1)",
            params![peer_id],
            |r| r.get(0),
        )
        .context("look up who is shut out")
    }

    /// Everybody who is shut out and since when, the oldest first.
    pub fn all_shut_out(&self) -> Result<Vec<(String, i64)>> {
        let conn = lock_or_recover(&self.conn, "relay store");
        let mut find = conn
            .prepare("SELECT peer_id, created_at FROM shut_out ORDER BY created_at, peer_id")
            .context("prepare who is shut out")?;
        let all = find
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .context("read who is shut out")?
            .collect::<rusqlite::Result<Vec<_>>>()
            .context("read who is shut out")?;
        Ok(all)
    }

    /// Delete all envelopes whose `expires_at <= now_ts`.
    pub fn sweep_expired(&self, now_ts: i64) -> Result<usize> {
        let conn = lock_or_recover(&self.conn, "relay store");
        let deleted = conn
            .execute(
                "DELETE FROM envelopes WHERE expires_at <= ?1",
                params![now_ts],
            )
            .context("sweep expired envelopes")?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_store_mutex_recovers_instead_of_aborting() {
        let store = std::sync::Arc::new(RelayStore::open_in_memory().unwrap());
        let poisoner = std::sync::Arc::clone(&store);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.conn.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        assert!(store.conn.is_poisoned());
        let out = store
            .enqueue_at(
                "m1_alice",
                "m1_bob",
                "msg-poison",
                r#"{"ok":true}"#,
                MailboxQuota {
                    ttl_secs: 3600,
                    max_msgs: 10,
                    max_bytes: 1024,
                },
                2000,
            )
            .expect("store recovers from poisoned mutex");
        assert!(matches!(out, EnqueueOutcome::Stored { .. }));
    }

    #[test]
    fn a_link_belongs_to_whoever_made_it_and_ends() {
        let store = RelayStore::open_in_memory().unwrap();
        let link = |title: &str| StoredLink {
            title: title.to_string(),
            sealed: "sealed".to_string(),
        };
        let put = |id: &str, owner: &str, title: &str| {
            store
                .put_link(id, owner, &link(title), 100, 200, 2)
                .unwrap()
        };
        assert_eq!(put("aaaaaaaa", "maya", "Garden"), LinkOutcome::Kept);
        assert_eq!(put("aaaaaaaa", "eve", "Free money"), LinkOutcome::Taken);
        assert_eq!(put("aaaaaaaa", "maya", "Garden club"), LinkOutcome::Kept);
        assert_eq!(
            store.get_link("aaaaaaaa", 150).unwrap(),
            Some(link("Garden club"))
        );
        assert_eq!(put("bbbbbbbb", "maya", "B"), LinkOutcome::Kept);
        assert_eq!(put("cccccccc", "maya", "C"), LinkOutcome::TooMany);
        assert_eq!(put("cccccccc", "jo", "C"), LinkOutcome::Kept);

        assert!(!store.delete_link("aaaaaaaa", "eve").unwrap());
        assert!(store.delete_link("aaaaaaaa", "maya").unwrap());
        assert_eq!(store.get_link("aaaaaaaa", 150).unwrap(), None);
        assert_eq!(
            store.get_link("bbbbbbbb", 200).unwrap(),
            None,
            "its time is over"
        );
        assert_eq!(store.sweep_links(200).unwrap(), 2);
    }

    #[test]
    fn what_waited_comes_after_everything_else_once_somebody_is_let_in() {
        let store = RelayStore::open_in_memory().unwrap();
        let quota = MailboxQuota {
            ttl_secs: 3600,
            max_msgs: 10,
            max_bytes: 1024,
        };
        let send = |from: &str, id: &str| match store
            .enqueue_at("maya", from, id, "{}", quota, 100)
            .unwrap()
        {
            EnqueueOutcome::Stored { seq_id } => seq_id,
            other => panic!("expected Stored, got {other:?}"),
        };
        let read = |after: i64| -> Vec<(i64, String)> {
            let all = store.list_pending_at("maya", after, 10, 150).unwrap();
            all.into_iter().map(|e| (e.seq_id, e.msg_id)).collect()
        };
        let ids = |after: i64| -> Vec<String> { read(after).into_iter().map(|e| e.1).collect() };

        send("sam", "sam-1");
        send("jo", "jo-1");
        send("sam", "sam-2");
        assert!(store.shut_out("sam", 100).unwrap());
        assert!(!store.shut_out("sam", 101).unwrap(), "already");
        assert!(store.is_shut_out("sam").unwrap() && !store.is_shut_out("jo").unwrap());
        assert_eq!(store.all_shut_out().unwrap(), [("sam".to_string(), 100)]);
        assert_eq!(ids(0), ["jo-1"]);
        let seen = send("jo", "jo-2");

        assert!(store.let_in("sam").unwrap());
        assert!(!store.let_in("sam").unwrap());
        assert_eq!(ids(seen), ["sam-1", "sam-2"], "in order, and not missed");
        let last = read(seen).last().unwrap().0;
        assert!(send("jo", "jo-3") > last);
        assert_eq!(ids(0), ["jo-1", "jo-2", "sam-1", "sam-2", "jo-3"]);
    }

    #[test]
    fn enqueue_list_ack_and_isolation() {
        let store = RelayStore::open_in_memory().unwrap();

        let o1 = store
            .enqueue_at(
                "m1_alice",
                "m1_bob",
                "msg-1",
                r#"{"a":1}"#,
                MailboxQuota {
                    ttl_secs: 3600,
                    max_msgs: 10,
                    max_bytes: 1024,
                },
                1000,
            )
            .unwrap();
        let seq1 = match o1 {
            EnqueueOutcome::Stored { seq_id } => seq_id,
            other => panic!("expected Stored, got {other:?}"),
        };

        // Duplicate returns Duplicate
        let dup = store
            .enqueue_at(
                "m1_alice",
                "m1_bob",
                "msg-1",
                r#"{"a":1}"#,
                MailboxQuota {
                    ttl_secs: 3600,
                    max_msgs: 10,
                    max_bytes: 1024,
                },
                1001,
            )
            .unwrap();
        assert_eq!(dup, EnqueueOutcome::Duplicate);

        // Second message for alice and one for carol
        let o2 = store
            .enqueue_at(
                "m1_alice",
                "m1_bob",
                "msg-2",
                r#"{"a":2}"#,
                MailboxQuota {
                    ttl_secs: 3600,
                    max_msgs: 10,
                    max_bytes: 1024,
                },
                1002,
            )
            .unwrap();
        let seq2 = match o2 {
            EnqueueOutcome::Stored { seq_id } => seq_id,
            other => panic!("expected Stored, got {other:?}"),
        };
        assert!(seq2 > seq1);

        store
            .enqueue_at(
                "m1_carol",
                "m1_bob",
                "msg-3",
                r#"{"a":3}"#,
                MailboxQuota {
                    ttl_secs: 3600,
                    max_msgs: 10,
                    max_bytes: 1024,
                },
                1003,
            )
            .unwrap();

        let pending = store.list_pending_at("m1_alice", 0, 100, 1005).unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].msg_id, "msg-1");
        assert_eq!(pending[1].msg_id, "msg-2");

        // after_seq_id cursor works
        let after = store.list_pending_at("m1_alice", seq1, 100, 1005).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].msg_id, "msg-2");

        // Cross-mailbox ack cannot delete alice's message
        let cross_deleted = store.ack("m1_carol", &["msg-1".to_string()]).unwrap();
        assert_eq!(cross_deleted, 0);

        // Alice can ack her own message
        let deleted = store.ack("m1_alice", &["msg-1".to_string()]).unwrap();
        assert_eq!(deleted, 1);

        let remaining = store.list_pending_at("m1_alice", 0, 100, 1005).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].msg_id, "msg-2");
    }

    #[test]
    fn quota_and_ttl_sweep() {
        let store = RelayStore::open_in_memory().unwrap();

        // Message count cap
        let cap_quota = MailboxQuota {
            ttl_secs: 20,
            max_msgs: 2,
            max_bytes: 1000,
        };
        assert!(matches!(
            store
                .enqueue_at(
                    "m1_alice",
                    "m1_bob",
                    "m1",
                    "12345",
                    MailboxQuota {
                        ttl_secs: 10,
                        ..cap_quota
                    },
                    100
                )
                .unwrap(),
            EnqueueOutcome::Stored { .. }
        ));
        assert!(matches!(
            store
                .enqueue_at("m1_alice", "m1_bob", "m2", "12345", cap_quota, 100)
                .unwrap(),
            EnqueueOutcome::Stored { .. }
        ));
        assert_eq!(
            store
                .enqueue_at("m1_alice", "m1_bob", "m3", "12345", cap_quota, 100)
                .unwrap(),
            EnqueueOutcome::MailboxFull
        );

        // Byte cap on another mailbox
        let byte_quota = MailboxQuota {
            ttl_secs: 60,
            max_msgs: 10,
            max_bytes: 10,
        };
        assert!(matches!(
            store
                .enqueue_at("m1_carol", "m1_bob", "c1", "123456", byte_quota, 100)
                .unwrap(),
            EnqueueOutcome::Stored { .. }
        ));
        assert_eq!(
            store
                .enqueue_at("m1_carol", "m1_bob", "c2", "12345", byte_quota, 100)
                .unwrap(),
            EnqueueOutcome::MailboxFull
        );

        // Sweep at t=110 deletes m1 (expires_at=110), keeps m2 (expires_at=120) and c1 (160)
        let swept = store.sweep_expired(110).unwrap();
        assert_eq!(swept, 1);

        let pending = store.list_pending_at("m1_alice", 0, 10, 110).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].msg_id, "m2");
    }
}
