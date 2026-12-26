use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::types::{ChatMessage, ToolCall};

#[derive(Serialize)]
pub(crate) struct StreamOptionsPayload {
    pub(crate) include_usage: bool,
}

fn slice_is_empty<T>(s: &[T]) -> bool {
    s.is_empty()
}

#[derive(Serialize)]
pub(crate) struct ChatCompletionPayload<'a> {
    pub(crate) model: &'a str,
    pub(crate) messages: &'a [ChatMessage],
    #[serde(skip_serializing_if = "slice_is_empty")]
    pub(crate) tools: &'a [Value],
    pub(crate) stream: bool,
    pub(crate) stream_options: StreamOptionsPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_k: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) min_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_budget: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_budget_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) enable_thinking: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct SsePromptTokenDetails {
    pub(crate) cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct SseCompletionTokenDetails {
    pub(crate) reasoning_tokens: Option<u64>,
}

// A malformed optional extension must not discard the rest of a valid usage frame.
fn native_counter<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let val = Value::deserialize(d)?;
    if val.is_null() {
        return Ok(None);
    }
    match val.as_u64() {
        Some(n) => Ok(Some(n)),
        None => {
            tracing::debug!(raw_type = ?val.as_str().map(|_| "string").unwrap_or("non-u64"), "ignoring non-u64 native usage counter");
            Ok(None)
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct SseUsage {
    // Native counters are diagnostics, not verified effects or legacy work units.
    #[serde(default, deserialize_with = "native_counter")]
    pub(crate) barbatos_tir_hops: Option<u64>,
    #[serde(default, deserialize_with = "native_counter")]
    pub(crate) barbatos_loop_passes: Option<u64>,
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) cached_prompt_tokens: Option<u64>,
    /// Anthropic-style prompt cache read count surfaced by some OpenRouter/Nous gateways.
    #[serde(default)]
    pub(crate) cache_read_input_tokens: Option<u64>,
    pub(crate) reasoning_tokens: Option<u64>,
    /// Total tokens across the request. Used as a fallback when Gemini omits itemized
    /// `completion_tokens_details.reasoning_tokens` (MOD-50 section 7).
    #[serde(default)]
    pub(crate) total_tokens: Option<u64>,
    pub(crate) prompt_tokens_details: Option<SsePromptTokenDetails>,
    pub(crate) completion_tokens_details: Option<SseCompletionTokenDetails>,
    pub(crate) kiln_loop_passes: Option<u64>,
    pub(crate) kiln_overlay_id: Option<u32>,
    pub(crate) kiln_loop_mode: Option<String>,
}

#[derive(Deserialize)]
pub struct SseFunctionDelta<'a> {
    #[serde(borrow, default)]
    pub name: Option<Cow<'a, str>>,
    #[serde(default)]
    pub arguments: Option<Value>,
}

#[derive(Deserialize)]
pub struct SseToolCallDelta<'a> {
    pub index: Option<usize>,
    #[serde(borrow, default)]
    pub id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub function: Option<SseFunctionDelta<'a>>,
    #[serde(default)]
    pub extra_content: Option<Value>,
    #[serde(default)]
    pub thought_signature: Option<Value>,
}

#[derive(Deserialize)]
pub(crate) struct SseDelta<'a> {
    #[serde(borrow, default)]
    pub(crate) reasoning_content: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub(crate) reasoning: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub(crate) content: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub(crate) tool_calls: Option<Vec<SseToolCallDelta<'a>>>,
}

#[derive(Deserialize)]
pub(crate) struct SseChoice<'a> {
    #[serde(borrow, default)]
    pub(crate) delta: Option<SseDelta<'a>>,
    #[serde(borrow, default)]
    pub(crate) finish_reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
pub(crate) struct SseChunk<'a> {
    #[serde(default)]
    pub(crate) usage: Option<SseUsage>,
    #[serde(borrow, default)]
    pub(crate) choices: Option<Vec<SseChoice<'a>>>,
    /// Inline mid-stream provider error envelope delivered over HTTP 200 SSE
    /// (e.g. OpenRouter / Nous / Gemini `data: {"error": {"code": 502, "message": "..."}}`).
    #[serde(default)]
    pub(crate) error: Option<Value>,
}

/// Assemble a streamed OpenAI-style tool-call delta (potentially interleaved across parallel
/// calls by `index`) into `tc_acc`. Returns `(slot_index, name_just_arrived, args_len,
/// entry_name, args_updated)`.
///
/// Arguments are appended in place and the accumulated string is never cloned here.
/// Callers that need the full argument payload read `tc_acc[idx].arguments` only when
/// their progress/preview threshold is crossed.
pub fn accumulate_tool_call_delta(
    tc_acc: &mut BTreeMap<usize, ToolCall>,
    fallback_idx: usize,
    item: SseToolCallDelta<'_>,
) -> (usize, bool, usize, String, bool) {
    let idx = if let Some(explicit) = item.index {
        explicit
    } else if let Some(cid) = item.id.as_deref().filter(|s| !s.is_empty()) {
        if let Some((&existing, _)) = tc_acc.iter().find(|(_, tc)| tc.id == cid) {
            existing
        } else {
            tc_acc
                .keys()
                .next_back()
                .map(|k| k + 1)
                .unwrap_or(fallback_idx)
        }
    } else if item
        .function
        .as_ref()
        .and_then(|f| f.name.as_deref())
        .is_some_and(|n| !n.is_empty())
        && tc_acc
            .values()
            .next_back()
            .is_some_and(|tc| !tc.name.is_empty())
    {
        tc_acc
            .keys()
            .next_back()
            .map(|k| k + 1)
            .unwrap_or(fallback_idx)
    } else {
        tc_acc.keys().next_back().copied().unwrap_or(fallback_idx)
    };

    let entry = tc_acc.entry(idx).or_insert_with(|| ToolCall {
        id: String::new(),
        name: String::new(),
        arguments: String::new(),
        extra_content: None,
    });

    if let Some(id) = item.id {
        if !id.is_empty() {
            entry.id = id.into_owned();
        }
    }

    // Preserve any non-empty provider extra_content (e.g. Gemini thought_signature on idx 0)
    // without letting follow-up empty `{}` / `null` / signature-less `{"google":{}}` chunks overwrite it.
    if let Some(extra) = item.extra_content {
        let non_empty = match &extra {
            Value::Null => false,
            Value::Object(m) => !m.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::String(s) => !s.trim().is_empty(),
            _ => true,
        };
        let existing_has_sig = entry
            .extra_content
            .as_ref()
            .and_then(|v| {
                v.get("google")
                    .and_then(|g| g.get("thought_signature"))
                    .or_else(|| v.get("thought_signature"))
                    .and_then(|s| s.as_str())
            })
            .is_some_and(|s| !s.trim().is_empty());
        let incoming_has_sig = extra
            .get("google")
            .and_then(|g| g.get("thought_signature"))
            .or_else(|| extra.get("thought_signature"))
            .and_then(|s| s.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        if non_empty && (!existing_has_sig || incoming_has_sig) {
            entry.extra_content = Some(extra);
        }
    } else if let Some(sig) = item.thought_signature {
        let non_empty = match &sig {
            Value::Null => false,
            Value::String(s) => !s.trim().is_empty(),
            _ => true,
        };
        if non_empty {
            entry.extra_content = Some(json!({ "google": { "thought_signature": sig } }));
        }
    }

    let mut name_just_arrived = false;
    let mut args_updated = false;
    if let Some(func) = item.function {
        if let Some(name) = func.name {
            let was_empty = entry.name.is_empty();
            entry.name.push_str(&name);
            if was_empty && !entry.name.is_empty() {
                name_just_arrived = true;
            }
        }
        if let Some(args_val) = func.arguments {
            match args_val {
                Value::String(s) => entry.arguments.push_str(&s),
                Value::Null => {}
                other => entry.arguments.push_str(&other.to_string()),
            }
            args_updated = true;
        }
    }

    let args_len = entry.arguments.len();
    let entry_name = entry.name.clone();
    (idx, name_just_arrived, args_len, entry_name, args_updated)
}

#[cfg(test)]
mod bm_wire_tests {
    use super::{accumulate_tool_call_delta, SseFunctionDelta, SseToolCallDelta, SseUsage};
    use crate::types::ToolCall;
    use serde_json::Value;
    use std::borrow::Cow;
    use std::collections::BTreeMap;

    #[test]
    fn accumulate_tool_call_delta_streams_args_without_cloning_payload() {
        let mut acc: BTreeMap<usize, ToolCall> = BTreeMap::new();
        let first = SseToolCallDelta {
            index: Some(0),
            id: Some(Cow::Borrowed("call_0")),
            function: Some(SseFunctionDelta {
                name: Some(Cow::Borrowed("write_file")),
                arguments: Some(Value::String("{\"path\":".into())),
            }),
            extra_content: None,
            thought_signature: None,
        };
        let (idx, name_just, args_len, name, args_updated) =
            accumulate_tool_call_delta(&mut acc, 0, first);
        assert_eq!(idx, 0);
        assert!(name_just);
        assert_eq!(name, "write_file");
        assert_eq!(args_len, 8);
        assert!(args_updated);

        let second = SseToolCallDelta {
            index: Some(0),
            id: None,
            function: Some(SseFunctionDelta {
                name: None,
                arguments: Some(Value::String("\"a.txt\"}".into())),
            }),
            extra_content: None,
            thought_signature: None,
        };
        let (_, name_just, args_len, _, args_updated) =
            accumulate_tool_call_delta(&mut acc, 0, second);
        assert!(!name_just);
        assert!(args_updated);
        assert_eq!(args_len, 16);
        assert_eq!(acc[&0].arguments, "{\"path\":\"a.txt\"}");

        let no_args = SseToolCallDelta {
            index: Some(0),
            id: None,
            function: Some(SseFunctionDelta {
                name: None,
                arguments: None,
            }),
            extra_content: None,
            thought_signature: None,
        };
        let (_, _, _, _, args_updated) = accumulate_tool_call_delta(&mut acc, 0, no_args);
        assert!(
            !args_updated,
            "delta without arguments must report no update"
        );
    }

    #[test]
    fn bm_wire_native_usage_is_not_legacy_work() {
        // Mixed keys: some present, one absent entirely.
        let mixed = r#"{"barbatos_tir_hops":2,"barbatos_loop_passes":1}"#;
        let u = serde_json::from_str::<SseUsage>(mixed).unwrap();
        assert_eq!(u.barbatos_tir_hops, Some(2));
        assert_eq!(u.barbatos_loop_passes, Some(1));
        assert_eq!(u.kiln_loop_passes, None); // absent, not legacy

        // Explicit zero must stay Some(0), never collapse to None.
        let zero = r#"{"barbatos_tir_hops":0,"barbatos_loop_passes":0,"kiln_loop_passes":0}"#;
        let z = serde_json::from_str::<SseUsage>(zero).unwrap();
        assert_eq!(z.barbatos_tir_hops, Some(0));
        assert_eq!(z.barbatos_loop_passes, Some(0));
        assert_eq!(z.kiln_loop_passes, Some(0));

        // All three distinct, native wire values preserved.
        let full = r#"{"barbatos_tir_hops":2,"barbatos_loop_passes":1,"kiln_loop_passes":270}"#;
        let f = serde_json::from_str::<SseUsage>(full).unwrap();
        assert_eq!(f.barbatos_tir_hops, Some(2));
        assert_eq!(f.barbatos_loop_passes, Some(1));
        assert_eq!(f.kiln_loop_passes, Some(270));
        let bad = r#"{"prompt_tokens":120,"barbatos_tir_hops":"bad","barbatos_loop_passes":-1}"#;
        let v = serde_json::from_str::<SseUsage>(bad).unwrap();
        assert_eq!(
            (v.prompt_tokens, v.barbatos_tir_hops, v.barbatos_loop_passes),
            (Some(120), None, None)
        );
    }
}
