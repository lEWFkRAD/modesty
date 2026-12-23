use super::sidebar::render_reactive_hairline;
use crate::*;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph},
    Frame,
};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) fn input_text_width(area_width: u16) -> u16 {
    let pad_x: u16 = if area_width >= 20 { 2 } else { 1 };
    let prompt_w: u16 = 2; // "› "
    area_width.saturating_sub(pad_x * 2 + prompt_w).max(1)
}

pub(crate) fn render_input(f: &mut Frame, area: Rect, state: &mut AppState) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let pal = state.palette();
    let rail = Rect::new(area.x, area.y, area.width, 1);
    if state.ease.take.is_some() {
        f.render_widget(
            Paragraph::new("  MIC · Dictation   F8 finish   Esc cancel")
                .style(Style::default().fg(pal.text)),
            rail,
        );
    } else if state.scroll > 0
        && state.live_status.is_none()
        && area.width >= 30
        && !state.is_streaming()
    {
        f.render_widget(
            Paragraph::new(format!("  ↑ {} lines", state.scroll))
                .style(Style::default().fg(pal.dim)),
            rail,
        );
    } else {
        render_reactive_hairline(f, rail, state);
    }

    if area.height < 2 {
        return;
    }

    let pad_x: u16 = if area.width >= 20 { 2 } else { 1 };
    let prompt_w: u16 = 2; // "› "
    let text_area = Rect::new(
        area.x + pad_x + prompt_w,
        area.y + 1,
        input_text_width(area.width),
        area.height.saturating_sub(1).max(1),
    );
    let glyph_area = Rect::new(area.x + pad_x, area.y + 1, prompt_w, 1);

    let prompt_fg = if state.is_streaming() {
        pal.secondary
    } else if !state.input.is_empty() {
        pal.accent
    } else {
        lerp_rgb(pal.muted, pal.accent, 0.35)
    };
    f.render_widget(
        Paragraph::new(Span::styled(
            "› ",
            Style::default().fg(prompt_fg).add_modifier(Modifier::BOLD),
        )),
        glyph_area,
    );

    let byte_idx = state.input.floor_char_boundary(state.cursor_byte_idx());
    let layout = wrap_input_layout(&state.input, text_area.width, byte_idx);
    let total_rows = layout.lines.len() as u16;
    let visible_rows = text_area.height.max(1);
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let mut scroll = state.input_scroll.min(max_scroll);
    if layout.cursor_row < scroll {
        scroll = layout.cursor_row;
    } else if layout.cursor_row >= scroll.saturating_add(visible_rows) {
        scroll = layout
            .cursor_row
            .saturating_sub(visible_rows.saturating_sub(1));
    }
    state.input_scroll = scroll.min(max_scroll);

    let display = if state.input.is_empty() {
        Paragraph::new(Span::styled(
            if state.scroll > 0 && area.width >= 44 {
                "Reading history · End returns to latest"
            } else {
                "ask anything…"
            },
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ))
    } else {
        let styled_lines: Vec<Line<'static>> = layout
            .lines
            .into_iter()
            .skip(state.input_scroll as usize)
            .take(visible_rows as usize)
            .map(|line_text| style_input_line_with_badges(&line_text, &state.pasted_chunks, pal))
            .collect();
        Paragraph::new(styled_lines)
    };
    f.render_widget(display, text_area);

    // Subtle overflow or queued follow-up indicator on the rail.
    let hidden_above = state.input_scroll;
    let hidden_below = total_rows.saturating_sub(state.input_scroll.saturating_add(visible_rows));
    let queued = state.queued_followup_count();
    if (hidden_above > 0 || hidden_below > 0) && area.width >= 16 {
        let badge = match (hidden_above > 0, hidden_below > 0) {
            (true, true) => format!(" ↑{hidden_above} ↓{hidden_below} "),
            (true, false) => format!(" ↑{hidden_above} "),
            (false, true) => format!(" +{hidden_below}↓ "),
            (false, false) => String::new(),
        };
        let bw = display_width(&badge) as u16;
        if bw > 0 && bw < rail.width {
            let badge_rect = Rect::new(rail.x + rail.width - bw, area.y, bw, 1);
            f.render_widget(
                Paragraph::new(Span::styled(badge, Style::default().fg(pal.text))),
                badge_rect,
            );
        }
    } else if queued > 0 && area.width >= 36 && state.scroll == 0 {
        let badge = format!(" ◈ {queued} queued · ^K ");
        let bw = display_width(&badge) as u16;
        if bw > 0 && bw + 4 < rail.width {
            let badge_rect = Rect::new(rail.x + rail.width - bw - 1, area.y, bw, 1);
            f.render_widget(
                Paragraph::new(Span::styled(
                    badge,
                    Style::default()
                        .fg(pal.secondary)
                        .add_modifier(Modifier::BOLD),
                )),
                badge_rect,
            );
        }
    }

    if state.modal.is_none()
        && state.pending().is_none()
        && text_area.width > 0
        && text_area.height > 0
    {
        let vis_row = layout.cursor_row.saturating_sub(state.input_scroll);
        let cx = text_area
            .x
            .saturating_add(layout.cursor_col.min(text_area.width.saturating_sub(1)));
        let cy = text_area
            .y
            .saturating_add(vis_row.min(text_area.height.saturating_sub(1)));
        f.set_cursor_position((cx, cy));
    }
}

fn style_input_line_with_badges(
    line_text: &str,
    chunks: &[PastedChunk],
    pal: Palette,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut rest = line_text;
    while !rest.is_empty() {
        let next_paste = chunks
            .iter()
            .filter_map(|c| {
                rest.find(&c.placeholder)
                    .map(|pos| (pos, c.placeholder.len(), true))
            })
            .min_by_key(|(pos, _, _)| *pos);
        let next_at = find_next_at_chip(rest).map(|(pos, len)| (pos, len, false));
        let next_match = match (next_paste, next_at) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        match next_match {
            Some((pos, len, is_paste)) => {
                if pos > 0 {
                    spans.push(Span::styled(
                        rest[..pos].to_string(),
                        Style::default().fg(pal.text),
                    ));
                }
                let chip_fg = if is_paste { pal.accent } else { pal.tir };
                spans.push(Span::styled(
                    rest[pos..pos + len].to_string(),
                    Style::default().fg(chip_fg).add_modifier(Modifier::BOLD),
                ));
                rest = &rest[pos + len..];
            }
            None => {
                spans.push(Span::styled(
                    rest.to_string(),
                    Style::default().fg(pal.text),
                ));
                break;
            }
        }
    }
    Line::from(spans)
}

fn find_next_at_chip(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'@'
            && (idx == 0 || bytes[idx - 1].is_ascii_whitespace())
            && bytes.get(idx + 1).is_some_and(|c| !c.is_ascii_whitespace())
        {
            let mut end = idx + 1;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            return Some((idx, end - idx));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WrappedInputLayout {
    pub(crate) lines: Vec<String>,
    pub(crate) cursor_row: u16,
    pub(crate) cursor_col: u16,
}

/// Single source of truth for composer word-wrapping AND cursor placement.
/// Both the rendered lines and `(cursor_row, cursor_col)` come from the exact
/// same break decisions, so the terminal cursor can never diverge from the text.
pub(crate) fn wrap_input_layout(
    input: &str,
    area_width: u16,
    cursor_byte: usize,
) -> WrappedInputLayout {
    let max_w = (area_width as usize).max(1);
    let target_byte = input.floor_char_boundary(cursor_byte.min(input.len()));

    let mut lines: Vec<String> = Vec::new();
    let mut cur_line = String::new();
    let mut cur_w: usize = 0;

    let mut cursor_pos: Option<(u16, u16)> = if target_byte == 0 { Some((0, 0)) } else { None };

    let mut line_start: usize = 0;
    for raw_line in input.split('\n') {
        let mut idx = 0usize;
        let bytes = raw_line.as_bytes();
        while idx < raw_line.len() {
            // Segment into either a whitespace run or a non-whitespace word.
            let is_ws = raw_line[idx..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace);
            let mut seg_end = idx;
            for (rel, ch) in raw_line[idx..].char_indices() {
                if ch.is_whitespace() != is_ws {
                    break;
                }
                seg_end = idx + rel + ch.len_utf8();
            }
            let seg = &raw_line[idx..seg_end];
            let seg_abs_start = line_start + idx;

            if !is_ws {
                let word_w = display_width(seg);
                // Word-boundary wrap: move whole word onto next visual row if it fits
                // cleanly there (avoiding mid-word breaks when a shorter line precedes it).
                if cur_w > 0 && word_w <= max_w && cur_w + word_w > max_w {
                    lines.push(std::mem::take(&mut cur_line));
                    cur_w = 0;
                }
            }

            // Emit graphemes inside the segment, tracking exact cursor byte offset.
            for (g_rel, g) in seg.grapheme_indices(true) {
                let g_start = seg_abs_start + g_rel;
                let g_end = g_start + g.len();
                let gw = display_width(g).min(max_w);

                if cur_w > 0 && gw > 0 && cur_w + gw > max_w {
                    lines.push(std::mem::take(&mut cur_line));
                    cur_w = 0;
                }

                if cursor_pos.is_none() && target_byte == g_start {
                    cursor_pos = Some((lines.len() as u16, cur_w as u16));
                }

                cur_line.push_str(g);
                cur_w += gw;

                if cursor_pos.is_none() && target_byte > g_start && target_byte <= g_end {
                    if cur_w >= max_w {
                        // Cursor sits right after filling the row: next typed char starts next row.
                        cursor_pos = Some(((lines.len() + 1) as u16, 0));
                    } else {
                        cursor_pos = Some((lines.len() as u16, cur_w as u16));
                    }
                }
            }

            idx = seg_end;
        }

        let line_end_abs = line_start + raw_line.len();
        if cursor_pos.is_none() && target_byte == line_end_abs {
            if cur_w >= max_w {
                cursor_pos = Some(((lines.len() + 1) as u16, 0));
            } else {
                cursor_pos = Some((lines.len() as u16, cur_w as u16));
            }
        }

        // Push completed line (or empty line for blank newline).
        lines.push(std::mem::take(&mut cur_line));
        cur_w = 0;

        // Advance past '\n' if another line follows.
        let next_start = line_end_abs + 1;
        if next_start <= input.len() {
            if cursor_pos.is_none() && target_byte == next_start {
                cursor_pos = Some((lines.len() as u16, 0));
            }
            line_start = next_start;
        } else {
            let _ = bytes;
            line_start = line_end_abs;
        }
    }

    if lines.is_empty() {
        lines.push(String::new());
    }

    let (cursor_row, cursor_col) = cursor_pos.unwrap_or_else(|| {
        let last_row = lines.len().saturating_sub(1);
        let last_w = display_width(&lines[last_row]);
        if last_w >= max_w {
            ((last_row + 1) as u16, 0)
        } else {
            (last_row as u16, last_w as u16)
        }
    });

    // If cursor is on an empty virtual next row after an exact-width line, ensure that row exists
    // so viewport scrolling includes the cursor row cleanly.
    if (cursor_row as usize) >= lines.len() {
        lines.push(String::new());
    }

    WrappedInputLayout {
        lines,
        cursor_row,
        cursor_col,
    }
}

/// Computes visual `(row, col)` cursor position within a wrapped text area using Unicode display width.
/// Uses the same word-boundary wrapper as `render_input`.
#[cfg(test)]
pub(crate) fn compute_cursor_offset(before: &str, area_width: u16) -> (u16, u16) {
    let layout = wrap_input_layout(before, area_width, before.len());
    (layout.cursor_row, layout.cursor_col)
}

/// Bottom-anchored popover rect above the input, clamped to the conversation area.
fn popover_rect(conv: Rect, content_w: usize, rows: usize) -> Option<Rect> {
    if conv.width < 6 || conv.height < 5 {
        return None;
    }
    let w = u16::try_from(content_w + 2)
        .unwrap_or(u16::MAX)
        .min(conv.width - 2);
    let h = u16::try_from(rows + 2)
        .unwrap_or(u16::MAX)
        .min(conv.height - 1);
    Some(Rect::new(conv.x + 1, conv.bottom() - h, w, h))
}

const SLASH_MENU_ROWS: usize = 10;

pub(crate) fn render_slash_hints(f: &mut Frame, conv_area: Rect, state: &AppState) {
    let pal = state.palette();
    let matches = crate::palette_search::slash_matches(&state.input);
    if matches.is_empty() {
        return;
    }
    // Size to every match, not just the visible rows, so the box never jumps on scroll.
    let content_w = matches
        .iter()
        .map(|(_, d)| 15 + display_width(d))
        .max()
        .unwrap_or(0)
        .max(40);
    let Some(rect) = popover_rect(conv_area, content_w, matches.len().min(SLASH_MENU_ROWS)) else {
        return;
    };
    let visible = usize::from(rect.height - 2);
    let sel = state.slash_selected.unwrap_or(0).min(matches.len() - 1);
    let first = (sel + 1).saturating_sub(visible);
    let title = if matches.len() > visible {
        format!(" Commands · {} of {} ", sel + 1, matches.len())
    } else {
        " Commands ".to_string()
    };
    super::modals::paint_glass_shadow(f, conv_area, rect, pal);
    f.render_widget(Clear, rect);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(pal.modal_bg()));
    let inner_w = usize::from(rect.width - 2);
    let items: Vec<ListItem> = matches
        .into_iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(i, (c, d))| {
            let (marker, name) = if i == sel {
                (
                    "›",
                    Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                )
            } else {
                (" ", Style::default().fg(pal.text))
            };
            ListItem::from(Line::from(vec![
                Span::styled(format!("{marker} {c:<12} "), name),
                Span::styled(
                    truncate_to_width(d, inner_w.saturating_sub(15)),
                    Style::default().fg(if i == sel { pal.text } else { pal.muted }),
                ),
            ]))
        })
        .collect();
    f.render_widget(List::new(items).block(block), rect);
}

const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl+K", "Commands, themes, models and sessions"),
    ("Ctrl+S", "Switch session"),
    ("Ctrl+M", "Switch model"),
    ("Ctrl+T", "Change thinking level"),
    ("Ctrl+R", "Search this conversation"),
    ("Ctrl+F", "Subagents"),
    ("Ctrl+J", "New line"),
    ("Ctrl+V", "Attach a screenshot"),
    ("Esc", "Stop the reply, or clear the draft"),
    ("/help", "Everything else"),
];

/// Quick key reference shown while the draft is exactly `?`. Typing on dismisses it.
pub(crate) fn render_shortcut_hints(f: &mut Frame, conv_area: Rect, state: &AppState) {
    let pal = state.palette();
    let Some(rect) = popover_rect(conv_area, 48, SHORTCUTS.len()) else {
        return;
    };
    super::modals::paint_glass_shadow(f, conv_area, rect, pal);
    f.render_widget(Clear, rect);
    let block = Block::default()
        .title(" Shortcuts ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(pal.modal_bg()));
    let inner_w = usize::from(rect.width - 2);
    let items: Vec<ListItem> = SHORTCUTS
        .iter()
        .map(|(k, d)| {
            ListItem::from(Line::from(vec![
                Span::styled(format!("  {k:<8} "), Style::default().fg(pal.accent)),
                Span::styled(
                    truncate_to_width(d, inner_w.saturating_sub(11)),
                    Style::default().fg(pal.text),
                ),
            ]))
        })
        .collect();
    f.render_widget(List::new(items).block(block), rect);
}
