use crate::sse_coalesce::{encode_stream_event, SseDeltaCoalescer, TEXT_DELTA_FLUSH_WINDOW};
use crate::*;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    Json,
};
use futures_util::StreamExt;
use modesty_core::{Added, ModestyConfig, ModestyRuntime, StreamEvent, ThinkingLevel};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tracing::warn;

pub(crate) fn sanitize_upload_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload.bin")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "upload.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn format_bytes_human(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.2} MB", n as f64 / (1024.0 * 1024.0))
    }
}

pub(crate) fn decode_upload_b64(raw: &str) -> Option<(Option<String>, Vec<u8>)> {
    use base64::Engine;
    let trimmed = raw.trim();
    let (mime_from_url, payload) = if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, b64) = rest.split_once(',')?;
        let mime = meta.split(';').next().unwrap_or("").trim().to_string();
        (if mime.is_empty() { None } else { Some(mime) }, b64.trim())
    } else {
        (None, trimmed)
    };
    let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .ok()?;
    Some((mime_from_url, bytes))
}

pub(crate) fn is_inline_text_file(name: &str, mime: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > 24 * 1024 {
        return false;
    }
    if bytes.contains(&0) {
        return false;
    }
    let m = mime.to_ascii_lowercase();
    if m.starts_with("text/")
        || m.contains("json")
        || m.contains("xml")
        || m.contains("yaml")
        || m.contains("toml")
        || m.contains("javascript")
        || m.contains("typescript")
        || m.contains("csv")
        || m.contains("svg")
    {
        return std::str::from_utf8(bytes).is_ok();
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let text_ext = matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "json"
            | "jsonl"
            | "csv"
            | "tsv"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "log"
            | "rs"
            | "py"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "jsx"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sql"
            | "sh"
            | "bash"
            | "zsh"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "go"
            | "java"
            | "kt"
            | "rb"
            | "php"
            | "xml"
            | "svg"
            | "env"
            | "beancount"
            | "ledger"
    );
    text_ext && std::str::from_utf8(bytes).is_ok()
}

/// Downscale oversized uploaded images (> 700 KB) for inline vision payloads and
/// session previews using Pillow while keeping the full-resolution original on disk.
/// Falls back cleanly to the original data URL if Python/Pillow is unavailable.
pub(crate) fn optimize_vision_image_for_inference(
    saved_path: &std::path::Path,
    orig_bytes_len: usize,
    fallback_data_url: &str,
) -> String {
    const MAX_INLINE_IMAGE_BYTES: usize = 700_000;
    if orig_bytes_len <= MAX_INLINE_IMAGE_BYTES {
        return fallback_data_url.to_string();
    }
    match modesty_core::vision::shrink_picture(saved_path) {
        Some(smaller) if smaller.len() < fallback_data_url.len() => smaller,
        _ => fallback_data_url.to_string(),
    }
}

/// Persist uploaded images/files safely into `<data_dir>/uploads/` and return
/// `(vision_image_data_urls, prompt_notes)`.
pub(crate) fn persist_uploaded_attachments(
    data_dir: &std::path::Path,
    images: &[String],
    files: &[UploadedFile],
) -> (Vec<String>, Vec<String>) {
    use base64::Engine;
    let uploads_dir = data_dir.join("uploads");
    let _ = std::fs::create_dir_all(&uploads_dir);
    let stamp = chrono::Utc::now().format("%Y%m%d").to_string();

    let mut vision_images: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    for (idx, raw_url) in images.iter().enumerate() {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut final_data_url = trimmed.to_string();
        if let Some((mime_opt, bytes)) = decode_upload_b64(trimmed) {
            let ext = match mime_opt.as_deref().unwrap_or("image/png") {
                "image/jpeg" | "image/jpg" => "jpg",
                "image/webp" => "webp",
                "image/gif" => "gif",
                _ => "png",
            };
            let short = &uuid::Uuid::new_v4().to_string()[..8];
            let fname = format!("{stamp}-{short}-image-{}.{ext}", idx + 1);
            let path = uploads_dir.join(&fname);
            if std::fs::write(&path, &bytes).is_ok() {
                final_data_url = optimize_vision_image_for_inference(&path, bytes.len(), trimmed);
                notes.push(format!(
                    "[Attached image #{} ({}, saved at {})]",
                    idx + 1,
                    format_bytes_human(bytes.len()),
                    path.display()
                ));
            }
        }
        vision_images.push(final_data_url);
    }

    for f in files {
        let safe_name = sanitize_upload_name(&f.name);
        let Some((mime_from_url, bytes)) = decode_upload_b64(&f.data) else {
            notes.push(format!("[Attachment '{safe_name}' could not be decoded]"));
            continue;
        };
        let mime = if !f.mime.trim().is_empty() {
            f.mime.trim().to_string()
        } else {
            mime_from_url.unwrap_or_else(|| "application/octet-stream".to_string())
        };
        let short = &uuid::Uuid::new_v4().to_string()[..8];
        let dest = uploads_dir.join(format!("{stamp}-{short}-{safe_name}"));
        let saved_ok = std::fs::write(&dest, &bytes).is_ok();
        let path_str = if saved_ok {
            dest.display().to_string()
        } else {
            "(unsaved)".to_string()
        };

        if mime.to_ascii_lowercase().starts_with("image/") {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let raw_data_url = format!("data:{mime};base64,{b64}");
            let opt_url = if saved_ok {
                optimize_vision_image_for_inference(&dest, bytes.len(), &raw_data_url)
            } else {
                raw_data_url
            };
            vision_images.push(opt_url);
            notes.push(format!(
                "[Attached image: {safe_name} ({}, saved at {path_str})]",
                format_bytes_human(bytes.len())
            ));
        } else if is_inline_text_file(&safe_name, &mime, &bytes) {
            let text = String::from_utf8_lossy(&bytes);
            notes.push(format!(
                "[Attached file: {safe_name} ({}, saved at {path_str})]\n```\n{text}\n```",
                format_bytes_human(bytes.len())
            ));
        } else {
            notes.push(format!(
                "[Attached file: {safe_name} ({mime}, {}, saved at {path_str}) — inspect with read_file, anydoc-mcp, or python_calc]",
                format_bytes_human(bytes.len())
            ));
        }
    }

    prune_uploads_dir(
        &uploads_dir,
        250 * 1024 * 1024,
        Duration::from_secs(14 * 86_400),
    );

    (vision_images, notes)
}

/// Enforce retention caps on `<data_dir>/uploads` (max age and max total bytes).
pub(crate) fn prune_uploads_dir(uploads_dir: &FsPath, max_bytes: u64, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(uploads_dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    let mut kept: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if let Ok(age) = now.duration_since(modified) {
            if age > max_age {
                let _ = std::fs::remove_file(&path);
                continue;
            }
        }
        let len = meta.len();
        total = total.saturating_add(len);
        kept.push((path, len, modified));
    }

    if total > max_bytes {
        // Remove oldest files first until within byte budget
        kept.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, len, _) in kept {
            if total <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

pub(crate) fn sse_response_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers
}

/// Maximum number of queued `StreamEvent`s per SSE response. When the channel
/// is full the bridge waits for the client, up to [`SSE_STALLED_CLIENT_AFTER`]
/// for one event. When the client takes nothing for that long or disconnects,
/// the bridge stops forwarding and drains the turn's remaining events to
/// nowhere. A turn is never cancelled by the state of a client's connection;
/// only an explicit stop (`api_cancel_session_turn`) cancels one.
pub(crate) const SSE_CHANNEL_CAPACITY: usize = 256;

/// How long a client may take nothing from a full channel before it counts as
/// gone. A full channel alone says little: a turn can hand over more events at
/// once than fit, and dropping them cut the answer off in the middle.
const SSE_STALLED_CLIENT_AFTER: Duration = Duration::from_secs(30);

/// Forward a turn's unbounded runtime event stream into a bounded SSE channel.
/// When the client disconnects or stops reading, the bridge stops
/// forwarding and drains the turn's remaining events to nowhere until the
/// turn ends: the turn runs to completion and its work persists in the
/// session, so a client that returns finds the finished reply waiting.
/// (MOD-750: leaving a conversation used to cancel the in-flight turn and
/// discard its work.)
pub(crate) fn spawn_bounded_event_bridge(
    mut rx: UnboundedReceiver<StreamEvent>,
    tx: mpsc::Sender<StreamEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut forwarding = true;
        loop {
            if !forwarding {
                // Drain mode: consume and discard until the turn ends.
                match rx.recv().await {
                    Some(_) => continue,
                    None => break,
                }
            }
            tokio::select! {
                biased;
                _ = tx.closed() => {
                    forwarding = false;
                }
                ev = rx.recv() => {
                    let Some(ev) = ev else { break; };
                    forwarding = tx.send_timeout(ev, SSE_STALLED_CLIENT_AFTER).await.is_ok();
                }
            }
        }
    })
}

/// How long the bounded SSE stream may stay silent before it emits an SSE
/// comment heartbeat. Long model turns can think for minutes without a
/// token; without a heartbeat, intermediaries and clients cut the idle
/// connection and the live stream freezes even though the turn is fine.
/// (MOD-747.)
pub(crate) const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

struct BoundedEgressState {
    rx: mpsc::Receiver<StreamEvent>,
    sid: String,
    coalescer: SseDeltaCoalescer,
    ready: VecDeque<StreamEvent>,
    closed: bool,
    last_emit: Instant,
    keepalive: Duration,
}

/// Bounded-channel equivalent of `sse_coalesce::sse_payload_stream`.
pub(crate) fn sse_payload_stream_bounded(
    rx: mpsc::Receiver<StreamEvent>,
    sid: String,
    window: Duration,
) -> impl futures_util::Stream<Item = String> {
    sse_payload_stream_bounded_with_keepalive(rx, sid, window, SSE_KEEPALIVE_INTERVAL)
}

pub(crate) fn sse_payload_stream_bounded_with_keepalive(
    rx: mpsc::Receiver<StreamEvent>,
    sid: String,
    window: Duration,
    keepalive: Duration,
) -> impl futures_util::Stream<Item = String> {
    futures_util::stream::unfold(
        BoundedEgressState {
            rx,
            sid,
            coalescer: SseDeltaCoalescer::new(window),
            ready: VecDeque::new(),
            closed: false,
            last_emit: Instant::now(),
            keepalive,
        },
        |mut st| async move {
            loop {
                if let Some(ev) = st.ready.pop_front() {
                    crate::forward_build_watch_draft(&st.sid, &ev);
                    st.last_emit = Instant::now();
                    return Some((encode_stream_event(&ev), st));
                }
                if !st.closed && st.ready.is_empty() && st.last_emit.elapsed() >= st.keepalive {
                    st.last_emit = Instant::now();
                    return Some((": keepalive\n\n".to_string(), st));
                }
                if st.closed {
                    st.ready.extend(st.coalescer.flush_pending());
                    if st.ready.is_empty() {
                        return None;
                    }
                    continue;
                }
                match st.coalescer.deadline() {
                    Some(deadline) => {
                        tokio::select! {
                            biased;
                            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                                st.ready.extend(st.coalescer.flush_pending());
                            }
                            incoming = st.rx.recv() => match incoming {
                                Some(ev) => st.ready.extend(st.coalescer.push(ev, Instant::now())),
                                None => {
                                    st.closed = true;
                                    st.ready.extend(st.coalescer.flush_pending());
                                }
                            },
                        }
                    }
                    None => {
                        tokio::select! {
                            biased;
                            incoming = st.rx.recv() => match incoming {
                                Some(ev) => st.ready.extend(st.coalescer.push(ev, Instant::now())),
                                None => {
                                    st.closed = true;
                                    st.ready.extend(st.coalescer.flush_pending());
                                }
                            },
                            _ = tokio::time::sleep_until(
                                tokio::time::Instant::from_std(st.last_emit + st.keepalive)
                            ) => {},
                        }
                    }
                }
            }
        },
    )
}

pub(crate) async fn api_cancel_session_turn(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Value> {
    let cancelled = rt.cancel_active_turn(&id);
    Json(json!({ "ok": true, "session_id": id, "cancelled": cancelled }))
}

/// The text and the pictures a turn gets for what the user sent. The files are saved.
async fn message_with_attachments(
    rt: &ModestyRuntime,
    message: &str,
    images: Vec<String>,
    files: Vec<UploadedFile>,
) -> (String, Option<Vec<String>>) {
    let data_dir = ModestyConfig::expand_path(&rt.config.data_dir);
    let (vision_images, attach_notes) = tokio::task::spawn_blocking(move || {
        persist_uploaded_attachments(&data_dir, &images, &files)
    })
    .await
    .unwrap_or_default();

    let mut full_msg = message.trim().to_string();
    if full_msg.is_empty() && (!vision_images.is_empty() || !attach_notes.is_empty()) {
        full_msg = "Please inspect the attached image(s)/file(s).".to_string();
    }
    if !attach_notes.is_empty() {
        full_msg.push_str("\n\n");
        full_msg.push_str(&attach_notes.join("\n\n"));
    }
    (
        full_msg,
        (!vision_images.is_empty()).then_some(vision_images),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct AddMessageRequest {
    #[serde(default)]
    message: String,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    files: Vec<UploadedFile>,
}

/// Give a message to the turn that runs in this chat, so that writing does not stop the work.
/// Without a running turn it answers 409, and the app sends the message as a turn of its own.
pub(crate) async fn api_add_to_turn(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<AddMessageRequest>,
) -> (StatusCode, Json<Value>) {
    let refused = |status, error: &str| (status, Json(json!({ "ok": false, "error": error })));
    if body.message.trim().is_empty() && body.images.is_empty() && body.files.is_empty() {
        return refused(StatusCode::BAD_REQUEST, "The message is empty.");
    }
    if ModestyRuntime::is_slash_command(&body.message) {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Commands run between turns. Send it again when this one is done.",
        );
    }
    // Before the files are saved, because the app sends them again with its own turn.
    if !rt.turn_takes_messages(&id) {
        return refused(StatusCode::CONFLICT, NO_RUNNING_TURN);
    }
    let (text, images) =
        message_with_attachments(&rt, &body.message, body.images, body.files).await;
    let joined = match rt.add_to_running_turn(&id, &text, images) {
        Added::ToTurn => "turn",
        Added::AsAnswer => "answer",
        Added::NoTurn => return refused(StatusCode::CONFLICT, NO_RUNNING_TURN),
    };
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "joined": joined, "message": text })),
    )
}

const NO_RUNNING_TURN: &str = "No turn is running in this chat.";

pub(crate) async fn api_chat(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(body): Json<ChatRequest>,
) -> axum::response::Response {
    let req_model = body
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref m) = req_model {
        if let Err(err) = rt.basalt.validate_model_route(m) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
        rt.set_model(m).await;
    }
    let req_thinking = body
        .thinking_level
        .as_deref()
        .and_then(ThinkingLevel::parse_str);
    if let Some(lvl) = req_thinking {
        rt.set_thinking_level(lvl).await;
    }
    let req_output_mode = body
        .output_mode
        .as_deref()
        .and_then(modesty_core::OutputMode::parse_str);
    let sid = match body.session_id {
        Some(id) if !id.is_empty() => id,
        _ => {
            let origin = extract_session_origin(body.origin.as_deref(), &headers);
            rt.create_session_with_origin(origin.as_deref()).await
        }
    };
    if let Some(sc) = body
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let existing_scope = rt.sessions.get_session_scope(&sid).await.ok().flatten();
        let scopes_map = rt.scopes();
        let existing_private = existing_scope
            .as_deref()
            .and_then(|s| scopes_map.get(s))
            .is_some_and(|d| d.no_rsi_export);
        let req_private = scopes_map
            .get(&sc.to_ascii_lowercase())
            .is_some_and(|d| d.no_rsi_export);
        if existing_private && !req_private {
            // Preserve private (no_rsi_export) session isolation instead of letting
            // a Desktop/PWA default scope silently downgrade a personal journal session.
        } else if let Err(err) = rt.set_active_scope(Some(sc), Some(&sid)).await {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    }

    let (full_msg, images_opt) =
        message_with_attachments(&rt, &body.message, body.images, body.files).await;

    let (turn_tx, turn_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let (sse_tx, sse_rx) = mpsc::channel::<StreamEvent>(SSE_CHANNEL_CAPACITY);
    let stream_sid = sid.clone();
    let _bridge = spawn_bounded_event_bridge(turn_rx, sse_tx);
    let rt_clone = rt.clone();
    let tx = turn_tx;
    tokio::spawn(async move {
        match rt_clone
            .run_turn_with_overrides(
                &sid,
                &full_msg,
                images_opt,
                modesty_core::TurnOverrides {
                    model: req_model,
                    thinking: req_thinking,
                    max_tokens: None,
                    output_mode: req_output_mode,
                    from_own_app: true,
                    written_from: body.written_from,
                },
                tx.clone(),
            )
            .await
        {
            Ok(_) => {
                let data_dir = rt_clone.data_dir_path();
                let done_sid = sid.clone();
                let sessions = rt_clone.sessions.clone();
                tokio::spawn(async move {
                    let made = sessions
                        .assets_from_latest_turn(&done_sid)
                        .await
                        .unwrap_or_default();
                    let piece = made.first().map(|a| push::PieceNote {
                        asset_id: a.id.clone(),
                        title: a.title.clone(),
                        kind: a.kind.clone(),
                        group: a.group.clone(),
                        count: made.len(),
                    });
                    push::notify_turn_done(data_dir, done_sid, piece).await;
                });
            }
            Err(e) => {
                let scrubbed = rt_clone.scrub(&e.to_string());
                warn!("chat turn failed (session={sid}): {scrubbed}");
                let err_reply = format!("[Modesty error: {scrubbed}]");
                let err_msg = modesty_core::ChatMessage {
                    role: "assistant".to_string(),
                    content: err_reply,
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                };
                let _ = rt_clone.sessions.append_message(&sid, &err_msg).await;
                let _ = tx.send(StreamEvent::Error { message: scrubbed });
            }
        }
    });
    // Coalesce adjacent text deltas (first one immediate, then batches of up to 16 ms)
    // while flushing pending text before any control event; see `sse_coalesce`.
    let stream = sse_payload_stream_bounded(sse_rx, stream_sid, TEXT_DELTA_FLUSH_WINDOW)
        .map(|data| Ok::<Event, Infallible>(Event::default().event("stream").data(data)));
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse).into_response()
}

#[derive(Deserialize)]
pub(crate) struct PushRegisterReq {
    token: String,
    #[serde(default)]
    platform: Option<String>,
}

pub(crate) async fn api_push_register(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<PushRegisterReq>,
) -> impl IntoResponse {
    match push::register_token_async(rt.data_dir_path(), body.token, body.platform).await {
        Ok(platform) => (
            StatusCode::OK,
            Json(json!({"ok": true, "platform": platform})),
        ),
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": msg
            })),
        ),
    }
}
