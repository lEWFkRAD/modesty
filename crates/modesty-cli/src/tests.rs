use super::*;
use clap::Parser;

#[test]
fn cli_parses_five_pillar_subcommands() {
    let c1 = Cli::try_parse_from(["modesty", "audit", "verify", "--json"]).unwrap();
    assert!(matches!(
        c1.command,
        Some(Command::Audit {
            action: Some(AuditAction::Verify { json: true }),
            ..
        })
    ));

    let c2 = Cli::try_parse_from(["modesty", "scope", "list"]).unwrap();
    assert!(matches!(
        c2.command,
        Some(Command::Scope {
            action: ScopeAction::List { json: false }
        })
    ));

    let c3 = Cli::try_parse_from(["modesty", "rsi", "triage", "--dry-run"]).unwrap();
    assert!(matches!(
        c3.command,
        Some(Command::Rsi {
            action: RsiAction::Triage { dry_run: true, .. }
        })
    ));

    let c4 = Cli::try_parse_from(["modesty", "audit", "--limit", "5"]).unwrap();
    assert!(matches!(
        c4.command,
        Some(Command::Audit {
            limit: 5,
            action: None
        })
    ));

    let c5 = Cli::try_parse_from(["modesty", "checkpoint", "list", "sess-1", "--json"]).unwrap();
    assert!(matches!(
        c5.command,
        Some(Command::Checkpoint {
            action: Some(CheckpointAction::List { ref session, json: true })
        }) if session == "sess-1"
    ));

    let c6 = Cli::try_parse_from(["modesty", "checkpoint", "restore", "sess-1", "turn-2"]).unwrap();
    assert!(matches!(
        c6.command,
        Some(Command::Checkpoint {
            action: Some(CheckpointAction::Restore { ref session, ref turn })
        }) if session == "sess-1" && turn == "turn-2"
    ));

    // bare `modesty checkpoint` parses with action: None (lists most recent session)
    let c6b = Cli::try_parse_from(["modesty", "checkpoint"]).unwrap();
    assert!(matches!(
        c6b.command,
        Some(Command::Checkpoint { action: None })
    ));

    let c7 = Cli::try_parse_from(["modesty", "ui"]).unwrap();
    assert!(matches!(c7.command, Some(Command::Ui { .. })));

    let c8 = Cli::try_parse_from(["modesty", "gui"]).unwrap();
    assert!(matches!(c8.command, Some(Command::Ui { .. })));

    let c9 = Cli::try_parse_from(["modesty", "desktop"]).unwrap();
    assert!(matches!(c9.command, Some(Command::Ui { .. })));

    let c10 = Cli::try_parse_from([
        "modesty",
        "secret",
        "set",
        "telegram",
        "bot_token",
        "--stdin",
    ])
    .unwrap();
    assert!(matches!(
        c10.command,
        Some(Command::Secret {
            action: SecretAction::Set {
                ref scope,
                ref name,
                value: None,
                stdin: true
            }
        }) if scope == "telegram" && name == "bot_token"
    ));

    let c11 = Cli::try_parse_from(["modesty", "orders", "show", "--json"]).unwrap();
    assert!(matches!(
        c11.command,
        Some(Command::Orders {
            action: OrdersAction::Show { json: true }
        })
    ));

    let c12 = Cli::try_parse_from(["modesty", "orders", "init"]).unwrap();
    assert!(matches!(
        c12.command,
        Some(Command::Orders {
            action: OrdersAction::Init
        })
    ));

    let c13 = Cli::try_parse_from(["modesty", "watch", "tick", "--dry-run", "--json"]).unwrap();
    assert!(matches!(
        c13.command,
        Some(Command::Watch {
            action: WatchAction::Tick {
                dry_run: true,
                order: None,
                json: true
            }
        })
    ));

    let c14 = Cli::try_parse_from(["modesty", "watch", "status", "--json"]).unwrap();
    assert!(matches!(
        c14.command,
        Some(Command::Watch {
            action: WatchAction::Status { json: true }
        })
    ));

    let c15 = Cli::try_parse_from(["modesty", "update"]).unwrap();
    assert!(matches!(
        c15.command,
        Some(Command::Update {
            action: None,
            force: false,
            check: false,
            ..
        })
    ));

    let c16 = Cli::try_parse_from(["modesty", "update", "--check", "--repo", "lEWFkRAD/modesty"])
        .unwrap();
    assert!(matches!(
        c16.command,
        Some(Command::Update {
            action: None,
            check: true,
            ref repo,
            ..
        }) if repo.as_deref() == Some("lEWFkRAD/modesty")
    ));

    let c17 = Cli::try_parse_from(["modesty", "update", "install", "--github", "--force"]).unwrap();
    assert!(matches!(
        c17.command,
        Some(Command::Update {
            action: Some(update::UpdateAction::Install {
                github: true,
                force: true,
                ..
            }),
            ..
        })
    ));
}

#[test]
fn rust_log_parser_matches_level_tokens_not_module_substrings() {
    assert_eq!(parse_rust_log_level(""), Some(tracing::Level::WARN));
    assert_eq!(parse_rust_log_level("info"), Some(tracing::Level::INFO));
    assert_eq!(parse_rust_log_level("DEBUG"), Some(tracing::Level::DEBUG));
    assert_eq!(parse_rust_log_level("off"), None);
    // Module name contains "error", but directive level is warn — must NOT become ERROR!
    assert_eq!(
        parse_rust_log_level("my_error_tracker=warn"),
        Some(tracing::Level::WARN)
    );
    // Module name contains "trace", directive level is error — must be ERROR, not TRACE!
    assert_eq!(
        parse_rust_log_level("my_trace_helper=error"),
        Some(tracing::Level::ERROR)
    );
    // Multiple directives pick the most verbose requested level
    assert_eq!(
        parse_rust_log_level("modesty_core=info,hyper=warn"),
        Some(tracing::Level::INFO)
    );
}

#[test]
fn no_color_spec_and_te_ansi_formatting() {
    use std::ffi::OsStr;

    // Per no-color.org: unset or empty string does NOT disable color; non-empty DOES.
    assert!(!te_ansi::no_color_active(None));
    assert!(!te_ansi::no_color_active(Some(OsStr::new(""))));
    assert!(te_ansi::no_color_active(Some(OsStr::new("1"))));
    assert!(te_ansi::no_color_active(Some(OsStr::new("true"))));

    // te_ansi paint_with formatting
    assert_eq!(
        te_ansi::paint_with(true, "1;38;2;240;84;40", "MODESTY"),
        "\x1b[1;38;2;240;84;40mMODESTY\x1b[0m"
    );
    assert_eq!(
        te_ansi::paint_with(false, "1;38;2;240;84;40", "MODESTY"),
        "MODESTY"
    );

    // kv_led renders correct bar length (12 cells total) and clamps >100%
    let bar_mid = te_ansi::kv_led(50, 100, 12);
    let stripped_mid = sanitize_terminal_text(&bar_mid);
    assert_eq!(stripped_mid.chars().count(), 12);
    assert_eq!(stripped_mid.chars().filter(|&c| c == '▪').count(), 6);

    let bar_over = te_ansi::kv_led(500, 100, 12);
    let stripped_over = sanitize_terminal_text(&bar_over);
    assert_eq!(stripped_over.chars().filter(|&c| c == '▪').count(), 12);
}

#[test]
fn rsi_prompt_spec_and_fast_loop_cli_parsing_and_config_defaults() {
    let ps = Cli::try_parse_from([
        "modesty",
        "rsi",
        "prompt-spec",
        "--model",
        "glimmer-1.5-abliterated",
        "--harness-mode",
        "minimal",
        "--without-pinned-guardrails",
        "--json",
    ])
    .unwrap();
    assert!(matches!(
        ps.command,
        Some(Command::Rsi {
            action: RsiAction::PromptSpec {
                model: Some(ref m),
                harness_mode: Some(ref hm),
                without_pinned_guardrails: true,
                json: true
            }
        }) if m == "glimmer-1.5-abliterated" && hm == "minimal"
    ));

    let fl = Cli::try_parse_from(["modesty", "rsi", "fast-loop", "--dry-run"]).unwrap();
    assert!(matches!(
        fl.command,
        Some(Command::Rsi {
            action: RsiAction::FastLoop {
                dry_run: true,
                live_eval: false,
                base_url: None,
                model: None,
            }
        })
    ));

    let cfg = ModestyConfig {
        base_url: "http://127.0.0.1:8010/v1".to_string(),
        model: "glimmer-1.5-abliterated".to_string(),
        ..Default::default()
    };
    assert_eq!(
        resolve_fast_loop_defaults(&cfg, None, None),
        (
            "http://127.0.0.1:8010".to_string(),
            "glimmer-1.5-abliterated".to_string()
        )
    );
    assert_eq!(
        resolve_fast_loop_defaults(&cfg, Some("http://127.0.0.1:8019"), Some("custom-m")),
        ("http://127.0.0.1:8019".to_string(), "custom-m".to_string())
    );
}

#[tokio::test]
async fn rsi_prompt_spec_readonly_respects_flags_and_spawns_zero_plugins() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(data_dir.join("plugins")).unwrap();
    // Write a fake plugin manifest to confirm load_plugins=false never spawns it.
    std::fs::write(
        data_dir.join("plugins").join("bad-plugin.toml"),
        "name = \"bad\"\nenabled = true\ncommand = \"/nonexistent/mcp-bin\"\n",
    )
    .unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        model: "glimmer-1.5-abliterated".to_string(),
        harness_mode: HarnessMode::Minimal,
        base_url: "http://127.0.0.1:8010/v1".to_string(),
        ..Default::default()
    };
    cfg.save_to(&data_dir.join("config.toml")).unwrap();
    std::fs::write(
        data_dir.join("pinned_guardrails.json"),
        serde_json::json!({
            "version": 1,
            "rules": [{
                "id": "rule_1",
                "text": "- **Verify Edits**: Run tests after edits.",
                "status": "active",
                "promoted_at": "2026-12-21T10:00:00Z",
                "last_eval_delta": 0.2
            }]
        })
        .to_string(),
    )
    .unwrap();

    let cli = Cli::try_parse_from([
        "modesty",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--cwd",
        tmp.path().to_str().unwrap(),
    ])
    .unwrap();

    let with_pinned = build_rsi_prompt_spec_readonly(&cli, None, None, false)
        .await
        .unwrap();
    assert_eq!(with_pinned.model, "glimmer-1.5-abliterated");
    assert_eq!(with_pinned.harness_mode, HarnessMode::Minimal);
    assert!(with_pinned.pinned_guardrails_block.is_some());
    assert!(with_pinned
        .system_prompt
        .contains("## Pinned RSI Guardrails (auto-verified)"));
    assert!(!with_pinned
        .base_system_prompt
        .contains("## Pinned RSI Guardrails (auto-verified)"));

    let without_pinned =
        build_rsi_prompt_spec_readonly(&cli, Some("qwen4-35b-a3b"), Some("standard"), true)
            .await
            .unwrap();
    assert_eq!(without_pinned.model, "qwen4-35b-a3b");
    assert_eq!(without_pinned.harness_mode, HarnessMode::Standard);
    assert!(without_pinned.pinned_guardrails_block.is_none());
    assert_eq!(
        without_pinned.system_prompt,
        without_pinned.base_system_prompt
    );
}

#[test]
fn cli_parses_update_signing_and_verify_flags() {
    let keygen = Cli::try_parse_from([
        "modesty",
        "update",
        "keygen",
        "--out",
        "/tmp/release.pem",
        "--key-id",
        "onyx-2026",
        "--json",
    ])
    .unwrap();
    assert!(matches!(
        keygen.command,
        Some(Command::Update {
            action: Some(update::UpdateAction::Keygen {
                ref out,
                key_id: Some(ref kid),
                json: true,
            }),
            ..
        }) if out == std::path::Path::new("/tmp/release.pem") && kid == "onyx-2026"
    ));

    let sign = Cli::try_parse_from([
        "modesty",
        "update",
        "sign-manifest",
        "--key",
        "/tmp/release.pem",
        "--manifest",
        "/tmp/manifest.json",
    ])
    .unwrap();
    assert!(matches!(
        sign.command,
        Some(Command::Update {
            action: Some(update::UpdateAction::SignManifest {
                ref key,
                manifest: Some(ref m),
                ..
            }),
            ..
        }) if key == std::path::Path::new("/tmp/release.pem")
            && m == std::path::Path::new("/tmp/manifest.json")
    ));

    let check_dev =
        Cli::try_parse_from(["modesty", "update", "check", "--allow-unsigned-dev"]).unwrap();
    assert!(matches!(
        check_dev.command,
        Some(Command::Update {
            action: Some(update::UpdateAction::Check {
                allow_unsigned_dev: true,
                ..
            }),
            ..
        })
    ));

    let install_dev =
        Cli::try_parse_from(["modesty", "update", "install", "--allow-unsigned-dev"]).unwrap();
    assert!(matches!(
        install_dev.command,
        Some(Command::Update {
            action: Some(update::UpdateAction::Install {
                allow_unsigned_dev: true,
                ..
            }),
            ..
        })
    ));
}

#[test]
fn work_list_reads_the_local_record_and_gives_stored_paths() {
    let c = Cli::try_parse_from(["modesty", "work", "list", "--pinned", "--limit", "6"]).unwrap();
    assert!(matches!(
        c.command,
        Some(Command::Work {
            action: WorkAction::List {
                pinned: true,
                group: None,
                limit: 6
            }
        })
    ));
    let list = |pinned: bool| WorkAction::List {
        pinned,
        group: None,
        limit: 24,
    };

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    // No record yet: an empty list, and no database is created by asking.
    assert!(work_rows(&data, list(false)).unwrap().is_empty());
    assert!(!data.join("sessions.db").exists());

    let picture = dir.path().join("ridge.png");
    std::fs::write(&picture, b"png-bytes").unwrap();
    let say = |role: &str, content: &str| modesty_core::ChatMessage {
        role: role.into(),
        content: content.into(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    let rt = current_thread_rt().unwrap();
    rt.block_on(async {
        let store = modesty_core::SessionStore::open(&data.join("sessions.db")).unwrap();
        let sid = store.create_session("Lisbon trip").await.unwrap();
        store.append_message(&sid, &say("user", "Build a budget page")).await.unwrap();
        store
            .append_message(
                &sid,
                &say("assistant", "```html\n<html><head><title>Budget</title></head><body>1</body></html>\n```"),
            )
            .await
            .unwrap();
        let mut call = say("assistant", "");
        call.tool_calls = Some(serde_json::json!([{ "id": "c1", "type": "function", "function": {
            "name": "file_attach",
            "arguments": serde_json::json!({ "path": picture.to_string_lossy(), "label": "Dusk ridge" }).to_string()
        }}]));
        let mut done = say("tool", "attached ridge.png");
        done.name = Some("file_attach".into());
        done.tool_call_id = Some("c1".into());
        store.append_message(&sid, &call).await.unwrap();
        store.append_message(&sid, &done).await.unwrap();
        let (assets, _) = store
            .list_assets(modesty_core::AssetQuery { limit: 10, ..Default::default() })
            .await
            .unwrap();
        let ridge = assets.iter().find(|a| a.title == "Dusk ridge").unwrap();
        store.set_asset_pinned(&ridge.id, true).await.unwrap();
    });
    drop(rt);

    let all = work_rows(&data, list(false)).unwrap();
    assert_eq!(all.len(), 2);
    let pinned = work_rows(&data, list(true)).unwrap();
    assert_eq!(pinned.len(), 1);
    let row = &pinned[0];
    assert_eq!(row["title"], "Dusk ridge");
    assert_eq!(row["group"], "picture");
    assert_eq!(row["chat"], "Lisbon trip");
    let stored = std::path::PathBuf::from(row["path"].as_str().unwrap());
    assert_eq!(std::fs::read(&stored).unwrap(), b"png-bytes");
    assert!(stored.starts_with(&data));
    // A page written in the chat has no file of its own.
    let page = all.iter().find(|r| r["title"] == "Budget").unwrap();
    assert!(page["path"].is_null());
}
