//! Six-clock CUA latency telemetry for computer-use MCP tool calls.
//!
//! A CUA action is a multi-stage perception/decision/act/feedback loop, so a single
//! end-to-end number hides where latency actually went. Every CUA MCP tool call records
//! six orthogonal clocks (`observation`, `transport`, `inference`, `dispatch`,
//! `app_response`, `feedback`) plus the client-measured wall time:
//!
//! | clock            | meaning                                                          |
//! |------------------|------------------------------------------------------------------|
//! | `observation_ms` | capturing / encoding the UI observation for the model            |
//! | `transport_ms`   | JSON-RPC request/response round trip over stdio or HTTP          |
//! | `inference_ms`   | model time spent deciding the action                             |
//! | `dispatch_ms`    | handing the decided action to the OS input layer                 |
//! | `app_response_ms`| waiting for the target application to process the input          |
//! | `feedback_ms`    | waiting for the next observation that confirms the action landed |
//!
//! Honesty rules:
//! - Only `transport_ms` (fallback) and `total_ms` are measured locally by Modesty.
//!   Everything else is reported by the CUA MCP server in the `tools/call` result under
//!   `_meta.cua_timings`, `structuredContent.cua_timings`, or top-level `cua_timings`
//!   (`cua_clocks` is accepted as an alias for the same object).
//! - Unreported clocks stay `None` (`null` in JSON); they are never fabricated as zero.
//! - Records are kept in a bounded in-process ring (see [`snapshot_cua_telemetry`] /
//!   [`drain_cua_telemetry`]) and, when `MODESTY_CUA_TELEMETRY_FILE` points at a path,
//!   appended best-effort as JSON Lines for offline analysis.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Schema tag stamped on every emitted record.
pub const CUA_TELEMETRY_SCHEMA: &str = "modesty.cua.telemetry.v1";

/// Maximum number of recent CUA records retained in the in-process ring.
pub const CUA_TELEMETRY_RING_CAPACITY: usize = 512;

/// Environment variable naming an optional JSONL sink for CUA telemetry records.
pub const CUA_TELEMETRY_FILE_ENV: &str = "MODESTY_CUA_TELEMETRY_FILE";

/// Names of the six CUA clocks, in canonical reporting order.
pub const CUA_CLOCK_NAMES: [&str; 6] = [
    "observation_ms",
    "transport_ms",
    "inference_ms",
    "dispatch_ms",
    "app_response_ms",
    "feedback_ms",
];

/// One CUA call's six clocks. A `None` clock means the stage was not reported or not
/// observable; it is never silently coerced to `0.0`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
pub struct CuaClockSample {
    #[serde(default)]
    pub observation_ms: Option<f64>,
    #[serde(default)]
    pub transport_ms: Option<f64>,
    #[serde(default)]
    pub inference_ms: Option<f64>,
    #[serde(default)]
    pub dispatch_ms: Option<f64>,
    #[serde(default)]
    pub app_response_ms: Option<f64>,
    #[serde(default)]
    pub feedback_ms: Option<f64>,
    /// Client-measured wall time for the whole tool call (including lock wait), in ms.
    #[serde(default)]
    pub total_ms: f64,
}

impl CuaClockSample {
    /// Returns the names of the six clocks that were not observed for this sample.
    pub fn missing_clocks(&self) -> Vec<&'static str> {
        let values = [
            ("observation_ms", self.observation_ms),
            ("transport_ms", self.transport_ms),
            ("inference_ms", self.inference_ms),
            ("dispatch_ms", self.dispatch_ms),
            ("app_response_ms", self.app_response_ms),
            ("feedback_ms", self.feedback_ms),
        ];
        values
            .into_iter()
            .filter_map(|(name, value)| value.is_none().then_some(name))
            .collect()
    }

    /// Sum of the reported clocks in ms (never includes `total_ms`).
    pub fn reported_sum_ms(&self) -> f64 {
        [
            self.observation_ms,
            self.transport_ms,
            self.inference_ms,
            self.dispatch_ms,
            self.app_response_ms,
            self.feedback_ms,
        ]
        .into_iter()
        .flatten()
        .sum()
    }
}

/// One recorded CUA MCP tool call. The six clocks are flattened into the top-level JSON
/// object so a JSONL line reads `{"schema":...,"plugin":"cua","observation_ms":...}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CuaTelemetryRecord {
    pub schema: String,
    pub ts_ms: u64,
    pub plugin: String,
    pub tool: String,
    pub qualified_name: String,
    /// True when the CUA server supplied at least one timing field in its result.
    pub server_reported: bool,
    #[serde(flatten)]
    pub clocks: CuaClockSample,
}

impl CuaTelemetryRecord {
    pub fn new(plugin: &str, tool: &str, clocks: CuaClockSample, server_reported: bool) -> Self {
        Self {
            schema: CUA_TELEMETRY_SCHEMA.to_string(),
            ts_ms: unix_ms_now(),
            plugin: plugin.to_string(),
            tool: tool.to_string(),
            qualified_name: format!("mcp__{}__{}", plugin, tool),
            server_reported,
            clocks,
        }
    }
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn round_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

/// True only for tools that belong to a computer-use MCP server.
///
/// Identification is by trusted plugin/server name (never by LLM-supplied arguments):
/// `cua`, any `cua-*`/`cua_*` plugin (e.g. `cua-history`), or a plugin whose name carries
/// `computer-use` / `computer_use`. Tool names are additionally accepted when they are
/// explicitly `cua_*`-prefixed.
pub fn is_cua_tool(plugin: &str, tool: &str) -> bool {
    let plugin = plugin.trim().to_ascii_lowercase();
    let tool = tool.trim().to_ascii_lowercase();
    let cua_plugin = plugin == "cua"
        || plugin.starts_with("cua-")
        || plugin.starts_with("cua_")
        || plugin.contains("computer-use")
        || plugin.contains("computer_use");
    let cua_tool = tool.starts_with("cua_") || tool.starts_with("cua-");
    cua_plugin || cua_tool
}

fn non_negative_ms(value: &Value, key: &str) -> Option<f64> {
    value
        .get(key)
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// Parse the six clocks from an MCP `tools/call` JSON-RPC `result` payload.
///
/// Accepted locations, in order: `result._meta.cua_timings`, `result._meta.cua_clocks`,
/// `result.structuredContent.cua_timings`, `result.structuredContent.cua_clocks`,
/// `result.cua_timings`, `result.cua_clocks`. Returns `None` when no timings object exists;
/// returns a sample with `None` fields for clocks the server did not report.
pub fn parse_cua_timings(result: &Value) -> Option<CuaClockSample> {
    let candidates = [
        result.get("_meta").and_then(|m| m.get("cua_timings")),
        result.get("_meta").and_then(|m| m.get("cua_clocks")),
        result
            .get("structuredContent")
            .and_then(|m| m.get("cua_timings")),
        result
            .get("structuredContent")
            .and_then(|m| m.get("cua_clocks")),
        result.get("cua_timings"),
        result.get("cua_clocks"),
    ];
    let obj = candidates.into_iter().flatten().find(|v| v.is_object())?;
    Some(CuaClockSample {
        observation_ms: non_negative_ms(obj, "observation_ms").map(round_ms),
        transport_ms: non_negative_ms(obj, "transport_ms").map(round_ms),
        inference_ms: non_negative_ms(obj, "inference_ms").map(round_ms),
        dispatch_ms: non_negative_ms(obj, "dispatch_ms").map(round_ms),
        app_response_ms: non_negative_ms(obj, "app_response_ms").map(round_ms),
        feedback_ms: non_negative_ms(obj, "feedback_ms").map(round_ms),
        total_ms: 0.0,
    })
}

/// Combine server-reported clocks with locally measured timings.
///
/// - `server` missing/`None`: every server clock stays `None`.
/// - `transport_ms` missing from the server report: filled with `measured_transport_ms`
///   (the client's observed RPC wall time, excluding mutex wait).
/// - `total_ms` is always the client-measured wall time.
pub fn finalize_cua_clocks(
    server: Option<CuaClockSample>,
    measured_transport_ms: f64,
    total_wall_ms: f64,
) -> CuaClockSample {
    let mut sample = server.unwrap_or_default();
    if sample.transport_ms.is_none() {
        sample.transport_ms = Some(round_ms(measured_transport_ms.max(0.0)));
    }
    sample.total_ms = round_ms(total_wall_ms.max(0.0));
    sample
}

struct TelemetryRing {
    records: VecDeque<CuaTelemetryRecord>,
    dropped: u64,
}

impl TelemetryRing {
    fn new() -> Self {
        Self {
            records: VecDeque::new(),
            dropped: 0,
        }
    }

    fn push(&mut self, record: CuaTelemetryRecord) {
        while self.records.len() >= CUA_TELEMETRY_RING_CAPACITY {
            self.records.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.records.push_back(record);
    }
}

fn ring() -> &'static Mutex<TelemetryRing> {
    static RING: OnceLock<Mutex<TelemetryRing>> = OnceLock::new();
    RING.get_or_init(|| Mutex::new(TelemetryRing::new()))
}

fn telemetry_file_path() -> Option<std::path::PathBuf> {
    std::env::var(CUA_TELEMETRY_FILE_ENV)
        .ok()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
}

/// Append one record as a JSON line. Best-effort: I/O errors are swallowed so telemetry
/// can never break a CUA tool call.
pub fn append_record_jsonl(path: &Path, record: &CuaTelemetryRecord) {
    use std::io::Write;
    let Ok(line) = serde_json::to_string(record) else {
        return;
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Record a completed CUA MCP tool call: push to the bounded in-process ring, emit a debug
/// log line, and append to `MODESTY_CUA_TELEMETRY_FILE` when configured.
pub fn record_cua_call(plugin: &str, tool: &str, clocks: CuaClockSample, server_reported: bool) {
    let record = CuaTelemetryRecord::new(plugin, tool, clocks, server_reported);
    tracing::debug!(
        target: "modesty::cua",
        plugin = %record.plugin,
        tool = %record.tool,
        observation_ms = clocks.observation_ms,
        transport_ms = clocks.transport_ms,
        inference_ms = clocks.inference_ms,
        dispatch_ms = clocks.dispatch_ms,
        app_response_ms = clocks.app_response_ms,
        feedback_ms = clocks.feedback_ms,
        total_ms = clocks.total_ms,
        "cua tool call latency"
    );
    match ring().lock() {
        Ok(mut guard) => guard.push(record.clone()),
        // Recover from a poisoned mutex: telemetry must not poison the caller.
        Err(poisoned) => poisoned.into_inner().push(record.clone()),
    }
    if let Some(path) = telemetry_file_path() {
        append_record_jsonl(&path, &record);
    }
}

/// Clone the currently retained CUA telemetry records (oldest first) without clearing them.
pub fn snapshot_cua_telemetry() -> Vec<CuaTelemetryRecord> {
    match ring().lock() {
        Ok(guard) => guard.records.iter().cloned().collect(),
        Err(poisoned) => poisoned.into_inner().records.iter().cloned().collect(),
    }
}

/// Take all retained CUA telemetry records (oldest first), clearing the ring.
pub fn drain_cua_telemetry() -> Vec<CuaTelemetryRecord> {
    match ring().lock() {
        Ok(mut guard) => guard.records.drain(..).collect(),
        Err(poisoned) => poisoned.into_inner().records.drain(..).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_all_six_clocks_from_meta_and_ignores_invalid_values() {
        let result = json!({
            "content": [{"type": "text", "text": "clicked"}],
            "_meta": {
                "cua_timings": {
                    "observation_ms": 11.5,
                    "transport_ms": 2.25,
                    "inference_ms": 120,
                    "dispatch_ms": 3.0,
                    "app_response_ms": 18.75,
                    "feedback_ms": 40,
                    "total_ms": 9999.0
                }
            }
        });
        let sample = parse_cua_timings(&result).unwrap();
        assert_eq!(sample.observation_ms, Some(11.5));
        assert_eq!(sample.transport_ms, Some(2.25));
        assert_eq!(sample.inference_ms, Some(120.0));
        assert_eq!(sample.dispatch_ms, Some(3.0));
        assert_eq!(sample.app_response_ms, Some(18.75));
        assert_eq!(sample.feedback_ms, Some(40.0));
        assert!(sample.missing_clocks().is_empty());
        assert!((sample.reported_sum_ms() - 195.5).abs() < 1e-6);

        // Negative / null / string clocks are not accepted as measurements.
        let partial = json!({
            "structuredContent": {
                "cua_clocks": {
                    "observation_ms": -5,
                    "transport_ms": null,
                    "inference_ms": "slow",
                    "dispatch_ms": 4
                }
            }
        });
        let s2 = parse_cua_timings(&partial).unwrap();
        assert_eq!(s2.observation_ms, None);
        assert_eq!(s2.transport_ms, None);
        assert_eq!(s2.inference_ms, None);
        assert_eq!(s2.dispatch_ms, Some(4.0));
        assert_eq!(
            s2.missing_clocks(),
            vec![
                "observation_ms",
                "transport_ms",
                "inference_ms",
                "app_response_ms",
                "feedback_ms"
            ]
        );
    }

    #[test]
    fn missing_timings_object_returns_none() {
        assert!(parse_cua_timings(&json!({"content": [{"type": "text", "text": "ok"}]})).is_none());
        assert!(parse_cua_timings(&json!({"_meta": {"other": {}}})).is_none());
    }

    #[test]
    fn finalize_fills_only_measured_transport_and_total() {
        let server = CuaClockSample {
            observation_ms: Some(10.0),
            inference_ms: Some(80.0),
            dispatch_ms: Some(2.0),
            app_response_ms: Some(15.0),
            feedback_ms: Some(30.0),
            ..Default::default()
        };
        let sample = finalize_cua_clocks(Some(server), 7.123456, 145.9876);
        assert_eq!(sample.observation_ms, Some(10.0));
        assert_eq!(sample.transport_ms, Some(7.123));
        assert_eq!(sample.inference_ms, Some(80.0));
        assert_eq!(sample.total_ms, 145.988);

        // No server report: all six server clocks except measured transport stay absent.
        let bare = finalize_cua_clocks(None, 9.5, 12.0);
        assert_eq!(bare.transport_ms, Some(9.5));
        assert_eq!(bare.total_ms, 12.0);
        assert_eq!(bare.observation_ms, None);
        assert_eq!(
            bare.missing_clocks(),
            vec![
                "observation_ms",
                "inference_ms",
                "dispatch_ms",
                "app_response_ms",
                "feedback_ms"
            ]
        );
        // Server-reported transport is never overwritten by the client measurement.
        let server_transport = CuaClockSample {
            transport_ms: Some(3.0),
            ..Default::default()
        };
        let keep = finalize_cua_clocks(Some(server_transport), 50.0, 60.0);
        assert_eq!(keep.transport_ms, Some(3.0));
    }

    #[test]
    fn cua_tool_classification_uses_trusted_plugin_names_and_prefixes() {
        assert!(is_cua_tool("cua", "screenshot"));
        assert!(is_cua_tool("cua-driver", "click"));
        assert!(is_cua_tool("cua_history", "list_events"));
        assert!(is_cua_tool("computer-use", "act"));
        assert!(is_cua_tool("CUA", "SCREENSHOT"));
        assert!(is_cua_tool("anything", "cua_click"));
        assert!(!is_cua_tool("fs", "read"));
        assert!(!is_cua_tool("openaccountants", "click")); // tool name alone is not enough
        assert!(!is_cua_tool("mock", "echo"));
    }

    #[test]
    fn record_serializes_six_clocks_flat_and_jsonl_writer_appends() {
        let clocks = finalize_cua_clocks(
            Some(CuaClockSample {
                observation_ms: Some(9.0),
                inference_ms: Some(60.0),
                ..Default::default()
            }),
            4.0,
            73.0,
        );
        let record = CuaTelemetryRecord::new("cua", "click", clocks, true);
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["schema"], CUA_TELEMETRY_SCHEMA);
        assert_eq!(value["qualified_name"], "mcp__cua__click");
        assert_eq!(value["observation_ms"], 9.0);
        assert_eq!(value["transport_ms"], 4.0);
        assert_eq!(value["inference_ms"], 60.0);
        assert!(value["dispatch_ms"].is_null());
        assert_eq!(value["total_ms"], 73.0);
        assert_eq!(value["server_reported"], true);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("cua-telemetry.jsonl");
        append_record_jsonl(&path, &record);
        append_record_jsonl(&path, &record);
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let parsed: CuaTelemetryRecord = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed.plugin, "cua");
        assert_eq!(parsed.clocks.feedback_ms, None);
    }

    #[test]
    fn ring_is_bounded_and_drain_clears_records() {
        // Exercise the ring directly so the global singleton is not polluted across tests.
        let mut ring = TelemetryRing::new();
        for i in 0..(CUA_TELEMETRY_RING_CAPACITY + 5) {
            let record = CuaTelemetryRecord::new(
                "cua",
                &format!("act_{i}"),
                CuaClockSample::default(),
                false,
            );
            ring.push(record);
        }
        assert_eq!(ring.records.len(), CUA_TELEMETRY_RING_CAPACITY);
        assert_eq!(ring.dropped, 5);
        assert_eq!(ring.records.front().unwrap().tool, "act_5");
        let drained: Vec<CuaTelemetryRecord> = ring.records.drain(..).collect();
        assert_eq!(drained.len(), CUA_TELEMETRY_RING_CAPACITY);
        assert!(ring.records.is_empty());
    }
}
