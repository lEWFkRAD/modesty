//! Peer messaging tool handlers.

use serde_json::Value;

use modesty_effects::{EffectDecision, EffectOutcome, EffectRequest};

use crate::llm::ToolCall;
use crate::scopes::{enforce_scope_for_effect, ScopeDefinition};

use super::helpers::{arg_bool, arg_opt_str, arg_str, arg_trimmed, err_out, ok_out, pretty_json};
use super::ModestyRuntime;

impl ModestyRuntime {
    pub(crate) async fn execute_peer_tool(
        &self,
        session_id: &str,
        tc: &ToolCall,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        // MOD-262: hard-deny the peers domain at dispatch when disabled by config.
        if !self.config.extension_controls.peers_enabled {
            return peer_deny(
                "peers extension is disabled (config [extension_controls].peers_enabled = false)",
            );
        }
        let read_only = tc.name == "peer_list";
        let eff = EffectRequest::PluginTool {
            plugin: "peer".to_string(),
            tool: tc.name.clone(),
            args: args.clone(),
            read_only,
        };
        if let Err(e) = enforce_scope_for_effect(scope, &self.config.cwd, &eff) {
            return self.effects.record_denied(session_id, &eff, &e.to_string());
        }
        let policy_decision = self.effects.evaluate(&eff);
        if matches!(policy_decision, EffectDecision::Deny) {
            return self
                .effects
                .record_denied(session_id, &eff, "denied by effect policy");
        }

        let audit_detail = format!("session={session_id} tool={}", tc.name);
        match tc.name.as_str() {
            "peer_list" => match crate::peers::peer_list(self).await {
                Ok(v) => {
                    let out = peer_ok(v);
                    self.effects.record_custom_audit(
                        session_id,
                        "peer_list",
                        "Listed active peer contacts",
                        "allowed",
                        true,
                        &audit_detail,
                    );
                    out
                }
                Err(e) => peer_deny(e),
            },
            "peer_message" => {
                let peer_id = arg_trimmed(args, "peer_id");
                let body = arg_str(args, "body");
                if peer_id.is_empty() || body.trim().is_empty() {
                    return peer_deny("peer_message requires non-empty peer_id and body");
                }
                let subject = arg_opt_str(args, "subject");
                let thread_id = arg_opt_str(args, "thread_id");
                let reply_to = arg_opt_str(args, "reply_to");
                let requested_draft = arg_bool(args, "draft_only", false);
                // When EffectEngine policy requires confirmation, force draft_only so
                // outbound sends are always human-approved instead of bypassing policy.
                let draft_only =
                    requested_draft || matches!(policy_decision, EffectDecision::Confirm);
                match crate::peers::peer_message_with_scope(
                    self,
                    crate::peers::PeerMessageRequest {
                        peer_id,
                        body,
                        subject,
                        thread_id,
                        reply_to,
                        draft_only,
                        active_scope: scope,
                    },
                )
                .await
                {
                    Ok(v) => {
                        let queued = v
                            .get("queued_draft")
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false);
                        self.effects.record_custom_audit(
                            session_id,
                            "peer_message",
                            &format!("peer={peer_id} queued_draft={queued}"),
                            if queued {
                                "pending_approval"
                            } else {
                                "allowed"
                            },
                            true,
                            &audit_detail,
                        );
                        peer_ok(v)
                    }
                    Err(e) => peer_deny(e),
                }
            }
            other => peer_deny(format!("unknown peer tool '{other}'")),
        }
    }
}

fn peer_ok(v: Value) -> EffectOutcome {
    ok_out(pretty_json(&v))
}

fn peer_deny(msg: impl Into<String>) -> EffectOutcome {
    err_out(format!("DENIED: {}", msg.into()))
}
