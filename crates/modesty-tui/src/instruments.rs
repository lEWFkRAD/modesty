//! Event-loop snapshots only. Decode history records changes, not redraws.
use crate::{AppState, Role};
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
    turn: Option<Instant>,
    first_ms: Option<u128>,
    pub(crate) cache_hit: Option<f64>,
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
    let speed = if s.last_tok_s.is_finite() && s.last_tok_s > 0. {
        format!("{:.1}", s.last_tok_s)
    } else {
        "—".into()
    };
    let cap = capacity(s);
    let ctx = if cap > 0 && s.kv_used > 0 {
        format!("{:.0}%", 100. * s.kv_used as f64 / cap as f64)
    } else {
        "—".into()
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
    let rate = format!("{speed} tok/s");
    if a.height >= 5 {
        let width = a.width - if a.height >= 7 { 20 } else { 16 };
        let rows = [("OUT", rate), ("CTX", ctx), ("KV", cache), ("TTFT", first)];
        for (i, (label, value)) in rows.into_iter().enumerate() {
            let line = Line::from(vec![
                Span::styled(format!("{label:<4}"), Style::default().fg(p.dim)),
                Span::styled(
                    format!("{value:>12}"),
                    Style::default().fg(if i == 0 { p.accent } else { p.text }),
                ),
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
    for (y, width, text, color) in [
        (0, a.width - 18, rate, p.text),
        (1, a.width - 2, bottom, p.muted),
    ] {
        f.render_widget(
            Paragraph::new(text)
                .right_aligned()
                .style(Style::default().fg(color)),
            Rect::new(a.x, a.y + y, width, 1),
        );
    }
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
pub(crate) fn heartbeat(s: &AppState) -> String {
    let mut out = s.dark.samples.spark(8);
    if s.last_tok_s.is_finite() && s.last_tok_s > 0. {
        out += &format!(" {:.1} tok/s", s.last_tok_s);
    }
    let cap = capacity(s);
    if cap > 0 && s.kv_used > 0 {
        out += &format!("  CTX {:.0}%", 100. * s.kv_used as f64 / cap as f64);
    }
    out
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
    let accent = Color::LightCyan;
    let live = if s.dark.frame % 10 < 5 {
        Color::LightGreen
    } else {
        Color::Green
    };
    let running = s
        .session_subagents
        .iter()
        .filter(|a| a.status == "running")
        .count();
    if mission {
        let agents = &s.session_subagents;
        let tasks = &s.active_todos;
        add(
            "01 AGENTS",
            format!("{running} running / {}", agents.len()),
            accent,
        );
        let room = usize::from(area.height).saturating_sub(2);
        let slots = room.saturating_sub(tasks.len().min(room / 2));
        let mut list = agents.iter().collect::<Vec<_>>();
        list.sort_by_key(|a| match a.status.as_str() {
            "running" => 0,
            "paused" => 1,
            _ => 2,
        });
        for a in list.into_iter().take(slots) {
            add(
                &a.status,
                format!(
                    "{}  {}/{}  {:.1}s  {}",
                    a.role,
                    a.step,
                    a.max_steps,
                    a.elapsed_ms as f64 / 1000.,
                    a.last_activity
                ),
                if a.status == "running" {
                    live
                } else {
                    Color::Gray
                },
            );
        }
        add("02 TASKS", format!("{} total", tasks.len()), accent);
        let mut list = tasks.iter().collect::<Vec<_>>();
        list.sort_by_key(|t| match t.status.as_str() {
            "in_progress" => 0,
            "completed" => 2,
            _ => 1,
        });
        for t in list
            .into_iter()
            .take(room.saturating_sub(agents.len().min(slots)))
        {
            add(
                &t.status,
                t.content.clone(),
                if t.status == "in_progress" {
                    live
                } else {
                    Color::Gray
                },
            );
        }
    } else {
        let b = s.basalt.as_ref();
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
        add("Last rate", heartbeat(s), accent);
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
            "KV / ctx",
            format!("{} / {} tokens", count(s.kv_used), count(cap)),
            accent,
        );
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
        add("02 SESSION", format!("{} agents running", running), accent);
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
        add("Rate trace", s.dark.samples.spark(24), accent);
    }
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines), area);
}
#[cfg(test)]
mod tests {
    use super::*;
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
