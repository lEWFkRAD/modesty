//! Transcript word wrap with a hanging indent.
//!
//! A long transcript line continues under its own text instead of falling back
//! to the pane's left edge: list items continue under the item text, quotes
//! and code rows keep their rail, and prose keeps the reply indent.
//!
//! This is the single wrap implementation for the conversation pane. The
//! renderer paints `hanging_rows`, and row accounting, selection and link hit
//! testing read `hanging_row_texts` or `hanging_row_count`, so they agree.

use crate::display_width;
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

/// One grapheme of a line with the style of the span it came from.
struct Cell {
    text: String,
    style: Style,
    width: usize,
}

impl Cell {
    fn is_space(&self) -> bool {
        self.text.chars().all(char::is_whitespace)
    }

    fn is(&self, s: &str) -> bool {
        self.text == s
    }
}

fn cells_of(line: &Line<'_>) -> Vec<Cell> {
    let mut cells = Vec::new();
    for span in &line.spans {
        for g in span.content.graphemes(true) {
            cells.push(Cell {
                text: g.to_string(),
                style: span.style,
                width: display_width(g),
            });
        }
    }
    cells
}

fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| display_width(&s.content)).sum()
}

fn owned_line(line: &Line<'_>) -> Line<'static> {
    let spans: Vec<Span<'static>> = line
        .spans
        .iter()
        .map(|s| Span::styled(s.content.to_string(), s.style))
        .collect();
    let mut out = Line::from(spans);
    out.style = line.style;
    out.alignment = line.alignment;
    out
}

/// Rails that run down the left of a block and repeat on continuation rows.
fn is_rail(cell: &Cell) -> bool {
    cell.is("│") || cell.is("▎")
}

/// Single-glyph markers that open a reply, a note or a list item.
fn is_marker(cell: &Cell) -> bool {
    ["✦", "✧", "·", "•", "-", "*", "◆"]
        .iter()
        .any(|m| cell.is(m))
}

/// Number of leading cells that form the line's lead-in (indent, rail, list
/// marker), and whether a rail inside it repeats on continuation rows.
fn lead_in(cells: &[Cell]) -> (usize, bool) {
    let space_at = |i: usize| cells.get(i).is_some_and(Cell::is_space);
    let skip_spaces = |mut i: usize| {
        while space_at(i) {
            i += 1;
        }
        i
    };
    let mut i = skip_spaces(0);
    let mut keep_rail = false;
    for _ in 0..3 {
        let Some(cell) = cells.get(i) else { break };
        if is_rail(cell) && space_at(i + 1) {
            // A rail at the pane edge marks one message; an indented rail
            // belongs to a block (quote, code, reasoning) and repeats.
            if i > 0 {
                keep_rail = true;
            }
            i = skip_spaces(i + 1);
            if cell.is("│") {
                // Inside a code or output block only its own indent follows.
                break;
            }
            continue;
        }
        if is_marker(cell) && space_at(i + 1) {
            i = skip_spaces(i + 1);
            continue;
        }
        // Task checkbox: `[ ] ` or `[x] `.
        if cell.is("[")
            && cells.get(i + 2).is_some_and(|c| c.is("]"))
            && cells
                .get(i + 1)
                .is_some_and(|c| c.is(" ") || c.is("x") || c.is("X"))
            && space_at(i + 3)
        {
            i = skip_spaces(i + 3);
            continue;
        }
        // Ordered list number: up to four digits, a dot and a space.
        let digits = cells[i..]
            .iter()
            .take_while(|c| c.text.len() == 1 && c.text.as_bytes()[0].is_ascii_digit())
            .count();
        if (1..=4).contains(&digits)
            && cells.get(i + digits).is_some_and(|c| c.is("."))
            && space_at(i + digits + 1)
        {
            i = skip_spaces(i + digits + 1);
            continue;
        }
        break;
    }
    (i, keep_rail)
}

fn push_cell(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    match spans.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(text),
        _ => spans.push(Span::styled(text.to_string(), style)),
    }
}

/// Word-wrap `line` to `width` columns. Continuation rows are indented to the
/// start of the line's own text. A line that already fits comes back unchanged.
pub(crate) fn hanging_rows(line: &Line<'_>, width: usize) -> Vec<Line<'static>> {
    if width == 0 || line_width(line) <= width {
        return vec![owned_line(line)];
    }
    let cells = cells_of(line);
    let (mut lead, keep_rail) = lead_in(&cells);
    let mut lead_w: usize = cells[..lead].iter().map(|c| c.width).sum();
    // A lead-in that eats half the pane leaves no room to read; wrap flat.
    if lead_w * 2 > width {
        lead = 0;
        lead_w = 0;
    }
    let room = width - lead_w;

    // Continuation rows repeat the lead-in as blanks, keeping any block rail.
    let mut hang: Vec<Span<'static>> = Vec::new();
    for cell in &cells[..lead] {
        if keep_rail && is_rail(cell) {
            push_cell(&mut hang, &cell.text, cell.style);
        } else {
            push_cell(&mut hang, &" ".repeat(cell.width), Style::default());
        }
    }

    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    for cell in &cells[..lead] {
        push_cell(&mut cur, &cell.text, cell.style);
    }
    let mut col = 0usize;
    // Whether the open row holds anything beyond its lead-in.
    let mut open = false;
    // Whitespace seen since the last word. It is painted only when the next
    // word lands on the same row, so no row ends in trailing blanks.
    let mut gap: &[Cell] = &[];
    let body = &cells[lead..];
    let mut i = 0usize;
    while i < body.len() {
        let is_ws = body[i].is_space();
        let mut end = i + 1;
        while end < body.len() && body[end].is_space() == is_ws {
            end += 1;
        }
        let chunk = &body[i..end];
        i = end;
        let w: usize = chunk.iter().map(|c| c.width).sum();
        if is_ws {
            gap = chunk;
            continue;
        }
        if w == 0 {
            // Zero-width graphemes ride along with the current row.
            for c in chunk {
                push_cell(&mut cur, &c.text, c.style);
            }
            continue;
        }
        let gap_w: usize = gap.iter().map(|c| c.width).sum();
        if col > 0 && col + gap_w + w > room {
            rows.push(std::mem::replace(&mut cur, hang.clone()));
            col = 0;
        } else {
            col += gap_w;
            for c in gap {
                push_cell(&mut cur, &c.text, c.style);
            }
        }
        gap = &[];
        open = true;
        if w <= room {
            col += w;
            for c in chunk {
                push_cell(&mut cur, &c.text, c.style);
            }
        } else {
            // A word longer than the row breaks between graphemes.
            for c in chunk {
                let gw = c.width.min(room);
                if gw > 0 && col > 0 && col + gw > room {
                    rows.push(std::mem::replace(&mut cur, hang.clone()));
                    col = 0;
                }
                col += gw;
                push_cell(&mut cur, &c.text, c.style);
            }
        }
    }
    if open || rows.is_empty() {
        rows.push(cur);
    }

    rows.into_iter()
        .map(|spans| {
            let mut out = Line::from(spans);
            out.style = line.style;
            out.alignment = line.alignment;
            out
        })
        .collect()
}

/// Plain text of each visual row of `line`, exactly as `hanging_rows` paints it.
pub(crate) fn hanging_row_texts(line: &Line<'_>, width: usize) -> Vec<String> {
    hanging_rows(line, width)
        .iter()
        .map(|row| row.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

/// Number of visual rows `line` takes in the conversation pane.
pub(crate) fn hanging_row_count(line: &Line<'_>, width: usize) -> usize {
    if width == 0 || line_width(line) <= width {
        return 1;
    }
    hanging_rows(line, width).len()
}
