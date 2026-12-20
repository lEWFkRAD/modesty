use crate::*;
use ratatui::{
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

/// Computes visual rows occupied by `line` when word-wrapped to `width`.
/// Delegates to the single shared wrap implementation in selection.rs so the
/// renderer's row accounting and the selection painter can never diverge.
pub(crate) fn wrapped_line_rows(line: &Line<'_>, width: usize) -> usize {
    crate::selection::visual_rows_of_line(line, width).len()
}

pub(crate) fn render_conversation(f: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = state.palette();
    let pad_x: u16 = if area.width >= 20 {
        2
    } else if area.width >= 3 {
        1
    } else {
        0
    };
    let pad_top: u16 = if area.height >= 8 { 1 } else { 0 };
    let inner = Rect::new(
        area.x.saturating_add(pad_x),
        area.y.saturating_add(pad_top),
        area.width.saturating_sub(pad_x * 2).max(1),
        area.height.saturating_sub(pad_top).max(1),
    );

    // Brand emblem tier + breathing phase, shared by the welcome splash and
    // the persistent conversation emblem band below.
    let anim = state.anim_secs();
    let breathe = if state.motion_enabled {
        ((anim * 1.9).sin() + 1.0) * 0.5
    } else {
        0.5
    };
    let art_tier = if inner.width >= 44 && inner.height >= 22 {
        Some(MouseArtSize::Standard)
    } else if inner.width >= 26 && inner.height >= 10 {
        Some(MouseArtSize::Compact)
    } else {
        None
    };

    // Header lines (mouse + MODESTY nameplate) scroll with the transcript: they
    // are prepended to the line list below, so the pane itself stays full
    // height and the pane's width is used for selection mapping.
    let header_lines = art_tier.map(|tier| {
        let mut h = modesty_header_lines(tier, breathe, state.no_color);
        h.push(Line::from(""));
        h
    });
    if state.messages.is_empty() {
        let mut content: Vec<Line<'static>> = Vec::new();
        if let Some(tier) = art_tier {
            content.extend(render_geometric_mouse_lines(tier, breathe, state.no_color));
        } else {
            let s_crown = if state.no_color {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(brighten_rgb(BRAND_CORAL, breathe * 0.14))
                    .add_modifier(Modifier::BOLD)
            };
            let s_face = if state.no_color {
                Style::default()
            } else {
                Style::default().fg(BRAND_OFF_WHITE)
            };
            let s_eye = if state.no_color {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(brighten_rgb(BRAND_TEAL, breathe * 0.22))
                    .add_modifier(Modifier::BOLD)
            };
            content.push(Line::from(vec![
                Span::styled("/\\ ", s_crown),
                Span::styled("(", s_face),
                Span::styled("o", s_eye),
                Span::styled(".", s_face),
                Span::styled("o", s_eye),
                Span::styled(")", s_face),
            ]));
        }

        // Pure-ASCII architectural horizon rule with LED teal center diamond.
        let rem_after_wm = inner.height.saturating_sub(content.len() as u16);
        if rem_after_wm >= 3 && inner.width >= 28 {
            let coral_rule = if state.no_color {
                Style::default()
            } else {
                Style::default().fg(brighten_rgb(BRAND_CORAL, breathe * 0.10))
            };
            let dim_rule = Style::default().fg(pal.dim);
            let teal_gem = if state.no_color {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(brighten_rgb(BRAND_TEAL, breathe * 0.22))
                    .add_modifier(Modifier::BOLD)
            };
            content.push(Line::from(vec![
                Span::styled("----- ", dim_rule),
                Span::styled(". ", coral_rule),
                Span::styled("--- ", dim_rule),
                Span::styled("<>", teal_gem),
                Span::styled(" --- ", dim_rule),
                Span::styled(".", coral_rule),
                Span::styled(" -----", dim_rule),
            ]));
        }

        let rem_after_rule = inner.height.saturating_sub(content.len() as u16);

        if rem_after_rule >= 4 {
            content.push(Line::from(""));
        }

        if inner.height.saturating_sub(content.len() as u16) >= 1 {
            content.push(Line::from(Span::styled(
                format!(
                    "{}  ·  think:{}  ·  {}",
                    state.active_model,
                    state.thinking_level,
                    state.theme.as_str()
                ),
                Style::default().fg(pal.dim),
            )));
        }

        let rem_after_meta = inner.height.saturating_sub(content.len() as u16);

        if rem_after_meta >= 3 {
            content.push(Line::from(""));
            content.push(Line::from(Span::styled(
                "say anything, or type /",
                Style::default()
                    .fg(pal.muted)
                    .add_modifier(Modifier::ITALIC),
            )));
        }

        if inner.height.saturating_sub(content.len() as u16) >= 2 {
            content.push(Line::from(""));
        }

        if inner.height.saturating_sub(content.len() as u16) >= 1 {
            if inner.width >= 54 {
                content.push(Line::from(vec![
                    Span::styled("ctrl+m", Style::default().fg(pal.muted)),
                    Span::styled(" model  ·  ", Style::default().fg(pal.dim)),
                    Span::styled("ctrl+t", Style::default().fg(pal.muted)),
                    Span::styled(" think  ·  ", Style::default().fg(pal.dim)),
                    Span::styled("ctrl+b", Style::default().fg(pal.muted)),
                    Span::styled(" rail  ·  ", Style::default().fg(pal.dim)),
                    Span::styled("tab", Style::default().fg(pal.muted)),
                    Span::styled(" trace", Style::default().fg(pal.dim)),
                ]));
            } else {
                content.push(Line::from(vec![
                    Span::styled("ctrl+m", Style::default().fg(pal.muted)),
                    Span::styled(" model · ", Style::default().fg(pal.dim)),
                    Span::styled("ctrl+t", Style::default().fg(pal.muted)),
                    Span::styled(" think", Style::default().fg(pal.dim)),
                ]));
            }
        }

        let top_pad = inner.height.saturating_sub(content.len() as u16) / 2;
        let mut welcome = vec![Line::from(""); top_pad as usize];
        welcome.extend(content);

        let p = Paragraph::new(welcome).alignment(Alignment::Center);
        f.render_widget(p, inner);
        state.max_scroll = 0;
        state.scroll = 0;
        state.transcript_area = None;
        state.transcript_header_rows = 0;
        state.transcript_header_lines = Vec::new();
        state.selection = None;
        return;
    }

    // Transcript header: mouse + MODESTY nameplate, scrolled with the
    // transcript. Full-height pane; the header is prepended to the line
    // list below, so long threads scroll it away instead of pinning it.
    let mut lines = build_conversation_lines(state);
    let header_line_count = header_lines.as_ref().map_or(0, Vec::len);
    if let Some(header) = header_lines {
        // Snapshot the plain text before the lines move into the merged
        // transcript, so selection can walk the header too.
        state.transcript_header_lines = header
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let mut merged = header;
        merged.append(&mut lines);
        lines = merged;
    } else {
        state.transcript_header_lines = Vec::new();
    }
    let msg_area = inner;
    state.transcript_area = Some(msg_area);
    let inner_width = msg_area.width.max(1) as usize;
    let inner_height = msg_area.height.max(1) as usize;
    let row_counts: Vec<usize> = lines
        .iter()
        .map(|l| wrapped_line_rows(l, inner_width))
        .collect();
    // Selection counts rows from `build_conversation_lines` only; the header
    // sits in front of those lines, so its wrapped height is the offset.
    state.transcript_header_rows = row_counts[..header_line_count].iter().sum();
    let visual_rows: usize = row_counts.iter().sum();
    let max_scroll = visual_rows.saturating_sub(inner_height);
    state.max_scroll = max_scroll;
    if state.scroll > max_scroll {
        state.scroll = max_scroll;
    }
    let top_visual_row = max_scroll.saturating_sub(state.scroll);

    // Slice to the visible viewport before constructing Paragraph — eliminates the u16::MAX (65,535-row) ceiling
    // and keeps long conversation layout O(viewport).
    let mut prefix_rows = 0usize;
    let mut first_idx = 0usize;
    for (i, &rc) in row_counts.iter().enumerate() {
        if prefix_rows + rc > top_visual_row {
            first_idx = i;
            break;
        }
        prefix_rows += rc;
        first_idx = i + 1;
    }
    let sub_offset = top_visual_row.saturating_sub(prefix_rows);
    let needed_rows = sub_offset.saturating_add(inner_height).saturating_add(2);
    let mut accum = 0usize;
    let mut end_idx = first_idx;
    while end_idx < lines.len() && accum < needed_rows {
        accum += row_counts[end_idx];
        end_idx += 1;
    }
    let visible_lines: Vec<Line<'static>> = if first_idx < end_idx {
        lines[first_idx..end_idx].to_vec()
    } else {
        Vec::new()
    };

    let para = Paragraph::new(visible_lines)
        .wrap(Wrap { trim: false })
        .scroll((sub_offset.min(u16::MAX as usize) as u16, 0));
    f.render_widget(para, msg_area);

    // Paint the active drag-selection highlight over the painted cells.
    if let Some(sel) = state.selection {
        if !sel.is_empty() {
            let sel_style = selection_style(&state.palette());
            paint_selection_highlight(
                f,
                msg_area,
                &lines,
                &row_counts,
                top_visual_row,
                &sel,
                sel_style,
            );
        }
    }
}
