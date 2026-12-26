//! Subagent lifecycle tool handlers.

use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use modesty_effects::EffectOutcome;

use crate::config::ThinkingLevel;
use crate::events::StreamEvent;
use crate::runtime::SubagentCtxSpec;
use crate::scopes::ScopeDefinition;
use crate::subagents::{
    subagent_is_active_status, subagent_is_read_only, SteerOrResumeReq, SubagentInfo,
    SubagentSpawnSpec, SUBAGENT_DEFAULT_EXEC_TIMEOUT_SECS,
};

use super::helpers::{
    arg_action, arg_bool, arg_bool_opt, arg_clean, arg_clean_string, arg_clean_vec,
    arg_first_trimmed, arg_opt_str, arg_str_vec, arg_trimmed, arg_u64, arg_u64_or, err_out,
    map_result, ok_out, status_out,
};
use super::ModestyRuntime;

/// Context for dispatching a `subagent` tool call from the parent turn loop.
pub(crate) struct SubagentCallContext<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) active_scope: Option<ScopeDefinition>,
    pub(crate) active_model: &'a str,
    pub(crate) active_thinking: ThinkingLevel,
    pub(crate) parent_tools: &'a [Value],
    pub(crate) tx: &'a UnboundedSender<StreamEvent>,
}

/// Shared context for a single `subagent` tool invocation.
struct SubagentCall<'a> {
    rt: &'a ModestyRuntime,
    session_id: &'a str,
    scope: Option<ScopeDefinition>,
    model: &'a str,
    thinking: ThinkingLevel,
    parent_tools: &'a [Value],
    tx: &'a UnboundedSender<StreamEvent>,
}

impl ModestyRuntime {
    pub(crate) async fn execute_subagent_tool_call(
        &self,
        args: &Value,
        ctx: SubagentCallContext<'_>,
    ) -> EffectOutcome {
        let call = SubagentCall {
            rt: self,
            session_id: ctx.session_id,
            scope: ctx.active_scope,
            model: ctx.active_model,
            thinking: ctx.active_thinking,
            parent_tools: ctx.parent_tools,
            tx: ctx.tx,
        };
        let action = arg_action(args);
        match action.as_str() {
            "spawn" => call.spawn(args).await,
            "wait" => call.wait(args).await,
            "list" => call.list().await,
            "inspect" => call.inspect(args).await,
            "steer" | "message" | "send" => call.steer(args).await,
            "pause" | "resume" | "stop" => call.control(args, &action).await,
            "kill" => call.kill(args).await,
            _ => err_out(
                "subagent action must be one of: spawn, wait, list, inspect, steer, pause, resume, stop, kill.",
            ),
        }
    }
}

impl SubagentCall<'_> {
    fn ctx_spec(
        &self,
        model_override: Option<String>,
        thinking_override: Option<ThinkingLevel>,
        allowed_tools: Option<Vec<String>>,
        cwd_override: Option<String>,
    ) -> SubagentCtxSpec<'_> {
        SubagentCtxSpec {
            parent_session_id: self.session_id,
            scope_override: self.scope.clone(),
            model_override: Some(model_override.unwrap_or_else(|| self.model.to_string())),
            thinking_override: Some(thinking_override.unwrap_or(self.thinking)),
            allowed_tools,
            cwd_override,
            parent_tools: Some(self.parent_tools),
        }
    }

    async fn spawn(&self, args: &Value) -> EffectOutcome {
        let raw_prompt = arg_trimmed(args, "prompt").to_string();
        if raw_prompt.is_empty() {
            return err_out("subagent spawn requires a non-empty prompt.");
        }
        let prompt = match arg_clean(args, "context") {
            Some(c) => format!("{raw_prompt}\n\n## Context from Parent\n{c}"),
            None => raw_prompt,
        };
        let role = arg_clean(args, "role").unwrap_or("specialist").to_string();
        let persona = arg_clean(args, "persona").unwrap_or(&role).to_string();
        let explicit_ro = arg_bool_opt(args, "read_only");
        let read_only = subagent_is_read_only(explicit_ro, &role, &persona);
        let should_wait = arg_bool(args, "wait", true);
        let max_steps = arg_u64_or(args, "max_steps", 50) as usize;
        let timeout_secs = arg_u64_or(args, "timeout_secs", 300);
        let model_override = arg_clean_string(args, "model");
        let thinking_override =
            arg_opt_str(args, "thinking_level").and_then(ThinkingLevel::parse_str);
        let allowed_tools = arg_clean_vec(args, "tools");
        let cwd_override = arg_clean_string(args, "cwd");

        let ctx = match self
            .rt
            .build_subagent_worker_ctx(self.ctx_spec(
                model_override,
                thinking_override,
                allowed_tools,
                cwd_override,
            ))
            .await
        {
            Ok(c) => c,
            Err(e) => return err_out(format!("subagent spawn denied: {e}")),
        };

        let exec_timeout = timeout_secs.max(SUBAGENT_DEFAULT_EXEC_TIMEOUT_SECS);
        match self
            .rt
            .subagents
            .spawn(SubagentSpawnSpec {
                current_depth: 0,
                role,
                persona,
                prompt,
                read_only,
                max_steps,
                execution_timeout_secs: exec_timeout,
                ctx,
                parent_tx: Some(self.tx.clone()),
            })
            .await
        {
            Ok((info, mut watch_rx)) => {
                if !should_wait {
                    return ok_out(format!(
                        "Spawned subagent {} (role={}, persona={}, model={}, read_only={}, max_steps={}). Use subagent(action=\"wait\", ids=[\"{}\"]) to collect, or action=\"inspect\" / \"steer\" to track and redirect.",
                        info.id, info.role, info.persona, info.model, info.read_only, info.max_steps, info.id
                    ));
                }
                match wait_for_subagent(&mut watch_rx, timeout_secs).await {
                    Some(fin) => subagent_finished_outcome(self.rt, &fin),
                    None => status_out(
                        false,
                        "timeout",
                        format!(
                            "Subagent {} did not complete within {}s (still running in background). Call subagent(action=\"inspect\", id=\"{}\"), action=\"steer\", action=\"wait\", or action=\"kill\".",
                            info.id, timeout_secs, info.id
                        ),
                    ),
                }
            }
            Err(e) => err_out(e.to_string()),
        }
    }

    async fn wait(&self, args: &Value) -> EffectOutcome {
        let ids = arg_str_vec(args, "ids");
        let timeout_secs = arg_u64_or(args, "timeout_secs", 300);
        let items = self
            .rt
            .subagents
            .wait_scoped(Some(self.session_id), ids, timeout_secs)
            .await;
        if items.is_empty() {
            return ok_out("No matching subagents to wait for in this session.");
        }
        let all_clean = items
            .iter()
            .all(|fin| fin.status == "done" || fin.status == "stopped");
        let any_running = items
            .iter()
            .any(|fin| subagent_is_active_status(&fin.status));
        let output = self.rt.scrub(
            &items
                .iter()
                .map(|fin| {
                    let body = if fin.summary.trim().is_empty() {
                        format!("(last activity: {})", fin.last_activity)
                    } else {
                        fin.summary.clone()
                    };
                    format!(
                        "[subagent {} ({}) status={} step={}/{} tir_hops={} tools={} elapsed={}ms]\n{}",
                        fin.id,
                        fin.role,
                        fin.status,
                        fin.step,
                        fin.max_steps,
                        fin.tir_hops,
                        fin.tool_calls,
                        fin.elapsed_ms,
                        body
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
        let status = if all_clean {
            "ok"
        } else if any_running {
            "timeout"
        } else {
            "partial_error"
        };
        status_out(all_clean, status, output)
    }

    async fn list(&self) -> EffectOutcome {
        let items = self.rt.subagents.list_filtered(Some(self.session_id)).await;
        let output = if items.is_empty() {
            "No subagents in this session.".to_string()
        } else {
            items
                .iter()
                .map(|s| {
                    format!(
                        "- {} ({}/{}) status={} step={}/{} read_only={} tir_hops={} tools={} steers={} elapsed={}ms activity={}",
                        s.id,
                        s.role,
                        s.persona,
                        s.status,
                        s.step,
                        s.max_steps,
                        s.read_only,
                        s.tir_hops,
                        s.tool_calls,
                        s.steering_count,
                        s.elapsed_ms,
                        s.last_activity
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        ok_out(output)
    }

    async fn inspect(&self, args: &Value) -> EffectOutcome {
        let id = arg_trimmed(args, "id");
        if id.is_empty() {
            return err_out("subagent inspect requires id.");
        }
        let tail = arg_u64_or(args, "tail_events", 20) as usize;
        match self
            .rt
            .subagents
            .detail(id, Some(self.session_id), tail, false)
            .await
        {
            Ok(detail) => {
                let s = &detail.info;
                let mut lines = vec![
                    format!(
                        "[subagent {} ({}/{}) status={} model={} read_only={} step={}/{} tir_hops={} tools={} steers={} elapsed={}ms]",
                        s.id, s.role, s.persona, s.status, s.model, s.read_only, s.step, s.max_steps, s.tir_hops, s.tool_calls, s.steering_count, s.elapsed_ms
                    ),
                    format!("Prompt: {}", s.prompt_preview),
                    format!("Last activity: {}", s.last_activity),
                ];
                if !detail.events.is_empty() {
                    lines.push("Recent trace:".to_string());
                    for ev in &detail.events {
                        let detail_bit = if ev.detail.is_empty() {
                            String::new()
                        } else {
                            format!(" — {}", ev.detail.chars().take(120).collect::<String>())
                        };
                        lines.push(format!(
                            "  #{} [{} +{}ms] {}{}",
                            ev.seq, ev.kind, ev.elapsed_ms, ev.label, detail_bit
                        ));
                    }
                }
                if !s.summary.trim().is_empty() {
                    lines.push(format!("Summary:\n{}", s.summary));
                }
                ok_out(self.rt.scrub(&lines.join("\n")))
            }
            Err(e) => err_out(e.to_string()),
        }
    }

    async fn steer(&self, args: &Value) -> EffectOutcome {
        let id = arg_trimmed(args, "id");
        let message = arg_first_trimmed(args, &["message", "prompt"]);
        if id.is_empty() || message.is_empty() {
            return err_out("subagent steer requires both id and message.");
        }
        let interrupt = arg_bool(args, "interrupt", false);
        let should_wait = arg_bool(args, "wait", false);
        let extra_steps = arg_u64(args, "max_steps").map(|n| n as usize);
        let timeout_secs = arg_u64_or(args, "timeout_secs", 300);

        let resume_ctx = self
            .rt
            .build_subagent_worker_ctx(self.ctx_spec(
                Some(self.model.to_string()),
                Some(self.thinking),
                None,
                None,
            ))
            .await
            .ok();

        match self
            .rt
            .subagents
            .steer_or_resume(SteerOrResumeReq {
                id,
                session_filter: Some(self.session_id),
                sender: "agent",
                message,
                interrupt,
                extra_steps,
                resume_ctx,
                parent_tx: Some(self.tx.clone()),
            })
            .await
        {
            Ok((resumed, info, watch_rx_opt)) => {
                if should_wait {
                    if let Some(mut watch_rx) = watch_rx_opt {
                        return match wait_for_subagent(&mut watch_rx, timeout_secs).await {
                            Some(fin) => subagent_finished_outcome(self.rt, &fin),
                            None => status_out(
                                false,
                                "timeout",
                                format!(
                                    "Subagent {} did not complete within {}s after steering (still running in background). Call subagent(action=\"inspect\", id=\"{}\"), action=\"wait\", or action=\"kill\".",
                                    info.id, timeout_secs, info.id
                                ),
                            ),
                        };
                    }
                }
                let verb = if resumed {
                    "Resumed subagent with follow-up"
                } else if interrupt {
                    "Interrupted & steered active subagent"
                } else {
                    "Queued steering message for active subagent"
                };
                ok_out(format!(
                    "{verb} {} ({}, status={}, steers={}).",
                    info.id, info.role, info.status, info.steering_count
                ))
            }
            Err(e) => err_out(e.to_string()),
        }
    }

    async fn control(&self, args: &Value, action: &str) -> EffectOutcome {
        let id = arg_trimmed(args, "id");
        if id.is_empty() {
            return err_out(format!("subagent {action} requires id."));
        }
        let result = self
            .rt
            .subagents
            .control(id, Some(self.session_id), action, Some(self.tx))
            .await;
        map_result(result, |info| {
            format!(
                "Subagent {} ({}) -> {} (status={}).",
                info.id, info.role, action, info.status
            )
        })
    }

    async fn kill(&self, args: &Value) -> EffectOutcome {
        let kill_all = arg_bool(args, "all", false);
        if kill_all {
            let (killed, failed): (Vec<_>, Vec<_>) = self
                .rt
                .subagents
                .kill_all_for_session(self.session_id, Some(self.tx))
                .await
                .into_iter()
                .partition(Result::is_ok);
            let killed: Vec<_> = killed.into_iter().flatten().collect();
            let mut text = if killed.is_empty() && failed.is_empty() {
                "No active subagents to kill in this session.".to_string()
            } else {
                format!(
                    "Killed {} subagent(s): {}",
                    killed.len(),
                    killed
                        .iter()
                        .map(|k| format!("{} ({})", k.id, k.role))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            for error in failed.into_iter().filter_map(Result::err) {
                text.push_str(&format!("\nNot killed: {error}"));
            }
            return ok_out(text);
        }
        let id = arg_trimmed(args, "id");
        let result = self
            .rt
            .subagents
            .kill_scoped(id, Some(self.session_id), Some(self.tx))
            .await;
        map_result(result, |info| {
            format!("Killed subagent {} ({}).", info.id, info.role)
        })
    }
}

async fn wait_for_subagent(
    watch_rx: &mut tokio::sync::watch::Receiver<Option<SubagentInfo>>,
    timeout_secs: u64,
) -> Option<SubagentInfo> {
    let deadline = Duration::from_secs(timeout_secs.clamp(5, 1800));
    tokio::time::timeout(deadline, async {
        loop {
            if let Some(fin) = watch_rx.borrow().clone() {
                return Some(fin);
            }
            if watch_rx.changed().await.is_err() {
                return None;
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn subagent_finished_outcome(rt: &ModestyRuntime, fin: &SubagentInfo) -> EffectOutcome {
    status_out(
        fin.status == "done" || fin.status == "stopped",
        &fin.status,
        rt.scrub(&format!(
            "[subagent {} ({}) status={} step={}/{} tir_hops={} tools={} elapsed={}ms]\n{}",
            fin.id,
            fin.role,
            fin.status,
            fin.step,
            fin.max_steps,
            fin.tir_hops,
            fin.tool_calls,
            fin.elapsed_ms,
            fin.summary
        )),
    )
}
