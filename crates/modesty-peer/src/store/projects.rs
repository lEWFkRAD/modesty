//! Shared projects: the log of each project, who is in it, and what still has to be sent.
//!
//! See [`crate::project`] for how the log travels. Nothing here talks to the network:
//! [`PeerStore::next_project_send`] says what goes out next, and
//! [`PeerStore::project_sent`] records that it did.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use uuid::Uuid;

use super::blocked::NOT_BLOCKED;
use super::doors::{
    add_guest, forget_arrival, guest_is_too_busy, guest_may, is_guest, receive_link,
};
use super::{PeerContact, PeerStatus, PeerStore};
use crate::error::Result;
use crate::project::{
    part_count, ProjectChange, ProjectEvent, ProjectNote, RequestState, MAX_PROJECT_PEOPLE,
    PIECE_PART_BYTES,
};
use crate::sha256_hex;

/// Most log entries in one envelope, and their size. Quotes double when the log is wrapped.
const BATCH_EVENTS: usize = 100;
const BATCH_BYTES: usize = 80 * 1024;
/// A proposal that is not in the log after this long is sent again.
const PROPOSE_AGAIN_SECS: i64 = 3600;
/// A piece that has not arrived after this long is asked for again.
const WANT_AGAIN_SECS: i64 = 120;
const CATCH_UP_AGAIN_SECS: i64 = 30;
/// Most changes one person may add to one project in an hour.
pub(super) const MAX_HOURLY_CHANGES: u32 = 600;
/// Most pieces in one project.
const MAX_PROJECT_PIECES: u32 = 200;
/// Most projects one team has at a time.
const MAX_TEAM_PROJECTS: u32 = 100;

pub(super) const PROJECT_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS projects (
        project_id  TEXT PRIMARY KEY,
        title       TEXT NOT NULL,
        host        TEXT NOT NULL,
        state       TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        read_seq    INTEGER NOT NULL DEFAULT 0,
        caught_up_at INTEGER NOT NULL DEFAULT 0,
        room        INTEGER NOT NULL DEFAULT 0,
        team        TEXT,
        answers     INTEGER NOT NULL DEFAULT 1
    );

    CREATE TABLE IF NOT EXISTS project_members (
        project_id TEXT NOT NULL,
        member     TEXT NOT NULL,
        name       TEXT NOT NULL,
        state      TEXT NOT NULL,
        sent_seq   INTEGER NOT NULL DEFAULT 0,
        guest      INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (project_id, member)
    );

    CREATE TABLE IF NOT EXISTS project_events (
        project_id TEXT NOT NULL,
        seq        INTEGER NOT NULL,
        event_id   TEXT NOT NULL,
        author     TEXT NOT NULL,
        kind       TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        what       TEXT NOT NULL,
        PRIMARY KEY (project_id, seq),
        UNIQUE (project_id, event_id)
    );

    -- Own changes that are not in the log yet: drafts for the owner, and changes on their way.
    CREATE TABLE IF NOT EXISTS project_outgoing (
        event_id   TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        state      TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        sent_at    INTEGER NOT NULL DEFAULT 0,
        what       TEXT NOT NULL,
        about      TEXT
    );

    -- Pieces from others that wait for their content before they enter the log.
    CREATE TABLE IF NOT EXISTS project_waiting (
        event_id   TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        author     TEXT NOT NULL,
        blob       TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        what       TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS project_blobs (
        project_id TEXT NOT NULL,
        blob       TEXT NOT NULL,
        size       INTEGER NOT NULL,
        path       TEXT,
        wanted_at  INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (project_id, blob)
    );

    CREATE TABLE IF NOT EXISTS project_blob_parts (
        project_id TEXT NOT NULL,
        blob       TEXT NOT NULL,
        idx        INTEGER NOT NULL,
        data       BLOB NOT NULL,
        PRIMARY KEY (project_id, blob, idx)
    );

    CREATE TABLE IF NOT EXISTS project_blob_sends (
        project_id TEXT NOT NULL,
        blob       TEXT NOT NULL,
        to_peer    TEXT NOT NULL,
        next_idx   INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (project_id, blob, to_peer)
    );

    CREATE TABLE IF NOT EXISTS project_notes (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        project_id TEXT NOT NULL,
        to_peer    TEXT NOT NULL,
        note       TEXT NOT NULL
    );

    -- Which project an invite link leads to, on the side that made the link.
    CREATE TABLE IF NOT EXISTS project_links (
        inv_hash   TEXT PRIMARY KEY,
        project_id TEXT NOT NULL
    );

    -- People whose project link was used here: their next invitation is accepted by itself.
    CREATE TABLE IF NOT EXISTS project_expected (
        peer_id TEXT PRIMARY KEY,
        until   INTEGER NOT NULL
    );
";

const PROJECT_COLUMNS: &str =
    "project_id, title, host, state, created_at, read_seq, room, team, answers, pair";

/// Projects had no team at first, nobody in them was a guest, and nobody could be tagged.
pub(super) fn add_new_columns(conn: &Connection) -> Result<()> {
    for (table, column, kind) in [
        ("projects", "team", "TEXT"),
        ("project_members", "guest", "INTEGER NOT NULL DEFAULT 0"),
        ("projects", "answers", "INTEGER NOT NULL DEFAULT 1"),
        ("project_outgoing", "about", "TEXT"),
        ("projects", "pair", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        let has_it = || -> Result<bool> {
            Ok(conn.query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info(?1) WHERE name = ?2",
                params![table, column],
                |r| r.get(0),
            )?)
        };
        if has_it()? {
            continue;
        }
        match conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}")) {
            // Another connection can be faster.
            Err(e) if !has_it()? => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectState {
    /// Someone asked the owner to join; no answer yet.
    Invited,
    /// The owner said yes and the log is on its way.
    Joining,
    Active,
    Left,
}

impl ProjectState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invited => "invited",
            Self::Joining => "joining",
            Self::Active => "active",
            Self::Left => "left",
        }
    }

    fn read(raw: &str) -> Self {
        match raw {
            "invited" => Self::Invited,
            "joining" => Self::Joining,
            "active" => Self::Active,
            _ => Self::Left,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub project_id: String,
    pub title: String,
    /// Who keeps the log: the person who started the project.
    pub host: String,
    pub state: ProjectState,
    pub created_at: i64,
    pub read_seq: i64,
    /// A team instead of a project.
    pub room: bool,
    /// The team this project belongs to.
    pub team: Option<String>,
    /// Whether the owner's Modesty answers when somebody else tags it. In a project of a team
    /// that of the team counts, see [`PeerStore::modesty_answers`].
    pub answers: bool,
    /// The way files travel between the owner and one person. It is in no list: what is in it
    /// shows in the conversation with that person.
    pub pair: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMember {
    pub id: String,
    pub name: String,
    /// `false` while an invitation is open.
    pub joined: bool,
    /// In a browser, without a Modesty of their own.
    pub guest: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTodo {
    pub todo: String,
    pub text: String,
    pub who: Option<String>,
    pub done: bool,
}

/// Something one person asked another to have done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRequest {
    pub request: String,
    pub from: String,
    pub who: String,
    pub text: String,
    pub state: RequestState,
    pub note: Option<String>,
    pub created_at: i64,
}

/// An own change that is not in the log yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectOutgoing {
    pub event_id: String,
    pub project_id: String,
    /// Waits for the owner's yes.
    pub draft: bool,
    pub created_at: i64,
    pub what: ProjectChange,
    /// The message this draft answers, by its event id.
    pub about: Option<String>,
}

/// What came of a note from a contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectNews {
    Invited,
    Joined {
        name: String,
    },
    /// Somebody in the project wants the link that lets people in.
    LinkWanted,
    /// New log entries by other people.
    Events(Vec<ProjectEvent>),
    /// All parts of a piece are here. The caller stores the file and calls
    /// [`PeerStore::blob_ready`].
    Blob {
        blob: String,
        name: String,
        bytes: Vec<u8>,
    },
    /// Nothing the owner needs to hear about.
    Quiet,
}

/// Something to send, and to whom.
#[derive(Debug, Clone)]
pub struct ProjectSend {
    pub to: PeerContact,
    pub project_id: String,
    pub note: ProjectNote,
    /// The file and the first byte of the part that goes with [`ProjectNote::Part`].
    pub part: Option<(String, u64)>,
    done: Done,
}

#[derive(Debug, Clone)]
enum Done {
    Note(i64),
    Events(i64),
    Proposed(String),
    Part { blob: String, next: u32, count: u32 },
}

pub(super) fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

impl PeerStore {
    pub(super) fn write_tx(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.conn,
            TransactionBehavior::Immediate,
        )?)
    }

    // ---- Reading ----

    pub fn get_project(&self, project_id: &str) -> Result<Option<Project>> {
        get_project(&self.conn, project_id)
    }

    /// Projects the owner is in or was asked to join.
    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {PROJECT_COLUMNS} FROM projects
             WHERE state <> 'left' AND pair = 0 ORDER BY created_at DESC"
        ))?;
        let rows = stmt.query_map([], row_to_project)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Where the files between the owner and this person are, the oldest first. Mostly one;
    /// two when both sent their first file at the same moment.
    pub fn pair_projects(&self, me: &str, peer_id: &str) -> Result<Vec<Project>> {
        pair_projects(&self.conn, me, peer_id)
    }

    /// The place to put a file for this person, made and offered to them when there is none.
    pub fn pair_project_with(
        &self,
        me: &str,
        my_name: &str,
        contact: &PeerContact,
        now: i64,
    ) -> Result<Project> {
        let tx = self.write_tx()?;
        let there = pair_projects(&tx, me, &contact.peer_id)?;
        // One of their own first: its log is here, so a file is on its way at once.
        let known = there
            .iter()
            .find(|p| p.host == me && p.state == ProjectState::Active)
            .or_else(|| there.iter().find(|p| p.state == ProjectState::Active));
        if let Some(project) = known {
            return Ok(project.clone());
        }
        let project = Project {
            project_id: new_id(),
            title: PAIR_TITLE.to_string(),
            host: me.to_string(),
            state: ProjectState::Active,
            created_at: now,
            read_seq: 0,
            room: false,
            team: None,
            answers: false,
            pair: true,
        };
        insert_own_project(&tx, &project, my_name)?;
        ask_in(&tx, &project, &contact.peer_id, &contact.display_name)?;
        tx.commit()?;
        Ok(project)
    }

    /// Files of this person that the owner has not seen yet.
    pub fn pair_unread(&self, me: &str, peer_id: &str) -> Result<u32> {
        let mut unread = 0;
        for p in pair_projects(&self.conn, me, peer_id)? {
            unread += self.project_unread(&p.project_id, me)?;
        }
        Ok(unread)
    }

    /// The owner saw the files of this person.
    pub fn mark_pair_read(&self, me: &str, peer_id: &str) -> Result<()> {
        for p in pair_projects(&self.conn, me, peer_id)? {
            read_up_to(
                &self.conn,
                &p.project_id,
                last_seq(&self.conn, &p.project_id)?,
            )?;
        }
        Ok(())
    }

    /// The projects of a team that the owner is in, the newest first.
    pub fn team_projects(&self, team: &str) -> Result<Vec<Project>> {
        team_projects(&self.conn, team)
    }

    /// People in the project and people with an open invitation, the longest there first.
    pub fn project_members(&self, project_id: &str) -> Result<Vec<ProjectMember>> {
        let mut stmt = self.conn.prepare(
            "SELECT member, name, state, guest FROM project_members
             WHERE project_id = ?1 AND state <> 'left' ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(ProjectMember {
                id: r.get(0)?,
                name: r.get(1)?,
                joined: r.get::<_, String>(2)? == "active",
                guest: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The names of everyone who ever was in the project, so old messages keep their author.
    pub fn project_names(&self, project_id: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT member, name FROM project_members WHERE project_id = ?1")?;
        let rows = stmt.query_map(params![project_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The last `limit` entries that belong in the conversation: messages, pieces, people
    /// coming and going, and a new title.
    pub fn project_talk(&self, project_id: &str, limit: usize) -> Result<Vec<ProjectEvent>> {
        let mut events = self.read_events(
            &format!(
                "SELECT seq, event_id, author, created_at, what FROM project_events e
                 WHERE project_id = ?1
                   AND kind NOT IN ('todo_add', 'todo_set', 'request_set', 'unknown')
                   AND (kind IN ('joined', 'left') OR {NOT_BLOCKED})
                 ORDER BY seq DESC LIMIT ?2"
            ),
            params![project_id, i64::try_from(limit).unwrap_or(i64::MAX)],
        )?;
        events.reverse();
        Ok(events)
    }

    /// The newest pieces, the latest first.
    pub fn project_pieces(&self, project_id: &str, limit: u32) -> Result<Vec<ProjectEvent>> {
        self.read_events(
            &format!(
                "SELECT seq, event_id, author, created_at, what FROM project_events e
                 WHERE project_id = ?1 AND kind = 'piece' AND {NOT_BLOCKED}
                 ORDER BY seq DESC LIMIT ?2"
            ),
            params![project_id, limit],
        )
    }

    /// The file of the newest picture that is here already: the face of a project in a list.
    pub fn project_picture(&self, project_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT b.path FROM project_events e
                     JOIN project_blobs b
                       ON b.project_id = e.project_id AND b.blob = json_extract(e.what, '$.blob')
                     WHERE e.project_id = ?1 AND e.kind = 'piece' AND b.path IS NOT NULL
                       AND json_extract(e.what, '$.mime') LIKE 'image/%'
                       AND json_extract(e.what, '$.mime') <> 'image/svg+xml'
                       AND {NOT_BLOCKED}
                     ORDER BY e.seq DESC LIMIT 1"
                ),
                params![project_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The to-do list as it stands, own changes that are still on their way included. Without
    /// what a blocked person put on it; what they ticked off is still done.
    pub fn project_todos(&self, project_id: &str) -> Result<Vec<ProjectTodo>> {
        let blocked = self.blocked_ids()?;
        let changes = self
            .read_events(
                "SELECT seq, event_id, author, created_at, what FROM project_events
                 WHERE project_id = ?1 AND kind IN ('todo_add', 'todo_set') ORDER BY seq",
                params![project_id],
            )?
            .into_iter()
            .filter_map(|e| match e.what {
                ProjectChange::TodoAdd { .. } if blocked.contains(&e.author) => None,
                ProjectChange::TodoSet {
                    todo,
                    done,
                    who,
                    removed,
                    ..
                } if blocked.contains(&e.author) => Some(ProjectChange::TodoSet {
                    todo,
                    done,
                    text: None,
                    who,
                    removed,
                }),
                what => Some(what),
            })
            .chain(
                self.project_outgoing(Some(project_id))?
                    .into_iter()
                    .filter(|o| !o.draft)
                    .map(|o| o.what),
            );
        let mut list: Vec<ProjectTodo> = Vec::new();
        for change in changes {
            match change {
                ProjectChange::TodoAdd { todo, text, who }
                    if !list.iter().any(|t| t.todo == todo) =>
                {
                    list.push(ProjectTodo {
                        todo,
                        text,
                        who: who.filter(|w| !w.is_empty()),
                        done: false,
                    });
                }
                ProjectChange::TodoSet {
                    todo,
                    done,
                    text,
                    who,
                    removed,
                } => {
                    if removed {
                        list.retain(|t| t.todo != todo);
                    } else if let Some(item) = list.iter_mut().find(|t| t.todo == todo) {
                        item.done = done.unwrap_or(item.done);
                        if let Some(text) = text {
                            item.text = text;
                        }
                        if let Some(who) = who {
                            item.who = Some(who).filter(|w| !w.is_empty());
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(list)
    }

    /// What people in the project asked each other to have done, oldest first. Nothing a
    /// blocked person asked or wrote.
    pub fn project_requests(&self, project_id: &str) -> Result<Vec<ProjectRequest>> {
        let blocked = self.blocked_ids()?;
        let events = self.read_events(
            "SELECT seq, event_id, author, created_at, what FROM project_events
             WHERE project_id = ?1 AND kind IN ('request', 'request_set') ORDER BY seq",
            params![project_id],
        )?;
        let mut list: Vec<ProjectRequest> = Vec::new();
        for event in events {
            match event.what {
                ProjectChange::Request { request, text, who }
                    if !blocked.contains(&event.author)
                        && !list.iter().any(|r| r.request == request) =>
                {
                    list.push(ProjectRequest {
                        request,
                        from: event.author,
                        who,
                        text,
                        state: RequestState::Open,
                        note: None,
                        created_at: event.created_at,
                    });
                }
                ProjectChange::RequestSet {
                    request,
                    state,
                    note,
                } => {
                    // Only the person who was asked can answer.
                    if let Some(item) = list
                        .iter_mut()
                        .find(|r| r.request == request && r.who == event.author)
                    {
                        item.state = state;
                        item.note = note
                            .filter(|_| !blocked.contains(&event.author))
                            .or(item.note.take());
                    }
                }
                _ => {}
            }
        }
        Ok(list)
    }

    /// Own changes that are not in the log yet, oldest first. Of one project, or of all.
    pub fn project_outgoing(&self, project_id: Option<&str>) -> Result<Vec<ProjectOutgoing>> {
        let mut stmt = self.conn.prepare(
            "SELECT event_id, project_id, state, created_at, what, about FROM project_outgoing
             WHERE ?1 IS NULL OR project_id = ?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        rows.map(|row| {
            let (event_id, project_id, state, created_at, what, about) = row?;
            Ok(ProjectOutgoing {
                event_id,
                project_id,
                draft: state == "draft",
                created_at,
                what: serde_json::from_str(&what)?,
                about,
            })
        })
        .collect()
    }

    /// What people wrote since the owner last looked, the newest first. Not what was there
    /// before the owner came in, and not what a Modesty wrote.
    pub fn project_unread_messages(&self, project_id: &str, me: &str) -> Result<Vec<ProjectEvent>> {
        self.read_events(
            &format!(
                "SELECT e.seq, e.event_id, e.author, e.created_at, e.what
                 FROM project_events e JOIN projects p USING (project_id)
                 WHERE e.project_id = ?1 AND e.kind = 'message' AND e.author <> ?2
                   AND e.seq > p.read_seq
                   AND e.seq > (SELECT MAX(j.seq) FROM project_events j
                                WHERE j.project_id = ?1 AND j.kind = 'joined'
                                  AND json_extract(j.what, '$.member') = ?2)
                   AND json_extract(e.what, '$.by_modesty') IS NOT 1
                   AND {NOT_BLOCKED}
                 ORDER BY e.seq DESC LIMIT 200"
            ),
            params![project_id, me],
        )
    }

    /// One entry of a project, by its event id.
    pub fn project_entry(&self, project_id: &str, event_id: &str) -> Result<Option<ProjectEvent>> {
        entry(&self.conn, project_id, event_id)
    }

    /// Whether the owner's Modesty answers here when somebody else tags it. A team decides for
    /// its projects.
    pub fn modesty_answers(&self, project: &Project) -> Result<bool> {
        let team = match &project.team {
            Some(team) => self.get_project(team)?,
            None => None,
        };
        Ok(team.as_ref().unwrap_or(project).answers)
    }

    /// Lets the owner's Modesty answer other people here, or not.
    pub fn set_modesty_answers(&self, project_id: &str, on: bool) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE projects SET answers = ?2 WHERE project_id = ?1 AND state <> 'left'",
            params![project_id, on],
        )? > 0)
    }

    /// Whether the owner wrote something here after this message.
    pub fn owner_wrote_after(&self, me: &str, project_id: &str, event_id: &str) -> Result<bool> {
        wrote_after(&self.conn, me, project_id, event_id)
    }

    /// What others wrote, shared or put on the list since the owner last looked.
    pub fn project_unread(&self, project_id: &str, me: &str) -> Result<u32> {
        Ok(self.conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM project_events e JOIN projects p USING (project_id)
                 WHERE e.project_id = ?1 AND e.seq > p.read_seq AND e.author <> ?2
                   AND e.kind IN ('message', 'piece', 'todo_add', 'request', 'started')
                   AND {NOT_BLOCKED}"
            ),
            params![project_id, me],
            |r| r.get(0),
        )?)
    }

    /// The newest entry a person would call news, for the line under the project's name.
    pub fn project_last(&self, project_id: &str) -> Result<Option<ProjectEvent>> {
        Ok(self
            .read_events(
                &format!(
                    "SELECT seq, event_id, author, created_at, what FROM project_events e
                     WHERE project_id = ?1
                       AND kind IN ('message', 'piece', 'todo_add', 'request', 'joined', 'started')
                       AND (kind = 'joined' OR {NOT_BLOCKED})
                     ORDER BY seq DESC LIMIT 1"
                ),
                params![project_id],
            )?
            .pop())
    }

    pub fn project_last_seq(&self, project_id: &str) -> Result<i64> {
        last_seq(&self.conn, project_id)
    }

    /// Where the content of a piece is kept, once it is here.
    pub fn blob_path(&self, project_id: &str, blob: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT path FROM project_blobs WHERE project_id = ?1 AND blob = ?2",
                params![project_id, blob],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    fn read_events(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<ProjectEvent>> {
        read_events(&self.conn, sql, args)
    }

    // ---- The owner's side ----

    pub fn create_project(
        &self,
        me: &str,
        my_name: &str,
        title: &str,
        room: bool,
        now: i64,
    ) -> Result<Project> {
        let project = Project {
            project_id: new_id(),
            title: title.to_string(),
            host: me.to_string(),
            state: ProjectState::Active,
            created_at: now,
            read_seq: 0,
            room,
            team: None,
            answers: true,
            pair: false,
        };
        let tx = self.write_tx()?;
        insert_own_project(&tx, &project, my_name)?;
        tx.commit()?;
        Ok(project)
    }

    /// Adds an own change. The one who keeps the log adds it at once; the others send it there.
    /// A draft waits until [`Self::send_project_draft`]. Returns the event id, or `None` when
    /// the owner is not in this project.
    pub fn project_change(
        &self,
        me: &str,
        project_id: &str,
        what: &ProjectChange,
        draft: bool,
        now: i64,
    ) -> Result<Option<String>> {
        let event_id = new_id();
        let tx = self.write_tx()?;
        let Some(project) = active(&tx, project_id)? else {
            return Ok(None);
        };
        if draft || project.host != me {
            tx.execute(
                "INSERT INTO project_outgoing (event_id, project_id, state, created_at, what)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    event_id,
                    project_id,
                    if draft { "draft" } else { "queued" },
                    now,
                    serde_json::to_string(what)?
                ],
            )?;
        } else if matches!(what, ProjectChange::Started { .. }) {
            if start_in_team(&tx, &project, &event_id, me, now, what)?.is_none() {
                return Ok(None);
            }
        } else {
            append(&tx, project_id, &event_id, me, now, what)?;
        }
        tx.commit()?;
        Ok(Some(event_id))
    }

    /// Keeps an answer to somebody's question until the owner says yes to it. `None` when the
    /// owner wrote something meanwhile, or has a draft for this question already.
    pub fn save_answer_draft(
        &self,
        me: &str,
        project_id: &str,
        what: &ProjectChange,
        about: &str,
        now: i64,
    ) -> Result<Option<String>> {
        let event_id = new_id();
        let tx = self.write_tx()?;
        let has_one: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_outgoing WHERE project_id = ?1 AND about = ?2)",
            params![project_id, about],
            |r| r.get(0),
        )?;
        if has_one || active(&tx, project_id)?.is_none() || wrote_after(&tx, me, project_id, about)?
        {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO project_outgoing (event_id, project_id, state, created_at, what, about)
             VALUES (?1, ?2, 'draft', ?3, ?4, ?5)",
            params![
                event_id,
                project_id,
                now,
                serde_json::to_string(what)?,
                about
            ],
        )?;
        tx.commit()?;
        Ok(Some(event_id))
    }

    /// The owner answered in their own words: what Modesty wrote for them is not needed.
    pub fn drop_answer_drafts(&self, project_id: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM project_outgoing
             WHERE project_id = ?1 AND state = 'draft' AND about IS NOT NULL",
            params![project_id],
        )?)
    }

    /// Sends a draft the owner said yes to, with the owner's wording if they changed it. When
    /// it answers a question, the owner has seen everything up to that.
    pub fn send_project_draft(
        &self,
        me: &str,
        event_id: &str,
        text: Option<&str>,
        now: i64,
    ) -> Result<Option<String>> {
        let tx = self.write_tx()?;
        let Some((project_id, raw, about)) = tx
            .query_row(
                "DELETE FROM project_outgoing WHERE event_id = ?1 AND state = 'draft'
                 RETURNING project_id, what, about",
                params![event_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        let mut what: ProjectChange = serde_json::from_str(&raw)?;
        if let (
            Some(new),
            ProjectChange::Message { text, .. } | ProjectChange::TodoAdd { text, .. },
        ) = (text, &mut what)
        {
            *text = new.to_string();
        }
        what.check()?;
        let Some(project) = active(&tx, &project_id)? else {
            return Ok(None);
        };
        let question = match about {
            Some(about) => entry(&tx, &project_id, &about)?,
            None => None,
        };
        if let Some(question) = question {
            read_up_to(&tx, &project_id, question.seq)?;
        }
        if project.host == me {
            append(&tx, &project_id, event_id, me, now, &what)?;
        } else {
            tx.execute(
                "INSERT INTO project_outgoing (event_id, project_id, state, created_at, what)
                 VALUES (?1, ?2, 'queued', ?3, ?4)",
                params![event_id, project_id, now, serde_json::to_string(&what)?],
            )?;
        }
        tx.commit()?;
        Ok(Some(project_id))
    }

    pub fn drop_project_draft(&self, event_id: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM project_outgoing WHERE event_id = ?1 AND state = 'draft'",
            params![event_id],
        )? > 0)
    }

    /// Marks everything up to `seq` as seen. Never moves backwards.
    pub fn mark_project_read(&self, project_id: &str, seq: i64) -> Result<bool> {
        read_up_to(&self.conn, project_id, seq)
    }

    pub fn rename_project(
        &self,
        me: &str,
        project_id: &str,
        title: &str,
        now: i64,
    ) -> Result<bool> {
        let tx = self.write_tx()?;
        if active(&tx, project_id)?.is_none_or(|p| p.host != me) {
            return Ok(false);
        }
        let what = ProjectChange::Renamed {
            title: title.to_string(),
        };
        append(&tx, project_id, &new_id(), me, now, &what)?;
        tx.commit()?;
        Ok(true)
    }

    /// Asks a contact to join. Only the one who started the project can. Returns `false` when
    /// that is not the owner, or the project is full.
    pub fn invite_to_project(
        &self,
        me: &str,
        project_id: &str,
        contact: &PeerContact,
    ) -> Result<bool> {
        let tx = self.write_tx()?;
        let Some(project) = active(&tx, project_id)?.filter(|p| p.host == me) else {
            return Ok(false);
        };
        if is_guest(&tx, &contact.peer_id)? {
            return Ok(false);
        }
        let asked = ask_in(&tx, &project, &contact.peer_id, &contact.display_name)?;
        tx.commit()?;
        Ok(asked)
    }

    /// The owner's yes or no to an invitation.
    pub fn answer_invitation(&self, project_id: &str, yes: bool) -> Result<bool> {
        let tx = self.write_tx()?;
        let done = answer_invitation(&tx, project_id, yes)?;
        tx.commit()?;
        Ok(done)
    }

    /// The owner goes. When it is their own project, it ends for everybody. A team takes its
    /// projects with it. The log stays on this computer, but the project is not shown any more.
    pub fn leave_project(&self, me: &str, project_id: &str) -> Result<bool> {
        let tx = self.write_tx()?;
        let Some(project) = get_project(&tx, project_id)?.filter(|p| p.state != ProjectState::Left)
        else {
            return Ok(false);
        };
        for p in team_projects(&tx, project_id)?
            .iter()
            .chain(std::iter::once(&project))
        {
            if p.host != me {
                queue_note(&tx, &p.project_id, &p.host, &ProjectNote::Leave)?;
                continue;
            }
            let mut stmt = tx.prepare(
                "SELECT member FROM project_members
                 WHERE project_id = ?1 AND state <> 'left' AND member <> ?2",
            )?;
            let others = stmt
                .query_map(params![p.project_id, me], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for member in others {
                queue_note(&tx, &p.project_id, &member, &ProjectNote::Removed)?;
            }
        }
        end_project(&tx, project_id)?;
        tx.commit()?;
        Ok(true)
    }

    /// Takes a contact who was removed or blocked out of all projects.
    pub(super) fn drop_from_projects(tx: &Connection, peer_id: &str, now: i64) -> Result<()> {
        let ids = |sql: &str| -> Result<Vec<String>> {
            let mut stmt = tx.prepare(sql)?;
            let rows = stmt.query_map(params![peer_id], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        for project_id in ids("SELECT project_id FROM projects WHERE host = ?1")? {
            end_project(tx, &project_id)?;
        }
        for project_id in ids(
            "SELECT m.project_id FROM project_members m JOIN projects p USING (project_id)
             WHERE m.member = ?1 AND m.state <> 'left' AND p.host <> ?1",
        )? {
            // Only the one who keeps the log can write in it; elsewhere the person stays listed.
            let host_is_me: bool = tx.query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM peer_contacts WHERE peer_id = p.host)
                 FROM projects p WHERE project_id = ?1",
                params![project_id],
                |r| r.get(0),
            )?;
            if host_is_me {
                member_leaves(tx, &project_id, peer_id, now)?;
            }
        }
        for table in ["project_notes", "project_blob_sends"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE to_peer = ?1"),
                params![peer_id],
            )?;
        }
        tx.execute(
            "DELETE FROM project_expected WHERE peer_id = ?1",
            params![peer_id],
        )?;
        Ok(())
    }

    // ---- Invite links ----

    /// Remembers which project an invite link leads to.
    pub fn link_invite_to_project(&self, inv: &str, project_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO project_links (inv_hash, project_id) VALUES (?1, ?2)",
            params![sha256_hex(inv.as_bytes()), project_id],
        )?;
        Ok(())
    }

    pub fn project_of_invite(&self, inv: &str) -> Result<Option<Project>> {
        let project_id: Option<String> = self
            .conn
            .query_row(
                "SELECT project_id FROM project_links WHERE inv_hash = ?1",
                params![sha256_hex(inv.as_bytes())],
                |r| r.get(0),
            )
            .optional()?;
        project_id.map_or(Ok(None), |id| active(&self.conn, &id))
    }

    /// The owner opened this contact's project link, so they already said yes.
    pub fn expect_project_from(&self, peer_id: &str, until: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO project_expected (peer_id, until) VALUES (?1, ?2)",
            params![peer_id, until],
        )?;
        Ok(())
    }

    // ---- Notes from contacts ----

    /// Handles a note from an active contact. Who may do what is decided here:
    /// only the one who keeps the log can send it, only people in the project can add to it,
    /// and the author of a change is whoever sent it, whatever the note says.
    pub fn project_note(
        &self,
        me: &str,
        from: &PeerContact,
        project_id: &str,
        note: ProjectNote,
        part: Vec<u8>,
        now: i64,
    ) -> Result<ProjectNews> {
        let tx = self.write_tx()?;
        let news = handle_note(&tx, me, from, project_id, note, part, now)?;
        tx.commit()?;
        Ok(news)
    }

    /// The file of a piece is stored at `path`. Pieces that waited for it enter the log.
    /// Returns the new log entries by others.
    pub fn blob_ready(
        &self,
        project_id: &str,
        blob: &str,
        size: u64,
        path: &str,
    ) -> Result<Vec<ProjectEvent>> {
        let tx = self.write_tx()?;
        tx.execute(
            "INSERT INTO project_blobs (project_id, blob, size, path) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET path = excluded.path",
            params![
                project_id,
                blob,
                i64::try_from(size).unwrap_or(i64::MAX),
                path
            ],
        )?;
        tx.execute(
            "DELETE FROM project_blob_parts WHERE project_id = ?1 AND blob = ?2",
            params![project_id, blob],
        )?;
        let waiting = {
            let mut stmt = tx.prepare(
                "DELETE FROM project_waiting WHERE project_id = ?1 AND blob = ?2
                 RETURNING event_id, author, created_at, what",
            )?;
            let rows = stmt.query_map(params![project_id, blob], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut events = Vec::new();
        for (event_id, author, created_at, what) in waiting {
            let what = serde_json::from_str(&what)?;
            events.extend(append(
                &tx, project_id, &event_id, &author, created_at, &what,
            )?);
        }
        tx.commit()?;
        Ok(events)
    }

    // ---- Sending ----

    /// Asks everyone who keeps a log for what is missing. Called once at the start, because the
    /// relay drops what was not collected for a week.
    pub fn catch_up_projects(&self, me: &str) -> Result<()> {
        let tx = self.write_tx()?;
        let mut stmt = tx.prepare(
            "SELECT project_id, host FROM projects
             WHERE state IN ('joining', 'active') AND host <> ?1",
        )?;
        let list = stmt
            .query_map(params![me], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        drop(stmt);
        for (project_id, host) in list {
            let after = last_seq(&tx, &project_id)?;
            queue_note(&tx, &project_id, &host, &ProjectNote::CatchUp { after })?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The next thing to send to anyone not in `skip`. Words go before pieces, so a large
    /// picture never holds up a message.
    pub fn next_project_send(
        &self,
        me: &str,
        skip: &HashSet<String>,
        now: i64,
    ) -> Result<Option<ProjectSend>> {
        self.ask_for_missing_blobs(me, now)?;
        for find in [
            Self::next_note,
            Self::next_events,
            Self::next_proposal,
            Self::next_part,
        ] {
            if let Some(send) = find(self, me, skip, now)? {
                return Ok(Some(send));
            }
        }
        Ok(None)
    }

    fn reachable(&self, peer_id: &str, skip: &HashSet<String>) -> Result<Option<PeerContact>> {
        if skip.contains(peer_id) {
            return Ok(None);
        }
        Ok(self
            .contact_in_teams(peer_id)?
            .filter(|c| c.status == PeerStatus::Active))
    }

    fn next_note(
        &self,
        _me: &str,
        skip: &HashSet<String>,
        _now: i64,
    ) -> Result<Option<ProjectSend>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, project_id, to_peer, note FROM project_notes ORDER BY id")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let to_peer: String = r.get(2)?;
            let Some(to) = self.reachable(&to_peer, skip)? else {
                continue;
            };
            let raw: String = r.get(3)?;
            return Ok(Some(ProjectSend {
                to,
                project_id: r.get(1)?,
                note: serde_json::from_str(&raw)?,
                part: None,
                done: Done::Note(r.get(0)?),
            }));
        }
        Ok(None)
    }

    fn next_events(
        &self,
        me: &str,
        skip: &HashSet<String>,
        now: i64,
    ) -> Result<Option<ProjectSend>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.project_id, m.member, m.sent_seq
             FROM project_members m JOIN projects p USING (project_id)
             WHERE p.host = ?1 AND p.state = 'active' AND m.state = 'active' AND m.member <> ?1
               AND m.sent_seq < (SELECT MAX(seq) FROM project_events e
                                 WHERE e.project_id = m.project_id)
             ORDER BY m.rowid",
        )?;
        let mut rows = stmt.query(params![me])?;
        while let Some(r) = rows.next()? {
            let (project_id, member, after): (String, String, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?);
            let Some(to) = self.reachable(&member, skip)? else {
                continue;
            };
            if !self.is_awake(&to, now)? {
                continue;
            }
            let mut events = self.read_events(
                "SELECT seq, event_id, author, created_at, what FROM project_events
                 WHERE project_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
                params![project_id, after, BATCH_EVENTS as i64],
            )?;
            let mut bytes = 0;
            let mut fits = 0;
            for event in &events {
                bytes += serde_json::to_string(event)?.len();
                if fits > 0 && bytes > BATCH_BYTES {
                    break;
                }
                fits += 1;
            }
            events.truncate(fits);
            let up_to = events.last().map_or(after, |e| e.seq);
            return Ok(Some(ProjectSend {
                to,
                project_id,
                note: ProjectNote::Events { after, events },
                part: None,
                done: Done::Events(up_to),
            }));
        }
        Ok(None)
    }

    fn next_proposal(
        &self,
        me: &str,
        skip: &HashSet<String>,
        now: i64,
    ) -> Result<Option<ProjectSend>> {
        let mut stmt = self.conn.prepare(
            "SELECT o.event_id, o.project_id, o.created_at, o.what, p.host
             FROM project_outgoing o JOIN projects p USING (project_id)
             WHERE p.state = 'active' AND p.host <> ?1
               AND (o.state = 'queued' OR (o.state = 'sent' AND o.sent_at < ?2))
             ORDER BY o.rowid",
        )?;
        let mut rows = stmt.query(params![me, now - PROPOSE_AGAIN_SECS])?;
        while let Some(r) = rows.next()? {
            let host: String = r.get(4)?;
            let Some(to) = self.reachable(&host, skip)? else {
                continue;
            };
            let event_id: String = r.get(0)?;
            let raw: String = r.get(3)?;
            return Ok(Some(ProjectSend {
                to,
                project_id: r.get(1)?,
                note: ProjectNote::Propose {
                    event_id: event_id.clone(),
                    created_at: r.get(2)?,
                    what: serde_json::from_str(&raw)?,
                },
                part: None,
                done: Done::Proposed(event_id),
            }));
        }
        Ok(None)
    }

    fn next_part(
        &self,
        _me: &str,
        skip: &HashSet<String>,
        now: i64,
    ) -> Result<Option<ProjectSend>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.project_id, s.blob, s.to_peer, s.next_idx, b.size, b.path
             FROM project_blob_sends s JOIN project_blobs b USING (project_id, blob)
             WHERE b.path IS NOT NULL ORDER BY s.rowid",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let to_peer: String = r.get(2)?;
            let Some(to) = self.reachable(&to_peer, skip)? else {
                continue;
            };
            if !self.is_awake(&to, now)? {
                continue;
            }
            let blob: String = r.get(1)?;
            let index: u32 = r.get(3)?;
            let size: i64 = r.get(4)?;
            let count = part_count(u64::try_from(size).unwrap_or(0));
            return Ok(Some(ProjectSend {
                to,
                project_id: r.get(0)?,
                note: ProjectNote::Part {
                    blob: blob.clone(),
                    index,
                    count,
                },
                part: Some((r.get(5)?, u64::from(index) * PIECE_PART_BYTES as u64)),
                done: Done::Part {
                    blob,
                    next: index + 1,
                    count,
                },
            }));
        }
        Ok(None)
    }

    /// Records that the relay took a [`ProjectSend`].
    pub fn project_sent(&self, send: &ProjectSend, now: i64) -> Result<()> {
        let (project_id, to) = (&send.project_id, &send.to.peer_id);
        let tx = self.write_tx()?;
        match &send.done {
            Done::Note(id) => {
                tx.execute("DELETE FROM project_notes WHERE id = ?1", params![id])?;
            }
            Done::Events(up_to) => {
                // The other side may have asked for older entries while this was on its way.
                let after = match &send.note {
                    ProjectNote::Events { after, .. } => *after,
                    _ => 0,
                };
                tx.execute(
                    "UPDATE project_members SET sent_seq = ?3
                     WHERE project_id = ?1 AND member = ?2 AND sent_seq = ?4",
                    params![project_id, to, up_to, after],
                )?;
            }
            Done::Proposed(event_id) => {
                tx.execute(
                    "UPDATE project_outgoing SET state = 'sent', sent_at = ?2
                     WHERE event_id = ?1 AND state <> 'draft'",
                    params![event_id, now],
                )?;
                if let ProjectNote::Propose {
                    what: ProjectChange::Piece { blob, .. },
                    ..
                } = &send.note
                {
                    queue_blob(&tx, project_id, blob, to)?;
                }
            }
            Done::Part { blob, next, count } => {
                if next < count {
                    tx.execute(
                        "UPDATE project_blob_sends SET next_idx = ?4
                         WHERE project_id = ?1 AND blob = ?2 AND to_peer = ?3",
                        params![project_id, blob, to, next],
                    )?;
                } else {
                    drop_blob_send(&tx, project_id, blob, to)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The relay will never take this one, or the file behind it is gone.
    pub fn project_send_failed_for_good(&self, send: &ProjectSend, now: i64) -> Result<()> {
        match &send.done {
            Done::Part { blob, .. } => {
                drop_blob_send(&self.conn, &send.project_id, blob, &send.to.peer_id)
            }
            _ => self.project_sent(send, now),
        }
    }

    fn ask_for_missing_blobs(&self, me: &str, now: i64) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT b.project_id, b.blob,
                    CASE WHEN p.host = ?1
                         THEN (SELECT w.author FROM project_waiting w
                               WHERE w.project_id = b.project_id AND w.blob = b.blob LIMIT 1)
                         ELSE p.host END
             FROM project_blobs b JOIN projects p USING (project_id)
             WHERE b.path IS NULL AND b.wanted_at < ?2 AND p.state = 'active'",
        )?;
        let missing = stmt
            .query_map(params![me, now - WANT_AGAIN_SECS], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<(String, String, Option<String>)>>>()?;
        for (project_id, blob, from) in missing {
            self.conn.execute(
                "UPDATE project_blobs SET wanted_at = ?3 WHERE project_id = ?1 AND blob = ?2",
                params![project_id, blob, now],
            )?;
            if let Some(from) = from {
                queue_note(&self.conn, &project_id, &from, &ProjectNote::Want { blob })?;
            }
        }
        Ok(())
    }
}

fn read_up_to(conn: &Connection, project_id: &str, seq: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE projects SET read_seq = MAX(read_seq, MIN(?2, (
             SELECT COALESCE(MAX(seq), 0) FROM project_events WHERE project_id = ?1)))
         WHERE project_id = ?1",
        params![project_id, seq],
    )? > 0)
}

fn entry(conn: &Connection, project_id: &str, event_id: &str) -> Result<Option<ProjectEvent>> {
    Ok(read_events(
        conn,
        "SELECT seq, event_id, author, created_at, what FROM project_events
         WHERE project_id = ?1 AND event_id = ?2",
        params![project_id, event_id],
    )?
    .pop())
}

/// Whether the owner wrote something after this message, also when it is still on its way.
fn wrote_after(conn: &Connection, me: &str, project_id: &str, event_id: &str) -> Result<bool> {
    let Some(message) = entry(conn, project_id, event_id)? else {
        return Ok(false);
    };
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_events
                       WHERE project_id = ?1 AND author = ?2 AND kind = 'message' AND seq > ?3
                         AND json_extract(what, '$.by_modesty') IS NOT 1)
             OR EXISTS(SELECT 1 FROM project_outgoing
                       WHERE project_id = ?1 AND state <> 'draft' AND created_at >= ?4
                         AND json_extract(what, '$.kind') = 'message'
                         AND json_extract(what, '$.by_modesty') IS NOT 1)",
        params![project_id, me, message.seq, message.created_at],
        |r| r.get(0),
    )?)
}

fn row_to_project(r: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        project_id: r.get(0)?,
        title: r.get(1)?,
        host: r.get(2)?,
        state: ProjectState::read(&r.get::<_, String>(3)?),
        created_at: r.get(4)?,
        read_seq: r.get(5)?,
        room: r.get(6)?,
        team: r.get(7)?,
        answers: r.get(8)?,
        pair: r.get(9)?,
    })
}

/// What an older Modesty calls the place where files between two people are.
pub const PAIR_TITLE: &str = "Files";

fn pair_projects(conn: &Connection, me: &str, peer_id: &str) -> Result<Vec<Project>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PROJECT_COLUMNS} FROM projects p
         WHERE pair = 1 AND state <> 'left' AND (host = ?2 OR (host = ?1 AND EXISTS (
             SELECT 1 FROM project_members m WHERE m.project_id = p.project_id AND m.member = ?2)))
         ORDER BY created_at, project_id"
    ))?;
    let rows = stmt.query_map(params![me, peer_id], row_to_project)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn get_project(conn: &Connection, project_id: &str) -> Result<Option<Project>> {
    Ok(conn
        .query_row(
            &format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE project_id = ?1"),
            params![project_id],
            row_to_project,
        )
        .optional()?)
}

pub(super) fn team_projects(conn: &Connection, team: &str) -> Result<Vec<Project>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PROJECT_COLUMNS} FROM projects
         WHERE team = ?1 AND state <> 'left' ORDER BY created_at DESC"
    ))?;
    let rows = stmt.query_map(params![team], row_to_project)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Writes a project whose log is kept here, with the owner as the first in it.
fn insert_own_project(conn: &Connection, p: &Project, my_name: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO projects (project_id, title, host, state, created_at, room, team, answers, pair)
         VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7, ?8)",
        params![p.project_id, p.title, p.host, p.created_at, p.room, p.team, p.answers, p.pair],
    )?;
    let joined = ProjectChange::Joined {
        member: p.host.clone(),
        name: my_name.to_string(),
        guest: false,
    };
    append(
        conn,
        &p.project_id,
        &new_id(),
        &p.host,
        p.created_at,
        &joined,
    )?;
    Ok(())
}

/// Starts a project in a team whose log is kept here, and takes everyone in the team along.
/// `None` when this is no team, it has too many projects, or the id is taken.
fn start_in_team(
    conn: &Connection,
    team: &Project,
    event_id: &str,
    author: &str,
    now: i64,
    what: &ProjectChange,
) -> Result<Option<ProjectEvent>> {
    let ProjectChange::Started { project, title } = what else {
        return Ok(None);
    };
    let has: u32 = conn.query_row(
        "SELECT COUNT(*) FROM projects WHERE team = ?1 AND state <> 'left'",
        params![team.project_id],
        |r| r.get(0),
    )?;
    if !team.room || has >= MAX_TEAM_PROJECTS || get_project(conn, project)?.is_some() {
        return Ok(None);
    }
    let people = people_in(conn, &team.project_id)?;
    let mine = people.iter().find(|p| p.id == team.host);
    let new = Project {
        project_id: project.clone(),
        title: title.clone(),
        host: team.host.clone(),
        state: ProjectState::Active,
        created_at: now,
        read_seq: 0,
        room: false,
        team: Some(team.project_id.clone()),
        answers: true,
        pair: false,
    };
    insert_own_project(conn, &new, mine.map_or("", |p| p.name.as_str()))?;
    for p in people.iter().filter(|p| p.id != team.host) {
        if p.guest {
            add_guest(conn, &new, &p.id, &p.name, now)?;
        } else {
            ask_in(conn, &new, &p.id, &p.name)?;
        }
    }
    append(conn, &team.project_id, event_id, author, now, what)
}

/// Who is in a project. People with an open invitation are not.
fn people_in(conn: &Connection, project_id: &str) -> Result<Vec<ProjectMember>> {
    let mut stmt = conn.prepare(
        "SELECT member, name, guest FROM project_members
         WHERE project_id = ?1 AND state = 'active' ORDER BY rowid",
    )?;
    let rows = stmt.query_map(params![project_id], |r| {
        Ok(ProjectMember {
            id: r.get(0)?,
            name: r.get(1)?,
            joined: true,
            guest: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// How many people are in a project or have an open invitation.
pub(super) fn count_people(conn: &Connection, project_id: &str) -> Result<u32> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM project_members WHERE project_id = ?1 AND state <> 'left'",
        params![project_id],
        |r| r.get(0),
    )?)
}

/// Writes down somebody who comes in, or comes back. They get the log from the start.
pub(super) fn insert_member(
    conn: &Connection,
    project_id: &str,
    member: &str,
    name: &str,
    state: &str,
    guest: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO project_members (project_id, member, name, state, guest)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT DO UPDATE SET state = excluded.state, name = excluded.name,
             guest = excluded.guest, sent_seq = 0",
        params![project_id, member, name, state, guest],
    )?;
    Ok(())
}

/// Queues an invitation. `false` when the project is full.
fn ask_in(conn: &Connection, project: &Project, member: &str, name: &str) -> Result<bool> {
    let state = member_state(conn, &project.project_id, member)?;
    if state.as_deref() == Some("active") {
        return Ok(true);
    }
    if state.as_deref() != Some("invited")
        && count_people(conn, &project.project_id)? >= MAX_PROJECT_PEOPLE
    {
        return Ok(false);
    }
    insert_member(conn, &project.project_id, member, name, "invited", false)?;
    let note = ProjectNote::Invite {
        title: project.title.clone(),
        room: project.room,
        team: project.team.clone(),
        pair: project.pair,
    };
    queue_note(conn, &project.project_id, member, &note)?;
    Ok(true)
}

pub(super) fn active(conn: &Connection, project_id: &str) -> Result<Option<Project>> {
    Ok(get_project(conn, project_id)?.filter(|p| p.state == ProjectState::Active))
}

pub(super) fn last_seq(conn: &Connection, project_id: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM project_events WHERE project_id = ?1",
        params![project_id],
        |r| r.get(0),
    )?)
}

pub(super) fn member_state(
    conn: &Connection,
    project_id: &str,
    member: &str,
) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT state FROM project_members WHERE project_id = ?1 AND member = ?2",
            params![project_id, member],
            |r| r.get(0),
        )
        .optional()?)
}

fn read_events(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<ProjectEvent>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(args, |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    rows.map(|row| {
        let (seq, event_id, author, created_at, what) = row?;
        Ok(ProjectEvent {
            seq,
            event_id,
            author,
            created_at,
            what: serde_json::from_str(&what)?,
        })
    })
    .collect()
}

pub(super) fn queue_note(
    conn: &Connection,
    project_id: &str,
    to_peer: &str,
    note: &ProjectNote,
) -> Result<()> {
    conn.execute(
        "INSERT INTO project_notes (project_id, to_peer, note) VALUES (?1, ?2, ?3)",
        params![project_id, to_peer, serde_json::to_string(note)?],
    )?;
    Ok(())
}

/// Queues the content of a piece for one person, from the first part.
fn queue_blob(conn: &Connection, project_id: &str, blob: &str, to_peer: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO project_blob_sends (project_id, blob, to_peer) VALUES (?1, ?2, ?3)",
        params![project_id, blob, to_peer],
    )?;
    Ok(())
}

fn drop_blob_send(conn: &Connection, project_id: &str, blob: &str, to_peer: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM project_blob_sends WHERE project_id = ?1 AND blob = ?2 AND to_peer = ?3",
        params![project_id, blob, to_peer],
    )?;
    Ok(())
}

/// Adds a change to a log kept here. `None` when it is already in it. The content of a piece
/// goes to everybody but guests, whose page asks for what it shows.
pub(super) fn append(
    conn: &Connection,
    project_id: &str,
    event_id: &str,
    author: &str,
    created_at: i64,
    what: &ProjectChange,
) -> Result<Option<ProjectEvent>> {
    let event = ProjectEvent {
        seq: last_seq(conn, project_id)? + 1,
        event_id: event_id.to_string(),
        author: author.to_string(),
        created_at,
        what: what.clone(),
    };
    if !insert_event(conn, project_id, &event)? {
        return Ok(None);
    }
    if let ProjectChange::Piece { blob, .. } = what {
        conn.execute(
            "INSERT OR IGNORE INTO project_blob_sends (project_id, blob, to_peer)
             SELECT m.project_id, ?2, m.member
             FROM project_members m JOIN projects p USING (project_id)
             WHERE m.project_id = ?1 AND m.state = 'active' AND m.guest = 0
               AND m.member NOT IN (?3, p.host)",
            params![project_id, blob, author],
        )?;
    }
    Ok(Some(event))
}

/// Writes an entry and what follows from it: people, title, and pieces to expect.
fn insert_event(conn: &Connection, project_id: &str, event: &ProjectEvent) -> Result<bool> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO project_events
             (project_id, seq, event_id, author, kind, created_at, what)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            project_id,
            event.seq,
            event.event_id,
            event.author,
            event.what.kind(),
            event.created_at,
            serde_json::to_string(&event.what)?
        ],
    )?;
    if inserted == 0 {
        return Ok(false);
    }
    match &event.what {
        ProjectChange::Joined {
            member,
            name,
            guest,
        } => {
            conn.execute(
                "INSERT INTO project_members (project_id, member, name, state, guest)
                 VALUES (?1, ?2, ?3, 'active', ?4)
                 ON CONFLICT DO UPDATE SET state = 'active', name = excluded.name,
                     guest = excluded.guest",
                params![project_id, member, name, guest],
            )?;
        }
        ProjectChange::Left { member } => {
            conn.execute(
                "UPDATE project_members SET state = 'left' WHERE project_id = ?1 AND member = ?2",
                params![project_id, member],
            )?;
        }
        ProjectChange::Named { member, name, .. } => {
            conn.execute(
                "UPDATE project_members SET name = ?3 WHERE project_id = ?1 AND member = ?2",
                params![project_id, member, name],
            )?;
        }
        ProjectChange::Renamed { title } => {
            conn.execute(
                "UPDATE projects SET title = ?2 WHERE project_id = ?1",
                params![project_id, title],
            )?;
        }
        ProjectChange::Piece { blob, size, .. } => {
            expect_blob(conn, project_id, blob, *size, event.created_at)?;
        }
        _ => {}
    }
    Ok(true)
}

fn expect_blob(conn: &Connection, project_id: &str, blob: &str, size: u64, now: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO project_blobs (project_id, blob, size, wanted_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            project_id,
            blob,
            i64::try_from(size).unwrap_or(i64::MAX),
            now
        ],
    )?;
    Ok(())
}

pub(super) fn member_leaves(
    conn: &Connection,
    project_id: &str,
    member: &str,
    now: i64,
) -> Result<()> {
    if member_state(conn, project_id, member)?.as_deref() == Some("active") {
        let what = ProjectChange::Left {
            member: member.to_string(),
        };
        append(conn, project_id, &new_id(), member, now, &what)?;
    } else {
        conn.execute(
            "UPDATE project_members SET state = 'left' WHERE project_id = ?1 AND member = ?2",
            params![project_id, member],
        )?;
    }
    conn.execute(
        "DELETE FROM project_blob_sends WHERE project_id = ?1 AND to_peer = ?2",
        params![project_id, member],
    )?;
    forget_arrival(conn, project_id, member)?;
    // Who leaves a team leaves its projects.
    for p in team_projects(conn, project_id)? {
        member_leaves(conn, &p.project_id, member, now)?;
    }
    Ok(())
}

fn end_project(conn: &Connection, project_id: &str) -> Result<()> {
    for p in team_projects(conn, project_id)? {
        end_project(conn, &p.project_id)?;
    }
    conn.execute(
        "UPDATE projects SET state = 'left' WHERE project_id = ?1",
        params![project_id],
    )?;
    for table in [
        "project_outgoing",
        "project_waiting",
        "project_blob_sends",
        "project_doors",
        "project_link_copies",
        "project_arrivals",
        "project_briefs",
    ] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE project_id = ?1"),
            params![project_id],
        )?;
    }
    Ok(())
}

fn answer_invitation(conn: &Connection, project_id: &str, yes: bool) -> Result<bool> {
    let Some(project) = get_project(conn, project_id)?.filter(|p| p.state == ProjectState::Invited)
    else {
        return Ok(false);
    };
    let (state, note) = if yes {
        (ProjectState::Joining, ProjectNote::Accept)
    } else {
        (ProjectState::Left, ProjectNote::Decline)
    };
    conn.execute(
        "UPDATE projects SET state = ?2 WHERE project_id = ?1",
        params![project_id, state.as_str()],
    )?;
    queue_note(conn, project_id, &project.host, &note)?;
    Ok(true)
}

fn handle_note(
    tx: &Connection,
    me: &str,
    from: &PeerContact,
    project_id: &str,
    note: ProjectNote,
    part: Vec<u8>,
    now: i64,
) -> Result<ProjectNews> {
    let sender = from.peer_id.as_str();
    let project = get_project(tx, project_id)?;
    // An id belongs to whoever used it first: nobody can take over someone else's project.
    let from_host = project.as_ref().is_some_and(|p| p.host == sender);
    let mine = project
        .as_ref()
        .is_some_and(|p| p.host == me && p.state == ProjectState::Active);
    let member = match &project {
        Some(p) if p.host == me => member_state(tx, project_id, sender)?,
        _ => None,
    };
    let in_mine = mine && member.as_deref() == Some("active");
    let guest = is_guest(tx, sender)?;
    if guest && !guest_may(&note) {
        return Ok(ProjectNews::Quiet);
    }

    match note {
        ProjectNote::Invite {
            title,
            room,
            team,
            pair,
        } if project.is_none() || from_host => {
            let already_in = project
                .as_ref()
                .is_some_and(|p| matches!(p.state, ProjectState::Active | ProjectState::Joining));
            if already_in {
                // The other side lost track, for example after restoring a backup.
                queue_note(tx, project_id, sender, &ProjectNote::Accept)?;
                return Ok(ProjectNews::Quiet);
            }
            // Only the one who started a team can put projects in it, and only for who is in it.
            let team = match team.map(|id| get_project(tx, &id)).transpose()?.flatten() {
                Some(t)
                    if t.room
                        && t.host == sender
                        && matches!(t.state, ProjectState::Active | ProjectState::Joining) =>
                {
                    Some(t.project_id)
                }
                _ => None,
            };
            // Files between two people: only from somebody the owner writes with, and never a
            // team. What was a project stays one.
            let pair =
                pair && !room && team.is_none() && !guest && from.status == PeerStatus::Active;
            tx.execute(
                "INSERT INTO projects (project_id, title, host, state, created_at, room, team, pair)
                 VALUES (?1, ?2, ?3, 'invited', ?4, ?5, ?6, ?7)
                 ON CONFLICT DO UPDATE
                 SET state = 'invited', title = excluded.title, team = excluded.team",
                params![project_id, title, sender, now, room, team, pair],
            )?;
            if get_project(tx, project_id)?.is_some_and(|p| p.pair) {
                answer_invitation(tx, project_id, true)?;
                return Ok(ProjectNews::Quiet);
            }
            // The yes to the team was the yes to this.
            if team.is_some() {
                answer_invitation(tx, project_id, true)?;
                return Ok(ProjectNews::Quiet);
            }
            let expected = tx.execute(
                "DELETE FROM project_expected WHERE peer_id = ?1 AND until >= ?2",
                params![sender, now],
            )?;
            if expected > 0 {
                answer_invitation(tx, project_id, true)?;
                return Ok(ProjectNews::Quiet);
            }
            Ok(ProjectNews::Invited)
        }
        ProjectNote::Accept if mine && member.as_deref() == Some("invited") => {
            let what = ProjectChange::Joined {
                member: sender.to_string(),
                name: from.display_name.clone(),
                guest: false,
            };
            append(tx, project_id, &new_id(), sender, now, &what)?;
            // The log tells them about every piece so far; the content follows.
            tx.execute(
                "INSERT OR IGNORE INTO project_blob_sends (project_id, blob, to_peer)
                 SELECT project_id, blob, ?2 FROM project_blobs
                 WHERE project_id = ?1 AND path IS NOT NULL",
                params![project_id, sender],
            )?;
            if project.as_ref().is_some_and(|p| p.team.is_some() || p.pair) {
                return Ok(ProjectNews::Quiet);
            }
            for p in team_projects(tx, project_id)? {
                ask_in(tx, &p, sender, &from.display_name)?;
            }
            Ok(ProjectNews::Joined {
                name: from.display_name.clone(),
            })
        }
        ProjectNote::Decline if mine && member.as_deref() == Some("invited") => {
            member_leaves(tx, project_id, sender, now)?;
            Ok(ProjectNews::Quiet)
        }
        ProjectNote::Leave if in_mine => {
            member_leaves(tx, project_id, sender, now)?;
            Ok(ProjectNews::Quiet)
        }
        ProjectNote::Removed if from_host => {
            end_project(tx, project_id)?;
            Ok(ProjectNews::Quiet)
        }
        ProjectNote::Events { after, events } if from_host => {
            match project.as_ref().map(|p| p.state) {
                Some(ProjectState::Active) => {}
                Some(ProjectState::Joining) if project.as_ref().is_some_and(|p| p.pair) => {
                    // The first file somebody sends is news.
                    let news = receive_events(tx, me, project_id, sender, after, events, now)?;
                    tx.execute(
                        "UPDATE projects SET state = 'active' WHERE project_id = ?1",
                        params![project_id],
                    )?;
                    return Ok(news);
                }
                Some(ProjectState::Joining) => {
                    // What was written before the owner came is not news to them.
                    receive_events(tx, me, project_id, sender, after, events, now)?;
                    tx.execute(
                        "UPDATE projects SET state = 'active', read_seq = (
                             SELECT COALESCE(MAX(seq), 0) FROM project_events WHERE project_id = ?1)
                         WHERE project_id = ?1",
                        params![project_id],
                    )?;
                    return Ok(ProjectNews::Quiet);
                }
                _ => return Ok(ProjectNews::Quiet),
            }
            receive_events(tx, me, project_id, sender, after, events, now)
        }
        ProjectNote::Propose {
            event_id,
            created_at,
            what,
        } if in_mine => {
            let recent: u32 = tx.query_row(
                "SELECT COUNT(*) FROM project_events
                 WHERE project_id = ?1 AND author = ?2 AND created_at > ?3",
                params![project_id, sender, now - 3600],
                |r| r.get(0),
            )?;
            if recent >= MAX_HOURLY_CHANGES
                || (guest && guest_is_too_busy(tx, project_id, sender, now)?)
            {
                return Ok(ProjectNews::Quiet);
            }
            let created_at = created_at.clamp(now - 7 * 86_400, now);
            if let (Some(team), ProjectChange::Started { .. }) = (&project, &what) {
                let started = start_in_team(tx, team, &event_id, sender, created_at, &what)?;
                return Ok(started.map_or(ProjectNews::Quiet, |e| ProjectNews::Events(vec![e])));
            }
            if let ProjectChange::Piece { blob, size, .. } = &what {
                let (known, ready): (u32, Option<bool>) = tx.query_row(
                    "SELECT (SELECT COUNT(*) FROM project_blobs WHERE project_id = ?1),
                            (SELECT path IS NOT NULL FROM project_blobs
                             WHERE project_id = ?1 AND blob = ?2)",
                    params![project_id, blob],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if ready != Some(true) {
                    if known >= MAX_PROJECT_PIECES {
                        return Ok(ProjectNews::Quiet);
                    }
                    expect_blob(tx, project_id, blob, *size, now)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO project_waiting
                             (event_id, project_id, author, blob, created_at, what)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            event_id,
                            project_id,
                            sender,
                            blob,
                            created_at,
                            serde_json::to_string(&what)?
                        ],
                    )?;
                    return Ok(ProjectNews::Quiet);
                }
            }
            let added = append(tx, project_id, &event_id, sender, created_at, &what)?;
            Ok(added.map_or(ProjectNews::Quiet, |e| ProjectNews::Events(vec![e])))
        }
        ProjectNote::CatchUp { after } if in_mine => {
            tx.execute(
                "UPDATE project_members SET sent_seq = MIN(sent_seq, ?3)
                 WHERE project_id = ?1 AND member = ?2",
                params![project_id, sender, after.max(0)],
            )?;
            Ok(ProjectNews::Quiet)
        }
        ProjectNote::Want { blob } if in_mine || from_host => {
            tx.execute(
                "INSERT OR IGNORE INTO project_blob_sends (project_id, blob, to_peer)
                 SELECT project_id, blob, ?3 FROM project_blobs WHERE project_id = ?1 AND blob = ?2",
                params![project_id, blob, sender],
            )?;
            Ok(ProjectNews::Quiet)
        }
        ProjectNote::LinkAsk if in_mine => Ok(ProjectNews::LinkWanted),
        ProjectNote::Link {
            link,
            ask_first,
            until,
        } if from_host => {
            receive_link(tx, project_id, &link, ask_first, until)?;
            Ok(ProjectNews::Quiet)
        }
        ProjectNote::Part { blob, index, count } if in_mine || from_host => {
            receive_part(tx, project_id, &blob, index, count, &part)
        }
        _ => Ok(ProjectNews::Quiet),
    }
}

fn receive_events(
    tx: &Connection,
    me: &str,
    project_id: &str,
    host: &str,
    after: i64,
    events: Vec<ProjectEvent>,
    now: i64,
) -> Result<ProjectNews> {
    let mut last = last_seq(tx, project_id)?;
    if after > last {
        let asked = tx.execute(
            "UPDATE projects SET caught_up_at = ?2 WHERE project_id = ?1 AND caught_up_at < ?3",
            params![project_id, now, now - CATCH_UP_AGAIN_SECS],
        )?;
        if asked > 0 {
            queue_note(tx, project_id, host, &ProjectNote::CatchUp { after: last })?;
        }
        return Ok(ProjectNews::Quiet);
    }
    let mut new = Vec::new();
    for event in events {
        if event.seq != last + 1 {
            continue;
        }
        if !insert_event(tx, project_id, &event)? {
            break;
        }
        last = event.seq;
        tx.execute(
            "DELETE FROM project_outgoing WHERE event_id = ?1 AND project_id = ?2",
            params![event.event_id, project_id],
        )?;
        if event.author != me {
            new.push(event);
        }
    }
    Ok(if new.is_empty() {
        ProjectNews::Quiet
    } else {
        ProjectNews::Events(new)
    })
}

/// Keeps one part. When all are here and add up to the announced content, hands it over.
fn receive_part(
    tx: &Connection,
    project_id: &str,
    blob: &str,
    index: u32,
    count: u32,
    part: &[u8],
) -> Result<ProjectNews> {
    // Only content that was announced, so nobody can fill the disk with parts of nothing.
    let size: Option<i64> = tx
        .query_row(
            "SELECT size FROM project_blobs WHERE project_id = ?1 AND blob = ?2 AND path IS NULL",
            params![project_id, blob],
            |r| r.get(0),
        )
        .optional()?;
    let Some(size) = size.and_then(|s| usize::try_from(s).ok()) else {
        return Ok(ProjectNews::Quiet);
    };
    if count != part_count(size as u64) {
        return Ok(ProjectNews::Quiet);
    }
    tx.execute(
        "INSERT OR REPLACE INTO project_blob_parts (project_id, blob, idx, data)
         VALUES (?1, ?2, ?3, ?4)",
        params![project_id, blob, index, part],
    )?;
    let have: u32 = tx.query_row(
        "SELECT COUNT(*) FROM project_blob_parts WHERE project_id = ?1 AND blob = ?2",
        params![project_id, blob],
        |r| r.get(0),
    )?;
    if have < count {
        return Ok(ProjectNews::Quiet);
    }
    let mut bytes = Vec::with_capacity(size);
    {
        let mut stmt = tx.prepare(
            "SELECT data FROM project_blob_parts WHERE project_id = ?1 AND blob = ?2 ORDER BY idx",
        )?;
        let mut rows = stmt.query(params![project_id, blob])?;
        while let Some(r) = rows.next()? {
            bytes.extend_from_slice(r.get_ref(0)?.as_blob().map_err(rusqlite::Error::from)?);
        }
    }
    if bytes.len() != size || sha256_hex(&bytes) != blob {
        // Damaged. Start over; it is asked for again.
        tx.execute(
            "DELETE FROM project_blob_parts WHERE project_id = ?1 AND blob = ?2",
            params![project_id, blob],
        )?;
        return Ok(ProjectNews::Quiet);
    }
    let what: Option<String> = tx
        .query_row(
            "SELECT what FROM project_events
             WHERE project_id = ?1 AND kind = 'piece' AND json_extract(what, '$.blob') = ?2
             UNION ALL
             SELECT what FROM project_waiting WHERE project_id = ?1 AND blob = ?2
             LIMIT 1",
            params![project_id, blob],
            |r| r.get(0),
        )
        .optional()?;
    let name = match what.map(|w| serde_json::from_str(&w)).transpose()? {
        Some(ProjectChange::Piece { name, .. }) => name,
        _ => return Ok(ProjectNews::Quiet),
    };
    Ok(ProjectNews::Blob {
        blob: blob.to_string(),
        name,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::super::TrustTier;
    use super::*;
    use crate::{MessageKind, PeerIdentity};

    /// One person's Modesty: its store and where it puts files.
    struct Side {
        id: String,
        name: &'static str,
        store: PeerStore,
        files: std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>>,
    }

    impl Side {
        fn new(name: &'static str) -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let identity = PeerIdentity::load_or_create(&dir.path().join("k")).unwrap();
            Self {
                id: identity.peer_id().to_string(),
                name,
                store: PeerStore::open_in_memory().unwrap(),
                files: Default::default(),
            }
        }

        fn knows(&self, other: &Side) -> PeerContact {
            let contact = PeerContact {
                peer_id: other.id.clone(),
                display_name: other.name.to_string(),
                relay_url: "https://relay.example.com".to_string(),
                id_pk: "ik".to_string(),
                enc_pk: "ek".to_string(),
                trust_tier: TrustTier::AskFirst,
                allowed_scope: None,
                status: PeerStatus::Active,
                max_auto_hops: 6,
                created_at: 1,
                last_seen_at: None,
            };
            self.store.upsert_contact(&contact).unwrap();
            contact
        }

        fn save_file(&self, project: &str, blob: &str, bytes: &[u8]) -> Vec<ProjectEvent> {
            self.files
                .borrow_mut()
                .insert(blob.to_string(), bytes.to_vec());
            self.store
                .blob_ready(project, blob, bytes.len() as u64, blob)
                .unwrap()
        }

        fn say(&self, project: &str, text: &str) {
            self.change(
                project,
                ProjectChange::Message {
                    text: text.to_string(),
                    by_modesty: false,
                },
            );
        }

        fn change(&self, project: &str, what: ProjectChange) {
            self.store
                .project_change(&self.id, project, &what, false, 100)
                .unwrap()
                .unwrap();
        }

        /// The conversation as this side sees it.
        fn talk(&self, project: &str) -> Vec<String> {
            let names = self.store.project_names(project).unwrap();
            self.store
                .project_talk(project, 100)
                .unwrap()
                .into_iter()
                .filter_map(|e| {
                    let who = names.iter().find(|(id, _)| *id == e.author)?.1.clone();
                    match e.what {
                        ProjectChange::Message { text, .. } => Some(format!("{who}: {text}")),
                        ProjectChange::Piece { name, .. } => Some(format!("{who} [{name}]")),
                        _ => None,
                    }
                })
                .collect()
        }
    }

    /// Carries everything that is due between the sides until nothing is left. `lose` drops
    /// a note after the relay took it. Returns how many notes went over.
    fn deliver(sides: &[&Side], lose: &dyn Fn(&ProjectSend) -> bool, now: i64) -> usize {
        let mut sent = 0;
        loop {
            let mut moved = false;
            for from in sides {
                let Some(send) = from
                    .store
                    .next_project_send(&from.id, &HashSet::new(), now)
                    .unwrap()
                else {
                    continue;
                };
                moved = true;
                sent += 1;
                assert!(sent < 1000, "never comes to rest: {send:?}");
                let part = send.part.as_ref().map(|(path, start)| {
                    let file = from.files.borrow()[path].clone();
                    let start = *start as usize;
                    file[start..(start + PIECE_PART_BYTES).min(file.len())].to_vec()
                });
                let payload = send
                    .note
                    .payload(&send.project_id, part.as_deref())
                    .unwrap();
                from.store.project_sent(&send, now).unwrap();
                if lose(&send) {
                    continue;
                }
                let to = sides.iter().find(|s| s.id == send.to.peer_id).unwrap();
                let Some(contact) = to.store.get_contact(&from.id).unwrap() else {
                    continue;
                };
                let (note, bytes) = ProjectNote::from_payload(&payload).unwrap();
                let news = to
                    .store
                    .project_note(&to.id, &contact, &send.project_id, note, bytes, now)
                    .unwrap();
                if let ProjectNews::Blob { blob, bytes, .. } = news {
                    to.save_file(&send.project_id, &blob, &bytes);
                }
            }
            if !moved {
                return sent;
            }
        }
    }

    /// Jeff's project with Sam and Maya in it, who do not know each other.
    fn kitchen() -> (Side, Side, Side, String) {
        let (jeff, sam, maya) = (Side::new("Jeff"), Side::new("Sam"), Side::new("Maya"));
        let project = jeff
            .store
            .create_project(&jeff.id, "Jeff", "Kitchen", false, 10)
            .unwrap()
            .project_id;
        for friend in [&sam, &maya] {
            let contact = jeff.knows(friend);
            friend.knows(&jeff);
            assert!(jeff
                .store
                .invite_to_project(&jeff.id, &project, &contact)
                .unwrap());
        }
        let all = [&jeff, &sam, &maya];
        deliver(&all, &|_| false, 20);
        for friend in [&sam, &maya] {
            let asked = friend.store.list_projects().unwrap();
            assert_eq!(asked[0].state, ProjectState::Invited);
            assert_eq!(asked[0].title, "Kitchen");
            assert!(friend.store.answer_invitation(&project, true).unwrap());
        }
        deliver(&all, &|_| false, 30);
        (jeff, sam, maya, project)
    }

    #[test]
    fn everyone_sees_the_same_project_without_knowing_each_other() {
        let (jeff, sam, maya, project) = kitchen();
        let all = [&jeff, &sam, &maya];
        sam.say(&project, "When do the parts arrive?");
        assert!(
            sam.store.project_todos(&project).unwrap().is_empty()
                && sam.store.project_outgoing(Some(&project)).unwrap().len() == 1
        );
        maya.change(
            &project,
            ProjectChange::TodoAdd {
                todo: "todo-colour".to_string(),
                text: "Pick a colour".to_string(),
                who: Some(jeff.id.clone()),
            },
        );
        deliver(&all, &|_| false, 40);
        jeff.say(&project, "Friday.");
        jeff.change(
            &project,
            ProjectChange::TodoSet {
                todo: "todo-colour".to_string(),
                done: Some(true),
                text: None,
                who: None,
                removed: false,
            },
        );
        deliver(&all, &|_| false, 50);

        for side in all {
            assert_eq!(
                side.talk(&project),
                ["Sam: When do the parts arrive?", "Jeff: Friday."],
                "{}",
                side.name
            );
            let members = side.store.project_members(&project).unwrap();
            assert_eq!(members.len(), 3, "{}", side.name);
            assert!(members.iter().all(|m| m.joined));
            let todos = side.store.project_todos(&project).unwrap();
            assert_eq!((todos.len(), todos[0].done), (1, true));
            assert_eq!(todos[0].who.as_deref(), Some(jeff.id.as_str()));
            assert!(side.store.project_outgoing(None).unwrap().is_empty());
        }
        assert_eq!(maya.store.project_unread(&project, &maya.id).unwrap(), 2);
        let last = maya.store.project_last_seq(&project).unwrap();
        maya.store.mark_project_read(&project, last + 50).unwrap();
        assert_eq!(maya.store.project_unread(&project, &maya.id).unwrap(), 0);
        jeff.say(&project, "Two days early!");
        deliver(&all, &|_| false, 60);
        assert_eq!(maya.store.project_unread(&project, &maya.id).unwrap(), 1);
    }

    #[test]
    fn a_picture_arrives_whole_and_a_late_joiner_gets_it_too() {
        let (jeff, sam, maya, project) = kitchen();
        let all = [&jeff, &sam, &maya];
        let picture: Vec<u8> = (0..PIECE_PART_BYTES * 2 + 77)
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        let blob = sha256_hex(&picture);
        sam.save_file(&project, &blob, &picture);
        sam.change(
            &project,
            ProjectChange::Piece {
                blob: blob.clone(),
                name: "drawing.png".to_string(),
                mime: "image/png".to_string(),
                size: picture.len() as u64,
            },
        );
        // The first part to anyone gets lost once. It is asked for again after a while.
        let lost = std::cell::Cell::new(false);
        let lose = |s: &ProjectSend| {
            matches!(s.note, ProjectNote::Part { index: 0, .. }) && !lost.replace(true)
        };
        deliver(&all, &lose, 100);
        assert!(
            jeff.talk(&project).is_empty(),
            "not shown before it is whole"
        );
        deliver(&all, &|_| false, 100 + WANT_AGAIN_SECS + 1);
        for side in all {
            assert_eq!(side.talk(&project), ["Sam [drawing.png]"], "{}", side.name);
            assert_eq!(side.files.borrow()[&blob], picture, "{}", side.name);
        }

        let tess = Side::new("Tess");
        let contact = jeff.knows(&tess);
        tess.knows(&jeff);
        jeff.store
            .invite_to_project(&jeff.id, &project, &contact)
            .unwrap();
        let all = [&jeff, &sam, &maya, &tess];
        deliver(&all, &|_| false, 300);
        tess.store.answer_invitation(&project, true).unwrap();
        deliver(&all, &|_| false, 310);
        assert_eq!(tess.talk(&project), ["Sam [drawing.png]"]);
        assert_eq!(tess.files.borrow()[&blob], picture);
        assert_eq!(maya.store.project_members(&project).unwrap().len(), 4);
    }

    #[test]
    fn what_got_lost_is_asked_for_again() {
        let (jeff, sam, maya, project) = kitchen();
        let all = [&jeff, &sam, &maya];
        jeff.say(&project, "one");
        deliver(&all, &|s| s.to.peer_id == sam.id, 100);
        jeff.say(&project, "two");
        deliver(&all, &|_| false, 200);
        assert_eq!(sam.talk(&project), ["Jeff: one", "Jeff: two"]);

        // Nothing follows that would show the gap: found at the next start.
        jeff.say(&project, "three");
        deliver(&all, &|s| s.to.peer_id == sam.id, 300);
        assert_eq!(sam.talk(&project).len(), 2);
        sam.store.catch_up_projects(&sam.id).unwrap();
        deliver(&all, &|_| false, 400);
        assert_eq!(sam.talk(&project).len(), 3);

        // A change that never reached the log goes out again, and lands in it once.
        sam.say(&project, "four");
        deliver(
            &all,
            &|s| matches!(s.note, ProjectNote::Propose { .. }),
            500,
        );
        assert_eq!(jeff.talk(&project).len(), 3);
        deliver(
            &all,
            &|s| matches!(s.note, ProjectNote::Events { .. }),
            500 + 3601,
        );
        deliver(&all, &|_| false, 500 + 2 * 3602);
        assert_eq!(jeff.talk(&project).last().unwrap(), "Sam: four");
        assert_eq!(jeff.talk(&project).len(), 4);
    }

    #[test]
    fn only_the_right_people_can_change_a_project() {
        let (jeff, sam, maya, project) = kitchen();
        let eve = Side::new("Eve");
        let eve_at_jeff = jeff.knows(&eve);
        let eve_at_sam = sam.knows(&eve);
        let maya_at_jeff = jeff.store.get_contact(&maya.id).unwrap().unwrap();
        let hello = |author: &Side| ProjectChange::Message {
            text: format!("hello from {}", author.name),
            by_modesty: false,
        };
        let propose = |what: ProjectChange| ProjectNote::Propose {
            event_id: "event-0001".to_string(),
            created_at: 50,
            what,
        };
        let send = |to: &Side, from: &PeerContact, note: ProjectNote| {
            to.store
                .project_note(&to.id, from, &project, note, Vec::new(), 60)
                .unwrap()
        };

        // A contact who is not in the project cannot write, read or join.
        for note in [
            propose(hello(&eve)),
            ProjectNote::Accept,
            ProjectNote::CatchUp { after: 0 },
            ProjectNote::Leave,
        ] {
            assert_eq!(send(&jeff, &eve_at_jeff, note), ProjectNews::Quiet);
        }
        assert!(jeff.talk(&project).is_empty());
        assert_eq!(jeff.store.project_members(&project).unwrap().len(), 3);

        // Nobody but the one who keeps the log can send it, end it or take over its id.
        for note in [
            ProjectNote::Events {
                after: sam.store.project_last_seq(&project).unwrap(),
                events: vec![ProjectEvent {
                    seq: sam.store.project_last_seq(&project).unwrap() + 1,
                    event_id: "event-0002".to_string(),
                    author: jeff.id.clone(),
                    created_at: 50,
                    what: hello(&jeff),
                }],
            },
            ProjectNote::Removed,
            ProjectNote::Invite {
                title: "Mine now".to_string(),
                room: false,
                team: None,
                pair: false,
            },
        ] {
            assert_eq!(send(&sam, &eve_at_sam, note), ProjectNews::Quiet);
        }
        assert!(sam.talk(&project).is_empty());
        let kept = sam.store.get_project(&project).unwrap().unwrap();
        assert_eq!(
            (kept.title.as_str(), kept.host),
            ("Kitchen", jeff.id.clone())
        );

        // The author is whoever sent it.
        let ProjectNews::Events(added) = send(&jeff, &maya_at_jeff, propose(hello(&jeff))) else {
            panic!("a member may write");
        };
        assert_eq!(added[0].author, maya.id);

        // People and the title are not for members to change, and sizes are checked.
        for what in [
            ProjectChange::Left {
                member: sam.id.clone(),
            },
            ProjectChange::Renamed {
                title: "Bathroom".to_string(),
            },
            ProjectChange::Message {
                text: "x".repeat(4001),
                by_modesty: false,
            },
            ProjectChange::Piece {
                blob: "../../etc/passwd".to_string(),
                name: "x".to_string(),
                mime: "text/plain".to_string(),
                size: 1,
            },
        ] {
            let payload = propose(what).payload(&project, None).unwrap();
            assert!(ProjectNote::from_payload(&payload).is_err());
        }
        let payload = ProjectNote::Accept.payload("../../../home", None).unwrap();
        assert!(ProjectNote::from_payload(&payload).is_err());

        // Content nobody announced is not kept.
        let news = jeff
            .store
            .project_note(
                &jeff.id,
                &maya_at_jeff,
                &project,
                ProjectNote::Part {
                    blob: sha256_hex(b"junk"),
                    index: 0,
                    count: 1,
                },
                b"junk".to_vec(),
                60,
            )
            .unwrap();
        assert_eq!(news, ProjectNews::Quiet);
        let parts: u32 = jeff
            .store
            .conn
            .query_row("SELECT COUNT(*) FROM project_blob_parts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(parts, 0);
    }

    #[test]
    fn leaving_blocking_and_ending() {
        let (jeff, sam, maya, project) = kitchen();
        let all = [&jeff, &sam, &maya];
        sam.say(&project, "bye");
        deliver(&all, &|_| false, 100);
        assert!(sam.store.leave_project(&sam.id, &project).unwrap());
        assert!(sam.store.list_projects().unwrap().is_empty());
        deliver(&all, &|_| false, 110);
        jeff.say(&project, "Sam is gone");
        deliver(&all, &|_| false, 120);
        assert_eq!(maya.talk(&project), ["Sam: bye", "Jeff: Sam is gone"]);
        assert_eq!(maya.store.project_members(&project).unwrap().len(), 2);
        assert_eq!(
            sam.talk(&project),
            ["Sam: bye"],
            "nothing new after leaving"
        );

        // Asked again, the same project goes on where it stopped.
        let contact = jeff.store.get_contact(&sam.id).unwrap().unwrap();
        jeff.store
            .invite_to_project(&jeff.id, &project, &contact)
            .unwrap();
        deliver(&all, &|_| false, 130);
        assert!(sam.store.answer_invitation(&project, true).unwrap());
        deliver(&all, &|_| false, 140);
        assert_eq!(sam.talk(&project).len(), 2);

        jeff.store.block_contact(&sam.id).unwrap();
        jeff.say(&project, "secret");
        deliver(&all, &|_| false, 150);
        assert_eq!(sam.talk(&project).len(), 2, "a blocked person gets nothing");
        assert_eq!(maya.talk(&project).len(), 3);
        assert_eq!(maya.store.project_members(&project).unwrap().len(), 2);

        jeff.store.leave_project(&jeff.id, &project).unwrap();
        deliver(&all, &|_| false, 160);
        assert!(maya.store.list_projects().unwrap().is_empty());
        assert!(maya
            .store
            .project_change(
                &maya.id,
                &project,
                &ProjectChange::Message {
                    text: "anyone?".to_string(),
                    by_modesty: false
                },
                false,
                170
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_draft_waits_for_the_owner_and_a_request_for_the_one_asked() {
        let (jeff, sam, maya, project) = kitchen();
        let all = [&jeff, &sam, &maya];
        let draft = |side: &Side, text: &str| {
            let what = ProjectChange::Message {
                text: text.to_string(),
                by_modesty: false,
            };
            side.store
                .project_change(&side.id, &project, &what, true, 100)
                .unwrap()
                .unwrap()
        };
        let (mine, theirs, dropped) = (
            draft(&jeff, "I am late"),
            draft(&sam, "me too"),
            draft(&sam, "never mind"),
        );
        deliver(&all, &|_| false, 110);
        assert!(maya.talk(&project).is_empty());
        assert!(sam.store.drop_project_draft(&dropped).unwrap());
        let sent = |side: &Side, id: &str, text| {
            side.store
                .send_project_draft(&side.id, id, text, 120)
                .unwrap()
                .is_some()
        };
        assert!(sent(&jeff, &mine, Some("I am ten minutes late")));
        assert!(sent(&sam, &theirs, None));
        assert!(!sent(&sam, &theirs, None), "only once");
        assert!(!sent(&sam, &dropped, None));
        deliver(&all, &|_| false, 130);
        assert_eq!(
            maya.talk(&project),
            ["Jeff: I am ten minutes late", "Sam: me too"]
        );

        jeff.change(
            &project,
            ProjectChange::Request {
                request: "request-1".to_string(),
                text: "Send me the list".to_string(),
                who: sam.id.clone(),
            },
        );
        deliver(&all, &|_| false, 140);
        let answer = |state| ProjectChange::RequestSet {
            request: "request-1".to_string(),
            state,
            note: None,
        };
        maya.change(&project, answer(RequestState::Declined));
        deliver(&all, &|_| false, 150);
        assert_eq!(
            jeff.store.project_requests(&project).unwrap()[0].state,
            RequestState::Open
        );
        sam.change(&project, answer(RequestState::Done));
        deliver(&all, &|_| false, 160);
        for side in all {
            let requests = side.store.project_requests(&project).unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].state, RequestState::Done);
            assert_eq!((&requests[0].from, &requests[0].who), (&jeff.id, &sam.id));
        }
    }

    #[test]
    fn a_project_link_joins_without_asking_twice() {
        let (jeff, tess) = (Side::new("Jeff"), Side::new("Tess"));
        let project = jeff
            .store
            .create_project(&jeff.id, "Jeff", "Kitchen", false, 10)
            .unwrap()
            .project_id;
        jeff.store
            .link_invite_to_project("token", &project)
            .unwrap();
        assert_eq!(
            jeff.store
                .project_of_invite("token")
                .unwrap()
                .unwrap()
                .title,
            "Kitchen"
        );
        assert!(jeff.store.project_of_invite("other").unwrap().is_none());
        let contact = jeff.knows(&tess);
        tess.knows(&jeff);
        tess.store.expect_project_from(&jeff.id, 1000).unwrap();
        jeff.store
            .invite_to_project(&jeff.id, &project, &contact)
            .unwrap();
        deliver(&[&jeff, &tess], &|_| false, 20);
        assert_eq!(
            tess.store.get_project(&project).unwrap().unwrap().state,
            ProjectState::Active
        );

        // That yes was for one project only.
        let second = jeff
            .store
            .create_project(&jeff.id, "Jeff", "Garden", true, 30)
            .unwrap()
            .project_id;
        jeff.store
            .invite_to_project(&jeff.id, &second, &contact)
            .unwrap();
        deliver(&[&jeff, &tess], &|_| false, 40);
        let asked = tess.store.get_project(&second).unwrap().unwrap();
        assert_eq!((asked.state, asked.room), (ProjectState::Invited, true));
    }

    /// Jeff's team with Sam and Maya in it, who do not know each other.
    fn house() -> (Side, Side, Side, String) {
        let (jeff, sam, maya) = (Side::new("Jeff"), Side::new("Sam"), Side::new("Maya"));
        let team = jeff
            .store
            .create_project(&jeff.id, "Jeff", "Our house", true, 10)
            .unwrap()
            .project_id;
        for friend in [&sam, &maya] {
            let contact = jeff.knows(friend);
            friend.knows(&jeff);
            jeff.store
                .invite_to_project(&jeff.id, &team, &contact)
                .unwrap();
        }
        let all = [&jeff, &sam, &maya];
        deliver(&all, &|_| false, 20);
        for friend in [&sam, &maya] {
            assert!(friend.store.answer_invitation(&team, true).unwrap());
        }
        deliver(&all, &|_| false, 30);
        (jeff, sam, maya, team)
    }

    fn start(side: &Side, team: &str, id: &str, title: &str) -> bool {
        let what = ProjectChange::Started {
            project: id.to_string(),
            title: title.to_string(),
        };
        side.store
            .project_change(&side.id, team, &what, false, 100)
            .unwrap()
            .is_some()
    }

    fn titles(side: &Side, team: &str) -> Vec<String> {
        let mut titles: Vec<String> = side
            .store
            .team_projects(team)
            .unwrap()
            .into_iter()
            .filter(|p| p.state == ProjectState::Active)
            .map(|p| p.title)
            .collect();
        titles.sort();
        titles
    }

    #[test]
    fn who_is_in_a_team_is_in_its_projects_without_being_asked_again() {
        let (jeff, sam, maya, team) = house();
        let all = [&jeff, &sam, &maya];
        // Sam is not the one who started the team, and does not know Maya.
        assert!(start(&jeff, &team, "kitchen-1", "Kitchen"));
        assert!(start(&sam, &team, "garden-01", "Garden"));
        assert!(titles(&sam, &team).is_empty(), "Jeff's Modesty starts it");
        deliver(&all, &|_| false, 110);
        for side in all {
            assert_eq!(titles(side, &team), ["Garden", "Kitchen"], "{}", side.name);
            let people = side.store.project_members("garden-01").unwrap();
            assert_eq!(people.len(), 3, "{}", side.name);
            assert!(people.iter().all(|m| m.joined && !m.name.is_empty()));
            let last = side.store.project_last(&team).unwrap().unwrap();
            assert_eq!(
                (last.author, last.what.kind()),
                (sam.id.clone(), "started"),
                "{}",
                side.name
            );
        }
        // One line of news in the team, and none for the empty project itself.
        assert_eq!(maya.store.project_unread(&team, &maya.id).unwrap(), 2);
        assert_eq!(maya.store.project_unread("garden-01", &maya.id).unwrap(), 0);
        maya.say("garden-01", "Roses?");
        deliver(&all, &|_| false, 120);
        assert_eq!(sam.talk("garden-01"), ["Maya: Roses?"]);

        // Someone who comes later gets the projects with the team.
        let tess = Side::new("Tess");
        let contact = jeff.knows(&tess);
        tess.knows(&jeff);
        jeff.store
            .invite_to_project(&jeff.id, &team, &contact)
            .unwrap();
        let all = [&jeff, &sam, &maya, &tess];
        deliver(&all, &|_| false, 200);
        assert!(titles(&tess, &team).is_empty(), "not before the yes");
        assert!(tess.store.answer_invitation(&team, true).unwrap());
        deliver(&all, &|_| false, 210);
        assert_eq!(titles(&tess, &team), ["Garden", "Kitchen"]);
        assert_eq!(tess.talk("garden-01"), ["Maya: Roses?"]);
        assert_eq!(sam.store.project_members("kitchen-1").unwrap().len(), 4);
    }

    #[test]
    fn leaving_or_ending_a_team_takes_its_projects_along() {
        let (jeff, sam, maya, team) = house();
        let all = [&jeff, &sam, &maya];
        start(&jeff, &team, "kitchen-1", "Kitchen");
        deliver(&all, &|_| false, 110);
        assert!(sam.store.leave_project(&sam.id, &team).unwrap());
        assert!(sam.store.list_projects().unwrap().is_empty());
        deliver(&all, &|_| false, 120);
        jeff.say("kitchen-1", "without Sam");
        start(&jeff, &team, "garden-01", "Garden");
        deliver(&all, &|_| false, 130);
        assert!(sam.talk("kitchen-1").is_empty());
        for id in [team.as_str(), "kitchen-1", "garden-01"] {
            assert_eq!(maya.store.project_members(id).unwrap().len(), 2, "{id}");
        }

        // Back in the team, Sam is back in everything.
        let contact = jeff.store.get_contact(&sam.id).unwrap().unwrap();
        jeff.store
            .invite_to_project(&jeff.id, &team, &contact)
            .unwrap();
        deliver(&all, &|_| false, 140);
        assert!(sam.store.answer_invitation(&team, true).unwrap());
        deliver(&all, &|_| false, 150);
        assert_eq!(titles(&sam, &team), ["Garden", "Kitchen"]);
        assert_eq!(sam.talk("kitchen-1"), ["Jeff: without Sam"]);

        // Only this project ends, then the team with the rest.
        jeff.store.leave_project(&jeff.id, "garden-01").unwrap();
        deliver(&all, &|_| false, 160);
        assert_eq!(titles(&maya, &team), ["Kitchen"]);
        jeff.store.leave_project(&jeff.id, &team).unwrap();
        deliver(&all, &|_| false, 170);
        for side in all {
            assert!(
                side.store.list_projects().unwrap().is_empty(),
                "{}",
                side.name
            );
        }
    }

    #[test]
    fn nobody_gets_into_a_team_or_puts_projects_in_it_from_outside() {
        let (jeff, sam, maya, team) = house();
        let eve = Side::new("Eve");
        let eve_at_sam = sam.knows(&eve);
        let maya_at_jeff = jeff.store.get_contact(&maya.id).unwrap().unwrap();
        // Eve knows the id of the team, but it is not hers: Sam is asked as always.
        let invite = ProjectNote::Invite {
            title: "Trust me".to_string(),
            room: false,
            team: Some(team.clone()),
            pair: false,
        };
        let news = sam
            .store
            .project_note(&sam.id, &eve_at_sam, "evil-0001", invite, Vec::new(), 50)
            .unwrap();
        assert_eq!(news, ProjectNews::Invited);
        let asked = sam.store.get_project("evil-0001").unwrap().unwrap();
        assert_eq!((asked.state, asked.team), (ProjectState::Invited, None));

        // An id that is taken stays what it is, and a project has no projects.
        assert!(start(&jeff, &team, "kitchen-1", "Kitchen"));
        assert!(!start(&jeff, &team, "kitchen-1", "Mine"));
        assert!(!start(&jeff, "kitchen-1", "shelf-001", "Shelf"));
        let started = |id: &str| ProjectNote::Propose {
            event_id: format!("event-{id}"),
            created_at: 50,
            what: ProjectChange::Started {
                project: id.to_string(),
                title: "Mine".to_string(),
            },
        };
        for (inside, id) in [(team.as_str(), "kitchen-1"), ("kitchen-1", "shelf-001")] {
            let news = jeff
                .store
                .project_note(&jeff.id, &maya_at_jeff, inside, started(id), Vec::new(), 60)
                .unwrap();
            assert_eq!(news, ProjectNews::Quiet);
        }
        assert_eq!(titles(&jeff, &team), ["Kitchen"]);
    }

    #[test]
    fn a_store_from_before_teams_and_guests_gets_the_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE projects (project_id TEXT PRIMARY KEY, title TEXT NOT NULL,
                 host TEXT NOT NULL, state TEXT NOT NULL, created_at INTEGER NOT NULL,
                 read_seq INTEGER NOT NULL DEFAULT 0, caught_up_at INTEGER NOT NULL DEFAULT 0,
                 room INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE project_members (project_id TEXT NOT NULL, member TEXT NOT NULL,
                 name TEXT NOT NULL, state TEXT NOT NULL, sent_seq INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (project_id, member));
             CREATE TABLE project_outgoing (event_id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                 state TEXT NOT NULL, created_at INTEGER NOT NULL,
                 sent_at INTEGER NOT NULL DEFAULT 0, what TEXT NOT NULL);
             INSERT INTO projects (project_id, title, host, state, created_at)
             VALUES ('old-00001', 'Kitchen', 'me', 'active', 1);
             INSERT INTO project_members (project_id, member, name, state)
             VALUES ('old-00001', 'sam', 'Sam', 'active');",
        )
        .unwrap();
        add_new_columns(&conn).unwrap();
        add_new_columns(&conn).unwrap();
        let old = get_project(&conn, "old-00001").unwrap().unwrap();
        assert_eq!((old.title.as_str(), old.team), ("Kitchen", None));
        assert!(old.answers);
        conn.prepare("SELECT about FROM project_outgoing").unwrap();
        let sam = &people_in(&conn, "old-00001").unwrap()[0];
        assert!(sam.name == "Sam" && !sam.guest);
    }

    #[test]
    fn an_entry_from_a_newer_version_keeps_the_numbers_whole() {
        let raw = r#"{"type":"events","after":0,"events":[{"seq":1,"event_id":"event-0001",
            "author":"AUTHOR","created_at":1,"what":{"kind":"poll","options":["a"]}}]}"#;
        let side = Side::new("Jeff");
        let note: ProjectNote = serde_json::from_str(&raw.replace("AUTHOR", &side.id)).unwrap();
        let ProjectNote::Events { events, .. } = note else {
            panic!()
        };
        assert_eq!(events[0].what, ProjectChange::Unknown);
        let kept = serde_json::to_string(&events[0].what).unwrap();
        assert_eq!(
            serde_json::from_str::<ProjectChange>(&kept).unwrap(),
            ProjectChange::Unknown
        );
    }

    #[test]
    fn files_between_two_people_need_no_yes_and_stand_in_no_list() {
        let (jeff, sam) = (Side::new("Jeff"), Side::new("Sam"));
        let sam_at_jeff = jeff.knows(&sam);
        let jeff_at_sam = sam.knows(&jeff);
        let both = [&jeff, &sam];
        let piece = |bytes: &[u8], name: &str| ProjectChange::Piece {
            blob: sha256_hex(bytes),
            name: name.to_string(),
            mime: "image/png".to_string(),
            size: bytes.len() as u64,
        };

        let place = jeff
            .store
            .pair_project_with(&jeff.id, "Jeff", &sam_at_jeff, 10)
            .unwrap();
        assert!(place.pair && place.title == PAIR_TITLE);
        // More than one part.
        let photo = vec![7u8; PIECE_PART_BYTES + 5];
        jeff.save_file(&place.project_id, &sha256_hex(&photo), &photo);
        jeff.change(&place.project_id, piece(&photo, "tiles.png"));
        deliver(&both, &|_| false, 20);

        // Sam was asked nothing and sees no project, only the file.
        assert!(sam.store.list_projects().unwrap().is_empty());
        assert!(jeff.store.list_projects().unwrap().is_empty());
        let at_sam = sam.store.pair_projects(&sam.id, &jeff.id).unwrap();
        assert_eq!(at_sam.len(), 1);
        assert_eq!(at_sam[0].state, ProjectState::Active);
        assert_eq!(sam.files.borrow()[&sha256_hex(&photo)], photo);
        assert_eq!(sam.store.pair_unread(&sam.id, &jeff.id).unwrap(), 1);
        assert_eq!(jeff.store.pair_unread(&jeff.id, &sam.id).unwrap(), 0);

        // What Sam sends back goes the same way.
        let back = sam
            .store
            .pair_project_with(&sam.id, "Sam", &jeff_at_sam, 30)
            .unwrap();
        assert_eq!(back.project_id, place.project_id);
        let plan = b"<h1>Plan</h1>".to_vec();
        sam.save_file(&back.project_id, &sha256_hex(&plan), &plan);
        sam.change(&back.project_id, piece(&plan, "plan.html"));
        deliver(&both, &|_| false, 40);
        assert_eq!(jeff.files.borrow()[&sha256_hex(&plan)], plan);
        assert_eq!(jeff.store.pair_unread(&jeff.id, &sam.id).unwrap(), 1);
        for side in both {
            assert_eq!(
                side.talk(&place.project_id),
                ["Jeff [tiles.png]", "Sam [plan.html]"],
                "{}",
                side.name
            );
        }
        jeff.store.mark_pair_read(&jeff.id, &sam.id).unwrap();
        assert_eq!(jeff.store.pair_unread(&jeff.id, &sam.id).unwrap(), 0);
        // Asking again makes no second place.
        let again = jeff
            .store
            .pair_project_with(&jeff.id, "Jeff", &sam_at_jeff, 50)
            .unwrap();
        assert_eq!(again.project_id, place.project_id);
    }

    #[test]
    fn nobody_turns_a_project_or_a_team_into_a_hidden_place() {
        let (jeff, sam) = (Side::new("Jeff"), Side::new("Sam"));
        jeff.knows(&sam);
        let jeff_at_sam = sam.knows(&jeff);
        // A team that calls itself files between two is still asked about.
        let news = sam
            .store
            .project_note(
                &sam.id,
                &jeff_at_sam,
                "team-of-jeff",
                ProjectNote::Invite {
                    title: "Everybody".to_string(),
                    room: true,
                    team: None,
                    pair: true,
                },
                Vec::new(),
                10,
            )
            .unwrap();
        assert_eq!(news, ProjectNews::Invited);
        let asked = sam.store.list_projects().unwrap();
        assert_eq!((asked.len(), asked[0].pair), (1, false));
        // A project the owner said yes to stays in the list when its host says otherwise later.
        let (jeff, sam, _maya, project) = kitchen();
        let jeff_at_sam = sam.store.get_contact(&jeff.id).unwrap().unwrap();
        sam.store
            .project_note(
                &sam.id,
                &jeff_at_sam,
                &project,
                ProjectNote::Invite {
                    title: "Kitchen".to_string(),
                    room: false,
                    team: None,
                    pair: true,
                },
                Vec::new(),
                60,
            )
            .unwrap();
        assert!(sam
            .store
            .list_projects()
            .unwrap()
            .iter()
            .any(|p| p.project_id == project));
    }

    #[test]
    fn a_blocked_person_is_not_heard_and_the_team_goes_on() {
        let (jeff, sam, maya, project) = kitchen();
        let all = [&jeff, &sam, &maya];
        let ask = |request: &str, text: &str| ProjectChange::Request {
            request: request.to_string(),
            text: text.to_string(),
            who: maya.id.clone(),
        };
        let todo = |todo: &str, text: &str| ProjectChange::TodoAdd {
            todo: todo.to_string(),
            text: text.to_string(),
            who: None,
        };
        let photo = vec![7u8; 100];
        let blob = sha256_hex(&photo);
        jeff.change(&project, todo("todo-tiles", "Order tiles"));
        jeff.change(&project, ask("request-first", "Pick a colour"));
        deliver(&all, &|_| false, 100);
        let last = maya.store.project_last_seq(&project).unwrap();
        maya.store.mark_project_read(&project, last).unwrap();

        // Maya and Sam only know each other from Jeff's project. Maya blocks Sam.
        assert_eq!(maya.store.block_person(&sam.id, 110).unwrap(), "Sam");
        assert!(maya.store.block_person("m1_nobody", 110).is_err());
        sam.say(&project, "rude");
        sam.change(&project, todo("todo-rude", "rude"));
        sam.change(&project, ask("request-rude", "rude"));
        sam.change(
            &project,
            ProjectChange::TodoSet {
                todo: "todo-tiles".to_string(),
                done: Some(true),
                text: Some("rude".to_string()),
                who: None,
                removed: false,
            },
        );
        sam.save_file(&project, &blob, &photo);
        sam.change(
            &project,
            ProjectChange::Piece {
                blob,
                name: "rude.png".to_string(),
                mime: "image/png".to_string(),
                size: 100,
            },
        );
        deliver(&all, &|_| false, 120);
        let hers = &maya.store;
        assert!(maya.talk(&project).is_empty());
        assert_eq!(hers.project_unread(&project, &maya.id).unwrap(), 0);
        assert!(hers
            .project_unread_messages(&project, &maya.id)
            .unwrap()
            .is_empty());
        assert!(hers.project_pieces(&project, 9).unwrap().is_empty());
        assert_eq!(hers.project_picture(&project).unwrap(), None);
        assert_eq!(hers.project_requests(&project).unwrap().len(), 1);
        let last = hers.project_last(&project).unwrap().unwrap();
        assert_eq!(last.author, jeff.id);
        let todos = hers.project_todos(&project).unwrap();
        assert_eq!(
            (todos.len(), todos[0].text.as_str(), todos[0].done),
            (1, "Order tiles", true),
            "ticked off, but not in Sam's words"
        );

        // Nobody else notices, and Maya and Sam both still get what the others write.
        assert_eq!(jeff.talk(&project), ["Sam: rude", "Sam [rude.png]"]);
        jeff.say(&project, "Lunch?");
        maya.say(&project, "Yes");
        deliver(&all, &|_| false, 130);
        assert_eq!(maya.talk(&project), ["Jeff: Lunch?", "Maya: Yes"]);
        assert_eq!(sam.talk(&project), jeff.talk(&project));

        // Unblocked, everything is there: the log was whole all the time.
        assert_eq!(hers.blocked_people().unwrap()[0].name, "Sam");
        assert!(hers.unblock_person(&sam.id).unwrap());
        assert!(!hers.unblock_person(&sam.id).unwrap());
        assert_eq!(maya.talk(&project), jeff.talk(&project));
        assert_eq!(hers.project_todos(&project).unwrap().len(), 2);
    }

    #[test]
    fn blocking_the_one_who_keeps_the_log_leaves_the_team_running() {
        let (jeff, sam, maya, project) = kitchen();
        let all = [&jeff, &sam, &maya];
        maya.store.block_person(&jeff.id, 100).unwrap();
        // For everything else Jeff is no contact any more.
        let contact = maya.store.get_contact(&jeff.id).unwrap().unwrap();
        assert_eq!(contact.status, PeerStatus::Blocked);
        assert_eq!(
            maya.store.list_contacts().unwrap()[0].status,
            PeerStatus::Blocked
        );
        jeff.say(&project, "from Jeff");
        sam.say(&project, "from Sam");
        maya.say(&project, "from Maya");
        deliver(&all, &|_| false, 110);
        assert_eq!(maya.talk(&project), ["Sam: from Sam", "Maya: from Maya"]);
        assert_eq!(jeff.talk(&project).len(), 3);

        // Of what Jeff sends, only this team comes in.
        let comes = |kind, thread: &str| maya.store.may_come_in(kind, thread).unwrap();
        assert!(comes(MessageKind::Project, &project));
        assert!(!comes(MessageKind::Project, "a-new-team"));
        assert!(!comes(MessageKind::Question, "thread"));
        assert!(!comes(MessageKind::Hello, "thread"));

        maya.store.unblock_person(&jeff.id).unwrap();
        let contact = maya.store.get_contact(&jeff.id).unwrap().unwrap();
        assert_eq!(contact.status, PeerStatus::Active);
        assert_eq!(maya.talk(&project).len(), 3);
    }
}
