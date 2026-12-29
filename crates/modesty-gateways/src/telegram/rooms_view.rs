//! What the Modesty app shows of the firm's rooms: the list of rooms and people, a
//! room's conversation, and sending a message as the person at this desk.
//!
//! These routes are the app's whole view of the rooms. The app never talks to the rooms
//! server itself, so the server behind them can change without the screen changing.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use modesty_core::ModestyRuntime;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex as TokioMutex;

use super::rooms::{
    encode_segment, files_of, files_only_text, localpart, message_content, mime_for,
    parse_file_address, rooms_homeserver_ok, safe_file_name, shown_name, thread_of, RoomFile,
    RoomSpot, RoomsClient, MAX_ROOM_FILE_BYTES,
};

/// Accounts of Modestys start with this; everything else is a person.
const AGENT_PREFIX: &str = "modesty-";
const DEFAULT_HISTORY: usize = 60;
const MAX_HISTORY: usize = 200;
const MAX_MESSAGE_CHARS: usize = 8_000;
/// Room names and the list of people change rarely.
const DIRECTORY_TTL: Duration = Duration::from_secs(20);

type ApiError = (StatusCode, String);

fn bad_gateway(e: anyhow::Error) -> ApiError {
    (StatusCode::BAD_GATEWAY, e.to_string())
}

pub(crate) fn is_agent(user_id: &str) -> bool {
    localpart(user_id).starts_with(AGENT_PREFIX)
}

/// `@modesty-jordan:host` is shown as "Jordan's Modesty", `@jordan:host` as "Jordan".
pub(crate) fn display_name(user_id: &str) -> String {
    let local = localpart(user_id);
    match local.strip_prefix(AGENT_PREFIX) {
        Some(owner) if !owner.is_empty() => {
            format!("{}'s Modesty", shown_name(&format!("@{owner}:x")))
        }
        _ => shown_name(user_id),
    }
}

/// The text as written for people: a leading `@account` of someone the message
/// mentions is taken off, since the app shows the mention by name.
pub(crate) fn clean_body(body: &str, mentions: &[String]) -> String {
    let mut out = body.trim();
    for id in mentions {
        let tag = format!("@{}", localpart(id));
        if out.len() >= tag.len() && out[..tag.len()].eq_ignore_ascii_case(&tag) {
            out = out[tag.len()..].trim_start_matches([' ', ':', ',']);
            break;
        }
    }
    out.to_string()
}

/// One room message in the shape the app shows.
pub(crate) fn message_view(ev: &Value) -> Option<Value> {
    if ev["type"] != "m.room.message" {
        return None;
    }
    if ev["content"]["m.relates_to"]["rel_type"] == "m.replace" {
        return None;
    }
    let body = ev["content"]["body"].as_str()?;
    let sender = ev["sender"].as_str()?;
    let files = files_of(&ev["content"]);
    let mentions: Vec<String> = ev["content"]["m.mentions"]["user_ids"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut text = clean_body(body, &mentions);
    // A message that is only files repeats their names as its text.
    if !files.is_empty()
        && (text == files_only_text(&files) || ev["content"]["msgtype"] != "m.text")
    {
        text.clear();
    }
    Some(json!({
        "id": ev["event_id"].as_str().unwrap_or(""),
        "from": sender,
        "name": display_name(sender),
        "agent": is_agent(sender),
        "text": text,
        "files": files,
        "thread": thread_of(&ev["content"]),
        "ts": ev["origin_server_ts"].as_u64().unwrap_or(0),
        "reply_to": ev["content"]["m.relates_to"]["m.in_reply_to"]["event_id"].as_str(),
        "mentions": mentions.iter().map(|id| json!({"id": id, "name": display_name(id)})).collect::<Vec<_>>(),
    }))
}

#[derive(Clone, Debug)]
pub(crate) struct RoomEntry {
    id: String,
    name: String,
    topic: String,
    members: Vec<String>,
}

/// The other one in a direct message: a room without a name that holds two.
pub(crate) fn direct_with<'a>(room: &'a RoomEntry, me: &str) -> Option<&'a str> {
    if !room.name.is_empty() || room.members.len() != 2 {
        return None;
    }
    room.members.iter().map(String::as_str).find(|m| *m != me)
}

/// Who invited this person, from an open invitation.
pub(crate) fn inviter<'a>(invite: &'a Value, me: &str) -> Option<&'a str> {
    invite["invite_state"]["events"]
        .as_array()?
        .iter()
        .find(|e| e["type"] == "m.room.member" && e["state_key"].as_str() == Some(me))?["sender"]
        .as_str()
}

/// Accept what people of the firm open with this person, so a direct message just appears.
async fn accept_invites(client: &RoomsClient, me: &str) {
    const FILTER: &str = "%7B%22presence%22%3A%7B%22types%22%3A%5B%5D%7D%2C%22room%22%3A%7B%22timeline%22%3A%7B%22limit%22%3A1%7D%2C%22state%22%3A%7B%22types%22%3A%5B%5D%7D%7D%7D";
    let Ok(sync) = client
        .get(&format!(
            "/_matrix/client/v3/sync?timeout=0&filter={FILTER}"
        ))
        .await
    else {
        return;
    };
    let host = |id: &str| id.split_once(':').map(|(_, h)| h.to_string());
    for (room, inv) in sync["rooms"]["invite"].as_object().into_iter().flatten() {
        let Some(from) = inviter(inv, me) else {
            continue;
        };
        if host(from).is_some() && host(from) == host(me) {
            let path = format!("/_matrix/client/v3/rooms/{}/join", encode_segment(room));
            let _ = client.send(reqwest::Method::POST, &path, json!({})).await;
        }
    }
}

#[derive(Default)]
struct Directory {
    fetched: Option<Instant>,
    /// The rooms this person is in. Spaces are left out.
    rooms: Vec<RoomEntry>,
    people: Vec<String>,
    me: String,
    token_mark: String,
}

static DIRECTORY: OnceLock<TokioMutex<Directory>> = OnceLock::new();

fn directory() -> &'static TokioMutex<Directory> {
    DIRECTORY.get_or_init(|| TokioMutex::new(Directory::default()))
}

/// A connection that acts as the person at this desk, when their sign-in is saved.
async fn person_client(rt: &Arc<ModestyRuntime>) -> Result<RoomsClient, ApiError> {
    let (hs, tok) = {
        let vault = rt.vault.read().await;
        (
            vault
                .get_unscoped("rooms", "homeserver")
                .map(str::to_string),
            vault
                .get_unscoped("rooms", "person_access_token")
                .map(str::to_string),
        )
    };
    match (hs, tok) {
        (Some(hs), Some(tok)) if rooms_homeserver_ok(&hs) => Ok(RoomsClient::new(&hs, &tok)),
        _ => Err((
            StatusCode::CONFLICT,
            "the rooms are not set up on this desk".to_string(),
        )),
    }
}

async fn state_text(client: &RoomsClient, room: &str, kind: &str, field: &str) -> String {
    let path = format!(
        "/_matrix/client/v3/rooms/{}/state/{kind}",
        encode_segment(room)
    );
    client
        .get(&path)
        .await
        .ok()
        .and_then(|v| v[field].as_str().map(str::to_string))
        .unwrap_or_default()
}

async fn refresh_directory(client: &RoomsClient, dir: &mut Directory) -> anyhow::Result<()> {
    let who = client.get("/_matrix/client/v3/account/whoami").await?;
    dir.me = who["user_id"].as_str().unwrap_or("").to_string();
    accept_invites(client, &dir.me).await;
    let joined = client.get("/_matrix/client/v3/joined_rooms").await?;
    let mut rooms = Vec::new();
    let mut people: Vec<String> = Vec::new();
    for id in joined["joined_rooms"].as_array().into_iter().flatten() {
        let Some(id) = id.as_str() else { continue };
        if state_text(client, id, "m.room.create", "type").await == "m.space" {
            continue;
        }
        let name = state_text(client, id, "m.room.name", "name").await;
        let topic = state_text(client, id, "m.room.topic", "topic").await;
        let members = client
            .get(&format!(
                "/_matrix/client/v3/rooms/{}/joined_members",
                encode_segment(id)
            ))
            .await
            .ok();
        let members: Vec<String> = members
            .as_ref()
            .and_then(|m| m["joined"].as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for user in &members {
            if !people.contains(user) {
                people.push(user.clone());
            }
        }
        rooms.push(RoomEntry {
            id: id.to_string(),
            name,
            topic,
            members,
        });
    }
    rooms.sort_by_key(|r| r.name.to_lowercase());
    people.sort_by_key(|id| (is_agent(id), display_name(id).to_lowercase()));
    dir.rooms = rooms;
    dir.people = people;
    dir.fetched = Some(Instant::now());
    Ok(())
}

/// The rooms this person is in, the newest message of each, and who is in the firm.
pub(crate) async fn api_rooms_list(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, ApiError> {
    let client = match person_client(&rt).await {
        Ok(c) => c,
        Err(_) => {
            return Ok(Json(
                json!({"configured": false, "rooms": [], "people": []}),
            ))
        }
    };
    let (rooms, people, me) = {
        let mut dir = directory().lock().await;
        let mark = client.token_mark();
        let stale =
            dir.token_mark != mark || dir.fetched.is_none_or(|t| t.elapsed() > DIRECTORY_TTL);
        if stale {
            dir.token_mark = mark;
            refresh_directory(&client, &mut dir)
                .await
                .map_err(bad_gateway)?;
        }
        (dir.rooms.clone(), dir.people.clone(), dir.me.clone())
    };
    let mut out = Vec::new();
    for room in rooms {
        let path = format!(
            "/_matrix/client/v3/rooms/{}/messages?dir=b&limit=8",
            encode_segment(&room.id)
        );
        let last = client.get(&path).await.ok().and_then(|v| {
            v["chunk"]
                .as_array()
                .and_then(|c| c.iter().find_map(message_view))
        });
        let dm = direct_with(&room, &me)
            .map(|id| json!({"id": id, "name": display_name(id), "agent": is_agent(id)}));
        out.push(json!({
            "id": room.id, "name": room.name, "topic": room.topic, "last": last, "dm": dm,
        }));
    }
    let agent_of_me = format!(
        "@{AGENT_PREFIX}{}:{}",
        localpart(&me),
        me.split_once(':').map(|(_, host)| host).unwrap_or("")
    );
    Ok(Json(json!({
        "configured": true,
        "me": {"id": me, "name": display_name(&me), "agent_id": agent_of_me},
        "rooms": out,
        "people": people.iter().map(|id| json!({
            "id": id, "name": display_name(id), "agent": is_agent(id), "me": *id == me,
        })).collect::<Vec<_>>(),
    })))
}

async fn person_id(client: &RoomsClient) -> anyhow::Result<String> {
    let mark = client.token_mark();
    {
        let dir = directory().lock().await;
        if dir.token_mark == mark && !dir.me.is_empty() {
            return Ok(dir.me.clone());
        }
    }
    let who = client.get("/_matrix/client/v3/account/whoami").await?;
    Ok(who["user_id"].as_str().unwrap_or("").to_string())
}

/// The reactions to one message, in the order they first came. `events` is newest first,
/// and a reaction always comes after its message, so the page that holds the message
/// holds all of them. A reaction that was taken back has no content and is not counted.
pub(crate) fn reactions_for(events: &[Value], message: &str, me: &str) -> Vec<Value> {
    let mut out: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
    for ev in events.iter().rev() {
        let rel = &ev["content"]["m.relates_to"];
        if ev["type"] != "m.reaction" || rel["event_id"].as_str() != Some(message) {
            continue;
        }
        let (Some(key), Some(from)) = (rel["key"].as_str(), ev["sender"].as_str()) else {
            continue;
        };
        let at = match out.iter().position(|(k, _, _)| k == key) {
            Some(i) => i,
            None => {
                out.push((key.to_string(), Vec::new(), None));
                out.len() - 1
            }
        };
        out[at].1.push(display_name(from));
        if from == me {
            out[at].2 = ev["event_id"].as_str().map(str::to_string);
        }
    }
    out.into_iter()
        .map(|(emoji, names, mine)| json!({"emoji": emoji, "names": names, "mine": mine}))
        .collect()
}

#[derive(Debug, Deserialize)]
pub(crate) struct HistoryQuery {
    limit: Option<usize>,
}

/// A room's conversation, oldest first.
pub(crate) async fn api_rooms_messages(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(room): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>, ApiError> {
    let client = person_client(&rt).await?;
    let limit = q.limit.unwrap_or(DEFAULT_HISTORY).clamp(1, MAX_HISTORY);
    let path = format!(
        "/_matrix/client/v3/rooms/{}/messages?dir=b&limit={limit}",
        encode_segment(&room)
    );
    let page = client.get(&path).await.map_err(bad_gateway)?;
    let mut messages: Vec<Value> = page["chunk"]
        .as_array()
        .map(|c| c.iter().filter_map(message_view).collect())
        .unwrap_or_default();
    messages.reverse();
    let me = person_id(&client).await.map_err(bad_gateway)?;
    let chunk = page["chunk"].as_array().cloned().unwrap_or_default();
    for m in &mut messages {
        let id = m["id"].as_str().unwrap_or("").to_string();
        m["reactions"] = json!(reactions_for(&chunk, &id, &me));
    }
    Ok(Json(json!({"messages": messages})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct SendReq {
    text: String,
    /// Who the message is for, when it is addressed to someone: their account id.
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    reply_to: Option<String>,
    /// The first message of the thread this goes into.
    #[serde(default)]
    thread: Option<String>,
    #[serde(default)]
    files: Vec<RoomFile>,
}

/// What goes to the rooms server for a message, addressed or not.
pub(crate) fn outgoing_content(req: &SendReq) -> Option<Value> {
    let text: String = req.text.trim().chars().take(MAX_MESSAGE_CHARS).collect();
    if text.is_empty() && req.files.is_empty() {
        return None;
    }
    let some = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    let spot = RoomSpot {
        reply_to: some(&req.reply_to).unwrap_or_default(),
        thread: some(&req.thread),
    };
    let mut content = message_content(&text, &req.files, &spot);
    if let Some(to) = some(&req.to) {
        let body = content["body"].as_str().unwrap_or("").to_string();
        content["body"] = json!(format!("@{} {body}", localpart(&to)));
        content["m.mentions"] = json!({"user_ids": [to]});
    }
    Some(content)
}

/// Say something in a room as the person at this desk.
pub(crate) async fn api_rooms_send(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(room): Path<String>,
    Json(req): Json<SendReq>,
) -> Result<Json<Value>, ApiError> {
    let client = person_client(&rt).await?;
    let Some(content) = outgoing_content(&req) else {
        return Err((StatusCode::BAD_REQUEST, "nothing to send".to_string()));
    };
    let path = format!(
        "/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
        encode_segment(&room),
        uuid::Uuid::new_v4().simple()
    );
    let sent = client
        .send(reqwest::Method::PUT, &path, content)
        .await
        .map_err(bad_gateway)?;
    Ok(Json(json!({"ok": true, "id": sent["event_id"].as_str()})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct UploadQuery {
    name: String,
}

/// Put a file on the rooms server, to be sent with the next message. The body is the
/// file itself.
pub(crate) async fn api_rooms_upload(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    let client = person_client(&rt).await?;
    if body.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "the file is empty".to_string()));
    }
    if body.len() as u64 > MAX_ROOM_FILE_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "that file is larger than a room takes".to_string(),
        ));
    }
    let name = safe_file_name(&q.name);
    let size = body.len() as u64;
    let address = client
        .upload(&name, mime_for(&name), body.to_vec())
        .await
        .map_err(bad_gateway)?;
    Ok(Json(json!(RoomFile {
        name,
        address,
        size
    })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReactReq {
    message: String,
    emoji: String,
    /// The person's own reaction to take back, instead of adding one.
    #[serde(default)]
    remove: Option<String>,
}

/// React to a message as the person at this desk, or take the reaction back.
pub(crate) async fn api_rooms_react(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(room): Path<String>,
    Json(req): Json<ReactReq>,
) -> Result<Json<Value>, ApiError> {
    let client = person_client(&rt).await?;
    let txn = uuid::Uuid::new_v4().simple().to_string();
    let base = format!("/_matrix/client/v3/rooms/{}", encode_segment(&room));
    let (path, body) = match req.remove.as_deref().filter(|r| !r.is_empty()) {
        Some(mine) => (
            format!("{base}/redact/{}/{txn}", encode_segment(mine)),
            json!({}),
        ),
        None => {
            let emoji = req.emoji.trim();
            if emoji.is_empty() || emoji.chars().count() > 12 || req.message.is_empty() {
                return Err((StatusCode::BAD_REQUEST, "no reaction given".to_string()));
            }
            (
                format!("{base}/send/m.reaction/{txn}"),
                json!({"m.relates_to": {
                    "rel_type": "m.annotation", "event_id": req.message, "key": emoji,
                }}),
            )
        }
    };
    client
        .send(reqwest::Method::PUT, &path, body)
        .await
        .map_err(bad_gateway)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct DirectReq {
    user: String,
}

/// Open the direct message with a person or a Modesty: the one there is, or a new one.
pub(crate) async fn api_rooms_direct(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<DirectReq>,
) -> Result<Json<Value>, ApiError> {
    let client = person_client(&rt).await?;
    // Held to the end, so two quick clicks do not open two.
    let mut dir = directory().lock().await;
    dir.token_mark = client.token_mark();
    refresh_directory(&client, &mut dir)
        .await
        .map_err(bad_gateway)?;
    let me = dir.me.clone();
    if req.user == me || !dir.people.contains(&req.user) {
        return Err((StatusCode::BAD_REQUEST, "nobody by that name".to_string()));
    }
    if let Some(room) = dir
        .rooms
        .iter()
        .find(|r| direct_with(r, &me) == Some(req.user.as_str()))
    {
        return Ok(Json(json!({"ok": true, "id": room.id})));
    }
    let made = client
        .send(
            reqwest::Method::POST,
            "/_matrix/client/v3/createRoom",
            json!({"preset": "trusted_private_chat", "is_direct": true, "invite": [req.user]}),
        )
        .await
        .map_err(bad_gateway)?;
    let id = made["room_id"].as_str().unwrap_or("").to_string();
    // Known from now on, also before the other side has joined.
    dir.rooms.push(RoomEntry {
        id: id.clone(),
        name: String::new(),
        topic: String::new(),
        members: vec![me, req.user],
    });
    Ok(Json(json!({"ok": true, "id": id})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct SaveReq {
    address: String,
    name: String,
}

/// A free name in `dir`: `letter.pdf`, then `letter (2).pdf`, and so on.
pub(crate) fn free_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (2..10_000)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Save a file from a room into this person's Downloads folder.
pub(crate) async fn api_rooms_save(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SaveReq>,
) -> Result<Json<Value>, ApiError> {
    let client = person_client(&rt).await?;
    if parse_file_address(&req.address).is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "that is not a file address".to_string(),
        ));
    }
    let bytes = client.download(&req.address).await.map_err(bad_gateway)?;
    let dir = dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .ok_or_else(|| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "no Downloads folder on this machine".to_string(),
            )
        })?;
    let fail = |e: std::io::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    tokio::fs::create_dir_all(&dir).await.map_err(fail)?;
    let path = free_path(&dir, &safe_file_name(&req.name));
    tokio::fs::write(&path, &bytes).await.map_err(fail)?;
    Ok(Json(json!({"ok": true, "path": path.to_string_lossy()})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modestys_are_told_apart_from_people_by_account() {
        assert!(is_agent("@modesty-jordan:contoso.internal"));
        assert!(!is_agent("@jordan:contoso.internal"));
        assert_eq!(
            display_name("@modesty-jordan:contoso.internal"),
            "Jordan's Modesty"
        );
        assert_eq!(display_name("@cameron:contoso.internal"), "Cameron");
    }

    #[test]
    fn the_account_tag_is_taken_off_the_shown_text() {
        let to = vec!["@modesty-jordan:contoso.internal".to_string()];
        assert_eq!(
            clean_body("@modesty-jordan print the letter", &to),
            "print the letter"
        );
        assert_eq!(clean_body("@Modesty-Jordan: print it", &to), "print it");
        assert_eq!(clean_body("print the letter", &to), "print the letter");
        assert_eq!(
            clean_body("@modesty-jordan print", &[]),
            "@modesty-jordan print"
        );
    }

    #[test]
    fn a_message_is_shaped_for_the_app() {
        let ev = json!({
            "type": "m.room.message", "event_id": "$1", "sender": "@cameron:contoso.internal",
            "origin_server_ts": 5,
            "content": {"msgtype": "m.text", "body": "@modesty-jordan print it",
                "m.mentions": {"user_ids": ["@modesty-jordan:contoso.internal"]}},
        });
        let v = message_view(&ev).expect("view");
        assert_eq!(v["name"], "Cameron");
        assert_eq!(v["agent"], false);
        assert_eq!(v["text"], "print it");
        assert_eq!(v["mentions"][0]["name"], "Jordan's Modesty");
        assert!(message_view(&json!({"type": "m.room.member"})).is_none());
        let edit = json!({"type": "m.room.message", "sender": "@a:b",
            "content": {"body": "x", "m.relates_to": {"rel_type": "m.replace"}}});
        assert!(message_view(&edit).is_none());
    }

    #[test]
    fn a_file_message_carries_its_name_size_and_address() {
        let ev = json!({
            "type": "m.room.message", "event_id": "$2", "sender": "@modesty-jordan:contoso.internal",
            "origin_server_ts": 6,
            "content": {"msgtype": "m.file", "body": "letter.pdf", "filename": "../letter.pdf",
                "url": "mxc://contoso.internal/abc", "info": {"size": 2048}},
        });
        let v = message_view(&ev).expect("view");
        assert_eq!(v["files"][0]["name"], "letter.pdf");
        assert_eq!(v["files"][0]["size"], 2048);
        assert_eq!(v["files"][0]["address"], "mxc://contoso.internal/abc");
        assert_eq!(v["text"], "");
        assert_eq!(v["agent"], true);
    }

    #[test]
    fn a_saved_file_never_replaces_another() {
        let dir = std::env::temp_dir().join(format!("rooms-save-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_path(&dir, "a.pdf"), dir.join("a.pdf"));
        std::fs::write(dir.join("a.pdf"), b"1").unwrap();
        assert_eq!(free_path(&dir, "a.pdf"), dir.join("a (2).pdf"));
        std::fs::write(dir.join("a (2).pdf"), b"1").unwrap();
        assert_eq!(free_path(&dir, "a.pdf"), dir.join("a (3).pdf"));
        std::fs::write(dir.join("notes"), b"1").unwrap();
        assert_eq!(free_path(&dir, "notes"), dir.join("notes (2)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn say(v: Value) -> Option<Value> {
        outgoing_content(&serde_json::from_value(v).unwrap())
    }

    #[test]
    fn an_addressed_message_carries_a_real_mention() {
        let c =
            say(json!({"text": " print it ", "to": "@modesty-jordan:contoso.internal"})).unwrap();
        assert_eq!(c["body"], "@modesty-jordan print it");
        assert_eq!(
            c["m.mentions"]["user_ids"][0],
            "@modesty-jordan:contoso.internal"
        );
        let plain = say(json!({"text": "hello"})).unwrap();
        assert_eq!(plain["body"], "hello");
        assert!(plain.get("m.mentions").is_none());
        assert!(say(json!({"text": "   "})).is_none());
    }

    #[test]
    fn files_alone_can_be_sent_and_are_shown_without_text() {
        let mut c = say(json!({"text": "", "thread": "$t", "files": [
            {"name": "a.pdf", "address": "mxc://contoso.internal/a", "size": 3}],
            "to": "@modesty-jordan:contoso.internal"}))
        .unwrap();
        assert_eq!(c["body"], "@modesty-jordan a.pdf");
        c["m.mentions"] = json!({"user_ids": ["@modesty-jordan:contoso.internal"]});
        let v = message_view(&json!({"type": "m.room.message", "event_id": "$1",
            "sender": "@cameron:contoso.internal", "content": c}))
        .unwrap();
        assert_eq!(v["text"], "");
        assert_eq!(v["thread"], "$t");
        assert_eq!(v["files"][0]["name"], "a.pdf");
    }

    #[test]
    fn reactions_are_counted_and_mine_can_be_taken_back() {
        let react = |id: &str, from: &str, key: &str| {
            json!({"type": "m.reaction", "event_id": id, "sender": from,
                "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$m", "key": key}}})
        };
        // Newest first, as the server gives them; the last one was taken back.
        let events = [
            react("$3", "@jeff:h", "👍"),
            react("$2", "@robin:h", "🎉"),
            react("$1", "@robin:h", "👍"),
            json!({"type": "m.reaction", "event_id": "$0", "sender": "@jeff:h", "content": {}}),
        ];
        let got = reactions_for(&events, "$m", "@jeff:h");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["emoji"], "👍");
        assert_eq!(got[0]["names"], json!(["Robin", "Jeff"]));
        assert_eq!(got[0]["mine"], "$3");
        assert!(got[1]["mine"].is_null());
        assert!(reactions_for(&events, "$other", "@jeff:h").is_empty());
    }

    #[test]
    fn a_direct_message_is_a_nameless_room_of_two() {
        let room = |name: &str, members: &[&str]| RoomEntry {
            id: "!r".into(),
            name: name.into(),
            topic: String::new(),
            members: members.iter().map(|m| m.to_string()).collect(),
        };
        assert_eq!(
            direct_with(&room("", &["@a:h", "@b:h"]), "@a:h"),
            Some("@b:h")
        );
        assert_eq!(direct_with(&room("work", &["@a:h", "@b:h"]), "@a:h"), None);
        assert_eq!(
            direct_with(&room("", &["@a:h", "@b:h", "@c:h"]), "@a:h"),
            None
        );
    }

    #[test]
    fn the_inviter_is_read_from_the_invitation() {
        let inv = json!({"invite_state": {"events": [
            {"type": "m.room.member", "state_key": "@b:h", "sender": "@b:h"},
            {"type": "m.room.member", "state_key": "@a:h", "sender": "@b:h"}]}});
        assert_eq!(inviter(&inv, "@a:h"), Some("@b:h"));
        assert_eq!(inviter(&json!({}), "@a:h"), None);
    }
}
