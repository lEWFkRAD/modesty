//! The paper mouse as a ready-made widget: what he does is what Modesty does.
//!
//! His poses in `mouse/` are pictures of the mouse in the desktop app. Those in `mouse/big/` are the
//! same ones with more dots, for the large widget.

use chrono::{NaiveDateTime, Timelike};
use serde_json::json;

use super::{photo::Photo, read, Size, Widget};
use crate::runtime::glance::Glance;

/// The ids he has in the list of widgets, with his names there.
const READY: [(&str, &str, Size); 3] = [
    ("mouse", "The mouse", Size::Small),
    ("mouse-wide", "The mouse", Size::Medium),
    ("mouse-big", "The mouse", Size::Large),
];

pub(crate) fn ready() -> impl Iterator<Item = (&'static str, &'static str, Size)> {
    READY.into_iter()
}

pub(crate) fn size_of(id: &str) -> Option<Size> {
    ready().find(|r| r.0 == id).map(|r| r.2)
}

/// The widget at one moment, and the chat that a tap on it opens.
pub(crate) fn at(
    size: Size,
    now: &Glance,
    clock: NaiveDateTime,
) -> Option<(Widget, Option<String>)> {
    let big = size == Size::Large;
    macro_rules! pose {
        ($name:literal) => {
            if big {
                include_bytes!(concat!("mouse/big/", $name, ".png")) as &[u8]
            } else {
                include_bytes!(concat!("mouse/", $name, ".png")) as &[u8]
            }
        };
    }
    let ask = now.waiting.first();
    let work = now.working.first();
    let many;
    let (png, title, what): (&[u8], _, _) = if let Some(ask) = ask {
        (pose!("ask"), "Needs you", Some(ask.what.as_str()))
    } else if now.helpers > 0 {
        let pose: &[u8] = match now.helpers {
            1 => pose!("help1"),
            2 => pose!("help2"),
            3 => pose!("help3"),
            _ => pose!("help4"),
        };
        many = match now.helpers {
            1 => "1 helper".to_string(),
            n => format!("{n} helpers"),
        };
        (pose, many.as_str(), work.map(|w| w.what.as_str()))
    } else if let Some(work) = work {
        (pose!("work"), "At work", Some(work.what.as_str()))
    } else if (6..23).contains(&clock.hour()) {
        (pose!("rest"), "All quiet", None)
    } else {
        (pose!("sleep"), "All quiet", None)
    };
    let what = what.filter(|w| !w.trim().is_empty());
    let busy = ask.is_some() || now.helpers > 0 || work.is_some();

    let (w, h) = size.points();
    let wide = size == Size::Medium;
    let small = size == Size::Small;
    // Where he stands: the right half, or above the words.
    let (x, y, w, h) = match (size, what.is_some()) {
        (Size::Medium, _) => (w / 2.0, 14.0, w / 2.0 - 12.0, h - 26.0),
        (Size::Small, true) => (12.0, 9.0, w - 24.0, 91.0),
        (Size::Small, false) => (12.0, 11.0, w - 24.0, 117.0),
        (Size::Large, true) => (28.0, 22.0, w - 56.0, h - 136.0),
        (Size::Large, false) => (28.0, 24.0, w - 56.0, h - 92.0),
    };
    let tone = if ask.is_some() { "accent" } else { "ink" };
    let heading = json!({ "part": "text", "text": title, "bold": true, "tone": tone, "lines": 1,
        "size": if small { "body" } else { "title" } });
    // A phone asks only now and then: the time says how old this is.
    let time = json!({ "part": "text", "text": if busy { "{time}" } else { "" }, "size": "small",
        "tone": "soft", "lines": 1 });
    let about = json!({ "part": "text", "text": if what.is_some() { "{what}" } else { "" },
        "size": if small { "small" } else { "body" }, "tone": "soft", "lines": if wide { 3 } else { 2 } });
    let body = if wide {
        let words = json!({ "part": "column", "grow": true, "items": [heading, about, time] });
        let his = json!({ "part": "column", "grow": true, "items": [] });
        json!([{ "part": "space" }, { "part": "row", "items": [words, his] }, { "part": "space" }])
    } else {
        let top = json!({ "part": "row", "align": "between", "items": [heading, time] });
        json!([{ "part": "space" }, { "part": "column", "items": [top, about] }])
    };
    let widget = json!({
        "name": "The mouse",
        "size": size,
        "look": { "paper": "#2a2827", "ink": "#ece8e0", "accent": "#ff7260", "font": "atkinson" },
        // As values, so that braces in somebody's words stay words.
        "values": { "what": what.unwrap_or_default(), "time": clock.format("%-I:%M %p").to_string() },
        "body": body,
    });
    let mut widget = read(&widget.to_string()).ok()?;
    widget.photo = Some(Photo { png, x, y, w, h });
    let chat = ask
        .map(|a| a.session_id.clone())
        .or_else(|| work.map(|w| w.session_id.clone()));
    Some((widget, chat))
}
