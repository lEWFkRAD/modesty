//! Widgets for the home screen of a phone, which Modesty makes from a sentence.
//!
//! The model writes a ```` ```widget ```` block with one JSON object, and a ```` ```svg ```` block
//! with the picture behind it (`guide.md` is the page it is taught with). [`read`] turns both into a
//! [`Widget`] and forgives what small models get wrong. [`draw`] makes the finished picture, so
//! that every phone and the chat show the same widget, and says where its keys and clocks are.
//!
//! What the model wrote is only ever data: nothing in a widget can run, load an address or read a
//! file.

mod art;
mod draw;
mod icons;
pub(crate) mod mouse;
mod photo;
mod text;

pub use draw::{draw, Drawn, Look, Spot};

use std::collections::{BTreeMap, BTreeSet};

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The page that teaches the model the format, as a skill it can load.
pub(crate) const GUIDE: &str = include_str!("guide.md");

const MAX_JSON_BYTES: usize = 32 * 1024;
const MAX_ART_BYTES: usize = 256 * 1024;
const MAX_PARTS: usize = 40;
const MAX_DEPTH: usize = 5;
const MAX_NAME_CHARS: usize = 40;
const MAX_TEXT_CHARS: usize = 200;
const MAX_SAY_CHARS: usize = 400;
const MAX_VALUE_CHARS: usize = 160;
const MAX_LIST: usize = 60;
const MAX_VALUES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Size {
    Small,
    Medium,
    Large,
}

impl Size {
    /// Width and height in points, as the model was told.
    pub fn points(self) -> (f32, f32) {
        match self {
            Size::Small => (170.0, 170.0),
            Size::Medium => (364.0, 170.0),
            Size::Large => (364.0, 382.0),
        }
    }

    fn read(raw: Option<&Value>) -> Self {
        match word(raw).as_deref() {
            Some("medium" | "wide") => Size::Medium,
            Some("large" | "big" | "tall") => Size::Large,
            _ => Size::Small,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    fn read(raw: &Value) -> Option<Self> {
        let s = raw.as_str()?.trim().trim_start_matches('#');
        if !s.is_ascii() {
            return None;
        }
        let two = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
        let one = |i: usize| u8::from_str_radix(s.get(i..=i)?, 16).ok().map(|v| v * 17);
        match s.len() {
            3 | 4 => Some(Rgb(one(0)?, one(1)?, one(2)?)),
            6 | 8 => Some(Rgb(two(0)?, two(2)?, two(4)?)),
            _ => None,
        }
    }

    pub(crate) fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    pub(crate) fn light(self) -> f32 {
        let part = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(self.0) + 0.7152 * part(self.1) + 0.0722 * part(self.2)
    }

    pub(crate) fn contrast(self, other: Self) -> f32 {
        let (a, b) = (self.light(), other.light());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Font {
    Chakra,
    Fraunces,
    Karla,
    Lora,
    Nunito,
    Atkinson,
}

impl Font {
    fn read(raw: Option<&Value>) -> Self {
        match word(raw).as_deref() {
            Some("fraunces") => Font::Fraunces,
            Some("karla") => Font::Karla,
            Some("lora") => Font::Lora,
            Some("nunito") => Font::Nunito,
            Some("atkinson") => Font::Atkinson,
            _ => Font::Chakra,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Ink,
    Soft,
    Accent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextSize {
    Small,
    Body,
    Title,
    Big,
    Huge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    Start,
    Between,
}

/// Where the parts stand when there is a picture behind them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Words {
    Top,
    Bottom,
}

/// What a key does.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tap {
    /// Counts a value up or down.
    Add { key: String, by: f64 },
    /// Opens the app with this message written, for the person to send.
    Say(String),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Part {
    Text {
        text: String,
        size: TextSize,
        tone: Tone,
        bold: bool,
        lines: usize,
    },
    Icon {
        name: String,
        size: f32,
        tone: Tone,
    },
    Row {
        items: Vec<Part>,
        align: Align,
    },
    Column {
        items: Vec<Part>,
        grow: bool,
    },
    Ring {
        value: Value,
        of: Value,
        text: String,
    },
    Bar {
        value: Value,
        of: Value,
    },
    Dots {
        done: Value,
        of: Value,
    },
    Chart {
        values: Value,
        line: bool,
    },
    Countdown {
        to: NaiveDateTime,
        clock: bool,
    },
    Button {
        text: String,
        tap: Tap,
    },
    Space,
}

/// Where a value is looked up. One lookup never reads both, so that nothing the person keeps can
/// end up in a web search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum From {
    Web,
    Mine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fill {
    pub from: From,
    pub what: String,
}

/// How often the values are looked up again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Every {
    Never,
    HalfHour,
    Hour,
    Morning,
}

/// When counted values go back to their start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Resets {
    Never,
    Day,
    Week,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Widget {
    pub name: String,
    pub size: Size,
    pub fill: BTreeMap<String, Fill>,
    pub every: Every,
    pub resets: Resets,
    /// The values as written: where counted ones start, and samples for the ones in `fill`.
    pub start: Map<String, Value>,
    pub(crate) paper: (Rgb, Rgb),
    pub(crate) ink: Rgb,
    pub(crate) accent: Rgb,
    pub(crate) font: Font,
    pub(crate) words: Option<Words>,
    pub(crate) body: Vec<Part>,
    pub(crate) art: Option<String>,
    /// Only for widgets that come with Modesty: in place of a drawn picture.
    pub(crate) photo: Option<photo::Photo>,
    json: String,
}

impl Widget {
    /// Every key of the widget with what it does, in the order [`Spot`]s number them.
    pub fn taps(&self) -> Vec<&Tap> {
        fn walk<'a>(parts: &'a [Part], out: &mut Vec<&'a Tap>) {
            for part in parts {
                match part {
                    Part::Button { tap, .. } => out.push(tap),
                    Part::Row { items, .. } | Part::Column { items, .. } => walk(items, out),
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.body, &mut out);
        out
    }

    /// The values that the person changes with a key.
    pub fn counted(&self) -> BTreeSet<&str> {
        self.taps()
            .into_iter()
            .filter_map(|tap| match tap {
                Tap::Add { key, .. } => Some(key.as_str()),
                Tap::Say(_) => None,
            })
            .collect()
    }

    /// The text kept in the record of pieces. [`read`] reads it back.
    pub fn source(&self) -> String {
        match &self.art {
            Some(art) => format!("{}\n\n{art}", self.json),
            None => self.json.clone(),
        }
    }

    /// The day from which counted values count, for a widget that starts over.
    pub fn counts_from(&self, today: NaiveDate) -> Option<NaiveDate> {
        use chrono::Datelike;
        match self.resets {
            Resets::Never => None,
            Resets::Day => Some(today),
            Resets::Week => {
                Some(today - chrono::Duration::days(today.weekday().num_days_from_monday().into()))
            }
        }
    }
}

/// Reads one widget: the JSON object, and the picture when one follows. The error is a sentence
/// for the person who asked for the widget.
pub fn read(text: &str) -> Result<Widget, &'static str> {
    const NOT_RIGHT: &str = "It was not written the right way.";
    let json = object_in(text).ok_or(NOT_RIGHT)?;
    if json.len() > MAX_JSON_BYTES {
        return Err("It is too big for a widget.");
    }
    let raw: Value = serde_json::from_str(json)
        .or_else(|_| serde_json::from_str(&without_loose_commas(json)))
        .map_err(|_| NOT_RIGHT)?;
    let after = &text[json.as_ptr() as usize - text.as_ptr() as usize + json.len()..];
    let art = art::picture_in(after)
        .or_else(|| {
            raw.get("art")
                .and_then(Value::as_str)
                .and_then(art::picture_in)
        })
        .filter(|art| art.len() <= MAX_ART_BYTES);
    let look = raw.get("look").cloned().unwrap_or(Value::Null);
    let paper = match look.get("paper") {
        Some(Value::Array(both)) => {
            let top = both.first().and_then(Rgb::read);
            let bottom = both.last().and_then(Rgb::read);
            top.zip(bottom)
        }
        Some(one) => Rgb::read(one).map(|c| (c, c)),
        None => None,
    }
    .unwrap_or((Rgb(0x2a, 0x28, 0x27), Rgb(0x2a, 0x28, 0x27)));
    let color = |key: &str, or: Rgb| look.get(key).and_then(Rgb::read).unwrap_or(or);

    let mut body = Vec::new();
    let mut left = MAX_PARTS;
    for part in raw
        .get("body")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        body.extend(read_part(part, 0, &mut left));
    }
    // A picture alone is a widget too.
    if body.is_empty() && art.is_none() {
        return Err("There is nothing on it.");
    }

    let mut start = Map::new();
    for (key, value) in raw
        .get("values")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if start.len() < MAX_VALUES && is_key(key) {
            start.insert(key.clone(), clean_value(value));
        }
    }
    let mut widget = Widget {
        name: clean(raw.get("name"), MAX_NAME_CHARS),
        size: Size::read(raw.get("size")),
        fill: BTreeMap::new(),
        every: match word(raw.get("every")).as_deref() {
            Some("30 min" | "30 minutes" | "30min" | "half hour") => Every::HalfHour,
            Some("hour" | "hourly" | "1 hour" | "every hour") => Every::Hour,
            Some("morning" | "day" | "daily" | "every morning") => Every::Morning,
            _ => Every::Never,
        },
        resets: match word(raw.get("resets")).as_deref() {
            Some("day" | "daily" | "every day" | "morning") => Resets::Day,
            Some("week" | "weekly" | "every week") => Resets::Week,
            _ => Resets::Never,
        },
        start,
        paper,
        ink: color("ink", Rgb(0xec, 0xe8, 0xe0)),
        accent: color("accent", Rgb(0xff, 0x72, 0x60)),
        font: Font::read(look.get("font")),
        words: match word(raw.get("words")).as_deref() {
            Some("top") => Some(Words::Top),
            Some("bottom") => Some(Words::Bottom),
            _ => None,
        },
        body,
        art,
        photo: None,
        json: json.to_string(),
    };
    if widget.name.is_empty() {
        widget.name = "Widget".to_string();
    }
    // A value that the person counts cannot be looked up as well.
    let counted: BTreeSet<String> = widget.counted().into_iter().map(String::from).collect();
    for (key, raw) in raw
        .get("fill")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let (what, from) = match raw {
            Value::Object(o) => (clean(o.get("what"), MAX_TEXT_CHARS), word(o.get("from"))),
            other => (clean(Some(other), MAX_TEXT_CHARS), None),
        };
        if what.is_empty() || !is_key(key) || counted.contains(key) {
            continue;
        }
        let from = match from.as_deref() {
            Some("mine" | "me" | "my" | "chats" | "notes" | "files") => From::Mine,
            _ => From::Web,
        };
        if widget.fill.len() < MAX_VALUES {
            widget.fill.insert(key.clone(), Fill { from, what });
        }
    }
    for key in counted {
        let begin = widget.start.get(&key).and_then(number).unwrap_or(0.0);
        widget.start.insert(key, number_value(begin));
    }
    Ok(widget)
}

/// Every widget in a message, in order.
pub fn in_message(content: &str) -> Vec<Result<Widget, &'static str>> {
    let lines: Vec<&str> = content.split('\n').collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if is_fence(lines[at]) {
            let (text, next) = block_at(&lines, at);
            out.push(read(&text));
            at = next;
        } else {
            at += 1;
        }
    }
    out
}

/// Whether a line opens a widget.
pub(crate) fn is_fence(line: &str) -> bool {
    line.trim()
        .strip_prefix("```")
        .is_some_and(|lang| lang.trim().eq_ignore_ascii_case("widget"))
}

/// Where a widget starts in the lines of a message, given its opening fence at `at`: its text
/// with the picture that follows, and the line after both. Models often leave out the closing
/// fences.
pub(crate) fn block_at(lines: &[&str], at: usize) -> (String, usize) {
    let fence = |line: &str| line.trim_start().starts_with("```");
    let mut end = at + 1;
    while end < lines.len() && !fence(lines[end]) {
        end += 1;
    }
    let mut text = lines[at + 1..end].join("\n");
    let mut next = end;
    // Past the closing fence and empty lines to the picture, if it comes right after.
    while next < lines.len() && matches!(lines[next].trim(), "" | "```") {
        next += 1;
    }
    let opens = |line: &str| {
        let line = line.trim_start().to_ascii_lowercase();
        line.starts_with("<svg") || line.starts_with("```svg") || line.starts_with("```xml")
    };
    if next >= lines.len() || !opens(lines[next]) {
        let closed = end < lines.len() && lines[end].trim() == "```";
        return (text, if closed { end + 1 } else { end });
    }
    let mut stop = next + 1;
    while stop < lines.len() && !fence(lines[stop]) && !lines[stop - 1].contains("</svg>") {
        stop += 1;
    }
    let from = if fence(lines[next]) { next + 1 } else { next };
    text.push_str("\n\n");
    text.push_str(&lines[from.min(stop)..stop].join("\n"));
    if stop < lines.len() && lines[stop].trim() == "```" {
        stop += 1;
    }
    (text, stop)
}

/// The first JSON object in a text, by its braces.
fn object_in(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for (i, b) in text.bytes().enumerate().skip(start) {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'{' if !quoted => depth += 1,
            b'}' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Takes out commas in front of a closing bracket, which JSON does not allow.
fn without_loose_commas(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let (mut quoted, mut escaped) = (false, false);
    for (i, c) in json.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted && json[i + 1..].trim_start().starts_with(['}', ']']) => continue,
            _ => {}
        }
        out.push(c);
    }
    out
}

fn word(raw: Option<&Value>) -> Option<String> {
    Some(raw?.as_str()?.trim().to_lowercase())
}

fn is_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 32 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One line without control characters.
pub(crate) fn clean_text(raw: &str, max: usize) -> String {
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn clean(raw: Option<&Value>, max: usize) -> String {
    match raw {
        Some(Value::String(s)) => clean_text(s, max),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// A value that a widget can show: a number, a line of text, or a list of numbers.
pub(crate) fn clean_value(raw: &Value) -> Value {
    match raw {
        Value::Number(_) => raw.clone(),
        Value::String(s) => Value::String(clean_text(s, MAX_VALUE_CHARS)),
        Value::Bool(yes) => Value::String(if *yes { "yes" } else { "no" }.to_string()),
        Value::Array(list) => Value::Array(
            list.iter()
                .filter_map(number)
                .take(MAX_LIST)
                .map(number_value)
                .collect(),
        ),
        Value::Null | Value::Object(_) => Value::Null,
    }
}

/// The number in a value, also when it is written as text, such as `"1,240 steps"`.
pub(crate) fn number(raw: &Value) -> Option<f64> {
    match raw {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let s = s.trim().replace(',', "");
            let s = s.trim_start_matches(['$', '€', '£', '+']);
            let end = s
                .char_indices()
                .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && c == '-')))
                .map_or(s.len(), |(i, _)| i);
            s[..end].parse().ok()
        }
        _ => None,
    }
    .filter(|n: &f64| n.is_finite())
}

pub(crate) fn number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

fn read_part(raw: &Value, depth: usize, left: &mut usize) -> Option<Part> {
    if *left == 0 || depth > MAX_DEPTH {
        return None;
    }
    *left -= 1;
    if let Value::String(s) = raw {
        return Some(Part::Text {
            text: clean_text(s, MAX_TEXT_CHARS),
            size: TextSize::Body,
            tone: Tone::Ink,
            bold: false,
            lines: 2,
        });
    }
    let get = |key: &str| raw.get(key);
    let tone = match word(get("tone")).as_deref() {
        Some("accent") => Tone::Accent,
        Some("soft") => Tone::Soft,
        _ => Tone::Ink,
    };
    let some = |keys: [&str; 2]| {
        keys.into_iter()
            .find_map(|k| raw.get(k))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let mut items = |depth: usize| -> Vec<Part> {
        let list = raw.get("items").and_then(Value::as_array);
        list.into_iter()
            .flatten()
            .filter_map(|item| read_part(item, depth + 1, left))
            .collect()
    };
    Some(match word(get("part").or_else(|| get("type")))?.as_str() {
        "text" => {
            let text = clean(get("text"), MAX_TEXT_CHARS);
            if text.is_empty() {
                return None;
            }
            let size = match word(get("size")).as_deref() {
                Some("small") => TextSize::Small,
                Some("title") => TextSize::Title,
                Some("big") => TextSize::Big,
                Some("huge") => TextSize::Huge,
                _ => TextSize::Body,
            };
            let lines = get("lines").and_then(Value::as_u64).unwrap_or(match size {
                TextSize::Huge => 1,
                _ => 2,
            });
            Part::Text {
                text,
                size,
                tone,
                bold: get("bold").and_then(Value::as_bool).unwrap_or(false),
                lines: lines.clamp(1, 8) as usize,
            }
        }
        "icon" => Part::Icon {
            name: clean(get("name"), 40).to_lowercase(),
            size: get("size")
                .and_then(number)
                .map_or(22.0, |n| n as f32)
                .clamp(12.0, 72.0),
            tone,
        },
        "row" => Part::Row {
            items: items(depth),
            align: match word(get("align")).as_deref() {
                Some("between") => Align::Between,
                _ => Align::Start,
            },
        },
        "column" => Part::Column {
            items: items(depth),
            grow: get("grow").and_then(Value::as_bool).unwrap_or(false),
        },
        "ring" => Part::Ring {
            value: some(["value", "done"]),
            of: some(["of", "max"]),
            text: clean(get("text"), 24),
        },
        "bar" => Part::Bar {
            value: some(["value", "done"]),
            of: some(["of", "max"]),
        },
        "dots" => Part::Dots {
            done: some(["done", "value"]),
            of: some(["of", "max"]),
        },
        "chart" => Part::Chart {
            values: some(["values", "value"]),
            line: word(get("style")).as_deref() == Some("line"),
        },
        "countdown" => {
            let to = clean(get("to"), 40);
            Part::Countdown {
                to: moment(&to)?,
                clock: word(get("show")).as_deref() == Some("clock"),
            }
        }
        "button" => {
            let text = clean(get("text"), 24);
            let what = get("do")?;
            let tap = if let Some(key) = what.get("add").and_then(Value::as_str) {
                if !is_key(key) {
                    return None;
                }
                let by = what.get("by").and_then(number).unwrap_or(1.0);
                Tap::Add {
                    key: key.to_string(),
                    by: by.clamp(-1e6, 1e6),
                }
            } else {
                let say = clean(what.get("say"), MAX_SAY_CHARS);
                if say.is_empty() {
                    return None;
                }
                Tap::Say(say)
            };
            if text.is_empty() {
                return None;
            }
            Part::Button { text, tap }
        }
        "space" => Part::Space,
        _ => return None,
    })
}

/// A moment in the person's own time, as models write it.
fn moment(raw: &str) -> Option<NaiveDateTime> {
    const FORMS: [&str; 4] = [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ];
    let raw = raw.trim().trim_end_matches('Z');
    FORMS
        .iter()
        .find_map(|form| NaiveDateTime::parse_from_str(raw, form).ok())
        .or_else(|| {
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
        // With an offset at the end: the clock time counts.
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(raw)
                .ok()
                .map(|t| t.naive_local())
        })
}

#[cfg(test)]
mod tests;
