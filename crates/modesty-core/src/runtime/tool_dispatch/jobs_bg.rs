//! Durable job and background task tool handlers.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use uuid::Uuid;

use modesty_effects::{EffectDecision, EffectOutcome, EffectRequest};

use crate::config::ModestyConfig;
use crate::jobs;
use crate::runtime::milestone::RuntimeMilestoneEffector;
use crate::scopes::{resolve_tool_path, ScopeDefinition};

use super::helpers::{
    arg_action, arg_bool, arg_clean_string, arg_first_clean, arg_first_u64, arg_i64, arg_opt_str,
    arg_str, arg_str_or, arg_trimmed, arg_u64, err_out, json_ok, json_result_or_err, map_result,
    ok_out,
};
use super::ModestyRuntime;

impl ModestyRuntime {
    pub(crate) async fn execute_bg_task_tool(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        match arg_action(args).as_str() {
            "run" => self.bg_task_run(session_id, args, scope).await,
            "list" => self.bg_task_list().await,
            "output" => self.bg_task_output(args).await,
            "wait" => self.bg_task_wait(args).await,
            "send" => self.bg_task_send(args).await,
            "kill" => self.bg_task_kill(args).await,
            _ => err_out("bg_task action must be one of: run, list, output, wait, send, kill."),
        }
    }

    /// `terminal` with `background: true`: the same start as `bg_task` `run`.
    pub(crate) async fn execute_terminal_background(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        self.bg_task_run(session_id, args, scope).await
    }

    async fn bg_task_wait(&self, args: &Value) -> EffectOutcome {
        let id = arg_str(args, "id");
        let tail = arg_first_u64(args, &["tail_lines", "tail"], 40) as usize;
        let secs = crate::bg_tasks::wait_secs(args);
        let result = self
            .bg_tasks
            .wait_task(id, std::time::Duration::from_secs(secs), tail)
            .await;
        map_result(result, |out| {
            if out.running {
                format!(
                    "[task {} is still running after a wait of {secs}s; elapsed={:.1}s. Wait again, or do other work: a later tool result tells you when it finishes.]\n{}",
                    out.id, out.elapsed_s, out.output
                )
            } else {
                format!(
                    "[task {} finished: status={} exit={:?} elapsed={:.1}s log={}]\n{}",
                    out.id, out.status, out.exit_code, out.elapsed_s, out.log_path, out.output
                )
            }
        })
    }

    async fn bg_task_run(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let command = arg_trimmed(args, "command");
        if command.is_empty() {
            return err_out("bg_task run requires a non-empty command.");
        }
        let cwd_str = match arg_first_clean(args, &["cwd", "workdir"]) {
            Some(raw) => resolve_tool_path(&self.config.cwd, raw),
            None => PathBuf::from(&self.config.cwd),
        };
        let label = arg_opt_str(args, "label");

        // Policy gate: evaluate EffectRequest::ExecCommand and scope before spawning
        let eff = EffectRequest::ExecCommand {
            command: command.to_string(),
            cwd: Some(cwd_str.to_string_lossy().to_string()),
            timeout_secs: None,
        };
        if let Err(e) = self.check_path(scope, &cwd_str) {
            return self.effects.record_denied(session_id, &eff, &e.to_string());
        }
        let decision = self.effects.decide(session_id, &eff);
        match decision {
            EffectDecision::Deny => {
                return self.effects.record_denied(
                    session_id,
                    &eff,
                    "bg_task command denied by Modesty effect policy",
                );
            }
            EffectDecision::Confirm => {
                let audit_id = self.effects.record_custom_audit(
                    session_id,
                    "bg_task_run",
                    &format!("Blocked bg_task (Confirm policy): {command}"),
                    "confirm_required",
                    false,
                    "exec_command policy is Confirm; auto-approve required for bg_task",
                );
                let output = match self.effects.policy().ask_first_command(command, Some(&cwd_str.to_string_lossy())) {
                    Some(rule) => format!(
                        "bg_task run blocked: `{}` always asks first. Run it with `terminal`, which asks the user.",
                        rule.pattern
                    ),
                    None => "bg_task run blocked: exec_command policy is Confirm. Enable auto-approve or run a foreground command via terminal for interactive approval.".to_string(),
                };
                return EffectOutcome {
                    ok: false,
                    status: "confirm_required".to_string(),
                    output,
                    audit_id,
                };
            }
            EffectDecision::Auto => {}
        }

        match self
            .bg_tasks
            .spawn_task_for(
                command,
                &cwd_str,
                label,
                Arc::clone(&self.redactor),
                Some(session_id),
            )
            .await
        {
            Ok(info) => {
                let audit_id = self.effects.record_custom_audit(
                    session_id,
                    "bg_task_run",
                    &format!(
                        "Spawned bg_task {} (pid={:?}): {}",
                        info.id, info.pid, command
                    ),
                    "auto",
                    true,
                    &format!("log={}", info.log_path),
                );
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output: format!(
                        "Started background task {} (pid={:?}, label='{}', log={}).\nIt keeps running while you work, and a later tool result tells you when it finishes. Do other work now. When only its result is left to wait for, call terminal(command=\"\", wait_for=\"{}\", timeout_secs=600): it returns the moment the task ends, with its output, so do not poll the log with sleep. bg_task(action=\"output\", id=\"{}\") shows its output so far; terminal(command=\"\", stop=\"{}\") stops it.",
                        info.id, info.pid, info.label, info.log_path, info.id, info.id, info.id
                    ),
                    audit_id,
                }
            }
            Err(e) => err_out(format!("bg_task run failed: {e}")),
        }
    }

    async fn bg_task_list(&self) -> EffectOutcome {
        let tasks = self.bg_tasks.list_tasks().await;
        let output = if tasks.is_empty() {
            "No background tasks.".to_string()
        } else {
            tasks
                .iter()
                .map(|t| {
                    format!(
                        "- {} [{}] ({:.1}s, pid={:?}, exit={:?}) {} — log: {}",
                        t.id, t.status, t.elapsed_secs, t.pid, t.exit_code, t.label, t.log_path
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        ok_out(output)
    }

    async fn bg_task_output(&self, args: &Value) -> EffectOutcome {
        let id = arg_str(args, "id");
        let tail = arg_first_u64(args, &["tail_lines", "tail"], 80) as usize;
        let result = self.bg_tasks.read_output(id, tail).await;
        map_result(result, |out| {
            format!(
                "[task {} status={} running={} exit={:?} elapsed={:.1}s]\n{}",
                out.id, out.status, out.running, out.exit_code, out.elapsed_s, out.output
            )
        })
    }

    async fn bg_task_send(&self, args: &Value) -> EffectOutcome {
        let id = arg_str(args, "id");
        let input = arg_str(args, "input");
        let result = self.bg_tasks.send_input(id, input).await;
        map_result(result, |msg| msg.clone())
    }

    async fn bg_task_kill(&self, args: &Value) -> EffectOutcome {
        let id = arg_str(args, "id");
        let result = self.kill_bg_task(id).await;
        map_result(result, |info| {
            format!(
                "Killed background task {} (status={}).",
                info.id, info.status
            )
        })
    }

    pub(crate) async fn execute_job_tool(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let action = arg_action(args);
        // Verifier & human isolation: an LLM worker calling the `job` tool can
        // never self-approve or self-verify.
        if matches!(action.as_str(), "approve" | "deny" | "verify") {
            return err_out(format!(
                "action '{action}' is restricted to human operators / independent verifiers (use `modesty jobs {action} <job_id>`)."
            ));
        }

        let data_dir = ModestyConfig::expand_path(&self.config.data_dir);
        let workdir_root = data_dir.join("job-work");
        let scope_name = scope
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "default".to_string());
        match action.as_str() {
            "create" => {
                self.job_create(session_id, args, scope, &scope_name, &workdir_root)
                    .await
            }
            "start" | "resume" => {
                self.job_start_or_resume(args, &action, workdir_root, data_dir)
                    .await
            }
            "list" => json_result_or_err(jobs::list_jobs(&self.jobs), "list_jobs"),
            "status" => json_result_or_err(self.jobs.get_state(arg_str(args, "job_id")), "status"),
            "reports" => json_result_or_err(
                jobs::collect_reports(&self.jobs, arg_str(args, "job_id")),
                "reports",
            ),
            "narrative" => json_result_or_err(
                self.jobs.narrative_context_stable(
                    arg_str(args, "job_id"),
                    &["constraint", "decision"],
                    8,
                ),
                "narrative",
            ),
            "narrate" => self.job_narrate(session_id, args),
            "amend" => self.job_amend(session_id, args),
            "control" => self.job_control(session_id, args),
            _ => err_out(
                "job action must be one of: create, start, resume, list, status, reports, narrative, narrate, amend, control.",
            ),
        }
    }

    async fn job_create(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
        scope_name: &str,
        workdir_root: &Path,
    ) -> EffectOutcome {
        let goal = arg_trimmed(args, "goal").to_string();
        if goal.is_empty() {
            return err_out("job create requires a non-empty 'goal'.");
        }
        let Some(steps_val) = args.get("steps") else {
            return err_out("job create requires a 'steps' array.");
        };
        let steps: Vec<jobs::StepSpec> =
            match serde_json::from_value(normalize_job_steps(steps_val.clone())) {
                Ok(s) => s,
                Err(e) => return err_out(format!("invalid steps array: {e}")),
            };
        let steps_run_in = arg_trimmed(args, "workdir");
        if let Some(denied) = self.deny_blocked_job_steps(session_id, &steps, steps_run_in) {
            return denied;
        }
        let active_model = self.active_model().await;
        let pin = self.live_job_pin(&active_model);
        let mut budget = jobs::Budget::default();
        if let Some(ms) = arg_u64(args, "max_steps") {
            budget.max_steps = ms as u32;
        }
        if let Some(mw) = arg_u64(args, "max_wall_secs") {
            budget.max_wall_secs = mw;
        }
        if let Some(ml) = arg_u64(args, "max_loop_passes") {
            budget.max_loop_passes = ml;
        }
        let mut workdir = arg_trimmed(args, "workdir").to_string();
        let git_repo = arg_clean_string(args, "git_repo");
        let mut git_base_ref = arg_clean_string(args, "git_base_ref");
        // Enforce sovereign scope path confinement on LLM-supplied `workdir` and `git_repo`
        // before touching git worktrees or persisting the job plan.
        let workdir_root_str = workdir_root.to_string_lossy();
        if !workdir.is_empty() {
            let resolved_wd = resolve_tool_path(&workdir_root_str, &workdir);
            if let Err(e) = self.check_path(scope, &resolved_wd) {
                return err_out(format!("job workdir denied by scope: {e}"));
            }
        }
        if let Some(ref repo_str) = git_repo {
            let resolved_repo = resolve_tool_path(&workdir_root_str, repo_str);
            if let Err(e) = self.check_path(scope, &resolved_repo) {
                return err_out(format!("job git_repo denied by scope: {e}"));
            }
        }
        let temp_tag = Uuid::new_v4().simple().to_string();
        if let Some(ref repo_str) = git_repo {
            let wt_dir = if workdir.is_empty() {
                workdir_root.join(format!("wt-{}", &temp_tag[..10]))
            } else {
                resolve_tool_path(&workdir_root_str, &workdir)
            };
            if let Err(e) = self.check_path(scope, &wt_dir) {
                return err_out(format!("job worktree path denied by scope: {e}"));
            }
            match jobs::prepare_job_worktree(
                Path::new(repo_str),
                &wt_dir,
                &temp_tag,
                git_base_ref.as_deref(),
            ) {
                Ok(base_sha) => {
                    workdir = wt_dir.to_string_lossy().to_string();
                    git_base_ref = Some(base_sha);
                }
                Err(e) => {
                    return err_out(format!("failed to prepare git worktree: {e:#}"));
                }
            }
        }
        let plan = jobs::JobPlan {
            schema: jobs::PLAN_SCHEMA_VERSION,
            goal,
            scope: scope_name.to_string(),
            workdir,
            git_repo,
            git_base_ref,
            steps,
            budget,
            pin: pin.clone(),
            est_minutes: arg_u64(args, "est_minutes").unwrap_or(0),
        };
        let system_actor =
            jobs::Actor::new(format!("session:{session_id}"), jobs::ActorRole::System);
        match self.jobs.create_job(&plan, &system_actor) {
            Ok(job_id) => {
                // Best-effort Kiln overlay pin if backed by a non-base Kiln overlay.
                let mut overlay_pinned = false;
                if pin.engine == "kiln" {
                    if let Some((oid, _tag)) = jobs::parse_overlay_pin(&pin.overlay_id) {
                        if oid > 0 {
                            let tok = self.read_kernel_token();
                            let holder = format!("job:{job_id}");
                            overlay_pinned = jobs::kiln_overlay_pin_op(
                                &self.config.base_url,
                                oid,
                                &holder,
                                true,
                                tok.as_deref(),
                            )
                            .is_ok();
                        }
                    }
                }
                json_ok(&json!({
                    "job_id": job_id,
                    "pin": pin,
                    "overlay_pinned": overlay_pinned,
                    "status": "pending"
                }))
            }
            Err(e) => err_out(format!("create_job failed: {e:#}")),
        }
    }

    /// Refuse steps with a command the owner has blocked or wants to approve each time. The
    /// job worker starts its commands itself and cannot ask, so both lists have to be checked
    /// before a step is stored.
    fn deny_blocked_job_steps(
        &self,
        session_id: &str,
        steps: &[jobs::StepSpec],
        workdir: &str,
    ) -> Option<EffectOutcome> {
        // Without a folder of its own a job works in a scratch folder.
        let cwd = (!workdir.is_empty()).then(|| workdir.to_string());
        let policy = self.effects.policy();
        steps
            .iter()
            .flat_map(jobs::StepSpec::shell_commands)
            .find_map(|command| {
                let eff = EffectRequest::ExecCommand {
                    command: command.to_string(),
                    cwd: cwd.clone(),
                    timeout_secs: None,
                };
                let refused = self.effects.decide(session_id, &eff) == EffectDecision::Deny
                    || policy.blocked_unattended(command, cwd.as_deref()).is_some();
                refused.then(|| {
                    self.effects.record_denied(
                        session_id,
                        &eff,
                        "job step denied by Modesty effect policy",
                    )
                })
            })
    }

    async fn job_start_or_resume(
        &self,
        args: &Value,
        action: &str,
        workdir_root: PathBuf,
        data_dir: PathBuf,
    ) -> EffectOutcome {
        let job_id = arg_trimmed(args, "job_id").to_string();
        if job_id.is_empty() {
            return err_out(format!("job {action} requires 'job_id'."));
        }
        let accept_new_version = arg_bool(args, "accept_new_version", false);
        let active_model = self.active_model().await;
        let current_pin = self.live_job_pin(&active_model);
        let active_thinking = self.active_thinking_level().await;
        let store = self.jobs.clone();
        let basalt = self.basalt.clone();
        let base_url = self.config.base_url.clone();
        let kernel_token = self.read_kernel_token();
        let handle = tokio::runtime::Handle::current();
        let is_resume = action == "resume";
        let jid_bg = job_id.clone();
        tokio::task::spawn_blocking(move || {
            let eff = RuntimeMilestoneEffector {
                store: store.clone(),
                basalt,
                model: active_model,
                thinking: active_thinking,
                handle,
            };
            let run_opts =
                jobs::RunOptions::new(jobs::unique_owner("modesty-runtime"), workdir_root);
            let outcome = if is_resume {
                let ropts = jobs::ResumeOptions {
                    run: run_opts,
                    data_dir,
                    current_pin,
                    accept_new_version,
                };
                jobs::resume_job(&store, &jid_bg, &eff, &ropts)
            } else {
                jobs::run_job(&store, &jid_bg, &eff, &run_opts)
            };
            // Release Kiln overlay pin when job reaches a terminal state.
            if let Ok(state) = store.get_state(&jid_bg) {
                if state.status.is_terminal() && state.plan.pin.engine == "kiln" {
                    if let Some((oid, _)) = jobs::parse_overlay_pin(&state.plan.pin.overlay_id) {
                        if oid > 0 {
                            let _ = jobs::kiln_overlay_pin_op(
                                &base_url,
                                oid,
                                &format!("job:{jid_bg}"),
                                false,
                                kernel_token.as_deref(),
                            );
                        }
                    }
                }
            }
            if let Err(e) = outcome {
                tracing::warn!(job_id = %jid_bg, error = %e, "durable job worker exited with error");
            }
        });
        json_ok(&json!({
            "job_id": job_id,
            "dispatched": true,
            "action": action
        }))
    }

    fn job_narrate(&self, session_id: &str, args: &Value) -> EffectOutcome {
        let job_id = arg_str(args, "job_id");
        let kind = arg_str_or(args, "kind", "decision");
        let text = arg_trimmed(args, "text");
        if text.is_empty() {
            return err_out("job narrate requires non-empty 'text'.");
        }
        let supersedes = arg_i64(args, "supersedes");
        let worker_actor =
            jobs::Actor::new(format!("session:{session_id}"), jobs::ActorRole::Worker);
        match self
            .jobs
            .append_narrative(job_id, &worker_actor, kind, text, &[], supersedes)
        {
            Ok(id) => json_ok(&json!({ "narrative_id": id })),
            Err(e) => err_out(format!("narrate failed: {e:#}")),
        }
    }

    fn job_amend(&self, session_id: &str, args: &Value) -> EffectOutcome {
        let job_id = arg_str(args, "job_id");
        let insert_after = arg_str(args, "insert_after");
        let Some(steps_val) = args.get("steps") else {
            return err_out("job amend requires a 'steps' array.");
        };
        let new_steps: Vec<jobs::StepSpec> = match serde_json::from_value(steps_val.clone()) {
            Ok(s) => s,
            Err(e) => return err_out(format!("invalid amend steps: {e}")),
        };
        let steps_run_in = match self.jobs.get_state(job_id) {
            Ok(state) => state.plan.workdir,
            Err(_) => String::new(),
        };
        if let Some(denied) = self.deny_blocked_job_steps(session_id, &new_steps, &steps_run_in) {
            return denied;
        }
        let worker_actor =
            jobs::Actor::new(format!("session:{session_id}"), jobs::ActorRole::Worker);
        match jobs::amend_plan(
            &self.jobs,
            job_id,
            &worker_actor,
            insert_after,
            new_steps,
            None,
        ) {
            Ok(seq) => json_ok(&json!({ "ok": true, "seq": seq })),
            Err(e) => err_out(format!("amend failed: {e:#}")),
        }
    }

    fn job_control(&self, session_id: &str, args: &Value) -> EffectOutcome {
        let job_id = arg_str(args, "job_id");
        let val = arg_str(args, "control");
        let Some(ctrl) = jobs::Control::parse(val) else {
            return err_out("job control requires 'control' in run|pause|stop|kill.");
        };
        let system_actor =
            jobs::Actor::new(format!("session:{session_id}"), jobs::ActorRole::System);
        match jobs::set_control(&self.jobs, job_id, &system_actor, ctrl) {
            Ok(()) => json_ok(&json!({ "ok": true, "control": ctrl.as_str() })),
            Err(e) => err_out(format!("control failed: {e:#}")),
        }
    }
}

/// Fill in the step fields a caller can leave out, from the step's action.
///
/// A step only has to say what to do. Its class and idempotency follow from that, and a
/// missing id is numbered. Without this, a plan that names only `id` and `action` was
/// rejected for reasons the caller could only learn by reading the jobs crate.
pub(crate) fn normalize_job_steps(mut steps: Value) -> Value {
    let Some(list) = steps.as_array_mut() else {
        return steps;
    };
    for (i, step) in list.iter_mut().enumerate() {
        let Some(obj) = step.as_object_mut() else {
            continue;
        };
        let has = |obj: &serde_json::Map<String, Value>, key: &str| {
            obj.get(key)
                .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
        };
        if !has(obj, "id") {
            obj.insert("id".to_string(), Value::String(format!("step-{}", i + 1)));
        }
        let kind = obj
            .get("action")
            .and_then(|a| a.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !has(obj, "class") {
            let class = if has(obj, "expect") {
                Some("verify")
            } else {
                match kind.as_str() {
                    "write_file" | "append_record" | "append_raw" | "shell" => {
                        Some("side_effecting")
                    }
                    "agent_milestone" => Some("agent_milestone"),
                    _ => None,
                }
            };
            if let Some(class) = class {
                obj.insert("class".to_string(), Value::String(class.to_string()));
            }
        }
        if !has(obj, "idempotency") {
            // A shell step keeps the default: after a crash mid-step it waits for a person
            // instead of running the command a second time.
            let idempotency = match kind.as_str() {
                "write_file" | "append_record" => Some("keyed"),
                "append_raw" => Some("done_marker"),
                _ => None,
            };
            if let Some(idempotency) = idempotency {
                obj.insert(
                    "idempotency".to_string(),
                    Value::String(idempotency.to_string()),
                );
            }
        }
    }
    steps
}

#[cfg(test)]
mod normalize_job_steps_tests {
    use super::normalize_job_steps;
    use crate::jobs;
    use serde_json::json;

    #[test]
    fn minimal_steps_become_a_valid_plan() {
        let steps = normalize_job_steps(json!([
            {"action": {"kind": "write_file", "path": "hello.txt", "content": "hi"}},
            {"id": "show", "action": {"kind": "shell", "command": "cat hello.txt"}},
            {"id": "build", "action": {"kind": "agent_milestone", "prompt": "Add the parser"}},
            {"id": "check", "action": {"kind": "noop"}, "expect": {"file": "hello.txt", "exists": true}}
        ]));
        let parsed: Vec<jobs::StepSpec> = serde_json::from_value(steps).unwrap();
        assert_eq!(parsed[0].id, "step-1");
        assert_eq!(parsed[0].class, jobs::StepClass::SideEffecting);
        assert_eq!(parsed[0].idempotency, jobs::Idempotency::Keyed);
        assert_eq!(parsed[1].class, jobs::StepClass::SideEffecting);
        assert_eq!(parsed[1].idempotency, jobs::Idempotency::Unsafe);
        assert_eq!(parsed[2].class, jobs::StepClass::AgentMilestone);
        assert_eq!(parsed[3].class, jobs::StepClass::Verify);
        let plan = jobs::JobPlan {
            schema: jobs::PLAN_SCHEMA_VERSION,
            goal: "g".to_string(),
            scope: "default".to_string(),
            workdir: String::new(),
            git_repo: None,
            git_base_ref: None,
            steps: parsed,
            budget: jobs::Budget::default(),
            pin: jobs::VersionPin::current("test", "test", "test", "test"),
            est_minutes: 0,
        };
        plan.validate().unwrap();
    }

    #[test]
    fn explicit_fields_are_kept() {
        let steps = normalize_job_steps(json!([
            {"id": "w", "class": "confirm_first", "idempotency": "done_marker",
             "action": {"kind": "write_file", "path": "a", "content": "b"}}
        ]));
        assert_eq!(steps[0]["class"], "confirm_first");
        assert_eq!(steps[0]["idempotency"], "done_marker");
        assert_eq!(steps[0]["id"], "w");
    }
}
