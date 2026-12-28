//! Ambient Watchstander ("quiet control" in the absence of direct orders).
//!
//! Design invariants:
//! - Single fenced consumer per `data_dir` (`watch.lease` with crash-safe TTL expiry).
//! - Deterministic zero-LLM preflight checks (interactive yield, GPU thermal guard,
//!   daily loop-pass budget cap) and zero-LLM Rust sensors (`jobs`, `approvals`, `todos`,
//!   `repo`, `inbox`, `health`, opted-in `goal`, `rsi` correction distillation) run BEFORE
//!   any model call.
//! - Mechanically enforced Initiative Ladder (`Tier0Observe` .. `Tier3Escalate`):
//!   - Tier 0: bounded read-only multi-step tool loop (`read_file`, `search_files`, `list_dir`)
//!     plus `X-Kiln-Tir-Policy: readonly`; zero writes. Works on TIR and non-TIR backends.
//!   - Tier 1: live host tree is strictly read-only; mutations allowed ONLY inside a temporary
//!     RAII-cleaned `git worktree`, verified via `verify_cmd` before staging a `verified: true`
//!     diff proposal into Morning Desk / Sentinels. Failing diffs are discarded, never falsely verified.
//!   - Tier 2: requires explicit `allow_tier2 = true` + allow-listed idempotent Rust-native
//!     action (`backup_verify`, `loop_gc`, `inbox_triage`, `memory_hygiene`, `index_refresh`)
//!     AND `untrusted_origin == false`.
//!   - Anti-prompt-injection boundary: `untrusted_origin == true` ALWAYS clamps effective tier
//!     to at most `Tier1Stage` and blocks edits to Orders, Config, Scopes, SOUL, or MEMORY.
//! - At most ONE eligible work item per tick; returns `[SILENT]` when nothing warrants action.

mod actions;
mod sandbox;
mod sensors;
#[cfg(test)]
mod tests;
mod tick;

pub use self::sandbox::IsolatedWorktreeGuard;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use modesty_effects::{EffectDecision, EffectRequest};

use crate::orders::{
    effective_initiative_tier, parse_trigger, write_text_atomic, InitiativeTier, OrderTrigger,
    StandingOrder, ALLOWED_TIER2_ACTIONS,
};

/// Default GPU background thermal guard (°C) matching Kiln's `KILN_BG_MAX_TEMP_C`.
pub const DEFAULT_BG_MAX_TEMP_C: f64 = 82.0;
/// Lease TTL before a crashed watchstander process's lease may be safely reclaimed.
pub const WATCH_LEASE_TTL_SECS: i64 = 600;
/// Max bytes captured per read-only watchstander tool output.
const WATCH_TOOL_OUTPUT_CAP: usize = 8 * 1024;
/// Default timeout for Tier-1 isolated worktree `verify_cmd`.
const WORKTREE_VERIFY_TIMEOUT_SECS: u64 = 120;

/// Files that NO background watchstander run may ever mutate under any tier.
const WATCH_IMMUTABLE_FILES: &[&str] = &[
    "orders.md",
    "orders.firm.md",
    "standing-orders.toml",
    "orders.firm.toml",
    "scopes.toml",
    "config.toml",
    "config.firm.toml",
    "vault.enc",
    "master.key",
    "audit.db",
];

/// Additional persona/memory files protected whenever `untrusted_origin == true`.
const UNTRUSTED_IMMUTABLE_FILES: &[&str] = &["soul.md", "user.md", "memory.md"];

/// Execution guard carried by every ambient watchstander run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchContext {
    pub order_id: String,
    pub scope: String,
    pub requested_tier: InitiativeTier,
    pub effective_tier: InitiativeTier,
    pub untrusted_origin: bool,
    pub max_steps: u32,
    pub max_loop_passes: u32,
    pub allowed_auto_actions: Vec<String>,
}

impl WatchContext {
    pub fn from_order(order: &StandingOrder, untrusted_origin: bool, allow_tier2: bool) -> Self {
        let req = order.tier();
        let eff = effective_initiative_tier(req, req, untrusted_origin, allow_tier2);
        Self {
            order_id: order.id.clone(),
            scope: order.scope.clone(),
            requested_tier: req,
            effective_tier: eff,
            untrusted_origin,
            max_steps: order.max_steps.clamp(1, 32),
            max_loop_passes: order.max_loop_passes.clamp(1, 64),
            allowed_auto_actions: order.allowed_auto_actions.clone(),
        }
    }

    /// Mechanically evaluate an `EffectRequest` against the Initiative Ladder and
    /// anti-prompt-injection boundaries. This sits ABOVE prompt instructions.
    pub fn evaluate_effect(
        &self,
        req: &EffectRequest,
        action_tag: Option<&str>,
        in_isolated_worktree: bool,
    ) -> EffectDecision {
        // Hard anti-tamper guard: watchstander can never modify governance/orders/secrets files,
        // and untrusted-origin inputs can never modify SOUL/USER/MEMORY/goal files.
        if let Some(target_path) = effect_target_path(req) {
            let file_lower = Path::new(target_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if WATCH_IMMUTABLE_FILES.contains(&file_lower.as_str()) {
                return EffectDecision::Deny;
            }
            // Goals are one file per chat: `goals/<session>.json`.
            let is_goal_file = file_lower.ends_with(".json")
                && Path::new(target_path)
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|dir| dir.eq_ignore_ascii_case("goals"));
            if self.untrusted_origin
                && (is_goal_file || UNTRUSTED_IMMUTABLE_FILES.contains(&file_lower.as_str()))
            {
                return EffectDecision::Deny;
            }
        }

        // External messages and self-rebuilds ALWAYS require human sign-off (never autonomous).
        if matches!(
            req,
            EffectRequest::SendMessage { .. } | EffectRequest::SelfRebuild { .. }
        ) {
            return if self.untrusted_origin {
                EffectDecision::Deny
            } else {
                EffectDecision::Confirm
            };
        }

        // Read-only plugin tools are safe at every tier.
        if let EffectRequest::PluginTool {
            read_only: true, ..
        } = req
        {
            return EffectDecision::Auto;
        }

        // Compute effective tier defensively (even if caller constructed WatchContext manually).
        let eff = if self.untrusted_origin {
            self.effective_tier.min(InitiativeTier::Tier1Stage)
        } else {
            self.effective_tier.min(InitiativeTier::Tier2Maintain)
        };

        match eff {
            InitiativeTier::Tier0Observe => EffectDecision::Deny,
            InitiativeTier::Tier1Stage => {
                // Tier 1 allows staging/proving ONLY inside an isolated worktree; live tree is untouchable.
                if in_isolated_worktree
                    && matches!(
                        req,
                        EffectRequest::WriteFile { .. }
                            | EffectRequest::EditFile { .. }
                            | EffectRequest::ApplyVerifiedDiff { .. }
                            | EffectRequest::ExecCommand { .. }
                    )
                {
                    EffectDecision::Auto
                } else {
                    EffectDecision::Deny
                }
            }
            InitiativeTier::Tier2Maintain => {
                if in_isolated_worktree {
                    return EffectDecision::Auto;
                }
                let Some(tag) = action_tag.map(|s| s.trim().to_ascii_lowercase()) else {
                    return EffectDecision::Confirm;
                };
                let allowed_globally = ALLOWED_TIER2_ACTIONS.contains(&tag.as_str());
                let allowed_by_order = self
                    .allowed_auto_actions
                    .iter()
                    .any(|a| a.trim().eq_ignore_ascii_case(&tag));
                if allowed_globally && allowed_by_order {
                    EffectDecision::Auto
                } else {
                    EffectDecision::Confirm
                }
            }
            InitiativeTier::Tier3Escalate => EffectDecision::Confirm,
        }
    }
}

fn effect_target_path(req: &EffectRequest) -> Option<&str> {
    match req {
        EffectRequest::WriteFile { path, .. } | EffectRequest::EditFile { path, .. } => {
            Some(path.as_str())
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Fenced Lease (crash-safe single watchstander consumer)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WatchLeaseFile {
    owner: String,
    pid: u32,
    acquired_at: String,
    expires_at: String,
}

pub struct WatchLeaseGuard {
    path: PathBuf,
    owner: String,
}

impl Drop for WatchLeaseGuard {
    fn drop(&mut self) {
        if let Ok(raw) = std::fs::read_to_string(&self.path) {
            if let Ok(lf) = serde_json::from_str::<WatchLeaseFile>(&raw) {
                if lf.owner == self.owner {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
    }
}

pub fn acquire_watch_lease(data_dir: &Path, ttl_secs: i64) -> Result<Option<WatchLeaseGuard>> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join("watch.lease");
    let now = Utc::now();
    let owner = format!(
        "watch:{}:{}",
        std::process::id(),
        &Uuid::new_v4().to_string()[..8]
    );
    let lease = WatchLeaseFile {
        owner: owner.clone(),
        pid: std::process::id(),
        acquired_at: now.to_rfc3339(),
        expires_at: (now + Duration::seconds(ttl_secs.max(30))).to_rfc3339(),
    };
    let payload = serde_json::to_string_pretty(&lease)?;

    for attempt in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                f.write_all(payload.as_bytes())?;
                let _ = f.sync_all();
                return Ok(Some(WatchLeaseGuard { path, owner }));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Reclaim stale/expired lease safely after SIGKILL or crash.
                let expired = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<WatchLeaseFile>(&s).ok())
                    .and_then(|lf| DateTime::parse_from_rfc3339(&lf.expires_at).ok())
                    .map(|exp| now >= exp.with_timezone(&Utc))
                    .unwrap_or(true);
                if expired && attempt == 0 {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Daily Budget & Watchstander State Ledger
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WatchBudgetState {
    pub date_utc: String,
    pub bg_loop_passes_used: u32,
    pub ticks_run_today: u32,
    pub silent_ticks_today: u32,
    pub thermal_defers_today: u32,
    pub interactive_defers_today: u32,
    pub last_tick_at: Option<String>,
    pub last_tick_outcome: String,
    #[serde(default)]
    pub last_order_runs: BTreeMap<String, String>,
    /// Timestamps (RFC3339) of recent urgent alerts for hourly rate limiting.
    #[serde(default)]
    pub recent_urgent_alert_ts: Vec<String>,
}

impl WatchBudgetState {
    pub fn load(data_dir: &Path) -> Self {
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let path = data_dir.join("watch_state.json");
        let mut st: Self = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        if st.date_utc != today {
            st.date_utc = today;
            st.bg_loop_passes_used = 0;
            st.ticks_run_today = 0;
            st.silent_ticks_today = 0;
            st.thermal_defers_today = 0;
            st.interactive_defers_today = 0;
        }
        st
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        let path = data_dir.join("watch_state.json");
        let text = serde_json::to_string_pretty(self)?;
        write_text_atomic(&path, &text)
    }
}

/// Summary surfaced on `/api/watch/status`, `modesty watch status`, and Morning Desk Lane 4.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WatchTelemetrySnapshot {
    pub last_tick_at: Option<String>,
    pub last_tick_outcome: String,
    pub bg_loop_passes_used: u32,
    pub bg_loop_passes_cap: u32,
    pub ticks_run_today: u32,
    pub silent_ticks_today: u32,
    pub thermal_defers_today: u32,
    pub interactive_defers_today: u32,
    pub active_orders_count: usize,
    pub allow_tier2: bool,
    pub quiet_hours: Option<String>,
    pub quiet_hours_active: bool,
    pub orders_load_error: Option<String>,
}

// ---------------------------------------------------------------------------
// Deterministic Zero-LLM Sensors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensorFinding {
    pub sensor: String,
    pub scope: String,
    pub title: String,
    pub summary: String,
    pub proof: String,
    pub severity: String,
    pub untrusted_origin: bool,
    pub issue_hash: String,
    pub repo_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchTickReport {
    pub ts: String,
    pub outcome: String,
    pub silent: bool,
    pub detail: String,
    pub order_id: Option<String>,
    pub effective_tier: Option<String>,
    pub sensors_checked: usize,
    pub findings_count: usize,
    pub sentinel_case_id: Option<String>,
    pub proposal_id: Option<String>,
    pub urgent_recommended: bool,
    pub loop_passes_charged: u32,
}

#[derive(Debug, Clone, Default)]
pub struct WatchTickOptions {
    pub dry_run: bool,
    pub force_order_id: Option<String>,
    pub max_temp_c: Option<f64>,
    pub skip_backend_probe: bool,
}

/// Evaluate whether a standing order's trigger is currently due.
pub fn is_order_due(
    order: &StandingOrder,
    last_run_iso: Option<&str>,
    now_utc: DateTime<Utc>,
    local_hm: (u32, u32),
    idle_mins: u32,
    fired_sensors: &[String],
    goal_watch_ready: bool,
) -> bool {
    if !order.enabled {
        return false;
    }
    let (local_hour, local_minute) = local_hm;
    let last_run = last_run_iso
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    let Ok(trigger) = parse_trigger(&order.trigger) else {
        return false;
    };
    match trigger {
        OrderTrigger::Schedule { hour, minute } => {
            // Fire within a 15-minute window after scheduled wall-clock time, at most once per 12h.
            let now_m = local_hour * 60 + local_minute;
            let target_m = hour * 60 + minute;
            let in_window = now_m >= target_m && now_m < target_m.saturating_add(15);
            let not_recent = last_run.is_none_or(|dt| (now_utc - dt) >= Duration::hours(12));
            in_window && not_recent
        }
        OrderTrigger::IntervalMins(mins) => {
            last_run.is_none_or(|dt| (now_utc - dt) >= Duration::minutes(mins as i64))
        }
        OrderTrigger::IdleMins(mins) => {
            idle_mins >= mins
                && last_run.is_none_or(|dt| (now_utc - dt) >= Duration::minutes(mins as i64))
        }
        OrderTrigger::GoalIdleMins(mins) => {
            goal_watch_ready
                && idle_mins >= mins
                && last_run.is_none_or(|dt| (now_utc - dt) >= Duration::minutes(mins as i64))
        }
        OrderTrigger::Sensor(sensor_name) => {
            fired_sensors
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&sensor_name))
                && last_run.is_none_or(|dt| (now_utc - dt) >= Duration::minutes(15))
        }
    }
}

fn append_watch_metric(data_dir: &Path, report: &WatchTickReport) {
    let path = data_dir.join("watch_metrics.jsonl");
    if let Ok(line) = serde_json::to_string(report) {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Inspect a directory via `git status --porcelain` (fast, zero-LLM).
fn inspect_git_repo_dirty(repo_dir: &Path) -> Option<(usize, String)> {
    if !repo_dir.join(".git").exists() {
        return None;
    }
    let out = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo_dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();
    if lines.is_empty() {
        return None;
    }
    let preview = lines.iter().take(6).cloned().collect::<Vec<_>>().join("; ");
    Some((lines.len(), preview))
}

pub(super) struct WatchOrderExecResult {
    pub(super) outcome: String,
    pub(super) detail: String,
    pub(super) sentinel_case_id: Option<String>,
    pub(super) proposal_id: Option<String>,
    pub(super) urgent_recommended: bool,
    pub(super) loop_passes_charged: u32,
}
