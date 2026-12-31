use super::message::{assistant_message, system_message, user_message};
use super::round_loop::TurnRunner;
use crate::config::ThinkingLevel;
use crate::events::StreamEvent;
use crate::history::clean_generated_session_title;
use crate::llm::BasaltRequestOptions;
use crate::runtime::turn_loop::is_trivial_greeting_or_phatic;
use crate::runtime::wait_turn_cancelled;
use crate::scopes::should_record_rsi_for_scope;
use crate::store::derive_session_title_from_prompt;
use crate::tool_adapt;
use anyhow::Result;
use chrono::Utc;
use modesty_effects::HookEvent;
use modesty_rsi::TurnTrace;
use modesty_secrets::SecretRedactor;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
impl<'a> TurnRunner<'a> {
    pub(super) async fn run_final_summary_turn(&mut self) {
        let c = &mut self.c;
        if !(c.hit_round_cap || c.hit_loop_guard) || c.cancelled {
            return;
        }
        let wrap_note = if c.hit_loop_guard {
            "[Harness escalation packet: tool loop guard stopped repeated stuck tool calls for this turn. Do not call more tools. Structure your reply cleanly with three brief headings: (1) **Verified Progress** (only tool-proven facts), (2) **Blocker & What Was Tried**, and (3) **Decision Needed** from the owner.]".to_string()
        } else {
            format!(
                "[Harness escalation packet: reached {}-round tool cap for this turn. Do not call more tools. Structure your reply cleanly with three brief headings: (1) **Verified Progress** (only tool-proven facts), (2) **Blocker / Remaining Work**, and (3) **Decision Needed** to continue.]",
                self.max_rounds
            )
        };
        self.msgs.push(user_message(wrap_note));
        let mut wrap_opts = self.opts.clone();
        wrap_opts.max_tokens_override = Some(
            wrap_opts
                .max_tokens_override
                .map(|m| m.min(2048))
                .unwrap_or(2048),
        );
        let wrap_thinking = match self.thinking {
            ThinkingLevel::Off => ThinkingLevel::Off,
            _ => ThinkingLevel::Low,
        };
        let mut cancelled_in_select = false;
        let wrap_res = tokio::select! {
            biased;
            _ = wait_turn_cancelled(&mut self.cancel_rx) => {
                cancelled_in_select = true;
                Err(anyhow::anyhow!("cancelled"))
            }
            r = self.rt.basalt.stream_chat_with_options(
                &self.model,
                wrap_thinking,
                &self.msgs,
                &[],
                &wrap_opts,
                self.tx.clone(),
            ) => r,
        };
        if cancelled_in_select {
            self.c.cancelled = true;
        }
        if let Ok(wrap) = wrap_res {
            let c = &mut self.c;
            c.prompt_tokens += wrap.prompt_tokens;
            c.peak_prompt_tokens = c.peak_prompt_tokens.max(wrap.prompt_tokens);
            c.completion_tokens += wrap.completion_tokens;
            let ctx = wrap.prompt_tokens.saturating_add(wrap.completion_tokens);
            if ctx > 0 {
                c.last_ctx_tokens = ctx;
            }
            c.cached_tokens += wrap.cached_prompt_tokens;
            c.reasoning_tokens += wrap.reasoning_tokens;
            if wrap.completion_tokens > 0 && wrap.decode_elapsed_s > 0.0 {
                c.decode_tokens += wrap.completion_tokens;
                c.decode_elapsed_s += wrap.decode_elapsed_s;
            }
            if wrap.decode_tok_s > 0.0 {
                c.last_decode_tok_s = wrap.decode_tok_s;
            }
            if !wrap.content.is_empty() {
                c.final_content = wrap.content.clone();
            }
            // Duplicate-output guard: never persist a wrap-up that repeats an
            // assistant message already produced in this same turn.
            if !c.loop_guard.has_seen_assistant_output(&wrap.content) {
                let assistant =
                    assistant_message(wrap.content, wrap.reasoning, None, wrap.tir_hops);
                let _ = self.rt.sessions.append_message(self.sid, &assistant).await;
            }
        }
    }
    fn build_trace(&mut self) -> TurnTrace {
        let c = &mut self.c;
        let decode_tok_s = if c.decode_tokens > 0 && c.decode_elapsed_s > 0.0 {
            c.decode_tokens as f64 / c.decode_elapsed_s
        } else {
            c.last_decode_tok_s
        };
        let tir_err = c.tir_hops.iter().filter(|h| !h.ok).count() as u32;
        let ok_after_err = c
            .tir_hops
            .windows(2)
            .filter(|w| !w[0].ok && w[1].ok)
            .count() as u32;
        if let Some(passed) = c
            .tir_hops
            .iter()
            .rev()
            .find(|h| h.tool == "sandbox_test")
            .map(|h| h.ok)
        {
            c.saw_verify_cmd = true;
            if passed {
                c.last_verify_passed = true;
            }
        }
        if c.mutated && c.saw_verify_cmd && c.last_verify_passed {
            c.diff_verified = true;
        }
        let tool_error_count = c.tool_error_count.saturating_add(tir_err);
        let tool_recovery_count = c.tool_recovery_count.saturating_add(ok_after_err);
        let verify_cmd_passed = c.saw_verify_cmd.then_some(c.last_verify_passed);
        let outcome_status = if c.cancelled {
            "cancelled"
        } else if c.final_content.trim().is_empty()
            || c.hit_loop_guard
            || verify_cmd_passed == Some(false)
            || (tool_error_count > 0 && tool_recovery_count == 0 && !c.failed_tool_names.is_empty())
        {
            "failed"
        } else if tool_error_count > 0 {
            "recovered"
        } else {
            "success"
        }
        .to_string();
        let wall_ms = self.started_at.elapsed().as_millis() as u64;
        let mut trace = TurnTrace {
            id: Uuid::new_v4().to_string(),
            ts: Utc::now().to_rfc3339(),
            session_id: self.sid.to_string(),
            model: self.model.clone(),
            prompt_preview: self.prompt_label.chars().take(240).collect(),
            response_preview: c.final_content.chars().take(240).collect(),
            prompt_tokens: c.prompt_tokens,
            completion_tokens: c.completion_tokens,
            context_tokens: c.last_ctx_tokens,
            peak_prompt_tokens: c.peak_prompt_tokens,
            cached_prompt_tokens: c.cached_tokens,
            reasoning_tokens: c.reasoning_tokens,
            decode_tok_s,
            tir_hops: std::mem::take(&mut c.tir_hops),
            kv_rollbacks: c.kv_rollbacks,
            kv_tokens_reclaimed: c.kv_reclaimed,
            kv_folds: c.kv_folds,
            kv_tokens_saved: c.kv_saved,
            outer_kv_tokens_saved: self.outer_saved.saturating_add(c.outer_compaction_saved),
            client_tool_calls: c.client_tools,
            tir_bypass_candidates: Some(c.bypass_candidates),
            verified_diff_applied: c.diff_verified,
            user_feedback: None,
            anomaly_tags: Vec::new(),
            outcome_status,
            tool_error_count,
            tool_recovery_count,
            verify_cmd_passed,
            user_corrected_next: false,
            turn_wall_ms: wall_ms,
        };
        trace.anomaly_tags = modesty_rsi::classify_anomalies(&trace);
        for tag in std::mem::take(&mut c.extra_tags) {
            if !trace.anomaly_tags.iter().any(|t| t == &tag) {
                trace.anomaly_tags.push(tag);
            }
        }
        if c.mutated
            && self.tracker.mutations_since_verify > 0
            && !trace
                .anomaly_tags
                .iter()
                .any(|t| t == "unverified_mutation")
        {
            trace.anomaly_tags.push("unverified_mutation".to_string());
        }
        // Every failed turn carries the reason it was marked failed, so triage never sees a
        // failure with no tag.
        if trace.outcome_status == "failed" {
            let cause = if c.final_content.trim().is_empty() {
                "failed_empty_reply"
            } else if c.hit_loop_guard {
                "failed_stuck_in_loop"
            } else if verify_cmd_passed == Some(false) {
                "failed_verify_check"
            } else {
                "failed_tool_unrecovered"
            };
            if !trace.anomaly_tags.iter().any(|t| t == cause) {
                trace.anomaly_tags.push(cause.to_string());
            }
        }
        trace
    }
    fn record_rsi(&self, trace: &TurnTrace, redactor_snap: &SecretRedactor) -> Result<()> {
        if !self.rt.config.rsi_enabled {
            return Ok(());
        }
        let scope_label = self
            .active_scope
            .as_ref()
            .map(|s| s.name.as_str())
            .unwrap_or("default");
        if should_record_rsi_for_scope(self.active_scope.as_ref()) {
            self.rt
                .rsi
                .record_turn_scoped(trace, redactor_snap, scope_label, true)?;
        }
        Ok(())
    }
    fn record_episodic_reflexes(&self, trace: &TurnTrace, redactor_snap: &SecretRedactor) {
        if self.rt.config.rsi_enabled
            && !self.c.cancelled
            && should_record_rsi_for_scope(self.active_scope.as_ref())
        {
            if trace.anomaly_tags.iter().any(|t| t == "tir_error_retry") {
                if let Some(bad_hop) = trace.tir_hops.iter().find(|h| !h.ok) {
                    let sig: String = bad_hop
                        .summary
                        .lines()
                        .next()
                        .unwrap_or("tir_error_retry")
                        .chars()
                        .take(120)
                        .collect();
                    let hint = if bad_hop.tool == "fs_inspect"
                        && (bad_hop.summary.contains("/sys/") || bad_hop.summary.contains("/proc/"))
                    {
                        "Use terminal or sys_probe for /sys/ and /proc/ paths instead of fs_inspect.".to_string()
                    } else {
                        format!(
                            "Avoid repeating failing TIR `{}` calls with identical args; inspect the error or switch tools.",
                            bad_hop.tool
                        )
                    };
                    let _ = self.rt.rsi.upsert_episodic_reflex(
                        &modesty_rsi::EpisodicReflexUpsert {
                            scope: self.scope_str.clone(),
                            tool_name: bad_hop.tool.clone(),
                            repo_key: self.repo_key.clone(),
                            signal: "tir_error_retry".to_string(),
                            error_signature: sig,
                            hint_text: hint,
                        },
                        redactor_snap,
                    );
                }
            }
            if trace
                .anomaly_tags
                .iter()
                .any(|t| t == "unverified_mutation")
            {
                let _ = self.rt.rsi.upsert_episodic_reflex(
                    &modesty_rsi::EpisodicReflexUpsert {
                        scope: self.scope_str.clone(),
                        tool_name: "edit_file".to_string(),
                        repo_key: self.repo_key.clone(),
                        signal: "unverified_mutation".to_string(),
                        error_signature: "unverified_mutation".to_string(),
                        hint_text: "After editing code/config files in this repo, run the relevant test or check command before concluding.".to_string(),
                    },
                    redactor_snap,
                );
            }
            if trace.outcome_status == "failed" && self.c.created_reflex_ids.is_empty() {
                let (tool_name, sig) = self
                    .c
                    .last_failed_tool_hint
                    .clone()
                    .unwrap_or_else(|| ("turn".to_string(), "turn_failed".to_string()));
                let _ = self.rt.rsi.upsert_episodic_reflex(
                    &modesty_rsi::EpisodicReflexUpsert {
                        scope: self.scope_str.clone(),
                        tool_name,
                        repo_key: self.repo_key.clone(),
                        signal: "failed".to_string(),
                        error_signature: sig,
                        hint_text: "Verify file paths, tool arguments, and command checks before finalizing.".to_string(),
                    },
                    redactor_snap,
                );
            }
        }

        if !self.c.cancelled && !self.c.injected_reflex_ids.is_empty() {
            let succeeded = matches!(trace.outcome_status.as_str(), "success" | "recovered")
                && !trace
                    .anomaly_tags
                    .iter()
                    .any(|t| t == "unverified_mutation");
            for reflex_id in &self.c.injected_reflex_ids {
                if let Ok(Some(updated)) = self.rt.rsi.record_reflex_outcome(reflex_id, succeeded) {
                    if succeeded
                        && !self.no_rsi_export
                        && !self.rt.hindsight.base_url.is_empty()
                        && updated.success_after_hint > 0
                        && !updated.suppressed
                    {
                        let hs = self.rt.hindsight_for_scope(self.active_scope.as_ref());
                        let content = format!(
                            "[reflex:{}:{}] {}",
                            updated.tool_name, updated.repo_key, updated.hint_text
                        );
                        let doc_id = format!("modesty-reflex-{}", updated.id);
                        tokio::spawn(async move {
                            let _ = hs
                                .retain(
                                    &content,
                                    Some("Modesty verified episodic reflex"),
                                    Some(&doc_id),
                                )
                                .await;
                        });
                    }
                }
            }
        }
    }
    fn spawn_hindsight_retain(&self, redactor_snap: &SecretRedactor) {
        let c = &self.c;
        if c.cancelled
            || !self.rt.hindsight.auto_retain
            || c.final_content.trim().is_empty()
            || self.prompt_label == "[continued after approval]"
            || self.prompt_label.len() < 8
        {
            return;
        }
        let clipped_user: String = redactor_snap
            .scrub(self.prompt_label)
            .chars()
            .take(1200)
            .collect();
        let clipped_asst: String = redactor_snap
            .scrub(&c.final_content)
            .chars()
            .take(1800)
            .collect();
        let summary = format!("User: {clipped_user}\nModesty: {clipped_asst}");
        let hs = self.rt.hindsight_for_scope(self.active_scope.as_ref());
        let doc_id = format!("modesty-session-{}-{}", self.sid, self.turn_id);
        tokio::spawn(async move {
            let _ = hs
                .retain(&summary, Some("Modesty conversation turn"), Some(&doc_id))
                .await;
        });
    }
    async fn maybe_spawn_session_title(&self, trace: &TurnTrace, redactor_snap: &SecretRedactor) {
        let c = &self.c;
        let user_turns = self.msgs.iter().filter(|m| m.role == "user").count();
        let private_scope = self.active_scope.as_ref().is_some_and(|s| s.no_rsi_export);
        if c.cancelled
            || private_scope
            || is_trivial_greeting_or_phatic(self.prompt_label)
            || c.final_content.trim().is_empty()
            || self.prompt_label == "[continued after approval]"
            || self.prompt_label.trim().is_empty()
        {
            return;
        }
        let expected = self
            .rt
            .sessions
            .get_session_title(self.sid)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        let auto_prefix = derive_session_title_from_prompt(self.prompt_label);
        // A later message names the chat only when it was the first one with a subject.
        let is_unnamed = expected.is_empty() || expected == "New session";
        if expected != auto_prefix && !(is_unnamed && user_turns == 1) {
            return;
        }
        let provider = tool_adapt::ModelProfile::from_model_and_tir_mode(
            &self.rt.config.model,
            &self.rt.config.tir_mode,
        )
        .provider;
        let title_model = if matches!(
            provider,
            tool_adapt::ProviderKind::BasaltTir | tool_adapt::ProviderKind::LocalOpenAi
        ) && !self.rt.config.model.is_empty()
        {
            self.rt.config.model.clone()
        } else {
            trace.model.clone()
        };
        let clipped_user: String = redactor_snap
            .scrub(self.prompt_label)
            .chars()
            .take(420)
            .collect();
        let clipped_asst: String = redactor_snap
            .scrub(&c.final_content)
            .chars()
            .take(420)
            .collect();
        let basalt_cl = self.rt.basalt.clone();
        let sessions_cl = Arc::clone(&self.rt.sessions);
        let sid_cl = self.sid.to_string();
        tokio::spawn(async move {
            let title_msgs = vec![
                system_message("Name this conversation thread in 3 to 5 words, Title Case, naming the actual task or topic. Do not copy the user's first words verbatim, do not use filler like \"New chat\" or \"Chat\", and do not add quotes, prefixes, or a trailing period. Reply with ONLY the title. Examples: \"Fix Topbar Layout and Naming\", \"Draft Q3 Tax Plan\", \"Debug GPU VRAM Leak\".".to_string()),
                user_message(format!("User message:\n{clipped_user}\n\nAssistant reply:\n{clipped_asst}")),
            ];
            let title_opts = BasaltRequestOptions {
                session_header: Some(format!(
                    "title_{}",
                    &sid_cl[..sid_cl.floor_char_boundary(8.min(sid_cl.len()))]
                )),
                temperature: Some(0.2),
                kiln_priority: Some("background".to_string()),
                max_tokens_override: Some(32),
                disable_tir: true,
                ..BasaltRequestOptions::default()
            };
            let (noop_tx, _noop_rx) = tokio::sync::mpsc::unbounded_channel();
            if let Ok(Ok(comp)) = tokio::time::timeout(
                std::time::Duration::from_secs(12),
                basalt_cl.stream_chat_with_options(
                    &title_model,
                    ThinkingLevel::Off,
                    &title_msgs,
                    &[],
                    &title_opts,
                    noop_tx,
                ),
            )
            .await
            {
                if let Some(clean) = clean_generated_session_title(&comp.content) {
                    let _ = sessions_cl
                        .rename_session_if_unchanged(&sid_cl, &expected, &clean)
                        .await;
                }
            }
        });
    }
    pub(super) async fn finalize(mut self) -> Result<TurnTrace> {
        let trace = self.build_trace();
        let redactor_snap = self
            .rt
            .redactor
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| SecretRedactor::default_patterns());
        self.record_rsi(&trace, &redactor_snap)?;
        self.record_episodic_reflexes(&trace, &redactor_snap);
        self.spawn_hindsight_retain(&redactor_snap);
        self.maybe_spawn_session_title(&trace, &redactor_snap).await;
        let _ = self
            .rt
            .effects
            .run_hooks(
                HookEvent::Stop,
                self.sid,
                "turn_stop",
                None,
                self.scope_name.as_deref(),
                json!({
                    "prompt_preview": trace.prompt_preview,
                    "client_tool_calls": trace.client_tool_calls,
                    "verified_diff_applied": trace.verified_diff_applied,
                }),
            )
            .await;
        let _ = self.tx.send(StreamEvent::Done {
            trace: trace.clone(),
        });
        Ok(trace)
    }
}
