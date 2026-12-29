use crate::AppState;
use axum::{extract::State, http::StatusCode, Json};
use modesty_core::ModestyRuntime;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex as TokioMutex;
use tokio::task::JoinHandle;
use tracing::warn;

// ---------------------------------------------------------------------------
// Live Gateway Manager (Telegram, Discord, Twilio SMS)
// ---------------------------------------------------------------------------

pub(crate) const MAX_SMS_SESSIONS: usize = 256;

#[derive(Default)]
pub(crate) struct GatewayHandles {
    pub(crate) telegram: Option<JoinHandle<()>>,
    pub(crate) telegram_username: Option<String>,
    pub(crate) telegram_error: Option<String>,
    pub(crate) telegram_parse_mode: Option<String>,
    pub(crate) discord: Option<JoinHandle<()>>,
    pub(crate) rooms: Option<JoinHandle<()>>,
    pub(crate) sms_sessions: HashMap<String, (String, std::time::Instant)>,
}

impl GatewayHandles {
    pub(super) fn get_sms_session(&mut self, from: &str) -> Option<String> {
        if let Some((sid, ts)) = self.sms_sessions.get_mut(from) {
            *ts = std::time::Instant::now();
            return Some(sid.clone());
        }
        None
    }

    pub(super) fn set_sms_session(&mut self, from: String, sid: String) {
        if !self.sms_sessions.contains_key(&from) && self.sms_sessions.len() >= MAX_SMS_SESSIONS {
            if let Some(oldest) = self
                .sms_sessions
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.sms_sessions.remove(&oldest);
            }
        }
        self.sms_sessions
            .insert(from, (sid, std::time::Instant::now()));
    }
}

pub(crate) static GATEWAYS: OnceLock<TokioMutex<GatewayHandles>> = OnceLock::new();

pub(crate) fn gw_state() -> &'static TokioMutex<GatewayHandles> {
    GATEWAYS.get_or_init(|| TokioMutex::new(GatewayHandles::default()))
}

#[derive(Debug, Deserialize)]
pub(crate) struct TelegramConfigReq {
    #[serde(default)]
    bot_token: String,
    #[serde(default)]
    allowed_chat_ids: String,
    #[serde(default)]
    parse_mode: String,
    #[serde(default = "default_true_gw")]
    enable: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DiscordConfigReq {
    #[serde(default)]
    bot_token: String,
    #[serde(default)]
    channel_ids: String,
    #[serde(default)]
    allowed_user_ids: String,
    #[serde(default = "default_true_gw")]
    enable: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RoomsConfigReq {
    #[serde(default)]
    homeserver: String,
    #[serde(default)]
    access_token: String,
    /// The sign-in of the person at this desk, so the app can show the rooms and send
    /// as them. Left out or blank: the saved one stays.
    #[serde(default)]
    person_access_token: String,
    /// Left out or blank: the saved owner stays.
    #[serde(default)]
    owner: Option<String>,
    /// Left out: the saved list stays. Given, even empty: it replaces the list.
    #[serde(default)]
    allowed_users: Option<String>,
    #[serde(default = "default_true_gw")]
    enable: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SmsConfigReq {
    #[serde(default)]
    account_sid: String,
    #[serde(default)]
    auth_token: String,
    #[serde(default)]
    from_number: String,
    #[serde(default)]
    allowed_from: String,
}

pub(crate) fn default_true_gw() -> bool {
    true
}

pub(crate) fn parse_i64_csv(raw: &str) -> Vec<i64> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect()
}

pub(crate) fn parse_str_csv(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(crate) async fn api_gateways_status(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let vault = rt.vault.read().await;
    let tg_configured = vault.get_unscoped("telegram", "bot_token").is_some();
    let tg_allowed = vault
        .get_unscoped("telegram", "allowed_chats")
        .unwrap_or("")
        .to_string();
    let dc_configured = vault.get_unscoped("discord", "bot_token").is_some();
    let dc_channels = vault
        .get_unscoped("discord", "channel_ids")
        .unwrap_or("")
        .to_string();
    let dc_users = vault
        .get_unscoped("discord", "allowed_users")
        .unwrap_or("")
        .to_string();
    let rooms_configured = vault.get_unscoped("rooms", "access_token").is_some();
    let rooms_homeserver = vault
        .get_unscoped("rooms", "homeserver")
        .unwrap_or("")
        .to_string();
    let rooms_owner = vault
        .get_unscoped("rooms", "owner")
        .unwrap_or("")
        .to_string();
    let rooms_allowed = vault
        .get_unscoped("rooms", "allowed_users")
        .unwrap_or("")
        .to_string();
    let sms_configured = vault.get_unscoped("sms", "account_sid").is_some()
        || vault.get_unscoped("sms", "allowed_from").is_some();
    let sms_from = vault
        .get_unscoped("sms", "from_number")
        .unwrap_or("")
        .to_string();
    let sms_allowed = vault
        .get_unscoped("sms", "allowed_from")
        .unwrap_or("")
        .to_string();
    drop(vault);

    let g = gw_state().lock().await;
    let tg_running = g.telegram.as_ref().is_some_and(|h| !h.is_finished());
    let dc_running = g.discord.as_ref().is_some_and(|h| !h.is_finished());
    let rooms_running = g.rooms.as_ref().is_some_and(|h| !h.is_finished());

    Json(json!({
        "telegram": {
            "configured": tg_configured,
            "running": tg_running,
            "allowed_chat_ids": tg_allowed,
            "bot_username": g.telegram_username,
            "last_error": g.telegram_error,
            "parse_mode": g.telegram_parse_mode,
        },
        "discord": {
            "configured": dc_configured,
            "running": dc_running,
            "channel_ids": dc_channels,
            "allowed_user_ids": dc_users,
        },
        "rooms": {
            "configured": rooms_configured,
            "running": rooms_running,
            "homeserver": rooms_homeserver,
            "owner": rooms_owner,
            "allowed_users": rooms_allowed,
        },
        "sms": {
            "configured": sms_configured,
            "webhook_path": "/api/sms/twilio",
            "from_number": sms_from,
            "allowed_from": sms_allowed,
        }
    }))
}

/// Strip URLs and any `/bot<token>` credentials from a `reqwest::Error` before
/// logging or storing it in gateway status state.
pub(crate) fn sanitize_telegram_err(err: reqwest::Error) -> String {
    sanitize_telegram_text(&err.without_url().to_string())
}

pub(crate) fn sanitize_telegram_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("api.telegram.org/bot") {
        out.push_str(&rest[..pos]);
        out.push_str("api.telegram.org/bot[REDACTED]");
        let after = &rest[pos + "api.telegram.org/bot".len()..];
        if let Some(slash) =
            after.find(|c: char| c == '/' || c.is_whitespace() || c == ')' || c == '"')
        {
            rest = &after[slash..];
        } else {
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

pub(crate) async fn validate_telegram_token(bot_token: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(sanitize_telegram_err)?;
    let base = format!("https://api.telegram.org/bot{bot_token}");
    let resp = client
        .get(format!("{base}/getMe"))
        .send()
        .await
        .map_err(|e| {
            format!(
                "network error reaching api.telegram.org: {}",
                sanitize_telegram_err(e)
            )
        })?;
    let status = resp.status();
    let body: Value = resp.json().await.map_err(|e| {
        format!(
            "invalid JSON from Telegram ({status}): {}",
            sanitize_telegram_err(e)
        )
    })?;
    if body["ok"].as_bool() != Some(true) {
        let desc = body["description"]
            .as_str()
            .unwrap_or("unknown Telegram API error");
        return Err(format!("Telegram rejected token ({status}): {desc}"));
    }
    let uname = body["result"]["username"]
        .as_str()
        .unwrap_or("bot")
        .to_string();
    // Clear any stale webhook so getUpdates long-polling doesn't fail with 409
    let _ = client
        .post(format!("{base}/deleteWebhook"))
        .json(&json!({"drop_pending_updates": false}))
        .send()
        .await;
    Ok(uname)
}

pub(crate) async fn api_configure_telegram(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<TelegramConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let token_pair = {
        let mut vault = rt.vault.write().await;
        if !req.bot_token.trim().is_empty() {
            vault
                .set("telegram", "bot_token", req.bot_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("telegram", "allowed_chats", req.allowed_chat_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if !req.parse_mode.trim().is_empty() {
            vault
                .set("telegram", "parse_mode", req.parse_mode.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        let parse_mode = vault
            .get_unscoped("telegram", "parse_mode")
            .map(|s| s.to_string());
        let token = vault
            .get_unscoped("telegram", "bot_token")
            .map(|s| s.to_string());
        (token, parse_mode)
    };
    let (token, parse_mode) = token_pair;
    rt.sync_redactor().await;

    {
        let mut g = gw_state().lock().await;
        if let Some(old) = g.telegram.take() {
            old.abort();
        }
        g.telegram_error = None;
        g.telegram_parse_mode = parse_mode.clone();
        if !req.enable {
            g.telegram_username = None;
            return Ok(Json(
                json!({"ok": true, "running": false, "parse_mode": parse_mode}),
            ));
        }
    }

    if let Some(tok) = token {
        match validate_telegram_token(&tok).await {
            Ok(uname) => {
                let allowed = parse_i64_csv(&req.allowed_chat_ids);
                let rt_clone = rt.clone();
                let mut g = gw_state().lock().await;
                g.telegram_username = Some(uname.clone());
                g.telegram_error = None;
                g.telegram = Some(tokio::spawn(async move {
                    if let Err(e) = run_telegram_gateway(rt_clone, tok, allowed).await {
                        warn!("telegram gateway exited: {e}");
                    }
                }));
                Ok(Json(json!({
                    "ok": true,
                    "running": true,
                    "bot_username": uname,
                    "parse_mode": parse_mode,
                })))
            }
            Err(err) => {
                let mut g = gw_state().lock().await;
                g.telegram_username = None;
                g.telegram_error = Some(err.clone());
                Ok(Json(json!({
                    "ok": false,
                    "running": false,
                    "error": err,
                })))
            }
        }
    } else {
        Ok(Json(json!({
            "ok": false,
            "running": false,
            "error": "No bot token provided or saved in vault yet.",
        })))
    }
}

pub(crate) async fn api_configure_discord(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<DiscordConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let token = {
        let mut vault = rt.vault.write().await;
        if !req.bot_token.trim().is_empty() {
            vault
                .set("discord", "bot_token", req.bot_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("discord", "channel_ids", req.channel_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        vault
            .set("discord", "allowed_users", req.allowed_user_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        vault
            .get_unscoped("discord", "bot_token")
            .map(|s| s.to_string())
    };
    rt.sync_redactor().await;

    let mut g = gw_state().lock().await;
    if let Some(old) = g.discord.take() {
        old.abort();
    }
    let mut started = false;
    let mut error = None;
    if req.enable {
        let channels = parse_str_csv(&req.channel_ids);
        let allowed_users = parse_str_csv(&req.allowed_user_ids);
        if allowed_users.is_empty() {
            error = Some(DISCORD_NEEDS_ALLOWED_USERS);
        } else if let Some(tok) = token {
            if !channels.is_empty() {
                let rt_clone = rt.clone();
                g.discord = Some(tokio::spawn(async move {
                    if let Err(e) =
                        run_discord_gateway(rt_clone, tok, channels, allowed_users).await
                    {
                        warn!("discord gateway exited: {e}");
                    }
                }));
                started = true;
            }
        }
    }
    Ok(Json(
        json!({"ok": true, "running": started, "error": error}),
    ))
}

pub(crate) async fn api_configure_sms(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SmsConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    {
        let mut vault = rt.vault.write().await;
        if !req.account_sid.trim().is_empty() {
            vault
                .set("sms", "account_sid", req.account_sid.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        if !req.auth_token.trim().is_empty() {
            vault
                .set("sms", "auth_token", req.auth_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        if !req.from_number.trim().is_empty() {
            vault
                .set("sms", "from_number", req.from_number.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("sms", "allowed_from", req.allowed_from.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    rt.sync_redactor().await;
    let warning = parse_str_csv(&req.allowed_from)
        .is_empty()
        .then_some(SMS_NEEDS_ALLOWED_SENDERS);
    Ok(Json(
        json!({"ok": true, "webhook_path": "/api/sms/twilio", "warning": warning}),
    ))
}

/// Save the rooms settings in the vault and (re)start the rooms gateway.
pub(crate) async fn api_configure_rooms(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<RoomsConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let err = |e: anyhow::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    if !req.homeserver.trim().is_empty() && !rooms_homeserver_ok(&req.homeserver) {
        return Err((
            StatusCode::BAD_REQUEST,
            "the rooms server address must be https".to_string(),
        ));
    }
    let (token, homeserver, owner, allowed_users) = {
        let mut vault = rt.vault.write().await;
        if !req.access_token.trim().is_empty() {
            vault
                .set("rooms", "access_token", req.access_token.trim())
                .map_err(|e| err(e.into()))?;
        }
        if !req.person_access_token.trim().is_empty() {
            vault
                .set(
                    "rooms",
                    "person_access_token",
                    req.person_access_token.trim(),
                )
                .map_err(|e| err(e.into()))?;
        }
        if !req.homeserver.trim().is_empty() {
            vault
                .set("rooms", "homeserver", req.homeserver.trim())
                .map_err(|e| err(e.into()))?;
        }
        if let Some(owner) = req.owner.as_deref().map(str::trim) {
            if !owner.is_empty() {
                vault
                    .set("rooms", "owner", owner)
                    .map_err(|e| err(e.into()))?;
            }
        }
        if let Some(allowed) = req.allowed_users.as_deref() {
            vault
                .set("rooms", "allowed_users", allowed.trim())
                .map_err(|e| err(e.into()))?;
        }
        (
            vault
                .get_unscoped("rooms", "access_token")
                .map(|s| s.to_string()),
            vault
                .get_unscoped("rooms", "homeserver")
                .map(|s| s.to_string()),
            vault
                .get_unscoped("rooms", "owner")
                .unwrap_or("")
                .trim()
                .to_string(),
            vault
                .get_unscoped("rooms", "allowed_users")
                .unwrap_or("")
                .to_string(),
        )
    };
    rt.sync_redactor().await;

    let mut g = gw_state().lock().await;
    if let Some(old) = g.rooms.take() {
        old.abort();
    }
    let mut started = false;
    let mut error = None;
    if req.enable {
        if owner.is_empty() {
            error = Some(ROOMS_NEEDS_OWNER);
        } else if let (Some(tok), Some(hs)) = (token, homeserver) {
            let allowed = parse_str_csv(&allowed_users);
            let rt_clone = rt.clone();
            g.rooms = Some(tokio::spawn(async move {
                if let Err(e) = run_rooms_gateway(rt_clone, hs, tok, owner, allowed).await {
                    warn!("rooms gateway exited: {e}");
                }
            }));
            started = true;
        }
    }
    Ok(Json(
        json!({"ok": true, "running": started, "error": error}),
    ))
}

mod bot;
mod discord;
mod format;
mod rooms;
mod rooms_view;
mod sms;

pub use bot::run_telegram_gateway;
#[cfg(test)]
pub(crate) use bot::{handle_telegram_update, telegram_file_url};
pub use discord::run_discord_gateway;
#[cfg(test)]
pub(crate) use discord::{discord_message_tags_bot, strip_discord_bot_mentions};
pub use rooms::run_rooms_gateway;
pub(crate) use rooms::{api_rooms_approval_decide, api_rooms_request_decide, api_rooms_requests};
pub(crate) use rooms::{rooms_homeserver_ok, ROOMS_NEEDS_OWNER};
pub(crate) use rooms_view::{
    api_rooms_direct, api_rooms_list, api_rooms_messages, api_rooms_react, api_rooms_save,
    api_rooms_send, api_rooms_upload,
};
pub(crate) use sms::api_sms_twilio;

/// Auto-start any configured Telegram/Discord gateways stored in `vault.enc`.
pub async fn autostart_configured_gateways(runtime: Arc<ModestyRuntime>) {
    autostart_configured_gateways_with_state(AppState::new(runtime)).await;
}

/// Merge `config.toml` `telegram_allowed_chat_ids` with vault `telegram/allowed_chats`,
/// preserving first-seen order and deduplicating.
pub(crate) fn merge_allowed_chat_ids(
    config_ids: &[i64],
    vault_ids: impl IntoIterator<Item = i64>,
) -> Vec<i64> {
    let mut out = Vec::new();
    for id in config_ids.iter().copied().chain(vault_ids) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Telegram chat allowlist decision. Fails closed: an empty allowlist denies every chat.
pub(crate) fn telegram_chat_allowed(allowed: &[i64], chat_id: i64) -> bool {
    !allowed.is_empty() && allowed.contains(&chat_id)
}

/// Shown when Discord is turned on without an allowed-user list.
pub(crate) const DISCORD_NEEDS_ALLOWED_USERS: &str =
    "Add at least one allowed Discord user ID. Discord stays off while the list is blank.";

/// Discord author allowlist decision. Fails closed: an empty allowlist denies every author.
pub(crate) fn discord_user_allowed(allowed: &[String], author_id: &str) -> bool {
    !author_id.is_empty() && allowed.iter().any(|id| id == author_id)
}

/// Shown when SMS settings are saved without an allowed-sender list.
pub(crate) const SMS_NEEDS_ALLOWED_SENDERS: &str =
    "Add at least one allowed sender number. Texts are ignored while the list is blank.";

/// SMS sender allowlist decision. Fails closed: an empty allowlist denies every number.
pub(crate) fn sms_sender_allowed(allowed: &[String], from: &str) -> bool {
    !from.is_empty() && allowed.iter().any(|n| n == from)
}

pub async fn autostart_configured_gateways_with_state(state: AppState) {
    let runtime = state.runtime.clone();
    let config_allowed = runtime.config.telegram_allowed_chat_ids.clone();
    let (tg, dc, rooms_cfg) = {
        let vault = runtime.vault.read().await;
        let vault_allowed = parse_i64_csv(
            vault
                .get_unscoped("telegram", "allowed_chats")
                .unwrap_or(""),
        );
        let merged_allowed = merge_allowed_chat_ids(&config_allowed, vault_allowed);
        let tg = vault
            .get_unscoped("telegram", "bot_token")
            .map(|t| (t.to_string(), merged_allowed.clone()))
            .or_else(|| {
                std::env::var("TELEGRAM_BOT_TOKEN")
                    .ok()
                    .map(|tok| (tok, merged_allowed.clone()))
            });
        let dc = vault.get_unscoped("discord", "bot_token").map(|t| {
            (
                t.to_string(),
                parse_str_csv(vault.get_unscoped("discord", "channel_ids").unwrap_or("")),
                parse_str_csv(vault.get_unscoped("discord", "allowed_users").unwrap_or("")),
            )
        });
        let rooms_cfg = match (
            vault.get_unscoped("rooms", "access_token"),
            vault.get_unscoped("rooms", "homeserver"),
            vault.get_unscoped("rooms", "owner"),
        ) {
            (Some(tok), Some(hs), Some(owner)) if !owner.trim().is_empty() => Some((
                tok.to_string(),
                hs.to_string(),
                owner.trim().to_string(),
                parse_str_csv(vault.get_unscoped("rooms", "allowed_users").unwrap_or("")),
            )),
            _ => None,
        };
        (tg, dc, rooms_cfg)
    };
    let mut g = gw_state().lock().await;
    if let Some((tok, allowed)) = tg {
        if g.telegram.as_ref().is_none_or(|h| h.is_finished()) {
            let rt = runtime.clone();
            g.telegram = Some(tokio::spawn(async move {
                if let Err(e) = run_telegram_gateway(rt, tok, allowed).await {
                    warn!("telegram gateway exited: {e}");
                }
            }));
        }
    }
    if let Some((tok, channels, users)) = dc {
        if !channels.is_empty() && g.discord.as_ref().is_none_or(|h| h.is_finished()) {
            let rt = runtime.clone();
            g.discord = Some(tokio::spawn(async move {
                if let Err(e) = run_discord_gateway(rt, tok, channels, users).await {
                    warn!("discord gateway exited: {e}");
                }
            }));
        }
    }
    if let Some((tok, hs, owner, allowed)) = rooms_cfg {
        if g.rooms.as_ref().is_none_or(|h| h.is_finished()) {
            let rt = runtime.clone();
            g.rooms = Some(tokio::spawn(async move {
                if let Err(e) = run_rooms_gateway(rt, hs, tok, owner, allowed).await {
                    warn!("rooms gateway exited: {e}");
                }
            }));
        }
    }
    drop(g);
    state.peer_workers.ensure_peer_worker_started(runtime).await;
}

#[cfg(test)]
mod discord_allowlist_tests {
    use super::*;
    use modesty_core::ModestyConfig;

    #[test]
    fn discord_allowlist_fails_closed_when_empty() {
        assert!(!discord_user_allowed(&[], "111"));
        assert!(!discord_user_allowed(&[], ""));
    }

    #[test]
    fn discord_allowlist_allows_only_listed_users() {
        let allowed = parse_str_csv("111, 222");
        assert!(discord_user_allowed(&allowed, "111"));
        assert!(discord_user_allowed(&allowed, "222"));
        assert!(!discord_user_allowed(&allowed, "333"));
        assert!(!discord_user_allowed(&allowed, ""));
    }

    fn test_runtime(tag: &str) -> (std::path::PathBuf, Arc<ModestyRuntime>) {
        let dir = std::env::temp_dir().join(format!("modesty-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        (dir, rt)
    }

    /// The gateway returns before any network call when nobody is allowed.
    #[tokio::test]
    async fn discord_gateway_refuses_to_run_without_allowed_users() {
        let (dir, rt) = test_runtime("discord-run");
        let err = run_discord_gateway(rt, "unused".into(), vec!["1".into()], Vec::new())
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), DISCORD_NEEDS_ALLOWED_USERS);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Saving Discord settings with a blank list keeps the bridge off and says why.
    #[tokio::test]
    async fn configure_discord_with_blank_allowlist_stays_off() {
        let (dir, rt) = test_runtime("discord-cfg");
        for blank in ["", "  ", " , ,"] {
            let req: DiscordConfigReq = serde_json::from_value(json!({
                "bot_token": "test-token",
                "channel_ids": "1",
                "allowed_user_ids": blank,
                "enable": true,
            }))
            .unwrap();
            let Json(body) = api_configure_discord(State(rt.clone()), Json(req))
                .await
                .unwrap();
            assert_eq!(body["running"], false);
            assert_eq!(body["error"], DISCORD_NEEDS_ALLOWED_USERS);
        }
        assert!(gw_state().lock().await.discord.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod sms_allowlist_tests {
    use super::*;
    use axum::extract::Form;
    use axum::http::{HeaderMap, HeaderValue};
    use axum::response::IntoResponse;
    use modesty_core::ModestyConfig;
    use std::collections::BTreeMap;

    const EMPTY_TWIML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response></Response>";
    const WEBHOOK_URL: &str = "https://sms.example.test/api/sms/twilio";

    #[test]
    fn sms_allowlist_fails_closed_when_empty() {
        assert!(!sms_sender_allowed(&[], "+15550001111"));
        assert!(!sms_sender_allowed(&[], ""));
    }

    #[test]
    fn sms_allowlist_allows_only_listed_numbers() {
        let allowed = parse_str_csv("+15550001111, +15550002222");
        assert!(sms_sender_allowed(&allowed, "+15550001111"));
        assert!(sms_sender_allowed(&allowed, "+15550002222"));
        assert!(!sms_sender_allowed(&allowed, "+15550003333"));
        assert!(!sms_sender_allowed(&allowed, ""));
    }

    fn test_runtime(tag: &str) -> (std::path::PathBuf, Arc<ModestyRuntime>) {
        let dir = std::env::temp_dir().join(format!("modesty-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        (dir, rt)
    }

    async fn save_sms(rt: &Arc<ModestyRuntime>, allowed_from: &str) -> Value {
        let req: SmsConfigReq = serde_json::from_value(json!({
            "account_sid": "ACtest",
            "auth_token": "test-auth-token",
            "from_number": "+15550009999",
            "allowed_from": allowed_from,
        }))
        .unwrap();
        let Json(body) = api_configure_sms(State(rt.clone()), Json(req))
            .await
            .unwrap();
        body
    }

    /// A correctly signed text, as Twilio would deliver it.
    async fn signed_text(rt: &Arc<ModestyRuntime>, from: &str, text: &str) -> String {
        let mut params = BTreeMap::new();
        params.insert("From".to_string(), from.to_string());
        params.insert("Body".to_string(), text.to_string());
        params.insert(
            "MessageSid".to_string(),
            format!("SM{}", uuid::Uuid::new_v4().simple()),
        );
        let sig = crate::compute_twilio_signature("test-auth-token", WEBHOOK_URL, &params);
        let mut headers = HeaderMap::new();
        headers.insert("x-twilio-signature", HeaderValue::from_str(&sig).unwrap());
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        headers.insert("host", HeaderValue::from_static("sms.example.test"));
        let resp = api_sms_twilio(
            State(rt.clone()),
            headers,
            "/api/sms/twilio".parse().unwrap(),
            Form(params),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    /// Saving SMS settings with a blank list says texts will be ignored.
    #[tokio::test]
    async fn configure_sms_with_blank_allowlist_warns() {
        let (dir, rt) = test_runtime("sms-cfg");
        for blank in ["", "  ", " , ,"] {
            let body = save_sms(&rt, blank).await;
            assert_eq!(body["ok"], true);
            assert_eq!(body["warning"], SMS_NEEDS_ALLOWED_SENDERS);
        }
        let body = save_sms(&rt, "+15550001111").await;
        assert!(body["warning"].is_null());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// With a blank list, a signed text gets an empty reply and runs nothing.
    #[tokio::test]
    async fn signed_text_is_ignored_while_allowlist_is_blank() {
        let (dir, rt) = test_runtime("sms-blank");
        save_sms(&rt, "").await;
        for text in ["/rsi", "/new", "approve abc"] {
            assert_eq!(signed_text(&rt, "+15550001111", text).await, EMPTY_TWIML);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Only a listed number is answered.
    #[tokio::test]
    async fn signed_text_is_answered_only_for_listed_numbers() {
        let (dir, rt) = test_runtime("sms-listed");
        save_sms(&rt, "+15550001111").await;
        assert_eq!(signed_text(&rt, "+15550003333", "/rsi").await, EMPTY_TWIML);
        let reply = signed_text(&rt, "+15550001111", "/rsi").await;
        assert!(reply.contains("<Message>Modesty RSI:"), "{reply}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
