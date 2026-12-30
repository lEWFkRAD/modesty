use super::*;

const WATER: &str = r##"{
  "name": "Water", "size": "small",
  "look": { "paper": ["#0b2a3a", "#0e4a5e"], "ink": "#eafaff", "accent": "#5cd6ff", "font": "nunito" },
  "words": "bottom",
  "values": { "done": 0, "goal": 8 },
  "every": "never", "resets": "day",
  "body": [
    { "part": "text", "text": "{done} of {goal}", "size": "big" },
    { "part": "dots", "done": "{done}", "of": 8 },
    { "part": "button", "text": "Add one", "do": { "add": "done", "by": 1 } },
  ]
}"##;

const TIDE: &str = r##"{
  "name": "Tide", "size": "medium",
  "look": { "paper": "#102030", "ink": "#ffffff", "accent": "#ffcc66", "font": "lora" },
  "values": { "high": "6:42 PM" },
  "fill": { "high": { "from": "web", "what": "Next high tide in Nags Head." } },
  "every": "hour",
  "body": [
    { "part": "text", "text": "High tide", "size": "small", "tone": "soft" },
    { "part": "text", "text": "{high}", "size": "huge" },
    { "part": "row", "items": [
      { "part": "icon", "name": "waves" },
      { "part": "button", "text": "Best time to swim?", "do": { "say": "When should I swim?" } }
    ] }
  ]
}"##;

fn shown<'a>(values: &'a Map<String, Value>, missing: &'a BTreeSet<String>) -> Look<'a> {
    Look {
        width: 170.0,
        height: 170.0,
        scale: 1.0,
        values,
        missing,
        now: moment("2026-12-28T20:15").unwrap(),
        own_clocks: false,
        see_through: false,
    }
}

/// The color of one point of a picture.
fn color_at(png: &[u8], x: u32, y: u32) -> [u8; 3] {
    let mut reader = png::Decoder::new(png).read_info().unwrap();
    let mut data = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut data).unwrap();
    let at = (y * info.width + x) as usize * 3;
    [data[at], data[at + 1], data[at + 2]]
}

#[test]
fn a_widget_is_read_with_the_mistakes_models_make() {
    // A comma too many, no closing fence, and a picture right after.
    let message = format!(
        "Here it is.\n\n```widget\n{WATER}\n\n```svg\n<svg viewBox=\"0 0 170 170\"><rect width=\"9\" height=\"9\"/></svg>\n```\nTap it."
    );
    let found = in_message(&message);
    assert_eq!(found.len(), 1);
    let widget = found[0].as_ref().unwrap();
    assert_eq!((widget.name.as_str(), widget.size), ("Water", Size::Small));
    assert_eq!(widget.resets, Resets::Day);
    assert_eq!(widget.counted(), BTreeSet::from(["done"]));
    assert!(widget.art.as_deref().unwrap().ends_with("</svg>"));
    // What is kept gives the same widget again.
    assert_eq!(&read(&widget.source()).unwrap(), widget);

    let lines: Vec<&str> = message.split('\n').collect();
    let at = lines.iter().position(|l| is_fence(l)).unwrap();
    let (_, next) = block_at(&lines, at);
    assert_eq!(lines[next], "Tap it.");
}

#[test]
fn a_message_can_hold_more_than_one_widget() {
    let message = format!("```widget\n{WATER}\n```\nor\n```widget\n{TIDE}\n```\n```html\n<p>\n```");
    let names: Vec<String> = in_message(&message)
        .into_iter()
        .map(|w| w.unwrap().name)
        .collect();
    assert_eq!(names, ["Water", "Tide"]);
    let broken = in_message("```widget\n{ \"name\": \"Half\n```");
    assert!(broken[0].is_err());
    assert!(in_message("```json\n{}\n```").is_empty());
}

#[test]
fn a_value_is_looked_up_on_the_web_or_at_home() {
    let widget = read(TIDE).unwrap();
    assert_eq!(widget.fill["high"].from, From::Web);
    assert_eq!(widget.every, Every::Hour);
    let mine = TIDE.replace(r#""from": "web""#, r#""from": "mine""#);
    assert_eq!(read(&mine).unwrap().fill["high"].from, From::Mine);
    // A value that is counted with a key is not looked up.
    let both = WATER.replace(
        r#""every": "never""#,
        r#""fill": { "done": "How many?", "goal": "How many are healthy?" }, "every": "never""#,
    );
    let keys: Vec<String> = read(&both).unwrap().fill.into_keys().collect();
    assert_eq!(keys, ["goal"]);
}

#[test]
fn a_picture_that_breaks_off_is_closed() {
    let whole = r#"<svg viewBox="0 0 9 9"><g><rect width="9"/></g></svg> and more"#;
    assert_eq!(
        art::picture_in(whole).unwrap(),
        r#"<svg viewBox="0 0 9 9"><g><rect width="9"/></g></svg>"#
    );
    let mut stuck =
        String::from("<svg viewBox=\"0 0 9 9\">\n<g fill=\"red\">\n<rect width=\"9\"/>\n");
    for i in 0..40 {
        stuck.push_str(&format!("<circle cx=\"{i}\" cy=\"4.5\" r=\"1\"/>\n"));
    }
    stuck.push_str("<circle cx=\"41\" cy=");
    let mended = art::picture_in(&stuck).unwrap();
    assert!(mended.ends_with("</g></svg>"), "{mended}");
    assert_eq!(mended.matches("<circle").count(), 1);
}

#[test]
fn a_picture_cannot_read_a_file_or_write_words() {
    let dir = tempfile::tempdir().unwrap();
    let secret = dir.path().join("secret.svg");
    let red = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 170 170"><rect width="170" height="170" fill="red"/></svg>"#;
    std::fs::write(&secret, red).unwrap();
    let art = format!(
        r#"<svg viewBox="0 0 170 170"><image href="{}" width="170" height="170"/><text x="0" y="90" font-size="200" fill="red">####</text></svg>"#,
        secret.display()
    );
    let widget = read(&format!(
        r##"{{"look": {{"paper": "#102030"}}, "body": []}} {art}"##
    ))
    .unwrap();
    let (values, missing) = (Map::new(), BTreeSet::new());
    let drawn = draw(&widget, &shown(&values, &missing)).unwrap();
    for at in [20, 60, 85, 120] {
        assert_eq!(color_at(&drawn.png, at, at), [0x10, 0x20, 0x30]);
    }
}

#[test]
fn a_picture_with_an_attribute_twice_is_still_drawn() {
    let widget = read(
        r##"{"look": {"paper": "#102030"}, "body": []} <svg viewBox="0 0 170 170"><rect width="170" height="170" fill="#00ff00" width="170" id="a&b"/></svg>"##,
    )
    .unwrap();
    let (values, missing) = (Map::new(), BTreeSet::new());
    let drawn = draw(&widget, &shown(&values, &missing)).unwrap();
    assert_eq!(color_at(&drawn.png, 85, 85), [0, 255, 0]);
}

#[test]
fn keys_have_a_place_on_the_picture() {
    let widget = read(WATER).unwrap();
    let missing = BTreeSet::new();
    let drawn = draw(&widget, &shown(&widget.start, &missing)).unwrap();
    assert_eq!((drawn.width, drawn.height), (170, 170));
    assert_eq!(drawn.words, "0 of 8");
    let [Spot::Key {
        n: 0,
        x,
        y,
        w,
        h,
        text,
        opens: false,
    }] = drawn.spots.as_slice()
    else {
        panic!("{:?}", drawn.spots);
    };
    assert_eq!(text, "Add one");
    assert!(*x >= 0.0 && *y >= 0.0 && x + w <= 170.0 && y + h <= 170.0 && *h > 30.0);
    // The key is drawn where it says.
    let middle = color_at(&drawn.png, (x + 9.0) as u32, (y + h / 2.0) as u32);
    assert_eq!(middle, [0x5c, 0xd6, 0xff]);
}

#[test]
fn a_value_that_was_not_looked_up_is_never_the_sample() {
    let widget = read(TIDE).unwrap();
    let missing = BTreeSet::from(["high".to_string()]);
    let drawn = draw(&widget, &shown(&widget.start, &missing)).unwrap();
    assert_eq!(drawn.words, "High tide, …");
    assert!(matches!(&drawn.spots[0], Spot::Key { opens: true, .. }));
}

#[test]
fn a_running_clock_can_be_left_to_the_phone() {
    let widget = read(
        r#"{"size": "medium", "body": [{"part": "countdown", "to": "2026-12-28T21:30", "show": "clock"}]}"#,
    )
    .unwrap();
    let (values, missing) = (Map::new(), BTreeSet::new());
    let mut look = shown(&values, &missing);
    look.width = 364.0;
    let drawn_here = draw(&widget, &look).unwrap();
    assert_eq!(drawn_here.words, "1:15");
    assert!(drawn_here.spots.is_empty() && !drawn_here.changes_daily);
    look.own_clocks = true;
    let spots = draw(&widget, &look).unwrap().spots;
    let [Spot::Clock { to, size, .. }] = spots.as_slice() else {
        panic!("{spots:?}");
    };
    assert_eq!((to.as_str(), *size), ("2026-12-28T21:30:00", 46.0));
}

#[test]
fn days_are_counted_by_the_calendar() {
    let days = |to: &str| {
        let widget = read(&format!(
            r#"{{"body": [{{"part": "countdown", "to": "{to}", "show": "days"}}]}}"#
        ))
        .unwrap();
        let (values, missing) = (Map::new(), BTreeSet::new());
        let drawn = draw(&widget, &shown(&values, &missing)).unwrap();
        assert!(drawn.changes_daily);
        drawn.words
    };
    assert_eq!(days("2027-01-01"), "4 days");
    assert_eq!(days("2026-12-29T00:00"), "1 day");
    assert_eq!(days("2026-12-28T23:00:00Z"), "Today");
    assert_eq!(days("2026-12-01"), "0 days");
}

/// Without this a phone shows the count of yesterday until it asks again.
#[test]
fn a_count_that_starts_over_is_drawn_again_at_midnight() {
    for (resets, again) in [("never", false), ("day", true), ("week", true)] {
        let widget = read(&format!(
            r#"{{"values": {{"done": 0}}, "resets": "{resets}", "body": [{{"part": "text", "text": "{{done}} pushups"}}, {{"part": "button", "text": "+5", "do": {{"add": "done", "by": 5}}}}]}}"#
        ))
        .unwrap();
        let (values, missing) = (Map::new(), BTreeSet::new());
        let drawn = draw(&widget, &shown(&values, &missing)).unwrap();
        assert_eq!(drawn.changes_daily, again, "{resets}");
    }
}

/// Long words and many parts get smaller and end with `…`, and nothing runs off the widget.
#[test]
fn everything_stays_on_the_widget() {
    let long = "Supercalifragilisticexpialidocious and a whole lot more words than fit";
    let part = format!(r#"{{"part": "text", "text": "{long}", "size": "huge", "lines": 3}}"#);
    let widget = read(&format!(
        r##"{{"look": {{"paper": "#000000", "ink": "#ffffff"}}, "body": [{part}, {part}, {{"part": "row", "items": [{part}, {{"part": "ring", "value": 1, "of": 2, "text": "1,000,000"}}]}}]}}"##
    ))
    .unwrap();
    let (values, missing) = (Map::new(), BTreeSet::new());
    let drawn = draw(&widget, &shown(&values, &missing)).unwrap();
    for y in 0..170 {
        assert_eq!(color_at(&drawn.png, 169, y), [0, 0, 0], "row {y}");
    }
}

#[test]
fn letters_of_other_scripts_do_not_break_it() {
    let widget =
        read(r#"{"body": [{"part": "text", "text": "潮の満ち引き 🌊 مد", "size": "title"}]}"#)
            .unwrap();
    let (values, missing) = (Map::new(), BTreeSet::new());
    assert!(draw(&widget, &shown(&values, &missing)).is_some());
}

#[test]
fn fonts_and_icons_are_there() {
    for font in [
        Font::Chakra,
        Font::Fraunces,
        Font::Karla,
        Font::Lora,
        Font::Nunito,
        Font::Atkinson,
    ] {
        let plain = text::measure(text::face(font, false), "Tide at 6:42");
        let strong = text::measure(text::face(font, true), "Tide at 6:42");
        assert!(plain.width > 2.0 && plain.width < 9.0, "{font:?} {plain:?}");
        // Without the font, both would be the same fallback.
        assert_ne!(plain.width, strong.width, "{font:?}");
    }
    for name in [
        "droplet",
        "water",
        "Dumbbell",
        "water-droplet",
        "calendar_days",
    ] {
        assert!(icons::shapes(&name.to_lowercase()).is_some(), "{name}");
    }
    assert!(icons::shapes("no-such-thing").is_none());
}

#[test]
fn the_guide_is_a_skill() {
    let (name, description, body) = crate::memory::parse_skill_frontmatter(GUIDE, "x");
    assert_eq!(name, "phone-widget");
    assert!(description.contains("phone"));
    assert!(body.starts_with("# Making a widget"));
}

/// Not a check: draws every answer in a folder, to look at.
/// `WIDGETS_IN=<folder> WIDGETS_OUT=<folder> cargo test -p modesty-core draw_a_folder -- --ignored`
#[test]
#[ignore = "draws pictures to look at"]
fn draw_a_folder() {
    let (from, to) = (std::env::var("WIDGETS_IN"), std::env::var("WIDGETS_OUT"));
    let (Ok(from), Ok(to)) = (from, to) else {
        return;
    };
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().replace(".txt", "");
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let started = std::time::Instant::now();
        let Some(at) = text.lines().position(|l| l.trim() == "```widget") else {
            println!("{name}: no widget: {}", text.lines().next().unwrap_or(""));
            continue;
        };
        let lines: Vec<&str> = text.split('\n').collect();
        let widget = match read(&block_at(&lines, at).0) {
            Ok(widget) => widget,
            Err(e) => {
                println!("{name}: {e}");
                continue;
            }
        };
        let (w, h) = widget.size.points();
        let drawn = draw(
            &widget,
            &Look {
                width: w,
                height: h,
                scale: 2.0,
                values: &widget.start,
                missing: &BTreeSet::new(),
                now: moment("2026-12-28T20:15").unwrap(),
                own_clocks: false,
                see_through: false,
            },
        )
        .unwrap();
        println!(
            "{name}: {:?} {} KB in {:?}, says {:?}, {} spots",
            widget.size,
            drawn.png.len() / 1024,
            started.elapsed(),
            drawn.words,
            drawn.spots.len()
        );
        std::fs::write(format!("{to}/{name}.png"), drawn.png).unwrap();
    }
}

/// A phone gives a widget more or less room than usual: he gets smaller and is never cut off.
#[test]
fn the_mouse_fits_every_phone() {
    let clock = moment("2026-12-29T14:20").unwrap();
    for (size, width, height) in [
        (Size::Small, 141.0, 141.0),
        (Size::Small, 130.0, 210.0),
        (Size::Medium, 292.0, 141.0),
        (Size::Medium, 280.0, 200.0),
        (Size::Medium, 420.0, 150.0),
        (Size::Large, 292.0, 311.0),
        (Size::Large, 364.0, 382.0),
        (Size::Large, 300.0, 520.0),
    ] {
        let (widget, _) = mouse::at(size, &Default::default(), clock).unwrap();
        let none = BTreeSet::new();
        let look = Look {
            width,
            height,
            scale: 2.0,
            now: clock,
            ..shown(&widget.start, &none)
        };
        let drawn = draw(&widget, &look).unwrap();
        let mut reader = png::Decoder::new(drawn.png.as_slice()).read_info().unwrap();
        let mut dots = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut dots).unwrap();
        let wide = drawn.width as usize;
        let bright = |x: usize, y: usize| dots[(y * wide + x) * 3] > 120;
        let high = drawn.height as usize;
        let him = (0..high).any(|y| (wide / 2..wide).any(|x| bright(x, y)));
        let edge = (0..high).any(|y| bright(wide - 4, y)) || (0..wide).any(|x| bright(x, 4));
        assert!(him && !edge, "{width} x {height}");
    }
}

/// Without paper only he is left: whole, with nothing at the edge that shows where the widget ends.
#[test]
fn the_mouse_stands_on_the_wallpaper() {
    let clock = moment("2026-12-30T14:20").unwrap();
    let helpers = |helpers| crate::runtime::glance::Glance {
        helpers,
        ..Default::default()
    };
    for (size, n, width, height) in [
        (Size::Small, 0, 170.0, 170.0),
        (Size::Small, 0, 141.0, 141.0),
        (Size::Small, 4, 170.0, 170.0),
        (Size::Small, 0, 170.0, 220.0),
        (Size::Large, 0, 364.0, 382.0),
        (Size::Large, 4, 364.0, 382.0),
        (Size::Large, 0, 292.0, 311.0),
    ] {
        let (widget, _) = mouse::at(size, &helpers(n), clock).unwrap();
        let none = BTreeSet::new();
        let look = Look {
            width,
            height,
            scale: 3.0,
            now: clock,
            see_through: true,
            ..shown(&widget.start, &none)
        };
        let drawn = draw(&widget, &look).unwrap();
        assert_eq!(drawn.paper, "clear");
        assert!(!drawn.words.is_empty() && drawn.spots.is_empty());
        let mut reader = png::Decoder::new(drawn.png.as_slice()).read_info().unwrap();
        let mut dots = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut dots).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        let (wide, high) = (info.width as usize, info.height as usize);
        let at = |x: usize, y: usize| dots[(y * wide + x) * 4 + 3];
        let edge = (0..wide)
            .flat_map(|x| [(x, 0), (x, high - 1)])
            .chain((0..high).flat_map(|y| [(0, y), (wide - 1, y)]));
        assert!(
            edge.into_iter().all(|(x, y)| at(x, y) == 0),
            "{width} x {height}: something is cut off"
        );
        let solid = (0..high)
            .flat_map(|y| (0..wide).map(move |x| (x, y)))
            .filter(|&(x, y)| at(x, y) > 240)
            .count();
        assert!(
            solid * 100 > wide * high * 12,
            "{width} x {height}: he is too small"
        );
        if let Ok(to) = std::env::var("MOUSE_PICTURES") {
            std::fs::write(format!("{to}/alone-{n}-{width}x{height}.png"), &drawn.png).unwrap();
        }
    }
    // Words need their paper: the wide one keeps it.
    let (widget, _) = mouse::at(Size::Medium, &helpers(0), clock).unwrap();
    let none = BTreeSet::new();
    let look = Look {
        width: 364.0,
        see_through: true,
        ..shown(&widget.start, &none)
    };
    assert_ne!(draw(&widget, &look).unwrap().paper, "clear");
}

/// Every state of the ready-made mouse. With `MOUSE_PICTURES` set to a folder the pictures land there.
#[test]
fn the_mouse_does_what_modesty_does() {
    use crate::runtime::glance::{Glance, GlanceAsk, GlanceWork};
    let work = |what: &str| GlanceWork {
        session_id: "chat".into(),
        chat: "Taxes".into(),
        what: what.into(),
        started_ms: 0,
    };
    let ask = GlanceAsk {
        id: "1".into(),
        session_id: "other".into(),
        what: "Send the letter to the printer {now}".into(),
        quick: false,
    };
    let long = "Compare the three quotes for the new roof and write down which one is the best";
    let quiet = Glance::default;
    let cases = [
        ("rest", quiet(), "2026-12-29T14:20", "All quiet", None),
        ("sleep", quiet(), "2026-12-29T03:20", "All quiet", None),
        (
            "work",
            Glance {
                working: vec![work(long)],
                ..quiet()
            },
            "2026-12-29T14:20",
            "At work, 2:20 PM",
            Some("chat"),
        ),
        (
            "helpers",
            Glance {
                working: vec![work(long)],
                helpers: 3,
                ..quiet()
            },
            "2026-12-29T03:20",
            "3 helpers, 3:20 AM",
            Some("chat"),
        ),
        (
            "ask",
            Glance {
                working: vec![work(long)],
                helpers: 1,
                waiting: vec![ask],
                piece: None,
            },
            "2026-12-29T14:20",
            "Needs you, 2:20 PM, Send the letter to the printer {now}",
            Some("other"),
        ),
    ];
    let mut seen = BTreeSet::new();
    for (name, glance, clock, words, chat) in cases {
        for size in [Size::Small, Size::Medium, Size::Large] {
            let clock = moment(clock).unwrap();
            let (widget, opens) = mouse::at(size, &glance, clock).unwrap();
            assert_eq!((widget.size, opens.as_deref()), (size, chat), "{name}");
            let (width, height) = size.points();
            let none = BTreeSet::new();
            let look = Look {
                width,
                height,
                scale: 3.0,
                now: clock,
                ..shown(&widget.start, &none)
            };
            let drawn = draw(&widget, &look).unwrap();
            if size == Size::Small {
                assert!(drawn.words.starts_with(words), "{name}: {}", drawn.words);
            }
            assert!(!drawn.changes_daily && drawn.spots.is_empty());
            // His ear is somewhere on it.
            let mut reader = png::Decoder::new(drawn.png.as_slice()).read_info().unwrap();
            let mut dots = vec![0; reader.output_buffer_size()];
            reader.next_frame(&mut dots).unwrap();
            let ear = dots
                .as_chunks::<3>()
                .0
                .iter()
                .any(|[r, g, b]| *r > 170 && *g < 110 && *b < 70);
            assert!(ear, "{name} {size:?} shows no mouse");
            if let Ok(to) = std::env::var("MOUSE_PICTURES") {
                std::fs::write(format!("{to}/{name}-{size:?}.png"), &drawn.png).unwrap();
            }
            assert!(seen.insert(drawn.png), "{name} looks like another state");
        }
    }
}
