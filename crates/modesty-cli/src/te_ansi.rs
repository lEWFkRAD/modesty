use std::ffi::OsStr;
use std::io::{self, IsTerminal};

/// Per https://no-color.org/, `NO_COLOR` disables color only when present AND non-empty.
pub fn no_color_active(val: Option<&OsStr>) -> bool {
    val.is_some_and(|v| !v.is_empty())
}

fn enabled() -> bool {
    io::stderr().is_terminal() && !no_color_active(std::env::var_os("NO_COLOR").as_deref())
}

pub fn paint_with(use_color: bool, code: &str, s: &str) -> String {
    if use_color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn paint(code: &str, s: &str) -> String {
    paint_with(enabled(), code, s)
}

pub fn orange(s: &str) -> String {
    paint("1;38;2;240;84;40", s)
} // #F05428 Signal Orange
pub fn cobalt(s: &str) -> String {
    paint("38;2;64;134;245", s)
} // #4086F5 Encoder Cobalt
pub fn mint(s: &str) -> String {
    paint("38;2;27;158;104", s)
} // #1B9E68 Encoder Mint
pub fn ochre(s: &str) -> String {
    paint("38;2;212;150;26", s)
} // #D4961A Encoder Ochre
pub fn red(s: &str) -> String {
    paint("1;38;2;212;53;44", s)
} // #D4352C Signal Red
pub fn dim(s: &str) -> String {
    paint("38;2;138;135;126", s)
} // Silkscreen Stone
pub fn stone(s: &str) -> String {
    paint("1;38;2;236;234;227", s)
} // Warm Stone

pub fn kv_led(used: u64, ctx: u64, width: usize) -> String {
    let cap = ctx.max(1);
    let pct = ((used.saturating_mul(100) + cap / 2) / cap).min(100) as usize;
    let filled = if used > 0 {
        ((pct * width + 50) / 100).max(1).min(width)
    } else {
        0
    };
    let empty = width.saturating_sub(filled);
    let lit = "▪".repeat(filled);
    let off = "▫".repeat(empty);
    let lit_colored = if pct >= 90 {
        red(&lit)
    } else if pct >= 75 {
        ochre(&lit)
    } else {
        cobalt(&lit)
    };
    format!("{lit_colored}{}", dim(&off))
}
