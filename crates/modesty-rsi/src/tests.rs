use super::*;
use chrono::Utc;
use rusqlite::Connection;
use std::path::PathBuf;

fn redactor() -> modesty_secrets::SecretRedactor {
    modesty_secrets::SecretRedactor::default_patterns()
}

fn sample_trace(id: &str, session: &str, tools: u32) -> TurnTrace {
    TurnTrace {
        id: id.to_string(),
        ts: Utc::now().to_rfc3339(),
        session_id: session.to_string(),
        model: "kling-mini".to_string(),
        prompt_preview: "hello".to_string(),
        response_preview: "world".to_string(),
        prompt_tokens: 100,
        completion_tokens: 200,
        context_tokens: 300,
        peak_prompt_tokens: 100,
        cached_prompt_tokens: 50,
        reasoning_tokens: 8,
        decode_tok_s: 42.0,
        tir_hops: vec![TirHopRecord {
            tool: "grep".to_string(),
            summary: "found".to_string(),
            ok: true,
            latency_ms: 1.0,
            ..Default::default()
        }],
        kv_rollbacks: 1,
        kv_tokens_reclaimed: 5,
        kv_folds: 1,
        kv_tokens_saved: 7,
        outer_kv_tokens_saved: 0,
        client_tool_calls: tools,
        tir_bypass_candidates: None,
        verified_diff_applied: true,
        user_feedback: None,
        anomaly_tags: Vec::new(),
        outcome_status: "success".to_string(),
        tool_error_count: 0,
        tool_recovery_count: 0,
        verify_cmd_passed: None,
        user_corrected_next: false,
        turn_wall_ms: 1200,
    }
}

#[test]
fn active_rsi_tags_anomalies_and_prioritizes_export() {
    let dir = tempfile::tempdir().unwrap();
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();
    let mut clean = sample_trace("clean", "s", 1);
    clean.decode_tok_s = 320.0;
    clean.ts = "2026-11-30T20:01:00Z".to_string();

    let mut bypass = sample_trace("bypass", "s", 12);
    bypass.tir_hops.clear();
    bypass.decode_tok_s = 95.0;
    bypass.ts = "2026-11-30T20:00:00Z".to_string();

    store.record_turn(&clean, &r).unwrap();
    store.record_turn(&bypass, &r).unwrap();
    let sc = store.scorecard(10).unwrap();
    assert_eq!(sc.anomalous_turns, 1);
    assert!(sc
        .anomaly_counts
        .iter()
        .any(|(k, v)| k == "tir_bypass_burst" && *v == 1));
    assert!(sc
        .anomaly_counts
        .iter()
        .any(|(k, v)| k == "low_decode_tps" && *v == 1));
    assert!((sc.kv_cache_hit_pct - 50.0).abs() < 1e-6);

    let out = dir.path().join("prio.jsonl");
    store.export_jsonl(&out, 10, &r).unwrap();
    let first_line = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    let first: TurnTrace = serde_json::from_str(&first_line).unwrap();
    assert_eq!(first.id, "bypass");
}

#[test]
fn cloud_and_non_tir_models_skip_tir_bypass_and_decode_tps_anomalies() {
    for model in [
        "nous/anthropic/claude-sonnet-4.6",
        "openrouter/openai/gpt-4.1",
        "gemini/gemini-2.5-pro",
        "qwen3-32b",
        "dual-motor",
        "barbatos",
        "cosd-collab",
    ] {
        let mut t = sample_trace("cloud", "s", 14);
        t.model = model.to_string();
        t.tir_hops.clear();
        t.decode_tok_s = 45.0;
        t.kv_rollbacks = 0;
        let tags = classify_anomalies(&t);
        assert!(
            tags.is_empty(),
            "expected no false TIR anomalies for {model}, got {tags:?}"
        );
    }

    // Default local qwen4-35b-a3b on Barbatos IS TIR-capable and uses an 80 tok/s floor.
    let mut q4 = sample_trace("q4", "s", 14);
    q4.model = "qwen4-35b-a3b".to_string();
    q4.tir_hops.clear();
    q4.decode_tok_s = 45.0;
    let q4_tags = classify_anomalies(&q4);
    assert!(q4_tags.iter().any(|t| t == "tir_bypass_burst"));
    assert!(q4_tags.iter().any(|t| t == "low_decode_tps"));

    // Normal qwen4 variance (95 tok/s) should NOT fire low_decode_tps, whereas inkling2-mini should.
    q4.decode_tok_s = 95.0;
    let q4_ok_tags = classify_anomalies(&q4);
    assert!(!q4_ok_tags.iter().any(|t| t == "low_decode_tps"));

    // Tiny completions (< 100 tokens) should NOT fire low_decode_tps.
    let mut short_turn = sample_trace("short", "s", 0);
    short_turn.model = "inkling2-mini".to_string();
    short_turn.completion_tokens = 42;
    short_turn.decode_tok_s = 35.0;
    assert!(!classify_anomalies(&short_turn)
        .iter()
        .any(|t| t == "low_decode_tps"));

    // Pure non-TIR outer calls (e.g. MCP/browser with tir_bypass_candidates = Some(0)) must NOT fire tir_bypass_burst.
    let mut mcp_only = sample_trace("mcp", "s", 14);
    mcp_only.model = "qwen4-35b-a3b".to_string();
    mcp_only.tir_hops.clear();
    mcp_only.tir_bypass_candidates = Some(0);
    mcp_only.decode_tok_s = 150.0;
    assert!(!classify_anomalies(&mcp_only)
        .iter()
        .any(|t| t == "tir_bypass_burst"));
}

#[test]
fn scorecard_bounds_corrupt_kv_tokens_saved_outlier() {
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();
    let mut corrupt = sample_trace("corrupt", "s", 2);
    corrupt.prompt_tokens = 100_000;
    corrupt.completion_tokens = 10_000;
    corrupt.kv_tokens_saved = 1_610_020_918;
    corrupt.outer_kv_tokens_saved = 4_000;
    corrupt.decode_tok_s = 250.0;
    store.record_turn(&corrupt, &r).unwrap();
    let sc = store.scorecard(10).unwrap();
    assert_eq!(sc.total_kv_tokens_saved, 110_000);
    assert_eq!(sc.total_outer_kv_tokens_saved, 4_000);
    assert!(sc.kv_savings_pct <= 100.0 && sc.kv_savings_pct > 0.0);
}

#[test]
fn redaction_scrubs_previews() {
    let store = RsiStore::in_memory().unwrap();
    let mut t = sample_trace("t1", "s1", 3);
    t.prompt_preview = "token sk-test1234567890abcdef".to_string();
    store.record_turn(&t, &redactor()).unwrap();
    let recent = store.recent(1).unwrap();
    assert_eq!(recent.len(), 1);
    assert!(!recent[0].prompt_preview.contains("sk-test1234567890abcdef"));
}

#[test]
fn scrub_pii_and_secrets_redacts_ein_cards_phones_and_labeled_tins() {
    let r = redactor();
    // EIN, dashed SSN, labeled 9-digit SSN/ITIN/EIN, Luhn-valid Visa/Amex, US phones
    let input = "Client EIN 12-3456789, SSN 123-45-6789, ssn: 987654321, itin=912345678, \
                 card 4111-1111-1111-1111, amex 3782 822463 10005, phone (555) 234-5678, \
                 alt +1-555-867-5309, date 2026-12-22, version 1.2.3, nonluhn 4111-1111-1111-1112";
    let scrubbed = scrub_pii_and_secrets(input, &r);
    assert!(!scrubbed.contains("12-3456789"), "EIN leaked: {scrubbed}");
    assert!(scrubbed.contains("[PII-EIN]"), "{scrubbed}");
    assert!(!scrubbed.contains("123-45-6789"), "SSN leaked: {scrubbed}");
    assert!(
        !scrubbed.contains("987654321"),
        "labeled SSN leaked: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("912345678"),
        "labeled ITIN leaked: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("4111-1111-1111-1111"),
        "Visa leaked: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("3782 822463 10005"),
        "Amex leaked: {scrubbed}"
    );
    assert!(scrubbed.contains("[PII-CARD]"), "{scrubbed}");
    assert!(
        !scrubbed.contains("(555) 234-5678"),
        "Phone 1 leaked: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("555-867-5309"),
        "Phone 2 leaked: {scrubbed}"
    );
    assert!(scrubbed.contains("[PII-PHONE]"), "{scrubbed}");
    // Benign values stay intact
    assert!(
        scrubbed.contains("2026-12-22"),
        "ISO date mangled: {scrubbed}"
    );
    assert!(scrubbed.contains("1.2.3"), "version mangled: {scrubbed}");
    assert!(
        scrubbed.contains("4111-1111-1111-1112"),
        "non-Luhn number should not trigger card redaction: {scrubbed}"
    );
}

#[test]
fn scorecard_math() {
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();
    store.record_turn(&sample_trace("a", "s", 2), &r).unwrap();
    store.record_turn(&sample_trace("b", "s", 6), &r).unwrap();
    let sc = store.scorecard(10).unwrap();
    assert_eq!(sc.total_turns, 2);
    assert_eq!(sc.total_tir_hops, 2);
    assert_eq!(sc.tir_ok_hops, 2);
    assert!((sc.mean_client_tools_per_turn - 4.0).abs() < 1e-9);
    assert_eq!(sc.p90_client_tools_per_turn, 6);
    assert!((sc.pct_bursts_5plus - 50.0).abs() < 1e-9);
}

#[test]
fn latest_feedback_marks_latest_turn() {
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();
    let mut t1 = sample_trace("t1", "sess", 1);
    t1.ts = "2024-01-01T00:00:00Z".to_string();
    let mut t2 = sample_trace("t2", "sess", 1);
    t2.ts = "2024-01-02T00:00:00Z".to_string();
    store.record_turn(&t1, &r).unwrap();
    store.record_turn(&t2, &r).unwrap();
    let id = store.set_latest_feedback("sess", "good").unwrap();
    assert_eq!(id.as_deref(), Some("t2"));
    let sc = store.scorecard(10).unwrap();
    assert_eq!(sc.feedback_good, 1);
}

#[test]
fn export_jsonl_writes_lines() {
    let dir = tempfile::tempdir().unwrap();
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();
    store.record_turn(&sample_trace("x", "s", 1), &r).unwrap();
    let out = dir.path().join("out.jsonl");
    let n = store.export_jsonl(&out, 10, &r).unwrap();
    assert_eq!(n, 1);
    let content = std::fs::read_to_string(&out).unwrap();
    assert_eq!(content.lines().count(), 1);
}

#[test]
fn scorecard_excludes_pre_migration_untracked_cache_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_rsi.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE turns (
                    id TEXT PRIMARY KEY,
                    ts TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    model TEXT NOT NULL,
                    prompt_preview TEXT NOT NULL,
                    response_preview TEXT NOT NULL,
                    prompt_tokens INTEGER NOT NULL,
                    completion_tokens INTEGER NOT NULL,
                    cached_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                    decode_tok_s REAL NOT NULL,
                    tir_hops TEXT NOT NULL,
                    kv_rollbacks INTEGER NOT NULL,
                    kv_tokens_reclaimed INTEGER NOT NULL,
                    kv_folds INTEGER NOT NULL,
                    kv_tokens_saved INTEGER NOT NULL,
                    client_tool_calls INTEGER NOT NULL,
                    verified_diff_applied INTEGER NOT NULL,
                    feedback TEXT,
                    anomaly_tags TEXT NOT NULL DEFAULT '[]'
                );",
        )
        .unwrap();
        // Pre-migration legacy row with 0 cached tokens across 10,000 prompt tokens.
        conn.execute(
                "INSERT INTO turns VALUES ('legacy','2026-11-30T00:00:00Z','s0','m','p','r',10000,50,0,0,200.0,'[]',0,0,0,0,1,0,NULL,'[]')",
                [],
            )
            .unwrap();
        // Post-instrumentation hit row (900 / 1000).
        conn.execute(
                "INSERT INTO turns VALUES ('hit','2026-11-30T01:00:00Z','s1','m','p','r',1000,50,900,0,250.0,'[]',0,0,0,0,1,0,NULL,'[]')",
                [],
            )
            .unwrap();
        // Post-instrumentation legitimate cold-start miss (0 / 1000).
        conn.execute(
                "INSERT INTO turns VALUES ('cold','2026-11-30T02:00:00Z','s2','m','p','r',1000,50,0,0,250.0,'[]',0,0,0,0,1,0,NULL,'[]')",
                [],
            )
            .unwrap();
    }
    let store = RsiStore::open(&db_path).unwrap();
    let sc = store.scorecard(10).unwrap();
    assert_eq!(sc.total_turns, 3);
    assert_eq!(sc.total_cached_prompt_tokens, 900);
    // 900 / (1000 + 1000) = 45.0%, excluding the 10,000-token pre-migration row.
    assert!((sc.kv_cache_hit_pct - 45.0).abs() < 1e-6);
}

#[test]
fn run_train_dry_run() {
    let cfg = RsiTrainConfig {
        script_path: PathBuf::from("/tmp/script.py"),
        python_bin: PathBuf::from("python3"),
        out_dir: PathBuf::from("/tmp/out"),
        extra_args: vec!["--foo".to_string()],
    };
    let res = run_train(&cfg, true).unwrap();
    assert!(res.dry_run);
    assert!(res.command.contains("/tmp/script.py"));
    assert!(res.command.contains("--foo"));
}

#[test]
fn session_turns_returns_chronological_traces_with_prefix_fallback() {
    let store = RsiStore::in_memory().unwrap();
    let red = modesty_secrets::SecretRedactor::default_patterns();
    let mk = |id: &str, ts: &str, sid: &str, hops: usize, outer: u32| TurnTrace {
        id: id.into(),
        ts: ts.into(),
        session_id: sid.into(),
        model: "inkling2-mini".into(),
        prompt_preview: format!("prompt {id}"),
        response_preview: "ok".into(),
        prompt_tokens: 1000,
        completion_tokens: 100,
        cached_prompt_tokens: 800,
        reasoning_tokens: 50,
        decode_tok_s: 250.0,
        tir_hops: (0..hops)
            .map(|i| TirHopRecord {
                tool: "fs_inspect".into(),
                summary: format!("hop {i}"),
                ok: true,
                latency_ms: 2.0,
                ..Default::default()
            })
            .collect(),
        kv_rollbacks: 0,
        kv_tokens_reclaimed: 0,
        kv_folds: 0,
        kv_tokens_saved: 0,
        outer_kv_tokens_saved: 0,
        client_tool_calls: outer,
        tir_bypass_candidates: None,
        verified_diff_applied: false,
        user_feedback: None,
        anomaly_tags: Vec::new(),
        ..Default::default()
    };

    store
        .record_turn(
            &mk("t1", "2026-12-04T12:00:00Z", "f0a044e9-1111", 3, 2),
            &red,
        )
        .unwrap();
    store
        .record_turn(&mk("t2", "2026-12-04T12:01:00Z", "other-sess", 9, 9), &red)
        .unwrap();
    store
        .record_turn(
            &mk("t3", "2026-12-04T12:02:00Z", "f0a044e9-1111", 1, 5),
            &red,
        )
        .unwrap();

    let exact = store.session_turns("f0a044e9-1111", 10).unwrap();
    assert_eq!(exact.len(), 2);
    assert_eq!(exact[0].id, "t1");
    assert_eq!(exact[0].tir_hops.len(), 3);
    assert_eq!(exact[1].id, "t3");
    assert_eq!(exact[1].client_tool_calls, 5);

    let by_prefix = store.session_turns("f0a044e9", 10).unwrap();
    assert_eq!(by_prefix.len(), 2);
    assert_eq!(by_prefix[1].id, "t3");

    // SQL LIKE wildcards must be escaped so "%%%%%%" cannot leak all sessions
    assert!(store.session_turns("%%%%%%", 10).unwrap().is_empty());
    assert!(store.session_turns("______", 10).unwrap().is_empty());
}

#[test]
fn scorecard_even_median_zero_filter_export_priority_and_pii_scrubbing() {
    let dir = tempfile::tempdir().unwrap();
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();

    let synthetic_ssn = concat!("123", "-45-", "6789");
    let mut t1 = sample_trace("t1", "s1", 0);
    t1.decode_tok_s = 100.0;
    t1.ts = "2026-12-01T00:00:01Z".into();
    t1.prompt_preview = format!(
            "email alice@example.com ssn {synthetic_ssn} path /home/testuser/secret win C:\\Users\\TestUser\\tax.xlsx"
        );
    t1.user_feedback = Some("bad".into());

    let mut t2 = sample_trace("t2", "s1", 0);
    t2.decode_tok_s = 200.0;
    t2.ts = "2026-12-01T00:00:02Z".into();

    // Zero-speed slash turn must NOT drag down median_decode_tok_s
    let mut t3 = sample_trace("t3", "s1", 0);
    t3.decode_tok_s = 0.0;
    t3.ts = "2026-12-01T00:00:03Z".into();
    t3.tir_hops.clear();

    // Non-exportable accounting turn must be excluded from export_jsonl
    let mut priv_t = sample_trace("priv", "s-acct", 1);
    priv_t.ts = "2026-12-01T00:00:04Z".into();
    priv_t.user_feedback = Some("bad".into());

    store.record_turn(&t1, &r).unwrap();
    store.record_turn(&t2, &r).unwrap();
    store.record_turn(&t3, &r).unwrap();
    store
        .record_turn_scoped(&priv_t, &r, "accounting", false)
        .unwrap();

    let sc = store.scorecard(10).unwrap();
    // True even-N median of [100.0, 200.0] (ignoring t3=0.0, plus priv_t=42.0 -> [42, 100, 200] => 100.0)
    assert!((sc.median_decode_tok_s - 100.0).abs() < 1e-9);

    // Export with limit=1 must pick older bad-feedback t1 over newer clean t2/t3, and skip priv_t
    let out = dir.path().join("top1.jsonl");
    let n = store.export_jsonl(&out, 1, &r).unwrap();
    assert_eq!(n, 1);
    let exported: TurnTrace =
        serde_json::from_str(std::fs::read_to_string(&out).unwrap().trim()).unwrap();
    assert_eq!(exported.id, "t1");
    assert!(!exported.prompt_preview.contains("alice@example.com"));
    assert!(!exported.prompt_preview.contains(synthetic_ssn));
    assert!(!exported.prompt_preview.contains("testuser"));
}

#[test]
fn tir_hop_record_batch_fields_round_trip_and_backwards_compat() {
    // Legacy JSON without batch fields must still deserialize cleanly.
    let legacy: TirHopRecord =
        serde_json::from_str(r#"{"tool":"fs_inspect","summary":"ls","ok":true,"latency_ms":1.2}"#)
            .unwrap();
    assert_eq!(legacy.tool, "fs_inspect");
    assert!(legacy.batch_id.is_none());
    assert!(legacy.execution_mode.is_none());

    // Batch hops persist and reload intact through RsiStore (with preview scrubbing).
    let store = RsiStore::in_memory().unwrap();
    let redactor = modesty_secrets::SecretRedactor::default_patterns();
    let mut trace = sample_trace("batch-turn", "sess-b", 0);
    trace.tir_hops = vec![
        TirHopRecord {
            tool: "fs_inspect".into(),
            summary: "ls src".into(),
            ok: true,
            latency_ms: 0.9,
            batch_id: Some("b1".into()),
            batch_index: Some(0),
            call_id: Some("b1-0".into()),
            execution_mode: Some("parallel".into()),
            batch_wall_ms: Some(1.4),
            output_preview: Some("contact alice@example.com".into()),
        },
        TirHopRecord {
            tool: "read_file".into(),
            summary: "a.rs".into(),
            ok: true,
            latency_ms: 0.4,
            batch_id: Some("b1".into()),
            batch_index: Some(1),
            call_id: Some("b1-1".into()),
            execution_mode: Some("parallel".into()),
            batch_wall_ms: Some(1.4),
            output_preview: Some("ok".into()),
        },
    ];
    store.record_turn(&trace, &redactor).unwrap();
    let reloaded = store.session_turns("sess-b", 10).unwrap();
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0].tir_hops.len(), 2);
    assert_eq!(reloaded[0].tir_hops[0].batch_id.as_deref(), Some("b1"));
    assert_eq!(reloaded[0].tir_hops[0].call_id.as_deref(), Some("b1-0"));
    assert_eq!(
        reloaded[0].tir_hops[0].execution_mode.as_deref(),
        Some("parallel")
    );
    assert_eq!(reloaded[0].tir_hops[0].batch_wall_ms, Some(1.4));
    assert!(
        !reloaded[0].tir_hops[0]
            .output_preview
            .as_deref()
            .unwrap_or("")
            .contains("alice@example.com"),
        "output_preview must be PII-scrubbed in rsi.db"
    );
}

#[test]
fn detect_user_approval_flags_thanks_without_false_positives() {
    for yes in [
        "thanks!",
        "Thank you, that is what I needed",
        "Perfect.",
        "that worked",
        "Looks good, ship it",
        "lgtm",
        "nice",
        "great, now do the same for the other file",
    ] {
        assert!(detect_user_approval(yes), "should approve: {yes}");
    }
    for no in [
        "",
        "/good",
        "thanks, but it still fails",
        "great, except the tests are red",
        "nicer formatting please",
        "that didn't work",
        "No, that's the wrong file",
        "what does perfect forwarding mean?",
        "it works on my machine but not in CI",
        "greatly simplified version please",
    ] {
        assert!(!detect_user_approval(no), "should not approve: {no}");
    }
}

#[test]
fn implicit_feedback_never_replaces_an_explicit_rating() {
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();
    store
        .record_turn(&sample_trace("t1", "sess", 1), &r)
        .unwrap();
    // Nothing rated yet: the inferred rating lands.
    assert_eq!(
        store.set_latest_feedback_if_unset("sess", "good").unwrap(),
        Some("t1".to_string())
    );
    // A second inferred rating does not overwrite the first.
    assert_eq!(
        store.set_latest_feedback_if_unset("sess", "bad").unwrap(),
        None
    );
    // An explicit rating still does.
    assert_eq!(
        store.set_latest_feedback("sess", "bad").unwrap(),
        Some("t1".to_string())
    );
    assert_eq!(
        store.set_latest_feedback_if_unset("sess", "good").unwrap(),
        None
    );
    assert_eq!(store.scorecard(10).unwrap().feedback_bad, 1);
    // A session with no turns has nothing to rate.
    assert_eq!(
        store.set_latest_feedback_if_unset("other", "good").unwrap(),
        None
    );
}

#[test]
fn detect_user_correction_flags_real_corrections_without_false_positives() {
    assert!(detect_user_correction("No, that's the wrong file"));
    assert!(detect_user_correction("wrong path, check barbatos instead"));
    assert!(detect_user_correction("That didn't fix it, still failing"));
    assert!(detect_user_correction("Please revert that change"));
    assert!(!detect_user_correction("No problem, thanks!"));
    assert!(!detect_user_correction("No worries, go ahead"));
    assert!(!detect_user_correction("/status"));
    assert!(!detect_user_correction("Can you also add unit tests?"));
}

#[test]
fn implicit_outcomes_correction_and_full_trajectory_export() {
    let dir = tempfile::tempdir().unwrap();
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();

    let mut t1 = sample_trace("t1", "sess-code", 2);
    t1.ts = "2026-12-07T10:00:05Z".to_string();
    t1.prompt_preview = "Fix bug for alice@example.com".to_string();
    t1.outcome_status = "recovered".to_string();
    t1.tool_error_count = 1;
    t1.tool_recovery_count = 1;
    t1.verify_cmd_passed = Some(true);
    t1.turn_wall_ms = 2400;
    store.record_turn_scoped(&t1, &r, "code", true).unwrap();

    let marked = store.mark_previous_turn_corrected("sess-code").unwrap();
    assert_eq!(marked.as_deref(), Some("t1"));

    let mut priv_t = sample_trace("t-priv", "sess-priv", 1);
    priv_t.ts = "2026-12-07T10:05:00Z".to_string();
    store
        .record_turn_scoped(&priv_t, &r, "personal", true)
        .unwrap();

    let sc = store.scorecard(10).unwrap();
    assert_eq!(sc.outcome_corrected, 1);

    // Create a matching mock sessions.db
    let sess_db = dir.path().join("sessions.db");
    {
        let conn = Connection::open(&sess_db).unwrap();
        conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, created_at TEXT, updated_at TEXT, scope TEXT, persona TEXT);
                 CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL,
                    role TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tool_call_id TEXT,
                    name TEXT,
                    tool_calls TEXT,
                    created_at TEXT NOT NULL,
                    reasoning_content TEXT,
                    images TEXT,
                    tir_hops TEXT
                 );",
            )
            .unwrap();
        conn.execute(
                "INSERT INTO sessions VALUES ('sess-code','Code','2026-12-07T10:00:00Z','2026-12-07T10:00:05Z','code',NULL)",
                [],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO sessions VALUES ('sess-priv','Private','2026-12-07T10:04:00Z','2026-12-07T10:05:00Z','personal',NULL)",
                [],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO messages (session_id, role, content, created_at) VALUES ('sess-code','user','Fix bug for alice@example.com with sk-secret1234567890abcdef','2026-12-07T10:00:01Z')",
                [],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO messages (session_id, role, content, reasoning_content, created_at) VALUES ('sess-code','assistant','Done!','Checked /home/bob/repo','2026-12-07T10:00:04Z')",
                [],
            )
            .unwrap();
    }

    let out = dir.path().join("full.jsonl");
    let (total, full) = store
        .export_full_trajectories_jsonl(&sess_db, &out, 10, &r)
        .unwrap();
    assert_eq!(total, 1, "personal scope must be excluded");
    assert_eq!(full, 1);

    let raw = std::fs::read_to_string(&out).unwrap();
    assert!(!raw.contains("alice@example.com"));
    assert!(!raw.contains("sk-secret1234567890abcdef"));
    assert!(!raw.contains("/home/bob"));
    let rec: FullTrajectoryRecord = serde_json::from_str(raw.trim()).unwrap();
    assert!(rec.has_full_trajectory);
    assert_eq!(rec.messages.len(), 2);
    assert!(rec.trace.user_corrected_next);
    assert_eq!(rec.trace.outcome_status, "corrected");
}

#[test]
fn context_and_peak_prompt_tokens_round_trip_and_migrate_legacy_db() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_rsi.db");
    {
        // Simulate a pre-migration rsi.db lacking context_tokens and peak_prompt_tokens.
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE turns (
                    id TEXT PRIMARY KEY,
                    ts TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    model TEXT NOT NULL,
                    prompt_preview TEXT NOT NULL,
                    response_preview TEXT NOT NULL,
                    prompt_tokens INTEGER NOT NULL,
                    completion_tokens INTEGER NOT NULL,
                    decode_tok_s REAL NOT NULL,
                    tir_hops TEXT NOT NULL,
                    kv_rollbacks INTEGER NOT NULL,
                    kv_tokens_reclaimed INTEGER NOT NULL,
                    kv_folds INTEGER NOT NULL,
                    kv_tokens_saved INTEGER NOT NULL,
                    client_tool_calls INTEGER NOT NULL,
                    verified_diff_applied INTEGER NOT NULL,
                    feedback TEXT
                );
                INSERT INTO turns VALUES (
                    'legacy-1','2026-12-08T17:00:00Z','sess-mig-123456','qwen4-35b-a3b-fast',
                    'old','ok',140000,700,160.0,'[]',0,0,0,0,3,0,NULL
                );",
        )
        .unwrap();
    }

    let store = RsiStore::open(&db_path).unwrap();
    let red = redactor();
    let mut fresh = sample_trace("fresh-1", "sess-mig-123456", 3);
    fresh.ts = "2026-12-09T11:30:00Z".to_string();
    fresh.prompt_tokens = 140_737;
    fresh.peak_prompt_tokens = 35_400;
    fresh.context_tokens = 36_109;
    store.record_turn(&fresh, &red).unwrap();

    let recent = store.recent(5).unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].id, "fresh-1");
    assert_eq!(recent[0].context_tokens, 36_109);
    assert_eq!(recent[0].peak_prompt_tokens, 35_400);
    assert_eq!(recent[1].id, "legacy-1");
    assert_eq!(recent[1].context_tokens, 0);
    assert_eq!(recent[1].peak_prompt_tokens, 0);

    let by_exact = store.session_turns("sess-mig-123456", 10).unwrap();
    assert_eq!(by_exact.len(), 2);
    assert_eq!(by_exact[1].context_tokens, 36_109);
    assert_eq!(by_exact[1].peak_prompt_tokens, 35_400);

    let by_prefix = store.session_turns("sess-mig", 10).unwrap();
    assert_eq!(by_prefix.len(), 2);
    assert_eq!(by_prefix[1].context_tokens, 36_109);
    assert_eq!(by_prefix[1].peak_prompt_tokens, 35_400);

    let exportable = store.load_exportable_traces(10).unwrap();
    let fresh_exp = exportable.iter().find(|t| t.id == "fresh-1").unwrap();
    assert_eq!(fresh_exp.context_tokens, 36_109);
    assert_eq!(fresh_exp.peak_prompt_tokens, 35_400);
}

#[test]
fn glimmer_model_uses_dense_30b_tps_floor_and_stays_tir_eligible() {
    assert!(!is_non_tir_model("glimmer-1.5-abliterated"));
    assert_eq!(low_decode_tps_threshold("glimmer-1.5-abliterated"), 60.0);
    assert_eq!(low_decode_tps_threshold("qwen4-35b-a3b"), 80.0);
    assert_eq!(low_decode_tps_threshold("inkling2-mini"), 120.0);

    let mut healthy_glimmer = sample_trace("g-ok", "sess-g", 1);
    healthy_glimmer.model = "glimmer-1.5-abliterated".to_string();
    healthy_glimmer.completion_tokens = 250;
    healthy_glimmer.decode_tok_s = 95.0;
    assert!(!classify_anomalies(&healthy_glimmer).contains(&"low_decode_tps".to_string()));

    let mut stalled_glimmer = healthy_glimmer.clone();
    stalled_glimmer.id = "g-slow".to_string();
    stalled_glimmer.decode_tok_s = 42.0;
    assert!(classify_anomalies(&stalled_glimmer).contains(&"low_decode_tps".to_string()));
}

#[test]
fn episodic_reflexes_upsert_query_pii_scrub_scope_isolation_and_suppression() {
    let store = RsiStore::in_memory().unwrap();
    let r = redactor();

    // 1. PII & secrets must be scrubbed on upsert.
    let created = store
        .upsert_episodic_reflex(
            &EpisodicReflexUpsert {
                scope: "code".to_string(),
                tool_name: "edit_file".to_string(),
                repo_key: "modesty".to_string(),
                signal: "tool_error".to_string(),
                error_signature: "old_str not found in /home/alice/modesty/src/lib.rs".to_string(),
                hint_text: "Read /home/alice/modesty/src/lib.rs with token sk-secret1234567890abcdef for alice@example.com".to_string(),
            },
            &r,
        )
        .unwrap();
    assert_eq!(created.hit_count, 1);
    assert_eq!(created.success_after_hint, 0);
    assert!(!created.suppressed);
    assert!(!created.error_signature.contains("/home/alice"));
    assert!(!created.hint_text.contains("alice@example.com"));
    assert!(!created.hint_text.contains("sk-secret1234567890abcdef"));
    assert!(created.hint_text.contains("/home/<user>"));

    // 2. Scoped query returns matching reflexes when tool_name or repo_key is active,
    //    and returns empty when both are None (no global bloat).
    let none_hits = store
        .query_episodic_reflexes("code", false, None, None, 2)
        .unwrap();
    assert!(none_hits.is_empty());

    let tool_hits = store
        .query_episodic_reflexes("code", false, Some("edit_file"), Some("modesty"), 2)
        .unwrap();
    assert_eq!(tool_hits.len(), 1);
    assert_eq!(tool_hits[0].id, created.id);

    let repo_hits = store
        .query_episodic_reflexes("code", false, None, Some("modesty"), 2)
        .unwrap();
    assert_eq!(repo_hits.len(), 1);

    // 3. Private scope isolation: no_rsi_export=true or accounting/personal never leaks to default,
    //    and private scopes do not pull default reflexes.
    let priv_reflex = store
        .upsert_episodic_reflex(
            &EpisodicReflexUpsert {
                scope: "accounting".to_string(),
                tool_name: "edit_file".to_string(),
                repo_key: "client-ledger".to_string(),
                signal: "unverified_mutation".to_string(),
                error_signature: "tie_out_missing".to_string(),
                hint_text: "Always tie out balance sheet with python_calc.".to_string(),
            },
            &r,
        )
        .unwrap();
    let default_sees_priv = store
        .query_episodic_reflexes(
            "default",
            false,
            Some("edit_file"),
            Some("client-ledger"),
            5,
        )
        .unwrap();
    assert!(
        default_sees_priv.iter().all(|x| x.id != priv_reflex.id),
        "private accounting reflex must never leak to default"
    );

    let _def_reflex = store
        .upsert_episodic_reflex(
            &EpisodicReflexUpsert {
                scope: "default".to_string(),
                tool_name: "sys_probe".to_string(),
                repo_key: "modesty".to_string(),
                signal: "tool_error".to_string(),
                error_signature: "bad_probe".to_string(),
                hint_text: "Use probe=git_branch.".to_string(),
            },
            &r,
        )
        .unwrap();
    let priv_sees_default = store
        .query_episodic_reflexes("custom_priv", true, Some("sys_probe"), Some("modesty"), 5)
        .unwrap();
    assert!(
        priv_sees_default.is_empty(),
        "no_rsi_export=true scope must stay strictly isolated"
    );

    // 4. Auto-suppression when hit_count >= 5 && success_after_hint == 0.
    for _ in 0..3 {
        let res = store
            .record_reflex_outcome(&created.id, false)
            .unwrap()
            .unwrap();
        assert!(!res.suppressed);
    }
    let suppressed = store
        .record_reflex_outcome(&created.id, false)
        .unwrap()
        .unwrap();
    assert_eq!(suppressed.hit_count, 5);
    assert_eq!(suppressed.success_after_hint, 0);
    assert!(suppressed.suppressed);

    let after_suppress = store
        .query_episodic_reflexes("code", false, Some("edit_file"), Some("modesty"), 2)
        .unwrap();
    assert!(
        after_suppress.is_empty(),
        "suppressed reflex must be excluded from queries"
    );

    // 5. Proven reflex (success_after_hint > 0) stays active even after >= 5 hits.
    let good = store
        .upsert_episodic_reflex(
            &EpisodicReflexUpsert {
                scope: "code".to_string(),
                tool_name: "sys_probe".to_string(),
                repo_key: "modesty".to_string(),
                signal: "tool_error".to_string(),
                error_signature: "colon_prefix".to_string(),
                hint_text: "Omit leading colon on probe name.".to_string(),
            },
            &r,
        )
        .unwrap();
    let good = store
        .record_reflex_outcome(&good.id, true)
        .unwrap()
        .unwrap();
    assert_eq!(good.success_after_hint, 1);
    assert!(!good.suppressed);
    for _ in 0..5 {
        let after = store
            .record_reflex_outcome(&good.id, false)
            .unwrap()
            .unwrap();
        assert!(!after.suppressed);
    }
}

#[test]
fn export_jsonl_rescrubs_legacy_rows_with_export_redactor() {
    let dir = tempfile::tempdir().unwrap();
    let store = RsiStore::in_memory().unwrap();
    // Simulate a legacy row recorded BEFORE a password was known to the redactor.
    let mut trace = sample_trace("legacy-pw", "sess-legacy", 1);
    trace.prompt_preview = "sudo pw is LegacySecretPw!99".to_string();
    trace.response_preview = "using LegacySecretPw!99 in script".to_string();
    trace.tir_hops[0].output_preview = Some("LegacySecretPw!99".to_string());
    store
        .record_turn(&trace, &modesty_secrets::SecretRedactor::default_patterns())
        .unwrap();

    // Now export with a redactor that knows the password.
    let mut export_redactor = modesty_secrets::SecretRedactor::default_patterns();
    export_redactor.add_literal_with_variants("LegacySecretPw!99");
    let out = dir.path().join("rescrubbed.jsonl");
    let n = store.export_jsonl(&out, 10, &export_redactor).unwrap();
    assert_eq!(n, 1);
    let raw = std::fs::read_to_string(&out).unwrap();
    assert!(
        !raw.contains("LegacySecretPw!99"),
        "export_jsonl leaked legacy secret: {raw}"
    );
    assert!(raw.contains("[REDACTED]"));
}

#[test]
fn recording_stopped_note_only_speaks_when_recording_was_on_before() {
    let store = RsiStore::in_memory().unwrap();
    assert_eq!(store.last_recorded_at().unwrap(), None);
    // Never recorded: off is the normal state, so say nothing.
    assert_eq!(store.recording_stopped_note(false), None);

    let trace = TurnTrace {
        id: "t1".into(),
        ts: "2026-12-24T18:54:28+00:00".into(),
        ..Default::default()
    };
    store
        .record_turn(&trace, &modesty_secrets::SecretRedactor::default_patterns())
        .unwrap();
    let note = store.recording_stopped_note(false).unwrap();
    assert!(note.contains("2026-12-24"), "{note}");
    assert!(note.contains("rsi_enabled = true"), "{note}");
    assert_eq!(store.recording_stopped_note(true), None);
}
