mod approval;
mod fast_paths;
mod finalize;
mod message;
mod policy;
mod round_loop;
mod shell_reads;
#[cfg(test)]
mod tests;
mod tool_waves;
mod turn_setup;
use crate::config::{OutputMode, ThinkingLevel};
use crate::events::StreamEvent;
use crate::runtime::added_messages::AddedMessage;
use crate::runtime::other_work::TurnActivity;
use crate::runtime::ModestyRuntime;
use crate::store::ChatMessage;
use anyhow::Result;
use chrono::Utc;
pub(crate) use fast_paths::is_trivial_greeting_or_phatic;
pub(crate) use fast_paths::{attach_viewed_picture, fold_earlier_in_turn_images};
#[cfg(test)]
pub(super) use fast_paths::{is_direct_vision_inspect_prompt, strip_attached_image_markers};
pub(crate) use message::harness_note;
use modesty_rsi::TurnTrace;
#[cfg(test)]
pub(crate) use policy::{
    adaptive_reasoning_budget_cap, adaptive_reasoning_budget_cap_with, format_turn_resource_meter,
    is_likely_mutating_shell_cmd, should_emit_tir_bypass_nudge, tir_cap_reached, TurnVerifyTracker,
};
#[cfg(test)]
pub(crate) use policy::{
    command_exercises_mutated_path, is_verifiable_code_path, is_verification_command,
    tir_read_advice,
};
pub(crate) use policy::{
    effective_compact_target, effective_compact_threshold, format_subagent_resource_meter,
    full_window_message_budget, overflow_compact_target, shell_changed_files,
};
pub(crate) use round_loop::is_failed_check;
pub(crate) use shell_reads::{is_read_only_shell_cmd, is_waiting_shell_cmd};
use tokio::sync::mpsc::UnboundedSender;
use turn_setup::{prepare_runner, TurnStartParams};
use uuid::Uuid;

/// Optional per-turn model, thinking level, token-cap, and output-mode overrides.
#[derive(Debug, Default, Clone)]
pub struct TurnOverrides {
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    pub max_tokens: Option<u32>,
    pub output_mode: Option<OutputMode>,
    /// The user started this turn in one of their own apps, so it may be told what their other
    /// chats are doing. Leave it off for everybody else: peers, bots, webhooks, scripts.
    pub from_own_app: bool,
    /// The computer where the user wrote the message, when it is not the one Modesty runs on.
    pub written_from: Option<String>,
}

type SteeringInbox = tokio::sync::mpsc::Receiver<(String, tokio::sync::oneshot::Sender<()>)>;
impl ModestyRuntime {
    /// A turn from the TUI. What comes in through `inbox` meanwhile joins it.
    pub async fn run_steerable_turn(
        &self,
        sid: &str,
        text: &str,
        images: Option<Vec<String>>,
        tx: UnboundedSender<StreamEvent>,
        mut inbox: SteeringInbox,
    ) -> Result<TurnTrace> {
        let hand_over = async {
            while let Some((text, receipt)) = inbox.recv().await {
                let message = AddedMessage {
                    text,
                    images: None,
                    receipt: Some(receipt),
                };
                self.hand_to_turn(sid, message);
            }
            std::future::pending::<()>().await;
        };
        let overrides = TurnOverrides {
            from_own_app: true,
            ..TurnOverrides::default()
        };
        tokio::select! {
            biased;
            result = self.run_turn_with_overrides(sid, text, images, overrides, tx) => result,
            () = hand_over => Err(anyhow::anyhow!("the steering inbox ended the turn")),
        }
    }

    pub async fn run_turn(
        &self,
        session_id: &str,
        user_text: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_with_images(session_id, user_text, None, tx)
            .await
    }
    pub async fn run_turn_with_images(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_with_overrides(session_id, user_text, images, TurnOverrides::default(), tx)
            .await
    }
    pub async fn run_turn_with_overrides(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        overrides: TurnOverrides,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_inner(TurnStartParams {
            session_id,
            prompt_label: user_text,
            images,
            model_override: overrides.model,
            thinking_override: overrides.thinking,
            max_tokens_override: overrides.max_tokens,
            output_mode_override: overrides.output_mode,
            from_own_app: overrides.from_own_app,
            written_from: overrides.written_from,
            tx,
        })
        .await
    }
    pub async fn continue_turn(
        &self,
        session_id: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let (_turn_lock, _active_guard, cancel_rx) = self.acquire_session_turn(session_id).await;
        self.run_rounds(
            TurnStartParams {
                session_id,
                prompt_label: "[continued after approval]",
                images: None,
                model_override: None,
                thinking_override: None,
                max_tokens_override: None,
                output_mode_override: None,
                from_own_app: false,
                written_from: None,
                tx,
            },
            cancel_rx,
        )
        .await
    }
    async fn run_turn_inner(&self, mut params: TurnStartParams<'_>) -> Result<TurnTrace> {
        let (_turn_lock, _active_guard, cancel_rx) =
            self.acquire_session_turn(params.session_id).await;
        self.effects.lift_refusals(params.session_id);
        let images_filtered = params.images.take().filter(|v| !v.is_empty());
        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: params.prompt_label.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: images_filtered.clone(),
            tir_hops: None,
        };
        self.sessions
            .append_message(params.session_id, &user_msg)
            .await?;
        params.images = images_filtered;
        self.run_rounds(params, cancel_rx).await
    }
    async fn run_rounds(
        &self,
        params: TurnStartParams<'_>,
        cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<TurnTrace> {
        if let Some(reply) = self
            .slash_command_pre_async(params.session_id, params.prompt_label)
            .await
        {
            return self
                .finish_slash_command_turn(params.session_id, params.prompt_label, reply, params.tx)
                .await;
        }
        let resumed = params.prompt_label == "[continued after approval]";
        let ask = (!resumed).then_some(params.prompt_label);
        let (activity, end) = self
            .begin_turn_activity(params.session_id, ask, params.from_own_app)
            .await;
        let result = self.run_recorded_rounds(params, cancel_rx, activity).await;
        let outcome = match &result {
            Ok((_, true)) => "approval",
            Ok((trace, false)) => trace.outcome_status.as_str(),
            Err(_) => "error",
        };
        end.finish(outcome).await;
        result.map(|(trace, _)| trace)
    }
    /// Returns the trace, and whether the turn stopped to wait for an approval.
    async fn run_recorded_rounds(
        &self,
        params: TurnStartParams<'_>,
        cancel_rx: tokio::sync::watch::Receiver<bool>,
        activity: Option<TurnActivity>,
    ) -> Result<(TurnTrace, bool)> {
        let mut runner = prepare_runner(self, params, cancel_rx, activity).await?;
        let rounds = runner.execute_rounds().await;
        // After a stop or an error too: the user sees these messages in the chat. While a call
        // waits for an approval nothing may come between it and its result.
        if !runner.c.paused_for_approval {
            runner.save_shown_draft().await?;
            runner.read_added_messages().await?;
        }
        rounds?;
        runner.run_final_summary_turn().await;
        let paused = runner.c.paused_for_approval;
        Ok((runner.finalize().await?, paused))
    }
    async fn finish_slash_command_turn(
        &self,
        session_id: &str,
        prompt_label: &str,
        reply: String,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let assistant_msg =
            message::assistant_message(reply.clone(), String::new(), None, Vec::new());
        let _ = self
            .sessions
            .append_message(session_id, &assistant_msg)
            .await;
        let _ = tx.send(StreamEvent::ContentDelta {
            text: reply.clone(),
        });
        let trace = TurnTrace {
            id: Uuid::new_v4().to_string(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            model: "slash-command".to_string(),
            prompt_preview: prompt_label.chars().take(120).collect(),
            response_preview: reply.chars().take(120).collect(),
            tir_bypass_candidates: Some(0),
            outcome_status: "success".to_string(),
            ..Default::default()
        };
        let _ = tx.send(StreamEvent::Done {
            trace: trace.clone(),
        });
        Ok(trace)
    }
}
