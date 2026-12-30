//! One Main chat for several computers.
//!
//! With `[main_home]` in the config, this gateway shows the Main chat of another Modesty as its
//! own: what belongs to that chat is passed on to its home, and the answers come back as they are.
//! The apps on this computer need to know nothing about it. All other chats stay here.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{Request, State},
    http::{header, request::Parts, HeaderMap, HeaderName, Method, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use modesty_core::{MainHomeConfig, ModestyRuntime};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tracing::warn;

use crate::CHAT_BODY_LIMIT;

/// Set on every request to a home, so that two gateways that name each other do not pass a request
/// back and forth.
const PASSED_ON: HeaderName = HeaderName::from_static("x-modesty-passed-on");
/// How long an answer about Main holds. The apps ask for the chat list and the status together.
const FRESH: Duration = Duration::from_millis(1500);
/// How long a home that did not answer is left alone.
const RETRY_AFTER: Duration = Duration::from_secs(8);
const LOOK_TIMEOUT: Duration = Duration::from_secs(2);
/// Longer than the pause between two signs of life in a stream (15 s).
const SILENCE_TIMEOUT: Duration = Duration::from_secs(60);

const REQUEST_HEADERS: [HeaderName; 5] = [
    header::ACCEPT,
    header::CONTENT_TYPE,
    header::IF_NONE_MATCH,
    header::RANGE,
    HeaderName::from_static("last-event-id"),
];
const RESPONSE_HEADERS: [HeaderName; 9] = [
    header::ACCEPT_RANGES,
    header::CACHE_CONTROL,
    header::CONTENT_DISPOSITION,
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::CONTENT_SECURITY_POLICY,
    header::CONTENT_TYPE,
    header::ETAG,
    HeaderName::from_static("x-accel-buffering"),
];

/// The Modesty where Main lives.
pub struct MainHome {
    name: String,
    url: String,
    token: Option<String>,
    this_computer: Option<String>,
    client: reqwest::Client,
    /// Keeps the id over a restart. Without it, a message to Main that arrives while the home does
    /// not answer would start a chat of its own here.
    id_file: PathBuf,
    seen: Mutex<Seen>,
}

/// What the home last said about Main.
#[derive(Clone, Default)]
struct Seen {
    id: Option<String>,
    summary: Option<Value>,
    running: bool,
    answered: bool,
    asked_at: Option<Instant>,
}

impl MainHome {
    /// `None`, with a warning, when the settings cannot be used. Main then stays on this computer.
    pub(crate) fn from_config(config: &MainHomeConfig, data_dir: PathBuf) -> Option<Arc<Self>> {
        let url = config.url.trim().trim_end_matches('/').to_string();
        if !is_safe_for_token(&url) {
            warn!("[main_home] url must start with https:// or point to this computer; Main stays here");
            return None;
        }
        let token = config.load_token();
        if token.is_none() {
            warn!("[main_home] has no token to show; its home may refuse to answer");
        }
        let client = reqwest::Client::builder()
            .connect_timeout(LOOK_TIMEOUT)
            .read_timeout(SILENCE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| warn!("[main_home] cannot be used: {e}"))
            .ok()?;
        let id_file = data_dir.join("main_home_id");
        let id = std::fs::read_to_string(&id_file)
            .ok()
            .map(|id| id.trim().to_string())
            .filter(|id| uuid::Uuid::parse_str(id).is_ok());
        Some(Arc::new(Self {
            name: config.name.trim().to_string(),
            url,
            token,
            this_computer: config.this_computer.clone(),
            client,
            id_file,
            seen: Mutex::new(Seen {
                id,
                ..Seen::default()
            }),
        }))
    }

    fn request(&self, method: Method, path_and_query: &str) -> reqwest::RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}{path_and_query}", self.url))
            .header(PASSED_ON, "1");
        match &self.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    async fn json(&self, method: Method, path_and_query: &str) -> reqwest::Result<Value> {
        self.request(method, path_and_query)
            .timeout(LOOK_TIMEOUT)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }

    /// Ask the home for Main. It makes the chat when there is none yet.
    async fn ask(&self, seen: &mut Seen) -> Option<Value> {
        let answer = self.json(Method::POST, "/api/sessions/main").await;
        seen.asked_at = Some(Instant::now());
        let id = answer
            .as_ref()
            .ok()
            .and_then(|main| main.get("id")?.as_str().map(str::to_string));
        let (Ok(main), Some(id)) = (&answer, id) else {
            if seen.answered || seen.id.is_none() {
                let why = answer
                    .err()
                    .map_or("no chat id".to_string(), |e| e.without_url().to_string());
                warn!("Main's home does not answer: {why}");
            }
            (seen.answered, seen.running) = (false, false);
            return None;
        };
        if seen.id.as_deref() != Some(id.as_str()) {
            if let Err(e) = tokio::fs::write(&self.id_file, &id).await {
                warn!("could not note the id of Main: {e}");
            }
        }
        *seen = Seen {
            id: Some(id),
            summary: main.get("session").filter(|s| s.is_object()).cloned(),
            running: main["running"] == true,
            answered: true,
            asked_at: seen.asked_at,
        };
        answer.ok()
    }

    async fn look(&self) -> Seen {
        let mut seen = self.seen.lock().await;
        let holds = if seen.answered { FRESH } else { RETRY_AFTER };
        if seen.asked_at.is_none_or(|at| at.elapsed() >= holds) {
            self.ask(&mut seen).await;
        }
        seen.clone()
    }

    async fn main_id(&self) -> Option<String> {
        let known = self.seen.lock().await.id.clone();
        match known {
            Some(id) => Some(id),
            None => self.look().await.id,
        }
    }

    async fn open(&self) -> Response {
        let main = self.ask(&mut *self.seen.lock().await).await;
        match main {
            Some(main) => Json(main).into_response(),
            None => self.no_answer(),
        }
    }

    fn no_answer(&self) -> Response {
        let error = format!(
            "Main lives on {name}, and {name} does not answer right now.",
            name = self.name
        );
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response()
    }

    /// Main as an entry of the chat list. The last one known while the home does not answer.
    pub(crate) async fn summary(&self) -> Option<Value> {
        let mut main = self.look().await.summary?;
        main["main"] = json!(true);
        Some(main)
    }

    /// Main as a search result, when what the user looks for is in it.
    pub(crate) async fn found(&self, query: &str) -> Option<Value> {
        if !self.look().await.answered {
            return None;
        }
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("q", query)
            .finish();
        let found = self
            .json(Method::GET, &format!("/api/sessions?{query}"))
            .await
            .ok()?;
        found
            .as_array()?
            .iter()
            .find(|s| s["main"] == true)
            .cloned()
    }

    /// The id of Main while it works on something.
    pub(crate) async fn running(&self) -> Option<String> {
        let seen = self.look().await;
        seen.id.filter(|_| seen.running)
    }

    /// The background commands of Main.
    pub(crate) async fn tasks(&self) -> Vec<Value> {
        let seen = self.look().await;
        let (true, Some(id)) = (seen.answered, seen.id) else {
            return Vec::new();
        };
        let mut all = self
            .json(Method::GET, "/api/tasks")
            .await
            .unwrap_or_default();
        let mut tasks = match all["tasks"].take() {
            Value::Array(tasks) => tasks,
            _ => Vec::new(),
        };
        tasks.retain(|task| task["owner_session"] == id.as_str());
        tasks
    }

    /// Pass a request on, and the answer back while it comes in.
    async fn pass_on(&self, request: &Parts, body: Bytes) -> Response {
        let mut headers = HeaderMap::new();
        copy_headers(&REQUEST_HEADERS, &request.headers, &mut headers);
        let sent = self
            .request(request.method.clone(), &path_without_token(&request.uri))
            .headers(headers)
            .body(body)
            .send()
            .await;
        let answer = match sent {
            Ok(answer) => answer,
            Err(e) => {
                warn!("Main's home does not answer: {}", e.without_url());
                return self.no_answer();
            }
        };
        let status = answer.status();
        // This computer's apps would take that as their own login running out.
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            warn!("Main's home refused a request ({status}); check the token in [main_home]");
            return self.no_answer();
        }
        let mut headers = HeaderMap::new();
        copy_headers(&RESPONSE_HEADERS, answer.headers(), &mut headers);
        (status, headers, Body::from_stream(answer.bytes_stream())).into_response()
    }

    /// A chat request as the home gets it. Its model and settings are its own, the same from every
    /// computer.
    fn chat_request(&self, body: Bytes) -> Bytes {
        let Ok(Value::Object(mut request)) = serde_json::from_slice(&body) else {
            return body;
        };
        for own in ["model", "thinking_level", "scope"] {
            request.remove(own);
        }
        if let Some(place) = &self.this_computer {
            request.insert("written_from".to_string(), json!(place));
        }
        Value::Object(request).to_string().into()
    }
}

/// A token goes only to this computer (an SSH tunnel) or over https.
fn is_safe_for_token(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Domain(name))) => name == "localhost",
        ("http", Some(url::Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(url::Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    }
}

fn copy_headers(names: &[HeaderName], from: &HeaderMap, to: &mut HeaderMap) {
    for name in names {
        if let Some(value) = from.get(name) {
            to.insert(name.clone(), value.clone());
        }
    }
}

/// Media addresses carry the token of this gateway. It is not the home's business.
fn path_without_token(uri: &Uri) -> String {
    let query: Vec<&str> = uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("token="))
        .collect();
    match query.is_empty() {
        true => uri.path().to_string(),
        false => format!("{}?{}", uri.path(), query.join("&")),
    }
}

fn names_chat(uri: &Uri, id: &str) -> bool {
    // A picture's link has the id with its dashes escaped.
    let is_id = |part: &str| percent_encoding::percent_decode_str(part).eq(id.bytes());
    uri.path().split('/').any(is_id)
        || uri
            .query()
            .unwrap_or_default()
            .split('&')
            .any(|pair| pair.split_once('=').is_some_and(|(_, value)| value == id))
}

fn is_for_chat(body: &Bytes, id: &str) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|body| body["session_id"] == id)
}

fn is_small_json(headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
    text(header::CONTENT_TYPE).is_some_and(|kind| kind.starts_with("application/json"))
        && text(header::CONTENT_LENGTH)
            .and_then(|length| length.parse::<usize>().ok())
            .is_some_and(|length| length <= CHAT_BODY_LIMIT)
}

/// Whether a request is about a thing that has an id or a path of its own and does not say from
/// which chat it is. Those are looked for here first and then at Main's home.
fn may_be_a_thing_of_main(path: &str) -> bool {
    path == "/api/file"
        || !matches!(
            path,
            "/api/subagents/spawn" | "/api/widgets/read" | "/api/widgets/glance"
        ) && [
            "/api/approvals/",
            "/api/ask/",
            "/api/assets/",
            "/api/raw/",
            "/api/subagents/",
            "/api/tasks/",
            "/api/widgets/",
        ]
        .iter()
        .any(|start| path.starts_with(start))
}

/// An approval that does not wait here. Its route answers with a stream, also for an unknown id.
fn is_unknown_approval(rt: &ModestyRuntime, path: &str) -> bool {
    path.strip_prefix("/api/approvals/")
        .and_then(|rest| rest.split('/').next())
        .is_some_and(|id| !rt.effects.list_pending().iter().any(|p| p.id == id))
}

pub(crate) async fn main_home_gate(
    State(home): State<Option<Arc<MainHome>>>,
    State(rt): State<Arc<ModestyRuntime>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let home =
        home.filter(|_| path.starts_with("/api/") && !request.headers().contains_key(PASSED_ON));
    let Some(home) = home else {
        return next.run(request).await;
    };
    if request.method() == Method::POST && path == "/api/sessions/main" {
        return home.open().await;
    }
    let Some(main_id) = home.main_id().await else {
        return next.run(request).await;
    };

    let (parts, body) = request.into_parts();
    let for_main = names_chat(&parts.uri, &main_id);
    if !for_main && !is_small_json(&parts.headers) && !may_be_a_thing_of_main(parts.uri.path()) {
        return next.run(Request::from_parts(parts, body)).await;
    }
    let body = match to_bytes(body, CHAT_BODY_LIMIT).await {
        Ok(body) => body,
        Err(e) => return (StatusCode::PAYLOAD_TOO_LARGE, e.to_string()).into_response(),
    };
    // The copy would be a chat on the other computer, which this one does not show.
    if for_main && parts.method == Method::POST && parts.uri.path().ends_with("/branch") {
        return (
            StatusCode::CONFLICT,
            "Main is on your other computer. Open that one to branch it",
        )
            .into_response();
    }
    if for_main || is_for_chat(&body, &main_id) {
        let body = match parts.uri.path() {
            "/api/chat" | "/api/chat-stream" => home.chat_request(body),
            _ => body,
        };
        return home.pass_on(&parts, body).await;
    }
    if !may_be_a_thing_of_main(parts.uri.path()) || !home.look().await.answered {
        return next.run(Request::from_parts(parts, body.into())).await;
    }
    if is_unknown_approval(&rt, parts.uri.path()) {
        return home.pass_on(&parts, body).await;
    }
    let here = next
        .run(Request::from_parts(parts.clone(), body.clone().into()))
        .await;
    if !matches!(
        here.status(),
        StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ) {
        return here;
    }
    let there = home.pass_on(&parts, body).await;
    if there.status().is_success() || there.status() == StatusCode::NOT_MODIFIED {
        there
    } else {
        here
    }
}
