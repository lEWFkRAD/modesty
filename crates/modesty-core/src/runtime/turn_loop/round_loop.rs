use super::fast_paths::{
    attach_viewed_picture, extract_tool_result_images, fold_earlier_in_turn_images,
    is_trivial_greeting_or_phatic,
};
use super::message::{assistant_message, harness_note, tool_message, user_message};
use super::policy::{
    adaptive_reasoning_budget_cap, claims_unbacked_verification, command_exercises_mutated_path,
    effective_compact_target, effective_compact_threshold, format_turn_resource_meter,
    full_window_message_budget, overflow_compact_target, reasoning_drop_target,
    shell_changed_paths, should_emit_tir_bypass_nudge, tir_cap_reached, tir_read_advice,
    TurnVerifyTracker, VerifyStateUpdate, METER_LAST_ROUNDS,
};
use super::tool_waves::{
    self, execute_wave_call, PendingApprovalPaths, ToolCallEnv, ToolExecResult,
};
use crate::config::{ModestyConfig, ThinkingLevel};
use crate::events::StreamEvent;
use crate::history::{
    compact_messages_on_overflow_with_tracked, compact_oldest_messages,
    drop_completed_turns_reasoning, estimate_messages_tokens, planned_calls, EmptyRetryDirective,
    EmptyRetryTracker, ToolLoopGuard, MAX_CONSECUTIVE_EMPTY_RETRIES,
    MAX_TOTAL_EMPTY_RETRIES_PER_TURN,
};
use crate::llm::{
    is_context_overflow_error, is_retryable_transient_error, BasaltRequestOptions, ToolCall,
    TurnCompletion,
};
use crate::memory::offload_large_tool_output;
use crate::parallel_tools::{
    self, BatchCallDescriptor, BatchExecutionReport, CallSlotOutcome, ToolMutability,
};
use crate::runtime::other_work::{changed_files, TurnActivity};
use crate::runtime::{
    extract_file_attach_path, wait_turn_cancelled, ActiveTurnTelemetry, ModestyRuntime,
};
use crate::scopes::{should_record_rsi_for_scope, ScopeDefinition, VerificationProfile};
use crate::store::ChatMessage;
use crate::tool_adapt::{self, ModelProfile};
use anyhow::Result;
use modesty_effects::EffectOutcome;
use modesty_rsi::TirHopRecord;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::{mpsc::UnboundedSender, Mutex};
use uuid::Uuid;
#[derive(Debug, Default)]
pub(super) struct TurnCounters {
    pub(super) tir_hops: Vec<TirHopRecord>,
    pub(super) prompt_tokens: u64,
    pub(super) peak_prompt_tokens: u64,
    pub(super) completion_tokens: u64,
    pub(super) last_ctx_tokens: u64,
    pub(super) cached_tokens: u64,
    pub(super) reasoning_tokens: u64,
    pub(super) kv_rollbacks: u32,
    pub(super) kv_reclaimed: u64,
    pub(super) kv_folds: u32,
    pub(super) kv_saved: u64,
    pub(super) outer_compactions: u32,
    pub(super) outer_compaction_saved: u64,
    pub(super) client_tools: u32,
    pub(super) bypass_candidates: u32,
    pub(super) bypass_sent: bool,
    pub(super) decode_tokens: u64,
    pub(super) decode_elapsed_s: f64,
    pub(super) last_decode_tok_s: f64,
    pub(super) final_content: String,
    pub(super) diff_verified: bool,
    pub(super) mutated: bool,
    pub(super) saw_verify_cmd: bool,
    pub(super) last_verify_passed: bool,
    pub(super) tool_error_count: u32,
    pub(super) tool_recovery_count: u32,
    pub(super) failed_tool_names: HashSet<String>,
    pub(super) extra_tags: Vec<String>,
    pub(super) cancelled: bool,
    pub(super) paused_for_approval: bool,
    pub(super) hit_round_cap: bool,
    pub(super) hit_loop_guard: bool,
    pub(super) tir_continuations: u32,
    pub(super) empty_retries: EmptyRetryTracker,
    pub(super) tir_nudge: Option<String>,
    pub(super) empty_retry: Option<EmptyRetryDirective>,
    /// Set once a full window has been compacted, until the model next replies.
    pub(super) full_window_compacted: bool,
    pub(super) loop_guard: ToolLoopGuard,
    pub(super) tool_echo: Option<String>,
    pub(super) pending_reflex_hint: Option<String>,
    pub(super) injected_reflex_ids: Vec<String>,
    pub(super) created_reflex_ids: HashSet<String>,
    pub(super) last_failed_tool_hint: Option<(String, String)>,
}
impl TurnCounters {
    fn record_compaction(&mut self, saved_chars: usize) {
        self.outer_compactions = self.outer_compactions.saturating_add(1);
        self.outer_compaction_saved = self
            .outer_compaction_saved
            .saturating_add((saved_chars / 4) as u64);
    }
}
#[derive(PartialEq)]
pub(super) enum EmptyReplyAction {
    Continue,
    Stop,
}
#[derive(PartialEq)]
pub(super) enum FinalTextAction {
    Continue,
    Done,
}
pub(super) struct ToolRoundResult {
    pub(super) cancelled: bool,
    pub(super) paused_for_approval: bool,
}
enum RoundErrorRetry {
    Continue,
    Cancelled,
}
enum RoundRecovery {
    Continue,
    Cancelled,
    Fatal(anyhow::Error),
}
#[derive(Default)]
struct RoundRetryState {
    image_fallback: bool,
    overflow_tried: bool,
    transient_retries: u32,
}
pub(super) struct TurnRunner<'a> {
    pub(super) rt: &'a ModestyRuntime,
    pub(super) sid: &'a str,
    pub(super) prompt_label: &'a str,
    pub(super) tx: UnboundedSender<StreamEvent>,
    pub(super) cancel_rx: tokio::sync::watch::Receiver<bool>,
    pub(super) active_scope: Option<ScopeDefinition>,
    pub(super) scope_name: Option<String>,
    pub(super) scope_str: String,
    pub(super) repo_key: String,
    pub(super) no_rsi_export: bool,
    pub(super) model: String,
    pub(super) thinking: ThinkingLevel,
    pub(super) fast_direct: bool,
    pub(super) mp: ModelProfile,
    pub(super) minimal_mode: bool,
    pub(super) has_plan: bool,
    pub(super) has_goal: bool,
    pub(super) tools: std::borrow::Cow<'static, [Value]>,
    pub(super) opts: BasaltRequestOptions,
    pub(super) profile: VerificationProfile,
    pub(super) tracker: TurnVerifyTracker,
    pub(super) msgs: Vec<ChatMessage>,
    pub(super) c: TurnCounters,
    pub(super) started_at: std::time::Instant,
    pub(super) started_iso: String,
    pub(super) data_dir: PathBuf,
    pub(super) turn_id: String,
    pub(super) turn_label: String,
    pub(super) outer_saved: u64,
    pub(super) firewall: bool,
    pub(super) prior_tool: bool,
    pub(super) max_rounds: usize,
    pub(super) cp_created: Arc<AtomicBool>,
    pub(super) cp_lock: Arc<Mutex<()>>,
    pub(super) base_len: usize,
    /// How many of the last `user` messages belong to this turn: the request, plus any
    /// goal/plan notes placed after it when a turn resumes after an approval.
    pub(super) turn_user_msgs: usize,
    pub(super) compact_threshold: usize,
    pub(super) tool_schema_tokens: usize,
    /// Resource-meter line queued for the next transient round ephemeral.
    /// Never appended to persisted tool messages (keeps prompt history byte-
    /// identical to sessions.db so the KV prefix cache stays warm).
    pub(super) pending_resource_meter: Option<String>,
    pub(super) persisted_max_msg_id: Option<i64>,
    pub(super) active_user_msg_idx: Option<usize>,
    pub(super) unpersisted_draft_indices: Vec<Option<usize>>,
    /// The answer that waits for a check, see [`TurnRunner::hold_draft`].
    pub(super) shown_draft: Option<ShownDraft>,
    /// This turn's record for the user's other chats.
    pub(super) activity: Option<TurnActivity>,
}
/// An answer the user has already read, while a check asks the model for one more pass.
pub(super) struct ShownDraft {
    message: ChatMessage,
    /// The changes this turn had made when it was written.
    mutations: usize,
    /// Its first entry in `unpersisted_draft_indices`.
    first_index: usize,
}
/// Tells the model what becomes of the answer it has just given.
fn draft_note(claims: bool) -> &'static str {
    if claims {
        "[Harness note: your reply above is not saved. Write the complete corrected answer, not only the correction.]"
    } else {
        "[Harness note: the user has your reply above and keeps it, so add only what is new. After any further change, or to correct it, write the complete answer again: it then replaces that reply.]"
    }
}
impl<'a> TurnRunner<'a> {
    fn reason(&self, text: String) {
        let _ = self.tx.send(StreamEvent::ReasoningDelta { text });
    }
    fn tag(&mut self, tag: &str) {
        if !self.c.extra_tags.iter().any(|t| t == tag) {
            self.c.extra_tags.push(tag.to_string());
        }
    }
    async fn persist(&mut self, msg: &ChatMessage) -> Result<()> {
        let id = self
            .rt
            .sessions
            .append_message_returning_id(self.sid, msg)
            .await?;
        self.persisted_max_msg_id = Some(id);
        Ok(())
    }
    /// Keep `answer` back for one more pass. The user has read it, but it is only saved when that
    /// pass adds a remark to it: a full new answer, or another change, puts it out of date. An
    /// answer that `claims` what was not checked is never saved.
    fn hold_draft(&mut self, answer: ChatMessage, claims: bool) {
        let mut first_index = self.unpersisted_draft_indices.len();
        let earlier = self.shown_draft.as_ref().map(|d| d.first_index);
        let mut message = answer.clone();
        if self.join_shown_draft(&mut message) {
            first_index = earlier.unwrap_or(first_index);
        }
        self.msgs.push(answer);
        self.unpersisted_draft_indices
            .push(Some(self.msgs.len() - 1));
        self.shown_draft = (!claims).then_some(ShownDraft {
            message,
            mutations: self.tracker.mutations,
            first_index,
        });
    }
    /// Put the answer that waited in front of `reply`, when `reply` is only a remark on it.
    fn join_shown_draft(&mut self, reply: &mut ChatMessage) -> bool {
        let Some(draft) = self.shown_draft.take() else {
            return false;
        };
        let length = |m: &ChatMessage| m.content.trim().chars().count();
        if draft.mutations != self.tracker.mutations || length(reply) * 2 >= length(&draft.message)
        {
            return false;
        }
        reply.content = format!("{}\n\n{}", draft.message.content.trim_end(), reply.content);
        if let Some(mut hops) = draft.message.tir_hops {
            hops.extend(reply.tir_hops.take().unwrap_or_default());
            reply.tir_hops = Some(hops);
        }
        true
    }
    /// Save the answer that waited as it is: no other one follows it.
    pub(super) async fn save_shown_draft(&mut self) -> Result<()> {
        if let Some(draft) = self.shown_draft.take() {
            self.persist(&draft.message).await?;
            for index in &mut self.unpersisted_draft_indices[draft.first_index..] {
                *index = None;
            }
        }
        Ok(())
    }
    /// Send text that was held back in one piece. Piece by piece it would be hundreds of events
    /// at once, more than the queue to the app takes.
    fn send_held_back(&self, pieces: &[String]) {
        let text = pieces.concat();
        if !text.is_empty() {
            let _ = self.tx.send(StreamEvent::ContentDelta { text });
        }
    }
    /// End of the finished turns whose reasoning is still in `msgs`. Zero for models that never
    /// get old reasoning (see `ModelProfile::renders_past_reasoning`).
    fn kept_reasoning_end(&self) -> usize {
        if self.mp.renders_past_reasoning() {
            self.active_user_msg_idx.unwrap_or(0)
        } else {
            0
        }
    }
    fn compact_messages_with_tracked(&mut self, budget_tokens: usize) -> usize {
        let finished_end = self.kept_reasoning_end();
        let dropped = drop_completed_turns_reasoning(&mut self.msgs, finished_end);
        if dropped > 0 && estimate_messages_tokens(&self.msgs) <= budget_tokens {
            return dropped;
        }
        let mut tracked = Vec::with_capacity(1 + self.unpersisted_draft_indices.len());
        tracked.push(self.active_user_msg_idx);
        tracked.extend_from_slice(&self.unpersisted_draft_indices);
        let saved = compact_messages_on_overflow_with_tracked(
            &mut self.msgs,
            budget_tokens,
            self.turn_user_msgs,
            &mut tracked,
        );
        self.active_user_msg_idx = tracked[0];
        self.unpersisted_draft_indices = tracked[1..].to_vec();
        saved.saturating_add(dropped)
    }
    async fn persist_compaction_snapshot(&self, prefix_end: usize) {
        let Some(through_id) = self.persisted_max_msg_id else {
            return;
        };
        let slice_end = prefix_end.min(self.msgs.len());
        let slice = if slice_end > 1 {
            &self.msgs[1..slice_end]
        } else {
            &[]
        };
        let cleaned_slice: Vec<ChatMessage> = slice
            .iter()
            .map(|msg| {
                if msg.role == "user" {
                    let mut cloned = msg.clone();
                    cloned.content =
                        crate::config::OutputMode::strip_turn_suffix_overlay(&cloned.content);
                    cloned
                } else {
                    msg.clone()
                }
            })
            .collect();
        let excluded_rel_indices: Vec<usize> = self
            .unpersisted_draft_indices
            .iter()
            .flatten()
            .filter(|&&idx| idx >= 1 && idx < slice_end)
            .map(|&idx| idx - 1)
            .collect();
        let active_user_rel_idx = self
            .active_user_msg_idx
            .filter(|&i| i >= 1 && i < slice_end)
            .map(|i| i - 1);
        let snapshot = crate::history::build_compaction_snapshot(
            &cleaned_slice,
            &excluded_rel_indices,
            active_user_rel_idx,
        );
        let last_pinned_note = {
            let map = self
                .rt
                .session_prompt_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.get(self.sid).and_then(|entry| {
                entry
                    .injected_tail_notes
                    .last()
                    .map(|(_, n)| n.clone())
                    .or_else(|| entry.suppressed_unchanged_tail_note.clone())
            })
        };
        let last_baked_tail_note = last_pinned_note.filter(|note| {
            let head = &note[..note.floor_char_boundary(note.len().min(200))];
            snapshot
                .iter()
                .any(|m| m.role == "user" && m.content.starts_with(head))
        });
        if self
            .rt
            .sessions
            .save_session_compaction(self.sid, through_id, &snapshot)
            .await
            .is_ok()
        {
            self.rt
                .reset_session_prefix_pins(self.sid, last_baked_tail_note);
            self.rt.save_session_prompt_pins(self.sid).await;
        }
    }
    fn send_tool_executed(&self, tc: &ToolCall, outcome: &EffectOutcome) {
        let _ = self.tx.send(StreamEvent::ToolExecuted {
            tool: tc.name.clone(),
            call_id: Some(tc.id.clone()),
            detail: tool_waves::tool_call_detail(self.rt, tc),
            outcome: outcome.clone(),
        });
    }
    fn audit(&self, action: &str, summary: &str, decision: &str, ok: bool, detail: &str) {
        let _ = self
            .rt
            .effects
            .record_custom_audit(self.sid, action, summary, decision, ok, detail);
    }
    pub(super) async fn execute_rounds(&mut self) -> Result<()> {
        self.note_turn_correction();
        for round in 0..self.max_rounds {
            if *self.cancel_rx.borrow() {
                self.c.cancelled = true;
                break;
            }
            self.compact_before_round().await;
            self.read_added_messages().await?;
            let retry = self.prepare_round_ephemerals(round);
            let Some(resp) = self.stream_round(round, retry.as_ref()).await? else {
                break;
            };
            self.msgs.truncate(self.base_len);
            self.record_round_completion(&resp);
            self.update_turn_telemetry(&resp, round);
            let empty = resp.tool_calls.is_empty() && resp.content.trim().is_empty();
            let cap = tir_cap_reached(empty, self.mp.is_tir, &resp.tir_hops, &resp.reasoning);
            if empty && !cap {
                if self.recover_full_window(&resp, round).await {
                    continue;
                }
                if self.handle_empty_reply(&resp, round).await? == EmptyReplyAction::Stop {
                    break;
                }
                continue;
            }
            self.c.empty_retries.reset_consecutive();
            self.c.full_window_compacted = false;
            // Repeated-step guard. A model that says "Checking X now" a second time, with no
            // call or the same call, has stalled, not finished. Tell it to move on, a bounded
            // number of times. If it still will not, stop with an honest wrap-up rather than
            // leave "Checking X now" as the reply. A repeated greeting has nothing left to do,
            // so that turn just ends.
            let planned = planned_calls(&resp.tool_calls);
            if self.c.loop_guard.repeats_a_step(&resp.content, &planned) {
                if is_trivial_greeting_or_phatic(self.prompt_label) {
                    self.reason(
                        "\n[Harness: duplicate assistant reply detected — ending turn]\n"
                            .to_string(),
                    );
                    self.tag("duplicate_output_guard");
                    // Persist the streamed reply before ending so the session history never
                    // drops an assistant message that the client already saw live. Drop the
                    // duplicate tool calls (intentionally not executed) to avoid orphan
                    // tool_calls without matching tool results.
                    let dup_msg = assistant_message(
                        resp.content.clone(),
                        resp.reasoning.clone(),
                        None,
                        resp.tir_hops.clone(),
                    );
                    self.persist(&dup_msg).await?;
                    self.msgs.push(dup_msg);
                    break;
                }
                let nudge = if round + 1 < self.max_rounds {
                    self.c.loop_guard.next_repeat_nudge(!planned.is_empty())
                } else {
                    None
                };
                if let Some(nudge) = nudge {
                    self.reason(
                        "\n[Harness: repeated the previous step, asking for the next one]\n"
                            .to_string(),
                    );
                    self.tag("repeated_step_nudged");
                    self.c.tir_nudge = Some(nudge);
                    continue;
                }
                if planned.is_empty() {
                    self.reason(
                        "\n[Harness: still repeating the same step, wrapping up]\n".to_string(),
                    );
                    self.tag("duplicate_output_guard");
                    self.c.hit_loop_guard = true;
                    break;
                }
                // Out of nudges with a call attached: `check_call` blocks the call and
                // counts it toward the forced wrap-up.
            }
            let calls = (!resp.tool_calls.is_empty())
                .then(|| tool_adapt::tool_calls_to_openai_value(&resp.tool_calls));
            let msg = assistant_message(
                resp.content.clone(),
                resp.reasoning.clone(),
                calls,
                resp.tir_hops.clone(),
            );
            if resp.tool_calls.is_empty() {
                if self.handle_final_text_round(msg, &resp, cap, round).await?
                    == FinalTextAction::Continue
                {
                    continue;
                }
                if self
                    .rt
                    .session_turn_control(self.sid)
                    .added
                    .has_more_or_close()
                    && round + 1 < self.max_rounds
                {
                    continue;
                }
                break;
            }
            self.persist(&msg).await?;
            self.msgs.push(msg);
            let tool_res = self.run_tool_round(&resp, round).await?;
            if tool_res.cancelled {
                self.c.cancelled = true;
                break;
            }
            if tool_res.paused_for_approval {
                self.c.paused_for_approval = true;
                break;
            }
            if *self.cancel_rx.borrow() {
                self.c.cancelled = true;
                break;
            }
            if self.c.loop_guard.should_force_wrap_up() {
                self.c.hit_loop_guard = true;
                self.reason("\n[Harness: loop guard tripped repeatedly — switching to final text-only response]\n".to_string());
                break;
            }
            if !self.minimal_mode
                && should_emit_tir_bypass_nudge(
                    self.mp.is_tir,
                    self.c.bypass_sent,
                    self.c.tir_hops.len(),
                    self.c.bypass_candidates,
                    self.c.tir_nudge.is_some(),
                )
            {
                self.c.bypass_sent = true;
                let mode = std::env::var("MODESTY_TIR_ADVICE").unwrap_or_default();
                self.c.tir_nudge = tir_read_advice(&mode).map(str::to_owned);
            }
            if round + 1 == self.max_rounds {
                self.c.hit_round_cap = true;
            }
        }
        Ok(())
    }
    /// Take in what the user wrote since the last round. Called between complete tool waves, so a
    /// message never comes between a call and its result.
    pub(super) async fn read_added_messages(&mut self) -> Result<()> {
        for added in self.rt.session_turn_control(self.sid).added.take() {
            self.save_shown_draft().await?;
            // As in a new turn: what the user says can make an earlier call right again.
            self.c.loop_guard = ToolLoopGuard::default();
            self.rt.effects.lift_refusals(self.sid);
            let mut msg = user_message(added.text);
            msg.images = added.images;
            self.persist(&msg).await?;
            let _ = self.tx.send(StreamEvent::UserMessage {
                text: msg.content.clone(),
            });
            self.msgs.push(msg);
            if let Some(receipt) = added.receipt {
                let _ = receipt.send(());
            }
        }
        Ok(())
    }
    /// Non-CUA decision-adapter checks (semantic correction, completeness
    /// critic) are gated on `decision_routing_enabled`; the CUA safety gates in
    /// `tool_waves` intentionally remain active whenever the adapter is reachable.
    fn semantic_decision_checks_enabled(&self) -> bool {
        self.rt.config.decision_routing_enabled && self.rt.decision.is_enabled()
    }
    fn note_turn_correction(&self) {
        if !self.rt.config.rsi_enabled
            || self.prompt_label == "[continued after approval]"
            || !should_record_rsi_for_scope(self.active_scope.as_ref())
        {
            return;
        }
        let redactor_snap = self
            .rt
            .redactor
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| modesty_secrets::SecretRedactor::default_patterns());
        let correction_upsert = modesty_rsi::EpisodicReflexUpsert {
            scope: self.scope_str.clone(),
            tool_name: "turn".to_string(),
            repo_key: self.repo_key.clone(),
            signal: "corrected".to_string(),
            error_signature: "user_corrected_next".to_string(),
            hint_text: "Double-check target paths, requirements, and tool verification before replying in this repo.".to_string(),
        };
        if modesty_rsi::detect_user_approval(self.prompt_label) {
            // Thanks or "that worked" as the next message rates the previous turn good, unless
            // the user already rated it.
            let _ = self.rt.rsi.set_latest_feedback_if_unset(self.sid, "good");
            return;
        }
        if modesty_rsi::detect_user_correction(self.prompt_label) {
            let _ = self.rt.rsi.mark_previous_turn_corrected(self.sid);
            let _ = self.rt.rsi.set_latest_feedback_if_unset(self.sid, "bad");
            let _ = self
                .rt
                .rsi
                .upsert_episodic_reflex(&correction_upsert, &redactor_snap);
        } else if self.semantic_decision_checks_enabled()
            && !self.prompt_label.trim().is_empty()
            && self.prompt_label.len() <= 600
        {
            let prev = self
                .msgs
                .iter()
                .rev()
                .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
                .map(|m| m.content.clone());
            if let Some(prev) = prev {
                let decision = self.rt.decision.clone();
                let rsi = Arc::clone(&self.rt.rsi);
                let (sid, followup) = (self.sid.to_string(), self.prompt_label.to_string());
                tokio::spawn(async move {
                    if decision
                        .detect_semantic_user_correction(&prev, &followup, &sid)
                        .await
                    {
                        let _ = rsi.mark_previous_turn_corrected(&sid);
                        let _ = rsi.upsert_episodic_reflex(&correction_upsert, &redactor_snap);
                    }
                });
            }
        }
    }
    fn live_context_window(&self) -> usize {
        let local_ctx = self.rt.basalt.cached_status().map(|(_, s)| s.ctx as usize);
        self.mp
            .resolve_context_window(local_ctx, self.rt.senses.proprio_config().context_window)
    }
    async fn compact_before_round(&mut self) {
        let live_ctx = self.live_context_window();
        self.compact_threshold = std::env::var("MODESTY_INTRA_TURN_COMPACT_TOKENS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.clamp(8_000, 1_000_000))
            .unwrap_or_else(|| effective_compact_threshold(live_ctx));
        let estimated =
            estimate_messages_tokens(&self.msgs).saturating_add(self.tool_schema_tokens);
        if estimated <= self.compact_threshold {
            return;
        }
        // Old reasoning goes first, all of it at once: the engine then re-reads the chat once,
        // and no message text is lost. Only when that leaves too little room to last for a
        // while is the text itself compacted.
        let finished_end = self.kept_reasoning_end();
        let mut saved = drop_completed_turns_reasoning(&mut self.msgs, finished_end);
        let remaining =
            estimate_messages_tokens(&self.msgs).saturating_add(self.tool_schema_tokens);
        if saved == 0 || remaining > reasoning_drop_target(self.compact_threshold) {
            let msg_target =
                effective_compact_target(self.compact_threshold, self.tool_schema_tokens);
            let keep_tail = if self.msgs.len() > 8 { 4 } else { 6 };
            saved = saved.saturating_add(compact_oldest_messages(
                &mut self.msgs,
                keep_tail,
                msg_target,
            ));
            if estimate_messages_tokens(&self.msgs) > msg_target {
                saved = saved.saturating_add(self.compact_messages_with_tracked(msg_target));
            }
        }
        if saved == 0 {
            return;
        }
        self.c.record_compaction(saved);
        self.persist_compaction_snapshot(self.msgs.len()).await;
        self.reason(format!(
            "\n[Harness: compacted ~{} tokens from earlier tool rounds to prevent context overflow]\n",
            saved / 4
        ));
        if self.c.tir_nudge.is_none() {
            if let Some(digest) = self.rt.compact_orders_digest() {
                self.c.tir_nudge = Some(digest);
            }
        }
    }
    fn prepare_round_ephemerals(&mut self, round: usize) -> Option<EmptyRetryDirective> {
        // Keep only the newest in-turn image frame as a real image so Barbatos' KV
        // snapshot can grow past earlier screenshots on every subsequent round.
        fold_earlier_in_turn_images(&mut self.msgs);
        self.base_len = self.msgs.len();
        let retry = self.c.empty_retry.take();
        let mut ephemerals: Vec<String> = Vec::new();
        if let Some(ref r) = retry {
            ephemerals.push(r.nudge.clone());
        }
        if let Some(nudge) = self.c.tir_nudge.take() {
            ephemerals.push(nudge);
        }
        if let Some(reflex_hint) = self.c.pending_reflex_hint.take() {
            ephemerals.push(reflex_hint);
        }
        let has_meter = if let Some(meter) = self.pending_resource_meter.take() {
            ephemerals.push(meter.trim_start().to_string());
            true
        } else {
            false
        };
        if !has_meter && round + 3 == self.max_rounds {
            ephemerals.push(
                "[Harness note: 3 tool rounds remain in this turn. Finish your active edits or give a concise status report.]".to_string(),
            );
        }
        if !ephemerals.is_empty() {
            // Coalesce all transient notes into a single ephemeral user message after
            // `base_len` so strict role alternation is preserved and persisted history
            // stays untouched when `truncate(base_len)` runs after the round.
            self.msgs
                .push(user_message(harness_note(&ephemerals.join("\n\n"))));
        }
        retry
    }
    async fn stream_round(
        &mut self,
        round: usize,
        retry: Option<&EmptyRetryDirective>,
    ) -> Result<Option<TurnCompletion>> {
        let round_thinking = retry
            .and_then(|d| d.thinking_override)
            .unwrap_or(self.thinking);
        let mut opts = self.opts.clone();
        // A retry that changes the thinking tier must not inherit the greeting limits (the
        // 512-token cap and skipped thinking), otherwise the retry changes nothing but sampling.
        if let Some(r) = retry {
            if r.thinking_override.is_some_and(|t| t != self.thinking) {
                opts.reasoning_budget_tokens_override = None;
                opts.skip_thinking = false;
            }
        }
        if !self.mp.is_cloud && opts.reasoning_budget_tokens_override.is_none() {
            opts.reasoning_budget_tokens_override = adaptive_reasoning_budget_cap(
                self.rt.config.reasoning_budget_tokens,
                round_thinking,
                round,
                self.prompt_label,
                self.prior_tool,
                self.has_plan || self.has_goal,
            );
        }
        if let Some(r) = retry {
            if let Some(t) = r.temperature_override {
                opts.temperature = Some(t);
            }
            if r.disable_tir {
                opts.disable_tir = true;
            }
        }
        let strip = retry.is_some_and(|d| d.strip_prior_reasoning);
        let mut retry_state = RoundRetryState::default();
        loop {
            let stripped: Option<Vec<ChatMessage>> = strip.then(|| {
                let mut cloned = self.msgs.clone();
                // Only this turn's reasoning can have caused the empty reply. Finished turns stay
                // as they were sent, so the engine can still reuse them.
                for m in cloned.iter_mut().skip(self.kept_reasoning_end()) {
                    m.reasoning_content = None;
                }
                cloned
            });
            let messages: &[ChatMessage] = stripped.as_deref().unwrap_or(&self.msgs);
            let (stream_tx, collector) = if self.firewall || self.c.tool_echo.is_some() {
                let (ftx, mut frx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
                let outer = self.tx.clone();
                let handle = tokio::spawn(async move {
                    let mut deltas = Vec::<String>::new();
                    while let Some(ev) = frx.recv().await {
                        match ev {
                            StreamEvent::ContentDelta { text } => deltas.push(text),
                            other => {
                                let _ = outer.send(other);
                            }
                        }
                    }
                    deltas
                });
                (ftx, Some(handle))
            } else {
                (self.tx.clone(), None)
            };
            let res_opt = {
                // Keep the tool schema fixed for the whole turn: mutating it mid-turn
                // invalidates the session prefix. The loop guard already blocks duplicate
                // calls at dispatch time.
                let tools: &[Value] = self.tools.as_ref();
                let mut cancelled = false;
                let res = tokio::select! {
                    biased;
                    _ = wait_turn_cancelled(&mut self.cancel_rx) => {
                        cancelled = true;
                        None
                    }
                    r = self.rt.basalt.stream_chat_with_options(
                        &self.model, round_thinking, messages, tools, &opts, stream_tx,
                    ) => Some(r),
                };
                if cancelled {
                    self.c.cancelled = true;
                }
                res
            };
            let buffered = match collector {
                Some(h) => h.await.unwrap_or_default(),
                None => Vec::new(),
            };
            let Some(res) = res_opt else {
                return Ok(None);
            };
            match res {
                Ok(mut c) => {
                    if let Some(err) = self.inline_completion_error(&c) {
                        match self
                            .recover_stream_error(err, round, &mut retry_state)
                            .await?
                        {
                            RoundRecovery::Continue => continue,
                            RoundRecovery::Cancelled => return Ok(None),
                            RoundRecovery::Fatal(e) => return Err(e),
                        }
                    }
                    let echo = self.c.tool_echo.take().is_some_and(|prev| {
                        c.tool_calls.is_empty() && c.content == prev && buffered.concat() == prev
                    });
                    if echo {
                    } else if !self.firewall {
                        self.send_held_back(&buffered);
                    } else if c.tool_calls.is_empty() && !c.content.trim().is_empty() {
                        let (cleaned, note) = crate::senses::firewall::scrub(&c.content);
                        if let Some(cleaned) = cleaned {
                            tracing::warn!(session_id = %self.sid, "proprioception firewall: {note}");
                            self.audit("proprioception_firewall", &note, "redacted", true, "");
                            c.content = cleaned;
                            let _ = self.tx.send(StreamEvent::ContentDelta {
                                text: c.content.clone(),
                            });
                        } else {
                            if note != "no leak" {
                                tracing::warn!(session_id = %self.sid, "proprioception firewall: {note}");
                                self.audit(
                                    "proprioception_firewall",
                                    &note,
                                    "fail_open",
                                    false,
                                    "",
                                );
                            }
                            self.send_held_back(&buffered);
                        }
                    } else {
                        self.send_held_back(&buffered);
                    }
                    return Ok(Some(c));
                }
                Err(e) => {
                    match self
                        .recover_stream_error(e, round, &mut retry_state)
                        .await?
                    {
                        RoundRecovery::Continue => continue,
                        RoundRecovery::Cancelled => return Ok(None),
                        RoundRecovery::Fatal(e) => return Err(e),
                    }
                }
            }
        }
    }
    /// Detect a completion that is actually an in-stream provider error (e.g. Barbatos
    /// reporting context overflow as assistant text over HTTP 200).
    fn inline_completion_error(&self, c: &TurnCompletion) -> Option<anyhow::Error> {
        crate::llm::client::classify_in_stream_error(
            "basalt",
            c.finish_reason.as_deref(),
            &c.content,
        )
        .map(anyhow::Error::new)
    }
    /// Shared recovery for transport errors and in-stream provider errors: context overflow
    /// compacts against the live context threshold and retries; other errors fall through to
    /// transient retry classification.
    async fn recover_stream_error(
        &mut self,
        e: anyhow::Error,
        round: usize,
        retry_state: &mut RoundRetryState,
    ) -> Result<RoundRecovery> {
        if is_context_overflow_error(&e) && !retry_state.overflow_tried {
            retry_state.overflow_tried = true;
            let base_end = self.base_len.min(self.msgs.len());
            let current_msg_tokens = estimate_messages_tokens(&self.msgs[..base_end]);
            let overflow_target = overflow_compact_target(
                self.compact_threshold.max(1),
                self.tool_schema_tokens,
                current_msg_tokens,
            );
            let saved = self.compact_on_overflow(overflow_target).await;
            if saved > 0 {
                self.c.record_compaction(saved);
                self.reason(format!(
                    "\n[Harness: context limit hit — compacted ~{} tokens and retrying round]\n",
                    saved / 4
                ));
                if let Some(digest) = self.rt.compact_orders_digest() {
                    self.msgs.push(user_message(harness_note(&digest)));
                }
                return Ok(RoundRecovery::Continue);
            }
        }
        match self.maybe_retry_error(&e, round, retry_state).await {
            Some(RoundErrorRetry::Continue) => Ok(RoundRecovery::Continue),
            Some(RoundErrorRetry::Cancelled) => Ok(RoundRecovery::Cancelled),
            None => Ok(RoundRecovery::Fatal(e)),
        }
    }
    async fn maybe_retry_error(
        &mut self,
        e: &anyhow::Error,
        round: usize,
        retry_state: &mut RoundRetryState,
    ) -> Option<RoundErrorRetry> {
        const MAX_RETRIES: u32 = 2;
        let has_images = self
            .msgs
            .iter()
            .any(|m| m.images.as_ref().is_some_and(|v| !v.is_empty()));
        if round == 0
            && has_images
            && !retry_state.image_fallback
            && !is_retryable_transient_error(e)
            && !is_context_overflow_error(e)
        {
            retry_state.image_fallback = true;
            let err: String = self.rt.scrub(&e.to_string()).chars().take(180).collect();
            for m in self.msgs.iter_mut() {
                m.images = None;
            }
            let model = self.model.clone();
            self.reason(format!(
                "\n[Harness: active model `{model}` rejected inline image payload ({err}) — retrying without inline image bytes]\n"
            ));
            self.msgs.push(user_message(harness_note(&format!(
                "[Harness note: the active model `{model}` could not accept the inline image payload ({err}). The uploaded image is saved on disk at the path noted in the previous user message. Let the user know clearly that `{model}` could not view the image directly (suggest switching to a vision-capable model like `qwen4-35b-a3b` or `nous/google/gemini-4-neon`, or inspect the file metadata/path if helpful).]"
            ))));
            return Some(RoundErrorRetry::Continue);
        }
        if is_retryable_transient_error(e) && !self.mp.is_cloud {
            let mut starting = self.rt.local_model_starting.subscribe();
            if *starting.borrow() {
                self.reason(
                    "\n[Your model is still starting. The answer follows as soon as it is \
                     ready.]\n"
                        .to_string(),
                );
                let cancelled = tokio::select! {
                    biased;
                    _ = wait_turn_cancelled(&mut self.cancel_rx) => true,
                    _ = starting.wait_for(|starting| !starting) => false,
                };
                if cancelled {
                    self.c.cancelled = true;
                    return Some(RoundErrorRetry::Cancelled);
                }
                return Some(RoundErrorRetry::Continue);
            }
        }
        if is_retryable_transient_error(e) && retry_state.transient_retries < MAX_RETRIES {
            retry_state.transient_retries += 1;
            let err: String = self.rt.scrub(&e.to_string()).chars().take(180).collect();
            tracing::warn!(
                session_id = %self.sid,
                model = %self.model,
                round,
                attempt = retry_state.transient_retries,
                max_attempts = MAX_RETRIES,
                error = %err,
                "transient LLM stall/error; retrying round automatically"
            );
            self.reason(format!(
                "\n[Harness: upstream request stalled or failed transiently ({err}) — retrying automatically ({}/{MAX_RETRIES})]\n",
                retry_state.transient_retries
            ));
            let delay = if cfg!(test) {
                50
            } else {
                1500 * (retry_state.transient_retries as u64)
            };
            let cancelled = tokio::select! {
                biased;
                _ = wait_turn_cancelled(&mut self.cancel_rx) => true,
                _ = tokio::time::sleep(std::time::Duration::from_millis(delay)) => false,
            };
            if cancelled {
                self.c.cancelled = true;
                return Some(RoundErrorRetry::Cancelled);
            }
            return Some(RoundErrorRetry::Continue);
        }
        None
    }
    fn record_round_completion(&mut self, resp: &TurnCompletion) {
        let c = &mut self.c;
        c.prompt_tokens += resp.prompt_tokens;
        c.peak_prompt_tokens = c.peak_prompt_tokens.max(resp.prompt_tokens);
        c.completion_tokens += resp.completion_tokens;
        let ctx = resp.prompt_tokens.saturating_add(resp.completion_tokens);
        if ctx > 0 {
            c.last_ctx_tokens = ctx;
        }
        c.cached_tokens += resp.cached_prompt_tokens;
        c.reasoning_tokens += resp.reasoning_tokens;
        c.kv_rollbacks += resp.kv_rollbacks;
        c.kv_reclaimed += resp.kv_tokens_reclaimed;
        c.kv_folds += resp.kv_folds;
        c.kv_saved += resp.kv_tokens_saved;
        c.tir_hops.extend(resp.tir_hops.iter().cloned());
        if resp.completion_tokens > 0 && resp.decode_elapsed_s > 0.0 {
            c.decode_tokens += resp.completion_tokens;
            c.decode_elapsed_s += resp.decode_elapsed_s;
        }
        if resp.decode_tok_s > 0.0 {
            c.last_decode_tok_s = resp.decode_tok_s;
        }
        if !resp.content.is_empty() {
            c.final_content = resp.content.clone();
        }
        if let Some(ok) = self
            .tracker
            .record_tir_hops(&resp.tir_hops, &self.scope_str)
        {
            self.c.saw_verify_cmd = true;
            self.c.last_verify_passed = ok;
        }
    }
    fn update_turn_telemetry(&self, resp: &TurnCompletion, round: usize) {
        let c = &self.c;
        let decode_tok_s = if c.decode_tokens > 0 && c.decode_elapsed_s > 0.0 {
            c.decode_tokens as f64 / c.decode_elapsed_s
        } else {
            c.last_decode_tok_s
        };
        self.rt.update_active_turn_telemetry(
            self.sid,
            ActiveTurnTelemetry {
                started_at: self.started_iso.clone(),
                model: self.model.clone(),
                prompt_preview: self.prompt_label.chars().take(100).collect(),
                rounds_completed: (round as u32).saturating_add(1),
                prompt_tokens: c.prompt_tokens,
                peak_prompt_tokens: c.peak_prompt_tokens,
                cached_prompt_tokens: c.cached_tokens,
                completion_tokens: c.completion_tokens,
                reasoning_tokens: c.reasoning_tokens,
                last_round_context_tokens: c.last_ctx_tokens,
                decode_tok_s,
                kv_rollbacks: c.kv_rollbacks,
                kv_folds: c.kv_folds,
                outer_compactions: c.outer_compactions,
                outer_compaction_tokens_saved: c.outer_compaction_saved,
                client_tool_calls: c.client_tools.saturating_add(resp.tool_calls.len() as u32),
                tir_hops: c.tir_hops.clone(),
            },
        );
    }
    /// Overflow compaction that keeps this turn's request. The round's temporary notes are
    /// set aside meanwhile: they are `user` messages, which compaction prefers to cut up to,
    /// so it could drop every recent tool result.
    async fn compact_on_overflow(&mut self, budget_tokens: usize) -> usize {
        let notes = self.msgs.split_off(self.base_len);
        let saved = self.compact_messages_with_tracked(budget_tokens);
        self.base_len = self.msgs.len();
        if saved > 0 {
            self.persist_compaction_snapshot(self.base_len).await;
        }
        self.msgs.extend(notes);
        saved
    }
    /// An empty reply cut off by a full context window cannot be fixed by asking again:
    /// compact the history so the next round has room. Returns false when the window was
    /// not the cause or nothing could be freed, leaving it to `handle_empty_reply`.
    async fn recover_full_window(&mut self, resp: &TurnCompletion, round: usize) -> bool {
        if self.c.full_window_compacted || round + 1 >= self.max_rounds {
            return false;
        }
        let window = self.live_context_window();
        let Some(budget) = full_window_message_budget(
            resp.prompt_tokens as usize,
            resp.completion_tokens as usize,
            window,
            self.compact_threshold,
            estimate_messages_tokens(&self.msgs),
        ) else {
            return false;
        };
        let saved = self.compact_on_overflow(budget).await;
        if saved == 0 {
            return false;
        }
        self.c.full_window_compacted = true;
        self.c.record_compaction(saved);
        let summary = format!(
            "context window full (prompt {} + completion {} of {window} tokens, round {round}, finish_reason={}); compacted ~{} tokens",
            resp.prompt_tokens,
            resp.completion_tokens,
            resp.finish_reason.as_deref().unwrap_or("none"),
            saved / 4
        );
        tracing::warn!(session_id = %self.sid, "{summary}");
        self.audit("context_window_compaction", &summary, "retry", true, "");
        self.reason(format!(
            "\n[Harness: context window full — compacted ~{} tokens and retrying]\n",
            saved / 4
        ));
        if self.c.tir_nudge.is_none() {
            self.c.tir_nudge = self.rt.compact_orders_digest();
        }
        true
    }
    async fn handle_empty_reply(
        &mut self,
        resp: &TurnCompletion,
        round: usize,
    ) -> Result<EmptyReplyAction> {
        let had_reasoning = !resp.reasoning.trim().is_empty();
        let after_tool = self.msgs.last().is_some_and(|m| m.role == "tool");
        let fr = resp.finish_reason.as_deref().unwrap_or("none");
        let detail = format!(
            "had_reasoning={had_reasoning} reasoning_tokens={} completion_tokens={}",
            resp.reasoning_tokens, resp.completion_tokens
        );
        if let Some(directive) =
            self.c
                .empty_retries
                .next_directive(crate::history::EmptyRetryContext {
                    has_more_rounds: round + 1 < self.max_rounds,
                    had_reasoning,
                    after_tool_result: after_tool,
                    active_model: &self.model,
                    base_thinking: self.thinking,
                    base_temp: self.opts.temperature,
                    is_tir: self.mp.is_tir,
                })
        {
            let next_thinking = directive.thinking_override.unwrap_or(self.thinking);
            let summary = format!(
                "empty_completion retry {}/{} (total {}/{}, round {}, model {}, reasoning_chars={}, finish_reason={}, post_tool={}, strip_prior_reasoning={}, thinking={}->{}, temp={}, disable_tir={})",
                self.c.empty_retries.consecutive,
                MAX_CONSECUTIVE_EMPTY_RETRIES,
                self.c.empty_retries.total,
                MAX_TOTAL_EMPTY_RETRIES_PER_TURN,
                round,
                self.model,
                resp.reasoning.len(),
                fr,
                after_tool,
                directive.strip_prior_reasoning,
                self.thinking.as_str(),
                next_thinking.as_str(),
                directive
                    .temperature_override
                    .map(|t| format!("{t:.2}"))
                    .unwrap_or_else(|| "default".to_string()),
                directive.disable_tir,
            );
            tracing::warn!(session_id = %self.sid, "{summary}");
            self.audit("empty_completion_retry", &summary, "retry", true, &detail);
            self.reason(format!(
                "\n[Harness: model stopped after thinking without a reply or tool call — retrying automatically (pass {}/{}) — effort={}, prior reasoning {}]\n",
                self.c.empty_retries.consecutive,
                MAX_CONSECUTIVE_EMPTY_RETRIES,
                next_thinking.as_str(),
                if directive.strip_prior_reasoning { "cleared" } else { "kept" },
            ));
            self.c.empty_retry = Some(directive);
            return Ok(EmptyReplyAction::Continue);
        }
        let summary = format!(
            "empty_completion stop after {} consecutive retries ({} total, round {}, model {}, reasoning_chars={}, finish_reason={}, post_tool={})",
            self.c.empty_retries.consecutive,
            self.c.empty_retries.total,
            round,
            self.model,
            resp.reasoning.len(),
            fr,
            after_tool,
        );
        tracing::warn!(session_id = %self.sid, "{summary}");
        self.audit("empty_completion_stop", &summary, "stop", false, &detail);
        let fallback = if had_reasoning {
            "[Modesty: the model stopped without producing a reply or tool call after automatic retries (reasoning-only output). Send a follow-up (e.g. \"Go on\") to continue.]"
        } else {
            "[Modesty: the model stopped without producing a reply or tool call after automatic retries. Send a follow-up to continue.]"
        }
        .to_string();
        self.save_shown_draft().await?;
        self.c.final_content = fallback.clone();
        let _ = self.tx.send(StreamEvent::ContentDelta {
            text: fallback.clone(),
        });
        let assistant = assistant_message(
            fallback,
            resp.reasoning.clone(),
            None,
            resp.tir_hops.clone(),
        );
        self.persist(&assistant).await?;
        self.msgs.push(assistant);
        Ok(EmptyReplyAction::Stop)
    }
    async fn handle_final_text_round(
        &mut self,
        assistant: ChatMessage,
        resp: &TurnCompletion,
        hit_tir_cap: bool,
        round: usize,
    ) -> Result<FinalTextAction> {
        let _ = resp;
        if hit_tir_cap && self.c.tir_continuations < 2 && round + 1 < self.max_rounds {
            self.persist(&assistant).await?;
            self.msgs.push(assistant);
            self.c.tir_continuations += 1;
            self.reason(format!(
                "\n[Harness: per-turn TIR budget reached — continuing automatically (pass {}/2) with fresh TIR budget]\n",
                self.c.tir_continuations
            ));
            self.c.tir_nudge = Some(
                "[Harness note: your per-turn TIR call budget has been refreshed. Continue from your prior findings and finish the remaining edits, tests, and final answer — do not re-read files you already inspected.]".to_string(),
            );
            return Ok(FinalTextAction::Continue);
        }
        if !self.c.cancelled
            && round + 1 < self.max_rounds
            && !self.c.final_content.trim().is_empty()
        {
            let failed: Vec<String> = self.c.failed_tool_names.iter().cloned().collect();
            let mut gate =
                self.tracker
                    .next_gate_nudge(&self.profile, self.fast_direct, &self.scope_str);
            if gate.is_none() && !self.minimal_mode {
                gate = self.tracker.next_epistemic_nudge(
                    &self.profile,
                    self.fast_direct,
                    &self.scope_str,
                    &self.c.final_content,
                    self.c.saw_verify_cmd && self.c.last_verify_passed,
                    &failed,
                );
            }
            if let Some((tag, nudge)) = gate {
                if !self.c.extra_tags.iter().any(|t| t == tag) {
                    self.c.extra_tags.push(tag.to_string());
                }
                let detail = format!(
                    "mutated_paths={} mutations_since_verify={} failed_tools={}",
                    self.tracker.mutated_paths.len(),
                    self.tracker.mutations_since_verify,
                    failed.len()
                );
                self.audit(
                    "turn_verify_gate",
                    &format!(
                        "Triggered bounded verification gate ({tag}) in scope '{}'",
                        self.scope_str
                    ),
                    "auto",
                    true,
                    &detail,
                );
                self.reason(format!(
                    "\n[Harness: double-checking work before finalizing ({tag})]\n"
                ));
                let claims = matches!(tag, "unbacked_verify_claim" | "accounting_uncomputed_math")
                    || claims_unbacked_verification(&assistant.content.to_ascii_lowercase());
                self.hold_draft(assistant, claims);
                self.c.tir_nudge = Some(format!("{nudge}\n{}", draft_note(claims)));
                return Ok(FinalTextAction::Continue);
            }
            if !self.minimal_mode && self.run_completeness_critic(&failed, round).await? {
                self.hold_draft(assistant, false);
                self.c.tir_nudge = Some(format!(
                    "[Harness completeness check: review every part of the user's request, any tool errors, and modified files. Fill any missed requirement or clearly disclose what remains open before concluding.]\n{}",
                    draft_note(false)
                ));
                return Ok(FinalTextAction::Continue);
            }
        }
        let mut assistant = assistant;
        if self.join_shown_draft(&mut assistant) {
            self.c.final_content = assistant.content.clone();
        }
        if !self.c.cancelled && !self.c.final_content.trim().is_empty() {
            if let Some(notice) = self.tracker.final_unverified_notice(
                &self.profile,
                self.fast_direct,
                &self.c.final_content,
            ) {
                if !self.c.extra_tags.iter().any(|t| t == "unverified_notice") {
                    self.c.extra_tags.push("unverified_notice".to_string());
                }
                let detail = format!(
                    "mutated_paths={} mutations_since_verify={} last_verify_failed={}",
                    self.tracker.mutated_paths.len(),
                    self.tracker.mutations_since_verify,
                    self.tracker.last_verify_failed
                );
                self.audit(
                    "turn_verify_gate",
                    &format!(
                        "Final reply left changes unverified in scope '{}'; appended notice",
                        self.scope_str
                    ),
                    "auto",
                    false,
                    &detail,
                );
                assistant.content.push_str(&notice);
                self.c.final_content.push_str(&notice);
                let _ = self.tx.send(StreamEvent::ContentDelta { text: notice });
            }
        }
        self.persist(&assistant).await?;
        self.msgs.push(assistant);
        Ok(FinalTextAction::Done)
    }
    async fn run_completeness_critic(&mut self, failed: &[String], round: usize) -> Result<bool> {
        let always = std::env::var("MODESTY_CRITIC_ALWAYS")
            .ok()
            .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
        let warranted = always
            || self.has_goal
            || self.has_plan
            || (self.tracker.mutated_paths.len() >= 3 && !self.c.saw_verify_cmd);
        if !(self.profile.run_critic_on_deep_loop
            && warranted
            && !self.fast_direct
            && self.tracker.critic_nudges_used == 0
            && self.tracker.auto_verify_nudges_used == 0
            && (round >= 2 || self.tracker.mutated_paths.len() >= 3)
            && self.semantic_decision_checks_enabled())
        {
            return Ok(false);
        }
        let Some((false, decision_id)) = self
            .rt
            .decision
            .audit_turn_completeness(
                self.prompt_label,
                &self.c.final_content,
                &self.tracker.mutated_paths,
                failed,
                self.sid,
            )
            .await
        else {
            return Ok(false);
        };
        self.tracker.critic_nudges_used = 1;
        self.tracker.auto_verify_nudges_used = 1;
        if !self.c.extra_tags.iter().any(|t| t == "critic_nudged") {
            self.c.extra_tags.push("critic_nudged".to_string());
        }
        self.audit(
            "turn_completeness_critic",
            &format!("Independent critic flagged incomplete reply (decision_id={decision_id})"),
            "auto",
            true,
            "bounded 1-round completeness check triggered",
        );
        self.reason(
            "\n[Harness: independent completeness review requested a quick double-check]\n"
                .to_string(),
        );
        Ok(true)
    }
    async fn prepare_guarded_calls(
        &mut self,
        resp: &TurnCompletion,
    ) -> Vec<(ToolCall, String, Option<String>)> {
        if !resp.content.trim().is_empty()
            && resp.content.len() <= 256
            && !resp.tool_calls.is_empty()
        {
            self.c.tool_echo = Some(resp.content.clone());
        }
        let fr = resp.finish_reason.clone();
        let mut guarded = Vec::with_capacity(resp.tool_calls.len());
        let same_words = self.c.loop_guard.note_assistant_preamble(&resp.content);
        let mut blocked_repeat = false;
        for raw in &resp.tool_calls {
            let wire_name = raw.name.clone();
            let norm = tool_adapt::normalize_tool_call(raw);
            let trimmed = norm.arguments.trim();
            let parsed = if trimmed.is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str::<Value>(trimmed)
            };
            let block = match parsed {
                Ok(args) if args.is_object() => {
                    let plugin_read_only = {
                        let reg = self.rt.plugins.lock().await;
                        crate::runtime::resolve_plugin_call_target(&reg, &norm.name, &args)
                            .map(|t| t.read_only)
                    };
                    let bm = self
                        .c
                        .loop_guard
                        .check_call(&norm.name, &args, plugin_read_only);
                    blocked_repeat |= bm.is_some();
                    bm
                }
                _ => {
                    self.c.loop_guard.record_malformed_call(&norm.name);
                    let fr = fr.as_deref().unwrap_or("unknown");
                    Some(format!(
                        "Error: malformed or truncated JSON arguments for tool '{}' (finish_reason={fr}). Retry with valid JSON or split large edits into smaller calls.",
                        norm.name
                    ))
                }
            };
            guarded.push((raw.clone(), wire_name, block));
        }
        if blocked_repeat {
            self.reason("\n[Harness: loop guard blocked a repeated call]\n".to_string());
            self.c.tir_nudge = Some(
                "[Harness note: a repeated call was not run; its message says why. Do not make that exact call again. Any different call is fine, also with the same tool. If the work is finished, give your final reply.]".to_string(),
            );
        } else if same_words {
            self.c.tir_nudge = Some(
                "[Harness note: your last messages all opened with the same words. Keep working, without repeating them.]".to_string(),
            );
        }
        guarded
    }
    async fn execute_waves(
        &mut self,
        guarded: Vec<(ToolCall, String, Option<String>)>,
        descriptors: Vec<BatchCallDescriptor>,
        round_verify_passed: bool,
    ) -> BatchExecutionReport<ToolExecResult> {
        let waves = parallel_tools::plan_tool_batch_waves(&descriptors);
        let total = guarded.len();
        let pending_paths: PendingApprovalPaths =
            Arc::new(std::sync::Mutex::new((Vec::new(), false)));
        let max_conc = self.rt.config.max_parallel_tool_calls.max(1);
        let timeout_secs = self.rt.config.tool_call_timeout_secs.max(1);
        let (rt, sid) = (self.rt, self.sid);
        let scope = self.active_scope.as_ref();
        let scope_name_ref = self.scope_name.as_deref();
        let tx_ref = &self.tx;
        let tools_slice = self.tools.as_ref();
        let model = self.model.as_str();
        let thinking = self.thinking;
        let turn_id = self.turn_id.as_str();
        let turn_label = self.turn_label.as_str();
        let turn_goal = self
            .msgs
            .iter()
            .rev()
            .find(|m| m.role == "user" && m.content.trim() != "[continued after approval]")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let turn_goal_ref = turn_goal.as_str();
        let cp_flag_base = Arc::clone(&self.cp_created);
        let cp_lock_base = Arc::clone(&self.cp_lock);
        parallel_tools::execute_waves_cancellable(
            &waves,
            total,
            max_conc,
            &mut self.cancel_rx,
            |idx| {
                let (raw_tc, wire_name, loop_block_msg) = guarded[idx].clone();
                let desc = descriptors[idx].clone();
                let pending_state = Arc::clone(&pending_paths);
                let cp_flag = Arc::clone(&cp_flag_base);
                let cp_lock = Arc::clone(&cp_lock_base);
                async move {
                    let env = ToolCallEnv {
                        rt,
                        session_id: sid,
                        turn_goal: turn_goal_ref,
                        scope_ref: scope,
                        scope_name_ref,
                        tx_ref,
                        tools_slice,
                        model_ref: model,
                        active_thinking: thinking,
                        round_verify_passed,
                        cp_flag: &cp_flag,
                        cp_lock: &cp_lock,
                        turn_id_ref: turn_id,
                        turn_label_ref: turn_label,
                    };
                    execute_wave_call(
                        &env,
                        &raw_tc,
                        wire_name,
                        loop_block_msg,
                        &desc,
                        &pending_state,
                        timeout_secs,
                    )
                    .await
                }
            },
            |serial_idx, res| {
                if matches!(res, ToolExecResult::Pending { .. }) {
                    let d = &descriptors[serial_idx];
                    let mut st = pending_paths.lock().unwrap_or_else(|e| e.into_inner());
                    match d.mutability {
                        ToolMutability::FileWrite => st.0.push(d.target_path.clone()),
                        ToolMutability::GlobalSideEffect => st.1 = true,
                        ToolMutability::ReadOnly => {}
                    }
                }
            },
        )
        .await
    }
    async fn run_tool_round(
        &mut self,
        resp: &TurnCompletion,
        round: usize,
    ) -> Result<ToolRoundResult> {
        let round_verify_passed = self.c.last_verify_passed;
        let guarded = self.prepare_guarded_calls(resp).await;
        let descriptors = tool_waves::describe_guarded_calls(self.rt, &guarded).await;
        if let Some((call, _, _)) = guarded.first() {
            let detail = tool_waves::tool_call_detail(self.rt, call).unwrap_or_default();
            let doing = format!("{} {detail}", tool_adapt::normalize_tool_call(call).name);
            self.rt.note_turn_step(self.activity.as_ref(), &doing).await;
        }
        let report = self
            .execute_waves(guarded, descriptors, round_verify_passed)
            .await;
        self.apply_wave_outcomes(report, &resp.tool_calls, round)
            .await
    }
    async fn apply_wave_outcomes(
        &mut self,
        report: BatchExecutionReport<ToolExecResult>,
        pending: &[ToolCall],
        round: usize,
    ) -> Result<ToolRoundResult> {
        let mut paused = false;
        let mut round_mutated = false;
        for (slot_idx, outcome) in report.outcomes.into_iter().enumerate() {
            match outcome {
                CallSlotOutcome::Completed(res) => {
                    self.c.client_tools += 1;
                    let name = match &res {
                        ToolExecResult::Executed { tc, .. } | ToolExecResult::Denied { tc, .. } => {
                            Some(tc.name.as_str())
                        }
                        ToolExecResult::Pending { approval } => approval.tool_name.as_deref(),
                    };
                    // With TIR off there is nothing to bypass, so count nothing: otherwise
                    // every tool-heavy turn is tagged `tir_bypass_burst`.
                    if self.mp.is_tir && name.is_some_and(modesty_rsi::is_tir_bypass_candidate_tool)
                    {
                        self.c.bypass_candidates += 1;
                    }
                    match res {
                        ToolExecResult::Executed {
                            tc,
                            wire_name,
                            outcome,
                            verified_diff,
                            verify_state_update,
                        } => {
                            self.record_executed_tool(
                                tc,
                                wire_name,
                                outcome,
                                verified_diff,
                                verify_state_update,
                                &mut round_mutated,
                            )
                            .await?;
                        }
                        ToolExecResult::Denied {
                            tc,
                            wire_name,
                            outcome,
                        } => self.record_denied_tool(tc, wire_name, outcome).await?,
                        ToolExecResult::Pending { approval } => {
                            let _ = self.tx.send(StreamEvent::ToolCallPending { approval });
                            paused = true;
                        }
                    }
                }
                CallSlotOutcome::Cancelled => {
                    self.record_unexecuted_tool(
                        &pending[slot_idx],
                        "cancelled",
                        "[cancelled: turn stopped while tool call was in flight]",
                    )
                    .await;
                }
                CallSlotOutcome::NotRun => {
                    self.record_unexecuted_tool(
                        &pending[slot_idx],
                        "not_run",
                        "[not executed: turn cancelled before tool call started]",
                    )
                    .await;
                }
            }
        }
        if !report.cancelled
            && !paused
            && self.rt.config.resource_meter_enabled
            // Only near the end, where the line asks for something. Sent after every round it
            // made Glimmer stop: it answered the line instead of going on with the task.
            && self.max_rounds.saturating_sub(round + 1) <= METER_LAST_ROUNDS
            && self.msgs.last().is_some_and(|m| m.role == "tool")
        {
            let est = estimate_messages_tokens(&self.msgs).saturating_add(self.tool_schema_tokens);
            let meter = format_turn_resource_meter(
                round + 1,
                self.max_rounds,
                self.started_at.elapsed(),
                self.c.last_ctx_tokens,
                est,
            );
            // Do NOT mutate the tool message content: it is already persisted
            // and appended verbatim to future prompts. Queue the meter for the
            // next round's transient ephemeral tail instead.
            self.pending_resource_meter = Some(meter);
        }
        Ok(ToolRoundResult {
            cancelled: report.cancelled,
            paused_for_approval: paused,
        })
    }
    async fn record_executed_tool(
        &mut self,
        tc: ToolCall,
        wire_name: String,
        mut outcome: EffectOutcome,
        verified_diff: bool,
        verify_state_update: Option<VerifyStateUpdate>,
        round_mutated: &mut bool,
    ) -> Result<()> {
        if !matches!(outcome.status.as_str(), "loop_blocked" | "deferred") {
            // Before any hint is added below, so that only the tool's own words count.
            let args = serde_json::from_str(tc.arguments.trim()).unwrap_or_else(|_| json!({}));
            self.c
                .loop_guard
                .note_result(&tc.name, &args, outcome.ok, &outcome.output);
        }
        let verify_state_update = verify_state_update.or_else(|| {
            let command = terminal_command(&tc)?;
            let runs_it =
                |part: &str| command_exercises_mutated_path(part, &self.tracker.mutated_paths);
            if !runs_it(&command) {
                return None;
            }
            let passed =
                modesty_effects::result_of(&command, outcome.ok, &outcome.output, runs_it)?;
            Some(if passed {
                VerifyStateUpdate::VerifyPassed
            } else {
                VerifyStateUpdate::VerifyFailed
            })
        });
        // `cargo test &` exits 0 before the tests do, so it has proved nothing yet.
        let verify_state_update = verify_state_update.filter(|v| {
            !matches!(v, VerifyStateUpdate::VerifyPassed)
                || !outcome.output.contains(modesty_effects::STILL_RUNNING_NOTE)
        });
        if let Some(v) = verify_state_update {
            // `sed -i … && bash check.sh` changes files as well as checking them.
            if !matches!(v, VerifyStateUpdate::Mutated(_)) {
                let changed = terminal_command(&tc).map(|c| shell_changed_paths(&c));
                if let Some(paths) = changed.filter(|p| !p.is_empty()) {
                    self.c.mutated = true;
                    self.tracker.record_mutation(&paths, false);
                }
            }
            match v {
                VerifyStateUpdate::Mutated(paths) => {
                    *round_mutated = true;
                    self.c.mutated = true;
                    self.c.last_verify_passed = false;
                    self.tracker
                        .record_mutation(&paths, tc.name == "write_file");
                }
                VerifyStateUpdate::VerifyPassed => {
                    self.c.saw_verify_cmd = true;
                    if !*round_mutated {
                        self.c.last_verify_passed = true;
                        self.tracker.record_verify_outcome(true);
                    }
                }
                VerifyStateUpdate::VerifyFailed => {
                    self.c.saw_verify_cmd = true;
                    self.c.last_verify_passed = false;
                    self.tracker.record_verify_outcome(false);
                }
            }
        }
        if outcome.ok && tc.name == "file_attach" {
            if let Some((p, _)) = extract_file_attach_path(&tc) {
                self.tracker.record_attach(&p);
            }
        }
        if outcome.ok
            && matches!(
                tc.name.as_str(),
                "edit_file" | "write_file" | "apply_verified_diff"
            )
        {
            self.c.mutated = true;
        }
        if !outcome.ok {
            self.c.tool_error_count = self.c.tool_error_count.saturating_add(1);
            self.c.failed_tool_names.insert(tc.name.clone());
            let matching = self
                .rt
                .rsi
                .query_episodic_reflexes(
                    &self.scope_str,
                    self.no_rsi_export,
                    Some(&tc.name),
                    (!self.repo_key.is_empty()).then_some(self.repo_key.as_str()),
                    2,
                )
                .unwrap_or_default();
            let unseen: Vec<_> = matching
                .into_iter()
                .filter(|r| {
                    !self.c.injected_reflex_ids.contains(&r.id)
                        && !self.c.created_reflex_ids.contains(&r.id)
                })
                .collect();
            if let Some(hint) = super::turn_setup::format_reflex_hint_block(&unseen) {
                for r in &unseen {
                    self.c.injected_reflex_ids.push(r.id.clone());
                }
                outcome.output.push('\n');
                outcome.output.push_str(&hint);
            }
            if self.rt.config.rsi_enabled
                && should_record_rsi_for_scope(self.active_scope.as_ref())
                && !matches!(outcome.status.as_str(), "loop_blocked" | "deferred")
                && matches!(
                    tc.name.as_str(),
                    "edit_file"
                        | "sys_probe"
                        | "read_file"
                        | "search_files"
                        | "fs_inspect"
                        | "terminal"
                        | "write_file"
                        | "apply_verified_diff"
                )
            {
                let (err_sig, hint_text) = classify_tool_error_reflex(&tc.name, &outcome.output);
                let redactor_snap = self
                    .rt
                    .redactor
                    .read()
                    .map(|r| r.clone())
                    .unwrap_or_else(|_| modesty_secrets::SecretRedactor::default_patterns());
                if let Ok(rfx) = self.rt.rsi.upsert_episodic_reflex(
                    &modesty_rsi::EpisodicReflexUpsert {
                        scope: self.scope_str.clone(),
                        tool_name: tc.name.clone(),
                        repo_key: self.repo_key.clone(),
                        signal: "tool_error".to_string(),
                        error_signature: err_sig.clone(),
                        hint_text,
                    },
                    &redactor_snap,
                ) {
                    self.c.created_reflex_ids.insert(rfx.id);
                }
                self.c.last_failed_tool_hint = Some((tc.name.clone(), err_sig));
            }
        } else {
            if self.c.failed_tool_names.remove(&tc.name) {
                self.c.tool_recovery_count = self.c.tool_recovery_count.saturating_add(1);
            }
            if self.c.pending_reflex_hint.is_none()
                && matches!(
                    tc.name.as_str(),
                    "edit_file" | "sys_probe" | "read_file" | "search_files" | "fs_inspect"
                )
            {
                let matching = self
                    .rt
                    .rsi
                    .query_episodic_reflexes(
                        &self.scope_str,
                        self.no_rsi_export,
                        Some(&tc.name),
                        (!self.repo_key.is_empty()).then_some(self.repo_key.as_str()),
                        2,
                    )
                    .unwrap_or_default();
                let unseen: Vec<_> = matching
                    .into_iter()
                    .filter(|r| {
                        !self.c.injected_reflex_ids.contains(&r.id)
                            && !self.c.created_reflex_ids.contains(&r.id)
                    })
                    .collect();
                if let Some(hint) = super::turn_setup::format_reflex_hint_block(&unseen) {
                    for r in &unseen {
                        self.c.injected_reflex_ids.push(r.id.clone());
                    }
                    self.c.pending_reflex_hint = Some(hint);
                }
            }
        }
        if verified_diff {
            self.c.diff_verified = true;
        }
        if !matches!(outcome.status.as_str(), "loop_blocked" | "deferred")
            && !is_failed_check(&tc, outcome.ok)
        {
            if let Some(warn) =
                self.c
                    .loop_guard
                    .record_after_exec(&tc.name, outcome.ok, &outcome.output)
            {
                outcome.output.push_str(&warn);
                self.c.tir_nudge = Some(format!(
                    "[Harness note: `{}` failed repeatedly with the same error and was disabled for this turn. Switch to a different tool or answer the user directly.]",
                    tc.name
                ));
            }
        }
        let overlap = self.note_changed_files(&tc, outcome.ok).await;
        outcome.output =
            offload_large_tool_output(&self.data_dir, self.sid, &tc.name, &outcome.output);
        if let Some(note) = overlap {
            outcome.output.push_str("\n\n");
            outcome.output.push_str(&note);
        }
        // A background task of this chat that ended since the last result is reported here.
        if let Some(note) = self.rt.bg_tasks.take_finished_notices(self.sid).await {
            outcome.output.push_str(&note);
        }
        self.send_tool_executed(&tc, &outcome);
        if tc.name == "file_attach" && outcome.ok {
            self.emit_file_attached(&tc);
        }
        let images = match tc.name.as_str() {
            _ if !outcome.ok => None,
            "view_image" => attach_viewed_picture(&mut outcome.output).await,
            _ => extract_tool_result_images(&outcome.output, &self.data_dir),
        };
        let msg = tool_message(tc.id, wire_name, outcome.output, images);
        self.persist(&msg).await?;
        self.msgs.push(msg);
        Ok(())
    }
    /// Record what a finished call changed. Returns a note when another running chat has changed
    /// the same file.
    async fn note_changed_files(&mut self, tc: &ToolCall, ok: bool) -> Option<String> {
        self.activity.as_ref().filter(|_| ok)?;
        let args: Value = serde_json::from_str(tc.arguments.trim()).ok()?;
        let paths = changed_files(&self.rt.config.cwd, &tc.name, &args);
        self.rt
            .note_changed_files(
                self.sid,
                self.activity.as_mut(),
                self.active_scope.as_ref(),
                paths,
            )
            .await
    }
    fn emit_file_attached(&self, tc: &ToolCall) {
        let Some((path, label)) = extract_file_attach_path(tc) else {
            return;
        };
        let expanded = ModestyConfig::expand_path(&path);
        let canon = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        let path = canon.to_string_lossy().to_string();
        let p = std::path::Path::new(&path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let _ = self.tx.send(StreamEvent::FileAttached {
            path: path.clone(),
            label,
            name,
            size,
        });
    }
    async fn record_denied_tool(
        &mut self,
        tc: ToolCall,
        wire_name: String,
        outcome: EffectOutcome,
    ) -> Result<()> {
        let _ = self
            .c
            .loop_guard
            .record_after_exec(&tc.name, false, &outcome.output);
        self.send_tool_executed(&tc, &outcome);
        let msg = tool_message(
            tc.id,
            wire_name,
            format!("DENIED: {}", outcome.output),
            None,
        );
        self.persist(&msg).await?;
        self.msgs.push(msg);
        Ok(())
    }
    async fn record_unexecuted_tool(&mut self, tc: &ToolCall, status: &str, msg: &str) {
        let outcome = EffectOutcome {
            ok: false,
            status: status.to_string(),
            output: msg.to_string(),
            audit_id: Uuid::new_v4().to_string(),
        };
        self.send_tool_executed(tc, &outcome);
        let closed = tool_message(tc.id.clone(), tc.name.clone(), msg.to_string(), None);
        let _ = self.persist(&closed).await;
        self.msgs.push(closed);
    }
}

/// A check that fails again while it is being fixed is work, not a tool that is stuck.
pub(crate) fn is_failed_check(tc: &ToolCall, ok: bool) -> bool {
    !ok && terminal_command(tc).is_some_and(|c| modesty_effects::is_verification_command(&c))
}
fn terminal_command(tc: &ToolCall) -> Option<String> {
    if !matches!(tc.name.as_str(), "terminal" | "exec_command") {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(tc.arguments.trim()).ok()?;
    Some(args.get("command")?.as_str()?.to_string())
}
fn classify_tool_error_reflex(tool_name: &str, output: &str) -> (String, String) {
    let lower = output.to_ascii_lowercase();
    let first_line: String = output
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("tool_error")
        .chars()
        .take(120)
        .collect();
    match tool_name {
        "edit_file" => {
            if lower.contains("old_str not found") {
                (
                    "old_str_not_found".to_string(),
                    "Call read_file on the target line range first and copy exact verbatim lines for old_str.".to_string(),
                )
            } else if lower.contains("old_str must not be empty") {
                (
                    "empty_old_str".to_string(),
                    "Pass non-empty exact old_str from read_file when calling edit_file.".to_string(),
                )
            } else {
                (
                    first_line,
                    "Verify the file path and exact snippet with read_file before calling edit_file.".to_string(),
                )
            }
        }
        "sys_probe" => (
            if lower.contains("unsupported sys_probe") || lower.contains("probe=") {
                "unsupported_probe".to_string()
            } else {
                first_line
            },
            "Call sys_probe with valid JSON {\"probe\": \"git_branch\", \"target\": \".\"} without leading colons.".to_string(),
        ),
        "read_file" => {
            if lower.contains("is a directory") {
                (
                    "is_a_directory".to_string(),
                    "Do not pass a directory to read_file; use search_files or terminal ls instead.".to_string(),
                )
            } else if lower.contains("/sys/") || lower.contains("/proc/") {
                (
                    "proc_or_sys_path".to_string(),
                    "For /sys/ or /proc/ paths, use terminal (cat/head) or sys_probe instead of read_file.".to_string(),
                )
            } else {
                (
                    first_line,
                    "Check path existence with search_files before calling read_file.".to_string(),
                )
            }
        }
        "search_files" => (
            if lower.contains("pattern") || lower.contains("glob") {
                "missing_pattern_or_glob".to_string()
            } else {
                first_line
            },
            "Pass a non-empty `pattern` or `glob` (and optional `path`) when calling search_files.".to_string(),
        ),
        "fs_inspect" => (
            if lower.contains("/sys/") || lower.contains("/proc/") {
                "proc_or_sys_path".to_string()
            } else {
                first_line
            },
            "Use terminal or sys_probe for /sys/ and /proc/ paths; use fs_inspect only inside workspace roots.".to_string(),
        ),
        _ => (
            first_line,
            format!(
                "Avoid repeating identical failing {tool_name} arguments; adjust parameters or switch tools."
            ),
        ),
    }
}
