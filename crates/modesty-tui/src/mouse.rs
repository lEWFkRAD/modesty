//! A pocket companion. All animation phases come from the UI clock.
use crate::state::AppState;
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Clear},
    Frame,
};
use std::time::{SystemTime, UNIX_EPOCH};
const FUR: Color = Color::Rgb(234, 216, 255);
const ROSE: Color = Color::Rgb(255, 161, 191);
const GOLD: Color = Color::Rgb(255, 219, 139);
const SKY: Color = Color::Rgb(135, 208, 246);
const IRIS: Color = Color::Rgb(182, 126, 255);

fn ink(mono: bool, c: Color) -> Style {
    if mono {
        Style::default()
    } else {
        Style::default().fg(c)
    }
}

// Gregorian year within a March-based 400-year cycle, UTC.
fn hat(days: u64) -> &'static str {
    let d = (days % 146097 + 719468) % 146097;
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let day = d - (365 * y + y / 4 - y / 100);
    match (5 * day + 2) / 153 {
        7 => "_/\\_",
        9 => "◢°",
        10 if day < 313 => "♛",
        2 => "✿",
        _ => "",
    }
}

pub(crate) fn badge(s: &AppState) -> Line<'static> {
    let d = &s.dark;
    let t = d.frame;
    let status = s
        .live_status
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|&k| status.contains(k));
    let flip = t % 6 < 3;
    let (left, face, right, color) = if d.waking {
        ("╲", "ᘛ(˘ω˘)ᘚ", "╱", GOLD)
    } else if !s.pending_queue.is_empty() || has(&["waiting for your", "awaiting approval"]) {
        ("", "◖(•ω°)◗", if flip { " ?" } else { "  ?" }, GOLD)
    } else if has(&[
        "offline",
        "disconnected",
        "unreachable",
        "connection refused",
        "network error",
    ]) {
        ("☂ ", "◖(•. •)◗", " ˎˎ", SKY)
    } else if d.failed {
        ("", "◖(•︿•)◗", if flip { "ˑ" } else { "¸" }, IRIS)
    } else if d.celebrate {
        if flip {
            ("✧", "◖(^ω^)◗", "✧", GOLD)
        } else {
            ("✦╱", "◖(˄ω˄)◗", "╲✦", GOLD)
        }
    } else if d.pet {
        ("♥ ", "◖(˘ω˘)◗", " ♡", ROSE)
    } else if s.turn_active
        && has(&[
            "build",
            "cargo",
            "shell",
            "terminal",
            "exec_command",
            "compile",
            "run_command",
        ])
        && s.phase_started
            .or(s.turn_started)
            .is_some_and(|i| i.elapsed().as_secs() >= 30)
    {
        ("", "◖(-ω-)◗", if flip { " ☕" } else { " ˚☕" }, GOLD)
    } else if s.turn_active
        && has(&[
            "web",
            "search",
            "fetch",
            "research",
            "browse",
            "grep",
            "read_file",
        ])
    {
        (
            "",
            if flip {
                "◖(‹ω‹)◗"
            } else {
                "◖(›ω›)◗"
            },
            [" [•··]", " [·•·]", " [··•]", " [·•·]"][(t / 2 % 4) as usize],
            SKY,
        )
    } else if s.turn_active
        && has(&[
            "code",
            "write",
            "edit",
            "patch",
            "shell",
            "terminal",
            "build",
            "cargo",
            "exec_command",
        ])
    {
        ("", "◖(•ω•)◗", if flip { "و₎ </>" } else { "₍و </>" }, ROSE)
    } else if s.turn_active {
        (
            "",
            if flip {
                "◖(•ω•)◝"
            } else {
                "◜(•ω•)◗"
            },
            [" ·", " ··", " ···"][(t / 4 % 3) as usize],
            IRIS,
        )
    } else {
        let cap = if d.fun {
            hat(SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                / 86400)
        } else {
            ""
        };
        (cap, idle(t), if t % 40 < 20 { "〰" } else { "∿" }, ROSE)
    };
    // Pin the face and the following scope to separate terminal cell columns.
    let mut line = Line::default();
    for (text, width, tint) in [(left, 4, color), (face, 8, FUR), (right, 6, color)] {
        let span = Span::styled(text, ink(s.no_color, tint));
        let cells = span.width();
        if cells <= width {
            line.spans.push(span);
            line.spans.push(Span::raw(" ".repeat(width - cells)));
        } else {
            line.spans.push(Span::raw(" ".repeat(width)));
        }
    }
    line
}
fn idle(t: u64) -> &'static str {
    match t % 601 {
        590..=597 => "╎◖(°ω•)◗",
        _ if t % 53 >= 51 => "◖(˘ω˘)◗",
        _ => "◖(•ω•)◗",
    }
}

pub(crate) fn sleep(f: &mut Frame, area: Rect, s: &AppState) {
    scene(f, area, s.dark.frame, s.dark.dream, s.no_color)
}
fn scene(f: &mut Frame, a: Rect, t: u64, dream: bool, mono: bool) {
    if a.width == 0 || a.height == 0 {
        return;
    }
    f.render_widget(Clear, a);
    if !mono {
        f.render_widget(
            Block::default().style(Style::default().bg(Color::Rgb(13, 12, 32))),
            a,
        )
    }
    let (w, h) = (a.width, a.height);
    let (cx, cy) = (w / 2, h / 2);
    let mut put = |x: u16, y: u16, text: &str, c: Color| {
        let line = Line::styled(text, ink(mono, c));
        if y < h && x < w && line.width() <= usize::from(w - x) {
            f.render_widget(line, Rect::new(a.x + x, a.y + y, w - x, 1))
        }
    };
    if dream {
        // One star per patch; independent pulse phases keep the sky from flashing.
        for y in (0..h).step_by(4) {
            for x in (0..w).step_by(10) {
                let seed =
                    (u64::from(y) * 65537 + u64::from(x)).wrapping_mul(0x9e3779b97f4a7c15) >> 24;
                let px = x.saturating_add((seed % 10) as u16);
                let py = y.saturating_add((seed / 10 % 4) as u16);
                if px.abs_diff(cx) < 15 && py.abs_diff(cy) < 5 {
                    continue;
                }
                let (glyph, c) = match (t / 5 + seed) % 23 {
                    0 => ("✦", GOLD),
                    1 | 22 => ("✧", SKY),
                    2..=6 => ("⋆", IRIS),
                    _ => ("·", Color::Rgb(83, 78, 132)),
                };
                put(px, py, glyph, c);
            }
        }
        if h >= 14 && w >= 28 {
            let y = cy / 2 - 1;
            put(w / 5, y - 1, "☾", GOLD);
            for x in 0..w {
                let phase = (u64::from(x) + t / 3) % 32;
                let dy = [0, 1, 2, 3, 3, 2, 1, 0][(phase / 4) as usize];
                if x % 2 == 0 {
                    put(
                        x,
                        y + dy,
                        ["⠂", "⠄", "⠁"][(x % 3) as usize],
                        Color::Rgb(91, 91, 168),
                    )
                }
            }
            let x = (t / 4 % u64::from(w - 6)) as u16;
            put(x, y, "⟡─▷", GOLD);
        }
    }
    if w < 26 || h < 9 {
        let text = if w >= 11 {
            "◖(˘ω˘)◗ zZ"
        } else if w >= 5 {
            "(˘ω˘)"
        } else {
            "z"
        };
        put((w - Line::from(text).width() as u16) / 2, cy, text, FUR);
        return;
    }
    let x = cx - 12;
    let y = cy - 2;
    put(
        x + 2,
        y - 2,
        ["z", " z ˚", "  z Z", "   Z ˚"][(t / 9 % 4) as usize],
        SKY,
    );
    put(
        x,
        y,
        if t % 42 < 21 {
            "    ╭──╮   ╭──────╮"
        } else {
            "    ╭──╮    ╭────╮"
        },
        FUR,
    );
    put(x, y + 1, "   ( ◡  )─╯        ╲", FUR);
    put(x + 5, y + 1, "◡", ROSE);
    put(x, y + 2, "  ╱  ˘     ╭──╮     )", FUR);
    put(x, y + 3, " •﹏  ᵕᵕ───╯  ╰────╯╮", FUR);
    put(x + 1, y + 3, "•", ROSE);
    put(x, y + 4, "     ╭─╮            │", ROSE);
    put(x, y + 5, "     ╰─╯────────────╯", ROSE);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_cycle() {
        assert_ne!(idle(0), idle(51));
        assert_ne!(idle(0), idle(594));
        assert_eq!(idle(0), idle(53));
    }
    #[test]
    fn winter_caps() {
        assert_eq!(hat(0), "♛");
        assert_eq!(hat(364), "◢°");
    }
    #[test]
    fn sky_moves_and_still_is_repeatable() {
        use ratatui::{backend::TestBackend, Terminal};
        let render = |w, h, t| {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| scene(f, Rect::new(0, 0, w, h), t, true, false))
                .unwrap();
            term.backend().buffer().clone()
        };
        assert_eq!(render(44, 18, 0), render(44, 18, 0));
        assert_ne!(render(44, 18, 0), render(44, 18, 45));
        for w in 1..30 {
            render(w, 9, u64::MAX);
        }
    }
}
