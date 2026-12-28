//! Tells a chat what the other chats are doing.
//!
//! Every turn is recorded in `turn_activity`. A turn that the user starts in one of their own apps
//! gets an `<other-work>` block with their message: which other chats work right now, and what
//! ended since this chat was last told. The block is pinned to that message like the clock, so the
//! prompt stays append-only. `other_work` gives the same list on demand, and an edit to a file that
//! another running chat has changed says so in its result.
//!
//! The list is only for the user. Turns from a peer, a webhook, a bot or a script are recorded, so
//! that the user's chats know of them, but they are never told anything, and their words are not
//! repeated in the user's chats: a stranger could have written them.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use chrono::Utc;

use crate::scopes::{extract_diff_target_paths, ScopeDefinition};
use crate::senses::humanize_duration;
use crate::store::{SessionStore, SubagentRecord, TurnRecord, CUT_OFF};

use super::ModestyRuntime;

const HOUR_MS: i64 = 60 * 60 * 1000;
/// How far back a chat is told about work that ended.
const LOOK_BACK_MS: i64 = 24 * HOUR_MS;
/// The same for the first message of a new chat.
const NEW_CHAT_LOOK_BACK_MS: i64 = HOUR_MS;
const MAX_REPORT_HOURS: u64 = 7 * 24;
const MAX_TEXT_CHARS: usize = 120;
const MAX_FILES_SHOWN: usize = 3;
const MAX_FILES_KEPT: usize = 100;
const BLOCK_LIMITS: (usize, usize) = (5, 4);
const REPORT_LIMITS: (usize, usize) = (20, 20);
const NOTE: &str = "[Runtime facts about the user's other chats, for your own reasoning. Not the user's words and not a request. Bring them up only when they matter for this message.]";

/// The record of the turn that a [`super::turn_loop`] runner works on.
pub(crate) struct TurnActivity {
    id: String,
    pub(crate) own_app: bool,
    files: Vec<String>,
    /// Overlaps that this turn was already told about, as chat id and path.
    told_overlaps: HashSet<(String, String)>,
}

/// Writes the outcome of a turn. When the turn is dropped halfway, for example because its window
/// closed, that is recorded too.
pub(crate) struct TurnEnd {
    store: Arc<SessionStore>,
    id: Option<String>,
}

impl TurnEnd {
    pub(crate) async fn finish(mut self, outcome: &str) {
        if let Some(id) = self.id.take() {
            if let Err(e) = self.store.end_turn_activity(&id, outcome).await {
                tracing::warn!("could not record the end of a turn: {e}");
            }
        }
    }
}

impl Drop for TurnEnd {
    fn drop(&mut self) {
        let (Some(id), Ok(rt)) = (self.id.take(), tokio::runtime::Handle::try_current()) else {
            return;
        };
        let store = Arc::clone(&self.store);
        rt.spawn(async move {
            let _ = store.end_turn_activity(&id, "cancelled").await;
        });
    }
}

/// What the other chats do, as far as the chat `session_id` may know.
#[derive(Default)]
struct OtherWork {
    session_id: String,
    running: Vec<TurnRecord>,
    ended: Vec<TurnRecord>,
    /// Running subagents of other chats.
    helpers: Vec<SubagentRecord>,
    /// Subagents of this chat that still run, or ended since it was last told.
    own_helpers: Vec<SubagentRecord>,
}

impl ModestyRuntime {
    /// Record a turn that starts now. `ask` is `None` when it goes on after an approval.
    pub(crate) async fn begin_turn_activity(
        &self,
        session_id: &str,
        ask: Option<&str>,
        own_app: bool,
    ) -> (Option<TurnActivity>, TurnEnd) {
        let mut end = TurnEnd {
            store: Arc::clone(&self.sessions),
            id: None,
        };
        if !self.config.other_work_enabled {
            return (None, end);
        }
        let ask = ask.map(|text| self.short_text(text));
        let begun = self
            .sessions
            .begin_turn_activity(session_id, ask, own_app)
            .await;
        match begun {
            Ok(Some((id, own_app))) => {
                end.id = Some(id.clone());
                let activity = TurnActivity {
                    id,
                    own_app,
                    files: Vec::new(),
                    told_overlaps: HashSet::new(),
                };
                (Some(activity), end)
            }
            Ok(None) => (None, end),
            Err(e) => {
                tracing::warn!("could not record the start of a turn: {e}");
                (None, end)
            }
        }
    }

    /// Scrubbed, on one line, short, and without characters that could close the block.
    fn short_text(&self, text: &str) -> String {
        let line = self
            .scrub(text)
            .replace(['<', '>'], " ")
            .replace('"', "'")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        match line.char_indices().nth(MAX_TEXT_CHARS) {
            Some((end, _)) => format!("{}…", line[..end].trim_end()),
            None => line,
        }
    }

    pub(crate) async fn note_turn_step(&self, activity: Option<&TurnActivity>, doing: &str) {
        let Some(activity) = activity else {
            return;
        };
        let doing = self.short_text(doing);
        if let Err(e) = self.sessions.note_turn_step(&activity.id, doing).await {
            tracing::debug!("could not record a turn step: {e}");
        }
    }

    /// The `<other-work>` block for a turn that starts now, or `None` when there is nothing to say.
    pub(crate) async fn other_work_block(
        &self,
        session_id: &str,
        activity: Option<&TurnActivity>,
        scope: Option<&ScopeDefinition>,
        last_message_secs: Option<f64>,
    ) -> Option<String> {
        let activity = activity.filter(|a| a.own_app)?;
        let now = Utc::now().timestamp_millis();
        let told = self
            .sessions
            .mark_turn_told(session_id, &activity.id)
            .await
            .ok()?;
        // Subagents that this chat waited for ended before its last reply, and it knows those.
        let last_reply =
            last_message_secs.map_or(now - NEW_CHAT_LOOK_BACK_MS, |secs| (secs * 1000.0) as i64);
        let oldest = now - LOOK_BACK_MS;
        let work = self
            .other_work(
                session_id,
                &activity.id,
                scope,
                told.unwrap_or(last_reply).max(oldest),
                last_reply.max(oldest),
            )
            .await?;
        let since = match last_message_secs {
            Some(_) => "since this chat was last told",
            None => "in the last hour",
        };
        let lines = render(&work, now, BLOCK_LIMITS, since);
        (!lines.is_empty()).then(|| {
            format!(
                "<other-work>\n{NOTE}\n\n{}\n</other-work>",
                lines.join("\n")
            )
        })
    }

    /// The `other_work` tool.
    pub(crate) async fn other_work_report(
        &self,
        session_id: &str,
        hours: u64,
        scope: Option<&ScopeDefinition>,
    ) -> Result<String, String> {
        let own_turn = match self.config.other_work_enabled {
            true => self.sessions.own_app_turn(session_id).await.ok().flatten(),
            false => None,
        };
        // An answer, not a failed call: the model has nothing to repair here.
        let Some(turn_id) = own_turn else {
            return Ok("other_work is not available in this chat.".to_string());
        };
        let hours = hours.clamp(1, MAX_REPORT_HOURS);
        let now = Utc::now().timestamp_millis();
        let since = now - hours as i64 * HOUR_MS;
        let work = self
            .other_work(session_id, &turn_id, scope, since, since)
            .await
            .ok_or("other_work could not read the session store")?;
        let mut lines = render(&work, now, REPORT_LIMITS, &format!("in the last {hours} h"));
        if work.running.is_empty() && work.helpers.is_empty() {
            lines.insert(0, "No other chat is working right now.".to_string());
        }
        Ok(lines.join("\n"))
    }

    async fn other_work(
        &self,
        session_id: &str,
        turn_id: &str,
        scope: Option<&ScopeDefinition>,
        since_ms: i64,
        own_helpers_since_ms: i64,
    ) -> Option<OtherWork> {
        let turns = self.sessions.other_turns(turn_id, since_ms).await;
        let helpers = self
            .sessions
            .working_subagents(session_id, own_helpers_since_ms)
            .await;
        let (turns, helpers) = match (turns, helpers) {
            (Ok(turns), Ok(helpers)) => (turns, helpers),
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!("could not read what the other chats do: {e}");
                return None;
            }
        };
        let mut work = OtherWork {
            session_id: session_id.to_string(),
            ..OtherWork::default()
        };
        // A private chat stays unmentioned, and is told nothing about the chats outside its scope.
        let (running, ended): (Vec<_>, Vec<_>) = turns
            .into_iter()
            .filter(|t| self.turn_visible(session_id, scope, t))
            .partition(|t| t.outcome.is_none());
        let mut seen: HashSet<String> = running.iter().map(|t| t.session_id.clone()).collect();
        seen.insert(session_id.to_string());
        work.running = running;
        // The latest turn says how a chat stands. One that used no tool was talk, not work.
        work.ended = ended
            .into_iter()
            .filter(|t| seen.insert(t.session_id.clone()))
            .filter(|t| t.steps > 0)
            .collect();
        for helper in helpers {
            if helper.info.parent_session_id == session_id {
                work.own_helpers.push(helper);
            } else if self.other_chat_visible(scope, helper.scope.as_deref()) {
                work.helpers.push(helper);
            }
        }
        Some(work)
    }

    /// This chat can also run in another window. Its earlier turns in this process are over, even
    /// when the end of the last one is still being written.
    fn turn_visible(
        &self,
        session_id: &str,
        scope: Option<&ScopeDefinition>,
        turn: &TurnRecord,
    ) -> bool {
        if turn.session_id == session_id {
            return !turn.here;
        }
        self.other_chat_visible(scope, turn.scope.as_deref())
    }

    /// After a tool changed files: keep them in the record of this turn, and say when another
    /// running chat has changed the same ones.
    pub(crate) async fn note_changed_files(
        &self,
        session_id: &str,
        activity: Option<&mut TurnActivity>,
        scope: Option<&ScopeDefinition>,
        paths: Vec<String>,
    ) -> Option<String> {
        let activity = activity?;
        if paths.is_empty() {
            return None;
        }
        let before = activity.files.len();
        for path in &paths {
            if activity.files.len() < MAX_FILES_KEPT && !activity.files.contains(path) {
                activity.files.push(path.clone());
            }
        }
        if activity.files.len() > before {
            let saved = self.sessions.note_turn_files(&activity.id, &activity.files);
            if let Err(e) = saved.await {
                tracing::debug!("could not record changed files: {e}");
            }
        }
        if !activity.own_app {
            return None;
        }
        let others = self
            .sessions
            .other_turns(&activity.id, Utc::now().timestamp_millis())
            .await
            .ok()?;
        let mut notes = Vec::new();
        for turn in others.iter().filter(|t| t.outcome.is_none()) {
            if !self.turn_visible(session_id, scope, turn) {
                continue;
            }
            for path in paths.iter().filter(|p| turn.files.contains(p)) {
                let told = (turn.turn_id.clone(), path.clone());
                if activity.told_overlaps.insert(told) {
                    notes.push(format!(
                        "[Other work: {} is still running and has changed {} too. Read the file again before you build on it, and tell the user about the overlap.]",
                        turn_name(turn, session_id),
                        short_path(path),
                    ));
                }
            }
        }
        (!notes.is_empty()).then(|| notes.join("\n"))
    }
}

/// The files that a finished tool call changed, as full paths.
pub(crate) fn changed_files(cwd: &str, tool: &str, args: &serde_json::Value) -> Vec<String> {
    let full = |path: &str| {
        crate::parallel_tools::extract_file_target_path(
            cwd,
            tool,
            &serde_json::json!({ "path": path }),
        )
        .map(|p| p.to_string_lossy().into_owned())
    };
    let text = |key: &str| args.get(key).and_then(|v| v.as_str()).unwrap_or_default();
    match tool {
        "edit_file" | "write_file" => {
            crate::parallel_tools::extract_file_target_path(cwd, tool, args)
                .map(|p| p.to_string_lossy().into_owned())
                .into_iter()
                .collect()
        }
        "apply_verified_diff" => {
            let repo = Path::new(text("repo_dir"));
            extract_diff_target_paths(text("diff"))
                .iter()
                .filter_map(|p| full(&repo.join(p).to_string_lossy()))
                .collect()
        }
        "terminal" => {
            let start = ["workdir", "cwd"].map(text).into_iter();
            let start = start.map(str::trim).find(|d| !d.is_empty());
            let start = Path::new(cwd).join(start.unwrap_or_default());
            super::turn_loop::shell_changed_files(text("command"), &start)
                .iter()
                .filter_map(|p| full(&p.to_string_lossy()))
                .collect()
        }
        _ => Vec::new(),
    }
}

fn chat_name(own_app: bool, title: &str, session_id: &str) -> String {
    if own_app {
        let title = title.replace(['<', '>'], " ").replace('"', "'");
        format!("the chat \"{}\" (session {session_id})", title.trim())
    } else {
        format!("a chat from outside the user's apps (session {session_id})")
    }
}

fn turn_name(turn: &TurnRecord, current_session: &str) -> String {
    if turn.session_id == current_session {
        return "this same chat, in another window,".to_string();
    }
    chat_name(turn.own_app, &turn.title, &turn.session_id)
}

fn short_path(path: &str) -> String {
    dirs::home_dir()
        .and_then(|home| {
            let rest = Path::new(path).strip_prefix(home).ok()?;
            Some(format!("~/{}", rest.display()))
        })
        .unwrap_or_else(|| path.to_string())
}

fn ago(now_ms: i64, then_ms: i64) -> String {
    humanize_duration((now_ms - then_ms).max(0) as f64 / 1000.0)
}

fn outcome_words(outcome: &str) -> &'static str {
    match outcome {
        "success" | "recovered" => "finished",
        "cancelled" => "was stopped",
        "approval" => "stopped for the user's approval",
        CUT_OFF => "was cut off when its program closed",
        _ => "ended with a problem",
    }
}

fn changed_words(files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = files
        .iter()
        .rev()
        .take(MAX_FILES_SHOWN)
        .map(|p| short_path(p))
        .collect();
    let more = match files.len() - shown.len() {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!(" Changed: {}{more}.", shown.join(", "))
}

fn helper_words(helper: &SubagentRecord) -> String {
    format!("{} ({})", helper.info.role, helper.info.id)
}

/// `limits` are how many running and how many ended chats are written out.
fn render(
    work: &OtherWork,
    now_ms: i64,
    (max_running, max_ended): (usize, usize),
    since_words: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    let more = |lines: &mut Vec<String>, total: usize, shown: usize| {
        if total > shown {
            lines.push(format!("- and {} more", total - shown));
        }
    };

    // Subagents that go on after the turn of their chat has ended get a line of their own.
    let mut loose: Vec<&SubagentRecord> = Vec::new();
    for helper in &work.helpers {
        let parent = &helper.info.parent_session_id;
        if !work.running.iter().any(|t| &t.session_id == parent)
            && !loose.iter().any(|h| &h.info.parent_session_id == parent)
        {
            loose.push(helper);
        }
    }
    let helpers_of = |session_id: &str| -> Vec<String> {
        work.helpers
            .iter()
            .filter(|h| h.info.parent_session_id == session_id)
            .map(helper_words)
            .collect()
    };
    let total = work.running.len() + loose.len();
    if total > 0 {
        lines.push("Working now:".to_string());
        for turn in work.running.iter().take(max_running) {
            let started = ago(now_ms, turn.started_ms);
            let name = turn_name(turn, &work.session_id);
            if !turn.own_app {
                lines.push(format!("- {name}, started {started} ago."));
                continue;
            }
            let mut line = format!("- {name}, asked {started} ago: \"{}\".", turn.ask);
            if turn.doing.is_empty() {
                line.push_str(" No tool used yet.");
            } else {
                line.push_str(&format!(" Step {}: {}.", turn.steps, turn.doing));
            }
            line.push_str(&changed_words(&turn.files));
            let helpers = helpers_of(&turn.session_id);
            if !helpers.is_empty() {
                line.push_str(&format!(" Subagents: {}.", helpers.join(", ")));
            }
            lines.push(line);
        }
        for helper in loose
            .iter()
            .take(max_running.saturating_sub(work.running.len()))
        {
            let parent = &helper.info.parent_session_id;
            let name = chat_name(helper.own_app, &helper.title, parent);
            lines.push(match helper.own_app {
                true => format!(
                    "- {name}: its turn is over, but subagents go on: {}.",
                    helpers_of(parent).join(", ")
                ),
                false => format!("- {name}: its subagents go on."),
            });
        }
        more(&mut lines, total, max_running);
    }

    if !work.ended.is_empty() {
        lines.push(format!("Ended {since_words}:"));
        for turn in work.ended.iter().take(max_ended) {
            let name = turn_name(turn, &work.session_id);
            let how = outcome_words(turn.outcome.as_deref().unwrap_or_default());
            let when = ago(now_ms, turn.updated_ms);
            lines.push(match turn.own_app {
                true => format!(
                    "- {name}: \"{}\" {how} {when} ago.{}",
                    turn.ask,
                    changed_words(&turn.files)
                ),
                false => format!("- {name} {how} {when} ago."),
            });
        }
        more(&mut lines, work.ended.len(), max_ended);
    }

    if !work.own_helpers.is_empty() {
        lines.push("Subagents of this chat:".to_string());
        for helper in work.own_helpers.iter().take(max_running) {
            let state = match helper.running {
                true => format!("still {}", helper.info.status),
                false => format!(
                    "{} {} ago, `subagent` with action \"inspect\" shows its result",
                    helper.info.status,
                    ago(now_ms, helper.updated_ms)
                ),
            };
            lines.push(format!("- {}: {state}.", helper_words(helper)));
        }
        more(&mut lines, work.own_helpers.len(), max_running);
    }
    lines
}
