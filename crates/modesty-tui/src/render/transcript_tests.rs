//! The transcript kept between frames must look exactly like one built from
//! scratch, whatever happened in between.
use super::conversation::render_conversation_at;
use super::transcript::{FrameTime, Transcript};
use crate::artifacts::inline::LineHitAction;
use crate::artifacts::term_gfx::{CellMetrics, GraphicsProtocol};
use crate::artifacts::{AttachedFileRef, DecodedImage, PixelStatus};
use crate::selection::{selected_text, SelPos, Selection};
use crate::{AppState, Message, Role};
use modesty_core::StreamEvent;
use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};
use std::path::PathBuf;
use std::time::Duration;

/// Small deterministic generator, so a failing seed can be run again.
pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n.max(1)
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

/// Text that exercises every kind of transcript line, often cut mid-block so
/// that fences, tables and documents are still open.
const PIECES: &[&str] = &[
    "The quick brown fox jumps over the lazy dog and keeps going until the row is full. ",
    "\n\n## A heading with `code` in it\n\n",
    "\n- first item that is long enough to wrap in a narrow pane\n- [x] done\n- [ ] open\n1. one\n",
    "\n```rust\nfn main() { println!(\"hi\"); }\n",
    "\n```\n",
    "\n| a | b |\n|---|---|\n| 1 | two words |\n",
    "\n```mermaid\nflowchart TD\nA[Start] --> B[Done]\n```\n",
    "\n```svg\n<svg width=\"10\" height=\"10\"><rect width=\"10\" height=\"10\"/></svg>\n```\n",
    "\n```mermaid\nflowchart TD\nA --> B\n",
    "\n<svg><title>open",
    "</title></svg>\n",
    "\n$$x^2$$\n$$\n\\frac{a}{b}\n",
    "\n@doc title=\"T\"\n@section title=\"S\"\nbody\n@end\n",
    "see https://example.com/a/very/long/link/that/may/wrap?x=1 and more\n",
    "> quoted **bold** ~~gone~~\n---\n",
    "漢字かな交じり文 👩‍👩‍👧 e\u{301}clair\t",
    "averylongwordwithoutanyspacethatmustbreakinsidetherowbecauseitdoesnotfit",
    "\r\n\r\n",
    "   ",
    "word ",
];

pub(super) struct World {
    pub(super) rng: Rng,
    pub(super) state: AppState,
    time: FrameTime,
    size: (u16, u16),
    /// Files a message may show. They come, change and go.
    files: Vec<PathBuf>,
    _dir: tempfile::TempDir,
}

/// Everything a frame of the conversation pane leaves behind.
#[derive(PartialEq, Debug)]
pub(super) struct Shot {
    pub(super) cells: Buffer,
    pub(super) hits: String,
    pub(super) overlays: String,
    pub(super) numbers: [usize; 6],
    pub(super) match_rows: Vec<usize>,
    pub(super) copied: Option<String>,
}

type Paint = fn(&mut ratatui::Frame, ratatui::layout::Rect, &mut AppState, FrameTime);

impl World {
    pub(super) fn new(seed: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let files = ["a.svg", "b.md", "c.html", "d.png", "e.txt"]
            .map(|n| dir.path().join(n))
            .to_vec();
        let mut rng = Rng::new(seed);
        let mut state = AppState {
            theme: rng.pick(crate::palette_search::ALL_TUI_THEMES),
            smooth_reveal: rng.one_in(2),
            motion_enabled: !rng.one_in(3),
            ..Default::default()
        };
        // Without lines to keep, some, or room for all of them.
        state.transcript.max_kept_bytes = rng.pick(&[None, Some(0), Some(20_000)]);
        Self {
            size: (20 + rng.below(100) as u16, 4 + rng.below(36) as u16),
            rng,
            state,
            time: FrameTime::current(),
            files,
            _dir: dir,
        }
    }

    pub(super) fn shoot(&mut self, paint: Paint) -> Shot {
        let s = &mut self.state;
        s.frame_hits.clear();
        s.frame_links.clear();
        s.frame_overlays.clear();
        let mut term = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
        let time = self.time;
        term.draw(|f| paint(f, f.area(), s, time)).unwrap();
        Shot {
            cells: term.backend().buffer().clone(),
            hits: format!("{:?} {:?}", s.frame_hits, s.scrollbar_area),
            overlays: format!("{:?} {:?}", s.frame_overlays, s.frame_links),
            numbers: [
                s.scroll,
                s.max_scroll,
                s.scroll_target.unwrap_or(usize::MAX),
                s.ease.unread,
                s.transcript_header_rows,
                s.search.current_match,
            ],
            match_rows: s.search.match_rows.clone(),
            copied: selected_text(s),
        }
    }

    /// Paint with the kept transcript, then again with `fresh` from the same
    /// starting point, and compare.
    pub(super) fn check(&mut self, fresh: Paint, note: &str) {
        let s = &self.state;
        let view = (s.scroll, s.max_scroll, s.scroll_target, s.scroll_pos);
        let ease = (s.ease.changed, s.ease.unread, s.show_last_note_from_top);
        let (selection, area) = (s.selection, s.transcript_area);
        let matched = s.search.current_match;
        let kept = self.shoot(render_conversation_at);
        let s = &mut self.state;
        let after = (s.scroll, s.scroll_target, s.scroll_pos, s.selection);
        (s.scroll, s.max_scroll, s.scroll_target, s.scroll_pos) = view;
        (s.ease.changed, s.ease.unread, s.show_last_note_from_top) = ease;
        (s.selection, s.transcript_area) = (selection, area);
        s.search.current_match = matched;
        let transcript = std::mem::take(&mut s.transcript);
        let scratch = self.shoot(fresh);
        self.state.transcript = transcript;
        if kept != scratch {
            for y in 0..self.size.1 {
                let row = |b: &Buffer| -> String {
                    (0..self.size.0).map(|x| b[(x, y)].symbol()).collect()
                };
                if (0..self.size.0).any(|x| kept.cells[(x, y)] != scratch.cells[(x, y)]) {
                    println!("row {y} kept  {}", row(&kept.cells));
                    println!("row {y} fresh {}", row(&scratch.cells));
                }
            }
            println!("kept  {:?} {:?}", kept.numbers, kept.match_rows);
            println!("fresh {:?} {:?}", scratch.numbers, scratch.match_rows);
            assert_eq!(kept.hits, scratch.hits, "{note}: clicks");
            assert_eq!(kept.overlays, scratch.overlays, "{note}: overlays");
            assert_eq!(kept.copied, scratch.copied, "{note}: copied text");
            panic!("{note}: the kept transcript differs from a new one");
        }
        let s = &self.state;
        assert_eq!(
            after,
            (s.scroll, s.scroll_target, s.scroll_pos, s.selection),
            "{note}: view"
        );
    }

    fn text(&mut self) -> String {
        let n = 1 + self.rng.below(6);
        (0..n).map(|_| self.rng.pick(PIECES)).collect()
    }

    /// Messages stamp themselves with the real time; move it to test time.
    fn retime(&mut self) {
        let now = self.time.now;
        if let Some(m) = self.state.messages.last_mut() {
            m.created_at = m.created_at.map(|_| now);
            m.last_delta_at = m.last_delta_at.map(|_| now);
        }
    }

    fn event(&mut self, event: StreamEvent) {
        self.state.apply_event(&event);
        self.retime();
    }

    fn write_file(&mut self) {
        let path = self.rng.pick(&self.files);
        // Longer than a tick of the file clock, which test time runs ahead of.
        std::thread::sleep(Duration::from_millis(10));
        if self.rng.one_in(4) {
            // It may not be there yet.
            let _ = std::fs::remove_file(&path);
            return;
        }
        // Same length every time, so only the file times tell them apart.
        let word = self.rng.pick(&["aaaa", "bbbb", "cccc"]);
        let body = match path.extension().and_then(|e| e.to_str()) {
            Some("svg") => format!("<svg><title>{word}</title><rect/></svg>"),
            Some("html") => format!("<html><title>{word}</title><p>{word}</p></html>"),
            _ => format!("# {word}\n\n- {word}\n"),
        };
        std::fs::write(&path, body).unwrap();
    }

    fn session(&mut self, messages: usize) {
        self.state.messages.clear();
        self.state.scroll = 0;
        self.state.turn_active = false;
        for i in 0..messages {
            let text = self.text();
            let n = text.chars().count();
            let user = i % 3 == 0;
            let thinking = self.rng.one_in(3).then(|| "a private thought".to_string());
            let attached_files = if self.rng.one_in(6) {
                vec![self.attachment()]
            } else {
                Vec::new()
            };
            self.state.messages.push(Message {
                role: Some(if user { Role::User } else { Role::Assistant }),
                text,
                char_count: n,
                revealed_chars: n,
                revealed_pos: n as f32,
                thinking,
                attached_files,
                ..Default::default()
            });
        }
        self.state.enforce_message_cap();
    }

    fn attachment(&mut self) -> AttachedFileRef {
        AttachedFileRef {
            path: self.rng.pick(&self.files),
            label: self.rng.pick(&["", "label"]).to_string(),
            name: "file".into(),
            size: 1,
        }
    }

    /// Do one thing that a user, a model or the machine can do.
    pub(super) fn step(&mut self) -> String {
        let what = self.rng.below(46);
        let call = |rng: &mut Rng| format!("call-{}", rng.below(4));
        match what {
            0..=5 => {
                self.state.turn_active = true;
                let text = self.text();
                self.event(StreamEvent::ContentDelta { text });
            }
            6 => {
                let text = self.text();
                self.event(StreamEvent::ReasoningDelta { text });
            }
            7 => {
                let text = self.text();
                self.state.push_user(text);
                self.retime();
            }
            8 => {
                let lines = 1 + self.rng.below(40);
                self.state.push_system("a note\n".repeat(lines));
                self.state.show_last_note_from_top = self.rng.one_in(2);
            }
            9 | 10 => {
                let (call_id, elapsed_ms) = (call(&mut self.rng), self.rng.below(9000) as u64);
                self.event(StreamEvent::ToolCallHeartbeat {
                    call_id,
                    tool: self.state.active_model.clone(),
                    detail: Some("cargo test".into()),
                    elapsed_ms,
                    output_tail: String::new(),
                });
            }
            11 | 12 => {
                let file = self.rng.pick(&self.files).to_string_lossy().to_string();
                let tool = self.rng.pick(&["write_file", "terminal", "read"]).into();
                let output = self.text();
                let ok = !self.rng.one_in(4);
                let call_id = Some(call(&mut self.rng));
                self.event(StreamEvent::ToolExecuted {
                    tool,
                    call_id,
                    detail: Some(file),
                    outcome: modesty_effects::EffectOutcome {
                        ok,
                        status: "status".into(),
                        output,
                        audit_id: "aud".into(),
                    },
                });
            }
            13 => {
                let id = call(&mut self.rng);
                self.event(StreamEvent::SubagentStart {
                    id,
                    role: "worker".into(),
                    persona: "p".into(),
                    prompt_preview: "look around".into(),
                });
            }
            14 => {
                let (id, step) = (call(&mut self.rng), self.rng.below(9));
                self.event(StreamEvent::SubagentProgress {
                    id,
                    role: "worker".into(),
                    status: "running".into(),
                    step,
                    max_steps: 9,
                    tir_hops: 0,
                    tool_calls: step,
                    elapsed_ms: 10,
                    activity: "reading".into(),
                    kind: None,
                });
            }
            15 => {
                let id = call(&mut self.rng);
                self.event(StreamEvent::SubagentDone {
                    id,
                    role: "worker".into(),
                    status: "ok".into(),
                    elapsed_ms: 10,
                    tir_hops: 1,
                    summary: "found it".into(),
                });
            }
            16 => {
                let batch_id = self.rng.one_in(2).then(|| "b1".to_string());
                self.event(StreamEvent::TirHop {
                    tool: "grep".into(),
                    summary: "s".into(),
                    output_preview: "o".into(),
                    latency_ms: 1.5,
                    ok: true,
                    batch_id,
                    batch_index: None,
                    call_id: None,
                    execution_mode: None,
                    batch_wall_ms: None,
                });
            }
            17 => {
                let path = self.rng.pick(&self.files).to_string_lossy().to_string();
                self.event(StreamEvent::FileAttached {
                    path,
                    label: None,
                    name: "file".into(),
                    size: 1,
                });
            }
            18 => self.event(StreamEvent::Done {
                trace: Default::default(),
            }),
            19 => self.event(StreamEvent::Error {
                message: "it broke".into(),
            }),
            20 | 21 | 44 | 45 => {
                // Click whatever is on screen: turns, tool rows, artifacts.
                let actions: Vec<_> = self.state.frame_hits.clone();
                if !actions.is_empty() {
                    let (rect, _) = self.rng.pick(&actions);
                    for kind in [
                        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                        crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
                    ] {
                        let on_link = actions
                            .iter()
                            .any(|(r, a)| *r == rect && matches!(a, LineHitAction::OpenUrl(_)));
                        // A link click writes to the clipboard of the machine.
                        if !on_link {
                            crate::handle_mouse(
                                &mut self.state,
                                crossterm::event::MouseEvent {
                                    kind,
                                    column: rect.x,
                                    row: rect.y,
                                    modifiers: crossterm::event::KeyModifiers::NONE,
                                },
                            );
                        }
                    }
                }
            }
            22 => self.state.thinking_visible ^= true,
            23 => self.state.dark.expanded ^= true,
            24 => self.state.motion_enabled ^= true,
            25 => self.state.theme = self.rng.pick(crate::palette_search::ALL_TUI_THEMES),
            26 => self.state.no_color ^= true,
            27 => {
                self.state.gfx_protocol = self.rng.pick(&[
                    GraphicsProtocol::HalfBlock,
                    GraphicsProtocol::Kitty,
                    GraphicsProtocol::Sixel,
                ]);
            }
            43 => {
                self.state.cell_metrics = CellMetrics {
                    cell_w: 6 + self.rng.below(6) as u16,
                    cell_h: 12 + self.rng.below(12) as u16,
                };
            }
            28 | 29 => {
                let up = self.rng.below(self.state.max_scroll + 2);
                self.state.scroll_to_smooth(up);
            }
            30 => {
                self.size = (
                    12 + self.rng.below(120) as u16,
                    2 + self.rng.below(40) as u16,
                );
            }
            31 | 32 => {
                // An image is queued, arrives or fails.
                let ids: Vec<String> = self
                    .state
                    .frame_hits
                    .iter()
                    .filter_map(|(_, a)| match a {
                        LineHitAction::ToggleArtifactMode(id, _) => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                if !ids.is_empty() {
                    let id = self.rng.pick(&ids);
                    let side = 2 + self.rng.below(30) as u32;
                    let shade = self.rng.below(255) as u8;
                    let status = match self.rng.below(4) {
                        0 => PixelStatus::Loading,
                        1 => PixelStatus::Failed("no".into()),
                        _ => PixelStatus::Ready(DecodedImage {
                            width: side,
                            height: side,
                            rgba: vec![shade; (side * side * 4) as usize],
                            backend_label: "test".into(),
                        }),
                    };
                    self.state.insert_inline_pixel_status(id, status);
                }
            }
            33 => {
                if self.state.search.active && self.rng.one_in(2) {
                    self.state.search.close();
                } else {
                    let query = self
                        .rng
                        .pick(&["the", "a", "  ", "", "漢", "code", "nothing"]);
                    self.state.search.open(Some(query));
                    self.state.search.current_match = self.rng.below(8);
                }
            }
            34 => {
                let rows = self.state.max_scroll + self.size.1 as usize;
                let mut pos = || SelPos {
                    row: self.rng.below(rows + 3),
                    col: self.rng.below(60),
                };
                let (anchor, ext) = (pos(), pos());
                self.state.selection = (!self.rng.one_in(4)).then_some(Selection { anchor, ext });
            }
            35 | 36 => self.write_file(),
            37 => {
                // Another session, a cleared one, or one at the message limit.
                let n = self
                    .rng
                    .pick(&[0, 1, 6, 30, crate::state::MAX_MESSAGES + 3]);
                self.session(n);
            }
            38 => {
                // An edit of any message, such as a scrub.
                let n = self.state.messages.len();
                if n > 0 {
                    let i = self.rng.below(n);
                    let text = self.text();
                    let m = &mut self.state.messages[i];
                    m.char_count = text.chars().count();
                    m.text = text;
                    if self.rng.one_in(2) {
                        m.footer = Some("1.0s".into());
                    }
                }
            }
            42 => self.state.smooth_reveal ^= true,
            _ => self.state.turn_active ^= true,
        }
        let passed = Duration::from_millis(self.rng.pick(&[0, 16, 200, 500, 3000]));
        self.time.now += passed;
        self.time.wall += passed;
        self.state.advance_animation();
        self.retime();
        format!("event {what}")
    }
}

fn from_scratch(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    state: &mut AppState,
    time: FrameTime,
) {
    state.transcript = Transcript::default();
    render_conversation_at(f, area, state, time);
}

#[test]
fn kept_transcript_always_equals_a_new_one() {
    let seeds = std::env::var("TRANSCRIPT_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(12);
    for seed in 0..seeds {
        let mut world = World::new(seed);
        let n = world.rng.below(12);
        world.session(n);
        for i in 0..120 {
            let what = world.step();
            world.check(from_scratch, &format!("seed {seed} step {i} {what}"));
        }
    }
}

fn settled(turns: usize) -> World {
    let mut world = World::new(7);
    world.state.transcript.max_kept_bytes = None;
    world.state.motion_enabled = false;
    world.size = (80, 24);
    for i in 0..turns {
        world.state.push_user(format!("question {i}"));
        world.event(StreamEvent::ContentDelta {
            text: format!("answer {i}\n\n{}", PIECES[0].repeat(4)),
        });
        world.event(StreamEvent::Done {
            trace: Default::default(),
        });
    }
    world.shoot(render_conversation_at);
    world
}

#[test]
fn a_frame_builds_only_the_turn_that_changed() {
    let mut world = settled(20);
    let before = world.state.transcript.line_addresses();
    assert_eq!(before.len(), 40);

    // Typing and scrolling build nothing.
    world.state.insert_char('x');
    world.state.scroll = 30;
    world.shoot(render_conversation_at);
    assert_eq!(world.state.transcript.line_addresses(), before);

    // A new turn leaves all but the message that was newest alone.
    world.state.push_user("next");
    world.event(StreamEvent::ContentDelta { text: "so".into() });
    world.shoot(render_conversation_at);
    let mid = world.state.transcript.line_addresses();
    let stream = world.state.is_streaming();
    world.event(StreamEvent::ContentDelta {
        text: " far".into(),
    });
    assert_eq!(world.state.is_streaming(), stream);
    world.shoot(render_conversation_at);
    let after = world.state.transcript.line_addresses();
    assert_eq!(after.len(), 42);
    assert_eq!(after[..41], mid[..41]);
}

#[test]
fn kept_lines_stay_within_the_limit() {
    let mut world = settled(60);
    let all = world.state.transcript.kept_bytes();
    let limit = all / 4;
    world.state.transcript.max_kept_bytes = Some(limit);
    world.shoot(render_conversation_at);
    let kept = world.state.transcript.kept_bytes();
    // The viewport itself is always kept: 24 rows of this text.
    assert!(kept <= limit + 24 * 1024, "{kept} of {all}, limit {limit}");
    assert!(kept > 0);
    // Old rows are still there when the reader scrolls to them.
    world.state.scroll = world.state.max_scroll;
    let shot = world.shoot(render_conversation_at);
    let text: String = shot.cells.content().iter().map(|c| c.symbol()).collect();
    assert!(text.contains("question 0"));
}

#[test]
fn an_attached_file_that_changes_is_read_again() {
    let mut world = settled(1);
    let path = world.files[1].clone();
    std::fs::write(&path, "first text\n").unwrap();
    let name = path.to_string_lossy().to_string();
    world.event(StreamEvent::FileAttached {
        path: name,
        label: None,
        name: "b.md".into(),
        size: 11,
    });
    let shows = |world: &mut World, text: &str| {
        let shot = world.shoot(render_conversation_at);
        let all: String = shot.cells.content().iter().map(|c| c.symbol()).collect();
        all.contains(text)
    };
    // Long after the write the file is no longer read in every frame.
    world.time.wall += Duration::from_secs(60);
    assert!(shows(&mut world, "first text"));
    let kept = world.state.transcript.line_addresses();
    assert!(shows(&mut world, "first text"));
    assert_eq!(world.state.transcript.line_addresses(), kept);
    // Same length, and an old modification time put back afterwards.
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, "other text\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    if cfg!(unix) {
        assert!(shows(&mut world, "other text"));
    }
    std::fs::remove_file(&path).unwrap();
    assert!(!shows(&mut world, "text"));
}

/// One message of each kind, all of it on screen and nothing moving.
fn one_of_everything() -> World {
    let mut world = settled(1);
    world.size = (100, 90);
    let effect = |running: bool| crate::state::EffectEntry {
        tool: "terminal".into(),
        call_id: None,
        detail: Some("cargo test".into()),
        running,
        status: "running".into(),
        ok: true,
        output: "tool output".into(),
    };
    let s = &mut world.state;
    s.push_user("draw");
    s.messages.push(Message {
        role: Some(Role::Assistant),
        thinking: Some("a private thought".into()),
        text: "```svg\n<svg><title>T</title><rect/></svg>\n```".into(),
        effects: vec![effect(false), effect(true)],
        footer: Some("1.0s".into()),
        ..Default::default()
    });
    s.push_user("and");
    s.messages.push(Message {
        role: Some(Role::Assistant),
        text: "```mermaid\nflowchart TD\nA --> B".into(),
        ..Default::default()
    });
    world.shoot(render_conversation_at);
    world
}

fn picture(side: u32) -> PixelStatus {
    PixelStatus::Ready(DecodedImage {
        width: side,
        height: side,
        rgba: vec![200; (side * side * 4) as usize],
        backend_label: "test".into(),
    })
}

#[test]
fn every_setting_and_fold_reaches_the_kept_lines() {
    // `smooth_reveal` is missing: on its own it only matters while a reply is
    // still being revealed, and those lines are new in every frame anyway.
    type Change = fn(&mut World, String);
    let changes: &[(&str, Change)] = &[
        ("theme", |w, _| w.state.theme = crate::TuiTheme::Matcha),
        ("no color", |w, _| w.state.no_color = true),
        ("width", |w, _| w.size.0 = 60),
        ("motion", |w, _| w.state.motion_enabled = true),
        ("thinking", |w, _| w.state.thinking_visible = true),
        ("activity", |w, _| w.state.dark.expanded = true),
        ("search", |w, _| w.state.search.open(Some("zzz"))),
        ("a turn is running", |w, _| w.state.turn_active = true),
        ("turn fold", |w, _| {
            w.state.expanded_turns.insert(3);
        }),
        ("tool fold", |w, _| {
            w.state.expanded_effects.insert((3, 0));
        }),
        ("artifact view", |w, id| {
            let source = crate::artifacts::ArtifactViewMode::Source;
            w.state.inline_mode_overrides.insert(id, source);
        }),
        ("image", |w, id| {
            w.state.insert_inline_pixel_status(id, picture(20))
        }),
        ("graphics protocol", |w, id| {
            w.state.insert_inline_pixel_status(id, picture(20));
            w.shoot(render_conversation_at);
            w.state.gfx_protocol = GraphicsProtocol::Kitty;
        }),
        ("cell size", |w, id| {
            w.state.insert_inline_pixel_status(id, picture(300));
            w.state.gfx_protocol = GraphicsProtocol::Kitty;
            w.shoot(render_conversation_at);
            w.state.cell_metrics = CellMetrics {
                cell_w: 20,
                cell_h: 20,
            };
        }),
    ];
    for (name, change) in changes {
        let mut world = one_of_everything();
        let id = world.state.frame_hits.iter().find_map(|(_, a)| match a {
            LineHitAction::ToggleArtifactMode(id, _) => Some(id.clone()),
            _ => None,
        });
        let before = world.shoot(render_conversation_at);
        change(&mut world, id.unwrap());
        world.check(from_scratch, name);
        assert_ne!(world.shoot(render_conversation_at), before, "{name}");
    }
}
