use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

// ---------------------------------------------------------------------------
// Themes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TuiTheme {
    /// Variation 6 brand theme (default since the 2026-12-04 rebrand).
    #[default]
    Brand,
    Instrument,
    Synthwave,
    Fireside,
    Obsidian,
    Matcha,
    Twilight,
    AfterDark,
}

// Variation 6 brand palette, sampled from Jeff's brand sheet swatches
// and lifted where needed to meet WCAG 2.1 AA (>=4.5:1 text, >=3.0:1 UI):
pub(crate) const BRAND_CHARCOAL: Color = Color::Rgb(112, 108, 103); // Charcoal N-01 seam (>=3.0:1 on bg)
pub(crate) const BRAND_CHARCOAL_BG: Color = Color::Rgb(34, 32, 30); // N-01 darkened: terminal base #22201E
pub(crate) const BRAND_CODE_BG: Color = Color::Rgb(46, 43, 40); // Elevated code surface
pub(crate) const BRAND_STEEL: Color = Color::Rgb(158, 156, 150); // Steel Gray S-02 AA-lifted (~6.0:1 on bg)
pub(crate) const BRAND_OFF_WHITE: Color = Color::Rgb(221, 217, 205); // Off-White W-03 #DDD9CD
pub(crate) const BRAND_CORAL: Color = Color::Rgb(254, 104, 80); // Coral Orange C-04 #FE6850
pub(crate) const BRAND_TEAL: Color = Color::Rgb(64, 180, 174); // LED Teal T-05     #40B4AE

#[derive(Debug, Clone, Copy)]
pub(crate) struct Palette {
    /// Terminal base/background. `Color::Reset` (all legacy themes) leaves the
    /// terminal's own background alone; Brand paints Charcoal N-01.
    pub(crate) bg: Color,
    /// Subtle frosted surface layer above `bg` (composer deck, side panels).
    pub(crate) surface: Color,
    /// Elevated glass surface for floating modals, popovers, and active pills.
    pub(crate) surface_hi: Color,
    /// Whisper-quiet hairline seam (softer than `border` for glass dividers).
    pub(crate) hairline: Color,
    /// Deep drop-shadow / scrim tint behind floating glass modals.
    pub(crate) shadow: Color,
    pub(crate) accent: Color,
    pub(crate) secondary: Color,
    pub(crate) accent_fg: Color,
    pub(crate) text: Color,
    pub(crate) muted: Color,
    pub(crate) dim: Color,
    pub(crate) border: Color,
    pub(crate) user_tag: Color,
    pub(crate) asst_tag: Color,
    pub(crate) code_fg: Color,
    pub(crate) code_bg: Color,
    pub(crate) ok: Color,
    pub(crate) warn: Color,
    pub(crate) err: Color,
    pub(crate) tir: Color,
}

impl Palette {
    /// Monochrome fallback honored when `NO_COLOR` is set and non-empty.
    pub(crate) fn monochrome() -> Self {
        Self {
            bg: Color::Reset,
            surface: Color::Reset,
            surface_hi: Color::Reset,
            hairline: Color::Reset,
            shadow: Color::Reset,
            accent: Color::Reset,
            secondary: Color::Reset,
            accent_fg: Color::Reset,
            text: Color::Reset,
            muted: Color::Reset,
            dim: Color::Reset,
            border: Color::Reset,
            user_tag: Color::Reset,
            asst_tag: Color::Reset,
            code_fg: Color::Reset,
            code_bg: Color::Reset,
            ok: Color::Reset,
            warn: Color::Reset,
            err: Color::Reset,
            tir: Color::Reset,
        }
    }

    /// Background for anchored surfaces (composer well, side panels): uses
    /// `surface` on opaque themes and preserves terminal transparency otherwise.
    pub(crate) fn deck_bg(self) -> Color {
        if self.bg != Color::Reset {
            self.surface
        } else {
            Color::Reset
        }
    }

    /// Background for floating glass modals & popovers.
    pub(crate) fn modal_bg(self) -> Color {
        self.surface_hi
    }
}

impl TuiTheme {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "after-dark" | "afterdark" | "after dark" => Some(Self::AfterDark),
            "brand" | "variation-6" | "variation6" | "v6" | "modesty" => Some(Self::Brand),
            "instrument" | "te" | "braun" | "teenage" | "orange" => Some(Self::Instrument),
            "synthwave" | "synth" | "neon" | "outrun" | "cyber" => Some(Self::Synthwave),
            "fireside" | "warm" => Some(Self::Fireside),
            "obsidian" | "grok" | "mono" | "dark" => Some(Self::Obsidian),
            "matcha" | "sage" | "green" => Some(Self::Matcha),
            "twilight" | "lavender" | "dusk" => Some(Self::Twilight),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::AfterDark => "after-dark",
            Self::Brand => "brand",
            Self::Instrument => "instrument",
            Self::Synthwave => "synthwave",
            Self::Fireside => "fireside",
            Self::Obsidian => "obsidian",
            Self::Matcha => "matcha",
            Self::Twilight => "twilight",
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::Brand => Self::Instrument,
            Self::Instrument => Self::Synthwave,
            Self::Synthwave => Self::Twilight,
            Self::Twilight => Self::Fireside,
            Self::Fireside => Self::Matcha,
            Self::Matcha => Self::Obsidian,
            Self::Obsidian => Self::AfterDark,
            Self::AfterDark => Self::Brand,
        }
    }

    pub(crate) fn palette(self) -> Palette {
        match self {
            Self::AfterDark => {
                let bg = Color::Rgb(24, 23, 27);
                let amber = Color::Rgb(255, 135, 76);
                let lavender = Color::Rgb(199, 177, 246);
                Palette {
                    bg,
                    surface: Color::Rgb(30, 29, 35),
                    surface_hi: Color::Rgb(37, 35, 44),
                    hairline: Color::Rgb(62, 58, 72),
                    shadow: Color::Rgb(11, 10, 14),
                    accent: amber,
                    secondary: lavender,
                    accent_fg: bg,
                    text: Color::Rgb(248, 241, 225),
                    muted: Color::Rgb(201, 194, 190),
                    dim: Color::Rgb(166, 159, 169),
                    border: Color::Rgb(123, 115, 132),
                    user_tag: lavender,
                    asst_tag: amber,
                    code_fg: Color::Rgb(225, 212, 251),
                    code_bg: Color::Rgb(39, 37, 44),
                    ok: Color::Rgb(149, 216, 184),
                    warn: amber,
                    err: Color::Rgb(255, 137, 127),
                    tir: lavender,
                }
            }
            // Variation 6: charcoal base, Off-White text, Coral + LED Teal
            // as the accent pair. All foreground tokens meet WCAG 2.1 AA
            // (>=4.5:1 on bg, >=3.0:1 for borders).
            Self::Brand => Palette {
                bg: BRAND_CHARCOAL_BG,
                surface: Color::Rgb(40, 38, 35),
                surface_hi: Color::Rgb(47, 44, 41),
                hairline: Color::Rgb(68, 65, 61),
                shadow: Color::Rgb(16, 15, 14),
                accent: BRAND_CORAL,            // Coral Orange C-04
                secondary: BRAND_TEAL,          // LED Teal T-05
                accent_fg: BRAND_CHARCOAL_BG,   // dark ink on coral/teal/err fills
                text: BRAND_OFF_WHITE,          // Off-White W-03
                muted: BRAND_STEEL,             // Steel Gray S-02 (AA-lifted ~6.0:1)
                dim: Color::Rgb(142, 140, 134), // AA-compliant secondary label (~4.9:1)
                border: BRAND_CHARCOAL,         // Charcoal N-01 seam (>=3.0:1)
                user_tag: BRAND_TEAL,
                asst_tag: BRAND_CORAL,
                code_fg: BRAND_TEAL,
                code_bg: BRAND_CODE_BG, // Elevated surface distinct from bg
                ok: BRAND_TEAL,
                warn: Color::Rgb(240, 180, 84), // coral-amber derivative
                err: Color::Rgb(245, 108, 92),  // AA-compliant coral-red (~5.5:1)
                tir: BRAND_TEAL,                // TIR = the LED lane
            },
            Self::Instrument => Palette {
                bg: Color::Reset,
                surface: Color::Rgb(24, 24, 22),
                surface_hi: Color::Rgb(32, 32, 29),
                hairline: Color::Rgb(62, 60, 56),
                shadow: Color::Rgb(10, 10, 9),
                accent: Color::Rgb(240, 84, 40), // TE Signal Orange (#F05428)
                secondary: Color::Rgb(236, 234, 227), // Bead-Blasted Stone (#ECEAE3)
                accent_fg: Color::Rgb(20, 20, 18), // Matte Charcoal Ink
                text: Color::Rgb(242, 240, 234), // Warm Stone White
                muted: Color::Rgb(168, 165, 156), // Machined Graphite
                dim: Color::Rgb(136, 133, 125),  // Silkscreen Gray (AA >=4.5:1)
                border: Color::Rgb(102, 100, 94), // Anodized Seam (AA >=3.0:1)
                user_tag: Color::Rgb(240, 84, 40), // Signal Orange
                asst_tag: Color::Rgb(236, 234, 227), // Warm Stone
                code_fg: Color::Rgb(242, 152, 92), // Warm Amber-Orange
                code_bg: Color::Rgb(28, 28, 26), // Matte Charcoal Keycap
                ok: Color::Rgb(52, 188, 128),    // Encoder Mint
                warn: Color::Rgb(226, 168, 48),  // Encoder Ochre
                err: Color::Rgb(245, 98, 86),    // Signal Red (AA >=4.5:1)
                tir: Color::Rgb(92, 156, 250),   // Encoder Cobalt
            },
            Self::Synthwave => Palette {
                bg: Color::Reset,
                surface: Color::Rgb(18, 13, 36),
                surface_hi: Color::Rgb(26, 19, 50),
                hairline: Color::Rgb(58, 48, 92),
                shadow: Color::Rgb(8, 5, 18),
                accent: Color::Rgb(56, 242, 255), // electric neon cyan
                secondary: Color::Rgb(255, 84, 176), // hot laser magenta
                accent_fg: Color::Rgb(14, 10, 26),
                text: Color::Rgb(238, 240, 252),  // starlight pearl
                muted: Color::Rgb(168, 162, 210), // twilight lilac
                dim: Color::Rgb(142, 132, 188),   // deep violet mist (AA >=4.5:1)
                border: Color::Rgb(102, 90, 148), // midnight synth grid (AA >=3.0:1)
                user_tag: Color::Rgb(56, 242, 255),
                asst_tag: Color::Rgb(255, 84, 176),
                code_fg: Color::Rgb(126, 249, 255),
                code_bg: Color::Rgb(22, 16, 44),
                ok: Color::Rgb(66, 245, 185),   // hyper mint
                warn: Color::Rgb(255, 198, 92), // sunset gold
                err: Color::Rgb(255, 104, 144), // laser crimson (AA >=4.5:1)
                tir: Color::Rgb(178, 120, 255), // ultraviolet glow
            },
            Self::Fireside => Palette {
                bg: Color::Reset,
                surface: Color::Rgb(30, 25, 22),
                surface_hi: Color::Rgb(40, 34, 30),
                hairline: Color::Rgb(66, 58, 53),
                shadow: Color::Rgb(14, 11, 9),
                accent: Color::Rgb(224, 155, 82),
                secondary: Color::Rgb(235, 118, 92),
                accent_fg: Color::Rgb(25, 20, 17),
                text: Color::Rgb(239, 230, 221),
                muted: Color::Rgb(176, 165, 155),
                dim: Color::Rgb(142, 132, 124),  // AA >=4.5:1
                border: Color::Rgb(106, 95, 88), // AA >=3.0:1
                user_tag: Color::Rgb(124, 196, 150),
                asst_tag: Color::Rgb(224, 155, 82),
                code_fg: Color::Rgb(226, 184, 107),
                code_bg: Color::Rgb(36, 31, 28),
                ok: Color::Rgb(124, 196, 150),
                warn: Color::Rgb(234, 179, 103),
                err: Color::Rgb(244, 118, 112), // AA >=4.5:1
                tir: Color::Rgb(138, 188, 230),
            },
            Self::Obsidian => Palette {
                bg: Color::Reset,
                surface: Color::Rgb(22, 24, 29),
                surface_hi: Color::Rgb(31, 34, 41),
                hairline: Color::Rgb(58, 61, 70),
                shadow: Color::Rgb(8, 9, 12),
                accent: Color::Rgb(244, 244, 245),
                secondary: Color::Rgb(147, 197, 253),
                accent_fg: Color::Rgb(10, 11, 13),
                text: Color::Rgb(242, 242, 245),
                muted: Color::Rgb(161, 161, 170),
                dim: Color::Rgb(136, 136, 146),   // AA >=4.5:1
                border: Color::Rgb(98, 101, 112), // AA >=3.0:1
                user_tag: Color::Rgb(74, 222, 128),
                asst_tag: Color::Rgb(244, 244, 245),
                code_fg: Color::Rgb(147, 197, 253),
                code_bg: Color::Rgb(28, 30, 36),
                ok: Color::Rgb(74, 222, 128),
                warn: Color::Rgb(251, 191, 36),
                err: Color::Rgb(248, 113, 113), // AA >=4.5:1
                tir: Color::Rgb(147, 197, 253),
            },
            Self::Matcha => Palette {
                bg: Color::Reset,
                surface: Color::Rgb(23, 30, 26),
                surface_hi: Color::Rgb(31, 40, 35),
                hairline: Color::Rgb(56, 68, 61),
                shadow: Color::Rgb(10, 14, 12),
                accent: Color::Rgb(140, 194, 155),
                secondary: Color::Rgb(223, 192, 116),
                accent_fg: Color::Rgb(18, 23, 20),
                text: Color::Rgb(230, 239, 233),
                muted: Color::Rgb(164, 182, 171),
                dim: Color::Rgb(132, 148, 139),  // AA >=4.5:1
                border: Color::Rgb(92, 108, 99), // AA >=3.0:1
                user_tag: Color::Rgb(140, 194, 155),
                asst_tag: Color::Rgb(223, 192, 116),
                code_fg: Color::Rgb(180, 222, 191),
                code_bg: Color::Rgb(28, 36, 32),
                ok: Color::Rgb(140, 194, 155),
                warn: Color::Rgb(223, 192, 116),
                err: Color::Rgb(242, 122, 122), // AA >=4.5:1
                tir: Color::Rgb(138, 201, 198),
            },
            Self::Twilight => Palette {
                bg: Color::Reset,
                surface: Color::Rgb(26, 25, 38),
                surface_hi: Color::Rgb(35, 34, 51),
                hairline: Color::Rgb(62, 60, 82),
                shadow: Color::Rgb(11, 10, 18),
                accent: Color::Rgb(166, 153, 237),
                secondary: Color::Rgb(236, 130, 196),
                accent_fg: Color::Rgb(19, 18, 28),
                text: Color::Rgb(236, 234, 246),
                muted: Color::Rgb(171, 168, 192),
                dim: Color::Rgb(140, 136, 164),   // AA >=4.5:1
                border: Color::Rgb(100, 97, 126), // AA >=3.0:1
                user_tag: Color::Rgb(137, 212, 188),
                asst_tag: Color::Rgb(166, 153, 237),
                code_fg: Color::Rgb(196, 181, 253),
                code_bg: Color::Rgb(32, 31, 46),
                ok: Color::Rgb(137, 212, 188),
                warn: Color::Rgb(230, 190, 120),
                err: Color::Rgb(244, 120, 134), // AA >=4.5:1
                tir: Color::Rgb(147, 197, 253),
            },
        }
    }
}

pub(crate) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub(crate) const ORB_FRAMES: &[&str] = &["◇", "◈", "◆", "✦", "◆", "◈"];
pub(crate) const INK_CURSORS: &[&str] = &["▍", "▎", "▏", "▎"];

pub(crate) fn rgb_of(c: Color) -> Option<(u8, u8, u8)> {
    match c {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

pub(crate) fn srgb_to_linear(c: u8) -> f32 {
    let s = c as f32 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(l: f32) -> u8 {
    let l = if l.is_finite() {
        l.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let s = if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Interpolate two RGB colors in linearized sRGB space (gamma-correct, NaN-safe).
pub(crate) fn lerp_rgb(a: Color, b: Color, t: f32) -> Color {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    match (rgb_of(a), rgb_of(b)) {
        (Some((r1, g1, b1)), Some((r2, g2, b2))) => {
            let lr = srgb_to_linear(r1) + (srgb_to_linear(r2) - srgb_to_linear(r1)) * t;
            let lg = srgb_to_linear(g1) + (srgb_to_linear(g2) - srgb_to_linear(g1)) * t;
            let lb = srgb_to_linear(b1) + (srgb_to_linear(b2) - srgb_to_linear(b1)) * t;
            Color::Rgb(linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb))
        }
        _ => {
            if t < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

pub(crate) fn brighten_rgb(c: Color, amount: f32) -> Color {
    lerp_rgb(c, Color::Rgb(255, 252, 245), amount)
}

#[cfg(test)]
pub(crate) fn relative_luminance_rgb(r: u8, g: u8, b: u8) -> f64 {
    let lin = |c: u8| {
        let s = c as f64 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

#[cfg(test)]
pub(crate) fn wcag_contrast_ratio(fg: Color, bg: Color) -> f64 {
    let (r1, g1, b1) = rgb_of(fg).expect("fg must be Color::Rgb");
    let (r2, g2, b2) = rgb_of(bg).expect("bg must be Color::Rgb");
    let l1 = relative_luminance_rgb(r1, g1, b1);
    let l2 = relative_luminance_rgb(r2, g2, b2);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Size tier for the Modesty geometric crowned-mouse ASCII art.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseArtSize {
    /// 36x14 sleek geometric low-poly mouse for standard/wide terminals.
    Standard,
    /// 26x7 compact geometric mouse for classic 80x24 and split panes.
    Compact,
}

// Pure classic ASCII (32..=126) paired with single-char material/shading tags:
//   C = Coral bright (crown highlight)     c = Coral C-04 (#FE6850)
//   r = Coral deep (crown shadow bevel)    H = Off-White highlight ridge
//   W = Off-White W-03 (#DDD9CD)           L = Steel Light
//   S = Steel S-02 (#9E9C96)               D = Charcoal Light (#706C67)
//   K = Charcoal Deep                      E = Blazing LED teal-white eye core
//   T = Bright LED teal eye ring           t = LED Teal T-05 (#40B4AE)
//   g = Soft LED teal eye halo             ' ' = background space
pub(crate) const MOUSE_STANDARD_ROWS: &[(&str, &str)] = &[
    (
        "                 /\\                 ",
        "                 Cc                 ",
    ),
    (
        "   _.---._  |\\  /##\\  /|  _.---._   ",
        "   HHWWWLL  CC  CCcc  cr  LLSSSDD   ",
    ),
    (
        " .'##===##'.|#\\/####\\/%|.'===--=='. ",
        " HHWWLLWWLLLCCcCCccccrrcLLSSSDDSSDL ",
    ),
    (
        "/##.'    '.#|\\####%%%%/|=.'    '.==\\",
        "HWWLS    DDLWWCcccrrrrrSLDD    KDSSL",
    ),
    (
        "|##/      \\#|'--------'|=/      \\==|",
        "HWLS      DLWWCcccrrrrrLSD      KDSL",
    ),
    (
        "|==|    .-'####/%%++\\===='-.    |::|",
        "WLSD    HHHWWWWWWWLLLSSSSDDD    KDKS",
    ),
    (
        " \\==\\ .'#####/%%%%++++\\====='. /::/ ",
        " WLSD HHWWWWWWWWWWLLLLLSSSSSDD KDKS ",
    ),
    (
        "  '.=._/====\\%%%%%+++++/::::\\_.:.'  ",
        "  WLSSDHLLLLHWWWWWLLLLLHDDDDLKDDSD  ",
    ),
    (
        "     '-\\++*O@O*\\%%++/*O@O*--/-'     ",
        "     DDHSStTETtHWWLLHtTETtDDLDD     ",
    ),
    (
        "         \\==::.. /\\ ..::==/         ",
        "         HLLLLLL HH SSSSSSH         ",
    ),
    (
        "        `-._  \\:./\\.:/  _.-`        ",
        "        LLLL  HLLHHSSH  SSSS        ",
    ),
    (
        "       ----..  \\:/\\:/  ..----       ",
        "       LLLLLL  HLHHSH  SSSSSS       ",
    ),
    (
        "       _.-''    \\##/    ''-._       ",
        "       LLLLL    HCCH    SSSSS       ",
    ),
    (
        "                 \\/                 ",
        "                 CC                 ",
    ),
];

pub(crate) const MOUSE_COMPACT_ROWS: &[(&str, &str)] = &[
    ("            /\\            ", "            Cc            "),
    ("  .---. |\\ /##\\ /| .---.  ", "  HWWWL CC CCcc cr LSSSD  "),
    (
        " /#.-.#\\\\####%%%%//=.-.=\\ ",
        " HWLSLWWCCcccrrrrSSLDSKDS ",
    ),
    (" |#/ .-'##/%%++\\=='-. \\=| ", " HWL HHHWWWWWLLLSSSDD KDS "),
    ("  '-._/+*O*+\\/+*O*-\\_.-'  ", "  DDDSHStETSHHStETDDLDDD  "),
    ("     --.. \\:..:/ ..--     ", "     LLLL HLLSSH SSSS     "),
    ("            \\/            ", "            CC            "),
];

fn mouse_style_for_tag(tag: u8, pulse: f32, no_color: bool) -> Style {
    if no_color {
        return match tag {
            b'C' | b'c' | b'E' | b'T' => Style::default().add_modifier(Modifier::BOLD),
            _ => Style::default(),
        };
    }
    let p = if pulse.is_finite() {
        pulse.clamp(0.0, 1.0)
    } else {
        0.5
    };
    match tag {
        b'C' => Style::default()
            .fg(brighten_rgb(Color::Rgb(255, 134, 108), p * 0.16))
            .add_modifier(Modifier::BOLD),
        b'c' => Style::default()
            .fg(brighten_rgb(BRAND_CORAL, p * 0.12))
            .add_modifier(Modifier::BOLD),
        b'r' => Style::default().fg(Color::Rgb(198, 70, 52)),
        b'H' => Style::default()
            .fg(brighten_rgb(Color::Rgb(242, 239, 230), p * 0.06))
            .add_modifier(Modifier::BOLD),
        b'W' => Style::default().fg(BRAND_OFF_WHITE),
        b'L' => Style::default().fg(Color::Rgb(184, 180, 171)),
        b'S' => Style::default().fg(BRAND_STEEL),
        b'D' => Style::default().fg(BRAND_CHARCOAL),
        b'K' => Style::default().fg(Color::Rgb(82, 79, 74)),
        b'E' => Style::default()
            .fg(brighten_rgb(Color::Rgb(210, 255, 251), p * 0.28))
            .add_modifier(Modifier::BOLD),
        b'T' => Style::default()
            .fg(brighten_rgb(Color::Rgb(96, 228, 220), p * 0.24))
            .add_modifier(Modifier::BOLD),
        b't' => Style::default()
            .fg(brighten_rgb(BRAND_TEAL, p * 0.20))
            .add_modifier(Modifier::BOLD),
        b'g' => Style::default().fg(brighten_rgb(Color::Rgb(46, 132, 128), p * 0.18)),
        _ => Style::default(),
    }
}

/// Render the faceted low-poly geometric Modesty crowned mouse in pure classic ASCII
/// with Variation 6 brand colors (coral crown, off-white/steel facets, glowing LED teal eyes).
pub(crate) fn render_geometric_mouse_lines(
    size: MouseArtSize,
    pulse: f32,
    no_color: bool,
) -> Vec<Line<'static>> {
    let rows = match size {
        MouseArtSize::Standard => MOUSE_STANDARD_ROWS,
        MouseArtSize::Compact => MOUSE_COMPACT_ROWS,
    };

    rows.iter()
        .map(|(glyphs, tags)| {
            let gb = glyphs.as_bytes();
            let tb = tags.as_bytes();
            let len = gb.len().min(tb.len());
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut i = 0;
            while i < len {
                let tag = tb[i];
                let start = i;
                i += 1;
                while i < len && tb[i] == tag {
                    i += 1;
                }
                let seg = glyphs[start..i].to_string();
                if tag == b' ' {
                    spans.push(Span::raw(seg));
                } else {
                    spans.push(Span::styled(seg, mouse_style_for_tag(tag, pulse, no_color)));
                }
            }
            Line::from(spans)
        })
        .collect()
}

/// MODESTY nameplate: a bare `[ M-01 ]` tag line. The block-letter
/// wordmark was removed; the crowned mouse above it carries the header.
pub(crate) fn render_modesty_banner_lines(
    _tier: MouseArtSize,
    pulse: f32,
    no_color: bool,
) -> Vec<Line<'static>> {
    let teal = |s: String| {
        if no_color {
            Span::styled(s, Style::default().add_modifier(Modifier::BOLD))
        } else {
            let p = if pulse.is_finite() {
                pulse.clamp(0.0, 1.0)
            } else {
                0.5
            };
            Span::styled(
                s,
                Style::default()
                    .fg(brighten_rgb(BRAND_TEAL, p * 0.20))
                    .add_modifier(Modifier::BOLD),
            )
        }
    };
    vec![Line::from(vec![teal("[ M-01 ]".into())])]
}

/// Scrollable header: crowned mouse, then the `[ M-01 ]` tag.
pub(crate) fn modesty_header_lines(
    tier: MouseArtSize,
    pulse: f32,
    no_color: bool,
) -> Vec<Line<'static>> {
    let mut lines = render_geometric_mouse_lines(tier, pulse, no_color);
    lines.push(Line::from(""));
    lines.extend(render_modesty_banner_lines(tier, pulse, no_color));
    lines
}

/// Variation 6 geometric crowned-mouse standard ASCII emblem (36x14).
#[cfg(test)]
pub(crate) fn render_brand_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
    render_geometric_mouse_lines(MouseArtSize::Standard, pulse, false)
}

/// Alias for the geometric crowned-mouse standard ASCII emblem.
#[cfg(test)]
pub(crate) fn render_mouse_emblem_lines(pulse: f32) -> Vec<Line<'static>> {
    render_geometric_mouse_lines(MouseArtSize::Standard, pulse, false)
}

pub(crate) const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/model", "Open model picker or switch (/model <id>)"),
    ("/think", "Set thinking level (off|low|medium|high|max)"),
    ("/harness", "Set harness mode (standard|minimal|auto)"),
    ("/scope", "Switch security compartment scope (or Ctrl+G)"),
    ("/sentinels", "Open Sentinel Pulse drawer (or Ctrl+E)"),
    ("/verify", "Verify SHA-256 audit log chain integrity"),
    ("/audit", "Verify SHA-256 chain & show recent audit entries"),
    (
        "/recall",
        "Fuzzy-match earlier prompt into draft · /recall words",
    ),
    ("/copy-answer", "Copy last assistant text without UI chrome"),
    ("/prefs", "Save view preferences · /prefs save"),
    ("/density", "Set compact or normal spacing"),
    ("/width", "Set Mission or Inspector width · 32..80 or auto"),
    ("/latest", "Return to live output"),
    ("/bell", "Toggle local completion and attention bell"),
    ("/notices", "Show recent session notices"),
    (
        "/sessions",
        "Search recent sessions by title, pin or ID · Tab archives",
    ),
    ("/reopen", "Open archived sessions · optional query"),
    ("/pin", "Pin this session under /pin NAME"),
    ("/unpin", "Unpin current session"),
    ("/archive", "Archive current session without deleting it"),
    ("/unarchive", "Return current session to active list"),
    (
        "/edit",
        "Branch before text prompt N from end · draft only; images stay in original",
    ),
    (
        "/jobs",
        "Text-only jobs · queue/run SECONDS PROMPT · list/start/status/attach/morning",
    ),
    (
        "/theme",
        "Switch theme (after-dark|brand|instrument|synthwave|twilight|fireside|matcha|obsidian)",
    ),
    (
        "/motion",
        "Toggle motion or set snappy, big, cinematic, still or ssh",
    ),
    (
        "/layout",
        "auto | focus | developer | mission | inspector | zen",
    ),
    ("/activity", "Expand or fold completed tool calls"),
    ("/pulse", "Toggle top-right performance stats"),
    ("/sleep", "Sleep now, set minutes or off"),
    ("/dream", "Show the starfield until input or an alert"),
    ("/pet", "Pet the mouse"),
    ("/fun", "Toggle mouse extras"),
    (
        "/auto",
        "Toggle auto-approval mode (hard-deny always active)",
    ),
    ("/new", "Start a new conversation session"),
    (
        "/goal",
        "Set or show the standing goal (/goal <text>, /goal done)",
    ),
    ("/plan", "Plan a task (/plan <task>, /plan go, /plan step)"),
    (
        "/tasks",
        "Open Background Tasks modal (tail output or kill)",
    ),
    (
        "/artifacts",
        "Browse session artifacts with zoom & source inspector (or Ctrl+O)",
    ),
    (
        "/view",
        "Render a local file (HTML, SVG, Mermaid, sdoc, image) inline in chat (/view <path>)",
    ),
    (
        "/split",
        "Toggle pinned side-by-side Live Preview / Diff / Log split pane (or Ctrl+\\)",
    ),
    (
        "/palette",
        "Open fuzzy Command Palette for commands, themes, models & artifacts (or Ctrl+P)",
    ),
    (
        "/find",
        "Search inside this conversation transcript (or Ctrl+R)",
    ),
    (
        "/attach",
        "Attach a local image file to your next message (or Ctrl+V from clipboard)",
    ),
    (
        "/copy-code",
        "Copy the latest fenced code block to the clipboard (/copy-code [N])",
    ),
    (
        "/agents",
        "Open Subagent Fleet cockpit — track, inspect & steer (or Ctrl+F)",
    ),
    (
        "/spawn",
        "Spawn a specialist subagent (/spawn <role> <prompt>)",
    ),
    (
        "/steer",
        "Steer or follow up with a subagent (/steer <id|role> [!now] <msg>)",
    ),
    (
        "/undo",
        "Restore latest workspace checkpoint (/undo [list|<turn_id>])",
    ),
    ("/thinking", "Toggle expanded reasoning & effect trace"),
    ("/rsi", "Show Active RSI telemetry scorecard"),
    ("/good", "Mark last turn as good for RSI"),
    ("/bad", "Mark last turn as needs improvement for RSI"),
    (
        "/sites",
        "Open Tailscale Hosted Sites cockpit (list, start/stop, logs)",
    ),
    ("/plugins", "List active MCP plugin tools"),
    (
        "/peers",
        "Show peer contacts (/peers send <peer_id> <msg>, /peers draft <peer_id> <msg>)",
    ),
    (
        "/update",
        "Check & install latest Modesty build from GitHub (/update [now|force|check])",
    ),
    ("/clear", "Clear screen messages in current view"),
    (
        "/copy",
        "Copy the current mouse selection to the clipboard (or Ctrl+Y)",
    ),
    ("/help", "Show all keyboard shortcuts & commands"),
    ("/quit", "Exit Modesty TUI"),
];

pub(crate) const SEAL_BROKEN_BANNER: &str =
    "This recording does not check out. A step is missing or was changed after the fact. You can watch it, but do not trust it.";
pub(crate) const SENTINEL_SAFETY_FOOTER: &str =
    "Sentinels never edit files or restart services without your Approve key.";
#[test]
fn after_dark_round_trip_and_contrast() {
    let theme = TuiTheme::AfterDark;
    assert_eq!(TuiTheme::parse(theme.as_str()), Some(theme));
    assert_eq!(TuiTheme::Obsidian.next(), theme);
    let p = theme.palette();
    for c in [p.text, p.muted, p.dim, p.accent, p.secondary, p.code_fg] {
        assert!(wcag_contrast_ratio(c, p.code_bg) >= 4.5);
    }
}
