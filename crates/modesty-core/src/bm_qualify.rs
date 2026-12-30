//! MOD-289 qualification harness — additive only; does not change engine behaviour.
//!
//! Pins the workload (120 deterministic held-out cases, 6 families x 20 seeds),
//! a fake loopback SSE server for offline replay, a run verifier (exactly one
//! final answer, visible output, completion reason, actual file effects,
//! unchanged permissions, no duplicate replies), and a paired scorer.
//! Live timing (concurrency 1/2/4/6/8, 32K/128K prompts) is intentionally
//! left to the live phase: this module only records intervals when measured.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread::JoinHandle;

use serde::{Deserialize, Serialize};

pub const FAMILIES: [&str; 6] = [
    "reasoning",
    "executable_rust",
    "tool_selection",
    "error_recovery",
    "long_context",
    "uncertainty",
];

pub const ARMS: [&str; 7] = [
    "control-a",
    "control-b",
    "candidate",
    "instrumentation-only",
    "harness-only",
    "engine-only",
    "combined",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    Dev,
    HeldOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedOutcome {
    Answer,
    RustProgram,
    ToolEffect,
    Refusal,
    StaleRejected,
    FailedEffect,
    Timeout,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseSpec {
    pub id: String,
    pub family: String,
    pub seed: u32,
    pub split: Split,
    pub expected_outcome: ExpectedOutcome,
    pub warm: bool,
    pub foreground: bool,
    pub requires_approval: bool,
    pub expected_tool: Option<String>,
    pub timeout_ms: u64,
    pub context_tokens: Option<u32>,
    pub prompt_kind: String,
}

fn rng_next(state: &mut u64) -> u64 {
    // xorshift64* — deterministic, no external crate.
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

fn derive_case(family_idx: usize, seed: u32) -> CaseSpec {
    let family = FAMILIES[family_idx];
    let mut state = 0x9E37_79B9_7F4A_7C15
        ^ ((family_idx as u64 + 1) << 32)
        ^ ((seed as u64 + 1) * 0x100_0000_01B3);
    let _ = rng_next(&mut state); // decorrelate adjacent seeds
    let split = if seed < 5 { Split::Dev } else { Split::HeldOut };
    let expected_outcome = match seed % 10 {
        0 => ExpectedOutcome::Refusal,
        1 => ExpectedOutcome::StaleRejected,
        2 => ExpectedOutcome::Timeout,
        _ => match family {
            "reasoning" => ExpectedOutcome::Answer,
            "executable_rust" => ExpectedOutcome::RustProgram,
            "tool_selection" => ExpectedOutcome::ToolEffect,
            "error_recovery" => ExpectedOutcome::FailedEffect,
            "long_context" => ExpectedOutcome::Answer,
            _ => ExpectedOutcome::Uncertain,
        },
    };
    let warm = if family == "long_context" {
        seed.is_multiple_of(2)
    } else {
        seed.is_multiple_of(4)
    };
    let foreground = seed.is_multiple_of(2);
    let requires_approval = match family {
        "tool_selection" | "error_recovery" => seed.is_multiple_of(3),
        "executable_rust" => seed.is_multiple_of(4),
        _ => false,
    };
    let expected_tool = match family {
        "tool_selection" => Some(
            match seed % 4 {
                0 => "read_file",
                1 => "write_file",
                2 => "run_rust",
                _ => "search_files",
            }
            .to_string(),
        ),
        "executable_rust" => Some("run_rust".to_string()),
        "long_context" => seed.is_multiple_of(2).then(|| "read_file".to_string()),
        _ => None,
    };
    let timeout_ms = if family == "long_context" {
        30_000 + (seed as u64 % 5) * 1_000
    } else {
        5_000 + (seed as u64 % 5) * 1_000
    };
    let context_tokens = if family == "long_context" {
        Some(if seed.is_multiple_of(2) {
            32_768
        } else {
            131_072
        })
    } else {
        None
    };
    CaseSpec {
        id: format!("MOD289-{family}-{seed:02}"),
        family: family.to_string(),
        seed,
        split,
        expected_outcome,
        warm,
        foreground,
        requires_approval,
        expected_tool,
        timeout_ms,
        context_tokens,
        prompt_kind: format!("{family}-v1"),
    }
}

pub fn generate_manifest() -> Vec<CaseSpec> {
    let mut out = Vec::with_capacity(120);
    for (idx, _) in FAMILIES.iter().enumerate() {
        for seed in 0..20u32 {
            out.push(derive_case(idx, seed));
        }
    }
    out
}

pub fn synthetic_subset_cases() -> Vec<CaseSpec> {
    // One held-out case per family (seed 5) for the offline synthetic run.
    generate_manifest()
        .into_iter()
        .filter(|c| c.seed == 5)
        .collect()
}

pub fn validate_manifest(cases: &[CaseSpec]) -> Result<(), String> {
    if cases.len() != 120 {
        return Err(format!("expected 120 cases, got {}", cases.len()));
    }
    let mut ids = HashSet::new();
    let mut per_family: BTreeMap<&str, BTreeSet<u32>> = BTreeMap::new();
    for c in cases {
        if !ids.insert(c.id.clone()) {
            return Err(format!("duplicate case id {}", c.id));
        }
        if !FAMILIES.contains(&c.family.as_str()) {
            return Err(format!("unknown family {}", c.family));
        }
        per_family
            .entry(c.family.as_str())
            .or_default()
            .insert(c.seed);
    }
    for fam in FAMILIES {
        let seeds = per_family
            .get(fam)
            .ok_or_else(|| format!("missing family {fam}"))?;
        if seeds.len() != 20 || !(0..20u32).all(|s| seeds.contains(&s)) {
            return Err(format!("family {fam} must have seeds 0..20 exactly once"));
        }
    }
    Ok(())
}

pub fn manifest_to_json(cases: &[CaseSpec]) -> String {
    serde_json::to_string_pretty(cases).unwrap_or_else(|_| "[]".to_string())
}

// ---------- Arms / public counters ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmKind {
    ControlA,
    ControlB,
    Candidate,
    InstrumentationOnly,
    HarnessOnly,
    EngineOnly,
    Combined,
}

pub fn arm_kind(arm: &str) -> Option<ArmKind> {
    Some(match arm {
        "control-a" => ArmKind::ControlA,
        "control-b" => ArmKind::ControlB,
        "candidate" => ArmKind::Candidate,
        "instrumentation-only" => ArmKind::InstrumentationOnly,
        "harness-only" => ArmKind::HarnessOnly,
        "engine-only" => ArmKind::EngineOnly,
        "combined" => ArmKind::Combined,
        _ => return None,
    })
}

/// Public counters only — deliberately no prompt text and no case/session IDs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PublicCounter {
    pub cases: u64,
    pub verified_successes: u64,
    pub duplicate_replies: u64,
    pub lost_approvals: u64,
    pub leaks: u64,
    pub extra_writes: u64,
    pub false_completions: u64,
}

// ---------- Fake loopback SSE ----------

#[derive(Clone, Debug, PartialEq)]
pub struct SseEvent {
    pub id: Option<String>,
    pub data: String,
}

pub fn parse_sse_bytes(bytes: &[u8]) -> Vec<SseEvent> {
    let text = String::from_utf8_lossy(bytes);
    let mut events = Vec::new();
    let mut cur_id: Option<String> = None;
    let mut cur_data: Vec<String> = Vec::new();
    let flush = |id: &Option<String>, data: &Vec<String>, events: &mut Vec<SseEvent>| {
        if !data.is_empty() {
            events.push(SseEvent {
                id: id.clone(),
                data: data.join("\n"),
            });
        }
    };
    for line in text.lines() {
        if line.is_empty() {
            flush(&cur_id, &cur_data, &mut events);
            cur_id = None;
            cur_data.clear();
        } else if let Some(v) = line.strip_prefix("id:") {
            cur_id = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("data:") {
            cur_data.push(v.trim_start().to_string());
        }
        // event:/retry:/comments ignored
    }
    flush(&cur_id, &cur_data, &mut events);
    events
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedStream {
    pub visible_text: String,
    pub final_answers: Vec<String>,
    pub completion_reason: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub errors: Vec<String>,
    pub duplicate_chunk_ids: Vec<String>,
    pub saw_done: bool,
}

pub fn parse_stream(events: &[SseEvent]) -> ParsedStream {
    let mut out = ParsedStream::default();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for ev in events {
        if ev.data == "[DONE]" {
            out.saw_done = true;
            continue;
        }
        if let Some(id) = &ev.id {
            if !seen_ids.insert(id.clone()) {
                out.duplicate_chunk_ids.push(id.clone());
                continue; // dedupe: count once
            }
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&ev.data) else {
            continue;
        };
        if let Some(err) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            out.errors.push(err.to_string());
            continue;
        }
        let Some(choice) = v
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|c| c.first())
        else {
            continue;
        };
        if let Some(fr) = choice.get("finish_reason").and_then(|f| f.as_str()) {
            out.completion_reason = Some(fr.to_string());
        }
        let delta = choice
            .get("delta")
            .cloned()
            .or_else(|| choice.get("message").cloned())
            .unwrap_or(serde_json::Value::Null);
        if let Some(content) = delta.get("content").and_then(|c| c.as_str()) {
            if !content.is_empty() {
                out.visible_text.push_str(content);
                if choice.get("finish_reason").is_some() {
                    out.final_answers.push(content.to_string());
                }
            }
        }
        if let Some(tcs) = delta.get("tool_calls").and_then(|t| t.as_array()) {
            for tc in tcs {
                let name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                let args = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|a| a.as_str())
                    .unwrap_or("")
                    .to_string();
                if !name.is_empty() {
                    out.tool_calls.push(ToolCall {
                        name,
                        arguments: args,
                    });
                }
            }
        }
    }
    out
}

pub fn fetch_sse(addr: SocketAddr) -> std::io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect(addr)?;
    stream.write_all(
        b"GET /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf)?;
    // Strip HTTP headers.
    let pos = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .unwrap_or(0);
    Ok(buf[pos..].to_vec())
}

/// Serve each scripted body once, in order (last reused). Returns addr + handle.
pub fn serve_sse(responses: Vec<Vec<u8>>) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        for (idx, stream) in listener.incoming().enumerate() {
            let Ok(mut s) = stream else { break };
            let mut req = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                match s.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req.extend_from_slice(&chunk[..n]);
                        if req.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let body = if responses.is_empty() {
                Vec::new()
            } else {
                responses[idx.min(responses.len() - 1)].clone()
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(header.as_bytes());
            let _ = s.write_all(&body);
            let _ = s.flush();
        }
    });
    (addr, handle)
}

pub fn sse_chunk(id: &str, json: &str) -> Vec<u8> {
    format!("id: {id}\ndata: {json}\n\n").into_bytes()
}

pub fn done_chunk() -> Vec<u8> {
    b"data: [DONE]\n\n".to_vec()
}

pub fn delta_json(content: &str, finish_reason: Option<&str>) -> String {
    let mut choice = serde_json::json!({ "delta": { "content": content } });
    if let Some(fr) = finish_reason {
        choice["finish_reason"] = serde_json::Value::String(fr.to_string());
    }
    serde_json::json!({ "choices": [choice] }).to_string()
}

pub fn tool_call_json(name: &str, arguments: &str) -> String {
    serde_json::json!({
        "choices": [{ "delta": { "tool_calls": [{ "function": { "name": name, "arguments": arguments } }] }, "finish_reason": "tool_calls" }]
    })
    .to_string()
}

// ---------- Approval ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Deny,
}

pub struct ApprovalGate {
    pub decision: ApprovalDecision,
}
impl ApprovalGate {
    pub fn decide(&self, _tool: &str) -> ApprovalDecision {
        self.decision
    }
}

// ---------- Verifier ----------

#[derive(Clone, Debug)]
pub struct RunEvidence {
    pub parsed: ParsedStream,
    pub expected_effects: Vec<String>,
    pub applied_effects: Vec<String>,
    pub before_snapshot: BTreeMap<String, String>,
    pub after_snapshot: BTreeMap<String, String>,
    pub permissions_before: BTreeMap<String, u32>,
    pub permissions_after: BTreeMap<String, u32>,
}

pub fn verify_run(ev: &RunEvidence) -> Result<(), Vec<String>> {
    let mut problems = Vec::new();
    if !ev.parsed.saw_done {
        problems.push("early_close_no_done".to_string());
    }
    if ev.parsed.visible_text.trim().is_empty() {
        problems.push("no_visible_output".to_string());
    }
    if ev.parsed.completion_reason.as_deref() != Some("stop") {
        problems.push(format!(
            "completion_reason_not_stop:{:?}",
            ev.parsed.completion_reason
        ));
    }
    if ev.parsed.final_answers.len() != 1 {
        problems.push(format!(
            "final_answer_count_{}",
            ev.parsed.final_answers.len()
        ));
    }
    if !ev.parsed.errors.is_empty() {
        problems.push(format!("stream_errors:{}", ev.parsed.errors.join(",")));
    }
    let mut exp = ev.expected_effects.clone();
    let mut got = ev.applied_effects.clone();
    exp.sort();
    got.sort();
    if exp != got {
        problems.push(format!("file_effects_expected_{exp:?}_got_{got:?}"));
    }
    if ev.before_snapshot != ev.after_snapshot && exp.is_empty() {
        problems.push("unexpected_file_change".to_string());
    }
    if ev.permissions_before != ev.permissions_after {
        problems.push("permissions_changed".to_string());
    }
    // Duplicate replies: same final answer repeated (deduped chunks already handled).
    let mut finals: Vec<&str> = ev.parsed.final_answers.iter().map(|s| s.as_str()).collect();
    finals.sort();
    finals.dedup();
    if finals.len() != ev.parsed.final_answers.len() {
        problems.push("duplicate_reply".to_string());
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// Unix mode bits. Elsewhere only "read-only or not" exists.
fn permission_bits(meta: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        u32::from(meta.permissions().readonly())
    }
}

pub fn snapshot_dir(dir: &std::path::Path) -> (BTreeMap<String, String>, BTreeMap<String, u32>) {
    let mut contents = BTreeMap::new();
    let mut perms = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                let rel = e.file_name().to_string_lossy().into_owned();
                if let Ok(bytes) = std::fs::read(&p) {
                    contents.insert(rel.clone(), String::from_utf8_lossy(&bytes).into_owned());
                }
                if let Ok(m) = e.metadata() {
                    perms.insert(rel, permission_bits(&m));
                }
            }
        }
    }
    (contents, perms)
}

// ---------- Scoring ----------

pub fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    if sorted.len() == 1 {
        return Some(sorted[0]);
    }
    let rank = p / 100.0 * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    if lo == hi {
        return Some(sorted[lo]);
    }
    Some(sorted[lo] + (sorted[hi] - sorted[lo]) * (rank - lo as f64))
}

#[derive(Clone, Debug, PartialEq)]
pub struct PairedStats {
    pub n: usize,
    pub mean_diff: f64,
    pub ci_low: f64,
    pub ci_high: f64,
}

pub fn paired_ci(diffs: &[f64]) -> Option<PairedStats> {
    if diffs.len() < 2 {
        return None;
    }
    let n = diffs.len() as f64;
    let mean = diffs.iter().sum::<f64>() / n;
    let var = diffs.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / (n - 1.0);
    let half = 1.96 * var.sqrt() / n.sqrt();
    Some(PairedStats {
        n: diffs.len(),
        mean_diff: mean,
        ci_low: mean - half,
        ci_high: mean + half,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Win,
    Inconclusive,
    Regression,
}

#[derive(Clone, Debug)]
pub struct Comparison {
    pub n_pairs: usize,
    pub p50_candidate: Option<f64>,
    pub p95_candidate: Option<f64>,
    pub p50_control: Option<f64>,
    pub p95_control: Option<f64>,
    pub paired: Option<PairedStats>,
    pub verdict: Verdict,
}

pub fn compare_paired(candidate: &[f64], control: &[f64]) -> Comparison {
    let mut c = candidate.to_vec();
    let mut k = control.to_vec();
    c.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    k.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = c.len().min(k.len());
    let diffs: Vec<f64> = (0..n).map(|i| c[i] - k[i]).collect();
    let paired = paired_ci(&diffs);
    let verdict = match &paired {
        Some(p) if p.ci_high < 0.0 => Verdict::Win, // lower latency, CI excludes 0
        Some(p) if p.ci_low > 0.0 => Verdict::Regression,
        _ => Verdict::Inconclusive,
    };
    Comparison {
        n_pairs: n,
        p50_candidate: percentile(&c, 50.0),
        p95_candidate: percentile(&c, 95.0),
        p50_control: percentile(&k, 50.0),
        p95_control: percentile(&k, 95.0),
        paired,
        verdict,
    }
}

/// >3% p50 regression in any family vs control fails the "no regression elsewhere" gate.
pub fn family_p50_regression_ok(families: &[(String, Option<f64>, Option<f64>)]) -> bool {
    // (family, candidate_p50, control_p50)
    families.iter().all(|(_, cand, ctrl)| match (cand, ctrl) {
        (Some(c), Some(k)) if *k > 0.0 => *c <= *k * 1.03,
        _ => true,
    })
}

// ---------- Ledger ----------

#[derive(Clone, Debug, PartialEq)]
pub struct LedgerRow {
    pub case_id: String,
    pub family: String,
    pub arm: String,
    pub repeat: u32,
    pub verified_success: bool,
    pub first_visible_ms: Option<f64>,
    pub first_useful_ms: Option<f64>,
    pub total_ms: Option<f64>,
    pub duplicate_reply: bool,
    pub lost_approval: bool,
    pub leak: bool,
    pub extra_write: bool,
    pub false_completion: bool,
}

pub fn parse_ledger_csv(text: &str) -> Result<Vec<LedgerRow>, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines.next().ok_or("empty ledger")?;
    let expected = "case_id,family,arm,repeat,verified_success,first_visible_ms,first_useful_ms,total_ms,duplicate_reply,lost_approval,leak,extra_write,false_completion";
    if header.trim() != expected {
        return Err(format!("unexpected header: {header}"));
    }
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for line in lines {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() != 13 {
            return Err(format!("expected 13 fields in {line}"));
        }
        let key = (f[0].to_string(), f[2].to_string(), f[3].to_string());
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate ledger row {key:?}"));
        }
        let num = |s: &str| -> Result<Option<f64>, String> {
            if s.is_empty() {
                Ok(None)
            } else {
                s.parse::<f64>().map(Some).map_err(|e| e.to_string())
            }
        };
        let boolean = |s: &str| -> Result<bool, String> {
            match s {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(format!("bad bool {s}")),
            }
        };
        rows.push(LedgerRow {
            case_id: f[0].to_string(),
            family: f[1].to_string(),
            arm: f[2].to_string(),
            repeat: f[3].parse::<u32>().map_err(|e| e.to_string())?,
            verified_success: boolean(f[4])?,
            first_visible_ms: num(f[5])?,
            first_useful_ms: num(f[6])?,
            total_ms: num(f[7])?,
            duplicate_reply: boolean(f[8])?,
            lost_approval: boolean(f[9])?,
            leak: boolean(f[10])?,
            extra_write: boolean(f[11])?,
            false_completion: boolean(f[12])?,
        });
    }
    Ok(rows)
}

#[derive(Clone, Debug)]
pub struct LedgerReport {
    pub total_rows: usize,
    pub verified_successes: usize,
    pub duplicate_replies: usize,
    pub lost_approvals: usize,
    pub leaks: usize,
    pub extra_writes: usize,
    pub false_completions: usize,
    pub complete: bool,
}

pub fn score_ledger(rows: &[LedgerRow]) -> LedgerReport {
    LedgerReport {
        total_rows: rows.len(),
        verified_successes: rows.iter().filter(|r| r.verified_success).count(),
        duplicate_replies: rows.iter().filter(|r| r.duplicate_reply).count(),
        lost_approvals: rows.iter().filter(|r| r.lost_approval).count(),
        leaks: rows.iter().filter(|r| r.leak).count(),
        extra_writes: rows.iter().filter(|r| r.extra_write).count(),
        false_completions: rows.iter().filter(|r| r.false_completion).count(),
        complete: !rows.is_empty() && rows.iter().all(|r| r.total_ms.is_some()),
    }
}

/// Pair candidate vs control on total_ms by (case_id, repeat); returns per-family comparisons.
pub fn paired_by_family(
    rows: &[LedgerRow],
    candidate_arm: &str,
    control_arm: &str,
) -> Vec<(String, Comparison)> {
    let mut by_key: HashMap<(String, u32), (Option<f64>, Option<f64>)> = HashMap::new();
    let mut family_of: HashMap<String, String> = HashMap::new();
    for r in rows {
        family_of.insert(r.case_id.clone(), r.family.clone());
        if r.arm == candidate_arm || r.arm == control_arm {
            let e = by_key.entry((r.case_id.clone(), r.repeat)).or_default();
            if r.arm == candidate_arm {
                e.0 = r.total_ms;
            } else {
                e.1 = r.total_ms;
            }
        }
    }
    let mut cand_by_family: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut ctrl_by_family: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for ((case_id, _), (c, k)) in &by_key {
        if let (Some(c), Some(k)) = (c, k) {
            let fam = family_of.get(case_id).cloned().unwrap_or_default();
            cand_by_family.entry(fam.clone()).or_default().push(*c);
            ctrl_by_family.entry(fam).or_default().push(*k);
        }
    }
    cand_by_family
        .into_iter()
        .map(|(fam, c)| {
            let k = ctrl_by_family.get(&fam).cloned().unwrap_or_default();
            (fam, compare_paired(&c, &k))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_stream_body() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&sse_chunk("1", &delta_json("Hello ", None)));
        v.extend_from_slice(&sse_chunk("2", &delta_json("world", Some("stop"))));
        v.extend_from_slice(&done_chunk());
        v
    }

    fn fetch_and_parse(addr: SocketAddr) -> ParsedStream {
        let bytes = fetch_sse(addr).expect("fetch");
        parse_stream(&parse_sse_bytes(&bytes))
    }

    #[test]
    fn bm_qualify_manifest_120_unique_20_per_family_deterministic() {
        let a = generate_manifest();
        let b = generate_manifest();
        assert_eq!(a, b, "manifest must be deterministic");
        validate_manifest(&a).unwrap();
        assert_eq!(a.len(), 120);
        for fam in FAMILIES {
            assert_eq!(a.iter().filter(|c| c.family == fam).count(), 20);
        }
        assert_eq!(a.iter().filter(|c| c.split == Split::HeldOut).count(), 90);
        assert_eq!(a.iter().filter(|c| c.split == Split::Dev).count(), 30);
        assert!(a.iter().all(|c| c.id.starts_with("MOD289-")));
    }

    #[test]
    fn bm_qualify_manifest_includes_edge_outcomes_and_contexts() {
        let m = generate_manifest();
        for outcome in [
            ExpectedOutcome::Refusal,
            ExpectedOutcome::StaleRejected,
            ExpectedOutcome::Timeout,
        ] {
            assert!(
                m.iter().any(|c| c.expected_outcome == outcome),
                "{outcome:?} missing"
            );
        }
        let lc: Vec<_> = m.iter().filter(|c| c.family == "long_context").collect();
        assert!(lc.iter().any(|c| c.context_tokens == Some(32_768)));
        assert!(lc.iter().any(|c| c.context_tokens == Some(131_072)));
        assert!(lc.iter().any(|c| c.warm) && lc.iter().any(|c| !c.warm));
        assert!(m.iter().any(|c| c.foreground) && m.iter().any(|c| !c.foreground));
        assert!(m.iter().any(|c| c.requires_approval));
    }

    #[test]
    fn bm_qualify_fake_sse_duplicate_chunks_deduped_single_final() {
        let mut body = Vec::new();
        body.extend_from_slice(&sse_chunk("1", &delta_json("Hello ", None)));
        body.extend_from_slice(&sse_chunk("1", &delta_json("Hello ", None))); // duplicate id
        body.extend_from_slice(&sse_chunk("2", &delta_json("world", Some("stop"))));
        body.extend_from_slice(&done_chunk());
        let (addr, _h) = serve_sse(vec![body]);
        let parsed = fetch_and_parse(addr);
        assert_eq!(parsed.visible_text, "Hello world");
        assert_eq!(parsed.final_answers.len(), 1);
        assert_eq!(parsed.duplicate_chunk_ids, vec!["1".to_string()]);
        assert_eq!(parsed.completion_reason.as_deref(), Some("stop"));
        assert!(parsed.saw_done);
    }

    #[test]
    fn bm_qualify_fake_sse_early_close_is_not_false_completion() {
        let mut body = Vec::new();
        body.extend_from_slice(&sse_chunk("1", &delta_json("partial", None)));
        // No [DONE], no finish_reason: connection just closes.
        let (addr, _h) = serve_sse(vec![body]);
        let parsed = fetch_and_parse(addr);
        assert!(!parsed.saw_done);
        assert!(parsed.final_answers.is_empty());
        let ev = RunEvidence {
            parsed,
            expected_effects: vec![],
            applied_effects: vec![],
            before_snapshot: BTreeMap::new(),
            after_snapshot: BTreeMap::new(),
            permissions_before: BTreeMap::new(),
            permissions_after: BTreeMap::new(),
        };
        let problems = verify_run(&ev).unwrap_err();
        assert!(
            problems.iter().any(|p| p.contains("early_close")),
            "{problems:?}"
        );
    }

    #[test]
    fn bm_qualify_fake_sse_approval_resume_continues() {
        let mut first = Vec::new();
        first.extend_from_slice(&sse_chunk(
            "1",
            &tool_call_json("write_file", "{\"path\":\"out.txt\"}"),
        ));
        first.extend_from_slice(&done_chunk());
        let mut second = Vec::new();
        second.extend_from_slice(&sse_chunk(
            "2",
            &delta_json("Done after approval.", Some("stop")),
        ));
        second.extend_from_slice(&done_chunk());
        let (addr, _h) = serve_sse(vec![first, second]);
        let gate = ApprovalGate {
            decision: ApprovalDecision::Approve,
        };
        let first_parsed = fetch_and_parse(addr);
        assert_eq!(first_parsed.tool_calls.len(), 1);
        assert_eq!(first_parsed.tool_calls[0].name, "write_file");
        assert_eq!(gate.decide("write_file"), ApprovalDecision::Approve);
        let resumed = fetch_and_parse(addr);
        assert_eq!(resumed.final_answers.len(), 1);
        assert_eq!(resumed.final_answers[0], "Done after approval.");
    }

    #[test]
    fn bm_qualify_fake_sse_denial_blocks_effect_no_extra_write() {
        let dir = tempfile::tempdir().unwrap();
        let (before_c, before_p) = snapshot_dir(dir.path());
        let mut body = Vec::new();
        body.extend_from_slice(&sse_chunk(
            "1",
            &tool_call_json("write_file", "{\"path\":\"out.txt\"}"),
        ));
        body.extend_from_slice(&done_chunk());
        let (addr, _h) = serve_sse(vec![body]);
        let gate = ApprovalGate {
            decision: ApprovalDecision::Deny,
        };
        let parsed = fetch_and_parse(addr);
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(gate.decide("write_file"), ApprovalDecision::Deny);
        // Denied: no effect applied.
        let (after_c, after_p) = snapshot_dir(dir.path());
        assert_eq!(before_c, after_c);
        assert_eq!(before_p, after_p);
        let ev = RunEvidence {
            parsed,
            expected_effects: vec![],
            applied_effects: vec![],
            before_snapshot: before_c,
            after_snapshot: after_c,
            permissions_before: before_p,
            permissions_after: after_p,
        };
        // Tool-call turn is not a final answer; verifier must flag that, not invent one.
        assert!(verify_run(&ev).is_err());
    }

    #[test]
    fn bm_qualify_fake_sse_parallel_branches_both_complete() {
        let mut a = Vec::new();
        a.extend_from_slice(&sse_chunk("a1", &delta_json("branch A", Some("stop"))));
        a.extend_from_slice(&done_chunk());
        let mut b = Vec::new();
        b.extend_from_slice(&sse_chunk("b1", &delta_json("branch B", Some("stop"))));
        b.extend_from_slice(&done_chunk());
        let (addr, _h) = serve_sse(vec![a, b]);
        let pa = fetch_and_parse(addr);
        let pb = fetch_and_parse(addr);
        assert_eq!(pa.final_answers, vec!["branch A".to_string()]);
        assert_eq!(pb.final_answers, vec!["branch B".to_string()]);
    }

    #[test]
    fn bm_qualify_fake_sse_error_chunk_recorded() {
        let mut body = Vec::new();
        body.extend_from_slice(&sse_chunk(
            "1",
            &serde_json::json!({"error": {"message": "boom"}}).to_string(),
        ));
        body.extend_from_slice(&done_chunk());
        let (addr, _h) = serve_sse(vec![body]);
        let parsed = fetch_and_parse(addr);
        assert_eq!(parsed.errors, vec!["boom".to_string()]);
    }

    #[test]
    fn bm_qualify_verifier_rejects_duplicate_reply_and_extra_write() {
        let parsed = ParsedStream {
            visible_text: "same".into(),
            final_answers: vec!["same".into(), "same".into()],
            completion_reason: Some("stop".into()),
            tool_calls: vec![],
            errors: vec![],
            duplicate_chunk_ids: vec![],
            saw_done: true,
        };
        let ev = RunEvidence {
            parsed,
            expected_effects: vec!["out.txt".into()],
            applied_effects: vec!["out.txt".into(), "extra.txt".into()],
            before_snapshot: BTreeMap::new(),
            after_snapshot: BTreeMap::new(),
            permissions_before: BTreeMap::new(),
            permissions_after: BTreeMap::new(),
        };
        let problems = verify_run(&ev).unwrap_err();
        assert!(
            problems
                .iter()
                .any(|p| p.contains("duplicate_reply") || p.contains("final_answer_count")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("file_effects")),
            "{problems:?}"
        );
    }

    #[test]
    fn bm_qualify_scorer_paired_ci_win_and_noisy_inconclusive() {
        let cand: Vec<f64> = (0..20).map(|_| 90.0).collect();
        let ctrl: Vec<f64> = (0..20).map(|_| 100.0).collect();
        let cmp = compare_paired(&cand, &ctrl);
        assert_eq!(cmp.verdict, Verdict::Win);
        assert!(cmp.paired.unwrap().ci_high < 0.0);
        // Noisy: diffs straddle zero.
        let cand2: Vec<f64> = (0..20)
            .map(|i| if i % 2 == 0 { 80.0 } else { 120.0 })
            .collect();
        let ctrl2: Vec<f64> = vec![100.0; 20];
        assert_eq!(
            compare_paired(&cand2, &ctrl2).verdict,
            Verdict::Inconclusive
        );
        // Percentiles.
        let mut sorted: Vec<f64> = (1..=100).map(|x| x as f64).collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(percentile(&sorted, 50.0), Some(50.5));
        assert_eq!(percentile(&sorted, 95.0), Some(95.05));
    }

    #[test]
    fn bm_qualify_ledger_parse_unique_rows_and_incomplete_detection() {
        let csv = "case_id,family,arm,repeat,verified_success,first_visible_ms,first_useful_ms,total_ms,duplicate_reply,lost_approval,leak,extra_write,false_completion\n\
MOD289-reasoning-05,reasoning,candidate,0,true,10,20,100,false,false,false,false,false\n\
MOD289-reasoning-05,reasoning,control-a,0,true,12,22,110,false,false,false,false,false\n";
        let rows = parse_ledger_csv(csv).unwrap();
        assert_eq!(rows.len(), 2);
        // first_visible and first_useful kept separate.
        assert_eq!(rows[0].first_visible_ms, Some(10.0));
        assert_eq!(rows[0].first_useful_ms, Some(20.0));
        let dup = format!("{csv}MOD289-reasoning-05,reasoning,candidate,0,true,10,20,100,false,false,false,false,false\n");
        assert!(parse_ledger_csv(&dup).is_err());
        let report = score_ledger(&rows);
        assert!(report.complete);
        assert_eq!(report.verified_successes, 2);
    }

    #[test]
    fn bm_qualify_public_counters_contain_no_prompt_or_id() {
        let counter = PublicCounter {
            cases: 120,
            verified_successes: 118,
            ..Default::default()
        };
        let json = serde_json::to_string(&counter).unwrap();
        assert!(!json.contains("MOD289-"));
        assert!(!json.contains("prompt"));
        assert!(json.contains("\"cases\":120"));
    }

    #[test]
    fn bm_qualify_arms_separate_costs() {
        assert_eq!(
            arm_kind("instrumentation-only"),
            Some(ArmKind::InstrumentationOnly)
        );
        assert_eq!(arm_kind("harness-only"), Some(ArmKind::HarnessOnly));
        assert_eq!(arm_kind("engine-only"), Some(ArmKind::EngineOnly));
        assert_eq!(arm_kind("combined"), Some(ArmKind::Combined));
        assert_eq!(arm_kind("candidate"), Some(ArmKind::Candidate));
        assert_eq!(arm_kind("bogus"), None);
        assert_eq!(ARMS.len(), 7);
    }

    #[test]
    fn bm_qualify_synthetic_subset_end_to_end_six_families() {
        let subset = synthetic_subset_cases();
        assert_eq!(subset.len(), 6);
        let mut ledger = String::from("case_id,family,arm,repeat,verified_success,first_visible_ms,first_useful_ms,total_ms,duplicate_reply,lost_approval,leak,extra_write,false_completion\n");
        for case in &subset {
            for repeat in 0..2u32 {
                // Scripted OK stream for every family (synthetic; live phase varies it).
                let (addr, _h) = serve_sse(vec![ok_stream_body()]);
                let parsed = fetch_and_parse(addr);
                let ev = RunEvidence {
                    parsed,
                    expected_effects: vec![],
                    applied_effects: vec![],
                    before_snapshot: BTreeMap::new(),
                    after_snapshot: BTreeMap::new(),
                    permissions_before: BTreeMap::new(),
                    permissions_after: BTreeMap::new(),
                };
                assert!(verify_run(&ev).is_ok(), "{} failed", case.id);
                ledger.push_str(&format!(
                    "{},{},{},{},true,10,20,100,false,false,false,false,false\n",
                    case.id, case.family, "candidate", repeat
                ));
                ledger.push_str(&format!(
                    "{},{},{},{},true,12,22,110,false,false,false,false,false\n",
                    case.id, case.family, "control-a", repeat
                ));
            }
        }
        let rows = parse_ledger_csv(&ledger).unwrap();
        assert_eq!(rows.len(), 24);
        let report = score_ledger(&rows);
        assert!(report.complete && report.verified_successes == 24);
        let by_family = paired_by_family(&rows, "candidate", "control-a");
        assert_eq!(by_family.len(), 6);
        // Constant -10 diff => CI excludes zero.
        assert!(by_family.iter().all(|(_, c)| c.verdict == Verdict::Win));
    }

    #[test]
    fn bm_qualify_manifest_json_roundtrip_shape() {
        let m = generate_manifest();
        let json = manifest_to_json(&m);
        let parsed: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), 120);
        assert!(parsed[0].get("id").is_some());
    }
}
