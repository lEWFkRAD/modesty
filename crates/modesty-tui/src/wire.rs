//! Bilateral wire portrait. Two by four dots per terminal cell.
use ratatui::{
    style::{Color, Style},
    text::Line,
};
use std::sync::OnceLock;

type Point = (i32, i32);
fn draw(cols: usize, rows: usize) -> Vec<String> {
    let mut cells = vec![0u8; cols * rows];
    let mut dot = |x: i32, y: i32| {
        let x = x as usize;
        let y = y as usize;
        for px in [cols + x, cols - 1 - x] {
            cells[(y / 4) * cols + px / 2] |= [[1, 2, 4, 64], [8, 16, 32, 128]][px % 2][y % 4];
        }
    };
    let point = |(x, y): Point| {
        (
            (x * (cols as i32 - 2) + 30) / 60,
            1 + (y * (rows as i32 * 4 - 3) + 49) / 98,
        )
    };
    let mut path = |ps: &[Point]| {
        for edge in ps.windows(2) {
            let (x, y) = point(edge[0]);
            let (u, v) = point(edge[1]);
            let n = (u - x).abs().max((v - y).abs()).max(1);
            for i in 0..=n {
                dot(
                    (x * (n - i) + u * i + n / 2) / n,
                    (y * (n - i) + v * i + n / 2) / n,
                );
            }
        }
    };
    if cols <= 18 {
        // Simplify at 28 by 20 dots: preserve the ears and negative space.
        path(&[
            (12, 25),
            (21, 8),
            (39, 0),
            (56, 9),
            (60, 26),
            (51, 41),
            (30, 47),
        ]);
        path(&[(22, 34), (31, 12), (51, 16), (46, 33), (30, 47)]);
        path(&[(0, 23), (12, 25), (30, 47), (33, 62), (8, 86), (0, 92)]);
        path(&[(12, 25), (0, 43), (11, 60), (0, 81), (8, 86)]);
        path(&[(30, 47), (20, 52), (11, 60), (27, 62), (20, 52), (20, 59)]);
        path(&[(7, 79), (36, 70), (56, 76)]);
        path(&[(7, 83), (33, 82), (49, 96)]);
    } else {
        // Outer pinna, inner rim and the folds at the temple.
        path(&[
            (13, 22),
            (21, 10),
            (31, 2),
            (40, 0),
            (51, 5),
            (58, 14),
            (60, 26),
            (56, 37),
            (48, 44),
            (31, 49),
        ]);
        path(&[
            (23, 34),
            (29, 16),
            (38, 9),
            (48, 11),
            (54, 19),
            (52, 30),
            (43, 39),
            (28, 41),
        ]);
        path(&[
            (21, 10),
            (29, 16),
            (31, 2),
            (38, 9),
            (51, 5),
            (48, 11),
            (58, 14),
            (54, 19),
            (60, 26),
            (52, 30),
            (56, 37),
            (43, 39),
            (48, 44),
        ]);
        path(&[
            (0, 24),
            (13, 22),
            (23, 34),
            (28, 41),
            (31, 49),
            (36, 65),
            (19, 81),
            (10, 88),
            (0, 92),
        ]);
        path(&[(0, 24), (0, 39), (14, 32), (13, 22)]);
        path(&[(0, 24), (14, 32), (23, 34), (10, 56), (0, 39)]);
        path(&[(0, 39), (0, 75), (5, 80), (10, 56), (14, 32)]);
        path(&[(28, 41), (24, 48), (31, 49)]);
        path(&[
            (36, 65),
            (24, 60),
            (24, 48),
            (17, 49),
            (12, 56),
            (15, 62),
            (24, 60),
        ]);
        path(&[(10, 56), (15, 62), (17, 69), (36, 65)]);
        path(&[
            (15, 62),
            (5, 80),
            (17, 69),
            (19, 81),
            (5, 80),
            (0, 86),
            (0, 92),
        ]);
        path(&[(0, 75), (5, 80), (0, 80)]);
        path(&[(0, 86), (10, 88), (17, 69)]);
        path(&[(16, 55), (20, 52), (22, 55), (20, 58), (16, 55), (21, 55)]);
        // Swept whiskers.
        path(&[(7, 82), (23, 76), (38, 75), (52, 79)]);
        path(&[(9, 84), (25, 80), (38, 83), (48, 89)]);
        path(&[(10, 86), (22, 85), (31, 90), (37, 98)]);
        if cols >= 44 {
            for p in [
                (13, 22),
                (23, 34),
                (14, 32),
                (36, 65),
                (10, 56),
                (19, 81),
                (31, 49),
                (40, 0),
                (52, 30),
                (29, 16),
                (24, 60),
                (5, 80),
            ] {
                let (x, y) = point(p);
                dot(x + 1, y);
                dot(x, y + 1);
            }
        }
    }
    cells
        .chunks(cols)
        .map(|r| {
            r.iter()
                .map(|v| {
                    if *v == 0 {
                        ' '
                    } else {
                        char::from_u32(0x2800 + u32::from(*v)).unwrap()
                    }
                })
                .collect()
        })
        .collect()
}
pub(crate) fn portrait(
    width: u16,
    height: u16,
    mono: bool,
    anim_secs: f32,
    motion: bool,
    pal: crate::Palette,
) -> Vec<Line<'static>> {
    static SIZES: [OnceLock<Vec<String>>; 4] = [const { OnceLock::new() }; 4];
    let (tier, w, h) = if width >= 60 && height >= 31 {
        (0, 60, 25)
    } else if width >= 46 && height >= 25 {
        (1, 46, 19)
    } else if width >= 32 && height >= 19 {
        (2, 32, 13)
    } else {
        (3, 26, 10)
    };
    let rows = SIZES[tier].get_or_init(|| draw(w, h));
    if mono {
        return rows
            .iter()
            .map(|s| Line::styled(s.as_str(), Style::default()))
            .collect();
    }
    // Delicate pearlescent -> soft lavender/amber glass gradient across the wireframe,
    // with a slow liquid specular sheen drifting diagonally when motion is enabled.
    let top_tint = crate::lerp_rgb(pal.text, pal.secondary, 0.22);
    let mid_tint = pal.text;
    let bot_tint = crate::lerp_rgb(pal.text, pal.accent, 0.26);
    let specular = crate::brighten_rgb(crate::lerp_rgb(pal.accent, pal.secondary, 0.45), 0.55);
    let sweep = if motion {
        ((anim_secs * 0.65).sin() * 0.5 + 0.5) * 1.4 - 0.2
    } else {
        -10.0
    };
    let row_denom = rows.len().saturating_sub(1).max(1) as f32;
    let col_denom = w.saturating_sub(1).max(1) as f32;

    rows.iter()
        .enumerate()
        .map(|(ri, row)| {
            let v = ri as f32 / row_denom;
            let row_base = if v < 0.55 {
                crate::lerp_rgb(top_tint, mid_tint, v / 0.55)
            } else {
                crate::lerp_rgb(mid_tint, bot_tint, (v - 0.55) / 0.45)
            };
            if !motion {
                return Line::styled(row.as_str(), Style::default().fg(row_base));
            }
            // Group into 4-column horizontal shards for silky specular sweep at minimal span cost.
            let chars: Vec<char> = row.chars().collect();
            let mut spans = Vec::with_capacity(chars.len() / 4 + 2);
            for (ci, chunk) in chars.chunks(4).enumerate() {
                let u = ((ci * 4 + 2).min(w) as f32) / col_denom;
                let diag = u * 0.65 + v * 0.35;
                let dist = diag - sweep;
                let sheen = (-(dist * dist) / (2.0 * 0.085 * 0.085)).exp();
                let fg = crate::lerp_rgb(row_base, specular, sheen * 0.68);
                let s: String = chunk.iter().collect();
                spans.push(ratatui::text::Span::styled(s, Style::default().fg(fg)));
            }
            Line::from(spans)
        })
        .collect()
}
pub(crate) fn dock(f: &mut ratatui::Frame, a: ratatui::layout::Rect, s: &crate::AppState) {
    static ICON: OnceLock<Vec<String>> = OnceLock::new();
    static MINI: OnceLock<Vec<String>> = OnceLock::new();
    let (w, h, cache) = if a.height >= 7 {
        (18, 7, &ICON)
    } else {
        (14, 5, &MINI)
    };
    let p = s.palette();
    if a.width <= w as u16 || a.height < h as u16 {
        return;
    }
    let attention = !s.pending_queue.is_empty();
    let quiet = crate::instruments::quiet(s).is_some();
    let ink = if attention {
        p.warn
    } else if quiet {
        p.muted
    } else if s.dark.failed {
        p.err
    } else if s.dark.celebrate {
        p.ok
    } else if s.dark.pet {
        p.secondary
    } else {
        p.text
    };
    let scan = !attention
        && !quiet
        && s.is_streaming()
        && s.motion_enabled
        && s.last_event_at
            .is_some_and(|t| t.elapsed().as_millis() < 400);
    for (i, row) in cache.get_or_init(|| draw(w, h)).iter().enumerate() {
        let lit = scan && (s.dark.frame % h as u64) as usize == i;
        let twitch = s.motion_enabled
            && !attention
            && !quiet
            && (s.dark.pet || s.dark.celebrate)
            && i < 2
            && s.dark.frame % 6 < 2;
        let offset = if twitch { 1 } else { 0 };
        let style = if s.no_color {
            Style::default()
        } else {
            Style::default().fg(if lit { Color::Rgb(255, 112, 52) } else { ink })
        };
        f.render_widget(
            ratatui::widgets::Paragraph::new(row.as_str()).style(style),
            ratatui::layout::Rect::new(
                a.right() - w as u16 - 1 + offset,
                a.y + i as u16,
                w as u16,
                1,
            ),
        );
    }
}
#[test]
fn wire_sizes() {
    for (w, h) in [(14, 5), (18, 7), (60, 25), (46, 19), (32, 13), (26, 10)] {
        let art = draw(w, h);
        assert_eq!(art.len(), h);
        for s in art {
            assert_eq!(Line::from(s.as_str()).width(), w);
            assert!(s.chars().any(|c| c != ' '));
        }
    }
}
