//! What Modestys say to each other about a shared project ([`MessageKind::Project`]).
//!
//! The person who starts a project keeps its log: every message, to-do and piece is an event
//! with a number. The others send their changes to that person's Modesty, which numbers them and
//! passes them on. So the people in a project only have to be connected with the one who started
//! it, and a Modesty that was switched off asks for what came after the last number it has.
//!
//! A team is a project without an end that has projects of its own. Whoever is in the team is in
//! all of them. The one who started the team keeps the logs of its projects too, because only
//! that Modesty is connected with everybody.
//!
//! A guest is somebody without a Modesty, who came in by the link of the team. Their browser
//! speaks the same language, see [`crate::link`], and may say less of it.
//!
//! [`MessageKind::Project`]: crate::MessageKind::Project

use serde::{Deserialize, Serialize};

use crate::envelope::{is_valid_peer_id_shape, InnerPayload, MessageKind, PayloadMeta};
use crate::error::{PeerError, Result};
use crate::{PeerArtifact, DEFAULT_MAX_HOPS};

pub const MAX_PROJECT_TITLE_CHARS: usize = 60;
pub const MAX_PROJECT_TEXT_CHARS: usize = 4_000;
pub const MAX_TODO_CHARS: usize = 200;
pub const MAX_PIECE_NAME_CHARS: usize = 96;
/// Largest picture, page or file that can be put in a project.
pub const MAX_PIECE_BYTES: u64 = 4 * 1024 * 1024;
/// Pieces travel in parts of this size: base64 and encryption still fit one envelope.
pub const PIECE_PART_BYTES: usize = 120 * 1024;
/// Longest account of what is going on that a guest gets when they come in.
pub const MAX_BRIEF_CHARS: usize = 600;
/// Longest first words of somebody who waits to be let in.
pub const MAX_KNOCK_CHARS: usize = 500;
const MAX_LINK_CHARS: usize = 400;
/// Most people in one project or team, the one who started it included.
pub const MAX_PROJECT_PEOPLE: u32 = 30;

/// One change to a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectChange {
    Message {
        text: String,
        /// Written by the author's Modesty, because the author asked it something.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        by_modesty: bool,
    },
    TodoAdd {
        todo: String,
        text: String,
        /// Who does it, when that is settled.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        who: Option<String>,
    },
    /// Changes what is given and leaves the rest. An empty `who` means nobody.
    TodoSet {
        todo: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        done: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        who: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Asks one person to have something done. It is shown and nothing more: no Modesty acts on
    /// it by itself.
    Request {
        request: String,
        text: String,
        who: String,
    },
    /// The answer of the person who was asked.
    RequestSet {
        request: String,
        state: RequestState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A picture, page or file. `blob` is the SHA-256 of its content.
    Piece {
        blob: String,
        name: String,
        mime: String,
        size: u64,
    },
    Joined {
        member: String,
        name: String,
        /// In a browser, without a Modesty of their own.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        guest: bool,
    },
    Left {
        member: String,
    },
    Renamed {
        title: String,
    },
    /// Somebody goes by a new name. Written by the one who keeps the log, who heard it from them.
    Named {
        member: String,
        name: String,
        was: String,
    },
    /// In the log of a team: someone started a project in it.
    Started {
        project: String,
        title: String,
    },
    /// Something a newer version knows. Kept in the log so the numbers stay whole.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Open,
    Accepted,
    Declined,
    Done,
}

fn bad(what: &str) -> PeerError {
    PeerError::InvalidEnvelope(format!("project: {what}"))
}

fn check_text(text: &str, max: usize, what: &str) -> Result<()> {
    if text.trim().is_empty() || text.chars().count() > max {
        return Err(bad(what));
    }
    Ok(())
}

/// Ids are made by another Modesty and end up in file paths and web addresses.
pub fn is_project_id_shape(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// `blob` ids are lowercase SHA-256 in hex.
pub fn is_blob_id_shape(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl ProjectChange {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Message { .. } => "message",
            Self::TodoAdd { .. } => "todo_add",
            Self::TodoSet { .. } => "todo_set",
            Self::Request { .. } => "request",
            Self::RequestSet { .. } => "request_set",
            Self::Piece { .. } => "piece",
            Self::Joined { .. } => "joined",
            Self::Left { .. } => "left",
            Self::Renamed { .. } => "renamed",
            Self::Named { .. } => "named",
            Self::Started { .. } => "started",
            Self::Unknown => "unknown",
        }
    }

    /// Whether a person in the project may make this change. The rest is for the one who
    /// started it.
    pub fn anyone_may(&self) -> bool {
        matches!(
            self,
            Self::Message { .. }
                | Self::TodoAdd { .. }
                | Self::TodoSet { .. }
                | Self::Request { .. }
                | Self::RequestSet { .. }
                | Self::Piece { .. }
                | Self::Started { .. }
        )
    }

    /// Checks sizes and ids. Every change that comes in from outside passes through here.
    pub fn check(&self) -> Result<()> {
        let who_ok = |who: &Option<String>| {
            who.as_deref()
                .is_none_or(|w| w.is_empty() || is_valid_peer_id_shape(w))
        };
        match self {
            Self::Message { text, .. } => {
                check_text(text, MAX_PROJECT_TEXT_CHARS, "message is empty or too long")
            }
            Self::TodoAdd { todo, text, who } => {
                if !is_project_id_shape(todo) || !who_ok(who) {
                    return Err(bad("bad to-do id"));
                }
                check_text(text, MAX_TODO_CHARS, "to-do is empty or too long")
            }
            Self::TodoSet {
                todo, text, who, ..
            } => {
                if !is_project_id_shape(todo) || !who_ok(who) {
                    return Err(bad("bad to-do id"));
                }
                text.as_deref().map_or(Ok(()), |t| {
                    check_text(t, MAX_TODO_CHARS, "to-do is empty or too long")
                })
            }
            Self::Request { request, text, who } => {
                if !is_project_id_shape(request) || !is_valid_peer_id_shape(who) {
                    return Err(bad("bad request id"));
                }
                check_text(text, MAX_PROJECT_TEXT_CHARS, "request is empty or too long")
            }
            Self::RequestSet { request, note, .. } => {
                if !is_project_id_shape(request) {
                    return Err(bad("bad request id"));
                }
                note.as_deref().map_or(Ok(()), |n| {
                    check_text(n, MAX_PROJECT_TEXT_CHARS, "note is empty or too long")
                })
            }
            Self::Piece {
                blob,
                name,
                mime,
                size,
            } => {
                if !is_blob_id_shape(blob) || *size == 0 || *size > MAX_PIECE_BYTES {
                    return Err(bad("piece is empty or too large"));
                }
                if mime.len() > 100 || !mime.is_ascii() {
                    return Err(bad("bad piece type"));
                }
                check_text(name, MAX_PIECE_NAME_CHARS, "bad piece name")
            }
            Self::Joined { member, name, .. } => {
                if !is_valid_peer_id_shape(member) {
                    return Err(bad("bad member id"));
                }
                check_text(name, crate::MAX_CARD_NAME_CHARS, "bad member name")
            }
            Self::Named { member, name, was } => {
                if !is_valid_peer_id_shape(member) {
                    return Err(bad("bad member id"));
                }
                check_text(was, crate::MAX_CARD_NAME_CHARS, "bad member name")?;
                check_text(name, crate::MAX_CARD_NAME_CHARS, "bad member name")
            }
            Self::Left { member } => {
                if !is_valid_peer_id_shape(member) {
                    return Err(bad("bad member id"));
                }
                Ok(())
            }
            Self::Renamed { title } => {
                check_text(title, MAX_PROJECT_TITLE_CHARS, "title is empty or too long")
            }
            Self::Started { project, title } => {
                if !is_project_id_shape(project) {
                    return Err(bad("bad project id"));
                }
                check_text(title, MAX_PROJECT_TITLE_CHARS, "title is empty or too long")
            }
            Self::Unknown => Ok(()),
        }
    }
}

/// A change with its place in the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEvent {
    pub seq: i64,
    pub event_id: String,
    pub author: String,
    pub created_at: i64,
    pub what: ProjectChange,
}

/// What a guest at the door is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoorState {
    /// The one who decides knows they are there.
    Waiting,
    No,
    /// Too many people are in, or are waiting.
    Full,
}

/// One message between two Modestys about a project. The project is the thread id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProjectNote {
    /// To a contact: do you want to be in this project?
    Invite {
        title: String,
        /// A team instead of a project.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        room: bool,
        /// The team this project belongs to. Who is in that team needs no question.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team: Option<String>,
        /// Not a project anybody sees: the way files travel between two people who write to
        /// each other. A Modesty that knows this says yes by itself and shows the files in
        /// their conversation. An older one shows an invitation, and the files after a yes.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pair: bool,
    },
    Accept,
    Decline,
    /// To someone in the project: the log after number `after`.
    Events {
        after: i64,
        events: Vec<ProjectEvent>,
    },
    /// To the one who keeps the log: please add this.
    Propose {
        event_id: String,
        created_at: i64,
        what: ProjectChange,
    },
    /// Something is missing; send the log again after number `after`.
    CatchUp {
        after: i64,
    },
    /// The content of a piece never arrived; send it again.
    Want {
        blob: String,
    },
    /// One part of a piece. The content is the attachment.
    Part {
        blob: String,
        index: u32,
        count: u32,
    },
    Leave,
    /// The project ended, or you were taken out of it.
    Removed,
    /// To the one who keeps the log: what is the link that lets people in?
    LinkAsk,
    /// The link, to somebody who asked. An empty one takes back the last.
    Link {
        link: String,
        ask_first: bool,
        until: i64,
    },
    /// To a guest who is not in yet.
    Door {
        state: DoorState,
    },
    /// To a guest who came in: what is going on, in a few words.
    Brief {
        text: String,
    },
}

impl ProjectNote {
    /// Wraps the note for sending. `part` is the content that goes with [`Self::Part`].
    pub fn payload(&self, project_id: &str, part: Option<&[u8]>) -> Result<InnerPayload> {
        Ok(InnerPayload {
            kind: MessageKind::Project,
            thread_id: project_id.to_string(),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to: None,
            subject: None,
            body: serde_json::to_string(self)?,
            artifacts: part
                .map(|bytes| PeerArtifact {
                    name: "part".to_string(),
                    mime_type: "application/octet-stream".to_string(),
                    content: crate::encode_b64url(bytes),
                })
                .into_iter()
                .collect(),
            meta: PayloadMeta::default(),
            card_uri: None,
            invite_token: None,
        })
    }

    /// Reads and checks a note that came in, with the content of a [`Self::Part`].
    pub fn from_payload(payload: &InnerPayload) -> Result<(Self, Vec<u8>)> {
        if !is_project_id_shape(&payload.thread_id) {
            return Err(bad("bad project id"));
        }
        let note: Self = serde_json::from_str(&payload.body)?;
        let mut part = Vec::new();
        match &note {
            Self::Invite { title, team, .. } => {
                if team.as_deref().is_some_and(|t| !is_project_id_shape(t)) {
                    return Err(bad("bad team id"));
                }
                check_text(title, MAX_PROJECT_TITLE_CHARS, "title is empty or too long")?;
            }
            Self::Events { events, .. } => {
                for event in events {
                    if !is_project_id_shape(&event.event_id)
                        || !is_valid_peer_id_shape(&event.author)
                    {
                        return Err(bad("bad event id"));
                    }
                    event.what.check()?;
                }
            }
            Self::Propose { event_id, what, .. } => {
                if !is_project_id_shape(event_id) || !what.anyone_may() {
                    return Err(bad("change not allowed"));
                }
                what.check()?;
            }
            Self::Want { blob } if !is_blob_id_shape(blob) => return Err(bad("bad piece id")),
            Self::Link { link, .. } if link.len() > MAX_LINK_CHARS => {
                return Err(bad("link is too long"))
            }
            Self::Part { blob, index, count } => {
                if !is_blob_id_shape(blob) || index >= count {
                    return Err(bad("bad piece part"));
                }
                let data = payload
                    .artifacts
                    .first()
                    .ok_or_else(|| bad("piece part has no content"))?;
                part = crate::decode_b64url(&data.content)?;
                if part.is_empty() || part.len() > PIECE_PART_BYTES {
                    return Err(bad("bad piece part"));
                }
            }
            _ => {}
        }
        Ok((note, part))
    }
}

/// How many parts a piece of `size` bytes travels in.
pub fn part_count(size: u64) -> u32 {
    u32::try_from(size.div_ceil(PIECE_PART_BYTES as u64)).unwrap_or(u32::MAX)
}
