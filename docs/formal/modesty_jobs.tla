---- MODULE modesty_jobs ----
(***************************************************************************)
(* Formal model of the modesty-jobs durable job state machine.             *)
(*                                                                         *)
(* The append-only journal is the single source of truth. The job cache is *)
(* derived from the journal. Executor writes are fenced by (owner, epoch). *)
(* Side-effecting steps carry idempotency classes; unsafe steps are never  *)
(* silently re-executed after a crash. Only a Verifier role actor may      *)
(* append a passing verification_result.                                   *)
(*                                                                         *)
(* This model is intentionally small and finite so TLC can exhaustively    *)
(* explore every interleaving of the actions below.                        *)
(***************************************************************************)

EXTENDS Naturals, Sequences

(* Two modelled steps cover the unsafe and recoverable idempotency paths;
   keeping the domain small lets TLC exhaustively close the bounded graph. *)
StepIds == {"s1", "s2"}

MAX_EPOCH == 2
MAX_JOURNAL_LEN == 4

(* Idempotency class per step: unsafe, done_marker, keyed. *)
Idem == [st \in StepIds |->
           CASE st = "s1" -> "unsafe"
             [] st = "s2" -> "done_marker"
             [] OTHER -> "keyed"]

HumanRoles == {"human", "system", "scheduler"}
Owners == {"w1", "w2"}
Epochs == 1..2
StepStatuses == {"Pending", "Started", "EffectIntent", "Done", "Failed"}
JobStatuses == {"Pending", "Running", "Paused", "Stopped", "AwaitingApproval",
                "AwaitingVerification", "AwaitingHandoff", "Blocked",
                "Completed", "Failed", "Killed", "BudgetParked",
                "NeedsAttention"}

WorkerWriteKinds == {"step_started", "step_effect_intent", "step_completed",
                     "step_failed", "unsafe_resume_blocked", "job_completed",
                     "job_failed", "job_killed", "job_stopped"}

VARIABLES
  status,          (* folded status of the job *)
  control,         (* latest Control signal: run | pause | stop_at_checkpoint | kill *)
  steps,           (* step status per StepId *)
  executions,      (* number of EffectIntent entries per step *)
  blockedUnsafe,   (* true when recovery blocked an unsafe EffectIntent step *)
  crashed,         (* true when the current worker died mid-step *)
  leaseOwner,      (* current lease owner, empty when never acquired *)
  leaseEpoch,      (* current fencing epoch *)
  leaseExpired,    (* true when the current lease passed its expiry *)
  journal,         (* append-only sequence of journal records *)
  cacheStatus      (* status cached in job_records, derived from journal *)

vars == <<status, control, steps, executions, blockedUnsafe, crashed,
          leaseOwner, leaseEpoch, leaseExpired, journal, cacheStatus>>

StateBound == Len(journal) <= MAX_JOURNAL_LEN /\ leaseEpoch <= MAX_EPOCH

(* ---------------------------------------------------------------------- *)
(* Journal records and derived status                                      *)
(* ---------------------------------------------------------------------- *)

(* Only fencing epoch fields and the control signal affect the invariants;
   canonicalise the other record fields so the bounded journal alphabet stays
   small enough for exhaustive BFS. *)
Rec(kind, role, epoch, st, passes) ==
  [kind |-> kind,
   role |-> IF kind = "control_set" THEN "human" ELSE role,
   epoch |-> IF kind \in WorkerWriteKinds THEN epoch ELSE 0,
   step |-> IF kind = "control_set" THEN st ELSE "",
   passes |-> passes]

HasKind(j, k) == \E i \in 1..Len(j): j[i].kind = k

HasWorkerStep(j) == HasKind(j, "step_started") \/ HasKind(j, "step_completed")

LastControl(j) ==
  IF ~HasKind(j, "control_set") THEN "run"
  ELSE j[CHOOSE i \in 1..Len(j):
           j[i].kind = "control_set" /\
           \A k \in i+1..Len(j): j[k].kind /= "control_set"].step

DeriveStatus(j) ==
  IF HasKind(j, "job_killed") THEN "Killed"
  ELSE IF HasKind(j, "job_failed") THEN "Failed"
  ELSE IF HasKind(j, "job_completed") THEN "Completed"
  ELSE IF HasKind(j, "job_stopped") THEN "Stopped"
  ELSE IF LastControl(j) = "pause" THEN "Paused"
  ELSE IF HasKind(j, "unsafe_resume_blocked") THEN "Blocked"
  ELSE IF HasWorkerStep(j) THEN "Running"
  ELSE "Pending"

HasVerifierPass(j) ==
  \E i \in 1..Len(j):
    j[i].kind = "verification_result" /\
    j[i].role = "verifier" /\
    j[i].passes = TRUE

AllStepsDone == \A st \in StepIds: steps[st] = "Done"

FenceOk(owner, epoch) == leaseOwner = owner /\ leaseEpoch = epoch

(* ---------------------------------------------------------------------- *)
(* Initial state and next-state relation                                   *)
(* ---------------------------------------------------------------------- *)

Init ==
  /\ status = "Pending"
  /\ control = "run"
  /\ steps = [st \in StepIds |-> "Pending"]
  /\ executions = [st \in StepIds |-> 0]
  /\ blockedUnsafe = [st \in StepIds |-> FALSE]
  /\ crashed = FALSE
  /\ leaseOwner = ""
  /\ leaseEpoch = 0
  /\ leaseExpired = FALSE
  /\ journal = <<>>
  /\ cacheStatus = "Pending"

CreateJob ==
  /\ journal = <<>>
  /\ LET rec == Rec("job_created", "system", 0, "", FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ UNCHANGED <<control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

AcquireLease(owner) ==
  /\ owner \in Owners
  /\ leaseOwner = "" \/ leaseExpired
  /\ leaseOwner' = owner
  /\ leaseEpoch' = IF leaseOwner = "" THEN 1 ELSE leaseEpoch + 1
  /\ leaseExpired' = FALSE
  /\ UNCHANGED <<status, control, steps, executions, blockedUnsafe, crashed,
                  journal, cacheStatus>>

ExpireLease ==
  /\ leaseOwner /= ""
  /\ leaseExpired' = TRUE
  /\ UNCHANGED <<status, control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, journal, cacheStatus>>

Heartbeat(owner, epoch) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ FenceOk(owner, epoch)
  /\ leaseExpired' = FALSE
  /\ UNCHANGED <<status, control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, journal, cacheStatus>>

StepStarted(owner, epoch, st) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ st \in StepIds
  /\ FenceOk(owner, epoch)
  /\ ~crashed
  /\ steps[st] = "Pending"
  /\ LET rec == Rec("step_started", "worker", epoch, st, FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ steps' = [steps EXCEPT ![st] = "Started"]
  /\ UNCHANGED <<control, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

EffectIntent(owner, epoch, st) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ st \in StepIds
  /\ FenceOk(owner, epoch)
  /\ ~crashed
  /\ steps[st] = "Started"
  /\ ~blockedUnsafe[st]
  /\ (Idem[st] /= "unsafe" \/ executions[st] = 0)
  /\ LET rec == Rec("step_effect_intent", "worker", epoch, st, FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ steps' = [steps EXCEPT ![st] = "EffectIntent"]
  /\ executions' = [executions EXCEPT ![st] = executions[st] + 1]
  /\ UNCHANGED <<control, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

StepCompleted(owner, epoch, st) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ st \in StepIds
  /\ FenceOk(owner, epoch)
  /\ ~crashed
  /\ ~blockedUnsafe[st]
  /\ steps[st] \in {"Started", "EffectIntent"}
  /\ LET rec == Rec("step_completed", "worker", epoch, st, FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ steps' = [steps EXCEPT ![st] = "Done"]
  /\ UNCHANGED <<control, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

StepFailed(owner, epoch, st) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ st \in StepIds
  /\ FenceOk(owner, epoch)
  /\ ~crashed
  /\ ~blockedUnsafe[st]
  /\ steps[st] \in {"Started", "EffectIntent"}
  /\ LET rec == Rec("step_failed", "worker", epoch, st, FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ steps' = [steps EXCEPT ![st] = "Failed"]
  /\ UNCHANGED <<control, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

Crash ==
  /\ crashed' = TRUE
  /\ UNCHANGED <<status, control, steps, executions, blockedUnsafe,
                  leaseOwner, leaseEpoch, leaseExpired, journal, cacheStatus>>

(* Recovery after a crash between EffectIntent and Done. An Unsafe step is *)
(* parked for human attention instead of being silently re-executed.       *)
BlockUnsafeResume(owner, epoch, st) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ st \in StepIds
  /\ FenceOk(owner, epoch)
  /\ crashed
  /\ steps[st] = "EffectIntent"
  /\ Idem[st] = "unsafe"
  /\ ~blockedUnsafe[st]
  /\ LET rec == Rec("unsafe_resume_blocked", "worker", epoch, st, FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ blockedUnsafe' = [blockedUnsafe EXCEPT ![st] = TRUE]
  /\ crashed' = FALSE
  /\ UNCHANGED <<control, steps, executions,
                  leaseOwner, leaseEpoch, leaseExpired>>

(* Keyed and done_marker steps may verify the effect in the world and mark *)
(* the step done after a crash without re-entering EffectIntent.           *)
RecoverCompleteStep(owner, epoch, st) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ st \in StepIds
  /\ FenceOk(owner, epoch)
  /\ crashed
  /\ steps[st] = "EffectIntent"
  /\ Idem[st] /= "unsafe"
  /\ LET rec == Rec("step_completed", "worker", epoch, st, FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ steps' = [steps EXCEPT ![st] = "Done"]
  /\ crashed' = FALSE
  /\ UNCHANGED <<control, executions, blockedUnsafe,
                  leaseOwner, leaseEpoch, leaseExpired>>

VerifyStep(owner, epoch, st, passes) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ st \in StepIds
  /\ FenceOk(owner, epoch)
  /\ ~crashed
  /\ steps[st] /= "Done"
  (* A step parked by unsafe-resume recovery is awaiting human intervention;
     the Verifier cannot overwrite it (mirrors verify_job requiring
     AwaitingVerification rather than Blocked/NeedsAttention). *)
  /\ ~blockedUnsafe[st]
  /\ passes \in BOOLEAN
  /\ LET rec == Rec("verification_result", "verifier", epoch, st, passes)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ steps' = [steps EXCEPT ![st] = IF passes THEN "Done" ELSE "Failed"]
  /\ UNCHANGED <<control, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

ControlSet(signal, actorRole) ==
  /\ signal \in {"run", "pause", "stop_at_checkpoint", "kill"}
  /\ actorRole \in HumanRoles
  /\ control' = signal
  /\ LET rec == Rec("control_set", actorRole, leaseEpoch, signal, FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ UNCHANGED <<steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

CompleteJob(owner, epoch) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ FenceOk(owner, epoch)
  /\ ~crashed
  /\ AllStepsDone
  /\ HasVerifierPass(journal)
  /\ LET rec == Rec("job_completed", "worker", epoch, "", FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ UNCHANGED <<control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

FailJob(owner, epoch) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ FenceOk(owner, epoch)
  /\ LET rec == Rec("job_failed", "worker", epoch, "", FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ UNCHANGED <<control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

KillJob(owner, epoch) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ FenceOk(owner, epoch)
  /\ LET rec == Rec("job_killed", "worker", epoch, "", FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ UNCHANGED <<control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

StopJob(owner, epoch) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ FenceOk(owner, epoch)
  /\ LET rec == Rec("job_stopped", "worker", epoch, "", FALSE)
         newJ == Append(journal, rec)
     IN /\ journal' = newJ
        /\ status' = DeriveStatus(newJ)
        /\ cacheStatus' = DeriveStatus(newJ)
  /\ UNCHANGED <<control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired>>

RebuildCache ==
  /\ cacheStatus' = DeriveStatus(journal)
  /\ UNCHANGED <<status, control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired, journal>>

(* A write attempt by a stale owner or stale epoch is rejected by the      *)
(* journal fence and leaves all state unchanged (a stuttering step).      *)
RejectedStaleWrite(owner, epoch) ==
  /\ owner \in Owners
  /\ epoch \in Epochs
  /\ ~FenceOk(owner, epoch)
  /\ UNCHANGED <<status, control, steps, executions, blockedUnsafe, crashed,
                  leaseOwner, leaseEpoch, leaseExpired, journal, cacheStatus>>

(* Only the live lease (owner, epoch) can pass FenceOk, so enumerate it once
   rather than (owner, epoch) pairs that are rejected for every action. *)
FencedStep(owner, epoch, st) ==
  \/ StepStarted(owner, epoch, st)
  \/ EffectIntent(owner, epoch, st)
  \/ StepCompleted(owner, epoch, st)
  \/ StepFailed(owner, epoch, st)
  \/ BlockUnsafeResume(owner, epoch, st)
  \/ RecoverCompleteStep(owner, epoch, st)

Next ==
  \/ CreateJob
  \/ \E owner \in Owners: AcquireLease(owner)
  \/ ExpireLease
  \/ leaseOwner /= "" /\ leaseEpoch \in Epochs /\
       ( \/ Heartbeat(leaseOwner, leaseEpoch)
          \/ \E st \in StepIds: FencedStep(leaseOwner, leaseEpoch, st)
          \/ \E st2 \in StepIds, p \in BOOLEAN:
               VerifyStep(leaseOwner, leaseEpoch, st2, p)
          \/ CompleteJob(leaseOwner, leaseEpoch)
          \/ FailJob(leaseOwner, leaseEpoch)
          \/ KillJob(leaseOwner, leaseEpoch)
          \/ StopJob(leaseOwner, leaseEpoch) )
  \/ Crash
  \/ \E signal \in {"run", "pause", "stop_at_checkpoint", "kill"}:
       ControlSet(signal, "human")
  \/ RebuildCache
  \/ \E owner \in Owners, epoch \in Epochs: RejectedStaleWrite(owner, epoch)

Spec == Init /\ [][Next]_vars

(* ---------------------------------------------------------------------- *)
(* Invariants                                                              *)
(* ---------------------------------------------------------------------- *)

TypeInvariant ==
  /\ status \in JobStatuses
  /\ cacheStatus \in JobStatuses
  /\ control \in {"run", "pause", "stop_at_checkpoint", "kill"}
  /\ \A st \in StepIds: steps[st] \in StepStatuses
  /\ \A st \in StepIds: executions[st] \in 0..2
  /\ \A st \in StepIds: blockedUnsafe[st] \in BOOLEAN
  /\ crashed \in BOOLEAN
  /\ leaseEpoch \in Nat
  /\ leaseOwner \in Owners \cup {""}
  /\ leaseExpired \in BOOLEAN

(* No worker with an epoch older than the current lease epoch may append.  *)
(* Worker write epochs are monotonic in the journal and never exceed the   *)
(* current lease epoch.                                                    *)
WorkerWrites ==
  {i \in 1..Len(journal):
     journal[i].role = "worker" /\ journal[i].kind \in WorkerWriteKinds}

NoStaleEpochWrite ==
  /\ \A i \in WorkerWrites: journal[i].epoch >= 1
  /\ \A i \in WorkerWrites: journal[i].epoch <= leaseEpoch
  /\ \A i, j \in WorkerWrites: i < j => journal[i].epoch <= journal[j].epoch

(* A crashed Unsafe step in EffectIntent is parked, never re-executed.     *)
UnsafeStepAtMostOnce ==
  /\ \A st \in StepIds: Idem[st] = "unsafe" => executions[st] <= 1
  /\ \A st \in StepIds:
       (Idem[st] = "unsafe" /\ blockedUnsafe[st]) =>
         (steps[st] = "EffectIntent" /\ executions[st] = 1)

(* Completed status always carries a verifier-authored pass event.         *)
CompletedRequiresVerifier ==
  (status = "Completed" \/ cacheStatus = "Completed") => HasVerifierPass(journal)

(* The cached status equals the status folded from the journal.            *)
CacheMatchesJournal ==
  /\ status = DeriveStatus(journal)
  /\ cacheStatus = DeriveStatus(journal)

====
