use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PRE_TIR_MEAN_TOOLS: f64 = 9.9;
pub const PRE_TIR_P90_TOOLS: usize = 21;
pub const PRE_TIR_PCT_BURSTS_5PLUS: f64 = 49.3;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TirHopRecord {
    pub tool: String,
    pub summary: String,
    pub ok: bool,
    pub latency_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_wall_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnTrace {
    pub id: String,
    pub ts: String,
    pub session_id: String,
    pub model: String,
    pub prompt_preview: String,
    pub response_preview: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Actual live context occupancy (final LLM round's prompt_tokens + completion_tokens)
    /// rather than cumulative tokens summed across all tool rounds of the turn.
    #[serde(default)]
    pub context_tokens: u64,
    /// Peak single-round prompt tokens observed during this turn (distinguishes true
    /// prefill context depth from `prompt_tokens`, which sums across all tool rounds).
    #[serde(default)]
    pub peak_prompt_tokens: u64,
    #[serde(default)]
    pub cached_prompt_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub decode_tok_s: f64,
    pub tir_hops: Vec<TirHopRecord>,
    pub kv_rollbacks: u32,
    pub kv_tokens_reclaimed: u64,
    pub kv_folds: u32,
    pub kv_tokens_saved: u64,
    #[serde(default)]
    pub outer_kv_tokens_saved: u64,
    pub client_tool_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tir_bypass_candidates: Option<u32>,
    pub verified_diff_applied: bool,
    pub user_feedback: Option<String>,
    #[serde(default)]
    pub anomaly_tags: Vec<String>,
    /// Implicit turn outcome: "success" | "recovered" | "failed" | "cancelled" | "corrected" | ""
    #[serde(default)]
    pub outcome_status: String,
    #[serde(default)]
    pub tool_error_count: u32,
    #[serde(default)]
    pub tool_recovery_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd_passed: Option<bool>,
    #[serde(default)]
    pub user_corrected_next: bool,
    #[serde(default)]
    pub turn_wall_ms: u64,
}

/// Scrubbed full-trajectory message entry exported when joining `rsi.db` with `sessions.db`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportedMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// Full zero-PII trajectory row for offline eval synthesis and Qwen4 RLVR training.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullTrajectoryRecord {
    pub trace: TurnTrace,
    pub has_full_trajectory: bool,
    pub messages: Vec<ExportedMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RsiScorecard {
    pub total_turns: usize,
    pub total_tir_hops: usize,
    pub tir_ok_hops: usize,
    pub tir_err_hops: usize,
    pub total_kv_rollbacks: u64,
    pub total_kv_tokens_reclaimed: u64,
    pub total_kv_folds: u64,
    pub total_kv_tokens_saved: u64,
    #[serde(default)]
    pub total_outer_kv_tokens_saved: u64,
    #[serde(default)]
    pub kv_tokens_saved_per_tir_hop: f64,
    #[serde(default)]
    pub kv_savings_pct: f64,
    pub mean_client_tools_per_turn: f64,
    pub p90_client_tools_per_turn: usize,
    pub pct_bursts_5plus: f64,
    pub median_decode_tok_s: f64,
    pub verified_diffs_applied: usize,
    pub feedback_good: usize,
    pub feedback_bad: usize,
    #[serde(default)]
    pub outcome_success: usize,
    #[serde(default)]
    pub outcome_recovered: usize,
    #[serde(default)]
    pub outcome_failed: usize,
    #[serde(default)]
    pub outcome_corrected: usize,
    pub top_tir_tools: Vec<(String, usize)>,
    pub tir_efficiency_pct: f64,
    pub total_cached_prompt_tokens: u64,
    pub kv_cache_hit_pct: f64,
    pub anomalous_turns: usize,
    pub anomaly_counts: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RsiTrainConfig {
    pub script_path: PathBuf,
    pub python_bin: PathBuf,
    pub out_dir: PathBuf,
    pub extra_args: Vec<String>,
}

impl Default for RsiTrainConfig {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        Self {
            script_path: PathBuf::from(home).join("basalt-tir-rsi/rsi/run_rsi_v9_qwen4.py"),
            python_bin: PathBuf::from("python3"),
            out_dir: PathBuf::from("./rsi_out"),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RsiTrainResult {
    pub dry_run: bool,
    pub exit_code: i32,
    pub command: String,
    pub report_path: PathBuf,
    pub winner_json: Option<serde_json::Value>,
    pub summary: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodicReflex {
    pub id: String,
    pub created_at: String,
    pub updated_at: String,
    pub last_seen_at: String,
    pub scope: String,
    pub tool_name: String,
    pub repo_key: String,
    pub signal: String,
    pub error_signature: String,
    pub hint_text: String,
    pub hit_count: u32,
    pub success_after_hint: u32,
    pub suppressed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodicReflexUpsert {
    pub scope: String,
    pub tool_name: String,
    pub repo_key: String,
    pub signal: String,
    pub error_signature: String,
    pub hint_text: String,
}
