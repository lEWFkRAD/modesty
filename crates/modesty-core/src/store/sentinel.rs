//! Sentinel cases persistence repository over [`SessionStore`].

use anyhow::Result;
use chrono::{Duration, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use modesty_effects::sha256_hex;

use crate::sentinel::{NewSentinelCase, SentinelCase};

use super::SessionStore;

/// Dismissal / approval feedback state for a sentinel rule class (`source:issue_hash`).
/// After `DISMISSAL_DEMOTE_THRESHOLD` consecutive dismissals without approvals within 30 days,
/// the rule is automatically demoted / muted to stop alert fatigue.
pub const DISMISSAL_DEMOTE_THRESHOLD: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SentinelSuppressionRule {
    pub rule_key: String,
    pub source: String,
    pub dismiss_count: u32,
    pub approve_count: u32,
    pub last_dismissed_at: Option<String>,
    pub last_approved_at: Option<String>,
    pub muted_until: Option<String>,
    pub auto_demoted: bool,
    pub updated_at: String,
}

pub fn sentinel_rule_key(source: &str, issue_hash: &str) -> String {
    format!(
        "{}:{}",
        source.trim().to_ascii_lowercase(),
        issue_hash.trim().to_ascii_lowercase()
    )
}

impl SessionStore {
    pub async fn upsert_sentinel_case(
        &self,
        input: NewSentinelCase,
    ) -> Result<(SentinelCase, bool)> {
        self.with_conn(move |conn| {
            let now = Utc::now();
            let now_str = now.to_rfc3339();
            let source = if input.source.trim().is_empty() {
                "code".to_string()
            } else {
                input.source.trim().to_ascii_lowercase()
            };
            let severity = input
                .severity
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("warn")
                .to_ascii_lowercase();
            let issue_hash = input
                .issue_hash
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    let basis = format!(
                        "{}|{}|{}",
                        source,
                        input.title.trim(),
                        input.repo_path.as_deref().unwrap_or("")
                    );
                    sha256_hex(basis.as_bytes())[..16].to_string()
                });

            // Deduplicate by issue_hash:
            // 1) If an open case already exists for this issue_hash, always update it in place
            //    (never spawn duplicate open rows every 15 minutes).
            // 2) For recently resolved/dismissed cases, honor a 15-minute cooldown before reopening.
            let existing: Option<SentinelCase> = conn
                .query_row(
                    "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, severity, status, created_at, updated_at, resolution_note
                     FROM sentinel_cases WHERE issue_hash = ?1 ORDER BY CASE WHEN status = 'open' THEN 0 ELSE 1 END, updated_at DESC LIMIT 1",
                    params![&issue_hash],
                    Self::row_to_sentinel_case,
                )
                .ok();

            if let Some(prev) = existing {
                let within_cooldown = chrono::DateTime::parse_from_rfc3339(&prev.updated_at)
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds() < 900)
                    .unwrap_or(false);
                if prev.status == "open" {
                    let next_summary = if input.summary.trim().is_empty() {
                        prev.summary.clone()
                    } else {
                        input.summary.clone()
                    };
                    let next_proof = if input.proof.trim().is_empty() {
                        prev.proof.clone()
                    } else {
                        input.proof.clone()
                    };
                    let next_diff = input.diff.or(prev.diff.clone());
                    conn.execute(
                        "UPDATE sentinel_cases SET summary = ?1, proof = ?2, diff = ?3, updated_at = ?4 WHERE id = ?5",
                        params![next_summary, next_proof, next_diff, now_str, prev.id],
                    )?;
                    let updated = conn.query_row(
                        "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, severity, status, created_at, updated_at, resolution_note
                         FROM sentinel_cases WHERE id = ?1",
                        params![prev.id],
                        Self::row_to_sentinel_case,
                    )?;
                    return Ok((updated, false));
                }
                if within_cooldown {
                    return Ok((prev, false));
                }
            }

            let case = SentinelCase {
                id: Uuid::new_v4().to_string(),
                issue_hash,
                source,
                title: input.title,
                summary: input.summary,
                proof: input.proof,
                repo_path: input.repo_path,
                diff: input.diff,
                severity,
                status: "open".to_string(),
                created_at: now_str.clone(),
                updated_at: now_str,
                resolution_note: None,
            };
            conn.execute(
                "INSERT INTO sentinel_cases (id, issue_hash, source, title, summary, proof, repo_path, diff, severity, status, created_at, updated_at, resolution_note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    case.id,
                    case.issue_hash,
                    case.source,
                    case.title,
                    case.summary,
                    case.proof,
                    case.repo_path,
                    case.diff,
                    case.severity,
                    case.status,
                    case.created_at,
                    case.updated_at,
                    case.resolution_note,
                ],
            )?;
            Ok((case, true))
        })
        .await
    }

    pub async fn list_sentinel_cases(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<SentinelCase>> {
        let status_filter = status_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        self.with_conn(move |conn| {
            let mut out = Vec::new();
            if let Some(status) = status_filter {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, severity, status, created_at, updated_at, resolution_note
                     FROM sentinel_cases WHERE status = ?1 ORDER BY updated_at DESC LIMIT 100",
                )?;
                let rows = stmt.query_map(params![status], Self::row_to_sentinel_case)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, severity, status, created_at, updated_at, resolution_note
                     FROM sentinel_cases ORDER BY CASE WHEN status = 'open' THEN 0 ELSE 1 END, updated_at DESC LIMIT 100",
                )?;
                let rows = stmt.query_map([], Self::row_to_sentinel_case)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_sentinel_case(&self, id: &str) -> Result<Option<SentinelCase>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let res = conn.query_row(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE id = ?1",
                params![id],
                Self::row_to_sentinel_case,
            );
            match res {
                Ok(c) => Ok(Some(c)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn update_sentinel_case_status(
        &self,
        id: &str,
        status: &str,
        resolution_note: Option<&str>,
    ) -> Result<Option<SentinelCase>> {
        let id = id.to_string();
        let status = status.to_string();
        let resolution_note = resolution_note.map(ToString::to_string);
        let now_str = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sentinel_cases SET status = ?1, resolution_note = ?2, updated_at = ?3 WHERE id = ?4",
                params![status, resolution_note, now_str, id],
            )?;
            if n == 0 {
                return Ok(None);
            }
            let updated = conn.query_row(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE id = ?1",
                params![id],
                Self::row_to_sentinel_case,
            )?;
            Ok(Some(updated))
        })
        .await
    }

    fn row_to_sentinel_case(r: &rusqlite::Row<'_>) -> rusqlite::Result<SentinelCase> {
        Ok(SentinelCase {
            id: r.get(0)?,
            issue_hash: r.get(1)?,
            source: r.get(2)?,
            title: r.get(3)?,
            summary: r.get(4)?,
            proof: r.get(5)?,
            repo_path: r.get(6)?,
            diff: r.get(7)?,
            severity: r.get(8)?,
            status: r.get(9)?,
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
            resolution_note: r.get(12)?,
        })
    }

    fn row_to_suppression(r: &rusqlite::Row<'_>) -> rusqlite::Result<SentinelSuppressionRule> {
        Ok(SentinelSuppressionRule {
            rule_key: r.get(0)?,
            source: r.get(1)?,
            dismiss_count: r.get::<_, i64>(2)?.max(0) as u32,
            approve_count: r.get::<_, i64>(3)?.max(0) as u32,
            last_dismissed_at: r.get(4)?,
            last_approved_at: r.get(5)?,
            muted_until: r.get(6)?,
            auto_demoted: r.get::<_, i64>(7)? != 0,
            updated_at: r.get(8)?,
        })
    }

    /// Record a human approval or dismissal for a sentinel case's rule class.
    /// After 3 dismissals with 0 approvals inside 30 days, sets `auto_demoted = true`
    /// and `muted_until = now + 30d` so noisy rules automatically step down.
    pub async fn record_sentinel_feedback(
        &self,
        source: &str,
        issue_hash: &str,
        approved: bool,
    ) -> Result<SentinelSuppressionRule> {
        let key = sentinel_rule_key(source, issue_hash);
        let src = source.trim().to_ascii_lowercase();
        self.with_conn(move |conn| {
            let now = Utc::now();
            let now_str = now.to_rfc3339();
            let existing: Option<SentinelSuppressionRule> = conn
                .query_row(
                    "SELECT rule_key, source, dismiss_count, approve_count, last_dismissed_at,
                            last_approved_at, muted_until, auto_demoted, updated_at
                     FROM sentinel_suppression WHERE rule_key = ?1",
                    params![&key],
                    Self::row_to_suppression,
                )
                .ok();

            let (mut dismiss_count, mut approve_count, mut last_dis, mut last_app) = match existing
            {
                Some(prev) => {
                    // Reset stale dismissal window older than 30 days.
                    let stale_dismiss = prev
                        .last_dismissed_at
                        .as_deref()
                        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                        .is_some_and(|dt| (now - dt.with_timezone(&Utc)) > Duration::days(30));
                    let dc = if stale_dismiss { 0 } else { prev.dismiss_count };
                    (
                        dc,
                        prev.approve_count,
                        prev.last_dismissed_at,
                        prev.last_approved_at,
                    )
                }
                None => (0u32, 0u32, None, None),
            };

            let (auto_demoted, muted_until) = if approved {
                approve_count = approve_count.saturating_add(1);
                dismiss_count = 0;
                last_app = Some(now_str.clone());
                (false, None)
            } else {
                dismiss_count = dismiss_count.saturating_add(1);
                last_dis = Some(now_str.clone());
                if dismiss_count >= DISMISSAL_DEMOTE_THRESHOLD && approve_count == 0 {
                    (true, Some((now + Duration::days(30)).to_rfc3339()))
                } else {
                    (false, None)
                }
            };

            conn.execute(
                "INSERT INTO sentinel_suppression (
                    rule_key, source, dismiss_count, approve_count, last_dismissed_at,
                    last_approved_at, muted_until, auto_demoted, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(rule_key) DO UPDATE SET
                    dismiss_count = excluded.dismiss_count,
                    approve_count = excluded.approve_count,
                    last_dismissed_at = excluded.last_dismissed_at,
                    last_approved_at = excluded.last_approved_at,
                    muted_until = excluded.muted_until,
                    auto_demoted = excluded.auto_demoted,
                    updated_at = excluded.updated_at",
                params![
                    &key,
                    &src,
                    dismiss_count as i64,
                    approve_count as i64,
                    &last_dis,
                    &last_app,
                    &muted_until,
                    if auto_demoted { 1i64 } else { 0i64 },
                    &now_str,
                ],
            )?;

            Ok(SentinelSuppressionRule {
                rule_key: key,
                source: src,
                dismiss_count,
                approve_count,
                last_dismissed_at: last_dis,
                last_approved_at: last_app,
                muted_until,
                auto_demoted,
                updated_at: now_str,
            })
        })
        .await
    }

    pub async fn is_sentinel_rule_demoted(&self, source: &str, issue_hash: &str) -> Result<bool> {
        let key = sentinel_rule_key(source, issue_hash);
        self.with_conn(move |conn| {
            let row: Option<(i64, Option<String>)> = conn
                .query_row(
                    "SELECT auto_demoted, muted_until FROM sentinel_suppression WHERE rule_key = ?1",
                    params![key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            let Some((demoted, muted_until)) = row else {
                return Ok(false);
            };
            if demoted == 0 {
                return Ok(false);
            }
            if let Some(until) = muted_until {
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&until) {
                    return Ok(Utc::now() < dt.with_timezone(&Utc));
                }
            }
            Ok(true)
        })
        .await
    }

    pub async fn list_demoted_sentinel_rules(&self) -> Result<Vec<SentinelSuppressionRule>> {
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT rule_key, source, dismiss_count, approve_count, last_dismissed_at,
                        last_approved_at, muted_until, auto_demoted, updated_at
                 FROM sentinel_suppression
                 WHERE auto_demoted = 1
                 ORDER BY updated_at DESC LIMIT 50",
            )?;
            let mut out = Vec::new();
            for r in stmt.query_map([], Self::row_to_suppression)? {
                out.push(r?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn unmute_sentinel_rule(&self, rule_key: &str) -> Result<bool> {
        let key = rule_key.trim().to_ascii_lowercase();
        let now_str = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sentinel_suppression
                 SET auto_demoted = 0, dismiss_count = 0, muted_until = NULL, updated_at = ?1
                 WHERE rule_key = ?2",
                params![now_str, key],
            )?;
            Ok(n > 0)
        })
        .await
    }
}
