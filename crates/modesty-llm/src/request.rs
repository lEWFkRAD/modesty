//! Shared OpenAI-compatible request body builder with per-provider quirk hooks.

use serde_json::{json, Value};

use crate::tool_adapt::{self, ModelFamily, ModelProfile, ProviderKind};
use crate::types::{BasaltRequestOptions, ChatMessage, LlmClientConfig, ThinkingLevel};

/// Tool-aware sampling defaults for Qwen models (including Qwen4-35B-A3B on Barbatos).
///
/// High `presence_penalty` (1.0) and high temperature (0.7) degrade structured XML/JSON tool
/// calls, code diffs, and DFlash2 speculative acceptance (~+21-23% decode throughput when
/// lowered to 0.35 / 0.15 on tool-active turns). Pure chat-only turns keep lively defaults.
pub(crate) fn qwen_sampling_defaults(
    has_tools: bool,
    explicit_temp: Option<f32>,
    explicit_pp: Option<f32>,
) -> (f32, f32) {
    let temp = explicit_temp.unwrap_or(if has_tools { 0.35 } else { 0.7 });
    let pp = explicit_pp.unwrap_or(if temp <= 0.0 {
        0.0
    } else if has_tools {
        0.15
    } else {
        0.5
    });
    (temp, pp)
}

/// Resolve the wire model identifier (stripping provider routing prefixes when present).
pub(crate) fn wire_model_name(trimmed_model: &str, provider: ProviderKind) -> &str {
    match provider {
        ProviderKind::OpenRouter => trimmed_model
            .strip_prefix("openrouter/")
            .or_else(|| trimmed_model.strip_prefix("OPENROUTER/"))
            .unwrap_or(&trimmed_model[11.min(trimmed_model.len())..]),
        ProviderKind::Nous => trimmed_model
            .strip_prefix("nous/")
            .or_else(|| trimmed_model.strip_prefix("NOUS/"))
            .unwrap_or(&trimmed_model[5.min(trimmed_model.len())..]),
        ProviderKind::Gemini => trimmed_model
            .strip_prefix("gemini/")
            .or_else(|| trimmed_model.strip_prefix("GEMINI/"))
            .unwrap_or(&trimmed_model[7.min(trimmed_model.len())..]),
        ProviderKind::LocalOpenAi | ProviderKind::BasaltTir => trimmed_model,
    }
}

/// Gemini models on Nous Portal / OpenRouter where reasoning is mandatory and
/// `reasoning.effort = "none"` / `enabled = false` returns HTTP 400. Omitting
/// `reasoning` entirely leaves these models at uncapped/high upstream thinking,
/// so `ThinkingLevel::Off` clamps to `"low"` when clamping is enabled.
fn is_mandatory_reasoning_cloud_gemini(wire_model: &str) -> bool {
    let m = wire_model.trim().to_ascii_lowercase();
    m.contains("gemini-4")
        || m.contains("neon")
        || m.contains("hydrogen")
        || m.contains("argon")
        || m.contains("carbon")
        || m.contains("gemini-3-pro")
        || m.contains("gemini-3.0-pro")
        || m.contains("gemini-3.1-pro")
        || m.contains("2.5-pro")
}

/// Build an OpenAI-compatible streaming chat completion JSON body for `OpenRouter`,
/// `Nous`, `Gemini`, or `LocalOpenAi`, applying provider-specific reasoning, sampling,
/// and thought-signature quirks in one place.
pub(crate) fn build_openai_body(
    config: &LlmClientConfig,
    trimmed_model: &str,
    profile: &ModelProfile,
    thinking_level: ThinkingLevel,
    messages: &[ChatMessage],
    tools: &[Value],
    opts: &BasaltRequestOptions,
) -> Value {
    let wire_model = wire_model_name(trimmed_model, profile.provider);
    let mut adapted_messages = tool_adapt::adapt_messages_for_profile(messages, profile);

    // Provider quirk: Gemini (direct, OpenRouter, or Nous Portal) requires thought_signature on
    // replayed function calls; inject Google's documented bypass sentinel if missing.
    let needs_gemini_sentinel = profile.provider == ProviderKind::Gemini
        || (matches!(
            profile.provider,
            ProviderKind::OpenRouter | ProviderKind::Nous
        ) && profile.family == ModelFamily::Gemini);
    if needs_gemini_sentinel && tool_adapt::apply_thought_signature_sentinel(&mut adapted_messages)
    {
        tracing::warn!(
            model = %wire_model,
            provider = ?profile.provider,
            "injected Gemini thought_signature bypass sentinel on replay"
        );
    }

    let adapted_tools = tool_adapt::adapt_tools_for_profile(tools, profile, false);
    let mut body = json!({
        "model": wire_model,
        "messages": adapted_messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if !adapted_tools.is_empty() {
        body["tools"] = json!(adapted_tools);
    }

    let eff_max_tokens = opts
        .max_tokens_override
        .or_else(|| (config.max_tokens > 0).then_some(config.max_tokens));
    if let Some(mt) = eff_max_tokens {
        body["max_tokens"] = json!(mt);
    }

    match profile.provider {
        ProviderKind::OpenRouter | ProviderKind::Nous => {
            // Skip custom `temperature` on models that reject non-default temperature when
            // reasoning/extended thinking is active (Anthropic extended thinking, OpenAI o-series/gpt-5).
            let reasoning_active = thinking_level != ThinkingLevel::Off;
            let skip_custom_temp = reasoning_active
                && matches!(profile.family, ModelFamily::Anthropic | ModelFamily::OpenAi);
            if let Some(t) = opts.temperature {
                if !skip_custom_temp {
                    body["temperature"] = json!(t);
                }
            }
            if profile.family == ModelFamily::Gemini {
                // Route Gemini on Nous Portal / OpenRouter through the shared family-aware effort
                // table, keeping two OpenRouter/Nous proxy constraints:
                // 1) Clamp `Off` on mandatory-reasoning Gemini 4/Pro models to `"low"`.
                // 2) Cap `"xhigh"` to `"high"` because OpenRouter/Nous `reasoning.effort` expects
                //    standard OpenAI tiers (`low` / `medium` / `high`) and rejects `"xhigh"`.
                let mapped = if thinking_level == ThinkingLevel::Off {
                    if config.clamp_unsupported_thinking
                        && is_mandatory_reasoning_cloud_gemini(wire_model)
                    {
                        Some("low")
                    } else {
                        None
                    }
                } else {
                    tool_adapt::map_gemini_reasoning_effort(
                        wire_model,
                        thinking_level.reasoning_effort(),
                        config.clamp_unsupported_thinking,
                    )
                    .map(|e| if e == "xhigh" { "high" } else { e })
                };
                if let Some(effort) = mapped {
                    body["reasoning"] = json!({ "effort": effort });
                }
            } else if let Some(effort) = profile.cloud_reasoning_effort(thinking_level) {
                body["reasoning"] = json!({ "effort": effort });
            }
            // Anthropic prompt caching via OpenRouter / Nous Portal: attach up to 4 ephemeral
            // cache breakpoints covering tools, system prompt, and rolling conversation prefix.
            if profile.supports_anthropic_prompt_cache() {
                apply_anthropic_prompt_cache(&mut body);
            } else if profile.family == ModelFamily::OpenAi {
                if let Some(sid) = opts
                    .session_header
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    body["prompt_cache_key"] = json!(format!("modesty:{sid}"));
                }
            }
        }
        ProviderKind::Gemini => {
            if let Some(t) = opts.temperature {
                body["temperature"] = json!(t);
            }
            if let Some(effort) = tool_adapt::map_gemini_reasoning_effort(
                wire_model,
                thinking_level.reasoning_effort(),
                config.clamp_unsupported_thinking,
            ) {
                body["reasoning_effort"] = json!(effort);
            }
        }
        ProviderKind::LocalOpenAi | ProviderKind::BasaltTir => {
            let use_tuned_sampling = profile.uses_local_tool_sampling();
            let has_tools = !adapted_tools.is_empty();
            if use_tuned_sampling {
                let (eff_temp, eff_pp) =
                    qwen_sampling_defaults(has_tools, opts.temperature, opts.presence_penalty);
                body["temperature"] = json!(eff_temp);
                body["top_p"] = json!(0.95);
                body["top_k"] = json!(20);
                body["min_p"] = json!(0.0);
                if eff_pp != 0.0 {
                    body["presence_penalty"] = json!(eff_pp);
                }
            } else {
                if let Some(t) = opts.temperature {
                    body["temperature"] = json!(t);
                }
                if let Some(pp) = opts.presence_penalty {
                    body["presence_penalty"] = json!(pp);
                }
            }
            body["reasoning_effort"] = json!(thinking_level.reasoning_effort());
            if let Some(flag) = thinking_level.reasoning_budget_flag() {
                body["reasoning_budget"] = json!(flag);
            }
            let eff_budget = opts
                .reasoning_budget_tokens_override
                .filter(|&v| v > 0 && thinking_level != ThinkingLevel::Off)
                .or_else(|| thinking_level.budget_tokens(config.reasoning_budget_tokens));
            if let Some(bt) = eff_budget {
                body["reasoning_budget_tokens"] = json!(bt);
            }
            if opts.skip_thinking {
                body["enable_thinking"] = json!(false);
            }
        }
    }

    body
}

fn is_cacheable_conv_message(msg: &Value) -> bool {
    let is_user_or_tool = matches!(
        msg.get("role").and_then(|v| v.as_str()),
        Some("user" | "tool")
    );
    if !is_user_or_tool {
        return false;
    }
    match msg.get("content") {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(parts)) => !parts.is_empty() && parts.iter().any(Value::is_object),
        _ => false,
    }
}

fn attach_ephemeral_cache_control(msg: &mut Value) -> bool {
    let Some(content) = msg.get_mut("content") else {
        return false;
    };
    match content {
        Value::String(s) if !s.is_empty() => {
            let text = std::mem::take(s);
            *content = json!([{
                "type": "text",
                "text": text,
                "cache_control": { "type": "ephemeral" }
            }]);
            true
        }
        Value::Array(parts) if !parts.is_empty() => {
            if let Some(last_obj) = parts.iter_mut().rev().find_map(Value::as_object_mut) {
                last_obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Attach Anthropic `cache_control: {"type": "ephemeral"}` breakpoints (strictly <= 4)
/// across tool definitions, system prompt, and rolling conversation prefix.
pub(crate) fn apply_anthropic_prompt_cache(body: &mut Value) {
    const MAX_BREAKPOINTS: usize = 4;
    let mut breakpoints_used = 0usize;

    // Breakpoint 1: last tool definition (if tools array is non-empty).
    if breakpoints_used < MAX_BREAKPOINTS {
        if let Some(tools_arr) = body.get_mut("tools").and_then(|v| v.as_array_mut()) {
            if let Some(last_tool) = tools_arr.last_mut().and_then(Value::as_object_mut) {
                last_tool.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
                breakpoints_used += 1;
            }
        }
    }

    let Some(msgs_arr) = body.get_mut("messages").and_then(|v| v.as_array_mut()) else {
        return;
    };

    // Breakpoint 2: frozen system prompt at messages[0] (if role == "system" and non-empty).
    let has_leading_system = msgs_arr
        .first()
        .and_then(|m| m.get("role"))
        .and_then(|v| v.as_str())
        == Some("system");
    let conv_start = if has_leading_system { 1 } else { 0 };
    if has_leading_system
        && breakpoints_used < MAX_BREAKPOINTS
        && attach_ephemeral_cache_control(&mut msgs_arr[0])
    {
        breakpoints_used += 1;
    }

    if conv_start >= msgs_arr.len() || breakpoints_used >= MAX_BREAKPOINTS {
        return;
    }

    // Breakpoints 3 & 4: rolling conversation prefix across conv_start..msgs_arr.len().
    let tail_idx = (conv_start..msgs_arr.len()).rfind(|&i| is_cacheable_conv_message(&msgs_arr[i]));
    let last_asst_idx = (conv_start..msgs_arr.len())
        .rfind(|&i| msgs_arr[i].get("role").and_then(|v| v.as_str()) == Some("assistant"));
    let anchor_idx = last_asst_idx
        .and_then(|a| (conv_start..a).rfind(|&i| is_cacheable_conv_message(&msgs_arr[i])));

    if let Some(a_idx) = anchor_idx {
        if breakpoints_used < MAX_BREAKPOINTS
            && Some(a_idx) != tail_idx
            && attach_ephemeral_cache_control(&mut msgs_arr[a_idx])
        {
            breakpoints_used += 1;
        }
    }

    if let Some(t_idx) = tail_idx {
        if breakpoints_used < MAX_BREAKPOINTS
            && attach_ephemeral_cache_control(&mut msgs_arr[t_idx])
        {
            breakpoints_used += 1;
        }
    }
    debug_assert!(breakpoints_used <= MAX_BREAKPOINTS);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_user_msg() -> ChatMessage {
        ChatMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
            images: None,
            tir_hops: None,
        }
    }

    #[test]
    fn shared_builder_applies_provider_specific_quirks() {
        let cfg = LlmClientConfig::default();
        let msgs = [sample_user_msg()];
        let opts = BasaltRequestOptions::default();

        // OpenRouter uses `reasoning: { effort }` and strips prefix.
        let or_profile = ModelProfile::from_model_and_tir_mode("openrouter/openai/gpt-5.4", "off");
        let or_body = build_openai_body(
            &cfg,
            "openrouter/openai/gpt-5.4",
            &or_profile,
            ThinkingLevel::High,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(or_body["model"], "openai/gpt-5.4");
        assert_eq!(or_body["reasoning"]["effort"], "high");
        assert!(or_body.get("top_k").is_none());

        // LocalOpenAi Qwen applies tool-aware Qwen sampling knobs (chat-only vs tool-active).
        let qwen_profile = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "off");
        let qwen_body = build_openai_body(
            &cfg,
            "qwen4-35b-a3b",
            &qwen_profile,
            ThinkingLevel::Medium,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(qwen_body["model"], "qwen4-35b-a3b");
        assert_eq!(qwen_body["top_k"], 20);
        assert!((qwen_body["temperature"].as_f64().unwrap() - 0.7).abs() < 1e-4);
        assert!((qwen_body["presence_penalty"].as_f64().unwrap() - 0.5).abs() < 1e-4);
        assert_eq!(qwen_body["reasoning_effort"], "medium");

        let sample_tools = [json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a file",
                "parameters": { "type": "object", "properties": {} }
            }
        })];
        let qwen_tool_body = build_openai_body(
            &cfg,
            "qwen4-35b-a3b",
            &qwen_profile,
            ThinkingLevel::High,
            &msgs,
            &sample_tools,
            &opts,
        );
        assert!((qwen_tool_body["temperature"].as_f64().unwrap() - 0.35).abs() < 1e-4);
        assert!((qwen_tool_body["presence_penalty"].as_f64().unwrap() - 0.15).abs() < 1e-4);

        // Gemini omits Qwen sampling knobs and maps reasoning_effort cleanly.
        let gem_profile = ModelProfile::from_model_and_tir_mode("gemini/gemini-2.5-pro", "off");
        let gem_body = build_openai_body(
            &cfg,
            "gemini/gemini-2.5-pro",
            &gem_profile,
            ThinkingLevel::Medium,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(gem_body["model"], "gemini-2.5-pro");
        assert_eq!(gem_body["reasoning_effort"], "medium");
        assert!(gem_body.get("top_k").is_none());
        assert!(gem_body.get("temperature").is_none());
    }

    #[test]
    fn nous_gemini4_neon_clamps_off_to_low_and_injects_sentinel_on_unsigned_replay() {
        let cfg = LlmClientConfig::default();
        let opts = BasaltRequestOptions::default();
        let profile = ModelProfile::from_model_and_tir_mode("nous/google/gemini-4-neon", "off");
        let msgs = [
            sample_user_msg(),
            ChatMessage {
                role: "assistant".to_string(),
                content: String::new(),
                reasoning_content: None,
                tool_calls: Some(json!([
                    {
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "read_file", "arguments": "{\"path\":\"a.txt\"}" }
                    }
                ])),
                tool_call_id: None,
                name: None,
                images: None,
                tir_hops: None,
            },
            ChatMessage {
                role: "tool".to_string(),
                content: "ok".to_string(),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                images: None,
                tir_hops: None,
            },
        ];

        // ThinkingLevel::Off with clamping enabled must send reasoning.effort="low"
        // so Nous Portal does not fall back to uncapped/high default reasoning.
        let body = build_openai_body(
            &cfg,
            "nous/google/gemini-4-neon",
            &profile,
            ThinkingLevel::Off,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(body["model"], "google/gemini-4-neon");
        assert_eq!(body["reasoning"]["effort"], "low");
        assert_eq!(
            body["messages"][1]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            tool_adapt::THOUGHT_SIGNATURE_SENTINEL
        );

        // When clamp_unsupported_thinking is false, Off omits reasoning.
        let mut unclamped = cfg.clone();
        unclamped.clamp_unsupported_thinking = false;
        let body_unclamped = build_openai_body(
            &unclamped,
            "nous/google/gemini-4-neon",
            &profile,
            ThinkingLevel::Off,
            &msgs,
            &[],
            &opts,
        );
        assert!(body_unclamped.get("reasoning").is_none());

        // Gemini 4 Neon via Nous at Max caps to high (OpenRouter/Nous reject xhigh).
        let body_max = build_openai_body(
            &cfg,
            "nous/google/gemini-4-neon",
            &profile,
            ThinkingLevel::Max,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(body_max["reasoning"]["effort"], "high");

        // Gemini 3.0 Pro via Nous clamps medium -> high (3.0 Pro rejects medium).
        let g30_profile =
            ModelProfile::from_model_and_tir_mode("nous/google/gemini-3-pro-preview", "off");
        let g30_body = build_openai_body(
            &cfg,
            "nous/google/gemini-3-pro-preview",
            &g30_profile,
            ThinkingLevel::Medium,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(g30_body["reasoning"]["effort"], "high");
    }

    #[test]
    fn anthropic_cloud_models_attach_ephemeral_cache_control_to_system_prompt() {
        let cfg = LlmClientConfig::default();
        let opts = BasaltRequestOptions::default();
        let claude =
            ModelProfile::from_model_and_tir_mode("nous/anthropic/claude-opus-4.6", "kernel_merge");
        let msgs = [
            ChatMessage {
                role: "system".to_string(),
                content: "Frozen system prompt".to_string(),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: None,
                name: None,
                images: None,
                tir_hops: None,
            },
            sample_user_msg(),
        ];
        let body = build_openai_body(
            &cfg,
            "nous/anthropic/claude-opus-4.6",
            &claude,
            ThinkingLevel::High,
            &msgs,
            &[],
            &opts,
        );
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"][0]["type"], "text");
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            "Frozen system prompt"
        );
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        // Non-Anthropic cloud models keep plain string system content.
        let gpt = ModelProfile::from_model_and_tir_mode("nous/openai/gpt-5.4", "kernel_merge");
        let mut temp_opts = opts.clone();
        temp_opts.temperature = Some(0.8);
        let gpt_body = build_openai_body(
            &cfg,
            "nous/openai/gpt-5.4",
            &gpt,
            ThinkingLevel::High,
            &msgs,
            &[],
            &temp_opts,
        );
        assert_eq!(gpt_body["messages"][0]["content"], "Frozen system prompt");
        // Custom temperature is suppressed for OpenAI/Anthropic when reasoning is active.
        assert!(gpt_body.get("temperature").is_none());
        let gpt_off_body = build_openai_body(
            &cfg,
            "nous/openai/gpt-5.4",
            &gpt,
            ThinkingLevel::Off,
            &msgs,
            &[],
            &temp_opts,
        );
        let temp_val = gpt_off_body["temperature"].as_f64().unwrap();
        assert!((temp_val - 0.8).abs() < 1e-5, "got {temp_val}");
    }

    fn count_cache_controls(v: &Value) -> usize {
        match v {
            Value::Object(map) => {
                let here = usize::from(map.contains_key("cache_control"));
                here + map.values().map(count_cache_controls).sum::<usize>()
            }
            Value::Array(arr) => arr.iter().map(count_cache_controls).sum(),
            _ => 0,
        }
    }

    fn has_empty_text_block(v: &Value) -> bool {
        match v {
            Value::Object(map) => {
                let is_empty_text = map.get("type").and_then(|t| t.as_str()) == Some("text")
                    && map.get("text").and_then(|t| t.as_str()) == Some("");
                is_empty_text || map.values().any(has_empty_text_block)
            }
            Value::Array(arr) => arr.iter().any(has_empty_text_block),
            _ => false,
        }
    }

    fn msg_has_cache_control(msg: &Value) -> bool {
        count_cache_controls(msg) > 0
    }

    fn mk_msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
            images: None,
            tir_hops: None,
        }
    }

    fn sample_tools_list() -> Vec<Value> {
        vec![
            json!({
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": { "type": "object", "properties": {} }
                }
            }),
            json!({
                "type": "function",
                "function": {
                    "name": "terminal",
                    "description": "Run a shell command",
                    "parameters": { "type": "object", "properties": {} }
                }
            }),
        ]
    }

    #[test]
    fn anthropic_prompt_cache_single_turn_with_tools_uses_3_breakpoints() {
        let cfg = LlmClientConfig::default();
        let opts = BasaltRequestOptions::default();
        let claude =
            ModelProfile::from_model_and_tir_mode("nous/anthropic/claude-opus-4.6", "kernel_merge");
        let tools = sample_tools_list();
        let msgs = [mk_msg("system", "System prompt"), mk_msg("user", "Hi")];

        let body = build_openai_body(
            &cfg,
            "nous/anthropic/claude-opus-4.6",
            &claude,
            ThinkingLevel::High,
            &msgs,
            &tools,
            &opts,
        );

        assert_eq!(count_cache_controls(&body), 3);
        assert!(!has_empty_text_block(&body));

        let body_tools = body["tools"].as_array().unwrap();
        // adapt_tools_for_profile may append list_dir; last tool carries the breakpoint.
        let last_tool_idx = body_tools.len() - 1;
        for (idx, tool) in body_tools.iter().enumerate() {
            if idx == last_tool_idx {
                assert_eq!(tool["cache_control"]["type"], "ephemeral");
            } else {
                assert!(tool.get("cache_control").is_none());
            }
        }
        assert!(msg_has_cache_control(&body["messages"][0]));
        assert!(msg_has_cache_control(&body["messages"][1]));
        assert_eq!(
            body["messages"][1]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn anthropic_prompt_cache_multi_round_tool_loop_caps_at_4_and_aligns_anchor() {
        let cfg = LlmClientConfig::default();
        let opts = BasaltRequestOptions::default();
        let claude =
            ModelProfile::from_model_and_tir_mode("nous/anthropic/claude-opus-4.6", "kernel_merge");
        let tools = sample_tools_list();

        let asst_round1 = ChatMessage {
            role: "assistant".to_string(),
            content: String::new(),
            reasoning_content: None,
            tool_calls: Some(json!([
                {"id": "c1", "name": "read_file", "arguments": "{\"path\":\"a.rs\"}"},
                {"id": "c2", "name": "read_file", "arguments": "{\"path\":\"b.rs\"}"}
            ])),
            tool_call_id: None,
            name: None,
            images: None,
            tir_hops: None,
        };
        let tool_c1 = ChatMessage {
            role: "tool".to_string(),
            content: "contents of a.rs".to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: Some("c1".to_string()),
            name: Some("read_file".to_string()),
            images: None,
            tir_hops: None,
        };
        let tool_c2 = ChatMessage {
            role: "tool".to_string(),
            content: "contents of b.rs".to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: Some("c2".to_string()),
            name: Some("read_file".to_string()),
            images: None,
            tir_hops: None,
        };

        // Round 1: [sys, user] -> tail_idx = 1.
        let r1_msgs = vec![mk_msg("system", "Sys"), mk_msg("user", "Inspect files")];
        let r1_body = build_openai_body(
            &cfg,
            "nous/anthropic/claude-opus-4.6",
            &claude,
            ThinkingLevel::High,
            &r1_msgs,
            &tools,
            &opts,
        );
        assert_eq!(count_cache_controls(&r1_body), 3);
        assert!(msg_has_cache_control(&r1_body["messages"][1]));

        // Round 2: [sys, user, asst(content: null), tool_c1, tool_c2]
        // Expect 4 breakpoints total: tools[last], sys(0), anchor_idx=1 (prior tail), tail_idx=4.
        let mut r2_msgs = r1_msgs;
        r2_msgs.push(asst_round1);
        r2_msgs.push(tool_c1);
        r2_msgs.push(tool_c2);
        let r2_body = build_openai_body(
            &cfg,
            "nous/anthropic/claude-opus-4.6",
            &claude,
            ThinkingLevel::High,
            &r2_msgs,
            &tools,
            &opts,
        );
        assert_eq!(count_cache_controls(&r2_body), 4);
        assert!(!has_empty_text_block(&r2_body));
        assert!(r2_body["messages"][2]["content"].is_null());
        assert!(msg_has_cache_control(&r2_body["messages"][0]));
        assert!(msg_has_cache_control(&r2_body["messages"][1]));
        assert!(!msg_has_cache_control(&r2_body["messages"][2]));
        assert!(!msg_has_cache_control(&r2_body["messages"][3]));
        assert!(msg_has_cache_control(&r2_body["messages"][4]));

        // Round 3: append another assistant tool call + tool result.
        // Anchor must advance to Round 2's tail_idx (4), tail moves to 6, total stays 4.
        let asst_round2 = ChatMessage {
            role: "assistant".to_string(),
            content: String::new(),
            reasoning_content: None,
            tool_calls: Some(json!([
                {"id": "c3", "name": "terminal", "arguments": "{\"command\":\"cargo test\"}"}
            ])),
            tool_call_id: None,
            name: None,
            images: None,
            tir_hops: None,
        };
        let tool_c3 = ChatMessage {
            role: "tool".to_string(),
            content: "test result: ok".to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: Some("c3".to_string()),
            name: Some("terminal".to_string()),
            images: None,
            tir_hops: None,
        };
        let mut r3_msgs = r2_msgs;
        r3_msgs.push(asst_round2);
        r3_msgs.push(tool_c3);
        let r3_body = build_openai_body(
            &cfg,
            "nous/anthropic/claude-opus-4.6",
            &claude,
            ThinkingLevel::High,
            &r3_msgs,
            &tools,
            &opts,
        );
        assert_eq!(count_cache_controls(&r3_body), 4);
        assert!(msg_has_cache_control(&r3_body["messages"][0]));
        assert!(!msg_has_cache_control(&r3_body["messages"][1]));
        assert!(msg_has_cache_control(&r3_body["messages"][4]));
        assert!(!msg_has_cache_control(&r3_body["messages"][5]));
        assert!(msg_has_cache_control(&r3_body["messages"][6]));
    }

    #[test]
    fn anthropic_prompt_cache_handles_multipart_image_and_never_emits_empty_text() {
        let cfg = LlmClientConfig::default();
        let opts = BasaltRequestOptions::default();
        let claude =
            ModelProfile::from_model_and_tir_mode("openrouter/anthropic/claude-sonnet-4.6", "off");
        let img_only_user = ChatMessage {
            role: "user".to_string(),
            content: String::new(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
            images: Some(vec!["data:image/png;base64,AAA".to_string()]),
            tir_hops: None,
        };
        // Empty system message must not consume a breakpoint or emit an empty text block.
        let msgs = [mk_msg("system", ""), img_only_user];
        let body = build_openai_body(
            &cfg,
            "openrouter/anthropic/claude-sonnet-4.6",
            &claude,
            ThinkingLevel::High,
            &msgs,
            &sample_tools_list(),
            &opts,
        );

        assert!(!has_empty_text_block(&body));
        assert_eq!(count_cache_controls(&body), 2); // tools[last] + user image part
        assert!(!msg_has_cache_control(&body["messages"][0]));
        let parts = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], "image_url");
        assert_eq!(parts[0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn anthropic_prompt_cache_systemless_user_first_and_non_anthropic_cloud_zero() {
        let cfg = LlmClientConfig::default();
        let opts = BasaltRequestOptions::default();
        let tools = sample_tools_list();
        let msgs = [
            mk_msg("user", "First question"),
            mk_msg("assistant", "First answer"),
            mk_msg("user", "Follow up"),
        ];

        // Systemless user-first Anthropic request: conv_start = 0, caches tools + anchor(0) + tail(2).
        let claude =
            ModelProfile::from_model_and_tir_mode("openrouter/anthropic/claude-sonnet-4.6", "off");
        let claude_body = build_openai_body(
            &cfg,
            "openrouter/anthropic/claude-sonnet-4.6",
            &claude,
            ThinkingLevel::High,
            &msgs,
            &tools,
            &opts,
        );
        assert_eq!(count_cache_controls(&claude_body), 3);
        assert!(msg_has_cache_control(&claude_body["messages"][0]));
        assert!(!msg_has_cache_control(&claude_body["messages"][1]));
        assert!(msg_has_cache_control(&claude_body["messages"][2]));

        // Non-Anthropic cloud models must receive 0 cache_control blocks.
        for model in ["nous/openai/gpt-5.4", "nous/google/gemini-4-neon"] {
            let profile = ModelProfile::from_model_and_tir_mode(model, "kernel_merge");
            let body = build_openai_body(
                &cfg,
                model,
                &profile,
                ThinkingLevel::High,
                &msgs,
                &tools,
                &opts,
            );
            assert_eq!(
                count_cache_controls(&body),
                0,
                "{model} must not receive Anthropic cache_control blocks"
            );
        }
    }

    #[test]
    fn local_openai_forwards_reasoning_budget_tokens_and_omits_on_off_and_cloud() {
        let cfg = LlmClientConfig {
            reasoning_budget_tokens: 12288,
            ..LlmClientConfig::default()
        };
        let msgs = [sample_user_msg()];
        let glimmer = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
        assert_eq!(glimmer.provider, ProviderKind::LocalOpenAi);

        // Default fallback to ThinkingLevel::budget_tokens when no override is set.
        let high_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::High,
            &msgs,
            &[],
            &BasaltRequestOptions::default(),
        );
        assert_eq!(high_body["reasoning_budget_tokens"], 12288);

        let med_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::Medium,
            &msgs,
            &[],
            &BasaltRequestOptions::default(),
        );
        assert_eq!(med_body["reasoning_budget_tokens"], 8192);

        let low_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::Low,
            &msgs,
            &[],
            &BasaltRequestOptions::default(),
        );
        assert_eq!(low_body["reasoning_budget_tokens"], 1024);

        // Skipping thinking leaves the effort alone, because Glimmer writes the effort into
        // the system message at the front of the prompt.
        assert!(med_body.get("enable_thinking").is_none());
        let skip_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::Medium,
            &msgs,
            &[],
            &BasaltRequestOptions {
                skip_thinking: true,
                ..BasaltRequestOptions::default()
            },
        );
        assert_eq!(skip_body["reasoning_effort"], "medium");
        assert_eq!(skip_body["enable_thinking"], false);

        // Adaptive override takes precedence when > 0 and thinking != Off.
        let override_opts = BasaltRequestOptions {
            reasoning_budget_tokens_override: Some(3072),
            ..Default::default()
        };
        let override_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::High,
            &msgs,
            &[],
            &override_opts,
        );
        assert_eq!(override_body["reasoning_budget_tokens"], 3072);

        // Zero override falls back to ThinkingLevel::budget_tokens.
        let zero_opts = BasaltRequestOptions {
            reasoning_budget_tokens_override: Some(0),
            ..Default::default()
        };
        let zero_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::High,
            &msgs,
            &[],
            &zero_opts,
        );
        assert_eq!(zero_body["reasoning_budget_tokens"], 12288);

        // ThinkingLevel::Off omits reasoning_budget_tokens even if override is set,
        // while explicitly signalling reasoning_effort="none" and reasoning_budget=0
        // so local Barbatos / Glimmer endpoints actually disable thinking.
        let off_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::Off,
            &msgs,
            &[],
            &override_opts,
        );
        assert!(off_body.get("reasoning_budget_tokens").is_none());
        assert_eq!(off_body["reasoning_effort"], "none");
        assert_eq!(off_body["reasoning_budget"], 0);
        // Glimmer receives tool-aware local sampling defaults just like Qwen.
        assert!((off_body["temperature"].as_f64().unwrap() - 0.7).abs() < 1e-4);
        let glimmer_tool_body = build_openai_body(
            &cfg,
            "glimmer-1.5-abliterated",
            &glimmer,
            ThinkingLevel::High,
            &msgs,
            &[
                json!({"type": "function", "function": {"name": "read_file", "parameters": {"type": "object"}}}),
            ],
            &BasaltRequestOptions::default(),
        );
        assert!((glimmer_tool_body["temperature"].as_f64().unwrap() - 0.35).abs() < 1e-4);
        assert!((glimmer_tool_body["presence_penalty"].as_f64().unwrap() - 0.15).abs() < 1e-4);

        // Cloud providers never receive reasoning_budget_tokens.
        for cloud_model in [
            "nous/openai/gpt-5.4",
            "openrouter/anthropic/claude-opus-4.6",
            "gemini/gemini-2.5-pro",
        ] {
            let cloud_profile = ModelProfile::from_model_and_tir_mode(cloud_model, "off");
            let cloud_body = build_openai_body(
                &cfg,
                cloud_model,
                &cloud_profile,
                ThinkingLevel::High,
                &msgs,
                &[],
                &override_opts,
            );
            assert!(
                cloud_body.get("reasoning_budget_tokens").is_none(),
                "{cloud_model} must not emit reasoning_budget_tokens"
            );
        }

        // OpenAI models on OpenRouter/Nous receive session-scoped prompt_cache_key.
        let openai_profile = ModelProfile::from_model_and_tir_mode("nous/openai/gpt-5.4", "off");
        let opts_with_sid = BasaltRequestOptions {
            session_header: Some("sess-42".to_string()),
            ..Default::default()
        };
        let openai_body = build_openai_body(
            &cfg,
            "nous/openai/gpt-5.4",
            &openai_profile,
            ThinkingLevel::High,
            &msgs,
            &[],
            &opts_with_sid,
        );
        assert_eq!(openai_body["prompt_cache_key"], "modesty:sess-42");
    }
}
