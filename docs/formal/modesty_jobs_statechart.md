# modesty-jobs user statechart

This statechart shows the observable job states from `crates/modesty-jobs/src/lib.rs`
(`JobStatus`), including how control signals, leases, leases expiry, approvals,
verification, handoffs, and recovery move a job between states.

```mermaid
stateDiagram-v2
    [*] --> Pending : job_created
    Pending --> Running : first step_started
    Running --> Paused : control_set(pause)
    Paused --> Running : control_set(run) and work available
    Running --> AwaitingApproval : current step is confirm_first and unapproved
    AwaitingApproval --> Running : approval_granted
    AwaitingApproval --> Failed : approval_denied
    Running --> AwaitingVerification : final verify step reached
    AwaitingVerification --> Running : verification_result(passes=false)
    AwaitingVerification --> Completed : verification_result(passes=true), all steps done
    Running --> AwaitingHandoff : handoff step started
    AwaitingHandoff --> Running : handoff_returned or handoff_expired(continue)
    Paused --> AwaitingHandoff : late handoff return does not resurrect step
    Running --> Blocked : version_mismatch or scope_revalidation_failed
    Blocked --> Running : job_repinned or scope_revalidated
    Running --> NeedsAttention : unsafe_resume_blocked after crash in EffectIntent
    Running --> BudgetParked : budget_exceeded
    Running --> Stopped : job_stopped or control_set(stop_at_checkpoint)
    Running --> Killed : job_killed or control_set(kill)
    Running --> Completed : job_completed with verifier pass journaled
    Running --> Failed : job_failed or verification_result(passes=false)

    Paused --> Paused : lease takeover after expiry
    AwaitingApproval --> AwaitingApproval : lease takeover after expiry
    AwaitingVerification --> AwaitingVerification : lease takeover after expiry
    AwaitingHandoff --> AwaitingHandoff : lease takeover after expiry
    Blocked --> Blocked : lease takeover after expiry
    NeedsAttention --> NeedsAttention : lease takeover after expiry
    BudgetParked --> BudgetParked : lease takeover after expiry
    Stopped --> Stopped : terminal
    Completed --> Completed : terminal
    Failed --> Failed : terminal
    Killed --> Killed : terminal

    state "Terminal states" as Terminal {
        Completed
        Failed
        Killed
        Stopped
        BudgetParked
        NeedsAttention
    }
```

## Transition table

| From | Trigger | To | Notes |
| --- | --- | --- | --- |
| Pending | `job_created` | Pending | Initial state. Plan is validated and pinned. |
| Pending | first `step_started` | Running | Any step becomes non-pending. |
| Running | `control_set(pause)` | Paused | Control is a journal signal, last value wins. |
| Paused | `control_set(run)` | Running | Work resumes from the first step not Done. |
| Running | `confirm_first` step not approved | AwaitingApproval | Requires a Human-role `approval_granted`. |
| AwaitingApproval | `approval_granted` | Running | Approval recorded in `approvals`. |
| AwaitingApproval | `approval_denied` | Failed | Denial marks the job failed. |
| Running | final `verify` step reached | AwaitingVerification | No `verification_result` journaled yet. |
| AwaitingVerification | `verification_result(passes=false)` | Failed | Only a Verifier-role actor may append this event. |
| AwaitingVerification | `verification_result(passes=true)` | Completed | Final step becomes Done; job completion still requires `job_completed`. |
| Running | `handoff` step started | AwaitingHandoff | Subagent lane owns the step. |
| AwaitingHandoff | `handoff_returned` | Running | Late returns after Done are journaled but do not double count. |
| AwaitingHandoff | `handoff_expired(continue)` | Running | Step becomes Done under continue policy. |
| Running | `version_mismatch` or `scope_revalidation_failed` | Blocked | Cleared by `job_repinned` or `scope_revalidated`. |
| Running | `unsafe_resume_blocked` | NeedsAttention | Crash in `EffectIntent` on an Unsafe step is never silently re-run. |
| Running | `budget_exceeded` | BudgetParked | Budget is denominated in steps, wall clock, and loop passes. |
| Running | `job_stopped` or `stop_at_checkpoint` | Stopped | Terminal in this fold. |
| Running | `job_killed` or `kill` | Killed | Terminal. |
| Running | `job_completed` | Completed | Requires all steps Done and a verifier pass in the journal. |
| Running | `job_failed` | Failed | Terminal. |
| Any non-terminal | lease expiry plus new owner acquisition | same status | Epoch strictly increases; stale worker writes are rejected. |

## Safety invariants

| Invariant | Plain-English meaning |
| --- | --- |
| `NoStaleEpochWrite` | Once a lease is taken over, the old owner's `(owner, epoch)` fence no longer matches, so it cannot append to the journal. Worker write epochs in the journal never decrease and never exceed the current lease epoch. |
| `UnsafeStepAtMostOnce` | If a worker crashes after journaling `EffectIntent` for an Unsafe step, recovery writes `unsafe_resume_blocked` and parks the job in NeedsAttention instead of re-executing the step. The step's execution count never exceeds one. |
| `CompletedRequiresVerifier` | A job is only Completed when the journal contains a `verification_result` event with role `verifier` and `passes: true`. Journal role checks reject verification events from Worker, Subagent, Scheduler, Human, System, and unauthenticated callers. |
| `CacheMatchesJournal` | The cached `job_records` status always equals the status derived by folding the append-only journal. |
