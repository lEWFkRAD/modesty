//! Words in a widget: how wide they are and where they break. Measured with the same library that
//! draws them, so that a line which fits here also fits in the picture.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use resvg::usvg::{self, fontdb};

use super::Font;

const FONTS: [&[u8]; 12] = [
    include_bytes!("../../assets/widgets/fonts/AtkinsonHyperlegible-Regular.ttf"),
    include_bytes!("../../assets/widgets/fonts/AtkinsonHyperlegible-Bold.ttf"),
    include_bytes!("../../assets/widgets/fonts/ChakraPetch-Medium.ttf"),
    include_bytes!("../../assets/widgets/fonts/ChakraPetch-SemiBold.ttf"),
    include_bytes!("../../assets/widgets/fonts/Fraunces-Regular.ttf"),
    include_bytes!("../../assets/widgets/fonts/Fraunces-SemiBold.ttf"),
    include_bytes!("../../assets/widgets/fonts/Karla-Medium.ttf"),
    include_bytes!("../../assets/widgets/fonts/Karla-SemiBold.ttf"),
    include_bytes!("../../assets/widgets/fonts/Lora-Medium.ttf"),
    include_bytes!("../../assets/widgets/fonts/Lora-SemiBold.ttf"),
    include_bytes!("../../assets/widgets/fonts/Nunito-Medium.ttf"),
    include_bytes!("../../assets/widgets/fonts/Nunito-SemiBold.ttf"),
];

/// The size at which words are measured.
const AT: f32 = 100.0;
const MAX_REMEMBERED: usize = 4096;

fn own_fonts() -> fontdb::Database {
    let mut db = fontdb::Database::new();
    for font in FONTS {
        db.load_font_source(fontdb::Source::Binary(Arc::new(font)));
    }
    db
}

static OWN: LazyLock<usvg::FontdbResolver> = LazyLock::new(|| usvg::FontdbResolver::new(own_fonts));

/// For letters that the own fonts do not have, such as Japanese ones or emoji.
static WITH_SYSTEM: LazyLock<usvg::FontdbResolver> = LazyLock::new(|| {
    usvg::FontdbResolver::new(|| {
        let mut db = own_fonts();
        db.load_system_fonts();
        db
    })
});

/// Reads the parts of a widget, which are drawn as an SVG of our own.
pub(super) fn tree(svg: &str) -> Option<usvg::Tree> {
    let own = svg
        .chars()
        .all(|c| c < '\u{250}' || ('\u{2010}'..='\u{2044}').contains(&c) || "€™−°".contains(c));
    let resolvers = usvg::Resolvers {
        image_href: super::art::no_images(),
        font: if own { &*OWN } else { &*WITH_SYSTEM },
    };
    usvg::Tree::from_str(svg, &usvg::Options::default(), &resolvers)
        .inspect_err(|e| tracing::warn!("could not draw a widget: {e}"))
        .ok()
}

pub(super) fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A font in the thickness of plain or of strong words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Face {
    pub(super) family: &'static str,
    pub(super) weight: u16,
}

pub(super) fn face(font: Font, strong: bool) -> Face {
    let (family, plain, bold) = match font {
        Font::Chakra => ("Chakra Petch", 500, 600),
        Font::Fraunces => ("Fraunces", 400, 600),
        Font::Karla => ("Karla", 500, 600),
        Font::Lora => ("Lora", 500, 600),
        Font::Nunito => ("Nunito", 500, 600),
        Font::Atkinson => ("Atkinson Hyperlegible", 400, 700),
    };
    Face {
        family,
        weight: if strong { bold } else { plain },
    }
}

/// Width, and how far the letters reach above and below their line, all for one point of size.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Measure {
    pub(super) width: f32,
    pub(super) above: f32,
    pub(super) below: f32,
}

pub(super) fn measure(face: Face, text: &str) -> Measure {
    static KNOWN: LazyLock<Mutex<HashMap<(Face, String), Measure>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    if text.is_empty() {
        return Measure::default();
    }
    let key = (face, text.to_string());
    let lock = || {
        KNOWN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some(known) = lock().get(&key) {
        return *known;
    }
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text font-family="{}" font-weight="{}" font-size="{AT}">{}</text></svg>"#,
        face.family,
        face.weight,
        escaped(text)
    );
    fn find(group: &usvg::Group) -> Option<usvg::Rect> {
        group.children().iter().find_map(|node| match node {
            usvg::Node::Text(text) => Some(text.bounding_box()),
            usvg::Node::Group(group) => find(group),
            _ => None,
        })
    }
    let found = tree(&svg).and_then(|tree| find(tree.root()));
    let measure = found.map_or(
        // No font at all has these letters.
        Measure {
            width: 0.6 * text.chars().count() as f32,
            above: 0.9,
            below: 0.3,
        },
        |b| Measure {
            width: b.width() / AT,
            above: -b.top() / AT,
            below: b.bottom() / AT,
        },
    );
    let mut known = lock();
    if known.len() >= MAX_REMEMBERED {
        known.clear();
    }
    known.insert(key, measure);
    measure
}

/// Breaks a text into at most `lines` lines of `width`, and ends the last one with `…` when it
/// does not all fit.
pub(super) fn wrap(face: Face, size: f32, text: &str, width: f32, lines: usize) -> Vec<String> {
    let fits = |line: &str| measure(face, line).width * size <= width + 0.5;
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        let longer = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if line.is_empty() || fits(&longer) {
            line = longer;
            continue;
        }
        if out.len() + 1 == lines {
            // The rest goes on the last line, to be cut below.
            line = longer;
            for word in words.by_ref() {
                line.push(' ');
                line.push_str(word);
            }
            break;
        }
        out.push(std::mem::replace(&mut line, word.to_string()));
    }
    if !line.is_empty() {
        out.push(line);
    }
    for line in &mut out {
        if fits(line) {
            continue;
        }
        let letters: Vec<char> = line.chars().collect();
        let (mut low, mut high) = (0, letters.len());
        let cut = |n: usize| {
            let kept: String = letters[..n].iter().collect();
            format!("{}…", kept.trim_end_matches([' ', ',', '.', ';', ':']))
        };
        while low < high {
            let middle = (low + high).div_ceil(2);
            if fits(&cut(middle)) {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        *line = cut(low);
    }
    out
}
