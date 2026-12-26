//! Fast, modern native Rust TUI cockpit for Modesty.
//!
//! Features:
//! - Sleek rounded true-color themes; default is the Variation 6 brand theme
//!   (Charcoal N-01 / Steel Gray S-02 / Off-White W-03 / Coral Orange C-04 /
//!   LED Teal T-05), with legacy themes (Fireside, Obsidian, Matcha, Twilight,
//!   Instrument, Synthwave) still available via `/theme`
//! - Interactive Model Picker (`Ctrl+M`), Thinking Level cycler (`Ctrl+T`),
//!   Session Switcher (`Ctrl+S`), and Collapsible Telemetry Sidebar (`Ctrl+B`)
//! - Full cursor-aware multiline input editor with history & slash hints
//! - Rich terminal Markdown (headings, code blocks, inline code, bold, lists, quotes)
//! - Live Braille spinner, collapsible Reasoning drawer (`Tab`), inline TIR/KV badges
//! - Instant stream cancellation (`Esc`) and `y`/`a`/`n` Approval modal

use std::io::{IsTerminal, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;

use anyhow::Result;
use crossterm::{
    cursor,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event as CtEvent, MouseEventKind,
    },
    execute,
    terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
    },
};
use ratatui::{backend::CrosstermBackend, Terminal};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use modesty_core::{BasaltStatus, ModestyRuntime, SentinelCase, StreamEvent, UpdateProgressEvent};

pub(crate) static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) static PANIC_HOOK_INSTALLED: Once = Once::new();

/// Returns `true` while the Modesty TUI owns the terminal alternate screen.
/// Used by `modesty-cli`'s `StderrLogger` to avoid corrupting the TUI frame.
pub fn is_tui_active() -> bool {
    TERMINAL_ACTIVE.load(Ordering::SeqCst)
}

/// Idempotent terminal teardown safe to call from Drop, panic hooks, and signal exits.
pub(crate) fn restore_terminal() {
    if !TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let _ = disable_raw_mode();
    let mut out = std::io::stdout();
    // End any open Synchronized Output frame (DEC 2026) and pop saved terminal title.
    let _ = out.write_all(b"\x1b[?2026l\x1b[23;0t");
    let _ = execute!(
        out,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::Show
    );
    let _ = out.flush();
}

pub(crate) fn install_panic_restore_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            prev(info);
        }));
    });
}

/// Honor NO_COLOR per https://no-color.org/ (active only when present and non-empty).
pub(crate) fn no_color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// Strip ANSI CSI/OSC/DCS/2-byte escape sequences and C0/C1 control characters
/// from untrusted text (LLM output, tool output, sentinel diffs),
/// preserving `\n` and printable ASCII/Unicode.
pub fn sanitize_terminal_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                // CSI: ESC [ ... final byte 0x40..=0x7E
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC (ESC ]) or DCS/SOS/PM/APC (ESC P/X/^/_) terminated by BEL or ST (ESC \)
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // 2-byte ESC sequence (e.g. ESC c, ESC ( B, etc.)
                Some(next) if ('\x20'..='\x7e').contains(&next) => {
                    chars.next();
                    // Consume intermediate bytes (0x20..=0x2F) plus final byte
                    if ('\x20'..='\x2f').contains(&next) {
                        for c in chars.by_ref() {
                            if !('\x20'..='\x2f').contains(&c) {
                                break;
                            }
                        }
                    }
                }
                _ => {}
            },
            // 8-bit C1 CSI (0x9B)
            '\u{009b}' => {
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
            // 8-bit C1 OSC / DCS / SOS / PM / APC
            '\u{009d}' | '\u{0090}' | '\u{0098}' | '\u{009e}' | '\u{009f}' => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || c == '\u{009c}' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("  "),
            '\r' => {}
            c if (c as u32) < 0x20 || c == '\x7f' || (0x80..=0x9f).contains(&(c as u32)) => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn sanitize_single_line(raw: &str) -> String {
    sanitize_terminal_text(raw).replace('\n', " ")
}

pub(crate) fn display_width(s: &str) -> usize {
    let mut w = 0usize;
    for ch in s.chars() {
        if ch == '\t' {
            w += 4;
        } else {
            w += UnicodeWidthChar::width(ch).unwrap_or(0);
        }
    }
    w
}

pub(crate) fn truncate_to_width(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(s) <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let target = max_width - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for g in s.graphemes(true) {
        let gw = UnicodeWidthStr::width(g);
        if used + gw > target {
            break;
        }
        out.push_str(g);
        used += gw;
    }
    out.push('…');
    out
}

mod artifacts;
mod audit_check;
mod clipboard_img;
mod dark;
mod dictate;
pub mod durable;
mod ease;
mod flow;
mod fx;
mod input;
mod instruments;
mod markdown;
mod mouse;
mod palette_search;
mod render;
mod selection;
mod state;
mod syntax;
mod themes;
mod tracked;
mod wire;
mod wrap;

#[cfg(test)]
mod tests;

pub(crate) use audit_check::Reply;
pub(crate) use input::{handle_key, handle_paste, short_id, spawn_github_install_task};
#[cfg(test)]
pub(crate) use markdown::build_conversation_lines;
pub(crate) use markdown::{format_subagent_chip, gradient_spans, sanitize_effect_line};
pub(crate) use render::render;
pub(crate) use selection::{
    clear_selection, copy_selection_manual, handle_mouse, paint_selection_highlight,
    selection_style, Selection,
};
pub(crate) use state::{
    cycle_thinking, load_session_into_state, persist_model_thinking, scrub_sentinel_case,
    scrub_stream_event, ActiveModal, AppState, EffectEntry, LatestCheckpoint, Message, PastedChunk,
    Role, SubagentChip, SubagentModalInput, UpdateModalState, UpdatePhase,
};
pub(crate) use themes::{
    brighten_rgb, lerp_rgb, modesty_header_lines, render_geometric_mouse_lines, rgb_of,
    MouseArtSize, Palette, TuiTheme, BRAND_CORAL, BRAND_OFF_WHITE, BRAND_TEAL, INK_CURSORS,
    ORB_FRAMES, SEAL_BROKEN_BANNER, SENTINEL_SAFETY_FOOTER, SLASH_COMMANDS, SPINNER_FRAMES,
};

#[cfg(test)]
pub(crate) use input::{build_ask_user_submission, handle_command, is_runtime_forwarded_command};
#[cfg(test)]
pub(crate) use render::{
    centered_modal_rect, compute_cursor_offset, format_todo_summary, pct_of_dim, wrapped_line_rows,
};
#[cfg(test)]
pub(crate) use themes::{
    render_brand_emblem_lines, render_modesty_banner_lines, render_mouse_emblem_lines,
    wcag_contrast_ratio, BRAND_CHARCOAL, BRAND_CHARCOAL_BG, BRAND_STEEL, MOUSE_STANDARD_ROWS,
};
// ---------------------------------------------------------------------------
// Public entry
// ---------------------------------------------------------------------------

pub async fn run_tui(
    runtime: Arc<ModestyRuntime>,
    initial_session_id: Option<String>,
) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!(
            "Modesty TUI requires an interactive TTY (stdin and stdout must be terminals). Use `modesty ask` for non-interactive prompts."
        );
    }

    let (sid, is_existing) = match initial_session_id {
        Some(id) if !id.is_empty() => (id, true),
        _ => (runtime.create_session().await, false),
    };

    struct TerminalRestoreGuard;
    impl Drop for TerminalRestoreGuard {
        fn drop(&mut self) {
            restore_terminal();
        }
    }

    // Install panic hook and guard BEFORE entering raw mode so even partial setup
    // failures or panics under `panic = "abort"` always restore the terminal once.
    install_panic_restore_hook();
    TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
    let _restore_guard = TerminalRestoreGuard;

    enable_raw_mode()?;
    let no_color = no_color_enabled();
    let gfx_protocol = artifacts::term_gfx::detect_graphics_protocol(no_color);
    let cell_metrics = artifacts::term_gfx::query_cell_metrics();
    let mut overlay_mgr =
        artifacts::term_gfx::GraphicsOverlayManager::new(gfx_protocol, cell_metrics);
    let mut stdout = std::io::stdout();
    // Push current title onto xterm stack before overriding.
    let _ = stdout.write_all(b"\x1b[22;0t");
    let safe_title = sanitize_single_line(&format!("Modesty · #{}", short_id(&sid)));
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        SetTitle(safe_title)
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let active_scope = runtime.resolve_scope(Some(&sid)).await.unwrap_or_default();
    let open_sentinels: Vec<SentinelCase> = runtime
        .list_sentinel_cases(Some("open"))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|c| scrub_sentinel_case(&runtime, c))
        .collect();

    let mut state = AppState {
        session_id: Some(sid.clone()),
        auto_approve: runtime.effects.is_auto_approve(),
        active_model: runtime.active_model().await,
        thinking_level: runtime.active_thinking_level().await,
        active_scope,
        open_sentinels,
        theme: TuiTheme::AfterDark,
        smooth_reveal: true,
        no_color,
        gfx_protocol,
        cell_metrics,
        ..Default::default()
    };
    // Runs while the first frame is drawn; the header says "checking" until it ends.
    state.audit_check.request(&runtime.effects, Reply::Seal);
    ease::load(&mut state, &runtime.data_dir_path());
    if std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("MODESTY_REDUCED_MOTION").is_some()
    {
        state.motion_enabled = false;
    }
    if is_existing {
        load_session_into_state(&mut state, &runtime, &sid).await;
    } else {
        state::workspace::restore(&mut state, &runtime).await;
    }

    let (mut ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let (update_tx, mut update_rx) = tokio::sync::mpsc::unbounded_channel::<UpdateProgressEvent>();
    let (artifact_tx, mut artifact_rx) =
        tokio::sync::mpsc::unbounded_channel::<artifacts::ArtifactRenderEvent>();
    state.update_tx = Some(update_tx);
    state.artifact_tx = Some(artifact_tx);
    if is_existing {
        artifacts::queue_inline_artifact_renders(&mut state);
    }
    let mut sentinel_rx = runtime.sentinel_tx.subscribe();

    // Spawn keyboard + mouse + paste reader thread (exits cleanly on EOF/error).
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::channel::<CtEvent>(128);
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if matches!(
                ev,
                CtEvent::Key(_) | CtEvent::Mouse(_) | CtEvent::Resize(_, _) | CtEvent::Paste(_)
            ) && ui_tx.blocking_send(ev).is_err()
            {
                break;
            }
        }
    });

    // Signal listener for clean shutdown on SIGTERM / SIGHUP / Ctrl+C OS signal.
    let (sig_tx, mut sig_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let mut sighup = signal(SignalKind::hangup()).ok();
            tokio::select! {
                _ = async {
                    if let Some(s) = sigterm.as_mut() {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                _ = async {
                    if let Some(s) = sighup.as_mut() {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = sig_tx.send(());
    });

    let mut basalt_tick = tokio::time::interval(Duration::from_secs(4));
    basalt_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Run full SHA-256 audit chain verification every 30s, on its own thread.
    let mut audit_tick = tokio::time::interval(Duration::from_secs(30));
    audit_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut subagent_tick = tokio::time::interval(Duration::from_millis(1200));
    subagent_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut fast_tick = tokio::time::interval(Duration::from_millis(16));
    fast_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Gentle ~9 Hz welcome-screen shimmer; completely paused when messages are present & idle.
    let mut idle_tick = tokio::time::interval(Duration::from_millis(110));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut last_attention = "";
    let mut last_title_sid: Option<String> = state.session_id.clone();
    // Background non-blocking Basalt status poll channel so slow/offline Basalt never
    // freezes TUI input or holds back the first frame.
    let (basalt_tx, mut basalt_rx) = tokio::sync::mpsc::channel::<BasaltStatus>(2);
    let basalt_poll_in_flight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    let mut draft_due: Option<tokio::time::Instant> = None;
    let mut sentinel_open = true;
    let result = loop {
        state.clear_expired_toast();
        if state.ease.take.is_some() {
            dictate::finish(&mut state).await;
            if state.ease.take.is_none() {
                draft_due = Some(tokio::time::Instant::now());
            }
        }
        if std::mem::take(&mut state.flow.rotate) {
            (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel();
        }
        state.poll_steers(false);
        if ev_rx.is_empty() {
            if let Some((text, imgs)) = state.next_followup(false) {
                let draft = std::mem::replace(&mut state.pending_images, imgs);
                input::launch_chat_turn(&mut state, &text, &runtime, &ev_tx).await;
                state.pending_images = draft;
            }
        }
        if last_title_sid.is_some() && state.session_id != last_title_sid {
            state.dark.trigger("session");
            state.dark.samples = Default::default();
            state.last_tok_s = 0.;
        }
        let animate = dark::update(&mut state);
        instruments::sample(&mut state);
        if state.ease.ring() {
            let _ = std::io::stdout().write_all(b"\x07");
        }
        let attention = ease::title(&state);
        if state.session_id != last_title_sid || last_attention != attention {
            last_attention = attention;
            let title = match state.session_id.as_deref() {
                Some(id) => sanitize_single_line(&format!("Modesty · #{}", short_id(id))),
                None => "Modesty".to_string(),
            };
            let _ = execute!(
                terminal.backend_mut(),
                SetTitle(format!("{attention} · {title}"))
            );
            last_title_sid = state.session_id.clone();
        }
        // Wrap frame + native graphics/hyperlink overlays in DEC Mode 2026 Synchronized Output
        // so modern terminals (Kitty, WezTerm, Ghostty, Alacritty, Foot, iTerm2, Windows Terminal)
        // present every 60fps animation frame atomically with zero mid-frame tearing.
        let _ = terminal.backend_mut().write_all(b"\x1b[?2026h");
        let completed = match terminal.draw(|f| render(f, &mut state)) {
            Ok(c) => c,
            Err(e) => {
                let _ = terminal.backend_mut().write_all(b"\x1b[?2026l");
                let _ = terminal.backend_mut().flush();
                break Err(anyhow::anyhow!(e));
            }
        };
        let desired_overlays = std::mem::take(&mut state.frame_overlays);
        let desired_links = std::mem::take(&mut state.frame_links);
        let modal_cache = match &state.modal {
            Some(ActiveModal::Artifacts(art)) => Some(&art.pixel_cache),
            _ => None,
        };
        overlay_mgr.flush_overlays(
            desired_overlays,
            &state.inline_pixels,
            modal_cache,
            completed.buffer,
        );
        overlay_mgr.flush_hyperlinks(desired_links);
        let _ = terminal.backend_mut().write_all(b"\x1b[?2026l");
        let _ = terminal.backend_mut().flush();

        let fast_active = !state.dark.sleeping && state.needs_fast_tick();
        let welcome_idle_shimmer =
            state.motion_enabled && !state.dark.sleeping && state.messages.is_empty();
        let welcome_breathe = (animate || welcome_idle_shimmer) && !fast_active;

        tokio::select! {
            _ = async {if let Some(deadline)=draft_due {tokio::time::sleep_until(deadline).await;}}, if draft_due.is_some() => {
                draft_due=None;
                state::workspace::checkpoint(&mut state,&runtime).await;
            }
            _ = &mut sig_rx => {
                break Ok(());
            }
            maybe_ev = ui_rx.recv() => {
                let Some(first_ev) = maybe_ev else {
                    break Ok(());
                };
                // Coalesce bursty trackpad scroll / drag / resize events into a single tear-free
                // frame while preserving exact ordering for key presses and pastes.
                let mut batch = Vec::with_capacity(8);
                batch.push(first_ev);
                while batch.len() < 16 {
                    match ui_rx.try_recv() {
                        Ok(more) => batch.push(more),
                        Err(_) => break,
                    }
                }
                let mut exit_now = false;
                for ct_ev in batch {
                    let had_modal = state.modal.is_some();
                    if !dark::route_input(&mut state, &ct_ev) { continue; }
                    match ct_ev {
                        CtEvent::Key(key) => {
                            let had_input=!state.input.is_empty();
                            state.should_quit=false; handle_key(&mut state, key, &runtime, &ev_tx).await;
                            if had_input && state.input.is_empty(){draft_due=None;state::workspace::checkpoint(&mut state,&runtime).await;}else if !state.input.is_empty(){draft_due=Some(tokio::time::Instant::now()+Duration::from_millis(700));}
                            if state.should_quit && state.confirm_quit() {
                                if let Some(ActiveModal::AskUser {id,..})=&state.modal {
                                    let _=runtime.resolve_ask_user(id,String::new(),Vec::new()).await;
                                }
                                exit_now = true;
                                break;
                            }
                        }
                        CtEvent::Paste(text) => {
                            state.disarm_quit(); handle_paste(&mut state, &text);
                            draft_due=Some(tokio::time::Instant::now()+Duration::from_millis(700));
                        }
                        CtEvent::Mouse(m) => {
                            if state.pending().is_none() && state.modal.is_none() && !state.search.active && !state.mission.hits.borrow().is_empty() && state::mission::mouse(&mut state,m,&runtime).await {continue;}
                            if state.pending().is_some() {
                                // Swallow mouse scroll while an approval modal is active.
                            } else if let Some(modal) = &mut state.modal {
                                handle_modal_mouse_wheel(modal, m.kind, &mut state.theme);
                            } else {
                                // Left-button drag-selection + scrollbar scrub + click-to-expand;
                                // wheel over split pane scrolls the split pane independently.
                                let kind = m.kind;
                                let over_split = state.split_pane.visible
                                    && state.split_pane.area.is_some_and(|r| {
                                        m.column >= r.left()
                                            && m.column < r.right()
                                            && m.row >= r.top()
                                            && m.row < r.bottom()
                                    });
                                handle_mouse(&mut state, m);
                                match kind {
                                    MouseEventKind::ScrollUp if over_split => {
                                        state.split_pane.scroll_y =
                                            state.split_pane.scroll_y.saturating_sub(3);
                                    }
                                    MouseEventKind::ScrollDown if over_split => {
                                        state.split_pane.scroll_y =
                                            state.split_pane.scroll_y.saturating_add(3);
                                    }
                                    MouseEventKind::ScrollUp => {
                                        state.scroll_by_smooth(3);
                                    }
                                    MouseEventKind::ScrollDown => {
                                        state.scroll_by_smooth(-3);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        CtEvent::Resize(_, _) => {
                            overlay_mgr.refresh_metrics();
                            state.cell_metrics = overlay_mgr.metrics;
                        }
                        _ => {}
                    }
                    if !had_modal && state.modal.is_some() {
                        state.modal_opened_at = Some(std::time::Instant::now());
                    } else if state.modal.is_none() {
                        state.modal_opened_at = None;
                    }
                }
                if exit_now {
                    break Ok(());
                }
            }
            Some(ev) = ev_rx.recv() => {
                let scrubbed = scrub_stream_event(&runtime, ev);
                state.apply_event(&scrubbed);
                // Batch-drain bursty 350+ tok/s stream events before redrawing
                for _ in 0..64 {
                    match ev_rx.try_recv() {
                        Ok(more) => {
                            let scrubbed_more = scrub_stream_event(&runtime, more);
                            state.apply_event(&scrubbed_more);
                        }
                        Err(_) => break,
                    }
                }
                artifacts::queue_inline_artifact_renders(&mut state);
            }
            Some(uev) = update_rx.recv() => {
                if let Some((check, force)) = state.apply_update_event(uev) {
                    spawn_github_install_task(&state, &runtime, check, force).await;
                }
                for _ in 0..16 {
                    match update_rx.try_recv() {
                        Ok(more) => {
                            if let Some((check, force)) = state.apply_update_event(more) {
                                spawn_github_install_task(&state, &runtime, check, force).await;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            Some(aev) = artifact_rx.recv() => {
                state.apply_artifact_render_event(aev);
                for _ in 0..8 {
                    match artifact_rx.try_recv() {
                        Ok(more) => state.apply_artifact_render_event(more),
                        Err(_) => break,
                    }
                }
            }
            res = sentinel_rx.recv(), if sentinel_open => {
                if res.is_ok(){state.dark.wake();}
                match res {
                    Ok(case) => state.upsert_sentinel_case(scrub_sentinel_case(&runtime, case)),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => sentinel_open=false
                }
            }
            _ = fast_tick.tick(), if fast_active => {
                state.advance_animation();
            }
            _ = idle_tick.tick(), if welcome_breathe => {
                state.frame_tick = state.frame_tick.wrapping_add(1);
            }
            Some(bs) = basalt_rx.recv() => {
                state.basalt = Some(bs);
            }
            _ = subagent_tick.tick() => {
                let modal_open = matches!(state.modal, Some(ActiveModal::Subagents { .. }));
                let any_active = state
                    .session_subagents
                    .iter()
                    .any(|s| s.status == "running" || s.status == "paused")
                    || runtime.subagents.active_count().await > 0;
                if modal_open || any_active {
                    let sid = state.session_id.as_deref();
                    state.session_subagents = runtime
                        .list_subagents(sid)
                        .await
                        .into_iter()
                        .map(|mut s| {
                            s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
                            s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
                            s
                        })
                        .collect();
                    if let Some(ActiveModal::Subagents {
                        ref mut items,
                        ref mut selected,
                        scope_all,
                        ref mut detail,
                        ..
                    }) = state.modal
                    {
                        let prev_selected_id = items.get(*selected).map(|s| s.id.clone());
                        let filter = if scope_all { None } else { sid };
                        *items = runtime
                            .list_subagents(filter)
                            .await
                            .into_iter()
                            .map(|mut s| {
                                s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
                                s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
                                s
                            })
                            .collect();
                        if items.is_empty() {
                            *selected = 0;
                            *detail = None;
                        } else {
                            if let Some(ref pid) = prev_selected_id {
                                if let Some(pos) = items.iter().position(|s| &s.id == pid) {
                                    *selected = pos;
                                }
                            }
                            if *selected >= items.len() {
                                *selected = items.len() - 1;
                            }
                            if let Some(sel) = items.get(*selected) {
                                *detail = runtime
                                    .inspect_subagent(&sel.id, 120, true)
                                    .await
                                    .ok()
                                    .map(|mut d| {
                                        d.info.last_activity = sanitize_single_line(&runtime.scrub(&d.info.last_activity));
                                        d.info.summary = sanitize_terminal_text(&runtime.scrub(&d.info.summary));
                                        for m in &mut d.messages {
                                            m.content = sanitize_terminal_text(&runtime.scrub(&m.content));
                                        }
                                        Box::new(d)
                                    });
                            }
                        }
                    }
                }
            }
            _ = basalt_tick.tick() => {
                if !basalt_poll_in_flight.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let rt_b = runtime.clone();
                    let btx = basalt_tx.clone();
                    let flag = basalt_poll_in_flight.clone();
                    tokio::spawn(async move {
                        let st = rt_b.basalt.fetch_status().await;
                        let _ = btx.try_send(st);
                        flag.store(false, std::sync::atomic::Ordering::SeqCst);
                    });
                }
                state.session_subagents = runtime
                    .list_subagents(state.session_id.as_deref())
                    .await
                    .into_iter()
                    .map(|mut s| {
                        s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
                        s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
                        s
                    })
                    .collect();
            }
            _ = audit_tick.tick() => {
                state.audit_check.request(&runtime.effects, Reply::Seal);
            }
            outcome = state.audit_check.wait(), if state.audit_check.in_flight() => {
                audit_check::finish(&mut state, &runtime.effects, outcome);
            }
        }
    };

    state::workspace::checkpoint(&mut state, &runtime).await;
    state.cancel_active_turn(Some(&runtime));
    let restart_exe = state.restart_after_exit.take();
    let resume_sid = state.session_id.clone();
    drop(terminal);
    drop(_restore_guard);

    if result.is_ok() {
        if let Some(exe) = restart_exe {
            restart_into_updated_binary(&exe, resume_sid.as_deref())?;
        }
    }

    result
}

pub(crate) fn handle_modal_mouse_wheel(
    modal: &mut ActiveModal,
    kind: MouseEventKind,
    active_theme: &mut TuiTheme,
) {
    match (modal, kind) {
        (ActiveModal::Subagents { scroll, .. }, MouseEventKind::ScrollUp)
        | (
            ActiveModal::BackgroundTasks {
                output_scroll: scroll,
                ..
            },
            MouseEventKind::ScrollUp,
        )
        | (
            ActiveModal::Sites {
                logs_scroll: scroll,
                ..
            },
            MouseEventKind::ScrollUp,
        ) => {
            *scroll = scroll.saturating_sub(3);
        }
        (ActiveModal::Update(upd), MouseEventKind::ScrollUp) => {
            upd.scroll = upd.scroll.saturating_sub(3);
        }
        (ActiveModal::Artifacts(art), MouseEventKind::ScrollUp) => {
            art.scroll_y = art.scroll_y.saturating_sub(3);
        }
        (ActiveModal::Subagents { scroll, .. }, MouseEventKind::ScrollDown)
        | (
            ActiveModal::BackgroundTasks {
                output_scroll: scroll,
                ..
            },
            MouseEventKind::ScrollDown,
        )
        | (
            ActiveModal::Sites {
                logs_scroll: scroll,
                ..
            },
            MouseEventKind::ScrollDown,
        ) => {
            *scroll = scroll.saturating_add(3);
        }
        (ActiveModal::Update(upd), MouseEventKind::ScrollDown) => {
            upd.scroll = upd.scroll.saturating_add(3);
        }
        (ActiveModal::Artifacts(art), MouseEventKind::ScrollDown) => {
            art.scroll_y = art.scroll_y.saturating_add(3);
        }
        (ActiveModal::CommandPalette(pm), MouseEventKind::ScrollUp) => {
            pm.selected = pm.selected.saturating_sub(1);
            if let Some(entry) = pm.selected_entry() {
                if let palette_search::PaletteAction::SwitchTheme(t) = entry.action {
                    *active_theme = t;
                } else {
                    *active_theme = pm.prev_theme;
                }
            }
        }
        (ActiveModal::CommandPalette(pm), MouseEventKind::ScrollDown) => {
            let count = pm.filtered_indices().len();
            if pm.selected + 1 < count {
                pm.selected += 1;
            }
            if let Some(entry) = pm.selected_entry() {
                if let palette_search::PaletteAction::SwitchTheme(t) = entry.action {
                    *active_theme = t;
                } else {
                    *active_theme = pm.prev_theme;
                }
            }
        }
        (ActiveModal::ThemePicker { selected, .. }, MouseEventKind::ScrollUp) => {
            *selected = selected.saturating_sub(1);
            if let Some(&t) = palette_search::ALL_TUI_THEMES.get(*selected) {
                *active_theme = t;
            }
        }
        (ActiveModal::ThemePicker { selected, .. }, MouseEventKind::ScrollDown) => {
            if *selected + 1 < palette_search::ALL_TUI_THEMES.len() {
                *selected += 1;
            }
            if let Some(&t) = palette_search::ALL_TUI_THEMES.get(*selected) {
                *active_theme = t;
            }
        }
        (ActiveModal::ModelPicker { selected, .. }, MouseEventKind::ScrollUp)
        | (ActiveModal::SessionPicker { selected, .. }, MouseEventKind::ScrollUp)
        | (ActiveModal::ScopePicker { selected, .. }, MouseEventKind::ScrollUp)
        | (ActiveModal::SentinelDrawer { selected, .. }, MouseEventKind::ScrollUp) => {
            *selected = selected.saturating_sub(1);
        }
        (ActiveModal::ModelPicker { models, selected }, MouseEventKind::ScrollDown) => {
            if *selected + 1 < models.len() {
                *selected += 1;
            }
        }
        (ActiveModal::SessionPicker { sessions, selected }, MouseEventKind::ScrollDown) => {
            if *selected + 1 < sessions.len() {
                *selected += 1;
            }
        }
        (ActiveModal::ScopePicker { scopes, selected }, MouseEventKind::ScrollDown) => {
            if *selected + 1 < scopes.len() {
                *selected += 1;
            }
        }
        (ActiveModal::SentinelDrawer { cases, selected }, MouseEventKind::ScrollDown) => {
            if *selected + 1 < cases.len() {
                *selected += 1;
            }
        }
        (ActiveModal::AskUser { cursor, .. }, MouseEventKind::ScrollUp) => {
            *cursor = cursor.saturating_sub(1);
        }
        (
            ActiveModal::AskUser {
                options, cursor, ..
            },
            MouseEventKind::ScrollDown,
        ) if *cursor < options.len() => {
            *cursor += 1;
        }
        _ => {}
    }
}

pub(crate) fn build_restart_args(
    original_args: &[std::ffi::OsString],
    session_id: Option<&str>,
) -> Vec<std::ffi::OsString> {
    let mut out = Vec::new();
    let mut skip_next = false;
    for arg in original_args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if let Some(s) = arg.to_str() {
            if s == "tui" {
                continue;
            }
            if s == "--session" {
                skip_next = true;
                continue;
            }
            if s.starts_with("--session=") {
                continue;
            }
        }
        out.push(arg.clone());
    }
    out.push(std::ffi::OsString::from("tui"));
    if let Some(sid) = session_id.filter(|s| !s.trim().is_empty()) {
        out.push(std::ffi::OsString::from("--session"));
        out.push(std::ffi::OsString::from(sid));
    }
    out
}

fn restart_into_updated_binary(exe: &std::path::Path, session_id: Option<&str>) -> Result<()> {
    let orig: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let args = build_restart_args(&orig, session_id);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(exe).args(&args).exec();
        anyhow::bail!(
            "failed to exec updated Modesty binary {}: {err}",
            exe.display()
        );
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        eprintln!(
            "Modesty updated at {}. Re-run `modesty` to start the new build.",
            exe.display()
        );
        Ok(())
    }
}
