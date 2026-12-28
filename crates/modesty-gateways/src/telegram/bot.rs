use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use modesty_core::{ModestyRuntime, StreamEvent};
use modesty_effects::PendingApproval;
use serde_json::{json, Value};
use tracing::{info, warn};

use super::format::{rich_format_html, TgMode};
use super::{gw_state, sanitize_telegram_err, telegram_chat_allowed, validate_telegram_token};
use crate::sanitize_content_disposition_filename;

/// Long-polling Telegram gateway with inline Approve/Deny approvals and continuation.
pub async fn run_telegram_gateway(
    runtime: Arc<ModestyRuntime>,
    bot_token: String,
    allowed_chat_ids: Vec<i64>,
) -> Result<()> {
    let client = crate::build_http_client(None, Some(Duration::from_secs(45)), false);
    let base = format!("https://api.telegram.org/bot{bot_token}");

    // Load configured parse mode (defaults to Markdown)
    let stored_pm = runtime
        .vault
        .read()
        .await
        .get_unscoped("telegram", "parse_mode")
        .map(|s| s.to_string());
    {
        let mut g = gw_state().lock().await;
        g.telegram_parse_mode = stored_pm;
    }

    // Ensure username is populated & any stale webhook is removed on autostart
    match validate_telegram_token(&bot_token).await {
        Ok(uname) => {
            let mut g = gw_state().lock().await;
            g.telegram_username = Some(uname);
            g.telegram_error = None;
        }
        Err(err) => {
            warn!("telegram startup validation failed: {err}");
            let mut g = gw_state().lock().await;
            g.telegram_error = Some(err);
        }
    }

    let mut offset: Option<i64> = None;
    let mut chat_sessions: std::collections::HashMap<(i64, i64), String> =
        std::collections::HashMap::new();
    let mut chat_modes: std::collections::HashMap<(i64, i64), TgMode> =
        std::collections::HashMap::new();
    info!(
        "Telegram gateway started ({} allowed chats)",
        allowed_chat_ids.len()
    );

    loop {
        let url = match offset {
            Some(o) => format!("{base}/getUpdates?offset={o}&timeout=30"),
            None => format!("{base}/getUpdates?timeout=30"),
        };
        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("poll network error: {}", sanitize_telegram_err(e));
                warn!("telegram {msg}");
                gw_state().lock().await.telegram_error = Some(msg);
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                continue;
            }
        };
        let status = resp.status();
        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("bad response ({status}): {}", sanitize_telegram_err(e));
                warn!("telegram {msg}");
                gw_state().lock().await.telegram_error = Some(msg);
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                continue;
            }
        };
        if body["ok"].as_bool() != Some(true) {
            let desc = body["description"].as_str().unwrap_or("getUpdates failed");
            let code = body["error_code"]
                .as_i64()
                .unwrap_or(status.as_u16() as i64);
            let msg = format!("Telegram API {code}: {desc}");
            warn!("{msg}");
            gw_state().lock().await.telegram_error = Some(msg);
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            continue;
        }
        {
            let mut g = gw_state().lock().await;
            if g.telegram_error.is_some() {
                g.telegram_error = None;
            }
        }
        let updates = body["result"].as_array().cloned().unwrap_or_default();
        for upd in updates {
            if let Some(id) = upd["update_id"].as_i64() {
                offset = Some(id + 1);
            }
            handle_telegram_update(
                &client,
                &base,
                &runtime,
                &allowed_chat_ids,
                &mut chat_sessions,
                &mut chat_modes,
                &upd,
            )
            .await;
        }
    }
}

/// Resolve the effective parse mode for a chat: per-chat override wins,
/// otherwise the global configured mode (rich HTML by default).
pub(crate) async fn resolve_mode(
    chat_modes: &std::collections::HashMap<(i64, i64), TgMode>,
    key: (i64, i64),
) -> TgMode {
    if let Some(m) = chat_modes.get(&key) {
        return m.clone();
    }
    let stored = gw_state().lock().await.telegram_parse_mode.clone();
    stored
        .as_deref()
        .and_then(TgMode::parse)
        .unwrap_or(TgMode::Html)
}

pub(crate) async fn send_telegram(
    client: &reqwest::Client,
    base: &str,
    chat_id: i64,
    text: &str,
    keyboard: Option<Value>,
    thread_id: Option<i64>,
    mode: TgMode,
) {
    // Chunk raw markdown on line boundaries BEFORE HTML formatting so tags (`<pre>`, `<b>`, `<a>`)
    // are never sliced in half, and keep raw chunk text for clean plain-text fallback on 400.
    let raw_chunks: Vec<String> = if text.is_empty() {
        vec!["(empty)".to_string()]
    } else {
        let mut chunks = Vec::new();
        let mut cur = String::new();
        let raw_limit = 3400usize;
        for line in text.split_inclusive('\n') {
            if !cur.is_empty() && cur.chars().count() + line.chars().count() > raw_limit {
                chunks.push(std::mem::take(&mut cur));
            }
            if line.chars().count() > raw_limit {
                let line_chars: Vec<char> = line.chars().collect();
                for part in line_chars.chunks(raw_limit) {
                    if !cur.is_empty() {
                        chunks.push(std::mem::take(&mut cur));
                    }
                    chunks.push(part.iter().collect());
                }
            } else {
                cur.push_str(line);
            }
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
        chunks
    };
    let total_chunks = raw_chunks.len();
    for (idx, raw_piece) in raw_chunks.into_iter().enumerate() {
        let formatted = match mode {
            TgMode::Html => rich_format_html(&raw_piece),
            _ => raw_piece.clone(),
        };
        let piece: String = if formatted.chars().count() > 4000 {
            raw_piece.chars().take(3900).collect()
        } else {
            formatted
        };
        let use_parse_mode = piece.len() != raw_piece.len() || mode != TgMode::Html;
        let mut payload = json!({"chat_id": chat_id, "text": piece});
        if use_parse_mode {
            if let Some(pm) = mode.parse_mode_str() {
                payload["parse_mode"] = json!(pm);
            }
        }
        if let Some(tid) = thread_id {
            payload["message_thread_id"] = json!(tid);
        }
        if idx + 1 == total_chunks {
            if let Some(kb) = &keyboard {
                payload["reply_markup"] = kb.clone();
            }
        }
        match client
            .post(format!("{base}/sendMessage"))
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) if !resp.status().is_success() => {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                // HTML/Markdown parse errors (400) — retry with clean raw plain text (not raw HTML tags)
                if st.as_u16() == 400 {
                    let plain_text: String = raw_piece.chars().take(3900).collect();
                    let mut plain = json!({"chat_id": chat_id, "text": plain_text});
                    if let Some(tid) = thread_id {
                        plain["message_thread_id"] = json!(tid);
                    }
                    if idx + 1 == total_chunks {
                        if let Some(kb) = &keyboard {
                            plain["reply_markup"] = kb.clone();
                        }
                    }
                    let _ = client
                        .post(format!("{base}/sendMessage"))
                        .json(&plain)
                        .send()
                        .await;
                } else {
                    warn!("telegram sendMessage failed ({st}): {body}");
                }
            }
            Err(e) => warn!("telegram sendMessage error: {}", sanitize_telegram_err(e)),
            _ => {}
        }
    }
}

/// Validate that `path` is a local image file under the user's home directory.
/// Returns the canonicalized path if safe to send, else None.
pub(crate) fn safe_image_path(path: &str) -> Option<std::path::PathBuf> {
    let trimmed = path.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let p = std::path::PathBuf::from(trimmed);
    let p = if p.is_absolute() {
        p
    } else {
        std::env::current_dir().ok()?.join(p)
    };
    let canon = p.canonicalize().ok()?;
    if !canon.is_file() {
        return None;
    }
    let ext = canon
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return None;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    if !canon.starts_with(&home) {
        return None;
    }
    let size = std::fs::metadata(&canon).map(|m| m.len()).unwrap_or(0);
    if size == 0 || size > 12 * 1024 * 1024 {
        return None;
    }
    Some(canon)
}

/// Send a local image file to a Telegram chat via sendPhoto.
pub(crate) async fn send_telegram_photo(
    client: &reqwest::Client,
    base: &str,
    chat_id: i64,
    thread_id: Option<i64>,
    path: &str,
    caption: Option<&str>,
) -> bool {
    let Some(canon) = safe_image_path(path) else {
        return false;
    };
    let read_path = canon.clone();
    let bytes = match tokio::task::spawn_blocking(move || std::fs::read(&read_path)).await {
        Ok(Ok(b)) => b,
        _ => return false,
    };
    let raw_name = canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("photo.jpg");
    let file_name = sanitize_content_disposition_filename(raw_name);
    let mime = match canon
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    let boundary = format!(
        "----ModestyPhoto{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut body = Vec::new();
    let mut field = |name: &str, value: &str| {
        body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    };
    field("chat_id", &chat_id.to_string());
    if let Some(tid) = thread_id {
        field("message_thread_id", &tid.to_string());
    }
    if let Some(cap) = caption {
        if !cap.trim().is_empty() {
            let cap: String = cap.chars().take(1000).collect();
            field("caption", &cap);
        }
    }
    body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"{file_name}\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
    body.extend(&bytes);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    match client
        .post(format!("{base}/sendPhoto"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => true,
        Ok(resp) => {
            warn!(
                "telegram sendPhoto failed ({}): {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
            false
        }
        Err(e) => {
            warn!("telegram sendPhoto error: {}", sanitize_telegram_err(e));
            false
        }
    }
}

/// Extract local image paths referenced in a reply: markdown images
/// `![alt](path)` or bare paths ending in a known image extension.
pub(crate) fn extract_image_paths(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("![") {
        if let Some(close) = rest[i..].find(']') {
            let after_alt = &rest[i + close + 1..];
            if let Some(p_start) = after_alt.find('(') {
                let after_p = &after_alt[p_start + 1..];
                if let Some(p_end) = after_p.find(')') {
                    let p = after_p[..p_end].trim().to_string();
                    if !p.is_empty()
                        && !p.starts_with("http")
                        && safe_image_path(&p).is_some()
                        && !out.contains(&p)
                    {
                        out.push(p);
                    }
                }
            }
        }
        rest = &rest[i + 2..];
    }
    // Bare paths: whitespace-separated tokens that resolve to a safe image
    for tok in text.split(|c: char| {
        c.is_whitespace() || c == '`' || c == '(' || c == ')' || c == ',' || c == ';'
    }) {
        let tok = tok.trim_matches(|c| c == '"' || c == '\'' || c == '.' || c == '!');
        if tok.is_empty() || tok.starts_with("http") {
            continue;
        }
        if tok.contains('/') && safe_image_path(tok).is_some() && !out.iter().any(|p| p == tok) {
            out.push(tok.to_string());
        }
    }
    out.truncate(4);
    out
}

pub(crate) fn approval_keyboard(ap: &PendingApproval) -> Value {
    let (yes, no) = match ap.delete {
        Some(_) => ("🗑 Delete", "Keep"),
        None => ("✅ Approve", "❌ Deny"),
    };
    json!({"inline_keyboard": [[
        {"text": yes, "callback_data": format!("approve:{}", ap.id)},
        {"text": no, "callback_data": format!("deny:{}", ap.id)}
    ]]})
}

/// Build the correct Telegram file download URL for a `file_path` returned by
/// `getFile`. Telegram serves files at
/// `https://api.telegram.org/file/bot<token>/<file_path>`, NOT
/// `{base}/file/<file_path>` (where base already contains the bot token).
pub(crate) fn telegram_file_url(base: &str, file_path: &str) -> String {
    let file_base = base.replace("api.telegram.org/bot", "api.telegram.org/file/bot");
    format!("{file_base}/{file_path}")
}

/// Fetch a Telegram file (photo or image document) and return it as an
/// OpenAI-style data URL. Returns None if the download fails or is too large.
pub(crate) async fn fetch_telegram_image(
    client: &reqwest::Client,
    base: &str,
    file_id: &str,
    mime_hint: Option<&str>,
) -> Option<String> {
    use base64::Engine;
    let resp = client
        .get(format!("{base}/getFile?file_id={file_id}"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let file_path = body["result"]["file_path"].as_str()?;
    let url = telegram_file_url(base, file_path);
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 12 * 1024 * 1024 {
        return None;
    }
    let mime = mime_hint.unwrap_or("image/jpeg");
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

pub(crate) async fn handle_telegram_update(
    client: &reqwest::Client,
    base: &str,
    runtime: &Arc<ModestyRuntime>,
    allowed: &[i64],
    chat_sessions: &mut std::collections::HashMap<(i64, i64), String>,
    chat_modes: &mut std::collections::HashMap<(i64, i64), TgMode>,
    upd: &Value,
) {
    // Callback query (inline button press)
    if let Some(cq) = upd["callback_query"].as_object() {
        let chat_id = cq["message"]["chat"]["id"].as_i64().unwrap_or(0);
        let thread_id = cq["message"]["message_thread_id"].as_i64();
        let key = (chat_id, thread_id.unwrap_or(0));
        let mode = resolve_mode(chat_modes, key).await;
        let data = cq["data"].as_str().unwrap_or("").to_string();
        if !telegram_chat_allowed(allowed, chat_id) {
            if allowed.is_empty() {
                warn!(
                    "telegram rejecting callback because allowed_chat_ids is empty (chat_id={chat_id})"
                );
            } else {
                warn!("telegram ignored callback from non-allowlisted chat_id={chat_id}");
            }
            return;
        }
        let _ = client
            .post(format!("{base}/answerCallbackQuery"))
            .json(&json!({"callback_query_id": cq["id"]}))
            .send()
            .await;
        let (approve, approval_id) = if let Some(rest) = data.strip_prefix("approve:") {
            (true, rest)
        } else if let Some(rest) = data.strip_prefix("deny:") {
            (false, rest)
        } else {
            return;
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        match runtime.decide_and_continue(approval_id, approve, tx).await {
            Ok(out) => {
                let mut cont = String::new();
                while let Ok(ev) = rx.try_recv() {
                    if let StreamEvent::ContentDelta { text } = ev {
                        cont.push_str(&text);
                    }
                }
                let head = if approve {
                    format!("✅ Approved ({}).", out.status)
                } else {
                    "❌ Denied.".to_string()
                };
                let body = if cont.trim().is_empty() {
                    head
                } else {
                    format!("{head}\n\n{cont}")
                };
                let chat_sid = chat_sessions.get(&key);
                let next_ap = runtime
                    .effects
                    .list_pending()
                    .into_iter()
                    .find(|ap| chat_sid.is_none_or(|s| &ap.session_id == s));
                if let Some(ap) = next_ap {
                    let msg = format!("{body}\n\n⚠️ Next approval required:\n{}", ap.summary);
                    send_telegram(
                        client,
                        base,
                        chat_id,
                        &msg,
                        Some(approval_keyboard(&ap)),
                        thread_id,
                        mode,
                    )
                    .await;
                } else {
                    send_telegram(client, base, chat_id, &body, None, thread_id, mode).await;
                }
            }
            Err(e) => {
                send_telegram(
                    client,
                    base,
                    chat_id,
                    &format!("⚠️ Approval failed: {e}"),
                    None,
                    thread_id,
                    mode,
                )
                .await;
            }
        }
        return;
    }

    let msg = &upd["message"];
    let chat_id = msg["chat"]["id"].as_i64().unwrap_or(0);
    let thread_id = msg["message_thread_id"].as_i64();
    if chat_id == 0 {
        return;
    }
    let text = msg["text"]
        .as_str()
        .map(|t| t.trim().to_string())
        .or_else(|| msg["caption"].as_str().map(|t| t.trim().to_string()))
        .unwrap_or_default();

    let key = (chat_id, thread_id.unwrap_or(0));
    let mode = resolve_mode(chat_modes, key).await;

    // `/id` only reflects the caller's own chat_id so operators can bootstrap allowlists.
    if text.starts_with("/id") {
        send_telegram(
            client,
            base,
            chat_id,
            &format!("Your Telegram chat_id is: {chat_id}"),
            None,
            thread_id,
            mode,
        )
        .await;
        return;
    }

    // Enforce chat allowlist BEFORE downloading images, changing modes, or running `/photo`!
    if !telegram_chat_allowed(allowed, chat_id) {
        if allowed.is_empty() {
            warn!(
                "telegram rejecting message because allowed_chat_ids is empty (chat_id={chat_id})"
            );
        } else {
            warn!("telegram ignored message from non-allowlisted chat_id={chat_id}");
        }
        return;
    }

    // Collect image attachments (photo, or image document)
    let mut file_id: Option<String> = None;
    let mut mime_hint: Option<String> = None;
    if let Some(photos) = msg["photo"].as_array() {
        if let Some(last) = photos.last() {
            if let Some(fid) = last["file_id"].as_str() {
                file_id = Some(fid.to_string());
            }
        }
    }
    if file_id.is_none() {
        if let Some(doc) = msg["document"].as_object() {
            let mime = doc.get("mime_type").and_then(|v| v.as_str()).unwrap_or("");
            if mime.starts_with("image/") {
                if let Some(fid) = doc.get("file_id").and_then(|v| v.as_str()) {
                    file_id = Some(fid.to_string());
                    mime_hint = Some(mime.to_string());
                }
            }
        }
    }
    let mut images: Vec<String> = Vec::new();
    if let Some(fid) = file_id {
        if let Some(data_url) = fetch_telegram_image(client, base, &fid, mime_hint.as_deref()).await
        {
            images.push(data_url);
        }
    }

    if text.is_empty() && images.is_empty() {
        return;
    }
    let text = if text.is_empty() {
        "What's in this photo?".to_string()
    } else {
        text
    };

    // Per-chat parse-mode override: /mode [rich|markdown|plain]
    if text.starts_with("/mode") {
        let arg = text.split_whitespace().nth(1).unwrap_or("");
        if arg.is_empty() {
            let per_chat = chat_modes.get(&key).map(|m| m.label());
            let cur = per_chat.unwrap_or_else(|| format!("{} (default)", mode.label()));
            send_telegram(
                client,
                base,
                chat_id,
                &format!("Current parse mode: {cur}. Usage: /mode [rich|markdown|plain]"),
                None,
                thread_id,
                mode,
            )
            .await;
        } else if let Some(m) = TgMode::parse(arg) {
            chat_modes.insert(key, m.clone());
            send_telegram(
                client,
                base,
                chat_id,
                &format!(
                    "Parse mode set to {m_label} for this chat.",
                    m_label = m.label()
                ),
                None,
                thread_id,
                m,
            )
            .await;
        } else {
            send_telegram(
                client,
                base,
                chat_id,
                "Usage: /mode [rich|markdown|plain]",
                None,
                thread_id,
                mode,
            )
            .await;
        }
        return;
    }

    if text.starts_with("/photo") {
        let path = text.split_whitespace().nth(1).unwrap_or("");
        if path.is_empty() {
            send_telegram(
                client,
                base,
                chat_id,
                "Usage: /photo <path-to-image> (PNG/JPG/GIF/WebP under your home directory)",
                None,
                thread_id,
                mode,
            )
            .await;
            return;
        }
        if send_telegram_photo(client, base, chat_id, thread_id, path, None).await {
            return;
        }
        send_telegram(client, base, chat_id, &format!("⚠️ Could not send '{path}'. It must be a local PNG/JPG/GIF/WebP under your home directory (max 12 MB)."), None, thread_id, mode).await;
        return;
    }

    if text.starts_with("/good") || text.starts_with("/bad") {
        let fb = if text.starts_with("/good") {
            "good"
        } else {
            "bad"
        };
        if let Some(sid) = chat_sessions.get(&(chat_id, thread_id.unwrap_or(0))) {
            let _ = runtime.rsi.set_latest_feedback(sid, fb);
            send_telegram(
                client,
                base,
                chat_id,
                &format!("Thanks — recorded '{fb}'."),
                None,
                thread_id,
                mode,
            )
            .await;
        } else {
            send_telegram(
                client,
                base,
                chat_id,
                "No active session to attach feedback to.",
                None,
                thread_id,
                mode,
            )
            .await;
        }
        return;
    }
    if text.starts_with("/rsi") {
        let card = runtime.rsi.scorecard(500).unwrap_or_default();
        send_telegram(
            client,
            base,
            chat_id,
            &modesty_rsi::format_scorecard(&card),
            None,
            thread_id,
            mode,
        )
        .await;
        return;
    }
    if text.starts_with("/threads") || text.starts_with("/sessions") {
        let mut sessions = runtime
            .sessions
            .list_open_sessions()
            .await
            .unwrap_or_default();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions.truncate(10);
        let mut msg = String::from("🧵 Recent sessions:\n");
        if sessions.is_empty() {
            msg.push_str("(none)");
        } else {
            for s in &sessions {
                msg.push_str(&format!(
                    "\n• {} — {} ({} msgs)",
                    s.id, s.title, s.message_count
                ));
            }
        }
        send_telegram(client, base, chat_id, &msg, None, thread_id, mode).await;
        return;
    }
    if text.starts_with("/new") {
        let id = runtime.create_session().await;
        chat_sessions.insert((chat_id, thread_id.unwrap_or(0)), id.clone());
        send_telegram(
            client,
            base,
            chat_id,
            &format!("🆕 New session: {id}"),
            None,
            thread_id,
            mode,
        )
        .await;
        return;
    }

    // Regular message: run one turn
    let sid = match chat_sessions
        .get(&(chat_id, thread_id.unwrap_or(0)))
        .cloned()
    {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            chat_sessions.insert((chat_id, thread_id.unwrap_or(0)), id.clone());
            id
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // Anything the policy wants confirmed comes back below with Approve / Deny buttons.
    match runtime
        .run_turn_with_images(
            &sid,
            &text,
            if images.is_empty() {
                None
            } else {
                Some(images)
            },
            tx,
        )
        .await
    {
        Ok(trace) => {
            let mut reply = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    reply.push_str(&text);
                }
            }
            let approvals = runtime.effects.list_pending();
            let pending_for_sid = approvals.into_iter().find(|a| a.session_id == sid);
            if reply.is_empty() {
                reply = match &pending_for_sid {
                    Some(ap) => format!("⚠️ Approval required:\n{}", ap.summary),
                    None => "(done)".to_string(),
                };
            } else if let Some(ap) = &pending_for_sid {
                reply.push_str(&format!("\n\n⚠️ Approval required:\n{}", ap.summary));
            }
            let footer = format!(
                "\n\n— TIR: {} hops · {} rollbacks · {:.1} tok/s",
                trace.tir_hops.len(),
                trace.kv_rollbacks,
                trace.decode_tok_s
            );
            // Auto-send any local image files referenced in the reply
            for img_path in extract_image_paths(&reply) {
                let _ =
                    send_telegram_photo(client, base, chat_id, thread_id, &img_path, None).await;
            }
            if let Some(ap) = pending_for_sid {
                send_telegram(
                    client,
                    base,
                    chat_id,
                    &format!("{reply}{footer}"),
                    Some(approval_keyboard(&ap)),
                    thread_id,
                    mode,
                )
                .await;
            } else {
                send_telegram(
                    client,
                    base,
                    chat_id,
                    &format!("{reply}{footer}"),
                    None,
                    thread_id,
                    mode,
                )
                .await;
            }
        }
        Err(e) => {
            send_telegram(
                client,
                base,
                chat_id,
                &format!("⚠️ Error: {e}"),
                None,
                thread_id,
                mode,
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::merge_allowed_chat_ids;
    use super::*;

    #[test]
    fn telegram_allowlist_fails_closed_when_empty() {
        assert!(!telegram_chat_allowed(&[], 12345));
        assert!(!telegram_chat_allowed(&[], 0));
    }

    #[test]
    fn telegram_allowlist_allows_matching_and_denies_non_matching() {
        let allowed = [111i64, 222];
        assert!(telegram_chat_allowed(&allowed, 111));
        assert!(telegram_chat_allowed(&allowed, 222));
        assert!(!telegram_chat_allowed(&allowed, 333));
    }

    #[test]
    fn merge_allowed_chat_ids_merges_config_and_vault_deduped() {
        let merged = merge_allowed_chat_ids(&[10, 20], vec![20, 30, 10, 40]);
        assert_eq!(merged, vec![10, 20, 30, 40]);
        assert_eq!(merge_allowed_chat_ids(&[], vec![5, 5]), vec![5]);
        assert_eq!(merge_allowed_chat_ids(&[7], vec![]), vec![7]);
    }
}
