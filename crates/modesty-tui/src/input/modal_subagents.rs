use crate::*;
use crossterm::event::{KeyCode, KeyEvent};
use modesty_core::{ModestyRuntime, StreamEvent, SubagentSpawnRequest};
use std::sync::Arc;

pub(super) async fn handle_subagents_modal_key(
    state: &mut AppState,
    mut modal: ActiveModal,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    let _ = ev_tx;
    if let ActiveModal::Subagents {
        items,
        selected,
        scope_all,
        detail,
        tab,
        scroll,
        input_mode,
        input_buf,
    } = &mut modal
    {
        // Input capture mode (steer / quick spawn)
        if !matches!(input_mode, SubagentModalInput::None) {
            match key.code {
                KeyCode::Esc => {
                    *input_mode = SubagentModalInput::None;
                    input_buf.clear();
                }
                KeyCode::Backspace => {
                    input_buf.pop();
                }
                KeyCode::Enter => {
                    let val = std::mem::take(input_buf);
                    let trimmed = val.trim().to_string();
                    let mode_taken = std::mem::replace(input_mode, SubagentModalInput::None);
                    match mode_taken {
                        SubagentModalInput::Steer { interrupt } => {
                            if !trimmed.is_empty() {
                                let (force_int, clean_msg) =
                                    if let Some(rest) = trimmed.strip_prefix('!') {
                                        (true, rest.trim().to_string())
                                    } else {
                                        (interrupt, trimmed)
                                    };
                                if let Some(target) = items.get(*selected).cloned() {
                                    match runtime
                                        .steer_subagent(
                                            &target.id,
                                            "human",
                                            &clean_msg,
                                            force_int,
                                            None,
                                            Some(ev_tx.clone()),
                                        )
                                        .await
                                    {
                                        Ok((resumed, info)) => {
                                            let verb = if resumed {
                                                "Resumed"
                                            } else if force_int {
                                                "Interrupted & steered"
                                            } else {
                                                "Steered"
                                            };
                                            state.push_system(format!(
                                                "↗ {verb} {} ({})",
                                                info.role, info.id
                                            ));
                                            let filter = if *scope_all {
                                                None
                                            } else {
                                                state.session_id.as_deref()
                                            };
                                            let prior = items.get(*selected).map(|a| a.id.clone());
                                            *items = runtime.list_subagents(filter).await;
                                            if let Some(index) = items
                                                .iter()
                                                .position(|a| Some(&a.id) == prior.as_ref())
                                            {
                                                *selected = index;
                                            }
                                            *detail = runtime
                                                .inspect_subagent(&target.id, 120, true)
                                                .await
                                                .ok()
                                                .map(Box::new);
                                            state.session_subagents = runtime
                                                .list_subagents(state.session_id.as_deref())
                                                .await;
                                        }
                                        Err(e) => {
                                            state.push_system(format!("⚠ Steer failed: {e}"));
                                            // Keep the text, so that it can be sent again.
                                            *input_buf = val;
                                            *input_mode = SubagentModalInput::Steer { interrupt };
                                        }
                                    }
                                }
                            }
                        }
                        SubagentModalInput::SpawnRole => {
                            let role = if trimmed.is_empty() {
                                "research".to_string()
                            } else {
                                trimmed
                            };
                            *input_mode = SubagentModalInput::SpawnPrompt { role };
                        }
                        SubagentModalInput::SpawnPrompt { role } => {
                            if !trimmed.is_empty() {
                                let sid = state.session_id.clone().unwrap_or_default();
                                let req = SubagentSpawnRequest {
                                    parent_session_id: sid,
                                    role: role.clone(),
                                    persona: role.clone(),
                                    prompt: trimmed,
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
                                        state.push_system(format!(
                                            "⚡ Spawned subagent {} ({})",
                                            info.role, info.id
                                        ));
                                        let filter = if *scope_all {
                                            None
                                        } else {
                                            state.session_id.as_deref()
                                        };
                                        let prior = items.get(*selected).map(|a| a.id.clone());
                                        *items = runtime.list_subagents(filter).await;
                                        if let Some(index) =
                                            items.iter().position(|a| Some(&a.id) == prior.as_ref())
                                        {
                                            *selected = index;
                                        }
                                        *selected =
                                            items.iter().position(|i| i.id == info.id).unwrap_or(0);
                                        *detail = runtime
                                            .inspect_subagent(&info.id, 120, true)
                                            .await
                                            .ok()
                                            .map(Box::new);
                                        state.session_subagents = runtime
                                            .list_subagents(state.session_id.as_deref())
                                            .await;
                                    }
                                    Err(e) => {
                                        state.push_system(format!("⚠ Spawn failed: {e}"));
                                    }
                                }
                            }
                        }
                        SubagentModalInput::None => {}
                    }
                }
                KeyCode::Char(c) => {
                    input_buf.push(c);
                }
                _ => {}
            }
            state.modal = Some(modal);
            return;
        }

        match key.code {
            KeyCode::Esc => return,
            KeyCode::Up | KeyCode::Char('k') => {
                if *selected > 0 {
                    *selected -= 1;
                    *scroll = 0;
                    if let Some(sel) = items.get(*selected) {
                        *detail = runtime
                            .inspect_subagent(&sel.id, 120, true)
                            .await
                            .ok()
                            .map(Box::new);
                    }
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if *selected + 1 < items.len() {
                    *selected += 1;
                    *scroll = 0;
                    if let Some(sel) = items.get(*selected) {
                        *detail = runtime
                            .inspect_subagent(&sel.id, 120, true)
                            .await
                            .ok()
                            .map(Box::new);
                    }
                }
            }
            KeyCode::Char('1') => {
                *tab = 0;
                *scroll = 0;
            }
            KeyCode::Char('2') => {
                *tab = 1;
                *scroll = 0;
            }
            KeyCode::Char('3') => {
                *tab = 2;
                *scroll = 0;
            }
            KeyCode::Tab => {
                *tab = (*tab + 1) % 3;
                *scroll = 0;
            }
            KeyCode::PageUp => {
                *scroll = scroll.saturating_sub(8);
            }
            KeyCode::PageDown => {
                *scroll = scroll.saturating_add(8);
            }
            KeyCode::Char('s') | KeyCode::Enter => {
                if !items.is_empty() {
                    *input_mode = SubagentModalInput::Steer { interrupt: false };
                    input_buf.clear();
                }
            }
            KeyCode::Char('i') | KeyCode::Char('I') => {
                if !items.is_empty() {
                    *input_mode = SubagentModalInput::Steer { interrupt: true };
                    input_buf.clear();
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                *input_mode = SubagentModalInput::SpawnRole;
                input_buf.clear();
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                if let Some(target) = items.get(*selected).cloned() {
                    let ctrl = if target.status == "paused" {
                        "resume"
                    } else {
                        "pause"
                    };
                    match runtime
                        .control_subagent(&target.id, ctrl, Some(ev_tx))
                        .await
                    {
                        Ok(info) => {
                            state.push_system(format!(
                                "◈ Subagent {} ({}) → {}",
                                info.role, info.id, info.status
                            ));
                        }
                        Err(e) => {
                            state.push_system(format!("⚠ {e}"));
                        }
                    }
                    let filter = if *scope_all {
                        None
                    } else {
                        state.session_id.as_deref()
                    };
                    let prior = items.get(*selected).map(|a| a.id.clone());
                    *items = runtime.list_subagents(filter).await;
                    if let Some(index) = items.iter().position(|a| Some(&a.id) == prior.as_ref()) {
                        *selected = index;
                    }
                    *detail = runtime
                        .inspect_subagent(&target.id, 120, true)
                        .await
                        .ok()
                        .map(Box::new);
                    state.session_subagents =
                        runtime.list_subagents(state.session_id.as_deref()).await;
                }
            }
            KeyCode::Char('x') | KeyCode::Char('X') => {
                if let Some(target) = items.get(*selected).cloned() {
                    match runtime
                        .control_subagent(&target.id, "stop", Some(ev_tx))
                        .await
                    {
                        Ok(info) => {
                            state.push_system(format!(
                                "■ Graceful stop requested for {} ({})",
                                info.role, info.id
                            ));
                        }
                        Err(e) => {
                            state.push_system(format!("⚠ {e}"));
                        }
                    }
                    let filter = if *scope_all {
                        None
                    } else {
                        state.session_id.as_deref()
                    };
                    let prior = items.get(*selected).map(|a| a.id.clone());
                    *items = runtime.list_subagents(filter).await;
                    if let Some(index) = items.iter().position(|a| Some(&a.id) == prior.as_ref()) {
                        *selected = index;
                    }
                    *detail = runtime
                        .inspect_subagent(&target.id, 120, true)
                        .await
                        .ok()
                        .map(Box::new);
                }
            }
            KeyCode::Char('K') | KeyCode::Delete => {
                if let Some(target) = items.get(*selected).cloned() {
                    match runtime
                        .control_subagent(&target.id, "kill", Some(ev_tx))
                        .await
                    {
                        Ok(info) => {
                            state.push_system(format!(
                                "✗ Killed subagent {} ({})",
                                info.role, info.id
                            ));
                        }
                        Err(e) => {
                            state.push_system(format!("⚠ {e}"));
                        }
                    }
                    let filter = if *scope_all {
                        None
                    } else {
                        state.session_id.as_deref()
                    };
                    let prior = items.get(*selected).map(|a| a.id.clone());
                    *items = runtime.list_subagents(filter).await;
                    if let Some(index) = items.iter().position(|a| Some(&a.id) == prior.as_ref()) {
                        *selected = index;
                    }
                    if items.is_empty() {
                        *selected = 0;
                        *detail = None;
                    } else {
                        if *selected >= items.len() {
                            *selected = items.len() - 1;
                        }
                        if let Some(sel) = items.get(*selected) {
                            *detail = runtime
                                .inspect_subagent(&sel.id, 120, true)
                                .await
                                .ok()
                                .map(Box::new);
                        }
                    }
                    state.session_subagents =
                        runtime.list_subagents(state.session_id.as_deref()).await;
                }
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                *scope_all = !*scope_all;
                *selected = 0;
                *scroll = 0;
                let filter = if *scope_all {
                    None
                } else {
                    state.session_id.as_deref()
                };
                let prior = items.get(*selected).map(|a| a.id.clone());
                *items = runtime.list_subagents(filter).await;
                if let Some(index) = items.iter().position(|a| Some(&a.id) == prior.as_ref()) {
                    *selected = index;
                }
                *selected = 0;
                *detail = if let Some(sel) = items.first() {
                    runtime
                        .inspect_subagent(&sel.id, 120, true)
                        .await
                        .ok()
                        .map(Box::new)
                } else {
                    None
                };
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                let filter = if *scope_all {
                    None
                } else {
                    state.session_id.as_deref()
                };
                let prior = items.get(*selected).map(|a| a.id.clone());
                *items = runtime.list_subagents(filter).await;
                if let Some(index) = items.iter().position(|a| Some(&a.id) == prior.as_ref()) {
                    *selected = index;
                }
                if items.is_empty() {
                    *selected = 0;
                    *detail = None;
                } else {
                    if *selected >= items.len() {
                        *selected = items.len() - 1;
                    }
                    if let Some(sel) = items.get(*selected) {
                        *detail = runtime
                            .inspect_subagent(&sel.id, 120, true)
                            .await
                            .ok()
                            .map(Box::new);
                    }
                }
            }
            _ => {}
        }
        state.modal = Some(modal);
    }
}
