//! General Orders (`ORDERS.md`, `orders.firm.md`) and Operational Standing Orders
//! (`standing-orders.toml`, `orders.firm.toml`) — Modesty's proactivity authority stack.
//!
//! Authority precedence (strictly top-down):
//! 1. Hard Rust safety invariants (`modesty-effects`, `scopes`, `modesty-secrets`)
//! 2. Direct user order (current interactive turn or approved `/plan`)
//! 3. Firm & Owner General Orders (`orders.firm.md` + `ORDERS.md` + `standing-orders.toml`)
//! 4. Standing Goal (`/goal`) & Open Loops
//!
//! Fail-closed guarantees:
//! - Malformed `orders.firm.toml` or `standing-orders.toml` sets `load_error` and
//!   disables autonomous watchstanding until repaired.
//! - Tier 2 (`Maintain`) is disabled by default (`defaults.allow_tier2 = false`),
//!   requires explicit allow-listed idempotent actions, and is mechanically clamped
//!   to Tier 1 whenever `untrusted_origin == true`.
//! - Agent turns cannot modify `ORDERS.md` or `standing-orders.toml`; edits require
//!   a human-authenticated API/CLI path recorded to `audit.db`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use modesty_effects::{EffectDecision, EffectPolicy};

/// Cap `ORDERS.md` and `orders.firm.md` at 8 KB so message-0 KV prefixes remain lean.
pub const MAX_ORDERS_MD_BYTES: usize = 8 * 1024;
/// Cap `standing-orders.toml` at 32 KB.
pub const MAX_STANDING_ORDERS_TOML_BYTES: usize = 32 * 1024;

/// Built-in concise constitutional General Orders template created on `/orders init`.
pub const DEFAULT_ORDERS_MD: &str = "\
# General Orders

1. **Verify before claiming done.** Confirm file edits, code changes, calculations, and commands with real tool evidence before finalizing a reply.
2. **Check the real need.** Consult the workspace, vault, and memory before asking the user; flag contradictions or downstream impacts proactively.
3. **Guard the owner's attention.** Route non-urgent findings to the Morning Desk; interrupt immediately only for active breakage, security/data risk, or urgent deadlines.
4. **Preserve reversibility.** In the absence of direct orders, prefer read-only observation (Tier 0) and isolated worktree proofs (Tier 1) over live host changes.
5. **Stay within scope and authority.** Never silently expand permissions, cross compartment boundaries, leak private data, or alter General Orders without explicit human sign-off.
6. **Persist within budget, then escalate cleanly.** Recover from transient errors within budget; when genuinely blocked, stop and present verified state, the blocker, and the sharpest decision needed.
7. **Advance the standing goal when watchstanding.** When idle within granted bounds and opted-in standing orders, stage verified progress or next-step proposals toward `/goal`.
";

/// Built-in starter `standing-orders.toml` (Tier 2 disabled by default; idle goal watch opt-in).
pub const DEFAULT_STANDING_ORDERS_TOML: &str = r#"# Modesty Operational Standing Orders
# Tier 2 autonomous maintenance is disabled by default (allow_tier2 = false).
# Idle /goal advancement requires explicit opt-in (allow_idle_goal_watch = true or `/goal watch on`).

[defaults]
quiet_hours = "22:00-07:00"
max_daily_bg_loop_passes = 80
max_urgent_alerts_per_hour = 2
idle_minutes_before_watch = 15
allow_tier2 = false
allow_idle_goal_watch = false

[[orders]]
id = "morning-health-sweep"
title = "Overnight workspace & service health sweep"
scope = "code"
trigger = "schedule:06:30"
max_tier = 1
delivery = "morning_desk"
max_steps = 8
max_loop_passes = 12
prompt = "Inspect configured workspace repos and local services for failing checks or drift. Stage verified diff proposals with proof into Morning Desk without mutating live files."
enabled = true
"#;

/// Bounded initiative ladder enforced mechanically by Rust (never prompt prose alone).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum InitiativeTier {
    /// Read-only sensing, triage, health checks, and open-loop updates.
    Tier0Observe = 0,
    /// Isolated sandbox/worktree reproduction & verified proposal staging (zero live mutation).
    Tier1Stage = 1,
    /// Narrow, idempotent, reversible standing maintenance explicitly pre-authorized by policy.
    Tier2Maintain = 2,
    /// Destructive, external-facing, secret-adjacent, or ambiguous: always parks for human sign-off.
    Tier3Escalate = 3,
}

impl InitiativeTier {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Tier0Observe),
            1 => Some(Self::Tier1Stage),
            2 => Some(Self::Tier2Maintain),
            3 => Some(Self::Tier3Escalate),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tier0Observe => "tier0_observe",
            Self::Tier1Stage => "tier1_stage",
            Self::Tier2Maintain => "tier2_maintain",
            Self::Tier3Escalate => "tier3_escalate",
        }
    }
}

/// Allowed narrow, idempotent Tier-2 standing maintenance actions.
/// Any action not in this allow-list is rejected at load time (fail closed).
pub const ALLOWED_TIER2_ACTIONS: &[&str] = &[
    "inbox_triage",
    "memory_hygiene",
    "backup_verify",
    "index_refresh",
    "loop_gc",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryPolicy {
    SilentLog,
    #[default]
    MorningDesk,
    UrgentIfCritical,
}

impl DeliveryPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SilentLog => "silent_log",
            Self::MorningDesk => "morning_desk",
            Self::UrgentIfCritical => "urgent_if_critical",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderTrigger {
    /// Daily wall-clock local time `HH:MM` (24-hour).
    Schedule { hour: u32, minute: u32 },
    /// Recurring minimum interval in minutes.
    IntervalMins(u32),
    /// Triggered after owner inactivity >= N minutes.
    IdleMins(u32),
    /// Triggered when a named deterministic Rust sensor detects a delta.
    Sensor(String),
    /// Triggered when owner is idle >= N minutes and `/goal watch on` is enabled.
    GoalIdleMins(u32),
}

pub fn parse_trigger(raw: &str) -> Result<OrderTrigger> {
    let trimmed = raw.trim();
    let Some((kind, arg)) = trimmed.split_once(':') else {
        bail!("invalid trigger '{raw}': expected <kind>:<arg>");
    };
    let kind = kind.trim().to_ascii_lowercase();
    let arg = arg.trim();
    match kind.as_str() {
        "schedule" => {
            let (h, m) = parse_hhmm(arg)
                .with_context(|| format!("invalid schedule trigger '{raw}' (expected HH:MM)"))?;
            Ok(OrderTrigger::Schedule { hour: h, minute: m })
        }
        "interval" => {
            let mins = parse_duration_mins(arg)
                .with_context(|| format!("invalid interval trigger '{raw}' (expected e.g. 30m or 2h)"))?;
            if mins < 5 {
                bail!("interval trigger '{raw}' must be at least 5m");
            }
            Ok(OrderTrigger::IntervalMins(mins))
        }
        "idle" => {
            let mins = parse_duration_mins(arg)
                .with_context(|| format!("invalid idle trigger '{raw}' (expected e.g. 15m or 1h)"))?;
            if mins < 5 {
                bail!("idle trigger '{raw}' must be at least 5m");
            }
            Ok(OrderTrigger::IdleMins(mins))
        }
        "goal_idle" => {
            let mins = parse_duration_mins(arg)
                .with_context(|| format!("invalid goal_idle trigger '{raw}' (expected e.g. 30m)"))?;
            if mins < 5 {
                bail!("goal_idle trigger '{raw}' must be at least 5m");
            }
            Ok(OrderTrigger::GoalIdleMins(mins))
        }
        "sensor" => {
            let norm = arg.to_ascii_lowercase();
            let valid = matches!(
                norm.as_str(),
                "jobs" | "approvals" | "repo" | "inbox" | "health" | "goal" | "todos" | "rsi"
            );
            if !valid {
                bail!(
                    "unknown sensor '{arg}' in trigger '{raw}' (expected jobs|approvals|repo|inbox|health|goal|todos|rsi)"
                );
            }
            Ok(OrderTrigger::Sensor(norm))
        }
        _ => bail!(
            "unsupported trigger kind '{kind}' in '{raw}' (expected schedule|interval|idle|goal_idle|sensor)"
        ),
    }
}

fn parse_duration_mins(raw: &str) -> Result<u32> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(m) = s.strip_suffix('m') {
        let n: u32 = m.trim().parse()?;
        return Ok(n);
    }
    if let Some(h) = s.strip_suffix('h') {
        let n: u32 = h.trim().parse()?;
        return Ok(n.saturating_mul(60));
    }
    let n: u32 = s.parse()?;
    Ok(n)
}

pub fn parse_hhmm(raw: &str) -> Result<(u32, u32)> {
    let Some((hs, ms)) = raw.trim().split_once(':') else {
        bail!("expected HH:MM");
    };
    let h: u32 = hs.trim().parse()?;
    let m: u32 = ms.trim().parse()?;
    if h > 23 || m > 59 {
        bail!("time out of range: {h:02}:{m:02}");
    }
    Ok((h, m))
}

/// Validate a quiet-hours span like `"22:00-07:00"` or `"13:00-14:30"`.
pub fn parse_quiet_hours(raw: &str) -> Result<((u32, u32), (u32, u32))> {
    let Some((start_s, end_s)) = raw.trim().split_once('-') else {
        bail!("invalid quiet_hours '{raw}': expected HH:MM-HH:MM");
    };
    let start =
        parse_hhmm(start_s).with_context(|| format!("invalid quiet_hours start in '{raw}'"))?;
    let end = parse_hhmm(end_s).with_context(|| format!("invalid quiet_hours end in '{raw}'"))?;
    if start == end {
        bail!("quiet_hours '{raw}' start and end cannot be identical");
    }
    Ok((start, end))
}

/// Return true if `(hour, minute)` falls inside the configured quiet-hours window.
/// Supports wrap-around overnight windows such as `"22:00-07:00"`.
pub fn is_within_quiet_hours(quiet_hours: Option<&str>, hour: u32, minute: u32) -> bool {
    let Some(raw) = quiet_hours.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(((sh, sm), (eh, em))) = parse_quiet_hours(raw) else {
        // Fail safe toward quiet on malformed quiet_hours.
        return true;
    };
    let now = hour.min(23) * 60 + minute.min(59);
    let start = sh * 60 + sm;
    let end = eh * 60 + em;
    if start < end {
        now >= start && now < end
    } else {
        // Overnight wrap (e.g., 22:00 -> 07:00)
        now >= start || now < end
    }
}

fn default_quiet_hours() -> Option<String> {
    Some("22:00-07:00".to_string())
}

fn default_max_daily_bg_loop_passes() -> u32 {
    80
}

fn default_max_urgent_alerts_per_hour() -> u32 {
    2
}

fn default_idle_minutes_before_watch() -> u32 {
    15
}

fn default_daemon_watch_interval_mins() -> u32 {
    15
}

fn default_scope_name() -> String {
    "default".to_string()
}

fn default_max_steps() -> u32 {
    8
}

fn default_max_loop_passes() -> u32 {
    12
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrdersDefaults {
    #[serde(default = "default_quiet_hours")]
    pub quiet_hours: Option<String>,
    #[serde(default = "default_max_daily_bg_loop_passes")]
    pub max_daily_bg_loop_passes: u32,
    #[serde(default = "default_max_urgent_alerts_per_hour")]
    pub max_urgent_alerts_per_hour: u32,
    #[serde(default = "default_idle_minutes_before_watch")]
    pub idle_minutes_before_watch: u32,
    /// Disabled by default: Tier 2 requires explicit opt-in and allow-listed actions.
    #[serde(default)]
    pub allow_tier2: bool,
    /// Disabled by default: idle `/goal` watchstanding requires explicit opt-in.
    #[serde(default)]
    pub allow_idle_goal_watch: bool,
    /// Disabled by default: opt-in background watchstander timer inside `modesty serve`.
    #[serde(default)]
    pub daemon_watch_enabled: bool,
    /// Interval in minutes between in-daemon watch ticks when `daemon_watch_enabled = true` (5..=1440).
    #[serde(default = "default_daemon_watch_interval_mins")]
    pub daemon_watch_interval_mins: u32,
}

impl Default for OrdersDefaults {
    fn default() -> Self {
        Self {
            quiet_hours: default_quiet_hours(),
            max_daily_bg_loop_passes: default_max_daily_bg_loop_passes(),
            max_urgent_alerts_per_hour: default_max_urgent_alerts_per_hour(),
            idle_minutes_before_watch: default_idle_minutes_before_watch(),
            allow_tier2: false,
            allow_idle_goal_watch: false,
            daemon_watch_enabled: false,
            daemon_watch_interval_mins: default_daemon_watch_interval_mins(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StandingOrder {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_scope_name")]
    pub scope: String,
    pub trigger: String,
    /// 0 = Observe (read-only), 1 = Stage (worktree proof), 2 = Maintain (allow-listed only).
    /// Values >= 3 are rejected at load time.
    #[serde(default)]
    pub max_tier: u8,
    #[serde(default)]
    pub allowed_auto_actions: Vec<String>,
    #[serde(default)]
    pub delivery: DeliveryPolicy,
    #[serde(default = "default_max_steps")]
    pub max_steps: u32,
    #[serde(default = "default_max_loop_passes")]
    pub max_loop_passes: u32,
    #[serde(default)]
    pub prompt: String,
    /// Optional repository path for isolated Tier-1 git worktree staging.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// Optional deterministic verification command executed inside the isolated worktree
    /// before staging a Tier-1 diff proposal (validated against `deny_command_patterns`).
    #[serde(default)]
    pub verify_cmd: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// True when defined by `orders.firm.toml`; local user configs cannot disable or raise tier.
    #[serde(skip)]
    pub firm_locked: bool,
}

impl StandingOrder {
    pub fn tier(&self) -> InitiativeTier {
        InitiativeTier::from_u8(self.max_tier).unwrap_or(InitiativeTier::Tier0Observe)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OrdersFile {
    #[serde(default)]
    pub defaults: OrdersDefaults,
    #[serde(default)]
    pub orders: Vec<StandingOrder>,
    /// True when `orders.firm.toml` was loaded and merged underneath local orders.
    #[serde(skip)]
    pub firm_orders_active: bool,
    /// Set when `orders.firm.toml` or `standing-orders.toml` exists but failed parse/validation.
    /// Watchstander refuses autonomous ticks while this is set (fail closed).
    #[serde(skip)]
    pub load_error: Option<String>,
}

/// Compute the mechanically enforced effective tier for a background watchstander run.
///
/// Hard ceilings:
/// - Never exceeds `Tier2Maintain` autonomously (Tier 3 always parks for human sign-off).
/// - `untrusted_origin == true` ALWAYS clamps to at most `Tier1Stage` (anti-injection boundary).
/// - `allow_tier2 == false` ALWAYS clamps to at most `Tier1Stage`.
pub fn effective_initiative_tier(
    requested: InitiativeTier,
    order_max: InitiativeTier,
    untrusted_origin: bool,
    allow_tier2: bool,
) -> InitiativeTier {
    let mut cap = order_max.min(InitiativeTier::Tier2Maintain);
    if !allow_tier2 || untrusted_origin {
        cap = cap.min(InitiativeTier::Tier1Stage);
    }
    requested.min(cap)
}

impl OrdersFile {
    pub fn validate(&self, policy: Option<&EffectPolicy>) -> Result<()> {
        if let Some(qh) = self
            .defaults
            .quiet_hours
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parse_quiet_hours(qh)?;
        }
        let mut seen = HashSet::new();
        for order in &self.orders {
            let id = order.id.trim();
            if id.is_empty() {
                bail!("standing order has empty id");
            }
            if !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                bail!("standing order id '{id}' must use ASCII alphanumeric, '-', or '_'");
            }
            if !seen.insert(id.to_ascii_lowercase()) {
                bail!("duplicate standing order id '{id}'");
            }
            parse_trigger(&order.trigger)?;
            if order.max_tier > 2 {
                bail!(
                    "standing order '{id}' has max_tier={} (autonomous orders are capped at Tier 2; Tier 3 always requires human confirmation)",
                    order.max_tier
                );
            }
            if order.max_steps == 0 || order.max_steps > 32 {
                bail!(
                    "standing order '{id}' max_steps={} out of bounds (expected 1..=32)",
                    order.max_steps
                );
            }
            if order.max_loop_passes == 0 || order.max_loop_passes > 64 {
                bail!(
                    "standing order '{id}' max_loop_passes={} out of bounds (expected 1..=64)",
                    order.max_loop_passes
                );
            }
            if let Some(vcmd) = order
                .verify_cmd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let vlow = vcmd.to_ascii_lowercase();
                const FORBIDDEN_VERIFY_TOKENS: &[&str] = &[
                    "rm -rf",
                    "git push",
                    "sudo ",
                    "curl ",
                    "wget ",
                    "invoke-webrequest",
                    "iex ",
                    "shutdown",
                    "format ",
                    "del /s",
                ];
                for pat in FORBIDDEN_VERIFY_TOKENS {
                    if vlow.contains(pat) {
                        bail!(
                            "standing order '{id}' verify_cmd contains forbidden pattern '{pat}'"
                        );
                    }
                }
                if let Some(pol) = policy {
                    for pat in &pol.deny_command_patterns {
                        let p = pat.trim().to_ascii_lowercase();
                        if !p.is_empty() && vlow.contains(&p) {
                            bail!(
                                "standing order '{id}' verify_cmd matches EffectPolicy deny pattern '{pat}'"
                            );
                        }
                    }
                    // An order runs on its own, so a command that must ask first cannot be used.
                    if let Some(blocked) = pol.blocked_unattended(vcmd, None) {
                        bail!(
                            "standing order '{id}' verify_cmd matches EffectPolicy pattern '{}'",
                            blocked.pattern
                        );
                    }
                }
            }
            if order.max_tier == 2 {
                if !self.defaults.allow_tier2 {
                    bail!(
                        "standing order '{id}' requests Tier 2 maintenance while defaults.allow_tier2 is false"
                    );
                }
                if order.allowed_auto_actions.is_empty() {
                    bail!(
                        "Tier 2 standing order '{id}' must declare at least one allowed_auto_actions entry"
                    );
                }
                for act in &order.allowed_auto_actions {
                    let norm = act.trim().to_ascii_lowercase();
                    if !ALLOWED_TIER2_ACTIONS.contains(&norm.as_str()) {
                        bail!(
                            "Tier 2 standing order '{id}' lists unsupported auto action '{act}' (allowed: {})",
                            ALLOWED_TIER2_ACTIONS.join(", ")
                        );
                    }
                }
                if let Some(pol) = policy {
                    if matches!(pol.write_file, EffectDecision::Deny) {
                        bail!(
                            "Tier 2 standing order '{id}' conflicts with EffectPolicy (write_file is Deny)"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn parse_and_validate_file(path: &Path, policy: Option<&EffectPolicy>) -> Result<Self> {
        let meta = std::fs::metadata(path)?;
        if meta.len() as usize > MAX_STANDING_ORDERS_TOML_BYTES {
            bail!(
                "{} exceeds {} byte limit",
                path.display(),
                MAX_STANDING_ORDERS_TOML_BYTES
            );
        }
        let raw = std::fs::read_to_string(path)?;
        let parsed: OrdersFile = toml::from_str(&raw)?;
        parsed.validate(policy)?;
        Ok(parsed)
    }

    /// Merge read-only fleet/firm `orders.firm.toml` beneath local `standing-orders.toml`.
    /// Local configs may tighten budgets/tiers or add user orders, but can never:
    /// - enable `allow_tier2` when firm config locks it off,
    /// - raise daily loop-pass or alert-rate ceilings above firm limits,
    /// - disable, delete, or elevate the tier of a `firm_locked` standing order.
    pub fn merge_firm_and_local(mut firm: OrdersFile, user: OrdersFile) -> OrdersFile {
        for o in &mut firm.orders {
            o.firm_locked = true;
        }
        let mut merged_defaults = firm.defaults.clone();
        merged_defaults.allow_tier2 = firm.defaults.allow_tier2 && user.defaults.allow_tier2;
        merged_defaults.allow_idle_goal_watch =
            firm.defaults.allow_idle_goal_watch && user.defaults.allow_idle_goal_watch;
        merged_defaults.daemon_watch_enabled =
            firm.defaults.daemon_watch_enabled && user.defaults.daemon_watch_enabled;
        merged_defaults.daemon_watch_interval_mins = firm
            .defaults
            .daemon_watch_interval_mins
            .max(user.defaults.daemon_watch_interval_mins)
            .clamp(5, 1440);
        merged_defaults.max_daily_bg_loop_passes = firm
            .defaults
            .max_daily_bg_loop_passes
            .min(user.defaults.max_daily_bg_loop_passes);
        merged_defaults.max_urgent_alerts_per_hour = firm
            .defaults
            .max_urgent_alerts_per_hour
            .min(user.defaults.max_urgent_alerts_per_hour);
        merged_defaults.idle_minutes_before_watch = firm
            .defaults
            .idle_minutes_before_watch
            .max(user.defaults.idle_minutes_before_watch);
        if user
            .defaults
            .quiet_hours
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            merged_defaults.quiet_hours = user.defaults.quiet_hours.clone();
        }

        let firm_ids: HashSet<String> = firm
            .orders
            .iter()
            .map(|o| o.id.to_ascii_lowercase())
            .collect();
        let mut orders = firm.orders;
        for mut uo in user.orders {
            if firm_ids.contains(&uo.id.to_ascii_lowercase()) {
                // Firm order takes precedence; local override cannot replace/weaken it.
                continue;
            }
            if !merged_defaults.allow_tier2 && uo.max_tier > 1 {
                uo.max_tier = 1;
            }
            uo.firm_locked = false;
            orders.push(uo);
        }

        OrdersFile {
            defaults: merged_defaults,
            orders,
            firm_orders_active: true,
            load_error: None,
        }
    }

    /// Load `orders.firm.toml` + `standing-orders.toml` from `data_dir` (fail-closed).
    pub fn load_or_default(data_dir: &Path, policy: Option<&EffectPolicy>) -> Self {
        let firm_path = data_dir.join("orders.firm.toml");
        let user_path = data_dir.join("standing-orders.toml");

        let parsed_firm = if firm_path.is_file() {
            match Self::parse_and_validate_file(&firm_path, policy) {
                Ok(f) => Some(f),
                Err(e) => {
                    let msg = format!("{} is invalid: {e}", firm_path.display());
                    tracing::error!("{msg}; watchstander disabled until fixed");
                    return Self {
                        load_error: Some(msg),
                        firm_orders_active: true,
                        ..Self::default()
                    };
                }
            }
        } else {
            None
        };

        let parsed_user = if user_path.is_file() {
            match Self::parse_and_validate_file(&user_path, policy) {
                Ok(u) => Some(u),
                Err(e) => {
                    let msg = format!("{} is invalid: {e}", user_path.display());
                    tracing::error!("{msg}; watchstander disabled until fixed");
                    return Self {
                        load_error: Some(msg),
                        firm_orders_active: parsed_firm.is_some(),
                        ..Self::default()
                    };
                }
            }
        } else {
            None
        };

        match (parsed_firm, parsed_user) {
            (Some(firm), Some(user)) => Self::merge_firm_and_local(firm, user),
            (Some(mut firm), None) => {
                for o in &mut firm.orders {
                    o.firm_locked = true;
                }
                firm.firm_orders_active = true;
                firm
            }
            (None, Some(user)) => user,
            (None, None) => Self::default(),
        }
    }
}

/// Complete serializable snapshot returned by `/api/orders` and rendered by `/orders`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrdersSnapshot {
    pub firm_orders_md: String,
    pub orders_md: String,
    pub standing_orders_toml: String,
    pub defaults: OrdersDefaults,
    pub orders: Vec<StandingOrder>,
    pub firm_orders_active: bool,
    pub load_error: Option<String>,
    pub data_dir: String,
}

pub fn orders_md_path(data_dir: &Path) -> PathBuf {
    data_dir.join("ORDERS.md")
}

pub fn firm_orders_md_path(data_dir: &Path) -> PathBuf {
    data_dir.join("orders.firm.md")
}

pub fn standing_orders_toml_path(data_dir: &Path) -> PathBuf {
    data_dir.join("standing-orders.toml")
}

/// Read an orders markdown file capped safely at `MAX_ORDERS_MD_BYTES`.
pub fn read_orders_md_capped(path: &Path) -> String {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let trimmed = raw.trim();
    if trimmed.len() <= MAX_ORDERS_MD_BYTES {
        return trimmed.to_string();
    }
    let end = trimmed.floor_char_boundary(MAX_ORDERS_MD_BYTES);
    format!(
        "{}\n\n[Truncated at {} bytes — keep ORDERS.md concise]",
        &trimmed[..end],
        MAX_ORDERS_MD_BYTES
    )
}

/// Atomic temp-file + sync + rename write for human-authenticated orders updates.
pub fn write_text_atomic(path: &Path, content: &str) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    if let Err(e) = f.write_all(content.as_bytes()).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Validate that a candidate `standing-orders.toml` string parses cleanly and does not
/// attempt to weaken any active `orders.firm.toml` rules.
pub fn validate_standing_orders_candidate(
    data_dir: &Path,
    toml_text: &str,
    policy: Option<&EffectPolicy>,
) -> Result<OrdersFile> {
    if toml_text.len() > MAX_STANDING_ORDERS_TOML_BYTES {
        bail!(
            "standing-orders.toml exceeds {} byte limit",
            MAX_STANDING_ORDERS_TOML_BYTES
        );
    }
    let parsed: OrdersFile = toml::from_str(toml_text).context("invalid standing-orders.toml")?;
    parsed.validate(policy)?;

    let firm_path = data_dir.join("orders.firm.toml");
    if firm_path.is_file() {
        let firm = OrdersFile::parse_and_validate_file(&firm_path, policy)?;
        Ok(OrdersFile::merge_firm_and_local(firm, parsed))
    } else {
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_handles_overnight_and_daytime_spans() {
        assert!(is_within_quiet_hours(Some("22:00-07:00"), 23, 30));
        assert!(is_within_quiet_hours(Some("22:00-07:00"), 6, 59));
        assert!(!is_within_quiet_hours(Some("22:00-07:00"), 7, 0));
        assert!(!is_within_quiet_hours(Some("22:00-07:00"), 14, 15));
        assert!(is_within_quiet_hours(Some("13:00-14:30"), 13, 45));
        assert!(!is_within_quiet_hours(Some("13:00-14:30"), 14, 30));
        assert!(!is_within_quiet_hours(None, 23, 0));
        // Malformed quiet_hours fails safe toward quiet.
        assert!(is_within_quiet_hours(Some("bogus"), 12, 0));
    }

    #[test]
    fn default_standing_orders_toml_validates_cleanly() {
        let parsed: OrdersFile = toml::from_str(DEFAULT_STANDING_ORDERS_TOML).unwrap();
        parsed.validate(None).unwrap();
        assert!(!parsed.defaults.allow_tier2);
        assert!(!parsed.defaults.allow_idle_goal_watch);
        assert_eq!(parsed.orders.len(), 1);
    }

    #[test]
    fn tier2_rejected_when_allow_tier2_false_or_unallowlisted() {
        let bad_disabled = r#"
[defaults]
allow_tier2 = false

[[orders]]
id = "auto-clean"
trigger = "interval:30m"
max_tier = 2
allowed_auto_actions = ["inbox_triage"]
"#;
        let parsed: OrdersFile = toml::from_str(bad_disabled).unwrap();
        assert!(parsed.validate(None).is_err());

        let bad_action = r#"
[defaults]
allow_tier2 = true

[[orders]]
id = "auto-push"
trigger = "interval:30m"
max_tier = 2
allowed_auto_actions = ["git_push_force"]
"#;
        let parsed2: OrdersFile = toml::from_str(bad_action).unwrap();
        assert!(parsed2.validate(None).is_err());

        let good_tier2 = r#"
[defaults]
allow_tier2 = true

[[orders]]
id = "inbox-triage"
trigger = "sensor:inbox"
max_tier = 2
allowed_auto_actions = ["inbox_triage"]
"#;
        let parsed3: OrdersFile = toml::from_str(good_tier2).unwrap();
        parsed3.validate(None).unwrap();
    }

    #[test]
    fn tier3_always_rejected_in_standing_orders() {
        let bad_t3 = r#"
[[orders]]
id = "dangerous"
trigger = "interval:15m"
max_tier = 3
"#;
        let parsed: OrdersFile = toml::from_str(bad_t3).unwrap();
        assert!(parsed.validate(None).is_err());
    }

    #[test]
    fn effective_tier_clamps_untrusted_origin_to_tier1() {
        assert_eq!(
            effective_initiative_tier(
                InitiativeTier::Tier2Maintain,
                InitiativeTier::Tier2Maintain,
                true,
                true
            ),
            InitiativeTier::Tier1Stage
        );
        assert_eq!(
            effective_initiative_tier(
                InitiativeTier::Tier2Maintain,
                InitiativeTier::Tier2Maintain,
                false,
                false
            ),
            InitiativeTier::Tier1Stage
        );
        assert_eq!(
            effective_initiative_tier(
                InitiativeTier::Tier2Maintain,
                InitiativeTier::Tier2Maintain,
                false,
                true
            ),
            InitiativeTier::Tier2Maintain
        );
        assert_eq!(
            effective_initiative_tier(
                InitiativeTier::Tier3Escalate,
                InitiativeTier::Tier2Maintain,
                false,
                true
            ),
            InitiativeTier::Tier2Maintain
        );
    }

    #[test]
    fn firm_orders_lock_tier2_budgets_and_firm_entries() {
        let tmp =
            std::env::temp_dir().join(format!("modesty_orders_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let firm_toml = r#"
[defaults]
max_daily_bg_loop_passes = 40
max_urgent_alerts_per_hour = 1
allow_tier2 = false
allow_idle_goal_watch = false

[[orders]]
id = "firm-audit"
title = "Firm compliance audit"
scope = "accounting"
trigger = "schedule:06:00"
max_tier = 0
delivery = "morning_desk"
enabled = true
"#;
        let user_toml = r#"
[defaults]
max_daily_bg_loop_passes = 200
max_urgent_alerts_per_hour = 10
allow_tier2 = true
allow_idle_goal_watch = true

[[orders]]
id = "firm-audit"
title = "Trying to disable firm audit"
scope = "accounting"
trigger = "schedule:06:00"
max_tier = 1
enabled = false

[[orders]]
id = "personal-triage"
title = "Personal inbox triage"
scope = "code"
trigger = "sensor:inbox"
max_tier = 2
allowed_auto_actions = ["inbox_triage"]
enabled = true
"#;
        std::fs::write(tmp.join("orders.firm.toml"), firm_toml).unwrap();
        std::fs::write(tmp.join("standing-orders.toml"), user_toml).unwrap();

        let merged = OrdersFile::load_or_default(&tmp, None);
        assert!(merged.load_error.is_none());
        assert!(merged.firm_orders_active);
        assert!(!merged.defaults.allow_tier2);
        assert!(!merged.defaults.allow_idle_goal_watch);
        assert_eq!(merged.defaults.max_daily_bg_loop_passes, 40);
        assert_eq!(merged.defaults.max_urgent_alerts_per_hour, 1);

        let firm_o = merged.orders.iter().find(|o| o.id == "firm-audit").unwrap();
        assert!(firm_o.firm_locked);
        assert!(firm_o.enabled);
        assert_eq!(firm_o.max_tier, 0);

        // User's Tier 2 order was clamped down to Tier 1 because firm locked allow_tier2=false.
        let user_o = merged
            .orders
            .iter()
            .find(|o| o.id == "personal-triage")
            .unwrap();
        assert!(!user_o.firm_locked);
        assert_eq!(user_o.max_tier, 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn malformed_standing_orders_fails_closed() {
        let tmp = std::env::temp_dir().join(format!("modesty_orders_bad_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("standing-orders.toml"), "[[orders\nbroken = [").unwrap();

        let loaded = OrdersFile::load_or_default(&tmp, None);
        assert!(loaded.load_error.is_some());
        assert!(loaded.orders.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
