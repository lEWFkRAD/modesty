use crate::history::{decode_partial_json_string, detect_stream_repetition_loop, ToolLoopGuard};
use crate::llm::sse::{accumulate_tool_call_delta, SseFunctionDelta, SseToolCallDelta};
use crate::runtime::tool_dispatch::batch_has_conflicting_mutations;
use crate::*;
use modesty_effects::EffectRequest;
use modesty_plugins::PluginRegistry;
use rusqlite::params;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;

#[test]
fn loop_guard_breaks_identical_calls_and_ends_a_turn_that_only_repeats() {
    let mut g = ToolLoopGuard::default();
    let a1 = json!({"tab_id": "default", "depth": 1});
    let a2 = json!({"depth": 1, "tab_id": "default"}); // different key order, same canonical args
                                                       // Use a non-exempt browser action; snapshot is repeatable read-only and uses the
                                                       // higher 8/16 bound instead of the strict duplicate block.
    assert!(g
        .check_before_exec("mcp__browser__browser_click", &a1)
        .is_none());
    // 2nd CONSECUTIVE identical call (same canonical args, key order differs)
    // is a duplicate and is blocked on first repeat.
    let block1 = g.check_before_exec("mcp__browser__browser_click", &a2);
    assert!(block1.is_some());
    assert!(g
        .filter_tools(&[json!({"function": {"name": "mcp__browser__browser_click"}})])
        .is_none());
    let block2 = g.check_before_exec("mcp__browser__browser_click", &a1);
    assert!(block2.is_some());
    // Only the repeated call is blocked: the tool itself stays available.
    assert!(g.suppressed_tools.is_empty());
    // Additional trips force wrap-up
    assert!(g
        .check_before_exec("mcp__browser__browser_click", &a1)
        .is_some());
    assert!(g
        .check_before_exec("mcp__browser__browser_click", &a1)
        .is_some());
    assert!(g.should_force_wrap_up());
}

#[test]
fn loop_guard_breaks_consecutive_identical_errors_with_varying_args() {
    let mut g = ToolLoopGuard::default();
    let err = "RPC error from 'browser': No active browser tab";
    assert!(g
        .record_after_exec("mcp__browser__browser_snapshot", false, err)
        .is_none());
    assert!(g
        .record_after_exec("mcp__browser__browser_snapshot", false, err)
        .is_none());
    let warn = g.record_after_exec("mcp__browser__browser_snapshot", false, err);
    assert!(warn.is_some());
    assert!(g
        .suppressed_tools
        .contains("mcp__browser__browser_snapshot"));
}

#[test]
fn loop_guard_blocks_first_consecutive_identical_repeat_but_not_different_args() {
    // Regression for the duplicate-greeting loop (2026-12-17): the model called
    // loop_track {action:"list"} again immediately after receiving its result.
    let mut g = ToolLoopGuard::default();
    let list = json!({"action": "list"});
    assert!(g.check_before_exec("loop_track", &list).is_none());
    // Identical consecutive repeat: blocked, and the message says it already ran.
    let blocked = g.check_before_exec("loop_track", &list);
    assert!(blocked
        .as_deref()
        .is_some_and(|m| m.contains("already made earlier in this turn")));
    assert!(g.is_duplicate_call("loop_track", &list));

    // Control: same tool with DIFFERENT arguments is never blocked as a duplicate.
    let mut g2 = ToolLoopGuard::default();
    assert!(g2.check_before_exec("loop_track", &list).is_none());
    let add = json!({"action": "add", "title": "follow up"});
    assert!(g2.check_before_exec("loop_track", &add).is_none());
    assert!(!g2.is_duplicate_call("loop_track", &json!({"action": "resolve", "id": "x"})));
    // A non-consecutive repeat of the first call (other work ran in between)
    // is still allowed once; only the consecutive/total limits apply.
    assert!(g2.check_before_exec("loop_track", &list).is_none());
}

#[test]
fn loop_guard_duplicate_output_detection_normalizes_case_and_whitespace() {
    let mut g = ToolLoopGuard::default();
    let greeting = "Hi there! Great to see you — how can I help you today?";
    assert!(!g.note_assistant_output(greeting));
    // Same text with different case and whitespace is a duplicate.
    assert!(g.note_assistant_output("  hi   there! great to see you —\nHOW CAN I HELP YOU TODAY? "));
    assert!(g.has_seen_assistant_output(greeting));
    // Different text and short fragments are not duplicates.
    assert!(!g.note_assistant_output("Sure, let me look into that for you right away."));
    assert!(!g.note_assistant_output("OK"));
    assert!(!g.note_assistant_output("OK"));
}

#[test]
fn loop_guard_tells_a_repeated_step_from_a_repeated_answer() {
    let step = "Checking how the menu handles clicks right now.";
    let ls = vec![("terminal".to_string(), json!({"command": "ls"}))];
    let run = |g: &mut ToolLoopGuard| g.check_before_exec("terminal", &json!({"command": "ls"}));

    // Same words with the call that just ran, or with no call at all: a stall.
    let mut g = ToolLoopGuard::default();
    assert!(!g.repeats_a_step(step, &ls));
    assert!(run(&mut g).is_none());
    assert!(g.repeats_a_step(step, &ls));
    assert!(g.repeats_a_step(step, &[]));

    // Same words with a new call is progress.
    let pwd = vec![("terminal".to_string(), json!({"command": "pwd"}))];
    assert!(!g.repeats_a_step(step, &pwd));

    // A plain reply given again after a harness check is a finished answer.
    let mut g = ToolLoopGuard::default();
    let answer = "Fixed the click handler and the tests pass.";
    assert!(!g.repeats_a_step(answer, &[]));
    assert!(!g.repeats_a_step(answer, &[]));

    // Running the same check again after an edit is progress.
    let mut g = ToolLoopGuard::default();
    assert!(!g.repeats_a_step(step, &ls));
    assert!(run(&mut g).is_none());
    g.record_after_exec("edit_file", true, "edited");
    assert!(!g.repeats_a_step(step, &ls));

    // Polling is meant to repeat.
    let mut g = ToolLoopGuard::default();
    let wait = json!({"action": "wait", "ids": ["sub-123"]});
    let poll = vec![("subagent".to_string(), wait.clone())];
    assert!(!g.repeats_a_step(step, &poll));
    assert!(g.check_before_exec("subagent", &wait).is_none());
    assert!(!g.repeats_a_step(step, &poll));
}

#[test]
fn loop_guard_repeat_nudges_are_bounded_and_reset_on_progress() {
    let step = "Checking how the menu handles clicks right now.";
    let ls = vec![("terminal".to_string(), json!({"command": "ls"}))];
    let mut g = ToolLoopGuard::default();
    assert!(!g.repeats_a_step(step, &ls));
    for _ in 0..3 {
        for _ in 0..2 {
            assert!(g.repeats_a_step(step, &[]));
            assert!(g.next_repeat_nudge(false).is_some());
        }
        assert!(g.repeats_a_step(step, &[]));
        assert!(g.next_repeat_nudge(false).is_none());
        assert!(!g.repeats_a_step("Found it, now reading the handler.", &[]));
        assert!(!g.repeats_a_step("OK", &ls));
    }
    // The per-turn total is spent, even after progress.
    assert!(g.repeats_a_step(step, &[]));
    assert!(g.next_repeat_nudge(false).is_none());
}

#[test]
fn loop_guard_allows_normal_polling_tools_past_3_calls() {
    let mut g = ToolLoopGuard::default();
    let args = json!({"action": "wait", "ids": ["sub-123"]});
    for _ in 0..8 {
        assert!(g.check_before_exec("subagent", &args).is_none());
    }
}

#[tokio::test]
async fn sentinel_upsert_updates_open_case_in_place_past_cooldown() {
    let store = SessionStore::in_memory().unwrap();
    let (c1, created1) = store
        .upsert_sentinel_case(NewSentinelCase {
            issue_hash: Some("deadbeef12345678".into()),
            source: "fleet".into(),
            title: "Failed unit: qwen4-35b.service".into(),
            summary: "first failure".into(),
            proof: "failed".into(),
            repo_path: None,
            diff: None,
            severity: Some("error".into()),
        })
        .await
        .unwrap();
    assert!(created1);
    // Backdate updated_at by 1 hour (> 900s cooldown)
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE sentinel_cases SET updated_at = '2020-01-01T00:00:00+00:00' WHERE id = ?1",
            params![&c1.id],
        )
        .unwrap();
    }
    let (c2, created2) = store
        .upsert_sentinel_case(NewSentinelCase {
            issue_hash: Some("deadbeef12345678".into()),
            source: "fleet".into(),
            title: "Failed unit: qwen4-35b.service".into(),
            summary: "second failure".into(),
            proof: "still failed".into(),
            repo_path: None,
            diff: None,
            severity: Some("error".into()),
        })
        .await
        .unwrap();
    assert!(
        !created2,
        "open case should update in place, not insert duplicate"
    );
    assert_eq!(c1.id, c2.id);
    assert_eq!(c2.summary, "second failure");
    let open = store.list_sentinel_cases(Some("open")).await.unwrap();
    assert_eq!(open.len(), 1);
}

#[test]
fn outer_kv_fold_stats_counts_folds_and_saved_tokens() {
    let big_out = "line of output\n".repeat(600); // > 6144 bytes
    let mut history = vec![
        ChatMessage {
            role: "user".into(),
            content: "turn 1".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "tool".into(),
            content: big_out,
            reasoning_content: None,
            tool_call_id: Some("1".into()),
            name: Some("terminal".into()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "user".into(),
            content: "turn 2".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "user".into(),
            content: "turn 3".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "user".into(),
            content: "turn 4".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
    ];
    let (folds, saved_toks) = fold_completed_turns_history_with_stats(&mut history, &[]);
    assert_eq!(folds, 1);
    assert!(
        saved_toks > 1000,
        "expected >1000 estimated tokens saved, got {saved_toks}"
    );
}

#[test]
fn audit_regression_guards_fleet_verify_utf8_partial_json_and_loop_reset() {
    // 1. decode_partial_json_string must not panic on backslash + multi-byte UTF-8
    let (decoded, _idx, _closed) = decode_partial_json_string(r#"hello \é —⚡ world""#, 0);
    assert!(decoded.contains("hello"));
    assert!(decoded.contains("world"));

    // 2. fleet scope blocks home-directory reads and non-fleet plugins
    let scopes = ScopesFile::builtin_defaults();
    let fleet = scopes.get("fleet").unwrap();
    if let Some(home) = dirs::home_dir() {
        assert!(
            enforce_scope_path_for_def(Some(fleet), &home.join("secret.txt")).is_err(),
            "fleet scope must block home directory reads"
        );
    }
    assert!(enforce_scope_plugin_for_def(Some(fleet), "fleet").is_ok());
    assert!(enforce_scope_plugin_for_def(Some(fleet), "browser").is_err());

    // 3. is_verification_command rejects quoted spoofing, || fallback, and --help
    assert!(!is_verification_command(r#"echo "x; cargo test""#));
    assert!(!is_verification_command("true || cargo test"));
    assert!(!is_verification_command("cargo test --help"));
    assert!(!is_verification_command("pytest --version"));
    assert!(is_verification_command("cargo test --offline"));
    assert!(is_verification_command("cd repo && pytest -q"));

    // 4. ToolLoopGuard resets repeat count after successful edit_file
    let mut lg = ToolLoopGuard::default();
    let args = json!({"command": "cargo test"});
    for _ in 0..3 {
        assert!(lg.check_before_exec("terminal", &args).is_none());
        lg.record_after_exec("edit_file", true, "ok");
    }
    assert!(lg.check_before_exec("terminal", &args).is_none());

    // 5. batch_has_conflicting_mutations serializes same-file edits & edit+terminal
    // while preserving parallelism for read-only batches and disjoint-file edits.
    let mk = |name: &str, args: Value| {
        (
            ToolCall {
                id: "c1".into(),
                name: name.into(),
                arguments: args.to_string(),
                extra_content: None,
            },
            name.to_string(),
            None,
        )
    };
    assert!(batch_has_conflicting_mutations(&[
        mk(
            "edit_file",
            json!({"path": "/tmp/foo.py", "old_str": "a", "new_str": "b"})
        ),
        mk(
            "edit_file",
            json!({"path": "/tmp/foo.py", "old_str": "c", "new_str": "d"})
        ),
    ]));
    assert!(!batch_has_conflicting_mutations(&[
        mk(
            "edit_file",
            json!({"path": "/tmp/foo.py", "old_str": "a", "new_str": "b"})
        ),
        mk(
            "edit_file",
            json!({"path": "/tmp/bar.py", "old_str": "c", "new_str": "d"})
        ),
    ]));
    assert!(batch_has_conflicting_mutations(&[
        mk(
            "edit_file",
            json!({"path": "/tmp/foo.py", "old_str": "a", "new_str": "b"})
        ),
        mk("terminal", json!({"command": "pytest -q"})),
    ]));
    assert!(!batch_has_conflicting_mutations(&[
        mk("read_file", json!({"path": "/tmp/foo.py"})),
        mk("read_file", json!({"path": "/tmp/bar.py"})),
        mk("search_files", json!({"pattern": "foo"})),
    ]));
}

#[test]
fn loop_guard_catches_multi_step_tool_cycles_and_malformed_calls() {
    let mut g = ToolLoopGuard::default();
    let a = json!({"command": "dumpsys A"});
    let b = json!({"command": "dumpsys B"});
    let c = json!({"command": "dumpsys C"});
    // Cycle 1: A -> B -> C passes
    assert!(g.check_before_exec("terminal", &a).is_none());
    assert!(g.check_before_exec("terminal", &b).is_none());
    assert!(g.check_before_exec("terminal", &c).is_none());
    // Cycle 2: A -> B passes, completing C trips 3-step cycle detector immediately
    assert!(g.check_before_exec("terminal", &a).is_none());
    assert!(g.check_before_exec("terminal", &b).is_none());
    let blocked = g.check_before_exec("terminal", &c);
    assert!(blocked
        .as_deref()
        .is_some_and(|m| m.contains("3-step tool call cycle")));

    // Malformed calls suppress the tool after repeats but do not escalate wrap-up
    // (a truncated JSON payload is a formatting failure, not a stuck-tool loop).
    let mut g2 = ToolLoopGuard::default();
    for _ in 0..4 {
        g2.record_malformed_call("edit_file");
    }
    assert!(g2.suppressed_tools.contains("edit_file"));
    assert!(!g2.should_force_wrap_up());
}

#[test]
fn stream_repetition_detector_catches_and_trims_repeated_sentence() {
    let sentence = "The APK is installed and the launcher restarted. The logs show it's still probing but hasn't locked yet. Let me check if music is actually playing and what session it's using:\n\n";
    let looped = sentence.repeat(5);
    let trim_to = detect_stream_repetition_loop(&looped)
        .expect("must detect 4+ consecutive repetitions of a sentence");
    assert!(trim_to < looped.len());
    assert_eq!(&looped[..trim_to], sentence.repeat(2));
    // Normal non-looping text must not false-trigger
    let normal = "Step 1: inspect the build.\nStep 2: run cargo test.\nStep 3: verify all endpoints return 200 OK.\nStep 4: report the summary cleanly.\n";
    assert!(detect_stream_repetition_loop(normal).is_none());
}

#[tokio::test]
async fn annotate_plugin_tool_read_only_uses_manifest_and_fails_closed() {
    let mut reg = PluginRegistry::new();
    reg.register_manifest(modesty_plugins::PluginManifest {
        name: "stripe".into(),
        transport: modesty_plugins::PluginTransport::Stdio,
        command: "true".into(),
        args: vec![],
        url: None,
        headers: std::collections::BTreeMap::new(),
        env: std::collections::BTreeMap::new(),
        secret_scopes: vec![],
        description: "stripe".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec!["stripe_get_balance".into()],
        connector_id: Some("stripe".into()),
        oauth: None,
        allow_ssh_agent: false,
    });
    let mutex = tokio::sync::Mutex::new(reg);

    let mut read_eff = EffectRequest::PluginTool {
        plugin: "stripe".into(),
        tool: "stripe_get_balance".into(),
        args: json!({}),
        read_only: false,
    };
    annotate_plugin_tool_read_only(&mutex, &mut read_eff).await;
    assert!(matches!(
        read_eff,
        EffectRequest::PluginTool {
            read_only: true,
            ..
        }
    ));

    let mut write_eff = EffectRequest::PluginTool {
        plugin: "stripe".into(),
        tool: "stripe_create_refund".into(),
        args: json!({}),
        read_only: true, // must be overwritten to false from trusted metadata
    };
    annotate_plugin_tool_read_only(&mutex, &mut write_eff).await;
    assert!(matches!(
        write_eff,
        EffectRequest::PluginTool {
            read_only: false,
            ..
        }
    ));
}

#[test]
fn tir_event_parser_batch_headers_attributes_and_malformed_safety() {
    let mut p = TirEventParser::new();
    let stream = concat!(
        "[tir:batch:b7 count=3 parallel=2 serialized=1 wall=2.5ms]\n",
        "[tir:fs_inspect batch=b7 idx=0 call=b7-0 mode=parallel] ls src => 3 files (0.9ms)\n",
        "[python_calc batch=b7 idx=1 call=b7-1 mode=parallel] 2+2 => 4 (1.1ms)\n",
        "[tir:sandbox_patch batch=b7 idx=2 call=b7-2 mode=serialized] patch a.rs => ok (0.6ms)\n",
        // Malformed header & tag must be ignored cleanly, never crash:
        "[tir:batch:]\n",
        "[tir:read_file badattr] a => b (1.0ms)\n",
        "[tir:read_file batch=b7 mode=bogus] a => b (1.0ms)\n",
        // Legacy single hop remains 100% backwards-compatible:
        "[tir:fs_inspect] read legacy.rs => ok (0.5ms)\n",
    );
    let mut evs = p.feed_reasoning(stream);
    evs.extend(p.flush());
    assert_eq!(evs.len(), 4);

    match &evs[0] {
        StreamEvent::TirHop {
            tool,
            batch_id,
            batch_index,
            call_id,
            execution_mode,
            batch_wall_ms,
            ok,
            ..
        } => {
            assert_eq!(tool, "fs_inspect");
            assert_eq!(batch_id.as_deref(), Some("b7"));
            assert_eq!(*batch_index, Some(0));
            assert_eq!(call_id.as_deref(), Some("b7-0"));
            assert_eq!(execution_mode.as_deref(), Some("parallel"));
            assert_eq!(*batch_wall_ms, Some(2.5));
            assert!(*ok);
        }
        other => panic!("expected TirHop, got {other:?}"),
    }
    match &evs[1] {
        StreamEvent::TirHop {
            tool,
            batch_id,
            call_id,
            execution_mode,
            ..
        } => {
            assert_eq!(tool, "python_calc");
            assert_eq!(batch_id.as_deref(), Some("b7"));
            assert_eq!(call_id.as_deref(), Some("b7-1"));
            assert_eq!(execution_mode.as_deref(), Some("parallel"));
        }
        other => panic!("expected TirHop, got {other:?}"),
    }
    match &evs[2] {
        StreamEvent::TirHop {
            tool,
            execution_mode,
            ..
        } => {
            assert_eq!(tool, "sandbox_patch");
            assert_eq!(execution_mode.as_deref(), Some("serialized"));
        }
        other => panic!("expected TirHop, got {other:?}"),
    }
    match &evs[3] {
        StreamEvent::TirHop {
            tool,
            batch_id,
            call_id,
            execution_mode,
            batch_wall_ms,
            ..
        } => {
            assert_eq!(tool, "fs_inspect");
            assert!(batch_id.is_none());
            assert!(call_id.is_none());
            assert!(execution_mode.is_none());
            assert!(batch_wall_ms.is_none());
        }
        other => panic!("expected legacy TirHop, got {other:?}"),
    }
}

#[test]
fn accumulate_tool_call_delta_interleaved_and_preserves_thought_signature() {
    let mut acc: BTreeMap<usize, ToolCall> = BTreeMap::new();
    let deltas: Vec<SseToolCallDelta<'static>> = vec![
        SseToolCallDelta {
            index: Some(0),
            id: Some(Cow::Borrowed("call_0")),
            function: Some(SseFunctionDelta {
                name: Some(Cow::Borrowed("read_file")),
                arguments: Some(Value::String("{\"path\":".into())),
            }),
            extra_content: Some(json!({"google": {"thought_signature": "sig-0"}})),
            thought_signature: None,
        },
        SseToolCallDelta {
            index: Some(1),
            id: Some(Cow::Borrowed("call_1")),
            function: Some(SseFunctionDelta {
                name: Some(Cow::Borrowed("read_file")),
                arguments: Some(Value::String("{\"path\":".into())),
            }),
            extra_content: None,
            thought_signature: None,
        },
        // Follow-up empty extra_content on index 0 must NOT wipe sig-0.
        SseToolCallDelta {
            index: Some(0),
            id: None,
            function: Some(SseFunctionDelta {
                name: None,
                arguments: Some(Value::String("\"a.rs\"}".into())),
            }),
            extra_content: Some(json!({})),
            thought_signature: None,
        },
        SseToolCallDelta {
            index: Some(1),
            id: None,
            function: Some(SseFunctionDelta {
                name: None,
                arguments: Some(Value::String("\"b.rs\"}".into())),
            }),
            extra_content: None,
            thought_signature: None,
        },
    ];

    for (i, d) in deltas.into_iter().enumerate() {
        accumulate_tool_call_delta(&mut acc, i, d);
    }
    assert_eq!(acc.len(), 2);
    assert_eq!(acc[&0].id, "call_0");
    assert_eq!(acc[&0].arguments, "{\"path\":\"a.rs\"}");
    assert_eq!(
        acc[&0]
            .extra_content
            .as_ref()
            .and_then(|v| v.pointer("/google/thought_signature"))
            .and_then(|v| v.as_str()),
        Some("sig-0")
    );
    assert_eq!(acc[&1].id, "call_1");
    assert_eq!(acc[&1].arguments, "{\"path\":\"b.rs\"}");
    assert!(acc[&1].extra_content.is_none());
}

#[test]
fn sanitize_tool_call_history_canonicalizes_out_of_order_tool_results() {
    let mut hist = vec![
        ChatMessage {
            role: "assistant".into(),
            content: String::new(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: Some(json!([
                {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{}"}},
                {"id": "c2", "type": "function", "function": {"name": "write_file", "arguments": "{}"}},
                {"id": "c3", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}
            ])),
            images: None,
            tir_hops: None,
        },
        // Stored out of call order (e.g., c3 finished before c2 was approved)
        ChatMessage {
            role: "tool".into(),
            content: "res-1".into(),
            reasoning_content: None,
            tool_call_id: Some("c1".into()),
            name: Some("read_file".into()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "tool".into(),
            content: "res-3".into(),
            reasoning_content: None,
            tool_call_id: Some("c3".into()),
            name: Some("read_file".into()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "tool".into(),
            content: "res-2".into(),
            reasoning_content: None,
            tool_call_id: Some("c2".into()),
            name: Some("write_file".into()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
    ];

    let repairs = sanitize_tool_call_history(&mut hist);
    assert_eq!(repairs, 1);
    let ids: Vec<&str> = hist[1..]
        .iter()
        .map(|m| m.tool_call_id.as_deref().unwrap())
        .collect();
    assert_eq!(ids, vec!["c1", "c2", "c3"]);
    assert_eq!(hist[2].content, "res-2");
    assert_eq!(hist[3].content, "res-3");
}

/// Run one terminal command through the guard the way the turn loop does.
fn guard_run(g: &mut ToolLoopGuard, command: &str, output: &str) -> Option<String> {
    let args = json!({ "command": command });
    let blocked = g.check_before_exec("terminal", &args);
    if blocked.is_none() {
        g.note_result("terminal", &args, true, output);
        g.record_after_exec("terminal", true, output);
    }
    blocked
}

#[test]
fn loop_guard_lets_a_check_run_again_after_a_change_made_in_the_terminal() {
    // Fix, check, fix, check: the changes go through the shell, not `edit_file`.
    let mut g = ToolLoopGuard::default();
    for i in 0..6 {
        let fix = format!("sed -i 's/{i}/x/' app.conf");
        assert!(guard_run(&mut g, &fix, "").is_none(), "fix {i}");
        assert!(
            guard_run(&mut g, "grep -c ready app.log", "0").is_none(),
            "check {i} follows a change, so it must run even if its result is the same"
        );
    }
    assert!(!g.should_force_wrap_up());
}

#[test]
fn loop_guard_goes_by_results_when_a_read_is_repeated() {
    // The result keeps changing: this is watching progress, not a loop.
    let mut g = ToolLoopGuard::default();
    for i in 0..5 {
        assert!(guard_run(&mut g, "cat progress.txt", &format!("{i} of 9")).is_none());
        assert!(guard_run(&mut g, &format!("ls part-{i}"), "ok").is_none());
    }

    // The result never changes and nothing was changed: the third run is a loop.
    let mut g = ToolLoopGuard::default();
    for i in 0..2 {
        assert!(guard_run(&mut g, "cat progress.txt", "stuck").is_none());
        assert!(guard_run(&mut g, &format!("ls part-{i}"), "ok").is_none());
    }
    let blocked = guard_run(&mut g, "cat progress.txt", "stuck").expect("third run is a loop");
    assert!(blocked.contains("same result"), "{blocked}");

    // A result that is new every time (a clock) still meets a ceiling.
    let mut g = ToolLoopGuard::default();
    let ran = (0..40)
        .filter(|i| {
            guard_run(&mut g, &format!("ls part-{i}"), "ok");
            guard_run(&mut g, "date", &format!("tick {i}")).is_none()
        })
        .count();
    assert_eq!(ran, 16);
}

#[test]
fn loop_guard_blocks_the_repeat_and_never_the_whole_tool() {
    let mut g = ToolLoopGuard::default();
    for command in ["uname -r", "whoami", "id -u"] {
        assert!(guard_run(&mut g, command, "same").is_none());
        assert!(guard_run(&mut g, command, "same").is_some());
    }
    assert!(
        guard_run(&mut g, "hostname", "onyx").is_none(),
        "a new command must run after unrelated repeats were blocked"
    );
}

#[test]
fn loop_guard_new_work_takes_back_earlier_strikes() {
    // Six repeats spread over a long productive turn are not a stuck turn.
    let mut g = ToolLoopGuard::default();
    for i in 0..6 {
        let step = format!("ls part-{i}");
        assert!(guard_run(&mut g, &step, "ok").is_none());
        assert!(guard_run(&mut g, &step, "ok").is_some());
        assert!(!g.should_force_wrap_up(), "ended the turn at repeat {i}");
    }
    // Nothing but repeats is.
    for _ in 0..4 {
        assert!(guard_run(&mut g, "ls part-5", "ok").is_some());
    }
    assert!(g.should_force_wrap_up());
}

#[test]
fn loop_guard_lets_a_waiting_command_poll() {
    let mut g = ToolLoopGuard::default();
    let poll = "sleep 30; tail -n 3 build.log";
    let ran = (0..20)
        .filter(|_| guard_run(&mut g, poll, "building").is_none())
        .count();
    assert_eq!(ran, 11, "waiting is allowed, but not for ever");
    assert!(g.should_force_wrap_up());

    // A plain read asked twice in a row is told how to wait.
    let mut g = ToolLoopGuard::default();
    assert!(guard_run(&mut g, "tail -n 3 build.log", "building").is_none());
    let blocked = guard_run(&mut g, "tail -n 3 build.log", "building").unwrap();
    assert!(blocked.contains("sleep 20;"), "{blocked}");

    // A command that changes something is not a poll because it also sleeps.
    let mut g = ToolLoopGuard::default();
    assert!(guard_run(&mut g, "git push origin main; sleep 5", "ok").is_none());
    assert!(guard_run(&mut g, "git push origin main; sleep 5", "ok").is_some());
}

#[test]
fn loop_guard_keeps_repeated_actions_strict_whatever_they_return() {
    // Sending returns a new id every time. That is not a reason to send it again.
    let mut g = ToolLoopGuard::default();
    let send =
        json!({"action": "call", "plugin": "mail", "tool": "send", "arguments": {"to": "a"}});
    for i in 0..2 {
        assert!(g.check_call("mcp_plugin", &send, Some(false)).is_none());
        g.note_result("mcp_plugin", &send, true, &format!("sent id {i}"));
        assert!(guard_run(&mut g, &format!("ls part-{i}"), "ok").is_none());
    }
    let blocked = g
        .check_call("mcp_plugin", &send, Some(false))
        .expect("the third identical send must not run");
    assert!(blocked.contains("may change things"), "{blocked}");

    // A plugin tool marked read-only may be asked again, like a snapshot.
    let mut g = ToolLoopGuard::default();
    let status = json!({"action": "call", "plugin": "mac", "tool": "job_result", "arguments": {}});
    for i in 1..=7 {
        assert!(
            g.check_call("mcp_plugin", &status, Some(true)).is_none(),
            "read-only poll {i}"
        );
        g.note_result("mcp_plugin", &status, true, "running");
    }
    assert!(g.check_call("mcp_plugin", &status, Some(true)).is_some());
}

#[test]
fn loop_guard_does_not_switch_off_the_terminal_for_empty_failures() {
    // Three different searches that find nothing exit 1 with no output. They share no cause.
    let mut g = ToolLoopGuard::default();
    for _ in 0..4 {
        assert!(g
            .record_after_exec("terminal", false, "command failed (exit status: 1): ")
            .is_none());
    }
    // The same real error three times still does.
    for _ in 0..2 {
        assert!(g
            .record_after_exec(
                "terminal",
                false,
                "command failed (exit status: 1): disk full"
            )
            .is_none());
    }
    assert!(g
        .record_after_exec(
            "terminal",
            false,
            "command failed (exit status: 1): disk full"
        )
        .is_some());
    let blocked = g
        .check_before_exec("terminal", &json!({"command": "hostname"}))
        .expect("switched off after a repeated error");
    assert!(blocked.contains("switched off"), "{blocked}");
    assert!(!blocked.contains("identical arguments"), "{blocked}");
}
