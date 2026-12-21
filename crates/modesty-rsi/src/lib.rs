//! Zero-PII RSI trajectory store, implicit outcome capture, interactive feedback,
//! scorecard vs pre-TIR baseline, full-trajectory JSONL exporter, and closed-loop
//! Barbatos/Qwen4 trainer orchestrator.

mod anomalies;
mod store;
mod train;
mod types;

#[cfg(test)]
mod tests;

pub use anomalies::{
    classify_anomalies, detect_user_correction, is_non_tir_model, is_tir_bypass_candidate_tool,
    low_decode_tps_threshold,
};
pub use store::{scrub_pii_and_secrets, RsiStore};
pub use train::{format_scorecard, run_train};
pub use types::{
    EpisodicReflex, EpisodicReflexUpsert, ExportedMessage, FullTrajectoryRecord, RsiScorecard,
    RsiTrainConfig, RsiTrainResult, TirHopRecord, TurnTrace, PRE_TIR_MEAN_TOOLS, PRE_TIR_P90_TOOLS,
    PRE_TIR_PCT_BURSTS_5PLUS,
};
