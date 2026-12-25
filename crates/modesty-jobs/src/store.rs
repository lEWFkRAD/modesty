use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    kind_allowed_roles, now_ms, Actor, Control, Fence, JobPlan, JobState, JobStatus, JournalEvent,
    StepClass, StepSpec, StepState, StepStatus, VersionPin, JOB_SCHEMA_VERSION,
    MAX_NARRATIVE_ENTRIES, SUB_HORIZON_MINUTES,
};

/// Fold the journal into job state. This is the ONLY way state is derived;
/// the stored job record is a cache of this function's output.
pub fn fold_state(job_id: &str, plan: &JobPlan, events: &[JournalEvent]) -> JobState {
    // Apply any append-only `plan_amended` events in journal order to derive
    // the effective step list (original outer steps & final verifier remain
    // immutable).
    let mut effective_plan = plan.clone();
    for ev in events {
        if ev.kind == "plan_amended" {
            if let (Some(after_id), Some(new_val)) = (
                ev.payload.get("insert_after").and_then(|v| v.as_str()),
                ev.payload.get("steps"),
            ) {
                if let Ok(new_steps) = serde_json::from_value::<Vec<StepSpec>>(new_val.clone()) {
                    if let Some(pos) = effective_plan.steps.iter().position(|s| s.id == after_id) {
                        let insert_at = pos + 1;
                        let mut existing: HashSet<String> =
                            effective_plan.steps.iter().map(|s| s.id.clone()).collect();
                        let mut offset = 0usize;
                        for ns in new_steps {
                            if ns.class != StepClass::Verify && existing.insert(ns.id.clone()) {
                                effective_plan.steps.insert(insert_at + offset, ns);
                                offset += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    let mut steps: Vec<StepState> = effective_plan
        .steps
        .iter()
        .map(|s| StepState {
            id: s.id.clone(),
            status: StepStatus::Pending,
            attempts: 0,
            recovered: false,
        })
        .collect();
    let step_idx: HashMap<String, usize> = effective_plan
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i))
        .collect();
    let mut control = Control::Run;
    let mut loop_passes_used: u64 = 0;
    let mut approvals: Vec<String> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    let mut verification_passes: Option<bool> = None;
    let mut has_completed = false;
    let mut has_failed = false;
    let mut has_killed = false;
    let mut has_stopped = false;
    let mut has_budget = false;
    let mut has_report = false;
    let mut block_reason: Option<String> = None;
    let mut needs_attention = false;
    let mut created_ms = events.first().map(|e| e.ts_ms).unwrap_or(0);
    let mut active_wall_ms: i64 = 0;
    let mut active_span_start: Option<i64> = None;
    let mut last_seq = 0;

    for ev in events {
        last_seq = ev.seq;
        let p = &ev.payload;
        let sid = p.get("step").and_then(|v| v.as_str());
        let close_active_span = |start: &mut Option<i64>, total: &mut i64, ts: i64| {
            if let Some(s) = start.take() {
                *total += (ts - s).max(0);
            }
        };
        match ev.kind.as_str() {
            "job_created" => created_ms = ev.ts_ms,
            "control_set" => {
                if let Some(c) = p
                    .get("control")
                    .and_then(|v| v.as_str())
                    .and_then(Control::parse)
                {
                    control = c;
                    if control != Control::Run {
                        close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                    }
                }
            }
            "step_started" => {
                if active_span_start.is_none() {
                    active_span_start = Some(ev.ts_ms);
                }
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Started;
                    steps[i].attempts += 1;
                }
            }
            "step_effect_intent" => {
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    if steps[i].status != StepStatus::Done {
                        steps[i].status = StepStatus::EffectIntent;
                    }
                }
            }
            "step_completed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Done;
                    steps[i].recovered = p
                        .get("recovered")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                }
                loop_passes_used += p.get("loop_passes").and_then(|v| v.as_u64()).unwrap_or(0);
            }
            "step_failed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Failed;
                }
            }
            "approval_requested" | "handoff_started" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
            }
            "step_skipped" => {
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    steps[i].status = StepStatus::Done;
                }
            }
            "approval_granted" => {
                if let Some(s) = sid {
                    if !approvals.iter().any(|a| a == s) {
                        approvals.push(s.to_string());
                    }
                }
            }
            "approval_denied" => {
                if let Some(s) = sid {
                    denied.push(s.to_string());
                }
                has_failed = true;
            }
            "verification_result" => {
                let passes = p.get("passes").and_then(|v| v.as_bool()).unwrap_or(false);
                verification_passes = Some(passes);
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    if passes {
                        steps[i].status = StepStatus::Done;
                    } else {
                        steps[i].status = StepStatus::Failed;
                        has_failed = true;
                    }
                }
            }
            "handoff_returned" => {
                // A late return (step already Done via expiry) is journaled
                // but must not resurrect or double-count the step.
                if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                    if steps[i].status != StepStatus::Done {
                        steps[i].status = StepStatus::Done;
                        loop_passes_used +=
                            p.get("loop_passes").and_then(|v| v.as_u64()).unwrap_or(0);
                    }
                }
            }
            "handoff_expired" => {
                if p.get("policy").and_then(|v| v.as_str()) == Some("continue") {
                    if let Some(&i) = sid.and_then(|s| step_idx.get(s)) {
                        if steps[i].status != StepStatus::Done {
                            steps[i].status = StepStatus::Done;
                        }
                    }
                }
            }
            "job_completed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_completed = true;
            }
            "completion_report" => has_report = true,
            "job_failed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_failed = true;
            }
            "job_killed" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_killed = true;
            }
            "job_stopped" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_stopped = true;
            }
            "budget_exceeded" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                has_budget = true;
            }
            "unsafe_resume_blocked" => {
                close_active_span(&mut active_span_start, &mut active_wall_ms, ev.ts_ms);
                needs_attention = true;
                block_reason = p
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
            "version_mismatch" | "scope_revalidation_failed" => {
                block_reason = Some(ev.kind.clone());
            }
            "job_repinned" if matches!(block_reason.as_deref(), Some("version_mismatch")) => {
                block_reason = None;
            }
            "scope_revalidated"
                if matches!(block_reason.as_deref(), Some("scope_revalidation_failed")) =>
            {
                block_reason = None;
            }
            _ => {}
        }
    }

    let steps_done = steps
        .iter()
        .filter(|s| s.status == StepStatus::Done)
        .count() as u32;
    let current_step = steps.iter().position(|s| s.status != StepStatus::Done);

    let status = if has_killed {
        JobStatus::Killed
    } else if has_failed {
        JobStatus::Failed
    } else if has_completed {
        JobStatus::Completed
    } else if has_budget {
        JobStatus::BudgetParked
    } else if needs_attention {
        JobStatus::NeedsAttention
    } else if has_stopped {
        JobStatus::Stopped
    } else if block_reason.is_some() {
        JobStatus::Blocked
    } else if let Some(i) = current_step {
        let step = &effective_plan.steps[i];
        match step.class {
            StepClass::ConfirmFirst if !approvals.iter().any(|a| a == &step.id) => {
                JobStatus::AwaitingApproval
            }
            StepClass::Verify if verification_passes.is_none() => JobStatus::AwaitingVerification,
            StepClass::Handoff
                if steps[i].status == StepStatus::Started
                    || steps[i].status == StepStatus::EffectIntent =>
            {
                JobStatus::AwaitingHandoff
            }
            _ => {
                if control == Control::Pause {
                    JobStatus::Paused
                } else if steps.iter().any(|s| s.status != StepStatus::Pending) {
                    JobStatus::Running
                } else {
                    JobStatus::Pending
                }
            }
        }
    } else if control == Control::Pause {
        JobStatus::Paused
    } else {
        JobStatus::Running
    };

    JobState {
        job_id: job_id.to_string(),
        plan: effective_plan,
        status,
        control,
        steps,
        current_step,
        loop_passes_used,
        steps_done,
        created_ms,
        active_wall_ms,
        in_flight_since_ms: active_span_start,
        last_seq,
        approvals,
        denied,
        verification_passes,
        has_completion_report: has_report,
        block_reason,
    }
}

// ---------------------------------------------------------------------------
// Job store: SQLite (WAL) journal + derived record cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NarrativeEntry {
    pub id: i64,
    pub job_id: String,
    pub ts_ms: i64,
    pub actor_id: String,
    /// decision | rejection | question | constraint | note
    pub kind: String,
    pub text: String,
    pub refs: Vec<String>,
    pub supersedes: Option<i64>,
    pub superseded_by: Option<i64>,
    /// Provenance: journal text is untrusted input on resume (amendment
    /// 5.10); entries record who wrote them and are never instructions.
    pub provenance: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Lease {
    pub job_id: String,
    pub owner: String,
    pub epoch: i64,
    pub heartbeat_ms: i64,
    pub expires_ms: i64,
    /// True when this acquisition took over from a previous (expired) owner.
    pub takeover: bool,
}

/// A checkpoint is a hint: derived state at a journal seq, plus an optional
/// engine KV reference. Valid only while its seq is consistent with the
/// journal tail and its version pin matches the job pin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvHint {
    pub kv_ref: String,
    pub pin: VersionPin,
}

#[derive(Debug, Clone, Serialize)]
pub struct Checkpoint {
    pub job_id: String,
    pub seq: i64,
    pub state_json: String,
    pub kv_hint: Option<KvHint>,
    pub created_ms: i64,
    pub invalidated: bool,
}

pub struct JobStore {
    pub(crate) conn: Mutex<Connection>,
    path: Option<PathBuf>,
}

impl JobStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path: Some(path.to_path_buf()),
        })
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path: None,
        })
    }

    /// Reopen a second handle to the same DB (heartbeat thread, scheduler).
    pub fn reopen(&self) -> Result<Option<JobStore>> {
        match &self.path {
            Some(p) => Ok(Some(JobStore::open(p)?)),
            None => Ok(None),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA busy_timeout = 5000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                ts_ms INTEGER NOT NULL,
                actor_id TEXT NOT NULL,
                role TEXT NOT NULL,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_events_job ON events(job_id, seq);
            CREATE TABLE IF NOT EXISTS narrative (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                ts_ms INTEGER NOT NULL,
                actor_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                text TEXT NOT NULL,
                refs TEXT NOT NULL DEFAULT '[]',
                supersedes INTEGER,
                superseded_by INTEGER,
                provenance TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_narrative_job ON narrative(job_id, id);
            CREATE TABLE IF NOT EXISTS leases (
                job_id TEXT PRIMARY KEY,
                owner TEXT NOT NULL,
                epoch INTEGER NOT NULL,
                heartbeat_ms INTEGER NOT NULL,
                expires_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS checkpoints (
                job_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                state_json TEXT NOT NULL,
                kv_hint TEXT,
                created_ms INTEGER NOT NULL,
                invalidated INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (job_id, seq)
            );
            CREATE TABLE IF NOT EXISTS job_records (
                job_id TEXT PRIMARY KEY,
                state_json TEXT NOT NULL,
                upto_seq INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS scheduler_heartbeats (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts_ms INTEGER NOT NULL,
                scheduler_id TEXT NOT NULL,
                detail TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS handoffs (
                handoff_id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                step_id TEXT NOT NULL,
                worker_id TEXT NOT NULL,
                deadline_ms INTEGER NOT NULL,
                status TEXT NOT NULL DEFAULT 'open',
                result TEXT,
                created_ms INTEGER NOT NULL,
                closed_ms INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_handoffs_job ON handoffs(job_id, step_id);",
        )?;
        conn.execute(
            "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO NOTHING",
            params![JOB_SCHEMA_VERSION.to_string()],
        )?;
        let v: String = conn.query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )?;
        if v != JOB_SCHEMA_VERSION.to_string() {
            anyhow::bail!(
                "jobs.db schema version {v} is not understood by this build ({JOB_SCHEMA_VERSION}); journal left intact"
            );
        }
        Ok(())
    }

    // -- jobs ---------------------------------------------------------------

    pub fn create_job(&self, plan: &JobPlan, actor: &Actor) -> Result<String> {
        plan.validate()?;
        let job_id = Uuid::new_v4().to_string();
        self.append_event(&job_id, actor, "job_created", json!({ "plan": plan }), None)?;
        if plan.est_minutes > SUB_HORIZON_MINUTES {
            self.append_event(
                &job_id,
                actor,
                "decomposition_advisory",
                json!({
                    "est_minutes": plan.est_minutes,
                    "sub_horizon_minutes": SUB_HORIZON_MINUTES,
                    "note": "plan exceeds the advisory sub-horizon without decomposition into independently verifiable sub-jobs",
                }),
                None,
            )?;
        }
        self.rebuild_cache(&job_id)?;
        Ok(job_id)
    }

    pub fn job_ids(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT DISTINCT job_id FROM events WHERE kind = 'job_created' ORDER BY seq",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn plan(&self, job_id: &str) -> Result<JobPlan> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let payload: String = conn
            .query_row(
                "SELECT payload FROM events WHERE job_id = ?1 AND kind = 'job_created' ORDER BY seq LIMIT 1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("unknown job: {job_id}"))?;
        let v: Value = serde_json::from_str(&payload)?;
        let plan: JobPlan = serde_json::from_value(
            v.get("plan")
                .cloned()
                .ok_or_else(|| anyhow!("job_created event has no plan"))?,
        )?;
        Ok(plan)
    }

    pub fn events(&self, job_id: &str) -> Result<Vec<JournalEvent>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT seq, ts_ms, actor_id, role, kind, payload FROM events
             WHERE job_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, ts_ms, actor_id, role, kind, payload) = row?;
            out.push(JournalEvent {
                seq,
                job_id: job_id.to_string(),
                ts_ms,
                actor_id,
                role,
                kind,
                payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
            });
        }
        Ok(out)
    }

    /// The one and only state read path: fold the journal. Never trust the
    /// cache for decisions.
    pub fn get_state(&self, job_id: &str) -> Result<JobState> {
        let plan = self.plan(job_id)?;
        let events = self.events(job_id)?;
        Ok(fold_state(job_id, &plan, &events))
    }

    // -- journal appends ------------------------------------------------------

    /// Append an event. When `fence` is present, the lease row must match
    /// (owner, epoch) inside the same transaction, or the write is rejected:
    /// a revived stale owner cannot write (amendment 5.1).
    pub fn append_event(
        &self,
        job_id: &str,
        actor: &Actor,
        kind: &str,
        payload: Value,
        fence: Option<&Fence>,
    ) -> Result<i64> {
        self.append_events(job_id, actor, &[(kind, payload)], fence)
    }

    /// Append several events in one transaction: all of them are saved, or
    /// none. Use it for events that belong together, so a crash cannot leave
    /// the first without the rest. Returns the last event's sequence number.
    pub fn append_events(
        &self,
        job_id: &str,
        actor: &Actor,
        events: &[(&str, Value)],
        fence: Option<&Fence>,
    ) -> Result<i64> {
        for (kind, _) in events {
            if let Some(allowed) = kind_allowed_roles(kind) {
                if !allowed.contains(&actor.role) {
                    anyhow::bail!(
                        "actor role {} may not append '{kind}' events (allowed: {:?})",
                        actor.role.as_str(),
                        allowed.iter().map(|r| r.as_str()).collect::<Vec<_>>()
                    );
                }
            }
        }
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(f) = fence {
            let row: Option<(String, i64)> = tx
                .query_row(
                    "SELECT owner, epoch FROM leases WHERE job_id = ?1",
                    params![job_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                Some((owner, epoch)) if owner == f.owner && epoch == f.epoch => {}
                Some((owner, epoch)) => {
                    anyhow::bail!(
                        "fencing: write by {} epoch {} rejected; lease held by {} epoch {}",
                        f.owner,
                        f.epoch,
                        owner,
                        epoch
                    )
                }
                None => anyhow::bail!("fencing: no lease row for job {job_id}"),
            }
        }
        for (kind, payload) in events {
            tx.execute(
                "INSERT INTO events(job_id, ts_ms, actor_id, role, kind, payload)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    job_id,
                    now_ms(),
                    actor.id,
                    actor.role.as_str(),
                    kind,
                    payload.to_string()
                ],
            )?;
        }
        let seq = tx.last_insert_rowid();
        tx.commit()?;
        Ok(seq)
    }

    // -- narrative ------------------------------------------------------------

    pub fn append_narrative(
        &self,
        job_id: &str,
        actor: &Actor,
        kind: &str,
        text: &str,
        refs: &[String],
        supersedes: Option<i64>,
    ) -> Result<i64> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM narrative WHERE job_id = ?1",
            params![job_id],
            |r| r.get(0),
        )?;
        if count >= MAX_NARRATIVE_ENTRIES {
            anyhow::bail!(
                "narrative_overflow: job {job_id} already has {count} narrative entries (max {MAX_NARRATIVE_ENTRIES}); refusing to drop or truncate"
            );
        }
        if let Some(old) = supersedes {
            let belongs: bool = tx
                .query_row(
                    "SELECT COUNT(*) FROM narrative WHERE id = ?1 AND job_id = ?2",
                    params![old, job_id],
                    |r| r.get::<_, i64>(0),
                )
                .map(|c| c > 0)?;
            if !belongs {
                anyhow::bail!("narrative entry {old} does not belong to job {job_id}");
            }
        }
        tx.execute(
            "INSERT INTO narrative(job_id, ts_ms, actor_id, kind, text, refs, supersedes, provenance)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                job_id,
                now_ms(),
                actor.id,
                kind,
                text,
                serde_json::to_string(refs)?,
                supersedes,
                format!("{}:{}", actor.role.as_str(), actor.id),
            ],
        )?;
        let id = tx.last_insert_rowid();
        if let Some(old) = supersedes {
            tx.execute(
                "UPDATE narrative SET superseded_by = ?1 WHERE id = ?2",
                params![id, old],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    fn narrative_where(&self, job_id: &str, active_only: bool) -> Result<Vec<NarrativeEntry>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let sql = if active_only {
            "SELECT id, ts_ms, actor_id, kind, text, refs, supersedes, superseded_by, provenance
             FROM narrative WHERE job_id = ?1 AND superseded_by IS NULL ORDER BY id"
        } else {
            "SELECT id, ts_ms, actor_id, kind, text, refs, supersedes, superseded_by, provenance
             FROM narrative WHERE job_id = ?1 ORDER BY id"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, String>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, ts_ms, actor_id, kind, text, refs, supersedes, superseded_by, provenance) =
                row?;
            out.push(NarrativeEntry {
                id,
                job_id: job_id.to_string(),
                ts_ms,
                actor_id,
                kind,
                text,
                refs: serde_json::from_str(&refs).unwrap_or_default(),
                supersedes,
                superseded_by,
                provenance,
            });
        }
        Ok(out)
    }

    /// Full active narrative stream, verbatim (storage tier).
    pub fn narrative_active(&self, job_id: &str) -> Result<Vec<NarrativeEntry>> {
        self.narrative_where(job_id, true)
    }

    pub fn narrative_all(&self, job_id: &str) -> Result<Vec<NarrativeEntry>> {
        self.narrative_where(job_id, false)
    }

    /// Hot tier for context: the most recent `max` active entries. The full
    /// stream stays in storage and is retrieved just-in-time (amendment 5.5);
    /// nothing here summarizes or rewrites entry text.
    pub fn narrative_context(&self, job_id: &str, max: usize) -> Result<Vec<NarrativeEntry>> {
        let all = self.narrative_active(job_id)?;
        if all.len() <= max {
            return Ok(all);
        }
        Ok(all[all.len() - max..].to_vec())
    }

    /// Prefix-cache-friendly hot tier (for Kiln's RadixPrefixTree + CoW):
    /// places all active `pinned_kinds` (e.g. `["constraint", "decision"]`)
    /// in a stable prefix, then appends a block-aligned window of the remaining
    /// active entries. Advancing the start offset only on `block_size`
    /// boundaries avoids shifting token 0 on every append (which would
    /// invalidate 100% of KV prefix cache every turn).
    pub fn narrative_context_stable(
        &self,
        job_id: &str,
        pinned_kinds: &[&str],
        block_size: usize,
    ) -> Result<Vec<NarrativeEntry>> {
        let all = self.narrative_active(job_id)?;
        let mut pinned = Vec::new();
        let mut rest = Vec::new();
        for entry in all {
            if pinned_kinds.iter().any(|k| *k == entry.kind) {
                pinned.push(entry);
            } else {
                rest.push(entry);
            }
        }
        let bs = block_size.max(1);
        let tail_start = if rest.len() <= bs * 2 {
            0
        } else {
            ((rest.len() - bs - 1) / bs) * bs
        };
        pinned.extend(rest.into_iter().skip(tail_start));
        Ok(pinned)
    }

    // -- leases ---------------------------------------------------------------

    pub fn acquire_lease(&self, job_id: &str, owner: &str, ttl_ms: i64) -> Result<Lease> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let existing: Option<(String, i64, i64)> = tx
            .query_row(
                "SELECT owner, epoch, expires_ms FROM leases WHERE job_id = ?1",
                params![job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (epoch, takeover) = match existing {
            None => {
                tx.execute(
                    "INSERT INTO leases(job_id, owner, epoch, heartbeat_ms, expires_ms)
                     VALUES (?1, ?2, 1, ?3, ?4)",
                    params![job_id, owner, now, now + ttl_ms],
                )?;
                (1, false)
            }
            Some((cur_owner, cur_epoch, expires)) => {
                // Reject ANY live lease — even if cur_owner == owner — so two
                // concurrent processes sharing a prefix/name can never hijack
                // the same epoch. Live renewal must go through heartbeat_lease
                // with a verified Fence(owner, epoch).
                if expires > now {
                    anyhow::bail!(
                        "lease for job {job_id} held by {cur_owner} until {expires} (now {now})"
                    );
                }
                let new_epoch = cur_epoch + 1;
                tx.execute(
                    "UPDATE leases SET owner = ?1, epoch = ?2, heartbeat_ms = ?3, expires_ms = ?4
                     WHERE job_id = ?5",
                    params![owner, new_epoch, now, now + ttl_ms, job_id],
                )?;
                (new_epoch, true)
            }
        };
        tx.commit()?;
        Ok(Lease {
            job_id: job_id.to_string(),
            owner: owner.to_string(),
            epoch,
            heartbeat_ms: now,
            expires_ms: now + ttl_ms,
            takeover,
        })
    }

    pub fn heartbeat_lease(&self, job_id: &str, fence: &Fence, ttl_ms: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let n = conn.execute(
            "UPDATE leases SET heartbeat_ms = ?1, expires_ms = ?2
             WHERE job_id = ?3 AND owner = ?4 AND epoch = ?5",
            params![now, now + ttl_ms, job_id, fence.owner, fence.epoch],
        )?;
        if n == 0 {
            anyhow::bail!(
                "heartbeat rejected: lease for job {job_id} no longer held by {} epoch {}",
                fence.owner,
                fence.epoch
            );
        }
        Ok(())
    }

    pub fn release_lease(&self, job_id: &str, fence: &Fence) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "DELETE FROM leases WHERE job_id = ?1 AND owner = ?2 AND epoch = ?3",
            params![job_id, fence.owner, fence.epoch],
        )?;
        Ok(())
    }

    pub fn lease(&self, job_id: &str) -> Result<Option<Lease>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn
            .query_row(
                "SELECT owner, epoch, heartbeat_ms, expires_ms FROM leases WHERE job_id = ?1",
                params![job_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(owner, epoch, heartbeat_ms, expires_ms)| Lease {
            job_id: job_id.to_string(),
            owner,
            epoch,
            heartbeat_ms,
            expires_ms,
            takeover: false,
        }))
    }

    // -- checkpoints (hints) ----------------------------------------------------

    pub fn write_checkpoint(
        &self,
        job_id: &str,
        fence: &Fence,
        kv_hint: Option<KvHint>,
    ) -> Result<i64> {
        let state = self.get_state(job_id)?;
        // Writing a checkpoint is itself a fenced journal action.
        let seq = self.append_event(
            job_id,
            &Actor::new(fence.owner.clone(), crate::ActorRole::Worker),
            "checkpoint_written",
            json!({ "seq": state.last_seq }),
            Some(fence),
        )?;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT OR REPLACE INTO checkpoints(job_id, seq, state_json, kv_hint, created_ms, invalidated)
             VALUES (?1, ?2, ?3, ?4, ?5, 0)",
            params![
                job_id,
                seq,
                serde_json::to_string(&state)?,
                kv_hint.as_ref().map(|k| serde_json::to_string(k).unwrap_or_default()),
                now_ms()
            ],
        )?;
        Ok(seq)
    }

    pub fn latest_checkpoint(&self, job_id: &str) -> Result<Option<Checkpoint>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn
            .query_row(
                "SELECT seq, state_json, kv_hint, created_ms, invalidated FROM checkpoints
                 WHERE job_id = ?1 ORDER BY seq DESC LIMIT 1",
                params![job_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(
            |(seq, state_json, kv_hint, created_ms, invalidated)| Checkpoint {
                job_id: job_id.to_string(),
                seq,
                state_json,
                kv_hint: kv_hint.and_then(|s| serde_json::from_str(&s).ok()),
                created_ms,
                invalidated: invalidated != 0,
            },
        ))
    }

    /// O(1) indexed lookup of the latest `control_set` event for a job without replaying
    /// the entire event journal.
    pub fn latest_control(&self, job_id: &str) -> Result<Option<Control>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload FROM events WHERE job_id = ?1 AND kind = 'control_set' ORDER BY seq DESC LIMIT 1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                v.get("control")
                    .and_then(|c| c.as_str())
                    .and_then(Control::parse)
            }))
    }

    pub fn invalidate_checkpoints(&self, job_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "UPDATE checkpoints SET invalidated = 1 WHERE job_id = ?1",
            params![job_id],
        )?;
        Ok(())
    }

    // -- record cache / reconciliation -----------------------------------------

    /// Rebuild the derived job-record cache from the journal. Returns the
    /// folded state. The cache is a convenience copy only; `get_state`
    /// always folds the journal directly.
    pub fn rebuild_cache(&self, job_id: &str) -> Result<JobState> {
        let state = self.get_state(job_id)?;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO job_records(job_id, state_json, upto_seq) VALUES (?1, ?2, ?3)
             ON CONFLICT(job_id) DO UPDATE SET state_json = excluded.state_json,
             upto_seq = excluded.upto_seq
             WHERE excluded.upto_seq >= job_records.upto_seq",
            params![job_id, serde_json::to_string(&state)?, state.last_seq],
        )?;
        Ok(state)
    }

    pub fn cached_state(&self, job_id: &str) -> Result<Option<(String, i64)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn
            .query_row(
                "SELECT state_json, upto_seq FROM job_records WHERE job_id = ?1",
                params![job_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Reconciliation (brief §3): the journal wins. Rebuilds the cache from
    /// the journal and reports whether the cache had drifted.
    pub fn reconcile(&self, job_id: &str) -> Result<ReconcileReport> {
        let before = self.cached_state(job_id)?;
        let state = self.rebuild_cache(job_id)?;
        let drifted = match &before {
            None => true,
            Some((json_str, upto)) => {
                *upto != state.last_seq
                    || serde_json::from_str::<Value>(json_str).ok()
                        != serde_json::to_value(&state).ok()
            }
        };
        Ok(ReconcileReport {
            job_id: job_id.to_string(),
            drifted,
            upto_seq: state.last_seq,
        })
    }

    // -- scheduler heartbeats ----------------------------------------------------

    pub fn scheduler_heartbeat(&self, scheduler_id: &str, detail: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO scheduler_heartbeats(ts_ms, scheduler_id, detail) VALUES (?1, ?2, ?3)",
            params![now_ms(), scheduler_id, detail],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn last_scheduler_heartbeat(&self) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let v: Option<i64> = conn
            .query_row("SELECT MAX(ts_ms) FROM scheduler_heartbeats", [], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        Ok(v)
    }

    // -- handoffs -----------------------------------------------------------------

    pub fn open_handoff(
        &self,
        job_id: &str,
        step_id: &str,
        worker_id: &str,
        deadline_ms: i64,
    ) -> Result<String> {
        let handoff_id = Uuid::new_v4().to_string();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO handoffs(handoff_id, job_id, step_id, worker_id, deadline_ms, status, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6)",
            params![handoff_id, job_id, step_id, worker_id, deadline_ms, now_ms()],
        )?;
        Ok(handoff_id)
    }

    pub fn close_handoff(
        &self,
        handoff_id: &str,
        status: &str,
        result: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let n = conn.execute(
            "UPDATE handoffs SET status = ?1, result = ?2, closed_ms = ?3
             WHERE handoff_id = ?4 AND status = 'open'",
            params![status, result, now_ms(), handoff_id],
        )?;
        if n == 0 {
            anyhow::bail!("handoff {handoff_id} is not open");
        }
        Ok(())
    }

    pub fn open_handoff_for(
        &self,
        job_id: &str,
        step_id: &str,
    ) -> Result<Option<(String, String, i64)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn
            .query_row(
                "SELECT handoff_id, worker_id, deadline_ms FROM handoffs
                 WHERE job_id = ?1 AND step_id = ?2 AND status = 'open'
                 ORDER BY created_ms DESC LIMIT 1",
                params![job_id, step_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReconcileReport {
    pub job_id: String,
    pub drifted: bool,
    pub upto_seq: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{plan, step, sys, worker};
    use crate::{unique_owner, ActorRole, Idempotency, StepAction};

    #[test]
    fn lease_takeover_and_fencing_blocks_stale_owner() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        let l1 = store.acquire_lease(&job, "owner-a", 60_000).unwrap();
        assert_eq!(l1.epoch, 1);
        // Live lease blocks a second owner.
        assert!(store.acquire_lease(&job, "owner-b", 60_000).is_err());
        // Expire A's lease in the table (simulating a stalled owner).
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE leases SET expires_ms = 0 WHERE job_id = ?1",
                params![job],
            )
            .unwrap();
        }
        let l2 = store.acquire_lease(&job, "owner-b", 60_000).unwrap();
        assert_eq!(l2.epoch, 2);
        assert!(l2.takeover);
        // The revived stale owner can no longer write or heartbeat.
        let stale = Fence {
            owner: "owner-a".to_string(),
            epoch: 1,
        };
        let err = store
            .append_event(
                &job,
                &worker(),
                "step_started",
                json!({ "step": "a" }),
                Some(&stale),
            )
            .unwrap_err();
        assert!(err.to_string().contains("fencing"), "{err}");
        assert!(store.heartbeat_lease(&job, &stale, 60_000).is_err());
        // The current owner writes fine.
        let good = Fence {
            owner: "owner-b".to_string(),
            epoch: 2,
        };
        assert!(store
            .append_event(
                &job,
                &worker(),
                "step_started",
                json!({ "step": "a" }),
                Some(&good)
            )
            .is_ok());
    }

    #[test]
    fn cache_drift_detected_and_reconciled_journal_wins() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        // Append behind the cache's back: cache is now stale.
        store
            .append_event(
                &job,
                &worker(),
                "step_started",
                json!({ "step": "a" }),
                None,
            )
            .unwrap();
        let report = store.reconcile(&job).unwrap();
        assert!(report.drifted);
        let report2 = store.reconcile(&job).unwrap();
        assert!(!report2.drifted);
        // State always folds the journal regardless of cache contents.
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.steps[0].status, StepStatus::Started);
    }

    #[test]
    fn narrative_supersession_tiering_and_overflow() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        let a = Actor::new("w", ActorRole::Worker);
        let id1 = store
            .append_narrative(&job, &a, "decision", "use sqlite", &[], None)
            .unwrap();
        store
            .append_narrative(&job, &a, "rejection", "not flat files", &[], None)
            .unwrap();
        store
            .append_narrative(&job, &a, "question", "which timer?", &[], None)
            .unwrap();
        let id4 = store
            .append_narrative(
                &job,
                &a,
                "decision",
                "use postgres after all",
                &[],
                Some(id1),
            )
            .unwrap();
        let active = store.narrative_active(&job).unwrap();
        assert_eq!(active.len(), 3);
        assert!(active.iter().all(|e| e.id != id1));
        assert!(active
            .iter()
            .any(|e| e.id == id4 && e.text == "use postgres after all"));
        let all = store.narrative_all(&job).unwrap();
        assert_eq!(all.len(), 4);
        let old = all.iter().find(|e| e.id == id1).unwrap();
        assert_eq!(old.superseded_by, Some(id4));
        // Hot tier: last 2 active entries, verbatim.
        let ctx = store.narrative_context(&job, 2).unwrap();
        assert_eq!(ctx.len(), 2);
        assert_eq!(ctx[1].text, "use postgres after all");
        // Overflow: fill to the bound, then refuse (never drop silently).
        let job2 = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        for i in 0..MAX_NARRATIVE_ENTRIES {
            store
                .append_narrative(&job2, &a, "note", &format!("n{i}"), &[], None)
                .unwrap();
        }
        let err = store
            .append_narrative(&job2, &a, "note", "one too many", &[], None)
            .unwrap_err();
        assert!(err.to_string().contains("narrative_overflow"), "{err}");
    }

    #[test]
    fn live_lease_rejects_same_owner_name_hijack() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        let l1 = store.acquire_lease(&job, "scheduler", 60_000).unwrap();
        assert_eq!(l1.epoch, 1);
        // A second process passing the same static name must NOT silently renew/hijack.
        assert!(store.acquire_lease(&job, "scheduler", 60_000).is_err());
        // Legitimate renewal uses heartbeat_lease with the verified Fence.
        let fence = Fence {
            owner: "scheduler".into(),
            epoch: l1.epoch,
        };
        assert!(store.heartbeat_lease(&job, &fence, 60_000).is_ok());
        // unique_owner produces distinct values per call.
        assert_ne!(unique_owner("scheduler"), unique_owner("scheduler"));
    }

    #[test]
    fn narrative_context_stable_preserves_prefix_within_phase() {
        let store = JobStore::in_memory().unwrap();
        let job = store
            .create_job(
                &plan(vec![step(
                    "a",
                    StepClass::Plain,
                    Idempotency::Unsafe,
                    StepAction::Noop,
                )]),
                &sys(),
            )
            .unwrap();
        let a = sys();
        store
            .append_narrative(&job, &a, "constraint", "never touch prod", &[], None)
            .unwrap();
        for i in 0..7 {
            store
                .append_narrative(&job, &a, "note", &format!("n{i}"), &[], None)
                .unwrap();
        }
        let c1 = store
            .narrative_context_stable(&job, &["constraint"], 4)
            .unwrap();
        // Append one more note within the same block (total rest=8 <= 2*4): prefix stays identical!
        store
            .append_narrative(&job, &a, "note", "n7", &[], None)
            .unwrap();
        let c2 = store
            .narrative_context_stable(&job, &["constraint"], 4)
            .unwrap();
        assert_eq!(c1[0].text, "never touch prod");
        assert_eq!(c2[0].text, "never touch prod");
        assert_eq!(
            c1[1].text, c2[1].text,
            "prefix must not shift within phase block"
        );
        assert_eq!(c2.len(), c1.len() + 1);
    }
}
