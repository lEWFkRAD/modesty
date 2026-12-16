use super::policy::{
    is_likely_mutating_shell_cmd, is_verifiable_code_path, is_verification_command,
    VerifyStateUpdate,
};
use crate::config::ThinkingLevel;
use crate::events::StreamEvent;
use crate::llm::ToolCall;
use crate::parallel_tools::{self, BatchCallDescriptor};
use crate::runtime::{annotate_plugin_tool_read_only, resolve_plugin_call_target, ModestyRuntime};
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
pub(super) type PendingApprovalPaths = Arc<std::sync::Mutex<(Vec<Option<PathBuf>>, bool)>>;
pub(super) struct ToolCallEnv<'a> {
    pub(super) rt: &'a ModestyRuntime,
    pub(super) session_id: &'a str,
    pub(super) scope_ref: Option<&'a ScopeDefinition>,
    pub(super) scope_name_ref: Option<&'a str>,
    pub(super) tx_ref: &'a UnboundedSender<StreamEvent>,
    pub(super) tools_slice: &'a [Value],
    pub(super) model_ref: &'a str,
    pub(super) active_thinking: ThinkingLevel,
    pub(super) force_auto: bool,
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
    if let EffectRequest::ApplyVerifiedDiff {
        ref mut verified_badge,
        ..
    } = eff
    {
        *verified_badge = env.round_verify_passed;
    }
    if let Err(e) = enforce_scope_for_effect(scope, &rt.config.cwd, &eff) {
        let outcome = rt.effects.record_denied(sid, &eff, &e.to_string());
        return denied(tc, wire_name, outcome);
    }
    let decision = match rt.effects.evaluate(&eff) {
        EffectDecision::Confirm if env.force_auto => EffectDecision::Auto,
        other => other,
    };
    match decision {
        EffectDecision::Auto => {
            run_auto_effect(env, tc, wire_name, eff, &args, target_path.as_deref()).await
        }
        EffectDecision::Confirm => {
            let approval =
                rt.effects
                    .queue_approval_for_tool(sid, eff, Some(tc.id.clone()), Some(wire_name));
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
async fn dispatch_special_tool(
    env: &ToolCallEnv<'_>,
    tc: &ToolCall,
    wire_name: &str,
    args: &Value,
) -> Option<ToolExecResult> {
    let (rt, sid) = (env.rt, env.session_id);
    let outcome = match tc.name.as_str() {
        "subagent" => {
            rt.execute_subagent_tool_call(
                sid,
                args,
                env.scope_ref.cloned(),
                env.model_ref,
                env.active_thinking,
                env.force_auto,
                env.tools_slice,
                env.tx_ref,
            )
            .await
        }
        "bg_task" => {
            rt.execute_bg_task_tool(sid, args, env.force_auto, env.scope_ref)
                .await
        }
        "job" => rt.execute_job_tool(sid, args, env.scope_ref).await,
        "peer_list" | "peer_message" => {
            rt.execute_peer_tool(sid, tc, args, env.scope_ref, env.force_auto)
                .await
        }
        _ => {
            let mem = rt
                .try_execute_memory_tool(sid, tc, env.scope_ref, env.tx_ref)
                .await;
            match mem {
                Some(outcome) => outcome,
                None => return None,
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
    let mut outcome = rt
        .execute_effect_with_plugins(sid, &eff, "auto", env.scope_ref)
        .await;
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
    let verify_state_update = compute_verify_state_update(&eff, &outcome);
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
    eff: &EffectRequest,
    outcome: &EffectOutcome,
) -> Option<VerifyStateUpdate> {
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
            Some(if outcome.ok {
                VerifyStateUpdate::VerifyPassed
            } else {
                VerifyStateUpdate::VerifyFailed
            })
        }
        EffectRequest::ExecCommand { command, .. }
            if outcome.ok && is_likely_mutating_shell_cmd(command) =>
        {
            let preview: String = command.trim().chars().take(48).collect();
            Some(VerifyStateUpdate::Mutated(vec![format!("shell:{preview}")]))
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
