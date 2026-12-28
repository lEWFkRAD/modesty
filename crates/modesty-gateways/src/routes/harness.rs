use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use modesty_core::{ModestyRuntime, SubagentInfo};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use crate::main_home::MainHome;

// ---------------------------------------------------------------------------
// Harness Ergonomics REST Routes (Tasks, Checkpoints, AskUser, Todos)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
pub(crate) struct AskResolveRequest {
    #[serde(default)]
    pub(crate) answer: String,
    #[serde(default)]
    pub(crate) selected: Vec<String>,
}

pub(crate) async fn api_tasks_list(
    State(rt): State<Arc<ModestyRuntime>>,
    State(main_home): State<Option<Arc<MainHome>>>,
) -> Json<Value> {
    let mut tasks: Vec<Value> = rt.list_bg_tasks().await.iter().map(|t| json!(t)).collect();
    if let Some(home) = &main_home {
        tasks.extend(home.tasks().await);
    }
    Json(json!({ "tasks": tasks }))
}

pub(crate) async fn api_task_output(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let tail = q
        .get("tail")
        .or_else(|| q.get("tail_lines"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(120)
        .clamp(1, 2000);
    match rt.read_bg_task_output(&id, tail).await {
        Ok(out) => (StatusCode::OK, Json(json!(out))).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_task_kill(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.kill_bg_task(&id).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "id": info.id, "status": info.status, "task": info })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct TaskSendBody {
    input: String,
}

pub(crate) async fn api_task_send(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<TaskSendBody>,
) -> impl IntoResponse {
    match rt.send_bg_task_input(&id, &body.input).await {
        Ok(msg) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "id": id, "message": msg })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct SubagentsListQuery {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    /// Comma-separated versions of the rows the caller already holds, in its
    /// order (empty on the first call). Present: reply with changes only.
    #[serde(default)]
    known: Option<String>,
}

#[derive(Deserialize, Default)]
pub(crate) struct SubagentDetailQuery {
    #[serde(default)]
    events_limit: Option<usize>,
    #[serde(default)]
    include_messages: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct SubagentSpawnBody {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    persona: String,
    prompt: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    read_only: Option<bool>,
    #[serde(default)]
    max_steps: Option<usize>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct SubagentSteerBody {
    message: String,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    max_steps: Option<usize>,
}

#[derive(Deserialize)]
pub(crate) struct SubagentControlBody {
    control: String,
}

/// Fingerprint of everything a client can see in a row, so no change can be
/// missed. The clock of an active run always moves, so it is left out here and
/// sent on its own.
fn subagent_row_version(info: &mut SubagentInfo) -> serde_json::Result<String> {
    let elapsed_ms = info.elapsed_ms;
    if subagent_is_active(info) {
        info.elapsed_ms = 0;
    }
    let bytes = serde_json::to_vec(info);
    info.elapsed_ms = elapsed_ms;
    let mut hasher = DefaultHasher::new();
    bytes?.hash(&mut hasher);
    Ok(format!("{:012x}", hasher.finish() & 0xffff_ffff_ffff))
}

fn subagent_is_active(info: &SubagentInfo) -> bool {
    info.status == "running" || info.status == "paused"
}

/// The list as changes against the rows the caller holds. `rows` is the whole
/// list in order: a number points at a row of the caller, an object is a new or
/// changed row. It is left out when the caller's list is still exact.
/// `elapsed` has the current clock of each active row that is not resent.
fn subagents_delta(mut items: Vec<SubagentInfo>, known: &str) -> serde_json::Result<Value> {
    let known: Vec<&str> = known.split(',').filter(|v| !v.is_empty()).collect();
    let index: HashMap<&str, usize> = known.iter().enumerate().map(|(i, v)| (*v, i)).collect();
    let mut same = known.len() == items.len();
    let mut rows = Vec::with_capacity(items.len());
    let mut elapsed = serde_json::Map::new();
    for (pos, info) in items.iter_mut().enumerate() {
        let version = subagent_row_version(info)?;
        if let Some(&at) = index.get(version.as_str()) {
            same &= at == pos;
            rows.push(json!(at));
            if subagent_is_active(info) {
                elapsed.insert(info.id.clone(), json!(info.elapsed_ms));
            }
        } else {
            same = false;
            rows.push(json!({ "v": version, "info": info }));
        }
    }
    let mut delta = json!({ "elapsed": elapsed });
    if !same {
        delta["rows"] = Value::Array(rows);
    }
    Ok(delta)
}

pub(crate) async fn api_subagents_list(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<SubagentsListQuery>,
) -> impl IntoResponse {
    let sid = q
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (mut items, summary) = rt.list_subagents_with_summary(sid).await;
    if let Some(st_filter) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if st_filter.eq_ignore_ascii_case("active") {
            items.retain(subagent_is_active);
        } else {
            items.retain(|s| s.status.eq_ignore_ascii_case(st_filter));
        }
    }
    if let Some(known) = q.known.as_deref() {
        return match subagents_delta(items, known) {
            Ok(delta) => (
                StatusCode::OK,
                Json(json!({ "ok": true, "delta": delta, "summary": summary })),
            )
                .into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response(),
        };
    }
    Json(json!({
        "ok": true,
        "subagents": items,
        "summary": summary,
    }))
    .into_response()
}

pub(crate) async fn api_subagents_spawn(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<SubagentSpawnBody>,
) -> impl IntoResponse {
    let req = modesty_core::SubagentSpawnRequest {
        parent_session_id: body.session_id.trim().to_string(),
        role: body.role,
        persona: body.persona,
        prompt: body.prompt,
        context: body.context,
        read_only: body.read_only,
        max_steps: body.max_steps.unwrap_or(50),
        execution_timeout_secs: body.timeout_secs.unwrap_or(300),
        model: body.model,
        thinking_level: body
            .thinking_level
            .as_deref()
            .and_then(modesty_core::ThinkingLevel::parse_str),
        allowed_tools: body.tools,
        cwd: body.cwd,
    };
    match rt.spawn_subagent_direct(req, None).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "subagent": info })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_subagent_detail(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<SubagentDetailQuery>,
) -> impl IntoResponse {
    let limit = q.events_limit.unwrap_or(120).clamp(1, 200);
    let include_messages = q.include_messages.unwrap_or(true);
    match rt.inspect_subagent(&id, limit, include_messages).await {
        Ok(detail) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "subagent": detail.info,
                "events": detail.events,
                "messages": detail.messages,
                "live_reasoning": detail.live_reasoning,
                "live_content": detail.live_content,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_subagent_steer(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<SubagentSteerBody>,
) -> impl IntoResponse {
    match rt
        .steer_subagent(
            &id,
            "human",
            &body.message,
            body.interrupt,
            body.max_steps,
            None,
        )
        .await
    {
        Ok((resumed, info)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "resumed": resumed,
                "subagent": info,
            })),
        )
            .into_response(),
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

pub(crate) async fn api_subagent_control(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<SubagentControlBody>,
) -> impl IntoResponse {
    match rt.control_subagent(&id, &body.control, None).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "control": body.control,
                "subagent": info,
            })),
        )
            .into_response(),
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str, status: &str) -> SubagentInfo {
        serde_json::from_value(json!({
            "id": id, "parent_session_id": "s", "scope": "home", "role": "coder",
            "persona": "coder", "model": "m", "thinking_level": "high", "read_only": false,
            "status": status, "step": 1, "max_steps": 8, "elapsed_ms": 1000, "tir_hops": 2,
            "tool_calls": 3, "last_activity": "reading", "prompt": "full prompt",
            "prompt_preview": "full", "summary": "text", "steering_count": 0,
            "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:01Z",
        }))
        .unwrap()
    }

    fn known(delta: &Value) -> String {
        let rows = delta["rows"].as_array().unwrap();
        let versions: Vec<&str> = rows.iter().map(|r| r["v"].as_str().unwrap()).collect();
        versions.join(",")
    }

    #[test]
    fn every_field_change_resends_the_row() {
        for status in ["running", "paused", "done"] {
            let before = run("sub-1", status);
            let have = known(&subagents_delta(vec![before.clone()], "").unwrap());
            let fields = serde_json::to_value(&before).unwrap();
            for (key, old) in fields.as_object().unwrap() {
                let mut changed = fields.clone();
                changed[key] = match old {
                    Value::String(s) => json!(format!("{s}x")),
                    Value::Bool(b) => json!(!b),
                    Value::Number(n) => json!(n.as_u64().unwrap() + 1),
                    other => panic!("add a mutation for {key}: {other}"),
                };
                let after: SubagentInfo = serde_json::from_value(changed.clone()).unwrap();
                let delta = subagents_delta(vec![after], &have).unwrap();
                if key == "elapsed_ms" && status != "done" {
                    assert!(delta.get("rows").is_none(), "{status} {key}: {delta}");
                    assert_eq!(delta["elapsed"]["sub-1"], 1001);
                } else {
                    assert_eq!(delta["rows"][0]["info"], changed, "{status} {key}");
                }
            }
        }
    }

    #[test]
    fn order_new_rows_and_removed_rows_reach_the_caller() {
        let (a, b, c) = (run("a", "done"), run("b", "running"), run("c", "done"));
        let have = known(&subagents_delta(vec![a.clone(), b.clone()], "").unwrap());

        let same = subagents_delta(vec![a.clone(), b.clone()], &have).unwrap();
        assert_eq!(same, json!({ "elapsed": { "b": 1000 } }));

        let swapped = subagents_delta(vec![b.clone(), a.clone()], &have).unwrap();
        assert_eq!(swapped["rows"], json!([1, 0]));

        let added = subagents_delta(vec![c.clone(), a, b.clone()], &have).unwrap();
        assert_eq!(added["rows"][0]["info"]["id"], "c");
        assert_eq!(added["rows"][1], 0);
        assert_eq!(added["rows"][2], 1);

        let removed = subagents_delta(vec![b], &have).unwrap();
        assert_eq!(removed["rows"], json!([1]));
        assert_eq!(subagents_delta(vec![], &have).unwrap()["rows"], json!([]));
    }
}
