//! Session & message persistence repository over [`SessionStore`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::runtime::turn_loop::is_trivial_greeting_or_phatic;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use modesty_rsi::TirHopRecord;

use super::{
    normalize_session_origin, ChatMessage, SessionMessageEntry, SessionReadResult,
    SessionSearchHit, SessionStore, SessionSummary, SessionTurnEntry, SessionTurnTocEntry,
};

/// What the title of a branch starts with.
const BRANCH_MARK: &str = "Branch · ";

/// Most sessions one search returns.
const SEARCH_SESSION_LIMIT: usize = 200;

/// How many `(session_id, id)` index entries can be read in the time of one lookup in the messages
/// table. Measured on a history of 54,000 messages: 35 to 45 with everything in memory, about
/// 70 with nothing cached.
const INDEX_ENTRIES_PER_LOOKUP: usize = 40;

fn session_summary_from_row(
    r: &rusqlite::Row<'_>,
    message_count: usize,
) -> rusqlite::Result<SessionSummary> {
    let origin = r
        .get::<_, Option<String>>("origin")?
        .and_then(|v| normalize_session_origin(Some(&v)));
    Ok(SessionSummary {
        id: r.get("id")?,
        title: r.get("title")?,
        updated_at: r.get("updated_at")?,
        message_count,
        scope: r.get("scope")?,
        origin,
        archived: r.get::<_, Option<String>>("archived_at")?.is_some(),
    })
}

/// The full-text index knows which messages match but not their sessions. Asking the messages table
/// costs one read of a large row per hit, so a common word reads most of the history. For those,
/// walk the sessions over the small `(session_id, id)` index instead. Both ways give the same rows in
/// the same order.
fn search_sessions(conn: &mut Connection, query: &str) -> Result<Vec<SessionSummary>> {
    // One read transaction, so a turn that is being saved cannot change the data between statements.
    let tx = conn.transaction()?;
    let hits = tx
        .prepare_cached(
            "SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?1 ORDER BY rowid",
        )?
        .query_map(params![query], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    if walk_beats_lookups(&tx, hits.len())? {
        return walk_sessions_for_hits(&tx, &hits);
    }
    let mut stmt = tx.prepare_cached(
        "SELECT s.id, s.title, s.updated_at, s.scope, s.origin, s.archived_at, COUNT(m.id) AS hit_count
         FROM sessions s
         JOIN messages m ON m.session_id = s.id
         JOIN messages_fts f ON f.rowid = m.id
         WHERE messages_fts MATCH ?1
         GROUP BY s.id
         ORDER BY s.updated_at DESC, s.id DESC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![query, SEARCH_SESSION_LIMIT as i64], |r| {
        session_summary_from_row(r, r.get::<_, i64>("hit_count")? as usize)
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Whether walking every session costs less than looking up every hit. The walk often stops early,
/// so this is its worst case. The highest message id stands in for the number of messages: it is
/// free to read, and deleted messages only make the choice more careful.
fn walk_beats_lookups(conn: &Connection, hits: usize) -> Result<bool> {
    let messages: i64 = conn
        .prepare_cached("SELECT COALESCE(MAX(id), 0) FROM messages")?
        .query_row([], |r| r.get(0))?;
    let hits = i64::try_from(hits.saturating_mul(INDEX_ENTRIES_PER_LOOKUP)).unwrap_or(i64::MAX);
    Ok(hits > messages)
}

/// Finds the sessions that own `hits` (ascending message ids) by walking sessions newest first,
/// until the result is full or every hit has its session.
fn walk_sessions_for_hits(conn: &Connection, hits: &[i64]) -> Result<Vec<SessionSummary>> {
    let mut unplaced = hits.len();
    let mut found = Vec::new();
    let mut sessions = conn.prepare_cached(
        "SELECT id, title, updated_at, scope, origin, archived_at FROM sessions
         ORDER BY updated_at DESC, id DESC",
    )?;
    let mut message_ids =
        conn.prepare_cached("SELECT id FROM messages WHERE session_id = ?1 ORDER BY id")?;
    let mut session_rows = sessions.query([])?;
    while unplaced > 0 && found.len() < SEARCH_SESSION_LIMIT {
        let Some(session) = session_rows.next()? else {
            break;
        };
        let mut matched = 0usize;
        let mut later_hits = hits;
        let mut ids = message_ids.query(params![session.get::<_, String>("id")?])?;
        while let Some(row) = ids.next()? {
            let id: i64 = row.get(0)?;
            // Both lists ascend. The search is skipped while the next hit is still ahead.
            if later_hits.first().is_some_and(|&hit| hit < id) {
                later_hits = &later_hits[later_hits.partition_point(|&hit| hit < id)..];
            }
            match later_hits.first() {
                Some(&hit) if hit == id => {
                    matched += 1;
                    later_hits = &later_hits[1..];
                }
                Some(_) => {}
                None => break,
            }
        }
        if matched > 0 {
            unplaced -= matched;
            found.push(session_summary_from_row(session, matched)?);
        }
    }
    Ok(found)
}

fn preview_single_line(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()));
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in text.chars() {
        let mapped = if ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if count >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(mapped);
        count += 1;
    }
    out.trim().to_string()
}

/// Derive a short, readable fallback title from the first user prompt.
///
/// The old fallback was the prompt verbatim, cut at 44 chars mid-word
/// ("modety GUI desktop move the top chats tab..."). This takes the first
/// line, drops greeting/filler openers, caps at 6 words / 44 chars on a word
/// boundary, and capitalizes the first letter. The model-generated title
/// (see `maybe_spawn_session_title`) replaces this after the first turn.
pub(crate) fn derive_session_title_from_prompt(prompt: &str) -> String {
    let first_line = prompt.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return String::new();
    }
    let mut words: Vec<String> = first_line
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\'' | '`' | '*' | '_' | '#' | '(' | ')' | '[' | ']' | '<' | '>'
                )
            })
            .trim_end_matches(['.', ',', ';', ':', '!', '?'])
            .to_string()
        })
        .filter(|w| !w.is_empty())
        .collect();
    // Drop greeting / filler openers, but only when more words follow.
    const OPENERS: &[&str] = &[
        "hi", "hello", "hey", "please", "thanks", "thank", "can", "could", "would", "i", "we",
        "so", "well", "ok", "okay",
    ];
    let is_greeting = is_trivial_greeting_or_phatic(first_line);
    while words.len() > 1 && !is_greeting {
        let lower = words[0].to_lowercase();
        if (lower == "can" || lower == "could")
            && words.get(1).is_some_and(|w| w.to_lowercase() == "you")
        {
            words.drain(..2);
            continue;
        }
        if OPENERS.contains(&lower.as_str()) {
            words.remove(0);
        } else {
            break;
        }
    }
    // Drop a leading article once the opener is gone.
    if words.len() > 1 && matches!(words[0].to_lowercase().as_str(), "a" | "an" | "the") {
        words.remove(0);
    }
    let mut out = String::new();
    for word in words.iter().take(6) {
        if !out.is_empty() {
            out.push(' ');
        }
        if out.chars().count() + word.chars().count() > 44 {
            break;
        }
        out.push_str(word);
    }
    let mut chars = out.chars();
    match chars.next() {
        Some(first) => {
            let mut titled = first.to_uppercase().collect::<String>();
            titled.push_str(chars.as_str());
            titled
        }
        None => String::new(),
    }
}

/// Chats from before a name waited for the subject are still called "Hi". They get the name a new
/// chat would get now, and stand where they stood. One that only ever greeted stays as it is, and
/// so does a name that does not come from the first message. Returns how many were renamed.
pub(super) fn name_chats_after_their_subject(conn: &Connection) -> Result<usize> {
    let mut chats: Vec<(String, String)> = conn
        .prepare("SELECT id, title FROM sessions WHERE length(title) <= 40")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    chats.retain(|(_, title)| is_trivial_greeting_or_phatic(title));
    let mut said = conn.prepare(
        "SELECT content FROM messages WHERE session_id = ?1 AND role = 'user' ORDER BY id",
    )?;
    let mut rename = conn.prepare("UPDATE sessions SET title = ?1 WHERE id = ?2 AND title = ?3")?;
    let mut renamed = 0;
    for (id, title) in chats {
        let mut began_with_greeting = false;
        let mut rows = said.query(params![id])?;
        while let Some(row) = rows.next()? {
            let text: String = row.get(0)?;
            if is_trivial_greeting_or_phatic(&text) {
                began_with_greeting = true;
                continue;
            }
            if !began_with_greeting {
                break;
            }
            let subject = derive_session_title_from_prompt(&text);
            if !subject.is_empty() {
                renamed += rename.execute(params![subject, id, title])?;
                break;
            }
        }
    }
    Ok(renamed)
}

fn centered_snippet(text: &str, query: &str, max_bytes: usize) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let lower_text = trimmed.to_ascii_lowercase();
    let lower_q = query.trim().to_ascii_lowercase();
    let needle_pos = lower_text.find(&lower_q).or_else(|| {
        lower_q
            .split_whitespace()
            .filter(|w| w.len() >= 2)
            .find_map(|w| lower_text.find(w))
    });
    let Some(pos) = needle_pos else {
        let end = trimmed.floor_char_boundary(max_bytes.min(trimmed.len()));
        return format!("{}...", &trimmed[..end]);
    };
    let half = max_bytes / 2;
    let raw_start = pos.saturating_sub(half);
    let raw_end = (raw_start + max_bytes).min(trimmed.len());
    let start = trimmed.ceil_char_boundary(raw_start);
    let end = trimmed.floor_char_boundary(raw_end);
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    out.push_str(&trimmed[start..end]);
    if end < trimmed.len() {
        out.push_str("...");
    }
    out
}

fn build_safe_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|tok| tok.replace('"', ""))
        .filter(|tok| !tok.is_empty())
        .map(|tok| format!("\"{tok}\""))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

// ---------------------------------------------------------------------------
// Base64 image offload to <data_dir>/attachments/<session_id>/<sha256_prefix>.<ext>
// ---------------------------------------------------------------------------

/// Default number of most recently updated sessions returned by [`SessionStore::list_sessions`].
pub const DEFAULT_SESSION_LIST_LIMIT: usize = 200;
const IMAGE_ATTACHMENT_HASH_PREFIX_LEN: usize = 16;

fn sanitize_session_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    for c in raw.chars() {
        if out.len() >= 64 {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "session".to_string()
    } else {
        out
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Split `data:image/<subtype>[;params];base64,<payload>` into `(mime, payload)`.
pub(super) fn split_image_data_url(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let meta_lower = meta.to_ascii_lowercase();
    if !meta_lower.ends_with(";base64") {
        return None;
    }
    let mime = meta.split(';').next().unwrap_or("").trim();
    if !mime.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    Some((mime, payload))
}

fn extension_for_image_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        "image/heic" => "heic",
        "image/tiff" => "tiff",
        _ => "img",
    }
}

pub(super) fn mime_for_image_extension(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        Some("avif") => "image/avif",
        Some("heic") => "image/heic",
        Some("tiff") => "image/tiff",
        _ => "application/octet-stream",
    }
}

/// Decode one `data:image/...;base64,...` URL to disk under
/// `<data_dir>/attachments/<session_id>/<sha256_prefix>.<ext>` (mode 0600), skipping the
/// write when the content-addressed file already exists. Returns a `file://<abs_path>` ref,
/// or `None` when the input is not a decodable image data URL or the write fails.
fn offload_single_image(data_dir: &Path, session_id: &str, image: &str) -> Option<String> {
    use base64::Engine as _;
    let (mime, payload) = split_image_data_url(image)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .ok()?;
    let hash = sha256_hex(&bytes);
    let prefix = &hash[..IMAGE_ATTACHMENT_HASH_PREFIX_LEN.min(hash.len())];
    let ext = extension_for_image_mime(mime);
    let dir = data_dir
        .join("attachments")
        .join(sanitize_session_component(session_id));
    std::fs::create_dir_all(&dir).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(format!("{prefix}.{ext}"));
    if !path.exists() {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                use std::io::Write as _;
                if f.write_all(&bytes).is_err() {
                    let _ = std::fs::remove_file(&path);
                    return None;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
        crate::memory::set_mode_0600(&path);
    }
    let abs = std::fs::canonicalize(&path).unwrap_or(path);
    Some(format!("file://{}", abs.display()))
}

/// Transform a message's `images` list for storage: base64 `data:image/...` entries are
/// offloaded to disk references; everything else (and in-memory stores without a data_dir)
/// is preserved verbatim.
fn prepare_images_for_storage(
    data_dir: Option<&Path>,
    session_id: &str,
    images: Option<&Vec<String>>,
) -> Option<String> {
    let imgs = images?;
    let stored: Vec<String> = imgs
        .iter()
        .map(|img| match data_dir {
            Some(dir) if split_image_data_url(img).is_some() => {
                offload_single_image(dir, session_id, img).unwrap_or_else(|| img.clone())
            }
            _ => img.clone(),
        })
        .collect();
    Some(serde_json::to_string(&stored).unwrap_or_default())
}

fn hydrate_image_for_read(stored: String) -> String {
    use base64::Engine as _;
    let Some(path_str) = stored.strip_prefix("file://") else {
        return stored;
    };
    let path = PathBuf::from(path_str);
    let Ok(bytes) = std::fs::read(&path) else {
        return stored;
    };
    let mime = mime_for_image_extension(&path);
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("data:{mime};base64,{encoded}")
}

#[derive(Clone, Copy)]
enum ImageLoadPolicy {
    All,
    None,
    /// Hydrate images only for the most recent N messages in the session (prompt path).
    Recent(usize),
}

fn load_messages_sync(
    conn: &mut rusqlite::Connection,
    session_id: &str,
    policy: ImageLoadPolicy,
) -> Result<Vec<ChatMessage>> {
    load_messages_after_sync(conn, session_id, None, policy)
}

fn load_messages_after_sync(
    conn: &mut rusqlite::Connection,
    session_id: &str,
    after_id: Option<i64>,
    policy: ImageLoadPolicy,
) -> Result<Vec<ChatMessage>> {
    let mut out: Vec<(i64, ChatMessage)> = Vec::new();
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(i64, ChatMessage)> {
        let tool_calls_raw: Option<String> = r.get(6)?;
        let tir_hops_raw: Option<String> = r.get(7)?;
        let tir_hops = tir_hops_raw
            .and_then(|s| serde_json::from_str::<Vec<TirHopRecord>>(&s).ok())
            .filter(|v| !v.is_empty());
        Ok((
            r.get::<_, i64>(0)?,
            ChatMessage {
                role: r.get(1)?,
                content: r.get(2)?,
                reasoning_content: r.get(3)?,
                tool_call_id: r.get(4)?,
                name: r.get(5)?,
                tool_calls: tool_calls_raw.and_then(|s| serde_json::from_str(&s).ok()),
                images: None,
                tir_hops,
            },
        ))
    };
    if let Some(min_id) = after_id {
        let mut stmt = conn.prepare_cached(
            "SELECT id, role, content, reasoning_content, tool_call_id, name, tool_calls, tir_hops
             FROM messages WHERE session_id = ?1 AND id > ?2 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id, min_id], map_row)?;
        for row in rows {
            out.push(row?);
        }
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT id, role, content, reasoning_content, tool_call_id, name, tool_calls, tir_hops
             FROM messages WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], map_row)?;
        for row in rows {
            out.push(row?);
        }
    }

    let mut images_by_id: HashMap<i64, Vec<String>> = HashMap::new();
    match policy {
        ImageLoadPolicy::None => {}
        ImageLoadPolicy::All => {
            if let Some(min_id) = after_id {
                let mut img_stmt = conn.prepare_cached(
                    "SELECT id, images FROM messages WHERE session_id = ?1 AND id > ?2",
                )?;
                let img_rows = img_stmt.query_map(params![session_id, min_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
                })?;
                for item in img_rows {
                    let (id, raw) = item?;
                    if let Some(imgs) = parse_images_column_plain(raw) {
                        images_by_id.insert(id, imgs);
                    }
                }
            } else {
                let mut img_stmt =
                    conn.prepare_cached("SELECT id, images FROM messages WHERE session_id = ?1")?;
                let img_rows = img_stmt.query_map(params![session_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
                })?;
                for item in img_rows {
                    let (id, raw) = item?;
                    if let Some(imgs) = parse_images_column_plain(raw) {
                        images_by_id.insert(id, imgs);
                    }
                }
            }
        }
        ImageLoadPolicy::Recent(k) => {
            if k > 0 {
                let skip = out.len().saturating_sub(k);
                let mut target_ids: Vec<i64> = out.iter().skip(skip).map(|(id, _)| *id).collect();
                // Also hydrate the active turn's user message when trailing `assistant`/`tool`
                // rows sit after it (e.g. `continue_turn` after an approval pause) so attached
                // images are never silently dropped mid-turn.
                if let Some((uid, _)) = out.iter().rev().find(|(_, m)| m.role == "user") {
                    if !target_ids.contains(uid) {
                        target_ids.push(*uid);
                    }
                }
                if !target_ids.is_empty() {
                    let mut img_stmt =
                        conn.prepare_cached("SELECT images FROM messages WHERE id = ?1")?;
                    for id in target_ids {
                        let raw: Option<String> = img_stmt
                            .query_row(params![id], |r| r.get::<_, Option<String>>(0))
                            .ok()
                            .flatten();
                        if let Some(imgs) = parse_images_column_plain(raw) {
                            images_by_id.insert(id, imgs);
                        }
                    }
                }
            }
        }
    }

    let mut messages = Vec::with_capacity(out.len());
    for (id, mut msg) in out {
        if let Some(imgs) = images_by_id.remove(&id) {
            let hydrated: Vec<String> = imgs.into_iter().map(hydrate_image_for_read).collect();
            if !hydrated.is_empty() {
                msg.images = Some(hydrated);
            }
        }
        messages.push(msg);
    }
    Ok(messages)
}

fn parse_images_column_plain(raw: Option<String>) -> Option<Vec<String>> {
    let parsed: Vec<String> = raw
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default();
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

impl SessionStore {
    /// Atomic prefix copy. Never copy external routing, pending work or compactions.
    pub async fn branch_before_prompt(
        &self,
        source: &str,
        back: usize,
        scope: Option<String>,
    ) -> Result<(String, String)> {
        anyhow::ensure!((1..=10000).contains(&back));
        let source = source.to_owned();
        self.with_conn(move |conn| {
            let tx=conn.unchecked_transaction()?;
            let (cut,prompt,has_images):(i64,String,bool)=tx.query_row("SELECT id,content,coalesce(trim(images),'[]') <> '[]' FROM messages WHERE session_id=?1 AND role='user' AND length(CAST(content AS BLOB))<=524288 AND id=(SELECT id FROM messages WHERE session_id=?1 AND role='user' ORDER BY id DESC LIMIT 1 OFFSET ?2)",params![source,back as i64-1],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            anyhow::ensure!(!has_images,"Cannot branch an image prompt: reattach the images in a new session.");
            let id=Uuid::new_v4().to_string();
            let n=tx.execute("INSERT INTO sessions(id,title,created_at,updated_at,scope,persona,origin) SELECT ?1,'Branch · '||substr(title,1,96),?2,?2,coalesce(scope,?4),persona,origin FROM sessions WHERE id=?3 AND (scope IS NULL OR lower(scope)=lower(?4))",params![id,Utc::now().to_rfc3339(),source,scope])?;
            anyhow::ensure!(n==1);
            tx.execute("INSERT INTO messages(session_id, role, content, reasoning_content, tool_call_id, name, tool_calls, images, tir_hops, created_at) SELECT ?1, role, content, reasoning_content, tool_call_id, name, tool_calls, images, tir_hops, created_at FROM messages WHERE session_id=?2 AND id<?3 ORDER BY id",params![id,source,cut])?;
            tx.commit()?;
            Ok((id,prompt))
        }).await
    }

    /// A new chat with everything that was said in `source` so far, or `None` when there is no such
    /// chat. Like [`Self::branch_before_prompt`] it copies no routing and no pending work. What
    /// was shortened for the model stays shortened, so the first answer need not read it all again.
    pub async fn branch_session(&self, source: &str) -> Result<Option<(String, String)>> {
        let source = source.trim().to_string();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            let title: Option<String> = tx
                .query_row(
                    "SELECT title FROM sessions WHERE id = ?1",
                    params![source],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(title) = title else {
                return Ok(None);
            };
            let id = Uuid::new_v4().to_string();
            let now = Utc::now().to_rfc3339();
            let name = title.trim().trim_start_matches(BRANCH_MARK);
            let title = format!(
                "{BRANCH_MARK}{}",
                name.chars().take(96).collect::<String>()
            );
            tx.execute(
                "INSERT INTO sessions(id, title, created_at, updated_at, scope, persona, origin)
                 SELECT ?1, ?2, ?3, ?3, scope, persona, origin FROM sessions WHERE id = ?4",
                params![id, title, now, source],
            )?;
            tx.execute(
                "INSERT INTO messages(session_id, role, content, reasoning_content, tool_call_id, name, tool_calls, images, tir_hops, created_at)
                 SELECT ?1, role, content, reasoning_content, tool_call_id, name, tool_calls, images, tir_hops, created_at
                 FROM messages WHERE session_id = ?2 ORDER BY id",
                params![id, source],
            )?;
            let shortened: Option<(i64, String, String)> = tx
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM messages
                             WHERE session_id = c.session_id AND id <= c.through_message_id),
                            c.messages_json, c.updated_at
                     FROM session_compactions c WHERE c.session_id = ?1",
                    params![source],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((rows, messages, at)) = shortened.filter(|(rows, ..)| *rows > 0) {
                // The copy's rows have numbers of their own, in the same order.
                let through: i64 = tx.query_row(
                    "SELECT id FROM messages WHERE session_id = ?1 ORDER BY id LIMIT 1 OFFSET ?2",
                    params![id, rows - 1],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO session_compactions(session_id, through_message_id, messages_json, updated_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![id, through, messages, at],
                )?;
            }
            tx.commit()?;
            Ok(Some((id, title)))
        })
        .await
    }

    /// Put a chat away, or bring it back. It keeps its place in time. False when there is no such
    /// chat, and for Main, which is always there.
    pub async fn set_session_archived(&self, session_id: &str, archived: bool) -> Result<bool> {
        let session_id = session_id.trim().to_string();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET archived_at = ?1
                 WHERE id = ?2 AND coalesce(external_key, '') <> ?3",
                params![
                    archived.then(|| Utc::now().to_rfc3339()),
                    session_id,
                    super::MAIN_SESSION_KEY
                ],
            )?;
            Ok(n > 0)
        })
        .await
    }

    /// Separate from runtime credentials: draft text must never become a resolvable secret handle.
    pub fn tui_workspace(
        dir: &Path,
        change: impl FnOnce(&mut String) -> Result<()>,
    ) -> Result<String> {
        let root = dir.join("tui-workspace-v1");
        if let Ok(m) = root.symlink_metadata() {
            anyhow::ensure!(m.is_dir());
        }
        std::fs::create_dir_all(&root)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("lock"))?;
        // Another window holds this lock only for one short write, so wait briefly
        // instead of reporting the draft as unavailable on the first collision.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => return Err(e.into()),
            }
        }
        for (file, max) in [("vault.enc", 16 << 20), ("master.key", 32)] {
            if let Ok(m) = root.join(file).symlink_metadata() {
                anyhow::ensure!(m.is_file() && m.len() <= max);
            }
        }
        let mut vault = modesty_secrets::SecretVault::open_or_create_auto(root, None)?;
        let old = vault.get_unscoped("ui", "state").unwrap_or("{}");
        let mut next = old.to_owned();
        change(&mut next)?;
        anyhow::ensure!(next.len() <= 4 << 20);
        if next != old {
            vault.set("ui", "state", &next)?;
        }
        Ok(next)
    }

    pub async fn create_session(&self, title: &str) -> Result<String> {
        self.create_session_with_origin(title, None).await
    }

    pub async fn create_session_with_origin(
        &self,
        title: &str,
        origin: Option<&str>,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let cleaned_origin = normalize_session_origin(origin);
        let title = title.to_string();
        let id_ret = id.clone();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO sessions(id, title, created_at, updated_at, origin) VALUES (?1, ?2, ?3, ?3, ?4)",
            )?;
            stmt.execute(params![id, title, now, cleaned_origin])?;
            Ok(id_ret)
        })
        .await
    }

    pub async fn append_message(&self, session_id: &str, msg: &ChatMessage) -> Result<()> {
        self.append_message_returning_id(session_id, msg)
            .await
            .map(|_| ())
    }

    pub async fn append_message_returning_id(
        &self,
        session_id: &str,
        msg: &ChatMessage,
    ) -> Result<i64> {
        let session_id = session_id.to_string();
        let msg = msg.clone();
        let now = Utc::now().to_rfc3339();
        let tool_calls_str = msg.tool_calls.as_ref().map(|v| v.to_string());
        let tir_hops_str = msg
            .tir_hops
            .as_ref()
            .filter(|h| !h.is_empty())
            .and_then(|hops| serde_json::to_string(hops).ok());
        let data_dir = self.data_dir.clone();
        let asset_msg = super::assets::message_may_hold_assets(&msg).then(|| msg.clone());
        let asset_session = session_id.clone();
        let asset_at = now.clone();
        let inserted_id = self.with_conn(move |conn| {
            // Offload base64 image payloads to `<data_dir>/attachments/...` on the blocking
            // pool so `messages.images` only stores lightweight `file://` references.
            let images_str =
                prepare_images_for_storage(data_dir.as_deref(), &session_id, msg.images.as_ref());
            let tx = conn.transaction()?;
            let inserted_id = {
                let mut ins = tx.prepare_cached(
                    "INSERT INTO messages(session_id, role, content, reasoning_content, tool_call_id, name, tool_calls, images, tir_hops, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )?;
                ins.execute(params![
                    session_id,
                    msg.role,
                    msg.content,
                    msg.reasoning_content,
                    msg.tool_call_id,
                    msg.name,
                    tool_calls_str,
                    images_str,
                    tir_hops_str,
                    now,
                ])?;
                tx.last_insert_rowid()
            };
            {
                // Whoever writes in a chat that was put away wants it back.
                let mut upd = tx.prepare_cached(
                    "UPDATE sessions SET updated_at = ?1,
                            archived_at = CASE WHEN ?3 THEN NULL ELSE archived_at END
                     WHERE id = ?2",
                )?;
                upd.execute(params![now, session_id, msg.role == "user"])?;
            }
            // Auto-title session from the first user prompt (cleaned, capped). A chat that began
            // with a greeting gets its name from the first message that says what it is about.
            if msg.role == "user" {
                let cleaned = derive_session_title_from_prompt(&msg.content);
                let title: Option<String> = tx
                    .prepare_cached("SELECT title FROM sessions WHERE id = ?1")?
                    .query_row(params![session_id], |r| r.get(0))
                    .optional()?;
                let is_unnamed = title.is_some_and(|title| {
                    title.is_empty()
                        || title == "New session"
                        || (is_trivial_greeting_or_phatic(&title) && !is_trivial_greeting_or_phatic(&msg.content))
                });
                if is_unnamed && !cleaned.is_empty() {
                    tx.prepare_cached("UPDATE sessions SET title = ?1 WHERE id = ?2")?
                        .execute(params![cleaned, session_id])?;
                }
            }
            tx.commit()?;
            Ok(inserted_id)
        })
        .await?;
        // A piece of work in this message becomes an asset record. Never fail the save over it.
        if let Some(asset_msg) = asset_msg {
            if let Err(e) = self
                .record_message_assets(&asset_session, &asset_msg, inserted_id, &asset_at)
                .await
            {
                tracing::warn!("asset record failed for message {inserted_id}: {e:#}");
            }
        }
        Ok(inserted_id)
    }

    pub async fn latest_message_id(&self, session_id: &str) -> Result<Option<i64>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            let mut stmt =
                conn.prepare_cached("SELECT MAX(id) FROM messages WHERE session_id = ?1")?;
            let max_id: Option<i64> = stmt.query_row(params![session_id], |r| r.get(0))?;
            Ok(max_id)
        })
        .await
    }

    pub async fn save_session_compaction(
        &self,
        session_id: &str,
        through_message_id: i64,
        messages: &[ChatMessage],
    ) -> Result<()> {
        let session_id = session_id.to_string();
        let stored: Vec<StoredCompactionMessage> =
            messages.iter().map(StoredCompactionMessage::from).collect();
        let messages_json = serde_json::to_string(&stored)?;
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO session_compactions(session_id, through_message_id, messages_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(session_id) DO UPDATE SET
                     through_message_id = excluded.through_message_id,
                     messages_json = excluded.messages_json,
                     updated_at = excluded.updated_at
                 WHERE excluded.through_message_id >= session_compactions.through_message_id",
            )?;
            stmt.execute(params![session_id, through_message_id, messages_json, now])?;
            Ok(())
        })
        .await
    }

    /// Load every message in a session with images hydrated to data URLs (API/UI display).
    /// Image bytes stored on disk under `attachments/` are base64-encoded on demand here;
    /// legacy rows that still contain inline `data:` URLs are returned verbatim.
    pub async fn get_messages(&self, session_id: &str) -> Result<Vec<ChatMessage>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| load_messages_sync(conn, &session_id, ImageLoadPolicy::All))
            .await
    }

    /// Lightweight message loader: same metadata/content as [`get_messages`] but does not
    /// read or hydrate persisted image payloads (zero multi-MB base64 column hydration).
    /// Use for token estimates, transcripts, and other callers that ignore images.
    pub async fn get_messages_light(&self, session_id: &str) -> Result<Vec<ChatMessage>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| load_messages_sync(conn, &session_id, ImageLoadPolicy::None))
            .await
    }

    /// Prompt-path loader: if a persisted compaction snapshot exists, loads the compacted
    /// prefix plus any verbatim messages appended after `through_message_id` (hydrating images
    /// only for the most recent `keep_recent_images` tail messages). Otherwise falls back to
    /// loading all messages in the session with recent-image hydration.
    pub async fn get_messages_for_prompt(
        &self,
        session_id: &str,
        keep_recent_images: usize,
    ) -> Result<Vec<ChatMessage>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            let compaction = {
                let mut stmt = conn.prepare_cached(
                    "SELECT through_message_id, messages_json
                     FROM session_compactions
                     WHERE session_id = ?1",
                )?;
                match stmt.query_row(params![session_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                }) {
                    Ok(row) => Some(row),
                    Err(rusqlite::Error::QueryReturnedNoRows) => None,
                    Err(e) => return Err(e.into()),
                }
            };
            if let Some((through_id, messages_json)) = compaction {
                let parsed = serde_json::from_str::<Vec<StoredCompactionMessage>>(&messages_json)
                    .map(|rows| rows.into_iter().map(ChatMessage::from).collect::<Vec<_>>())
                    .or_else(|_| serde_json::from_str::<Vec<ChatMessage>>(&messages_json));
                if let Ok(mut prefix) = parsed {
                    let tail = load_messages_after_sync(
                        conn,
                        &session_id,
                        Some(through_id),
                        ImageLoadPolicy::Recent(keep_recent_images),
                    )?;
                    prefix.extend(tail);
                    return Ok(prefix);
                }
            }
            load_messages_sync(
                conn,
                &session_id,
                ImageLoadPolicy::Recent(keep_recent_images),
            )
        })
        .await
    }

    /// Return the wall-clock Unix timestamp (seconds) of the message immediately preceding
    /// the latest message in `session_id`, if one exists. Used by chronoception to preserve
    /// elapsed-time awareness across daemon restarts and machine sleeps.
    pub async fn previous_message_wall_time(&self, session_id: &str) -> Result<Option<f64>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT created_at FROM messages
                 WHERE session_id = ?1
                 ORDER BY id DESC
                 LIMIT 1 OFFSET 1",
            )?;
            let mut rows = stmt.query(params![session_id])?;
            if let Some(row) = rows.next()? {
                let raw: String = row.get(0)?;
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&raw) {
                    let secs = dt.timestamp() as f64
                        + (dt.timestamp_subsec_nanos() as f64 / 1_000_000_000.0);
                    return Ok(Some(secs));
                }
            }
            Ok(None)
        })
        .await
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        self.list_sessions_paged(DEFAULT_SESSION_LIST_LIMIT, 0)
            .await
    }

    /// The chats a list of chats shows: all that were not put away.
    pub async fn list_open_sessions(&self) -> Result<Vec<SessionSummary>> {
        self.sessions_page(Some(false), DEFAULT_SESSION_LIST_LIMIT, 0)
            .await
    }

    /// The chats the owner put away.
    pub async fn list_archived_sessions(&self) -> Result<Vec<SessionSummary>> {
        self.sessions_page(Some(true), 2000, 0).await
    }

    /// Fast bounded session listing ordered by most recently updated. Computes message counts
    /// only for the returned page (via the `(session_id, id)` index) instead of a full-table
    /// `LEFT JOIN ... GROUP BY` over every message in the database.
    ///
    /// Without the chats that hold the helpers of a project: the project is where they show.
    pub async fn list_sessions_paged(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<SessionSummary>> {
        self.sessions_page(None, limit, offset).await
    }

    async fn sessions_page(
        &self,
        archived: Option<bool>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<SessionSummary>> {
        let limit = limit.clamp(1, 2000) as i64;
        let offset = offset as i64;
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT s.id, s.title, s.updated_at,
                        (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS message_count,
                        s.scope, s.origin, s.archived_at
                 FROM sessions s
                 WHERE (?3 IS NULL OR (s.archived_at IS NOT NULL) = ?3)
                   AND s.id NOT IN (SELECT session_id FROM project_work)
                 ORDER BY s.updated_at DESC
                 LIMIT ?1 OFFSET ?2",
            )?;
            let rows = stmt.query_map(params![limit, offset, archived], |r| {
                session_summary_from_row(r, r.get::<_, i64>("message_count")? as usize)
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// The start of the last thing said in each of these chats, and whether the owner said it. A
    /// chat with nothing said yet is missing.
    pub async fn last_words(&self, ids: &[String]) -> Result<HashMap<String, (bool, String)>> {
        let ids = ids.to_vec();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT role, substr(content, 1, 600) FROM messages
                 WHERE session_id = ?1 AND role IN ('user', 'assistant') AND trim(content) <> ''
                 ORDER BY id DESC LIMIT 1",
            )?;
            let mut out = HashMap::with_capacity(ids.len());
            for id in ids {
                let last = stmt
                    .query_row(params![id], |r| {
                        Ok((r.get::<_, String>(0)? == "user", r.get(1)?))
                    })
                    .optional()?;
                if let Some(last) = last {
                    out.insert(id, last);
                }
            }
            Ok(out)
        })
        .await
    }

    /// Search within a single session's verbatim history in `sessions.db` using FTS5
    /// (with automatic case-insensitive substring fallback for punctuation/path queries).
    /// Returns `(total_user_turns, hits)`.
    pub async fn search_session_messages(
        &self,
        session_id: &str,
        query: &str,
        limit: usize,
        include_tool_outputs: bool,
    ) -> Result<(usize, Vec<SessionSearchHit>)> {
        let sid = session_id.to_string();
        let q = query.trim().to_string();
        let cap = limit.clamp(1, 25);
        self.with_reader(move |conn| {
            // Load chronological message metadata to assign exact 1-based user turn numbers.
            let mut meta_stmt = conn.prepare_cached(
                "SELECT id, role, name, content, created_at
                 FROM messages
                 WHERE session_id = ?1
                 ORDER BY id ASC",
            )?;
            struct RowMeta {
                id: i64,
                index: usize,
                turn: usize,
                role: String,
                name: Option<String>,
                content: String,
                created_at: String,
            }
            let mut rows = Vec::new();
            let mut turn = 0usize;
            let mapped = meta_stmt.query_map(params![sid], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for (idx, item) in mapped.enumerate() {
                let (id, role, name, content, created_at) = item?;
                if role == "user" {
                    turn += 1;
                }
                rows.push(RowMeta {
                    id,
                    index: idx,
                    turn,
                    role,
                    name,
                    content,
                    created_at,
                });
            }
            let total_turns = turn;
            if q.is_empty() || rows.is_empty() {
                return Ok((total_turns, Vec::new()));
            }

            let by_id: std::collections::HashMap<i64, usize> =
                rows.iter().enumerate().map(|(i, r)| (r.id, i)).collect();
            let mut matched_indices: Vec<usize> = Vec::new();

            if let Some(fts_q) = build_safe_fts_query(&q) {
                if let Ok(mut fts_stmt) = conn.prepare(
                    "SELECT m.id
                     FROM messages m
                     JOIN messages_fts f ON f.rowid = m.id
                     WHERE m.session_id = ?1 AND messages_fts MATCH ?2
                     ORDER BY bm25(messages_fts), m.id DESC
                     LIMIT ?3",
                ) {
                    if let Ok(ids) = fts_stmt
                        .query_map(params![sid, fts_q, (cap * 4) as i64], |r| {
                            r.get::<_, i64>(0)
                        })
                    {
                        for id in ids.flatten() {
                            if let Some(&pos) = by_id.get(&id) {
                                let row = &rows[pos];
                                if !include_tool_outputs && row.role == "tool" {
                                    continue;
                                }
                                if !matched_indices.contains(&pos) {
                                    matched_indices.push(pos);
                                    if matched_indices.len() >= cap {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Fallback to case-insensitive substring/token scan for paths, symbols, or partial matches.
            if matched_indices.is_empty() {
                let q_lower = q.to_ascii_lowercase();
                let words: Vec<&str> = q_lower
                    .split_whitespace()
                    .filter(|w| !w.is_empty())
                    .collect();
                for (pos, row) in rows.iter().enumerate().rev() {
                    if !include_tool_outputs && row.role == "tool" {
                        continue;
                    }
                    let hay = row.content.to_ascii_lowercase();
                    let is_match = hay.contains(&q_lower)
                        || (words.len() > 1 && words.iter().all(|w| hay.contains(w)));
                    if is_match {
                        matched_indices.push(pos);
                        if matched_indices.len() >= cap {
                            break;
                        }
                    }
                }
            }

            let hits = matched_indices
                .into_iter()
                .map(|pos| {
                    let row = &rows[pos];
                    SessionSearchHit {
                        turn: row.turn,
                        message_index: row.index,
                        role: row.role.clone(),
                        name: row.name.clone(),
                        created_at: row.created_at.clone(),
                        snippet: centered_snippet(&row.content, &q, 260),
                    }
                })
                .collect();
            Ok((total_turns, hits))
        })
        .await
    }

    /// Read a compact Turn Map (TOC) when `start_turn` is `None`, or verbatim messages for
    /// 1-based user turns `start_turn..=end_turn` from `sessions.db`.
    pub async fn read_session_turns(
        &self,
        session_id: &str,
        start_turn: Option<usize>,
        end_turn: Option<usize>,
        include_tool_outputs: bool,
        max_chars: usize,
    ) -> Result<SessionReadResult> {
        let sid = session_id.to_string();
        let budget = max_chars.clamp(1_000, 32_000);
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT role, name, content, created_at
                 FROM messages
                 WHERE session_id = ?1
                 ORDER BY id ASC",
            )?;
            let mut grouped: Vec<SessionTurnEntry> = Vec::new();
            let mut total_messages = 0usize;
            let mut current_turn = 0usize;
            let rows = stmt.query_map(params![sid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for item in rows {
                let (role, name, content, created_at) = item?;
                let idx = total_messages;
                total_messages += 1;
                if role == "user" {
                    current_turn += 1;
                    grouped.push(SessionTurnEntry {
                        turn: current_turn,
                        created_at: created_at.clone(),
                        messages: Vec::new(),
                    });
                } else if grouped.is_empty() {
                    grouped.push(SessionTurnEntry {
                        turn: 0,
                        created_at: created_at.clone(),
                        messages: Vec::new(),
                    });
                }
                if let Some(entry) = grouped.last_mut() {
                    entry.messages.push(SessionMessageEntry {
                        index: idx,
                        role,
                        name,
                        created_at,
                        content,
                    });
                }
            }
            let total_turns = current_turn;

            let Some(start) = start_turn else {
                let mut toc = Vec::new();
                let mut used = 0usize;
                let mut truncated = false;
                for t in &grouped {
                    if t.turn == 0 {
                        continue;
                    }
                    let user_preview = t
                        .messages
                        .iter()
                        .find(|m| m.role == "user")
                        .map(|m| preview_single_line(&m.content, 140))
                        .unwrap_or_default();
                    let assistant_preview = t
                        .messages
                        .iter()
                        .rev()
                        .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
                        .map(|m| preview_single_line(&m.content, 140))
                        .unwrap_or_default();
                    let tool_outputs = t.messages.iter().filter(|m| m.role == "tool").count();
                    let est = user_preview.len() + assistant_preview.len() + 64;
                    if used + est > budget && !toc.is_empty() {
                        truncated = true;
                        break;
                    }
                    used += est;
                    toc.push(SessionTurnTocEntry {
                        turn: t.turn,
                        created_at: t.created_at.clone(),
                        user_preview,
                        assistant_preview,
                        tool_outputs,
                    });
                }
                return Ok(SessionReadResult {
                    mode: "toc".to_string(),
                    total_turns,
                    total_messages,
                    truncated,
                    toc,
                    turns: Vec::new(),
                });
            };

            let end = end_turn.unwrap_or(start).max(start);
            let mut out_turns = Vec::new();
            let mut used = 0usize;
            let mut truncated = false;
            for t in grouped {
                if t.turn < start || t.turn > end {
                    continue;
                }
                let mut kept_msgs = Vec::new();
                for mut m in t.messages {
                    if !include_tool_outputs && m.role == "tool" {
                        continue;
                    }
                    if m.role == "assistant" && m.content.trim().is_empty() {
                        continue;
                    }
                    if used >= budget {
                        truncated = true;
                        break;
                    }
                    let rem = budget.saturating_sub(used);
                    if m.content.len() > rem {
                        let cut = m.content.floor_char_boundary(rem);
                        m.content = format!("{}... [truncated at max_chars]", &m.content[..cut]);
                        truncated = true;
                    }
                    used += m.content.len() + 48;
                    kept_msgs.push(m);
                }
                out_turns.push(SessionTurnEntry {
                    turn: t.turn,
                    created_at: t.created_at,
                    messages: kept_msgs,
                });
                if truncated {
                    break;
                }
            }

            Ok(SessionReadResult {
                mode: "turns".to_string(),
                total_turns,
                total_messages,
                truncated,
                toc: Vec::new(),
                turns: out_turns,
            })
        })
        .await
    }

    /// Sessions with at least one message matching an FTS5 query, newest first (the higher session
    /// id first on equal times), at most [`SEARCH_SESSION_LIMIT`]. `message_count` is the number of
    /// matching messages.
    pub async fn search(&self, query: &str) -> Result<Vec<SessionSummary>> {
        let query = query.to_string();
        self.with_reader(move |conn| search_sessions(conn, &query))
            .await
    }

    pub async fn set_session_scope(&self, session_id: &str, scope: Option<&str>) -> Result<bool> {
        let cleaned = scope
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let session_id = session_id.to_string();
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET scope = ?1, updated_at = ?2 WHERE id = ?3",
                params![cleaned, now, session_id],
            )?;
            Ok(n > 0)
        })
        .await
    }

    pub async fn get_session_scope(&self, session_id: &str) -> Result<Option<String>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT scope FROM sessions WHERE id = ?1")?;
            let res = stmt.query_row(params![session_id], |r| r.get::<_, Option<String>>(0));
            match res {
                Ok(s) => Ok(s.filter(|v| !v.trim().is_empty())),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn set_session_persona(
        &self,
        session_id: &str,
        persona: Option<&str>,
    ) -> Result<bool> {
        let cleaned = persona
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let session_id = session_id.to_string();
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET persona = ?1, updated_at = ?2 WHERE id = ?3",
                params![cleaned, now, session_id],
            )?;
            Ok(n > 0)
        })
        .await
    }

    pub async fn get_session_persona(&self, session_id: &str) -> Result<Option<String>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT persona FROM sessions WHERE id = ?1")?;
            let res = stmt.query_row(params![session_id], |r| r.get::<_, Option<String>>(0));
            match res {
                Ok(s) => Ok(s.filter(|v| !v.trim().is_empty())),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    /// Resolve a durable session ID for an external caller key (e.g. Kindle Scribe thread key),
    /// creating a new session row if none exists yet. Survives daemon restarts so multi-day
    /// journaling threads keep uninterrupted continuity.
    pub async fn get_or_create_by_external_key(
        &self,
        external_key: &str,
        default_title: &str,
    ) -> Result<(String, bool)> {
        let key = external_key.trim().to_string();
        if key.is_empty() {
            let id = self.create_session(default_title).await?;
            return Ok((id, true));
        }
        let default_title = default_title.to_string();
        self.with_conn(move |conn| {
            let existing: std::result::Result<String, rusqlite::Error> = conn.query_row(
                "SELECT id FROM sessions WHERE external_key = ?1 ORDER BY updated_at DESC LIMIT 1",
                params![key],
                |r| r.get(0),
            );
            if let Ok(id) = existing {
                return Ok((id, false));
            }
            let id = Uuid::new_v4().to_string();
            let now = Utc::now().to_rfc3339();
            let mut stmt = conn.prepare_cached(
                "INSERT INTO sessions(id, title, created_at, updated_at, external_key) VALUES (?1, ?2, ?3, ?3, ?4)",
            )?;
            stmt.execute(params![id, default_title, now, key])?;
            Ok((id, true))
        })
        .await
    }

    /// The persistent Main chat (see [`super::MAIN_SESSION_KEY`]), creating it when there is none.
    pub async fn ensure_main_session(&self) -> Result<(String, bool)> {
        self.get_or_create_by_external_key(super::MAIN_SESSION_KEY, super::MAIN_SESSION_TITLE)
            .await
    }

    /// The persistent Main chat, when it exists. `message_count` is all of its messages.
    pub async fn main_session_summary(&self) -> Result<Option<SessionSummary>> {
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT s.id, s.title, s.updated_at, s.scope, s.origin, s.archived_at,
                        (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS message_count
                 FROM sessions s
                 WHERE s.external_key = ?1
                 ORDER BY s.updated_at DESC
                 LIMIT 1",
            )?;
            let found = stmt.query_row(params![super::MAIN_SESSION_KEY], |r| {
                session_summary_from_row(r, r.get::<_, i64>("message_count")? as usize)
            });
            match found {
                Ok(summary) => Ok(Some(summary)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn session_exists(&self, session_id: &str) -> Result<bool> {
        let trimmed = session_id.trim().to_string();
        if trimmed.is_empty() {
            return Ok(false);
        }
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?;
            match stmt.query_row(params![trimmed], |r| r.get::<_, i64>(0)) {
                Ok(_) => Ok(true),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn get_session_title(&self, session_id: &str) -> Result<Option<String>> {
        let trimmed = session_id.trim().to_string();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT title FROM sessions WHERE id = ?1")?;
            match stmt.query_row(params![trimmed], |r| r.get::<_, Option<String>>(0)) {
                Ok(t) => Ok(t.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn get_session_message_count(&self, session_id: &str) -> Result<usize> {
        let trimmed = session_id.trim().to_string();
        if trimmed.is_empty() {
            return Ok(0);
        }
        self.with_reader(move |conn| {
            let mut stmt =
                conn.prepare_cached("SELECT COUNT(*) FROM messages WHERE session_id = ?1")?;
            let n: i64 = stmt.query_row(params![trimmed], |r| r.get(0))?;
            Ok(n.max(0) as usize)
        })
        .await
    }

    pub async fn rename_session(&self, session_id: &str, title: &str) -> Result<bool> {
        let cleaned = title.trim().to_string();
        if cleaned.is_empty() {
            return Ok(false);
        }
        let session_id = session_id.to_string();
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![cleaned, now, session_id],
            )?;
            Ok(n > 0)
        })
        .await
    }

    /// Update a session's title only if it is still empty, `"New session"`, or matches
    /// `expected_current` (the initial truncated placeholder). Does not bump `updated_at`
    /// so background model-generated naming never reorders threads or overwrites manual renames.
    pub async fn rename_session_if_unchanged(
        &self,
        session_id: &str,
        expected_current: &str,
        new_title: &str,
    ) -> Result<bool> {
        let cleaned = new_title.trim().to_string();
        if cleaned.is_empty() {
            return Ok(false);
        }
        let session_id = session_id.to_string();
        let expected_current = expected_current.to_string();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET title = ?1
                 WHERE id = ?2 AND (title = '' OR title = 'New session' OR title = ?3)",
                params![cleaned, session_id, expected_current],
            )?;
            Ok(n > 0)
        })
        .await
    }

    /// The chat in which `/goal <text>` was last sent, if it still exists. Synchronous: used
    /// once at start-up.
    pub(crate) fn chat_that_set_goal(&self, text: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT m.session_id, m.content FROM messages m
             JOIN sessions s ON s.id = m.session_id
             WHERE m.role = 'user' AND m.content LIKE '/goal%'
             ORDER BY m.id DESC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let content: String = row.get(1)?;
            let sent = content.trim().get("/goal".len()..).unwrap_or_default();
            if sent.trim() == text.trim() {
                return Ok(Some(row.get(0)?));
            }
        }
        Ok(None)
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<bool> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM session_compactions WHERE session_id = ?1",
                params![session_id],
            )?;
            tx.execute(
                "DELETE FROM session_prompt_pins WHERE session_id = ?1",
                params![session_id],
            )?;
            tx.execute(
                "DELETE FROM session_todos WHERE session_id = ?1",
                params![session_id],
            )?;
            tx.execute(
                "DELETE FROM turn_activity WHERE session_id = ?1",
                params![session_id],
            )?;
            // Deleting from `messages` fires the external-content FTS5 `messages_ad` trigger,
            // removing indexed rows via `VALUES('delete', old.id, old.content)` cleanly.
            tx.execute(
                "DELETE FROM messages WHERE session_id = ?1",
                params![session_id],
            )?;
            // Unpinned assets go with the chat; pinned ones stay and keep its title.
            let released = super::assets::release_session_assets(&tx, &session_id)?;
            let runs = super::subagents::delete_subagent_runs(&tx, &session_id)?;
            let n = tx.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
            if n + runs > 0 {
                tx.execute(
                    "INSERT OR REPLACE INTO deleted_sessions(session_id, deleted_at) VALUES (?1, ?2)",
                    params![session_id, Utc::now().to_rfc3339()],
                )?;
            }
            tx.commit()?;
            Ok((n > 0, released))
        })
        .await
        .map(|(deleted, released)| {
            self.remove_asset_copies(&released);
            deleted
        })
    }
}

/// Lossless storage DTO for `session_compactions.messages_json`.
/// `ChatMessage` has a custom `Serialize` for OpenAI wire format (turning `images` into a
/// `content` parts array) that does not round-trip with `ChatMessage`'s derived `Deserialize`.
#[derive(Serialize, Deserialize)]
struct StoredCompactionMessage {
    role: String,
    content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    images: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tir_hops: Option<Vec<TirHopRecord>>,
}

impl From<&ChatMessage> for StoredCompactionMessage {
    fn from(m: &ChatMessage) -> Self {
        Self {
            role: m.role.clone(),
            content: m.content.clone(),
            reasoning_content: m.reasoning_content.clone(),
            tool_call_id: m.tool_call_id.clone(),
            name: m.name.clone(),
            tool_calls: m.tool_calls.clone(),
            images: m.images.clone(),
            tir_hops: m.tir_hops.clone(),
        }
    }
}

impl From<StoredCompactionMessage> for ChatMessage {
    fn from(m: StoredCompactionMessage) -> Self {
        Self {
            role: m.role,
            content: m.content,
            reasoning_content: m.reasoning_content,
            tool_call_id: m.tool_call_id,
            name: m.name,
            tool_calls: m.tool_calls,
            images: m.images,
            tir_hops: m.tir_hops,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn msg(role: &str, content: &str, images: Option<Vec<String>>) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content: content.into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images,
            tir_hops: None,
        }
    }

    #[tokio::test]
    async fn reader_connection_serves_queries_while_writer_is_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        assert!(
            store.reader.is_some(),
            "on-disk WAL store should open a dedicated read-only reader"
        );
        let sid = store.create_session("wal reader").await.unwrap();
        store
            .append_message(&sid, &msg("user", "needle in wal reader history", None))
            .await
            .unwrap();

        // Hold the writer connection mutex on a background thread to simulate a long
        // write/checkpoint. Reader-backed queries must still complete promptly.
        let conn = Arc::clone(&store.conn);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _guard = conn.lock().unwrap_or_else(|e| e.into_inner());
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        });
        locked_rx.recv().unwrap();

        let list = tokio::time::timeout(Duration::from_secs(2), store.list_sessions())
            .await
            .expect("list_sessions blocked on writer mutex")
            .unwrap();
        assert_eq!(list.len(), 1);

        let hits = tokio::time::timeout(Duration::from_secs(2), store.search("needle"))
            .await
            .expect("FTS search blocked on writer mutex")
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, sid);

        let msgs = tokio::time::timeout(Duration::from_secs(2), store.get_messages(&sid))
            .await
            .expect("get_messages blocked on writer mutex")
            .unwrap();
        assert_eq!(msgs.len(), 1);

        let (total_turns, session_hits) = tokio::time::timeout(
            Duration::from_secs(2),
            store.search_session_messages(&sid, "needle", 5, false),
        )
        .await
        .expect("in-session search blocked on writer mutex")
        .unwrap();
        assert_eq!(total_turns, 1);
        assert_eq!(session_hits.len(), 1);

        release_tx.send(()).unwrap();
        holder.join().unwrap();
    }

    #[tokio::test]
    async fn a_chat_that_began_with_a_greeting_is_named_after_its_subject() {
        let store = SessionStore::in_memory().unwrap();
        let sid = store.create_session("New session").await.unwrap();
        let title = || async { store.get_session_title(&sid).await.unwrap().unwrap() };
        for (said, expected) in [
            ("Hi Modesty", "Hi Modesty"),
            ("Hello?", "Hi Modesty"),
            ("How loud is the fan", "How loud is the fan"),
            ("And the pump", "How loud is the fan"),
        ] {
            store
                .append_message(&sid, &msg("user", said, None))
                .await
                .unwrap();
            assert_eq!(title().await, expected, "after {said:?}");
        }
        // A name the owner gave stays.
        store.rename_session(&sid, "Noise").await.unwrap();
        store
            .append_message(&sid, &msg("user", "Now the lamp", None))
            .await
            .unwrap();
        assert_eq!(title().await, "Noise");
    }

    #[tokio::test]
    async fn old_chats_called_hi_are_named_after_their_subject_once() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sessions.db");
        let chats: [(&str, &str, &[&str]); 5] = [
            ("old", "Hi", &["hi", "Hello?", "How loud is the fan"]),
            ("only", "Hello", &["Hello", "Thanks!"]),
            ("mine", "Later", &["Where do I put the lamp"]),
            ("named", "Garden", &["Hi", "When do I plant roses"]),
            ("empty", "Hey", &[]),
        ];
        {
            let store = SessionStore::open(&path).unwrap();
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            for (id, title, said) in chats {
                conn.execute(
                    "INSERT INTO sessions(id, title, created_at, updated_at) VALUES (?1, ?2, '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z')",
                    params![id, title],
                )
                .unwrap();
                for text in said {
                    conn.execute(
                        "INSERT INTO messages(session_id, role, content, created_at) VALUES (?1, 'user', ?2, '2026-01-01T00:00:00Z')",
                        params![id, text],
                    )
                    .unwrap();
                }
            }
        }
        let store = SessionStore::open(&path).unwrap();
        for (id, expected) in [
            ("old", "How loud is the fan"),
            ("only", "Hello"),
            ("mine", "Later"),
            ("named", "Garden"),
            ("empty", "Hey"),
        ] {
            let title = store.get_session_title(id).await.unwrap().unwrap();
            assert_eq!(title, expected, "{id}");
        }
        let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
        let moved: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE updated_at <> '2026-01-02T00:00:00Z'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(moved, 0, "a new name must not move a chat");
        assert_eq!(name_chats_after_their_subject(&conn).unwrap(), 0);
    }

    #[tokio::test]
    async fn last_words_are_what_was_said_not_what_a_tool_wrote() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            let said = [
                ("a", "user", "How much is it?"),
                ("a", "assistant", "About 340."),
                ("a", "tool", "exit code 0"),
                ("a", "assistant", " "),
                ("b", "assistant", "Done."),
                ("b", "user", "Thanks"),
            ];
            for id in ["a", "b", "c"] {
                conn.execute(
                    "INSERT INTO sessions(id, title, created_at, updated_at) VALUES (?1, ?1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    params![id],
                )
                .unwrap();
            }
            for (id, role, text) in said {
                conn.execute(
                    "INSERT INTO messages(session_id, role, content, created_at) VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z')",
                    params![id, role, text],
                )
                .unwrap();
            }
        }
        let ids = ["a", "b", "c", "gone"].map(String::from);
        let last = store.last_words(&ids).await.unwrap();
        assert_eq!(last.get("a"), Some(&(false, "About 340.".to_string())));
        assert_eq!(last.get("b"), Some(&(true, "Thanks".to_string())));
        assert_eq!(last.len(), 2);
    }

    #[tokio::test]
    async fn a_chat_that_is_put_away_leaves_the_list_until_somebody_writes_in_it() {
        let store = SessionStore::in_memory().unwrap();
        let (main, _) = store.ensure_main_session().await.unwrap();
        let paint = store.create_session("Paint").await.unwrap();
        let fence = store.create_session("Fence").await.unwrap();
        for id in [&paint, &fence] {
            store
                .append_message(id, &msg("user", "Which blue?", None))
                .await
                .unwrap();
        }
        let ids = |list: Vec<SessionSummary>| list.into_iter().map(|s| s.id).collect::<Vec<_>>();
        let before = ids(store.list_open_sessions().await.unwrap());

        assert!(store.set_session_archived(&paint, true).await.unwrap());
        assert_eq!(
            ids(store.list_open_sessions().await.unwrap()),
            [fence.clone(), main.clone()]
        );
        let away = store.list_archived_sessions().await.unwrap();
        assert!(away[0].archived && away.len() == 1 && away[0].id == paint);
        assert_eq!(away[0].message_count, 1);
        // Nothing is lost: everything else still finds it.
        assert_eq!(ids(store.list_sessions().await.unwrap()), before);
        let found = store.search("blue").await.unwrap();
        assert_eq!(found.iter().filter(|s| s.archived).count(), 1);
        assert_eq!(found.len(), 2);

        // Back by hand, in its old place.
        assert!(store.set_session_archived(&paint, false).await.unwrap());
        assert_eq!(ids(store.list_open_sessions().await.unwrap()), before);

        // An answer that comes late does not bring it back. What the owner writes does.
        store.set_session_archived(&paint, true).await.unwrap();
        store
            .append_message(&paint, &msg("assistant", "Navy.", None))
            .await
            .unwrap();
        assert_eq!(store.list_archived_sessions().await.unwrap().len(), 1);
        store
            .append_message(&paint, &msg("user", "And the door?", None))
            .await
            .unwrap();
        assert!(store.list_archived_sessions().await.unwrap().is_empty());

        assert!(!store.set_session_archived(&main, true).await.unwrap());
        assert!(!store.set_session_archived("none", true).await.unwrap());
        assert_eq!(store.list_open_sessions().await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_branch_has_everything_said_so_far_and_goes_its_own_way() {
        let store = SessionStore::in_memory().unwrap();
        let (main, _) = store.ensure_main_session().await.unwrap();
        store
            .set_session_persona(&main, Some("coder"))
            .await
            .unwrap();
        // Another chat's rows lie between, so the numbers of the copy are not the old ones.
        let other = store.create_session("Other").await.unwrap();
        let image = vec!["https://example.com/a.png".to_string()];
        let mut last = 0;
        for (role, text) in [
            ("user", "one"),
            ("assistant", "two"),
            ("user", "three"),
            ("assistant", "four"),
        ] {
            store
                .append_message(&other, &msg("user", "between", None))
                .await
                .unwrap();
            let images = (text == "three").then(|| image.clone());
            let id = store
                .append_message_returning_id(&main, &msg(role, text, images))
                .await
                .unwrap();
            if text == "two" {
                last = id;
            }
        }
        store
            .save_session_compaction(&main, last, &[msg("user", "short", None)])
            .await
            .unwrap();
        let prompt = store.get_messages_for_prompt(&main, 0).await.unwrap();
        assert_eq!(prompt.len(), 3);

        let (copy, title) = store.branch_session(&main).await.unwrap().unwrap();
        assert_eq!(title, "Branch · Main");
        let texts = |list: Vec<ChatMessage>| {
            list.into_iter()
                .map(|m| (m.role, m.content, m.images))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            texts(store.get_messages(&copy).await.unwrap()),
            texts(store.get_messages(&main).await.unwrap())
        );
        assert_eq!(
            texts(store.get_messages_for_prompt(&copy, 0).await.unwrap()),
            texts(prompt)
        );
        assert_eq!(
            store.get_session_persona(&copy).await.unwrap().as_deref(),
            Some("coder")
        );
        // It is an ordinary chat: on top of the list, and not a second Main.
        assert_eq!(store.list_open_sessions().await.unwrap()[0].id, copy);
        assert_eq!(
            store.ensure_main_session().await.unwrap(),
            (main.clone(), false)
        );

        store
            .append_message(&copy, &msg("user", "five", None))
            .await
            .unwrap();
        assert_eq!(store.get_messages(&main).await.unwrap().len(), 4);
        store.delete_session(&main).await.unwrap();
        assert_eq!(store.get_messages(&copy).await.unwrap().len(), 5);

        // A branch of a branch says so once. An empty chat can be branched as well.
        let (_, title) = store.branch_session(&copy).await.unwrap().unwrap();
        assert_eq!(title, "Branch · Main");
        let empty = store.create_session("").await.unwrap();
        let (copy, _) = store.branch_session(&empty).await.unwrap().unwrap();
        assert!(store.get_messages(&copy).await.unwrap().is_empty());
        assert!(store.branch_session("none").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn list_sessions_is_bounded_and_paged() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.unchecked_transaction().unwrap();
            for i in 0..230usize {
                let ts = format!(
                    "2026-01-01T{:02}:{:02}:{:02}Z",
                    i / 3600,
                    (i % 3600) / 60,
                    i % 60
                );
                tx.execute(
                    "INSERT INTO sessions(id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                    params![format!("sess-{i:03}"), format!("title {i}"), ts],
                )
                .unwrap();
            }
            for j in 0..2 {
                tx.execute(
                    "INSERT INTO messages(session_id, role, content, created_at) VALUES (?1, 'user', ?2, '2026-01-01T00:00:00Z')",
                    params!["sess-229", format!("msg {j}")],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }

        let list = store.list_sessions().await.unwrap();
        assert_eq!(list.len(), DEFAULT_SESSION_LIST_LIMIT);
        assert_eq!(list[0].id, "sess-229");
        assert_eq!(list[0].message_count, 2);
        assert_eq!(list[1].id, "sess-228");

        let page = store.list_sessions_paged(10, 5).await.unwrap();
        assert_eq!(page.len(), 10);
        assert_eq!(page[0].id, "sess-224");
        assert_eq!(page[9].id, "sess-215");
    }

    #[tokio::test]
    async fn base64_images_offload_to_disk_dedup_and_read_back() {
        use base64::Engine as _;
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let sid = store.create_session("images").await.unwrap();
        let raw_bytes: Vec<u8> = (0..=255u8).collect();
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&raw_bytes)
        );

        // Append the same image twice: second write must reuse the content-addressed file.
        store
            .append_message(&sid, &msg("user", "first", Some(vec![data_url.clone()])))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("user", "second", Some(vec![data_url.clone()])))
            .await
            .unwrap();

        // DB must store lightweight file:// references, not inline base64.
        let stored_images: String = {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.query_row(
                "SELECT images FROM messages WHERE session_id = ?1 ORDER BY id ASC LIMIT 1",
                params![sid],
                |r| r.get(0),
            )
            .unwrap()
        };
        let refs: Vec<String> = serde_json::from_str(&stored_images).unwrap();
        assert_eq!(refs.len(), 1);
        assert!(
            refs[0].starts_with("file://"),
            "expected file ref: {}",
            refs[0]
        );
        assert!(!refs[0].contains("data:image"));

        let attach_dir = tmp.path().join("attachments").join(&sid);
        let files: Vec<_> = std::fs::read_dir(&attach_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(
            files.len(),
            1,
            "dedup should keep exactly one attachment file"
        );
        let path = files[0].path();
        let hash = sha256_hex(&raw_bytes);
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            format!("{}.png", &hash[..16])
        );
        assert_eq!(std::fs::read(&path).unwrap(), raw_bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // API/UI readback hydrates back to the original data URL for both rows.
        let msgs = store.get_messages(&sid).await.unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].images.as_ref().unwrap()[0], data_url);
        assert_eq!(msgs[1].images.as_ref().unwrap()[0], data_url);

        // Lightweight loader skips image hydration entirely.
        let light = store.get_messages_light(&sid).await.unwrap();
        assert_eq!(light.len(), 2);
        assert!(light.iter().all(|m| m.images.is_none()));

        // Prompt loader hydrates only the most recent message's images.
        let prompt = store.get_messages_for_prompt(&sid, 1).await.unwrap();
        assert_eq!(prompt.len(), 2);
        assert!(prompt[0].images.is_none());
        assert_eq!(prompt[1].images.as_ref().unwrap()[0], data_url);

        // When trailing assistant/tool rows sit after the active user message (e.g. approval
        // resume), `get_messages_for_prompt(..., 1)` must still hydrate the active user image
        // without re-hydrating older turns' images.
        store
            .append_message(&sid, &msg("assistant", "", None))
            .await
            .unwrap();
        store
            .append_message(&sid, &msg("tool", "ok", None))
            .await
            .unwrap();
        let resumed = store.get_messages_for_prompt(&sid, 1).await.unwrap();
        assert_eq!(resumed.len(), 4);
        assert!(resumed[0].images.is_none());
        assert_eq!(resumed[1].images.as_ref().unwrap()[0], data_url);
        assert!(resumed[2].images.is_none());
        assert!(resumed[3].images.is_none());
    }

    #[tokio::test]
    async fn legacy_inline_data_url_rows_still_read_back() {
        use base64::Engine as _;
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let sid = store.create_session("legacy").await.unwrap();
        let legacy_url = format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3, 4, 5])
        );
        let legacy_json = serde_json::to_string(&vec![legacy_url.clone()]).unwrap();
        {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "INSERT INTO messages(session_id, role, content, images, created_at) VALUES (?1, 'user', 'old', ?2, '2026-01-01T00:00:00Z')",
                params![sid, legacy_json],
            )
            .unwrap();
        }
        let msgs = store.get_messages(&sid).await.unwrap();
        assert_eq!(msgs[0].images.as_ref().unwrap()[0], legacy_url);
        let prompt = store.get_messages_for_prompt(&sid, 1).await.unwrap();
        assert_eq!(prompt[0].images.as_ref().unwrap()[0], legacy_url);
        assert!(!tmp.path().join("attachments").exists());
    }

    #[tokio::test]
    async fn session_compactions_roundtrip_preserves_verbatim_history_and_loads_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let sid = store.create_session("compaction test").await.unwrap();

        assert_eq!(store.latest_message_id(&sid).await.unwrap(), None);

        let id1 = store
            .append_message_returning_id(
                &sid,
                &msg("user", "alpha needle from original turn", None),
            )
            .await
            .unwrap();
        let id2 = store
            .append_message_returning_id(
                &sid,
                &msg(
                    "assistant",
                    "verbose original reply that got compacted",
                    None,
                ),
            )
            .await
            .unwrap();
        assert!(id2 > id1);
        assert_eq!(store.latest_message_id(&sid).await.unwrap(), Some(id2));

        let compacted_prefix = vec![
            msg("user", "alpha needle from original turn", None),
            msg("assistant", "[compacted summary]", None),
        ];
        store
            .save_session_compaction(&sid, id2, &compacted_prefix)
            .await
            .unwrap();

        // Older through_message_id must not regress a newer compaction snapshot.
        let stale_prefix = vec![msg("user", "stale", None)];
        store
            .save_session_compaction(&sid, id1, &stale_prefix)
            .await
            .unwrap();

        // Append a post-compaction tail message (including an image).
        let tail_img = "data:image/png;base64,iVBORw0KGgo=".to_string();
        let id3 = store
            .append_message_returning_id(
                &sid,
                &msg("user", "follow-up question", Some(vec![tail_img.clone()])),
            )
            .await
            .unwrap();
        assert!(id3 > id2);

        // Prompt path loads compacted prefix + verbatim tail after id2.
        let prompt_msgs = store.get_messages_for_prompt(&sid, 1).await.unwrap();
        assert_eq!(prompt_msgs.len(), 3);
        assert_eq!(prompt_msgs[1].content, "[compacted summary]");
        assert_eq!(prompt_msgs[2].content, "follow-up question");
        assert_eq!(prompt_msgs[2].images.as_ref().unwrap()[0], tail_img);

        // Verbatim messages table and FTS search remain 100% intact.
        let full = store.get_messages(&sid).await.unwrap();
        assert_eq!(full.len(), 3);
        assert_eq!(full[1].content, "verbose original reply that got compacted");

        let (_turns, hits) = store
            .search_session_messages(&sid, "verbose original", 5, false)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);

        // Corrupt compaction JSON falls back safely to full messages load.
        {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "UPDATE session_compactions SET messages_json = 'not-json' WHERE session_id = ?1",
                params![sid],
            )
            .unwrap();
        }
        let fallback = store.get_messages_for_prompt(&sid, 1).await.unwrap();
        assert_eq!(fallback.len(), 3);
        assert_eq!(
            fallback[1].content,
            "verbose original reply that got compacted"
        );

        // Deleting session cleans up session_compactions too.
        assert!(store.delete_session(&sid).await.unwrap());
        let rem: i64 = {
            let conn = store.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.query_row(
                "SELECT COUNT(*) FROM session_compactions WHERE session_id = ?1",
                params![sid],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(rem, 0);
    }

    #[tokio::test]
    async fn session_compactions_losslessly_roundtrips_images_and_tool_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let sid = store.create_session("compaction image test").await.unwrap();

        let active_img = "data:image/png;base64,iVBORw0KGgo=".to_string();
        let id1 = store
            .append_message_returning_id(
                &sid,
                &msg(
                    "user",
                    "inspect this screenshot",
                    Some(vec![active_img.clone()]),
                ),
            )
            .await
            .unwrap();
        let mut assistant_tc = msg("assistant", "", None);
        assistant_tc.tool_calls = Some(serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "read_file", "arguments": "{\"path\":\"a.rs\"}" }
        }]));
        let id2 = store
            .append_message_returning_id(&sid, &assistant_tc)
            .await
            .unwrap();

        // Save compaction snapshot containing the active user message with an inline image.
        let snapshot = vec![
            msg(
                "user",
                "inspect this screenshot",
                Some(vec![active_img.clone()]),
            ),
            assistant_tc,
        ];
        store
            .save_session_compaction(&sid, id2, &snapshot)
            .await
            .unwrap();

        // Append a tool result after id2 (as happens during approval resume / continue_turn).
        let mut tool_msg = msg("tool", "file contents", None);
        tool_msg.tool_call_id = Some("call_1".to_string());
        tool_msg.name = Some("read_file".to_string());
        store
            .append_message_returning_id(&sid, &tool_msg)
            .await
            .unwrap();

        // Prompt loader must deserialize the compacted prefix (preserving the user image!)
        // plus the newly appended tool tail, rather than failing on wire-format array JSON.
        let loaded = store.get_messages_for_prompt(&sid, 1).await.unwrap();
        assert!(id2 > id1);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].content, "inspect this screenshot");
        assert_eq!(loaded[0].images.as_ref().unwrap(), &vec![active_img]);
        assert_eq!(loaded[2].role, "tool");
        assert_eq!(loaded[2].content, "file contents");
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    /// The query `search` used before it learned to walk sessions, with the tie order spelled out.
    /// `search` must return exactly these rows.
    fn search_by_lookup(conn: &Connection, query: &str) -> rusqlite::Result<Vec<String>> {
        conn.prepare(
            "SELECT DISTINCT s.id, s.title, s.updated_at, COUNT(m.id), s.scope, s.origin
             FROM sessions s
             JOIN messages m ON m.session_id = s.id
             JOIN messages_fts f ON f.rowid = m.id
             WHERE messages_fts MATCH ?1
             GROUP BY s.id
             ORDER BY s.updated_at DESC, s.id DESC
             LIMIT 200",
        )?
        .query_map([query], |r| {
            Ok(describe(&SessionSummary {
                id: r.get(0)?,
                title: r.get(1)?,
                updated_at: r.get(2)?,
                message_count: r.get::<_, i64>(3)? as usize,
                scope: r.get(4)?,
                origin: r
                    .get::<_, Option<String>>(5)?
                    .and_then(|v| normalize_session_origin(Some(&v))),
                archived: false,
            }))
        })?
        .collect()
    }

    fn describe(s: &SessionSummary) -> String {
        format!("{s:?}")
    }

    fn hits(conn: &Connection, query: &str) -> Vec<i64> {
        conn.prepare("SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?1 ORDER BY rowid")
            .unwrap()
            .query_map([query], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn add_session(conn: &Connection, id: &str, updated_at: &str) {
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, scope, origin)
             VALUES (?1, 'title ' || ?1, ?2, ?2, 'work', 'desktop')",
            params![id, updated_at],
        )
        .unwrap();
    }

    fn add_message(conn: &Connection, session_id: &str, content: &str) {
        conn.execute(
            "INSERT INTO messages(session_id, role, content, created_at)
             VALUES (?1, 'user', ?2, '2026-01-01T00:00:00Z')",
            params![session_id, content],
        )
        .unwrap();
    }

    /// Small repeatable generator, so a failing round can be run again from its seed.
    struct Lcg(u64);
    impl Lcg {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    #[tokio::test]
    async fn search_matches_the_lookup_query_on_random_histories() {
        const WORDS: [&str; 9] = [
            "the",
            "then",
            "theta",
            "to",
            "naïve",
            "日本語",
            "rare",
            "x-ray",
            "it's",
        ];
        const QUERIES: [&str; 26] = [
            "t",
            "th",
            "the",
            "t*",
            "th*",
            "the*",
            "the to",
            "the rare",
            "the OR rare",
            "the NOT to",
            "NEAR(the to, 2)",
            "\"the to\"",
            "\"the",
            "the AND",
            "x-ray",
            "\"x-ray\"",
            "it's",
            "naïve",
            "naive",
            "日本語",
            "content:the",
            "nothing",
            "rare",
            "giant",
            "every",
            "*",
        ];
        let (mut walked, mut looked_up, mut rejected, mut full) = (0, 0, 0, 0);
        for seed in 0..24u64 {
            let mut rng = Lcg(seed);
            let store = SessionStore::in_memory().unwrap();
            let sessions = [3, 40, 260][(seed % 3) as usize];
            {
                let mut conn = store.conn.lock().unwrap();
                let tx = conn.transaction().unwrap();
                for i in 0..sessions {
                    // Few distinct times, so many sessions tie. Ids do not follow insertion order.
                    let id = format!("s{:03}", (i * 97) % 1009);
                    add_session(&tx, &id, &format!("2026-01-0{}", 1 + rng.below(5)));
                    add_message(&tx, &id, "every");
                }
                for _ in 0..rng.below(1500) {
                    let len = rng.below(5);
                    let mut text = String::new();
                    for _ in 0..len {
                        // Squaring the draw makes the later words rarer.
                        let r = rng.below(81);
                        text.push_str(WORDS[(r * r / 730) as usize % WORDS.len()]);
                        text.push(' ');
                    }
                    let id = format!("s{:03}", (rng.below(sessions) * 97) % 1009);
                    add_message(&tx, &id, &text);
                }
                for _ in 0..300 {
                    add_message(&tx, "s000", "giant");
                }
                tx.execute(
                    "DELETE FROM messages WHERE id % 11 = ?1",
                    [rng.below(11) as i64],
                )
                .unwrap();
                tx.commit().unwrap();
            }
            for query in QUERIES {
                let expected = search_by_lookup(&store.conn.lock().unwrap(), query);
                match (expected, store.search(query).await) {
                    (Ok(expected), Ok(found)) => {
                        let found: Vec<String> = found.iter().map(describe).collect();
                        assert_eq!(found, expected, "seed {seed}, query {query}");
                        full += usize::from(found.len() == SEARCH_SESSION_LIMIT);
                        let conn = store.conn.lock().unwrap();
                        match walk_beats_lookups(&conn, hits(&conn, query).len()).unwrap() {
                            true => walked += 1,
                            false => looked_up += 1,
                        }
                    }
                    (Err(_), Err(_)) => rejected += 1,
                    (expected, found) => {
                        panic!("seed {seed}, query {query}: {expected:?} but {found:?}")
                    }
                }
            }
        }
        // The rounds are only worth something if they reached every way through the search.
        assert!(walked > 50 && looked_up > 50 && rejected > 50 && full > 5);
    }

    #[test]
    fn common_word_is_answered_from_the_index_and_rare_word_by_lookup() {
        let store = SessionStore::in_memory().unwrap();
        let conn = store.conn.lock().unwrap();
        for i in 0..400 {
            let id = format!("s{i:03}");
            add_session(&conn, &id, &format!("2026-01-01T00:{i:03}"));
            for _ in 0..5 {
                add_message(&conn, &id, "common");
            }
        }
        add_message(&conn, "s000", "rare");

        let common = hits(&conn, "common");
        assert!(walk_beats_lookups(&conn, common.len()).unwrap());
        assert!(!walk_beats_lookups(&conn, hits(&conn, "rare").len()).unwrap());
        assert!(!walk_beats_lookups(&conn, 0).unwrap());
        let found = walk_sessions_for_hits(&conn, &common).unwrap();
        assert_eq!(found.len(), SEARCH_SESSION_LIMIT);
        assert_eq!((found[0].id.as_str(), found[0].message_count), ("s399", 5));

        let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT id FROM messages WHERE session_id = 's' ORDER BY id",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(plan.contains("COVERING INDEX"), "{plan}");
    }

    #[tokio::test]
    async fn search_works_on_a_database_from_before_scope_and_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sessions.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL,
                    created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
                 CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL,
                    reasoning_content TEXT, tool_call_id TEXT, name TEXT, tool_calls TEXT,
                    created_at TEXT NOT NULL, FOREIGN KEY(session_id) REFERENCES sessions(id));
                 CREATE VIRTUAL TABLE messages_fts USING fts5(content, content='messages',
                    content_rowid='id');
                 INSERT INTO sessions VALUES ('b', 'B', '2026', '2026'), ('a', 'A', '2026', '2026');
                 INSERT INTO messages(session_id, role, content, created_at)
                    VALUES ('b', 'user', 'old words', '2026'), ('a', 'user', 'old', '2026');
                 INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');",
            )
            .unwrap();
        let store = SessionStore::open(&path).unwrap();
        for (query, ids) in [("old", vec!["b", "a"]), ("words", vec!["b"])] {
            let found = store.search(query).await.unwrap();
            assert_eq!(found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ids);
            assert!(found
                .iter()
                .all(|s| s.scope.is_none() && s.origin.is_none()));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn search_sees_one_moment_while_messages_are_written() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            for i in 0..60 {
                add_session(&conn, &format!("s{i:02}"), "2026-01-01T00:00:00.000000");
                add_message(&conn, &format!("s{i:02}"), "needle");
            }
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (conn, stop) = (std::sync::Arc::clone(&store.conn), stop.clone());
            std::thread::spawn(move || {
                let mut n = 0u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    // One commit per saved turn: a new matching message, and the session moves to
                    // the top. The time carries the turn number.
                    let mut conn = conn.lock().unwrap();
                    let tx = conn.transaction().unwrap();
                    let id = format!("s{:02}", (n * 7) % 60);
                    add_message(&tx, &id, "needle");
                    tx.execute(
                        "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                        params![format!("2026-01-02T00:00:00.{:06}", n + 1), id],
                    )
                    .unwrap();
                    tx.commit().unwrap();
                    n += 1;
                }
                n
            })
        };
        for _ in 0..300 {
            let found = store.search("needle").await.unwrap();
            let mut ids: Vec<&str> = found.iter().map(|s| s.id.as_str()).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), 60, "every session once");
            // The newest time says how many turns were saved. The counts must agree with it.
            let turns: usize = found[0]
                .updated_at
                .strip_prefix("2026-01-02T00:00:00.")
                .map_or(0, |n| n.parse().unwrap());
            let messages: usize = found.iter().map(|s| s.message_count).sum();
            assert_eq!(messages, 60 + turns);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(writer.join().unwrap() > 0);
    }
}
