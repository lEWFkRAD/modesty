pub(crate) mod conversation;
pub(crate) mod input_bar;
pub(crate) mod modals;
mod modals_artifacts;
mod modals_palette;
mod modals_sites_update;
mod modals_subagents;
pub(crate) mod sidebar;
pub(crate) mod split_pane;
pub(crate) mod transcript;
#[cfg(test)]
mod transcript_tests;

use self::conversation::render_conversation;
use self::input_bar::{
    input_text_width, render_input, render_shortcut_hints, render_slash_hints, wrap_input_layout,
};
use self::modals::{render_approval_modal, render_modal};
use self::modals_palette::{render_at_file_hints, render_image_attach_strip, render_search_bar};
use self::sidebar::render_sidebar;
use self::split_pane::render_split_pane;

#[cfg(test)]
pub(crate) use self::conversation::wrapped_line_rows;
#[cfg(test)]
pub(crate) use self::input_bar::compute_cursor_offset;
#[cfg(test)]
pub(crate) use self::modals::{centered_modal_rect, pct_of_dim};

use crate::*;
use modesty_core::{ScopeDefinition, ThinkingLevel, TodoItem, SUBAGENT_MAX_CONCURRENT};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub(crate) fn scope_accent_color(scope: Option<&ScopeDefinition>, pal: Palette) -> Color {
    match scope.map(|s| s.accent_hint.as_str()) {
        Some("gold") => Color::Rgb(234, 189, 88),
        Some("slate") => Color::Rgb(138, 188, 230),
        Some("sage") => pal.ok,
        Some("amber") => pal.accent,
        _ => pal.muted,
    }
}

pub(crate) fn render(f: &mut Frame, state: &mut AppState) {
    state.frame_overlays.clear();
    state.frame_links.clear();
    state.frame_hits.clear();
    state.mission.hits.borrow_mut().clear();
    state.ease.jump = None;
    state.split_pane.area = None;
    let area = f.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    // Paint the theme base first (Brand: Charcoal N-01; legacy themes use
    // Color::Reset and keep the terminal's own background).
    let pal = state.palette();
    if pal.bg != Color::Reset {
        f.render_widget(Block::default().style(Style::default().bg(pal.bg)), area);
    }
    if state.dark.sleeping && state.pending().is_none() && state.modal.is_none() {
        crate::mouse::sleep(f, area, state);
        return;
    }
    let input_text_w = input_text_width(area.width);
    let input_wrapped_rows = if state.input.is_empty() {
        1u16
    } else {
        wrap_input_layout(&state.input, input_text_w, 0)
            .lines
            .len()
            .clamp(1, 5) as u16
    };
    let input_height = (input_wrapped_rows + 2).min(7).min(area.height);
    let seal_broken = state.audit_report.as_ref().is_some_and(|r| !r.ok);
    let show_todos = !state.active_todos.is_empty() && area.height >= 8;
    let show_search = state.search.active && area.height >= 6;
    let show_images = !state.pending_images.is_empty() && area.height >= 6;

    let dock = state.theme == TuiTheme::AfterDark
        && state.dark.docked
        && state.dark.fun
        && !state.messages.is_empty()
        && area.width >= 42
        && area.height >= 18
        && state.dark.layout != "zen";
    let mut constraints = vec![Constraint::Length(if dock {
        if area.height >= 34 && area.width >= 88 {
            7
        } else {
            5
        }
    } else if area.height >= 12
        && area.width >= 58
        && state.theme == TuiTheme::AfterDark
        && state.dark.layout != "zen"
        && state.dark.pulse
    {
        2
    } else {
        1
    })];
    if seal_broken && area.height >= 3 {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(0));
    if show_todos {
        constraints.push(Constraint::Length(1));
    }
    if show_search {
        constraints.push(Constraint::Length(1));
    }
    if show_images {
        constraints.push(Constraint::Length(1));
    }
    if area.height >= 2 {
        constraints.push(Constraint::Length(input_height));
    }

    let rows = Layout::vertical(constraints).split(area);
    let mut idx = 0usize;

    if state.dark.layout == "zen"
        && !state.auto_approve
        && state.open_sentinels.is_empty()
        && !seal_broken
        && state.pending().is_none()
        && !state.active_scope.as_ref().is_some_and(|x| x.no_rsi_export)
    {
        let label = state
            .active_scope
            .as_ref()
            .map(|s| sanitize_single_line(&s.label))
            .unwrap_or_default();
        f.render_widget(
            Paragraph::new(truncate_to_width(
                &format!("  {label}"),
                usize::from(
                    area.width
                        - if state.dark.fun && area.width >= 42 {
                            18
                        } else {
                            0
                        },
                ),
            ))
            .style(Style::default().fg(pal.muted)),
            rows[idx],
        );
        if state.dark.fun && area.width >= 42 {
            f.render_widget(
                Paragraph::new(crate::mouse::badge(state)),
                Rect::new(area.right() - 18, area.y, 18, 1),
            );
        }
    } else {
        render_top_bar(f, rows[idx], state);
    }
    idx += 1;

    if seal_broken && area.height >= 3 {
        render_broken_seal_banner(f, rows[idx], pal);
        idx += 1;
    }

    let conv_area = rows[idx];
    idx += 1;

    let show_split = state.split_pane.visible && area.width >= 96;
    let show_sidebar = !show_split && state.sidebar_visible && area.width >= 88;
    // Hold the last automatic geometry until the reader returns to the live edge.
    if state.dark.layout != "auto" || state.sidebar_visible || state.split_pane.visible {
        state.dark.auto_panel = false;
    } else if state.selection.is_none() && state.scroll == 0 && !state.search.active {
        state.dark.auto_panel = state
            .session_subagents
            .iter()
            .any(|a| a.status == "running");
    }
    let mission = state.dark.layout == "mission" || state.dark.auto_panel;
    if (mission || state.dark.layout == "inspector") && area.width >= 96 && conv_area.height >= 5 {
        let cols = Layout::horizontal([
            Constraint::Min(52),
            Constraint::Length(if state.ease.width == 0 {
                (area.width / 3).clamp(40, 56)
            } else {
                state.ease.width.min(area.width.saturating_sub(52))
            }),
        ])
        .split(conv_area);
        render_conversation(f, cols[0], state);
        crate::instruments::panel(f, cols[1], state, mission);
    } else if (matches!(state.dark.layout, "mission" | "inspector")) && conv_area.height >= 10 {
        let rows = Layout::vertical([
            Constraint::Min(4),
            Constraint::Length((conv_area.height / 2).min(16)),
        ])
        .split(conv_area);
        render_conversation(f, rows[0], state);
        crate::instruments::panel(f, rows[1], state, mission);
    } else if show_split {
        let cols = Layout::horizontal([Constraint::Percentage(52), Constraint::Percentage(48)])
            .split(conv_area);
        render_conversation(f, cols[0], state);
        render_split_pane(f, cols[1], state);
    } else if show_sidebar {
        let cols =
            Layout::horizontal([Constraint::Min(56), Constraint::Length(27)]).split(conv_area);
        render_conversation(f, cols[0], state);
        render_sidebar(f, cols[1], state);
    } else {
        render_conversation(f, conv_area, state);
    }

    if state.mission.hits.borrow().is_empty() {
        state.mission.focused = false;
    }
    if show_todos {
        render_todo_strip(f, rows[idx], state);
        idx += 1;
    }
    if show_search {
        render_search_bar(f, rows[idx], state);
        idx += 1;
    }
    if show_images {
        render_image_attach_strip(f, rows[idx], state);
        idx += 1;
    }

    if area.height >= 2 && idx < rows.len() {
        render_input(f, rows[idx], state);
        if state.scroll > 0
            && state.modal.is_none()
            && !state.search.active
            && state.pending().is_none()
            && !state.is_streaming()
            && state.live_status.is_none()
            && area.width >= 30
            && state.ease.take.is_none()
            && rows[idx].height > 0
        {
            let label = if state.ease.unread > 0 {
                format!(" ↓ {} new · Latest ", state.ease.unread)
            } else {
                " ↓ Latest ".to_owned()
            };
            let w = display_width(&label).min(usize::from(area.width.saturating_sub(2))) as u16;
            let hit = Rect::new(rows[idx].right() - w - 1, rows[idx].y, w, 1);
            let pill_bg = if state.theme == TuiTheme::AfterDark {
                pal.bg
            } else {
                pal.surface_hi
            };
            f.render_widget(
                Paragraph::new(label).style(
                    Style::default()
                        .fg(pal.accent)
                        .bg(pill_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                hit,
            );
            state.ease.jump = Some(hit);
        }
    }

    // Slash command or @file completion popover right above the reactive hairline
    if state.modal.is_none() && !state.search.active {
        if state.input.starts_with('/') && !state.input.contains(' ') {
            render_slash_hints(f, conv_area, state);
        } else if state.input == "?" {
            render_shortcut_hints(f, conv_area, state);
        } else if crate::palette_search::active_at_mention(&state.input, state.cursor_byte_idx())
            .is_some()
        {
            render_at_file_hints(f, conv_area, state);
        }
    }

    if let Some(mut modal) = state.modal.take() {
        modals::paint_modal_backdrop(f, area, pal);
        render_modal(f, area, &mut modal, state);
        state.modal = Some(modal);
    }
    if state.pending().is_none() && state.selection.is_none() && state.dark.step < 8 && !seal_broken
    {
        crate::fx::paint(f, state);
    }
    if let Some(p) = state.pending() {
        modals::paint_modal_backdrop(f, area, pal);
        render_approval_modal(
            f,
            area,
            p,
            state.pending_queue.len(),
            state.is_approval_armed(),
            state.pending_auto_confirm,
            pal,
        );
    }
}

pub(crate) fn render_broken_seal_banner(f: &mut Frame, area: Rect, pal: Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let line = Line::from(vec![
        Span::styled(
            "  ⚠ SEAL BROKEN: ",
            Style::default()
                .fg(pal.accent_fg)
                .bg(pal.err)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {SEAL_BROKEN_BANNER}"),
            Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

pub(crate) fn render_top_bar(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = state.palette();

    let gpu_txt = match &state.basalt {
        Some(b)
            if b.reachable
                && b.telemetry
                && b.vram_used_mib.is_finite()
                && b.vram_total_mib > 0.0
                && b.temp_c.is_finite() =>
        {
            format!("{:.1}GiB · {:.0}°C", b.vram_used_mib / 1024.0, b.temp_c)
        }
        // Telemetry served but no GPU memory reported (CPU-only engine).
        Some(b) if b.reachable && b.telemetry => "no GPU".to_string(),
        // Reachable but the backend serves no /status (remote front end): the
        // numbers are unknown, not zero.
        Some(b) if b.reachable => "remote".to_string(),
        // The first status request has not come back yet.
        None => "connecting".to_string(),
        _ => "offline".to_string(),
    };
    let sid = state
        .session_id
        .as_deref()
        .map(short_id)
        .unwrap_or_else(|| "—".to_string());

    let think_color = match state.thinking_level {
        ThinkingLevel::Off => pal.dim,
        ThinkingLevel::Low => pal.ok,
        ThinkingLevel::Medium => pal.tir,
        ThinkingLevel::High => pal.accent,
        ThinkingLevel::Max => pal.secondary,
    };

    let mut left_spans = vec![Span::raw("  ")];
    if state.theme == TuiTheme::AfterDark {
        left_spans.push(Span::styled(
            "modesty",
            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
        ));
    } else {
        left_spans.extend(gradient_spans(
            "modesty",
            pal.accent,
            pal.tir,
            pal.secondary,
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }

    // 1. Living Scope Frame badge
    let scope_name = state
        .active_scope
        .as_ref()
        .map(|s| {
            if !s.label.trim().is_empty() {
                s.label.as_str()
            } else {
                s.name.as_str()
            }
        })
        .unwrap_or("Default");
    let no_export = state.active_scope.as_ref().is_some_and(|s| s.no_rsi_export);
    if state.theme == TuiTheme::AfterDark {
        let full = area.width as usize;
        let mut priority = Vec::new();
        if state.pending().is_some() {
            priority.push(("APPROVAL", pal.err));
        }
        if state.auto_approve {
            priority.push(("AUTO", pal.warn));
        }
        if no_export {
            priority.push(("NO EXPORT", pal.warn));
        }
        if state.audit_report.as_ref().is_some_and(|r| !r.ok) {
            priority.push(("SEAL BROKEN", pal.err));
        }
        let alerts = state.open_sentinels.len();
        let notice = if alerts == 1 {
            "1 alert".to_string()
        } else {
            format!("{alerts} alerts")
        };
        if alerts > 0 {
            priority.push((&notice, pal.warn));
        }
        let mut bar = Line::from(left_spans);
        let budget: usize = priority
            .iter()
            .map(|(t, _)| t.len() + if *t == "AUTO" { 4 } else { 3 })
            .sum();
        let slot = if area.height >= 5 {
            if state.dark.pulse && full >= budget + 65 {
                42
            } else if state.dark.pulse && full >= budget + 53 {
                33
            } else if full >= budget + 34 {
                20
            } else {
                0
            }
        } else if area.height > 1 && full >= budget + 62 {
            40
        } else if area.height > 1 && full >= budget + 49 {
            31
        } else if state.dark.fun && full >= budget + 42 {
            18
        } else {
            0
        };
        let w = full - slot;
        if slot > 0 {
            crate::instruments::corner(
                f,
                Rect::new(area.x + w as u16, area.y, slot as u16, area.height),
                state,
            );
        }
        if budget > 0 && bar.width() + budget + 8 > w {
            bar = Line::default();
        }
        for (label, color) in priority {
            if label == "AUTO" {
                bar.spans
                    .push(Span::styled("  · ", Style::default().fg(pal.border)));
                bar.spans.push(Span::styled(
                    "AUTO",
                    Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
                ));
                continue;
            }
            bar.spans.push(Span::styled(
                format!(" {label} "),
                Style::default()
                    .bg(color)
                    .fg(pal.accent_fg)
                    .add_modifier(Modifier::BOLD),
            ));
            bar.spans.push(Span::raw(" "));
        }
        let mut add = |text: &str, color| {
            if bar.width() + display_width(text) + 4 <= w {
                bar.spans
                    .push(Span::styled("  · ", Style::default().fg(pal.border)));
                bar.spans
                    .push(Span::styled(text.to_owned(), Style::default().fg(color)));
            }
        };
        let scope = truncate_to_width(scope_name, w.saturating_sub(budget + 37).clamp(7, 28));
        add(&scope, scope_accent_color(state.active_scope.as_ref(), pal));
        if gpu_txt == "offline" {
            add("model offline", pal.err);
        }
        if state.audit_report.is_none() {
            if state.audit_check.in_flight() {
                add("checking", pal.dim);
            } else {
                add("unchecked", pal.warn);
            }
        } else if state.audit_report.as_ref().is_some_and(|r| r.ok) {
            add("✓ Checked", pal.ok);
        }
        if !state.session_subagents.is_empty() {
            add(
                &format!("{} agents", state.session_subagents.len()),
                pal.secondary,
            );
        }
        if area.height == 1 && !state.messages.is_empty() {
            add(&state.active_model, pal.muted);
            add(&format!("think:{}", state.thinking_level), think_color);
        }
        f.render_widget(Paragraph::new(bar), Rect::new(area.x, area.y, w as u16, 1));
        if area.height >= 5 && w >= 22 {
            let phase = if state.pending().is_some() {
                "APPROVAL"
            } else if state.dark.failed {
                "ERROR"
            } else if state.is_streaming() {
                "RUN"
            } else {
                "IDLE"
            };
            let ticks = if state.motion_enabled && state.is_streaming() {
                (state.dark.frame % 8) as usize
            } else {
                0
            };
            let mut meter = String::from("········");
            if state.is_streaming() {
                meter.replace_range(ticks * 2..ticks * 2 + 2, "▍");
            }
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("  M–01   ", Style::default().fg(pal.dim)),
                    Span::styled(meter, Style::default().fg(pal.accent)),
                    Span::styled(format!("   {phase}"), Style::default().fg(pal.text)),
                ])),
                Rect::new(area.x, area.bottom() - 2, w as u16, 1),
            );
        }
        if area.height > 1 {
            let model = format!(
                "  {}   ·   think:{}",
                sanitize_single_line(&state.active_model),
                state.thinking_level
            );
            f.render_widget(
                Paragraph::new(truncate_to_width(&model, w)).style(Style::default().fg(pal.muted)),
                Rect::new(area.x, area.y + 1, w as u16, 1),
            );
        }
        return;
    }
    let scope_label = if no_export {
        format!("[Scope: {scope_name} 🔒 No-Export]")
    } else {
        format!("[Scope: {scope_name}]")
    };
    let scope_color = scope_accent_color(state.active_scope.as_ref(), pal);
    left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
    left_spans.push(Span::styled(
        scope_label,
        Style::default()
            .fg(scope_color)
            .add_modifier(Modifier::BOLD),
    ));

    // 2. Live Audit Seal
    left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
    match &state.audit_report {
        Some(r) if r.ok => {
            left_spans.push(Span::styled("✓ Checked", Style::default().fg(pal.ok)));
        }
        Some(_) => {
            left_spans.push(Span::styled(
                "⚠ Seal Broken",
                Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
            ));
        }
        None if state.audit_check.in_flight() => {
            left_spans.push(Span::styled("○ Checking", Style::default().fg(pal.dim)));
        }
        None => {
            left_spans.push(Span::styled("○ Unchecked", Style::default().fg(pal.dim)));
        }
    }

    // 3. Accessible Sentinel Status Indicators (WCAG 1.4.1: distinct shapes + domain letters, not color-only)
    let (code_alert, ledger_alert, fleet_alert) = state.sentinel_domain_alerts();
    let open_count = state.open_sentinels.len();
    left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
    left_spans.push(Span::styled("Sentinels: ", Style::default().fg(pal.dim)));
    for (i, (alert, dom)) in [(code_alert, "C"), (ledger_alert, "L"), (fleet_alert, "F")]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            left_spans.push(Span::raw(" "));
        }
        let (shape, col) = if alert {
            ("▲", pal.warn)
        } else {
            ("✓", pal.ok)
        };
        left_spans.push(Span::styled(
            format!("{shape}{dom}"),
            Style::default().fg(col),
        ));
    }
    if open_count > 0 {
        left_spans.push(Span::styled(
            format!(" ({open_count})"),
            Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
        ));
    }

    // 4. Active Subagent Fleet badge (Ctrl+F)
    let active_subs = state
        .session_subagents
        .iter()
        .filter(|s| s.status == "running" || s.status == "paused")
        .count();
    let paused_subs = state
        .session_subagents
        .iter()
        .filter(|s| s.status == "paused")
        .count();
    if active_subs > 0 {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        let badge_txt = if paused_subs > 0 && paused_subs == active_subs {
            format!("⏸ {paused_subs} paused (^f)")
        } else {
            format!("⚡ {active_subs}/{SUBAGENT_MAX_CONCURRENT} agents (^f)")
        };
        left_spans.push(Span::styled(
            badge_txt,
            Style::default()
                .fg(if paused_subs > 0 && paused_subs == active_subs {
                    pal.warn
                } else {
                    pal.accent
                })
                .add_modifier(Modifier::BOLD),
        ));
    } else if !state.session_subagents.is_empty() {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled(
            format!("◈ {} agents (^f)", state.session_subagents.len()),
            Style::default().fg(pal.ok),
        ));
    }

    let total_w = area.width as usize;
    let cur_w: usize = left_spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();

    // Secondary telemetry (model, thinking, auto, approval) when room permits
    let think_label = format!("think:{}", state.thinking_level);
    let model_seg_w = 3
        + UnicodeWidthStr::width(state.active_model.as_str())
        + 3
        + UnicodeWidthStr::width(think_label.as_str());
    if cur_w + model_seg_w + 4 <= total_w {
        left_spans.extend([
            Span::styled(" · ", Style::default().fg(pal.border)),
            Span::styled(state.active_model.clone(), Style::default().fg(pal.muted)),
            Span::styled(" · ", Style::default().fg(pal.border)),
            Span::styled(think_label, Style::default().fg(think_color)),
        ]);
    }
    if state.auto_approve {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled("auto", Style::default().fg(pal.warn)));
    }
    if state.pending().is_some() {
        left_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
        left_spans.push(Span::styled(
            "approval required",
            Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
        ));
    }

    let right_text = if state.last_tok_s > 0.0 && state.last_tok_s.is_finite() {
        format!("{:.0} tok/s · {gpu_txt} · #{sid} ", state.last_tok_s)
    } else {
        format!("{gpu_txt} · #{sid} ")
    };
    let left_width: usize = left_spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let right_width = UnicodeWidthStr::width(right_text.as_str());

    if left_width + right_width + 2 <= total_w {
        let gap = total_w - left_width - right_width;
        left_spans.push(Span::raw(" ".repeat(gap)));
        left_spans.push(Span::styled(right_text, Style::default().fg(pal.dim)));
    }

    f.render_widget(Paragraph::new(Line::from(left_spans)), area);
}

pub(crate) fn task_done(status: &str) -> bool {
    status.eq_ignore_ascii_case("done") || status.eq_ignore_ascii_case("completed")
}
pub(crate) fn task_active(status: &str) -> bool {
    ["active", "running", "in_progress", "in-progress"]
        .iter()
        .any(|v| status.eq_ignore_ascii_case(v))
}
pub(crate) fn format_todo_summary(items: &[TodoItem]) -> Option<(usize, usize, String)> {
    if items.is_empty() {
        return None;
    }
    let total = items.len();
    let done = items.iter().filter(|it| task_done(&it.status)).count();
    let active = items
        .iter()
        .find(|it| task_active(&it.status))
        .or_else(|| items.iter().find(|it| !task_done(&it.status)))
        .map(|it| it.content.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all done".to_string());
    Some((done, total, active))
}

pub(crate) fn render_todo_strip(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some((done, total, active)) = format_todo_summary(&state.active_todos) else {
        return;
    };
    let pal = state.palette();
    let pad_x: usize = if area.width >= 20 { 2 } else { 1 };
    let usable = (area.width as usize).saturating_sub(pad_x * 2);
    if usable < 6 {
        return;
    }

    let count_label = format!("✓ {done}/{total} tasks");
    let sep = " · ";
    let prefix_w = display_width(&count_label) + display_width(sep);
    let max_active_w = usable.saturating_sub(prefix_w);

    let active_display = if max_active_w == 0 {
        String::new()
    } else {
        let cleaned = sanitize_single_line(&active);
        truncate_to_width(&cleaned, max_active_w)
    };

    let count_color = if done == total { pal.ok } else { pal.accent };
    let mut spans = vec![
        Span::raw(" ".repeat(pad_x)),
        Span::styled(
            count_label,
            Style::default()
                .fg(count_color)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if !active_display.is_empty() {
        spans.push(Span::styled(sep, Style::default().fg(pal.border)));
        spans.push(Span::styled(
            active_display,
            Style::default().fg(if done == total { pal.ok } else { pal.text }),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
