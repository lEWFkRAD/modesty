use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde_json::{json, Value};
use tokio::sync::{mpsc::UnboundedSender, watch};

use modesty_secrets::SecretRedactor;

use crate::events::StreamEvent;
use crate::history::{
    compact_intra_turn_messages, compact_messages_on_overflow, estimate_messages_tokens,
    estimate_tool_schema_tokens_for_profile, planned_calls, EmptyRetryDirective, EmptyRetryTracker,
    ToolLoopGuard,
};
use crate::llm::{
    is_context_overflow_error, is_retryable_transient_error, BasaltRequestOptions, ThinkingLevel,
    ToolCall, TurnCompletion,
};
use crate::memory::{load_repo_rules, offload_large_tool_output, SkillRegistry};
use crate::parallel_tools::{self, BatchCallDescriptor, ToolBatchWave};
use crate::runtime::turn_loop::{
    attach_viewed_picture, effective_compact_target, effective_compact_threshold,
    fold_earlier_in_turn_images, full_window_message_budget, harness_note, overflow_compact_target,
};
use crate::scopes::enforce_scope_path_for_def;
use crate::store::{ChatMessage, SessionStore};
use crate::tool_adapt;

use super::tools::execute_subagent_tool;
use super::{
    filter_tools_for_subagent_with_policy, resolve_subagent_persona_prompt, ProgressUpdate,
    SubagentControl, SubagentHandle, SubagentManager, SubagentSteeringMsg, SubagentWorkerCtx,
    ToolAllowlist,
};

pub(crate) fn scrub_with_rwlock(
    redactor: &Arc<std::sync::RwLock<SecretRedactor>>,
    text: &str,
) -> String {
    match redactor.read() {
        Ok(r) => r.scrub(text),
        Err(poisoned) => poisoned.into_inner().scrub(text),
    }
}

/// Compact a subagent's history without losing its task (the message after the system
/// prompt). Dropping old messages would leave only a short preview of it, and a subagent
/// has no user to ask again. A long task is still trimmed like any other message.
fn compact_keeping_task(messages: &mut Vec<ChatMessage>, budget_tokens: usize) -> usize {
    let len_before = messages.len();
    let mut head: Vec<ChatMessage> = messages.iter().take(2).cloned().collect();
    let saved = compact_messages_on_overflow(messages, budget_tokens, 0);
    if messages.len() < len_before {
        compact_intra_turn_messages(&mut head, 0);
        messages.splice(..1, head);
    }
    saved
}

/// Task configuration for a single subagent worker run.
pub(crate) struct SubagentRunSpec {
    pub id: String,
    pub role: String,
    pub persona: String,
    pub prompt: String,
    pub initial_messages: Option<Vec<ChatMessage>>,
    pub read_only: bool,
    pub max_steps: usize,
    pub step_offset: usize,
    pub prior_tir_hops: usize,
    pub prior_tool_calls: usize,
    pub execution_timeout_secs: u64,
    pub ctx: SubagentWorkerCtx,
    pub entries: Arc<std::sync::Mutex<HashMap<String, SubagentHandle>>>,
    pub sessions: Option<Arc<SessionStore>>,
    pub parent_tx: Option<UnboundedSender<StreamEvent>>,
}

/// A subagent may call what it was offered. `view_image` is never offered (see its entry in the
/// tool registry) and goes with `read_file`, whose rules for paths it shares.
pub(crate) fn subagent_may_call(offered: &[Value], name: &str) -> bool {
    let name = if name == "view_image" {
        "read_file"
    } else {
        name
    };
    offered
        .iter()
        .any(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some(name))
}

pub(crate) async fn run_subagent_worker(
    spec: SubagentRunSpec,
    mut steer_rx: tokio::sync::mpsc::UnboundedReceiver<SubagentSteeringMsg>,
    mut interrupt_rx: watch::Receiver<u64>,
    mut control_rx: watch::Receiver<SubagentControl>,
) -> (String, usize, usize, String, Vec<ChatMessage>) {
    let SubagentRunSpec {
        id,
        role,
        persona,
        prompt,
        initial_messages,
        read_only,
        max_steps,
        step_offset,
        prior_tir_hops,
        prior_tool_calls,
        execution_timeout_secs,
        ctx,
        entries,
        sessions,
        parent_tx,
    } = spec;
    let id = id.as_str();
    let role = role.as_str();
    let persona = persona.as_str();
    let prompt = prompt.as_str();
    let sub_profile = ctx.basalt.model_profile(&ctx.active_model);
    let sub_minimal = ctx.config.harness_mode.is_minimal_for(&sub_profile);
    let allowlist = ToolAllowlist::from_option_slice(ctx.allowed_tools.as_deref());
    let filtered_raw = filter_tools_for_subagent_with_policy(&ctx.tools, read_only, &allowlist);
    let include_list_dir = !sub_minimal && allowlist.allows("list_dir");
    let sub_tools = if sub_minimal && allowlist.is_unrestricted() {
        tool_adapt::adapt_tools_for_profile_minimal(&filtered_raw, &sub_profile)
    } else {
        tool_adapt::adapt_tools_for_profile(&filtered_raw, &sub_profile, include_list_dir)
    };
    let sub_tool_schema_tokens =
        estimate_tool_schema_tokens_for_profile(&sub_tools, sub_profile.is_tir);

    let mut messages = if let Some(existing) = initial_messages {
        existing
    } else {
        let mut sys_sections = vec![tool_adapt::adapt_system_prompt_for_profile(
            &resolve_subagent_persona_prompt(role, persona),
            &sub_profile,
        )];
        if let Some((path, rules)) = load_repo_rules(Path::new(&ctx.config.cwd)) {
            let fname = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "MODESTY.md".to_string());
            sys_sections.push(format!("## Repository Rules (`{fname}`)\n{rules}"));
        }
        let has_load_skill = sub_tools
            .iter()
            .any(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("load_skill"));
        if has_load_skill {
            let skill_reg = SkillRegistry::scan(&ctx.data_dir, Path::new(&ctx.config.cwd));
            if !skill_reg.is_empty() {
                sys_sections.push(format!(
                    "## Available Skills (call `load_skill` to read full instructions)\n{}",
                    skill_reg.render_catalog()
                ));
            }
        }
        if let Some(ref sc) = ctx.active_scope {
            let mut note = format!(
                "## Inherited Scope: `{}` ({})\n- Hindsight bank: `{}`\n- RSI export: {}",
                sc.name,
                sc.label,
                sc.hindsight_bank,
                if sc.no_rsi_export {
                    "LOCKED (no_rsi_export=true)"
                } else {
                    "enabled"
                }
            );
            if !sc.allowed_roots.is_empty() {
                note.push_str(&format!(
                    "\n- Allowed roots: {}",
                    sc.allowed_roots.join(", ")
                ));
            }
            if !sc.denied_subpaths.is_empty() {
                note.push_str(&format!(
                    "\n- Denied subpaths: {}",
                    sc.denied_subpaths.join(", ")
                ));
            }
            sys_sections.push(note);
        }
        if read_only {
            sys_sections.push(
                "## Mode\nRead-only subagent: inspect, analyze, and report findings without mutating files."
                    .to_string(),
            );
        }
        sys_sections.push(
            "## Steering Protocol\nIf you receive a `[Steering from human]` or `[Steering from agent]` message mid-task, prioritize that new direction immediately.".to_string(),
        );

        vec![
            ChatMessage {
                role: "system".to_string(),
                content: sys_sections.join("\n\n"),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
            ChatMessage {
                role: "user".to_string(),
                content: prompt.to_string(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        ]
    };

    let scope_name = ctx.active_scope.as_ref().map(|s| s.name.clone());
    let opts = BasaltRequestOptions {
        scope: scope_name.clone(),
        session_header: Some(format!("sub_{id}")),
        temperature: None,
        kiln_priority: Some("background".to_string()),
        kiln_tir_policy: read_only.then(|| "readonly".to_string()),
        ..BasaltRequestOptions::default()
    };

    let steps = max_steps.clamp(1, 50);
    let total_steps_cap = step_offset.saturating_add(steps);
    let mut total_tir_hops = prior_tir_hops;
    let mut total_tool_calls = prior_tool_calls;
    let mut final_content = String::new();
    let mut last_verify_passed = false;
    let mut empty_retries = EmptyRetryTracker::default();
    let mut pending_empty_retry: Option<EmptyRetryDirective> = None;
    let mut pending_resource_meter: Option<String> = None;
    let mut overflow_compacted_this_step = false;
    let mut full_window_compacted = false;
    let mut transient_retries_this_step = 0u32;
    const SUBAGENT_MAX_TRANSIENT_RETRIES: u32 = 2;
    let mut checkpoint_taken = false;
    let mut sub_loop_guard = ToolLoopGuard::default();
    let mut pending_repeat_note: Option<String> = None;
    // True once the subagent gives a reply with no tool call. Until then `final_content` only
    // holds the description of its latest step.
    let mut answered = false;
    let step_timeout_secs = execution_timeout_secs.clamp(15, 1800);
    let hard_wall_secs = step_timeout_secs.saturating_mul(3).clamp(900, 3600);
    let worker_started_at = tokio::time::Instant::now();
    let hard_wall_deadline = worker_started_at + Duration::from_secs(hard_wall_secs);

    SubagentManager::sync_messages(&entries, &sessions, id, &messages, None);

    let mut step_idx = 0usize;
    while step_idx < steps {
        // Per-step inactivity deadline (reset on every completed step) bounded by the hard wall cap
        // so actively-progressing coding subagents aren't assassinated mid-build at 300s.
        let now_inst = tokio::time::Instant::now();
        if now_inst >= hard_wall_deadline {
            let partial = if final_content.trim().is_empty() {
                format!(
                    "Subagent reached overall wall-clock limit ({hard_wall_secs}s) after {step_idx} steps."
                )
            } else {
                scrub_with_rwlock(&ctx.redactor, &final_content)
            };
            return (
                "timeout".to_string(),
                total_tir_hops,
                total_tool_calls,
                partial,
                messages,
            );
        }
        let deadline = std::cmp::min(
            now_inst + Duration::from_secs(step_timeout_secs),
            hard_wall_deadline,
        );

        // Wait while paused; exit cleanly on graceful stop.
        loop {
            let ctrl = *control_rx.borrow();
            match ctrl {
                SubagentControl::Run => break,
                SubagentControl::Pause => {
                    let wait_res = tokio::time::timeout_at(deadline, control_rx.changed()).await;
                    if wait_res.is_err() || matches!(wait_res, Ok(Err(_))) {
                        let partial = if final_content.trim().is_empty() {
                            "Subagent timed out while paused.".to_string()
                        } else {
                            scrub_with_rwlock(&ctx.redactor, &final_content)
                        };
                        return (
                            "timeout".to_string(),
                            total_tir_hops,
                            total_tool_calls,
                            partial,
                            messages,
                        );
                    }
                }
                SubagentControl::StopGracefully => {
                    let summary = if final_content.trim().is_empty() {
                        format!(
                            "Stopped gracefully after {step_idx} step(s) ({total_tir_hops} TIR hops, {total_tool_calls} tool calls)."
                        )
                    } else {
                        scrub_with_rwlock(&ctx.redactor, &final_content)
                    };
                    return (
                        "stopped".to_string(),
                        total_tir_hops,
                        total_tool_calls,
                        summary,
                        messages,
                    );
                }
            }
        }

        // Drain any queued steering messages before starting the step.
        while let Ok(smsg) = steer_rx.try_recv() {
            let scrubbed = scrub_with_rwlock(&ctx.redactor, &smsg.text);
            messages.push(ChatMessage {
                role: "user".to_string(),
                content: format!("[Steering from {}]: {}", smsg.sender, scrubbed),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            });
        }

        let current_step = step_offset.saturating_add(step_idx + 1);
        SubagentManager::record_progress(
            &entries,
            parent_tx.as_ref(),
            id,
            ProgressUpdate {
                kind: "step",
                label: format!("Step {current_step}/{total_steps_cap} · thinking…"),
                detail: String::new(),
                ok: None,
                step: Some(current_step),
                tir_hops: Some(total_tir_hops),
                tool_calls: Some(total_tool_calls),
                status_override: Some("running"),
            },
        );

        let local_ctx = ctx.basalt.cached_status().map(|(_, s)| s.ctx as usize);
        let sub_ctx =
            sub_profile.resolve_context_window(local_ctx, ctx.config.proprioception.context_window);
        let sub_compact_threshold = effective_compact_threshold(sub_ctx);
        if estimate_messages_tokens(&messages).saturating_add(sub_tool_schema_tokens)
            > sub_compact_threshold
        {
            let sub_target =
                effective_compact_target(sub_compact_threshold, sub_tool_schema_tokens);
            let keep_tail = if messages.len() > 8 { 4 } else { 6 };
            let _ = compact_intra_turn_messages(&mut messages, keep_tail);
            if estimate_messages_tokens(&messages) > sub_target {
                let _ = compact_keeping_task(&mut messages, sub_target);
            }
        }

        let base_len = messages.len();
        let active_empty_retry = pending_empty_retry.take();
        if let Some(ref retry) = active_empty_retry {
            messages.push(ChatMessage {
                role: "user".to_string(),
                content: retry.nudge.clone(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            });
        }
        if let Some(note) = pending_repeat_note.take() {
            messages.push(ChatMessage {
                role: "user".to_string(),
                content: harness_note(&note),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            });
        }
        if let Some(meter) = pending_resource_meter.take() {
            // Transient only: pushed after `base_len` and truncated after the step so
            // it never mutates persisted tool messages or busts KV prefix caching.
            messages.push(ChatMessage {
                role: "user".to_string(),
                content: harness_note(&meter),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            });
        }

        // Live event forwarder for inner TIR hops & content/reasoning deltas!
        let (sub_tx, mut sub_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let entries_fwd = Arc::clone(&entries);
        let parent_tx_fwd = parent_tx.clone();
        let id_fwd = id.to_string();
        let redactor_fwd = Arc::clone(&ctx.redactor);
        let mut live_tir_hops = total_tir_hops;
        let fwd_handle = tokio::spawn(async move {
            while let Some(ev) = sub_rx.recv().await {
                match ev {
                    StreamEvent::TirHop {
                        tool,
                        summary,
                        ok,
                        latency_ms,
                        ..
                    } => {
                        live_tir_hops += 1;
                        let clean_sum = scrub_with_rwlock(&redactor_fwd, &summary);
                        SubagentManager::record_progress(
                            &entries_fwd,
                            parent_tx_fwd.as_ref(),
                            &id_fwd,
                            ProgressUpdate {
                                kind: "tir_hop",
                                label: format!("TIR {tool} ({:.0}ms)", latency_ms),
                                detail: clean_sum,
                                ok: Some(ok),
                                step: None,
                                tir_hops: Some(live_tir_hops),
                                tool_calls: None,
                                status_override: None,
                            },
                        );
                    }
                    StreamEvent::ContentDelta { text } => {
                        let clean = scrub_with_rwlock(&redactor_fwd, &text);
                        SubagentManager::emit_delta(&entries_fwd, &id_fwd, "content", clean);
                    }
                    StreamEvent::ReasoningDelta { text } => {
                        let clean = scrub_with_rwlock(&redactor_fwd, &text);
                        SubagentManager::emit_delta(&entries_fwd, &id_fwd, "reasoning", clean);
                    }
                    StreamEvent::ToolCallProgress { tool, bytes, .. } => {
                        SubagentManager::record_progress(
                            &entries_fwd,
                            parent_tx_fwd.as_ref(),
                            &id_fwd,
                            ProgressUpdate {
                                kind: "tool",
                                label: format!("Preparing {tool} ({bytes} B)"),
                                detail: String::new(),
                                ok: None,
                                step: None,
                                tir_hops: None,
                                tool_calls: None,
                                status_override: None,
                            },
                        );
                    }
                    _ => {}
                }
            }
        });

        let seen_interrupt = *interrupt_rx.borrow();
        // Keep the subagent tool schema array invariant across steps to preserve KV
        // prefix caching; repeated/blocked calls are intercepted by `check_call`.
        let active_sub_tools: &[Value] = &sub_tools;
        let step_thinking = active_empty_retry
            .as_ref()
            .and_then(|d| d.thinking_override)
            .unwrap_or(ctx.active_thinking);
        let mut step_opts = opts.clone();
        if let Some(ref retry) = active_empty_retry {
            if let Some(t) = retry.temperature_override {
                step_opts.temperature = Some(t);
            }
            if retry.disable_tir {
                step_opts.disable_tir = true;
            }
        }
        let strip_prior_reasoning = active_empty_retry
            .as_ref()
            .is_some_and(|d| d.strip_prior_reasoning);
        let stripped_buf: Option<Vec<ChatMessage>> = if strip_prior_reasoning {
            let mut cloned = messages.clone();
            for msg in cloned.iter_mut() {
                msg.reasoning_content = None;
            }
            Some(cloned)
        } else {
            None
        };
        let step_messages: &[ChatMessage] = stripped_buf.as_deref().unwrap_or(&messages);
        let sub_profile = ctx.basalt.model_profile(&ctx.active_model);
        if let Err(e) = crate::scopes::enforce_scope_model_locality(
            ctx.active_scope.as_ref(),
            &ctx.active_model,
            &ctx.config.base_url,
            &sub_profile,
        ) {
            drop(sub_tx);
            let _ = fwd_handle.await;
            let err_msg = scrub_with_rwlock(&ctx.redactor, &e.to_string());
            return (
                "error".to_string(),
                total_tir_hops,
                total_tool_calls,
                err_msg,
                messages,
            );
        }
        let stream_fut = ctx.basalt.stream_chat_with_options(
            &ctx.active_model,
            step_thinking,
            step_messages,
            active_sub_tools,
            &step_opts,
            sub_tx,
        );

        enum StreamOutcome {
            Completed(Box<Result<TurnCompletion>>),
            InterruptedForSteer,
            StoppedGracefully,
            TimedOut,
        }

        let outcome = tokio::select! {
            res = tokio::time::timeout_at(deadline, stream_fut) => {
                match res {
                    Ok(r) => StreamOutcome::Completed(Box::new(r)),
                    Err(_) => StreamOutcome::TimedOut,
                }
            }
            _ = async {
                loop {
                    if *interrupt_rx.borrow() != seen_interrupt {
                        break;
                    }
                    if interrupt_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            } => StreamOutcome::InterruptedForSteer,
            _ = async {
                loop {
                    if *control_rx.borrow() == SubagentControl::StopGracefully {
                        break;
                    }
                    if control_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            } => StreamOutcome::StoppedGracefully,
        };
        let _ = fwd_handle.await;

        let comp = match outcome {
            StreamOutcome::Completed(res) => match *res {
                Ok(c) => {
                    overflow_compacted_this_step = false;
                    transient_retries_this_step = 0;
                    c
                }
                Err(e) => {
                    messages.truncate(base_len);
                    if is_context_overflow_error(&e) && !overflow_compacted_this_step {
                        overflow_compacted_this_step = true;
                        let overflow_target = overflow_compact_target(
                            sub_compact_threshold,
                            sub_tool_schema_tokens,
                            estimate_messages_tokens(&messages),
                        );
                        let saved = compact_keeping_task(&mut messages, overflow_target);
                        if saved > 0 {
                            continue;
                        }
                    }
                    if is_retryable_transient_error(&e)
                        && transient_retries_this_step < SUBAGENT_MAX_TRANSIENT_RETRIES
                    {
                        transient_retries_this_step += 1;
                        let delay_ms = if cfg!(test) {
                            50
                        } else {
                            1500 * (transient_retries_this_step as u64)
                        };
                        SubagentManager::record_progress(
                        &entries,
                        parent_tx.as_ref(),
                        id,
                        ProgressUpdate {
                            kind: "retry",
                            label: format!(
                                "Transient LLM error, retrying ({transient_retries_this_step}/{SUBAGENT_MAX_TRANSIENT_RETRIES})"
                            ),
                            detail: scrub_with_rwlock(&ctx.redactor, &e.to_string())
                                .chars()
                                .take(200)
                                .collect(),
                            ok: None,
                            step: Some(current_step),
                            tir_hops: Some(total_tir_hops),
                            tool_calls: Some(total_tool_calls),
                            status_override: Some("running"),
                        },
                    );
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    let err_msg =
                        scrub_with_rwlock(&ctx.redactor, &format!("subagent request failed: {e}"));
                    return (
                        "error".to_string(),
                        total_tir_hops,
                        total_tool_calls,
                        err_msg,
                        messages,
                    );
                }
            },
            StreamOutcome::InterruptedForSteer => {
                messages.truncate(base_len);
                SubagentManager::record_progress(
                    &entries,
                    parent_tx.as_ref(),
                    id,
                    ProgressUpdate {
                        kind: "steer",
                        label: "Redirecting immediately on steering input".to_string(),
                        detail: String::new(),
                        ok: Some(true),
                        step: Some(current_step),
                        tir_hops: Some(total_tir_hops),
                        tool_calls: Some(total_tool_calls),
                        status_override: Some("running"),
                    },
                );
                // Re-run this step with the new steering directive!
                continue;
            }
            StreamOutcome::StoppedGracefully => {
                messages.truncate(base_len);
                let summary = if final_content.trim().is_empty() {
                    format!(
                        "Stopped gracefully at step {current_step}/{total_steps_cap} ({total_tir_hops} TIR hops, {total_tool_calls} tool calls)."
                    )
                } else {
                    scrub_with_rwlock(&ctx.redactor, &final_content)
                };
                return (
                    "stopped".to_string(),
                    total_tir_hops,
                    total_tool_calls,
                    summary,
                    messages,
                );
            }
            StreamOutcome::TimedOut => {
                messages.truncate(base_len);
                let partial = if final_content.trim().is_empty() {
                    format!(
                        "Subagent timed out after {execution_timeout_secs}s at step {current_step}/{total_steps_cap}."
                    )
                } else {
                    scrub_with_rwlock(&ctx.redactor, &final_content)
                };
                return (
                    "timeout".to_string(),
                    total_tir_hops,
                    total_tool_calls,
                    partial,
                    messages,
                );
            }
        };

        messages.truncate(base_len);
        total_tir_hops += comp.tir_hops.len();

        let empty_reply = comp.tool_calls.is_empty() && comp.content.trim().is_empty();
        if empty_reply {
            // Cut off by a full context window: asking again cannot help until there is room.
            let saved = if full_window_compacted {
                0
            } else {
                full_window_message_budget(
                    comp.prompt_tokens as usize,
                    comp.completion_tokens as usize,
                    sub_ctx,
                    sub_compact_threshold,
                    estimate_messages_tokens(&messages),
                )
                .map_or(0, |budget| compact_keeping_task(&mut messages, budget))
            };
            if saved > 0 {
                full_window_compacted = true;
                SubagentManager::record_progress(
                    &entries,
                    parent_tx.as_ref(),
                    id,
                    ProgressUpdate {
                        kind: "retry",
                        label: format!(
                            "Context window full, compacted ~{} tokens and retrying",
                            saved / 4
                        ),
                        detail: format!(
                            "prompt {} + completion {} of {sub_ctx} tokens",
                            comp.prompt_tokens, comp.completion_tokens
                        ),
                        ok: None,
                        step: Some(current_step),
                        tir_hops: Some(total_tir_hops),
                        tool_calls: Some(total_tool_calls),
                        status_override: Some("running"),
                    },
                );
                continue;
            }
            let had_reasoning = !comp.reasoning.trim().is_empty();
            let after_tool_result = messages.last().is_some_and(|m| m.role == "tool");
            let sub_profile = ctx.basalt.model_profile(&ctx.active_model);
            if let Some(directive) =
                empty_retries.next_directive(crate::history::EmptyRetryContext {
                    has_more_rounds: step_idx + 1 < steps,
                    had_reasoning,
                    after_tool_result,
                    active_model: &ctx.active_model,
                    base_thinking: ctx.active_thinking,
                    base_temp: opts.temperature,
                    is_tir: sub_profile.is_tir,
                })
            {
                pending_empty_retry = Some(directive);
                step_idx += 1;
                continue;
            }
        } else {
            empty_retries.reset_consecutive();
            full_window_compacted = false;
        }
        // Same rule as the main turn loop: a repeated step is a stall, not a result.
        let planned = planned_calls(&comp.tool_calls);
        if sub_loop_guard.repeats_a_step(&comp.content, &planned) {
            let nudge = if step_idx + 1 < steps {
                sub_loop_guard.next_repeat_nudge(!planned.is_empty())
            } else {
                None
            };
            if nudge.is_some() {
                pending_repeat_note = nudge;
                step_idx += 1;
                continue;
            }
            if planned.is_empty() {
                break;
            }
        }
        if !comp.content.trim().is_empty() {
            final_content = comp.content.clone();
        }
        messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: comp.content.clone(),
            reasoning_content: if comp.reasoning.is_empty() {
                None
            } else {
                Some(comp.reasoning.clone())
            },
            tool_call_id: None,
            name: None,
            tool_calls: if comp.tool_calls.is_empty() {
                None
            } else {
                Some(tool_adapt::tool_calls_to_openai_value(&comp.tool_calls))
            },
            images: None,
            tir_hops: if comp.tir_hops.is_empty() {
                None
            } else {
                Some(comp.tir_hops.clone())
            },
        });

        let preview_summary = scrub_with_rwlock(&ctx.redactor, &final_content);
        if !comp.tool_calls.is_empty() {
            SubagentManager::sync_messages(
                &entries,
                &sessions,
                id,
                &messages,
                Some(&preview_summary),
            );
        }

        if comp.tool_calls.is_empty() {
            // If steering arrived right as we finished, keep going for another step!
            if let Ok(smsg) = steer_rx.try_recv() {
                SubagentManager::sync_messages(
                    &entries,
                    &sessions,
                    id,
                    &messages,
                    Some(&preview_summary),
                );
                let scrubbed = scrub_with_rwlock(&ctx.redactor, &smsg.text);
                messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: format!("[Steering from {}]: {}", smsg.sender, scrubbed),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                });
                step_idx += 1;
                continue;
            }
            answered = !comp.content.trim().is_empty();
            break;
        }

        // Pre-validate and plan ordered waves so read-only subagent batches execute
        // concurrently up to `max_parallel_tool_calls`, while mutating calls stay serial
        // and results are committed strictly in original call order.
        struct SubCallPrep {
            orig_id: String,
            orig_name: String,
            tc: ToolCall,
            allowed: bool,
            call_label: String,
            loop_blocked_msg: Option<String>,
        }
        let mut prepped: Vec<SubCallPrep> = Vec::with_capacity(comp.tool_calls.len());
        let mut sub_descs: Vec<BatchCallDescriptor> = Vec::with_capacity(comp.tool_calls.len());
        let _ = sub_loop_guard.note_assistant_preamble(&comp.content);
        let finish_reason = comp.finish_reason.clone();
        for (idx, raw_tc) in comp.tool_calls.into_iter().enumerate() {
            let orig_id = raw_tc.id.clone();
            let orig_name = raw_tc.name.clone();
            let tc = tool_adapt::normalize_tool_call(&raw_tc);
            let allowed = subagent_may_call(&sub_tools, &tc.name);
            let trimmed_args = tc.arguments.trim();
            let parsed_result = if trimmed_args.is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str::<Value>(trimmed_args)
            };
            let (parsed_sub_args, loop_blocked_msg) = match parsed_result {
                Ok(args) if args.is_object() => {
                    let plugin_read_only = {
                        let reg = ctx.plugins.lock().await;
                        crate::runtime::resolve_plugin_call_target(&reg, &tc.name, &args)
                            .map(|t| t.read_only)
                    };
                    let blocked = sub_loop_guard.check_call(&tc.name, &args, plugin_read_only);
                    (args, blocked)
                }
                _ => {
                    sub_loop_guard.record_malformed_call(&tc.name);
                    let fr = finish_reason.as_deref().unwrap_or("unknown");
                    (
                        json!({}),
                        Some(format!(
                            "Error: malformed or truncated JSON arguments for tool '{}' (finish_reason={fr}). Retry with valid JSON or split large edits into smaller calls.",
                            tc.name
                        )),
                    )
                }
            };
            let arg_hint = parsed_sub_args
                .get("path")
                .or_else(|| parsed_sub_args.get("pattern"))
                .or_else(|| parsed_sub_args.get("command"))
                .or_else(|| parsed_sub_args.get("query"))
                .or_else(|| parsed_sub_args.get("url"))
                .or_else(|| parsed_sub_args.get("name"))
                .and_then(|x| x.as_str())
                .map(|s| s.chars().take(72).collect::<String>())
                .unwrap_or_default();
            let call_label = if arg_hint.is_empty() {
                tc.name.clone()
            } else {
                format!("{} {}", tc.name, arg_hint)
            };
            let plugin_target = {
                let reg = ctx.plugins.lock().await;
                crate::runtime::resolve_plugin_call_target(&reg, &tc.name, &parsed_sub_args)
            };
            sub_descs.push(parallel_tools::describe_batch_call(
                idx,
                &ctx.config.cwd,
                &tc.name,
                &parsed_sub_args,
                plugin_target.as_ref(),
                loop_blocked_msg.is_some() || !allowed,
            ));
            prepped.push(SubCallPrep {
                orig_id,
                orig_name,
                tc,
                allowed,
                call_label,
                loop_blocked_msg,
            });
        }

        let sub_waves = parallel_tools::plan_tool_batch_waves(&sub_descs);
        let sub_sem = Arc::new(tokio::sync::Semaphore::new(
            ctx.config.max_parallel_tool_calls.max(1),
        ));
        let mut sub_outputs: Vec<Option<(bool, String)>> = vec![None; prepped.len()];

        for wave in sub_waves {
            match wave {
                ToolBatchWave::Serial(idx) => {
                    let item = &prepped[idx];
                    if item.allowed
                        && !checkpoint_taken
                        && matches!(
                            item.tc.name.as_str(),
                            "write_file" | "edit_file" | "apply_verified_diff"
                        )
                    {
                        if let Some(ref cp) = ctx.checkpoints {
                            if enforce_scope_path_for_def(ctx.path_rules.as_ref(), cp.repo_dir())
                                .is_ok()
                            {
                                let cp_clone = cp.clone();
                                let psid = ctx.parent_session_id.clone();
                                let turn_id = format!("sub-{id}-{}", Utc::now().timestamp());
                                let label =
                                    format!("before subagent {role} ({id}) {}", item.tc.name);
                                if let Ok(Ok(Some(info))) = tokio::task::spawn_blocking(move || {
                                    cp_clone.create_checkpoint(&psid, &turn_id, &label)
                                })
                                .await
                                {
                                    checkpoint_taken = true;
                                    if let Some(ref ptx) = parent_tx {
                                        let _ = ptx.send(StreamEvent::CheckpointCreated {
                                            session_id: info.session_id,
                                            turn_id: info.turn_id,
                                            tree_hash: info.tree_hash,
                                            label: info.label,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    total_tool_calls += 1;
                    SubagentManager::record_progress(
                        &entries,
                        parent_tx.as_ref(),
                        id,
                        ProgressUpdate {
                            kind: "tool",
                            label: item.call_label.clone(),
                            detail: String::new(),
                            ok: None,
                            step: Some(current_step),
                            tir_hops: Some(total_tir_hops),
                            tool_calls: Some(total_tool_calls),
                            status_override: None,
                        },
                    );
                    let out = if let Some(ref block_msg) = item.loop_blocked_msg {
                        (false, block_msg.clone())
                    } else if !item.allowed {
                        (
                            false,
                            format!(
                                "DENIED: tool '{}' is not permitted in this subagent.",
                                item.tc.name
                            ),
                        )
                    } else {
                        match tokio::time::timeout_at(
                            deadline,
                            execute_subagent_tool(
                                &ctx,
                                &item.tc,
                                scope_name.as_deref(),
                                &mut last_verify_passed,
                            ),
                        )
                        .await
                        {
                            Ok(out) => out,
                            Err(_) => (
                                false,
                                format!(
                                    "error: subagent tool '{}' timed out at step deadline",
                                    item.tc.name
                                ),
                            ),
                        }
                    };
                    sub_outputs[idx] = Some(out);
                }
                // A plugin lane is already split per server by the planner, so running its members
                // concurrently here can never reorder one server's calls relative to each other.
                ToolBatchWave::PluginLane(indices) | ToolBatchWave::Parallel(indices) => {
                    for &idx in &indices {
                        total_tool_calls += 1;
                        SubagentManager::record_progress(
                            &entries,
                            parent_tx.as_ref(),
                            id,
                            ProgressUpdate {
                                kind: "tool",
                                label: prepped[idx].call_label.clone(),
                                detail: String::new(),
                                ok: None,
                                step: Some(current_step),
                                tir_hops: Some(total_tir_hops),
                                tool_calls: Some(total_tool_calls),
                                status_override: None,
                            },
                        );
                    }
                    let wave_verify = last_verify_passed;
                    let futs = indices.iter().map(|&idx| {
                        let sem_c = Arc::clone(&sub_sem);
                        let item = &prepped[idx];
                        let ctx_ref = &ctx;
                        let scope_ref = scope_name.as_deref();
                        async move {
                            let _permit = sem_c.acquire_owned().await;
                            let out = if let Some(ref block_msg) = item.loop_blocked_msg {
                                (false, block_msg.clone())
                            } else if !item.allowed {
                                (
                                    false,
                                    format!(
                                        "DENIED: tool '{}' is not permitted in this subagent.",
                                        item.tc.name
                                    ),
                                )
                            } else {
                                let mut local_verify = wave_verify;
                                match tokio::time::timeout_at(
                                    deadline,
                                    execute_subagent_tool(
                                        ctx_ref,
                                        &item.tc,
                                        scope_ref,
                                        &mut local_verify,
                                    ),
                                )
                                .await
                                {
                                    Ok(out) => out,
                                    Err(_) => (
                                        false,
                                        format!(
                                            "error: subagent tool '{}' timed out at step deadline",
                                            item.tc.name
                                        ),
                                    ),
                                }
                            };
                            (idx, out)
                        }
                    });
                    for (idx, out) in futures_util::future::join_all(futs).await {
                        sub_outputs[idx] = Some(out);
                    }
                }
            }
        }

        for (item, maybe_out) in prepped.into_iter().zip(sub_outputs) {
            let (tool_ok, mut tool_out) = maybe_out
                .unwrap_or_else(|| (false, "error: subagent tool produced no output".to_string()));
            if !tool_out.starts_with("[HARNESS LOOP GUARD:") {
                let args =
                    serde_json::from_str(item.tc.arguments.trim()).unwrap_or_else(|_| json!({}));
                sub_loop_guard.note_result(&item.tc.name, &args, tool_ok, &tool_out);
                if !crate::runtime::turn_loop::is_failed_check(&item.tc, tool_ok) {
                    if let Some(err_warn) =
                        sub_loop_guard.record_after_exec(&item.tc.name, tool_ok, &tool_out)
                    {
                        tool_out.push_str(&err_warn);
                    }
                }
            }
            let scrubbed = scrub_with_rwlock(&ctx.redactor, &tool_out);
            let mut compact = offload_large_tool_output(
                &ctx.data_dir,
                &ctx.parent_session_id,
                &item.tc.name,
                &scrubbed,
            );
            let images = if tool_ok && item.tc.name == "view_image" {
                attach_viewed_picture(&mut compact).await
            } else {
                None
            };
            SubagentManager::record_progress(
                &entries,
                parent_tx.as_ref(),
                id,
                ProgressUpdate {
                    kind: "tool_done",
                    label: format!("{} {}", if tool_ok { "✓" } else { "✗" }, item.call_label),
                    detail: scrubbed.chars().take(500).collect(),
                    ok: Some(tool_ok),
                    step: Some(current_step),
                    tir_hops: Some(total_tir_hops),
                    tool_calls: Some(total_tool_calls),
                    status_override: None,
                },
            );
            messages.push(ChatMessage {
                role: "tool".to_string(),
                content: compact,
                reasoning_content: None,
                tool_call_id: Some(item.orig_id),
                name: Some(item.orig_name),
                tool_calls: None,
                images,
                tir_hops: None,
            });
        }
        fold_earlier_in_turn_images(&mut messages);

        if ctx.config.resource_meter_enabled && messages.last().is_some_and(|m| m.role == "tool") {
            let est_ctx = estimate_messages_tokens(&messages);
            pending_resource_meter =
                Some(crate::runtime::turn_loop::format_subagent_resource_meter(
                    current_step,
                    total_steps_cap,
                    worker_started_at.elapsed(),
                    hard_wall_secs,
                    est_ctx,
                ));
        }

        SubagentManager::sync_messages(&entries, &sessions, id, &messages, None);
        if sub_loop_guard.should_force_wrap_up() {
            break;
        }
        step_idx += 1;
    }

    // Guaranteed text-only wrap-up if the subagent ran out of steps or got stuck before giving
    // an answer, instead of returning nothing or "Checking X now" as its result.
    if !answered && tokio::time::Instant::now() < hard_wall_deadline {
        messages.push(ChatMessage {
            role: "user".to_string(),
            content: format!(
                "[Harness note: this subagent was stopped before it finished ({total_steps_cap}-step limit, or stuck repeating a step). Do not call more tools; immediately output your complete structured findings/summary based on everything you gathered so far, and say what is not done.]"
            ),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        });
        let mut wrap_opts = opts.clone();
        wrap_opts.max_tokens_override = Some(
            wrap_opts
                .max_tokens_override
                .map(|m| m.min(3072))
                .unwrap_or(3072),
        );
        let wrap_thinking = match ctx.active_thinking {
            ThinkingLevel::Off => ThinkingLevel::Off,
            ThinkingLevel::Low
            | ThinkingLevel::Medium
            | ThinkingLevel::High
            | ThinkingLevel::Max => ThinkingLevel::Low,
        };
        let (wrap_tx, _wrap_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        if let Ok(Ok(wrap)) = tokio::time::timeout_at(
            hard_wall_deadline,
            ctx.basalt.stream_chat_with_options(
                &ctx.active_model,
                wrap_thinking,
                &messages,
                &[],
                &wrap_opts,
                wrap_tx,
            ),
        )
        .await
        {
            if !wrap.content.trim().is_empty() {
                answered = true;
                final_content = wrap.content.clone();
                messages.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: wrap.content,
                    reasoning_content: if wrap.reasoning.is_empty() {
                        None
                    } else {
                        Some(wrap.reasoning)
                    },
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                });
                SubagentManager::sync_messages(&entries, &sessions, id, &messages, None);
            }
        }
    }

    let summary = if final_content.trim().is_empty() {
        "Subagent finished without a text summary.".to_string()
    } else if answered {
        scrub_with_rwlock(&ctx.redactor, &final_content)
    } else {
        format!(
            "Subagent stopped before finishing and gave no result. Its last step was: {}",
            scrub_with_rwlock(&ctx.redactor, &final_content)
        )
    };
    (
        "done".to_string(),
        total_tir_hops,
        total_tool_calls,
        summary,
        messages,
    )
}
