//! Asset records: the pieces of work Modesty makes (pages, pictures, documents, sound,
//! 3D models, diagrams, attached files), stored once so every surface reads the same list.
//!
//! An asset is recorded when the message that carries it is saved:
//! - an assistant message with a fenced `html` / `svg` / `mermaid` / `sdoc` / `widget` block, or
//!   raw HTML;
//! - a successful `file_attach` tool result (the file is copied under `<data_dir>/assets/`).
//!
//! A later piece in the same chat becomes a new *version* of an earlier asset when it is the
//! same file path, carries the same `<title>`, or shares at least half of its lines.
//! Pinned assets survive deletion of their chat; unpinned ones are removed with it.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{params, params_from_iter, types::Value as SqlValue, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{ChatMessage, SessionStore};

/// Largest attached file copied into the asset store (64 MiB). Larger files are still
/// recorded, without a stored copy.
pub const MAX_ASSET_BLOB_BYTES: u64 = 64 * 1024 * 1024;
/// Largest inline piece recorded (2 MiB), matching the TUI's text artifact cap.
pub const MAX_INLINE_ASSET_BYTES: usize = 2 * 1024 * 1024;
/// Share of lines two inline pieces must have in common to count as versions of one asset.
const REVISION_LINE_OVERLAP: f64 = 0.5;
const NOTE_MAX_CHARS: usize = 200;
const TITLE_MAX_CHARS: usize = 80;
const SCAN_MARK_KEY: &str = "scanned_through_message_id";

pub(crate) const ASSETS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS assets (
        id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        title TEXT NOT NULL,
        match_key TEXT NOT NULL DEFAULT '',
        session_id TEXT,
        session_title TEXT NOT NULL DEFAULT '',
        pinned INTEGER NOT NULL DEFAULT 0,
        version_count INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_assets_updated ON assets(updated_at DESC);
    CREATE INDEX IF NOT EXISTS idx_assets_session ON assets(session_id, kind);
    CREATE TABLE IF NOT EXISTS asset_versions (
        asset_id TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
        version INTEGER NOT NULL,
        source TEXT NOT NULL,
        language TEXT,
        mime TEXT NOT NULL,
        size_bytes INTEGER NOT NULL DEFAULT 0,
        content_hash TEXT NOT NULL,
        legacy_id TEXT NOT NULL,
        content TEXT,
        file_path TEXT,
        blob_path TEXT,
        note TEXT,
        message_id INTEGER,
        created_at TEXT NOT NULL,
        PRIMARY KEY (asset_id, version)
    );
    CREATE INDEX IF NOT EXISTS idx_asset_versions_hash ON asset_versions(content_hash);
    CREATE TABLE IF NOT EXISTS asset_state (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );";

/// One version of an asset. `content` is filled only by [`SessionStore::get_asset`] and
/// [`SessionStore::list_asset_versions`] callers that ask for it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssetVersion {
    pub version: u32,
    /// `inline` (text held in the record) or `file` (attached from disk).
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub mime: String,
    pub size_bytes: u64,
    pub content_hash: String,
    /// The id the older per-surface extractors gave this piece (first 12 bytes of
    /// SHA-256 of `"{kind}|{content}"`), so stars saved on a device can be matched.
    pub legacy_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// True when the bytes can be served from the asset store.
    pub stored: bool,
    /// The request that led to this version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Asset {
    pub id: String,
    /// Precise kind: `html`, `svg`, `image`, `widget`, `mermaid`, `sdoc`, `document`, `pdf`, `audio`,
    /// `video`, `model3d`, `data`, `file`.
    pub kind: String,
    /// Gallery group: `page`, `picture`, `document`, `sound`, `video`, `model`, `diagram`,
    /// `data`, `file`.
    pub group: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub session_title: String,
    pub pinned: bool,
    pub version_count: u32,
    pub created_at: String,
    pub updated_at: String,
    /// The newest version.
    pub current: AssetVersion,
}

/// Filters for [`SessionStore::list_assets`]. Empty fields do not filter.
#[derive(Debug, Clone, Default)]
pub struct AssetQuery {
    pub group: Option<String>,
    pub kind: Option<String>,
    pub pinned: Option<bool>,
    pub session_id: Option<String>,
    pub search: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

/// The bytes of one asset version.
#[derive(Debug, Clone)]
pub struct AssetContent {
    pub mime: String,
    pub file_name: String,
    pub body: AssetBody,
}

#[derive(Debug, Clone)]
pub enum AssetBody {
    Text(String),
    /// A copy held under `<data_dir>/assets/`.
    File(PathBuf),
}

/// Gallery group for a precise kind.
pub fn asset_group_for_kind(kind: &str) -> &'static str {
    match kind {
        "html" => "page",
        "svg" | "image" | "widget" => "picture",
        "sdoc" | "document" | "pdf" => "document",
        "audio" => "sound",
        "video" => "video",
        "model3d" => "model",
        "mermaid" => "diagram",
        "data" => "data",
        _ => "file",
    }
}

fn kinds_for_group(group: &str) -> &'static [&'static str] {
    match group {
        "page" => &["html"],
        "picture" => &["svg", "image", "widget"],
        "document" => &["sdoc", "document", "pdf"],
        "sound" => &["audio"],
        "video" => &["video"],
        "model" => &["model3d"],
        "diagram" => &["mermaid"],
        "data" => &["data"],
        "file" => &["file"],
        _ => &[],
    }
}

/// Kind and MIME type for an attached file, by extension.
pub(crate) fn kind_and_mime_for_path(path: &Path) -> (&'static str, &'static str) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => ("html", "text/html; charset=utf-8"),
        "svg" => ("svg", "image/svg+xml"),
        "png" => ("image", "image/png"),
        "jpg" | "jpeg" => ("image", "image/jpeg"),
        "webp" => ("image", "image/webp"),
        "gif" => ("image", "image/gif"),
        "bmp" => ("image", "image/bmp"),
        "avif" => ("image", "image/avif"),
        "wav" => ("audio", "audio/wav"),
        "mp3" => ("audio", "audio/mpeg"),
        "ogg" | "oga" => ("audio", "audio/ogg"),
        "opus" => ("audio", "audio/opus"),
        "flac" => ("audio", "audio/flac"),
        "m4a" => ("audio", "audio/mp4"),
        "mid" | "midi" => ("audio", "audio/midi"),
        "mp4" | "m4v" => ("video", "video/mp4"),
        "webm" => ("video", "video/webm"),
        "mov" => ("video", "video/quicktime"),
        "mkv" => ("video", "video/x-matroska"),
        "glb" => ("model3d", "model/gltf-binary"),
        "gltf" => ("model3d", "model/gltf+json"),
        "obj" => ("model3d", "model/obj"),
        "stl" => ("model3d", "model/stl"),
        "ply" | "fbx" | "usdz" | "3mf" => ("model3d", "application/octet-stream"),
        "pdf" => ("pdf", "application/pdf"),
        "md" | "markdown" => ("document", "text/markdown; charset=utf-8"),
        "txt" => ("document", "text/plain; charset=utf-8"),
        "sdoc" => ("sdoc", "text/plain; charset=utf-8"),
        "mmd" | "mermaid" => ("mermaid", "text/plain; charset=utf-8"),
        "docx" => (
            "document",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        "odt" => ("document", "application/vnd.oasis.opendocument.text"),
        "rtf" => ("document", "application/rtf"),
        "csv" => ("data", "text/csv; charset=utf-8"),
        "json" => ("data", "application/json"),
        "xlsx" => (
            "data",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        _ => ("file", "application/octet-stream"),
    }
}

fn mime_for_inline_kind(kind: &str) -> &'static str {
    match kind {
        "html" => "text/html; charset=utf-8",
        "svg" => "image/svg+xml",
        // What is served is the finished picture, not the text it is made from.
        "widget" => "image/png",
        _ => "text/plain; charset=utf-8",
    }
}

fn extension_for_inline_kind(kind: &str) -> &'static str {
    match kind {
        "html" => "html",
        "svg" => "svg",
        "widget" => "png",
        "mermaid" => "mmd",
        "sdoc" => "sdoc",
        _ => "txt",
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex(&h.finalize())
}

/// Id the older extractors (iOS `ArtifactExtractor`, gateway `/api/artifacts`) assign.
pub fn legacy_artifact_id(kind: &str, content: &str) -> String {
    let mut h = Sha256::new();
    h.update(kind.as_bytes());
    h.update(b"|");
    h.update(content.as_bytes());
    hex(&h.finalize()[..12])
}

fn new_asset_id() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("ast_{}", &raw[..16])
}

fn clean_single_line(raw: &str, max_chars: usize) -> String {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned: String = joined.chars().filter(|c| !c.is_control()).collect();
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let mut out: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Finding pieces in a message
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InlinePiece {
    pub(crate) kind: &'static str,
    /// Title the piece names for itself (`<title>`), when it has one.
    pub(crate) title: Option<String>,
    pub(crate) content: String,
}

fn find_ascii_ci(haystack: &str, needle_lower: &[u8], from: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let n = needle_lower.len();
    if n == 0 || from + n > bytes.len() {
        return None;
    }
    (from..=(bytes.len() - n)).find(|&i| {
        bytes[i..i + n]
            .iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

/// First non-empty `<title>…</title>` text in an HTML or SVG piece.
fn extract_title_tag(text: &str) -> Option<String> {
    let mut from = 0usize;
    loop {
        let start = find_ascii_ci(text, b"<title", from)?;
        let after_open = start + "<title".len();
        let gt = text[after_open..].find('>').map(|o| after_open + o)?;
        let end = find_ascii_ci(text, b"</title>", gt + 1)?;
        let captured = text[gt + 1..end].trim();
        if !captured.is_empty() && !captured.contains('<') {
            return Some(clean_single_line(captured, TITLE_MAX_CHARS));
        }
        from = after_open;
    }
}

/// Pieces of work written inline in an assistant message.
pub(crate) fn extract_inline_pieces(content: &str) -> Vec<InlinePiece> {
    let mut out: Vec<InlinePiece> = Vec::new();
    let mut push = |kind: &'static str, body: String| {
        if body.trim().is_empty() || body.len() > MAX_INLINE_ASSET_BYTES {
            return;
        }
        let title = match kind {
            "html" | "svg" => extract_title_tag(&body),
            "widget" => crate::widgets::read(&body).ok().map(|w| w.name),
            _ => None,
        };
        out.push(InlinePiece {
            kind,
            title,
            content: body,
        });
    };
    let lines: Vec<&str> = content.split('\n').collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
            let mut block = vec![line];
            let mut closed = lower.contains("</html>");
            while !closed && i + 1 < lines.len() {
                i += 1;
                block.push(lines[i]);
                closed = lines[i].to_ascii_lowercase().contains("</html>");
            }
            push("html", block.join("\n"));
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_ascii_lowercase();
            if crate::widgets::is_fence(line) {
                let (text, next) = crate::widgets::block_at(&lines, i);
                if let Ok(widget) = crate::widgets::read(&text) {
                    push("widget", widget.source());
                }
                i = next;
                continue;
            }
            let mut block: Vec<&str> = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                block.push(lines[i]);
                i += 1;
            }
            let body = block.join("\n");
            let lower_body = body.to_ascii_lowercase();
            let untagged = lang.is_empty();
            if lang == "html"
                || lang == "htm"
                || (untagged
                    && (lower_body.contains("<html") || lower_body.contains("<!doctype html")))
            {
                push("html", body);
            } else if lang == "svg" || (untagged && lower_body.trim_start().starts_with("<svg")) {
                push("svg", body);
            } else if lang == "mermaid" {
                push("mermaid", body);
            } else if lang == "sdoc" || lang == "structdoc" {
                push("sdoc", body);
            }
        }
        i += 1;
    }
    out
}

/// True when saving this message could add an asset, so the cheap common case
/// (plain chat) costs nothing.
pub(crate) fn message_may_hold_assets(msg: &ChatMessage) -> bool {
    match msg.role.as_str() {
        "assistant" => {
            let c = &msg.content;
            c.contains("```") || find_ascii_ci(c, b"<html", 0).is_some()
        }
        "tool" => {
            msg.name.as_deref() == Some("file_attach")
                && msg.tool_call_id.is_some()
                && msg.content.starts_with("attached")
        }
        _ => false,
    }
}

/// `(path, label)` of the `file_attach` call with this id in an assistant message's
/// stored `tool_calls` JSON.
fn file_attach_args(tool_calls_json: &str, call_id: &str) -> Option<(String, Option<String>)> {
    let calls: Value = serde_json::from_str(tool_calls_json).ok()?;
    for call in calls.as_array()? {
        if call.get("id").and_then(Value::as_str) != Some(call_id) {
            continue;
        }
        let fn_obj = call.get("function").unwrap_or(call);
        let name = fn_obj
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| call.get("name").and_then(Value::as_str));
        if name != Some("file_attach") {
            return None;
        }
        let raw = fn_obj
            .get("arguments")
            .or_else(|| fn_obj.get("input"))
            .or_else(|| call.get("arguments"))
            .or_else(|| call.get("input"))?;
        let args: Value = match raw {
            Value::String(s) => serde_json::from_str(s).ok()?,
            v @ Value::Object(_) => v.clone(),
            _ => return None,
        };
        let path = args.get("path").and_then(Value::as_str)?.trim().to_string();
        if path.is_empty() {
            return None;
        }
        let label = args
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string);
        return Some((path, label));
    }
    None
}

/// Share of distinct non-empty lines two texts have in common (0.0 to 1.0).
pub(crate) fn line_overlap(a: &str, b: &str) -> f64 {
    let set = |t: &str| -> HashSet<String> {
        t.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(4000)
            .map(str::to_string)
            .collect()
    };
    let (sa, sb) = (set(a), set(b));
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let common = sa.intersection(&sb).count() as f64;
    let union = (sa.len() + sb.len()) as f64 - common;
    common / union
}

// ---------------------------------------------------------------------------
// Recording
// ---------------------------------------------------------------------------

/// A piece ready to be written as a new asset or a new version of one.
struct Candidate {
    kind: String,
    /// Title the piece or the attach label supplies; `None` falls back to the request.
    own_title: Option<String>,
    fallback_title: String,
    source: &'static str,
    language: Option<String>,
    mime: String,
    size_bytes: u64,
    content_hash: String,
    legacy_id: String,
    content: Option<String>,
    file_path: Option<String>,
    /// Copy waiting under `<data_dir>/assets/.staging/`, moved into place on insert.
    staged: Option<PathBuf>,
    extension: String,
}

fn candidate_from_inline(piece: InlinePiece) -> Candidate {
    let fallback = match piece.kind {
        "html" => "Page",
        "svg" => "Picture",
        "widget" => "Widget",
        "mermaid" => "Diagram",
        _ => "Document",
    };
    Candidate {
        kind: piece.kind.to_string(),
        own_title: piece.title,
        fallback_title: fallback.to_string(),
        source: "inline",
        language: Some(piece.kind.to_string()),
        mime: mime_for_inline_kind(piece.kind).to_string(),
        size_bytes: piece.content.len() as u64,
        content_hash: sha256_hex(piece.content.as_bytes()),
        legacy_id: legacy_artifact_id(piece.kind, &piece.content),
        extension: extension_for_inline_kind(piece.kind).to_string(),
        content: Some(piece.content),
        file_path: None,
        staged: None,
    }
}

/// Hash an attached file and, when it fits, copy it into the staging folder.
fn candidate_from_file(
    data_dir: Option<&Path>,
    raw_path: &str,
    label: Option<String>,
) -> Option<Candidate> {
    let expanded = modesty_effects::expand_path(raw_path);
    let path = std::fs::canonicalize(&expanded).ok()?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let (kind, mime) = kind_and_mime_for_path(&path);
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "bin".to_string());
    let keep_copy = meta.len() <= MAX_ASSET_BLOB_BYTES;
    let staged = match (data_dir, keep_copy) {
        (Some(dir), true) => {
            let staging = dir.join("assets").join(".staging");
            std::fs::create_dir_all(&staging).ok()?;
            Some(staging.join(uuid::Uuid::new_v4().simple().to_string()))
        }
        _ => None,
    };
    let mut src = std::fs::File::open(&path).ok()?;
    let mut dst = match &staged {
        Some(p) => Some(std::fs::File::create(p).ok()?),
        None => None,
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => {
                discard_staged(staged.as_deref());
                return None;
            }
        };
        hasher.update(&buf[..n]);
        total += n as u64;
        if let Some(f) = dst.as_mut() {
            use std::io::Write as _;
            if f.write_all(&buf[..n]).is_err() || total > MAX_ASSET_BLOB_BYTES {
                // The file grew past the cap or the disk refused: keep the record, drop the copy.
                dst = None;
                discard_staged(staged.as_deref());
            }
        }
    }
    let staged = if dst.is_some() { staged } else { None };
    let path_str = path.to_string_lossy().to_string();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());
    Some(Candidate {
        kind: kind.to_string(),
        own_title: label.map(|l| clean_single_line(&l, TITLE_MAX_CHARS)),
        fallback_title: clean_single_line(&file_name, TITLE_MAX_CHARS),
        source: "file",
        language: None,
        mime: mime.to_string(),
        size_bytes: total,
        content_hash: hex(&hasher.finalize()),
        // The older extractors identify a file by the path the model passed.
        legacy_id: legacy_artifact_id("file", raw_path),
        content: None,
        file_path: Some(path_str),
        staged,
        extension,
    })
}

fn discard_staged(path: Option<&Path>) {
    if let Some(p) = path {
        let _ = std::fs::remove_file(p);
    }
}

/// Write candidates for one message. Returns the ids of assets created or given a new version.
fn insert_candidates(
    conn: &mut Connection,
    data_dir: Option<&Path>,
    session_id: &str,
    message_id: i64,
    at: &str,
    candidates: Vec<Candidate>,
) -> Result<Vec<String>> {
    let tx = conn.transaction()?;
    let note: Option<String> = tx
        .query_row(
            "SELECT content FROM messages
             WHERE session_id = ?1 AND role = 'user' AND id < ?2
             ORDER BY id DESC LIMIT 1",
            params![session_id, message_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| {
            clean_single_line(
                &crate::config::OutputMode::strip_turn_suffix_overlay(&raw),
                NOTE_MAX_CHARS,
            )
        })
        .filter(|n| !n.is_empty());
    let session_title: String = tx
        .query_row(
            "SELECT title FROM sessions WHERE id = ?1",
            params![session_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();

    let mut touched: Vec<String> = Vec::new();
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    for cand in candidates {
        let already: bool = tx
            .query_row(
                "SELECT 1 FROM asset_versions v JOIN assets a ON a.id = v.asset_id
                 WHERE a.session_id = ?1 AND a.kind = ?2 AND v.content_hash = ?3 LIMIT 1",
                params![session_id, cand.kind, cand.content_hash],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if already {
            discard_staged(cand.staged.as_deref());
            continue;
        }

        // Which existing asset in this chat, if any, is this a new version of?
        let match_key = match (&cand.file_path, &cand.own_title) {
            (Some(path), _) => path.clone(),
            (None, Some(title)) => title.to_lowercase(),
            (None, None) => String::new(),
        };
        let mut matched: Option<(String, u32)> = None;
        {
            let mut stmt = tx.prepare_cached(
                "SELECT a.id, a.version_count, a.match_key, v.content
                 FROM assets a
                 JOIN asset_versions v ON v.asset_id = a.id AND v.version = a.version_count
                 WHERE a.session_id = ?1 AND a.kind = ?2
                 ORDER BY a.updated_at DESC LIMIT 32",
            )?;
            let rows = stmt.query_map(params![session_id, cand.kind], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;
            let mut best_overlap = 0.0f64;
            for row in rows {
                let (id, count, key, current) = row?;
                if !match_key.is_empty() && key == match_key {
                    matched = Some((id, count));
                    break;
                }
                // Two widgets are made of the same parts: only the name says that it is the same one.
                if cand.kind == "widget" {
                    continue;
                }
                if let (Some(new_text), Some(old_text)) = (&cand.content, &current) {
                    let overlap = line_overlap(new_text, old_text);
                    if overlap >= REVISION_LINE_OVERLAP && overlap > best_overlap {
                        best_overlap = overlap;
                        matched = Some((id, count));
                    }
                }
            }
        }

        let (asset_id, version) = match matched {
            Some((id, count)) => {
                let version = count + 1;
                tx.execute(
                    "UPDATE assets SET version_count = ?1, updated_at = ?2 WHERE id = ?3",
                    params![version, at, id],
                )?;
                if let Some(title) = &cand.own_title {
                    tx.execute(
                        "UPDATE assets SET title = ?1, match_key = ?2 WHERE id = ?3",
                        params![title, match_key, id],
                    )?;
                }
                (id, version)
            }
            None => {
                let id = new_asset_id();
                let title = cand.own_title.clone().unwrap_or_else(|| {
                    // No title of its own: name it after the request that asked for it.
                    let from_request = note
                        .as_deref()
                        .filter(|_| cand.source == "inline")
                        .map(super::derive_session_title_from_prompt)
                        .filter(|t| !t.is_empty());
                    from_request.unwrap_or_else(|| cand.fallback_title.clone())
                });
                tx.execute(
                    "INSERT INTO assets(id, kind, title, match_key, session_id, session_title,
                                        pinned, version_count, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 1, ?7, ?7)",
                    params![
                        id,
                        cand.kind,
                        clean_single_line(&title, TITLE_MAX_CHARS),
                        match_key,
                        session_id,
                        session_title,
                        at
                    ],
                )?;
                (id, 1)
            }
        };

        let blob_path = match (&cand.staged, data_dir) {
            (Some(staged), Some(dir)) => {
                let rel = format!("{asset_id}/v{version}.{}", cand.extension);
                moves.push((staged.clone(), dir.join("assets").join(&rel)));
                Some(rel)
            }
            _ => None,
        };
        tx.execute(
            "INSERT INTO asset_versions(asset_id, version, source, language, mime, size_bytes,
                                        content_hash, legacy_id, content, file_path, blob_path,
                                        note, message_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                asset_id,
                version,
                cand.source,
                cand.language,
                cand.mime,
                cand.size_bytes as i64,
                cand.content_hash,
                cand.legacy_id,
                cand.content,
                cand.file_path,
                blob_path,
                note,
                message_id,
                at
            ],
        )?;
        touched.push(asset_id);
    }
    // Put the copies in place before committing, so a record never points at a missing file.
    for (from, to) in &moves {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create asset folder {}", parent.display()))?;
        }
        std::fs::rename(from, to).with_context(|| format!("store asset copy {}", to.display()))?;
    }
    tx.commit()?;
    Ok(touched)
}

fn remove_asset_dirs(data_dir: Option<&Path>, ids: &[String]) {
    let Some(dir) = data_dir else { return };
    for id in ids {
        // Ids are generated here (`ast_` + hex); refuse anything else before touching disk.
        if id.starts_with("ast_") && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            let _ = std::fs::remove_dir_all(dir.join("assets").join(id));
        }
    }
}

/// Inside `delete_session`'s transaction: drop the chat's unpinned assets and keep the
/// pinned ones with the chat's last title. Returns the ids whose stored copies must go.
pub(crate) fn release_session_assets(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
) -> Result<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    {
        let mut stmt =
            tx.prepare_cached("SELECT id FROM assets WHERE session_id = ?1 AND pinned = 0")?;
        for row in stmt.query_map(params![session_id], |r| r.get::<_, String>(0))? {
            ids.push(row?);
        }
    }
    tx.execute(
        "DELETE FROM asset_versions WHERE asset_id IN
            (SELECT id FROM assets WHERE session_id = ?1 AND pinned = 0)",
        params![session_id],
    )?;
    tx.execute(
        "DELETE FROM assets WHERE session_id = ?1 AND pinned = 0",
        params![session_id],
    )?;
    tx.execute(
        "UPDATE assets SET session_title = COALESCE(
            (SELECT NULLIF(title, '') FROM sessions WHERE id = ?1), session_title)
         WHERE session_id = ?1",
        params![session_id],
    )?;
    Ok(ids)
}

const ASSET_COLUMNS: &str = "a.id, a.kind, a.title, a.session_id,
    COALESCE(NULLIF(s.title, ''), a.session_title), a.pinned, a.version_count,
    a.created_at, a.updated_at";
const VERSION_COLUMNS: &str = "v.version, v.source, v.language, v.mime, v.size_bytes,
    v.content_hash, v.legacy_id, v.file_path, v.blob_path IS NOT NULL OR v.content IS NOT NULL,
    v.note, v.message_id, v.created_at";

fn version_from_row(r: &rusqlite::Row<'_>, base: usize) -> rusqlite::Result<AssetVersion> {
    Ok(AssetVersion {
        version: r.get(base)?,
        source: r.get(base + 1)?,
        language: r.get(base + 2)?,
        mime: r.get(base + 3)?,
        size_bytes: r.get::<_, i64>(base + 4)?.max(0) as u64,
        content_hash: r.get(base + 5)?,
        legacy_id: r.get(base + 6)?,
        file_path: r.get(base + 7)?,
        stored: r.get(base + 8)?,
        note: r.get(base + 9)?,
        message_id: r.get(base + 10)?,
        created_at: r.get(base + 11)?,
    })
}

fn asset_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Asset> {
    let kind: String = r.get(1)?;
    Ok(Asset {
        id: r.get(0)?,
        group: asset_group_for_kind(&kind).to_string(),
        kind,
        title: r.get(2)?,
        session_id: r.get(3)?,
        session_title: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        pinned: r.get(5)?,
        version_count: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        current: version_from_row(r, 9)?,
    })
}

impl SessionStore {
    /// Record any assets carried by a message that has just been saved as `message_id`.
    /// Safe to call again for the same message: identical content is never recorded twice.
    pub async fn record_message_assets(
        &self,
        session_id: &str,
        msg: &ChatMessage,
        message_id: i64,
        at: &str,
    ) -> Result<Vec<String>> {
        if !message_may_hold_assets(msg) {
            return Ok(Vec::new());
        }
        let data_dir = self.data_dir.clone();
        let mut candidates: Vec<Candidate> = Vec::new();
        if msg.role == "assistant" {
            candidates.extend(
                extract_inline_pieces(&msg.content)
                    .into_iter()
                    .map(candidate_from_inline),
            );
        } else if let Some(call_id) = msg.tool_call_id.clone() {
            let sid = session_id.to_string();
            let args = self
                .with_conn(move |conn| {
                    let mut stmt = conn.prepare_cached(
                        "SELECT tool_calls FROM messages
                         WHERE session_id = ?1 AND role = 'assistant' AND id < ?2
                               AND tool_calls IS NOT NULL
                         ORDER BY id DESC LIMIT 8",
                    )?;
                    let rows =
                        stmt.query_map(params![sid, message_id], |r| r.get::<_, String>(0))?;
                    for raw in rows {
                        if let Some(found) = file_attach_args(&raw?, &call_id) {
                            return Ok(Some(found));
                        }
                    }
                    Ok(None)
                })
                .await?;
            if let Some((path, label)) = args {
                let dir = data_dir.clone();
                let cand = tokio::task::spawn_blocking(move || {
                    candidate_from_file(dir.as_deref(), &path, label)
                })
                .await
                .context("asset file copy task panicked")?;
                candidates.extend(cand);
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let sid = session_id.to_string();
        let at = at.to_string();
        self.with_conn(move |conn| {
            let staged: Vec<PathBuf> = candidates.iter().filter_map(|c| c.staged.clone()).collect();
            let res =
                insert_candidates(conn, data_dir.as_deref(), &sid, message_id, &at, candidates);
            if res.is_err() {
                // Staged copies that were never moved into place are leftovers.
                for p in &staged {
                    discard_staged(Some(p));
                }
            }
            res
        })
        .await
    }

    /// Record assets from every saved message not looked at yet (older chats, imports,
    /// forks). Returns how many assets were created or given a new version.
    pub async fn sync_assets(&self) -> Result<usize> {
        let mut total = 0usize;
        loop {
            let batch: Vec<(i64, String, ChatMessage, String)> = self
                .with_conn(|conn| {
                    let mark: i64 = conn
                        .query_row(
                            "SELECT value FROM asset_state WHERE key = ?1",
                            params![SCAN_MARK_KEY],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    let mut stmt = conn.prepare_cached(
                        "SELECT id, session_id, role, content, name, tool_call_id, created_at
                         FROM messages WHERE id > ?1 ORDER BY id ASC LIMIT 500",
                    )?;
                    let rows = stmt.query_map(params![mark], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            ChatMessage {
                                role: r.get(2)?,
                                content: r.get(3)?,
                                reasoning_content: None,
                                tool_call_id: r.get(5)?,
                                name: r.get(4)?,
                                tool_calls: None,
                                images: None,
                                tir_hops: None,
                            },
                            r.get::<_, String>(6)?,
                        ))
                    })?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(Into::into)
                })
                .await?;
            let Some(last_id) = batch.last().map(|b| b.0) else {
                return Ok(total);
            };
            for (id, session_id, msg, at) in &batch {
                match self.record_message_assets(session_id, msg, *id, at).await {
                    Ok(ids) => total += ids.len(),
                    Err(e) => tracing::warn!("asset scan skipped message {id}: {e:#}"),
                }
            }
            self.with_conn(move |conn| {
                conn.execute(
                    "INSERT INTO asset_state(key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value
                     WHERE CAST(excluded.value AS INTEGER) > CAST(asset_state.value AS INTEGER)",
                    params![SCAN_MARK_KEY, last_id.to_string()],
                )?;
                Ok(())
            })
            .await?;
        }
    }

    /// Assets, newest first, with the total that match the filters.
    pub async fn list_assets(&self, query: AssetQuery) -> Result<(Vec<Asset>, usize)> {
        self.with_reader(move |conn| {
            let mut wheres: Vec<String> = Vec::new();
            let mut args: Vec<SqlValue> = Vec::new();
            let mut kinds: Vec<String> = Vec::new();
            if let Some(group) = query.group.as_deref().filter(|g| !g.is_empty()) {
                kinds.extend(kinds_for_group(group).iter().map(|k| k.to_string()));
                if kinds.is_empty() {
                    return Ok((Vec::new(), 0));
                }
            }
            if let Some(kind) = query.kind.as_deref().filter(|k| !k.is_empty()) {
                kinds = vec![kind.to_string()];
            }
            if !kinds.is_empty() {
                let marks = vec!["?"; kinds.len()].join(", ");
                wheres.push(format!("a.kind IN ({marks})"));
                args.extend(kinds.into_iter().map(SqlValue::Text));
            }
            if let Some(pinned) = query.pinned {
                wheres.push("a.pinned = ?".to_string());
                args.push(SqlValue::Integer(pinned as i64));
            }
            if let Some(sid) = query.session_id.filter(|s| !s.is_empty()) {
                wheres.push("a.session_id = ?".to_string());
                args.push(SqlValue::Text(sid));
            }
            if let Some(q) = query
                .search
                .as_deref()
                .map(str::trim)
                .filter(|q| !q.is_empty())
            {
                wheres.push("instr(lower(a.title), lower(?)) > 0".to_string());
                args.push(SqlValue::Text(q.to_string()));
            }
            let where_sql = if wheres.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", wheres.join(" AND "))
            };
            let total: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM assets a {where_sql}"),
                params_from_iter(args.iter()),
                |r| r.get(0),
            )?;
            let limit = query.limit.clamp(1, 500) as i64;
            let sql = format!(
                "SELECT {ASSET_COLUMNS}, {VERSION_COLUMNS}
                 FROM assets a
                 JOIN asset_versions v ON v.asset_id = a.id AND v.version = a.version_count
                 LEFT JOIN sessions s ON s.id = a.session_id
                 {where_sql}
                 ORDER BY a.updated_at DESC, a.id DESC LIMIT ? OFFSET ?"
            );
            args.push(SqlValue::Integer(limit));
            args.push(SqlValue::Integer(query.offset as i64));
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(args.iter()), asset_from_row)?;
            let assets = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((assets, total.max(0) as usize))
        })
        .await
    }

    pub async fn get_asset(&self, id: &str) -> Result<Option<Asset>> {
        let id = id.to_string();
        self.with_reader(move |conn| {
            let sql = format!(
                "SELECT {ASSET_COLUMNS}, {VERSION_COLUMNS}
                 FROM assets a
                 JOIN asset_versions v ON v.asset_id = a.id AND v.version = a.version_count
                 LEFT JOIN sessions s ON s.id = a.session_id
                 WHERE a.id = ?1"
            );
            Ok(conn
                .query_row(&sql, params![id], asset_from_row)
                .optional()?)
        })
        .await
    }

    /// The asset and version number holding exactly this inline text, newest match first.
    /// Lets a surface that only has the text of a piece (a chat message) find its record.
    pub async fn find_asset_by_content(
        &self,
        kind: &str,
        content: &str,
    ) -> Result<Option<(Asset, u32)>> {
        let kind = kind.to_string();
        let hash = sha256_hex(content.as_bytes());
        let found: Option<(String, u32)> = self
            .with_reader(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT v.asset_id, v.version FROM asset_versions v
                         JOIN assets a ON a.id = v.asset_id
                         WHERE v.content_hash = ?1 AND a.kind = ?2
                         ORDER BY v.created_at DESC LIMIT 1",
                        params![hash, kind],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?)
            })
            .await?;
        let Some((id, version)) = found else {
            return Ok(None);
        };
        Ok(self.get_asset(&id).await?.map(|a| (a, version)))
    }

    /// Every version of an asset, oldest first.
    pub async fn list_asset_versions(&self, id: &str) -> Result<Vec<AssetVersion>> {
        let id = id.to_string();
        self.with_reader(move |conn| {
            let sql = format!(
                "SELECT {VERSION_COLUMNS} FROM asset_versions v
                 WHERE v.asset_id = ?1 ORDER BY v.version ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![id], |r| version_from_row(r, 0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    /// The bytes of one version (the newest when `version` is `None`). `None` when the
    /// asset is unknown or no copy of an attached file was kept.
    pub async fn asset_content(
        &self,
        id: &str,
        version: Option<u32>,
    ) -> Result<Option<AssetContent>> {
        let id = id.to_string();
        let data_dir = self.data_dir.clone();
        self.with_reader(move |conn| {
            let row = conn
                .query_row(
                    "SELECT a.title, a.kind, v.mime, v.content, v.blob_path, v.file_path
                     FROM assets a JOIN asset_versions v ON v.asset_id = a.id
                     WHERE a.id = ?1 AND v.version = COALESCE(?2, a.version_count)",
                    params![id, version],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, Option<String>>(5)?,
                        ))
                    },
                )
                .optional()?;
            let Some((title, kind, mime, content, blob_path, file_path)) = row else {
                return Ok(None);
            };
            if let Some(text) = content {
                let file_name = format!("{title}.{}", extension_for_inline_kind(&kind));
                return Ok(Some(AssetContent {
                    mime,
                    file_name,
                    body: AssetBody::Text(text),
                }));
            }
            let (Some(rel), Some(dir)) = (blob_path, data_dir.as_deref()) else {
                return Ok(None);
            };
            let file_name = file_path
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or(title);
            Ok(Some(AssetContent {
                mime,
                file_name,
                body: AssetBody::File(dir.join("assets").join(rel)),
            }))
        })
        .await
    }

    /// Pin or unpin. A pinned asset is kept when its chat is deleted.
    pub async fn set_asset_pinned(&self, id: &str, pinned: bool) -> Result<bool> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE assets SET pinned = ?1 WHERE id = ?2",
                params![pinned, id],
            )?;
            Ok(n > 0)
        })
        .await
    }

    pub async fn rename_asset(&self, id: &str, title: &str) -> Result<bool> {
        let id = id.to_string();
        let title = clean_single_line(title, TITLE_MAX_CHARS);
        if title.is_empty() {
            anyhow::bail!("asset title cannot be empty");
        }
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE assets SET title = ?1 WHERE id = ?2",
                params![title, id],
            )?;
            Ok(n > 0)
        })
        .await
    }

    /// Delete an asset, all its versions and their stored copies.
    pub async fn delete_asset(&self, id: &str) -> Result<bool> {
        let id = id.to_string();
        let data_dir = self.data_dir.clone();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM asset_versions WHERE asset_id = ?1",
                params![id],
            )?;
            let n = tx.execute("DELETE FROM assets WHERE id = ?1", params![id])?;
            tx.commit()?;
            if n > 0 {
                remove_asset_dirs(data_dir.as_deref(), &[id]);
            }
            Ok(n > 0)
        })
        .await
    }

    pub(crate) fn remove_asset_copies(&self, ids: &[String]) {
        remove_asset_dirs(self.data_dir.as_deref(), ids);
    }
}

/// One thing Modesty did while making a version, in plain words.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CraftStep {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub tool: String,
}

/// Something a version was built from: a file or web page read during the turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CraftSource {
    pub label: String,
    /// `file`, `web`, or `asset` (a file that is itself a recorded piece).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
}

/// A later piece in the same chat that read this one while it was made.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CraftUse {
    pub asset_id: String,
    pub title: String,
    pub kind: String,
    pub version: u32,
}

/// How one version of an asset was made, read back from the turn that produced it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssetCraft {
    pub version: u32,
    /// Time from the request to the message that carried the piece.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    pub steps: Vec<CraftStep>,
    pub built_from: Vec<CraftSource>,
    pub used_in: Vec<CraftUse>,
}

const CRAFT_MAX_STEPS: usize = 40;
const CRAFT_MAX_SOURCES: usize = 20;
const CRAFT_MAX_USES: usize = 12;
const CRAFT_DETAIL_CHARS: usize = 90;

/// `(tool name, arguments)` for every call in a message's `tool_calls` JSON.
fn parse_tool_calls(tool_calls_json: &str) -> Vec<(String, Value)> {
    let Ok(calls) = serde_json::from_str::<Value>(tool_calls_json) else {
        return Vec::new();
    };
    let Some(list) = calls.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for call in list {
        let fn_obj = call.get("function").unwrap_or(call);
        let Some(name) = fn_obj
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| call.get("name").and_then(Value::as_str))
        else {
            continue;
        };
        let raw = fn_obj
            .get("arguments")
            .or_else(|| fn_obj.get("input"))
            .or_else(|| call.get("arguments"))
            .or_else(|| call.get("input"));
        let args = match raw {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
            Some(v @ Value::Object(_)) => v.clone(),
            _ => Value::Null,
        };
        out.push((name.to_string(), args));
    }
    out
}

fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| args.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
}

fn base_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    clean_single_line(if name.is_empty() { path } else { name }, 60)
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit('@').next().unwrap_or(host);
    clean_single_line(host.trim_start_matches("www."), 60)
}

const READ_TOOLS: &[&str] = &["read_file", "view_file", "open_file", "cat_file"];
const PATH_KEYS: &[&str] = &["path", "file_path", "file", "filename"];

/// The file a read-type call read, if it is one.
fn read_target<'a>(name: &str, args: &'a Value) -> Option<&'a str> {
    READ_TOOLS
        .contains(&name)
        .then(|| arg_str(args, PATH_KEYS))
        .flatten()
}

/// A path from a tool call the way `canonicalize` wrote it into `file_path`: on Windows with
/// `\\?\` in front.
fn stored_path(path: &str) -> String {
    if cfg!(windows) && !path.starts_with(r"\\") {
        format!(r"\\?\{}", path.replace('/', r"\"))
    } else {
        path.to_string()
    }
}

/// A tool call in plain words. `None` for calls that are not worth a line.
fn describe_step(name: &str, args: &Value) -> Option<CraftStep> {
    let quoted = |keys: &[&str]| arg_str(args, keys).map(|q| clean_single_line(q, 60));
    let path = arg_str(args, PATH_KEYS);
    let (label, detail): (String, Option<String>) = match name {
        "file_attach" | "ask_user" => return None,
        n if READ_TOOLS.contains(&n) => (
            path.map_or("Read a file".into(), |p| format!("Read {}", base_name(p))),
            None,
        ),
        "write_file" => (
            path.map_or("Wrote a file".into(), |p| format!("Wrote {}", base_name(p))),
            None,
        ),
        "edit_file" => (
            path.map_or("Edited a file".into(), |p| {
                format!("Edited {}", base_name(p))
            }),
            None,
        ),
        "search_files" => (
            quoted(&["query", "pattern", "q"]).map_or("Searched the files".into(), |q| {
                format!("Searched the files for “{q}”")
            }),
            None,
        ),
        "list_dir" => (
            path.map_or("Looked through a folder".into(), |p| {
                format!("Looked through {}", base_name(p))
            }),
            None,
        ),
        "web_search" => (
            quoted(&["query", "q"]).map_or("Searched the web".into(), |q| {
                format!("Searched the web for “{q}”")
            }),
            None,
        ),
        "web_fetch" | "browser_open" | "browser_download_url" => (
            arg_str(args, &["url"])
                .map_or("Read a web page".into(), |u| format!("Read {}", host_of(u))),
            None,
        ),
        n if n.starts_with("browser_") => ("Used the browser".into(), None),
        "exec" => (
            "Ran a command".into(),
            arg_str(args, &["command", "cmd"]).map(|c| clean_single_line(c, CRAFT_DETAIL_CHARS)),
        ),
        n if n.starts_with("subagent") => (
            "Asked a helper".into(),
            arg_str(args, &["task", "prompt", "goal"])
                .map(|c| clean_single_line(c, CRAFT_DETAIL_CHARS)),
        ),
        n if n.starts_with("memory_") => ("Checked its memory".into(), None),
        other => {
            let words = other.replace('_', " ");
            let mut chars = words.chars();
            let first = chars.next()?;
            let label = first.to_uppercase().collect::<String>() + chars.as_str();
            (clean_single_line(&label, 60), None)
        }
    };
    Some(CraftStep {
        label,
        detail: detail.filter(|d| !d.is_empty()),
        tool: name.to_string(),
    })
}

/// `(session id, version, note, message id, file path)` of the version being described.
type CraftRow = (
    Option<String>,
    u32,
    Option<String>,
    Option<i64>,
    Option<String>,
);

struct TurnCalls {
    asked_at: Option<String>,
    calls: Vec<(String, Value)>,
}

/// The tool calls of the turn that ended with `message_id`: everything after the last
/// request before it.
fn turn_calls(conn: &Connection, session_id: &str, message_id: i64) -> Result<TurnCalls> {
    let asked: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, created_at FROM messages
             WHERE session_id = ?1 AND role = 'user' AND id < ?2
             ORDER BY id DESC LIMIT 1",
            params![session_id, message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let from = asked.as_ref().map_or(0, |(id, _)| *id);
    let mut stmt = conn.prepare(
        "SELECT tool_calls FROM messages
         WHERE session_id = ?1 AND id > ?2 AND id <= ?3 AND role = 'assistant'
           AND tool_calls IS NOT NULL AND tool_calls <> ''
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![session_id, from, message_id], |r| {
        r.get::<_, String>(0)
    })?;
    let mut calls = Vec::new();
    for raw in rows {
        calls.extend(parse_tool_calls(&raw?));
    }
    Ok(TurnCalls {
        asked_at: asked.map(|(_, at)| at),
        calls,
    })
}

fn seconds_between(from: &str, to: &str) -> Option<u64> {
    let a = chrono::DateTime::parse_from_rfc3339(from).ok()?;
    let b = chrono::DateTime::parse_from_rfc3339(to).ok()?;
    u64::try_from((b - a).num_seconds()).ok()
}

impl SessionStore {
    /// How a version was made (the newest when `version` is `None`): the request, how long
    /// the turn took, what Modesty did, what it read, and which later pieces in the chat
    /// read this one. `None` when the asset or version is unknown.
    pub async fn asset_craft(&self, id: &str, version: Option<u32>) -> Result<Option<AssetCraft>> {
        let id = id.to_string();
        self.with_reader(move |conn| {
            let row: Option<CraftRow> = conn
                .query_row(
                    "SELECT a.session_id, v.version, v.note, v.message_id, v.file_path
                     FROM assets a JOIN asset_versions v ON v.asset_id = a.id
                     WHERE a.id = ?1 AND v.version = COALESCE(?2, a.version_count)",
                    params![id, version],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((session_id, version, note, message_id, file_path)) = row else {
                return Ok(None);
            };
            let mut craft = AssetCraft {
                version,
                seconds: None,
                request: note,
                steps: Vec::new(),
                built_from: Vec::new(),
                used_in: Vec::new(),
            };
            let (Some(session_id), Some(message_id)) = (session_id, message_id) else {
                return Ok(Some(craft));
            };
            let turn = turn_calls(conn, &session_id, message_id)?;
            let made_at: Option<String> = conn
                .query_row(
                    "SELECT created_at FROM messages WHERE id = ?1 AND session_id = ?2",
                    params![message_id, session_id],
                    |r| r.get(0),
                )
                .optional()?;
            craft.seconds = match (&turn.asked_at, &made_at) {
                (Some(a), Some(b)) => seconds_between(a, b),
                _ => None,
            };

            let mut seen_sources: HashSet<String> = HashSet::new();
            for (name, args) in &turn.calls {
                if craft.steps.len() < CRAFT_MAX_STEPS {
                    if let Some(step) = describe_step(name, args) {
                        if craft.steps.last() != Some(&step) {
                            craft.steps.push(step);
                        }
                    }
                }
                if craft.built_from.len() >= CRAFT_MAX_SOURCES {
                    continue;
                }
                if let Some(path) = read_target(name, args).map(stored_path) {
                    let path = path.as_str();
                    if file_path.as_deref() == Some(path) || !seen_sources.insert(path.to_string())
                    {
                        continue;
                    }
                    let other: Option<(String, String)> = conn
                        .query_row(
                            "SELECT a.id, a.title FROM asset_versions v
                             JOIN assets a ON a.id = v.asset_id
                             WHERE v.file_path = ?1 AND a.id <> ?2
                             ORDER BY a.updated_at DESC LIMIT 1",
                            params![path, id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    craft.built_from.push(match other {
                        Some((asset_id, title)) => CraftSource {
                            label: title,
                            kind: "asset".into(),
                            detail: Some(base_name(path)),
                            asset_id: Some(asset_id),
                        },
                        None => CraftSource {
                            label: base_name(path),
                            kind: "file".into(),
                            detail: None,
                            asset_id: None,
                        },
                    });
                } else if matches!(
                    name.as_str(),
                    "web_fetch" | "browser_open" | "browser_download_url"
                ) {
                    if let Some(url) = arg_str(args, &["url"]) {
                        if seen_sources.insert(url.to_string()) {
                            craft.built_from.push(CraftSource {
                                label: host_of(url),
                                kind: "web".into(),
                                detail: Some(clean_single_line(url, CRAFT_DETAIL_CHARS)),
                                asset_id: None,
                            });
                        }
                    }
                }
            }

            // Later pieces in this chat whose making read this piece's file.
            if let Some(path) = file_path.as_deref() {
                let mut stmt = conn.prepare(
                    "SELECT a.id, a.title, a.kind, v.version, v.message_id
                     FROM asset_versions v JOIN assets a ON a.id = v.asset_id
                     WHERE a.session_id = ?1 AND a.id <> ?2 AND v.message_id > ?3
                     ORDER BY v.message_id ASC LIMIT 60",
                )?;
                let later = stmt
                    .query_map(params![session_id, id, message_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, u32>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (asset_id, title, kind, ver, mid) in later {
                    if craft.used_in.len() >= CRAFT_MAX_USES
                        || craft.used_in.iter().any(|u| u.asset_id == asset_id)
                    {
                        continue;
                    }
                    let read_it =
                        turn_calls(conn, &session_id, mid)?
                            .calls
                            .iter()
                            .any(|(name, args)| {
                                read_target(name, args).map(stored_path).as_deref() == Some(path)
                            });
                    if read_it {
                        craft.used_in.push(CraftUse {
                            asset_id,
                            title,
                            kind,
                            version: ver,
                        });
                    }
                }
            }
            Ok(Some(craft))
        })
        .await
    }

    /// The pieces made or revised since the last request in a chat, newest first. Used to
    /// tell other devices what a finished turn produced.
    pub async fn assets_from_latest_turn(&self, session_id: &str) -> Result<Vec<Asset>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            let sql = format!(
                "SELECT {ASSET_COLUMNS}, {VERSION_COLUMNS}
                 FROM assets a
                 JOIN asset_versions v ON v.asset_id = a.id AND v.version = a.version_count
                 LEFT JOIN sessions s ON s.id = a.session_id
                 WHERE a.session_id = ?1
                   AND v.message_id > COALESCE(
                       (SELECT MAX(id) FROM messages WHERE session_id = ?1 AND role = 'user'), 0)
                 ORDER BY v.message_id DESC, a.updated_at DESC
                 LIMIT 8"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![session_id], asset_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    /// Make an older version the newest one again, as a new version with the same content.
    /// The file on disk that an attached piece came from is not touched. `None` when the
    /// asset is unknown or `version` is not an older version of it.
    pub async fn restore_asset_version(&self, id: &str, version: u32) -> Result<Option<Asset>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            let count: Option<u32> = tx
                .query_row(
                    "SELECT version_count FROM assets WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(count) = count else { return Ok(None) };
            if version == 0 || version >= count {
                return Ok(None);
            }
            let at = chrono::Utc::now().to_rfc3339();
            let n = tx.execute(
                "INSERT INTO asset_versions(asset_id, version, source, language, mime, size_bytes,
                                            content_hash, legacy_id, content, file_path, blob_path,
                                            note, message_id, created_at)
                 SELECT asset_id, ?3, source, language, mime, size_bytes, content_hash, legacy_id,
                        content, file_path, blob_path, ?4, NULL, ?5
                 FROM asset_versions WHERE asset_id = ?1 AND version = ?2",
                params![
                    id,
                    version,
                    count + 1,
                    format!("Restored version {version}"),
                    at
                ],
            )?;
            if n == 0 {
                return Ok(None);
            }
            tx.execute(
                "UPDATE assets SET version_count = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, count + 1, at],
            )?;
            tx.commit()?;
            let sql = format!(
                "SELECT {ASSET_COLUMNS}, {VERSION_COLUMNS}
                 FROM assets a
                 JOIN asset_versions v ON v.asset_id = a.id AND v.version = a.version_count
                 LEFT JOIN sessions s ON s.id = a.session_id
                 WHERE a.id = ?1"
            );
            Ok(conn
                .query_row(&sql, params![id], asset_from_row)
                .optional()?)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content: content.into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }
    }

    fn page(title: &str, body_lines: &[&str]) -> String {
        format!(
            "Here it is.\n```html\n<!doctype html>\n<html><head><title>{title}</title></head>\n<body>\n{}\n</body></html>\n```\nDone.",
            body_lines.join("\n")
        )
    }

    async fn all(store: &SessionStore) -> Vec<Asset> {
        store
            .list_assets(AssetQuery {
                limit: 100,
                ..Default::default()
            })
            .await
            .unwrap()
            .0
    }

    #[test]
    fn finds_inline_pieces_and_skips_plain_code() {
        let content = "Intro\n```rust\nfn main() {}\n```\n```svg\n<svg><title>Logo</title></svg>\n```\n```mermaid\ngraph TD; A-->B\n```\n<!DOCTYPE html>\n<html><body>raw</body>\n</html>\ntail";
        let pieces = extract_inline_pieces(content);
        let kinds: Vec<&str> = pieces.iter().map(|p| p.kind).collect();
        assert_eq!(kinds, vec!["svg", "mermaid", "html"]);
        assert_eq!(pieces[0].title.as_deref(), Some("Logo"));
        assert!(pieces[2].content.ends_with("</html>"));
    }

    #[test]
    fn legacy_id_matches_the_older_extractors() {
        // First 12 bytes of SHA-256("html|<p>hi</p>").
        let id = legacy_artifact_id("html", "<p>hi</p>");
        assert_eq!(id.len(), 24);
        assert_eq!(id, hex(&Sha256::digest(b"html|<p>hi</p>")[..12]));
    }

    #[test]
    fn line_overlap_separates_revisions_from_new_work() {
        let a = "one\ntwo\nthree\nfour";
        assert!(line_overlap(a, "one\ntwo\nthree\nFOUR") >= REVISION_LINE_OVERLAP);
        assert!(line_overlap(a, "alpha\nbeta\ngamma") < REVISION_LINE_OVERLAP);
        assert_eq!(line_overlap("", a), 0.0);
    }

    #[tokio::test]
    async fn saving_a_message_records_an_asset_named_by_its_title() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        store
            .append_message(&sid, &msg("user", "Build me a budget page"))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", &page("Trip budget", &["<p>a</p>"])))
            .await
            .unwrap();
        let assets = all(&store).await;
        assert_eq!(assets.len(), 1);
        let a = &assets[0];
        assert_eq!((a.kind.as_str(), a.group.as_str()), ("html", "page"));
        assert_eq!(a.title, "Trip budget");
        assert_eq!(a.version_count, 1);
        assert_eq!(a.current.note.as_deref(), Some("Build me a budget page"));
        assert!(a.current.stored);
        let content = store.asset_content(&a.id, None).await.unwrap().unwrap();
        assert!(matches!(content.body, AssetBody::Text(t) if t.contains("<title>Trip budget")));
        assert_eq!(content.file_name, "Trip budget.html");
    }

    #[tokio::test]
    async fn a_revision_becomes_a_new_version_and_a_repeat_is_ignored() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        let v1 = page("Trip budget", &["<p>flights</p>", "<p>hotel</p>"]);
        let v2 = page(
            "Trip budget",
            &["<p>flights</p>", "<p>hotel</p>", "<p>food</p>"],
        );
        store
            .append_message(&sid, &msg("assistant", &v1))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("user", "Add food"))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", &v2))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", &v1))
            .await
            .unwrap();
        let assets = all(&store).await;
        assert_eq!(assets.len(), 1, "one asset with versions, not three");
        assert_eq!(assets[0].version_count, 2);
        let versions = store.list_asset_versions(&assets[0].id).await.unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[1].note.as_deref(), Some("Add food"));
        let first = store
            .asset_content(&assets[0].id, Some(1))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first.body, AssetBody::Text(t) if !t.contains("food")));
        let AssetBody::Text(v1_text) = store
            .asset_content(&assets[0].id, Some(1))
            .await
            .unwrap()
            .unwrap()
            .body
        else {
            panic!("inline text expected");
        };
        let (hit, hit_version) = store
            .find_asset_by_content("html", &v1_text)
            .await
            .unwrap()
            .expect("the first version is found by its text");
        assert_eq!((hit.id.as_str(), hit_version), (assets[0].id.as_str(), 1));
        assert!(store
            .find_asset_by_content("html", "<p>nope</p>")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn untitled_pieces_match_by_shared_lines_and_unrelated_work_stays_separate() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        let svg = |extra: &str| {
            format!("```svg\n<svg>\n<rect width=\"10\"/>\n<circle r=\"4\"/>\n<path d=\"M0 0\"/>\n{extra}\n</svg>\n```")
        };
        store
            .append_message(&sid, &msg("user", "Draw a logo"))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", &svg("<g/>")))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", &svg("<text>hi</text>")))
            .await
            .unwrap();
        store
            .append_message(
                &sid,
                &msg(
                    "assistant",
                    "```svg\n<svg>\n<ellipse/>\n<line/>\n</svg>\n```",
                ),
            )
            .await
            .unwrap();
        let assets = all(&store).await;
        assert_eq!(assets.len(), 2);
        let counts: Vec<u32> = assets.iter().map(|a| a.version_count).collect();
        assert!(counts.contains(&2) && counts.contains(&1));
        assert!(assets.iter().all(|a| a.title == "Draw a logo"));
    }

    #[tokio::test]
    async fn an_attached_file_is_copied_and_versioned_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("data").join("sessions.db")).unwrap();
        let sid = store.create_session("New session").await.unwrap();
        let file = dir.path().join("ridge.png");
        let attach = |id: &str| {
            let mut call = msg("assistant", "");
            call.tool_calls = Some(json!([{ "id": id, "type": "function", "function": {
                "name": "file_attach",
                "arguments": json!({ "path": file.to_string_lossy(), "label": "Dusk ridge" }).to_string()
            }}]));
            let mut done = msg("tool", "attached ridge.png");
            done.name = Some("file_attach".into());
            done.tool_call_id = Some(id.into());
            (call, done)
        };
        for (id, bytes) in [("c1", b"first".as_slice()), ("c2", b"second!".as_slice())] {
            std::fs::write(&file, bytes).unwrap();
            let (call, done) = attach(id);
            store.append_message(&sid, &call).await.unwrap();
            store.append_message(&sid, &done).await.unwrap();
        }
        let assets = all(&store).await;
        assert_eq!(assets.len(), 1);
        let a = &assets[0];
        assert_eq!((a.kind.as_str(), a.group.as_str()), ("image", "picture"));
        assert_eq!((a.title.as_str(), a.version_count), ("Dusk ridge", 2));
        assert_eq!(a.current.size_bytes, 7);
        // The first version's copy survives the file being overwritten.
        let v1 = store.asset_content(&a.id, Some(1)).await.unwrap().unwrap();
        let AssetBody::File(copy) = v1.body else {
            panic!("expected a stored copy")
        };
        assert_eq!(std::fs::read(&copy).unwrap(), b"first");
        assert_eq!(v1.mime, "image/png");
        assert!(store.delete_asset(&a.id).await.unwrap());
        assert!(!copy.exists());
        assert!(all(&store).await.is_empty());
    }

    #[tokio::test]
    async fn a_failed_attach_records_nothing() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        let mut denied = msg("tool", "denied: path is outside the workspace");
        denied.name = Some("file_attach".into());
        denied.tool_call_id = Some("c1".into());
        store.append_message(&sid, &denied).await.unwrap();
        assert!(all(&store).await.is_empty());
    }

    #[tokio::test]
    async fn deleting_a_chat_keeps_only_pinned_assets() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        store
            .append_message(&sid, &msg("user", "Lisbon trip"))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", &page("Keep me", &["<p>1</p>"])))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", "```mermaid\ngraph TD; A-->B\n```"))
            .await
            .unwrap();
        let keep = all(&store)
            .await
            .into_iter()
            .find(|a| a.title == "Keep me")
            .unwrap();
        assert!(store.set_asset_pinned(&keep.id, true).await.unwrap());
        assert!(store.delete_session(&sid).await.unwrap());
        let left = all(&store).await;
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, keep.id);
        assert!(left[0].pinned);
        assert_eq!(left[0].session_title, "Lisbon trip");
    }

    #[tokio::test]
    async fn list_filters_by_group_pin_and_search() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        store
            .append_message(&sid, &msg("assistant", &page("Budget", &["<p>1</p>"])))
            .await
            .unwrap();
        store
            .append_message(
                &sid,
                &msg("assistant", "```svg\n<svg><title>Logo</title></svg>\n```"),
            )
            .await
            .unwrap();
        let q = |group: Option<&str>, search: Option<&str>, pinned: Option<bool>| AssetQuery {
            group: group.map(str::to_string),
            search: search.map(str::to_string),
            pinned,
            limit: 10,
            ..Default::default()
        };
        let (pages, total) = store
            .list_assets(q(Some("page"), None, None))
            .await
            .unwrap();
        assert_eq!((pages.len(), total), (1, 1));
        assert_eq!(pages[0].title, "Budget");
        assert_eq!(
            store
                .list_assets(q(None, Some("LOG"), None))
                .await
                .unwrap()
                .1,
            1
        );
        assert_eq!(
            store
                .list_assets(q(None, None, Some(true)))
                .await
                .unwrap()
                .1,
            0
        );
        assert_eq!(
            store
                .list_assets(q(Some("nonsense"), None, None))
                .await
                .unwrap()
                .1,
            0
        );
        assert!(store
            .rename_asset(&pages[0].id, "  Lisbon   budget ")
            .await
            .unwrap());
        assert_eq!(
            store.get_asset(&pages[0].id).await.unwrap().unwrap().title,
            "Lisbon budget"
        );
    }

    #[tokio::test]
    async fn sync_picks_up_messages_saved_without_the_hook_and_is_repeatable() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        let body = page("Old work", &["<p>1</p>"]);
        let s = sid.clone();
        store
            .with_conn(move |conn| {
                conn.execute(
                    "INSERT INTO messages(session_id, role, content, created_at)
                     VALUES (?1, 'assistant', ?2, '2026-01-01T00:00:00+00:00')",
                    params![s, body],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(all(&store).await.is_empty());
        assert_eq!(store.sync_assets().await.unwrap(), 1);
        assert_eq!(store.sync_assets().await.unwrap(), 0);
        let assets = all(&store).await;
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].created_at, "2026-01-01T00:00:00+00:00");
    }
    #[test]
    fn tool_calls_read_as_plain_steps() {
        let step =
            |name: &str, args: Value| describe_step(name, &args).map(|s| (s.label, s.detail));
        assert_eq!(
            step("read_file", json!({ "path": "/home/u/trip/flights.md" })),
            Some(("Read flights.md".into(), None))
        );
        assert_eq!(
            step("web_search", json!({ "query": "lisbon  tram\nprices" })),
            Some(("Searched the web for “lisbon tram prices”".into(), None))
        );
        assert_eq!(
            step(
                "web_fetch",
                json!({ "url": "https://www.example.org/a/b?c=1" })
            ),
            Some(("Read example.org".into(), None))
        );
        assert_eq!(
            step("exec", json!({ "command": "python3 sum.py" })),
            Some(("Ran a command".into(), Some("python3 sum.py".into())))
        );
        assert_eq!(
            step("render_chart", Value::Null),
            Some(("Render chart".into(), None))
        );
        assert_eq!(step("file_attach", json!({ "path": "/x.png" })), None);
        // Arguments arrive as a JSON string or as an object.
        let calls = parse_tool_calls(
            r#"[{"id":"a","function":{"name":"read_file","arguments":"{\"path\":\"/n.md\"}"}},
                {"id":"b","name":"list_dir","input":{"path":"/home/u/trip/"}}]"#,
        );
        let names: Vec<&str> = calls.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["read_file", "list_dir"]);
        assert_eq!(read_target(&calls[0].0, &calls[0].1), Some("/n.md"));
        assert_eq!(
            describe_step(&calls[1].0, &calls[1].1).unwrap().label,
            "Looked through trip"
        );
    }

    #[tokio::test]
    async fn craft_tells_how_a_version_was_made_and_what_used_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("data").join("sessions.db")).unwrap();
        let sid = store.create_session("Lisbon trip").await.unwrap();
        let notes = dir.path().join("flights.md");
        let chart = dir.path().join("costs.png");
        let poster = dir.path().join("poster.png");
        std::fs::write(&notes, "flights").unwrap();
        let call = |id: &str, name: &str, args: Value| {
            let mut m = msg("assistant", "");
            m.tool_calls = Some(json!([{ "id": id, "type": "function", "function": {
                "name": name, "arguments": args.to_string()
            }}]));
            m
        };
        let result = |id: &str, name: &str, content: &str| {
            let mut m = msg("tool", content);
            m.name = Some(name.into());
            m.tool_call_id = Some(id.into());
            m
        };
        let p = |path: &std::path::Path| path.to_string_lossy().to_string();

        // Turn one: read notes, search, read them again, run a command, attach the chart.
        store
            .append_message(&sid, &msg("user", "Chart the trip costs"))
            .await
            .unwrap();
        for (id, name, args) in [
            ("c1", "read_file", json!({ "path": p(&notes) })),
            ("c2", "web_search", json!({ "query": "lisbon tram prices" })),
            (
                "c3",
                "web_fetch",
                json!({ "url": "https://www.example.org/fares" }),
            ),
            ("c4", "exec", json!({ "command": "python3 chart.py" })),
        ] {
            store
                .append_message(&sid, &call(id, name, args))
                .await
                .unwrap();
            store
                .append_message(&sid, &result(id, name, "ok"))
                .await
                .unwrap();
        }
        std::fs::write(&chart, b"chart").unwrap();
        store
            .append_message(
                &sid,
                &call(
                    "c5",
                    "file_attach",
                    json!({ "path": p(&chart), "label": "Trip costs" }),
                ),
            )
            .await
            .unwrap();
        store
            .append_message(&sid, &result("c5", "file_attach", "attached costs.png"))
            .await
            .unwrap();

        // Turn two: a poster made after reading the chart.
        store
            .append_message(&sid, &msg("user", "Now a poster"))
            .await
            .unwrap();
        store
            .append_message(&sid, &call("d1", "read_file", json!({ "path": p(&chart) })))
            .await
            .unwrap();
        store
            .append_message(&sid, &result("d1", "read_file", "ok"))
            .await
            .unwrap();
        std::fs::write(&poster, b"poster").unwrap();
        store
            .append_message(
                &sid,
                &call(
                    "d2",
                    "file_attach",
                    json!({ "path": p(&poster), "label": "Trip poster" }),
                ),
            )
            .await
            .unwrap();
        store
            .append_message(&sid, &result("d2", "file_attach", "attached poster.png"))
            .await
            .unwrap();

        let assets = all(&store).await;
        let costs = assets.iter().find(|a| a.title == "Trip costs").unwrap();
        let made = assets.iter().find(|a| a.title == "Trip poster").unwrap();

        let craft = store.asset_craft(&costs.id, None).await.unwrap().unwrap();
        assert_eq!(craft.version, 1);
        assert_eq!(craft.request.as_deref(), Some("Chart the trip costs"));
        assert!(craft.seconds.is_some());
        let labels: Vec<&str> = craft.steps.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Read flights.md",
                "Searched the web for “lisbon tram prices”",
                "Read example.org",
                "Ran a command"
            ]
        );
        let sources: Vec<(&str, &str)> = craft
            .built_from
            .iter()
            .map(|s| (s.kind.as_str(), s.label.as_str()))
            .collect();
        assert_eq!(
            sources,
            vec![("file", "flights.md"), ("web", "example.org")]
        );
        assert_eq!(craft.used_in.len(), 1);
        assert_eq!(craft.used_in[0].asset_id, made.id);

        // The poster was built from the chart, which is itself a recorded piece.
        let craft = store.asset_craft(&made.id, Some(1)).await.unwrap().unwrap();
        assert_eq!(craft.steps.len(), 1);
        assert_eq!(craft.built_from.len(), 1);
        assert_eq!(craft.built_from[0].kind, "asset");
        assert_eq!(craft.built_from[0].label, "Trip costs");
        assert_eq!(
            craft.built_from[0].asset_id.as_deref(),
            Some(costs.id.as_str())
        );
        assert!(craft.used_in.is_empty());

        // Only the poster came out of the latest turn.
        let latest = store.assets_from_latest_turn(&sid).await.unwrap();
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0].id, made.id);
        store
            .append_message(&sid, &msg("user", "Thanks"))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("assistant", "Any time."))
            .await
            .unwrap();
        assert!(store
            .assets_from_latest_turn(&sid)
            .await
            .unwrap()
            .is_empty());

        assert!(store
            .asset_craft(&costs.id, Some(9))
            .await
            .unwrap()
            .is_none());
        assert!(store
            .asset_craft("ast_missing", None)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn restoring_an_older_version_adds_it_as_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("data").join("sessions.db")).unwrap();
        let sid = store.create_session("New session").await.unwrap();
        store
            .append_message(&sid, &msg("user", "Build a budget page"))
            .await
            .unwrap();
        store
            .append_message(
                &sid,
                &msg(
                    "assistant",
                    &page("Budget", &["<p>one</p>", "<p>two</p>", "<p>three</p>"]),
                ),
            )
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("user", "Add a fourth line"))
            .await
            .unwrap();
        store
            .append_message(
                &sid,
                &msg(
                    "assistant",
                    &page(
                        "Budget",
                        &["<p>one</p>", "<p>two</p>", "<p>three</p>", "<p>four</p>"],
                    ),
                ),
            )
            .await
            .unwrap();
        let asset = all(&store).await.remove(0);
        assert_eq!(asset.version_count, 2);

        // Only an older version can be restored.
        assert!(store
            .restore_asset_version(&asset.id, 2)
            .await
            .unwrap()
            .is_none());
        assert!(store
            .restore_asset_version(&asset.id, 0)
            .await
            .unwrap()
            .is_none());
        assert!(store
            .restore_asset_version("ast_missing", 1)
            .await
            .unwrap()
            .is_none());

        let restored = store
            .restore_asset_version(&asset.id, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.version_count, 3);
        assert_eq!(restored.current.version, 3);
        assert_eq!(restored.current.note.as_deref(), Some("Restored version 1"));
        let versions = store.list_asset_versions(&asset.id).await.unwrap();
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[2].content_hash, versions[0].content_hash);
        assert_ne!(versions[2].content_hash, versions[1].content_hash);
        let body = store.asset_content(&asset.id, None).await.unwrap().unwrap();
        let AssetBody::Text(text) = body.body else {
            panic!("expected inline text")
        };
        assert!(text.contains("three") && !text.contains("four"));
        // A restored version has no turn of its own, only its note.
        let craft = store.asset_craft(&asset.id, None).await.unwrap().unwrap();
        assert_eq!(craft.request.as_deref(), Some("Restored version 1"));
        assert!(craft.steps.is_empty() && craft.seconds.is_none());
    }
}
