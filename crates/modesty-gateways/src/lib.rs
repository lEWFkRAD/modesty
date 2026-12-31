//! Modesty gateways: embedded Web UI + Axum HTTP/SSE/Webhook API + Telegram/Discord gateways.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    routing::{delete, get, patch, post},
    Router,
};
use modesty_core::ModestyRuntime;
use tracing::info;

mod abilities;
mod attachments;
pub mod attention;
mod auth;
#[cfg(test)]
mod auth_gate_tests;
mod client_conn;
mod connectors;
mod doc_reader;
mod excel;
mod main_home;
#[cfg(test)]
mod main_home_tests;
mod oauth;
mod openrouter_connect;
pub mod peers;
pub mod peers_worker;
pub mod people;
pub mod pro_billing;
pub mod pro_connectors;
pub mod pro_hosting;
mod project_work;
mod push;
mod routes;
mod sse_coalesce;
pub mod team_link;
mod telegram;
pub mod tunnel;
pub mod tunnel_cloudflare;
pub mod tunnel_relay;
mod voice_stream;
mod web;

#[cfg(test)]
mod tests;

pub use connectors::resolve_python_binary;
pub use oauth::refresh_expiring_oauth_plugins;
pub use telegram::{
    autostart_configured_gateways, autostart_configured_gateways_with_state, run_discord_gateway,
    run_rooms_gateway, run_telegram_gateway,
};

/// Build a `reqwest::Client` with explicit connect/request timeouts and optional
/// redirect suppression. Preserves each caller's exact timeout and redirect policy.
pub(crate) fn build_http_client(
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
    no_redirect: bool,
) -> reqwest::Client {
    let mut builder = reqwest::Client::builder();
    if let Some(ct) = connect_timeout {
        builder = builder.connect_timeout(ct);
    }
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    if no_redirect {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

pub(crate) use attachments::{
    api_add_to_turn, api_cancel_session_turn, api_chat, api_push_register, decode_upload_b64,
    spawn_bounded_event_bridge, sse_payload_stream_bounded, sse_response_headers,
    SSE_CHANNEL_CAPACITY,
};
pub(crate) use auth::{
    api_approvals, api_audit, api_auth_check, api_auth_login, api_auth_logout, api_decide,
    api_feedback, api_rsi, api_webhook, compute_twilio_signature, constant_time_eq,
    csrf_origin_guard, host_header_guard, is_public_host, load_gateway_token,
    public_host_token_gate, security_headers_middleware,
};
pub(crate) use routes::{
    artifacts::api_artifacts,
    core_api::{
        api_archive_session, api_archived_sessions, api_branch_session, api_create_session,
        api_delete_session, api_get_memory, api_get_settings, api_main_session, api_messages,
        api_plugins, api_rename_session, api_rsi_export, api_save_memory, api_save_settings,
        api_secrets_delete, api_secrets_list, api_secrets_set, api_sessions, api_set_auto_approve,
        read_git_short_rev,
    },
    harness::{
        api_subagent_control, api_subagent_detail, api_subagent_steer, api_subagents_list,
        api_subagents_spawn, api_task_kill, api_task_output, api_task_send, api_tasks_list,
        AskResolveRequest,
    },
    openai::{api_oneshot, api_openai_chat_completions, api_openai_models},
    preview::{
        api_ask_resolve, api_build_watch_proxy_get, api_build_watch_proxy_post,
        api_build_watch_root_get, api_build_watch_root_redirect, api_build_watch_start,
        api_checkpoint_restore, api_checkpoints_list, api_file, api_job_approve, api_job_control,
        api_job_deny, api_job_detail, api_jobs_list, api_preview_panels, api_raw,
        api_subagent_stream, api_todos_get, forward_build_watch_draft,
        sanitize_content_disposition_filename,
    },
    sites::{
        api_sites_adopt, api_sites_create, api_sites_delete, api_sites_get, api_sites_list,
        api_sites_logs, api_sites_restart, api_sites_start, api_sites_stop, api_sites_update,
    },
    studio::{
        api_audit_verify, api_goal, api_goal_action, api_open_loop_create, api_open_loop_dismiss,
        api_open_loop_resolve, api_open_loops, api_orders, api_orders_init, api_orders_update,
        api_scopes, api_sentinel_approve, api_sentinel_dismiss, api_sentinel_rule_unmute,
        api_sentinels_cases, api_sentinels_stream, api_session_plan, api_session_plan_step,
        api_set_scope_active, api_static_module, api_watch_status, api_watch_tick,
        api_webhook_sentinel, ScopeQuery,
    },
    themes::{
        api_themes_delete, api_themes_export_omarchy, api_themes_get, api_themes_list,
        api_themes_push, api_themes_pushed, api_themes_qr_svg, api_themes_save,
        api_themes_share_page,
    },
    updates::{
        api_updates_check, api_updates_download, api_updates_manifest, api_updates_publish,
        api_updates_release, api_updates_upload,
    },
};
pub(crate) use telegram::{
    api_configure_discord, api_configure_rooms, api_configure_sms, api_configure_telegram,
    api_gateways_status, api_rooms_approval_decide, api_rooms_direct, api_rooms_list,
    api_rooms_messages, api_rooms_react, api_rooms_request_decide, api_rooms_requests,
    api_rooms_save, api_rooms_send, api_rooms_upload, api_sms_twilio, gw_state,
};
pub(crate) use web::{
    api_decide_stream, api_health, api_icon_dark_png, api_icon_light_png, api_icon_png,
    api_icon_svg, api_manifest, api_models, api_nous_usage, api_pairing, api_pairing_svg,
    api_personas, api_senses, api_set_model, api_status, api_sw_js, api_toggle_favorite_model,
    api_voice_status, api_voice_stt, api_voice_tts, api_voice_voices, extract_session_origin, root,
    AutoApproveReq, ChatRequest, CreateSessionReq, DecideRequest, FeedbackRequest, SecretSetReq,
    SessionCreated, SessionQuery, UploadedFile, WebhookRequest,
};

#[cfg(test)]
pub(crate) use attachments::persist_uploaded_attachments;
#[cfg(test)]
pub(crate) use auth::{extract_query_token, hmac_sha1, normalize_host, AUTH_RATE_PER_KEY_MAX};
#[cfg(test)]
pub(crate) use routes::{
    artifacts::{artifact_stable_id, collect_artifacts, extract_title_tag, ArtifactRecord},
    openai::{extract_openai_images, extract_openai_text, resolve_openai_scope_and_persona},
    preview::{
        normalize_build_watch_rel_path, parse_loopback_build_watch_url, strip_token_from_query,
    },
};
#[cfg(test)]
pub(crate) use telegram::{
    discord_message_tags_bot, handle_telegram_update, sanitize_telegram_text,
    strip_discord_bot_mentions, telegram_file_url,
};
#[cfg(test)]
pub(crate) use web::{
    nous_usage_response, read_process_memory_mib, read_system_memory_mib, sanitize_audio_mime,
};
/// Pre-gzipped self-contained mobile-first single-page PWA Web UI (zero CDN/build step).
pub const WEB_UI_HTML_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/web_ui.html.gz"));

/// Decompress `WEB_UI_HTML_GZ` into plain HTML (used for clients without gzip Accept-Encoding and tests).
pub fn web_ui_html() -> String {
    use std::io::Read;
    let mut dec = flate2::read::GzDecoder::new(WEB_UI_HTML_GZ);
    let mut out = String::new();
    let _ = dec.read_to_string(&mut out);
    out
}

/// Build the Modesty gateway router.
/// Shared Axum gateway application state owning runtime and per-gateway registries.
#[derive(Clone)]
pub struct AppState {
    pub runtime: Arc<ModestyRuntime>,
    pub peer_workers: Arc<peers_worker::PeerWorkerRegistry>,
    pub setup: Arc<routes::setup::SetupManager>,
    pub tunnel: Arc<tunnel::TunnelManager>,
    pub hosted_connectors: Arc<pro_connectors::HostedConnectorSupervisor>,
    pub pro_billing: Option<Arc<pro_billing::ProBillingManager>>,
    /// Where the Main chat lives, when that is not here.
    pub main_home: Option<Arc<main_home::MainHome>>,
}

impl AppState {
    pub fn new(runtime: Arc<ModestyRuntime>) -> Self {
        let tunnel_cfg = runtime.config.resolved_tunnel();
        let data_dir = runtime.data_dir_path();
        let main_home = runtime
            .config
            .main_home
            .as_ref()
            .and_then(|home| main_home::MainHome::from_config(home, data_dir.clone()));
        Self {
            runtime,
            peer_workers: Arc::new(peers_worker::PeerWorkerRegistry::new()),
            setup: Arc::new(routes::setup::SetupManager::new()),
            tunnel: Arc::new(tunnel::TunnelManager::from_config(tunnel_cfg, data_dir)),
            hosted_connectors: Arc::new(pro_connectors::HostedConnectorSupervisor::new()),
            pro_billing: None,
            main_home,
        }
    }

    pub fn with_pro_billing(mut self, billing: Arc<pro_billing::ProBillingManager>) -> Self {
        self.pro_billing = Some(billing);
        self
    }
}

impl axum::extract::FromRef<AppState> for Arc<ModestyRuntime> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.runtime)
    }
}

impl axum::extract::FromRef<AppState> for Option<Arc<main_home::MainHome>> {
    fn from_ref(state: &AppState) -> Self {
        state.main_home.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<peers_worker::PeerWorkerRegistry> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.peer_workers)
    }
}

impl axum::extract::FromRef<AppState> for Arc<routes::setup::SetupManager> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.setup)
    }
}

impl axum::extract::FromRef<AppState> for Arc<tunnel::TunnelManager> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.tunnel)
    }
}

pub fn build_router(runtime: Arc<ModestyRuntime>) -> Router {
    build_router_with_state(AppState::new(runtime))
}

/// Per-route body caps. The outer 160 MiB default stays for binary upload
/// routes (updates/desktop assets), while JSON and audio routes get tighter
/// caps so a single authenticated request cannot pin hundreds of MiB.
const JSON_BODY_LIMIT: usize = 1024 * 1024;
const CHAT_BODY_LIMIT: usize = 16 * 1024 * 1024;
const VOICE_STT_BODY_LIMIT: usize = 12 * 1024 * 1024;
const VOICE_TTS_BODY_LIMIT: usize = 1024 * 1024;
const DOC_READER_BODY_LIMIT: usize = 36 * 1024 * 1024;
const UPLOAD_BODY_LIMIT: usize = 160 * 1024 * 1024;

/// A file handed into a room: a little above the 48 MB a room takes.
const ROOM_FILE_BODY_LIMIT: usize = 50 * 1024 * 1024;

fn json_limited(
    route: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    route.layer(axum::extract::DefaultBodyLimit::max(JSON_BODY_LIMIT))
}

pub fn build_router_with_state(state: AppState) -> Router {
    let runtime = state.runtime.clone();
    Router::new()
        .route("/", get(root))
        .route("/manifest.webmanifest", get(api_manifest))
        .route("/icon-512.png", get(api_icon_png))
        .route("/icon-dark.png", get(api_icon_dark_png))
        .route("/icon-light.png", get(api_icon_light_png))
        .route("/apple-touch-icon.png", get(api_icon_png))
        .route("/icon.svg", get(api_icon_svg))
        .route("/sw.js", get(api_sw_js))
        .route("/modules/{file}", get(api_static_module))
        .route("/api/health", get(api_health))
        .route("/api/setup/status", get(routes::setup::api_setup_status))
        .route(
            "/api/setup/hardware",
            get(routes::setup::api_setup_hardware),
        )
        .route(
            "/api/setup/recommendations",
            get(routes::setup::api_setup_recommendations),
        )
        .route(
            "/api/setup/install",
            json_limited(post(routes::setup::api_setup_install)),
        )
        .route(
            "/api/setup/progress/{job_id}",
            get(routes::setup::api_setup_progress),
        )
        .route(
            "/api/setup/complete",
            json_limited(post(routes::setup::api_setup_complete)),
        )
        .route("/api/updates/manifest", get(api_updates_manifest))
        .route("/api/updates/check", get(api_updates_check))
        .route("/api/updates/release", get(api_updates_release))
        .route(
            "/api/updates/download/{platform}/{version}/{filename}",
            get(api_updates_download),
        )
        .route("/api/updates/publish", post(api_updates_publish))
        .route(
            "/api/updates/upload/{platform}/{version}/{filename}",
            axum::routing::put(api_updates_upload),
        )
        .route(
            "/api/client-diagnostics",
            post(routes::diagnostics::api_client_diagnostics),
        )
        .route("/api/pairing", get(api_pairing))
        .route("/api/pairing.svg", get(api_pairing_svg))
        .route(
            "/api/auth/login",
            post(api_auth_login).layer(axum::extract::DefaultBodyLimit::max(JSON_BODY_LIMIT)),
        )
        .route("/api/auth/logout", post(api_auth_logout))
        .route("/api/auth/check", get(api_auth_check))
        .route("/api/file", get(api_file))
        .route("/api/raw/{*rest}", get(api_raw))
        .route(
            "/api/goal",
            json_limited(get(api_goal).post(api_goal_action)),
        )
        .route(
            "/api/orders",
            json_limited(get(api_orders).put(api_orders_update)),
        )
        .route("/api/orders/init", json_limited(post(api_orders_init)))
        .route("/api/watch/status", get(api_watch_status))
        .route("/api/watch/tick", json_limited(post(api_watch_tick)))
        .route(
            "/api/loops",
            json_limited(get(api_open_loops).post(api_open_loop_create)),
        )
        .route(
            "/api/loops/{id}/resolve",
            json_limited(post(api_open_loop_resolve)),
        )
        .route(
            "/api/loops/{id}/dismiss",
            json_limited(post(api_open_loop_dismiss)),
        )
        .route(
            "/api/sentinels/rules/{rule_key}/unmute",
            json_limited(post(api_sentinel_rule_unmute)),
        )
        .route("/api/sessions/{id}/plan", get(api_session_plan))
        .route(
            "/api/sessions/{id}/plan/step",
            json_limited(post(api_session_plan_step)),
        )
        .route(
            "/api/voice/stt",
            post(api_voice_stt).layer(axum::extract::DefaultBodyLimit::max(VOICE_STT_BODY_LIMIT)),
        )
        .route(
            "/api/voice/tts",
            post(api_voice_tts).layer(axum::extract::DefaultBodyLimit::max(VOICE_TTS_BODY_LIMIT)),
        )
        .route(
            "/api/voice/tts/stream",
            post(voice_stream::api_voice_tts_stream)
                .layer(axum::extract::DefaultBodyLimit::max(VOICE_TTS_BODY_LIMIT)),
        )
        .route("/api/voice/stream", get(voice_stream::api_voice_stream_ws))
        .route("/api/voice/voices", get(api_voice_voices))
        .route("/api/voice/status", get(api_voice_status))
        .route(
            "/api/ghosthand/pointer",
            get(voice_stream::api_ghosthand_pointer_get)
                .post(voice_stream::api_ghosthand_pointer_post),
        )
        .route(
            "/api/ghosthand/intent",
            post(voice_stream::api_ghosthand_intent_post),
        )
        .route(
            "/api/ghosthand/prewarm",
            post(voice_stream::api_ghosthand_prewarm_post),
        )
        .route(
            "/api/ghosthand/sight/health",
            get(voice_stream::api_sight_health),
        )
        .route(
            "/api/ghosthand/sight/start",
            post(voice_stream::api_sight_start),
        )
        .route(
            "/api/ghosthand/sight/stop",
            post(voice_stream::api_sight_stop),
        )
        .route(
            "/api/ghosthand/sight/mode",
            post(voice_stream::api_sight_mode),
        )
        .route(
            "/api/ghosthand/sight/calibrate/point",
            post(voice_stream::api_sight_cal_point),
        )
        .route(
            "/api/ghosthand/sight/calibrate/solve",
            post(voice_stream::api_sight_cal_solve),
        )
        .route(
            "/api/ghosthand/sight/calibrate/reset",
            post(voice_stream::api_sight_cal_reset),
        )
        .route("/api/personas", get(api_personas))
        .route("/api/models", get(api_models))
        .route("/api/models/favorite", post(api_toggle_favorite_model))
        .route("/api/model/favorite", post(api_toggle_favorite_model))
        .route("/api/model", json_limited(post(api_set_model)))
        .route("/api/status", get(api_status))
        .route("/api/senses", get(api_senses))
        .route("/api/nous/usage", get(api_nous_usage))
        .route("/api/artifacts", get(api_artifacts))
        .route("/api/assets", get(routes::assets::api_assets_list))
        .route(
            "/api/assets/lookup",
            // An inline piece may be 2 MiB before JSON escaping.
            post(routes::assets::api_asset_lookup)
                .layer(axum::extract::DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .route(
            "/api/assets/{id}",
            json_limited(
                get(routes::assets::api_asset_get)
                    .patch(routes::assets::api_asset_patch)
                    .delete(routes::assets::api_asset_delete),
            ),
        )
        .route(
            "/api/assets/{id}/content",
            get(routes::assets::api_asset_content),
        )
        .route(
            "/api/assets/{id}/craft",
            get(routes::assets::api_asset_craft),
        )
        .route(
            "/api/assets/{id}/restore",
            json_limited(post(routes::assets::api_asset_restore)),
        )
        .route("/api/widgets", get(routes::widgets::api_widgets_list))
        .route(
            "/api/widgets/glance",
            get(routes::widgets::api_widgets_glance),
        )
        .route(
            "/api/widgets/read",
            json_limited(post(routes::widgets::api_widgets_read)),
        )
        .route(
            "/api/widgets/{id}/show",
            json_limited(post(routes::widgets::api_widget_show)),
        )
        .route(
            "/api/widgets/{id}/tap",
            json_limited(post(routes::widgets::api_widget_tap)),
        )
        .route("/api/sdoc", get(routes::sdoc::api_sdoc_list))
        .route(
            "/api/sdoc/render",
            json_limited(post(routes::sdoc::api_sdoc_render)),
        )
        .route("/api/sdoc/query", get(routes::sdoc::api_sdoc_query))
        .route(
            "/api/sdoc/digest",
            json_limited(post(routes::sdoc::api_sdoc_digest)),
        )
        .route("/tui", get(routes::tui::api_tui_page))
        .route("/api/tui/ws", get(routes::tui::api_tui_ws))
        .route("/api/scopes", get(api_scopes))
        .route("/api/scopes/active", post(api_set_scope_active))
        .route(
            "/api/sessions",
            json_limited(get(api_sessions).post(api_create_session)),
        )
        .route("/api/sessions/main", post(api_main_session))
        .route(
            "/api/sessions/{id}",
            json_limited(patch(api_rename_session).delete(api_delete_session)),
        )
        .route("/api/sessions/archived", get(api_archived_sessions))
        .route(
            "/api/sessions/{id}/archive",
            json_limited(post(api_archive_session)),
        )
        .route("/api/sessions/{id}/branch", post(api_branch_session))
        .route("/api/sessions/{id}/cancel", post(api_cancel_session_turn))
        .route(
            "/api/sessions/{id}/add",
            post(api_add_to_turn).layer(axum::extract::DefaultBodyLimit::max(CHAT_BODY_LIMIT)),
        )
        .route("/api/sessions/{id}/messages", get(api_messages))
        .route(
            "/api/sessions/{id}/messages/{message}/images/{index}",
            get(routes::transcript::api_message_image),
        )
        .route(
            "/api/chat",
            post(api_chat).layer(axum::extract::DefaultBodyLimit::max(CHAT_BODY_LIMIT)),
        )
        .route(
            "/api/push/register",
            post(api_push_register).layer(axum::extract::DefaultBodyLimit::max(JSON_BODY_LIMIT)),
        )
        .route(
            "/api/chat-stream",
            post(api_chat).layer(axum::extract::DefaultBodyLimit::max(CHAT_BODY_LIMIT)),
        )
        .route("/api/tasks", get(api_tasks_list))
        .route("/api/tasks/{id}/output", get(api_task_output))
        .route("/api/tasks/{id}/send", post(api_task_send))
        .route("/api/tasks/{id}/kill", post(api_task_kill))
        .route("/api/subagents", get(api_subagents_list))
        .route("/api/subagents/spawn", post(api_subagents_spawn))
        .route("/api/subagents/{id}", get(api_subagent_detail))
        .route("/api/subagents/{id}/stream", get(api_subagent_stream))
        .route("/api/subagents/{id}/steer", post(api_subagent_steer))
        .route("/api/subagents/{id}/control", post(api_subagent_control))
        .route("/api/preview-panels", get(api_preview_panels))
        .route("/api/sites", get(api_sites_list).post(api_sites_create))
        .route("/api/sites/adopt", post(api_sites_adopt))
        .route(
            "/api/sites/{id}",
            get(api_sites_get)
                .patch(api_sites_update)
                .delete(api_sites_delete),
        )
        .route("/api/sites/{id}/start", post(api_sites_start))
        .route("/api/sites/{id}/stop", post(api_sites_stop))
        .route("/api/sites/{id}/restart", post(api_sites_restart))
        .route("/api/sites/{id}/logs", get(api_sites_logs))
        .route("/api/build-watch-start", post(api_build_watch_start))
        .route("/api/build-watch", get(api_build_watch_root_redirect))
        .route("/api/build-watch/", get(api_build_watch_root_get))
        .route(
            "/api/build-watch/{*rest}",
            get(api_build_watch_proxy_get).post(api_build_watch_proxy_post),
        )
        .route("/api/jobs", get(api_jobs_list))
        .route("/api/jobs/{id}", get(api_job_detail))
        .route("/api/jobs/{id}/control", post(api_job_control))
        .route("/api/jobs/{id}/approve", post(api_job_approve))
        .route("/api/jobs/{id}/deny", post(api_job_deny))
        .route("/api/checkpoints/{session}", get(api_checkpoints_list))
        .route(
            "/api/checkpoints/{session}/{turn}/restore",
            post(api_checkpoint_restore),
        )
        .route("/api/ask/{id}", post(api_ask_resolve))
        .route("/api/todos/{session}", get(api_todos_get))
        .route("/api/approvals", get(api_approvals))
        .route("/api/approvals/{id}/decide", json_limited(post(api_decide)))
        .route(
            "/api/approvals/{id}/decide-stream",
            json_limited(post(api_decide_stream)),
        )
        .route(
            "/api/policy/auto-approve",
            json_limited(post(api_set_auto_approve)),
        )
        .route(
            "/api/settings",
            json_limited(get(api_get_settings).post(api_save_settings)),
        )
        .route(
            "/api/themes",
            json_limited(get(api_themes_list).post(api_themes_save)),
        )
        .route("/api/themes/push", json_limited(post(api_themes_push)))
        .route("/api/themes/pushed", get(api_themes_pushed))
        .route(
            "/api/themes/{id}",
            get(api_themes_get).delete(api_themes_delete),
        )
        .route("/api/themes/{id}/share", get(api_themes_share_page))
        .route("/api/themes/{id}/qr.svg", get(api_themes_qr_svg))
        .route(
            "/api/themes/{id}/omarchy",
            json_limited(post(api_themes_export_omarchy)),
        )
        .route(
            "/api/memory",
            json_limited(get(api_get_memory).post(api_save_memory)),
        )
        .route(
            "/api/memory/import",
            json_limited(post(abilities::api_memory_import)),
        )
        .route(
            "/api/memory/import/hermes",
            get(abilities::api_memory_import_hermes),
        )
        .route("/api/abilities", get(abilities::api_abilities))
        .route(
            "/api/abilities/web",
            json_limited(post(abilities::api_abilities_web)),
        )
        .route(
            "/api/abilities/web/try",
            post(abilities::api_abilities_web_try),
        )
        .route(
            "/api/abilities/web/key",
            json_limited(post(abilities::api_abilities_web_key)),
        )
        .route(
            "/api/abilities/browser",
            json_limited(post(abilities::api_abilities_browser)),
        )
        .route("/api/plugins", get(api_plugins))
        .route("/api/connectors", get(connectors::api_connectors_list))
        .route(
            "/api/connectors/install",
            post(connectors::api_connectors_install),
        )
        .route(
            "/api/connectors/reload-all",
            post(connectors::api_connectors_reload_all),
        )
        .route(
            "/api/connectors/oauth/start",
            post(oauth::api_connectors_oauth_start),
        )
        .route(
            "/api/connectors/oauth/callback",
            get(oauth::api_connectors_oauth_callback),
        )
        .route(
            "/api/connectors/oauth/status/{state}",
            get(oauth::api_connectors_oauth_status),
        )
        .route(
            "/api/routers/openrouter/connect",
            post(openrouter_connect::api_openrouter_connect),
        )
        .route(
            "/api/routers/openrouter/connect/{state}",
            get(openrouter_connect::api_openrouter_connect_status),
        )
        .route(
            "/api/routers/openrouter/finish",
            json_limited(post(openrouter_connect::api_openrouter_finish)),
        )
        .route(
            openrouter_connect::CALLBACK_PATH,
            get(openrouter_connect::api_openrouter_callback),
        )
        .route(
            "/api/pro/connectors/health",
            get(pro_connectors::api_pro_connectors_health),
        )
        .route(
            "/api/pro/connectors/{name}/refresh",
            json_limited(post(pro_connectors::api_pro_connector_refresh)),
        )
        .route(
            "/api/pro/activate",
            json_limited(post(pro_billing::api_pro_activate)),
        )
        .route(
            "/api/pro/billing/signup",
            json_limited(post(pro_billing::api_pro_billing_signup)),
        )
        .route(
            "/api/pro/billing/webhook",
            json_limited(post(pro_billing::api_pro_billing_webhook)),
        )
        .route(
            "/api/pro/billing/accounts/{customer_id}",
            get(pro_billing::api_pro_billing_account),
        )
        .route(
            "/api/connectors/github/import-gh",
            post(oauth::api_connectors_github_import_gh),
        )
        .route(
            "/api/connectors/{name}/refresh-token",
            post(oauth::api_connectors_oauth_refresh),
        )
        .route(
            "/api/connectors/{name}/test",
            post(connectors::api_connectors_test),
        )
        .route(
            "/api/connectors/{name}/tools",
            get(connectors::api_connectors_tools),
        )
        .route(
            "/api/connectors/{name}/call",
            post(connectors::api_connectors_call),
        )
        .route(
            "/api/connectors/{name}/toggle",
            post(connectors::api_connectors_toggle),
        )
        .route(
            "/api/connectors/{name}/reload",
            post(connectors::api_connectors_reload),
        )
        .route(
            "/api/connectors/{name}",
            delete(connectors::api_connectors_delete),
        )
        .route("/v1/models", get(api_openai_models))
        .route(
            "/v1/chat/completions",
            json_limited(post(api_openai_chat_completions)),
        )
        .route("/api/oneshot", json_limited(post(api_oneshot)))
        .route("/api/excel/health", get(excel::api_excel_health))
        .route("/api/excel/activity", get(excel::api_excel_activity))
        .route("/api/excel/cancel", post(excel::api_excel_cancel))
        .route("/api/excel/ingest", post(excel::api_excel_ingest))
        .route(
            "/api/doc-reader/status",
            get(doc_reader::api_doc_reader_status),
        )
        .route(
            "/api/doc-reader/upload",
            post(doc_reader::api_doc_reader_upload)
                .layer(axum::extract::DefaultBodyLimit::max(DOC_READER_BODY_LIMIT)),
        )
        .route(
            "/api/doc-reader/asset/{job_id}/{filename}",
            get(doc_reader::api_doc_reader_asset),
        )
        .route(
            "/api/doc-reader/cancel/{job_id}",
            post(doc_reader::api_doc_reader_cancel),
        )
        .route(
            "/api/secrets",
            json_limited(get(api_secrets_list).post(api_secrets_set)),
        )
        .route("/api/secrets/{scope}/{name}", delete(api_secrets_delete))
        .route("/api/audit", get(api_audit))
        .route("/api/audit/verify", post(api_audit_verify))
        .route("/api/sentinels/cases", get(api_sentinels_cases))
        .route("/api/sentinels/stream", get(api_sentinels_stream))
        .route(
            "/api/sentinels/cases/{id}/approve",
            post(api_sentinel_approve),
        )
        .route(
            "/api/sentinels/cases/{id}/dismiss",
            post(api_sentinel_dismiss),
        )
        .route("/api/rsi", get(api_rsi))
        .route("/api/rsi/feedback", json_limited(post(api_feedback)))
        .route("/api/rsi/export", post(api_rsi_export))
        .route("/api/webhook/sentinel", post(api_webhook_sentinel))
        .route("/api/webhook/{trigger}", post(api_webhook))
        .route("/api/gateways", get(api_gateways_status))
        .route("/api/gateways/telegram", post(api_configure_telegram))
        .route("/api/gateways/discord", post(api_configure_discord))
        .route("/api/gateways/rooms", post(api_configure_rooms))
        .route("/api/rooms", get(api_rooms_list))
        .route("/api/rooms/{id}/messages", get(api_rooms_messages))
        .route("/api/rooms/{id}/send", post(api_rooms_send))
        .route("/api/rooms/{id}/react", post(api_rooms_react))
        .route("/api/rooms/direct", post(api_rooms_direct))
        .route(
            "/api/rooms/media/upload",
            post(api_rooms_upload)
                .layer(axum::extract::DefaultBodyLimit::max(ROOM_FILE_BODY_LIMIT)),
        )
        .route("/api/rooms/media/save", post(api_rooms_save))
        .route("/api/rooms/requests", get(api_rooms_requests))
        .route(
            "/api/rooms/requests/{id}/decide",
            post(api_rooms_request_decide),
        )
        .route(
            "/api/rooms/approvals/{id}/decide",
            post(api_rooms_approval_decide),
        )
        .route("/api/gateways/sms", post(api_configure_sms))
        .route("/api/sms/twilio", post(api_sms_twilio))
        .route("/api/people", get(people::api_people))
        .route("/api/people/start", post(people::api_people_start))
        .route("/api/people/invite", get(people::api_people_invite))
        .route("/api/people/join", post(people::api_people_join))
        .route("/api/people/look", post(team_link::api_people_look))
        .route("/api/people/requests", get(people::api_people_requests))
        .route(
            "/api/people/blocked/{peer_id}",
            post(people::api_person_block),
        )
        .route(
            "/api/people/with/{peer_id}",
            get(people::api_person).post(people::api_person_send),
        )
        .route(
            "/api/people/with/{peer_id}/read",
            post(people::api_person_read),
        )
        .route(
            "/api/people/with/{peer_id}/pieces",
            post(people::api_person_piece),
        )
        .route("/api/people/projects", post(people::api_project_new))
        .route(
            "/api/people/projects/drafts/{event_id}",
            post(people::api_project_draft),
        )
        .route(
            "/api/people/projects/{project_id}",
            get(people::api_project),
        )
        .route(
            "/api/people/projects/{project_id}/messages",
            post(people::api_project_message),
        )
        .route(
            "/api/people/projects/{project_id}/todos",
            post(people::api_project_todo_new),
        )
        .route(
            "/api/people/projects/{project_id}/todos/{todo}",
            post(people::api_project_todo_set),
        )
        .route(
            "/api/people/projects/{project_id}/requests",
            post(people::api_project_ask),
        )
        .route(
            "/api/people/projects/{project_id}/requests/{request}",
            post(people::api_project_request_set),
        )
        .route(
            "/api/people/projects/{project_id}/pieces",
            post(people::api_project_piece),
        )
        .route(
            "/api/people/projects/{project_id}/read",
            post(people::api_project_read),
        )
        .route(
            "/api/people/projects/{project_id}/link",
            get(team_link::api_project_link).post(team_link::api_project_link_set),
        )
        .route(
            "/api/people/projects/{project_id}/knocks/{peer_id}",
            post(team_link::api_project_knock),
        )
        .route(
            "/api/people/projects/{project_id}/people/{peer_id}/remove",
            post(team_link::api_project_take_out),
        )
        .route(
            "/api/people/projects/{project_id}/invite",
            post(people::api_project_invite),
        )
        .route(
            "/api/people/projects/{project_id}/answer",
            post(people::api_project_answer),
        )
        .route(
            "/api/people/projects/{project_id}/leave",
            post(people::api_project_leave),
        )
        .route(
            "/api/people/projects/{project_id}/answers",
            post(people::api_project_answers),
        )
        .route(
            "/api/people/projects/{project_id}/work",
            post(project_work::api_work_begin),
        )
        .route(
            "/api/people/projects/{project_id}/work/{what}",
            post(project_work::api_work_do),
        )
        .route(
            "/api/people/projects/{project_id}/work/steps/{step_id}",
            post(project_work::api_work_step),
        )
        .route(
            "/api/people/projects/{project_id}/rename",
            post(people::api_project_rename),
        )
        .route("/api/peers/status", get(peers::api_peers_status))
        .route("/api/peers/config", post(peers::api_peers_configure))
        .route("/api/peers/card", get(peers::api_peers_card))
        .route("/api/peers/card.svg", get(peers::api_peers_card_svg))
        .route("/api/peers/drafts", get(peers::api_peers_drafts))
        .route("/api/peers/threads", get(peers::api_peers_threads))
        .route(
            "/api/peers/threads/{thread_id}/read",
            post(peers::api_peers_thread_read),
        )
        .route("/api/peers", get(peers::api_peers_list))
        .route("/api/peers/add", post(peers::api_peers_add))
        .route(
            "/api/peers/{peer_id}",
            patch(peers::api_peers_update).delete(peers::api_peers_delete),
        )
        .route(
            "/api/peers/{peer_id}/approve",
            post(peers::api_peers_approve),
        )
        .route(
            "/api/peers/{peer_id}/messages",
            get(peers::api_peers_messages),
        )
        .route("/api/peers/{peer_id}/send", post(peers::api_peers_send))
        .route(
            "/api/peers/messages/{msg_id}/approve",
            post(peers::api_peers_message_approve),
        )
        .route(
            "/api/peers/messages/{msg_id}/reject",
            post(peers::api_peers_message_reject),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            main_home::main_home_gate,
        ))
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            extension_gate,
        ))
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            extension_gate,
        ))
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            csrf_origin_guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            public_host_token_gate,
        ))
        .layer(axum::middleware::from_fn(host_header_guard))
        .layer(axum::middleware::from_fn(security_headers_middleware))
        .layer(axum::extract::DefaultBodyLimit::max(UPLOAD_BODY_LIMIT))
        .with_state(state)
}

async fn extension_gate(
    axum::extract::State(rt): axum::extract::State<Arc<ModestyRuntime>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, axum::http::StatusCode> {
    let controls = &rt.config.extension_controls;
    let path = req.uri().path();
    let enabled = match path.strip_prefix("/api/").and_then(|p| p.split('/').next()) {
        Some("sites") => controls.sites_enabled,
        Some("peers" | "people") => controls.peers_enabled,
        Some("orders" | "watch" | "loops" | "sentinels") => controls.proactivity_enabled,
        _ if path == "/api/webhook/sentinel" => controls.proactivity_enabled,
        _ => true,
    };
    if !enabled {
        return Err(axum::http::StatusCode::FORBIDDEN);
    }
    Ok(next.run(req).await)
}

/// Serve the web UI + API on `bind_addr`.
pub async fn serve_web(runtime: Arc<ModestyRuntime>, bind_addr: &str) -> Result<()> {
    let state = AppState::new(runtime.clone());
    autostart_configured_gateways_with_state(state.clone()).await;
    tokio::spawn(modesty_core::project_work::run(runtime.clone()));
    tokio::spawn(modesty_core::runtime::widget_lookup::keep_widgets_fresh(
        runtime.clone(),
    ));
    tokio::spawn(
        state
            .setup
            .engine
            .clone()
            .keep_managed_engine_running(runtime.clone()),
    );
    let sites_boot_rt = runtime.clone();
    tokio::spawn(async move {
        if !sites_boot_rt.config.extension_controls.sites_enabled {
            return;
        }
        let policy = sites_boot_rt.effects.policy();
        let revived = sites_boot_rt.sites.start_auto_sites(&policy).await;
        // A command site approved once re-runs at every gateway boot. Record
        // each revival in the audit log, with the command being revived, so
        // the persistence is visible rather than silent.
        for (site_id, command) in revived {
            sites_boot_rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_autostart",
                &format!("Auto-started supervised Tailscale site {site_id} at gateway boot"),
                "auto_start",
                true,
                &format!("command={command}"),
            );
        }
    });
    // Periodically refresh expiring OAuth connector tokens so multi-day uptimes never hit
    // stale 401 access tokens.
    let oauth_rt = runtime.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await; // skip immediate tick (startup already refreshes)
        loop {
            ticker.tick().await;
            let _ = oauth::refresh_expiring_oauth_plugins(&oauth_rt, true).await;
        }
    });
    // Opt-in in-daemon Watchstander loop: inactive unless `defaults.daemon_watch_enabled = true`
    // in `standing-orders.toml`. Uses the same fenced `watch.lease`, interactive yield, GPU
    // thermal guard, daily budget cap, and Attention Router as `modesty watch tick`.
    let watch_rt = runtime.clone();
    tokio::spawn(async move {
        if !watch_rt.config.extension_controls.proactivity_enabled {
            return;
        }
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await; // skip immediate boot tick
        loop {
            ticker.tick().await;
            let orders = watch_rt.load_orders_file();
            if orders.load_error.is_some() || !orders.defaults.daemon_watch_enabled {
                continue;
            }
            let interval_mins = orders.defaults.daemon_watch_interval_mins.clamp(5, 1440) as i64;
            let st = modesty_core::WatchBudgetState::load(&watch_rt.data_dir_path());
            let due = st
                .last_tick_at
                .as_deref()
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .map(|dt| {
                    (chrono::Utc::now() - dt.with_timezone(&chrono::Utc))
                        >= chrono::Duration::minutes(interval_mins)
                })
                .unwrap_or(true);
            if !due {
                continue;
            }
            if let Ok(report) = watch_rt
                .run_watch_tick(modesty_core::WatchTickOptions::default())
                .await
            {
                if report.urgent_recommended {
                    let hash = report
                        .sentinel_case_id
                        .as_deref()
                        .or(report.order_id.as_deref())
                        .unwrap_or("daemon-watch");
                    let _ = attention::dispatch_proactive_alert(
                        &watch_rt,
                        "critical",
                        modesty_core::DeliveryPolicy::UrgentIfCritical,
                        &report.outcome,
                        &report.detail,
                        hash,
                    )
                    .await;
                }
            }
        }
    });
    if runtime.config.relay_reports_db.is_some() {
        tokio::spawn(tell_about_reports(runtime.clone()));
    }
    let app = build_router_with_state(state.clone());
    // When running in Modesty Pro hosted mode, start the connector powering/refresh supervisor.
    state
        .hosted_connectors
        .clone()
        .spawn_background_loop(runtime.clone());
    // Start the configured zero-dependency gateway tunnel asynchronously in the background
    // so server startup never blocks or fails when MODESTY_OFFLINE=1 or the relay is unreachable.
    let tunnel_mgr = state.tunnel.clone();
    let tunnel_router = app.clone();
    let tunnel_data_dir = runtime.data_dir_path();
    tokio::spawn(async move {
        if let Err(err) = tunnel_mgr.start(tunnel_router, &tunnel_data_dir).await {
            tracing::warn!("gateway tunnel startup deferred: {err:#}");
        }
    });
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind {bind_addr}"))?;
    info!("Modesty web UI listening on http://{bind_addr}");
    announce_gateway_auth(&runtime);
    if let Some(note) = runtime
        .rsi
        .recording_stopped_note(runtime.config.rsi_enabled)
    {
        tracing::warn!("{note}");
    }
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<client_conn::ClientConn>(),
    )
    .with_graceful_shutdown(shutdown_signal());
    // A restart lets the running turns end. An open window keeps its streams connected, so
    // without the second arm the server would wait for those until systemd kills it.
    tokio::select! {
        done = server => done.context("web server error")?,
        () = async {
            shutdown_signal().await;
            wait_for_turns(&runtime).await;
            tokio::time::sleep(LAST_BYTES).await;
        } => {}
    }
    wait_for_turns(&runtime).await; // turns without a connection here, such as from Telegram
                                    // The server has stopped: terminate tunnel workers, supervised site processes, and
                                    // the local model server so they do not outlive the gateway.
    if let Err(err) = state.tunnel.stop().await {
        tracing::warn!("gateway tunnel shutdown error: {err:#}");
    }
    state.setup.engine.shut_down().await;
    runtime.sites.shutdown_all().await;
    Ok(())
}

/// Tells the owner when reports come in at the relay of this computer: the first one within a
/// minute, and what follows together, at most once an hour. Anybody can send a report, so this
/// must not become a way to fill the Main chat.
async fn tell_about_reports(rt: Arc<ModestyRuntime>) {
    const LOOK_EVERY: Duration = Duration::from_secs(60);
    const QUIET_AFTER_A_NOTICE: Duration = Duration::from_secs(3600);
    let mut failed = false;
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        match rt.tell_about_reports().await {
            Ok(Some(main)) => {
                push::notify_reports(rt.data_dir_path(), main).await;
                tokio::time::sleep(QUIET_AFTER_A_NOTICE).await;
            }
            Ok(None) => failed = false,
            Err(e) if !failed => {
                failed = true;
                tracing::warn!("cannot look for reports: {e:#}");
            }
            Err(_) => {}
        }
    }
}

/// Say at startup how strict the front door is, and catch the one setting that locks
/// everyone else out: `on` without a token to present.
fn announce_gateway_auth(rt: &ModestyRuntime) {
    let mode = rt.config.effective_gateway_auth();
    info!(gateway_auth = ?mode, "callers outside the public host");
    let data_dir = rt.data_dir_path();
    if mode == modesty_core::GatewayAuth::On && load_gateway_token(&data_dir).is_none() {
        tracing::error!(
            "gateway_auth is on, but {} is missing: only programs running as this account can \
             connect until it holds a token",
            data_dir.join("gateway_token").display()
        );
    }
}

/// How long running turns and subagents may take to end at a stop. systemd kills after 90 s.
const TURN_GRACE: Duration = Duration::from_secs(60);
/// For the last events of a turn to reach its window.
const LAST_BYTES: Duration = Duration::from_millis(500);

/// Waits until no turn or subagent runs, for at most [`TURN_GRACE`]. A second Ctrl-C or stop
/// signal ends the wait.
async fn wait_for_turns(rt: &ModestyRuntime) {
    let ended = async {
        let mut told = false;
        loop {
            let turns = rt.active_session_ids().len();
            let running = |s: &modesty_core::SubagentInfo| s.status == "running";
            let subagents = rt
                .subagents
                .list()
                .await
                .iter()
                .filter(|s| running(s))
                .count();
            if turns + subagents == 0 {
                return;
            }
            if !told {
                info!(turns, subagents, "stopping: running work may end first");
                told = true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::select! {
        done = tokio::time::timeout(TURN_GRACE, ended) => if done.is_err() {
            tracing::warn!("stopping although work still runs");
        },
        () = shutdown_signal() => {}
    }
}

/// Resolves when the process is asked to stop (Ctrl-C, or SIGTERM e.g. from a
/// systemd restart), so the gateway can shut down in an orderly way instead of
/// dying mid-flight.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
