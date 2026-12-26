//! Pure-Rust structured HTML reader, Markdown document renderer, and numbered source viewer.

use crate::artifacts::{extract_title_tag, find_ascii_ci};
use crate::{display_width, lerp_rgb, sanitize_single_line, sanitize_terminal_text, Palette};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

/// Decode common HTML character entities and numeric codepoints (`&#NNN;`, `&#xHHH;`).
pub(crate) fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel_semi) = input[i + 1..].find(';') {
                if rel_semi <= 12 {
                    let entity = &input[i + 1..i + 1 + rel_semi];
                    if let Some(decoded) = decode_single_entity(entity) {
                        out.push_str(&decoded);
                        i += rel_semi + 2;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        let code = u32::from_str_radix(hex, 16).ok()?;
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    if let Some(dec) = entity.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    let mapped = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "mdash" => "--",
        "ndash" => "-",
        "hellip" => "...",
        "bull" => "•",
        "middot" => "·",
        "copy" => "(c)",
        "reg" => "(R)",
        "trade" => "TM",
        "rarr" => "->",
        "larr" => "<-",
        "uarr" => "^",
        "darr" => "v",
        "times" => "x",
        "divide" => "/",
        "check" => "✓",
        "cross" => "✗",
        _ => return None,
    };
    Some(mapped.to_string())
}

/// Strip `<script>`, `<style>`, `<noscript>`, `<template>`, and HTML comments.
fn strip_non_visible_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while i < html.len() {
        let rest = &html[i..];
        if rest.starts_with("<!--") {
            if let Some(end) = rest.find("-->") {
                i += end + 3;
                continue;
            }
            break;
        }
        if rest.starts_with('<') {
            let mut matched_skip = None;
            for (open_tag, close_tag) in [
                ("<script", b"</script>" as &[u8]),
                ("<style", b"</style>" as &[u8]),
                ("<noscript", b"</noscript>" as &[u8]),
                ("<template", b"</template>" as &[u8]),
            ] {
                if rest
                    .get(..open_tag.len())
                    .is_some_and(|tag| tag.eq_ignore_ascii_case(open_tag))
                    && rest
                        .as_bytes()
                        .get(open_tag.len())
                        .is_none_or(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
                {
                    matched_skip = Some(close_tag);
                    break;
                }
            }
            if let Some(close_tag) = matched_skip {
                if let Some(close_pos) = find_ascii_ci(html, close_tag, i + 1) {
                    i = close_pos + close_tag.len();
                } else {
                    break;
                }
                continue;
            }
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn extract_attr(tag_body: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let pos = find_ascii_ci(tag_body, needle.to_ascii_lowercase().as_bytes(), 0)?;
    let after = tag_body[pos + needle.len()..].trim_start();
    if let Some(stripped) = after.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(decode_html_entities(&stripped[..end]))
    } else if let Some(stripped) = after.strip_prefix('\'') {
        let end = stripped.find('\'')?;
        Some(decode_html_entities(&stripped[..end]))
    } else {
        let val = after.split_whitespace().next()?;
        Some(decode_html_entities(val))
    }
}

#[derive(Debug, Clone)]
struct StyledRun {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
}

/// Render an HTML document or snippet into structured, theme-styled terminal lines.
pub(crate) fn render_html_reader(html: &str, max_width: usize, pal: Palette) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let width = max_width.max(24);

    if let Some(title) = extract_title_tag(html) {
        lines.push(Line::from(vec![
            Span::styled(" ◆ ", Style::default().fg(pal.accent)),
            Span::styled(
                title,
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(Span::styled(
            "─".repeat(width.min(72)),
            Style::default().fg(pal.border),
        )));
        lines.push(Line::from(""));
    }

    let cleaned = strip_non_visible_html(html);
    let mut runs: Vec<StyledRun> = Vec::new();
    let mut bold_depth = 0usize;
    let mut italic_depth = 0usize;
    let mut code_depth = 0usize;
    let mut pre_depth = 0usize;
    let mut quote_depth = 0usize;
    let mut heading_level: Option<u8> = None;
    let mut link_href: Option<String> = None;
    let mut list_stack: Vec<(bool, usize)> = Vec::new(); // (ordered, counter)
    let mut in_table = false;
    let mut table_rows: Vec<(bool, Vec<String>)> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_row_is_header = false;
    let mut current_cell: Option<String> = None;
    let mut in_svg = false;
    let mut svg_count = 0usize;
    let mut canvas_count = 0usize;

    let flush_runs = |lines: &mut Vec<Line<'static>>,
                      runs: &mut Vec<StyledRun>,
                      heading: Option<u8>,
                      quote_depth: usize,
                      pal: Palette| {
        if runs.is_empty() {
            return;
        }
        let combined: String = runs.iter().map(|r| r.text.as_str()).collect();
        let trimmed = combined.trim();
        if trimmed.is_empty() {
            runs.clear();
            return;
        }
        if let Some(lvl) = heading {
            if !lines.is_empty() {
                lines.push(Line::from(""));
            }
            let text = sanitize_single_line(trimmed);
            let chars: Vec<char> = text.chars().collect();
            let denom = chars.len().saturating_sub(1).max(1) as f32;
            let mut spans = vec![Span::raw(" ")];
            for (idx, ch) in chars.into_iter().enumerate() {
                let fg = if lvl <= 2 {
                    lerp_rgb(pal.accent, pal.secondary, idx as f32 / denom)
                } else {
                    pal.accent
                };
                spans.push(Span::styled(
                    ch.to_string(),
                    Style::default().fg(fg).add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::from(spans));
            if lvl == 1 {
                lines.push(Line::from(Span::styled(
                    format!(" {}", "━".repeat(display_width(&text).min(64))),
                    Style::default().fg(pal.border),
                )));
            }
            runs.clear();
            return;
        }

        let mut spans: Vec<Span<'static>> = Vec::new();
        if quote_depth > 0 {
            spans.push(Span::styled(
                format!(" {} ", "▎".repeat(quote_depth.min(3))),
                Style::default().fg(pal.accent),
            ));
        } else {
            spans.push(Span::raw(" "));
        }
        for r in runs.drain(..) {
            let mut st = if r.code {
                Style::default().fg(pal.code_fg).bg(pal.code_bg)
            } else if r.link {
                Style::default()
                    .fg(pal.tir)
                    .add_modifier(Modifier::UNDERLINED)
            } else if quote_depth > 0 {
                Style::default()
                    .fg(pal.muted)
                    .add_modifier(Modifier::ITALIC)
            } else {
                Style::default().fg(pal.text)
            };
            if r.bold {
                st = st.add_modifier(Modifier::BOLD);
            }
            if r.italic {
                st = st.add_modifier(Modifier::ITALIC);
            }
            spans.push(Span::styled(sanitize_single_line(&r.text), st));
        }
        lines.push(Line::from(spans));
    };

    let mut i = 0usize;
    let bytes = cleaned.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = cleaned[i + 1..].find('>') else {
                break;
            };
            let raw_tag = cleaned[i + 1..i + 1 + rel_end].trim();
            i += rel_end + 2;

            if raw_tag.is_empty() || raw_tag.starts_with('!') || raw_tag.starts_with('?') {
                continue;
            }
            let is_close = raw_tag.starts_with('/');
            let body = raw_tag.trim_start_matches('/').trim_end_matches('/').trim();
            let tag_name = body
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            if in_svg {
                if is_close && tag_name == "svg" {
                    in_svg = false;
                }
                continue;
            }

            if !is_close {
                match tag_name.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        heading_level = tag_name[1..].parse::<u8>().ok();
                    }
                    "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "nav" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                    }
                    "br" => {
                        if let Some(cell) = current_cell.as_mut() {
                            cell.push(' ');
                        } else {
                            flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        }
                    }
                    "hr" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        lines.push(Line::from(Span::styled(
                            format!(" {}", "─".repeat(width.saturating_sub(2).min(64))),
                            Style::default().fg(pal.border),
                        )));
                    }
                    "ul" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        list_stack.push((false, 0));
                    }
                    "ol" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        list_stack.push((true, 0));
                    }
                    "li" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        let indent = "  ".repeat(list_stack.len().saturating_sub(1).min(4));
                        let bullet = if let Some((ordered, count)) = list_stack.last_mut() {
                            if *ordered {
                                *count += 1;
                                format!("{indent}{count}. ")
                            } else {
                                format!("{indent}• ")
                            }
                        } else {
                            "• ".to_string()
                        };
                        runs.push(StyledRun {
                            text: bullet,
                            bold: true,
                            italic: false,
                            code: false,
                            link: false,
                        });
                    }
                    "blockquote" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        quote_depth += 1;
                    }
                    "strong" | "b" => bold_depth += 1,
                    "em" | "i" => italic_depth += 1,
                    "code" | "kbd" | "samp" => code_depth += 1,
                    "pre" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        pre_depth += 1;
                        lines.push(Line::from(Span::styled(
                            " ┌─ code",
                            Style::default().fg(pal.dim),
                        )));
                    }
                    "a" => {
                        link_href = extract_attr(body, "href");
                    }
                    "img" => {
                        let alt = extract_attr(body, "alt")
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "image".to_string());
                        let src = extract_attr(body, "src").unwrap_or_default();
                        let badge = if src.is_empty() || src.starts_with("data:") {
                            format!("[IMG: {alt}]")
                        } else {
                            format!("[IMG: {alt} ({src})]")
                        };
                        runs.push(StyledRun {
                            text: badge,
                            bold: false,
                            italic: true,
                            code: true,
                            link: false,
                        });
                    }
                    "svg" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        svg_count += 1;
                        if !raw_tag.ends_with('/') {
                            in_svg = true;
                        }
                        lines.push(Line::from(Span::styled(
                            format!(" [Embedded SVG #{svg_count} - switch to Pixel mode (1) to view rendered graphic]"),
                            Style::default().fg(pal.tir).add_modifier(Modifier::ITALIC),
                        )));
                    }
                    "canvas" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        canvas_count += 1;
                        lines.push(Line::from(Span::styled(
                            format!(" [HTML Canvas #{canvas_count} - switch to Pixel mode (1) to view rendered output]"),
                            Style::default().fg(pal.tir).add_modifier(Modifier::ITALIC),
                        )));
                    }
                    "table" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        in_table = true;
                        table_rows.clear();
                    }
                    "tr" if in_table => {
                        current_row.clear();
                        current_row_is_header = false;
                    }
                    "th" if in_table => {
                        current_row_is_header = true;
                        current_cell = Some(String::new());
                    }
                    "td" if in_table => {
                        current_cell = Some(String::new());
                    }
                    _ => {}
                }
            } else {
                match tag_name.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        heading_level = None;
                    }
                    "p" | "div" | "section" | "article" | "li" | "header" | "footer" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        if tag_name == "p" {
                            lines.push(Line::from(""));
                        }
                    }
                    "ul" | "ol" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        list_stack.pop();
                        lines.push(Line::from(""));
                    }
                    "blockquote" => {
                        flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
                        quote_depth = quote_depth.saturating_sub(1);
                    }
                    "strong" | "b" => bold_depth = bold_depth.saturating_sub(1),
                    "em" | "i" => italic_depth = italic_depth.saturating_sub(1),
                    "code" | "kbd" | "samp" => code_depth = code_depth.saturating_sub(1),
                    "pre" => {
                        pre_depth = pre_depth.saturating_sub(1);
                        lines.push(Line::from(Span::styled(
                            " └─",
                            Style::default().fg(pal.dim),
                        )));
                    }
                    "a" => {
                        if let Some(href) = link_href.take() {
                            if !href.is_empty() && !href.starts_with('#') {
                                runs.push(StyledRun {
                                    text: format!(" ({href})"),
                                    bold: false,
                                    italic: true,
                                    code: false,
                                    link: false,
                                });
                            }
                        }
                    }
                    "th" | "td" if in_table => {
                        if let Some(cell) = current_cell.take() {
                            current_row.push(collapse_ws(&cell));
                        }
                    }
                    "tr" if in_table => {
                        if let Some(cell) = current_cell.take() {
                            current_row.push(collapse_ws(&cell));
                        }
                        if !current_row.is_empty() {
                            table_rows
                                .push((current_row_is_header, std::mem::take(&mut current_row)));
                        }
                    }
                    "table" if in_table => {
                        in_table = false;
                        render_unicode_table(&table_rows, width.saturating_sub(2), pal, &mut lines);
                        table_rows.clear();
                        lines.push(Line::from(""));
                    }
                    _ => {}
                }
            }
        } else {
            let next_tag = cleaned[i..].find('<').map(|o| i + o).unwrap_or(bytes.len());
            let raw_text = &cleaned[i..next_tag];
            i = next_tag;
            if in_svg {
                continue;
            }
            let decoded = decode_html_entities(raw_text);
            if pre_depth > 0 {
                let clean_pre = sanitize_terminal_text(&decoded);
                for pre_line in clean_pre.split('\n') {
                    lines.push(Line::from(vec![
                        Span::styled(" │ ", Style::default().fg(pal.dim)),
                        Span::styled(
                            pre_line.to_string(),
                            Style::default().fg(pal.code_fg).bg(pal.code_bg),
                        ),
                    ]));
                }
            } else if let Some(cell) = current_cell.as_mut() {
                cell.push_str(&decoded);
            } else {
                let collapsed = collapse_ws_preserve_edges(&decoded);
                if !collapsed.is_empty() && !(collapsed == " " && runs.is_empty()) {
                    runs.push(StyledRun {
                        text: collapsed,
                        bold: bold_depth > 0,
                        italic: italic_depth > 0,
                        code: code_depth > 0,
                        link: link_href.is_some(),
                    });
                }
            }
        }
    }

    flush_runs(&mut lines, &mut runs, heading_level, quote_depth, pal);
    if !table_rows.is_empty() {
        render_unicode_table(&table_rows, width.saturating_sub(2), pal, &mut lines);
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            " (HTML document contains no visible text; press [1] for Pixel view or [3] for Source.)",
            Style::default().fg(pal.muted).add_modifier(Modifier::ITALIC),
        )));
    }
    lines
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collapse_ws_preserve_edges(s: &str) -> String {
    let lead = s.chars().next().is_some_and(char::is_whitespace);
    let trail = s.chars().last().is_some_and(char::is_whitespace);
    let core = collapse_ws(s);
    if core.is_empty() {
        if lead || trail {
            " ".to_string()
        } else {
            String::new()
        }
    } else {
        let mut out = String::new();
        if lead {
            out.push(' ');
        }
        out.push_str(&core);
        if trail {
            out.push(' ');
        }
        out
    }
}

/// Render a table `(is_header, cells)` using clean Unicode box-drawing borders.
/// Cells are plain text. Long cells wrap inside their column.
pub(crate) fn render_unicode_table(
    rows: &[(bool, Vec<String>)],
    max_width: usize,
    pal: Palette,
    out: &mut Vec<Line<'static>>,
) {
    render_table(rows, max_width, pal, out, false);
}

/// Same as `render_unicode_table`, with inline Markdown (code, bold, links)
/// rendered inside each cell.
pub(crate) fn render_markdown_table(
    rows: &[(bool, Vec<String>)],
    max_width: usize,
    pal: Palette,
    out: &mut Vec<Line<'static>>,
) {
    render_table(rows, max_width, pal, out, true);
}

fn render_table(
    rows: &[(bool, Vec<String>)],
    max_width: usize,
    pal: Palette,
    out: &mut Vec<Line<'static>>,
    inline_markdown: bool,
) {
    if rows.is_empty() {
        return;
    }
    let cols = rows.iter().map(|(_, r)| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    // Style every cell first so column widths are measured on what is shown.
    let styled: Vec<Vec<Vec<Span<'static>>>> = rows
        .iter()
        .map(|(is_hdr, cells)| {
            (0..cols)
                .map(|c| {
                    let clean = sanitize_single_line(cells.get(c).map_or("", String::as_str));
                    let spans = if inline_markdown {
                        crate::markdown::render_inline_md(&clean, pal)
                    } else {
                        vec![Span::styled(clean, Style::default().fg(pal.text))]
                    };
                    if !*is_hdr {
                        return spans;
                    }
                    spans
                        .into_iter()
                        .map(|sp| {
                            let st = if sp.style.bg.is_some() {
                                sp.style
                            } else {
                                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD)
                            };
                            Span::styled(sp.content, st)
                        })
                        .collect()
                })
                .collect()
        })
        .collect();
    let cell_width = |spans: &[Span<'static>]| {
        spans
            .iter()
            .map(|s| display_width(&s.content))
            .sum::<usize>()
    };
    let mut widths = vec![3usize; cols];
    for row in &styled {
        for (c, cell) in row.iter().enumerate() {
            widths[c] = widths[c].max(cell_width(cell));
        }
    }
    // Too wide for the pane: narrow the widest column one step at a time, so
    // short columns stay whole and only long cells wrap.
    // One leading blank, a seam per column plus one, and a blank each side of a cell.
    let chrome = cols * 3 + 2;
    let floor = 4usize;
    while widths.iter().sum::<usize>() + chrome > max_width {
        let Some((widest, &w)) = widths.iter().enumerate().max_by_key(|(_, &w)| w) else {
            break;
        };
        if w <= floor {
            break;
        }
        widths[widest] = w - 1;
    }

    let seam = Style::default().fg(pal.border);
    let make_border = |left: &str, mid: &str, right: &str| -> Line<'static> {
        let mut s = String::from(" ");
        s.push_str(left);
        for (i, &w) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            s.push_str(if i + 1 == widths.len() { right } else { mid });
        }
        Line::from(Span::styled(s, seam))
    };

    out.push(make_border("┌", "┬", "┐"));
    for (row_idx, row) in styled.into_iter().enumerate() {
        let is_hdr = rows[row_idx].0;
        let wrapped: Vec<Vec<Line<'static>>> = row
            .into_iter()
            .zip(&widths)
            .map(|(cell, &w)| crate::wrap::hanging_rows(&Line::from(cell), w))
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for r in 0..height {
            let mut spans: Vec<Span<'static>> = vec![Span::raw(" "), Span::styled("│", seam)];
            for (cell_rows, &w) in wrapped.iter().zip(&widths) {
                spans.push(Span::raw(" "));
                let mut used = 0usize;
                if let Some(line) = cell_rows.get(r) {
                    for sp in &line.spans {
                        used += display_width(&sp.content);
                        spans.push(sp.clone());
                    }
                }
                spans.push(Span::raw(" ".repeat(w.saturating_sub(used) + 1)));
                spans.push(Span::styled("│", seam));
            }
            out.push(Line::from(spans));
        }
        if is_hdr && row_idx + 1 < rows.len() {
            out.push(make_border("├", "┼", "┤"));
        }
    }
    out.push(make_border("└", "┴", "┘"));
}

pub(crate) fn pad_or_clip(s: &str, width: usize) -> String {
    let clean = sanitize_single_line(s);
    let w = display_width(&clean);
    if w <= width {
        format!("{clean}{}", " ".repeat(width - w))
    } else if width <= 1 {
        "…".to_string()
    } else {
        let mut out = String::new();
        let mut used = 0usize;
        for ch in clean.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + cw > width - 1 {
                break;
            }
            out.push(ch);
            used += cw;
        }
        out.push('…');
        while display_width(&out) < width {
            out.push(' ');
        }
        out
    }
}

/// Render a Markdown document with Unicode box tables, headings, lists, and code fences.
pub(crate) fn render_markdown_document(
    md: &str,
    max_width: usize,
    pal: Palette,
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let normalized = md.replace("\r\n", "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    let mut i = 0usize;
    let mut in_code = false;

    while i < raw_lines.len() {
        let raw = raw_lines[i];
        let trimmed = raw.trim();

        if let Some(rest) = trimmed.strip_prefix("```") {
            if !in_code {
                in_code = true;
                let lang = rest.trim();
                let hdr = if lang.is_empty() {
                    " ┌─ code".to_string()
                } else {
                    format!(" ┌─ {lang}")
                };
                out.push(Line::from(Span::styled(hdr, Style::default().fg(pal.dim))));
            } else {
                in_code = false;
                out.push(Line::from(Span::styled(
                    " └─",
                    Style::default().fg(pal.dim),
                )));
            }
            i += 1;
            continue;
        }

        if in_code {
            out.push(Line::from(vec![
                Span::styled(" │ ", Style::default().fg(pal.dim)),
                Span::styled(
                    sanitize_single_line(raw),
                    Style::default().fg(pal.code_fg).bg(pal.code_bg),
                ),
            ]));
            i += 1;
            continue;
        }

        // Markdown pipe table detection
        if trimmed.starts_with('|')
            && i + 1 < raw_lines.len()
            && is_md_table_sep(raw_lines[i + 1].trim())
        {
            let mut table: Vec<(bool, Vec<String>)> = Vec::new();
            table.push((true, parse_md_table_row(trimmed)));
            i += 2;
            while i < raw_lines.len() && raw_lines[i].trim().starts_with('|') {
                table.push((false, parse_md_table_row(raw_lines[i].trim())));
                i += 1;
            }
            render_unicode_table(&table, max_width.saturating_sub(2), pal, &mut out);
            continue;
        }

        if trimmed.is_empty() {
            out.push(Line::from(""));
            i += 1;
            continue;
        }

        if let Some(h) = trimmed
            .strip_prefix("#### ")
            .or_else(|| trimmed.strip_prefix("### "))
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            let is_h1 = trimmed.starts_with("# ");
            let clean = sanitize_single_line(h);
            let chars: Vec<char> = clean.chars().collect();
            let denom = chars.len().saturating_sub(1).max(1) as f32;
            let mut spans = vec![Span::raw(" ")];
            for (idx, ch) in chars.into_iter().enumerate() {
                let fg = lerp_rgb(pal.accent, pal.secondary, idx as f32 / denom);
                spans.push(Span::styled(
                    ch.to_string(),
                    Style::default().fg(fg).add_modifier(Modifier::BOLD),
                ));
            }
            out.push(Line::from(spans));
            if is_h1 {
                out.push(Line::from(Span::styled(
                    format!(" {}", "━".repeat(display_width(&clean).min(64))),
                    Style::default().fg(pal.border),
                )));
            }
            i += 1;
            continue;
        }

        if let Some(q) = trimmed.strip_prefix("> ") {
            out.push(Line::from(vec![
                Span::styled(" ▎ ", Style::default().fg(pal.accent)),
                Span::styled(
                    sanitize_single_line(q),
                    Style::default()
                        .fg(pal.muted)
                        .add_modifier(Modifier::ITALIC),
                ),
            ]));
            i += 1;
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            out.push(Line::from(Span::styled(
                format!(" {}", "─".repeat(max_width.saturating_sub(4).min(64))),
                Style::default().fg(pal.border),
            )));
            i += 1;
            continue;
        }

        let mut spans = vec![Span::raw(" ")];
        spans.extend(crate::markdown::render_inline_md(raw, pal));
        out.push(Line::from(spans));
        i += 1;
    }

    out
}

fn is_md_table_sep(trimmed: &str) -> bool {
    if !trimmed.contains('-') {
        return false;
    }
    trimmed
        .chars()
        .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn parse_md_table_row(trimmed: &str) -> Vec<String> {
    trimmed
        .trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

/// Numbered source view with token-level syntax highlighting.
pub(crate) fn render_source_lines(
    code: &str,
    lang: Option<&str>,
    pal: Palette,
) -> Vec<Line<'static>> {
    let clean = sanitize_terminal_text(code);
    let raw_lines: Vec<&str> = clean.split('\n').collect();
    let num_w = raw_lines.len().max(1).to_string().len().max(3);
    let lang_str = lang.unwrap_or("");

    raw_lines
        .into_iter()
        .enumerate()
        .map(|(idx, line)| {
            let mut spans = vec![
                Span::styled(
                    format!(" {:>num_w$} ", idx + 1),
                    Style::default().fg(pal.dim),
                ),
                Span::styled("│ ", Style::default().fg(pal.border)),
            ];
            spans.extend(crate::syntax::highlight_code_line(line, lang_str, pal));
            Line::from(spans)
        })
        .collect()
}
