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
