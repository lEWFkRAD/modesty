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
        cur.push(chars[i]);
        i += 1;
    }
    flush(&mut cur, &mut spans);
    spans
}

pub(crate) fn push_markdown_lines(
    lines: &mut Vec<Line<'static>>,
    first_prefix: Span<'static>,
    cont_indent: &'static str,
    text: &str,
    pal: Palette,
) {
    let normalized = text.replace("\r\n", "\n");
    let mut in_code = false;
    let mut is_first = true;

    for raw_line in normalized.split('\n') {
        let trimmed = raw_line.trim();
        if let Some(fence_lang) = trimmed.strip_prefix("```") {
            if !in_code {
                in_code = true;
                let lang = fence_lang.trim();
                let header = if lang.is_empty() {
                    "┌─ code".to_string()
                } else {
                    format!("┌─ {lang}")
                };
                if is_first {
                    lines.push(Line::from(vec![
                        first_prefix.clone(),
                        Span::styled(header, Style::default().fg(pal.dim)),
                    ]));
                    is_first = false;
                } else {
                    lines.push(Line::from(vec![
                        Span::raw(cont_indent),
                        Span::styled(header, Style::default().fg(pal.dim)),
                    ]));
                }
            } else {
                in_code = false;
                lines.push(Line::from(vec![
                    Span::raw(cont_indent),
                    Span::styled("└─", Style::default().fg(pal.dim)),
                ]));
            }
            continue;
        }

        if in_code {
            lines.push(Line::from(vec![
                Span::raw(cont_indent),
                Span::styled("│ ", Style::default().fg(pal.dim)),
                Span::styled(
                    raw_line.to_string(),
                    Style::default().fg(pal.code_fg).bg(pal.code_bg),
                ),
            ]));
            is_first = false;
            continue;
        }

        if raw_line.is_empty() {
            if is_first {
                lines.push(Line::from(vec![first_prefix.clone()]));
                is_first = false;
            } else {
                lines.push(Line::from(""));
            }
            continue;
        }

        let prefix = if is_first {
            is_first = false;
            first_prefix.clone()
        } else {
            Span::raw(cont_indent)
        };

        // Headings (sleek accent → secondary neon gradient)
        if let Some(h) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            let mut spans = vec![prefix];
            let chars: Vec<char> = h.chars().collect();
            let denom = chars.len().saturating_sub(1).max(1) as f32;
            for (i, ch) in chars.into_iter().enumerate() {
                let fg = lerp_rgb(pal.accent, pal.secondary, (i as f32) / denom);
                spans.push(Span::styled(
                    ch.to_string(),
                    Style::default().fg(fg).add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::from(spans));
            continue;
        }

        // Blockquotes
        if let Some(q) = trimmed.strip_prefix("> ") {
            let mut spans = vec![prefix, Span::styled("▎ ", Style::default().fg(pal.accent))];
            spans.push(Span::styled(
                q.to_string(),
                Style::default()
                    .fg(pal.muted)
                    .add_modifier(Modifier::ITALIC),
            ));
            lines.push(Line::from(spans));
            continue;
        }

        // Horizontal rules
        if trimmed == "---" || trimmed == "***" {
            lines.push(Line::from(vec![
                prefix,
                Span::styled("────────────────────────", Style::default().fg(pal.border)),
            ]));
            continue;
        }

        let mut spans = vec![prefix];
        spans.extend(render_inline_md(raw_line, pal));
        lines.push(Line::from(spans));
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

pub(crate) fn build_conversation_lines(state: &AppState) -> Vec<Line<'static>> {
    let pal = state.palette();
    let mut lines: Vec<Line<'static>> = Vec::new();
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
            }
            Some(Role::Assistant) => {
                let total_chars = m.total_chars();
                let visible_chars = visible_chars_of(idx);
                let visible_text = visible_text_of(idx);

                if continues_turn(idx) && !visible_text.is_empty() {
                    lines.push(Line::from(""));
                }

                if !continues_turn(idx) {
                    let end = (idx + 1..msg_count)
                        .find(|&i| !continues_turn(i))
                        .unwrap_or(msg_count);
                    activity = TurnActivity::of(&messages[idx..end], live_thought(end - 1));
                    lines.extend(activity.header(state.thinking_visible, pal));
                }
                if let Some(t) = m.thinking.as_deref().filter(|t| !t.is_empty()) {
                    if state.thinking_visible {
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
                push_subagent_lines(&mut lines, &m.subagents, state.thinking_visible, pal);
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
                    push_markdown_lines(
                        &mut lines,
                        Span::styled(
                            mark,
                            Style::default().fg(mark_fg).add_modifier(Modifier::BOLD),
                        ),
                        "  ",
                        visible_text,
                        pal,
                    );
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
                // After the text: a round's calls follow the reply that made them.
                for e in &m.effects {
                    lines.push(effect_row(e, activity.name_width, pane_width, spinner, pal));
                    if state.thinking_visible && !e.running {
                        push_effect_output(&mut lines, e, pal);
                    }
                }
                if let Some(foot) = &m.footer {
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
    lines
}
