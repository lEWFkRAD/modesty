use anyhow::{Context, Result};

use crate::types::{
    RsiScorecard, RsiTrainConfig, RsiTrainResult, PRE_TIR_MEAN_TOOLS, PRE_TIR_P90_TOOLS,
    PRE_TIR_PCT_BURSTS_5PLUS,
};

pub fn format_scorecard(sc: &RsiScorecard) -> String {
    let mut out = String::new();
    out.push_str(&format!("RSI Scorecard (last {} turns)\n", sc.total_turns));
    out.push_str(&format!(
        "  TIR hops: {} (ok {} / err {}) | TIR efficiency: {:.1}%\n",
        sc.total_tir_hops, sc.tir_ok_hops, sc.tir_err_hops, sc.tir_efficiency_pct
    ));
    out.push_str(&format!(
        "  KV: {} rollbacks, {} tokens reclaimed, {} folds, {} tokens saved | Cache hit: {:.1}%\n",
        sc.total_kv_rollbacks,
        sc.total_kv_tokens_reclaimed,
        sc.total_kv_folds,
        sc.total_kv_tokens_saved,
        sc.kv_cache_hit_pct
    ));
    out.push_str(&format!("  Client tools/turn: mean {:.2} (pre-TIR {:.1}), p90 {} (pre-TIR {}), bursts>=5: {:.1}% (pre-TIR {:.1}%)\n",
        sc.mean_client_tools_per_turn, PRE_TIR_MEAN_TOOLS, sc.p90_client_tools_per_turn,
        PRE_TIR_P90_TOOLS, sc.pct_bursts_5plus, PRE_TIR_PCT_BURSTS_5PLUS));
    out.push_str(&format!(
        "  Median decode: {:.1} tok/s | Anomalous turns: {}\n",
        sc.median_decode_tok_s, sc.anomalous_turns
    ));
    out.push_str(&format!(
        "  Verified diffs: {} | feedback good {} / bad {} | outcomes ok {} / recov {} / fail {} / corr {}\n",
        sc.verified_diffs_applied,
        sc.feedback_good,
        sc.feedback_bad,
        sc.outcome_success,
        sc.outcome_recovered,
        sc.outcome_failed,
        sc.outcome_corrected
    ));
    if !sc.top_tir_tools.is_empty() {
        out.push_str("  Top TIR tools:\n");
        for (tool, n) in &sc.top_tir_tools {
            out.push_str(&format!("    {}: {}\n", tool, n));
        }
    }
    out
}

fn build_command(cfg: &RsiTrainConfig) -> String {
    let mut parts = vec![
        cfg.python_bin.to_string_lossy().to_string(),
        cfg.script_path.to_string_lossy().to_string(),
        "--out-dir".to_string(),
        cfg.out_dir.to_string_lossy().to_string(),
    ];
    parts.extend(cfg.extra_args.iter().cloned());
    parts.join(" ")
}

pub fn run_train(cfg: &RsiTrainConfig, dry_run: bool) -> Result<RsiTrainResult> {
    let command = build_command(cfg);
    let report_path = cfg.out_dir.join("rsi_v9_qwen4_train_report.json");
    if dry_run {
        return Ok(RsiTrainResult {
            dry_run: true,
            exit_code: 0,
            command,
            report_path,
            winner_json: None,
            summary: "dry run".to_string(),
        });
    }
    // Remove any stale report before running so a failed trainer never reads an old winner.
    if report_path.exists() {
        let _ = std::fs::remove_file(&report_path);
    }
    let status = std::process::Command::new(&cfg.python_bin)
        .arg(&cfg.script_path)
        .arg("--out-dir")
        .arg(&cfg.out_dir)
        .args(&cfg.extra_args)
        .status()
        .context("spawn rsi trainer")?;
    let exit_code = status.code().unwrap_or(-1);
    let mut winner_json = None;
    let mut summary = format!("trainer exited with code {}", exit_code);
    if exit_code == 0 && report_path.exists() {
        if let Ok(raw) = std::fs::read_to_string(&report_path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                winner_json = v.get("winner").cloned();
                if let Some(s) = v.get("summary").and_then(|s| s.as_str()) {
                    summary = s.to_string();
                }
            }
        }
    }
    Ok(RsiTrainResult {
        dry_run: false,
        exit_code,
        command,
        report_path,
        winner_json,
        summary,
    })
}
