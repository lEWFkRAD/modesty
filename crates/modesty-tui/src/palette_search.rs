//! Fuzzy Command Palette (`Ctrl+P`), Live Theme Picker (`/theme`),
//! `@file` composer autocomplete, and in-transcript search (`Ctrl+R` / `/find`).

use crate::artifacts::extract_artifacts_from_state;
use crate::{sanitize_single_line, AppState, Palette, TuiTheme, SLASH_COMMANDS};
use modesty_core::{ModelInfo, SessionSummary};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::path::Path;

pub(crate) const ALL_TUI_THEMES: &[TuiTheme] = &[
    TuiTheme::Brand,
    TuiTheme::Instrument,
    TuiTheme::Synthwave,
    TuiTheme::Twilight,
    TuiTheme::Fireside,
    TuiTheme::Matcha,
    TuiTheme::Obsidian,
    TuiTheme::AfterDark,
];

/// Fast subsequence fuzzy scorer (higher is better; `None` if query is not a subsequence).
pub(crate) fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let c = candidate.to_ascii_lowercase();
    let q_chars: Vec<char> = q.chars().collect();
    let c_chars: Vec<char> = c.chars().collect();
    let mut qi = 0usize;
    let mut score = 0i32;
    let mut prev_match: Option<usize> = None;

    for (ci, &ch) in c_chars.iter().enumerate() {
        if qi < q_chars.len() && ch == q_chars[qi] {
            score += 10;
            if prev_match == Some(ci.saturating_sub(1)) {
                score += 12; // consecutive match bonus
            }
            if ci == 0 || matches!(c_chars[ci - 1], '/' | '_' | '-' | ' ' | '.' | ':') {
                score += 15; // word/path boundary bonus
            }
            prev_match = Some(ci);
            qi += 1;
        }
    }
    if qi == q_chars.len() {
        // Prefer shorter candidates on ties
        Some(score - (c_chars.len() as i32 / 4))
    } else {
        None
    }
}

/// Rank a palette entry for `query`, best first. `None` hides the entry.
///
/// What the user typed is most often the start of a name, so literal matches
/// outrank scattered-letter matches: a name that starts with the query, then
/// a name that contains it, then a description that contains it, and only
/// then a fuzzy match on the name or the description. Without the tiers,
/// `cop` ranked "/sentinels  Open Sentinel Pulse" above `/copy`.
pub(crate) fn palette_rank(query: &str, entry: &PaletteEntry) -> Option<i32> {
    let q = query.trim().trim_start_matches('/').to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let title = entry.title.to_lowercase();
    // Skip the lead-in every entry of a kind shares.
    let name = title.trim_start_matches('/').trim_start_matches("theme: ");
    let detail = entry.detail.to_lowercase();
    let shorter_first = -(name.chars().count().min(200) as i32);
    let word_start = |hay: &str| {
        hay.match_indices(q.as_str()).any(|(at, _)| {
            at == 0
                || hay[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_alphanumeric())
        })
    };
    if name.starts_with(&q) {
        return Some(50_000 + shorter_first);
    }
    if word_start(name) {
        return Some(40_000 + shorter_first);
    }
    if name.contains(&q) {
        return Some(30_000 + shorter_first);
    }
    // The kind itself: `theme` or `the` lists every theme.
    if title.contains(&q) || entry.category.to_lowercase().starts_with(&q) {
        return Some(25_000 + shorter_first);
    }
    if word_start(&detail) {
        return Some(20_000 + shorter_first);
    }
    if detail.contains(&q) {
        return Some(15_000 + shorter_first);
    }
    if let Some(score) = fuzzy_score(&q, name) {
        return Some(5_000 + score);
    }
    fuzzy_score(&q, &detail)
}

#[derive(Debug, Clone)]
pub(crate) enum PaletteAction {
    RunCommand(String),
    SwitchTheme(TuiTheme),
    SwitchModel(String),
    SwitchSession(String),
    OpenArtifact(usize),
    ToggleSplit,
    OpenSearch,
}

#[derive(Debug, Clone)]
pub(crate) struct PaletteEntry {
    pub(crate) category: &'static str,
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) action: PaletteAction,
}

#[derive(Debug, Clone)]
pub(crate) struct PaletteModalState {
    pub(crate) query: String,
    pub(crate) entries: Vec<PaletteEntry>,
    pub(crate) selected: usize,
    pub(crate) prev_theme: TuiTheme,
}

impl PaletteModalState {
    pub(crate) fn build(
        state: &AppState,
        models: Vec<ModelInfo>,
        sessions: Vec<SessionSummary>,
    ) -> Self {
        let mut entries: Vec<PaletteEntry> = Vec::new();

        // Quick actions
        entries.push(PaletteEntry {
            category: "VIEW",
            title: "Toggle Split Live Preview (Ctrl+\\)".to_string(),
            detail: "Pin HTML/SVG/diff preview side-by-side with chat".to_string(),
            action: PaletteAction::ToggleSplit,
        });
        entries.push(PaletteEntry {
            category: "FIND",
            title: "Search Transcript (Ctrl+R)".to_string(),
            detail: "Jump to matching text inside this conversation".to_string(),
            action: PaletteAction::OpenSearch,
        });

        // Slash commands
        for &(cmd, desc) in SLASH_COMMANDS {
            entries.push(PaletteEntry {
                category: "CMD",
                title: cmd.to_string(),
                detail: desc.to_string(),
                action: PaletteAction::RunCommand(cmd.to_string()),
            });
        }

        // Curated themes (with live preview while navigating!)
        for &theme in ALL_TUI_THEMES {
            entries.push(PaletteEntry {
                category: "THEME",
                title: format!("Theme: {}", theme.as_str()),
                detail: if theme == state.theme {
                    "active theme".to_string()
                } else {
                    "live preview on highlight".to_string()
                },
                action: PaletteAction::SwitchTheme(theme),
            });
        }

        // Models
        for m in models {
            let tag = if m.id == state.active_model {
                "active"
            } else if m.loaded {
                "loaded"
            } else {
                "available"
            };
            entries.push(PaletteEntry {
                category: "MODEL",
                title: m.id.clone(),
                detail: format!("model ({tag})"),
                action: PaletteAction::SwitchModel(m.id),
            });
        }

        // Session artifacts
        for (idx, art) in extract_artifacts_from_state(state).into_iter().enumerate() {
            entries.push(PaletteEntry {
                category: "ART",
                title: format!("[{}] {}", art.kind.badge(), art.title),
                detail: art.subtitle,
                action: PaletteAction::OpenArtifact(idx),
            });
        }

        // Recent sessions
        for s in sessions.into_iter().take(15) {
            let title = if s.title.trim().is_empty() {
                "Untitled session".to_string()
            } else {
                sanitize_single_line(s.title.trim())
            };
            entries.push(PaletteEntry {
                category: "SESS",
                title,
                detail: format!("{} msgs", s.message_count),
                action: PaletteAction::SwitchSession(s.id),
            });
        }

        Self {
            query: String::new(),
            entries,
            selected: 0,
            prev_theme: state.theme,
        }
    }

    pub(crate) fn filtered_indices(&self) -> Vec<usize> {
        if self.query.trim().is_empty() {
            return (0..self.entries.len()).collect();
        }
        let mut scored: Vec<(i32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| palette_rank(&self.query, e).map(|s| (s, i)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    pub(crate) fn selected_entry(&self) -> Option<&PaletteEntry> {
        let filtered = self.filtered_indices();
        filtered
            .get(self.selected)
            .and_then(|&idx| self.entries.get(idx))
    }
}

// ---------------------------------------------------------------------------
// In-Transcript Search (`Ctrl+R` / `/find`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct SearchState {
    pub(crate) active: bool,
    pub(crate) query: String,
    pub(crate) current_match: usize,
    pub(crate) match_rows: Vec<usize>,
}

impl SearchState {
    pub(crate) fn open(&mut self, initial: Option<&str>) {
        self.active = true;
        if let Some(q) = initial {
            self.query = q.to_string();
        }
        self.current_match = 0;
    }

    pub(crate) fn close(&mut self) {
        self.active = false;
        self.query.clear();
        self.match_rows.clear();
        self.current_match = 0;
    }
}

/// Highlight case-insensitive occurrences of `query` inside `line` and return whether it matched.
pub(crate) fn highlight_search_in_line(
    line: &Line<'static>,
    query: &str,
    pal: Palette,
    is_current_row: bool,
) -> (Line<'static>, bool) {
    let q = query.trim();
    if q.is_empty() {
        return (line.clone(), false);
    }
    let q_low = q.to_ascii_lowercase();
    let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    if !plain.to_ascii_lowercase().contains(&q_low) {
        return (line.clone(), false);
    }

    let hl_style = if is_current_row {
        Style::default()
            .fg(pal.accent_fg)
            .bg(pal.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(pal.accent_fg)
            .bg(pal.tir)
            .add_modifier(Modifier::BOLD)
    };

    let mut out_spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len() + 4);
    for sp in &line.spans {
        let text = sp.content.as_ref();
        let mut start = 0usize;
        while start < text.len() {
            if let Some(rel) = find_ci_ascii(&text[start..], &q_low) {
                if rel > 0 {
                    out_spans.push(Span::styled(text[start..start + rel].to_string(), sp.style));
                }
                let end = (start + rel + q_low.len()).min(text.len());
                out_spans.push(Span::styled(text[start + rel..end].to_string(), hl_style));
                start = end;
            } else {
                out_spans.push(Span::styled(text[start..].to_string(), sp.style));
                break;
            }
        }
    }
    (Line::from(out_spans), true)
}

fn find_ci_ascii(haystack: &str, needle_lower: &str) -> Option<usize> {
    crate::artifacts::find_ascii_ci(haystack, needle_lower.as_bytes(), 0)
}

// ---------------------------------------------------------------------------
// `@file` Composer Autocomplete
// ---------------------------------------------------------------------------

const MAX_WORKSPACE_FILES: usize = 2000;

/// Collect relative file paths in the current workspace (skipping VCS/build dirs).
pub(crate) fn collect_workspace_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            if out.len() >= MAX_WORKSPACE_FILES {
                break;
            }
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if matches!(
                name_s.as_ref(),
                ".git" | "target" | "node_modules" | ".venv" | "__pycache__" | ".cache" | "dist"
            ) {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if !name_s.starts_with('.') {
                    stack.push(path);
                }
            } else if ft.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().to_string());
                }
            }
        }
    }
    out.sort();
    out
}

/// Commands that complete `input`, or none once it is not a bare `/prefix`.
pub(crate) fn slash_matches(input: &str) -> Vec<(&'static str, &'static str)> {
    if !input.starts_with('/') || input.contains(char::is_whitespace) {
        return Vec::new();
    }
    let prefix = input.to_ascii_lowercase();
    SLASH_COMMANDS
        .iter()
        .copied()
        .filter(|(c, _)| c.starts_with(&prefix))
        .collect()
}

/// If the cursor is inside an `@<query>` token in `input`, returns `(token_start_byte, query)`.
pub(crate) fn active_at_mention(input: &str, cursor_byte: usize) -> Option<(usize, String)> {
    let safe_end = input.floor_char_boundary(cursor_byte.min(input.len()));
    let prefix = &input[..safe_end];
    let at_pos = prefix.rfind('@')?;
    // Require start of input or whitespace before `@` so emails (`foo@bar`) do not trigger.
    if at_pos > 0 {
        let prev = prefix[..at_pos].chars().next_back()?;
        if !prev.is_whitespace() {
            return None;
        }
    }
    let query = &prefix[at_pos + 1..];
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    Some((at_pos, query.to_string()))
}

/// Return top `limit` fuzzy-matched relative workspace file paths for `@query`.
pub(crate) fn match_at_files(files: &[String], query: &str, limit: usize) -> Vec<String> {
    if query.is_empty() {
        return files.iter().take(limit).cloned().collect();
    }
    let mut scored: Vec<(i32, &String)> = files
        .iter()
        .filter_map(|f| fuzzy_score(query, f).map(|s| (s, f)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, f)| f.clone())
        .collect()
}
