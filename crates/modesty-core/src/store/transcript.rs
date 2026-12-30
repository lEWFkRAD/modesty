//! Chat view of a session: only the rows a chat screen draws, in pages, with pictures as
//! references instead of inline data.
//!
//! The full transcript ([`SessionStore::get_messages`]) is what the model and older clients
//! use. A phone on a slow link cannot afford it: tool output and inline pictures are most of
//! its bytes, and none of the first are shown.
//!
//! A cursor names the last row the client has seen and that row's version. The version covers
//! the session's `messages_rev`, which triggers raise whenever a row is edited or deleted, so
//! a cursor from before a rewrite never matches and the client gets a fresh page instead.

use std::path::{Path, PathBuf};

use anyhow::Result;
use modesty_rsi::TirHopRecord;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;

use super::sessions::{mime_for_image_extension, sha256_hex, split_image_data_url};
use super::{migrate_add_column, SessionStore};

/// How far past a message to look for the result of one of its tool calls. Results are stored
/// straight after the call, so this only bounds the search for a result that never came.
const TOOL_RESULT_WINDOW: i64 = 200;

/// Rows a chat screen draws: what people wrote, and replies with something to show.
const DRAWN: &str = "role NOT IN ('system', 'tool') AND (role <> 'assistant'
    OR trim(content, char(9, 10, 11, 12, 13, 32)) <> ''
    OR trim(coalesce(reasoning_content, ''), char(9, 10, 11, 12, 13, 32)) <> ''
    OR coalesce(images, '') NOT IN ('', '[]')
    OR coalesce(tool_calls, '') LIKE '%file_attach%')";

/// What a chat screen trims off a message.
const BLANKS: &str = "char(9, 10, 11, 12, 13, 32)";

/// Old rows hold whole pictures in `images`, so SQLite swaps each stored one for an empty
/// string and the data never leaves the database.
const COLUMNS: &str = "id, role, content, reasoning_content, tir_hops, created_at,
    CASE WHEN coalesce(images, '') NOT IN ('', '[]') AND json_valid(images) THEN
        (SELECT json_group_array(CASE WHEN value LIKE 'file://%' OR value LIKE 'data:%'
             THEN '' ELSE value END) FROM json_each(images)) END,
    CASE WHEN tool_calls LIKE '%file_attach%' THEN tool_calls END";

#[derive(Debug, Clone, Default)]
pub struct ChatPageRequest {
    /// Most rows to return. `None` returns every row.
    pub limit: Option<usize>,
    /// Return the rows before this message id.
    pub before: Option<i64>,
    /// Return the rows after this cursor. Ignored with `before`.
    pub after: Option<String>,
    /// With a page that stands alone, also describe the whole session.
    pub summary: bool,
}

#[derive(Debug, Clone)]
pub struct ChatPage {
    /// Oldest first. After a cursor, this can include a row the client already has, when a
    /// file was attached to it since: replace rows by id.
    pub messages: Vec<ChatRow>,
    /// Pass as `after` to get what is new since this page.
    pub cursor: String,
    /// Every stored message in the session, drawn or not.
    pub total: usize,
    /// Pass as `before` for the page above this one. `None` at the start of the session, and
    /// on a page of new rows.
    pub older: Option<i64>,
    /// The page stands alone: drop the rows from earlier pages.
    pub reset: bool,
    /// Only if asked for, and only with `reset`.
    pub summary: Option<ChatSummary>,
}

/// What a client would otherwise need every row of the session to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSummary {
    /// Characters of text and thinking in the drawn rows, without the blanks around them.
    pub chars: usize,
    /// The last thing a person wrote, if that is on an earlier page.
    pub last_prompt: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChatRow {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub reasoning_content: Option<String>,
    pub tir_hops: Vec<TirHopRecord>,
    pub images: Vec<ChatImage>,
    pub attachments: Vec<ChatAttachment>,
    /// Changes when this row, or anything else already in the session, is rewritten.
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatImage {
    /// Fetch with [`SessionStore::message_image`], by its place in the message.
    Stored(usize),
    /// Anything else a client saved in the list, as it was saved.
    Other(String),
}

/// A file the assistant attached with the `file_attach` tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatAttachment {
    pub path: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MessageImage {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    /// The caller named the current version, so this answer can be cached for good.
    pub version_matches: bool,
}

/// `messages_rev` counts edits and deletions of rows already in a session. The triggers live
/// in the database file, so an older build that opens it keeps the count right as well.
pub(super) fn init_schema(conn: &Connection) -> Result<()> {
    migrate_add_column(
        conn,
        "sessions",
        "messages_rev",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS messages_rev_au AFTER UPDATE ON messages BEGIN
             UPDATE sessions SET messages_rev = messages_rev + 1
             WHERE id IN (old.session_id, new.session_id);
         END;
         CREATE TRIGGER IF NOT EXISTS messages_rev_ad AFTER DELETE ON messages BEGIN
             UPDATE sessions SET messages_rev = messages_rev + 1 WHERE id = old.session_id;
         END;",
    )?;
    Ok(())
}

/// The save time is part of the version because a database restored from a backup hands out
/// the same ids again for different messages.
fn row_version(rev: i64, id: i64, created_at: &str) -> String {
    let mut hash = sha256_hex(format!("{rev}|{id}|{created_at}").as_bytes());
    hash.truncate(16);
    hash
}

fn session_rev(conn: &Connection, session_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT messages_rev FROM sessions WHERE id = ?1")?
        .query_row(params![session_id], |r| r.get(0))
        .optional()?)
}

/// The id a cursor stands for, if the session still holds that row unchanged.
fn resolve_cursor(
    conn: &Connection,
    session_id: &str,
    rev: i64,
    cursor: &str,
) -> Result<Option<i64>> {
    let Some((id, version)) = cursor.split_once('.') else {
        return Ok(None);
    };
    let Ok(id) = id.parse::<i64>() else {
        return Ok(None);
    };
    let created_at: Option<String> = if id == 0 {
        // The session had no messages yet.
        Some(String::new())
    } else {
        conn.prepare_cached("SELECT created_at FROM messages WHERE id = ?1 AND session_id = ?2")?
            .query_row(params![id, session_id], |r| r.get(0))
            .optional()?
    };
    Ok(created_at
        .filter(|at| row_version(rev, id, at) == version)
        .map(|_| id))
}

/// A row, with the raw tool calls that may have attached files.
fn read_row(r: &Row<'_>, rev: i64) -> rusqlite::Result<(ChatRow, Option<String>)> {
    let id: i64 = r.get(0)?;
    let created_at: String = r.get(5)?;
    let mut tir_hops: Vec<TirHopRecord> = r
        .get::<_, Option<String>>(4)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    for hop in &mut tir_hops {
        // Tool output, like the tool rows. The chat shows the summary.
        hop.output_preview = None;
    }
    let images: Vec<String> = r
        .get::<_, Option<String>>(6)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let row = ChatRow {
        id,
        role: r.get(1)?,
        content: r.get(2)?,
        reasoning_content: r.get(3)?,
        tir_hops,
        images: images
            .into_iter()
            .enumerate()
            .map(|(i, url)| match url.is_empty() {
                true => ChatImage::Stored(i),
                false => ChatImage::Other(url),
            })
            .collect(),
        attachments: Vec::new(),
        version: row_version(rev, id, &created_at),
    };
    Ok((row, r.get(7)?))
}

/// The files `file_attach` calls in one message attached. A call whose result is missing or
/// an error attached nothing.
fn attachments(
    conn: &Connection,
    session_id: &str,
    message_id: i64,
    tool_calls: &str,
) -> Result<Vec<ChatAttachment>> {
    let calls: Vec<Value> = serde_json::from_str(tool_calls).unwrap_or_default();
    let mut out = Vec::new();
    for call in &calls {
        let field = |name: &str| {
            call.pointer(&format!("/function/{name}"))
                .or_else(|| call.get(name))
                .and_then(Value::as_str)
        };
        if field("name") != Some("file_attach") {
            continue;
        }
        let Some(call_id) = call.get("id").and_then(Value::as_str) else {
            continue;
        };
        let args: Value = field("arguments")
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            continue;
        };
        let attached = conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM
                    (SELECT role, name, tool_call_id, content FROM messages
                     WHERE session_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3)
                 WHERE role = 'tool' AND name = 'file_attach' AND tool_call_id = ?4
                   AND substr(content, 1, 8) = 'attached')",
            )?
            .query_row(
                params![session_id, message_id, TOOL_RESULT_WINDOW, call_id],
                |r| r.get::<_, bool>(0),
            )?;
        if attached {
            out.push(ChatAttachment {
                path: path.to_string(),
                label: args.get("label").and_then(Value::as_str).map(Into::into),
            });
        }
    }
    Ok(out)
}

/// Fill in attachments, and drop replies that turn out to have nothing to show.
fn finish_rows(
    conn: &Connection,
    session_id: &str,
    rows: Vec<(ChatRow, Option<String>)>,
) -> Result<Vec<ChatRow>> {
    let mut out = Vec::with_capacity(rows.len());
    for (mut row, tool_calls) in rows {
        if let Some(raw) = tool_calls {
            row.attachments = attachments(conn, session_id, row.id, &raw)?;
        }
        let blank = |s: &str| s.trim().is_empty();
        let empty = blank(&row.content)
            && row.reasoning_content.as_deref().is_none_or(blank)
            && row.images.is_empty()
            && row.attachments.is_empty();
        if row.role != "assistant" || !empty {
            out.push(row);
        }
    }
    Ok(out)
}

/// The last `limit` drawn rows before `before`, oldest first, and where the page above starts.
fn rows_before(
    conn: &Connection,
    session_id: &str,
    rev: i64,
    before: i64,
    limit: usize,
) -> Result<(Vec<ChatRow>, Option<i64>)> {
    let mut rows = conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM messages
             WHERE session_id = ?1 AND id < ?2 AND {DRAWN} ORDER BY id DESC LIMIT ?3"
        ))?
        .query_map(params![session_id, before, sql_limit(limit)], |r| {
            read_row(r, rev)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let older = rows.last().filter(|_| more).map(|(row, _)| row.id);
    rows.reverse();
    Ok((finish_rows(conn, session_id, rows)?, older))
}

/// The drawn rows after `last`, or `None` if there are more than `limit`.
fn rows_after(
    conn: &Connection,
    session_id: &str,
    rev: i64,
    last: i64,
    limit: usize,
) -> Result<Option<Vec<ChatRow>>> {
    let new_rows = conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM messages
             WHERE session_id = ?1 AND id > ?2 AND {DRAWN} ORDER BY id LIMIT ?3"
        ))?
        .query_map(params![session_id, last, sql_limit(limit)], |r| {
            read_row(r, rev)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if new_rows.len() > limit {
        return Ok(None);
    }
    // The client may have the call but not its result: then the row now shows a file.
    let mut rows = conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM messages
             WHERE id = (SELECT id FROM messages WHERE session_id = ?1 AND id <= ?2
                         AND role = 'assistant' ORDER BY id DESC LIMIT 1)
               AND tool_calls LIKE '%file_attach%'
               AND EXISTS(SELECT 1 FROM messages WHERE session_id = ?1 AND id > ?2
                          AND role = 'tool' AND name = 'file_attach')"
        ))?
        .query_map(params![session_id, last], |r| read_row(r, rev))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.extend(new_rows);
    Ok(Some(finish_rows(conn, session_id, rows)?))
}

/// One more than asked for, to learn whether there are more.
fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX).saturating_add(1)
}

fn summary(conn: &Connection, session_id: &str, page: &[ChatRow]) -> Result<ChatSummary> {
    let chars: i64 = conn
        .prepare_cached(&format!(
            "SELECT coalesce(sum(length(trim(content, {BLANKS}))
                 + length(trim(coalesce(reasoning_content, ''), {BLANKS}))), 0)
             FROM messages WHERE session_id = ?1 AND role NOT IN ('system', 'tool')"
        ))?
        .query_row(params![session_id], |r| r.get(0))?;
    let on_page = page
        .iter()
        .any(|m| m.role == "user" && !m.content.trim().is_empty());
    let last_prompt = if on_page {
        None
    } else {
        conn.prepare_cached(&format!(
            "SELECT content FROM messages WHERE session_id = ?1 AND role = 'user'
             AND trim(content, {BLANKS}) <> '' ORDER BY id DESC LIMIT 1"
        ))?
        .query_row(params![session_id], |r| r.get(0))
        .optional()?
    };
    Ok(ChatSummary {
        chars: usize::try_from(chars).unwrap_or_default(),
        last_prompt,
    })
}

fn load_page(
    conn: &Connection,
    session_id: &str,
    req: &ChatPageRequest,
) -> Result<Option<ChatPage>> {
    let Some(rev) = session_rev(conn, session_id)? else {
        return Ok(None);
    };
    let limit = req.limit.unwrap_or(usize::MAX);
    let newest: Option<(i64, String)> = conn
        .prepare_cached(
            "SELECT id, created_at FROM messages WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
        )?
        .query_row(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (last, last_at) = newest.unwrap_or_default();
    let total: i64 = conn
        .prepare_cached("SELECT COUNT(*) FROM messages WHERE session_id = ?1")?
        .query_row(params![session_id], |r| r.get(0))?;
    let page = |messages, older, reset, summary| {
        Some(ChatPage {
            messages,
            cursor: format!("{last}.{}", row_version(rev, last, &last_at)),
            total: usize::try_from(total).unwrap_or_default(),
            older,
            reset,
            summary,
        })
    };
    if let Some(before) = req.before {
        let (rows, older) = rows_before(conn, session_id, rev, before, limit)?;
        return Ok(page(rows, older, false, None));
    }
    if let Some(cursor) = req.after.as_deref() {
        if let Some(seen) = resolve_cursor(conn, session_id, rev, cursor)? {
            if let Some(rows) = rows_after(conn, session_id, rev, seen, limit)? {
                return Ok(page(rows, None, false, None));
            }
        }
    }
    let (rows, older) = rows_before(conn, session_id, rev, i64::MAX, limit)?;
    let summary = match req.summary {
        true => Some(summary(conn, session_id, &rows)?),
        false => None,
    };
    Ok(page(rows, older, true, summary))
}

/// The attachment file a `file://` reference names, looked up by its own folder and name
/// inside `<data_dir>/attachments`. The rest of the stored path is ignored, because a client
/// can save any text as an image reference. On Windows the stored path has backslashes.
fn attachment_file(data_dir: &Path, reference: &str) -> Option<PathBuf> {
    let mut parts = reference
        .strip_prefix("file://")?
        .rsplit(std::path::is_separator);
    let (name, folder) = (parts.next()?, parts.next()?);
    let (stem, ext) = name.split_once('.')?;
    let plain = |s: &str, extra: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    if !(plain(stem, "") && plain(ext, "") && plain(folder, "-_")) {
        return None;
    }
    let root = std::fs::canonicalize(data_dir.join("attachments")).ok()?;
    let path = std::fs::canonicalize(root.join(folder).join(name)).ok()?;
    path.starts_with(&root).then_some(path)
}

/// Known picture types only, so nothing stored here can be served as a page or a script.
fn image_mime(raw: &str) -> Option<&'static str> {
    Some(match raw.trim().to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/webp" => "image/webp",
        "image/gif" => "image/gif",
        "image/bmp" => "image/bmp",
        "image/svg+xml" => "image/svg+xml",
        "image/avif" => "image/avif",
        "image/heic" => "image/heic",
        "image/tiff" => "image/tiff",
        _ => return None,
    })
}

fn read_image(data_dir: Option<&Path>, stored: &str) -> Option<(&'static str, Vec<u8>)> {
    use base64::Engine as _;
    if let Some((mime, payload)) = split_image_data_url(stored) {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload.trim())
            .ok()?;
        return Some((image_mime(mime)?, bytes));
    }
    let path = attachment_file(data_dir?, stored)?;
    let mime = image_mime(mime_for_image_extension(&path))?;
    Some((mime, std::fs::read(&path).ok()?))
}

impl SessionStore {
    /// One page of the chat view, or `None` if there is no such session.
    pub async fn chat_page(
        &self,
        session_id: &str,
        req: ChatPageRequest,
    ) -> Result<Option<ChatPage>> {
        let session_id = session_id.to_string();
        self.with_reader(move |conn| {
            // One read transaction, so the rows, the count and the cursor agree.
            let tx = conn.transaction()?;
            let page = load_page(&tx, &session_id, &req)?;
            tx.commit()?;
            Ok(page)
        })
        .await
    }

    /// Picture number `index` of a message, or `None` if this session has no such picture.
    pub async fn message_image(
        &self,
        session_id: &str,
        message_id: i64,
        index: usize,
        version: &str,
    ) -> Result<Option<MessageImage>> {
        let session_id = session_id.to_string();
        let version = version.to_string();
        let path = format!("$[{index}]");
        let found: Option<(Option<String>, String)> = self
            .with_reader(move |conn| {
                let tx = conn.transaction()?;
                let Some(rev) = session_rev(&tx, &session_id)? else {
                    return Ok(None);
                };
                let row: Option<(Option<String>, String)> = tx
                    .prepare_cached(
                        "SELECT CASE WHEN json_valid(images) THEN json_extract(images, ?3) END,
                                created_at
                         FROM messages WHERE id = ?1 AND session_id = ?2",
                    )?
                    .query_row(params![message_id, session_id, path], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?;
                tx.commit()?;
                Ok(row.map(|(stored, at)| (stored, row_version(rev, message_id, &at))))
            })
            .await?;
        let Some((Some(stored), current)) = found else {
            return Ok(None);
        };
        let data_dir = self.data_dir.clone();
        let image =
            tokio::task::spawn_blocking(move || read_image(data_dir.as_deref(), &stored)).await?;
        Ok(image.map(|(mime, bytes)| MessageImage {
            mime,
            bytes,
            version_matches: current == version,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::ChatMessage;
    use super::*;
    use base64::Engine as _;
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

    fn call(id: &str, tool: &str, args: Value) -> Value {
        json!([{"id": id, "type": "function",
                "function": {"name": tool, "arguments": args.to_string()}}])
    }

    fn result(id: &str, tool: &str, content: &str) -> ChatMessage {
        ChatMessage {
            tool_call_id: Some(id.into()),
            name: Some(tool.into()),
            ..msg("tool", content)
        }
    }

    fn png(byte: u8) -> (Vec<u8>, String) {
        let bytes = vec![0x89, b'P', b'N', b'G', byte];
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        (bytes, format!("data:image/png;base64,{data}"))
    }

    struct Fixture {
        store: SessionStore,
        sid: String,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = SessionStore::open(&dir.path().join("sessions.db")).unwrap();
            let sid = store.create_session("chat").await.unwrap();
            Self {
                store,
                sid,
                _dir: dir,
            }
        }

        async fn add(&self, m: ChatMessage) -> i64 {
            self.store
                .append_message_returning_id(&self.sid, &m)
                .await
                .unwrap()
        }

        async fn page(&self, req: ChatPageRequest) -> ChatPage {
            self.store.chat_page(&self.sid, req).await.unwrap().unwrap()
        }

        async fn after(&self, cursor: &str, limit: usize) -> ChatPage {
            self.page(ChatPageRequest {
                limit: Some(limit),
                after: Some(cursor.into()),
                ..Default::default()
            })
            .await
        }

        async fn sql(&self, sql: &'static str) {
            self.store
                .with_conn(move |c| Ok(c.execute(sql, []).map(|_| ())?))
                .await
                .unwrap();
        }
    }

    fn texts(page: &ChatPage) -> Vec<&str> {
        page.messages.iter().map(|m| m.content.as_str()).collect()
    }

    #[tokio::test]
    async fn leaves_out_rows_and_fields_the_chat_does_not_draw() {
        let f = Fixture::new().await;
        f.add(msg("system", "rules")).await;
        f.add(msg("user", "q")).await;
        f.add(ChatMessage {
            tool_calls: Some(call("c1", "read_file", json!({"path": "/x"}))),
            ..msg("assistant", " \n")
        })
        .await;
        f.add(result("c1", "read_file", "a long file")).await;
        f.add(ChatMessage {
            reasoning_content: Some("why".into()),
            ..msg("assistant", "")
        })
        .await;
        f.add(ChatMessage {
            tir_hops: Some(vec![TirHopRecord {
                tool: "shell".into(),
                summary: "ran".into(),
                ok: true,
                latency_ms: 1.0,
                batch_id: None,
                batch_index: None,
                call_id: None,
                execution_mode: None,
                batch_wall_ms: None,
                output_preview: Some("tool output".into()),
            }]),
            ..msg("assistant", "a")
        })
        .await;

        let page = f.page(ChatPageRequest::default()).await;
        assert_eq!(texts(&page), ["q", "", "a"]);
        assert_eq!(page.messages[1].reasoning_content.as_deref(), Some("why"));
        assert_eq!(page.messages[2].tir_hops[0].summary, "ran");
        assert_eq!(page.messages[2].tir_hops[0].output_preview, None);
        assert_eq!((page.total, page.older, page.reset), (6, None, true));
    }

    #[tokio::test]
    async fn pages_backwards_without_gaps_or_repeats() {
        let f = Fixture::new().await;
        for i in 0..7 {
            f.add(msg("user", &format!("q{i}"))).await;
            f.add(msg("tool", "noise")).await;
        }
        let mut page = f
            .page(ChatPageRequest {
                limit: Some(3),
                ..Default::default()
            })
            .await;
        assert_eq!(texts(&page), ["q4", "q5", "q6"]);
        let mut seen: Vec<String> = Vec::new();
        loop {
            let rows: Vec<String> = texts(&page).iter().map(|s| s.to_string()).collect();
            seen.splice(0..0, rows);
            let Some(before) = page.older else { break };
            page = f
                .page(ChatPageRequest {
                    limit: Some(3),
                    before: Some(before),
                    ..Default::default()
                })
                .await;
            assert!(!page.reset);
        }
        assert_eq!(seen, ["q0", "q1", "q2", "q3", "q4", "q5", "q6"]);
    }

    #[tokio::test]
    async fn a_summary_describes_the_rows_that_were_not_sent() {
        let f = Fixture::new().await;
        f.add(msg("system", "rules")).await;
        f.add(msg("user", "  first \n")).await;
        f.add(msg("tool", "a long file")).await;
        f.add(msg("user", " ")).await;
        for i in 0..3 {
            f.add(ChatMessage {
                reasoning_content: Some("why\n".into()),
                ..msg("assistant", &format!("a{i}"))
            })
            .await;
        }
        let ask = |limit, after: Option<String>, before| ChatPageRequest {
            limit: Some(limit),
            before,
            after,
            summary: true,
        };

        let page = f.page(ask(2, None, None)).await;
        let whole = ChatSummary {
            chars: "first".len() + 3 * "a0why".len(),
            last_prompt: Some("  first \n".into()),
        };
        assert_eq!(page.summary, Some(whole.clone()));
        // The prompt is on this page, so it is not sent twice.
        let all = f.page(ask(9, None, None)).await;
        assert_eq!(
            all.summary,
            Some(ChatSummary {
                last_prompt: None,
                ..whole
            })
        );
        // New and older rows come on top of a summary the client already has.
        assert_eq!(f.page(ask(9, Some(page.cursor), None)).await.summary, None);
        assert_eq!(f.page(ask(9, None, page.older)).await.summary, None);
        assert_eq!(f.page(ChatPageRequest::default()).await.summary, None);
    }

    #[tokio::test]
    async fn a_cursor_returns_only_new_rows() {
        let f = Fixture::new().await;
        let empty = f.page(ChatPageRequest::default()).await;
        f.add(msg("user", "q1")).await;
        let first = f.after(&empty.cursor, 10).await;
        assert_eq!((texts(&first), first.reset), (vec!["q1"], false));

        let idle = f.after(&first.cursor, 10).await;
        assert!(idle.messages.is_empty() && !idle.reset);
        assert_eq!(idle.cursor, first.cursor);

        f.add(msg("tool", "noise")).await;
        f.add(msg("assistant", "a1")).await;
        let next = f.after(&first.cursor, 10).await;
        assert_eq!((texts(&next), next.reset), (vec!["a1"], false));
        assert_eq!(next.total, 3);
    }

    #[tokio::test]
    async fn a_cursor_from_before_a_rewrite_gets_a_fresh_page() {
        for rewrite in [
            "UPDATE messages SET content = 'edited' WHERE content = 'q1'",
            "DELETE FROM messages WHERE content = 'q1'",
            "DELETE FROM messages WHERE content = 'a1'",
        ] {
            let f = Fixture::new().await;
            f.add(msg("user", "q1")).await;
            f.add(msg("assistant", "a1")).await;
            let before = f.page(ChatPageRequest::default()).await;
            f.sql(rewrite).await;
            f.add(msg("user", "q2")).await;
            let page = f.after(&before.cursor, 10).await;
            assert!(page.reset, "{rewrite}");
            assert_eq!(page.messages.last().unwrap().content, "q2");
            assert_eq!(page.messages.len(), page.total, "{rewrite}");
        }
    }

    #[tokio::test]
    async fn a_cursor_does_not_match_a_reused_id_another_session_or_garbage() {
        let f = Fixture::new().await;
        f.add(msg("user", "q1")).await;
        let id = f.add(msg("assistant", "a1")).await;
        let cursor = f.page(ChatPageRequest::default()).await.cursor;

        let other = f.store.create_session("other").await.unwrap();
        f.store
            .append_message(&other, &msg("user", "x"))
            .await
            .unwrap();
        let req = ChatPageRequest {
            after: Some(cursor.clone()),
            ..Default::default()
        };
        assert!(f.store.chat_page(&other, req).await.unwrap().unwrap().reset);
        for bad in ["", "7", "x.y", ".", &format!("{id}."), "0.zz", "-1.a"] {
            assert!(f.after(bad, 10).await.reset, "{bad:?}");
        }

        // A restored backup: no trigger ran, and the id now belongs to another message.
        f.sql("DROP TRIGGER messages_rev_au").await;
        f.sql("UPDATE messages SET content = 'b1', created_at = '2020-01-01' WHERE content = 'a1'")
            .await;
        assert!(f.after(&cursor, 10).await.reset);
    }

    #[tokio::test]
    async fn too_many_new_rows_restart_at_the_tail() {
        let f = Fixture::new().await;
        f.add(msg("user", "q")).await;
        let cursor = f.page(ChatPageRequest::default()).await.cursor;
        for i in 0..4 {
            f.add(msg("assistant", &format!("a{i}"))).await;
        }
        let page = f.after(&cursor, 3).await;
        assert_eq!((texts(&page), page.reset), (vec!["a1", "a2", "a3"], true));
        assert!(page.older.is_some());
        assert!(!f.after(&cursor, 4).await.reset);
    }

    #[tokio::test]
    async fn attached_files_show_once_their_result_is_stored() {
        let f = Fixture::new().await;
        f.add(msg("user", "make a file")).await;
        let args = json!({"path": "/tmp/a.png", "label": "A"});
        let owner = f
            .add(ChatMessage {
                tool_calls: Some(call("c1", "file_attach", args)),
                ..msg("assistant", "")
            })
            .await;
        let before = f.page(ChatPageRequest::default()).await;
        assert_eq!(texts(&before), ["make a file"]);

        f.add(result("c1", "file_attach", "attached: /tmp/a.png"))
            .await;
        for page in [
            f.after(&before.cursor, 10).await,
            f.page(ChatPageRequest::default()).await,
        ] {
            let row = page.messages.last().unwrap();
            assert_eq!(row.id, owner);
            assert_eq!(
                row.attachments,
                [ChatAttachment {
                    path: "/tmp/a.png".into(),
                    label: Some("A".into())
                }]
            );
        }

        f.add(ChatMessage {
            tool_calls: Some(call("c2", "file_attach", json!({"path": "/no"}))),
            ..msg("assistant", "")
        })
        .await;
        f.add(result("c2", "file_attach", "error: not found")).await;
        assert_eq!(f.page(ChatPageRequest::default()).await.messages.len(), 2);
    }

    #[tokio::test]
    async fn pictures_are_references_and_load_one_at_a_time() {
        let f = Fixture::new().await;
        let ((bytes, url), (old_bytes, old_url)) = (png(1), png(2));
        let id = f
            .add(ChatMessage {
                images: Some(vec![url, "https://example.com/a.png".into()]),
                ..msg("user", "look")
            })
            .await;
        // Rows from before pictures moved to files hold the data itself.
        let old_id = f.add(msg("user", "old")).await;
        let old_json = serde_json::to_string(&[old_url]).unwrap();
        f.store
            .with_conn(move |c| {
                c.execute(
                    "UPDATE messages SET images = ?1 WHERE id = ?2",
                    params![old_json, old_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let page = f.page(ChatPageRequest::default()).await;
        assert_eq!(
            page.messages[0].images,
            [
                ChatImage::Stored(0),
                ChatImage::Other("https://example.com/a.png".into())
            ]
        );
        assert_eq!(page.messages[1].images, [ChatImage::Stored(0)]);

        for (id, want, version) in [
            (id, bytes, &page.messages[0].version),
            (old_id, old_bytes, &page.messages[1].version),
        ] {
            let image = f.store.message_image(&f.sid, id, 0, version).await;
            let image = image.unwrap().unwrap();
            assert_eq!((image.mime, image.bytes), ("image/png", want));
            assert!(image.version_matches);
        }
        let stale = f.store.message_image(&f.sid, id, 0, "x").await.unwrap();
        assert!(!stale.unwrap().version_matches);
        for (sid, id, index) in [(f.sid.as_str(), id, 1), (&f.sid, id, 9), ("other", id, 0)] {
            assert!(f
                .store
                .message_image(sid, id, index, "x")
                .await
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn image_references_cannot_name_files_outside_the_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("attachments/s1");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("ab12.png"), b"img").unwrap();
        std::fs::write(folder.join("page.html"), b"<script>").unwrap();
        std::fs::write(dir.path().join("secret.png"), b"no").unwrap();
        std::fs::write(dir.path().join("attachments/top.png"), b"no").unwrap();
        let read = |r: &str| read_image(Some(dir.path()), r);

        // A data folder that moved still finds its own copy.
        assert_eq!(
            read("file:///old/home/attachments/s1/ab12.png"),
            Some(("image/png", b"img".to_vec()))
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("secret.png"), folder.join("link.png")).unwrap();
        for bad in [
            format!("file://{}/secret.png", dir.path().display()),
            format!(
                "file://{}/attachments/s1/../../secret.png",
                dir.path().display()
            ),
            "file:///etc/passwd".into(),
            "file:///attachments/s1/link.png".into(),
            "file:///attachments/s1/page.html".into(),
            "file:///attachments/s1/..".into(),
            "/attachments/s1/ab12.png".into(),
            r"file://C:\data\attachments\s1\..\..\secret.png".into(),
            r"file://C:\data\attachments\s1\page.html".into(),
            "data:text/html;base64,PHNjcmlwdD4=".into(),
        ] {
            assert_eq!(read(&bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn an_old_database_gains_the_rewrite_count_and_an_old_build_can_still_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SessionStore::open(&path).unwrap();
        let sid = store.create_session("chat").await.unwrap();
        store.append_message(&sid, &msg("user", "q")).await.unwrap();
        drop(store);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "DROP TRIGGER messages_rev_au; DROP TRIGGER messages_rev_ad;
             ALTER TABLE sessions DROP COLUMN messages_rev;",
        )
        .unwrap();

        let store = SessionStore::open(&path).unwrap();
        let req = ChatPageRequest::default();
        let page = store.chat_page(&sid, req).await.unwrap().unwrap();
        assert_eq!(page.messages.len(), 1);
        // The statements an older build runs.
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at) VALUES ('s2', '', '', '')",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM messages WHERE session_id = ?1", [&sid])
            .unwrap();
        let req = ChatPageRequest {
            after: Some(page.cursor),
            ..Default::default()
        };
        assert!(store.chat_page(&sid, req).await.unwrap().unwrap().reset);
        assert!(store.delete_session(&sid).await.unwrap());
        let gone = store.chat_page(&sid, ChatPageRequest::default()).await;
        assert!(gone.unwrap().is_none());
    }
}
