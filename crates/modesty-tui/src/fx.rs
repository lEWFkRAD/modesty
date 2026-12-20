//! Frame-local light passes. Never move cells or rewrite graphemes.
use crate::{
    themes::{MOUSE_COMPACT_ROWS, MOUSE_STANDARD_ROWS},
    ActiveModal, AppState,
};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier},
};

pub(crate) fn paint(f: &mut ratatui::Frame, s: &AppState) {
    let t = s.dark.step;
    if t >= 8 || s.no_color || !s.motion_enabled || s.selection.is_some() || s.pending().is_some() {
        return;
    }
    let mut a = f.area();
    if a.is_empty() {
        return;
    }
    let effect = s.dark.effect;
    match (&s.modal, effect) {
        (Some(ActiveModal::CommandPalette(_)), "palette") => {
            // Interior common to the centered palette sizes; don't repeat fuzzy filtering.
            let w = ((u32::from(a.width) * 72 / 100) as u16)
                .clamp(48, 92)
                .min(a.width.saturating_sub(2));
            let h = 19.min(a.height.saturating_sub(2));
            a = Rect::new(a.x + (a.width - w) / 2, a.y + (a.height - h) / 2, w, h);
            // Locate actual border for short result lists.
            let b = f.buffer_mut();
            let Some(top) =
                (a.y..a.bottom()).find(|&y| matches!(b[(a.x, y)].symbol(), "╭" | "┌" | "╔"))
            else {
                return;
            };
            let bottom = (top..a.bottom())
                .find(|&y| matches!(b[(a.x, y)].symbol(), "╰" | "└" | "╚"))
                .unwrap_or(a.bottom());
            a = Rect::new(a.x, top, w, bottom - top);
        }
        (None, "palette") => return,
        (None, _) => {}
        _ => return,
    }
    if effect == "sidebar" {
        if !s.sidebar_visible || a.width < 88 || (s.split_pane.visible && a.width >= 96) {
            return;
        }
        a.x = a.right() - 27;
        a.width = 27;
    }
    let pal = s.palette();
    pass(f.buffer_mut(), a, effect, t, s.dark.fun, pal);
}

// Integer interpolation keeps the hot path independent of gamma/pow routines.
fn mix(base: Color, light: Color, k: u16) -> Color {
    let Color::Rgb(r, g, b) = light else {
        return light;
    };
    let Color::Rgb(x, y, z) = base else {
        return light;
    };
    let blend = |a: u8, b: u8| ((u16::from(a) * (100 - k) + u16::from(b) * k) / 100) as u8;
    Color::Rgb(blend(x, r), blend(y, g), blend(z, b))
}

fn pass(b: &mut Buffer, a: Rect, e: &str, t: u8, fun: bool, p: crate::Palette) {
    if t >= 8 || a.is_empty() {
        return;
    }
    let t = u16::from(t);
    let w = a.width.min(240);
    let h = a.height.min(80);
    let amber = Color::Rgb(255, 190, 91);
    let mint = Color::Rgb(112, 235, 172);
    let rose = Color::Rgb(255, 107, 122);
    if e == "startup" {
        // Match the actual ASCII emblem, including its margins, not punctuation in chat.
        for rows in [MOUSE_STANDARD_ROWS, MOUSE_COMPACT_ROWS] {
            let n = rows[0].0.len() as u16;
            if w < n || h < rows.len() as u16 {
                continue;
            }
            for y in a.y..=a.y + h - rows.len() as u16 {
                for x in a.x..=a.x + w - n {
                    if b[(x + n / 2 - 1, y)].symbol() != "/" {
                        continue;
                    }
                    if !rows.iter().enumerate().all(|(j, (line, _))| {
                        line.len() == usize::from(n)
                            && line.bytes().enumerate().all(|(i, c)| {
                                b[(x + i as u16, y + j as u16)].symbol().as_bytes() == [c]
                            })
                    }) {
                        continue;
                    }
                    for (j, (line, _)) in rows.iter().enumerate() {
                        for (i, c) in line.bytes().enumerate() {
                            if c == b' ' {
                                continue;
                            }
                            let cell = &mut b[(x + i as u16, y + j as u16)];
                            let arrival = ((i * 13 + j * 7 + i * j) % 7) as u16;
                            if arrival > t {
                                cell.modifier.insert(Modifier::DIM)
                            } else if arrival == t {
                                cell.fg = amber;
                                cell.modifier.insert(Modifier::BOLD)
                            }
                        }
                    }
                    return;
                }
            }
        }
        return;
    }
    let decay: u16 = [32, 64, 90, 72, 49, 30, 16, 6][t as usize];
    for j in 0..h {
        let y = a.bottom() - h + j;
        let row = |i: u16| &b[(a.x + i, y)];
        let mut light = p.accent;
        match e {
            "code" => {
                let sign = (0..w.min(16))
                    .map(row)
                    .find(|c| !matches!(c.symbol(), " " | "│" | "┃" | "▏"));
                light = match sign.map(|c| c.symbol()) {
                    Some("+") => mint,
                    Some("-" | "−") => rose,
                    _ => continue,
                };
            }
            "tool" => {
                if j + 7 < h && !(0..w.min(48)).any(|i| row(i).fg == p.warn) {
                    continue;
                }
                light = amber;
            }
            "error" => {
                if j + 4 < h && !(0..w.min(64)).any(|i| row(i).fg == p.err) {
                    continue;
                }
                light = rose;
            }
            "success" => {
                if j + 6 < h {
                    continue;
                }
                light = mint;
            }
            "model" if j + 3 < h && j > 1 => continue,
            "model" | "sidebar" | "session" | "palette" => {}
            _ => return,
        }
        for i in 0..w {
            let phase = i * 8 / w;
            let strength = match e {
                "palette" => match (j * 7 / h).cmp(&t) {
                    std::cmp::Ordering::Greater => 0,
                    std::cmp::Ordering::Equal => 78,
                    _ => 18u16.saturating_sub(t * 2),
                },
                "sidebar" => {
                    if 7 - phase > t {
                        0
                    } else if 7 - phase == t {
                        85
                    } else {
                        16
                    }
                }
                "session" => {
                    let d = (i * 9 / w + j * 2 / h).abs_diff(t * 10 / 7);
                    58u16.saturating_sub(d * 25)
                }
                "model" => {
                    if i % 5 == 4 {
                        0
                    } else {
                        90u16.saturating_sub((i / 5 * 8 / w.div_ceil(5)).abs_diff(t) * 48)
                    }
                }
                "success" => {
                    if (i * 17 + j * 31 + t * 7) % (if fun { 13 } else { 23 }) == 0 {
                        95
                    } else {
                        0
                    }
                }
                "error" => {
                    if i < 40 {
                        decay
                    } else {
                        0
                    }
                }
                "code" => decay.saturating_sub(phase.abs_diff(t) * 5),
                _ => 90u16.saturating_sub(phase.abs_diff(t) * 52),
            };
            let cell = &mut b[(a.x + i, y)];
            if cell
                .modifier
                .intersects(Modifier::REVERSED | Modifier::HIDDEN)
                || (cell.bg != Color::Reset && cell.bg != p.bg && cell.bg != p.code_bg)
            {
                continue;
            }
            let glyph = cell.symbol();
            if glyph.len() != 1
                && !matches!(
                    glyph,
                    "─" | "│" | "╭" | "╮" | "╰" | "╯" | "┃" | "▏" | "✓" | "−"
                )
            {
                continue;
            }
            if glyph == " " {
                continue;
            }
            if strength == 0 {
                if (e == "sidebar" && 7 - phase > t) || (e == "palette" && j * 7 / h > t) {
                    cell.modifier.insert(Modifier::DIM)
                }
                continue;
            }
            if e == "error" && j + 4 < h && cell.fg != p.err {
                continue;
            }
            cell.fg = mix(
                if cell.fg == Color::Reset {
                    p.text
                } else {
                    cell.fg
                },
                light,
                strength,
            );
            if strength >= 75 {
                cell.modifier.insert(Modifier::BOLD)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_content_and_disabled_frames() {
        let p = AppState::default().palette();
        let original = Buffer::with_lines(["+ green 文字", "- red text"]);
        for effect in [
            "code", "tool", "palette", "sidebar", "session", "error", "success", "model",
        ] {
            let mut changed = false;
            for t in 0..=8 {
                let mut b = original.clone();
                pass(&mut b, original.area, effect, t, true, p);
                if t == 8 {
                    assert_eq!(b, original)
                }
                changed |= b != original;
                for (a, c) in b.content.iter().zip(&original.content) {
                    assert_eq!(a.symbol(), c.symbol());
                    if !c.symbol().is_ascii() {
                        assert_eq!(a, c)
                    }
                }
            }
            assert!(changed, "{effect}");
        }
    }
    #[test]
    fn emblem_assembles_without_replacing_glyphs() {
        let mut b = Buffer::with_lines(MOUSE_COMPACT_ROWS.iter().map(|r| r.0));
        let a = b.area;
        let original = b.clone();
        pass(
            &mut b,
            a,
            "startup",
            0,
            false,
            AppState::default().palette(),
        );
        assert_ne!(b, original);
        assert!(b
            .content
            .iter()
            .zip(original.content.iter())
            .all(|(x, y)| x.symbol() == y.symbol()));
    }
}
