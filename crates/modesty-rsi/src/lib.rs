//! Opt-in RSI trajectory store with best-effort credential and PII pattern
//! scrubbing, implicit outcome capture, interactive feedback, scorecard vs
//! pre-TIR baseline, full-trajectory JSONL exporter, and closed-loop trainer
//! orchestrator. Sensitive/regulated scopes must keep `no_rsi_export = true`
//! and `rsi_enabled = false`.

mod anomalies;
mod store;
mod train;
mod types;

#[cfg(test)]
mod tests;

pub use anomalies::{
    classify_anomalies, detect_user_approval, detect_user_correction, is_non_tir_model,
    is_tir_bypass_candidate_tool, low_decode_tps_threshold,
};
pub use store::{scrub_pii_and_secrets, RsiStore};
pub use train::{format_scorecard, run_train};
pub use types::{
    EpisodicReflex, EpisodicReflexUpsert, ExportedMessage, FullTrajectoryRecord, RsiScorecard,
    RsiTrainConfig, RsiTrainResult, TirHopRecord, TurnTrace, PRE_TIR_MEAN_TOOLS, PRE_TIR_P90_TOOLS,
    PRE_TIR_PCT_BURSTS_5PLUS,
};
