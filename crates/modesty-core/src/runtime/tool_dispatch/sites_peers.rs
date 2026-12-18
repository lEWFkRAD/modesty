//! Tailscale hosted-site and peer messaging tool handlers.

use serde_json::{json, Value};

use modesty_effects::{EffectDecision, EffectOutcome, EffectPolicy, EffectRequest};

use crate::llm::ToolCall;
use crate::scopes::{
    enforce_scope_for_effect, enforce_scope_path_for_def, resolve_tool_path, ScopeDefinition,
};

use super::helpers::{
    arg_bool, arg_first_trimmed, arg_opt_str, arg_str, arg_trimmed, arg_u64_or, err_out, ok_out,
    pretty_json, to_value_object,
};
use super::ModestyRuntime;

/// Audit context for one `tailscale_site` invocation.
struct SiteAudit<'a> {
    rt: &'a ModestyRuntime,
    session_id: &'a str,
    action: &'a str,
    decision_label: &'a str,
}

impl SiteAudit<'_> {
    fn ok(&self, val: Value, summary: &str) -> EffectOutcome {
        let body = serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".to_string());
        let audit_id = self.rt.effects.record_custom_audit(
            self.session_id,
            "tailscale_site",
            summary,
            self.decision_label,
            true,
            &format!("action={}", self.action),
        );
        EffectOutcome {
            ok: true,
            status: self.decision_label.to_string(),
            output: body,
            audit_id,
        }
    }

    fn err(&self, msg: String) -> EffectOutcome {
        let audit_id = self.rt.effects.record_custom_audit(
            self.session_id,
            "tailscale_site",
            &format!("tailscale_site.{} error", self.action),
            self.decision_label,
            false,
            &msg,
        );
        EffectOutcome {
            ok: false,
            status: "error".to_string(),
            output: msg,
            audit_id,
        }
    }
}

impl ModestyRuntime {
    pub(crate) async fn execute_tailscale_site_tool(
        &self,
        session_id: &str,
        action: &str,
        args: &Value,
        decision_label: &str,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let audit = SiteAudit {
            rt: self,
            session_id,
            action,
            decision_label,
        };
        let policy = self.effects.policy();
        // MOD-262: hard-deny the sites domain at dispatch when disabled by config.
        if !self.config.extension_controls.sites_enabled {
            return audit.err(
                "DENIED: sites extension is disabled (config [extension_controls].sites_enabled = false)".to_string(),
            );
        }

        let slug = arg_first_trimmed(args, &["slug", "id"]);
        match action {
            "status" => {
                let st = self.sites.tailscale_status().await;
                audit.ok(to_value_object(&st), "Checked Tailscale status")
            }
            "list" => {
                let snap = self.sites.list_snapshot().await;
                audit.ok(to_value_object(&snap), "Listed Tailscale hosted sites")
            }
            "get" => {
                if slug.is_empty() {
                    return audit.err("tailscale_site get requires slug".to_string());
                }
                match self.sites.get_site(slug).await {
                    Some(site) => audit.ok(
                        to_value_object(&site),
                        &format!("Inspected Tailscale site {slug}"),
                    ),
                    None => audit.err(format!("site '{slug}' not found")),
                }
            }
            "logs" => {
                if slug.is_empty() {
                    return audit.err("tailscale_site logs requires slug".to_string());
                }
                let lines = arg_u64_or(args, "lines", 80) as usize;
                match self.sites.site_logs(slug, lines).await {
                    Ok(res) => audit.ok(
                        to_value_object(&res),
                        &format!("Read logs for Tailscale site {slug}"),
                    ),
                    Err(e) => audit.err(format!("{e:#}")),
                }
            }
            "create" | "deploy" | "pin" => {
                self.tailscale_create(&audit, args, action, &policy, scope)
                    .await
            }
            "update" => {
                self.tailscale_update(&audit, slug, args, &policy, scope)
                    .await
            }
            "adopt" => {
                let req: crate::sites::AdoptSiteRequest = match serde_json::from_value(args.clone())
                {
                    Ok(r) => r,
                    Err(e) => return audit.err(format!("invalid adopt parameters: {e}")),
                };
                match self.sites.adopt_discovered(req).await {
                    Ok(view) => audit.ok(
                        to_value_object(&view),
                        &format!("Adopted discovered Tailscale route as {}", view.id),
                    ),
                    Err(e) => audit.err(format!("{e:#}")),
                }
            }
            "start" => {
                if slug.is_empty() {
                    return audit.err("tailscale_site start requires slug".to_string());
                }
                match self.sites.start_site(slug, &policy).await {
                    Ok(view) => audit.ok(
                        to_value_object(&view),
                        &format!("Started Tailscale site {} ({})", view.id, view.url),
                    ),
                    Err(e) => audit.err(format!("{e:#}")),
                }
            }
            "stop" => {
                if slug.is_empty() {
                    return audit.err("tailscale_site stop requires slug".to_string());
                }
                match self.sites.stop_site(slug).await {
                    Ok(view) => audit.ok(
                        to_value_object(&view),
                        &format!("Stopped Tailscale site {}", view.id),
                    ),
                    Err(e) => audit.err(format!("{e:#}")),
                }
            }
            "restart" => {
                if slug.is_empty() {
                    return audit.err("tailscale_site restart requires slug".to_string());
                }
                match self.sites.restart_site(slug, &policy).await {
                    Ok(view) => audit.ok(
                        to_value_object(&view),
                        &format!("Restarted Tailscale site {} ({})", view.id, view.url),
                    ),
                    Err(e) => audit.err(format!("{e:#}")),
                }
            }
            "remove" | "delete" => {
                if slug.is_empty() {
                    return audit.err("tailscale_site remove requires slug".to_string());
                }
                let delete_files = arg_bool(args, "delete_files", false);
                match self.sites.remove_site(slug, delete_files).await {
                    Ok(()) => audit.ok(
                        json!({ "ok": true, "removed": slug, "delete_files": delete_files }),
                        &format!("Removed Tailscale site {slug}"),
                    ),
                    Err(e) => audit.err(format!("{e:#}")),
                }
            }
            other => audit.err(format!("unknown tailscale_site action '{other}'")),
        }
    }

    async fn tailscale_create(
        &self,
        audit: &SiteAudit<'_>,
        args: &Value,
        action: &str,
        policy: &EffectPolicy,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let mut req: crate::sites::CreateSiteRequest = match serde_json::from_value(args.clone()) {
            Ok(r) => r,
            Err(e) => {
                return audit.err(format!("invalid tailscale_site parameters: {e}"));
            }
        };
        if action == "pin" {
            req.kind = Some(crate::sites::SiteKind::External);
            if req.pinned.is_none() {
                req.pinned = Some(true);
            }
        }
        if req.session_id.is_none() && !audit.session_id.trim().is_empty() {
            req.session_id = Some(audit.session_id.to_string());
        }
        if let Some(raw_dir) = req.source_dir.clone() {
            match self.resolve_site_path(scope, &raw_dir) {
                Ok(resolved) => req.source_dir = Some(resolved),
                Err(msg) => return audit.err(msg),
            }
        }
        if let Some(raw_cwd) = req.cwd.clone() {
            match self.resolve_site_path(scope, &raw_cwd) {
                Ok(resolved) => req.cwd = Some(resolved),
                Err(msg) => return audit.err(msg),
            }
        }
        match self.sites.create_or_deploy(req, policy).await {
            Ok(view) => audit.ok(
                to_value_object(&view),
                &format!("Deployed Tailscale site {} ({})", view.id, view.url),
            ),
            Err(e) => audit.err(format!("{e:#}")),
        }
    }

    async fn tailscale_update(
        &self,
        audit: &SiteAudit<'_>,
        slug: &str,
        args: &Value,
        policy: &EffectPolicy,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        if slug.is_empty() {
            return audit.err("tailscale_site update requires slug".to_string());
        }
        let mut req: crate::sites::UpdateSiteRequest = match serde_json::from_value(args.clone()) {
            Ok(r) => r,
            Err(e) => return audit.err(format!("invalid update parameters: {e}")),
        };
        if let Some(raw_cwd) = req.cwd.clone() {
            if !raw_cwd.trim().is_empty() {
                match self.resolve_site_path(scope, &raw_cwd) {
                    Ok(resolved) => req.cwd = Some(resolved),
                    Err(msg) => return audit.err(msg),
                }
            }
        }
        match self.sites.update_site(slug, req, policy).await {
            Ok(view) => audit.ok(
                to_value_object(&view),
                &format!("Updated Tailscale site {}", view.id),
            ),
            Err(e) => audit.err(format!("{e:#}")),
        }
    }

    /// Resolve a site path relative to the runtime cwd and enforce the active
    /// scope boundary, returning the resolved path text.
    fn resolve_site_path(
        &self,
        scope: Option<&ScopeDefinition>,
        raw: &str,
    ) -> Result<String, String> {
        let resolved = resolve_tool_path(&self.config.cwd, raw);
        enforce_scope_path_for_def(scope, &resolved).map_err(|e| e.to_string())?;
        Ok(resolved.to_string_lossy().into_owned())
    }

    pub(crate) async fn execute_peer_tool(
        &self,
        session_id: &str,
        tc: &ToolCall,
        args: &Value,
        scope: Option<&ScopeDefinition>,
        force_auto: bool,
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
        let policy_decision = match self.effects.evaluate(&eff) {
            EffectDecision::Confirm if force_auto => EffectDecision::Auto,
            other => other,
        };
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
