//! People and shared projects as the apps show them.
//!
//! `/api/peers` speaks of contacts, threads and envelopes. This is the same data in the shape a
//! person sees: one list of people and projects, the cards that wait for the owner, and what is
//! inside one project. Every app gets the words and the order from here, so they agree.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use modesty_core::peers::{name_is_fixed, own_name};
use modesty_core::{project_work, projects, ModestyRuntime};
use modesty_peer::{
    choices, tags, ContactCard, Knock, MessageDirection, MessageKind, PeerContact, PeerError,
    PeerIdentity, PeerMessageRow, PeerStatus, PeerStore, Project, ProjectChange, ProjectEvent,
    ProjectMember, ProjectRequest, ProjectState, RequestState, TrustTier, MAX_PROJECT_TITLE_CHARS,
    STATUS_DRAFT,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::attachments::decode_upload_b64;
use crate::peers::{
    add_by_card, api_peers_send, err_json, json_no_store, mint_card_for_runtime,
    render_card_qr_svg, AddPeerReq, CardQuery, SendPeerReq,
};
use crate::peers_worker::{
    audit_peer_event, load_peer_config, open_identity_and_store, save_peer_config,
    PeerWorkerRegistry,
};
use crate::routes::preview::allowed_file;
use crate::team_link::{forget_at_relay, publish_again, read_team_link};

/// How long an opened project link waits for the other side to say yes.
const LINK_WAIT_SECS: i64 = 7 * 86_400;
const TALK_SHOWN: usize = 200;
const PIECES_SHOWN: u32 = 60;

/// Why something did not work, in words the app can show.
pub struct Fail(StatusCode, String);

impl Fail {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(status, message.into())
    }
}

/// The words alone: they say what went wrong, and never what people wrote.
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

pub(crate) type Reply = std::result::Result<Response, Fail>;

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        err_json(self.0, self.1)
    }
}

impl From<PeerError> for Fail {
    fn from(e: PeerError) -> Self {
        broken(e)
    }
}

pub(crate) fn bad(message: impl Into<String>) -> Fail {
    Fail(StatusCode::BAD_REQUEST, message.into())
}

fn broken(e: impl std::fmt::Display) -> Fail {
    Fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

pub(crate) fn not_there(what: &str) -> Fail {
    Fail(StatusCode::NOT_FOUND, format!("{what} not found"))
}

pub(crate) fn done(mut body: Value) -> Reply {
    body["ok"] = json!(true);
    Ok(json_no_store(StatusCode::OK, body))
}

pub(crate) fn open(rt: &ModestyRuntime) -> std::result::Result<(PeerIdentity, PeerStore), Fail> {
    open_identity_and_store(&rt.data_dir_path()).map_err(broken)
}

fn first_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(120) {
        Some((cut, _)) => format!("{}…", line[..cut].trim_end()),
        None => line,
    }
}

// ---------------------------------------------------------------------------
// The list and the cards
// ---------------------------------------------------------------------------

/// Names of the people in a project, with the owner as "You".
struct Names {
    me: String,
    names: Vec<(String, String)>,
}

impl Names {
    fn load(store: &PeerStore, me: &str, project_id: &str) -> modesty_peer::Result<Self> {
        Ok(Self {
            me: me.to_string(),
            names: store.project_names(project_id)?,
        })
    }

    fn of(&self, id: &str) -> String {
        if id == self.me {
            return "You".to_string();
        }
        self.names
            .iter()
            .find(|(member, _)| member == id)
            .map_or_else(|| "Someone".to_string(), |(_, name)| name.clone())
    }

    /// One log entry in a few words, for the line under a project's name.
    fn line(&self, event: &ProjectEvent) -> String {
        let who = self.of(&event.author);
        match &event.what {
            ProjectChange::Message { text, by_modesty } => {
                let text = first_line(text);
                if *by_modesty && event.author == self.me {
                    format!("Modesty: {text}")
                } else if *by_modesty {
                    format!("{who}'s Modesty: {text}")
                } else {
                    format!("{who}: {text}")
                }
            }
            ProjectChange::Piece { name, .. } => format!("{who} shared {name}"),
            ProjectChange::TodoAdd { text, .. } => format!("To do: {}", first_line(text)),
            ProjectChange::Request {
                text, who: asked, ..
            } => {
                format!("{who} asked {}: {}", self.of(asked), first_line(text))
            }
            ProjectChange::Joined { .. } => format!("{who} joined"),
            ProjectChange::Started { title, .. } => format!("{who} started {title}"),
            _ => String::new(),
        }
    }
}

fn is_talk(m: &PeerMessageRow) -> bool {
    let said = matches!(
        m.kind,
        MessageKind::Question
            | MessageKind::Reply
            | MessageKind::TaskHandoff
            | MessageKind::Artifact
    );
    said && (m.direction == MessageDirection::Inbound || m.status == "sent")
}

/// Files the owner and this person sent each other, the oldest first. Each is an entry of the
/// conversation, like a message.
fn person_files(store: &PeerStore, me: &str, peer_id: &str) -> modesty_peer::Result<Vec<Value>> {
    let mut out = Vec::new();
    for place in store.pair_projects(me, peer_id)? {
        let names = Names::load(store, me, &place.project_id)?;
        let mut pieces = store.project_pieces(&place.project_id, TALK_SHOWN as u32)?;
        pieces.reverse();
        for e in pieces {
            out.push(json!({
                "id": e.event_id,
                "mine": e.author == me,
                "text": "",
                "at": e.created_at,
                "piece": piece_json(store, &names, &place.project_id, &e),
            }));
        }
    }
    out.sort_by_key(|v| v["at"].as_i64());
    Ok(out)
}

/// A file in the words of the list: "Photo", or its name.
fn file_line(entry: &Value) -> String {
    let piece = &entry["piece"];
    let what = match piece["mime"].as_str() {
        Some(mime) if mime.starts_with("image/") && mime != "image/svg+xml" => "Photo".to_string(),
        _ => first_line(piece["name"].as_str().unwrap_or("File")),
    };
    match entry["mine"].as_bool() {
        Some(true) => format!("You: {what}"),
        _ => what,
    }
}

fn person_entry(
    store: &PeerStore,
    me: &str,
    c: &PeerContact,
    unread: u32,
    wants_in: Option<&str>,
) -> modesty_peer::Result<Value> {
    let last = store
        .list_peer_messages(&c.peer_id, 20)?
        .into_iter()
        .rev()
        .find(is_talk);
    // A file that came after the last words is the news.
    let file = person_files(store, me, &c.peer_id)?.pop().filter(|f| {
        last.as_ref()
            .is_none_or(|m| f["at"].as_i64() > Some(m.created_at))
    });
    let unread = unread + store.pair_unread(me, &c.peer_id)?;
    // Says who this is, until there is something newer to say.
    let was = store
        .was_called(&c.peer_id)?
        .filter(|(_, at)| last.as_ref().is_none_or(|m| *at > m.created_at));
    let line = match (c.status, &last) {
        (PeerStatus::PendingInbound, _) => match wants_in {
            Some(title) => format!("Wants to come in to {title}"),
            None => "Wants to connect with you".to_string(),
        },
        (PeerStatus::PendingOutbound, _) => "Has not said yes yet".to_string(),
        _ if file.is_some() => file.as_ref().map(file_line).unwrap_or_default(),
        _ if was.is_some() => {
            let (was, _) = was.unwrap_or_default();
            format!("Used to be called {was}")
        }
        (_, Some(m)) if m.direction == MessageDirection::Outbound => {
            format!("You: {}", first_line(&m.body))
        }
        (_, Some(m)) => first_line(&m.body),
        (_, None) => "Connected".to_string(),
    };
    Ok(json!({
        "type": "person",
        "id": c.peer_id,
        "name": c.display_name,
        "state": match c.status {
            PeerStatus::PendingInbound => "asks",
            PeerStatus::PendingOutbound => "waiting",
            _ => "active",
        },
        "line": line,
        "at": file
            .and_then(|f| f["at"].as_i64())
            .unwrap_or_else(|| last.map_or(c.created_at, |m| m.created_at)),
        "unread": unread,
        "by_itself": c.trust_tier != TrustTier::AskFirst,
    }))
}

fn project_entry(store: &PeerStore, me: &str, p: &Project) -> modesty_peer::Result<Value> {
    let names = Names::load(store, me, &p.project_id)?;
    let last = store.project_last(&p.project_id)?;
    let host = store.get_contact(&p.host)?.map(|c| c.display_name);
    let (state, line) = match p.state {
        ProjectState::Invited => (
            "asks",
            format!("{} asks you to join", host.as_deref().unwrap_or("Someone")),
        ),
        ProjectState::Joining => ("waiting", "Getting everything".to_string()),
        _ => (
            "active",
            last.as_ref().map_or_else(String::new, |e| names.line(e)),
        ),
    };
    let blocked = store.blocked_ids()?;
    let people: Vec<Value> = store
        .project_members(&p.project_id)?
        .into_iter()
        .filter(|m| m.joined && m.id != me)
        .map(|m| {
            json!({
                "id": m.id,
                "name": m.name,
                "guest": m.guest,
                "blocked": blocked.contains(&m.id),
            })
        })
        .collect();
    Ok(json!({
        "type": "project",
        "id": p.project_id,
        "name": p.title,
        "room": p.room,
        "team": p.team,
        // The newest picture in it, as a file of this gateway.
        "picture": store.project_picture(&p.project_id)?,
        "state": state,
        "line": line,
        "at": last.map_or(p.created_at, |e| e.created_at),
        "unread": store.project_unread(&p.project_id, me)?,
        // Somebody tagged the owner, and they have not seen it yet.
        "tagged": p.state == ProjectState::Active && projects::unread_tag(store, me, p)?.is_some(),
        "people": people,
    }))
}

fn request_json(p: &Project, names: &Names, r: &ProjectRequest) -> Value {
    json!({
        "id": r.request,
        "project_id": p.project_id,
        "project": p.title,
        "room": p.room,
        "from": r.from,
        "from_name": names.of(&r.from),
        "who": r.who,
        "who_name": names.of(&r.who),
        "text": r.text,
        "state": r.state,
        "note": r.note,
        "at": r.created_at,
    })
}

/// Requests for the owner that are not answered yet, and the ones the owner made.
fn requests(store: &PeerStore, me: &str) -> modesty_peer::Result<(Vec<Value>, Vec<Value>)> {
    let (mut waiting, mut asked) = (Vec::new(), Vec::new());
    for p in store.list_projects()? {
        if p.state != ProjectState::Active {
            continue;
        }
        let list = store.project_requests(&p.project_id)?;
        if list.is_empty() {
            continue;
        }
        let names = Names::load(store, me, &p.project_id)?;
        for r in &list {
            if r.who == me && matches!(r.state, RequestState::Open | RequestState::Accepted) {
                waiting.push(request_json(&p, &names, r));
            }
            if r.from == me {
                asked.push(request_json(&p, &names, r));
            }
        }
    }
    let at = |v: &Value| v["at"].as_i64().unwrap_or(0);
    waiting.sort_by_key(at);
    asked.sort_by_key(|v| std::cmp::Reverse(at(v)));
    Ok((waiting, asked))
}

/// What waits for the owner, oldest first. The apps show these in the chat.
fn cards(
    store: &PeerStore,
    me: &str,
    contacts: &[PeerContact],
    list: &[Project],
    knocks: &[Knock],
) -> modesty_peer::Result<Vec<Value>> {
    let name = |id: &str| {
        contacts
            .iter()
            .find(|c| c.peer_id == id)
            .map(|c| c.display_name.clone())
    };
    let mut out: Vec<Value> = Vec::new();
    for c in contacts
        .iter()
        .filter(|c| c.status == PeerStatus::PendingInbound)
        .filter(|c| !knocks.iter().any(|k| k.peer_id == c.peer_id))
    {
        out.push(json!({
            "id": format!("connect-{}", c.peer_id),
            "type": "connect",
            "person": c.peer_id,
            "name": c.display_name,
            "at": c.created_at,
        }));
    }
    for t in store
        .list_threads(200)?
        .into_iter()
        .filter(|t| t.unread > 0)
    {
        let unread = store.unread_messages(&t.peer_id, &t.thread_id)?;
        let Some(last) = unread.last() else { continue };
        let skip = unread.len().saturating_sub(3);
        out.push(json!({
            "id": format!("message-{}", last.msg_id),
            "type": "message",
            "person": t.peer_id,
            "name": name(&t.peer_id),
            "texts": unread[skip..].iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
            "up_to": last.msg_id,
            "answer": t.suggestion.as_ref().map(|s| json!({ "id": s.msg_id, "text": s.body })),
            "at": last.created_at,
        }));
    }
    // What a chat wrote for someone and the owner has not sent yet. Suggestions are above.
    for m in store.list_messages_by_status(STATUS_DRAFT, 50)? {
        if store.suggestion_reply_to(&m.msg_id)?.is_some() {
            continue;
        }
        out.push(json!({
            "id": format!("draft-{}", m.msg_id),
            "type": "draft",
            "draft": m.msg_id,
            "person": m.peer_id,
            "name": name(&m.peer_id),
            "text": m.body,
            "at": m.created_at,
        }));
    }
    let title = |id: &str| {
        list.iter()
            .find(|p| p.project_id == id)
            .map(|p| p.title.clone())
    };
    for k in knocks {
        out.push(json!({
            "id": format!("knock-{}-{}", k.project_id, k.peer_id),
            "type": "knock",
            "project": k.project_id,
            "title": title(&k.project_id),
            "room": list.iter().any(|p| p.project_id == k.project_id && p.room),
            "person": k.peer_id,
            "name": k.name,
            "text": k.said,
            "guest": k.guest,
            "at": k.at,
        }));
    }
    for o in store
        .project_outgoing(None)?
        .into_iter()
        .filter(|o| o.draft)
    {
        if let ProjectChange::Message { text, .. } = &o.what {
            // What somebody asked Modesty and only the owner can answer.
            let question = match &o.about {
                Some(about) => store.project_entry(&o.project_id, about)?,
                None => None,
            };
            let question = match &question {
                Some(ProjectEvent {
                    author,
                    what: ProjectChange::Message { text, .. },
                    ..
                }) => Some(json!({
                    "who": author,
                    "name": Names::load(store, me, &o.project_id)?.of(author),
                    "text": text,
                })),
                _ => None,
            };
            out.push(json!({
                "question": question,
                "id": format!("draft-{}", o.event_id),
                "type": "draft",
                "draft": o.event_id,
                "project": o.project_id,
                "room": list.iter().any(|p| p.project_id == o.project_id && p.room),
                "name": title(&o.project_id),
                "text": text,
                "at": o.created_at,
            }));
        }
    }
    for p in list {
        match p.state {
            ProjectState::Invited => out.push(json!({
                "id": format!("join-{}", p.project_id),
                "type": "join",
                "project": p.project_id,
                "title": p.title,
                "room": p.room,
                "name": name(&p.host),
                "at": p.created_at,
            })),
            ProjectState::Active => {
                let unread = store.project_unread(&p.project_id, me)?;
                let Some(last) = store.project_last(&p.project_id)?.filter(|_| unread > 0) else {
                    continue;
                };
                let names = Names::load(store, me, &p.project_id)?;
                // A message that tags the owner is more to them than what came after it.
                let tag = projects::unread_tag(store, me, p)?;
                let tagged_by = tag.as_ref().map(|e| names.of(&e.author));
                let last = tag.unwrap_or(last);
                out.push(json!({
                    "tagged_by": tagged_by,
                    "id": format!("project-{}-{}", p.project_id, last.seq),
                    "type": "project",
                    "project": p.project_id,
                    "title": p.title,
                    "room": p.room,
                    "line": names.line(&last),
                    "unread": unread,
                    "up_to": store.project_last_seq(&p.project_id)?,
                    "at": last.created_at,
                }));
            }
            _ => {}
        }
    }
    for r in requests(store, me)?.0 {
        out.push(json!({
            "id": format!("request-{}", r["id"].as_str().unwrap_or_default()),
            "type": "request",
            "request": r["id"],
            "project": r["project_id"],
            "title": r["project"],
            "room": r["room"],
            "name": r["from_name"],
            "text": r["text"],
            "state": r["state"],
            "at": r["at"],
        }));
    }
    out.sort_by_key(|c| c["at"].as_i64().unwrap_or(0));
    Ok(out)
}

/// Who asks something comes first, then the latest. A team stands where its latest news puts it,
/// with its projects right behind it.
fn put_in_order(list: &mut [Value]) {
    let at = |v: &Value| v["at"].as_i64().unwrap_or(0);
    let teams: std::collections::HashSet<String> = list
        .iter()
        .filter(|v| v["room"] == true)
        .filter_map(|v| v["id"].as_str().map(str::to_string))
        .collect();
    // The team an entry stands with, or itself.
    let group = |v: &Value| {
        let team = v["team"].as_str().filter(|t| teams.contains(*t));
        team.or(v["id"].as_str()).unwrap_or_default().to_string()
    };
    let mut latest: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for v in list.iter() {
        let newest = latest.entry(group(v)).or_insert(i64::MIN);
        *newest = at(v).max(*newest);
    }
    list.sort_by_cached_key(|v| {
        let group = group(v);
        (
            v["state"] != "asks",
            std::cmp::Reverse(latest[&group]),
            // Before the rest, so that two teams with news in the same second stay apart.
            group.clone(),
            v["id"].as_str() != Some(group.as_str()),
            std::cmp::Reverse(at(v)),
        )
    });
}

/// `GET /api/people`: everyone the owner knows, their projects, and what waits for them.
pub async fn api_people(State(rt): State<Arc<ModestyRuntime>>) -> Reply {
    let work = project_work::standings(&rt).await.map_err(broken)?;
    let cfg = load_peer_config(&rt.data_dir_path());
    let (identity, store) = open(&rt)?;
    let me = identity.peer_id();
    let build = || -> modesty_peer::Result<Value> {
        let contacts = store.list_contacts()?;
        let blocked = store.blocked_people()?;
        let is_blocked = |id: &str| blocked.iter().any(|b| b.id == id);
        let mut projects = store.list_projects()?;
        projects.retain(|p| p.state != ProjectState::Invited || !is_blocked(&p.host));
        let threads = store.list_threads(200)?;
        let mut knocks = store.knocks()?;
        knocks.retain(|k| !is_blocked(&k.peer_id));
        let mut list = Vec::new();
        for c in contacts.iter().filter(|c| c.status != PeerStatus::Blocked) {
            let unread = threads
                .iter()
                .filter(|t| t.peer_id == c.peer_id)
                .map(|t| t.unread)
                .sum();
            let wants_in = knocks
                .iter()
                .find(|k| k.peer_id == c.peer_id)
                .and_then(|k| projects.iter().find(|p| p.project_id == k.project_id))
                .map(|p| p.title.as_str());
            list.push(person_entry(&store, me, c, unread, wants_in)?);
        }
        for p in &projects {
            list.push(project_entry(&store, me, p)?);
        }
        put_in_order(&mut list);
        let unread: u64 = list.iter().filter_map(|v| v["unread"].as_u64()).sum();
        let mut cards = cards(&store, me, &contacts, &projects, &knocks)?;
        cards.retain(|c| {
            let about = [&c["person"], &c["question"]["who"]];
            !about.iter().any(|id| id.as_str().is_some_and(is_blocked))
        });
        let blocked: Vec<Value> = blocked
            .iter()
            .map(|b| json!({ "id": b.id, "name": b.name }))
            .collect();
        Ok(json!({ "list": list, "cards": cards, "unread": unread, "blocked": blocked }))
    };
    let mut body = build()?;
    crate::project_work::put_in(&mut body, &work, Utc::now().timestamp_millis());
    let name = own_name(&cfg);
    body["ready"] = json!(cfg.enabled && !cfg.relay_url.trim().is_empty() && name.is_some());
    body["me"] = json!({
        "id": me,
        "name": name.unwrap_or_default(),
        // A new name reaches everybody the owner is connected with.
        "can_rename": !name_is_fixed(),
    });
    done(body)
}

/// `GET /api/people/requests`: cheap enough to ask every two seconds.
pub async fn api_people_requests(State(rt): State<Arc<ModestyRuntime>>) -> Reply {
    let (identity, store) = open(&rt)?;
    let (waiting, asked) = requests(&store, identity.peer_id())?;
    done(json!({ "waiting": waiting, "asked": asked }))
}

// ---------------------------------------------------------------------------
// Getting started and getting connected
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct StartReq {
    /// What other people see.
    pub name: String,
}

/// Writes the owner's name into the teams and projects kept here, and has the others told.
pub(crate) fn name_changed(rt: &Arc<ModestyRuntime>) -> std::result::Result<(), Fail> {
    let cfg = load_peer_config(&rt.data_dir_path());
    let Some(name) = own_name(&cfg) else {
        return Ok(());
    };
    let (identity, store) = open(rt)?;
    let me = identity.peer_id();
    for project_id in store.take_own_name(me, name, Utc::now().timestamp())? {
        // Its link says who invites.
        publish_again(rt, project_id);
    }
    projects::changed();
    Ok(())
}

/// `POST /api/people/start`: the owner's name is all it takes. The relay is the one the phones
/// already use, unless another one was set. Later it gives the owner a new name.
pub async fn api_people_start(
    State(rt): State<Arc<ModestyRuntime>>,
    State(workers): State<Arc<PeerWorkerRegistry>>,
    Json(req): Json<StartReq>,
) -> Reply {
    let name = req.name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.chars().count() > modesty_peer::MAX_CARD_NAME_CHARS {
        return Err(bad("please give a name of up to 48 letters"));
    }
    let data_dir = rt.data_dir_path();
    let mut cfg = load_peer_config(&data_dir);
    cfg.display_name = name;
    cfg.enabled = true;
    if cfg.relay_url.trim().is_empty() {
        cfg.relay_url = rt.config.resolved_tunnel().relay_url;
    }
    let saved = save_peer_config(&data_dir, &cfg).map_err(|e| bad(e.to_string()))?;
    workers.ensure_peer_worker_started(rt.clone()).await;
    name_changed(&rt)?;
    done(json!({ "name": saved.display_name }))
}

#[derive(Debug, Default, Deserialize)]
pub struct InviteQuery {
    /// The project or team the link leads to. A project of a team leads to the team. Without
    /// it, the link only connects two people.
    pub project: Option<String>,
}

/// `GET /api/people/invite`: a link and a code for one new person. Works once, for a day.
pub async fn api_people_invite(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<InviteQuery>,
) -> Reply {
    let project = match q.project.as_deref() {
        Some(id) => Some(door(&rt, id)?),
        None => None,
    };
    done(one_person_link(&rt, project.as_ref())?)
}

/// Makes a link that connects one person with the owner, and leads them into a project.
pub(crate) fn one_person_link(
    rt: &ModestyRuntime,
    project: Option<&Project>,
) -> std::result::Result<Value, Fail> {
    let (card, mut link) = mint_card_for_runtime(rt, &CardQuery::default())
        .map_err(|(status, message)| Fail(status, message))?;
    if let Some(p) = project {
        let (_, store) = open(rt)?;
        store.link_invite_to_project(&card.inv, &p.project_id)?;
        // Only for the words on the other person's screen. An older version skips it.
        let title: String = url::form_urlencoded::byte_serialize(p.title.as_bytes()).collect();
        link.push_str("&project=");
        link.push_str(&title.replace('+', "%20"));
        if p.room {
            link.push_str("&team=1");
        }
    }
    let svg = render_card_qr_svg(&link).map_err(|(status, message)| Fail(status, message))?;
    Ok(json!({
        "link": link,
        "svg": svg,
        "name": card.name,
        "project": project.map(|p| &p.title),
    }))
}

#[derive(Debug, Deserialize)]
pub struct JoinReq {
    pub link: String,
}

/// Finds the card in what was pasted. A link is often shared with a few words around it, and
/// some mail programs break it over several lines.
pub(crate) fn card_in(text: &str, allow_http_local: bool) -> Option<(String, ContactCard)> {
    let link = &text[text.find("modesty://peer?")?..];
    let whole: String = link.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    for link in [link, whole.as_str()] {
        let link = link.split_whitespace().next()?;
        if let Ok(card) = ContactCard::from_uri(link, allow_http_local) {
            return Some((link.to_string(), card));
        }
    }
    None
}

fn project_in(link: &str) -> Option<String> {
    let url = url::Url::parse(link).ok()?;
    let (_, title) = url.query_pairs().find(|(key, _)| key == "project")?;
    Some(title.chars().take(MAX_PROJECT_TITLE_CHARS).collect())
}

/// `POST /api/people/join`: opens someone's link, for one person or for a whole team. For a
/// link to a project or team, that is also the yes to it.
pub async fn api_people_join(
    State(rt): State<Arc<ModestyRuntime>>,
    State(workers): State<Arc<PeerWorkerRegistry>>,
    Json(req): Json<JoinReq>,
) -> Reply {
    let cfg = load_peer_config(&rt.data_dir_path());
    let team = read_team_link(&rt, &req.link).await?;
    let text = team.as_ref().map_or(req.link.as_str(), |t| t.card.as_str());
    let (link, card) =
        card_in(text, cfg.allow_http_local).ok_or_else(|| bad("this link does not work"))?;
    let project = match &team {
        Some(t) => Some(t.title.chars().take(MAX_PROJECT_TITLE_CHARS).collect()),
        None => project_in(&link),
    };
    let project_id = team.map(|t| t.id);
    let known = {
        let (identity, store) = open(&rt)?;
        if card.id == identity.peer_id() {
            return Err(bad("this is your own link, send it to someone else"));
        }
        if store.is_blocked(&card.id)? {
            return Err(bad(format!(
                "You blocked {}. Unblock them first.",
                card.name
            )));
        }
        if let Some(id) = &project_id {
            let is_in = |p: &Project| p.state == ProjectState::Active && p.host == card.id;
            if store.get_project(id)?.as_ref().is_some_and(is_in) {
                return done(json!({
                    "person": card.id,
                    "name": card.name,
                    "project": project,
                    "project_id": id,
                    "known": true,
                    "here": true,
                }));
            }
        }
        let known = store
            .get_contact(&card.id)?
            .is_some_and(|c| c.status == PeerStatus::Active);
        if project.is_some() {
            store.expect_project_from(&card.id, Utc::now().timestamp() + LINK_WAIT_SECS)?;
        }
        known
    };
    if !known || project.is_some() {
        let resp = add_by_card(
            State(rt),
            State(workers),
            AddPeerReq {
                card_uri: link,
                trust_tier: None,
                allowed_scope: None,
            },
            true,
        )
        .await;
        if resp.status() == StatusCode::BAD_GATEWAY {
            return Err(Fail(
                StatusCode::BAD_GATEWAY,
                format!(
                    "{} could not be reached just now, please try again",
                    card.name
                ),
            ));
        }
        if !resp.status().is_success() {
            return Ok(resp);
        }
    }
    done(json!({
        "person": card.id,
        "name": card.name,
        "project": project,
        // Where it will be, once the other side has let them in.
        "project_id": project_id,
        "known": known,
        "here": false,
    }))
}

// ---------------------------------------------------------------------------
// One person
// ---------------------------------------------------------------------------

fn known_person(store: &PeerStore, id: &str) -> std::result::Result<PeerContact, Fail> {
    let contact = store.get_contact(id)?.ok_or_else(|| not_there("person"))?;
    // A guest is somebody in a team, and nobody the owner can write to by themselves.
    if store.is_guest(id)? {
        return Err(not_there("person"));
    }
    Ok(contact)
}

/// `GET /api/people/with/{id}`: everything said with one person, as one conversation.
pub async fn api_person(State(rt): State<Arc<ModestyRuntime>>, Path(id): Path<String>) -> Reply {
    let (identity, store) = open(&rt)?;
    let contact = known_person(&store, &id)?;
    let rows = store.list_peer_messages(&id, TALK_SHOWN)?;
    let answer = store
        .list_threads(200)?
        .into_iter()
        .filter(|t| t.peer_id == id)
        .find_map(|t| t.suggestion);
    let drafts: Vec<Value> = rows
        .iter()
        .filter(|m| m.status == STATUS_DRAFT)
        .filter(|m| !matches!(store.suggestion_reply_to(&m.msg_id), Ok(Some(_))))
        .map(|m| json!({ "id": m.msg_id, "text": m.body }))
        .collect();
    let up_to = rows
        .iter()
        .rev()
        .find(|m| m.direction == MessageDirection::Inbound)
        .map(|m| m.msg_id.clone());
    let mut messages: Vec<Value> = rows
        .iter()
        .filter(|m| is_talk(m))
        .map(|m| {
            json!({
                "id": m.msg_id,
                "mine": m.direction == MessageDirection::Outbound,
                "text": m.body,
                "at": m.created_at,
            })
        })
        .collect();
    // Files stand among the words, where their time puts them.
    let me = identity.peer_id();
    messages.extend(person_files(&store, me, &id)?);
    messages.sort_by_key(|m| m["at"].as_i64());
    // With nothing but files from them, there is still something to have seen.
    let up_to = up_to
        .or_else(|| (store.pair_unread(me, &id).unwrap_or(0) > 0).then(|| FILES_SEEN.to_string()));
    let entry = person_entry(&store, me, &contact, 0, None)?;
    let safety = modesty_peer::decode_compressed_pubkey_bytes(&contact.id_pk)
        .ok()
        .map(|key| identity.safety_fingerprint_with(&key));
    done(json!({
        "id": id,
        "name": contact.display_name,
        "state": entry["state"],
        "by_itself": entry["by_itself"],
        "safety_number": safety,
        "messages": messages,
        "answer": answer.map(|a| json!({ "id": a.msg_id, "text": a.body })),
        "drafts": drafts,
        "up_to": up_to,
        // This computer can send this person a file.
        "files": true,
        "blocked": store.is_blocked(&id)?,
    }))
}

/// `up_to` when the newest thing from a person is a file and they wrote nothing.
const FILES_SEEN: &str = "files";

/// `POST /api/people/with/{id}/pieces`: the owner sends someone a picture, page or file.
pub async fn api_person_piece(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<PieceReq>,
) -> Reply {
    {
        let (_, store) = open(&rt)?;
        if known_person(&store, &id)?.status != PeerStatus::Active {
            return Err(bad("you are not connected with this person yet"));
        }
    }
    let (name, bytes) = read_piece(&rt, req).await?;
    let event = tokio::task::spawn_blocking(move || {
        projects::share_with_person(&rt, &id, &name, &bytes).map_err(|e| e.to_string())
    })
    .await
    .map_err(broken)?
    .map_err(bad)?;
    projects::changed();
    done(json!({ "id": event }))
}

#[derive(Debug, Deserialize)]
pub struct TextReq {
    pub text: String,
}

/// `POST /api/people/with/{id}`: the owner writes to someone. It goes on in the conversation
/// that is already there, and it is a question, so the other Modesty may answer by itself.
pub async fn api_person_send(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<TextReq>,
) -> Reply {
    let thread_id = {
        let (_, store) = open(&rt)?;
        known_person(&store, &id)?;
        store
            .list_peer_messages(&id, 50)?
            .into_iter()
            .rev()
            .find(is_talk)
            .map(|m| m.thread_id)
    };
    let resp = api_peers_send(
        State(rt),
        Path(id),
        Json(SendPeerReq {
            body: req.text.trim().to_string(),
            subject: None,
            kind: None,
            thread_id,
            reply_to: None,
            hop: None,
            draft_only: None,
        }),
    )
    .await;
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct BlockReq {
    pub on: bool,
}

/// `POST /api/people/blocked/{id}`: the owner stops hearing from somebody they know or share a
/// team with, or hears from them again. The other person is not told.
pub async fn api_person_block(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<BlockReq>,
) -> Reply {
    let (identity, store) = open(&rt)?;
    if id == identity.peer_id() {
        return Err(bad("this is you"));
    }
    let changed = if req.on {
        match store.block_person(&id, Utc::now().timestamp()) {
            Err(PeerError::ContactNotFound(_)) => return Err(not_there("person")),
            other => other.map(|_| true)?,
        }
    } else {
        store.unblock_person(&id)?
    };
    if changed {
        let what = if req.on {
            "peer_blocked"
        } else {
            "peer_unblocked"
        };
        audit_peer_event(&rt, what, &id, "-", "policy", true);
        projects::changed();
    }
    done(json!({}))
}

#[derive(Debug, Deserialize)]
pub struct PersonReadReq {
    /// The last message the app showed.
    pub up_to: String,
}

/// `POST /api/people/with/{id}/read`
pub async fn api_person_read(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<PersonReadReq>,
) -> Reply {
    let (identity, store) = open(&rt)?;
    store.mark_pair_read(identity.peer_id(), &id)?;
    if req.up_to != FILES_SEEN && !store.mark_person_read(&id, &req.up_to)? {
        return Err(not_there("message"));
    }
    done(json!({}))
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

pub(crate) fn my_project(rt: &ModestyRuntime, id: &str) -> std::result::Result<Project, Fail> {
    let (_, store) = open(rt)?;
    store
        .get_project(id)?
        .filter(|p| p.state == ProjectState::Active)
        .ok_or_else(|| not_there("project"))
}

/// A project the owner started. Only there can they invite people and change the name.
pub(crate) fn hosted_project(rt: &ModestyRuntime, id: &str) -> std::result::Result<Project, Fail> {
    let project = my_project(rt, id)?;
    let (identity, _) = open(rt)?;
    if project.host != identity.peer_id() {
        return Err(Fail(
            StatusCode::FORBIDDEN,
            "only the person who started this can do that".to_string(),
        ));
    }
    Ok(project)
}

/// Where people are asked to come in: the project itself, or the team it belongs to.
fn door(rt: &ModestyRuntime, id: &str) -> std::result::Result<Project, Fail> {
    let project = my_project(rt, id)?;
    hosted_project(rt, project.team.as_deref().unwrap_or(id))
}

fn title_of(raw: &str) -> std::result::Result<String, Fail> {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() || title.chars().count() > MAX_PROJECT_TITLE_CHARS {
        return Err(bad("please give a name of up to 60 letters"));
    }
    Ok(title)
}

#[derive(Debug, Deserialize)]
pub struct NewProjectReq {
    pub title: String,
    /// People to ask, by id.
    #[serde(default)]
    pub people: Vec<String>,
    /// A team instead of a project.
    #[serde(default)]
    pub room: bool,
    /// The team the project belongs to. Everyone in it is in the project.
    pub team: Option<String>,
}

/// `POST /api/people/projects`
pub async fn api_project_new(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<NewProjectReq>,
) -> Reply {
    let title = title_of(&req.title)?;
    if let Some(team) = &req.team {
        if req.room || !req.people.is_empty() || !my_project(&rt, team)?.room {
            return Err(bad("a project in a team has the people of the team"));
        }
        let project = Uuid::new_v4().simple().to_string();
        let what = ProjectChange::Started {
            project: project.clone(),
            title,
        };
        projects::change(&rt, team, what, false)
            .map_err(|_| bad("this team has too many projects"))?;
        // It is there at once for the one who started the team. The others wait for that
        // person's computer.
        let there = open(&rt)?.1.get_project(&project)?.is_some();
        return done(json!({ "id": project, "ready": there }));
    }
    let my_name = load_peer_config(&rt.data_dir_path()).display_name;
    let (identity, store) = open(&rt)?;
    let me = identity.peer_id();
    let people = req
        .people
        .iter()
        .map(|id| known_person(&store, id))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let project = store.create_project(me, &my_name, &title, req.room, Utc::now().timestamp())?;
    for contact in people.iter().filter(|c| c.status == PeerStatus::Active) {
        store.invite_to_project(me, &project.project_id, contact)?;
    }
    projects::changed();
    done(json!({ "id": project.project_id, "ready": true }))
}

fn piece_json(store: &PeerStore, names: &Names, project_id: &str, e: &ProjectEvent) -> Value {
    let ProjectChange::Piece {
        blob,
        name,
        mime,
        size,
    } = &e.what
    else {
        return Value::Null;
    };
    json!({
        "id": blob,
        "name": name,
        "mime": mime,
        "size": size,
        // Null while it is still on its way.
        "path": store.blob_path(project_id, blob).ok().flatten(),
        "by": names.of(&e.author),
        "at": e.created_at,
    })
}

fn talk_json(
    store: &PeerStore,
    names: &Names,
    members: &[ProjectMember],
    project_id: &str,
    e: &ProjectEvent,
) -> Value {
    let mut out = json!({
        "id": e.event_id,
        "seq": e.seq,
        "type": e.what.kind(),
        "by": e.author,
        "by_name": names.of(&e.author),
        "mine": e.author == names.me,
        "at": e.created_at,
    });
    match &e.what {
        ProjectChange::Message { text, by_modesty } => {
            out["text"] = json!(text);
            out["by_modesty"] = json!(by_modesty);
            // What a Modesty writes tags nobody.
            let found = match by_modesty {
                true => Vec::new(),
                false => tags(text, &e.author, members),
            };
            out["tags"] = found
                .iter()
                .map(|t| json!({ "text": t.text, "you": t.is_for(&names.me) }))
                .collect();
        }
        ProjectChange::Piece { .. } => out["piece"] = piece_json(store, names, project_id, e),
        ProjectChange::Request { text, who, request } => {
            out["text"] = json!(text);
            out["request"] = json!(request);
            out["who"] = json!(who);
            out["who_name"] = json!(names.of(who));
        }
        ProjectChange::Renamed { title } => out["text"] = json!(title),
        ProjectChange::Named { member, name, was } => {
            out["text"] = json!(match *member == names.me {
                true => format!("You are now called {name}"),
                false => format!("{was} is now called {name}"),
            });
        }
        ProjectChange::Started { project, title } => {
            out["text"] = json!(title);
            out["project"] = json!(project);
        }
        _ => {}
    }
    out
}

/// `GET /api/people/projects/{id}`
pub async fn api_project(State(rt): State<Arc<ModestyRuntime>>, Path(id): Path<String>) -> Reply {
    let work = project_work::view(&rt, &id).await.map_err(broken)?;
    let can_work = project_work::enabled(&rt);
    let (identity, store) = open(&rt)?;
    let me = identity.peer_id();
    let project = store
        .get_project(&id)?
        .filter(|p| p.state != ProjectState::Left)
        .ok_or_else(|| not_there("project"))?;
    let build = || -> modesty_peer::Result<Value> {
        let names = Names::load(&store, me, &id)?;
        let members = store.project_members(&id)?;
        let blocked = store.blocked_ids()?;
        let people: Vec<Value> = members
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "name": m.name,
                    "you": m.id == me,
                    "joined": m.joined,
                    "guest": m.guest,
                    "blocked": blocked.contains(&m.id),
                })
            })
            .collect();
        let todos: Vec<Value> = store
            .project_todos(&id)?
            .into_iter()
            .map(|t| {
                json!({
                    "id": t.todo,
                    "text": t.text,
                    "done": t.done,
                    "who_name": t.who.as_deref().map(|w| names.of(w)),
                    "who": t.who,
                })
            })
            .collect();
        let requests: Vec<Value> = store
            .project_requests(&id)?
            .iter()
            .map(|r| request_json(&project, &names, r))
            .collect();
        let talk: Vec<Value> = store
            .project_talk(&id, TALK_SHOWN)?
            .iter()
            .map(|e| talk_json(&store, &names, &members, &id, e))
            .collect();
        let pieces: Vec<Value> = store
            .project_pieces(&id, PIECES_SHOWN)?
            .iter()
            .map(|e| piece_json(&store, &names, &id, e))
            .collect();
        let projects = store
            .team_projects(&id)?
            .iter()
            .map(|p| project_entry(&store, me, p))
            .collect::<modesty_peer::Result<Vec<_>>>()?;
        let team = match &project.team {
            Some(team) => store.get_project(team)?,
            None => None,
        };
        let door = team.as_ref().unwrap_or(&project);
        let (mut sending, mut drafts, mut starting) = (Vec::new(), Vec::new(), Vec::new());
        for o in store.project_outgoing(Some(&id))? {
            let text = match &o.what {
                ProjectChange::Message { text, .. } => text.clone(),
                ProjectChange::Piece { name, .. } => name.clone(),
                ProjectChange::Started { title, .. } => {
                    starting.push(title.clone());
                    continue;
                }
                _ => continue,
            };
            let item = json!({
                "id": o.event_id,
                "text": text,
                "type": o.what.kind(),
                // The message in the talk that a draft answers.
                "about": o.about,
            });
            if o.draft {
                drafts.push(item);
            } else {
                sending.push(item);
            }
        }
        Ok(json!({
            "id": id,
            "title": project.title,
            "room": project.room,
            "mine": project.host == me,
            "host_name": names.of(&project.host),
            "team": team.as_ref().map(|t| json!({ "id": t.project_id, "title": t.title })),
            // Whether the owner can ask people in. For a project of a team, into the team.
            "may_invite": door.host == me,
            // Everybody in it can give out its link, see `/link`.
            "link": true,
            // What the list behind an "@" offers.
            "can_tag": choices(me, &members),
            // Whether the owner's Modesty answers here when somebody else tags it.
            "answers": store.modesty_answers(&project)?,
            "projects": projects,
            // Projects of the owner that the team's computer has not started yet.
            "starting": starting,
            "state": project.state.as_str(),
            "people": people,
            "todos": todos,
            "requests": requests,
            "talk": talk,
            "pieces": pieces,
            "sending": sending,
            "drafts": drafts,
            "up_to": store.project_last_seq(&id)?,
            "unread": store.project_unread(&id, me)?,
            "modesty_writes": projects::is_writing(&rt.data_dir_path(), &id),
            // What Modesty does here, for the owner alone. Null while it has no goal.
            "work": work,
            "can_work": can_work && !project.room,
        }))
    };
    done(build()?)
}

fn has_joined(rt: &ModestyRuntime, id: &str, who: &str) -> std::result::Result<(), Fail> {
    let (_, store) = open(rt)?;
    let members = store.project_members(id)?;
    if members.iter().any(|m| m.id == who && m.joined) {
        return Ok(());
    }
    Err(not_there("person"))
}

/// Adds a change by the owner to a project.
fn add(rt: &ModestyRuntime, id: &str, what: ProjectChange) -> Reply {
    my_project(rt, id)?;
    let event = projects::change(rt, id, what, false).map_err(|e| bad(e.to_string()))?;
    done(json!({ "id": event }))
}

/// `POST /api/people/projects/{id}/messages`. When the owner speaks to their Modesty or tags it,
/// it answers in the project.
pub async fn api_project_message(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<TextReq>,
) -> Reply {
    let text = req.text.trim().to_string();
    let sent = add(
        &rt,
        &id,
        ProjectChange::Message {
            text: text.clone(),
            by_modesty: false,
        },
    )?;
    let asks_modesty = {
        let (identity, store) = open(&rt)?;
        let me = identity.peer_id();
        let asks = projects::speaks_to_modesty(&text)
            || tags(&text, me, &store.project_members(&id)?)
                .iter()
                .any(|t| t.asks_modesty_of(me));
        if !asks && store.drop_answer_drafts(&id)? > 0 {
            projects::changed();
        }
        asks
    };
    if asks_modesty {
        tokio::spawn(async move {
            if let Err(e) = projects::answer_in_project(rt, id, text).await {
                tracing::warn!(error = %e, "Modesty could not answer in a project");
            }
        });
    }
    Ok(sent)
}

#[derive(Debug, Deserialize)]
pub struct TodoReq {
    pub text: String,
    pub who: Option<String>,
}

/// `POST /api/people/projects/{id}/todos`
pub async fn api_project_todo_new(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<TodoReq>,
) -> Reply {
    let who = req.who.filter(|w| !w.is_empty());
    if let Some(who) = &who {
        has_joined(&rt, &id, who)?;
    }
    let todo = Uuid::new_v4().simple().to_string();
    let what = ProjectChange::TodoAdd {
        todo,
        text: req.text,
        who,
    };
    add(&rt, &id, what)
}

#[derive(Debug, Deserialize)]
pub struct TodoSetReq {
    pub done: Option<bool>,
    pub text: Option<String>,
    /// Who does it. An empty text means nobody.
    pub who: Option<String>,
    #[serde(default)]
    pub removed: bool,
}

/// `POST /api/people/projects/{id}/todos/{todo}`
pub async fn api_project_todo_set(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((id, todo)): Path<(String, String)>,
    Json(req): Json<TodoSetReq>,
) -> Reply {
    if let Some(who) = req.who.as_deref().filter(|w| !w.is_empty()) {
        has_joined(&rt, &id, who)?;
    }
    let what = ProjectChange::TodoSet {
        todo,
        done: req.done,
        text: req.text,
        who: req.who,
        removed: req.removed,
    };
    add(&rt, &id, what)
}

#[derive(Debug, Deserialize)]
pub struct AskReq {
    pub text: String,
    pub who: String,
}

/// `POST /api/people/projects/{id}/requests`: asks one person to have something done. It is
/// shown to them and nothing else happens.
pub async fn api_project_ask(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<AskReq>,
) -> Reply {
    has_joined(&rt, &id, &req.who)?;
    let what = ProjectChange::Request {
        request: Uuid::new_v4().simple().to_string(),
        text: req.text,
        who: req.who,
    };
    add(&rt, &id, what)
}

#[derive(Debug, Deserialize)]
pub struct RequestSetReq {
    pub state: RequestState,
    pub note: Option<String>,
}

/// `POST /api/people/projects/{id}/requests/{request}`: the answer of the one who was asked.
pub async fn api_project_request_set(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((id, request)): Path<(String, String)>,
    Json(req): Json<RequestSetReq>,
) -> Reply {
    let for_me = {
        let (identity, store) = open(&rt)?;
        store
            .project_requests(&id)?
            .iter()
            .any(|r| r.request == request && r.who == identity.peer_id())
    };
    if !for_me {
        return Err(not_there("request"));
    }
    let what = ProjectChange::RequestSet {
        request,
        state: req.state,
        note: req.note.filter(|n| !n.trim().is_empty()),
    };
    add(&rt, &id, what)
}

#[derive(Debug, Deserialize)]
pub struct PieceReq {
    pub name: Option<String>,
    /// The content in base64, with or without a `data:` start.
    pub data: Option<String>,
    /// Or a file Modesty already has, such as a piece from a chat.
    pub path: Option<String>,
    pub session_id: Option<String>,
}

/// `POST /api/people/projects/{id}/pieces`: puts a picture, page or file in the project.
pub async fn api_project_piece(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<PieceReq>,
) -> Reply {
    my_project(&rt, &id)?;
    let (name, bytes) = read_piece(&rt, req).await?;
    let event = tokio::task::spawn_blocking(move || {
        projects::share_piece(&rt, &id, &name, &bytes).map_err(|e| e.to_string())
    })
    .await
    .map_err(broken)?
    .map_err(bad)?;
    done(json!({ "id": event }))
}

/// The name and content of what an app wants to share.
async fn read_piece(
    rt: &Arc<ModestyRuntime>,
    req: PieceReq,
) -> std::result::Result<(String, Vec<u8>), Fail> {
    Ok(match (req.data, req.path) {
        (Some(data), _) => {
            let (_, bytes) = decode_upload_b64(&data).ok_or_else(|| bad("the file is damaged"))?;
            (req.name.unwrap_or_else(|| "file".to_string()), bytes)
        }
        (None, Some(path)) => {
            // The same rules as for looking at a file: nothing an app could not open.
            let file = allowed_file(rt, &path, None, req.session_id.as_deref())
                .await
                .map_err(|(status, message)| Fail(status, message.to_string()))?;
            let size = tokio::fs::metadata(&file).await.map_err(broken)?.len();
            if size > modesty_peer::MAX_PIECE_BYTES {
                return Err(bad("the file is too large, the most is 4 MB"));
            }
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let bytes = tokio::fs::read(&file).await.map_err(broken)?;
            (req.name.unwrap_or_else(|| name.into_owned()), bytes)
        }
        (None, None) => return Err(bad("no file given")),
    })
}

#[derive(Debug, Deserialize)]
pub struct ProjectReadReq {
    pub up_to: i64,
}

/// `POST /api/people/projects/{id}/read`
pub async fn api_project_read(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<ProjectReadReq>,
) -> Reply {
    let (_, store) = open(&rt)?;
    if !store.mark_project_read(&id, req.up_to)? {
        return Err(not_there("project"));
    }
    done(json!({}))
}

#[derive(Debug, Deserialize)]
pub struct AskInReq {
    pub peer_id: String,
}

/// `POST /api/people/projects/{id}/invite`: asks someone the owner already knows.
pub async fn api_project_invite(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<AskInReq>,
) -> Reply {
    let id = door(&rt, &id)?.project_id;
    let (identity, store) = open(&rt)?;
    let contact = known_person(&store, &req.peer_id)?;
    if contact.status != PeerStatus::Active {
        return Err(bad("you are not connected with this person yet"));
    }
    if !store.invite_to_project(identity.peer_id(), &id, &contact)? {
        return Err(bad("there is no room for more people"));
    }
    projects::changed();
    done(json!({}))
}

#[derive(Debug, Deserialize)]
pub struct YesNoReq {
    pub yes: bool,
}

/// `POST /api/people/projects/{id}/answer`: the owner's yes or no to an invitation.
pub async fn api_project_answer(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<YesNoReq>,
) -> Reply {
    let (_, store) = open(&rt)?;
    if !store.answer_invitation(&id, req.yes)? {
        return Err(not_there("invitation"));
    }
    projects::changed();
    done(json!({}))
}

/// `POST /api/people/projects/{id}/leave`: the owner goes. Their own project ends for everyone.
pub async fn api_project_leave(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Reply {
    let (identity, store) = open(&rt)?;
    let door = store.door(&id)?;
    if !store.leave_project(identity.peer_id(), &id)? {
        return Err(not_there("project"));
    }
    if let Some(door) = door {
        forget_at_relay(&rt, door.link.id);
    }
    projects::changed();
    done(json!({}))
}

#[derive(Debug, Deserialize)]
pub struct AnswersReq {
    pub on: bool,
}

/// `POST /api/people/projects/{id}/answers`: whether the owner's Modesty answers when somebody
/// else tags it. A team decides for its projects.
pub async fn api_project_answers(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<AnswersReq>,
) -> Reply {
    let project = my_project(&rt, &id)?;
    let (_, store) = open(&rt)?;
    store.set_modesty_answers(project.team.as_deref().unwrap_or(&id), req.on)?;
    projects::changed();
    done(json!({}))
}

#[derive(Debug, Deserialize)]
pub struct RenameReq {
    pub title: String,
}

/// `POST /api/people/projects/{id}/rename`
pub async fn api_project_rename(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<RenameReq>,
) -> Reply {
    hosted_project(&rt, &id)?;
    let title = title_of(&req.title)?;
    let (identity, store) = open(&rt)?;
    store.rename_project(identity.peer_id(), &id, &title, Utc::now().timestamp())?;
    publish_again(&rt, id);
    projects::changed();
    done(json!({}))
}

#[derive(Debug, Deserialize)]
pub struct DraftReq {
    pub send: bool,
    /// The owner's wording, when they changed it.
    pub text: Option<String>,
}

/// `POST /api/people/projects/drafts/{id}`: sends or drops what a chat wrote for a project.
pub async fn api_project_draft(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<DraftReq>,
) -> Reply {
    let (identity, store) = open(&rt)?;
    let found = if req.send {
        let text = req.text.as_deref().map(|t| rt.scrub(t.trim()));
        store
            .send_project_draft(
                identity.peer_id(),
                &id,
                text.as_deref(),
                Utc::now().timestamp(),
            )
            .map_err(|e| bad(e.to_string()))?
            .is_some()
    } else {
        store.drop_project_draft(&id)?
    };
    if !found {
        return Err(not_there("draft"));
    }
    projects::changed();
    done(json!({}))
}

#[cfg(test)]
mod order_tests {
    use super::put_in_order;
    use serde_json::json;

    #[test]
    fn projects_stay_with_their_team_also_when_everything_happens_at_once() {
        let mut list = vec![
            json!({"id": "z-kitchen", "at": 5, "state": "active", "room": false, "team": null}),
            json!({"id": "roses", "at": 5, "state": "active", "room": false, "team": "garden"}),
            json!({"id": "sam", "at": 5, "state": "active"}),
            json!({"id": "garden", "at": 3, "state": "active", "room": true, "team": null}),
            json!({"id": "pond", "at": 4, "state": "active", "room": false, "team": "garden"}),
            json!({"id": "old", "at": 1, "state": "active"}),
            json!({"id": "lena", "at": 2, "state": "asks"}),
            json!({"id": "alone", "at": 6, "state": "active", "room": false, "team": "not-mine"}),
        ];
        put_in_order(&mut list);
        let ids: Vec<&str> = list.iter().filter_map(|v| v["id"].as_str()).collect();
        assert_eq!(
            ids,
            [
                "lena",
                "alone",
                "garden",
                "roses",
                "pond",
                "sam",
                "z-kitchen",
                "old"
            ]
        );
    }
}
