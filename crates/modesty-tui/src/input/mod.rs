mod commands;
mod modal_artifacts;
mod modal_palette;
mod modal_subagents;
mod modals;
mod openers;

pub(crate) use self::commands::handle_command;
#[cfg(test)]
pub(crate) use self::commands::is_runtime_forwarded_command;
#[cfg(test)]
pub(crate) use self::modals::build_ask_user_submission;
pub(crate) use self::openers::{
    apply_scope_selection, format_audit_verify_report, launch_chat_turn, open_artifacts_modal,
    open_bg_tasks_modal, open_command_palette, open_model_picker, open_scope_picker,
    open_sentinel_drawer, open_session_picker, open_sites_modal, open_subagents_modal,
    open_theme_picker, open_update_modal, spawn_github_check_task, spawn_github_install_task,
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

    let quit = key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('q' | 'Q'));
    if !quit {
        state.disarm_quit();
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('q' | 'Q') => {
                if key.kind != KeyEventKind::Press {
                    return;
                }
                state.should_quit = true;
                return;
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if let Some(ActiveModal::AskUser { id, .. }) = state.modal.as_ref() {
                    let _ = runtime
                        .resolve_ask_user(id, String::new(), Vec::new())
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
            // A delete is asked every time, so there is no "always" for it.
            KeyCode::Char('a') | KeyCode::Char('A')
                if state.pending().is_some_and(|p| p.delete.is_none()) =>
            {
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

    // 2. Interactive modals.
    if let Some(modal) = state.modal.take() {
        modals::handle_modal_key(state, modal, key, runtime, ev_tx).await;
        return;
    }

    // 2b. In-transcript search bar (`Ctrl+R` / `/find`).
    if state.search.active {
        handle_search_key(state, key);
        return;
    }

    if key.code == KeyCode::F(6) {
        if state.mission.focused {
            state.mission.focused = false;
        } else if !state.mission.hits.borrow().is_empty() {
            crate::state::mission::focus(state);
        } else {
            state.set_toast_status(
                "Open /layout mission to inspect tasks",
                Duration::from_secs(3),
            );
        }
        return;
    }
    if key.modifiers.is_empty() && crate::state::mission::key(state, key.code, runtime).await {
        return;
    }
    if state.mission.focused {
        state.mission.focused = false;
    }
    if key.code == KeyCode::F(8) {
        if key.kind == KeyEventKind::Press {
            crate::dictate::toggle(state);
        }
        return;
    }
    if key.code == KeyCode::Esc && state.ease.take.take().is_some() {
        state.set_toast_status("Dictation cancelled", Duration::from_secs(2));
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('z' | 'Z'))
    {
        crate::ease::restore(state);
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
            KeyCode::Char('d' | 'D') => {
                state.steer(runtime.scrub(state.expand_input().trim()));
                return;
            }
            KeyCode::Char('k' | 'K') => {
                // Recall wins when a follow-up is queued. Otherwise Ctrl+K opens the
                // command palette, the same key the desktop app uses.
                if state.has_queued_followup() {
                    state.recall_followup();
                } else {
                    open_command_palette(state, runtime).await;
                }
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
            KeyCode::Char('o') | KeyCode::Char('O') => {
                open_artifacts_modal(state, runtime, None, false).await;
                return;
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                open_command_palette(state, runtime).await;
                return;
            }
            KeyCode::Char('\\') => {
                state.dark.layout = "focus";
                state.sidebar_visible = false;
                state.split_pane.visible = !state.split_pane.visible;
                return;
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                state.search.open(None);
                return;
            }
            KeyCode::Char('v') | KeyCode::Char('V') => {
                let seq = state.next_clip_img_id;
                match crate::clipboard_img::paste_image_from_clipboard(seq) {
                    Ok(att) => {
                        state.next_clip_img_id = seq.saturating_add(1);
                        let lbl = att.label.clone();
                        state.pending_images.push(att);
                        state.set_toast_status(
                            format!("🖼 Attached {lbl} for next message"),
                            Duration::from_secs(4),
                        );
                    }
                    Err(e) => {
                        state.set_toast_status(format!("⚠ {e}"), Duration::from_secs(4));
                    }
                }
                return;
            }
            KeyCode::Char('x') | KeyCode::Char('X') if !state.pending_images.is_empty() => {
                state.pending_images.clear();
                state.set_toast_status(
                    "· Cleared pending image attachments",
                    Duration::from_secs(3),
                );
                return;
            }
            KeyCode::Char('b') => {
                state.dark.layout = "focus";
                state.split_pane.visible = false;
                state.sidebar_visible = !state.sidebar_visible;
                return;
            }
            KeyCode::Char('n') => {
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
                state.scroll_by_smooth(10);
                return;
            }
            KeyCode::Left => {
                state.move_word_left();
                return;
            }
            KeyCode::Right => {
                state.move_word_right();
                return;
            }
            KeyCode::Home => {
                state.scroll_to_smooth(state.max_scroll);
                return;
            }
            KeyCode::End => {
                state.scroll_to_smooth(0);
                state.ease.unread = 0;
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

    // 3b. Alt shortcuts for word editing & Split Pane navigation while keeping focus in composer.
    if key.modifiers.contains(KeyModifiers::ALT) {
        match key.code {
            KeyCode::Left | KeyCode::Char('b' | 'B') => {
                state.move_word_left();
                return;
            }
            KeyCode::Right | KeyCode::Char('f' | 'F') => {
                state.move_word_right();
                return;
            }
            KeyCode::Backspace => {
                state.delete_word_back();
                return;
            }
            KeyCode::Char('1') if state.split_pane.visible => {
                state.split_pane.tab = crate::render::split_pane::SplitTab::Preview;
                state.split_pane.scroll_y = 0;
                return;
            }
            KeyCode::Char('2') if state.split_pane.visible => {
                state.split_pane.tab = crate::render::split_pane::SplitTab::Diff;
                state.split_pane.scroll_y = 0;
                return;
            }
            KeyCode::Char('3') if state.split_pane.visible => {
                state.split_pane.tab = crate::render::split_pane::SplitTab::LiveLog;
                state.split_pane.scroll_y = 0;
                return;
            }
            KeyCode::Char('v') | KeyCode::Char('V') if state.split_pane.visible => {
                state.split_pane.view_mode = state
                    .split_pane
                    .view_mode
                    .next_for(crate::artifacts::ArtifactKind::Html);
                state.split_pane.scroll_y = 0;
                return;
            }
            KeyCode::PageUp if state.split_pane.visible => {
                state.split_pane.scroll_y = state.split_pane.scroll_y.saturating_sub(8);
                return;
            }
            KeyCode::PageDown if state.split_pane.visible => {
                state.split_pane.scroll_y = state.split_pane.scroll_y.saturating_add(8);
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
                crate::ease::clear(state);
            }
        }
        KeyCode::Enter
            if key.modifiers.contains(KeyModifiers::SHIFT)
                || key.modifiers.contains(KeyModifiers::ALT) =>
        {
            state.insert_char('\n');
        }
        KeyCode::Enter => {
            // Enter runs the highlighted command only after explicit arrow navigation,
            // so a partial name never triggers a command the user did not choose.
            if state.slash_selected.is_some() {
                if let Some(cmd) = selected_slash_command(state) {
                    state.set_input(cmd.to_string());
                }
                state.slash_selected = None;
            }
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
        KeyCode::Backspace => {
            state.slash_selected = None;
            state.backspace();
        }
        KeyCode::Delete => {
            state.slash_selected = None;
            state.delete_char();
        }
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
            // 1. Slash command completion (honors ↑/↓ popover selection)
            if state.input.starts_with('/') && !state.input.contains(' ') {
                if let Some(cmd) = selected_slash_command(state) {
                    state.set_input(cmd.to_string());
                    state.slash_selected = None;
                    return;
                }
            }
            // 2. `@file` fuzzy completion
            let cur_byte = state.cursor_byte_idx();
            if let Some((at_start, query)) =
                crate::palette_search::active_at_mention(&state.input, cur_byte)
            {
                ensure_workspace_files_loaded(state);
                if let Some(files) = state.workspace_files.as_deref() {
                    let matches = crate::palette_search::match_at_files(files, &query, 8);
                    let idx = state.at_hint_selected.min(matches.len().saturating_sub(1));
                    if let Some(chosen) = matches.get(idx) {
                        let repl = format!("@{chosen} ");
                        let end = cur_byte.min(state.input.len());
                        state.input.replace_range(at_start..end, &repl);
                        let new_end = at_start + repl.len();
                        state.cursor = state.input[..new_end].graphemes(true).count();
                        state.at_hint_selected = 0;
                        return;
                    }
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
        KeyCode::Up if slash_menu_open(state) => move_slash_selection(state, false),
        KeyCode::Down if slash_menu_open(state) => move_slash_selection(state, true),
        KeyCode::Up => {
            let cur_byte = state.cursor_byte_idx();
            if let Some((_, query)) =
                crate::palette_search::active_at_mention(&state.input, cur_byte)
            {
                if let Some(files) = state.workspace_files.as_deref() {
                    let matches = crate::palette_search::match_at_files(files, &query, 8);
                    if !matches.is_empty() {
                        let sel = state.at_hint_selected.min(matches.len().saturating_sub(1));
                        state.at_hint_selected = if sel == 0 {
                            matches.len().saturating_sub(1)
                        } else {
                            sel - 1
                        };
                        return;
                    }
                }
            }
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
                state.scroll_by_smooth(1);
            }
        }
        KeyCode::Down => {
            let cur_byte = state.cursor_byte_idx();
            if let Some((_, query)) =
                crate::palette_search::active_at_mention(&state.input, cur_byte)
            {
                if let Some(files) = state.workspace_files.as_deref() {
                    let matches = crate::palette_search::match_at_files(files, &query, 8);
                    if !matches.is_empty() {
                        let sel = state.at_hint_selected.min(matches.len().saturating_sub(1));
                        state.at_hint_selected = (sel + 1) % matches.len();
                        return;
                    }
                }
            }
            if let Some(i) = state.history_idx {
                if i + 1 < state.history.len() {
                    state.history_idx = Some(i + 1);
                    let next = state.history[i + 1].clone();
                    state.set_input(next);
                } else {
                    state.clear_input();
                }
            } else {
                state.scroll_by_smooth(-1);
            }
        }
        KeyCode::PageUp => {
            state.scroll_by_smooth(10);
        }
        KeyCode::PageDown => {
            state.scroll_by_smooth(-10);
        }
        KeyCode::Home => {
            if !state.input.is_empty() {
                state.cursor = 0;
            } else {
                state.scroll_to_smooth(state.max_scroll);
            }
        }
        KeyCode::End => {
            if !state.input.is_empty() {
                state.cursor = state.grapheme_len();
            } else {
                state.scroll_to_smooth(0);
                state.ease.unread = 0;
            }
        }
        KeyCode::Char(c) => {
            state.slash_selected = None;
            state.insert_char(c);
            if c == '@' {
                ensure_workspace_files_loaded(state);
                state.at_hint_selected = 0;
            }
        }
        _ => {}
    }
}

/// True while the slash menu is showing. Recalled history keeps its own arrow keys.
fn slash_menu_open(state: &AppState) -> bool {
    state.history_idx.is_none() && !crate::palette_search::slash_matches(&state.input).is_empty()
}

fn selected_slash_command(state: &AppState) -> Option<&'static str> {
    let matches = crate::palette_search::slash_matches(&state.input);
    let last = matches.len().checked_sub(1)?;
    Some(matches[state.slash_selected.unwrap_or(0).min(last)].0)
}

fn move_slash_selection(state: &mut AppState, down: bool) {
    let n = crate::palette_search::slash_matches(&state.input).len();
    if n == 0 {
        return;
    }
    let cur = state.slash_selected.unwrap_or(0).min(n - 1);
    state.slash_selected = Some(if down {
        (cur + 1) % n
    } else {
        (cur + n - 1) % n
    });
}

fn ensure_workspace_files_loaded(state: &mut AppState) {
    if state.workspace_files.is_none() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        state.workspace_files = Some(crate::palette_search::collect_workspace_files(&cwd));
    }
}

fn handle_search_key(state: &mut AppState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            state.search.close();
        }
        KeyCode::Enter | KeyCode::Down => {
            if !state.search.match_rows.is_empty() {
                state.search.current_match =
                    (state.search.current_match + 1) % state.search.match_rows.len();
                jump_scroll_to_search_match(state);
            }
        }
        KeyCode::Up | KeyCode::BackTab => {
            if !state.search.match_rows.is_empty() {
                let len = state.search.match_rows.len();
                state.search.current_match = (state.search.current_match + len - 1) % len;
                jump_scroll_to_search_match(state);
            }
        }
        KeyCode::Backspace => {
            state.search.query.pop();
            state.search.current_match = 0;
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.search.query.push(c);
            state.search.current_match = 0;
        }
        _ => {}
    }
}

fn jump_scroll_to_search_match(state: &mut AppState) {
    let Some(&target_row) = state.search.match_rows.get(state.search.current_match) else {
        return;
    };
    let vh = state
        .transcript_area
        .map_or(20, |r| r.height as usize)
        .max(1);
    let desired_top = target_row.saturating_sub(vh / 3);
    state.scroll = state
        .max_scroll
        .saturating_sub(desired_top)
        .min(state.max_scroll);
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
    // Drag-and-drop / pasted local image path -> attach directly as vision image!
    if let Some(img_path) = crate::clipboard_img::detect_dropped_image_path(&clean) {
        if let Ok(att) = crate::clipboard_img::load_image_attachment_from_path(&img_path) {
            let lbl = att.label.clone();
            state.pending_images.push(att);
            state.set_toast_status(
                format!("🖼 Attached {lbl} for next message"),
                Duration::from_secs(4),
            );
            return;
        }
    }
    state.insert_pasted(&clean);
}

pub(crate) fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}
