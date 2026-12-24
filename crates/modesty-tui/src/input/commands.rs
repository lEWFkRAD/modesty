use super::{
    apply_scope_selection, format_audit_verify_report, launch_chat_turn, open_artifacts_modal,
    open_bg_tasks_modal, open_command_palette, open_model_picker, open_scope_picker,
    open_sentinel_drawer, open_session_picker, open_sites_modal, open_subagents_modal,
    open_theme_picker, open_update_modal, short_id,
};
use crate::*;
use modesty_core::{ModestyRuntime, StreamEvent, SubagentSpawnRequest, ThinkingLevel};
use modesty_rsi::RsiStore;
use std::sync::Arc;

pub(crate) async fn handle_undo_command(
    state: &mut AppState,
    arg: Option<&str>,
    runtime: &Arc<ModestyRuntime>,
) {
    let Some(sid) = state.session_id.clone() else {
        state.push_system("No active session.");
        return;
    };
    let rt_list = runtime.clone();
    let sid_list = sid.clone();
    let checkpoints =
        match tokio::task::spawn_blocking(move || rt_list.list_checkpoints(&sid_list)).await {
            Ok(Ok(list)) => list,
            Ok(Err(e)) => {
                state.push_system(format!("⚠ /undo failed to list checkpoints: {e}"));
                return;
            }
            Err(e) => {
                state.push_system(format!("⚠ /undo task failed: {e}"));
                return;
            }
        };
    if checkpoints.is_empty() {
        state.push_system("No workspace checkpoints recorded for this session yet.");
        return;
    }

    let trimmed = arg.map(|s| s.trim()).filter(|s| !s.is_empty());
    if matches!(trimmed, Some("list") | Some("ls")) {
        let mut out = format!(
            "── Checkpoints for #{} ({}) ──",
            short_id(&sid),
            checkpoints.len()
        );
        for cp in &checkpoints {
            let short_tree: String = cp.tree_hash.chars().take(12).collect();
            out.push_str(&format!(
                "\n• {} · tree {} · {}",
                cp.turn_id, short_tree, cp.ref_name
            ));
        }
        out.push_str("\nRun `/undo` to restore the latest checkpoint or `/undo <turn_id>`.");
        state.push_system(out);
        return;
    }

    let target_turn_id = if let Some(explicit) = trimmed {
        explicit.to_string()
    } else if let Some(latest) = state
        .latest_checkpoint
        .as_ref()
        .filter(|cp| cp.session_id == sid)
        .filter(|cp| checkpoints.iter().any(|c| c.turn_id == cp.turn_id))
    {
        latest.turn_id.clone()
    } else if let Some(cp) = checkpoints
        .iter()
        .find(|c| !c.turn_id.starts_with("pre-restore-"))
        .or_else(|| checkpoints.first())
    {
        cp.turn_id.clone()
    } else {
        state.push_system("No restorable workspace checkpoint found.");
        return;
    };

    let rt_restore = runtime.clone();
    let sid_restore = sid.clone();
    let turn_restore = target_turn_id.clone();
    match tokio::task::spawn_blocking(move || {
        rt_restore.restore_checkpoint(&sid_restore, &turn_restore)
    })
    .await
    {
        Ok(Ok(res)) => {
            let backup = res.backup_ref.as_deref().unwrap_or("(none)");
            let short_tree: String = res.tree_hash.chars().take(12).collect();
            let mut msg = format!(
                "⟲ Restored checkpoint '{}' · tree {short_tree}\n  Backup ref: {backup}",
                res.turn_id
            );
            if checkpoints.len() > 1 {
                msg.push_str(&format!(
                    "\n  ({} checkpoints available — use `/undo list` or `/undo <turn_id>`)",
                    checkpoints.len()
                ));
            }
            state.latest_checkpoint = Some(LatestCheckpoint {
                session_id: res.session_id,
                turn_id: res.turn_id,
                tree_hash: res.tree_hash,
                label: "restored".to_string(),
            });
            state.audit_report = audit_verify_async(runtime).await;
            state.push_system(msg);
        }
        Ok(Err(e)) => {
            state.push_system(format!(
                "⚠ /undo restore failed for '{target_turn_id}': {e}"
            ));
        }
        Err(e) => {
            state.push_system(format!("⚠ /undo restore task failed: {e}"));
        }
    }
}

/// Returns true if a slash command should be forwarded directly to `ModestyRuntime::run_turn`.
pub(crate) fn is_runtime_forwarded_command(head: &str) -> bool {
    matches!(head, "/goal" | "/goals" | "/plan" | "/orders")
}

pub(crate) async fn handle_command(
    state: &mut AppState,
    cmd: &str,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let head = parts[0].to_lowercase();
    let arg = parts.get(1).copied().unwrap_or("").trim();
    if matches!(
        head.as_str(),
        "/reopen" | "/pin" | "/unpin" | "/archive" | "/unarchive" | "/edit"
    ) || (head == "/sessions" && !arg.is_empty())
    {
        crate::state::workspace::command(state, runtime, &head, arg).await;
        return;
    }
    if head == "/jobs" {
        if state.is_streaming()
            || !state.pending_images.is_empty()
            || state.active_scope.as_ref().is_some_and(|s| s.no_rsi_export)
        {
            state.set_toast_status(
                "Jobs require an idle text session with export allowed",
                Duration::from_secs(4),
            );
            return;
        }
        let Ok(resolved) = runtime.resolve_scope(state.session_id.as_deref()).await else {
            state.push_system("Could not resolve job scope");
            return;
        };
        if resolved.as_ref().map(|s| &s.name) != state.active_scope.as_ref().map(|s| &s.name)
            || resolved.as_ref().is_some_and(|s| s.no_rsi_export)
        {
            state.push_system("Scope changed; reload before using jobs");
            return;
        }
        let scope = resolved
            .map(|s| s.name)
            .unwrap_or_else(|| "default".to_owned());
        let cfg = runtime.config.clone();
        let model = state.active_model.clone();
        let args = arg.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            crate::durable::command(&cfg, &scope, &model, &args)
        })
        .await;
        match result {
            Ok(Ok(msg)) => state.push_system(runtime.scrub(&msg)),
            Ok(Err(e)) => state.push_system(runtime.scrub(&format!("Jobs: {e}"))),
            Err(_) => state.push_system("Job runner unavailable"),
        };
        return;
    }
    if crate::ease::command(
        state,
        &head,
        parts.get(1).copied().unwrap_or("").trim(),
        &runtime.data_dir_path(),
    ) {
        return;
    }
    if crate::dark::command(state, &head, parts.get(1).copied().unwrap_or("").trim()) {
        return;
    }
    if is_runtime_forwarded_command(head.as_str()) {
        launch_chat_turn(state, cmd, runtime, ev_tx).await;
        return;
    }
    match head.as_str() {
        "/quit" | "/exit" => state.should_quit = true,
        "/clear" => {
            state.messages.clear();
            state.scroll = 0;
        }
        "/copy" => {
            copy_selection_manual(state);
        }
        "/new" => {
            if !crate::state::workspace::leave(state, runtime).await {
                return;
            }
            state.reset_turn_state_for_session_change();
            let id = runtime.create_session().await;
            state.session_id = Some(id.clone());
            state.active_scope = runtime.resolve_scope(Some(&id)).await.unwrap_or_default();
            crate::state::workspace::restore(state, runtime).await;
            state.messages.clear();
            state.scroll = 0;
            state.push_system(format!("── New session {} ──", short_id(&id)));
        }
        "/tasks" | "/bg" => open_bg_tasks_modal(state, runtime).await,
        "/artifacts" | "/artifact" | "/art" => {
            open_artifacts_modal(state, runtime, parts.get(1).copied(), false).await;
        }
        "/view" | "/preview" => {
            let arg = parts.get(1).copied().map(str::trim).unwrap_or("");
            if arg.is_empty() {
                open_artifacts_modal(state, runtime, None, false).await;
            } else {
                let raw_path = arg.trim_matches(|c| c == '"' || c == '\'');
                let p = crate::artifacts::expand_tilde_path(std::path::Path::new(raw_path));
                match crate::artifacts::load_artifact_from_path(&p, None, None) {
                    Ok(item) => {
                        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                        let fname = p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(raw_path)
                            .to_string();
                        state.messages.push(Message {
                            role: Some(Role::Assistant),
                            attached_files: vec![crate::artifacts::AttachedFileRef {
                                path: p,
                                label: item.title,
                                name: fname,
                                size,
                            }],
                            ..Default::default()
                        });
                        state.enforce_message_cap();
                        crate::artifacts::queue_inline_artifact_renders(state);
                    }
                    Err(e) => state.push_system(format!("⚠ /view failed: {e}")),
                }
            }
        }
        "/palette" => open_command_palette(state, runtime).await,
        "/split" => {
            state.dark.layout = "focus";
            state.sidebar_visible = false;
            let arg = parts
                .get(1)
                .copied()
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            match arg.as_str() {
                "off" | "close" | "hide" => state.split_pane.visible = false,
                "preview" => {
                    state.split_pane.visible = true;
                    state.split_pane.tab = crate::render::split_pane::SplitTab::Preview;
                }
                "diff" => {
                    state.split_pane.visible = true;
                    state.split_pane.tab = crate::render::split_pane::SplitTab::Diff;
                }
                "log" | "logs" | "live" => {
                    state.split_pane.visible = true;
                    state.split_pane.tab = crate::render::split_pane::SplitTab::LiveLog;
                }
                _ => state.split_pane.visible = !state.split_pane.visible,
            }
        }
        "/find" => {
            let arg = parts
                .get(1)
                .copied()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            state.search.open(arg);
        }
        "/attach" => {
            let arg = parts.get(1).copied().map(str::trim).unwrap_or("");
            if arg.is_empty() {
                state.push_system("Usage: /attach <image_path> (or press Ctrl+V to paste a screenshot from clipboard)");
            } else {
                let p = std::path::Path::new(arg.trim_matches(|c| c == '"' || c == '\''));
                match crate::clipboard_img::load_image_attachment_from_path(p) {
                    Ok(att) => {
                        let lbl = att.label.clone();
                        state.pending_images.push(att);
                        state.set_toast_status(
                            format!("🖼 Attached {lbl} for next message"),
                            Duration::from_secs(4),
                        );
                    }
                    Err(e) => state.push_system(format!("⚠ /attach failed: {e}")),
                }
            }
        }
        "/copy-code" => {
            let blocks = crate::syntax::extract_code_blocks_from_state(state);
            if blocks.is_empty() {
                state.push_system("No code blocks found in this session yet.");
            } else {
                let idx = parts
                    .get(1)
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .map(|n| n.saturating_sub(1))
                    .unwrap_or(0);
                if let Some((lang, code)) = blocks.get(idx) {
                    match crate::selection::copy_to_clipboard(code) {
                        Ok(()) => {
                            let label = if lang.is_empty() {
                                "code"
                            } else {
                                lang.as_str()
                            };
                            state.set_toast_status(
                                format!(
                                    "✓ Copied {label} block #{} ({} chars)",
                                    idx + 1,
                                    code.chars().count()
                                ),
                                Duration::from_secs(3),
                            );
                        }
                        Err(e) => state.push_system(format!("⚠ Copy failed: {e}")),
                    }
                } else {
                    state.push_system(format!(
                        "Only {} code block(s) in this session (try /copy-code 1).",
                        blocks.len()
                    ));
                }
            }
        }
        "/sites" => open_sites_modal(state, runtime).await,
        "/update" | "/upgrade" => open_update_modal(state, runtime, parts.get(1).copied()).await,
        "/agents" | "/subagents" | "/fleet" => open_subagents_modal(state, runtime, false).await,
        "/spawn" => {
            let arg = parts.get(1).map(|s| s.trim()).unwrap_or("");
            if arg.is_empty() {
                open_subagents_modal(state, runtime, false).await;
            } else {
                let mut sp = arg.splitn(2, ' ');
                let role = sp.next().unwrap_or("research").trim().to_string();
                let prompt = sp.next().unwrap_or("").trim().to_string();
                if prompt.is_empty() {
                    state.push_system("Usage: /spawn <role> <prompt> (e.g. /spawn research inspect crates/modesty-core)");
                } else {
                    let sid = state.session_id.clone().unwrap_or_default();
                    let req = SubagentSpawnRequest {
                        parent_session_id: sid,
                        role: role.clone(),
                        persona: role,
                        prompt,
                        context: None,
                        read_only: None,
                        max_steps: 50,
                        execution_timeout_secs: 300,
                        model: None,
                        thinking_level: None,
                        allowed_tools: None,
                        cwd: None,
                    };
                    match runtime
                        .spawn_subagent_direct(req, Some(ev_tx.clone()))
                        .await
                    {
                        Ok(info) => {
                            state.session_subagents =
                                runtime.list_subagents(state.session_id.as_deref()).await;
                            state.push_system(format!(
                                "⚡ Spawned subagent {} ({}) — press Ctrl+F to watch & steer live",
                                info.role, info.id
                            ));
                        }
                        Err(e) => state.push_system(format!("⚠ Spawn failed: {e}")),
                    }
                }
            }
        }
        "/steer" => {
            let arg = parts.get(1).map(|s| s.trim()).unwrap_or("");
            let mut sp = arg.splitn(2, ' ');
            let target_key = sp.next().unwrap_or("").trim();
            let raw_msg = sp.next().unwrap_or("").trim();
            if target_key.is_empty() || raw_msg.is_empty() {
                state.push_system(
                    "Usage: /steer <id-or-role> [!now] <instruction>  (or press Ctrl+F for interactive steering)",
                );
            } else {
                let (interrupt, msg) = if let Some(rest) = raw_msg.strip_prefix("!now ") {
                    (true, rest.trim())
                } else if let Some(rest) = raw_msg.strip_prefix('!') {
                    (true, rest.trim())
                } else {
                    (false, raw_msg)
                };
                let all = runtime.list_subagents(state.session_id.as_deref()).await;
                let resolved_id = all
                    .iter()
                    .find(|s| {
                        s.id.eq_ignore_ascii_case(target_key)
                            || s.id.starts_with(target_key)
                            || s.role.eq_ignore_ascii_case(target_key)
                    })
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| target_key.to_string());
                match runtime
                    .steer_subagent(
                        &resolved_id,
                        "human",
                        msg,
                        interrupt,
                        None,
                        Some(ev_tx.clone()),
                    )
                    .await
                {
                    Ok((resumed, info)) => {
                        state.session_subagents =
                            runtime.list_subagents(state.session_id.as_deref()).await;
                        let verb = if resumed {
                            "Resumed"
                        } else if interrupt {
                            "Interrupted & steered"
                        } else {
                            "Steered"
                        };
                        state.push_system(format!("↗ {verb} {} ({})", info.role, info.id));
                    }
                    Err(e) => state.push_system(format!("⚠ Steer failed: {e}")),
                }
            }
        }
        "/undo" => handle_undo_command(state, parts.get(1).copied(), runtime).await,
        "/sessions" => open_session_picker(state, runtime).await,
        "/scope" => {
            if let Some(arg) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                apply_scope_selection(state, runtime, arg).await;
            } else {
                open_scope_picker(state, runtime);
            }
        }
        "/sentinels" | "/sentinel" => open_sentinel_drawer(state, runtime).await,
        "/verify" => {
            let rt = runtime.clone();
            match tokio::task::spawn_blocking(move || rt.effects.audit_verify()).await {
                Ok(Ok(report)) => {
                    let msg = format_audit_verify_report(&report);
                    state.audit_report = Some(report);
                    state.push_system(msg);
                }
                Ok(Err(e)) => state.push_system(format!("⚠ /verify error: {e}")),
                Err(e) => state.push_system(format!("⚠ /verify task error: {e}")),
            }
        }
        "/model" => {
            if let Some(arg) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                runtime.set_model(arg).await;
                state.active_model = arg.to_string();
                persist_model_thinking(runtime).await;
                state.push_system(format!("✦ Switched model to {}", arg));
            } else {
                open_model_picker(state, runtime).await;
            }
        }
        "/think" => {
            if let Some(arg) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if let Some(lvl) = ThinkingLevel::parse_str(arg) {
                    runtime.set_thinking_level(lvl).await;
                    state.thinking_level = lvl;
                    persist_model_thinking(runtime).await;
                    state.push_system(format!("◈ Thinking level → {}", lvl));
                } else {
                    state.push_system("Usage: /think <off|low|medium|high|max>");
                }
            } else {
                let next = cycle_thinking(state.thinking_level);
                runtime.set_thinking_level(next).await;
                state.thinking_level = next;
                persist_model_thinking(runtime).await;
                state.push_system(format!("◈ Thinking level → {}", next));
            }
        }
        "/harness" | "/freehand" => {
            let reply = runtime
                .slash_command_pre_async(
                    state.session_id.as_deref().unwrap_or(""),
                    &format!("/harness {}", parts.get(1).copied().unwrap_or("")),
                )
                .await
                .unwrap_or_else(|| "Usage: /harness <standard|minimal|auto>".to_string());
            state.push_system(reply);
        }
        "/theme" => {
            if let Some(arg) = parts
                .get(1)
                .copied()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if arg.eq_ignore_ascii_case("next") {
                    state.theme = state.theme.next();
                    state.push_system(format!("◐ Theme switched to {}", state.theme.as_str()));
                } else if let Some(t) = TuiTheme::parse(arg) {
                    state.theme = t;
                    state.push_system(format!("◐ Theme switched to {}", t.as_str()));
                } else {
                    open_theme_picker(state);
                }
            } else {
                open_theme_picker(state);
            }
        }
        "/rsi" => {
            let rt = runtime.clone();
            match tokio::task::spawn_blocking(move || rt.rsi.scorecard(500)).await {
                Ok(Ok(card)) => state.push_system(RsiStore::format_scorecard(&card)),
                Ok(Err(e)) => state.push_system(format!("/rsi error: {e}")),
                Err(e) => state.push_system(format!("/rsi task error: {e}")),
            }
        }
        "/good" | "/bad" => {
            if let Some(sid) = state.session_id.clone() {
                let fb = if head == "/good" { "good" } else { "bad" };
                let rt = runtime.clone();
                let fb_owned = fb.to_string();
                match tokio::task::spawn_blocking(move || {
                    rt.rsi.set_latest_feedback(&sid, &fb_owned)
                })
                .await
                {
                    Ok(Ok(Some(tid))) => state
                        .push_system(format!("✓ Feedback '{fb}' recorded ({})", short_id(&tid))),
                    Ok(Ok(None)) => state.push_system("No recent turn in this session to label"),
                    Ok(Err(e)) => state.push_system(format!("{head} failed: {e}")),
                    Err(e) => state.push_system(format!("{head} task failed: {e}")),
                }
            } else {
                state.push_system("No active session");
            }
        }
        "/audit" => {
            let show_recent = parts
                .get(1)
                .is_none_or(|a| !a.trim().eq_ignore_ascii_case("verify"));
            let rt = runtime.clone();
            let (verify_res, recent_res) = tokio::task::spawn_blocking(move || {
                let v = rt.effects.audit_verify();
                let r = if show_recent {
                    Some(rt.effects.audit_recent(10))
                } else {
                    None
                };
                (v, r)
            })
            .await
            .unwrap_or_else(|e| (Err(anyhow::anyhow!(e)), None));
            let mut text = match verify_res {
                Ok(report) => {
                    let s = format_audit_verify_report(&report);
                    state.audit_report = Some(report);
                    s
                }
                Err(e) => format!("⚠ Audit verify error: {e}"),
            };
            if let Some(rec) = recent_res {
                match rec {
                    Ok(records) if !records.is_empty() => {
                        text.push_str("\n── Audit (last 10) ──");
                        for r in records {
                            text.push_str(&format!(
                                "\n• [{}] {} ({}) {}",
                                r.decision,
                                r.kind,
                                if r.ok { "ok" } else { "err" },
                                sanitize_single_line(&r.summary)
                            ));
                        }
                    }
                    Ok(_) => {}
                    Err(e) => text.push_str(&format!("\n/audit recent error: {e}")),
                }
            }
            state.push_system(text);
        }
        "/plugins" => {
            let tools = runtime.plugins.lock().await.list_tools();
            if tools.is_empty() {
                state.push_system("No active MCP tools");
            } else {
                let mut text = String::from("── Active MCP tools ──");
                for t in tools {
                    text.push_str(&format!("\n• {} — {}", t.qualified_name, t.description));
                }
                state.push_system(text);
            }
        }
        "/peers" => {
            let arg = parts.get(1).map(|s| s.trim()).unwrap_or("");
            let peer_cmd = arg
                .strip_prefix("send ")
                .map(|rest| (false, rest))
                .or_else(|| (arg == "send").then_some((false, "")))
                .or_else(|| arg.strip_prefix("draft ").map(|rest| (true, rest)))
                .or_else(|| (arg == "draft").then_some((true, "")));
            if let Some((draft_only, rest)) = peer_cmd {
                let rest = rest.trim_start();
                let mut split = rest.splitn(2, char::is_whitespace);
                let peer_id = split.next().unwrap_or("").trim();
                let body = split.next().unwrap_or("").trim();
                if peer_id.is_empty() || body.is_empty() {
                    state.push_system(if draft_only {
                        "Usage: /peers draft <peer_id> <message>"
                    } else {
                        "Usage: /peers send <peer_id> <message>"
                    });
                } else {
                    match modesty_core::peers::peer_message(
                        runtime, peer_id, body, None, None, None, draft_only,
                    )
                    .await
                    {
                        Ok(v) => {
                            let queued = v
                                .get("queued_draft")
                                .and_then(|b| b.as_bool())
                                .unwrap_or(false);
                            state.push_system(if queued {
                                format!(
                                    "Peer draft queued ({})",
                                    v.get("msg_id").and_then(|s| s.as_str()).unwrap_or("?")
                                )
                            } else {
                                format!(
                                    "Peer message sent ({})",
                                    v.get("msg_id").and_then(|s| s.as_str()).unwrap_or("?")
                                )
                            });
                        }
                        Err(e) => state.push_system(format!(
                            "peer {} failed: {e}",
                            if draft_only { "draft" } else { "send" }
                        )),
                    }
                }
            } else {
                match modesty_core::peers::peer_list(runtime).await {
                    Ok(v) => {
                        let count = v.get("count").and_then(|n| n.as_u64()).unwrap_or(0);
                        if count == 0 {
                            state.push_system(
                                "No active peer contacts. Configure a relay via POST /api/peers/config and pair with /api/peers/card.",
                            );
                        } else {
                            let mut text = format!("── Peer agents ({count}) ──");
                            if let Some(arr) = v.get("contacts").and_then(|c| c.as_array()) {
                                for c in arr {
                                    text.push_str(&format!(
                                        "\n• {} [{}] — {} (hops ≤ {}, last seen {})",
                                        c.get("display_name")
                                            .and_then(|s| s.as_str())
                                            .unwrap_or("?"),
                                        c.get("peer_id").and_then(|s| s.as_str()).unwrap_or("?"),
                                        c.get("trust_tier").and_then(|s| s.as_str()).unwrap_or("?"),
                                        c.get("max_auto_hops")
                                            .and_then(|n| n.as_u64())
                                            .unwrap_or(0),
                                        c.get("last_seen_at")
                                            .and_then(|n| n.as_i64())
                                            .map(|ts| ts.to_string())
                                            .unwrap_or_else(|| "never".to_string()),
                                    ));
                                }
                            }
                            text.push_str(
                                "\nSend: /peers send <peer_id> <message>  |  Force draft: /peers draft <peer_id> <message>",
                            );
                            state.push_system(text);
                        }
                    }
                    Err(e) => state.push_system(format!("peer list failed: {e}")),
                }
            }
        }
        "/motion" | "/fx" => {
            state.motion_enabled = !state.motion_enabled;
            if !state.motion_enabled {
                for m in &mut state.messages {
                    if m.role == Some(Role::Assistant) {
                        let total = m.total_chars();
                        m.revealed_chars = total;
                        m.revealed_pos = total as f32;
                    }
                }
            }
            state.push_system(format!(
                "Motion & liquid-ink flow {}",
                if state.motion_enabled { "ON" } else { "OFF" }
            ));
        }
        "/thinking" => {
            state.thinking_visible = !state.thinking_visible;
            state.push_system(format!(
                "Trace (thinking & effects) {}",
                if state.thinking_visible {
                    "expanded"
                } else {
                    "collapsed"
                }
            ));
        }
        "/auto" | "/yolo" => {
            let next = match parts.get(1).map(|s| s.trim().to_lowercase()).as_deref() {
                Some("on") | Some("true") | Some("1") => true,
                Some("off") | Some("false") | Some("0") => false,
                _ => !runtime.effects.is_auto_approve(),
            };
            runtime.effects.set_auto_approve(next);
            state.auto_approve = next;
            state.push_system(format!(
                "⚡ Auto-approval {} (hard-deny safety rules always active)",
                if next { "ON" } else { "OFF" }
            ));
        }
        "/help" => {
            let mut text = String::from(
                "── Shortcuts ──\n\
                 • Enter queue while working · Ctrl+K recall queued or open commands · Ctrl+D steer next round\n\
                 • F6 Mission · arrows select · Enter inspect · Esc return\n\
                 • Artifacts: c copy · p path · o open · X ZIP · b/n PDF pages\n\
                 • F8 Dictate/finish (Linux) · Ctrl+Z Restore cleared input\n\
                 • Ctrl+P Command Palette · Ctrl+\\ Live Preview Split · Ctrl+R Search\n\
                 • Ctrl+V Paste screenshot for vision · Ctrl+O Artifact Zoom/Source Drawer\n\
                 • Ctrl+G scope switcher · Ctrl+E Sentinel Pulse · Ctrl+F Subagents\n\
                 • Ctrl+M model picker · Ctrl+T thinking · Ctrl+S sessions · Ctrl+B rail · Ctrl+A auto\n\
                 • Tab autocomplete (/ or @file) or toggle trace · Esc cancel / close\n\
                 • Shift+Enter / Ctrl+J newline · Alt+↑/↓ history · PgUp/PgDn scroll\n\
                 • Click turn/tool rows or artifact headers to toggle · Drag to select text (Ctrl+Y)\n\
                 \n── Commands ──",
            );
            for (c, desc) in SLASH_COMMANDS {
                text.push_str(&format!("\n• {:<11} {}", c, desc));
            }
            state.push_system(text);
            // The list is taller than most panes; open it at its first line.
            state.show_last_note_from_top = true;
        }
        _ => state.push_system(format!("Unknown command: {head} (try /help)")),
    }
}
