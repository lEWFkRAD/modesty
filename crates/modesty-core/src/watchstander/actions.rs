use std::collections::{BTreeMap, HashSet};
use std::time::Duration as StdDuration;

use anyhow::{bail, Result};
use chrono::{Duration, Local, Timelike, Utc};
use serde_json::json;

use crate::orders::{
    is_within_quiet_hours, write_text_atomic, InitiativeTier, ALLOWED_TIER2_ACTIONS,
};
use crate::runtime::ModestyRuntime;
use crate::sentinel::NewSentinelCase;
use crate::store::NewOpenLoop;

use super::{WatchBudgetState, WatchContext, WatchTelemetrySnapshot};

impl ModestyRuntime {
    /// Return current watchstander telemetry + daily budget status (zero LLM cost).
    pub fn watch_telemetry_snapshot(&self) -> WatchTelemetrySnapshot {
        let dir = self.data_dir_path();
        let orders = self.load_orders_file();
        let state = WatchBudgetState::load(&dir);
        let now_local = Local::now();
        let quiet_active = is_within_quiet_hours(
            orders.defaults.quiet_hours.as_deref(),
            now_local.hour(),
            now_local.minute(),
        );
        WatchTelemetrySnapshot {
            last_tick_at: state.last_tick_at,
            last_tick_outcome: if state.last_tick_outcome.is_empty() {
                "never_run".to_string()
            } else {
                state.last_tick_outcome
            },
            bg_loop_passes_used: state.bg_loop_passes_used,
            bg_loop_passes_cap: orders.defaults.max_daily_bg_loop_passes,
            ticks_run_today: state.ticks_run_today,
            silent_ticks_today: state.silent_ticks_today,
            thermal_defers_today: state.thermal_defers_today,
            interactive_defers_today: state.interactive_defers_today,
            active_orders_count: orders.orders.iter().filter(|o| o.enabled).count(),
            allow_tier2: orders.defaults.allow_tier2,
            quiet_hours: orders.defaults.quiet_hours,
            quiet_hours_active: quiet_active,
            orders_load_error: orders.load_error,
        }
    }

    /// Estimate minutes elapsed since the most recent user/session activity.
    pub(super) async fn idle_minutes_since_last_activity(&self) -> u32 {
        let Ok(sessions) = self.sessions.list_sessions().await else {
            return 0;
        };
        let Some(latest) = sessions.first() else {
            return 60;
        };
        chrono::DateTime::parse_from_rfc3339(&latest.updated_at)
            .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_minutes().max(0) as u32)
            .unwrap_or(0)
    }

    /// Distill recurring correction / unverified-mutation patterns from `rsi.db` (strictly
    /// non-private scopes — `no_rsi_export = true` turns never enter `rsi.db`) into human-approvable
    /// Morning Desk proposals suggesting concrete 1-line `ORDERS.md` refinements.
    /// NEVER self-modifies `ORDERS.md`.
    pub fn distill_rsi_order_proposals(&self) -> usize {
        if !self.config.extension_controls.proactivity_enabled {
            return 0;
        }
        let Ok(traces) = self.rsi.recent(40) else {
            return 0;
        };
        if traces.is_empty() {
            return 0;
        }
        let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
        for t in &traces {
            if t.user_corrected_next {
                *counts.entry("user_corrected_next").or_insert(0) += 1;
            }
            for tag in &t.anomaly_tags {
                match tag.as_str() {
                    "unverified_mutation" => *counts.entry("unverified_mutation").or_insert(0) += 1,
                    "unbacked_verify_claim" => {
                        *counts.entry("unbacked_verify_claim").or_insert(0) += 1
                    }
                    "silent_error_gloss" => *counts.entry("silent_error_gloss").or_insert(0) += 1,
                    "accounting_uncomputed_math" => {
                        *counts.entry("accounting_uncomputed_math").or_insert(0) += 1
                    }
                    _ => {}
                }
            }
        }

        let pdir = self.data_dir_path().join("proposals");
        let mut staged = 0usize;
        for (pattern, count) in counts {
            if count < 3 {
                continue;
            }
            let pid = format!("rsi-order-{pattern}");
            let ppath = pdir.join(format!("{pid}.json"));
            if ppath.exists() {
                continue;
            }
            let (title, suggested_order) = match pattern {
                "unverified_mutation" => (
                    "Order Refinement: Require verification after edits",
                    "Never conclude a mutating turn without running the relevant compile/test/syntax check and citing exit status.",
                ),
                "unbacked_verify_claim" => (
                    "Order Refinement: Ban unbacked verification claims",
                    "Never state that tests passed or totals tie unless a verification tool exited 0 in the same turn.",
                ),
                "silent_error_gloss" => (
                    "Order Refinement: Disclose every unresolved tool error",
                    "If any tool fails without recovery, state the exact error and what remains unverified.",
                ),
                "accounting_uncomputed_math" => (
                    "Order Refinement: Require python_calc on dollar totals",
                    "In accounting workflows, recompute every multi-line total and tie-out with python_calc.",
                ),
                _ => (
                    "Order Refinement: Double-check user intent before finalizing",
                    "Before finalizing multi-step work, verify every sub-question in the prompt was addressed and check USER.md/MEMORY.md for constraints.",
                ),
            };
            let _ = std::fs::create_dir_all(&pdir);
            let payload = json!({
                "id": pid,
                "title": title,
                "layer": "orders_refinement",
                "status": "pending",
                "signal_count": count,
                "summary": format!(
                    "Detected {count} recent turn(s) flagged `{pattern}` in rsi.db. Suggested ORDERS.md addition (requires human approval): \"{suggested_order}\""
                ),
                "suggested_order_line": suggested_order,
                "created_at": Utc::now().to_rfc3339(),
            });
            if write_text_atomic(
                &ppath,
                &serde_json::to_string_pretty(&payload).unwrap_or_default(),
            )
            .is_ok()
            {
                staged += 1;
            }
        }
        staged
    }

    /// File a structured 3-part Escalation Packet open loop when background work hits its
    /// boundary of authority, budget, or verification proof.
    pub async fn file_escalation_packet(
        &self,
        scope: &str,
        order_id: &str,
        verified_progress: &str,
        blocker: &str,
        decision_needed: &str,
    ) -> Result<()> {
        let owner = self.owner_first_name();
        let detail = self.scrub(&format!(
            "Verified Progress: {verified_progress}\nBlocker & Attempts: {blocker}\nDecision Needed: {decision_needed}"
        ));
        let _ = self
            .sessions
            .upsert_open_loop(NewOpenLoop {
                dedupe_key: Some(format!("escalation:{order_id}")),
                owner,
                scope: Some(scope.to_string()),
                kind: "follow_up".to_string(),
                title: self.scrub(&format!("Escalation ({order_id}): {decision_needed}")),
                detail,
                source_session_id: None,
                priority: Some("high".to_string()),
                due_at: None,
                stale_after: Some((Utc::now() + Duration::days(7)).to_rfc3339()),
            })
            .await?;
        Ok(())
    }

    /// Execute one narrow, idempotent Tier-2 maintenance action (strictly requires
    /// `ctx.effective_tier == Tier2Maintain && !ctx.untrusted_origin` and dual allow-list match).
    pub async fn execute_tier2_action(
        &self,
        action: &str,
        ctx: &WatchContext,
    ) -> Result<(String, bool)> {
        let norm = action.trim().to_ascii_lowercase();
        if ctx.untrusted_origin || ctx.effective_tier != InitiativeTier::Tier2Maintain {
            bail!(
                "Tier 2 action '{norm}' denied (effective_tier={}, untrusted_origin={})",
                ctx.effective_tier.label(),
                ctx.untrusted_origin
            );
        }
        if !ALLOWED_TIER2_ACTIONS.contains(&norm.as_str())
            || !ctx
                .allowed_auto_actions
                .iter()
                .any(|a| a.trim().eq_ignore_ascii_case(&norm))
        {
            bail!(
                "Tier 2 action '{norm}' is not allow-listed on order '{}'",
                ctx.order_id
            );
        }

        let dir = self.data_dir_path();
        match norm.as_str() {
            "backup_verify" => {
                let mut problems = Vec::new();
                match self.effects.audit_verify() {
                    Ok(rep) if rep.ok => {}
                    Ok(rep) => problems.push(format!("audit.db chain FAIL: {}", rep.message)),
                    Err(e) => problems.push(format!("audit.db verify error: {e}")),
                }
                match self.sessions.check_integrity().await {
                    Ok((true, _)) => {}
                    Ok((false, msg)) => problems.push(format!("sessions.db integrity FAIL: {msg}")),
                    Err(e) => problems.push(format!("sessions.db check error: {e}")),
                }
                let jobs_db = dir.join("jobs.db");
                if jobs_db.is_file() {
                    let check_res =
                        tokio::task::spawn_blocking(move || -> Result<(bool, String)> {
                            let conn = rusqlite::Connection::open(jobs_db)?;
                            let msg: String =
                                conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
                            Ok((msg.trim().eq_ignore_ascii_case("ok"), msg))
                        })
                        .await;
                    match check_res {
                        Ok(Ok((true, _))) => {}
                        Ok(Ok((false, msg))) => {
                            problems.push(format!("jobs.db integrity FAIL: {msg}"))
                        }
                        Ok(Err(e)) => problems.push(format!("jobs.db check error: {e}")),
                        Err(e) => problems.push(format!("jobs.db task error: {e}")),
                    }
                }
                let ok = problems.is_empty();
                let summary = if ok {
                    "backup_verify passed: audit.db hash chain + SQLite integrity checks ok"
                        .to_string()
                } else {
                    format!("backup_verify FAILED: {}", problems.join("; "))
                };
                self.effects.record_custom_audit(
                    &format!("watch-tier2-{}", ctx.order_id),
                    "tier2_backup_verify",
                    &summary,
                    "auto",
                    ok,
                    if ok {
                        "all integrity checks passed"
                    } else {
                        "critical integrity alert"
                    },
                );
                if !ok {
                    let _ = self
                        .ingest_sentinel_case(NewSentinelCase {
                            issue_hash: Some("tier2-backup-verify-fail".to_string()),
                            source: "watch:backup_verify".to_string(),
                            title: "Database / audit integrity check FAILED".to_string(),
                            summary: summary.clone(),
                            proof: summary.clone(),
                            repo_path: None,
                            diff: None,
                            severity: Some("critical".to_string()),
                        })
                        .await;
                }
                Ok((summary, !ok))
            }
            "loop_gc" => {
                let (upserted, resolved) = self.sync_deterministic_open_loops().await?;
                let mut pruned_wt = 0usize;
                let wt_root = dir.join("watch-worktrees");
                if let Ok(entries) = std::fs::read_dir(&wt_root) {
                    let cutoff = std::time::SystemTime::now()
                        .checked_sub(StdDuration::from_secs(3600))
                        .unwrap_or(std::time::UNIX_EPOCH);
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.is_dir() {
                            let stale = p
                                .metadata()
                                .and_then(|m| m.modified())
                                .map(|m| m < cutoff)
                                .unwrap_or(false);
                            if stale && std::fs::remove_dir_all(&p).is_ok() {
                                pruned_wt += 1;
                            }
                        }
                    }
                }
                let summary = format!(
                    "loop_gc completed: upserted={upserted}, resolved/expired={resolved}, pruned_worktrees={pruned_wt}"
                );
                self.effects.record_custom_audit(
                    &format!("watch-tier2-{}", ctx.order_id),
                    "tier2_loop_gc",
                    &summary,
                    "auto",
                    true,
                    "deterministic open-loop & worktree gc",
                );
                Ok((summary, false))
            }
            "inbox_triage" => {
                let inbox_dir = dir.join("inbox");
                let mut triaged = 0usize;
                if let Ok(entries) = std::fs::read_dir(&inbox_dir) {
                    let owner = self.owner_first_name();
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if !p.is_file() {
                            continue;
                        }
                        let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string())
                        else {
                            continue;
                        };
                        if name.eq_ignore_ascii_case("readme.md") || name.starts_with('.') {
                            continue;
                        }
                        let preview = std::fs::read(&p)
                            .ok()
                            .and_then(|bytes| {
                                let slice = &bytes[..bytes.len().min(400)];
                                String::from_utf8(slice.to_vec()).ok()
                            })
                            .map(|s| self.scrub(s.trim()))
                            .unwrap_or_else(|| {
                                format!(
                                    "Binary file ({} bytes)",
                                    p.metadata().map(|m| m.len()).unwrap_or(0)
                                )
                            });
                        let dk = format!("inbox:{name}");
                        let (_, created) = self
                            .sessions
                            .upsert_open_loop(NewOpenLoop {
                                dedupe_key: Some(dk),
                                owner: owner.clone(),
                                scope: Some(ctx.scope.clone()),
                                kind: "follow_up".to_string(),
                                title: format!("Inbox drop: {name}"),
                                detail: format!("[untrusted inbox preview] {preview}"),
                                source_session_id: None,
                                priority: Some("normal".to_string()),
                                due_at: None,
                                stale_after: Some((Utc::now() + Duration::days(14)).to_rfc3339()),
                            })
                            .await?;
                        if created {
                            triaged += 1;
                        }
                    }
                }
                let summary =
                    format!("inbox_triage scanned inbox/: {triaged} new staged open loop(s)");
                self.effects.record_custom_audit(
                    &format!("watch-tier2-{}", ctx.order_id),
                    "tier2_inbox_triage",
                    &summary,
                    "auto",
                    true,
                    "originals preserved untouched",
                );
                Ok((summary, false))
            }
            "memory_hygiene" => {
                let mem = self.read_memory_file("MEMORY.md");
                let bytes = mem.len();
                let mut seen = HashSet::new();
                let mut dup_lines = 0usize;
                for line in mem.lines() {
                    let t = line.trim();
                    if t.len() >= 12 && !seen.insert(t.to_ascii_lowercase()) {
                        dup_lines += 1;
                    }
                }
                if bytes > 20 * 1024 || dup_lines >= 5 {
                    let pdir = dir.join("proposals");
                    let _ = std::fs::create_dir_all(&pdir);
                    let pid = "watch-memory-hygiene".to_string();
                    let payload = json!({
                        "id": pid,
                        "title": "Memory Hygiene: Deduplicate / trim MEMORY.md",
                        "layer": "watchstander",
                        "status": "pending",
                        "summary": format!("MEMORY.md is {bytes} bytes with {dup_lines} duplicate lines. Review and compact to keep KV prefix lean."),
                        "created_at": Utc::now().to_rfc3339(),
                    });
                    let _ = write_text_atomic(
                        &pdir.join(format!("{pid}.json")),
                        &serde_json::to_string_pretty(&payload).unwrap_or_default(),
                    );
                }
                let summary = format!(
                    "memory_hygiene checked MEMORY.md ({bytes} bytes, {dup_lines} duplicate lines)"
                );
                self.effects.record_custom_audit(
                    &format!("watch-tier2-{}", ctx.order_id),
                    "tier2_memory_hygiene",
                    &summary,
                    "auto",
                    true,
                    "never silently deletes MEMORY.md entries",
                );
                Ok((summary, false))
            }
            "index_refresh" => {
                let msg = self.sessions.optimize_and_verify_fts().await?;
                self.effects.record_custom_audit(
                    &format!("watch-tier2-{}", ctx.order_id),
                    "tier2_index_refresh",
                    &msg,
                    "auto",
                    true,
                    "sqlite FTS5 + PRAGMA optimize",
                );
                Ok((msg, false))
            }
            _ => bail!("unsupported Tier 2 action '{norm}'"),
        }
    }
}
