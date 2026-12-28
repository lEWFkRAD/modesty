use crate::*;
use modesty_core::{
    check_github_release, install_github_release, resolve_github_token, validate_github_repo,
    GithubInstallOptions, GithubReleaseCheck, ModestyRuntime, StreamEvent, UpdateProgressEvent,
};
use modesty_effects::AuditVerifyReport;
use std::sync::Arc;
use std::time::Instant;

pub(crate) async fn apply_scope_selection(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    scope_name: &str,
) {
    if !crate::state::workspace::leave(state, runtime).await {
        return;
    }
    let target = if scope_name.eq_ignore_ascii_case("default") {
        None
    } else {
        Some(scope_name)
    };
    match runtime
        .set_active_scope(target, state.session_id.as_deref())
        .await
    {
        Ok(resolved) => {
            state.ease.reset();
            state.history.clear();
            state.history_idx = None;
            state.stop_flow();
            state.clear_input();
            state.mission = Default::default();
            state.active_scope = resolved.clone();
            crate::state::workspace::restore(state, runtime).await;
            match resolved {
                Some(def) => {
                    let lock_note = if def.no_rsi_export {
                        " 🔒 No-Export (RSI training export locked)"
                    } else {
                        ""
                    };
                    let mut msg = format!(
                        "✦ Switched scope → [{}]{} · bank: {}",
                        def.label, lock_note, def.hindsight_bank
                    );
                    if let Some(reason) = def.locked_reason {
                        msg.push_str(&format!("\n  {reason}"));
                    }
                    state.push_system(msg);
                }
                None => {
                    state.push_system("✦ Switched scope → [Default]");
                }
            }
        }
        Err(e) => {
            state.push_system(format!("⚠ Scope switch failed: {e}"));
        }
    }
}

pub(crate) async fn launch_chat_turn(
    state: &mut AppState,
    input: &str,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    if state.is_streaming() || state.pending().is_some() {
        state.queue_followup(input);
        return;
    }
    let attached_imgs = std::mem::take(&mut state.pending_images);
    let data_urls: Vec<String> = attached_imgs.iter().map(|i| i.data_url.clone()).collect();
    let user_files: Vec<crate::artifacts::AttachedFileRef> = attached_imgs
        .iter()
        .filter_map(|i| {
            let p = i.saved_path.clone()?;
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image.png")
                .to_string();
            Some(crate::artifacts::AttachedFileRef {
                path: p,
                label: i.label.clone(),
                name,
                size,
            })
        })
        .collect();
    for img in &attached_imgs {
        state.insert_inline_pixel_status(
            img.id.clone(),
            crate::artifacts::PixelStatus::Ready(img.decoded.clone()),
        );
    }

    state.push_user(runtime.scrub(input));
    if !user_files.is_empty() {
        if let Some(last) = state.messages.last_mut() {
            last.attached_files = user_files;
        }
    }
    state.send_pulse_at = Some(Instant::now());
    state.turn_active = true;
    state.live_status = Some("connecting".to_string());
    state.live_status_expires = None;
    state.turn_started = Some(Instant::now());
    let sid = match state.session_id.clone() {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            state.session_id = Some(id.clone());
            id
        }
    };
    let rt = runtime.clone();
    let tx = ev_tx.clone();
    let prompt_owned = input.to_string();
    let (sender, inbox) = tokio::sync::mpsc::channel(8);
    state.flow.sender = Some(sender);
    let imgs_opt = (!data_urls.is_empty()).then_some(data_urls);
    state.active_turn = Some(tokio::spawn(async move {
        if let Err(e) = rt
            .run_steerable_turn(&sid, &prompt_owned, imgs_opt, tx.clone(), inbox)
            .await
        {
            let _ = tx.send(StreamEvent::Error {
                message: e.to_string(),
            });
        }
    }));
}

pub(crate) fn format_audit_verify_report(report: &AuditVerifyReport) -> String {
    let short_head: String = report.head_hash.chars().take(16).collect();
    if report.ok {
        let legacy = if report.legacy_unhashed > 0 {
            format!(" ({} legacy unhashed)", report.legacy_unhashed)
        } else {
            String::new()
        };
        format!(
            "✓ Audit Seal Checked — {}/{} entries verified{} · SHA-256 head: {}",
            report.verified, report.total, legacy, short_head
        )
    } else {
        let broken = match (report.broken_rowid, report.broken_id.as_deref()) {
            (Some(row), Some(id)) => format!(" at row {row} (id {})", short_id(id)),
            (Some(row), None) => format!(" at row {row}"),
            _ => String::new(),
        };
        format!(
            "⚠ AUDIT SEAL BROKEN{broken} — {}/{} verified · head: {}\n  {}\n  {}",
            report.verified, report.total, short_head, report.message, SEAL_BROKEN_BANNER
        )
    }
}

pub(crate) async fn open_model_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let models = runtime.list_models().await;
    let selected = models
        .iter()
        .position(|m| m.id == state.active_model)
        .unwrap_or(0);
    state.modal = Some(ActiveModal::ModelPicker { models, selected });
}

pub(crate) async fn open_session_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    crate::state::workspace::command(state, runtime, "/sessions", "").await;
}

pub(crate) fn open_scope_picker(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let scopes = runtime.scopes().list();
    let cur_name = state
        .active_scope
        .as_ref()
        .map(|s| s.name.as_str())
        .unwrap_or("default");
    let selected = scopes
        .iter()
        .position(|s| s.name.eq_ignore_ascii_case(cur_name))
        .unwrap_or(0);
    state.modal = Some(ActiveModal::ScopePicker { scopes, selected });
}

pub(crate) async fn open_sentinel_drawer(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let cases: Vec<SentinelCase> = runtime
        .list_sentinel_cases(Some("open"))
        .await
        .unwrap_or_else(|_| state.open_sentinels.clone())
        .into_iter()
        .map(|c| scrub_sentinel_case(runtime, c))
        .collect();
    state.open_sentinels = cases.clone();
    state.modal = Some(ActiveModal::SentinelDrawer { cases, selected: 0 });
}

pub(crate) async fn open_sites_modal(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let snapshot = runtime.sites.list_snapshot().await;
    state.modal = Some(ActiveModal::Sites {
        snapshot,
        selected: 0,
        logs_preview: None,
        logs_scroll: 0,
    });
}

pub(crate) async fn open_bg_tasks_modal(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let tasks = runtime.list_bg_tasks().await;
    state.modal = Some(ActiveModal::BackgroundTasks {
        tasks,
        selected: 0,
        output_preview: None,
        output_scroll: 0,
    });
}

async fn resolve_runtime_github_token(runtime: &Arc<ModestyRuntime>) -> Option<String> {
    let vault = runtime.vault.read().await;
    let vault_tok = modesty_core::resolve_secret_handle(&vault, "secret://github/token");
    resolve_github_token(vault_tok)
}

pub(crate) async fn spawn_github_check_task(
    state: &AppState,
    runtime: &Arc<ModestyRuntime>,
    repo: String,
) {
    let Some(tx) = state.update_tx.clone() else {
        return;
    };
    let token = resolve_runtime_github_token(runtime).await;
    let cur_ver = env!("CARGO_PKG_VERSION").to_string();
    tokio::spawn(async move {
        match check_github_release(&repo, &cur_ver, token.as_deref(), None).await {
            Ok(check) => {
                let _ = tx.send(UpdateProgressEvent::Checked(Box::new(check)));
            }
            Err(e) => {
                let _ = tx.send(UpdateProgressEvent::Failed(e.to_string()));
            }
        }
    });
}

pub(crate) async fn spawn_github_install_task(
    state: &AppState,
    runtime: &Arc<ModestyRuntime>,
    check: GithubReleaseCheck,
    force: bool,
) {
    let Some(tx) = state.update_tx.clone() else {
        return;
    };
    let token = resolve_runtime_github_token(runtime).await;
    let desktop_assets_dir = runtime.data_dir_path().join("desktop");
    tokio::spawn(async move {
        let res = install_github_release(
            &check,
            GithubInstallOptions {
                dest_path: None,
                include_desktop: true,
                desktop_dest_path: None,
                desktop_assets_dir: Some(desktop_assets_dir),
                force,
                skip_smoke: false,
                token,
                allow_insecure_localhost: false,
            },
            Some(tx.clone()),
        )
        .await;
        if let Err(e) = res {
            let _ = tx.send(UpdateProgressEvent::Failed(e.to_string()));
        }
    });
}

pub(crate) async fn open_update_modal(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    arg: Option<&str>,
) {
    if state.update_in_flight {
        if let Some(prev) = state.update_last_state.clone() {
            state.modal = Some(ActiveModal::Update(Box::new(prev)));
            return;
        }
    }

    let trimmed = arg.map(str::trim).unwrap_or("");
    let (repo_raw, auto_install, force_install) = match trimmed.to_ascii_lowercase().as_str() {
        "" | "check" => (runtime.config.resolved_github_repo(), false, false),
        "now" | "install" | "run" | "latest" => {
            (runtime.config.resolved_github_repo(), true, false)
        }
        "force" | "reinstall" => (runtime.config.resolved_github_repo(), true, true),
        _ if trimmed.contains('/') => (trimmed.to_string(), false, false),
        _ => {
            state.push_system("Usage: /update [check|now|install|force|<owner/repo>]");
            return;
        }
    };

    let repo = match validate_github_repo(&repo_raw) {
        Ok(r) => r,
        Err(e) => {
            state.push_system(format!("⚠ /update invalid repository: {e}"));
            return;
        }
    };

    let modal_state = UpdateModalState::new(repo.clone(), auto_install, force_install);
    state.update_last_state = Some(modal_state.clone());
    state.modal = Some(ActiveModal::Update(Box::new(modal_state)));
    state.update_in_flight = true;
    spawn_github_check_task(state, runtime, repo).await;
}

pub(crate) async fn open_subagents_modal(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    scope_all: bool,
) {
    let filter = if scope_all {
        None
    } else {
        state.session_id.as_deref()
    };
    let mut items = runtime.list_subagents(filter).await;
    let mut effective_all = scope_all;
    if items.is_empty() && !scope_all {
        let all_items = runtime.list_subagents(None).await;
        if !all_items.is_empty() {
            items = all_items;
            effective_all = true;
        }
    }
    let detail = if let Some(first) = items.first() {
        runtime
            .inspect_subagent(&first.id, 120, true)
            .await
            .ok()
            .map(Box::new)
    } else {
        None
    };
    state.modal = Some(ActiveModal::Subagents {
        items,
        selected: 0,
        scope_all: effective_all,
        detail,
        tab: 0,
        scroll: 0,
        input_mode: SubagentModalInput::None,
        input_buf: String::new(),
    });
}

pub(crate) async fn open_artifacts_modal(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    arg: Option<&str>,
    prefer_fullscreen: bool,
) {
    let trimmed = arg.map(str::trim).unwrap_or("");
    let mut scope_all = false;
    let mut items = if trimmed.eq_ignore_ascii_case("all") {
        scope_all = true;
        super::modal_artifacts::load_all_session_artifacts(runtime).await
    } else if !trimmed.is_empty() {
        let p = std::path::Path::new(trimmed.trim_matches(|c| c == '"' || c == '\''));
        match crate::artifacts::load_artifact_from_path(p, None, None) {
            Ok(item) => {
                let mut list = vec![item];
                for existing in crate::artifacts::extract_artifacts_from_state(state) {
                    if !list.iter().any(|a| a.id == existing.id) {
                        list.push(existing);
                    }
                }
                list
            }
            Err(e) => {
                state.push_system(format!("⚠ Artifact view failed: {e}"));
                return;
            }
        }
    } else {
        crate::artifacts::extract_artifacts_from_state(state)
    };

    // If current session has no artifacts yet, automatically scan all sessions so the viewer is useful immediately.
    if items.is_empty() && trimmed.is_empty() {
        let all_items = super::modal_artifacts::load_all_session_artifacts(runtime).await;
        if !all_items.is_empty() {
            items = all_items;
            scope_all = true;
        }
    }

    let mut modal_state =
        crate::artifacts::ArtifactModalState::new(items, scope_all, prefer_fullscreen);
    for (id, status) in state.inline_pixels.iter() {
        modal_state.insert_pixel_status(id.clone(), status.clone());
    }
    super::modal_artifacts::ensure_pixel_render_started(state, &mut modal_state);
    state.modal = Some(ActiveModal::Artifacts(Box::new(modal_state)));
}

pub(crate) async fn open_command_palette(state: &mut AppState, runtime: &Arc<ModestyRuntime>) {
    let models = runtime.list_models().await;
    let sessions = runtime
        .sessions
        .list_open_sessions()
        .await
        .unwrap_or_default();
    let pm = crate::palette_search::PaletteModalState::build(state, models, sessions);
    state.modal = Some(ActiveModal::CommandPalette(Box::new(pm)));
}

pub(crate) fn open_theme_picker(state: &mut AppState) {
    let selected = crate::palette_search::ALL_TUI_THEMES
        .iter()
        .position(|&t| t == state.theme)
        .unwrap_or(0);
    state.modal = Some(ActiveModal::ThemePicker {
        selected,
        prev_theme: state.theme,
    });
}
