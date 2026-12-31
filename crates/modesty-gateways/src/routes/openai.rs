use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use futures_util::{Stream, StreamExt};
use modesty_core::{ChatMessage, ModestyRuntime, StreamEvent, ThinkingLevel};
use modesty_rsi::TurnTrace;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::sse_response_headers;

#[derive(Deserialize)]
pub(crate) struct OpenAiChatMessage {
    role: String,
    #[serde(default)]
    content: Value,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct OpenAiStreamOptions {
    #[serde(default)]
    pub(crate) include_usage: bool,
}

#[derive(Deserialize)]
pub(crate) struct OpenAiChatReq {
    model: Option<String>,
    messages: Vec<OpenAiChatMessage>,
    user: Option<String>,
    /// Optional per-request completion cap from the caller (OpenAI `max_tokens`).
    /// Clamped against the runtime cap in `api_openai_chat_completions`.
    pub(crate) max_tokens: Option<u32>,
    /// F-03 / MOD-529: when true, emit OpenAI `chat.completion.chunk` SSE events.
    #[serde(default)]
    pub(crate) stream: bool,
    /// Optional OpenAI `stream_options` (supports `include_usage: true`).
    #[serde(default)]
    pub(crate) stream_options: Option<OpenAiStreamOptions>,
    /// Optional OpenAI `tool_choice`. When `"none"` (or `{"type":"none"}`), runs a
    /// stateless zero-tool completion with TIR disabled (e.g. Excel sidecar JSON proposals).
    #[serde(default)]
    pub(crate) tool_choice: Option<Value>,
    /// Optional sampling temperature for stateless `tool_choice: "none"` completions.
    #[serde(default)]
    pub(crate) temperature: Option<f32>,
}

pub(crate) fn is_tool_choice_none(tc: Option<&Value>) -> bool {
    match tc {
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("none"),
        Some(Value::Object(map)) => map
            .get("type")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("none")),
        _ => false,
    }
}

pub(crate) fn resolve_openai_scope_and_persona(
    headers: &HeaderMap,
    session_key: &str,
    rt: &ModestyRuntime,
) -> Result<(Option<String>, Option<String>), (StatusCode, String)> {
    let header_scope = headers
        .get("x-modesty-scope")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let header_persona = headers
        .get("x-modesty-persona")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let is_kindle_journal = session_key
        .trim()
        .to_ascii_lowercase()
        .starts_with("kindle-journal-");

    let scope = match header_scope.as_deref() {
        Some("default") => None,
        Some(name) => {
            if rt.scopes().get(name).is_none() {
                return Err((StatusCode::BAD_REQUEST, format!("unknown scope: {name}")));
            }
            Some(name.to_string())
        }
        None if is_kindle_journal && rt.scopes().get("personal").is_some() => {
            Some("personal".to_string())
        }
        None => None,
    };

    let persona = match header_persona.as_deref() {
        Some(name) => {
            let p = modesty_core::persona_by_name(name)
                .ok_or_else(|| (StatusCode::BAD_REQUEST, format!("unknown persona: {name}")))?;
            Some(p.name.to_string())
        }
        None if is_kindle_journal => Some("journal".to_string()),
        None => None,
    };

    Ok((scope, persona))
}

/// Resolve the sessions.db key for an OpenAI-compatible bridge request.
///
/// Explicit caller intent wins, in order: `x-modesty-session-id`, then
/// `x-hermes-session-key`, then the OpenAI `user` field. When the caller
/// supplies none of these, every request gets a fresh unique key (F-02/N-01):
/// headerless requests used to share a single "openai-default" key, and
/// because `acquire_session_turn` signals cancel before taking the
/// per-session turn lock, concurrent bridge requests cancelled each
/// other's in-flight turns and returned 200 with empty content.
pub(crate) fn resolve_openai_session_key(headers: &HeaderMap, user: Option<&str>) -> String {
    headers
        .get("x-modesty-session-id")
        .or_else(|| headers.get("x-hermes-session-key"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| user.filter(|s| !s.trim().is_empty()).map(|s| s.to_string()))
        .unwrap_or_else(|| format!("oai-bridge-{}", uuid::Uuid::new_v4()))
}

pub(crate) fn extract_openai_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    parts.push(t);
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}

pub(crate) fn extract_openai_images(content: &Value) -> Vec<String> {
    let mut images = Vec::new();
    if let Some(arr) = content.as_array() {
        for item in arr {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "image_url" {
                let url = item
                    .get("image_url")
                    .and_then(|v| v.get("url").and_then(|u| u.as_str()).or_else(|| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(u) = url {
                    images.push(u.to_string());
                }
            }
        }
    }
    images
}

#[derive(Debug, Deserialize)]
pub(crate) struct OneshotMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OneshotReq {
    prompt: String,
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    history: Vec<OneshotMessage>,
    #[serde(default)]
    max_tokens: Option<u32>,
}

/// Stateless zero-tool LLM completion for inline UI tools (e.g. Word Peek).
/// Never mutates chat sessions and never exposes host tools or TIR.
pub(crate) async fn api_oneshot(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<OneshotReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "prompt is required".into()));
    }
    if prompt.len() > 64_000 {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "prompt exceeds 64 KB limit".into(),
        ));
    }
    let system = req
        .system
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("You are a concise, accurate reading assistant. Answer directly using only the provided passage and general knowledge. Do not invent URLs or cite unseen documents.");

    let mk = |role: &str, content: String| ChatMessage {
        role: role.to_string(),
        content,
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };

    let mut messages = vec![mk("system", system.to_string())];
    for m in req.history.iter().rev().take(10).rev() {
        if matches!(m.role.as_str(), "user" | "assistant") && !m.content.trim().is_empty() {
            messages.push(mk(&m.role, m.content.trim().to_string()));
        }
    }
    messages.push(mk("user", prompt.to_string()));

    let model = model_or_unavailable(&rt).await?;
    let opts = modesty_core::BasaltRequestOptions {
        disable_tir: true,
        max_tokens_override: Some(req.max_tokens.unwrap_or(1024).clamp(64, 4096)),
        temperature: Some(0.2),
        ..Default::default()
    };
    let completion = rt
        .complete_oneshot(&model, ThinkingLevel::Off, &messages, &opts, None)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "reply": completion.content.trim(),
        "model": model,
    })))
}

async fn model_or_unavailable(rt: &ModestyRuntime) -> Result<String, (StatusCode, String)> {
    let model = rt.need_model().await;
    model.map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))
}

/// OpenAI-compatible models list (proxies live backend models + active model).
pub(crate) async fn api_openai_models(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let models = rt.list_models().await;
    let data: Vec<Value> = models
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "owned_by": m.owned_by,
                "max_model_len": m.max_model_len,
            })
        })
        .collect();
    Json(json!({
        "object": "list",
        "data": data,
    }))
}

/// N-03: resolve the caller's requested `model` against the routable model list
/// (same source as GET /v1/models). Returns the canonical model ID, or
/// None when the caller did not request one. Errs when the requested
/// model is unknown — the bridge no longer silently ignores `model`.
pub(crate) fn resolve_openai_model(
    requested: Option<&str>,
    routable: &[String],
) -> Result<Option<String>, String> {
    let Some(m) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    routable
        .iter()
        .find(|id| id.eq_ignore_ascii_case(m))
        .cloned()
        .map(Some)
        .ok_or_else(|| format!("unknown model '{}' — see GET /v1/models", m))
}

fn openai_usage_json(trace: &TurnTrace) -> Value {
    json!({
        "prompt_tokens": trace.prompt_tokens,
        "completion_tokens": trace.completion_tokens,
        "total_tokens": trace.prompt_tokens + trace.completion_tokens,
        "prompt_tokens_details": {
            "cached_tokens": trace.cached_prompt_tokens,
        },
        "completion_tokens_details": {
            "reasoning_tokens": trace.reasoning_tokens,
        },
    })
}

pub(crate) struct OpenAiSseMeta {
    pub(crate) completion_id: String,
    pub(crate) created: i64,
    pub(crate) model: String,
    pub(crate) session_id: String,
    pub(crate) active_scope: Option<String>,
    pub(crate) include_usage: bool,
}

struct OpenAiSseState {
    rx: tokio::sync::mpsc::UnboundedReceiver<StreamEvent>,
    meta: OpenAiSseMeta,
    emitted_role: bool,
    emitted_content: bool,
    terminal_queued: bool,
    pending: VecDeque<String>,
}

impl OpenAiSseState {
    fn chunk_payload(
        &self,
        delta: Value,
        finish_reason: Option<&str>,
        include_session_meta: bool,
    ) -> String {
        let mut obj = json!({
            "id": self.meta.completion_id,
            "object": "chat.completion.chunk",
            "created": self.meta.created,
            "model": self.meta.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        if include_session_meta {
            obj["modesty_session_id"] = json!(self.meta.session_id);
            obj["modesty_scope"] = json!(self.meta.active_scope);
        }
        obj.to_string()
    }

    fn usage_chunk_payload(&self, trace: &TurnTrace) -> String {
        json!({
            "id": self.meta.completion_id,
            "object": "chat.completion.chunk",
            "created": self.meta.created,
            "model": self.meta.model,
            "choices": [],
            "usage": openai_usage_json(trace),
        })
        .to_string()
    }
}

/// Maps runtime `StreamEvent`s into OpenAI `chat.completion.chunk` SSE data
/// payloads ending with `[DONE]`.
pub(crate) fn openai_chat_sse_stream(
    rx: tokio::sync::mpsc::UnboundedReceiver<StreamEvent>,
    meta: OpenAiSseMeta,
) -> impl Stream<Item = String> {
    // A client disconnect never cancels the turn (MOD-750): the stream may
    // be dropped at any point and the turn still runs to completion and
    // persists in the session.
    let state = OpenAiSseState {
        rx,
        meta,
        emitted_role: false,
        emitted_content: false,
        terminal_queued: false,
        pending: VecDeque::new(),
    };

    futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(next_payload) = st.pending.pop_front() {
                return Some((next_payload, st));
            }
            if st.terminal_queued {
                return None;
            }
            if !st.emitted_role {
                st.emitted_role = true;
                let role_chunk =
                    st.chunk_payload(json!({ "role": "assistant", "content": "" }), None, true);
                return Some((role_chunk, st));
            }

            match st.rx.recv().await {
                Some(StreamEvent::ContentDelta { text }) => {
                    if !text.is_empty() {
                        st.emitted_content = true;
                        let payload = st.chunk_payload(json!({ "content": text }), None, false);
                        return Some((payload, st));
                    }
                }
                Some(StreamEvent::ReasoningDelta { text }) => {
                    if !text.is_empty() {
                        let payload =
                            st.chunk_payload(json!({ "reasoning_content": text }), None, false);
                        return Some((payload, st));
                    }
                }
                Some(StreamEvent::Done { trace }) => {
                    if !st.emitted_content && !trace.response_preview.trim().is_empty() {
                        st.emitted_content = true;
                        st.pending.push_back(st.chunk_payload(
                            json!({ "content": trace.response_preview }),
                            None,
                            false,
                        ));
                    }
                    st.pending
                        .push_back(st.chunk_payload(json!({}), Some("stop"), true));
                    if st.meta.include_usage {
                        st.pending.push_back(st.usage_chunk_payload(&trace));
                    }
                    st.pending.push_back("[DONE]".to_string());
                    st.terminal_queued = true;
                }
                Some(StreamEvent::Error { message }) => {
                    st.pending.push_back(
                        json!({
                            "error": {
                                "message": message,
                                "type": "server_error",
                                "code": null,
                            }
                        })
                        .to_string(),
                    );
                    st.pending.push_back("[DONE]".to_string());
                    st.terminal_queued = true;
                }
                Some(_) => {
                    // Internal runtime events (tool progress, TIR hops, checkpoints, etc.)
                    // are not part of the OpenAI chat.completion.chunk wire schema.
                }
                None => {
                    st.pending
                        .push_back(st.chunk_payload(json!({}), Some("stop"), true));
                    st.pending.push_back("[DONE]".to_string());
                    st.terminal_queued = true;
                }
            }
        }
    })
}

/// OpenAI-compatible chat completions endpoint (e.g. for Kindle Scribe Pages / Notebook Bridge).
pub(crate) async fn api_openai_chat_completions(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(req): Json<OpenAiChatReq>,
) -> Result<Response, (StatusCode, String)> {
    let last_user_msg = req.messages.iter().rev().find(|m| m.role == "user");
    let user_text = last_user_msg
        .map(|m| extract_openai_text(&m.content))
        .unwrap_or_default();
    let user_images = last_user_msg
        .map(|m| extract_openai_images(&m.content))
        .unwrap_or_default();
    let trimmed = user_text.trim();
    if trimmed.is_empty() && user_images.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "no user message provided".into()));
    }
    let effective_text = if trimmed.is_empty() {
        "See attached image."
    } else {
        trimmed
    };

    // N-03: honor the caller's `model` field — validate it against the
    // routable model list (same source as GET /v1/models) and route the turn
    // onto it per-turn. Never mutate global live_model (see below).
    let routable: Vec<String> = rt.list_models().await.into_iter().map(|m| m.id).collect();
    let model_override = resolve_openai_model(req.model.as_deref(), &routable)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let session_key = resolve_openai_session_key(&headers, req.user.as_deref());

    let (req_scope, req_persona) = resolve_openai_scope_and_persona(&headers, &session_key, &rt)?;

    // Stateless zero-tool fast path when the caller explicitly passes
    // `tool_choice: "none"` (e.g. Excel sidecar structured workbook proposals).
    // Preserves the caller's exact system/history messages, disables TIR and all
    // host/MCP tools, and never mutates sessions.db.
    if is_tool_choice_none(req.tool_choice.as_ref()) {
        let model = match model_override {
            Some(m) => m,
            None => model_or_unavailable(&rt).await?,
        };
        let mut chat_messages = Vec::with_capacity(req.messages.len());
        for m in &req.messages {
            let role = m.role.trim();
            if !matches!(role, "system" | "user" | "assistant") {
                continue;
            }
            let text = extract_openai_text(&m.content);
            let imgs = extract_openai_images(&m.content);
            if text.trim().is_empty() && imgs.is_empty() {
                continue;
            }
            chat_messages.push(ChatMessage {
                role: role.to_string(),
                content: text,
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: (!imgs.is_empty()).then_some(imgs),
                tir_hops: None,
            });
        }
        let max_tokens_cap = req
            .max_tokens
            .map(|m| m.min(rt.config.max_tokens).max(1))
            .unwrap_or(rt.config.max_tokens);
        let opts = modesty_core::BasaltRequestOptions {
            disable_tir: true,
            max_tokens_override: Some(max_tokens_cap),
            temperature: req.temperature.map(|t| t.clamp(0.0, 2.0)),
            ..Default::default()
        };
        let completion = rt
            .complete_oneshot(&model, ThinkingLevel::Off, &chat_messages, &opts, None)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, rt.scrub(&e.to_string())))?;
        let reply = rt.scrub(&completion.content);
        let completion_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
        let created = chrono::Utc::now().timestamp();

        if req.stream {
            let role_chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "modesty_stateless": true,
                "modesty_scope": req_scope,
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "content": "" },
                    "finish_reason": Value::Null,
                }],
            })
            .to_string();
            let content_chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": { "content": reply },
                    "finish_reason": Value::Null,
                }],
            })
            .to_string();
            let stop_chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": "stop",
                }],
            })
            .to_string();
            let stream = futures_util::stream::iter(vec![
                Ok::<Event, Infallible>(Event::default().data(role_chunk)),
                Ok::<Event, Infallible>(Event::default().data(content_chunk)),
                Ok::<Event, Infallible>(Event::default().data(stop_chunk)),
                Ok::<Event, Infallible>(Event::default().data("[DONE]")),
            ]);
            return Ok((sse_response_headers(), Sse::new(stream)).into_response());
        }

        return Ok(Json(json!({
            "id": completion_id,
            "object": "chat.completion",
            "created": created,
            "model": model,
            "modesty_stateless": true,
            "modesty_scope": req_scope,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": reply,
                },
                "finish_reason": "stop",
            }],
            "usage": {
                "prompt_tokens": completion.prompt_tokens,
                "completion_tokens": completion.completion_tokens,
                "total_tokens": completion.prompt_tokens + completion.completion_tokens,
            },
        }))
        .into_response());
    }

    // If the caller passed an existing Modesty sessions.db ID (e.g. Kindle Scribe
    // GamePad send-back to the originating Modesty chat), attach directly to that
    // exact session unless the requested scope crosses a `no_rsi_export` privacy
    // boundary (in which case private journal sends fork cleanly into a private
    // session and downgrades from private -> non-private fail closed with 409).
    let sid = if rt
        .sessions
        .session_exists(&session_key)
        .await
        .unwrap_or(false)
    {
        let existing_scope = rt
            .sessions
            .get_session_scope(&session_key)
            .await
            .ok()
            .flatten();
        let scopes_map = rt.scopes();
        let existing_private = existing_scope
            .as_deref()
            .and_then(|s| scopes_map.get(s))
            .is_some_and(|d| d.no_rsi_export);
        let req_private = req_scope
            .as_deref()
            .and_then(|s| scopes_map.get(s))
            .is_some_and(|d| d.no_rsi_export);
        if existing_private && req_scope.is_some() && !req_private {
            return Err((
                StatusCode::CONFLICT,
                "cannot downgrade a private (no_rsi_export) session to a non-private scope"
                    .to_string(),
            ));
        }
        if !existing_private && req_private {
            let fork_key = format!("kindle-journal-fork-{}", session_key.trim());
            match rt
                .sessions
                .get_or_create_by_external_key(&fork_key, "Kindle Scribe Journal")
                .await
            {
                Ok((id, _)) => id,
                Err(_) => rt.create_session().await,
            }
        } else {
            session_key.clone()
        }
    } else {
        let default_title = if session_key
            .trim()
            .to_ascii_lowercase()
            .starts_with("kindle-journal-")
            || req_scope.as_deref() == Some("personal")
        {
            "Kindle Scribe Journal"
        } else {
            "New session"
        };
        match rt
            .sessions
            .get_or_create_by_external_key(&session_key, default_title)
            .await
        {
            Ok((id, _created)) => id,
            Err(_) => rt.create_session().await,
        }
    };

    // Pin scope and persona strictly on this session row (never mutating global
    // live_scope / live_system_prompt for concurrent desktop or coding sessions).
    if let Some(ref scope_name) = req_scope {
        let _ = rt.sessions.set_session_scope(&sid, Some(scope_name)).await;
    }
    if let Some(ref persona_name) = req_persona {
        let _ = rt
            .sessions
            .set_session_persona(&sid, Some(persona_name))
            .await;
    }

    // Never mutate global rt.live_model / rt.live_thinking_level from external
    // OpenAI-compatible bridge requests (prevents Kindle Scribe from hijacking
    // concurrent Desktop/PWA sessions or switching to unloaded legacy model IDs).
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let images_opt = if user_images.is_empty() {
        None
    } else {
        Some(user_images)
    };
    // F-09: honor the caller's max_tokens cap, clamped against the runtime cap.
    // Absent cap -> None -> the runtime configured cap applies as before.
    let max_tokens_cap = req.max_tokens.map(|m| m.min(rt.config.max_tokens));
    let active_scope = rt.sessions.get_session_scope(&sid).await.ok().flatten();
    let model = match model_override.clone() {
        Some(m) => m,
        None => model_or_unavailable(&rt).await?,
    };

    if req.stream {
        let include_usage = req
            .stream_options
            .as_ref()
            .is_some_and(|opts| opts.include_usage);
        let completion_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
        let created = chrono::Utc::now().timestamp();
        let rt_turn = rt.clone();
        let sid_turn = sid.clone();
        let text_turn = effective_text.to_string();
        tokio::spawn(async move {
            if let Err(e) = rt_turn
                .run_turn_with_overrides(
                    &sid_turn,
                    &text_turn,
                    images_opt,
                    modesty_core::TurnOverrides {
                        model: model_override,
                        thinking: None,
                        max_tokens: max_tokens_cap,
                        output_mode: None,
                        from_own_app: false,
                        written_from: None,
                    },
                    tx.clone(),
                )
                .await
            {
                let scrubbed = rt_turn.scrub(&e.to_string());
                let _ = tx.send(StreamEvent::Error { message: scrubbed });
            }
        });

        let mut resp_headers = sse_response_headers();
        if let Ok(val) = HeaderValue::from_str(&sid) {
            resp_headers.insert(HeaderName::from_static("x-modesty-session-id"), val);
        }
        if let Some(ref sc) = active_scope {
            if let Ok(val) = HeaderValue::from_str(sc) {
                resp_headers.insert(HeaderName::from_static("x-modesty-scope"), val);
            }
        }

        let stream = openai_chat_sse_stream(
            rx,
            OpenAiSseMeta {
                completion_id,
                created,
                model,
                session_id: sid,
                active_scope,
                include_usage,
            },
        )
        .map(|payload| Ok::<Event, Infallible>(Event::default().data(payload)));

        let sse = Sse::new(stream).keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keepalive"),
        );
        return Ok((resp_headers, sse).into_response());
    }

    let trace = rt
        .run_turn_with_overrides(
            &sid,
            effective_text,
            images_opt,
            modesty_core::TurnOverrides {
                model: model_override,
                thinking: None,
                max_tokens: max_tokens_cap,
                output_mode: None,
                from_own_app: false,
                written_from: None,
            },
            tx,
        )
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut content = String::new();
    let mut reasoning = String::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            StreamEvent::ContentDelta { text } => content.push_str(&text),
            StreamEvent::ReasoningDelta { text } => reasoning.push_str(&text),
            _ => {}
        }
    }
    let reply = if content.trim().is_empty() {
        trace.response_preview.clone()
    } else {
        content
    };
    let mut message = json!({
        "role": "assistant",
        "content": reply,
    });
    if !reasoning.trim().is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    Ok(Json(json!({
        "id": format!("chatcmpl-{}", trace.id),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "modesty_session_id": sid,
        "modesty_scope": active_scope,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": "stop",
        }],
        "usage": openai_usage_json(&trace),
    }))
    .into_response())
}
