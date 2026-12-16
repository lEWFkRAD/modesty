//! Ambient Sentinel cases and shared verification-diff helpers.

use modesty_rsi::TirHopRecord;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Pillar 3: Ambient Sentinel Cases
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SentinelCase {
    pub id: String,
    pub issue_hash: String,
    pub source: String,
    pub title: String,
    pub summary: String,
    pub proof: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub diff: Option<String>,
    #[serde(default)]
    pub severity: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub resolution_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NewSentinelCase {
    #[serde(default)]
    pub issue_hash: Option<String>,
    #[serde(default)]
    pub source: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub proof: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub diff: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
}

pub(crate) fn is_verification_tir_hop(hop: &TirHopRecord) -> bool {
    let tool = hop.tool.trim().to_ascii_lowercase();
    matches!(
        tool.as_str(),
        "sandbox_test" | "test" | "verify" | "check" | "run_tests" | "cargo_test" | "pytest"
    ) || (tool.starts_with("sandbox_")
        && (tool.contains("test") || tool.contains("verify") || tool.contains("check")))
}

/// Extract a unified diff block (`--- ` / `+++ ` / `@@ `) from model output if present.
pub fn extract_unified_diff(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| l.starts_with("--- "))?;
    let rest = &lines[start..];
    let has_plus = rest.iter().any(|l| l.starts_with("+++ "));
    let has_hunk = rest.iter().any(|l| l.starts_with("@@ "));
    if !has_plus || !has_hunk {
        return None;
    }
    let mut out = Vec::new();
    for line in rest {
        if line.trim_start().starts_with("```") {
            break;
        }
        out.push(*line);
    }
    let joined = out.join("\n").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}
