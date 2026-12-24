use crate::*;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::time::Instant;
use unicode_width::UnicodeWidthChar;

// ---------------------------------------------------------------------------
// Terminal Markdown Renderer
// ---------------------------------------------------------------------------

pub(crate) fn render_inline_md(s: &str, pal: Palette) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;

    let flush = |cur: &mut String, spans: &mut Vec<Span<'static>>| {
        if !cur.is_empty() {
            spans.push(Span::styled(
                std::mem::take(cur),
                Style::default().fg(pal.text),
            ));
        }
    };

    while i < chars.len() {
        // Inline `code`
        if chars[i] == '`' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '`') {
                flush(&mut cur, &mut spans);
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                spans.push(Span::styled(
                    format!(" {inner} "),
                    Style::default().fg(pal.code_fg).bg(pal.code_bg),
                ));
                i += rel_end + 2;
                continue;
            }
        }
        // **bold**
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            let rest = &chars[i + 2..];
            if let Some(pos) = rest.windows(2).position(|w| w == ['*', '*']) {
                if pos > 0 {
                    flush(&mut cur, &mut spans);
                    let inner: String = rest[..pos].iter().collect();
                    spans.push(Span::styled(
                        inner,
                        Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                    ));
                    i += pos + 4;
                    continue;
                }
            }
        }
        // ~~strikethrough~~
        if i + 1 < chars.len() && chars[i] == '~' && chars[i + 1] == '~' {
            let rest = &chars[i + 2..];
            if let Some(pos) = rest.windows(2).position(|w| w == ['~', '~']) {
                if pos > 0 {
                    flush(&mut cur, &mut spans);
                    let inner: String = rest[..pos].iter().collect();
                    spans.push(Span::styled(
                        inner,
                        Style::default()
                            .fg(pal.dim)
                            .add_modifier(Modifier::CROSSED_OUT),
                    ));
                    i += pos + 4;
                    continue;
                }
            }
        }
        // *italic* (single asterisk, non-space inner bounds)
        if chars[i] == '*'
            && chars
                .get(i + 1)
                .is_some_and(|c| !c.is_whitespace() && *c != '*')
        {
            if let Some(rel_end) = chars[i + 1..]
                .iter()
                .position(|&c| c == '*')
                .filter(|&p| p > 0 && !chars[i + p].is_whitespace())
            {
                flush(&mut cur, &mut spans);
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                spans.push(Span::styled(
                    inner,
                    Style::default().fg(pal.text).add_modifier(Modifier::ITALIC),
                ));
                i += rel_end + 2;
                continue;
            }
        }
        // [label](url)
        if chars[i] == '[' {
            if let Some(close_br) = chars[i + 1..].iter().position(|&c| c == ']') {
                let after_br = i + 1 + close_br + 1;
                if chars.get(after_br) == Some(&'(') {
                    if let Some(close_par) = chars[after_br + 1..].iter().position(|&c| c == ')') {
                        let label: String = chars[i + 1..i + 1 + close_br].iter().collect();
                        let url: String = chars[after_br + 1..after_br + 1 + close_par]
                            .iter()
                            .collect();
                        if !label.is_empty() && !url.is_empty() && !url.contains(' ') {
                            flush(&mut cur, &mut spans);
                            spans.push(Span::styled(
                                label,
                                Style::default()
                                    .fg(pal.tir)
                                    .add_modifier(Modifier::UNDERLINED),
                            ));
                            if url.starts_with("http://")
                                || url.starts_with("https://")
                                || url.starts_with("file://")
                            {
                                spans.push(Span::styled(
                                    format!(" ({url})"),
                                    Style::default().fg(pal.dim),
                                ));
                            }
                            i = after_br + 1 + close_par + 1;
                            continue;
                        }
                    }
                }
            }
        }
        cur.push(chars[i]);
        i += 1;
    }
    flush(&mut cur, &mut spans);
    spans
}

fn artifact_kind_for_fence(lower_lang: &str) -> Option<crate::artifacts::ArtifactKind> {
    use crate::artifacts::ArtifactKind;
    match lower_lang {
        "html" | "htm" => Some(ArtifactKind::Html),
        "svg" => Some(ArtifactKind::Svg),
        "mermaid" | "mmd" => Some(ArtifactKind::Mermaid),
        "chart" | "bar" | "line" | "spark" => Some(ArtifactKind::Chart),
        "math" | "latex" | "tex" => Some(ArtifactKind::Math),
        "diagram" | "ascii" | "art" | "box" | "dot" | "graphviz" | "plantuml" | "d2" => {
            Some(ArtifactKind::Diagram)
        }
        "sdoc" | "structdoc" => Some(ArtifactKind::Sdoc),
        _ => None,
    }
}

fn is_md_pipe_table_sep(trimmed: &str) -> bool {
    trimmed.contains('-')
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn parse_md_pipe_row(trimmed: &str) -> Vec<String> {
    trimmed
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

pub(crate) fn push_markdown_lines(
    out: &mut crate::artifacts::inline::InlineRenderOut<'_>,
    first_prefix: Span<'static>,
    cont_indent: &'static str,
    text: &str,
    pal: Palette,
    inline_ctx: Option<&crate::artifacts::inline::InlineRenderCtx<'_>>,
    is_streaming: bool,
) {
    use crate::artifacts::inline::{inline_block_title, push_inline_artifact_block};
    use crate::artifacts::{classify_path_kind, expand_tilde_path, is_sdoc_header, ArtifactKind};

    let normalized = text.replace("\r\n", "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    let mut i = 0usize;
    let mut is_first = true;

    let take_prefix = |is_first: &mut bool| -> Span<'static> {
        if *is_first {
            *is_first = false;
            first_prefix.clone()
        } else {
            Span::raw(cont_indent)
        }
    };

    while i < raw_lines.len() {
        let raw_line = raw_lines[i];
        let trimmed = raw_line.trim();
        let lower = trimmed.to_ascii_lowercase();

        // 1. Raw @doc ... @end structured document rendered inline
        if let Some(ctx) = inline_ctx {
            if is_sdoc_header(trimmed) {
                let mut end = i;
                let mut in_blk = false;
                let mut last_end = None;
                while end < raw_lines.len() {
                    let t = raw_lines[end].trim();
                    if in_blk {
                        if t == "@end" {
                            in_blk = false;
                            last_end = Some(end);
                        }
                        end += 1;
                    } else if t.is_empty() {
                        end += 1;
                    } else if t.starts_with('@') && t != "@end" {
                        in_blk = true;
                        end += 1;
                    } else {
                        break;
                    }
                }
                if let Some(last) = last_end {
                    let block = raw_lines[i..=last].join("\n");
                    let title = inline_block_title(ArtifactKind::Sdoc, &block);
                    let pfx = take_prefix(&mut is_first);
                    push_inline_artifact_block(
                        out,
                        Some(pfx),
                        ArtifactKind::Sdoc,
                        &title,
                        &block,
                        None,
                        ctx,
                    );
                    i = last + 1;
                    continue;
                }
            }

            // 2. Raw HTML document (`<!doctype html>` or `<html>`) rendered inline
            if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
                let mut end = i;
                let mut closed = lower.contains("</html>");
                while !closed && end + 1 < raw_lines.len() {
                    end += 1;
                    if raw_lines[end].to_ascii_lowercase().contains("</html>") {
                        closed = true;
                    }
                }
                if closed || !is_streaming {
                    let block = raw_lines[i..=end].join("\n");
                    let title = inline_block_title(ArtifactKind::Html, &block);
                    let pfx = take_prefix(&mut is_first);
                    push_inline_artifact_block(
                        out,
                        Some(pfx),
                        ArtifactKind::Html,
                        &title,
                        &block,
                        None,
                        ctx,
                    );
                    i = end + 1;
                    continue;
                }
            }

            // 3. Raw inline `<svg ...>...</svg>` rendered inline
            if lower.starts_with("<svg") {
                let mut end = i;
                let mut closed = lower.contains("</svg>");
                while !closed && end + 1 < raw_lines.len() {
                    end += 1;
                    if raw_lines[end].to_ascii_lowercase().contains("</svg>") {
                        closed = true;
                    }
                }
                if closed || !is_streaming {
                    let block = raw_lines[i..=end].join("\n");
                    let title = inline_block_title(ArtifactKind::Svg, &block);
                    let pfx = take_prefix(&mut is_first);
                    push_inline_artifact_block(
                        out,
                        Some(pfx),
                        ArtifactKind::Svg,
                        &title,
                        &block,
                        None,
                        ctx,
                    );
                    i = end + 1;
                    continue;
                }
            }
            // 3b. Display LaTeX math block (`$$ ... $$`) rendered inline
            if trimmed.starts_with("$$") {
                if let Some(single) = trimmed
                    .strip_prefix("$$")
                    .and_then(|s| s.strip_suffix("$$"))
                    .filter(|s| !s.trim().is_empty())
                {
                    let pfx = take_prefix(&mut is_first);
                    push_inline_artifact_block(
                        out,
                        Some(pfx),
                        ArtifactKind::Math,
                        "Math",
                        single.trim(),
                        None,
                        ctx,
                    );
                    i += 1;
                    continue;
                }
                let mut end = i + 1;
                let mut closed = false;
                while end < raw_lines.len() {
                    if raw_lines[end].trim().ends_with("$$") {
                        closed = true;
                        break;
                    }
                    end += 1;
                }
                if closed {
                    let block = raw_lines[i..=end].join("\n");
                    let pfx = take_prefix(&mut is_first);
                    push_inline_artifact_block(
                        out,
                        Some(pfx),
                        ArtifactKind::Math,
                        "Math",
                        &block,
                        None,
                        ctx,
                    );
                    i = end + 1;
                    continue;
                }
            }
        }

        // 4. Fenced blocks: render artifact fences inline, normal code fences with syntax highlighting
        if let Some(fence_lang) = trimmed.strip_prefix("```") {
            let lang = fence_lang.trim();
            let lower_lang = lang.to_ascii_lowercase();
            let mut body: Vec<&str> = Vec::new();
            let mut closed = false;
            i += 1;
            while i < raw_lines.len() {
                if raw_lines[i].trim().starts_with("```") {
                    closed = true;
                    i += 1;
                    break;
                }
                body.push(raw_lines[i]);
                i += 1;
            }

            let code = body.join("\n");
            let detected_kind = artifact_kind_for_fence(&lower_lang).or_else(|| {
                if lower_lang.is_empty() {
                    let lc = code.to_ascii_lowercase();
                    if lc.contains("<!doctype html") || lc.contains("<html") {
                        Some(ArtifactKind::Html)
                    } else if lc.contains("<svg") {
                        Some(ArtifactKind::Svg)
                    } else if code.trim_start().starts_with("@doc") {
                        Some(ArtifactKind::Sdoc)
                    } else {
                        None
                    }
                } else {
                    None
                }
            });

            if let (Some(kind), Some(ctx)) = (detected_kind, inline_ctx) {
                let pfx = take_prefix(&mut is_first);
                if !closed && is_streaming {
                    let spin = ctx.spinner.unwrap_or("⠋");
                    out.lines.push(Line::from(vec![
                        pfx,
                        Span::styled(
                            format!(
                                "╭─ {} · {spin} drafting ({} lines)...",
                                kind.badge(),
                                body.len()
                            ),
                            Style::default().fg(pal.tir).add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                } else {
                    let title = inline_block_title(kind, &code);
                    push_inline_artifact_block(out, Some(pfx), kind, &title, &code, None, ctx);
                }
                continue;
            }

            // Standard code fence with elevated card surface & token syntax highlighting
            let lang_label = if lang.is_empty() { "code" } else { lang };
            let seam = if pal.hairline != Color::Reset {
                pal.hairline
            } else {
                pal.border
            };
            let max_code_w = body.iter().map(|l| display_width(l)).max().unwrap_or(0);
            let avail_card = inline_ctx
                .map(|c| c.pane_width.saturating_sub(display_width(cont_indent) + 4))
                .unwrap_or(72);
            let card_w = max_code_w
                .saturating_add(2)
                .clamp(28, avail_card.clamp(28, 92));
            let count_tag = match body.len() {
                0 => String::new(),
                1 => " 1 line".to_string(),
                n => format!(" {n} lines"),
            };
            let header_prefix = format!("┌─ {lang_label}");
            let rule_fill = card_w
                .saturating_add(2)
                .saturating_sub(display_width(&header_prefix) + display_width(&count_tag) + 1);
            let pfx = take_prefix(&mut is_first);
            let mut hdr_spans = vec![
                pfx,
                Span::styled("┌─ ", Style::default().fg(seam)),
                Span::styled(
                    lang_label.to_string(),
                    Style::default().fg(pal.tir).add_modifier(Modifier::BOLD),
                ),
            ];
            if rule_fill > 0 {
                hdr_spans.push(Span::styled(
                    format!(" {}", "─".repeat(rule_fill)),
                    Style::default().fg(seam),
                ));
            }
            if !count_tag.is_empty() {
                hdr_spans.push(Span::styled(count_tag, Style::default().fg(pal.dim)));
            }
            out.lines.push(Line::from(hdr_spans));
            for cl in &body {
                let mut row_spans = vec![
                    Span::raw(cont_indent),
                    Span::styled("│ ", Style::default().fg(seam)),
                ];
                let line_w = display_width(cl);
                row_spans.extend(crate::syntax::highlight_code_line(cl, lang, pal));
                if pal.code_bg != Color::Reset && line_w < card_w {
                    row_spans.push(Span::styled(
                        " ".repeat(card_w - line_w),
                        Style::default().bg(pal.code_bg),
                    ));
                }
                out.lines.push(Line::from(row_spans));
            }
            if closed {
                out.lines.push(Line::from(vec![
                    Span::raw(cont_indent),
                    Span::styled(
                        format!("└{}", "─".repeat(card_w.saturating_add(1))),
                        Style::default().fg(seam),
                    ),
                ]));
            }
            continue;
        }

        // 5. Markdown pipe table rendered inline as a Unicode box-drawing table
        if trimmed.starts_with('|')
            && i + 1 < raw_lines.len()
            && is_md_pipe_table_sep(raw_lines[i + 1].trim())
        {
            let mut table_rows: Vec<(bool, Vec<String>)> = Vec::new();
            table_rows.push((true, parse_md_pipe_row(trimmed)));
            i += 2;
            while i < raw_lines.len() && raw_lines[i].trim().starts_with('|') {
                table_rows.push((false, parse_md_pipe_row(raw_lines[i].trim())));
                i += 1;
            }
            let max_w = inline_ctx
                .map(|c| c.pane_width.saturating_sub(display_width(cont_indent) + 2))
                .unwrap_or(76);
            let mut tbl_lines: Vec<Line<'static>> = Vec::new();
            crate::artifacts::render_html::render_markdown_table(
                &table_rows,
                max_w,
                pal,
                &mut tbl_lines,
            );
            for mut tl in tbl_lines {
                let pfx = take_prefix(&mut is_first);
                let mut prefixed = Vec::with_capacity(tl.spans.len() + 1);
                prefixed.push(pfx);
                prefixed.append(&mut tl.spans);
                out.lines.push(Line::from(prefixed));
            }
            continue;
        }

        // 6. Local Markdown image `![alt](path)` rendered inline as half-block pixels
        if let Some(ctx) = inline_ctx {
            if let Some(rest) = trimmed.strip_prefix("![") {
                if let Some(mid) = rest.find("](") {
                    let alt = rest[..mid].trim();
                    let after = &rest[mid + 2..];
                    if let Some(end) = after.find(')') {
                        let raw_p = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
                        if !raw_p.is_empty()
                            && !raw_p.starts_with("http://")
                            && !raw_p.starts_with("https://")
                            && !raw_p.starts_with("data:")
                        {
                            let p = expand_tilde_path(std::path::Path::new(raw_p));
                            if p.is_file() && classify_path_kind(&p) == ArtifactKind::Image {
                                let title = if alt.is_empty() {
                                    p.file_name().and_then(|n| n.to_str()).unwrap_or("Image")
                                } else {
                                    alt
                                };
                                let pfx = take_prefix(&mut is_first);
                                push_inline_artifact_block(
                                    out,
                                    Some(pfx),
                                    ArtifactKind::Image,
                                    title,
                                    "",
                                    Some(p.as_path()),
                                    ctx,
                                );
                                i += 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }

        if raw_line.is_empty() {
            if is_first {
                out.lines.push(Line::from(vec![first_prefix.clone()]));
                is_first = false;
            } else {
                out.lines.push(Line::from(""));
            }
            i += 1;
            continue;
        }

        let prefix = take_prefix(&mut is_first);

        // Headings (sleek accent -> secondary neon gradient)
        if let Some(h) = trimmed
            .strip_prefix("#### ")
            .or_else(|| trimmed.strip_prefix("### "))
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            let mut spans = vec![prefix];
            let chars: Vec<char> = h.chars().collect();
            let denom = chars.len().saturating_sub(1).max(1) as f32;
            for (ci, ch) in chars.into_iter().enumerate() {
                let fg = lerp_rgb(pal.accent, pal.secondary, (ci as f32) / denom);
                spans.push(Span::styled(
                    ch.to_string(),
                    Style::default().fg(fg).add_modifier(Modifier::BOLD),
                ));
            }
            out.lines.push(Line::from(spans));
            i += 1;
            continue;
        }

        // Blockquotes (styled accent rail + inline markdown)
        if let Some(q) = trimmed.strip_prefix("> ") {
            let mut spans = vec![prefix, Span::styled("▎ ", Style::default().fg(pal.accent))];
            for sp in render_inline_md(q, pal) {
                let st = if sp.style.bg.is_some() {
                    sp.style
                } else {
                    sp.style.fg(pal.muted).add_modifier(Modifier::ITALIC)
                };
                spans.push(Span::styled(sp.content, st));
            }
            out.lines.push(Line::from(spans));
            i += 1;
            continue;
        }

        // Horizontal rules (graceful ornamental hairline scaled to pane width)
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            let rule_w = inline_ctx
                .map(|c| c.pane_width.saturating_sub(display_width(cont_indent) + 6))
                .unwrap_or(32)
                .clamp(12, 48);
            let half = rule_w.saturating_sub(3) / 2;
            let seam = if pal.hairline != Color::Reset {
                pal.hairline
            } else {
                pal.border
            };
            out.lines.push(Line::from(vec![
                prefix,
                Span::styled("─".repeat(half), Style::default().fg(seam)),
                Span::styled(" ◇ ", Style::default().fg(pal.dim)),
                Span::styled("─".repeat(half), Style::default().fg(seam)),
            ]));
            i += 1;
            continue;
        }

        // Styled lists & task checkboxes (preserving exact source text for selection & tests)
        let indent_len = raw_line.len() - raw_line.trim_start_matches(' ').len();
        let lead_ws = &raw_line[..indent_len];
        let after_ws = &raw_line[indent_len..];
        if let Some(rest) = after_ws
            .strip_prefix("- [x] ")
            .or_else(|| after_ws.strip_prefix("- [X] "))
        {
            let mut spans = vec![
                prefix,
                Span::raw(lead_ws.to_string()),
                Span::styled("- ", Style::default().fg(pal.ok)),
                Span::styled(
                    "[x] ",
                    Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                ),
            ];
            spans.extend(render_inline_md(rest, pal));
            out.lines.push(Line::from(spans));
            i += 1;
            continue;
        }
        if let Some(rest) = after_ws.strip_prefix("- [ ] ") {
            let mut spans = vec![
                prefix,
                Span::raw(lead_ws.to_string()),
                Span::styled("- ", Style::default().fg(pal.accent)),
                Span::styled("[ ] ", Style::default().fg(pal.dim)),
            ];
            spans.extend(render_inline_md(rest, pal));
            out.lines.push(Line::from(spans));
            i += 1;
            continue;
        }
        if let Some(rest) = after_ws
            .strip_prefix("- ")
            .or_else(|| after_ws.strip_prefix("* "))
        {
            let bullet = &after_ws[..2];
            let mut spans = vec![
                prefix,
                Span::raw(lead_ws.to_string()),
                Span::styled(
                    bullet.to_string(),
                    Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                ),
            ];
            spans.extend(render_inline_md(rest, pal));
            out.lines.push(Line::from(spans));
            i += 1;
            continue;
        }
        if let Some(dot_pos) = after_ws.find(". ") {
            let num_part = &after_ws[..dot_pos];
            if !num_part.is_empty()
                && num_part.len() <= 4
                && num_part.bytes().all(|b| b.is_ascii_digit())
            {
                let mut spans = vec![
                    prefix,
                    Span::raw(lead_ws.to_string()),
                    Span::styled(
                        format!("{num_part}. "),
                        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                    ),
                ];
                spans.extend(render_inline_md(&after_ws[dot_pos + 2..], pal));
                out.lines.push(Line::from(spans));
                i += 1;
                continue;
            }
        }

        let mut spans = vec![prefix];
        spans.extend(render_inline_md(raw_line, pal));
        out.lines.push(Line::from(spans));
        i += 1;
    }
}

pub(crate) fn push_multiline<'a>(
    lines: &mut Vec<Line<'a>>,
    prefix: Span<'a>,
    continuation_indent: &'a str,
    text: &str,
    style: Style,
) {
    let normalized = text.replace("\r\n", "\n");
    let mut parts = normalized.split('\n');
    if let Some(first) = parts.next() {
        lines.push(Line::from(vec![
            prefix,
            Span::styled(first.to_string(), style),
        ]));
    }
    for rest in parts {
        if rest.is_empty() {
            lines.push(Line::from(""));
        } else {
            lines.push(Line::from(vec![
                Span::raw(continuation_indent),
                Span::styled(rest.to_string(), style),
            ]));
        }
    }
}

pub(crate) const MAX_EFFECT_PREVIEW_LINES: usize = 8;
pub(crate) const MAX_EFFECT_LINE_CHARS: usize = 160;

pub(crate) fn sanitize_effect_line(raw: &str) -> String {
    let cleaned = sanitize_single_line(raw);
    let mut chars = cleaned.chars();
    let preview: String = chars.by_ref().take(MAX_EFFECT_LINE_CHARS).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

pub(crate) fn format_subagent_chip(chip: &SubagentChip) -> String {
    if chip.running {
        let icon = if chip.status == "paused" {
            "⏸"
        } else {
            "⚡"
        };
        let step_part = if chip.max_steps > 0 && chip.step > 0 {
            format!(" · {}/{}", chip.step, chip.max_steps)
        } else {
            String::new()
        };
        let hops_part = if chip.tir_hops > 0 {
            format!(" · {}h", chip.tir_hops)
        } else {
            String::new()
        };
        let act = if chip.activity.trim().is_empty() {
            "running…".to_string()
        } else {
            chip.activity.chars().take(48).collect::<String>()
        };
        format!("{icon} {}{step_part}{hops_part} · {act}", chip.role)
    } else {
        let is_ok = chip.status.eq_ignore_ascii_case("ok")
            || chip.status.eq_ignore_ascii_case("completed")
            || chip.status.eq_ignore_ascii_case("done")
            || chip.status.eq_ignore_ascii_case("stopped");
        let mark = if is_ok { "✓" } else { "⚠" };
        let hops = if chip.tir_hops == 1 {
            "1 hop".to_string()
        } else {
            format!("{} hops", chip.tir_hops)
        };
        let secs = format!("{:.1}s", chip.elapsed_ms as f64 / 1000.0);
        format!("{mark} {} · {hops} · {secs}", chip.role)
    }
}

pub(crate) fn push_subagent_lines(
    lines: &mut Vec<Line<'static>>,
    subagents: &[SubagentChip],
    expanded: bool,
    pal: Palette,
) {
    for chip in subagents {
        let chip_text = format_subagent_chip(chip);
        let style = if chip.running {
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD)
        } else {
            let is_ok = chip.status.eq_ignore_ascii_case("ok")
                || chip.status.eq_ignore_ascii_case("completed")
                || chip.status.eq_ignore_ascii_case("done");
            if is_ok {
                Style::default().fg(pal.ok)
            } else {
                Style::default().fg(pal.warn)
            }
        };
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(chip_text, style),
        ]));
        if expanded {
            if chip.running && !chip.prompt_preview.trim().is_empty() {
                let prefix = if chip.persona.trim().is_empty() {
                    String::new()
                } else {
                    format!("{}: ", chip.persona.trim())
                };
                lines.push(Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(pal.border)),
                    Span::styled(
                        sanitize_effect_line(&format!("{prefix}{}", chip.prompt_preview.trim())),
                        Style::default()
                            .fg(pal.muted)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            } else if !chip.running && !chip.summary.trim().is_empty() {
                let first_line = chip
                    .summary
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(chip.summary.trim());
                lines.push(Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(pal.border)),
                    Span::styled(
                        sanitize_effect_line(first_line),
                        Style::default().fg(pal.muted),
                    ),
                ]));
            }
        }
    }
}

/// Tool rows stop growing here, so results stay near their calls in wide panes.
const MAX_TOOL_ROW_WIDTH: usize = 110;
const MAX_TOOL_NAME_WIDTH: usize = 20;

/// What one turn did, across all of its tool rounds.
#[derive(Default)]
struct TurnActivity {
    thoughts: usize,
    calls: usize,
    failed: usize,
    /// Width of the tool name column.
    name_width: usize,
}

impl TurnActivity {
    /// `live_thought` leaves out the newest message's reasoning, which has its own row.
    fn of(turn: &[Message], live_thought: bool) -> Self {
        let mut a = Self::default();
        for (i, m) in turn.iter().enumerate() {
            let live = live_thought && i + 1 == turn.len();
            if !live && m.thinking.as_deref().is_some_and(|t| !t.is_empty()) {
                a.thoughts += 1;
            }
            a.calls += m.effects.len();
            for e in &m.effects {
                a.failed += usize::from(!e.ok);
                a.name_width = a.name_width.max(display_width(&e.tool));
            }
        }
        a.name_width = a.name_width.min(MAX_TOOL_NAME_WIDTH);
        a
    }

    /// The one header of a turn, e.g. `▸ 4 thoughts · 5 tool calls · 1 failed · Tab to expand`.
    fn header(&self, expanded: bool, pal: Palette) -> Option<Line<'static>> {
        let count = |n: usize, what: &str| match n {
            0 => None,
            1 => Some(format!("1 {what}")),
            n => Some(format!("{n} {what}s")),
        };
        let counts: Vec<String> = [
            count(self.thoughts, "thought"),
            count(self.calls, "tool call"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if counts.is_empty() {
            return None;
        }
        let dim = Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC);
        let mark = if expanded { "▾" } else { "▸" };
        let mut spans = vec![Span::styled(
            format!("  {mark} {}", counts.join(" · ")),
            dim,
        )];
        if self.failed > 0 {
            spans.push(Span::styled(" · ", dim));
            spans.push(Span::styled(
                format!("{} failed", self.failed),
                Style::default().fg(pal.err),
            ));
        }
        let action = if expanded { "collapse" } else { "expand" };
        spans.push(Span::styled(format!(" · Tab to {action}"), dim));
        Some(Line::from(spans))
    }
}

/// One row for a tool call: mark, tool, what it was called with, result on the right.
/// Only the middle part is shortened to fit `width` columns.
fn effect_row(
    e: &EffectEntry,
    name_width: usize,
    width: usize,
    spinner: Option<&'static str>,
    pal: Palette,
) -> Line<'static> {
    let (mark, mark_fg) = match (e.running, e.ok) {
        (true, _) => (spinner.unwrap_or("•"), pal.accent),
        (false, true) => ("✓", pal.ok),
        (false, false) => ("✗", pal.err),
    };
    let (result, result_fg) = if e.running {
        (e.status.clone(), pal.accent)
    } else if !e.ok {
        (e.status.clone(), pal.err)
    } else {
        let size = match e.output.lines().count() {
            0 => "no output".to_string(),
            1 => "1 line".to_string(),
            n => format!("{n} lines"),
        };
        (size, pal.dim)
    };
    let pad = |s: String, width: usize| {
        let fill = width.saturating_sub(display_width(&s));
        s + &" ".repeat(fill)
    };
    let name = pad(truncate_to_width(&e.tool, name_width), name_width);
    let fixed = 4 + name_width + 2 + 2 + display_width(&result);
    let room = width.min(MAX_TOOL_ROW_WIDTH).saturating_sub(fixed);
    let detail = truncate_to_width(e.detail.as_deref().unwrap_or_default(), room);
    Line::from(vec![
        Span::styled(format!("  {mark} "), Style::default().fg(mark_fg)),
        Span::styled(name, Style::default().fg(pal.text)),
        Span::styled(
            format!("  {}  ", pad(detail, room)),
            Style::default().fg(pal.muted),
        ),
        Span::styled(result, Style::default().fg(result_fg)),
    ])
}

/// A preview of a finished call's output, nested under its row.
fn push_effect_output(lines: &mut Vec<Line<'static>>, e: &EffectEntry, pal: Palette) {
    let bar = || Span::styled("    │ ", Style::default().fg(pal.border));
    let body_fg = if e.ok { pal.muted } else { pal.err };
    for raw in e.output.lines().take(MAX_EFFECT_PREVIEW_LINES) {
        lines.push(Line::from(vec![
            bar(),
            Span::styled(sanitize_effect_line(raw), Style::default().fg(body_fg)),
        ]));
    }
    let more = e
        .output
        .lines()
        .count()
        .saturating_sub(MAX_EFFECT_PREVIEW_LINES);
    if more > 0 {
        lines.push(Line::from(vec![
            bar(),
            Span::styled(
                format!("… (+{more} more lines)"),
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            ),
        ]));
    }
}

/// Drop leading blank lines, keeping the indentation of the first line with text.
/// Models often open a reply with newlines, which would strand its indicator above it.
fn skip_blank_lines(s: &str) -> &str {
    let Some(text_at) = s.find(|c: char| !c.is_whitespace()) else {
        return "";
    };
    let line_at = s[..text_at].rfind('\n').map_or(0, |i| i + 1);
    &s[line_at..]
}

pub(crate) fn slice_prefix_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

pub(crate) fn gradient_spans(
    text: &str,
    a: Color,
    b: Color,
    c: Color,
    style: Style,
) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let denom = chars.len().saturating_sub(1).max(1) as f32;
    chars
        .into_iter()
        .enumerate()
        .map(|(i, ch)| {
            let t = (i as f32) / denom;
            let fg = if t < 0.5 {
                lerp_rgb(a, b, t * 2.0)
            } else {
                lerp_rgb(b, c, (t - 0.5) * 2.0)
            };
            Span::styled(ch.to_string(), style.fg(fg))
        })
        .collect()
}

pub(crate) fn push_user_laser_lines(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    pal: Palette,
    sweep_progress: Option<f32>,
) {
    let normalized = text.replace("\r\n", "\n");
    let Some(p) = sweep_progress else {
        push_multiline(
            lines,
            Span::styled("▎ ", Style::default().fg(pal.user_tag)),
            "  ",
            &normalized,
            Style::default().fg(pal.text),
        );
        return;
    };

    let spark = brighten_rgb(pal.accent, 0.65);
    let fade = (1.0 - p).powf(0.85);
    for (row_idx, raw_line) in normalized.split('\n').enumerate() {
        let mut spans: Vec<Span<'static>> = Vec::new();
        if row_idx == 0 {
            let bar_fg = lerp_rgb(pal.user_tag, pal.secondary, fade * 0.6);
            spans.push(Span::styled("▎ ", Style::default().fg(bar_fg)));
        } else {
            spans.push(Span::raw("  "));
        }
        let chars: Vec<char> = raw_line.chars().collect();
        let line_len = chars.len().max(1) as f32;
        let head = p * (line_len + 10.0) - 2.0;
        for (i, ch) in chars.into_iter().enumerate() {
            let behind = head - (i as f32);
            let fg = if (-2.0..=12.0).contains(&behind) {
                let g = if behind < 0.0 {
                    (1.0 + behind / 2.0).max(0.0)
                } else {
                    (1.0 - behind / 12.0).powf(1.4)
                } * fade;
                let prism = if behind < 3.0 {
                    spark
                } else if behind < 7.5 {
                    pal.accent
                } else {
                    pal.secondary
                };
                lerp_rgb(pal.text, prism, g)
            } else {
                pal.text
            };
            spans.push(Span::styled(ch.to_string(), Style::default().fg(fg)));
        }
        lines.push(Line::from(spans));
    }
}

/// One-row live preview of the newest reasoning, filling `width` columns.
/// Line breaks become spaces so the row does not shrink whenever a new line starts.
pub(crate) fn thought_whisper_line(
    thinking: &str,
    pal: Palette,
    anim_secs: f32,
    width: usize,
) -> Line<'static> {
    let orb_idx = ((anim_secs * 5.0) as usize) % ORB_FRAMES.len();
    let orb = ORB_FRAMES[orb_idx];
    let phase = ((anim_secs * 3.2).sin() + 1.0) * 0.5;
    let orb_color = lerp_rgb(pal.tir, pal.accent, phase);

    let lead = format!("  {orb} ");
    let room = width.saturating_sub(display_width(&lead));
    let char_width = |ch: char| UnicodeWidthChar::width(ch).unwrap_or(0);
    // Collect backwards from the newest character until the row is full.
    let mut slice: Vec<char> = Vec::new();
    let mut used = 0usize;
    let mut cut = false;
    for ch in thinking.trim().chars().rev() {
        let ch = if ch.is_whitespace() { ' ' } else { ch };
        if ch == ' ' && slice.last() == Some(&' ') {
            continue;
        }
        if used + char_width(ch) > room {
            cut = true;
            break;
        }
        used += char_width(ch);
        slice.push(ch);
    }
    if cut {
        // Make room for the ellipsis.
        while used + 1 > room {
            let Some(ch) = slice.pop() else { break };
            used -= char_width(ch);
        }
    }
    slice.reverse();

    let mut spans = vec![Span::styled(lead, Style::default().fg(orb_color))];
    if cut && room > 0 {
        spans.push(Span::styled(
            "…",
            Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
        ));
    }
    let n = slice.len().max(1);
    let fade_in = n.min(14);
    for (i, ch) in slice.iter().enumerate() {
        let t = (i as f32) / (n.saturating_sub(1).max(1) as f32);
        let grad = lerp_rgb(pal.tir, pal.accent, t * 0.55);
        let base = lerp_rgb(pal.muted, grad, 0.35);
        let fg = if i < fade_in {
            lerp_rgb(pal.border, base, (i + 1) as f32 / (fade_in as f32))
        } else {
            base
        };
        spans.push(Span::styled(
            ch.to_string(),
            Style::default().fg(fg).add_modifier(Modifier::ITALIC),
        ));
    }
    Line::from(spans)
}

pub(crate) fn apply_ink_trail(
    msg_lines: &mut [Line<'static>],
    glow_strength: f32,
    pal: Palette,
    show_cursor: bool,
    anim_secs: f32,
) {
    const TRAIL_LEN: usize = 34;
    let spark = brighten_rgb(pal.accent, 0.72);
    let glow = glow_strength.clamp(0.0, 1.0);

    if glow > 0.015 {
        let mut remaining = TRAIL_LEN;
        let mut dist_from_tip = 0usize;

        for line in msg_lines.iter_mut().rev() {
            if remaining == 0 {
                break;
            }
            let line_chars: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            if line_chars == 0 {
                continue;
            }
            let take_on_line = remaining.min(line_chars);
            let skip_prefix = line_chars - take_on_line;

            let mut new_spans: Vec<Span<'static>> =
                Vec::with_capacity(line.spans.len() + take_on_line);
            let mut pos = 0usize;
            for span in line.spans.drain(..) {
                let sc = span.content.chars().count();
                if pos + sc <= skip_prefix {
                    new_spans.push(span);
                    pos += sc;
                    continue;
                }
                let base_style = span.style;
                let base_fg = base_style.fg.unwrap_or(pal.text);
                let mut untouched = String::new();
                for ch in span.content.chars() {
                    if pos < skip_prefix {
                        untouched.push(ch);
                    } else {
                        if !untouched.is_empty() {
                            new_spans
                                .push(Span::styled(std::mem::take(&mut untouched), base_style));
                        }
                        let d = dist_from_tip + (line_chars - 1 - pos);
                        let p = (d as f32) / (TRAIL_LEN as f32);
                        let heat = (1.0 - p).clamp(0.0, 1.0).powf(1.42) * glow;
                        // 3-stop Synthwave prism: white-hot → cyan → hot magenta → ultraviolet
                        let prism = if p < 0.16 {
                            lerp_rgb(spark, pal.accent, p / 0.16)
                        } else if p < 0.52 {
                            lerp_rgb(pal.accent, pal.secondary, (p - 0.16) / 0.36)
                        } else {
                            lerp_rgb(pal.secondary, pal.tir, (p - 0.52) / 0.48)
                        };
                        let fg = lerp_rgb(base_fg, prism, heat);
                        new_spans.push(Span::styled(ch.to_string(), base_style.fg(fg)));
                    }
                    pos += 1;
                }
                if !untouched.is_empty() {
                    new_spans.push(Span::styled(untouched, base_style));
                }
            }
            line.spans = new_spans;
            dist_from_tip += take_on_line;
            remaining = remaining.saturating_sub(take_on_line);
        }
    }

    if show_cursor {
        if let Some(last_line) = msg_lines.last_mut() {
            let idx = ((anim_secs * 7.5) as usize) % INK_CURSORS.len();
            let glyph = INK_CURSORS[idx];
            let pulse = ((anim_secs * 5.5).sin() + 1.0) * 0.5;
            let cursor_fg = lerp_rgb(pal.accent, pal.secondary, pulse * 0.65);
            let cursor_fg = lerp_rgb(cursor_fg, spark, 0.35);
            last_line
                .spans
                .push(Span::styled(glyph, Style::default().fg(cursor_fg)));
        }
    }
}

pub(crate) struct ConversationBuild {
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) slots: Vec<crate::artifacts::inline::InlineImageSlot>,
    pub(crate) hits: Vec<crate::artifacts::inline::LineHitTag>,
}

#[cfg(test)]
pub(crate) fn build_conversation_lines(state: &AppState) -> Vec<Line<'static>> {
    build_conversation_lines_full(state).lines
}

pub(crate) fn build_conversation_lines_full(state: &AppState) -> ConversationBuild {
    let pal = state.palette();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut slots: Vec<crate::artifacts::inline::InlineImageSlot> = Vec::new();
    let mut hits: Vec<crate::artifacts::inline::LineHitTag> = Vec::new();
    let msg_count = state.messages.len();
    let now = Instant::now();
    let anim_secs = state.anim_secs();
    let pane_width = state.transcript_area.map_or(80, |r| r.width as usize);

    let spinner = state
        .motion_enabled
        .then(|| SPINNER_FRAMES[(anim_secs * 10.0) as usize % SPINNER_FRAMES.len()]);
    let messages = &state.messages;
    // A turn is a run of assistant messages, one per tool round; a footer ends it.
    let continues_turn = |i: usize| {
        i > 0
            && messages[i].role == Some(Role::Assistant)
            && messages[i - 1].role == Some(Role::Assistant)
            && messages[i - 1].footer.is_none()
    };
    let visible_chars_of = |i: usize| {
        let total = messages[i].total_chars();
        if i + 1 == msg_count && state.motion_enabled && state.smooth_reveal {
            messages[i].revealed_chars.min(total)
        } else {
            total
        }
    };
    let visible_text_of =
        |i: usize| skip_blank_lines(slice_prefix_chars(&messages[i].text, visible_chars_of(i)));
    // Reasoning that is still being written has its own animated row.
    let live_thought = |i: usize| {
        i + 1 == msg_count
            && !state.thinking_visible
            && state.motion_enabled
            && state.is_streaming()
            && messages[i].effects.is_empty()
            && visible_text_of(i).is_empty()
    };
    let mut activity = TurnActivity::default();
    let mut turn_start_idx = 0usize;

    for (idx, m) in state.messages.iter().enumerate() {
        let is_last = idx + 1 == msg_count;
        // Rounds without a reply add their rows to the block above them.
        if idx > 0 && !continues_turn(idx) {
            lines.push(Line::from(""));
        }
        match m.role {
            Some(Role::User) => {
                let sweep = if state.motion_enabled {
                    m.created_at.and_then(|t| {
                        let ms = now.duration_since(t).as_secs_f32() * 1000.0;
                        if ms < 460.0 {
                            Some(ms / 460.0)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };
                push_user_laser_lines(&mut lines, &m.text, pal, sweep);
                if !m.attached_files.is_empty() {
                    let inline_ctx = crate::artifacts::inline::InlineRenderCtx {
                        state,
                        pal,
                        pane_width,
                        cont_indent: "  ",
                        spinner,
                    };
                    let mut out = crate::artifacts::inline::InlineRenderOut {
                        lines: &mut lines,
                        slots: &mut slots,
                        hits: &mut hits,
                    };
                    crate::artifacts::inline::push_inline_message_file_artifacts(
                        &mut out,
                        m,
                        &inline_ctx,
                    );
                }
            }
            Some(Role::Assistant) => {
                let total_chars = m.total_chars();
                let visible_chars = visible_chars_of(idx);
                let visible_text = visible_text_of(idx);

                if continues_turn(idx) && !visible_text.is_empty() {
                    lines.push(Line::from(""));
                }

                if !continues_turn(idx) {
                    turn_start_idx = idx;
                    let end = (idx + 1..msg_count)
                        .find(|&i| !continues_turn(i))
                        .unwrap_or(msg_count);
                    activity = TurnActivity::of(&messages[idx..end], live_thought(end - 1));
                    let turn_expanded =
                        state.thinking_visible || state.expanded_turns.contains(&turn_start_idx);
                    if let Some(hdr) = activity.header(turn_expanded, pal).filter(|_| {
                        state.theme != TuiTheme::AfterDark
                            || turn_expanded
                            || activity.calls > 0
                            || m.text.is_empty()
                    }) {
                        hits.push(crate::artifacts::inline::LineHitTag {
                            line_idx: lines.len(),
                            action: crate::artifacts::inline::LineHitAction::ToggleTurn(
                                turn_start_idx,
                            ),
                        });
                        lines.push(hdr);
                    }
                }
                let turn_expanded =
                    state.thinking_visible || state.expanded_turns.contains(&turn_start_idx);
                if let Some(t) = m.thinking.as_deref().filter(|t| !t.is_empty()) {
                    if turn_expanded {
                        push_multiline(
                            &mut lines,
                            Span::styled("  │ ", Style::default().fg(pal.border)),
                            "  │ ",
                            t,
                            Style::default()
                                .fg(pal.muted)
                                .add_modifier(Modifier::ITALIC),
                        );
                    } else if live_thought(idx) {
                        lines.push(thought_whisper_line(t, pal, anim_secs, pane_width));
                    }
                }
                for t in &m.tir {
                    push_multiline(
                        &mut lines,
                        Span::styled("  ", Style::default().fg(pal.tir)),
                        "  ",
                        t,
                        Style::default().fg(pal.tir),
                    );
                }
                push_subagent_lines(&mut lines, &m.subagents, turn_expanded, pal);
                let inline_ctx = crate::artifacts::inline::InlineRenderCtx {
                    state,
                    pal,
                    pane_width,
                    cont_indent: "  ",
                    spinner,
                };
                let streaming_here_for_msg =
                    is_last && (state.is_streaming() || visible_chars < total_chars);
                if !visible_text.is_empty() {
                    let start_idx = lines.len();
                    let mark_pulse = ((anim_secs * 4.5).sin() + 1.0) * 0.5;
                    let (mark, mark_fg) = if is_last && state.is_streaming() && state.motion_enabled
                    {
                        (
                            if mark_pulse > 0.5 { "✦ " } else { "✧ " },
                            lerp_rgb(pal.secondary, pal.accent, mark_pulse),
                        )
                    } else {
                        ("✦ ", pal.asst_tag)
                    };
                    {
                        let mut out = crate::artifacts::inline::InlineRenderOut {
                            lines: &mut lines,
                            slots: &mut slots,
                            hits: &mut hits,
                        };
                        push_markdown_lines(
                            &mut out,
                            Span::styled(
                                mark,
                                Style::default().fg(mark_fg).add_modifier(Modifier::BOLD),
                            ),
                            "  ",
                            visible_text,
                            pal,
                            Some(&inline_ctx),
                            streaming_here_for_msg,
                        );
                    }
                    if is_last && state.motion_enabled {
                        let still_revealing = visible_chars < total_chars;
                        let streaming_here = state.is_streaming() || still_revealing;
                        let glow = if streaming_here {
                            1.0
                        } else if let Some(t) = m.last_delta_at {
                            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
                            (1.0 - ms / 900.0).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        if glow > 0.015 || streaming_here {
                            apply_ink_trail(
                                &mut lines[start_idx..],
                                glow,
                                pal,
                                streaming_here,
                                anim_secs,
                            );
                        }
                    }
                }
                // After the text: a round's calls follow the reply that made them (individually clickable!).
                for (ei, e) in m.effects.iter().enumerate() {
                    hits.push(crate::artifacts::inline::LineHitTag {
                        line_idx: lines.len(),
                        action: crate::artifacts::inline::LineHitAction::ToggleEffect(idx, ei),
                    });
                    lines.push(effect_row(e, activity.name_width, pane_width, spinner, pal));
                    let eff_expanded = turn_expanded
                        || state.expanded_effects.contains(&(idx, ei))
                        || !e.ok
                        || state.dark.expanded
                        || (state.search.active && !state.search.query.trim().is_empty());
                    if eff_expanded && !e.running {
                        push_effect_output(&mut lines, e, pal);
                    }
                }
                // Render attached or tool-written visual artifacts naturally inline.
                {
                    let mut out = crate::artifacts::inline::InlineRenderOut {
                        lines: &mut lines,
                        slots: &mut slots,
                        hits: &mut hits,
                    };
                    crate::artifacts::inline::push_inline_message_file_artifacts(
                        &mut out,
                        m,
                        &inline_ctx,
                    );
                }
                if let Some(foot) = m.footer.as_ref().filter(|_| {
                    state.theme != TuiTheme::AfterDark || turn_expanded || state.dark.expanded
                }) {
                    if visible_chars >= total_chars {
                        lines.push(Line::from(vec![Span::styled(
                            format!("  · {foot}"),
                            Style::default().fg(pal.dim),
                        )]));
                    }
                }
            }
            Some(Role::System) => {
                push_multiline(
                    &mut lines,
                    Span::styled("  · ", Style::default().fg(pal.dim)),
                    "    ",
                    &m.text,
                    Style::default().fg(pal.muted),
                );
            }
            None => {}
        }
    }
    ConversationBuild { lines, slots, hits }
}
