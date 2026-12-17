//! Structured Document (`.sdoc` / `structdoc` v0.2) parsing, safe HTML rendering,
//! filesystem discovery, and HTTP routes (`/api/sdoc`, `/api/sdoc/render`).
//!
//! Kept self-contained inside `modesty-gateways` (zero external path deps) so
//! standalone CI builds stay green across Linux and Windows.

use crate::routes::artifacts::{artifact_stable_id, collect_artifacts, ArtifactRecord};
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    Json,
};
use modesty_core::{ChatMessage, ModestyRuntime, SessionSummary};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

const MAX_SDOC_FILE_BYTES: u64 = 512 * 1024;
const MAX_DISK_SDOCS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SdocBlock {
    pub(crate) block_type: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) lines: Vec<String>,
}

impl SdocBlock {
    pub(crate) fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn tags(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for (k, v) in &self.attrs {
            if k == "tag" && !v.is_empty() {
                out.push(v.as_str());
            }
        }
        for line in &self.lines {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("tag=") {
                let val = rest.trim().trim_matches('"');
                if !val.is_empty() {
                    out.push(val);
                }
            }
        }
        out
    }

    pub(crate) fn field(&self, key: &str) -> Option<&str> {
        if let Some(v) = self.attr(key) {
            return Some(v);
        }
        for line in &self.lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim() == key {
                    let val = v.trim();
                    if !val.is_empty() {
                        return Some(val);
                    }
                }
            }
        }
        None
    }

    pub(crate) fn body_text(&self) -> String {
        self.lines.join("\n").trim().to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SdocDoc {
    pub(crate) blocks: Vec<SdocBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SdocMeta {
    pub(crate) title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) author: Option<String>,
    pub(crate) tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) status_level: Option<String>,
    pub(crate) block_count: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct DiskSdoc {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) filename: String,
    pub(crate) updated_at: String,
    pub(crate) content: String,
    pub(crate) meta: SdocMeta,
}

#[derive(Debug, Serialize)]
pub(crate) struct SdocListItem {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) author: Option<String>,
    pub(crate) tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) status_level: Option<String>,
    pub(crate) block_count: usize,
    pub(crate) source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_title: Option<String>,
    pub(crate) updated_at: String,
    pub(crate) content: String,
}

fn is_valid_block_header(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix('@') else {
        return false;
    };
    let name_end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let name = &rest[..name_end];
    !name.is_empty()
        && name != "end"
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub(crate) fn is_sdoc_doc_header(trimmed: &str) -> bool {
    trimmed == "@doc"
        || trimmed
            .strip_prefix("@doc")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn parse_header(trimmed: &str) -> Option<(String, Vec<(String, String)>)> {
    if !is_valid_block_header(trimmed) {
        return None;
    }
    let rest = &trimmed[1..];
    let mut chars = rest.char_indices().peekable();
    let mut name_end = rest.len();
    while let Some(&(idx, c)) = chars.peek() {
        if c.is_whitespace() {
            name_end = idx;
            break;
        }
        chars.next();
    }
    let block_type = rest[..name_end].to_string();
    let mut attrs = Vec::new();
    let attr_str = rest[name_end..].trim();
    let bytes = attr_str.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            continue;
        }
        let key = attr_str[key_start..i].to_string();
        i += 1; // skip '='
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let mut out = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next = attr_str[i + 1..].chars().next().unwrap_or('\\');
                    match next {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                    i += 1 + next.len_utf8();
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    let ch = attr_str[i..].chars().next().unwrap_or(' ');
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            out
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            attr_str[val_start..i].to_string()
        };
        if !key.is_empty() {
            attrs.push((key, val));
        }
    }
    Some((block_type, attrs))
}

/// Lenient `structdoc` parser suitable for both complete files and streaming previews.
/// Returns `None` if input does not begin with a `@doc` block.
pub(crate) fn parse_sdoc_lenient(input: &str) -> Option<SdocDoc> {
    let mut blocks: Vec<SdocBlock> = Vec::new();
    let mut current: Option<SdocBlock> = None;

    for raw_line in input.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();

        if let Some(ref mut blk) = current {
            if trimmed == "@end" {
                if let Some(done) = current.take() {
                    blocks.push(done);
                }
            } else {
                let preserve_raw = blk.block_type == "code" || blk.block_type == "diagram";
                if preserve_raw {
                    blk.lines.push(line.to_string());
                } else {
                    blk.lines.push(trimmed.to_string());
                }
            }
        } else {
            if trimmed.is_empty() {
                continue;
            }
            let Some((block_type, attrs)) = parse_header(trimmed) else {
                break;
            };
            if blocks.is_empty() && block_type != "doc" {
                return None;
            }
            current = Some(SdocBlock {
                block_type,
                attrs,
                lines: Vec::new(),
            });
        }
    }

    if let Some(open) = current {
        blocks.push(open);
    }

    if blocks.first().is_some_and(|b| b.block_type == "doc") {
        Some(SdocDoc { blocks })
    } else {
        None
    }
}

/// Starting at `start` (where `lines[start].trim()` is `@doc...`), consumes
/// consecutive `@<type> ... @end` blocks separated by blank lines.
/// Returns `(raw_sdoc, end_index_inclusive)` if at least one block closes with `@end`.
pub(crate) fn extract_raw_sdoc_span(lines: &[&str], start: usize) -> Option<(String, usize)> {
    if start >= lines.len() || !is_sdoc_doc_header(lines[start].trim()) {
        return None;
    }
    let mut i = start;
    let mut in_block = false;
    let mut last_end_idx: Option<usize> = None;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if in_block {
            if trimmed == "@end" {
                in_block = false;
                last_end_idx = Some(i);
            }
            i += 1;
        } else if trimmed.is_empty() {
            i += 1;
        } else if is_valid_block_header(trimmed) {
            in_block = true;
            i += 1;
        } else {
            break;
        }
    }

    let end_idx = last_end_idx?;
    let content = lines[start..=end_idx].join("\n");
    Some((content, end_idx))
}

pub(crate) fn extract_sdoc_meta(input: &str, fallback_title: Option<&str>) -> SdocMeta {
    let Some(doc) = parse_sdoc_lenient(input) else {
        return SdocMeta {
            title: fallback_title.unwrap_or("Structured Doc").to_string(),
            author: None,
            tags: Vec::new(),
            summary: None,
            status_level: None,
            block_count: 0,
        };
    };

    let doc_blk = doc.blocks.first();
    let title = doc_blk
        .and_then(|b| b.field("title"))
        .map(ToString::to_string)
        .or_else(|| fallback_title.map(ToString::to_string))
        .unwrap_or_else(|| "Structured Doc".to_string());
    let author = doc_blk
        .and_then(|b| b.field("author"))
        .map(ToString::to_string);
    let tags = doc_blk
        .map(|b| b.tags().into_iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    let summary = doc
        .blocks
        .iter()
        .find(|b| b.block_type == "summary")
        .map(SdocBlock::body_text)
        .filter(|s| !s.is_empty());
    let status_level = doc
        .blocks
        .iter()
        .rev()
        .find(|b| b.block_type == "status")
        .and_then(|b| b.attr("level"))
        .map(|s| s.to_ascii_lowercase());

    SdocMeta {
        title,
        author,
        tags,
        summary,
        status_level,
        block_count: doc.blocks.len(),
    }
}

pub(crate) fn format_sdoc_subtitle(meta: &SdocMeta, extra_label: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(ref author) = meta.author {
        parts.push(author.clone());
    }
    if meta.block_count > 0 {
        parts.push(format!("{} blocks", meta.block_count));
    }
    if !meta.tags.is_empty() {
        let tag_str = meta
            .tags
            .iter()
            .take(3)
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ");
        parts.push(tag_str);
    }
    if let Some(extra) = extra_label {
        if !extra.is_empty() {
            parts.push(extra.to_string());
        }
    }
    if parts.is_empty() {
        "sdoc".to_string()
    } else {
        parts.join(" · ")
    }
}

fn sdoc_search_dirs() -> Vec<PathBuf> {
    let mut dirs_out = Vec::new();
    if let Ok(raw) = std::env::var("MODESTY_SDOC_DIRS") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for part in raw.split(sep) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                dirs_out.push(modesty_core::ModestyConfig::expand_path(trimmed));
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        dirs_out.push(home.join(".modesty").join("docs"));
        dirs_out.push(home.join("structured-doc").join("examples"));
        dirs_out.push(home.join("structured-doc").join("docs"));
    }
    dirs_out
}

fn format_system_time(st: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(st).to_rfc3339()
}

pub(crate) fn discover_disk_sdocs_in(dirs_to_scan: &[PathBuf]) -> Vec<DiskSdoc> {
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut items: Vec<(SystemTime, DiskSdoc)> = Vec::new();

    for raw_dir in dirs_to_scan {
        let Ok(canon_dir) = std::fs::canonicalize(raw_dir) else {
            continue;
        };
        if !canon_dir.is_dir() || !seen_dirs.insert(canon_dir.clone()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&canon_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if items.len() >= MAX_DISK_SDOCS {
                break;
            }
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_none_or(|e| !e.eq_ignore_ascii_case("sdoc"))
            {
                continue;
            }
            let Ok(canon_file) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !canon_file.starts_with(&canon_dir) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&canon_file) else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SDOC_FILE_BYTES {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&canon_file) else {
                continue;
            };
            if parse_sdoc_lenient(&content).is_none() {
                continue;
            }
            let id = artifact_stable_id("sdoc", &content);
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let filename = canon_file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("document.sdoc")
                .to_string();
            let stem = Path::new(&filename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Structured Doc");
            let sdoc_meta = extract_sdoc_meta(&content, Some(stem));
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            items.push((
                mtime,
                DiskSdoc {
                    id,
                    path: canon_file.to_string_lossy().to_string(),
                    filename,
                    updated_at: format_system_time(mtime),
                    content,
                    meta: sdoc_meta,
                },
            ));
        }
    }

    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.filename.cmp(&b.1.filename)));
    items.into_iter().map(|(_, item)| item).collect()
}

pub(crate) fn discover_disk_sdocs() -> Vec<DiskSdoc> {
    discover_disk_sdocs_in(&sdoc_search_dirs())
}

pub(crate) fn discover_disk_sdoc_artifacts() -> Vec<ArtifactRecord> {
    discover_disk_sdocs()
        .into_iter()
        .map(|d| ArtifactRecord {
            id: d.id,
            kind: "sdoc".to_string(),
            title: d.meta.title.clone(),
            subtitle: format_sdoc_subtitle(&d.meta, Some(&d.filename)),
            content: d.content,
            language: Some("sdoc".to_string()),
            session_id: String::new(),
            session_title: "Docs".to_string(),
            session_updated_at: d.updated_at,
            message_index: 0,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Safe Inline Markup & HTML Renderer
// ---------------------------------------------------------------------------

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn is_safe_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return false;
    }
    if trimmed.starts_with('#') || (trimmed.starts_with('/') && !trimmed.starts_with("//")) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

fn render_inline_html(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < len {
        // Backslash escape
        if chars[i] == '\\' && i + 1 < len {
            let next = chars[i + 1];
            if matches!(next, '*' | '_' | '`' | '[' | ']' | '\\') {
                out.push_str(&escape_html(&next.to_string()));
                i += 2;
                continue;
            }
        }

        // Inline code: `...`
        if chars[i] == '`' {
            if let Some(end) = ((i + 1)..len).find(|&j| chars[j] == '`') {
                if end > i + 1 {
                    let inner: String = chars[i + 1..end].iter().collect();
                    out.push_str("<code>");
                    out.push_str(&escape_html(&inner));
                    out.push_str("</code>");
                    i = end + 1;
                    continue;
                }
            }
        }

        // Link: [text](url) with balanced parentheses inside URL
        if chars[i] == '[' {
            if let Some(close_b) = ((i + 1)..len).find(|&j| chars[j] == ']') {
                if close_b > i + 1 && close_b + 1 < len && chars[close_b + 1] == '(' {
                    let mut depth = 0usize;
                    let mut close_p = None;
                    for (j, &ch) in chars.iter().enumerate().skip(close_b + 1) {
                        match ch {
                            '(' => depth += 1,
                            ')' => {
                                depth -= 1;
                                if depth == 0 {
                                    close_p = Some(j);
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(end_p) = close_p {
                        if end_p > close_b + 2 {
                            let label: String = chars[i + 1..close_b].iter().collect();
                            let url: String = chars[close_b + 2..end_p].iter().collect();
                            if is_safe_url(&url) {
                                out.push_str("<a href=\"");
                                out.push_str(&escape_html(url.trim()));
                                out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer\">");
                                out.push_str(&escape_html(&label));
                                out.push_str("</a>");
                            } else {
                                out.push_str(&escape_html(&label));
                            }
                            i = end_p + 1;
                            continue;
                        }
                    }
                }
            }
        }

        // Bold: *...* (non-whitespace flanking so `2 * 3 * 4` stays literal)
        if chars[i] == '*' && i + 1 < len && !chars[i + 1].is_whitespace() && chars[i + 1] != '*' {
            let mut end = None;
            for j in (i + 1)..len {
                if chars[j] == '*' && !chars[j - 1].is_whitespace() {
                    end = Some(j);
                    break;
                }
            }
            if let Some(end_idx) = end {
                let inner: String = chars[i + 1..end_idx].iter().collect();
                out.push_str("<strong>");
                out.push_str(&escape_html(&inner));
                out.push_str("</strong>");
                i = end_idx + 1;
                continue;
            }
        }

        // Italic: _..._ (word-boundary guarded so `snake_case_var` stays literal)
        let prev_is_word = i > 0 && is_word_char(chars[i - 1]);
        if chars[i] == '_'
            && !prev_is_word
            && i + 1 < len
            && !chars[i + 1].is_whitespace()
            && chars[i + 1] != '_'
        {
            let mut end = None;
            for j in (i + 1)..len {
                let next_is_word = j + 1 < len && is_word_char(chars[j + 1]);
                if chars[j] == '_' && !chars[j - 1].is_whitespace() && !next_is_word {
                    end = Some(j);
                    break;
                }
            }
            if let Some(end_idx) = end {
                let inner: String = chars[i + 1..end_idx].iter().collect();
                out.push_str("<em>");
                out.push_str(&escape_html(&inner));
                out.push_str("</em>");
                i = end_idx + 1;
                continue;
            }
        }

        out.push_str(&escape_html(&chars[i].to_string()));
        i += 1;
    }
    out
}

pub(crate) fn render_sdoc_fragment(doc: &SdocDoc) -> String {
    let mut out = String::from("<article class=\"sdoc-doc\">");
    for block in &doc.blocks {
        match block.block_type.as_str() {
            "doc" => {
                let title = block.field("title").unwrap_or("Untitled Document");
                let author = block.field("author");
                let tags = block.tags();
                out.push_str("<header class=\"sdoc-header\"><h1>");
                out.push_str(&render_inline_html(title));
                out.push_str("</h1>");
                if author.is_some() || !tags.is_empty() {
                    out.push_str("<div class=\"sdoc-meta\">");
                    if let Some(a) = author {
                        out.push_str("<span class=\"sdoc-author\">");
                        out.push_str(&escape_html(a));
                        out.push_str("</span>");
                    }
                    for tag in tags {
                        out.push_str("<span class=\"sdoc-tag\">#");
                        out.push_str(&escape_html(tag));
                        out.push_str("</span>");
                    }
                    out.push_str("</div>");
                }
                out.push_str("</header>");
            }
            "summary" => {
                out.push_str("<section class=\"sdoc-summary\"><p>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</p></section>");
            }
            "section" => {
                out.push_str("<section class=\"sdoc-section\">");
                if let Some(title) = block.attr("title") {
                    out.push_str("<h2>");
                    out.push_str(&render_inline_html(title));
                    out.push_str("</h2>");
                }
                out.push_str("<p>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</p></section>");
            }
            "facts" => {
                out.push_str("<dl class=\"sdoc-facts\">");
                for line in &block.lines {
                    if let Some((k, v)) = line.split_once(':') {
                        out.push_str("<div class=\"sdoc-fact\"><dt>");
                        out.push_str(&escape_html(k.trim()));
                        out.push_str("</dt><dd>");
                        out.push_str(&render_inline_html(v.trim()));
                        out.push_str("</dd></div>");
                    }
                }
                out.push_str("</dl>");
            }
            "table" => {
                let rows: Vec<Vec<&str>> = block
                    .lines
                    .iter()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| l.split('|').map(str::trim).collect())
                    .collect();
                if let Some((header, body)) = rows.split_first() {
                    out.push_str(
                        "<div class=\"sdoc-table-wrap\"><table class=\"sdoc-table\"><thead><tr>",
                    );
                    for cell in header {
                        out.push_str("<th>");
                        out.push_str(&render_inline_html(cell));
                        out.push_str("</th>");
                    }
                    out.push_str("</tr></thead><tbody>");
                    for row in body {
                        out.push_str("<tr>");
                        for cell in row {
                            out.push_str("<td>");
                            out.push_str(&render_inline_html(cell));
                            out.push_str("</td>");
                        }
                        out.push_str("</tr>");
                    }
                    out.push_str("</tbody></table></div>");
                }
            }
            "code" => {
                let lang = block.attr("lang").unwrap_or("text");
                out.push_str("<div class=\"sdoc-code\"><div class=\"sdoc-code-lang\">");
                out.push_str(&escape_html(lang));
                out.push_str("</div><pre><code>");
                out.push_str(&escape_html(&block.lines.join("\n")));
                out.push_str("</code></pre></div>");
            }
            "list" => {
                out.push_str("<ul class=\"sdoc-list\">");
                for line in &block.lines {
                    let item = line
                        .trim()
                        .strip_prefix("- ")
                        .or_else(|| line.trim().strip_prefix("* "))
                        .unwrap_or(line.trim());
                    if !item.is_empty() {
                        out.push_str("<li>");
                        out.push_str(&render_inline_html(item));
                        out.push_str("</li>");
                    }
                }
                out.push_str("</ul>");
            }
            "quote" => {
                out.push_str("<blockquote class=\"sdoc-quote\"><p>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</p>");
                if let Some(src) = block.attr("source") {
                    out.push_str("<cite>— ");
                    out.push_str(&escape_html(src));
                    out.push_str("</cite>");
                }
                out.push_str("</blockquote>");
            }
            "decision" => {
                out.push_str("<aside class=\"sdoc-callout sdoc-decision\"><div class=\"sdoc-eyebrow\">DECISION</div>");
                if let Some(title) = block.attr("title") {
                    out.push_str("<h3>");
                    out.push_str(&render_inline_html(title));
                    out.push_str("</h3>");
                }
                out.push_str("<p>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</p></aside>");
            }
            "question" => {
                out.push_str("<aside class=\"sdoc-callout sdoc-question\"><div class=\"sdoc-eyebrow\">QUESTION</div>");
                if let Some(title) = block.attr("title") {
                    out.push_str("<h3>");
                    out.push_str(&render_inline_html(title));
                    out.push_str("</h3>");
                }
                out.push_str("<p>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</p></aside>");
            }
            "diagram" => {
                out.push_str("<pre class=\"sdoc-diagram\">");
                out.push_str(&escape_html(&block.lines.join("\n")));
                out.push_str("</pre>");
            }
            "status" => {
                let raw_level = block.attr("level").unwrap_or("info").to_ascii_lowercase();
                let level = match raw_level.as_str() {
                    "ok" | "warn" | "error" | "info" => raw_level.as_str(),
                    _ => "info",
                };
                out.push_str("<div class=\"sdoc-status sdoc-status-");
                out.push_str(level);
                out.push_str("\"><span class=\"sdoc-status-badge\">");
                out.push_str(&level.to_ascii_uppercase());
                out.push_str("</span><span>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</span></div>");
            }
            "metric" => {
                out.push_str("<div class=\"sdoc-metrics\">");
                for line in &block.lines {
                    let parts: Vec<&str> = line.split('|').map(str::trim).collect();
                    if parts.len() >= 2 {
                        let lvl = parts.get(3).copied().unwrap_or("info").to_ascii_lowercase();
                        let safe_lvl = match lvl.as_str() {
                            "ok" | "warn" | "error" => lvl.as_str(),
                            _ => "info",
                        };
                        out.push_str("<div class=\"sdoc-metric sdoc-lvl-");
                        out.push_str(safe_lvl);
                        out.push_str("\"><div class=\"sdoc-metric-lbl\">");
                        out.push_str(&escape_html(parts[0]));
                        out.push_str("</div><div class=\"sdoc-metric-val\">");
                        out.push_str(&escape_html(parts[1]));
                        out.push_str("</div>");
                        if let Some(delta) = parts.get(2).filter(|s| !s.is_empty()) {
                            out.push_str("<div class=\"sdoc-metric-delta\">");
                            out.push_str(&escape_html(delta));
                            out.push_str("</div>");
                        }
                        out.push_str("</div>");
                    }
                }
                out.push_str("</div>");
            }
            "chart" => {
                let title = block.attr("title").unwrap_or("Chart");
                let unit = block.attr("unit").unwrap_or("");
                let mut rows: Vec<(&str, f64, &str)> = Vec::new();
                let mut max_v: f64 = 0.0;
                for line in &block.lines {
                    let parts: Vec<&str> = line.split('|').map(str::trim).collect();
                    if parts.len() >= 2 {
                        if let Ok(v) = parts[1].parse::<f64>() {
                            if v > max_v {
                                max_v = v;
                            }
                            let lvl = parts.get(2).copied().unwrap_or("info");
                            rows.push((parts[0], v, lvl));
                        }
                    }
                }
                out.push_str("<div class=\"sdoc-chart\"><h3>");
                out.push_str(&escape_html(title));
                out.push_str("</h3>");
                for (lbl, v, lvl) in rows {
                    let pct = if max_v > 0.0 {
                        (v / max_v * 100.0).clamp(3.0, 100.0)
                    } else {
                        3.0
                    };
                    let safe_lvl = match lvl.to_ascii_lowercase().as_str() {
                        "ok" => "ok",
                        "warn" => "warn",
                        "error" => "error",
                        _ => "info",
                    };
                    out.push_str("<div class=\"sdoc-bar-row\"><span>");
                    out.push_str(&escape_html(lbl));
                    out.push_str(
                        "</span><div class=\"sdoc-bar-track\"><div class=\"sdoc-bar-fill sdoc-lvl-",
                    );
                    out.push_str(safe_lvl);
                    out.push_str(&format!(
                        "\" style=\"width:{pct:.1}%\"></div></div><strong>{v}"
                    ));
                    out.push_str(&escape_html(unit));
                    out.push_str("</strong></div>");
                }
                out.push_str("</div>");
            }
            "timeline" => {
                out.push_str("<div class=\"sdoc-timeline\">");
                if let Some(title) = block.attr("title") {
                    out.push_str("<h3>");
                    out.push_str(&escape_html(title));
                    out.push_str("</h3>");
                }
                for line in &block.lines {
                    let parts: Vec<&str> = line.split('|').map(str::trim).collect();
                    if parts.len() >= 3 {
                        out.push_str("<div class=\"sdoc-tl-item\"><time>");
                        out.push_str(&escape_html(parts[0]));
                        out.push_str("</time><span>");
                        out.push_str(&render_inline_html(&parts[2..].join(" | ")));
                        out.push_str("</span></div>");
                    } else if parts.len() == 2 {
                        out.push_str("<div class=\"sdoc-tl-item\"><time>");
                        out.push_str(&escape_html(parts[0]));
                        out.push_str("</time><span>");
                        out.push_str(&render_inline_html(parts[1]));
                        out.push_str("</span></div>");
                    }
                }
                out.push_str("</div>");
            }
            "tasks" => {
                out.push_str("<div class=\"sdoc-tasks\">");
                if let Some(title) = block.attr("title") {
                    out.push_str("<h3>");
                    out.push_str(&escape_html(title));
                    out.push_str("</h3>");
                }
                out.push_str("<ul>");
                for line in &block.lines {
                    let t = line.trim();
                    if !t.is_empty() {
                        out.push_str("<li>");
                        out.push_str(&render_inline_html(t));
                        out.push_str("</li>");
                    }
                }
                out.push_str("</ul></div>");
            }
            "action" => {
                let title = block.field("title").unwrap_or("Action");
                let target = block.attr("target").unwrap_or("local");
                let risk = block.attr("risk").unwrap_or("med");
                let cmd = block.field("cmd").unwrap_or("");
                out.push_str("<aside class=\"sdoc-callout sdoc-action\"><div class=\"sdoc-eyebrow\">ACTION · ");
                out.push_str(&escape_html(target));
                out.push_str(" · RISK ");
                out.push_str(&escape_html(&risk.to_ascii_uppercase()));
                out.push_str("</div><h3>");
                out.push_str(&render_inline_html(title));
                out.push_str("</h3>");
                if !cmd.is_empty() {
                    out.push_str("<pre><code>");
                    out.push_str(&escape_html(cmd));
                    out.push_str("</code></pre>");
                }
                out.push_str("</aside>");
            }
            "answer" => {
                let by = block.attr("by").unwrap_or("user");
                let r = block.attr("ref").unwrap_or("");
                out.push_str("<div class=\"sdoc-status sdoc-status-ok\"><span class=\"sdoc-status-badge\">ANSWER · ");
                out.push_str(&escape_html(by));
                if !r.is_empty() {
                    out.push_str(" · ");
                    out.push_str(&escape_html(r));
                }
                out.push_str("</span><span>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</span></div>");
            }
            other => {
                out.push_str("<section class=\"sdoc-section\"><div class=\"sdoc-eyebrow\">");
                out.push_str(&escape_html(other));
                out.push_str("</div><p>");
                out.push_str(&render_inline_html(&block.body_text()));
                out.push_str("</p></section>");
            }
        }
    }
    out.push_str("</article>");
    out
}

pub(crate) fn render_sdoc_standalone_html(doc: &SdocDoc, light: bool) -> String {
    let title = doc
        .blocks
        .first()
        .and_then(|b| b.field("title"))
        .unwrap_or("Structured Doc");
    let (bg, panel, panel2, border, ink, muted, accent, sec, green, amber, red, code_bg) = if light
    {
        (
            "#EDE9DF",
            "#F7F4EC",
            "#E3DED2",
            "rgba(0,0,0,.14)",
            "#2B2825",
            "#605C56",
            "#BA3022",
            "#1F7A75",
            "#167042",
            "#92520A",
            "#B62A2A",
            "#EFECE4",
        )
    } else {
        (
            "#2A2827",
            "#34312F",
            "#3F3C3A",
            "rgba(236,232,224,.16)",
            "#ECE8E0",
            "#BCB8B1",
            "#FF7260",
            "#6CF2EA",
            "#6CF2EA",
            "#EAB367",
            "#FF7260",
            "#161514",
        )
    };
    let frag = render_sdoc_fragment(doc);
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title><style>
:root{{--bg:{bg};--panel:{panel};--panel2:{panel2};--border:{border};--ink:{ink};--muted:{muted};--accent:{accent};--sec:{sec};--green:{green};--amber:{amber};--red:{red};--code-bg:{code_bg}}}
*{{box-sizing:border-box}}body{{margin:0;padding:18px 16px 36px;background:var(--bg);color:var(--ink);font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;line-height:1.6}}
.sdoc-doc{{max-width:740px;margin:0 auto;display:flex;flex-direction:column;gap:14px}}
.sdoc-header{{padding-bottom:12px;border-bottom:1px solid var(--border)}}.sdoc-header h1{{margin:0 0 8px;font-size:1.35rem;line-height:1.25}}
.sdoc-meta{{display:flex;flex-wrap:wrap;gap:6px;align-items:center}}.sdoc-author{{font-size:.82rem;color:var(--muted);margin-right:4px}}
.sdoc-tag{{font-size:.72rem;font-family:ui-monospace,Menlo,monospace;padding:2px 8px;border-radius:999px;background:var(--panel2);border:1px solid var(--border);color:var(--sec)}}
.sdoc-summary{{background:var(--panel);border:1px solid var(--border);border-left:3px solid var(--accent);border-radius:10px;padding:12px 14px}}.sdoc-summary p{{margin:0}}
.sdoc-section h2{{margin:0 0 6px;font-size:1.05rem}}.sdoc-section p{{margin:0;color:var(--ink)}}
.sdoc-facts{{margin:0;background:var(--panel);border:1px solid var(--border);border-radius:10px;overflow:hidden}}
.sdoc-fact{{display:flex;justify-content:space-between;gap:12px;padding:8px 12px;border-bottom:1px solid var(--border)}}.sdoc-fact:last-child{{border-bottom:none}}
.sdoc-fact dt{{font-family:ui-monospace,Menlo,monospace;font-size:.78rem;color:var(--muted)}}.sdoc-fact dd{{margin:0;font-weight:600;text-align:right}}
.sdoc-table-wrap{{overflow-x:auto;border:1px solid var(--border);border-radius:10px;background:var(--panel)}}
.sdoc-table{{width:100%;border-collapse:collapse;font-size:.86rem}}.sdoc-table th,.sdoc-table td{{padding:8px 10px;text-align:left;border-bottom:1px solid var(--border)}}
.sdoc-table th{{font-size:.76rem;text-transform:uppercase;letter-spacing:.04em;color:var(--muted);background:var(--panel2)}}.sdoc-table tr:last-child td{{border-bottom:none}}
.sdoc-code{{border:1px solid var(--border);border-radius:10px;background:var(--code-bg);overflow:hidden}}
.sdoc-code-lang{{padding:5px 10px;font-size:.72rem;font-family:ui-monospace,Menlo,monospace;color:var(--muted);border-bottom:1px solid var(--border)}}
.sdoc-code pre,.sdoc-diagram{{margin:0;padding:12px;overflow-x:auto;font-family:ui-monospace,Menlo,monospace;font-size:.82rem;line-height:1.45}}
.sdoc-diagram{{border:1px solid var(--border);border-radius:10px;background:var(--code-bg)}}
.sdoc-list{{margin:0;padding-left:20px}}.sdoc-quote{{margin:0;padding:8px 14px;border-left:3px solid var(--sec);color:var(--muted);font-style:italic}}.sdoc-quote p{{margin:0 0 4px}}.sdoc-quote cite{{font-style:normal;font-size:.8rem;color:var(--muted)}}
.sdoc-callout{{padding:12px 14px;border-radius:10px;border:1px solid var(--border);background:var(--panel)}}.sdoc-decision{{border-left:3px solid var(--accent)}}.sdoc-question{{border-left:3px solid var(--amber)}}
.sdoc-eyebrow{{font-size:.68rem;font-weight:700;letter-spacing:.08em;color:var(--muted);margin-bottom:4px}}.sdoc-callout h3{{margin:0 0 6px;font-size:.98rem}}.sdoc-callout p{{margin:0}}
.sdoc-status{{display:flex;align-items:flex-start;gap:10px;padding:10px 12px;border-radius:10px;border:1px solid var(--border);background:var(--panel)}}
.sdoc-status-badge{{font-size:.68rem;font-weight:700;padding:2px 7px;border-radius:6px;font-family:ui-monospace,Menlo,monospace;flex-shrink:0}}
.sdoc-status-ok .sdoc-status-badge{{background:rgba(108,242,234,.18);color:var(--green)}}.sdoc-status-warn .sdoc-status-badge{{background:rgba(234,179,103,.2);color:var(--amber)}}
.sdoc-status-error .sdoc-status-badge{{background:rgba(255,114,96,.2);color:var(--red)}}.sdoc-status-info .sdoc-status-badge{{background:var(--panel2);color:var(--sec)}}
code{{font-family:ui-monospace,Menlo,monospace;font-size:.88em;padding:1px 5px;border-radius:5px;background:var(--panel2);color:var(--sec)}}a{{color:var(--accent)}}
</style></head><body>{frag}</body></html>"#,
        title = escape_html(title),
    )
}

// ---------------------------------------------------------------------------
// HTTP Route Handlers
// ---------------------------------------------------------------------------

/// `GET /api/sdoc` — Lists `.sdoc` documents from configured disk folders
/// (`~/.modesty/docs`, `~/structured-doc/examples`, `MODESTY_SDOC_DIRS`) AND
/// `.sdoc` documents emitted across chat sessions, deduplicated by content id.
pub(crate) async fn api_sdoc_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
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

    let items = tokio::task::spawn_blocking(move || {
        let mut out: Vec<SdocListItem> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for d in discover_disk_sdocs() {
            if seen.insert(d.id.clone()) {
                out.push(SdocListItem {
                    id: d.id,
                    title: d.meta.title.clone(),
                    subtitle: format_sdoc_subtitle(&d.meta, Some(&d.filename)),
                    author: d.meta.author,
                    tags: d.meta.tags,
                    summary: d.meta.summary,
                    status_level: d.meta.status_level,
                    block_count: d.meta.block_count,
                    source: "file".to_string(),
                    path: Some(d.path),
                    session_id: None,
                    session_title: None,
                    updated_at: d.updated_at,
                    content: d.content,
                });
            }
        }

        for art in collect_artifacts(&pairs) {
            if art.kind != "sdoc" {
                continue;
            }
            if seen.insert(art.id.clone()) {
                let meta = extract_sdoc_meta(&art.content, Some(&art.title));
                out.push(SdocListItem {
                    id: art.id,
                    title: meta.title.clone(),
                    subtitle: format_sdoc_subtitle(&meta, None),
                    author: meta.author,
                    tags: meta.tags,
                    summary: meta.summary,
                    status_level: meta.status_level,
                    block_count: meta.block_count,
                    source: "chat".to_string(),
                    path: None,
                    session_id: Some(art.session_id),
                    session_title: Some(art.session_title),
                    updated_at: art.session_updated_at,
                    content: art.content,
                });
            }
        }
        out
    })
    .await
    .unwrap_or_default();

    Json(json!({
        "total": items.len(),
        "docs": items,
    }))
}

#[derive(Debug, Deserialize)]
pub(crate) struct SdocRenderRequest {
    pub(crate) content: String,
    #[serde(default)]
    pub(crate) standalone: bool,
    #[serde(default)]
    pub(crate) theme: Option<String>,
}

/// `POST /api/sdoc/render` — Renders `.sdoc` text to safe HTML (JSON envelope or
/// raw `text/html` when `Accept: text/html` is requested).
pub(crate) async fn api_sdoc_render(
    headers: HeaderMap,
    Json(req): Json<SdocRenderRequest>,
) -> axum::response::Response {
    if req.content.len() > MAX_SDOC_FILE_BYTES as usize {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "ok": false, "error": "document exceeds 512 KiB limit" })),
        )
            .into_response();
    }
    let Some(doc) = parse_sdoc_lenient(&req.content) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "input must start with a @doc block" })),
        )
            .into_response();
    };
    let meta = extract_sdoc_meta(&req.content, None);
    let light = req
        .theme
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("light") || t.eq_ignore_ascii_case("paper"));
    let html = if req.standalone {
        render_sdoc_standalone_html(&doc, light)
    } else {
        render_sdoc_fragment(&doc)
    };

    let wants_html = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("text/html") && !s.contains("application/json"));

    if wants_html {
        (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'",
                ),
            ],
            Html(html),
        )
            .into_response()
    } else {
        Json(json!({
            "ok": true,
            "meta": meta,
            "html": html,
        }))
        .into_response()
    }
}

pub(crate) fn build_sdoc_digest(doc: &SdocDoc, public_only: bool) -> String {
    let mut out = String::new();
    let answered: HashSet<&str> = doc
        .blocks
        .iter()
        .filter(|b| b.block_type == "answer")
        .filter_map(|b| b.attr("ref"))
        .collect();
    let visible: Vec<&SdocBlock> = doc
        .blocks
        .iter()
        .filter(|b| {
            !public_only
                || b.block_type == "doc"
                || !b
                    .attr("visibility")
                    .is_some_and(|v| v.eq_ignore_ascii_case("internal"))
        })
        .collect();

    if let Some(hdr) = visible.first() {
        out.push_str("# ");
        out.push_str(hdr.field("title").unwrap_or("Structured Doc"));
        out.push('\n');
    }
    if let Some(st) = visible.iter().rev().find(|b| b.block_type == "status") {
        let lvl = st.attr("level").unwrap_or("info").to_ascii_uppercase();
        out.push_str(&format!("status [{lvl}]: {}\n", st.body_text()));
    }
    if let Some(sum) = visible.iter().find(|b| b.block_type == "summary") {
        out.push_str(&format!("summary: {}\n", sum.body_text()));
    }
    let mut metrics = Vec::new();
    for b in visible.iter().filter(|b| b.block_type == "metric") {
        for line in &b.lines {
            let p: Vec<&str> = line.split('|').map(str::trim).collect();
            if p.len() >= 2 {
                metrics.push(format!("{}={}", p[0], p[1]));
            }
        }
    }
    if !metrics.is_empty() {
        out.push_str(&format!("metrics: {}\n", metrics.join(" | ")));
    }
    for q in visible.iter().filter(|b| b.block_type == "question") {
        let qid = q.attr("id");
        if qid.is_some_and(|id| answered.contains(id)) {
            continue;
        }
        let title = q.attr("title").unwrap_or("Question");
        let opts = q
            .attr("options")
            .map(|o| format!(" (options: {o})"))
            .unwrap_or_default();
        out.push_str(&format!("open_question: {title}{opts}\n"));
    }
    out
}

#[derive(Debug, Deserialize)]
pub(crate) struct SdocDigestRequest {
    pub(crate) content: String,
    #[serde(default)]
    pub(crate) public_only: bool,
}

/// `POST /api/sdoc/digest` — Compact L0/L1 AI digest projection of any `.sdoc`.
pub(crate) async fn api_sdoc_digest(
    Json(req): Json<SdocDigestRequest>,
) -> axum::response::Response {
    if req.content.len() > MAX_SDOC_FILE_BYTES as usize {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "ok": false, "error": "document exceeds 512 KiB limit" })),
        )
            .into_response();
    }
    let Some(doc) = parse_sdoc_lenient(&req.content) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "input must start with a @doc block" })),
        )
            .into_response();
    };
    let digest = build_sdoc_digest(&doc, req.public_only);
    Json(json!({
        "ok": true,
        "est_tokens": (digest.len() / 4).max(1),
        "digest": digest,
    }))
    .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SdocQueryParams {
    pub(crate) metric: Option<String>,
}

/// `GET /api/sdoc/query` — Cross-document query over disk + chat `.sdoc` files
/// returning open questions, open tasks, decisions, actions, and metrics.
pub(crate) async fn api_sdoc_query(
    State(rt): State<Arc<ModestyRuntime>>,
    axum::extract::Query(params): axum::extract::Query<SdocQueryParams>,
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

    let metric_filter = params
        .metric
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty());

    let result = tokio::task::spawn_blocking(move || {
        let mut docs: Vec<(String, String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for d in discover_disk_sdocs() {
            if seen.insert(d.id.clone()) {
                docs.push((d.id, d.meta.title, d.content));
            }
        }
        for art in collect_artifacts(&pairs) {
            if art.kind == "sdoc" && seen.insert(art.id.clone()) {
                docs.push((art.id, art.title, art.content));
            }
        }

        let mut open_questions: Vec<Value> = Vec::new();
        let mut open_tasks: Vec<Value> = Vec::new();
        let mut decisions: Vec<Value> = Vec::new();
        let mut actions: Vec<Value> = Vec::new();
        let mut metrics: Vec<Value> = Vec::new();

        for (doc_id, doc_title, raw) in &docs {
            let Some(parsed) = parse_sdoc_lenient(raw) else {
                continue;
            };
            let answered: HashSet<&str> = parsed
                .blocks
                .iter()
                .filter(|b| b.block_type == "answer")
                .filter_map(|b| b.attr("ref"))
                .collect();

            for b in &parsed.blocks {
                match b.block_type.as_str() {
                    "question" => {
                        let qid = b.attr("id");
                        let closed = b.attr("status").is_some_and(|s| {
                            s.eq_ignore_ascii_case("answered") || s.eq_ignore_ascii_case("closed")
                        });
                        if closed || qid.is_some_and(|id| answered.contains(id)) {
                            continue;
                        }
                        let opts: Vec<&str> = b
                            .attr("options")
                            .map(|o| {
                                o.split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .collect()
                            })
                            .unwrap_or_default();
                        open_questions.push(json!({
                            "doc_id": doc_id,
                            "doc_title": doc_title,
                            "id": qid,
                            "title": b.attr("title").unwrap_or("Question"),
                            "body": b.body_text(),
                            "options": opts,
                        }));
                    }
                    "tasks" => {
                        for line in &b.lines {
                            let t = line.trim();
                            let state = if t.starts_with("[ ]") {
                                Some("todo")
                            } else if t.starts_with("[~]") {
                                Some("doing")
                            } else if t.starts_with("[-]") {
                                Some("blocked")
                            } else {
                                None
                            };
                            if let Some(st) = state {
                                let text = t[3..].split('|').next().unwrap_or("").trim();
                                open_tasks.push(json!({
                                    "doc_id": doc_id,
                                    "doc_title": doc_title,
                                    "state": st,
                                    "text": text,
                                }));
                            }
                        }
                    }
                    "decision" => {
                        decisions.push(json!({
                            "doc_id": doc_id,
                            "doc_title": doc_title,
                            "title": b.attr("title").unwrap_or("Decision"),
                            "body": b.body_text(),
                        }));
                    }
                    "action" => {
                        actions.push(json!({
                            "doc_id": doc_id,
                            "doc_title": doc_title,
                            "id": b.attr("id"),
                            "title": b.field("title").unwrap_or("Action"),
                            "target": b.attr("target").unwrap_or("local"),
                            "risk": b.attr("risk").unwrap_or("med"),
                            "cmd": b.field("cmd"),
                        }));
                    }
                    "metric" => {
                        for line in &b.lines {
                            let p: Vec<&str> = line.split('|').map(str::trim).collect();
                            if p.len() >= 2
                                && metric_filter
                                    .as_ref()
                                    .is_none_or(|f| p[0].to_ascii_lowercase().contains(f))
                            {
                                metrics.push(json!({
                                    "doc_id": doc_id,
                                    "doc_title": doc_title,
                                    "key": p[0],
                                    "value": p[1],
                                    "delta": p.get(2).copied().unwrap_or(""),
                                }));
                            }
                        }
                    }
                    "facts" => {
                        for line in &b.lines {
                            if let Some((k, v)) = line.split_once(':') {
                                if metric_filter
                                    .as_ref()
                                    .is_none_or(|f| k.trim().to_ascii_lowercase().contains(f))
                                {
                                    metrics.push(json!({
                                        "doc_id": doc_id,
                                        "doc_title": doc_title,
                                        "key": k.trim(),
                                        "value": v.trim(),
                                    }));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        json!({
            "ok": true,
            "counts": {
                "docs": docs.len(),
                "open_questions": open_questions.len(),
                "open_tasks": open_tasks.len(),
                "decisions": decisions.len(),
                "actions": actions.len(),
            },
            "open_questions": open_questions,
            "open_tasks": open_tasks,
            "decisions": decisions,
            "actions": actions,
            "metrics": metrics,
        })
    })
    .await
    .unwrap_or_else(|_| json!({"ok": false}));

    Json(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
@doc
title: Onyx Fleet Night Ops
author: Modesty
tag=fleet
tag=nightops
@end

@summary
One *warning* on `disk_root_pct` and _clean_ reconciliation. See [guide](https://onyxisystems.com/docs(v2)).
@end

@facts
disk_root_pct: 71%
math: 2 * 3 * 4
@end

@status level=ok
All clear. [bad](javascript:alert(1))
@end";

    #[test]
    fn parses_meta_and_inline_safely() {
        let doc = parse_sdoc_lenient(SAMPLE).expect("valid sdoc");
        assert_eq!(doc.blocks.len(), 4);
        let meta = extract_sdoc_meta(SAMPLE, None);
        assert_eq!(meta.title, "Onyx Fleet Night Ops");
        assert_eq!(meta.author.as_deref(), Some("Modesty"));
        assert_eq!(meta.tags, vec!["fleet", "nightops"]);
        assert_eq!(meta.status_level.as_deref(), Some("ok"));

        let html = render_sdoc_fragment(&doc);
        assert!(html.contains("<strong>warning</strong>"));
        assert!(html.contains("<em>clean</em>"));
        assert!(html.contains("<code>disk_root_pct</code>"));
        assert!(html.contains("2 * 3 * 4"));
        assert!(html.contains("href=\"https://onyxisystems.com/docs(v2)\""));
        assert!(!html.contains("javascript:"));
    }

    #[test]
    fn extract_raw_span_stops_at_prose() {
        let text = "Intro\n@doc\ntitle: A\n@end\n\n@summary\nHi\n@end\n\nTrailing prose.";
        let lines: Vec<&str> = text.split('\n').collect();
        let (doc, end) = extract_raw_sdoc_span(&lines, 1).expect("span");
        assert!(doc.starts_with("@doc"));
        assert!(doc.ends_with("@end"));
        assert!(!doc.contains("Trailing"));
        assert_eq!(lines[end], "@end");
    }

    #[test]
    fn discovers_sdocs_in_tempdir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("ops.sdoc"), SAMPLE).unwrap();
        std::fs::write(tmp.path().join("invalid.sdoc"), "not an sdoc").unwrap();
        std::fs::write(tmp.path().join("notes.md"), "# md").unwrap();
        let found = discover_disk_sdocs_in(&[tmp.path().to_path_buf()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].meta.title, "Onyx Fleet Night Ops");
        assert_eq!(found[0].filename, "ops.sdoc");
    }
}
