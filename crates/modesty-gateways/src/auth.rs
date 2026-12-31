use crate::client_conn::ClientConn;
use crate::*;
use anyhow::Result;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, Extensions, HeaderMap, HeaderValue, Method, StatusCode},
    response::IntoResponse,
    Json,
};
use modesty_core::{GatewayAuth, ModestyRuntime, StreamEvent};
use modesty_effects::{AuditRecord, EffectOutcome, PendingApproval};
use modesty_rsi::RsiScorecard;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub(crate) const DEFAULT_PUBLIC_HOST: &str = "";
pub(crate) const SESSION_COOKIE_NAME: &str = "modesty_session";

pub(crate) fn public_host_name() -> String {
    std::env::var("MODESTY_PUBLIC_HOST")
        .ok()
        .map(|s| normalize_host(&s).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PUBLIC_HOST.to_string())
}

pub(crate) fn normalize_host(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        // IPv6 literal like [::1]:7777
        if let Some(end) = rest.find(']') {
            return &trimmed[..=end + 1];
        }
        return trimmed;
    }
    // Strip port and trailing DNS root dot (e.g. `modesty.onyxisystems.com.:443`)
    trimmed
        .split(':')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches('.')
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let h = normalize_host(host);
    h.eq_ignore_ascii_case("127.0.0.1")
        || h.eq_ignore_ascii_case("localhost")
        || h == "[::1]"
        || h == "::1"
}

pub(crate) fn is_private_or_tailscale_ip(host: &str) -> bool {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            let oct = v4.octets();
            let is_tailscale_cgnat = oct[0] == 100 && (oct[1] & 0b1100_0000) == 64;
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || is_tailscale_cgnat
        }
        std::net::IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback() || is_ula || is_link_local
        }
    }
}

pub(crate) fn is_allowed_host_header(raw_host: &str) -> bool {
    let normalized = normalize_host(raw_host);
    if normalized.is_empty() {
        return false;
    }
    if is_loopback_host(normalized)
        || normalized.eq_ignore_ascii_case(&public_host_name())
        || is_private_or_tailscale_ip(normalized)
        || normalized.to_ascii_lowercase().ends_with(".ts.net")
    {
        return true;
    }
    if let Ok(extra) = std::env::var("MODESTY_ALLOWED_HOSTS") {
        for entry in extra.split(',') {
            let allowed = normalize_host(entry);
            if !allowed.is_empty() && normalized.eq_ignore_ascii_case(allowed) {
                return true;
            }
        }
    }
    false
}

/// DNS rebinding & Host-header gate: reject arbitrary external domain names
/// pointing at the local gateway with `403 Forbidden`.
pub(crate) async fn host_header_guard(
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if let Some(host_val) = req.headers().get(header::HOST) {
        let Ok(raw_host) = host_val.to_str() else {
            return (StatusCode::FORBIDDEN, "forbidden host header").into_response();
        };
        if !is_allowed_host_header(raw_host) {
            return (StatusCode::FORBIDDEN, "forbidden host header").into_response();
        }
    }
    next.run(req).await
}

fn host_header(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST).and_then(|v| v.to_str().ok())
}

fn require_loopback_auth_env() -> bool {
    std::env::var("MODESTY_REQUIRE_LOOPBACK_AUTH")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

pub(crate) fn is_public_host(headers: &HeaderMap) -> bool {
    let normalized = normalize_host(host_header(headers).unwrap_or(""));
    if normalized.is_empty() {
        return false;
    }
    if normalized.eq_ignore_ascii_case(&public_host_name()) {
        return true;
    }
    // Fail-closed: any non-loopback, non-private/Tailscale host explicitly permitted via
    // MODESTY_ALLOWED_HOSTS must still go through public_host_token_gate.
    !(is_loopback_host(normalized)
        || is_private_or_tailscale_ip(normalized)
        || normalized.to_ascii_lowercase().ends_with(".ts.net"))
}

pub(crate) struct CachedToken {
    modified: Option<std::time::SystemTime>,
    len: u64,
    token: String,
}

pub(crate) fn gateway_token_cache() -> &'static std::sync::Mutex<HashMap<PathBuf, CachedToken>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<PathBuf, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub(crate) fn load_gateway_token(data_dir: &FsPath) -> Option<String> {
    let path = data_dir.join("gateway_token");
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(_) => {
            if let Ok(mut guard) = gateway_token_cache().lock() {
                guard.remove(&path);
            }
            return None;
        }
    };
    let modified = meta.modified().ok();
    let len = meta.len();
    if let Ok(guard) = gateway_token_cache().lock() {
        if let Some(entry) = guard.get(&path) {
            if entry.modified == modified && entry.len == len {
                return Some(entry.token.clone());
            }
        }
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        if let Ok(mut guard) = gateway_token_cache().lock() {
            guard.remove(&path);
        }
        None
    } else {
        if let Ok(mut guard) = gateway_token_cache().lock() {
            if guard.len() > 64 {
                guard.clear();
            }
            guard.insert(
                path,
                CachedToken {
                    modified,
                    len,
                    token: trimmed.clone(),
                },
            );
        }
        Some(trimmed)
    }
}

pub(crate) const AUTH_RATE_WINDOW: Duration = Duration::from_secs(60);
pub(crate) const AUTH_RATE_PER_KEY_MAX: usize = 15;
pub(crate) const AUTH_RATE_GLOBAL_MAX: usize = 200;

#[derive(Default)]
pub(crate) struct AuthRateState {
    per_key: HashMap<String, Vec<std::time::Instant>>,
    global: Vec<std::time::Instant>,
}

pub(crate) fn auth_rate_limiter() -> &'static std::sync::Mutex<AuthRateState> {
    static LIMITER: OnceLock<std::sync::Mutex<AuthRateState>> = OnceLock::new();
    LIMITER.get_or_init(|| std::sync::Mutex::new(AuthRateState::default()))
}

/// Who to count failed sign-ins against.
///
/// Forwarding headers name the real caller only when a proxy wrote them; anyone else could
/// use them to dodge the limit, or to lock another caller out. Local callers are counted by
/// account, so one account's bad guesses can't lock out another's programs.
pub(crate) fn auth_client_key(headers: &HeaderMap, conn: Option<&ClientConn>) -> String {
    let Some(conn) = conn else {
        return "local".to_string();
    };
    if is_proxy(headers, conn) {
        if let Some(caller) = forwarded_client(headers) {
            return caller;
        }
    }
    match conn.owner_uid() {
        Some(uid) => format!("uid:{uid}"),
        None => rate_key_for_ip(conn.peer_ip()),
    }
}

/// Proxies listed in `MODESTY_TRUSTED_PROXIES`, plus local ones: cloudflared and
/// `tailscale serve` run as system accounts, or as this one.
fn is_proxy(headers: &HeaderMap, conn: &ClientConn) -> bool {
    const FIRST_PERSONAL_UID: u32 = 1000;
    if is_trusted_proxy_ip(conn.peer_ip()) {
        return true;
    }
    if !conn.peer_ip().is_loopback() {
        return false;
    }
    if cfg!(target_os = "linux") {
        return conn.is_own_account()
            || conn.owner_uid().is_some_and(|uid| uid < FIRST_PERSONAL_UID);
    }
    !host_header(headers).is_some_and(is_loopback_host)
}

fn is_trusted_proxy_ip(ip: std::net::IpAddr) -> bool {
    std::env::var("MODESTY_TRUSTED_PROXIES").is_ok_and(|list| {
        list.split(',')
            .filter_map(|entry| entry.trim().parse::<std::net::IpAddr>().ok())
            .any(|proxy| proxy.to_canonical() == ip)
    })
}

/// The caller a proxy speaks for. Each proxy appends to `X-Forwarded-For`, so only its last
/// entries are reliable: take the last one that isn't itself a trusted proxy.
fn forwarded_client(headers: &HeaderMap) -> Option<String> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(ip) = header("cf-connecting-ip").and_then(|v| v.trim().parse().ok()) {
        return Some(rate_key_for_ip(ip));
    }
    header("x-forwarded-for")?
        .rsplit(',')
        .filter_map(|entry| entry.trim().parse().ok())
        .find(|ip| !is_trusted_proxy_ip(*ip))
        .map(rate_key_for_ip)
}

/// One IPv6 customer controls at least a /64, so counting single addresses limits nobody.
fn rate_key_for_ip(ip: std::net::IpAddr) -> String {
    match ip.to_canonical() {
        std::net::IpAddr::V4(v4) => v4.to_string(),
        std::net::IpAddr::V6(v6) => {
            let [a, b, c, d, ..] = v6.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
    }
}

pub(crate) fn is_auth_per_key_rate_limited(key: &str) -> bool {
    let now = std::time::Instant::now();
    let Ok(mut state) = auth_rate_limiter().lock() else {
        return false;
    };
    if let Some(entries) = state.per_key.get_mut(key) {
        entries.retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
        if entries.len() >= AUTH_RATE_PER_KEY_MAX {
            return true;
        }
    }
    false
}

pub(crate) fn is_auth_global_rate_limited() -> bool {
    let now = std::time::Instant::now();
    let Ok(mut state) = auth_rate_limiter().lock() else {
        return false;
    };
    state
        .global
        .retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
    state.global.len() >= AUTH_RATE_GLOBAL_MAX
}

pub(crate) fn build_scoped_session_cookie(token: &str, secure: bool, path: &str) -> String {
    if secure {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path={path}; Max-Age=2592000"
        )
    } else {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path={path}; Max-Age=2592000"
        )
    }
}

pub(crate) fn record_auth_failure(key: &str) {
    let now = std::time::Instant::now();
    let Ok(mut state) = auth_rate_limiter().lock() else {
        return;
    };
    state
        .global
        .retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
    state.global.push(now);
    if state.per_key.len() > 1024 {
        state.per_key.retain(|_, v| {
            v.retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
            !v.is_empty()
        });
    }
    let entries = state.per_key.entry(key.to_string()).or_default();
    entries.retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
    entries.push(now);
}

pub(crate) fn clear_auth_failures(key: &str) {
    if let Ok(mut state) = auth_rate_limiter().lock() {
        state.per_key.remove(key);
    }
}

pub(crate) fn rate_limited_response() -> axum::response::Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (
        StatusCode::TOO_MANY_REQUESTS,
        headers,
        Json(json!({ "ok": false, "error": "too many failed authentication attempts" })),
    )
        .into_response()
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(modesty_peer::extract_bearer_token_str)
        .map(str::to_string)
}

pub(crate) fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some(tok) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
                let cleaned = tok.trim().trim_matches('"');
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

pub(crate) fn extract_query_token(query: Option<&str>) -> Option<String> {
    let raw = query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        k.eq_ignore_ascii_case("token").then_some(v)
    })?;
    let decoded = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?;
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn build_session_cookie(token: &str, secure: bool) -> String {
    if secure {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000"
        )
    } else {
        format!("{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000")
    }
}

pub(crate) fn build_clear_session_cookie(secure: bool) -> String {
    if secure {
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0")
    } else {
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
    }
}

pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    if is_public_host(headers) {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

pub(crate) fn is_media_path(path: &str) -> bool {
    path == "/api/file"
        || path.starts_with("/api/raw/")
        || crate::routes::assets::is_asset_content_path(path)
        || path == "/api/build-watch"
        || path.starts_with("/api/build-watch/")
        // Remote TUI: the WebView page load and its WebSocket upgrade cannot
        // set headers, so the paired token may arrive as ?token= (same
        // treatment as /api/file media URLs). Bearer/cookie still work.
        || path == "/tui"
        || path == "/api/tui/ws"
        || path == "/api/voice/stream"
}

pub(crate) fn is_static_pwa_shell_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/manifest.webmanifest"
            | "/icon-512.png"
            | "/icon-dark.png"
            | "/icon-light.png"
            | "/apple-touch-icon.png"
            | "/icon.svg"
            | "/sw.js"
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct AuthLoginReq {
    token: String,
}

pub(crate) async fn api_auth_login(
    State(rt): State<Arc<ModestyRuntime>>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(req): Json<AuthLoginReq>,
) -> axum::response::Response {
    let conn = ClientConn::of(&extensions);
    let client_key = auth_client_key(&headers, conn);
    if is_auth_per_key_rate_limited(&client_key) {
        return rate_limited_response();
    }
    let provided = req.token.trim();
    let expected = load_gateway_token(&rt.data_dir_path());
    match expected {
        Some(exp) => {
            if !constant_time_eq(exp.as_bytes(), provided.as_bytes()) {
                record_auth_failure(&client_key);
                if is_auth_global_rate_limited() {
                    return rate_limited_response();
                }
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({ "ok": false, "error": "invalid access token" })),
                )
                    .into_response();
            }
            clear_auth_failures(&client_key);
            let cookie = build_session_cookie(&exp, is_https_request(&headers));
            let mut resp_headers = HeaderMap::new();
            resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp_headers.insert(header::SET_COOKIE, val);
            }
            (StatusCode::OK, resp_headers, Json(json!({ "ok": true }))).into_response()
        }
        None => {
            if token_required(&rt, &headers, conn) {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": false,
                        "error": "gateway_token is not configured on this host"
                    })),
                )
                    .into_response()
            } else {
                (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({ "ok": true, "auth_required": false })),
                )
                    .into_response()
            }
        }
    }
}

pub(crate) async fn api_auth_logout(headers: HeaderMap) -> impl IntoResponse {
    let cookie = build_clear_session_cookie(is_https_request(&headers));
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp_headers.insert(header::SET_COOKIE, val);
    }
    (StatusCode::OK, resp_headers, Json(json!({ "ok": true })))
}

pub(crate) async fn api_auth_check(
    State(rt): State<Arc<ModestyRuntime>>,
    extensions: Extensions,
    headers: HeaderMap,
) -> axum::response::Response {
    let conn = ClientConn::of(&extensions);
    let pub_host = is_public_host(&headers);
    if !token_required(&rt, &headers, conn) {
        return Json(json!({
            "authenticated": true,
            "public_host": pub_host,
            "auth_required": false,
        }))
        .into_response();
    }
    let client_key = auth_client_key(&headers, conn);
    let provided = extract_bearer_token(&headers).or_else(|| extract_cookie_token(&headers));
    if provided.is_some() && is_auth_per_key_rate_limited(&client_key) {
        return rate_limited_response();
    }
    let expected = load_gateway_token(&rt.data_dir_path());
    let authenticated = token_matches(expected.as_deref(), provided.as_deref());
    if provided.is_some() && !authenticated {
        record_auth_failure(&client_key);
        if is_auth_global_rate_limited() {
            return rate_limited_response();
        }
    }
    Json(json!({
        "authenticated": authenticated,
        "public_host": pub_host,
        "auth_required": true,
    }))
    .into_response()
}

/// Whether this caller has to present the gateway token.
///
/// The public host and hosted gateways always ask for it. `MODESTY_REQUIRE_LOOPBACK_AUTH=1`
/// enforces token auth even for own-account loopback callers. `gateway_auth` decides for the
/// rest: loopback, the LAN and the tailnet.
fn token_required(rt: &ModestyRuntime, headers: &HeaderMap, conn: Option<&ClientConn>) -> bool {
    is_public_host(headers)
        || rt.config.hosted.enabled
        || require_loopback_auth_env()
        || (rt.config.effective_gateway_auth() == GatewayAuth::On && !is_own_program(headers, conn))
}

/// A program running as the gateway's own account needs no token: it could read the token
/// file anyway. That leaves out requests a proxy passed on for someone else, and requests
/// that a web page made through this account's browser.
fn is_own_program(headers: &HeaderMap, conn: Option<&ClientConn>) -> bool {
    const FORWARDING_HEADERS: [&str; 7] = [
        "forwarded",
        "via",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-real-ip",
        "cf-connecting-ip",
    ];
    host_header(headers).is_some_and(is_loopback_host)
        && !FORWARDING_HEADERS.iter().any(|h| headers.contains_key(*h))
        && !is_from_another_site(headers)
        && conn.is_some_and(ClientConn::is_own_account)
}

/// Whether a browser sent this on behalf of a page the gateway didn't serve.
fn is_from_another_site(headers: &HeaderMap) -> bool {
    let value = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
    };
    let foreign_site = value("sec-fetch-site")
        .is_some_and(|s| !["same-origin", "none"].contains(&s.to_ascii_lowercase().as_str()));
    let foreign_origin = headers.contains_key(header::ORIGIN)
        && !value("origin").is_some_and(|o| origin_matches_host(headers, o));
    foreign_site || foreign_origin
}

/// Paths that need no token: they check their own credentials, or give nothing away.
fn is_open_path(req: &axum::http::Request<Body>) -> bool {
    let path = req.uri().path();
    matches!(
        path,
        "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/check"
            // State-verified OAuth callbacks; HMAC-verified Twilio and Stripe webhooks.
            | "/api/connectors/oauth/callback"
            | crate::openrouter_connect::CALLBACK_PATH
            | "/api/sms/twilio"
            | "/api/pro/billing/webhook"
            | "/api/pro/activate"
    ) || (req.method() == Method::GET
        && (is_static_pwa_shell_path(path) || has_theme_share_token(req.uri())))
}

/// Short-lived, theme-scoped share tokens for phone QR transfer
/// (`GET /api/themes/{id}[/share]?share=...`).
fn has_theme_share_token(uri: &axum::http::Uri) -> bool {
    let Some(rest) = uri.path().strip_prefix("/api/themes/") else {
        return false;
    };
    let theme_id = rest.strip_suffix("/share").unwrap_or(rest);
    !theme_id.is_empty()
        && !theme_id.contains('/')
        && uri.query().is_some_and(|q| {
            q.split('&')
                .filter_map(|pair| pair.split_once('='))
                .any(|(k, v)| {
                    k == "share" && crate::routes::themes::verify_share_token(theme_id, v)
                })
        })
}

/// The token this request presents: a Bearer header, the session cookie or, for media and
/// socket URLs that can't carry headers, `?token=`.
fn presented_token(req: &axum::http::Request<Body>) -> Option<String> {
    extract_bearer_token(req.headers())
        .or_else(|| extract_cookie_token(req.headers()))
        .or_else(|| {
            is_media_path(req.uri().path())
                .then(|| extract_query_token(req.uri().query()))
                .flatten()
        })
}

fn token_matches(expected: Option<&str>, provided: Option<&str>) -> bool {
    matches!((expected, provided), (Some(e), Some(p)) if constant_time_eq(e.as_bytes(), p.as_bytes()))
}

/// Marks a health check from a caller without the token, so `/api/health` answers it with
/// liveness only.
#[derive(Clone, Copy)]
pub(crate) struct TokenlessProbe;

/// `gateway_auth = "warn"`: log a caller that `on` would refuse, at most hourly each.
fn note_tokenless_caller(req: &axum::http::Request<Body>, conn: Option<&ClientConn>) {
    const REPEAT_AFTER: Duration = Duration::from_secs(3600);
    static SEEN: OnceLock<std::sync::Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();

    // Keep file names, and anything a caller could use to flood the log, out of it.
    let route: String = req
        .uri()
        .path()
        .split('/')
        .take(4)
        .collect::<Vec<_>>()
        .join("/");
    let route: String = route.chars().take(80).collect();
    let agent: String = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("none")
        .chars()
        .take(80)
        .collect();
    let caller = auth_client_key(req.headers(), conn);

    let Ok(mut seen) = SEEN.get_or_init(Default::default).lock() else {
        return;
    };
    let now = std::time::Instant::now();
    seen.retain(|_, at| now.saturating_duration_since(*at) < REPEAT_AFTER);
    let key = format!("{caller} {route} {agent}");
    if seen.len() >= 512 || seen.contains_key(&key) {
        return;
    }
    seen.insert(key, now);
    drop(seen);
    tracing::warn!(
        %caller, method = %req.method(), %route, %agent,
        "caller without a gateway token; gateway_auth = \"on\" would refuse it"
    );
}

/// Asks callers for the token in `<data_dir>/gateway_token` (see [`token_required`] for whom):
///   (a) `Authorization: Bearer <token>` (native iOS / API clients),
///   (b) `HttpOnly; Secure; SameSite=Lax` cookie `modesty_session=<token>` (Safari PWA), or
///   (c) `?token=<token>` on `/api/file` & `/api/raw/*` (native iOS AVPlayer/WKWebView/AsyncImage)
///       plus initial `GET /?token=<token>` bootstrap redirect that sets the cookie & strips `?token=`.
/// Fails closed when the token file is missing.
pub(crate) async fn public_host_token_gate(
    State(rt): State<Arc<ModestyRuntime>>,
    mut req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let conn = ClientConn::of(req.extensions()).cloned();
    let conn = conn.as_ref();
    let pub_host = is_public_host(req.headers());
    let expected = load_gateway_token(&rt.data_dir_path());
    if !token_required(&rt, req.headers(), conn) {
        if rt.config.effective_gateway_auth() == GatewayAuth::Warn
            && !is_open_path(&req)
            && req.uri().path() != "/api/health"
            && !token_matches(expected.as_deref(), presented_token(&req).as_deref())
            && !is_own_program(req.headers(), conn)
        {
            note_tokenless_caller(&req, conn);
        }
        return next.run(req).await;
    }

    let path = req.uri().path().to_string();
    let client_key = auth_client_key(req.headers(), conn);

    // Initial bootstrap redirect: GET /?token=<valid> sets HttpOnly cookie and strips ?token= from URL
    if path == "/" && req.method() == Method::GET {
        if let Some(qtok) = extract_query_token(req.uri().query()) {
            if is_auth_per_key_rate_limited(&client_key) {
                return rate_limited_response();
            }
            let valid = expected
                .as_ref()
                .is_some_and(|e| constant_time_eq(e.as_bytes(), qtok.as_bytes()));
            if valid {
                clear_auth_failures(&client_key);
                let cookie = build_session_cookie(&qtok, is_https_request(req.headers()));
                // Relative, because `tailscale serve` strips a `/modesty` prefix we can't see.
                let target = if pub_host { "/" } else { "?" };
                let mut headers = HeaderMap::new();
                headers.insert(header::LOCATION, HeaderValue::from_static(target));
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                if let Ok(val) = HeaderValue::from_str(&cookie) {
                    headers.insert(header::SET_COOKIE, val);
                }
                return (StatusCode::FOUND, headers).into_response();
            }
            record_auth_failure(&client_key);
            if is_auth_global_rate_limited() {
                return rate_limited_response();
            }
            return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        }
    }

    // The static PWA shell is open so Safari can show the clean cookie-login modal.
    if is_open_path(&req) {
        return next.run(req).await;
    }

    let provided = presented_token(&req);
    if provided.is_none() && path == "/api/health" && !pub_host {
        // Local supervisors and fleet monitors poll this without a token.
        req.extensions_mut().insert(TokenlessProbe);
        return next.run(req).await;
    }
    if provided.is_some() && is_auth_per_key_rate_limited(&client_key) {
        return rate_limited_response();
    }
    if !token_matches(expected.as_deref(), provided.as_deref()) {
        if provided.is_some() {
            record_auth_failure(&client_key);
            if is_auth_global_rate_limited() {
                return rate_limited_response();
            }
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    // Mint a Build Watch path-scoped cookie (Path=/api/build-watch/) when authenticated via
    // Bearer or ?token= on the Build Watch shell so subresources (./web/app.js, /api/state)
    // authenticate inside WKWebView/iframes without leaking a root `/` cookie.
    let should_mint_bw_cookie = (path == "/api/build-watch" || path == "/api/build-watch/")
        && extract_cookie_token(req.headers()).is_none();
    let bw_token = provided.filter(|_| should_mint_bw_cookie);
    let https = is_https_request(req.headers());
    let mut resp = next.run(req).await;
    if let Some(tok) = bw_token {
        let cookie = build_scoped_session_cookie(&tok, https, "/api/build-watch/");
        if let Ok(val) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(header::SET_COOKIE, val);
        }
    }
    resp
}

/// Another web server on this machine, on any port. Its owner may be another account.
fn is_loopback_origin(origin: &str) -> bool {
    origin
        .trim()
        .split_once("://")
        .is_some_and(|(_, rest)| is_loopback_host(rest.split('/').next().unwrap_or("")))
}

pub(crate) fn is_allowed_origin(origin_raw: &str) -> bool {
    let trimmed = origin_raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.eq_ignore_ascii_case("file://")
    {
        return false;
    }
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = normalize_host(authority);
    if host.is_empty() {
        return false;
    }
    if is_loopback_host(host) {
        return true;
    }
    let pub_host = public_host_name();
    if scheme == "https" && host.eq_ignore_ascii_case(&pub_host) {
        return true;
    }
    if let Ok(extra) = std::env::var("MODESTY_ALLOWED_ORIGINS") {
        for raw_entry in extra.split(',') {
            let entry = raw_entry.trim().trim_end_matches('/');
            if entry.is_empty() {
                continue;
            }
            if entry.contains("://") {
                if trimmed.eq_ignore_ascii_case(entry) {
                    return true;
                }
            } else if host.eq_ignore_ascii_case(normalize_host(entry)) {
                return true;
            }
        }
    }
    false
}

/// Whether `origin` is the site this request was sent to: same host, same port.
fn origin_matches_host(headers: &HeaderMap, origin: &str) -> bool {
    let Some(host_hdr) = host_header(headers) else {
        return false;
    };
    let trimmed = origin.trim().trim_end_matches('/');
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    !normalize_host(authority).is_empty()
        && (is_https || !is_public_host(headers))
        && authority.eq_ignore_ascii_case(host_hdr.trim())
}

/// CSRF / Origin / Sec-Fetch-Site guard on all mutating `/api/*` and `/v1/*` routes, and on
/// WebSockets: browsers let any page open one to any host, and only the server can refuse.
/// Allows requests with no `Origin` header (native iOS, CLI, curl) unless `Sec-Fetch-Site: cross-site`.
/// `Origin: null` / `file://` is ONLY permitted when the request carries a valid
/// `Authorization: Bearer <token>` OR comes from Electron targeting a loopback host (never public hosts).
pub(crate) async fn csrf_origin_guard(
    State(rt): State<Arc<ModestyRuntime>>,
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method();
    let is_mutating = matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let path = req.uri().path();
    let is_api = path.starts_with("/api/") || path.starts_with("/v1/");

    let headers = req.headers();
    let is_websocket = headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("websocket"));

    if (is_mutating || is_websocket) && is_api && path != "/api/sms/twilio" {
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sec_fetch_site = headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .map(str::trim);

        // Sockets can't carry headers, so they may present the token in the URL instead.
        let has_valid_token = || {
            let provided = extract_bearer_token(headers).or_else(|| {
                (is_websocket && is_media_path(path))
                    .then(|| extract_query_token(req.uri().query()))
                    .flatten()
            });
            token_matches(
                load_gateway_token(&rt.data_dir_path()).as_deref(),
                provided.as_deref(),
            )
        };
        let is_electron_loopback = || {
            if is_public_host(headers) {
                return false;
            }
            let host = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(normalize_host)
                .unwrap_or_default();
            let is_desktop_ua = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ua| ua.contains("Electron/") || ua.contains("ModestyDesktop/"));
            is_loopback_host(host) && is_desktop_ua
        };

        let is_cross_site = sec_fetch_site.is_some_and(|s| s.eq_ignore_ascii_case("cross-site"));
        let is_known_origin = |orig: &str| {
            (!is_cross_site && origin_matches_host(headers, orig))
                || (is_allowed_origin(orig) && !(is_websocket && is_loopback_origin(orig)))
        };

        if let Some(orig) = origin {
            let is_null_or_file = orig.eq_ignore_ascii_case("null")
                || orig.eq_ignore_ascii_case("file://")
                || orig.eq_ignore_ascii_case("modesty://localhost")
                || orig.eq_ignore_ascii_case("http://modesty.localhost")
                || orig.eq_ignore_ascii_case("https://modesty.localhost");
            if is_null_or_file {
                if !(has_valid_token() || is_electron_loopback()) {
                    return (StatusCode::FORBIDDEN, "forbidden cross-origin request")
                        .into_response();
                }
            } else if !(is_known_origin(orig) || (is_websocket && has_valid_token())) {
                return (StatusCode::FORBIDDEN, "forbidden cross-origin request").into_response();
            }
        } else if is_cross_site && !(has_valid_token() || is_electron_loopback()) {
            return (StatusCode::FORBIDDEN, "forbidden cross-site request").into_response();
        }
    }

    next.run(req).await
}

/// Return the canonical static CORS origin for native Modesty Desktop WebViews
/// targeting any allowed gateway host (loopback, Tailscale, or public Cloudflare host).
/// Never reflects arbitrary origins and never enables credentialed cookie CORS;
/// public hosts still enforce Bearer token auth in `public_host_token_gate` and `csrf_origin_guard`.
pub(crate) fn desktop_cors_origin(headers: &HeaderMap) -> Option<&'static str> {
    let host_ok = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_none_or(is_allowed_host_header);
    if !host_ok {
        return None;
    }
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)?;
    if origin.eq_ignore_ascii_case("modesty://localhost") {
        Some("modesty://localhost")
    } else if origin.eq_ignore_ascii_case("http://modesty.localhost") {
        Some("http://modesty.localhost")
    } else if origin.eq_ignore_ascii_case("https://modesty.localhost") {
        Some("https://modesty.localhost")
    } else {
        None
    }
}

/// Apply standard defensive response headers across gateway routes.
pub(crate) async fn security_headers_middleware(
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let is_embed_preview = path == "/api/build-watch"
        || path.starts_with("/api/build-watch/")
        || path == "/api/file"
        || path.starts_with("/api/raw/")
        || crate::routes::assets::is_asset_content_path(&path);
    let desktop_cors = desktop_cors_origin(req.headers());
    let mut resp = if desktop_cors.is_some() && *req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let h = resp.headers_mut();
    if let Some(allowed_origin) = desktop_cors {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static(allowed_origin),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(
                "Authorization, Content-Type, X-CSRF-Token, X-Basalt-Scope, X-Modesty-Client",
            ),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("600"),
        );
        h.entry(header::VARY)
            .or_insert_with(|| HeaderValue::from_static("Origin"));
    }
    h.entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    h.entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("no-referrer"));
    if !is_embed_preview {
        h.entry(header::X_FRAME_OPTIONS)
            .or_insert_with(|| HeaderValue::from_static("SAMEORIGIN"));
    }
    resp
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    let hashes_eq = ha.as_slice().ct_eq(hb.as_slice());
    let lens_eq = (a.len() as u64).ct_eq(&(b.len() as u64));
    bool::from(hashes_eq & lens_eq)
}

/// Pure-Rust SHA-1 (RFC 3174) used solely for Twilio `X-Twilio-Signature` HMAC-SHA1 verification.
pub(crate) fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Pure-Rust HMAC-SHA1 (RFC 2104) for Twilio webhook signature verification.
pub(crate) fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1_digest(key);
        k_block[..20].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut i_pad = [0x36u8; 64];
    let mut o_pad = [0x5Cu8; 64];
    for i in 0..64 {
        i_pad[i] ^= k_block[i];
        o_pad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

pub(crate) fn compute_twilio_signature(
    auth_token: &str,
    url: &str,
    params: &BTreeMap<String, String>,
) -> String {
    use base64::Engine;
    let mut payload = String::from(url);
    for (k, v) in params {
        payload.push_str(k);
        payload.push_str(v);
    }
    let mac = hmac_sha1(auth_token.as_bytes(), payload.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac)
}

pub(crate) async fn api_approvals(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Json<Vec<PendingApproval>> {
    Json(rt.effects.list_pending())
}

pub(crate) async fn api_decide(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<DecideRequest>,
) -> Result<Json<EffectOutcome>, (axum::http::StatusCode, String)> {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    // In a task of its own: an approved action is carried out and recorded even if the app that
    // sent the answer hangs up. Without that it would end halfway, with nothing in the chat.
    let decided =
        tokio::spawn(async move { rt.decide_approval(&id, body.approve, tx).await }).await;
    match decided {
        Ok(Ok(outcome)) => Ok(Json(outcome)),
        Ok(Err(e)) => Err((axum::http::StatusCode::BAD_REQUEST, e.to_string())),
        Err(e) => Err((axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

pub(crate) async fn api_audit(State(rt): State<Arc<ModestyRuntime>>) -> Json<Vec<AuditRecord>> {
    Json(rt.effects.audit_recent(50).unwrap_or_default())
}

pub(crate) async fn api_rsi(State(rt): State<Arc<ModestyRuntime>>) -> Json<RsiScorecard> {
    Json(rt.rsi.scorecard(500).unwrap_or_default())
}

pub(crate) async fn api_feedback(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<FeedbackRequest>,
) -> impl IntoResponse {
    let updated = rt
        .rsi
        .set_latest_feedback(&body.session_id, &body.feedback)
        .ok()
        .flatten();
    Json(json!({"ok": updated.is_some(), "trace_id": updated}))
}

pub(crate) async fn api_webhook(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(_trigger): Path<String>,
    Json(body): Json<WebhookRequest>,
) -> Result<Json<Value>, (axum::http::StatusCode, String)> {
    let session_id = match body.session_id {
        Some(id) if !id.is_empty() => id,
        _ => rt.create_session().await,
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt
        .run_turn(&session_id, &body.message, tx)
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut reply = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::ContentDelta { text } = ev {
            reply.push_str(&text);
        }
    }
    Ok(Json(
        json!({"session_id": session_id, "reply": reply, "trace": trace}),
    ))
}

#[cfg(test)]
mod tui_media_path_tests {
    use super::{is_allowed_host_header, is_media_path};

    #[test]
    fn tui_paths_accept_query_token() {
        assert!(is_media_path("/tui"));
        assert!(is_media_path("/api/tui/ws"));
        assert!(is_media_path("/api/voice/stream"));
    }

    #[test]
    fn non_media_paths_do_not_accept_query_token() {
        assert!(!is_media_path("/api/sessions"));
        assert!(!is_media_path("/api/chat"));
        assert!(!is_media_path("/api/tui"));
        assert!(!is_media_path("/tui-other"));
        assert!(!is_media_path("/api/tui/ws/extra"));
    }

    #[test]
    fn allowed_host_header_accepts_tailnet_ts_net_and_rejects_unknown_domains() {
        assert!(is_allowed_host_header("127.0.0.1:8790"));
        assert!(is_allowed_host_header("localhost:8790"));
        assert!(is_allowed_host_header("omarchy.tail0a1b2c.ts.net:8790"));
        assert!(is_allowed_host_header("OMARCHY.TAIL0A1B2C.TS.NET"));
        assert!(!is_allowed_host_header("evil.example.com"));
        assert!(!is_allowed_host_header("ts.net"));
    }
}
