use super::transcript::{FrameTime, Sources, Transcript};
use crate::markdown::ConversationBuild;
use crate::*;
use ratatui::{
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Computes visual rows occupied by `line` when word-wrapped to `width`.
/// Delegates to the single shared wrap implementation in selection.rs so the
/// renderer's row accounting and the selection painter can never diverge.
pub(crate) fn wrapped_line_rows(line: &Line<'_>, width: usize) -> usize {
    crate::selection::visual_rows_of_line(line, width).len()
}

pub(crate) fn render_conversation(f: &mut Frame, area: Rect, state: &mut AppState) {
    render_conversation_at(f, area, state, FrameTime::current());
}

/// Paint the conversation pane as it looks at `time`.
pub(crate) fn render_conversation_at(
    f: &mut Frame,
    area: Rect,
    state: &mut AppState,
    time: FrameTime,
) {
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
    let pad_top: u16 = u16::from(!state.ease.compact && area.height >= 8);
    let inner = Rect::new(
        area.x.saturating_add(pad_x),
        area.y.saturating_add(pad_top),
        area.width.saturating_sub(pad_x * 2).max(1),
        area.height.saturating_sub(pad_top).max(1),
    );

    // Brand emblem tier + breathing phase, shared by the welcome splash and
    // the persistent conversation emblem band below.
    let anim = time.now.duration_since(state.started_at).as_secs_f32();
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
    let header_lines = art_tier
        .filter(|_| state.theme != TuiTheme::AfterDark)
        .map(|tier| {
            let mut h = modesty_header_lines(tier, breathe, state.no_color);
            h.push(Line::from(""));
            h
        });
    if state.messages.is_empty() {
        let mut content: Vec<Line<'static>> = Vec::new();
        if state.theme == TuiTheme::AfterDark && inner.width >= 26 && inner.height >= 10 {
            content.extend(crate::wire::portrait(
                inner.width,
                inner.height,
                state.no_color,
                anim,
                state.motion_enabled,
                pal,
            ));
        } else if let Some(tier) = art_tier {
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

        let space = inner.height.saturating_sub(content.len() as u16);
        let width = inner.width as usize;
        let tone = |c| Style::default().fg(c);
        if space >= 2 && width >= 22 {
            content.push(Line::default());
            content.push(Line::from(vec![
                Span::styled("M–01", tone(pal.accent).add_modifier(Modifier::BOLD)),
                Span::styled("   modesty", tone(pal.text).add_modifier(Modifier::BOLD)),
            ]));
        }
        // The two-row After Dark header already names the model at this size.
        let header_has_model = state.theme == TuiTheme::AfterDark
            && state.dark.pulse
            && state.dark.layout != "zen"
            && width >= 58
            && inner.height >= 9;
        if space >= 4 && width >= 28 && !header_has_model {
            let model = truncate_to_width(&state.active_model, width.saturating_sub(20));
            content.push(Line::from(vec![
                Span::styled(model, tone(pal.muted)),
                Span::styled(
                    format!("  ·  think:{}", state.thinking_level),
                    tone(pal.muted),
                ),
            ]));
        }
        if space >= 6 && width >= 24 {
            content.push(Line::default());
            let mut shortcuts = Vec::new();
            let pill_bg = pal.surface_hi;
            for (key, label) in [
                ("Ctrl+K", "COMMANDS"),
                ("Ctrl+S", "SESSIONS"),
                ("Ctrl+M", "MODEL"),
                ("@", "FILES"),
            ] {
                let mut group = vec![
                    Span::styled(
                        format!(" {key} "),
                        tone(pal.accent).bg(pill_bg).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(" {label}"), tone(pal.muted)),
                ];
                if !shortcuts.is_empty() {
                    group.insert(0, Span::styled("   ", tone(pal.dim)));
                }
                if shortcuts
                    .iter()
                    .chain(group.iter())
                    .map(Span::width)
                    .sum::<usize>()
                    > width
                {
                    break;
                }
                shortcuts.extend(group);
            }
            content.push(Line::from(shortcuts));
        }

        let top_pad = inner.height.saturating_sub(content.len() as u16) / 2;
        let mut welcome = vec![Line::from(""); top_pad as usize];
        welcome.extend(content);

        let p = Paragraph::new(welcome).alignment(Alignment::Center);
        f.render_widget(p, inner);
        state.max_scroll = 0;
        state.scroll = 0;
        state.scroll_target = None;
        state.scroll_pos = 0.0;
        state.scrollbar_area = None;
        state.transcript_area = None;
        state.transcript_header_rows = 0;
        state.transcript = Transcript::default();
        state.selection = None;
        return;
    }

    // Set transcript_area before building conversation lines so inline artifacts
    // (tables, diagrams, native Sixel/Kitty and half-block pixel renders) fit the live pane width.
    let previous_area = state.transcript_area;
    let msg_area = inner;
    state.transcript_area = Some(msg_area);
    let inner_width = msg_area.width.max(1) as usize;
    let inner_height = msg_area.height.max(1) as usize;
    let mut transcript = std::mem::take(&mut state.transcript);
    let src = Sources::of(state, time);
    transcript.update(&src, header_lines.unwrap_or_default());
    // In-transcript search match rows (`Ctrl+R` / `/find`)
    let match_rows = if src.look.searching {
        transcript.find(&state.search.query, &src)
    } else {
        Vec::new()
    };
    state.search.match_rows = match_rows;
    if !state.search.match_rows.is_empty() {
        state.search.current_match = state
            .search
            .current_match
            .min(state.search.match_rows.len() - 1);
    }
    state.transcript_header_rows = transcript.header_rows();
    let visual_rows = transcript.rows();
    let max_scroll = visual_rows.saturating_sub(inner_height);
    if std::mem::take(&mut state.ease.changed)
        && state.scroll > 0
        && !state.search.active
        && previous_area.is_some_and(|a| a.width == msg_area.width)
    {
        let added = max_scroll.saturating_sub(state.max_scroll);
        state.scroll = state.scroll.saturating_add(added);
        state.ease.unread = state.ease.unread.saturating_add(added);
    }
    if state.scroll == 0 {
        state.ease.unread = 0;
    }
    state.max_scroll = max_scroll;
    if std::mem::take(&mut state.show_last_note_from_top) {
        // A note is one transcript line per line of its text, at the very end.
        let note_lines = state
            .messages
            .last()
            .filter(|m| m.role == Some(Role::System))
            .map_or(0, |m| m.text.split('\n').count());
        let top_row = transcript.row_from_end(note_lines);
        if visual_rows - top_row > inner_height {
            state.scroll = max_scroll.saturating_sub(top_row);
            state.scroll_target = None;
        }
    }
    if state.scroll > max_scroll {
        state.scroll = max_scroll;
    }
    if let Some(t) = state.scroll_target {
        if t > max_scroll {
            state.scroll_target = Some(max_scroll);
        }
    } else {
        state.scroll_pos = state.scroll as f32;
    }
    let top_visual_row = max_scroll.saturating_sub(state.scroll);

    // Only the lines on screen are copied and wrapped again, so a frame costs
    // the same however long the transcript is.
    let viewport = top_visual_row..top_visual_row.saturating_add(inner_height);
    // Scrolling moved after `src` was made, so read the state again.
    let src = Sources::of(state, time);
    let mut visible_lines = transcript.lines_in(viewport.clone(), &src);
    if let Some(&active_row) = state.search.match_rows.get(state.search.current_match) {
        for v in &mut visible_lines {
            let (hl, _) = crate::palette_search::highlight_search_in_line(
                &v.line,
                &state.search.query,
                pal,
                v.top == active_row,
            );
            v.line = hl;
        }
    }

    // Lines are wrapped here, not by the Paragraph, so continuation rows keep
    // a hanging indent. Each painted row already fits the pane.
    let visible_rows: Vec<Line<'static>> = visible_lines
        .iter()
        .flat_map(|v| (v.top..).zip(crate::wrap::hanging_rows(&v.line, inner_width)))
        .filter(|(row, _)| viewport.contains(row))
        .map(|(_, line)| line)
        .collect();
    let row_texts: Vec<String> = visible_rows.iter().map(Line::to_string).collect();
    f.render_widget(Paragraph::new(visible_rows), msg_area);

    // Whisper-thin glassy proportional right-edge scrollbar (lives in the right margin
    // outside `msg_area` so transcript wrapping and copy/selection never shift).
    if max_scroll > 0 && area.width >= 16 && msg_area.height >= 3 {
        let track_x = area.right().saturating_sub(1);
        let track_rect = Rect::new(track_x, msg_area.y, 1, msg_area.height);
        state.scrollbar_area = Some(track_rect);
        let h = msg_area.height as usize;
        let thumb_h = ((inner_height * h) / visual_rows.max(1)).clamp(1, h);
        let travel = h.saturating_sub(thumb_h);
        let thumb_top = (top_visual_row * travel + max_scroll / 2)
            .checked_div(max_scroll)
            .unwrap_or(travel)
            .min(travel);

        let glow = if state.scrollbar_dragging {
            1.0
        } else if state.motion_enabled {
            state
                .last_scroll_at
                .map(|t| {
                    let age = time.now.duration_since(t).as_secs_f32();
                    (1.0 - age / 0.85).clamp(0.0, 1.0)
                })
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let track_fg = pal.hairline;
        let thumb_base = if state.scroll > 0 {
            lerp_rgb(pal.border, pal.secondary, 0.35)
        } else {
            pal.border
        };
        let thumb_fg = lerp_rgb(thumb_base, pal.accent, glow * 0.85);
        let buf = f.buffer_mut();
        for row in 0..h {
            let y = msg_area.y + row as u16;
            let cell = &mut buf[(track_x, y)];
            if row >= thumb_top && row < thumb_top + thumb_h {
                cell.set_symbol(if glow > 0.15 || state.scroll > 0 {
                    "┃"
                } else {
                    "│"
                });
                cell.fg = thumb_fg;
            } else {
                cell.set_symbol("┆");
                cell.fg = track_fg;
            }
        }
    } else {
        state.scrollbar_area = None;
    }

    // Record clickable screen hit regions and OSC 8 hyperlinks for visible lines.
    let (vp_top, vp_bot) = (viewport.start, viewport.end);
    for (row, hit) in transcript.hits_in(viewport.clone()) {
        let y = msg_area.y.saturating_add((row - vp_top) as u16);
        state.frame_hits.push((
            Rect::new(msg_area.x, y, msg_area.width, 1),
            hit.action.clone(),
        ));
    }

    // Extract visible URLs (`https://...` / `http://...`) for click-copy and OSC 8 hyperlinks.
    let suppress_overlays = state.modal.is_some()
        || state.pending().is_some()
        || (state.input.starts_with('/') && !state.input.contains(' '));
    if !suppress_overlays {
        for (y, text) in (msg_area.y..).zip(&row_texts) {
            for (col_off, url) in extract_urls_in_row(text) {
                let x = msg_area.x.saturating_add(col_off as u16);
                let w = (display_width(&url) as u16).min(msg_area.right().saturating_sub(x));
                if w > 0 {
                    let hit_action = if let Some(raw_path) = url.strip_prefix("file://") {
                        crate::artifacts::inline::LineHitAction::ViewFile(std::path::PathBuf::from(
                            raw_path,
                        ))
                    } else {
                        crate::artifacts::inline::LineHitAction::OpenUrl(url.clone())
                    };
                    state.frame_hits.push((Rect::new(x, y, w, 1), hit_action));
                    if !state.no_color {
                        state
                            .frame_links
                            .push(crate::artifacts::term_gfx::HyperlinkOverlay {
                                x,
                                y,
                                text: url.clone(),
                                url,
                                fg: pal.tir,
                                bg: pal.bg,
                            });
                    }
                }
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
        for (slot_top, slot) in transcript.slots_in(viewport.clone()) {
            if slot.rows == 0 || slot.cols == 0 {
                continue;
            }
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
                    artifact_id: slot.artifact_id.clone(),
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
                viewport.start..viewport.end.min(visual_rows),
                &sel,
                sel_style,
            );
        }
    }
    transcript.trim(viewport, &Sources::of(state, time));
    state.transcript = transcript;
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
/// Fold the finished tool rows of a turn into its header line.
pub(crate) fn fold_activity(mut b: ConversationBuild, src: &Sources<'_>) -> ConversationBuild {
    use crate::artifacts::inline::LineHitAction::{ToggleEffect, ToggleTurn};
    // Use the normal output renderer without opening private reasoning or
    // changing the user's individual disclosure choices.
    let show = src.look.activity_expanded || src.look.searching;
    if show || src.look.thinking_visible || b.hits.is_empty() {
        return b;
    }
    // Tool hits identify exact source rows, even when replies, files or
    // subagents interrupt a turn. Keep live and failed rows in place.
    let mut hidden = vec![false; b.lines.len()];
    let mut header = None;
    let mut folded = 0;
    for hit in &b.hits {
        match hit.action {
            ToggleTurn(i) => {
                header = (!src.expanded_turns.contains(&i)).then_some(hit.line_idx);
                folded = 0;
            }
            ToggleEffect(i, j) => {
                let Some(h) = header else { continue };
                let e = &src.messages[i].effects[j];
                if e.running || !e.ok || src.expanded_effects.contains(&(i, j)) {
                    continue;
                }
                hidden[hit.line_idx] = true;
                folded += 1;
                let spans = &mut b.lines[h].spans;
                if folded == 1 {
                    spans.pop();
                }
                if folded <= 3 {
                    spans.push(Span::styled(
                        format!(" · {}", e.tool),
                        Style::default().fg(src.pal.muted),
                    ));
                } else if folded == 4 {
                    spans.push(Span::raw(" …"));
                }
            }
            _ => {}
        }
    }
    let mut next = 0;
    let map: Vec<_> = hidden
        .iter()
        .map(|&hide| {
            let idx = next;
            if !hide {
                next += 1;
            }
            idx
        })
        .collect();
    b.hits.retain_mut(|hit| {
        if hidden[hit.line_idx] {
            return false;
        }
        hit.line_idx = map[hit.line_idx];
        true
    });
    for slot in &mut b.slots {
        slot.start_line_idx = map[slot.start_line_idx];
    }
    let mut flags = hidden.into_iter();
    b.lines.retain(|_| !flags.next().unwrap_or(false));
    b
}

#[cfg(test)]
mod activity_tests {
    use super::*;
    fn fixture() -> AppState {
        let mut s = AppState::default();
        let effects = [
            ("inspect", false, true),
            ("fetch", true, false),
            ("write", false, false),
        ]
        .into_iter()
        .map(|(name, running, ok)| EffectEntry {
            tool: name.into(),
            running,
            ok,
            detail: None,
            call_id: None,
            status: if running { "waiting" } else { "finished" }.into(),
            output: format!("{name} evidence"),
        })
        .collect();
        s.messages.push(Message {
            role: Some(Role::Assistant),
            effects,
            ..Default::default()
        });
        s
    }
    fn text(s: &mut AppState) -> String {
        let src = Sources::of(s, FrameTime::current());
        let all = 0..s.messages.len();
        fold_activity(crate::markdown::build_message_lines(&src, all), &src)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }
    #[test]
    fn folded_keeps_live_and_failed_evidence() {
        let mut s = fixture();
        s.dark.expanded = false;
        let rows = text(&mut s);
        assert!(
            rows.contains("inspect") && rows.contains("waiting") && rows.contains("write evidence")
        );
        assert!(!rows.contains("inspect evidence"));
        assert!(s.expanded_effects.is_empty());
    }
    #[test]
    fn search_and_disclosure_restore_output() {
        let mut s = fixture();
        s.dark.expanded = true;
        assert!(text(&mut s).contains("inspect evidence"));
        s.dark.expanded = false;
        s.search.active = true;
        s.search.query = "inspect".into();
        assert!(text(&mut s).contains("inspect evidence"));
        assert!(s.expanded_effects.is_empty());
    }
}
