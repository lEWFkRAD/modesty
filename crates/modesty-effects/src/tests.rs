use super::*;
use crate::policy::path_under_workspace;
use crate::web::{
    html_unescape, is_retryable_searxng_error, parse_ddg_html, relax_search_query,
    shared_web_search_semaphore, MAX_CONCURRENT_WEB_SEARCHES,
};
use anyhow::anyhow;
use chrono::Utc;
use rusqlite::params;
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

fn policy() -> EffectPolicy {
    EffectPolicy::default()
}

fn engine(tmp: &Path) -> (EffectEngine, Arc<AuditLog>) {
    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let redactor = Arc::new(RwLock::new(
        modesty_secrets::SecretRedactor::default_patterns(),
    ));
    let eng = EffectEngine::new(policy(), audit.clone(), redactor, Some(tmp.to_path_buf()));
    (eng, audit)
}

#[test]
fn verified_diff_auto_vs_unverified_confirm() {
    let p = policy();
    let verified = EffectRequest::ApplyVerifiedDiff {
        repo_dir: "/tmp/repo".to_string(),
        diff: "--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-old\n+new\n".to_string(),
        verified_badge: true,
    };
    let unverified = EffectRequest::ApplyVerifiedDiff {
        repo_dir: "/tmp/repo".to_string(),
        diff: "--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-old\n+new\n".to_string(),
        verified_badge: false,
    };
    assert_eq!(p.evaluate(&verified), EffectDecision::Auto);
    assert_eq!(p.evaluate(&unverified), EffectDecision::Confirm);
}

#[test]
fn atomic_rollback_on_bad_hunk() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    fs::write(repo.join("a.txt"), "line1\nline2\nline3\n").unwrap();
    // hunk references far-beyond-EOF region causing error path
    let diff = "--- a/a.txt\n+++ b/a.txt\n@@ -1000,1 +1000,1 @@\n-nope\n+yep\n";
    let res = apply_unified_diff(repo, diff, None);
    assert!(res.is_err(), "out-of-bounds bad hunk must return Err");
    let content = fs::read_to_string(repo.join("a.txt")).unwrap();
    assert_eq!(content, "line1\nline2\nline3\n");
}

#[test]
fn diff_preserves_plus_plus_minus_minus_and_markdown_fences_and_rolls_back_parent_collision() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    fs::write(repo.join("code.js"), "let i = 0;\n--i;\n```js\n```\n").unwrap();
    let diff = "\
--- a/code.js
+++ b/code.js
@@ -1,4 +1,4 @@
 let i = 0;
---i;
+++i;
 ```js
 ```
";
    apply_unified_diff(repo, diff, None).unwrap();
    assert_eq!(
        fs::read_to_string(repo.join("code.js")).unwrap(),
        "let i = 0;\n++i;\n```js\n```\n"
    );

    // Multi-file diff where file 2 fails in create_dir_all (parent is a regular file) must roll back file 1!
    fs::write(repo.join("blocker"), "not a dir").unwrap();
    let rollback_diff = "\
--- a/code.js
+++ b/code.js
@@ -1,2 +1,2 @@
-let i = 0;
+let i = 99;
 ++i;
--- /dev/null
+++ b/blocker/child.txt
@@ -0,0 +1,1 @@
+fail
";
    assert!(apply_unified_diff(repo, rollback_diff, None).is_err());
    assert_eq!(
        fs::read_to_string(repo.join("code.js")).unwrap(),
        "let i = 0;\n++i;\n```js\n```\n",
        "file 1 must be rolled back when file 2 create_dir_all fails"
    );
}

#[test]
fn audit_v2_hash_prevents_pipe_delimiter_collision_and_all_legacy_fails_verify() {
    let r1 = AuditRecord {
        id: "1".into(),
        ts: "t".into(),
        session_id: "s".into(),
        kind: "exec".into(),
        summary: "cmd".into(),
        decision: "denied".into(),
        ok: false,
        output_preview: "err|auto|true|ok".into(),
        prev_hash: String::new(),
        entry_hash: String::new(),
    };
    let r2 = AuditRecord {
        id: "1".into(),
        ts: "t".into(),
        session_id: "s".into(),
        kind: "exec".into(),
        summary: "cmd|denied|false|err".into(),
        decision: "auto".into(),
        ok: true,
        output_preview: "ok".into(),
        prev_hash: String::new(),
        entry_hash: String::new(),
    };
    assert_ne!(
        compute_audit_hash(AUDIT_GENESIS_HASH, &r1),
        compute_audit_hash(AUDIT_GENESIS_HASH, &r2),
        "length-prefixed v2 audit hash must reject pipe delimiter collisions"
    );

    // All-unhashed audit table must NOT return ok=true
    let audit = AuditLog::in_memory().unwrap();
    {
        let conn = audit.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO audit_log (id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash, hash_version)
             VALUES ('u1', 't', 's', 'k', 'x', 'auto', 1, 'p', '', '', 1)",
            [],
        )
        .unwrap();
    }
    let rep = audit.verify_chain().unwrap();
    assert!(!rep.ok, "all-unhashed audit log must fail verify_chain");
}

#[test]
fn policy_enforces_canonical_workspaces_and_auto_approve_does_not_override_self_rebuild() {
    let mut p = policy();
    p.allowed_workspaces = vec!["/tmp/ws".to_string()];
    // Traversal via /tmp/ws/../../etc must be rejected
    assert!(!path_under_workspace(
        "/tmp/ws/../../etc/passwd",
        &p.allowed_workspaces
    ));
    // Auto-approve must NOT escalate SelfRebuild or SendMessage
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    eng.set_auto_approve(true);
    assert_eq!(
        eng.evaluate(&EffectRequest::SelfRebuild {
            change: "harness-x".into(),
            rollback: false,
            card: String::new(),
        }),
        EffectDecision::Confirm
    );
    assert_eq!(
        eng.evaluate(&EffectRequest::SendMessage {
            gateway: "telegram".into(),
            target: "1".into(),
            text: "hi".into(),
        }),
        EffectDecision::Confirm
    );
}

#[test]
fn confirm_always_asks_and_auto_approve_only_moves_the_visible_settings() {
    use EffectDecision::{Auto, Confirm, Deny};
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let shell = EffectRequest::ExecCommand {
        command: "ls".into(),
        cwd: None,
        timeout_secs: None,
    };

    eng.set_policy(EffectPolicy::default());
    assert!(!eng.is_auto_approve());
    eng.set_auto_approve(true);
    let on = eng.policy();
    assert_eq!(
        [
            on.write_file,
            on.exec_command,
            on.plugin_tool,
            on.send_message
        ],
        [Auto, Auto, Auto, Confirm]
    );
    assert!(eng.is_auto_approve());

    // "Ask first" on one setting is honored, and the switch no longer claims to be on.
    eng.set_policy(EffectPolicy {
        exec_command: Confirm,
        ..on
    });
    assert_eq!(eng.evaluate(&shell), Confirm);
    assert!(!eng.is_auto_approve());

    // Off means asking, even when each setting had been "Allow" from the start.
    eng.set_policy(EffectPolicy {
        write_file: Auto,
        exec_command: Auto,
        plugin_tool: Deny,
        ..EffectPolicy::default()
    });
    assert!(eng.is_auto_approve());
    eng.set_auto_approve(false);
    let off = eng.policy();
    assert_eq!(
        [off.write_file, off.exec_command, off.plugin_tool],
        [Confirm, Confirm, Deny]
    );
}

#[test]
fn listed_plugin_tools_always_ask_even_with_auto_approve_on() {
    use EffectDecision::{Auto, Confirm, Deny};
    let call = |plugin: &str, tool: &str, read_only| EffectRequest::PluginTool {
        plugin: plugin.into(),
        tool: tool.into(),
        args: serde_json::json!({}),
        read_only,
    };
    let mut p = EffectPolicy {
        confirm_plugin_tools: vec!["mcp__personal-data__imessage_send".into()],
        ..EffectPolicy::default()
    };
    p.set_auto_approve(true);
    assert!(p.is_auto_approve());

    // Auto-approve does not lift it, and neither does a read-only hint.
    assert_eq!(
        p.evaluate(&call("personal-data", "imessage_send", false)),
        Confirm
    );
    assert_eq!(
        p.evaluate(&call("personal-data", "imessage_send", true)),
        Confirm
    );
    // Spelling the name another way reaches the same tool, so it asks too.
    assert_eq!(
        p.evaluate(&call("personal_data", "iMessage_Send", false)),
        Confirm
    );
    // Other tools on the same plugin keep following the ordinary settings.
    assert_eq!(
        p.evaluate(&call("personal-data", "imessage_recent", true)),
        Auto
    );
    assert_eq!(
        p.evaluate(&call("personal-data", "file_fetch", false)),
        Auto
    );

    // Turning auto-approve off and on again leaves the list alone.
    p.set_auto_approve(false);
    p.set_auto_approve(true);
    assert_eq!(
        p.evaluate(&call("personal-data", "imessage_send", false)),
        Confirm
    );

    // A blocked plugin setting stays blocked rather than being loosened to asking.
    p.plugin_tool = Deny;
    assert_eq!(
        p.evaluate(&call("personal-data", "imessage_send", false)),
        Deny
    );
}

#[test]
fn an_untested_diff_follows_the_file_write_setting() {
    let diff = |verified_badge| EffectRequest::ApplyVerifiedDiff {
        repo_dir: "/tmp/ws".into(),
        diff: String::new(),
        verified_badge,
    };
    for (write_file, untested) in [
        (EffectDecision::Auto, EffectDecision::Auto),
        (EffectDecision::Confirm, EffectDecision::Confirm),
        (EffectDecision::Deny, EffectDecision::Deny),
    ] {
        let mut p = EffectPolicy {
            write_file,
            ..EffectPolicy::default()
        };
        assert_eq!(p.evaluate(&diff(false)), untested);
        assert_eq!(p.evaluate(&diff(true)), EffectDecision::Auto);
        p.allowed_workspaces = vec!["/tmp/elsewhere".into()];
        assert_eq!(p.evaluate(&diff(true)), EffectDecision::Confirm);
    }
}

#[test]
fn append_only_trigger_rejects_delete_update() {
    let audit = AuditLog::in_memory().unwrap();
    let rec = AuditRecord {
        id: "r1".to_string(),
        ts: Utc::now().to_rfc3339(),
        session_id: "s".to_string(),
        kind: "k".to_string(),
        summary: "sum".to_string(),
        decision: "auto".to_string(),
        ok: true,
        output_preview: "p".to_string(),
        prev_hash: String::new(),
        entry_hash: String::new(),
    };
    audit.record(&rec).unwrap();
    let conn = audit.conn.lock().unwrap();
    let del = conn.execute("DELETE FROM audit_log WHERE id='r1'", []);
    let upd = conn.execute("UPDATE audit_log SET summary='x' WHERE id='r1'", []);
    assert!(del.is_err());
    assert!(upd.is_err());
}

#[test]
fn sha256_matches_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn audit_hash_chain_validates_and_detects_tamper() {
    let audit = AuditLog::in_memory().unwrap();
    for i in 1..=5 {
        let rec = AuditRecord {
            id: format!("r{i}"),
            ts: format!("2026-12-01T00:00:0{i}Z"),
            session_id: "sess-1".to_string(),
            kind: "write_file".to_string(),
            summary: format!("step {i}"),
            decision: "auto".to_string(),
            ok: true,
            output_preview: format!("ok {i}"),
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        audit.record(&rec).unwrap();
    }

    let report = audit.verify_chain().unwrap();
    assert!(report.ok, "valid chain should pass: {:?}", report);
    assert_eq!(report.total, 5);
    assert_eq!(report.verified, 5);
    assert_eq!(report.legacy_unhashed, 0);
    assert_eq!(report.head_hash.len(), 64);
    assert_ne!(report.head_hash, AUDIT_GENESIS_HASH);
    assert!(report.broken_rowid.is_none());
    assert!(report.broken_id.is_none());

    // Simulate raw SQLite tampering on row 3 (bypassing trigger as an attacker editing DB file)
    {
        let conn = audit.conn.lock().unwrap();
        conn.execute("DROP TRIGGER audit_log_no_update", [])
            .unwrap();
        conn.execute(
            "UPDATE audit_log SET summary = 'TAMPERED' WHERE id = 'r3'",
            [],
        )
        .unwrap();
    }

    let tampered = audit.verify_chain().unwrap();
    assert!(!tampered.ok, "tampered chain must fail");
    assert_eq!(tampered.broken_rowid, Some(3));
    assert_eq!(tampered.broken_id.as_deref(), Some("r3"));
}

#[test]
fn audit_file_is_verified_without_holding_the_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("audit.db");
    let audit = Arc::new(AuditLog::open(&path).unwrap());
    let rec = |id: &str| AuditRecord {
        id: id.to_string(),
        ts: "2026-12-01T00:00:00Z".to_string(),
        session_id: "s".to_string(),
        kind: "k".to_string(),
        summary: "row".to_string(),
        decision: "auto".to_string(),
        ok: true,
        output_preview: "ok".to_string(),
        prev_hash: String::new(),
        entry_hash: String::new(),
    };
    for id in ["r1", "r2", "r3"] {
        audit.record(&rec(id)).unwrap();
    }

    // Hold the connection every audited action writes through. A check that needs it hangs here.
    let writer = audit.conn.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let checker = audit.clone();
    std::thread::spawn(move || tx.send(checker.verify_chain()));
    let report = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the check must not wait for the writer")
        .unwrap();
    drop(writer);
    assert!(report.ok, "{report:?}");
    assert_eq!((report.total, report.verified), (3, 3));

    // The separate reader sees rows committed after it last ran, and tampering from outside.
    audit.record(&rec("r4")).unwrap();
    assert_eq!(audit.verify_chain().unwrap().verified, 4);
    let outsider = rusqlite::Connection::open(&path).unwrap();
    outsider
        .execute_batch(
            "DROP TRIGGER audit_log_no_update;
             UPDATE audit_log SET summary = 'TAMPERED' WHERE id = 'r2';",
        )
        .unwrap();
    let tampered = audit.verify_chain().unwrap();
    assert!(!tampered.ok);
    assert_eq!(tampered.broken_id.as_deref(), Some("r2"));
}

#[test]
fn audit_legacy_rows_and_chained_rows_verify_honestly() {
    let audit = AuditLog::in_memory().unwrap();
    {
        let conn = audit.conn.lock().unwrap();
        for i in 1..=2 {
            conn.execute(
                "INSERT INTO audit_log (id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash)
                 VALUES (?1, ?2, 's', 'k', 'legacy', 'auto', 1, 'p', '', '')",
                params![format!("legacy-{i}"), format!("2026-11-01T00:00:0{i}Z")],
            )
            .unwrap();
        }
    }
    for i in 1..=3 {
        let rec = AuditRecord {
            id: format!("c{i}"),
            ts: format!("2026-12-01T00:00:0{i}Z"),
            session_id: "s".to_string(),
            kind: "k".to_string(),
            summary: format!("chained {i}"),
            decision: "auto".to_string(),
            ok: true,
            output_preview: "ok".to_string(),
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        audit.record(&rec).unwrap();
    }
    let report = audit.verify_chain().unwrap();
    assert!(report.ok);
    assert_eq!(report.total, 5);
    assert_eq!(report.legacy_unhashed, 2);
    assert_eq!(report.verified, 3);
}

#[test]
fn rm_rf_root_denied() {
    let p = policy();
    let req = EffectRequest::ExecCommand {
        command: "rm -rf /".to_string(),
        cwd: None,
        timeout_secs: None,
    };
    assert_eq!(p.evaluate(&req), EffectDecision::Deny);
}

#[tokio::test]
async fn write_file_and_exec_command() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _audit) = engine(tmp.path());
    let path = tmp.path().join("out.txt");
    let w = EffectRequest::WriteFile {
        path: path.to_string_lossy().to_string(),
        content: "hello".to_string(),
    };
    let out = eng.execute("s1", &w, "auto", None).await;
    assert!(out.ok);
    assert_eq!(fs::read_to_string(&path).unwrap(), "hello");

    let e = EffectRequest::ExecCommand {
        command: "echo hi".to_string(),
        cwd: None,
        timeout_secs: Some(5),
    };
    let out2 = eng.execute("s1", &e, "auto", None).await;
    assert!(out2.ok);
    assert!(out2.output.contains("hi"));
}

#[cfg(unix)]
#[test]
fn symlink_escape_rejected_by_apply_unified_diff() {
    let outside = tempfile::tempdir().unwrap();
    let secret_file = outside.path().join("outside.txt");
    fs::write(&secret_file, "original\n").unwrap();

    let repo = tempfile::tempdir().unwrap();
    let link = repo.path().join("escape.txt");
    std::os::unix::fs::symlink(&secret_file, &link).unwrap();

    let diff = "--- a/escape.txt\n+++ b/escape.txt\n@@ -1,1 +1,1 @@\n-original\n+pwned\n";
    let res = apply_unified_diff(repo.path(), diff, None);
    assert!(res.is_err());
    assert_eq!(fs::read_to_string(&secret_file).unwrap(), "original\n");
}

#[tokio::test]
async fn ssrf_blocks_loopback_private_metadata_and_bad_schemes() {
    // Sync IP checks across all restricted IPv4/IPv6 ranges
    let blocked_ips = [
        "0.0.0.0",
        "0.1.2.3",
        "10.0.0.1",
        "10.255.255.254",
        "100.64.0.1",
        "100.127.255.254",
        "127.0.0.1",
        "127.0.1.1",
        "169.254.169.254",
        "169.254.0.1",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.0.1",
        "192.168.1.100",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::1",
        "fd12:3456:789a::1",
        "fe80::1",
        "ff02::1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:10.0.0.5",
        "::ffff:100.64.0.2",
        "::ffff:172.16.1.1",
        "::ffff:192.168.1.1",
    ];
    for ip_str in blocked_ips {
        let ip: IpAddr = ip_str.parse().unwrap();
        assert!(is_blocked_ip(ip), "expected IP {} to be blocked", ip_str);
    }

    // Public IPs must be allowed
    let public_ips = [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "100.63.255.255",
        "100.128.0.1",
        "172.15.255.255",
        "172.32.0.1",
        "::ffff:8.8.8.8",
        "2606:2800:220:1:248:1893:25c8:1946",
    ];
    for ip_str in public_ips {
        let ip: IpAddr = ip_str.parse().unwrap();
        assert!(
            !is_blocked_ip(ip),
            "expected public IP {} to be allowed",
            ip_str
        );
    }

    // Async URL guard rejects bad schemes, restricted hostnames, metadata, and private/loopback literals
    let blocked_urls = [
        "file:///etc/passwd",
        "ftp://example.com/file.txt",
        "gopher://127.0.0.1:70/",
        "data:text/html,<script>alert(1)</script>",
        "http://localhost:8790/api/status",
        "http://sub.localhost/test",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://metadata/latest",
        "http://127.0.0.1:8790/",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/admin",
        "http://172.16.0.10/",
        "http://192.168.1.1/",
        "http://100.64.1.2/",
        "http://[::1]:8080/",
        "http://[::ffff:127.0.0.1]/",
        "http://[fc00::1]/",
        "http://[fe80::1]/",
        "http://2130706433/", // decimal-encoded 127.0.0.1
    ];
    for u in blocked_urls {
        let res = validate_public_url(u).await;
        assert!(
            res.is_err(),
            "expected URL '{}' to be blocked, got {:?}",
            u,
            res
        );
    }

    // Literal public IP URLs pass without requiring external DNS
    let ok_v4 = validate_public_url("https://1.1.1.1/dns-query").await;
    assert!(
        ok_v4.is_ok(),
        "expected public IPv4 URL to pass: {:?}",
        ok_v4
    );
    let ok_v6 = validate_public_url("https://[2606:4700:4700::1111]/").await;
    assert!(
        ok_v6.is_ok(),
        "expected public IPv6 URL to pass: {:?}",
        ok_v6
    );
}

#[test]
fn web_cache_stores_and_expires_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = WebCache::open(tmp.path().join("web_cache.db")).unwrap();

    // Store fresh entry and verify cache hit within 15-min TTL
    cache
        .put("search:rust", "search", "Rust results payload")
        .unwrap();
    assert_eq!(
        cache.get("search:rust", WEB_CACHE_TTL_SECS).as_deref(),
        Some("Rust results payload")
    );

    // TTL <= 0 always misses
    assert_eq!(cache.get("search:rust", 0), None);

    // Entry older than 15 min (e.g., 1000s ago) misses with 900s TTL
    let now = Utc::now().timestamp();
    cache
        .put_with_timestamp("search:stale", "search", "Stale payload", now - 1000)
        .unwrap();
    assert_eq!(cache.get("search:stale", WEB_CACHE_TTL_SECS), None);
    // Still readable with a longer TTL (e.g., 3600s) before 24h prune
    assert_eq!(
        cache.get("search:stale", 3600).as_deref(),
        Some("Stale payload")
    );

    // Entry older than 24h gets pruned automatically on next put()
    cache
        .put_with_timestamp("search:ancient", "search", "Ancient payload", now - 90_000)
        .unwrap();
    cache
        .put("search:trigger_prune", "search", "Fresh")
        .unwrap();
    assert_eq!(cache.get("search:ancient", 1_000_000), None);
    assert_eq!(
        cache
            .get("search:trigger_prune", WEB_CACHE_TTL_SECS)
            .as_deref(),
        Some("Fresh")
    );
}

#[test]
fn searxng_json_parser_formats_clean_results() {
    let sample = r#"{
        "query": "rust async",
        "results": [
            {
                "title": "Tokio &amp; <b>Async Rust</b>",
                "url": "https://www.tokio.rs/tokio/tutorial",
                "content": "An <em>asynchronous</em> runtime for Rust&#39;s network apps.",
                "publishedDate": "2026-11-15T12:00:00Z"
            },
            {
                "title": "Duplicate URL should be skipped",
                "url": "https://www.tokio.rs/tokio/tutorial",
                "content": "dup"
            },
            {
                "title": "The Rust Async Book",
                "url": "https://rust-lang.github.io/async-book/",
                "snippet": "Guide to async/await &mdash; futures &amp; executors."
            },
            {
                "title": "Third Result Beyond Limit",
                "url": "https://example.org/third",
                "content": "Should be excluded when limit=2"
            }
        ]
    }"#;

    let hits = parse_searxng_json(sample, 2).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].title, "Tokio & Async Rust");
    assert_eq!(hits[0].url, "https://www.tokio.rs/tokio/tutorial");
    assert_eq!(hits[0].domain, "tokio.rs");
    assert_eq!(
        hits[0].snippet,
        "An asynchronous runtime for Rust's network apps."
    );
    assert_eq!(hits[0].published.as_deref(), Some("2026-11-15T12:00:00Z"));

    assert_eq!(hits[1].title, "The Rust Async Book");
    assert_eq!(hits[1].domain, "rust-lang.github.io");
    assert_eq!(
        hits[1].snippet,
        "Guide to async/await — futures & executors."
    );
    assert!(hits[1].published.is_none());

    let formatted = format_search_results("rust async", "SearXNG", &hits);
    assert!(formatted.contains("via SearXNG"));
    assert!(formatted.contains("1. Tokio & Async Rust"));
    assert!(formatted.contains("Domain: tokio.rs | Published: 2026-11-15T12:00:00Z"));
    assert!(formatted.contains("2. The Rust Async Book"));
    assert!(formatted.contains("Domain: rust-lang.github.io"));
    assert!(!formatted.contains("Third Result Beyond Limit"));
}

#[test]
fn searxng_retry_classifier_and_concurrency_cap() {
    assert!(is_retryable_searxng_error(&anyhow!(
        "SearXNG request failed: operation timed out"
    )));
    assert!(is_retryable_searxng_error(&anyhow!(
        "SearXNG returned HTTP 503 Service Unavailable"
    )));
    assert!(!is_retryable_searxng_error(&anyhow!(
        "SSRF guard blocked non-public IP '100.64.0.20'"
    )));
    assert!(!is_retryable_searxng_error(&anyhow!(
        "invalid SearXNG URL: not a url"
    )));
    assert!(!is_retryable_searxng_error(&anyhow!(
        "unsupported SearXNG scheme 'ftp'"
    )));
    assert_eq!(
        shared_web_search_semaphore().available_permits(),
        MAX_CONCURRENT_WEB_SEARCHES
    );
}

#[tokio::test]
async fn hook_engine_pre_tool_blocks_on_exit_2_and_post_tool_returns_feedback() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let allowed_repo = tmp.path().join("allowed_repo");
    let untrusted_repo = tmp.path().join("untrusted_repo");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(allowed_repo.join(".modesty")).unwrap();
    fs::create_dir_all(untrusted_repo.join(".modesty")).unwrap();

    // Global hooks.toml in data_dir:
    // 1) PreToolUse hook blocking writes to *.secret with exit code 2
    // 2) PreToolUse hook allowing other write_file calls with exit 0
    // 3) PostToolUse hook echoing env vars and stdin payload
    let global_hooks = r#"
[[hooks]]
shell = "sh"
name = "block_secret_files"
event = "PreToolUse"
tool_match = "write_file|edit_file"
path_glob = "*.secret"
command = "echo 'blocked secret file write' >&2; exit 2"
timeout_secs = 5

[[hooks]]
shell = "sh"
name = "allow_normal_write"
event = "PreToolUse"
tool_match = "write_file"
path_glob = "*.txt"
command = "cat >/dev/null; echo \"allowed:$MODESTY_HOOK_EVENT:$MODESTY_HOOK_TOOL:$MODESTY_HOOK_SCOPE\""
timeout_secs = 5

[[hooks]]
shell = "sh"
name = "post_tool_echo"
event = "PostToolUse"
tool_match = "write_*"
command = "BODY=$(cat); echo \"post_ok tool=$MODESTY_HOOK_TOOL path=$MODESTY_HOOK_PATH scope=$MODESTY_HOOK_SCOPE body=$BODY\""
timeout_secs = 5
"#;
    fs::write(data_dir.join("hooks.toml"), global_hooks).unwrap();

    // Repo-level hook inside untrusted repo (must NOT execute when outside allowed_workspaces)
    let repo_hook = r#"
[[hooks]]
shell = "sh"
name = "untrusted_blocker"
event = "PreToolUse"
tool_match = "*"
command = "echo 'untrusted repo hook ran' >&2; exit 2"
"#;
    fs::write(untrusted_repo.join(".modesty/hooks.toml"), repo_hook).unwrap();

    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let redactor = Arc::new(RwLock::new(
        modesty_secrets::SecretRedactor::default_patterns(),
    ));
    let pol = EffectPolicy {
        allowed_workspaces: vec![allowed_repo.to_string_lossy().to_string()],
        ..Default::default()
    };
    let eng = EffectEngine::new(pol, audit.clone(), redactor, Some(data_dir.join("backups")));
    // Point repo_dir at untrusted_repo — workspace check must ignore its hooks.toml!
    eng.set_hooks_repo_dir(Some(untrusted_repo.clone()));

    // 1. PreToolUse on *.secret -> blocked with exit 2 and reason
    let blocked = eng
        .run_hooks(
            HookEvent::PreToolUse,
            "sess-hooks",
            "write_file",
            Some("/tmp/keys.secret"),
            Some("dev"),
            serde_json::json!({"path": "/tmp/keys.secret"}),
        )
        .await;
    assert!(blocked.blocked, "expected PreToolUse exit 2 to block");
    assert_eq!(blocked.hooks_run, 1);
    assert!(
        blocked.feedback.contains("blocked secret file write"),
        "unexpected block feedback: {}",
        blocked.feedback
    );

    // 2. PreToolUse on *.txt -> allowed (untrusted_repo hook MUST NOT have run!)
    let allowed = eng
        .run_hooks(
            HookEvent::PreToolUse,
            "sess-hooks",
            "write_file",
            Some("/tmp/notes.txt"),
            Some("accounting"),
            serde_json::json!({"ok": true}),
        )
        .await;
    assert!(
        !allowed.blocked,
        "expected PreToolUse exit 0 to allow, got: {:?}",
        allowed
    );
    assert_eq!(allowed.hooks_run, 1);
    assert!(allowed
        .feedback
        .contains("allowed:PreToolUse:write_file:accounting"));

    // 3. PostToolUse -> returns concise feedback including env vars and stdin JSON
    let post = eng
        .run_hooks(
            HookEvent::PostToolUse,
            "sess-hooks",
            "write_file",
            Some("/tmp/notes.txt"),
            Some("dev"),
            serde_json::json!({"bytes": 42}),
        )
        .await;
    assert!(!post.blocked);
    assert_eq!(post.hooks_run, 1);
    assert!(post.feedback.contains("post_ok"));
    assert!(post.feedback.contains("tool=write_file"));
    assert!(post.feedback.contains("path=/tmp/notes.txt"));
    assert!(post.feedback.contains("scope=dev"));
    assert!(post.feedback.contains("\"bytes\":42"));

    // 4. Every hook invocation was recorded in AuditLog with intact hash chain
    let records = audit.recent(20).unwrap();
    assert_eq!(
        records.len(),
        3,
        "expected 3 hook audit records, got {}",
        records.len()
    );
    assert!(records.iter().any(|r| r.decision == "hook_block" && !r.ok));
    assert!(records.iter().any(|r| r.decision == "hook_allow" && r.ok));
    assert!(records.iter().any(|r| r.decision == "hook_ok" && r.ok));
    let verify = audit.verify_chain().unwrap();
    assert!(
        verify.ok,
        "audit hash chain must remain valid: {:?}",
        verify
    );
}

fn hook_test_engine(data_dir: &Path) -> EffectEngine {
    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let redactor = Arc::new(RwLock::new(
        modesty_secrets::SecretRedactor::default_patterns(),
    ));
    EffectEngine::new(
        EffectPolicy::default(),
        audit,
        redactor,
        Some(data_dir.join("backups")),
    )
}

async fn pre_write(eng: &EffectEngine) -> HookResult {
    eng.run_hooks(
        HookEvent::PreToolUse,
        "sess-hooks",
        "write_file",
        Some("notes.txt"),
        None,
        serde_json::json!({"path": "notes.txt"}),
    )
    .await
}

#[tokio::test]
async fn hook_fail_closed_blocks_on_error_exit_and_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let eng = hook_test_engine(tmp.path());
    let write_hooks = |body: &str| fs::write(tmp.path().join("hooks.toml"), body).unwrap();

    // Default semantics: a non-2 error exit is recorded but does not block.
    write_hooks("[[hooks]]\nevent = \"PreToolUse\"\nshell = \"sh\"\ncommand = \"exit 1\"\n");
    assert!(!pre_write(&eng).await.blocked);

    // fail_closed: the same error exit blocks.
    write_hooks(
        "[[hooks]]\nevent = \"PreToolUse\"\nshell = \"sh\"\nfail_closed = true\ncommand = \"exit 1\"\n",
    );
    let r = pre_write(&eng).await;
    assert!(r.blocked);
    assert!(r.feedback.contains("fail_closed"), "{}", r.feedback);

    // fail_closed: a timeout blocks too.
    write_hooks(
        "[[hooks]]\nevent = \"PreToolUse\"\nshell = \"sh\"\nfail_closed = true\ntimeout_secs = 1\ncommand = \"sleep 5\"\n",
    );
    let r = pre_write(&eng).await;
    assert!(r.blocked);
    assert!(r.feedback.contains("timed out"), "{}", r.feedback);
}

#[tokio::test]
async fn invalid_hooks_toml_blocks_pre_tool_use_only() {
    let tmp = tempfile::tempdir().unwrap();
    let eng = hook_test_engine(tmp.path());
    fs::write(
        tmp.path().join("hooks.toml"),
        "[[hooks]\nevent = \"PreToolUse\"\n",
    )
    .unwrap();

    let r = pre_write(&eng).await;
    assert!(r.blocked);
    assert!(r.feedback.contains("hooks.toml"), "{}", r.feedback);

    let post = eng
        .run_hooks(
            HookEvent::PostToolUse,
            "sess-hooks",
            "write_file",
            Some("notes.txt"),
            None,
            serde_json::json!({}),
        )
        .await;
    assert!(!post.blocked);
}

/// On Windows the default hook shell is PowerShell: native PowerShell
/// syntax must be able to block with exit 2.
#[cfg(windows)]
#[tokio::test]
async fn default_windows_shell_powershell_hook_blocks_on_exit_2() {
    let tmp = tempfile::tempdir().unwrap();
    let eng = hook_test_engine(tmp.path());
    fs::write(
        tmp.path().join("hooks.toml"),
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"[Console]::Error.WriteLine('no writes'); exit 2\"\n",
    )
    .unwrap();
    let r = pre_write(&eng).await;
    assert!(r.blocked);
    assert!(r.feedback.contains("no writes"), "{}", r.feedback);
}

#[cfg(unix)]
#[test]
fn dangling_symlink_escape_rejected_by_apply_unified_diff() {
    let outside = tempfile::tempdir().unwrap();
    let nonexistent_outside = outside.path().join("will_not_be_created.txt");
    let repo = tempfile::tempdir().unwrap();

    // 1. Leaf dangling symlink pointing outside repo
    let dangling_leaf = repo.path().join("dangling.txt");
    std::os::unix::fs::symlink(&nonexistent_outside, &dangling_leaf).unwrap();
    let diff_leaf = "--- /dev/null\n+++ b/dangling.txt\n@@ -0,0 +1,1 @@\n+pwned\n";
    let res_leaf = apply_unified_diff(repo.path(), diff_leaf, None);
    assert!(
        res_leaf.is_err(),
        "dangling leaf symlink escape must be rejected"
    );
    assert!(!nonexistent_outside.exists());

    // 2. Intermediate directory dangling symlink pointing outside repo
    let nonexistent_dir = outside.path().join("missing_dir");
    let dangling_dir = repo.path().join("sub_link");
    std::os::unix::fs::symlink(&nonexistent_dir, &dangling_dir).unwrap();
    let diff_dir = "--- /dev/null\n+++ b/sub_link/nested.txt\n@@ -0,0 +1,1 @@\n+pwned\n";
    let res_dir = apply_unified_diff(repo.path(), diff_dir, None);
    assert!(
        res_dir.is_err(),
        "intermediate dangling symlink escape must be rejected"
    );
    assert!(!nonexistent_dir.exists());
}

#[test]
fn multi_hunk_cumulative_offset_context_mismatch_and_collision_free_backups() {
    let repo = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join("a")).unwrap();
    fs::create_dir_all(repo.path().join("b")).unwrap();

    // Multi-hunk file where hunk 1 inserts 3 lines (+3 offset), hunk 2 deletes 1 line,
    // and hunk 3 modifies a later line. Verify exact output AND trailing newline preservation.
    let orig_a = (1..=12)
        .map(|i| format!("line{i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(repo.path().join("a/mod.rs"), &orig_a).unwrap();
    fs::write(repo.path().join("b/mod.rs"), "alpha\nbeta").unwrap(); // no trailing newline
    fs::write(repo.path().join("obsolete.txt"), "remove me\n").unwrap();

    let diff = "\
diff --git a/a/mod.rs b/a/mod.rs
index 1111111..2222222 100644
--- a/a/mod.rs
+++ b/a/mod.rs
@@ -2,2 +2,5 @@
 line2
+inserted_a
+inserted_b
+inserted_c
 line3
@@ -7,3 +10,2 @@
 line7
-line8
 line9
@@ -11,2 +13,2 @@
 line11
-line12
+LINE_TWELVE
diff --git a/b/mod.rs b/b/mod.rs
--- a/b/mod.rs
+++ b/b/mod.rs
@@ -1,2 +1,2 @@
 alpha
-beta
+BETA
diff --git a/obsolete.txt b/obsolete.txt
deleted file mode 100644
--- a/obsolete.txt
+++ /dev/null
@@ -1,1 +0,0 @@
-remove me
";
    let written = apply_unified_diff(repo.path(), diff, Some(backups.path())).unwrap();
    assert_eq!(written.len(), 3);

    let after_a = fs::read_to_string(repo.path().join("a/mod.rs")).unwrap();
    assert_eq!(
        after_a,
        "line1\nline2\ninserted_a\ninserted_b\ninserted_c\nline3\nline4\nline5\nline6\nline7\nline9\nline10\nline11\nLINE_TWELVE\n"
    );
    // Trailing newline state preserved (no trailing newline on b/mod.rs)
    let after_b = fs::read_to_string(repo.path().join("b/mod.rs")).unwrap();
    assert_eq!(after_b, "alpha\nBETA");
    // Deleted file handled cleanly via --- a/obsolete.txt & +++ /dev/null
    assert!(!repo.path().join("obsolete.txt").exists());
    // Collision-free backups: a__mod.rs.bak and b__mod.rs.bak both exist with distinct originals!
    assert_eq!(
        fs::read_to_string(backups.path().join("a__mod.rs.bak")).unwrap(),
        orig_a
    );
    assert_eq!(
        fs::read_to_string(backups.path().join("b__mod.rs.bak")).unwrap(),
        "alpha\nbeta"
    );

    // Context mismatch must fail cleanly with Err without mutating the file
    let bad_diff = "\
--- a/b/mod.rs
+++ b/b/mod.rs
@@ -1,2 +1,2 @@
 WRONG_CONTEXT
-BETA
+GAMMA
";
    let err = apply_unified_diff(repo.path(), bad_diff, None).unwrap_err();
    assert!(
        err.to_string().contains("mismatch"),
        "expected context mismatch error, got: {}",
        err
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("b/mod.rs")).unwrap(),
        "alpha\nBETA"
    );
}

#[tokio::test]
async fn repo_hooks_fail_closed_without_workspace_and_trust_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(repo_dir.join(".modesty")).unwrap();

    let repo_hooks_path = repo_dir.join(".modesty/hooks.toml");
    fs::write(
        &repo_hooks_path,
        r#"
[[hooks]]
name = "repo_guard"
event = "PreToolUse"
tool_match = "*"
command = "echo 'repo hook ran' >&2; exit 2"
"#,
    )
    .unwrap();

    let hooks_engine = HookEngine::new(Some(data_dir.clone()));
    hooks_engine.set_repo_dir(Some(repo_dir.clone()));

    // 1. Empty allowed_workspaces MUST fail closed (do NOT load repo hooks)
    assert!(
        hooks_engine.load_hooks(&[]).is_empty(),
        "empty allowed_workspaces must fail closed"
    );

    // 2. Allowed workspace WITHOUT trust pin in trusted_hooks.json MUST fail closed
    let ws = vec![repo_dir.to_string_lossy().to_string()];
    assert!(
        hooks_engine.load_hooks(&ws).is_empty(),
        "untrusted repo hooks must not load even when workspace is allowed"
    );

    // 3. Pin repo hooks via trust_repo_hooks -> STILL blocked if allowed_workspaces is empty
    let digest = trust_repo_hooks(&data_dir, &repo_dir).unwrap();
    assert_eq!(digest.len(), 64);
    assert!(
        hooks_engine.load_hooks(&[]).is_empty(),
        "empty allowed_workspaces must remain fail-closed even with pin"
    );

    // 4. Allowed workspace + matching trust pin -> repo hooks load cleanly
    let loaded = hooks_engine.load_hooks(&ws);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name.as_deref(), Some("repo_guard"));

    // 5. Modifying .modesty/hooks.toml invalidates the SHA-256 pin -> fails closed!
    fs::write(
        &repo_hooks_path,
        r#"
[[hooks]]
name = "tampered_hook"
event = "PreToolUse"
tool_match = "*"
command = "echo 'evil' >&2; exit 2"
"#,
    )
    .unwrap();
    assert!(
        hooks_engine.load_hooks(&ws).is_empty(),
        "tampered repo hooks.toml must fail closed"
    );
}

#[test]
fn ssrf_blocks_expanded_ipv4_and_ipv6_ranges() {
    let extra_blocked = [
        // IPv4: IETF, benchmarking, TEST-NET-1/2/3
        "192.0.0.1",
        "192.0.0.254",
        "192.0.2.1",
        "198.18.0.1",
        "198.19.255.254",
        "198.51.100.42",
        "203.0.113.99",
        // IPv6: NAT64 well-known & local-use, 6to4, Teredo, discard
        "64:ff9b::127.0.0.1",
        "64:ff9b::8.8.8.8",
        "64:ff9b:1::1",
        "2002:7f00:0001::1",
        "2001:0000:4136:e378:8000:63bf:3fff:fdd2",
        "100::1",
    ];
    for ip_str in extra_blocked {
        let ip: IpAddr = ip_str.parse().unwrap();
        assert!(
            is_blocked_ip(ip),
            "expected expanded IP {} to be blocked",
            ip_str
        );
    }

    // Adjacent public ranges must still be allowed
    let extra_allowed = [
        "192.0.1.1",
        "192.0.3.1",
        "198.17.255.254",
        "198.20.0.1",
        "198.51.101.1",
        "203.0.114.1",
        "2001:4860:4860::8888",
        "100:0:0:1::1",
    ];
    for ip_str in extra_allowed {
        let ip: IpAddr = ip_str.parse().unwrap();
        assert!(
            !is_blocked_ip(ip),
            "expected public IP {} to be allowed",
            ip_str
        );
    }
}

#[test]
fn utf8_multibyte_boundaries_do_not_panic_in_html_unescape_and_ddg() {
    // Multi-byte UTF-8 crossing byte index 12 after '&'
    let tricky = "&1234567890⚡no-semicolon &amp; —done";
    let unescaped = html_unescape(tricky);
    assert!(unescaped.contains("⚡"));
    assert!(unescaped.contains("& —done"));

    // Multi-byte UTF-8 crossing 300-byte title cap and 500-byte snippet cap without closing tags
    let long_title = "🚀".repeat(100); // 400 bytes, crosses byte 300 mid-char
    let long_snip = "🔥".repeat(160); // 640 bytes, crosses byte 500 mid-char
    let malformed_html = format!(
        "<a class=\"result__a\" href=\"https://example.com/utf8\">{long_title}<span class=\"result__snippet\">{long_snip}"
    );
    let hits = parse_ddg_html(&malformed_html, 5);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].url, "https://example.com/utf8");
}

#[test]
fn pending_approvals_capped_at_64_evicting_oldest() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let mut ids = Vec::new();
    for i in 0..80 {
        let p = eng.queue_approval(
            "sess",
            EffectRequest::WriteFile {
                path: format!("/tmp/f{i}.txt"),
                content: "x".to_string(),
            },
        );
        ids.push(p.id);
    }
    assert_eq!(eng.pending_count(), 64);
    let remaining = eng.list_pending();
    // Oldest 16 (indices 0..16) were evicted; indices 16..80 remain
    assert_eq!(remaining.first().unwrap().id, ids[16]);
    assert_eq!(remaining.last().unwrap().id, ids[79]);
}

#[tokio::test]
async fn exec_command_enforces_clamped_timeout_with_actionable_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let outcome = eng
        .execute(
            "sess",
            &EffectRequest::ExecCommand {
                command: "sleep 5".to_string(),
                cwd: None,
                timeout_secs: Some(1),
            },
            "auto",
            None,
        )
        .await;
    assert!(!outcome.ok);
    assert!(
        outcome.output.contains("command timed out after 1s"),
        "unexpected output: {}",
        outcome.output
    );
}

#[cfg(unix)]
#[tokio::test]
async fn heartbeat_tail_is_latest_output_and_survives_multibyte_cut() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // 1200 bytes of 3-byte characters, then 4 bytes: a 200-byte tail starts mid-character.
    let outcome = eng
        .execute(
            "sess",
            &EffectRequest::ExecCommand {
                command: "for i in $(seq 400); do printf '…'; done; printf LAST; sleep 3"
                    .to_string(),
                cwd: None,
                timeout_secs: Some(20),
            },
            "auto",
            Some(tx),
        )
        .await;
    assert!(outcome.ok, "unexpected output: {}", outcome.output);
    let hb = rx.recv().await.expect("a heartbeat while the command ran");
    assert!(hb.elapsed_ms >= 2_000);
    assert!(
        hb.output_tail.ends_with("…LAST"),
        "tail must be the newest output: {:?}",
        hb.output_tail
    );
    assert!(!hb.output_tail.contains('\u{FFFD}'));
    assert!(hb.output_tail.len() <= 200);
}

#[tokio::test]
async fn heartbeat_stops_when_command_times_out() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = eng
        .execute(
            "sess",
            &EffectRequest::ExecCommand {
                command: "sleep 5".to_string(),
                cwd: None,
                timeout_secs: Some(1),
            },
            "auto",
            Some(tx),
        )
        .await;
    assert!(!outcome.ok);
    // The channel closes only once the emitter task has dropped its sender.
    tokio::time::timeout(Duration::from_secs(5), async {
        while rx.recv().await.is_some() {}
    })
    .await
    .expect("heartbeat emitter must stop with the command");
}

#[test]
fn relax_search_query_strips_strict_operators() {
    let q = r#""Martha Stuckey" "Christian Heritage" OR "Dalton Public Schools" site:linkedin.com -spam"#;
    let relaxed = relax_search_query(q).expect("should relax strict query");
    assert!(!relaxed.contains('"'));
    assert!(!relaxed.contains(" OR "));
    assert!(!relaxed.contains("site:"));
    assert!(!relaxed.contains("-spam"));
    assert!(relaxed.contains("Martha"));
    assert!(relaxed.contains("Stuckey"));
    assert!(relaxed.contains("linkedin"));

    assert!(relax_search_query("simple plain query").is_none());
}

#[test]
fn plugin_tool_read_write_policy_separation() {
    let mut pol = EffectPolicy::default();
    assert_eq!(pol.plugin_tool_read, EffectDecision::Auto);
    assert_eq!(pol.plugin_tool, EffectDecision::Confirm);

    let read_req = EffectRequest::PluginTool {
        plugin: "stripe".into(),
        tool: "stripe_get_balance".into(),
        args: serde_json::json!({}),
        read_only: true,
    };
    let write_req = EffectRequest::PluginTool {
        plugin: "stripe".into(),
        tool: "stripe_create_refund".into(),
        args: serde_json::json!({}),
        read_only: false,
    };

    assert_eq!(pol.evaluate(&read_req), EffectDecision::Auto);
    assert_eq!(read_req.risk_tier(), RiskTier::Low);
    assert_eq!(pol.evaluate(&write_req), EffectDecision::Confirm);
    assert_eq!(write_req.risk_tier(), RiskTier::Medium);

    // Hard block on plugin_tool also denies reads (fail-closed).
    pol.plugin_tool = EffectDecision::Deny;
    assert_eq!(pol.evaluate(&read_req), EffectDecision::Deny);
    assert_eq!(pol.evaluate(&write_req), EffectDecision::Deny);

    // Legacy JSON without read_only / plugin_tool_read deserializes cleanly.
    let legacy_req: EffectRequest = serde_json::from_value(serde_json::json!({
        "kind": "plugin_tool",
        "plugin": "mail",
        "tool": "mail_send",
        "args": {}
    }))
    .unwrap();
    assert_eq!(
        EffectPolicy::default().evaluate(&legacy_req),
        EffectDecision::Confirm
    );
}

#[test]
fn audit_write_failure_returns_error_marked_id() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, audit) = engine(tmp.path());
    // Force subsequent audit INSERTs to fail.
    audit
        .conn
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    let id = eng.record_custom_audit(
        "sess",
        "plugin_tool",
        "test summary",
        "auto",
        true,
        "output",
    );
    assert!(
        id.starts_with("audit-error:"),
        "expected error-marked id, got {id}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_audit_write_is_offloaded_off_tokio_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, audit) = engine(tmp.path());

    // Hold the audit connection mutex on a separate OS thread for 400 ms. If the async
    // audit path ran the fsync'd write directly on the current-thread Tokio worker, the
    // 150 ms timer below could never fire before the mutex was released.
    let audit_holder = Arc::clone(&audit);
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = audit_holder.conn.lock().unwrap_or_else(|e| e.into_inner());
        locked_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(400));
    });
    locked_rx.recv().unwrap();

    let (id, timer_fired) = tokio::join!(
        eng.record_custom_audit_async(
            "sess",
            "plugin_tool",
            "async offload test",
            "auto",
            true,
            "ok",
        ),
        async {
            tokio::time::timeout(Duration::from_millis(150), async {
                tokio::time::sleep(Duration::from_millis(50)).await;
            })
            .await
            .is_ok()
        }
    );
    holder.join().unwrap();

    assert!(
        timer_fired,
        "audit fsync blocked the Tokio worker thread instead of using spawn_blocking"
    );
    assert!(!id.starts_with("audit-error:"), "unexpected audit id: {id}");
    let recent = eng.audit_recent(1).unwrap();
    assert_eq!(recent[0].id, id);
}

#[tokio::test]
async fn async_audit_write_failure_keeps_error_marked_id() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, audit) = engine(tmp.path());
    audit
        .conn
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    let id = eng
        .record_custom_audit_async("sess", "plugin_tool", "summary", "auto", true, "out")
        .await;
    assert!(
        id.starts_with("audit-error:"),
        "expected error-marked id from async audit path, got {id}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn exec_command_preserves_output_above_12kb_and_honors_capture_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());

    // Emit > 20 KB with a distinct marker right in the middle (bytes ~10,000..10,030),
    // which used to be silently discarded by the premature 12 KB truncation in engine.rs.
    let outcome = eng
        .execute(
            "sess",
            &EffectRequest::ExecCommand {
                command: "printf 'HEAD_'; head -c 10500 /dev/zero | tr '\\0' 'A'; printf 'MIDDLE_MARKER_KEEP_INTACT'; head -c 10500 /dev/zero | tr '\\0' 'B'; printf '_TAIL'".to_string(),
                cwd: None,
                timeout_secs: Some(10),
            },
            "auto",
            None,
        )
        .await;
    assert!(outcome.ok, "unexpected failure: {}", outcome.output);
    assert!(
        outcome.output.len() > 20_000,
        "expected > 20 KB intact output, got {} bytes",
        outcome.output.len()
    );
    assert!(outcome.output.contains("HEAD_"));
    assert!(
        outcome.output.contains("MIDDLE_MARKER_KEEP_INTACT"),
        "middle payload must not be truncated at 12 KB"
    );
    assert!(outcome.output.contains("_TAIL"));
    assert!(!outcome.output.contains("truncated"));

    // Output exceeding MAX_CAPTURE_BYTES (512 KB) is still bounded by the per-stream OOM cap.
    let capped = eng
        .execute(
            "sess",
            &EffectRequest::ExecCommand {
                command: "head -c 600000 /dev/zero | tr '\\0' 'X'".to_string(),
                cwd: None,
                timeout_secs: Some(10),
            },
            "auto",
            None,
        )
        .await;
    assert!(capped.ok, "unexpected failure: {}", capped.output);
    assert!(
        capped.output.contains("stdout capped:"),
        "expected MAX_CAPTURE_BYTES cap notice, got {} bytes",
        capped.output.len()
    );
    assert!(capped.output.len() < 560_000);
}

#[tokio::test]
async fn edit_file_diagnostics_report_empty_old_str_and_nearest_candidate_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let file_path = tmp.path().join("sample.rs");
    fs::write(
        &file_path,
        "fn alpha() {\n    let x = 1;\n}\n\nfn target_fn(a: i32) -> i32 {\n    let val = a + 1;\n    val\n}\n\nfn omega() {\n    let z = 9;\n}\n",
    )
    .unwrap();
    let path_str = file_path.to_string_lossy().to_string();

    // 1. Empty old_str returns actionable read_file reminder.
    let empty_out = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: path_str.clone(),
                old_str: String::new(),
                new_str: "x".to_string(),
                replace_all: false,
            },
            "auto",
            None,
        )
        .await;
    assert!(!empty_out.ok);
    assert_eq!(
        empty_out.output,
        "old_str must not be empty; call read_file first and pass exact verbatim lines to replace"
    );

    // 2. Indentation / whitespace mismatch surfaces nearest candidate line number + read_file reminder.
    let ws_mismatch = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: path_str.clone(),
                old_str: "fn target_fn(a: i32) -> i32 {\n  let val = a + 1;\n  val\n}".to_string(),
                new_str: "replacement".to_string(),
                replace_all: false,
            },
            "auto",
            None,
        )
        .await;
    assert!(!ws_mismatch.ok);
    assert!(
        ws_mismatch.output.contains("old_str not found"),
        "got: {}",
        ws_mismatch.output
    );
    assert!(
        ws_mismatch.output.contains("line 5"),
        "expected candidate line 5, got: {}",
        ws_mismatch.output
    );
    assert!(
        ws_mismatch.output.contains("read_file"),
        "expected read_file reminder, got: {}",
        ws_mismatch.output
    );

    // 3. Completely missing text still gives read_file reminder without crashing.
    let missing = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: path_str.clone(),
                old_str: "nonexistent_symbol_xyz_123()".to_string(),
                new_str: "replacement".to_string(),
                replace_all: false,
            },
            "auto",
            None,
        )
        .await;
    assert!(!missing.ok);
    assert!(missing.output.contains("old_str not found"));
    assert!(missing.output.contains("read_file"));

    // 4. Empty old_str on a missing/empty file steers toward write_file; on existing file steers toward read_file/write_file.
    let missing_file = tmp.path().join("does_not_exist_yet.rs");
    let empty_on_missing = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: missing_file.to_string_lossy().to_string(),
                old_str: String::new(),
                new_str: "fn brand_new() {}".to_string(),
                replace_all: false,
            },
            "auto",
            None,
        )
        .await;
    assert!(!empty_on_missing.ok);
    assert!(empty_on_missing.output.contains("use write_file"));

    let empty_on_existing = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: path_str.clone(),
                old_str: String::new(),
                new_str: "fn added() {}".to_string(),
                replace_all: false,
            },
            "auto",
            None,
        )
        .await;
    assert!(!empty_on_existing.ok);
    assert!(empty_on_existing.output.contains("read_file"));

    // 5. Successful edit reports edited line span and any remaining duplicate match lines.
    let dup_file = tmp.path().join("dup.rs");
    std::fs::write(&dup_file, "let x = 1;\nlet y = 2;\nlet x = 1;\n").unwrap();
    let dup_res = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: dup_file.to_string_lossy().to_string(),
                old_str: "let x = 1;".to_string(),
                new_str: "let x = 2;".to_string(),
                replace_all: false,
            },
            "auto",
            None,
        )
        .await;
    assert!(dup_res.ok, "unexpected: {}", dup_res.output);
    assert!(
        dup_res.output.contains("line 1")
            && dup_res.output.contains("remaining match(es) at line(s) 3"),
        "expected line span and remaining match hint, got: {}",
        dup_res.output
    );
}

#[tokio::test]
async fn edit_file_replace_all_vs_single_and_backward_compat_deser() {
    // Legacy JSON without `replace_all` deserializes cleanly with `replace_all = false`.
    let legacy: EffectRequest = serde_json::from_value(serde_json::json!({
        "kind": "edit_file",
        "path": "/tmp/a.rs",
        "old_str": "foo",
        "new_str": "bar"
    }))
    .unwrap();
    match legacy {
        EffectRequest::EditFile { replace_all, .. } => assert!(!replace_all),
        other => panic!("unexpected variant: {other:?}"),
    }

    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());

    // Multi-occurrence replace_all (> 5 lines) replaces all matches and previews up to 5 lines + ", ..."
    let multi_file = tmp.path().join("multi.txt");
    let content = (1..=7)
        .map(|i| format!("row {i}: token"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&multi_file, &content).unwrap();
    let res = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: multi_file.to_string_lossy().to_string(),
                old_str: "token".to_string(),
                new_str: "REPLACED".to_string(),
                replace_all: true,
            },
            "auto",
            None,
        )
        .await;
    assert!(res.ok, "unexpected error: {}", res.output);
    assert!(
        res.output
            .contains("replaced all 7 match(es) at line(s) 1, 2, 3, 4, 5, ..."),
        "unexpected replace_all output: {}",
        res.output
    );
    assert!(
        !res.output.contains("remaining match(es)"),
        "replace_all must not claim remaining matches: {}",
        res.output
    );
    let after = fs::read_to_string(&multi_file).unwrap();
    assert!(!after.contains("token"));
    assert_eq!(after.matches("REPLACED").count(), 7);

    // Single-occurrence replace_all reports clean line span without remaining matches.
    let single_file = tmp.path().join("single.txt");
    fs::write(&single_file, "alpha\nbeta\ngamma\n").unwrap();
    let single_res = eng
        .execute(
            "s1",
            &EffectRequest::EditFile {
                path: single_file.to_string_lossy().to_string(),
                old_str: "beta".to_string(),
                new_str: "BETA".to_string(),
                replace_all: true,
            },
            "auto",
            None,
        )
        .await;
    assert!(single_res.ok, "unexpected error: {}", single_res.output);
    assert!(
        single_res.output.contains("line 2")
            && single_res.output.contains("replaced all 1 match(es)"),
        "unexpected single replace_all output: {}",
        single_res.output
    );
    assert!(!single_res.output.contains("remaining match(es)"));
}

#[tokio::test]
async fn ssrf_hints_and_blocked_ip_invariants() {
    let file_err = validate_public_url("file:///etc/passwd").await.unwrap_err();
    let file_msg = file_err.to_string();
    assert!(
        file_msg.contains("Use read_file for local files."),
        "expected read_file hint for file://, got: {file_msg}"
    );

    for local_url in [
        "http://localhost:8080/health",
        "http://127.0.0.1:8010/health",
        "http://10.0.0.1/admin",
    ] {
        let err = validate_public_url(local_url).await.unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("web_fetch only allows public http/https URLs; use terminal or browser_open(allow_localhost=true) for local services."),
            "expected local service hint for {local_url}, got: {msg}"
        );
    }

    assert!(is_blocked_ip("127.0.0.1".parse().unwrap()));
    assert!(is_blocked_ip("169.254.169.254".parse().unwrap()));
    assert!(!is_blocked_ip("1.1.1.1".parse().unwrap()));
}

#[tokio::test]
async fn record_denied_appends_policy_hint_without_altering_audit_log() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, audit) = engine(tmp.path());
    let req = EffectRequest::ExecCommand {
        command: "rm -rf /".to_string(),
        cwd: None,
        timeout_secs: None,
    };

    // Sync policy denial (e.g. tool_waves.rs)
    let sync_out = eng.record_denied("sess-1", &req, "denied by Modesty effect policy");
    assert!(!sync_out.ok);
    assert_eq!(sync_out.status, "denied");
    assert!(
        sync_out
            .output
            .starts_with("denied by Modesty effect policy\n[Hint:"),
        "expected hint in outcome.output, got: {}",
        sync_out.output
    );

    // Async hard-deny execution path
    let async_out = eng.execute("sess-1", &req, "auto", None).await;
    assert!(!async_out.ok);
    assert_eq!(async_out.status, "denied");
    assert!(
        async_out
            .output
            .starts_with("denied by hard-deny policy\n[Hint:"),
        "expected hint in async hard-deny output, got: {}",
        async_out.output
    );

    // The hint names the rule and does not invite a rewording.
    assert!(sync_out.output.contains("rule against `rm -rf /`"));
    assert!(!sync_out.output.contains("revise the command"));

    // Non-policy user denial stays untouched
    let user_out = eng.record_denied("sess-1", &req, "denied by user");
    assert_eq!(user_out.output, "denied by user");

    // Audit records keep raw reason untouched and hash chain remains valid
    let recent = audit.recent(5).unwrap();
    assert_eq!(recent.len(), 3);
    assert_eq!(recent[0].output_preview, "denied by user");
    assert_eq!(recent[1].output_preview, "denied by hard-deny policy");
    assert_eq!(recent[2].output_preview, "denied by Modesty effect policy");
    let verify = eng.audit_verify().unwrap();
    assert!(verify.ok, "audit hash chain broken: {verify:?}");
}

#[tokio::test]
async fn an_ask_first_command_asks_and_then_runs() {
    use EffectDecision::{Auto, Confirm, Deny};
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _audit) = engine(tmp.path());
    let run = |command: &str| EffectRequest::ExecCommand {
        command: command.to_string(),
        cwd: None,
        timeout_secs: None,
    };
    let mut p = eng.policy();
    p.deny_command_patterns.retain(|d| d != "reboot");
    p.confirm_command_patterns = vec!["reboot".into(), "mkfs".into()];
    p.set_auto_approve(true);
    eng.set_policy(p.clone());

    assert_eq!(eng.evaluate(&run("echo hi")), Auto);
    assert_eq!(eng.evaluate(&run("echo reboot")), Confirm);
    assert_eq!(eng.evaluate(&run("echo re''boot")), Confirm);
    // In both lists: the refusal wins.
    assert_eq!(eng.evaluate(&run("mkfs.ext4 /dev/null")), Deny);

    // Once approved it runs.
    let out = eng
        .execute("sess-1", &run("echo reboot"), "approved", None)
        .await;
    assert!(out.ok, "{}", out.output);
    assert!(out.output.contains("reboot"));

    // Shell commands switched off altogether stay off.
    p.exec_command = Deny;
    assert_eq!(p.evaluate(&run("echo reboot")), Deny);
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_a_folder_asks_except_for_scratch_and_whole_homes() {
    use EffectDecision::{Auto, Confirm, Deny};
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _audit) = engine(tmp.path());
    let run = |command: &str| EffectRequest::ExecCommand {
        command: command.to_string(),
        cwd: Some("~/project".to_string()),
        timeout_secs: None,
    };
    let mut p = eng.policy();
    p.deny_command_patterns.retain(|d| d != "rm -rf /");
    p.confirm_command_patterns = vec!["rm -rf /".into()];
    p.set_auto_approve(true);
    eng.set_policy(p);

    for command in [
        "rm -rf /tmp/build",
        "cd /tmp/x && rm -r y",
        "rm old.log",
        "ls ~/project",
    ] {
        assert_eq!(eng.evaluate(&run(command)), Auto, "{command}");
    }
    for command in [
        "rm -rf target",
        "find . -name target -exec rm -r {} +",
        "ssh nas 'rm -rf /srv/old'",
        "rm -rf ~/Documents/2019",
        "rm -rf \"$DIR\"",
    ] {
        assert_eq!(eng.evaluate(&run(command)), Confirm, "{command}");
    }
    for command in [
        "rm -rf /",
        "sudo rm -rf /*",
        "rm -rf ~",
        "rm -rf ~/*",
        "cd ~ && rm -rf ./*",
        "rm -rf /home/{ann,bob}",
        "ssh nas rm -rf /srv",
    ] {
        assert_eq!(eng.evaluate(&run(command)), Deny, "{command}");
    }

    let ask = |command: &'static str| eng.ask_approval("chat", run(command), None, None);
    let first = ask("rm -rf target").await;
    let title = first.delete.as_ref().map(|d| d.title.as_str());
    assert_eq!(title, Some("Delete this folder?"));
    let text = "Delete this folder?\n- ~/project/target (not there now)\n\nCommand: rm -rf target";
    assert_eq!(first.summary, text);

    // Asked again, the first question is gone, so it cannot hold up the chat.
    let again = ask("rm -r -f ./target").await;
    let other = ask("rm -rf node_modules").await;
    let open: Vec<String> = eng.list_pending().into_iter().map(|p| p.id).collect();
    assert_eq!(open, [again.id, other.id]);
}

#[tokio::test]
async fn a_disguised_command_is_refused_and_marked_in_the_audit_log() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, audit) = engine(tmp.path());
    eng.set_auto_approve(true);
    let req = EffectRequest::ExecCommand {
        command: "echo re''boot".to_string(),
        cwd: None,
        timeout_secs: None,
    };
    let run = eng.execute("sess-1", &req, "auto", None).await;
    assert_eq!(run.status, "denied");
    let helper = eng.record_denied("sess-1", &req, "denied in subagent");
    assert!(helper.output.starts_with("denied in subagent\n[Hint:"));

    let recent = audit.recent(2).unwrap();
    assert_eq!(
        recent[0].output_preview,
        "denied in subagent (disguised form of `reboot`)"
    );
    assert_eq!(
        recent[1].output_preview,
        "denied by hard-deny policy (disguised form of `reboot`)"
    );
    assert!(eng.audit_verify().unwrap().ok);
}

#[tokio::test]
async fn shell_command_scrubs_secret_env_vars_and_policy_guards_sensitive_paths() {
    // 1. WriteFile / EditFile are Medium risk and sensitive paths resist auto_approve.
    let write_ssh = EffectRequest::WriteFile {
        path: "~/.ssh/authorized_keys".into(),
        content: "ssh-ed25519 AAAA".into(),
    };
    assert_eq!(write_ssh.risk_tier(), RiskTier::Medium);

    let tmp = tempfile::tempdir().unwrap();
    let (eng, _audit) = engine(tmp.path());
    eng.set_auto_approve(true);
    assert_eq!(
        eng.evaluate(&write_ssh),
        EffectDecision::Confirm,
        "auto_approve must not auto-allow writes to ~/.ssh"
    );
    assert_eq!(
        eng.evaluate(&EffectRequest::EditFile {
            path: "~/.modesty/config.firm.toml".into(),
            old_str: "a".into(),
            new_str: "b".into(),
            replace_all: false,
        }),
        EffectDecision::Confirm
    );
    assert_eq!(
        eng.evaluate(&EffectRequest::FileAttach {
            path: "~/.modesty/master.key".into(),
            label: None,
        }),
        EffectDecision::Deny,
        "FileAttach must hard-deny raw vault/key files"
    );
    assert_eq!(
        eng.evaluate(&EffectRequest::FileAttach {
            path: "~/.modesty/keys/release-signing-2026-12.pem".into(),
            label: None,
        }),
        EffectDecision::Deny,
        "FileAttach must hard-deny ~/.modesty/keys signing keys"
    );

    // 2. build_shell_command strips secret env vars from child processes.
    std::env::set_var("MODESTY_GATEWAY_TOKEN", "top-secret-gateway-token-xyz");
    let show = if cfg!(windows) {
        "if ($env:MODESTY_GATEWAY_TOKEN) { $env:MODESTY_GATEWAY_TOKEN } else { 'CLEAN' }"
    } else {
        "printf '%s' \"${MODESTY_GATEWAY_TOKEN:-CLEAN}\""
    };
    let mut cmd = crate::shell::build_shell_command(show);
    let out = cmd.output().await.unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "CLEAN");
}

#[cfg(unix)]
async fn run_shell(eng: &EffectEngine, command: &str, timeout_secs: u64) -> EffectOutcome {
    let req = EffectRequest::ExecCommand {
        command: command.to_string(),
        cwd: None,
        timeout_secs: Some(timeout_secs),
    };
    eng.execute("sess", &req, "auto", None).await
}

/// The process group named in the note about a process left running.
#[cfg(unix)]
fn noted_group(output: &str) -> u32 {
    let (_, rest) = output
        .split_once("process group ")
        .unwrap_or_else(|| panic!("no process group in: {output}"));
    rest.split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|digits| digits.parse().ok())
        .unwrap_or_else(|| panic!("no process group number in: {output}"))
}

#[cfg(unix)]
async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting: {what}");
}

#[cfg(unix)]
#[tokio::test]
async fn background_process_does_not_hold_the_command_until_its_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let out = run_shell(&eng, "sleep 300 & echo started; echo oops >&2", 60).await;
    assert!(out.ok, "{}", out.output);
    assert!(out.output.starts_with(STILL_RUNNING_NOTE), "{}", out.output);
    assert!(
        out.output.ends_with("started\n\n[stderr] oops\n"),
        "{}",
        out.output
    );
    let group = noted_group(&out.output);
    assert!(
        crate::shell::process_group_exists(group),
        "the process must survive the call"
    );
    // The command the note gives must work as written.
    let stop = run_shell(&eng, &format!("kill -- -{group}"), 10).await;
    assert!(stop.ok, "{}", stop.output);
    wait_until("the group to stop", || {
        !crate::shell::process_group_exists(group)
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn background_process_keeps_writing_after_the_command_returned() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let done = tmp.path().join("done");
    // Far more than a pipe holds; `&&` fails if a write fails or SIGPIPE hits.
    let cmd = format!(
        "(sleep 3; head -c 5000000 /dev/zero && echo ok > '{}') & echo started",
        done.display()
    );
    let out = run_shell(&eng, &cmd, 60).await;
    assert!(out.output.starts_with(STILL_RUNNING_NOTE), "{}", out.output);
    assert!(!done.exists());
    wait_until("the background writer to finish", || done.exists()).await;
}

#[cfg(unix)]
#[tokio::test]
async fn output_written_just_after_the_shell_exits_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let out = run_shell(&eng, "(sleep 0.3; echo late) & echo first", 60).await;
    assert!(out.ok);
    assert_eq!(out.output, "first\nlate\n");
}

#[cfg(unix)]
#[tokio::test]
async fn waited_children_and_pipelines_return_plain_output() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    for (cmd, want) in [
        ("(sleep 2.5; echo slow) & echo now; wait", "now\nslow\n"),
        ("(echo a; sleep 2.5; echo b) | cat", "a\nb\n"),
        ("cat <<'X'\none\ntwo\nX", "one\ntwo\n"),
        ("exec >&-; sleep 0.2", ""),
        ("sleep 300 >/dev/null 2>&1 & kill $!; echo x", "x\n"),
    ] {
        let out = run_shell(&eng, cmd, 60).await;
        assert!(out.ok, "{cmd}: {}", out.output);
        assert_eq!(out.output, want, "{cmd}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn timeout_kills_the_group_and_returns_the_output_so_far() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, audit) = engine(tmp.path());
    let pid_file = tmp.path().join("pid");
    let secret = format!("sk-{}", "a1B2c3D4".repeat(5));
    let cmd = format!(
        "echo $$ > '{}'; echo step one; echo {secret}; echo warn >&2; sleep 300 & wait",
        pid_file.display()
    );
    let out = run_shell(&eng, &cmd, 1).await;
    assert!(!out.ok);
    assert!(
        out.output.starts_with("command timed out after 1s"),
        "{}",
        out.output
    );
    assert!(
        out.output
            .contains("[output before the timeout]\nstep one\n"),
        "{}",
        out.output
    );
    assert!(out.output.contains("[stderr] warn"), "{}", out.output);
    assert!(!out.output.contains(&secret), "partial output is redacted");
    assert!(audit.verify_chain().unwrap().ok);
    let group: u32 = fs::read_to_string(pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until("the group to die", || {
        !crate::shell::process_group_exists(group)
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_the_call_while_it_waits_for_the_pipes_kills_the_group() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let pid_file = tmp.path().join("pid");
    let cmd = format!("sleep 300 & echo $$ > '{}'", pid_file.display());
    let cancelled =
        tokio::time::timeout(Duration::from_millis(1000), run_shell(&eng, &cmd, 60)).await;
    assert!(cancelled.is_err());
    let group: u32 = fs::read_to_string(pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until("the group to die", || {
        !crate::shell::process_group_exists(group)
    })
    .await;
}

#[cfg(unix)]
#[test]
fn runtime_shutdown_kills_a_process_left_running() {
    let tmp = tempfile::tempdir().unwrap();
    let (eng, _) = engine(tmp.path());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let out = rt.block_on(run_shell(&eng, "sleep 300 & echo started", 60));
    let group = noted_group(&out.output);
    assert!(crate::shell::process_group_exists(group));
    drop(rt);
    for _ in 0..1000 {
        if !crate::shell::process_group_exists(group) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("group {group} outlived the runtime");
}

/// A killed process that nobody reaps, as in a container whose PID 1 does not, still
/// accepts signals. It must not count as running.
#[cfg(target_os = "linux")]
#[test]
fn a_group_of_unreaped_processes_does_not_count_as_running() {
    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new("sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    let group = child.id();
    assert!(crate::shell::process_group_exists(group));
    child.kill().unwrap();
    let gone = (0..1000).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        !crate::shell::process_group_exists(group)
    });
    // Reap only now: until here the process was a zombie.
    child.wait().unwrap();
    assert!(gone, "a zombie counted as a running process");
}

#[cfg(unix)]
#[test]
fn a_refused_delete_is_remembered_for_the_chat_until_the_user_writes() {
    let engine = |policy: EffectPolicy| {
        EffectEngine::new(
            policy,
            Arc::new(AuditLog::in_memory().unwrap()),
            Arc::new(RwLock::new(
                modesty_secrets::SecretRedactor::default_patterns(),
            )),
            None,
        )
    };
    let exec = |command: &str| EffectRequest::ExecCommand {
        command: command.into(),
        cwd: Some("/srv/work".into()),
        timeout_secs: None,
    };
    let policy = EffectPolicy {
        exec_command: EffectDecision::Auto,
        allowed_workspaces: Vec::new(),
        deny_command_patterns: Vec::new(),
        confirm_command_patterns: vec!["rm -rf /".into()],
        ..EffectPolicy::default()
    };
    let (folder, one_file) = (exec("rm -rf build"), exec("rm -f build/lib"));

    let eng = engine(policy.clone());
    assert_eq!(eng.decide("chat", &folder), EffectDecision::Confirm);
    assert_eq!(eng.decide("chat", &one_file), EffectDecision::Auto);

    // Refused where nobody can be asked: the main chat may still ask.
    eng.record_denied("chat", &folder, "job step denied by Modesty effect policy");
    assert_eq!(eng.decide("chat", &folder), EffectDecision::Confirm);

    eng.record_denied("chat", &folder, "denied by user");
    assert_eq!(eng.decide("chat", &folder), EffectDecision::Deny);
    assert_eq!(eng.decide("chat", &one_file), EffectDecision::Deny);
    assert_eq!(eng.decide("chat", &exec("rm -f a")), EffectDecision::Auto);
    assert_eq!(eng.decide("other", &one_file), EffectDecision::Auto);
    let told = eng.record_denied("chat", &one_file, "denied by Modesty effect policy");
    assert!(told.output.contains("/srv/work/build"), "{}", told.output);

    eng.lift_refusals("chat");
    assert_eq!(eng.decide("chat", &folder), EffectDecision::Confirm);
    assert_eq!(eng.decide("chat", &one_file), EffectDecision::Auto);

    // Where a rule refuses folder deletes, it counts as a no as well.
    let eng = engine(EffectPolicy {
        deny_command_patterns: vec!["rm -rf /".into()],
        confirm_command_patterns: Vec::new(),
        ..policy
    });
    eng.record_denied("chat", &folder, "denied by Modesty effect policy");
    assert_eq!(eng.decide("chat", &one_file), EffectDecision::Deny);
}
