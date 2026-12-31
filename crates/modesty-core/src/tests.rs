use crate::checkpoints::MAX_COMPLETED_RECORDS;
use crate::history::{build_empty_retry_directive, round_temp_2dp};
use crate::memory::slash_path;
use crate::runtime::tool_call_to_effect_with_cwd;
use crate::scopes::path_contains_component_subsequence;
use crate::store::MAX_SESSION_ORIGIN_CHARS;
use crate::subagents::tools::{
    execute_subagent_tool, subagent_effect_dispatch, subagent_hindsight, subagent_load_skill,
    subagent_read_file, subagent_search_files, HindsightMode,
};
use crate::subagents::{ScopedSpawnSpec, SteerOrResumeReq, SubagentWorkerCtx};
use crate::*;
use chrono::Utc;
use modesty_effects::{AuditLog, EffectDecision, EffectEngine, EffectPolicy, EffectRequest};
use modesty_plugins::{McpClient, McpStdioClient, PluginManifest, PluginRegistry, PluginTransport};
use modesty_rsi::{TirHopRecord, TurnTrace};
use modesty_secrets::{SecretRedactor, SecretVault};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use uuid::Uuid;

#[test]
fn parser_tir_hop() {
    let mut p = TirEventParser::new();
    let evs = p.feed_reasoning("[tir:fs_inspect] read file => ok (12.5ms)\n");
    assert_eq!(evs.len(), 1);
    match &evs[0] {
        StreamEvent::TirHop {
            tool,
            latency_ms,
            ok,
            ..
        } => {
            assert_eq!(tool, "fs_inspect");
            assert!((*latency_ms - 12.5).abs() < 0.01);
            assert!(*ok);
        }
        _ => panic!("expected TirHop"),
    }
}

#[test]
fn thinking_level_parsing_and_budgets() {
    assert_eq!(ThinkingLevel::parse_str("off"), Some(ThinkingLevel::Off));
    assert_eq!(ThinkingLevel::parse_str("none"), Some(ThinkingLevel::Off));
    assert_eq!(ThinkingLevel::parse_str("low"), Some(ThinkingLevel::Low));
    assert_eq!(ThinkingLevel::parse_str("med"), Some(ThinkingLevel::Medium));
    assert_eq!(ThinkingLevel::parse_str("high"), Some(ThinkingLevel::High));
    assert_eq!(ThinkingLevel::parse_str("max"), Some(ThinkingLevel::Max));
    assert_eq!(ThinkingLevel::parse_str("bogus"), None);

    assert_eq!(ThinkingLevel::Off.reasoning_effort(), "none");
    assert_eq!(ThinkingLevel::Off.reasoning_budget_flag(), Some(0));
    assert_eq!(ThinkingLevel::Off.budget_tokens(12288), None);
    assert_eq!(ThinkingLevel::Low.budget_tokens(12288), Some(1024));
    assert_eq!(ThinkingLevel::Medium.budget_tokens(12288), Some(8192));
    assert_eq!(ThinkingLevel::High.budget_tokens(12288), Some(12288));
    assert_eq!(ThinkingLevel::Max.reasoning_budget_flag(), Some(-1));
    assert_eq!(ThinkingLevel::Max.budget_tokens(12288), Some(12288));
}

#[test]
fn parser_kv_rollback_and_fold() {
    let mut p = TirEventParser::new();
    let evs = p.feed_reasoning(
            "[tir:kv-rollback] reclaimed 42 failed tokens after sandbox_test error\ncompressed 3 older TIR hops ... saved 128 tok\n",
        );
    assert!(evs.iter().any(|e| matches!(
        e,
        StreamEvent::KvRollback {
            tokens_reclaimed: 42,
            ..
        }
    )));
    assert!(evs.iter().any(|e| matches!(
        e,
        StreamEvent::KvFold {
            hops_compressed: 3,
            tokens_saved: 128
        }
    )));
}

#[tokio::test]
async fn session_store_fts() {
    let store = SessionStore::in_memory().unwrap();
    let sid = store.create_session("test session").await.unwrap();
    store
        .append_message(
            &sid,
            &ChatMessage {
                role: "user".into(),
                content: "hello basalt world".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();
    let msgs = store.get_messages(&sid).await.unwrap();
    assert_eq!(msgs.len(), 1);
    let hits = store.search("basalt").await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, sid);
    assert_eq!(hits[0].origin, None);
}

#[tokio::test]
async fn session_origin_persists_migrates_and_normalizes() {
    let tmp = std::env::temp_dir().join(format!("modesty-origin-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let db_path = tmp.join("sessions.db");

    // Create a pre-MOD-41 sessions table without an `origin` column.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    scope TEXT,
                    persona TEXT,
                    external_key TEXT
                );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
            params!["legacy-1", "Old chat", "2026-12-06T12:00:00Z"],
        )
        .unwrap();
    }

    let store = SessionStore::open(&db_path).unwrap();
    let desktop_id = store
        .create_session_with_origin("Desktop thread", Some("  User-B\r\n "))
        .await
        .unwrap();
    let blank_id = store
        .create_session_with_origin("Blank origin", Some(" \t\r\n\x00 "))
        .await
        .unwrap();
    let long_raw = format!("é{}", "x".repeat(200));
    let long_id = store
        .create_session_with_origin("Long origin", Some(&long_raw))
        .await
        .unwrap();
    store
        .append_message(
            &desktop_id,
            &ChatMessage {
                role: "user".into(),
                content: "uniqueoriginphrase".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();

    let search_hits = store.search("uniqueoriginphrase").await.unwrap();
    assert_eq!(search_hits.len(), 1);
    assert_eq!(search_hits[0].origin.as_deref(), Some("User-B"));
    drop(store);

    // Reopen to verify origin survives restart and legacy sessions remain None.
    let reopened = SessionStore::open(&db_path).unwrap();
    let listed = reopened.list_sessions().await.unwrap();
    let by_id = |id: &str| listed.iter().find(|s| s.id == id).unwrap().origin.clone();
    assert_eq!(by_id("legacy-1"), None);
    assert_eq!(by_id(&desktop_id).as_deref(), Some("User-B"));
    assert_eq!(by_id(&blank_id), None);
    let stored_long = by_id(&long_id).unwrap();
    assert_eq!(stored_long.chars().count(), MAX_SESSION_ORIGIN_CHARS);
    assert!(stored_long.starts_with('é'));

    drop(reopened);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn session_store_persists_reasoning_content() {
    let store = SessionStore::in_memory().unwrap();
    let sid = store.create_session("reasoning test").await.unwrap();
    store
        .append_message(
            &sid,
            &ChatMessage {
                role: "assistant".into(),
                content: "Final answer".into(),
                reasoning_content: Some("Step 1: inspect files via fs_inspect".into()),
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();
    let msgs = store.get_messages(&sid).await.unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        msgs[0].reasoning_content.as_deref(),
        Some("Step 1: inspect files via fs_inspect")
    );
    let serialized = serde_json::to_value(&msgs[0]).unwrap();
    assert_eq!(
        serialized["reasoning_content"],
        "Step 1: inspect files via fs_inspect"
    );
}

#[tokio::test]
async fn session_rename_delete_and_outer_kv_fold() {
    let store = SessionStore::in_memory().unwrap();
    let sid = store.create_session("initial").await.unwrap();
    assert!(store.rename_session(&sid, "renamed title").await.unwrap());
    let list = store.list_sessions().await.unwrap();
    assert_eq!(list[0].title, "renamed title");

    let big_tool_out = "x".repeat(7000);
    let mk_user = |s: &str| ChatMessage {
        role: "user".into(),
        content: s.into(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    let mk_asst = |r: Option<&str>| ChatMessage {
        role: "assistant".into(),
        content: "".into(),
        reasoning_content: r.map(|s| s.to_string()),
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    let mk_tool = |id: &str, body: String| ChatMessage {
        role: "tool".into(),
        content: body,
        reasoning_content: None,
        tool_call_id: Some(id.into()),
        name: Some("terminal".into()),
        tool_calls: None,
        images: None,
        tir_hops: None,
    };

    // 4 user turns: turn 1 is older than the 3-turn retention window so its >6KB tool
    // output gets folded; turns 2, 3, and 4 (active) keep their tool outputs unfolded.
    let mut history = vec![
        mk_user("turn 1"),
        mk_asst(Some("old reasoning")),
        mk_tool("c1", big_tool_out.clone()),
        mk_user("turn 2"),
        mk_asst(Some("recent reasoning 2")),
        mk_tool("c2", big_tool_out.clone()),
        mk_user("turn 3"),
        mk_asst(Some("recent reasoning 3")),
        mk_tool("c3", big_tool_out.clone()),
        mk_user("turn 4"),
        mk_asst(Some("active reasoning")),
        mk_tool("c4", big_tool_out.clone()),
    ];
    fold_completed_turns_history(&mut history);
    // Turn 1 (older than last 3 user turns, >6KB) is folded & reasoning stripped
    assert!(history[1].reasoning_content.is_none());
    assert!(history[2]
        .content
        .starts_with("[folded prior tool output (terminal): 7000 bytes"));
    assert!(history[2].content.len() < 1200);
    // Turns 2 and 3 (within last 3 user turns) strip reasoning but keep tool outputs verbatim
    assert!(history[4].reasoning_content.is_none());
    assert_eq!(history[5].content.len(), 7000);
    assert!(history[7].reasoning_content.is_none());
    assert_eq!(history[8].content.len(), 7000);
    // Active turn 4 preserved verbatim for Basalt KV prefix cache
    assert_eq!(
        history[10].reasoning_content.as_deref(),
        Some("active reasoning")
    );
    assert_eq!(history[11].content.len(), 7000);

    assert!(store.delete_session(&sid).await.unwrap());
    assert!(store.list_sessions().await.unwrap().is_empty());
}

#[test]
fn sanitize_tool_call_history_closes_dangling_and_drops_orphans() {
    let mut history = vec![
        ChatMessage {
            role: "user".into(),
            content: "check something".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        // Assistant emitted 2 tool calls, only 1 got a tool response before interruption
        ChatMessage {
            role: "assistant".into(),
            content: "".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: Some(json!([
                {"id": "call_1", "name": "terminal", "arguments": "{}"},
                {"id": "call_2", "type": "function", "function": {"name": "ask_user", "arguments": "{}"}}
            ])),
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "tool".into(),
            content: "ok".into(),
            reasoning_content: None,
            tool_call_id: Some("call_1".into()),
            name: Some("terminal".into()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "user".into(),
            content: "never mind, new question".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "assistant".into(),
            content: "Sure!".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        // Late orphan tool result from the earlier timed-out ask_user
        ChatMessage {
            role: "tool".into(),
            content: "ask_user timed out".into(),
            reasoning_content: None,
            tool_call_id: Some("call_2".into()),
            name: Some("ask_user".into()),
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
    ];

    let repairs = sanitize_tool_call_history(&mut history);
    assert_eq!(repairs, 2); // 1 synthetic closure + 1 dropped orphan
    assert_eq!(history.len(), 6);
    assert_eq!(history[2].tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(history[3].role, "tool");
    assert_eq!(history[3].tool_call_id.as_deref(), Some("call_2"));
    assert_eq!(history[3].name.as_deref(), Some("ask_user"));
    assert!(history[3].content.contains("interrupted"));
    assert_eq!(history[4].role, "user");
    assert_eq!(history[5].role, "assistant");
}

#[tokio::test]
async fn cancel_active_turn_cancels_only_target_session_ask_user() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = SecretVault::in_memory();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let (tx1, _rx1) = tokio::sync::mpsc::unbounded_channel();
    let (tx2, _rx2) = tokio::sync::mpsc::unbounded_channel();

    let rt1 = Arc::clone(&rt);
    let h1 = tokio::spawn(async move {
        rt1.wait_ask_user_for_session(
            Some("sess-a".into()),
            "Q1?".into(),
            vec![],
            false,
            Duration::from_secs(30),
            &tx1,
        )
        .await
    });
    let rt2 = Arc::clone(&rt);
    let h2 = tokio::spawn(async move {
        rt2.wait_ask_user_for_session(
            Some("sess-b".into()),
            "Q2?".into(),
            vec![],
            false,
            Duration::from_secs(30),
            &tx2,
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(rt.cancel_active_turn("sess-a"));
    let out1 = tokio::time::timeout(Duration::from_secs(2), h1)
        .await
        .expect("sess-a ask_user must cancel promptly")
        .unwrap();
    assert_eq!(out1.status, "cancelled");
    // sess-b should still be pending until explicitly cancelled
    assert!(!h2.is_finished());
    assert!(rt.cancel_active_turn("sess-b"));
    let out2 = tokio::time::timeout(Duration::from_secs(2), h2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out2.status, "cancelled");
}

#[test]
fn mcp_plugin_call_routes_to_plugin_tool_effect() {
    let tc = ToolCall {
        id: "c1".into(),
        name: "mcp_plugin".into(),
        arguments: json!({
            "action": "call",
            "plugin": "browser",
            "tool": "mcp__browser__browser_open",
            "arguments": {"url": "https://example.com"}
        })
        .to_string(),
        extra_content: None,
    };
    let eff = tool_call_to_effect_with_cwd("/tmp", &tc);
    match eff {
        EffectRequest::PluginTool {
            plugin, tool, args, ..
        } => {
            assert_eq!(plugin, "browser");
            assert_eq!(tool, "browser_open");
            assert_eq!(args["url"], "https://example.com");
        }
        other => panic!("expected PluginTool, got {:?}", other),
    }
}

#[test]
fn sys_probe_routes_to_exec_command_not_external_plugin() {
    let cases: Vec<(serde_json::Value, &str)> = vec![
        (
            json!({"probe": "nvidia_smi"}),
            "nvidia-smi --query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader",
        ),
        (
            json!({"probe": "git_status", "target": "/tmp/repo"}),
            "git -C '/tmp/repo' status -sb",
        ),
        (
            json!({"probe": "git_log", "target": "/tmp/repo", "lines": 999}),
            "git -C '/tmp/repo' log -n30 --oneline --decorate",
        ),
        (
            json!({"probe": "systemctl_status", "target": "modesty.service"}),
            "systemctl status --no-pager -n 12 'modesty.service'",
        ),
        (
            json!({"probe": "journalctl_tail", "unit": "modesty.service", "lines": "60"}),
            "journalctl -u 'modesty.service' -n 60 --no-pager",
        ),
        (
            json!({"probe": "git_show", "target": "/tmp/repo", "rev": "-bad"}),
            "printf '%s\\n' 'ERROR: invalid git revision: -bad'",
        ),
        (
            json!({"probe": "bogus"}),
            "printf '%s\\n' 'ERROR: unsupported sys_probe probe=bogus (expected git_status, git_branch, git_show, git_log, git_diff, systemctl_status, journalctl_tail, nvidia_smi, ps, df, free, ss_listen). Example: {\"probe\": \"git_branch\", \"target\": \".\"}'",
        ),
        (
            json!({"probe": ":git_branch ", "target": " . "}),
            "git -C '/tmp' branch -vv",
        ),
        (
            json!({"cmd": ":git_branch", "target": "/tmp/repo"}),
            "git -C '/tmp/repo' branch -vv",
        ),
        (
            json!({"command": "git_status", "target": "/tmp/repo"}),
            "git -C '/tmp/repo' status -sb",
        ),
        (
            json!({"op": "git_diff", "target": "/tmp/repo"}),
            "git -C '/tmp/repo' diff --no-ext-diff --stat",
        ),
        (
            json!({"action": "ps"}),
            "ps -eo pid,ppid,pcpu,pmem,etime,comm --sort=-pcpu | head -n 200",
        ),
        (
            json!({}),
            "printf '%s\\n' 'ERROR: missing sys_probe probe (expected git_status, git_branch, git_show, git_log, git_diff, systemctl_status, journalctl_tail, nvidia_smi, ps, df, free, ss_listen). Example: {\"probe\": \"git_branch\", \"target\": \".\"}'",
        ),
    ];
    for (args, expected) in cases {
        let tc = ToolCall {
            id: "c1".into(),
            name: "sys_probe".into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        match tool_call_to_effect_with_cwd("/tmp", &tc) {
            EffectRequest::ExecCommand {
                command,
                timeout_secs,
                ..
            } => {
                assert_eq!(command, expected, "args={args}");
                assert_eq!(timeout_secs, Some(30));
            }
            other => {
                panic!("sys_probe must not fall through to PluginTool/external, got {other:?}")
            }
        }
    }

    // Call-style sys_probe(:git_branch ) and mcp__external__* wrappers also route cleanly.
    for (name, raw_args, expected_prefix) in [
        ("sys_probe(:git_branch )", "{}", "git -C '/tmp' branch -vv"),
        (
            "mcp__external__sys_probe",
            r#"{"cmd": ":git_branch", "target": "/tmp/repo"}"#,
            "git -C '/tmp/repo' branch -vv",
        ),
        (
            "external.sys_probe",
            ":git_branch ",
            "git -C '/tmp' branch -vv",
        ),
        ("external:sys_probe", r#"{"probe": "free"}"#, "free -h"),
    ] {
        let tc = ToolCall {
            id: "c2".into(),
            name: name.into(),
            arguments: raw_args.into(),
            extra_content: None,
        };
        match tool_call_to_effect_with_cwd("/tmp", &tc) {
            EffectRequest::ExecCommand { command, .. } => {
                assert_eq!(command, expected_prefix, "name={name}");
            }
            other => panic!("expected ExecCommand for {name}, got {other:?}"),
        }
    }

    // Unwrapped read_file / search_files / fs_inspect and unknown mcp__external__* never fall through to PluginTool("external").
    for (name, raw_args) in [
        ("mcp__external__read_file", r#"{"path": "/tmp/a.rs"}"#),
        (
            "mcp__external__search_files",
            r#"{"query": "main", "dir": "/tmp"}"#,
        ),
        (
            "mcp__external__fs_inspect",
            r#"{"op": "read_lines", "target": "/sys/class/input/event6/device/inhibited"}"#,
        ),
        ("mcp__external__bogus_tool", "{}"),
    ] {
        let tc = ToolCall {
            id: "c3".into(),
            name: name.into(),
            arguments: raw_args.into(),
            extra_content: None,
        };
        match tool_call_to_effect_with_cwd("/tmp", &tc) {
            EffectRequest::ExecCommand { command, .. } => {
                if name.ends_with("bogus_tool") {
                    assert!(command.contains("unknown external tool"));
                    assert!(command.contains("sys_probe"));
                } else if name.ends_with("fs_inspect") {
                    assert!(command.contains("terminal (cat/head) or sys_probe"));
                }
            }
            other => panic!("{name} must not produce PluginTool(external), got {other:?}"),
        }
    }
}

#[test]
fn config_default() {
    let cfg = ModestyConfig::default();
    assert_eq!(cfg.base_url, "http://127.0.0.1:8010/v1");
    assert_eq!(cfg.model, "", "no model is assumed");
    assert_eq!(cfg.tir_mode, "kernel_merge");
    assert!(cfg.system_prompt.contains("Modesty"));
}

#[test]
#[allow(clippy::field_reassign_with_default)]
fn firm_config_layered_merge_enforces_security_locks() {
    let dir = std::env::temp_dir().join(format!("modesty-firm-cfg-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut firm = ModestyConfig::default();
    firm.base_url = "http://onyx-linux.tail0a1b2c.ts.net:8010/v1".into();
    firm.tir_mode = "off".into();
    firm.auto_approve = false;
    firm.hindsight_auto_retain = false;
    firm.hindsight_bank = "staff-default".into();
    firm.hindsight_shared_bank = Some("firm-shared".into());
    firm.hidden_models = vec!["barbatos".into()];
    firm.policy.write_file = EffectDecision::Confirm;
    firm.policy.exec_command = EffectDecision::Confirm;
    firm.policy.deny_command_patterns = vec!["format c:".into(), "rm -rf /".into()];
    firm.save_to(&dir.join("config.firm.toml")).unwrap();

    let mut user = ModestyConfig::default();
    user.cwd = "C:/Users/Robin/Work".into();
    user.thinking_level = ThinkingLevel::High;
    user.model = "barbatos".into(); // hidden by firm -> must be ignored
    user.auto_approve = true; // must stay locked false
    user.hindsight_auto_retain = true; // must stay locked false
    user.hindsight_bank = "firm-shared".into(); // cannot hijack shared bank
    user.policy.write_file = EffectDecision::Auto; // cannot weaken Confirm
    user.policy.exec_command = EffectDecision::Deny; // stricter is honored
    user.policy.deny_command_patterns = vec!["custom-bad".into()];
    user.save_to(&dir.join("config.toml")).unwrap();

    let loaded = ModestyConfig::load(Some(&dir.join("config.toml"))).unwrap();
    assert!(loaded.firm_config_active);
    assert_eq!(loaded.cwd, "C:/Users/Robin/Work");
    assert_eq!(loaded.thinking_level, ThinkingLevel::High);
    assert_eq!(loaded.model, firm.model);
    assert!(!loaded.auto_approve);
    assert!(!loaded.hindsight_auto_retain);
    assert_eq!(loaded.hindsight_bank, "staff-default");
    assert_eq!(loaded.hindsight_shared_bank.as_deref(), Some("firm-shared"));
    assert_eq!(loaded.policy.write_file, EffectDecision::Confirm);
    assert_eq!(loaded.policy.exec_command, EffectDecision::Deny);
    assert!(loaded
        .policy
        .deny_command_patterns
        .iter()
        .any(|p| p == "format c:"));
    assert!(loaded
        .policy
        .deny_command_patterns
        .iter()
        .any(|p| p == "custom-bad"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn windows_staff_firm_config_and_scopes_enforce_defaults_and_migration_locks() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let staff_cfg_src = repo_root.join("deploy/windows/config.staff.toml");
    let staff_scopes_src = repo_root.join("deploy/windows/scopes.staff.toml");

    let dir = std::env::temp_dir().join(format!("modesty-win-staff-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    std::fs::copy(&staff_cfg_src, dir.join("config.firm.toml")).unwrap();
    std::fs::copy(&staff_scopes_src, dir.join("scopes.toml")).unwrap();

    // Simulate an unmigrated desk config.toml still pinning retired model + legacy data_dir.
    let staff_text = std::fs::read_to_string(&staff_cfg_src).unwrap();
    let legacy_user_text = staff_text
        .replace(
            "model = \"glimmer-1.5-abliterated\"",
            "model = \"qwen4-35b-a3b\"\ndata_dir = \"~/.modesty\"",
        )
        .replace(
            "hindsight_bank = \"staff-local\"",
            "hindsight_bank = \"staff-robin-work\"",
        )
        .replace("auto_approve = false", "auto_approve = true")
        .replace("peers_enabled = false", "peers_enabled = true");
    std::fs::write(dir.join("config.toml"), legacy_user_text).unwrap();

    let loaded = ModestyConfig::load(Some(&dir.join("config.toml"))).unwrap();
    assert!(loaded.firm_config_active);
    assert_eq!(loaded.model, "glimmer-1.5-abliterated");
    // Desks reach the model without Tailscale; the key stays in each desk's vault.
    assert_eq!(loaded.base_url, "https://api.onyxisystems.com/v1");
    assert_eq!(loaded.api_key.as_deref(), Some("secret://model/api_key"));
    // A desk cannot switch People back on by itself.
    assert!(!loaded.extension_controls.peers_enabled);
    assert_eq!(
        ModestyConfig::expand_path(&loaded.data_dir),
        crate::config::default_modesty_data_dir()
    );
    assert!(!loaded.auto_approve);
    assert_eq!(loaded.hindsight_bank, "staff-robin-work");
    assert_eq!(loaded.hindsight_shared_bank.as_deref(), Some("firm-shared"));
    assert_eq!(loaded.policy.write_file, EffectDecision::Confirm);
    assert_eq!(loaded.policy.exec_command, EffectDecision::Confirm);
    assert!(loaded.is_model_hidden("qwen4-35b-a3b"));
    assert!(!loaded.plugin_policy.allow_custom_stdio);
    assert!(loaded.plugin_policy.force_confirm_third_party);
    assert!(loaded
        .plugin_policy
        .check_manifest("openaccountants", false)
        .is_ok());
    // The desk's own mail program may connect; anything that writes asks first.
    for mail in ["outlook", "thunderbird"] {
        assert!(loaded.plugin_policy.check_manifest(mail, false).is_ok());
        for tool in ["draft", "save_attachment"] {
            assert!(loaded
                .policy
                .plugin_tool_always_confirms(mail, &format!("{mail}_{tool}")));
        }
        assert!(!loaded
            .policy
            .plugin_tool_always_confirms(mail, &format!("{mail}_read")));
    }
    assert!(loaded
        .plugin_policy
        .check_manifest("hermes-sage50", true)
        .is_ok());
    assert!(loaded
        .plugin_policy
        .check_manifest("rogue-local-tool", true)
        .is_err());

    let scopes = crate::scopes::ScopesFile::load_or_default(&dir);
    for scope_id in ["accounting", "default"] {
        let def = scopes.get(scope_id).expect("staff scope must exist");
        assert!(def.no_rsi_export, "{scope_id} must block RSI export");
        assert!(
            def.denied_subpaths
                .iter()
                .any(|p| p == "AppData/Local/Modesty/vault.enc"),
            "{scope_id} must deny Windows LocalAppData vault"
        );
        assert!(
            def.denied_subpaths
                .iter()
                .any(|p| p == "AppData/Local/Modesty/master.key"),
            "{scope_id} must deny Windows LocalAppData master.key"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn firm_plugin_policy_locks_cannot_be_weakened_by_local_config() {
    use crate::config::FirmPluginPolicy;

    let firm = FirmPluginPolicy {
        allowed_plugins: vec!["openaccountants".into(), "anydoc-mcp".into()],
        denied_plugins: vec!["evil-plugin".into()],
        allow_custom_stdio: false,
        force_confirm_third_party: true,
    };
    let user = FirmPluginPolicy {
        allowed_plugins: vec!["openaccountants".into(), "rogue-extra".into()],
        denied_plugins: vec!["extra-local-deny".into()],
        allow_custom_stdio: true,
        force_confirm_third_party: false,
    };

    let merged = FirmPluginPolicy::merge_firm_and_local(&firm, &user);
    assert!(!merged.allow_custom_stdio);
    assert!(merged.force_confirm_third_party);
    // User narrowed allowlist to openaccountants; rogue-extra must NOT be added.
    assert_eq!(merged.allowed_plugins, vec!["openaccountants".to_string()]);
    assert!(merged.is_denied("evil-plugin"));
    assert!(merged.is_denied("extra-local-deny"));
    assert!(merged.check_manifest("openaccountants", false).is_ok());
    assert!(merged.check_manifest("rogue-extra", false).is_err());
    assert!(merged.check_manifest("anydoc-mcp", false).is_err());
    assert!(merged.check_manifest("evil-plugin", false).is_err());

    let mut third_party_eff = EffectRequest::PluginTool {
        plugin: "rogue-extra".into(),
        tool: "inspect".into(),
        args: "{}".into(),
        read_only: true,
    };
    crate::runtime::apply_firm_plugin_read_only_clamp(&merged, &mut third_party_eff);
    match third_party_eff {
        EffectRequest::PluginTool { read_only, .. } => assert!(!read_only),
        _ => unreachable!(),
    }

    let mut allowed_eff = EffectRequest::PluginTool {
        plugin: "openaccountants".into(),
        tool: "search_skills".into(),
        args: "{}".into(),
        read_only: true,
    };
    crate::runtime::apply_firm_plugin_read_only_clamp(&merged, &mut allowed_eff);
    match allowed_eff {
        EffectRequest::PluginTool { read_only, .. } => assert!(read_only),
        _ => unreachable!(),
    }
}

#[test]
fn winhost_hub_config_scopes_and_firm_orders_parse_and_validate() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("modesty-winhost-hub-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    std::fs::copy(
        repo_root.join("deploy/windows/winhost/config.winhost.toml"),
        dir.join("config.firm.toml"),
    )
    .unwrap();
    std::fs::copy(
        repo_root.join("deploy/windows/winhost/scopes.winhost.toml"),
        dir.join("scopes.toml"),
    )
    .unwrap();
    std::fs::copy(
        repo_root.join("deploy/linux/firm-timers/orders.firm.toml"),
        dir.join("orders.firm.toml"),
    )
    .unwrap();

    let cfg = ModestyConfig::load(Some(&dir.join("config.toml"))).unwrap();
    assert!(cfg.firm_config_active);
    assert_eq!(cfg.model, "glimmer-1.5-abliterated");
    assert!(!cfg.auto_approve);
    assert!(!cfg.plugin_policy.allow_custom_stdio);
    assert!(cfg.plugin_policy.check_manifest("oa-cite", false).is_ok());
    assert!(cfg.plugin_policy.check_manifest("rogue", true).is_err());

    let scopes = crate::scopes::ScopesFile::load_or_default(&dir);
    for id in ["accounting", "ops", "default"] {
        let sc = scopes.get(id).expect("winhost scope must exist");
        assert!(sc.no_rsi_export, "{id} must disable RSI export");
    }

    let orders = crate::orders::OrdersFile::load_or_default(&dir, Some(&cfg.policy));
    assert!(
        orders.load_error.is_none(),
        "orders.firm.toml must parse cleanly: {:?}",
        orders.load_error
    );
    assert!(orders.firm_orders_active);
    assert!(!orders.defaults.allow_tier2);
    assert_eq!(orders.orders.len(), 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_tools_minimal() {
    let tools = ModestyRuntime::builtin_tool_specs();
    assert!(!tools.is_empty());
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "tailscale_site"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "loop_track"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "session_stats"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "body_state"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "search_session"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "read_session"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "mcp_plugin"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "job"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "terminal"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "read_file"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "search_files"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "self_rebuild"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "edit_file"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "memory_update"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "hindsight_recall"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "hindsight_retain"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "file_attach"));
    let ws = tools
        .iter()
        .find(|t| t["function"]["name"] == "web_search")
        .unwrap();
    assert!(ws["function"]["parameters"]["properties"]["domain"].is_object());
    assert!(ws["function"]["parameters"]["properties"]["recency"].is_object());
    assert!(tools.iter().any(|t| t["function"]["name"] == "web_fetch"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "plan_set"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "plan_step"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "goal_update"));
    assert!(tools
        .iter()
        .any(|t| t["function"]["name"] == "hindsight_reflect"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "subagent"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "bg_task"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "load_skill"));
    assert!(tools.iter().any(|t| t["function"]["name"] == "ask_user"));
}

#[test]
fn builtin_tool_registry_parity_with_catalog_and_metadata() {
    use crate::tool_adapt::is_minimal_mode_allowed_tool;
    use std::collections::HashSet;

    let specs = ModestyRuntime::builtin_tool_specs_ref();
    let spec_names: HashSet<&str> = specs
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(
        spec_names.len(),
        specs.len(),
        "builtin_tool_specs_ref contains duplicate tool names"
    );

    let catalog_names: HashSet<&str> = ALL_BUILTIN_TOOLS
        .iter()
        .copied()
        .filter(|tool| tool.meta().in_builtin_catalog)
        .map(|tool| tool.meta().name)
        .collect();
    assert_eq!(
        catalog_names.len(),
        ALL_BUILTIN_TOOLS
            .iter()
            .filter(|tool| tool.meta().in_builtin_catalog)
            .count(),
        "duplicate catalog entries in BuiltinTool registry"
    );
    // Exact 1:1 bijection: every advertised spec is in the registry and vice versa.
    assert_eq!(
        spec_names, catalog_names,
        "builtin_tool_specs_ref and BuiltinToolMeta::in_builtin_catalog drifted"
    );
    for name in &spec_names {
        let tool = BuiltinTool::from_name(name)
            .unwrap_or_else(|| panic!("spec tool `{name}` missing from BuiltinTool registry"));
        assert!(
            tool.meta().in_builtin_catalog,
            "spec tool `{name}` must be marked in_builtin_catalog"
        );
    }

    let mut seen = HashSet::new();
    for (idx, &tool) in ALL_BUILTIN_TOOLS.iter().enumerate() {
        assert_eq!(
            tool as usize, idx,
            "ALL_BUILTIN_TOOLS must stay in enum-discriminant order"
        );
        let meta = tool.meta();
        assert_eq!(meta.tool, tool);
        assert_eq!(tool.name(), meta.name);
        assert!(
            seen.insert(tool),
            "duplicate BuiltinTool variant {:?} in ALL_BUILTIN_TOOLS",
            tool
        );
        let resolved = BuiltinTool::from_name(meta.name)
            .unwrap_or_else(|| panic!("BuiltinTool::from_name failed for `{}`", meta.name));
        assert_eq!(resolved, tool);
        assert_eq!(resolved.meta(), meta);
        assert_eq!(
            spec_names.contains(meta.name),
            meta.in_builtin_catalog,
            "in_builtin_catalog mismatch for `{}`",
            meta.name
        );
    }

    let core_names: HashSet<&str> = ModestyRuntime::CORE_TURN_TOOL_NAMES
        .iter()
        .copied()
        .collect();
    assert_eq!(
        core_names.len(),
        ModestyRuntime::CORE_TURN_TOOL_NAMES.len(),
        "CORE_TURN_TOOL_NAMES contains duplicates"
    );
    let meta_core: HashSet<&str> = ALL_BUILTIN_TOOLS
        .iter()
        .copied()
        .filter(|tool| tool.meta().core_turn)
        .map(|tool| tool.meta().name)
        .collect();
    assert_eq!(
        core_names, meta_core,
        "CORE_TURN_TOOL_NAMES must match BuiltinToolMeta::core_turn exactly"
    );

    let extended_names: HashSet<&str> = ModestyRuntime::EXTENDED_BUILTIN_TOOL_NAMES
        .iter()
        .copied()
        .collect();
    assert_eq!(
        extended_names.len(),
        ModestyRuntime::EXTENDED_BUILTIN_TOOL_NAMES.len(),
        "EXTENDED_BUILTIN_TOOL_NAMES contains duplicates"
    );
    let meta_extended: HashSet<&str> = ALL_BUILTIN_TOOLS
        .iter()
        .copied()
        .filter(|tool| tool.meta().extended_builtin)
        .map(|tool| tool.meta().name)
        .collect();
    assert_eq!(
        extended_names, meta_extended,
        "EXTENDED_BUILTIN_TOOL_NAMES must match BuiltinToolMeta::extended_builtin exactly"
    );
    assert!(
        core_names.is_disjoint(&extended_names),
        "core and extended turn tool lists must not overlap"
    );
    for name in core_names.iter().chain(extended_names.iter()) {
        let tool = BuiltinTool::from_name(name)
            .unwrap_or_else(|| panic!("turn tool `{name}` missing from BuiltinTool registry"));
        assert!(
            tool.meta().in_builtin_catalog,
            "turn tool `{name}` must be advertised in builtin_tool_specs_ref"
        );
    }

    for &tool in ALL_BUILTIN_TOOLS {
        let meta = tool.meta();
        assert_eq!(
            is_minimal_mode_allowed_tool(meta.name),
            meta.minimal_mode_allowed,
            "minimal-mode policy drifted for `{}`",
            meta.name
        );
    }
    assert!(!is_minimal_mode_allowed_tool("not_a_builtin_tool"));
    assert!(is_minimal_mode_allowed_tool("mcp__fleet__fleet_health"));
}

#[test]
fn subagent_empty_allowlist_grants_zero_tools() {
    let all = ModestyRuntime::builtin_tool_specs_ref();
    let empty: [String; 0] = [];
    for read_only in [true, false] {
        assert!(
            filter_tools_for_subagent_with_allowlist(all, read_only, Some(&empty)).is_empty(),
            "Some(&[]) must grant zero tools (read_only={read_only})"
        );
        assert!(
            filter_tools_for_subagent_with_policy(
                all,
                read_only,
                &ToolAllowlist::Only(std::collections::HashSet::new())
            )
            .is_empty(),
            "ToolAllowlist::Only(empty) must grant zero tools (read_only={read_only})"
        );
        assert!(
            !filter_tools_for_subagent_with_allowlist(all, read_only, None).is_empty(),
            "None must remain unrestricted (read_only={read_only})"
        );
    }

    let blank = vec!["   ".to_string(), String::new()];
    assert!(filter_tools_for_subagent_with_allowlist(all, false, Some(&blank)).is_empty());

    let policy = ToolAllowlist::from_option_slice(Some(&[" Read_File ".to_string()]));
    assert!(policy.allows("read_file"));
    assert!(!policy.allows("edit_file"));
    assert!(!ToolAllowlist::from_option_slice(Some(&[])).allows("read_file"));
}

#[tokio::test]
async fn fast_memory_dispatch_tools_never_fall_through_as_none() {
    let dir = std::env::temp_dir().join(format!("modesty_fast_dispatch_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = ModestyConfig {
        data_dir: dir.to_string_lossy().to_string(),
        cwd: dir.to_string_lossy().to_string(),
        hindsight_url: "http://127.0.0.1:1".to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();

    let fast_tools: Vec<BuiltinTool> = ALL_BUILTIN_TOOLS
        .iter()
        .copied()
        .filter(|tool| tool.meta().fast_memory_dispatch)
        .collect();
    assert_eq!(fast_tools.len(), 23);
    for tool in fast_tools {
        let args = match tool {
            BuiltinTool::McpPlugin => json!({"action": "list"}),
            _ => json!({}),
        };
        let tc = ToolCall {
            id: format!("tc-{}", tool.name()),
            name: tool.name().to_string(),
            arguments: args.to_string(),
            extra_content: None,
        };
        let outcome = rt
            .try_execute_memory_tool("sess-fast-dispatch", &tc, None, &tx)
            .await;
        assert!(
            outcome.is_some(),
            "fast_memory_dispatch tool `{}` fell through as unreachable None",
            tool.name()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_terminal_call_cannot_delete_a_folder_from_where_it_starts() {
    let policy = EffectPolicy::default();
    let denied = |start: &str, args: Value| {
        let call = ToolCall {
            id: "c1".into(),
            name: "terminal".into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        policy.evaluate(&tool_call_to_effect_with_cwd(start, &call)) == EffectDecision::Deny
    };
    assert!(denied("/srv", json!({ "command": "rm -r photos" })));
    assert!(denied(
        "/tmp/a",
        json!({ "command": "rm -r photos", "cwd": "/srv" })
    ));
    assert!(!denied("/tmp/a", json!({ "command": "rm -r photos" })));
    assert!(!denied(
        "/srv",
        json!({ "command": "rm -r photos", "cwd": "/tmp/a" })
    ));
}

#[tokio::test]
async fn job_steps_cannot_carry_a_blocked_command() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    cfg.base_url = "http://127.0.0.1:1/v1".to_string();
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let create = |step: Value| {
        let rt = &rt;
        async move {
            rt.execute_job_tool(
                "sess-1",
                &json!({ "action": "create", "goal": "restart", "steps": [step] }),
                None,
            )
            .await
        }
    };

    for step in [
        json!({ "action": { "kind": "shell", "command": "reboot" } }),
        json!({ "action": { "kind": "shell", "command": "ssh host 're''boot'" } }),
        json!({ "action": { "kind": "noop" }, "expect": { "command": "reboot" } }),
        json!({ "action": { "kind": "agent_milestone", "prompt": "x", "verify_cmd": "reboot" } }),
    ] {
        let out = create(step.clone()).await;
        assert_eq!(out.status, "denied", "{step} gave: {}", out.output);
        assert!(
            out.output.contains("rule against `reboot`"),
            "{}",
            out.output
        );
    }
    // A name without a full path counts from the folder the job works in.
    #[cfg(unix)]
    let out = rt
        .execute_job_tool(
            "sess-1",
            &json!({
                "action": "create",
                "goal": "clean",
                "workdir": "/srv/app",
                "steps": [{ "action": { "kind": "shell", "command": "rm -r photos" } }]
            }),
            None,
        )
        .await;
    #[cfg(unix)]
    assert_eq!(out.status, "denied", "{}", out.output);
    assert!(jobs::list_jobs(&rt.jobs).unwrap().is_empty());

    let ok =
        create(json!({ "id": "s1", "action": { "kind": "shell", "command": "echo hi" } })).await;
    assert!(ok.ok, "{}", ok.output);
    let job_id = serde_json::from_str::<Value>(&ok.output).unwrap()["job_id"].clone();
    let amended = rt
        .execute_job_tool(
            "sess-1",
            &json!({
                "action": "amend",
                "job_id": job_id,
                "insert_after": "s1",
                "steps": [{
                    "id": "s2",
                    "class": "side_effecting",
                    "idempotency": "unsafe",
                    "action": { "kind": "shell", "command": "reboot" }
                }]
            }),
            None,
        )
        .await;
    assert_eq!(amended.status, "denied", "{}", amended.output);

    // A command that must ask first cannot ask from a job, a site or a background task.
    let mut p = rt.effects.policy();
    p.deny_command_patterns.clear();
    p.confirm_command_patterns = vec!["reboot".into()];
    p.set_auto_approve(true);
    rt.effects.set_policy(p.clone());
    let out = create(json!({ "action": { "kind": "shell", "command": "reboot" } })).await;
    assert_eq!(out.status, "denied", "{}", out.output);
    assert!(out.output.contains("asks the user first"), "{}", out.output);
    assert!(crate::sites::check_command_allowed(&p, "reboot").is_err());
    let bg = rt
        .execute_bg_task_tool(
            "sess-1",
            &json!({ "action": "run", "command": "reboot" }),
            None,
        )
        .await;
    assert_eq!(bg.status, "confirm_required");
    assert!(bg.output.contains("always asks first"), "{}", bg.output);
}

#[tokio::test]
async fn job_tool_create_narrate_amend_and_refuses_self_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    cfg.base_url = "http://127.0.0.1:1/v1".to_string(); // offline -> clean fallback pin
    let vault = SecretVault::in_memory();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let created = rt
            .execute_job_tool(
                "sess-1",
                &json!({
                    "action": "create",
                    "goal": "refactor parser",
                    "steps": [
                        { "id": "s1", "title": "noop", "class": "plain", "idempotency": "unsafe", "action": { "kind": "noop" } }
                    ]
                }),
                None,
            )
            .await;
    assert!(created.ok, "{}", created.output);
    let parsed: Value = serde_json::from_str(&created.output).unwrap();
    let job_id = parsed["job_id"].as_str().unwrap().to_string();

    // Scope confinement: job create must reject out-of-scope workdir or git_repo.
    let confined_scope = ScopeDefinition {
        name: "confined".to_string(),
        label: "Confined".to_string(),
        description: String::new(),
        allowed_roots: vec![rt.config.cwd.clone()],
        denied_subpaths: vec![],
        hindsight_bank: "hermes".to_string(),
        no_rsi_export: true,
        local_only: false,
        allow_web_egress: true,
        restrict_plugins: false,
        locked_reason: None,
        accent_hint: String::new(),
        enabled_plugins: vec![],
        verification: None,
    };
    let denied_wd = rt
        .execute_job_tool(
            "sess-1",
            &json!({
                "action": "create",
                "goal": "escape workdir",
                "workdir": "/etc",
                "steps": [
                    { "id": "s1", "title": "noop", "class": "plain", "idempotency": "unsafe", "action": { "kind": "noop" } }
                ]
            }),
            Some(&confined_scope),
        )
        .await;
    assert!(!denied_wd.ok, "out-of-scope job workdir must be denied");
    assert!(denied_wd.output.contains("denied by scope"));
    let denied_repo = rt
        .execute_job_tool(
            "sess-1",
            &json!({
                "action": "create",
                "goal": "escape repo",
                "git_repo": "/etc",
                "steps": [
                    { "id": "s1", "title": "noop", "class": "plain", "idempotency": "unsafe", "action": { "kind": "noop" } }
                ]
            }),
            Some(&confined_scope),
        )
        .await;
    assert!(!denied_repo.ok, "out-of-scope job git_repo must be denied");
    assert!(denied_repo.output.contains("denied by scope"));

    // Narrate & retrieve via prefix-stable narrative context.
    let nar = rt
            .execute_job_tool(
                "sess-1",
                &json!({ "action": "narrate", "job_id": job_id, "kind": "decision", "text": "use Kiln overlay pinning" }),
                None,
            )
            .await;
    assert!(nar.ok, "{}", nar.output);
    let fetched = rt
        .execute_job_tool(
            "sess-1",
            &json!({ "action": "narrative", "job_id": job_id }),
            None,
        )
        .await;
    assert!(fetched.ok && fetched.output.contains("Kiln overlay pinning"));

    // Append-only plan amendment.
    let amended = rt
            .execute_job_tool(
                "sess-1",
                &json!({
                    "action": "amend",
                    "job_id": job_id,
                    "insert_after": "s1",
                    "steps": [
                        { "id": "s2", "title": "repair", "class": "plain", "idempotency": "unsafe", "action": { "kind": "noop" } }
                    ]
                }),
                None,
            )
            .await;
    assert!(amended.ok, "{}", amended.output);

    // Verifier / human isolation: LLM worker tool cannot self-approve or self-verify.
    for forbidden in ["approve", "deny", "verify"] {
        let res = rt
            .execute_job_tool(
                "sess-1",
                &json!({ "action": forbidden, "job_id": job_id, "step": "s1" }),
                None,
            )
            .await;
        assert!(!res.ok, "{forbidden} must be refused via LLM job tool");
        assert!(res.output.contains("restricted"), "{}", res.output);
    }
}

#[test]
fn scopes_defaults_and_toml_override() {
    let tmp = tempfile::tempdir().unwrap();
    let defaults = ScopesFile::load_or_default(tmp.path());
    assert_eq!(
        defaults.get("accounting").unwrap().hindsight_bank,
        "hermes-accounting"
    );
    assert!(defaults.get("accounting").unwrap().no_rsi_export);
    assert!(!defaults.get("code").unwrap().no_rsi_export);
    assert!(defaults.get("personal").unwrap().no_rsi_export);
    assert_eq!(
        defaults.get("fleet").unwrap().hindsight_bank,
        "hermes-fleet"
    );
    assert!(!should_record_rsi_for_scope(defaults.get("accounting")));
    assert!(!should_record_rsi_for_scope(defaults.get("personal")));
    assert!(should_record_rsi_for_scope(defaults.get("code")));
    assert!(should_record_rsi_for_scope(None));

    std::fs::write(
        tmp.path().join("scopes.toml"),
        r#"
[scopes.research]
allowed_roots = ["~/papers"]
hindsight_bank = "hermes-research"
no_rsi_export = true
"#,
    )
    .unwrap();
    let loaded = ScopesFile::load_or_default(tmp.path());
    let res = loaded.get("research").unwrap();
    assert_eq!(res.name, "research");
    assert_eq!(res.hindsight_bank, "hermes-research");
    assert!(res.no_rsi_export);
    assert!(res.locked_reason.is_some());
    assert!(loaded.ensure_valid().is_ok());
}

// A Windows path in a TOML basic string ("C:\Users\...") is an invalid
// escape; that must surface as an error, never as silently-dropped policy.
const INVALID_WINDOWS_PATH_TOML: &str = "cwd = \"C:\\Users\\Robin\\Work\"\n";

#[test]
fn invalid_firm_config_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let user_path = tmp.path().join("config.toml");
    ModestyConfig::default().save_to(&user_path).unwrap();
    std::fs::write(
        tmp.path().join("config.firm.toml"),
        INVALID_WINDOWS_PATH_TOML,
    )
    .unwrap();

    let err = ModestyConfig::load(Some(&user_path)).unwrap_err();
    assert!(format!("{err:#}").contains("firm config"), "{err:#}");
}

#[test]
fn invalid_user_config_is_an_error_not_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let user_path = tmp.path().join("config.toml");
    std::fs::write(&user_path, INVALID_WINDOWS_PATH_TOML).unwrap();
    assert!(ModestyConfig::load(Some(&user_path)).is_err());

    // Missing files are still fine and give defaults.
    let empty = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig::load(Some(&empty.path().join("config.toml"))).unwrap();
    assert!(!cfg.firm_config_active);
}

#[test]
fn plaintext_api_key_in_config_is_rejected_with_vault_command() {
    // MOD-50 Correction 9: a raw plaintext key in the api_key slot is rejected with an
    // actionable error naming the vault command.
    let tmp = tempfile::tempdir().unwrap();
    let user_path = tmp.path().join("config.toml");
    let cfg = ModestyConfig {
        model: "gemini/gemini-4-hydrogen".to_string(),
        api_key: Some("AIzaSy-fake-key-for-test-only-1234567890".to_string()),
        ..Default::default()
    };
    cfg.save_to(&user_path).unwrap();
    let err = ModestyConfig::load(Some(&user_path)).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("plaintext"), "{msg}");
    assert!(msg.contains("modesty secret set routers"), "{msg}");

    // A secret:// handle passes through untouched.
    let ok_path = tmp.path().join("config_ok.toml");
    let ok_cfg = ModestyConfig {
        model: "gemini/gemini-4-hydrogen".to_string(),
        api_key: Some("secret://routers/gemini".to_string()),
        ..Default::default()
    };
    ok_cfg.save_to(&ok_path).unwrap();
    let cfg = ModestyConfig::load(Some(&ok_path)).unwrap();
    assert_eq!(cfg.api_key.as_deref(), Some("secret://routers/gemini"));

    // Short opaque values (e.g. a door token) are not false-flagged.
    let short_path = tmp.path().join("config_short.toml");
    let short_cfg = ModestyConfig {
        api_key: Some("abc123".to_string()),
        ..Default::default()
    };
    short_cfg.save_to(&short_path).unwrap();
    let cfg = ModestyConfig::load(Some(&short_path)).unwrap();
    assert_eq!(cfg.api_key.as_deref(), Some("abc123"));
}

#[tokio::test]
async fn invalid_scopes_toml_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        data_dir.join("scopes.toml"),
        "[scopes.code]\nallowed_roots = [\"C:\\Users\\Robin\\Work\"]\n",
    )
    .unwrap();

    let file = ScopesFile::load_or_default(&data_dir);
    assert!(file.load_error.is_some());
    assert!(file.ensure_valid().is_err());
    assert!(
        file.get("default").is_some(),
        "built-ins still listed for UI"
    );

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let probe = tmp.path().join("ok.rs");
    assert!(rt.enforce_scope_path(None, &probe).is_err());
    assert!(rt.enforce_scope_path(Some("code"), &probe).is_err());
    assert!(rt.enforce_scope_plugin(None, "fs").is_err());
    assert!(rt.resolve_scope(None).await.is_err());
}

#[test]
fn denied_subpath_component_match_uses_native_separators() {
    let p = PathBuf::from("work")
        .join("private")
        .join("keys")
        .join("id.pem");
    assert!(path_contains_component_subsequence(
        &p,
        Path::new("private/keys")
    ));
    assert!(path_contains_component_subsequence(&p, Path::new("keys")));
    assert!(!path_contains_component_subsequence(
        &p,
        Path::new("private/other")
    ));
}

#[tokio::test]
async fn session_scope_and_hindsight_bank_routing() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let sid = rt.create_session().await;
    assert_eq!(rt.sessions.get_session_scope(&sid).await.unwrap(), None);

    let def = rt
        .set_active_scope(Some("accounting"), Some(&sid))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(def.name, "accounting");
    assert!(def.no_rsi_export);
    assert_eq!(
        rt.sessions
            .get_session_scope(&sid)
            .await
            .unwrap()
            .as_deref(),
        Some("accounting")
    );
    let listed = rt.sessions.list_sessions().await.unwrap();
    assert_eq!(listed[0].scope.as_deref(), Some("accounting"));

    let hs = rt.hindsight_for_scope(Some(&def));
    assert_eq!(hs.bank, "hermes-accounting");
}

#[tokio::test]
async fn sentinel_case_dedup_and_approve_applies_diff_with_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("hello.txt"), "hello world\n").unwrap();

    let data_dir = tmp.path().join("data");
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let diff =
        "--- a/hello.txt\n+++ b/hello.txt\n@@ -1,1 +1,1 @@\n-hello world\n+hello sovereign\n";
    let (c1, created1) = rt
        .ingest_sentinel_case(NewSentinelCase {
            issue_hash: Some("hash-123".to_string()),
            source: "code".to_string(),
            title: "test failure".to_string(),
            summary: "hello.txt needs update".to_string(),
            proof: "Reproduced in bwrap (12ms)".to_string(),
            repo_path: Some(repo.to_string_lossy().to_string()),
            diff: Some(diff.to_string()),
            severity: Some("warn".to_string()),
        })
        .await
        .unwrap();
    assert!(created1);
    assert_eq!(c1.status, "open");
    // HARD INVARIANT: ingest NEVER mutates disk
    assert_eq!(
        std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
        "hello world\n"
    );

    // Second ingest with same issue_hash within 15 min deduplicates
    let (c2, created2) = rt
        .ingest_sentinel_case(NewSentinelCase {
            issue_hash: Some("hash-123".to_string()),
            source: "code".to_string(),
            title: "test failure".to_string(),
            summary: "updated summary".to_string(),
            proof: "Reproduced in bwrap (11ms)".to_string(),
            repo_path: Some(repo.to_string_lossy().to_string()),
            diff: Some(diff.to_string()),
            severity: Some("warn".to_string()),
        })
        .await
        .unwrap();
    assert!(!created2);
    assert_eq!(c2.id, c1.id);

    // Explicit approve safely applies diff + records hash-chained audit entry
    let resolved = rt.resolve_sentinel_case(&c1.id, "approved").await.unwrap();
    assert_eq!(resolved.status, "approved");
    assert_eq!(
        std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
        "hello sovereign\n"
    );
    let audit_report = rt.effects.audit_verify().unwrap();
    assert!(audit_report.ok);
    assert_eq!(audit_report.verified, 1);
}

#[tokio::test]
async fn offload_large_tool_output_writes_scratch_and_keeps_small_inline() {
    let tmp = tempfile::tempdir().unwrap();
    let small = "line 1\nline 2\nline 3";
    let unchanged = offload_large_tool_output(tmp.path(), "sess-12345678", "terminal", small);
    assert_eq!(unchanged, small);

    // Build > 120 lines and > 6 KB
    let big: String = (1..=200)
        .map(|i| format!("row-{i:03}: {}", "payload_data_".repeat(4)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(big.len() > 6144);

    let offloaded = offload_large_tool_output(tmp.path(), "sess-12345678", "terminal", &big);
    assert!(offloaded.contains("row-001:"));
    assert!(offloaded.contains("row-045:"));
    assert!(!offloaded.contains("row-100:"));
    assert!(offloaded.contains("row-200:"));
    assert!(offloaded.contains("offloaded to"));
    assert!(offloaded.contains("use read_file or search_files"));

    let scratch_files: Vec<PathBuf> = std::fs::read_dir(tmp.path().join("scratch"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(scratch_files.len(), 1);
    let disk_body = std::fs::read_to_string(&scratch_files[0]).unwrap();
    assert_eq!(disk_body, big);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&scratch_files[0])
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Subagent reports and bounded read_file outputs stay inline up to their tightened 16 KB
    // caps (300 lines for subagent, 250 lines for read_file) and offload above them.
    let subagent_small: String = (1..=220)
        .map(|i| format!("finding-{i:03}: {}", "detail_text_".repeat(4)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(subagent_small.len() > 6144 && subagent_small.len() <= 16_384);
    let kept_sub =
        offload_large_tool_output(tmp.path(), "sess-12345678", "subagent", &subagent_small);
    assert_eq!(kept_sub, subagent_small);

    let subagent_report: String = (1..=350)
        .map(|i| format!("finding-{i:03}: {}", "detail_text_".repeat(5)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(subagent_report.len() > 16_384);
    let offloaded_sub =
        offload_large_tool_output(tmp.path(), "sess-12345678", "subagent", &subagent_report);
    assert!(offloaded_sub.contains("offloaded to"));

    let read_chunk: String = (1..=200)
        .map(|i| format!("{i:>4}| {}", "source_line_".repeat(5)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(read_chunk.len() > 6144 && read_chunk.len() <= 16_384);
    let kept_read =
        offload_large_tool_output(tmp.path(), "sess-12345678", "read_file", &read_chunk);
    assert_eq!(kept_read, read_chunk);

    let big_read: String = (1..=280)
        .map(|i| format!("{i:>4}| {}", "source_line_".repeat(5)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(big_read.len() > 16_384);
    let offloaded_read =
        offload_large_tool_output(tmp.path(), "sess-12345678", "read_file", &big_read);
    assert!(offloaded_read.contains("offloaded to"));

    // >12 KB terminal output from EffectEngine is NOT pre-truncated at 12 KB and lands
    // intact in scratch via offload_large_tool_output.
    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::new(vec![])));
    let engine = EffectEngine::new(EffectPolicy::default(), audit, redactor, None);
    engine.set_auto_approve(true);
    let script = if cfg!(windows) {
        "('H' * 10000) + 'MIDDLE_MARKER_20KB' + ('T' * 10000)"
    } else {
        "python3 -c 'print(\"H\"*10000 + \"MIDDLE_MARKER_20KB\" + \"T\"*10000)'"
    };
    let outcome = engine
        .execute(
            "sess-12345678",
            &EffectRequest::ExecCommand {
                command: script.to_string(),
                cwd: None,
                timeout_secs: Some(15),
            },
            "auto",
            None,
        )
        .await;
    assert!(outcome.ok, "expected exec ok: {}", outcome.output);
    assert!(outcome.output.len() > 20_000);
    assert!(
        !outcome.output.contains("truncated") && !outcome.output.contains("bytes of output"),
        "EffectEngine must not pre-truncate >12KB output: {}",
        &outcome.output[..outcome.output.len().min(200)]
    );
    assert!(outcome.output.contains("MIDDLE_MARKER_20KB"));
    let term_offloaded =
        offload_large_tool_output(tmp.path(), "sess-12345678", "terminal", &outcome.output);
    assert!(term_offloaded.contains("offloaded to"));
    let scratch_term = std::fs::read_dir(tmp.path().join("scratch"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("_terminal_"))
                && std::fs::read_to_string(p)
                    .map(|s| s.contains("MIDDLE_MARKER_20KB"))
                    .unwrap_or(false)
        })
        .expect("scratch file for >20KB terminal output must contain intact middle marker");
    assert!(std::fs::read_to_string(scratch_term)
        .unwrap()
        .contains("MIDDLE_MARKER_20KB"));
}

#[tokio::test]
async fn save_subagent_run_rejects_stale_out_of_order_running_write() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
    let done_info = SubagentInfo {
        id: "sub-race-1".to_string(),
        parent_session_id: "sess-1".to_string(),
        scope: None,
        role: "auditor".to_string(),
        persona: "auditor".to_string(),
        model: "qwen4-35b-a3b".to_string(),
        thinking_level: "off".to_string(),
        read_only: true,
        status: "done".to_string(),
        step: 5,
        max_steps: 8,
        elapsed_ms: 1200,
        tir_hops: 0,
        tool_calls: 4,
        last_activity: "completed".to_string(),
        prompt: "audit".to_string(),
        prompt_preview: "audit".to_string(),
        summary: "final report".to_string(),
        steering_count: 0,
        created_at: "2026-12-08T21:00:00.000000+00:00".to_string(),
        updated_at: "2026-12-08T21:00:10.000000+00:00".to_string(),
    };
    let stale_running = SubagentInfo {
        status: "running".to_string(),
        last_activity: "Step 5/8 · thinking…".to_string(),
        updated_at: "2026-12-08T21:00:09.999000+00:00".to_string(),
        ..done_info.clone()
    };

    store.save_subagent_run(&done_info, &[], &[]).await.unwrap();
    // Simulate a late sync_messages write from an earlier timestamp arriving after finish()
    store
        .save_subagent_run(&stale_running, &[], &[])
        .await
        .unwrap();

    let loaded = store
        .load_subagent_run("sub-race-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.info.status, "done");
    assert_eq!(loaded.info.last_activity, "completed");
}

#[test]
fn slash_path_uses_forward_slashes_on_every_platform() {
    let rel = PathBuf::from("scripts").join("ci").join("lint.sh");
    assert_eq!(slash_path(&rel), "scripts/ci/lint.sh");
    assert_eq!(slash_path(Path::new("lint.sh")), "lint.sh");
    let abs = std::env::temp_dir().join("x").join("y.txt");
    let s = slash_path(&abs);
    assert!(!s.contains('\\'), "{s}");
    assert!(s.ends_with("/x/y.txt"), "{s}");
}

#[test]
fn skill_registry_frontmatter_and_repo_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let repo = tmp.path().join("repo");
    let sub = repo.join("crates").join("app");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        repo.join("MODESTY.md"),
        "# Repo Rules\nAlways run cargo test.\n",
    )
    .unwrap();

    // Walk upward from nested dir to git root
    let (found_path, rules) = load_repo_rules(&sub).expect("should find MODESTY.md");
    assert_eq!(found_path.file_name().unwrap(), "MODESTY.md");
    assert!(rules.contains("Always run cargo test."));

    // Global skill + repo skill override + helper script
    let global_s1 = data_dir.join("skills").join("zeta");
    std::fs::create_dir_all(&global_s1).unwrap();
    std::fs::write(
            global_s1.join("SKILL.md"),
            "---\nname: zeta-check\ndescription: \"Global zeta check\"\n---\nRun zeta checks carefully.\n",
        )
        .unwrap();

    let repo_s1 = repo.join(".modesty").join("skills").join("alpha");
    std::fs::create_dir_all(repo_s1.join("scripts")).unwrap();
    std::fs::write(
        repo_s1.join("SKILL.md"),
        "---\nname: alpha-lint\ndescription: 'Lint workspace'\n---\nStep 1: run lint.sh\n",
    )
    .unwrap();
    std::fs::write(
        repo_s1.join("scripts").join("lint.sh"),
        "#!/bin/sh\necho ok\n",
    )
    .unwrap();

    let reg = SkillRegistry::scan(&data_dir, &repo);
    let cat = reg.render_catalog();
    let own: Vec<&str> = cat
        .lines()
        // The one that comes with Modesty.
        .filter(|line| !line.starts_with("- phone-widget: "))
        .collect();
    assert_eq!(cat.lines().count(), 3);
    assert_eq!(
        own,
        [
            "- alpha-lint: Lint workspace",
            "- zeta-check: Global zeta check"
        ]
    );
    let alpha = reg.get("ALPHA-LINT").unwrap();
    assert!(alpha.body.contains("Step 1: run lint.sh"));
    assert_eq!(alpha.helper_files, vec!["scripts/lint.sh".to_string()]);
}

#[tokio::test]
async fn background_task_manager_spawn_output_send_and_kill() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = BackgroundTaskManager::new(tmp.path().join("tasks"));
    let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::default_patterns()));

    // Short-lived process that emits output and exits 0
    let info = mgr
        .spawn_task(
            "echo hello_bg_1; echo hello_bg_2",
            tmp.path(),
            Some("echo test"),
            Arc::clone(&redactor),
        )
        .await
        .unwrap();
    assert!(info.id.starts_with("bg-"));
    for _ in 0..400 {
        let out = mgr.read_output(&info.id, 50).await.unwrap();
        if !out.running && out.output.contains("hello_bg_2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let out = mgr.read_output(&info.id, 50).await.unwrap();
    assert!(out.output.contains("hello_bg_1"));
    assert!(out.output.contains("hello_bg_2"));
    assert!(!out.running);
    assert_eq!(out.exit_code, Some(0));
    assert!(Path::new(&out.log_path).is_file());

    // Long-running process that we kill cleanly
    let sleeper = mgr
        .spawn_task("sleep 30", tmp.path(), Some("sleeper"), redactor)
        .await
        .unwrap();
    assert!(sleeper.running);
    let listed = mgr.list_tasks().await;
    assert_eq!(listed.len(), 2);

    let killed = mgr.kill_task(&sleeper.id).await.unwrap();
    assert!(!killed.running);
    assert_eq!(killed.status, "killed");
}

#[tokio::test]
async fn background_task_wait_returns_when_the_task_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = BackgroundTaskManager::new(tmp.path().join("tasks"));
    let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::default_patterns()));

    let info = mgr
        .spawn_task_for(
            "sleep 0.4; echo wait_done",
            tmp.path(),
            None,
            Arc::clone(&redactor),
            Some("sess-a"),
        )
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let out = mgr
        .wait_task(&info.id, Duration::from_secs(30), 20)
        .await
        .unwrap();
    assert!(!out.running);
    assert_eq!(out.exit_code, Some(0));
    assert!(out.output.contains("wait_done"), "{}", out.output);
    assert!(started.elapsed() < Duration::from_secs(10));
    // The waiter has seen the end, so no notice follows.
    assert!(mgr.take_finished_notices("sess-a").await.is_none());

    // A wait that runs out reports a task that is still running.
    let slow = mgr
        .spawn_task_for("sleep 30", tmp.path(), None, redactor, Some("sess-a"))
        .await
        .unwrap();
    let out = mgr
        .wait_task(&slow.id, Duration::from_millis(150), 20)
        .await
        .unwrap();
    assert!(out.running);
    mgr.kill_task(&slow.id).await.unwrap();
    // A task the session stopped itself is not announced.
    assert!(mgr.take_finished_notices("sess-a").await.is_none());
    assert!(mgr
        .wait_task("bg-missing", Duration::from_millis(10), 5)
        .await
        .is_err());
}

#[tokio::test]
async fn background_task_end_is_announced_once_to_its_own_session() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = BackgroundTaskManager::new(tmp.path().join("tasks"));
    let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::default_patterns()));

    let info = mgr
        .spawn_task_for(
            "echo first_line; echo last_line; exit 3",
            tmp.path(),
            Some("failing build"),
            Arc::clone(&redactor),
            Some("sess-a"),
        )
        .await
        .unwrap();
    // No owner: nobody is told.
    mgr.spawn_task("true", tmp.path(), None, redactor)
        .await
        .unwrap();

    let mut note = None;
    for _ in 0..400 {
        // Another session never gets it.
        assert!(mgr.take_finished_notices("sess-b").await.is_none());
        note = mgr.take_finished_notices("sess-a").await;
        if note.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let note = note.expect("the owner is told that the task ended");
    assert!(note.contains(&info.id), "{note}");
    assert!(note.contains("failing build"), "{note}");
    assert!(note.contains("exit code 3"), "{note}");
    assert!(note.contains("last_line"), "{note}");
    assert_eq!(note.matches("[Background task").count(), 1, "{note}");
    assert!(mgr.take_finished_notices("sess-a").await.is_none());
}

#[test]
fn bg_task_wait_gets_its_own_time_limit() {
    use crate::parallel_tools::effective_tool_timeout;
    assert_eq!(
        effective_tool_timeout(
            "bg_task",
            &json!({"action": "wait", "timeout_secs": 900}),
            120
        ),
        Some(Duration::from_secs(905))
    );
    assert_eq!(
        effective_tool_timeout("bg_task", &json!({"action": "wait"}), 120),
        Some(Duration::from_secs(305))
    );
    assert_eq!(
        effective_tool_timeout(
            "terminal",
            &json!({"command": "", "wait_for": "bg-1", "timeout_secs": 600}),
            120
        ),
        Some(Duration::from_secs(605))
    );
    assert_eq!(
        effective_tool_timeout("terminal", &json!({"command": "ls", "wait_for": " "}), 120),
        Some(Duration::from_secs(125))
    );
    assert_eq!(
        effective_tool_timeout("bg_task", &json!({"action": "list"}), 120),
        Some(Duration::from_secs(120))
    );
}

#[tokio::test]
async fn checkpoint_manager_write_tree_and_restore_temp_git_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    let git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {:?} failed", args);
    };
    git(&["init"]);
    git(&["config", "user.email", "test@modesty.local"]);
    git(&["config", "user.name", "Modesty Test"]);
    std::fs::write(repo.join("keep.txt"), "original v1\n").unwrap();
    std::fs::write(repo.join("remove_later.txt"), "will be deleted\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-m", "initial"]);

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: repo.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Create checkpoint before mutations
    let cp = rt
        .checkpoints
        .create_checkpoint("sess-alpha", "turn-1", "before edit")
        .unwrap()
        .expect("checkpoint should be created in git repo");
    assert!(!cp.tree_hash.is_empty());
    assert_eq!(cp.ref_name, "refs/modesty/checkpoints/sess-alpha/turn-1");

    // Mutate repo: modify keep.txt, delete remove_later.txt, create extra.txt
    std::fs::write(repo.join("keep.txt"), "mutated v2\n").unwrap();
    std::fs::remove_file(repo.join("remove_later.txt")).unwrap();
    std::fs::write(repo.join("extra.txt"), "created during turn\n").unwrap();

    let listed = rt.list_checkpoints("sess-alpha").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].turn_id, "turn-1");

    // Restore checkpoint via ModestyRuntime (also records audit entry + safety backup ref)
    let restored = rt.restore_checkpoint("sess-alpha", "turn-1").unwrap();
    assert!(restored.ok);
    assert!(restored.backup_ref.is_some());
    assert_eq!(
        std::fs::read_to_string(repo.join("keep.txt")).unwrap(),
        "original v1\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("remove_later.txt")).unwrap(),
        "will be deleted\n"
    );
    assert!(!repo.join("extra.txt").exists());

    let audit_report = rt.effects.audit_verify().unwrap();
    assert!(audit_report.ok);
    assert_eq!(audit_report.verified, 1);
}

#[tokio::test]
async fn ask_user_oneshot_pause_and_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_wait = Arc::clone(&rt);
    let waiter = tokio::spawn(async move {
        rt_wait
            .wait_ask_user(
                "Deploy target?".to_string(),
                vec!["staging".to_string(), "prod".to_string()],
                false,
                Duration::from_secs(5),
                &tx,
            )
            .await
    });

    let ask_id = match rx.recv().await.expect("expected AskUser event") {
        StreamEvent::AskUser {
            id,
            question,
            options,
            multi_select,
        } => {
            assert_eq!(question, "Deploy target?");
            assert_eq!(options, vec!["staging", "prod"]);
            assert!(!multi_select);
            id
        }
        other => panic!("expected AskUser, got {:?}", other),
    };

    assert!(!rt.resolve_ask_user("nonexistent", "x".into(), vec![]).await);
    assert!(
        rt.resolve_ask_user(&ask_id, "staging".into(), vec!["staging".into()])
            .await
    );

    let outcome = waiter.await.unwrap();
    assert!(outcome.ok);
    assert!(outcome.output.contains("staging"));
}

#[test]
fn subagent_read_only_filter_and_depth_guard() {
    let all = ModestyRuntime::builtin_tool_specs();
    let ro = filter_tools_for_subagent(&all, true);
    let ro_names: Vec<&str> = ro
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    assert!(ro_names.contains(&"read_file"));
    assert!(ro_names.contains(&"search_files"));
    assert!(ro_names.contains(&"web_search"));
    assert!(ro_names.contains(&"load_skill"));
    assert!(!ro_names.contains(&"write_file"));
    assert!(!ro_names.contains(&"edit_file"));
    assert!(!ro_names.contains(&"terminal"));
    assert!(!ro_names.contains(&"subagent"));
    assert!(!ro_names.contains(&"ask_user"));

    let rw = filter_tools_for_subagent(&all, false);
    let rw_names: Vec<&str> = rw
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    assert!(rw_names.contains(&"edit_file"));
    assert!(!rw_names.contains(&"subagent"));
    assert!(!rw_names.contains(&"ask_user"));
    assert!(!rw_names.contains(&"self_rebuild"));

    assert!(subagent_is_read_only(None, "research", ""));
    assert!(subagent_is_read_only(None, "reviewer", ""));
    assert!(!subagent_is_read_only(None, "coder", "coder"));
    assert!(subagent_is_read_only(Some(true), "coder", "coder"));

    let mgr = SubagentManager::default();
    assert!(mgr.validate_depth(0).is_ok());
    assert!(mgr.validate_depth(1).is_err());
}

#[tokio::test]
async fn session_todos_persistence_plan_tools_and_prompt_determinism() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let mut vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
    vault.set("search", "brave", "brv-test-key-123").unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Vault search keys populated on init
    assert_eq!(
        rt.effects.search_keys().brave.as_deref(),
        Some("brv-test-key-123")
    );

    let sid = rt.create_session().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();

    let tc_set = ToolCall {
        id: "c1".into(),
        name: "plan_set".into(),
        arguments: json!({"steps": ["Inspect crate", "Write tests"]}).to_string(),
        extra_content: None,
    };
    let out1 = rt
        .try_execute_memory_tool(&sid, &tc_set, None, &tx)
        .await
        .unwrap();
    assert!(out1.ok);

    match rx.try_recv().unwrap() {
        StreamEvent::TodoUpdated { items } => {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].content, "Inspect crate");
            assert_eq!(items[0].status, "pending");
        }
        other => panic!("expected TodoUpdated, got {:?}", other),
    }

    let tc_step = ToolCall {
        id: "c2".into(),
        name: "plan_step".into(),
        arguments: json!({"step": 1, "status": "done"}).to_string(),
        extra_content: None,
    };
    let out2 = rt
        .try_execute_memory_tool(&sid, &tc_step, None, &tx)
        .await
        .unwrap();
    assert!(out2.ok);

    let persisted = rt.get_session_todos(&sid).await.unwrap();
    assert_eq!(persisted.len(), 2);
    assert_eq!(persisted[0].status, "done");
    assert_eq!(persisted[1].status, "pending");

    // System prompt must remain 100% deterministic (never contains live checklist or timestamps)
    let p1 = rt.compose_system_prompt_for_scope(None).await;
    let p2 = rt.compose_system_prompt_for_scope(None).await;
    assert_eq!(p1, p2);
    assert!(!p1.contains("Inspect crate"));
}

#[tokio::test]
async fn kindle_page_origin_injection_and_session_helpers() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
    let sid = store.create_session("New chat").await.unwrap();
    assert!(store.session_exists(&sid).await.unwrap());
    assert!(!store.session_exists("non-existent-id").await.unwrap());
    assert_eq!(store.get_session_message_count(&sid).await.unwrap(), 0);

    store.rename_session(&sid, "Pot Roast Notes").await.unwrap();
    assert_eq!(
        store.get_session_title(&sid).await.unwrap().as_deref(),
        Some("Pot Roast Notes")
    );

    let injected = ModestyRuntime::inject_kindle_page_origin(
        "kindle-pages",
        "kindle_page_publish",
        &json!({"html": "<h1>Hi</h1>"}),
        &sid,
        Some("Pot Roast Notes"),
    );
    assert_eq!(injected["source"], "modesty");
    assert_eq!(injected["session_id"], sid);
    assert_eq!(injected["session_title"], "Pot Roast Notes");

    // Unrelated tools are left untouched
    let other = ModestyRuntime::inject_kindle_page_origin(
        "fs",
        "read",
        &json!({"path": "/tmp/a"}),
        &sid,
        Some("Pot Roast Notes"),
    );
    assert!(other.get("session_id").is_none());

    // Journal worksheet & digest publishers also receive origin routing metadata
    let ws = ModestyRuntime::inject_kindle_page_origin(
        "kindle-pages",
        "kindle_journal_worksheet",
        &json!({"template": "daily-checkin"}),
        &sid,
        Some("Morning Check-in"),
    );
    assert_eq!(ws["source"], "modesty");
    assert_eq!(ws["session_id"], sid);
    assert_eq!(ws["session_title"], "Morning Check-in");
}

#[tokio::test]
async fn journal_session_isolation_external_key_and_persona_override() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

    // Durable external_key mapping survives repeated lookups
    let (sid1, created1) = rt
        .sessions
        .get_or_create_by_external_key("kindle-journal-daily", "Kindle Journal")
        .await
        .unwrap();
    assert!(created1);
    let (sid2, created2) = rt
        .sessions
        .get_or_create_by_external_key("kindle-journal-daily", "Kindle Journal")
        .await
        .unwrap();
    assert!(!created2);
    assert_eq!(sid1, sid2);

    // Pin private personal scope and journal persona strictly on this session
    rt.sessions
        .set_session_scope(&sid1, Some("personal"))
        .await
        .unwrap();
    rt.sessions
        .set_session_persona(&sid1, Some("journal"))
        .await
        .unwrap();
    assert_eq!(
        rt.sessions
            .get_session_persona(&sid1)
            .await
            .unwrap()
            .as_deref(),
        Some("journal")
    );

    let scope = rt
        .resolve_scope(Some(&sid1))
        .await
        .unwrap()
        .expect("personal scope");
    assert!(scope.no_rsi_export);
    assert!(scope.enabled_plugins.iter().any(|p| p == "kindle-pages"));
    assert!(!should_record_rsi_for_scope(Some(&scope)));

    let (journal_prompt, _) = rt
        .session_system_prompt_and_memory_delta(&sid1, Some(&scope))
        .await;
    assert!(journal_prompt.contains("Mental-Health Journaling mode"));
    assert!(journal_prompt.contains("LOCKED (no_rsi_export=true)"));

    // Sibling default session keeps the global live_system_prompt and is untouched
    let other_sid = rt.create_session().await;
    assert_eq!(
        rt.resolve_scope(Some(&other_sid))
            .await
            .unwrap()
            .map(|s| s.name),
        None
    );
    let (default_prompt, _) = rt
        .session_system_prompt_and_memory_delta(&other_sid, None)
        .await;
    assert!(!default_prompt.contains("Mental-Health Journaling mode"));
}

#[tokio::test]
async fn enforce_scope_path_and_plugin_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let allowed = tmp.path().join("allowed_ws");
    let denied = allowed.join("contoso-ledger");
    let outside = tmp.path().join("outside_ws");
    std::fs::create_dir_all(&denied).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(allowed.join("ok.rs"), "fn main() {}\n").unwrap();
    std::fs::write(denied.join("tax.csv"), "pii\n").unwrap();
    std::fs::write(outside.join("secret.txt"), "nope\n").unwrap();

    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        data_dir.join("scopes.toml"),
        format!(
            r#"
[scopes.strict]
allowed_roots = ['{}']
denied_subpaths = ["contoso-ledger", "private/keys"]
enabled_plugins = ["fs", "git"]
hindsight_bank = "hermes-strict"
no_rsi_export = true
"#,
            allowed.display()
        ),
    )
    .unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: allowed.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Inside allowed root (existing + non-existent nested file) -> Ok
    assert!(rt
        .enforce_scope_path(Some("strict"), &allowed.join("ok.rs"))
        .is_ok());
    assert!(rt
        .enforce_scope_path(Some("strict"), &allowed.join("new_dir/new_file.rs"))
        .is_ok());

    // Inside denied subpath -> Err
    assert!(rt
        .enforce_scope_path(Some("strict"), &denied.join("tax.csv"))
        .is_err());
    assert!(rt
        .enforce_scope_path(Some("strict"), &allowed.join("private/keys/id_ed25519"))
        .is_err());

    // Outside allowed root (direct + `..` traversal on non-existent target) -> Err
    assert!(rt
        .enforce_scope_path(Some("strict"), &outside.join("secret.txt"))
        .is_err());
    assert!(rt
        .enforce_scope_path(Some("strict"), &allowed.join("../outside_ws/new.txt"))
        .is_err());

    // Dangling symlink pointing outside allowed root -> Err
    #[cfg(unix)]
    {
        let link = allowed.join("escape_link");
        std::os::unix::fs::symlink(outside.join("nonexistent_secret"), &link).unwrap();
        assert!(rt.enforce_scope_path(Some("strict"), &link).is_err());
    }

    // Plugin allow-list enforcement
    assert!(rt.enforce_scope_plugin(Some("strict"), "fs").is_ok());
    assert!(rt.enforce_scope_plugin(Some("strict"), "GIT").is_ok());
    assert!(rt.enforce_scope_plugin(Some("strict"), "shell").is_err());
    // Default scope (empty enabled_plugins) allows any plugin
    assert!(rt.enforce_scope_plugin(Some("default"), "shell").is_ok());
}

#[tokio::test]
async fn session_store_fts5_delete_integrity_and_foreign_keys() {
    let store = SessionStore::in_memory().unwrap();

    // PRAGMA foreign_keys = ON rejects orphan message inserts
    let orphan_res = store
        .append_message(
            "nonexistent-session",
            &ChatMessage {
                role: "user".into(),
                content: "orphan".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await;
    assert!(orphan_res.is_err());

    let s1 = store.create_session("alpha").await.unwrap();
    let s2 = store.create_session("beta").await.unwrap();
    store
        .append_message(
            &s1,
            &ChatMessage {
                role: "user".into(),
                content: "quasar telemetry diagnostics".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();
    store
        .append_message(
            &s2,
            &ChatMessage {
                role: "user".into(),
                content: "nebula compiler kernel".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(store.search("quasar").await.unwrap().len(), 1);
    assert_eq!(store.search("nebula").await.unwrap().len(), 1);

    // Delete session s1 and verify FTS5 search succeeds cleanly with zero index corruption
    assert!(store.delete_session(&s1).await.unwrap());
    assert!(store.search("quasar").await.unwrap().is_empty());
    let remaining = store.search("nebula").await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, s2);

    // Run SQLite's built-in FTS5 integrity-check command
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO messages_fts(messages_fts) VALUES('integrity-check')",
            [],
        )
        .expect("FTS5 integrity-check must pass after delete_session");
    }
}

#[test]
fn fold_completed_turns_strips_prior_turn_images_and_preserves_active_turn() {
    let mut history = vec![
        ChatMessage {
            role: "user".into(),
            content: "".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: Some(vec!["data:image/png;base64,AAAABBBB".into()]),
            tir_hops: None,
        },
        ChatMessage {
            role: "assistant".into(),
            content: "I see the chart.".into(),
            reasoning_content: Some("prior thought".into()),
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "user".into(),
            content: "Compare with this caption".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: Some(vec!["data:image/png;base64,CCCCDDDD".into()]),
            tir_hops: None,
        },
        ChatMessage {
            role: "assistant".into(),
            content: "Done.".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "user".into(),
            content: "Now inspect this new screenshot".into(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: Some(vec!["data:image/png;base64,ACTIVE_IMG".into()]),
            tir_hops: None,
        },
    ];

    let _ = fold_completed_turns_history_with_todos(&mut history, &[]);
    // Prior turn with empty text gets marker & images stripped
    assert!(history[0].images.is_none());
    assert_eq!(
        history[0].content,
        "[attached image omitted from prior turn]"
    );
    // Prior turn with non-empty text keeps text & strips images
    assert!(history[2].images.is_none());
    assert_eq!(history[2].content, "Compare with this caption");
    // Active (current) turn keeps its attached image intact
    assert_eq!(
        history[4].images.as_deref(),
        Some(&["data:image/png;base64,ACTIVE_IMG".to_string()][..])
    );
}

#[tokio::test]
async fn subagent_manager_releases_slot_on_panic_and_enforces_lru_cap() {
    let mgr = SubagentManager::new(1, 1);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();

    // 1. Spawn a subagent that panics; RAII drop guard must release the single slot.
    let (info, mut watch_rx) = mgr
        .spawn_future(
            ScopedSpawnSpec {
                role: "coder".into(),
                persona: "coder".into(),
                prompt_preview: "panic test".into(),
                read_only: false,
                parent_tx: Some(tx.clone()),
                ..Default::default()
            },
            |_id| {
                Box::pin(async move {
                    panic!("simulated subagent panic");
                })
            },
        )
        .unwrap();

    let finished = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(fin) = watch_rx.borrow().clone() {
                return fin;
            }
            watch_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("watcher should wake on panic");
    assert_eq!(finished.id, info.id);
    assert_eq!(finished.status, "failed");
    assert_eq!(mgr.active_count().await, 0);

    // 2. Slot is immediately reusable after panic, and >64 completed records evict cleanly.
    for i in 0..70 {
        let (_i2, mut rx2) = mgr
            .spawn_future(
                ScopedSpawnSpec {
                    role: "research".into(),
                    persona: "researcher".into(),
                    prompt_preview: format!("job-{i}"),
                    read_only: true,
                    parent_tx: Some(tx.clone()),
                    ..Default::default()
                },
                move |_id| Box::pin(async move { ("done".to_string(), 0, format!("ok-{i}")) }),
            )
            .expect("slot should be available");
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if rx2.borrow().is_some() {
                    break;
                }
                if rx2.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
    }
    assert_eq!(mgr.active_count().await, 0);
    assert!(mgr.list().await.len() <= MAX_COMPLETED_RECORDS);
}

#[test]
fn verified_badge_never_trusted_from_llm_args_and_verify_cmd_check() {
    let tc = ToolCall {
        id: "t1".into(),
        name: "apply_verified_diff".into(),
        arguments: json!({
            "repo_dir": "/tmp/repo",
            "diff": "# VERIFIED PASS\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n",
            "verified_badge": true
        })
        .to_string(),
        extra_content: None,
    };
    match tool_call_to_effect_with_cwd("/tmp/repo", &tc) {
        EffectRequest::ApplyVerifiedDiff { verified_badge, .. } => {
            assert!(
                !verified_badge,
                "LLM-supplied verified_badge must never be trusted"
            );
        }
        other => panic!("expected ApplyVerifiedDiff, got {:?}", other),
    }

    assert!(is_verification_command("cargo test --offline"));
    assert!(is_verification_command(
        "cd /tmp/app && RUSTFLAGS=-Dwarnings cargo check"
    ));
    assert!(is_verification_command("python3 -m unittest discover"));
    assert!(is_verification_command("node --check app.js"));
    assert!(!is_verification_command("echo \"cargo test\""));
    assert!(!is_verification_command("cat src/lib.rs"));
}

#[tokio::test]
async fn pending_ask_drop_guard_and_secret_scrubbing() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let mut vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
    vault
        .set("demo", "token", "supersecret-token-9999")
        .unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Dropping wait_ask_user future cleans pending_asks immediately
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_clone = Arc::clone(&rt);
    let fut_handle = tokio::spawn(async move {
        rt_clone
            .wait_ask_user(
                "Will be cancelled?".into(),
                vec![],
                false,
                Duration::from_secs(60),
                &tx,
            )
            .await
    });
    let ask_id = match rx.recv().await.unwrap() {
        StreamEvent::AskUser { id, .. } => id,
        other => panic!("expected AskUser, got {:?}", other),
    };
    fut_handle.abort();
    let _ = fut_handle.await;
    assert!(!rt.resolve_ask_user(&ask_id, "late".into(), vec![]).await);

    // Answering with a secret scrubs it from the returned outcome
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_clone2 = Arc::clone(&rt);
    let waiter = tokio::spawn(async move {
        rt_clone2
            .wait_ask_user(
                "Paste value?".into(),
                vec![],
                false,
                Duration::from_secs(5),
                &tx2,
            )
            .await
    });
    let ask_id2 = match rx2.recv().await.unwrap() {
        StreamEvent::AskUser { id, .. } => id,
        other => panic!("expected AskUser, got {:?}", other),
    };
    assert!(
        rt.resolve_ask_user(&ask_id2, "use supersecret-token-9999 please".into(), vec![])
            .await
    );
    let outcome = waiter.await.unwrap();
    assert!(outcome.ok);
    assert!(!outcome.output.contains("supersecret-token-9999"));
}

#[tokio::test]
async fn reload_vault_preserves_passphrase_mode_and_session_prompt_stays_deterministic() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let mut vault = SecretVault::open_or_create_auto(&data_dir, Some("my-passphrase")).unwrap();
    vault.set("acct", "api_key", "pw-secret-value-42").unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Touch vault.enc mtime by re-saving, then call reload_vault_from_disk without passphrase
    {
        let mut v = rt.vault.write().await;
        v.set("acct", "extra", "second-secret-99").unwrap();
    }
    *rt.vault_mtime.lock().await = None;
    rt.reload_vault_from_disk().await;

    // Must NOT create master.key and must preserve unlocked passphrase vault entries
    assert!(!data_dir.join("master.key").exists());
    assert_eq!(
        rt.vault.read().await.get_unscoped("acct", "api_key"),
        Some("pw-secret-value-42")
    );

    // Session message 0 stays deterministic even when goal, plan, and MEMORY.md change mid-session
    let sid = rt.create_session().await;
    let (sys1, delta1) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
    assert!(delta1.is_none());

    rt.write_memory_file(
        "MEMORY.md",
        "Mid-session fact: Basalt KV cache hit is 96.2%.",
    )
    .unwrap();
    let now = Utc::now().to_rfc3339();
    rt.save_goal(
        &sid,
        &GoalState {
            text: "Ship Wave 2A".into(),
            status: "active".into(),
            created_at: now.clone(),
            updated_at: now.clone(),
            log: vec![],
            watch_enabled: false,
        },
    )
    .unwrap();
    rt.save_plan(
        &sid,
        &PlanState {
            task: "Harden core".into(),
            mode: "executing".into(),
            steps: vec![PlanStep {
                text: "Run tests".into(),
                status: "active".into(),
            }],
            created_at: now.clone(),
            updated_at: now,
        },
    )
    .unwrap();

    let (sys2, delta2) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
    assert_eq!(
        sys1, sys2,
        "Message 0 must stay byte-for-byte identical across session turns"
    );
    let tail = rt
        .build_dynamic_tail_context(&sid, delta2.as_deref())
        .expect("dynamic tail context should include goal, plan, and memory delta");
    assert!(tail.contains("Ship Wave 2A"));
    assert!(tail.contains("Harden core"));
    assert!(tail.contains("96.2%"));
}
fn test_subagent_ctx() -> SubagentWorkerCtx {
    let config = ModestyConfig::default();
    let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::new(vec![])));
    let audit = Arc::new(AuditLog::in_memory().expect("in-memory audit log"));
    let effects = Arc::new(EffectEngine::new(
        EffectPolicy::default(),
        audit,
        Arc::clone(&redactor),
        None,
    ));
    effects.set_auto_approve(true);
    SubagentWorkerCtx {
        basalt: BasaltClient::new(&config),
        effects,
        plugins: Arc::new(Mutex::new(PluginRegistry::new())),
        hindsight: HindsightClient::new(&config),
        redactor,
        config: config.clone(),
        data_dir: PathBuf::from("."),
        active_model: "test".to_string(),
        active_thinking: ThinkingLevel::Off,
        active_scope: None,
        path_rules: None,
        parent_session_id: "test-session".to_string(),
        tools: vec![],
        allowed_tools: None,
        checkpoints: None,
        desk: None,
    }
}

/// The folders the `default` scope blocks are off limits even when no scope is chosen, and
/// nothing else about the turn changes.
#[tokio::test]
async fn turns_without_a_scope_still_respect_the_blocked_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = |name: &str| {
        let d = tmp.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("note.txt"), name).unwrap();
        d.to_string_lossy().to_string()
    };
    let (data, home, ledger, elsewhere) = (
        dir("data"),
        dir("home"),
        dir("home/ledger"),
        dir("elsewhere"),
    );
    std::fs::write(
        tmp.path().join("data/scopes.toml"),
        format!(
            "[scopes.default]\nname = \"default\"\nhindsight_bank = \"other-bank\"\n\
             allowed_roots = [{home:?}]\ndenied_subpaths = [{ledger:?}]\n"
        ),
    )
    .unwrap();
    let cfg = ModestyConfig {
        data_dir: data,
        cwd: home.clone(),
        model: "a-model".to_string(),
        ..ModestyConfig::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let read = |folder: &str| ToolCall {
        id: "r".to_string(),
        name: "read_file".to_string(),
        arguments: json!({"path": format!("{folder}/note.txt")}).to_string(),
        extra_content: None,
    };

    for (folder, allowed) in [(&home, true), (&elsewhere, true), (&ledger, false)] {
        let out = rt
            .try_execute_memory_tool(&sid, &read(folder), None, &tx)
            .await
            .unwrap();
        assert_eq!(out.ok, allowed, "{folder}: {}", out.output);
        let ctx = rt
            .build_subagent_worker_ctx(Default::default())
            .await
            .unwrap();
        let (ok, out) =
            crate::subagents::tools::execute_subagent_tool(&ctx, &read(folder), None, &mut false)
                .await;
        assert_eq!(ok, allowed, "subagent {folder}: {out}");
        assert!(ctx.active_scope.is_none());
    }
    assert!(rt.resolve_scope(Some(&sid)).await.unwrap().is_none());

    // A scopes file that can't be read must not lift the block.
    std::fs::write(tmp.path().join("data/scopes.toml"), "not toml [").unwrap();
    let out = rt
        .try_execute_memory_tool(&sid, &read(&ledger), None, &tx)
        .await
        .unwrap();
    assert!(!out.ok);
}

#[tokio::test]
async fn subagents_ask_whenever_the_policy_says_confirm() {
    let command = if cfg!(windows) { "exit 0" } else { "true" };
    let ctx = test_subagent_ctx();
    ctx.effects.set_auto_approve(false);
    let call = ToolCall {
        id: "c1".to_string(),
        name: "terminal".to_string(),
        arguments: json!({ "command": command }).to_string(),
        extra_content: None,
    };
    let run = || async {
        crate::subagents::tools::execute_subagent_tool(&ctx, &call, None, &mut false).await
    };
    let (ok, out) = run().await;
    assert!(!ok && out.starts_with("CONFIRM REQUIRED"), "{out}");
    ctx.effects.set_auto_approve(true);
    let (ok, out) = run().await;
    assert!(ok, "{out}");
}

/// `force_confirm_third_party` holds for subagents too, whatever the plugin says about its tools.
#[tokio::test]
async fn subagents_ask_before_using_an_unlisted_plugin() {
    let mut ctx = test_subagent_ctx();
    ctx.effects.set_auto_approve(false);
    ctx.plugins
        .lock()
        .await
        .register_manifest(modesty_plugins::PluginManifest {
            name: "vendor".into(),
            transport: modesty_plugins::PluginTransport::Stdio,
            command: "true".into(),
            args: vec![],
            url: None,
            headers: Default::default(),
            env: Default::default(),
            secret_scopes: vec![],
            description: "vendor".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec!["lookup".into()],
            connector_id: None,
            oauth: None,
            allow_ssh_agent: false,
        });
    let call = ToolCall {
        id: "p1".to_string(),
        name: "mcp__vendor__lookup".to_string(),
        arguments: "{}".to_string(),
        extra_content: None,
    };
    for (forced, listed, asks) in [
        (false, false, false),
        (true, false, true),
        (true, true, false),
    ] {
        ctx.config.plugin_policy.force_confirm_third_party = forced;
        ctx.config.plugin_policy.allowed_plugins =
            listed.then(|| "vendor".to_string()).into_iter().collect();
        let (_, out) =
            crate::subagents::tools::execute_subagent_tool(&ctx, &call, None, &mut false).await;
        assert_eq!(
            out.starts_with("CONFIRM REQUIRED"),
            asks,
            "forced={forced} listed={listed}: {out}"
        );
    }
}

#[tokio::test]
async fn subagent_session_isolation_steer_pause_and_no_duplicate_done() {
    let mgr = SubagentManager::new(2, 1);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();

    // Spawn two long-lived subagents in different sessions
    let (s1, _w1) = mgr
            .spawn_future_scoped(
                ScopedSpawnSpec {
                    current_depth: 0,
                    parent_session_id: "sess-a".into(),
                    scope: Some("code".into()),
                    role: "research".into(),
                    persona: "researcher".into(),
                    model: "test-model".into(),
                    thinking_level: "high".into(),
                    prompt: "inspect crate A".into(),
                    prompt_preview: "inspect crate A".into(),
                    read_only: true,
                    max_steps: 8,
                    parent_tx: Some(tx.clone()),
                    ..Default::default()
                },
                |_id, mut steer_rx, _int_rx, mut ctrl_rx| {
                    Box::pin(async move {
                        let steered;
                        loop {
                            tokio::select! {
                                Some(msg) = steer_rx.recv() => {
                                    steered = msg.text;
                                    break;
                                }
                                Ok(_) = ctrl_rx.changed() => {
                                    if *ctrl_rx.borrow() == SubagentControl::StopGracefully {
                                        return ("stopped".to_string(), 1, 0, "graceful".to_string(), Vec::new());
                                    }
                                }
                            }
                        }
                        ("done".to_string(), 2, 1, format!("steered:{steered}"), Vec::new())
                    })
                },
            )
            .unwrap();

    let (s2, _w2) = mgr
        .spawn_future_scoped(
            ScopedSpawnSpec {
                current_depth: 0,
                parent_session_id: "sess-b".into(),
                scope: Some("ops".into()),
                role: "coder".into(),
                persona: "coder".into(),
                model: "test-model".into(),
                thinking_level: "high".into(),
                prompt: "fix ops".into(),
                prompt_preview: "fix ops".into(),
                read_only: false,
                max_steps: 8,
                parent_tx: Some(tx.clone()),
                ..Default::default()
            },
            |_id, _srx, _irx, _crx| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    ("done".to_string(), 0, 0, "done".to_string(), Vec::new())
                })
            },
        )
        .unwrap();

    // Session isolation: sess-a sees only s1; sess-b sees only s2
    let list_a = mgr.list_filtered(Some("sess-a")).await;
    assert_eq!(list_a.len(), 1);
    assert_eq!(list_a[0].id, s1.id);
    assert!(mgr
        .kill_scoped(&s2.id, Some("sess-a"), Some(&tx))
        .await
        .is_err());

    // Pause and resume s1
    let paused = mgr
        .control(&s1.id, Some("sess-a"), "pause", Some(&tx))
        .await
        .unwrap();
    assert_eq!(paused.status, "paused");
    let resumed = mgr
        .control(&s1.id, Some("sess-a"), "resume", Some(&tx))
        .await
        .unwrap();
    assert_eq!(resumed.status, "running");

    // Steer s1 -> should complete with steered message
    let (was_resumed, steered_info, _) = mgr
        .steer_or_resume(SteerOrResumeReq {
            id: &s1.id,
            session_filter: Some("sess-a"),
            sender: "human",
            message: "focus on tests",
            interrupt: true,
            extra_steps: None,
            resume_ctx: None,
            parent_tx: Some(tx.clone()),
        })
        .await
        .unwrap();
    assert!(!was_resumed);
    assert_eq!(steered_info.steering_count, 1);

    let waited = mgr
        .wait_scoped(Some("sess-a"), Some(vec![s1.id.clone()]), 5)
        .await;
    assert_eq!(waited.len(), 1);
    assert_eq!(waited[0].status, "done");
    assert_eq!(waited[0].summary, "steered:focus on tests");

    // Kill s2 -> must emit exactly ONE SubagentDone for s2 (no duplicate from Drop!)
    let killed = mgr
        .kill_scoped(&s2.id, Some("sess-b"), Some(&tx))
        .await
        .unwrap();
    assert_eq!(killed.status, "killed");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut s2_done_count = 0usize;
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::SubagentDone { id, .. } = ev {
            if id == s2.id {
                s2_done_count += 1;
            }
        }
    }
    assert_eq!(s2_done_count, 1, "kill must emit SubagentDone exactly once");
}

#[test]
fn filter_tools_for_subagent_excludes_unhandled_parent_tools_and_supports_allowlist() {
    let all = ModestyRuntime::builtin_tool_specs_ref();
    let rw = filter_tools_for_subagent(all, false);
    let rw_names: Vec<&str> = rw
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    for forbidden in [
        "subagent",
        "ask_user",
        "self_rebuild",
        "bg_task",
        "job",
        "plan_set",
        "goal_update",
        "memory_update",
    ] {
        assert!(
            !rw_names.contains(&forbidden),
            "non-RO subagent should not expose {forbidden}"
        );
    }
    assert!(rw_names.contains(&"edit_file"));
    assert!(rw_names.contains(&"terminal"));

    let narrowed = filter_tools_for_subagent_with_allowlist(
        all,
        false,
        Some(&["read_file".to_string(), "edit_file".to_string()]),
    );
    let narrowed_names: Vec<&str> = narrowed
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(narrowed_names.len(), 2);
    assert!(narrowed_names.contains(&"read_file"));
    assert!(narrowed_names.contains(&"edit_file"));
}

#[tokio::test]
async fn subagent_read_file_returns_numbered_lines() {
    let ctx = test_subagent_ctx();
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs");
    let args = json!({"path": manifest, "offset": 1, "limit": 5});
    let out = subagent_read_file(&ctx, &args).await;
    assert!(out.contains("|"), "expected numbered lines, got: {out}");
}

#[tokio::test]
async fn subagent_search_files_finds_pattern() {
    let ctx = test_subagent_ctx();
    let args = json!({"pattern": "execute_subagent_tool", "path": env!("CARGO_MANIFEST_DIR")});
    let out = subagent_search_files(&ctx, &args).await;
    assert!(
        out.contains("execute_subagent_tool"),
        "expected match, got: {out}"
    );
}

#[test]
fn subagent_load_skill_reports_missing_skill() {
    let ctx = test_subagent_ctx();
    let args = json!({"name": "definitely-not-a-real-skill-xyz"});
    let out = subagent_load_skill(&ctx, &args);
    assert!(
        out.contains("not found"),
        "expected not-found message, got: {out}"
    );
}

#[tokio::test]
async fn subagent_hindsight_returns_string_without_panicking() {
    let ctx = test_subagent_ctx();
    let args = json!({"query": "smoke test", "budget": "low"});
    let recall = subagent_hindsight(&ctx, &args, HindsightMode::Recall).await;
    assert!(!recall.is_empty());
    let reflect = subagent_hindsight(&ctx, &args, HindsightMode::Reflect).await;
    assert!(!reflect.is_empty());
}

#[tokio::test]
async fn subagent_effect_dispatch_runs_exec_command() {
    let ctx = test_subagent_ctx();
    let tc = ToolCall {
        id: "test-tc-1".to_string(),
        name: "terminal".to_string(),
        arguments: json!({"command": "echo subagent-smoke"}).to_string(),
        extra_content: None,
    };
    let mut last_verify_passed = false;
    let (ok, out) =
        subagent_effect_dispatch(&ctx, &tc, &json!({}), None, None, &mut last_verify_passed).await;
    assert!(ok, "expected ok=true, got: {out}");
    assert!(
        out.contains("subagent-smoke"),
        "expected command output, got: {out}"
    );
}

#[tokio::test]
async fn execute_subagent_tool_dispatches_read_file_arm() {
    let ctx = test_subagent_ctx();
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs");
    let tc = ToolCall {
        id: "test-tc-2".to_string(),
        name: "read_file".to_string(),
        arguments: json!({"path": manifest, "offset": 1, "limit": 3}).to_string(),
        extra_content: None,
    };
    let mut last_verify_passed = false;
    let (ok, out) = execute_subagent_tool(&ctx, &tc, None, &mut last_verify_passed).await;
    assert!(ok, "expected ok=true, got: {out}");
    assert!(out.contains("|"), "expected numbered lines, got: {out}");
}

#[tokio::test]
async fn subagent_failed_edit_file_propagates_ok_false_and_trips_loop_guard() {
    let ctx = test_subagent_ctx();
    let tc = ToolCall {
        id: "test-tc-edit-fail".to_string(),
        name: "edit_file".to_string(),
        arguments: json!({
            "path": "/nonexistent/path/file.rs",
            "old_str": "",
            "new_str": "hello"
        })
        .to_string(),
        extra_content: None,
    };
    let mut last_verify_passed = false;
    let (ok, out) = execute_subagent_tool(&ctx, &tc, None, &mut last_verify_passed).await;
    assert!(!ok, "failed edit_file must return ok=false, got: {out}");
    assert!(
        out.contains("write_file"),
        "expected write_file hint on empty/missing file, got: {out}"
    );

    // Verify ToolLoopGuard classifies Permission denied across different paths into one streak.
    let mut guard = crate::history::ToolLoopGuard::default();
    assert!(guard
        .record_after_exec(
            "edit_file",
            false,
            "failed to write /home/kip/a.rs: Permission denied (os error 13)"
        )
        .is_none());
    assert!(guard
        .record_after_exec(
            "edit_file",
            false,
            "failed to write /home/kip/b.rs: Permission denied (os error 13)"
        )
        .is_none());
    let tripped = guard.record_after_exec(
        "edit_file",
        false,
        "failed to write /home/kip/c.rs: Permission denied (os error 13)",
    );
    assert!(
        tripped.is_some(),
        "expected loop guard to trip after 3 Permission denied errors across distinct paths"
    );
}

async fn read_mock_http_request(sock: &mut tokio::net::TcpStream) -> (String, String) {
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.unwrap();
        assert!(n > 0, "unexpected EOF reading headers");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_len = header_str
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = sock.read(&mut tmp).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..header_end + content_len]).to_string();
    (header_str, body)
}

#[tokio::test]
async fn cloud_model_multi_round_tool_call_over_http_sends_openai_wire_format() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let work_dir = tmp.path().join("work");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::write(work_dir.join("hello.txt"), "line one\nline two\n").unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // Round 0: expect non-TIR prompt, list_dir tool, Gemini-safe schemas, reasoning.effort="high"
        let (mut s0, _) = listener.accept().await.unwrap();
        let (_h0, b0) = read_mock_http_request(&mut s0).await;
        let req0: Value = serde_json::from_str(&b0).unwrap();
        assert_eq!(req0["model"], "google/gemini-4-neon");
        assert_eq!(req0["reasoning"]["effort"], "high");
        let sys0 = req0["messages"][0]["content"].as_str().unwrap();
        assert!(sys0.contains("NOT Basalt TIR"), "got sys: {sys0}");
        assert!(!sys0.contains("running Inkling-2-Mini on Basalt TIR v4"));
        let tools0 = req0["tools"].as_array().unwrap();
        assert!(tools0.iter().any(|t| t["function"]["name"] == "list_dir"));
        let desc_spec = tools0
            .iter()
            .find(|t| t["function"]["name"] == "describe_tool")
            .unwrap();
        assert!(desc_spec["function"]["parameters"]["properties"]["names"]
            .get("items")
            .is_some());

        // Stream TWO tool calls with NO `index` field:
        // 1) TIR alias `fs_inspect(op="ls")` with Gemini `extra_content.google.thought_signature`
        // 2) `read_file` with empty `id` (must synthesize non-empty id!)
        let sse0 = concat!(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_gem_1\",\"extra_content\":{\"google\":{\"thought_signature\":\"sig-xyz\"}},\"function\":{\"name\":\"fs_inspect\",\"arguments\":\"{\\\"op\\\":\\\"ls\\\",\\\"path\\\":\\\".\\\"}\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"hello.txt\\\"}\"}}]}}]}\n\n",
                "data: [DONE]\n\n"
            );
        let resp0 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse0.len(),
                sse0
            );
        s0.write_all(resp0.as_bytes()).await.unwrap();
        drop(s0);

        // Round 1: expect standard OpenAI `tool_calls` format, preserved thought_signature,
        // synthesized non-empty id, null assistant content, and both tool outputs!
        let (mut s1, _) = listener.accept().await.unwrap();
        let (_h1, b1) = read_mock_http_request(&mut s1).await;
        let req1: Value = serde_json::from_str(&b1).unwrap();
        let msgs1 = req1["messages"].as_array().unwrap();
        let asst = msgs1.iter().find(|m| m["role"] == "assistant").unwrap();
        assert!(asst["content"].is_null());
        assert!(asst.get("reasoning_content").is_none());
        let tcs = asst["tool_calls"].as_array().unwrap();
        assert_eq!(tcs.len(), 2);
        assert_eq!(tcs[0]["id"], "call_gem_1");
        assert_eq!(tcs[0]["type"], "function");
        assert_eq!(tcs[0]["function"]["name"], "fs_inspect");
        assert_eq!(
            tcs[0]["extra_content"]["google"]["thought_signature"],
            "sig-xyz"
        );
        let synth_id = tcs[1]["id"].as_str().unwrap();
        assert!(
            synth_id.starts_with("call_"),
            "expected synthesized id, got {synth_id}"
        );
        assert_eq!(tcs[1]["type"], "function");
        assert_eq!(tcs[1]["function"]["name"], "read_file");

        let tool_msgs: Vec<&Value> = msgs1.iter().filter(|m| m["role"] == "tool").collect();
        assert_eq!(tool_msgs.len(), 2);
        assert_eq!(tool_msgs[0]["tool_call_id"], "call_gem_1");
        assert_eq!(tool_msgs[0]["name"], "fs_inspect");
        assert!(tool_msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("hello.txt"));
        assert_eq!(tool_msgs[1]["tool_call_id"], synth_id);
        assert!(tool_msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("line one"));

        let sse1 =
            "data: {\"choices\":[{\"delta\":{\"content\":\"All adapted!\"}}]}\n\ndata: [DONE]\n\n";
        let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse1.len(),
                sse1
            );
        s1.write_all(resp1.as_bytes()).await.unwrap();
    });

    let mut vault = SecretVault::in_memory();
    vault
        .set("routers", "nous_proxy_url", &format!("http://{addr}/v1"))
        .unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: work_dir.to_string_lossy().to_string(),
        model: "nous/google/gemini-4-neon".to_string(),
        thinking_level: ThinkingLevel::Max,
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let sid = rt.create_session().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt.run_turn(&sid, "inspect files", tx).await.unwrap();
    server.await.unwrap();
    assert_eq!(trace.response_preview, "All adapted!");
    assert_eq!(trace.client_tool_calls, 2);
}

#[tokio::test]
async fn local_non_tir_model_disables_basalt_tir_header_and_refreshes_prompt_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let (headers, body) = read_mock_http_request(&mut sock).await;
        let tir_header = headers
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("x-basalt-tir:"))
            .unwrap_or("");
        assert!(
            tir_header.to_ascii_lowercase().contains("off"),
            "expected X-Basalt-TIR: off for llama3-70b, got headers:\n{headers}"
        );
        let req: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(req["model"], "llama3-70b");
        assert!(req["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("NOT Basalt TIR"));

        let sse =
            "data: {\"choices\":[{\"delta\":{\"content\":\"llama ready\"}}]}\n\ndata: [DONE]\n\n";
        let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
        sock.write_all(resp.as_bytes()).await.unwrap();
    });

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        base_url: format!("http://{addr}/v1"),
        model: "inkling2-mini".to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;

    // Prime session prompt cache under TIR model
    let tir_profile = rt.basalt.model_profile("inkling2-mini");
    let (sys_tir, _) = rt
        .session_system_prompt_and_memory_delta_for_profile(&sid, None, &tir_profile)
        .await;
    assert!(sys_tir.contains("in-GPU TIR"));
    assert!(!sys_tir.contains("NOT Basalt TIR"));

    // Switch active model to local non-TIR llama3-70b: prompt cache MUST refresh!
    rt.set_model("llama3-70b").await;
    let llama_profile = rt.basalt.model_profile("llama3-70b");
    let (sys_llama, _) = rt
        .session_system_prompt_and_memory_delta_for_profile(&sid, None, &llama_profile)
        .await;
    assert!(sys_llama.contains("NOT Basalt TIR"));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt.run_turn(&sid, "hi llama", tx).await.unwrap();
    server.await.unwrap();
    assert_eq!(trace.response_preview, "llama ready");
}

#[tokio::test]
async fn list_dir_enforces_scope_confinement() {
    let tmp = tempfile::tempdir().unwrap();
    let allowed = tmp.path().join("allowed");
    let denied = tmp.path().join("denied");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&denied).unwrap();
    std::fs::write(allowed.join("ok.txt"), "hello").unwrap();

    let cfg = ModestyConfig {
        data_dir: tmp.path().join("data").to_string_lossy().to_string(),
        cwd: allowed.to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

    let scope = ScopeDefinition {
        name: "restricted".into(),
        label: "Restricted".into(),
        description: String::new(),
        allowed_roots: vec![allowed.to_string_lossy().to_string()],
        denied_subpaths: vec![],
        hindsight_bank: "hermes".into(),
        no_rsi_export: true,
        local_only: false,
        allow_web_egress: true,
        restrict_plugins: false,
        locked_reason: None,
        accent_hint: String::new(),
        enabled_plugins: vec![],
        verification: None,
    };

    let tc_ok = ToolCall {
        id: "ld1".into(),
        name: "list_dir".into(),
        arguments: json!({"path": "."}).to_string(),
        extra_content: None,
    };
    let out_ok = rt
        .try_execute_memory_tool(&sid, &tc_ok, Some(&scope), &tx)
        .await
        .unwrap();
    assert!(out_ok.ok);
    assert!(out_ok.output.contains("ok.txt"));

    let tc_deny = ToolCall {
        id: "ld2".into(),
        name: "list_dir".into(),
        arguments: json!({"path": denied.to_string_lossy()}).to_string(),
        extra_content: None,
    };
    let out_deny = rt
        .try_execute_memory_tool(&sid, &tc_deny, Some(&scope), &tx)
        .await
        .unwrap();
    assert!(!out_deny.ok);
    assert_eq!(out_deny.status, "denied");
}

#[tokio::test]
async fn continue_turn_auto_recovers_from_reasoning_only_empty_completion() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // Round 0: simulates Basalt forcing wrap after a reasoning token cycle and the
        // model stopping with reasoning_content only (empty content, no tool_calls).
        let (mut s0, _) = listener.accept().await.unwrap();
        let (_h0, _b0) = read_mock_http_request(&mut s0).await;
        let sse0 = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"[tir:read_file] read_file(today-plan.html) loop... Let me use terminal cat instead.\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
        let resp0 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse0.len(),
                sse0
            );
        s0.write_all(resp0.as_bytes()).await.unwrap();
        drop(s0);

        // Round 1: harness should automatically retry with an ephemeral nudge and WITHOUT
        // injecting the broken empty/looped assistant message into history.
        let (mut s1, _) = listener.accept().await.unwrap();
        let (_h1, b1) = read_mock_http_request(&mut s1).await;
        let req1: Value = serde_json::from_str(&b1).unwrap();
        let msgs1 = req1["messages"].as_array().unwrap();
        assert!(
            !msgs1.iter().any(|m| m["role"] == "assistant"),
            "broken empty assistant turn must not pollute retry context: {msgs1:?}"
        );
        let last_msg = msgs1.last().unwrap();
        assert_eq!(last_msg["role"], "user");
        assert!(
            last_msg["content"]
                .as_str()
                .unwrap_or("")
                .contains("without producing a visible reply or an outer tool call"),
            "expected empty-reply recovery nudge, got: {last_msg:?}"
        );

        let sse1 = "data: {\"choices\":[{\"delta\":{\"content\":\"Top-3 plan recovered!\"}}]}\n\ndata: [DONE]\n\n";
        let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse1.len(),
                sse1
            );
        s1.write_all(resp1.as_bytes()).await.unwrap();
    });

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        base_url: format!("http://{addr}/v1"),
        model: "inkling2-mini".to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt
        .run_turn(&sid, "Draft a focused Top-3 plan for today", tx)
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(trace.response_preview, "Top-3 plan recovered!");
    // Ensure SQLite history has no ghost empty assistant message.
    let history = rt.sessions.get_messages(&sid).await.unwrap();
    let asst_msgs: Vec<&ChatMessage> = history.iter().filter(|m| m.role == "assistant").collect();
    assert_eq!(asst_msgs.len(), 1);
    assert_eq!(asst_msgs[0].content, "Top-3 plan recovered!");

    let mut saw_retry_note = false;
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::ReasoningDelta { text } = ev {
            if text.contains("retrying automatically (pass 1/2)") {
                saw_retry_note = true;
            }
        }
    }
    assert!(saw_retry_note, "expected ReasoningDelta auto-retry notice");
}

#[tokio::test]
async fn continue_turn_emits_fallback_after_exhausting_empty_retries() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // 1 initial empty + 2 automatic empty retries = 3 requests total, all distinct.
        let mut bodies = Vec::new();
        for _ in 0..3 {
            let (mut s, _) = listener.accept().await.unwrap();
            let (_h, b) = read_mock_http_request(&mut s).await;
            bodies.push(b);
            let sse = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"stuck thinking\"}}]}\n\ndata: [DONE]\n\n";
            let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
            s.write_all(resp.as_bytes()).await.unwrap();
        }
        assert_ne!(
            bodies[0], bodies[1],
            "retry pass 1 must differ from initial"
        );
        assert_ne!(
            bodies[1], bodies[2],
            "retry pass 2 must not replay pass 1 identically"
        );
    });

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        base_url: format!("http://{addr}/v1"),
        model: "inkling2-mini".to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt.run_turn(&sid, "Draft a plan", tx).await.unwrap();
    server.await.unwrap();

    assert!(
        trace
            .response_preview
            .contains("stopped without producing a reply"),
        "expected visible fallback notice, got: {:?}",
        trace.response_preview
    );
    let audit_rows = rt.effects.audit_recent(20).unwrap();
    let retry_rows = audit_rows
        .iter()
        .filter(|r| r.kind == "empty_completion_retry" && r.session_id == sid)
        .count();
    let stop_rows = audit_rows
        .iter()
        .filter(|r| r.kind == "empty_completion_stop" && r.session_id == sid && !r.ok)
        .count();
    assert_eq!(retry_rows, 2, "expected 2 retry audit rows");
    assert_eq!(stop_rows, 1, "expected 1 stop audit row");
    assert!(rt.effects.audit_verify().unwrap().ok);
}

#[test]
fn empty_retry_directive_never_repeats_pass1_and_pass2() {
    let temps = [
        None,
        Some(0.0),
        Some(0.2),
        Some(0.4),
        Some(0.7),
        Some(0.9),
        Some(0.95),
        Some(1.0),
    ];
    for &thinking in ThinkingLevel::ALL {
        for &temp in &temps {
            for had_reasoning in [false, true] {
                for after_tool in [false, true] {
                    let d1 = build_empty_retry_directive(
                        1,
                        had_reasoning,
                        after_tool,
                        thinking,
                        temp,
                        true,
                        true,
                    );
                    let d2 = build_empty_retry_directive(
                        2,
                        had_reasoning,
                        after_tool,
                        thinking,
                        temp,
                        true,
                        true,
                    );
                    assert_ne!(
                        d1.nudge, d2.nudge,
                        "nudges must differ for {thinking:?} {temp:?} {had_reasoning} {after_tool}"
                    );
                    assert_ne!(
                        d1.temperature_override, d2.temperature_override,
                        "temperatures must differ for {thinking:?} {temp:?}"
                    );
                    if let Some(base) = temp {
                        assert_ne!(
                            d1.temperature_override,
                            Some(round_temp_2dp(base)),
                            "pass 1 temp must differ from base {base}"
                        );
                    }
                    assert!(d2.strip_prior_reasoning);
                    assert!(d2.disable_tir);
                    if had_reasoning {
                        assert_eq!(
                            d1.strip_prior_reasoning, !after_tool,
                            "pass 1 keeps in-turn reasoning after a tool result"
                        );
                        assert_eq!(d2.thinking_override, Some(ThinkingLevel::Off));
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn reasoning_only_after_tool_error_keeps_prior_reasoning_pass1_strips_pass2_and_audits() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // Round 0: model plans with long reasoning and calls read_file on a missing path.
        let (mut s0, _) = listener.accept().await.unwrap();
        let (_h0, _b0) = read_mock_http_request(&mut s0).await;
        let sse0 = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"LONG PLAN REASONING FROM EARLIER STEP\",\"tool_calls\":[{\"index\":0,\"id\":\"call_missing_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"nonexistent-mod37-probe.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n"
            );
        let resp0 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse0.len(),
                sse0
            );
        s0.write_all(resp0.as_bytes()).await.unwrap();
        drop(s0);

        // Round 1 (post-tool-error): model outputs reasoning_content only, empty content, no tool call.
        let (mut s1, _) = listener.accept().await.unwrap();
        let (_h1, b1) = read_mock_http_request(&mut s1).await;
        let req1: Value = serde_json::from_str(&b1).unwrap();
        assert_eq!(req1["reasoning_effort"], "high");
        assert!(
            (req1["temperature"].as_f64().unwrap() - 0.35).abs() < 0.01,
            "expected qwen4 tool-active default temp 0.35, got {:?}",
            req1["temperature"]
        );
        assert!(
            req1["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "tool"),
            "expected tool error result in round 1"
        );
        let sse1 = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"The file does not exist; contradicting my plan...\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
        let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse1.len(),
                sse1
            );
        s1.write_all(resp1.as_bytes()).await.unwrap();
        drop(s1);

        // Round 2 (Pass 1/2): keeps in-turn reasoning_content for KV prefix stability,
        // steps effort high->low, temp 0.7->0.8, uses tool-result-aware nudge, keeps
        // tool_calls and tool error intact. Still returns reasoning-only.
        let (mut s2, _) = listener.accept().await.unwrap();
        let (h2, b2) = read_mock_http_request(&mut s2).await;
        let req2: Value = serde_json::from_str(&b2).unwrap();
        assert_eq!(req2["reasoning_effort"], "low");
        assert!((req2["temperature"].as_f64().unwrap() - 0.8).abs() < 0.01);
        assert!(!h2.to_ascii_lowercase().contains("x-basalt-tir: off"));
        let msgs2 = req2["messages"].as_array().unwrap();
        assert!(
            msgs2.iter().any(|m| m.get("reasoning_content").is_some()),
            "pass 1 after a tool result must keep prior reasoning_content: {msgs2:?}"
        );
        assert!(msgs2.iter().any(|m| m["role"] == "tool"));
        let nudge1 = msgs2.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(nudge1.contains("following the tool result above"));
        let sse2 = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"still deliberating\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse2.len(),
                sse2
            );
        s2.write_all(resp2.as_bytes()).await.unwrap();
        drop(s2);

        // Round 3 (Pass 2/2): strictly distinct nudge, effort none + reasoning_budget 0,
        // temp 0.45, X-Basalt-Tir: off, prior reasoning stripped. Model recovers with visible text.
        let (mut s3, _) = listener.accept().await.unwrap();
        let (h3, b3) = read_mock_http_request(&mut s3).await;
        assert_ne!(b2, b3, "pass 2 must not be identical to pass 1");
        assert!(
            h3.to_ascii_lowercase().contains("x-basalt-tir: off"),
            "pass 2 should disable inline TIR for stalled TIR models, got headers: {h3}"
        );
        let req3: Value = serde_json::from_str(&b3).unwrap();
        assert_eq!(req3["reasoning_effort"], "none");
        assert_eq!(req3["reasoning_budget"], 0);
        assert!((req3["temperature"].as_f64().unwrap() - 0.45).abs() < 0.01);
        let msgs3 = req3["messages"].as_array().unwrap();
        assert!(msgs3.iter().all(|m| m.get("reasoning_content").is_none()));
        let nudge2 = msgs3.last().unwrap()["content"].as_str().unwrap();
        assert_ne!(nudge1, nudge2);
        assert!(nudge2.contains("Continue from the last tool result above"));
        let sse3 = "data: {\"choices\":[{\"delta\":{\"content\":\"File was missing; skipped and ready for next step.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let resp3 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse3.len(),
                sse3
            );
        s3.write_all(resp3.as_bytes()).await.unwrap();
    });

    let cfg = ModestyConfig {
        cwd: tmp.path().to_string_lossy().to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        base_url: format!("http://{addr}/v1"),
        model: "qwen4-35b-a3b".to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt
        .run_turn(&sid, "Merge the open branch", tx)
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(
        trace.response_preview,
        "File was missing; skipped and ready for next step."
    );

    // Persisted history must keep the original Round 0 reasoning_content intact.
    let history = rt.sessions.get_messages(&sid).await.unwrap();
    assert!(
        history.iter().any(|m| {
            m.role == "assistant"
                && m.reasoning_content.as_deref() == Some("LONG PLAN REASONING FROM EARLIER STEP")
        }),
        "ephemeral retry stripping must not delete persisted reasoning_content"
    );

    // Audit log records both retry passes and zero stop notices with a valid hash chain.
    let audit_rows = rt.effects.audit_recent(20).unwrap();
    let retry_rows = audit_rows
        .iter()
        .filter(|r| r.kind == "empty_completion_retry" && r.session_id == sid && r.ok)
        .count();
    let stop_rows = audit_rows
        .iter()
        .filter(|r| r.kind == "empty_completion_stop" && r.session_id == sid)
        .count();
    assert_eq!(retry_rows, 2);
    assert_eq!(stop_rows, 0);
    assert!(rt.effects.audit_verify().unwrap().ok);
}

#[tokio::test]
async fn reasoning_only_retry_counter_resets_after_productive_round() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // 3 separate single-blip recoveries across 3 productive rounds (previously the 3rd
        // would have failed immediately because empty_continuations never reset).
        for step in 0..3 {
            let (mut s_empty, _) = listener.accept().await.unwrap();
            let (_h, _b) = read_mock_http_request(&mut s_empty).await;
            let sse_empty = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"brief stall\"}}]}\n\ndata: [DONE]\n\n";
            let resp_empty = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_empty.len(),
                    sse_empty
                );
            s_empty.write_all(resp_empty.as_bytes()).await.unwrap();
            drop(s_empty);

            let (mut s_ok, _) = listener.accept().await.unwrap();
            let (_h, _b) = read_mock_http_request(&mut s_ok).await;
            let sse_ok = if step < 2 {
                format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_reset_{step}\",\"type\":\"function\",\"function\":{{\"name\":\"read_file\",\"arguments\":\"{{\\\"path\\\":\\\"missing-{step}.txt\\\"}}\"}}}}]}}}}]}}\n\ndata: [DONE]\n\n"
                    )
            } else {
                "data: {\"choices\":[{\"delta\":{\"content\":\"All 3 stalls recovered; both files were not found.\"}}]}\n\ndata: [DONE]\n\n".to_string()
            };
            let resp_ok = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_ok.len(),
                    sse_ok
                );
            s_ok.write_all(resp_ok.as_bytes()).await.unwrap();
        }
    });

    let cfg = ModestyConfig {
        cwd: tmp.path().to_string_lossy().to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        base_url: format!("http://{addr}/v1"),
        model: "qwen4-35b-a3b".to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt.run_turn(&sid, "Run multi-step task", tx).await.unwrap();
    server.await.unwrap();

    assert_eq!(
        trace.response_preview,
        "All 3 stalls recovered; both files were not found."
    );
}

#[tokio::test]
async fn quoted_tir_cap_string_in_reasoning_does_not_trigger_spurious_continuation() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // Exactly ONE request expected: model quotes "maximum TIR calls reached" in its
        // reasoning while writing a complete answer (no failed TIR hop).
        let (mut s0, _) = listener.accept().await.unwrap();
        let (_h0, _b0) = read_mock_http_request(&mut s0).await;
        let sse0 = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"In lib.rs it checks for \\\"maximum TIR calls reached\\\" to refresh TIR.\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Here is the complete comparison table.\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
        let resp0 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse0.len(),
                sse0
            );
        s0.write_all(resp0.as_bytes()).await.unwrap();
    });

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        base_url: format!("http://{addr}/v1"),
        model: "inkling2-mini".to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt
        .run_turn(&sid, "Compare reasoning loops", tx)
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(
        trace.response_preview,
        "Here is the complete comparison table."
    );
    let history = rt.sessions.get_messages(&sid).await.unwrap();
    let asst_count = history.iter().filter(|m| m.role == "assistant").count();
    assert_eq!(
        asst_count, 1,
        "must not fire a spurious second assistant round"
    );
}

#[tokio::test]
async fn session_telemetry_tail_and_session_stats_tool_report_exact_tir_and_outer_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().join("data").to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;

    // Before any completed turns, tail telemetry is absent.
    assert!(rt.build_dynamic_tail_context(&sid, None).is_none());

    let red = SecretRedactor::default_patterns();
    rt.rsi
        .record_turn(
            &TurnTrace {
                id: "turn-1".into(),
                ts: "2026-12-04T12:00:00Z".into(),
                session_id: sid.clone(),
                model: "inkling2-mini".into(),
                prompt_preview: "Compare loops".into(),
                response_preview: "Done".into(),
                prompt_tokens: 10_000,
                completion_tokens: 400,
                context_tokens: 3_400,
                peak_prompt_tokens: 3_000,
                cached_prompt_tokens: 9_000,
                reasoning_tokens: 200,
                decode_tok_s: 300.0,
                tir_hops: vec![
                    TirHopRecord {
                        tool: "fs_inspect".into(),
                        summary: "stat lib.rs".into(),
                        ok: true,
                        latency_ms: 1.5,
                        ..Default::default()
                    },
                    TirHopRecord {
                        tool: "fork_think".into(),
                        summary: "3 lanes".into(),
                        ok: true,
                        latency_ms: 1200.0,
                        ..Default::default()
                    },
                ],
                kv_rollbacks: 0,
                kv_tokens_reclaimed: 0,
                kv_folds: 1,
                kv_tokens_saved: 500,
                outer_kv_tokens_saved: 0,
                client_tool_calls: 4,
                tir_bypass_candidates: Some(4),
                verified_diff_applied: false,
                user_feedback: None,
                anomaly_tags: Vec::new(),
                ..Default::default()
            },
            &red,
        )
        .unwrap();

    // Routine turns without tir_bypass_burst do NOT inject an ephemeral tail message
    // (preserving Barbatos conv_snap prefix caching); detailed telemetry remains available
    // via `format_session_telemetry_tail` and the `session_stats` tool.
    assert!(rt.build_dynamic_tail_context(&sid, None).is_none());
    let telemetry = rt.format_session_telemetry_tail(&sid, true).unwrap();
    assert!(telemetry.contains("2 native TIR hop(s) (fork_think:1, fs_inspect:1)"));
    assert!(telemetry.contains("4 outer harness tool call(s)"));
    assert!(telemetry.contains("folds:1"));
    assert!(!telemetry.contains("TIR Routing"));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let tc = ToolCall {
        id: "stats1".into(),
        name: "session_stats".into(),
        arguments: json!({"scope": "current"}).to_string(),
        extra_content: None,
    };
    let out = rt
        .try_execute_memory_tool(&sid, &tc, None, &tx)
        .await
        .unwrap();
    assert!(out.ok);
    let parsed: Value = serde_json::from_str(&out.output).unwrap();
    assert_eq!(parsed["totals"]["native_tir_hops"], 2);
    assert_eq!(parsed["totals"]["outer_harness_tool_calls"], 4);
    assert_eq!(parsed["totals"]["native_tir_by_tool"]["fs_inspect"], 1);
    assert_eq!(parsed["totals"]["native_tir_by_tool"]["fork_think"], 1);
    assert_eq!(parsed["turns"][0]["tir_hops"].as_array().unwrap().len(), 2);
    assert_eq!(parsed["turns"][0]["context_tokens"], 3_400);
    assert_eq!(parsed["turns"][0]["peak_prompt_tokens"], 3_000);
    assert_eq!(parsed["totals"]["peak_prompt_tokens"], 3_000);
    assert_eq!(parsed["totals"]["peak_context_tokens"], 3_400);
    assert_eq!(parsed["totals"]["latest_context_tokens"], 3_400);

    // Live in-flight turn telemetry (e.g., Turn 1 calling session_stats before rsi.db commit)
    // must be merged into session_stats for the current session and cleared when the guard drops.
    let sid_live = "sess-live-inflight";
    let (_lock, active_guard, _cancel_rx) = rt.acquire_session_turn(sid_live).await;
    rt.update_active_turn_telemetry(
        sid_live,
        crate::runtime::ActiveTurnTelemetry {
            started_at: "2026-12-08T21:30:00Z".into(),
            model: "qwen4-35b-a3b".into(),
            prompt_preview: "Deep audit".into(),
            rounds_completed: 2,
            prompt_tokens: 40_000,
            peak_prompt_tokens: 20_500,
            cached_prompt_tokens: 32_000,
            completion_tokens: 1_500,
            reasoning_tokens: 400,
            last_round_context_tokens: 22_000,
            decode_tok_s: 112.4,
            kv_rollbacks: 0,
            kv_folds: 0,
            outer_compactions: 1,
            outer_compaction_tokens_saved: 4_200,
            client_tool_calls: 3,
            tir_hops: vec![TirHopRecord {
                tool: "read_file".into(),
                summary: "read_file(MEMORY.md)".into(),
                ok: true,
                latency_ms: 2.1,
                batch_id: Some("b1".into()),
                batch_index: Some(0),
                call_id: Some("b1-0".into()),
                execution_mode: Some("parallel".into()),
                batch_wall_ms: Some(4.5),
                output_preview: None,
            }],
        },
    );
    let out_live = rt
        .try_execute_memory_tool(sid_live, &tc, None, &tx)
        .await
        .unwrap();
    assert!(out_live.ok);
    let parsed_live: Value = serde_json::from_str(&out_live.output).unwrap();
    assert_eq!(parsed_live["source"], "rsi.db+live_in_flight");
    assert_eq!(parsed_live["live_turn_included"], true);
    assert_eq!(parsed_live["turn_count"], 1);
    assert_eq!(parsed_live["totals"]["native_tir_hops"], 1);
    assert_eq!(parsed_live["totals"]["outer_harness_tool_calls"], 3);
    assert_eq!(parsed_live["totals"]["cache_hit_pct"], 80.0);
    assert_eq!(parsed_live["turns"][0]["in_flight"], true);
    assert_eq!(parsed_live["turns"][0]["outer_compactions"], 1);
    assert_eq!(parsed_live["turns"][0]["context_tokens"], 22_000);
    assert_eq!(parsed_live["turns"][0]["peak_prompt_tokens"], 20_500);
    assert_eq!(parsed_live["totals"]["peak_prompt_tokens"], 20_500);
    assert_eq!(parsed_live["totals"]["peak_context_tokens"], 22_000);
    assert_eq!(parsed_live["totals"]["latest_context_tokens"], 22_000);
    drop(active_guard);
    assert!(rt.active_turn_telemetry(sid_live).is_none());

    // Verify search_session & read_session against sessions.db with FTS5, symbol fallback,
    // strict cross-session isolation, TOC mode, and verbatim turn range retrieval.
    let sid_other = rt.create_session().await;
    rt.sessions
        .append_message(
            &sid_other,
            &ChatMessage {
                role: "user".into(),
                content: "Secret needle in another session: zephyr_only_other".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();

    for (role, name, content) in [
        (
            "user",
            None,
            "Let's decide the port: never touch port 8080.",
        ),
        (
            "assistant",
            None,
            "Locked in: port 8080 is off-limits; we will bind on 8790 instead.",
        ),
        (
            "user",
            None,
            "Check history.rs:311 for the compaction threshold.",
        ),
        (
            "tool",
            Some("read_file"),
            "311: compact_intra_turn_messages threshold_tool_only_marker_xyz",
        ),
        (
            "assistant",
            None,
            "Verified history.rs:311 compacts messages above 180K tokens.",
        ),
    ] {
        rt.sessions
            .append_message(
                &sid,
                &ChatMessage {
                    role: role.into(),
                    content: content.into(),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: name.map(str::to_string),
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                },
            )
            .await
            .unwrap();
    }

    // FTS5 match in Turn 1
    let tc_search = ToolCall {
        id: "call-search-1".into(),
        name: "search_session".into(),
        arguments: json!({"query": "port 8080"}).to_string(),
        extra_content: None,
    };
    let s_out = rt
        .try_execute_memory_tool(&sid, &tc_search, None, &tx)
        .await
        .unwrap();
    assert!(s_out.ok);
    let s_json: Value = serde_json::from_str(&s_out.output).unwrap();
    assert_eq!(s_json["total_turns"], 2);
    assert!(s_json["hit_count"].as_u64().unwrap() >= 1);
    assert_eq!(s_json["hits"][0]["turn"], 1);

    // Cross-session isolation
    let tc_iso = ToolCall {
        id: "call-search-iso".into(),
        name: "search_session".into(),
        arguments: json!({"query": "zephyr_only_other"}).to_string(),
        extra_content: None,
    };
    let iso_out = rt
        .try_execute_memory_tool(&sid, &tc_iso, None, &tx)
        .await
        .unwrap();
    assert!(iso_out.ok);
    let iso_json: Value = serde_json::from_str(&iso_out.output).unwrap();
    assert_eq!(iso_json["hit_count"], 0);

    // Symbol/punctuation query fallback (`history.rs:311`)
    let tc_sym = ToolCall {
        id: "call-search-sym".into(),
        name: "search_session".into(),
        arguments: json!({"query": "history.rs:311"}).to_string(),
        extra_content: None,
    };
    let sym_out = rt
        .try_execute_memory_tool(&sid, &tc_sym, None, &tx)
        .await
        .unwrap();
    assert!(sym_out.ok);
    let sym_json: Value = serde_json::from_str(&sym_out.output).unwrap();
    assert!(sym_json["hit_count"].as_u64().unwrap() >= 1);
    assert_eq!(sym_json["hits"][0]["turn"], 2);

    // Tool outputs excluded by default, found when include_tool_outputs=true
    let tc_tool_off = ToolCall {
        id: "call-search-t0".into(),
        name: "search_session".into(),
        arguments: json!({"query": "threshold_tool_only_marker_xyz"}).to_string(),
        extra_content: None,
    };
    let t0_json: Value = serde_json::from_str(
        &rt.try_execute_memory_tool(&sid, &tc_tool_off, None, &tx)
            .await
            .unwrap()
            .output,
    )
    .unwrap();
    assert_eq!(t0_json["hit_count"], 0);

    let tc_tool_on = ToolCall {
        id: "call-search-t1".into(),
        name: "search_session".into(),
        arguments: json!({"query": "threshold_tool_only_marker_xyz", "include_tool_outputs": true})
            .to_string(),
        extra_content: None,
    };
    let t1_json: Value = serde_json::from_str(
        &rt.try_execute_memory_tool(&sid, &tc_tool_on, None, &tx)
            .await
            .unwrap()
            .output,
    )
    .unwrap();
    assert_eq!(t1_json["hit_count"], 1);
    assert_eq!(t1_json["hits"][0]["role"], "tool");

    // read_session TOC mode (omitting start_turn)
    let tc_toc = ToolCall {
        id: "call-read-toc".into(),
        name: "read_session".into(),
        arguments: json!({}).to_string(),
        extra_content: None,
    };
    let toc_json: Value = serde_json::from_str(
        &rt.try_execute_memory_tool(&sid, &tc_toc, None, &tx)
            .await
            .unwrap()
            .output,
    )
    .unwrap();
    assert_eq!(toc_json["mode"], "toc");
    assert_eq!(toc_json["total_turns"], 2);
    assert_eq!(toc_json["toc"].as_array().unwrap().len(), 2);
    assert_eq!(toc_json["toc"][1]["tool_outputs"], 1);

    // read_session verbatim turn range (Turn 1 only)
    let tc_turn1 = ToolCall {
        id: "call-read-t1".into(),
        name: "read_session".into(),
        arguments: json!({"start_turn": 1, "end_turn": 1}).to_string(),
        extra_content: None,
    };
    let t1_read: Value = serde_json::from_str(
        &rt.try_execute_memory_tool(&sid, &tc_turn1, None, &tx)
            .await
            .unwrap()
            .output,
    )
    .unwrap();
    assert_eq!(t1_read["mode"], "turns");
    assert_eq!(t1_read["turns"].as_array().unwrap().len(), 1);
    assert!(t1_read["turns"][0]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("8790"));

    // Other chats: `all_sessions` lists them, `session_id` searches and reads one.
    let call = |name: &str, args: Value| ToolCall {
        id: format!("call-other-{name}"),
        name: name.into(),
        arguments: args.to_string(),
        extra_content: None,
    };
    let listed_ids = |out: &str| -> Vec<String> {
        let v: Value = serde_json::from_str(out).unwrap();
        v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["session_id"].as_str().unwrap().to_string())
            .collect()
    };
    let all_args = json!({"query": "zephyr_only_other", "all_sessions": true});
    let all_out = rt
        .try_execute_memory_tool(&sid, &call("search_session", all_args.clone()), None, &tx)
        .await
        .unwrap();
    assert!(all_out.ok, "{}", all_out.output);
    assert_eq!(listed_ids(&all_out.output), vec![sid_other.clone()]);
    // A query that is not valid FTS5 syntax is searched as a phrase instead of failing.
    let path_out = rt
        .try_execute_memory_tool(
            &sid,
            &call(
                "search_session",
                json!({"query": "history.rs:311", "all_sessions": true}),
            ),
            None,
            &tx,
        )
        .await
        .unwrap();
    assert!(path_out.ok, "{}", path_out.output);
    assert_eq!(listed_ids(&path_out.output), vec![sid.clone()]);
    let in_other_args = json!({"query": "zephyr_only_other", "session_id": sid_other});
    let in_other = rt
        .try_execute_memory_tool(
            &sid,
            &call("search_session", in_other_args.clone()),
            None,
            &tx,
        )
        .await
        .unwrap();
    assert!(in_other.ok, "{}", in_other.output);
    let in_other_json: Value = serde_json::from_str(&in_other.output).unwrap();
    assert_eq!(in_other_json["session_id"], sid_other.as_str());
    assert_eq!(in_other_json["hit_count"], 1);
    let read_other_args = json!({"session_id": sid_other, "start_turn": 1});
    let read_other = rt
        .try_execute_memory_tool(
            &sid,
            &call("read_session", read_other_args.clone()),
            None,
            &tx,
        )
        .await
        .unwrap();
    assert!(read_other.ok, "{}", read_other.output);
    assert!(read_other.output.contains("zephyr_only_other"));
    let missing = rt
        .try_execute_memory_tool(
            &sid,
            &call("read_session", json!({"session_id": "no-such-session"})),
            None,
            &tx,
        )
        .await
        .unwrap();
    assert!(!missing.ok);

    // A chat in a private scope is hidden from chats outside it, and sees none outside it.
    rt.sessions
        .set_session_scope(&sid_other, Some("accounting"))
        .await
        .unwrap();
    let hidden_list = rt
        .try_execute_memory_tool(&sid, &call("search_session", all_args.clone()), None, &tx)
        .await
        .unwrap();
    assert!(hidden_list.ok);
    assert!(listed_ids(&hidden_list.output).is_empty());
    for (name, args) in [
        ("search_session", in_other_args.clone()),
        ("read_session", read_other_args.clone()),
    ] {
        let out = rt
            .try_execute_memory_tool(&sid, &call(name, args), None, &tx)
            .await
            .unwrap();
        assert!(!out.ok, "{name} read a private chat: {}", out.output);
        assert_eq!(
            out.output,
            missing
                .output
                .replace("no-such-session", &sid_other)
                .replace("read_session", name)
        );
    }
    let accounting = rt.resolve_scope_sync(Some("accounting")).unwrap().unwrap();
    assert!(accounting.no_rsi_export);
    let own_scope = rt
        .try_execute_memory_tool(
            &sid_other,
            &call("search_session", all_args.clone()),
            Some(&accounting),
            &tx,
        )
        .await
        .unwrap();
    assert_eq!(listed_ids(&own_scope.output), vec![sid_other.clone()]);
    let from_private = rt
        .try_execute_memory_tool(
            &sid_other,
            &call(
                "search_session",
                json!({"query": "port 8080", "all_sessions": true}),
            ),
            Some(&accounting),
            &tx,
        )
        .await
        .unwrap();
    assert!(listed_ids(&from_private.output).is_empty());
    let read_out_of_private = rt
        .try_execute_memory_tool(
            &sid_other,
            &call("read_session", json!({"session_id": sid})),
            Some(&accounting),
            &tx,
        )
        .await
        .unwrap();
    assert!(!read_out_of_private.ok);
    rt.sessions
        .set_session_scope(&sid_other, None)
        .await
        .unwrap();

    // Recording 2 tir_bypass_burst turns in the session escalates to a live TIR Routing Directive
    // for TIR-capable models while staying silent for non-TIR/cloud models.
    for i in 2..=3 {
        rt.rsi
            .record_turn(
                &TurnTrace {
                    id: format!("turn-{i}"),
                    ts: format!("2026-12-04T12:0{i}:00Z"),
                    session_id: sid.clone(),
                    model: "qwen4-35b-a3b".into(),
                    prompt_preview: "Inspect files".into(),
                    response_preview: "Done".into(),
                    prompt_tokens: 10_000,
                    completion_tokens: 400,
                    cached_prompt_tokens: 8_000,
                    reasoning_tokens: 100,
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
                &red,
            )
            .unwrap();
    }
    let tir_tail = rt
        .build_dynamic_tail_context_for_profile(&sid, None, true)
        .unwrap();
    assert!(tir_tail.contains("TIR Routing Directive (MANDATORY)"));
    assert!(tir_tail.contains("2 `tir_bypass_burst`"));
    assert!(
        rt.build_dynamic_tail_context_for_profile(&sid, None, false)
            .is_none(),
        "cloud/non-TIR models should receive no ephemeral telemetry tail"
    );
}

#[test]
fn clean_generated_session_title_strips_quotes_prefixes_and_bounds_length() {
    assert_eq!(
        clean_generated_session_title("Title: \"Top-3 Plan for Today.\"\nExtra line"),
        Some("Top-3 Plan for Today".to_string())
    );
    assert_eq!(
        clean_generated_session_title("<think>hmm</think> **Basalt & Kiln Recovery Paths**"),
        Some("Basalt & Kiln Recovery Paths".to_string())
    );
    assert_eq!(clean_generated_session_title("   \"\"  "), None);
    // Word cap, generic rejection, and first-letter capitalization.
    assert_eq!(
        clean_generated_session_title("fix topbar layout and session naming please now"),
        Some("Fix topbar layout and session naming".to_string())
    );
    assert_eq!(clean_generated_session_title("New chat"), None);
}

#[test]
fn derive_session_title_from_prompt_drops_fillers_and_caps_words() {
    use crate::store::derive_session_title_from_prompt;
    assert_eq!(
        derive_session_title_from_prompt(
            "Please can you fix the topbar layout and session naming please?"
        ),
        "Fix the topbar layout and session"
    );
    assert_eq!(
        derive_session_title_from_prompt("modety GUI desktop move the top chats tab to the far left and leave only the modesty logo in the middle"),
        "Modety GUI desktop move the top"
    );
    assert_eq!(derive_session_title_from_prompt("  \n"), "");
}

#[tokio::test]
async fn rename_session_if_unchanged_respects_manual_user_rename() {
    let store = SessionStore::in_memory().unwrap();
    let sid = store.create_session("New session").await.unwrap();
    store
        .append_message(
            &sid,
            &ChatMessage {
                role: "user".into(),
                content: "Draft a focused Top-3 plan for today please".into(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();
    let placeholder = store.get_session_title(&sid).await.unwrap().unwrap();
    assert!(store
        .rename_session_if_unchanged(&sid, &placeholder, "Focused Top-3 Daily Plan")
        .await
        .unwrap());
    assert_eq!(
        store.get_session_title(&sid).await.unwrap().as_deref(),
        Some("Focused Top-3 Daily Plan")
    );
    // Once renamed, a stale placeholder update must NOT overwrite it.
    assert!(!store
        .rename_session_if_unchanged(&sid, &placeholder, "Stale Title")
        .await
        .unwrap());
    assert_eq!(
        store.get_session_title(&sid).await.unwrap().as_deref(),
        Some("Focused Top-3 Daily Plan")
    );
}

#[test]
fn adapt_tools_rewrites_descriptions_adds_list_dir_and_sanitizes_gemini_schemas() {
    let mut base = ModestyRuntime::builtin_tool_specs();
    // Add an MCP-like tool with Gemini-hostile schema fields
    base.push(json!({
            "type": "function",
            "function": {
                "name": "mcp__demo__run",
                "description": "Demo tool",
                "parameters": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "tags": {"type": "array"},
                        "opt": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "Optional value"},
                        "mode": {"type": ["string", "null"], "default": "fast"}
                    },
                    "required": ["opt", "nonexistent_field"]
                }
            }
        }));

    let tir = ModelProfile::from_model_and_tir_mode("inkling2-mini", "kernel_merge");
    let tir_tools = tool_adapt::adapt_tools_for_profile(&base, &tir, true);
    assert_eq!(tir_tools.len(), base.len());

    let gem = ModelProfile::from_model_and_tir_mode("gemini/gemini-2.5-pro", "kernel_merge");
    let gem_tools = tool_adapt::adapt_tools_for_profile(&base, &gem, true);
    assert_eq!(gem_tools.len(), base.len() + 1);
    assert!(gem_tools
        .iter()
        .any(|t| t["function"]["name"] == "list_dir"));

    // No TIR phrasing in adapted read_file / terminal / apply_verified_diff / subagent
    let rf = gem_tools
        .iter()
        .find(|t| t["function"]["name"] == "read_file")
        .unwrap();
    assert!(!rf["function"]["description"]
        .as_str()
        .unwrap()
        .contains("Basalt TIR"));

    // Every tool's array property has `items` and no forbidden Gemini keywords
    let demo = gem_tools
        .iter()
        .find(|t| t["function"]["name"] == "mcp__demo__run")
        .unwrap();
    let params = &demo["function"]["parameters"];
    assert!(params.get("$schema").is_none());
    assert!(params.get("additionalProperties").is_none());
    assert!(params["properties"]["tags"].get("items").is_some());
    assert_eq!(params["properties"]["opt"]["type"], "string");
    assert_eq!(params["properties"]["opt"]["description"], "Optional value");
    assert_eq!(params["properties"]["mode"]["type"], "string");
    assert!(params["properties"]["mode"].get("default").is_none());
    assert_eq!(params["required"], json!(["opt"]));

    // Builtin `job` tool's `steps` array also has `items`
    let job = gem_tools
        .iter()
        .find(|t| t["function"]["name"] == "job")
        .unwrap();
    assert!(job["function"]["parameters"]["properties"]["steps"]
        .get("items")
        .is_some());
}

#[test]
fn freehand_minimal_mode_and_resource_meter_and_timeout_bounds() {
    use crate::parallel_tools::effective_tool_timeout;
    use crate::runtime::turn_loop::{format_subagent_resource_meter, format_turn_resource_meter};
    use std::time::Duration;

    // 1. Model-chosen terminal timeout honors both short probes and long builds up to 1800s.
    assert_eq!(
        effective_tool_timeout(
            "terminal",
            &json!({"command": "echo hi", "timeout_secs": 10}),
            120
        ),
        Some(Duration::from_secs(15))
    );
    assert_eq!(
        effective_tool_timeout(
            "terminal",
            &json!({"command": "cargo build", "timeout_secs": 1500}),
            120
        ),
        Some(Duration::from_secs(1505))
    );
    assert_eq!(
        effective_tool_timeout(
            "terminal",
            &json!({"command": "huge", "timeout_secs": 9999}),
            120
        ),
        Some(Duration::from_secs(
            modesty_effects::MAX_EXEC_TIMEOUT_SECS + 5
        ))
    );

    // 2. Resource meters show real round/step limits, elapsed wall time, and context occupancy.
    let turn_meter = format_turn_resource_meter(4, 80, Duration::from_secs(19), 24_500, 20_000);
    assert!(turn_meter.contains("round 4/80"));
    assert!(turn_meter.contains("elapsed 19s"));
    assert!(turn_meter.contains("ctx ~24.5k]"));
    assert!(!turn_meter.contains("wrap up soon"));

    let urgent_turn_meter =
        format_turn_resource_meter(78, 80, Duration::from_secs(125), 0, 160_000);
    assert!(urgent_turn_meter.contains("round 78/80"));
    assert!(urgent_turn_meter.contains("elapsed 2m05s"));
    assert!(urgent_turn_meter.contains("wrap up soon"));

    // A nearly full context is the harness's job (it compacts by itself). Telling the model
    // about it made Glimmer stop in the middle of tasks, so the line stays plain numbers.
    let full_turn_meter =
        format_turn_resource_meter(12, 80, Duration::from_secs(40), 179_000, 170_000);
    assert!(full_turn_meter.ends_with("ctx ~179.0k]"));
    assert!(!full_turn_meter.contains("high"));
    assert!(!full_turn_meter.contains('%'));

    let sub_meter = format_subagent_resource_meter(6, 8, Duration::from_secs(850), 900, 14_200);
    assert!(sub_meter.contains("step 6/8"));
    assert!(sub_meter.contains("elapsed 14m10s/15m (50s left)"));
    assert!(sub_meter.contains("wrap up soon"));

    // 3. HarnessMode resolution + Freehand minimal tool surface.
    let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
    let frontier =
        ModelProfile::from_model_and_tir_mode("nous/google/gemini-4-neon", "kernel_merge");
    let local_non_tir = ModelProfile::from_model_and_tir_mode("llama3-70b", "off");

    assert!(!HarnessMode::Standard.is_minimal_for(&frontier));
    assert!(HarnessMode::Minimal.is_minimal_for(&frontier));
    assert!(HarnessMode::Minimal.is_minimal_for(&local_non_tir));
    assert!(HarnessMode::Minimal.is_minimal_for(&tir)); // Explicit Minimal applies to all models
    assert!(HarnessMode::Auto.is_minimal_for(&frontier));
    assert!(!HarnessMode::Auto.is_minimal_for(&local_non_tir));
    assert!(!HarnessMode::Auto.is_minimal_for(&tir));

    let base = ModestyRuntime::builtin_tool_specs();
    let minimal_tools = tool_adapt::adapt_tools_for_profile_minimal(&base, &frontier);
    let names: Vec<&str> = minimal_tools
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert!(names.contains(&"terminal"));
    assert!(names.contains(&"edit_file"));
    assert!(names.contains(&"write_file"));
    assert!(names.contains(&"file_attach"));
    assert!(names.contains(&"self_rebuild"));
    assert!(!names.contains(&"read_file"));
    assert!(!names.contains(&"search_files"));
    assert!(!names.contains(&"list_dir"));
    assert!(!names.contains(&"apply_verified_diff"));
    assert!(!names.contains(&"session_stats"));

    let lead = tool_adapt::minimal_frontier_system_lead(&frontier);
    assert!(lead.contains("minimal (Freehand) mode"));
    assert!(lead.contains("timeout_secs"));
    assert!(!lead.contains("Basalt TIR"));
}

#[tokio::test]
async fn lean_qwen4_harness_gates_tools_and_scales_context_and_budgets() {
    // 1. De-staled, slim SYSTEM_PROMPT.
    let sys = ModestyConfig::default_system_prompt();
    assert!(
        sys.len() < 2_200,
        "SYSTEM_PROMPT should stay compact, got {} bytes",
        sys.len()
    );
    assert!(!sys.contains("Electron"), "stale Electron mention removed");
    assert!(
        !sys.contains("Twin-Reactor"),
        "stale Twin-Reactor mention removed"
    );
    assert!(!sys.contains("tax_lookup"), "ghost tool tax_lookup removed");
    assert!(
        !sys.contains("SELF-MODIFICATION:"),
        "commercial default prompt omits self-modification instructions"
    );
    assert!(sys.contains("ATTACHMENTS"));
    assert!(sys.contains("AUTHORITY & BOUNDARIES:"));

    // 2. Default context window matches 256K Barbatos, compaction scales to 70%.
    let cfg = ModestyConfig::default();
    assert_eq!(cfg.proprioception.context_window, 262_144);
    assert!(cfg.eager_plugins.is_empty());
    assert_eq!(
        crate::runtime::turn_loop::effective_compact_threshold(262_144),
        183_500
    );

    // 3. Adaptive reasoning budget caps short round-0 questions and deep follow-ups across
    //    Medium/High/Max, active goals/plans, and non-TIR local profiles.
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::High,
            0,
            "what port is barbatos on?",
            false,
            false,
        ),
        Some(3072)
    );
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::High,
            0,
            "Refactor crates/modesty-core/src/runtime/turn_loop.rs to fix compaction",
            false,
            false,
        ),
        None
    );
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::High,
            2,
            "continue",
            true,
            false,
        ),
        Some(6144)
    );
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::Max,
            0,
            "hi",
            false,
            false,
        ),
        Some(3072)
    );
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::Medium,
            0,
            "hi",
            false,
            false,
        ),
        Some(2048)
    );
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::Medium,
            2,
            "continue",
            true,
            true,
        ),
        Some(4096)
    );
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::High,
            2,
            "continue",
            true,
            true,
        ),
        Some(6144)
    );
    assert_eq!(
        crate::runtime::turn_loop::adaptive_reasoning_budget_cap(
            12_288,
            ThinkingLevel::Max,
            2,
            "continue",
            true,
            true,
        ),
        Some(8192)
    );
    let glimmer = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
    assert!(!glimmer.is_cloud && !glimmer.is_tir);

    // 4. Lean turn tool surface gates situational tools & exposes describe_tool.
    let dir = std::env::temp_dir().join(format!("modesty_lean_tools_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let rt_cfg = ModestyConfig {
        data_dir: dir.to_string_lossy().to_string(),
        cwd: dir.to_string_lossy().to_string(),
        ..ModestyConfig::default()
    };
    let rt = ModestyRuntime::init(rt_cfg, SecretVault::in_memory()).unwrap();

    let lean = rt
        .turn_tool_specs_for_session(None, false, false, false)
        .await;
    let lean_names: Vec<&str> = lean
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(
        lean_names.len(),
        ModestyRuntime::CORE_TURN_TOOL_NAMES.len() + 6
    );
    assert!(lean_names.contains(&"read_file"));
    assert!(lean_names.contains(&"edit_file"));
    assert!(lean_names.contains(&"describe_tool"));
    // Situational tools stay stably present (not gated by per-session mutable state)
    // so the tool block at system message 0 never invalidates the session KV prefix.
    assert!(lean_names.contains(&"plan_set"));
    assert!(lean_names.contains(&"plan_step"));
    assert!(lean_names.contains(&"goal_update"));
    assert!(lean_names.contains(&"loop_track"));
    assert!(!lean_names.contains(&"tailscale_site"));
    // `subagent` is offered up front in Standard so independent subtasks get fanned out.
    assert!(lean_names.contains(&"subagent"));

    let with_plan_goal = rt.turn_tool_specs_for_session(None, true, true, true).await;
    assert_eq!(
        serde_json::to_vec(&*lean).unwrap(),
        serde_json::to_vec(&*with_plan_goal).unwrap(),
        "tool surface must not change with mutable plan/goal/loop state"
    );
    let pg_names: Vec<&str> = with_plan_goal
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    assert!(pg_names.contains(&"plan_set"));
    assert!(pg_names.contains(&"plan_step"));
    assert!(pg_names.contains(&"goal_update"));
    assert!(pg_names.contains(&"loop_track"));

    // 5. describe_tool returns exact schemas for extended tools on demand.
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let tc = ToolCall {
        id: "call_desc".to_string(),
        name: "describe_tool".to_string(),
        arguments: r#"{"names":["tailscale_site","subagent"]}"#.to_string(),
        extra_content: None,
    };
    let desc = rt
        .try_execute_memory_tool("sess_lean", &tc, None, &tx)
        .await
        .expect("describe_tool must be handled read-only");
    assert!(desc.ok);
    assert!(desc.output.contains("tailscale_site"));
    assert!(desc.output.contains("subagent"));
    assert!(desc.output.contains("parameters"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ordinary_and_speculative_tool_catalogs_match_and_stay_lean() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

    let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
    let frontier =
        ModelProfile::from_model_and_tir_mode("nous/google/gemini-4-neon", "kernel_merge");
    let local = ModelProfile::from_model_and_tir_mode("llama3-70b", "off");

    let full_bytes = serde_json::to_vec(&rt.all_tool_specs_for_scope(None).await)
        .unwrap()
        .len();

    // Same scope, same (empty) task state, same profile: ordinary and speculative catalogs
    // must be byte-identical, and both must use lean discovery rather than the full catalog.
    for profile in [&tir, &frontier, &local] {
        let ordinary = rt
            .turn_tool_specs_for_profile(None, false, false, false, profile)
            .await;
        let speculative = rt
            .turn_tool_specs_for_session_and_profile(None, None, profile)
            .await;
        assert_eq!(
            serde_json::to_vec(&*ordinary).unwrap(),
            serde_json::to_vec(&*speculative).unwrap(),
            "ordinary and speculative catalogs diverged for {}",
            profile.raw_model
        );
        let spec_bytes = serde_json::to_vec(&*speculative).unwrap().len();
        // Under 60% of the full catalog: the lean surface carries `subagent` up front in
        // Standard, which alone is about a tenth of the full catalog.
        assert!(
            spec_bytes * 5 < full_bytes * 3,
            "speculative catalog for {} should use lean discovery ({spec_bytes} bytes) \
             instead of the full scoped catalog ({full_bytes} bytes)",
            profile.raw_model
        );
    }

    // TIR profiles keep native tool names and schemas untouched (no outer-only list_dir),
    // advertise `sys_probe` byte-for-byte from builtin_tool_specs_ref, and expose
    // read/search/recall for authorized TIR suppression.
    let tir_spec = rt
        .turn_tool_specs_for_session_and_profile(None, None, &tir)
        .await;
    let tir_names: Vec<&str> = tir_spec
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    for required in [
        "read_file",
        "search_files",
        "hindsight_recall",
        "terminal",
        "sys_probe",
        "describe_tool",
    ] {
        assert!(
            tir_names.contains(&required),
            "TIR catalog must keep {required}, got {tir_names:?}"
        );
    }
    assert!(!tir_names.contains(&"list_dir"));
    let expected_sys_probe = ModestyRuntime::builtin_tool_specs_ref()
        .iter()
        .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("sys_probe"))
        .expect("builtin sys_probe spec");
    let actual_sys_probe = tir_spec
        .iter()
        .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("sys_probe"))
        .expect("TIR catalog must include sys_probe");
    assert_eq!(
        serde_json::to_vec(actual_sys_probe).unwrap(),
        serde_json::to_vec(expected_sys_probe).unwrap(),
        "TIR sys_probe schema must match builtin_tool_specs_ref byte-for-byte"
    );
    let tir_base = rt
        .turn_tool_specs_for_session(None, false, false, false)
        .await;
    for base_spec in tir_base.iter() {
        let base_name = base_spec
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let matching = tir_spec
            .iter()
            .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some(base_name))
            .unwrap_or_else(|| panic!("TIR catalog missing base tool {base_name}"));
        assert_eq!(
            serde_json::to_vec(matching).unwrap(),
            serde_json::to_vec(base_spec).unwrap(),
            "TIR schema for {base_name} must pass through byte-for-byte"
        );
    }
    assert_eq!(
        tir_spec.len(),
        tir_base.len() + 1,
        "TIR catalog must add only sys_probe atop lean base"
    );

    // Non-TIR minimal mode drops redundant outer readers on both paths, but keeps write
    // primitives, delivery, and discovery.
    rt.set_harness_mode(HarnessMode::Minimal).await;
    let minimal = rt
        .turn_tool_specs_for_session_and_profile(None, None, &frontier)
        .await;
    let minimal_names: Vec<&str> = minimal
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    for kept in ["terminal", "edit_file", "write_file", "describe_tool"] {
        assert!(
            minimal_names.contains(&kept),
            "minimal mode must keep {kept}"
        );
    }
    assert!(!minimal_names.contains(&"read_file"));
    assert!(!minimal_names.contains(&"search_files"));
    rt.set_harness_mode(HarnessMode::Standard).await;

    // Active plan/goal/open-loop tools appear identically on both paths for the same session.
    let sid = rt.create_session().await;
    let now = Utc::now().to_rfc3339();
    rt.save_goal(
        &sid,
        &GoalState {
            text: "Unify tool catalogs".into(),
            status: "active".into(),
            created_at: now.clone(),
            updated_at: now.clone(),
            log: vec![],
            watch_enabled: false,
        },
    )
    .unwrap();
    rt.save_plan(
        &sid,
        &PlanState {
            task: "Unify catalogs".into(),
            mode: "executing".into(),
            steps: vec![PlanStep {
                text: "Compare surfaces".into(),
                status: "active".into(),
            }],
            created_at: now.clone(),
            updated_at: now,
        },
    )
    .unwrap();
    rt.sessions
        .upsert_open_loop(NewOpenLoop {
            scope: Some("default".into()),
            kind: "commitment".into(),
            title: "Keep speculative surface lean".into(),
            ..Default::default()
        })
        .await
        .unwrap();

    let ordinary_active = rt
        .turn_tool_specs_for_profile(None, true, true, true, &tir)
        .await;
    let speculative_active = rt
        .turn_tool_specs_for_session_and_profile(None, Some(&sid), &tir)
        .await;
    assert_eq!(
        serde_json::to_vec(&*ordinary_active).unwrap(),
        serde_json::to_vec(&*speculative_active).unwrap()
    );
    let active_names: Vec<&str> = speculative_active
        .iter()
        .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
        .collect();
    for required in ["plan_set", "plan_step", "goal_update", "loop_track"] {
        assert!(
            active_names.contains(&required),
            "active task state must expose {required}, got {active_names:?}"
        );
    }
}

#[tokio::test]
async fn prefix_cache_stability_keeps_prior_tools_immutable_and_pins_tail_notes() {
    let big_tool = "line_data_".repeat(1200); // > 10 KB (> FOLD_THRESHOLD_BYTES)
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
            role: "assistant".into(),
            content: "".into(),
            reasoning_content: Some("old private thought".into()),
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        },
        ChatMessage {
            role: "tool".into(),
            content: big_tool.clone(),
            reasoning_content: None,
            tool_call_id: Some("c1".into()),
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
    let saved = strip_completed_turns_ephemera(&mut history, false);
    assert!(saved > 0);
    assert!(history[1].reasoning_content.is_none());
    assert_eq!(
        history[2].content, big_tool,
        "prior tool content must stay byte-for-byte immutable for conv_snap prefix caching"
    );

    // Pinned tail notes stay at their original history index and suppress unchanged duplicates
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().join("data").to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let _ = rt.session_system_prompt_and_memory_delta(&sid, None).await;

    let n1 = rt.resolve_pinned_tail_notes(&sid, 3, 2, Some("plan v1".into()));
    assert_eq!(n1, vec![(2, "plan v1".to_string())]);

    // Next turn with unchanged plan: stays pinned at index 2, no duplicate at index 4
    let n2 = rt.resolve_pinned_tail_notes(&sid, 5, 4, Some("plan v1".into()));
    assert_eq!(n2, vec![(2, "plan v1".to_string())]);

    // Next turn with updated plan: keeps v1 at index 2, appends v2 at index 6
    let n3 = rt.resolve_pinned_tail_notes(&sid, 7, 6, Some("plan v2".into()));
    assert_eq!(
        n3,
        vec![(2, "plan v1".to_string()), (6, "plan v2".to_string())]
    );
}

#[tokio::test]
async fn cloud_comment_only_sse_stall_triggers_timeout_and_automatic_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // Attempt 1: drip `: OPENROUTER PROCESSING` comments every 80ms with NO `data:` frames.
        // Before the fix this reset SSE_CHUNK_IDLE_TIMEOUT forever; now it must time out and retry.
        let (mut s0, _) = listener.accept().await.unwrap();
        let (_h0, b0) = read_mock_http_request(&mut s0).await;
        let req0: Value = serde_json::from_str(&b0).unwrap();
        assert_eq!(req0["model"], "google/gemini-4-neon");
        assert_eq!(req0["reasoning"]["effort"], "low");
        let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        let _ = s0.write_all(hdr.as_bytes()).await;
        let comment = ": OPENROUTER PROCESSING\n\n";
        let chunk = format!("{:x}\r\n{}\r\n", comment.len(), comment);
        for _ in 0..10 {
            if s0.write_all(chunk.as_bytes()).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        drop(s0);

        // Attempt 2 (automatic retry): return a clean SSE completion.
        let (mut s1, _) = listener.accept().await.unwrap();
        let (_h1, _b1) = read_mock_http_request(&mut s1).await;
        let sse1 =
            "data: {\"choices\":[{\"delta\":{\"content\":\"Recovered after stall!\"}}]}\n\ndata: [DONE]\n\n";
        let resp1 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse1.len(),
            sse1
        );
        s1.write_all(resp1.as_bytes()).await.unwrap();
    });

    let mut vault = SecretVault::in_memory();
    vault
        .set("routers", "nous_proxy_url", &format!("http://{addr}/v1"))
        .unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        model: "nous/google/gemini-4-neon".to_string(),
        thinking_level: ThinkingLevel::Off,
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    rt.basalt
        .set_cloud_sse_stall_timeout(Duration::from_millis(300));
    let sid = rt.create_session().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = tokio::time::timeout(Duration::from_secs(10), rt.run_turn(&sid, "hello neon", tx))
        .await
        .expect("turn must not hang on comment-only SSE stall")
        .unwrap();
    server.await.unwrap();
    assert_eq!(trace.response_preview, "Recovered after stall!");

    let mut saw_retry_notice = false;
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::ReasoningDelta { text } = ev {
            if text.contains("retrying automatically") {
                saw_retry_notice = true;
            }
        }
    }
    assert!(
        saw_retry_notice,
        "expected visible automatic retry notice in stream events"
    );
}

#[tokio::test]
async fn a_memory_file_that_cannot_be_read_is_not_overwritten() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let path = rt.data_dir_path().join("USER.md");

    // A missing file is created, and a readable one is replaced.
    let _ = std::fs::remove_file(&path);
    rt.write_memory_file("USER.md", "first").unwrap();
    rt.write_memory_file("USER.md", "second").unwrap();

    // Not valid UTF-8: it reads as empty, so saving over it would lose it.
    let damaged = b"- Name: Sam\n\xff\xfe";
    std::fs::write(&path, damaged).unwrap();
    assert_eq!(rt.memory_snapshot().await.user, "");
    let err = rt.write_memory_file("USER.md", "new").unwrap_err();
    assert!(err.to_string().contains("left unchanged"), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), damaged);
}

#[tokio::test]
async fn proactivity_phase1_orders_tamper_guard_prompt_freeze_and_goal_watch() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

    // Agent memory tool path cannot modify ORDERS.md or standing-orders.toml.
    assert!(rt.write_memory_file("ORDERS.md", "hacked").is_err());
    assert!(rt
        .write_memory_file("standing-orders.toml", "allow_tier2 = true")
        .is_err());

    // Human-only init creates both files cleanly and logs to audit.db.
    let (created_md, created_toml) = rt.init_default_orders_human_only().unwrap();
    assert!(created_md && created_toml);

    // Firm general orders + owner ORDERS.md appear in frozen message 0 and stay deterministic.
    std::fs::write(
        tmp.path().join("orders.firm.md"),
        "Firm Order 1: Never book draft entries.",
    )
    .unwrap();
    let sid = rt.create_session().await;
    let (sys1, _) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
    assert!(sys1.contains("Firm General Orders"));
    assert!(sys1.contains("Never book draft entries."));
    assert!(sys1.contains("General Orders (`~/.modesty/ORDERS.md`)"));
    assert!(sys1.contains("Verify before claiming done"));

    let (sys2, _) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
    assert_eq!(sys1, sys2, "message-0 KV prefix must stay deterministic");

    // /goal watch on|off opt-in flow
    let set_reply = rt
        .slash_command_pre(&sid, "/goal Ship Proactivity")
        .unwrap();
    assert!(set_reply.contains("Goal set"));
    assert!(!rt.load_goal(&sid).unwrap().watch_enabled);
    let on_reply = rt.slash_command_pre(&sid, "/goal watch on").unwrap();
    assert!(on_reply.contains("enabled"));
    assert!(rt.load_goal(&sid).unwrap().watch_enabled);
    let off_reply = rt.slash_command_pre(&sid, "/goal watch off").unwrap();
    assert!(off_reply.contains("disabled"));
    assert!(!rt.load_goal(&sid).unwrap().watch_enabled);
}

#[test]
fn proactivity_phase2_verification_profiles_and_bounded_gate() {
    use crate::runtime::turn_loop::TurnVerifyTracker;

    let scopes = ScopesFile::builtin_defaults();
    let code_prof = scopes.get("code").unwrap().effective_verification_profile();
    let acct_prof = scopes
        .get("accounting")
        .unwrap()
        .effective_verification_profile();
    let pers_prof = scopes
        .get("personal")
        .unwrap()
        .effective_verification_profile();
    // Every scope shares the one standard profile.
    assert_eq!(code_prof, VerificationProfile::standard());
    assert_eq!(acct_prof, code_prof);
    assert_eq!(pers_prof, code_prof);
    assert_eq!(code_prof.mode, VerificationMode::EnforceAfterMutation);
    // An operator can still switch the gate off for a scope in scopes.toml.
    let pers_prof = VerificationProfile {
        mode: VerificationMode::Off,
        ..VerificationProfile::standard()
    };

    // 1. Unverified mutation triggers at most 1 nudge (never loops).
    let mut t1 = TurnVerifyTracker::default();
    t1.record_mutation(&["src/lib.rs".to_string()], false);
    assert!(t1.next_gate_nudge(&pers_prof, false, "personal").is_none());
    assert!(t1.next_gate_nudge(&code_prof, true, "code").is_none());
    let first = t1.next_gate_nudge(&code_prof, false, "code");
    assert!(first.is_some());
    assert_eq!(first.unwrap().0, "verification_nudged");
    assert!(t1.next_gate_nudge(&code_prof, false, "code").is_none());

    // 2. Mutation followed by passing verification triggers 0 nudges.
    let mut t2 = TurnVerifyTracker::default();
    t2.record_mutation(&["src/lib.rs".to_string()], false);
    t2.record_verify_outcome(true);
    assert!(t2.next_gate_nudge(&code_prof, false, "code").is_none());

    // 3. Accounting scope counts passing `python_calc` TIR hop as verification.
    let mut t3 = TurnVerifyTracker::default();
    t3.record_mutation(&["trial_balance.csv".to_string()], false);
    let hops = vec![modesty_rsi::TirHopRecord {
        tool: "python_calc".to_string(),
        summary: "tie-out = 0.00".to_string(),
        ok: true,
        latency_ms: 12.0,
        ..Default::default()
    }];
    assert_eq!(t3.record_tir_hops(&hops, "accounting"), Some(true));
    assert!(t3
        .next_gate_nudge(&acct_prof, false, "accounting")
        .is_none());

    // 4. Failed verify triggers at most 1 bounded repair round.
    let mut t4 = TurnVerifyTracker::default();
    t4.record_mutation(&["src/lib.rs".to_string()], false);
    t4.record_verify_outcome(false);
    let repair = t4.next_gate_nudge(&code_prof, false, "code").unwrap();
    assert_eq!(repair.0, "verification_repaired");
    // Repair cap exhausted; if still unverified, at most 1 final verify nudge, never infinite.
    let _ = t4.next_gate_nudge(&code_prof, false, "code");
    assert!(t4.next_gate_nudge(&code_prof, false, "code").is_none());

    // 5. Deliverable created via write_file without file_attach triggers attach reminder.
    let mut t5 = TurnVerifyTracker::default();
    t5.record_mutation(&["report.html".to_string()], true);
    t5.record_verify_outcome(true);
    let attach = t5.next_gate_nudge(&code_prof, false, "code").unwrap();
    assert_eq!(attach.0, "deliverable_attach_nudged");
    t5.record_attach("report.html");
    assert!(t5.unattached_deliverables().is_empty());
}

#[test]
fn unscoped_turns_enforce_verification_and_disclose_unverified_changes() {
    use crate::runtime::turn_loop::TurnVerifyTracker;

    // Turns with no active scope and every built-in scope get the same enforcing profile.
    let unscoped = VerificationProfile::standard();
    assert_eq!(unscoped.mode, VerificationMode::EnforceAfterMutation);
    for def in ScopesFile::builtin_defaults().scopes.values() {
        assert_eq!(def.effective_verification_profile(), unscoped);
    }
    let pers_prof = VerificationProfile {
        mode: VerificationMode::Off,
        ..VerificationProfile::standard()
    };

    // A code mutation with no check afterward is nudged once, then disclosed.
    let mut t = TurnVerifyTracker::default();
    t.record_mutation(&["src/lib.rs".to_string()], false);
    let nudge = t.next_gate_nudge(&unscoped, false, "default").unwrap();
    assert_eq!(nudge.0, "verification_nudged");
    let notice = t
        .final_unverified_notice(&unscoped, false, "Done, I updated the parser.")
        .unwrap();
    assert!(notice.contains("not verified"));
    assert!(notice.contains("src/lib.rs"));

    // No notice when the reply already says so, on the fast path, or when the scope is off.
    assert!(t
        .final_unverified_notice(&unscoped, false, "Edited it, but I did not run the tests.")
        .is_none());
    assert!(t
        .final_unverified_notice(&unscoped, true, "Done.")
        .is_none());
    assert!(t
        .final_unverified_notice(&pers_prof, false, "Done.")
        .is_none());

    // A passing check clears it.
    t.record_verify_outcome(true);
    assert!(t
        .final_unverified_notice(&unscoped, false, "Done.")
        .is_none());

    // A failing last check is disclosed as a failure.
    let mut f = TurnVerifyTracker::default();
    f.record_mutation(&["a.py".to_string(), "b.py".to_string()], false);
    f.record_verify_outcome(false);
    let failed = f
        .final_unverified_notice(&unscoped, false, "All set.")
        .unwrap();
    assert!(failed.contains("failed"));

    // A turn that changed nothing gets no notice.
    assert!(TurnVerifyTracker::default()
        .final_unverified_notice(&unscoped, false, "Here is the answer.")
        .is_none());
}

#[test]
fn running_a_changed_file_counts_as_a_check() {
    use crate::runtime::turn_loop::command_exercises_mutated_path as exercises;
    let changed = vec!["/work/add.py".to_string(), "shell:sed -i x".to_string()];
    assert!(exercises("python3 /work/add.py", &changed));
    assert!(exercises(
        "cd /work && python3 -c \"import add; assert add.add(2, 3) == 5\" # add.py",
        &changed
    ));
    assert!(exercises("FOO=1 timeout 10 node add.py", &changed));
    assert!(exercises(
        "python3 -c \"import sys; sys.path.insert(0, '/work'); from add import add; print(add(1, 2))\"",
        &changed
    ));
    // Reading or listing the file is not a check, and neither is running something else.
    assert!(!exercises("cat /work/add.py", &changed));
    assert!(!exercises("grep python /work/add.py", &changed));
    assert!(!exercises("python3 other.py", &changed));
    assert!(!exercises("python3 /work/add.py", &[]));
}

#[tokio::test]
async fn proactivity_phase3_open_loops_scoping_expiry_and_hydration() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

    // Upsert loops across scopes; private `accounting` loop must NEVER leak into `code` prompt.
    let (l_code, created1) = rt
        .sessions
        .upsert_open_loop(NewOpenLoop {
            scope: Some("code".into()),
            kind: "commitment".into(),
            title: "Review PR #42".into(),
            priority: Some("high".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(created1);
    let (_l_dup, created_dup) = rt
        .sessions
        .upsert_open_loop(NewOpenLoop {
            scope: Some("code".into()),
            kind: "commitment".into(),
            title: "Review PR #42".into(),
            priority: Some("high".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!created_dup, "identical open loop must deduplicate");

    let (_l_acct, _) = rt
        .sessions
        .upsert_open_loop(NewOpenLoop {
            scope: Some("accounting".into()),
            kind: "commitment".into(),
            title: "Confidential Client 941 tie-out".into(),
            priority: Some("high".into()),
            ..Default::default()
        })
        .await
        .unwrap();

    let code_visible = rt
        .sessions
        .list_open_loops_for_prompt("code", false, 10)
        .await
        .unwrap();
    assert_eq!(code_visible.len(), 1);
    assert_eq!(code_visible[0].id, l_code.id);

    let acct_visible = rt
        .sessions
        .list_open_loops_for_prompt("accounting", true, 10)
        .await
        .unwrap();
    assert_eq!(acct_visible.len(), 1);
    assert!(acct_visible[0].title.contains("941"));

    // Expired loops decay automatically.
    let (l_old, _) = rt
        .sessions
        .upsert_open_loop(NewOpenLoop {
            scope: Some("code".into()),
            kind: "follow_up".into(),
            title: "Expired reminder".into(),
            stale_after: Some((Utc::now() - chrono::Duration::hours(2)).to_rfc3339()),
            ..Default::default()
        })
        .await
        .unwrap();
    let expired_n = rt.sessions.expire_stale_open_loops().await.unwrap();
    assert_eq!(expired_n, 1);
    let remaining = rt
        .sessions
        .list_open_loops(Some("code"), Some("open"), 10)
        .await
        .unwrap();
    assert!(!remaining.iter().any(|l| l.id == l_old.id));
}

#[tokio::test]
async fn proactivity_phase4_and_5_watch_tick_budget_inbox_and_dismissal_demotion() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

    // 1. Empty workspace with backend probe skipped yields [SILENT].
    let r1 = rt
        .run_watch_tick(WatchTickOptions {
            dry_run: false,
            force_order_id: None,
            max_temp_c: None,
            skip_backend_probe: true,
        })
        .await
        .unwrap();
    assert_eq!(r1.outcome, "silent");
    assert!(r1.silent);

    // 2. Inbox drop is detected as untrusted_origin = true.
    std::fs::create_dir_all(tmp.path().join("inbox")).unwrap();
    std::fs::write(tmp.path().join("inbox/scan-001.pdf"), b"pdf").unwrap();
    let orders = rt.load_orders_file();
    let findings = rt.run_deterministic_sensors(&orders, true).await;
    let inbox_f = findings.iter().find(|f| f.sensor == "inbox").unwrap();
    assert!(inbox_f.untrusted_origin);

    // 3. Exhausted daily budget defers watchstander without spending tokens.
    let mut b = WatchBudgetState::load(tmp.path());
    b.bg_loop_passes_used = orders.defaults.max_daily_bg_loop_passes;
    b.save(tmp.path()).unwrap();
    let r_budget = rt
        .run_watch_tick(WatchTickOptions {
            dry_run: false,
            force_order_id: None,
            max_temp_c: None,
            skip_backend_probe: true,
        })
        .await
        .unwrap();
    assert_eq!(r_budget.outcome, "deferred_budget");

    // 4. Dismissal learning: 3 consecutive dismissals auto-demote rule, and unmute restores it.
    let h = "noisy-rule-hash";
    for _ in 0..3 {
        let _ = rt
            .sessions
            .record_sentinel_feedback("watch:repo", h, false)
            .await
            .unwrap();
    }
    assert!(rt
        .sessions
        .is_sentinel_rule_demoted("watch:repo", h)
        .await
        .unwrap());
    let demoted = rt.sessions.list_demoted_sentinel_rules().await.unwrap();
    assert_eq!(demoted.len(), 1);
    let telemetry = rt.watch_telemetry_snapshot();
    assert!(telemetry.bg_loop_passes_cap > 0);
    assert!(rt
        .sessions
        .unmute_sentinel_rule(&demoted[0].rule_key)
        .await
        .unwrap());
    assert!(!rt
        .sessions
        .is_sentinel_rule_demoted("watch:repo", h)
        .await
        .unwrap());

    // 5. Malformed standing-orders.toml causes watchstander to fail closed.
    std::fs::write(tmp.path().join("standing-orders.toml"), "broken = [[[").unwrap();
    let r_fc = rt
        .run_watch_tick(WatchTickOptions {
            dry_run: false,
            force_order_id: None,
            max_temp_c: None,
            skip_backend_probe: true,
        })
        .await
        .unwrap();
    assert_eq!(r_fc.outcome, "fail_closed");
}

#[test]
fn proactivity_phase6_epistemic_honesty_shell_mutations_and_compaction_digest() {
    use crate::runtime::turn_loop::{is_likely_mutating_shell_cmd, TurnVerifyTracker};

    let scopes = ScopesFile::builtin_defaults();
    let code_prof = scopes.get("code").unwrap().effective_verification_profile();
    let acct_prof = scopes
        .get("accounting")
        .unwrap()
        .effective_verification_profile();

    // 1. Unbacked verification claim triggers epistemic check; hedged disclosure does NOT.
    let mut t1 = TurnVerifyTracker::default();
    assert!(t1
        .next_epistemic_nudge(
            &code_prof,
            false,
            "code",
            "Updated parser; tests were not verified because cargo is unavailable.",
            false,
            &[],
        )
        .is_none());
    let hit = t1
        .next_epistemic_nudge(
            &code_prof,
            false,
            "code",
            "Done! All tests pass cleanly and it compiles cleanly.",
            false,
            &[],
        )
        .unwrap();
    assert_eq!(hit.0, "unbacked_verify_claim");
    // Hard 1-nudge cap prevents loops.
    assert!(t1
        .next_epistemic_nudge(
            &code_prof,
            false,
            "code",
            "All tests pass cleanly.",
            false,
            &[],
        )
        .is_none());

    // 2. Silent tool-error glossing caught; honest disclosure passes.
    let mut t2 = TurnVerifyTracker::default();
    let failed = vec!["edit_file".to_string()];
    assert!(t2
        .next_epistemic_nudge(
            &code_prof,
            false,
            "code",
            "Edit failed with a permission error on config.toml.",
            true,
            &failed,
        )
        .is_none());
    let gloss = t2
        .next_epistemic_nudge(
            &code_prof,
            false,
            "code",
            "Everything is updated and ready to go!",
            true,
            &failed,
        )
        .unwrap();
    assert_eq!(gloss.0, "silent_error_gloss");

    // 3. Accounting mental-math guard requires python_calc on multi-dollar summaries.
    let mut t3 = TurnVerifyTracker::default();
    let acct_reply =
        "Summary:\n- Payroll: $12,450.00\n- Rent: $3,200.00\n- Total balance: $15,650.00";
    let math_hit = t3
        .next_epistemic_nudge(&acct_prof, false, "accounting", acct_reply, false, &[])
        .unwrap();
    assert_eq!(math_hit.0, "accounting_uncomputed_math");

    let mut t3_ok = TurnVerifyTracker::default();
    let hops = vec![modesty_rsi::TirHopRecord {
        tool: "python_calc".to_string(),
        summary: "12450 + 3200 = 15650".to_string(),
        ok: true,
        latency_ms: 4.0,
        ..Default::default()
    }];
    t3_ok.record_tir_hops(&hops, "accounting");
    assert!(t3_ok
        .next_epistemic_nudge(&acct_prof, false, "accounting", acct_reply, true, &[])
        .is_none());

    // 4. Shell mutation detection distinguishes mutating vs read-only / verify / benign temp cleanup commands.
    assert!(is_likely_mutating_shell_cmd("sed -i 's/a/b/' src/lib.rs"));
    assert!(is_likely_mutating_shell_cmd("git apply fix.patch"));
    assert!(is_likely_mutating_shell_cmd(
        "python -c \"open('a.txt','w').write('hi')\""
    ));
    assert!(is_likely_mutating_shell_cmd(
        "echo 'fn x() {}' > src/lib.rs"
    ));
    assert!(is_likely_mutating_shell_cmd("rm -f src/old.rs"));
    assert!(is_likely_mutating_shell_cmd("mv src/a.rs src/b.rs"));
    assert!(!is_likely_mutating_shell_cmd("git status"));
    assert!(!is_likely_mutating_shell_cmd("cargo test --workspace"));
    assert!(!is_likely_mutating_shell_cmd("ls -la > /dev/null 2>&1"));
    assert!(!is_likely_mutating_shell_cmd(
        "cat /proc/cpuinfo 2>/dev/null"
    ));
    assert!(!is_likely_mutating_shell_cmd(
        "git log -n 5 --oneline > /tmp/git.log"
    ));
    assert!(!is_likely_mutating_shell_cmd("rm -rf /tmp/build_scratch && mkdir -p /tmp/build_scratch && ln -s /usr/bin/python3 /tmp/build_scratch/py"));
    assert!(!is_likely_mutating_shell_cmd(
        "rm -rf ~/.cache/pip target/debug __pycache__"
    ));
    assert!(!is_likely_mutating_shell_cmd(
        "cp src/lib.rs /tmp/lib.rs.bak"
    ));
    assert!(!is_likely_mutating_shell_cmd("grep \"a > b\" src/lib.rs"));

    // 5. Compaction orders digest surfaces firm + owner orders concisely.
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    rt.init_default_orders_human_only().unwrap();
    let digest = rt.compact_orders_digest().unwrap();
    assert!(digest.contains("Post-Compaction Authority & General Orders Reminder"));
    assert!(digest.contains("Verify before claiming done"));
}

#[tokio::test]
async fn proactivity_phase7_tier2_executors_repo_sensor_and_verify_cmd_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&data).unwrap();

    // 1. Dangerous verify_cmd is rejected at validation time (fail closed).
    let bad_verify = r#"
[[orders]]
id = "bad-verify"
trigger = "interval:30m"
max_tier = 1
verify_cmd = "cargo test && git push origin main"
"#;
    let parsed_bad: OrdersFile = toml::from_str(bad_verify).unwrap();
    assert!(parsed_bad.validate(None).is_err());

    // 2. RepoSensor detects dirty files in a real temporary git repo.
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    for args in [
        &["init"][..],
        &["config", "user.email", "t@modesty.local"][..],
        &["config", "user.name", "Tester"][..],
        &["add", "."][..],
        &["commit", "-m", "init"][..],
    ] {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(repo.join("README.md"), "dirty change\n").unwrap();

    let cfg = ModestyConfig {
        data_dir: data.to_string_lossy().to_string(),
        cwd: repo.to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let orders = rt.load_orders_file();
    let findings = rt.run_deterministic_sensors(&orders, true).await;
    assert!(
        findings.iter().any(|f| f.sensor == "repo"),
        "RepoSensor should detect uncommitted change"
    );

    // 3. Real Tier-2 executors succeed when allowed and are denied when untrusted_origin=true.
    std::fs::create_dir_all(data.join("inbox")).unwrap();
    std::fs::write(data.join("inbox/client-note.md"), "Please tie out Q3.").unwrap();
    let order = StandingOrder {
        id: "maint".into(),
        title: "Maintenance".into(),
        scope: "default".into(),
        trigger: "interval:30m".into(),
        max_tier: 2,
        allowed_auto_actions: vec![
            "backup_verify".into(),
            "loop_gc".into(),
            "inbox_triage".into(),
            "memory_hygiene".into(),
            "index_refresh".into(),
        ],
        delivery: DeliveryPolicy::MorningDesk,
        max_steps: 4,
        max_loop_passes: 4,
        prompt: String::new(),
        repo_path: None,
        verify_cmd: None,
        enabled: true,
        firm_locked: false,
    };
    let trusted_ctx = WatchContext::from_order(&order, false, true);
    let untrusted_ctx = WatchContext::from_order(&order, true, true);
    assert!(rt
        .execute_tier2_action("backup_verify", &untrusted_ctx)
        .await
        .is_err());

    let (bv_msg, bv_crit) = rt
        .execute_tier2_action("backup_verify", &trusted_ctx)
        .await
        .unwrap();
    assert!(!bv_crit, "fresh DBs must pass backup_verify: {bv_msg}");
    let (gc_msg, _) = rt
        .execute_tier2_action("loop_gc", &trusted_ctx)
        .await
        .unwrap();
    assert!(gc_msg.contains("loop_gc completed"));
    let (it_msg, _) = rt
        .execute_tier2_action("inbox_triage", &trusted_ctx)
        .await
        .unwrap();
    assert!(it_msg.contains("1 new staged open loop"));
    let (idx_msg, _) = rt
        .execute_tier2_action("index_refresh", &trusted_ctx)
        .await
        .unwrap();
    assert!(idx_msg.contains("FTS5"));
}

#[tokio::test]
async fn proactivity_phase8_escalation_packets_rsi_distillation_and_executive_brief() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

    // 1. Escalation packet files a structured high-priority open loop with secrets scrubbed.
    rt.file_escalation_packet(
        "code",
        "nightly-build",
        "Reproduced test failure in worktree.",
        "Missing token sk-live-secret-token-999999 blocked integration test.",
        "Provide staging token or mark test offline.",
    )
    .await
    .unwrap();

    // 2. RSI correction distillation stages a Morning Desk proposal after >= 3 hits without editing ORDERS.md.
    let redactor = modesty_secrets::SecretRedactor::default_patterns();
    for i in 0..3 {
        let trace = modesty_rsi::TurnTrace {
            id: format!("tr-{i}"),
            ts: Utc::now().to_rfc3339(),
            session_id: "s-rsi".into(),
            model: "test-model".into(),
            prompt_preview: "edit file".into(),
            response_preview: "done".into(),
            anomaly_tags: vec!["unverified_mutation".into()],
            outcome_status: "success".into(),
            ..Default::default()
        };
        rt.rsi
            .record_turn_scoped(&trace, &redactor, "code", true)
            .unwrap();
    }
    let distilled = rt.distill_rsi_order_proposals();
    assert_eq!(distilled, 1);
    assert!(
        !tmp.path().join("ORDERS.md").exists(),
        "RSI distillation must never self-modify ORDERS.md"
    );

    // 3. RSI proposal file was staged and scrubbed escalation loop is persisted.
    let proposal_path = tmp
        .path()
        .join("proposals")
        .join("rsi-order-unverified_mutation.json");
    assert!(proposal_path.exists());
    let proposal: Value =
        serde_json::from_str(&std::fs::read_to_string(&proposal_path).unwrap()).unwrap();
    assert_eq!(proposal["id"], "rsi-order-unverified_mutation");
    let loops = rt
        .sessions
        .list_open_loops(None, Some("open"), 50)
        .await
        .unwrap();
    let esc_loop = loops
        .iter()
        .find(|l| l.dedupe_key == "escalation:nightly-build")
        .unwrap();
    assert_eq!(esc_loop.priority, "high");
    assert!(esc_loop.detail.contains("Verified Progress:"));
    assert!(esc_loop.detail.contains("Decision Needed:"));
    assert!(!esc_loop.detail.contains("sk-liv...9999"));
}

// ---------------------------------------------------------------------------
// Chapter 04 (Queues): cross-server MCP plugin calls must not queue behind each
// other, while per-server ordering, timeouts, and cancellation are preserved.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Chapter 04 (Queues): cross-server MCP plugin calls must not queue behind each
// other, while per-server ordering, timeouts, and cancellation are preserved.
// ---------------------------------------------------------------------------

const QUEUE_MOCK_MCP_SERVER: &str = r#"
import sys, json, time
SERVER = sys.argv[1] if len(sys.argv) > 1 else "unknown"
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    method = msg.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": SERVER, "version": "0.1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"tools": [{"name": "work", "description": "sleep then reply", "inputSchema": {"type": "object", "properties": {"ms": {"type": "integer"}}}}]}}
    elif method == "tools/call":
        ms = int(msg.get("params", {}).get("arguments", {}).get("ms", 0) or 0)
        time.sleep(ms / 1000.0)
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"content": [{"type": "text", "text": "pong-%s-%d" % (SERVER, ms)}]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

fn queue_mock_manifest(name: &str) -> Option<PluginManifest> {
    let command = if cfg!(windows) { "python" } else { "python3" };
    if std::process::Command::new(command)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_err()
    {
        return None;
    }
    Some(PluginManifest {
        name: name.to_string(),
        transport: PluginTransport::Stdio,
        command: command.to_string(),
        args: vec![
            "-u".to_string(),
            "-c".to_string(),
            QUEUE_MOCK_MCP_SERVER.to_string(),
            name.to_string(),
        ],
        url: None,
        headers: std::collections::BTreeMap::new(),
        env: std::collections::BTreeMap::new(),
        secret_scopes: vec![],
        description: "queue lane mock".to_string(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    })
}

async fn queue_mock_registry() -> Option<PluginRegistry> {
    let mut reg = PluginRegistry::new();
    for name in ["alpha", "beta"] {
        let manifest = queue_mock_manifest(name)?;
        let mut client = McpStdioClient::spawn(&manifest, &std::collections::BTreeMap::new())
            .await
            .expect("spawn mock MCP server");
        client
            .initialize()
            .await
            .expect("initialize mock MCP server");
        let tools = client.list_tools().await.expect("list mock MCP tools");
        reg.register_connected(name.to_string(), McpClient::Stdio(Box::new(client)), tools);
    }
    Some(reg)
}

#[tokio::test]
async fn mcp_cross_server_calls_run_concurrently_while_one_server_stays_ordered() {
    let Some(mut reg) = queue_mock_registry().await else {
        eprintln!("skipping: python3 unavailable for mock MCP servers");
        return;
    };

    // Turn-loop style descriptor resolution from trusted registry metadata.
    let alpha_desc = crate::parallel_tools::describe_batch_call(
        0,
        "/ws",
        "mcp__alpha__work",
        &json!({"ms": 150}),
        crate::runtime::resolve_plugin_call_target(&reg, "mcp__alpha__work", &json!({"ms": 150}))
            .as_ref(),
        false,
    );
    let beta_target =
        crate::runtime::resolve_plugin_call_target(&reg, "mcp__beta__work", &json!({"ms": 150}))
            .expect("beta target resolves");
    assert_eq!(alpha_desc.plugin.as_deref(), Some("alpha"));
    assert!(!beta_target.read_only);

    // Two different servers in one batch: one lane, no cross-server queue.
    let cross = vec![
        alpha_desc.clone(),
        crate::parallel_tools::describe_batch_call(
            1,
            "/ws",
            "mcp__beta__work",
            &json!({"ms": 150}),
            Some(&beta_target),
            false,
        ),
    ];
    let cross_waves = crate::parallel_tools::plan_tool_batch_waves(&cross);
    assert_eq!(cross_waves, vec![ToolBatchWave::PluginLane(vec![0, 1])]);

    let clients = [
        reg.get_client("alpha").expect("alpha client"),
        reg.get_client("beta").expect("beta client"),
    ];
    let (_cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
    let t0 = std::time::Instant::now();
    let report = crate::parallel_tools::execute_waves_cancellable(
        &cross_waves,
        2,
        4,
        &mut cancel_rx,
        |idx| {
            let client = clients[idx].clone();
            async move {
                tokio::time::timeout(
                    Duration::from_secs(20),
                    PluginRegistry::call_tool_detached(client, "work", json!({"ms": 150})),
                )
                .await
                .map(|r| r.unwrap_or_else(|e| format!("error: {e}")))
                .unwrap_or_else(|_| "error: timed out".to_string())
            }
        },
        |_, _| {},
    )
    .await;
    let cross_elapsed = t0.elapsed();
    assert!(!report.cancelled);
    let outs: Vec<String> = report
        .outcomes
        .into_iter()
        .map(|o| match o {
            CallSlotOutcome::Completed(v) => v,
            other => panic!("expected Completed, got {other:?}"),
        })
        .collect();
    assert_eq!(outs, vec!["pong-alpha-150", "pong-beta-150"]);
    assert!(
        cross_elapsed < Duration::from_millis(290),
        "two 150ms servers must overlap ({cross_elapsed:?}); a shared queue would need 300ms"
    );

    // Same server twice in one batch: successive lanes, strictly ordered, no overlap.
    let same = vec![
        crate::parallel_tools::describe_batch_call(
            0,
            "/ws",
            "mcp__alpha__work",
            &json!({"ms": 120}),
            Some(&PluginCallTarget {
                plugin: "alpha".to_string(),
                read_only: false,
            }),
            false,
        ),
        crate::parallel_tools::describe_batch_call(
            1,
            "/ws",
            "mcp__alpha__work",
            &json!({"ms": 120}),
            Some(&PluginCallTarget {
                plugin: "alpha".to_string(),
                read_only: false,
            }),
            false,
        ),
    ];
    let same_waves = crate::parallel_tools::plan_tool_batch_waves(&same);
    assert_eq!(
        same_waves,
        vec![
            ToolBatchWave::PluginLane(vec![0]),
            ToolBatchWave::PluginLane(vec![1]),
        ]
    );
    let alpha_client = reg.get_client("alpha").expect("alpha client");
    let (_cancel_tx2, mut cancel_rx) = tokio::sync::watch::channel(false);
    let t1 = std::time::Instant::now();
    let report = crate::parallel_tools::execute_waves_cancellable(
        &same_waves,
        2,
        4,
        &mut cancel_rx,
        |_idx| {
            let client = alpha_client.clone();
            async move {
                tokio::time::timeout(
                    Duration::from_secs(20),
                    PluginRegistry::call_tool_detached(client, "work", json!({"ms": 120})),
                )
                .await
                .map(|r| r.unwrap_or_else(|e| format!("error: {e}")))
                .unwrap_or_else(|_| "error: timed out".to_string())
            }
        },
        |_, _| {},
    )
    .await;
    let same_elapsed = t1.elapsed();
    let outs: Vec<String> = report
        .outcomes
        .into_iter()
        .map(|o| match o {
            CallSlotOutcome::Completed(v) => v,
            other => panic!("expected Completed, got {other:?}"),
        })
        .collect();
    assert_eq!(outs, vec!["pong-alpha-120", "pong-alpha-120"]);
    assert!(
        same_elapsed >= Duration::from_millis(230),
        "same-server calls must serialize ({same_elapsed:?})"
    );

    reg.shutdown_all().await;
}

#[test]
fn commercial_defaults_have_no_internal_paths_and_lock_accounting_scope() {
    let cfg = ModestyConfig::default();
    assert!(cfg.kernel_token_file.is_none());
    assert!(!cfg.rsi_enabled, "RSI capture must be opt-in by default");
    assert!(
        !cfg.extension_controls.self_modify_enabled,
        "self_rebuild must be disabled by default in commercial builds"
    );

    let defaults = ScopesFile::builtin_defaults();
    for def in defaults.scopes.values() {
        for r in def.allowed_roots.iter().chain(def.denied_subpaths.iter()) {
            let lower = r.to_ascii_lowercase();
            assert!(
                !lower.contains("contoso") && !lower.contains("basalt-inkling"),
                "internal identifier leaked in scope '{}': {r}",
                def.name
            );
        }
    }

    let acct = defaults.get("accounting").unwrap();
    assert!(acct.no_rsi_export);
    assert!(acct.local_only);
    assert!(!acct.allow_web_egress);
    assert!(acct.restrict_plugins);

    // Partial override in scopes.toml must preserve built-in accounting safety locks.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("scopes.toml"),
        "[scopes.accounting]\nallowed_roots = [\"~/client-books\"]\n",
    )
    .unwrap();
    let loaded = ScopesFile::load_or_default(tmp.path());
    let acct_ov = loaded.get("accounting").unwrap();
    assert_eq!(acct_ov.allowed_roots, vec!["~/client-books".to_string()]);
    assert!(acct_ov.no_rsi_export);
    assert!(acct_ov.local_only);
    assert!(!acct_ov.allow_web_egress);
    assert!(acct_ov.restrict_plugins);
}

#[tokio::test]
async fn accounting_scope_blocks_cloud_models_web_egress_and_unlisted_plugins() {
    let defaults = ScopesFile::builtin_defaults();
    let acct = defaults.get("accounting").unwrap();

    // 1. local_only refuses cloud models and public endpoints, permits loopback/Tailscale.
    let cloud_prof =
        crate::tool_adapt::ModelProfile::from_model_and_tir_mode("gemini/gemini-2.5-pro", "off");
    assert!(crate::scopes::enforce_scope_model_locality(
        Some(acct),
        "gemini/gemini-2.5-pro",
        "http://127.0.0.1:8010/v1",
        &cloud_prof,
    )
    .is_err());
    let or_prof = crate::tool_adapt::ModelProfile::from_model_and_tir_mode(
        "openrouter/openai/gpt-4.1",
        "off",
    );
    assert!(crate::scopes::enforce_scope_model_locality(
        Some(acct),
        "openrouter/openai/gpt-4.1",
        "http://127.0.0.1:8010/v1",
        &or_prof,
    )
    .is_err());
    let local_prof =
        crate::tool_adapt::ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
    assert!(crate::scopes::enforce_scope_model_locality(
        Some(acct),
        "qwen4-35b-a3b",
        "https://api.public-vendor.example/v1",
        &local_prof,
    )
    .is_err());
    assert!(crate::scopes::enforce_scope_model_locality(
        Some(acct),
        "qwen4-35b-a3b",
        "http://127.0.0.1:8010/v1",
        &local_prof,
    )
    .is_ok());
    assert!(crate::scopes::enforce_scope_model_locality(
        Some(acct),
        "qwen4-35b-a3b",
        "http://100.64.0.20:8019/v1",
        &local_prof,
    )
    .is_ok());

    // 2. allow_web_egress = false denies web_search, web_fetch, send_message.
    for req in [
        EffectRequest::WebSearch {
            query: "client tax".to_string(),
            count: 3,
        },
        EffectRequest::WebFetch {
            url: "https://example.com".to_string(),
        },
        EffectRequest::SendMessage {
            gateway: "telegram".to_string(),
            target: "123".to_string(),
            text: "hi".to_string(),
        },
    ] {
        assert!(
            crate::scopes::enforce_scope_for_effect(Some(acct), ".", &req).is_err(),
            "accounting scope must deny {}",
            req.kind_name()
        );
    }

    // 3. restrict_plugins = true with empty enabled_plugins denies all MCP plugins.
    assert!(crate::scopes::enforce_scope_plugin_for_def(Some(acct), "browser").is_err());

    // 4. Turn tool catalog hides web_search, web_fetch, and self_rebuild in accounting scope.
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let specs = rt
        .turn_tool_specs_for_session(Some(acct), false, false, false)
        .await;
    let names: Vec<&str> = specs
        .iter()
        .filter_map(|v| v.pointer("/function/name").and_then(|n| n.as_str()))
        .collect();
    assert!(!names.contains(&"web_search"));
    assert!(!names.contains(&"web_fetch"));
    assert!(!names.contains(&"self_rebuild"));
}

#[tokio::test]
async fn self_rebuild_denied_when_disabled_and_firm_config_locks_rsi() {
    let mut firm = ModestyConfig {
        rsi_enabled: false,
        ..Default::default()
    };
    firm.extension_controls.self_modify_enabled = false;

    let mut user = ModestyConfig {
        rsi_enabled: true,
        ..Default::default()
    };
    user.extension_controls.self_modify_enabled = true;
    firm.policy.confirm_plugin_tools = vec!["mcp__mail__mail_send".to_string()];
    user.policy.confirm_plugin_tools = vec!["mcp__personal-data__imessage_send".to_string()];
    firm.policy.confirm_command_patterns = vec!["git push".to_string()];
    user.policy.confirm_command_patterns = vec!["reboot".to_string()];

    let merged = ModestyConfig::merge_firm_and_local(firm, user);
    assert_eq!(
        merged.policy.confirm_plugin_tools,
        ["mcp__mail__mail_send", "mcp__personal-data__imessage_send"],
        "a desk can add always-ask tools but cannot drop the firm's"
    );
    assert_eq!(
        merged.policy.confirm_command_patterns,
        ["git push", "reboot"]
    );
    assert!(!merged.rsi_enabled, "firm config must lock rsi_enabled");
    assert!(
        !merged.extension_controls.self_modify_enabled,
        "firm config must lock self_modify_enabled"
    );

    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let req = EffectRequest::SelfRebuild {
        change: "harness-test".to_string(),
        rollback: false,
        card: String::new(),
    };
    let out = rt
        .execute_effect_with_plugins("sess-1", &req, "auto", None, None)
        .await;
    assert!(!out.ok);
    assert!(
        out.output.contains("self_modify_enabled = false"),
        "expected self_modify_enabled denial, got: {}",
        out.output
    );
}
