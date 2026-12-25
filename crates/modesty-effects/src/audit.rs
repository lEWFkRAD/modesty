//! Append-only SHA-256 hash-chained SQLite audit log.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub id: String,
    pub ts: String,
    pub session_id: String,
    pub kind: String,
    pub summary: String,
    pub decision: String,
    pub ok: bool,
    pub output_preview: String,
    #[serde(default)]
    pub prev_hash: String,
    #[serde(default)]
    pub entry_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditVerifyReport {
    pub ok: bool,
    pub total: usize,
    pub verified: usize,
    pub legacy_unhashed: usize,
    pub head_hash: String,
    pub broken_rowid: Option<i64>,
    pub broken_id: Option<String>,
    pub message: String,
}

/// Genesis hash for the SHA-256 audit log chain (64 hex zeros).
pub const AUDIT_GENESIS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Hardware-accelerated FIPS 180-4 SHA-256 returning 64 lowercase hex characters.
pub use modesty_peer::sha256_hex;

/// Legacy v1 delimiter-based SHA-256 hash retained ONLY for verifying pre-v2 audit rows.
fn compute_audit_hash_v1(prev_hash: &str, rec: &AuditRecord) -> String {
    let canonical = format!(
        "{prev_hash}|{}|{}|{}|{}|{}|{}|{}|{}",
        rec.id,
        rec.ts,
        rec.session_id,
        rec.kind,
        rec.summary,
        rec.decision,
        rec.ok,
        rec.output_preview
    );
    sha256_hex(canonical.as_bytes())
}

/// Deterministic, injective length-prefixed SHA-256 hash over an append-only audit record
/// and its predecessor hash (v2 domain-separated framing; immune to `|` delimiter collisions).
pub fn compute_audit_hash(prev_hash: &str, rec: &AuditRecord) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"modesty-audit-v2\0");
    let ok_str = if rec.ok { "true" } else { "false" };
    let fields: [&str; 9] = [
        prev_hash,
        &rec.id,
        &rec.ts,
        &rec.session_id,
        &rec.kind,
        &rec.summary,
        &rec.decision,
        ok_str,
        &rec.output_preview,
    ];
    for f in fields {
        h.update((f.len() as u64).to_be_bytes());
        h.update(f.as_bytes());
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Audit log (append-only hash-chained SQLite)
// ---------------------------------------------------------------------------

pub struct AuditLog {
    pub(crate) conn: Mutex<Connection>,
    /// The database file, or `None` for an in-memory log.
    file: Option<PathBuf>,
}

impl AuditLog {
    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -4000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
        )
        .context("configuring audit_log pragmas")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS audit_log (
                id TEXT PRIMARY KEY,
                ts TEXT NOT NULL,
                session_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                summary TEXT NOT NULL,
                decision TEXT NOT NULL,
                ok INTEGER NOT NULL,
                output_preview TEXT NOT NULL,
                prev_hash TEXT NOT NULL DEFAULT '',
                entry_hash TEXT NOT NULL DEFAULT '',
                hash_version INTEGER NOT NULL DEFAULT 2
            );
            CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit_log(ts DESC, id DESC);
            CREATE TRIGGER IF NOT EXISTS audit_log_no_update
            BEFORE UPDATE ON audit_log
            BEGIN
                SELECT RAISE(ABORT, 'audit_log is append-only');
            END;
            CREATE TRIGGER IF NOT EXISTS audit_log_no_delete
            BEFORE DELETE ON audit_log
            BEGIN
                SELECT RAISE(ABORT, 'audit_log is append-only');
            END;",
        )?;
        // Non-destructive migration for existing ~/.modesty/audit.db databases
        let ensure_audit_column = |column: &str, col_def: &str| -> Result<()> {
            let mut stmt = conn.prepare("PRAGMA table_info(audit_log)")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(1)?;
                if name == column {
                    return Ok(());
                }
            }
            drop(rows);
            drop(stmt);
            conn.execute(
                &format!("ALTER TABLE audit_log ADD COLUMN {column} {col_def}"),
                [],
            )?;
            Ok(())
        };
        ensure_audit_column("prev_hash", "TEXT NOT NULL DEFAULT ''")?;
        ensure_audit_column("entry_hash", "TEXT NOT NULL DEFAULT ''")?;
        ensure_audit_column("hash_version", "INTEGER NOT NULL DEFAULT 1")?;
        let file = conn.path().filter(|p| !p.is_empty()).map(PathBuf::from);
        Ok(Self {
            conn: Mutex::new(conn),
            file,
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let p = path.as_ref();
        let conn = Connection::open(p).context("opening audit log")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
        }
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("opening in-memory audit log")?;
        Self::init(conn)
    }

    pub fn record(&self, rec: &AuditRecord) -> Result<()> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("begin immediate audit_log tx")?;
        let prev_hash: String = match tx.query_row(
            "SELECT entry_hash FROM audit_log WHERE entry_hash != '' ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        ) {
            Ok(h) if !h.is_empty() => h,
            Ok(_) | Err(rusqlite::Error::QueryReturnedNoRows) => AUDIT_GENESIS_HASH.to_string(),
            Err(e) => return Err(e).context("reading previous audit_log hash"),
        };
        let entry_hash = compute_audit_hash(&prev_hash, rec);
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO audit_log (id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash, hash_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 2)",
            )?;
            stmt.execute(params![
                rec.id,
                rec.ts,
                rec.session_id,
                rec.kind,
                rec.summary,
                rec.decision,
                rec.ok as i64,
                rec.output_preview,
                prev_hash,
                entry_hash,
            ])?;
        }
        tx.commit().context("commit audit_log tx")?;
        Ok(())
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<AuditRecord>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash
             FROM audit_log ORDER BY rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(AuditRecord {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                kind: r.get(3)?,
                summary: r.get(4)?,
                decision: r.get(5)?,
                ok: r.get::<_, i64>(6)? != 0,
                output_preview: r.get(7)?,
                prev_hash: r.get(8)?,
                entry_hash: r.get(9)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Walk every row ordered by `rowid ASC` and strictly verify the SHA-256 hash chain.
    /// Pre-chain legacy rows (both `prev_hash` and `entry_hash` empty before chaining began)
    /// are counted honestly in `legacy_unhashed`; every chained row is verified strictly.
    ///
    /// The walk reads every row, so on a file it uses its own read-only connection. Holding the
    /// shared one would make each audited action wait until the whole log has been hashed.
    pub fn verify_chain(&self) -> Result<AuditVerifyReport> {
        let Some(file) = &self.file else {
            return Self::verify_rows(&self.conn.lock().unwrap_or_else(|e| e.into_inner()));
        };
        let reader = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .context("opening audit log for verification")?;
        reader.busy_timeout(Duration::from_secs(5))?;
        Self::verify_rows(&reader)
    }

    fn verify_rows(conn: &Connection) -> Result<AuditVerifyReport> {
        let mut stmt = conn.prepare(
            "SELECT rowid, id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash, hash_version
             FROM audit_log ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(11).unwrap_or(1),
                AuditRecord {
                    id: r.get(1)?,
                    ts: r.get(2)?,
                    session_id: r.get(3)?,
                    kind: r.get(4)?,
                    summary: r.get(5)?,
                    decision: r.get(6)?,
                    ok: r.get::<_, i64>(7)? != 0,
                    output_preview: r.get(8)?,
                    prev_hash: r.get(9)?,
                    entry_hash: r.get(10)?,
                },
            ))
        })?;

        let mut expected_prev = AUDIT_GENESIS_HASH.to_string();
        let mut total = 0usize;
        let mut verified = 0usize;
        let mut legacy_unhashed = 0usize;
        let mut seen_chained = false;
        let mut seen_v2 = false;

        for row in rows {
            let (rowid, hash_version, rec) = row?;
            total += 1;

            if rec.prev_hash.is_empty() && rec.entry_hash.is_empty() {
                if !seen_chained {
                    legacy_unhashed += 1;
                    continue;
                }
                return Ok(AuditVerifyReport {
                    ok: false,
                    total,
                    verified,
                    legacy_unhashed,
                    head_hash: expected_prev,
                    broken_rowid: Some(rowid),
                    broken_id: Some(rec.id.clone()),
                    message: format!(
                        "Tamper detected at rowid {} (id={}): unhashed row inserted after hash chain began.",
                        rowid, rec.id
                    ),
                });
            }

            seen_chained = true;
            if hash_version < 2 && seen_v2 {
                return Ok(AuditVerifyReport {
                    ok: false,
                    total,
                    verified,
                    legacy_unhashed,
                    head_hash: expected_prev,
                    broken_rowid: Some(rowid),
                    broken_id: Some(rec.id.clone()),
                    message: format!(
                        "Tamper detected at rowid {} (id={}): hash_version downgrade from v2 to v{hash_version}.",
                        rowid, rec.id
                    ),
                });
            }
            if hash_version >= 2 {
                seen_v2 = true;
            }
            if rec.prev_hash != expected_prev {
                return Ok(AuditVerifyReport {
                    ok: false,
                    total,
                    verified,
                    legacy_unhashed,
                    head_hash: expected_prev.clone(),
                    broken_rowid: Some(rowid),
                    broken_id: Some(rec.id.clone()),
                    message: format!(
                        "Hash chain broken at rowid {} (id={}): prev_hash mismatch (expected {}, found {}).",
                        rowid,
                        rec.id,
                        &expected_prev[..expected_prev.floor_char_boundary(expected_prev.len().min(12))],
                        &rec.prev_hash[..rec.prev_hash.floor_char_boundary(rec.prev_hash.len().min(12))]
                    ),
                });
            }

            let recomputed = if hash_version >= 2 {
                compute_audit_hash(&rec.prev_hash, &rec)
            } else {
                compute_audit_hash_v1(&rec.prev_hash, &rec)
            };
            if rec.entry_hash != recomputed {
                return Ok(AuditVerifyReport {
                    ok: false,
                    total,
                    verified,
                    legacy_unhashed,
                    head_hash: expected_prev,
                    broken_rowid: Some(rowid),
                    broken_id: Some(rec.id.clone()),
                    message: format!(
                        "Tamper detected at rowid {} (id={}): entry_hash does not match record contents.",
                        rowid, rec.id
                    ),
                });
            }

            expected_prev = rec.entry_hash;
            verified += 1;
        }

        if total > 0 && verified == 0 {
            return Ok(AuditVerifyReport {
                ok: false,
                total,
                verified,
                legacy_unhashed,
                head_hash: expected_prev,
                broken_rowid: Some(1),
                broken_id: None,
                message: format!(
                    "Unverified audit log: all {legacy_unhashed} rows are unhashed (0 chained records)."
                ),
            });
        }

        let short_head =
            &expected_prev[..expected_prev.floor_char_boundary(expected_prev.len().min(12))];
        let message = if total == 0 {
            "OK (0 records in audit log)".to_string()
        } else if legacy_unhashed == 0 {
            format!("OK ({verified} records verified, head={short_head})")
        } else {
            format!(
                "OK ({verified} chained records verified, {legacy_unhashed} legacy pre-chain rows, head={short_head})"
            )
        };

        Ok(AuditVerifyReport {
            ok: true,
            total,
            verified,
            legacy_unhashed,
            head_hash: expected_prev,
            broken_rowid: None,
            broken_id: None,
            message,
        })
    }
}
