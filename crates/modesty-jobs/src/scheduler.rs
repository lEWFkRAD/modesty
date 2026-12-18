use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use modesty_effects::path_contains_component_subsequence;

use crate::api::list_jobs;
use crate::store::{fold_state, Checkpoint, JobStore};
use crate::worker::{
    canonicalize_best_effort, job_workdir, run_job, Effector, RunOptions, RunOutcome,
};
use crate::{
    now_ms, Actor, ActorRole, Control, JobPlan, JobState, JobStatus, JournalEvent, VersionPin,
};

// ---------------------------------------------------------------------------
// Resume: detection, reconciliation, revalidation (slice 2)
// ---------------------------------------------------------------------------

/// Resume-on-start detection: every non-terminal job is resumable work.
pub fn detect_resumable(store: &JobStore) -> Result<Vec<JobState>> {
    Ok(list_jobs(store)?
        .into_iter()
        .filter(|s| !s.status.is_terminal())
        .collect())
}

/// The job's effective pin: the creation pin, updated by any re-pin events.
pub fn effective_pin(store: &JobStore, job_id: &str) -> Result<VersionPin> {
    let mut pin = store.plan(job_id)?.pin;
    for ev in store.events(job_id)? {
        if ev.kind == "job_repinned" {
            if let Some(p) = ev.payload.get("new_pin") {
                if let Ok(np) = serde_json::from_value::<VersionPin>(p.clone()) {
                    pin = np;
                }
            }
        }
    }
    Ok(pin)
}

#[derive(Debug, Default, Deserialize)]
struct JobScopeEntry {
    #[serde(default)]
    allowed_roots: Vec<String>,
    #[serde(default)]
    denied_subpaths: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct JobScopesFile {
    #[serde(default)]
    scopes: BTreeMap<String, JobScopeEntry>,
}

fn builtin_job_scopes() -> BTreeMap<String, JobScopeEntry> {
    let mut scopes = BTreeMap::new();
    scopes.insert(
        "code".to_string(),
        JobScopeEntry {
            allowed_roots: vec![
                "~/modesty".to_string(),
                "~/basalt-tir-rsi".to_string(),
                "~/model-tests/basalt-inkling-20261121".to_string(),
                "~/recursive-self-improving-loopers".to_string(),
            ],
            denied_subpaths: vec!["contoso-ledger".to_string(), "contoso-portal".to_string()],
        },
    );
    scopes.insert(
        "accounting".to_string(),
        JobScopeEntry {
            allowed_roots: vec![
                "~/contoso-ledger".to_string(),
                "~/contoso-portal".to_string(),
            ],
            denied_subpaths: vec![],
        },
    );
    scopes.insert(
        "fleet".to_string(),
        JobScopeEntry {
            allowed_roots: vec![],
            denied_subpaths: vec!["~".to_string()],
        },
    );
    scopes.insert(
        "personal".to_string(),
        JobScopeEntry {
            allowed_roots: vec!["~/Documents".to_string(), "~/Notes".to_string()],
            denied_subpaths: vec!["contoso-ledger".to_string(), "contoso-portal".to_string()],
        },
    );
    scopes.insert("default".to_string(), JobScopeEntry::default());
    scopes
}

fn load_job_scopes_checked(data_dir: &Path) -> Result<BTreeMap<String, JobScopeEntry>> {
    let mut merged = builtin_job_scopes();
    let path = data_dir.join("scopes.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(merged),
        Err(e) => {
            anyhow::bail!(
                "{} is invalid: {e}; refusing scope-checked access until it is fixed",
                path.display()
            );
        }
    };
    let parsed: JobScopesFile = toml::from_str(&text).map_err(|e| {
        anyhow!(
            "{} is invalid: {e}; refusing scope-checked access until it is fixed",
            path.display()
        )
    })?;
    for (key, def) in parsed.scopes {
        let norm = key.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            merged.insert(norm, def);
        }
    }
    Ok(merged)
}

/// Scope revalidation (brief gap 10): permissions are what scopes.toml says
/// NOW, not what it said when the job started.
pub fn revalidate_scope(plan: &JobPlan, data_dir: &Path, workdir_root: &Path) -> Result<()> {
    let scopes = load_job_scopes_checked(data_dir)?;
    let scope_key = plan.scope.trim().to_ascii_lowercase();
    let def = scopes
        .get(&scope_key)
        .or_else(|| scopes.get(&plan.scope))
        .ok_or_else(|| anyhow!("scope '{}' no longer exists in scopes.toml", plan.scope))?;
    if !def.allowed_roots.is_empty() {
        let wd = canonicalize_best_effort(&job_workdir(plan, workdir_root));
        let ok = def.allowed_roots.iter().any(|r| {
            let root = canonicalize_best_effort(&modesty_effects::expand_path(r));
            wd.starts_with(&root)
        });
        if !ok {
            anyhow::bail!(
                "job workdir {} is no longer inside scope '{}' allowed roots",
                wd.display(),
                plan.scope
            );
        }
        for denied in &def.denied_subpaths {
            // Match on path components, not '/', so Windows paths and
            // multi-segment entries like "private/keys" are caught too.
            if path_contains_component_subsequence(&wd, Path::new(denied)) {
                anyhow::bail!("job workdir is inside denied subpath '{denied}'");
            }
        }
    }
    Ok(())
}

/// Validate a checkpoint hint against the journal: fold the journal up to
/// the checkpoint's recorded seq and compare cursors. Returns Ok(true) when
/// the hint is consistent, Ok(false) when it must be discarded.
pub fn validate_checkpoint(store: &JobStore, job_id: &str, cp: &Checkpoint) -> Result<bool> {
    if cp.invalidated {
        return Ok(false);
    }
    let recorded: Value = serde_json::from_str(&cp.state_json)?;
    let recorded_seq = recorded
        .get("last_seq")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    let plan = store.plan(job_id)?;
    let events: Vec<JournalEvent> = store
        .events(job_id)?
        .into_iter()
        .filter(|e| e.seq <= recorded_seq)
        .collect();
    if events.iter().map(|e| e.seq).max() != Some(recorded_seq) && recorded_seq != 0 {
        // The journal does not reach the checkpoint's seq: torn or foreign.
        if !events.iter().any(|e| e.seq == recorded_seq) {
            return Ok(false);
        }
    }
    let folded = fold_state(job_id, &plan, &events);
    let rec_steps_done = recorded
        .get("steps_done")
        .and_then(|v| v.as_u64())
        .unwrap_or(u64::MAX);
    let rec_current = recorded.get("current_step").cloned().unwrap_or(Value::Null);
    let folded_current = serde_json::to_value(folded.current_step)?;
    Ok(folded.steps_done as u64 == rec_steps_done && folded_current == rec_current)
}

#[derive(Debug, Clone)]
pub struct ResumeOptions {
    pub run: RunOptions,
    pub data_dir: PathBuf,
    pub current_pin: VersionPin,
    /// Explicitly accept a version change: re-pin the job and continue.
    /// Without this, a version mismatch blocks (never silent continuation).
    pub accept_new_version: bool,
}

/// Full resume path: detect state, revalidate scope, check the version pin,
/// validate/invalidate checkpoint hints, then run.
pub fn resume_job(
    store: &JobStore,
    job_id: &str,
    effector: &dyn Effector,
    opts: &ResumeOptions,
) -> Result<RunOutcome> {
    let system = Actor::new("resume", ActorRole::System);
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        return Ok(RunOutcome::AlreadyTerminal {
            status: state.status,
        });
    }
    // Revalidate scope first so a job previously blocked by `scope_revalidation_failed`
    // can unblock once `scopes.toml` is fixed without requiring `--accept-new-version`.
    if let Err(e) = revalidate_scope(&state.plan, &opts.data_dir, &opts.run.workdir_root) {
        let msg = format!("{e:#}");
        store.append_event(
            job_id,
            &system,
            "scope_revalidation_failed",
            json!({ "reason": msg }),
            None,
        )?;
        let _ = store.rebuild_cache(job_id);
        return Ok(RunOutcome::Blocked { reason: msg });
    }
    let was_scope_blocked = state
        .block_reason
        .as_deref()
        .is_some_and(|r| r.contains("scope") || r.contains("denied") || r.contains("outside"));
    if was_scope_blocked {
        store.append_event(job_id, &system, "scope_revalidated", json!({}), None)?;
        let _ = store.rebuild_cache(job_id);
    }
    // If the job was blocked by a non-scope reason (e.g. version_mismatch), still require
    // explicit `--accept-new-version` unless it was only blocked by scope revalidation.
    if state.status == JobStatus::Blocked && !was_scope_blocked && !opts.accept_new_version {
        return Ok(RunOutcome::Blocked {
            reason: state.block_reason.clone().unwrap_or_default(),
        });
    }
    // Version pinning (amendment 5.4).
    let pin = effective_pin(store, job_id)?;
    let diff = pin.diff_fields(&opts.current_pin);
    if !diff.is_empty() {
        store.invalidate_checkpoints(job_id)?;
        store.append_event(
            job_id,
            &system,
            "version_mismatch",
            json!({
                "fields": diff,
                "job_pin": pin,
                "current_pin": opts.current_pin,
            }),
            None,
        )?;
        store.append_event(
            job_id,
            &system,
            "kv_checkpoint_invalidated",
            json!({ "reason": "version_mismatch" }),
            None,
        )?;
        if !opts.accept_new_version {
            let _ = store.rebuild_cache(job_id);
            return Ok(RunOutcome::Blocked {
                reason: format!("version mismatch in fields: {}", diff.join(", ")),
            });
        }
        store.append_event(
            job_id,
            &system,
            "job_repinned",
            json!({ "new_pin": opts.current_pin }),
            None,
        )?;
        let _ = store.rebuild_cache(job_id);
    }
    // Checkpoint hint validation.
    if let Some(cp) = store.latest_checkpoint(job_id)? {
        match validate_checkpoint(store, job_id, &cp) {
            Ok(true) => {
                store.append_event(
                    job_id,
                    &system,
                    "checkpoint_validated",
                    json!({ "seq": cp.seq }),
                    None,
                )?;
            }
            _ => {
                store.append_event(
                    job_id,
                    &system,
                    "checkpoint_discarded",
                    json!({ "seq": cp.seq }),
                    None,
                )?;
            }
        }
    }
    run_job(store, job_id, effector, &opts.run)
}

// ---------------------------------------------------------------------------
// Scheduler re-entry & health (slice 3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct SchedulerHealth {
    pub last_heartbeat_ms: Option<i64>,
    pub gap_ms: Option<i64>,
    /// True when the gap since the last heartbeat exceeds 2x the expected
    /// interval: a missed firing is itself a reportable event (brief §4.3).
    pub missed: bool,
}

pub fn scheduler_health(store: &JobStore, expected_interval_ms: i64) -> Result<SchedulerHealth> {
    let last = store.last_scheduler_heartbeat()?;
    let gap = last.map(|t| now_ms() - t);
    let missed = match gap {
        Some(g) => g > 2 * expected_interval_ms,
        None => true,
    };
    Ok(SchedulerHealth {
        last_heartbeat_ms: last,
        gap_ms: gap,
        missed,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct TickReport {
    pub heartbeat_id: i64,
    pub resumed: Vec<(String, RunOutcome)>,
    pub skipped: Vec<(String, String)>,
}

pub type TickCandidates = (i64, Vec<String>, Vec<(String, String)>);

/// Write the scheduler heartbeat first, then partition all resumable jobs into
/// `(eligible_job_ids, skipped_reasons)`. Expired `AwaitingHandoff` jobs are
/// included in `eligible_job_ids` so their `on_expire` policy fires promptly
/// instead of hanging forever.
pub fn collect_tick_candidates(store: &JobStore, scheduler_id: &str) -> Result<TickCandidates> {
    let scheduler = Actor::new(scheduler_id, ActorRole::Scheduler);
    let hb = store.scheduler_heartbeat(scheduler_id, "tick")?;
    let _ = store.append_event(
        // Heartbeat event lands in the scheduler's own pseudo-job stream so
        // it is visible in the same journal tooling.
        "__scheduler__",
        &scheduler,
        "scheduler_heartbeat",
        json!({ "scheduler": scheduler_id }),
        None,
    );
    let mut eligible = Vec::new();
    let mut skipped = Vec::new();
    let now = now_ms();
    for state in detect_resumable(store)? {
        if state.control == Control::Pause {
            skipped.push((state.job_id.clone(), "paused".to_string()));
            continue;
        }
        if let Some(lease) = store.lease(&state.job_id)? {
            if lease.expires_ms > now {
                skipped.push((state.job_id.clone(), format!("lease live: {}", lease.owner)));
                continue;
            }
        }
        match state.status {
            JobStatus::AwaitingApproval | JobStatus::AwaitingVerification | JobStatus::Blocked => {
                skipped.push((
                    state.job_id.clone(),
                    format!("awaiting external action: {:?}", state.status),
                ));
                continue;
            }
            JobStatus::AwaitingHandoff => {
                let expired = state
                    .current_step
                    .and_then(|idx| state.plan.steps.get(idx))
                    .and_then(|step| {
                        store
                            .open_handoff_for(&state.job_id, &step.id)
                            .ok()
                            .flatten()
                    })
                    .map(|(_hid, _w, deadline)| now > deadline)
                    .unwrap_or(false);
                if !expired {
                    skipped.push((
                        state.job_id.clone(),
                        "awaiting external action: AwaitingHandoff".to_string(),
                    ));
                    continue;
                }
            }
            _ => {}
        }
        eligible.push(state.job_id);
    }
    Ok((hb, eligible, skipped))
}

/// One scheduler tick (driven by the systemd user timer): heartbeat first
/// (so a crash mid-tick still proves the timer fired), then resume every
/// resumable job whose lease is not live (including expired handoffs).
pub fn scheduler_tick(
    store: &JobStore,
    scheduler_id: &str,
    effector: &dyn Effector,
    resume_opts: &ResumeOptions,
) -> Result<TickReport> {
    let (hb, eligible, skipped) = collect_tick_candidates(store, scheduler_id)?;
    let mut resumed = Vec::new();
    for job_id in eligible {
        let outcome = resume_job(store, &job_id, effector, resume_opts)?;
        resumed.push((job_id, outcome));
    }
    Ok(TickReport {
        heartbeat_id: hb,
        resumed,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::api::set_control;
    use crate::store::KvHint;
    use crate::test_support::{pin, plan, run_opts, step, sys, CountingEffector};
    use crate::{unique_owner, ExpirePolicy, Fence, Idempotency, StepAction, StepClass};

    #[test]
    fn version_mismatch_blocks_then_repin_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let mut new_pin = pin();
        new_pin.weights_id = "weights-2".to_string();
        let ropts = ResumeOptions {
            run: run_opts(dir.path()),
            data_dir: data_dir.clone(),
            current_pin: new_pin.clone(),
            accept_new_version: false,
        };
        let outcome = resume_job(&store, &job, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Blocked { .. }), "{outcome:?}");
        assert_eq!(
            eff.count("a"),
            0,
            "version mismatch must not silently continue"
        );
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Blocked);
        // Explicit acceptance re-pins and completes.
        let ropts2 = ResumeOptions {
            accept_new_version: true,
            ..ropts
        };
        let outcome = resume_job(&store, &job, &eff, &ropts2).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        assert_eq!(effective_pin(&store, &job).unwrap().weights_id, "weights-2");
    }

    #[test]
    fn scope_revalidation_uses_current_scopes_file() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::write(
            data_dir.join("scopes.toml"),
            format!(
                "[scopes.jobtest]\nname = \"jobtest\"\nallowed_roots = ['{}']\n",
                allowed.display()
            ),
        )
        .unwrap();
        let store = JobStore::in_memory().unwrap();
        let eff = CountingEffector::default();
        // Workdir outside the allowed root: blocked at resume.
        let mut p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        p.scope = "jobtest".to_string();
        p.workdir = "outside".to_string();
        let job = store.create_job(&p, &sys()).unwrap();
        let ropts = ResumeOptions {
            run: run_opts(dir.path()),
            data_dir: data_dir.clone(),
            current_pin: pin(),
            accept_new_version: false,
        };
        let outcome = resume_job(&store, &job, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Blocked { .. }), "{outcome:?}");
        assert_eq!(eff.count("a"), 0);
        assert!(store
            .events(&job)
            .unwrap()
            .iter()
            .any(|e| e.kind == "scope_revalidation_failed"));
        // Workdir inside the allowed root: resumes fine.
        let mut p2 = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        p2.scope = "jobtest".to_string();
        p2.workdir = allowed.join("wd").to_string_lossy().to_string();
        let job2 = store.create_job(&p2, &sys()).unwrap();
        let outcome = resume_job(&store, &job2, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");

        // Scope revalidation also defeats lexical `..` escape.
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let mut p_escape = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        p_escape.scope = "jobtest".into();
        p_escape.workdir = format!("{}/../escape", allowed.display());
        assert!(revalidate_scope(&p_escape, &data_dir, &work).is_err());
    }

    #[test]
    fn checkpoint_hint_validates_and_tampered_hint_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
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
        let eff = CountingEffector::default();
        run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        let cp = store
            .latest_checkpoint(&job)
            .unwrap()
            .expect("executor writes checkpoints");
        assert!(validate_checkpoint(&store, &job, &cp).unwrap());
        // Tamper: a foreign checkpoint claiming progress the journal lacks.
        let bogus = Checkpoint {
            job_id: job.clone(),
            seq: 9999,
            state_json: serde_json::to_string(&store.get_state(&job).unwrap()).unwrap(),
            kv_hint: None,
            created_ms: now_ms(),
            invalidated: false,
        };
        // state_json's last_seq (real) won't match a fold that includes a
        // fabricated cursor: craft one with wrong steps_done instead.
        let mut v: Value = serde_json::from_str(&bogus.state_json).unwrap();
        v["steps_done"] = json!(42);
        let bogus2 = Checkpoint {
            state_json: v.to_string(),
            ..bogus
        };
        assert!(!validate_checkpoint(&store, &job, &bogus2).unwrap());
        // Invalidated checkpoints never validate.
        store.invalidate_checkpoints(&job).unwrap();
        let cp2 = store.latest_checkpoint(&job).unwrap().unwrap();
        assert!(!validate_checkpoint(&store, &job, &cp2).unwrap());
    }

    #[test]
    fn kv_hint_invalidation_on_version_change() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Stash a KV hint pinned to the job's current version.
        let lease = store.acquire_lease(&job, "worker-1", 60_000).unwrap();
        let fence = Fence {
            owner: "worker-1".to_string(),
            epoch: lease.epoch,
        };
        store
            .write_checkpoint(
                &job,
                &fence,
                Some(KvHint {
                    kv_ref: "kv://seg/1".into(),
                    pin: pin(),
                }),
            )
            .unwrap();
        store.release_lease(&job, &fence).unwrap();
        let cp = store.latest_checkpoint(&job).unwrap().unwrap();
        assert!(!cp.invalidated);
        assert!(cp.kv_hint.is_some());
        // Resume under new weights: hint invalidated, job blocked.
        let mut new_pin = pin();
        new_pin.weights_id = "weights-2".to_string();
        let eff = CountingEffector::default();
        let ropts = ResumeOptions {
            run: run_opts(dir.path()),
            data_dir,
            current_pin: new_pin,
            accept_new_version: false,
        };
        let outcome = resume_job(&store, &job, &eff, &ropts).unwrap();
        assert!(matches!(outcome, RunOutcome::Blocked { .. }));
        let cp2 = store.latest_checkpoint(&job).unwrap().unwrap();
        assert!(
            cp2.invalidated,
            "KV hint must be invalidated by a version change"
        );
        assert!(store
            .events(&job)
            .unwrap()
            .iter()
            .any(|e| e.kind == "kv_checkpoint_invalidated"));
    }

    #[test]
    fn scheduler_tick_resumes_and_missed_fire_detectable() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let job = store.create_job(&p, &sys()).unwrap();
        let job2 = store.create_job(&p, &sys()).unwrap();
        set_control(
            &store,
            &job2,
            &Actor::new("op", ActorRole::Human),
            Control::Pause,
        )
        .unwrap();
        let eff = CountingEffector::default();
        let ropts = ResumeOptions {
            run: RunOptions::new("scheduler", dir.path().to_path_buf()),
            data_dir,
            current_pin: pin(),
            accept_new_version: false,
        };
        let report = scheduler_tick(&store, "systemd-timer", &eff, &ropts).unwrap();
        assert_eq!(report.resumed.len(), 1);
        assert_eq!(store.get_state(&job).unwrap().status, JobStatus::Completed);
        // Paused job is skipped, not resumed.
        assert!(report.skipped.iter().any(|(id, _)| id == &job2));
        assert_ne!(store.get_state(&job2).unwrap().status, JobStatus::Completed);
        // Heartbeat landed; health is fine on a generous interval...
        let health = scheduler_health(&store, 300_000).unwrap();
        assert!(!health.missed);
        // ...and a missed fire is detectable once heartbeats go stale.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("UPDATE scheduler_heartbeats SET ts_ms = 0", [])
                .unwrap();
        }
        let health = scheduler_health(&store, 300_000).unwrap();
        assert!(health.missed);
    }

    #[test]
    fn scheduler_tick_resumes_expired_handoff_and_skips_live_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut h_exp = step(
            "h1",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h_exp.handoff_ttl_ms = Some(1);
        h_exp.on_expire = ExpirePolicy::Continue;
        let job_exp = store
            .create_job(
                &plan(vec![
                    h_exp,
                    step(
                        "after",
                        StepClass::Plain,
                        Idempotency::Unsafe,
                        StepAction::Noop,
                    ),
                ]),
                &sys(),
            )
            .unwrap();
        let mut h_live = step(
            "h2",
            StepClass::Handoff,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        h_live.handoff_ttl_ms = Some(60_000);
        let job_live = store.create_job(&plan(vec![h_live]), &sys()).unwrap();

        let eff = CountingEffector::default();
        assert!(matches!(
            run_job(&store, &job_exp, &eff, &run_opts(dir.path())).unwrap(),
            RunOutcome::AwaitingHandoff { .. }
        ));
        assert!(matches!(
            run_job(&store, &job_live, &eff, &run_opts(dir.path())).unwrap(),
            RunOutcome::AwaitingHandoff { .. }
        ));
        std::thread::sleep(Duration::from_millis(10));

        let ropts = ResumeOptions {
            run: RunOptions::new(unique_owner("sched"), dir.path().to_path_buf()),
            data_dir,
            current_pin: pin(),
            accept_new_version: false,
        };
        let tick = scheduler_tick(&store, "systemd-timer", &eff, &ropts).unwrap();
        assert!(
            tick.resumed
                .iter()
                .any(|(id, out)| id == &job_exp && matches!(out, RunOutcome::Completed)),
            "expired handoff must be resumed by scheduler_tick: {tick:?}"
        );
        assert!(
            tick.skipped.iter().any(|(id, _)| id == &job_live),
            "non-expired handoff must still be skipped: {tick:?}"
        );
    }

    #[test]
    fn detect_resumable_lists_only_non_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let p = plan(vec![step(
            "a",
            StepClass::Plain,
            Idempotency::Unsafe,
            StepAction::Noop,
        )]);
        let done_job = store.create_job(&p, &sys()).unwrap();
        let open_job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        run_job(&store, &done_job, &eff, &run_opts(dir.path())).unwrap();
        let resumable = detect_resumable(&store).unwrap();
        assert_eq!(resumable.len(), 1);
        assert_eq!(resumable[0].job_id, open_job);
    }
}
