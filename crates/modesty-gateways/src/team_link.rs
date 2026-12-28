//! The link of a team: giving it out, and what happens when somebody comes with it.
//!
//! One link for everybody, good for a week from the last time it was looked up. It opens a page
//! at the relay (`modesty-relay/web`), where people without a Modesty come in as guests. A
//! Modesty can open it too. The team itself is described in [`modesty_peer::project`].

use std::sync::Arc;

use anyhow::{anyhow, Context};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use modesty_core::projects::{self, ProjectAlert};
use modesty_core::ModestyRuntime;
use modesty_peer::{
    Arrival, ContactCard, Door, InnerPayload, Knock, LinkCopy, LinkFace, LinkInside,
    MessageDirection, MessageKind, OuterEnvelope, PeerContact, PeerIdentity, PeerMessageRow,
    PeerStatus, PeerStore, Project, TeamLink, LINK_TTL_SECS, MAX_CARD_NAME_CHARS,
    MAX_PROJECT_TITLE_CHARS,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::peers::{approve, render_card_qr_svg, ApprovePeerReq};
use crate::peers_worker::{
    accept_hello, audit_peer_event, load_peer_config, open_identity_and_store, peer_http_client,
    relay_authenticate, validate_and_resolve_relay_url, After, InboundOutcome, PendingRelaySend,
};
use crate::people::{
    bad, card_in, done, hosted_project, my_project, not_there, one_person_link, open, Fail, Reply,
    YesNoReq,
};
use crate::push::PersonNote;

/// How many faces somebody sees before they are in.
const FACES: usize = 4;
/// A member asks for the link again when their copy is good for less than this.
const COPY_IS_OLD_SECS: i64 = 3 * 86_400;
/// Largest answer of a relay that is asked about a link.
const MAX_LINK_ANSWER: usize = 16 * 1024;

// ---------------------------------------------------------------------------
// At the relay
// ---------------------------------------------------------------------------

/// Whether the relay has the link now.
enum Published {
    Yes,
    /// It does not know links, or takes none from guests.
    NotHere,
}

fn inside(
    rt: &ModestyRuntime,
    identity: &PeerIdentity,
    store: &PeerStore,
    door: &Door,
    project: &Project,
) -> anyhow::Result<LinkInside> {
    let cfg = load_peer_config(&rt.data_dir_path());
    let card = ContactCard::create(
        identity,
        &cfg.display_name,
        &cfg.relay_url,
        &door.link.token()?,
        cfg.allow_http_local,
    )?;
    let mut people = Vec::new();
    let mut count = 0;
    if !door.ask_first {
        let here = store.project_members(&project.project_id)?;
        let here: Vec<_> = here.into_iter().filter(|m| m.joined).collect();
        count = here.len();
        people = here
            .into_iter()
            .take(FACES)
            .map(|m| LinkFace {
                id: m.id,
                name: m.name,
            })
            .collect();
    }
    Ok(LinkInside {
        card: card.to_uri(),
        id: project.project_id.clone(),
        title: project.title.clone(),
        room: project.room,
        ask: door.ask_first,
        people,
        count,
    })
}

/// Puts the link of a team at the relay, as it is now.
async fn publish(rt: &ModestyRuntime, project: &Project, door: &Door) -> anyhow::Result<Published> {
    let cfg = load_peer_config(&rt.data_dir_path());
    let (identity, body) = {
        let (identity, store) = open_identity_and_store(&rt.data_dir_path())?;
        let sealed = door
            .link
            .seal(&inside(rt, &identity, &store, door, project)?)?;
        let ttl = (door.until - Utc::now().timestamp()).clamp(60, LINK_TTL_SECS);
        let body = json!({ "title": project.title, "sealed": sealed, "ttl_secs": ttl });
        (identity, body)
    };
    let client = peer_http_client();
    let base = validate_and_resolve_relay_url(&cfg.relay_url, cfg.allow_http_local).await?;
    let token = relay_authenticate(&client, &base, cfg.allow_http_local, &identity).await?;
    let answer = client
        .put(format!("{base}/v1/links/{}", door.link.id))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .context("could not reach the relay")?;
    match answer.status() {
        s if s.is_success() => Ok(Published::Yes),
        reqwest::StatusCode::NOT_FOUND
        | reqwest::StatusCode::METHOD_NOT_ALLOWED
        | reqwest::StatusCode::FORBIDDEN => Ok(Published::NotHere),
        s => Err(anyhow!("the relay did not take the link: HTTP {s}")),
    }
}

/// Takes a link away from the relay, in the background. It stopped working here already, and
/// the relay forgets it by itself after a week.
pub(crate) fn forget_at_relay(rt: &Arc<ModestyRuntime>, link_id: String) {
    let rt = rt.clone();
    tokio::spawn(async move {
        let cfg = load_peer_config(&rt.data_dir_path());
        let forget = async {
            let (identity, _) = open_identity_and_store(&rt.data_dir_path())?;
            let client = peer_http_client();
            let base = validate_and_resolve_relay_url(&cfg.relay_url, cfg.allow_http_local).await?;
            let token = relay_authenticate(&client, &base, cfg.allow_http_local, &identity).await?;
            client
                .delete(format!("{base}/v1/links/{link_id}"))
                .bearer_auth(token)
                .send()
                .await?
                .error_for_status()?;
            anyhow::Ok(())
        };
        if let Err(e) = forget.await {
            tracing::debug!(error = %e, "an old team link stays at the relay until it ends");
        }
    });
}

/// Renews what the relay shows for a link that is out, for example after a new name.
pub(crate) fn publish_again(rt: &Arc<ModestyRuntime>, project_id: String) {
    let rt = rt.clone();
    tokio::spawn(async move {
        let found = || -> anyhow::Result<Option<(Project, Door)>> {
            let (_, store) = open_identity_and_store(&rt.data_dir_path())?;
            let door = store
                .door(&project_id)?
                .filter(|d| d.until > Utc::now().timestamp());
            Ok(store.get_project(&project_id)?.zip(door))
        };
        let publish = async {
            if let Some((project, door)) = found()? {
                publish(&rt, &project, &door).await?;
            }
            anyhow::Ok(())
        };
        if let Err(e) = publish.await {
            tracing::warn!(error = %e, "could not renew a team link at the relay");
        }
    });
}

// ---------------------------------------------------------------------------
// Giving it out
// ---------------------------------------------------------------------------

/// Opens the door of a team kept here and gives its link. `None` when the relay has no links.
async fn own_link(
    rt: &ModestyRuntime,
    project: &Project,
    ask_first: Option<bool>,
) -> std::result::Result<Option<LinkCopy>, Fail> {
    let until = Utc::now().timestamp() + LINK_TTL_SECS;
    let door = {
        let (identity, store) = open(rt)?;
        let me = identity.peer_id();
        let id = &project.project_id;
        let mut door = store
            .open_door(me, id, until)?
            .ok_or_else(|| not_there("team"))?;
        if let Some(ask_first) = ask_first {
            store.set_door_ask_first(id, ask_first)?;
            door.ask_first = ask_first;
        }
        door
    };
    match publish(rt, project, &door).await {
        Ok(Published::Yes) => {}
        Ok(Published::NotHere) => return Ok(None),
        Err(e) => {
            tracing::warn!(error = %e, "could not put a team link at the relay");
            return Err(Fail::new(
                StatusCode::BAD_GATEWAY,
                "the link could not be made just now, please try again",
            ));
        }
    }
    let relay = load_peer_config(&rt.data_dir_path()).relay_url;
    Ok(Some(LinkCopy {
        link: door.link.url(&relay, &project.title, None),
        ask_first: door.ask_first,
        until,
    }))
}

/// Sends the link to somebody in the team who asked for it.
pub(crate) async fn give_link(rt: Arc<ModestyRuntime>, project_id: String, to: String) {
    let give = async {
        let project = hosted_project(&rt, &project_id)?;
        if let Some(copy) = own_link(&rt, &project, None).await? {
            open(&rt)?.1.give_link(&project_id, &to, &copy)?;
            projects::changed();
        }
        Ok::<(), Fail>(())
    };
    if let Err(e) = give.await {
        tracing::warn!(error = %e, "could not give the team link to a member");
    }
}

fn link_reply(project: &Project, copy: &LinkCopy, mine: bool) -> Reply {
    let svg =
        render_card_qr_svg(&copy.link).map_err(|(status, message)| Fail::new(status, message))?;
    done(json!({
        "link": copy.link,
        "svg": svg,
        "title": project.title,
        "room": project.room,
        "ask_first": copy.ask_first,
        "until": copy.until,
        "mine": mine,
        "pending": false,
        "once": false,
    }))
}

/// The team somebody would come into: the one given, or the team of the project given.
fn led_to(rt: &ModestyRuntime, id: &str) -> std::result::Result<Project, Fail> {
    let project = my_project(rt, id)?;
    match &project.team {
        Some(team) => my_project(rt, team),
        None => Ok(project),
    }
}

/// `GET /api/people/projects/{id}/link`: the one link that lets people in, with its code.
/// Everybody in a team can give it out. Somebody whose Modesty does not keep the team asks for
/// it first, and gets `pending` until it is there.
pub async fn api_project_link(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Reply {
    let project = led_to(&rt, &id)?;
    let (me, copy) = {
        let (identity, store) = open(&rt)?;
        let copy = store.link_copy(&project.project_id, Utc::now().timestamp())?;
        (identity.peer_id().to_string(), copy)
    };
    if project.host == me {
        return match own_link(&rt, &project, None).await? {
            Some(copy) => link_reply(&project, &copy, true),
            // An older relay: a link for one person, which needs a Modesty on the other side.
            None => {
                let mut body = one_person_link(&rt, Some(&project))?;
                body["title"] = json!(project.title);
                body["room"] = json!(project.room);
                body["mine"] = json!(true);
                body["pending"] = json!(false);
                body["once"] = json!(true);
                done(body)
            }
        };
    }
    let soon = Utc::now().timestamp() + COPY_IS_OLD_SECS;
    if copy.as_ref().is_none_or(|c| c.until < soon) {
        open(&rt)?.1.ask_for_link(&me, &project.project_id)?;
        projects::changed();
    }
    let Some(mut copy) = copy else {
        return done(json!({
            "title": project.title,
            "room": project.room,
            "mine": false,
            "pending": true,
        }));
    };
    // The page says who sent the link, and that is not whoever keeps the team.
    let name = load_peer_config(&rt.data_dir_path()).display_name;
    copy.link = with_sender(&copy.link, &project.title, &name);
    link_reply(&project, &copy, false)
}

fn with_sender(link: &str, title: &str, name: &str) -> String {
    match TeamLink::parse(link) {
        Some((relay, link)) => link.url(&relay, title, Some(name)),
        None => link.to_string(),
    }
}

#[derive(Debug, Deserialize)]
pub struct LinkSetReq {
    /// The owner says yes before anybody comes in.
    pub ask_first: Option<bool>,
    /// Makes a new link. The old one stops working.
    #[serde(default)]
    pub renew: bool,
}

/// `POST /api/people/projects/{id}/link`: how the link works. Answers with the link as it is now.
pub async fn api_project_link_set(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<LinkSetReq>,
) -> Reply {
    let id = led_to(&rt, &id)?.project_id;
    let project = hosted_project(&rt, &id)?;
    if req.renew {
        let (identity, store) = open(&rt)?;
        if let Some(old) = store.renew_door(identity.peer_id(), &id)? {
            forget_at_relay(&rt, old);
            projects::changed();
        }
    }
    match own_link(&rt, &project, req.ask_first).await? {
        Some(copy) => link_reply(&project, &copy, true),
        None => Err(bad("this works only with a newer relay")),
    }
}

// ---------------------------------------------------------------------------
// Coming in
// ---------------------------------------------------------------------------

/// Somebody who came with the link of a team kept here.
pub(crate) struct Arriving<'a> {
    pub env: &'a OuterEnvelope,
    pub hello: &'a InnerPayload,
    /// Who they are. For somebody new, what their card says.
    pub contact: PeerContact,
    pub door: Door,
}

/// Takes in somebody who came with the link of a team: a browser, or another Modesty. A browser
/// can never become a contact of the owner, and a contact can never pass as a browser.
pub(crate) fn arrive(
    rt: &ModestyRuntime,
    identity: &PeerIdentity,
    store: &PeerStore,
    who: Arriving<'_>,
    pending_reply: &mut Option<PendingRelaySend>,
) -> modesty_peer::Result<InboundOutcome> {
    let Arriving {
        env,
        hello,
        contact,
        door,
    } = who;
    let now = Utc::now().timestamp();
    let me = identity.peer_id();
    let known = store.get_contact(&contact.peer_id)?.map(|c| c.status);
    let guest = match known {
        Some(_) => store.is_guest(&contact.peer_id)?,
        None => hello
            .meta
            .extra
            .as_ref()
            .is_some_and(|e| e["guest"] == true),
    };
    let arrival = if guest {
        // The page is at the relay this team uses, whatever its card says.
        let contact = PeerContact {
            relay_url: load_peer_config(&rt.data_dir_path()).relay_url,
            ..contact.clone()
        };
        store.guest_arrives(me, &door, &contact, &hello.body, now)?
    } else {
        // Whoever the owner asked to connect with them is somebody they know.
        let asked = known == Some(PeerStatus::PendingOutbound);
        if asked || !door.ask_first && known != Some(PeerStatus::Active) {
            if known.is_none() {
                store.upsert_contact(&contact)?;
            }
            accept_hello(rt, identity, store, env, hello, &contact, pending_reply)?;
        }
        if !door.ask_first {
            if known != Some(PeerStatus::Active) {
                // The invitation goes out after the answer to their Hello.
                return Ok(InboundOutcome::HandshakeComplete {
                    peer_id: contact.peer_id,
                    project_id: Some(door.project_id),
                });
            }
            store.invite_to_project(me, &door.project_id, &contact)?;
            projects::changed();
            return Ok(InboundOutcome::quiet());
        }
        let arrival = store.knock_with_own_modesty(&door, &contact, now)?;
        let waits = matches!(arrival, Arrival::Waiting { .. });
        if waits && matches!(known, None | Some(PeerStatus::PendingInbound)) {
            store.upsert_contact(&contact)?;
            store.save_message(&hello_row(env, hello, now))?;
        }
        arrival
    };
    projects::changed();
    let (action, alert, then) = match arrival {
        Arrival::In { name } => (
            "team_guest_in",
            Some(ProjectAlert::Joined { name }),
            Some(After::Brief(door.project_id.clone())),
        ),
        Arrival::Waiting { first } => (
            "team_knock",
            first.then(|| ProjectAlert::Knock {
                name: contact.display_name.clone(),
            }),
            None,
        ),
        Arrival::Nothing => ("team_link_used_again", None, None),
    };
    audit_peer_event(rt, action, &contact.peer_id, &env.msg_id, "hello", true);
    let project = store.get_project(&door.project_id)?;
    Ok(InboundOutcome::Project {
        note: alert.zip(project).map(|(alert, p)| PersonNote::Project {
            project_id: p.project_id,
            title: p.title,
            alert,
        }),
        then,
    })
}

/// The Hello of somebody who waits, as `/api/peers/{id}/approve` looks for it.
fn hello_row(env: &OuterEnvelope, hello: &InnerPayload, now: i64) -> PeerMessageRow {
    PeerMessageRow {
        msg_id: env.msg_id.clone(),
        thread_id: hello.thread_id.clone(),
        peer_id: env.from.clone(),
        direction: MessageDirection::Inbound,
        kind: MessageKind::Hello,
        hop: hello.hop,
        status: "pending_approval".to_string(),
        subject: hello.subject.clone(),
        body: hello.body.clone(),
        artifacts_json: json!({
            "invite_token": hello.invite_token,
            "card_uri": hello.card_uri,
        })
        .to_string(),
        created_at: now,
        delivered_at: Some(now),
    }
}

/// `POST /api/people/projects/{id}/knocks/{peer}`: the yes or no to somebody at the door.
pub async fn api_project_knock(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((id, peer)): Path<(String, String)>,
    Json(req): Json<YesNoReq>,
) -> Reply {
    hosted_project(&rt, &id)?;
    let (guest, status) = {
        let (identity, store) = open(&rt)?;
        let me = identity.peer_id();
        let waits = |k: &Knock| k.project_id == id && k.peer_id == peer;
        if !store.knocks()?.iter().any(waits) {
            return Err(not_there("person"));
        }
        let knock = store
            .answer_knock(me, &id, &peer, req.yes, Utc::now().timestamp())?
            .ok_or_else(|| bad("there is no room for more people"))?;
        let contact = store.get_contact(&peer)?;
        if let Some(c) = contact.as_ref().filter(|c| c.status == PeerStatus::Active) {
            if req.yes && !knock.guest {
                store.invite_to_project(me, &id, c)?;
            }
        }
        (knock.guest, contact.map(|c| c.status))
    };
    projects::changed();
    if req.yes && guest {
        tokio::spawn(brief(rt, id));
    } else if req.yes && status == Some(PeerStatus::PendingInbound) {
        // Their Modesty is not connected yet. The invitation follows by itself.
        let resp = approve(rt, peer, ApprovePeerReq::default(), Some(id)).await;
        if !resp.status().is_success() {
            return Ok(resp);
        }
    }
    done(json!({}))
}

/// Tells guests who came in what is going on.
pub(crate) async fn brief(rt: Arc<ModestyRuntime>, project_id: String) {
    if let Err(e) = projects::brief_guests(rt, project_id).await {
        tracing::warn!(error = %e, "could not tell a guest what is going on");
    }
}

/// `POST /api/people/projects/{id}/people/{member}/remove`: takes somebody out of a team and
/// all its projects. The link changes, so they do not come back with the old one.
pub async fn api_project_take_out(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((id, member)): Path<(String, String)>,
) -> Reply {
    hosted_project(&rt, &id)?;
    let old = {
        let (identity, store) = open(&rt)?;
        store
            .take_out(identity.peer_id(), &id, &member, Utc::now().timestamp())?
            .ok_or_else(|| not_there("person"))?
    };
    if let Some(old) = old {
        forget_at_relay(&rt, old);
    }
    projects::changed();
    done(json!({}))
}

// ---------------------------------------------------------------------------
// Somebody else's link
// ---------------------------------------------------------------------------

/// Finds the link of a team in what was pasted, with or without words around it.
fn team_link_in(text: &str) -> Option<(String, TeamLink)> {
    link_words(text).find_map(TeamLink::parse)
}

fn link_words(text: &str) -> impl Iterator<Item = &str> {
    let is_end = |c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_';
    text.split_whitespace()
        .filter_map(|word| Some(&word[word.find("http")?..]))
        .map(move |word| word.trim_end_matches(is_end))
}

#[derive(Debug, Deserialize)]
pub struct LookReq {
    pub link: String,
}

/// `POST /api/people/look`: what a team's link leads to, for the question before joining.
/// Nobody hears that somebody looked.
pub async fn api_people_look(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<LookReq>,
) -> Reply {
    let inside = read_team_link(&rt, &req.link)
        .await?
        .ok_or_else(|| bad("this link does not work"))?;
    let allow_http_local = load_peer_config(&rt.data_dir_path()).allow_http_local;
    let (_, card) =
        card_in(&inside.card, allow_http_local).ok_or_else(|| bad("this link does not work"))?;
    let sender = link_words(&req.link)
        .find(|word| TeamLink::parse(word).is_some())
        .and_then(TeamLink::sender);
    let short = |text: &str, most: usize| text.chars().take(most).collect::<String>();
    let people: Vec<Value> = inside
        .people
        .iter()
        .take(FACES)
        .map(|p| json!({ "id": p.id, "name": short(&p.name, MAX_CARD_NAME_CHARS) }))
        .collect();
    done(json!({
        "title": short(&inside.title, MAX_PROJECT_TITLE_CHARS),
        "room": inside.room,
        "name": sender.unwrap_or(card.name),
        "ask_first": inside.ask,
        "people": people,
        "count": inside.count,
    }))
}

/// What the link of a team leads to, when there is one in this text. The relay in it can be
/// any public one.
pub(crate) async fn read_team_link(
    rt: &ModestyRuntime,
    text: &str,
) -> std::result::Result<Option<LinkInside>, Fail> {
    let Some((relay, link)) = team_link_in(text) else {
        return Ok(None);
    };
    let away = |_| {
        Fail::new(
            StatusCode::BAD_GATEWAY,
            "this link could not be opened just now, please try again",
        )
    };
    let allow_http_local = load_peer_config(&rt.data_dir_path()).allow_http_local;
    let base = validate_and_resolve_relay_url(&relay, allow_http_local)
        .await
        .map_err(|_| bad("this link does not work"))?;
    let mut answer = peer_http_client()
        .get(format!("{base}/v1/links/{}", link.id))
        .send()
        .await
        .map_err(away)?;
    if answer.status().is_client_error() {
        return Err(bad("this link does not work any more"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(away)? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_LINK_ANSWER {
            return Err(bad("this link does not work"));
        }
    }
    let inside = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| link.open(v["sealed"].as_str()?).ok())
        .ok_or_else(|| bad("this link does not work"))?;
    Ok(Some(inside))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_team_link_is_found_among_other_words() {
        let link = TeamLink::new();
        let url = link.url("https://relay.example.com", "Garden club", Some("Sam"));
        for text in [
            url.clone(),
            format!("Come and join us: {url} see you!"),
            format!("({url})"),
            format!("Look:\n{url}.\n"),
        ] {
            let (relay, found) = team_link_in(&text).unwrap();
            assert_eq!(
                (relay.as_str(), &found),
                ("https://relay.example.com", &link)
            );
        }
        for no in ["hello", "https://example.com", "modesty://peer?v=1", "http"] {
            assert!(team_link_in(no).is_none(), "{no}");
        }
    }

    #[test]
    fn a_member_puts_their_own_name_on_the_link() {
        let link = TeamLink::new();
        let plain = link.url("https://relay.example.com", "Garden club", None);
        let sent = with_sender(&plain, "Garden club", "Sam");
        assert!(sent.starts_with(&format!("{plain}.")), "{sent}");
        assert_eq!(TeamLink::parse(&sent).unwrap().1, link);
        assert_eq!(with_sender(&sent, "Garden club", "Sam"), sent);
    }
}
