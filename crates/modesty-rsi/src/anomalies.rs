use crate::types::TurnTrace;

/// Deterministic zero-LLM heuristic detecting when a follow-up user message corrects,
/// rejects, or asks to revert/retry the immediately preceding assistant turn.
pub fn detect_user_correction(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() || trimmed.len() > 600 || trimmed.starts_with('/') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Strong leading-phrase correction markers (must appear near the start of the reply).
    const LEADING_MARKERS: &[&str] = &[
        "no,",
        "no ",
        "nope",
        "wrong",
        "that's wrong",
        "thats wrong",
        "that is wrong",
        "not what i",
        "you broke",
        "still broken",
        "still failing",
        "still doesn't work",
        "still doesnt work",
        "didn't work",
        "didnt work",
        "doesn't work",
        "doesnt work",
        "undo that",
        "revert that",
        "rollback",
        "roll back",
        "don't do that",
        "dont do that",
        "stop, ",
        "wait, no",
        "wait no",
        "actually, no",
        "actually no",
    ];
    for pat in LEADING_MARKERS {
        if lower.starts_with(pat) {
            // Avoid matching "no problem" / "no worries" / "no thanks" / "no need".
            if *pat == "no "
                && (lower.starts_with("no problem")
                    || lower.starts_with("no worries")
                    || lower.starts_with("no thanks")
                    || lower.starts_with("no need")
                    || lower.starts_with("no rush"))
            {
                return false;
            }
            return true;
        }
    }
    const CONTAINED_MARKERS: &[&str] = &[
        "that's wrong",
        "thats wrong",
        "wrong file",
        "wrong path",
        "wrong repo",
        "you broke ",
        "still broken",
        "still failing",
        "didn't fix",
        "didnt fix",
        "not what i asked",
        "please revert",
        "undo your",
    ];
    CONTAINED_MARKERS.iter().any(|m| lower.contains(m))
}

/// Minimum completion tokens required before `low_decode_tps` fires, preventing tiny
/// tool-call or wrap-up replies from triggering false throughput alerts.
pub const MIN_DECODE_TPS_COMPLETION_TOKENS: u64 = 100;

/// Returns `true` if an outer harness tool name has a native TIR or read-only TIR-interceptable
/// counterpart (as opposed to browser/fleet MCP, edits, plans, or external side-effect tools).
pub fn is_tir_bypass_candidate_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "terminal"
            | "read_file"
            | "search_files"
            | "execute_code"
            | "fs_inspect"
            | "sys_probe"
            | "kb_recall"
            | "hindsight_recall"
            | "session_search"
            | "skills_list"
            | "skill_view"
            | "python_calc"
            | "sandbox_shell"
            | "sandbox_test"
            | "sandbox_patch"
            | "sandbox_diff"
    )
}

pub fn is_non_tir_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("openrouter/")
        || lower.starts_with("nous/")
        || lower.starts_with("gemini/")
        || matches!(
            lower.as_str(),
            "slash-command" | "dual-motor" | "barbatos" | "cosd-collab"
        )
    {
        return true;
    }
    if lower.contains("qwen4") {
        return false;
    }
    lower.contains("qwen")
        || lower.contains("llama")
        || lower.contains("glm")
        || lower.contains("deepseek")
        || lower.contains("gemma")
        || lower.contains("mistral")
        || lower.contains("claude")
        || lower.contains("gpt-")
        || lower.contains("gemini")
}

/// Per-model decode throughput floor below which `low_decode_tps` fires.
pub fn low_decode_tps_threshold(model: &str) -> f64 {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("glimmer") {
        60.0
    } else if lower.contains("qwen4") {
        80.0
    } else {
        120.0
    }
}

/// Automatically tag high-value diagnostic / regression turns for active closed-loop RSI.
pub fn classify_anomalies(trace: &TurnTrace) -> Vec<String> {
    let mut tags = Vec::new();
    let non_tir = is_non_tir_model(&trace.model);
    let bypass_count = trace
        .tir_bypass_candidates
        .unwrap_or(trace.client_tool_calls);
    if !non_tir && trace.tir_hops.is_empty() && bypass_count >= 8 {
        tags.push("tir_bypass_burst".to_string());
    }
    let tir_errors = trace.tir_hops.iter().filter(|h| !h.ok).count();
    if tir_errors >= 2 {
        tags.push("tir_error_retry".to_string());
    }
    let tps_floor = low_decode_tps_threshold(&trace.model);
    if !non_tir
        && trace.completion_tokens >= MIN_DECODE_TPS_COMPLETION_TOKENS
        && trace.decode_tok_s > 0.0
        && trace.decode_tok_s < tps_floor
    {
        tags.push("low_decode_tps".to_string());
    }
    if trace.kv_rollbacks >= 2 {
        tags.push("kv_rollback_spike".to_string());
    }
    tags
}
