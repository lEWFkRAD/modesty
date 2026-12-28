//! The note that stays in a chat when its oldest turns no longer fit the context window.
//!
//! A chat that is used for months is compacted again and again. So the note takes over what the
//! note before it said, lists the newest turns when there is no room for all, and names the files
//! that were made. Turns have the numbers that `read_session` uses.

use serde_json::Value;

use super::{bytes_to_estimated_tokens, estimate_message_tokens};
use crate::store::ChatMessage;

const NOTE_START: &str = "[Harness: context overflow — dropped ";
const FILES_HEADING: &str = "Files made or changed in them, with the last turn that touched each:";
const TURNS_HEADING: &str = "Dropped Turn Map:";
const REPLY_MARK: &str = "    -> ";

const MAX_NOTE_BYTES: usize = 24_000;
const MIN_NOTE_BYTES: usize = 4_000;
const MAX_FILES: usize = 40;
const ASK_CHARS: usize = 160;
const SHORT_ASK_CHARS: usize = 90;
const REPLY_CHARS: usize = 200;
/// The newest turns, which keep their detail when the note is too long.
const DETAILED_TURNS: usize = 20;

/// Tools whose `path` argument is a file that the turn made, changed or handed over.
const FILE_TOOLS: [&str; 3] = ["write_file", "edit_file", "file_attach"];
/// Blocks that the harness pins below the user's own words.
const PINNED_BLOCKS: [&str; 4] = [
    "\n\n<turn-clock>",
    "\n\n<host-telemetry>",
    "\n\n<user-attention",
    "\n\n<other-work>",
];

struct Turn {
    number: usize,
    ask: String,
    /// The last words of the assistant in this turn. Empty when it said nothing.
    reply: String,
}

#[derive(Default)]
struct CarryOver {
    turns: Vec<Turn>,
    /// Path and the last turn that touched it, the most recent last.
    files: Vec<(String, usize)>,
    last_turn: usize,
    dropped_messages: usize,
}

pub(super) fn is_note(msg: &ChatMessage) -> bool {
    msg.role == "user" && msg.content.starts_with(NOTE_START)
}

/// A message with the user role that the harness wrote.
fn is_from_harness(msg: &ChatMessage) -> bool {
    ["[Harness", "[Session Context Update", "[Post-Compaction"]
        .iter()
        .any(|start| msg.content.starts_with(start))
}

/// The most bytes a note may have when the messages must fit `target_tokens`.
pub(super) fn note_budget(target_tokens: usize) -> usize {
    (target_tokens / 8 * 3).clamp(MIN_NOTE_BYTES, MAX_NOTE_BYTES)
}

/// The start of the oldest turn from which everything fits `target_tokens` together with the
/// system prompt and a note. `None` when no turn that starts before `limit` leaves enough room.
pub(super) fn first_turn_that_fits(
    msgs: &[ChatMessage],
    limit: usize,
    target_tokens: usize,
) -> Option<usize> {
    let fixed = msgs.first().map_or(0, estimate_message_tokens)
        + bytes_to_estimated_tokens(note_budget(target_tokens));
    let mut rest: usize = msgs.iter().skip(1).map(estimate_message_tokens).sum();
    for (i, msg) in msgs.iter().enumerate().take(limit).skip(1) {
        if i > 1 && msg.role == "user" && !is_from_harness(msg) && fixed + rest <= target_tokens {
            return Some(i);
        }
        rest = rest.saturating_sub(estimate_message_tokens(msg));
    }
    None
}

/// The message that takes the place of `dropped`.
pub(super) fn note(dropped: &[&ChatMessage], max_bytes: usize) -> ChatMessage {
    let mut carried = CarryOver::default();
    for msg in dropped {
        carried.add(msg);
    }
    ChatMessage {
        role: "user".to_string(),
        content: carried.render(max_bytes),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    }
}

impl CarryOver {
    fn add(&mut self, msg: &ChatMessage) {
        if is_note(msg) {
            self.take_over(&msg.content);
            return;
        }
        self.dropped_messages += 1;
        match msg.role.as_str() {
            "user" if !is_from_harness(msg) => {
                self.last_turn += 1;
                self.turns.push(Turn {
                    number: self.last_turn,
                    ask: one_line(own_words(&msg.content), ASK_CHARS),
                    reply: String::new(),
                });
            }
            "assistant" => {
                for path in msg.tool_calls.iter().flat_map(touched_files) {
                    self.touch(path, self.last_turn);
                }
                if let (Some(turn), false) = (self.turns.last_mut(), msg.content.trim().is_empty())
                {
                    turn.reply = one_line(&msg.content, REPLY_CHARS);
                }
            }
            _ => {}
        }
    }

    fn touch(&mut self, path: String, turn: usize) {
        self.files.retain(|(known, _)| *known != path);
        self.files.push((path, turn));
    }

    /// Continue from an earlier note. A subagent keeps its task above the note, so a turn that
    /// was read before the note can be in it too.
    fn take_over(&mut self, text: &str) {
        let mut turns: Vec<Turn> = Vec::new();
        let mut last_turn = 0;
        let mut in_files = false;
        for line in text.strip_suffix(']').unwrap_or(text).lines() {
            if let Some(count) = line.strip_prefix(NOTE_START) {
                self.dropped_messages += leading_number(count).unwrap_or(0);
            } else if line == FILES_HEADING {
                in_files = true;
            } else if line == TURNS_HEADING {
                in_files = false;
            } else if in_files {
                let entry = line.trim().rsplit_once(" (T");
                if let Some((path, turn)) = entry {
                    self.touch(path.to_string(), leading_number(turn).unwrap_or(0));
                }
            } else if let Some(reply) = line.strip_prefix(REPLY_MARK) {
                if let Some(turn) = turns.last_mut() {
                    turn.reply = reply.to_string();
                }
            } else if let Some((number, ask)) = line
                .strip_prefix("  T")
                .and_then(|rest| rest.split_once(": "))
                .and_then(|(n, ask)| Some((n.parse().ok()?, ask)))
            {
                last_turn = number;
                turns.push(Turn {
                    number,
                    ask: ask.to_string(),
                    reply: String::new(),
                });
            } else if let Some(count) = line.strip_prefix("  ... (") {
                // Older notes left out their newest turns, and said so below the list.
                if !turns.is_empty() {
                    last_turn += leading_number(count).unwrap_or(0);
                }
            }
        }
        self.turns
            .retain(|t| turns.iter().all(|known| known.ask != t.ask));
        turns.append(&mut self.turns);
        self.turns = turns;
        self.last_turn = self.last_turn.max(last_turn);
    }

    /// Make the turns fit `max_bytes`: first the older ones lose their detail, then the oldest go.
    fn shorten(&mut self, max_bytes: usize) {
        let mut size: usize = self.turns.iter().map(Turn::bytes).sum();
        let older = self.turns.len().saturating_sub(DETAILED_TURNS);
        for turn in &mut self.turns[..older] {
            if size <= max_bytes {
                return;
            }
            size -= turn.bytes();
            turn.reply.clear();
            turn.ask = one_line(&turn.ask, SHORT_ASK_CHARS);
            size += turn.bytes();
        }
        let mut gone = 0;
        for turn in &self.turns {
            if size <= max_bytes {
                break;
            }
            size -= turn.bytes();
            gone += 1;
        }
        self.turns.drain(..gone);
    }

    fn render(mut self, max_bytes: usize) -> String {
        let extra = self.files.len().saturating_sub(MAX_FILES);
        self.files.drain(..extra);
        let files: Vec<String> = self
            .files
            .iter()
            .rev()
            .map(|(path, turn)| format!("  {path} (T{turn})"))
            .collect();
        let files_size: usize = files.iter().map(|line| line.len() + 1).sum();
        self.shorten(max_bytes.saturating_sub(files_size).max(MIN_NOTE_BYTES / 2));

        let mut out = format!(
            "{NOTE_START}{} oldest messages to fit the context window. Recent messages are preserved verbatim; full history remains in sessions.db. Before you say that you do not know something from an earlier turn, look: search_session(query) finds it, read_session(start_turn, end_turn) gives any turn verbatim.",
            self.dropped_messages
        );
        if !files.is_empty() {
            out.push_str(&format!("\n{FILES_HEADING}\n{}", files.join("\n")));
        }
        if !self.turns.is_empty() {
            out.push_str(&format!("\n{TURNS_HEADING}"));
            let older = self.turns[0].number.saturating_sub(1);
            if older > 0 {
                out.push_str(&format!(
                    "\n  ... ({older} older turns not listed; read_session() has the full Turn Map)"
                ));
            }
            for turn in &self.turns {
                out.push_str(&format!("\n  T{}: {}", turn.number, turn.ask));
                if !turn.reply.is_empty() {
                    out.push_str(&format!("\n{REPLY_MARK}{}", turn.reply));
                }
            }
        }
        out.push(']');
        out
    }
}

impl Turn {
    fn bytes(&self) -> usize {
        self.ask.len() + self.reply.len() + 16
    }
}

fn touched_files(tool_calls: &Value) -> Vec<String> {
    let calls = tool_calls.as_array().map(Vec::as_slice).unwrap_or_default();
    calls
        .iter()
        .filter_map(|call| {
            let function = call.get("function").unwrap_or(call);
            let name = function.get("name")?.as_str()?;
            if !FILE_TOOLS.contains(&name) {
                return None;
            }
            let args: Value = match function.get("arguments")? {
                Value::String(raw) => serde_json::from_str(raw).ok()?,
                other => other.clone(),
            };
            let path = args.get("path")?.as_str()?.trim();
            (!path.is_empty() && !path.contains('\n')).then(|| path.to_string())
        })
        .collect()
}

/// The user's message without the blocks that the harness pinned below it.
fn own_words(content: &str) -> &str {
    let end = PINNED_BLOCKS
        .iter()
        .filter_map(|block| content.find(block))
        .min()
        .unwrap_or(content.len());
    &content[..end]
}

fn one_line(text: &str, max_chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

fn leading_number(text: &str) -> Option<usize> {
    let digits = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    text[..digits].parse().ok()
}
