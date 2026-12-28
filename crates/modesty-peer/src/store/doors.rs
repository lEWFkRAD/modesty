//! The door of a team: its one link, who comes in by it, and who is a guest.
//!
//! A guest has no Modesty. Their browser has keys of its own and talks to the Modesty that
//! keeps the log, like everybody else in the team. What a guest can do there is less than what
//! others can, see [`guest_may`], and outside of the team they can do nothing.

use rusqlite::{params, Connection, OptionalExtension};

use super::projects::{
    active, append, count_people, get_project, insert_member, last_seq, member_leaves,
    member_state, new_id, queue_note, team_projects, Project,
};
use super::{PeerContact, PeerStatus, PeerStore};
use crate::error::{PeerError, Result};
use crate::link::TeamLink;
use crate::project::{DoorState, ProjectChange, ProjectNote, MAX_KNOCK_CHARS, MAX_PROJECT_PEOPLE};
use crate::{sha256_hex, MAX_CARD_NAME_CHARS};

/// Most people who can wait for a yes at one door.
const MAX_WAITING: u32 = 20;
/// A guest who has not been seen for this long gets nothing more until they are back. Their
/// page asks for what it missed.
const GUEST_AWAY_SECS: i64 = 7 * 86_400;
/// What a guest can add in an hour.
const GUEST_HOURLY_CHANGES: u32 = 120;
const GUEST_HOURLY_PIECES: u32 = 20;

pub(super) const DOOR_SCHEMA: &str = "
    -- The open link of a team or project whose log is kept here.
    CREATE TABLE IF NOT EXISTS project_doors (
        project_id TEXT PRIMARY KEY,
        link_id    TEXT NOT NULL,
        secret     TEXT NOT NULL,
        inv_hash   TEXT NOT NULL,
        ask_first  INTEGER NOT NULL DEFAULT 0,
        until      INTEGER NOT NULL
    );

    -- The link of a team that somebody else keeps, as they sent it.
    CREATE TABLE IF NOT EXISTS project_link_copies (
        project_id TEXT PRIMARY KEY,
        link       TEXT NOT NULL,
        ask_first  INTEGER NOT NULL,
        until      INTEGER NOT NULL
    );

    -- Contacts that are browsers. They are never shown as people the owner is connected with.
    CREATE TABLE IF NOT EXISTS peer_guests (
        peer_id TEXT PRIMARY KEY
    );

    -- Who came to a door. Kept for a no as well, so the same link does not ask twice.
    CREATE TABLE IF NOT EXISTS project_arrivals (
        project_id TEXT NOT NULL,
        peer_id    TEXT NOT NULL,
        link_id    TEXT NOT NULL,
        name       TEXT NOT NULL,
        said       TEXT NOT NULL,
        guest      INTEGER NOT NULL,
        state      TEXT NOT NULL,
        briefed    INTEGER NOT NULL DEFAULT 0,
        at         INTEGER NOT NULL,
        PRIMARY KEY (project_id, peer_id)
    );

    -- What is going on in a team, in a few words, for people who come in.
    CREATE TABLE IF NOT EXISTS project_briefs (
        project_id TEXT PRIMARY KEY,
        text       TEXT NOT NULL,
        seq        INTEGER NOT NULL,
        at         INTEGER NOT NULL
    );
";

/// The open link of a team whose log is kept here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Door {
    pub project_id: String,
    pub link: TeamLink,
    pub ask_first: bool,
    pub until: i64,
}

/// The link of a team that somebody else keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkCopy {
    pub link: String,
    pub ask_first: bool,
    pub until: i64,
}

/// Somebody who waits for a yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Knock {
    pub project_id: String,
    pub peer_id: String,
    pub name: String,
    /// The first words they want to say, if any.
    pub said: String,
    /// Comes from a browser, without a Modesty of their own.
    pub guest: bool,
    pub at: i64,
}

/// What became of somebody who used the link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arrival {
    /// They are in, under this name.
    In { name: String },
    /// They wait for a yes. `first` is false when they waited already.
    Waiting { first: bool },
    /// Nothing changed: they are in already, or they got a no.
    Nothing,
}

pub(super) fn is_guest(conn: &Connection, peer_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM peer_guests WHERE peer_id = ?1)",
        params![peer_id],
        |r| r.get(0),
    )?)
}

/// Whether a guest may send this. They write, share, tick things off and answer what they were
/// asked. They do not reword or remove what is on the list, start projects, or speak for a
/// Modesty they do not have.
pub(super) fn guest_may(note: &ProjectNote) -> bool {
    match note {
        ProjectNote::Propose { what, .. } => match what {
            ProjectChange::Message { by_modesty, .. } => !by_modesty,
            ProjectChange::TodoSet { text, removed, .. } => text.is_none() && !removed,
            ProjectChange::TodoAdd { .. }
            | ProjectChange::RequestSet { .. }
            | ProjectChange::Piece { .. } => true,
            _ => false,
        },
        ProjectNote::Want { .. }
        | ProjectNote::Part { .. }
        | ProjectNote::CatchUp { .. }
        | ProjectNote::Leave => true,
        _ => false,
    }
}

/// Whether a guest added so much lately that no more is taken.
pub(super) fn guest_is_too_busy(
    conn: &Connection,
    project_id: &str,
    guest: &str,
    now: i64,
) -> Result<bool> {
    let (changes, pieces): (u32, u32) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(kind = 'piece'), 0) FROM project_events
         WHERE project_id = ?1 AND author = ?2 AND created_at > ?3",
        params![project_id, guest, now - 3600],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let waiting: u32 = conn.query_row(
        "SELECT COUNT(*) FROM project_waiting WHERE project_id = ?1 AND author = ?2",
        params![project_id, guest],
        |r| r.get(0),
    )?;
    Ok(changes >= GUEST_HOURLY_CHANGES || pieces + waiting >= GUEST_HOURLY_PIECES)
}

fn row_to_door(r: &rusqlite::Row<'_>) -> rusqlite::Result<Door> {
    Ok(Door {
        project_id: r.get(0)?,
        link: TeamLink {
            id: r.get(1)?,
            secret: r.get(2)?,
        },
        ask_first: r.get(3)?,
        until: r.get(4)?,
    })
}

const DOOR_COLUMNS: &str = "d.project_id, d.link_id, d.secret, d.ask_first, d.until";

fn door(conn: &Connection, project_id: &str) -> Result<Option<Door>> {
    Ok(conn
        .query_row(
            &format!("SELECT {DOOR_COLUMNS} FROM project_doors d WHERE project_id = ?1"),
            params![project_id],
            row_to_door,
        )
        .optional()?)
}

fn write_door(conn: &Connection, door: &Door) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO project_doors
             (project_id, link_id, secret, inv_hash, ask_first, until)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            door.project_id,
            door.link.id,
            door.link.secret,
            sha256_hex(door.link.token()?.as_bytes()),
            door.ask_first,
            door.until
        ],
    )?;
    Ok(())
}

/// A team or project whose link the owner can give out. The projects of a team have none:
/// people come into the team.
fn with_door(conn: &Connection, me: &str, project_id: &str) -> Result<Option<Project>> {
    Ok(active(conn, project_id)?.filter(|p| p.host == me && p.team.is_none()))
}

/// Replaces the link. The old one lets nobody in any more, and copies of it are taken back.
/// Returns the id of the old one.
fn renew(conn: &Connection, project_id: &str) -> Result<Option<String>> {
    let Some(mut door) = door(conn, project_id)? else {
        return Ok(None);
    };
    let old = std::mem::take(&mut door.link).id;
    write_door(conn, &door)?;
    let mut stmt = conn.prepare(
        "SELECT member FROM project_members m JOIN projects p USING (project_id)
         WHERE m.project_id = ?1 AND m.state = 'active' AND m.guest = 0 AND m.member <> p.host",
    )?;
    let members = stmt
        .query_map(params![project_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for member in members {
        let gone = ProjectNote::Link {
            link: String::new(),
            ask_first: door.ask_first,
            until: 0,
        };
        queue_note(conn, project_id, &member, &gone)?;
    }
    Ok(Some(old))
}

/// A name nobody in the project has yet. Two people called Ben can be told apart, and nobody
/// can pass as someone who is there already, or as Modesty.
fn free_name(conn: &Connection, project_id: &str, member: &str, wanted: &str) -> Result<String> {
    let mut stmt = conn.prepare(
        "SELECT name FROM project_members
         WHERE project_id = ?1 AND member <> ?2 AND state <> 'left'",
    )?;
    let taken = stmt
        .query_map(params![project_id, member], |r| r.get::<_, String>(0))?
        .map(|name| Ok(plain(&name?)))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let wanted: String = wanted.split_whitespace().collect::<Vec<_>>().join(" ");
    let free = |name: &str| !taken.contains(&plain(name));
    if free(&wanted) && !plain(&wanted).contains("modesty") {
        return Ok(wanted);
    }
    for n in 1..=MAX_PROJECT_PEOPLE + 1 {
        let end = if n == 1 {
            " (guest)".to_string()
        } else {
            format!(" (guest {n})")
        };
        let start: String = wanted
            .chars()
            .take(MAX_CARD_NAME_CHARS - end.len())
            .collect();
        let name = format!("{}{end}", start.trim_end());
        if free(&name) {
            return Ok(name);
        }
    }
    Ok(format!("Guest {}", &new_id()[..6]))
}

/// A name without case and without anything that does not show.
fn plain(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Lets a guest in: into the project, and for a team into all of its projects.
fn guest_joins(
    conn: &Connection,
    project: &Project,
    peer_id: &str,
    name: &str,
    said: &str,
    now: i64,
) -> Result<Option<String>> {
    let id = project.project_id.as_str();
    if member_state(conn, id, peer_id)?.as_deref() == Some("active") {
        return Ok(None);
    }
    let name = free_name(conn, id, peer_id, name)?;
    add_guest(conn, project, peer_id, &name, now)?;
    if !said.is_empty() {
        let what = ProjectChange::Message {
            text: said.to_string(),
            by_modesty: false,
        };
        append(conn, id, &new_id(), peer_id, now, &what)?;
    }
    for p in team_projects(conn, id)? {
        add_guest(conn, &p, peer_id, &name, now)?;
    }
    Ok(Some(name))
}

/// Adds a guest who is allowed in to one project. The page is told what it is before the log
/// arrives. Files stay here until the page asks for them.
pub(super) fn add_guest(
    conn: &Connection,
    project: &Project,
    peer_id: &str,
    name: &str,
    now: i64,
) -> Result<()> {
    let id = project.project_id.as_str();
    let invite = ProjectNote::Invite {
        title: project.title.clone(),
        room: project.room,
        team: project.team.clone(),
        pair: false,
    };
    queue_note(conn, id, peer_id, &invite)?;
    insert_member(conn, id, peer_id, name, "invited", true)?;
    let joined = ProjectChange::Joined {
        member: peer_id.to_string(),
        name: name.to_string(),
        guest: true,
    };
    append(conn, id, &new_id(), peer_id, now, &joined)?;
    Ok(())
}

fn tell_door(conn: &Connection, project_id: &str, peer_id: &str, state: DoorState) -> Result<()> {
    queue_note(conn, project_id, peer_id, &ProjectNote::Door { state })
}

struct Came<'a> {
    door: &'a Door,
    contact: &'a PeerContact,
    said: &'a str,
    guest: bool,
    now: i64,
}

fn write_arrival(conn: &Connection, came: &Came<'_>, state: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO project_arrivals
             (project_id, peer_id, link_id, name, said, guest, state, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT DO UPDATE SET link_id = excluded.link_id, name = excluded.name,
             said = excluded.said, guest = excluded.guest, state = excluded.state,
             briefed = 0, at = excluded.at",
        params![
            came.door.project_id,
            came.contact.peer_id,
            came.door.link.id,
            came.contact.display_name,
            came.said,
            came.guest,
            state,
            came.now
        ],
    )?;
    Ok(())
}

/// Puts somebody among those who wait. A no stays a no for as long as the link is the same.
fn knock(conn: &Connection, came: &Came<'_>) -> Result<Arrival> {
    let (project_id, peer_id) = (came.door.project_id.as_str(), &came.contact.peer_id);
    let before: Option<(String, String)> = conn
        .query_row(
            "SELECT state, link_id FROM project_arrivals WHERE project_id = ?1 AND peer_id = ?2",
            params![project_id, peer_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let waits = before.as_ref().is_some_and(|(state, _)| state == "waiting");
    if before.is_some_and(|(state, link)| state == "no" && link == came.door.link.id) {
        if came.guest {
            tell_door(conn, project_id, peer_id, DoorState::No)?;
        }
        return Ok(Arrival::Nothing);
    }
    let waiting: u32 = conn.query_row(
        "SELECT COUNT(*) FROM project_arrivals WHERE project_id = ?1 AND state = 'waiting'",
        params![project_id],
        |r| r.get(0),
    )?;
    if !waits && waiting >= MAX_WAITING {
        if came.guest {
            tell_door(conn, project_id, peer_id, DoorState::Full)?;
        }
        return Ok(Arrival::Nothing);
    }
    write_arrival(conn, came, "waiting")?;
    if came.guest {
        tell_door(conn, project_id, peer_id, DoorState::Waiting)?;
    }
    Ok(Arrival::Waiting { first: !waits })
}

impl PeerStore {
    // ---- The link ----

    /// The link of a team or project whose log is kept here. Makes one when there is none, and
    /// lets it work until `until`. `None` when the owner does not keep this log.
    pub fn open_door(&self, me: &str, project_id: &str, until: i64) -> Result<Option<Door>> {
        let tx = self.write_tx()?;
        if with_door(&tx, me, project_id)?.is_none() {
            return Ok(None);
        }
        let now = chrono::Utc::now().timestamp();
        let door = match door(&tx, project_id)? {
            Some(old) if old.until > now => Door { until, ..old },
            // Nobody may come in by a link that was thought to be dead.
            Some(old) => Door {
                link: TeamLink::new(),
                until,
                ..old
            },
            None => Door {
                project_id: project_id.to_string(),
                link: TeamLink::new(),
                ask_first: false,
                until,
            },
        };
        write_door(&tx, &door)?;
        tx.commit()?;
        Ok(Some(door))
    }

    pub fn door(&self, project_id: &str) -> Result<Option<Door>> {
        door(&self.conn, project_id)
    }

    /// Whether somebody has to say yes before anyone comes in by the link.
    pub fn set_door_ask_first(&self, project_id: &str, ask_first: bool) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE project_doors SET ask_first = ?2 WHERE project_id = ?1",
            params![project_id, ask_first],
        )? > 0)
    }

    /// Makes a new link. The old one stops working. Returns the id of the old one.
    pub fn renew_door(&self, me: &str, project_id: &str) -> Result<Option<String>> {
        let tx = self.write_tx()?;
        if with_door(&tx, me, project_id)?.is_none() {
            return Ok(None);
        }
        let old = renew(&tx, project_id)?;
        tx.commit()?;
        Ok(old)
    }

    /// The door a token from a link belongs to, while it is open.
    pub fn door_of_token(&self, inv: &str, now: i64) -> Result<Option<Door>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {DOOR_COLUMNS} FROM project_doors d JOIN projects p USING (project_id)
                     WHERE d.inv_hash = ?1 AND d.until >= ?2 AND p.state = 'active'"
                ),
                params![sha256_hex(inv.as_bytes()), now],
                row_to_door,
            )
            .optional()?)
    }

    pub fn has_open_door(&self, now: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM project_doors WHERE until >= ?1)",
            params![now],
            |r| r.get(0),
        )?)
    }

    /// The link of somebody else's team, when they sent it and it still works.
    pub fn link_copy(&self, project_id: &str, now: i64) -> Result<Option<LinkCopy>> {
        Ok(self
            .conn
            .query_row(
                "SELECT link, ask_first, until FROM project_link_copies
                 WHERE project_id = ?1 AND until > ?2",
                params![project_id, now],
                |r| {
                    Ok(LinkCopy {
                        link: r.get(0)?,
                        ask_first: r.get(1)?,
                        until: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Asks whoever keeps the log of this team for its link. `false` when the owner is not in it.
    pub fn ask_for_link(&self, me: &str, project_id: &str) -> Result<bool> {
        let tx = self.write_tx()?;
        let Some(project) = active(&tx, project_id)?.filter(|p| p.host != me) else {
            return Ok(false);
        };
        let ask = ProjectNote::LinkAsk;
        let waiting: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM project_notes
                            WHERE project_id = ?1 AND to_peer = ?2 AND note = ?3)",
            params![project_id, project.host, serde_json::to_string(&ask)?],
            |r| r.get(0),
        )?;
        if !waiting {
            queue_note(&tx, project_id, &project.host, &ask)?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Sends the link to somebody in the team who asked for it.
    pub fn give_link(&self, project_id: &str, to: &str, copy: &LinkCopy) -> Result<()> {
        let note = ProjectNote::Link {
            link: copy.link.clone(),
            ask_first: copy.ask_first,
            until: copy.until,
        };
        queue_note(&self.conn, project_id, to, &note)
    }

    // ---- People at the door ----

    pub fn is_guest(&self, peer_id: &str) -> Result<bool> {
        is_guest(&self.conn, peer_id)
    }

    /// A browser came with the link of a team. The contact is written down as a guest, because
    /// its keys are needed to answer it.
    pub fn guest_arrives(
        &self,
        me: &str,
        door: &Door,
        contact: &PeerContact,
        said: &str,
        now: i64,
    ) -> Result<Arrival> {
        let tx = self.write_tx()?;
        let Some(project) = with_door(&tx, me, &door.project_id)? else {
            return Ok(Arrival::Nothing);
        };
        if self.get_contact(&contact.peer_id)?.is_none() {
            tx.execute(
                "INSERT INTO peer_guests (peer_id) VALUES (?1)",
                params![contact.peer_id],
            )?;
        } else if !is_guest(&tx, &contact.peer_id)? {
            return Err(PeerError::InvalidInvite(
                "a contact cannot come in as a guest".to_string(),
            ));
        }
        self.upsert_contact(&PeerContact {
            status: PeerStatus::Active,
            ..contact.clone()
        })?;
        let said: String = said.trim().chars().take(MAX_KNOCK_CHARS).collect();
        let came = Came {
            door,
            contact,
            said: &said,
            guest: true,
            now,
        };
        let (id, peer_id) = (project.project_id.as_str(), contact.peer_id.as_str());
        let arrival = if member_state(&tx, id, peer_id)?.as_deref() == Some("active") {
            Arrival::Nothing
        } else if count_people(&tx, id)? >= MAX_PROJECT_PEOPLE {
            tell_door(&tx, id, peer_id, DoorState::Full)?;
            Arrival::Nothing
        } else if door.ask_first {
            knock(&tx, &came)?
        } else {
            write_arrival(&tx, &came, "in")?;
            match guest_joins(&tx, &project, peer_id, &contact.display_name, &said, now)? {
                Some(name) => Arrival::In { name },
                None => Arrival::Nothing,
            }
        };
        tx.commit()?;
        Ok(arrival)
    }

    /// Somebody with a Modesty of their own came with the link, and a yes is needed first.
    pub fn knock_with_own_modesty(
        &self,
        door: &Door,
        contact: &PeerContact,
        now: i64,
    ) -> Result<Arrival> {
        let tx = self.write_tx()?;
        if member_state(&tx, &door.project_id, &contact.peer_id)?.as_deref() == Some("active") {
            return Ok(Arrival::Nothing);
        }
        let came = Came {
            door,
            contact,
            said: "",
            guest: false,
            now,
        };
        let arrival = knock(&tx, &came)?;
        tx.commit()?;
        Ok(arrival)
    }

    /// Who waits for a yes, the longest first. People whose door is gone do not count.
    pub fn knocks(&self) -> Result<Vec<Knock>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.project_id, a.peer_id, a.name, a.said, a.guest, a.at
             FROM project_arrivals a JOIN projects p USING (project_id)
             WHERE a.state = 'waiting' AND p.state = 'active' ORDER BY a.at, a.rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Knock {
                project_id: r.get(0)?,
                peer_id: r.get(1)?,
                name: r.get(2)?,
                said: r.get(3)?,
                guest: r.get(4)?,
                at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The yes or no to somebody at the door. A guest is in at once. Somebody with their own
    /// Modesty still has to be connected and invited; the caller does that. `None` when nobody
    /// waits under this id, or the team is full.
    pub fn answer_knock(
        &self,
        me: &str,
        project_id: &str,
        peer_id: &str,
        yes: bool,
        now: i64,
    ) -> Result<Option<Knock>> {
        let tx = self.write_tx()?;
        let Some(project) = with_door(&tx, me, project_id)? else {
            return Ok(None);
        };
        let Some(knock) = self
            .knocks()?
            .into_iter()
            .find(|k| k.project_id == project_id && k.peer_id == peer_id)
        else {
            return Ok(None);
        };
        if yes && count_people(&tx, project_id)? >= MAX_PROJECT_PEOPLE {
            return Ok(None);
        }
        tx.execute(
            "UPDATE project_arrivals SET state = ?3 WHERE project_id = ?1 AND peer_id = ?2",
            params![project_id, peer_id, if yes { "in" } else { "no" }],
        )?;
        if knock.guest && yes {
            guest_joins(&tx, &project, peer_id, &knock.name, &knock.said, now)?;
        } else if knock.guest {
            tell_door(&tx, project_id, peer_id, DoorState::No)?;
        } else if !yes {
            // The owner does not know them. Nothing is kept of them but the no.
            let gone = tx.execute(
                "DELETE FROM peer_contacts WHERE peer_id = ?1 AND status = ?2",
                params![peer_id, PeerStatus::PendingInbound.as_str()],
            )?;
            if gone > 0 {
                tx.execute(
                    "DELETE FROM peer_messages WHERE peer_id = ?1",
                    params![peer_id],
                )?;
            }
        }
        tx.commit()?;
        Ok(Some(knock))
    }

    /// Takes somebody out of a team, all its projects included. The link is renewed, so the old
    /// one does not let them back in. Returns the id of the old link, or `None` when the owner
    /// does not keep this log or nobody by that id is in it.
    pub fn take_out(
        &self,
        me: &str,
        project_id: &str,
        member: &str,
        now: i64,
    ) -> Result<Option<Option<String>>> {
        let tx = self.write_tx()?;
        let state = member_state(&tx, project_id, member)?;
        if with_door(&tx, me, project_id)?.is_none()
            || member == me
            || state.is_none_or(|s| s == "left")
        {
            return Ok(None);
        }
        // Nothing that was on its way to them goes out any more.
        for p in team_projects(&tx, project_id)?
            .iter()
            .map(|p| p.project_id.as_str())
            .chain([project_id])
        {
            tx.execute(
                "DELETE FROM project_notes WHERE project_id = ?1 AND to_peer = ?2",
                params![p, member],
            )?;
        }
        member_leaves(&tx, project_id, member, now)?;
        queue_note(&tx, project_id, member, &ProjectNote::Removed)?;
        let old = renew(&tx, project_id)?;
        tx.commit()?;
        Ok(Some(old))
    }

    /// Forgets guests who are in nothing, wait for nothing, and have been told.
    pub fn forget_old_guests(&self) -> Result<usize> {
        let tx = self.write_tx()?;
        let mut stmt = tx.prepare(
            "SELECT peer_id FROM peer_guests g
             WHERE NOT EXISTS (SELECT 1 FROM project_members m JOIN projects p USING (project_id)
                               WHERE m.member = g.peer_id AND m.state = 'active'
                                 AND p.state = 'active')
               AND NOT EXISTS (SELECT 1 FROM project_arrivals a JOIN projects p USING (project_id)
                               WHERE a.peer_id = g.peer_id AND a.state = 'waiting'
                                 AND p.state = 'active')
               AND NOT EXISTS (SELECT 1 FROM project_notes n WHERE n.to_peer = g.peer_id)",
        )?;
        let gone = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        for peer_id in &gone {
            for table in ["peer_contacts", "peer_guests"] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE peer_id = ?1"),
                    params![peer_id],
                )?;
            }
        }
        tx.commit()?;
        Ok(gone.len())
    }

    /// Whether this person's page is likely to be opened again. Everybody else always is.
    pub(super) fn is_awake(&self, contact: &PeerContact, now: i64) -> Result<bool> {
        let seen = contact.last_seen_at.unwrap_or(contact.created_at);
        Ok(seen > now - GUEST_AWAY_SECS || !self.is_guest(&contact.peer_id)?)
    }

    // ---- What is going on, for people who come in ----

    /// The last short account of what is going on, with the log number and time it was made at.
    pub fn project_brief(&self, project_id: &str) -> Result<Option<(String, i64, i64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT text, seq, at FROM project_briefs WHERE project_id = ?1",
                params![project_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    pub fn save_project_brief(&self, project_id: &str, text: &str, now: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO project_briefs (project_id, text, seq, at)
             VALUES (?1, ?2, ?3, ?4)",
            params![project_id, text, last_seq(&self.conn, project_id)?, now],
        )?;
        Ok(())
    }

    /// Guests who came in and were not told yet what is going on.
    pub fn new_guests(&self, project_id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT peer_id FROM project_arrivals
             WHERE project_id = ?1 AND guest = 1 AND state = 'in' AND briefed = 0",
        )?;
        let guests = stmt
            .query_map(params![project_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(guests)
    }

    /// Sends the last account to every guest who came in and has not got one. Returns how many.
    pub fn brief_new_guests(&self, project_id: &str) -> Result<usize> {
        let tx = self.write_tx()?;
        let Some((text, _, _)) = self.project_brief(project_id)? else {
            return Ok(0);
        };
        let mut stmt = tx.prepare(
            "UPDATE project_arrivals SET briefed = 1
             WHERE project_id = ?1 AND guest = 1 AND state = 'in' AND briefed = 0
             RETURNING peer_id",
        )?;
        let guests = stmt
            .query_map(params![project_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        for guest in &guests {
            queue_note(
                &tx,
                project_id,
                guest,
                &ProjectNote::Brief { text: text.clone() },
            )?;
        }
        tx.commit()?;
        Ok(guests.len())
    }
}

/// Forgets how somebody came in, when they left.
pub(super) fn forget_arrival(conn: &Connection, project_id: &str, peer_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM project_arrivals WHERE project_id = ?1 AND peer_id = ?2",
        params![project_id, peer_id],
    )?;
    Ok(())
}

/// Keeps the link somebody sent for their team, or takes it back when it is empty.
pub(super) fn receive_link(
    conn: &Connection,
    project_id: &str,
    link: &str,
    ask_first: bool,
    until: i64,
) -> Result<()> {
    if get_project(conn, project_id)?.is_none_or(|p| p.team.is_some()) {
        return Ok(());
    }
    if link.is_empty() {
        conn.execute(
            "DELETE FROM project_link_copies WHERE project_id = ?1",
            params![project_id],
        )?;
    } else if TeamLink::parse(link).is_some() {
        conn.execute(
            "INSERT OR REPLACE INTO project_link_copies (project_id, link, ask_first, until)
             VALUES (?1, ?2, ?3, ?4)",
            params![project_id, link, ask_first, until],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::store::{ProjectNews, ProjectState, TrustTier};
    use crate::{ProjectEvent, LINK_TTL_SECS};

    const ME: &str = "m1_host";

    fn contact(id: &str, name: &str) -> PeerContact {
        PeerContact {
            created_at: 100,
            last_seen_at: Some(100),
            trust_tier: TrustTier::AskFirst,
            ..PeerContact::new(
                id,
                name,
                "https://relay.example.com",
                "ik",
                "ek",
                PeerStatus::Active,
            )
        }
    }

    /// Everything the host would send now, by receiver, in order.
    fn sent(store: &PeerStore, now: i64) -> Vec<(String, String, ProjectNote)> {
        let mut out = Vec::new();
        while let Some(send) = store.next_project_send(ME, &HashSet::new(), now).unwrap() {
            assert!(out.len() < 200, "never comes to rest");
            store.project_sent(&send, now).unwrap();
            out.push((send.to.peer_id.clone(), send.project_id.clone(), send.note));
        }
        out
    }

    fn events(
        notes: &[(String, String, ProjectNote)],
        to: &str,
        project: &str,
    ) -> Vec<ProjectEvent> {
        notes
            .iter()
            .filter(|(t, p, _)| t == to && p == project)
            .flat_map(|(_, _, note)| match note {
                ProjectNote::Events { events, .. } => events.clone(),
                _ => Vec::new(),
            })
            .collect()
    }

    /// A team of the host and Maya with one project, and its open link.
    fn team() -> (PeerStore, String, String, Door) {
        let store = PeerStore::open_in_memory().unwrap();
        let team = store
            .create_project(ME, "Jeff", "Garden club", true, 10)
            .unwrap()
            .project_id;
        let maya = contact("m1_maya", "Maya");
        store.upsert_contact(&maya).unwrap();
        store.invite_to_project(ME, &team, &maya).unwrap();
        note(&store, &maya, &team, ProjectNote::Accept);
        let beds = "beds-0001".to_string();
        store
            .project_change(
                ME,
                &team,
                &ProjectChange::Started {
                    project: beds.clone(),
                    title: "Raised beds".to_string(),
                },
                false,
                20,
            )
            .unwrap()
            .unwrap();
        note(&store, &maya, &beds, ProjectNote::Accept);
        let door = store.open_door(ME, &team, i64::MAX).unwrap().unwrap();
        sent(&store, 30);
        (store, team, beds, door)
    }

    fn note(
        store: &PeerStore,
        from: &PeerContact,
        project: &str,
        note: ProjectNote,
    ) -> ProjectNews {
        store
            .project_note(ME, from, project, note, Vec::new(), 100)
            .unwrap()
    }

    fn propose(id: &str, what: ProjectChange) -> ProjectNote {
        ProjectNote::Propose {
            event_id: id.to_string(),
            created_at: 100,
            what,
        }
    }

    fn message(text: &str) -> ProjectChange {
        ProjectChange::Message {
            text: text.to_string(),
            by_modesty: false,
        }
    }

    #[test]
    fn a_guest_comes_straight_into_the_team_and_its_projects() {
        let (store, team, beds, door) = team();
        let ben = contact("m1_ben", "Ben");
        let token = door.link.token().unwrap();
        assert_eq!(
            store.door_of_token(&token, 100).unwrap(),
            Some(door.clone())
        );

        let came = store.guest_arrives(ME, &door, &ben, "", 100).unwrap();
        assert_eq!(
            came,
            Arrival::In {
                name: "Ben".to_string()
            }
        );
        assert!(store.is_guest("m1_ben").unwrap());
        assert!(
            store
                .list_contacts()
                .unwrap()
                .iter()
                .all(|c| c.peer_id != "m1_ben"),
            "a guest is not one of the owner's people"
        );
        for project in [&team, &beds] {
            let members = store.project_members(project).unwrap();
            let ben = members.iter().find(|m| m.id == "m1_ben").unwrap();
            assert!(ben.guest && ben.joined);
            assert!(!members.iter().any(|m| m.id == "m1_maya" && m.guest));
        }
        let notes = sent(&store, 100);
        let to_ben: Vec<_> = notes.iter().filter(|(to, _, _)| to == "m1_ben").collect();
        assert!(
            matches!(&to_ben[0], (_, p, ProjectNote::Invite { title, room: true, team: None, .. })
                if *p == team && title == "Garden club"),
            "the page hears what it is in before the log comes: {to_ben:?}"
        );
        assert_eq!(
            events(&notes, "m1_ben", &beds)[0].seq,
            1,
            "the log from the start"
        );
        assert!(events(&notes, "m1_maya", &team).iter().any(|e| matches!(
            &e.what,
            ProjectChange::Joined { name, guest: true, .. } if name == "Ben"
        )));
        // The same page once more changes nothing.
        let again = store.guest_arrives(ME, &door, &ben, "", 101).unwrap();
        assert_eq!(again, Arrival::Nothing);
        assert!(sent(&store, 101).is_empty());

        // A project that is started later has the guest in it too.
        note(
            &store,
            &contact("m1_maya", "Maya"),
            &team,
            propose(
                "event-01",
                ProjectChange::Started {
                    project: "seed-swap".to_string(),
                    title: "Seed swap".to_string(),
                },
            ),
        );
        let members = store.project_members("seed-swap").unwrap();
        assert!(members
            .iter()
            .any(|m| m.id == "m1_ben" && m.guest && m.joined));
        assert!(members.iter().any(|m| m.id == "m1_maya" && !m.joined));
    }

    #[test]
    fn a_guest_writes_and_ticks_off_and_does_nothing_else() {
        let (store, team, _, door) = team();
        let ben = contact("m1_ben", "Ben");
        store
            .project_change(
                ME,
                &team,
                &ProjectChange::TodoAdd {
                    todo: "todo-001".to_string(),
                    text: "Bring gloves".to_string(),
                    who: None,
                },
                false,
                90,
            )
            .unwrap();
        // Nothing before they are in, even with the keys of a guest.
        store.upsert_contact(&ben).unwrap();
        store
            .conn
            .execute("INSERT INTO peer_guests VALUES ('m1_ben')", [])
            .unwrap();
        assert_eq!(
            note(&store, &ben, &team, propose("event-00", message("hi"))),
            ProjectNews::Quiet
        );
        store.guest_arrives(ME, &door, &ben, "", 100).unwrap();
        sent(&store, 100);
        let len = store.project_last_seq(&team).unwrap();

        let tick = |removed, text: Option<&str>| ProjectChange::TodoSet {
            todo: "todo-001".to_string(),
            done: Some(true),
            text: text.map(str::to_string),
            who: Some("m1_ben".to_string()),
            removed,
        };
        for (id, what) in [
            ("event-01", message("I can bring them")),
            ("event-02", tick(false, None)),
        ] {
            assert!(
                matches!(
                    note(&store, &ben, &team, propose(id, what)),
                    ProjectNews::Events(_)
                ),
                "{id}"
            );
        }
        assert_eq!(store.project_last_seq(&team).unwrap(), len + 2);
        let todo = &store.project_todos(&team).unwrap()[0];
        assert!(todo.done && todo.who.as_deref() == Some("m1_ben"));

        for (id, what) in [
            (
                "event-11",
                ProjectChange::Message {
                    text: "I am Ben's Modesty".to_string(),
                    by_modesty: true,
                },
            ),
            ("event-12", tick(true, None)),
            ("event-13", tick(false, Some("Bring money"))),
            (
                "event-14",
                ProjectChange::Started {
                    project: "bens-own1".to_string(),
                    title: "Mine".to_string(),
                },
            ),
            (
                "event-15",
                ProjectChange::Request {
                    request: "request-1".to_string(),
                    text: "Send me the plans".to_string(),
                    who: ME.to_string(),
                },
            ),
        ] {
            assert_eq!(
                note(&store, &ben, &team, propose(id, what)),
                ProjectNews::Quiet,
                "{id}"
            );
        }
        for other in [
            ProjectNote::LinkAsk,
            ProjectNote::Accept,
            ProjectNote::Invite {
                title: "Free money".to_string(),
                room: false,
                team: None,
                pair: false,
            },
        ] {
            assert_eq!(
                note(&store, &ben, "bens-own2", other.clone()),
                ProjectNews::Quiet
            );
            assert_eq!(note(&store, &ben, &team, other), ProjectNews::Quiet);
        }
        assert_eq!(store.project_last_seq(&team).unwrap(), len + 2);
        assert_eq!(
            store.list_projects().unwrap().len(),
            2,
            "no project of a guest"
        );
        assert!(!store.invite_to_project(ME, &team, &ben).unwrap());

        // A guest cannot flood the chat.
        for n in 0..GUEST_HOURLY_CHANGES + 20 {
            note(
                &store,
                &ben,
                &team,
                propose(&format!("flood-{n:04}"), message("spam")),
            );
        }
        let by_ben = store
            .project_talk(&team, 1000)
            .unwrap()
            .iter()
            .filter(|e| e.author == "m1_ben" && matches!(e.what, ProjectChange::Message { .. }))
            .count();
        assert!(by_ben <= GUEST_HOURLY_CHANGES as usize, "{by_ben}");
    }

    #[test]
    fn who_knocks_waits_for_a_yes_and_sees_nothing_until_then() {
        let (store, team, beds, door) = team();
        store.set_door_ask_first(&team, true).unwrap();
        let door = store
            .door_of_token(&door.link.token().unwrap(), 100)
            .unwrap()
            .unwrap();
        assert!(door.ask_first);
        let (ben, eve) = (contact("m1_ben", "Ben"), contact("m1_eve", "Eve"));
        let came = store
            .guest_arrives(ME, &door, &ben, " Hi, it's Ben ", 100)
            .unwrap();
        assert_eq!(came, Arrival::Waiting { first: true });
        let came = store
            .guest_arrives(ME, &door, &ben, "Hi, it's Ben", 101)
            .unwrap();
        assert_eq!(came, Arrival::Waiting { first: false });
        store.guest_arrives(ME, &door, &eve, "", 102).unwrap();

        let notes = sent(&store, 102);
        assert!(
            notes
                .iter()
                .all(|(to, _, n)| to != "m1_ben" && to != "m1_eve"
                    || matches!(
                        n,
                        ProjectNote::Door {
                            state: DoorState::Waiting
                        }
                    )),
            "nothing about the team goes out before the yes: {notes:?}"
        );
        assert_eq!(
            note(&store, &ben, &team, ProjectNote::CatchUp { after: 0 }),
            ProjectNews::Quiet
        );
        assert!(sent(&store, 103).is_empty());

        let knocks = store.knocks().unwrap();
        assert_eq!(knocks.len(), 2);
        assert_eq!(
            (knocks[0].name.as_str(), knocks[0].said.as_str()),
            ("Ben", "Hi, it's Ben")
        );
        assert!(store
            .answer_knock(ME, &team, "m1_ben", true, 110)
            .unwrap()
            .is_some());
        assert!(store
            .answer_knock(ME, &team, "m1_ben", true, 110)
            .unwrap()
            .is_none());
        assert!(store
            .answer_knock(ME, &team, "m1_eve", false, 110)
            .unwrap()
            .is_some());
        assert!(store.knocks().unwrap().is_empty());

        let notes = sent(&store, 110);
        let log = events(&notes, "m1_ben", &team);
        assert!(matches!(&log.last().unwrap().what,
            ProjectChange::Message { text, .. } if text == "Hi, it's Ben"));
        assert_eq!(log.last().unwrap().author, "m1_ben");
        assert!(!events(&notes, "m1_ben", &beds).is_empty());
        let to_eve: Vec<_> = notes.iter().filter(|(to, _, _)| to == "m1_eve").collect();
        assert!(matches!(
            &to_eve[..],
            [(
                _,
                _,
                ProjectNote::Door {
                    state: DoorState::No
                }
            )]
        ));

        // A no stays a no, also when the page forgot it and the guest is gone from the list.
        assert_eq!(store.forget_old_guests().unwrap(), 1);
        assert!(store.get_contact("m1_eve").unwrap().is_none());
        assert_eq!(
            store.guest_arrives(ME, &door, &eve, "Please", 120).unwrap(),
            Arrival::Nothing
        );
        assert!(store.knocks().unwrap().is_empty());
        // With a new link they may ask again.
        store.renew_door(ME, &team).unwrap().unwrap();
        let door = store.door(&team).unwrap().unwrap();
        assert!(door.ask_first, "the switch stays as it was");
        let came = store.guest_arrives(ME, &door, &eve, "", 130).unwrap();
        assert_eq!(came, Arrival::Waiting { first: true });
    }

    #[test]
    fn who_is_taken_out_does_not_come_back_by_the_old_link() {
        let (store, team, beds, door) = team();
        let ben = contact("m1_ben", "Ben");
        store.guest_arrives(ME, &door, &ben, "", 100).unwrap();
        assert!(
            store.take_out(ME, &beds, "m1_ben", 105).unwrap().is_none(),
            "from the team only"
        );
        assert!(store.take_out(ME, &team, ME, 105).unwrap().is_none());
        let old = store.take_out(ME, &team, "m1_ben", 105).unwrap().unwrap();
        assert_eq!(old.as_deref(), Some(door.link.id.as_str()));
        let to_ben: Vec<_> = sent(&store, 105)
            .into_iter()
            .filter(|(to, _, _)| to == "m1_ben")
            .collect();
        assert!(
            matches!(&to_ben[..], [(_, p, ProjectNote::Removed)] if *p == team),
            "they hear that they are out and nothing else: {to_ben:?}"
        );
        for project in [&team, &beds] {
            assert!(store
                .project_members(project)
                .unwrap()
                .iter()
                .all(|m| m.id != "m1_ben"));
        }
        assert_eq!(
            note(
                &store,
                &ben,
                &team,
                propose("event-01", message("still here"))
            ),
            ProjectNews::Quiet
        );
        assert!(store
            .door_of_token(&door.link.token().unwrap(), 105)
            .unwrap()
            .is_none());
        assert_eq!(store.forget_old_guests().unwrap(), 1);
        assert!(!store.is_guest("m1_ben").unwrap());
        // Maya, who had asked for the link, hears that it is gone. So can she be taken out.
        assert!(store.take_out(ME, &team, "m1_maya", 106).unwrap().is_some());
        assert_eq!(store.project_members(&team).unwrap().len(), 1);
    }

    #[test]
    fn a_link_works_until_its_day_and_for_its_own_team() {
        let (store, team, beds, _) = team();
        assert!(
            store.open_door(ME, &beds, i64::MAX).unwrap().is_none(),
            "the team's link does it"
        );
        assert!(store
            .open_door("m1_maya", &team, i64::MAX)
            .unwrap()
            .is_none());
        let now = chrono::Utc::now().timestamp();
        let door = store
            .open_door(ME, &team, now + LINK_TTL_SECS)
            .unwrap()
            .unwrap();
        let token = door.link.token().unwrap();
        assert!(store.door_of_token(&token, now).unwrap().is_some());
        assert!(store
            .door_of_token(&token, now + LINK_TTL_SECS + 1)
            .unwrap()
            .is_none());
        assert!(store
            .door_of_token("AAAAAAAAAAAAAAAAAAAAAA", now)
            .unwrap()
            .is_none());
        // Looked up again, it is the same link for another week. A dead one never comes back.
        let same = store.open_door(ME, &team, now + 1).unwrap().unwrap();
        assert_eq!(same.link, door.link);
        store
            .conn
            .execute("UPDATE project_doors SET until = 5", [])
            .unwrap();
        assert!(!store.has_open_door(now).unwrap());
        let new = store.open_door(ME, &team, now + 1).unwrap().unwrap();
        assert_ne!(new.link, door.link);
        store.leave_project(ME, &team).unwrap();
        assert!(store.door(&team).unwrap().is_none());
        assert!(!store.has_open_door(now).unwrap());
    }

    #[test]
    fn nobody_passes_as_somebody_else() {
        let (store, team, _, door) = team();
        let named = |id: &str, name: &str| match store
            .guest_arrives(ME, &door, &contact(id, name), "", 100)
            .unwrap()
        {
            Arrival::In { name } => name,
            other => panic!("{other:?}"),
        };
        assert_eq!(named("m1_a", "Ben"), "Ben");
        assert_eq!(named("m1_b", " BEN "), "BEN (guest)");
        assert_eq!(named("m1_c", "ben"), "ben (guest 2)");
        assert_eq!(named("m1_d", "Maya"), "Maya (guest)");
        assert_eq!(named("m1_e", "Jeff's Modesty"), "Jeff's Modesty (guest)");
        assert_eq!(
            named("m1_f", &format!("M.a.y.a{}", " ".repeat(3))),
            "M.a.y.a (guest 2)"
        );
        let long = named("m1_g", &"x".repeat(MAX_CARD_NAME_CHARS));
        let longer = named("m1_h", &"x".repeat(MAX_CARD_NAME_CHARS));
        assert_ne!(long, longer);
        assert!(longer.chars().count() <= MAX_CARD_NAME_CHARS, "{longer}");

        // Somebody the owner is connected with never turns into a guest.
        let maya = contact("m1_maya", "Maya");
        assert!(store.guest_arrives(ME, &door, &maya, "", 100).is_err());
        assert!(!store.is_guest("m1_maya").unwrap());
        assert_eq!(store.get_contact("m1_maya").unwrap().unwrap(), maya);

        // Thirty people and no more.
        for n in 0..40 {
            let id = format!("m1_x{n}");
            store
                .guest_arrives(ME, &door, &contact(&id, &id), "", 100)
                .unwrap();
        }
        assert_eq!(
            store.project_members(&team).unwrap().len(),
            MAX_PROJECT_PEOPLE as usize
        );
        assert!(sent(&store, 100).iter().any(|(to, _, n)| to == "m1_x39"
            && *n
                == ProjectNote::Door {
                    state: DoorState::Full
                }));
    }

    #[test]
    fn a_page_that_is_closed_for_long_catches_up_when_it_is_back() {
        let (store, team, _, door) = team();
        let ben = contact("m1_ben", "Ben");
        store.guest_arrives(ME, &door, &ben, "", 100).unwrap();
        sent(&store, 100);
        let later = 100 + GUEST_AWAY_SECS + 1;
        store
            .project_change(ME, &team, &message("Anyone?"), false, later)
            .unwrap();
        let notes = sent(&store, later);
        assert!(events(&notes, "m1_ben", &team).is_empty());
        assert!(
            !events(&notes, "m1_maya", &team).is_empty(),
            "everybody else still gets it"
        );
        store
            .conn
            .execute(
                "UPDATE peer_contacts SET last_seen_at = ?1 WHERE peer_id = 'm1_ben'",
                params![later],
            )
            .unwrap();
        assert_eq!(events(&sent(&store, later), "m1_ben", &team).len(), 1);
    }

    #[test]
    fn a_picture_goes_to_a_guest_only_when_the_page_asks() {
        let (store, team, _, door) = team();
        let ben = contact("m1_ben", "Ben");
        store.guest_arrives(ME, &door, &ben, "", 100).unwrap();
        let blob = sha256_hex(b"picture");
        store
            .blob_ready(&team, &blob, 7, "/tmp/picture.png")
            .unwrap();
        let what = ProjectChange::Piece {
            blob: blob.clone(),
            name: "picture.png".to_string(),
            mime: "image/png".to_string(),
            size: 7,
        };
        store.project_change(ME, &team, &what, false, 100).unwrap();
        let parts = |notes: &[(String, String, ProjectNote)]| -> Vec<String> {
            notes
                .iter()
                .filter(|(_, _, n)| matches!(n, ProjectNote::Part { .. }))
                .map(|(to, _, _)| to.clone())
                .collect()
        };
        assert_eq!(parts(&sent(&store, 100)), ["m1_maya"]);
        note(
            &store,
            &ben,
            &team,
            ProjectNote::Want {
                blob: sha256_hex(b"other"),
            },
        );
        assert!(parts(&sent(&store, 100)).is_empty());
        note(&store, &ben, &team, ProjectNote::Want { blob });
        assert_eq!(parts(&sent(&store, 100)), ["m1_ben"]);
    }

    #[test]
    fn what_is_going_on_is_told_once_to_each_guest() {
        let (store, team, _, door) = team();
        store
            .guest_arrives(ME, &door, &contact("m1_ben", "Ben"), "", 100)
            .unwrap();
        assert_eq!(
            store.brief_new_guests(&team).unwrap(),
            0,
            "nothing written yet"
        );
        store
            .save_project_brief(&team, "The beds go in on Saturday.", 100)
            .unwrap();
        assert_eq!(store.new_guests(&team).unwrap().len(), 1);
        assert_eq!(store.brief_new_guests(&team).unwrap(), 1);
        assert_eq!(store.brief_new_guests(&team).unwrap(), 0);
        assert!(store.new_guests(&team).unwrap().is_empty());
        let (text, seq, at) = store.project_brief(&team).unwrap().unwrap();
        assert_eq!((text.as_str(), at), ("The beds go in on Saturday.", 100));
        assert_eq!(seq, store.project_last_seq(&team).unwrap());
        let briefs = sent(&store, 100)
            .into_iter()
            .filter(|(_, _, n)| matches!(n, ProjectNote::Brief { .. }))
            .count();
        assert_eq!(briefs, 1);
    }

    #[test]
    fn somebody_in_the_team_gets_its_link_from_whoever_keeps_it() {
        let (store, team, _, door) = team();
        let maya = contact("m1_maya", "Maya");
        assert_eq!(
            note(&store, &maya, &team, ProjectNote::LinkAsk),
            ProjectNews::LinkWanted
        );
        assert_eq!(
            note(
                &store,
                &contact("m1_who", "Who"),
                &team,
                ProjectNote::LinkAsk
            ),
            ProjectNews::Quiet
        );
        let copy = LinkCopy {
            link: door
                .link
                .url("https://relay.example.com", "Garden club", None),
            ask_first: false,
            until: 500,
        };
        store.give_link(&team, "m1_maya", &copy).unwrap();
        let [(_, _, link)] = &sent(&store, 100)[..] else {
            panic!("one note");
        };

        // On Maya's side.
        let hers = PeerStore::open_in_memory().unwrap();
        let jeff = contact(ME, "Jeff");
        hers.upsert_contact(&jeff).unwrap();
        let gets = |from: &PeerContact, note: ProjectNote| {
            hers.project_note("m1_maya", from, &team, note, Vec::new(), 100)
                .unwrap()
        };
        let invite = ProjectNote::Invite {
            title: "Garden club".to_string(),
            room: true,
            team: None,
            pair: false,
        };
        gets(&jeff, invite);
        hers.answer_invitation(&team, true).unwrap();
        gets(
            &jeff,
            ProjectNote::Events {
                after: 0,
                events: Vec::new(),
            },
        );
        assert_eq!(
            hers.get_project(&team).unwrap().unwrap().state,
            ProjectState::Active
        );
        assert!(hers.ask_for_link("m1_maya", &team).unwrap());
        assert!(
            !store.ask_for_link(ME, &team).unwrap(),
            "the owner of the log has it"
        );
        gets(&jeff, link.clone());
        assert_eq!(hers.link_copy(&team, 100).unwrap(), Some(copy));
        assert_eq!(hers.link_copy(&team, 501).unwrap(), None);
        // Nobody else can slip in a link of their own.
        let sam = contact("m1_sam", "Sam");
        gets(
            &sam,
            ProjectNote::Link {
                link: String::new(),
                ask_first: false,
                until: 0,
            },
        );
        assert!(hers.link_copy(&team, 100).unwrap().is_some());
        gets(
            &jeff,
            ProjectNote::Link {
                link: String::new(),
                ask_first: false,
                until: 0,
            },
        );
        assert_eq!(hers.link_copy(&team, 100).unwrap(), None);
    }
}
