mod commands;
mod modal_subagents;
mod modals;
mod openers;

pub(crate) use self::commands::handle_command;
#[cfg(test)]
pub(crate) use self::commands::is_runtime_forwarded_command;
#[cfg(test)]
pub(crate) use self::modals::build_ask_user_submission;
pub(crate) use self::openers::{
    apply_scope_selection, format_audit_verify_report, launch_chat_turn, open_bg_tasks_modal,
    open_model_picker, open_scope_picker, open_sentinel_drawer, open_session_picker,
    open_sites_modal, open_subagents_modal, open_update_modal, spawn_github_check_task,
    spawn_github_install_task,
};

use crate::*;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use modesty_core::{ModestyRuntime, StreamEvent};
use std::sync::Arc;
use std::time::Instant;

// ---------------------------------------------------------------------------
// Input & Command Handling
// ---------------------------------------------------------------------------

pub(crate) async fn handle_key(
    state: &mut AppState,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    // Ignore KeyEventKind::Release (prevents double-typing/double-toggles on Windows & Kitty).
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return;
    }

    // 0. Always honor Ctrl+Q and Ctrl+C even when modals or approval dialogs are open.
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('q') | KeyCode::Char('Q') => {
                if let Some(ActiveModal::AskUser { id, .. }) = state.modal.take() {
                    let _ = runtime
                        .resolve_ask_user(&id, String::new(), Vec::new())
                        .await;
                }
                state.should_quit = true;
                return;
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if let Some(ActiveModal::AskUser { id, .. }) = state.modal.take() {
                    let _ = runtime
                        .resolve_ask_user(&id, String::new(), Vec::new())
                        .await;
                    state.cancel_active_turn(Some(runtime));
                    return;
                }
                if state.is_streaming() || state.pending().is_some() {
                    state.cancel_active_turn(Some(runtime));
                } else {
                    state.should_quit = true;
                }
                return;
            }
            _ => {}
        }
    }

    // 1. Approval modal takes top priority (with 350ms arming delay & safe confirmation).
    if state.pending().is_some() {
        if !state.is_approval_armed() {
            return;
        }
        // Never spawn overlapping `decide_and_continue` tasks on the same session.
        if state.active_turn.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(p) = state.pop_pending() {
                    state.push_system(format!("✓ Approved {} — continuing…", short_id(&p.id)));
                    state.turn_active = true;
                    state.live_status = Some("executing".to_string());
                    state.live_status_expires = None;
                    state.turn_started = Some(Instant::now());
                    let rt = runtime.clone();
                    let tx = ev_tx.clone();
                    state.active_turn = Some(tokio::spawn(async move {
                        if let Err(e) = rt.decide_and_continue(&p.id, true, tx.clone()).await {
                            let _ = tx.send(StreamEvent::Error {
                                message: e.to_string(),
                            });
                        }
                    }));
                }
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                // Require 2nd press to confirm global Auto-Exec (YOLO) escalation.
                if !state.pending_auto_confirm {
                    state.pending_auto_confirm = true;
                    return;
                }
                runtime.effects.set_auto_approve(true);
                state.auto_approve = true;
                if let Some(p) = state.pop_pending() {
                    state.push_system(format!(
                        "⚡ Approved {} + Auto-Exec ON — continuing…",
                        short_id(&p.id)
                    ));
                    state.turn_active = true;
                    state.live_status = Some("executing".to_string());
                    state.live_status_expires = None;
                    state.turn_started = Some(Instant::now());
                    let rt = runtime.clone();
                    let tx = ev_tx.clone();
                    state.active_turn = Some(tokio::spawn(async move {
                        if let Err(e) = rt.decide_and_continue(&p.id, true, tx.clone()).await {
                            let _ = tx.send(StreamEvent::Error {
                                message: e.to_string(),
                            });
                        }
                    }));
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                if let Some(p) = state.pop_pending() {
                    state.push_system(format!("✗ Denied {} — notifying model…", short_id(&p.id)));
                    state.turn_active = true;
                    state.live_status = Some("continuing".to_string());
                    state.live_status_expires = None;
                    state.turn_started = Some(Instant::now());
                    let rt = runtime.clone();
                    let tx = ev_tx.clone();
                    state.active_turn = Some(tokio::spawn(async move {
                        if let Err(e) = rt.decide_and_continue(&p.id, false, tx.clone()).await {
                            let _ = tx.send(StreamEvent::Error {
                                message: e.to_string(),
                            });
                        }
                    }));
                }
            }
            _ => {
                state.pending_auto_confirm = false;
            }
        }
        return;
    }

    // 2. Interactive modals (Model Picker / Session Switcher / Scope Switcher / Sentinel Drawer / Morning Desk).
    if let Some(modal) = state.modal.take() {
        modals::handle_modal_key(state, modal, key, runtime, ev_tx).await;
        return;
    }

    // 3. Global Ctrl shortcuts.
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('c') => {
                if state.is_streaming() {
                    state.cancel_active_turn(Some(runtime));
                } else {
                    state.should_quit = true;
                }
                return;
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                // Manual copy of the current mouse selection (retry path when the
                // automatic clipboard copy failed).
                copy_selection_manual(state);
                return;
            }
            KeyCode::Char('q') => {
                state.should_quit = true;
                return;
            }
            KeyCode::Char('m') => {
                open_model_picker(state, runtime).await;
                return;
            }
            KeyCode::Char('t') => {
                let next = cycle_thinking(state.thinking_level);
                runtime.set_thinking_level(next).await;
                state.thinking_level = next;
                persist_model_thinking(runtime).await;
                state.push_system(format!("◈ Thinking level → {}", next));
                return;
            }
            KeyCode::Char('s') => {
                open_session_picker(state, runtime).await;
                return;
            }
            KeyCode::Char('g') | KeyCode::Char('G') => {
                open_scope_picker(state, runtime);
                return;
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                open_sentinel_drawer(state, runtime).await;
                return;
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                open_subagents_modal(state, runtime, false).await;
                return;
            }
            KeyCode::Char('b') => {
                state.sidebar_visible = !state.sidebar_visible;
                return;
            }
            KeyCode::Char('n') => {
                state.reset_turn_state_for_session_change();
                let id = runtime.create_session().await;
                state.session_id = Some(id.clone());
                state.active_scope = runtime.resolve_scope(Some(&id)).await.unwrap_or_default();
                state.messages.clear();
                state.scroll = 0;
                state.push_system(format!("── New session {} ──", short_id(&id)));
                return;
            }
            KeyCode::Char('a') => {
                let next = !runtime.effects.is_auto_approve();
                runtime.effects.set_auto_approve(next);
                state.auto_approve = next;
                state.push_system(format!(
                    "⚡ Auto-approval {}",
                    if next {
                        "ON (hard-deny safety rules still enforced)"
                    } else {
                        "OFF"
                    }
                ));
                return;
            }
            KeyCode::Char('u') => {
                state.scroll = state.scroll.saturating_add(10).min(state.max_scroll);
                return;
            }
            KeyCode::Char('w') => {
                state.delete_word_back();
                return;
            }
            KeyCode::Char('l') => {
                state.messages.clear();
                state.scroll = 0;
                return;
            }
            KeyCode::Char('j') => {
                state.insert_char('\n');
                return;
            }
            _ => {}
        }
    }

    // 4. Standard keys & editing.
    match key.code {
        KeyCode::Esc => {
            if state.is_streaming() {
                state.cancel_active_turn(Some(runtime));
            } else if state.selection.is_some() {
                clear_selection(state);
            } else if !state.input.is_empty() {
                state.clear_input();
            }
        }
        KeyCode::Enter
            if key.modifiers.contains(KeyModifiers::SHIFT)
                || key.modifiers.contains(KeyModifiers::ALT) =>
        {
            state.insert_char('\n');
        }
        KeyCode::Enter => {
            let input = state.expand_input().trim().to_string();
            if input.is_empty() {
                return;
            }
            let hist_entry = runtime.scrub(&input);
            if state.history.last().is_none_or(|last| last != &hist_entry) {
                state.history.push(hist_entry);
                if state.history.len() > 100 {
                    state.history.remove(0);
                }
            }
            state.clear_input();
            state.scroll = 0;
            if input.starts_with('/') {
                handle_command(state, &input, runtime, ev_tx).await;
            } else {
                launch_chat_turn(state, &input, runtime, ev_tx).await;
            }
        }
        KeyCode::Backspace => state.backspace(),
        KeyCode::Delete => state.delete_char(),
        KeyCode::Left => {
            state.cursor = state.cursor.saturating_sub(1);
        }
        KeyCode::Right => {
            let max = state.grapheme_len();
            if state.cursor < max {
                state.cursor += 1;
            }
        }
        KeyCode::Tab => {
            // If typing a slash command prefix, auto-complete it; otherwise toggle thinking trace!
            if state.input.starts_with('/') && !state.input.contains(' ') {
                let prefix = state.input.to_ascii_lowercase();
                if let Some((cmd, _)) = SLASH_COMMANDS.iter().find(|(c, _)| c.starts_with(&prefix))
                {
                    state.set_input((*cmd).to_string());
                    return;
                }
            }
            state.thinking_visible = !state.thinking_visible;
        }
        KeyCode::Up if key.modifiers.contains(KeyModifiers::ALT) => {
            if !state.history.is_empty() {
                let next_idx = match state.history_idx {
                    None => state.history.len().saturating_sub(1),
                    Some(i) => i.saturating_sub(1),
                };
                state.history_idx = Some(next_idx);
                let prev = state.history[next_idx].clone();
                state.set_input(prev);
            }
        }
        KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT) => {
            if let Some(i) = state.history_idx {
                if i + 1 < state.history.len() {
                    state.history_idx = Some(i + 1);
                    let next = state.history[i + 1].clone();
                    state.set_input(next);
                } else {
                    state.clear_input();
                }
            }
        }
        KeyCode::Up => {
            if (state.input.is_empty() || state.history_idx.is_some())
                && !state.history.is_empty()
                && state.scroll == 0
            {
                let next_idx = match state.history_idx {
                    None => state.history.len() - 1,
                    Some(i) => i.saturating_sub(1),
                };
                state.history_idx = Some(next_idx);
                let prev = state.history[next_idx].clone();
                state.set_input(prev);
            } else {
                state.scroll = state.scroll.saturating_add(1).min(state.max_scroll);
            }
        }
        KeyCode::Down => {
            if let Some(i) = state.history_idx {
                if i + 1 < state.history.len() {
                    state.history_idx = Some(i + 1);
                    let next = state.history[i + 1].clone();
                    state.set_input(next);
                } else {
                    state.clear_input();
                }
            } else {
                state.scroll = state.scroll.saturating_sub(1);
            }
        }
        KeyCode::PageUp => {
            state.scroll = state.scroll.saturating_add(10).min(state.max_scroll);
        }
        KeyCode::PageDown => {
            state.scroll = state.scroll.saturating_sub(10);
        }
        KeyCode::Home => {
            if !state.input.is_empty() {
                state.cursor = 0;
            } else {
                state.scroll = state.max_scroll;
            }
        }
        KeyCode::End => {
            if !state.input.is_empty() {
                state.cursor = state.grapheme_len();
            } else {
                state.scroll = 0;
            }
        }
        KeyCode::Char(c) => state.insert_char(c),
        _ => {}
    }
}

pub(crate) fn handle_paste(state: &mut AppState, raw: &str) {
    if state.pending().is_some() {
        return;
    }
    let clean = sanitize_terminal_text(raw);
    if clean.is_empty() {
        return;
    }
    if let Some(modal) = &mut state.modal {
        match modal {
            ActiveModal::AskUser {
                options,
                cursor,
                custom_input,
                ..
            } => {
                *cursor = options.len();
                custom_input.push_str(&clean.replace('\n', " "));
            }
            ActiveModal::Subagents {
                input_mode,
                input_buf,
                ..
            } if !matches!(input_mode, SubagentModalInput::None) => {
                input_buf.push_str(&clean.replace('\n', " "));
            }
            _ => {}
        }
        return;
    }
    state.insert_pasted(&clean);
}

pub(crate) fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}
