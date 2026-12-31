use std::sync::{Arc, Mutex};

use modesty_core::{ModestyConfig, ModestyRuntime, StreamEvent};
use modesty_secrets::SecretVault;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Read one HTTP/1.1 request (headers + Content-Length body) from a mock TCP stream.
async fn read_http_request(stream: &mut tokio::net::TcpStream) -> (String, String) {
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;

    loop {
        let n = stream.read(&mut tmp).await.expect("read mock socket");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let headers_str = String::from_utf8_lossy(&buf[..pos]);
                for line in headers_str.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(hend) = header_end {
            if buf.len() >= hend + content_len {
                break;
            }
        }
    }

    let hend = header_end.unwrap_or(buf.len());
    let headers = String::from_utf8_lossy(&buf[..hend]).to_string();
    let body = String::from_utf8_lossy(&buf[hend..buf.len().min(hend + content_len)]).to_string();
    (headers, body)
}

/// Spawn a minimal local HTTP SSE mock server that records each POST JSON body and serves
/// pre-scripted SSE bodies in sequence.
async fn spawn_mock_sse_server(responses: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().unwrap();
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);

    tokio::spawn(async move {
        for sse_body in responses {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let (_headers, body) = read_http_request(&mut stream).await;
            if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                captured_bg.lock().unwrap().push(parsed);
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse_body.len(),
                sse_body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    (format!("http://{addr}/v1"), captured)
}

fn sse_chunk(val: &Value) -> String {
    format!("data: {}\n\n", val)
}

fn build_test_runtime(
    base_url: String,
    cwd: &std::path::Path,
    data_dir: &std::path::Path,
    model: &str,
    tir_mode: &str,
    auto_approve: bool,
) -> Arc<ModestyRuntime> {
    let mut cfg = ModestyConfig {
        base_url,
        model: model.to_string(),
        tir_mode: tir_mode.to_string(),
        cwd: cwd.to_string_lossy().to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        auto_approve,
        hindsight_auto_retain: false,
        max_parallel_tool_calls: 4,
        tool_call_timeout_secs: 15,
        ..Default::default()
    };
    cfg.policy.allowed_workspaces = vec![cwd.to_string_lossy().to_string()];
    let vault = SecretVault::in_memory();
    ModestyRuntime::init(cfg, vault).unwrap()
}

#[tokio::test]
async fn external_parallel_reads_streamed_interleaved_persist_reload_and_replay() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let f_a = ws.path().join("alpha.txt");
    let f_b = ws.path().join("beta.txt");
    let f_c = ws.path().join("gamma.txt");
    let f_missing = ws.path().join("does_not_exist.txt");
    std::fs::write(&f_a, "ALPHA-SECRET-42\n").unwrap();
    std::fs::write(&f_b, "BETA-VALUE-99\n").unwrap();
    std::fs::write(&f_c, "GAMMA-TOKEN-7\n").unwrap();

    // Round 1: 4 parallel read_file calls streamed with INTERLEAVED deltas by index (0..3),
    // including 1 deliberately failing call (missing file) to test failure isolation.
    let arg_a = json!({"path": f_a.to_string_lossy()}).to_string();
    let arg_b = json!({"path": f_b.to_string_lossy()}).to_string();
    let arg_c = json!({"path": f_c.to_string_lossy()}).to_string();
    let arg_err = json!({"path": f_missing.to_string_lossy()}).to_string();
    let (a1, a2) = arg_a.split_at(arg_a.len() / 2);
    let (b1, b2) = arg_b.split_at(arg_b.len() / 2);
    let (c1, c2) = arg_c.split_at(arg_c.len() / 2);

    let round1_sse = [
        // Interleave headers + first argument halves across indices 0, 2, 1, 3
        sse_chunk(&json!({"choices":[{"delta":{"tool_calls":[
            {"index": 0, "id": "call_a", "function": {"name": "read_file", "arguments": a1}},
            {"index": 2, "id": "call_c", "function": {"name": "read_file", "arguments": c1}}
        ]}}]})),
        sse_chunk(&json!({"choices":[{"delta":{"tool_calls":[
            {"index": 1, "id": "call_b", "function": {"name": "read_file", "arguments": b1}},
            {"index": 3, "id": "call_err", "function": {"name": "read_file", "arguments": arg_err}}
        ]}}]})),
        // Second halves interleaved out of index order
        sse_chunk(&json!({"choices":[{"delta":{"tool_calls":[
            {"index": 1, "function": {"arguments": b2}},
            {"index": 0, "function": {"arguments": a2}},
            {"index": 2, "function": {"arguments": c2}}
        ]}}]})),
        sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();

    let round2_sse = [
        sse_chunk(&json!({"choices":[{"delta":{"content":"Read alpha=42, beta=99, gamma=7; missing file errored cleanly."}}]})),
        sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();

    let (base_url, captured) = spawn_mock_sse_server(vec![round1_sse, round2_sse]).await;
    // Use a non-TIR local model name so ProviderKind::LocalOpenAi runs the external tool_calls path.
    let rt = build_test_runtime(
        base_url,
        ws.path(),
        data.path(),
        "gpt-local-test",
        "off",
        false,
    );
    let sid = rt
        .sessions
        .create_session("parallel-ext-test")
        .await
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let trace = rt
        .run_turn(&sid, "read all four files", tx)
        .await
        .expect("turn should complete cleanly");
    assert_eq!(trace.client_tool_calls, 4);

    let mut executed_events = Vec::new();
    let mut started = std::collections::HashMap::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            StreamEvent::ToolCallHeartbeat {
                call_id, detail, ..
            } => {
                started.insert(call_id, detail);
            }
            StreamEvent::ToolExecuted {
                tool,
                call_id,
                detail,
                outcome,
            } => {
                let call_id = call_id.expect("result names its call");
                assert_eq!(started.get(&call_id), Some(&detail), "start comes first");
                assert!(detail.is_some_and(|d| d.ends_with(".txt")));
                executed_events.push((tool, outcome));
            }
            _ => {}
        }
    }
    assert_eq!(started.len(), 4);
    assert_eq!(executed_events.len(), 4);
    assert!(executed_events[0].1.ok);
    assert!(executed_events[1].1.ok);
    assert!(executed_events[2].1.ok);
    assert!(
        !executed_events[3].1.ok,
        "missing file slot must report its own error"
    );

    // Verify Round 2 provider replay payload had exact call-ordered tool results matched by call id.
    {
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2, "expected 2 rounds (tool call + final reply)");
        let replay_msgs = reqs[1]["messages"].as_array().expect("messages array");
        let asst_idx = replay_msgs
            .iter()
            .position(|m| m["role"] == "assistant" && m.get("tool_calls").is_some())
            .expect("assistant message with tool_calls");
        let tcs = replay_msgs[asst_idx]["tool_calls"].as_array().unwrap();
        let tc_ids: Vec<&str> = tcs.iter().map(|t| t["id"].as_str().unwrap()).collect();
        assert_eq!(tc_ids, vec!["call_a", "call_b", "call_c", "call_err"]);

        let tool_msgs = &replay_msgs[asst_idx + 1..asst_idx + 5];
        let replayed_tool_ids: Vec<&str> = tool_msgs
            .iter()
            .map(|m| {
                assert_eq!(m["role"], "tool");
                m["tool_call_id"].as_str().unwrap()
            })
            .collect();
        assert_eq!(
            replayed_tool_ids,
            vec!["call_a", "call_b", "call_c", "call_err"],
            "tool results must replay strictly in call order"
        );
        assert!(tool_msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("ALPHA-SECRET-42"));
        assert!(tool_msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("BETA-VALUE-99"));
        assert!(tool_msgs[2]["content"]
            .as_str()
            .unwrap()
            .contains("GAMMA-TOKEN-7"));
    }

    // Verify persistence and reload from sessions.db (zero dropped/duplicated/reordered calls).
    let stored = rt.sessions.get_messages(&sid).await.unwrap();
    let stored_tools: Vec<&str> = stored
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.tool_call_id.as_deref().unwrap())
        .collect();
    assert_eq!(stored_tools, vec!["call_a", "call_b", "call_c", "call_err"]);
}

#[tokio::test]
async fn mixed_batch_per_call_approval_does_not_smuggle_unapproved_write() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let f_read = ws.path().join("readme.txt");
    let f_write = ws.path().join("should_not_exist.txt");
    std::fs::write(&f_read, "SAFE-READ-CONTENT\n").unwrap();

    let round1_sse = [
        sse_chunk(&json!({"choices":[{"delta":{"tool_calls":[
            {"index": 0, "id": "c_read_ok", "function": {"name": "read_file", "arguments": json!({"path": f_read.to_string_lossy()}).to_string()}},
            {"index": 1, "id": "c_write_unapproved", "function": {"name": "write_file", "arguments": json!({"path": f_write.to_string_lossy(), "content": "smuggled"}).to_string()}},
            {"index": 2, "id": "c_read_dep", "function": {"name": "read_file", "arguments": json!({"path": f_write.to_string_lossy()}).to_string()}}
        ]}}]})),
        sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();

    let (base_url, _captured) = spawn_mock_sse_server(vec![round1_sse]).await;
    // auto_approve = false: read_file is Auto, write_file is Confirm.
    let rt = build_test_runtime(
        base_url,
        ws.path(),
        data.path(),
        "gpt-local-test",
        "off",
        false,
    );
    let sid = rt
        .sessions
        .create_session("approval-gate-test")
        .await
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let _trace = rt
        .run_turn(&sid, "read then write then read", tx)
        .await
        .expect("turn should pause cleanly for approval");

    // Unapproved write_file MUST NOT have executed.
    assert!(
        !f_write.exists(),
        "unapproved write_file must NEVER execute behind approved reads"
    );

    let mut saw_pending = false;
    let mut saw_deferred = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            StreamEvent::ToolCallPending { approval } => {
                assert_eq!(approval.tool_call_id.as_deref(), Some("c_write_unapproved"));
                saw_pending = true;
            }
            StreamEvent::ToolExecuted { tool, outcome, .. }
                if tool == "read_file" && outcome.status == "deferred" =>
            {
                saw_deferred = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_pending,
        "must emit ToolCallPending for unapproved write"
    );
    assert!(
        saw_deferred,
        "dependent read on same path as pending write must defer instead of racing stale state"
    );

    // Check sessions.db has c_read_ok committed with its real content.
    let stored = rt.sessions.get_messages(&sid).await.unwrap();
    let read_msg = stored
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("c_read_ok"))
        .expect("approved read result persisted");
    assert!(read_msg.content.contains("SAFE-READ-CONTENT"));
}

#[tokio::test]
async fn tir_on_parallel_batch_persists_reloads_and_strips_metadata_on_replay() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    let batch_reasoning = concat!(
        "Let me inspect all three files in parallel.\n",
        "[tir:batch:b1 count=3 parallel=3 serialized=0 wall=1.4ms]\n",
        "[tir:fs_inspect batch=b1 idx=0 call=b1-0 mode=parallel] ls src => 4 files (0.9ms)\n",
        "[tir:read_file batch=b1 idx=1 call=b1-1 mode=parallel] a.rs => fn alpha() (0.4ms)\n",
        "[tir:read_file batch=b1 idx=2 call=b1-2 mode=parallel] b.rs => fn beta() (0.3ms)\n",
        "Done inspecting.\n"
    );

    let turn1_sse = [
        sse_chunk(&json!({"choices":[{"delta":{"reasoning_content": batch_reasoning}}]})),
        sse_chunk(&json!({"choices":[{"delta":{"content":"All three files checked."}}]})),
        sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();

    let turn2_sse = [
        sse_chunk(&json!({"choices":[{"delta":{"content":"Follow-up complete."}}]})),
        sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();

    let (base_url, captured) = spawn_mock_sse_server(vec![turn1_sse, turn2_sse]).await;
    // BasaltTir path (qwen4-35b-a3b with kernel_merge).
    let rt = build_test_runtime(
        base_url,
        ws.path(),
        data.path(),
        "qwen4-35b-a3b",
        "kernel_merge",
        false,
    );
    let sid = rt.sessions.create_session("tir-batch-test").await.unwrap();
    let (tx1, mut rx1) = tokio::sync::mpsc::unbounded_channel();

    let trace = rt
        .run_turn(&sid, "inspect files in parallel", tx1)
        .await
        .expect("TIR batch turn should succeed");
    assert_eq!(trace.tir_hops.len(), 3);

    let mut live_hops = Vec::new();
    while let Ok(ev) = rx1.try_recv() {
        if let StreamEvent::TirHop {
            tool,
            batch_id,
            batch_index,
            call_id,
            execution_mode,
            batch_wall_ms,
            ..
        } = ev
        {
            live_hops.push((
                tool,
                batch_id,
                batch_index,
                call_id,
                execution_mode,
                batch_wall_ms,
            ));
        }
    }
    assert_eq!(live_hops.len(), 3);
    assert_eq!(live_hops[0].1.as_deref(), Some("b1"));
    assert_eq!(live_hops[0].2, Some(0));
    assert_eq!(live_hops[0].3.as_deref(), Some("b1-0"));
    assert_eq!(live_hops[0].4.as_deref(), Some("parallel"));
    assert_eq!(live_hops[0].5, Some(1.4));
    assert_eq!(live_hops[2].3.as_deref(), Some("b1-2"));

    // Reload from sessions.db: one assistant message carrying all 3 grouped batch hops in order.
    let reloaded = rt.sessions.get_messages(&sid).await.unwrap();
    let asst = reloaded
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant message persisted");
    let hops = asst
        .tir_hops
        .as_ref()
        .expect("tir_hops persisted on assistant message");
    assert_eq!(hops.len(), 3);
    assert_eq!(
        hops.iter()
            .map(|h| h.call_id.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("b1-0"), Some("b1-1"), Some("b1-2")]
    );
    assert!(hops.iter().all(|h| h.batch_id.as_deref() == Some("b1")));

    // Turn 2 replays history to Barbatos: harness-only `tir_hops` must NOT leak on the wire!
    let (tx2, _rx2) = tokio::sync::mpsc::unbounded_channel();
    let _ = rt
        .run_turn(&sid, "follow up", tx2)
        .await
        .expect("follow-up turn should succeed");

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    for msg in reqs[1]["messages"].as_array().unwrap() {
        assert!(
            msg.get("tir_hops").is_none(),
            "harness-only tir_hops must be stripped from BasaltTir wire replay"
        );
    }
}

/// The whole way: asked, answered, and the turn goes on.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_is_deleted_only_after_a_yes() {
    for yes in [true, false] {
        // Not below /tmp, where folders may go without a question.
        let ws = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let data = tempfile::tempdir().unwrap();
        let build = ws.path().join("build");
        std::fs::create_dir(&build).unwrap();
        std::fs::write(build.join("lib"), [1u8; 5000]).unwrap();

        let call = json!({"index": 0, "id": "c1", "function": {
            "name": "terminal", "arguments": json!({"command": "rm -rf build"}).to_string()}});
        let asks = [
            sse_chunk(&json!({"choices":[{"delta":{"tool_calls":[call]}}]})),
            sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let answers = [
            sse_chunk(&json!({"choices":[{"delta":{"content":"All right."}}]})),
            sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (base_url, sent) = spawn_mock_sse_server(vec![asks, answers]).await;
        let rt = build_test_runtime(
            base_url,
            ws.path(),
            data.path(),
            "gpt-local-test",
            "off",
            true,
        );
        let mut policy = rt.effects.policy();
        policy.deny_command_patterns.retain(|p| p != "rm -rf /");
        policy.confirm_command_patterns = vec!["rm -rf /".into()];
        rt.effects.set_policy(policy);

        let sid = rt.sessions.create_session("delete").await.unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "clean up", tx.clone()).await.unwrap();
        assert!(build.exists(), "deleted before the answer");
        let pending = rt.effects.list_pending();
        let card = pending[0].delete.as_ref().expect("names the folder");
        assert!(card.items[0].name.ends_with("/build"), "{card:?}");

        rt.decide_and_continue(&pending[0].id, yes, tx)
            .await
            .unwrap();
        assert_eq!(build.exists(), !yes);
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2, "the turn went on");
        let told = sent[1]["messages"].to_string();
        assert_eq!(told.contains("nothing was deleted"), !yes, "{told}");
    }
}

/// After a no the files stay, whatever the model tries next, until the user writes again.
#[cfg(unix)]
#[tokio::test]
async fn a_no_holds_against_every_other_way_until_the_user_writes() {
    let calls = |commands: &[&str]| {
        let calls: Vec<_> = commands
            .iter()
            .enumerate()
            .map(|(i, command)| {
                json!({"index": i, "id": format!("c{i}-{}", command.len()), "function": {
                    "name": "terminal", "arguments": json!({"command": command}).to_string()}})
            })
            .collect();
        [
            sse_chunk(&json!({"choices":[{"delta":{"tool_calls":calls}}]})),
            sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat()
    };
    let says = |text: &str| {
        [
            sse_chunk(&json!({"choices":[{"delta":{"content":text}}]})),
            sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat()
    };
    let ws = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let data = tempfile::tempdir().unwrap();
    let build = ws.path().join("build");
    std::fs::create_dir(&build).unwrap();
    std::fs::write(build.join("lib"), "x").unwrap();
    let (base_url, sent) = spawn_mock_sse_server(vec![
        calls(&["rm -rf build"]),
        calls(&["rm -f build/lib"]),
        calls(&["rm -r build"]),
        says("The build folder is still there."),
        calls(&["rm -f build/lib"]),
        says("Done."),
        // Modesty asks once more after a change that nothing has checked.
        says("Done."),
    ])
    .await;
    let rt = build_test_runtime(
        base_url,
        ws.path(),
        data.path(),
        "gpt-local-test",
        "off",
        true,
    );
    let mut policy = rt.effects.policy();
    policy.deny_command_patterns.retain(|p| p != "rm -rf /");
    policy.confirm_command_patterns = vec!["rm -rf /".into()];
    rt.effects.set_policy(policy);

    let sid = rt.sessions.create_session("keep").await.unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    rt.run_turn(&sid, "clean up", tx.clone()).await.unwrap();
    let asked = rt.effects.list_pending();
    rt.decide_and_continue(&asked[0].id, false, tx.clone())
        .await
        .unwrap();
    assert!(build.join("lib").exists(), "taken away after a no");
    assert!(rt.effects.list_pending().is_empty(), "asked a second time");
    {
        let sent = sent.lock().unwrap();
        let told = sent[3]["messages"].to_string();
        assert_eq!(
            told.matches("was refused a moment ago").count(),
            2,
            "{told}"
        );
    }

    rt.run_turn(&sid, "I changed my mind, delete build/lib", tx)
        .await
        .unwrap();
    assert!(!build.join("lib").exists(), "the user asked for it");
}
