//! Durable long-running jobs (brief: `docs/long-running-tasks-brief.md`).
//!
//! Design invariants (settled decisions, brief §3 + §5 amendments):
//! - The append-only journal (`events` + `narrative` tables in `jobs.db`,
//!   SQLite WAL) is the ONLY source of truth. The job record is a derived
//!   cache that can be rebuilt from the journal at any time; checkpoints are
//!   hints validated against the journal tail before use.
//! - Every executor write is fenced by a lease epoch. A stalled owner whose
//!   lease was taken over can no longer write (fencing token, amendment 5.1).
//! - Side-effecting steps carry stable idempotency keys (`job_id:step_id`)
//!   presented to downstream sinks; recovery verifies the effect in the world
//!   before deciding to re-execute. Unsafe steps are never silently re-run.
//! - The worker may only flip a `passes` field: verification results can only
//!   be journaled by an actor with the Verifier role (amendment 5.3).
//! - Jobs pin model weights / quantization / loop config / engine build /
//!   plan schema at creation. A version change across resume invalidates KV
//!   checkpoint hints and blocks until explicitly re-pinned (amendment 5.4).
//! - Narrative entries are stored verbatim and never summarized; only a
//!   bounded hot tier is surfaced for context (amendment 5.5). Entries can be
//!   superseded (append-only storage, superseding semantics, amendment 5.6).
//! - Budgets are denominated in steps, wall-clock, and loop-passes
//!   (amendment 5.7), never tokens alone.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub mod api;
pub mod scheduler;
pub mod store;
pub mod worker;

pub use api::*;
pub use scheduler::*;
pub use store::*;
pub use worker::*;

pub const JOB_SCHEMA_VERSION: i64 = 1;
pub const PLAN_SCHEMA_VERSION: u32 = 1;
/// Hard bound on narrative entries per job. Overflow parks the job and is
/// reported; entries are never silently dropped (brief §3).
pub const MAX_NARRATIVE_ENTRIES: i64 = 500;
/// Default lease TTL for a job executor.
pub const DEFAULT_LEASE_TTL_MS: i64 = 30_000;
/// Advisory sub-horizon (minutes): plans estimating longer than this without
/// decomposition get a `decomposition_advisory` journal event (amendment 5.2).
pub const SUB_HORIZON_MINUTES: u64 = 60;

// ---------------------------------------------------------------------------
// Actors and fencing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorRole {
    Worker,
    Verifier,
    Scheduler,
    Human,
    System,
    Subagent,
}

impl ActorRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            ActorRole::Worker => "worker",
            ActorRole::Verifier => "verifier",
            ActorRole::Scheduler => "scheduler",
            ActorRole::Human => "human",
            ActorRole::System => "system",
            ActorRole::Subagent => "subagent",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "worker" => Some(ActorRole::Worker),
            "verifier" => Some(ActorRole::Verifier),
            "scheduler" => Some(ActorRole::Scheduler),
            "human" => Some(ActorRole::Human),
            "system" => Some(ActorRole::System),
            "subagent" => Some(ActorRole::Subagent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Actor {
    pub id: String,
    pub role: ActorRole,
}

impl Actor {
    pub fn new(id: impl Into<String>, role: ActorRole) -> Self {
        Self {
            id: id.into(),
            role,
        }
    }
}

/// Fencing token presented on every executor write. The journal rejects a
/// write whose (owner, epoch) does not match the current lease row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fence {
    pub owner: String,
    pub epoch: i64,
}

/// Which actor roles may append a given event kind. This is the verifier
/// isolation boundary: a Worker can never journal a verification result, an
/// approval, or a handoff return, no matter what it claims.
pub(crate) fn kind_allowed_roles(kind: &str) -> Option<&'static [ActorRole]> {
    use ActorRole::*;
    Some(match kind {
        "verification_result" => &[Verifier],
        "approval_granted" | "approval_denied" => &[Human],
        "control_set" => &[Human, System, Scheduler],
        "handoff_returned" => &[Subagent, System],
        "scheduler_heartbeat" => &[Scheduler, System],
        _ => return None, // unrestricted kinds: any role may append
    })
}

// ---------------------------------------------------------------------------
// Plan model (strict JSON artifacts; amendment 5.7)
// ---------------------------------------------------------------------------

/// Generate a process-unique lease owner id so two concurrent invocations of
/// the same CLI/scheduler binary can never share an owner string and collide
/// on the same lease epoch.
pub fn unique_owner(prefix: &str) -> String {
    let short = Uuid::new_v4().simple().to_string();
    format!("{prefix}:{}:{}", std::process::id(), &short[..8])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionPin {
    pub weights_id: String,
    pub quantization: String,
    pub loop_config: String,
    pub engine_build: String,
    pub plan_schema: u32,
    /// Inference engine identifier (e.g. `"kiln"`, `"basalt"`, `"remote"`).
    /// Empty for legacy v1 plans that did not record engine identity.
    #[serde(default)]
    pub engine: String,
    /// Content hash of the base model pack (e.g. Kiln `BASALTMF` meta/weights digest).
    #[serde(default)]
    pub model_sha256: String,
    /// Active Kiln surgical RSI overlay pin (e.g. `"0:base"` or `"3:rsi-20261203"`).
    /// Pinning this allows `X-Kiln-Overlay` routing across zero-restart promotions.
    #[serde(default)]
    pub overlay_id: String,
    /// Active loop schedule mode (e.g. `"exact"`, `"contrastive"`, `"pass2"`).
    #[serde(default)]
    pub loop_mode: String,
    /// Active KV compaction policy (e.g. `"res2"`, `"fp8"`, `"shared"`).
    #[serde(default)]
    pub kv_compaction: String,
}

/// Input parameters for constructing a Kiln-native [`VersionPin`].
#[derive(Debug, Clone, Copy)]
pub struct KilnVersionPin<'a> {
    pub engine_build: &'a str,
    pub weights_id: &'a str,
    pub model_sha256: &'a str,
    pub overlay_id: &'a str,
    pub loop_config: &'a str,
    pub loop_mode: &'a str,
    pub quantization: &'a str,
    pub kv_compaction: &'a str,
}

impl VersionPin {
    /// Pin for the code in this binary. Weights / loop config default to
    /// "unknown" and are supplied by the caller when known; an "unknown"
    /// field never silently matches a known one on resume.
    pub fn current(
        engine_build: &str,
        weights_id: &str,
        loop_config: &str,
        quantization: &str,
    ) -> Self {
        Self {
            weights_id: weights_id.to_string(),
            quantization: quantization.to_string(),
            loop_config: loop_config.to_string(),
            engine_build: engine_build.to_string(),
            plan_schema: PLAN_SCHEMA_VERSION,
            engine: String::new(),
            model_sha256: String::new(),
            overlay_id: String::new(),
            loop_mode: String::new(),
            kv_compaction: String::new(),
        }
    }

    /// Construct a full Kiln-native version pin including overlay, loop mode,
    /// KV compaction mode, and base pack digest.
    pub fn for_kiln(spec: KilnVersionPin<'_>) -> Self {
        Self {
            weights_id: spec.weights_id.to_string(),
            quantization: spec.quantization.to_string(),
            loop_config: spec.loop_config.to_string(),
            engine_build: spec.engine_build.to_string(),
            plan_schema: PLAN_SCHEMA_VERSION,
            engine: "kiln".to_string(),
            model_sha256: spec.model_sha256.to_string(),
            overlay_id: spec.overlay_id.to_string(),
            loop_mode: spec.loop_mode.to_string(),
            kv_compaction: spec.kv_compaction.to_string(),
        }
    }

    /// Build a `VersionPin` from a live `/v1/status` JSON response emitted by
    /// Kiln, Basalt, or another compatible local inference server.
    pub fn from_status_json(engine_build: &str, status: &Value) -> Result<Self> {
        let engine = status
            .get("engine")
            .and_then(|v| v.as_str())
            .unwrap_or("basalt")
            .to_string();
        let weights_id = status
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("/v1/status payload missing non-empty 'model' field"))?
            .to_string();
        let kiln = status.get("kiln");
        let model_sha256 = kiln
            .and_then(|k| k.get("model_sha256"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let loop_config = kiln
            .and_then(|k| k.get("loop_config"))
            .and_then(|v| v.as_str())
            .unwrap_or("core6-18/passes3")
            .to_string();
        let quantization = kiln
            .and_then(|k| k.get("quantization"))
            .and_then(|v| v.as_str())
            .unwrap_or("nvfp4")
            .to_string();
        let loop_mode = kiln
            .and_then(|k| k.get("default_loop_mode"))
            .and_then(|v| v.as_str())
            .unwrap_or(if engine == "kiln" { "exact" } else { "" })
            .to_string();
        let kv_compaction = kiln
            .and_then(|k| k.get("kv_compaction"))
            .and_then(|v| v.as_str())
            .unwrap_or(if engine == "kiln" { "res2" } else { "" })
            .to_string();
        let overlay_id = kiln
            .and_then(|k| k.get("overlays"))
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|o| o.get("active_default").and_then(|b| b.as_bool()) == Some(true))
                    .or_else(|| arr.first())
            })
            .map(|o| {
                let id = o
                    .get("id")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "0".to_string());
                let tag = o.get("tag").and_then(|v| v.as_str()).unwrap_or("base");
                format!("{id}:{tag}")
            })
            .unwrap_or_default();

        Ok(Self {
            weights_id,
            quantization,
            loop_config,
            engine_build: engine_build.to_string(),
            plan_schema: PLAN_SCHEMA_VERSION,
            engine,
            model_sha256,
            overlay_id,
            loop_mode,
            kv_compaction,
        })
    }

    /// Names of fields that differ from `other` (empty = identical pin).
    pub fn diff_fields(&self, other: &VersionPin) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.weights_id != other.weights_id {
            out.push("weights_id");
        }
        if self.quantization != other.quantization {
            out.push("quantization");
        }
        if self.loop_config != other.loop_config {
            out.push("loop_config");
        }
        if self.engine_build != other.engine_build {
            out.push("engine_build");
        }
        if self.plan_schema != other.plan_schema {
            out.push("plan_schema");
        }
        if self.engine != other.engine {
            out.push("engine");
        }
        if self.model_sha256 != other.model_sha256 {
            out.push("model_sha256");
        }
        if self.overlay_id != other.overlay_id {
            out.push("overlay_id");
        }
        if self.loop_mode != other.loop_mode {
            out.push("loop_mode");
        }
        if self.kv_compaction != other.kv_compaction {
            out.push("kv_compaction");
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Budget {
    pub max_steps: u32,
    pub max_wall_secs: u64,
    /// Budget denominated in loop-passes (recurrent depth applications),
    /// not tokens (amendment 5.7).
    pub max_loop_passes: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_steps: 1_000,
            max_wall_secs: 8 * 3_600,
            max_loop_passes: 1_000_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StepClass {
    #[default]
    Plain,
    SideEffecting,
    ConfirmFirst,
    Speculable,
    Verify,
    Handoff,
    /// Agentic milestone: drives Modesty's turn loop (with Kiln priority /
    /// overlay / loop-mode headers and optional git worktree commit/rollback).
    AgentMilestone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Idempotency {
    /// The sink honors idempotency keys and dedupes on them.
    Keyed,
    /// The effect leaves a checkable done-marker trace in the world.
    DoneMarker,
    /// No protection: a crash mid-step blocks resume instead of re-running.
    #[default]
    Unsafe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExpirePolicy {
    /// Continue to the next step when a handoff never returns.
    #[default]
    Continue,
    /// Fail the job when a handoff never returns.
    FailJob,
    /// Retry the handoff once, then continue.
    RetryOnce,
}

/// World-state expectation checked by the verifier (never by the worker).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExpectSpec {
    /// File path relative to the job workdir (optional when verifying via command/git).
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub exists: bool,
    #[serde(default)]
    pub contains: Option<String>,
    #[serde(default)]
    pub equals: Option<String>,
    /// Forward-execution verification command run by the Verifier in workdir
    /// (must exit 0 to pass).
    #[serde(default)]
    pub command: Option<String>,
    /// Protected repo-relative paths/prefixes (e.g. `["tests/"]`) that the
    /// worker must NOT have modified since `base_git_sha`.
    #[serde(default)]
    pub immutable_paths: Vec<String>,
    /// Git commit SHA recorded at job start for `immutable_paths` diff checks.
    #[serde(default)]
    pub base_git_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepAction {
    Noop,
    SleepMs {
        ms: u64,
    },
    /// Keyed sink: appends `record` unless the idempotency key is already
    /// present in the file (models a downstream sink honoring keys).
    AppendRecord {
        path: String,
        record: String,
    },
    /// Non-deduping sink: appends unconditionally, but the effect drops a
    /// done-marker sidecar so recovery can detect it happened.
    AppendRaw {
        path: String,
        record: String,
    },
    WriteFile {
        path: String,
        content: String,
    },
    Shell {
        command: String,
    },
    Fail {
        message: String,
    },
    /// Agentic milestone executed by `ModestyRuntime`'s turn loop with Kiln
    /// background priority, pinned overlay, and optional post-milestone verify
    /// command + git worktree commit/rollback.
    AgentMilestone {
        prompt: String,
        #[serde(default = "default_milestone_turns")]
        max_turns: u32,
        #[serde(default)]
        loop_mode: Option<String>,
        #[serde(default)]
        readonly_tir: bool,
        #[serde(default)]
        verify_cmd: Option<String>,
    },
}

fn default_milestone_turns() -> u32 {
    8
}

impl StepAction {
    /// True if the action mutates durable world state.
    pub fn is_side_effecting(&self) -> bool {
        matches!(
            self,
            StepAction::AppendRecord { .. }
                | StepAction::AppendRaw { .. }
                | StepAction::WriteFile { .. }
                | StepAction::Shell { .. }
                | StepAction::AgentMilestone {
                    readonly_tir: false,
                    ..
                }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepSpec {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub class: StepClass,
    #[serde(default)]
    pub idempotency: Idempotency,
    pub action: StepAction,
    /// Loop-pass cost charged to the budget when this step completes.
    #[serde(default)]
    pub loop_passes: u64,
    #[serde(default)]
    pub est_ms: u64,
    /// Verify steps only: expectation the verifier checks against the world.
    #[serde(default)]
    pub expect: Option<ExpectSpec>,
    /// Handoff steps only: identity of the subagent worker lane.
    #[serde(default)]
    pub worker: String,
    /// Handoff steps only: time the subagent gets before expiry.
    #[serde(default)]
    pub handoff_ttl_ms: Option<i64>,
    #[serde(default)]
    pub on_expire: ExpirePolicy,
}

impl StepSpec {
    /// Every shell command this step would run.
    pub fn shell_commands(&self) -> impl Iterator<Item = &str> {
        let action = match &self.action {
            StepAction::Shell { command } => Some(command),
            StepAction::AgentMilestone { verify_cmd, .. } => verify_cmd.as_ref(),
            _ => None,
        };
        let check = self.expect.as_ref().and_then(|e| e.command.as_ref());
        action.into_iter().chain(check).map(String::as_str)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobPlan {
    pub schema: u32,
    pub goal: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    /// Working directory for step actions (absolute, or relative to the
    /// store's workdir root at run time).
    #[serde(default)]
    pub workdir: String,
    /// Optional git repository root for isolated per-job `git worktree`
    /// checkpoints & saga rollback.
    #[serde(default)]
    pub git_repo: Option<String>,
    /// Optional git base ref/SHA from which the job worktree was branched.
    #[serde(default)]
    pub git_base_ref: Option<String>,
    pub steps: Vec<StepSpec>,
    #[serde(default)]
    pub budget: Budget,
    pub pin: VersionPin,
    #[serde(default)]
    pub est_minutes: u64,
}

fn default_scope() -> String {
    "default".to_string()
}

impl JobPlan {
    pub fn validate(&self) -> Result<()> {
        if self.schema != PLAN_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported plan schema {} (this build understands {})",
                self.schema,
                PLAN_SCHEMA_VERSION
            );
        }
        if self.pin.plan_schema != self.schema {
            anyhow::bail!(
                "plan pin plan_schema {} does not match plan schema {}",
                self.pin.plan_schema,
                self.schema
            );
        }
        if self.steps.is_empty() {
            anyhow::bail!("plan has no steps");
        }
        let mut seen = HashSet::new();
        for (i, step) in self.steps.iter().enumerate() {
            if step.id.trim().is_empty() {
                anyhow::bail!("step {i} has an empty id");
            }
            if !seen.insert(step.id.clone()) {
                anyhow::bail!("duplicate step id '{}'", step.id);
            }
            match step.class {
                StepClass::Verify => {
                    if i != self.steps.len() - 1 {
                        anyhow::bail!("verify step '{}' must be the final step", step.id);
                    }
                    let Some(exp) = &step.expect else {
                        anyhow::bail!("verify step '{}' has no expect spec", step.id);
                    };
                    if exp.file.trim().is_empty()
                        && exp
                            .command
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty()
                        && exp.immutable_paths.is_empty()
                    {
                        anyhow::bail!(
                            "verify step '{}' expect spec must specify file, command, or immutable_paths",
                            step.id
                        );
                    }
                }
                StepClass::Speculable => {
                    // Speculable = read-only / revocable only (amendment 5.8).
                    if step.action.is_side_effecting() {
                        anyhow::bail!(
                            "speculable step '{}' uses a side-effecting action; speculable steps must be read-only/revocable",
                            step.id
                        );
                    }
                }
                StepClass::SideEffecting | StepClass::ConfirmFirst => {
                    match (&step.action, step.idempotency) {
                        (StepAction::AppendRecord { .. }, Idempotency::Keyed) => {}
                        (StepAction::AppendRecord { .. }, other) => {
                            anyhow::bail!(
                                "step '{}': AppendRecord is a keyed sink and requires idempotency=keyed (got {other:?})",
                                step.id
                            )
                        }
                        (StepAction::AppendRaw { .. }, Idempotency::DoneMarker) => {}
                        (StepAction::AppendRaw { .. }, other) => {
                            anyhow::bail!(
                                "step '{}': AppendRaw requires idempotency=done_marker (got {other:?})",
                                step.id
                            )
                        }
                        (StepAction::WriteFile { .. }, Idempotency::Unsafe) => {
                            anyhow::bail!(
                                "step '{}': WriteFile must declare keyed or done_marker idempotency",
                                step.id
                            )
                        }
                        (StepAction::Shell { .. }, Idempotency::Keyed) => {
                            anyhow::bail!(
                                "step '{}': a shell step cannot claim keyed idempotency (no sink honors the key)",
                                step.id
                            )
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            if step.class == StepClass::Handoff && step.handoff_ttl_ms.unwrap_or(0) <= 0 {
                anyhow::bail!("handoff step '{}' needs a positive handoff_ttl_ms", step.id);
            }
        }
        Ok(())
    }

    pub fn step(&self, id: &str) -> Option<&StepSpec> {
        self.steps.iter().find(|s| s.id == id)
    }
}

// ---------------------------------------------------------------------------
// Journal events and derived state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEvent {
    pub seq: i64,
    pub job_id: String,
    pub ts_ms: i64,
    pub actor_id: String,
    pub role: String,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    #[default]
    Run,
    Pause,
    StopAtCheckpoint,
    Kill,
}

impl Control {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "run" => Some(Control::Run),
            "pause" => Some(Control::Pause),
            "stop" | "stop_at_checkpoint" => Some(Control::StopAtCheckpoint),
            "kill" => Some(Control::Kill),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Control::Run => "run",
            Control::Pause => "pause",
            Control::StopAtCheckpoint => "stop_at_checkpoint",
            Control::Kill => "kill",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Started,
    EffectIntent,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepState {
    pub id: String,
    pub status: StepStatus,
    pub attempts: u32,
    pub recovered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Running,
    Paused,
    Stopped,
    AwaitingApproval,
    AwaitingVerification,
    AwaitingHandoff,
    Blocked,
    Completed,
    Failed,
    Killed,
    BudgetParked,
    NeedsAttention,
}

impl JobStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            JobStatus::Completed
                | JobStatus::Failed
                | JobStatus::Killed
                | JobStatus::Stopped
                | JobStatus::BudgetParked
                | JobStatus::NeedsAttention
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JobState {
    pub job_id: String,
    pub plan: JobPlan,
    pub status: JobStatus,
    pub control: Control,
    pub steps: Vec<StepState>,
    /// Index of the first step that is not Done (None = all done).
    pub current_step: Option<usize>,
    pub loop_passes_used: u64,
    pub steps_done: u32,
    pub created_ms: i64,
    /// Cumulative active step-execution wall time in milliseconds (excludes
    /// parked wait time such as overnight human approvals or pauses).
    pub active_wall_ms: i64,
    /// Timestamp when the currently in-flight step started, if any.
    pub in_flight_since_ms: Option<i64>,
    pub last_seq: i64,
    pub approvals: Vec<String>,
    pub denied: Vec<String>,
    pub verification_passes: Option<bool>,
    pub has_completion_report: bool,
    pub block_reason: Option<String>,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Stable idempotency key for a step (amendment 5.1): identical across
/// crashes, resumes, and owners, so a sink can dedupe on it.
pub fn idem_key(job_id: &str, step_id: &str) -> String {
    format!("{job_id}:{step_id}")
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Mutex;

    /// Pick a test command for the platform's job shell (sh on Unix,
    /// PowerShell on Windows); job steps run through build_shell_command.
    pub(crate) fn per_shell(sh: &str, powershell: &str) -> String {
        if cfg!(windows) {
            powershell.to_string()
        } else {
            sh.to_string()
        }
    }

    pub(crate) fn pin() -> VersionPin {
        VersionPin::current("engine-1", "weights-1", "loop-1", "nvfp4")
    }

    pub(crate) fn step(
        id: &str,
        class: StepClass,
        idem: Idempotency,
        action: StepAction,
    ) -> StepSpec {
        StepSpec {
            id: id.to_string(),
            title: id.to_string(),
            class,
            idempotency: idem,
            action,
            loop_passes: 1,
            est_ms: 0,
            expect: None,
            worker: String::new(),
            handoff_ttl_ms: None,
            on_expire: ExpirePolicy::Continue,
        }
    }

    pub(crate) fn plan(steps: Vec<StepSpec>) -> JobPlan {
        JobPlan {
            schema: PLAN_SCHEMA_VERSION,
            goal: "test goal".to_string(),
            scope: "default".to_string(),
            workdir: String::new(),
            git_repo: None,
            git_base_ref: None,
            steps,
            budget: Budget::default(),
            pin: pin(),
            est_minutes: 0,
        }
    }

    pub(crate) fn sys() -> Actor {
        Actor::new("test", ActorRole::System)
    }

    pub(crate) fn worker() -> Actor {
        Actor::new("worker-1", ActorRole::Worker)
    }

    #[derive(Default)]
    pub(crate) struct CountingEffector {
        counts: Mutex<HashMap<String, usize>>,
        inner: FsEffector,
    }

    impl CountingEffector {
        pub(crate) fn count(&self, step: &str) -> usize {
            *self.counts.lock().unwrap().get(step).unwrap_or(&0)
        }
    }

    impl Effector for CountingEffector {
        fn execute(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<()> {
            *self
                .counts
                .lock()
                .unwrap()
                .entry(step.id.clone())
                .or_default() += 1;
            self.inner.execute(step, ctx)
        }
        fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool {
            self.inner.effect_present(step, ctx)
        }
    }

    pub(crate) fn run_opts(dir: &Path) -> RunOptions {
        RunOptions::new("worker-1", dir.to_path_buf())
    }

    /// Simulate a crashed run: journal shows the step started and its effect
    /// intent recorded, but no completion.
    pub(crate) fn journal_crashed_step(store: &JobStore, job: &str, step_id: &str) {
        let lease = store.acquire_lease(job, "worker-1", 60_000).unwrap();
        let fence = Fence {
            owner: "worker-1".to_string(),
            epoch: lease.epoch,
        };
        store
            .append_event(
                job,
                &worker(),
                "step_started",
                json!({ "step": step_id }),
                Some(&fence),
            )
            .unwrap();
        store
            .append_event(
                job,
                &worker(),
                "step_effect_intent",
                json!({ "step": step_id, "key": idem_key(job, step_id) }),
                Some(&fence),
            )
            .unwrap();
        store.release_lease(job, &fence).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_support::{plan, step};

    #[test]
    fn plan_validation_rejects_bad_plans() {
        // duplicate ids
        let p = plan(vec![
            step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
            step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        assert!(p.validate().is_err());
        // verify not last
        let mut v = step(
            "v",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v.expect = Some(ExpectSpec {
            file: "x".into(),
            exists: true,
            ..Default::default()
        });
        let p = plan(vec![
            v,
            step("a", StepClass::Plain, Idempotency::Unsafe, StepAction::Noop),
        ]);
        assert!(p.validate().is_err());
        // speculable with a durable action
        let p = plan(vec![step(
            "s",
            StepClass::Speculable,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "f".into(),
                record: "r".into(),
            },
        )]);
        assert!(p.validate().is_err());
        // AppendRaw without done_marker
        let p = plan(vec![step(
            "s",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRaw {
                path: "f".into(),
                record: "r".into(),
            },
        )]);
        assert!(p.validate().is_err());
        // shell claiming keyed
        let p = plan(vec![step(
            "s",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::Shell {
                command: "true".into(),
            },
        )]);
        assert!(p.validate().is_err());
        // wrong schema
        let mut p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        p.schema = 99;
        assert!(p.validate().is_err());
    }

    #[test]
    fn idem_key_is_stable() {
        assert_eq!(idem_key("job-1", "step-2"), "job-1:step-2");
    }
}
