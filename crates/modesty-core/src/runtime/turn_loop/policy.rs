use std::path::{Path, PathBuf};

use crate::config::ThinkingLevel;
use crate::scopes::{VerificationMode, VerificationProfile};
use crate::sentinel::is_verification_tir_hop;
use modesty_rsi::TirHopRecord;
pub(crate) fn effective_compact_threshold(context_window: usize) -> usize {
    let ctx = if context_window >= 16_384 {
        context_window
    } else {
        262_144
    };
    ctx.saturating_mul(70)
        .saturating_div(100)
        .clamp(16_000, 1_000_000)
}
/// Low-watermark message token target for intra-turn compaction hysteresis (~75% of the
/// high-watermark threshold, minus serialized tool schemas). Compacting down to this target
/// leaves headroom so long turns do not re-compact and bust KV prefix cache on every round.
pub(crate) fn effective_compact_target(
    compact_threshold: usize,
    tool_schema_tokens: usize,
) -> usize {
    compact_threshold
        .saturating_mul(75)
        .saturating_div(100)
        .saturating_sub(tool_schema_tokens)
        .max(8_000)
}
/// How far the prompt must shrink for dropping old reasoning to be enough on its own (95% of the
/// threshold). Without this gap a chat close to the threshold would drop a little reasoning, and
/// make the engine re-read everything, on almost every turn.
pub(crate) fn reasoning_drop_target(compact_threshold: usize) -> usize {
    compact_threshold.saturating_mul(95).saturating_div(100)
}
/// Message token target when a provider actually reports a context overflow error. Always
/// forces the target below the current message estimate (60%) as well as the low watermark,
/// so drop recovery still frees history even when the token estimator under-counts.
pub(crate) fn overflow_compact_target(
    compact_threshold: usize,
    tool_schema_tokens: usize,
    current_msg_tokens: usize,
) -> usize {
    let low_watermark = effective_compact_target(compact_threshold, tool_schema_tokens);
    let forced_shrink = current_msg_tokens.saturating_mul(60).saturating_div(100);
    if forced_shrink > 0 {
        low_watermark.min(forced_shrink).max(4_000)
    } else {
        low_watermark.max(4_000)
    }
}
/// How close prompt + completion must come to the window to count as having filled it.
const FULL_WINDOW_MARGIN_TOKENS: usize = 1_024;
/// Message budget for recovering an empty reply that was cut off by a full context window,
/// or `None` when history did not fill the window (for example, when a small prompt was
/// followed by runaway reasoning).
///
/// Uses the server's token counts: it reports the cutoff as an ordinary `length` or `stop`.
/// The result is in the units of `estimated_tokens`, scaled so that the real prompt lands
/// near the compaction threshold even when the estimate runs low.
pub(crate) fn full_window_message_budget(
    prompt_tokens: usize,
    completion_tokens: usize,
    context_window: usize,
    compact_threshold: usize,
    estimated_tokens: usize,
) -> Option<usize> {
    let target = compact_threshold.min(effective_compact_threshold(context_window));
    let used = prompt_tokens.saturating_add(completion_tokens);
    if prompt_tokens <= target || used.saturating_add(FULL_WINDOW_MARGIN_TOKENS) < context_window {
        return None;
    }
    Some(estimated_tokens.saturating_mul(target) / prompt_tokens)
}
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
pub(crate) fn adaptive_reasoning_budget_disabled() -> bool {
    std::env::var("MODESTY_ADAPTIVE_REASONING_BUDGET")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
        })
}
pub(crate) fn adaptive_reasoning_budget_cap_with(
    base_cap: u32,
    thinking: ThinkingLevel,
    round: usize,
    prompt: &str,
    prior_has_tool_activity: bool,
    has_active_goal_or_plan: bool,
    disabled: bool,
) -> Option<u32> {
    if disabled {
        return None;
    }
    if matches!(thinking, ThinkingLevel::Off | ThinkingLevel::Low) {
        return None;
    }
    let effective_base = if base_cap > 0 {
        base_cap
    } else {
        crate::config::DEFAULT_REASONING_BUDGET_TOKENS
    };
    let is_simple_round0 = if round == 0 && !prior_has_tool_activity {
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
        !looks_complex
    } else {
        false
    };
    match thinking {
        ThinkingLevel::Off | ThinkingLevel::Low => None,
        ThinkingLevel::Medium => {
            if is_simple_round0 {
                Some(effective_base.min(2048))
            } else if round >= 2 {
                Some(effective_base.min(4096))
            } else {
                None
            }
        }
        ThinkingLevel::High => {
            if is_simple_round0 {
                Some(effective_base.min(3072))
            } else if round >= 2 {
                Some(effective_base.min(6144))
            } else {
                None
            }
        }
        ThinkingLevel::Max => {
            if is_simple_round0 {
                Some(effective_base.min(3072))
            } else if round >= 2 {
                let cap = if has_active_goal_or_plan { 8192 } else { 6144 };
                Some(effective_base.min(cap))
            } else {
                None
            }
        }
    }
}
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VerifyStateUpdate {
    Mutated(Vec<String>),
    VerifyPassed,
    VerifyFailed,
}
#[derive(Debug, Default)]
pub(crate) struct TurnVerifyTracker {
    pub mutated_paths: Vec<String>,
    /// How many changes this turn made, also those that were checked since.
    pub mutations: usize,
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
        self.mutations = self.mutations.saturating_add(1);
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
    /// A check that fails in a turn that changed nothing is the answer to a question ("do the
    /// tests pass?"), so there is nothing to repair or to warn about.
    fn changes_failed_their_check(&self) -> bool {
        self.last_verify_failed && !self.mutated_paths.is_empty()
    }
    /// What this turn changed, in words: up to `max` files, then how many more.
    fn changed_label(&self, max: usize) -> String {
        let (unnamed, files): (Vec<&str>, Vec<&str>) = self
            .mutated_paths
            .iter()
            .map(String::as_str)
            .partition(|p| p.starts_with("shell:"));
        let mut label = files
            .iter()
            .take(max)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        if files.len() > max {
            label.push_str(&format!(" and {} more", files.len() - max));
        }
        match (label.is_empty(), unnamed.is_empty()) {
            (true, true) => "files".to_string(),
            (true, false) => "files in the terminal".to_string(),
            (false, true) => label,
            (false, false) => format!("{label}, and other files in the terminal"),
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
    pub fn next_gate_nudge(
        &mut self,
        profile: &VerificationProfile,
        route_fast_direct: bool,
        scope_name: &str,
    ) -> Option<(&'static str, String)> {
        if route_fast_direct || profile.mode == VerificationMode::Off {
            return None;
        }
        let repair_cap = profile.max_repair_rounds.min(1);
        if profile.mode == VerificationMode::EnforceAfterMutation
            && self.changes_failed_their_check()
            && self.auto_repair_nudges_used < repair_cap
        {
            self.auto_repair_nudges_used = self.auto_repair_nudges_used.saturating_add(1);
            return Some((
                "verification_repaired",
                "[Harness verification gate: your last verification check failed. Spend at most one focused repair pass to fix the root cause and re-run the check; if it still fails, stop and report the exact failure transparently.]".to_string(),
            ));
        }
        if profile.mode == VerificationMode::EnforceAfterMutation
            && self.mutations_since_verify > 0
            && self.auto_verify_nudges_used == 0
        {
            self.auto_verify_nudges_used = 1;
            let touched = self.changed_label(6);
            let hint = if scope_name.eq_ignore_ascii_case("accounting") {
                "re-verify totals/tie-out with `python_calc` (must tie at $0.00 or flag explicitly) and ensure outputs remain draft-tier"
            } else if !profile.required_verify_tools.is_empty() {
                "run the relevant test, syntax, or build check (e.g. `sandbox_test`, `cargo check`/`cargo test`, `pytest`, `node --check`)"
            } else {
                "run the check that fits what you changed (a test, build, lint, or syntax check such as `cargo check`, `pytest`, `node --check`, or `bash -n`)"
            };
            return Some((
                "verification_nudged",
                format!(
                    "[Harness verification gate: before finalizing, you modified {touched} without a passing verification check afterward. Please {hint} now, or explicitly disclose what could not be verified and why.]"
                ),
            ));
        }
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
    /// Notice the harness appends to a final reply that leaves code changes unverified.
    ///
    /// The nudges above ask the model to verify, and the model may ignore them. This is the
    /// part it cannot skip: when changes still have no passing check after them and the reply
    /// does not say so, the reader is told directly.
    pub fn final_unverified_notice(
        &self,
        profile: &VerificationProfile,
        route_fast_direct: bool,
        reply_text: &str,
    ) -> Option<String> {
        if route_fast_direct || profile.mode != VerificationMode::EnforceAfterMutation {
            return None;
        }
        if self.mutations_since_verify == 0 && !self.changes_failed_their_check() {
            return None;
        }
        if reply_discloses_unverified(&reply_text.to_ascii_lowercase()) {
            return None;
        }
        let touched = self.changed_label(4);
        Some(if self.last_verify_failed {
            format!(
                "\n\n[Modesty: not verified. The last check run in this turn failed, so the changes to {touched} are not confirmed to work.]"
            )
        } else {
            format!(
                "\n\n[Modesty: not verified. This turn changed {touched} and no check passed afterward.]"
            )
        })
    }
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
        if !saw_verify_cmd && claims_unbacked_verification(&lower) {
            self.auto_verify_nudges_used = 1;
            return Some((
                "unbacked_verify_claim",
                "[Harness epistemic check: your draft reply claims tests, builds, or tie-out verification passed, but no passing verification tool ran during this turn. Run the actual verification check now, or remove the unbacked claim and explicitly disclose what was not verified.]".to_string(),
            ));
        }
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
/// True when a reply already tells the reader that its changes were not verified.
pub(crate) fn reply_discloses_unverified(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "not verified",
        "unverified",
        "not been verified",
        "did not run",
        "didn't run",
        "did not verify",
        "didn't verify",
        "could not verify",
        "couldn't verify",
        "unable to verify",
        "not tested",
        "untested",
        "not been tested",
        "without running",
        "still fails",
        "still failing",
        "check failed",
        "tests fail",
        "test fails",
        "build fails",
        "build failed",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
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
/// Files that `command` changes, or a `shell:` entry for a change whose target is not known.
pub(crate) fn shell_changed_paths(command: &str) -> Vec<String> {
    changed_paths_in(&split_shell_segments(&without_heredoc_text(command)))
}
/// The files that `command` changes when it starts in `dir`, each with its folder. A path is left
/// out when it is not certain which file it means: a wrong name is worse here than a missing one.
pub(crate) fn shell_changed_files(command: &str, dir: &Path) -> Vec<PathBuf> {
    let certain = |p: &str| !p.starts_with('-') && !p.contains(['$', '`', '*', '?', '{', '(', ')']);
    let from_root = |p: &str| p.starts_with('/') || p.starts_with("~/");
    let mut dir = Some(dir.to_path_buf());
    let mut files = Vec::new();
    for seg in split_shell_segments(command) {
        let words = parse_shell_segment(&seg).words;
        if let [cd, to] = words.as_slice() {
            if cd == "cd" && certain(to) {
                dir = dir.map(|d| if from_root(to) { to.into() } else { d.join(to) });
                continue;
            }
        }
        let moves = |w: &String| matches!(w.as_str(), "cd" | "pushd" | "popd");
        if seg.starts_with('(') || words.iter().any(moves) {
            dir = None;
        }
        for path in segment_targets(&seg) {
            match &dir {
                _ if !certain(&path) || is_benign_shell_target(&path) => {}
                _ if from_root(&path) => files.push(path.into()),
                Some(dir) => files.push(dir.join(path)),
                None => {}
            }
        }
        // What follows is the text of a file, not commands.
        if seg.replace("<<<", "").contains("<<") {
            break;
        }
    }
    files
}
/// [`shell_changed_paths`], but only for what runs after the last check in `command`.
pub(crate) fn shell_changed_after_check(command: &str) -> Vec<String> {
    let segments = split_shell_segments(&without_heredoc_text(command));
    let after = segments
        .iter()
        .rposition(|seg| is_verification_command(seg))
        .map_or(0, |i| i + 1);
    changed_paths_in(&segments[after..])
}
fn changed_paths_in(segments: &[String]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for seg in segments.iter().filter(|s| segment_is_likely_mutating(s)) {
        let mut found = segment_changed_paths(seg);
        if found.is_empty() {
            let preview: String = seg.trim().chars().take(48).collect();
            found.push(format!("shell:{preview}"));
        }
        for path in found {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}
fn segment_changed_paths(seg: &str) -> Vec<String> {
    let mut paths = segment_targets(seg);
    paths.retain(|t| is_mutating_target_path(t));
    paths
}
/// Every file that `seg` writes, moves onto or removes, whatever kind of file it is.
fn segment_targets(seg: &str) -> Vec<String> {
    let parsed = parse_shell_segment(seg);
    let words: Vec<&str> = parsed
        .words
        .iter()
        .map(String::as_str)
        .skip_while(|w| is_env_assignment(w) || w.eq_ignore_ascii_case("env"))
        .collect();
    let (program, args) = words.split_first().map_or(("", &[][..]), |(p, a)| (*p, a));
    let program = program.rsplit('/').next().unwrap_or(program);
    if matches!(program, "[" | "[[") {
        return Vec::new();
    }
    let is_script_flag = |a: &str| program == "sed" && matches!(a, "-e" | "-f");
    let in_place = |a: &&str| a.starts_with("-i") || a.starts_with("--in-place");
    let files: Vec<&str> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with('-') && (*i == 0 || !is_script_flag(args[i - 1])))
        .map(|(_, a)| *a)
        .collect();
    let named: &[&str] = match program {
        "sed" if !args.iter().any(in_place) => &[],
        // The first plain argument is the script unless `-e` or `-f` gave one.
        "sed" if !args.iter().any(|a| is_script_flag(a)) => files.get(1..).unwrap_or(&[]),
        "sed" | "tee" | "rm" | "touch" | "rustfmt" => &files,
        "mv" | "cp"
            if !args
                .iter()
                .any(|a| a.starts_with("-t") || a.starts_with("--target")) =>
        {
            files.last().map(std::slice::from_ref).unwrap_or(&[])
        }
        _ => &[],
    };
    parsed
        .redirect_targets
        .iter()
        .map(String::as_str)
        .chain(named.iter().copied())
        .map(str::to_string)
        .collect()
}
pub(crate) fn is_likely_mutating_shell_cmd(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    if lower.is_empty() || is_verification_command(&lower) {
        return false;
    }
    for seg in split_shell_segments(&without_heredoc_text(command)) {
        if segment_is_likely_mutating(&seg) {
            return true;
        }
    }
    false
}

/// `command` without the text of its heredocs, unless a shell runs that text. For the rest it is
/// data: the `>` in `python3 - <<'PY'` with `if len(line)>3:` compares, and writes no file `3:`.
fn without_heredoc_text(command: &str) -> String {
    let lines: Vec<&str> = command.lines().collect();
    let mut kept = Vec::with_capacity(lines.len());
    let mut next = 0;
    while let Some(line) = lines.get(next) {
        kept.push(*line);
        next += 1;
        if let Some(end) = heredoc_end(line) {
            let is_end = |l: &&str| l.trim_start_matches('\t') == end;
            // Without its last line it was no heredoc.
            next += lines[next..].iter().position(is_end).map_or(0, |i| i + 1);
        }
    }
    kept.join("\n")
}

/// The word that ends the heredoc which `line` starts. None when a shell reads the heredoc.
fn heredoc_end(line: &str) -> Option<&str> {
    let (before, after) = line.split_once("<<")?;
    let is_quote = |c| matches!(c, '\'' | '"' | '\\');
    let after = after.trim_start_matches('-').trim_start();
    let word = after.trim_start_matches(is_quote);
    let len = word.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    let (end, rest) = word.split_at(len.unwrap_or(word.len()));
    let reader = split_shell_segments(before).pop().unwrap_or_default();
    let runs_it = |part: &str| {
        let is_split = |c: char| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')');
        part.split(is_split)
            .filter_map(|w| w.rsplit('/').next())
            .any(|w| matches!(w, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ssh"))
    };
    (!end.is_empty() && !runs_it(&reader) && !runs_it(rest)).then_some(end)
}

pub(super) fn split_shell_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            cur.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && ch == '\\' {
            cur.push(ch);
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            cur.push(ch);
            i += 1;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            cur.push(ch);
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if matches!(ch, ';' | '\n' | '|') {
                if ch == '|' && chars.get(i + 1) == Some(&'|') {
                    i += 1;
                }
                if !cur.trim().is_empty() {
                    segments.push(cur.trim().to_string());
                }
                cur.clear();
                i += 1;
                continue;
            }
            if ch == '&' && chars.get(i + 1) == Some(&'&') {
                if !cur.trim().is_empty() {
                    segments.push(cur.trim().to_string());
                }
                cur.clear();
                i += 2;
                continue;
            }
        }
        cur.push(ch);
        i += 1;
    }
    if !cur.trim().is_empty() {
        segments.push(cur.trim().to_string());
    }
    segments
}

#[derive(Debug, Default)]
pub(super) struct ParsedSegment {
    pub(super) words: Vec<String>,
    pub(super) redirect_targets: Vec<String>,
}

pub(super) fn parse_shell_segment(seg: &str) -> ParsedSegment {
    let mut out = ParsedSegment::default();
    let mut words: Vec<(String, bool)> = Vec::new();
    let mut cur = String::new();
    let mut cur_quoted = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let chars: Vec<char> = seg.chars().collect();
    let mut i = 0usize;

    let flush_word = |words: &mut Vec<(String, bool)>, cur: &mut String, cur_quoted: &mut bool| {
        if !cur.is_empty() {
            words.push((std::mem::take(cur), *cur_quoted));
            *cur_quoted = false;
        }
    };

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            cur.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            cur_quoted = true;
            i += 1;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            cur_quoted = true;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if ch.is_whitespace() {
                flush_word(&mut words, &mut cur, &mut cur_quoted);
                i += 1;
                continue;
            }
            if ch == '>' {
                // Separate fd prefix like `2>` or `&>` or `1>` from the redirection op.
                let prefix_is_fd = !cur_quoted && matches!(cur.as_str(), "1" | "2" | "&");
                if prefix_is_fd {
                    cur.clear();
                } else {
                    flush_word(&mut words, &mut cur, &mut cur_quoted);
                }
                if chars.get(i + 1) == Some(&'>') {
                    i += 2;
                } else {
                    i += 1;
                }
                words.push((">".to_string(), false));
                continue;
            }
        }
        cur.push(ch);
        i += 1;
    }
    flush_word(&mut words, &mut cur, &mut cur_quoted);

    let mut idx = 0usize;
    while idx < words.len() {
        let (ref tok, quoted) = words[idx];
        if !quoted && tok == ">" {
            if let Some((target, _)) = words.get(idx + 1) {
                out.redirect_targets.push(target.clone());
                idx += 2;
                continue;
            }
        } else {
            out.words.push(tok.clone());
        }
        idx += 1;
    }
    out
}

fn is_benign_shell_target(raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches(|c| c == '\'' || c == '"').trim();
    if trimmed.is_empty() || trimmed.starts_with('&') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "/dev/null" | "/dev/zero" | "/dev/stdout" | "/dev/stderr" | "/dev/tty"
    ) || lower.starts_with("/dev/fd/")
    {
        return true;
    }
    if lower == "/tmp"
        || lower.starts_with("/tmp/")
        || lower == "/var/tmp"
        || lower.starts_with("/var/tmp/")
        || lower.starts_with("$tmpdir/")
        || lower.starts_with("${tmpdir}/")
    {
        return true;
    }
    let clean_slashes = lower.replace('\\', "/");
    let stripped_trailing = clean_slashes.trim_end_matches('/');
    if stripped_trailing.split('/').any(|comp| {
        matches!(
            comp,
            ".cache"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
                | "target"
                | "node_modules"
        )
    }) {
        return true;
    }
    let file_name = stripped_trailing
        .rsplit('/')
        .next()
        .unwrap_or(stripped_trailing);
    if let Some((_, ext)) = file_name.rsplit_once('.') {
        if matches!(
            ext,
            "tmp" | "temp" | "bak" | "swp" | "swo" | "pyc" | "pyo" | "o" | "log" | "pid"
        ) {
            return true;
        }
    }
    false
}

fn is_mutating_target_path(target: &str) -> bool {
    !is_benign_shell_target(target) && is_verifiable_code_path(target)
}

pub(super) fn is_env_assignment(tok: &str) -> bool {
    let Some((k, _)) = tok.split_once('=') else {
        return false;
    };
    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn segment_is_likely_mutating(seg: &str) -> bool {
    let seg_lower = seg.trim().to_ascii_lowercase();
    if seg_lower.is_empty() || is_verification_command(&seg_lower) {
        return false;
    }
    let parsed = parse_shell_segment(seg);
    let is_test_bracket = parsed.words.first().is_some_and(|w| w == "[" || w == "[[");
    if !is_test_bracket
        && parsed
            .redirect_targets
            .iter()
            .any(|t| is_mutating_target_path(t))
    {
        return true;
    }

    let mut iter = parsed
        .words
        .iter()
        .skip_while(|w| is_env_assignment(w) || w.eq_ignore_ascii_case("env"));
    let Some(raw_cmd) = iter.next() else {
        return false;
    };
    let rest: Vec<&str> = iter.map(String::as_str).collect();
    let cmd = raw_cmd
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw_cmd)
        .to_ascii_lowercase();

    if (cmd.starts_with("python") || (cmd == "node" && rest.contains(&"-e")))
        && (seg_lower.contains("write_text")
            || seg_lower.contains("write_bytes")
            || seg_lower.contains("writefilesync")
            || seg_lower.contains(".write("))
    {
        return true;
    }

    match cmd.as_str() {
        "git" => rest
            .iter()
            .find(|a| !a.starts_with('-'))
            .is_some_and(|sub| sub.eq_ignore_ascii_case("apply")),
        "cargo" => rest
            .iter()
            .find(|a| !a.starts_with('-'))
            .is_some_and(|sub| sub.eq_ignore_ascii_case("fix")),
        "rustfmt" | "patch" => true,
        "set-content" | "add-content" | "out-file" => {
            let non_flags: Vec<&str> = rest
                .iter()
                .copied()
                .filter(|a| !a.starts_with('-'))
                .collect();
            non_flags.is_empty() || non_flags.iter().any(|a| !is_benign_shell_target(a))
        }
        "sed" => {
            let in_place = rest
                .iter()
                .any(|a| a.starts_with("-i") || a.starts_with("--in-place"));
            if !in_place {
                return false;
            }
            let non_flags: Vec<&str> = rest
                .iter()
                .copied()
                .filter(|a| !a.starts_with('-'))
                .collect();
            // First non-flag arg is the sed script unless `-e`/`-f` was used.
            let has_script_flag = rest.iter().any(|a| *a == "-e" || *a == "-f");
            let file_args = if has_script_flag {
                &non_flags[..]
            } else if non_flags.len() > 1 {
                &non_flags[1..]
            } else {
                &[][..]
            };
            file_args.is_empty() || file_args.iter().any(|a| is_mutating_target_path(a))
        }
        "tee" => rest
            .iter()
            .copied()
            .filter(|a| !a.starts_with('-'))
            .any(is_mutating_target_path),
        "rm" | "touch" => rest
            .iter()
            .copied()
            .filter(|a| !a.starts_with('-'))
            .any(is_mutating_target_path),
        "mv" | "cp" => {
            let target_dir = rest
                .windows(2)
                .find_map(|w| (w[0] == "-t").then_some(w[1]))
                .or_else(|| {
                    rest.iter()
                        .find_map(|a| a.strip_prefix("--target-directory="))
                });
            if let Some(dir) = target_dir {
                return is_mutating_target_path(dir);
            }
            let non_flags: Vec<&str> = rest
                .iter()
                .copied()
                .filter(|a| !a.starts_with('-'))
                .collect();
            non_flags
                .last()
                .copied()
                .is_some_and(is_mutating_target_path)
        }
        "mkdir" | "ln" | "rmdir" => false,
        _ => false,
    }
}
pub(crate) use modesty_effects::is_verification_command;
/// True when a shell command runs code against a file that was changed earlier in the turn.
///
/// The named checks in `is_verification_command` miss the most common real check: running
/// the edited file, or a one-line script that imports it. A command counts here when one of
/// its segments starts with an interpreter, compiler, or a direct `./` invocation, and the
/// command text names a changed file.
pub(crate) fn command_exercises_mutated_path(command: &str, mutated_paths: &[String]) -> bool {
    const RUNNERS: &[&str] = &[
        "python",
        "python3",
        "uv",
        "node",
        "deno",
        "bun",
        "tsx",
        "ts-node",
        "bash",
        "sh",
        "zsh",
        "ruby",
        "perl",
        "php",
        "go",
        "java",
        "javac",
        "rustc",
        "gcc",
        "cc",
        "clang",
        "g++",
        "shellcheck",
        "luac",
        "lua",
        "swift",
        "dotnet",
    ];
    let runs_code = command.split(['\n', ';', '|', '&']).any(|segment| {
        let first = segment.split_whitespace().find(|w| {
            !is_env_assignment(w)
                && !matches!(*w, "env" | "timeout" | "nice" | "(")
                && !w.starts_with(|c: char| c.is_ascii_digit())
        });
        first.is_some_and(|w| {
            let base = w.rsplit('/').next().unwrap_or(w);
            w.starts_with("./") || RUNNERS.contains(&base)
        })
    });
    if !runs_code {
        return false;
    }
    mutated_paths.iter().any(|p| {
        let p = p.trim();
        if p.is_empty() || p.starts_with("shell:") {
            return false;
        }
        let name = p.rsplit(['/', '\\']).next().unwrap_or(p);
        if command.contains(p) || (name.len() >= 3 && command.contains(name)) {
            return true;
        }
        // A Python file is usually checked by importing it by module name.
        name.strip_suffix(".py").is_some_and(|stem| {
            !stem.is_empty()
                && (command.contains(&format!("import {stem}"))
                    || command.contains(&format!("from {stem} import")))
        })
    })
}
pub(crate) fn is_verifiable_code_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return true; // fail-safe: no path -> still demand verification
    }
    let lower = trimmed.to_ascii_lowercase();
    let file_name = lower.rsplit(['/', '\\']).next().unwrap_or(lower.as_str());
    !matches!(
        file_name.rsplit_once('.').map(|(_, ext)| ext),
        Some("md" | "txt" | "log" | "csv" | "jsonl")
    )
}
pub(crate) fn is_deliverable_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    [
        ".html", ".htm", ".pdf", ".svg", ".png", ".jpg", ".jpeg", ".csv", ".xlsx", ".docx",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}
/// From this many tool rounds before the cap on, the model sees the resource line.
pub(crate) const METER_LAST_ROUNDS: usize = 3;
/// The line the model sees after a tool round when the turn is near its cap.
///
/// It gives the context size as a plain number. It used to add the compaction threshold, a
/// percentage and, from 85%, the words "context high". The model can do nothing about a full
/// context (the harness compacts by itself at the threshold), and Glimmer read the words as an
/// order to stop: in replays of a stalled chat it ended the turn in 29 of 60 tries with them and
/// in 2 of 60 without.
pub(crate) fn format_turn_resource_meter(
    round_completed: usize,
    max_rounds: usize,
    elapsed: std::time::Duration,
    measured_ctx_tokens: u64,
    estimated_ctx_tokens: usize,
) -> String {
    let elapsed_secs = elapsed.as_secs();
    let elapsed_str = format_compact_duration(elapsed_secs);
    let ctx_tokens = if measured_ctx_tokens > 0 {
        measured_ctx_tokens as usize
    } else {
        estimated_ctx_tokens
    };
    let ctx_k = (ctx_tokens as f64) / 1000.0;
    let remaining_rounds = max_rounds.saturating_sub(round_completed);
    let warn = if remaining_rounds <= METER_LAST_ROUNDS {
        " · wrap up soon"
    } else {
        ""
    };
    format!(
        "\n[meter: round {round_completed}/{max_rounds} · elapsed {elapsed_str} · ctx ~{ctx_k:.1}k{warn}]"
    )
}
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
pub(crate) fn format_compact_duration(secs: u64) -> String {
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
const LEGACY_ADVICE: &str = "[Harness note: you have made 4+ outer read/shell tool calls in this turn with 0 native TIR hops. Use native TIR / read-only tools (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`, or `sandbox_shell`) — and avoid chaining `;`/`&&` in `terminal` — so reads stay in-GPU.]";
const NEUTRAL_ADVICE: &str = "[Harness note: If repeated reads have not helped, try a different approach — check what you already have, or ask for the same information in a different way. If they have helped, use the evidence you gathered.]";
pub(crate) fn tir_read_advice(mode: &str) -> Option<&'static str> {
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
