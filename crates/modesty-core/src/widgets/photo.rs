//! A finished picture with a see-through background, for the widgets that come with Modesty.

use resvg::tiny_skia::{FilterQuality, IntSize, Pixmap, PixmapPaint, Transform};

/// How little can shine through what counts as solid.
const SOLID: u8 = 240;

/// A PNG and the box that its solid part stands in, in points of a widget of the usual size.
/// Shadow and glow may reach beyond.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Photo {
    pub png: &'static [u8],
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Stands the picture in the middle at the bottom of its box. A widget of another shape than the
/// `usual` one has another box, and he is as large as it lets him be.
pub(super) fn draw(photo: &Photo, usual: (f32, f32), onto: &mut Pixmap) -> bool {
    paint(photo, usual, onto).is_some()
}

/// The picture by itself, as large as the widget lets it be. Its shadow and glow are gone before the
/// edge: with nothing behind him, a cut would show where the widget ends.
pub(super) fn alone(photo: &Photo, usual: (f32, f32), onto: &mut Pixmap) -> bool {
    let (w, h) = usual;
    let whole = Photo {
        x: w * 0.07,
        y: h * 0.05,
        w: w * 0.86,
        h: h * 0.90,
        ..*photo
    };
    if paint(&whole, usual, onto).is_none() {
        return false;
    }
    let (wide, high) = (onto.width() as f32, onto.height() as f32);
    let ease = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        v * v * (3.0 - 2.0 * v)
    };
    let width = onto.width();
    for (dot, n) in onto
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(0u32..)
    {
        let (x, y) = ((n % width) as f32, (n / width) as f32);
        let side = ease(x.min(wide - 1.0 - x) / (wide * 0.13));
        let end = ease(y / (high * 0.06)) * ease((high - 1.0 - y) / (high * 0.055));
        let solid = ((f32::from(dot[3]) - 215.0) / 35.0).clamp(0.0, 1.0);
        let keep = solid + (1.0 - solid) * side * end;
        for part in dot {
            *part = (f32::from(*part) * keep).round() as u8;
        }
    }
    true
}

fn paint(photo: &Photo, usual: (f32, f32), onto: &mut Pixmap) -> Option<()> {
    let mut decoder = png::Decoder::new(photo.png);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut dots = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut dots).ok()?;
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    let (mut left, mut right, mut bottom, mut top) = (u32::MAX, 0, 0, u32::MAX);
    for (dot, n) in dots.as_chunks_mut::<4>().0.iter_mut().zip(0u32..) {
        let [r, g, b, a] = dot;
        if *a >= SOLID {
            let (x, y) = (n % info.width, n / info.width);
            (left, right) = (left.min(x), right.max(x + 1));
            (top, bottom) = (top.min(y), bottom.max(y + 1));
        }
        for part in [r, g, b] {
            *part = ((u16::from(*part) * u16::from(*a) + 127) / 255) as u8;
        }
    }
    let wide = right.checked_sub(left)? as f32;
    let high = bottom.checked_sub(top)? as f32;
    let mut picture = Pixmap::from_vec(dots, IntSize::from_wh(info.width, info.height)?)?;

    let across = onto.width() as f32 / usual.0;
    let down = onto.height() as f32 / usual.1;
    let mut by = (photo.w * across / wide).min(photo.h * down / high);
    let x = (photo.x + photo.w / 2.0) * across - (left as f32 + wide / 2.0) * by;
    let y = (photo.y + photo.h) * down - bottom as f32 * by;
    // Far smaller in one step would leave dots out.
    while by <= 0.5 {
        picture = half(&picture)?;
        by *= 2.0;
    }
    let paint = PixmapPaint {
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    let place = Transform::from_row(by, 0.0, 0.0, by, x, y);
    onto.draw_pixmap(0, 0, picture.as_ref(), &paint, place, None);
    Some(())
}

/// The picture at half its size, every dot the mean of four.
fn half(from: &Pixmap) -> Option<Pixmap> {
    let row = from.width() as usize * 4;
    let mut to = Pixmap::new(from.width() / 2, from.height() / 2)?;
    let width = to.width() as usize * 4;
    let dots = from.data();
    for (n, part) in to.data_mut().iter_mut().enumerate() {
        let (x, y) = (n % width, n / width);
        let at = y * 2 * row + x / 4 * 8 + x % 4;
        let sum: u16 = [at, at + 4, at + row, at + row + 4]
            .iter()
            .map(|&i| u16::from(dots[i]))
            .sum();
        *part = ((sum + 2) / 4) as u8;
    }
    Some(to)
}
