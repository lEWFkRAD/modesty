use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::store::JobStore;
use crate::{
    idem_key, now_ms, Actor, ActorRole, Control, ExpirePolicy, Fence, Idempotency, JobPlan,
    JobState, JobStatus, StepAction, StepClass, StepSpec, StepStatus, DEFAULT_LEASE_TTL_MS,
};

// ---------------------------------------------------------------------------
// Effectors: step execution against the world
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EffectCtx {
    pub job_id: String,
    pub step_id: String,
    pub idem_key: String,
    pub workdir: PathBuf,
    /// Set to true by the heartbeat/watchdog thread if `Control::Kill` arrives
    /// or the executor loses its fenced lease mid-step.
    pub cancel: Arc<AtomicBool>,
    /// Active child process-group ID (Unix) so the watchdog can terminate an
    /// in-flight shell command immediately on Kill or lease loss.
    pub active_pgid: Arc<AtomicI32>,
}

/// Execution telemetry returned by `Effector::execute_with_meta` so real
/// Kiln `kiln_loop_passes`, milestone summaries, and git checkpoint SHAs are
/// billed and journaled accurately.
#[derive(Debug, Clone, Default)]
pub struct StepExecMeta {
    pub loop_passes: u64,
    pub summary: Option<String>,
    pub git_sha: Option<String>,
}

pub trait Effector: Send + Sync {
    fn execute(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<()>;
    /// Execute a step and return observed execution telemetry (real loop-passes,
    /// concise milestone summary, git commit SHA). Default delegates to
    /// [`Self::execute`] and bills `step.loop_passes`.
    fn execute_with_meta(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<StepExecMeta> {
        self.execute(step, ctx)?;
        Ok(StepExecMeta {
            loop_passes: step.loop_passes,
            summary: None,
            git_sha: None,
        })
    }
    /// Recovery probe: is this step's effect already present in the world?
    fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool;
}

/// Canonicalize the deepest existing ancestor of `path` and re-attach the
/// normalized non-existent suffix, preventing symlink and `..` bypasses.
pub(crate) fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let norm = modesty_effects::normalize_lexical(&abs);
    if let Ok(c) = std::fs::canonicalize(&norm) {
        return c;
    }
    let mut cur = norm.as_path();
    let mut suffix = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut full = canon_parent;
            for part in suffix.into_iter().rev() {
                full.push(part);
            }
            return full;
        }
        cur = parent;
    }
    norm
}

/// Resolve `rel` strictly inside `workdir`, rejecting absolute paths outside
/// `workdir` and `..` / symlink escapes.
pub(crate) fn resolve_confined(workdir: &Path, rel: &str) -> Result<PathBuf> {
    let base = canonicalize_best_effort(workdir);
    let p = Path::new(rel);
    let candidate = if p.is_absolute() {
        canonicalize_best_effort(p)
    } else {
        canonicalize_best_effort(&base.join(p))
    };
    if !candidate.starts_with(&base) {
        anyhow::bail!(
            "path '{}' resolves to {} which escapes job workdir {}",
            rel,
            candidate.display(),
            base.display()
        );
    }
    Ok(candidate)
}

pub(crate) fn resolve(workdir: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workdir.join(p)
    }
}

pub(crate) fn marker_path(workdir: &Path, rel: &str, key: &str) -> Result<PathBuf> {
    let file = resolve_confined(workdir, rel)?;
    let safe: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Ok(file.with_extension("markers").join(format!("{safe}.done")))
}

/// Create or replace a small file and wait until it is on disk.
fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// True if a raw append landed but the crash came before its done-marker. The
/// start file holds the sink's length before the append, so only text after
/// that point counts; an equal line from an earlier step does not.
fn raw_append_landed(file: &Path, start_file: &Path, record: &str) -> bool {
    let Some(start) = std::fs::read_to_string(start_file)
        .ok()
        .and_then(|s| s.strip_suffix('\n')?.parse::<usize>().ok())
    else {
        return false;
    };
    let Ok(bytes) = std::fs::read(file) else {
        return false;
    };
    let Some(added) = bytes.get(start..) else {
        return false;
    };
    let added = String::from_utf8_lossy(added);
    let line = format!("{record}\n");
    added.starts_with(&line) || added.contains(&format!("\n{line}"))
}

fn kill_pgid(pgid: i32) {
    if pgid <= 0 {
        return;
    }
    #[cfg(unix)]
    {
        let target = format!("-{pgid}");
        let _ = std::process::Command::new("kill")
            .args(["-TERM", "--", &target])
            .status();
        std::thread::sleep(Duration::from_millis(50));
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &target])
            .status();
    }
    #[cfg(windows)]
    {
        modesty_effects::kill_process_tree(pgid as u32);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pgid;
    }
}

/// Filesystem effector: executes the built-in step actions. Sinks fsync
/// before returning so a journaled completion never claims more than the
/// world durably holds.
#[derive(Debug, Default)]
pub struct FsEffector;

impl Effector for FsEffector {
    fn execute(&self, step: &StepSpec, ctx: &EffectCtx) -> Result<()> {
        match &step.action {
            StepAction::Noop => Ok(()),
            StepAction::SleepMs { ms } => {
                let deadline = std::time::Instant::now() + Duration::from_millis(*ms);
                while std::time::Instant::now() < deadline {
                    if ctx.cancel.load(Ordering::SeqCst) {
                        anyhow::bail!("cancelled mid-step");
                    }
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    std::thread::sleep(rem.min(Duration::from_millis(25)));
                }
                Ok(())
            }
            StepAction::Fail { message } => anyhow::bail!("step failed: {message}"),
            StepAction::AgentMilestone { .. } => {
                anyhow::bail!(
                    "AgentMilestone steps require a runtime milestone effector (run via ModestyRuntime / `job` tool)"
                )
            }
            StepAction::AppendRecord { path, record } => {
                let file = resolve_confined(&ctx.workdir, path)?;
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if self.effect_present(step, ctx) {
                    return Ok(()); // keyed sink dedupes
                }
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&file)?;
                writeln!(f, "{}\t{}", ctx.idem_key, record)?;
                f.sync_all()?;
                Ok(())
            }
            StepAction::AppendRaw { path, record } => {
                let file = resolve_confined(&ctx.workdir, path)?;
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let marker = marker_path(&ctx.workdir, path, &ctx.idem_key)?;
                let start_file = marker.with_extension("start");
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&file)?;
                // Note where the append starts before making it, so recovery
                // can find the line if the crash comes before the done-marker.
                write_synced(&start_file, format!("{}\n", f.metadata()?.len()).as_bytes())?;
                f.write_all(format!("{record}\n").as_bytes())?;
                f.sync_all()?;
                // Done-marker: fsynced sibling marker so recovery can prove
                // the append landed.
                write_synced(&marker, ctx.idem_key.as_bytes())?;
                let _ = std::fs::remove_file(&start_file);
                Ok(())
            }
            StepAction::WriteFile { path, content } => {
                let file = resolve_confined(&ctx.workdir, path)?;
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                // Atomic write: sibling temp file + fsync + rename so a crash
                // mid-write never leaves a torn/empty target file.
                let tmp = file.with_extension(format!(
                    "tmp.{}.{}",
                    std::process::id(),
                    &Uuid::new_v4().simple().to_string()[..8]
                ));
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&tmp)?;
                f.write_all(content.as_bytes())?;
                f.sync_all()?;
                drop(f);
                std::fs::rename(&tmp, &file)?;
                Ok(())
            }
            StepAction::Shell { command } => {
                let mut cmd = modesty_effects::build_sync_shell_command(command);
                cmd.current_dir(&ctx.workdir)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                let mut child = cmd
                    .spawn()
                    .with_context(|| format!("failed to spawn shell step: {command}"))?;
                let pgid = child.id() as i32;
                ctx.active_pgid.store(pgid, Ordering::SeqCst);
                // Drain stdout and stderr concurrently on background reader threads so commands
                // producing >64 KiB never block forever on full OS pipe buffers.
                let stdout_drain = child.stdout.take().map(|mut so| {
                    std::thread::spawn(move || {
                        let mut sink = [0u8; 8192];
                        while let Ok(n) = so.read(&mut sink) {
                            if n == 0 {
                                break;
                            }
                        }
                    })
                });
                let stderr_drain = child.stderr.take().map(|mut se| {
                    std::thread::spawn(move || {
                        const MAX_STDERR_BYTES: usize = 64 * 1024;
                        let mut captured = Vec::new();
                        let mut buf = [0u8; 8192];
                        while let Ok(n) = se.read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            if captured.len() < MAX_STDERR_BYTES {
                                let take = n.min(MAX_STDERR_BYTES - captured.len());
                                captured.extend_from_slice(&buf[..take]);
                            }
                        }
                        captured
                    })
                });
                let status = loop {
                    if ctx.cancel.load(Ordering::SeqCst) {
                        kill_pgid(pgid);
                        let _ = child.kill();
                        let _ = child.wait();
                        ctx.active_pgid.store(0, Ordering::SeqCst);
                        if let Some(h) = stdout_drain {
                            let _ = h.join();
                        }
                        if let Some(h) = stderr_drain {
                            let _ = h.join();
                        }
                        anyhow::bail!("shell step cancelled mid-execution");
                    }
                    match child.try_wait()? {
                        Some(st) => break st,
                        None => std::thread::sleep(Duration::from_millis(25)),
                    }
                };
                ctx.active_pgid.store(0, Ordering::SeqCst);
                if let Some(h) = stdout_drain {
                    let _ = h.join();
                }
                let stderr_buf = stderr_drain.and_then(|h| h.join().ok()).unwrap_or_default();
                if status.success() {
                    Ok(())
                } else {
                    anyhow::bail!(
                        "shell step exited {}: {}",
                        status,
                        String::from_utf8_lossy(&stderr_buf).trim()
                    )
                }
            }
        }
    }

    fn effect_present(&self, step: &StepSpec, ctx: &EffectCtx) -> bool {
        match &step.action {
            StepAction::AppendRecord { path, .. } => {
                let Ok(file) = resolve_confined(&ctx.workdir, path) else {
                    return false;
                };
                match std::fs::read_to_string(&file) {
                    Ok(text) => text
                        .lines()
                        .any(|l| l.split('\t').next() == Some(ctx.idem_key.as_str())),
                    Err(_) => false,
                }
            }
            StepAction::AppendRaw { path, record } => {
                let (Ok(file), Ok(marker)) = (
                    resolve_confined(&ctx.workdir, path),
                    marker_path(&ctx.workdir, path, &ctx.idem_key),
                ) else {
                    return false;
                };
                marker.exists() || raw_append_landed(&file, &marker.with_extension("start"), record)
            }
            StepAction::WriteFile { path, content } => {
                let Ok(file) = resolve_confined(&ctx.workdir, path) else {
                    return false;
                };
                std::fs::read_to_string(&file)
                    .map(|t| t == *content)
                    .unwrap_or(false)
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Executor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub owner: String,
    pub lease_ttl_ms: i64,
    pub workdir_root: PathBuf,
    /// Fault-injection hooks for the chaos harness (set by the worker
    /// binary from env vars; never set in production paths).
    pub crash_after_intent_step: Option<String>,
    pub crash_after_effect_step: Option<String>,
}

impl RunOptions {
    pub fn new(owner: impl Into<String>, workdir_root: PathBuf) -> Self {
        Self {
            owner: owner.into(),
            lease_ttl_ms: DEFAULT_LEASE_TTL_MS,
            workdir_root,
            crash_after_intent_step: None,
            crash_after_effect_step: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RunOutcome {
    Completed,
    Paused,
    Stopped,
    Killed,
    AwaitingApproval { step: String },
    AwaitingVerification { step: String },
    AwaitingHandoff { step: String },
    BudgetParked { reason: String },
    NeedsAttention { reason: String },
    Blocked { reason: String },
    Failed { step: String, error: String },
    LeaseHeld { owner: String },
    AlreadyTerminal { status: JobStatus },
}

pub(crate) fn job_workdir(plan: &JobPlan, root: &Path) -> PathBuf {
    if plan.workdir.is_empty() {
        root.to_path_buf()
    } else {
        resolve(root, &plan.workdir)
    }
}

fn hook_matches(hook: &Option<String>, step_id: &str) -> bool {
    matches!(hook, Some(h) if h == "*" || h == step_id)
}

/// Run (or continue) a job under a fenced lease. Safe to call after a
/// crash: in-flight side-effecting steps are recovered via the idempotency
/// protocol before anything re-executes.
pub fn run_job(
    store: &JobStore,
    job_id: &str,
    effector: &dyn Effector,
    opts: &RunOptions,
) -> Result<RunOutcome> {
    let plan = store.plan(job_id)?;
    let lease = match store.acquire_lease(job_id, &opts.owner, opts.lease_ttl_ms) {
        Ok(l) => l,
        Err(_) => {
            let owner = store
                .lease(job_id)
                .ok()
                .flatten()
                .map(|l| l.owner)
                .unwrap_or_default();
            return Ok(RunOutcome::LeaseHeld { owner });
        }
    };
    let fence = Fence {
        owner: opts.owner.clone(),
        epoch: lease.epoch,
    };
    let worker = Actor::new(opts.owner.clone(), ActorRole::Worker);
    if lease.takeover {
        let _ = store.append_event(
            job_id,
            &worker,
            "job_resumed",
            json!({ "takeover": true, "epoch": lease.epoch }),
            Some(&fence),
        );
        // Narrative: record the ownership change as a decision-stream fact.
        // Overflow here parks the job (never silently dropped, brief §3).
        if let Err(e) = store.append_narrative(
            job_id,
            &worker,
            "note",
            &format!(
                "executor {} took over job ownership at epoch {}",
                opts.owner, lease.epoch
            ),
            &[],
            None,
        ) {
            if e.to_string().contains("narrative_overflow") {
                let _ = store.append_event(
                    job_id,
                    &worker,
                    "unsafe_resume_blocked",
                    json!({ "reason": format!("narrative overflow on takeover: {e}") }),
                    Some(&fence),
                );
                let _ = store.release_lease(job_id, &fence);
                let _ = store.rebuild_cache(job_id);
                return Ok(RunOutcome::NeedsAttention {
                    reason: "narrative_overflow".to_string(),
                });
            }
            let _ = store.release_lease(job_id, &fence);
            let _ = store.rebuild_cache(job_id);
            return Err(e);
        }
    }

    // Heartbeat + mid-step kill/fencing watchdog thread (path-backed stores):
    // keeps the lease alive across long steps, and immediately cancels any
    // in-flight child process group if `Control::Kill` arrives or the lease is
    // lost to a takeover (zombie self-fencing).
    let stop_hb = Arc::new(AtomicBool::new(false));
    let cancel_step = Arc::new(AtomicBool::new(false));
    let lease_lost = Arc::new(AtomicBool::new(false));
    let active_pgid = Arc::new(AtomicI32::new(0));
    let hb_handle = match store.reopen()? {
        Some(hb_store) => {
            let stop = stop_hb.clone();
            let cancel = cancel_step.clone();
            let lost = lease_lost.clone();
            let pgid_ref = active_pgid.clone();
            let fence2 = fence.clone();
            let job = job_id.to_string();
            let ttl = opts.lease_ttl_ms;
            Some(std::thread::spawn(move || {
                let hb_every = Duration::from_millis((ttl / 3).max(25) as u64);
                let poll_every = hb_every.min(Duration::from_millis(100));
                let mut last_hb = std::time::Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(poll_every);
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if last_hb.elapsed() >= hb_every {
                        if hb_store.heartbeat_lease(&job, &fence2, ttl).is_err() {
                            lost.store(true, Ordering::SeqCst);
                            cancel.store(true, Ordering::SeqCst);
                            kill_pgid(pgid_ref.load(Ordering::SeqCst));
                            break;
                        }
                        last_hb = std::time::Instant::now();
                    }
                    // O(1) indexed lookup of the latest control_set event instead of replaying
                    // the entire event journal 10x/sec.
                    if let Ok(Some(ctrl)) = hb_store.latest_control(&job) {
                        if ctrl == Control::Kill {
                            cancel.store(true, Ordering::SeqCst);
                            kill_pgid(pgid_ref.load(Ordering::SeqCst));
                            break;
                        }
                    }
                }
            }))
        }
        None => None,
    };

    let outcome = run_loop(&WorkerLoopCtx {
        store,
        job_id,
        plan: &plan,
        effector,
        opts,
        fence: &fence,
        worker: &worker,
        cancel_step: &cancel_step,
        lease_lost: &lease_lost,
        active_pgid: &active_pgid,
    });
    stop_hb.store(true, Ordering::SeqCst);
    if let Some(h) = hb_handle {
        let _ = h.join();
    }
    // Keep derived `job_records` cache synchronized with the journal on exit
    // (terminal or parked) so external readers & DB queries never see stale `pending`.
    let _ = store.rebuild_cache(job_id);
    // Always release the lease on exit (terminal OR parked), so immediate
    // resume after approval/unpause from another client doesn't stall on a
    // leftover TTL. (A fenced-out worker's release is a harmless no-op.)
    let _ = store.release_lease(job_id, &fence);
    outcome
}

fn fenced_append(
    store: &JobStore,
    job_id: &str,
    actor: &Actor,
    kind: &str,
    payload: Value,
    fence: &Fence,
) -> Result<i64> {
    fenced_append_all(store, job_id, actor, &[(kind, payload)], fence)
}

/// Save events that belong together: all of them, or none.
fn fenced_append_all(
    store: &JobStore,
    job_id: &str,
    actor: &Actor,
    events: &[(&str, Value)],
    fence: &Fence,
) -> Result<i64> {
    match store.append_events(job_id, actor, events, Some(fence)) {
        Ok(seq) => Ok(seq),
        Err(e) if e.to_string().contains("fencing") => {
            anyhow::bail!("FENCED: {e}")
        }
        Err(e) => Err(e),
    }
}

struct WorkerLoopCtx<'a> {
    store: &'a JobStore,
    job_id: &'a str,
    plan: &'a JobPlan,
    effector: &'a dyn Effector,
    opts: &'a RunOptions,
    fence: &'a Fence,
    worker: &'a Actor,
    cancel_step: &'a Arc<AtomicBool>,
    lease_lost: &'a Arc<AtomicBool>,
    active_pgid: &'a Arc<AtomicI32>,
}

fn run_loop(ctx: &WorkerLoopCtx<'_>) -> Result<RunOutcome> {
    let WorkerLoopCtx {
        store,
        job_id,
        plan,
        effector,
        opts,
        fence,
        worker,
        cancel_step,
        lease_lost,
        active_pgid,
    } = *ctx;
    let workdir = job_workdir(plan, &opts.workdir_root);
    std::fs::create_dir_all(&workdir)?;
    let max_iters = plan.steps.len() * 6 + 64;
    for _ in 0..max_iters {
        let state = store.get_state(job_id)?;
        if state.status.is_terminal() {
            return Ok(match state.status {
                JobStatus::Completed => RunOutcome::Completed,
                JobStatus::Killed => RunOutcome::Killed,
                JobStatus::Stopped => RunOutcome::Stopped,
                JobStatus::BudgetParked => RunOutcome::BudgetParked {
                    reason: "budget_exceeded".to_string(),
                },
                JobStatus::NeedsAttention => RunOutcome::NeedsAttention {
                    reason: state.block_reason.clone().unwrap_or_default(),
                },
                JobStatus::Failed => RunOutcome::Failed {
                    step: String::new(),
                    error: "job_failed".to_string(),
                },
                _ => RunOutcome::Completed,
            });
        }
        // Control plane, honored at every step boundary (brief gap 1).
        match state.control {
            Control::Kill => {
                fenced_append(store, job_id, worker, "job_killed", json!({}), fence)?;
                return Ok(RunOutcome::Killed);
            }
            Control::StopAtCheckpoint => {
                fenced_append(store, job_id, worker, "job_stopped", json!({}), fence)?;
                return Ok(RunOutcome::Stopped);
            }
            Control::Pause => return Ok(RunOutcome::Paused),
            Control::Run => {}
        }
        // Check completion BEFORE budget caps so a job finishing on exact `max_steps`
        // or `max_loop_passes` completes cleanly instead of falsely parking as BudgetParked.
        let idx = match state.current_step {
            Some(i) => i,
            None => {
                // All steps done: completion + exactly one consolidated
                // report (reporting contract, brief gap 6).
                let has_completed = store
                    .events(job_id)?
                    .iter()
                    .any(|e| e.kind == "job_completed");
                let mut closing = Vec::new();
                if !has_completed {
                    closing.push(("job_completed", json!({})));
                }
                if !state.has_completion_report {
                    closing.push((
                        "completion_report",
                        json!({
                            "goal": plan.goal,
                            "steps_done": state.steps_done,
                            "loop_passes_used": state.loop_passes_used,
                            "verification_passes": state.verification_passes,
                        }),
                    ));
                }
                if !closing.is_empty() {
                    fenced_append_all(store, job_id, worker, &closing, fence)?;
                }
                return Ok(RunOutcome::Completed);
            }
        };
        // Budget envelope (brief gap 4), denominated per amendment 5.7.
        if state.steps_done >= plan.budget.max_steps {
            fenced_append(
                store,
                job_id,
                worker,
                "budget_exceeded",
                json!({ "which": "max_steps", "used": state.steps_done }),
                fence,
            )?;
            return Ok(RunOutcome::BudgetParked {
                reason: "max_steps".to_string(),
            });
        }
        if state.loop_passes_used >= plan.budget.max_loop_passes {
            fenced_append(
                store,
                job_id,
                worker,
                "budget_exceeded",
                json!({ "which": "max_loop_passes", "used": state.loop_passes_used }),
                fence,
            )?;
            return Ok(RunOutcome::BudgetParked {
                reason: "max_loop_passes".to_string(),
            });
        }
        // Active wall-clock budget excludes parked/human-wait time (overnight
        // approvals or pauses do not burn execution budget).
        let active_ms = state.active_wall_ms.saturating_add(
            state
                .in_flight_since_ms
                .map(|s| (now_ms() - s).max(0))
                .unwrap_or(0),
        );
        if active_ms > (plan.budget.max_wall_secs as i64).saturating_mul(1000) {
            fenced_append(
                store,
                job_id,
                worker,
                "budget_exceeded",
                json!({ "which": "max_wall_secs", "active_wall_ms": active_ms }),
                fence,
            )?;
            return Ok(RunOutcome::BudgetParked {
                reason: "max_wall_secs".to_string(),
            });
        }
        let step = &state.plan.steps[idx];
        let sstate = &state.steps[idx];
        let ctx = EffectCtx {
            job_id: job_id.to_string(),
            step_id: step.id.clone(),
            idem_key: idem_key(job_id, &step.id),
            workdir: workdir.clone(),
            cancel: cancel_step.clone(),
            active_pgid: active_pgid.clone(),
        };
        let durable_effect = step.action.is_side_effecting()
            && matches!(
                step.class,
                StepClass::SideEffecting | StepClass::ConfirmFirst
            );

        // Class gates.
        match step.class {
            StepClass::ConfirmFirst if !state.approvals.iter().any(|a| a == &step.id) => {
                let already = store.events(job_id)?.iter().any(|e| {
                    e.kind == "approval_requested"
                        && e.payload.get("step").and_then(|v| v.as_str()) == Some(step.id.as_str())
                });
                if !already {
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "approval_requested",
                        json!({ "step": step.id }),
                        fence,
                    )?;
                }
                return Ok(RunOutcome::AwaitingApproval {
                    step: step.id.clone(),
                });
            }
            StepClass::Verify => {
                return Ok(RunOutcome::AwaitingVerification {
                    step: step.id.clone(),
                });
            }
            StepClass::Handoff => {
                match handoff_boundary(store, job_id, step, &state, fence, worker)? {
                    HandoffStep::Parked => {
                        return Ok(RunOutcome::AwaitingHandoff {
                            step: step.id.clone(),
                        })
                    }
                    HandoffStep::Advance => continue,
                    HandoffStep::Failed(reason) => {
                        return Ok(RunOutcome::Failed {
                            step: step.id.clone(),
                            error: reason,
                        })
                    }
                }
            }
            _ => {}
        }

        // Recovery protocol for an in-flight durable step (brief gap 2):
        // never re-execute blindly; check the world first.
        if durable_effect
            && matches!(
                sstate.status,
                StepStatus::Started | StepStatus::EffectIntent
            )
        {
            match step.idempotency {
                Idempotency::Keyed | Idempotency::DoneMarker => {
                    if effector.effect_present(step, &ctx) {
                        fenced_append_all(
                            store,
                            job_id,
                            worker,
                            &[
                                (
                                    "step_completed",
                                    json!({
                                        "step": step.id,
                                        "loop_passes": step.loop_passes,
                                        "recovered": true,
                                    }),
                                ),
                                (
                                    "step_summary",
                                    json!({ "step": step.id, "recovered": true }),
                                ),
                            ],
                            fence,
                        )?;
                        continue;
                    }
                    // Effect absent: safe to (re-)execute below.
                }
                Idempotency::Unsafe => {
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "unsafe_resume_blocked",
                        json!({
                            "step": step.id,
                            "reason": "unsafe step was in-flight at crash; refusing to re-execute",
                        }),
                        fence,
                    )?;
                    return Ok(RunOutcome::NeedsAttention {
                        reason: format!("unsafe step '{}' in-flight at crash", step.id),
                    });
                }
            }
        }

        // Execute the step.
        fenced_append(
            store,
            job_id,
            worker,
            "step_started",
            json!({ "step": step.id, "attempt": sstate.attempts + 1 }),
            fence,
        )?;
        if durable_effect {
            fenced_append(
                store,
                job_id,
                worker,
                "step_effect_intent",
                json!({ "step": step.id, "key": ctx.idem_key }),
                fence,
            )?;
            if hook_matches(&opts.crash_after_intent_step, &step.id) {
                // Chaos hook: die after intent is journaled, before effect.
                std::process::abort();
            }
        }
        let exec_meta = match effector.execute_with_meta(step, &ctx) {
            Ok(meta) => meta,
            Err(e) => {
                if lease_lost.load(Ordering::SeqCst) {
                    anyhow::bail!("FENCED: lease lost mid-step '{}'", step.id);
                }
                if cancel_step.load(Ordering::SeqCst) {
                    if let Ok(latest) = store.get_state(job_id) {
                        if latest.control == Control::Kill {
                            fenced_append(
                                store,
                                job_id,
                                worker,
                                "job_killed",
                                json!({ "step": step.id }),
                                fence,
                            )?;
                            return Ok(RunOutcome::Killed);
                        }
                    }
                }
                let msg = format!("{e:#}");
                fenced_append(
                    store,
                    job_id,
                    worker,
                    "step_failed",
                    json!({ "step": step.id, "error": msg }),
                    fence,
                )?;
                fenced_append(
                    store,
                    job_id,
                    worker,
                    "job_failed",
                    json!({ "step": step.id, "error": msg }),
                    fence,
                )?;
                return Ok(RunOutcome::Failed {
                    step: step.id.clone(),
                    error: msg,
                });
            }
        };
        if hook_matches(&opts.crash_after_effect_step, &step.id) {
            // Chaos hook: die after the effect, before journaling completion.
            // This is the exact gap the idempotency protocol exists for.
            std::process::abort();
        }
        let charged_passes = exec_meta.loop_passes;
        // Saved together: a crash between the two would lose the summary for
        // good, because a resumed worker skips steps that are already done.
        fenced_append_all(
            store,
            job_id,
            worker,
            &[
                (
                    "step_completed",
                    json!({
                        "step": step.id,
                        "loop_passes": charged_passes,
                        "git_sha": exec_meta.git_sha,
                    }),
                ),
                (
                    "step_summary",
                    json!({
                        "step": step.id,
                        "title": step.title,
                        "loop_passes": charged_passes,
                        "speculative": step.class == StepClass::Speculable,
                        "summary": exec_meta.summary,
                        "git_sha": exec_meta.git_sha,
                    }),
                ),
            ],
            fence,
        )?;
        // Checkpoint hint at every step boundary.
        let _ = store.write_checkpoint(job_id, fence, None);
    }
    Ok(RunOutcome::Failed {
        step: String::new(),
        error: "executor iteration bound exceeded".to_string(),
    })
}

enum HandoffStep {
    Parked,
    Advance,
    Failed(String),
}

/// Handoff step boundary (slice 4): open a handoff and park; on later
/// boundaries, notice a return or an expiry. Expiry follows the step's
/// on_expire policy; a late return is journaled but never resurrects the
/// step (see `return_handoff`).
fn handoff_boundary(
    store: &JobStore,
    job_id: &str,
    step: &StepSpec,
    state: &JobState,
    fence: &Fence,
    worker: &Actor,
) -> Result<HandoffStep> {
    let sstate = state
        .steps
        .iter()
        .find(|s| s.id == step.id)
        .ok_or_else(|| anyhow!("handoff step missing from state"))?;
    if sstate.status == StepStatus::Pending {
        fenced_append(
            store,
            job_id,
            worker,
            "step_started",
            json!({ "step": step.id, "attempt": 1 }),
            fence,
        )?;
        let ttl = step.handoff_ttl_ms.unwrap_or(60_000);
        let deadline = now_ms() + ttl;
        let worker_id = if step.worker.is_empty() {
            format!("subagent:{}", step.id)
        } else {
            step.worker.clone()
        };
        let hid = store.open_handoff(job_id, &step.id, &worker_id, deadline)?;
        fenced_append(
            store,
            job_id,
            worker,
            "handoff_started",
            json!({ "step": step.id, "handoff_id": hid, "worker": worker_id, "deadline_ms": deadline }),
            fence,
        )?;
        return Ok(HandoffStep::Parked);
    }
    // Started: returned already? (fold marks Done on handoff_returned, so a
    // still-Started step has no return yet.) Check expiry.
    if let Some((hid, _w, deadline)) = store.open_handoff_for(job_id, &step.id)? {
        if now_ms() > deadline {
            let _ = store.close_handoff(&hid, "expired", None);
            let policy = match step.on_expire {
                ExpirePolicy::Continue => "continue",
                ExpirePolicy::FailJob => "fail",
                ExpirePolicy::RetryOnce => {
                    if sstate.attempts >= 2 {
                        "continue"
                    } else {
                        "retry"
                    }
                }
            };
            fenced_append(
                store,
                job_id,
                worker,
                "handoff_expired",
                json!({ "step": step.id, "handoff_id": hid, "policy": policy }),
                fence,
            )?;
            match policy {
                "fail" => {
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "job_failed",
                        json!({ "step": step.id, "error": "handoff expired" }),
                        fence,
                    )?;
                    return Ok(HandoffStep::Failed("handoff expired".to_string()));
                }
                "retry" => {
                    let ttl = step.handoff_ttl_ms.unwrap_or(60_000);
                    let deadline = now_ms() + ttl;
                    let worker_id = if step.worker.is_empty() {
                        format!("subagent:{}", step.id)
                    } else {
                        step.worker.clone()
                    };
                    let hid2 = store.open_handoff(job_id, &step.id, &worker_id, deadline)?;
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "step_started",
                        json!({ "step": step.id, "attempt": sstate.attempts + 1 }),
                        fence,
                    )?;
                    fenced_append(
                        store,
                        job_id,
                        worker,
                        "handoff_started",
                        json!({ "step": step.id, "handoff_id": hid2, "worker": worker_id, "deadline_ms": deadline }),
                        fence,
                    )?;
                    return Ok(HandoffStep::Parked);
                }
                _ => return Ok(HandoffStep::Advance), // fold marks Done on expiry-continue
            }
        }
    }
    Ok(HandoffStep::Parked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{approve_step, collect_reports, return_handoff, set_control};
    use crate::test_support::{
        journal_crashed_step, per_shell, plan, run_opts, step, sys, CountingEffector,
    };
    use rusqlite::params;

    #[test]
    fn executor_completes_job_and_reports_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s2",
                StepClass::SideEffecting,
                Idempotency::Keyed,
                StepAction::AppendRecord {
                    path: "records.txt".into(),
                    record: "hello".into(),
                },
            ),
            step(
                "s3",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::SleepMs { ms: 1 },
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.status, JobStatus::Completed);
        assert_eq!(state.steps_done, 3);
        assert_eq!(state.loop_passes_used, 3);
        let text = std::fs::read_to_string(dir.path().join("records.txt")).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("hello"));
        let reports = collect_reports(&store, &job).unwrap();
        assert_eq!(reports.step_summaries.len(), 3);
        assert!(reports.completion_report.is_some());
        // Exactly one completion report even if run again.
        let outcome2 = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome2, RunOutcome::Completed));
        let reports2 = collect_reports(&store, &job).unwrap();
        assert_eq!(reports2.step_summaries.len(), 3);
    }

    /// A worker that dies while saving a finished step, or the finished job,
    /// must not leave it marked done with its report missing.
    #[test]
    fn a_crash_while_saving_never_loses_a_report() {
        for blocked in ["step_summary", "completion_report"] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("jobs.db");
            let store = JobStore::open(&db).unwrap();
            let p = plan(vec![step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            )]);
            let job = store.create_job(&p, &sys()).unwrap();
            let eff = CountingEffector::default();

            // Refuse the second write of the pair, as a crash there would.
            let raw = rusqlite::Connection::open(&db).unwrap();
            raw.execute_batch(&format!(
                "CREATE TRIGGER crash BEFORE INSERT ON events WHEN NEW.kind = '{blocked}'
                 BEGIN SELECT RAISE(ABORT, 'simulated crash'); END;"
            ))
            .unwrap();
            let err = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap_err();
            assert!(err.to_string().contains("simulated crash"), "{err}");
            let state = store.get_state(&job).unwrap();
            assert_ne!(state.status, JobStatus::Completed, "{blocked}");

            raw.execute_batch("DROP TRIGGER crash;").unwrap();
            let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
            assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
            let reports = collect_reports(&store, &job).unwrap();
            assert_eq!(reports.step_summaries.len(), 1, "{blocked}");
            assert!(reports.completion_report.is_some(), "{blocked}");
        }
    }

    #[test]
    fn run_job_syncs_job_records_cache_on_exit() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![step(
            "s1",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed));
        let report = store.reconcile(&job).unwrap();
        assert!(
            !report.drifted,
            "job_records cache should stay in sync on run_job exit"
        );
        let (cached_json, _) = store.cached_state(&job).unwrap().unwrap();
        let cached: Value = serde_json::from_str(&cached_json).unwrap();
        assert_eq!(cached["status"], "completed");
    }

    #[test]
    fn control_pause_then_resume_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let store2 = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s2",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Pause from a second handle (the "phone") while worker runs:
        // set control before start -> run must not execute anything.
        set_control(
            &store2,
            &job,
            &Actor::new("op", ActorRole::Human),
            Control::Pause,
        )
        .unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Paused), "{outcome:?}");
        assert_eq!(eff.count("s1"), 0);
        // Resume.
        set_control(
            &store2,
            &job,
            &Actor::new("op", ActorRole::Human),
            Control::Run,
        )
        .unwrap();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        // Stop: a fresh job stopped at the first boundary.
        let job2 = store.create_job(&p, &sys()).unwrap();
        set_control(
            &store2,
            &job2,
            &Actor::new("op", ActorRole::Human),
            Control::StopAtCheckpoint,
        )
        .unwrap();
        let outcome = run_job(&store, &job2, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Stopped), "{outcome:?}");
        assert_eq!(store.get_state(&job2).unwrap().status, JobStatus::Stopped);
        // Kill.
        let job3 = store.create_job(&p, &sys()).unwrap();
        set_control(
            &store2,
            &job3,
            &Actor::new("op", ActorRole::Human),
            Control::Kill,
        )
        .unwrap();
        let outcome = run_job(&store, &job3, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Killed), "{outcome:?}");
        assert_eq!(store.get_state(&job3).unwrap().status, JobStatus::Killed);
    }

    #[test]
    fn budget_loop_passes_parks_job() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s2",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "s3",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        for s in &mut p.steps {
            s.loop_passes = 10;
        }
        p.budget.max_loop_passes = 15;
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::BudgetParked { .. }),
            "{outcome:?}"
        );
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.status, JobStatus::BudgetParked);
        assert_eq!(state.steps_done, 2);
    }

    #[test]
    fn approval_gate_parks_until_human_approves() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![
            step(
                "pay",
                StepClass::ConfirmFirst,
                Idempotency::Keyed,
                StepAction::AppendRecord {
                    path: "ledger.txt".into(),
                    record: "paid".into(),
                },
            ),
            step(
                "after",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingApproval { .. }),
            "{outcome:?}"
        );
        assert_eq!(eff.count("pay"), 0);
        assert_eq!(
            store.get_state(&job).unwrap().status,
            JobStatus::AwaitingApproval
        );
        // A worker cannot approve its own gated step.
        assert!(approve_step(
            &store,
            &job,
            "pay",
            &Actor::new("worker-1", ActorRole::Worker)
        )
        .is_err());
        // Human approves; the job proceeds.
        approve_step(&store, &job, "pay", &Actor::new("op", ActorRole::Human)).unwrap();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("pay"), 1);
    }

    #[test]
    fn unsafe_step_in_flight_at_crash_blocks_resume() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "danger",
            StepClass::SideEffecting,
            Idempotency::Unsafe,
            StepAction::Shell {
                command: "true".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        journal_crashed_step(&store, &job, "danger");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::NeedsAttention { .. }),
            "{outcome:?}"
        );
        assert_eq!(eff.count("danger"), 0, "unsafe step must never re-execute");
        assert_eq!(
            store.get_state(&job).unwrap().status,
            JobStatus::NeedsAttention
        );
    }

    #[test]
    fn keyed_step_recovery_skips_effect_already_in_world() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "rec",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "records.txt".into(),
                record: "row-1".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // The effect DID happen before the crash (sink holds the key).
        let key = idem_key(&job, "rec");
        std::fs::write(dir.path().join("records.txt"), format!("{key}\trow-1\n")).unwrap();
        journal_crashed_step(&store, &job, "rec");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(
            eff.count("rec"),
            0,
            "effect present in world: must not re-execute"
        );
        let text = std::fs::read_to_string(dir.path().join("records.txt")).unwrap();
        assert_eq!(text.lines().count(), 1);
        let state = store.get_state(&job).unwrap();
        assert!(state.steps[0].recovered);
    }

    #[test]
    fn done_marker_step_recovery_skips_when_marker_present() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "raw",
            StepClass::SideEffecting,
            Idempotency::DoneMarker,
            StepAction::AppendRaw {
                path: "raw.txt".into(),
                record: "raw-1".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Effect happened: line appended + marker dropped, then crash.
        std::fs::write(dir.path().join("raw.txt"), "raw-1\n").unwrap();
        let key = idem_key(&job, "raw");
        let marker = marker_path(dir.path(), "raw.txt", &key).unwrap();
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, &key).unwrap();
        journal_crashed_step(&store, &job, "raw");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("raw"), 0);
        let text = std::fs::read_to_string(dir.path().join("raw.txt")).unwrap();
        assert_eq!(
            text.lines().count(),
            1,
            "non-deduping sink must not gain a second line"
        );
    }

    /// The worker can die after the line is on disk but before the done-marker
    /// is. The resumed worker must neither add the line twice nor skip it.
    #[test]
    fn raw_append_without_its_marker_is_added_exactly_once() {
        // An earlier step wrote the same text, so the line alone proves nothing.
        let before = "raw-1\n";
        for (sink_at_crash, runs) in [("raw-1\nraw-1\n", 0), ("raw-1\n", 1)] {
            let dir = tempfile::tempdir().unwrap();
            let store = JobStore::in_memory().unwrap();
            let p = plan(vec![step(
                "raw",
                StepClass::SideEffecting,
                Idempotency::DoneMarker,
                StepAction::AppendRaw {
                    path: "raw.txt".into(),
                    record: "raw-1".into(),
                },
            )]);
            let job = store.create_job(&p, &sys()).unwrap();
            let sink = dir.path().join("raw.txt");
            std::fs::write(&sink, sink_at_crash).unwrap();
            let marker = marker_path(dir.path(), "raw.txt", &idem_key(&job, "raw")).unwrap();
            let start = format!("{}\n", before.len());
            write_synced(&marker.with_extension("start"), start.as_bytes()).unwrap();
            journal_crashed_step(&store, &job, "raw");

            let eff = CountingEffector::default();
            let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
            assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
            assert_eq!(eff.count("raw"), runs);
            assert_eq!(std::fs::read_to_string(&sink).unwrap(), "raw-1\nraw-1\n");
        }
    }

    #[test]
    fn keyed_step_recovery_reexecutes_when_effect_absent() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "rec",
            StepClass::SideEffecting,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "records.txt".into(),
                record: "row-1".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        journal_crashed_step(&store, &job, "rec");
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(eff.count("rec"), 1);
        let text = std::fs::read_to_string(dir.path().join("records.txt")).unwrap();
        assert_eq!(text.lines().count(), 1);
    }

    #[test]
    fn handoff_return_completes_step() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h = step(
            "delegate",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h.handoff_ttl_ms = Some(60_000);
        let p = plan(vec![
            h,
            step(
                "after",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingHandoff { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            store.get_state(&job).unwrap().status,
            JobStatus::AwaitingHandoff
        );
        let sub = Actor::new("subagent:delegate", ActorRole::Subagent);
        let late = return_handoff(&store, &job, "delegate", "done: 3 files", &sub).unwrap();
        assert!(!late);
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
    }

    #[test]
    fn handoff_expiry_continue_and_late_return_journaled() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h = step(
            "delegate",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h.handoff_ttl_ms = Some(40);
        h.on_expire = ExpirePolicy::Continue;
        let p = plan(vec![
            h,
            step(
                "after",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingHandoff { .. }));
        std::thread::sleep(std::time::Duration::from_millis(70));
        // The subagent never returns: expiry lets the job move on.
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.steps_done, 2);
        // A late return is journaled as late and resurrects nothing.
        let sub = Actor::new("subagent:delegate", ActorRole::Subagent);
        let late = return_handoff(&store, &job, "delegate", "sorry, late", &sub).unwrap();
        assert!(late);
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.status, JobStatus::Completed);
        assert_eq!(state.steps_done, 2);
        let evs = store.events(&job).unwrap();
        assert!(evs.iter().any(|e| e.kind == "handoff_expired"));
        assert!(evs
            .iter()
            .any(|e| e.kind == "handoff_returned" && e.payload["late"] == json!(true)));
    }

    #[test]
    fn handoff_expiry_fail_job_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h = step(
            "delegate",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h.handoff_ttl_ms = Some(40);
        h.on_expire = ExpirePolicy::FailJob;
        let p = plan(vec![h]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(70));
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Failed);
    }

    #[test]
    fn failing_step_fails_job() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![
            step(
                "ok",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            step(
                "boom",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Fail {
                    message: "nope".into(),
                },
            ),
            step(
                "never",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(eff.count("never"), 0);
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Failed);
    }

    #[test]
    fn parked_job_releases_lease_for_immediate_resume() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "gate",
            StepClass::ConfirmFirst,
            Idempotency::Keyed,
            StepAction::AppendRecord {
                path: "out.txt".into(),
                record: "approved".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(
            &store,
            &job,
            &eff,
            &RunOptions::new("owner-a", dir.path().to_path_buf()),
        )
        .unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingApproval { .. }),
            "{outcome:?}"
        );
        // Lease must be released on park so owner-b can resume immediately after approval.
        assert!(store.lease(&job).unwrap().is_none());
        approve_step(&store, &job, "gate", &Actor::new("jeff", ActorRole::Human)).unwrap();
        let outcome2 = run_job(
            &store,
            &job,
            &eff,
            &RunOptions::new("owner-b", dir.path().to_path_buf()),
        )
        .unwrap();
        assert!(matches!(outcome2, RunOutcome::Completed), "{outcome2:?}");
    }

    #[test]
    fn active_wall_budget_excludes_parked_wait_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut p = plan(vec![
            step(
                "gate",
                StepClass::ConfirmFirst,
                Idempotency::Keyed,
                StepAction::AppendRecord {
                    path: "a.txt".into(),
                    record: "ok".into(),
                },
            ),
            step(
                "done",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
        ]);
        p.budget.max_wall_secs = 60;
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        assert!(matches!(
            run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap(),
            RunOutcome::AwaitingApproval { .. }
        ));
        // Simulate the job sitting parked overnight (10 hours ago creation timestamp).
        {
            let conn = store.conn.lock().unwrap();
            let ten_hours_ago = now_ms() - 10 * 3_600 * 1_000;
            conn.execute(
                "UPDATE events SET ts_ms = ?1 WHERE job_id = ?2",
                params![ten_hours_ago, job],
            )
            .unwrap();
        }
        approve_step(&store, &job, "gate", &Actor::new("jeff", ActorRole::Human)).unwrap();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::Completed),
            "overnight park must not trip active wall-clock budget: {outcome:?}"
        );
    }

    #[test]
    fn resolve_confined_blocks_traversal_and_absolute_escape() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        assert!(resolve_confined(&work, "sub/file.txt").is_ok());
        assert!(resolve_confined(&work, "../escape.txt").is_err());
        assert!(resolve_confined(&work, "/etc/passwd").is_err());
    }

    #[test]
    fn mid_step_kill_terminates_running_shell_process() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("jobs.db");
        let store = JobStore::open(&db).unwrap();
        let p = plan(vec![step(
            "slow",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Shell {
                command: "sleep 15".into(),
            },
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let db_killer = db.clone();
        let job_killer = job.clone();
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let s2 = JobStore::open(&db_killer).unwrap();
            set_control(
                &s2,
                &job_killer,
                &Actor::new("jeff", ActorRole::Human),
                Control::Kill,
            )
            .unwrap();
        });
        let t0 = std::time::Instant::now();
        let outcome = run_job(&store, &job, &FsEffector, &run_opts(dir.path())).unwrap();
        killer.join().unwrap();
        assert!(matches!(outcome, RunOutcome::Killed), "{outcome:?}");
        assert!(
            t0.elapsed() < Duration::from_secs(4),
            "mid-step kill took too long: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn shell_step_large_output_does_not_deadlock_and_exact_budget_completes() {
        use crate::api::deny_step;
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let mut p = plan(vec![step(
            "s1",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Shell {
                // Emit 160 KB to stdout + 80 KB to stderr (exceeds the 64 KB Linux
                // pipe buffer and the 4 KB Windows default) without needing Python.
                command: per_shell(
                    "python3 -c 'import sys; sys.stdout.write(\"A\"*163840); sys.stderr.write(\"E\"*81920)'",
                    "[Console]::Out.Write('A' * 163840); [Console]::Error.Write('E' * 81920)",
                ),
            },
        )]);
        p.budget.max_steps = 1; // exact step count: must complete, NOT park as BudgetParked!
        p.validate().unwrap();
        let sys = Actor::new("test", ActorRole::System);
        let jid = store.create_job(&p, &sys).unwrap();
        let opts = RunOptions::new("w1", dir.path().join("work"));
        let outcome = run_job(&store, &jid, &FsEffector, &opts).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "got {outcome:?}");

        // Denying a step on an already-Completed job must be rejected (cannot retroactively flip to Failed)
        let human = Actor::new("op", ActorRole::Human);
        assert!(deny_step(&store, &jid, "s1", &human).is_err());
        assert_eq!(store.get_state(&jid).unwrap().status, JobStatus::Completed);
    }
}
