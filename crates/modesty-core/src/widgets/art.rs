//! The picture behind a widget: an SVG that the model drew.
//!
//! It is drawn without scripts, words, fonts, linked files or addresses. A long picture can come
//! out broken off, and is then drawn as far as it got.

use std::sync::LazyLock;

use resvg::{tiny_skia, usvg};

/// The `<svg>` in a text, mended when it breaks off.
pub(super) fn picture_in(text: &str) -> Option<String> {
    let start = text.find("<svg")?;
    let text = &text[start..];
    if let Some(end) = text.find("</svg>") {
        return Some(text[..end + "</svg>".len()].to_string());
    }
    let whole = &text[..=text.rfind('>')?];
    let mut lines: Vec<&str> = whole.lines().collect();
    // A model that breaks off was often stuck in a row of almost equal lines.
    let mut kept = lines.len();
    while kept > 2 && shape_of(lines[kept - 1]) == shape_of(lines[kept - 2]) {
        kept -= 1;
    }
    if lines.len() - kept >= 5 {
        lines.truncate(kept);
    }
    let mut out = lines.join("\n");
    let mut open: Vec<String> = Vec::new();
    for tag in tags(&out) {
        if tag.starts_with("</") {
            open.pop();
        } else if !tag.ends_with("/>") && !tag.starts_with("<!") && !tag.starts_with("<?") {
            open.push(tag_name(tag).to_string());
        }
    }
    for name in open.iter().rev() {
        out.push_str(&format!("</{name}>"));
    }
    Some(out)
}

/// A line without its numbers.
fn shape_of(line: &str) -> String {
    let mut out = String::new();
    for c in line.trim().chars() {
        if !(c.is_ascii_digit() || c == '.' || c == '-') {
            out.push(c);
        } else if !out.ends_with('#') {
            out.push('#');
        }
    }
    out
}

fn tags(svg: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = svg;
    while let Some(start) = rest.find('<') {
        let Some(len) = rest[start..].find('>') else {
            break;
        };
        out.push(&rest[start..=start + len]);
        rest = &rest[start + len + 1..];
    }
    out
}

fn tag_name(tag: &str) -> &str {
    let name = tag.trim_start_matches('<');
    let end = name
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(name.len());
    &name[..end]
}

/// Drops attributes that stand twice in one element and marks loose `&`: both make the whole
/// picture unreadable.
fn mended(svg: &str) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(len) = rest[start..].find('>') else {
            return out;
        };
        let tag = &rest[start..=start + len];
        rest = &rest[start + len + 1..];
        if tag.starts_with("</") || tag.starts_with("<!") || tag.starts_with("<?") {
            out.push_str(tag);
            continue;
        }
        let name = tag_name(tag);
        out.push('<');
        out.push_str(name);
        let mut seen: Vec<&str> = Vec::new();
        let mut inner = tag[1 + name.len()..].trim_end_matches('>').trim();
        let closed = inner.ends_with('/');
        inner = inner.trim_end_matches('/').trim_end();
        while let Some(eq) = inner.find('=') {
            let key = inner[..eq].trim();
            let key = key.rsplit(char::is_whitespace).next().unwrap_or(key);
            let after = inner[eq + 1..].trim_start();
            let Some(quote) = after.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                break;
            };
            let Some(end) = after[1..].find(quote) else {
                break;
            };
            let value = &after[1..=end];
            if !key.is_empty() && !seen.contains(&key) {
                seen.push(key);
                out.push_str(&format!(" {key}={quote}{}{quote}", marked(value)));
            }
            inner = after[end + 2..].trim_start();
        }
        out.push_str(if closed { "/>" } else { ">" });
    }
    out
}

fn marked(value: &str) -> String {
    let known = ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;", "&#"];
    let mut out = String::with_capacity(value.len());
    for (i, c) in value.char_indices() {
        if c == '&' && !known.iter().any(|k| value[i..].starts_with(k)) {
            out.push_str("&amp;");
        } else {
            out.push(c);
        }
    }
    out
}

/// Reads no files and no addresses, and has no fonts, so words are left out.
static CLOSED: LazyLock<usvg::Resolvers<'static>> = LazyLock::new(|| usvg::Resolvers {
    image_href: no_images(),
    ..usvg::Resolvers::default()
});

pub(super) fn no_images() -> usvg::ImageHrefResolver<'static> {
    usvg::ImageHrefResolver {
        resolve_data: Box::new(|_, _, _, _| None),
        resolve_string: Box::new(|_, _, _| None),
    }
}

fn tree(svg: &str) -> Option<usvg::Tree> {
    let named = if svg.contains("xmlns=") {
        svg.to_string()
    } else {
        svg.replacen("<svg", r#"<svg xmlns="http://www.w3.org/2000/svg""#, 1)
    };
    let options = usvg::Options::default();
    usvg::Tree::from_str(&named, &options, &CLOSED)
        .or_else(|_| usvg::Tree::from_str(&mended(&named), &options, &CLOSED))
        .ok()
}

/// Draws the picture edge to edge. False when it cannot be read.
pub(super) fn draw(svg: &str, onto: &mut tiny_skia::Pixmap) -> bool {
    let Some(tree) = tree(svg) else {
        return false;
    };
    let (w, h) = (tree.size().width(), tree.size().height());
    let (to_w, to_h) = (onto.width() as f32, onto.height() as f32);
    let scale = (to_w / w).max(to_h / h);
    let place = tiny_skia::Transform::from_scale(scale, scale)
        .post_translate((to_w - w * scale) / 2.0, (to_h - h * scale) / 2.0);
    resvg::render(&tree, place, &mut onto.as_mut());
    true
}
