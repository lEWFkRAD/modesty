//! Draws a widget: paper, picture, a soft shade behind the words, and the parts.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use chrono::NaiveDateTime;
use resvg::tiny_skia;
use serde::Serialize;
use serde_json::{Map, Value};

use super::text::{escaped, face, measure, wrap, Face};
use super::{
    art, icons, number, photo, text, Align, Part, Resets, Rgb, Size, Tap, TextSize, Tone, Widget,
    Words,
};

/// Space between the edge and the parts.
const EDGE: f32 = 16.0;
const GAP: f32 = 8.0;
const ROW_GAP: f32 = 10.0;
const COLUMN_GAP: f32 = 4.0;
const LINE: f32 = 1.2;
/// Words get smaller in these steps until everything fits.
const SHRINK: [f32; 6] = [1.0, 0.92, 0.84, 0.76, 0.68, 0.6];
const DARK: Rgb = Rgb(0x18, 0x15, 0x14);
const WHITE: Rgb = Rgb(0xff, 0xff, 0xff);
/// The longest side of a picture in pixels.
const MAX_PIXELS: f32 = 1600.0;

/// What a widget shows at one moment, and how large it is wanted.
#[derive(Debug, Clone)]
pub struct Look<'a> {
    /// Size in points; a phone may give a widget a little more or less than the usual size.
    pub width: f32,
    pub height: f32,
    /// Pixels per point.
    pub scale: f32,
    pub values: &'a Map<String, Value>,
    /// Values that nobody has looked up yet, shown as `…` and never as the sample.
    pub missing: &'a BTreeSet<String>,
    /// The clock where the phone is.
    pub now: NaiveDateTime,
    /// The phone draws running clocks itself: leave their place free.
    pub own_clocks: bool,
    /// The phone can show what is behind a widget: one that is only a picture comes without paper.
    pub see_through: bool,
}

/// A place in the picture that the phone puts something on. Points from the top left.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Spot {
    /// A key: `n` counts them from 0, as [`Widget::taps`] does.
    Key {
        n: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        text: String,
        opens: bool,
    },
    /// A clock that runs down to a moment.
    Clock {
        to: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        size: f32,
        color: String,
        font: &'static str,
        weight: u16,
    },
}

#[derive(Debug, Clone)]
pub struct Drawn {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub spots: Vec<Spot>,
    /// What stands on the widget, for people who have their phone read aloud.
    pub words: String,
    /// The color at its edge, for a phone that shows it in another shape. `clear` when it has none.
    pub paper: String,
    /// True when it looks different tomorrow without anything being looked up.
    pub changes_daily: bool,
}

/// A part with its place worked out. Items are placed from its top left.
#[derive(Default)]
struct Block {
    w: f32,
    h: f32,
    items: Vec<(f32, f32, Item)>,
}

enum Item {
    Svg(String),
    Spot(Spot),
}

impl Block {
    fn put(&mut self, x: f32, y: f32, other: Block) {
        self.items
            .extend(other.items.into_iter().map(|(a, b, i)| (x + a, y + b, i)));
    }
}

struct Pen<'a> {
    widget: &'a Widget,
    look: &'a Look<'a>,
    ink: Rgb,
    accent: Rgb,
    shrink: f32,
}

pub fn draw(widget: &Widget, look: &Look<'_>) -> Option<Drawn> {
    let (w, h) = (
        look.width.clamp(60.0, 800.0),
        look.height.clamp(40.0, 800.0),
    );
    let scale = look.scale.clamp(1.0, 4.0).min(MAX_PIXELS / w.max(h));
    let (px_w, px_h) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(px_w, px_h)?;
    if let Some(photo) = widget
        .photo
        .as_ref()
        .filter(|_| look.see_through && widget.size != Size::Medium)
    {
        return photo::alone(photo, widget.size.points(), &mut pixmap).then_some(Drawn {
            png: see_through_png_of(&pixmap)?,
            width: px_w,
            height: px_h,
            spots: Vec::new(),
            words: words_of(widget, look),
            paper: "clear".into(),
            changes_daily: false,
        });
    }
    let paint = |svg: &str, onto: &mut tiny_skia::Pixmap| -> Option<()> {
        let tree = text::tree(svg)?;
        let by = tiny_skia::Transform::from_scale(px_w as f32 / w, px_h as f32 / h);
        resvg::render(&tree, by, &mut onto.as_mut());
        Some(())
    };
    let open = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#
    );
    let (top, bottom) = widget.paper;
    paint(
        &format!(
            r#"{open}<linearGradient id="p" x2="0" y2="1"><stop stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient><rect width="{w}" height="{h}" fill="url(#p)"/></svg>"#,
            top.hex(),
            bottom.hex()
        ),
        &mut pixmap,
    )?;
    let pictured = match (&widget.photo, &widget.art) {
        (Some(photo), _) => photo::draw(photo, widget.size.points(), &mut pixmap),
        (None, Some(svg)) => art::draw(svg, &mut pixmap),
        (None, None) => false,
    };

    let words = widget.words.filter(|_| pictured);
    // The paper that the words stand on.
    let under = match words {
        Some(Words::Top) => vec![top],
        Some(Words::Bottom) => vec![bottom],
        None => vec![top, bottom],
    };
    let reads = |color: Rgb, least: f32| under.iter().all(|p| p.contrast(color) >= least);
    let ink = if reads(widget.ink, 2.4) {
        widget.ink
    } else {
        let least = |c: Rgb| under.iter().map(|p| p.contrast(c)).fold(99.0, f32::min);
        if least(WHITE) >= least(DARK) {
            WHITE
        } else {
            DARK
        }
    };
    let accent = if reads(widget.accent, 1.6) {
        widget.accent
    } else {
        ink
    };

    let (body, height) = SHRINK.iter().enumerate().find_map(|(i, &shrink)| {
        let pen = Pen {
            widget,
            look,
            ink,
            accent,
            shrink,
        };
        let (block, height) = pen.body(w - 2.0 * EDGE, h - 2.0 * EDGE, words.is_some());
        (height <= h - 2.0 * EDGE + 0.5 || i + 1 == SHRINK.len()).then_some((block, height))
    })?;
    let from_top = match words {
        Some(Words::Bottom) => (h - EDGE - height).max(EDGE),
        _ => EDGE,
    };

    let mut svg = open;
    if let Some(at) = words {
        let (paper, y1, y2) = match at {
            Words::Top => (top, 0, 1),
            Words::Bottom => (bottom, 1, 0),
        };
        // Strong up to the last word, however many there are, and gone soon after.
        let end = ((height + EDGE) / h).min(1.0);
        let gone = end + 34.0 / h;
        // Beside the words the picture stays as bright as it is drawn.
        let (side, clear) = ((EDGE + body.w + 14.0) / w, (EDGE + body.w + 80.0) / w);
        let _ = write!(
            svg,
            r#"<linearGradient id="s" x2="0" y1="{y1}" y2="{y2}" gradientUnits="objectBoundingBox"><stop stop-color="{c}" stop-opacity=".9"/><stop offset="{near}" stop-color="{c}" stop-opacity=".74"/><stop offset="{end}" stop-color="{c}" stop-opacity=".56"/><stop offset="{gone}" stop-color="{c}" stop-opacity="0"/></linearGradient><linearGradient id="b"><stop offset="{side}" stop-color="white"/><stop offset="{clear}" stop-color="white" stop-opacity=".12"/></linearGradient><mask id="m"><rect width="{w}" height="{h}" fill="url(#b)"/></mask><rect width="{w}" height="{h}" fill="url(#s)" mask="url(#m)"/>"#,
            c = paper.hex(),
            near = end * 0.6,
        );
    }
    let mut spots = Vec::new();
    for (x, y, item) in body.items {
        let (x, y) = (x + EDGE, y + from_top);
        match item {
            Item::Svg(part) => {
                let _ = write!(svg, r#"<g transform="translate({x:.2} {y:.2})">{part}</g>"#);
            }
            Item::Spot(spot) => spots.push(spot.moved(x, y, w, h)),
        }
    }
    svg.push_str("</svg>");
    paint(&svg, &mut pixmap)?;
    // A key in a row is laid out more than once while its place is found.
    spots.sort_by_key(|s| match s {
        Spot::Key { n, .. } => *n,
        Spot::Clock { .. } => usize::MAX,
    });
    Some(Drawn {
        png: png_of(&pixmap)?,
        width: px_w,
        height: px_h,
        spots,
        words: words_of(widget, look),
        paper: bottom.hex(),
        changes_daily: widget.resets != Resets::Never || counts_days(&widget.body),
    })
}

fn words_of(widget: &Widget, look: &Look<'_>) -> String {
    match spoken(&widget.body, look) {
        words if words.is_empty() => widget.name.clone(),
        words => words,
    }
}

impl Spot {
    /// Puts a spot in its place, with a little room around a key for a finger.
    fn moved(self, by_x: f32, by_y: f32, max_w: f32, max_h: f32) -> Self {
        match self {
            Spot::Key {
                n,
                x,
                y,
                w,
                h,
                text,
                opens,
            } => {
                let room = 5.0;
                let left = (x + by_x - room).max(0.0);
                let above = (y + by_y - room).max(0.0);
                Spot::Key {
                    n,
                    x: left,
                    y: above,
                    w: (x + by_x + w + room).min(max_w) - left,
                    h: (y + by_y + h + room).min(max_h) - above,
                    text,
                    opens,
                }
            }
            Spot::Clock {
                to,
                x,
                y,
                w,
                h,
                size,
                color,
                font,
                weight,
            } => Spot::Clock {
                to,
                x: x + by_x,
                y: y + by_y,
                w,
                h,
                size,
                color,
                font,
                weight,
            },
        }
    }
}

fn png_of(pixmap: &tiny_skia::Pixmap) -> Option<Vec<u8>> {
    let rgb: Vec<u8> = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[r, g, b, _]| [*r, *g, *b])
        .collect();
    encoded(pixmap, png::ColorType::Rgb, &rgb)
}

fn see_through_png_of(pixmap: &tiny_skia::Pixmap) -> Option<Vec<u8>> {
    let rgba: Vec<u8> = pixmap
        .pixels()
        .iter()
        .map(|dot| dot.demultiply())
        .flat_map(|dot| [dot.red(), dot.green(), dot.blue(), dot.alpha()])
        .collect();
    encoded(pixmap, png::ColorType::Rgba, &rgba)
}

fn encoded(pixmap: &tiny_skia::Pixmap, color: png::ColorType, dots: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, pixmap.width(), pixmap.height());
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(dots).ok()?;
    writer.finish().ok()?;
    Some(out)
}

fn counts_days(parts: &[Part]) -> bool {
    parts.iter().any(|part| match part {
        Part::Countdown { clock, .. } => !clock,
        Part::Row { items, .. } | Part::Column { items, .. } => counts_days(items),
        _ => false,
    })
}

/// The value itself for `"{key}"`, or the text as it is. `None` while it is not looked up.
fn value_of(raw: &Value, look: &Look<'_>) -> Option<Value> {
    let Some(key) = raw
        .as_str()
        .and_then(|s| s.trim().strip_prefix('{')?.strip_suffix('}'))
    else {
        return Some(raw.clone());
    };
    if look.missing.contains(key) {
        return None;
    }
    look.values.get(key).cloned()
}

/// A text with its `{key}`s filled in.
fn filled(text: &str, look: &Look<'_>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('}') else {
            rest = &rest[open..];
            break;
        };
        let key = &rest[open + 1..open + close];
        if look.missing.contains(key) {
            out.push('…');
        } else {
            match look.values.get(key) {
                Some(Value::String(s)) => out.push_str(s),
                Some(value) => out.push_str(&number(value).map(readable).unwrap_or_default()),
                None => {}
            }
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// `1240` as `1,240`, and at most two digits behind the point.
fn readable(n: f64) -> String {
    let n = (n * 100.0).round() / 100.0;
    let whole = n.abs().trunc();
    let digits = format!("{whole:.0}");
    let mut out = String::new();
    if n < 0.0 {
        out.push('-');
    }
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(d);
    }
    let rest = format!("{:.2}", n.abs() - whole);
    let rest = rest.trim_start_matches('0').trim_end_matches('0');
    if rest.len() > 1 {
        out.push_str(rest);
    }
    out
}

fn amount(raw: &Value, look: &Look<'_>) -> f64 {
    value_of(raw, look).as_ref().and_then(number).unwrap_or(0.0)
}

/// How much of the whole is there, from 0 to 1.
fn share(value: &Value, of: &Value, look: &Look<'_>) -> f32 {
    let whole = match amount(of, look) {
        n if n > 0.0 => n,
        _ => 1.0,
    };
    (amount(value, look) / whole).clamp(0.0, 1.0) as f32
}

fn left_words(to: NaiveDateTime, clock: bool, now: NaiveDateTime) -> (String, &'static str) {
    if clock {
        let minutes = (to - now).num_minutes().max(0);
        return (format!("{}:{:02}", minutes / 60, minutes % 60), "");
    }
    match (to.date() - now.date()).num_days() {
        0 => ("Today".to_string(), ""),
        1 => ("1".to_string(), "day"),
        n => (readable(n.max(0) as f64), "days"),
    }
}

fn spoken(parts: &[Part], look: &Look<'_>) -> String {
    let mut out: Vec<String> = Vec::new();
    for part in parts {
        let words = match part {
            Part::Text { text, .. } => filled(text, look),
            Part::Row { items, .. } | Part::Column { items, .. } => spoken(items, look),
            Part::Ring { value, of, .. } | Part::Bar { value, of } => {
                format!("{:.0} percent", share(value, of, look) * 100.0)
            }
            Part::Dots { done, of } => format!(
                "{} of {}",
                readable(amount(done, look)),
                readable(amount(of, look))
            ),
            Part::Countdown { to, clock, .. } => {
                let (n, unit) = left_words(*to, *clock, look.now);
                format!("{n} {unit}").trim().to_string()
            }
            Part::Icon { .. } | Part::Chart { .. } | Part::Button { .. } | Part::Space => continue,
        };
        if !words.is_empty() && out.last() != Some(&words) {
            out.push(words);
        }
    }
    out.join(", ")
}

/// How a part takes room in a row.
#[derive(PartialEq)]
enum Room {
    /// As much as it needs.
    Own,
    /// As much as it needs, but it can do with less.
    Less,
    /// Whatever is left.
    Rest,
}

fn room(part: &Part) -> Room {
    match part {
        Part::Text { .. } => Room::Less,
        Part::Column { grow, .. } => {
            if *grow {
                Room::Rest
            } else {
                Room::Less
            }
        }
        Part::Bar { .. } | Part::Chart { .. } | Part::Space => Room::Rest,
        _ => Room::Own,
    }
}

impl Pen<'_> {
    /// Every part below the other. Gives the block and its height.
    fn body(&self, w: f32, h: f32, on_picture: bool) -> (Block, f32) {
        let gap = GAP * self.shrink;
        let parts: Vec<&Part> = self
            .widget
            .body
            .iter()
            .filter(|p| !on_picture || **p != Part::Space)
            .collect();
        let stretches = |p: &Part| !on_picture && matches!(p, Part::Chart { .. } | Part::Space);
        let mut blocks: Vec<Block> = parts.iter().map(|p| self.lay(p, w, None)).collect();
        let mut height =
            blocks.iter().map(|b| b.h).sum::<f32>() + gap * parts.len().saturating_sub(1) as f32;
        let stretching = parts.iter().filter(|p| stretches(p)).count();
        if stretching > 0 && height < h {
            let more = (h - height) / stretching as f32;
            for (block, part) in blocks.iter_mut().zip(&parts) {
                if stretches(part) {
                    *block = self.lay(part, w, Some(block.h + more));
                }
            }
            height = h;
        }
        let mut out = Block::default();
        let mut y = 0.0;
        for block in blocks {
            let step = block.h + gap;
            out.w = out.w.max(block.w);
            out.put(0.0, y, block);
            y += step;
        }
        (out, height)
    }

    fn color(&self, tone: Tone) -> (Rgb, f32) {
        match tone {
            Tone::Ink => (self.ink, 1.0),
            Tone::Soft => (self.ink, 0.74),
            Tone::Accent => (self.accent, 1.0),
        }
    }

    /// One line of text in a block of its own.
    fn line(&self, face: Face, size: f32, text: &str, color: (Rgb, f32)) -> Block {
        let m = measure(face, text);
        let h = size * LINE;
        let base = (h - (m.above + m.below) * size) / 2.0 + m.above * size;
        let svg = format!(
            r#"<text y="{base:.2}" font-family="{}" font-weight="{}" font-size="{size:.2}" fill="{}" fill-opacity="{}">{}</text>"#,
            face.family,
            face.weight,
            color.0.hex(),
            color.1,
            escaped(text)
        );
        Block {
            w: m.width * size,
            h,
            items: vec![(0.0, 0.0, Item::Svg(svg))],
        }
    }

    fn lay(&self, part: &Part, w: f32, tall: Option<f32>) -> Block {
        match part {
            Part::Text {
                text,
                size,
                tone,
                bold,
                lines,
            } => {
                let text = filled(text, self.look);
                self.words(&text, *size, *tone, *bold, *lines, w)
            }
            Part::Icon { name, size, tone } => {
                let Some(shapes) = icons::shapes(name) else {
                    return Block::default();
                };
                let (size, (color, seen)) = (size * self.shrink, self.color(*tone));
                let svg = format!(
                    r#"<g transform="scale({})" fill="none" stroke="{}" stroke-opacity="{seen}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{shapes}</g>"#,
                    size / 24.0,
                    color.hex()
                );
                Block {
                    w: size,
                    h: size,
                    items: vec![(0.0, 0.0, Item::Svg(svg))],
                }
            }
            Part::Row { items, align } => self.row(items, *align, w),
            Part::Column { items, .. } => {
                let mut out = Block::default();
                for item in items {
                    let block = self.lay(item, w, None);
                    if block.h == 0.0 {
                        continue;
                    }
                    let y = if out.h > 0.0 { out.h + COLUMN_GAP } else { 0.0 };
                    out.w = out.w.max(block.w);
                    out.h = y + block.h;
                    out.put(0.0, y, block);
                }
                out
            }
            Part::Ring { value, of, text } => self.ring(share(value, of, self.look), text),
            Part::Bar { value, of } => {
                let done = share(value, of, self.look);
                let svg = format!(
                    r#"<rect width="{w:.1}" height="8" rx="4" fill="{}" fill-opacity=".18"/><rect width="{:.1}" height="8" rx="4" fill="{}"/>"#,
                    self.ink.hex(),
                    if done > 0.0 { (w * done).max(8.0) } else { 0.0 },
                    self.accent.hex()
                );
                Block {
                    w,
                    h: 8.0,
                    items: vec![(0.0, 0.0, Item::Svg(svg))],
                }
            }
            Part::Dots { done, of } => self.dots(done, of, w),
            Part::Chart { values, line } => {
                self.chart(values, *line, w, tall.unwrap_or(40.0 * self.shrink))
            }
            Part::Countdown { to, clock } => self.countdown(*to, *clock, w),
            Part::Button { text, tap } => self.key(text, tap, w),
            Part::Space => Block {
                w: 0.0,
                h: tall.unwrap_or(0.0),
                items: Vec::new(),
            },
        }
    }

    fn words(
        &self,
        text: &str,
        size: TextSize,
        tone: Tone,
        bold: bool,
        lines: usize,
        w: f32,
    ) -> Block {
        if text.is_empty() {
            return Block::default();
        }
        let strong = bold || matches!(size, TextSize::Big | TextSize::Huge);
        let face = face(self.widget.font, strong);
        let mut points = self.shrink
            * match size {
                TextSize::Small => 12.0,
                TextSize::Body => 15.0,
                TextSize::Title => 20.0,
                TextSize::Big => 32.0,
                TextSize::Huge => 54.0,
            };
        // Large words get smaller before they are cut off.
        if matches!(size, TextSize::Title | TextSize::Big | TextSize::Huge) {
            let widest = if lines == 1 {
                measure(face, text).width
            } else {
                text.split_whitespace()
                    .map(|word| measure(face, word).width)
                    .fold(0.0, f32::max)
            };
            if widest * points > w {
                points = (w / widest).max(points * 0.4).max(12.0);
            }
        }
        let mut out = Block::default();
        for line in wrap(face, points, text, w, lines) {
            let block = self.line(face, points, &line, self.color(tone));
            out.w = out.w.max(block.w);
            let y = out.h;
            out.h += block.h;
            out.put(0.0, y, block);
        }
        out
    }

    fn row(&self, items: &[Part], align: Align, w: f32) -> Block {
        let mut widths: Vec<f32> = items
            .iter()
            .map(|p| match room(p) {
                Room::Rest => 0.0,
                _ => self.lay(p, w, None).w,
            })
            .collect();
        let gaps = ROW_GAP * items.len().saturating_sub(1) as f32;
        let left = w - gaps - widths.iter().sum::<f32>();
        let count = |want: Room| items.iter().filter(|p| room(p) == want).count() as f32;
        let resting = count(Room::Rest);
        if left > 0.0 && resting > 0.0 {
            for (width, part) in widths.iter_mut().zip(items) {
                if room(part) == Room::Rest {
                    *width = left / resting;
                }
            }
        } else if left < 0.0 {
            let can: f32 = widths
                .iter()
                .zip(items)
                .filter(|(_, p)| room(p) == Room::Less)
                .map(|(width, _)| width)
                .sum();
            for (width, part) in widths.iter_mut().zip(items) {
                if room(part) == Room::Less {
                    *width = (*width + left * *width / can).max(20.0);
                }
            }
        }
        let blocks: Vec<Block> = items
            .iter()
            .zip(&widths)
            .map(|(p, &width)| self.lay(p, width + 0.6, None))
            .collect();
        let h = blocks.iter().map(|b| b.h).fold(0.0, f32::max);
        let used = widths.iter().sum::<f32>() + gaps;
        let spare = (w - used).max(0.0);
        let (mut x, between) = match align {
            Align::Start => (0.0, 0.0),
            Align::Between => (0.0, spare / (items.len().max(2) - 1) as f32),
        };
        let mut out = Block {
            w: if align == Align::Start {
                used.min(w)
            } else {
                w
            },
            h,
            items: Vec::new(),
        };
        for (block, width) in blocks.into_iter().zip(widths) {
            let y = (h - block.h) / 2.0;
            out.put(x, y, block);
            x += width + ROW_GAP + between;
        }
        out
    }

    fn ring(&self, done: f32, text: &str) -> Block {
        let size = 64.0 * self.shrink;
        let around = 2.0 * std::f32::consts::PI * 26.0;
        let mut svg = format!(
            r#"<g transform="scale({})" fill="none" stroke-width="7"><circle cx="32" cy="32" r="26" stroke="{}" stroke-opacity=".18"/>"#,
            size / 64.0,
            self.ink.hex()
        );
        if done > 0.0 {
            let _ = write!(
                svg,
                r#"<circle cx="32" cy="32" r="26" stroke="{}" stroke-linecap="round" stroke-dasharray="{:.1} {around:.1}" transform="rotate(-90 32 32)"/>"#,
                self.accent.hex(),
                around * done
            );
        }
        svg.push_str("</g>");
        let mut out = Block {
            w: size,
            h: size,
            items: vec![(0.0, 0.0, Item::Svg(svg))],
        };
        let text = filled(text, self.look);
        if !text.is_empty() {
            let face = face(self.widget.font, true);
            let points = (15.0 * self.shrink).min(40.0 * self.shrink / measure(face, &text).width);
            let line = self.line(face, points, &text, (self.ink, 1.0));
            let (x, y) = ((size - line.w) / 2.0, (size - line.h) / 2.0);
            out.put(x, y, line);
        }
        out
    }

    fn dots(&self, done: &Value, of: &Value, w: f32) -> Block {
        let all = amount(of, self.look).round().clamp(0.0, 60.0) as usize;
        let all = if all == 0 { 8 } else { all };
        let done = amount(done, self.look).round().max(0.0) as usize;
        let mut step = 18.0 * self.shrink;
        // At most two rows.
        let least_columns = all.div_ceil(2);
        if least_columns as f32 * step > w + step / 3.0 {
            step = w / (least_columns as f32 - 1.0 / 3.0);
        }
        let columns = (((w + step / 3.0) / step) as usize).clamp(1, all);
        let r = step / 3.0;
        let mut svg = String::new();
        for i in 0..all {
            let (cx, cy) = (
                (i % columns) as f32 * step + r,
                (i / columns) as f32 * step + r,
            );
            let (color, seen) = if i < done {
                (self.accent, 1.0)
            } else {
                (self.ink, 0.22)
            };
            let _ = write!(
                svg,
                r#"<circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="{}" fill-opacity="{seen}"/>"#,
                color.hex()
            );
        }
        let rows = all.div_ceil(columns) as f32;
        Block {
            w: columns as f32 * step - step / 3.0,
            h: rows * step - step / 3.0,
            items: vec![(0.0, 0.0, Item::Svg(svg))],
        }
    }

    fn chart(&self, values: &Value, line: bool, w: f32, h: f32) -> Block {
        let list: Vec<f32> = match value_of(values, self.look) {
            Some(Value::Array(list)) => list
                .iter()
                .filter_map(|v| value_of(v, self.look))
                .filter_map(|v| number(&v))
                .map(|n| n as f32)
                .collect(),
            _ => Vec::new(),
        };
        let mut svg = String::new();
        let accent = self.accent.hex();
        if list.is_empty() {
            let _ = write!(
                svg,
                r#"<rect y="{:.1}" width="{w:.1}" height="3" rx="1.5" fill="{}" fill-opacity=".22"/>"#,
                h - 3.0,
                self.ink.hex()
            );
        } else if line && list.len() > 1 {
            let (low, high) = list
                .iter()
                .fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
            let span = if high > low { high - low } else { 1.0 };
            let step = (w - 8.0) / (list.len() - 1) as f32;
            let points: Vec<(f32, f32)> = list
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    (
                        4.0 + i as f32 * step,
                        h - 5.0 - (h - 10.0) * (v - low) / span,
                    )
                })
                .collect();
            let path: Vec<String> = points
                .iter()
                .map(|(x, y)| format!("{x:.1} {y:.1}"))
                .collect();
            let path = path.join("L");
            let last = points[points.len() - 1];
            let _ = write!(
                svg,
                r#"<path d="M{path}L{:.1} {h:.1}L4 {h:.1}Z" fill="{accent}" fill-opacity=".16"/><path d="M{path}" fill="none" stroke="{accent}" stroke-width="3" stroke-linejoin="round" stroke-linecap="round"/><circle cx="{:.1}" cy="{:.1}" r="4.5" fill="{accent}"/>"#,
                last.0, last.0, last.1
            );
        } else {
            let high = list.iter().copied().fold(0.0, f32::max).max(f32::EPSILON);
            let n = list.len() as f32;
            let gap = (w / n * 0.3).min(8.0);
            let bar = (w - gap * (n - 1.0)) / n;
            for (i, v) in list.iter().enumerate() {
                let tall = (h * (v / high).clamp(0.0, 1.0)).max(4.0);
                let _ = write!(
                    svg,
                    r#"<rect x="{:.1}" y="{:.1}" width="{bar:.1}" height="{tall:.1}" rx="{:.1}" fill="{accent}"/>"#,
                    i as f32 * (bar + gap),
                    h - tall,
                    (bar / 2.0).min(4.0)
                );
            }
        }
        Block {
            w,
            h,
            items: vec![(0.0, 0.0, Item::Svg(svg))],
        }
    }

    fn countdown(&self, to: NaiveDateTime, clock: bool, w: f32) -> Block {
        let narrow = self.look.width < 250.0;
        let face_ = face(self.widget.font, true);
        let (words, unit) = left_words(to, clock, self.look.now);
        if clock && self.look.own_clocks {
            let size = if narrow { 32.0 } else { 46.0 } * self.shrink;
            let h = size * LINE;
            let spot = Spot::Clock {
                to: to.format("%Y-%m-%dT%H:%M:%S").to_string(),
                x: 0.0,
                y: 0.0,
                w,
                h,
                size,
                color: self.ink.hex(),
                font: face_.family,
                weight: face_.weight,
            };
            return Block {
                w,
                h,
                items: vec![(0.0, 0.0, Item::Spot(spot))],
            };
        }
        let size = match (narrow, clock) {
            (true, true) => 32.0,
            (true, false) | (false, true) => 46.0,
            (false, false) => 58.0,
        } * self.shrink;
        let size = size.min(w / measure(face_, &words).width.max(0.1));
        let mut out = self.line(face_, size, &words, (self.ink, 1.0));
        if !unit.is_empty() {
            let small = self.line(
                face(self.widget.font, false),
                15.0 * self.shrink,
                unit,
                (self.ink, 0.8),
            );
            // Both stand on one line.
            let under = |face: Face, size: f32, text: &str, h: f32| {
                let m = measure(face, text);
                (h - (m.above + m.below) * size) / 2.0 + m.below * size
            };
            let y = out.h
                - under(face_, size, &words, out.h)
                - (small.h
                    - under(
                        face(self.widget.font, false),
                        15.0 * self.shrink,
                        unit,
                        small.h,
                    ));
            let x = out.w + 6.0;
            out.w = x + small.w;
            out.put(x, y, small);
        }
        out
    }

    fn key(&self, text: &str, tap: &Tap, w: f32) -> Block {
        let face = face(self.widget.font, true);
        let size = 14.0 * self.shrink.max(0.85);
        let text = filled(text, self.look);
        let words = wrap(face, size, &text, (w - 28.0).max(20.0), 1)
            .pop()
            .unwrap_or_default();
        let on = if self.accent.light() > 0.3 {
            DARK
        } else {
            WHITE
        };
        let label = self.line(face, size, &words, (on, 1.0));
        let (key_w, key_h) = ((label.w + 28.0).min(w), label.h + 16.0 * self.shrink);
        let n = self
            .widget
            .taps()
            .into_iter()
            .position(|t| std::ptr::eq(t, tap))
            .unwrap_or(0);
        let mut out = Block {
            w: key_w,
            h: key_h,
            items: vec![
                (
                    0.0,
                    0.0,
                    Item::Svg(format!(
                        r#"<rect width="{key_w:.1}" height="{key_h:.1}" rx="11" fill="{}"/>"#,
                        self.accent.hex()
                    )),
                ),
                (
                    0.0,
                    0.0,
                    Item::Spot(Spot::Key {
                        n,
                        x: 0.0,
                        y: 0.0,
                        w: key_w,
                        h: key_h,
                        text: words.clone(),
                        opens: matches!(tap, Tap::Say(_)),
                    }),
                ),
            ],
        };
        let y = (key_h - label.h) / 2.0;
        out.put(14.0, y, label);
        out
    }
}
