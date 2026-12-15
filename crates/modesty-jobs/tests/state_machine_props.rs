//! Randomized stateful property tests for the durable job state machine.
//!
//! Each test uses a deterministic SplitMix64 PRNG so failures are reproducible
//! and the suite compiles fully offline with zero additional crate dependencies.

use modesty_jobs::{
    fold_state, verify_job, Actor, ActorRole, Budget, Control, ExpectSpec, Fence, Idempotency,
    JobPlan, JobStore, StepAction, StepClass, StepSpec, VersionPin, MAX_NARRATIVE_ENTRIES,
    PLAN_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use std::path::Path;

struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }
}

fn sample_plan() -> JobPlan {
    let steps = vec![
        StepSpec {
            id: "s1".to_string(),
            title: "plain step".to_string(),
            class: StepClass::Plain,
            idempotency: Idempotency::Unsafe,
            action: StepAction::Noop,
            loop_passes: 1,
            est_ms: 10,
            expect: None,
            worker: String::new(),
            handoff_ttl_ms: None,
            on_expire: Default::default(),
        },
        StepSpec {
            id: "s2".to_string(),
            title: "side effecting step".to_string(),
            class: StepClass::SideEffecting,
            idempotency: Idempotency::Keyed,
            action: StepAction::WriteFile {
                path: "out.txt".to_string(),
                content: "done\n".to_string(),
            },
            loop_passes: 2,
            est_ms: 20,
            expect: None,
            worker: String::new(),
            handoff_ttl_ms: None,
            on_expire: Default::default(),
        },
        StepSpec {
            id: "s3".to_string(),
            title: "verify step".to_string(),
            class: StepClass::Verify,
            idempotency: Idempotency::Unsafe,
            action: StepAction::Noop,
            loop_passes: 0,
            est_ms: 5,
            expect: Some(ExpectSpec {
                file: String::new(),
                exists: false,
                contains: None,
                equals: None,
                command: Some("true".to_string()),
                immutable_paths: Vec::new(),
                base_git_sha: None,
            }),
            worker: String::new(),
            handoff_ttl_ms: None,
            on_expire: Default::default(),
        },
    ];
    JobPlan {
        schema: PLAN_SCHEMA_VERSION,
        goal: "property test job".to_string(),
        scope: "default".to_string(),
        workdir: String::new(),
        git_repo: None,
        git_base_ref: None,
        steps,
        budget: Budget::default(),
        pin: VersionPin::current("test-build", "test-weights", "loop", "nvfp4"),
        est_minutes: 0,
    }
}

fn open_store(dir: &Path) -> JobStore {
    JobStore::open(&dir.join("jobs.db")).expect("open jobs db")
}

fn worker(id: &str) -> Actor {
    Actor::new(id, ActorRole::Worker)
}

#[test]
fn lease_fencing_rejects_stale_epoch_writes_and_epochs_increase() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path());
    let plan = sample_plan();
    let owners = ["w0", "w1", "w2", "w3", "w4", "w5"];
    let mut rng = Rng::new(0x51D_C0DE_0001);

    // 200 deterministic sequences of interleaved takeover, renew, expire, steal.
    for seq in 0..200u64 {
        let job = store.create_job(&plan, &worker("creator")).unwrap();
        let mut fences: Vec<Fence> = Vec::new();
        let mut prev_epoch = 0i64;
        let acquisitions = 1 + rng.below(6);
        for step in 0..acquisitions {
            let owner = owners[rng.below(owners.len() as u64) as usize].to_string();
            // ttl_ms = 0 makes the lease immediately expired so the next acquire
            // is a legal takeover with a strictly larger epoch.
            let lease = store.acquire_lease(&job, &owner, 0).unwrap();
            assert_eq!(lease.epoch, prev_epoch + 1, "epoch must strictly increase");
            assert_eq!(lease.takeover, step > 0, "first acquire is not a takeover");
            assert_eq!(store.lease(&job).unwrap().unwrap().epoch, lease.epoch);
            prev_epoch = lease.epoch;
            fences.push(Fence {
                owner: owner.clone(),
                epoch: lease.epoch,
            });
        }

        let current = fences.last().unwrap().clone();
        let before = store.events(&job).unwrap().len();

        // Every older fence is rejected, both for appends and heartbeats.
        for stale in fences.iter().take(fences.len().saturating_sub(1)) {
            let err = store
                .append_event(
                    &job,
                    &worker(&stale.owner),
                    "step_started",
                    json!({"step": "s1"}),
                    Some(stale),
                )
                .is_err();
            assert!(err, "stale fence {stale:?} must be rejected");
            assert!(
                store.heartbeat_lease(&job, stale, 10_000).is_err(),
                "stale heartbeat {stale:?} must be rejected"
            );
            assert_eq!(store.events(&job).unwrap().len(), before);
        }

        // The current fence writes and renews successfully.
        store
            .append_event(
                &job,
                &worker(&current.owner),
                "step_started",
                json!({"step": "s1", "seq": seq}),
                Some(&current),
            )
            .unwrap();
        store.heartbeat_lease(&job, &current, 10_000).unwrap();
        assert_eq!(store.events(&job).unwrap().len(), before + 1);
    }
}

#[test]
fn verifier_role_separation_blocks_forged_verification() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path());
    let plan = sample_plan();
    let job = store.create_job(&plan, &worker("creator")).unwrap();

    // Drive prior steps to Done so the final Verify step is current.
    store
        .append_event(
            &job,
            &worker("runner"),
            "step_completed",
            json!({"step": "s1", "loop_passes": 1}),
            None,
        )
        .unwrap();
    store
        .append_event(
            &job,
            &worker("runner"),
            "step_completed",
            json!({"step": "s2", "loop_passes": 2}),
            None,
        )
        .unwrap();
    let before = store
        .events(&job)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "verification_result")
        .count();
    assert_eq!(before, 0);

    // No non-Verifier role may forge a verification_result event.
    for role in [
        ActorRole::Worker,
        ActorRole::Subagent,
        ActorRole::Scheduler,
        ActorRole::Human,
        ActorRole::System,
    ] {
        let actor = Actor::new("forger", role);
        let res = store.append_event(
            &job,
            &actor,
            "verification_result",
            json!({"step": "s3", "passes": true, "detail": "forged"}),
            None,
        );
        assert!(res.is_err(), "role {role:?} must not forge verification");
        let state = store.get_state(&job).unwrap();
        assert_eq!(state.verification_passes, None);
        assert!(
            verify_job(&store, &job, &actor, dir.path()).is_err(),
            "verify_job must reject role {role:?}"
        );
    }

    // 200 randomized attempts by non-Verifier roles never create a pass event.
    let mut rng = Rng::new(0x51D_C0DE_0002);
    let roles = [
        ActorRole::Worker,
        ActorRole::Subagent,
        ActorRole::Scheduler,
        ActorRole::Human,
        ActorRole::System,
    ];
    for i in 0..200u64 {
        let role = roles[rng.below(roles.len() as u64) as usize];
        let passes = rng.below(2) == 1;
        let actor = Actor::new(format!("forger-{i}"), role);
        let res = store.append_event(
            &job,
            &actor,
            "verification_result",
            json!({"step": "s3", "passes": passes}),
            None,
        );
        assert!(res.is_err());
    }
    let state = store.get_state(&job).unwrap();
    assert_eq!(state.status, modesty_jobs::JobStatus::AwaitingVerification);
    assert_eq!(state.verification_passes, None);

    // Only an ActorRole::Verifier can journal a passing verification.
    let verifier = Actor::new("verifier-1", ActorRole::Verifier);
    let passed = verify_job(&store, &job, &verifier, dir.path()).unwrap();
    assert!(passed);
    let state = store.get_state(&job).unwrap();
    assert_eq!(state.verification_passes, Some(true));
    assert_eq!(state.steps[2].status, modesty_jobs::StepStatus::Done);
    let passes_events = store
        .events(&job)
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == "verification_result"
                && e.role == "verifier"
                && e.payload.get("passes").and_then(Value::as_bool) == Some(true)
        })
        .count();
    assert_eq!(passes_events, 1);
}

#[test]
fn randomized_replay_equivalence_and_cache_reconciliation() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path());
    let plan = sample_plan();
    let mut rng = Rng::new(0x51D_C0DE_0003);
    let step_ids = ["s1", "s2", "s3"];
    let event_kinds = [
        "step_started",
        "step_effect_intent",
        "step_completed",
        "step_failed",
    ];
    let controls = [
        Control::Run,
        Control::Pause,
        Control::StopAtCheckpoint,
        Control::Kill,
    ];
    let roles = [ActorRole::Worker, ActorRole::Human, ActorRole::Scheduler];

    // 200 randomized operation sequences over real SQLite journals.
    for seq in 0..200u64 {
        let job = store.create_job(&plan, &worker("creator")).unwrap();
        let mut narrative_ids: Vec<i64> = Vec::new();
        let ops = 8 + rng.below(10);
        for op_idx in 0..ops {
            match rng.below(7) {
                0 => {
                    let st = step_ids[rng.below(step_ids.len() as u64) as usize];
                    let kind = event_kinds[rng.below(event_kinds.len() as u64) as usize];
                    let role = roles[rng.below(roles.len() as u64) as usize];
                    let actor = Actor::new(format!("a-{seq}-{op_idx}"), role);
                    let lp = rng.below(5);
                    let _ = store.append_event(
                        &job,
                        &actor,
                        kind,
                        json!({"step": st, "loop_passes": lp}),
                        None,
                    );
                }
                1 => {
                    let control = controls[rng.below(controls.len() as u64) as usize];
                    let actor = Actor::new("controller", ActorRole::Human);
                    let _ = modesty_jobs::set_control(&store, &job, &actor, control);
                }
                2 => {
                    let text = format!("narrative-{seq}-{op_idx}");
                    let supersedes = if !narrative_ids.is_empty() && rng.below(3) == 0 {
                        Some(narrative_ids[rng.below(narrative_ids.len() as u64) as usize])
                    } else {
                        None
                    };
                    let id = store
                        .append_narrative(
                            &job,
                            &worker("writer"),
                            "note",
                            &text,
                            &["ref".to_string()],
                            supersedes,
                        )
                        .unwrap();
                    narrative_ids.push(id);
                }
                3 => {
                    let owner = format!("owner-{}", rng.below(4));
                    let lease = store.acquire_lease(&job, &owner, 0).unwrap();
                    let fence = Fence {
                        owner: owner.clone(),
                        epoch: lease.epoch,
                    };
                    let _ = store.append_event(
                        &job,
                        &worker(&owner),
                        "step_started",
                        json!({"step": "s1"}),
                        Some(&fence),
                    );
                }
                4 => {
                    let stale_epoch = (rng.below(4) + 1) as i64;
                    let stale = Fence {
                        owner: "stale-owner".to_string(),
                        epoch: stale_epoch,
                    };
                    let _ = store.append_event(
                        &job,
                        &worker("stale-owner"),
                        "step_started",
                        json!({"step": "s1"}),
                        Some(&stale),
                    );
                }
                5 => {
                    let non_verifier = Actor::new("w", ActorRole::Worker);
                    let _ = store.append_event(
                        &job,
                        &non_verifier,
                        "verification_result",
                        json!({"step": "s3", "passes": true}),
                        None,
                    );
                }
                _ => {
                    let _ = store.rebuild_cache(&job);
                }
            }
        }

        // Folded state from the journal, live read path, and rebuilt cache agree.
        let stored_plan = store.plan(&job).unwrap();
        let events = store.events(&job).unwrap();
        let folded = fold_state(&job, &stored_plan, &events);
        let live = store.get_state(&job).unwrap();
        let folded_json = serde_json::to_value(&folded).unwrap();
        let live_json = serde_json::to_value(&live).unwrap();
        assert_eq!(folded_json, live_json, "fold vs live mismatch on seq {seq}");

        store.rebuild_cache(&job).unwrap();
        let (cached_json, upto_seq) = store.cached_state(&job).unwrap().unwrap();
        let cached_value: Value = serde_json::from_str(&cached_json).unwrap();
        assert_eq!(cached_value, live_json, "cache drift on seq {seq}");
        assert_eq!(upto_seq, live.last_seq, "cache seq drift on seq {seq}");

        let report = store.reconcile(&job).unwrap();
        assert!(!report.drifted, "clean cache reported drift on seq {seq}");
        assert_eq!(report.upto_seq, live.last_seq);

        // Narrative rows are never silently dropped or rewritten.
        let all = store.narrative_all(&job).unwrap();
        assert_eq!(all.len(), narrative_ids.len());
        for entry in &all {
            assert!(entry.text.starts_with("narrative-"));
        }
        let active = store.narrative_active(&job).unwrap();
        assert!(active.len() <= all.len());
    }
}

#[test]
fn narrative_cap_refuses_overflow_without_dropping_entries() {
    let store = JobStore::in_memory().unwrap();
    let plan = sample_plan();
    let job = store.create_job(&plan, &worker("creator")).unwrap();
    let actor = worker("writer");

    let mut ids = Vec::new();
    for i in 0..MAX_NARRATIVE_ENTRIES {
        let id = store
            .append_narrative(&job, &actor, "note", &format!("entry-{i:04}"), &[], None)
            .unwrap();
        ids.push(id);
    }
    assert_eq!(
        store.narrative_all(&job).unwrap().len() as i64,
        MAX_NARRATIVE_ENTRIES
    );

    let overflow = store.append_narrative(&job, &actor, "note", "entry-overflow", &[], None);
    let err = overflow.expect_err("overflow past cap must fail");
    assert!(err.to_string().contains("narrative_overflow"));

    let all = store.narrative_all(&job).unwrap();
    assert_eq!(all.len() as i64, MAX_NARRATIVE_ENTRIES);
    assert_eq!(all[0].text, "entry-0000");
    assert_eq!(
        all[MAX_NARRATIVE_ENTRIES as usize - 1].text,
        format!("entry-{:04}", MAX_NARRATIVE_ENTRIES - 1)
    );
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
}
