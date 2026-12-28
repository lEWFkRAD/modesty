//! Projects in which Modesty does the work.
//!
//! The owner gives a project a goal and a folder. A helper splits the goal into steps, and each
//! step is a to-do of the project. Helpers work on them, side by side where they can, tell each
//! other what they find out, and build on each other's results. A second helper checks every step
//! before it is ticked off.
//!
//! The goal, the results and the notes stay on this computer. The other people in a shared project
//! see only the to-dos. What they write never starts work here and is never read by a helper: only
//! the owner sets a goal, says go, or hands a to-do to Modesty.

mod copies;
mod run;
mod words;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use chrono::Utc;
use modesty_effects::{EffectDecision, EffectRequest};
use modesty_peer::{PeerStore, Project, ProjectChange, ProjectState, MAX_TODO_CHARS};
use serde_json::{json, Value};

use crate::config::ModestyConfig;
use crate::peers::{load_peer_config, open_identity_and_store};
use crate::scopes::{enforce_scope_path_for_def, ScopeDefinition};
use crate::store::{SessionStore, Step, Work};
use crate::ModestyRuntime;

pub use crate::store::{StepState, WorkState};
pub use run::run;

const MAX_GOAL_CHARS: usize = 4_000;
const MAX_CHECK_CHARS: usize = 500;
const MAX_NOTE_CHARS: usize = 600;
const NOTES_SHOWN: u32 = 40;
/// Origin of the chats that the helpers of a project belong to.
const ORIGIN: &str = "project";

/// Whether this Modesty may work in projects. Where several people share one Modesty it may not:
/// each of them could set it to work in the owner's folders.
pub fn enabled(rt: &ModestyRuntime) -> bool {
    rt.config.project_work_enabled
        && rt.config.other_work_enabled
        && rt.config.extension_controls.peers_enabled
}

/// What a helper has of the project it works for.
#[derive(Clone)]
pub(crate) struct ProjectDesk {
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) project_id: String,
    pub(crate) step_id: String,
}

impl ProjectDesk {
    /// The `project_note` tool. The text comes without secrets.
    pub(crate) async fn note(&self, text: &str) -> (bool, String) {
        let text = words::cut(text.trim(), MAX_NOTE_CHARS);
        if text.is_empty() {
            return (false, "project_note needs a text.".to_string());
        }
        match self
            .sessions
            .add_work_note(&self.project_id, &self.step_id, &text)
            .await
        {
            Ok(()) => {
                run::changed();
                (true, "Noted. The other helpers get it.".to_string())
            }
            Err(e) => (false, format!("could not note it: {e}")),
        }
    }
}

pub(crate) fn note_tool_spec() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "project_note",
            "description": "Tell the other helpers of this project something they have to know now: a name, a format, a decision, a trap. Not for progress.",
            "parameters": {
                "type": "object",
                "properties": {"text": {"type": "string", "description": "One or two plain sentences"}},
                "required": ["text"]
            }
        }
    })
}

/// What the owner wants to have done.
#[derive(Debug, Clone, Default)]
pub struct NewWork {
    pub goal: String,
    /// Empty for a new folder of its own.
    pub folder: String,
    pub check: String,
    /// Start as soon as the plan is there, without another yes.
    pub goes_on: bool,
}

fn open(rt: &ModestyRuntime) -> Result<(String, PeerStore)> {
    let (identity, store) = open_identity_and_store(&rt.data_dir_path())?;
    Ok((identity.peer_id().to_string(), store))
}

fn place_for_work(rt: &ModestyRuntime, project_id: &str) -> Result<Project> {
    if !enabled(rt) {
        return Err(anyhow!("this Modesty does not work in projects"));
    }
    let project = open(rt)?
        .1
        .get_project(project_id)?
        .filter(|p| p.state == ProjectState::Active && !p.pair)
        .ok_or_else(|| anyhow!("you are not in this project"))?;
    if project.room {
        return Err(anyhow!(
            "a team has no work of its own. Start a project in it"
        ));
    }
    Ok(project)
}

/// The path as the programs on Windows know it. `canonicalize` puts `\\?\` in front there, and with
/// that many of them do not find the folder they are started in.
fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(p) if p.as_bytes().get(1) == Some(&b':') => PathBuf::from(p),
        _ => path,
    }
}

/// The folder to work in, made if it is a new one.
fn folder_for(rt: &ModestyRuntime, project: &Project, asked: &str) -> Result<PathBuf> {
    let asked = asked.trim();
    let is_own = asked.is_empty();
    let folder = match is_own {
        true => ModestyConfig::expand_path("~/Modesty")
            .join(copies::slug(&project.title, &project.project_id)),
        false => ModestyConfig::expand_path(asked),
    };
    if !folder.is_absolute() {
        return Err(anyhow!("please give the whole path of the folder"));
    }
    let rules = rt.path_rules(None)?;
    enforce_scope_path_for_def(rules.as_deref(), &folder)?;
    if is_own {
        std::fs::create_dir_all(&folder)?;
    }
    if !folder.is_dir() {
        return Err(anyhow!("there is no folder {}", folder.display()));
    }
    let folder = folder.canonicalize()?;
    let data = rt.data_dir_path();
    let data = data.canonicalize().unwrap_or(data);
    if folder.starts_with(&data) || data.starts_with(&folder) {
        return Err(anyhow!(
            "Modesty keeps its own files there. Please choose the folder of the project"
        ));
    }
    let folder = plain(folder);
    if let Some(repo) = copies::repo_of(&folder) {
        // The copies stand beside it, and the helpers have to be allowed in there too.
        let copy = copies::Copy::of_step(&repo, &folder, "modesty/x", 1)?;
        enforce_scope_path_for_def(rules.as_deref(), &copy.dir)?;
    }
    Ok(folder)
}

/// The chat of a project. A new one when the owner deleted it: its helpers went with it.
async fn chat_for(rt: &ModestyRuntime, project: &Project, had: Option<&Work>) -> Result<String> {
    if let Some(work) = had {
        if rt
            .sessions
            .get_session_title(&work.session_id)
            .await?
            .is_some()
        {
            return Ok(work.session_id.clone());
        }
    }
    let title = format!("Project: {}", project.title);
    rt.sessions
        .create_session_with_origin(&title, Some(ORIGIN))
        .await
}

/// Gives a project a goal and lets a helper plan it.
pub async fn begin(rt: &ModestyRuntime, project_id: &str, new: NewWork) -> Result<()> {
    let project = place_for_work(rt, project_id)?;
    let goal = rt.scrub(new.goal.trim());
    if goal.is_empty() || goal.chars().count() > MAX_GOAL_CHARS {
        return Err(anyhow!("please say what you want to have at the end"));
    }
    let check = new.check.trim().to_string();
    if check.chars().count() > MAX_CHECK_CHARS || check.contains('\n') {
        return Err(anyhow!("the command for the check has to fit on one line"));
    }
    let had = rt.sessions.project_work(project_id).await?;
    if had.as_ref().is_some_and(|w| w.state == WorkState::Working) {
        return Err(anyhow!("Modesty works on it right now. Pause it first"));
    }
    let new = NewWork { goal, check, ..new };
    set_up(rt, &project, had, new, WorkState::Planning).await?;
    run::changed();
    Ok(())
}

async fn set_up(
    rt: &ModestyRuntime,
    project: &Project,
    had: Option<Work>,
    new: NewWork,
    state: WorkState,
) -> Result<()> {
    let asked = match (&had, new.folder.trim()) {
        (Some(had), "") => &had.folder,
        _ => &new.folder,
    };
    let folder = folder_for(rt, project, asked)?;
    let branch = match copies::repo_of(&folder) {
        Some(_) => format!(
            "modesty/{}",
            copies::slug(&project.title, &project.project_id)
        ),
        None => String::new(),
    };
    let work = Work {
        project_id: project.project_id.clone(),
        title: project.title.clone(),
        goal: new.goal,
        folder: folder.to_string_lossy().into_owned(),
        check: new.check,
        session_id: chat_for(rt, project, had.as_ref()).await?,
        state,
        goes_on: new.goes_on,
        note: String::new(),
        branch,
        updated_ms: 0,
    };
    rt.sessions.save_project_work(&work).await?;
    let from = &[
        WorkState::Planning,
        WorkState::Planned,
        WorkState::Paused,
        WorkState::NeedsYou,
        WorkState::Finished,
    ];
    rt.sessions
        .move_project_work(&work.project_id, from, state, "")
        .await?;
    Ok(())
}

async fn work_of(rt: &ModestyRuntime, project_id: &str) -> Result<Work> {
    rt.sessions
        .project_work(project_id)
        .await?
        .ok_or_else(|| anyhow!("this project has no goal yet"))
}

/// The work of a project that the owner wants to go on with.
async fn ready(rt: &ModestyRuntime, project: &Project) -> Result<Work> {
    let mut work = work_of(rt, &project.project_id).await?;
    let chat = chat_for(rt, project, Some(&work)).await?;
    if chat != work.session_id {
        work.session_id = chat;
        rt.sessions.save_project_work(&work).await?;
    }
    Ok(work)
}

/// A helper can not ask the owner, so what it needs has to be allowed before it starts. Otherwise
/// it would find out only after minutes of work.
fn must_be_allowed(rt: &ModestyRuntime, work: &Work, steps: &[Step]) -> Result<()> {
    if !steps.iter().any(|s| s.changes && !s.state.is_over()) {
        return Ok(());
    }
    let mut place = PathBuf::from(&work.folder);
    if !work.branch.is_empty() {
        if let Some(repo) = copies::repo_of(&place) {
            place = copies::Copy::of_step(&repo, &place, &work.branch, 1)?.folder;
        }
    }
    let write = EffectRequest::WriteFile {
        path: place.join("new.txt").to_string_lossy().into_owned(),
        content: String::new(),
    };
    if rt.effects.evaluate(&write) != EffectDecision::Auto {
        return Err(anyhow!(
            "Your settings say that Modesty asks before it writes files here, and helpers can not \
             ask. Set \"File writes\" to Allow under Settings, then start it."
        ));
    }
    let check = EffectRequest::ExecCommand {
        command: work.check.clone(),
        cwd: Some(place.to_string_lossy().into_owned()),
        timeout_secs: None,
    };
    if !work.check.is_empty() && rt.effects.evaluate(&check) != EffectDecision::Auto {
        return Err(anyhow!(
            "The command \"{}\" is not allowed to run without asking you, and helpers can not ask. \
             Choose another one, or allow commands under Settings.",
            work.check
        ));
    }
    Ok(())
}

/// The owner says go, for the first time or after a pause.
pub async fn go(rt: &ModestyRuntime, project_id: &str) -> Result<()> {
    let project = place_for_work(rt, project_id)?;
    let work = ready(rt, &project).await?;
    if work.state != WorkState::Working {
        run::settle(rt, project_id).await?;
    }
    let steps = rt.sessions.project_steps(project_id).await?;
    if steps.is_empty() {
        return Err(anyhow!("there is no plan yet"));
    }
    must_be_allowed(rt, &work, &steps)?;
    if !work.branch.is_empty() {
        let (folder, branch) = (PathBuf::from(&work.folder), work.branch.clone());
        tokio::task::spawn_blocking(move || {
            let repo = copies::repo_of(&folder)
                .ok_or_else(|| anyhow!("the folder is no git repository any more"))?;
            copies::start_branch(&repo, &branch)
        })
        .await??;
    }
    list_steps(rt, &project, &steps)?;
    let note = match !work.branch.is_empty() && copies::has_open_changes(Path::new(&work.folder)) {
        true => "Your folder has changes that are not committed. The helpers do not see those.",
        false => "",
    };
    let from = &[WorkState::Planned, WorkState::Paused, WorkState::NeedsYou];
    if !rt
        .sessions
        .move_project_work(project_id, from, WorkState::Working, note)
        .await?
    {
        // It may have started by itself right after the plan.
        return match ready(rt, &project).await?.state {
            WorkState::Working => Ok(()),
            _ => Err(anyhow!("there is nothing to start")),
        };
    }
    run::changed();
    Ok(())
}

/// Puts the steps on the to-do list, where everybody in the project sees them.
fn list_steps(rt: &ModestyRuntime, project: &Project, steps: &[Step]) -> Result<()> {
    let (me, store) = open(rt)?;
    let listed = store.project_todos(&project.project_id)?;
    let is_shared = store.project_members(&project.project_id)?.len() > 1;
    drop(store);
    for step in steps
        .iter()
        .filter(|s| !listed.iter().any(|t| t.todo == s.id))
    {
        let what = ProjectChange::TodoAdd {
            todo: step.id.clone(),
            text: words::cut(&step.title, MAX_TODO_CHARS - 1),
            // So that nobody else takes it.
            who: is_shared.then(|| me.clone()),
        };
        crate::projects::change(rt, &project.project_id, what, false)?;
    }
    Ok(())
}

/// Stops the helpers. They keep their memory and go on from there later.
pub async fn pause(rt: &ModestyRuntime, project_id: &str) -> Result<()> {
    work_of(rt, project_id).await?;
    let from = &[WorkState::Planning, WorkState::Working];
    if !rt
        .sessions
        .move_project_work(project_id, from, WorkState::Paused, "")
        .await?
    {
        return Err(anyhow!("it is not running"));
    }
    // The runner stops the helpers, also when it is in another process than this.
    run::changed();
    Ok(())
}

async fn step_of(rt: &ModestyRuntime, project_id: &str, step_id: &str) -> Result<Step> {
    let step = rt
        .sessions
        .project_steps(project_id)
        .await?
        .into_iter()
        .find(|s| s.id == step_id);
    let step = step.ok_or_else(|| anyhow!("there is no such step"))?;
    if step.state.is_running() {
        return Err(anyhow!(
            "a helper works on it right now. Pause the project first"
        ));
    }
    Ok(step)
}

/// Another try for a step that is stuck, with what the owner says about it.
pub async fn try_again(
    rt: &ModestyRuntime,
    project_id: &str,
    step_id: &str,
    hint: &str,
) -> Result<()> {
    ready(rt, &place_for_work(rt, project_id)?).await?;
    let mut step = step_of(rt, project_id, step_id).await?;
    if step.state != StepState::Stuck {
        return Err(anyhow!("this step does not wait for you"));
    }
    step.state = StepState::Waiting;
    step.tries = 0;
    step.hint = rt.scrub(&words::cut(hint.trim(), MAX_GOAL_CHARS));
    step.problem.clear();
    rt.sessions.save_project_step(&step).await?;
    let from = &[WorkState::NeedsYou];
    rt.sessions
        .move_project_work(project_id, from, WorkState::Working, "")
        .await?;
    run::changed();
    Ok(())
}

/// The owner does without a step, or did it themselves. What needs it can start.
pub async fn skip(rt: &ModestyRuntime, project_id: &str, step_id: &str) -> Result<()> {
    ready(rt, &place_for_work(rt, project_id)?).await?;
    let mut step = step_of(rt, project_id, step_id).await?;
    if step.state.is_over() {
        return Err(anyhow!("this step is over already"));
    }
    step.state = StepState::Skipped;
    rt.sessions.save_project_step(&step).await?;
    let is_listed = open(rt)?
        .1
        .project_todos(project_id)?
        .iter()
        .any(|t| t.todo == step.id && !t.done);
    if is_listed {
        run::tick_off(rt, project_id, step_id);
    }
    let from = &[WorkState::NeedsYou];
    rt.sessions
        .move_project_work(project_id, from, WorkState::Working, "")
        .await?;
    run::changed();
    Ok(())
}

/// Hands a to-do of the project to Modesty, whoever wrote it. `read` is its text as the owner has
/// it in front of them: somebody else can change it at any time, and only what they read counts.
pub async fn take_todo(
    rt: &ModestyRuntime,
    project_id: &str,
    todo_id: &str,
    read: &str,
) -> Result<()> {
    let project = place_for_work(rt, project_id)?;
    let todo = open(rt)?
        .1
        .project_todos(project_id)?
        .into_iter()
        .find(|t| t.todo == todo_id && !t.done)
        .ok_or_else(|| anyhow!("this to-do is not open any more"))?;
    if todo.text.trim() != read.trim() {
        return Err(anyhow!(
            "somebody changed this to-do. Read it again before you hand it over"
        ));
    }
    let steps = rt.sessions.project_steps(project_id).await?;
    if steps.iter().any(|s| s.id == todo.todo) {
        return Err(anyhow!("Modesty has it already"));
    }
    let is_new = match rt.sessions.project_work(project_id).await? {
        None => {
            let new = NewWork {
                goal: rt.scrub(&project.title),
                ..NewWork::default()
            };
            set_up(rt, &project, None, new, WorkState::Planned).await?;
            true
        }
        Some(work) if work.state == WorkState::Planning => {
            return Err(anyhow!(
                "Modesty makes the plan right now. Try again after it"
            ));
        }
        Some(work) => {
            ready(rt, &project).await?;
            work.state == WorkState::Finished
        }
    };
    let step = Step {
        project_id: project_id.to_string(),
        id: todo.todo,
        pos: steps.iter().map(|s| s.pos).max().unwrap_or(0) + 1,
        title: rt.scrub(&todo.text),
        detail: String::new(),
        needs: Vec::new(),
        changes: true,
        taken: true,
        state: StepState::Waiting,
        helper: String::new(),
        tries: 0,
        hint: String::new(),
        result: String::new(),
        problem: String::new(),
        files: Vec::new(),
        notes_heard: 0,
    };
    rt.sessions.save_project_step(&step).await?;
    if is_new {
        let from = &[WorkState::Finished];
        rt.sessions
            .move_project_work(project_id, from, WorkState::Paused, "")
            .await?;
        return go(rt, project_id).await;
    }
    let from = &[WorkState::NeedsYou];
    rt.sessions
        .move_project_work(project_id, from, WorkState::Working, "")
        .await?;
    run::changed();
    Ok(())
}

/// Brings the finished changes into the owner's folder.
pub async fn take_over(rt: &ModestyRuntime, project_id: &str) -> Result<()> {
    place_for_work(rt, project_id)?;
    let work = work_of(rt, project_id).await?;
    if work.branch.is_empty() {
        return Err(anyhow!("the files are in {} already", work.folder));
    }
    if work.state == WorkState::Working {
        return Err(anyhow!("Modesty still works on it"));
    }
    let title = work.title.clone();
    tokio::task::spawn_blocking(move || {
        copies::take_over(Path::new(&work.folder), &work.branch, &title)
    })
    .await??;
    let note = "The changes are in your folder.";
    for state in [WorkState::Finished, WorkState::NeedsYou, WorkState::Paused] {
        let from: &'static [WorkState] = match state {
            WorkState::Finished => &[WorkState::Finished],
            WorkState::NeedsYou => &[WorkState::NeedsYou],
            _ => &[WorkState::Paused],
        };
        rt.sessions
            .move_project_work(project_id, from, state, note)
            .await?;
    }
    Ok(())
}

/// What a step needs from the owner.
#[derive(Debug, Clone, Hash)]
pub struct Question {
    pub step: String,
    pub title: String,
    pub problem: String,
}

/// How the work in a project stands, for lists that show many of them.
#[derive(Debug, Clone)]
pub struct Standing {
    pub project_id: String,
    pub title: String,
    pub state: WorkState,
    pub note: String,
    /// The first step that waits for the owner. The others may go on meanwhile.
    pub question: Option<Question>,
    pub done: usize,
    pub all: usize,
    pub updated_ms: i64,
}

pub async fn standings(rt: &ModestyRuntime) -> Result<Vec<Standing>> {
    if !enabled(rt) {
        return Ok(Vec::new());
    }
    let mut all = Vec::new();
    for work in rt.sessions.all_project_work().await? {
        let steps = rt.sessions.project_steps(&work.project_id).await?;
        let stuck = steps.iter().find(|s| s.state == StepState::Stuck);
        all.push(Standing {
            question: stuck.map(|s| Question {
                step: s.id.clone(),
                title: s.title.clone(),
                problem: s.problem.clone(),
            }),
            done: steps.iter().filter(|s| s.state.is_over()).count(),
            all: steps.len(),
            project_id: work.project_id,
            title: work.title,
            state: work.state,
            note: work.note,
            updated_ms: work.updated_ms,
        });
    }
    Ok(all)
}

/// The work of a project as the apps show it. Null when it has none.
pub async fn view(rt: &ModestyRuntime, project_id: &str) -> Result<Value> {
    if !enabled(rt) {
        return Ok(Value::Null);
    }
    let Some(work) = rt.sessions.project_work(project_id).await? else {
        return Ok(Value::Null);
    };
    let steps = rt.sessions.project_steps(project_id).await?;
    let notes = rt.sessions.work_notes(project_id, NOTES_SHOWN).await?;
    let title_of = |id: &str| steps.iter().find(|s| s.id == id).map(|s| s.title.clone());
    let mut shown = Vec::new();
    for s in &steps {
        let doing = match s.state.is_running() && !s.helper.is_empty() {
            true => {
                let detail = rt.subagents.detail(&s.helper, None, 30, false).await;
                let events = detail.map(|d| d.events).unwrap_or_default();
                events.iter().rev().find(|e| e.kind == "tool").map(|e| {
                    // While a call is still being written, only its name is known.
                    let (label, is_whole) = match e.label.strip_prefix("Preparing ") {
                        Some(label) => (label, false),
                        None => (e.label.as_str(), true),
                    };
                    let (tool, what) = label.split_once(' ').unwrap_or((label, ""));
                    let what = if is_whole { what } else { "" };
                    json!({ "tool": tool, "what": what })
                })
            }
            false => None,
        };
        shown.push(json!({
            "id": s.id,
            "title": s.title,
            "detail": s.detail,
            "state": s.state,
            "needs": s.needs.iter().filter_map(|id| title_of(id)).collect::<Vec<_>>(),
            "helper": s.helper,
            "doing": doing,
            "tries": s.tries,
            "result": s.result,
            "problem": s.problem,
            "files": s.files,
        }));
    }
    let can_take_over = match work.branch.is_empty() || work.state == WorkState::Working {
        true => false,
        false => {
            let (folder, branch) = (PathBuf::from(&work.folder), work.branch.clone());
            tokio::task::spawn_blocking(move || copies::can_take_over(&folder, &branch)).await?
        }
    };
    Ok(json!({
        "goal": work.goal,
        "folder": work.folder,
        "check": work.check,
        "state": work.state,
        "note": work.note,
        "branch": work.branch,
        "chat": work.session_id,
        "done": steps.iter().filter(|s| s.state.is_over()).count(),
        "all": steps.len(),
        "can_take_over": can_take_over,
        "steps": shown,
        "notes": notes.iter().map(|n| json!({ "text": n.text, "from": title_of(&n.step), "at": n.at_ms / 1000 })).collect::<Vec<_>>(),
    }))
}

// ---------------------------------------------------------------------------
// The `project` tool of a chat
// ---------------------------------------------------------------------------

impl ModestyRuntime {
    /// Lets the owner's own chats see and steer the projects. Never gives a chat what other people
    /// wrote in a project: a chat has tools, and their words are no request of the owner.
    pub(crate) async fn project_tool(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> Result<String> {
        if !enabled(self) || self.sessions.own_app_turn(session_id).await?.is_none() {
            return Ok("project is not available in this chat.".to_string());
        }
        if scope.is_some_and(|s| s.no_rsi_export) {
            return Err(anyhow!("a private scope can not use projects"));
        }
        let text = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let action = text("action");
        let name = text("project");
        if action == "list" {
            return self.list_work().await;
        }
        if name.is_empty() {
            return Err(anyhow!("project needs the name of the project"));
        }
        let found = {
            let (_, store) = open(self)?;
            crate::projects::find_project(&store, &name).map_err(|e| anyhow!(e))?
        };
        if action == "start" {
            let id = match found {
                Some(p) => p.project_id,
                None => self.new_project(&name)?,
            };
            let new = NewWork {
                goal: text("goal"),
                folder: text("folder"),
                check: text("check"),
                goes_on: args.get("go").and_then(Value::as_bool).unwrap_or(false),
            };
            let goes_on = new.goes_on;
            begin(self, &id, new).await?;
            return Ok(match goes_on {
                true => "A helper makes the plan now, and the work starts right after. It goes on by itself: do not do the work here, and do not wait for it. The user sees it under People, in the project.",
                false => "A helper makes the plan now. The user sees it under People, in the project, and starts it there. Or call project with action \"go\" once they say so.",
            }
            .to_string());
        }
        let id = found
            .ok_or_else(|| anyhow!("there is no project '{name}'"))?
            .project_id;
        match action.as_str() {
            "read" => self.read_work(&id).await,
            "go" => go(self, &id).await.map(|()| "It runs.".to_string()),
            "pause" => pause(self, &id).await.map(|()| "It is paused.".to_string()),
            "note" => {
                work_of(self, &id).await?;
                let note = words::cut(&self.scrub(&text("text")), MAX_NOTE_CHARS);
                if note.is_empty() {
                    return Err(anyhow!("note needs a text"));
                }
                self.sessions.add_work_note(&id, "", &note).await?;
                run::changed();
                Ok("Noted. Every helper of the project gets it.".to_string())
            }
            "answer" => {
                let wanted = text("step").to_lowercase();
                let steps = self.sessions.project_steps(&id).await?;
                let mut stuck = steps.iter().filter(|s| s.state == StepState::Stuck);
                let step = match wanted.is_empty() {
                    true => stuck.next().filter(|_| stuck.next().is_none()),
                    false => stuck.find(|s| s.title.to_lowercase().contains(&wanted)),
                };
                let step = step.ok_or_else(|| anyhow!("say which step it is for, by its title"))?;
                try_again(self, &id, &step.id, &text("text")).await?;
                Ok(format!(
                    "The helper on \"{}\" goes on with that.",
                    step.title
                ))
            }
            _ => Err(anyhow!(
                "project action must be one of: list, read, start, go, pause, note, answer"
            )),
        }
    }

    fn new_project(&self, title: &str) -> Result<String> {
        let title: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.chars().count() > modesty_peer::MAX_PROJECT_TITLE_CHARS {
            return Err(anyhow!(
                "the name of a project has at most {} letters",
                modesty_peer::MAX_PROJECT_TITLE_CHARS
            ));
        }
        let my_name = load_peer_config(&self.data_dir_path()).display_name;
        let (me, store) = open(self)?;
        Ok(store
            .create_project(&me, &my_name, &title, false, Utc::now().timestamp())?
            .project_id)
    }

    async fn list_work(&self) -> Result<String> {
        let mut out = String::new();
        for work in self.sessions.all_project_work().await? {
            let steps = self.sessions.project_steps(&work.project_id).await?;
            let over = steps.iter().filter(|s| s.state.is_over()).count();
            out.push_str(&format!(
                "- {}: {}, {over} of {} steps done. Goal: {}\n",
                work.title,
                work.state.as_str(),
                steps.len(),
                words::cut(&work.goal, 160)
            ));
        }
        Ok(match out.is_empty() {
            true => "No project has work for Modesty yet.".to_string(),
            false => out,
        })
    }

    async fn read_work(&self, project_id: &str) -> Result<String> {
        let work = work_of(self, project_id).await?;
        let mut out = format!(
            "{}: {}. {}\nGoal: {}\nFolder: {}\n",
            work.title,
            work.state.as_str(),
            work.note,
            work.goal,
            work.folder
        );
        if !work.branch.is_empty() {
            out.push_str(&format!(
                "Finished changes are on the git branch {}\n",
                work.branch
            ));
        }
        out.push_str("\nSteps:\n");
        let steps = self.sessions.project_steps(project_id).await?;
        for (at, s) in steps.iter().enumerate() {
            let (n, state) = (at + 1, s.state.as_str());
            out.push_str(&format!("{n}. [{state}] {}\n", s.title));
            if !s.result.is_empty() {
                out.push_str(&format!("   Result: {}\n", words::cut(&s.result, 1_200)));
            }
            if !s.problem.is_empty() {
                out.push_str(&format!("   Needs the user: {}\n", s.problem));
            }
        }
        let notes = self.sessions.work_notes(project_id, NOTES_SHOWN).await?;
        if !notes.is_empty() {
            out.push_str("\nNotes of the helpers:\n");
            for n in notes {
                out.push_str(&format!("- {}\n", n.text));
            }
        }
        Ok(out)
    }
}
