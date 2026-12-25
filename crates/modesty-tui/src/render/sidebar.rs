use crate::*;
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph},
    Frame,
};
use std::time::Instant;
use unicode_width::UnicodeWidthChar;

pub(crate) fn bar_meter(pct: u32, width: usize) -> String {
    let clamped = pct.min(100) as usize;
    let filled = (clamped * width + 50) / 100;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "━".repeat(filled), "─".repeat(empty))
}

pub(crate) fn led_bar_line(pct: u32, width: usize, active: Color, off: Color) -> Line<'static> {
    let clamped = pct.min(100) as usize;
    let filled = if pct > 0 {
        ((clamped * width + 50) / 100).max(1).min(width)
    } else {
        0
    };
    let empty = width.saturating_sub(filled);
    if filled == 0 {
        return Line::from(Span::styled("▫".repeat(empty), Style::default().fg(off)));
    }
    // Brand gradient: the filled cells glow from the active color toward a hot,
    // brightened tip, giving the telemetry lane a sense of energy.
    let hot = brighten_rgb(active, 0.42);
    let mut spans: Vec<Span<'static>> = Vec::with_capacity(filled + 1);
    for i in 0..filled {
        let t = if filled <= 1 {
            1.0
        } else {
            i as f32 / (filled - 1) as f32
        };
        spans.push(Span::styled(
            "▪".to_string(),
            Style::default().fg(lerp_rgb(active, hot, t)),
        ));
    }
    spans.push(Span::styled("▫".repeat(empty), Style::default().fg(off)));
    Line::from(spans)
}

pub(crate) fn render_sidebar(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width < 4 || area.height < 2 {
        return;
    }
    let pal = state.palette();
    let deck_bg = pal.deck_bg();
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(pal.hairline))
        .style(Style::default().bg(deck_bg));
    let raw_inner = block.inner(area);
    f.render_widget(block, area);
    let inner = Rect::new(
        raw_inner.x.saturating_add(1),
        raw_inner.y.saturating_add(1),
        raw_inner.width.saturating_sub(2).max(1),
        raw_inner.height.saturating_sub(1).max(1),
    );

    let (vram_pct, vram_label) = match &state.basalt {
        Some(b)
            if b.reachable
                && b.telemetry
                && b.vram_used_mib.is_finite()
                && b.vram_total_mib.is_finite()
                && b.vram_total_mib > 0.0 =>
        {
            let ratio = (b.vram_used_mib / b.vram_total_mib) * 100.0;
            let pct = if ratio.is_finite() {
                ratio.round().clamp(0.0, 100.0) as u32
            } else {
                0
            };
            (
                pct,
                format!(
                    "{:.1}/{:.0}GiB",
                    b.vram_used_mib / 1024.0,
                    b.vram_total_mib / 1024.0
                ),
            )
        }
        Some(b) if b.reachable && b.telemetry => (0, "no GPU".to_string()),
        Some(b) if b.reachable => (0, "remote".to_string()),
        None => (0, "connecting".to_string()),
        _ => (0, "offline".to_string()),
    };

    let kv_total = if state.kv_total > 0 {
        state.kv_total
    } else {
        state.basalt.as_ref().map(|b| b.ctx).unwrap_or(0)
    };
    let kv_pct = state
        .kv_used
        .saturating_mul(100)
        .saturating_add(kv_total / 2)
        .checked_div(kv_total)
        .unwrap_or(0)
        .min(100) as u32;
    let bar_w = inner.width.clamp(8, 22) as usize;

    let is_instrument = matches!(state.theme, TuiTheme::Instrument | TuiTheme::Brand);
    let kv_led_color = if kv_pct >= 90 {
        pal.err
    } else if kv_pct >= 75 {
        pal.warn
    } else {
        pal.tir
    };

    let mut items: Vec<ListItem> = vec![
        ListItem::from(Line::from(vec![
            Span::styled("◈ ", Style::default().fg(pal.accent)),
            Span::styled(
                if is_instrument {
                    "TELEMETRY"
                } else {
                    "telemetry"
                },
                if is_instrument {
                    Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
                },
            ),
        ])),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(vec![
            Span::styled(
                if is_instrument { "VRAM  " } else { "vram  " },
                Style::default().fg(pal.dim),
            ),
            Span::styled(vram_label, Style::default().fg(pal.muted)),
        ])),
        ListItem::from(if is_instrument {
            led_bar_line(vram_pct, bar_w, pal.accent, pal.border)
        } else {
            Line::from(Span::styled(
                bar_meter(vram_pct, bar_w),
                Style::default().fg(pal.accent),
            ))
        }),
        ListItem::from(Line::from(vec![
            Span::styled(
                if is_instrument { "KV    " } else { "kv    " },
                Style::default().fg(pal.dim),
            ),
            Span::styled(
                format!("{}% · {}", kv_pct, state.kv_used),
                Style::default().fg(pal.muted),
            ),
        ])),
        ListItem::from(if is_instrument {
            led_bar_line(kv_pct, bar_w, kv_led_color, pal.border)
        } else {
            Line::from(Span::styled(
                bar_meter(kv_pct, bar_w),
                Style::default().fg(pal.tir),
            ))
        }),
        ListItem::from(Line::from(vec![
            Span::styled(
                if is_instrument { "FLOW  " } else { "flow  " },
                Style::default().fg(pal.dim),
            ),
            Span::styled(
                if state.last_tok_s.is_finite() && state.last_tok_s > 0. {
                    format!("{:.0} t/s", state.last_tok_s)
                } else {
                    "— t/s".into()
                },
                Style::default().fg(pal.ok),
            ),
            Span::styled(
                format!(" · {}rb {}f", state.rollbacks, state.folds),
                Style::default().fg(pal.dim),
            ),
        ])),
        ListItem::from(Line::from("")),
        ListItem::from(Line::from(vec![
            Span::styled("◈ ", Style::default().fg(pal.accent)),
            Span::styled(
                if is_instrument { "STEPS" } else { "tir hops" },
                if is_instrument {
                    Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
                },
            ),
        ])),
    ];

    if state.tir_hops.is_empty() {
        items.push(ListItem::from(Line::from(Span::styled(
            "  —",
            Style::default().fg(pal.border),
        ))));
    } else {
        for h in state.tir_hops.iter().rev().take(6) {
            items.push(ListItem::from(Line::from(Span::styled(
                format!("  {h}"),
                Style::default().fg(pal.tir),
            ))));
        }
    }

    if !state.session_subagents.is_empty() {
        items.push(ListItem::from(Line::from("")));
        items.push(ListItem::from(Line::from(vec![
            Span::styled("◈ ", Style::default().fg(pal.accent)),
            Span::styled(
                if is_instrument {
                    "SUBAGENTS (^f)"
                } else {
                    "subagents (^f)"
                },
                if is_instrument {
                    Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
                },
            ),
        ])));
        for sa in state.session_subagents.iter().take(5) {
            let (glyph, col) = match sa.status.as_str() {
                "running" => ("●", pal.accent),
                "paused" => ("⏸", pal.warn),
                "done" | "stopped" => ("✓", pal.ok),
                _ => ("✗", pal.err),
            };
            let step_str = if sa.max_steps > 0 {
                format!(" {}/{}", sa.step, sa.max_steps)
            } else {
                String::new()
            };
            items.push(ListItem::from(Line::from(vec![
                Span::styled(format!("  {glyph} "), Style::default().fg(col)),
                Span::styled(
                    sa.role.chars().take(12).collect::<String>(),
                    Style::default().fg(pal.text),
                ),
                Span::styled(step_str, Style::default().fg(pal.dim)),
            ])));
            if !sa.last_activity.trim().is_empty() {
                let clean_act: String = sanitize_single_line(&sa.last_activity)
                    .chars()
                    .take(22)
                    .collect();
                items.push(ListItem::from(Line::from(Span::styled(
                    format!("    {clean_act}"),
                    Style::default().fg(pal.dim),
                ))));
            }
        }
    }

    if let Some(cp) = &state.latest_checkpoint {
        let short_tree: String = cp.tree_hash.chars().take(8).collect();
        let label_preview: String = cp.label.chars().take(14).collect();
        items.push(ListItem::from(Line::from("")));
        items.push(ListItem::from(Line::from(vec![
            Span::styled("◈ ", Style::default().fg(pal.accent)),
            Span::styled(
                if is_instrument {
                    "CHECKPOINT (/undo)"
                } else {
                    "checkpoint (/undo)"
                },
                if is_instrument {
                    Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
                },
            ),
        ])));
        items.push(ListItem::from(Line::from(vec![
            Span::styled("  ⟲ ", Style::default().fg(pal.ok)),
            Span::styled(short_tree, Style::default().fg(pal.muted)),
            if label_preview.is_empty() {
                Span::raw("")
            } else {
                Span::styled(format!(" · {label_preview}"), Style::default().fg(pal.dim))
            },
        ])));
    }

    items.push(ListItem::from(Line::from("")));
    items.push(ListItem::from(Line::from(vec![
        Span::styled("◈ ", Style::default().fg(pal.accent)),
        Span::styled(
            if is_instrument { "KEYS" } else { "keys" },
            if is_instrument {
                Style::default().fg(pal.dim).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC)
            },
        ),
    ])));
    for (k, d) in [
        ("^g", "scope"),
        ("^f", "subagents"),
        ("^S", "spec ×4"),
        ("^e", "sentinels"),
        ("^d", "morning"),
        ("^m", "model"),
        ("^t", "thinking"),
        ("^s", "sessions"),
        ("^b", "hide rail"),
        ("tab", "trace"),
        ("esc", "stop / clear"),
    ] {
        items.push(ListItem::from(Line::from(vec![
            Span::styled(format!("  {k:<5} "), Style::default().fg(pal.muted)),
            Span::styled(d, Style::default().fg(pal.dim)),
        ])));
    }

    f.render_widget(List::new(items), inner);
}

/// Truncate `s` to at most `max` display columns, appending an ellipsis when cut.
fn truncate_to_width(s: &str, max: usize) -> String {
    if display_width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        w += cw;
        out.push(ch);
    }
    out.push('…');
    out
}

pub(crate) fn render_reactive_hairline(f: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = state.palette();
    let spark = brighten_rgb(pal.accent, 0.68);
    let now = Instant::now();
    let anim = state.anim_secs();

    let pad_x: usize = if area.width >= 20 { 2 } else { 1 };
    let usable = (area.width as usize).saturating_sub(pad_x * 2);
    if usable == 0 {
        return;
    }

    // The live status owns the row: only its text is shortened, so the elapsed time or
    // stall notice after it always stays visible. Its orb lines up with the reply
    // indicator above and the prompt below.
    let fit_status = |lead: String, status: &str, tail: String| {
        let room = usable.saturating_sub(display_width(&lead) + display_width(&tail));
        let fitted = format!("{lead}{}{tail}", truncate_to_width(status, room));
        truncate_to_width(&fitted, usable)
    };
    let hint = if let Some(st) = state
        .live_status
        .as_deref()
        .or_else(|| state.is_streaming().then_some("Waiting"))
    {
        if let Some(deaf) = crate::instruments::quiet(state) {
            fit_status("○ ".into(), st, format!(" · no activity {deaf}s · esc "))
        } else {
            let orb = if !state.is_streaming() {
                "·"
            } else if !state.motion_enabled {
                "▸"
            } else {
                ORB_FRAMES[((anim * 5.0) as usize) % ORB_FRAMES.len()]
            };
            let elapsed = state
                .turn_started
                .map(|t| format!(" {:.1}s", t.elapsed().as_secs_f64()))
                .unwrap_or_default();
            fit_status(
                format!("{orb} "),
                st,
                if state.is_streaming() {
                    format!("{elapsed} · esc stop ")
                } else {
                    "  ".into()
                },
            )
        }
    } else if state.scroll > 0 {
        if state.input.is_empty() {
            format!("  ↑ {} lines above latest · End to return", state.scroll)
        } else {
            format!("  ↑ {} lines above latest", state.scroll)
        }
    } else if state.latest_checkpoint.is_some() {
        "  ↵ send · /undo · /help".to_string()
    } else {
        if state.dark.layout == "zen" {
            String::new()
        } else if state.input.is_empty() {
            "  ? Shortcuts   / Commands   @ Files".into()
        } else if state.input.starts_with('/') && !state.input.contains(' ') {
            "  ↑↓ Choose   Tab Complete   Enter Run".into()
        } else {
            "  Ctrl+J New line   Enter Send".into()
        }
    };
    let hint_w = Span::raw(&hint).width();
    // A live status is always shown, first, with the hairline filling the rest of the row.
    // When idle the hairline comes first and the hint follows only if it comfortably fits.
    let active = state.live_status.is_some() || state.is_streaming();
    let show_hint = active || usable > hint_w + 10;
    let line_w = if show_hint {
        usable.saturating_sub(hint_w)
    } else {
        usable
    };

    let key_ripple = if state.motion_enabled {
        state.last_key_at.and_then(|t| {
            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
            if ms < 420.0 {
                let p = ms / 420.0;
                let fade = (1.0 - p).powf(1.35);
                let center = (state.last_key_col + 2) as f32;
                let radius = 3.0 + p * 10.5;
                Some((center, radius, fade))
            } else {
                None
            }
        })
    } else {
        None
    };

    let send_comet = if state.motion_enabled {
        state.send_pulse_at.and_then(|t| {
            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
            if ms < 480.0 {
                let p = ms / 480.0;
                let head = p * (line_w as f32 + 16.0) - 4.0;
                let fade = (1.0 - p).powf(0.75);
                Some((head, fade))
            } else {
                None
            }
        })
    } else {
        None
    };

    let done_breath = if state.motion_enabled {
        state.done_flash_at.and_then(|t| {
            let ms = now.duration_since(t).as_secs_f32() * 1000.0;
            if ms < 640.0 {
                Some((1.0 - ms / 640.0).powf(1.4))
            } else {
                None
            }
        })
    } else {
        None
    };

    let streaming_wave = state.is_streaming() && state.motion_enabled;
    let is_thinking_phase = state
        .live_status
        .as_deref()
        .is_some_and(|s| s.contains("think") || s.contains("⚡") || s.contains("connect"));
    let (wave_a, wave_b) = if is_thinking_phase {
        (pal.tir, pal.accent)
    } else {
        (pal.accent, pal.secondary)
    };

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(line_w + 6);
    spans.push(Span::raw(" ".repeat(pad_x)));

    // Subtle glass base seam: softer hairline at rest, silky dual-chromatic sheen on activity.
    let seam_base = if pal.hairline != Color::Reset {
        pal.hairline
    } else {
        pal.border
    };
    let is_after_dark = state.theme == TuiTheme::AfterDark;
    let ambient_mix = if is_after_dark { 0.10 } else { 0.16 };
    let ripple_gain = if is_after_dark { 0.78 } else { 0.95 };

    let denom = line_w.saturating_sub(1).max(1) as f32;
    let c1 = ((anim * 1.85).sin() * 0.5 + 0.5) * (line_w as f32);
    let c2 = ((anim * 1.25 + 2.4).cos() * 0.5 + 0.5) * (line_w as f32);
    let sigma = (line_w as f32 * 0.20).max(6.0);

    for x in 0..line_w {
        let xf = x as f32;
        let u = xf / denom;
        let ambient = lerp_rgb(pal.accent, pal.secondary, u);
        let mut fg = lerp_rgb(seam_base, ambient, ambient_mix);

        if streaming_wave {
            let d1 = xf - c1;
            let d2 = xf - c2;
            let w1 = (-((d1 * d1) / (2.0 * sigma * sigma))).exp();
            let w2 = (-((d2 * d2) / (2.0 * sigma * sigma))).exp();
            fg = lerp_rgb(fg, wave_a, w1 * 0.80);
            fg = lerp_rgb(fg, wave_b, w2 * 0.76);
            if w1 * w2 > 0.35 {
                fg = lerp_rgb(fg, spark, (w1 * w2 - 0.35) * 0.85);
            }
        }
        if let Some((center, radius, fade)) = key_ripple {
            let dist = (xf - center).abs();
            if dist < radius * 2.4 {
                let g = (-((dist * dist) / (2.0 * radius * radius))).exp() * fade;
                let target = if dist < 2.2 {
                    spark
                } else if dist < radius * 0.85 {
                    pal.accent
                } else {
                    pal.secondary
                };
                fg = lerp_rgb(fg, target, g * ripple_gain);
            }
        }
        if let Some((head, fade)) = send_comet {
            let behind = head - xf;
            if (-2.5..=20.0).contains(&behind) {
                let g = if behind < 0.0 {
                    (1.0 + behind / 2.5).max(0.0)
                } else {
                    (1.0 - behind / 20.0).powf(1.45)
                } * fade;
                let target = if behind < 2.5 {
                    spark
                } else if behind < 7.5 {
                    pal.accent
                } else if behind < 14.0 {
                    pal.secondary
                } else {
                    pal.tir
                };
                fg = lerp_rgb(fg, target, g);
            }
        }
        if let Some(fade) = done_breath {
            let harmonic = lerp_rgb(pal.ok, pal.accent, u);
            fg = lerp_rgb(fg, harmonic, fade * 0.72);
        }

        spans.push(Span::styled("─", Style::default().fg(fg)));
    }

    if show_hint {
        if active {
            // Jewel-like live status hierarchy: glowing orb + crisp status text + soft tail.
            if let Some(first_ch) = hint.chars().next() {
                let first_len = first_ch.len_utf8();
                let orb_fg = if state.is_streaming() {
                    let phase = ((anim * 4.2).sin() + 1.0) * 0.5;
                    lerp_rgb(pal.accent, pal.secondary, phase)
                } else if hint.contains('✓') {
                    pal.ok
                } else if hint.contains('⚠') {
                    pal.warn
                } else {
                    pal.accent
                };
                let rest = &hint[first_len..];
                let (body, tail) = if let Some(pos) = rest.find(" · esc") {
                    (&rest[..pos], &rest[pos..])
                } else {
                    (rest, "")
                };
                let body_fg = if state.is_streaming() {
                    lerp_rgb(pal.text, pal.accent, 0.22)
                } else if rest.contains('✓') {
                    pal.ok
                } else if rest.contains('⚠') {
                    pal.warn
                } else if rest.contains('♡') || rest.contains('♥') {
                    pal.secondary
                } else {
                    pal.muted
                };
                let mut status_spans = vec![
                    Span::styled(
                        first_ch.to_string(),
                        Style::default().fg(orb_fg).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(body.to_string(), Style::default().fg(body_fg)),
                ];
                if !tail.is_empty() {
                    status_spans.push(Span::styled(tail.to_string(), Style::default().fg(pal.dim)));
                }
                for (i, sp) in status_spans.into_iter().enumerate() {
                    spans.insert(1 + i, sp);
                }
            }
        } else {
            spans.push(Span::styled(hint, Style::default().fg(pal.dim)));
        }
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
