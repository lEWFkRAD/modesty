use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

use crate::anomalies::{classify_anomalies, is_non_tir_model};
use crate::train::{format_scorecard, run_train};
use crate::types::{
    EpisodicReflex, EpisodicReflexUpsert, ExportedMessage, FullTrajectoryRecord, RsiScorecard,
    RsiTrainConfig, RsiTrainResult, TirHopRecord, TurnTrace,
};

pub struct RsiStore {
    conn: Mutex<Connection>,
}

fn luhn_valid(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut n = u32::from(d);
        if double {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        sum += n;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn has_known_card_iin(digits: &[u8]) -> bool {
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let d0 = digits[0];
    let d1 = digits[1];
    let prefix2 = d0 * 10 + d1;
    let prefix4 = u16::from(digits[0]) * 1000
        + u16::from(digits[1]) * 100
        + u16::from(digits[2]) * 10
        + u16::from(digits[3]);
    d0 == 4
        || (51..=55).contains(&prefix2)
        || (2221..=2720).contains(&prefix4)
        || prefix2 == 34
        || prefix2 == 37
        || prefix4 == 6011
        || prefix2 == 65
}

fn match_luhn_card_at(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'-') {
        return None;
    }
    if !bytes[start].is_ascii_digit() {
        return None;
    }
    let mut digits = [0u8; 20];
    let mut dlen = 0usize;
    let mut j = start;
    let mut last_digit_end = start;
    let mut prev_sep = false;
    while j < bytes.len() && dlen < 20 {
        let b = bytes[j];
        if b.is_ascii_digit() {
            digits[dlen] = b - b'0';
            dlen += 1;
            j += 1;
            last_digit_end = j;
            prev_sep = false;
        } else if (b == b' ' || b == b'-') && !prev_sep && dlen > 0 {
            prev_sep = true;
            j += 1;
        } else {
            break;
        }
    }
    if !(13..=19).contains(&dlen) {
        return None;
    }
    if last_digit_end < bytes.len()
        && (bytes[last_digit_end].is_ascii_alphanumeric() || bytes[last_digit_end] == b'-')
    {
        return None;
    }
    let slice = &digits[..dlen];
    if has_known_card_iin(slice) && luhn_valid(slice) {
        Some(last_digit_end)
    } else {
        None
    }
}

fn match_labeled_tin_at(bytes: &[u8], start: usize) -> Option<(usize, usize, &'static str)> {
    if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        return None;
    }
    let labels: [(&[u8], &str); 6] = [
        (b"tax_id", "[PII-TIN]"),
        (b"taxid", "[PII-TIN]"),
        (b"itin", "[PII-SSN]"),
        (b"ssn", "[PII-SSN]"),
        (b"ein", "[PII-EIN]"),
        (b"tin", "[PII-TIN]"),
    ];
    let mut matched: Option<(usize, &'static str)> = None;
    for (lbl, tag) in labels {
        if bytes.len() >= start + lbl.len()
            && bytes[start..start + lbl.len()].eq_ignore_ascii_case(lbl)
        {
            matched = Some((start + lbl.len(), tag));
            break;
        }
    }
    let (mut j, tag) = matched?;
    let mut saw_sep = false;
    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b':' | b'=' | b'#') {
        saw_sep = true;
        j += 1;
    }
    if !saw_sep || j + 9 > bytes.len() {
        return None;
    }
    if !bytes[j..j + 9].iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if j + 9 < bytes.len() && bytes[j + 9].is_ascii_alphanumeric() {
        return None;
    }
    Some((j, j + 9, tag))
}

fn match_us_phone_at(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    // Form 1: (NXX) NXX-XXXX or (NXX)NXX-XXXX
    if bytes[start] == b'(' && start + 13 <= len {
        if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            return None;
        }
        let area_ok = (b'2'..=b'9').contains(&bytes[start + 1])
            && bytes[start + 2].is_ascii_digit()
            && bytes[start + 3].is_ascii_digit()
            && bytes[start + 4] == b')';
        if area_ok {
            let mut j = start + 5;
            if j < len && bytes[j] == b' ' {
                j += 1;
            }
            if j + 8 <= len
                && (b'2'..=b'9').contains(&bytes[j])
                && bytes[j + 1].is_ascii_digit()
                && bytes[j + 2].is_ascii_digit()
                && matches!(bytes[j + 3], b'-' | b'.' | b' ')
                && bytes[j + 4..j + 8].iter().all(|b| b.is_ascii_digit())
                && (j + 8 == len || !bytes[j + 8].is_ascii_alphanumeric())
            {
                return Some(j + 8);
            }
        }
    }
    // Form 2: [+1[- .]]NXX-NXX-XXXX (requires '-' or '.' consistently with valid NANP NXX)
    if start > 0
        && (bytes[start - 1].is_ascii_alphanumeric() || matches!(bytes[start - 1], b'-' | b'.'))
    {
        return None;
    }
    let mut j = start;
    if j + 3 <= len
        && bytes[j] == b'+'
        && bytes[j + 1] == b'1'
        && matches!(bytes[j + 2], b'-' | b' ' | b'.')
    {
        j += 3;
    }
    if j + 12 <= len
        && (b'2'..=b'9').contains(&bytes[j])
        && bytes[j + 1].is_ascii_digit()
        && bytes[j + 2].is_ascii_digit()
        && matches!(bytes[j + 3], b'-' | b'.')
        && bytes[j + 7] == bytes[j + 3]
        && (b'2'..=b'9').contains(&bytes[j + 4])
        && bytes[j + 5].is_ascii_digit()
        && bytes[j + 6].is_ascii_digit()
        && bytes[j + 8..j + 12].iter().all(|b| b.is_ascii_digit())
        && (j + 12 == len
            || (!bytes[j + 12].is_ascii_alphanumeric() && !matches!(bytes[j + 12], b'-' | b'.')))
    {
        return Some(j + 12);
    }
    None
}

/// Best-effort scrubbing of common PII patterns (SSNs, EINs, labeled 9-digit TINs,
/// Luhn-valid payment cards, US phone numbers, emails, and user home-directory paths)
/// on top of `SecretRedactor`'s credential scrubbing. Pattern scrubbing is not a
/// substitute for `no_rsi_export = true` and `rsi_enabled = false` on regulated scopes.
pub fn scrub_pii_and_secrets(text: &str, redactor: &modesty_secrets::SecretRedactor) -> String {
    let base = redactor.scrub(text);
    let mut out = String::with_capacity(base.len());
    let bytes = base.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // 1. SSN pattern: DDD-DD-DDDD bounded by non-digits
        if i + 11 <= len
            && bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3] == b'-'
            && bytes[i + 4].is_ascii_digit()
            && bytes[i + 5].is_ascii_digit()
            && bytes[i + 6] == b'-'
            && bytes[i + 7].is_ascii_digit()
            && bytes[i + 8].is_ascii_digit()
            && bytes[i + 9].is_ascii_digit()
            && bytes[i + 10].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_digit())
            && (i + 11 == len || !bytes[i + 11].is_ascii_digit())
        {
            out.push_str("[PII-SSN]");
            i += 11;
            continue;
        }
        // 1b. Labeled 9-digit SSN/ITIN/EIN/TIN (e.g. `ssn: 123456789`, `ein=123456789`)
        if let Some((digits_start, digits_end, tag)) = match_labeled_tin_at(bytes, i) {
            out.push_str(&base[i..digits_start]);
            out.push_str(tag);
            i = digits_end;
            continue;
        }
        // 1c. EIN pattern: DD-DDDDDDD bounded by non-alphanumeric and non-hyphen
        if i + 10 <= len
            && bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2] == b'-'
            && bytes[i + 3..i + 10].iter().all(|b| b.is_ascii_digit())
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'-'))
            && (i + 10 == len || (!bytes[i + 10].is_ascii_alphanumeric() && bytes[i + 10] != b'-'))
        {
            out.push_str("[PII-EIN]");
            i += 10;
            continue;
        }
        // 1d. Luhn-valid payment card (PAN) with major-network IIN prefix
        if let Some(end) = match_luhn_card_at(bytes, i) {
            out.push_str("[PII-CARD]");
            i = end;
            continue;
        }
        // 1e. US phone numbers: (NXX) NXX-XXXX or [+1-]NXX-NXX-XXXX
        if let Some(end) = match_us_phone_at(bytes, i) {
            out.push_str("[PII-PHONE]");
            i = end;
            continue;
        }
        // 2. Home directory username: /home/<user>/, /Users/<user>/, or C:\Users\<user> / C:/Users/<user>
        if (bytes[i..].starts_with(b"/home/") || bytes[i..].starts_with(b"/Users/"))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let prefix_len = if bytes[i..].starts_with(b"/home/") {
                6
            } else {
                7
            };
            let mut j = i + prefix_len;
            while j < len
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b'.'))
            {
                j += 1;
            }
            if j > i + prefix_len {
                out.push_str(&base[i..i + prefix_len]);
                out.push_str("<user>");
                i = j;
                continue;
            }
        }
        // 2b. Windows user home directory: C:\Users\<user> or C:/Users/<user>
        if i + 9 <= len
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && matches!(bytes[i + 2], b'\\' | b'/')
            && bytes[i + 3..i + 8].eq_ignore_ascii_case(b"users")
            && matches!(bytes[i + 8], b'\\' | b'/')
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let prefix_len = 9;
            let mut j = i + prefix_len;
            while j < len
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b'.'))
            {
                j += 1;
            }
            if j > i + prefix_len {
                out.push_str(&base[i..i + prefix_len]);
                out.push_str("<user>");
                i = j;
                continue;
            }
        }
        // 3. Email addresses: local@domain.tld
        if bytes[i].is_ascii_alphanumeric()
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || matches!(bytes[i - 1], b'.' | b'_' | b'%' | b'+' | b'-')))
        {
            let mut j = i;
            while j < len
                && (bytes[j].is_ascii_alphanumeric()
                    || matches!(bytes[j], b'.' | b'_' | b'%' | b'+' | b'-'))
            {
                j += 1;
            }
            if j > i && j < len && bytes[j] == b'@' {
                let dom_start = j + 1;
                let mut k = dom_start;
                let mut saw_dot = false;
                while k < len
                    && (bytes[k].is_ascii_alphanumeric() || matches!(bytes[k], b'.' | b'-'))
                {
                    if bytes[k] == b'.' {
                        saw_dot = true;
                    }
                    k += 1;
                }
                if saw_dot && k > dom_start + 3 && bytes[k - 1].is_ascii_alphabetic() {
                    out.push_str("[PII-EMAIL]");
                    i = k;
                    continue;
                }
            }
        }
        if let Some(ch) = base[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scrub_trace(trace: &TurnTrace, redactor: &modesty_secrets::SecretRedactor) -> TurnTrace {
    let mut t = trace.clone();
    t.prompt_preview = scrub_pii_and_secrets(&t.prompt_preview, redactor);
    t.response_preview = scrub_pii_and_secrets(&t.response_preview, redactor);
    if let Some(fb) = t.user_feedback.as_deref() {
        t.user_feedback = Some(scrub_pii_and_secrets(fb, redactor));
    }
    for hop in &mut t.tir_hops {
        hop.tool = scrub_pii_and_secrets(&hop.tool, redactor);
        hop.summary = scrub_pii_and_secrets(&hop.summary, redactor);
        if let Some(prev) = hop.output_preview.as_deref() {
            hop.output_preview = Some(scrub_pii_and_secrets(prev, redactor));
        }
    }
    t
}

fn escape_like_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

impl RsiStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).context("open rsi store")?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory rsi store")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -4000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
        )
        .context("configuring rsi pragmas")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS turns (
                id TEXT PRIMARY KEY,
                ts TEXT NOT NULL,
                session_id TEXT NOT NULL,
                model TEXT NOT NULL,
                prompt_preview TEXT NOT NULL,
                response_preview TEXT NOT NULL,
                prompt_tokens INTEGER NOT NULL,
                completion_tokens INTEGER NOT NULL,
                context_tokens INTEGER NOT NULL DEFAULT 0,
                peak_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                cached_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                cache_tracked INTEGER NOT NULL DEFAULT 1,
                reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                decode_tok_s REAL NOT NULL,
                tir_hops TEXT NOT NULL,
                kv_rollbacks INTEGER NOT NULL,
                kv_tokens_reclaimed INTEGER NOT NULL,
                kv_folds INTEGER NOT NULL,
                kv_tokens_saved INTEGER NOT NULL,
                outer_kv_tokens_saved INTEGER NOT NULL DEFAULT 0,
                client_tool_calls INTEGER NOT NULL,
                tir_bypass_candidates INTEGER NOT NULL DEFAULT -1,
                verified_diff_applied INTEGER NOT NULL,
                feedback TEXT,
                anomaly_tags TEXT NOT NULL DEFAULT '[]',
                scope TEXT NOT NULL DEFAULT '',
                exportable INTEGER NOT NULL DEFAULT 1,
                outcome_status TEXT NOT NULL DEFAULT '',
                tool_error_count INTEGER NOT NULL DEFAULT 0,
                tool_recovery_count INTEGER NOT NULL DEFAULT 0,
                verify_cmd_passed INTEGER NOT NULL DEFAULT -1,
                user_corrected_next INTEGER NOT NULL DEFAULT 0,
                turn_wall_ms INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_turns_session ON turns(session_id, ts);
            CREATE INDEX IF NOT EXISTS idx_turns_ts ON turns(ts DESC);",
        )?;
        let ensure_column = |column: &str, col_def: &str| -> Result<bool> {
            let mut stmt = conn.prepare("PRAGMA table_info(turns)")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(1)?;
                if name == column {
                    return Ok(false);
                }
            }
            drop(rows);
            drop(stmt);
            conn.execute(
                &format!("ALTER TABLE turns ADD COLUMN {column} {col_def}"),
                [],
            )?;
            Ok(true)
        };
        ensure_column("cached_prompt_tokens", "INTEGER NOT NULL DEFAULT 0")?;
        if ensure_column("cache_tracked", "INTEGER NOT NULL DEFAULT 0")? {
            conn.execute(
                "UPDATE turns SET cache_tracked = 1 \
                 WHERE cache_tracked = 0 \
                   AND rowid >= (SELECT MIN(rowid) FROM turns WHERE cached_prompt_tokens > 0)",
                [],
            )?;
        }
        ensure_column("reasoning_tokens", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column("anomaly_tags", "TEXT NOT NULL DEFAULT '[]'")?;
        ensure_column("scope", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column("exportable", "INTEGER NOT NULL DEFAULT 1")?;
        ensure_column("outer_kv_tokens_saved", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column("tir_bypass_candidates", "INTEGER NOT NULL DEFAULT -1")?;
        ensure_column("outcome_status", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column("tool_error_count", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column("tool_recovery_count", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column("verify_cmd_passed", "INTEGER NOT NULL DEFAULT -1")?;
        ensure_column("user_corrected_next", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column("turn_wall_ms", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column("context_tokens", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column("peak_prompt_tokens", "INTEGER NOT NULL DEFAULT 0")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS episodic_reflexes (
                id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_seen_at TEXT NOT NULL,
                scope TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                repo_key TEXT NOT NULL,
                signal TEXT NOT NULL,
                error_signature TEXT NOT NULL,
                hint_text TEXT NOT NULL,
                hit_count INTEGER NOT NULL DEFAULT 1,
                success_after_hint INTEGER NOT NULL DEFAULT 0,
                suppressed INTEGER NOT NULL DEFAULT 0,
                UNIQUE(scope, tool_name, repo_key, error_signature)
            );
            CREATE INDEX IF NOT EXISTS idx_episodic_reflexes_lookup
                ON episodic_reflexes(scope, tool_name, repo_key, suppressed, last_seen_at DESC);",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn record_turn(
        &self,
        trace: &TurnTrace,
        redactor: &modesty_secrets::SecretRedactor,
    ) -> Result<()> {
        self.record_turn_scoped(trace, redactor, "", true)
    }

    pub fn record_turn_scoped(
        &self,
        trace: &TurnTrace,
        redactor: &modesty_secrets::SecretRedactor,
        scope: &str,
        exportable: bool,
    ) -> Result<()> {
        let mut t = scrub_trace(trace, redactor);
        if t.anomaly_tags.is_empty() {
            t.anomaly_tags = classify_anomalies(&t);
        }
        let hops_json = serde_json::to_string(&t.tir_hops)?;
        let tags_json = serde_json::to_string(&t.anomaly_tags)?;
        let bypass_col: i64 = t.tir_bypass_candidates.map(|v| v as i64).unwrap_or(-1);
        let verify_col: i64 = match t.verify_cmd_passed {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "INSERT INTO turns (id, ts, session_id, model, prompt_preview, response_preview,
                prompt_tokens, completion_tokens, cached_prompt_tokens, cache_tracked, reasoning_tokens, decode_tok_s,
                tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved, outer_kv_tokens_saved,
                client_tool_calls, tir_bypass_candidates, verified_diff_applied, feedback, anomaly_tags, scope, exportable,
                outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed, user_corrected_next, turn_wall_ms,
                context_tokens, peak_prompt_tokens)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32)
             ON CONFLICT(id) DO UPDATE SET
                ts=excluded.ts, session_id=excluded.session_id, model=excluded.model,
                prompt_preview=excluded.prompt_preview, response_preview=excluded.response_preview,
                prompt_tokens=excluded.prompt_tokens, completion_tokens=excluded.completion_tokens,
                cached_prompt_tokens=excluded.cached_prompt_tokens, cache_tracked=excluded.cache_tracked,
                reasoning_tokens=excluded.reasoning_tokens, decode_tok_s=excluded.decode_tok_s,
                tir_hops=excluded.tir_hops, kv_rollbacks=excluded.kv_rollbacks,
                kv_tokens_reclaimed=excluded.kv_tokens_reclaimed, kv_folds=excluded.kv_folds,
                kv_tokens_saved=excluded.kv_tokens_saved,
                outer_kv_tokens_saved=excluded.outer_kv_tokens_saved,
                client_tool_calls=excluded.client_tool_calls,
                tir_bypass_candidates=excluded.tir_bypass_candidates,
                verified_diff_applied=excluded.verified_diff_applied,
                feedback=COALESCE(excluded.feedback, turns.feedback),
                anomaly_tags=excluded.anomaly_tags,
                scope=excluded.scope,
                exportable=excluded.exportable,
                outcome_status=CASE WHEN turns.user_corrected_next = 1 THEN 'corrected' ELSE excluded.outcome_status END,
                tool_error_count=excluded.tool_error_count,
                tool_recovery_count=excluded.tool_recovery_count,
                verify_cmd_passed=excluded.verify_cmd_passed,
                user_corrected_next=MAX(turns.user_corrected_next, excluded.user_corrected_next),
                turn_wall_ms=excluded.turn_wall_ms,
                context_tokens=excluded.context_tokens,
                peak_prompt_tokens=excluded.peak_prompt_tokens",
        )?;
        stmt.execute(params![
            t.id,
            t.ts,
            t.session_id,
            t.model,
            t.prompt_preview,
            t.response_preview,
            t.prompt_tokens as i64,
            t.completion_tokens as i64,
            t.cached_prompt_tokens as i64,
            t.reasoning_tokens as i64,
            if t.decode_tok_s.is_finite() {
                t.decode_tok_s
            } else {
                0.0
            },
            hops_json,
            t.kv_rollbacks as i64,
            t.kv_tokens_reclaimed as i64,
            t.kv_folds as i64,
            t.kv_tokens_saved as i64,
            t.outer_kv_tokens_saved as i64,
            t.client_tool_calls as i64,
            bypass_col,
            t.verified_diff_applied as i64,
            t.user_feedback,
            tags_json,
            scope,
            exportable as i64,
            t.outcome_status,
            t.tool_error_count as i64,
            t.tool_recovery_count as i64,
            verify_col,
            t.user_corrected_next as i64,
            t.turn_wall_ms as i64,
            t.context_tokens as i64,
            t.peak_prompt_tokens as i64
        ])?;
        Ok(())
    }

    /// Retroactively mark the latest turn in `session_id` as corrected by the user's next turn.
    pub fn mark_previous_turn_corrected(&self, session_id: &str) -> Result<Option<String>> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<String> = tx
            .query_row(
                "SELECT id FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT 1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = row {
            tx.execute(
                "UPDATE turns SET user_corrected_next = 1, outcome_status = 'corrected' WHERE id = ?1",
                params![id],
            )?;
            tx.commit()?;
            Ok(Some(id))
        } else {
            tx.commit()?;
            Ok(None)
        }
    }

    /// Record feedback inferred from the user's next message on the latest turn of a session.
    ///
    /// It never replaces feedback that is already there, so a rating the user gave by hand
    /// always wins. Returns the turn id when a row was updated.
    pub fn set_latest_feedback_if_unset(
        &self,
        session_id: &str,
        feedback: &str,
    ) -> Result<Option<String>> {
        let fb = match feedback.trim() {
            "good" => "good",
            "bad" => "bad",
            other => anyhow::bail!("invalid feedback value '{other}'; expected 'good' or 'bad'"),
        };
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT id, feedback FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT 1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let updated = match row {
            Some((id, existing)) if existing.as_deref().unwrap_or("").trim().is_empty() => {
                tx.execute(
                    "UPDATE turns SET feedback = ?1 WHERE id = ?2",
                    params![fb, id],
                )?;
                Some(id)
            }
            _ => None,
        };
        tx.commit()?;
        Ok(updated)
    }

    pub fn set_feedback(&self, trace_id: &str, feedback: &str) -> Result<bool> {
        let fb = match feedback.trim() {
            "good" => "good",
            "bad" => "bad",
            other => anyhow::bail!("invalid feedback value '{other}'; expected 'good' or 'bad'"),
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let n = conn.execute(
            "UPDATE turns SET feedback = ?1 WHERE id = ?2",
            params![fb, trace_id],
        )?;
        Ok(n > 0)
    }

    pub fn set_latest_feedback(&self, session_id: &str, feedback: &str) -> Result<Option<String>> {
        let fb = match feedback.trim() {
            "good" => "good",
            "bad" => "bad",
            other => anyhow::bail!("invalid feedback value '{other}'; expected 'good' or 'bad'"),
        };
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<String> = tx
            .query_row(
                "SELECT id FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT 1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = row {
            tx.execute(
                "UPDATE turns SET feedback = ?1 WHERE id = ?2",
                params![fb, id],
            )?;
            tx.commit()?;
            Ok(Some(id))
        } else {
            tx.commit()?;
            Ok(None)
        }
    }

    fn load_traces_with_cache_flag(&self, limit: usize) -> Result<Vec<(TurnTrace, bool)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                    completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                    tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                    client_tool_calls, verified_diff_applied, feedback, anomaly_tags, cache_tracked,
                    outer_kv_tokens_saved, tir_bypass_candidates,
                    outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                    user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
             FROM turns ORDER BY ts DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let hops_raw: String = r.get(11)?;
            let hops: Vec<TirHopRecord> = serde_json::from_str(&hops_raw).unwrap_or_default();
            let verified: i64 = r.get(17)?;
            let tags_raw: String = r
                .get::<_, Option<String>>(19)?
                .unwrap_or_else(|| "[]".to_string());
            let cache_tracked: bool = r.get::<_, i64>(20).unwrap_or(0) != 0;
            let outer_kv_tokens_saved = r.get::<_, i64>(21).unwrap_or(0).max(0) as u64;
            let raw_bypass: i64 = r.get::<_, i64>(22).unwrap_or(-1);
            let tir_bypass_candidates = (raw_bypass >= 0).then_some(raw_bypass as u32);
            let outcome_status: String = r
                .get::<_, Option<String>>(23)
                .unwrap_or(None)
                .unwrap_or_default();
            let tool_error_count = r.get::<_, i64>(24).unwrap_or(0).max(0) as u32;
            let tool_recovery_count = r.get::<_, i64>(25).unwrap_or(0).max(0) as u32;
            let raw_verify: i64 = r.get::<_, i64>(26).unwrap_or(-1);
            let verify_cmd_passed = match raw_verify {
                1 => Some(true),
                0 => Some(false),
                _ => None,
            };
            let user_corrected_next = r.get::<_, i64>(27).unwrap_or(0) != 0;
            let turn_wall_ms = r.get::<_, i64>(28).unwrap_or(0).max(0) as u64;
            let context_tokens = r.get::<_, i64>(29).unwrap_or(0).max(0) as u64;
            let peak_prompt_tokens = r.get::<_, i64>(30).unwrap_or(0).max(0) as u64;
            let mut anomaly_tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            let mut trace = TurnTrace {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                model: r.get(3)?,
                prompt_preview: r.get(4)?,
                response_preview: r.get(5)?,
                prompt_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                completion_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                context_tokens,
                peak_prompt_tokens,
                cached_prompt_tokens: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                decode_tok_s: r.get(10)?,
                tir_hops: hops,
                kv_rollbacks: r.get::<_, i64>(12)?.max(0) as u32,
                kv_tokens_reclaimed: r.get::<_, i64>(13)?.max(0) as u64,
                kv_folds: r.get::<_, i64>(14)?.max(0) as u32,
                kv_tokens_saved: r.get::<_, i64>(15)?.max(0) as u64,
                outer_kv_tokens_saved,
                client_tool_calls: r.get::<_, i64>(16)?.max(0) as u32,
                tir_bypass_candidates,
                verified_diff_applied: verified != 0,
                user_feedback: r.get(18)?,
                anomaly_tags: Vec::new(),
                outcome_status,
                tool_error_count,
                tool_recovery_count,
                verify_cmd_passed,
                user_corrected_next,
                turn_wall_ms,
            };
            if anomaly_tags.is_empty() {
                anomaly_tags = classify_anomalies(&trace);
            }
            trace.anomaly_tags = anomaly_tags;
            Ok((trace, cache_tracked))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn load_traces(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        Ok(self
            .load_traces_with_cache_flag(limit)?
            .into_iter()
            .map(|(t, _)| t)
            .collect())
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        self.load_traces(limit)
    }

    /// Return up to `limit` turns for a session (exact `session_id`, or prefix match if no
    /// exact rows exist and `session_id` has >= 6 chars), ordered chronologically (oldest first).
    pub fn session_turns(&self, session_id: &str, limit: usize) -> Result<Vec<TurnTrace>> {
        let sid = session_id.trim();
        if sid.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<TurnTrace> {
            let hops_raw: String = r.get(11)?;
            let hops: Vec<TirHopRecord> = serde_json::from_str(&hops_raw).unwrap_or_default();
            let verified: i64 = r.get(17)?;
            let tags_raw: String = r
                .get::<_, Option<String>>(19)?
                .unwrap_or_else(|| "[]".to_string());
            let outer_kv_tokens_saved = r.get::<_, i64>(20).unwrap_or(0).max(0) as u64;
            let raw_bypass: i64 = r.get::<_, i64>(21).unwrap_or(-1);
            let tir_bypass_candidates = (raw_bypass >= 0).then_some(raw_bypass as u32);
            let outcome_status: String = r
                .get::<_, Option<String>>(22)
                .unwrap_or(None)
                .unwrap_or_default();
            let tool_error_count = r.get::<_, i64>(23).unwrap_or(0).max(0) as u32;
            let tool_recovery_count = r.get::<_, i64>(24).unwrap_or(0).max(0) as u32;
            let raw_verify: i64 = r.get::<_, i64>(25).unwrap_or(-1);
            let verify_cmd_passed = match raw_verify {
                1 => Some(true),
                0 => Some(false),
                _ => None,
            };
            let user_corrected_next = r.get::<_, i64>(26).unwrap_or(0) != 0;
            let turn_wall_ms = r.get::<_, i64>(27).unwrap_or(0).max(0) as u64;
            let context_tokens = r.get::<_, i64>(28).unwrap_or(0).max(0) as u64;
            let peak_prompt_tokens = r.get::<_, i64>(29).unwrap_or(0).max(0) as u64;
            let mut anomaly_tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            let mut trace = TurnTrace {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                model: r.get(3)?,
                prompt_preview: r.get(4)?,
                response_preview: r.get(5)?,
                prompt_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                completion_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                context_tokens,
                peak_prompt_tokens,
                cached_prompt_tokens: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                decode_tok_s: r.get(10)?,
                tir_hops: hops,
                kv_rollbacks: r.get::<_, i64>(12)?.max(0) as u32,
                kv_tokens_reclaimed: r.get::<_, i64>(13)?.max(0) as u64,
                kv_folds: r.get::<_, i64>(14)?.max(0) as u32,
                kv_tokens_saved: r.get::<_, i64>(15)?.max(0) as u64,
                outer_kv_tokens_saved,
                client_tool_calls: r.get::<_, i64>(16)?.max(0) as u32,
                tir_bypass_candidates,
                verified_diff_applied: verified != 0,
                user_feedback: r.get(18)?,
                anomaly_tags: Vec::new(),
                outcome_status,
                tool_error_count,
                tool_recovery_count,
                verify_cmd_passed,
                user_corrected_next,
                turn_wall_ms,
            };
            if anomaly_tags.is_empty() {
                anomaly_tags = classify_anomalies(&trace);
            }
            trace.anomaly_tags = anomaly_tags;
            Ok(trace)
        };

        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                    completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                    tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                    client_tool_calls, verified_diff_applied, feedback, anomaly_tags,
                    outer_kv_tokens_saved, tir_bypass_candidates,
                    outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                    user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
             FROM turns WHERE session_id = ?1 ORDER BY ts DESC, rowid DESC LIMIT ?2",
        )?;
        let mut out: Vec<TurnTrace> = stmt
            .query_map(params![sid, limit as i64], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        if out.is_empty() && sid.len() >= 6 {
            let like_pat = format!("{}%", escape_like_literal(sid));
            let mut p_stmt = conn.prepare_cached(
                "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                        completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                        tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                        client_tool_calls, verified_diff_applied, feedback, anomaly_tags,
                        outer_kv_tokens_saved, tir_bypass_candidates,
                        outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                        user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
                 FROM turns WHERE session_id LIKE ?1 ESCAPE '\\' ORDER BY ts DESC, rowid DESC LIMIT ?2",
            )?;
            out = p_stmt
                .query_map(params![like_pat, limit as i64], map_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        }

        out.reverse();
        Ok(out)
    }

    pub fn scorecard(&self, last_n: usize) -> Result<RsiScorecard> {
        let traces = self.load_traces_with_cache_flag(last_n)?;
        let mut sc = RsiScorecard {
            total_turns: traces.len(),
            ..Default::default()
        };
        let mut tools: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut anomaly_map: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut tools_per_turn: Vec<usize> = Vec::new();
        let mut decodes: Vec<f64> = Vec::new();
        let mut tracked_prompt_tokens = 0u64;
        let mut kv_savings_prompt_tokens = 0u64;
        let mut tir_cohort_ok_hops = 0usize;
        let mut tir_cohort_client_tools = 0usize;
        for (t, cache_tracked) in &traces {
            sc.total_tir_hops += t.tir_hops.len();
            let non_tir = is_non_tir_model(&t.model);
            for h in &t.tir_hops {
                if h.ok {
                    sc.tir_ok_hops += 1;
                    if !non_tir {
                        tir_cohort_ok_hops += 1;
                    }
                } else {
                    sc.tir_err_hops += 1;
                }
                *tools.entry(h.tool.clone()).or_insert(0) += 1;
            }
            if !non_tir {
                tir_cohort_client_tools =
                    tir_cohort_client_tools.saturating_add(t.client_tool_calls as usize);
            }
            sc.total_kv_rollbacks = sc.total_kv_rollbacks.saturating_add(t.kv_rollbacks as u64);
            sc.total_kv_tokens_reclaimed = sc
                .total_kv_tokens_reclaimed
                .saturating_add(t.kv_tokens_reclaimed);
            sc.total_kv_folds = sc.total_kv_folds.saturating_add(t.kv_folds as u64);
            // Bound per-turn KV fold savings to prompt + completion tokens so a single
            // corrupt/overflowed historical row cannot blow up the cohort metric (>100%).
            let per_turn_cap = t.prompt_tokens.saturating_add(t.completion_tokens);
            let bounded_kv_saved = if per_turn_cap > 0 {
                t.kv_tokens_saved.min(per_turn_cap)
            } else {
                0
            };
            sc.total_kv_tokens_saved = sc.total_kv_tokens_saved.saturating_add(bounded_kv_saved);
            sc.total_outer_kv_tokens_saved = sc
                .total_outer_kv_tokens_saved
                .saturating_add(t.outer_kv_tokens_saved);
            if t.prompt_tokens > 0 {
                kv_savings_prompt_tokens = kv_savings_prompt_tokens.saturating_add(t.prompt_tokens);
            }
            sc.verified_diffs_applied += t.verified_diff_applied as usize;
            if *cache_tracked && t.prompt_tokens > 0 {
                tracked_prompt_tokens = tracked_prompt_tokens.saturating_add(t.prompt_tokens);
                // Clamp per-turn cached tokens to prompt_tokens so one misreported provider row
                // cannot inflate the entire cohort's hit rate.
                let bounded_cached = t.cached_prompt_tokens.min(t.prompt_tokens);
                sc.total_cached_prompt_tokens =
                    sc.total_cached_prompt_tokens.saturating_add(bounded_cached);
            }
            if !t.anomaly_tags.is_empty() {
                sc.anomalous_turns += 1;
                for tag in &t.anomaly_tags {
                    *anomaly_map.entry(tag.clone()).or_insert(0) += 1;
                }
            }
            match t.user_feedback.as_deref() {
                Some("good") => sc.feedback_good += 1,
                Some("bad") => sc.feedback_bad += 1,
                _ => {}
            }
            if t.user_corrected_next || t.outcome_status == "corrected" {
                sc.outcome_corrected += 1;
            } else {
                match t.outcome_status.as_str() {
                    "success" => sc.outcome_success += 1,
                    "recovered" => sc.outcome_recovered += 1,
                    "failed" => sc.outcome_failed += 1,
                    _ => {}
                }
            }
            tools_per_turn.push(t.client_tool_calls as usize);
            if t.decode_tok_s.is_finite() && t.decode_tok_s > 0.0 {
                decodes.push(t.decode_tok_s);
            }
        }
        if !traces.is_empty() {
            let total_client_tools: usize = tools_per_turn.iter().sum();
            sc.mean_client_tools_per_turn = total_client_tools as f64 / traces.len() as f64;
            let tir_ops = tir_cohort_ok_hops.saturating_add(tir_cohort_client_tools);
            sc.tir_efficiency_pct = if tir_ops == 0 {
                0.0
            } else {
                tir_cohort_ok_hops as f64 / tir_ops as f64 * 100.0
            };
            sc.kv_tokens_saved_per_tir_hop = if sc.total_tir_hops == 0 {
                0.0
            } else {
                sc.total_kv_tokens_saved as f64 / sc.total_tir_hops as f64
            };
            let kv_denom = kv_savings_prompt_tokens.saturating_add(sc.total_kv_tokens_saved);
            sc.kv_savings_pct = if kv_denom == 0 {
                0.0
            } else {
                (sc.total_kv_tokens_saved as f64 / kv_denom as f64 * 100.0).min(100.0)
            };
            sc.kv_cache_hit_pct = if tracked_prompt_tokens == 0 {
                0.0
            } else {
                (sc.total_cached_prompt_tokens as f64 / tracked_prompt_tokens as f64 * 100.0)
                    .min(100.0)
            };
            let bursts = tools_per_turn.iter().filter(|&&n| n >= 5).count();
            sc.pct_bursts_5plus = bursts as f64 / traces.len() as f64 * 100.0;
            tools_per_turn.sort_unstable();
            let idx = ((0.9 * tools_per_turn.len() as f64).ceil() as usize).saturating_sub(1);
            sc.p90_client_tools_per_turn = tools_per_turn[idx.min(tools_per_turn.len() - 1)];
            if !decodes.is_empty() {
                decodes.sort_by(f64::total_cmp);
                let mid = decodes.len() / 2;
                sc.median_decode_tok_s = if decodes.len() % 2 == 1 {
                    decodes[mid]
                } else {
                    (decodes[mid - 1] + decodes[mid]) * 0.5
                };
            }
        }
        let mut top: Vec<(String, usize)> = tools.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sc.top_tir_tools = top.into_iter().take(5).collect();
        let mut anom: Vec<(String, usize)> = anomaly_map.into_iter().collect();
        anom.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sc.anomaly_counts = anom;
        Ok(sc)
    }

    /// Load prioritized exportable traces (shared by compact and full-trajectory exporters).
    pub(crate) fn load_exportable_traces(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, prompt_tokens,
                    completion_tokens, cached_prompt_tokens, reasoning_tokens, decode_tok_s,
                    tir_hops, kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                    client_tool_calls, verified_diff_applied, feedback, anomaly_tags,
                    outer_kv_tokens_saved, tir_bypass_candidates,
                    outcome_status, tool_error_count, tool_recovery_count, verify_cmd_passed,
                    user_corrected_next, turn_wall_ms, context_tokens, peak_prompt_tokens
             FROM turns
             WHERE exportable = 1
               AND lower(scope) NOT IN ('accounting', 'personal')
             ORDER BY
                (CASE WHEN feedback = 'bad' THEN 5 ELSE 0 END)
                + (CASE WHEN user_corrected_next = 1 OR outcome_status = 'corrected' THEN 4 ELSE 0 END)
                + (CASE WHEN outcome_status = 'failed' THEN 3 ELSE 0 END)
                + (CASE WHEN anomaly_tags IS NOT NULL AND anomaly_tags != '[]' AND anomaly_tags != '' THEN 2 ELSE 0 END)
                + (CASE WHEN verified_diff_applied = 1 OR feedback = 'good' THEN 1 ELSE 0 END) DESC,
                ts DESC,
                rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let hops_raw: String = r.get(11)?;
            let hops: Vec<TirHopRecord> = serde_json::from_str(&hops_raw).unwrap_or_default();
            let verified: i64 = r.get(17)?;
            let tags_raw: String = r
                .get::<_, Option<String>>(19)?
                .unwrap_or_else(|| "[]".to_string());
            let anomaly_tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            let outer_kv_tokens_saved = r.get::<_, i64>(20).unwrap_or(0).max(0) as u64;
            let raw_bypass: i64 = r.get::<_, i64>(21).unwrap_or(-1);
            let tir_bypass_candidates = (raw_bypass >= 0).then_some(raw_bypass as u32);
            let outcome_status: String = r
                .get::<_, Option<String>>(22)
                .unwrap_or(None)
                .unwrap_or_default();
            let tool_error_count = r.get::<_, i64>(23).unwrap_or(0).max(0) as u32;
            let tool_recovery_count = r.get::<_, i64>(24).unwrap_or(0).max(0) as u32;
            let raw_verify: i64 = r.get::<_, i64>(25).unwrap_or(-1);
            let verify_cmd_passed = match raw_verify {
                1 => Some(true),
                0 => Some(false),
                _ => None,
            };
            let user_corrected_next = r.get::<_, i64>(26).unwrap_or(0) != 0;
            let turn_wall_ms = r.get::<_, i64>(27).unwrap_or(0).max(0) as u64;
            let context_tokens = r.get::<_, i64>(28).unwrap_or(0).max(0) as u64;
            let peak_prompt_tokens = r.get::<_, i64>(29).unwrap_or(0).max(0) as u64;
            Ok(TurnTrace {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                model: r.get(3)?,
                prompt_preview: r.get(4)?,
                response_preview: r.get(5)?,
                prompt_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                completion_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                context_tokens,
                peak_prompt_tokens,
                cached_prompt_tokens: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                decode_tok_s: r.get(10)?,
                tir_hops: hops,
                kv_rollbacks: r.get::<_, i64>(12)?.max(0) as u32,
                kv_tokens_reclaimed: r.get::<_, i64>(13)?.max(0) as u64,
                kv_folds: r.get::<_, i64>(14)?.max(0) as u32,
                kv_tokens_saved: r.get::<_, i64>(15)?.max(0) as u64,
                outer_kv_tokens_saved,
                client_tool_calls: r.get::<_, i64>(16)?.max(0) as u32,
                tir_bypass_candidates,
                verified_diff_applied: verified != 0,
                user_feedback: r.get(18)?,
                anomaly_tags,
                outcome_status,
                tool_error_count,
                tool_recovery_count,
                verify_cmd_passed,
                user_corrected_next,
                turn_wall_ms,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Export exportable traces to JSONL, computing priority in SQL BEFORE `LIMIT` so older
    /// negative-feedback, corrected, failed, and anomalous turns are never truncated away.
    /// Every trace is re-scrubbed through `redactor` at export time so legacy rows recorded
    /// before a secret was registered can never leak into exported datasets.
    pub fn export_jsonl(
        &self,
        out_path: impl AsRef<Path>,
        limit: usize,
        redactor: &modesty_secrets::SecretRedactor,
    ) -> Result<usize> {
        let traces = self.load_exportable_traces(limit)?;
        use std::io::{BufWriter, Write};
        let out_ref = out_path.as_ref();
        let parent = out_ref
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base = out_ref
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("rsi.jsonl");
        static EXPORT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = EXPORT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{base}.{}.{seq}.tmp", std::process::id()));
        let file = std::fs::File::create(&tmp_path)?;
        let mut writer = BufWriter::new(file);
        for t in &traces {
            let scrubbed = scrub_trace(t, redactor);
            let serialized = serde_json::to_string(&scrubbed)?;
            let final_line = redactor.scrub_cow(&serialized);
            writer.write_all(final_line.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        let file = writer.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, out_ref)?;
        Ok(traces.len())
    }

    /// Export full zero-PII trajectories by joining prioritized exportable `rsi.db` traces
    /// against `sessions.db` (read-only). Enforces scope isolation (`accounting`/`personal`
    /// never exported) and scrubs every message, reasoning trace, and tool call payload.
    pub fn export_full_trajectories_jsonl(
        &self,
        sessions_db_path: impl AsRef<Path>,
        out_path: impl AsRef<Path>,
        limit: usize,
        redactor: &modesty_secrets::SecretRedactor,
    ) -> Result<(usize, usize)> {
        let traces = self.load_exportable_traces(limit)?;
        let sessions_path = sessions_db_path.as_ref();
        let sess_conn = if sessions_path.exists() {
            Connection::open_with_flags(
                sessions_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()
        } else {
            None
        };

        // Cache per-session privacy check and chronologically ordered messages to avoid repeated queries.
        let mut session_allowed: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        let mut session_msgs: std::collections::HashMap<String, Vec<ExportedMessage>> =
            std::collections::HashMap::new();

        let mut records: Vec<FullTrajectoryRecord> = Vec::with_capacity(traces.len());
        let mut full_count = 0usize;

        for trace in traces {
            let sid = trace.session_id.clone();
            let allowed = *session_allowed.entry(sid.clone()).or_insert_with(|| {
                let Some(ref sc) = sess_conn else {
                    return true;
                };
                let scope_opt: Option<String> = sc
                    .query_row(
                        "SELECT scope FROM sessions WHERE id = ?1",
                        params![&sid],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .flatten();
                !matches!(
                    scope_opt
                        .as_deref()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_deref(),
                    Some("accounting") | Some("personal")
                )
            });
            if !allowed {
                continue;
            }

            let mut turn_messages: Vec<ExportedMessage> = Vec::new();
            if let Some(ref sc) = sess_conn {
                let all_msgs = session_msgs.entry(sid.clone()).or_insert_with(|| {
                    let mut out = Vec::new();
                    if let Ok(mut stmt) = sc.prepare(
                        "SELECT role, content, reasoning_content, name, tool_call_id, tool_calls, created_at
                         FROM messages
                         WHERE session_id = ?1
                         ORDER BY id ASC",
                    ) {
                        if let Ok(rows) = stmt.query_map(params![&sid], |r| {
                            Ok(ExportedMessage {
                                role: r.get::<_, String>(0)?,
                                content: r.get::<_, String>(1).unwrap_or_default(),
                                reasoning_content: r.get::<_, Option<String>>(2).unwrap_or(None),
                                name: r.get::<_, Option<String>>(3).unwrap_or(None),
                                tool_call_id: r.get::<_, Option<String>>(4).unwrap_or(None),
                                tool_calls: r.get::<_, Option<String>>(5).unwrap_or(None),
                                created_at: r.get::<_, Option<String>>(6).unwrap_or(None),
                            })
                        }) {
                            for row in rows.flatten() {
                                out.push(row);
                            }
                        }
                    }
                    out
                });

                // Extract the slice of messages up to this turn's timestamp (bounded to last 24 msgs
                // ending at the assistant reply closest to `trace.ts`, starting from the triggering user turn).
                let cutoff_idx = all_msgs
                    .iter()
                    .rposition(|m| {
                        m.created_at
                            .as_deref()
                            .map(|c| c <= trace.ts.as_str())
                            .unwrap_or(true)
                    })
                    .map(|idx| idx + 1)
                    .unwrap_or(all_msgs.len());
                let slice = &all_msgs[..cutoff_idx];
                if !slice.is_empty() {
                    let prompt_prefix: String = trace.prompt_preview.chars().take(60).collect();
                    // Prefer matching the exact triggering user message; otherwise last user message.
                    let start_idx = slice
                        .iter()
                        .rposition(|m| {
                            m.role == "user"
                                && !prompt_prefix.is_empty()
                                && scrub_pii_and_secrets(&m.content, redactor)
                                    .starts_with(&prompt_prefix)
                        })
                        .or_else(|| slice.iter().rposition(|m| m.role == "user"))
                        .unwrap_or_else(|| slice.len().saturating_sub(12));
                    let bounded_start = start_idx.max(slice.len().saturating_sub(32));
                    for m in &slice[bounded_start..] {
                        let content = scrub_pii_and_secrets(&m.content, redactor);
                        let reasoning = m
                            .reasoning_content
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| scrub_pii_and_secrets(s, redactor));
                        let tool_calls = m
                            .tool_calls
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| scrub_pii_and_secrets(s, redactor));
                        // Cap extreme tool outputs to 16 KB so a single massive file dump doesn't bloat JSONL.
                        let clipped_content = if content.len() > 16_384 {
                            let mut end = 16_384;
                            while !content.is_char_boundary(end) && end > 0 {
                                end -= 1;
                            }
                            format!("{}...[truncated]", &content[..end])
                        } else {
                            content
                        };
                        turn_messages.push(ExportedMessage {
                            role: m.role.clone(),
                            content: clipped_content,
                            reasoning_content: reasoning,
                            name: m.name.clone(),
                            tool_call_id: m.tool_call_id.clone(),
                            tool_calls,
                            created_at: m.created_at.clone(),
                        });
                    }
                }
            }

            let has_full = turn_messages.iter().any(|m| m.role == "user")
                && turn_messages.iter().any(|m| m.role == "assistant");
            if has_full {
                full_count += 1;
            }
            records.push(FullTrajectoryRecord {
                trace: scrub_trace(&trace, redactor),
                has_full_trajectory: has_full,
                messages: turn_messages,
            });
        }

        use std::io::{BufWriter, Write};
        let out_ref = out_path.as_ref();
        let parent = out_ref
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base = out_ref
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("rsi-full.jsonl");
        static FULL_EXPORT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = FULL_EXPORT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{base}.{}.{seq}.tmp", std::process::id()));
        let file = std::fs::File::create(&tmp_path)?;
        let mut writer = BufWriter::new(file);
        for rec in &records {
            serde_json::to_writer(&mut writer, rec)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        let file = writer.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, out_ref)?;
        Ok((records.len(), full_count))
    }

    /// When the newest turn was recorded, or `None` if there is none.
    pub fn last_recorded_at(&self) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn.query_row("SELECT MAX(ts) FROM turns", [], |r| r.get(0))?)
    }

    /// What to tell the owner when recording is off here although it was on before.
    ///
    /// Recording is opt-in, so an update can stop it on a machine whose config never named
    /// it. Everything else keeps working, which makes that easy to miss for weeks.
    pub fn recording_stopped_note(&self, rsi_enabled: bool) -> Option<String> {
        if rsi_enabled {
            return None;
        }
        let last = self.last_recorded_at().ok().flatten()?;
        let day = last.get(..10).unwrap_or(&last);
        Some(format!(
            "Turn recording is off, and the last recorded turn is from {day}. \
             To record again, set `rsi_enabled = true` in config.toml and restart Modesty."
        ))
    }

    pub fn format_scorecard(sc: &RsiScorecard) -> String {
        format_scorecard(sc)
    }

    pub fn run_train(cfg: &RsiTrainConfig, dry_run: bool) -> Result<RsiTrainResult> {
        run_train(cfg, dry_run)
    }

    pub fn upsert_episodic_reflex(
        &self,
        input: &EpisodicReflexUpsert,
        redactor: &modesty_secrets::SecretRedactor,
    ) -> Result<EpisodicReflex> {
        let scope = normalize_reflex_scope(&input.scope);
        let tool_name = clip_reflex_field(
            &scrub_pii_and_secrets(&input.tool_name, redactor).to_ascii_lowercase(),
            64,
        );
        let repo_key = clip_reflex_field(&scrub_pii_and_secrets(&input.repo_key, redactor), 120);
        let signal = clip_reflex_field(
            &scrub_pii_and_secrets(&input.signal, redactor).to_ascii_lowercase(),
            64,
        );
        let error_signature = clip_reflex_field(
            &scrub_pii_and_secrets(&input.error_signature, redactor),
            180,
        );
        let hint_text = clip_reflex_field(&scrub_pii_and_secrets(&input.hint_text, redactor), 280);
        if hint_text.is_empty() {
            anyhow::bail!("episodic reflex hint_text must not be empty");
        }
        let id = reflex_id(&scope, &tool_name, &repo_key, &error_signature);

        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now: String =
            conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
                r.get(0)
            })?;
        conn.execute(
            "INSERT INTO episodic_reflexes (
                id, created_at, updated_at, last_seen_at,
                scope, tool_name, repo_key, signal, error_signature, hint_text,
                hit_count, success_after_hint, suppressed
            )
            VALUES (?1, ?2, ?2, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, 0, 0)
            ON CONFLICT(scope, tool_name, repo_key, error_signature) DO UPDATE SET
                updated_at = excluded.updated_at,
                last_seen_at = excluded.last_seen_at,
                signal = excluded.signal,
                hint_text = excluded.hint_text,
                hit_count = episodic_reflexes.hit_count + 1,
                suppressed = CASE
                    WHEN episodic_reflexes.suppressed = 1 THEN 1
                    WHEN (episodic_reflexes.hit_count + 1) >= 5
                         AND episodic_reflexes.success_after_hint = 0 THEN 1
                    ELSE 0
                END",
            params![
                id,
                now,
                scope,
                tool_name,
                repo_key,
                signal,
                error_signature,
                hint_text
            ],
        )?;
        let row = conn.query_row(
            "SELECT id, created_at, updated_at, last_seen_at, scope, tool_name, repo_key,
                    signal, error_signature, hint_text, hit_count, success_after_hint, suppressed
             FROM episodic_reflexes
             WHERE scope = ?1 AND tool_name = ?2 AND repo_key = ?3 AND error_signature = ?4",
            params![scope, tool_name, repo_key, error_signature],
            map_reflex_row,
        )?;
        Ok(row)
    }

    pub fn query_episodic_reflexes(
        &self,
        scope: &str,
        no_rsi_export: bool,
        tool_name: Option<&str>,
        repo_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<EpisodicReflex>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let scope_norm = normalize_reflex_scope(scope);
        let private = no_rsi_export || is_private_reflex_scope(&scope_norm);
        let tn = tool_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let rk = repo_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if tn.is_none() && rk.is_none() {
            return Ok(Vec::new());
        }
        let scope_clause = if private {
            "scope = ?1"
        } else if scope_norm == "default" {
            "scope IN ('default', '')"
        } else {
            "(scope = ?1 OR scope = 'default')"
        };
        let rk_order = rk.clone().unwrap_or_default();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let out = match (tn, rk) {
            (Some(t), Some(r)) => {
                let sql = format!(
                    "SELECT id, created_at, updated_at, last_seen_at, scope, tool_name, repo_key,
                            signal, error_signature, hint_text, hit_count, success_after_hint, suppressed
                     FROM episodic_reflexes
                     WHERE suppressed = 0
                       AND {scope_clause}
                       AND tool_name = ?2
                       AND (repo_key = ?3 OR repo_key = '')
                     ORDER BY (CASE WHEN scope = ?1 THEN 1 ELSE 0 END) DESC,
                              (CASE WHEN repo_key = ?4 THEN 1 ELSE 0 END) DESC,
                              success_after_hint DESC,
                              last_seen_at DESC,
                              rowid DESC
                     LIMIT ?5"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(
                    params![scope_norm, t, r, rk_order, limit as i64],
                    map_reflex_row,
                )?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            (Some(t), None) => {
                let sql = format!(
                    "SELECT id, created_at, updated_at, last_seen_at, scope, tool_name, repo_key,
                            signal, error_signature, hint_text, hit_count, success_after_hint, suppressed
                     FROM episodic_reflexes
                     WHERE suppressed = 0
                       AND {scope_clause}
                       AND tool_name = ?2
                     ORDER BY (CASE WHEN scope = ?1 THEN 1 ELSE 0 END) DESC,
                              success_after_hint DESC,
                              last_seen_at DESC,
                              rowid DESC
                     LIMIT ?3"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![scope_norm, t, limit as i64], map_reflex_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            (None, Some(r)) => {
                let sql = format!(
                    "SELECT id, created_at, updated_at, last_seen_at, scope, tool_name, repo_key,
                            signal, error_signature, hint_text, hit_count, success_after_hint, suppressed
                     FROM episodic_reflexes
                     WHERE suppressed = 0
                       AND {scope_clause}
                       AND repo_key = ?2
                     ORDER BY (CASE WHEN scope = ?1 THEN 1 ELSE 0 END) DESC,
                              success_after_hint DESC,
                              last_seen_at DESC,
                              rowid DESC
                     LIMIT ?3"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![scope_norm, r, limit as i64], map_reflex_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            (None, None) => Vec::new(),
        };
        Ok(out)
    }

    pub fn record_reflex_outcome(
        &self,
        reflex_id: &str,
        succeeded: bool,
    ) -> Result<Option<EpisodicReflex>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now: String =
            conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
                r.get(0)
            })?;
        let changed = if succeeded {
            conn.execute(
                "UPDATE episodic_reflexes
                 SET updated_at = ?2,
                     hit_count = hit_count + 1,
                     success_after_hint = success_after_hint + 1,
                     suppressed = 0
                 WHERE id = ?1",
                params![reflex_id, now],
            )?
        } else {
            conn.execute(
                "UPDATE episodic_reflexes
                 SET updated_at = ?2,
                     hit_count = hit_count + 1,
                     suppressed = CASE
                         WHEN (hit_count + 1) >= 5 AND success_after_hint = 0 THEN 1
                         ELSE suppressed
                     END
                 WHERE id = ?1",
                params![reflex_id, now],
            )?
        };
        if changed == 0 {
            return Ok(None);
        }
        conn.query_row(
            "SELECT id, created_at, updated_at, last_seen_at, scope, tool_name, repo_key,
                    signal, error_signature, hint_text, hit_count, success_after_hint, suppressed
             FROM episodic_reflexes WHERE id = ?1",
            params![reflex_id],
            map_reflex_row,
        )
        .optional()
        .map_err(Into::into)
    }
}

fn normalize_reflex_scope(scope: &str) -> String {
    let norm = scope.trim().to_ascii_lowercase();
    if norm.is_empty() {
        "default".to_string()
    } else {
        norm
    }
}

fn is_private_reflex_scope(scope: &str) -> bool {
    matches!(
        scope.trim().to_ascii_lowercase().as_str(),
        "accounting" | "personal"
    )
}

fn clip_reflex_field(s: &str, max_chars: usize) -> String {
    s.trim().chars().take(max_chars).collect()
}

fn reflex_id(scope: &str, tool_name: &str, repo_key: &str, error_signature: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for part in [scope, tool_name, repo_key, error_signature] {
        for &b in part.as_bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("rfx_{hash:016x}")
}

fn map_reflex_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EpisodicReflex> {
    Ok(EpisodicReflex {
        id: r.get(0)?,
        created_at: r.get(1)?,
        updated_at: r.get(2)?,
        last_seen_at: r.get(3)?,
        scope: r.get(4)?,
        tool_name: r.get(5)?,
        repo_key: r.get(6)?,
        signal: r.get(7)?,
        error_signature: r.get(8)?,
        hint_text: r.get(9)?,
        hit_count: r.get::<_, i64>(10)?.max(0) as u32,
        success_after_hint: r.get::<_, i64>(11)?.max(0) as u32,
        suppressed: r.get::<_, i64>(12)? != 0,
    })
}
