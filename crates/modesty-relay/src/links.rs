//! Links that let people into a team, and the page they open.
//!
//! The relay keeps the name of the team, so that a messenger can show what the link is, and a
//! note it cannot read: the key stands after the `#` of the link, which browsers never send.
//! The page then talks to the team like any other member, through the mailboxes of this relay.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use modesty_peer::{is_link_id_shape, LINK_TTL_SECS, MAX_LINK_SEALED, MAX_PROJECT_TITLE_CHARS};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::store::{LinkOutcome, StoredLink};
use crate::{error_response, extract_bearer_token, extract_client_ip, RelayState};

/// Most links one person has at a time.
const MAX_LINKS_PER_OWNER: usize = 200;
/// How long the browser may keep the files of the page. Their address changes with the build.
const FILE_CACHE: &str = "public, max-age=31536000, immutable";

const PAGE: &str = include_str!("../web/index.html");

/// The page itself: nothing from anywhere else, and no script that is not a file of ours.
const PAGE_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    font-src 'self'; img-src 'self' blob: data:; media-src blob:; connect-src 'self'; \
    frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
/// The frame a shared page is shown in. It may run its own scripts, in a place without a name:
/// it cannot reach the network, the chat, or anything this page keeps.
const FRAME_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; \
    style-src 'unsafe-inline'; img-src blob: data:; font-src data:; media-src blob: data:; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// Name, type and content of everything the page loads.
const FILES: &[(&str, &str, &[u8])] = &[
    ("app.js", JS, include_bytes!("../web/app.js")),
    ("crypto.js", JS, include_bytes!("../web/crypto.js")),
    ("relay.js", JS, include_bytes!("../web/relay.js")),
    ("log.js", JS, include_bytes!("../web/log.js")),
    ("tags.js", JS, include_bytes!("../web/tags.js")),
    (
        "style.css",
        "text/css; charset=utf-8",
        include_bytes!("../web/style.css"),
    ),
    ("frame.html", HTML, include_bytes!("../web/frame.html")),
    (
        "on-dark.png",
        PNG,
        include_bytes!("../../../desktop/renderer/assets/app-icon-dark-256.png"),
    ),
    (
        "on-light.png",
        PNG,
        include_bytes!("../../../desktop/renderer/assets/app-icon-light-256.png"),
    ),
    // For previews in other chats and for home screens: it brings its own ground.
    ("share.png", PNG, include_bytes!("../web/share.png")),
    (
        "regular.woff2",
        FONT,
        include_bytes!("../../../desktop/renderer/assets/fonts/ChakraPetch-Regular.woff2"),
    ),
    (
        "semibold.woff2",
        FONT,
        include_bytes!("../../../desktop/renderer/assets/fonts/ChakraPetch-SemiBold.woff2"),
    ),
];
const JS: &str = "text/javascript; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";
const PNG: &str = "image/png";
const FONT: &str = "font/woff2";

pub(crate) fn routes() -> Router<Arc<RelayState>> {
    Router::new()
        .route(
            "/v1/links/{id}",
            get(get_link).put(put_link).delete(delete_link),
        )
        .route("/join/{name}", get(get_join_page))
        .route("/join-files/{build}/{file}", get(get_join_file))
}

#[derive(Debug, Deserialize)]
struct PutLinkReq {
    title: String,
    sealed: String,
    ttl_secs: i64,
}

#[derive(Debug, Serialize)]
struct LinkResp {
    ok: bool,
    title: String,
    sealed: String,
}

fn signed_in(state: &RelayState, headers: &HeaderMap) -> Option<String> {
    state
        .authenticate_token(extract_bearer_token(headers)?)
        .map(|(peer_id, _)| peer_id)
}

async fn put_link(
    State(state): State<Arc<RelayState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<PutLinkReq>,
) -> Response {
    let Some(owner) = signed_in(&state, &headers) else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid or expired bearer token");
    };
    if state.config.allowed_peers.is_some() {
        // Guests make up their own keys, so nobody could come in.
        return error_response(
            StatusCode::FORBIDDEN,
            "this relay is only for people on its list",
        );
    }
    let title = req.title.trim();
    if !is_link_id_shape(&id)
        || title.is_empty()
        || title.chars().count() > MAX_PROJECT_TITLE_CHARS
        || title.chars().any(char::is_control)
        || req.sealed.is_empty()
        || req.sealed.len() > MAX_LINK_SEALED
        || !(60..=LINK_TTL_SECS).contains(&req.ttl_secs)
    {
        return error_response(StatusCode::BAD_REQUEST, "bad link");
    }
    let now = chrono::Utc::now().timestamp();
    let link = StoredLink {
        title: title.to_string(),
        sealed: req.sealed,
    };
    let kept = state.store.put_link(
        &id,
        &owner,
        &link,
        now,
        now + req.ttl_secs,
        MAX_LINKS_PER_OWNER,
    );
    match kept {
        Ok(LinkOutcome::Kept) => (StatusCode::OK, Json(json!({"ok": true}))).into_response(),
        Ok(LinkOutcome::Taken) => error_response(StatusCode::CONFLICT, "link id is taken"),
        Ok(LinkOutcome::TooMany) => {
            error_response(StatusCode::INSUFFICIENT_STORAGE, "too many links")
        }
        Err(e) => {
            tracing::error!("relay put_link error: {e:#}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage error")
        }
    }
}

async fn delete_link(
    State(state): State<Arc<RelayState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(owner) = signed_in(&state, &headers) else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid or expired bearer token");
    };
    match state.store.delete_link(&id, &owner) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({"ok": true, "deleted": deleted})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("relay delete_link error: {e:#}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage error")
        }
    }
}

fn read_link(state: &RelayState, id: &str) -> anyhow::Result<Option<StoredLink>> {
    if !is_link_id_shape(id) {
        return Ok(None);
    }
    state.store.get_link(id, chrono::Utc::now().timestamp())
}

async fn get_link(
    State(state): State<Arc<RelayState>>,
    connect_info: ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let client_ip = extract_client_ip(connect_info, &headers, &state.config.trusted_proxies);
    if !state.check_link_rate_limit(&client_ip) {
        return error_response(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
    }
    match read_link(&state, &id) {
        Ok(Some(link)) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(LinkResp {
                ok: true,
                title: link.title,
                sealed: link.sealed,
            }),
        )
            .into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "this link does not work any more"),
        Err(e) => {
            tracing::error!("relay get_link error: {e:#}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage error")
        }
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Changes with the files, so that a browser never mixes old ones with new ones.
fn build_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let mut hash = Sha256::new();
        for (name, _, bytes) in FILES {
            hash.update(name);
            hash.update(bytes);
        }
        let digest = hash.finalize();
        digest[..6].iter().fold(String::new(), |mut out, b| {
            out.push_str(&format!("{b:02x}"));
            out
        })
    })
}

async fn get_join_page(
    State(state): State<Arc<RelayState>>,
    connect_info: ConnectInfo<SocketAddr>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let client_ip = extract_client_ip(connect_info, &headers, &state.config.trusted_proxies);
    if !state.check_link_rate_limit(&client_ip) {
        return error_response(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
    }
    let id = name.rsplit('-').next().unwrap_or_default();
    let title = match read_link(&state, id) {
        Ok(link) => link.map(|l| l.title),
        Err(e) => {
            tracing::error!("relay join page error: {e:#}");
            None
        }
    };
    let heading = title.map_or_else(
        || "Modesty".to_string(),
        |t| format!("Come in to {}", escape(&t)),
    );
    let page = PAGE
        .replace("{{heading}}", &heading)
        .replace("{{build}}", build_name())
        .replace("{{host}}", &escape(&state.config.public_host));
    (
        [
            (header::CONTENT_TYPE, HTML),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, PAGE_CSP),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (HeaderName::from_static("x-robots-tag"), "noindex, nofollow"),
            (
                HeaderName::from_static("permissions-policy"),
                "camera=(), microphone=(), geolocation=()",
            ),
        ],
        page,
    )
        .into_response()
}

async fn get_join_file(Path((_, file)): Path<(String, String)>) -> Response {
    let Some((name, kind, bytes)) = FILES.iter().find(|(name, _, _)| *name == file) else {
        return error_response(StatusCode::NOT_FOUND, "no such file");
    };
    let csp = if *name == "frame.html" {
        FRAME_CSP
    } else {
        "default-src 'none'"
    };
    (
        [
            (header::CONTENT_TYPE, *kind),
            (header::CACHE_CONTROL, FILE_CACHE),
            (header::CONTENT_SECURITY_POLICY, csp),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        *bytes,
    )
        .into_response()
}
