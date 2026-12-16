use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use serde_json::{json, Value};
use tokio::sync::{mpsc::UnboundedSender, Mutex};
use uuid::Uuid;

use modesty_effects::{EffectDecision, EffectOutcome, EffectRequest, HookEvent, PendingApproval};
use modesty_rsi::{TirHopRecord, TurnTrace};
use modesty_secrets::SecretRedactor;

use crate::checkpoints::CheckpointInfo;
use crate::config::{ModestyConfig, ThinkingLevel};
use crate::decision::TurnRouteVerdict;
use crate::events::StreamEvent;
use crate::history::{
    clean_generated_session_title, compact_intra_turn_messages, compact_messages_on_overflow,
    estimate_messages_tokens, sanitize_tool_call_history, strip_completed_turns_ephemera,
    EmptyRetryDirective, EmptyRetryTracker, ToolLoopGuard, MAX_CONSECUTIVE_EMPTY_RETRIES,
    MAX_TOTAL_EMPTY_RETRIES_PER_TURN,
};
use crate::llm::{
    is_context_overflow_error, is_retryable_transient_error, BasaltRequestOptions, ToolCall,
};
use crate::memory::offload_large_tool_output;
use crate::parallel_tools::{self, BatchCallDescriptor, CallSlotOutcome, ToolMutability};
use crate::scopes::{
    enforce_scope_for_effect, enforce_scope_path_for_def, extract_diff_target_paths,
    should_record_rsi_for_scope, VerificationMode, VerificationProfile,
};
use crate::sentinel::is_verification_tir_hop;
use crate::store::ChatMessage;
use crate::tool_adapt;

/// Scale intra-turn compaction trigger to 82% of the active context window (e.g. ~215K on
/// 256K Barbatos instead of a hardcoded 180K), clamped safely to `[16_000, 1_000_000]`.
pub(crate) fn effective_compact_threshold(context_window: usize) -> usize {
    let ctx = if context_window >= 16_384 {
        context_window
    } else {
        262_144
    };
    ctx.saturating_mul(82)
        .saturating_div(100)
        .clamp(16_000, 1_000_000)
}

/// Adaptive per-round reasoning token budget for local TIR (`ThinkingLevel::High`):
/// - Short direct questions on round 0 cap at `min(base, 3072)` to avoid over-thinking simple
///   lookups.
/// - Deeper tool follow-up rounds (`round >= 2`) cap at `min(base, 6144)` since Barbatos
///   preserves intra-turn `<think>` across rounds.
/// - Leaves `Off`/`Low`/`Medium`/`Max` and active `/plan` or `/goal` turns untouched.
/// - Disable with `MODESTY_ADAPTIVE_REASONING_BUDGET=0`.
pub(crate) fn adaptive_reasoning_budget_cap(
    base_cap: u32,
    thinking: ThinkingLevel,
    round: usize,
    prompt: &str,
    prior_has_tool_activity: bool,
    has_active_goal_or_plan: bool,
) -> Option<u32> {
    adaptive_reasoning_budget_cap_with(
        base_cap,
        thinking,
        round,
        prompt,
        prior_has_tool_activity,
        has_active_goal_or_plan,
        adaptive_reasoning_budget_disabled(),
    )
}

/// Reads the `MODESTY_ADAPTIVE_REASONING_BUDGET` kill switch (0/false/off disable the cap).
pub(crate) fn adaptive_reasoning_budget_disabled() -> bool {
    std::env::var("MODESTY_ADAPTIVE_REASONING_BUDGET")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
        })
}

/// Pure form of [`adaptive_reasoning_budget_cap`] with the environment kill switch passed in,
/// so offline contract tests never mutate process-global env vars.
pub(crate) fn adaptive_reasoning_budget_cap_with(
    base_cap: u32,
    thinking: ThinkingLevel,
    round: usize,
    prompt: &str,
    prior_has_tool_activity: bool,
    has_active_goal_or_plan: bool,
    disabled: bool,
) -> Option<u32> {
    if thinking != ThinkingLevel::High || has_active_goal_or_plan {
        return None;
    }
    if disabled {
        return None;
    }
    let effective_base = if base_cap > 0 {
        base_cap
    } else {
        crate::config::DEFAULT_REASONING_BUDGET_TOKENS
    };
    if round == 0 && !prior_has_tool_activity {
        let trimmed = prompt.trim();
        let looks_complex = trimmed.len() >= 160
            || trimmed.contains("```")
            || trimmed.contains('\n')
            || trimmed.contains('/')
            || trimmed.contains(".rs")
            || trimmed.contains(".py")
            || trimmed.contains(".ts")
            || trimmed.contains(".swift")
            || trimmed.contains(".kt");
        if !looks_complex {
            return Some(effective_base.min(3072));
        }
    }
    if round >= 2 {
        return Some(effective_base.min(6144));
    }
    None
}

/// Modesty's single-shot intra-turn TIR routing reminder.
///
/// Barbatos owns interception: it returns authorized read results inside the same model turn and
/// dedups overlapping TIR schemas. Modesty's only contract here is to nudge *once* per turn, only
/// for TIR-capable profiles, only before any native hop has been observed, and only after enough
/// interception-eligible outer calls accumulated. `pending_nudge_present` keeps a second nudge
/// from queuing while one is already waiting to be delivered.
pub(crate) fn should_emit_tir_bypass_nudge(
    is_tir_model: bool,
    nudge_already_sent: bool,
    native_tir_hops: usize,
    bypass_candidates: u32,
    pending_nudge_present: bool,
) -> bool {
    is_tir_model
        && !nudge_already_sent
        && native_tir_hops == 0
        && bypass_candidates >= 4
        && !pending_nudge_present
}

/// True when an empty completion is actually Barbatos reporting that it exhausted the native TIR
/// hop budget. In that case Modesty must not launch an empty-response retry: the engine already
/// owns the budget, and a retry would duplicate the intervention.
pub(crate) fn tir_cap_reached(
    empty_reply: bool,
    is_tir_model: bool,
    hops: &[TirHopRecord],
    reasoning: &str,
) -> bool {
    if !empty_reply || !is_tir_model {
        return false;
    }
    let capped_hop = hops.iter().any(|h| {
        !h.ok
            && h.latency_ms == 0.0
            && (empty_reply
                || h.summary.to_ascii_lowercase().contains("cap")
                || h.summary.to_ascii_lowercase().contains("limit")
                || h.summary.to_ascii_lowercase().contains("budget"))
    });
    capped_hop || reasoning.contains("maximum TIR calls reached")
}

use super::{
    annotate_plugin_tool_read_only, extract_file_attach_path, resolve_plugin_call_target,
    wait_turn_cancelled, ModestyRuntime,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum VerifyStateUpdate {
    Mutated(Vec<String>),
    VerifyPassed,
    VerifyFailed,
}

#[derive(Debug, Default)]
pub(crate) struct TurnVerifyTracker {
    pub mutated_paths: Vec<String>,
    pub mutations_since_verify: usize,
    pub last_verify_failed: bool,
    pub created_deliverables: Vec<String>,
    pub attached_paths: std::collections::HashSet<String>,
    pub auto_verify_nudges_used: u8,
    pub auto_repair_nudges_used: u8,
    pub critic_nudges_used: u8,
    pub saw_python_calc: bool,
}

impl TurnVerifyTracker {
    pub fn record_mutation(&mut self, paths: &[String], is_write_file: bool) {
        self.mutations_since_verify = self.mutations_since_verify.saturating_add(1);
        self.last_verify_failed = false;
        for p in paths {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !self.mutated_paths.iter().any(|x| x == trimmed) {
                self.mutated_paths.push(trimmed.to_string());
            }
            if is_write_file
                && is_deliverable_path(trimmed)
                && !self.created_deliverables.iter().any(|x| x == trimmed)
            {
                self.created_deliverables.push(trimmed.to_string());
            }
        }
    }

    pub fn record_attach(&mut self, path: &str) {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            self.attached_paths.insert(trimmed.to_string());
            if let Some(name) = std::path::Path::new(trimmed)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
            {
                self.attached_paths.insert(name);
            }
        }
    }

    pub fn record_verify_outcome(&mut self, passed: bool) {
        if passed {
            self.mutations_since_verify = 0;
            self.last_verify_failed = false;
        } else {
            self.last_verify_failed = true;
        }
    }

    pub fn record_tir_hops(&mut self, hops: &[TirHopRecord], scope_name: &str) -> Option<bool> {
        let is_accounting = scope_name.eq_ignore_ascii_case("accounting");
        let mut last_result: Option<bool> = None;
        for hop in hops {
            let tool = hop.tool.trim().to_ascii_lowercase();
            if tool == "python_calc" && hop.ok {
                self.saw_python_calc = true;
            }
            let counts_as_verify = is_verification_tir_hop(hop)
                || (is_accounting && matches!(tool.as_str(), "python_calc" | "tax_lookup"));
            if counts_as_verify {
                self.record_verify_outcome(hop.ok);
                last_result = Some(hop.ok);
            }
        }
        last_result
    }

    pub fn unattached_deliverables(&self) -> Vec<String> {
        self.created_deliverables
            .iter()
            .filter(|p| {
                if self.attached_paths.contains(p.as_str()) {
                    return false;
                }
                let fname = std::path::Path::new(p)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string());
                !fname.is_some_and(|n| self.attached_paths.contains(&n))
            })
            .cloned()
            .collect()
    }

    /// Decide whether the bounded in-turn verification/repair/deliverable gate should fire.
    /// Guarantees at most 1 verify nudge and at most `max_repair_rounds.min(1)` repair nudge per turn.
    pub fn next_gate_nudge(
        &mut self,
        profile: &VerificationProfile,
        route_fast_direct: bool,
        scope_name: &str,
    ) -> Option<(&'static str, String)> {
        if route_fast_direct || profile.mode == VerificationMode::Off {
            return None;
        }
        // 1. Bounded repair round if a verification check failed after a mutation (max 1).
        let repair_cap = profile.max_repair_rounds.min(1);
        if profile.mode == VerificationMode::EnforceAfterMutation
            && self.last_verify_failed
            && self.auto_repair_nudges_used < repair_cap
        {
            self.auto_repair_nudges_used = self.auto_repair_nudges_used.saturating_add(1);
            return Some((
                "verification_repaired",
                "[Harness verification gate: your last verification check failed. Spend at most one focused repair pass to fix the root cause and re-run the check; if it still fails, stop and report the exact failure transparently.]".to_string(),
            ));
        }
        // 2. Bounded post-mutation verification nudge (max 1 per turn).
        if profile.mode == VerificationMode::EnforceAfterMutation
            && self.mutations_since_verify > 0
            && self.auto_verify_nudges_used == 0
        {
            self.auto_verify_nudges_used = 1;
            let touched = if self.mutated_paths.is_empty() {
                "workspace files".to_string()
            } else {
                self.mutated_paths
                    .iter()
                    .take(6)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let hint = if scope_name.eq_ignore_ascii_case("accounting") {
                "re-verify totals/tie-out with `python_calc` (must tie at $0.00 or flag explicitly) and ensure outputs remain draft-tier"
            } else if !profile.required_verify_tools.is_empty() {
                "run the relevant test, syntax, or build check (e.g. `sandbox_test`, `cargo check`/`cargo test`, `pytest`, `node --check`)"
            } else {
                "verify your edits with concrete tool evidence"
            };
            return Some((
                "verification_nudged",
                format!(
                    "[Harness verification gate: before finalizing, you modified {touched} without a passing verification check afterward. Please {hint} now, or explicitly disclose what could not be verified and why.]"
                ),
            ));
        }
        // 3. Deliverable attachment reminder (shares the 1-nudge cap).
        if profile.check_deliverable_attach && self.auto_verify_nudges_used == 0 {
            let missing = self.unattached_deliverables();
            if !missing.is_empty() {
                self.auto_verify_nudges_used = 1;
                let list = missing.into_iter().take(4).collect::<Vec<_>>().join(", ");
                return Some((
                    "deliverable_attach_nudged",
                    format!(
                        "[Harness check: you created deliverable file(s) ({list}) without calling `file_attach`. Call `file_attach` now if the user should see or keep them, or finish concisely if they are intermediate scratch files.]"
                    ),
                ));
            }
        }
        None
    }

    /// Epistemic honesty gate (zero-LLM deterministic check) verifying correspondence between
    /// claims in the candidate reply and tool evidence observed during this turn:
    /// 1. Unbacked verification claims when no verification tool passed.
    /// 2. Silent tool-error glossing when unresolved tool failures exist without disclosure.
    /// 3. Accounting mental-math guard when multi-figure dollar totals appear without `python_calc`.
    ///
    /// Shares the hard `auto_verify_nudges_used <= 1` cap so a turn can never loop.
    pub fn next_epistemic_nudge(
        &mut self,
        profile: &VerificationProfile,
        route_fast_direct: bool,
        scope_name: &str,
        reply_text: &str,
        saw_verify_cmd: bool,
        unresolved_failed_tools: &[String],
    ) -> Option<(&'static str, String)> {
        if route_fast_direct
            || profile.mode != VerificationMode::EnforceAfterMutation
            || self.auto_verify_nudges_used > 0
        {
            return None;
        }
        let lower = reply_text.to_ascii_lowercase();

        // 1. Unbacked verification claims (never trust prose claims of passing tests/tie-outs).
        if !saw_verify_cmd && claims_unbacked_verification(&lower) {
            self.auto_verify_nudges_used = 1;
            return Some((
                "unbacked_verify_claim",
                "[Harness epistemic check: your draft reply claims tests, builds, or tie-out verification passed, but no passing verification tool ran during this turn. Run the actual verification check now, or remove the unbacked claim and explicitly disclose what was not verified.]".to_string(),
            ));
        }

        // 2. Unresolved tool failures silently glossed over.
        if !unresolved_failed_tools.is_empty() && !reply_discloses_error(&lower) {
            self.auto_verify_nudges_used = 1;
            let list = unresolved_failed_tools
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Some((
                "silent_error_gloss",
                format!(
                    "[Harness epistemic check: tool(s) ({list}) failed during this turn without recovery, yet your draft reply does not mention any failure or caveat. Either resolve the error now or honestly disclose what failed and what remains open.]"
                ),
            ));
        }

        // 3. Accounting mental-math guard: require `python_calc` for multi-figure dollar totals.
        if scope_name.eq_ignore_ascii_case("accounting")
            && profile.mode == VerificationMode::EnforceAfterMutation
            && !self.saw_python_calc
            && looks_like_uncomputed_accounting_totals(reply_text, &lower)
        {
            self.auto_verify_nudges_used = 1;
            return Some((
                "accounting_uncomputed_math",
                "[Harness accounting check: your draft reply presents calculated dollar totals or reconciliations without calling `python_calc` during this turn. Recompute and verify the arithmetic with `python_calc` (must tie at $0.00 or flag explicitly) before finalizing.]".to_string(),
            ));
        }

        None
    }
}

pub(crate) fn claims_unbacked_verification(lower: &str) -> bool {
    const HEDGES: &[&str] = &[
        "not verified",
        "unverified",
        "did not run",
        "didn't run",
        "could not verify",
        "unable to verify",
        "not tested",
        "untested",
        "without running",
    ];
    if HEDGES.iter().any(|h| lower.contains(h)) {
        return false;
    }
    const CLAIMS: &[&str] = &[
        "all tests pass",
        "all tests passed",
        "tests pass cleanly",
        "tests passed cleanly",
        "cargo test passed",
        "pytest passed",
        "node --check passed",
        "compiles cleanly",
        "build succeeded",
        "verified pass",
        "ties at $0.00",
        "ties to $0.00",
        "reconciles to $0.00",
    ];
    CLAIMS.iter().any(|c| lower.contains(c))
}

pub(crate) fn reply_discloses_error(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "error",
        "fail",
        "failed",
        "failing",
        "could not",
        "couldn't",
        "unable to",
        "blocked",
        "denied",
        "timeout",
        "timed out",
        "warning",
        "caveat",
        "unverified",
        "missing",
        "not found",
        "issue",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

pub(crate) fn looks_like_uncomputed_accounting_totals(raw: &str, lower: &str) -> bool {
    const SUMMARY_WORDS: &[&str] = &[
        "total",
        "subtotal",
        "net ",
        "balance",
        "difference",
        "variance",
        "reconcil",
        "tie-out",
        "tie out",
        "tax due",
        "941",
        "sum ",
    ];
    if !SUMMARY_WORDS.iter().any(|w| lower.contains(w)) {
        return false;
    }
    // Count distinct dollar-formatted numbers (`$<digit>`).
    let bytes = raw.as_bytes();
    let mut dollar_nums = 0usize;
    for i in 0..bytes.len().saturating_sub(1) {
        if bytes[i] == b'$' && bytes[i + 1].is_ascii_digit() {
            dollar_nums += 1;
            if dollar_nums >= 3 {
                return true;
            }
        }
    }
    false
}

/// Fast zero-allocation detector for shell commands that likely mutate workspace files
/// outside `edit_file`/`write_file`/`apply_verified_diff`.
pub(crate) fn is_likely_mutating_shell_cmd(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    if lower.is_empty() || is_verification_command(&lower) {
        return false;
    }
    const PATTERNS: &[&str] = &[
        "sed -i",
        "git apply",
        "patch ",
        "tee ",
        "set-content",
        "add-content",
        "out-file",
        "cargo fix",
        "rustfmt",
        " > ",
        " >> ",
        "mv ",
        "cp ",
        "rm ",
        "touch ",
    ];
    if PATTERNS.iter().any(|p| lower.contains(p)) {
        return true;
    }
    (lower.contains("python") || lower.contains("node -e"))
        && (lower.contains("write_text")
            || lower.contains("write_bytes")
            || lower.contains("writefilesync")
            || lower.contains(".write("))
}

/// Pure classifier: does this shell command run a real repo verification gate?
///
/// Superset of [`crate::scopes::is_verification_command`]: also recognizes the
/// repo-local verification scripts (`ci_local.py`, `verify_desktop.py`,
/// `desktop/check.mjs`) and a few gates the scope-level classifier omits
/// (`cargo fmt`, `cargo kani`, `bash -n`, `sh -n`, `tlc`, `swift test`).
/// Reads (`ls`, `cat`, `git status`), echoes, and `--help`/`--version` flags are rejected.
fn is_verification_command(cmd: &str) -> bool {
    if crate::scopes::is_verification_command(cmd) {
        return true;
    }
    // Repo-local verification scripts, invoked bare, via `./`, or through an
    // interpreter: `python3 scripts/ci_local.py`, `node desktop/check.mjs`.
    let is_verify_script = |token: &str| {
        let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
        base == "ci_local.py" || base == "verify_desktop.py" || base == "check.mjs"
    };
    cmd.to_ascii_lowercase()
        .split([';', '&', '|', '\n'])
        .any(|segment| {
            let mut words = segment.split_whitespace();
            let Some(first) = words.next() else {
                return false;
            };
            if is_verify_script(first) {
                return true;
            }
            // Interpreter-prefixed repo scripts: `python3 scripts/ci_local.py`.
            if matches!(first, "python" | "python3" | "node") {
                if let Some(second) = words.next() {
                    if is_verify_script(second) {
                        return true;
                    }
                }
            }
            // Gates the scope-level classifier does not cover.
            match first {
                "cargo" => matches!(words.next(), Some("fmt" | "kani")),
                "bash" | "sh" => words.next() == Some("-n"),
                "tlc" => true,
                "swift" => words.next() == Some("test"),
                _ => false,
            }
        })
}

/// Pure classifier: does a mutation target require verification?
///
/// Code, UI, build, and config files (`.rs`, `.js`, `.css`, `.html`, `.py`, `.toml`, ...)
/// are verifiable; plain notes/markdown/scratch prose (`.md`, `.txt`, `.log`, `.csv`,
/// `.jsonl`) are not, so writing them does not false-fire `unverified_mutation`.
/// A missing or unparseable path fails safe to `true` (unknown targets still demand verification).
fn is_verifiable_code_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return true; // fail-safe: no path -> still demand verification
    }
    let lower = trimmed.to_ascii_lowercase();
    let file_name = lower.rsplit(['/', '\\']).next().unwrap_or(lower.as_str());
    match file_name.rsplit_once('.').map(|(_, ext)| ext) {
        // Plain notes / scratch prose never needs compile-or-test verification.
        Some("md" | "txt" | "log" | "csv" | "jsonl") => false,
        // Code, UI, build, and config files (and extensionless or unrecognized paths) are verifiable.
        _ => true,
    }
}

fn is_deliverable_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    [
        ".html", ".htm", ".pdf", ".svg", ".png", ".jpg", ".jpeg", ".csv", ".xlsx", ".docx",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

impl ModestyRuntime {
    pub async fn run_turn(
        &self,
        session_id: &str,
        user_text: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_with_images(session_id, user_text, None, tx)
            .await
    }

    pub async fn run_turn_with_images(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_with_overrides(session_id, user_text, images, None, None, tx)
            .await
    }

    /// Run a turn with optional per-turn model and thinking-level overrides so concurrent
    /// sessions cannot clobber each other's model selection through global runtime state.
    pub async fn run_turn_with_overrides(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        model_override: Option<String>,
        thinking_override: Option<ThinkingLevel>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let (_turn_lock, _active_guard, cancel_rx) = self.acquire_session_turn(session_id).await;
        let images_filtered = images.filter(|v| !v.is_empty());
        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: user_text.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: images_filtered.clone(),
            tir_hops: None,
        };
        self.sessions.append_message(session_id, &user_msg).await?;
        self.run_rounds(
            session_id,
            user_text,
            false,
            tx,
            images_filtered,
            cancel_rx,
            model_override,
            thinking_override,
        )
        .await
    }

    /// Run a turn with per-turn auto-approval enabled (e.g. for Telegram).
    /// Hard-deny safety patterns (`EffectDecision::Deny`) are STILL always enforced.
    pub async fn run_turn_auto(
        &self,
        session_id: &str,
        user_text: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        self.run_turn_auto_with_images(session_id, user_text, None, tx)
            .await
    }

    /// Run a turn with per-turn auto-approval enabled and optional image attachments
    /// (OpenAI-style data URLs). Hard-deny safety patterns STILL always enforced.
    pub async fn run_turn_auto_with_images(
        &self,
        session_id: &str,
        user_text: &str,
        images: Option<Vec<String>>,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let (_turn_lock, _active_guard, cancel_rx) = self.acquire_session_turn(session_id).await;
        let images_filtered = images.filter(|v| !v.is_empty());
        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: user_text.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: images_filtered.clone(),
            tir_hops: None,
        };
        self.sessions.append_message(session_id, &user_msg).await?;
        self.run_rounds(
            session_id,
            user_text,
            true,
            tx,
            images_filtered,
            cancel_rx,
            None,
            None,
        )
        .await
    }

    pub async fn continue_turn(
        &self,
        session_id: &str,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnTrace> {
        let (_turn_lock, _active_guard, cancel_rx) = self.acquire_session_turn(session_id).await;
        self.run_rounds(
            session_id,
            "[continued after approval]",
            false,
            tx,
            None,
            cancel_rx,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_rounds(
        &self,
        session_id: &str,
        prompt_label: &str,
        force_auto: bool,
        tx: UnboundedSender<StreamEvent>,
        images: Option<Vec<String>>,
        mut cancel_rx: tokio::sync::watch::Receiver<bool>,
        model_override: Option<String>,
        thinking_override: Option<ThinkingLevel>,
    ) -> Result<TurnTrace> {
        if let Some(reply) = self.slash_command_pre_async(session_id, prompt_label).await {
            let assistant_msg = ChatMessage {
                role: "assistant".to_string(),
                content: reply.clone(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            };
            let _ = self
                .sessions
                .append_message(session_id, &assistant_msg)
                .await;
            let _ = tx.send(StreamEvent::ContentDelta {
                text: reply.clone(),
            });
            let trace = TurnTrace {
                id: Uuid::new_v4().to_string(),
                ts: Utc::now().to_rfc3339(),
                session_id: session_id.to_string(),
                model: "slash-command".to_string(),
                prompt_preview: prompt_label.chars().take(120).collect(),
                response_preview: reply.chars().take(120).collect(),
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_prompt_tokens: 0,
                reasoning_tokens: 0,
                decode_tok_s: 0.0,
                tir_hops: Vec::new(),
                kv_rollbacks: 0,
                kv_tokens_reclaimed: 0,
                kv_folds: 0,
                kv_tokens_saved: 0,
                outer_kv_tokens_saved: 0,
                client_tool_calls: 0,
                tir_bypass_candidates: Some(0),
                verified_diff_applied: false,
                user_feedback: None,
                anomaly_tags: Vec::new(),
                outcome_status: "success".to_string(),
                ..Default::default()
            };
            let _ = tx.send(StreamEvent::Done {
                trace: trace.clone(),
            });
            return Ok(trace);
        }
        let active_scope = self.resolve_scope(Some(session_id)).await?;
        let scope_name = active_scope.as_ref().map(|s| s.name.clone());
        let mut active_model = match model_override.as_ref() {
            Some(m) if !m.trim().is_empty() => m.trim().to_string(),
            _ => self.active_model().await,
        };
        let mut active_thinking = match thinking_override {
            Some(lvl) => lvl,
            None => self.active_thinking_level().await,
        };
        let mut history = self.sessions.get_messages(session_id).await?;
        let _ = sanitize_tool_call_history(&mut history);
        // Count prior messages excluding the newly appended current user turn so the decision
        // router sees the real conversation depth (fixes multi-turn follow-up misrouting).
        let prior_history_len = history.len().saturating_sub(1);
        let prior_has_tool_activity = history
            .iter()
            .take(prior_history_len)
            .any(|m| m.role == "tool" || m.tool_calls.is_some());

        // Consumer 4: Vision-inspect fast path + optional calibrated Qwen4 turn router.
        // Direct vision inspection prompts (e.g. "What's this?", "Describe this", or bare photo)
        // turn thinking off immediately so iOS/desktop get snappy answers without multi-second
        // `<think>` blocks; other short text/image prompts consult the decision router and fail
        // safe upward on abstention.
        let has_images = images.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
        let mut route_fast_direct = false;
        let mut phatic_fast_path = false;
        let mut vision_fast_path = false;
        if model_override.is_none()
            && thinking_override.is_none()
            && active_model.eq_ignore_ascii_case("qwen4-35b-a3b")
            && prompt_label != "[continued after approval]"
        {
            let clean_prompt = strip_attached_image_markers(prompt_label);
            if has_images && is_direct_vision_inspect_prompt(&clean_prompt) {
                // Keep `active_model = qwen4-35b-a3b` with `ThinkingLevel::Off`, `disable_tir = true`,
                // and empty `tools` so Qwen4 answers directly from its native GPU vision tower in a
                // single ~300ms round (cached in its own Barbatos prefix_snap slot) and can never
                // waste seconds/minutes spawning outer `terminal`/PIL scripts on the uploaded file.
                tracing::info!(
                    session_id,
                    "vision inspect fast path -> qwen4-35b-a3b (thinking=none, tools=off, native vision)"
                );
                active_thinking = ThinkingLevel::Off;
                vision_fast_path = true;
            } else if !has_images
                && !prior_has_tool_activity
                && active_thinking != ThinkingLevel::Off
                && !phatic_fast_path_disabled()
                && is_trivial_greeting_or_phatic(&clean_prompt)
            {
                // Keep `active_model = qwen4-35b-a3b` and thinking enabled (`Low`, budget=96):
                // preserves 100% of Barbatos's 11K KV prefix cache while a compact tail note
                // suppresses spurious `loop_track`/`load_skill` calls and keeps `<think>` tiny.
                tracing::info!(
                    session_id,
                    "phatic greeting fast path -> qwen4-35b-a3b (thinking=low, reasoning_budget=96, prefix-cached)"
                );
                active_thinking = ThinkingLevel::Low;
                phatic_fast_path = true;
            } else if self.config.decision_routing_enabled
                && self.decision.is_enabled()
                // Never downgrade an active multi-turn tool/coding session to `qwen4-35b-a3b-fast`
                // on a short follow-up prompt (e.g. "fix that", "run it again").
                && !prior_has_tool_activity
            {
                if let Some((TurnRouteVerdict::FastDirect, decision_id)) = self
                    .decision
                    .route_turn(&clean_prompt, has_images, prior_history_len, session_id)
                    .await
                {
                    tracing::info!(
                        session_id,
                        decision_id = %decision_id,
                        has_images,
                        prior_history_len,
                        "decision router selected fast_direct -> qwen4-35b-a3b-fast (thinking=none)"
                    );
                    active_model = "qwen4-35b-a3b-fast".to_string();
                    active_thinking = ThinkingLevel::Off;
                    route_fast_direct = true;
                }
            }
        }
        let model_profile = self.basalt.model_profile(&active_model);
        let prompt_open_loops = if self.config.extension_controls.proactivity_enabled {
            let _ = self.sessions.expire_stale_open_loops().await;
            self.sessions
                .list_open_loops_for_prompt(
                    active_scope
                        .as_ref()
                        .map(|s| s.name.as_str())
                        .unwrap_or("default"),
                    active_scope.as_ref().is_some_and(|s| s.no_rsi_export),
                    3,
                )
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let has_active_plan = self.load_plan(session_id).is_some();
        let has_active_goal = self.load_goal().is_some_and(|g| g.status == "active");
        let tools = if vision_fast_path {
            std::borrow::Cow::Owned(Vec::new())
        } else {
            self.turn_tool_specs_for_profile(
                active_scope.as_ref(),
                has_active_plan,
                has_active_goal,
                !prompt_open_loops.is_empty(),
                &model_profile,
            )
            .await
        };
        let basalt_opts = BasaltRequestOptions {
            scope: scope_name.clone(),
            session_header: Some(session_id.to_string()),
            temperature: None,
            disable_tir: vision_fast_path,
            reasoning_budget_tokens_override: if phatic_fast_path { Some(96) } else { None },
            ..BasaltRequestOptions::default()
        };
        // Keep message 0 deterministic across turns of a session to protect Basalt's prefix KV
        // cache. Dynamic Active Goal, Active Plan, and mid-session MEMORY.md deltas are injected
        // as a compact tail context note right before the current user turn instead of mutating
        // message 0.
        let (frozen_sys_prompt, memory_delta) = self
            .session_system_prompt_and_memory_delta_for_profile(
                session_id,
                active_scope.as_ref(),
                &model_profile,
            )
            .await;
        let tail_open_loops: &[crate::store::OpenLoop] = if phatic_fast_path || vision_fast_path {
            &[]
        } else {
            &prompt_open_loops
        };
        let mut dynamic_tail_note = self.build_dynamic_tail_context_with_loops(
            session_id,
            memory_delta.as_deref(),
            model_profile.is_tir,
            tail_open_loops,
        );
        if phatic_fast_path {
            const PHATIC_NOTE: &str =
                "[Conversational greeting — reply briefly and naturally without calling tools.]";
            dynamic_tail_note = Some(match dynamic_tail_note {
                Some(existing) => format!("{existing}\n\n{PHATIC_NOTE}"),
                None => PHATIC_NOTE.to_string(),
            });
        } else if vision_fast_path {
            const VISION_NOTE: &str = "[Direct visual inspection — the image is already attached to your native vision input. Describe or answer directly from what you see without calling terminal, python, or external vision tools.]";
            dynamic_tail_note = Some(match dynamic_tail_note {
                Some(existing) => format!("{existing}\n\n{VISION_NOTE}"),
                None => VISION_NOTE.to_string(),
            });
        }
        let outer_kv_tokens_saved = strip_completed_turns_ephemera(&mut history);
        let insert_idx =
            if !history.is_empty() && history.last().map(|m| m.role.as_str()) == Some("user") {
                history.len() - 1
            } else {
                history.len()
            };
        let pinned_tail_notes = self.resolve_pinned_tail_notes(
            session_id,
            history.len(),
            insert_idx,
            dynamic_tail_note,
        );
        // Chronoception (<turn-clock>) & Proprioception (<host-telemetry>) turn prologue.
        // Skipped on `[continued after approval]` so approval resumes neither double-advance
        // the wall clock nor emit redundant heartbeats.
        let sense_prologue = if prompt_label != "[continued after approval]" {
            let ctx_tokens_est = estimate_messages_tokens(&history);
            let persisted_prev_wall = self
                .sessions
                .previous_message_wall_time(session_id)
                .await
                .ok()
                .flatten();
            let basalt_cached = self.basalt.cached_status().map(|(_, s)| s);
            let runtime_state = self
                .collect_runtime_body_state(
                    Some(session_id),
                    &active_model,
                    scope_name.as_deref(),
                    false,
                )
                .await;
            self.senses
                .evaluate_turn_prologue(
                    session_id,
                    persisted_prev_wall,
                    &self.config.cwd,
                    basalt_cached,
                    runtime_state,
                    ctx_tokens_est,
                )
                .await
        } else {
            crate::senses::TurnSensePrologue::default()
        };
        // Pin `<turn-clock>` (when `pin_in_prefix` is on) AND `<host-telemetry>` (`proprio_block`)
        // onto `insert_idx` in `session_prompt_cache` so the prefix stays strictly append-only across
        // turns (protecting Barbatos's radix KV cache without persisting synthetic tags to `sessions.db`).
        let can_pin_last_user = insert_idx < history.len();
        let mut pinned_stamp_parts: Vec<&str> = Vec::with_capacity(2);
        if can_pin_last_user && sense_prologue.pin_chrono {
            if let Some(ref clock_block) = sense_prologue.chrono_block {
                if !clock_block.is_empty() {
                    pinned_stamp_parts.push(clock_block.as_str());
                }
            }
        }
        let proprio_pinned = can_pin_last_user && sense_prologue.proprio_block.is_some();
        if proprio_pinned {
            if let Some(ref proprio_block) = sense_prologue.proprio_block {
                if !proprio_block.is_empty() {
                    pinned_stamp_parts.push(proprio_block.as_str());
                }
            }
        }
        let combined_pinned_stamp = if pinned_stamp_parts.is_empty() {
            None
        } else {
            Some(pinned_stamp_parts.join("\n\n"))
        };
        let pinned_user_stamps = self.resolve_pinned_user_stamps(
            session_id,
            history.len(),
            insert_idx,
            combined_pinned_stamp,
        );
        let firewall_active =
            sense_prologue.proprio_signal_fired && self.senses.proprio_config().firewall_enabled;
        let mut messages = Vec::with_capacity(history.len() + pinned_tail_notes.len() + 16);
        messages.push(ChatMessage {
            role: "system".to_string(),
            content: frozen_sys_prompt,
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        });
        let mut note_iter = pinned_tail_notes.into_iter().peekable();
        for (idx, mut msg) in history.into_iter().enumerate() {
            while let Some((n_idx, _)) = note_iter.peek() {
                if *n_idx <= idx {
                    let (_, tail_ctx) = note_iter.next().unwrap();
                    messages.push(ChatMessage {
                        role: "user".to_string(),
                        content: tail_ctx,
                        reasoning_content: None,
                        tool_call_id: None,
                        name: None,
                        tool_calls: None,
                        images: None,
                        tir_hops: None,
                    });
                } else {
                    break;
                }
            }
            if msg.role == "user" {
                for (s_idx, stamp) in &pinned_user_stamps {
                    if *s_idx == idx {
                        if !msg.content.is_empty() {
                            msg.content.push_str("\n\n");
                        }
                        msg.content.push_str(stamp);
                    }
                }
            }
            messages.push(msg);
        }
        for (_, tail_ctx) in note_iter {
            messages.push(ChatMessage {
                role: "user".to_string(),
                content: tail_ctx,
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            });
        }
        // Attach ephemeral turn-prologue senses (unpinned chronoception, or proprioception only if
        // there was no user message at `insert_idx` to pin onto) — never persisted to `sessions.db`.
        if let Some(last_user) = messages.iter_mut().rev().find(|m| m.role == "user") {
            if !sense_prologue.pin_chrono || !can_pin_last_user {
                if let Some(ref clock_block) = sense_prologue.chrono_block {
                    if !last_user.content.is_empty() {
                        last_user.content.push_str("\n\n");
                    }
                    last_user.content.push_str(clock_block);
                }
            }
            if !proprio_pinned {
                if let Some(ref proprio_block) = sense_prologue.proprio_block {
                    if !last_user.content.is_empty() {
                        last_user.content.push_str("\n\n");
                    }
                    last_user.content.push_str(proprio_block);
                }
            }
        }
        // Attach this turn's image attachments to the last user message. The image
        // is not persisted in the messages table, so it must be re-attached here
        // before the API call or it would be silently dropped.
        if let Some(imgs) = images.filter(|v| !v.is_empty()) {
            if let Some(last_user) = messages.iter_mut().rev().find(|m| m.role == "user") {
                last_user.images = Some(imgs);
            }
        }

        let turn_started_at = std::time::Instant::now();
        if prompt_label != "[continued after approval]"
            && should_record_rsi_for_scope(active_scope.as_ref())
        {
            if modesty_rsi::detect_user_correction(prompt_label) {
                let _ = self.rsi.mark_previous_turn_corrected(session_id);
            } else if self.decision.is_enabled()
                && !prompt_label.trim().is_empty()
                && prompt_label.len() <= 600
            {
                // Consumer 2: Non-blocking background semantic user-correction backstop
                // (catches implicit corrections missed by the leading-phrase regex, zero turn latency).
                if let Some(prev_assistant) = messages
                    .iter()
                    .rev()
                    .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
                    .map(|m| m.content.clone())
                {
                    let decision = self.decision.clone();
                    let rsi = Arc::clone(&self.rsi);
                    let sid = session_id.to_string();
                    let followup = prompt_label.to_string();
                    tokio::spawn(async move {
                        if decision
                            .detect_semantic_user_correction(&prev_assistant, &followup, &sid)
                            .await
                        {
                            let _ = rsi.mark_previous_turn_corrected(&sid);
                        }
                    });
                }
            }
        }
        let turn_started_iso = Utc::now().to_rfc3339();
        let mut all_tir_hops: Vec<TirHopRecord> = Vec::new();
        let mut total_prompt_tokens = 0u64;
        let mut peak_prompt_tokens = 0u64;
        let mut total_completion_tokens = 0u64;
        let mut last_round_context_tokens = 0u64;
        let mut total_cached_prompt_tokens = 0u64;
        let mut total_reasoning_tokens = 0u64;
        let mut total_kv_rollbacks = 0u32;
        let mut total_kv_reclaimed = 0u64;
        let mut total_kv_folds = 0u32;
        let mut total_kv_saved = 0u64;
        let mut total_outer_compactions = 0u32;
        let mut total_outer_compaction_saved = 0u64;
        let mut total_client_tools = 0u32;
        let mut total_tir_bypass_candidates = 0u32;
        let mut tir_bypass_nudge_sent = false;
        let mut total_decode_tokens = 0u64;
        let mut total_decode_elapsed_s = 0.0f64;
        let mut last_decode_tok_s = 0.0f64;
        let mut final_content = String::new();
        let mut verified_diff_applied = false;
        let mut any_mutation_applied = false;
        let mut saw_verify_cmd = false;
        let mut outer_tool_error_count = 0u32;
        let mut outer_tool_recovery_count = 0u32;
        let mut failed_tool_names: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        // Runtime-verified test/check state for this turn: NEVER trusted from LLM args.
        let mut last_verify_passed = false;
        let verify_profile: VerificationProfile = active_scope
            .as_ref()
            .map(|s| s.effective_verification_profile())
            .unwrap_or_else(|| VerificationProfile {
                mode: VerificationMode::Advisory,
                required_verify_tools: vec![],
                check_deliverable_attach: true,
                run_critic_on_deep_loop: false,
                max_repair_rounds: 1,
            });
        let scope_name_str = active_scope
            .as_ref()
            .map(|s| s.name.as_str())
            .unwrap_or("default");
        let mut verify_tracker = TurnVerifyTracker::default();
        let mut extra_anomaly_tags: Vec<String> = Vec::new();

        let data_dir = self.data_dir_path();
        let turn_id = format!(
            "{}-{}",
            Utc::now().format("%Y%m%d%H%M%S"),
            &Uuid::new_v4().to_string()[..6]
        );
        let turn_checkpoint_created = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let checkpoint_lock = Arc::new(Mutex::new(()));
        let turn_label: String = prompt_label.chars().take(80).collect();

        let max_rounds = self.config.max_tool_rounds.clamp(10, 200);
        let mut hit_round_cap = false;
        let mut hit_loop_guard = false;
        let mut cancelled = false;
        let mut tir_continuations = 0u32;
        let mut empty_retries = EmptyRetryTracker::default();
        let mut pending_tir_nudge: Option<String> = None;
        let mut pending_empty_retry: Option<EmptyRetryDirective> = None;
        let mut loop_guard = ToolLoopGuard::default();
        // One round only: a tool call can follow already streamed answer text.
        let mut tool_echo: Option<String> = None;

        for round in 0..max_rounds {
            if *cancel_rx.borrow() {
                cancelled = true;
                break;
            }
            // Proactive intra-turn compaction scaled to the live context window (82% of engine
            // ctx or configured context_window, e.g. ~215K on 256K Barbatos; overridable via
            // MODESTY_INTRA_TURN_COMPACT_TOKENS, clamped to 8K..1M). Compacts with keep_tail=4
            // when history has headroom so we open a generous buffer instead of re-compacting
            // (and invalidating Barbatos's radix KV prefix) on every subsequent round.
            let live_ctx_window = self
                .basalt
                .cached_status()
                .map(|(_, s)| s.ctx as usize)
                .filter(|&c| c >= 16_384)
                .unwrap_or_else(|| self.senses.proprio_config().context_window);
            let compact_threshold: usize = std::env::var("MODESTY_INTRA_TURN_COMPACT_TOKENS")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .map(|n| n.clamp(8_000, 1_000_000))
                .unwrap_or_else(|| effective_compact_threshold(live_ctx_window));
            if estimate_messages_tokens(&messages) > compact_threshold {
                let keep_tail = if messages.len() > 8 { 4 } else { 6 };
                let saved = compact_intra_turn_messages(&mut messages, keep_tail);
                if saved > 0 {
                    total_outer_compactions = total_outer_compactions.saturating_add(1);
                    total_outer_compaction_saved =
                        total_outer_compaction_saved.saturating_add((saved / 4) as u64);
                    let _ = tx.send(StreamEvent::ReasoningDelta {
                        text: format!(
                            "\n[Harness: compacted ~{} tokens from earlier tool rounds to prevent context overflow]\n",
                            saved / 4
                        ),
                    });
                    if pending_tir_nudge.is_none() {
                        if let Some(digest) = self.compact_orders_digest() {
                            pending_tir_nudge = Some(digest);
                        }
                    }
                }
            }
            let mut base_len = messages.len();
            let active_empty_retry = pending_empty_retry.take();
            if let Some(ref retry) = active_empty_retry {
                messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: retry.nudge.clone(),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                });
            }
            if let Some(nudge) = pending_tir_nudge.take() {
                messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: nudge,
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                });
            }
            if round + 3 == max_rounds {
                messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: "[Harness note: 3 tool rounds remain in this turn. Finish your active edits or give a concise status report.]".to_string(),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None, images: None,
                    tir_hops: None,
                });
            }
            let ephemeral_count = messages.len().saturating_sub(base_len);

            let filtered_tools_buf = loop_guard.filter_tools(&tools);
            let round_tools: &[Value] = filtered_tools_buf.as_deref().unwrap_or(&tools);
            let round_thinking = active_empty_retry
                .as_ref()
                .and_then(|d| d.thinking_override)
                .unwrap_or(active_thinking);
            let mut round_opts = basalt_opts.clone();
            if model_profile.is_tir && round_opts.reasoning_budget_tokens_override.is_none() {
                round_opts.reasoning_budget_tokens_override = adaptive_reasoning_budget_cap(
                    self.config.reasoning_budget_tokens,
                    round_thinking,
                    round,
                    prompt_label,
                    prior_has_tool_activity,
                    has_active_plan || has_active_goal,
                );
            }
            if let Some(ref retry) = active_empty_retry {
                if let Some(t) = retry.temperature_override {
                    round_opts.temperature = Some(t);
                }
                if retry.disable_tir {
                    round_opts.disable_tir = true;
                }
            }
            let strip_prior_reasoning = active_empty_retry
                .as_ref()
                .is_some_and(|d| d.strip_prior_reasoning);

            let mut image_fallback_attempted = false;
            let mut overflow_compaction_attempted = false;
            const MAX_TRANSIENT_LLM_RETRIES: u32 = 2;
            let mut transient_retries = 0u32;
            let completion = loop {
                let stripped_buf: Option<Vec<ChatMessage>> = if strip_prior_reasoning {
                    let mut cloned = messages.clone();
                    for msg in cloned.iter_mut() {
                        msg.reasoning_content = None;
                    }
                    Some(cloned)
                } else {
                    None
                };
                let round_messages: &[ChatMessage] = stripped_buf.as_deref().unwrap_or(&messages);
                // Scoped output honesty firewall: ONLY on the rare turns where a `<host-telemetry>`
                // self-signal fired, buffer ContentDelta during this round (while forwarding
                // ReasoningDelta/TirHop/etc. live) so first-person machine-state narration can be
                // scrubbed before reaching any user-facing surface. Normal turns pass `tx` directly.
                let (stream_tx, fw_collector) = if firewall_active || tool_echo.is_some() {
                    let (ftx, mut frx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
                    let outer_tx = tx.clone();
                    let handle = tokio::spawn(async move {
                        let mut deltas = Vec::<String>::new();
                        while let Some(ev) = frx.recv().await {
                            match ev {
                                StreamEvent::ContentDelta { text } => deltas.push(text),
                                other => {
                                    let _ = outer_tx.send(other);
                                }
                            }
                        }
                        deltas
                    });
                    (ftx, Some(handle))
                } else {
                    (tx.clone(), None)
                };
                let res_opt = tokio::select! {
                    biased;
                    _ = wait_turn_cancelled(&mut cancel_rx) => {
                        cancelled = true;
                        None
                    }
                    r = self
                        .basalt
                        .stream_chat_with_options(
                            &active_model,
                            round_thinking,
                            round_messages,
                            round_tools,
                            &round_opts,
                            stream_tx,
                        ) => Some(r),
                };
                // `stream_tx` has now been dropped (either by completion or select! branch drop),
                // so the firewall collector channel closes cleanly and never deadlocks.
                let buffered_deltas = match fw_collector {
                    Some(h) => h.await.unwrap_or_default(),
                    None => Vec::new(),
                };
                let Some(res) = res_opt else {
                    break None;
                };
                match res {
                    Ok(mut c) => {
                        let echo = tool_echo.take().is_some_and(|prev| {
                            c.tool_calls.is_empty()
                                && c.content == prev
                                && buffered_deltas.concat() == prev
                        });
                        if echo {
                            // Already visible before the tool call. Retain the final
                            // completion for history, verification and accounting.
                        } else if !firewall_active {
                            for text in buffered_deltas {
                                let _ = tx.send(StreamEvent::ContentDelta { text });
                            }
                        } else {
                            if c.tool_calls.is_empty() && !c.content.trim().is_empty() {
                                let (cleaned_opt, note) =
                                    crate::senses::firewall::scrub(&c.content);
                                if let Some(cleaned) = cleaned_opt {
                                    tracing::warn!(
                                        session_id = %session_id,
                                        "proprioception firewall: {note}"
                                    );
                                    let _ = self.effects.record_custom_audit(
                                        session_id,
                                        "proprioception_firewall",
                                        &note,
                                        "redacted",
                                        true,
                                        "",
                                    );
                                    c.content = cleaned;
                                    let _ = tx.send(StreamEvent::ContentDelta {
                                        text: c.content.clone(),
                                    });
                                } else {
                                    if note != "no leak" {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            "proprioception firewall: {note}"
                                        );
                                        let _ = self.effects.record_custom_audit(
                                            session_id,
                                            "proprioception_firewall",
                                            &note,
                                            "fail_open",
                                            false,
                                            "",
                                        );
                                    }
                                    for d in buffered_deltas {
                                        let _ = tx.send(StreamEvent::ContentDelta { text: d });
                                    }
                                }
                            } else {
                                for d in buffered_deltas {
                                    let _ = tx.send(StreamEvent::ContentDelta { text: d });
                                }
                            }
                        }
                        break Some(c);
                    }
                    Err(e) => {
                        if is_context_overflow_error(&e) && !overflow_compaction_attempted {
                            overflow_compaction_attempted = true;
                            let saved = compact_messages_on_overflow(&mut messages, 200_000);
                            if saved > 0 {
                                // Keep `base_len` aligned with the compacted history so ephemeral
                                // per-round nudges are still truncated cleanly after the retry.
                                base_len = messages.len().saturating_sub(ephemeral_count);
                                total_outer_compactions = total_outer_compactions.saturating_add(1);
                                total_outer_compaction_saved =
                                    total_outer_compaction_saved.saturating_add((saved / 4) as u64);
                                let _ = tx.send(StreamEvent::ReasoningDelta {
                                    text: format!(
                                        "\n[Harness: context limit hit — compacted ~{} tokens and retrying round]\n",
                                        saved / 4
                                    ),
                                });
                                if let Some(digest) = self.compact_orders_digest() {
                                    messages.push(ChatMessage {
                                        role: "user".to_string(),
                                        content: digest,
                                        reasoning_content: None,
                                        tool_call_id: None,
                                        name: None,
                                        tool_calls: None,
                                        images: None,
                                        tir_hops: None,
                                    });
                                }
                                continue;
                            }
                        }
                        let has_inline_images = messages
                            .iter()
                            .any(|m| m.images.as_ref().is_some_and(|v| !v.is_empty()));
                        if round == 0
                            && has_inline_images
                            && !image_fallback_attempted
                            && !is_retryable_transient_error(&e)
                            && !is_context_overflow_error(&e)
                        {
                            image_fallback_attempted = true;
                            let err_short: String =
                                self.scrub(&e.to_string()).chars().take(180).collect();
                            for m in messages.iter_mut() {
                                m.images = None;
                            }
                            let _ = tx.send(StreamEvent::ReasoningDelta {
                                text: format!(
                                    "\n[Harness: active model `{active_model}` rejected inline image payload ({err_short}) — retrying without inline image bytes]\n"
                                ),
                            });
                            messages.push(ChatMessage {
                                role: "user".to_string(),
                                content: format!(
                                    "[Harness note: the active model `{active_model}` could not accept the inline image payload ({err_short}). The uploaded image is saved on disk at the path noted in the previous user message. Let the user know clearly that `{active_model}` could not view the image directly (suggest switching to a vision-capable model like `qwen4-35b-a3b` or `nous/google/gemini-4-neon`, or inspect the file metadata/path if helpful).]"
                                ),
                                reasoning_content: None,
                                tool_call_id: None,
                                name: None,
                                tool_calls: None,
                                images: None,
                                tir_hops: None,
                            });
                            continue;
                        }
                        if is_retryable_transient_error(&e)
                            && transient_retries < MAX_TRANSIENT_LLM_RETRIES
                        {
                            transient_retries += 1;
                            let err_short: String =
                                self.scrub(&e.to_string()).chars().take(180).collect();
                            tracing::warn!(
                                session_id = %session_id,
                                model = %active_model,
                                round,
                                attempt = transient_retries,
                                max_attempts = MAX_TRANSIENT_LLM_RETRIES,
                                error = %err_short,
                                "transient LLM stall/error; retrying round automatically"
                            );
                            let _ = tx.send(StreamEvent::ReasoningDelta {
                                text: format!(
                                    "\n[Harness: upstream request stalled or failed transiently ({err_short}) — retrying automatically ({transient_retries}/{MAX_TRANSIENT_LLM_RETRIES})]\n"
                                ),
                            });
                            let delay_ms = if cfg!(test) {
                                50
                            } else {
                                1500 * (transient_retries as u64)
                            };
                            let cancelled_during_backoff = tokio::select! {
                                biased;
                                _ = wait_turn_cancelled(&mut cancel_rx) => true,
                                _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => false,
                            };
                            if cancelled_during_backoff {
                                cancelled = true;
                                break None;
                            }
                            continue;
                        }
                        return Err(e);
                    }
                }
            };
            let Some(completion) = completion else {
                break;
            };
            // Strip any ephemeral per-round harness nudge before appending persistent turn messages
            messages.truncate(base_len);

            total_prompt_tokens += completion.prompt_tokens;
            peak_prompt_tokens = peak_prompt_tokens.max(completion.prompt_tokens);
            total_completion_tokens += completion.completion_tokens;
            let round_ctx_tokens = completion
                .prompt_tokens
                .saturating_add(completion.completion_tokens);
            if round_ctx_tokens > 0 {
                last_round_context_tokens = round_ctx_tokens;
            }
            total_cached_prompt_tokens += completion.cached_prompt_tokens;
            total_reasoning_tokens += completion.reasoning_tokens;
            total_kv_rollbacks += completion.kv_rollbacks;
            total_kv_reclaimed += completion.kv_tokens_reclaimed;
            total_kv_folds += completion.kv_folds;
            total_kv_saved += completion.kv_tokens_saved;
            all_tir_hops.extend(completion.tir_hops.iter().cloned());
            if let Some(tir_ok) =
                verify_tracker.record_tir_hops(&completion.tir_hops, scope_name_str)
            {
                saw_verify_cmd = true;
                last_verify_passed = tir_ok;
            }
            if completion.completion_tokens > 0 && completion.decode_elapsed_s > 0.0 {
                total_decode_tokens += completion.completion_tokens;
                total_decode_elapsed_s += completion.decode_elapsed_s;
            }
            if completion.decode_tok_s > 0.0 {
                last_decode_tok_s = completion.decode_tok_s;
            }
            if !completion.content.is_empty() {
                final_content = completion.content.clone();
            }
            let live_decode_tok_s = if total_decode_elapsed_s > 0.0 && total_decode_tokens > 0 {
                total_decode_tokens as f64 / total_decode_elapsed_s
            } else {
                last_decode_tok_s
            };
            self.update_active_turn_telemetry(
                session_id,
                super::ActiveTurnTelemetry {
                    started_at: turn_started_iso.clone(),
                    model: active_model.clone(),
                    prompt_preview: prompt_label.chars().take(100).collect(),
                    rounds_completed: (round as u32).saturating_add(1),
                    prompt_tokens: total_prompt_tokens,
                    peak_prompt_tokens,
                    cached_prompt_tokens: total_cached_prompt_tokens,
                    completion_tokens: total_completion_tokens,
                    reasoning_tokens: total_reasoning_tokens,
                    last_round_context_tokens,
                    decode_tok_s: live_decode_tok_s,
                    kv_rollbacks: total_kv_rollbacks,
                    kv_folds: total_kv_folds,
                    outer_compactions: total_outer_compactions,
                    outer_compaction_tokens_saved: total_outer_compaction_saved,
                    client_tool_calls: total_client_tools
                        .saturating_add(completion.tool_calls.len() as u32),
                    tir_hops: all_tir_hops.clone(),
                },
            );

            let empty_reply =
                completion.tool_calls.is_empty() && completion.content.trim().is_empty();
            let hit_tir_cap = tir_cap_reached(
                empty_reply,
                model_profile.is_tir,
                &completion.tir_hops,
                &completion.reasoning,
            );

            if empty_reply && !hit_tir_cap {
                let had_reasoning = !completion.reasoning.trim().is_empty();
                let after_tool_result = messages.last().is_some_and(|m| m.role == "tool");
                let fr = completion.finish_reason.as_deref().unwrap_or("none");
                if let Some(directive) = empty_retries.next_directive(
                    round + 1 < max_rounds,
                    had_reasoning,
                    after_tool_result,
                    &active_model,
                    active_thinking,
                    basalt_opts.temperature,
                    model_profile.is_tir,
                ) {
                    let next_thinking = directive.thinking_override.unwrap_or(active_thinking);
                    let summary = format!(
                        "empty_completion retry {}/{} (total {}/{}, round {}, model {}, reasoning_chars={}, finish_reason={}, post_tool={}, strip_prior_reasoning={}, thinking={}->{}, temp={}, disable_tir={})",
                        empty_retries.consecutive,
                        MAX_CONSECUTIVE_EMPTY_RETRIES,
                        empty_retries.total,
                        MAX_TOTAL_EMPTY_RETRIES_PER_TURN,
                        round,
                        active_model,
                        completion.reasoning.len(),
                        fr,
                        after_tool_result,
                        directive.strip_prior_reasoning,
                        active_thinking.as_str(),
                        next_thinking.as_str(),
                        directive
                            .temperature_override
                            .map(|t| format!("{t:.2}"))
                            .unwrap_or_else(|| "default".to_string()),
                        directive.disable_tir,
                    );
                    tracing::warn!(session_id = %session_id, "{summary}");
                    let _ = self.effects.record_custom_audit(
                        session_id,
                        "empty_completion_retry",
                        &summary,
                        "retry",
                        true,
                        &format!(
                            "had_reasoning={had_reasoning} reasoning_tokens={} completion_tokens={}",
                            completion.reasoning_tokens, completion.completion_tokens
                        ),
                    );
                    let _ = tx.send(StreamEvent::ReasoningDelta {
                        text: format!(
                            "\n[Harness: model stopped after thinking without a reply or tool call — retrying automatically (pass {}/{}) — effort={}, prior reasoning {}]\n",
                            empty_retries.consecutive,
                            MAX_CONSECUTIVE_EMPTY_RETRIES,
                            next_thinking.as_str(),
                            if directive.strip_prior_reasoning {
                                "cleared"
                            } else {
                                "kept"
                            },
                        ),
                    });
                    pending_empty_retry = Some(directive);
                    continue;
                }
                let stop_summary = format!(
                    "empty_completion stop after {} consecutive retries ({} total, round {}, model {}, reasoning_chars={}, finish_reason={}, post_tool={})",
                    empty_retries.consecutive,
                    empty_retries.total,
                    round,
                    active_model,
                    completion.reasoning.len(),
                    fr,
                    after_tool_result,
                );
                tracing::warn!(session_id = %session_id, "{stop_summary}");
                let _ = self.effects.record_custom_audit(
                    session_id,
                    "empty_completion_stop",
                    &stop_summary,
                    "stop",
                    false,
                    &format!(
                        "had_reasoning={had_reasoning} reasoning_tokens={} completion_tokens={}",
                        completion.reasoning_tokens, completion.completion_tokens
                    ),
                );
                let fallback = if had_reasoning {
                    "[Modesty: the model stopped without producing a reply or tool call after automatic retries (reasoning-only output). Send a follow-up (e.g. \"Go on\") to continue.]".to_string()
                } else {
                    "[Modesty: the model stopped without producing a reply or tool call after automatic retries. Send a follow-up to continue.]".to_string()
                };
                final_content = fallback.clone();
                let _ = tx.send(StreamEvent::ContentDelta {
                    text: fallback.clone(),
                });
                let assistant = ChatMessage {
                    role: "assistant".to_string(),
                    content: fallback,
                    reasoning_content: if completion.reasoning.is_empty() {
                        None
                    } else {
                        Some(completion.reasoning.clone())
                    },
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: if completion.tir_hops.is_empty() {
                        None
                    } else {
                        Some(completion.tir_hops.clone())
                    },
                };
                self.sessions.append_message(session_id, &assistant).await?;
                messages.push(assistant);
                break;
            }
            empty_retries.reset_consecutive();

            let assistant = ChatMessage {
                role: "assistant".to_string(),
                content: completion.content.clone(),
                reasoning_content: if completion.reasoning.is_empty() {
                    None
                } else {
                    Some(completion.reasoning.clone())
                },
                tool_call_id: None,
                name: None,
                tool_calls: if completion.tool_calls.is_empty() {
                    None
                } else {
                    Some(tool_adapt::tool_calls_to_openai_value(
                        &completion.tool_calls,
                    ))
                },
                images: None,
                tir_hops: if completion.tir_hops.is_empty() {
                    None
                } else {
                    Some(completion.tir_hops.clone())
                },
            };
            // For final text-only rounds, check verification/epistemic gates BEFORE committing
            // the premature draft to `sessions.db` so permanent session history stays clean
            // when a self-check round fires.
            if completion.tool_calls.is_empty() {
                if hit_tir_cap && tir_continuations < 2 && round + 1 < max_rounds {
                    self.sessions.append_message(session_id, &assistant).await?;
                    messages.push(assistant);
                    tir_continuations += 1;
                    let _ = tx.send(StreamEvent::ReasoningDelta {
                        text: format!(
                            "\n[Harness: per-turn TIR budget reached — continuing automatically (pass {}/2) with fresh TIR budget]\n",
                            tir_continuations
                        ),
                    });
                    pending_tir_nudge = Some(
                        "[Harness note: your per-turn TIR call budget has been refreshed. Continue from your prior findings and finish the remaining edits, tests, and final answer — do not re-read files you already inspected.]".to_string(),
                    );
                    continue;
                }
                if !cancelled && round + 1 < max_rounds && !final_content.trim().is_empty() {
                    let failed_vec: Vec<String> = failed_tool_names.iter().cloned().collect();
                    let gate_hit = verify_tracker
                        .next_gate_nudge(&verify_profile, route_fast_direct, scope_name_str)
                        .or_else(|| {
                            verify_tracker.next_epistemic_nudge(
                                &verify_profile,
                                route_fast_direct,
                                scope_name_str,
                                &final_content,
                                saw_verify_cmd && last_verify_passed,
                                &failed_vec,
                            )
                        });
                    if let Some((tag, gate_nudge)) = gate_hit {
                        if !extra_anomaly_tags.iter().any(|t| t == tag) {
                            extra_anomaly_tags.push(tag.to_string());
                        }
                        self.effects.record_custom_audit(
                            session_id,
                            "turn_verify_gate",
                            &format!(
                                "Triggered bounded verification gate ({tag}) in scope '{scope_name_str}'"
                            ),
                            "auto",
                            true,
                            &format!(
                                "mutated_paths={} mutations_since_verify={} failed_tools={}",
                                verify_tracker.mutated_paths.len(),
                                verify_tracker.mutations_since_verify,
                                failed_vec.len()
                            ),
                        );
                        let _ = tx.send(StreamEvent::ReasoningDelta {
                            text: format!(
                                "\n[Harness: double-checking work before finalizing ({tag})]\n"
                            ),
                        });
                        // Keep draft in in-memory context for the check round without polluting permanent sessions.db.
                        messages.push(assistant);
                        pending_tir_nudge = Some(gate_nudge);
                        continue;
                    }
                    // Independent fresh-eyes completeness critic: run on active /goal or /plan
                    // executions, large unverified multi-file edits (3+ files with no verify cmd),
                    // or when MODESTY_CRITIC_ALWAYS=1 — avoiding an extra uncached LLM round on
                    // routine interactive local turns while keeping deterministic verify gates on.
                    let critic_always = std::env::var("MODESTY_CRITIC_ALWAYS")
                        .ok()
                        .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
                    let critic_warranted = critic_always
                        || has_active_goal
                        || has_active_plan
                        || (verify_tracker.mutated_paths.len() >= 3 && !saw_verify_cmd);
                    if verify_profile.run_critic_on_deep_loop
                        && critic_warranted
                        && !route_fast_direct
                        && verify_tracker.critic_nudges_used == 0
                        && verify_tracker.auto_verify_nudges_used == 0
                        && (round >= 2 || verify_tracker.mutated_paths.len() >= 3)
                        && self.decision.is_enabled()
                    {
                        if let Some((false, decision_id)) = self
                            .decision
                            .audit_turn_completeness(
                                prompt_label,
                                &final_content,
                                &verify_tracker.mutated_paths,
                                &failed_vec,
                                session_id,
                            )
                            .await
                        {
                            verify_tracker.critic_nudges_used = 1;
                            verify_tracker.auto_verify_nudges_used = 1;
                            if !extra_anomaly_tags.iter().any(|t| t == "critic_nudged") {
                                extra_anomaly_tags.push("critic_nudged".to_string());
                            }
                            self.effects.record_custom_audit(
                                session_id,
                                "turn_completeness_critic",
                                &format!(
                                    "Independent critic flagged incomplete reply (decision_id={decision_id})"
                                ),
                                "auto",
                                true,
                                "bounded 1-round completeness check triggered",
                            );
                            let _ = tx.send(StreamEvent::ReasoningDelta {
                                text: "\n[Harness: independent completeness review requested a quick double-check]\n"
                                    .to_string(),
                            });
                            messages.push(assistant);
                            pending_tir_nudge = Some(
                                "[Harness completeness check: review every part of the user's request, any tool errors, and modified files. Fill any missed requirement or clearly disclose what remains open before concluding.]".to_string(),
                            );
                            continue;
                        }
                    }
                }
                self.sessions.append_message(session_id, &assistant).await?;
                messages.push(assistant);
                break;
            }
            self.sessions.append_message(session_id, &assistant).await?;
            messages.push(assistant);

            // Execute independent outer tool calls concurrently via join_all while
            // preserving exact original tool_call ordering for StreamEvents and SQLite.
            enum ToolExecResult {
                Executed {
                    tc: ToolCall,
                    wire_name: String,
                    outcome: EffectOutcome,
                    verified_diff: bool,
                    verify_state_update: Option<VerifyStateUpdate>,
                },
                Denied {
                    tc: ToolCall,
                    wire_name: String,
                    outcome: EffectOutcome,
                },
                Pending {
                    approval: PendingApproval,
                },
            }

            if !completion.content.trim().is_empty()
                && completion.content.len() <= 256
                && !completion.tool_calls.is_empty()
            {
                tool_echo = Some(completion.content.clone());
            }
            let pending_tool_calls: Vec<(String, String)> = completion
                .tool_calls
                .iter()
                .map(|tc| (tc.id.clone(), tc.name.clone()))
                .collect();
            let round_verify_passed = last_verify_passed;

            // Pre-check each tool call for truncated/malformed JSON arguments and against
            // ToolLoopGuard BEFORE parallel execution so stuck or truncated calls fail fast cleanly.
            let round_finish_reason = completion.finish_reason.clone();
            let mut guarded_calls: Vec<(ToolCall, String, Option<String>)> =
                Vec::with_capacity(completion.tool_calls.len());
            let mut round_loop_tripped = loop_guard.note_assistant_preamble(&completion.content);
            for raw_tc in completion.tool_calls {
                let wire_name = raw_tc.name.clone();
                let norm_tc = tool_adapt::normalize_tool_call(&raw_tc);
                let trimmed_args = norm_tc.arguments.trim();
                let parse_res = if trimmed_args.is_empty() {
                    Ok(json!({}))
                } else {
                    serde_json::from_str::<Value>(trimmed_args)
                };
                let block_msg = match parse_res {
                    Ok(parsed_args) if parsed_args.is_object() => {
                        let bm = loop_guard.check_before_exec(&norm_tc.name, &parsed_args);
                        if bm.is_some() {
                            round_loop_tripped = true;
                        }
                        bm
                    }
                    _ => {
                        loop_guard.record_malformed_call(&norm_tc.name);
                        round_loop_tripped = true;
                        let fr = round_finish_reason.as_deref().unwrap_or("unknown");
                        Some(format!(
                            "Error: malformed or truncated JSON arguments for tool '{}' (finish_reason={fr}). Retry with valid JSON or split large edits into smaller calls.",
                            norm_tc.name
                        ))
                    }
                };
                guarded_calls.push((raw_tc, wire_name, block_msg));
            }
            if round_loop_tripped {
                let _ = tx.send(StreamEvent::ReasoningDelta {
                    text: "\n[Harness: loop guard blocked a repeated stuck tool call]\n"
                        .to_string(),
                });
                pending_tir_nudge = Some(
                    "[Harness note: loop guard intercepted a repeated stuck tool call. Do NOT call that tool again; use a different tool (e.g. read_file, search_files, terminal) or give your final reply directly.]".to_string(),
                );
            }

            // Plan ordered execution waves (MOD-76 Part B):
            // - Independent read-only calls run concurrently up to `max_parallel_tool_calls`.
            // - Writes, terminal/shell commands, destructive ops, and non-read-only MCP tools
            //   serialize strictly in emitted call order (never concurrent with siblings).
            // - Approval policy is evaluated per call before execution; if a serial call queues
            //   a PendingApproval, later conflicting calls in the batch defer instead of racing.
            let mut descriptors: Vec<BatchCallDescriptor> = Vec::with_capacity(guarded_calls.len());
            for (idx, (raw_tc, _, block_msg)) in guarded_calls.iter().enumerate() {
                let norm_tc = tool_adapt::normalize_tool_call(raw_tc);
                let parsed_args: Value =
                    serde_json::from_str(&norm_tc.arguments).unwrap_or_else(|_| json!({}));
                let plugin_target = {
                    let reg = self.plugins.lock().await;
                    resolve_plugin_call_target(&reg, &norm_tc.name, &parsed_args)
                };
                descriptors.push(parallel_tools::describe_batch_call(
                    idx,
                    &self.config.cwd,
                    &norm_tc.name,
                    &parsed_args,
                    plugin_target.as_ref(),
                    block_msg.is_some(),
                ));
            }
            let waves = parallel_tools::plan_tool_batch_waves(&descriptors);
            let total_batch_calls = guarded_calls.len();
            let pending_approval_paths: Arc<std::sync::Mutex<(Vec<Option<PathBuf>>, bool)>> =
                Arc::new(std::sync::Mutex::new((Vec::new(), false)));
            let batch_max_concurrency = self.config.max_parallel_tool_calls.max(1);
            let batch_timeout_secs = self.config.tool_call_timeout_secs.max(1);

            let exec_report = parallel_tools::execute_waves_cancellable(
                &waves,
                total_batch_calls,
                batch_max_concurrency,
                &mut cancel_rx,
                |idx| {
                    let (raw_tc, wire_name, loop_block_msg) = guarded_calls[idx].clone();
                    let desc = descriptors[idx].clone();
                    let pending_state = Arc::clone(&pending_approval_paths);
                    let scope_ref = active_scope.as_ref();
                    let scope_name_ref = scope_name.as_deref();
                    let tx_ref = &tx;
                    let tools_slice = tools.as_ref();
                    let model_ref = active_model.as_str();
                    let cp_flag = Arc::clone(&turn_checkpoint_created);
                    let cp_lock = Arc::clone(&checkpoint_lock);
                    let turn_id_ref = turn_id.as_str();
                    let turn_label_ref = turn_label.as_str();
                    async move {
                        let tc = tool_adapt::normalize_tool_call(&raw_tc);
                        if let Some(block_reason) = loop_block_msg {
                            return ToolExecResult::Executed {
                                tc,
                                wire_name,
                                outcome: EffectOutcome {
                                    ok: false,
                                    status: "loop_blocked".to_string(),
                                    output: block_reason,
                                    audit_id: Uuid::new_v4().to_string(),
                                },
                                verified_diff: false,
                                verify_state_update: None,
                            };
                        }
                        // Check if an earlier unapproved side-effecting call in this batch
                        // conflicts with this call so we never race stale pre-approval state.
                        let deferred_reason = {
                            let st = pending_state.lock().unwrap_or_else(|e| e.into_inner());
                            parallel_tools::conflicts_with_pending_approval(&desc, &st.0, st.1)
                        };
                        if let Some(reason) = deferred_reason {
                            return ToolExecResult::Executed {
                                tc,
                                wire_name,
                                outcome: EffectOutcome {
                                    ok: false,
                                    status: "deferred".to_string(),
                                    output: format!("[{reason}]"),
                                    audit_id: Uuid::new_v4().to_string(),
                                },
                                verified_diff: false,
                                verify_state_update: None,
                            };
                        }

                        let args: Value =
                            serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                        let target_path = args
                            .get("path")
                            .or_else(|| args.get("repo_dir"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let call_timeout = parallel_tools::effective_tool_timeout(
                            &tc.name,
                            &args,
                            batch_timeout_secs,
                        );
                        let tc_for_timeout = tc.clone();
                        let wire_for_timeout = wire_name.clone();

                        let run_single = async move {
                            // Module 5: PreToolUse lifecycle hooks
                            let pre_hook = self
                                .effects
                                .run_hooks(
                                    HookEvent::PreToolUse,
                                    session_id,
                                    &tc.name,
                                    target_path.as_deref(),
                                    scope_name_ref,
                                    args.clone(),
                                )
                                .await;
                            if pre_hook.blocked {
                                let reason = if pre_hook.feedback.trim().is_empty() {
                                    "Blocked by PreToolUse hook.".to_string()
                                } else {
                                    format!(
                                        "Blocked by PreToolUse hook: {}",
                                        self.scrub(pre_hook.feedback.trim())
                                    )
                                };
                                return ToolExecResult::Executed {
                                    tc,
                                    wire_name,
                                    outcome: EffectOutcome {
                                        ok: false,
                                        status: "blocked".to_string(),
                                        output: reason,
                                        audit_id: Uuid::new_v4().to_string(),
                                    },
                                    verified_diff: false,
                                    verify_state_update: None,
                                };
                            }

                            // Module 2: Native subagent delegation
                            if tc.name == "subagent" {
                                let outcome = self
                                    .execute_subagent_tool_call(
                                        session_id,
                                        &args,
                                        scope_ref.cloned(),
                                        model_ref,
                                        active_thinking,
                                        force_auto,
                                        tools_slice,
                                        tx_ref,
                                    )
                                    .await;
                                return ToolExecResult::Executed {
                                    tc,
                                    wire_name,
                                    outcome,
                                    verified_diff: false,
                                    verify_state_update: None,
                                };
                            }

                            // Module 3: Persistent background process manager
                            if tc.name == "bg_task" {
                                let outcome = self
                                    .execute_bg_task_tool(session_id, &args, force_auto, scope_ref)
                                    .await;
                                return ToolExecResult::Executed {
                                    tc,
                                    wire_name,
                                    outcome,
                                    verified_diff: false,
                                    verify_state_update: None,
                                };
                            }

                            // Durable long-running jobs engine (Kiln-first, Basalt/remote-compatible)
                            if tc.name == "job" {
                                let outcome =
                                    self.execute_job_tool(session_id, &args, scope_ref).await;
                                return ToolExecResult::Executed {
                                    tc,
                                    wire_name,
                                    outcome,
                                    verified_diff: false,
                                    verify_state_update: None,
                                };
                            }

                            // Peer-to-peer agent messaging tools (Slice 3)
                            if tc.name == "peer_list" || tc.name == "peer_message" {
                                let outcome = self
                                    .execute_peer_tool(
                                        session_id, &tc, &args, scope_ref, force_auto,
                                    )
                                    .await;
                                return ToolExecResult::Executed {
                                    tc,
                                    wire_name,
                                    outcome,
                                    verified_diff: false,
                                    verify_state_update: None,
                                };
                            }

                            // Built-in memory, skills, checklist, and ask_user tools
                            if let Some(outcome) = self
                                .try_execute_memory_tool(session_id, &tc, scope_ref, tx_ref)
                                .await
                            {
                                return ToolExecResult::Executed {
                                    tc,
                                    wire_name,
                                    outcome,
                                    verified_diff: false,
                                    verify_state_update: None,
                                };
                            }

                            let mut eff = self.tool_call_to_effect(&tc);
                            annotate_plugin_tool_read_only(&self.plugins, &mut eff).await;
                            // Only grant verified_badge from runtime-verified turn state, never LLM args.
                            if let EffectRequest::ApplyVerifiedDiff {
                                ref mut verified_badge,
                                ..
                            } = eff
                            {
                                *verified_badge = round_verify_passed;
                            }
                            if let Err(e) =
                                enforce_scope_for_effect(scope_ref, &self.config.cwd, &eff)
                            {
                                let outcome =
                                    self.effects.record_denied(session_id, &eff, &e.to_string());
                                return ToolExecResult::Denied {
                                    tc,
                                    wire_name,
                                    outcome,
                                };
                            }
                            let decision = match self.effects.evaluate(&eff) {
                                EffectDecision::Confirm if force_auto => EffectDecision::Auto,
                                other => other,
                            };
                            match decision {
                                EffectDecision::Auto => {
                                    // Module 6: Snapshot git working tree before first file mutation in this turn
                                    let is_file_mutation = matches!(
                                        eff,
                                        EffectRequest::WriteFile { .. }
                                            | EffectRequest::EditFile { .. }
                                            | EffectRequest::ApplyVerifiedDiff { .. }
                                    );
                                    if is_file_mutation
                                        && !cp_flag.load(std::sync::atomic::Ordering::SeqCst)
                                        && enforce_scope_path_for_def(
                                            scope_ref,
                                            self.checkpoints.repo_dir(),
                                        )
                                        .is_ok()
                                    {
                                        let _guard = cp_lock.lock().await;
                                        if !cp_flag.load(std::sync::atomic::Ordering::SeqCst) {
                                            let mgr = self.checkpoints.clone();
                                            let sid_cp = session_id.to_string();
                                            let tid_cp = turn_id_ref.to_string();
                                            let lbl_cp = turn_label_ref.to_string();
                                            if let Ok(Ok(Some(cp))) =
                                                tokio::task::spawn_blocking(move || {
                                                    mgr.create_checkpoint(&sid_cp, &tid_cp, &lbl_cp)
                                                })
                                                .await
                                            {
                                                let _ =
                                                    tx_ref.send(StreamEvent::CheckpointCreated {
                                                        session_id: cp.session_id,
                                                        turn_id: cp.turn_id,
                                                        tree_hash: cp.tree_hash,
                                                        label: cp.label,
                                                    });
                                            }
                                            cp_flag
                                                .store(true, std::sync::atomic::Ordering::SeqCst);
                                        }
                                    }

                                    let mut outcome = self
                                        .execute_effect_with_plugins(
                                            session_id, &eff, "auto", scope_ref,
                                        )
                                        .await;

                                    // Module 5: PostToolUse hooks after mutating tools
                                    if matches!(
                                        tc.name.as_str(),
                                        "write_file"
                                            | "edit_file"
                                            | "apply_verified_diff"
                                            | "terminal"
                                            | "exec"
                                    ) {
                                        let post_hook = self
                                            .effects
                                            .run_hooks(
                                                HookEvent::PostToolUse,
                                                session_id,
                                                &tc.name,
                                                target_path.as_deref(),
                                                scope_name_ref,
                                                json!({
                                                    "args": args,
                                                    "ok": outcome.ok,
                                                    "status": outcome.status,
                                                }),
                                            )
                                            .await;
                                        if !post_hook.feedback.trim().is_empty() {
                                            let scrubbed_fb = self.scrub(post_hook.feedback.trim());
                                            outcome
                                                .output
                                                .push_str("\n\n[PostToolUse hook feedback]\n");
                                            outcome.output.push_str(&scrubbed_fb);
                                        }
                                    }

                                    let verify_state_update = match &eff {
                                        EffectRequest::WriteFile { path, .. }
                                        | EffectRequest::EditFile { path, .. } => {
                                            // Only code/UI/build/config targets are mutations that
                                            // require verification; plain notes/prose writes must
                                            // not false-fire `unverified_mutation`.
                                            if outcome.ok && is_verifiable_code_path(path) {
                                                Some(VerifyStateUpdate::Mutated(vec![path.clone()]))
                                            } else {
                                                None
                                            }
                                        }
                                        EffectRequest::ApplyVerifiedDiff { diff, .. } => {
                                            if outcome.ok {
                                                let verifiable: Vec<String> =
                                                    extract_diff_target_paths(diff)
                                                        .into_iter()
                                                        .map(|p| p.to_string_lossy().to_string())
                                                        .filter(|p| is_verifiable_code_path(p))
                                                        .collect();
                                                if verifiable.is_empty() {
                                                    None
                                                } else {
                                                    Some(VerifyStateUpdate::Mutated(verifiable))
                                                }
                                            } else {
                                                None
                                            }
                                        }
                                        EffectRequest::ExecCommand { command, .. }
                                            if is_verification_command(command) =>
                                        {
                                            if outcome.ok {
                                                Some(VerifyStateUpdate::VerifyPassed)
                                            } else {
                                                Some(VerifyStateUpdate::VerifyFailed)
                                            }
                                        }
                                        EffectRequest::ExecCommand { command, .. }
                                            if outcome.ok
                                                && is_likely_mutating_shell_cmd(command) =>
                                        {
                                            let preview: String =
                                                command.trim().chars().take(48).collect();
                                            Some(VerifyStateUpdate::Mutated(vec![format!(
                                                "shell:{preview}"
                                            )]))
                                        }
                                        _ => None,
                                    };

                                    let verified_diff = matches!(
                                        eff,
                                        EffectRequest::ApplyVerifiedDiff {
                                            verified_badge: true,
                                            ..
                                        }
                                    ) && outcome.ok;
                                    ToolExecResult::Executed {
                                        tc,
                                        wire_name,
                                        outcome,
                                        verified_diff,
                                        verify_state_update,
                                    }
                                }
                                EffectDecision::Confirm => {
                                    let approval = self.effects.queue_approval_for_tool(
                                        session_id,
                                        eff,
                                        Some(tc.id.clone()),
                                        Some(wire_name),
                                    );
                                    ToolExecResult::Pending { approval }
                                }
                                EffectDecision::Deny => {
                                    let outcome = self.effects.record_denied(
                                        session_id,
                                        &eff,
                                        "denied by Modesty effect policy",
                                    );
                                    ToolExecResult::Denied {
                                        tc,
                                        wire_name,
                                        outcome,
                                    }
                                }
                            }
                        };

                        if let Some(limit) = call_timeout {
                            match tokio::time::timeout(limit, run_single).await {
                                Ok(res) => res,
                                Err(_) => ToolExecResult::Executed {
                                    tc: tc_for_timeout,
                                    wire_name: wire_for_timeout,
                                    outcome: EffectOutcome {
                                        ok: false,
                                        status: "timeout".to_string(),
                                        output: format!(
                                            "Error: tool call timed out after {}s",
                                            limit.as_secs()
                                        ),
                                        audit_id: Uuid::new_v4().to_string(),
                                    },
                                    verified_diff: false,
                                    verify_state_update: None,
                                },
                            }
                        } else {
                            run_single.await
                        }
                    }
                },
                |serial_idx, res| {
                    if matches!(res, ToolExecResult::Pending { .. }) {
                        let d = &descriptors[serial_idx];
                        let mut st = pending_approval_paths
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        match d.mutability {
                            ToolMutability::FileWrite => st.0.push(d.target_path.clone()),
                            ToolMutability::GlobalSideEffect => st.1 = true,
                            ToolMutability::ReadOnly => {}
                        }
                    }
                },
            )
            .await;

            let mut paused_for_approval = false;
            let mut round_had_mutation = false;
            for (slot_idx, slot_outcome) in exec_report.outcomes.into_iter().enumerate() {
                match slot_outcome {
                    CallSlotOutcome::Completed(res) => {
                        total_client_tools += 1;
                        let exec_tool_name = match &res {
                            ToolExecResult::Executed { tc, .. }
                            | ToolExecResult::Denied { tc, .. } => Some(tc.name.as_str()),
                            ToolExecResult::Pending { approval } => approval.tool_name.as_deref(),
                        };
                        if exec_tool_name.is_some_and(modesty_rsi::is_tir_bypass_candidate_tool) {
                            total_tir_bypass_candidates += 1;
                        }
                        match res {
                            ToolExecResult::Executed {
                                tc,
                                wire_name,
                                mut outcome,
                                verified_diff,
                                verify_state_update,
                            } => {
                                if let Some(v) = verify_state_update {
                                    match v {
                                        VerifyStateUpdate::Mutated(paths) => {
                                            round_had_mutation = true;
                                            any_mutation_applied = true;
                                            last_verify_passed = false;
                                            verify_tracker
                                                .record_mutation(&paths, tc.name == "write_file");
                                        }
                                        VerifyStateUpdate::VerifyPassed => {
                                            saw_verify_cmd = true;
                                            if !round_had_mutation {
                                                last_verify_passed = true;
                                                verify_tracker.record_verify_outcome(true);
                                            }
                                        }
                                        VerifyStateUpdate::VerifyFailed => {
                                            saw_verify_cmd = true;
                                            last_verify_passed = false;
                                            verify_tracker.record_verify_outcome(false);
                                        }
                                    }
                                }
                                if outcome.ok && tc.name == "file_attach" {
                                    if let Some((p, _)) = extract_file_attach_path(&tc) {
                                        verify_tracker.record_attach(&p);
                                    }
                                }
                                if outcome.ok
                                    && matches!(
                                        tc.name.as_str(),
                                        "edit_file" | "write_file" | "apply_verified_diff"
                                    )
                                {
                                    any_mutation_applied = true;
                                }
                                if !outcome.ok {
                                    outer_tool_error_count =
                                        outer_tool_error_count.saturating_add(1);
                                    failed_tool_names.insert(tc.name.clone());
                                } else if failed_tool_names.remove(&tc.name) {
                                    outer_tool_recovery_count =
                                        outer_tool_recovery_count.saturating_add(1);
                                }
                                if verified_diff {
                                    verified_diff_applied = true;
                                }
                                // Track repeated identical errors on executed tools (skip already loop-blocked/deferred entries).
                                if !matches!(outcome.status.as_str(), "loop_blocked" | "deferred") {
                                    if let Some(err_warn) = loop_guard.record_after_exec(
                                        &tc.name,
                                        outcome.ok,
                                        &outcome.output,
                                    ) {
                                        outcome.output.push_str(&err_warn);
                                        pending_tir_nudge = Some(format!(
                                            "[Harness note: `{}` failed repeatedly with the same error and was disabled for this turn. Switch to a different tool or answer the user directly.]",
                                            tc.name
                                        ));
                                    }
                                }
                                // Module 8: Smart output offloading (> 6 KB or > 120 lines)
                                outcome.output = offload_large_tool_output(
                                    &data_dir,
                                    session_id,
                                    &tc.name,
                                    &outcome.output,
                                );
                                let _ = tx.send(StreamEvent::ToolExecuted {
                                    tool: tc.name.clone(),
                                    outcome: outcome.clone(),
                                });
                                if tc.name == "file_attach" && outcome.ok {
                                    if let Some((path, label)) = extract_file_attach_path(&tc) {
                                        let expanded = ModestyConfig::expand_path(&path);
                                        let canon =
                                            std::fs::canonicalize(&expanded).unwrap_or(expanded);
                                        let path = canon.to_string_lossy().to_string();
                                        let p = std::path::Path::new(&path);
                                        let name = p
                                            .file_name()
                                            .map(|n| n.to_string_lossy().to_string())
                                            .unwrap_or_else(|| path.clone());
                                        let size =
                                            std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                                        let _ = tx.send(StreamEvent::FileAttached {
                                            path: path.clone(),
                                            label,
                                            name,
                                            size,
                                        });
                                    }
                                }
                                let tool_images = if outcome.ok {
                                    extract_tool_result_images(&outcome.output, &data_dir)
                                } else {
                                    None
                                };
                                let tool_msg = ChatMessage {
                                    role: "tool".to_string(),
                                    content: outcome.output,
                                    reasoning_content: None,
                                    tool_call_id: Some(tc.id),
                                    name: Some(wire_name),
                                    tool_calls: None,
                                    images: tool_images,
                                    tir_hops: None,
                                };
                                self.sessions.append_message(session_id, &tool_msg).await?;
                                messages.push(tool_msg);
                            }
                            ToolExecResult::Denied {
                                tc,
                                wire_name,
                                outcome,
                            } => {
                                let _ =
                                    loop_guard.record_after_exec(&tc.name, false, &outcome.output);
                                let _ = tx.send(StreamEvent::ToolExecuted {
                                    tool: tc.name.clone(),
                                    outcome: outcome.clone(),
                                });
                                let tool_msg = ChatMessage {
                                    role: "tool".to_string(),
                                    content: format!("DENIED: {}", outcome.output),
                                    reasoning_content: None,
                                    tool_call_id: Some(tc.id),
                                    name: Some(wire_name),
                                    tool_calls: None,
                                    images: None,
                                    tir_hops: None,
                                };
                                self.sessions.append_message(session_id, &tool_msg).await?;
                                messages.push(tool_msg);
                            }
                            ToolExecResult::Pending { approval } => {
                                let _ = tx.send(StreamEvent::ToolCallPending { approval });
                                paused_for_approval = true;
                            }
                        }
                    }
                    CallSlotOutcome::Cancelled => {
                        let (tc_id, tc_name) = &pending_tool_calls[slot_idx];
                        let msg =
                            "[cancelled: turn stopped while tool call was in flight]".to_string();
                        let _ = tx.send(StreamEvent::ToolExecuted {
                            tool: tc_name.clone(),
                            outcome: EffectOutcome {
                                ok: false,
                                status: "cancelled".to_string(),
                                output: msg.clone(),
                                audit_id: Uuid::new_v4().to_string(),
                            },
                        });
                        let closed_msg = ChatMessage {
                            role: "tool".to_string(),
                            content: msg,
                            reasoning_content: None,
                            tool_call_id: Some(tc_id.clone()),
                            name: Some(tc_name.clone()),
                            tool_calls: None,
                            images: None,
                            tir_hops: None,
                        };
                        let _ = self.sessions.append_message(session_id, &closed_msg).await;
                        messages.push(closed_msg);
                    }
                    CallSlotOutcome::NotRun => {
                        let (tc_id, tc_name) = &pending_tool_calls[slot_idx];
                        let msg =
                            "[not executed: turn cancelled before tool call started]".to_string();
                        let _ = tx.send(StreamEvent::ToolExecuted {
                            tool: tc_name.clone(),
                            outcome: EffectOutcome {
                                ok: false,
                                status: "not_run".to_string(),
                                output: msg.clone(),
                                audit_id: Uuid::new_v4().to_string(),
                            },
                        });
                        let closed_msg = ChatMessage {
                            role: "tool".to_string(),
                            content: msg,
                            reasoning_content: None,
                            tool_call_id: Some(tc_id.clone()),
                            name: Some(tc_name.clone()),
                            tool_calls: None,
                            images: None,
                            tir_hops: None,
                        };
                        let _ = self.sessions.append_message(session_id, &closed_msg).await;
                        messages.push(closed_msg);
                    }
                }
            }

            if !exec_report.cancelled
                && !paused_for_approval
                && self.config.resource_meter_enabled
                && messages.last().is_some_and(|m| m.role == "tool")
            {
                let est_ctx = estimate_messages_tokens(&messages);
                let meter = format_turn_resource_meter(
                    round + 1,
                    max_rounds,
                    turn_started_at.elapsed(),
                    last_round_context_tokens,
                    est_ctx,
                    compact_threshold,
                );
                if let Some(last_tool_msg) = messages.last_mut() {
                    last_tool_msg.content.push_str(&meter);
                }
            }

            if exec_report.cancelled {
                cancelled = true;
                break;
            }

            if paused_for_approval {
                break;
            }
            if *cancel_rx.borrow() {
                cancelled = true;
                break;
            }
            if loop_guard.should_force_wrap_up() {
                hit_loop_guard = true;
                let _ = tx.send(StreamEvent::ReasoningDelta {
                    text: "\n[Harness: loop guard tripped repeatedly — switching to final text-only response]\n".to_string(),
                });
                break;
            }
            if should_emit_tir_bypass_nudge(
                model_profile.is_tir,
                tir_bypass_nudge_sent,
                all_tir_hops.len(),
                total_tir_bypass_candidates,
                pending_tir_nudge.is_some(),
            ) {
                tir_bypass_nudge_sent = true;
                let mode = std::env::var("MODESTY_TIR_ADVICE").unwrap_or_default();
                pending_tir_nudge = tir_read_advice(&mode).map(str::to_owned);
            }
            if round + 1 == max_rounds {
                hit_round_cap = true;
            }
        }

        // Guaranteed final summary turn if we reached max_tool_rounds or tripped the loop guard
        // right after a tool call so the user never sees a silent mid-task stop.
        if (hit_round_cap || hit_loop_guard) && !cancelled {
            let wrap_note = if hit_loop_guard {
                "[Harness escalation packet: tool loop guard stopped repeated stuck tool calls for this turn. Do not call more tools. Structure your reply cleanly with three brief headings: (1) **Verified Progress** (only tool-proven facts), (2) **Blocker & What Was Tried**, and (3) **Decision Needed** from the owner.]".to_string()
            } else {
                format!(
                    "[Harness escalation packet: reached {max_rounds}-round tool cap for this turn. Do not call more tools. Structure your reply cleanly with three brief headings: (1) **Verified Progress** (only tool-proven facts), (2) **Blocker / Remaining Work**, and (3) **Decision Needed** to continue.]"
                )
            };
            messages.push(ChatMessage {
                role: "user".to_string(),
                content: wrap_note,
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            });
            let mut wrap_opts = basalt_opts.clone();
            wrap_opts.max_tokens_override = Some(
                wrap_opts
                    .max_tokens_override
                    .map(|m| m.min(2048))
                    .unwrap_or(2048),
            );
            // Clamp wrap-up thinking to Low (preserving Off) so High/Max reasoning cannot burn
            // the entire 2048-token cap and produce an empty final answer.
            let wrap_thinking = match active_thinking {
                ThinkingLevel::Off => ThinkingLevel::Off,
                ThinkingLevel::Low
                | ThinkingLevel::Medium
                | ThinkingLevel::High
                | ThinkingLevel::Max => ThinkingLevel::Low,
            };
            let wrap_res = tokio::select! {
                biased;
                _ = wait_turn_cancelled(&mut cancel_rx) => {
                    cancelled = true;
                    Err(anyhow::anyhow!("cancelled"))
                }
                r = self.basalt.stream_chat_with_options(
                    &active_model,
                    wrap_thinking,
                    &messages,
                    &[],
                    &wrap_opts,
                    tx.clone(),
                ) => r,
            };
            if let Ok(wrap) = wrap_res {
                total_prompt_tokens += wrap.prompt_tokens;
                peak_prompt_tokens = peak_prompt_tokens.max(wrap.prompt_tokens);
                total_completion_tokens += wrap.completion_tokens;
                let wrap_ctx_tokens = wrap.prompt_tokens.saturating_add(wrap.completion_tokens);
                if wrap_ctx_tokens > 0 {
                    last_round_context_tokens = wrap_ctx_tokens;
                }
                total_cached_prompt_tokens += wrap.cached_prompt_tokens;
                total_reasoning_tokens += wrap.reasoning_tokens;
                if wrap.completion_tokens > 0 && wrap.decode_elapsed_s > 0.0 {
                    total_decode_tokens += wrap.completion_tokens;
                    total_decode_elapsed_s += wrap.decode_elapsed_s;
                }
                if wrap.decode_tok_s > 0.0 {
                    last_decode_tok_s = wrap.decode_tok_s;
                }
                if !wrap.content.is_empty() {
                    final_content = wrap.content.clone();
                }
                let assistant = ChatMessage {
                    role: "assistant".to_string(),
                    content: wrap.content,
                    reasoning_content: if wrap.reasoning.is_empty() {
                        None
                    } else {
                        Some(wrap.reasoning)
                    },
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: if wrap.tir_hops.is_empty() {
                        None
                    } else {
                        Some(wrap.tir_hops)
                    },
                };
                let _ = self.sessions.append_message(session_id, &assistant).await;
            }
        }

        let turn_decode_tok_s = if total_decode_tokens > 0 && total_decode_elapsed_s > 0.0 {
            total_decode_tokens as f64 / total_decode_elapsed_s
        } else {
            last_decode_tok_s
        };
        let tir_err_count = all_tir_hops.iter().filter(|h| !h.ok).count() as u32;
        let tir_ok_after_err = all_tir_hops
            .windows(2)
            .filter(|w| !w[0].ok && w[1].ok)
            .count() as u32;
        let tir_sandbox_test_passed = all_tir_hops
            .iter()
            .rev()
            .find(|h| h.tool == "sandbox_test")
            .map(|h| h.ok);
        if let Some(passed) = tir_sandbox_test_passed {
            saw_verify_cmd = true;
            if passed && !last_verify_passed {
                last_verify_passed = true;
            }
        }
        if any_mutation_applied && saw_verify_cmd && last_verify_passed {
            verified_diff_applied = true;
        }
        let tool_error_count = outer_tool_error_count.saturating_add(tir_err_count);
        let tool_recovery_count = outer_tool_recovery_count.saturating_add(tir_ok_after_err);
        let verify_cmd_passed = if saw_verify_cmd {
            Some(last_verify_passed)
        } else {
            None
        };
        let outcome_status = if cancelled {
            "cancelled"
        } else if final_content.trim().is_empty()
            || verify_cmd_passed == Some(false)
            || (tool_error_count > 0 && tool_recovery_count == 0 && !failed_tool_names.is_empty())
        {
            "failed"
        } else if tool_error_count > 0 {
            "recovered"
        } else {
            "success"
        }
        .to_string();
        let turn_wall_ms = turn_started_at.elapsed().as_millis() as u64;
        let mut trace = TurnTrace {
            id: Uuid::new_v4().to_string(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            model: active_model,
            prompt_preview: prompt_label.chars().take(240).collect(),
            response_preview: final_content.chars().take(240).collect(),
            prompt_tokens: total_prompt_tokens,
            completion_tokens: total_completion_tokens,
            context_tokens: last_round_context_tokens,
            peak_prompt_tokens,
            cached_prompt_tokens: total_cached_prompt_tokens,
            reasoning_tokens: total_reasoning_tokens,
            decode_tok_s: turn_decode_tok_s,
            tir_hops: all_tir_hops,
            kv_rollbacks: total_kv_rollbacks,
            kv_tokens_reclaimed: total_kv_reclaimed,
            kv_folds: total_kv_folds,
            kv_tokens_saved: total_kv_saved,
            outer_kv_tokens_saved,
            client_tool_calls: total_client_tools,
            tir_bypass_candidates: Some(total_tir_bypass_candidates),
            verified_diff_applied,
            user_feedback: None,
            anomaly_tags: Vec::new(),
            outcome_status,
            tool_error_count,
            tool_recovery_count,
            verify_cmd_passed,
            user_corrected_next: false,
            turn_wall_ms,
        };
        trace.anomaly_tags = modesty_rsi::classify_anomalies(&trace);
        for tag in extra_anomaly_tags {
            if !trace.anomaly_tags.iter().any(|t| t == &tag) {
                trace.anomaly_tags.push(tag);
            }
        }
        if any_mutation_applied
            && verify_tracker.mutations_since_verify > 0
            && !trace
                .anomaly_tags
                .iter()
                .any(|t| t == "unverified_mutation")
        {
            trace.anomaly_tags.push("unverified_mutation".to_string());
        }

        let redactor_snap = self
            .redactor
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| SecretRedactor::default_patterns());
        // HARD INVARIANT (Pillar 5): scopes with `no_rsi_export = true` (e.g. accounting, personal)
        // never write full trajectories into rsi.db / RSI training exports.
        let scope_label = active_scope
            .as_ref()
            .map(|s| s.name.as_str())
            .unwrap_or("default");
        if should_record_rsi_for_scope(active_scope.as_ref()) {
            self.rsi
                .record_turn_scoped(&trace, &redactor_snap, scope_label, true)?;
        }
        // Non-blocking async retain of completed turn to Hindsight (routed to active scope's bank, scrubbed of secrets).
        if !cancelled
            && self.hindsight.auto_retain
            && !final_content.trim().is_empty()
            && prompt_label != "[continued after approval]"
            && prompt_label.len() >= 8
        {
            let scrubbed_user = redactor_snap.scrub(prompt_label);
            let scrubbed_asst = redactor_snap.scrub(&final_content);
            let clipped_user: String = scrubbed_user.chars().take(1200).collect();
            let clipped_asst: String = scrubbed_asst.chars().take(1800).collect();
            let summary = format!("User: {clipped_user}\nModesty: {clipped_asst}");
            let hs = self.hindsight_for_scope(active_scope.as_ref());
            let doc_id = format!("modesty-session-{session_id}-{turn_id}");
            tokio::spawn(async move {
                let _ = hs
                    .retain(&summary, Some("Modesty conversation turn"), Some(&doc_id))
                    .await;
            });
        }
        // Non-blocking async model-based session titling on the first completed turn of a session.
        // Uses the fast local model (thinking=off, TIR=off, max_tokens=32) so it never delays the
        // user's reply and never overwrites a manual rename.
        let user_turn_count = messages.iter().filter(|m| m.role == "user").count();
        let is_private_scope = active_scope.as_ref().is_some_and(|s| s.no_rsi_export);
        if !cancelled
            && !is_private_scope
            && user_turn_count == 1
            && !final_content.trim().is_empty()
            && prompt_label != "[continued after approval]"
            && !prompt_label.trim().is_empty()
        {
            let expected_placeholder = self
                .sessions
                .get_session_title(session_id)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            // Only invoke the background LLM title generator when the session still carries an
            // auto-generated placeholder ("", "New session", or the 44-char prompt prefix written
            // by `append_message`), never clobbering explicitly named sessions.
            let auto_prefix = {
                let mut cleaned = String::with_capacity(48);
                let mut chars_taken = 0usize;
                for word in prompt_label.split_whitespace() {
                    if chars_taken >= 44 {
                        break;
                    }
                    if !cleaned.is_empty() {
                        cleaned.push(' ');
                        chars_taken += 1;
                    }
                    for ch in word.chars() {
                        if chars_taken >= 44 {
                            break;
                        }
                        cleaned.push(ch);
                        chars_taken += 1;
                    }
                }
                cleaned
            };
            let is_auto_placeholder = expected_placeholder.is_empty()
                || expected_placeholder == "New session"
                || expected_placeholder == auto_prefix;
            if is_auto_placeholder {
                let title_model = if matches!(
                    tool_adapt::ModelProfile::from_model_and_tir_mode(
                        &self.config.model,
                        &self.config.tir_mode,
                    )
                    .provider,
                    tool_adapt::ProviderKind::BasaltTir | tool_adapt::ProviderKind::LocalOpenAi
                ) {
                    self.config.model.clone()
                } else {
                    trace.model.clone()
                };
                let clipped_user: String = redactor_snap
                    .scrub(prompt_label)
                    .chars()
                    .take(420)
                    .collect();
                let clipped_asst: String = redactor_snap
                    .scrub(&final_content)
                    .chars()
                    .take(420)
                    .collect();
                let basalt_cl = self.basalt.clone();
                let sessions_cl = Arc::clone(&self.sessions);
                let sid_cl = session_id.to_string();
                tokio::spawn(async move {
                    let title_msgs = vec![
                        ChatMessage {
                            role: "system".to_string(),
                            content: "Generate a concise, natural 3 to 6 word title for this conversation thread. Reply with ONLY the title text — no quotes, no prefixes, no markdown, and no trailing period.".to_string(),
                            reasoning_content: None,
                            tool_call_id: None,
                            name: None,
                            tool_calls: None,
                            images: None,
                            tir_hops: None,
                        },
                        ChatMessage {
                            role: "user".to_string(),
                            content: format!(
                                "User message:\n{clipped_user}\n\nAssistant reply:\n{clipped_asst}"
                            ),
                            reasoning_content: None,
                            tool_call_id: None,
                            name: None,
                            tool_calls: None,
                            images: None,
                            tir_hops: None,
                        },
                    ];
                    let title_opts = BasaltRequestOptions {
                        session_header: Some(format!(
                            "title_{}",
                            &sid_cl[..sid_cl.floor_char_boundary(8.min(sid_cl.len()))]
                        )),
                        temperature: Some(0.2),
                        kiln_priority: Some("background".to_string()),
                        max_tokens_override: Some(32),
                        disable_tir: true,
                        ..BasaltRequestOptions::default()
                    };
                    let (noop_tx, _noop_rx) = tokio::sync::mpsc::unbounded_channel();
                    if let Ok(Ok(comp)) = tokio::time::timeout(
                        std::time::Duration::from_secs(12),
                        basalt_cl.stream_chat_with_options(
                            &title_model,
                            ThinkingLevel::Off,
                            &title_msgs,
                            &[],
                            &title_opts,
                            noop_tx,
                        ),
                    )
                    .await
                    {
                        if let Some(clean_title) = clean_generated_session_title(&comp.content) {
                            let _ = sessions_cl
                                .rename_session_if_unchanged(
                                    &sid_cl,
                                    &expected_placeholder,
                                    &clean_title,
                                )
                                .await;
                        }
                    }
                });
            }
        }
        // Module 5: Stop lifecycle hook on turn completion
        let _ = self
            .effects
            .run_hooks(
                HookEvent::Stop,
                session_id,
                "turn_stop",
                None,
                scope_name.as_deref(),
                json!({
                    "prompt_preview": trace.prompt_preview,
                    "client_tool_calls": trace.client_tool_calls,
                    "verified_diff_applied": trace.verified_diff_applied,
                }),
            )
            .await;
        let _ = tx.send(StreamEvent::Done {
            trace: trace.clone(),
        });
        Ok(trace)
    }

    pub async fn decide_approval(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<EffectOutcome> {
        let (_sid, outcome) = self.decide_approval_inner(approval_id, approve, tx).await?;
        Ok(outcome)
    }

    pub async fn decide_and_continue(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<EffectOutcome> {
        let (session_id, outcome) = self
            .decide_approval_inner(approval_id, approve, tx.clone())
            .await?;
        if !self.effects.has_pending_for_session(&session_id) {
            self.continue_turn(&session_id, tx).await?;
        }
        Ok(outcome)
    }

    async fn decide_approval_inner(
        &self,
        approval_id: &str,
        approve: bool,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<(String, EffectOutcome)> {
        let pending = self
            .effects
            .take_pending(approval_id)
            .ok_or_else(|| anyhow::anyhow!("pending approval not found: {}", approval_id))?;
        let tool = pending
            .tool_name
            .clone()
            .unwrap_or_else(|| pending.request.kind_name().to_string());
        let active_scope = self.resolve_scope(Some(&pending.session_id)).await?;
        let mut created_checkpoint: Option<CheckpointInfo> = None;
        let mut outcome = if approve {
            if let Err(e) =
                enforce_scope_for_effect(active_scope.as_ref(), &self.config.cwd, &pending.request)
            {
                self.effects
                    .record_denied(&pending.session_id, &pending.request, &e.to_string())
            } else {
                // Module 6: Snapshot git working tree before approved file mutations
                if matches!(
                    pending.request,
                    EffectRequest::WriteFile { .. }
                        | EffectRequest::EditFile { .. }
                        | EffectRequest::ApplyVerifiedDiff { .. }
                ) && enforce_scope_path_for_def(
                    active_scope.as_ref(),
                    self.checkpoints.repo_dir(),
                )
                .is_ok()
                {
                    let mgr = self.checkpoints.clone();
                    let sid_cp = pending.session_id.clone();
                    let tid_cp = format!(
                        "approved-{}-{}",
                        Utc::now().format("%Y%m%d%H%M%S"),
                        &Uuid::new_v4().to_string()[..6]
                    );
                    let lbl_cp = pending.summary.clone();
                    if let Ok(Ok(Some(cp))) = tokio::task::spawn_blocking(move || {
                        mgr.create_checkpoint(&sid_cp, &tid_cp, &lbl_cp)
                    })
                    .await
                    {
                        created_checkpoint = Some(cp);
                    }
                }
                let mut out = self
                    .execute_effect_with_plugins(
                        &pending.session_id,
                        &pending.request,
                        "approved",
                        active_scope.as_ref(),
                    )
                    .await;
                // Module 5: PostToolUse hooks on approved mutating tools
                let target_path = match &pending.request {
                    EffectRequest::WriteFile { path, .. }
                    | EffectRequest::EditFile { path, .. } => Some(path.as_str()),
                    EffectRequest::ApplyVerifiedDiff { repo_dir, .. } => Some(repo_dir.as_str()),
                    _ => None,
                };
                if matches!(
                    pending.request,
                    EffectRequest::WriteFile { .. }
                        | EffectRequest::EditFile { .. }
                        | EffectRequest::ApplyVerifiedDiff { .. }
                        | EffectRequest::ExecCommand { .. }
                ) {
                    let scope_name = active_scope.as_ref().map(|s| s.name.as_str());
                    let post = self
                        .effects
                        .run_hooks(
                            HookEvent::PostToolUse,
                            &pending.session_id,
                            &tool,
                            target_path,
                            scope_name,
                            json!({"approved": true, "ok": out.ok, "status": out.status}),
                        )
                        .await;
                    if !post.feedback.trim().is_empty() {
                        let scrubbed_fb = self.scrub(post.feedback.trim());
                        out.output.push_str("\n\n[PostToolUse hook feedback]\n");
                        out.output.push_str(&scrubbed_fb);
                    }
                }
                out
            }
        } else {
            self.effects
                .record_denied(&pending.session_id, &pending.request, "denied by user")
        };
        if approve {
            outcome.output = offload_large_tool_output(
                &self.data_dir_path(),
                &pending.session_id,
                &tool,
                &outcome.output,
            );
        }
        let content = if approve {
            outcome.output.clone()
        } else {
            format!("DENIED BY USER: {}", outcome.output)
        };
        let tool_msg = ChatMessage {
            role: "tool".to_string(),
            content,
            reasoning_content: None,
            tool_call_id: Some(pending.tool_call_id.unwrap_or_else(|| pending.id.clone())),
            name: Some(tool.clone()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let _ = self
            .sessions
            .append_message(&pending.session_id, &tool_msg)
            .await;
        let _ = tx.send(StreamEvent::ToolExecuted {
            tool,
            outcome: outcome.clone(),
        });
        if let Some(cp) = created_checkpoint {
            let _ = tx.send(StreamEvent::CheckpointCreated {
                session_id: cp.session_id,
                turn_id: cp.turn_id,
                tree_hash: cp.tree_hash,
                label: cp.label,
            });
        }
        Ok((pending.session_id, outcome))
    }
}

/// Format a compact resource meter appended to the final tool output of a round so the model
/// sees real round budget, elapsed wall time, and context occupancy without mutating the KV prefix.
pub(crate) fn format_turn_resource_meter(
    round_completed: usize,
    max_rounds: usize,
    elapsed: std::time::Duration,
    measured_ctx_tokens: u64,
    estimated_ctx_tokens: usize,
    compact_threshold_tokens: usize,
) -> String {
    let elapsed_secs = elapsed.as_secs();
    let elapsed_str = format_compact_duration(elapsed_secs);
    let ctx_tokens = if measured_ctx_tokens > 0 {
        measured_ctx_tokens as usize
    } else {
        estimated_ctx_tokens
    };
    let ctx_k = (ctx_tokens as f64) / 1000.0;
    let thresh_k = (compact_threshold_tokens.max(1000) as f64) / 1000.0;
    let pct = ((ctx_tokens as f64 / compact_threshold_tokens.max(1) as f64) * 100.0)
        .round()
        .clamp(0.0, 999.0) as u32;
    let remaining_rounds = max_rounds.saturating_sub(round_completed);
    let warn = if remaining_rounds <= 3 {
        " · wrap up soon"
    } else if pct >= 85 {
        " · context high"
    } else {
        ""
    };
    format!(
        "\n[meter: round {round_completed}/{max_rounds} · elapsed {elapsed_str} · ctx ~{ctx_k:.1}k/{thresh_k:.0}k ({pct}%){warn}]"
    )
}

/// Format a compact resource meter for a subagent step showing step cap, elapsed vs hard wall-clock
/// deadline, and estimated context usage so subagents pace work and never hit timeouts blind.
pub(crate) fn format_subagent_resource_meter(
    current_step: usize,
    total_steps_cap: usize,
    elapsed: std::time::Duration,
    hard_wall_secs: u64,
    estimated_ctx_tokens: usize,
) -> String {
    let elapsed_secs = elapsed.as_secs();
    let remaining_secs = hard_wall_secs.saturating_sub(elapsed_secs);
    let elapsed_str = format_compact_duration(elapsed_secs);
    let wall_str = format_compact_duration(hard_wall_secs);
    let rem_str = format_compact_duration(remaining_secs);
    let ctx_k = (estimated_ctx_tokens as f64) / 1000.0;
    let remaining_steps = total_steps_cap.saturating_sub(current_step);
    let warn = if remaining_steps <= 2 || remaining_secs <= 60 {
        " · wrap up soon"
    } else {
        ""
    };
    format!(
        "\n[meter: step {current_step}/{total_steps_cap} · elapsed {elapsed_str}/{wall_str} ({rem_str} left) · ctx ~{ctx_k:.1}k{warn}]"
    )
}

fn format_compact_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m{s:02}s")
        }
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h{m:02}m")
    }
}

/// Strip Modesty's `[Attached image #...]` metadata suffix from a prompt label so
/// vision-inspect heuristics and the decision router see only the user's text.
fn strip_attached_image_markers(prompt: &str) -> String {
    let base = match prompt.find("[Attached image") {
        Some(idx) => &prompt[..idx],
        None => prompt,
    };
    base.trim().to_string()
}

/// Reads the `MODESTY_PHATIC_FAST_PATH` kill switch (`0`/`false`/`off` disables the fast path).
fn phatic_fast_path_disabled() -> bool {
    std::env::var("MODESTY_PHATIC_FAST_PATH")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
        })
}

/// Strict allowlist matching ONLY unambiguous short conversational greetings/gratitude/farewells
/// (e.g. `"hi"`, `"hello"`, `"good morning"`, `"thanks!"`, `"bye"`).
/// Deliberately excludes action follow-ups, confirmations, or denials (`"yes"`, `"ok"`, `"nope"`,
/// `"go on"`, `"do it"`, `"fix that"`) so multi-turn tasks always retain full reasoning depth.
pub(crate) fn is_trivial_greeting_or_phatic(clean_prompt: &str) -> bool {
    let trimmed = clean_prompt.trim();
    if trimmed.is_empty() || trimmed.len() > 40 || trimmed.contains('\n') {
        return false;
    }
    let norm = trimmed
        .to_ascii_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'");
    let stripped = norm
        .trim_matches(|c: char| matches!(c, '!' | '.' | '?' | ',' | ' ' | '\t'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    matches!(
        stripped.as_str(),
        "hi" | "hey"
            | "hello"
            | "heya"
            | "hiya"
            | "yo"
            | "sup"
            | "howdy"
            | "gm"
            | "morning"
            | "good morning"
            | "good afternoon"
            | "good evening"
            | "hi there"
            | "hey there"
            | "hello there"
            | "hi modesty"
            | "hey modesty"
            | "hello modesty"
            | "whats up"
            | "what's up"
            | "thanks"
            | "thank you"
            | "thx"
            | "ty"
            | "appreciate it"
            | "bye"
            | "goodbye"
            | "good night"
            | "goodnight"
            | "gn"
            | "see ya"
            | "see you"
            | "later"
    )
}

/// True when an image-bearing prompt is a straightforward visual inspection request
/// (bare photo, "what's this?", "describe/read/identify this", etc.) that should
/// answer directly with thinking disabled rather than burning seconds in `<think>`.
fn is_direct_vision_inspect_prompt(clean_prompt: &str) -> bool {
    let trimmed = clean_prompt.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().count() > 160 {
        return false;
    }
    let norm = trimmed
        .to_ascii_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'");
    // Multi-step coding / repo / tool / ops requests stay on normal reasoning.
    const DEEP_KEYWORDS: &[&str] = &[
        "fix",
        "debug",
        "refactor",
        "implement",
        "edit",
        "patch",
        "deploy",
        "commit",
        "push",
        "build",
        "compile",
        "test",
        "run ",
        "execute",
        "delete",
        "remove",
        "search",
        "grep",
        "repo",
        "codebase",
        "server",
        "service",
        "systemd",
        "config",
        "compare with",
        "check disk",
        "check git",
        "why is it failing",
        "stack trace",
        "traceback",
        "error log",
        "write a script",
        "write code",
    ];
    if DEEP_KEYWORDS.iter().any(|k| norm.contains(k)) {
        return false;
    }
    const INSPECT_PHRASES: &[&str] = &[
        "what is this",
        "what's this",
        "whats this",
        "what is that",
        "what's that",
        "whats that",
        "what is in",
        "what's in",
        "what do you see",
        "what does this say",
        "what does it say",
        "what color",
        "what shape",
        "what number",
        "what brand",
        "what model",
        "what kind of",
        "what type of",
        "describe",
        "identify",
        "recognize",
        "read this",
        "read the",
        "transcribe",
        "translate",
        "caption",
        "summarize this",
        "ocr",
        "who is this",
        "who's this",
        "where is this",
        "look at this",
        "tell me about this",
        "explain this image",
        "explain this photo",
        "explain this picture",
        "explain this screenshot",
        "is this",
    ];
    INSPECT_PHRASES.iter().any(|p| norm.contains(p))
}

/// Extract tool-returned screenshot image paths (from MCP image blocks saved by
/// `modesty-plugins` as `[tool_image_path: <path>]`, or JSON `screenshot_path`/`path`
/// returned by `browser_screenshot`) and encode them as `data:image/...;base64,...`
/// URLs so vision-capable models see screenshots directly inside the tool loop.
/// Only files inside Modesty's scratch directory or the OS temp dir are read.
fn extract_tool_result_images(output: &str, data_dir: &std::path::Path) -> Option<Vec<String>> {
    use base64::Engine as _;
    const MAX_IMAGES: usize = 2;
    const MAX_IMAGE_BYTES: u64 = 6 * 1024 * 1024;

    let mut candidate_paths: Vec<String> = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("[tool_image_path:") {
            if let Some(raw) = rest.strip_suffix(']') {
                let p = raw.trim();
                if !p.is_empty() {
                    candidate_paths.push(p.to_string());
                }
            }
        }
    }

    if candidate_paths.is_empty() {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(output.trim()) {
            for key in ["screenshot_path", "image_path", "path"] {
                if let Some(p) = val.get(key).and_then(|v| v.as_str()) {
                    let lower = p.to_ascii_lowercase();
                    if lower.ends_with(".png")
                        || lower.ends_with(".jpg")
                        || lower.ends_with(".jpeg")
                        || lower.ends_with(".webp")
                    {
                        candidate_paths.push(p.to_string());
                    }
                }
            }
        }
    }

    if candidate_paths.is_empty() {
        return None;
    }

    let mut allowed_roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(c) = std::fs::canonicalize(data_dir.join("scratch")) {
        allowed_roots.push(c);
    }
    if let Some(home) = dirs::home_dir() {
        if let Ok(c) = std::fs::canonicalize(home.join(".modesty").join("scratch")) {
            if !allowed_roots.contains(&c) {
                allowed_roots.push(c);
            }
        }
    }
    if let Ok(c) = std::fs::canonicalize(std::env::temp_dir()) {
        if !allowed_roots.contains(&c) {
            allowed_roots.push(c);
        }
    }

    let mut data_urls: Vec<String> = Vec::new();
    for raw in candidate_paths {
        if data_urls.len() >= MAX_IMAGES {
            break;
        }
        let Ok(canon) = std::fs::canonicalize(&raw) else {
            continue;
        };
        if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES {
            continue;
        }
        let mime = match canon
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("jpg") | Some("jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("png") => "image/png",
            _ => continue,
        };
        let Ok(bytes) = std::fs::read(&canon) else {
            continue;
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        data_urls.push(format!("data:{mime};base64,{encoded}"));
    }

    if data_urls.is_empty() {
        None
    } else {
        Some(data_urls)
    }
}

#[cfg(test)]
mod turn_loop_transport_tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;

    use modesty_secrets::SecretVault;

    use crate::config::ModelInfo;
    use crate::events::BasaltStatus;
    use crate::llm::{BoxFuture, LlmError, LlmTransport, TurnCompletion};
    use crate::tool_adapt::ModelProfile;

    pub(super) struct ScriptedCall {
        pub(super) messages_len: usize,
        pub(super) messages: Vec<ChatMessage>,
        pub(super) tools: Vec<Value>,
        pub(super) thinking: ThinkingLevel,
        pub(super) temperature: Option<f32>,
    }

    pub(super) enum ScriptedResponse {
        Ok(TurnCompletion),
        Err(LlmError),
    }

    pub(super) struct InMemoryTransport {
        responses: StdMutex<VecDeque<ScriptedResponse>>,
        pub(super) recorded: StdMutex<Vec<ScriptedCall>>,
        tir_mode: String,
    }

    impl InMemoryTransport {
        pub(super) fn new(responses: Vec<ScriptedResponse>) -> Self {
            Self::with_tir_mode(responses, "off")
        }

        pub(super) fn with_tir_mode(responses: Vec<ScriptedResponse>, tir_mode: &str) -> Self {
            Self {
                responses: StdMutex::new(responses.into()),
                recorded: StdMutex::new(Vec::new()),
                tir_mode: tir_mode.to_string(),
            }
        }
    }

    impl LlmTransport for InMemoryTransport {
        fn stream_chat_with_options<'a>(
            &'a self,
            _model: &'a str,
            thinking_level: ThinkingLevel,
            messages: &'a [ChatMessage],
            tools: &'a [Value],
            opts: &'a BasaltRequestOptions,
            tx: UnboundedSender<StreamEvent>,
        ) -> BoxFuture<'a, Result<TurnCompletion>> {
            if opts
                .session_header
                .as_deref()
                .is_some_and(|h| h.starts_with("title_"))
            {
                return Box::pin(async move { Ok(text_completion("Generated Title", "")) });
            }
            self.recorded.lock().unwrap().push(ScriptedCall {
                messages_len: messages.len(),
                messages: messages.to_vec(),
                tools: tools.to_vec(),
                thinking: thinking_level,
                temperature: opts.temperature,
            });
            let next = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(ScriptedResponse::Err(LlmError::Cancelled));
            Box::pin(async move {
                match next {
                    ScriptedResponse::Ok(comp) => {
                        if !comp.content.is_empty() {
                            let _ = tx.send(StreamEvent::ContentDelta {
                                text: comp.content.clone(),
                            });
                        }
                        Ok(comp)
                    }
                    ScriptedResponse::Err(err) => Err(err.into()),
                }
            })
        }

        fn fetch_models<'a>(&'a self, _fallback_model: &'a str) -> BoxFuture<'a, Vec<ModelInfo>> {
            Box::pin(async move { Vec::new() })
        }

        fn fetch_status<'a>(&'a self) -> BoxFuture<'a, BasaltStatus> {
            Box::pin(async move { BasaltStatus::default() })
        }

        fn model_profile(&self, model: &str) -> ModelProfile {
            ModelProfile::from_model_and_tir_mode(model, &self.tir_mode)
        }
    }

    pub(super) fn text_completion(text: &str, reasoning: &str) -> TurnCompletion {
        TurnCompletion {
            content: text.to_string(),
            reasoning: reasoning.to_string(),
            tool_calls: Vec::new(),
            tir_hops: Vec::new(),
            kv_rollbacks: 0,
            kv_tokens_reclaimed: 0,
            kv_folds: 0,
            kv_tokens_saved: 0,
            prompt_tokens: 100,
            completion_tokens: 10,
            cached_prompt_tokens: 0,
            reasoning_tokens: 0,
            decode_tok_s: 50.0,
            decode_elapsed_s: 0.2,
            kiln_loop_passes: 0,
            kiln_overlay_id: None,
            kiln_loop_mode: None,
            finish_reason: Some("stop".to_string()),
        }
    }

    #[tokio::test]
    async fn tool_round_echo_only_suppresses_an_exact_replay() {
        for (next, expected) in [
            ("blue", "blue"),
            ("blue sky", "blueblue sky"),
            ("red", "bluered"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let cfg = ModestyConfig {
                data_dir: dir.path().display().to_string(),
                cwd: dir.path().display().to_string(),
                tir_mode: "off".into(),
                model: "qwen4-35b-a3b".into(),
                ..ModestyConfig::default()
            };
            let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
            let mut first = text_completion("blue", "");
            first.tool_calls.push(ToolCall {
                id: "call_mem".into(),
                name: if next == "blue" {
                    "loop_track"
                } else {
                    "memory_update"
                }
                .into(),
                arguments: json!({"file":"MEMORY.md","mode":"append","content":"fixture"})
                    .to_string(),
                extra_content: None,
            });
            let transport = Arc::new(InMemoryTransport::new(vec![
                ScriptedResponse::Ok(first),
                ScriptedResponse::Ok(text_completion(next, "")),
            ]));
            rt.basalt.set_transport_override(Some(transport.clone()));
            let sid = rt.create_session().await;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            rt.run_turn(&sid, "Return only the word blue.", tx)
                .await
                .unwrap();
            assert_eq!(transport.recorded.lock().unwrap().len(), 2);
            let mut visible = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    visible.push_str(&text);
                }
            }
            assert_eq!(visible, expected);
        }
    }

    #[tokio::test]
    async fn turn_loop_compacts_and_retries_on_typed_context_overflow_without_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().to_string_lossy().to_string(),
            cwd: dir.path().to_string_lossy().to_string(),
            tir_mode: "off".to_string(),
            model: "qwen4-35b-a3b".to_string(),
            ..ModestyConfig::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Err(LlmError::ContextOverflow {
                provider: "basalt".to_string(),
                status: 400,
                body: "context overflow in prefill: pos=327220 + rows=512 > max_ctx=327680"
                    .to_string(),
            }),
            ScriptedResponse::Ok(text_completion("Compaction recovery succeeded.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));

        let sid = rt.create_session().await;
        // Seed long earlier history so compaction saves characters before retrying.
        let big_payload = "X".repeat(6000);
        for _ in 0..6 {
            rt.sessions
                .append_message(
                    &sid,
                    &ChatMessage {
                        role: "user".to_string(),
                        content: big_payload.clone(),
                        reasoning_content: None,
                        tool_call_id: None,
                        name: None,
                        tool_calls: None,
                        images: None,
                        tir_hops: None,
                    },
                )
                .await
                .unwrap();
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Summarize now", tx).await.unwrap();

        assert_eq!(
            transport.recorded.lock().unwrap().len(),
            2,
            "expected overflow retry after compaction"
        );
        let mut saw_compaction_notice = false;
        let mut saw_final_reply = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                StreamEvent::ReasoningDelta { text } if text.contains("context limit hit") => {
                    saw_compaction_notice = true;
                }
                StreamEvent::ContentDelta { text }
                    if text.contains("Compaction recovery succeeded.") =>
                {
                    saw_final_reply = true;
                }
                _ => {}
            }
        }
        assert!(saw_compaction_notice, "expected compaction notice event");
        assert!(saw_final_reply, "expected recovered assistant reply");
    }

    #[tokio::test]
    async fn turn_loop_escalates_empty_completion_retry_without_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().to_string_lossy().to_string(),
            cwd: dir.path().to_string_lossy().to_string(),
            tir_mode: "off".to_string(),
            model: "qwen4-35b-a3b".to_string(),
            thinking_level: ThinkingLevel::High,
            ..ModestyConfig::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(text_completion("", "thinking endlessly without output")),
            ScriptedResponse::Ok(text_completion("Recovered after empty retry.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));

        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Give answer", tx).await.unwrap();

        let calls = transport.recorded.lock().unwrap();
        assert_eq!(calls.len(), 2, "expected 1 empty retry pass");
        assert_eq!(calls[0].thinking, ThinkingLevel::High);
        assert_eq!(
            calls[1].thinking,
            ThinkingLevel::Low,
            "empty retry pass 1 after reasoning should step thinking down from High -> Low"
        );
        assert!(
            calls[1].temperature.is_some(),
            "empty retry pass 1 should adjust temperature"
        );
        assert!(
            calls[1].messages_len > calls[0].messages_len,
            "empty retry should append ephemeral nudge message"
        );
    }

    #[test]
    fn vision_inspect_prompt_detection() {
        assert!(is_direct_vision_inspect_prompt(""));
        assert!(is_direct_vision_inspect_prompt("What\u{2019}s this"));
        assert!(is_direct_vision_inspect_prompt("What is this?"));
        assert!(is_direct_vision_inspect_prompt(
            "Describe this photo briefly"
        ));
        assert!(is_direct_vision_inspect_prompt("Read this label for me"));
        assert_eq!(
            strip_attached_image_markers("What\u{2019}s this  [Attached image #1: foo.jpg]"),
            "What\u{2019}s this"
        );
        assert!(!is_direct_vision_inspect_prompt(
            "Fix this stack trace in server.rs and commit"
        ));
        assert!(!is_direct_vision_inspect_prompt(
            "What is this error in our systemd service config?"
        ));
    }
}

const LEGACY_ADVICE: &str = "[Harness note: you have made 4+ outer read/shell tool calls in this turn with 0 native TIR hops. Use native TIR / read-only tools (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`, or `sandbox_shell`) — and avoid chaining `;`/`&&` in `terminal` — so reads stay in-GPU.]";

const NEUTRAL_ADVICE: &str = "[Harness note: If repeated reads have not helped, try a different approach. If they have, use the evidence you gathered.]";

fn tir_read_advice(mode: &str) -> Option<&'static str> {
    let normalized = mode.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "silent" => None,
        "neutral" => Some(NEUTRAL_ADVICE),
        "" | "legacy" => Some(LEGACY_ADVICE),
        _ => {
            tracing::warn!(mode = %mode, "unknown MODESTY_TIR_ADVICE value; falling back to legacy");
            Some(LEGACY_ADVICE)
        }
    }
}

#[cfg(test)]
mod bm_advice_tests {
    use super::turn_loop_transport_tests::{text_completion, InMemoryTransport, ScriptedResponse};
    use super::*;
    use modesty_secrets::SecretVault;

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn bm_advice_modes() {
        const EXPECTED_LEGACY_LITERAL: &str = "[Harness note: you have made 4+ outer read/shell tool calls in this turn with 0 native TIR hops. Use native TIR / read-only tools (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`, or `sandbox_shell`) — and avoid chaining `;`/`&&` in `terminal` — so reads stay in-GPU.]";
        for silent_val in ["silent", "Silent", "SILENT", "  silent \n"] {
            assert_eq!(tir_read_advice(silent_val), None);
        }
        for neutral_val in ["neutral", "Neutral", " NEUTRAL "] {
            let hint = tir_read_advice(neutral_val).unwrap();
            assert!(hint.contains("different approach"));
            for forbidden in [
                "shell",
                "terminal",
                "fs_inspect",
                "kb_recall",
                "0 native",
                "in-GPU",
            ] {
                assert!(!hint.contains(forbidden));
            }
        }
        for mode in ["", "legacy", "LEGACY", "  legacy ", "bogus-mode"] {
            assert_eq!(tir_read_advice(mode), Some(EXPECTED_LEGACY_LITERAL));
        }
    }

    #[tokio::test]
    async fn bm_advice_outbound_request_respects_silent_and_neutral_modes() {
        let _guard = ENV_LOCK.lock().await;
        for (env_val, expect_present, expected_substr) in [
            ("SILENT", false, ""),
            (" Neutral ", true, "different approach"),
            ("", true, "4+ outer read/shell tool calls"),
        ] {
            if env_val.is_empty() {
                std::env::remove_var("MODESTY_TIR_ADVICE");
            } else {
                std::env::set_var("MODESTY_TIR_ADVICE", env_val);
            }

            let dir = tempfile::tempdir().unwrap();
            for i in 0..4 {
                std::fs::write(dir.path().join(format!("f{i}.txt")), format!("content {i}"))
                    .unwrap();
            }
            let cfg = ModestyConfig {
                data_dir: dir.path().display().to_string(),
                cwd: dir.path().display().to_string(),
                tir_mode: "native".into(),
                model: "qwen4-35b-a3b".into(),
                ..ModestyConfig::default()
            };
            let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

            // 4 outer read_file calls (0 native TIR hops) trigger the nudge before round 5.
            let mut responses = Vec::new();
            for i in 0..4 {
                let mut c = text_completion("", "");
                c.tool_calls.push(ToolCall {
                    id: format!("call_r{i}"),
                    name: "read_file".into(),
                    arguments: json!({"path": format!("f{i}.txt")}).to_string(),
                    extra_content: None,
                });
                responses.push(ScriptedResponse::Ok(c));
            }
            responses.push(ScriptedResponse::Ok(text_completion("All read.", "")));

            let transport = Arc::new(InMemoryTransport::with_tir_mode(responses, "native"));
            rt.basalt.set_transport_override(Some(transport.clone()));

            let sid = rt.create_session().await;
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            rt.run_turn(&sid, "Read the files.", tx).await.unwrap();

            let calls = transport.recorded.lock().unwrap();
            assert_eq!(
                calls.len(),
                5,
                "expected 4 tool rounds + 1 final round (mode={env_val:?})"
            );
            let fifth_user_msgs: Vec<&str> = calls[4]
                .messages
                .iter()
                .filter(|m| m.role == "user")
                .map(|m| m.content.as_str())
                .collect();
            let has_harness_note = fifth_user_msgs.iter().any(|c| c.contains("[Harness note:"));
            assert_eq!(
                has_harness_note, expect_present,
                "mode={env_val:?} fifth call user msgs={fifth_user_msgs:?}"
            );
            if expect_present {
                assert!(
                    fifth_user_msgs.iter().any(|c| c.contains(expected_substr)),
                    "mode={env_val:?} missing {expected_substr:?} in {fifth_user_msgs:?}"
                );
            }
        }
        std::env::remove_var("MODESTY_TIR_ADVICE");
    }
}

#[cfg(test)]
mod bm_prefix_memory_tests {
    use super::turn_loop_transport_tests::{text_completion, InMemoryTransport, ScriptedResponse};
    use super::*;
    use modesty_secrets::SecretVault;

    #[tokio::test]
    async fn bm_prefix_reuse_rebuilds_head_on_memory_replacement_and_withdrawal() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().display().to_string(),
            cwd: dir.path().display().to_string(),
            tir_mode: "native".into(),
            model: "qwen4-35b-a3b".into(),
            ..ModestyConfig::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

        // Warm cache on synthetic fact A.
        rt.write_memory_file("MEMORY.md", "- FACT_ALPHA_1213: port is 4001")
            .unwrap();

        let transport = Arc::new(InMemoryTransport::with_tir_mode(
            vec![
                ScriptedResponse::Ok(text_completion("turn1", "")),
                ScriptedResponse::Ok(text_completion("turn2", "")),
                ScriptedResponse::Ok(text_completion("turn3", "")),
                ScriptedResponse::Ok(text_completion("turn4", "")),
                ScriptedResponse::Ok(text_completion("turn5", "")),
                ScriptedResponse::Ok(text_completion("turn6", "")),
            ],
            "native",
        ));
        rt.basalt.set_transport_override(Some(transport.clone()));

        let sid = rt.create_session().await;
        let run = |msg: &str| {
            let rt_ref = &rt;
            let sid_ref = &sid;
            let msg_s = msg.to_string();
            async move {
                let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
                rt_ref.run_turn(sid_ref, &msg_s, tx).await.unwrap();
            }
        };

        // Turn 1: cold warm on A.
        run("t1").await;
        // Turn 2: unchanged -> message 0 & tool catalog byte-identical.
        run("t2").await;
        // Turn 3: safe append B -> message 0 stays byte-identical; B appears in tail note.
        rt.write_memory_file(
            "MEMORY.md",
            "- FACT_ALPHA_1213: port is 4001\n- FACT_BETA_1213: region is east",
        )
        .unwrap();
        run("t3").await;
        // Turn 4: unchanged after append -> message 0 STILL byte-identical; no duplicate tail note.
        run("t4").await;
        // Turn 5: destructive replacement with C -> message 0 MUST rebuild cleanly (has C, NOT A or B)
        // and stale pinned tail note containing B must be cleared.
        rt.write_memory_file("MEMORY.md", "- FACT_GAMMA_1213: port is 9009")
            .unwrap();
        run("t5").await;
        // Turn 6: clear / withdraw memory file -> message 0 MUST rebuild cleanly (no A, B, or C).
        rt.write_memory_file("MEMORY.md", "").unwrap();
        run("t6").await;

        let (sys4_rebuilt, sys5_cleared) = {
            let calls = transport.recorded.lock().unwrap();
            assert_eq!(calls.len(), 6);

            let sys = |idx: usize| -> &str { &calls[idx].messages[0].content };
            let tools_json =
                |idx: usize| -> String { serde_json::to_string(&calls[idx].tools).unwrap() };

            // 1. Warm A
            assert!(sys(0).contains("FACT_ALPHA_1213"));
            // 2. Unchanged: byte-identical message 0 and tool catalog.
            assert_eq!(sys(1), sys(0));
            assert_eq!(tools_json(1), tools_json(0));
            // 3. Safe append B: byte-identical message 0, tool catalog unchanged, B delivered in tail.
            assert_eq!(sys(2), sys(0));
            assert_eq!(tools_json(2), tools_json(0));
            assert!(
                calls[2].messages[1..]
                    .iter()
                    .any(|m| m.content.contains("FACT_BETA_1213")),
                "appended fact B must appear in dynamic tail"
            );
            // 4. Unchanged after append: byte-identical message 0, exactly one tail mention of B.
            assert_eq!(sys(3), sys(0));
            let beta_count_t4 = calls[3].messages[1..]
                .iter()
                .filter(|m| m.content.contains("FACT_BETA_1213"))
                .count();
            assert_eq!(
                beta_count_t4, 1,
                "pinned tail note for B must not duplicate"
            );

            // 5. Replacement with C: rebuilt head contains C and does NOT contain withdrawn A or B.
            assert_ne!(
                sys(4),
                sys(0),
                "destructive replacement must rebuild message 0"
            );
            assert!(sys(4).contains("FACT_GAMMA_1213"));
            assert!(
                !sys(4).contains("FACT_ALPHA_1213"),
                "stale fact A leaked into rebuilt head"
            );
            assert!(
                !sys(4).contains("FACT_BETA_1213"),
                "stale fact B leaked into rebuilt head"
            );
            assert!(
                !calls[4].messages[1..]
                    .iter()
                    .any(|m| m.content.contains("FACT_BETA_1213")),
                "stale pinned tail note for B must be cleared on destructive rebuild"
            );
            (sys(4).to_string(), sys(5).to_string())
        };

        // Compare rebuilt head on C against a fresh cold session's composition.
        let cold_sid = rt.create_session().await;
        rt.write_memory_file("MEMORY.md", "- FACT_GAMMA_1213: port is 9009")
            .unwrap();
        let (cold_sys_c, cold_delta_c) = rt
            .session_system_prompt_and_memory_delta(&cold_sid, None)
            .await;
        assert!(cold_delta_c.is_none());
        assert_eq!(
            sys4_rebuilt, cold_sys_c,
            "rebuilt head must match fresh cold composition"
        );

        // 6. Withdrawal / clear: rebuilt head has NONE of A, B, or C.
        assert_ne!(
            sys5_cleared, sys4_rebuilt,
            "clearing MEMORY.md must rebuild message 0"
        );
        assert!(!sys5_cleared.contains("FACT_ALPHA_1213"));
        assert!(!sys5_cleared.contains("FACT_BETA_1213"));
        assert!(!sys5_cleared.contains("FACT_GAMMA_1213"));
    }

    #[tokio::test]
    async fn bm_prefix_reuse_invalidates_on_scope_and_user_soul_changes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().display().to_string(),
            cwd: dir.path().display().to_string(),
            tir_mode: "native".into(),
            model: "qwen4-35b-a3b".into(),
            ..ModestyConfig::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let sid = rt.create_session().await;

        rt.write_memory_file("USER.md", "User prefers concise output.")
            .unwrap();
        let (sys_a, delta_a) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
        assert!(delta_a.is_none());
        assert!(sys_a.contains("User prefers concise output."));

        // Changing USER.md must rebuild the head (never serve stale USER.md).
        rt.write_memory_file("USER.md", "User prefers detailed tables.")
            .unwrap();
        let (sys_b, delta_b) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
        assert!(delta_b.is_none());
        assert!(!sys_b.contains("User prefers concise output."));
        assert!(sys_b.contains("User prefers detailed tables."));

        // Switching scope must rebuild the head and not spuriously reuse unscoped cache.
        let scope: crate::scopes::ScopeDefinition = serde_json::from_value(json!({
            "name": "private-lab",
            "no_rsi_export": true
        }))
        .unwrap();
        let (sys_scoped, _) = rt
            .session_system_prompt_and_memory_delta(&sid, Some(&scope))
            .await;
        let (sys_unscoped_again, _) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
        assert_eq!(sys_unscoped_again, sys_b);
        // Re-entering scope after unscoped rebuilds cleanly without leaking stale state.
        let (sys_scoped_2, _) = rt
            .session_system_prompt_and_memory_delta(&sid, Some(&scope))
            .await;
        assert_eq!(sys_scoped, sys_scoped_2);
    }

    #[test]
    fn phatic_greeting_classifier_matches_greetings_and_rejects_tasks() {
        for p in [
            "Hi",
            "hello!",
            "  Good   morning. ",
            "Thanks!",
            "thank you",
            "Hey Modesty!",
            "What\u{2019}s up?",
            "gn",
        ] {
            assert!(
                is_trivial_greeting_or_phatic(p),
                "expected phatic match for {p:?}"
            );
        }
        for p in [
            "",
            "yes",
            "ok",
            "nope",
            "go on",
            "do it",
            "fix that",
            "Hi, can you check the server?",
            "Thanks! Now run cargo test",
            "Hello\ncheck disk space",
        ] {
            assert!(
                !is_trivial_greeting_or_phatic(p),
                "must NOT classify task/follow-up as phatic: {p:?}"
            );
        }
    }
}

#[cfg(test)]
mod verification_telemetry_tests {
    use super::{is_verifiable_code_path, is_verification_command};

    #[test]
    fn is_verification_command_accepts_all_real_repo_gates() {
        for cmd in [
            "cargo check",
            "cargo test",
            "cargo clippy --all-targets -- -D warnings",
            "cargo fmt --all -- --check",
            "cargo build --release",
            "cargo kani --offline",
            "python3 scripts/ci_local.py --offline",
            "./ci_local.py",
            "python3 scripts/verify_desktop.py --mode headless",
            "node desktop/check.mjs",
            "node --check desktop/app.js",
            "node --test desktop/tests/unit.test.mjs",
            "pytest -q",
            "python3 -m unittest discover",
            "python3 -m py_compile scripts/verify_desktop.py",
            "bash -n scripts/deploy_onyx.sh",
            "sh -n scripts/self_rebuild.sh",
            "tlc Model.tla",
            "npm test",
            "npm run check",
            "tsc --noEmit",
            "swift test",
            "go test ./...",
        ] {
            assert!(
                is_verification_command(cmd),
                "must recognize real verification command: {cmd}"
            );
        }
    }

    #[test]
    fn is_verification_command_rejects_reads_and_echoes() {
        for cmd in ["ls", "git status", "cat foo.rs", "echo cargo test"] {
            assert!(
                !is_verification_command(cmd),
                "must reject non-verification command: {cmd}"
            );
        }
    }

    #[test]
    fn is_verifiable_code_path_covers_code_ui_build_and_config() {
        for path in [
            "src/main.rs",
            "desktop/app.js",
            "desktop/style.css",
            "desktop/index.html",
            "scripts/ci_local.py",
            "scripts/deploy_onyx.sh",
            "Cargo.toml",
        ] {
            assert!(is_verifiable_code_path(path), "must be verifiable: {path}");
        }
    }

    #[test]
    fn is_verifiable_code_path_excludes_plain_notes_and_prose() {
        for path in [
            "notes.md",
            "scratch.txt",
            "run.log",
            "data.csv",
            "events.jsonl",
        ] {
            assert!(
                !is_verifiable_code_path(path),
                "plain prose must not demand verification: {path}"
            );
        }
    }

    #[test]
    fn is_verifiable_code_path_fails_safe_on_missing_or_unknown_paths() {
        assert!(is_verifiable_code_path(""));
        assert!(is_verifiable_code_path("   "));
        assert!(is_verifiable_code_path("README")); // no extension -> fail-safe
        assert!(is_verifiable_code_path("md")); // bare name without dot -> fail-safe
        assert!(is_verifiable_code_path("Cargo.lock"));
    }
}
