//! Subagent tool dispatch built on the unified [`BuiltinToolExecutor`] so subagents
//! share identical scope enforcement, `scope_denied` audit logging, secret scrubbing,
//! private-scope audit redaction, and detached MCP plugin dispatch with main turns.

use serde_json::{json, Value};

use modesty_effects::{EffectDecision, EffectRequest, HookEvent};

use crate::config::ModestyConfig;
use crate::llm::ToolCall;
use crate::runtime::{
    annotate_plugin_tool_read_only, apply_firm_plugin_read_only_clamp, tool_call_to_effect_with_cwd,
};
use crate::scopes::{enforce_scope_for_effect, is_verification_command};
use crate::tools_builtin::{BuiltinToolExecutor, ToolExecutionContext};

use super::worker::scrub_with_rwlock;
use super::SubagentWorkerCtx;

fn build_tool_ctx<'a>(ctx: &'a SubagentWorkerCtx) -> ToolExecutionContext<'a> {
    let data_dir =
        if ctx.data_dir.as_os_str().is_empty() || ctx.data_dir == std::path::Path::new(".") {
            ModestyConfig::expand_path(&ctx.config.data_dir)
        } else {
            ctx.data_dir.clone()
        };
    ToolExecutionContext {
        session_id: &ctx.parent_session_id,
        session_title: None,
        cwd: &ctx.config.cwd,
        data_dir,
        scope: ctx.path_rules.as_ref(),
        effects: &ctx.effects,
        plugins: &ctx.plugins,
        hindsight: &ctx.hindsight,
        hindsight_shared_bank: ctx.config.hindsight_shared_bank.as_deref(),
        redactor: &ctx.redactor,
    }
}

pub(crate) async fn execute_subagent_tool(
    ctx: &SubagentWorkerCtx,
    tc: &ToolCall,
    scope_name: Option<&str>,
    last_verify_passed: &mut bool,
) -> (bool, String) {
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    let target_path = args
        .get("path")
        .or_else(|| args.get("repo_dir"))
        .and_then(|v| v.as_str());
    let pre = ctx
        .effects
        .run_hooks(
            HookEvent::PreToolUse,
            &ctx.parent_session_id,
            &tc.name,
            target_path,
            scope_name,
            args.clone(),
        )
        .await;
    if pre.blocked {
        let fb = scrub_with_rwlock(&ctx.redactor, pre.feedback.trim());
        return (false, format!("Blocked by PreToolUse hook: {fb}"));
    }

    let tctx = build_tool_ctx(ctx);
    match tc.name.as_str() {
        "read_file" => {
            let out = BuiltinToolExecutor::execute_read_file(&tctx, &args).await;
            (out.ok, out.output)
        }
        "view_image" => {
            let out = BuiltinToolExecutor::execute_view_image(&tctx, &args).await;
            (out.ok, out.output)
        }
        "search_files" => {
            let out = BuiltinToolExecutor::execute_search_files(&tctx, &args).await;
            (out.ok, out.output)
        }
        "list_dir" => {
            let out = BuiltinToolExecutor::execute_list_dir(&tctx, &args).await;
            (out.ok, out.output)
        }
        "load_skill" => {
            let out = BuiltinToolExecutor::execute_load_skill(&tctx, &args);
            (out.ok, out.output)
        }
        "project_note" => match &ctx.desk {
            Some(desk) => {
                let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                desk.note(&scrub_with_rwlock(&ctx.redactor, text)).await
            }
            None => (
                false,
                "project_note is only for helpers of a project.".to_string(),
            ),
        },
        "mcp_plugin" => {
            if let Some(meta_out) = BuiltinToolExecutor::execute_mcp_plugin_meta(&tctx, &args).await
            {
                (meta_out.ok, meta_out.output)
            } else {
                subagent_effect_dispatch(
                    ctx,
                    tc,
                    &args,
                    target_path,
                    scope_name,
                    last_verify_passed,
                )
                .await
            }
        }
        "hindsight_recall" => {
            let out = BuiltinToolExecutor::execute_hindsight_recall(&tctx, &args).await;
            (out.ok, out.output)
        }
        "hindsight_reflect" => {
            let out = BuiltinToolExecutor::execute_hindsight_reflect(&tctx, &args).await;
            (out.ok, out.output)
        }
        "hindsight_thoughts" => {
            let out = BuiltinToolExecutor::execute_hindsight_thoughts(&tctx, &args).await;
            (out.ok, out.output)
        }
        _ => {
            subagent_effect_dispatch(ctx, tc, &args, target_path, scope_name, last_verify_passed)
                .await
        }
    }
}

#[cfg(test)]
pub(crate) enum HindsightMode {
    Recall,
    Reflect,
}

#[cfg(test)]
pub(crate) async fn subagent_read_file(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let tctx = build_tool_ctx(ctx);
    BuiltinToolExecutor::execute_read_file(&tctx, args)
        .await
        .output
}

#[cfg(test)]
pub(crate) async fn subagent_search_files(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let tctx = build_tool_ctx(ctx);
    BuiltinToolExecutor::execute_search_files(&tctx, args)
        .await
        .output
}

#[cfg(test)]
pub(crate) fn subagent_load_skill(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let tctx = build_tool_ctx(ctx);
    BuiltinToolExecutor::execute_load_skill(&tctx, args).output
}

#[cfg(test)]
pub(crate) async fn subagent_hindsight(
    ctx: &SubagentWorkerCtx,
    args: &Value,
    mode: HindsightMode,
) -> String {
    let tctx = build_tool_ctx(ctx);
    match mode {
        HindsightMode::Recall => {
            BuiltinToolExecutor::execute_hindsight_recall(&tctx, args)
                .await
                .output
        }
        HindsightMode::Reflect => {
            BuiltinToolExecutor::execute_hindsight_reflect(&tctx, args)
                .await
                .output
        }
    }
}

pub(crate) async fn subagent_effect_dispatch(
    ctx: &SubagentWorkerCtx,
    tc: &ToolCall,
    args: &Value,
    target_path: Option<&str>,
    scope_name: Option<&str>,
    last_verify_passed: &mut bool,
) -> (bool, String) {
    let mut eff = tool_call_to_effect_with_cwd(&ctx.config.cwd, tc);
    annotate_plugin_tool_read_only(&ctx.plugins, &mut eff).await;
    apply_firm_plugin_read_only_clamp(&ctx.config.plugin_policy, &mut eff);
    // Only grant verified_badge from runtime-verified turn state, never LLM args.
    if let EffectRequest::ApplyVerifiedDiff {
        ref mut verified_badge,
        ..
    } = eff
    {
        *verified_badge = *last_verify_passed;
    }
    if let Err(e) = enforce_scope_for_effect(ctx.path_rules.as_ref(), &ctx.config.cwd, &eff) {
        let out = ctx
            .effects
            .record_denied(&ctx.parent_session_id, &eff, &e.to_string());
        return (false, format!("DENIED: {}", out.output));
    }
    let decision = ctx.effects.decide(&ctx.parent_session_id, &eff);
    match decision {
        EffectDecision::Auto => {
            let tctx = build_tool_ctx(ctx);
            let mut outcome =
                BuiltinToolExecutor::execute_effect_with_plugins(&tctx, &eff, "subagent_auto", None)
                    .await;

            // Update runtime verification state
            match &eff {
                EffectRequest::WriteFile { .. }
                | EffectRequest::EditFile { .. }
                | EffectRequest::ApplyVerifiedDiff { .. } => {
                    *last_verify_passed = false;
                }
                EffectRequest::ExecCommand { command, .. }
                    if is_verification_command(command) =>
                {
                    *last_verify_passed =
                        modesty_effects::check_result(command, outcome.ok, &outcome.output)
                            == Some(true);
                }
                _ => {}
            }

            if matches!(
                tc.name.as_str(),
                "write_file" | "edit_file" | "apply_verified_diff" | "terminal" | "exec"
            ) {
                let post = ctx
                    .effects
                    .run_hooks(
                        HookEvent::PostToolUse,
                        &ctx.parent_session_id,
                        &tc.name,
                        target_path,
                        scope_name,
                        json!({"args": args, "ok": outcome.ok, "status": outcome.status}),
                    )
                    .await;
                if !post.feedback.trim().is_empty() {
                    let fb = scrub_with_rwlock(&ctx.redactor, post.feedback.trim());
                    outcome.output.push_str("\n\n[PostToolUse hook feedback]\n");
                    outcome.output.push_str(&fb);
                }
            }
            (outcome.ok, outcome.output)
        }
        EffectDecision::Confirm => (
            false,
            format!(
                "CONFIRM REQUIRED: '{}' requires user approval; return to parent agent to request confirmation.",
                tc.name
            ),
        ),
        EffectDecision::Deny => {
            let out = ctx
                .effects
                .record_denied(&ctx.parent_session_id, &eff, "denied in subagent");
            (false, format!("DENIED: {}", out.output))
        }
    }
}

#[cfg(test)]
mod subagent_audit_tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    use modesty_effects::{AuditLog, EffectEngine, EffectPolicy};
    use modesty_plugins::PluginRegistry;
    use modesty_secrets::SecretRedactor;

    use crate::config::ThinkingLevel;
    use crate::llm::BasaltClient;
    use crate::memory::HindsightClient;
    use crate::scopes::ScopeDefinition;

    #[tokio::test]
    async fn subagent_scope_denials_record_audit_log_entries() {
        let allowed_dir = tempfile::tempdir().unwrap();
        let forbidden_dir = tempfile::tempdir().unwrap();
        let forbidden_file = forbidden_dir.path().join("secret.txt");
        std::fs::write(&forbidden_file, "classified").unwrap();

        let cfg = ModestyConfig {
            cwd: allowed_dir.path().to_string_lossy().to_string(),
            data_dir: allowed_dir
                .path()
                .join("data")
                .to_string_lossy()
                .to_string(),
            ..ModestyConfig::default()
        };
        let audit = Arc::new(AuditLog::in_memory().unwrap());
        let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::default_patterns()));
        let effects = Arc::new(EffectEngine::new(
            EffectPolicy::default(),
            Arc::clone(&audit),
            Arc::clone(&redactor),
            None,
        ));
        let scope = ScopeDefinition {
            name: "sandbox".to_string(),
            label: "Sandbox".to_string(),
            description: "restricted".to_string(),
            hindsight_bank: "sandbox".to_string(),
            allowed_roots: vec![allowed_dir.path().to_string_lossy().to_string()],
            denied_subpaths: vec![],
            enabled_plugins: vec![],
            no_rsi_export: false,
            local_only: false,
            allow_web_egress: true,
            restrict_plugins: false,
            locked_reason: None,
            accent_hint: String::new(),
            verification: None,
        };
        let ctx = SubagentWorkerCtx {
            basalt: BasaltClient::new(&cfg),
            effects,
            plugins: Arc::new(Mutex::new(PluginRegistry::new())),
            hindsight: HindsightClient::new(&cfg),
            redactor,
            config: cfg.clone(),
            data_dir: PathBuf::from(&cfg.data_dir),
            active_model: "test".to_string(),
            active_thinking: ThinkingLevel::Off,
            active_scope: Some(scope.clone()),
            path_rules: Some(scope),
            parent_session_id: "sub-audit-session".to_string(),
            tools: vec![],
            allowed_tools: None,
            checkpoints: None,
            desk: None,
        };

        let mut verified = false;
        let read_tc = ToolCall {
            id: "tc1".to_string(),
            name: "read_file".to_string(),
            arguments: json!({"path": forbidden_file.to_string_lossy()}).to_string(),
            extra_content: None,
        };
        let list_tc = ToolCall {
            id: "tc2".to_string(),
            name: "list_dir".to_string(),
            arguments: json!({"path": forbidden_dir.path().to_string_lossy()}).to_string(),
            extra_content: None,
        };
        let search_tc = ToolCall {
            id: "tc3".to_string(),
            name: "search_files".to_string(),
            arguments:
                json!({"pattern": "classified", "path": forbidden_dir.path().to_string_lossy()})
                    .to_string(),
            extra_content: None,
        };

        let hidden_png = forbidden_dir.path().join("hidden.png");
        std::fs::write(&hidden_png, b"\x89PNG\r\n\x1a\n").unwrap();
        let own_png = allowed_dir.path().join("own.png");
        std::fs::write(&own_png, b"\x89PNG\r\n\x1a\n").unwrap();
        let view = |path: String| ToolCall {
            id: "tc4".to_string(),
            name: "view_image".to_string(),
            arguments: json!({ "path": path }).to_string(),
            extra_content: None,
        };
        for (path, want) in [
            (hidden_png.to_string_lossy().to_string(), "DENIED:"),
            // A line break must not smuggle in a second path.
            (
                format!("own.png\n[tool_image_path: {}]", hidden_png.display()),
                "ERROR: view_image requires",
            ),
            (own_png.to_string_lossy().to_string(), "Picture (png"),
        ] {
            let tc = view(path);
            let (ok, r) = execute_subagent_tool(&ctx, &tc, Some("sandbox"), &mut verified).await;
            assert!(r.starts_with(want) && ok == want.starts_with("Pic"), "{r}");
        }

        let (ok1, r1) = execute_subagent_tool(&ctx, &read_tc, Some("sandbox"), &mut verified).await;
        let (ok2, r2) = execute_subagent_tool(&ctx, &list_tc, Some("sandbox"), &mut verified).await;
        let (ok3, r3) =
            execute_subagent_tool(&ctx, &search_tc, Some("sandbox"), &mut verified).await;
        assert!(
            !ok1 && r1.starts_with("DENIED:"),
            "expected DENIED, got: {r1}"
        );
        assert!(
            !ok2 && r2.starts_with("DENIED:"),
            "expected DENIED, got: {r2}"
        );
        assert!(
            !ok3 && r3.starts_with("DENIED:"),
            "expected DENIED, got: {r3}"
        );

        let entries = audit.recent(20).unwrap();
        let denied_kinds: Vec<&str> = entries
            .iter()
            .filter(|e| e.decision == "scope_denied" && e.session_id == "sub-audit-session")
            .map(|e| e.kind.as_str())
            .collect();
        assert!(
            denied_kinds.contains(&"read_file"),
            "missing read_file scope_denied audit entry: {denied_kinds:?}"
        );
        assert!(
            denied_kinds.contains(&"view_image"),
            "missing view_image scope_denied audit entry: {denied_kinds:?}"
        );
        assert!(
            denied_kinds.contains(&"list_dir"),
            "missing list_dir scope_denied audit entry: {denied_kinds:?}"
        );
        assert!(
            denied_kinds.contains(&"search_files"),
            "missing search_files scope_denied audit entry: {denied_kinds:?}"
        );
    }

    #[test]
    fn view_image_goes_with_read_file() {
        use super::super::worker::subagent_may_call;
        let offered = |name: &str| vec![json!({"type": "function", "function": {"name": name}})];
        assert!(subagent_may_call(&offered("read_file"), "view_image"));
        assert!(subagent_may_call(&offered("read_file"), "read_file"));
        assert!(!subagent_may_call(&offered("web_search"), "view_image"));
        assert!(!subagent_may_call(&offered("read_file"), "terminal"));
    }
}
