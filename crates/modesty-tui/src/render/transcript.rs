//! Finished transcript lines, kept between frames.
//!
//! The transcript is a list of blocks: one per turn, note or user message. A
//! block is built and wrapped once and used again while everything it was built
//! from is unchanged. There is one rule for that, and it needs no upkeep:
//!
//! * The line builder sees only `Sources`, never `AppState`.
//! * What it reads there is part of the block's key (`Look` and the message
//!   stamps), or is written down as it is read: files with their stamp, and the
//!   clock, which makes the block good for a single frame.
//!
//! Painting, search, links, clicks and copying all read rows from here.

use crate::artifacts::inline::{InlineImageSlot, LineHitTag};
use crate::artifacts::{ArtifactItem, ArtifactViewMode, PixelStatus};
use crate::markdown::ConversationBuild;
use crate::state::{Message, Role};
use crate::tracked::Messages;
use crate::{AppState, Palette, TuiTheme, SPINNER_FRAMES};
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Upper bound on the memory held by lines outside the viewport. Blocks past it
/// keep their row counts and build their lines again when they are needed.
const MAX_KEPT_BYTES: usize = 32 * 1024 * 1024;

/// A file written this recently can change again without its times moving, so
/// what was read from it is not kept. Two seconds is the coarsest file clock in
/// common use.
const FILE_SETTLE: Duration = Duration::from_secs(2);

/// The time a frame is drawn at.
#[derive(Clone, Copy)]
pub(crate) struct FrameTime {
    pub(crate) now: Instant,
    pub(crate) wall: SystemTime,
}

impl FrameTime {
    pub(crate) fn current() -> Self {
        Self {
            now: Instant::now(),
            wall: SystemTime::now(),
        }
    }
}

/// Settings and folds that shape every block. A change to any of them builds
/// the whole transcript again, once.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Look {
    pub(crate) theme: TuiTheme,
    pub(crate) no_color: bool,
    pub(crate) pane_width: usize,
    pub(crate) motion_enabled: bool,
    pub(crate) smooth_reveal: bool,
    pub(crate) thinking_visible: bool,
    /// `/activity` shows every tool output and footer.
    pub(crate) activity_expanded: bool,
    /// A search shows every tool output, so it can be matched.
    pub(crate) searching: bool,
    pub(crate) streaming: bool,
    pub(crate) gfx_protocol: crate::artifacts::term_gfx::GraphicsProtocol,
    pub(crate) cell_metrics: crate::artifacts::term_gfx::CellMetrics,
    turns_stamp: u64,
    effects_stamp: u64,
    modes_stamp: u64,
    pixels_stamp: u64,
}

/// Everything transcript lines are built from.
pub(crate) struct Sources<'a> {
    pub(crate) look: Look,
    pub(crate) pal: Palette,
    pub(crate) messages: &'a Messages,
    pub(crate) expanded_turns: &'a HashSet<usize>,
    pub(crate) expanded_effects: &'a HashSet<(usize, usize)>,
    pub(crate) inline_mode_overrides: &'a HashMap<String, ArtifactViewMode>,
    pub(crate) inline_pixels: &'a HashMap<String, PixelStatus>,
    time: FrameTime,
    started_at: Instant,
    clock_read: Cell<bool>,
    files_read: RefCell<Vec<(PathBuf, FileStamp)>>,
}

impl<'a> Sources<'a> {
    pub(crate) fn of(state: &'a AppState, time: FrameTime) -> Self {
        Self {
            look: Look {
                theme: state.theme,
                no_color: state.no_color,
                pane_width: state.transcript_area.map_or(80, |r| r.width as usize),
                motion_enabled: state.motion_enabled,
                smooth_reveal: state.smooth_reveal,
                thinking_visible: state.thinking_visible,
                activity_expanded: state.dark.expanded,
                searching: state.search.active && !state.search.query.trim().is_empty(),
                streaming: state.is_streaming(),
                gfx_protocol: state.gfx_protocol,
                cell_metrics: state.cell_metrics,
                turns_stamp: state.expanded_turns.stamp(),
                effects_stamp: state.expanded_effects.stamp(),
                modes_stamp: state.inline_mode_overrides.stamp(),
                pixels_stamp: state.inline_pixels.stamp(),
            },
            pal: state.palette(),
            messages: &state.messages,
            expanded_turns: &state.expanded_turns,
            expanded_effects: &state.expanded_effects,
            inline_mode_overrides: &state.inline_mode_overrides,
            inline_pixels: &state.inline_pixels,
            time,
            started_at: state.started_at,
            clock_read: Cell::new(false),
            files_read: RefCell::default(),
        }
    }

    /// Seconds since the app started, for an animation.
    pub(crate) fn anim_secs(&self) -> f32 {
        self.clock_read.set(true);
        self.time.now.duration_since(self.started_at).as_secs_f32()
    }

    /// The spinner glyph of this frame, or `None` when motion is off.
    pub(crate) fn spinner(&self) -> Option<&'static str> {
        self.look
            .motion_enabled
            .then(|| SPINNER_FRAMES[(self.anim_secs() * 10.0) as usize % SPINNER_FRAMES.len()])
    }

    /// Milliseconds since `start` while an effect of `length_ms` is running.
    /// `None` is final: an effect that has ended does not start again.
    pub(crate) fn effect_age(&self, start: Instant, length_ms: f32) -> Option<f32> {
        let ms = self.time.now.duration_since(start).as_secs_f32() * 1000.0;
        (ms < length_ms).then(|| {
            self.clock_read.set(true);
            ms
        })
    }

    fn file_stamp(&self, path: &Path) -> FileStamp {
        let mut read = self.files_read.borrow_mut();
        if let Some((_, stamp)) = read.iter().find(|(p, _)| p == path) {
            return *stamp;
        }
        let stamp = FileStamp::of(path);
        read.push((path.to_path_buf(), stamp));
        stamp
    }

    pub(crate) fn is_file(&self, path: &Path) -> bool {
        self.file_stamp(path).is_file()
    }

    /// Load a file for display. Its stamp is taken before the contents, so a
    /// write in between is seen as a change on the next frame.
    pub(crate) fn load_artifact(&self, path: &Path, label: Option<&str>) -> Option<ArtifactItem> {
        let path = crate::artifacts::expand_tilde_path(path);
        self.is_file(&path)
            .then(|| crate::artifacts::load_artifact_from_path(&path, label, None).ok())
            .flatten()
    }
}

/// Identity and times of a file. Two equal stamps mean the same contents, as
/// long as the last change is not too recent (see `FILE_SETTLE`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp(Option<FileMeta>);

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileMeta {
    is_file: bool,
    len: u64,
    modified: Option<SystemTime>,
    /// Device, inode and change time. The change time moves even when a copy
    /// restores an old modification time.
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

impl FileStamp {
    fn of(path: &Path) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self(std::fs::metadata(path).ok().map(|m| FileMeta {
            is_file: m.is_file(),
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            inode: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        }))
    }

    fn is_file(self) -> bool {
        self.0.is_some_and(|m| m.is_file)
    }

    fn is_settled(self, wall: SystemTime) -> bool {
        let Some(meta) = self.0 else { return true };
        let old = |t: Option<SystemTime>| {
            t.and_then(|t| wall.duration_since(t).ok())
                .is_some_and(|age| age > FILE_SETTLE)
        };
        #[cfg(unix)]
        let changed = match (u64::try_from(meta.inode.2), u32::try_from(meta.inode.3)) {
            (Ok(s), Ok(ns)) => SystemTime::UNIX_EPOCH.checked_add(Duration::new(s, ns)),
            _ => None,
        };
        #[cfg(not(unix))]
        let changed = meta.modified;
        old(meta.modified) && old(changed)
    }
}

/// A turn is a run of assistant messages, one per tool round; a footer ends it.
pub(crate) fn continues_turn(messages: &[Message], i: usize) -> bool {
    i > 0
        && messages[i].role == Some(Role::Assistant)
        && messages[i - 1].role == Some(Role::Assistant)
        && messages[i - 1].footer.is_none()
}

/// Index after the last message of the block that starts at `first`.
pub(crate) fn block_end(messages: &[Message], first: usize) -> usize {
    (first + 1..messages.len())
        .find(|&i| !continues_turn(messages, i))
        .unwrap_or(messages.len())
}

/// What a finished block was built from.
struct Key {
    look: Look,
    /// The newest message is drawn differently: it reveals and glows.
    newest: bool,
    stamps: Vec<u64>,
    files: Vec<(PathBuf, FileStamp)>,
}

/// Lines and rows of one turn, note, user message or of the header.
struct Block {
    /// `None` when the lines are good for one frame only.
    key: Option<Key>,
    messages: Range<usize>,
    /// Row of each line counted from the start of the block, then the total.
    tops: Vec<usize>,
    /// Transcript row of the first line.
    top: usize,
    /// `None` when the lines were dropped to stay within `MAX_KEPT_BYTES`.
    lines: Option<Vec<Line<'static>>>,
    bytes: usize,
    slots: Vec<InlineImageSlot>,
    hits: Vec<LineHitTag>,
    /// Lines that match a search query.
    found: Option<(String, Vec<usize>)>,
}

impl Block {
    fn new(built: ConversationBuild, messages: Range<usize>, key: Option<Key>, w: usize) -> Self {
        let mut tops = Vec::with_capacity(built.lines.len() + 1);
        let (mut rows, mut bytes) = (0, 0);
        for line in &built.lines {
            tops.push(rows);
            rows += crate::wrap::hanging_row_count(line, w);
            bytes += line_bytes(line);
        }
        tops.push(rows);
        Self {
            key,
            messages,
            tops,
            top: 0,
            lines: Some(built.lines),
            bytes,
            slots: built.slots,
            hits: built.hits,
            found: None,
        }
    }

    fn build(src: &Sources<'_>, messages: Range<usize>) -> Self {
        src.clock_read.set(false);
        src.files_read.borrow_mut().clear();
        let built = build_block(src, messages.clone());
        let files = src.files_read.take();
        let lasting =
            !src.clock_read.get() && files.iter().all(|(_, s)| s.is_settled(src.time.wall));
        let key = lasting.then(|| Key {
            look: src.look,
            newest: messages.end == src.messages.len(),
            stamps: src.messages.stamps()[messages.clone()].to_vec(),
            files,
        });
        Self::new(built, messages, key, src.look.pane_width.max(1))
    }

    fn is_current(&self, src: &Sources<'_>, messages: &Range<usize>) -> bool {
        self.messages == *messages
            && self.key.as_ref().is_some_and(|k| {
                k.look == src.look
                    && k.newest == (messages.end == src.messages.len())
                    && k.stamps == src.messages.stamps()[messages.clone()]
                    && k.files.iter().all(|(p, s)| *s == FileStamp::of(p))
            })
    }

    fn rows(&self) -> usize {
        self.tops[self.tops.len() - 1]
    }

    fn lines(&self, src: &Sources<'_>) -> Cow<'_, [Line<'static>]> {
        match &self.lines {
            Some(lines) => Cow::Borrowed(lines),
            None => Cow::Owned(build_block(src, self.messages.clone()).lines),
        }
    }
}

/// Memory of a line: its spans and their text.
fn line_bytes(line: &Line<'_>) -> usize {
    std::mem::size_of::<Line>()
        + line.spans.capacity() * std::mem::size_of::<Span>()
        + line
            .spans
            .iter()
            .map(|s| match &s.content {
                Cow::Borrowed(_) => 0,
                // The allocator hands out at least 32 bytes.
                Cow::Owned(text) => text.capacity().max(32),
            })
            .sum::<usize>()
}

fn build_block(src: &Sources<'_>, messages: Range<usize>) -> ConversationBuild {
    let built = crate::markdown::build_message_lines(src, messages);
    super::conversation::fold_activity(built, src)
}

/// One line near the viewport.
pub(crate) struct VisibleLine {
    pub(crate) top: usize,
    pub(crate) line: Line<'static>,
}

/// The transcript as it was last painted.
#[derive(Default)]
pub(crate) struct Transcript {
    blocks: Vec<Block>,
    /// When it was painted, so that lines built again for a copy are the same.
    painted_at: Option<FrameTime>,
    /// Overrides `MAX_KEPT_BYTES`.
    #[cfg(test)]
    pub(crate) max_kept_bytes: Option<usize>,
}

impl Transcript {
    /// Bring the blocks up to date. `header` scrolls with the transcript and
    /// breathes, so it is new in every frame.
    pub(crate) fn update(&mut self, src: &Sources<'_>, header: Vec<Line<'static>>) {
        let mut old = std::mem::take(&mut self.blocks).into_iter().peekable();
        let built = ConversationBuild {
            lines: header,
            slots: Vec::new(),
            hits: Vec::new(),
        };
        self.blocks
            .push(Block::new(built, 0..0, None, src.look.pane_width.max(1)));
        self.painted_at = Some(src.time);
        let mut first = 0;
        while first < src.messages.len() {
            let messages = first..block_end(src.messages, first);
            while old.next_if(|b| b.messages.end <= first).is_some() {}
            let block = old
                .next_if(|b| b.is_current(src, &messages))
                .unwrap_or_else(|| Block::build(src, messages.clone()));
            self.blocks.push(block);
            first = messages.end;
        }
        let mut top = 0;
        for block in &mut self.blocks {
            block.top = top;
            top += block.rows();
        }
    }

    pub(crate) fn rows(&self) -> usize {
        self.blocks.last().map_or(0, |b| b.top + b.rows())
    }

    pub(crate) fn header_rows(&self) -> usize {
        self.blocks.first().map_or(0, Block::rows)
    }

    /// Row of the line that is `lines` lines before the end of the newest block.
    pub(crate) fn row_from_end(&self, lines: usize) -> usize {
        self.blocks.last().map_or(0, |b| {
            b.top + b.tops[(b.tops.len() - 1).saturating_sub(lines)]
        })
    }

    /// First row of every line that contains `query`.
    pub(crate) fn find(&mut self, query: &str, src: &Sources<'_>) -> Vec<usize> {
        let needle = query.trim().to_ascii_lowercase();
        let mut rows = Vec::new();
        for block in &mut self.blocks {
            if block.found.as_ref().is_none_or(|(q, _)| *q != needle) {
                let lines = block.lines(src);
                let matching = (0..lines.len())
                    .filter(|&i| {
                        let plain: String =
                            lines[i].spans.iter().map(|s| s.content.as_ref()).collect();
                        crate::artifacts::find_ascii_ci(&plain, needle.as_bytes(), 0).is_some()
                    })
                    .collect();
                block.found = Some((needle.clone(), matching));
            }
            if let Some((_, matching)) = &block.found {
                rows.extend(matching.iter().map(|&i| block.top + block.tops[i]));
            }
        }
        rows
    }

    fn blocks_in(&self, rows: &Range<usize>) -> &[Block] {
        let first = self
            .blocks
            .partition_point(|b| b.top + b.rows() <= rows.start);
        let end = self.blocks.partition_point(|b| b.top < rows.end);
        &self.blocks[first..end.max(first)]
    }

    /// The lines with at least one row in `rows`.
    pub(crate) fn lines_in(&self, rows: Range<usize>, src: &Sources<'_>) -> Vec<VisibleLine> {
        let mut out = Vec::new();
        for block in self.blocks_in(&rows) {
            let lines = block.lines(src);
            let ends = &block.tops[1..];
            let first = ends.partition_point(|&end| block.top + end <= rows.start);
            for (line, &top) in lines.iter().zip(&block.tops).skip(first) {
                if block.top + top >= rows.end {
                    break;
                }
                out.push(VisibleLine {
                    top: block.top + top,
                    line: line.clone(),
                });
            }
        }
        out
    }

    /// Clickable lines that start in `rows`, with their row.
    pub(crate) fn hits_in(
        &self,
        rows: Range<usize>,
    ) -> impl Iterator<Item = (usize, &LineHitTag)> + '_ {
        self.blocks_in(&rows)
            .iter()
            .flat_map(|b| b.hits.iter().map(|h| (b.top + b.tops[h.line_idx], h)))
            .filter(move |(row, _)| rows.contains(row))
    }

    /// Image slots of the blocks in `rows`, with their first row.
    pub(crate) fn slots_in(
        &self,
        rows: Range<usize>,
    ) -> impl Iterator<Item = (usize, &InlineImageSlot)> + '_ {
        self.blocks_in(&rows).iter().flat_map(|b| {
            b.slots
                .iter()
                .map(|s| (b.top + b.tops[s.start_line_idx], s))
        })
    }

    /// Plain text of the painted rows in `rows`.
    pub(crate) fn row_texts(&self, rows: Range<usize>, state: &AppState) -> Vec<String> {
        let time = self.painted_at.unwrap_or_else(FrameTime::current);
        let src = Sources::of(state, time);
        let width = src.look.pane_width.max(1);
        self.lines_in(rows.clone(), &src)
            .iter()
            .flat_map(|v| {
                let texts = crate::wrap::hanging_row_texts(&v.line, width);
                (v.top..).zip(texts)
            })
            .filter(|(row, _)| rows.contains(row))
            .map(|(_, text)| text)
            .collect()
    }

    /// Drop lines outside `visible` once more than the limit is held.
    pub(crate) fn trim(&mut self, visible: Range<usize>, src: &Sources<'_>) {
        #[cfg(not(test))]
        let limit = MAX_KEPT_BYTES;
        #[cfg(test)]
        let limit = self.max_kept_bytes.unwrap_or(MAX_KEPT_BYTES);
        let mut kept = 0;
        // Newest first: that is where the reader usually is.
        for block in self.blocks.iter_mut().rev() {
            let seen = block.top < visible.end && block.top + block.rows() > visible.start;
            if seen && block.lines.is_none() {
                block.lines = Some(block.lines(src).into_owned());
            }
            if block.lines.is_none() {
                continue;
            }
            kept += block.bytes;
            if kept > limit && !seen && !block.messages.is_empty() {
                kept -= block.bytes;
                block.lines = None;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn kept_bytes(&self) -> usize {
        self.blocks
            .iter()
            .filter(|b| b.lines.is_some())
            .map(|b| b.bytes)
            .sum()
    }

    /// Addresses of the kept lines, to tell a kept block from a new one.
    #[cfg(test)]
    pub(crate) fn line_addresses(&self) -> Vec<Option<*const Line<'static>>> {
        self.blocks
            .iter()
            .skip(1)
            .map(|b| b.lines.as_ref().map(|l| l.as_ptr()))
            .collect()
    }
}
