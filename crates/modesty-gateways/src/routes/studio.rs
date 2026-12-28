use crate::*;
use anyhow::Result;
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    Json,
};
use modesty_core::{ModestyRuntime, NewSentinelCase, SentinelCase};
use modesty_effects::AuditVerifyReport;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Sovereign Studio APIs (Scopes, Audit Verify, Speculate,
// Ambient Sentinels, Morning Desk, Proposals, Static Modules)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct ScopeQuery {
    pub(crate) session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SetScopeReq {
    scope: Option<String>,
    session_id: Option<String>,
}

pub(crate) async fn api_scopes(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let file = rt.scopes();
    let active = rt.active_scope_name(q.session_id.as_deref()).await;
    let active_def = active
        .as_deref()
        .and_then(|name| file.get(name).cloned())
        .or_else(|| file.get("default").cloned());
    Json(json!({
        "active": active.unwrap_or_else(|| "default".to_string()),
        "active_definition": active_def,
        "scopes": file.list(),
    }))
}

pub(crate) async fn api_set_scope_active(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SetScopeReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let resolved = rt
        .set_active_scope(req.scope.as_deref(), req.session_id.as_deref())
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let active_name = resolved
        .as_ref()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "default".to_string());
    let def = resolved.or_else(|| rt.scopes().get("default").cloned());
    Ok(Json(json!({
        "ok": true,
        "active": active_name,
        "active_definition": def,
    })))
}

pub(crate) async fn api_audit_verify(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<AuditVerifyReport>, (StatusCode, String)> {
    let report = rt
        .effects
        .audit_verify()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(report))
}

// --- Pillar 3: Ambient Sentinels ---

#[derive(Debug, Deserialize)]
pub(crate) struct SentinelListQuery {
    status: Option<String>,
}

pub(crate) async fn api_sentinels_cases(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<SentinelListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cases = rt
        .list_sentinel_cases(q.status.as_deref())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    cases.truncate(500);
    let open_count = cases.iter().filter(|c| c.status == "open").count();
    Ok(Json(json!({
        "cases": cases,
        "open_count": open_count,
    })))
}

pub(crate) async fn api_webhook_sentinel(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(payload): Json<NewSentinelCase>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if payload.title.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "sentinel case requires a non-empty title".into(),
        ));
    }
    let (case, created) = rt
        .ingest_sentinel_case(payload)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let attention = if created && case.severity.eq_ignore_ascii_case("critical") {
        Some(
            crate::attention::dispatch_proactive_alert(
                &rt,
                &case.severity,
                modesty_core::DeliveryPolicy::UrgentIfCritical,
                &case.title,
                &case.summary,
                &case.issue_hash,
            )
            .await,
        )
    } else {
        None
    };
    Ok(Json(json!({
        "ok": true,
        "created": created,
        "case": case,
        "attention": attention,
    })))
}

pub(crate) async fn api_sentinels_stream(
    State(rt): State<Arc<ModestyRuntime>>,
) -> impl IntoResponse {
    let rx = rt.sentinel_tx.subscribe();
    let mut initial_cases: Vec<SentinelCase> =
        rt.list_sentinel_cases(None).await.unwrap_or_default();
    initial_cases.truncate(200);
    let stream =
        futures_util::stream::unfold((Some(initial_cases), rx), |(mut init, mut rx)| async move {
            if let Some(snapshot) = init.take() {
                let data = serde_json::to_string(&json!({
                    "event": "snapshot",
                    "cases": snapshot,
                }))
                .unwrap_or_else(|_| "{}".to_string());
                return Some((
                    Ok::<Event, Infallible>(Event::default().event("snapshot").data(data)),
                    (None, rx),
                ));
            }
            loop {
                match rx.recv().await {
                    Ok(case) => {
                        let data =
                            serde_json::to_string(&case).unwrap_or_else(|_| "{}".to_string());
                        return Some((
                            Ok::<Event, Infallible>(
                                Event::default().event("sentinel_case").data(data),
                            ),
                            (None, rx),
                        ));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse).into_response()
}

pub(crate) async fn api_sentinel_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let case = rt
        .resolve_sentinel_case(&id, "approved")
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "case": case })))
}

pub(crate) async fn api_sentinel_dismiss(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let case = rt
        .resolve_sentinel_case(&id, "dismissed")
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "case": case })))
}

// --- Static ES modules from desktop/renderer/modules/* ---

pub(crate) async fn api_static_module(Path(file): Path<String>) -> impl IntoResponse {
    // Strict allowlist: no slashes, no parent dir traversal, only .js/.mjs/.css
    let valid_name = !file.is_empty()
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && (file.ends_with(".js") || file.ends_with(".mjs") || file.ends_with(".css"));
    if !valid_name {
        return (
            StatusCode::BAD_REQUEST,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "invalid module name".to_string(),
        );
    }
    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let modules_root = std::path::Path::new(&repo_dir).join("desktop/renderer/modules");
    let full = modules_root.join(&file);
    let Ok(canon_root) = modules_root.canonicalize() else {
        return (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "module not found".to_string(),
        );
    };
    let Ok(canon_file) = full.canonicalize() else {
        return (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "module not found".to_string(),
        );
    };
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return (
            StatusCode::FORBIDDEN,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "forbidden module path".to_string(),
        );
    }
    match std::fs::read_to_string(&canon_file) {
        Ok(body) => {
            let mime = if file.ends_with(".css") {
                "text/css; charset=utf-8"
            } else {
                "application/javascript; charset=utf-8"
            };
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                body,
            )
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "module not found".to_string(),
        ),
    }
}

/// GET /api/goal?session_id=… — the goal of one chat. Apps from before goals belonged to a
/// chat name none; they get the latest goal of any chat.
pub(crate) async fn api_goal(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let found = match q.session_id.filter(|sid| !sid.is_empty()) {
        Some(sid) => rt.load_goal(&sid).map(|goal| (sid, goal)),
        None => rt.latest_goal(),
    };
    let (session_id, goal) = found.unzip();
    Json(json!({ "goal": goal, "session_id": session_id }))
}

/// POST /api/goal {session_id, action: "done" | "clear" | "watch_on" | "watch_off"} — close,
/// remove, or toggle watchstanding on a chat's goal without sending a message. Without a
/// `session_id` it takes the latest goal, unless several are active: which one is then a guess.
pub(crate) async fn api_goal_action(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    let session_id = match text("session_id") {
        Some(sid) => sid.to_string(),
        None => {
            let goals = rt.list_goals();
            if goals.iter().filter(|(_, g)| g.status == "active").count() > 1 {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({ "error": "several chats have a goal: name one with session_id" })),
                );
            }
            // An unknown chat has no goal, so every action below then answers `null`.
            rt.latest_goal().map(|(sid, _)| sid).unwrap_or_default()
        }
    };
    let goal = match text("action") {
        Some("done") => rt.close_goal(&session_id),
        Some("clear") => {
            rt.clear_goal(&session_id);
            None
        }
        Some("watch_on") => rt.set_goal_watch(&session_id, true),
        Some("watch_off") => rt.set_goal_watch(&session_id, false),
        _ => {
            return (
                StatusCode::OK,
                Json(json!({ "error": "expected action: done | clear | watch_on | watch_off" })),
            )
        }
    };
    (StatusCode::OK, Json(json!({ "goal": goal })))
}

pub(crate) async fn api_orders(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    Json(json!(rt.orders_snapshot()))
}

pub(crate) async fn api_orders_init(
    State(rt): State<Arc<ModestyRuntime>>,
) -> (StatusCode, Json<Value>) {
    match rt.init_default_orders_human_only() {
        Ok((created_md, created_toml)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "created_md": created_md,
                "created_toml": created_toml,
                "orders": rt.orders_snapshot(),
            })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

pub(crate) async fn api_orders_update(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Some(md) = body.get("orders_md").and_then(|v| v.as_str()) {
        if let Err(e) = rt.write_orders_md_human_only(md) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e.to_string() })),
            );
        }
    }
    if let Some(toml_text) = body.get("standing_orders_toml").and_then(|v| v.as_str()) {
        if let Err(e) = rt.write_standing_orders_human_only(toml_text) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e.to_string() })),
            );
        }
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "orders": rt.orders_snapshot() })),
    )
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct OpenLoopsQuery {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    sync: Option<bool>,
}

pub(crate) async fn api_open_loops(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<OpenLoopsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if q.sync.unwrap_or(false) {
        let _ = rt.sync_deterministic_open_loops().await;
    }
    let _ = rt.sessions.expire_stale_open_loops().await;
    let loops = rt
        .sessions
        .list_open_loops(q.scope.as_deref(), q.status.as_deref(), 100)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let open_count = loops.iter().filter(|l| l.status == "open").count();
    Ok(Json(json!({
        "loops": loops,
        "open_count": open_count,
    })))
}

pub(crate) async fn api_open_loop_create(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(payload): Json<modesty_core::NewOpenLoop>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (rec, created) = rt
        .sessions
        .upsert_open_loop(payload)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "created": created,
        "loop": rec,
    })))
}

pub(crate) async fn api_open_loop_resolve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let updated = rt
        .sessions
        .update_open_loop_status(&id, "resolved")
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("open loop not found: {id}")))?;
    Ok(Json(json!({ "ok": true, "loop": updated })))
}

pub(crate) async fn api_open_loop_dismiss(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let updated = rt
        .sessions
        .update_open_loop_status(&id, "dismissed")
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("open loop not found: {id}")))?;
    Ok(Json(json!({ "ok": true, "loop": updated })))
}

pub(crate) async fn api_sentinel_rule_unmute(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(rule_key): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let ok = rt
        .sessions
        .unmute_sentinel_rule(&rule_key)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": ok, "rule_key": rule_key })))
}

pub(crate) async fn api_watch_status(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    Json(json!(rt.watch_telemetry_snapshot()))
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct WatchTickReq {
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    order_id: Option<String>,
    #[serde(default)]
    skip_backend_probe: bool,
}

pub(crate) async fn api_watch_tick(
    State(rt): State<Arc<ModestyRuntime>>,
    body: Option<Json<WatchTickReq>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let report = rt
        .run_watch_tick(modesty_core::WatchTickOptions {
            dry_run: req.dry_run,
            force_order_id: req.order_id,
            max_temp_c: None,
            skip_backend_probe: req.skip_backend_probe,
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let attention = if report.urgent_recommended && !req.dry_run {
        let hash = report
            .sentinel_case_id
            .as_deref()
            .or(report.order_id.as_deref())
            .unwrap_or("watch-tick");
        Some(
            crate::attention::dispatch_proactive_alert(
                &rt,
                "critical",
                modesty_core::DeliveryPolicy::UrgentIfCritical,
                &report.outcome,
                &report.detail,
                hash,
            )
            .await,
        )
    } else {
        None
    };
    Ok(Json(json!({
        "ok": true,
        "report": report,
        "attention": attention,
    })))
}

pub(crate) async fn api_session_plan(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Value> {
    Json(json!({ "plan": rt.load_plan(&id) }))
}

pub(crate) async fn api_session_plan_step(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let n = body.get("step").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let status = body
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Some(mut plan) = rt.load_plan(&id) else {
        return Json(json!({ "error": "no plan in this session" }));
    };
    if n < 1
        || n > plan.steps.len()
        || !["pending", "active", "done", "skipped"].contains(&status.as_str())
    {
        return Json(json!({ "error": "invalid step or status", "plan": plan }));
    }
    plan.steps[n - 1].status = status;
    plan.updated_at = chrono::Utc::now().to_rfc3339();
    if plan
        .steps
        .iter()
        .all(|s| s.status == "done" || s.status == "skipped")
    {
        plan.mode = "done".to_string();
    }
    let _ = rt.save_plan(&id, &plan);
    let todos: Vec<modesty_core::TodoItem> = plan
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| modesty_core::TodoItem {
            id: (i + 1).to_string(),
            content: s.text.clone(),
            status: s.status.clone(),
        })
        .collect();
    let _ = rt.sessions.save_session_todos(&id, &todos).await;
    Json(json!({ "plan": plan }))
}
