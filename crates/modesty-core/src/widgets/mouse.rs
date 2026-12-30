//! The paper mouse as a ready-made widget: what he does is what Modesty does.
//!
//! His poses in `mouse/` are drawn from the same model as the mouse in the desktop app.

use chrono::{NaiveDateTime, Timelike};
use serde_json::json;

use super::{read, Size, Widget};
use crate::runtime::glance::Glance;

/// The ids he has in the list of widgets, with his names there.
const READY: [(&str, &str, Size); 2] = [
    ("mouse", "The mouse", Size::Small),
    ("mouse-wide", "The mouse", Size::Medium),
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
    let ask = now.waiting.first();
    let work = now.working.first();
    let many;
    let (pose, title, what) = if let Some(ask) = ask {
        (
            include_str!("mouse/ask.svg"),
            "Needs you",
            Some(ask.what.as_str()),
        )
    } else if now.helpers > 0 {
        let pose = match now.helpers {
            1 => include_str!("mouse/help1.svg"),
            2 => include_str!("mouse/help2.svg"),
            3 => include_str!("mouse/help3.svg"),
            _ => include_str!("mouse/help4.svg"),
        };
        many = match now.helpers {
            1 => "1 helper".to_string(),
            n => format!("{n} helpers"),
        };
        (pose, many.as_str(), work.map(|w| w.what.as_str()))
    } else if let Some(work) = work {
        (
            include_str!("mouse/work.svg"),
            "At work",
            Some(work.what.as_str()),
        )
    } else if (6..23).contains(&clock.hour()) {
        (include_str!("mouse/rest.svg"), "All quiet", None)
    } else {
        (include_str!("mouse/sleep.svg"), "All quiet", None)
    };
    let what = what.filter(|w| !w.trim().is_empty());
    let busy = ask.is_some() || now.helpers > 0 || work.is_some();

    let (w, h) = size.points();
    let wide = size != Size::Small;
    // Where he stands: the right half, or above the words.
    let (x, y, box_w, box_h) = match (wide, what.is_some()) {
        (true, _) => (w / 2.0, 14.0, w / 2.0 - 12.0, h - 26.0),
        (false, true) => (12.0, 9.0, w - 24.0, 91.0),
        (false, false) => (12.0, 11.0, w - 24.0, 117.0),
    };
    let pose = pose.trim_end().replacen(
        "<svg ",
        &format!(r#"<svg x="{x}" y="{y}" width="{box_w}" height="{box_h}" preserveAspectRatio="xMidYMax meet" "#),
        1,
    );
    let art =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}">{pose}</svg>"#);

    let tone = if ask.is_some() { "accent" } else { "ink" };
    let heading = json!({ "part": "text", "text": title, "bold": true, "tone": tone, "lines": 1,
        "size": if wide { "title" } else { "body" } });
    // A phone asks only now and then: the time says how old this is.
    let time = json!({ "part": "text", "text": if busy { "{time}" } else { "" }, "size": "small",
        "tone": "soft", "lines": 1 });
    let about = json!({ "part": "text", "text": if what.is_some() { "{what}" } else { "" },
        "size": if wide { "body" } else { "small" }, "tone": "soft", "lines": if wide { 3 } else { 2 } });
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
    widget.art = Some(art);
    let chat = ask
        .map(|a| a.session_id.clone())
        .or_else(|| work.map(|w| w.session_id.clone()));
    Some((widget, chat))
}
