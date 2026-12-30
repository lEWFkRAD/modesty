//! Widgets for the home screen of a phone, over HTTP.
//!
//! - `GET /api/widgets` — the user's widgets and the ones that come with Modesty, to pick one from.
//! - `POST /api/widgets/read` — `{ content }`: the widgets in a message, in order, each with its id
//!   or with what is wrong with it.
//! - `POST /api/widgets/{id}/show` — the finished picture with the places of its keys and clocks.
//! - `POST /api/widgets/{id}/tap` — presses a key.
//! - `GET /api/widgets/glance` — what the ready-made widgets show.
//!
//! A widget is also a piece of work like any other, see [`super::assets`]: its content is the
//! picture.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use base64::Engine as _;
use chrono::{Local, NaiveDateTime};
use modesty_core::widgets::{self, Drawn, Look, Tap};
use modesty_core::{ModestyRuntime, WidgetInfo, WidgetRecord};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

type ApiError = (StatusCode, String);

fn internal(e: anyhow::Error) -> ApiError {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn not_found() -> ApiError {
    (StatusCode::NOT_FOUND, "widget not found".into())
}

async fn record(rt: &ModestyRuntime, id: &str) -> Result<WidgetRecord, ApiError> {
    let found = rt.sessions.widget(id).await.map_err(internal)?;
    found.ok_or_else(not_found)
}

pub(crate) async fn api_widgets_list(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, ApiError> {
    super::assets::sync_assets_once(&rt).await;
    let mut widgets = rt.sessions.widgets().await.map_err(internal)?;
    // Last: a phone starts with the first one.
    widgets.extend(WidgetInfo::ready());
    Ok(Json(json!({ "widgets": widgets })))
}

pub(crate) async fn api_widgets_glance(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, ApiError> {
    let glance = rt.glance().await.map_err(internal)?;
    serde_json::to_value(glance)
        .map(Json)
        .map_err(|e| internal(e.into()))
}

#[derive(Deserialize)]
pub(crate) struct ReadReq {
    content: String,
}

pub(crate) async fn api_widgets_read(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<ReadReq>,
) -> Result<Json<Value>, ApiError> {
    super::assets::sync_assets_once(&rt).await;
    let mut out = Vec::new();
    for read in widgets::in_message(&req.content) {
        let widget = match read {
            Ok(widget) => widget,
            Err(problem) => {
                out.push(json!({ "ok": false, "problem": problem }));
                continue;
            }
        };
        let kept = rt
            .sessions
            .find_asset_by_content("widget", &widget.source())
            .await
            .map_err(internal)?;
        out.push(json!({
            "ok": true,
            "name": widget.name,
            "size": widget.size,
            "id": kept.map(|(asset, _)| asset.id),
        }));
    }
    Ok(Json(json!({ "widgets": out })))
}

#[derive(Deserialize)]
pub(crate) struct ShowReq {
    /// In points. The usual size of the widget when left out.
    width: Option<f32>,
    height: Option<f32>,
    scale: Option<f32>,
    /// The clock where the phone is, such as `2026-12-28T20:15:00`. The phone can ask how the
    /// widget looks later, such as after midnight.
    now: Option<NaiveDateTime>,
    /// The phone draws running clocks itself.
    #[serde(default)]
    own_clocks: bool,
    /// The widget stands on the home screen, not only in the chat.
    #[serde(default)]
    on_phone: bool,
    /// The phone can show what is behind the widget.
    #[serde(default)]
    see_through: bool,
    /// The same for a large one: a phone has to know what is behind that much of it.
    #[serde(default)]
    see_through_big: bool,
    /// The `tag` of the picture that the phone already has.
    have: Option<String>,
}

pub(crate) async fn api_widget_show(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<ShowReq>,
) -> Result<Json<Value>, ApiError> {
    shown(&rt, &id, req).await.map(Json)
}

async fn shown(rt: &Arc<ModestyRuntime>, id: &str, req: ShowReq) -> Result<Value, ApiError> {
    let now = req.now.unwrap_or_else(|| Local::now().naive_local());
    let ready = rt.ready_widget(id, now).await.map_err(internal)?;
    let kept = ready.is_none();
    let mut found = match ready {
        Some(ready) => ready,
        None => record(rt, id).await?,
    };
    if req.on_phone && kept {
        rt.sessions
            .widget_is_on_a_phone(id)
            .await
            .map_err(internal)?;
        found = record(rt, id).await?;
    }
    let looking = kept && rt.look_up_new_widget(&found).await;
    let (usual_w, usual_h) = found.widget.size.points();
    let size = (req.width.unwrap_or(usual_w), req.height.unwrap_or(usual_h));
    let see_through = match found.widget.size {
        widgets::Size::Large => req.see_through_big,
        _ => req.see_through,
    };
    let drawn = drawn(
        &found,
        size,
        req.scale.unwrap_or(2.0),
        now,
        (req.own_clocks, see_through),
    )
    .await?;
    let spots = serde_json::to_value(&drawn.spots).map_err(|e| internal(e.into()))?;
    let mut hash = Sha256::new();
    hash.update(&drawn.png);
    hash.update(spots.to_string());
    let tag: String = hash.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let picture = (req.have.as_deref() != Some(tag.as_str()))
        .then(|| base64::engine::general_purpose::STANDARD.encode(&drawn.png));
    Ok(json!({
        "id": found.id,
        "name": found.widget.name,
        "size": found.widget.size,
        "version": found.version,
        "session_id": found.session_id,
        "tag": tag,
        "picture": picture,
        "spots": spots,
        "words": drawn.words,
        "paper": drawn.paper,
        "changes_daily": drawn.changes_daily,
        "looking": looking,
    }))
}

/// The picture of one version, for a page or an app that shows pieces of work.
pub(crate) async fn picture(
    rt: &ModestyRuntime,
    id: &str,
    source: &str,
) -> Result<Vec<u8>, ApiError> {
    let mut found = record(rt, id).await?;
    if found.widget.source() != source {
        found.widget = widgets::read(source).map_err(|_| not_found())?;
    }
    let size = found.widget.size.points();
    let now = Local::now().naive_local();
    Ok(drawn(&found, size, 3.0, now, (false, false)).await?.png)
}

/// Draws on a thread of its own, two at a time.
pub(crate) async fn drawn(
    record: &WidgetRecord,
    (width, height): (f32, f32),
    scale: f32,
    now: NaiveDateTime,
    (own_clocks, see_through): (bool, bool),
) -> Result<Drawn, ApiError> {
    static ROOM: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _room = ROOM.acquire().await.map_err(|e| internal(e.into()))?;
    let (values, missing) = record.values(now.date());
    let widget = record.widget.clone();
    tokio::task::spawn_blocking(move || {
        widgets::draw(
            &widget,
            &Look {
                width,
                height,
                scale,
                values: &values,
                missing: &missing,
                now,
                own_clocks,
                see_through,
            },
        )
    })
    .await
    .map_err(|e| internal(e.into()))?
    .ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "This widget could not be drawn.".into(),
        )
    })
}

#[derive(Deserialize)]
pub(crate) struct TapReq {
    n: usize,
    now: Option<NaiveDateTime>,
    /// Also answers with how the widget looks now, which saves the phone a second trip.
    show: Option<ShowReq>,
}

/// `{ "say": …, "session_id": … }` for a key that opens the app: the message to put in the
/// message box, and the chat it belongs to. The user sends it, because the words are not theirs.
pub(crate) async fn api_widget_tap(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<TapReq>,
) -> Result<Json<Value>, ApiError> {
    let now = req.now.unwrap_or_else(|| Local::now().naive_local());
    let tap = rt
        .sessions
        .tap_widget(&id, req.n, now.date())
        .await
        .map_err(internal)?
        .ok_or_else(not_found)?;
    let mut said = BTreeMap::from([("ok", json!(true))]);
    if let Tap::Say(text) = tap {
        said.insert("say", json!(text));
        said.insert("session_id", json!(record(&rt, &id).await?.session_id));
    }
    if let Some(show) = req.show {
        said.insert("shown", shown(&rt, &id, show).await?);
    }
    Ok(Json(json!(said)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use modesty_core::{ChatMessage, ModestyConfig};
    use serde_json::{json, Value};

    use super::*;

    const WATER: &str = r#"Here you go.

```widget
{"name": "Water", "size": "small", "values": {"done": 0}, "resets": "day",
 "body": [{"part": "text", "text": "{done} of 8", "size": "big"},
          {"part": "button", "text": "Add one", "do": {"add": "done"}},
          {"part": "button", "text": "Ask", "do": {"say": "How much did I drink?"}}]}
```"#;

    #[tokio::test]
    async fn a_phone_reads_shows_and_taps_a_widget() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let config = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(config, vault).unwrap();
        let chat = rt.create_session().await;
        let message = ChatMessage {
            role: "assistant".into(),
            content: WATER.into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        rt.sessions.append_message(&chat, &message).await.unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::build_router(rt.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = crate::build_http_client(
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(30)),
            false,
        );
        let post = |path: String, body: Value| {
            let request = client.post(format!("{base}{path}")).json(&body);
            async move {
                let answer = request.send().await.unwrap();
                (answer.status().as_u16(), answer.text().await.unwrap())
            }
        };
        let read = |text: String| serde_json::from_str::<Value>(&text).unwrap();

        let broken = format!("{WATER}\n\n```widget\n{{}}\n```");
        let (status, said) = post("/api/widgets/read".into(), json!({ "content": broken })).await;
        assert_eq!(status, 200, "{said}");
        let said = read(said);
        assert_eq!(said["widgets"][0]["name"], "Water");
        assert_eq!(said["widgets"][1]["ok"], false);
        assert_eq!(said["widgets"][1]["problem"], "There is nothing on it.");
        let id = said["widgets"][0]["id"].as_str().unwrap().to_string();

        let show = format!("/api/widgets/{id}/show");
        let now = "2026-12-28T20:15:00";
        let ask = json!({ "scale": 1, "now": now, "on_phone": true });
        let first = read(post(show.clone(), ask).await.1);
        assert_eq!(first["words"], "0 of 8");
        assert_eq!(first["spots"][0]["kind"], "key");
        assert_eq!(first["spots"][1]["opens"], true);
        let picture = base64::engine::general_purpose::STANDARD
            .decode(first["picture"].as_str().unwrap())
            .unwrap();
        assert!(picture.starts_with(b"\x89PNG"));
        // The mouse comes with Modesty, after the widgets that were made.
        let list = client.get(format!("{base}/api/widgets")).send().await;
        let list = read(list.unwrap().text().await.unwrap());
        let ids: Vec<&str> = (0..4)
            .map(|i| list["widgets"][i]["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [id.as_str(), "mouse", "mouse-wide", "mouse-big"]);
        let ask = json!({ "scale": 1, "now": now, "on_phone": true });
        let mouse = read(post("/api/widgets/mouse-wide/show".into(), ask).await.1);
        assert_eq!(
            (&mouse["words"], &mouse["size"]),
            (&json!("All quiet"), &json!("medium"))
        );
        assert_eq!(
            (&mouse["session_id"], &mouse["looking"]),
            (&Value::Null, &json!(false))
        );
        assert!(mouse["picture"].is_string());
        // Only a phone that can show what is behind him gets him without his paper.
        let mut ask = json!({ "scale": 1, "now": now, "on_phone": true });
        let card = read(post("/api/widgets/mouse/show".into(), ask.clone()).await.1);
        assert!(card["paper"].as_str().unwrap().starts_with('#'));
        ask["see_through"] = json!(true);
        let alone = read(post("/api/widgets/mouse/show".into(), ask).await.1);
        assert_eq!(alone["paper"], "clear");
        assert_ne!(alone["tag"], card["tag"]);
        // The large one needs more of the wallpaper: a phone says so by itself.
        let mut ask = json!({ "scale": 1, "now": now, "on_phone": true, "see_through": true });
        let big = read(
            post("/api/widgets/mouse-big/show".into(), ask.clone())
                .await
                .1,
        );
        assert_eq!(big["size"], "large");
        assert!(big["paper"].as_str().unwrap().starts_with('#'));
        ask["see_through_big"] = json!(true);
        let big = read(post("/api/widgets/mouse-big/show".into(), ask).await.1);
        assert_eq!(big["paper"], "clear");
        // The phone does not get a picture twice.
        let ask = json!({ "scale": 1, "now": now, "have": first["tag"] });
        assert_eq!(
            read(post(show.clone(), ask.clone()).await.1)["picture"],
            Value::Null
        );

        let tap = format!("/api/widgets/{id}/tap");
        let (status, _) = post(tap.clone(), json!({ "n": 0, "now": now })).await;
        assert_eq!(status, 200);
        let second = read(post(show.clone(), ask).await.1);
        assert_eq!(second["words"], "1 of 8");
        assert!(second["picture"].is_string());
        let said = read(post(tap.clone(), json!({ "n": 1, "now": now })).await.1);
        assert_eq!(said["say"], "How much did I drink?");
        assert_eq!(said["session_id"], chat.as_str());
        // One trip: the tap brings back how the widget looks now.
        let ask = json!({ "n": 0, "now": now, "show": { "scale": 1, "now": now } });
        let said = read(post(tap.clone(), ask).await.1);
        assert_eq!(said["shown"]["words"], "2 of 8");
        assert!(said["shown"]["picture"].is_string());
        assert_eq!(post(tap, json!({ "n": 7 })).await.0, 404);
        assert_eq!(
            post("/api/widgets/ast_none/show".into(), json!({})).await.0,
            404
        );

        // To every other surface it is a picture.
        let get = |path: String| {
            let request = client.get(format!("{base}{path}"));
            async move { request.send().await.unwrap() }
        };
        let list: Value = get("/api/widgets".into()).await.json().await.unwrap();
        assert_eq!(list["widgets"][0]["id"], id.as_str());
        let pieces: Value = get("/api/assets?group=picture".into())
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(pieces["assets"][0]["title"], "Water");
        assert_eq!(pieces["assets"][0]["pinned"], true);
        let served = get(format!("/api/assets/{id}/content")).await;
        assert_eq!(served.headers()["content-type"], "image/png");
        assert!(served.bytes().await.unwrap().starts_with(b"\x89PNG"));

        let glance: Value = get("/api/widgets/glance".into())
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(glance["working"], json!([]));
        assert_eq!(glance["waiting"], json!([]));
        server.abort();
    }
}
