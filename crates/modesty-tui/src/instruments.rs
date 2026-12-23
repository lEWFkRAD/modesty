//! Event-loop snapshots only. Decode history records changes, not redraws.
use crate::{display_width, sanitize_single_line, truncate_to_width, AppState, Role};
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
    Frame,
};
use std::{collections::VecDeque, time::Instant};

#[derive(Debug, Default, Clone)]
pub(crate) struct Samples {
    rates: VecDeque<f64>,
    usage: Option<[u64; 4]>,
    phase: Option<(Instant, &'static str)>,
    turn: Option<Instant>,
    first_ms: Option<u128>,
    pub(crate) cache_hit: Option<f64>,
}
pub(crate) fn observe(s: &mut AppState, event: &modesty_core::StreamEvent) {
    use modesty_core::StreamEvent::*;
    let h = &mut s.dark.samples;
    let phase = match event {
        ContentDelta { text } | ReasoningDelta { text } if text.is_empty() => return,
        ContentDelta { .. } => "Text",
        ReasoningDelta { .. } => "Reasoning",
        ToolCallProgress { .. } => "Tool input",
        ToolCallHeartbeat { .. } => "Tool heartbeat",
        ToolExecuted { .. } => "Tool result",
        Done { trace } => {
            h.usage = Some([
                trace.prompt_tokens,
                trace.completion_tokens,
                trace.cached_prompt_tokens,
                trace.context_tokens,
            ]);
            h.record(trace.decode_tok_s);
            "Done"
        }
        Error { .. } => "Error",
        _ => "Event",
    };
    let now = Instant::now();
    h.phase = Some((now, phase));
    if s.turn_active {
        s.last_event_at = Some(now);
    }
}
pub(crate) fn quiet(s: &AppState) -> Option<u64> {
    if !s.is_streaming() || !s.pending_queue.is_empty() {
        return None;
    }
    s.last_event_at
        .max(s.turn_started)
        .map(|t| t.elapsed().as_secs())
        .filter(|v| *v >= 20)
}
impl Samples {
    pub(crate) fn first_delta(&mut self, start: Option<Instant>) {
        if let Some(t) = start.filter(|_| self.turn != start || self.first_ms.is_none()) {
            self.turn = start;
            self.first_ms = Some(t.elapsed().as_millis());
        }
    }
    fn record(&mut self, v: f64) {
        if !v.is_finite() || v <= 0.0 || self.rates.back() == Some(&v) {
            return;
        }
        if self.rates.len() == 24 {
            self.rates.pop_front();
        }
        self.rates.push_back(v);
    }
    fn spark(&self, n: usize) -> String {
        let tail = self.rates.iter().skip(self.rates.len().saturating_sub(n));
        let peak = tail.clone().copied().fold(0.0, f64::max);
        if peak == 0.0 {
            return "—".into();
        }
        tail.map(|v| ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][((v / peak) * 7.).round() as usize])
            .collect()
    }
}
pub(crate) fn sample(s: &mut AppState) {
    let h = &mut s.dark.samples;
    h.record(s.last_tok_s);
    let Some(start) = s.turn_started else { return };
    if h.turn != Some(start) {
        h.turn = Some(start);
        h.first_ms = None;
    }
    // Client-observed first text or reasoning, never an empty assistant shell.
    if h.first_ms.is_none()
        && s.messages.last().is_some_and(|m| {
            m.role == Some(Role::Assistant)
                && m.created_at.is_some_and(|t| t >= start)
                && (!m.text.is_empty() || m.thinking.as_ref().is_some_and(|x| !x.is_empty()))
        })
    {
        h.first_ms = Some(start.elapsed().as_millis());
    }
}
pub(crate) fn corner(f: &mut Frame, a: Rect, s: &AppState) {
    let p = s.palette();
    if a.height >= 5 {
        crate::wire::dock(f, a, s);
        if !s.dark.pulse || a.width < 33 {
            return;
        }
    } else if s.dark.fun && (s.dark.docked || s.dark.pet) {
        f.render_widget(
            Paragraph::new(crate::mouse::badge(s)),
            Rect::new(a.right() - 18, a.y, 18, 1),
        );
    }
    if a.height < 2 || a.width < 31 {
        return;
    }
    // Before the first measurement every cell would be a dash, so show nothing.
    let measured = s.last_tok_s > 0.
        || s.kv_used > 0
        || s.dark.samples.first_ms.is_some()
        || s.dark.samples.cache_hit.is_some();
    if !measured && !s.is_streaming() {
        return;
    }
    let speed = if s.last_tok_s.is_finite() && s.last_tok_s > 0. {
        format!("{:.1}", s.last_tok_s)
    } else {
        "—".into()
    };
    let cap = capacity(s);
    let ctx_pct = if cap > 0 && s.kv_used > 0 {
        Some(100. * s.kv_used as f64 / cap as f64)
    } else {
        None
    };
    let ctx = ctx_pct.map_or_else(|| "—".into(), |v| format!("{v:.0}%"));
    let ctx_col = match ctx_pct {
        Some(v) if v >= 90.0 => p.err,
        Some(v) if v >= 75.0 => p.warn,
        _ => p.text,
    };
    let first = s.dark.samples.first_ms.map_or_else(
        || "—".into(),
        |n| {
            if n >= 1000 {
                format!("{:.1}s", n as f64 / 1000.)
            } else {
                format!("{n}ms")
            }
        },
    );
    let cache = s
        .dark
        .samples
        .cache_hit
        .map_or_else(|| "—".into(), |v| format!("{v:.0}%"));
    let cache_col = match s.dark.samples.cache_hit {
        Some(v) if v >= 50.0 => p.ok,
        _ => p.text,
    };
    let spark = if s.dark.samples.rates.len() >= 2 {
        s.dark.samples.spark(6)
    } else {
        String::new()
    };
    let rate = format!("{speed} tok/s");
    if a.height >= 5 {
        let width = a.width - if a.height >= 7 { 20 } else { 16 };
        let rows = [
            ("OUT", rate, p.accent),
            ("CTX", ctx, ctx_col),
            ("KV", cache, cache_col),
            ("TTFT", first, p.text),
        ];
        for (i, (label, value, val_col)) in rows.into_iter().enumerate() {
            let line = Line::from(vec![
                Span::styled(format!("{label:<4}"), Style::default().fg(p.dim)),
                Span::styled(format!("{value:>12}"), Style::default().fg(val_col)),
            ]);
            f.render_widget(
                Paragraph::new(line).right_aligned(),
                Rect::new(a.x, a.y + i as u16 + u16::from(a.height >= 7), width, 1),
            );
        }
        return;
    }
    let bottom = if a.width >= 40 {
        format!("CTX {ctx:>4}   KV {cache:>4}   TTFT {first:>6}")
    } else {
        format!("CTX {ctx}   TTFT {first}")
    };
    let rate_line = if !spark.is_empty() && a.width >= 40 {
        Line::from(vec![
            Span::styled(format!("{spark} "), Style::default().fg(p.secondary)),
            Span::styled(rate, Style::default().fg(p.text)),
        ])
    } else {
        Line::from(Span::styled(rate, Style::default().fg(p.text)))
    };
    f.render_widget(
        Paragraph::new(rate_line).right_aligned(),
        Rect::new(a.x, a.y, a.width - 18, 1),
    );
    f.render_widget(
        Paragraph::new(bottom)
            .right_aligned()
            .style(Style::default().fg(p.muted)),
        Rect::new(a.x, a.y + 1, a.width - 2, 1),
    );
}
fn capacity(s: &AppState) -> u64 {
    if s.kv_total > 0 {
        return s.kv_total;
    }
    s.basalt
        .as_ref()
        .filter(|b| b.reachable && b.telemetry)
        .map_or(0, |b| b.ctx)
}
fn mission_rows(s: &AppState, w: usize, h: usize) -> Vec<Line<'static>> {
    let p = s.palette();
    let ink = |c| Style::default().fg(c);
    let text = |v: &str, n| {
        truncate_to_width(
            &sanitize_single_line(v)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            n,
        )
    };
    let mut rows = Vec::new();
    let pair = |left: String, right: String, c| {
        let left = truncate_to_width(&left, w.saturating_sub(display_width(&right) + 1));
        let gap = w.saturating_sub(display_width(&left) + display_width(&right));
        Line::from(vec![
            Span::styled(left, ink(c)),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, ink(p.muted)),
        ])
    };
    let mut hits = s.mission.hits.borrow_mut();
    hits.clear();
    let agents = &s.session_subagents;
    let tasks = &s.active_todos;
    let running = agents.iter().filter(|a| a.status == "running").count();
    let done = tasks
        .iter()
        .filter(|t| crate::render::task_done(&t.status))
        .count();
    let pulse = if s.motion_enabled {
        ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][s.dark.frame as usize % 10]
    } else {
        "▶"
    };
    let summary = if w >= 35 {
        format!("{running} live / {}   Ctrl+F", agents.len())
    } else {
        format!("{running} live")
    };
    rows.push(pair("01  AGENTS".into(), summary, p.secondary));
    let task_reserve = if tasks.is_empty() {
        1
    } else {
        (tasks.len() + 2).min(h.saturating_sub(1).div_ceil(2))
    };
    let limit = h.saturating_sub(task_reserve);
    let mut list = agents.iter().enumerate().collect::<Vec<_>>();
    list.sort_by_key(|(_, a)| match a.status.as_str() {
        "running" => 0,
        "failed" | "error" => 1,
        "paused" => 2,
        "done" | "completed" => 4,
        _ => 3,
    });
    let start = list
        .iter()
        .position(|(_, a)| s.mission.selected == Some(format!("a:{}", a.id)))
        .unwrap_or(0);
    for (_, a) in &list {
        hits.push((Rect::default(), format!("a:{}", a.id)));
    }
    list.rotate_left(start);
    let priority = list
        .iter()
        .take_while(|(_, a)| matches!(a.status.as_str(), "running" | "failed" | "error" | "paused"))
        .count();
    let mut shown = 0;
    for (i, a) in list {
        let remain = agents.len() - shown;
        let free = limit.saturating_sub(rows.len());
        if free == 0 || (free == 1 && remain > 1 && shown > 0) {
            break;
        }
        let (mark, color) = match a.status.as_str() {
            "running" => (pulse, p.accent),
            "paused" => ("Ⅱ", p.warn),
            "done" | "completed" => ("✓", p.ok),
            "failed" | "error" => ("!", p.err),
            _ => ("·", p.dim),
        };
        let first = rows.len();
        let seconds = a.elapsed_ms / 1000;
        let time = if seconds >= 60 {
            format!("{}m{:02}s", seconds / 60, seconds % 60)
        } else {
            format!("{:.1}s", a.elapsed_ms as f64 / 1000.)
        };
        let state = text(&a.status, 10);
        let role = text(&a.role, 18);
        rows.push(pair(
            format!("{mark}  A{:02}  {role}", i + 1),
            format!("{state}  {time}"),
            color,
        ));
        shown += 1;
        if matches!(a.status.as_str(), "running" | "paused" | "failed" | "error") {
            let floor = (remain - 1)
                .min(free.saturating_sub(1))
                .min(priority.saturating_sub(shown).max(usize::from(remain > 1)));
            if free > 1 + floor {
                let step = if a.max_steps > 0 {
                    format!("{}/{} steps budget", a.step, a.max_steps)
                } else {
                    format!("{} steps", a.step)
                };
                let calls = format!("{} calls", a.tool_calls);
                let n = w.saturating_sub(step.len() + calls.len() + 8).min(12);
                let filled = if a.max_steps > 0 {
                    ((a.step as u128 * n as u128) / a.max_steps as u128).min(n as u128) as usize
                } else {
                    0
                };
                let meter = if a.max_steps > 0 && n >= 4 {
                    format!("{}{}  ", "━".repeat(filled), "┄".repeat(n - filled))
                } else {
                    String::new()
                };
                rows.push(pair(format!("   {meter}{step}"), calls, p.text));
            }
            if free > 2 + floor && !a.last_activity.is_empty() {
                rows.push(Line::styled(
                    format!("   ↳ {}", text(&a.last_activity, w.saturating_sub(5))),
                    ink(p.muted),
                ));
            }
        }
        let idx = (start + shown - 1) % agents.len();
        hits[idx].0 = Rect::new(0, first as u16, 1, (rows.len() - first) as u16);
        if s.mission.selected.as_ref() == Some(&hits[idx].1) {
            rows[first] = rows[first]
                .clone()
                .style(Style::default().add_modifier(ratatui::style::Modifier::REVERSED));
        }
    }
    if shown < agents.len() && rows.len() < limit {
        rows.push(Line::styled(
            format!("  +{} more · Ctrl+F", agents.len() - shown),
            ink(p.dim),
        ));
    }
    if agents.is_empty() && rows.len() < limit {
        rows.push(Line::styled("  No agents running", ink(p.dim)));
    }
    if rows.len() + tasks.len() + 4 <= h {
        rows.push(Line::default());
    }
    rows.push(pair(
        "02  TASKS".into(),
        format!("{done}/{} done", tasks.len()),
        p.secondary,
    ));
    if tasks.is_empty() {
        if rows.len() < h {
            rows.push(Line::styled("  No tasks yet", ink(p.dim)));
        }
        return rows;
    }
    if rows.len() + 2 < h && w >= 14 && tasks.len() != h - rows.len() {
        let n = w.saturating_sub(6);
        let filled = done * n / tasks.len();
        rows.push(Line::from(vec![
            Span::styled("━".repeat(filled), ink(p.ok)),
            Span::styled("─".repeat(n - filled), ink(p.border)),
            Span::styled(format!("  {:>3}%", done * 100 / tasks.len()), ink(p.text)),
        ]));
    }
    let room = h.saturating_sub(rows.len());
    let mut order = tasks.iter().collect::<Vec<_>>();
    if tasks.len() > room {
        order.sort_by_key(|t| {
            if crate::render::task_active(&t.status)
                || matches!(t.status.as_str(), "blocked" | "failed")
            {
                0
            } else if crate::render::task_done(&t.status) {
                2
            } else {
                1
            }
        });
    }
    let count = if room > 1 && tasks.len() > room {
        room - 1
    } else {
        room.min(tasks.len())
    };
    let mut extra = room.saturating_sub(tasks.len());
    let body = w.saturating_sub(2);
    let start = order
        .iter()
        .position(|t| s.mission.selected == Some(format!("t:{}", t.id)))
        .unwrap_or(0);
    for t in &order {
        hits.push((Rect::default(), format!("t:{}", t.id)));
    }
    order.rotate_left(start);
    for (j, t) in order.into_iter().take(count).enumerate() {
        let first = rows.len();
        let active = crate::render::task_active(&t.status);
        let (mark, c, fg) = if active {
            ("▶", p.accent, p.text)
        } else if crate::render::task_done(&t.status) {
            ("✓", p.ok, p.dim)
        } else {
            match t.status.as_str() {
                "pending" | "queued" => ("○", p.dim, p.muted),
                "blocked" | "failed" | "error" => ("!", p.err, p.err),
                "cancelled" | "canceled" => ("×", p.dim, p.dim),
                _ => ("·", p.dim, p.muted),
            }
        };
        let mut label = text(&t.content, body.saturating_mul(3));
        if mark == "!" || mark == "·" {
            label = format!("{}: {label}", text(&t.status, 10));
        }
        let mut lead = mark;
        for n in 0..3 {
            let can_wrap = extra > 0
                && body > 3
                && n < if active { 2 } else { 1 }
                && display_width(&label) > body;
            let cut = if can_wrap {
                let prefix = truncate_to_width(&label, body);
                let prefix = prefix.trim_end_matches('…');
                prefix.rfind(' ').filter(|i| *i > 0).unwrap_or(prefix.len())
            } else {
                0
            };
            let piece = if cut > 0 {
                label[..cut].to_owned()
            } else {
                truncate_to_width(&label, body)
            };
            rows.push(Line::from(vec![
                Span::styled(format!("{lead} "), ink(c)),
                Span::styled(piece, ink(fg)),
            ]));
            if cut == 0 {
                break;
            }
            extra -= 1;
            lead = " ";
            label = label[cut..].trim_start().to_owned();
        }
        let idx = agents.len() + (start + j) % tasks.len();
        hits[idx].0 = Rect::new(0, first as u16, 1, (rows.len() - first) as u16);
        if s.mission.selected.as_ref() == Some(&hits[idx].1) {
            rows[first] = rows[first]
                .clone()
                .style(Style::default().add_modifier(ratatui::style::Modifier::REVERSED));
        }
    }
    if count < tasks.len() && rows.len() < h {
        rows.push(Line::styled(
            format!("  +{} more tasks", tasks.len() - count),
            ink(p.dim),
        ));
    }
    rows
}

fn row(label: &str, value: String, color: Color, mono: bool) -> Line<'static> {
    let style = if mono {
        Style::default()
    } else {
        Style::default().fg(color)
    };
    Line::from(vec![
        Span::styled(format!("▎ {label:<10} "), style),
        Span::raw(value.split_whitespace().collect::<Vec<_>>().join(" ")),
    ])
}
pub(crate) fn panel(f: &mut Frame, area: Rect, s: &AppState, mission: bool) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut lines = Vec::new();
    let mut add = |key: &str, v: String, c| lines.push(row(key, v, c, s.no_color));
    let pal = s.palette();
    let deck_bg = pal.deck_bg();
    let frame_block = ratatui::widgets::Block::default()
        .borders(ratatui::widgets::Borders::LEFT)
        .border_style(Style::default().fg(pal.hairline))
        .style(Style::default().bg(deck_bg));
    let framed = frame_block.inner(area);
    let accent = pal.secondary;
    let live = pal.accent;
    let running = s
        .session_subagents
        .iter()
        .filter(|a| a.status == "running")
        .count();
    if mission {
        f.render_widget(frame_block, area);
        if framed.width < 3 || framed.height == 0 {
            return;
        }
        let task = s
            .mission
            .selected
            .as_deref()
            .and_then(|id| id.strip_prefix("t:"))
            .and_then(|id| s.active_todos.iter().find(|t| t.id == id))
            .filter(|_| s.mission.focused);
        let depth = if task.is_some() {
            (framed.height / 3).min(framed.height.saturating_sub(4))
        } else {
            0
        };
        let body = mission_rows(
            s,
            framed.width.saturating_sub(2) as usize,
            (framed.height - depth) as usize,
        );
        let inner = framed.inner(ratatui::layout::Margin {
            horizontal: 1,
            vertical: 0,
        });
        f.render_widget(
            Paragraph::new(body).style(Style::default().bg(deck_bg).fg(pal.text)),
            inner,
        );
        for (r, _) in s.mission.hits.borrow_mut().iter_mut() {
            r.x = inner.x;
            r.y += inner.y;
            r.width = inner.width;
        }
        if let Some(t) = task {
            let detail = format!(
                "{} · {} · Pg↑↓ Esc\n{}",
                sanitize_single_line(&t.id),
                sanitize_single_line(&t.status),
                sanitize_single_line(&t.content)
            );
            f.render_widget(
                Paragraph::new(detail)
                    .wrap(ratatui::widgets::Wrap { trim: false })
                    .scroll((s.mission.scroll.min(65535) as u16, 0))
                    .style(Style::default().fg(pal.text).bg(pal.surface_hi)),
                Rect::new(inner.x, inner.bottom() - depth, inner.width, depth),
            );
        }
        return;
    } else {
        let b = s.basalt.as_ref();
        let h = &s.dark.samples;
        let activity = if !s.pending_queue.is_empty() {
            "Approval needed".into()
        } else if !s.is_streaming() {
            "Idle".into()
        } else if let Some(n) = quiet(s) {
            format!("No events {n}s")
        } else if let Some((at, name)) = h
            .phase
            .filter(|(at, _)| s.turn_started.is_some_and(|start| *at >= start))
        {
            format!("{name} {}s ago", at.elapsed().as_secs())
        } else {
            "Waiting".into()
        };
        add("ACTIVITY", activity, live);
        add(
            "01 ENGINE",
            match b {
                None => "Unknown",
                Some(x) if !x.reachable => "Unreachable",
                Some(x) if !x.telemetry => "Reachable",
                Some(x) if x.loaded => "Loaded",
                _ => "Not loaded",
            }
            .into(),
            accent,
        );
        add("Model", s.active_model.clone(), accent);
        add(
            "Last rate",
            if s.last_tok_s.is_finite() && s.last_tok_s > 0. {
                format!("{:.1} tok/s", s.last_tok_s)
            } else {
                "—".into()
            },
            accent,
        );
        add(
            "TTFT (UI)",
            s.dark
                .samples
                .first_ms
                .map_or_else(|| "—".into(), |v| format!("{v} ms")),
            accent,
        );
        let cap = capacity(s);
        let count = |n: u64| if n == 0 { "—".into() } else { n.to_string() };
        add(
            "02 CONTEXT",
            format!(
                "{} / {}",
                count(if matches!(h.usage, Some([_, _, _, 0])) {
                    0
                } else {
                    s.kv_used
                }),
                count(cap)
            ),
            accent,
        );
        let [input, output, cached, ctx] = h.usage.unwrap_or_default();
        add(
            "Free est.",
            if ctx > 0 && s.kv_used > 0 && cap >= s.kv_used {
                format!("{} tokens", cap - s.kv_used)
            } else {
                "—".into()
            },
            accent,
        );
        add(
            "Last in/out",
            format!("{} / {}", count(input), count(output)),
            accent,
        );
        add(
            "Cached",
            if cached > 0 && cached <= input {
                format!("{cached} ({:.1}%)", 100. * cached as f64 / input as f64)
            } else {
                "—".into()
            },
            accent,
        );
        add("Rate trace", h.spark(24), accent);
        if let Some(x) = b.filter(|x| x.reachable && x.telemetry) {
            if x.vram_total_mib > 0. && x.vram_used_mib.is_finite() {
                add(
                    "GPU VRAM",
                    format!(
                        "{:.1} / {:.1} GiB",
                        x.vram_used_mib / 1024.,
                        x.vram_total_mib / 1024.
                    ),
                    accent,
                );
            }
            if x.temp_c > 0. && x.temp_c.is_finite() {
                add("GPU temp", format!("{:.0} °C", x.temp_c), accent);
            }
        }
        add("03 SESSION", format!("{} agents running", running), accent);
        add(
            "Turn",
            s.turn_started.map_or_else(
                || "Idle".into(),
                |t| format!("{:.1}s", t.elapsed().as_secs_f64()),
            ),
            if s.turn_active { live } else { Color::Gray },
        );
        add("TIR hops", s.tir_hops.len().to_string(), accent);
        add(
            "Recovery",
            format!("{} folds / {} rollbacks", s.folds, s.rollbacks),
            accent,
        );
        add("Approvals", s.pending_queue.len().to_string(), accent);
    }
    f.render_widget(Clear, area);
    f.render_widget(frame_block, area);
    if framed.width >= 2 && framed.height > 0 {
        let inner = framed.inner(ratatui::layout::Margin {
            horizontal: 1,
            vertical: 0,
        });
        f.render_widget(
            Paragraph::new(lines).style(Style::default().bg(deck_bg).fg(pal.text)),
            inner,
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mock_events() {
        let mut s = AppState {
            turn_active: true,
            turn_started: Instant::now().checked_sub(std::time::Duration::from_secs(30)),
            ..Default::default()
        };
        assert!(quiet(&s).is_some());
        for event in [
            modesty_core::StreamEvent::ContentDelta {
                text: "hello".into(),
            },
            modesty_core::StreamEvent::Done {
                trace: modesty_rsi::TurnTrace {
                    prompt_tokens: 400,
                    completion_tokens: 20,
                    context_tokens: 80,
                    cached_prompt_tokens: 100,
                    decode_tok_s: 22.,
                    ..Default::default()
                },
            },
        ] {
            observe(&mut s, &event);
            s.apply_event(&event);
            assert_eq!(quiet(&s), None);
        }
        assert_eq!(s.dark.samples.usage, Some([400, 20, 100, 80]));
        assert_eq!(s.dark.samples.rates.len(), 1);
    }
    #[test]
    fn no_synthetic_samples() {
        let mut h = Samples::default();
        for v in [0., -1., f64::NAN, f64::INFINITY] {
            h.record(v)
        }
        assert_eq!(h.spark(8), "—");
        h.record(1.);
        h.record(1.);
        h.record(10.);
        assert_eq!(h.spark(8), "▂█");
    }
    #[test]
    fn bounded_tail() {
        let mut h = Samples::default();
        for i in 1..100 {
            h.record(i as f64);
        }
        assert_eq!(h.rates.len(), 24);
        assert_eq!(h.spark(8).chars().count(), 8);
        assert_eq!(h.rates.back(), Some(&99.));
    }
}
#[cfg(test)]
mod mission_tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    fn demo() -> AppState {
        let info = modesty_core::SubagentInfo {
            id: "sub-42".into(),
            parent_session_id: "sess-1".into(),
            scope: Some("code".into()),
            role: "research".into(),
            persona: "research".into(),
            model: "inkling2-mini".into(),
            thinking_level: "high".into(),
            read_only: false,
            status: "running".into(),
            step: 3,
            max_steps: 8,
            elapsed_ms: 4100,
            tir_hops: 5,
            tool_calls: 2,
            last_activity: "Matching dates across source records".into(),
            prompt: "Add steering bar".into(),
            prompt_preview: "Add steering bar".into(),
            summary: String::new(),
            steering_count: 1,
            created_at: "2026-12-04T00:00:00Z".into(),
            updated_at: "2026-12-04T00:00:04Z".into(),
        };
        let mut s = AppState {
            theme: crate::TuiTheme::AfterDark,
            motion_enabled: false,
            ..Default::default()
        };
        for i in 0..5 {
            let mut a = info.clone();
            a.id = format!("agent-{i}");
            a.role = ["research", "extract", "research", "review", "research"][i].into();
            a.elapsed_ms = 17900 + i as u64 * 3100;
            if i > 0 {
                a.status = "done".into();
                a.step = 8;
            }
            s.session_subagents.push(a);
        }
        for (i, title) in [
            "Inventory local copies",
            "Collect archive releases",
            "Index source documents",
            "Reconcile publication dates against the original source documents",
            "Pull court records",
            "Extract tables from the archive",
            "Build a canonical dataset",
            "Normalize names and entities",
            "Count mentions by source",
            "Build timeline and event network",
            "Cross-check claims against the index",
            "Generate a heat map",
            "Save findings with citations",
        ]
        .iter()
        .enumerate()
        {
            s.active_todos.push(modesty_core::TodoItem {
                id: i.to_string(),
                content: title.to_string(),
                status: match i {
                    0 | 1 => "done",
                    2 => "completed",
                    3 => "active",
                    _ => "pending",
                }
                .into(),
            });
        }
        s
    }
    #[test]
    fn compact_mission_keeps_active_and_counts() {
        let mut s = demo();
        s.active_todos[3].status = "in_progress".into();
        s.active_todos[3].content = "Inspect 界 documents".into();
        s.session_subagents[0].max_steps = 0;
        for h in [5, 8, 12, 16, 24, 42] {
            let rows = mission_rows(&s, 37, h);
            assert!(rows.len() <= h);
            assert!(rows.iter().all(|r| r.width() <= 37));
            let all = rows.iter().map(|r| r.to_string()).collect::<String>();
            assert!(
                all.contains("▶ Inspect 界")
                    && all.contains("3/13 done")
                    && !all.contains("/0 steps"),
                "{all}"
            );
        }
        assert_eq!(
            crate::render::format_todo_summary(&s.active_todos)
                .unwrap()
                .2,
            "Inspect 界 documents"
        );
    }
    #[test]
    fn checklist_and_agents() {
        let s = demo();
        let mut t = Terminal::new(TestBackend::new(52, 36)).unwrap();
        t.draw(|f| panel(f, f.area(), &s, true)).unwrap();
        let text = t
            .backend()
            .buffer()
            .content()
            .chunks(52)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("3/13 done")
                && text.contains("✓ Inventory")
                && text.contains("○ Pull court")
                && text.contains("Reconcile publication")
                && text.contains("3/8 steps")
                && text.contains("Ctrl+F"),
            "{text}"
        );
    }
}
