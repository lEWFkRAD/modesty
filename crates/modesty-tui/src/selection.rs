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

/// A visual row of the wrapped transcript.
struct VisualRow {
    text: String,
}

/// Word-wrap one logical conversation line into visual rows at `width`,
/// mirroring `wrapped_line_rows` exactly so selection coordinates line up
/// with what the renderer actually painted.
fn visual_rows_of_line(line: &Line<'_>, width: usize) -> Vec<VisualRow> {
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    if width == 0 {
        return vec![VisualRow { text }];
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
            rows.push(VisualRow {
                text: std::mem::take(&mut cur),
            });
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
                    rows.push(VisualRow {
                        text: std::mem::take(&mut cur),
                    });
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
        rows.push(VisualRow { text: cur });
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
    let lines = build_conversation_lines(state);
    // Each `VisualRow` is exactly one visual (wrapped) row of the transcript, so the
    // absolute row counter advances by one per visual row — never by the row's width.
    let mut abs_row = 0usize;
    let mut picked: Vec<String> = Vec::new();
    'outer: for line in &lines {
        for vr in visual_rows_of_line(line, width) {
            if abs_row > end.row {
                break 'outer;
            }
            if abs_row >= start.row {
                let cs = if abs_row == start.row { start.col } else { 0 };
                let ce = if abs_row == end.row { end.col + 1 } else { usize::MAX };
                picked.push(slice_row_cols(&vr.text, cs, ce));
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
/// readable on top — so the selection blends into the established palette
/// (charcoal seam on Brand, anodized seam on Signal, synth grid on Terminal, …)
///instead of flashing a bright accent block. Falls back to terminal REVERSED
/// when the palette has no truecolor border (monochrome / NO_COLOR).
pub(crate) fn selection_style(pal: &Palette) -> Style {
    match rgb_of(pal.border) {
        Some(_) => Style::default().bg(pal.border).fg(pal.text),
        None => Style::default().add_modifier(Modifier::REVERSED),
    }
}

/// Paint the active selection onto the frame buffer with `style` (see `selection_style`).
/// Rows outside the viewport are clipped away. `top_visual_row` is the
/// absolute transcript row at the top of the viewport; `first_idx`/`prefix_rows` locate
/// where the visible slice starts in the full line list (the renderer's viewport slice).
pub fn paint_selection_highlight(
    f: &mut ratatui::Frame<'_>,
    msg_area: Rect,
    lines: &[Line<'static>],
    row_counts: &[usize],
    top_visual_row: usize,
    sel: (SelPos, SelPos),
    style: Style,
) {
    if sel.0 == sel.1 || lines.is_empty() {
        return;
    }
    // Order the endpoints so an upward drag (anchor below ext) highlights identically
    // to a downward one — `selected_text` orders too, keeping copy and highlight in sync.
    let (mut start, mut end) = sel;
    if (start.row, start.col) > (end.row, end.col) {
        std::mem::swap(&mut start, &mut end);
    }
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

    // Absolute transcript row of each logical line's first visual row, per the
    // renderer's row accounting (precomputed once — no per-line rescan).
    let mut line_abs: Vec<usize> = Vec::with_capacity(row_counts.len() + 1);
    let mut acc = 0usize;
    for &rc in row_counts {
        line_abs.push(acc);
        acc += rc;
    }

    let mut abs_row = line_abs[first_idx];
    for li in first_idx..lines.len() {
        if abs_row > end.row {
            break;
        }
        for _vr in visual_rows_of_line(&lines[li], width) {
            if abs_row >= start.row && abs_row <= end.row {
                let cs = if abs_row == start.row { start.col } else { 0 };
                let ce = if abs_row == end.row { end.col + 1 } else { usize::MAX };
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
        // Defensive: keep aligned with the renderer's row accounting even if the wrap
        // produced a different number of rows than expected.
        abs_row = abs_row.max(line_abs[li] + row_counts[li]);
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
            if run_clip_tool("wl-copy", &["-l", "text/plain"], text) {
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

    // 2. OSC 52 escape sequence — the one clipboard path that works inside tmux/ssh and most modern
    //    terminals. Terminals without support simply ignore it.
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\x1b]52;c;{encoded}\x07");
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
    state.selection = Some(Selection { anchor: pos, ext: pos });
}

/// Left-button drag: extend the selection from the anchor to the cursor.
pub(crate) fn selection_mouse_drag(state: &mut AppState, m: &MouseEvent) {
    let Some(pos) = mouse_to_selpos(state, m) else {
        return;
    };
    if let Some(sel) = state.selection.as_mut() {
        sel.ext = pos;
    } else {
        state.selection = Some(Selection { anchor: pos, ext: pos });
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
/// clipboard copy, and toast the outcome. Clipboard failure is never fatal —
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

/// Handle one mouse event from the TUI event loop. Scroll events are handled by the caller
/// (modal/pending branches keep their own scroll behavior); this function only deals with
/// left-button selection over the transcript.
pub(crate) fn handle_mouse(state: &mut AppState, m: MouseEvent) {
    match m.kind {
        MouseEventKind::Down(MouseButton::Left) => selection_mouse_down(state, &m),
        MouseEventKind::Drag(MouseButton::Left) => selection_mouse_drag(state, &m),
        MouseEventKind::Up(MouseButton::Left) => selection_mouse_up(state),
        _ => {}
    }
}