//! "Connect OpenRouter": browser sign-in that gives Modesty a key on the user's own OpenRouter
//! account (OAuth PKCE, <https://openrouter.ai/docs/guides/overview/auth/oauth>).
//!
//! The key goes straight into `vault.enc` as `secret://routers/openrouter`, the same place a
//! pasted key goes. It is never sent to the page, logged or put in an error message.
//!
//! OpenRouter sends the browser back to this gateway only when that browser runs on this
//! computer. Phones and remote desktops can't reach a loopback address, so they get a code to
//! paste instead.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{Path, Query, State},
    http::{header, Extensions, HeaderMap, StatusCode},
    response::Html,
    Json,
};
use modesty_core::ModestyRuntime;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::is_loopback_host;
use crate::client_conn::ClientConn;
use crate::oauth::{
    oauth_http_client, pkce_s256_challenge, random_base64url, render_callback_html,
};

const AUTHORIZE_URL: &str = "https://openrouter.ai/auth";
const EXCHANGE_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
pub(crate) const CALLBACK_PATH: &str = "/api/routers/openrouter/callback";
/// OpenRouter's own codes expire after 10 minutes.
const SIGN_IN_TTL: Duration = Duration::from_secs(600);
const MAX_SIGN_INS: usize = 32;
const MAX_KEY_LEN: usize = 512;

enum Progress {
    /// Waiting for the user. Holds the PKCE verifier and where to exchange the code.
    Pending {
        verifier: String,
        exchange_url: String,
    },
    /// A code arrived and is being exchanged, so a second one is refused.
    Exchanging,
    Connected,
    Failed(String),
}

struct SignIn {
    started: Instant,
    progress: Progress,
}

fn sign_ins() -> std::sync::MutexGuard<'static, HashMap<String, SignIn>> {
    static STORE: OnceLock<Mutex<HashMap<String, SignIn>>> = OnceLock::new();
    let mut map = STORE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.retain(|_, s| s.started.elapsed() < SIGN_IN_TTL);
    map
}

fn begin(exchange_url: &str) -> (String, String) {
    let state = random_base64url(24);
    let verifier = random_base64url(32);
    let challenge = pkce_s256_challenge(&verifier);
    let mut map = sign_ins();
    if map.len() >= MAX_SIGN_INS {
        let oldest = map
            .iter()
            .min_by_key(|(_, s)| s.started)
            .map(|(k, _)| k.clone());
        if let Some(oldest) = oldest {
            map.remove(&oldest);
        }
    }
    map.insert(
        state.clone(),
        SignIn {
            started: Instant::now(),
            progress: Progress::Pending {
                verifier,
                exchange_url: exchange_url.to_string(),
            },
        },
    );
    (state, challenge)
}

/// Where OpenRouter can send the browser back to, when that browser is on this computer.
///
/// Only a loopback address is ever used, so a forged `Host` can't send a code elsewhere. The
/// phone relay calls the gateway in-process with `Host: 127.0.0.1`, hence the connection check.
fn local_callback_url(headers: &HeaderMap, conn: Option<&ClientConn>) -> Option<String> {
    if !conn.is_some_and(|c| c.peer_ip().is_loopback()) {
        return None;
    }
    let host = headers.get(header::HOST)?.to_str().ok()?.trim();
    if !is_loopback_host(host) {
        return None;
    }
    let url = url::Url::parse(&format!("http://{host}{CALLBACK_PATH}")).ok()?;
    let clean = url.host_str().is_some_and(is_loopback_host)
        && url.path() == CALLBACK_PATH
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    clean.then(|| url.to_string())
}

fn authorize_url(state: &str, challenge: &str, callback: Option<&str>) -> String {
    let mut url = url::Url::parse(AUTHORIZE_URL).expect("constant URL");
    {
        let mut q = url.query_pairs_mut();
        if let Some(callback) = callback {
            q.append_pair("callback_url", callback);
        }
        q.append_pair("code_challenge", challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("key_label", "Modesty");
        q.append_pair("state", state);
    }
    url.to_string()
}

/// `POST /api/routers/openrouter/connect`: start a sign-in and return the page to open.
pub async fn api_openrouter_connect(headers: HeaderMap, extensions: Extensions) -> Json<Value> {
    let callback = local_callback_url(&headers, ClientConn::of(&extensions));
    let (state, challenge) = begin(EXCHANGE_URL);
    Json(json!({
        "ok": true,
        "state": state,
        "authorize_url": authorize_url(&state, &challenge, callback.as_deref()),
        // "browser": finishes by itself. "code": the user pastes the code OpenRouter shows.
        "mode": if callback.is_some() { "browser" } else { "code" },
    }))
}

/// `GET /api/routers/openrouter/connect/{state}`: how a sign-in is going.
pub async fn api_openrouter_connect_status(Path(state): Path<String>) -> Json<Value> {
    Json(match sign_ins().get(&state).map(|s| &s.progress) {
        Some(Progress::Pending { .. } | Progress::Exchanging) => json!({"status": "pending"}),
        Some(Progress::Connected) => json!({"status": "connected"}),
        Some(Progress::Failed(error)) => json!({"status": "error", "error": error}),
        None => json!({"status": "expired"}),
    })
}

#[derive(Deserialize)]
pub struct FinishReq {
    state: String,
    code: String,
}

/// `POST /api/routers/openrouter/finish`: complete a sign-in with a pasted code.
pub async fn api_openrouter_finish(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<FinishReq>,
) -> (StatusCode, Json<Value>) {
    match finish(&rt, req.state.trim(), req.code.trim()).await {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": error})),
        ),
    }
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
}

/// `GET /api/routers/openrouter/callback`: OpenRouter sends the browser here. Open without a
/// gateway token, because only the unguessable `state` from a started sign-in is accepted.
pub async fn api_openrouter_callback(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<CallbackQuery>,
) -> (StatusCode, Html<String>) {
    let (state, code) = (q.state.trim(), q.code.trim());
    if state.is_empty() || code.is_empty() {
        // OpenRouter leaves `state` out when the user says no.
        return (
            StatusCode::BAD_REQUEST,
            render_callback_html(
                false,
                "OpenRouter was not connected",
                "The sign-in was canceled or is incomplete. Nothing was changed. You can start again from Modesty.",
            ),
        );
    }
    match finish(&rt, state, code).await {
        Ok(()) => (
            StatusCode::OK,
            render_callback_html(
                true,
                "OpenRouter is connected",
                "Your key is stored encrypted on the computer that runs Modesty.",
            ),
        ),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            render_callback_html(false, "OpenRouter was not connected", &error),
        ),
    }
}

/// Exchange `code` for a key and store it. The error is a plain sentence for the user.
async fn finish(rt: &Arc<ModestyRuntime>, state: &str, code: &str) -> Result<(), String> {
    const EXPIRED: &str = "This sign-in has expired or was already used. Start again from Modesty.";
    if code.is_empty() {
        return Err("Paste the code that OpenRouter shows.".to_string());
    }
    let (verifier, exchange_url) = {
        let mut map = sign_ins();
        let sign_in = map.get_mut(state).ok_or(EXPIRED)?;
        match std::mem::replace(&mut sign_in.progress, Progress::Exchanging) {
            Progress::Pending {
                verifier,
                exchange_url,
            } => (verifier, exchange_url),
            other => {
                sign_in.progress = other;
                return Err(EXPIRED.to_string());
            }
        }
    };
    let result = async {
        let key = exchange(&exchange_url, code, &verifier).await?;
        store_key(rt, &key).await
    }
    .await;
    if let Some(sign_in) = sign_ins().get_mut(state) {
        sign_in.progress = match &result {
            Ok(()) => Progress::Connected,
            Err(error) => Progress::Failed(error.clone()),
        };
    }
    result
}

async fn exchange(url: &str, code: &str, verifier: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Reply {
        key: String,
    }
    let response = oauth_http_client()
        .post(url)
        .json(&json!({
            "code": code,
            "code_verifier": verifier,
            "code_challenge_method": "S256",
        }))
        .send()
        .await
        .map_err(|_| {
            "OpenRouter could not be reached. Check the internet connection and try again."
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!(
            "OpenRouter did not accept the sign-in (error {}). Start again from Modesty.",
            status.as_u16()
        ));
    }
    // Neither error may quote the reply: it can hold the key.
    const UNREADABLE: &str = "OpenRouter sent an answer that Modesty could not read. Try again.";
    let reply: Reply = response.json().await.map_err(|_| UNREADABLE)?;
    let key = reply.key.trim();
    let usable =
        !key.is_empty() && key.len() <= MAX_KEY_LEN && key.bytes().all(|b| b.is_ascii_graphic());
    usable
        .then(|| key.to_string())
        .ok_or(UNREADABLE.to_string())
}

async fn store_key(rt: &Arc<ModestyRuntime>, key: &str) -> Result<(), String> {
    if let Err(error) = rt.vault.write().await.set("routers", "openrouter", key) {
        tracing::warn!("storing the OpenRouter key failed: {error}");
        return Err("The key could not be stored in the vault. Try again.".to_string());
    }
    // Hides the key from logs and replies, and makes the client use it from the next message on.
    rt.sync_redactor().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::post;
    use modesty_core::ModestyConfig;

    const KEY: &str = "sk-or-v1-test-only-not-a-real-key";

    struct Gateway {
        base: String,
        rt: Arc<ModestyRuntime>,
        dir: std::path::PathBuf,
        client: reqwest::Client,
    }

    impl Drop for Gateway {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn serve(app: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<ClientConn>(),
            )
            .await;
        });
        format!("http://{addr}")
    }

    async fn gateway() -> Gateway {
        let dir = std::env::temp_dir().join(format!("modesty-orc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        Gateway {
            base: serve(crate::build_router(rt.clone())).await,
            rt,
            dir,
            client: crate::build_http_client(None, None, true),
        }
    }

    /// A stand-in for OpenRouter that checks the PKCE proof the way the real one does.
    async fn fake_openrouter(challenge: String, status: u16, reply: Value) -> String {
        let app = axum::Router::new().route(
            "/keys",
            post(move |Json(body): Json<Value>| async move {
                let proof = pkce_s256_challenge(body["code_verifier"].as_str().unwrap_or(""));
                if body["code"] != "good-code"
                    || body["code_challenge_method"] != "S256"
                    || proof != challenge
                {
                    return (StatusCode::FORBIDDEN, Json(json!({"error": "bad proof"})));
                }
                (StatusCode::from_u16(status).unwrap(), Json(reply))
            }),
        );
        format!("{}/keys", serve(app).await)
    }

    /// Start a sign-in that will be exchanged at a stand-in instead of the real OpenRouter.
    async fn begin_with_fake(status: u16, reply: Value) -> String {
        let (state, challenge) = begin("unset");
        let url = fake_openrouter(challenge, status, reply).await;
        match &mut sign_ins().get_mut(&state).unwrap().progress {
            Progress::Pending { exchange_url, .. } => *exchange_url = url,
            _ => unreachable!(),
        }
        state
    }

    impl Gateway {
        async fn status(&self, state: &str) -> Value {
            let url = format!("{}/api/routers/openrouter/connect/{state}", self.base);
            self.client
                .get(url)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap()
        }

        async fn callback(&self, query: &str) -> (StatusCode, String) {
            let url = format!("{}{CALLBACK_PATH}?{query}", self.base);
            let r = self.client.get(url).send().await.unwrap();
            (r.status(), r.text().await.unwrap())
        }

        async fn stored_key(&self) -> Option<String> {
            let vault = self.rt.vault.read().await;
            vault
                .get_unscoped("routers", "openrouter")
                .map(ToString::to_string)
        }
    }

    #[tokio::test]
    async fn sign_in_on_this_computer_stores_a_key_that_works_at_once() {
        let gw = gateway().await;
        let model = "openrouter/openrouter/free";
        assert!(gw.rt.basalt.validate_model_route(model).is_err());
        let state = begin_with_fake(200, json!({"key": KEY, "user_id": "u"})).await;
        assert_eq!(gw.status(&state).await["status"], "pending");

        let (status, page) = gw.callback(&format!("code=good-code&state={state}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("OpenRouter is connected"));
        assert!(!page.contains(KEY));
        assert_eq!(gw.status(&state).await, json!({"status": "connected"}));
        assert_eq!(gw.stored_key().await.as_deref(), Some(KEY));
        assert!(gw.rt.basalt.validate_model_route(model).is_ok());
        assert!(!gw.rt.scrub(&format!("oops {KEY}")).contains(KEY));

        // The same link can't be used twice.
        let (again, _) = gw.callback(&format!("code=good-code&state={state}")).await;
        assert_eq!(again, StatusCode::BAD_REQUEST);
        assert_eq!(gw.status(&state).await["status"], "connected");
    }

    #[tokio::test]
    async fn a_pasted_code_works_too() {
        let gw = gateway().await;
        let state = begin_with_fake(200, json!({"key": KEY})).await;
        let url = format!("{}/api/routers/openrouter/finish", gw.base);
        let r = gw
            .client
            .post(&url)
            .json(&json!({"state": state, "code": " good-code\n"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(!r.text().await.unwrap().contains(KEY));
        assert_eq!(gw.stored_key().await.as_deref(), Some(KEY));
    }

    #[tokio::test]
    async fn failures_keep_the_old_key_and_never_show_the_reply() {
        let gw = gateway().await;
        gw.rt
            .vault
            .write()
            .await
            .set("routers", "openrouter", "old-key")
            .unwrap();
        for (status, reply) in [
            (400, json!({"error": {"message": KEY}})),
            (500, json!({})),
            (307, json!({"key": KEY})),
            (200, json!({"unexpected": KEY})),
            (200, json!({"key": ""})),
            (200, json!({"key": format!("{KEY} with spaces")})),
            (200, json!({"key": "k".repeat(MAX_KEY_LEN + 1)})),
        ] {
            let state = begin_with_fake(status, reply).await;
            let (code, page) = gw.callback(&format!("code=good-code&state={state}")).await;
            assert_eq!(code, StatusCode::BAD_REQUEST);
            let seen = gw.status(&state).await;
            assert_eq!(seen["status"], "error");
            assert!(!page.contains(KEY) && !seen.to_string().contains(KEY));
            assert_eq!(gw.stored_key().await.as_deref(), Some("old-key"));
        }
    }

    #[tokio::test]
    async fn unknown_and_canceled_sign_ins_change_nothing() {
        let gw = gateway().await;
        for query in [
            "",
            "code=good-code",
            "state=abc",
            "code=x&state=not-started",
            "error=access_denied",
        ] {
            let (status, _) = gw.callback(query).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        }
        assert_eq!(gw.stored_key().await, None);
        assert_eq!(gw.status("not-started").await["status"], "expired");
    }

    #[tokio::test]
    async fn only_a_browser_on_this_computer_is_sent_back_here() {
        let gw = gateway().await;
        let url = format!("{}/api/routers/openrouter/connect", gw.base);
        let start = |host: Option<&str>| {
            let mut req = gw.client.post(&url);
            if let Some(host) = host {
                req = req.header("Host", host);
            }
            async move { req.send().await.unwrap().json::<Value>().await.unwrap() }
        };
        let query = |reply: &Value| -> HashMap<String, String> {
            let url = url::Url::parse(reply["authorize_url"].as_str().unwrap()).unwrap();
            assert_eq!(url.host_str(), Some("openrouter.ai"));
            url.query_pairs().into_owned().collect()
        };

        let local = start(None).await;
        assert_eq!(local["mode"], "browser");
        let q = query(&local);
        assert_eq!(q["callback_url"], format!("{}{CALLBACK_PATH}", gw.base));
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["state"], local["state"].as_str().unwrap());

        for host in ["100.64.0.9:8790", "box.example.ts.net"] {
            let remote = start(Some(host)).await;
            assert_eq!(remote["mode"], "code", "{host}");
            assert!(!query(&remote).contains_key("callback_url"), "{host}");
        }
    }

    #[test]
    fn a_strange_host_header_never_becomes_a_callback() {
        let conn = ClientConn::from_account("127.0.0.1:5000", None);
        let url = |host: &str, conn: Option<&ClientConn>| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            local_callback_url(&headers, conn)
        };
        for good in ["127.0.0.1:8790", "localhost:8790", "[::1]:8790"] {
            assert_eq!(
                url(good, Some(&conn)),
                Some(format!("http://{good}{CALLBACK_PATH}"))
            );
        }
        for bad in [
            "evil.example",
            "127.0.0.1:80@evil.example",
            "127.0.0.1:8790/x?",
            "127.0.0.1:1#",
            "localhost.evil.example",
            "192.168.1.5:8790",
            "",
        ] {
            assert_eq!(url(bad, Some(&conn)), None, "{bad}");
        }
        assert_eq!(
            url("127.0.0.1", None),
            None,
            "the phone relay has no connection"
        );
        let lan = ClientConn::from_account("192.168.1.5:5000", None);
        assert_eq!(url("127.0.0.1:8790", Some(&lan)), None);
    }

    #[test]
    fn old_and_excess_sign_ins_are_dropped() {
        let (state, _) = begin("unset");
        if let Some(old) = Instant::now().checked_sub(SIGN_IN_TTL) {
            sign_ins().get_mut(&state).unwrap().started = old;
            assert!(!sign_ins().contains_key(&state));
        }
    }
}
