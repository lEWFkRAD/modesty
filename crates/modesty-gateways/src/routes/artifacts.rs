use std::sync::Arc;

use axum::{
    extract::{Query, State},
    Json,
};
use modesty_core::{ChatMessage, ModestyRuntime, SessionSummary};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One artifact in the server-side Artifact Library (`GET /api/artifacts`).
/// Field names mirror the iOS `ArtifactItem` model (ArtifactLibrary.swift)
/// plus the session/message provenance the client model derives locally.
#[derive(Serialize)]
pub(crate) struct ArtifactRecord {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) language: Option<String>,
    pub(crate) session_id: String,
    pub(crate) session_title: String,
    pub(crate) session_updated_at: String,
    pub(crate) message_index: usize,
}

/// The iOS library's dedupe identity: first 12 bytes (24 hex chars) of
/// SHA256("{kind}|{content}"). Kept byte-identical so on-device saved
/// bookmarks (`savedArtifactsV1`) match server-discovered items.
pub(crate) fn artifact_stable_id(kind: &str, content: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update(b"|");
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    digest[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

/// ASCII case-insensitive substring search returning a byte offset directly in `haystack`
/// (avoids `to_lowercase()` byte-offset divergence panics on Unicode characters like `İ`).
pub(crate) fn find_ascii_ci(haystack: &str, needle_lower: &[u8], from: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let n = needle_lower.len();
    if n == 0 || from + n > bytes.len() {
        return None;
    }
    for i in from..=(bytes.len() - n) {
        if bytes[i..i + n]
            .iter()
            .zip(needle_lower.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            return Some(i);
        }
    }
    None
}

/// Equivalent of the iOS extractor's `<title>` scrape (regex
/// `<title[^>]*>([^<]+)</title>`, case-insensitive, trimmed, empty -> None).
pub(crate) fn extract_title_tag(text: &str) -> Option<String> {
    let mut search_from = 0usize;
    loop {
        let start = find_ascii_ci(text, b"<title", search_from)?;
        let after_open = start + "<title".len();
        let gt = text[after_open..].find('>').map(|o| after_open + o)?;
        let cap_start = gt + 1;
        let cap_end = find_ascii_ci(text, b"</title>", cap_start)?;
        let captured = &text[cap_start..cap_end];
        if !captured.is_empty() && !captured.contains('<') {
            let trimmed = captured.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        search_from = after_open;
    }
}

/// Last path component the way NSString computes it for the paths the
/// extractor sees (trailing slashes ignored).
pub(crate) fn artifact_last_path_component(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Port of the iOS `ArtifactExtractor.extract` (ArtifactLibrary.swift):
/// file_attach tool calls -> .file; raw HTML at line start or fenced
/// html -> .html; fenced svg -> .svg; other fenced blocks with >= 4
/// lines -> .code. Per-session dedupe by stable id (first occurrence
/// wins), result reversed, exactly like the Swift original.
pub(crate) fn extract_session_artifacts(
    session: &SessionSummary,
    messages: &[ChatMessage],
) -> Vec<ArtifactRecord> {
    let mut found: Vec<ArtifactRecord> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let push = |found: &mut Vec<ArtifactRecord>,
                seen: &mut std::collections::HashSet<String>,
                kind: &str,
                title: String,
                subtitle: String,
                content: String,
                language: Option<String>,
                message_index: usize| {
        let id = artifact_stable_id(kind, &content);
        if seen.insert(id.clone()) {
            found.push(ArtifactRecord {
                id,
                kind: kind.to_string(),
                title,
                subtitle,
                content,
                language,
                session_id: session.id.clone(),
                session_title: session.title.clone(),
                session_updated_at: session.updated_at.clone(),
                message_index,
            });
        }
    };

    for (msg_idx, msg) in messages.iter().enumerate() {
        // 1. Attached files from file_attach tool calls.
        if let Some(calls) = msg.tool_calls.as_ref().and_then(Value::as_array) {
            for call in calls {
                let fn_obj = call.get("function").unwrap_or(call);
                let name = fn_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| call.get("name").and_then(Value::as_str));
                if name != Some("file_attach") {
                    continue;
                }
                let raw_args = fn_obj
                    .get("arguments")
                    .or_else(|| fn_obj.get("input"))
                    .or_else(|| call.get("arguments"))
                    .or_else(|| call.get("input"));
                let args: Option<Value> = match raw_args {
                    Some(Value::String(s)) => serde_json::from_str(s).ok(),
                    Some(v @ Value::Object(_)) => Some(v.clone()),
                    _ => None,
                };
                let path = args
                    .as_ref()
                    .and_then(|a| a.get("path"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if path.is_empty() {
                    continue;
                }
                let file_name = artifact_last_path_component(path);
                let label = args
                    .as_ref()
                    .and_then(|a| a.get("label"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let title = if label.is_empty() {
                    file_name.clone()
                } else {
                    label.to_string()
                };
                push(
                    &mut found,
                    &mut seen,
                    "file",
                    title,
                    file_name,
                    path.to_string(),
                    None,
                    msg_idx,
                );
            }
        }

        // 2. Content artifacts (assistant messages only).
        if msg.role != "assistant" || msg.content.is_empty() {
            continue;
        }
        let lines: Vec<&str> = msg.content.split('\n').collect();
        let mut i = 0usize;
        while i < lines.len() {
            let line = lines[i];
            let trimmed = line.trim();
            let lower = trimmed.to_lowercase();

            if crate::routes::sdoc::is_sdoc_doc_header(trimmed) {
                if let Some((raw_sdoc, end_idx)) =
                    crate::routes::sdoc::extract_raw_sdoc_span(&lines, i)
                {
                    let meta = crate::routes::sdoc::extract_sdoc_meta(&raw_sdoc, None);
                    let subtitle = crate::routes::sdoc::format_sdoc_subtitle(&meta, None);
                    push(
                        &mut found,
                        &mut seen,
                        "sdoc",
                        meta.title,
                        subtitle,
                        raw_sdoc,
                        Some("sdoc".to_string()),
                        msg_idx,
                    );
                    i = end_idx + 1;
                    continue;
                }
            }

            if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
                let mut html_lines: Vec<&str> = vec![line];
                let mut closed = lower.contains("</html>");
                while !closed && i + 1 < lines.len() {
                    i += 1;
                    html_lines.push(lines[i]);
                    if lines[i].to_lowercase().contains("</html>") {
                        closed = true;
                    }
                }
                let code = html_lines.join("\n");
                let title =
                    extract_title_tag(&code).unwrap_or_else(|| "Interactive HTML".to_string());
                let subtitle = format!("{} lines · HTML app", html_lines.len());
                push(
                    &mut found,
                    &mut seen,
                    "html",
                    title,
                    subtitle,
                    code,
                    Some("html".to_string()),
                    msg_idx,
                );
                i += 1;
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("```") {
                let lang = rest.trim().to_string();
                let lower_lang = lang.to_lowercase();
                let mut block: Vec<&str> = Vec::new();
                i += 1;
                while i < lines.len() {
                    if lines[i].trim().starts_with("```") {
                        break;
                    }
                    block.push(lines[i]);
                    i += 1;
                }
                let code = block.join("\n");
                let lower_code = code.to_lowercase();
                if lower_lang == "html"
                    || lower_lang == "htm"
                    || (lower_lang.is_empty()
                        && (lower_code.contains("<html") || lower_code.contains("<!doctype html")))
                {
                    let title =
                        extract_title_tag(&code).unwrap_or_else(|| "Interactive HTML".to_string());
                    let subtitle = format!("{} lines · HTML", block.len());
                    push(
                        &mut found,
                        &mut seen,
                        "html",
                        title,
                        subtitle,
                        code,
                        Some("html".to_string()),
                        msg_idx,
                    );
                } else if lower_lang == "svg"
                    || (lower_lang.is_empty() && lower_code.contains("<svg"))
                {
                    let title =
                        extract_title_tag(&code).unwrap_or_else(|| "SVG Graphic".to_string());
                    let subtitle = format!("{} lines · SVG", block.len());
                    push(
                        &mut found,
                        &mut seen,
                        "svg",
                        title,
                        subtitle,
                        code,
                        Some("svg".to_string()),
                        msg_idx,
                    );
                } else if lower_lang == "sdoc"
                    || lower_lang == "structdoc"
                    || (lower_lang.is_empty()
                        && crate::routes::sdoc::parse_sdoc_lenient(&code).is_some())
                {
                    let meta = crate::routes::sdoc::extract_sdoc_meta(&code, None);
                    let subtitle = crate::routes::sdoc::format_sdoc_subtitle(&meta, None);
                    push(
                        &mut found,
                        &mut seen,
                        "sdoc",
                        meta.title,
                        subtitle,
                        code,
                        Some("sdoc".to_string()),
                        msg_idx,
                    );
                } else if block.len() >= 4 {
                    let first_meaningful = block
                        .iter()
                        .find(|l| !l.trim().is_empty())
                        .map(|l| l.trim())
                        .unwrap_or("Code snippet");
                    let title: String = first_meaningful.chars().take(48).collect();
                    let lang_label = if lang.is_empty() {
                        "code".to_string()
                    } else {
                        lower_lang.clone()
                    };
                    let subtitle = format!("{} · {} lines", lang_label, block.len());
                    let language = if lang.is_empty() {
                        None
                    } else {
                        Some(lower_lang)
                    };
                    push(
                        &mut found, &mut seen, "code", title, subtitle, code, language, msg_idx,
                    );
                }
            }
            i += 1;
        }
    }
    found.reverse();
    found
}

/// Merge per-session extractions into the library-wide list, deduped by
/// stable id (first occurrence wins, sessions in the order given).
pub(crate) fn collect_artifacts(
    sessions: &[(SessionSummary, Vec<ChatMessage>)],
) -> Vec<ArtifactRecord> {
    let mut all: Vec<ArtifactRecord> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (session, messages) in sessions {
        for rec in extract_session_artifacts(session, messages) {
            if seen.insert(rec.id.clone()) {
                all.push(rec);
            }
        }
    }
    all
}

#[derive(Deserialize)]
pub(crate) struct ArtifactsQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

/// Server-side Artifact Library: extracts artifacts across ALL sessions
/// from the gateway's own session store (the iOS app previously scanned
/// only the 12 most recent sessions on-device, surfacing ~1 of 62).
/// Extraction rules and dedupe identity match the iOS extractor exactly,
/// so on-device saved bookmarks still match discovered items.
pub(crate) async fn api_artifacts(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(params): Query<ArtifactsQuery>,
) -> Json<Value> {
    let sessions = rt.sessions.list_sessions().await.unwrap_or_default();
    let mut pairs: Vec<(SessionSummary, Vec<ChatMessage>)> = Vec::with_capacity(sessions.len());
    for session in sessions {
        let messages = rt
            .sessions
            .get_messages(&session.id)
            .await
            .unwrap_or_default();
        pairs.push((session, messages));
    }
    let all = tokio::task::spawn_blocking(move || {
        let mut merged = crate::routes::sdoc::discover_disk_sdoc_artifacts();
        let mut seen: std::collections::HashSet<String> =
            merged.iter().map(|a| a.id.clone()).collect();
        for rec in collect_artifacts(&pairs) {
            if seen.insert(rec.id.clone()) {
                merged.push(rec);
            }
        }
        merged
    })
    .await
    .unwrap_or_default();
    let total = all.len();
    let offset = params.offset.unwrap_or(0);
    let page: Vec<&ArtifactRecord> = all
        .iter()
        .skip(offset)
        .take(params.limit.unwrap_or(usize::MAX))
        .collect();
    Json(json!({
        "total": total,
        "count": page.len(),
        "offset": offset,
        "artifacts": page,
    }))
}
