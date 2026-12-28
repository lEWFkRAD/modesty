use super::*;
use serde_json::json;

fn mk_msg(role: &str, content: &str, tool_calls: Option<Value>) -> ChatMessage {
    ChatMessage {
        role: role.to_string(),
        content: content.to_string(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls,
        images: None,
        tir_hops: None,
    }
}

#[test]
fn compact_intra_turn_trims_oversized_tool_call_arguments_preserving_valid_json_and_tail() {
    let big_body = format!("HEADER_START_{}_FOOTER_END", "x".repeat(12_000));
    let recent_body = format!("RECENT_START_{}_RECENT_END", "y".repeat(6_000));

    let old_tc = json!([{
        "id": "call_old_write",
        "type": "function",
        "function": {
            "name": "write_file",
            "arguments": serde_json::to_string(&json!({
                "path": "/tmp/report.html",
                "content": big_body,
            })).unwrap()
        }
    }]);
    let recent_tc = json!([{
        "id": "call_recent_write",
        "type": "function",
        "function": {
            "name": "write_file",
            "arguments": serde_json::to_string(&json!({
                "path": "/tmp/recent.md",
                "content": recent_body,
            })).unwrap()
        }
    }]);

    let mut msgs = vec![
        mk_msg("system", "system prompt", None),
        mk_msg("user", "write the report", None),
        mk_msg("assistant", "", Some(old_tc)),
        mk_msg("tool", "wrote /tmp/report.html", None),
        mk_msg("assistant", "done", None),
        mk_msg("user", "now write recent", None),
        mk_msg("assistant", "", Some(recent_tc)),
        mk_msg("tool", "wrote /tmp/recent.md", None),
    ];

    let before_tokens = estimate_messages_tokens(&msgs);
    let saved = compact_intra_turn_messages(&mut msgs, 3);
    let after_tokens = estimate_messages_tokens(&msgs);

    assert!(
        saved > 10_000,
        "expected >10KB saved from old write_file args, got {saved}"
    );
    assert!(after_tokens < before_tokens);

    // Old write_file call keeps id, name, path, and valid JSON arguments, with compacted content.
    let compacted_args_raw = msgs[2]
        .tool_calls
        .as_ref()
        .unwrap()
        .pointer("/0/function/arguments")
        .and_then(|v| v.as_str())
        .unwrap();
    let parsed: Value = serde_json::from_str(compacted_args_raw)
        .expect("compacted tool_calls arguments must remain valid JSON");
    assert_eq!(parsed["path"], "/tmp/report.html");
    let c = parsed["content"].as_str().unwrap();
    assert!(c.starts_with("HEADER_START_"));
    assert!(c.ends_with("_FOOTER_END"));
    assert!(c.contains("compacted"));
    assert!(c.len() < 1_000);

    // Tail message (within keep_tail = 3) must remain verbatim.
    let recent_args_raw = msgs[6]
        .tool_calls
        .as_ref()
        .unwrap()
        .pointer("/0/function/arguments")
        .and_then(|v| v.as_str())
        .unwrap();
    let recent_parsed: Value = serde_json::from_str(recent_args_raw).unwrap();
    assert_eq!(
        recent_parsed["content"].as_str().unwrap().len(),
        recent_body.len()
    );
}

#[test]
fn compact_messages_on_overflow_emits_turn_map_and_retrieval_pointer() {
    let mut msgs = vec![mk_msg("system", "sys", None)];
    for i in 1..=6 {
        msgs.push(mk_msg(
            "user",
            &format!("Turn {i} topic: decision alpha_{i} {}", "z".repeat(400)),
            None,
        ));
        msgs.push(mk_msg(
            "assistant",
            &format!("Reply {i}: confirmed {}", "q".repeat(400)),
            None,
        ));
    }
    let saved = compact_messages_on_overflow(&mut msgs, 200, 0);
    assert!(saved > 0);
    assert_eq!(msgs.len(), 6); // system + overflow marker + last 4 verbatim
    let marker = &msgs[1].content;
    assert!(marker.contains("Dropped Turn Map:"));
    assert!(marker.contains("T1: Turn 1 topic: decision alpha_1"));
    assert!(marker.contains("search_session(query)"));
    assert!(marker.contains("read_session(start_turn, end_turn)"));
}

#[test]
fn compact_messages_on_overflow_drops_below_200k_and_never_orphans_tool_messages() {
    // Simulates a 64K-context local model hitting overflow with compact short messages
    // where in-place trimming saves 0 chars and the 4-message tail starts with role="tool".
    let mut msgs = vec![mk_msg("system", "sys", None)];
    for i in 1..=3 {
        msgs.push(mk_msg("user", &format!("turn {i}"), None));
        let tc = json!([{
            "id": format!("call_{i}"),
            "type": "function",
            "function": { "name": "read_file", "arguments": "{\"path\":\"a.rs\"}" }
        }]);
        msgs.push(mk_msg("assistant", "", Some(tc)));
        msgs.push(ChatMessage {
            role: "tool".to_string(),
            content: format!("ok {i}"),
            reasoning_content: None,
            tool_call_id: Some(format!("call_{i}")),
            name: Some("read_file".to_string()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        });
        msgs.push(mk_msg("assistant", &format!("done {i}"), None));
    }
    // Tail ends with: assistant(tc3), tool(call_3), assistant(done 3), user("next")
    // Actually add one more user so tail of 4 starts at tool(call_3).
    msgs.push(mk_msg("user", "next question", None));
    msgs.push(mk_msg("assistant", "thinking", None));
    let saved = compact_messages_on_overflow(&mut msgs, 200_000, 0);
    assert!(
        saved > 0,
        "must drop oldest messages even below 200K when trim saved 0"
    );
    // Ensure zero orphaned tool messages remain anywhere in compacted history.
    let mut active_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for m in &msgs {
        if m.role == "assistant" {
            active_ids.clear();
            if let Some(arr) = m.tool_calls.as_ref().and_then(|v| v.as_array()) {
                for tc in arr {
                    if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                        active_ids.insert(id.to_string());
                    }
                }
            }
        } else if m.role == "tool" {
            let tid = m.tool_call_id.as_deref().unwrap_or("");
            assert!(
                active_ids.contains(tid),
                "orphan tool message survived compaction: {tid}"
            );
        } else {
            active_ids.clear();
        }
    }
}

#[test]
fn loop_guard_reenables_suppressed_terminal_after_successful_edit() {
    let mut guard = ToolLoopGuard::default();
    for _ in 0..3 {
        let _ = guard.record_after_exec("terminal", false, "error[E0425]: cannot find value");
    }
    let tools = vec![
        json!({"type":"function","function":{"name":"terminal"}}),
        json!({"type":"function","function":{"name":"edit_file"}}),
    ];
    let filtered = guard
        .filter_tools(&tools)
        .expect("terminal should be suppressed");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["function"]["name"], "edit_file");

    // After a real file edit succeeds, terminal must be unlocked for re-testing.
    assert!(guard
        .record_after_exec("edit_file", true, "edited a.rs")
        .is_none());
    assert!(guard.filter_tools(&tools).is_none());
}

#[test]
fn repetition_loop_guard_ignores_markdown_dividers_and_catches_real_loops() {
    let md_table = format!(
        "Here is the summary:\n\n| Col A | Col B |\n|{}|{}|\n| ok | ok |\n",
        "-".repeat(80),
        "-".repeat(80)
    );
    assert!(
        detect_stream_repetition_loop(&md_table).is_none(),
        "markdown table divider must not trip stream loop guard"
    );
    let real_loop = format!("Intro text here. {}", "error ".repeat(30));
    assert!(
        detect_stream_repetition_loop(&real_loop).is_some(),
        "real word repetition loop must still trip guard"
    );
}

#[test]
fn loop_guard_allows_repeated_stateful_cua_clicks_up_to_safety_cap() {
    let mut guard = ToolLoopGuard::default();
    let deferred_click = json!({
        "action": "call",
        "plugin": "cua-pointer",
        "tool": "cua_pointer_act",
        "arguments": {"instruction": "Click the Rotate button", "pid": 1234}
    });
    for i in 1..=7 {
        assert!(
            guard
                .check_before_exec("mcp_plugin", &deferred_click)
                .is_none(),
            "stateful CUA click #{i} should not trip 3-call loop guard"
        );
    }
    assert!(
        guard
            .check_before_exec("mcp_plugin", &deferred_click)
            .is_some(),
        "8th identical consecutive CUA click must still trip safety cap"
    );

    // Read-only CUA tools use the strict duplicate limit: the first
    // consecutive identical repeat is already blocked.
    let mut guard_ro = ToolLoopGuard::default();
    let ro_call = json!({
        "action": "call",
        "plugin": "cua-pointer",
        "tool": "cua_pointer_status",
        "arguments": {}
    });
    assert!(guard_ro.check_before_exec("mcp_plugin", &ro_call).is_none());
    assert!(guard_ro.check_before_exec("mcp_plugin", &ro_call).is_some());
    assert!(guard_ro.check_before_exec("mcp_plugin", &ro_call).is_some());
}

#[test]
fn token_estimate_uses_32_chars_per_token_and_counts_tool_calls() {
    let text = mk_msg("user", &"x".repeat(320), None);
    assert_eq!(estimate_messages_tokens(&[text]), 100);

    let args = json!([{
        "id": "c1",
        "type": "function",
        "function": {"name": "write_file", "arguments": "y".repeat(320)}
    }]);
    let with_tc = mk_msg("assistant", "", Some(args));
    assert!(
        estimate_message_tokens(&with_tc) >= 100,
        "tool_calls bytes must be counted in the estimate"
    );
    let reserve = estimate_tool_schema_tokens(&[]);
    assert!(
        reserve >= (TIR_TOOL_SCHEMA_RESERVE_BYTES * 10 / 32),
        "tool schema reserve must include hidden TIR schemas: {reserve}"
    );
    let non_tir_empty = estimate_tool_schema_tokens_for_profile(&[], false);
    assert!(
        non_tir_empty < 10,
        "non-TIR profiles should not pay the 6 KB hidden TIR schema reserve: {non_tir_empty}"
    );
    let with_outer = estimate_tool_schema_tokens(&[json!({
        "type": "function",
        "function": {"name": "read_file", "parameters": {"type": "object"}}
    })]);
    assert!(with_outer > reserve);
}

#[test]
fn overflow_compaction_trims_an_oversized_tail_message() {
    let huge_tool = format!("HEAD_{}_TAIL", "z".repeat(60_000));
    let mut msgs = vec![
        mk_msg("system", "sys", None),
        mk_msg("user", "read big file", None),
        mk_msg("assistant", "calling tool", None),
        mk_msg("tool", &huge_tool, None),
    ];
    let before = estimate_messages_tokens(&msgs);
    // Threshold lower than the single huge tail message; len <= 6 so only tail
    // trimming (not old-message dropping) can reduce it.
    let saved = compact_messages_on_overflow(&mut msgs, 1_000, 0);
    assert!(saved > 0, "oversized tail message must be compacted");
    assert!(estimate_messages_tokens(&msgs) < before);
    assert!(msgs.last().unwrap().content.contains("compacted"));
    assert_eq!(msgs.len(), 4, "no messages should be dropped here");

    // Negative: a small tail message stays verbatim.
    let mut small = vec![
        mk_msg("system", "sys", None),
        mk_msg("user", "hi", None),
        mk_msg("assistant", "hello", None),
        mk_msg("tool", "small output", None),
    ];
    let saved_small = compact_messages_on_overflow(&mut small, 1_000_000, 0);
    assert_eq!(saved_small, 0);
    assert_eq!(small.last().unwrap().content, "small output");
}

#[test]
fn empty_retry_pass1_keeps_reasoning_after_tool_result_and_strips_on_pass2() {
    let pass1_post_tool =
        build_empty_retry_directive(1, true, true, ThinkingLevel::High, None, true, true);
    assert!(
        !pass1_post_tool.strip_prior_reasoning,
        "pass 1 after a tool result must keep in-turn reasoning for KV prefix stability"
    );
    let pass1_no_tool =
        build_empty_retry_directive(1, true, false, ThinkingLevel::High, None, true, true);
    assert!(pass1_no_tool.strip_prior_reasoning);
    let pass2 = build_empty_retry_directive(2, true, true, ThinkingLevel::High, None, true, true);
    assert!(pass2.strip_prior_reasoning, "pass 2 always strips");
}

#[test]
fn loop_guard_exempts_repeatable_read_only_tools_and_does_not_escalate_malformed() {
    let mut guard = ToolLoopGuard::default();
    let snapshot = json!({"tab_id": "default"});
    for i in 1..=7 {
        assert!(
            guard
                .check_before_exec("mcp__browser__browser_snapshot", &snapshot)
                .is_none(),
            "repeatable read-only snapshot #{i} must be allowed"
        );
    }
    assert!(
        guard
            .check_before_exec("mcp__browser__browser_snapshot", &snapshot)
            .is_some(),
        "8th consecutive identical snapshot must still trip the safety cap"
    );

    // Negative: non-exempt duplicate tool still blocks on first consecutive repeat.
    let mut guard2 = ToolLoopGuard::default();
    let loop_args = json!({"action": "list"});
    assert!(guard2.check_before_exec("loop_track", &loop_args).is_none());
    assert!(guard2.check_before_exec("loop_track", &loop_args).is_some());

    // Malformed JSON calls suppress the tool at 3 but never trigger wrap-up escalation.
    let mut guard3 = ToolLoopGuard::default();
    for _ in 0..4 {
        guard3.record_malformed_call("write_file");
    }
    assert!(guard3.suppressed_tools.contains("write_file"));
    assert!(
        !guard3.should_force_wrap_up(),
        "malformed JSON must not count toward total_trips wrap-up escalation"
    );
}

fn mk_tool_reply(id: &str, name: &str, content: &str) -> ChatMessage {
    ChatMessage {
        role: "tool".to_string(),
        content: content.to_string(),
        reasoning_content: None,
        tool_call_id: Some(id.to_string()),
        name: Some(name.to_string()),
        tool_calls: None,
        images: None,
        tir_hops: None,
    }
}

#[test]
fn compact_intra_turn_deduplicates_read_file_aliases_and_normalizes_paths() {
    let content_v1 = format!("v1_line\n{}", "a".repeat(500));
    let content_v2 = format!("v2_line\n{}", "b".repeat(500));
    let content_diff_slice = format!("slice_line\n{}", "c".repeat(500));

    let call_1 = json!([{
        "id": "call_r1",
        "type": "function",
        "function": {
            "name": "read_file",
            "arguments": serde_json::to_string(&json!({
                "path": "./src//lib.rs",
                "offset": 1,
                "limit": 200
            })).unwrap()
        }
    }]);
    // Legacy flat format + view_file alias + start_line/end_line
    let call_2_alias = json!([{
        "id": "call_r2",
        "name": "view_file",
        "arguments": {
            "file_path": "src/lib.rs",
            "start_line": 1,
            "end_line": 200
        }
    }]);
    // fs_inspect read mode with different offset must NOT supersede offset=1..200
    let call_3_diff_slice = json!([{
        "id": "call_r3",
        "type": "function",
        "function": {
            "name": "fs_inspect",
            "arguments": serde_json::to_string(&json!({
                "op": "read",
                "path": "src/lib.rs",
                "offset": 201,
                "limit": 200
            })).unwrap()
        }
    }]);

    let mut msgs = vec![
        mk_msg("system", "sys", None),
        mk_msg("user", "read lib.rs", None),
        mk_msg("assistant", "", Some(call_1)),
        mk_tool_reply("call_r1", "read_file", &content_v1),
        mk_msg("assistant", "", Some(call_3_diff_slice)),
        mk_tool_reply("call_r3", "fs_inspect", &content_diff_slice),
        mk_msg("assistant", "", Some(call_2_alias)),
        mk_tool_reply("call_r2", "view_file", &content_v2),
        mk_msg("user", "next question", None),
    ];

    let saved = compact_intra_turn_messages(&mut msgs, 2);
    assert!(
        saved > 300,
        "expected superseded read saved bytes, got {saved}"
    );
    assert!(
        msgs[3]
            .content
            .starts_with("[superseded: earlier read_file('./src//lib.rs', offset=1, limit=200)"),
        "expected call_r1 to be superseded by call_r2, got: {}",
        msgs[3].content
    );
    // Different offset slice must NOT be superseded by call_r2.
    assert_eq!(msgs[5].content, content_diff_slice);
    // Newer read call_r2 is preserved.
    assert_eq!(msgs[7].content, content_v2);
}

#[test]
fn compact_intra_turn_does_not_supersede_valid_read_with_later_failure() {
    let valid_content = format!("valid_file_body\n{}", "v".repeat(500));
    let mut msgs = vec![
        mk_msg("system", "sys", None),
        mk_msg("user", "read file", None),
        mk_msg(
            "assistant",
            "",
            Some(json!([{
                "id": "call_ok",
                "type": "function",
                "function": {
                    "name": "read_file",
                    "arguments": "{\"path\":\"a.rs\",\"offset\":1,\"limit\":200}"
                }
            }])),
        ),
        mk_tool_reply("call_ok", "read_file", &valid_content),
        mk_msg(
            "assistant",
            "",
            Some(json!([{
                "id": "call_err",
                "type": "function",
                "function": {
                    "name": "read_file",
                    "arguments": "{\"path\":\"a.rs\",\"offset\":1,\"limit\":200}"
                }
            }])),
        ),
        mk_tool_reply(
            "call_err",
            "read_file",
            "read_file error: permission denied",
        ),
        mk_msg("user", "follow up", None),
    ];

    let saved = compact_intra_turn_messages(&mut msgs, 2);
    assert_eq!(saved, 0);
    assert_eq!(
        msgs[3].content, valid_content,
        "failed later read must not supersede earlier valid read"
    );
}

#[test]
fn compact_intra_turn_compacts_edit_and_write_args_at_512b_preserving_paths() {
    let old_str_700 = format!("OLD_BEGIN_{}_OLD_END", "a".repeat(680));
    let new_str_700 = format!("NEW_BEGIN_{}_NEW_END", "b".repeat(680));
    let long_path = format!("/workspace/{}/file.rs", "sub/".repeat(20));

    let edit_tc = json!([{
        "id": "call_edit_1",
        "type": "function",
        "function": {
            "name": "edit_file",
            "arguments": serde_json::to_string(&json!({
                "path": long_path,
                "old_str": old_str_700,
                "new_str": new_str_700,
            })).unwrap()
        }
    }]);
    let write_tc = json!([{
        "id": "call_write_1",
        "type": "function",
        "function": {
            "name": "write_file",
            "arguments": serde_json::to_string(&json!({
                "path": "/workspace/out.txt",
                "content": format!("WRITE_HEAD_{}_WRITE_TAIL", "w".repeat(600)),
            })).unwrap()
        }
    }]);
    // Non-edit tool under 1024B threshold must NOT have its arguments compacted.
    let term_700 = json!([{
        "id": "call_term_1",
        "type": "function",
        "function": {
            "name": "terminal",
            "arguments": serde_json::to_string(&json!({
                "command": "echo ".to_string() + &"x".repeat(700)
            })).unwrap()
        }
    }]);

    let mut msgs = vec![
        mk_msg("system", "sys", None),
        mk_msg("user", "edit", None),
        mk_msg("assistant", "", Some(edit_tc)),
        mk_tool_reply("call_edit_1", "edit_file", "ok"),
        mk_msg("assistant", "", Some(write_tc)),
        mk_tool_reply("call_write_1", "write_file", "ok"),
        mk_msg("assistant", "", Some(term_700.clone())),
        mk_tool_reply("call_term_1", "terminal", "ok"),
        mk_msg("user", "tail", None),
    ];

    let saved = compact_intra_turn_messages(&mut msgs, 1);
    assert!(saved > 500, "expected >500 bytes saved, got {saved}");

    let edit_args: Value = serde_json::from_str(
        msgs[2].tool_calls.as_ref().unwrap()[0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(edit_args["path"], long_path, "path must never be compacted");
    let compacted_old = edit_args["old_str"].as_str().unwrap();
    assert!(compacted_old.starts_with("OLD_BEGIN_"));
    assert!(compacted_old.ends_with("_OLD_END"));
    assert!(compacted_old.contains("compacted"));

    let write_args: Value = serde_json::from_str(
        msgs[4].tool_calls.as_ref().unwrap()[0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(write_args["path"], "/workspace/out.txt");
    assert!(write_args["content"]
        .as_str()
        .unwrap()
        .contains("compacted"));

    // Non-edit tool at ~700B stays intact under 1024B threshold.
    assert_eq!(msgs[6].tool_calls.as_ref().unwrap(), &term_700);
}

#[test]
fn build_compaction_snapshot_excludes_drafts_by_index_and_preserves_active_user_images() {
    let mut old_user = mk_msg("user", "old turn with image", None);
    old_user.images = Some(vec!["data:image/png;base64,OLD".to_string()]);
    let persisted_same_text = mk_msg("assistant", &"D".repeat(2600), None);
    let mut active_user = mk_msg("user", "active turn with image", None);
    active_user.images = Some(vec!["data:image/png;base64,ACTIVE".to_string()]);
    // Simulates a rejected >2400B draft that was already compacted in-place before snapshot.
    let mutated_draft = mk_msg(
        "assistant",
        "DDDD... [compacted 2600 chars from earlier message] ...DDDD",
        None,
    );
    let mut draft_with_tc = mk_msg("assistant", "kept tool-call assistant", Some(json!([])));
    draft_with_tc.content = "kept tool-call assistant".to_string();
    // Synthetic tail note with role=="user" sitting after active_user must not steal image retention.
    let synthetic_tail_note = mk_msg("user", "[Harness note: verify edits]", None);

    let slice = vec![
        old_user,
        persisted_same_text,
        active_user,
        mutated_draft,
        draft_with_tc,
        synthetic_tail_note,
    ];
    let snap = build_compaction_snapshot(&slice, &[3], Some(2));

    assert_eq!(snap.len(), 5, "only excluded index 3 must be omitted");
    assert!(snap[0].images.is_none(), "old user image must be stripped");
    assert_eq!(
        snap[1].content.len(),
        2600,
        "persisted message must remain intact even if its text matched an uncompacted draft"
    );
    assert_eq!(
        snap[2].images.as_ref().unwrap(),
        &vec!["data:image/png;base64,ACTIVE".to_string()],
        "active user image must survive even with a trailing synthetic user note"
    );
    assert!(snap[3].tool_calls.is_some());
    assert_eq!(snap[4].content, "[Harness note: verify edits]");

    // When active_user_rel_idx is None, falls back to keeping images from the last user msg.
    let snap_fallback = build_compaction_snapshot(&slice[..4], &[3], None);
    assert!(snap_fallback[0].images.is_none());
    assert_eq!(
        snap_fallback[2].images.as_ref().unwrap(),
        &vec!["data:image/png;base64,ACTIVE".to_string()]
    );
}

#[test]
fn deduplicate_read_file_outputs_ignores_reused_tool_call_id_on_non_read_tool() {
    let read_body = format!("file_contents_a\n{}", "a".repeat(500));
    let term_body = format!("terminal_output\n{}", "t".repeat(500));
    let mut msgs = vec![
        mk_msg("system", "sys", None),
        mk_msg("user", "turn 1", None),
        mk_msg(
            "assistant",
            "",
            Some(json!([{
                "id": "call_0",
                "type": "function",
                "function": {
                    "name": "read_file",
                    "arguments": "{\"path\":\"a.txt\",\"offset\":1,\"limit\":200}"
                }
            }])),
        ),
        mk_tool_reply("call_0", "read_file", &read_body),
        mk_msg("user", "turn 2", None),
        mk_msg(
            "assistant",
            "",
            Some(json!([{
                "id": "call_0",
                "type": "function",
                "function": {
                    "name": "terminal",
                    "arguments": "{\"command\":\"echo ok\"}"
                }
            }])),
        ),
        mk_tool_reply("call_0", "terminal", &term_body),
        mk_msg("user", "tail", None),
    ];

    let _ = compact_intra_turn_messages(&mut msgs, 1);
    assert_eq!(
        msgs[3].content, read_body,
        "Turn 2 terminal reusing call_0 must NOT supersede Turn 1 read_file"
    );
}

#[test]
fn compact_messages_on_overflow_with_tracked_updates_indices_accurately() {
    let mut msgs = vec![mk_msg("system", "sys", None)];
    for i in 1..=4 {
        let mut u = mk_msg("user", &format!("turn {i} user"), None);
        u.images = Some(vec![format!("img_{i}")]);
        msgs.push(u);
        msgs.push(mk_msg("assistant", &format!("turn {i} reply"), None));
    }
    // Index layout:
    // 0: sys
    // 1: u1, 2: a1, 3: u2, 4: a2, 5: u3, 6: a3, 7: u4, 8: a4
    // Tail of 4 is 5..9, so drop_end = 5 (dropping 1..5).
    // Keep last 1 user msg from whole history? keep_from = 7 (already >= drop_end), so kept = [].
    // Wait: test both with keep_recent_user = 3 (keeps u2 at idx 3 -> moves to idx 2) and tail idx 7.
    let mut tracked = [
        Some(0usize),
        Some(2usize),
        Some(3usize),
        Some(7usize),
        Some(8usize),
    ];
    let saved = compact_messages_on_overflow_with_tracked(&mut msgs, 10, 3, &mut tracked);
    assert!(saved > 0);
    // After draining 1..5 and inserting summary at 1 + kept [u2] at 2:
    // 0: sys, 1: summary, 2: u2, 3: u3, 4: a3, 5: u4, 6: a4
    assert_eq!(tracked[0], Some(0), "system prompt index stays 0");
    assert_eq!(tracked[1], None, "dropped assistant a1 becomes None");
    assert_eq!(tracked[2], Some(2), "kept user u2 shifts to index 2");
    assert_eq!(tracked[3], Some(5), "tail user u4 shifts from 7 to 5");
    assert_eq!(tracked[4], Some(6), "tail assistant a4 shifts from 8 to 6");
    assert_eq!(msgs[tracked[2].unwrap()].content, "turn 2 user");
    assert_eq!(msgs[tracked[3].unwrap()].content, "turn 4 user");
    assert_eq!(msgs[tracked[4].unwrap()].content, "turn 4 reply");
}

/// Turn `n` of a long chat: a question, a written file and an answer.
fn push_turn(msgs: &mut Vec<ChatMessage>, n: usize, filler: usize) {
    msgs.push(mk_msg("user", &format!("ask number {n}"), None));
    let call = json!([{
        "id": format!("call_{n}"),
        "type": "function",
        "function": {
            "name": "write_file",
            "arguments": json!({"path": format!("/work/file_{n}.md"), "content": "x"}).to_string(),
        }
    }]);
    msgs.push(mk_msg("assistant", "", Some(call)));
    msgs.push(mk_tool_reply(
        &format!("call_{n}"),
        "write_file",
        "wrote it",
    ));
    let answer = format!("answer number {n} {}", "w".repeat(filler));
    msgs.push(mk_msg("assistant", &answer, None));
}

#[test]
fn a_full_chat_drops_only_as_many_turns_as_it_takes() {
    let mut msgs = vec![mk_msg("system", "sys", None)];
    for n in 1..=40 {
        push_turn(&mut msgs, n, 2_000);
    }
    let target = estimate_messages_tokens(&msgs) * 3 / 4;
    compact_messages_on_overflow(&mut msgs, target, 1);

    assert!(estimate_messages_tokens(&msgs) <= target);
    let whole = msgs
        .iter()
        .filter(|m| m.content.starts_with("answer number"))
        .count();
    assert!((20..40).contains(&whole), "{whole} answers left");
    let first_kept = 40 - whole + 1;
    assert_eq!(msgs[2].content, format!("ask number {first_kept}"));
    assert_eq!(msgs.last().map(|m| m.content.len()), Some(2_017));
}

#[test]
fn a_second_drop_keeps_what_the_first_note_said() {
    let mut msgs = vec![mk_msg("system", "sys", None)];
    let mut drops = 0;
    for n in 1..=120 {
        push_turn(&mut msgs, n, 2_000);
        if estimate_messages_tokens(&msgs) > 40_000 {
            compact_messages_on_overflow(&mut msgs, 30_000, 1);
            drops += 1;
        }
    }
    assert!(drops > 2, "{drops}");
    let notes: Vec<&ChatMessage> = msgs
        .iter()
        .filter(|m| m.content.starts_with("[Harness: context overflow"))
        .collect();
    assert_eq!(notes.len(), 1);
    let note = &notes[0].content;
    let listed = |n: usize| note.contains(&format!("\n  T{n}: ask number {n}"));
    let first_kept = msgs[2]
        .content
        .rsplit(' ')
        .next()
        .and_then(|n| n.parse::<usize>().ok());
    let last_dropped = first_kept.expect("the first kept turn is a question") - 1;
    assert!(last_dropped > 40, "{last_dropped}");
    for n in [1, 2, last_dropped - 1, last_dropped] {
        assert!(listed(n), "T{n} is missing in {note}");
    }
    assert!(note.contains(&format!("/work/file_{last_dropped}.md (T{last_dropped})")));
    assert!(note.contains(&format!("-> answer number {last_dropped} ")));
    assert!(note.contains(&format!("dropped {} oldest messages", last_dropped * 4)));
}

#[test]
fn a_note_that_is_too_long_leaves_out_the_oldest_turns() {
    let mut msgs = vec![mk_msg("system", "sys", None)];
    for n in 1..=900 {
        push_turn(&mut msgs, n, 150);
    }
    let target = 30_000;
    compact_messages_on_overflow(&mut msgs, target, 1);
    let note = &msgs[1].content;
    assert!(note.len() < 16_000, "{}", note.len());
    assert!(!note.contains("  T1: "));
    assert!(note.contains("older turns not listed"));
    let last_listed = note
        .lines()
        .rfind(|l| l.starts_with("  T"))
        .unwrap_or_default();
    let next = &msgs[2].content;
    let number = |text: &str| {
        text.rsplit(' ')
            .next()
            .and_then(|n| n.parse::<usize>().ok())
    };
    assert!(note
        .lines()
        .last()
        .is_some_and(|l| l.starts_with("    -> answer number")));
    assert_eq!(number(last_listed).map(|n| n + 1), number(next));

    // Shortening in place leaves the note alone.
    let before = note.clone();
    compact_intra_turn_messages(&mut msgs, 0);
    assert_eq!(msgs[1].content, before);
}

#[test]
fn the_note_has_only_the_users_own_words_and_goes_on_from_an_older_one() {
    let old_note = "[Harness: context overflow — dropped 9 oldest messages (~50 est. tokens) to fit the context window. Recent messages are preserved verbatim; full history remains in sessions.db — use search_session(query) or read_session(start_turn, end_turn) to retrieve any earlier turn verbatim.\nDropped Turn Map:\n  T1: fix the drum machine\n  T2: and the pads\n  ... (3 additional dropped turns; call read_session() for full Turn Map)]";
    let mut msgs = vec![
        mk_msg("system", "sys", None),
        mk_msg("user", old_note, None),
        mk_msg(
            "user",
            "[Session Context Update — injected]\n\n## Active Goal\nx",
            None,
        ),
        mk_msg(
            "user",
            "is the build green?\n\n<turn-clock>\nclock 2026-12-27 21:34\n</turn-clock>",
            None,
        ),
        mk_msg("assistant", "It is green.", None),
    ];
    for _ in 0..3 {
        msgs.push(mk_msg("user", &"later ".repeat(300), None));
        msgs.push(mk_msg("assistant", "ok", None));
    }
    compact_messages_on_overflow(&mut msgs, 60, 0);
    let note = &msgs[1].content;
    assert!(
        note.contains("  T1: fix the drum machine\n  T2: and the pads\n"),
        "{note}"
    );
    assert!(
        note.contains("  T6: is the build green?\n    -> It is green."),
        "{note}"
    );
    assert!(!note.contains("clock 2026") && !note.contains("Active Goal"));
}

#[test]
fn the_oldest_messages_are_shortened_first_and_no_more_than_needed() {
    let mut msgs = vec![mk_msg("system", "sys", None)];
    for n in 1..=10 {
        push_turn(&mut msgs, n, 6_000);
    }
    let target = estimate_messages_tokens(&msgs) * 3 / 4;
    assert!(compact_oldest_messages(&mut msgs, 4, target) > 0);
    assert!(estimate_messages_tokens(&msgs) <= target);
    let short = |n: usize| msgs[n * 4].content.contains("compacted");
    assert!(short(1) && short(2) && !short(6) && !short(10));
}
