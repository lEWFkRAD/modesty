use anyhow::Result;
use chrono::Utc;
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use modesty_effects::{EffectOutcome, EffectRequest, HookEvent};

use super::tool_waves::effect_detail;
use crate::checkpoints::CheckpointInfo;
use crate::events::StreamEvent;
use crate::memory::offload_large_tool_output;
use crate::runtime::{wait_turn_cancelled, ModestyRuntime};
use crate::scopes::{enforce_scope_for_effect, enforce_scope_path_for_def};
use crate::store::ChatMessage;

const STOPPED: &str = "[stopped by the user while it ran. Part of it may have been done. Do not run it again unless the user asks for it.]";

/// What came of an answered approval.
struct Decided {
    session_id: String,
    outcome: EffectOutcome,
    /// The user pressed Stop while the action ran, so the chat must not go on by itself.
    stopped: bool,
}

impl ModestyRuntime {
    pub async fn decide_approval(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<EffectOutcome> {
        let decided = self.decide_approval_inner(approval_id, approve, tx).await?;
        Ok(decided.outcome)
    }

    pub async fn decide_and_continue(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<EffectOutcome> {
        let decided = self
            .decide_approval_inner(approval_id, approve, tx.clone())
            .await?;
        let session_id = &decided.session_id;
        if !decided.stopped && !self.effects.has_pending_for_session(session_id) {
            self.continue_turn(session_id, tx).await?;
        }
        Ok(decided.outcome)
    }

    async fn decide_approval_inner(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<Decided> {
        let pending = self
            .effects
            .take_pending(approval_id)
            .ok_or_else(|| anyhow::anyhow!("pending approval not found: {}", approval_id))?;
        let tool = pending
            .tool_name
            .clone()
            .unwrap_or_else(|| pending.request.kind_name().to_string());
        let sid = pending.session_id.clone();
        let (_running, mut stop) = self.begin_approved_action(&sid);
        let mut stopped = false;
        let active_scope = self.resolve_scope(Some(&sid)).await?;
        let mut created_cp: Option<CheckpointInfo> = None;
        let mut outcome = if approve {
            if let Err(e) = self.path_rules(active_scope.as_ref()).and_then(|rules| {
                enforce_scope_for_effect(rules.as_deref(), &self.config.cwd, &pending.request)
            }) {
                self.effects
                    .record_denied(&sid, &pending.request, &e.to_string())
            } else {
                let is_mutation = matches!(
                    pending.request,
                    EffectRequest::WriteFile { .. }
                        | EffectRequest::EditFile { .. }
                        | EffectRequest::ApplyVerifiedDiff { .. }
                );
                if is_mutation
                    && enforce_scope_path_for_def(
                        active_scope.as_ref(),
                        self.checkpoints.repo_dir(),
                    )
                    .is_ok()
                {
                    let mgr = self.checkpoints.clone();
                    let (sid_cp, lbl_cp) = (sid.clone(), pending.summary.clone());
                    let tid_cp = format!(
                        "approved-{}-{}",
                        Utc::now().format("%Y%m%d%H%M%S"),
                        &Uuid::new_v4().to_string()[..6]
                    );
                    if let Ok(Ok(Some(cp))) = tokio::task::spawn_blocking(move || {
                        mgr.create_checkpoint(&sid_cp, &tid_cp, &lbl_cp)
                    })
                    .await
                    {
                        created_cp = Some(cp);
                    }
                }
                let ran = tokio::select! {
                    biased;
                    _ = wait_turn_cancelled(&mut stop) => None,
                    out = self.execute_effect_with_plugins(
                        &sid,
                        &pending.request,
                        "approved",
                        active_scope.as_ref(),
                        None,
                    ) => Some(out),
                };
                stopped = ran.is_none();
                let mut out = ran.unwrap_or_else(|| {
                    let kind = pending.request.kind_name();
                    let summary = if active_scope.as_ref().is_some_and(|s| s.no_rsi_export) {
                        format!("{kind} (redacted: private scope)")
                    } else {
                        pending.summary.clone()
                    };
                    EffectOutcome {
                        ok: false,
                        status: "cancelled".to_string(),
                        output: STOPPED.to_string(),
                        audit_id: self
                            .effects
                            .record_custom_audit(&sid, kind, &summary, "approved", false, STOPPED),
                    }
                });
                let target_path = match &pending.request {
                    EffectRequest::WriteFile { path, .. }
                    | EffectRequest::EditFile { path, .. } => Some(path.as_str()),
                    EffectRequest::ApplyVerifiedDiff { repo_dir, .. } => Some(repo_dir.as_str()),
                    _ => None,
                };
                if matches!(
                    pending.request,
                    EffectRequest::WriteFile { .. }
                        | EffectRequest::EditFile { .. }
                        | EffectRequest::ApplyVerifiedDiff { .. }
                        | EffectRequest::ExecCommand { .. }
                ) {
                    let scope_name = active_scope.as_ref().map(|s| s.name.as_str());
                    let post = self
                        .effects
                        .run_hooks(
                            HookEvent::PostToolUse,
                            &sid,
                            &tool,
                            target_path,
                            scope_name,
                            json!({"approved": true, "ok": out.ok, "status": out.status}),
                        )
                        .await;
                    if !post.feedback.trim().is_empty() {
                        let fb = self.scrub(post.feedback.trim());
                        out.output.push_str("\n\n[PostToolUse hook feedback]\n");
                        out.output.push_str(&fb);
                    }
                }
                out
            }
        } else {
            self.effects
                .record_denied(&sid, &pending.request, "denied by user")
        };
        if approve {
            outcome.output =
                offload_large_tool_output(&self.data_dir_path(), &sid, &tool, &outcome.output);
        }
        let content = if approve {
            outcome.output.clone()
        } else {
            let mut said = format!("DENIED BY USER: {}", outcome.output);
            if pending.delete.is_some() {
                said.push_str("\n[Hint: the user said no, so nothing was deleted. Keep the folders, do not ask again and do not delete them another way. Say so in a sentence and go on without it.]");
            }
            said
        };
        let call_id = pending.tool_call_id.unwrap_or(pending.id);
        let tool_msg = ChatMessage {
            role: "tool".to_string(),
            content,
            reasoning_content: None,
            tool_call_id: Some(call_id.clone()),
            name: Some(tool.clone()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let _ = self.sessions.append_message(&sid, &tool_msg).await;
        let _ = tx.send(StreamEvent::ToolExecuted {
            tool,
            call_id: Some(call_id),
            detail: effect_detail(self, &pending.request),
            outcome: outcome.clone(),
        });
        if let Some(cp) = created_cp {
            let _ = tx.send(StreamEvent::CheckpointCreated {
                session_id: cp.session_id,
                turn_id: cp.turn_id,
                tree_hash: cp.tree_hash,
                label: cp.label,
            });
        }
        Ok(Decided {
            session_id: sid,
            outcome,
            stopped,
        })
    }
}
