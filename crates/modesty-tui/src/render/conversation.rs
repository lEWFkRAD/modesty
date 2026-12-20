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

    // Set transcript_area before building conversation lines so inline artifacts
    // (tables, diagrams, native Sixel/Kitty and half-block pixel renders) fit the live pane width.
    let msg_area = inner;
    state.transcript_area = Some(msg_area);
    let built = crate::markdown::build_conversation_lines_full(state);
    let mut lines = built.lines;
    let mut slots = built.slots;
    let mut hits = built.hits;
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
        for slot in &mut slots {
            slot.start_line_idx += header_line_count;
        }
        for hit in &mut hits {
            hit.line_idx += header_line_count;
        }
    } else {
        state.transcript_header_lines = Vec::new();
    }
    // In-transcript search highlighting & match row tracking (`Ctrl+R` / `/find`)
    let inner_width = msg_area.width.max(1) as usize;
    let inner_height = msg_area.height.max(1) as usize;
    let row_counts: Vec<usize> = lines
        .iter()
        .map(|l| wrapped_line_rows(l, inner_width))
        .collect();
    if state.search.active && !state.search.query.trim().is_empty() {
        let q = state.search.query.clone();
        let mut match_rows = Vec::new();
        let mut cur_vis_row = 0usize;
        for (li, line) in lines.iter().enumerate() {
            let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            if crate::artifacts::find_ascii_ci(&plain, q.trim().to_ascii_lowercase().as_bytes(), 0)
                .is_some()
            {
                match_rows.push(cur_vis_row);
            }
            cur_vis_row += row_counts[li];
        }
        state.search.match_rows = match_rows;
        if !state.search.match_rows.is_empty() {
            state.search.current_match = state
                .search
                .current_match
                .min(state.search.match_rows.len() - 1);
            let active_row = state.search.match_rows[state.search.current_match];
            let mut cur_r = 0usize;
            for (li, line) in lines.iter_mut().enumerate() {
                let (hl, _) = crate::palette_search::highlight_search_in_line(
                    line,
                    &q,
                    pal,
                    cur_r == active_row,
                );
                *line = hl;
                cur_r += row_counts[li];
            }
        }
    } else {
        state.search.match_rows.clear();
    }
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

    let para = Paragraph::new(visible_lines.clone())
        .wrap(Wrap { trim: false })
        .scroll((sub_offset.min(u16::MAX as usize) as u16, 0));
    f.render_widget(para, msg_area);

    // Record clickable screen hit regions and OSC 8 hyperlinks for visible lines.
    let vp_top = top_visual_row;
    let vp_bot = top_visual_row.saturating_add(inner_height);
    for hit in hits {
        if hit.line_idx >= row_counts.len() {
            continue;
        }
        let line_top: usize = row_counts[..hit.line_idx].iter().sum();
        if line_top >= vp_top && line_top < vp_bot {
            let y = msg_area.y.saturating_add((line_top - vp_top) as u16);
            state
                .frame_hits
                .push((Rect::new(msg_area.x, y, msg_area.width, 1), hit.action));
        }
    }

    // Extract visible URLs (`https://...` / `http://...`) for click-copy and OSC 8 hyperlinks.
    let suppress_overlays = state.modal.is_some()
        || state.pending().is_some()
        || (state.input.starts_with('/') && !state.input.contains(' '));
    if !suppress_overlays {
        let mut abs_r: usize = row_counts[..first_idx].iter().sum();
        for line in &visible_lines {
            for vr in crate::selection::visual_rows_of_line(line, inner_width) {
                if abs_r >= vp_top && abs_r < vp_bot {
                    let y = msg_area.y.saturating_add((abs_r - vp_top) as u16);
                    for (col_off, url) in extract_urls_in_row(&vr) {
                        let x = msg_area.x.saturating_add(col_off as u16);
                        let w =
                            (display_width(&url) as u16).min(msg_area.right().saturating_sub(x));
                        if w > 0 {
                            let hit_action = if let Some(raw_path) = url.strip_prefix("file://") {
                                crate::artifacts::inline::LineHitAction::ViewFile(
                                    std::path::PathBuf::from(raw_path),
                                )
                            } else {
                                crate::artifacts::inline::LineHitAction::OpenUrl(url.clone())
                            };
                            state.frame_hits.push((Rect::new(x, y, w, 1), hit_action));
                            if !state.no_color {
                                state.frame_links.push(
                                    crate::artifacts::term_gfx::HyperlinkOverlay {
                                        x,
                                        y,
                                        text: url.clone(),
                                        url,
                                        fg: pal.tir,
                                        bg: pal.bg,
                                    },
                                );
                            }
                        }
                    }
                }
                abs_r += 1;
            }
        }
    }

    // Emit native Sixel/Kitty overlays for any visible inline image slots (clipped cleanly
    // to msg_area and suppressed when a modal, approval dialog, or slash popover is open).
    let slash_open =
        state.input.starts_with('/') && !state.input.contains(' ') && state.modal.is_none();
    if state.gfx_protocol.is_native()
        && !state.no_color
        && state.modal.is_none()
        && state.pending().is_none()
        && !slash_open
    {
        let bg_rgb = rgb_of(pal.bg).unwrap_or((24, 24, 28));
        let vp_top = top_visual_row;
        let vp_bot = top_visual_row.saturating_add(inner_height);
        for slot in slots {
            if slot.rows == 0 || slot.cols == 0 || slot.start_line_idx > row_counts.len() {
                continue;
            }
            let slot_top: usize = row_counts[..slot.start_line_idx].iter().sum();
            let slot_bot = slot_top.saturating_add(slot.rows);
            let vis_top = slot_top.max(vp_top);
            let vis_bot = slot_bot.min(vp_bot);
            if vis_top >= vis_bot {
                continue;
            }
            let x = msg_area.x.saturating_add(slot.left_indent as u16);
            let max_w = msg_area.right().saturating_sub(x);
            let w = (slot.cols as u16).min(max_w);
            let y = msg_area.y.saturating_add((vis_top - vp_top) as u16);
            let h = (vis_bot - vis_top) as u16;
            if w == 0 || h == 0 {
                continue;
            }
            let crop_y0 =
                ((vis_top - slot_top) as u64 * slot.img_h as u64 / slot.rows as u64) as u32;
            let crop_y1 = ((vis_bot - slot_top) as u64 * slot.img_h as u64 / slot.rows as u64)
                .min(slot.img_h as u64) as u32;
            let crop_h = crop_y1.saturating_sub(crop_y0).max(1);
            let target_h = ((vis_bot - vis_top) as u64 * slot.target_px_h as u64 / slot.rows as u64)
                .max(1) as u32;
            let target_w = if (w as usize) < slot.cols {
                (w as u64 * slot.target_px_w as u64 / slot.cols as u64).max(1) as u32
            } else {
                slot.target_px_w
            };
            state
                .frame_overlays
                .push(crate::artifacts::term_gfx::ImageOverlay {
                    artifact_id: slot.artifact_id,
                    rect: Rect::new(x, y, w, h),
                    crop: crate::artifacts::term_gfx::PixelCrop {
                        x: 0,
                        y: crop_y0,
                        w: slot.img_w,
                        h: crop_h,
                    },
                    target_px_w: target_w,
                    target_px_h: target_h,
                    bg_rgb,
                });
        }
    }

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

/// Extract `(display_col_offset, url)` pairs for `https://` or `http://` links on a visual row.
fn extract_urls_in_row(row: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut search = 0usize;
    while search < row.len() {
        let rest = &row[search..];
        let next = [
            rest.find("https://"),
            rest.find("http://"),
            rest.find("file://"),
        ]
        .into_iter()
        .flatten()
        .min();
        let Some(rel) = next else {
            break;
        };
        let start = search + rel;
        let tail = &row[start..];
        let mut end = tail.len();
        for (i, ch) in tail.char_indices() {
            if ch.is_whitespace() || matches!(ch, ')' | ']' | '>' | '"' | '\'' | '`') {
                end = i;
                break;
            }
        }
        let mut url = tail[..end].trim_end_matches(['.', ',', ';', ':']);
        if url.len() > 10 {
            let col = display_width(&row[..start]);
            out.push((col, url.to_string()));
        } else {
            url = "";
        }
        search = start + end.max(url.len()).max(1);
    }
    out
}
