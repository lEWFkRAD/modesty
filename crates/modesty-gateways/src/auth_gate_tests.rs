//! Who gets past the front door, by `gateway_auth` setting.

use crate::auth::auth_client_key;
use crate::client_conn::{own_uid, ClientConn};
use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use modesty_core::{GatewayAuth, ModestyConfig, ModestyRuntime};
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "front-door-test-token";
const LOOPBACK: &str = "127.0.0.1:8790";
const TAILNET: &str = "onyx-linux.example.ts.net";

struct Gateway {
    app: axum::Router,
    _dir: tempfile::TempDir,
}

fn gateway(mode: GatewayAuth, token: Option<&str>) -> Gateway {
    let dir = tempfile::tempdir().unwrap();
    if let Some(token) = token {
        std::fs::write(dir.path().join("gateway_token"), token).unwrap();
    }
    let cfg = ModestyConfig {
        data_dir: dir.path().to_string_lossy().to_string(),
        gateway_auth: mode,
        ..ModestyConfig::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(dir.path(), None).unwrap();
    Gateway {
        app: crate::build_router(ModestyRuntime::init(cfg, vault).unwrap()),
        _dir: dir,
    }
}

fn this_account() -> Option<ClientConn> {
    Some(ClientConn::from_account("127.0.0.1:50000", own_uid()))
}

fn another_account() -> Option<ClientConn> {
    let uid = own_uid().map(|uid| uid + 1);
    Some(ClientConn::from_account("127.0.0.1:50000", uid))
}

impl Gateway {
    async fn get(
        &self,
        path: &str,
        conn: Option<ClientConn>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let mut req = Request::get(path);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let mut req = req.body(Body::empty()).unwrap();
        if let Some(conn) = conn {
            req.extensions_mut().insert(ConnectInfo(conn));
        }
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn settings(&self, conn: Option<ClientConn>, headers: &[(&str, &str)]) -> StatusCode {
        self.get("/api/settings", conn, headers).await.0
    }
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "only Linux tells accounts apart")]
async fn on_admits_this_accounts_programs_and_nobody_elses() {
    let gw = gateway(GatewayAuth::On, Some(TOKEN));
    let bearer = format!("Bearer {TOKEN}");
    let local = ("host", LOOPBACK);

    assert_eq!(gw.settings(this_account(), &[local]).await, StatusCode::OK);
    assert_eq!(
        gw.settings(another_account(), &[local]).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        gw.settings(another_account(), &[local, ("authorization", &bearer)])
            .await,
        StatusCode::OK
    );
    // Unknown callers are refused, not trusted.
    let unknown = Some(ClientConn::from_account("127.0.0.1:50000", None));
    assert_eq!(
        gw.settings(unknown, &[local]).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(gw.settings(None, &[local]).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "only Linux tells accounts apart")]
async fn on_does_not_mistake_proxies_or_web_pages_for_this_account() {
    let gw = gateway(GatewayAuth::On, Some(TOKEN));
    let local = ("host", LOOPBACK);
    let refused: [&[(&str, &str)]; 7] = [
        &[("host", TAILNET)],
        &[],
        &[local, ("x-forwarded-for", "100.64.0.9")],
        &[local, ("sec-fetch-site", "cross-site")],
        &[local, ("sec-fetch-site", "same-site")],
        &[local, ("origin", "http://127.0.0.1:9999")],
        &[local, ("origin", "null")],
    ];
    for headers in refused {
        assert_eq!(
            gw.settings(this_account(), headers).await,
            StatusCode::UNAUTHORIZED,
            "{headers:?}"
        );
    }
    let own_page: [&[(&str, &str)]; 2] = [
        &[
            local,
            ("sec-fetch-site", "same-origin"),
            ("origin", "http://127.0.0.1:8790"),
        ],
        &[local, ("sec-fetch-site", "none")],
    ];
    for headers in own_page {
        assert_eq!(
            gw.settings(this_account(), headers).await,
            StatusCode::OK,
            "{headers:?}"
        );
    }
}

#[tokio::test]
async fn off_and_warn_refuse_nobody_on_local_hosts() {
    for mode in [GatewayAuth::Off, GatewayAuth::Warn] {
        let gw = gateway(mode, Some(TOKEN));
        for host in [LOOPBACK, TAILNET, "192.168.1.5:8790"] {
            assert_eq!(
                gw.settings(another_account(), &[("host", host)]).await,
                StatusCode::OK,
                "{mode:?} {host}"
            );
        }
    }
}

#[tokio::test]
async fn tokenless_health_checks_see_liveness_only() {
    let gw = gateway(GatewayAuth::On, Some(TOKEN));
    let bearer = format!("Bearer {TOKEN}");
    let host = ("host", TAILNET);

    let (status, probe) = gw.get("/api/health", another_account(), &[host]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(probe["status"].is_string() && probe["version"].is_string());
    assert!(probe.get("active_sessions").is_none() && probe.get("goal").is_none());

    let auth = ("authorization", bearer.as_str());
    let (_, full) = gw
        .get("/api/health", another_account(), &[host, auth])
        .await;
    assert!(full.get("active_sessions").is_some());

    let wrong = ("authorization", "Bearer wrong");
    let (status, _) = gw
        .get("/api/health", another_account(), &[host, wrong])
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "only Linux tells accounts apart")]
async fn sign_in_state_matches_the_gate() {
    let gw = gateway(GatewayAuth::On, Some(TOKEN));
    let check = "/api/auth/check";
    let (_, own) = gw.get(check, this_account(), &[("host", LOOPBACK)]).await;
    assert_eq!(own["auth_required"], false);
    let (_, tailnet) = gw.get(check, another_account(), &[("host", TAILNET)]).await;
    assert_eq!(tailnet["auth_required"], true);
    assert_eq!(tailnet["authenticated"], false);
    assert_eq!(tailnet["public_host"], false);

    // The page that shows the sign-in form stays reachable.
    let (page, _) = gw.get("/", another_account(), &[("host", TAILNET)]).await;
    assert_eq!(page, StatusCode::OK);

    // A sign-in link works there too, and stays on the page it was opened from.
    let mut link = Request::get(format!("/?token={TOKEN}"))
        .header("host", TAILNET)
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    link.extensions_mut()
        .insert(ConnectInfo(another_account().unwrap()));
    let resp = gw.app.clone().oneshot(link).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(resp.headers()["location"], "?");
    let cookie = resp.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.contains(TOKEN) && cookie.contains("Secure"));

    // Without a token file nobody can sign in, and the answer must not claim otherwise.
    let gw = gateway(GatewayAuth::On, None);
    let mut login = Request::post("/api/auth/login")
        .header("host", TAILNET)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"token":""}"#))
        .unwrap();
    login
        .extensions_mut()
        .insert(ConnectInfo(another_account().unwrap()));
    let resp = gw.app.clone().oneshot(login).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn web_pages_cannot_open_the_terminal_or_voice_sockets() {
    let gw = gateway(GatewayAuth::Off, Some(TOKEN));
    let socket = [
        ("host", LOOPBACK),
        ("connection", "upgrade"),
        ("upgrade", "websocket"),
        ("sec-websocket-version", "13"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ];
    let status = |path: String, origin: Option<&'static str>| {
        let mut headers = socket.to_vec();
        headers.extend(origin.map(|o| ("origin", o)));
        let gw = &gw;
        async move { gw.get(&path, this_account(), &headers).await.0 }
    };
    for path in ["/api/tui/ws", "/api/voice/stream"] {
        for origin in ["https://evil.example", "http://127.0.0.1:9999", "null"] {
            assert_eq!(
                status(path.to_string(), Some(origin)).await,
                StatusCode::FORBIDDEN,
                "{path} from {origin}"
            );
        }
        // Past the guard, the in-memory request can't actually upgrade; it just isn't refused.
        for origin in [None, Some("http://127.0.0.1:8790")] {
            assert_ne!(
                status(path.to_string(), origin).await,
                StatusCode::FORBIDDEN,
                "{path} from {origin:?}"
            );
        }
        assert_ne!(
            status(format!("{path}?token={TOKEN}"), Some("modesty://localhost")).await,
            StatusCode::FORBIDDEN
        );
    }
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "only Linux tells accounts apart")]
fn failed_sign_ins_count_against_whoever_made_them() {
    let headers = |pairs: &[(&'static str, &'static str)]| -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| (HeaderName::from_static(k), HeaderValue::from_static(v)))
            .collect()
    };
    let spoofed = headers(&[("cf-connecting-ip", "203.0.113.7")]);
    let chain = headers(&[("x-forwarded-for", "10.0.0.1, 100.64.0.9")]);
    let root = ClientConn::from_account("127.0.0.1:50000", Some(0));
    let tenant = ClientConn::from_account("127.0.0.1:50000", own_uid().map(|u| u.max(1000) + 1));
    let remote = |addr| ClientConn::from_account(addr, None);

    assert_eq!(auth_client_key(&spoofed, Some(&root)), "203.0.113.7");
    assert_eq!(auth_client_key(&chain, Some(&root)), "100.64.0.9");
    assert!(auth_client_key(&spoofed, Some(&tenant)).starts_with("uid:"));
    assert_eq!(
        auth_client_key(&spoofed, Some(&remote("198.51.100.4:1"))),
        "198.51.100.4"
    );
    // One /64 is one customer, however many addresses it uses.
    let a = auth_client_key(&HeaderMap::new(), Some(&remote("[2001:db8:1:2::a]:1")));
    let b = auth_client_key(&HeaderMap::new(), Some(&remote("[2001:db8:1:2:ffff::b]:1")));
    assert_eq!(a, b);
}

/// The real thing: a server started the way `serve_web` starts it, and a real client.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn recognizes_this_account_over_a_real_socket() {
    let gw = gateway(GatewayAuth::On, Some(TOKEN));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = gw
        .app
        .clone()
        .into_make_service_with_connect_info::<ClientConn>();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let client = crate::build_http_client(None, None, true);
    let url = format!("http://{addr}/api/settings");
    let own = client.get(&url).send().await.unwrap();
    assert_eq!(own.status(), 200);
    let proxied = client
        .get(&url)
        .header("Host", TAILNET)
        .send()
        .await
        .unwrap();
    assert_eq!(proxied.status(), 401);
}

/// "Ask first" chosen in the settings form survives the auto-approve switch it is sent with.
#[tokio::test]
async fn settings_form_cannot_undo_its_own_ask_first() {
    let gw = gateway(GatewayAuth::Off, None);
    let post = |path: &'static str, body: Value| {
        let app = gw.app.clone();
        async move {
            let req = Request::post(path)
                .header("host", LOOPBACK)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    let saved = || {
        let cfg = ModestyConfig::load(Some(&gw._dir.path().join("config.toml"))).unwrap();
        let on = |d| d == modesty_effects::EffectDecision::Auto;
        let p = &cfg.policy;
        (
            cfg.auto_approve,
            [on(p.write_file), on(p.exec_command), on(p.plugin_tool)],
        )
    };

    let pill = "/api/policy/auto-approve";
    let on = post(pill, json!({ "enabled": true })).await;
    assert_eq!(on["auto_approve"], true);
    assert_eq!(saved(), (true, [true; 3]));

    let form = json!({
        "auto_approve": true, "write_file": "auto", "exec_command": "confirm", "plugin_tool": "auto",
    });
    let reply = post("/api/settings", form.clone()).await;
    assert_eq!(reply["auto_approve"], false);
    assert_eq!(saved(), (false, [true, false, true]));

    // Flipping the switch in the form still works.
    let reply = post("/api/settings", form).await;
    assert_eq!(reply["auto_approve"], true);
    assert_eq!(saved(), (true, [true; 3]));

    post(pill, json!({ "enabled": false })).await;
    assert_eq!(saved(), (false, [false; 3]));
}
