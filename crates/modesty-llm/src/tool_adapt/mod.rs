//! Tool, schema, message, and prompt adaptation for cloud and local non-TIR models.
//!
//! Modesty's native fast path targets local Barbatos TIR models (e.g. Muse Glimmer 1.5
//! and legacy Qwen4/Inkling TIR profiles with `kernel_merge`), where read-only inspection,
//! recall, and shadow verification execute in-GPU.
//! Cloud providers (`nous/*`, `openrouter/*`, `gemini/*`) and local non-TIR models
//! (e.g. `qwen4-35b-a3b` or any model with `tir_mode = "off"`) run standard OpenAI-style
//! outer tool-calling loops and require:
//! 1. Standard OpenAI `tool_calls` wire format (`{id, type: "function", function: {name, arguments}}`)
//!    with backward-compatible normalization of legacy flat SQLite history rows.
//! 2. Provider/model-family message sanitization (stripping Basalt-only `reasoning_content`,
//!    preserving Gemini `extra_content`/`thought_signature`, merging consecutive `user`
//!    messages for Anthropic/Gemini, normalizing null/non-empty content).
//! 3. Provider-safe JSON Schema sanitization (ensuring `array` has `items`, stripping
//!    Gemini-incompatible schema keywords like `additionalProperties`/`default`/`$defs`).
//! 4. Clean non-TIR system prompts and tool descriptions (plus the read-only `list_dir`
//!    outer helper and safe alias normalization if a model emits TIR or family-specific
//!    tool names).

pub mod alias;
pub mod content_gate;
pub mod profile;
pub mod schema;
pub mod text_calls;

pub use alias::{normalize_tool_call, render_list_dir};
pub use content_gate::ContentGate;
pub use profile::{
    apply_thought_signature_sentinel, detect_model_family, is_tir_capable_local_model,
    map_gemini_reasoning_effort, strip_extra_content_for_replay, thought_signature_of, ModelFamily,
    ModelProfile, ProviderKind, THOUGHT_SIGNATURE_SENTINEL,
};
pub use schema::{
    adapt_messages_for_profile, adapt_system_prompt_for_profile,
    adapt_system_prompt_for_profile_and_tools, adapt_tools_for_profile,
    adapt_tools_for_profile_minimal, is_minimal_mode_allowed_tool, list_dir_tool_spec,
    minimal_frontier_system_lead, minimal_frontier_system_lead_for_tools,
    normalize_arguments_string, normalize_tool_calls_array, sanitize_tool_spec_schema,
    tool_calls_to_openai_value, TIR_RECALL_FIRST_RULE_LEAN,
};
pub use text_calls::{extract_text_tool_calls, merge_extracted_text_tool_calls};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatMessage, ThinkingLevel, ToolCall};
    use serde_json::{json, Value};

    fn sample_msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }
    }

    #[test]
    fn model_profile_classification_and_reasoning_effort() {
        let tir = ModelProfile::from_model_and_tir_mode("inkling2-mini", "kernel_merge");
        assert_eq!(tir.provider, ProviderKind::BasaltTir);
        assert!(tir.is_tir);
        assert!(!tir.is_cloud);
        assert_eq!(tir.prompt_cache_key(), "tir:inkling2-mini");

        let tir_off = ModelProfile::from_model_and_tir_mode("inkling2-mini", "off");
        assert_eq!(tir_off.provider, ProviderKind::LocalOpenAi);
        assert!(!tir_off.is_tir);

        let qwen = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
        assert_eq!(qwen.provider, ProviderKind::BasaltTir);
        assert_eq!(qwen.family, ModelFamily::Qwen);
        assert!(qwen.is_tir);
        assert!(!qwen.is_cloud);

        let glimmer =
            ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "kernel_merge");
        assert_eq!(glimmer.provider, ProviderKind::BasaltTir);
        assert_eq!(glimmer.family, ModelFamily::Glimmer);
        assert!(glimmer.is_tir);
        assert!(!glimmer.is_cloud);
        assert!(glimmer.uses_local_tool_sampling());
        assert_eq!(glimmer.prompt_cache_key(), "tir:glimmer-1.5-abliterated");

        let glimmer_off = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
        assert_eq!(glimmer_off.provider, ProviderKind::LocalOpenAi);
        assert_eq!(glimmer_off.family, ModelFamily::Glimmer);
        assert!(!glimmer_off.is_tir);
        assert!(glimmer_off.uses_local_tool_sampling());

        let claude = ModelProfile::from_model_and_tir_mode(
            "nous/anthropic/claude-sonnet-4.6",
            "kernel_merge",
        );
        assert_eq!(claude.provider, ProviderKind::Nous);
        assert_eq!(claude.family, ModelFamily::Anthropic);
        assert!(claude.is_cloud);
        assert!(!claude.is_tir);
        assert!(claude.should_merge_consecutive_users());
        assert_eq!(
            claude.cloud_reasoning_effort(ThinkingLevel::Max),
            Some("high")
        );
        assert_eq!(claude.cloud_reasoning_effort(ThinkingLevel::Off), None);

        let gem_nous =
            ModelProfile::from_model_and_tir_mode("nous/google/gemini-4-neon", "kernel_merge");
        assert_eq!(gem_nous.provider, ProviderKind::Nous);
        assert_eq!(gem_nous.family, ModelFamily::Gemini);
        assert!(gem_nous.needs_gemini_schema());

        let gem_direct =
            ModelProfile::from_model_and_tir_mode("gemini/gemini-2.5-pro", "kernel_merge");
        assert_eq!(gem_direct.provider, ProviderKind::Gemini);
        assert_eq!(gem_direct.family, ModelFamily::Gemini);
        assert!(gem_direct.needs_gemini_schema());

        let gpt =
            ModelProfile::from_model_and_tir_mode("openrouter/openai/gpt-4.1", "kernel_merge");
        assert_eq!(gpt.provider, ProviderKind::OpenRouter);
        assert_eq!(gpt.family, ModelFamily::OpenAi);
        assert!(!gpt.include_tool_message_name());
    }

    #[test]
    fn tool_calls_wire_normalization_and_legacy_flat_upgrade() {
        let legacy = json!([
            {"id": "call_flat", "name": "terminal", "arguments": "{\"command\":\"ls\"}"},
            {"id": "", "type": "function", "function": {"name": "fleet_health", "arguments": ""}, "extra_content": {"google": {"thought_signature": "sig-abc"}}}
        ]);

        let for_gemini = normalize_tool_calls_array(&legacy, true).unwrap();
        let arr = for_gemini.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["type"], "function");
        assert_eq!(arr[0]["function"]["name"], "terminal");
        assert_eq!(arr[0]["function"]["arguments"], "{\"command\":\"ls\"}");
        assert_eq!(arr[1]["id"], "synthetic_call_1");
        assert_eq!(arr[1]["function"]["arguments"], "{}");
        assert_eq!(
            arr[1]["extra_content"]["google"]["thought_signature"],
            "sig-abc"
        );

        let for_openai = normalize_tool_calls_array(&legacy, false).unwrap();
        assert!(for_openai[1].get("extra_content").is_none());

        let fresh = tool_calls_to_openai_value(&[ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "".into(),
            extra_content: Some(json!({"google": {"thought_signature": "s1"}})),
        }]);
        assert_eq!(fresh[0]["type"], "function");
        assert_eq!(fresh[0]["function"]["name"], "read_file");
        assert_eq!(fresh[0]["function"]["arguments"], "{}");
        assert_eq!(
            fresh[0]["extra_content"]["google"]["thought_signature"],
            "s1"
        );
    }

    #[test]
    fn adapt_messages_strips_reasoning_sets_null_content_and_merges_users() {
        let mut assistant_tc = sample_msg("assistant", "");
        assistant_tc.reasoning_content = Some("internal basalt thinking".into());
        assistant_tc.tool_calls = Some(json!([
            {"id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
        ]));

        let mut tool_msg = sample_msg("tool", "");
        tool_msg.tool_call_id = Some("call_1".into());
        tool_msg.name = Some("read_file".into());

        let mut img_user = sample_msg("user", "look at this");
        img_user.images = Some(vec!["data:image/png;base64,AAA".into()]);

        let msgs = vec![
            sample_msg("system", "sys"),
            sample_msg("user", "[Session Context Update]"),
            img_user,
            assistant_tc,
            tool_msg,
            sample_msg("assistant", "   "), // empty assistant turn -> skipped
            sample_msg("assistant", "done"),
        ];

        let claude = ModelProfile::from_model_and_tir_mode(
            "nous/anthropic/claude-sonnet-4.6",
            "kernel_merge",
        );
        let adapted = adapt_messages_for_profile(&msgs, &claude);

        // Consecutive user messages merged into 1 multipart user message, empty assistant skipped
        assert_eq!(adapted.len(), 5);
        assert_eq!(adapted[1]["role"], "user");
        assert!(adapted[1]["content"].is_array());
        assert!(adapted[1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[Session Context Update]"));
        assert_eq!(adapted[2]["role"], "assistant");
        assert!(adapted[2]["content"].is_null());
        assert!(adapted[2].get("reasoning_content").is_none());
        assert_eq!(adapted[2]["tool_calls"][0]["type"], "function");
        assert_eq!(adapted[2]["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(adapted[3]["role"], "tool");
        assert_eq!(adapted[3]["content"], "(empty tool output)");
        assert!(adapted[3].get("name").is_none()); // stripped for Anthropic
        assert_eq!(adapted[4]["content"], "done");

        // LocalOpenAi preserves in-turn reasoning_content for warm local KV prefix reuse.
        let local_glimmer = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
        let local_adapted = adapt_messages_for_profile(&msgs, &local_glimmer);
        let local_asst = local_adapted
            .iter()
            .find(|m| m["role"] == "assistant" && m.get("tool_calls").is_some())
            .expect("assistant tool call message");
        assert_eq!(local_asst["reasoning_content"], "internal basalt thinking");

        // Consecutive plain assistant turns also merge for Anthropic/Gemini strict alternation.
        let dup_asst = vec![
            sample_msg("user", "hi"),
            sample_msg("assistant", "part one"),
            sample_msg("assistant", "part two"),
            sample_msg("user", "next"),
        ];
        let merged = adapt_messages_for_profile(&dup_asst, &claude);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[1]["role"], "assistant");
        assert_eq!(merged[1]["content"], "part one\n\npart two");
    }

    #[test]
    fn adapt_system_prompt_rewrites_tir_lead_and_preserves_custom_sections() {
        let custom_tir_prompt = "You are Modesty, a self-modifiable Rust + Electron agent harness running Inkling-2-Mini on Basalt TIR v4 with `kernel_merge`. Always use native/TIR-accelerated tools (`fork_think`, `fs_inspect`). FLEET ACCESS: Use mcp__fleet__fleet_health. SELF-MODIFICATION: Edit ~/modesty and run self_rebuild.";

        let claude = ModelProfile::from_model_and_tir_mode(
            "nous/anthropic/claude-sonnet-4.6",
            "kernel_merge",
        );
        // When mcp__fleet__fleet_health IS callable, FLEET ACCESS is preserved.
        let adapted_with_fleet = adapt_system_prompt_for_profile_and_tools(
            custom_tir_prompt,
            &claude,
            &["terminal", "edit_file", "mcp__fleet__fleet_health"],
        );
        assert!(adapted_with_fleet.contains("nous/anthropic/claude-sonnet-4.6"));
        assert!(adapted_with_fleet.contains("NOT Basalt TIR"));
        assert!(adapted_with_fleet.contains("FLEET ACCESS: Use mcp__fleet__fleet_health."));
        assert!(adapted_with_fleet.contains("SELF-MODIFICATION: Edit ~/modesty"));
        assert!(!adapted_with_fleet.contains("running Inkling-2-Mini on Basalt TIR v4"));
        assert!(!adapted_with_fleet.contains("self_rebuild"));
        assert!(!adapted_with_fleet.contains("fs_inspect"));

        // When mcp__fleet__fleet_health is NOT callable, FLEET ACCESS is stripped.
        let adapted = adapt_system_prompt_for_profile(custom_tir_prompt, &claude);
        assert!(adapted.contains("nous/anthropic/claude-sonnet-4.6"));
        assert!(adapted.contains("NOT Basalt TIR"));
        assert!(!adapted.contains("mcp__fleet__fleet_health"));
        assert!(adapted.contains("SELF-MODIFICATION: Edit ~/modesty"));
        assert!(!adapted.contains("self_rebuild"));
        assert!(!adapted.contains("fs_inspect"));

        // `coder` persona tail in Standard non-TIR mode must scrub TIR tools while keeping Method/Reporting.
        let coder_prompt = "You are a build-and-fix engineering agent running on Basalt TIR v4 (`kernel_merge`).\n\n## Method\n1. Read the relevant source AND sibling test files before touching anything (`fs_inspect`, `search_files`, `read_file` run in-GPU in <15ms). Never edit blind.\n2. Verify thoroughly before stopping via `sandbox_shell` / `sandbox_test` or `terminal`.\n\n## Reporting\nLead with the result.";
        let adapted_coder = adapt_system_prompt_for_profile_and_tools(
            coder_prompt,
            &claude,
            &[
                "read_file",
                "search_files",
                "edit_file",
                "terminal",
                "describe_tool",
            ],
        );
        assert!(adapted_coder.contains("## Method"));
        assert!(adapted_coder.contains("## Reporting"));
        assert!(adapted_coder.contains("`search_files`, `read_file`"));
        assert!(adapted_coder.contains("via `terminal`"));
        for tir_tool in ["fs_inspect", "sandbox_shell", "sandbox_test", "in-GPU"] {
            assert!(
                !adapted_coder.contains(tir_tool),
                "coder non-TIR prompt leaked {tir_tool}:\n{adapted_coder}"
            );
        }

        // Custom system_prompt mentioning describe_tool / mcp__fleet__* / mcp__browser__* strips
        // them when absent from callable_tool_names (both TIR and non-TIR, e.g. MODESTY_EAGER_BUILTIN_TOOLS=1),
        // and stays UTF-8 safe around multibyte characters like `—`.
        let custom_cfg_prompt = "You are Modesty running on local Barbatos — standard check. Call `describe_tool` for extended schemas. Use `mcp__fleet__fleet_health` for fleet checks.\n- Browser: `mcp__browser__browser_open`.\nSELF-MODIFICATION: Edit ~/modesty.";
        let tir_profile =
            ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "kernel_merge");
        for prof in [&tir_profile, &claude] {
            let adapted_cfg = adapt_system_prompt_for_profile_and_tools(
                custom_cfg_prompt,
                prof,
                &["read_file", "edit_file", "terminal"],
            );
            assert!(adapted_cfg.contains("SELF-MODIFICATION: Edit ~/modesty."));
            for forbidden in [
                "describe_tool",
                "mcp__fleet__fleet_health",
                "mcp__browser__browser_open",
            ] {
                assert!(
                    !adapted_cfg.contains(forbidden),
                    "model={} prompt leaked uncallable {forbidden}:\n{adapted_cfg}",
                    prof.raw_model
                );
            }
        }

        // Callable-tool-aware prompt helpers only mention callable tools + describe_tool.
        let minimal_lead = minimal_frontier_system_lead_for_tools(
            &claude,
            &["edit_file", "write_file", "terminal", "describe_tool"],
        );
        assert!(minimal_lead.contains("`terminal`"));
        assert!(minimal_lead.contains("`describe_tool`"));
        for forbidden in [
            "read_file",
            "search_files",
            "subagent",
            "bg_task",
            "job",
            "self_rebuild",
            "mcp_plugin",
            "hindsight_retain",
            "hindsight_reflect",
            "plan_set",
            "goal_update",
            "loop_track",
        ] {
            assert!(
                !minimal_lead.contains(forbidden),
                "minimal lead must omit unadvertised {forbidden}: {minimal_lead}"
            );
        }

        // Custom non-TIR persona prompt is preserved verbatim after a short runtime note
        let custom_persona = "You are a concise accounting reviewer.";
        let adapted_persona = adapt_system_prompt_for_profile(custom_persona, &claude);
        assert!(adapted_persona.contains(custom_persona));
        assert!(adapted_persona.contains("nous/anthropic/claude-sonnet-4.6"));
    }

    #[test]
    fn normalize_tool_call_maps_tir_and_family_aliases() {
        let mk = |name: &str, args: Value| ToolCall {
            id: "id1".into(),
            name: name.into(),
            arguments: args.to_string(),
            extra_content: None,
        };

        let ls = normalize_tool_call(&mk("fs_inspect", json!({"op": "ls", "path": "crates"})));
        assert_eq!(ls.name, "list_dir");
        assert_eq!(
            serde_json::from_str::<Value>(&ls.arguments).unwrap()["path"],
            "crates"
        );

        let rg = normalize_tool_call(&mk(
            "fs_inspect",
            json!({"op": "rg", "query": "foo", "dir": "src"}),
        ));
        assert_eq!(rg.name, "search_files");
        let rg_a: Value = serde_json::from_str(&rg.arguments).unwrap();
        assert_eq!(rg_a["pattern"], "foo");
        assert_eq!(rg_a["path"], "src");

        let rd = normalize_tool_call(&mk(
            "fs_inspect",
            json!({"op": "read_lines", "path": "a.rs", "start_line": 10, "end_line": 25}),
        ));
        assert_eq!(rd.name, "read_file");
        let rd_a: Value = serde_json::from_str(&rd.arguments).unwrap();
        assert_eq!(rd_a["offset"], 10);
        assert_eq!(rd_a["limit"], 16);

        let kb = normalize_tool_call(&mk("kb_recall", json!({"q": "proton vpn"})));
        assert_eq!(kb.name, "hindsight_recall");
        assert_eq!(
            serde_json::from_str::<Value>(&kb.arguments).unwrap()["query"],
            "proton vpn"
        );

        let sh = normalize_tool_call(&mk("bash", json!({"cmd": "git status"})));
        assert_eq!(sh.name, "terminal");
        assert_eq!(
            serde_json::from_str::<Value>(&sh.arguments).unwrap()["command"],
            "git status"
        );

        let ed = normalize_tool_call(&mk(
            "str_replace",
            json!({"file_path": "x.rs", "old_string": "a", "new_string": "b"}),
        ));
        assert_eq!(ed.name, "edit_file");
        let ed_a: Value = serde_json::from_str(&ed.arguments).unwrap();
        assert_eq!(ed_a["path"], "x.rs");
        assert_eq!(ed_a["old_str"], "a");
        assert_eq!(ed_a["new_str"], "b");
    }

    #[test]
    fn render_list_dir_lists_sorted_entries_and_skips_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.path().join(".hidden"), "secret").unwrap();

        let out = render_list_dir(dir.path(), 2, false).unwrap();
        assert!(out.contains("src/"));
        assert!(out.contains("src/main.rs"));
        assert!(out.contains("target/ (skipped)"));
        assert!(!out.contains(".hidden"));

        let out_hidden = render_list_dir(dir.path(), 2, true).unwrap();
        assert!(out_hidden.contains(".hidden"));
    }

    #[test]
    fn normalize_tool_call_strips_glimmer_dotted_and_namespaced_names() {
        let mk = |name: &str, args: Value| ToolCall {
            id: "id1".into(),
            name: name.into(),
            arguments: args.to_string(),
            extra_content: None,
        };

        let term = normalize_tool_call(&mk("terminal.terminal", json!({"cmd": "echo ok"})));
        assert_eq!(term.name, "terminal");
        assert_eq!(
            serde_json::from_str::<Value>(&term.arguments).unwrap()["command"],
            "echo ok"
        );

        let lt = normalize_tool_call(&mk("loop_track.loop_track", json!({"action": "list"})));
        assert_eq!(lt.name, "loop_track");

        let bs = normalize_tool_call(&mk("body_state.body_state", json!({"detail": "summary"})));
        assert_eq!(bs.name, "body_state");

        let hs = normalize_tool_call(&mk("hindsight_recall.budget", json!({"query": "fleet"})));
        assert_eq!(hs.name, "hindsight_recall");

        let ws = normalize_tool_call(&mk("web_search.web_search", json!({"query": "rust"})));
        assert_eq!(ws.name, "web_search");

        let ns = normalize_tool_call(&mk(
            "default_api:terminal.terminal",
            json!({"command": "date"}),
        ));
        assert_eq!(ns.name, "terminal");

        let mcp_dup = normalize_tool_call(&mk("mcp__fleet__status.mcp__fleet__status", json!({})));
        assert_eq!(mcp_dup.name, "mcp__fleet__status");

        let multi_dot = normalize_tool_call(&mk("api.builtin.read_file", json!({"path": "a.rs"})));
        assert_eq!(multi_dot.name, "read_file");

        // Syntax-only JSON repair: markdown fences, trailing comma, unescaped newline in string.
        let fenced_tc = ToolCall {
            id: "id2".into(),
            name: "read_file".into(),
            arguments: "```json\n{\"path\": \"a.rs\", \"note\": \"line1\nline2\",}\n```".into(),
            extra_content: None,
        };
        let repaired = normalize_tool_call(&fenced_tc);
        let parsed: Value = serde_json::from_str(&repaired.arguments).expect("repaired json");
        assert_eq!(parsed["path"], "a.rs");
        assert_eq!(parsed["note"], "line1\nline2");

        // Truncated/unrecoverable JSON stays untouched so caller rejects it properly.
        let broken_tc = ToolCall {
            id: "id3".into(),
            name: "write_file".into(),
            arguments: "{\"path\": \"a.rs\", \"content\": \"unterminated".into(),
            extra_content: None,
        };
        let still_broken = normalize_tool_call(&broken_tc);
        assert!(serde_json::from_str::<Value>(&still_broken.arguments).is_err());

        let mcp = normalize_tool_call(&mk("mcp__fleet__status", json!({})));
        assert_eq!(mcp.name, "mcp__fleet__status");

        let custom = normalize_tool_call(&mk("custom_ns.some_op", json!({})));
        assert_eq!(custom.name, "custom_ns.some_op");

        let bad_json = normalize_tool_call(&ToolCall {
            id: "id2".into(),
            name: "terminal.terminal".into(),
            arguments: "{not json".into(),
            extra_content: None,
        });
        assert_eq!(bad_json.name, "terminal");
    }
}
