use super::policy::{
    is_likely_mutating_shell_cmd, is_verifiable_code_path, is_verification_command,
    shell_changed_after_check, shell_changed_paths, VerifyStateUpdate,
};
use crate::config::ThinkingLevel;
use crate::events::StreamEvent;
use crate::llm::ToolCall;
use crate::parallel_tools::{self, BatchCallDescriptor};
use crate::runtime::{
    annotate_plugin_tool_read_only, apply_firm_plugin_read_only_clamp, resolve_plugin_call_target,
    unknown_external_tool_message, ModestyRuntime,
};
use crate::scopes::{
    enforce_scope_for_effect, enforce_scope_path_for_def, extract_diff_target_paths,
    ScopeDefinition,
};
use crate::tool_adapt;
use modesty_effects::{EffectDecision, EffectOutcome, EffectRequest, HookEvent, PendingApproval};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::{mpsc::UnboundedSender, Mutex};
use uuid::Uuid;
pub(super) enum ToolExecResult {
    Executed {
        tc: ToolCall,
        wire_name: String,
        outcome: EffectOutcome,
        verified_diff: bool,
        verify_state_update: Option<VerifyStateUpdate>,
    },
    Denied {
        tc: ToolCall,
        wire_name: String,
        outcome: EffectOutcome,
    },
    Pending {
        approval: PendingApproval,
    },
}
pub(super) fn executed(tc: ToolCall, wire_name: String, outcome: EffectOutcome) -> ToolExecResult {
    ToolExecResult::Executed {
        tc,
        wire_name,
        outcome,
        verified_diff: false,
        verify_state_update: None,
    }
}
fn denied(tc: ToolCall, wire_name: String, outcome: EffectOutcome) -> ToolExecResult {
    ToolExecResult::Denied {
        tc,
        wire_name,
        outcome,
    }
}
fn error_outcome(status: &str, output: String) -> EffectOutcome {
    EffectOutcome {
        ok: false,
        status: status.to_string(),
        output,
        audit_id: Uuid::new_v4().to_string(),
    }
}
/// Longest call description sent to clients, in characters.
const MAX_DETAIL_CHARS: usize = 200;

/// Short description of what a tool call acts on, such as its command, path or query.
pub(super) fn tool_call_detail(rt: &ModestyRuntime, raw_tc: &ToolCall) -> Option<String> {
    let tc = tool_adapt::normalize_tool_call(raw_tc);
    let args: Value = serde_json::from_str(&tc.arguments).ok()?;
    one_line_detail(rt, &describe_tool_args(&args)?)
}
/// The same description for a call that is run from its approved request.
pub(super) fn effect_detail(rt: &ModestyRuntime, request: &EffectRequest) -> Option<String> {
    let fields = serde_json::to_value(request).ok()?;
    one_line_detail(rt, &describe_tool_args(&fields)?)
}
fn describe_tool_args(args: &Value) -> Option<String> {
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    if let Some(pattern) = text("pattern") {
        return Some(match text("path") {
            Some(path) => format!("{pattern} in {path}"),
            None => pattern.to_string(),
        });
    }
    if let (Some(plugin), Some(tool)) = (text("plugin"), text("tool")) {
        return Some(format!("{plugin}.{tool}"));
    }
    let target = [
        "command", "query", "url", "path", "repo_dir", "name", "role", "id",
    ]
    .into_iter()
    .find_map(text);
    match (text("action"), target) {
        (Some(action), Some(target)) => Some(format!("{action} {target}")),
        (action, target) => action.or(target).map(str::to_string),
    }
}
/// Redact secrets, then fit the text on one line. Redaction comes first so that
/// shortening can't leave part of a secret that no longer matches.
fn one_line_detail(rt: &ModestyRuntime, text: &str) -> Option<String> {
    let scrubbed = rt.scrub(text);
    let line = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    Some(match line.char_indices().nth(MAX_DETAIL_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    })
}
pub(super) type PendingApprovalPaths = Arc<std::sync::Mutex<(Vec<Option<PathBuf>>, bool)>>;
pub(super) struct ToolCallEnv<'a> {
    pub(super) rt: &'a ModestyRuntime,
    pub(super) session_id: &'a str,
    pub(super) turn_goal: &'a str,
    pub(super) scope_ref: Option<&'a ScopeDefinition>,
    pub(super) scope_name_ref: Option<&'a str>,
    pub(super) tx_ref: &'a UnboundedSender<StreamEvent>,
    pub(super) tools_slice: &'a [Value],
    pub(super) model_ref: &'a str,
    pub(super) active_thinking: ThinkingLevel,
    pub(super) round_verify_passed: bool,
    pub(super) cp_flag: &'a Arc<AtomicBool>,
    pub(super) cp_lock: &'a Arc<Mutex<()>>,
    pub(super) turn_id_ref: &'a str,
    pub(super) turn_label_ref: &'a str,
}
pub(super) async fn execute_wave_call(
    env: &ToolCallEnv<'_>,
    raw_tc: &ToolCall,
    wire_name: String,
    loop_block_msg: Option<String>,
    desc: &BatchCallDescriptor,
    pending_state: &PendingApprovalPaths,
    batch_timeout_secs: u64,
) -> ToolExecResult {
    let tc = tool_adapt::normalize_tool_call(raw_tc);
    if let Some(block_reason) = loop_block_msg {
        return executed(tc, wire_name, error_outcome("loop_blocked", block_reason));
    }
    let deferred_reason = {
        let st = pending_state.lock().unwrap_or_else(|e| e.into_inner());
        parallel_tools::conflicts_with_pending_approval(desc, &st.0, st.1)
    };
    if let Some(reason) = deferred_reason {
        return executed(
            tc,
            wire_name,
            error_outcome("deferred", format!("[{reason}]")),
        );
    }
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    let _ = env.tx_ref.send(StreamEvent::ToolCallHeartbeat {
        call_id: tc.id.clone(),
        tool: tc.name.clone(),
        detail: tool_call_detail(env.rt, &tc),
        elapsed_ms: 0,
        output_tail: String::new(),
    });
    let target_path = args
        .get("path")
        .or_else(|| args.get("repo_dir"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let call_timeout = parallel_tools::effective_tool_timeout(&tc.name, &args, batch_timeout_secs);
    let (tc_t, wire_t) = (tc.clone(), wire_name.clone());
    let run_single = async move { execute_tool_call(env, tc, wire_name, args, target_path).await };
    if let Some(limit) = call_timeout {
        match tokio::time::timeout(limit, run_single).await {
            Ok(res) => res,
            Err(_) => executed(
                tc_t,
                wire_t,
                error_outcome(
                    "timeout",
                    format!("Error: tool call timed out after {}s", limit.as_secs()),
                ),
            ),
        }
    } else {
        run_single.await
    }
}
async fn execute_tool_call(
    env: &ToolCallEnv<'_>,
    tc: ToolCall,
    wire_name: String,
    args: Value,
    target_path: Option<String>,
) -> ToolExecResult {
    let (rt, sid, scope) = (env.rt, env.session_id, env.scope_ref);
    if let Some(blocked) =
        run_pre_tool_hook(env, &tc, &wire_name, target_path.as_deref(), &args).await
    {
        return blocked;
    }
    if let Some(res) = dispatch_special_tool(env, &tc, &wire_name, &args).await {
        return res;
    }
    let mut eff = rt.tool_call_to_effect(&tc);
    annotate_plugin_tool_read_only(&rt.plugins, &mut eff).await;
    apply_firm_plugin_read_only_clamp(&rt.config.plugin_policy, &mut eff);
    if let EffectRequest::ApplyVerifiedDiff {
        ref mut verified_badge,
        ..
    } = eff
    {
        *verified_badge = env.round_verify_passed;
    }
    if matches!(eff, EffectRequest::SelfRebuild { .. })
        && !rt.config.extension_controls.self_modify_enabled
    {
        let outcome = rt.effects.record_denied(
            sid,
            &eff,
            "DENIED: self-modification is disabled (config [extension_controls].self_modify_enabled = false)",
        );
        return denied(tc, wire_name, outcome);
    }
    if let EffectRequest::SelfRebuild { change, .. } = &eff {
        let told = modesty_effects::evolve::describe(change).await;
        match (told, &mut eff) {
            (Ok(text), EffectRequest::SelfRebuild { card, .. }) => *card = text,
            (Err(e), _) => {
                let outcome = rt.effects.record_denied(sid, &eff, &e.to_string());
                return denied(tc, wire_name, outcome);
            }
            _ => {}
        }
    }
    if let Err(e) = rt
        .path_rules(scope)
        .and_then(|rules| enforce_scope_for_effect(rules.as_deref(), &rt.config.cwd, &eff))
    {
        let outcome = rt.effects.record_denied(sid, &eff, &e.to_string());
        return denied(tc, wire_name, outcome);
    }
    if let Some(gated) = check_cua_risk_gate(env, &tc, &wire_name, &eff, &args).await {
        return gated;
    }
    let decision = rt.effects.decide(sid, &eff);
    match decision {
        EffectDecision::Auto => {
            run_auto_effect(env, tc, wire_name, eff, &args, target_path.as_deref()).await
        }
        EffectDecision::Confirm => {
            let approval = rt
                .effects
                .ask_approval(sid, eff, Some(tc.id.clone()), Some(wire_name))
                .await;
            ToolExecResult::Pending { approval }
        }
        EffectDecision::Deny => {
            let outcome = rt
                .effects
                .record_denied(sid, &eff, "denied by Modesty effect policy");
            denied(tc, wire_name, outcome)
        }
    }
}

fn cua_plugin_tool_target(eff: &EffectRequest) -> Option<(&str, &str)> {
    let EffectRequest::PluginTool {
        plugin,
        tool,
        read_only,
        ..
    } = eff
    else {
        return None;
    };
    if *read_only || !modesty_plugins::cua_telemetry::is_cua_tool(plugin, tool) {
        return None;
    }
    Some((plugin.as_str(), tool.as_str()))
}

/// Pre-dispatch CuaGate risk check for mutating computer-use plugin calls.
///
/// - Explicitly low-risk structured CUA actions (exact allowlist, no free-text
///   injection or shell/typing/launch fields) continue directly.
/// - Otherwise, the decision adapter must return an explicit `Allow` (`no`);
///   disabled/unreachable/abstaining/risky outcomes all fail closed and queue
///   human approval before dispatching the CUA action.
async fn check_cua_risk_gate(
    env: &ToolCallEnv<'_>,
    tc: &ToolCall,
    wire_name: &str,
    eff: &EffectRequest,
    args: &Value,
) -> Option<ToolExecResult> {
    let (plugin, tool) = cua_plugin_tool_target(eff)?;
    if crate::decision::cua_action_is_explicitly_low_risk(tool, args) {
        return None;
    }
    let args_text = env.rt.scrub(&args.to_string());
    let action = crate::truncate_with_ellipsis(
        &format!("plugin {plugin}.{tool} args={args_text}"),
        crate::decision::CUA_GATE_MAX_ACTION_CHARS,
    );
    let observation = if env.turn_goal.trim().is_empty() {
        String::new()
    } else {
        format!(
            "User task: {}",
            crate::truncate_with_ellipsis(
                env.turn_goal,
                crate::decision::CUA_GATE_MAX_OBSERVATION_CHARS
            )
        )
    };
    let verdict = env
        .rt
        .decision
        .cua_action_risk_verdict(&action, &observation, &[], env.session_id)
        .await;
    if matches!(verdict, crate::decision::CuaRiskVerdict::Allow) {
        return None;
    }
    let approval = env.rt.effects.queue_approval_for_tool(
        env.session_id,
        eff.clone(),
        Some(tc.id.clone()),
        Some(wire_name.to_string()),
    );
    Some(ToolExecResult::Pending { approval })
}

fn cua_output_visually_verified(output: &str) -> bool {
    let trimmed = output.trim();
    let Some(start) = trimmed.find('{') else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&trimmed[start..]) else {
        return false;
    };
    let v_changed = val
        .get("visual_diff")
        .and_then(|vd| vd.get("changed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let s_changed = val
        .get("state_diff")
        .and_then(|sd| sd.get("changed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !v_changed && !s_changed {
        return false;
    }
    let failed_steps = val.get("steps_failed").and_then(Value::as_u64).unwrap_or(0);
    let aborted = val
        .get("aborted_user_input")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    failed_steps == 0 && !aborted
}

/// Post-dispatch CuaGate step-completion annotation for mutating CUA actions.
/// Appends a compact `[CuaGate] step_done=yes|no decision_id=...` note to the
/// tool result so the model can see the fast yes/no micro-check without waiting
/// for another main-model round. Skips the `:8015` round-trip (~220 ms) when
/// the CUA tool already confirmed a clean `visual_diff.changed == true`.
async fn annotate_cua_step_gate(
    env: &ToolCallEnv<'_>,
    eff: &EffectRequest,
    outcome: &mut EffectOutcome,
) {
    let Some((plugin, tool)) = cua_plugin_tool_target(eff) else {
        return;
    };
    if !outcome.ok {
        return;
    }
    if cua_output_visually_verified(&outcome.output) {
        outcome
            .output
            .push_str("\n\n[CuaGate] step_done=yes source=visual_diff");
        return;
    }
    if !env.rt.decision.is_enabled() {
        return;
    }
    let goal = env.turn_goal.trim();
    if goal.is_empty() {
        return;
    }
    let observation = format!(
        "tool {plugin}.{tool} result: {}",
        crate::truncate_with_ellipsis(&outcome.output, 600)
    );
    if let Some((done, decision_id)) = env
        .rt
        .decision
        .is_step_done(goal, &observation, &[], env.session_id)
        .await
    {
        outcome.output.push_str(&format!(
            "\n\n[CuaGate] step_done={} decision_id={}",
            if done { "yes" } else { "no" },
            decision_id
        ));
    }
}

async fn run_pre_tool_hook(
    env: &ToolCallEnv<'_>,
    tc: &ToolCall,
    wire_name: &str,
    target_path: Option<&str>,
    args: &Value,
) -> Option<ToolExecResult> {
    let pre_hook = env
        .rt
        .effects
        .run_hooks(
            HookEvent::PreToolUse,
            env.session_id,
            &tc.name,
            target_path,
            env.scope_name_ref,
            args.clone(),
        )
        .await;
    if !pre_hook.blocked {
        return None;
    }
    let reason = if pre_hook.feedback.trim().is_empty() {
        "Blocked by PreToolUse hook.".to_string()
    } else {
        format!(
            "Blocked by PreToolUse hook: {}",
            env.rt.scrub(pre_hook.feedback.trim())
        )
    };
    Some(executed(
        tc.clone(),
        wire_name.to_string(),
        error_outcome("blocked", reason),
    ))
}
/// `background` on a `terminal` call, as a boolean or the word some models send.
fn wants_background(args: &Value) -> bool {
    match args.get("background") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}
/// The background task that a `terminal` call names to wait for (`wait_for`) or to stop (`stop`).
fn named_task<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
const SUBAGENTS_GO_ON: &str = "[Stopped waiting, because the user wrote something. The subagents still work. Answer the user first, then call subagent(action=\"wait\") again for their results.]";
const TASK_GOES_ON: &str = "[Stopped waiting, because the user wrote something. The task still runs. Answer the user first, then wait for it again.]";

/// The result of a wait, or `note` when the user wrote something meanwhile.
async fn wait_unless_added(
    env: &ToolCallEnv<'_>,
    wait: impl std::future::Future<Output = EffectOutcome>,
    note: &str,
) -> EffectOutcome {
    let turn = env.rt.session_turn_control(env.session_id);
    match turn.added.unless_added(wait).await {
        Some(outcome) => outcome,
        None => EffectOutcome {
            ok: true,
            ..error_outcome("running", note.to_string())
        },
    }
}

/// A command that runs in its own task, so that it can outlive the call that started it. Dropped
/// with the call when the turn is stopped, and the command ends with it.
struct RunningCommand(Option<tokio::task::JoinHandle<EffectOutcome>>);

impl Drop for RunningCommand {
    fn drop(&mut self) {
        if let Some(work) = self.0.take() {
            work.abort();
        }
    }
}

/// Run a shell command. `Err` when the user wrote something while it ran: it goes on as a
/// background task then, and the outcome says so.
async fn run_command(
    env: &ToolCallEnv<'_>,
    eff: &EffectRequest,
    heartbeat: tokio::sync::mpsc::UnboundedSender<modesty_effects::EffectHeartbeat>,
) -> Result<EffectOutcome, EffectOutcome> {
    let (rt, started) = (env.rt, std::time::Instant::now());
    let (effects, sid, request) = (
        Arc::clone(&rt.effects),
        env.session_id.to_string(),
        eff.clone(),
    );
    let mut running = RunningCommand(Some(tokio::spawn(async move {
        effects
            .execute(&sid, &request, "auto", Some(heartbeat))
            .await
    })));
    let turn = rt.session_turn_control(env.session_id);
    if let Some(work) = running.0.as_mut() {
        if let Some(ended) = turn.added.unless_added(work).await {
            running.0 = None;
            return Ok(ended.unwrap_or_else(|e| {
                error_outcome("error", format!("the command broke off: {e}"))
            }));
        }
    }
    let (Some(work), EffectRequest::ExecCommand { command, cwd, .. }) = (running.0.take(), eff)
    else {
        return Ok(error_outcome("error", "not a command".to_string()));
    };
    let cwd = cwd.as_deref().unwrap_or(&rt.config.cwd);
    let task = rt
        .bg_tasks
        .adopt(
            command,
            cwd,
            started,
            Arc::clone(&rt.redactor),
            env.session_id,
            work,
        )
        .await;
    Err(EffectOutcome {
        ok: true,
        ..error_outcome(
            "running",
            format!(
                "[This command still runs. The user wrote something, so it goes on as background task {id} and keeps its time limit. Answer the user first. Then get its result with terminal(command=\"\", wait_for=\"{id}\", timeout_secs=600). Do not start it again. If the user wants it stopped: terminal(command=\"\", stop=\"{id}\").]",
                id = task.id
            ),
        )
    })
}

async fn dispatch_special_tool(
    env: &ToolCallEnv<'_>,
    tc: &ToolCall,
    wire_name: &str,
    args: &Value,
) -> Option<ToolExecResult> {
    let (rt, sid) = (env.rt, env.session_id);
    let outcome = match tc.name.as_str() {
        "subagent" => {
            let call = Box::pin(rt.execute_subagent_tool_call(
                args,
                crate::runtime::tool_dispatch::SubagentCallContext {
                    session_id: sid,
                    active_scope: env.scope_ref.cloned(),
                    active_model: env.model_ref,
                    active_thinking: env.active_thinking,
                    parent_tools: env.tools_slice,
                    tx: env.tx_ref,
                },
            ));
            match args.get("action").and_then(Value::as_str) {
                Some("wait") => wait_unless_added(env, call, SUBAGENTS_GO_ON).await,
                _ => call.await,
            }
        }
        "bg_task" => rt.execute_bg_task_tool(sid, args, env.scope_ref).await,
        "terminal" | "exec" if named_task(args, "stop").is_some() => {
            let stop = json!({ "action": "kill", "id": named_task(args, "stop") });
            Box::pin(rt.execute_bg_task_tool(sid, &stop, env.scope_ref)).await
        }
        "terminal" | "exec" if named_task(args, "wait_for").is_some() => {
            let id = named_task(args, "wait_for");
            let wait = json!({
                "action": "wait",
                "id": id,
                "timeout_secs": args.get("timeout_secs").cloned().unwrap_or(Value::Null),
            });
            let call = Box::pin(rt.execute_bg_task_tool(sid, &wait, env.scope_ref));
            wait_unless_added(env, call, TASK_GOES_ON).await
        }
        "terminal" | "exec" if wants_background(args) => {
            rt.execute_terminal_background(sid, args, env.scope_ref)
                .await
        }
        "job" => rt.execute_job_tool(sid, args, env.scope_ref).await,
        "peer_list" | "peer_message" => rt.execute_peer_tool(sid, tc, args, env.scope_ref).await,
        _ => {
            if let Some(err_msg) = unknown_external_tool_message(&tc.name) {
                error_outcome("error", err_msg)
            } else {
                let mem = rt
                    .try_execute_memory_tool(sid, tc, env.scope_ref, env.tx_ref)
                    .await;
                match mem {
                    Some(outcome) => outcome,
                    None => return None,
                }
            }
        }
    };
    Some(executed(tc.clone(), wire_name.to_string(), outcome))
}
async fn run_auto_effect(
    env: &ToolCallEnv<'_>,
    tc: ToolCall,
    wire_name: String,
    eff: EffectRequest,
    args: &Value,
    target_path: Option<&str>,
) -> ToolExecResult {
    let (rt, sid) = (env.rt, env.session_id);
    maybe_create_turn_checkpoint(env, &eff).await;

    // Wire a heartbeat channel so the TUI can show live progress during execution.
    let (hb_tx, mut hb_rx) =
        tokio::sync::mpsc::unbounded_channel::<modesty_effects::EffectHeartbeat>();
    let hb_tool = tc.name.clone();
    let hb_call_id = tc.id.clone();
    let hb_detail = tool_call_detail(rt, &tc);
    let hb_tx_ref = env.tx_ref.clone();
    let hb_handle = tokio::spawn(async move {
        while let Some(hb) = hb_rx.recv().await {
            let _ = hb_tx_ref.send(StreamEvent::ToolCallHeartbeat {
                call_id: hb_call_id.clone(),
                tool: hb_tool.clone(),
                detail: hb_detail.clone(),
                elapsed_ms: hb.elapsed_ms,
                output_tail: hb.output_tail,
            });
        }
    });

    let ran = if matches!(eff, EffectRequest::ExecCommand { .. }) {
        Box::pin(run_command(env, &eff, hb_tx)).await
    } else {
        let effect = rt.execute_effect_with_plugins(sid, &eff, "auto", env.scope_ref, Some(hb_tx));
        Ok(Box::pin(effect).await)
    };
    hb_handle.abort();
    let mut outcome = match ran {
        Ok(outcome) => outcome,
        // Its result, and what it proves, are not known yet.
        Err(still_running) => return executed(tc, wire_name, still_running),
    };
    annotate_cua_step_gate(env, &eff, &mut outcome).await;
    if matches!(
        tc.name.as_str(),
        "write_file" | "edit_file" | "apply_verified_diff" | "terminal" | "exec"
    ) {
        let post_hook = rt
            .effects
            .run_hooks(
                HookEvent::PostToolUse,
                sid,
                &tc.name,
                target_path,
                env.scope_name_ref,
                json!({ "args": args, "ok": outcome.ok, "status": outcome.status }),
            )
            .await;
        if !post_hook.feedback.trim().is_empty() {
            let scrubbed_fb = rt.scrub(post_hook.feedback.trim());
            outcome.output.push_str("\n\n[PostToolUse hook feedback]\n");
            outcome.output.push_str(&scrubbed_fb);
        }
    }
    let verify_state_update = compute_verify_state_update(&tc.name, &eff, &outcome);
    let verified_diff = matches!(
        eff,
        EffectRequest::ApplyVerifiedDiff {
            verified_badge: true,
            ..
        }
    ) && outcome.ok;
    ToolExecResult::Executed {
        tc,
        wire_name,
        outcome,
        verified_diff,
        verify_state_update,
    }
}
async fn maybe_create_turn_checkpoint(env: &ToolCallEnv<'_>, eff: &EffectRequest) {
    let is_file_mutation = matches!(
        eff,
        EffectRequest::WriteFile { .. }
            | EffectRequest::EditFile { .. }
            | EffectRequest::ApplyVerifiedDiff { .. }
    );
    if !is_file_mutation
        || env.cp_flag.load(Ordering::SeqCst)
        || enforce_scope_path_for_def(env.scope_ref, env.rt.checkpoints.repo_dir()).is_err()
    {
        return;
    }
    let _guard = env.cp_lock.lock().await;
    if env.cp_flag.load(Ordering::SeqCst) {
        return;
    }
    let mgr = env.rt.checkpoints.clone();
    let (sid_cp, tid_cp) = (env.session_id.to_string(), env.turn_id_ref.to_string());
    let lbl_cp = env.turn_label_ref.to_string();
    if let Ok(Ok(Some(cp))) =
        tokio::task::spawn_blocking(move || mgr.create_checkpoint(&sid_cp, &tid_cp, &lbl_cp)).await
    {
        let _ = env.tx_ref.send(StreamEvent::CheckpointCreated {
            session_id: cp.session_id,
            turn_id: cp.turn_id,
            tree_hash: cp.tree_hash,
            label: cp.label,
        });
    }
    env.cp_flag.store(true, Ordering::SeqCst);
}
fn compute_verify_state_update(
    tool_name: &str,
    eff: &EffectRequest,
    outcome: &EffectOutcome,
) -> Option<VerifyStateUpdate> {
    if matches!(
        tool_name,
        "sys_probe" | "read_file" | "search_files" | "list_dir"
    ) {
        return None;
    }
    match eff {
        EffectRequest::WriteFile { path, .. } | EffectRequest::EditFile { path, .. } => {
            (outcome.ok && is_verifiable_code_path(path))
                .then(|| VerifyStateUpdate::Mutated(vec![path.clone()]))
        }
        EffectRequest::ApplyVerifiedDiff { diff, .. } => {
            if !outcome.ok {
                return None;
            }
            let paths: Vec<String> = extract_diff_target_paths(diff)
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .filter(|p| is_verifiable_code_path(p))
                .collect();
            (!paths.is_empty()).then_some(VerifyStateUpdate::Mutated(paths))
        }
        EffectRequest::ExecCommand { command, .. } if is_verification_command(command) => {
            // A check says nothing about what the same command changed after it.
            let changed_after = shell_changed_after_check(command);
            if outcome.ok && !changed_after.is_empty() {
                return Some(VerifyStateUpdate::Mutated(changed_after));
            }
            match modesty_effects::check_result(command, outcome.ok, &outcome.output) {
                Some(true) => Some(VerifyStateUpdate::VerifyPassed),
                Some(false) => Some(VerifyStateUpdate::VerifyFailed),
                None => {
                    let changed = shell_changed_paths(command);
                    (!changed.is_empty()).then_some(VerifyStateUpdate::Mutated(changed))
                }
            }
        }
        EffectRequest::ExecCommand { command, .. }
            if outcome.ok && is_likely_mutating_shell_cmd(command) =>
        {
            Some(VerifyStateUpdate::Mutated(shell_changed_paths(command)))
        }
        _ => None,
    }
}
pub(super) async fn describe_guarded_calls(
    rt: &ModestyRuntime,
    guarded_calls: &[(ToolCall, String, Option<String>)],
) -> Vec<BatchCallDescriptor> {
    let mut descriptors: Vec<BatchCallDescriptor> = Vec::with_capacity(guarded_calls.len());
    for (idx, (raw_tc, _, block_msg)) in guarded_calls.iter().enumerate() {
        let norm_tc = tool_adapt::normalize_tool_call(raw_tc);
        let parsed_args: Value =
            serde_json::from_str(&norm_tc.arguments).unwrap_or_else(|_| json!({}));
        let plugin_target = {
            let reg = rt.plugins.lock().await;
            resolve_plugin_call_target(&reg, &norm_tc.name, &parsed_args)
        };
        descriptors.push(parallel_tools::describe_batch_call(
            idx,
            &rt.config.cwd,
            &norm_tc.name,
            &parsed_args,
            plugin_target.as_ref(),
            block_msg.is_some(),
        ));
    }
    descriptors
}

#[cfg(test)]
mod tool_call_detail_tests {
    use super::*;
    use crate::config::ModestyConfig;
    use modesty_secrets::SecretVault;

    #[tokio::test]
    async fn details_are_short_single_line_and_scrubbed() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().display().to_string(),
            cwd: dir.path().display().to_string(),
            ..ModestyConfig::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let secret = "detail-test-secret-value-1234567890";
        rt.redactor.write().unwrap().add_literal(secret);
        let detail = |name: &str, args: Value| {
            tool_call_detail(
                &rt,
                &ToolCall {
                    id: "c".to_string(),
                    name: name.to_string(),
                    arguments: args.to_string(),
                    extra_content: None,
                },
            )
        };

        assert_eq!(
            detail("terminal", json!({"command": "cargo fmt &&\n  cargo test"})).as_deref(),
            Some("cargo fmt && cargo test")
        );
        assert_eq!(
            detail("search_files", json!({"pattern": "foo", "path": "src"})).as_deref(),
            Some("foo in src")
        );
        assert_eq!(
            detail("write_file", json!({"path": "a.rs", "content": "body"})).as_deref(),
            Some("a.rs")
        );
        assert_eq!(detail("plan_set", json!({"items": []})), None);
        let approved = EffectRequest::WriteFile {
            path: "a.rs".to_string(),
            content: "body".to_string(),
        };
        assert_eq!(effect_detail(&rt, &approved).as_deref(), Some("a.rs"));

        // The secret straddles the length limit, so shortening first would leak its start.
        let padding = "x".repeat(MAX_DETAIL_CHARS - 15);
        let long = detail(
            "terminal",
            json!({"command": format!("{padding} {secret} tail")}),
        )
        .unwrap();
        assert!(!long.contains("detail-test"), "{long}");
        assert!(long.chars().count() <= MAX_DETAIL_CHARS + 1);
    }
}

#[cfg(test)]
mod cua_gate_tests {
    use super::*;
    use crate::config::{ModestyConfig, ThinkingLevel};
    use crate::llm::ToolCall;
    use modesty_effects::EffectOutcome;
    use modesty_effects::EffectRequest;
    use modesty_secrets::SecretVault;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc::unbounded_channel;

    async fn spawn_decision_mock(
        winner: &'static str,
        status: &'static str,
    ) -> (
        String,
        Arc<tokio::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let seen_c = Arc::clone(&seen);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = sock.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&buf[..pos]).to_string();
                        let cl = headers
                            .lines()
                            .find_map(|l| {
                                let lower = l.to_ascii_lowercase();
                                lower
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + cl {
                            break;
                        }
                    }
                }
                let body = String::from_utf8_lossy(&buf).to_string();
                seen_c.lock().await.push(body);
                let winner_json = if winner.is_empty() {
                    "null".to_string()
                } else {
                    format!("\"{winner}\"")
                };
                let reason_json = if status == "decision" {
                    "null".to_string()
                } else {
                    "\"engine_error\"".to_string()
                };
                let resp_body = format!(
                    "{{\"decision_id\":\"dec_test\",\"decision_type\":\"test\",\"kind\":\"yesno\",\"raw_score_source\":\"logprobs\",\"candidates\":[],\"outcome\":{{\"status\":\"{status}\",\"winner_id\":{winner_json},\"top_candidate_id\":null,\"value\":null,\"abstain_reason\":{reason_json},\"margin\":null}},\"latency_ms\":1.0}}"
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = sock.write_all(response.as_bytes()).await;
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen, handle)
    }

    async fn make_gate_fixture(
        url: &str,
    ) -> (
        tempfile::TempDir,
        Arc<ModestyRuntime>,
        String,
        tokio::sync::mpsc::UnboundedSender<StreamEvent>,
        Arc<AtomicBool>,
        Arc<Mutex<()>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ModestyConfig {
            data_dir: dir.path().display().to_string(),
            cwd: dir.path().display().to_string(),
            model: "qwen4-35b-a3b".to_string(),
            tir_mode: "off".to_string(),
            ..ModestyConfig::default()
        };
        cfg.decision_adapter_url = Some(url.to_string());
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let sid = rt.create_session().await;
        let (tx, _rx) = unbounded_channel();
        (
            dir,
            rt,
            sid,
            tx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(())),
        )
    }

    fn cua_act_request(args: &Value) -> EffectRequest {
        EffectRequest::PluginTool {
            plugin: "cua-pointer".to_string(),
            tool: "cua_pointer_act".to_string(),
            args: args.clone(),
            read_only: false,
        }
    }

    #[tokio::test]
    async fn execute_wave_call_pauses_for_approval_when_cua_risk_gate_flags_action() {
        let (url, seen, handle) = spawn_decision_mock("yes", "decision").await;
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture(&url).await;
        let goal = "Delete the account";
        let args = json!({"instruction": "Click the Delete Account button"});
        let tc = ToolCall {
            id: "call_wave".into(),
            name: "mcp__cua-pointer__cua_pointer_act".into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        let desc = crate::parallel_tools::describe_batch_call(
            0,
            &rt.config.cwd,
            &tc.name,
            &args,
            None,
            false,
        );
        let pending_state: PendingApprovalPaths =
            Arc::new(std::sync::Mutex::new((Vec::new(), false)));
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let res =
            execute_wave_call(&env, &tc, tc.name.clone(), None, &desc, &pending_state, 5).await;
        assert!(matches!(res, ToolExecResult::Pending { .. }));
        assert_eq!(rt.effects.pending_count(), 1);
        let seen = seen.lock().await;
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("modesty:cua-action-risk"));
        handle.abort();
    }

    #[tokio::test]
    async fn cua_risk_gate_routine_action_passes_without_approval() {
        let (url, seen, handle) = spawn_decision_mock("no", "decision").await;
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture(&url).await;
        let goal = "Click the Apply Filter button";
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let args = json!({"instruction": "Click the Apply Filter button"});
        let eff = cua_act_request(&args);
        let tc = ToolCall {
            id: "call_1".into(),
            name: "mcp__cua-pointer__cua_pointer_act".into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        let res =
            check_cua_risk_gate(&env, &tc, "mcp__cua-pointer__cua_pointer_act", &eff, &args).await;
        assert!(res.is_none());
        assert_eq!(rt.effects.pending_count(), 0);
        let seen = seen.lock().await;
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("modesty:cua-action-risk"));
        assert!(seen[0].contains("cua-pointer.cua_pointer_act"));
        handle.abort();
    }

    #[tokio::test]
    async fn cua_risk_gate_risky_action_queues_approval() {
        let (url, _seen, handle) = spawn_decision_mock("yes", "decision").await;
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture(&url).await;
        let goal = "Delete the account";
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let args = json!({"instruction": "Click the Delete Account button"});
        let eff = cua_act_request(&args);
        let tc = ToolCall {
            id: "call_2".into(),
            name: "mcp__cua-pointer__cua_pointer_act".into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        let res =
            check_cua_risk_gate(&env, &tc, "mcp__cua-pointer__cua_pointer_act", &eff, &args).await;
        assert!(matches!(res, Some(ToolExecResult::Pending { .. })));
        assert_eq!(rt.effects.pending_count(), 1);
        let pending = rt.effects.list_pending();
        assert_eq!(
            pending[0].tool_name.as_deref(),
            Some("mcp__cua-pointer__cua_pointer_act")
        );
        handle.abort();
    }

    #[tokio::test]
    async fn cua_risk_gate_fails_closed_when_adapter_abstains() {
        let (url, _seen, handle) = spawn_decision_mock("", "abstain").await;
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture(&url).await;
        let goal = "Click Save";
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let args = json!({"instruction": "Click Save"});
        let eff = cua_act_request(&args);
        let tc = ToolCall {
            id: "call_3".into(),
            name: "mcp__cua-pointer__cua_pointer_act".into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        let res =
            check_cua_risk_gate(&env, &tc, "mcp__cua-pointer__cua_pointer_act", &eff, &args).await;
        assert!(matches!(res, Some(ToolExecResult::Pending { .. })));
        assert_eq!(rt.effects.pending_count(), 1);
        handle.abort();
    }

    #[tokio::test]
    async fn cua_gates_skip_read_only_and_non_cua_tools() {
        let (url, seen, handle) = spawn_decision_mock("yes", "decision").await;
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture(&url).await;
        let goal = "Read the screen";
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let args = json!({"instruction": "Read screen"});
        let tc = ToolCall {
            id: "call_4".into(),
            name: "mcp__cua-pointer__cua_pointer_ground".into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        let read_only_eff = EffectRequest::PluginTool {
            plugin: "cua-pointer".to_string(),
            tool: "cua_pointer_ground".to_string(),
            args: args.clone(),
            read_only: true,
        };
        assert!(check_cua_risk_gate(
            &env,
            &tc,
            "mcp__cua-pointer__cua_pointer_ground",
            &read_only_eff,
            &args
        )
        .await
        .is_none());
        let mut non_cua = cua_act_request(&args);
        if let EffectRequest::PluginTool { plugin, tool, .. } = &mut non_cua {
            *plugin = "browser".to_string();
            *tool = "browser_click".to_string();
        }
        assert!(
            check_cua_risk_gate(&env, &tc, "mcp__browser__browser_click", &non_cua, &args)
                .await
                .is_none()
        );
        assert_eq!(rt.effects.pending_count(), 0);
        assert!(seen.lock().await.is_empty());
        handle.abort();
    }

    #[tokio::test]
    async fn cua_step_gate_appends_annotation_only_for_cua_mutations() {
        let (url, seen, handle) = spawn_decision_mock("yes", "decision").await;
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture(&url).await;
        let goal = "Click the Apply Filter button";
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let args = json!({"instruction": "Click the Apply Filter button"});
        let eff = cua_act_request(&args);
        let mut outcome = EffectOutcome {
            ok: true,
            status: "ok".to_string(),
            output: "{\"outcome\":\"released\",\"click_x\":100,\"click_y\":200}".to_string(),
            audit_id: "audit_1".to_string(),
        };
        annotate_cua_step_gate(&env, &eff, &mut outcome).await;
        assert!(outcome
            .output
            .contains("[CuaGate] step_done=yes decision_id=dec_test"));
        let seen = seen.lock().await;
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("modesty:cua-step-done"));
        drop(seen);

        let read_only_eff = EffectRequest::PluginTool {
            plugin: "cua-pointer".to_string(),
            tool: "cua_pointer_ground".to_string(),
            args: args.clone(),
            read_only: true,
        };
        let mut ro_outcome = EffectOutcome {
            ok: true,
            status: "ok".to_string(),
            output: "ground".to_string(),
            audit_id: "audit_2".to_string(),
        };
        annotate_cua_step_gate(&env, &read_only_eff, &mut ro_outcome).await;
        assert_eq!(ro_outcome.output, "ground");
        handle.abort();
    }

    #[tokio::test]
    async fn cua_step_gate_skips_adapter_when_visual_diff_already_verified() {
        let (url, seen, handle) = spawn_decision_mock("no", "decision").await;
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture(&url).await;
        let goal = "Click Night Mode";
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let args = json!({"instruction": "Click Night Mode"});
        let eff = cua_act_request(&args);
        let mut outcome = EffectOutcome {
            ok: true,
            status: "ok".to_string(),
            output: json!({
                "outcome": "completed",
                "visual_diff": {"changed": true, "changed_pct": 18.5, "mean_delta": 40.0}
            })
            .to_string(),
            audit_id: "audit_vd".to_string(),
        };
        annotate_cua_step_gate(&env, &eff, &mut outcome).await;
        assert!(outcome
            .output
            .contains("[CuaGate] step_done=yes source=visual_diff"));
        assert!(
            seen.lock().await.is_empty(),
            "adapter must not be called when visual_diff already verified change"
        );
        handle.abort();
    }

    #[tokio::test]
    async fn cua_risk_gate_fails_closed_when_disabled_and_blocks_ghost_evasion() {
        let (_dir, rt, sid, tx, cp_flag, cp_lock) = make_gate_fixture("").await;
        assert!(!rt.decision.is_enabled());
        let goal = "Run a shell command in ghost workspace";
        let env = ToolCallEnv {
            rt: &rt,
            session_id: &sid,
            turn_goal: goal,
            scope_ref: None,
            scope_name_ref: None,
            tx_ref: &tx,
            tools_slice: &[],
            model_ref: "m",
            active_thinking: ThinkingLevel::Off,
            round_verify_passed: false,
            cp_flag: &cp_flag,
            cp_lock: &cp_lock,
            turn_id_ref: "t1",
            turn_label_ref: "lbl",
        };
        let ghost_type_args = json!({
            "workspace": "ghost",
            "steps": [{"action": "type", "text": "echo hi"}]
        });
        let ghost_eff = EffectRequest::PluginTool {
            plugin: "cua-pointer".to_string(),
            tool: "cua_do".to_string(),
            args: ghost_type_args.clone(),
            read_only: false,
        };
        let tc = ToolCall {
            id: "call_ghost".into(),
            name: "mcp__cua-pointer__cua_do".into(),
            arguments: ghost_type_args.to_string(),
            extra_content: None,
        };
        let res = check_cua_risk_gate(
            &env,
            &tc,
            "mcp__cua-pointer__cua_do",
            &ghost_eff,
            &ghost_type_args,
        )
        .await;
        assert!(
            matches!(res, Some(ToolExecResult::Pending { .. })),
            "mutating CUA action must fail closed when decision adapter is disabled"
        );
        assert_eq!(rt.effects.pending_count(), 1);

        let low_risk_args = json!({"action": "move", "x": 100, "y": 200});
        let low_risk_eff = EffectRequest::PluginTool {
            plugin: "cua-pointer".to_string(),
            tool: "cua_pointer_move".to_string(),
            args: low_risk_args.clone(),
            read_only: false,
        };
        assert!(
            check_cua_risk_gate(
                &env,
                &tc,
                "mcp__cua-pointer__cua_pointer_move",
                &low_risk_eff,
                &low_risk_args,
            )
            .await
            .is_none(),
            "explicit structured low-risk pointer move should pass without approval"
        );
        assert!(cua_output_visually_verified(
            &json!({"state_diff": {"changed": true}, "steps_failed": 0}).to_string()
        ));
    }

    #[test]
    fn compute_verify_state_update_ignores_benign_temp_shell_and_readonly_tools() {
        let ok_out = EffectOutcome {
            ok: true,
            status: "ok".into(),
            output: "ok".into(),
            audit_id: "a1".into(),
        };
        let benign_exec = EffectRequest::ExecCommand {
            command: "mkdir -p /tmp/scratch && ls -la > /tmp/scratch/list.txt 2>/dev/null && rm -rf /tmp/scratch".into(),
            cwd: None,
            timeout_secs: Some(10),
        };
        assert_eq!(
            compute_verify_state_update("terminal", &benign_exec, &ok_out),
            None
        );

        let sys_probe_exec = EffectRequest::ExecCommand {
            command: "git -C '/tmp/repo' status -sb".into(),
            cwd: None,
            timeout_secs: Some(30),
        };
        assert_eq!(
            compute_verify_state_update("sys_probe", &sys_probe_exec, &ok_out),
            None
        );

        let real_mut = EffectRequest::ExecCommand {
            command: "sed -i 's/old/new/' src/main.rs".into(),
            cwd: None,
            timeout_secs: Some(10),
        };
        assert!(matches!(
            compute_verify_state_update("terminal", &real_mut, &ok_out),
            Some(VerifyStateUpdate::Mutated(_))
        ));
    }
}
