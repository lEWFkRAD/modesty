//! Joint-Attention / Deixis Sense (`<user-attention>`).
//!
//! Reads the user's live eye-gaze / fingertip pointer + magnetically snapped UI
//! control from Ghosthand (`GET /sight/pointer`) with an ultra-tight timeout and
//! offline circuit-breaker so it adds ~0.5 ms when Ghosthand is active and 0 ms
//! when Ghosthand is stopped.
//!
//! Emits a compact, ephemeral `<user-attention ... />` tag attached only to the
//! current turn's user message (never persisted into history, keeping Barbatos
//! KV prefix caches append-only and hot).

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const DEFAULT_GHOSTHAND_URL: &str = "http://127.0.0.1:8767";
const OFFLINE_BACKOFF: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_age_ms")]
    pub max_age_ms: f64,
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f64,
}

fn default_true() -> bool {
    true
}
fn default_max_age_ms() -> f64 {
    5000.0
}
fn default_min_confidence() -> f64 {
    0.25
}

impl Default for AttentionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_age_ms: default_max_age_ms(),
            min_confidence: default_min_confidence(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttentionReading {
    pub source: String,
    pub gesture: String,
    pub nx: f64,
    pub ny: f64,
    pub x: i64,
    pub y: i64,
    pub confidence: f64,
    pub age_ms: f64,
    pub window_title: Option<String>,
    pub snapped_label: Option<String>,
    pub snapped_role: Option<String>,
}

fn attention_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(75))
            .timeout(Duration::from_millis(150))
            .tcp_nodelay(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

fn ghosthand_pointer_url() -> String {
    let base = std::env::var("MODESTY_GHOSTHAND_URL")
        .or_else(|_| std::env::var("GHOSTHAND_URL"))
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GHOSTHAND_URL.to_string());
    format!("{base}/sight/pointer")
}

fn sanitize_attr(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    for ch in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        match ch {
            '"' | '\n' | '\r' | '\t' | '<' | '>' => out.push(' '),
            c if !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse a `/sight/pointer` JSON response into a typed reading if fresh and confident.
pub fn parse_pointer_reading(v: &Value, cfg: &AttentionConfig) -> Option<AttentionReading> {
    let p = v.get("pointer").unwrap_or(v);
    let fresh = p.get("fresh").and_then(Value::as_bool).unwrap_or(false);
    let age_ms = p.get("age_ms").and_then(Value::as_f64).unwrap_or(99_999.0);
    let confidence = p.get("confidence").and_then(Value::as_f64).unwrap_or(0.0);
    if !fresh || age_ms > cfg.max_age_ms || confidence < cfg.min_confidence {
        return None;
    }
    let source = p
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("gaze")
        .to_string();
    if source == "none" {
        return None;
    }
    let gesture = p
        .get("gesture")
        .and_then(Value::as_str)
        .unwrap_or("idle")
        .to_string();
    let nx = p.get("nx").and_then(Value::as_f64).unwrap_or(0.5);
    let ny = p.get("ny").and_then(Value::as_f64).unwrap_or(0.5);
    let x = p.get("x").and_then(Value::as_i64).unwrap_or(0);
    let y = p.get("y").and_then(Value::as_i64).unwrap_or(0);
    let window_title = p
        .pointer("/window/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let snapped_label = p
        .pointer("/snapped/label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let snapped_role = p
        .pointer("/snapped/role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    Some(AttentionReading {
        source,
        gesture,
        nx,
        ny,
        x,
        y,
        confidence,
        age_ms,
        window_title,
        snapped_label,
        snapped_role,
    })
}

/// Format an ephemeral `<user-attention ... />` line for the current turn.
pub fn format_attention_block(r: &AttentionReading) -> String {
    let mut attrs = vec![
        format!("source=\"{}\"", sanitize_attr(&r.source, 24)),
        format!("gesture=\"{}\"", sanitize_attr(&r.gesture, 24)),
    ];
    if let Some(ref w) = r.window_title {
        attrs.push(format!("window=\"{}\"", sanitize_attr(w, 64)));
    }
    if let Some(ref lbl) = r.snapped_label {
        let role = r.snapped_role.as_deref().unwrap_or("");
        let snapped = if role.is_empty() {
            sanitize_attr(lbl, 64)
        } else {
            format!("{} ({})", sanitize_attr(lbl, 48), sanitize_attr(role, 24))
        };
        attrs.push(format!("snapped=\"{snapped}\""));
    }
    attrs.push(format!("xy=\"{},{}\"", r.x, r.y));
    attrs.push(format!("norm=\"{:.2},{:.2}\"", r.nx, r.ny));
    format!(
        "<user-attention {} />\n(Ephemeral live eye-gaze/hand pointer for this turn; use `sight_read_region` if you need detailed text around xy.)",
        attrs.join(" ")
    )
}

pub struct AttentionEngine {
    offline_until: Mutex<Option<Instant>>,
}

impl Default for AttentionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AttentionEngine {
    pub fn new() -> Self {
        Self {
            offline_until: Mutex::new(None),
        }
    }

    /// Fetch live eye-gaze / fingertip attention from Ghosthand. Never blocks long or fails a turn.
    pub async fn build_attention_block(&self, cfg: &AttentionConfig) -> Option<String> {
        if !cfg.enabled {
            return None;
        }
        // Check offline backoff so stopped Ghosthand adds 0 ms per turn.
        {
            let guard = self.offline_until.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(until) = *guard {
                if Instant::now() < until {
                    return None;
                }
            }
        }
        let url = ghosthand_pointer_url();
        let resp = match attention_http().get(&url).send().await {
            Ok(r) if r.status().is_success() => r,
            _ => {
                let mut guard = self.offline_until.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(Instant::now() + OFFLINE_BACKOFF);
                return None;
            }
        };
        {
            let mut guard = self.offline_until.lock().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        let val = resp.json::<Value>().await.ok()?;
        let reading = parse_pointer_reading(&val, cfg)?;
        Some(format_attention_block(&reading))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_fresh_snapped_pointer_and_formats_compact_tag() {
        let payload = json!({
            "ok": true,
            "pointer": {
                "fresh": true,
                "age_ms": 42.0,
                "confidence": 0.91,
                "source": "gaze",
                "gesture": "point",
                "nx": 0.21,
                "ny": 0.28,
                "x": 400,
                "y": 300,
                "window": { "title": "VS Code - main.rs", "pid": 42 },
                "snapped": { "label": "Save", "role": "push button" }
            }
        });
        let r = parse_pointer_reading(&payload, &AttentionConfig::default()).expect("reading");
        let block = format_attention_block(&r);
        assert!(block.contains("<user-attention "));
        assert!(block.contains("source=\"gaze\""));
        assert!(block.contains("window=\"VS Code - main.rs\""));
        assert!(block.contains("snapped=\"Save (push button)\""));
        assert!(block.contains("xy=\"400,300\""));
    }

    #[test]
    fn ignores_stale_or_idle_none_pointer() {
        let stale = json!({
            "pointer": { "fresh": false, "age_ms": 9000.0, "confidence": 0.9, "source": "gaze" }
        });
        assert!(parse_pointer_reading(&stale, &AttentionConfig::default()).is_none());

        let none_src = json!({
            "pointer": { "fresh": true, "age_ms": 10.0, "confidence": 0.9, "source": "none" }
        });
        assert!(parse_pointer_reading(&none_src, &AttentionConfig::default()).is_none());
    }
}
