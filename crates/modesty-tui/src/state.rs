use crate::tracked::Tracked;
use crate::*;
#[path = "mission.rs"]
pub(crate) mod mission;
use modesty_core::{
    BackgroundTaskInfo, BackgroundTaskOutput, BasaltStatus, GithubInstallResult,
    GithubReleaseCheck, ModelInfo, ModestyConfig, ModestyRuntime, ScopeDefinition, SentinelCase,
    SessionSummary, SiteLogsResult, SitesSnapshot, StreamEvent, SubagentDetail, SubagentInfo,
    ThinkingLevel, TodoItem, UpdateProgressEvent,
};
use modesty_effects::{AuditVerifyReport, PendingApproval};
use ratatui::layout::Rect;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use unicode_segmentation::UnicodeSegmentation;

// ---------------------------------------------------------------------------
// State & Modals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    User,
    Assistant,
    System,
}

pub(crate) struct EffectEntry {
    pub(crate) tool: String,
    pub(crate) call_id: Option<String>,
    /// What was called: the command, path or query.
    pub(crate) detail: Option<String>,
    pub(crate) running: bool,
    pub(crate) status: String,
    pub(crate) ok: bool,
    pub(crate) output: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubagentChip {
    pub(crate) id: String,
    pub(crate) role: String,
    pub(crate) persona: String,
    pub(crate) prompt_preview: String,
    pub(crate) running: bool,
    pub(crate) status: String,
    pub(crate) step: usize,
    pub(crate) max_steps: usize,
    pub(crate) tool_calls: usize,
    pub(crate) activity: String,
    pub(crate) elapsed_ms: u64,
    pub(crate) tir_hops: usize,
    pub(crate) summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LatestCheckpoint {
    pub(crate) session_id: String,
    pub(crate) turn_id: String,
    pub(crate) tree_hash: String,
    pub(crate) label: String,
}

pub(crate) const MAX_MESSAGES: usize = 500;
pub(crate) const MAX_THINKING_BYTES: usize = 64 * 1024;
pub(crate) const MAX_EFFECTS_PER_MSG: usize = 64;
pub(crate) const MAX_TIR_PER_MSG: usize = 128;
pub(crate) const APPROVAL_ARM_DELAY: Duration = Duration::from_millis(350);

#[derive(Default)]
pub(crate) struct Message {
    pub(crate) role: Option<Role>,
    pub(crate) text: String,
    /// Cached `text.chars().count()` to avoid O(T^2) recounting per delta/frame.
    pub(crate) char_count: usize,
    pub(crate) thinking: Option<String>,
    pub(crate) tir: Vec<String>,
    pub(crate) subagents: Vec<SubagentChip>,
    pub(crate) effects: Vec<EffectEntry>,
    pub(crate) attached_files: Vec<crate::artifacts::AttachedFileRef>,
    pub(crate) footer: Option<String>,
    pub(crate) created_at: Option<Instant>,
    pub(crate) revealed_chars: usize,
    pub(crate) revealed_pos: f32,
    pub(crate) reveal_vel: f32,
    pub(crate) last_delta_at: Option<Instant>,
}

impl Message {
    pub(crate) fn append_text(&mut self, chunk: &str) {
        self.text.push_str(chunk);
        self.char_count += chunk.chars().count();
    }

    pub(crate) fn total_chars(&self) -> usize {
        if self.char_count == 0 && !self.text.is_empty() {
            self.text.chars().count()
        } else {
            self.char_count
        }
    }

    pub(crate) fn push_tir(&mut self, line: String) {
        self.tir.push(line);
        if self.tir.len() > MAX_TIR_PER_MSG {
            let excess = self.tir.len() - MAX_TIR_PER_MSG;
            self.tir.drain(0..excess);
        }
    }

    pub(crate) fn push_tir_batch_hop(
        &mut self,
        batch_id: &str,
        tool: &str,
        latency_ms: f64,
        ok: bool,
        execution_mode: Option<&str>,
        batch_wall_ms: Option<f64>,
    ) -> String {
        let prefix = format!("⚡ batch[{batch_id}] (");
        let mark = if ok { "✓" } else { "⚠" };
        let clean_tool = sanitize_single_line(tool);
        let mode_suffix = match execution_mode {
            Some("parallel") => "/par",
            Some("serialized") => "/ser",
            _ => "",
        };
        let entry = format!("{mark}{clean_tool}{mode_suffix} {latency_ms:.1}ms");
        if let Some(existing) = self.tir.iter_mut().rev().find(|l| l.starts_with(&prefix)) {
            if let Some(body) = existing.strip_prefix(&prefix) {
                let inner = body.trim_end_matches(')');
                let (count, items_part) = if let Some((head, rest)) = inner.split_once(": ") {
                    let prev_n = head
                        .split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<usize>().ok())
                        .unwrap_or(1);
                    let prev_items = rest.split(" | wall ").next().unwrap_or(rest);
                    (prev_n + 1, format!("{prev_items}, {entry}"))
                } else {
                    (2, format!("{inner}, {entry}"))
                };
                let wall_suffix = batch_wall_ms
                    .map(|w| format!(" | wall {w:.1}ms"))
                    .unwrap_or_default();
                let updated = format!("{prefix}{count} calls: {items_part}{wall_suffix})");
                *existing = updated.clone();
                return updated;
            }
        }
        let wall_suffix = batch_wall_ms
            .map(|w| format!(" | wall {w:.1}ms"))
            .unwrap_or_default();
        let line = format!("{prefix}1 call: {entry}{wall_suffix})");
        self.push_tir(line.clone());
        line
    }

    pub(crate) fn push_effect(&mut self, entry: EffectEntry) {
        self.effects.push(entry);
        if self.effects.len() > MAX_EFFECTS_PER_MSG {
            let excess = self.effects.len() - MAX_EFFECTS_PER_MSG;
            self.effects.drain(0..excess);
        }
    }

    pub(crate) fn append_thinking(&mut self, chunk: &str) {
        let t = self.thinking.get_or_insert_with(String::new);
        if t.len() < MAX_THINKING_BYTES {
            let remaining = MAX_THINKING_BYTES - t.len();
            if chunk.len() <= remaining {
                t.push_str(chunk);
            } else {
                let end = chunk.floor_char_boundary(remaining);
                t.push_str(&chunk[..end]);
            }
        }
    }
}

pub(crate) enum ActiveModal {
    ModelPicker {
        models: Vec<ModelInfo>,
        selected: usize,
    },
    SessionPicker {
        sessions: Vec<SessionSummary>,
        selected: usize,
    },
    ScopePicker {
        scopes: Vec<ScopeDefinition>,
        selected: usize,
    },
    SentinelDrawer {
        cases: Vec<SentinelCase>,
        selected: usize,
    },
    AskUser {
        id: String,
        question: String,
        options: Vec<String>,
        multi_select: bool,
        cursor: usize,
        checked: Vec<bool>,
        custom_input: String,
    },
    BackgroundTasks {
        tasks: Vec<BackgroundTaskInfo>,
        selected: usize,
        output_preview: Option<BackgroundTaskOutput>,
        output_scroll: usize,
    },
    Sites {
        snapshot: SitesSnapshot,
        selected: usize,
        logs_preview: Option<SiteLogsResult>,
        logs_scroll: usize,
    },
    Subagents {
        items: Vec<SubagentInfo>,
        selected: usize,
        scope_all: bool,
        detail: Option<Box<SubagentDetail>>,
        tab: u8, // 0 = Live Trace, 1 = Summary, 2 = Transcript
        scroll: usize,
        input_mode: SubagentModalInput,
        input_buf: String,
    },
    Update(Box<UpdateModalState>),
    Artifacts(Box<crate::artifacts::ArtifactModalState>),
    CommandPalette(Box<crate::palette_search::PaletteModalState>),
    ThemePicker {
        selected: usize,
        prev_theme: TuiTheme,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdatePhase {
    Checking,
    Ready,
    Downloading {
        asset_name: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying,
    SmokeTesting,
    Installing,
    Completed,
    Failed,
}

impl UpdatePhase {
    pub(crate) fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading { .. }
                | Self::Verifying
                | Self::SmokeTesting
                | Self::Installing
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct UpdateModalState {
    pub(crate) repo: String,
    pub(crate) current_version: String,
    pub(crate) executable_path: String,
    pub(crate) phase: UpdatePhase,
    pub(crate) check: Option<GithubReleaseCheck>,
    pub(crate) result: Option<GithubInstallResult>,
    pub(crate) error: Option<String>,
    pub(crate) log: Vec<String>,
    pub(crate) scroll: usize,
    pub(crate) auto_install: bool,
    pub(crate) force_install: bool,
    pub(crate) last_logged_download: Option<String>,
}

impl UpdateModalState {
    pub(crate) fn new(repo: String, auto_install: bool, force_install: bool) -> Self {
        let executable_path = std::env::current_exe()
            .ok()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<unknown>".to_string());
        Self {
            repo: repo.clone(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            executable_path,
            phase: UpdatePhase::Checking,
            check: None,
            result: None,
            error: None,
            log: vec![format!("Checking github.com/{repo} for latest release…")],
            scroll: 0,
            auto_install,
            force_install,
            last_logged_download: None,
        }
    }

    pub(crate) fn push_log(&mut self, line: impl Into<String>) {
        self.log.push(sanitize_single_line(&line.into()));
        if self.log.len() > 64 {
            let excess = self.log.len() - 64;
            self.log.drain(0..excess);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubagentModalInput {
    None,
    Steer { interrupt: bool },
    SpawnRole,
    SpawnPrompt { role: String },
}

pub(crate) struct PastedChunk {
    pub(crate) placeholder: String,
    pub(crate) content: String,
}

/// Thresholds above which bracketed paste in the chat composer is condensed into
/// an atomic `[Pasted #N: X lines]` placeholder (keeping the full content for send).
pub(crate) const PASTE_CONDENSE_MIN_LINES: usize = 3;
pub(crate) const PASTE_CONDENSE_MIN_CHARS: usize = 240;

#[path = "workspace.rs"]
pub(crate) mod workspace;

pub(crate) struct AppState {
    pub(crate) ease: crate::ease::Ease,
    pub(crate) flow: crate::flow::Flow,
    pub(crate) workspace: workspace::Workspace,
    pub(crate) dark: crate::dark::Dark,
    pub(crate) messages: crate::tracked::Messages,
    pub(crate) input: String,
    /// Grapheme-cluster index (not byte index) of the cursor inside `input`.
    pub(crate) cursor: usize,
    /// Condensed multi-line/large paste payloads referenced by placeholder tokens in `input`.
    pub(crate) pasted_chunks: Vec<PastedChunk>,
    pub(crate) next_paste_id: u32,
    /// Vertical scroll offset (in wrapped visual rows) of the composer viewport.
    pub(crate) input_scroll: u16,
    pub(crate) history: Vec<String>,
    pub(crate) history_idx: Option<usize>,
    pub(crate) scroll: usize,
    pub(crate) max_scroll: usize,
    /// Target scroll offset for kinetic spring easing when `motion_enabled` is true.
    pub(crate) scroll_target: Option<usize>,
    /// Set when a long note (such as `/help`) was just added: the next frame
    /// scrolls so the note's first line is at the top of the pane.
    pub(crate) show_last_note_from_top: bool,
    /// Sub-row floating-point scroll position during smooth scroll easing.
    pub(crate) scroll_pos: f32,
    /// Timestamp of the last scroll interaction (drives subtle scrollbar glow fade).
    pub(crate) last_scroll_at: Option<Instant>,
    /// Right-edge proportional scrollbar hit region (set by `render_conversation`).
    pub(crate) scrollbar_area: Option<Rect>,
    /// True while dragging the conversation scrollbar thumb.
    pub(crate) scrollbar_dragging: bool,
    /// Timestamp when the current modal was opened (subtle glass border shimmer).
    pub(crate) modal_opened_at: Option<Instant>,
    /// Absolute terminal rect of the transcript pane (set by the renderer each frame);
    /// mouse selection coordinates are resolved against it.
    pub(crate) transcript_area: Option<Rect>,
    /// Wrapped visual rows occupied by the scrollable header (mouse + nameplate)
    /// prepended to the transcript lines, the offset of the first message row.
    /// Reset to 0 on the welcome screen.
    pub(crate) transcript_header_rows: usize,
    /// The transcript as last painted. Selection copies its text from here.
    pub(crate) transcript: crate::render::transcript::Transcript,
    /// Active mouse drag-selection over the transcript (None when idle).
    pub(crate) selection: Option<Selection>,
    pub(crate) thinking_visible: bool,
    pub(crate) sidebar_visible: bool,
    pub(crate) motion_enabled: bool,
    pub(crate) smooth_reveal: bool,
    pub(crate) no_color: bool,
    pub(crate) theme: TuiTheme,
    pub(crate) active_model: String,
    pub(crate) thinking_level: ThinkingLevel,
    pub(crate) active_scope: Option<ScopeDefinition>,
    /// Result of the last finished check; `None` before the first one and after a failed one.
    pub(crate) audit_report: Option<AuditVerifyReport>,
    pub(crate) audit_check: crate::audit_check::AuditCheck,
    pub(crate) open_sentinels: Vec<SentinelCase>,
    pub(crate) active_todos: Vec<TodoItem>,
    pub(crate) mission: mission::Mission,
    pub(crate) session_subagents: Vec<SubagentInfo>,
    pub(crate) latest_checkpoint: Option<LatestCheckpoint>,
    pub(crate) pending_queue: VecDeque<PendingApproval>,
    pub(crate) pending_opened_at: Option<Instant>,
    pub(crate) pending_auto_confirm: bool,
    pub(crate) bg_confirm_kill: Option<String>,
    pub(crate) modal: Option<ActiveModal>,
    pub(crate) basalt: Option<BasaltStatus>,
    pub(crate) tir_hops: Vec<String>,
    pub(crate) rollbacks: u32,
    pub(crate) folds: u32,
    pub(crate) kv_used: u64,
    pub(crate) kv_total: u64,
    pub(crate) last_tok_s: f64,
    pub(crate) session_id: Option<String>,
    pub(crate) auto_approve: bool,
    /// True only while an active chat / approval-continuation turn is running.
    pub(crate) turn_active: bool,
    /// Transient status line (may be set by subagents without poisoning `is_streaming()`).
    pub(crate) live_status: Option<String>,
    pub(crate) live_status_expires: Option<Instant>,
    pub(crate) turn_started: Option<Instant>,
    /// Timestamp of the last stream event received during the current turn.
    pub(crate) last_event_at: Option<Instant>,
    /// Timestamp when the current tool execution phase started (for phase-elapsed display).
    pub(crate) phase_started: Option<Instant>,
    pub(crate) spinner_tick: usize,
    pub(crate) frame_tick: u64,
    pub(crate) started_at: Instant,
    pub(crate) last_frame_at: Instant,
    pub(crate) last_key_at: Option<Instant>,
    pub(crate) last_key_col: usize,
    pub(crate) send_pulse_at: Option<Instant>,
    pub(crate) done_flash_at: Option<Instant>,
    pub(crate) active_turn: Option<JoinHandle<()>>,
    pub(crate) update_tx: Option<tokio::sync::mpsc::UnboundedSender<UpdateProgressEvent>>,
    pub(crate) artifact_tx:
        Option<tokio::sync::mpsc::UnboundedSender<crate::artifacts::ArtifactRenderEvent>>,
    pub(crate) artifact_rendering: bool,
    pub(crate) inline_pixels:
        Tracked<std::collections::HashMap<String, crate::artifacts::PixelStatus>>,
    pub(crate) inline_pixel_lru: VecDeque<String>,
    pub(crate) gfx_protocol: crate::artifacts::term_gfx::GraphicsProtocol,
    pub(crate) cell_metrics: crate::artifacts::term_gfx::CellMetrics,
    pub(crate) frame_overlays: Vec<crate::artifacts::term_gfx::ImageOverlay>,
    pub(crate) frame_links: Vec<crate::artifacts::term_gfx::HyperlinkOverlay>,
    pub(crate) frame_hits: Vec<(Rect, crate::artifacts::inline::LineHitAction)>,
    pub(crate) inline_mode_overrides:
        Tracked<std::collections::HashMap<String, crate::artifacts::ArtifactViewMode>>,
    pub(crate) expanded_turns: Tracked<std::collections::HashSet<usize>>,
    pub(crate) expanded_effects: Tracked<std::collections::HashSet<(usize, usize)>>,
    pub(crate) split_pane: crate::render::split_pane::SplitPaneState,
    pub(crate) search: crate::palette_search::SearchState,
    pub(crate) pending_images: Vec<crate::clipboard_img::PendingImageAttachment>,
    pub(crate) next_clip_img_id: u32,
    pub(crate) workspace_files: Option<Vec<String>>,
    pub(crate) at_hint_selected: usize,
    /// Slash menu row chosen with the arrow keys. `None` until the user navigates.
    pub(crate) slash_selected: Option<usize>,
    pub(crate) click_down_pos: Option<(u16, u16)>,
    pub(crate) update_in_flight: bool,
    pub(crate) update_last_state: Option<UpdateModalState>,
    pub(crate) restart_after_exit: Option<std::path::PathBuf>,
    pub(crate) should_quit: bool,
}

impl Default for AppState {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            ease: Default::default(),
            dark: Default::default(),
            messages: Default::default(),
            input: String::new(),
            cursor: 0,
            pasted_chunks: Vec::new(),
            next_paste_id: 1,
            workspace: Default::default(),
            input_scroll: 0,
            history: Vec::new(),
            history_idx: None,
            scroll: 0,
            max_scroll: 0,
            scroll_target: None,
            show_last_note_from_top: false,
            scroll_pos: 0.0,
            last_scroll_at: None,
            scrollbar_area: None,
            scrollbar_dragging: false,
            modal_opened_at: None,
            transcript_area: None,
            transcript_header_rows: 0,
            transcript: Default::default(),
            selection: None,
            thinking_visible: false,
            sidebar_visible: false,
            motion_enabled: true,
            smooth_reveal: false,
            no_color: false,
            theme: TuiTheme::Brand,
            active_model: "qwen4-35b-a3b".to_string(),
            thinking_level: ThinkingLevel::High,
            active_scope: None,
            audit_report: None,
            audit_check: Default::default(),
            open_sentinels: Vec::new(),
            active_todos: Vec::new(),
            mission: Default::default(),
            session_subagents: Vec::new(),
            latest_checkpoint: None,
            pending_queue: VecDeque::new(),
            pending_opened_at: None,
            pending_auto_confirm: false,
            bg_confirm_kill: None,
            modal: None,
            basalt: None,
            tir_hops: Vec::new(),
            rollbacks: 0,
            folds: 0,
            kv_used: 0,
            kv_total: 0,
            last_tok_s: 0.0,
            session_id: None,
            auto_approve: false,
            turn_active: false,
            live_status: None,
            live_status_expires: None,
            turn_started: None,
            last_event_at: None,
            phase_started: None,
            spinner_tick: 0,
            frame_tick: 0,
            started_at: now,
            last_frame_at: now,
            last_key_at: None,
            last_key_col: 0,
            send_pulse_at: None,
            done_flash_at: None,
            active_turn: None,
            flow: Default::default(),
            update_tx: None,
            artifact_tx: None,
            artifact_rendering: false,
            inline_pixels: Default::default(),
            inline_pixel_lru: VecDeque::new(),
            gfx_protocol: crate::artifacts::term_gfx::GraphicsProtocol::HalfBlock,
            cell_metrics: crate::artifacts::term_gfx::CellMetrics::default(),
            frame_overlays: Vec::new(),
            frame_links: Vec::new(),
            frame_hits: Vec::new(),
            inline_mode_overrides: Default::default(),
            expanded_turns: Default::default(),
            expanded_effects: Default::default(),
            split_pane: crate::render::split_pane::SplitPaneState::default(),
            search: crate::palette_search::SearchState::default(),
            pending_images: Vec::new(),
            next_clip_img_id: 1,
            workspace_files: None,
            at_hint_selected: 0,
            slash_selected: None,
            click_down_pos: None,
            update_in_flight: false,
            update_last_state: None,
            restart_after_exit: None,
            should_quit: false,
        }
    }
}

impl AppState {
    pub(crate) fn palette(&self) -> Palette {
        if self.no_color {
            Palette::monochrome()
        } else {
            self.theme.palette()
        }
    }

    pub(crate) fn is_streaming(&self) -> bool {
        self.turn_active || self.active_turn.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub(crate) fn set_toast_status(&mut self, msg: impl Into<String>, ttl: Duration) {
        let msg = msg.into();
        self.ease.note(&msg);
        self.live_status = Some(sanitize_single_line(&msg));
        self.live_status_expires = Some(Instant::now() + ttl);
    }

    pub(crate) fn clear_expired_toast(&mut self) {
        if !self.is_streaming() {
            if let Some(exp) = self.live_status_expires {
                if Instant::now() >= exp {
                    self.live_status = None;
                    self.live_status_expires = None;
                }
            }
        }
    }

    pub(crate) fn pending(&self) -> Option<&PendingApproval> {
        self.pending_queue.front()
    }

    pub(crate) fn enqueue_pending(&mut self, approval: PendingApproval) {
        if self.pending_queue.is_empty() {
            self.pending_opened_at = Some(Instant::now());
            self.pending_auto_confirm = false;
        }
        self.pending_queue.retain(|old| !approval.replaces(old));
        self.pending_queue.push_back(approval);
    }

    pub(crate) fn pop_pending(&mut self) -> Option<PendingApproval> {
        let front = self.pending_queue.pop_front();
        self.pending_auto_confirm = false;
        if self.pending_queue.is_empty() {
            self.pending_opened_at = None;
        } else {
            self.pending_opened_at = Some(Instant::now());
        }
        front
    }

    pub(crate) fn is_approval_armed(&self) -> bool {
        self.pending_opened_at
            .is_none_or(|opened| opened.elapsed() >= APPROVAL_ARM_DELAY)
    }

    pub(crate) fn anim_secs(&self) -> f32 {
        self.started_at.elapsed().as_secs_f32()
    }

    pub(crate) fn note_keystroke(&mut self) {
        let byte_idx = self.input.floor_char_boundary(self.cursor_byte_idx());
        let col = self.input[..byte_idx]
            .rsplit('\n')
            .next()
            .map(display_width)
            .unwrap_or(0);
        self.last_key_at = Some(Instant::now());
        self.last_key_col = col;
        self.slash_selected = None;
    }

    /// Glide smoothly toward `target` (clamped to `max_scroll`) when `motion_enabled`
    /// is true; snaps immediately when motion is disabled. Steps at least 1 row
    /// immediately on frame 0 so input feels zero-latency.
    pub(crate) fn scroll_to_smooth(&mut self, target: usize) {
        let clamped = target.min(self.max_scroll);
        self.last_scroll_at = Some(Instant::now());
        if !self.motion_enabled {
            self.scroll = clamped;
            self.scroll_pos = clamped as f32;
            self.scroll_target = None;
            return;
        }
        if self.scroll_target.is_none() {
            self.scroll_pos = self.scroll as f32;
        }
        if clamped == self.scroll {
            self.scroll_pos = clamped as f32;
            self.scroll_target = None;
            return;
        }
        // Immediate 1-row (or proportional) step on frame 0 for tactile zero-lag feel.
        let diff = clamped as isize - self.scroll as isize;
        let kick = if diff.abs() <= 2 {
            diff
        } else {
            diff.signum() * (diff.abs() / 3).clamp(1, 3)
        };
        let next = (self.scroll as isize + kick).clamp(0, self.max_scroll as isize) as usize;
        self.scroll = next;
        self.scroll_pos = next as f32;
        if next == clamped {
            self.scroll_target = None;
        } else {
            self.scroll_target = Some(clamped);
        }
    }

    /// Relative smooth scroll (`+delta` scrolls up into history, `-delta` scrolls toward latest).
    pub(crate) fn scroll_by_smooth(&mut self, delta: isize) {
        let base = self.scroll_target.unwrap_or(self.scroll) as isize;
        let target = (base + delta).clamp(0, self.max_scroll as isize) as usize;
        self.scroll_to_smooth(target);
    }

    /// Move cursor left by one word boundary (`Ctrl+Left` / `Alt+Left`).
    pub(crate) fn move_word_left(&mut self) {
        let len = self.grapheme_len();
        if self.cursor > len {
            self.cursor = len;
        }
        if self.cursor == 0 {
            return;
        }
        let graphemes: Vec<&str> = self.input.graphemes(true).collect();
        let is_ws = |g: &str| g.chars().all(char::is_whitespace);
        let mut cur = self.cursor;
        while cur > 0 && is_ws(graphemes[cur - 1]) {
            cur -= 1;
        }
        while cur > 0 && !is_ws(graphemes[cur - 1]) {
            cur -= 1;
        }
        self.cursor = cur;
        self.note_keystroke();
    }

    /// Move cursor right by one word boundary (`Ctrl+Right` / `Alt+Right`).
    pub(crate) fn move_word_right(&mut self) {
        let graphemes: Vec<&str> = self.input.graphemes(true).collect();
        let len = graphemes.len();
        if self.cursor >= len {
            self.cursor = len;
            return;
        }
        let is_ws = |g: &str| g.chars().all(char::is_whitespace);
        let mut cur = self.cursor;
        while cur < len && !is_ws(graphemes[cur]) {
            cur += 1;
        }
        while cur < len && is_ws(graphemes[cur]) {
            cur += 1;
        }
        self.cursor = cur;
        self.note_keystroke();
    }

    pub(crate) fn needs_fast_tick(&self) -> bool {
        if self.update_in_flight || self.artifact_rendering {
            return true;
        }
        if !self.motion_enabled {
            return self.is_streaming();
        }
        if self.is_streaming() {
            return true;
        }
        if self.scroll_target.is_some() {
            return true;
        }
        let now = Instant::now();
        if let Some(t) = self.last_scroll_at {
            if now.duration_since(t) < Duration::from_millis(850) {
                return true;
            }
        }
        if let Some(t) = self.modal_opened_at {
            if now.duration_since(t) < Duration::from_millis(320) {
                return true;
            }
        }
        if let Some(t) = self.last_key_at {
            if now.duration_since(t) < Duration::from_millis(440) {
                return true;
            }
        }
        if let Some(t) = self.send_pulse_at {
            if now.duration_since(t) < Duration::from_millis(520) {
                return true;
            }
        }
        if let Some(t) = self.done_flash_at {
            if now.duration_since(t) < Duration::from_millis(680) {
                return true;
            }
        }
        if let Some(last) = self.messages.last() {
            if last.role == Some(Role::Assistant) {
                if last.revealed_chars < last.total_chars() {
                    return true;
                }
                if let Some(t) = last.last_delta_at {
                    if now.duration_since(t) < Duration::from_millis(980) {
                        return true;
                    }
                }
            }
            if last.role == Some(Role::User) {
                if let Some(t) = last.created_at {
                    if now.duration_since(t) < Duration::from_millis(520) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(crate) fn advance_animation(&mut self) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame_at)
            .as_secs_f32()
            .clamp(0.014, 0.05);
        self.last_frame_at = now;
        self.frame_tick = self.frame_tick.wrapping_add(1);
        if self.frame_tick.is_multiple_of(4) {
            self.spinner_tick = (self.spinner_tick + 1) % SPINNER_FRAMES.len();
        }
        // Smooth kinetic spring scrolling
        if let Some(target) = self.scroll_target {
            let clamped = target.min(self.max_scroll);
            let target_f = clamped as f32;
            if !self.motion_enabled || (target_f - self.scroll_pos).abs() < 0.35 {
                self.scroll = clamped;
                self.scroll_pos = target_f;
                self.scroll_target = None;
            } else {
                let alpha = 1.0 - (-dt * 24.0).exp();
                self.scroll_pos += (target_f - self.scroll_pos) * alpha;
                let rounded = self.scroll_pos.round().clamp(0.0, self.max_scroll as f32) as usize;
                // Guarantee monotonic progress of at least 1 row when close so it never stalls.
                self.scroll = if rounded == self.scroll && clamped != self.scroll {
                    if clamped > self.scroll {
                        self.scroll + 1
                    } else {
                        self.scroll.saturating_sub(1)
                    }
                } else {
                    rounded
                };
                if self.scroll == clamped {
                    self.scroll_pos = target_f;
                    self.scroll_target = None;
                }
            }
        }
        // Only a reply that is still being revealed changes here. Taking the
        // message mutably marks it as changed, so leave a settled one alone.
        let moving = self.messages.last().is_some_and(|m| {
            m.role == Some(Role::Assistant)
                && (m.revealed_chars < m.total_chars() || m.reveal_vel != 0.0)
        });
        if moving {
            if let Some(last) = self.messages.last_mut() {
                let total = last.total_chars();
                if last.revealed_chars < total {
                    if !self.motion_enabled || !self.smooth_reveal {
                        last.revealed_chars = total;
                        last.revealed_pos = total as f32;
                        last.reveal_vel = 0.0;
                    } else {
                        let backlog = (total as f32 - last.revealed_pos).max(0.0);
                        let target_vel = (backlog * 13.0).max(62.0);
                        let blend = 1.0 - (-dt * 16.0).exp();
                        last.reveal_vel += (target_vel - last.reveal_vel) * blend;
                        last.revealed_pos =
                            (last.revealed_pos + last.reveal_vel * dt).min(total as f32);
                        let next_chars = (last.revealed_pos.floor() as usize)
                            .max(last.revealed_chars + 1)
                            .min(total);
                        last.revealed_chars = next_chars;
                        last.revealed_pos = last.revealed_pos.max(next_chars as f32);
                        last.last_delta_at = Some(now);
                    }
                } else {
                    last.reveal_vel *= (-dt / 0.045).exp();
                    if last.reveal_vel < 0.01 {
                        last.reveal_vel = 0.0;
                    }
                }
            }
        }
    }

    pub(crate) fn grapheme_len(&self) -> usize {
        self.input.graphemes(true).count()
    }

    pub(crate) fn cursor_byte_idx(&self) -> usize {
        self.input
            .grapheme_indices(true)
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len())
    }

    pub(crate) fn insert_char(&mut self, ch: char) {
        let idx = self.cursor_byte_idx();
        self.input.insert(idx, ch);
        let new_byte_end = idx + ch.len_utf8();
        self.cursor = self.input[..new_byte_end].graphemes(true).count();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let idx = self.cursor_byte_idx();
        self.input.insert_str(idx, s);
        let new_byte_end = idx + s.len();
        self.cursor = self.input[..new_byte_end].graphemes(true).count();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn insert_pasted(&mut self, clean: &str) {
        if clean.is_empty() {
            return;
        }
        let line_count = clean.split('\n').count();
        let char_count = clean.chars().count();
        if line_count >= PASTE_CONDENSE_MIN_LINES || char_count >= PASTE_CONDENSE_MIN_CHARS {
            let id = self.next_paste_id;
            self.next_paste_id = self.next_paste_id.saturating_add(1);
            let placeholder = if line_count > 1 {
                format!("[Pasted #{id}: {line_count} lines]")
            } else {
                format!("[Pasted #{id}: {char_count} chars]")
            };
            self.pasted_chunks.push(PastedChunk {
                placeholder: placeholder.clone(),
                content: clean.to_string(),
            });
            self.insert_str(&placeholder);
        } else {
            self.insert_str(clean);
        }
    }

    /// Expands any `[Pasted #N: ...]` placeholders in `self.input` into their full payloads.
    pub(crate) fn expand_input(&self) -> String {
        if self.pasted_chunks.is_empty() {
            return self.input.clone();
        }
        let mut out = self.input.clone();
        for chunk in &self.pasted_chunks {
            if let Some(pos) = out.find(&chunk.placeholder) {
                out.replace_range(pos..pos + chunk.placeholder.len(), &chunk.content);
            }
        }
        out
    }

    /// Drop any stored paste payloads whose placeholders are no longer present in `self.input`.
    pub(crate) fn prune_orphan_pastes(&mut self) {
        if !self.pasted_chunks.is_empty() {
            self.pasted_chunks
                .retain(|c| self.input.contains(&c.placeholder));
        }
    }

    pub(crate) fn backspace(&mut self) {
        let len = self.grapheme_len();
        if self.cursor > len {
            self.cursor = len;
        }
        if self.cursor == 0 {
            return;
        }
        let end = self.cursor_byte_idx();
        // If cursor sits immediately after a paste placeholder, delete the entire token atomically.
        if let Some(idx) = self.pasted_chunks.iter().position(|c| {
            end >= c.placeholder.len()
                && self.input.is_char_boundary(end - c.placeholder.len())
                && self.input[end - c.placeholder.len()..end] == c.placeholder
        }) {
            let token_len = self.pasted_chunks[idx].placeholder.len();
            let start = end - token_len;
            self.input.replace_range(start..end, "");
            self.cursor = self.input[..start].graphemes(true).count();
            self.pasted_chunks.remove(idx);
            self.history_idx = None;
            self.note_keystroke();
            return;
        }
        self.cursor -= 1;
        let start = self.cursor_byte_idx();
        self.input.replace_range(start..end, "");
        self.prune_orphan_pastes();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn delete_char(&mut self) {
        let len = self.grapheme_len();
        if self.cursor >= len {
            return;
        }
        let start = self.cursor_byte_idx();
        // If cursor sits at the start of a paste placeholder, delete the entire token atomically.
        if let Some(idx) = self
            .pasted_chunks
            .iter()
            .position(|c| self.input[start..].starts_with(&c.placeholder))
        {
            let token_len = self.pasted_chunks[idx].placeholder.len();
            self.input.replace_range(start..start + token_len, "");
            self.pasted_chunks.remove(idx);
            self.history_idx = None;
            self.note_keystroke();
            return;
        }
        let end = self
            .input
            .grapheme_indices(true)
            .nth(self.cursor + 1)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len());
        self.input.replace_range(start..end, "");
        self.prune_orphan_pastes();
        self.history_idx = None;
        self.note_keystroke();
    }

    pub(crate) fn delete_word_back(&mut self) {
        let len = self.grapheme_len();
        if self.cursor > len {
            self.cursor = len;
        }
        if self.cursor == 0 {
            return;
        }
        let graphemes: Vec<&str> = self.input.graphemes(true).collect();
        let is_ws = |g: &str| g.chars().all(char::is_whitespace);
        let mut new_cur = self.cursor;
        while new_cur > 0 && is_ws(graphemes[new_cur - 1]) {
            new_cur -= 1;
        }
        while new_cur > 0 && !is_ws(graphemes[new_cur - 1]) {
            new_cur -= 1;
        }
        let end = self.cursor_byte_idx();
        self.cursor = new_cur;
        let start = self.cursor_byte_idx();
        self.input.replace_range(start..end, "");
        self.prune_orphan_pastes();
        self.history_idx = None;
    }

    pub(crate) fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.input_scroll = 0;
        self.pasted_chunks.clear();
        self.history_idx = None;
    }

    pub(crate) fn set_input(&mut self, s: String) {
        self.cursor = s.graphemes(true).count();
        self.input = s;
        self.input_scroll = 0;
        self.pasted_chunks.clear();
    }

    pub(crate) fn enforce_message_cap(&mut self) {
        if self.messages.len() > MAX_MESSAGES {
            let excess = self.messages.len() - MAX_MESSAGES;
            self.messages.drain(..excess);
        }
    }

    pub(crate) fn push_system(&mut self, text: impl Into<String>) {
        let clean = sanitize_terminal_text(&text.into());
        let char_count = clean.chars().count();
        self.messages.push(Message {
            role: Some(Role::System),
            text: clean,
            char_count,
            ..Default::default()
        });
        self.enforce_message_cap();
    }

    pub(crate) fn push_user(&mut self, text: impl Into<String>) {
        let clean = sanitize_terminal_text(&text.into());
        let char_count = clean.chars().count();
        self.messages.push(Message {
            role: Some(Role::User),
            text: clean,
            char_count,
            created_at: Some(Instant::now()),
            ..Default::default()
        });
        self.enforce_message_cap();
    }

    pub(crate) fn ensure_assistant(&mut self) -> &mut Message {
        let is_assistant = self
            .messages
            .last()
            .is_some_and(|m| m.role == Some(Role::Assistant));
        if !is_assistant {
            self.messages.push(Message {
                role: Some(Role::Assistant),
                ..Default::default()
            });
            self.enforce_message_cap();
        }
        let idx = self.messages.len() - 1;
        &mut self.messages[idx]
    }

    /// Start a new assistant block when reply text or reasoning begins after a
    /// finished tool round, so a multi-round turn renders as separate replies
    /// instead of one merged paragraph. TIR hops run inside a single reply, so
    /// they never split it.
    fn seal_after_tool_round(&mut self) {
        let needs_seal = self.messages.last().is_some_and(|m| {
            m.role == Some(Role::Assistant)
                && !m.effects.is_empty()
                && !m.effects.iter().any(|e| e.running)
        });
        if needs_seal {
            self.messages.push(Message {
                role: Some(Role::Assistant),
                ..Default::default()
            });
            self.enforce_message_cap();
        }
    }

    fn message_with_subagent(&self, id: &str) -> Option<usize> {
        self.messages
            .iter()
            .rposition(|m| m.subagents.iter().any(|c| c.id == id))
    }

    fn running_effect(&mut self, id: &str) -> Option<&mut EffectEntry> {
        let wanted = |e: &EffectEntry| e.running && e.call_id.as_deref() == Some(id);
        let at = self
            .messages
            .iter()
            .rposition(|m| m.effects.iter().any(wanted))?;
        self.messages[at].effects.iter_mut().find(|e| wanted(e))
    }

    /// Remove the rows of calls that will not report a result any more.
    fn drop_running_effects(&mut self) {
        for i in 0..self.messages.len() {
            if self.messages[i].effects.iter().any(|e| e.running) {
                self.messages[i].effects.retain(|e| !e.running);
            }
        }
    }

    pub(crate) fn fmt_size(&self, n: u64) -> String {
        if n < 1024 {
            format!("{n} B")
        } else if n < 1024 * 1024 {
            format!("{:.1} KiB", n as f64 / 1024.0)
        } else {
            format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
        }
    }

    pub(crate) fn apply_event(&mut self, ev: &StreamEvent) {
        crate::instruments::observe(self, ev);
        self.ease.event(ev);
        self.dark.event(ev);
        if let StreamEvent::ContentDelta { text } | StreamEvent::ReasoningDelta { text } = ev {
            if !text.is_empty() {
                self.dark.docked = true;
                self.dark.samples.first_delta(self.turn_started);
            }
        }
        match ev {
            StreamEvent::ContentDelta { text } => {
                self.turn_active = true;
                self.last_event_at = Some(Instant::now());
                self.live_status = Some("streaming".to_string());
                self.live_status_expires = None;
                let instant_reveal = !self.smooth_reveal || !self.motion_enabled;
                let clean = sanitize_terminal_text(text);
                self.seal_after_tool_round();
                let m = self.ensure_assistant();
                m.append_text(&clean);
                if instant_reveal {
                    let total = m.total_chars();
                    m.revealed_chars = total;
                    m.revealed_pos = total as f32;
                }
                m.last_delta_at = Some(Instant::now());
            }
            StreamEvent::ReasoningDelta { text } => {
                self.turn_active = true;
                self.last_event_at = Some(Instant::now());
                self.live_status = Some("thinking".to_string());
                self.live_status_expires = None;
                let clean = sanitize_terminal_text(text);
                self.seal_after_tool_round();
                let m = self.ensure_assistant();
                m.append_thinking(&clean);
            }
            StreamEvent::TirHop {
                tool,
                latency_ms,
                ok,
                batch_id,
                execution_mode,
                batch_wall_ms,
                ..
            } => {
                self.turn_active = true;
                self.last_event_at = Some(Instant::now());
                let line = if let Some(bid) = batch_id.as_deref().filter(|s| !s.is_empty()) {
                    let clean_bid = sanitize_single_line(bid);
                    let m = self.ensure_assistant();
                    let grouped = m.push_tir_batch_hop(
                        &clean_bid,
                        tool,
                        *latency_ms,
                        *ok,
                        execution_mode.as_deref(),
                        *batch_wall_ms,
                    );
                    let prefix = format!("⚡ batch[{clean_bid}] (");
                    if let Some(slot) = self
                        .tir_hops
                        .iter_mut()
                        .rev()
                        .find(|l| l.starts_with(&prefix))
                    {
                        *slot = grouped.clone();
                    } else {
                        self.tir_hops.push(grouped.clone());
                        if self.tir_hops.len() > 24 {
                            self.tir_hops.remove(0);
                        }
                    }
                    grouped
                } else {
                    let mark = if *ok { "⚡" } else { "⚠" };
                    let clean_tool = sanitize_single_line(tool);
                    let line = format!("{mark} {clean_tool} ({latency_ms:.1}ms)");
                    let m = self.ensure_assistant();
                    m.push_tir(line.clone());
                    self.tir_hops.push(line.clone());
                    if self.tir_hops.len() > 24 {
                        self.tir_hops.remove(0);
                    }
                    line
                };
                self.live_status = Some(line);
                self.live_status_expires = None;
            }
            StreamEvent::KvRollback {
                tokens_reclaimed, ..
            } => {
                let line = format!("↩ KV rollback (-{tokens_reclaimed} tok)");
                let m = self.ensure_assistant();
                m.push_tir(line);
                self.rollbacks += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_reclaimed);
            }
            StreamEvent::KvFold { tokens_saved, .. } => {
                let line = format!("⤓ KV fold (-{tokens_saved} tok)");
                let m = self.ensure_assistant();
                m.push_tir(line);
                self.folds += 1;
                self.kv_used = self.kv_used.saturating_sub(*tokens_saved);
            }
            StreamEvent::ToolCallProgress { tool, bytes, .. } => {
                self.turn_active = true;
                let clean_tool = sanitize_single_line(tool);
                self.live_status = Some(format!(
                    "drafting {clean_tool} ({:.1} KiB)",
                    *bytes as f64 / 1024.0
                ));
                self.live_status_expires = None;
            }
            StreamEvent::ToolCallHeartbeat {
                call_id,
                tool,
                detail,
                output_tail,
                elapsed_ms,
            } => {
                self.turn_active = true;
                self.last_event_at = Some(Instant::now());
                self.phase_started = Some(Instant::now() - Duration::from_millis(*elapsed_ms));
                let clean_tool = sanitize_single_line(tool);
                let clean_tail = sanitize_single_line(output_tail);
                let elapsed_s = *elapsed_ms as f64 / 1000.0;
                let status = match elapsed_ms / 1000 {
                    0 => "running".to_string(),
                    s => format!("running {s}s"),
                };
                if let Some(row) = self.running_effect(call_id) {
                    row.status = status;
                } else {
                    self.ensure_assistant().push_effect(EffectEntry {
                        tool: clean_tool.clone(),
                        call_id: Some(call_id.clone()),
                        detail: detail.as_deref().map(sanitize_single_line),
                        running: true,
                        status,
                        ok: true,
                        output: String::new(),
                    });
                }
                if clean_tail.is_empty() {
                    self.live_status = Some(format!("executing {clean_tool} ({elapsed_s:.0}s)"));
                } else {
                    self.live_status = Some(format!(
                        "executing {clean_tool} ({elapsed_s:.0}s) · {clean_tail}"
                    ));
                }
                self.live_status_expires = None;
            }
            StreamEvent::ToolCallPending { approval } => {
                self.turn_active = true;
                self.live_status = Some("awaiting approval".to_string());
                self.live_status_expires = None;
                let mut clean_approval = approval.clone();
                clean_approval.summary = sanitize_terminal_text(&clean_approval.summary);
                let m = self.ensure_assistant();
                // It is waiting, not running; its row comes back with the result.
                m.effects
                    .retain(|e| !e.running || e.call_id != clean_approval.tool_call_id);
                m.push_tir(format!(
                    "🔧 pending: {} ({})",
                    clean_approval.request.kind_name(),
                    sanitize_single_line(&clean_approval.summary)
                ));
                self.enqueue_pending(clean_approval);
            }
            StreamEvent::ToolExecuted {
                tool,
                call_id,
                detail,
                outcome,
            } => {
                self.turn_active = true;
                self.last_event_at = Some(Instant::now());
                let mark = if outcome.ok { "✓" } else { "⚠" };
                let clean_tool = sanitize_single_line(tool);
                let clean_status = sanitize_single_line(&outcome.status);
                self.live_status = Some(format!("{mark} {clean_tool} ({clean_status})"));
                self.live_status_expires = None;
                let capped: String = sanitize_terminal_text(&outcome.output)
                    .chars()
                    .take(4000)
                    .collect();
                let entry = EffectEntry {
                    tool: clean_tool,
                    call_id: call_id.clone(),
                    detail: detail.as_deref().map(sanitize_single_line),
                    running: false,
                    status: clean_status,
                    ok: outcome.ok,
                    output: capped,
                };
                match call_id.as_deref().and_then(|id| self.running_effect(id)) {
                    Some(row) => *row = entry,
                    None => self.ensure_assistant().push_effect(entry),
                }
            }
            StreamEvent::Done { trace } => {
                self.drop_running_effects();
                self.last_event_at = None;
                self.phase_started = None;
                let elapsed = self
                    .turn_started
                    .take()
                    .map(|t| format!("{:.1}s", t.elapsed().as_secs_f64()))
                    .unwrap_or_default();
                self.turn_active = false;
                self.live_status = None;
                self.live_status_expires = None;
                // Keep the join handle until the producer actually exits.
                self.done_flash_at = Some(Instant::now());
                self.last_tok_s = trace.decode_tok_s;
                self.dark.samples.cache_hit =
                    (trace.prompt_tokens > 0 && trace.cached_prompt_tokens > 0).then(|| {
                        (100. * trace.cached_prompt_tokens as f64 / trace.prompt_tokens as f64)
                            .min(100.)
                    });
                let ctx_tokens = if trace.context_tokens > 0 {
                    trace.context_tokens
                } else {
                    trace.prompt_tokens.saturating_add(trace.completion_tokens)
                };
                if ctx_tokens > 0 {
                    self.kv_used = ctx_tokens;
                }
                let instant_reveal = !self.smooth_reveal || !self.motion_enabled;
                if let Some(last) = self
                    .messages
                    .last_mut()
                    .filter(|m| m.role == Some(Role::Assistant))
                {
                    if instant_reveal {
                        let total = last.total_chars();
                        last.revealed_chars = total;
                        last.revealed_pos = total as f32;
                    }
                    let mut parts = Vec::new();
                    parts.push(format!(
                        "{} steps",
                        trace.tir_hops.len() + trace.client_tool_calls as usize
                    ));
                    if trace.decode_tok_s > 0.0 {
                        parts.push(format!("{:.0} tok/s", trace.decode_tok_s));
                    }
                    if trace.cached_prompt_tokens > 0 && trace.prompt_tokens > 0 {
                        let hit = (trace.cached_prompt_tokens as f64 / trace.prompt_tokens as f64
                            * 100.0)
                            .min(100.0);
                        parts.push(format!("{hit:.0}% KV hit"));
                    }
                    if !elapsed.is_empty() {
                        parts.push(elapsed);
                    }
                    last.footer = Some(parts.join(" · "));
                }
            }
            StreamEvent::FileAttached {
                path,
                name,
                size,
                label,
            } => {
                let l = sanitize_single_line(label.as_deref().unwrap_or(name));
                let line = format!("📎 {} ({})", l, self.fmt_size(*size));
                let m = self.ensure_assistant();
                m.attached_files.push(crate::artifacts::AttachedFileRef {
                    path: std::path::PathBuf::from(path),
                    label: l,
                    name: sanitize_single_line(name),
                    size: *size,
                });
                m.push_tir(line.clone());
                if self.is_streaming() {
                    self.live_status = Some(line);
                } else {
                    self.set_toast_status(line, Duration::from_secs(6));
                }
            }
            StreamEvent::TodoUpdated { items } => {
                self.active_todos = items
                    .iter()
                    .map(|it| TodoItem {
                        id: it.id.clone(),
                        content: sanitize_single_line(&it.content),
                        status: sanitize_single_line(&it.status),
                    })
                    .collect();
            }
            StreamEvent::AskUser {
                id,
                question,
                options,
                multi_select,
            } => {
                self.turn_active = true;
                self.live_status = Some("waiting for your answer".to_string());
                self.live_status_expires = None;
                let clean_q = sanitize_terminal_text(question);
                let clean_opts: Vec<String> =
                    options.iter().map(|o| sanitize_single_line(o)).collect();
                let m = self.ensure_assistant();
                m.push_tir(format!("❓ {}", sanitize_single_line(&clean_q)));
                let checked = vec![false; clean_opts.len()];
                self.modal = Some(ActiveModal::AskUser {
                    id: id.clone(),
                    question: clean_q,
                    options: clean_opts,
                    multi_select: *multi_select,
                    cursor: 0,
                    checked,
                    custom_input: String::new(),
                });
            }
            StreamEvent::SubagentStart {
                id,
                role,
                persona,
                prompt_preview,
            } => {
                let clean_role = sanitize_single_line(role);
                let clean_persona = sanitize_single_line(persona);
                let clean_preview = sanitize_single_line(prompt_preview);
                // Transient toast — NEVER sets `turn_active` so user prompt & Ctrl+C stay responsive.
                self.set_toast_status(
                    format!("⚡ {clean_role} · running…"),
                    Duration::from_secs(8),
                );
                let m = self.ensure_assistant();
                if let Some(existing) = m.subagents.iter_mut().find(|c| c.id == *id) {
                    existing.role = clean_role;
                    existing.persona = clean_persona;
                    existing.prompt_preview = clean_preview;
                    existing.running = true;
                    existing.status = "running".to_string();
                    existing.activity = "running…".to_string();
                } else {
                    m.subagents.push(SubagentChip {
                        id: id.clone(),
                        role: clean_role,
                        persona: clean_persona,
                        prompt_preview: clean_preview,
                        running: true,
                        status: "running".to_string(),
                        step: 0,
                        max_steps: 50,
                        tool_calls: 0,
                        activity: "running…".to_string(),
                        elapsed_ms: 0,
                        tir_hops: 0,
                        summary: String::new(),
                    });
                }
            }
            StreamEvent::SubagentProgress {
                id,
                role,
                status,
                step,
                max_steps,
                tir_hops,
                tool_calls,
                elapsed_ms,
                activity,
                ..
            } => {
                let clean_role = sanitize_single_line(role);
                let clean_status = sanitize_single_line(status);
                let clean_act = sanitize_single_line(activity);
                let is_active = clean_status == "running" || clean_status == "paused";
                let updated = SubagentChip {
                    id: id.clone(),
                    role: clean_role.clone(),
                    persona: String::new(),
                    prompt_preview: String::new(),
                    running: is_active,
                    status: clean_status.clone(),
                    step: *step,
                    max_steps: *max_steps,
                    tool_calls: *tool_calls,
                    activity: clean_act.clone(),
                    elapsed_ms: *elapsed_ms,
                    tir_hops: *tir_hops,
                    summary: String::new(),
                };
                self.set_toast_status(format_subagent_chip(&updated), Duration::from_secs(8));
                let mut found = false;
                if let Some(at) = self.message_with_subagent(id) {
                    let chips = &mut self.messages[at].subagents;
                    if let Some(existing) = chips.iter_mut().find(|c| c.id == *id) {
                        existing.role = clean_role;
                        existing.running = is_active;
                        existing.status = clean_status;
                        existing.step = *step;
                        existing.max_steps = *max_steps;
                        existing.tir_hops = *tir_hops;
                        existing.tool_calls = *tool_calls;
                        existing.elapsed_ms = *elapsed_ms;
                        existing.activity = clean_act;
                        found = true;
                    }
                }
                if !found {
                    let m = self.ensure_assistant();
                    m.subagents.push(updated);
                }
            }
            StreamEvent::SubagentDone {
                id,
                role,
                status,
                elapsed_ms,
                tir_hops,
                summary,
            } => {
                let clean_role = sanitize_single_line(role);
                let clean_status = sanitize_single_line(status);
                let clean_summary = sanitize_terminal_text(summary);
                let updated_chip = SubagentChip {
                    id: id.clone(),
                    role: clean_role.clone(),
                    persona: String::new(),
                    prompt_preview: String::new(),
                    running: false,
                    status: clean_status.clone(),
                    step: 0,
                    max_steps: 0,
                    tool_calls: 0,
                    activity: clean_status.clone(),
                    elapsed_ms: *elapsed_ms,
                    tir_hops: *tir_hops,
                    summary: clean_summary.clone(),
                };
                // Toast notification only — does NOT set `turn_active`, preventing permanent input lockup.
                self.set_toast_status(format_subagent_chip(&updated_chip), Duration::from_secs(6));
                let mut found = false;
                if let Some(at) = self.message_with_subagent(id) {
                    let chips = &mut self.messages[at].subagents;
                    if let Some(existing) = chips.iter_mut().find(|c| c.id == *id) {
                        existing.role = clean_role;
                        existing.running = false;
                        existing.status = clean_status.clone();
                        existing.elapsed_ms = *elapsed_ms;
                        existing.tir_hops = *tir_hops;
                        existing.activity = clean_status;
                        existing.summary = clean_summary;
                        found = true;
                    }
                }
                if !found {
                    let m = self.ensure_assistant();
                    m.subagents.push(updated_chip);
                }
            }
            StreamEvent::CheckpointCreated {
                session_id,
                turn_id,
                tree_hash,
                label,
            } => {
                let clean_label = sanitize_single_line(label);
                self.latest_checkpoint = Some(LatestCheckpoint {
                    session_id: session_id.clone(),
                    turn_id: turn_id.clone(),
                    tree_hash: tree_hash.clone(),
                    label: clean_label.clone(),
                });
                let short_hash: String = tree_hash.chars().take(8).collect();
                let hint = if clean_label.trim().is_empty() {
                    format!("⟲ checkpoint {short_hash} · /undo restores checkpoint")
                } else {
                    format!("⟲ checkpoint {short_hash} ({clean_label}) · /undo restores checkpoint")
                };
                let m = self.ensure_assistant();
                m.push_tir(hint);
            }
            // What comes after it is a new reply, below the message it answers.
            StreamEvent::UserMessage { text } => self.push_user(text.clone()),
            StreamEvent::Error { message } => {
                self.stop_flow();
                self.drop_running_effects();
                self.last_event_at = None;
                self.phase_started = None;
                self.turn_active = false;
                self.live_status = None;
                self.live_status_expires = None;
                self.turn_started = None;
                // Keep the join handle until the producer actually exits.
                self.push_system(format!(
                    "⚠ Error: {}",
                    readable_stream_error(&sanitize_terminal_text(message))
                ));
            }
        }
    }

    pub(crate) fn upsert_sentinel_case(&mut self, mut case: SentinelCase) {
        case.title = sanitize_single_line(&case.title);
        case.summary = sanitize_terminal_text(&case.summary);
        case.proof = sanitize_single_line(&case.proof);
        if let Some(d) = case.diff.as_mut() {
            *d = sanitize_terminal_text(d);
        }
        if case.status.eq_ignore_ascii_case("open") {
            if let Some(existing) = self.open_sentinels.iter_mut().find(|c| c.id == case.id) {
                *existing = case;
            } else {
                self.open_sentinels.insert(0, case);
            }
        } else {
            self.open_sentinels.retain(|c| c.id != case.id);
        }
        if let Some(ActiveModal::SentinelDrawer { cases, selected }) = &mut self.modal {
            *cases = self.open_sentinels.clone();
            if cases.is_empty() {
                *selected = 0;
            } else if *selected >= cases.len() {
                *selected = cases.len() - 1;
            }
        }
    }

    /// Returns `(code_alert, ledger_alert, fleet_alert)` for the 3 compact Sentinel indicators.
    pub(crate) fn sentinel_domain_alerts(&self) -> (bool, bool, bool) {
        let mut code = false;
        let mut ledger = false;
        let mut fleet = false;
        for c in &self.open_sentinels {
            let src = c.source.to_ascii_lowercase();
            if src.contains("ledger") || src.contains("beancount") || src.contains("accounting") {
                ledger = true;
            } else if src.contains("fleet")
                || src.contains("systemd")
                || src.contains("tailscale")
                || src.contains("service")
            {
                fleet = true;
            } else {
                code = true;
            }
        }
        (code, ledger, fleet)
    }

    pub(crate) fn cancel_active_turn(&mut self, runtime: Option<&ModestyRuntime>) {
        self.stop_flow();
        let was_active = self.is_streaming() || !self.pending_queue.is_empty();
        self.drop_running_effects();
        if let (Some(rt), Some(sid)) = (runtime, self.session_id.as_deref()) {
            let _ = rt.cancel_active_turn(sid);
        }
        if let Some(h) = self.active_turn.take() {
            h.abort();
        }
        if matches!(self.modal, Some(ActiveModal::AskUser { .. })) {
            self.modal = None;
        }
        self.pending_queue.clear();
        self.pending_opened_at = None;
        self.pending_auto_confirm = false;
        self.turn_active = false;
        self.live_status = None;
        self.live_status_expires = None;
        self.turn_started = None;
        if was_active {
            self.push_system("■ Generation cancelled");
        }
    }

    pub(crate) fn reset_turn_state_for_session_change(&mut self) {
        self.stop_flow();
        self.ease.reset();
        self.mission = Default::default();
        self.clear_input();
        self.history.clear();
        self.pending_images.clear();
        self.next_paste_id = 1;
        self.dark.auto_panel = false;
        self.dark.docked = false;
        self.last_tok_s = 0.;
        self.dark.samples = Default::default();
        if let Some(h) = self.active_turn.take() {
            h.abort();
        }
        self.turn_active = false;
        self.live_status = None;
        self.live_status_expires = None;
        self.turn_started = None;
        self.pending_queue.clear();
        self.pending_opened_at = None;
        self.pending_auto_confirm = false;
        self.bg_confirm_kill = None;
        self.tir_hops.clear();
        self.kv_used = 0;
        self.rollbacks = 0;
        self.folds = 0;
        self.selection = None;
        self.session_subagents.clear();
        self.active_todos.clear();
        self.latest_checkpoint = None;
    }

    /// Apply a live `UpdateProgressEvent` from the background GitHub updater task.
    ///
    /// Returns `Some((check, force))` when `/update now` or `/update force` finished checking
    /// and should immediately proceed to download & install.
    pub(crate) fn apply_update_event(
        &mut self,
        ev: UpdateProgressEvent,
    ) -> Option<(GithubReleaseCheck, bool)> {
        let mut system_notice: Option<String> = None;
        let mut auto_trigger: Option<(GithubReleaseCheck, bool)> = None;

        let target: Option<&mut UpdateModalState> = match &mut self.modal {
            Some(ActiveModal::Update(upd)) => Some(upd.as_mut()),
            _ => self.update_last_state.as_mut(),
        };

        match ev {
            UpdateProgressEvent::Checking { repo } => {
                self.update_in_flight = true;
                if let Some(upd) = target {
                    upd.repo = repo.clone();
                    upd.phase = UpdatePhase::Checking;
                    upd.error = None;
                    upd.last_logged_download = None;
                    upd.push_log(format!("Checking github.com/{repo} for latest release…"));
                }
            }
            UpdateProgressEvent::Checked(check_box) => {
                let mut check = *check_box;
                check.release_name = sanitize_single_line(&check.release_name);
                check.release_notes = sanitize_terminal_text(&check.release_notes);
                if let Some(upd) = target {
                    let should_install = upd.auto_install
                        && (check.update_available || upd.force_install)
                        && check.asset.is_some();
                    let force = upd.force_install;
                    let desktop_summary = match (
                        check.desktop_binary_asset.as_ref(),
                        check.desktop_assets_archive.as_ref(),
                    ) {
                        (Some(b), Some(a)) => format!(" + desktop ({}, {})", b.name, a.name),
                        (Some(b), None) => format!(" + desktop ({})", b.name),
                        (None, Some(a)) => format!(" + desktop UI ({})", a.name),
                        (None, None) => String::new(),
                    };
                    upd.push_log(format!(
                        "Found {} ({}) · {}{}",
                        check.tag_name,
                        if check.update_available {
                            "update available"
                        } else {
                            "up to date"
                        },
                        check
                            .asset
                            .as_ref()
                            .map(|a| a.name.as_str())
                            .unwrap_or("no binary for this platform"),
                        desktop_summary,
                    ));
                    if should_install {
                        upd.auto_install = false;
                        upd.check = Some(check.clone());
                        upd.phase = UpdatePhase::Ready;
                        auto_trigger = Some((check, force));
                    } else {
                        self.update_in_flight = false;
                        if upd.auto_install && !check.update_available && !upd.force_install {
                            upd.push_log(format!(
                                "Already on latest build (v{}). Press [f] to force reinstall.",
                                check.current_version
                            ));
                        } else if upd.auto_install && check.asset.is_none() {
                            upd.push_log(format!(
                                "No prebuilt binary for {}-{} in {}.",
                                check.target_os, check.target_arch, check.tag_name
                            ));
                        }
                        upd.auto_install = false;
                        upd.check = Some(check);
                        upd.phase = UpdatePhase::Ready;
                    }
                } else {
                    self.update_in_flight = false;
                }
            }
            UpdateProgressEvent::Downloading {
                asset_name,
                downloaded_bytes,
                total_bytes,
            } => {
                self.update_in_flight = true;
                if let Some(upd) = target {
                    if upd.last_logged_download.as_deref() != Some(asset_name.as_str()) {
                        upd.last_logged_download = Some(asset_name.clone());
                        let size_note = total_bytes
                            .map(|b| format!(" ({:.1} MB)", b as f64 / (1024.0 * 1024.0)))
                            .unwrap_or_default();
                        upd.push_log(format!("Downloading {asset_name}{size_note}…"));
                    }
                    upd.phase = UpdatePhase::Downloading {
                        asset_name,
                        downloaded_bytes,
                        total_bytes,
                    };
                }
            }
            UpdateProgressEvent::Verifying { .. } => {
                self.update_in_flight = true;
                if let Some(upd) = target {
                    upd.phase = UpdatePhase::Verifying;
                    upd.push_log("Verifying SHA-256 checksum…");
                }
            }
            UpdateProgressEvent::Verified {
                sha256,
                matched_expected,
            } => {
                if let Some(upd) = target {
                    let short: String = sha256.chars().take(12).collect();
                    if matched_expected {
                        upd.push_log(format!("✓ SHA-256 verified against release ({short}…)"));
                    } else {
                        upd.push_log(format!("✓ SHA-256 computed ({short}…)"));
                    }
                }
            }
            UpdateProgressEvent::SmokeTesting => {
                self.update_in_flight = true;
                if let Some(upd) = target {
                    upd.phase = UpdatePhase::SmokeTesting;
                    upd.push_log("Running `--version` smoke test…");
                }
            }
            UpdateProgressEvent::Installing { dest_path } => {
                self.update_in_flight = true;
                if let Some(upd) = target {
                    upd.phase = UpdatePhase::Installing;
                    upd.push_log(format!(
                        "Swapping binary atomically → {}…",
                        dest_path.display()
                    ));
                }
            }
            UpdateProgressEvent::Completed(res_box) => {
                let res = *res_box;
                self.update_in_flight = false;
                let dest_disp = res.dest_path.display().to_string();
                let backup_disp = res.backup_path.display().to_string();
                let ver_out = sanitize_single_line(&res.installed_version_output);
                let tag = res.tag_name.clone();
                let mut desktop_parts: Vec<String> = Vec::new();
                if let Some(db) = res.desktop_binary.as_ref() {
                    desktop_parts.push(format!("desktop shell ({})", db.dest_path.display()));
                }
                if let Some(da) = res.desktop_assets.as_ref() {
                    desktop_parts.push(format!("desktop UI ({})", da.dest_dir.display()));
                }
                let desktop_suffix = if !desktop_parts.is_empty() {
                    format!(" + {}", desktop_parts.join(" + "))
                } else {
                    String::new()
                };
                if let Some(upd) = target {
                    upd.phase = UpdatePhase::Completed;
                    upd.error = None;
                    upd.push_log(format!("✓ Installed {tag} ({ver_out}) → {dest_disp}"));
                    upd.push_log(format!("  Backup saved at {backup_disp}"));
                    if let Some(db) = res.desktop_binary.as_ref() {
                        upd.push_log(format!(
                            "✓ Installed Desktop GUI ({}) → {}",
                            sanitize_single_line(&db.installed_version_output),
                            db.dest_path.display()
                        ));
                    }
                    if let Some(da) = res.desktop_assets.as_ref() {
                        upd.push_log(format!(
                            "✓ Installed Desktop UI assets → {}",
                            da.dest_dir.display()
                        ));
                    }
                    if let Some(note) = res.desktop_note.as_ref() {
                        upd.push_log(format!("· Desktop GUI: {note}"));
                    }
                    upd.result = Some(res);
                }
                system_notice = Some(format!(
                    "✓ Updated Modesty to {tag} ({ver_out}) at {dest_disp}{desktop_suffix} — press [R] in /update or restart Modesty to activate."
                ));
            }
            UpdateProgressEvent::Failed(raw_err) => {
                let clean = sanitize_single_line(&raw_err);
                self.update_in_flight = false;
                if let Some(upd) = target {
                    upd.phase = UpdatePhase::Failed;
                    upd.auto_install = false;
                    upd.error = Some(clean.clone());
                    upd.push_log(format!("✗ {clean}"));
                }
                system_notice = Some(format!("⚠ Modesty update failed: {clean}"));
            }
        }

        if let Some(msg) = system_notice {
            self.push_system(msg);
        }
        auto_trigger
    }

    pub(crate) fn insert_inline_pixel_status(
        &mut self,
        artifact_id: String,
        status: crate::artifacts::PixelStatus,
    ) {
        const MAX_INLINE_PIXELS: usize = 24;
        self.inline_pixel_lru.retain(|id| id != &artifact_id);
        self.inline_pixel_lru.push_back(artifact_id.clone());
        self.inline_pixels.insert(artifact_id, status);
        while self.inline_pixel_lru.len() > MAX_INLINE_PIXELS {
            if let Some(evicted) = self.inline_pixel_lru.pop_front() {
                self.inline_pixels.remove(&evicted);
            }
        }
    }

    pub(crate) fn apply_artifact_render_event(
        &mut self,
        ev: crate::artifacts::ArtifactRenderEvent,
    ) {
        let status = match ev.result {
            Ok(img) => crate::artifacts::PixelStatus::Ready(img),
            Err(err) => crate::artifacts::PixelStatus::Failed(err),
        };
        self.insert_inline_pixel_status(ev.artifact_id.clone(), status.clone());
        if let Some(ActiveModal::Artifacts(art)) = &mut self.modal {
            art.insert_pixel_status(ev.artifact_id, status);
        }
        let inline_busy = self
            .inline_pixels
            .values()
            .any(|s| matches!(s, crate::artifacts::PixelStatus::Loading));
        let modal_busy = match &self.modal {
            Some(ActiveModal::Artifacts(art)) => art
                .pixel_cache
                .values()
                .any(|s| matches!(s, crate::artifacts::PixelStatus::Loading)),
            _ => false,
        };
        self.artifact_rendering = inline_busy || modal_busy;
    }
}

pub(crate) fn cycle_thinking(cur: ThinkingLevel) -> ThinkingLevel {
    match cur {
        ThinkingLevel::Off => ThinkingLevel::Low,
        ThinkingLevel::Low => ThinkingLevel::Medium,
        ThinkingLevel::Medium => ThinkingLevel::High,
        ThinkingLevel::High => ThinkingLevel::Max,
        ThinkingLevel::Max => ThinkingLevel::Off,
    }
}

pub(crate) fn scrub_sentinel_case(
    runtime: &ModestyRuntime,
    mut case: SentinelCase,
) -> SentinelCase {
    case.title = sanitize_single_line(&runtime.scrub(&case.title));
    case.summary = sanitize_terminal_text(&runtime.scrub(&case.summary));
    case.proof = sanitize_single_line(&runtime.scrub(&case.proof));
    if let Some(d) = case.diff.as_mut() {
        *d = sanitize_terminal_text(&runtime.scrub(d));
    }
    case
}

pub(crate) fn scrub_stream_event(runtime: &ModestyRuntime, ev: StreamEvent) -> StreamEvent {
    match ev {
        StreamEvent::ToolCallPending { mut approval } => {
            approval.summary = runtime.scrub(&approval.summary);
            StreamEvent::ToolCallPending { approval }
        }
        StreamEvent::ToolCallHeartbeat {
            call_id,
            tool,
            detail,
            elapsed_ms,
            output_tail,
        } => StreamEvent::ToolCallHeartbeat {
            call_id,
            tool,
            detail: detail.map(|d| runtime.scrub(&d)),
            elapsed_ms,
            output_tail: runtime.scrub(&output_tail),
        },
        StreamEvent::ToolExecuted {
            tool,
            call_id,
            detail,
            outcome,
        } => StreamEvent::ToolExecuted {
            tool,
            call_id,
            detail: detail.map(|d| runtime.scrub(&d)),
            outcome,
        },
        other => other,
    }
}

pub(crate) async fn load_session_into_state(
    state: &mut AppState,
    runtime: &Arc<ModestyRuntime>,
    session_id: &str,
) {
    let Ok(scope) = runtime.resolve_scope(Some(session_id)).await else {
        state.push_system("Scope unavailable");
        return;
    };
    if !runtime
        .sessions
        .session_exists(session_id)
        .await
        .unwrap_or(false)
        || !workspace::leave(state, runtime).await
    {
        return;
    }
    state.reset_turn_state_for_session_change();
    state.session_id = Some(session_id.to_string());
    state.active_scope = scope;
    workspace::restore(state, runtime).await;
    state.active_todos = runtime
        .get_session_todos(session_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|mut t| {
            t.content = sanitize_single_line(&runtime.scrub(&t.content));
            t
        })
        .collect();
    state.session_subagents = runtime
        .list_subagents(Some(session_id))
        .await
        .into_iter()
        .map(|mut s| {
            s.last_activity = sanitize_single_line(&runtime.scrub(&s.last_activity));
            s.summary = sanitize_terminal_text(&runtime.scrub(&s.summary));
            s
        })
        .collect();
    let rt_cp = runtime.clone();
    let sid_cp = session_id.to_string();
    state.latest_checkpoint = tokio::task::spawn_blocking(move || {
        rt_cp.list_checkpoints(&sid_cp).ok().and_then(|cps| {
            cps.iter()
                .find(|c| !c.turn_id.starts_with("pre-restore-"))
                .or_else(|| cps.first())
                .cloned()
        })
    })
    .await
    .ok()
    .flatten()
    .map(|c| LatestCheckpoint {
        session_id: c.session_id,
        turn_id: c.turn_id,
        tree_hash: c.tree_hash,
        label: sanitize_single_line(&c.label),
    });
    state.messages.clear();
    state.scroll = 0;
    if let Ok(msgs) = runtime.sessions.get_messages(session_id).await {
        for m in msgs {
            match m.role.as_str() {
                "user" => {
                    let clean = sanitize_terminal_text(&m.content);
                    let char_count = clean.chars().count();
                    state.messages.push(Message {
                        role: Some(Role::User),
                        text: clean,
                        char_count,
                        created_at: None,
                        ..Default::default()
                    });
                }
                "assistant" => {
                    let attached_files = crate::artifacts::extract_attached_files_from_tool_calls(
                        m.tool_calls.as_ref(),
                    );
                    if m.content.trim().is_empty()
                        && m.reasoning_content
                            .as_deref()
                            .unwrap_or("")
                            .trim()
                            .is_empty()
                        && attached_files.is_empty()
                    {
                        continue;
                    }
                    let clean = sanitize_terminal_text(&m.content);
                    let revealed_chars = clean.chars().count();
                    let thinking = m.reasoning_content.map(|r| sanitize_terminal_text(&r));
                    let mut msg = Message {
                        role: Some(Role::Assistant),
                        text: clean,
                        char_count: revealed_chars,
                        thinking,
                        attached_files,
                        revealed_chars,
                        revealed_pos: revealed_chars as f32,
                        ..Default::default()
                    };
                    if let Some(hops) = m.tir_hops {
                        for hop in hops {
                            if let Some(bid) = hop.batch_id.as_deref().filter(|s| !s.is_empty()) {
                                let clean_bid = sanitize_single_line(bid);
                                msg.push_tir_batch_hop(
                                    &clean_bid,
                                    &hop.tool,
                                    hop.latency_ms,
                                    hop.ok,
                                    hop.execution_mode.as_deref(),
                                    hop.batch_wall_ms,
                                );
                            } else {
                                let mark = if hop.ok { "⚡" } else { "⚠" };
                                let clean_tool = sanitize_single_line(&hop.tool);
                                msg.push_tir(format!(
                                    "{mark} {clean_tool} ({:.1}ms)",
                                    hop.latency_ms
                                ));
                            }
                        }
                    }
                    state.dark.docked = true;
                    state.messages.push(msg);
                }
                _ => {}
            }
        }
        state.enforce_message_cap();
        crate::artifacts::queue_inline_artifact_renders(state);
    }
}

pub(crate) async fn persist_model_thinking(runtime: &Arc<ModestyRuntime>) {
    let mut in_use = runtime.config.clone();
    runtime.keep_model_in(&mut in_use).await;
    let model = in_use.model;
    let thinking_level = runtime.active_thinking_level().await;
    let cfg_path = runtime.config.config_file_path();
    let _ = tokio::task::spawn_blocking(move || {
        // Never overwrite an unreadable config with defaults.
        let Ok(mut cfg) = ModestyConfig::load(Some(&cfg_path)) else {
            return;
        };
        cfg.model = model;
        cfg.thinking_level = thinking_level;
        let _ = cfg.save_to(&cfg_path);
    })
    .await;
}

/// Turn a model transport error into one readable sentence.
///
/// Providers answer failures with a JSON body, so the raw error reads as
/// `local-openai returned HTTP 503: {"error": {"message": "..."}}`. This keeps
/// the provider, the status and the provider's own message, drops the JSON
/// wrapping, and adds a next step when the server is simply not answering.
/// Anything that is not in that shape is returned unchanged.
pub(crate) fn readable_stream_error(raw: &str) -> String {
    const MARK: &str = " returned HTTP ";
    let Some(at) = raw.find(MARK) else {
        return raw.to_string();
    };
    let provider = &raw[..at];
    let rest = &raw[at + MARK.len()..];
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let Ok(status) = rest[..digits].parse::<u16>() else {
        return raw.to_string();
    };
    let Some((_, body)) = rest.split_once(": ") else {
        return raw.to_string();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(body.trim()) else {
        return raw.to_string();
    };
    let detail = [
        json.pointer("/error/message"),
        json.pointer("/error"),
        json.pointer("/message"),
        json.pointer("/detail"),
    ]
    .into_iter()
    .flatten()
    .find_map(|v| v.as_str())
    .map(str::trim)
    .filter(|d| !d.is_empty());
    let Some(detail) = detail else {
        return raw.to_string();
    };
    let overflow = if rest[digits..].starts_with(" (context overflow)") {
        ", context overflow"
    } else {
        ""
    };
    let mut out = format!("{provider} answered HTTP {status}{overflow}: {detail}");
    if matches!(status, 502..=504) {
        out.push_str("\nThe model server is not answering. Send again once it is back.");
    }
    out
}
