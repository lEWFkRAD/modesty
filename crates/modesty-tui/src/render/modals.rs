use super::modals_artifacts::render_artifacts_modal;
use super::modals_palette::{render_command_palette_modal, render_theme_picker_modal};
use super::modals_sites_update::{render_sites_modal, render_update_modal};
use super::modals_subagents::{
    render_bg_tasks_modal, render_subagents_modal, BgTasksModalView, SubagentsModalView,
};
use super::scope_accent_color;
use crate::*;
use modesty_core::{ScopeDefinition, SentinelCase};
use modesty_effects::PendingApproval;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap},
    Frame,
};

/// Computes a centered modal `Rect` strictly contained inside `area`, using `u32`
/// arithmetic to prevent `u16` multiplication overflow on ultra-wide terminals
/// (width >= 713) and strictly clamping `<= area.width` / `<= area.height` so
/// `ratatui::Clear` can NEVER panic out-of-bounds on tiny terminals.
pub(crate) fn centered_modal_rect(
    area: Rect,
    pct_w: u32,
    min_w: u16,
    max_w: u16,
    desired_h: u16,
    min_h: u16,
    max_h: u16,
) -> Option<Rect> {
    if area.width < 4 || area.height < 3 {
        return None;
    }
    let avail_w = area.width.saturating_sub(2).max(1);
    let target_w = ((area.width as u32).saturating_mul(pct_w) / 100).min(u16::MAX as u32) as u16;
    let lo_w = min_w.min(max_w);
    let w = target_w
        .clamp(lo_w, max_w)
        .min(avail_w)
        .min(area.width)
        .max(1);

    let avail_h = area.height.saturating_sub(2).max(1);
    let lo_h = min_h.min(max_h);
    let h = desired_h
        .clamp(lo_h, max_h)
        .min(avail_h)
        .min(area.height)
        .max(1);

    let x = area.x.saturating_add(area.width.saturating_sub(w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(h) / 2);
    let rect = Rect::new(x, y, w, h).intersection(area);
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    Some(rect)
}

pub(crate) fn pct_of_dim(dim: u16, pct: u32) -> u16 {
    ((dim as u32).saturating_mul(pct) / 100).min(u16::MAX as u32) as u16
}

/// Fast integer RGB blend (avoids sRGB pow in full-screen backdrop/shadow loops).
fn fast_mix_rgb(
    a: ratatui::style::Color,
    b: ratatui::style::Color,
    pct: u16,
) -> ratatui::style::Color {
    use ratatui::style::Color;
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let k = pct.min(100);
            let inv = 100 - k;
            Color::Rgb(
                ((u16::from(r1) * inv + u16::from(r2) * k) / 100) as u8,
                ((u16::from(g1) * inv + u16::from(g2) * k) / 100) as u8,
                ((u16::from(b1) * inv + u16::from(b2) * k) / 100) as u8,
            )
        }
        _ => a,
    }
}

/// Softly dim the entire background behind a floating glass modal without altering
/// any character glyphs (pure lighting pass; skipped in `NO_COLOR`).
pub(crate) fn paint_modal_backdrop(f: &mut Frame, screen: Rect, pal: Palette) {
    use ratatui::style::Color;
    if pal.shadow == Color::Reset || screen.is_empty() {
        return;
    }
    let buf = f.buffer_mut();
    for y in screen.top()..screen.bottom() {
        for x in screen.left()..screen.right() {
            let cell = &mut buf[(x, y)];
            if cell.fg != Color::Reset {
                cell.fg = fast_mix_rgb(cell.fg, pal.shadow, 46);
            }
            if cell.bg != Color::Reset {
                cell.bg = fast_mix_rgb(cell.bg, pal.shadow, 40);
            }
        }
    }
}

/// Paint a crisp 2-col right / 1-row bottom soft drop shadow behind a floating modal
/// or popover without overwriting underlying character glyphs.
pub(crate) fn paint_glass_shadow(f: &mut Frame, bounds: Rect, rect: Rect, pal: Palette) {
    use ratatui::style::Color;
    if pal.shadow == Color::Reset || rect.is_empty() || bounds.is_empty() {
        return;
    }
    let buf = f.buffer_mut();
    let shade = |cell: &mut ratatui::buffer::Cell| {
        if cell.fg != Color::Reset {
            cell.fg = fast_mix_rgb(cell.fg, pal.shadow, 72);
        }
        if cell.bg != Color::Reset {
            cell.bg = fast_mix_rgb(cell.bg, pal.shadow, 78);
        } else {
            cell.bg = pal.shadow;
        }
    };
    // Right edge shadow (2 columns wide, shifted down by 1 row)
    for dx in 0..2u16 {
        let sx = rect.right().saturating_add(dx);
        if sx >= bounds.right() {
            break;
        }
        for y in rect.top().saturating_add(1)..rect.bottom().saturating_add(1).min(bounds.bottom())
        {
            shade(&mut buf[(sx, y)]);
        }
    }
    // Bottom edge shadow (1 row tall, shifted right by 2 columns)
    let sy = rect.bottom();
    if sy < bounds.bottom() {
        for x in rect.left().saturating_add(2)..rect.right().min(bounds.right()) {
            shade(&mut buf[(x, sy)]);
        }
    }
}

/// Subtle specular top-rim highlight & 280ms crystal sheen sweep when a modal opens.
pub(crate) fn paint_modal_glass_sheen(
    f: &mut Frame,
    rect: Rect,
    opened_at: Option<std::time::Instant>,
    pal: Palette,
    motion: bool,
) {
    use ratatui::style::Color;
    if pal.shadow == Color::Reset || rect.width < 6 || rect.height < 3 {
        return;
    }
    let Some(t0) = opened_at else {
        return;
    };
    if !motion {
        return;
    }
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    if ms >= 300.0 {
        return;
    }
    let p = ms / 300.0;
    let fade = (1.0 - p).powf(0.8);
    let head = p * (rect.width as f32 + 12.0) - 4.0;
    let spark = brighten_rgb(pal.accent, 0.72);
    let buf = f.buffer_mut();
    let y = rect.top();
    for dx in 0..rect.width {
        let dist = (dx as f32 - head).abs();
        if dist < 9.0 {
            let g = (-(dist * dist) / (2.0 * 3.5 * 3.5)).exp() * fade;
            let cell = &mut buf[(rect.left() + dx, y)];
            if cell.fg != Color::Reset {
                cell.fg = lerp_rgb(cell.fg, spark, g * 0.9);
            }
        }
    }
}

/// Prepare a floating glass modal frame: soft drop shadow + clear + elevated surface fill.
pub(crate) fn prepare_glass_modal(f: &mut Frame, bounds: Rect, rect: Rect, pal: Palette) {
    paint_glass_shadow(f, bounds, rect, pal);
    f.render_widget(Clear, rect);
    let bg = pal.modal_bg();
    if bg != ratatui::style::Color::Reset {
        f.render_widget(Block::default().style(Style::default().bg(bg)), rect);
    }
}

pub(crate) fn render_modal(
    f: &mut Frame,
    area: Rect,
    modal: &mut ActiveModal,
    state: &mut AppState,
) {
    let pal = state.palette();
    match modal {
        ActiveModal::ModelPicker { .. } | ActiveModal::SessionPicker { .. } => {
            render_picker_modal(f, area, modal, state);
        }
        ActiveModal::ScopePicker { scopes, selected } => {
            render_scope_modal(f, area, scopes, *selected, state);
        }
        ActiveModal::SentinelDrawer { cases, selected } => {
            render_sentinel_drawer(f, area, cases, *selected, pal);
        }
        ActiveModal::AskUser {
            question,
            options,
            multi_select,
            cursor,
            checked,
            custom_input,
            ..
        } => {
            render_ask_user_modal(
                f,
                area,
                AskUserModalView {
                    question,
                    options,
                    multi_select: *multi_select,
                    cursor: *cursor,
                    checked,
                    custom_input,
                },
                pal,
            );
        }
        ActiveModal::Sites {
            snapshot,
            selected,
            logs_preview,
            logs_scroll,
        } => {
            render_sites_modal(
                f,
                area,
                snapshot,
                *selected,
                logs_preview.as_ref(),
                logs_scroll,
                pal,
            );
        }
        ActiveModal::BackgroundTasks {
            tasks,
            selected,
            output_preview,
            output_scroll,
        } => {
            render_bg_tasks_modal(
                f,
                area,
                BgTasksModalView {
                    tasks,
                    selected: *selected,
                    output_preview: output_preview.as_ref(),
                    output_scroll,
                    confirm_kill_id: state.bg_confirm_kill.as_deref(),
                },
                pal,
            );
        }
        ActiveModal::Subagents {
            items,
            selected,
            scope_all,
            detail,
            tab,
            scroll,
            input_mode,
            input_buf,
        } => {
            render_subagents_modal(
                f,
                area,
                SubagentsModalView {
                    items,
                    selected: *selected,
                    scope_all: *scope_all,
                    detail: detail.as_deref(),
                    tab: *tab,
                    scroll,
                    input_mode,
                    input_buf,
                },
                pal,
            );
        }
        ActiveModal::Update(upd) => {
            render_update_modal(f, area, upd, state.spinner_tick, pal);
        }
        ActiveModal::Artifacts(art) => {
            render_artifacts_modal(f, area, art, state, pal);
        }
        ActiveModal::CommandPalette(pm) => {
            render_command_palette_modal(f, area, pm, state, pal);
        }
        ActiveModal::ThemePicker { selected, .. } => {
            render_theme_picker_modal(f, area, *selected, state.theme, state, pal);
        }
    }
}

pub(crate) fn render_picker_modal(
    f: &mut Frame,
    area: Rect,
    modal: &ActiveModal,
    state: &AppState,
) {
    let pal = state.palette();
    let session_title = format!(
        " {} · type to find: {} · Tab swap · Enter ",
        if state.workspace.archived {
            "Reopen"
        } else {
            "Sessions"
        },
        sanitize_single_line(&state.workspace.query)
    );
    let (title, items): (&str, Vec<ListItem>) = match modal {
        ActiveModal::ModelPicker { models, selected } => {
            let max_visible = 15usize;
            let start = selected
                .saturating_sub(max_visible.saturating_sub(1))
                .min(models.len().saturating_sub(max_visible));
            let list = models
                .iter()
                .enumerate()
                .skip(start)
                .take(max_visible)
                .map(|(i, m)| {
                    let is_sel = i == *selected;
                    let is_active = m.id == state.active_model;
                    let loaded = if m.loaded { " ● loaded" } else { "" };
                    let active_tag = if is_active { " (active)" } else { "" };
                    let ctx = m
                        .max_model_len
                        .map(|c| format!(" · {}K", c / 1024))
                        .unwrap_or_default();
                    let style = if is_sel {
                        Style::default()
                            .fg(pal.accent_fg)
                            .bg(pal.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(pal.text)
                    };
                    ListItem::from(Line::from(Span::styled(
                        format!("  {}{}{}{}", m.id, ctx, loaded, active_tag),
                        style,
                    )))
                })
                .collect();
            (" Select Model (↑/↓ Enter · Esc close) ", list)
        }
        ActiveModal::SessionPicker { sessions, selected } => {
            let max_visible = 15usize;
            let start = selected
                .saturating_sub(max_visible.saturating_sub(1))
                .min(sessions.len().saturating_sub(max_visible));
            let row_w = centered_modal_rect(area, 72, 42, 96, 3, 3, 3)
                .map_or(40, |r| r.width.saturating_sub(2) as usize);
            let now = chrono::Utc::now();
            let list = sessions
                .iter()
                .enumerate()
                .skip(start)
                .take(max_visible)
                .map(|(i, s)| {
                    let is_current = state.session_id.as_deref() == Some(s.id.as_str());
                    session_row(s, i == *selected, is_current, row_w, now, pal)
                })
                .collect();
            (session_title.as_str(), list)
        }
        _ => return,
    };

    let desired_h = (items.len().min(u16::MAX as usize - 2) as u16).saturating_add(2);
    let (pct_w, max_w) = if matches!(modal, ActiveModal::SessionPicker { .. }) {
        (72, 96)
    } else {
        (60, 72)
    };
    let Some(rect) = centered_modal_rect(area, pct_w, 42, max_w, desired_h, 4, 18) else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(pal.modal_bg()));
    f.render_widget(List::new(items).block(block), rect);
    paint_modal_glass_sheen(f, rect, state.modal_opened_at, pal, state.motion_enabled);
}

pub(crate) fn render_scope_modal(
    f: &mut Frame,
    area: Rect,
    scopes: &[ScopeDefinition],
    selected: usize,
    state: &AppState,
) {
    let pal = state.palette();
    let desired_h = (scopes.len().min(u16::MAX as usize - 10) as u16).saturating_add(10);
    let Some(rect) = centered_modal_rect(area, 72, 46, 84, desired_h, 11, 22) else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let block = Block::default()
        .title(Span::styled(
            " Switch Compartment Scope · Ctrl+G (↑/↓ Enter · Esc close) ",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(pal.modal_bg()));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    paint_modal_glass_sheen(f, rect, state.modal_opened_at, pal, state.motion_enabled);

    let list_h = (scopes.len() as u16).min(inner.height.saturating_sub(5).max(1));
    let chunks = Layout::vertical([
        Constraint::Length(list_h),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(inner);

    let active_name = state
        .active_scope
        .as_ref()
        .map(|s| s.name.as_str())
        .unwrap_or("default");

    let max_visible = (chunks[0].height as usize).max(1);
    let start = selected
        .saturating_sub(max_visible.saturating_sub(1))
        .min(scopes.len().saturating_sub(max_visible));
    let items: Vec<ListItem> = scopes
        .iter()
        .enumerate()
        .skip(start)
        .take(max_visible)
        .map(|(i, s)| {
            let is_sel = i == selected;
            let is_cur = s.name.eq_ignore_ascii_case(active_name);
            let lock = if s.no_rsi_export {
                " 🔒 No-Export"
            } else {
                ""
            };
            let cur_tag = if is_cur { " (active)" } else { "" };
            let style = if is_sel {
                Style::default()
                    .fg(pal.accent_fg)
                    .bg(scope_accent_color(Some(s), pal))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.text)
            };
            ListItem::from(Line::from(Span::styled(
                format!("  {:<12}{}{}", s.label, lock, cur_tag),
                style,
            )))
        })
        .collect();
    f.render_widget(List::new(items), chunks[0]);

    // Divider
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(pal.hairline),
        )),
        chunks[1],
    );

    // Rule Zero compartment details for selected scope
    if let Some(sc) = scopes.get(selected) {
        let roots = if sc.allowed_roots.is_empty() {
            "(none — home FS reads restricted)".to_string()
        } else {
            sc.allowed_roots.join(", ")
        };
        let rsi_str = if sc.no_rsi_export {
            "Locked (No-Export — zero training writes)"
        } else {
            "Enabled"
        };
        let mut detail = vec![
            Line::from(Span::styled(
                format!(" {}", sc.description),
                Style::default().fg(pal.text),
            )),
            Line::from(vec![
                Span::styled(" Bank: ", Style::default().fg(pal.dim)),
                Span::styled(sc.hindsight_bank.clone(), Style::default().fg(pal.accent)),
            ]),
            Line::from(vec![
                Span::styled(" Roots: ", Style::default().fg(pal.dim)),
                Span::styled(roots, Style::default().fg(pal.muted)),
            ]),
            Line::from(vec![
                Span::styled(" RSI Export: ", Style::default().fg(pal.dim)),
                Span::styled(
                    rsi_str,
                    Style::default().fg(if sc.no_rsi_export { pal.warn } else { pal.ok }),
                ),
            ]),
        ];
        if let Some(reason) = &sc.locked_reason {
            detail.push(Line::from(Span::styled(
                format!(" 🔒 {reason}"),
                Style::default().fg(pal.warn),
            )));
        }
        f.render_widget(Paragraph::new(detail).wrap(Wrap { trim: false }), chunks[2]);
    }
}

pub(crate) fn render_sentinel_drawer(
    f: &mut Frame,
    area: Rect,
    cases: &[SentinelCase],
    selected: usize,
    pal: Palette,
) {
    let Some(rect) = centered_modal_rect(area, 78, 48, 96, pct_of_dim(area.height, 78), 12, 28)
    else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let title = format!(
        " Sentinel Pulse · {} open (↑/↓ select · a Approve & Apply · d Dismiss · Esc close) ",
        cases.len()
    );
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if cases.is_empty() { pal.ok } else { pal.warn }))
        .style(Style::default().bg(pal.modal_bg()));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let rows = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);

    if cases.is_empty() {
        let quiet = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  ● All quiet — no open sentinel cases.",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Background sentinels stay silent until a failure is reproduced with proof.",
                Style::default().fg(pal.muted),
            )),
        ];
        f.render_widget(Paragraph::new(quiet).wrap(Wrap { trim: false }), rows[0]);
    } else {
        let list_h = (cases.len() as u16).clamp(1, 5).min(rows[0].height / 2 + 1);
        let body = Layout::vertical([
            Constraint::Length(list_h),
            Constraint::Length(1),
            Constraint::Min(2),
        ])
        .split(rows[0]);

        let max_visible = (body[0].height as usize).max(1);
        let start = selected
            .saturating_sub(max_visible.saturating_sub(1))
            .min(cases.len().saturating_sub(max_visible));
        let list_items: Vec<ListItem> = cases
            .iter()
            .enumerate()
            .skip(start)
            .take(max_visible)
            .map(|(i, c)| {
                let is_sel = i == selected;
                let style = if is_sel {
                    Style::default()
                        .fg(pal.accent_fg)
                        .bg(pal.warn)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(pal.text)
                };
                ListItem::from(Line::from(Span::styled(
                    format!("  [{}] {} ({})", c.source, c.title, c.severity),
                    style,
                )))
            })
            .collect();
        f.render_widget(List::new(list_items), body[0]);

        f.render_widget(
            Paragraph::new(Span::styled(
                "─".repeat(body[1].width as usize),
                Style::default().fg(pal.hairline),
            )),
            body[1],
        );

        if let Some(c) = cases.get(selected) {
            let mut detail: Vec<Line<'static>> = vec![
                Line::from(vec![
                    Span::styled(" Title: ", Style::default().fg(pal.dim)),
                    Span::styled(
                        c.title.clone(),
                        Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  ·  Domain: ", Style::default().fg(pal.dim)),
                    Span::styled(c.source.clone(), Style::default().fg(pal.warn)),
                ]),
                Line::from(vec![
                    Span::styled(" Proof: ", Style::default().fg(pal.dim)),
                    Span::styled(
                        if c.proof.trim().is_empty() {
                            "No proof text attached".to_string()
                        } else {
                            format!("✓ {}", c.proof)
                        },
                        Style::default().fg(pal.ok),
                    ),
                ]),
            ];
            if !c.summary.trim().is_empty() {
                detail.push(Line::from(Span::styled(
                    format!(" {}", c.summary),
                    Style::default().fg(pal.muted),
                )));
            }
            if let Some(repo) = c.repo_path.as_deref().filter(|s| !s.trim().is_empty()) {
                detail.push(Line::from(vec![
                    Span::styled(" Repo:  ", Style::default().fg(pal.dim)),
                    Span::styled(repo.to_string(), Style::default().fg(pal.muted)),
                ]));
            }
            if let Some(diff) = c.diff.as_deref().filter(|s| !s.trim().is_empty()) {
                detail.push(Line::from(Span::styled(
                    " Diff preview:",
                    Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
                )));
                for dline in diff.lines().take(8) {
                    let st = if dline.starts_with('+') && !dline.starts_with("+++") {
                        Style::default().fg(pal.ok)
                    } else if dline.starts_with('-') && !dline.starts_with("---") {
                        Style::default().fg(pal.err)
                    } else if dline.starts_with("@@") {
                        Style::default().fg(pal.tir)
                    } else {
                        Style::default().fg(pal.muted)
                    };
                    detail.push(Line::from(Span::styled(format!("  {dline}"), st)));
                }
            }
            f.render_widget(Paragraph::new(detail).wrap(Wrap { trim: false }), body[2]);
        }
    }

    // Divider + honest safety footer
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(rows[1].width as usize),
            Style::default().fg(pal.hairline),
        )),
        rows[1],
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" 🔒 ", Style::default().fg(pal.warn)),
            Span::styled(
                SENTINEL_SAFETY_FOOTER,
                Style::default()
                    .fg(pal.muted)
                    .add_modifier(Modifier::ITALIC),
            ),
        ])),
        rows[2],
    );
}

pub(crate) fn render_approval_modal(
    f: &mut Frame,
    area: Rect,
    p: &PendingApproval,
    queue_len: usize,
    armed: bool,
    auto_confirm: bool,
    pal: Palette,
) {
    let summary: Vec<String> = p.summary.lines().map(sanitize_terminal_text).collect();
    // Rows at the narrowest width, plus the border, the risk, the keys and two empty lines.
    let rows = |line: &String| line.chars().count().div_ceil(40).max(1);
    let desired_h = (summary.iter().map(rows).sum::<usize>() + 6).clamp(12, 24) as u16;
    let Some(rect) = centered_modal_rect(area, 66, 44, 84, desired_h, 6, 24) else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let is_delete = p.delete.is_some();
    let title = match (is_delete, queue_len > 1) {
        (true, _) => " Your OK is needed ".to_string(),
        (false, true) => format!(" ⚠ Approval Required (1 of {queue_len} queued) "),
        (false, false) => " ⚠ Approval Required ".to_string(),
    };
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.warn))
        .style(Style::default().bg(pal.modal_bg()));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let risk_str = format!("{:?}", p.risk);
    let action_line = if !armed {
        Line::from(Span::styled(
            "Reviewing action… (keys arming)",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))
    } else if is_delete {
        let bold = |color| Style::default().fg(color).add_modifier(Modifier::BOLD);
        Line::from(vec![
            Span::styled("[y] Delete", bold(pal.err)),
            Span::raw("   "),
            Span::styled("[n/Esc] Keep", bold(pal.ok)),
        ])
    } else if auto_confirm {
        Line::from(vec![
            Span::styled(
                "Confirm YOLO? Press [a] again for Approve + Auto-Exec",
                Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled("[y] Once", Style::default().fg(pal.ok)),
            Span::raw("   "),
            Span::styled("[n/Esc] Deny", Style::default().fg(pal.err)),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                "[y] Approve",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                "[a×2] Approve + Auto",
                Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                "[n/Esc] Deny",
                Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
            ),
        ])
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled("Risk: ", Style::default().fg(pal.dim)),
            Span::styled(
                risk_str,
                Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
            ),
            Span::styled("   Kind: ", Style::default().fg(pal.dim)),
            Span::styled(p.request.kind_name(), Style::default().fg(pal.text)),
        ]),
        Line::from(""),
    ];
    if is_delete {
        lines.clear();
    }
    let text = Style::default().fg(pal.text);
    lines.extend(
        summary
            .into_iter()
            .map(|l| Line::from(Span::styled(l, text))),
    );
    // The keys stay in sight however long the text is.
    let [body, _, keys] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
    f.render_widget(Paragraph::new(action_line), keys);
}

/// State bundle for [`render_ask_user_modal`].
pub(crate) struct AskUserModalView<'a> {
    pub(crate) question: &'a str,
    pub(crate) options: &'a [String],
    pub(crate) multi_select: bool,
    pub(crate) cursor: usize,
    pub(crate) checked: &'a [bool],
    pub(crate) custom_input: &'a str,
}

pub(crate) fn render_ask_user_modal(
    f: &mut Frame,
    area: Rect,
    view: AskUserModalView<'_>,
    pal: Palette,
) {
    let AskUserModalView {
        question,
        options,
        multi_select,
        cursor,
        checked,
        custom_input,
    } = view;
    let desired_h = (options.len().min(u16::MAX as usize - 10) as u16).saturating_add(10);
    let Some(rect) = centered_modal_rect(area, 72, 46, 86, desired_h, 10, 24) else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let title = if multi_select {
        " ❓ Question (↑/↓ select · Space toggle · Enter submit · Esc dismiss) "
    } else {
        " ❓ Question (↑/↓ select · Enter submit · type custom · Esc dismiss) "
    };
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(pal.modal_bg()));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let mut lines: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            format!(" {question}"),
            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    for (idx, opt) in options.iter().enumerate() {
        let is_cur = idx == cursor;
        let is_checked = checked.get(idx).copied().unwrap_or(false);
        let marker = if multi_select {
            if is_checked {
                "[✓]"
            } else {
                "[ ]"
            }
        } else if is_cur {
            "●"
        } else {
            "○"
        };
        let pointer = if is_cur { "▸ " } else { "  " };
        let style = if is_cur {
            Style::default()
                .fg(pal.accent_fg)
                .bg(pal.accent)
                .add_modifier(Modifier::BOLD)
        } else if is_checked {
            Style::default().fg(pal.ok).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pal.text)
        };
        lines.push(Line::from(Span::styled(
            format!(" {pointer}{marker} {opt}"),
            style,
        )));
    }

    if !options.is_empty() {
        lines.push(Line::from(""));
    }

    let on_custom = cursor >= options.len() || options.is_empty();
    let custom_pointer = if on_custom { "▸ " } else { "  " };
    let mut custom_spans = vec![Span::styled(
        format!(" {custom_pointer}Custom: "),
        Style::default()
            .fg(if on_custom { pal.accent } else { pal.dim })
            .add_modifier(if on_custom {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
    )];
    if custom_input.is_empty() {
        custom_spans.push(Span::styled(
            if on_custom {
                "type answer…".to_string()
            } else {
                "(optional — start typing or press Tab)".to_string()
            },
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ));
    } else {
        custom_spans.push(Span::styled(
            custom_input.to_string(),
            Style::default().fg(pal.text),
        ));
    }
    if on_custom {
        custom_spans.push(Span::styled("▍", Style::default().fg(pal.accent)));
    }
    lines.push(Line::from(custom_spans));

    lines.push(Line::from(""));
    let footer = if multi_select {
        " [↑/↓] move  ·  [Space] toggle  ·  [Enter] submit  ·  [Esc] dismiss"
    } else {
        " [↑/↓] move  ·  [Tab] custom  ·  [Enter] submit  ·  [Esc] dismiss"
    };
    lines.push(Line::from(Span::styled(
        footer,
        Style::default().fg(pal.dim),
    )));

    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// How long ago an RFC 3339 timestamp was, in the shortest readable unit.
/// Returns an empty string when the timestamp does not parse.
pub(crate) fn relative_age(stamp: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(stamp) else {
        return String::new();
    };
    let secs = (now - then.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    match secs {
        0..=59 => "now".to_string(),
        60..=3_599 => format!("{}m ago", secs / 60),
        3_600..=86_399 => format!("{}h ago", secs / 3_600),
        86_400..=2_591_999 => format!("{}d ago", secs / 86_400),
        _ => then.format("%Y-%m-%d").to_string(),
    }
}

/// One session picker row: marker, title, then age, size and id on the right.
/// The title is cut to fit so the right-hand facts always stay visible.
fn session_row(
    s: &modesty_core::SessionSummary,
    is_selected: bool,
    is_current: bool,
    width: usize,
    now: chrono::DateTime<chrono::Utc>,
    pal: Palette,
) -> ListItem<'static> {
    let title = if s.title.trim().is_empty() {
        "New session".to_string()
    } else {
        sanitize_single_line(s.title.trim())
    };
    let age = relative_age(&s.updated_at, now);
    let count = match s.message_count {
        1 => "1 msg".to_string(),
        n => format!("{n} msgs"),
    };
    let mut facts = String::new();
    for part in [age.as_str(), count.as_str(), &short_id(&s.id)] {
        if part.is_empty() {
            continue;
        }
        if !facts.is_empty() {
            facts.push_str(" · ");
        }
        facts.push_str(part);
    }
    let marker = if is_current { " ● " } else { "   " };
    let facts_w = display_width(&facts);
    // Narrow modal: the title matters more than the facts.
    let show_facts = width >= facts_w + 20;
    let title_room = if show_facts {
        width.saturating_sub(facts_w + 6)
    } else {
        width.saturating_sub(4)
    };
    let title = truncate_to_width(&title, title_room);
    let gap = if show_facts {
        width.saturating_sub(3 + display_width(&title) + facts_w + 1)
    } else {
        0
    };
    let (row, title_st, facts_st, marker_st) = if is_selected {
        let st = Style::default().fg(pal.accent_fg).bg(pal.accent);
        (st, st.add_modifier(Modifier::BOLD), st, st)
    } else {
        (
            Style::default(),
            Style::default().fg(pal.text),
            Style::default().fg(pal.dim),
            Style::default().fg(pal.ok),
        )
    };
    let mut spans = vec![
        Span::styled(marker, marker_st),
        Span::styled(title, title_st),
    ];
    if show_facts {
        spans.push(Span::styled(" ".repeat(gap), row));
        spans.push(Span::styled(format!("{facts} "), facts_st));
    }
    ListItem::from(Line::from(spans)).style(row)
}
