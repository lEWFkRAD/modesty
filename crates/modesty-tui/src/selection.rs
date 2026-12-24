use crate::*;
use base64::Engine as _;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
};
use unicode_segmentation::UnicodeSegmentation;

// ---------------------------------------------------------------------------
// Mouse text selection & clipboard copy
// ---------------------------------------------------------------------------

/// Absolute position inside the wrapped transcript: a visual row index
/// (counting every wrapped row of every conversation line, including blank
/// separator rows) plus a display-column offset inside that row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SelPos {
    pub(crate) row: usize,
    pub(crate) col: usize,
}

/// Active drag-selection state. `anchor` is where the left button went down;
/// `ext` follows the drag. Equal positions mean "anchored, nothing selected yet".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) anchor: SelPos,
    pub(crate) ext: SelPos,
}

impl Selection {
    pub(crate) fn is_empty(&self) -> bool {
        self.anchor == self.ext
    }

    /// The two endpoints ordered so that `start` comes first in reading order.
    pub(crate) fn ordered(&self) -> (SelPos, SelPos) {
        if (self.anchor.row, self.anchor.col) <= (self.ext.row, self.ext.col) {
            (self.anchor, self.ext)
        } else {
            (self.ext, self.anchor)
        }
    }
}

/// A visual row of the wrapped transcript: the row's plain text.
type VisualRow = String;

/// Word-wrap one logical conversation line into visual rows at `width`,
/// mirroring `wrapped_line_rows` exactly so selection coordinates line up
/// with what the renderer actually painted. This is the single wrap implementation;
/// `wrapped_line_rows` in render.rs delegates here.
pub(crate) fn visual_rows_of_line(line: &Line<'_>, width: usize) -> Vec<VisualRow> {
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    if width == 0 {
        return vec![text];
    }
    let mut rows: Vec<VisualRow> = Vec::new();
    let mut cur = String::new();
    let mut col = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some(&(start, first)) = chars.peek() {
        let is_ws = first.is_whitespace();
        let mut end = start + first.len_utf8();
        chars.next();
        while let Some(&(idx, ch)) = chars.peek() {
            if ch.is_whitespace() != is_ws {
                break;
            }
            end = idx + ch.len_utf8();
            chars.next();
        }
        let chunk = &text[start..end];
        let w = display_width(chunk);
        if w == 0 {
            // Zero-width graphemes (combining marks) ride along with the current row.
            cur.push_str(chunk);
            continue;
        }
        if is_ws {
            if col + w <= width {
                col += w;
                cur.push_str(chunk);
            } else {
                col = width;
            }
            continue;
        }
        if col > 0 && col + w > width {
            rows.push(std::mem::take(&mut cur));
            col = 0;
        }
        if w <= width {
            col += w;
            cur.push_str(chunk);
        } else {
            // Break overlong word grapheme-by-grapheme so width-2 glyphs never split.
            for g in chunk.graphemes(true) {
                let gw = display_width(g).min(width);
                if gw == 0 {
                    cur.push_str(g);
                    continue;
                }
                if col > 0 && col + gw > width {
                    rows.push(std::mem::take(&mut cur));
                    col = 0;
                }
                col += gw;
                cur.push_str(g);
                if col >= width {
                    col = width;
                }
            }
        }
    }
    if !cur.is_empty() || rows.is_empty() {
        rows.push(cur);
    }
    rows
}

/// Slice a visual row's text to the display-column range `[start_col, end_col)`.
fn slice_row_cols(text: &str, start_col: usize, end_col: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for g in text.graphemes(true) {
        let gw = display_width(g);
        if col >= end_col {
            break;
        }
        if col + gw > start_col {
            out.push_str(g);
        }
        col += gw.max(1);
    }
    out
}

/// Walk the full wrapped transcript and return the plain text between the two
/// selection endpoints (inclusive), joining visual rows with `\n` exactly as
/// they appear on screen. Returns `None` when nothing is selected.
pub(crate) fn selected_text(state: &AppState, width: usize) -> Option<String> {
    let sel = state.selection.as_ref()?;
    if sel.is_empty() {
        return None;
    }
    let (start, end) = sel.ordered();
    // Selection rows count every visual row on screen, header included,
    // so walk the header snapshot first, then the conversation lines.
    let mut lines: Vec<Line<'static>> = state
        .transcript_header_lines
        .iter()
        .map(|s| Line::from(s.clone()))
        .collect();
    lines.extend(crate::render::conversation::activity_build(state).lines);
    let mut abs_row = 0usize;
    let mut picked: Vec<String> = Vec::new();
    'outer: for line in &lines {
        for vr in crate::wrap::hanging_row_texts(line, width) {
            if abs_row > end.row {
                break 'outer;
            }
            if abs_row >= start.row {
                let cs = if abs_row == start.row { start.col } else { 0 };
                let ce = if abs_row == end.row {
                    end.col + 1
                } else {
                    usize::MAX
                };
                picked.push(slice_row_cols(&vr, cs, ce));
            }
            abs_row += 1;
        }
    }
    // Drop trailing blank rows so a selection ending mid-whitespace doesn't copy stray newlines.
    while picked.last().is_some_and(|p| p.is_empty()) {
        picked.pop();
    }
    if picked.is_empty() {
        return None;
    }
    Some(picked.join("\n"))
}

/// Selection band style derived from the active theme: the theme's own `border`
/// seam color as a subtle highlight background with the normal text color kept
/// readable on top, so the selection blends into the established palette
/// (charcoal seam on Brand, anodized seam on Signal, synth grid on Terminal).
/// Falls back to terminal REVERSED when the palette has no truecolor border
/// (monochrome / NO_COLOR).
pub(crate) fn selection_style(pal: &Palette) -> Style {
    match rgb_of(pal.border) {
        Some(_) => Style::default().bg(pal.border).fg(pal.text),
        None => Style::default().add_modifier(Modifier::REVERSED),
    }
}

/// Paint the active selection onto the frame buffer with `style` (see `selection_style`).
/// Rows outside the viewport are clipped away. `top_visual_row` is the
/// absolute transcript row at the top of the viewport; `lines`/`row_counts`
/// are the renderer's full wrapped line list and per-line row counts, and the
/// visible slice starts at `msg_area`.
pub fn paint_selection_highlight(
    f: &mut ratatui::Frame<'_>,
    msg_area: Rect,
    lines: &[Line<'static>],
    row_counts: &[usize],
    top_visual_row: usize,
    sel: &Selection,
    style: Style,
) {
    if sel.is_empty() || lines.is_empty() {
        return;
    }
    // Order the endpoints so an upward drag (anchor below ext) highlights identically
    // to a downward one; `selected_text` orders too, keeping copy and highlight in sync.
    let (start, end) = sel.ordered();
    let width = msg_area.width.max(1) as usize;
    let height = msg_area.height as usize;

    // Locate the viewport slice start (same walk the renderer does for its visible-line slice).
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

    // Absolute transcript row of the viewport's first visible line, per the
    // renderer's row accounting (precomputed once, no per-line rescan).
    let mut abs_row: usize = row_counts[..first_idx].iter().sum();
    for line in &lines[first_idx..] {
        if abs_row > end.row {
            break;
        }
        for _ in 0..crate::wrap::hanging_row_count(line, width) {
            if abs_row >= start.row && abs_row <= end.row {
                let cs = if abs_row == start.row { start.col } else { 0 };
                let ce = if abs_row == end.row {
                    end.col + 1
                } else {
                    usize::MAX
                };
                let x0 = msg_area.left() + cs.min(width) as u16;
                let x1 = msg_area.left() + ce.min(width) as u16;
                if x1 > x0 && abs_row >= top_visual_row {
                    let y = msg_area.top() + (abs_row - top_visual_row) as u16;
                    if y < msg_area.top() + height as u16 {
                        let rect = Rect::new(x0, y, x1 - x0, 1);
                        f.buffer_mut().set_style(rect, style);
                    }
                }
            }
            abs_row += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Clipboard: local clipboard tools first, OSC 52 as the fallback that works
// inside tmux/ssh. Failures are silent to the user except for the toast in
// `finalize_selection`.
// ---------------------------------------------------------------------------

/// Best-effort copy of `text` to the system clipboard. Tries a local clipboard tool
/// first, then falls back to an OSC 52 escape sequence (which works inside tmux/ssh).
/// Returns `Err` only when nothing at all could be written; failures never panic.
pub(crate) fn copy_to_clipboard(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }

    // 1. Local clipboard tools (real system clipboard when a desktop session exists).
    //    Best-effort: a missing or failing tool simply falls through to OSC 52 below.
    #[cfg(target_os = "macos")]
    if run_clip_tool("pbcopy", &[], text) {
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        if wayland {
            if run_clip_tool("wl-copy", &["-t", "text/plain"], text) {
                return Ok(());
            }
        } else if run_clip_tool("xclip", &["-selection", "clipboard", "-i"], text) {
            return Ok(());
        }
    }
    #[cfg(windows)]
    if run_clip_tool("clip", &[], text) {
        return Ok(());
    }

    // 2. OSC 52 escape sequence, the one clipboard path that works inside tmux/ssh and most modern
    //    terminals. Terminals without support simply ignore it.
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = std::io::stdout().lock();
    if write!(out, "\x1b]52;c;{encoded}\x07").is_err() {
        return Err("stdout write failed".to_string());
    }
    let _ = out.flush();
    Ok(())
}

/// Spawn a clipboard tool and pipe `text` into its stdin. Returns true on success.
fn run_clip_tool(tool: &str, args: &[&str], text: &str) -> bool {
    use std::process::{Command, Stdio};
    let mut child = match Command::new(tool)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Mouse handlers (called from the TUI event loop)
// ---------------------------------------------------------------------------

/// Map a mouse event to a transcript position, or `None` when the event is outside the
/// conversation pane (or there is no transcript yet).
fn mouse_to_selpos(state: &AppState, m: &MouseEvent) -> Option<SelPos> {
    let area = state.transcript_area?;
    if m.row < area.top() || m.row >= area.bottom() {
        return None;
    }
    if m.column < area.left() || m.column >= area.right() {
        return None;
    }
    // Absolute visual row = viewport-top row + local row inside the pane.
    let top_visual_row = state.max_scroll.saturating_sub(state.scroll);
    Some(SelPos {
        row: top_visual_row + (m.row - area.top()) as usize,
        col: (m.column - area.left()) as usize,
    })
}

/// Left-button down over the transcript: start a fresh selection anchor.
pub(crate) fn selection_mouse_down(state: &mut AppState, m: &MouseEvent) {
    let Some(pos) = mouse_to_selpos(state, m) else {
        return;
    };
    state.selection = Some(Selection {
        anchor: pos,
        ext: pos,
    });
}

/// Left-button drag: extend the selection from the anchor to the cursor.
pub(crate) fn selection_mouse_drag(state: &mut AppState, m: &MouseEvent) {
    let Some(pos) = mouse_to_selpos(state, m) else {
        return;
    };
    if let Some(sel) = state.selection.as_mut() {
        sel.ext = pos;
    } else {
        state.selection = Some(Selection {
            anchor: pos,
            ext: pos,
        });
    }
}

/// Left-button up: finalize the selection and attempt a silent clipboard copy.
pub(crate) fn selection_mouse_up(state: &mut AppState) {
    finalize_selection(state);
}

/// `Ctrl+Y` / `/copy`: manual copy of the current selection (retry path when the
/// automatic copy failed). No selection → gentle hint.
pub(crate) fn copy_selection_manual(state: &mut AppState) {
    match state.selection {
        None => {
            state.set_toast_status(
                "· nothing selected — drag with the mouse first",
                Duration::from_secs(3),
            );
        }
        Some(sel) if sel.is_empty() => {
            state.set_toast_status(
                "· selection is empty — drag to select text",
                Duration::from_secs(3),
            );
        }
        Some(_) => finalize_selection(state),
    }
}

/// Clear any active selection (Esc / session reset / `/clear`).
pub(crate) fn clear_selection(state: &mut AppState) {
    state.selection = None;
}

/// Shared tail of drag-up and manual copy: extract the selected text, attempt the
/// clipboard copy, and toast the outcome. Clipboard failure is never fatal;
/// the selection stays live so the user can retry with Ctrl+Y.
fn finalize_selection(state: &mut AppState) {
    let Some(area) = state.transcript_area else {
        return;
    };
    let width = area.width.max(1) as usize;
    let Some(text) = selected_text(state, width) else {
        return;
    };
    match copy_to_clipboard(&text) {
        Ok(()) => {
            let n = text.chars().count();
            state.set_toast_status(
                format!("✓ Copied {n} chars to clipboard"),
                Duration::from_secs(3),
            );
        }
        Err(e) => {
            state.set_toast_status(
                format!("⚠ Clipboard unavailable ({e}) — selection kept; Ctrl+Y to retry"),
                Duration::from_secs(5),
            );
        }
    }
}

/// Map a vertical row on the conversation scrollbar track to a `state.scroll` value.
fn scrub_scrollbar_to_row(state: &mut AppState, row: u16) {
    let Some(track) = state.scrollbar_area else {
        return;
    };
    if track.height <= 1 || state.max_scroll == 0 {
        state.scroll = 0;
        state.scroll_pos = 0.0;
        state.scroll_target = None;
        return;
    }
    let rel = row
        .saturating_sub(track.top())
        .min(track.height.saturating_sub(1)) as usize;
    let span = track.height.saturating_sub(1) as usize;
    // Top of track => oldest (`max_scroll`), bottom of track => latest (`0`).
    let top_visual_row = (rel * state.max_scroll + span / 2) / span;
    let next = state.max_scroll.saturating_sub(top_visual_row);
    state.scroll = next;
    state.scroll_pos = next as f32;
    state.scroll_target = None;
    state.last_scroll_at = Some(std::time::Instant::now());
    if next == 0 {
        state.ease.unread = 0;
    }
}

/// Handle one mouse event from the TUI event loop. Single clicks activate interactive
/// regions (scrollbar scrub, split tabs, expandable turns/tools, inline artifact mode toggles, URLs);
/// left-button drags perform scrollbar scrubbing or text selection & clipboard copy.
pub(crate) fn handle_mouse(state: &mut AppState, m: MouseEvent) {
    match m.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if state
                .scrollbar_area
                .is_some_and(|r| r.contains((m.column, m.row).into()))
            {
                state.scrollbar_dragging = true;
                state.selection = None;
                state.click_down_pos = None;
                scrub_scrollbar_to_row(state, m.row);
                return;
            }
            state.scrollbar_dragging = false;
            state.click_down_pos = Some((m.column, m.row));
            selection_mouse_down(state, &m);
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if state.scrollbar_dragging {
                scrub_scrollbar_to_row(state, m.row);
            } else {
                selection_mouse_drag(state, &m);
            }
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if state.scrollbar_dragging {
                state.scrollbar_dragging = false;
                return;
            }
            let was_click = state.click_down_pos == Some((m.column, m.row));
            state.click_down_pos = None;
            if was_click {
                state.selection = None;
                handle_single_click(state, m.column, m.row);
            } else {
                selection_mouse_up(state);
            }
        }
        _ => {}
    }
}

fn handle_single_click(state: &mut AppState, col: u16, row: u16) {
    if state
        .ease
        .jump
        .is_some_and(|r| r.contains((col, row).into()))
    {
        state.scroll_to_smooth(0);
        state.ease.unread = 0;
        return;
    }
    // 1. Split Pane tab clicks
    if state.split_pane.visible {
        for &(rect, tab) in &state.split_pane.tab_rects {
            if col >= rect.left() && col < rect.right() && row >= rect.top() && row < rect.bottom()
            {
                state.split_pane.tab = tab;
                state.split_pane.scroll_y = 0;
                state.split_pane.scroll_x = 0;
                return;
            }
        }
    }

    // 2. Transcript clickable rows (turn headers, individual tool rows, artifact headers, URLs)
    let hit = state
        .frame_hits
        .iter()
        .find(|(rect, _)| {
            col >= rect.left() && col < rect.right() && row >= rect.top() && row < rect.bottom()
        })
        .map(|(_, act)| act.clone());

    let Some(action) = hit else {
        return;
    };
    use crate::artifacts::inline::LineHitAction;
    match action {
        LineHitAction::ToggleTurn(msg_idx) => {
            if !state.expanded_turns.remove(&msg_idx) {
                state.expanded_turns.insert(msg_idx);
            }
        }
        LineHitAction::ToggleEffect(msg_idx, eff_idx) => {
            if !state.expanded_effects.remove(&(msg_idx, eff_idx)) {
                state.expanded_effects.insert((msg_idx, eff_idx));
            }
        }
        LineHitAction::ToggleArtifactMode(id, kind) => {
            let cur = state
                .inline_mode_overrides
                .get(&id)
                .copied()
                .unwrap_or_else(|| kind.default_view_mode());
            let next = cur.next_for(kind);
            state.inline_mode_overrides.insert(id, next);
            if next == crate::artifacts::ArtifactViewMode::Pixel {
                crate::artifacts::queue_inline_artifact_renders(state);
            }
        }
        LineHitAction::OpenUrl(url) => {
            let _ = copy_to_clipboard(&url);
            state.set_toast_status(
                format!("🔗 Copied link: {}", truncate_to_width(&url, 60)),
                Duration::from_secs(4),
            );
        }
        LineHitAction::ViewFile(path) => {
            if let Ok(item) = crate::artifacts::load_artifact_from_path(&path, None, None) {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                state.messages.push(Message {
                    role: Some(Role::Assistant),
                    attached_files: vec![crate::artifacts::AttachedFileRef {
                        path,
                        label: item.title,
                        name: fname,
                        size,
                    }],
                    ..Default::default()
                });
                state.enforce_message_cap();
                crate::artifacts::queue_inline_artifact_renders(state);
            }
        }
    }
}
