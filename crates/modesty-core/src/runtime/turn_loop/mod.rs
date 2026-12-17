mod approval;
mod fast_paths;
mod finalize;
mod message;
mod policy;
mod round_loop;
#[cfg(test)]
mod tests;
mod tool_waves;
mod turn_setup;
use crate::config::ThinkingLevel;
use crate::events::StreamEvent;
use crate::runtime::ModestyRuntime;
use crate::store::ChatMessage;
use anyhow::Result;
use chrono::Utc;
#[cfg(test)]
pub(crate) use fast_paths::is_trivial_greeting_or_phatic;
#[cfg(test)]
pub(super) use fast_paths::{is_direct_vision_inspect_prompt, strip_attached_image_markers};
use modesty_rsi::TurnTrace;
pub(crate) use policy::format_subagent_resource_meter;
#[cfg(test)]
pub(crate) use policy::{
    adaptive_reasoning_budget_cap, adaptive_reasoning_budget_cap_with, effective_compact_threshold,
    format_turn_resource_meter, is_likely_mutating_shell_cmd, should_emit_tir_bypass_nudge,
    tir_cap_reached, TurnVerifyTracker,
};
#[cfg(test)]
pub(super) use policy::{is_verifiable_code_path, is_verification_command, tir_read_advice};
use tokio::sync::mpsc::UnboundedSender;
use turn_setup::prepare_runner;
use uuid::Uuid;
impl ModestyRuntime {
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
        self.run_turn_with_overrides(session_id, user_text, images, None, None, None, tx)
            .await
    }
    pub async fn run_turn_with_overrides(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        model_override: Option<String>,
        thinking_override: Option<ThinkingLevel>,
        max_tokens_override: Option<u32>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_inner(
            session_id,
            user_text,
            images,
            model_override,
            thinking_override,
            max_tokens_override,
            false,
            tx,
        )
        .await
    }
    pub async fn run_turn_auto(
        &self,
        session_id: &str,
        user_text: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_auto_with_images(session_id, user_text, None, tx)
            .await
    }
    pub async fn run_turn_auto_with_images(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_inner(session_id, user_text, images, None, None, None, true, tx)
            .await
    }
    pub async fn continue_turn(
        &self,
        session_id: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let (_turn_lock, _active_guard, cancel_rx) = self.acquire_session_turn(session_id).await;
        self.run_rounds(
            session_id,
            "[continued after approval]",
            false,
            tx,
            None,
            cancel_rx,
            None,
            None,
            None,
        )
        .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn run_turn_inner(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        model_override: Option<String>,
        thinking_override: Option<ThinkingLevel>,
        max_tokens_override: Option<u32>,
        force_auto: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let (_turn_lock, _active_guard, cancel_rx) = self.acquire_session_turn(session_id).await;
        let images_filtered = images.filter(|v| !v.is_empty());
        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: user_text.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: images_filtered.clone(),
            tir_hops: None,
        };
        self.sessions.append_message(session_id, &user_msg).await?;
        self.run_rounds(
            session_id,
            user_text,
            force_auto,
            tx,
            images_filtered,
            cancel_rx,
            model_override,
            thinking_override,
            max_tokens_override,
        )
        .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn run_rounds(
        &self,
        session_id: &str,
        prompt_label: &str,
        force_auto: bool,
        tx: UnboundedSender<StreamEvent>,
        images: Option<Vec<String>>,
        cancel_rx: tokio::sync::watch::Receiver<bool>,
        model_override: Option<String>,
        thinking_override: Option<ThinkingLevel>,
        max_tokens_override: Option<u32>,
    ) -> Result<TurnTrace> {
        if let Some(reply) = self.slash_command_pre_async(session_id, prompt_label).await {
            return self
                .finish_slash_command_turn(session_id, prompt_label, reply, tx)
                .await;
        }
        let mut runner = prepare_runner(
            self,
            session_id,
            prompt_label,
            force_auto,
            tx,
            cancel_rx,
            images,
            model_override,
            thinking_override,
            max_tokens_override,
        )
        .await?;
        runner.execute_rounds().await?;
        runner.run_final_summary_turn().await;
        runner.finalize().await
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
