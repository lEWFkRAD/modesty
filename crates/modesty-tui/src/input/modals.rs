use super::modal_artifacts::handle_artifacts_modal_key;
use super::modal_palette::handle_palette_modal_key;
use super::modal_subagents::handle_subagents_modal_key;
use super::{apply_scope_selection, spawn_github_check_task, spawn_github_install_task};
use crate::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use modesty_core::{ModestyRuntime, SentinelCase, StreamEvent};
use std::sync::Arc;

pub(super) async fn handle_modal_key(
    state: &mut AppState,
    mut modal: ActiveModal,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    if matches!(modal, ActiveModal::SessionPicker { .. }) {
        use crate::state::workspace;
        match key.code {
            KeyCode::Tab => {
                let cmd = if state.workspace.archived {
                    "/sessions"
                } else {
                    "/reopen"
                };
                workspace::command(state, runtime, cmd, "").await;
                return;
            }
            KeyCode::Backspace => {
                state.workspace.query.pop();
                workspace::filter(state);
                return;
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if state.workspace.query.chars().count() < 96 {
                    state.workspace.query.push(c);
                }
                workspace::filter(state);
                return;
            }
            _ => {}
        }
    }
    if matches!(modal, ActiveModal::Subagents { .. }) {
        handle_subagents_modal_key(state, modal, key, runtime, ev_tx).await;
        return;
    }
    if matches!(modal, ActiveModal::Artifacts(_)) {
        handle_artifacts_modal_key(state, modal, key, runtime).await;
        return;
    }
    if matches!(
        modal,
        ActiveModal::CommandPalette(_) | ActiveModal::ThemePicker { .. }
    ) {
        handle_palette_modal_key(state, modal, key, runtime, ev_tx).await;
        return;
    }
    match &mut modal {
        ActiveModal::SentinelDrawer { cases, selected } => match key.code {
            KeyCode::Esc => return,
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = selected.saturating_sub(1);
                state.modal = Some(modal);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if *selected + 1 < cases.len() {
                    *selected += 1;
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                if let Some(target) = cases.get(*selected).cloned() {
                    match runtime.resolve_sentinel_case(&target.id, "approved").await {
                        Ok(updated) => {
                            state.upsert_sentinel_case(scrub_sentinel_case(
                                runtime,
                                updated.clone(),
                            ));
                            state.audit_check.request(&runtime.effects, Reply::Seal);
                            let note = updated
                                .resolution_note
                                .unwrap_or_else(|| "approved".to_string());
                            state.push_system(format!(
                                "✓ Sentinel approved '{}': {}",
                                target.title, note
                            ));
                        }
                        Err(e) => {
                            state.push_system(format!(
                                "⚠ Sentinel approve failed for '{}': {e}",
                                target.title
                            ));
                        }
                    }
                    let fresh: Vec<SentinelCase> = runtime
                        .list_sentinel_cases(Some("open"))
                        .await
                        .unwrap_or_else(|_| state.open_sentinels.clone())
                        .into_iter()
                        .map(|c| scrub_sentinel_case(runtime, c))
                        .collect();
                    state.open_sentinels = fresh.clone();
                    let next_sel = (*selected).min(fresh.len().saturating_sub(1));
                    state.modal = Some(ActiveModal::SentinelDrawer {
                        cases: fresh,
                        selected: next_sel,
                    });
                    return;
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                if let Some(target) = cases.get(*selected).cloned() {
                    match runtime.resolve_sentinel_case(&target.id, "dismissed").await {
                        Ok(updated) => {
                            state.upsert_sentinel_case(scrub_sentinel_case(runtime, updated));
                            state.audit_check.request(&runtime.effects, Reply::Seal);
                            state.push_system(format!("· Sentinel dismissed '{}'", target.title));
                        }
                        Err(e) => {
                            state.push_system(format!(
                                "⚠ Sentinel dismiss failed for '{}': {e}",
                                target.title
                            ));
                        }
                    }
                    let fresh: Vec<SentinelCase> = runtime
                        .list_sentinel_cases(Some("open"))
                        .await
                        .unwrap_or_else(|_| state.open_sentinels.clone())
                        .into_iter()
                        .map(|c| scrub_sentinel_case(runtime, c))
                        .collect();
                    state.open_sentinels = fresh.clone();
                    let next_sel = (*selected).min(fresh.len().saturating_sub(1));
                    state.modal = Some(ActiveModal::SentinelDrawer {
                        cases: fresh,
                        selected: next_sel,
                    });
                    return;
                }
                state.modal = Some(modal);
                return;
            }
            _ => {
                state.modal = Some(modal);
                return;
            }
        },
        ActiveModal::AskUser {
            id,
            question: _,
            options,
            multi_select,
            cursor,
            checked,
            custom_input,
        } => match key.code {
            KeyCode::Esc => {
                let ask_id = id.clone();
                let _ = runtime
                    .resolve_ask_user(&ask_id, String::new(), Vec::new())
                    .await;
                state.live_status = Some("continuing".to_string());
                state.push_system("· Dismissed question");
                return;
            }
            KeyCode::Up => {
                *cursor = cursor.saturating_sub(1);
                state.modal = Some(modal);
                return;
            }
            KeyCode::Down => {
                if *cursor < options.len() {
                    *cursor += 1;
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Tab => {
                if *cursor < options.len() {
                    *cursor = options.len();
                } else {
                    *cursor = 0;
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char(' ') => {
                if *cursor < options.len() && *multi_select {
                    if let Some(slot) = checked.get_mut(*cursor) {
                        *slot = !*slot;
                    }
                } else if *cursor >= options.len() || options.is_empty() || !custom_input.is_empty()
                {
                    *cursor = options.len();
                    custom_input.push(' ');
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Backspace => {
                custom_input.pop();
                state.modal = Some(modal);
                return;
            }
            KeyCode::Enter => {
                let ask_id = id.clone();
                let (answer, selected) = build_ask_user_submission(
                    options,
                    *multi_select,
                    *cursor,
                    checked,
                    custom_input,
                );
                let display = if !answer.is_empty() {
                    answer.clone()
                } else if !selected.is_empty() {
                    selected.join(", ")
                } else {
                    "(empty)".to_string()
                };
                let resolved = runtime.resolve_ask_user(&ask_id, answer, selected).await;
                state.live_status = Some("continuing".to_string());
                let m = state.ensure_assistant();
                if resolved {
                    m.push_tir(format!("✓ Answered: {}", sanitize_single_line(&display)));
                } else {
                    m.push_tir(format!(
                        "⚠ Answer timed out before submit: {}",
                        sanitize_single_line(&display)
                    ));
                }
                return;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                *cursor = options.len();
                custom_input.push(c);
                state.modal = Some(modal);
                return;
            }
            _ => {
                state.modal = Some(modal);
                return;
            }
        },
        ActiveModal::Sites {
            snapshot,
            selected,
            logs_preview,
            logs_scroll,
        } => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                return;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = selected.saturating_sub(1);
                *logs_scroll = 0;
                state.modal = Some(modal);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if *selected + 1 < snapshot.sites.len() {
                    *selected += 1;
                    *logs_scroll = 0;
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::PageUp => {
                *logs_scroll = logs_scroll.saturating_sub(6);
                state.modal = Some(modal);
                return;
            }
            KeyCode::PageDown => {
                *logs_scroll = logs_scroll.saturating_add(6);
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char('r') => {
                *snapshot = runtime.sites.list_snapshot().await;
                if !snapshot.sites.is_empty() && *selected >= snapshot.sites.len() {
                    *selected = snapshot.sites.len() - 1;
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Enter | KeyCode::Char('l') => {
                if let Some(target) = snapshot.sites.get(*selected).cloned() {
                    if target.has_command {
                        match runtime.sites.site_logs(&target.id, 60).await {
                            Ok(res) => {
                                *logs_preview = Some(res);
                                *logs_scroll = 0;
                            }
                            Err(e) => {
                                state.push_system(format!(
                                    "⚠ Site logs error for {}: {e}",
                                    target.id
                                ));
                            }
                        }
                    } else {
                        state.push_system(format!("🌐 {} — {}", target.name, target.url));
                    }
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char('s') => {
                if let Some(target) = snapshot.sites.get(*selected).cloned() {
                    if target.managed {
                        let res = if target.serving {
                            runtime.sites.stop_site(&target.id).await
                        } else {
                            let policy = runtime.effects.policy();
                            runtime.sites.start_site(&target.id, &policy).await
                        };
                        match res {
                            Ok(v) => {
                                let verb = if v.serving { "Started" } else { "Stopped" };
                                state.push_system(format!("🌐 {verb} {} ({})", v.name, v.url));
                            }
                            Err(e) => state.push_system(format!("⚠ Site toggle failed: {e}")),
                        }
                        *snapshot = runtime.sites.list_snapshot().await;
                    }
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char('R') => {
                if let Some(target) = snapshot.sites.get(*selected).cloned() {
                    if target.managed {
                        let policy = runtime.effects.policy();
                        match runtime.sites.restart_site(&target.id, &policy).await {
                            Ok(v) => {
                                state.push_system(format!("↻ Restarted {} ({})", v.name, v.url))
                            }
                            Err(e) => state.push_system(format!("⚠ Site restart failed: {e}")),
                        }
                        *snapshot = runtime.sites.list_snapshot().await;
                    }
                }
                state.modal = Some(modal);
                return;
            }
            _ => {
                state.modal = Some(modal);
                return;
            }
        },
        ActiveModal::BackgroundTasks {
            tasks,
            selected,
            output_preview,
            output_scroll,
        } => match key.code {
            KeyCode::Esc => {
                state.bg_confirm_kill = None;
                return;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = selected.saturating_sub(1);
                *output_scroll = 0;
                state.bg_confirm_kill = None;
                state.modal = Some(modal);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if *selected + 1 < tasks.len() {
                    *selected += 1;
                    *output_scroll = 0;
                }
                state.bg_confirm_kill = None;
                state.modal = Some(modal);
                return;
            }
            KeyCode::PageUp => {
                *output_scroll = output_scroll.saturating_sub(6);
                state.modal = Some(modal);
                return;
            }
            KeyCode::PageDown => {
                *output_scroll = output_scroll.saturating_add(6);
                state.modal = Some(modal);
                return;
            }
            KeyCode::Enter => {
                state.bg_confirm_kill = None;
                if let Some(target) = tasks.get(*selected).cloned() {
                    match runtime.read_bg_task_output(&target.id, 40).await {
                        Ok(mut out) => {
                            out.output = runtime.scrub(&out.output);
                            *output_preview = Some(out);
                            *output_scroll = 0;
                        }
                        Err(e) => {
                            state.push_system(format!(
                                "⚠ Failed to read output for {}: {e}",
                                short_id(&target.id)
                            ));
                        }
                    }
                    *tasks = runtime.list_bg_tasks().await;
                    if !tasks.is_empty() && *selected >= tasks.len() {
                        *selected = tasks.len() - 1;
                    }
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Char('K') => {
                if let Some(target) = tasks.get(*selected).cloned() {
                    if state.bg_confirm_kill.as_deref() != Some(target.id.as_str()) {
                        state.bg_confirm_kill = Some(target.id.clone());
                        state.modal = Some(modal);
                        return;
                    }
                    state.bg_confirm_kill = None;
                    match runtime.kill_bg_task(&target.id).await {
                        Ok(info) => {
                            state.push_system(format!(
                                "✗ Killed background task {} ({}) [{}]",
                                short_id(&info.id),
                                info.label,
                                info.status
                            ));
                            state.audit_check.request(&runtime.effects, Reply::Seal);
                            if output_preview.as_ref().is_some_and(|o| o.id == target.id) {
                                *output_preview =
                                    runtime.read_bg_task_output(&target.id, 40).await.ok().map(
                                        |mut o| {
                                            o.output = runtime.scrub(&o.output);
                                            o
                                        },
                                    );
                            }
                        }
                        Err(e) => {
                            state.push_system(format!(
                                "⚠ Kill failed for {}: {e}",
                                short_id(&target.id)
                            ));
                        }
                    }
                    *tasks = runtime.list_bg_tasks().await;
                    if tasks.is_empty() {
                        *selected = 0;
                    } else if *selected >= tasks.len() {
                        *selected = tasks.len() - 1;
                    }
                }
                state.modal = Some(modal);
                return;
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                state.bg_confirm_kill = None;
                *tasks = runtime.list_bg_tasks().await;
                if tasks.is_empty() {
                    *selected = 0;
                    *output_preview = None;
                } else {
                    if *selected >= tasks.len() {
                        *selected = tasks.len() - 1;
                    }
                    if output_preview.is_some() {
                        if let Some(target) = tasks.get(*selected) {
                            *output_preview =
                                runtime.read_bg_task_output(&target.id, 40).await.ok().map(
                                    |mut o| {
                                        o.output = runtime.scrub(&o.output);
                                        o
                                    },
                                );
                        }
                    }
                }
                state.modal = Some(modal);
                return;
            }
            _ => {
                state.bg_confirm_kill = None;
                state.modal = Some(modal);
                return;
            }
        },
        ActiveModal::Update(upd) => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    state.update_last_state = Some((**upd).clone());
                    return;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    upd.scroll = upd.scroll.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    upd.scroll = upd.scroll.saturating_add(1);
                }
                KeyCode::PageUp => {
                    upd.scroll = upd.scroll.saturating_sub(6);
                }
                KeyCode::PageDown => {
                    upd.scroll = upd.scroll.saturating_add(6);
                }
                KeyCode::Char('r') => {
                    if !state.update_in_flight {
                        let repo = upd.repo.clone();
                        upd.phase = UpdatePhase::Checking;
                        upd.error = None;
                        upd.auto_install = false;
                        upd.force_install = false;
                        upd.last_logged_download = None;
                        upd.push_log(format!("Re-checking github.com/{repo}…"));
                        state.update_in_flight = true;
                        spawn_github_check_task(state, runtime, repo).await;
                    }
                }
                KeyCode::Enter | KeyCode::Char('i') | KeyCode::Char('I') => {
                    if !state.update_in_flight {
                        if let Some(check) = upd.check.clone() {
                            if check.asset.is_none() {
                                upd.push_log(format!(
                                    "No prebuilt binary for {}-{} in {}.",
                                    check.target_os, check.target_arch, check.tag_name
                                ));
                            } else if check.update_available {
                                upd.error = None;
                                upd.last_logged_download = None;
                                state.update_in_flight = true;
                                spawn_github_install_task(state, runtime, check, false).await;
                            } else {
                                upd.push_log(format!(
                                        "Already on latest release (v{}). Press [f] to force reinstall.",
                                        check.current_version
                                    ));
                            }
                        }
                    }
                }
                KeyCode::Char('f') | KeyCode::Char('F') => {
                    if !state.update_in_flight {
                        if let Some(check) = upd.check.clone() {
                            if check.asset.is_none() {
                                upd.push_log(format!(
                                    "No prebuilt binary for {}-{} in {}.",
                                    check.target_os, check.target_arch, check.tag_name
                                ));
                            } else {
                                upd.error = None;
                                upd.last_logged_download = None;
                                state.update_in_flight = true;
                                spawn_github_install_task(state, runtime, check, true).await;
                            }
                        }
                    }
                }
                KeyCode::Char('R') if upd.phase == UpdatePhase::Completed => {
                    if let Some(res) = upd.result.as_ref() {
                        state.restart_after_exit = Some(res.dest_path.clone());
                        state.should_quit = true;
                        return;
                    }
                }
                _ => {}
            }
            state.modal = Some(modal);
            return;
        }
        _ => {}
    }

    match key.code {
        KeyCode::Esc => {}
        KeyCode::Up | KeyCode::Char('k') => {
            match &mut modal {
                ActiveModal::ModelPicker { selected, .. }
                | ActiveModal::SessionPicker { selected, .. }
                | ActiveModal::ScopePicker { selected, .. } => {
                    *selected = selected.saturating_sub(1);
                }
                _ => {}
            }
            state.modal = Some(modal);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            match &mut modal {
                ActiveModal::ModelPicker { models, selected } => {
                    if *selected + 1 < models.len() {
                        *selected += 1;
                    }
                }
                ActiveModal::SessionPicker { sessions, selected } => {
                    if *selected + 1 < sessions.len() {
                        *selected += 1;
                    }
                }
                ActiveModal::ScopePicker { scopes, selected } if *selected + 1 < scopes.len() => {
                    *selected += 1;
                }
                _ => {}
            }
            state.modal = Some(modal);
        }
        KeyCode::Enter => match modal {
            ActiveModal::ModelPicker { models, selected } => {
                if let Some(m) = models.get(selected) {
                    runtime.set_model(&m.id).await;
                    state.active_model = m.id.clone();
                    persist_model_thinking(runtime).await;
                    state.push_system(format!("✦ Switched model to {}", m.id));
                }
            }
            ActiveModal::SessionPicker { sessions, selected } => {
                if let Some(s) = sessions.get(selected) {
                    load_session_into_state(state, runtime, &s.id).await;
                    if state.session_id.as_ref() != Some(&s.id) {
                        return;
                    }
                    if state.workspace.archived {
                        crate::state::workspace::command(state, runtime, "/unarchive", "").await;
                    }
                    state.push_system(format!(
                        "── Loaded session {} ({}) ──",
                        short_id(&s.id),
                        s.title
                    ));
                }
            }
            ActiveModal::ScopePicker { scopes, selected } => {
                if let Some(sc) = scopes.get(selected) {
                    apply_scope_selection(state, runtime, &sc.name).await;
                }
            }
            _ => {}
        },
        _ => {
            state.modal = Some(modal);
        }
    }
}

pub(crate) fn build_ask_user_submission(
    options: &[String],
    multi_select: bool,
    cursor: usize,
    checked: &[bool],
    custom_input: &str,
) -> (String, Vec<String>) {
    let custom = custom_input.trim();
    if multi_select {
        let mut selected: Vec<String> = options
            .iter()
            .enumerate()
            .filter(|&(i, _)| checked.get(i).copied().unwrap_or(false))
            .map(|(_, opt)| opt.clone())
            .collect();
        if selected.is_empty() && custom.is_empty() {
            if let Some(opt) = options.get(cursor) {
                selected.push(opt.clone());
            }
        }
        let answer = if !custom.is_empty() {
            custom.to_string()
        } else {
            selected.join(", ")
        };
        (answer, selected)
    } else if cursor >= options.len() || options.is_empty() || !custom.is_empty() {
        (custom.to_string(), Vec::new())
    } else if let Some(opt) = options.get(cursor) {
        (opt.clone(), vec![opt.clone()])
    } else {
        (String::new(), Vec::new())
    }
}
