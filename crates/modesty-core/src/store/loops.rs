//! Open-loops persistence repository over [`SessionStore`].
//!
//! Tracks owner commitments, aging approvals, blocked durable jobs, stalled plans,
//! and explicit follow-ups with strict scope isolation and automatic staleness decay.

use anyhow::Result;
use chrono::{Duration, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use modesty_effects::sha256_hex;

use super::SessionStore;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenLoop {
    pub id: String,
    pub dedupe_key: String,
    #[serde(default)]
    pub owner: Option<String>,
    pub scope: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub source_session_id: Option<String>,
    pub priority: String,
    pub status: String,
    #[serde(default)]
    pub due_at: Option<String>,
    #[serde(default)]
    pub stale_after: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NewOpenLoop {
    #[serde(default)]
    pub dedupe_key: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub source_session_id: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub due_at: Option<String>,
    #[serde(default)]
    pub stale_after: Option<String>,
}

fn normalize_kind(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "commitment" => "commitment",
        "blocked_job" => "blocked_job",
        "stale_approval" => "stale_approval",
        "stalled_plan" => "stalled_plan",
        "follow_up" => "follow_up",
        _ => "follow_up",
    }
    .to_string()
}

fn normalize_priority(raw: Option<&str>) -> String {
    match raw.unwrap_or("normal").trim().to_ascii_lowercase().as_str() {
        "high" => "high",
        "low" => "low",
        _ => "normal",
    }
    .to_string()
}

fn normalize_scope(raw: Option<&str>) -> String {
    let s = raw.unwrap_or("default").trim().to_ascii_lowercase();
    if s.is_empty() {
        "default".to_string()
    } else {
        s
    }
}

impl SessionStore {
    /// Insert or update an open loop deduplicated by `dedupe_key`.
    /// Returns `(loop_record, created)`.
    pub async fn upsert_open_loop(&self, input: NewOpenLoop) -> Result<(OpenLoop, bool)> {
        self.with_conn(move |conn| {
            let now = Utc::now();
            let now_str = now.to_rfc3339();
            let scope = normalize_scope(input.scope.as_deref());
            let kind = normalize_kind(&input.kind);
            let priority = normalize_priority(input.priority.as_deref());
            let title = input.title.trim().chars().take(200).collect::<String>();
            if title.is_empty() {
                anyhow::bail!("open loop requires a non-empty title");
            }
            let detail = input.detail.trim().chars().take(1200).collect::<String>();
            let dedupe_key = input
                .dedupe_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    let basis = format!("{scope}|{kind}|{}", title.to_ascii_lowercase());
                    sha256_hex(basis.as_bytes())[..16].to_string()
                });
            let stale_after = input
                .stale_after
                .filter(|s| !s.trim().is_empty())
                .or_else(|| Some((now + Duration::days(14)).to_rfc3339()));

            let existing: Option<OpenLoop> = conn
                .query_row(
                    "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                            priority, status, due_at, stale_after, created_at, updated_at
                     FROM open_loops
                     WHERE dedupe_key = ?1 AND status = 'open'
                     ORDER BY updated_at DESC LIMIT 1",
                    params![&dedupe_key],
                    Self::row_to_open_loop,
                )
                .ok();

            if let Some(prev) = existing {
                let next_detail = if detail.is_empty() {
                    prev.detail.clone()
                } else {
                    detail
                };
                let next_due = input.due_at.or(prev.due_at.clone());
                conn.execute(
                    "UPDATE open_loops
                     SET title = ?1, detail = ?2, priority = ?3, due_at = ?4, stale_after = ?5, updated_at = ?6
                     WHERE id = ?7",
                    params![title, next_detail, priority, next_due, stale_after, now_str, prev.id],
                )?;
                let updated = conn.query_row(
                    "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                            priority, status, due_at, stale_after, created_at, updated_at
                     FROM open_loops WHERE id = ?1",
                    params![prev.id],
                    Self::row_to_open_loop,
                )?;
                return Ok((updated, false));
            }

            let record = OpenLoop {
                id: Uuid::new_v4().to_string(),
                dedupe_key,
                owner: input.owner,
                scope,
                kind,
                title,
                detail,
                source_session_id: input.source_session_id,
                priority,
                status: "open".to_string(),
                due_at: input.due_at,
                stale_after,
                created_at: now_str.clone(),
                updated_at: now_str,
            };
            conn.execute(
                "INSERT INTO open_loops (
                    id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                    priority, status, due_at, stale_after, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    record.id,
                    record.dedupe_key,
                    record.owner,
                    record.scope,
                    record.kind,
                    record.title,
                    record.detail,
                    record.source_session_id,
                    record.priority,
                    record.status,
                    record.due_at,
                    record.stale_after,
                    record.created_at,
                    record.updated_at,
                ],
            )?;
            Ok((record, true))
        })
        .await
    }

    pub async fn list_open_loops(
        &self,
        scope_filter: Option<&str>,
        status_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OpenLoop>> {
        let scope_filter = scope_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let status_filter = status_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let lim = limit.clamp(1, 200) as i64;
        self.with_conn(move |conn| {
            let mut out = Vec::new();
            match (scope_filter.as_deref(), status_filter.as_deref()) {
                (Some(sc), Some(st)) => {
                    let mut stmt = conn.prepare_cached(
                        "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                                priority, status, due_at, stale_after, created_at, updated_at
                         FROM open_loops
                         WHERE scope = ?1 AND status = ?2
                         ORDER BY CASE priority WHEN 'high' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END, updated_at DESC
                         LIMIT ?3",
                    )?;
                    for r in stmt.query_map(params![sc, st, lim], Self::row_to_open_loop)? {
                        out.push(r?);
                    }
                }
                (Some(sc), None) => {
                    let mut stmt = conn.prepare_cached(
                        "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                                priority, status, due_at, stale_after, created_at, updated_at
                         FROM open_loops
                         WHERE scope = ?1
                         ORDER BY CASE status WHEN 'open' THEN 0 ELSE 1 END,
                                  CASE priority WHEN 'high' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END,
                                  updated_at DESC
                         LIMIT ?2",
                    )?;
                    for r in stmt.query_map(params![sc, lim], Self::row_to_open_loop)? {
                        out.push(r?);
                    }
                }
                (None, Some(st)) => {
                    let mut stmt = conn.prepare_cached(
                        "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                                priority, status, due_at, stale_after, created_at, updated_at
                         FROM open_loops
                         WHERE status = ?1
                         ORDER BY CASE priority WHEN 'high' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END, updated_at DESC
                         LIMIT ?2",
                    )?;
                    for r in stmt.query_map(params![st, lim], Self::row_to_open_loop)? {
                        out.push(r?);
                    }
                }
                (None, None) => {
                    let mut stmt = conn.prepare_cached(
                        "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                                priority, status, due_at, stale_after, created_at, updated_at
                         FROM open_loops
                         ORDER BY CASE status WHEN 'open' THEN 0 ELSE 1 END,
                                  CASE priority WHEN 'high' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END,
                                  updated_at DESC
                         LIMIT ?1",
                    )?;
                    for r in stmt.query_map(params![lim], Self::row_to_open_loop)? {
                        out.push(r?);
                    }
                }
            }
            Ok(out)
        })
        .await
    }

    /// Return open loops visible inside `active_scope` without leaking other compartmented scopes.
    /// Vaulted/private scopes (`is_private_scope = true`) only see loops belonging to that exact scope.
    pub async fn list_open_loops_for_prompt(
        &self,
        active_scope: &str,
        is_private_scope: bool,
        limit: usize,
    ) -> Result<Vec<OpenLoop>> {
        let scope = normalize_scope(Some(active_scope));
        let lim = limit.clamp(1, 20) as i64;
        self.with_conn(move |conn| {
            let mut out = Vec::new();
            if is_private_scope || scope == "default" {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                            priority, status, due_at, stale_after, created_at, updated_at
                     FROM open_loops
                     WHERE status = 'open' AND scope = ?1
                     ORDER BY CASE priority WHEN 'high' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END, updated_at DESC
                     LIMIT ?2",
                )?;
                for r in stmt.query_map(params![scope, lim], Self::row_to_open_loop)? {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                            priority, status, due_at, stale_after, created_at, updated_at
                     FROM open_loops
                     WHERE status = 'open' AND (scope = ?1 OR scope = 'default')
                     ORDER BY CASE WHEN scope = ?1 THEN 0 ELSE 1 END,
                              CASE priority WHEN 'high' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END,
                              updated_at DESC
                     LIMIT ?2",
                )?;
                for r in stmt.query_map(params![scope, lim], Self::row_to_open_loop)? {
                    out.push(r?);
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn update_open_loop_status(
        &self,
        id: &str,
        status: &str,
    ) -> Result<Option<OpenLoop>> {
        let norm = status.trim().to_ascii_lowercase();
        if !matches!(norm.as_str(), "open" | "resolved" | "expired" | "dismissed") {
            anyhow::bail!("invalid open loop status '{status}'");
        }
        let id = id.to_string();
        let now_str = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE open_loops SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![norm, now_str, id],
            )?;
            if n == 0 {
                return Ok(None);
            }
            let updated = conn.query_row(
                "SELECT id, dedupe_key, owner, scope, kind, title, detail, source_session_id,
                        priority, status, due_at, stale_after, created_at, updated_at
                 FROM open_loops WHERE id = ?1",
                params![id],
                Self::row_to_open_loop,
            )?;
            Ok(Some(updated))
        })
        .await
    }

    /// Resolve open loops of `kind` whose `dedupe_key` is NOT in `active_keys`
    /// (used by deterministic sensors so cleared approvals/jobs auto-close cleanly).
    pub async fn resolve_cleared_loops_for_kind(
        &self,
        kind: &str,
        active_keys: &[String],
    ) -> Result<usize> {
        let kind = normalize_kind(kind);
        let active_set: std::collections::HashSet<String> = active_keys.iter().cloned().collect();
        let now_str = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, dedupe_key FROM open_loops WHERE kind = ?1 AND status = 'open'",
            )?;
            let candidates: Vec<(String, String)> = stmt
                .query_map(params![kind], |r| Ok((r.get(0)?, r.get(1)?)))?
                .filter_map(|r| r.ok())
                .collect();
            let mut resolved = 0usize;
            for (id, dk) in candidates {
                if !active_set.contains(&dk) {
                    conn.execute(
                        "UPDATE open_loops SET status = 'resolved', updated_at = ?1 WHERE id = ?2",
                        params![now_str, id],
                    )?;
                    resolved += 1;
                }
            }
            Ok(resolved)
        })
        .await
    }

    /// Auto-expire open loops whose `stale_after` timestamp has passed.
    pub async fn expire_stale_open_loops(&self) -> Result<usize> {
        let now_str = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE open_loops
                 SET status = 'expired', updated_at = ?1
                 WHERE status = 'open' AND stale_after IS NOT NULL AND stale_after < ?1",
                params![now_str],
            )?;
            Ok(n)
        })
        .await
    }

    fn row_to_open_loop(r: &rusqlite::Row<'_>) -> rusqlite::Result<OpenLoop> {
        Ok(OpenLoop {
            id: r.get(0)?,
            dedupe_key: r.get(1)?,
            owner: r.get(2)?,
            scope: r.get(3)?,
            kind: r.get(4)?,
            title: r.get(5)?,
            detail: r.get(6)?,
            source_session_id: r.get(7)?,
            priority: r.get(8)?,
            status: r.get(9)?,
            due_at: r.get(10)?,
            stale_after: r.get(11)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
        })
    }
}
