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
use modesty_core::{
    ModestyRuntime, NewSentinelCase, SentinelCase, SpeculateEvent, SpeculateOptions, ThinkingLevel,
};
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

#[derive(Debug, Deserialize)]
pub(crate) struct SpeculateReq {
    session_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    k: Option<usize>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SpeculateApplyReq {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    repo_dir: Option<String>,
    diff: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    verified_pass: bool,
}

pub(crate) async fn api_speculate(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SpeculateReq>,
) -> impl IntoResponse {
    let prompt_text = req
        .message
        .or(req.prompt)
        .unwrap_or_default()
        .trim()
        .to_string();
    let k = req.k.unwrap_or(4);
    let sid = req.session_id.filter(|s| !s.trim().is_empty());
    let opts = SpeculateOptions {
        model: req.model.filter(|s| !s.trim().is_empty()),
        thinking_level: req
            .thinking_level
            .as_deref()
            .and_then(ThinkingLevel::parse_str),
        scope: req.scope.filter(|s| !s.trim().is_empty()),
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<SpeculateEvent>();
    let rt_clone = rt.clone();

    tokio::spawn(async move {
        let send_error = |tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>, msg: String| {
            let err_lane = modesty_core::SpeculateLaneResult {
                lane: 0,
                label: "Ghost A".to_string(),
                temperature: 0.0,
                status: "error".to_string(),
                verified_pass: false,
                score: -1000.0,
                tir_hops: 0,
                tir_errors: 1,
                decode_tok_s: 0.0,
                elapsed_ms: 0,
                content: String::new(),
                reasoning: String::new(),
                diff_preview: None,
                reason: msg,
            };
            let _ = tx.send(SpeculateEvent::SpeculateDone {
                winner_lane: 0,
                winner: err_lane.clone(),
                lanes: vec![err_lane],
                elapsed_ms: 0,
            });
        };

        if prompt_text.is_empty() {
            send_error(&tx, "prompt is empty".to_string());
            return;
        }
        if let Err(e) = rt_clone
            .speculate_k_branches_with_opts(sid.as_deref(), &prompt_text, k, opts, tx.clone())
            .await
        {
            send_error(&tx, e.to_string());
        }
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let ev_name = match &ev {
                SpeculateEvent::LaneStart { .. } => "lane_start",
                SpeculateEvent::LaneUpdate { .. } => "lane_update",
                SpeculateEvent::SpeculateDone { .. } => "speculate_done",
            };
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
            (
                Ok::<Event, Infallible>(Event::default().event(ev_name).data(data)),
                rx,
            )
        })
    });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse).into_response()
}

pub(crate) async fn api_speculate_apply(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SpeculateApplyReq>,
) -> impl IntoResponse {
    match rt
        .apply_speculate_branch(
            req.session_id.as_deref(),
            req.repo_dir.as_deref(),
            &req.diff,
            req.scope.as_deref(),
            req.verified_pass,
        )
        .await
    {
        Ok(res) => (StatusCode::OK, Json(json!(res))).into_response(),
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.to_ascii_lowercase().contains("scope") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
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

// --- Pillars 1 & 4: Co-Evolution Proposals ---

pub(crate) async fn api_proposals(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let proposals = rt.morning_desk_snapshot().proposals;
    let count = proposals.len();
    Json(json!({
        "proposals": proposals,
        "count": count,
    }))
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

pub(crate) async fn api_goal(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    Json(json!({ "goal": rt.load_goal() }))
}

/// POST /api/goal {action: "done" | "clear" | "watch_on" | "watch_off"} — close,
/// remove, or toggle watchstanding on the standing goal without going through a chat session.
pub(crate) async fn api_goal_action(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    match body.get("action").and_then(|v| v.as_str()) {
        Some("done") => Json(json!({ "goal": rt.close_goal() })),
        Some("clear") => {
            rt.clear_goal();
            Json(json!({ "goal": null }))
        }
        Some("watch_on") => Json(json!({ "goal": rt.set_goal_watch(true) })),
        Some("watch_off") => Json(json!({ "goal": rt.set_goal_watch(false) })),
        _ => Json(json!({ "error": "expected action: done | clear | watch_on | watch_off" })),
    }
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
