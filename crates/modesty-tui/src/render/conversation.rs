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
    let art_tier = if inner.width >= 38 && inner.height >= 22 {
        Some(MouseArtSize::Standard)
    } else if inner.width >= 26 && inner.height >= 10 {
        Some(MouseArtSize::Compact)
    } else {
        None
    };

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
                Span::styled(
                    "  M O D E S T Y",
                    Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                ),
            ]));
        }

        let remaining = inner.height.saturating_sub(content.len() as u16);

        // Crisp spaced-capital wordmark with subtle warm highlight sweep.
        if art_tier.is_some() && remaining >= 1 {
            if remaining >= 5 {
                content.push(Line::from(""));
            }
            let word = "M O D E S T Y";
            let chars: Vec<char> = word.chars().collect();
            let wave_pos = if state.motion_enabled {
                (anim * 4.4) % (chars.len() as f32 + 14.0) - 7.0
            } else {
                -10.0
            };
            let word_spans: Vec<Span<'static>> = chars
                .into_iter()
                .enumerate()
                .map(|(i, ch)| {
                    if state.no_color {
                        Span::styled(
                            ch.to_string(),
                            Style::default().add_modifier(Modifier::BOLD),
                        )
                    } else {
                        let dist = ((i as f32) - wave_pos).abs();
                        let gleam = (-((dist * dist) / 5.5)).exp();
                        let fg = brighten_rgb(pal.text, gleam * 0.42);
                        Span::styled(
                            ch.to_string(),
                            Style::default().fg(fg).add_modifier(Modifier::BOLD),
                        )
                    }
                })
                .collect();
            content.push(Line::from(word_spans));
        }

        let rem_after_wm = inner.height.saturating_sub(content.len() as u16);

        // Pure-ASCII architectural horizon rule with LED teal center diamond.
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
        state.selection = None;
        return;
    }

    // Persistent emblem band: once a thread exists, the crowned mouse stays
    // anchored above the transcript at the same tier the welcome screen used,
    // so the mascot never vanishes mid-sentence. Panes below the compact
    // floor run full-bleed (same fallback as the welcome badge).
    let msg_area = match art_tier {
        Some(tier) => {
            let band = render_geometric_mouse_lines(tier, breathe, state.no_color);
            let band_h = band.len() as u16;
            f.render_widget(
                Paragraph::new(band).alignment(Alignment::Center),
                Rect::new(inner.x, inner.y, inner.width, band_h),
            );
            Rect::new(
                inner.x,
                inner.y + band_h,
                inner.width,
                inner.height - band_h,
            )
        }
        None => inner,
    };

    // Record the transcript pane first: line building fits to its width, and the event
    // loop uses it for mouse text selection.
    state.transcript_area = Some(msg_area);
    let lines = build_conversation_lines(state);
    let inner_width = msg_area.width.max(1) as usize;
    let inner_height = msg_area.height.max(1) as usize;
    let row_counts: Vec<usize> = lines
        .iter()
        .map(|l| wrapped_line_rows(l, inner_width))
        .collect();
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
