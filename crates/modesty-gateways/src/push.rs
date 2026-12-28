//! Turn-completion push notifications (APNs + FCM token registry) for the native apps.
//!
//! Device tokens register through `POST /api/push/register` and persist
//! in `<data_dir>/push_tokens.json`. Supports both `"apns"` (default, iOS/watchOS)
//! and `"fcm"` (Android) tokens.
//!
//! The APNs signing material lives outside the repo: `<data_dir>/apns_key.p8`
//! (the portal-downloaded key) plus `<data_dir>/apns.json` —
//! `{"key_id": "...", "team_id": "..."}`. Set `MODESTY_APNS_SANDBOX=1` to target
//! `api.sandbox.push.apple.com` instead of production `api.push.apple.com`.
//! Without those files, sending quietly no-ops, so the gateway is safe to run
//! before the key is installed.

use modesty_core::projects::ProjectAlert;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use futures_util::stream::{self, StreamExt};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

const APNS_TOPIC: &str = "com.onyxisystems.modesty";
const APNS_PROD_HOST: &str = "https://api.push.apple.com";
const APNS_SANDBOX_HOST: &str = "https://api.sandbox.push.apple.com";
const MAX_PUSH_TOKENS: usize = 32;
const PUSH_CONCURRENCY_LIMIT: usize = 8;
const APNS_ERROR_BODY_LIMIT: usize = 4096;
const PUSH_FAILURE_BACKOFF_BASE_SECS: u64 = 30;
const PUSH_FAILURE_BACKOFF_MAX_SECS: u64 = 60 * 60;

static TOKENS_LOCK: OnceLock<StdMutex<()>> = OnceLock::new();
static PUSH_COOLDOWN: OnceLock<StdMutex<PushCooldownTracker>> = OnceLock::new();
static PUSH_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
type CachedApnsJwt = (String, String, String, u64);
static JWT_CACHE: OnceLock<Mutex<Option<CachedApnsJwt>>> = OnceLock::new();

fn default_platform() -> String {
    "apns".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushTokenRecord {
    pub token: String,
    #[serde(default = "default_platform")]
    pub platform: String,
}

fn tokens_lock() -> &'static StdMutex<()> {
    TOKENS_LOCK.get_or_init(|| StdMutex::new(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApnsSendOutcome {
    Success,
    PruneToken,
    Failure,
}

/// Classify an APNs HTTP response. In addition to `410 Gone`, APNs reports
/// permanently invalid device tokens as HTTP `400` with a JSON `reason` such as
/// `BadDeviceToken`, `Unregistered`, or `DeviceTokenNotForTopic`; those tokens
/// should be pruned instead of retried forever.
fn classify_apns_response(status: reqwest::StatusCode, body: &str) -> ApnsSendOutcome {
    if status.is_success() {
        return ApnsSendOutcome::Success;
    }
    if status == reqwest::StatusCode::GONE {
        return ApnsSendOutcome::PruneToken;
    }
    if status == reqwest::StatusCode::BAD_REQUEST
        && (body.contains("BadDeviceToken")
            || body.contains("Unregistered")
            || body.contains("DeviceTokenNotForTopic"))
    {
        return ApnsSendOutcome::PruneToken;
    }
    ApnsSendOutcome::Failure
}

#[derive(Debug, Clone, Copy)]
struct TokenFailureState {
    consecutive: u32,
    next_attempt_at: Instant,
}

#[derive(Debug, Default)]
struct PushCooldownTracker {
    failures: HashMap<String, TokenFailureState>,
}

fn push_backoff_delay(consecutive: u32) -> Duration {
    let exp = consecutive.saturating_sub(1).min(10);
    let secs = PUSH_FAILURE_BACKOFF_BASE_SECS
        .saturating_mul(1u64 << exp)
        .min(PUSH_FAILURE_BACKOFF_MAX_SECS);
    Duration::from_secs(secs)
}

impl PushCooldownTracker {
    fn is_cooling(&self, token: &str, now: Instant) -> bool {
        self.failures
            .get(token)
            .is_some_and(|f| now < f.next_attempt_at)
    }

    fn record_failure(&mut self, token: &str, now: Instant) -> Duration {
        let consecutive = self
            .failures
            .get(token)
            .map(|f| f.consecutive.saturating_add(1))
            .unwrap_or(1);
        let delay = push_backoff_delay(consecutive);
        if self.failures.len() >= 256 && !self.failures.contains_key(token) {
            self.failures.retain(|_, f| f.next_attempt_at > now);
        }
        self.failures.insert(
            token.to_string(),
            TokenFailureState {
                consecutive,
                next_attempt_at: now + delay,
            },
        );
        delay
    }

    fn record_success(&mut self, token: &str) {
        self.failures.remove(token);
    }

    fn forget(&mut self, token: &str) {
        self.failures.remove(token);
    }

    #[cfg(test)]
    fn consecutive_failures(&self, token: &str) -> u32 {
        self.failures.get(token).map(|f| f.consecutive).unwrap_or(0)
    }
}

fn push_cooldown() -> &'static StdMutex<PushCooldownTracker> {
    PUSH_COOLDOWN.get_or_init(|| StdMutex::new(PushCooldownTracker::default()))
}

async fn read_bounded_body(resp: reqwest::Response, limit: usize) -> String {
    use futures_util::StreamExt as _;
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        let remaining = limit.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if buf.len() >= limit {
            break;
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

fn push_client() -> &'static reqwest::Client {
    PUSH_CLIENT.get_or_init(|| {
        crate::build_http_client(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(15)),
            false,
        )
    })
}

fn tokens_path(data_dir: &Path) -> PathBuf {
    data_dir.join("push_tokens.json")
}

/// Resolve the APNs host: production by default, or sandbox when `MODESTY_APNS_SANDBOX` is truthy.
pub fn apns_host() -> &'static str {
    let is_sandbox = std::env::var("MODESTY_APNS_SANDBOX").ok().is_some_and(|v| {
        let t = v.trim();
        t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
    });
    if is_sandbox {
        APNS_SANDBOX_HOST
    } else {
        APNS_PROD_HOST
    }
}

/// Normalize optional platform name to `"apns"` or `"fcm"`.
pub fn normalize_platform(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(str::trim) {
        None | Some("") => Some("apns"),
        Some(p) if p.eq_ignore_ascii_case("apns") || p.eq_ignore_ascii_case("ios") => Some("apns"),
        Some(p) if p.eq_ignore_ascii_case("fcm") || p.eq_ignore_ascii_case("android") => {
            Some("fcm")
        }
        _ => None,
    }
}

/// Validate an APNs device token: strict 64-200 character lowercase hex string.
pub fn is_valid_apns_token(token: &str) -> bool {
    let len = token.len();
    (64..=200).contains(&len)
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validate an FCM registration token: 32-512 URL/header-safe ASCII characters
/// (letters, digits, `-`, `_`, `:`, `.`) with no path-traversal sequences.
pub fn is_valid_fcm_token(token: &str) -> bool {
    let len = token.len();
    (32..=512).contains(&len)
        && !token.contains("..")
        && token.bytes().all(|b| {
            matches!(
                b,
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b':' | b'.'
            )
        })
}

fn is_valid_token_for_platform(token: &str, platform: &str) -> bool {
    match platform {
        "apns" => is_valid_apns_token(token),
        "fcm" => is_valid_fcm_token(token),
        _ => false,
    }
}

fn parse_records_text(text: &str) -> Vec<PushTokenRecord> {
    if let Ok(records) = serde_json::from_str::<Vec<PushTokenRecord>>(text) {
        return records
            .into_iter()
            .filter_map(|r| {
                let plat = normalize_platform(Some(&r.platform))?;
                let tok = r.token.trim().to_string();
                if is_valid_token_for_platform(&tok, plat) {
                    Some(PushTokenRecord {
                        token: tok,
                        platform: plat.to_string(),
                    })
                } else {
                    None
                }
            })
            .take(MAX_PUSH_TOKENS)
            .collect();
    }
    // Backward-compatible migration for legacy Vec<String> APNs token arrays
    serde_json::from_str::<Vec<String>>(text)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| is_valid_apns_token(t))
        .take(MAX_PUSH_TOKENS)
        .map(|token| PushTokenRecord {
            token,
            platform: "apns".to_string(),
        })
        .collect()
}

fn read_records_from_disk(data_dir: &Path) -> Vec<PushTokenRecord> {
    std::fs::read_to_string(tokens_path(data_dir))
        .ok()
        .map(|text| parse_records_text(&text))
        .unwrap_or_default()
}

fn write_tokens_atomic(data_dir: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(data_dir)?;
    let target = tokens_path(data_dir);
    let tmp = data_dir.join(format!("push_tokens.json.tmp.{}", uuid::Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    if let Err(e) = f.write_all(content.as_bytes()).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Store a validated device token for the given platform (`"apns"` default, or `"fcm"`).
/// Deduplicates by `(platform, token)`, caps at `MAX_PUSH_TOKENS`, and writes atomically.
/// Returns `Ok(normalized_platform)` if valid, or `Err(reason)` if invalid.
pub fn register_token_for_platform(
    data_dir: &Path,
    token: &str,
    platform: Option<&str>,
) -> Result<&'static str, &'static str> {
    let plat = normalize_platform(platform)
        .ok_or("unsupported push platform (expected \"apns\" or \"fcm\")")?;
    let token = token.trim();
    if !is_valid_token_for_platform(token, plat) {
        return Err(match plat {
            "fcm" => "invalid FCM device token (expected 32-512 token characters)",
            _ => "invalid APNs device token (expected 64-200 lowercase hex chars)",
        });
    }

    // Perform disk read -> mutate -> atomic write inside blocking sync context only.
    let _guard = tokens_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut records: Vec<PushTokenRecord> = read_records_from_disk(data_dir)
        .into_iter()
        .filter(|r| !(r.platform == plat && r.token == token))
        .collect();
    records.push(PushTokenRecord {
        token: token.to_string(),
        platform: plat.to_string(),
    });
    if records.len() > MAX_PUSH_TOKENS {
        let excess = records.len() - MAX_PUSH_TOKENS;
        records.drain(0..excess);
    }
    if let Ok(text) = serde_json::to_string_pretty(&records) {
        let _ = write_tokens_atomic(data_dir, &text);
    }
    // A fresh registration clears any prior failure cooldown for this token.
    push_cooldown()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_success(token);
    Ok(plat)
}

/// Async-safe wrapper around `register_token_for_platform` running disk I/O off the Tokio executor.
pub async fn register_token_async(
    data_dir: PathBuf,
    token: String,
    platform: Option<String>,
) -> Result<&'static str, &'static str> {
    tokio::task::spawn_blocking(move || {
        register_token_for_platform(&data_dir, &token, platform.as_deref())
    })
    .await
    .unwrap_or(Err("push token registration worker failed"))
}

/// Backward-compatible synchronous APNs registration helper.
#[cfg(test)]
pub fn register_token(data_dir: &Path, token: &str) -> bool {
    register_token_for_platform(data_dir, token, Some("apns")).is_ok()
}

/// Load all persisted push records (sync helper; call from `spawn_blocking` in async paths).
pub fn load_records(data_dir: &Path) -> Vec<PushTokenRecord> {
    let _guard = tokens_lock().lock().unwrap_or_else(|e| e.into_inner());
    read_records_from_disk(data_dir)
}

/// Remove a set of unregistered/stale tokens atomically.
fn prune_tokens_sync(data_dir: &Path, stale: &HashSet<String>) {
    if stale.is_empty() {
        return;
    }
    let _guard = tokens_lock().lock().unwrap_or_else(|e| e.into_inner());
    let records = read_records_from_disk(data_dir);
    let orig_len = records.len();
    let kept: Vec<PushTokenRecord> = records
        .into_iter()
        .filter(|r| !stale.contains(&r.token))
        .collect();
    if kept.len() != orig_len {
        if let Ok(text) = serde_json::to_string_pretty(&kept) {
            let _ = write_tokens_atomic(data_dir, &text);
        }
        let mut cooldown = push_cooldown().lock().unwrap_or_else(|e| e.into_inner());
        for token in stale {
            cooldown.forget(token);
        }
    }
}

struct ApnsConfig {
    key_id: String,
    team_id: String,
    key_pem: String,
}

fn load_config(data_dir: &Path) -> Option<ApnsConfig> {
    let text = std::fs::read_to_string(data_dir.join("apns.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let key_pem = std::fs::read_to_string(data_dir.join("apns_key.p8")).ok()?;
    Some(ApnsConfig {
        key_id: value.get("key_id")?.as_str()?.to_string(),
        team_id: value.get("team_id")?.as_str()?.to_string(),
        key_pem,
    })
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// The APNs provider JWT (ES256), cached for ~50 minutes (Apple allows
/// reuse for up to an hour). Holds lock across minting and keys by `(key_id, team_id)`.
async fn apns_jwt(cfg: &ApnsConfig) -> Option<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let cache = JWT_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().await;
    if let Some((cached_kid, cached_tid, jwt, issued)) = guard.as_ref() {
        if cached_kid == &cfg.key_id
            && cached_tid == &cfg.team_id
            && now >= *issued
            && (now - *issued) < 3000
        {
            return Some(jwt.clone());
        }
    }
    let header = serde_json::json!({"alg": "ES256", "kid": cfg.key_id, "typ": "JWT"});
    let claims = serde_json::json!({"iss": cfg.team_id, "iat": now});
    let signing_input = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(claims.to_string().as_bytes())
    );
    let key = SigningKey::from_pkcs8_pem(&cfg.key_pem).ok()?;
    let signature: Signature = key.sign(signing_input.as_bytes());
    let jwt = format!("{}.{}", signing_input, b64url(&signature.to_bytes()));
    *guard = Some((cfg.key_id.clone(), cfg.team_id.clone(), jwt.clone(), now));
    Some(jwt)
}

/// Send a "turn finished" alert to every registered APNs device with bounded
/// concurrency. Prunes HTTP 410 Unregistered tokens automatically. Best effort:
/// any failure is logged and swallowed so a push problem can never disturb a turn.
pub async fn notify_turn_done(data_dir: PathBuf, session_id: String, piece: Option<PieceNote>) {
    send_apns_alert_payload(data_dir, turn_done_payload(&session_id, piece.as_ref())).await;
}

/// Tell the owner's phones that reports came in. A tap opens the Main chat, where they stand.
pub async fn notify_reports(data_dir: PathBuf, main_session_id: String) {
    let payload = serde_json::json!({
        "aps": {
            "alert": {"title": "Modesty", "body": "Somebody sent a report."},
            "sound": "default"
        },
        "session_id": main_session_id
    });
    send_apns_alert_payload(data_dir, payload).await;
}

/// A piece of work a finished turn produced, named in its notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PieceNote {
    pub asset_id: String,
    pub title: String,
    pub kind: String,
    pub group: String,
    /// How many pieces the turn produced in all.
    pub count: usize,
}

/// The APNs payload for a finished turn. With a piece, the alert names it and carries its
/// asset id; `mutable-content` lets the app fetch the picture itself, with its own sign-in,
/// before the notification is shown. Nothing of the piece's content is in the payload.
pub fn turn_done_payload(session_id: &str, piece: Option<&PieceNote>) -> serde_json::Value {
    let Some(piece) = piece else {
        return serde_json::json!({
            "aps": {
                "alert": {"title": "Modesty", "body": "Your turn finished."},
                "sound": "default"
            },
            "session_id": session_id
        });
    };
    let title: String = piece.title.chars().take(80).collect();
    let body = match piece.count {
        0 | 1 => format!("{title} is ready."),
        2 => format!("{title} and 1 more piece are ready."),
        n => format!("{title} and {} more pieces are ready.", n - 1),
    };
    serde_json::json!({
        "aps": {
            "alert": {"title": "Modesty finished a piece", "body": body},
            "sound": "default",
            "mutable-content": 1,
            "category": "MODESTY_PIECE"
        },
        "session_id": session_id,
        "kind": "piece_ready",
        "asset": {
            "id": piece.asset_id,
            "kind": piece.kind,
            "group": piece.group,
            "title": title
        }
    })
}

/// Send an urgent Watchstander / Sentinel alert to registered APNs devices (best effort,
/// strictly gated upstream by `attention::dispatch_proactive_alert`).
pub async fn notify_urgent_alert(data_dir: PathBuf, title: String, body: String) {
    let payload = serde_json::json!({
        "aps": {
            "alert": {"title": title, "body": body},
            "sound": "default",
            "interruption-level": "time-sensitive"
        },
        "kind": "urgent_alert"
    });
    send_apns_alert_payload(data_dir, payload).await;
}

/// Something about a connected person that the owner should see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonNote {
    /// A message arrived.
    Message { thread_id: String },
    /// Someone used an invite and waits for a yes or no.
    WantsToConnect,
    /// Someone accepted the owner's request.
    Connected,
    /// Something happened in a shared project.
    Project {
        project_id: String,
        title: String,
        alert: ProjectAlert,
    },
}

/// A name for a notification: one line, not too long.
fn one_line(raw: &str, fallback: &str) -> String {
    let name: String = raw
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(48)
        .collect();
    if name.is_empty() {
        fallback.to_string()
    } else {
        name
    }
}

/// The APNs payload for a [`PersonNote`]. It names the person and nothing they wrote: the text
/// is end-to-end encrypted on its way here and must not go on in the clear through Apple.
pub fn person_note_payload(name: &str, peer_id: &str, note: &PersonNote) -> serde_json::Value {
    let name = one_line(name, "Someone");
    let (kind, body, thread_id) = match note {
        PersonNote::Message { thread_id } => (
            "peer_message",
            format!("New message from {name}."),
            Some(thread_id),
        ),
        PersonNote::WantsToConnect => (
            "peer_request",
            format!("{name} wants to connect with you."),
            None,
        ),
        PersonNote::Connected => (
            "peer_connected",
            format!("You are connected with {name}."),
            None,
        ),
        PersonNote::Project {
            project_id,
            title,
            alert,
        } => {
            let title = one_line(title, "a project");
            let body = match alert {
                ProjectAlert::Invited => format!("{name} asks you to join {title}."),
                ProjectAlert::Joined { name } => {
                    format!("{} joined {title}.", one_line(name, "Someone"))
                }
                ProjectAlert::Knock { name } => {
                    format!("{} wants to come in to {title}.", one_line(name, "Someone"))
                }
                ProjectAlert::News { name } => {
                    format!("{title}: news from {}.", one_line(name, "someone"))
                }
                ProjectAlert::Tagged { name } => {
                    format!("{title}: {} tagged you.", one_line(name, "someone"))
                }
                ProjectAlert::OnlyYou { name } => format!(
                    "{title}: {} asks something only you can answer.",
                    one_line(name, "someone")
                ),
                ProjectAlert::ForYou { name } => format!(
                    "{title}: {} has something for you to do.",
                    one_line(name, "someone")
                ),
            };
            return serde_json::json!({
                "aps": {
                    "alert": {"title": "Modesty", "body": body},
                    "sound": "default",
                    "thread-id": format!("project-{project_id}")
                },
                "kind": "project",
                "project_id": project_id
            });
        }
    };
    serde_json::json!({
        "aps": {
            "alert": {"title": "Modesty", "body": body},
            "sound": "default",
            "thread-id": format!("peer-{peer_id}")
        },
        "kind": kind,
        "peer_id": peer_id,
        "thread_id": thread_id
    })
}

/// Tell the owner's phones about a connected person (best effort).
pub async fn notify_person(data_dir: PathBuf, name: String, peer_id: String, note: PersonNote) {
    send_apns_alert_payload(data_dir, person_note_payload(&name, &peer_id, &note)).await;
}

async fn send_apns_alert_payload(data_dir: PathBuf, payload_val: serde_json::Value) {
    let dir_for_load = data_dir.clone();
    let Ok((cfg_opt, records)) = tokio::task::spawn_blocking(move || {
        let cfg = load_config(&dir_for_load);
        let recs = load_records(&dir_for_load);
        (cfg, recs)
    })
    .await
    else {
        return;
    };

    let Some(cfg) = cfg_opt else {
        return;
    };
    let now = Instant::now();
    let had_records = !records.is_empty();
    let apns_tokens: Vec<String> = records
        .into_iter()
        .filter(|r| r.platform == "apns" && is_valid_apns_token(&r.token))
        .map(|r| r.token)
        .filter(|token| {
            !push_cooldown()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_cooling(token, now)
        })
        .collect();
    if apns_tokens.is_empty() {
        if had_records {
            tracing::debug!("push: all APNs tokens are in failure cooldown; skipping push");
        }
        return;
    }

    let Some(jwt) = apns_jwt(&cfg).await else {
        tracing::warn!("push: could not build the APNs JWT");
        return;
    };
    let payload = std::sync::Arc::new(payload_val);
    let host = apns_host();
    let client = push_client();
    let jwt_ref = &jwt;

    let stale_tokens: HashSet<String> = stream::iter(apns_tokens)
        .map(|token| {
            let payload = payload.clone();
            async move {
                let url = format!("{host}/3/device/{token}");
                match client
                    .post(&url)
                    .header("authorization", format!("bearer {jwt_ref}"))
                    .header("apns-topic", APNS_TOPIC)
                    .header("apns-push-type", "alert")
                    .json(&*payload)
                    .send()
                    .await
                {
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_success() {
                            push_cooldown()
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .record_success(&token);
                            return None;
                        }
                        let body = read_bounded_body(resp, APNS_ERROR_BODY_LIMIT).await;
                        match classify_apns_response(status, &body) {
                            ApnsSendOutcome::PruneToken => {
                                tracing::warn!(
                                    "push: APNs answered {status} for invalid token; pruning: {body}"
                                );
                                push_cooldown()
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .forget(&token);
                                Some(token)
                            }
                            ApnsSendOutcome::Failure | ApnsSendOutcome::Success => {
                                let delay = push_cooldown()
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .record_failure(&token, Instant::now());
                                tracing::warn!(
                                    "push: APNs answered {status} (cooldown {}s): {body}",
                                    delay.as_secs()
                                );
                                None
                            }
                        }
                    }
                    Err(e) => {
                        let delay = push_cooldown()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record_failure(&token, Instant::now());
                        tracing::warn!(
                            "push: APNs request failed (cooldown {}s): {e}",
                            delay.as_secs()
                        );
                        None
                    }
                }
            }
        })
        .buffer_unordered(PUSH_CONCURRENCY_LIMIT)
        .filter_map(|item| async move { item })
        .collect()
        .await;

    if !stale_tokens.is_empty() {
        let dir_for_prune = data_dir;
        let _ = tokio::task::spawn_blocking(move || {
            prune_tokens_sync(&dir_for_prune, &stale_tokens);
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apns_token_validation_strict_lowercase_hex() {
        let valid_64 = "0123456789abcdef".repeat(4);
        assert_eq!(valid_64.len(), 64);
        assert!(is_valid_apns_token(&valid_64));

        let valid_200 = "a".repeat(200);
        assert!(is_valid_apns_token(&valid_200));

        // Too short / too long
        assert!(!is_valid_apns_token(&"a".repeat(63)));
        assert!(!is_valid_apns_token(&"a".repeat(201)));
        // Uppercase rejected
        assert!(!is_valid_apns_token(&"A".repeat(64)));
        // Non-hex / path traversal rejected
        assert!(!is_valid_apns_token(&format!("{}../evil", "a".repeat(60))));
        assert!(!is_valid_apns_token(&format!("{}g", "a".repeat(63))));
        assert!(!is_valid_apns_token(""));
    }

    #[test]
    fn fcm_token_validation_and_persistence() {
        let tmp = std::env::temp_dir().join(format!("modesty-fcm-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let valid_fcm =
            "dGhpcy1pcy1hLXZhbGlkLWZjbS10b2tlbjoxMjM0NTY3ODkwQUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo_01-ab";
        assert!(is_valid_fcm_token(valid_fcm));
        assert!(!is_valid_fcm_token("short"));
        assert!(!is_valid_fcm_token(&format!("{}../evil", "a".repeat(40))));
        assert!(!is_valid_fcm_token(&format!("{} space", "a".repeat(40))));

        assert_eq!(
            register_token_for_platform(&tmp, valid_fcm, Some("fcm")),
            Ok("fcm")
        );
        // Re-registering deduplicates
        assert_eq!(
            register_token_for_platform(&tmp, valid_fcm, Some("android")),
            Ok("fcm")
        );
        // Unsupported platform rejected
        assert!(register_token_for_platform(&tmp, valid_fcm, Some("webpush")).is_err());

        let records = load_records(&tmp);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].platform, "fcm");
        assert_eq!(records[0].token, valid_fcm);

        // Pruning removes stale tokens cleanly
        let mut stale = HashSet::new();
        stale.insert(valid_fcm.to_string());
        prune_tokens_sync(&tmp, &stale);
        assert!(load_records(&tmp).is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn register_token_rejects_invalid_and_caps_at_32() {
        let tmp = std::env::temp_dir().join(format!("modesty-push-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        assert!(!register_token(&tmp, "not-a-valid-token"));
        assert!(!register_token(&tmp, "../../etc/passwd"));
        assert!(!tokens_path(&tmp).exists());

        for i in 0..40u32 {
            let tok = format!("{:064x}", i + 1);
            assert!(register_token(&tmp, &tok));
        }
        // Re-registering an existing token deduplicates
        let tok_last = format!("{:064x}", 40u32);
        assert!(register_token(&tmp, &tok_last));

        let stored = load_records(&tmp);
        assert_eq!(stored.len(), MAX_PUSH_TOKENS);
        assert_eq!(stored.first().unwrap().token, format!("{:064x}", 9u32));
        assert_eq!(stored.last().unwrap().token, tok_last);
        assert_eq!(stored.last().unwrap().platform, "apns");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn legacy_vec_string_tokens_migrate_to_apns() {
        let tok = "0123456789abcdef".repeat(4);
        let legacy = serde_json::to_string(&vec![tok.clone()]).unwrap();
        let parsed = parse_records_text(&legacy);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].token, tok);
        assert_eq!(parsed[0].platform, "apns");
    }

    #[test]
    fn apns_400_invalid_token_reasons_are_pruned_but_other_failures_are_retained() {
        assert_eq!(
            classify_apns_response(reqwest::StatusCode::OK, r#"{"reason":"ok"}"#),
            ApnsSendOutcome::Success
        );
        assert_eq!(
            classify_apns_response(reqwest::StatusCode::GONE, r#"{"reason":"Unregistered"}"#),
            ApnsSendOutcome::PruneToken
        );
        assert_eq!(
            classify_apns_response(
                reqwest::StatusCode::BAD_REQUEST,
                r#"{"reason":"BadDeviceToken"}"#
            ),
            ApnsSendOutcome::PruneToken
        );
        assert_eq!(
            classify_apns_response(
                reqwest::StatusCode::BAD_REQUEST,
                r#"{"reason":"Unregistered"}"#
            ),
            ApnsSendOutcome::PruneToken
        );
        assert_eq!(
            classify_apns_response(
                reqwest::StatusCode::BAD_REQUEST,
                r#"{"reason":"DeviceTokenNotForTopic"}"#
            ),
            ApnsSendOutcome::PruneToken
        );
        // A generic 400/500 must NOT prune a healthy token; it enters cooldown instead.
        assert_eq!(
            classify_apns_response(
                reqwest::StatusCode::BAD_REQUEST,
                r#"{"reason":"BadCollapseId"}"#
            ),
            ApnsSendOutcome::Failure
        );
        assert_eq!(
            classify_apns_response(reqwest::StatusCode::INTERNAL_SERVER_ERROR, "oops"),
            ApnsSendOutcome::Failure
        );

        // End-to-end prune path through the token registry.
        let tmp = std::env::temp_dir().join(format!("modesty-apns-prune-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let tok = "ab".repeat(32);
        assert!(register_token(&tmp, &tok));
        let mut stale = HashSet::new();
        stale.insert(tok.clone());
        prune_tokens_sync(&tmp, &stale);
        assert!(load_records(&tmp).is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn push_failure_cooldown_backs_off_and_suppresses_repeated_attempts() {
        let mut tracker = PushCooldownTracker::default();
        let tok = "cd".repeat(32);
        let t0 = Instant::now();

        assert!(!tracker.is_cooling(&tok, t0));
        let d1 = tracker.record_failure(&tok, t0);
        assert_eq!(d1, Duration::from_secs(30));
        assert_eq!(tracker.consecutive_failures(&tok), 1);
        assert!(tracker.is_cooling(&tok, t0 + Duration::from_secs(29)));
        assert!(!tracker.is_cooling(&tok, t0 + Duration::from_secs(30)));

        let t1 = t0 + Duration::from_secs(30);
        let d2 = tracker.record_failure(&tok, t1);
        assert_eq!(d2, Duration::from_secs(60));
        assert_eq!(tracker.consecutive_failures(&tok), 2);
        assert!(tracker.is_cooling(&tok, t1 + Duration::from_secs(59)));

        // Backoff is capped so a dead endpoint does not overflow or sleep forever.
        let mut t = t1;
        for _ in 0..20 {
            t += tracker.record_failure(&tok, t);
        }
        let capped = tracker.record_failure(&tok, t);
        assert_eq!(capped, Duration::from_secs(PUSH_FAILURE_BACKOFF_MAX_SECS));

        // A successful send clears the failure state and lets the token through again.
        tracker.record_success(&tok);
        assert_eq!(tracker.consecutive_failures(&tok), 0);
        assert!(!tracker.is_cooling(&tok, t));
    }

    #[test]
    fn a_person_note_names_the_person_and_carries_no_text() {
        let note = PersonNote::Message {
            thread_id: "thr_1".to_string(),
        };
        let payload = person_note_payload("  Bob\n Miller ", "m1_bob", &note);
        assert_eq!(
            payload["aps"]["alert"]["body"],
            "New message from Bob Miller."
        );
        assert_eq!(payload["kind"], "peer_message");
        assert_eq!(payload["thread_id"], "thr_1");

        let long = person_note_payload(&"x".repeat(500), "m1_bob", &PersonNote::WantsToConnect);
        assert!(long.to_string().len() < 400);
        assert!(
            person_note_payload("\u{7}", "m1_bob", &PersonNote::Connected)
                .to_string()
                .contains("connected with Someone")
        );
        let project = person_note_payload(
            "Jeff",
            "m1_jeff",
            &PersonNote::Project {
                project_id: "p1".to_string(),
                title: "Kitchen".to_string(),
                alert: ProjectAlert::News {
                    name: "Sam".to_string(),
                },
            },
        );
        assert_eq!(project["aps"]["alert"]["body"], "Kitchen: news from Sam.");
        assert_eq!(project["project_id"], "p1");
        for (alert, words) in [
            (
                ProjectAlert::Tagged {
                    name: "Sam".to_string(),
                },
                "Kitchen: Sam tagged you.",
            ),
            (
                ProjectAlert::OnlyYou {
                    name: String::new(),
                },
                "Kitchen: someone asks something only you can answer.",
            ),
        ] {
            let note = PersonNote::Project {
                project_id: "p1".to_string(),
                title: "Kitchen".to_string(),
                alert,
            };
            let payload = person_note_payload("Jeff", "m1_jeff", &note);
            assert_eq!(payload["aps"]["alert"]["body"], words);
        }
    }
}
