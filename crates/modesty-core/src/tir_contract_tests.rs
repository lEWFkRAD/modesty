//! Offline contract tests for the Modesty <-> Barbatos native TIR boundary.
//!
//! These tests are deliberately narrow and network-free. They pin the behaviours Modesty still owns
//! while Barbatos owns interception, TIR execution, reasoning continuity and sampling:
//!
//! 1. Duplicate interventions — at most one intra-turn TIR routing nudge, no empty-response retry
//!    when Barbatos itself reported the TIR hop budget, and monotonic empty-retry escalation.
//! 2. Budgets — the adaptive reasoning budget never exceeds the configured base, applies to
//!    `Medium`/`High`/`Max` effort (even with active plans/goals), and leaves `Off`/`Low` uncapped.
//! 3. Failure recovery — empty-completion retries cap consecutively and per turn, then recover
//!    after `reset_consecutive`.
//! 4. Non-TIR fallback — non-TIR profiles keep TIR enabled in retries, keep their outer tool
//!    surface (no harness-side schema dedup), and never receive TIR routing tails.

use std::collections::HashSet;

use modesty_rsi::TirHopRecord;

use crate::history::{
    build_empty_retry_directive, EmptyRetryTracker, MAX_CONSECUTIVE_EMPTY_RETRIES,
    MAX_TOTAL_EMPTY_RETRIES_PER_TURN,
};
use crate::runtime::turn_loop::{
    adaptive_reasoning_budget_cap_with, should_emit_tir_bypass_nudge, tir_cap_reached,
    tir_read_advice,
};
use crate::tool_adapt::{adapt_tools_for_profile, minimal_frontier_system_lead, ModelProfile};
use crate::{ModestyConfig, ModestyRuntime, ThinkingLevel};

fn tool_names(specs: &[serde_json::Value]) -> Vec<String> {
    specs
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(|v| v.as_str()))
        .map(str::to_string)
        .collect()
}

#[test]
fn tir_read_advice_neutral_is_capability_neutral_and_actionable() {
    // Exact text handed to the pending nudge (round_loop.rs: tir_read_advice).
    // Neutral/opt-in must not name tools Qwen may not see, promise shell/
    // execution, or claim what a zero hop count proves.
    let hint = tir_read_advice("neutral").expect("neutral mode must produce a hint");
    assert!(hint.contains("different approach"), "hint={hint}");
    assert!(hint.contains("check what you already have"), "hint={hint}");
    assert!(hint.contains("different way"), "hint={hint}");
    assert!(
        hint.contains("use the evidence you gathered"),
        "hint={hint}"
    );
    for forbidden in [
        "fs_inspect",
        "read_file",
        "search_files",
        "sys_probe",
        "kb_recall",
        "sandbox_shell",
        "terminal",
        "shell",
        "TIR",
        "native",
        "in-GPU",
        "GPU",
        "0 native",
        "read-only",
    ] {
        assert!(
            !hint.contains(forbidden),
            "neutral hint names/claims {forbidden:?}: {hint}"
        );
    }
    // Default/control and incorrect values keep legacy wording.
    assert_eq!(tir_read_advice(""), tir_read_advice("legacy"));
    assert_eq!(tir_read_advice("bogus-mode"), tir_read_advice("legacy"));
    assert_eq!(tir_read_advice("silent"), None);
}

#[test]
fn tir_bypass_nudge_is_single_shot_and_tir_only() {
    for candidates in [0u32, 1, 3, 4, 5, 100] {
        for hops in [0usize, 1, 2] {
            for already_sent in [false, true] {
                for pending in [false, true] {
                    let expected = candidates >= 4 && hops == 0 && !already_sent && !pending;
                    assert_eq!(
                        should_emit_tir_bypass_nudge(true, already_sent, hops, candidates, pending),
                        expected,
                        "TIR predicate mismatch: candidates={candidates} hops={hops} \
                         sent={already_sent} pending={pending}"
                    );
                    // Non-TIR models must never receive a native-TIR routing reminder.
                    assert!(
                        !should_emit_tir_bypass_nudge(
                            false,
                            already_sent,
                            hops,
                            candidates,
                            pending
                        ),
                        "non-TIR profile must not get a TIR nudge"
                    );
                }
            }
        }
    }
}

#[test]
fn tir_cap_suppresses_duplicate_empty_retry() {
    let cap_hop = TirHopRecord {
        tool: "fs_inspect".into(),
        summary: "maximum TIR calls reached".into(),
        ok: false,
        latency_ms: 0.0,
        ..Default::default()
    };
    let plain_failed_fast_hop = TirHopRecord {
        tool: "fs_inspect".into(),
        summary: "read blocked".into(),
        ok: false,
        latency_ms: 0.0,
        ..Default::default()
    };
    let slow_failed_hop = TirHopRecord {
        tool: "fs_inspect".into(),
        summary: "read blocked".into(),
        ok: false,
        latency_ms: 42.0,
        ..Default::default()
    };
    let ok_hop = TirHopRecord {
        tool: "fs_inspect".into(),
        summary: "read ok".into(),
        ok: true,
        latency_ms: 0.5,
        ..Default::default()
    };

    // Engine-reported cap on an empty reply: Modesty must not retry.
    assert!(tir_cap_reached(
        true,
        true,
        std::slice::from_ref(&cap_hop),
        ""
    ));
    // An empty reply plus any failed zero-latency hop counts as the engine cap
    // (the engine emits these synchronously when it exhausts its hop budget).
    assert!(tir_cap_reached(true, true, &[plain_failed_fast_hop], ""));
    // Reasoning text is the other engine-side cap signal.
    assert!(tir_cap_reached(
        true,
        true,
        &[],
        "maximum TIR calls reached"
    ));
    // Real failures and successful hops are ordinary empty replies, not budget signals.
    assert!(!tir_cap_reached(true, true, &[slow_failed_hop], ""));
    assert!(!tir_cap_reached(true, true, &[ok_hop], ""));
    // Cap detection is TIR-only and only applies to empty replies.
    assert!(!tir_cap_reached(
        false,
        true,
        &[],
        "maximum TIR calls reached"
    ));
    assert!(!tir_cap_reached(
        true,
        false,
        &[],
        "maximum TIR calls reached"
    ));
}

#[test]
fn adaptive_reasoning_budget_never_exceeds_base_and_respects_round_contract() {
    const DEFAULT_BASE: u32 = 12_288;
    let bases = [0u32, 512, 3072, 3073, 6144, 6145, 12_288, 32_768];
    let short_prompts = ["", "hi", "what port is barbatos on?"];
    let long_prompt = "x".repeat(160);
    let complex_prompts = [
        "Refactor crates/modesty-core/src/runtime/turn_loop.rs to fix compaction",
        "line one\nline two",
        "```rust\nfn main() {}\n```",
        long_prompt.as_str(),
    ];

    for &base in &bases {
        let effective_base = if base > 0 { base } else { DEFAULT_BASE };
        for &thinking in ThinkingLevel::ALL {
            for round in 0usize..5 {
                for prior_tools in [false, true] {
                    for goal_or_plan in [false, true] {
                        for disabled in [false, true] {
                            for prompt in short_prompts.iter().chain(complex_prompts.iter()) {
                                let cap = adaptive_reasoning_budget_cap_with(
                                    base,
                                    thinking,
                                    round,
                                    prompt,
                                    prior_tools,
                                    goal_or_plan,
                                    disabled,
                                );
                                let context = format!(
                                    "base={base} thinking={thinking:?} round={round} \
                                     prior_tools={prior_tools} goal={goal_or_plan} \
                                     disabled={disabled} prompt={prompt:?}"
                                );
                                if matches!(thinking, ThinkingLevel::Off | ThinkingLevel::Low)
                                    || disabled
                                {
                                    assert!(cap.is_none(), "must stay uncapped: {context}");
                                    continue;
                                }
                                let trimmed = prompt.trim();
                                let looks_complex = trimmed.len() >= 160
                                    || trimmed.contains("```")
                                    || trimmed.contains('\n')
                                    || trimmed.contains('/')
                                    || trimmed.contains(".rs");
                                let is_simple_round0 = round == 0 && !prior_tools && !looks_complex;
                                let expected = match thinking {
                                    ThinkingLevel::Off | ThinkingLevel::Low => None,
                                    ThinkingLevel::Medium => {
                                        if is_simple_round0 {
                                            Some(effective_base.min(2048))
                                        } else if round >= 2 {
                                            Some(effective_base.min(4096))
                                        } else {
                                            None
                                        }
                                    }
                                    ThinkingLevel::High => {
                                        if is_simple_round0 {
                                            Some(effective_base.min(3072))
                                        } else if round >= 2 {
                                            Some(effective_base.min(6144))
                                        } else {
                                            None
                                        }
                                    }
                                    ThinkingLevel::Max => {
                                        if is_simple_round0 {
                                            Some(effective_base.min(3072))
                                        } else if round >= 2 {
                                            Some(effective_base.min(if goal_or_plan {
                                                8192
                                            } else {
                                                6144
                                            }))
                                        } else {
                                            None
                                        }
                                    }
                                };
                                assert_eq!(cap, expected, "budget cap mismatch: {context}");
                                if let Some(v) = cap {
                                    assert!(
                                        v > 0 && v <= effective_base,
                                        "cap {v} out of range (0..={effective_base}): {context}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn empty_retry_pass(tracker: &mut EmptyRetryTracker) -> bool {
    tracker
        .next_directive(crate::history::EmptyRetryContext {
            has_more_rounds: true,
            had_reasoning: false,
            after_tool_result: false,
            active_model: "qwen4-35b-a3b",
            base_thinking: ThinkingLevel::High,
            base_temp: None,
            is_tir: true,
        })
        .is_some()
}

#[test]
fn empty_retry_budget_caps_consecutive_and_total_then_recovers() {
    let mut tracker = EmptyRetryTracker::default();

    // Two consecutive attempts are allowed, the third is refused without a reset.
    assert!(empty_retry_pass(&mut tracker));
    assert!(empty_retry_pass(&mut tracker));
    assert_eq!(tracker.consecutive, MAX_CONSECUTIVE_EMPTY_RETRIES);
    assert!(!empty_retry_pass(&mut tracker));
    assert_eq!(tracker.total, MAX_CONSECUTIVE_EMPTY_RETRIES);

    // Recovering progress resets the consecutive window but the per-turn total still caps.
    while tracker.total < MAX_TOTAL_EMPTY_RETRIES_PER_TURN {
        tracker.reset_consecutive();
        assert!(
            empty_retry_pass(&mut tracker),
            "retry budget should still allow a pass"
        );
        assert!(
            empty_retry_pass(&mut tracker),
            "second pass in the renewed window"
        );
    }
    tracker.reset_consecutive();
    assert_eq!(tracker.total, MAX_TOTAL_EMPTY_RETRIES_PER_TURN);
    assert!(
        !empty_retry_pass(&mut tracker),
        "per-turn total must hard-stop retries"
    );

    // A turn with no remaining rounds never consumes budget.
    let mut exhausted = EmptyRetryTracker::default();
    assert!(exhausted
        .next_directive(crate::history::EmptyRetryContext {
            has_more_rounds: false,
            had_reasoning: true,
            after_tool_result: true,
            active_model: "qwen4-35b-a3b",
            base_thinking: ThinkingLevel::High,
            base_temp: None,
            is_tir: true,
        })
        .is_none());
    assert_eq!(exhausted.total, 0);
    assert_eq!(exhausted.consecutive, 0);
}

#[test]
fn empty_retry_escalates_monotonically_and_non_tir_fallback_keeps_tir() {
    for &base_temp in &[None, Some(0.0), Some(0.7), Some(0.95)] {
        for had_reasoning in [false, true] {
            for after_tool in [false, true] {
                let tir_pass1 = build_empty_retry_directive(
                    1,
                    had_reasoning,
                    after_tool,
                    ThinkingLevel::High,
                    base_temp,
                    true,
                    true,
                );
                let outer_pass1 = build_empty_retry_directive(
                    1,
                    had_reasoning,
                    after_tool,
                    ThinkingLevel::High,
                    base_temp,
                    true,
                    false,
                );
                assert!(!tir_pass1.disable_tir);
                assert!(!outer_pass1.disable_tir);
                assert_eq!(
                    tir_pass1.strip_prior_reasoning,
                    had_reasoning && !after_tool
                );
                if had_reasoning {
                    assert_ne!(
                        tir_pass1.nudge, outer_pass1.nudge,
                        "reasoning-only retries must use profile-specific nudges"
                    );
                } else {
                    assert_eq!(
                        tir_pass1.nudge, outer_pass1.nudge,
                        "plain empty replies share one direct-proceed nudge"
                    );
                }
                if had_reasoning {
                    assert_eq!(tir_pass1.thinking_override, Some(ThinkingLevel::Low));
                } else {
                    assert_eq!(tir_pass1.thinking_override, None);
                }

                // Pass 2 strips prior reasoning; only TIR falls back to outer tools.
                let tir_pass2 = build_empty_retry_directive(
                    2,
                    had_reasoning,
                    after_tool,
                    ThinkingLevel::High,
                    base_temp,
                    true,
                    true,
                );
                let outer_pass2 = build_empty_retry_directive(
                    2,
                    had_reasoning,
                    after_tool,
                    ThinkingLevel::High,
                    base_temp,
                    true,
                    false,
                );
                assert!(tir_pass2.strip_prior_reasoning);
                assert!(outer_pass2.strip_prior_reasoning);
                assert!(
                    tir_pass2.disable_tir,
                    "TIR fallback switches to outer tools"
                );
                assert!(
                    !outer_pass2.disable_tir,
                    "non-TIR models must never get TIR disabled"
                );
                assert_eq!(tir_pass2.nudge, outer_pass2.nudge);
                assert_ne!(
                    tir_pass1.temperature_override, tir_pass2.temperature_override,
                    "temperature must change between passes"
                );
            }
        }
    }
}

#[test]
fn non_tir_fallback_keeps_tool_surface_and_prompt_free_of_tir() {
    let base = ModestyRuntime::builtin_tool_specs();

    // TIR profiles pass through untouched: schema dedup belongs to Barbatos, not Modesty.
    let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
    assert!(tir.is_tir);
    let passthrough = adapt_tools_for_profile(&base, &tir, true);
    assert_eq!(passthrough, base, "harness must not rewrite TIR tool specs");

    // Non-TIR profiles get the outer `list_dir` helper and rewritten descriptions.
    let non_tir =
        ModelProfile::from_model_and_tir_mode("nous/google/gemini-4-neon", "kernel_merge");
    assert!(!non_tir.is_tir);
    let adapted = adapt_tools_for_profile(&base, &non_tir, true);
    let names = tool_names(&adapted);
    assert!(names.contains(&"list_dir".to_string()));
    let unique: HashSet<&String> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "tool names must not duplicate");
    let read_file_desc = adapted
        .iter()
        .find(|t| t.pointer("/function/name").and_then(|v| v.as_str()) == Some("read_file"))
        .and_then(|t| t.pointer("/function/description"))
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(!read_file_desc.contains("TIR"));
    assert!(!read_file_desc.contains("in-GPU"));

    let tir_lead = minimal_frontier_system_lead(&tir);
    assert!(tir_lead.contains("fs_inspect"));
    let non_tir_lead = minimal_frontier_system_lead(&non_tir);
    assert!(!non_tir_lead.contains("fs_inspect"));
    assert!(non_tir_lead.contains("terminal"));
}

#[tokio::test]
async fn tir_turn_catalog_advertises_sys_probe_plus_base_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..ModestyConfig::default()
    };
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();

    let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
    let non_tir =
        ModelProfile::from_model_and_tir_mode("nous/google/gemini-4-neon", "kernel_merge");

    let tir_base = rt
        .turn_tool_specs_for_session(None, false, false, false)
        .await;
    let tir_spec = rt
        .turn_tool_specs_for_session_and_profile(None, None, &tir)
        .await;

    let expected_sys_probe = ModestyRuntime::builtin_tool_specs_ref()
        .iter()
        .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("sys_probe"))
        .expect("builtin sys_probe spec");
    let actual_sys_probe = tir_spec
        .iter()
        .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("sys_probe"))
        .expect("TIR turn catalog must advertise sys_probe");
    assert_eq!(
        serde_json::to_vec(actual_sys_probe).unwrap(),
        serde_json::to_vec(expected_sys_probe).unwrap(),
        "TIR sys_probe schema must match builtin_tool_specs_ref byte-for-byte"
    );

    for base_spec in tir_base.iter() {
        let base_name = base_spec
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let matching = tir_spec
            .iter()
            .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some(base_name))
            .unwrap_or_else(|| panic!("TIR turn catalog missing base tool {base_name}"));
        assert_eq!(
            serde_json::to_vec(matching).unwrap(),
            serde_json::to_vec(base_spec).unwrap(),
            "TIR base schema for {base_name} must match byte-for-byte"
        );
    }
    assert_eq!(tir_spec.len(), tir_base.len() + 1);

    let non_tir_spec = rt
        .turn_tool_specs_for_session_and_profile(None, None, &non_tir)
        .await;
    assert!(
        !tool_names(&non_tir_spec).contains(&"sys_probe".to_string()),
        "non-TIR catalog must stay unchanged without sys_probe"
    );
}

#[test]
fn non_tir_fallback_omits_tir_routing_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: data_dir.to_string_lossy().to_string(),
        ..ModestyConfig::default()
    };
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
    let redactor = modesty_secrets::SecretRedactor::default_patterns();
    let sid = "sess-tir-contract-tail";

    // Quiet sessions stay quiet for both profile kinds (no synthetic prefix churn).
    assert!(rt
        .build_dynamic_tail_context_for_profile(sid, None, true)
        .is_none());
    assert!(rt
        .build_dynamic_tail_context_for_profile(sid, None, false)
        .is_none());

    // One recorded bypass burst yields a single note for TIR profiles only.
    rt.rsi
        .record_turn(
            &modesty_rsi::TurnTrace {
                id: "turn-contract-1".into(),
                ts: "2026-12-12T00:00:00Z".into(),
                session_id: sid.into(),
                model: "qwen4-35b-a3b".into(),
                prompt_preview: "Inspect files".into(),
                response_preview: "Done".into(),
                prompt_tokens: 1_000,
                completion_tokens: 100,
                cached_prompt_tokens: 500,
                reasoning_tokens: 50,
                decode_tok_s: 150.0,
                tir_hops: Vec::new(),
                kv_rollbacks: 0,
                kv_tokens_reclaimed: 0,
                kv_folds: 0,
                kv_tokens_saved: 0,
                outer_kv_tokens_saved: 0,
                client_tool_calls: 10,
                tir_bypass_candidates: Some(10),
                verified_diff_applied: false,
                user_feedback: None,
                anomaly_tags: Vec::new(),
                ..Default::default()
            },
            &redactor,
        )
        .unwrap();

    let tir_tail = rt
        .build_dynamic_tail_context_for_profile(sid, None, true)
        .expect("TIR profile should get a routing note");
    assert!(tir_tail.contains("TIR Routing Note"));
    assert!(!tir_tail.contains("TIR Routing Directive (MANDATORY)"));
    assert!(
        rt.build_dynamic_tail_context_for_profile(sid, None, false)
            .is_none(),
        "non-TIR profiles must never get a TIR routing tail"
    );
}
