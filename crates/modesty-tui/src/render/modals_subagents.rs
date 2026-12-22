use super::conversation::wrapped_line_rows;
use super::modals::{centered_modal_rect, pct_of_dim, prepare_glass_modal};
use crate::*;
use modesty_core::{
    BackgroundTaskInfo, BackgroundTaskOutput, SubagentDetail, SubagentInfo, SUBAGENT_MAX_CONCURRENT,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, List, ListItem, Paragraph, Wrap},
    Frame,
};

/// State bundle for [`render_bg_tasks_modal`].
pub(crate) struct BgTasksModalView<'a> {
    pub(crate) tasks: &'a [BackgroundTaskInfo],
    pub(crate) selected: usize,
    pub(crate) output_preview: Option<&'a BackgroundTaskOutput>,
    pub(crate) output_scroll: &'a mut usize,
    pub(crate) confirm_kill_id: Option<&'a str>,
}

pub(crate) fn render_bg_tasks_modal(
    f: &mut Frame,
    area: Rect,
    view: BgTasksModalView<'_>,
    pal: Palette,
) {
    let BgTasksModalView {
        tasks,
        selected,
        output_preview,
        output_scroll,
        confirm_kill_id,
    } = view;
    let Some(rect) = centered_modal_rect(area, 80, 48, 98, pct_of_dim(area.height, 80), 12, 30)
    else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let running_count = tasks.iter().filter(|t| t.running).count();
    let title = if let Some(cid) = confirm_kill_id {
        format!(
            " Background Tasks · Press x/K again to KILL {} (any other key cancels) ",
            short_id(cid)
        )
    } else {
        format!(
            " Background Tasks · {} running / {} total (j/k/↑/↓ select · Enter tail · x/K kill · r refresh · Esc close) ",
            running_count,
            tasks.len()
        )
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if running_count > 0 {
            pal.accent
        } else {
            pal.muted
        }))
        .style(Style::default().bg(pal.modal_bg()));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    if tasks.is_empty() {
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No background tasks running or recorded yet.",
                Style::default().fg(pal.muted),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Background shell commands started by Modesty appear here for live tailing and termination.",
                Style::default().fg(pal.dim),
            )),
        ];
        f.render_widget(Paragraph::new(empty).wrap(Wrap { trim: false }), inner);
        return;
    }

    let list_h = (tasks.len() as u16)
        .clamp(1, 7)
        .min(inner.height.saturating_sub(4).max(1));
    let chunks = Layout::vertical([
        Constraint::Length(list_h),
        Constraint::Length(1),
        Constraint::Min(2),
    ])
    .split(inner);

    let max_visible = (chunks[0].height as usize).max(1);
    let start = selected
        .saturating_sub(max_visible.saturating_sub(1))
        .min(tasks.len().saturating_sub(max_visible));
    let list_items: Vec<ListItem> = tasks
        .iter()
        .enumerate()
        .skip(start)
        .take(max_visible)
        .map(|(i, t)| {
            let is_sel = i == selected;
            let badge = if t.running {
                "●"
            } else if t.exit_code == Some(0) {
                "✓"
            } else {
                "✗"
            };
            let cmd_preview: String = t.command.chars().take(42).collect();
            let pid_str = t.pid.map(|p| format!(" pid:{p}")).unwrap_or_default();
            let row = format!(
                "  {badge} {} · {} [{} · {:.1}s{pid_str}] — {cmd_preview}",
                short_id(&t.id),
                t.label,
                t.status,
                t.elapsed_secs
            );
            let style = if is_sel {
                Style::default()
                    .fg(pal.accent_fg)
                    .bg(pal.accent)
                    .add_modifier(Modifier::BOLD)
            } else if t.running {
                Style::default().fg(pal.ok)
            } else if t.exit_code == Some(0) {
                Style::default().fg(pal.text)
            } else {
                Style::default().fg(pal.warn)
            };
            ListItem::from(Line::from(Span::styled(row, style)))
        })
        .collect();
    f.render_widget(List::new(list_items), chunks[0]);

    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(pal.border),
        )),
        chunks[1],
    );

    if let Some(out) = output_preview {
        let mut lines: Vec<Line<'static>> = vec![Line::from(vec![
            Span::styled(
                " Output ",
                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(short_id(&out.id), Style::default().fg(pal.text)),
            Span::styled(
                format!(
                    " [{} · {:.1}s]  (PgUp/PgDn scroll · x/K kill)",
                    out.status, out.elapsed_s
                ),
                Style::default().fg(pal.dim),
            ),
        ])];
        if out.output.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                "  (no output captured yet)",
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            )));
        } else {
            for raw in out.output.lines() {
                lines.push(Line::from(Span::styled(
                    format!("  {}", sanitize_effect_line(raw)),
                    Style::default().fg(pal.code_fg),
                )));
            }
        }
        let out_w = (chunks[2].width as usize).max(1);
        let total_rows: usize = lines.iter().map(|l| wrapped_line_rows(l, out_w)).sum();
        let max_scroll = total_rows.saturating_sub(chunks[2].height as usize);
        *output_scroll = (*output_scroll).min(max_scroll);
        let scroll_y = (*output_scroll).min(u16::MAX as usize) as u16;
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll_y, 0)),
            chunks[2],
        );
    } else if let Some(t) = tasks.get(selected) {
        let detail = vec![
            Line::from(vec![
                Span::styled(" Command: ", Style::default().fg(pal.dim)),
                Span::styled(
                    sanitize_single_line(&t.command),
                    Style::default().fg(pal.text),
                ),
            ]),
            Line::from(vec![
                Span::styled(" CWD:     ", Style::default().fg(pal.dim)),
                Span::styled(sanitize_single_line(&t.cwd), Style::default().fg(pal.muted)),
            ]),
            Line::from(vec![
                Span::styled(" Log:     ", Style::default().fg(pal.dim)),
                Span::styled(
                    sanitize_single_line(&t.log_path),
                    Style::default().fg(pal.muted),
                ),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                " Press Enter to view tail output · x/K to kill · r to refresh · Esc to close",
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            )),
        ];
        f.render_widget(Paragraph::new(detail).wrap(Wrap { trim: false }), chunks[2]);
    }
}

/// State bundle for [`render_subagents_modal`].
pub(crate) struct SubagentsModalView<'a> {
    pub(crate) items: &'a [SubagentInfo],
    pub(crate) selected: usize,
    pub(crate) scope_all: bool,
    pub(crate) detail: Option<&'a SubagentDetail>,
    pub(crate) tab: u8,
    pub(crate) scroll: &'a mut usize,
    pub(crate) input_mode: &'a SubagentModalInput,
    pub(crate) input_buf: &'a str,
}

pub(crate) fn render_subagents_modal(
    f: &mut Frame,
    area: Rect,
    view: SubagentsModalView<'_>,
    pal: Palette,
) {
    let SubagentsModalView {
        items,
        selected,
        scope_all,
        detail,
        tab,
        scroll,
        input_mode,
        input_buf,
    } = view;
    let Some(modal_area) =
        centered_modal_rect(area, 92, 68, 128, pct_of_dim(area.height, 86), 18, 42)
    else {
        return;
    };

    prepare_glass_modal(f, area, modal_area, pal);

    let active_n = items
        .iter()
        .filter(|s| s.status == "running" || s.status == "paused")
        .count();
    let scope_label = if scope_all {
        "All Sessions"
    } else {
        "This Session"
    };
    let title = format!(
        " Subagent Fleet ({active_n}/{SUBAGENT_MAX_CONCURRENT} active · {} total · {scope_label}) ",
        items.len()
    );

    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(pal.modal_bg()));
    let inner = block.inner(modal_area);
    f.render_widget(block, modal_area);

    let footer_h = if matches!(input_mode, SubagentModalInput::None) {
        2
    } else {
        3
    };
    let rows = Layout::vertical([Constraint::Min(8), Constraint::Length(footer_h)]).split(inner);
    let cols =
        Layout::horizontal([Constraint::Percentage(34), Constraint::Percentage(66)]).split(rows[0]);

    // Left pane: subagent fleet list
    let list_block = Block::default()
        .title(Span::styled(" Agents ", Style::default().fg(pal.muted)))
        .borders(Borders::RIGHT)
        .border_style(Style::default().fg(pal.border));
    let list_inner = list_block.inner(cols[0]);
    f.render_widget(list_block, cols[0]);

    if items.is_empty() {
        let empty = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                " No subagents yet.",
                Style::default().fg(pal.dim),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " Press `n` to spawn one,",
                Style::default().fg(pal.muted),
            )),
            Line::from(Span::styled(
                " or `f` to view all sessions.",
                Style::default().fg(pal.muted),
            )),
        ]);
        f.render_widget(empty, list_inner);
    } else {
        let max_visible = ((list_inner.height as usize) / 2).max(1);
        let start = selected
            .saturating_sub(max_visible.saturating_sub(1))
            .min(items.len().saturating_sub(max_visible));
        let list_items: Vec<ListItem> = items
            .iter()
            .enumerate()
            .skip(start)
            .take(max_visible)
            .map(|(i, s)| {
                let is_sel = i == selected;
                let (glyph, col) = match s.status.as_str() {
                    "running" => ("●", pal.accent),
                    "paused" => ("⏸", pal.warn),
                    "done" | "stopped" => ("✓", pal.ok),
                    _ => ("✗", pal.err),
                };
                let secs = format!("{:.1}s", s.elapsed_ms as f64 / 1000.0);
                let step_txt = if s.max_steps > 0 {
                    format!("{}/{}", s.step, s.max_steps)
                } else {
                    String::new()
                };
                let ro = if s.read_only { " RO" } else { "" };
                let row_bg = if is_sel { pal.code_bg } else { pal.bg };
                let act: String = sanitize_single_line(&s.last_activity)
                    .chars()
                    .take(28)
                    .collect();
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!(" {glyph} "), Style::default().fg(col)),
                        Span::styled(
                            s.role.clone(),
                            Style::default()
                                .fg(if is_sel { pal.accent } else { pal.text })
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(ro, Style::default().fg(pal.tir)),
                        Span::styled(format!("  {step_txt} {secs}"), Style::default().fg(pal.dim)),
                    ]),
                    Line::from(vec![
                        Span::raw("   "),
                        Span::styled(act, Style::default().fg(pal.muted)),
                    ]),
                ])
                .style(Style::default().bg(row_bg))
            })
            .collect();
        f.render_widget(List::new(list_items), list_inner);
    }

    // Right pane: header + tabs + scrollable live detail
    let right_rows = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(1),
        Constraint::Min(4),
    ])
    .split(cols[1]);

    if let Some(sel) = detail.map(|d| &d.info).or_else(|| items.get(selected)) {
        let status_col = match sel.status.as_str() {
            "running" => pal.accent,
            "paused" => pal.warn,
            "done" | "stopped" => pal.ok,
            _ => pal.err,
        };
        let secs = format!("{:.1}s", sel.elapsed_ms as f64 / 1000.0);
        let hdr = vec![
            Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    sel.role.clone(),
                    Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" ({}) ", sel.id), Style::default().fg(pal.dim)),
                Span::styled(
                    format!("[{}]", sel.status.to_uppercase()),
                    Style::default().fg(status_col).add_modifier(Modifier::BOLD),
                ),
                if sel.read_only {
                    Span::styled(" · READ-ONLY", Style::default().fg(pal.tir))
                } else {
                    Span::styled(" · WRITE", Style::default().fg(pal.warn))
                },
            ]),
            Line::from(vec![
                Span::styled(
                    format!(
                        " {} steps · budget {} · {} TIR hops · {} tools · {} steers · {secs}",
                        sel.step,
                        if sel.max_steps == 0 {
                            "—".into()
                        } else {
                            sel.max_steps.to_string()
                        },
                        sel.tir_hops,
                        sel.tool_calls,
                        sel.steering_count
                    ),
                    Style::default().fg(pal.muted),
                ),
                if !sel.model.is_empty() {
                    Span::styled(format!(" · {}", sel.model), Style::default().fg(pal.dim))
                } else {
                    Span::raw("")
                },
            ]),
            Line::from(vec![
                Span::styled(" task: ", Style::default().fg(pal.dim)),
                Span::styled(
                    sanitize_effect_line(&sel.prompt_preview),
                    Style::default().fg(pal.text),
                ),
            ]),
        ];
        f.render_widget(Paragraph::new(hdr), right_rows[0]);

        // Tab strip
        let tab_style = |idx: u8| {
            if tab == idx {
                Style::default()
                    .fg(pal.accent)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default().fg(pal.dim)
            }
        };
        let tabs_line = Line::from(vec![
            Span::raw(" "),
            Span::styled("[1] Live Trace", tab_style(0)),
            Span::raw("   "),
            Span::styled("[2] Summary", tab_style(1)),
            Span::raw("   "),
            Span::styled("[3] Transcript", tab_style(2)),
        ]);
        f.render_widget(Paragraph::new(tabs_line), right_rows[1]);

        // Body lines
        let mut body: Vec<Line<'static>> = Vec::new();
        match tab {
            0 => {
                if let Some(d) = detail {
                    if d.events.is_empty() {
                        body.push(Line::from(Span::styled(
                            " Waiting for trace events…",
                            Style::default().fg(pal.dim),
                        )));
                    } else {
                        for ev in &d.events {
                            let badge_col = match ev.kind.as_str() {
                                "steer" => pal.secondary,
                                "tir_hop" => pal.tir,
                                "tool" | "tool_done" => {
                                    if ev.ok == Some(false) {
                                        pal.err
                                    } else {
                                        pal.ok
                                    }
                                }
                                "pause" | "stop" => pal.warn,
                                "error" | "killed" => pal.err,
                                "done" => pal.ok,
                                _ => pal.muted,
                            };
                            let ts_s = format!("+{:.1}s", ev.elapsed_ms as f64 / 1000.0);
                            body.push(Line::from(vec![
                                Span::styled(format!(" {ts_s:>6} "), Style::default().fg(pal.dim)),
                                Span::styled(
                                    format!("[{:<9}] ", ev.kind),
                                    Style::default().fg(badge_col),
                                ),
                                Span::styled(
                                    sanitize_effect_line(&ev.label),
                                    Style::default().fg(pal.text),
                                ),
                            ]));
                            if !ev.detail.trim().is_empty() {
                                body.push(Line::from(vec![
                                    Span::raw("                  "),
                                    Span::styled(
                                        sanitize_effect_line(&ev.detail),
                                        Style::default().fg(pal.dim),
                                    ),
                                ]));
                            }
                        }
                    }
                }
            }
            1 => {
                let text = if sel.summary.trim().is_empty() {
                    "(No summary yet — subagent is still working.)".to_string()
                } else {
                    sanitize_terminal_text(&sel.summary)
                };
                for line in text.lines() {
                    body.push(Line::from(Span::styled(
                        format!(" {line}"),
                        Style::default().fg(pal.text),
                    )));
                }
            }
            _ => {
                if let Some(d) = detail {
                    for msg in &d.messages {
                        if msg.role == "system" {
                            continue;
                        }
                        let role_col = match msg.role.as_str() {
                            "user" => pal.secondary,
                            "assistant" => pal.accent,
                            "tool" => pal.tir,
                            _ => pal.dim,
                        };
                        let label = match msg.name.as_deref() {
                            Some(n) => format!("{} ({n})", msg.role),
                            None => msg.role.clone(),
                        };
                        body.push(Line::from(Span::styled(
                            format!(" ── {label} ──"),
                            Style::default().fg(role_col).add_modifier(Modifier::BOLD),
                        )));
                        for l in sanitize_terminal_text(&msg.content).lines().take(24) {
                            body.push(Line::from(Span::styled(
                                format!(" {l}"),
                                Style::default().fg(pal.text),
                            )));
                        }
                        body.push(Line::from(""));
                    }
                }
            }
        }
        let content_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(pal.border));
        let view_h = right_rows[2].height.saturating_sub(1) as usize;
        let view_w = (right_rows[2].width as usize).max(1);
        let total_rows: usize = body.iter().map(|l| wrapped_line_rows(l, view_w)).sum();
        let max_scroll = total_rows.saturating_sub(view_h);
        *scroll = (*scroll).min(max_scroll);
        f.render_widget(
            Paragraph::new(body)
                .block(content_block)
                .wrap(Wrap { trim: false })
                .scroll(((*scroll).min(u16::MAX as usize) as u16, 0)),
            right_rows[2],
        );
    }

    // Bottom steering / key legend bar
    let footer_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(pal.border));
    let footer_inner = footer_block.inner(rows[1]);
    f.render_widget(footer_block, rows[1]);

    match input_mode {
        SubagentModalInput::None => {
            let legend = Line::from(vec![
                Span::styled(
                    " s/Enter",
                    Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" steer/follow-up  ", Style::default().fg(pal.dim)),
                Span::styled(
                    "i",
                    Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" interrupt&steer  ", Style::default().fg(pal.dim)),
                Span::styled("p", Style::default().fg(pal.text)),
                Span::styled(" pause/resume  ", Style::default().fg(pal.dim)),
                Span::styled("x", Style::default().fg(pal.text)),
                Span::styled(" stop  ", Style::default().fg(pal.dim)),
                Span::styled("K", Style::default().fg(pal.err)),
                Span::styled(" kill  ", Style::default().fg(pal.dim)),
                Span::styled("n", Style::default().fg(pal.ok)),
                Span::styled(" spawn  ", Style::default().fg(pal.dim)),
                Span::styled("f", Style::default().fg(pal.text)),
                Span::styled(" scope  ", Style::default().fg(pal.dim)),
                Span::styled("Esc", Style::default().fg(pal.dim)),
                Span::styled(" close", Style::default().fg(pal.dim)),
            ]);
            f.render_widget(Paragraph::new(legend), footer_inner);
        }
        SubagentModalInput::Steer { interrupt } => {
            let prompt_lbl = if *interrupt {
                " ⚡ INTERRUPT & STEER > "
            } else {
                " ↗ STEER / FOLLOW-UP > "
            };
            let line = Line::from(vec![
                Span::styled(
                    prompt_lbl,
                    Style::default()
                        .fg(if *interrupt { pal.warn } else { pal.accent })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(input_buf.to_string(), Style::default().fg(pal.text)),
                Span::styled("█", Style::default().fg(pal.accent)),
            ]);
            let hint = Line::from(Span::styled(
                " Enter to send (prefix `!` to interrupt immediately) · Esc to cancel",
                Style::default().fg(pal.dim),
            ));
            f.render_widget(Paragraph::new(vec![line, hint]), footer_inner);
        }
        SubagentModalInput::SpawnRole => {
            let line = Line::from(vec![
                Span::styled(
                    " ⚡ SPAWN ROLE (research/coder/reviewer/accountant) > ",
                    Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                ),
                Span::styled(input_buf.to_string(), Style::default().fg(pal.text)),
                Span::styled("█", Style::default().fg(pal.ok)),
            ]);
            let hint = Line::from(Span::styled(
                " Enter to set task prompt (default: research) · Esc to cancel",
                Style::default().fg(pal.dim),
            ));
            f.render_widget(Paragraph::new(vec![line, hint]), footer_inner);
        }
        SubagentModalInput::SpawnPrompt { role } => {
            let line = Line::from(vec![
                Span::styled(
                    format!(" ⚡ TASK FOR [{role}] > "),
                    Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                ),
                Span::styled(input_buf.to_string(), Style::default().fg(pal.text)),
                Span::styled("█", Style::default().fg(pal.ok)),
            ]);
            let hint = Line::from(Span::styled(
                " Enter to launch specialist subagent · Esc to cancel",
                Style::default().fg(pal.dim),
            ));
            f.render_widget(Paragraph::new(vec![line, hint]), footer_inner);
        }
    }
}
