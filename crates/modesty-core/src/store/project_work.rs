//! The work Modesty does in a project: its goal, its steps, and what the helpers noted.
//!
//! This stays on the owner's computer. The people in a shared project only see the to-dos, which
//! live in `peers.db`. A step has the id of its to-do.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row};
use serde::Serialize;

use super::SessionStore;

pub(super) const PROJECT_WORK_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS project_work (
        project_id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        goal TEXT NOT NULL,
        folder TEXT NOT NULL,
        check_command TEXT NOT NULL DEFAULT '',
        session_id TEXT NOT NULL,
        state TEXT NOT NULL,
        goes_on INTEGER NOT NULL DEFAULT 0,
        note TEXT NOT NULL DEFAULT '',
        branch TEXT NOT NULL DEFAULT '',
        owner_id TEXT,
        created_ms INTEGER NOT NULL,
        updated_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS project_steps (
        project_id TEXT NOT NULL,
        step_id TEXT NOT NULL,
        pos INTEGER NOT NULL,
        title TEXT NOT NULL,
        detail TEXT NOT NULL,
        needs_json TEXT NOT NULL,
        changes INTEGER NOT NULL,
        taken INTEGER NOT NULL,
        state TEXT NOT NULL,
        helper_id TEXT NOT NULL DEFAULT '',
        tries INTEGER NOT NULL DEFAULT 0,
        hint TEXT NOT NULL DEFAULT '',
        result TEXT NOT NULL DEFAULT '',
        problem TEXT NOT NULL DEFAULT '',
        files_json TEXT NOT NULL DEFAULT '[]',
        notes_heard INTEGER NOT NULL DEFAULT 0,
        updated_ms INTEGER NOT NULL,
        PRIMARY KEY (project_id, step_id)
    );
    CREATE TABLE IF NOT EXISTS project_work_notes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_id TEXT NOT NULL,
        step_id TEXT NOT NULL,
        text TEXT NOT NULL,
        at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_project_work_notes ON project_work_notes(project_id, id);";

macro_rules! word_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident => $word:literal,)+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$vdoc])* $variant,)+ }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $word,)+ }
            }
            fn parse(word: &str) -> Result<Self> {
                match word {
                    $($word => Ok(Self::$variant),)+
                    other => Err(anyhow!("unknown {} '{other}'", stringify!($name))),
                }
            }
        }
    };
}

word_enum! {
    /// How the work in a project stands.
    WorkState {
        /// A helper splits the goal into steps.
        Planning => "planning",
        /// The steps are there and wait for the owner's go.
        Planned => "planned",
        Working => "working",
        Paused => "paused",
        /// Nothing can go on before the owner says something.
        NeedsYou => "needs_you",
        Finished => "finished",
    }
}

word_enum! {
    StepState {
        Waiting => "waiting",
        Working => "working",
        Checking => "checking",
        Done => "done",
        Stuck => "stuck",
        Skipped => "skipped",
    }
}

impl StepState {
    /// What needs this step can start.
    pub fn is_over(self) -> bool {
        matches!(self, Self::Done | Self::Skipped)
    }
    pub fn is_running(self) -> bool {
        matches!(self, Self::Working | Self::Checking)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    pub project_id: String,
    pub title: String,
    pub goal: String,
    pub folder: String,
    /// A command that has to end well before a step counts as done. Empty for none.
    pub check: String,
    /// The chat that the helpers belong to.
    pub session_id: String,
    pub state: WorkState,
    /// Start as soon as the plan is there.
    pub goes_on: bool,
    /// What the owner should know about how it stands.
    pub note: String,
    /// Where finished changes are collected. Empty when the folder is not a git repository.
    pub branch: String,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub project_id: String,
    pub id: String,
    pub pos: u32,
    pub title: String,
    pub detail: String,
    /// Steps that have to be over first, by id.
    pub needs: Vec<String>,
    /// Whether it changes files. Other steps only look something up.
    pub changes: bool,
    /// A to-do the owner handed to Modesty. A new plan does not drop it.
    pub taken: bool,
    pub state: StepState,
    /// The subagent that works on it. It keeps its memory between tries.
    pub helper: String,
    pub tries: u32,
    /// What the owner said after it got stuck.
    pub hint: String,
    pub result: String,
    pub problem: String,
    pub files: Vec<String>,
    /// The last note its helper knows. Saving a step leaves it as it is, see `heard_notes`.
    pub notes_heard: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkNote {
    pub id: i64,
    pub step: String,
    pub text: String,
    pub at_ms: i64,
}

const WORK: &str = "project_id, title, goal, folder, check_command, session_id, state, goes_on, note, branch, updated_ms";
const STEP: &str = "project_id, step_id, pos, title, detail, needs_json, changes, taken, state, helper_id, tries, hint, result, problem, files_json";

fn read_work(r: &Row<'_>) -> rusqlite::Result<(Work, String)> {
    let state: String = r.get(6)?;
    Ok((
        Work {
            project_id: r.get(0)?,
            title: r.get(1)?,
            goal: r.get(2)?,
            folder: r.get(3)?,
            check: r.get(4)?,
            session_id: r.get(5)?,
            state: WorkState::Paused,
            goes_on: r.get(7)?,
            note: r.get(8)?,
            branch: r.get(9)?,
            updated_ms: r.get(10)?,
        },
        state,
    ))
}

fn with_state((mut work, state): (Work, String)) -> Result<Work> {
    work.state = WorkState::parse(&state)?;
    Ok(work)
}

fn write_step(conn: &rusqlite::Connection, step: &Step, now: i64) -> Result<()> {
    conn.prepare_cached(&format!(
        "INSERT INTO project_steps({STEP}, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(project_id, step_id) DO UPDATE SET pos = ?3, title = ?4, detail = ?5,
             needs_json = ?6, changes = ?7, taken = ?8, state = ?9, helper_id = ?10, tries = ?11,
             hint = ?12, result = ?13, problem = ?14, files_json = ?15, updated_ms = ?16"
    ))?
    .execute(params![
        step.project_id,
        step.id,
        step.pos,
        step.title,
        step.detail,
        serde_json::to_string(&step.needs)?,
        step.changes,
        step.taken,
        step.state.as_str(),
        step.helper,
        step.tries,
        step.hint,
        step.result,
        step.problem,
        serde_json::to_string(&step.files)?,
        now,
    ])?;
    Ok(())
}

impl SessionStore {
    pub async fn project_work(&self, project_id: &str) -> Result<Option<Work>> {
        let id = project_id.to_string();
        self.with_conn(move |conn| {
            conn.prepare_cached(&format!(
                "SELECT {WORK} FROM project_work WHERE project_id = ?1"
            ))?
            .query_row(params![id], read_work)
            .optional()?
            .map(with_state)
            .transpose()
        })
        .await
    }

    /// The work in every project, the latest first.
    pub async fn all_project_work(&self) -> Result<Vec<Work>> {
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {WORK} FROM project_work ORDER BY updated_ms DESC"
            ))?;
            let rows = stmt
                .query_map([], read_work)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(with_state).collect()
        })
        .await
    }

    /// Writes everything but the state and who runs it.
    pub(crate) async fn save_project_work(&self, work: &Work) -> Result<()> {
        let w = work.clone();
        self.with_conn(move |conn| {
            let now = Utc::now().timestamp_millis();
            conn.execute(
                "INSERT INTO project_work(project_id, title, goal, folder, check_command, session_id,
                     state, goes_on, note, branch, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
                 ON CONFLICT(project_id) DO UPDATE SET title = ?2, goal = ?3, folder = ?4,
                     check_command = ?5, session_id = ?6, goes_on = ?8, branch = ?10, updated_ms = ?11",
                params![
                    w.project_id, w.title, w.goal, w.folder, w.check, w.session_id,
                    w.state.as_str(), w.goes_on, w.note, w.branch, now
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Goes to another state, but only from one of `from`: the owner may have paused it meanwhile.
    pub(crate) async fn move_project_work(
        &self,
        project_id: &str,
        from: &'static [WorkState],
        to: WorkState,
        note: &str,
    ) -> Result<bool> {
        let (id, note) = (project_id.to_string(), note.to_string());
        self.with_conn(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now: Option<String> = tx
                .query_row(
                    "SELECT state FROM project_work WHERE project_id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(now) = now else { return Ok(false) };
            if !from.contains(&WorkState::parse(&now)?) {
                return Ok(false);
            }
            tx.execute(
                "UPDATE project_work SET state = ?2, note = ?3, updated_ms = ?4 WHERE project_id = ?1",
                params![id, to.as_str(), note, Utc::now().timestamp_millis()],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// Whether this process runs the work in a project. It takes over when the one before ended.
    pub(crate) async fn claim_project_work(&self, project_id: &str) -> Result<bool> {
        let id = project_id.to_string();
        let owners = Arc::clone(&self.subagent_owners);
        self.with_conn(move |conn| {
            // In memory, as in tests, nobody else can be there.
            let Some(me) = owners.claim() else {
                return Ok(true);
            };
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let owner: Option<String> = tx
                .query_row(
                    "SELECT owner_id FROM project_work WHERE project_id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if owner.as_deref() == Some(me) {
                return Ok(true);
            }
            if !owners.has_ended(owner.as_deref()) {
                return Ok(false);
            }
            tx.execute(
                "UPDATE project_work SET owner_id = ?2 WHERE project_id = ?1",
                params![id, me],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    pub async fn project_steps(&self, project_id: &str) -> Result<Vec<Step>> {
        let id = project_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {STEP}, notes_heard FROM project_steps WHERE project_id = ?1 ORDER BY pos"
            ))?;
            let mut rows = stmt.query(params![id])?;
            let mut steps = Vec::new();
            while let Some(r) = rows.next()? {
                steps.push(Step {
                    project_id: r.get(0)?,
                    id: r.get(1)?,
                    pos: r.get(2)?,
                    title: r.get(3)?,
                    detail: r.get(4)?,
                    needs: serde_json::from_str(&r.get::<_, String>(5)?)?,
                    changes: r.get(6)?,
                    taken: r.get(7)?,
                    state: StepState::parse(&r.get::<_, String>(8)?)?,
                    helper: r.get(9)?,
                    tries: r.get(10)?,
                    hint: r.get(11)?,
                    result: r.get(12)?,
                    problem: r.get(13)?,
                    files: serde_json::from_str(&r.get::<_, String>(14)?)?,
                    notes_heard: r.get(15)?,
                });
            }
            Ok(steps)
        })
        .await
    }

    pub(crate) async fn save_project_step(&self, step: &Step) -> Result<()> {
        let step = step.clone();
        self.with_conn(move |conn| write_step(conn, &step, Utc::now().timestamp_millis()))
            .await
    }

    /// A new plan. Steps that are over stay, because others can build on them, and so do to-dos the
    /// owner handed over.
    pub(crate) async fn replan_project(&self, project_id: &str, steps: Vec<Step>) -> Result<()> {
        let id = project_id.to_string();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM project_steps WHERE project_id = ?1 AND state NOT IN ('done', 'skipped') AND taken = 0",
                params![id],
            )?;
            let now = Utc::now().timestamp_millis();
            for step in &steps {
                write_step(&tx, step, now)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn add_work_note(
        &self,
        project_id: &str,
        step_id: &str,
        text: &str,
    ) -> Result<()> {
        let (id, step, text) = (
            project_id.to_string(),
            step_id.to_string(),
            text.to_string(),
        );
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO project_work_notes(project_id, step_id, text, at_ms) VALUES (?1, ?2, ?3, ?4)",
                params![id, step, text, Utc::now().timestamp_millis()],
            )?;
            Ok(())
        })
        .await
    }

    /// The helper of a step knows every note up to this one.
    pub(crate) async fn heard_notes(
        &self,
        project_id: &str,
        step_id: &str,
        last: i64,
    ) -> Result<()> {
        let (id, step) = (project_id.to_string(), step_id.to_string());
        self.with_conn(move |conn| {
            conn.execute(
                "UPDATE project_steps SET notes_heard = MAX(notes_heard, ?3)
                 WHERE project_id = ?1 AND step_id = ?2",
                params![id, step, last],
            )?;
            Ok(())
        })
        .await
    }

    /// The latest notes, the oldest of them first.
    pub async fn work_notes(&self, project_id: &str, limit: u32) -> Result<Vec<WorkNote>> {
        let id = project_id.to_string();
        self.with_conn(move |conn| {
            let mut notes = conn
                .prepare_cached(
                    "SELECT id, step_id, text, at_ms FROM project_work_notes
                     WHERE project_id = ?1 ORDER BY id DESC LIMIT ?2",
                )?
                .query_map(params![id, limit], |r| {
                    Ok(WorkNote {
                        id: r.get(0)?,
                        step: r.get(1)?,
                        text: r.get(2)?,
                        at_ms: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            notes.reverse();
            Ok(notes)
        })
        .await
    }
}
