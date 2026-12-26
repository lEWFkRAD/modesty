//! In-terminal artifact discovery, extraction, and rendering for `modesty-tui`.

pub(crate) mod drawer;
pub(crate) mod inline;
pub(crate) mod render_diagram;
pub(crate) mod render_html;
pub(crate) mod render_pixel;
pub(crate) mod term_gfx;

use crate::{sanitize_single_line, sanitize_terminal_text, AppState, Role};
use modesty_core::{ChatMessage, SessionSummary};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// Maximum bytes read from disk for text-based artifacts (2 MiB).
pub(crate) const MAX_TEXT_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum bytes allowed for image artifacts (25 MiB).
pub(crate) const MAX_IMAGE_ARTIFACT_BYTES: u64 = 25 * 1024 * 1024;
/// Maximum number of decoded pixel images kept in the modal LRU cache.
pub(crate) const MAX_PIXEL_CACHE_ITEMS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtifactKind {
    Html,
    Svg,
    Mermaid,
    Chart,
    Math,
    Diagram,
    Sdoc,
    Markdown,
    Image,
    File,
    Code,
}

impl ArtifactKind {
    pub(crate) fn badge(self) -> &'static str {
        match self {
            Self::Html => "HTML",
            Self::Svg => "SVG",
            Self::Mermaid => "MMD",
            Self::Chart => "CHART",
            Self::Math => "MATH",
            Self::Diagram => "DIAG",
            Self::Sdoc => "SDOC",
            Self::Markdown => "MD",
            Self::Image => "IMG",
            Self::File => "FILE",
            Self::Code => "CODE",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Svg => "svg",
            Self::Mermaid => "mermaid",
            Self::Chart => "chart",
            Self::Math => "math",
            Self::Diagram => "diagram",
            Self::Sdoc => "sdoc",
            Self::Markdown => "markdown",
            Self::Image => "image",
            Self::File => "file",
            Self::Code => "code",
        }
    }

    pub(crate) fn supports_pixel(self) -> bool {
        matches!(
            self,
            Self::Html | Self::Svg | Self::Mermaid | Self::Chart | Self::Math | Self::Image
        )
    }

    pub(crate) fn is_visual(self) -> bool {
        matches!(
            self,
            Self::Html
                | Self::Svg
                | Self::Mermaid
                | Self::Chart
                | Self::Math
                | Self::Diagram
                | Self::Image
        )
    }

    pub(crate) fn is_doc(self) -> bool {
        matches!(self, Self::Sdoc | Self::Markdown)
    }

    pub(crate) fn default_view_mode(self) -> ArtifactViewMode {
        match self {
            Self::Html | Self::Svg | Self::Chart | Self::Image => ArtifactViewMode::Pixel,
            Self::Mermaid | Self::Math | Self::Diagram | Self::Sdoc | Self::Markdown => {
                ArtifactViewMode::Reader
            }
            Self::File | Self::Code => ArtifactViewMode::Source,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtifactViewMode {
    /// True-color half-block pixel canvas (HTML via headless browser, SVG/Mermaid via rsvg, Images directly).
    Pixel,
    /// Instant pure-Rust rendered view (HTML reader, Unicode Mermaid/ASCII diagrams, rich sdoc/Markdown).
    Reader,
    /// Raw source with line numbers and syntax coloring.
    Source,
}

impl ArtifactViewMode {
    pub(crate) fn next_for(self, kind: ArtifactKind) -> Self {
        match kind {
            ArtifactKind::Image => match self {
                Self::Pixel => Self::Reader,
                Self::Reader | Self::Source => Self::Pixel,
            },
            ArtifactKind::Html
            | ArtifactKind::Svg
            | ArtifactKind::Mermaid
            | ArtifactKind::Chart
            | ArtifactKind::Math => match self {
                Self::Pixel => Self::Reader,
                Self::Reader => Self::Source,
                Self::Source => Self::Pixel,
            },
            ArtifactKind::Diagram | ArtifactKind::Sdoc | ArtifactKind::Markdown => match self {
                Self::Reader => Self::Source,
                Self::Source | Self::Pixel => Self::Reader,
            },
            ArtifactKind::File | ArtifactKind::Code => Self::Source,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtifactFilter {
    All,
    Visual,
    Docs,
    FilesAndCode,
}

impl ArtifactFilter {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Visual => "Visual",
            Self::Docs => "Docs",
            Self::FilesAndCode => "Files/Code",
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::All => Self::Visual,
            Self::Visual => Self::Docs,
            Self::Docs => Self::FilesAndCode,
            Self::FilesAndCode => Self::All,
        }
    }

    pub(crate) fn matches(self, kind: ArtifactKind) -> bool {
        match self {
            Self::All => true,
            Self::Visual => kind.is_visual(),
            Self::Docs => kind.is_doc(),
            Self::FilesAndCode => matches!(kind, ArtifactKind::File | ArtifactKind::Code),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ArtifactItem {
    pub(crate) id: String,
    pub(crate) kind: ArtifactKind,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) content: String,
    pub(crate) file_path: Option<PathBuf>,
    pub(crate) language: Option<String>,
    pub(crate) session_title: Option<String>,
}

/// Decoded RGBA pixel buffer ready for fast zoom/pan half-block rendering.
#[derive(Debug, Clone)]
pub(crate) struct DecodedImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) backend_label: String,
}

#[derive(Debug, Clone)]
pub(crate) enum PixelStatus {
    Loading,
    Ready(DecodedImage),
    Failed(String),
}

#[derive(Debug)]
pub(crate) struct ArtifactRenderEvent {
    pub(crate) artifact_id: String,
    pub(crate) result: Result<DecodedImage, String>,
}

#[derive(Debug, Clone)]
pub(crate) struct AttachedFileRef {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    pub(crate) name: String,
    pub(crate) size: u64,
}

/// Modal state for the in-terminal Artifact Viewer (`Ctrl+O` / `/artifacts` / `/view`).
pub(crate) struct ArtifactModalState {
    pub(crate) all_items: Vec<ArtifactItem>,
    pub(crate) filter: ArtifactFilter,
    pub(crate) scope_all: bool,
    pub(crate) selected: usize,
    pub(crate) view_mode: ArtifactViewMode,
    pub(crate) fullscreen: bool,
    pub(crate) page: usize,
    pub(crate) scroll_y: usize,
    pub(crate) scroll_x: usize,
    /// Zoom percentage in Pixel mode (0 means Fit to viewport).
    pub(crate) zoom_pct: u16,
    /// Cached pixel renders keyed by `artifact.id`.
    pub(crate) pixel_cache: HashMap<String, PixelStatus>,
    pub(crate) pixel_lru: VecDeque<String>,
}

impl ArtifactModalState {
    pub(crate) fn new(items: Vec<ArtifactItem>, scope_all: bool, fullscreen: bool) -> Self {
        let initial_mode = items
            .first()
            .map(|a| a.kind.default_view_mode())
            .unwrap_or(ArtifactViewMode::Reader);
        Self {
            all_items: items,
            filter: ArtifactFilter::All,
            scope_all,
            selected: 0,
            view_mode: initial_mode,
            fullscreen,
            page: 0,
            scroll_y: 0,
            scroll_x: 0,
            zoom_pct: 0,
            pixel_cache: HashMap::new(),
            pixel_lru: VecDeque::new(),
        }
    }

    pub(crate) fn filtered_indices(&self) -> Vec<usize> {
        self.all_items
            .iter()
            .enumerate()
            .filter(|(_, item)| self.filter.matches(item.kind))
            .map(|(idx, _)| idx)
            .collect()
    }

    pub(crate) fn current_item(&self) -> Option<&ArtifactItem> {
        let indices = self.filtered_indices();
        indices
            .get(self.selected)
            .and_then(|&idx| self.all_items.get(idx))
    }

    pub(crate) fn clamp_selection(&mut self) {
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub(crate) fn select_index(&mut self, next: usize) {
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let clamped = next.min(len - 1);
        if clamped != self.selected {
            self.selected = clamped;
            self.page = 0;
            self.scroll_y = 0;
            self.scroll_x = 0;
            self.zoom_pct = 0;
            if let Some(item) = self.current_item() {
                self.view_mode = item.kind.default_view_mode();
            }
        }
    }

    pub(crate) fn insert_pixel_status(&mut self, artifact_id: String, status: PixelStatus) {
        self.pixel_lru.retain(|id| id != &artifact_id);
        self.pixel_lru.push_back(artifact_id.clone());
        self.pixel_cache.insert(artifact_id, status);
        while self.pixel_lru.len() > MAX_PIXEL_CACHE_ITEMS {
            if let Some(evicted) = self.pixel_lru.pop_front() {
                self.pixel_cache.remove(&evicted);
            }
        }
    }

    pub(crate) fn zoom_in(&mut self) {
        self.zoom_pct = match self.zoom_pct {
            0 => 100,
            1..=99 => 100,
            100..=149 => 150,
            150..=199 => 200,
            200..=299 => 300,
            _ => 400,
        };
    }

    pub(crate) fn zoom_out(&mut self) {
        self.zoom_pct = match self.zoom_pct {
            0 => 0,
            1..=100 => 0,
            101..=150 => 100,
            151..=200 => 150,
            201..=300 => 200,
            _ => 300,
        };
        if self.zoom_pct == 0 {
            self.scroll_x = 0;
            self.page = 0;
            self.scroll_y = 0;
        }
    }
}

/// Stable 24-char hex ID matching gateway/iOS artifact identity.
pub(crate) fn artifact_stable_id(kind: ArtifactKind, content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.label().as_bytes());
    hasher.update(b"|");
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(24);
    for b in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// ASCII case-insensitive substring search returning a byte index in `haystack`.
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
                return Some(sanitize_single_line(trimmed));
            }
        }
        search_from = after_open;
    }
}

pub(crate) fn classify_path_kind(path: &Path) -> ArtifactKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => ArtifactKind::Html,
        "svg" => ArtifactKind::Svg,
        "mmd" | "mermaid" => ArtifactKind::Mermaid,
        "dot" | "gv" | "puml" | "plantuml" | "d2" => ArtifactKind::Diagram,
        "sdoc" | "structdoc" => ArtifactKind::Sdoc,
        "md" | "markdown" => ArtifactKind::Markdown,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff" => {
            ArtifactKind::Image
        }
        _ => ArtifactKind::File,
    }
}

pub(crate) fn is_sdoc_header(trimmed: &str) -> bool {
    trimmed == "@doc"
        || trimmed
            .strip_prefix("@doc")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn extract_sdoc_span(lines: &[&str], start: usize) -> Option<(String, usize)> {
    if start >= lines.len() || !is_sdoc_header(lines[start].trim()) {
        return None;
    }
    let mut i = start;
    let mut in_block = false;
    let mut last_end = None;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if in_block {
            if trimmed == "@end" {
                in_block = false;
                last_end = Some(i);
            }
            i += 1;
            continue;
        }
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if trimmed.starts_with('@') && trimmed != "@end" {
            in_block = true;
            i += 1;
            continue;
        }
        break;
    }
    let end_idx = last_end?;
    Some((lines[start..=end_idx].join("\n"), end_idx))
}

fn extract_sdoc_title(sdoc: &str) -> String {
    for line in sdoc.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("@doc") {
            if let Some(pos) = rest.find("title=") {
                let after = &rest[pos + 6..];
                if let Some(stripped) = after.strip_prefix('"') {
                    if let Some(end) = stripped.find('"') {
                        let title = stripped[..end].trim();
                        if !title.is_empty() {
                            return sanitize_single_line(title);
                        }
                    }
                } else {
                    let word = after.split_whitespace().next().unwrap_or("").trim();
                    if !word.is_empty() {
                        return sanitize_single_line(word);
                    }
                }
            }
        }
        if let Some(val) = t.strip_prefix("title:") {
            let title = val.trim();
            if !title.is_empty() {
                return sanitize_single_line(title);
            }
        }
    }
    "Structured Document".to_string()
}

fn infer_mermaid_title(code: &str) -> String {
    for line in code.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("%%") {
            continue;
        }
        let low = t.to_ascii_lowercase();
        if low.starts_with("sequencediagram") {
            return "Sequence Diagram".to_string();
        }
        if low.starts_with("flowchart") || low.starts_with("graph ") {
            return "Flowchart Diagram".to_string();
        }
        if low.starts_with("statediagram") {
            return "State Diagram".to_string();
        }
        if low.starts_with("classdiagram") {
            return "Class Diagram".to_string();
        }
        if low.starts_with("erdiagram") {
            return "ER Diagram".to_string();
        }
        if low.starts_with("pie") {
            return "Pie Chart".to_string();
        }
        if low.starts_with("gantt") {
            return "Gantt Chart".to_string();
        }
        if low.starts_with("mindmap") {
            return "Mindmap Diagram".to_string();
        }
        break;
    }
    "Mermaid Diagram".to_string()
}

/// Extract artifact items from a single assistant text body.
pub(crate) fn extract_artifacts_from_text(
    text: &str,
    session_title: Option<&str>,
    out: &mut Vec<ArtifactItem>,
    seen: &mut HashSet<String>,
) {
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut i = 0usize;

    let mut push_item = |kind: ArtifactKind,
                         title: String,
                         subtitle: String,
                         content: String,
                         language: Option<String>| {
        let id = artifact_stable_id(kind, &content);
        if seen.insert(id.clone()) {
            out.push(ArtifactItem {
                id,
                kind,
                title: sanitize_single_line(&title),
                subtitle: sanitize_single_line(&subtitle),
                content,
                file_path: None,
                language,
                session_title: session_title.map(sanitize_single_line),
            });
        }
    };

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();

        // 1. Raw @doc ... @end structured document
        if is_sdoc_header(trimmed) {
            if let Some((raw_sdoc, end_idx)) = extract_sdoc_span(&lines, i) {
                let title = extract_sdoc_title(&raw_sdoc);
                let line_count = raw_sdoc.lines().count();
                push_item(
                    ArtifactKind::Sdoc,
                    title,
                    format!("{line_count} lines · sdoc"),
                    raw_sdoc,
                    Some("sdoc".to_string()),
                );
                i = end_idx + 1;
                continue;
            }
        }

        // 2. Raw HTML document
        if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
            let mut html_lines = vec![line];
            let mut closed = lower.contains("</html>");
            while !closed && i + 1 < lines.len() {
                i += 1;
                html_lines.push(lines[i]);
                if lines[i].to_ascii_lowercase().contains("</html>") {
                    closed = true;
                }
            }
            let code = html_lines.join("\n");
            let title = extract_title_tag(&code).unwrap_or_else(|| "HTML Page".to_string());
            push_item(
                ArtifactKind::Html,
                title,
                format!("{} lines · HTML", html_lines.len()),
                code,
                Some("html".to_string()),
            );
            i += 1;
            continue;
        }

        // 3. Raw inline SVG
        if lower.starts_with("<svg") {
            let mut svg_lines = vec![line];
            let mut closed = lower.contains("</svg>");
            while !closed && i + 1 < lines.len() {
                i += 1;
                svg_lines.push(lines[i]);
                if lines[i].to_ascii_lowercase().contains("</svg>") {
                    closed = true;
                }
            }
            let code = svg_lines.join("\n");
            let title = extract_title_tag(&code).unwrap_or_else(|| "SVG Graphic".to_string());
            push_item(
                ArtifactKind::Svg,
                title,
                format!("{} lines · SVG", svg_lines.len()),
                code,
                Some("svg".to_string()),
            );
            i += 1;
            continue;
        }

        // 4. Fenced code / artifact blocks
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            let lower_lang = lang.to_ascii_lowercase();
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
            let lower_code = code.to_ascii_lowercase();
            let line_count = block.len();

            if lower_lang == "html"
                || lower_lang == "htm"
                || (lower_lang.is_empty()
                    && (lower_code.contains("<html") || lower_code.contains("<!doctype html")))
            {
                let title = extract_title_tag(&code).unwrap_or_else(|| "HTML Artifact".to_string());
                push_item(
                    ArtifactKind::Html,
                    title,
                    format!("{line_count} lines · HTML"),
                    code,
                    Some("html".to_string()),
                );
            } else if lower_lang == "svg" || (lower_lang.is_empty() && lower_code.contains("<svg"))
            {
                let title = extract_title_tag(&code).unwrap_or_else(|| "SVG Graphic".to_string());
                push_item(
                    ArtifactKind::Svg,
                    title,
                    format!("{line_count} lines · SVG"),
                    code,
                    Some("svg".to_string()),
                );
            } else if lower_lang == "mermaid" || lower_lang == "mmd" {
                let title = infer_mermaid_title(&code);
                push_item(
                    ArtifactKind::Mermaid,
                    title,
                    format!("{line_count} lines · Mermaid"),
                    code,
                    Some("mermaid".to_string()),
                );
            } else if matches!(lower_lang.as_str(), "chart" | "bar" | "line" | "spark") {
                push_item(
                    ArtifactKind::Chart,
                    "Data Chart".to_string(),
                    format!("{line_count} lines · {lower_lang}"),
                    code,
                    Some(lower_lang),
                );
            } else if matches!(lower_lang.as_str(), "math" | "latex" | "tex") {
                push_item(
                    ArtifactKind::Math,
                    "Math Formula".to_string(),
                    format!("{line_count} lines · LaTeX"),
                    code,
                    Some("latex".to_string()),
                );
            } else if matches!(
                lower_lang.as_str(),
                "diagram" | "ascii" | "art" | "box" | "dot" | "graphviz" | "plantuml" | "d2"
            ) {
                let title = format!("{} Diagram", lower_lang.to_ascii_uppercase());
                push_item(
                    ArtifactKind::Diagram,
                    title,
                    format!("{line_count} lines · {lower_lang}"),
                    code,
                    Some(lower_lang),
                );
            } else if lower_lang == "sdoc"
                || lower_lang == "structdoc"
                || (lower_lang.is_empty() && code.trim_start().starts_with("@doc"))
            {
                let title = extract_sdoc_title(&code);
                push_item(
                    ArtifactKind::Sdoc,
                    title,
                    format!("{line_count} lines · sdoc"),
                    code,
                    Some("sdoc".to_string()),
                );
            } else if matches!(lower_lang.as_str(), "md" | "markdown") && line_count >= 3 {
                let title = block
                    .iter()
                    .find_map(|l| {
                        let t = l.trim();
                        t.strip_prefix("# ")
                            .or_else(|| t.strip_prefix("## "))
                            .map(|h| h.trim().to_string())
                    })
                    .unwrap_or_else(|| "Markdown Document".to_string());
                push_item(
                    ArtifactKind::Markdown,
                    title,
                    format!("{line_count} lines · Markdown"),
                    code,
                    Some("markdown".to_string()),
                );
            } else if line_count >= 4 {
                let first_line = block
                    .iter()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| l.trim())
                    .unwrap_or("Code snippet");
                let title: String = first_line.chars().take(48).collect();
                let lang_label = if lower_lang.is_empty() {
                    "code".to_string()
                } else {
                    lower_lang.clone()
                };
                push_item(
                    ArtifactKind::Code,
                    title,
                    format!("{lang_label} · {line_count} lines"),
                    code,
                    if lower_lang.is_empty() {
                        None
                    } else {
                        Some(lower_lang)
                    },
                );
            }
        }
        i += 1;
    }
}

/// Load a file from disk as an `ArtifactItem` (used by `/view <path>`, `file_attach`, and `write_file`).
pub(crate) fn load_artifact_from_path(
    path: &Path,
    label_override: Option<&str>,
    session_title: Option<&str>,
) -> Result<ArtifactItem, String> {
    let expanded = expand_tilde_path(path);
    let meta = std::fs::metadata(&expanded)
        .map_err(|e| format!("cannot open {}: {e}", expanded.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", expanded.display()));
    }
    let kind = classify_path_kind(&expanded);
    let file_name = expanded
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let size = meta.len();

    let (content, subtitle, title) = if expanded
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("pdf"))
    {
        (
            drawer::pdf(&expanded)
                .unwrap_or_else(|| "PDF preview unavailable · open externally".into()),
            format!("PDF · {} · first 64 pages", fmt_bytes(size)),
            file_name.clone(),
        )
    } else if kind == ArtifactKind::Image {
        if size > MAX_IMAGE_ARTIFACT_BYTES {
            return Err(format!(
                "image {} exceeds {} MiB limit",
                file_name,
                MAX_IMAGE_ARTIFACT_BYTES / (1024 * 1024)
            ));
        }
        let ext = expanded
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("img")
            .to_ascii_uppercase();
        (
            String::new(),
            format!("{} · {ext}", fmt_bytes(size)),
            label_override
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or(file_name.clone()),
        )
    } else {
        if size > MAX_TEXT_ARTIFACT_BYTES {
            return Err(format!(
                "file {} exceeds {} MiB viewer limit",
                file_name,
                MAX_TEXT_ARTIFACT_BYTES / (1024 * 1024)
            ));
        }
        let raw_bytes = std::fs::read(&expanded)
            .map_err(|e| format!("failed to read {}: {e}", expanded.display()))?;
        let text = sanitize_terminal_text(&String::from_utf8_lossy(&raw_bytes));
        let line_count = text.lines().count();
        let inferred_title = match kind {
            ArtifactKind::Html | ArtifactKind::Svg => extract_title_tag(&text),
            ArtifactKind::Sdoc => Some(extract_sdoc_title(&text)),
            _ => None,
        };
        let title = label_override
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .or(inferred_title)
            .unwrap_or(file_name.clone());
        let subtitle = format!(
            "{line_count} lines · {} · {}",
            fmt_bytes(size),
            kind.badge()
        );
        (text, subtitle, title)
    };

    let lang = expanded
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let key = format!("file:{}", expanded.display());
    let id = artifact_stable_id(kind, &key);
    Ok(ArtifactItem {
        id,
        kind,
        title: sanitize_single_line(&title),
        subtitle: sanitize_single_line(&subtitle),
        content,
        file_path: Some(expanded),
        language: lang,
        session_title: session_title.map(sanitize_single_line),
    })
}

pub(crate) fn expand_tilde_path(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if s == "~" {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home);
            }
        } else if let Some(rest) = s.strip_prefix("~/") {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home).join(rest);
            }
        }
    }
    path.to_path_buf()
}

fn fmt_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
    }
}

/// Extract artifacts from the live in-memory TUI conversation state (newest first).
pub(crate) fn extract_artifacts_from_state(state: &AppState) -> Vec<ArtifactItem> {
    let mut found: Vec<ArtifactItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for msg in &state.messages {
        // 1. Explicitly attached files via StreamEvent::FileAttached
        for att in &msg.attached_files {
            if let Ok(item) = load_artifact_from_path(&att.path, Some(&att.label), None) {
                if seen.insert(item.id.clone()) {
                    found.push(item);
                }
            } else {
                let kind = classify_path_kind(&att.path);
                let id = artifact_stable_id(kind, &att.path.display().to_string());
                if seen.insert(id.clone()) {
                    found.push(ArtifactItem {
                        id,
                        kind,
                        title: sanitize_single_line(&att.label),
                        subtitle: format!("{} · {}", att.name, fmt_bytes(att.size)),
                        content: format!("File not readable on disk: {}", att.path.display()),
                        file_path: Some(att.path.clone()),
                        language: None,
                        session_title: None,
                    });
                }
            }
        }

        // 2. Files created/written by file-writing tools
        for eff in &msg.effects {
            if !eff.ok {
                continue;
            }
            if matches!(
                eff.tool.as_str(),
                "write_file" | "create_file" | "write" | "file_attach" | "save_artifact"
            ) {
                if let Some(detail) = eff.detail.as_deref() {
                    let candidate = extract_path_from_effect_detail(detail);
                    if let Some(p) = candidate {
                        if let Ok(item) = load_artifact_from_path(&p, None, None) {
                            if seen.insert(item.id.clone()) {
                                found.push(item);
                            }
                        }
                    }
                }
            }
        }

        // 3. Inline assistant content blocks (HTML, SVG, Mermaid, Diagram, sdoc, Markdown, Code)
        if msg.role == Some(Role::Assistant) && !msg.text.is_empty() {
            extract_artifacts_from_text(&msg.text, None, &mut found, &mut seen);
        }
    }

    for p in drawer::discover(state) {
        if let Ok(item) = load_artifact_from_path(&p, None, None) {
            if seen.insert(item.id.clone()) {
                found.push(item)
            }
        }
    }
    found.reverse();
    found
}

pub(crate) fn extract_path_from_effect_detail(detail: &str) -> Option<PathBuf> {
    path_from_effect_detail(detail, Path::is_file)
}

/// The same with the caller's own check for an existing file.
pub(crate) fn path_from_effect_detail(
    detail: &str,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return None;
    }
    let first_token = trimmed
        .split_whitespace()
        .next()
        .unwrap_or(trimmed)
        .trim_matches(|c| c == '"' || c == '\'' || c == ',' || c == ';');
    let p = expand_tilde_path(Path::new(first_token));
    if is_file(&p) {
        return Some(p);
    }
    let full = expand_tilde_path(Path::new(trimmed.trim_matches(|c| c == '"' || c == '\'')));
    is_file(&full).then_some(full)
}

/// Returns true if an HTML snippet has layout/styling/graphics that benefit from
/// headless pixel rendering (rather than plain text-only semantic HTML).
pub(crate) fn html_prefers_pixel(html: &str) -> bool {
    let low = html.to_ascii_lowercase();
    low.contains("<style")
        || low.contains("style=")
        || low.contains("<svg")
        || low.contains("<canvas")
        || low.contains("<script")
        || low.contains("<!doctype")
        || low.contains("<html")
        || low.contains("<img")
}

/// Extract local image references (`![alt](path)`) from markdown text.
pub(crate) fn extract_inline_markdown_images(text: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("![") {
            if let Some(mid) = rest.find("](") {
                let alt = rest[..mid].trim().to_string();
                let after = &rest[mid + 2..];
                if let Some(end) = after.find(')') {
                    let raw_path = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
                    if !raw_path.is_empty()
                        && !raw_path.starts_with("http://")
                        && !raw_path.starts_with("https://")
                        && !raw_path.starts_with("data:")
                    {
                        let p = expand_tilde_path(Path::new(raw_path));
                        if p.is_file() && classify_path_kind(&p) == ArtifactKind::Image {
                            out.push((alt, p));
                        }
                    }
                }
            }
        }
    }
    out
}

/// Queue background pixel rasterization for all visual inline artifacts (HTML, SVG, Images)
/// in the conversation transcript that are not yet cached in `state.inline_pixels`.
pub(crate) fn queue_inline_artifact_renders(state: &mut AppState) {
    let Some(tx) = state.artifact_tx.clone() else {
        return;
    };
    let streaming = state.is_streaming();
    let msg_count = state.messages.len();
    let mut to_spawn: Vec<ArtifactItem> = Vec::new();
    let mut queued_ids: HashSet<String> = HashSet::new();

    for (idx, msg) in state.messages.iter().enumerate() {
        let is_streaming_last = streaming && idx + 1 == msg_count;

        // 1. Attached files
        for att in &msg.attached_files {
            if let Ok(item) = load_artifact_from_path(&att.path, Some(&att.label), None) {
                let needs_px = matches!(item.kind, ArtifactKind::Image | ArtifactKind::Svg)
                    || (item.kind == ArtifactKind::Html && html_prefers_pixel(&item.content));
                if needs_px
                    && !state.inline_pixels.contains_key(&item.id)
                    && queued_ids.insert(item.id.clone())
                {
                    to_spawn.push(item);
                }
            }
        }

        // 2. Files created by write_file / create_file effects
        for eff in &msg.effects {
            if !eff.ok || eff.running {
                continue;
            }
            if matches!(
                eff.tool.as_str(),
                "write_file" | "create_file" | "write" | "file_attach" | "save_artifact"
            ) {
                if let Some(detail) = eff.detail.as_deref() {
                    if let Some(p) = extract_path_from_effect_detail(detail) {
                        if let Ok(item) = load_artifact_from_path(&p, None, None) {
                            let needs_px =
                                matches!(item.kind, ArtifactKind::Image | ArtifactKind::Svg)
                                    || (item.kind == ArtifactKind::Html
                                        && html_prefers_pixel(&item.content));
                            if needs_px
                                && !state.inline_pixels.contains_key(&item.id)
                                && queued_ids.insert(item.id.clone())
                            {
                                to_spawn.push(item);
                            }
                        }
                    }
                }
            }
        }

        // 3. Inline HTML / SVG / Mermaid / Chart / Math / markdown images in completed assistant text
        if msg.role == Some(Role::Assistant) && !msg.text.is_empty() && !is_streaming_last {
            let native_gfx = state.gfx_protocol.is_native() && !state.no_color;
            let mut text_items = Vec::new();
            let mut seen = HashSet::new();
            extract_artifacts_from_text(&msg.text, None, &mut text_items, &mut seen);
            for item in text_items {
                let needs_px = item.kind == ArtifactKind::Svg
                    || (item.kind == ArtifactKind::Html && html_prefers_pixel(&item.content))
                    || (native_gfx
                        && matches!(
                            item.kind,
                            ArtifactKind::Mermaid | ArtifactKind::Chart | ArtifactKind::Math
                        ));
                if needs_px
                    && !state.inline_pixels.contains_key(&item.id)
                    && queued_ids.insert(item.id.clone())
                {
                    to_spawn.push(item);
                }
            }
            for (alt, img_path) in extract_inline_markdown_images(&msg.text) {
                let label = (!alt.is_empty()).then_some(alt.as_str());
                if let Ok(item) = load_artifact_from_path(&img_path, label, None) {
                    if !state.inline_pixels.contains_key(&item.id)
                        && queued_ids.insert(item.id.clone())
                    {
                        to_spawn.push(item);
                    }
                }
            }
        }
    }

    for item in to_spawn {
        let artifact_id = item.id.clone();
        state.insert_inline_pixel_status(artifact_id.clone(), PixelStatus::Loading);
        state.artifact_rendering = true;
        let tx_clone = tx.clone();
        tokio::spawn(async move {
            let result = render_pixel::rasterize_artifact(item).await;
            let _ = tx_clone.send(ArtifactRenderEvent {
                artifact_id,
                result,
            });
        });
    }
}

/// Extract `AttachedFileRef`s from persisted `ChatMessage.tool_calls` (`file_attach`, `write_file`).
pub(crate) fn extract_attached_files_from_tool_calls(
    tool_calls: Option<&Value>,
) -> Vec<AttachedFileRef> {
    let mut out = Vec::new();
    let Some(calls) = tool_calls.and_then(Value::as_array) else {
        return out;
    };
    for call in calls {
        let fn_obj = call.get("function").unwrap_or(call);
        let name = fn_obj
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| call.get("name").and_then(Value::as_str));
        if !matches!(
            name,
            Some("file_attach" | "write_file" | "create_file" | "write")
        ) {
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
        let Some(path_str) = args
            .as_ref()
            .and_then(|a| a.get("path").or_else(|| a.get("file_path")))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let path = expand_tilde_path(Path::new(path_str));
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path_str)
            .to_string();
        let label = args
            .as_ref()
            .and_then(|a| a.get("label"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&fname)
            .to_string();
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        out.push(AttachedFileRef {
            path,
            label: sanitize_single_line(&label),
            name: sanitize_single_line(&fname),
            size,
        });
    }
    out
}

/// Extract artifacts from stored session messages (used when `scope_all` is toggled).
pub(crate) fn extract_artifacts_from_sessions(
    sessions: &[(SessionSummary, Vec<ChatMessage>)],
) -> Vec<ArtifactItem> {
    let mut all: Vec<ArtifactItem> = Vec::new();
    let mut global_seen: HashSet<String> = HashSet::new();

    for (session, messages) in sessions {
        let mut session_items: Vec<ArtifactItem> = Vec::new();
        let mut session_seen: HashSet<String> = HashSet::new();
        let stitle = if session.title.trim().is_empty() {
            "Untitled session"
        } else {
            session.title.trim()
        };

        for msg in messages {
            // Tool calls: file_attach and write_file
            if let Some(calls) = msg.tool_calls.as_ref().and_then(Value::as_array) {
                for call in calls {
                    let fn_obj = call.get("function").unwrap_or(call);
                    let name = fn_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| call.get("name").and_then(Value::as_str));
                    if !matches!(
                        name,
                        Some("file_attach" | "write_file" | "create_file" | "write")
                    ) {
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
                    let Some(path_str) = args
                        .as_ref()
                        .and_then(|a| a.get("path").or_else(|| a.get("file_path")))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    else {
                        continue;
                    };
                    let label = args
                        .as_ref()
                        .and_then(|a| a.get("label"))
                        .and_then(Value::as_str);
                    if let Ok(item) =
                        load_artifact_from_path(Path::new(path_str), label, Some(stitle))
                    {
                        if session_seen.insert(item.id.clone()) {
                            session_items.push(item);
                        }
                    }
                }
            }

            if msg.role == "assistant" && !msg.content.is_empty() {
                let clean = sanitize_terminal_text(&msg.content);
                extract_artifacts_from_text(
                    &clean,
                    Some(stitle),
                    &mut session_items,
                    &mut session_seen,
                );
            }
        }

        session_items.reverse();
        for item in session_items {
            if global_seen.insert(item.id.clone()) {
                all.push(item);
            }
        }
    }

    all
}
