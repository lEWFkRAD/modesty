use crate::routes::openai::{
    openai_chat_sse_stream, resolve_openai_model, resolve_openai_session_key, OpenAiChatReq,
    OpenAiSseMeta,
};
use crate::web::health_status;
use crate::*;
use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Json, Router,
};
use modesty_core::{ChatMessage, ModestyConfig, ModestyRuntime, SessionSummary, StreamEvent};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

/// /api/health memory figures must be real on both Linux (/proc) and
/// Windows (kernel32), not the all-zero fallback.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn memory_stats_are_populated_and_consistent() {
    let (rss, process_swap) = read_process_memory_mib();
    assert!(rss > 0.0, "process RSS should be non-zero, got {rss}");
    assert!(process_swap >= 0.0);

    let (swap_total, swap_free, mem_total, mem_avail) = read_system_memory_mib();
    assert!(mem_total > 0.0, "total RAM should be non-zero");
    assert!(mem_avail > 0.0 && mem_avail <= mem_total);
    assert!(swap_total >= 0.0 && swap_free >= 0.0 && swap_free <= swap_total);
    assert!(rss < mem_total, "RSS {rss} MiB exceeds RAM {mem_total} MiB");

    // The page file query, not the commit-based fallback, should work.
    #[cfg(windows)]
    {
        let (total, in_use) = crate::web::win_mem::page_file_usage().expect("page file query");
        assert!(in_use <= total);
    }
}

#[test]
fn telegram_file_url_uses_file_prefix() {
    let base = "https://api.telegram.org/bot123:ABC";
    let url = telegram_file_url(base, "photos/file_1.jpg");
    assert_eq!(
        url,
        "https://api.telegram.org/file/bot123:ABC/photos/file_1.jpg"
    );
}

#[test]
fn web_ui_has_required_markers() {
    let html = web_ui_html();
    assert!(html.contains("/api/status"));
    assert!(html.contains("/api/chat"));
    assert!(html.contains("/api/rsi"));
    assert!(html.contains("/api/approvals"));
    assert!(html.contains("/api/sessions"));
    assert!(html.contains("/api/rsi/feedback"));
    // The page never asks for the full transcript.
    assert!(html.contains("view: 'chat'"));
    assert!(!html.contains("/messages')"));
    assert!(html.contains("tool_call_pending"));
    assert!(html.contains("Basalt") || html.contains("basalt"));
}

#[test]
fn nous_usage_response_shapes() {
    let missing = nous_usage_response(None, 1_700_000_000);
    assert_eq!(missing["available"], json!(false));
    let bad = nous_usage_response(Some("not json"), 1_700_000_000);
    assert_eq!(bad["available"], json!(false));
    let ok = nous_usage_response(
        Some(
            r#"{"fetched_at": 1699996400, "account": {"available": true, "plan": "Hermes Ultra"}}"#,
        ),
        1_700_000_000,
    );
    assert_eq!(ok["account"]["plan"], json!("Hermes Ultra"));
    assert_eq!(ok["age_seconds"], json!(3600));
    assert_eq!(ok["stale"], json!(false));
    let stale = nous_usage_response(Some(r#"{"fetched_at": 1699990000}"#), 1_700_000_000);
    assert_eq!(stale["stale"], json!(true));
}

#[test]
fn artifact_stable_id_matches_ios() {
    // Vectors computed with SHA256("{kind}|{content}"), first 12 bytes hex —
    // the same construction as ArtifactItem.stableId in ArtifactLibrary.swift.
    assert_eq!(
        artifact_stable_id("code", "hello"),
        "f1e699e924c89f98cd690027"
    );
    assert_eq!(
        artifact_stable_id("file", "/tmp/x/report.html"),
        "43767fc77b7555ce42e1461b"
    );
    assert_eq!(
        artifact_stable_id("html", "<html><head><title>T</title></head></html>"),
        "179e6b1267de74920d7a6bcc"
    );
}

#[test]
fn artifact_extraction_parity() {
    let session = SessionSummary {
        id: "s1".to_string(),
        title: "Test session".to_string(),
        updated_at: "2026-12-04T10:00:00Z".to_string(),
        message_count: 3,
        scope: None,
        origin: None,
        archived: false,
    };
    let code_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "Here:\n```rust\nfn main() {\n    let a = 1;\n    let b = 2;\n    println!\"{}\", a + b);\n}\n```\n".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
    let html_msg = ChatMessage {
        role: "assistant".to_string(),
        content:
            "<!doctype html>\n<html><head><title>Demo Page</title></head>\n<body>hi</body></html>"
                .to_string(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    let file_msg = ChatMessage {
        role: "assistant".to_string(),
        content: String::new(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: Some(json!([{
            "function": {
                "name": "file_attach",
                "arguments": "{\"path\": \"/tmp/x/report.html\", \"label\": \"Report\"}"
            }
        }])),
        images: None,
        tir_hops: None,
    };
    let short_msg = ChatMessage {
        role: "assistant".to_string(),
        content: "```python\nprint(1)\nprint(2)\n```".to_string(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    let all = collect_artifacts(&[(session, vec![code_msg, html_msg, file_msg, short_msg])]);
    // 2-line python fence is below the >= 4 line rule and must not appear.
    assert_eq!(all.len(), 3);
    let by_kind: std::collections::HashMap<&str, &ArtifactRecord> =
        all.iter().map(|a| (a.kind.as_str(), a)).collect();
    let code = by_kind["code"];
    assert_eq!(code.title, "fn main() {");
    assert_eq!(code.subtitle, "rust · 5 lines");
    assert_eq!(code.language.as_deref(), Some("rust"));
    assert_eq!(code.id, artifact_stable_id("code", &code.content));
    let html = by_kind["html"];
    assert_eq!(html.title, "Demo Page");
    assert_eq!(html.subtitle, "3 lines · HTML app");
    let file = by_kind["file"];
    assert_eq!(file.title, "Report");
    assert_eq!(file.subtitle, "report.html");
    assert_eq!(file.content, "/tmp/x/report.html");
    assert_eq!(file.session_id, "s1");
    assert_eq!(file.message_index, 2);
}

#[tokio::test]
async fn create_session_accepts_empty_valid_and_non_json_bodies() {
    let tmp_dir = std::env::temp_dir().join(format!("modesty-gw-test-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/api/sessions");

    // Empty body: the historical create call.
    let resp = client.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    assert!(created["id"].as_str().is_some_and(|s| !s.is_empty()));

    // Valid JSON body: the origin field is honored.
    let resp = client
        .post(&url)
        .json(&json!({"origin": "TestBox"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    assert_eq!(created["origin"], "TestBox");

    // Non-JSON body: must not 400. The pre-origin handler ignored the
    // body entirely, and existing clients may post form/plain bodies.
    let resp = client
        .post(&url)
        .header("content-type", "text/plain")
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    assert!(created["id"].as_str().is_some_and(|s| !s.is_empty()));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn build_router_creates() {
    // Router construction must not panic; runtime is opaque here.
    // Use a minimal check via type-level assertion.
    fn _takes_router(_r: Router) {}
    let _ = _takes_router;
}

#[tokio::test]
async fn sovereign_studio_endpoints_end_to_end() {
    let tmp_dir = std::env::temp_dir().join(format!("modesty-gw-test-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    let repo_dir = tmp_dir.join("repo");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(repo_dir.join("sample.txt"), "before\n").unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );
    let base = format!("http://{addr}");

    // 1. Scopes GET & POST active
    let sc: Value = client
        .get(format!("{base}/api/scopes"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sc["active"], "default");
    assert!(sc["scopes"].as_array().unwrap().len() >= 5);

    let set_sc: Value = client
        .post(format!("{base}/api/scopes/active"))
        .json(&json!({"scope": "accounting"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_sc["ok"], true);
    assert_eq!(set_sc["active"], "accounting");
    assert_eq!(set_sc["active_definition"]["no_rsi_export"], true);

    // 2. Audit verify
    let av: Value = client
        .post(format!("{base}/api/audit/verify"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(av["ok"], true);

    // 3. Sentinel webhook ingest (no mutation) -> list -> approve (applies diff + audits)
    let diff = "--- a/sample.txt\n+++ b/sample.txt\n@@ -1,1 +1,1 @@\n-before\n+after\n";
    let ingested: Value = client
        .post(format!("{base}/api/webhook/sentinel"))
        .json(&json!({
            "source": "code",
            "title": "unit test broke",
            "summary": "sample.txt mismatch",
            "proof": "Reproduced in bwrap (15ms)",
            "repo_path": repo_dir.to_string_lossy(),
            "diff": diff,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ingested["ok"], true);
    assert_eq!(ingested["created"], true);
    let cid = ingested["case"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(),
        "before\n"
    );

    let cases: Value = client
        .get(format!("{base}/api/sentinels/cases"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cases["open_count"], 1);

    let approved: Value = client
        .post(format!("{base}/api/sentinels/cases/{cid}/approve"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["ok"], true);
    assert_eq!(approved["case"]["status"], "approved");
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(),
        "after\n"
    );

    // Verify audit chain now has 1 verified chained record from sentinel approve
    let av2: Value = client
        .post(format!("{base}/api/audit/verify"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(av2["ok"], true);
    assert_eq!(av2["verified"], 1);

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn persist_uploaded_attachments_handles_images_text_and_binary() {
    use base64::Engine;
    let tmp = std::env::temp_dir().join(format!("modesty-upload-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();

    let png_b64 = base64::engine::general_purpose::STANDARD.encode([0x89u8, b'P', b'N', b'G']);
    let img_url = format!("data:image/png;base64,{png_b64}");
    let txt_b64 = base64::engine::general_purpose::STANDARD.encode(b"hello synthwave\n");
    let bin_b64 = base64::engine::general_purpose::STANDARD.encode([0x00u8, 0x01, 0x02, 0xFF]);

    let files = vec![
        UploadedFile {
            name: "../../evil/notes.md".into(),
            mime: "text/markdown".into(),
            data: format!("data:text/markdown;base64,{txt_b64}"),
        },
        UploadedFile {
            name: "report.pdf".into(),
            mime: "application/pdf".into(),
            data: bin_b64,
        },
    ];

    let (imgs, notes) = persist_uploaded_attachments(&tmp, std::slice::from_ref(&img_url), &files);
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0], img_url);
    assert_eq!(notes.len(), 3);
    assert!(notes[0].contains("[Attached image #1"));
    assert!(notes[1].contains("[Attached file: notes.md"));
    assert!(notes[1].contains("hello synthwave"));
    assert!(!notes[1].contains(".."));
    assert!(notes[2].contains("[Attached file: report.pdf (application/pdf"));

    let saved: Vec<_> = std::fs::read_dir(tmp.join("uploads"))
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(saved.len(), 3);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn harness_ergonomics_http_routes_end_to_end() {
    let tmp_dir = std::env::temp_dir().join(format!("modesty-ergo-gw-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    let repo_dir = tmp_dir.join("repo");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();

    // Init temp git repo for checkpoint routes
    for args in [
        vec!["init"],
        vec!["config", "user.email", "test@modesty.local"],
        vec!["config", "user.name", "Modesty Test"],
    ] {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(&args)
            .status()
            .unwrap();
        assert!(st.success());
    }
    std::fs::write(repo_dir.join("notes.txt"), "initial\n").unwrap();
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["commit", "-m", "init"])
        .status()
        .unwrap()
        .success());

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: repo_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let sid = rt.create_session().await;
    rt.sessions
        .save_session_todos(
            &sid,
            &[
                modesty_core::TodoItem {
                    id: "1".into(),
                    content: "Build Wave 2".into(),
                    status: "active".into(),
                },
                modesty_core::TodoItem {
                    id: "2".into(),
                    content: "Verify tests".into(),
                    status: "pending".into(),
                },
            ],
        )
        .await
        .unwrap();

    // Spawn a background task + create a checkpoint
    let bg = rt
        .bg_tasks
        .spawn_task(
            "echo task_banner; sleep 30",
            &repo_dir,
            Some("demo server"),
            rt.redactor.clone(),
        )
        .await
        .unwrap();
    rt.checkpoints
        .create_checkpoint(&sid, "turn-cp-1", "before edit")
        .unwrap();
    std::fs::write(repo_dir.join("notes.txt"), "edited\n").unwrap();

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );
    let base = format!("http://{addr}");

    // 1. GET /api/todos/:session
    let todos: Value = client
        .get(format!("{base}/api/todos/{sid}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(todos["session_id"], sid);
    assert_eq!(todos["items"].as_array().unwrap().len(), 2);
    assert_eq!(todos["items"][0]["content"], "Build Wave 2");

    // 2. GET /api/tasks, GET /api/tasks/:id/output, POST /api/tasks/:id/kill
    let tasks: Value = client
        .get(format!("{base}/api/tasks"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(tasks["tasks"][0]["id"], bg.id);

    for _ in 0..20 {
        let out: Value = client
            .get(format!("{base}/api/tasks/{}/output?tail=20", bg.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if out["output"].as_str().unwrap_or("").contains("task_banner") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let killed: Value = client
        .post(format!("{base}/api/tasks/{}/kill", bg.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(killed["ok"], true);
    assert_eq!(killed["status"], "killed");

    // 3. GET /api/checkpoints/:session & POST /api/checkpoints/:session/:turn/restore
    let cps: Value = client
        .get(format!("{base}/api/checkpoints/{sid}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cps["checkpoints"].as_array().unwrap().len(), 1);
    assert_eq!(cps["checkpoints"][0]["turn_id"], "turn-cp-1");

    let restored: Value = client
        .post(format!("{base}/api/checkpoints/{sid}/turn-cp-1/restore"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["ok"], true);
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("notes.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "initial\n"
    );

    // 4. POST /api/ask/:id (404 when missing, 200 when pending)
    let missing = client
        .post(format!("{base}/api/ask/does-not-exist"))
        .json(&json!({"answer": "hi", "selected": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let (ask_tx, mut ask_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_wait = rt.clone();
    let ask_task = tokio::spawn(async move {
        rt_wait
            .wait_ask_user(
                "Pick mode".into(),
                vec!["fast".into(), "safe".into()],
                false,
                std::time::Duration::from_secs(5),
                &ask_tx,
            )
            .await
    });
    let ask_id = match ask_rx.recv().await.unwrap() {
        StreamEvent::AskUser { id, .. } => id,
        other => panic!("expected AskUser, got {:?}", other),
    };
    let resolved: Value = client
        .post(format!("{base}/api/ask/{ask_id}"))
        .json(&json!({"answer": "safe", "selected": ["safe"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved["ok"], true);
    let outcome = ask_task.await.unwrap();
    assert!(outcome.ok);
    assert!(outcome.output.contains("safe"));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn extract_openai_images_handles_multimodal_payloads() {
    let content = json!([
        {"type": "text", "text": "Check my markup"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA"}},
        {"type": "image_url", "image_url": "data:image/png;base64,BBB"}
    ]);
    assert_eq!(extract_openai_text(&content), "Check my markup");
    assert_eq!(
        extract_openai_images(&content),
        vec![
            "data:image/png;base64,AAA".to_string(),
            "data:image/png;base64,BBB".to_string()
        ]
    );
}

#[test]
fn voice_mime_allowlist_and_webm_before_opus() {
    assert_eq!(
        sanitize_audio_mime("audio/webm;codecs=opus"),
        Some(("audio/webm", "webm"))
    );
    assert_eq!(
        sanitize_audio_mime("audio/ogg; codecs=opus"),
        Some(("audio/ogg", "ogg"))
    );
    assert_eq!(
        sanitize_audio_mime("audio/x-wav"),
        Some(("audio/wav", "wav"))
    );
    assert_eq!(sanitize_audio_mime("audio/mp4"), Some(("audio/mp4", "m4a")));
    assert_eq!(
        sanitize_audio_mime("audio/flac"),
        Some(("audio/flac", "flac"))
    );
    // Header injection / unsupported MIME rejected
    assert_eq!(sanitize_audio_mime("audio/wav\r\nX-Injected: 1"), None);
    assert_eq!(sanitize_audio_mime("text/html"), None);
}

#[test]
fn hmac_sha1_matches_rfc2202_vector() {
    // RFC 2202 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
    let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
    let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
}

#[tokio::test]
async fn serve_file_denylist_traversal_and_security_headers() {
    let tmp = std::env::temp_dir().join(format!("modesty-file-sec-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    let uploads_dir = data_dir.join("uploads");
    let work_dir = tmp.join("workspace");
    let outside_dir = tmp.join("outside");
    std::fs::create_dir_all(&uploads_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: work_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Ensure real/extra secret files exist after vault initialization
    let _ = std::fs::write(data_dir.join("apns_key.p8"), "private-p8");
    let _ = std::fs::write(data_dir.join("gateway_token"), "tok-secret");
    if !data_dir.join("vault.enc").exists() {
        std::fs::write(data_dir.join("vault.enc"), "encrypted-vault").unwrap();
    }
    std::fs::write(work_dir.join("leak.db"), "sqlite-bytes").unwrap();
    std::fs::write(
        work_dir.join("index.html"),
        "<h1>Hello</h1><script>1</script>",
    )
    .unwrap();
    std::fs::write(work_dir.join("pic.svg"), "<svg></svg>").unwrap();
    std::fs::write(uploads_dir.join("clip.bin"), b"0123456789abcdef").unwrap();
    std::fs::write(outside_dir.join("secret.txt"), "outside").unwrap();

    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );
    let base = format!("http://{addr}");

    // Hard denylist: master.key, vault.enc, apns_key.p8, gateway_token, *.db, ../ traversal -> 403
    for denied in [
        data_dir.join("master.key").to_string_lossy().to_string(),
        data_dir.join("vault.enc").to_string_lossy().to_string(),
        data_dir.join("apns_key.p8").to_string_lossy().to_string(),
        data_dir.join("gateway_token").to_string_lossy().to_string(),
        "~/.modesty/master.key".to_string(),
        "~/.modesty/apns_key.p8".to_string(),
        work_dir.join("leak.db").to_string_lossy().to_string(),
        format!("{}/../outside/secret.txt", work_dir.display()),
        outside_dir.join("secret.txt").to_string_lossy().to_string(),
    ] {
        let resp = client
            .get(format!("{base}/api/file"))
            .query(&[("path", denied.as_str())])
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for denied path {denied}"
        );
    }

    // Allowed HTML file gets X-Content-Type-Options: nosniff + sandbox CSP
    let html_resp = client
        .get(format!("{base}/api/file"))
        .query(&[(
            "path",
            work_dir.join("index.html").to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .unwrap();
    assert_eq!(html_resp.status(), StatusCode::OK);
    assert_eq!(
        html_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let csp = html_resp
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("sandbox allow-scripts"),
        "missing sandbox CSP: {csp}"
    );

    // Allowed SVG file also gets sandbox CSP + nosniff
    let svg_resp = client
        .get(format!("{base}/api/file"))
        .query(&[("path", work_dir.join("pic.svg").to_string_lossy().as_ref())])
        .send()
        .await
        .unwrap();
    assert_eq!(svg_resp.status(), StatusCode::OK);
    assert!(svg_resp.headers().contains_key("content-security-policy"));
    assert_eq!(
        svg_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    // Allowed upload file supports bounded Range streaming (206 Partial Content)
    let range_resp = client
        .get(format!("{base}/api/file"))
        .query(&[(
            "path",
            uploads_dir.join("clip.bin").to_string_lossy().as_ref(),
        )])
        .header("Range", "bytes=4-9")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes 4-9/16")
    );
    assert_eq!(range_resp.bytes().await.unwrap().as_ref(), b"456789");

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn public_host_auth_case_insensitive_cookie_and_csrf_guard() {
    // MOD-24: DEFAULT_PUBLIC_HOST ships empty; tests pin the host they exercise.
    std::env::set_var("MODESTY_PUBLIC_HOST", "modesty.onyxisystems.com");
    let tmp = std::env::temp_dir().join(format!("modesty-auth-sec-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    let uploads_dir = data_dir.join("uploads");
    std::fs::create_dir_all(&uploads_dir).unwrap();
    std::fs::write(data_dir.join("gateway_token"), "super-secret-token-42\n").unwrap();
    std::fs::write(uploads_dir.join("hello.txt"), "hi-ios").unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    let client = crate::build_http_client(None, None, true);
    let base = format!("http://{addr}");

    // 1. Case-insensitive public host WITHOUT token -> 401
    let unauth = client
        .get(format!("{base}/api/health"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM:443")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Bearer token on case-insensitive public host -> 200
    let with_bearer = client
        .get(format!("{base}/api/health"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .header("Authorization", "Bearer super-secret-token-42")
        .send()
        .await
        .unwrap();
    assert_eq!(with_bearer.status(), StatusCode::OK);

    // 3. POST /api/auth/login sets HttpOnly; Secure; SameSite=Lax cookie on public host
    let login = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .header("Origin", "https://modesty.onyxisystems.com")
        .json(&json!({"token": "super-secret-token-42"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let set_cookie = login
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(set_cookie.contains("modesty_session=super-secret-token-42"));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Lax"));

    // 4. Cookie auth on public host -> 200
    let with_cookie = client
        .get(format!("{base}/api/health"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .header("Cookie", "modesty_session=super-secret-token-42")
        .send()
        .await
        .unwrap();
    assert_eq!(with_cookie.status(), StatusCode::OK);

    // 5. Native iOS ?token= still works on /api/file
    let media_qtok = client
        .get(format!("{base}/api/file"))
        .query(&[
            (
                "path",
                uploads_dir.join("hello.txt").to_string_lossy().as_ref(),
            ),
            ("token", "super-secret-token-42"),
        ])
        .header("Host", "modesty.onyxisystems.com")
        .send()
        .await
        .unwrap();
    assert_eq!(media_qtok.status(), StatusCode::OK);
    assert_eq!(media_qtok.text().await.unwrap(), "hi-ios");

    // 6. Initial GET /?token= redirects to / and sets cookie (strips ?token= from URL)
    let boot = client
        .get(format!("{base}/?token=super-secret-token-42"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .send()
        .await
        .unwrap();
    assert_eq!(boot.status(), StatusCode::FOUND);
    assert_eq!(
        boot.headers().get("location").and_then(|v| v.to_str().ok()),
        Some("/")
    );
    assert!(boot.headers().contains_key("set-cookie"));

    // 7. CSRF Origin guard blocks untrusted cross-origin POST, allows localhost/public/no-Origin
    let blocked_csrf = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "https://evil.attacker.example")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_csrf.status(), StatusCode::FORBIDDEN);

    let allowed_local = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "http://127.0.0.1:7777")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_local.status(), StatusCode::OK);

    let allowed_no_origin = client
        .post(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_no_origin.status(), StatusCode::OK);

    // 8. Push register rejects invalid APNs tokens with 400
    let bad_push = client
        .post(format!("{base}/api/push/register"))
        .json(&json!({"token": "../not-hex"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_push.status(), StatusCode::BAD_REQUEST);

    // 9. Twilio webhook fails closed (503) when unconfigured
    let uncfg_sms = client
        .post(format!("{base}/api/sms/twilio"))
        .form(&[("From", "+15551234567"), ("Body", "hi")])
        .send()
        .await
        .unwrap();
    assert_eq!(uncfg_sms.status(), StatusCode::SERVICE_UNAVAILABLE);

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn twilio_hmac_validation() {
    let tmp = std::env::temp_dir().join(format!("modesty-twilio-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let mut vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    vault
        .set("sms", "auth_token", "twilio-secret-token")
        .unwrap();
    // A blank list lets nobody in, so list the number this test texts from.
    vault.set("sms", "allowed_from", "+15551234567").unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );
    let base = format!("http://{addr}");

    // Twilio webhook rejects missing/bad HMAC signature with 403, accepts valid HMAC-SHA1
    let missing_sig = client
        .post(format!("{base}/api/sms/twilio"))
        .form(&[("From", "+15551234567"), ("Body", "/rsi")])
        .send()
        .await
        .unwrap();
    assert_eq!(missing_sig.status(), StatusCode::FORBIDDEN);

    let bad_sig = client
        .post(format!("{base}/api/sms/twilio"))
        .header("X-Twilio-Signature", "invalid-sig")
        .form(&[("From", "+15551234567"), ("Body", "/rsi")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sig.status(), StatusCode::FORBIDDEN);

    let mut params = BTreeMap::new();
    params.insert("From".to_string(), "+15551234567".to_string());
    params.insert("Body".to_string(), "/rsi".to_string());
    let expected_url = format!("http://{addr}/api/sms/twilio");
    let valid_sig = compute_twilio_signature("twilio-secret-token", &expected_url, &params);
    let ok_sms = client
        .post(format!("{base}/api/sms/twilio"))
        .header("X-Twilio-Signature", valid_sig)
        .form(&params)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_sms.status(), StatusCode::OK);
    let xml = ok_sms.text().await.unwrap();
    assert!(xml.contains("<Response><Message>Modesty RSI:"));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn jobs_api_endpoints_work_end_to_end() {
    use modesty_core::jobs::{
        Actor, ActorRole, Budget, ExpectSpec, Idempotency, JobPlan, StepAction, StepClass,
        StepSpec, VersionPin, PLAN_SCHEMA_VERSION,
    };

    let tmp = std::env::temp_dir().join(format!("modesty-jobs-api-test-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Seed a durable job with a confirm_first step + verify step
    let plan = JobPlan {
        schema: PLAN_SCHEMA_VERSION,
        goal: "Gateway jobs UI test".to_string(),
        scope: "code".to_string(),
        workdir: ".".to_string(),
        git_repo: None,
        git_base_ref: None,
        pin: VersionPin::current("test-build", "inkling2-mini", "default", "bf16"),
        budget: Budget::default(),
        est_minutes: 5,
        steps: vec![
            StepSpec {
                id: "step_confirm".to_string(),
                title: "Needs operator approval".to_string(),
                class: StepClass::ConfirmFirst,
                idempotency: Idempotency::Keyed,
                action: StepAction::WriteFile {
                    path: "out.txt".to_string(),
                    content: "approved".to_string(),
                },
                loop_passes: 1,
                est_ms: 1000,
                expect: None,
                worker: String::new(),
                handoff_ttl_ms: None,
                on_expire: Default::default(),
            },
            StepSpec {
                id: "step_verify".to_string(),
                title: "Verify out.txt".to_string(),
                class: StepClass::Verify,
                idempotency: Idempotency::Keyed,
                action: StepAction::Noop,
                loop_passes: 0,
                est_ms: 500,
                expect: Some(ExpectSpec {
                    file: "out.txt".to_string(),
                    exists: true,
                    contains: Some("approved".to_string()),
                    ..Default::default()
                }),
                worker: String::new(),
                handoff_ttl_ms: None,
                on_expire: Default::default(),
            },
        ],
    };
    let sys = Actor::new("test", ActorRole::System);
    let job_id = rt.jobs.create_job(&plan, &sys).unwrap();

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let base = format!("http://{addr}");
    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );

    // 1. GET /api/jobs
    let list: Value = client
        .get(format!("{base}/api/jobs"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["ok"], true);
    assert_eq!(list["summary"]["total"], 1);
    assert_eq!(list["jobs"][0]["job_id"], job_id);

    // 2. GET /api/jobs/:id
    let detail: Value = client
        .get(format!("{base}/api/jobs/{job_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["ok"], true);
    assert_eq!(detail["state"]["plan"]["goal"], "Gateway jobs UI test");

    // 3. POST /api/jobs/:id/control (pause, then invalid -> 400, then run)
    let paused: Value = client
        .post(format!("{base}/api/jobs/{job_id}/control"))
        .json(&json!({ "control": "pause" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(paused["ok"], true);
    assert_eq!(paused["state"]["control"], "pause");

    let bad_ctrl = client
        .post(format!("{base}/api/jobs/{job_id}/control"))
        .json(&json!({ "control": "explode" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ctrl.status(), StatusCode::BAD_REQUEST);

    let resumed: Value = client
        .post(format!("{base}/api/jobs/{job_id}/control"))
        .json(&json!({ "control": "run" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resumed["ok"], true);
    assert_eq!(resumed["state"]["control"], "run");

    // 4. POST /api/jobs/:id/approve (resolves current step automatically when omitted)
    let approved: Value = client
        .post(format!("{base}/api/jobs/{job_id}/approve"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["ok"], true);
    assert_eq!(approved["step_id"], "step_confirm");
    assert!(approved["state"]["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "step_confirm"));

    // 5. POST /api/jobs/:id/deny on explicit step
    let denied: Value = client
        .post(format!("{base}/api/jobs/{job_id}/deny"))
        .json(&json!({ "step_id": "step_verify" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(denied["ok"], true);
    assert!(denied["state"]["denied"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "step_verify"));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn subagents_api_endpoints_work_end_to_end() {
    let tmp = std::env::temp_dir().join(format!("modesty-subagents-gw-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Seed a persisted subagent run into sessions.db so we can exercise list, detail, 404, and status
    let seeded = modesty_core::SubagentInfo {
        id: "sub-seed0001".to_string(),
        parent_session_id: "sess-xyz".to_string(),
        scope: Some("code".to_string()),
        role: "researcher".to_string(),
        persona: "researcher".to_string(),
        model: "inkling2-mini".to_string(),
        thinking_level: "high".to_string(),
        read_only: true,
        status: "done".to_string(),
        step: 3,
        max_steps: 8,
        elapsed_ms: 2100,
        tir_hops: 5,
        tool_calls: 2,
        last_activity: "completed".to_string(),
        prompt: "Audit subagent API".to_string(),
        prompt_preview: "Audit subagent API".to_string(),
        summary: "All endpoints verified.".to_string(),
        steering_count: 1,
        created_at: "2026-12-04T00:00:00Z".to_string(),
        updated_at: "2026-12-04T00:00:02Z".to_string(),
    };
    let ev = modesty_core::SubagentTraceEvent {
        seq: 1,
        ts: "2026-12-04T00:00:01Z".to_string(),
        kind: "steer".to_string(),
        label: "Steered by human".to_string(),
        detail: "focus on routes".to_string(),
        ok: Some(true),
        elapsed_ms: 800,
    };
    rt.sessions
        .save_subagent_run(&seeded, std::slice::from_ref(&ev), &[])
        .await
        .unwrap();

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );
    let base = format!("http://{addr}");

    // 1. GET /api/subagents?session_id=sess-xyz
    let list: Value = client
        .get(format!("{base}/api/subagents?session_id=sess-xyz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["ok"], true);
    assert_eq!(list["subagents"].as_array().unwrap().len(), 1);
    assert_eq!(list["subagents"][0]["id"], "sub-seed0001");
    assert_eq!(list["summary"]["done"], 1);
    assert!(list.get("delta").is_none());

    // 1b. A caller that names the rows it holds gets only what changed.
    let poll = |known: String| {
        let url = format!("{base}/api/subagents?session_id=sess-xyz&known={known}");
        let request = client.get(url);
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    let first = poll(String::new()).await;
    assert_eq!(first["delta"]["rows"][0]["info"], list["subagents"][0]);
    let version = first["delta"]["rows"][0]["v"].as_str().unwrap().to_string();
    let unchanged = poll(version.clone()).await;
    assert_eq!(unchanged["delta"], json!({ "elapsed": {} }));
    assert_eq!(unchanged["summary"], list["summary"]);
    let mut finished = seeded.clone();
    finished.last_activity = "second pass".to_string();
    finished.updated_at = "2026-12-04T00:00:03Z".to_string();
    rt.sessions
        .save_subagent_run(&finished, &[ev], &[])
        .await
        .unwrap();
    let changed = poll(version).await;
    assert_eq!(
        changed["delta"]["rows"][0]["info"]["last_activity"],
        "second pass"
    );

    // 2. GET /api/subagents/sub-seed0001
    let detail: Value = client
        .get(format!("{base}/api/subagents/sub-seed0001"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["ok"], true);
    assert_eq!(detail["subagent"]["summary"], "All endpoints verified.");
    assert_eq!(detail["events"].as_array().unwrap().len(), 1);
    assert_eq!(detail["events"][0]["kind"], "steer");

    // 3. GET /api/subagents/missing -> 404
    let missing = client
        .get(format!("{base}/api/subagents/sub-missing"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // 4. POST /api/subagents/spawn rejects empty prompt with 400
    let bad_spawn = client
        .post(format!("{base}/api/subagents/spawn"))
        .json(&json!({ "session_id": "sess-xyz", "role": "coder", "prompt": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_spawn.status(), StatusCode::BAD_REQUEST);

    // 5. GET /api/status includes subagent counts
    let status: Value = client
        .get(format!("{base}/api/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status.get("active_subagents").is_some());
    assert_eq!(status["subagents"]["total"], 1);

    // 6. GET /api/preview-panels returns clean JSON registry & strip_token_from_query strips token
    let panels: Value = client
        .get(format!("{base}/api/preview-panels"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(panels["ok"], true);
    assert!(panels["build_watch"].is_object());
    assert_eq!(
        strip_token_from_query(Some("token=secret123&since=42")),
        "?since=42"
    );
    assert_eq!(strip_token_from_query(Some("token=secret123")), "");

    // 7. GET /api/build-watch strips ?token= on 307 redirect and sets nosniff
    let no_redir = crate::build_http_client(None, None, true);
    let redir = no_redir
        .get(format!("{base}/api/build-watch?token=abc&view=build"))
        .send()
        .await
        .unwrap();
    assert_eq!(redir.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        redir
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/api/build-watch/?view=build")
    );
    assert_eq!(
        redir
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn sanitize_telegram_text_redacts_bot_token() {
    let raw = "error sending request for url (https://api.telegram.org/bot123456:SECRET_TOKEN_XYZ/getUpdates?timeout=30)";
    let clean = sanitize_telegram_text(raw);
    assert!(!clean.contains("123456:SECRET_TOKEN_XYZ"));
    assert!(clean.contains("api.telegram.org/bot[REDACTED]/getUpdates?timeout=30"));
}

#[test]
fn constant_time_eq_handles_equal_unequal_and_different_lengths() {
    assert!(constant_time_eq(b"secret-token-123", b"secret-token-123"));
    assert!(constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"secret-token-123", b"secret-token-124"));
    assert!(!constant_time_eq(b"short", b"much-longer-token"));
    assert!(!constant_time_eq(b"", b"a"));
}

#[test]
fn build_watch_url_query_and_path_hardening() {
    assert_eq!(
        parse_loopback_build_watch_url("http://127.0.0.1:8777/"),
        Some("http://127.0.0.1:8777".to_string())
    );
    assert_eq!(
        parse_loopback_build_watch_url("http://localhost:9000"),
        Some("http://localhost:9000".to_string())
    );
    assert_eq!(
        parse_loopback_build_watch_url("http://[::1]:8777"),
        Some("http://[::1]:8777".to_string())
    );
    // Reject userinfo tricks, non-loopback hosts, and non-http schemes
    assert_eq!(
        parse_loopback_build_watch_url("http://127.0.0.1:8777@evil.example"),
        None
    );
    assert_eq!(
        parse_loopback_build_watch_url("http://evil.example:8777"),
        None
    );
    assert_eq!(
        parse_loopback_build_watch_url("https://127.0.0.1:8777"),
        None
    );

    assert_eq!(
        normalize_build_watch_rel_path("../../etc/passwd"),
        "etc/passwd"
    );
    assert_eq!(
        normalize_build_watch_rel_path("/p/../api/draft"),
        "api/draft"
    );
    assert_eq!(strip_token_from_query(Some("TOKEN=sec&foo=1")), "?foo=1");
    assert_eq!(strip_token_from_query(Some("Token=sec")), "");
    assert_eq!(
        extract_query_token(Some("a=1&token=abc%2B123%2Fxyz%3D&b=2")),
        Some("abc+123/xyz=".to_string())
    );
}

#[tokio::test]
async fn chat_sse_client_disconnect_preserves_active_turn() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;

    // Mock LLM server: accept the request, count it, then hang (no response)
    // until the gateway cancels the turn.
    let hits = Arc::new(AtomicUsize::new(0));
    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = llm_listener.local_addr().unwrap();
    let hits_srv = Arc::clone(&hits);
    let llm = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = llm_listener.accept().await else {
                break;
            };
            hits_srv.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(15)).await;
            });
        }
    });

    let tmp = std::env::temp_dir().join(format!("modesty-sse-cancel-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = ModestyConfig {
        data_dir: tmp.join("data").to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        base_url: format!("http://{llm_addr}/v1"),
        model: "llama3-70b".to_string(),
        tir_mode: "off".to_string(),
        ..Default::default()
    };
    cfg.proprioception.hardware = false;
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let app = build_router(Arc::clone(&rt));
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app).await;
    });

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{gw_addr}/api/chat"))
        .json(&json!({ "session_id": sid, "message": "hello there" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Wait until the turn is genuinely active and the LLM request is in flight.
    let mut active = false;
    for _ in 0..100 {
        if rt.active_session_ids().iter().any(|s| s == &sid) && hits.load(Ordering::SeqCst) > 0 {
            active = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(active, "turn should be active and awaiting the LLM");

    // Drop the SSE response (HTTP client disconnect).
    // MOD-750: turns survive client disconnects until explicitly stopped or completed.
    drop(resp);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        rt.active_session_ids().iter().any(|s| s == &sid),
        "active turn must survive SSE client disconnect (MOD-750)"
    );

    // Explicit cancellation still terminates the active turn promptly.
    assert!(rt.cancel_active_turn(&sid));
    let mut cancelled = false;
    for _ in 0..150 {
        if rt.active_session_ids().is_empty() {
            cancelled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        cancelled,
        "explicit cancel_session must terminate the active turn"
    );

    llm.abort();
    gw.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Voice and the phone app wait only a few seconds for the answer to an approval.
#[cfg(unix)]
#[tokio::test]
async fn an_approved_action_is_recorded_after_the_approving_app_hangs_up() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: dir.path().join("data").display().to_string(),
        cwd: dir.path().display().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    let pending = rt.effects.queue_approval_for_tool(
        &sid,
        modesty_effects::EffectRequest::ExecCommand {
            command: "sleep 1; echo finished".into(),
            cwd: None,
            timeout_secs: Some(30),
        },
        Some("call_1".into()),
        Some("terminal".into()),
    );
    let app = build_router(Arc::clone(&rt));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gateway = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let answer = reqwest::Client::new()
        .post(format!("http://{addr}/api/approvals/{}/decide", pending.id))
        .json(&json!({ "approve": true }))
        .timeout(Duration::from_millis(300))
        .send()
        .await;
    assert!(answer.is_err_and(|e| e.is_timeout()));

    let mut result = None;
    for _ in 0..100 {
        let messages = rt.sessions.get_messages(&sid).await.unwrap();
        result = messages.into_iter().find(|m| m.role == "tool");
        if result.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let result = result.expect("the chat keeps what the action did");
    assert!(result.content.contains("finished"), "{}", result.content);
    let audit = rt.effects.audit_recent(1).unwrap().remove(0);
    assert_eq!((audit.decision.as_str(), audit.ok), ("approved", true));
    gateway.abort();
}

#[tokio::test]
async fn gateway_enforces_per_route_json_body_limit() {
    let tmp = std::env::temp_dir().join(format!("modesty-body-limit-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.join("data").to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let big = format!(
        "{{\"token\":\"{}\",\"platform\":\"apns\",\"pad\":\"{}\"}}",
        "a".repeat(64),
        "x".repeat(2 * 1024 * 1024)
    );
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/api/push/register"))
        .header("content-type", "application/json")
        .body(big)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::PAYLOAD_TOO_LARGE,
        "JSON routes must enforce a tighter body cap than the 160 MiB upload default"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn telegram_photo_rejected_for_non_allowlisted_user() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let mock_app = Router::new().fallback(move || {
        let hits_srv = hits_srv.clone();
        async move {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            (StatusCode::OK, Json(json!({"ok": true})))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let tmp = std::env::temp_dir().join(format!("modesty-tg-sec-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let allowed = vec![111_222_333i64];
    let mut sessions = HashMap::new();
    let mut modes = HashMap::new();

    // Unauthorized chat_id tries `/photo` — MUST be ignored with zero Telegram API calls
    let upd = json!({
        "message": {
            "chat": { "id": 999_888_777i64 },
            "text": "/photo /etc/passwd"
        }
    });
    handle_telegram_update(
        &client,
        &base,
        &rt,
        &allowed,
        &mut sessions,
        &mut modes,
        &upd,
    )
    .await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "non-allowlisted user must never invoke /photo or trigger Telegram API calls"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn security_hardening_csrf_dns_rebinding_xml_logout_and_fcm() {
    // MOD-24: DEFAULT_PUBLIC_HOST ships empty; tests pin the host they exercise.
    std::env::set_var("MODESTY_PUBLIC_HOST", "modesty.onyxisystems.com");
    let tmp = std::env::temp_dir().join(format!("modesty-hardening-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    let work_dir = tmp.join("workspace");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::write(data_dir.join("gateway_token"), "tok+secret/42\n").unwrap();
    std::fs::write(
        data_dir.join("pairing_url"),
        "https://modesty.onyxisystems.com\n",
    )
    .unwrap();
    std::fs::write(
        work_dir.join("payload.xml"),
        "<x:script xmlns:x=\"http://www.w3.org/1999/xhtml\">alert(1)</x:script>",
    )
    .unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: work_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<crate::client_conn::ClientConn>(),
        )
        .await;
    });
    let client = crate::build_http_client(None, None, true);
    let base = format!("http://{addr}");

    // 1. Origin: null rejected on public host (cookie auth & even Electron UA)
    let null_pub = client
        .post(format!("{base}/api/sessions"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Cookie", "modesty_session=tok+secret/42")
        .header("Origin", "null")
        .header("User-Agent", "Mozilla/5.0 Electron/32.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(null_pub.status(), StatusCode::FORBIDDEN);

    // 2. Origin: null allowed on public host ONLY with valid Authorization: Bearer
    let null_pub_bearer = client
        .post(format!("{base}/api/sessions"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Authorization", "Bearer tok+secret/42")
        .header("Origin", "null")
        .send()
        .await
        .unwrap();
    assert_eq!(null_pub_bearer.status(), StatusCode::OK);

    // 2b. Native Modesty Desktop WebView CORS (modesty://localhost) works on public host
    // with preflight OPTIONS returning 204 and authenticated GET returning ACAO.
    let desktop_preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/api/status"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Origin", "modesty://localhost")
        .header("Access-Control-Request-Method", "GET")
        .header("Access-Control-Request-Headers", "authorization")
        .send()
        .await
        .unwrap();
    assert_eq!(desktop_preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        desktop_preflight
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("modesty://localhost")
    );
    let desktop_get = client
        .get(format!("{base}/api/health"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Origin", "modesty://localhost")
        .header("Authorization", "Bearer tok+secret/42")
        .send()
        .await
        .unwrap();
    assert_eq!(desktop_get.status(), StatusCode::OK);
    assert_eq!(
        desktop_get
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("modesty://localhost")
    );
    let evil_preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/api/status"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_ne!(evil_preflight.status(), StatusCode::NO_CONTENT);
    assert!(evil_preflight
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .is_none());

    // 3. Origin: null on loopback requires Electron UA (or valid Bearer)
    let null_local_browser = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "null")
        .header("User-Agent", "Mozilla/5.0 Safari/605.1.15")
        .send()
        .await
        .unwrap();
    assert_eq!(null_local_browser.status(), StatusCode::FORBIDDEN);

    let null_local_electron = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "null")
        .header("User-Agent", "Mozilla/5.0 Electron/32.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(null_local_electron.status(), StatusCode::OK);

    // 4. Arbitrary *.ts.net origin rejected
    let evil_ts = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "https://evil.ts.net")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_ts.status(), StatusCode::FORBIDDEN);

    // 5. DNS rebinding Host header rejected with 403
    let rebind = client
        .get(format!("{base}/api/pairing"))
        .header("Host", "rebind.attacker.example:8790")
        .send()
        .await
        .unwrap();
    assert_eq!(rebind.status(), StatusCode::FORBIDDEN);

    // 6. /api/pairing and /api/pairing.svg send Cache-Control: no-store + security headers
    let pairing = client
        .get(format!("{base}/api/pairing"))
        .send()
        .await
        .unwrap();
    assert_eq!(pairing.status(), StatusCode::OK);
    assert_eq!(
        pairing
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        pairing
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        pairing
            .headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        pairing
            .headers()
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("SAMEORIGIN")
    );

    let pairing_svg = client
        .get(format!("{base}/api/pairing.svg"))
        .send()
        .await
        .unwrap();
    assert_eq!(pairing_svg.status(), StatusCode::OK);
    assert_eq!(
        pairing_svg
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 7. .xml file served with sandbox CSP (without 'self'), nosniff, and attachment disposition
    let xml_resp = client
        .get(format!("{base}/api/file"))
        .query(&[(
            "path",
            work_dir.join("payload.xml").to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .unwrap();
    assert_eq!(xml_resp.status(), StatusCode::OK);
    let xml_csp = xml_resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        xml_csp.contains("sandbox allow-scripts"),
        "xml missing sandbox CSP: {xml_csp}"
    );
    assert!(
        !xml_csp.contains("'self'"),
        "sandbox CSP must not use 'self': {xml_csp}"
    );
    let xml_disp = xml_resp
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        xml_disp.starts_with("attachment;"),
        "xml must use attachment disposition: {xml_disp}"
    );

    // 8. Percent-encoded ?token= bootstrap works on public host & POST /api/auth/logout clears cookie
    let pct_boot = client
        .get(format!("{base}/?token=tok%2Bsecret%2F42"))
        .header("Host", "modesty.onyxisystems.com")
        .send()
        .await
        .unwrap();
    assert_eq!(pct_boot.status(), StatusCode::FOUND);

    let logout = client
        .post(format!("{base}/api/auth/logout"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Origin", "https://modesty.onyxisystems.com")
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    let logout_cookie = logout
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(logout_cookie.contains("modesty_session=;"));
    assert!(logout_cookie.contains("Max-Age=0"));

    // 9. POST /api/push/register accepts Android FCM tokens with platform="fcm"
    let fcm_tok = "fcm_token_example_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ:APA91bHun4MxP5egoKMwt2KZFBaFUH-1RYqx";
    let fcm_resp = client
        .post(format!("{base}/api/push/register"))
        .json(&json!({ "token": fcm_tok, "platform": "fcm" }))
        .send()
        .await
        .unwrap();
    assert_eq!(fcm_resp.status(), StatusCode::OK);
    let fcm_body: Value = fcm_resp.json().await.unwrap();
    assert_eq!(fcm_body["ok"], true);
    assert_eq!(fcm_body["platform"], "fcm");

    // 10. Auth failure rate limiting triggers 429 Too Many Requests after burst
    for _ in 0..AUTH_RATE_PER_KEY_MAX {
        let r = client
            .post(format!("{base}/api/auth/login"))
            .header("Host", "modesty.onyxisystems.com")
            .header("Origin", "https://modesty.onyxisystems.com")
            .header("X-Forwarded-For", "203.0.113.99")
            .json(&json!({ "token": "wrong-token" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let limited = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Origin", "https://modesty.onyxisystems.com")
        .header("X-Forwarded-For", "203.0.113.99")
        .json(&json!({ "token": "wrong-token" }))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

    // 11. Build Watch HTML response sets nosniff + sandbox CSP (even when offline)
    let bw_html = client
        .get(format!("{base}/api/build-watch/"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bw_html
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let bw_csp = bw_html
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        bw_csp.contains("sandbox allow-scripts allow-forms"),
        "Build Watch missing sandbox CSP: {bw_csp}"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extract_title_tag_handles_unicode_expanding_lowercase_and_trailing_dot_host() {
    // Turkish capital I with dot (`İ`, 2 bytes -> lowercase `i\u{0307}`, 3 bytes)
    // must NOT panic on byte-offset slicing!
    let html = "<html><head><TITLE>İstanbul Report</TITLE></head><body>İ</body></html>";
    assert_eq!(extract_title_tag(html).as_deref(), Some("İstanbul Report"));

    // Trailing DNS root dot must still normalize to the public host name
    assert_eq!(
        normalize_host("modesty.onyxisystems.com.:443"),
        "modesty.onyxisystems.com"
    );
    let mut h = HeaderMap::new();
    h.insert(
        header::HOST,
        HeaderValue::from_static("modesty.onyxisystems.com.:443"),
    );
    assert!(is_public_host(&h));
}

#[test]
fn openai_scope_and_persona_resolution_for_kindle_journal() {
    let tmp = std::env::temp_dir().join(format!("modesty-journal-gw-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Explicit headers resolve cleanly
    let mut h = HeaderMap::new();
    h.insert("x-modesty-scope", HeaderValue::from_static("personal"));
    h.insert("x-modesty-persona", HeaderValue::from_static("journal"));
    let (sc, ps) = resolve_openai_scope_and_persona(&h, "kindle-direct-abc", &rt).unwrap();
    assert_eq!(sc.as_deref(), Some("personal"));
    assert_eq!(ps.as_deref(), Some("journal"));

    // Defense-in-depth: kindle-journal-* session key auto-pins personal + journal
    let empty = HeaderMap::new();
    let (sc2, ps2) = resolve_openai_scope_and_persona(&empty, "kindle-journal-daily", &rt).unwrap();
    assert_eq!(sc2.as_deref(), Some("personal"));
    assert_eq!(ps2.as_deref(), Some("journal"));

    // Unknown scope or persona fails closed with 400
    let mut bad = HeaderMap::new();
    bad.insert(
        "x-modesty-scope",
        HeaderValue::from_static("nonexistent-scope"),
    );
    let err = resolve_openai_scope_and_persona(&bad, "s1", &rt).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);

    let mut bad_p = HeaderMap::new();
    bad_p.insert(
        "x-modesty-persona",
        HeaderValue::from_static("nonexistent-persona"),
    );
    let err_p = resolve_openai_scope_and_persona(&bad_p, "s1", &rt).unwrap_err();
    assert_eq!(err_p.0, StatusCode::BAD_REQUEST);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn openai_bridge_session_key_is_unique_per_headerless_request() {
    // F-02/N-01: explicit session identifiers are honored, in priority order.
    let mut h = HeaderMap::new();
    h.insert(
        "x-modesty-session-id",
        HeaderValue::from_static("kindle-journal-daily"),
    );
    assert_eq!(
        resolve_openai_session_key(&h, Some("user-b")),
        "kindle-journal-daily"
    );

    let mut h2 = HeaderMap::new();
    h2.insert(
        "x-hermes-session-key",
        HeaderValue::from_static("hermes-key-1"),
    );
    assert_eq!(resolve_openai_session_key(&h2, None), "hermes-key-1");

    // The OpenAI `user` field is the last explicit fallback.
    assert_eq!(
        resolve_openai_session_key(&HeaderMap::new(), Some("user-b")),
        "user-b"
    );

    // Whitespace-only header values are treated as absent.
    let mut h_ws = HeaderMap::new();
    h_ws.insert("x-modesty-session-id", HeaderValue::from_static("   "));
    assert!(resolve_openai_session_key(&h_ws, None).starts_with("oai-bridge-"));

    // Headerless requests get a fresh unique key every time: sharing a
    // single key made concurrent bridge requests cancel each
    // other's in-flight turns and return 200 with empty content.
    let a = resolve_openai_session_key(&HeaderMap::new(), None);
    let b = resolve_openai_session_key(&HeaderMap::new(), None);
    assert_ne!(a, b);
    assert!(a.starts_with("oai-bridge-"));
    assert!(b.starts_with("oai-bridge-"));
}

#[test]
fn openai_bridge_max_tokens_deserializes_from_caller_request() {
    // F-09: the caller's max_tokens cap must reach the bridge request struct
    // (it was silently dropped before -- no such field existed).
    let req: OpenAiChatReq = serde_json::from_value(json!({
        "model": "humility",
        "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 64
    }))
    .unwrap();
    assert_eq!(req.max_tokens, Some(64));

    // Absent cap stays None so the runtime configured cap applies as before.
    let req2: OpenAiChatReq = serde_json::from_value(json!({
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    assert_eq!(req2.max_tokens, None);
}

#[test]
fn discord_mention_filter_and_strip() {
    let bot_id = "1579348775099695184";
    let roles = vec!["1579350784007479389".to_string()];

    let plain = json!({"content": "normal team chat", "mentions": [], "mention_roles": []});
    assert!(!discord_message_tags_bot(&plain, bot_id, &roles));

    let user_ping = json!({
        "content": "<@1579348775099695184> systems test",
        "mentions": [{"id": bot_id}],
        "mention_roles": []
    });
    assert!(discord_message_tags_bot(&user_ping, bot_id, &roles));
    assert_eq!(
        strip_discord_bot_mentions(user_ping["content"].as_str().unwrap(), bot_id, &roles),
        "systems test"
    );

    let role_ping = json!({
        "content": "Hey <@&1579350784007479389>",
        "mentions": [],
        "mention_roles": ["1579350784007479389"]
    });
    assert!(discord_message_tags_bot(&role_ping, bot_id, &roles));
    assert_eq!(
        strip_discord_bot_mentions(role_ping["content"].as_str().unwrap(), bot_id, &roles),
        "Hey"
    );

    let reply_to_bot = json!({
        "content": "thanks",
        "mentions": [],
        "mention_roles": [],
        "referenced_message": {"author": {"id": bot_id}}
    });
    assert!(discord_message_tags_bot(&reply_to_bot, bot_id, &roles));
}

#[tokio::test]
async fn main_chat_is_made_once_and_listed_first() {
    let tmp = std::env::temp_dir().join(format!("modesty-main-chat-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let store = rt.sessions.clone();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let get_list = |url: String| {
        let client = client.clone();
        async move {
            let list: Vec<Value> = client.get(url).send().await.unwrap().json().await.unwrap();
            list
        }
    };

    // No Main chat yet: the list marks nothing.
    assert!(get_list(format!("{base}/api/sessions")).await.is_empty());

    let first: Value = client
        .post(format!("{base}/api/sessions/main"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let main_id = first["id"].as_str().unwrap().to_string();
    assert_eq!(first["created"], true);
    assert_eq!(first["title"], "Main");
    let again: Value = client
        .post(format!("{base}/api/sessions/main"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["id"].as_str(), Some(main_id.as_str()));
    assert_eq!(again["created"], false);

    // A newer side chat does not push Main from the top.
    let message = |text: &str| modesty_core::ChatMessage {
        role: "user".into(),
        content: text.into(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    store
        .append_message(&main_id, &message("quillfeather in the main chat"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let side: Value = client
        .post(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let side_id = side["id"].as_str().unwrap().to_string();
    store
        .append_message(&side_id, &message("quillfeather in a side chat"))
        .await
        .unwrap();

    let list = get_list(format!("{base}/api/sessions")).await;
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["id"].as_str(), Some(main_id.as_str()));
    assert_eq!(list[0]["main"], true);
    assert_eq!(list[0]["message_count"], 1);
    assert_eq!(list[1]["id"].as_str(), Some(side_id.as_str()));
    assert!(list[1].get("main").is_none());

    // A search keeps its own order and still marks Main.
    let found = get_list(format!("{base}/api/sessions?q=quillfeather")).await;
    assert_eq!(found.len(), 2);
    assert_eq!(found[0]["id"].as_str(), Some(side_id.as_str()));
    assert_eq!(found[1]["main"], true);

    // Deleted, it is gone from the list, and the next open makes a new one.
    let del = client
        .delete(format!("{base}/api/sessions/{main_id}"))
        .send()
        .await
        .unwrap();
    assert!(del.status().is_success());
    let after = get_list(format!("{base}/api/sessions")).await;
    assert_eq!(after.len(), 1);
    assert!(after[0].get("main").is_none());
    let fresh: Value = client
        .post(format!("{base}/api/sessions/main"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fresh["created"], true);
    assert_ne!(fresh["id"].as_str(), Some(main_id.as_str()));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn a_chat_can_be_put_away_brought_back_and_branched() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
    let store = rt.sessions.clone();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/sessions", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let get = |path: &str| {
        let request = client.get(format!("{base}{path}"));
        async move {
            let answer: Value = request.send().await.unwrap().json().await.unwrap();
            let list = answer.get("sessions").unwrap_or(&answer);
            list.as_array().unwrap().clone()
        }
    };
    let post = |path: String, body: Value| {
        let request = client.post(format!("{base}{path}")).json(&body);
        async move {
            let answer = request.send().await.unwrap();
            let status = answer.status().as_u16();
            let body: Value = answer.json().await.unwrap_or_default();
            (status, body)
        }
    };
    let names = |list: &[Value]| {
        list.iter()
            .map(|s| s["title"].as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    };

    let (main, _) = store.ensure_main_session().await.unwrap();
    let paint = store.create_session("Paint").await.unwrap();
    let said: modesty_core::ChatMessage =
        serde_json::from_value(json!({"role": "user", "content": "Which blue?"})).unwrap();
    store.append_message(&paint, &said).await.unwrap();
    assert!(get("/archived").await.is_empty());
    assert_eq!(get("").await[1]["archived"], false);

    let archive = format!("/{paint}/archive");
    let (status, body) = post(archive.clone(), json!({"archived": true})).await;
    assert_eq!((status, &body["archived"]), (200, &json!(true)));
    assert_eq!(names(&get("").await), ["Main"]);
    assert!(get("?q=blue").await.is_empty());
    let away = get("/archived").await;
    assert_eq!(names(&away), ["Paint"]);
    assert_eq!(away[0]["last_line"], "You: Which blue?");

    // A branch of it is an ordinary chat in the list, with the same words in it.
    let (status, body) = post(format!("/{paint}/branch"), json!({})).await;
    assert_eq!((status, &body["title"]), (200, &json!("Branch · Paint")));
    assert_eq!(names(&get("").await), ["Main", "Branch · Paint"]);
    let copy = store
        .get_messages(body["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!((copy.len(), copy[0].content.as_str()), (1, "Which blue?"));

    assert_eq!(post(archive, json!({"archived": false})).await.0, 200);
    assert!(get("/archived").await.is_empty());
    assert_eq!(get("").await.len(), 3);

    // Main stays where it is, and a body without an answer changes nothing.
    let main_archive = format!("/{main}/archive");
    assert_eq!(
        post(main_archive.clone(), json!({"archived": true}))
            .await
            .0,
        404
    );
    assert_eq!(post(main_archive, json!({})).await.0, 422);
    assert_eq!(post("/none/branch".into(), json!({})).await.0, 404);
    server.abort();
}

#[tokio::test]
async fn api_sessions_records_returns_and_persists_origin() {
    let tmp = std::env::temp_dir().join(format!("modesty-sess-origin-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Empty POST creates session with no origin (null in list, omitted in create response)
    let r_empty: Value = client
        .post(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_empty = r_empty["id"].as_str().unwrap().to_string();
    assert!(r_empty.get("origin").is_none());

    // 2. X-Modesty-Client header sets origin
    let r_hdr: Value = client
        .post(format!("{base}/api/sessions"))
        .header("X-Modesty-Client", "User-B")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_hdr = r_hdr["id"].as_str().unwrap().to_string();
    assert_eq!(r_hdr["origin"].as_str(), Some("User-B"));

    // 3. JSON body supports UTF-8 hostnames (e.g. macOS/iOS smart apostrophe)
    let r_body: Value = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({"origin": "Jeff\u{2019}s iPhone"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_body = r_body["id"].as_str().unwrap().to_string();
    assert_eq!(r_body["origin"].as_str(), Some("Jeff\u{2019}s iPhone"));

    // 4. Non-empty body origin takes precedence over X-Modesty-Client header
    let r_both: Value = client
        .post(format!("{base}/api/sessions"))
        .header("X-Modesty-Client", "header-host")
        .json(&json!({"origin": "body-host"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_both = r_both["id"].as_str().unwrap().to_string();
    assert_eq!(r_both["origin"].as_str(), Some("body-host"));

    // 5. Whitespace-only body origin falls back to X-Modesty-Client header
    let r_fallback: Value = client
        .post(format!("{base}/api/sessions"))
        .header("X-Modesty-Client", "fallback-host")
        .json(&json!({"origin": "   "}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_fallback = r_fallback["id"].as_str().unwrap().to_string();
    assert_eq!(r_fallback["origin"].as_str(), Some("fallback-host"));

    // 6. Malformed non-empty JSON no longer fails with 400: the body
    // is treated as an empty create request (the pre-origin handler
    // ignored bodies entirely), so origin falls back to the header.
    let r_bad: Value = client
        .post(format!("{base}/api/sessions"))
        .header("Content-Type", "application/json")
        .header("X-Modesty-Client", "lenient-host")
        .body("{not-json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_bad = r_bad["id"].as_str().unwrap().to_string();
    assert_eq!(r_bad["origin"].as_str(), Some("lenient-host"));

    // 7. GET /api/sessions returns each session's origin accurately
    let list: Vec<SessionSummary> = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let origin_of = |id: &str| list.iter().find(|s| s.id == id).unwrap().origin.clone();
    assert_eq!(origin_of(&id_empty), None);
    assert_eq!(origin_of(&id_hdr).as_deref(), Some("User-B"));
    assert_eq!(origin_of(&id_body).as_deref(), Some("Jeff\u{2019}s iPhone"));
    assert_eq!(origin_of(&id_both).as_deref(), Some("body-host"));
    assert_eq!(origin_of(&id_fallback).as_deref(), Some("fallback-host"));
    assert_eq!(origin_of(&id_bad).as_deref(), Some("lenient-host"));

    // 7b. The list also says what was said last. Nothing yet means null.
    {
        let store = modesty_core::SessionStore::open(&data_dir.join("sessions.db")).unwrap();
        store
            .append_message(
                &id_hdr,
                &serde_json::from_value(
                    json!({ "role": "assistant", "content": "**Ready.** Tell me what to change." }),
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }
    let raw: Vec<Value> = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let line_of = |id: &str| raw.iter().find(|s| s["id"] == id).unwrap()["last_line"].clone();
    assert_eq!(line_of(&id_hdr), "Ready. Tell me what to change.");
    assert_eq!(line_of(&id_empty), Value::Null);

    // 8. Survives runtime restart (re-read from sessions.db on disk)
    server.abort();
    let store = modesty_core::SessionStore::open(&data_dir.join("sessions.db")).unwrap();
    let reloaded = store.list_sessions().await.unwrap();
    let persisted_of = |id: &str| reloaded.iter().find(|s| s.id == id).unwrap().origin.clone();
    assert_eq!(persisted_of(&id_empty), None);
    assert_eq!(persisted_of(&id_hdr).as_deref(), Some("User-B"));
    assert_eq!(
        persisted_of(&id_body).as_deref(),
        Some("Jeff\u{2019}s iPhone")
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn updates_upload_check_and_download_roundtrip() {
    let tmp = std::env::temp_dir().join(format!("modesty_upd_gw_{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = modesty_core::ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // 1. Empty manifest check returns update_available = false
    let empty_check: serde_json::Value = client
        .get(format!(
            "{base}/api/updates/check?platform=android&current_version=0.6.5&current_code=14"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty_check["ok"], true);
    assert_eq!(empty_check["update_available"], false);

    // 2. Upload an APK artifact via PUT /api/updates/upload/...
    let payload = b"modesty-apk-test-bytes-v0.6.6";
    let up_resp = client
        .put(format!(
            "{base}/api/updates/upload/android/0.6.6/modesty-0.6.6.apk?channel=stable&version_code=15&notes=Self-updater"
        ))
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::OK);
    let up_json: serde_json::Value = up_resp.json().await.unwrap();
    let expected_sha = up_json["release"]["sha256"].as_str().unwrap().to_string();
    assert_eq!(expected_sha.len(), 64);

    // 3. Check returns update_available = true with download_path
    let check_json: serde_json::Value = client
        .get(format!(
            "{base}/api/updates/check?platform=android&current_version=0.6.5&current_code=14"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_json["update_available"], true);
    let dl_path = check_json["latest"]["download_path"].as_str().unwrap();
    assert_eq!(
        dl_path,
        "/api/updates/download/android/0.6.6/modesty-0.6.6.apk"
    );

    // 4. Download returns exact bytes and X-Modesty-Sha256 header
    let dl_resp = client.get(format!("{base}{dl_path}")).send().await.unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    assert_eq!(
        dl_resp
            .headers()
            .get("x-modesty-sha256")
            .and_then(|v| v.to_str().ok()),
        Some(expected_sha.as_str())
    );
    let downloaded = dl_resp.bytes().await.unwrap();
    assert_eq!(downloaded.as_ref(), payload);

    // 5. Unregistered filename returns 404
    let missing = client
        .get(format!(
            "{base}/api/updates/download/android/0.6.6/not-registered.apk"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // 6. URL-only publish for iOS TestFlight
    let ios_pub = client
        .post(format!("{base}/api/updates/publish"))
        .json(&serde_json::json!({
            "platform": "ios",
            "version": "0.6.6",
            "version_code": 201,
            "channel": "stable",
            "install_url": "https://testflight.apple.com/join/modesty",
            "release_notes": "iOS update banner"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ios_pub.status(), StatusCode::OK);

    let ios_check: serde_json::Value = client
        .get(format!(
            "{base}/api/updates/check?platform=ios&current_version=0.6.5&current_code=200"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ios_check["update_available"], true);
    assert_eq!(
        ios_check["latest"]["install_url"].as_str(),
        Some("https://testflight.apple.com/join/modesty")
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn updates_manifest_propagates_signature_fields_and_rejects_unsigned_upstream() {
    use modesty_core::{
        generate_and_write_signing_key_file, load_manifest, publish_release, sign_manifest_file,
        verify_manifest_signature_with_verifying_keys, ManifestVerifyMode, PublishReleaseInput,
        UpdateVerifyingKey, UpdatesManifest, MANIFEST_SIGNING_ALG,
    };

    let tmp = tempfile::tempdir().unwrap();
    let up_data = tmp.path().join("upstream_data");
    let up_updates = up_data.join("updates");
    let key_path = tmp.path().join("release.pem");

    let (kid, pk_b64) = generate_and_write_signing_key_file(&key_path, Some("gw-test-k1")).unwrap();
    publish_release(
        &up_updates,
        PublishReleaseInput {
            platform: "server-linux-x86_64".to_string(),
            channel: "stable".to_string(),
            version: "0.9.0".to_string(),
            version_code: None,
            source_file: None,
            raw_bytes: Some(("modesty".to_string(), b"signed-gw-bytes".to_vec())),
            install_url: None,
            release_notes: "Signed upstream".to_string(),
            published_by: Some("test".to_string()),
            mandatory: false,
        },
    )
    .unwrap();
    sign_manifest_file(
        &up_updates.join("manifest.json"),
        &key_path,
        Some("gw-test-k1"),
    )
    .unwrap();

    let up_cfg = ModestyConfig {
        data_dir: up_data.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let up_vault = modesty_secrets::SecretVault::open_or_create_auto(&up_data, None).unwrap();
    let up_rt = ModestyRuntime::init(up_cfg, up_vault).unwrap();
    let up_app = build_router(up_rt);
    let up_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_listener.local_addr().unwrap();
    let up_server = tokio::spawn(async move {
        axum::serve(up_listener, up_app).await.unwrap();
    });
    let up_base = format!("http://{up_addr}");

    let client = reqwest::Client::new();
    let resp: Value = client
        .get(format!("{up_base}/api/updates/manifest"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resp["ok"], true);
    assert_eq!(resp["signing_alg"], MANIFEST_SIGNING_ALG);
    assert_eq!(resp["key_id"], "gw-test-k1");
    assert!(resp["signature"].as_str().is_some_and(|s| !s.is_empty()));

    let parsed: UpdatesManifest = serde_json::from_value(resp).unwrap();
    let pins = [UpdateVerifyingKey {
        key_id: &kid,
        compressed_pk_b64url: &pk_b64,
        active: true,
    }];
    verify_manifest_signature_with_verifying_keys(&parsed, &pins, ManifestVerifyMode::Strict)
        .unwrap();

    // Upstream helper accepts valid test key, rejects unpinned/wrong key
    let fetched = crate::routes::updates::fetch_upstream_manifest_with_keys(&up_base, &pins).await;
    assert!(fetched.is_some());
    let empty_pins: [UpdateVerifyingKey<'_>; 0] = [];
    let rejected =
        crate::routes::updates::fetch_upstream_manifest_with_keys(&up_base, &empty_pins).await;
    assert!(rejected.is_none());

    // Downstream gateway configured with updates_feed_url pointing at unpinned upstream rejects it
    let down_data = tmp.path().join("downstream_data");
    let down_cfg = ModestyConfig {
        data_dir: down_data.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        updates_feed_url: Some(up_base.clone()),
        ..Default::default()
    };
    let down_vault = modesty_secrets::SecretVault::open_or_create_auto(&down_data, None).unwrap();
    let down_rt = ModestyRuntime::init(down_cfg, down_vault).unwrap();
    let down_app = build_router(down_rt);
    let down_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down_addr = down_listener.local_addr().unwrap();
    let down_server = tokio::spawn(async move {
        axum::serve(down_listener, down_app).await.unwrap();
    });

    let down_resp: Value = client
        .get(format!("http://{down_addr}/api/updates/manifest"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(down_resp["releases"].as_array().unwrap().len(), 0);

    // A gateway with its own feed never asks GitHub, and the user's switch counts at once.
    let release_url = format!("http://{down_addr}/api/updates/release?now=true");
    let settings_url = format!("http://{down_addr}/api/settings");
    for look in [false, true] {
        let saved = client
            .post(&settings_url)
            .json(&json!({ "look_for_updates": look }))
            .send()
            .await
            .unwrap();
        assert!(saved.status().is_success());
        let notice: Value = client
            .get(&release_url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(notice["enabled"], look);
        assert_eq!(notice["managed"], true);
        assert_eq!(notice["checked_at"], Value::Null);
    }

    // Tampered upstream manifest is rejected even with matching pin
    let mut tampered = load_manifest(&up_updates).unwrap();
    tampered.releases[0].bytes = Some(999_999);
    modesty_core::save_manifest(&up_updates, &tampered).unwrap();
    let tampered_rejected =
        crate::routes::updates::fetch_upstream_manifest_with_keys(&up_base, &pins).await;
    assert!(tampered_rejected.is_none());

    down_server.abort();
    up_server.abort();
}

#[tokio::test]
async fn senses_endpoint_and_settings_live_update() {
    let tmp = std::env::temp_dir().join(format!("modesty-gw-senses-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();

    let mut cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        base_url: "http://127.0.0.1:1/v1".to_string(),
        ..Default::default()
    };
    cfg.proprioception.hardware = false;
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
    let app = build_router(Arc::clone(&rt));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let resp: Value = client
        .get(format!("{base}/api/senses"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resp["chronoception"]["enabled"], true);
    assert_eq!(resp["proprioception"]["enabled"], true);
    assert!(resp["summary"]
        .as_str()
        .unwrap_or("")
        .contains("Host status report."));

    // Update chronoception & proprioception live via POST /api/settings
    let save_resp = client
        .post(format!("{base}/api/settings"))
        .json(&json!({
            "chronoception": {
                "enabled": true,
                "clock": false,
                "gap_report_seconds": 900,
                "max_chars": 350,
                "pin_in_prefix": true
            },
            "proprioception": {
                "enabled": true,
                "heartbeat": "off",
                "hardware": false,
                "firewall_enabled": true
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_resp.status(), StatusCode::OK);

    let after: Value = client
        .get(format!("{base}/api/senses"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["chronoception"]["clock"], false);
    assert_eq!(after["chronoception"]["gap_report_seconds"], 900);
    assert_eq!(after["proprioception"]["heartbeat"], "off");

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn sites_api_pin_update_list_delete_and_guard_funnel() {
    let tmp = std::env::temp_dir().join(format!("modesty-sites-api-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = modesty_core::ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::in_memory();
    let rt = modesty_core::ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let created = client
        .post(format!("{base}/api/sites"))
        .json(&serde_json::json!({
            "slug": "winhost-groceries",
            "name": "WINHOST Groceries",
            "kind": "external",
            "external_url": "https://winhost.tail0a1b2c.ts.net:8463",
            "pinned": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let body: serde_json::Value = created.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(
        body["site"]["url"].as_str(),
        Some("https://winhost.tail0a1b2c.ts.net:8463")
    );

    let list: serde_json::Value = client
        .get(format!("{base}/api/sites"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["ok"], true);
    assert!(list["sites"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "winhost-groceries"));

    let patched = client
        .patch(format!("{base}/api/sites/winhost-groceries"))
        .json(&serde_json::json!({
            "name": "Weekly Groceries",
            "description": "Kroger haul tracker"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patched.status(), StatusCode::OK);
    let pbody: serde_json::Value = patched.json().await.unwrap();
    assert_eq!(pbody["site"]["name"].as_str(), Some("Weekly Groceries"));

    let bad_funnel = client
        .post(format!("{base}/api/sites"))
        .json(&serde_json::json!({
            "slug": "unsafe-funnel",
            "html": "<h1>hi</h1>",
            "https_port": 8443,
            "exposure": "funnel",
            "confirm_funnel": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_funnel.status(), StatusCode::BAD_REQUEST);

    let del = client
        .delete(format!("{base}/api/sites/winhost-groceries"))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn api_goal_answers_for_the_named_chat() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let (first, second) = (rt.create_session().await, rt.create_session().await);
    let without_goal = rt.create_session().await;
    rt.slash_command_pre(&first, "/goal First").unwrap();
    rt.slash_command_pre(&second, "/goal Second").unwrap();
    let app = build_router(Arc::clone(&rt));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/goal", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let get = |query: String| {
        let request = client.get(format!("{url}{query}"));
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    let post = |body: Value| {
        let request = client.post(&url).json(&body);
        async move {
            let reply = request.send().await.unwrap();
            (reply.status(), reply.json::<Value>().await.unwrap())
        }
    };

    let reply = get(format!("?session_id={first}")).await;
    assert_eq!(reply["goal"]["text"], "First");
    assert!(get(format!("?session_id={without_goal}")).await["goal"].is_null());

    // Older apps name no chat: they see the latest goal, but cannot close one of several.
    let latest = get(String::new()).await;
    assert_eq!(latest["goal"]["text"], "Second");
    assert_eq!(latest["session_id"], second);
    let (status, _) = post(json!({ "action": "done" })).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, reply) = post(json!({ "action": "done", "session_id": second })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["goal"]["status"], "done");
    assert_eq!(rt.load_goal(&first).unwrap().status, "active");
    let (_, reply) = post(json!({ "action": "done" })).await;
    assert_eq!(reply["goal"]["text"], "First");
    server.abort();
}

#[tokio::test]
async fn api_proactivity_orders_loops_and_watch_roundtrip() {
    let tmp = std::env::temp_dir().join(format!("modesty-proact-gw-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Initialize and update General Orders via human API.
    let init_res: Value = client
        .post(format!("{base}/api/orders/init"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(init_res["ok"], json!(true));
    assert_eq!(init_res["created_md"], json!(true));

    // Reject invalid Tier-3 standing-orders.toml via PUT /api/orders.
    let bad_put = client
        .put(format!("{base}/api/orders"))
        .json(&json!({
            "standing_orders_toml": "[[orders]]\nid = \"bad\"\ntrigger = \"interval:30m\"\nmax_tier = 3\n"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_put.status(), reqwest::StatusCode::BAD_REQUEST);

    // 2. Create and resolve an open loop via /api/loops.
    let loop_res: Value = client
        .post(format!("{base}/api/loops"))
        .json(&json!({
            "scope": "code",
            "kind": "commitment",
            "title": "Verify release notes before tag",
            "priority": "high"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(loop_res["ok"], json!(true));
    let loop_id = loop_res["loop"]["id"].as_str().unwrap().to_string();

    // 3. Open loop is visible via /api/loops.
    let loops: Value = client
        .get(format!("{base}/api/loops"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(loops["loops"].as_array().unwrap().len(), 1);

    // Resolve open loop.
    let res_ok: Value = client
        .post(format!("{base}/api/loops/{loop_id}/resolve"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res_ok["loop"]["status"], json!("resolved"));

    // 4. Watchstander tick endpoint runs cleanly with skip_backend_probe.
    let tick_res: Value = client
        .post(format!("{base}/api/watch/tick"))
        .json(&json!({ "dry_run": true, "skip_backend_probe": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tick_res["ok"], json!(true));
    assert!(tick_res["report"]["outcome"].is_string());

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

/// N-03: the OAI bridge must validate the caller's `model` field, not ignore it.
#[test]
fn openai_bridge_model_field_validation() {
    let routable = vec!["humility".to_string(), "qwen4-35b-a3b".to_string()];
    // unknown model -> Err (400 at the endpoint)
    assert!(resolve_openai_model(Some("totally-bogus-model-xyz"), &routable).is_err());
    // valid model, case-insensitive -> canonical ID
    assert_eq!(
        resolve_openai_model(Some("HUMILITY"), &routable)
            .unwrap()
            .as_deref(),
        Some("humility")
    );
    // absent model -> None (runtime default applies)
    assert_eq!(resolve_openai_model(None, &routable).unwrap(), None);
    // empty/whitespace model -> None
    assert_eq!(resolve_openai_model(Some("   "), &routable).unwrap(), None);
}

/// MOD-518 (F-01): health status treats an unconfigured memory service as neutral —
/// a memory-less device goes green; a configured-but-down memory service
/// stays degraded.
#[test]
fn health_status_unconfigured_memory_is_neutral() {
    // basalt ok + memory healthy -> healthy
    assert_eq!(health_status(true, true, true, true), "healthy");
    // basalt ok + memory NOT configured -> healthy (THE FIX)
    assert_eq!(health_status(true, true, false, false), "healthy");
    // basalt ok + memory configured but down -> degraded (preserved)
    assert_eq!(health_status(true, true, false, true), "degraded");
    // basalt unreachable -> down regardless of memory (preserved)
    assert_eq!(health_status(false, false, false, false), "down");
    assert_eq!(health_status(false, false, true, true), "down");
}

/// POST /api/client-diagnostics: an authenticated payload lands on disk
/// byte-identical; an unauthenticated POST (public host, no token) is
/// rejected by the same token gate as every other /api route and writes
/// nothing; malformed JSON is 400 and oversized bodies are 413, both
/// writing nothing.
#[tokio::test]
async fn client_diagnostics_stores_authenticated_payload_verbatim() {
    use crate::routes::diagnostics::store_client_diagnostics;

    // Unit level: the store helper itself is byte-identical + validating.
    let unit_dir = std::env::temp_dir().join(format!("modesty-diag-unit-{}", uuid::Uuid::new_v4()));
    let unit_payload = b"{\"b\":1,  \"a\" : [ true, null ] }";
    let unit_name = store_client_diagnostics(&unit_dir, unit_payload).unwrap();
    assert_eq!(
        std::fs::read(unit_dir.join(&unit_name)).unwrap(),
        unit_payload
    );
    assert!(store_client_diagnostics(&unit_dir, b"{not json").is_err());
    let _ = std::fs::remove_dir_all(&unit_dir);

    // HTTP level: full router behind the public-host token gate.
    std::env::set_var("MODESTY_PUBLIC_HOST", "modesty.onyxisystems.com");
    let tmp = std::env::temp_dir().join(format!("modesty-diag-http-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("gateway_token"), "diag-secret-token\n").unwrap();
    let diag_dir = tmp.join("diagnostics");
    std::env::set_var("MODESTY_DIAGNOSTICS_DIR", &diag_dir);

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let url = format!("http://{addr}/api/client-diagnostics");
    // Deliberately non-canonical JSON: reserialization would change bytes.
    let payload = "{\"synthetic\":true,  \"kind\" : \"diag-test\" ,\"z\":[3,2,1]}";

    // (b) Unauthenticated POST on the public host -> 401, nothing written.
    let unauth = client
        .post(&url)
        .header("Host", "modesty.onyxisystems.com")
        .header("Content-Type", "application/json")
        .body(payload)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !diag_dir.exists() || std::fs::read_dir(&diag_dir).unwrap().next().is_none(),
        "unauthenticated POST must not write any file"
    );

    // (a) Authenticated POST -> 200 with filename; file is byte-identical.
    let ok = client
        .post(&url)
        .header("Host", "modesty.onyxisystems.com")
        .header("Authorization", "Bearer diag-secret-token")
        .header("Content-Type", "application/json")
        .body(payload)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let resp: Value = ok.json().await.unwrap();
    let filename = resp["filename"].as_str().expect("filename in response");
    assert!(filename.starts_with("client-diagnostics-"));
    let stored = std::fs::read(diag_dir.join(filename)).unwrap();
    assert_eq!(
        stored,
        payload.as_bytes(),
        "stored payload must be verbatim"
    );
    let files_before = std::fs::read_dir(&diag_dir).unwrap().count();
    assert_eq!(files_before, 1);

    // Malformed JSON with a valid token -> 400, nothing new written.
    let bad = client
        .post(&url)
        .header("Host", "modesty.onyxisystems.com")
        .header("Authorization", "Bearer diag-secret-token")
        .header("Content-Type", "application/json")
        .body("{definitely not json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(std::fs::read_dir(&diag_dir).unwrap().count(), files_before);

    // Oversized body with a valid token -> 413, nothing new written.
    let huge = " ".repeat(crate::routes::diagnostics::MAX_CLIENT_DIAGNOSTICS_BYTES + 1);
    let too_big = client
        .post(&url)
        .header("Host", "modesty.onyxisystems.com")
        .header("Authorization", "Bearer diag-secret-token")
        .header("Content-Type", "application/json")
        .body(huge)
        .send()
        .await
        .unwrap();
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(std::fs::read_dir(&diag_dir).unwrap().count(), files_before);

    server.abort();
    std::env::remove_var("MODESTY_DIAGNOSTICS_DIR");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn openai_bridge_stream_fields_deserialize() {
    let default_req: OpenAiChatReq = serde_json::from_value(json!({
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    assert!(!default_req.stream);
    assert!(default_req.stream_options.is_none());

    let stream_req: OpenAiChatReq = serde_json::from_value(json!({
        "messages": [{"role": "user", "content": "hi"}],
        "stream": true,
        "stream_options": {"include_usage": true}
    }))
    .unwrap();
    assert!(stream_req.stream);
    assert!(stream_req.stream_options.unwrap().include_usage);
}

fn sample_turn_trace(preview: &str) -> modesty_rsi::TurnTrace {
    modesty_rsi::TurnTrace {
        id: "trace-1".to_string(),
        ts: "2026-12-17T00:00:00Z".to_string(),
        session_id: "sess-1".to_string(),
        model: "qwen4-35b-a3b".to_string(),
        prompt_preview: "hello".to_string(),
        response_preview: preview.to_string(),
        prompt_tokens: 12,
        completion_tokens: 5,
        context_tokens: 17,
        peak_prompt_tokens: 12,
        cached_prompt_tokens: 4,
        reasoning_tokens: 2,
        decode_tok_s: 50.0,
        tir_hops: Vec::new(),
        kv_rollbacks: 0,
        kv_tokens_reclaimed: 0,
        kv_folds: 0,
        kv_tokens_saved: 0,
        outer_kv_tokens_saved: 0,
        client_tool_calls: 0,
        tir_bypass_candidates: None,
        verified_diff_applied: false,
        user_feedback: None,
        anomaly_tags: Vec::new(),
        outcome_status: "success".to_string(),
        tool_error_count: 0,
        tool_recovery_count: 0,
        verify_cmd_passed: None,
        user_corrected_next: false,
        turn_wall_ms: 100,
    }
}

#[tokio::test]
async fn openai_bridge_sse_stream_maps_deltas_usage_and_done() {
    use futures_util::StreamExt;

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(StreamEvent::ReasoningDelta {
        text: "thinking ".to_string(),
    })
    .unwrap();
    tx.send(StreamEvent::TodoUpdated { items: Vec::new() })
        .unwrap();
    tx.send(StreamEvent::ContentDelta {
        text: "Hello ".to_string(),
    })
    .unwrap();
    tx.send(StreamEvent::ContentDelta {
        text: "world".to_string(),
    })
    .unwrap();
    tx.send(StreamEvent::Done {
        trace: sample_turn_trace("Hello world"),
    })
    .unwrap();
    drop(tx);

    let payloads: Vec<String> = openai_chat_sse_stream(
        rx,
        OpenAiSseMeta {
            completion_id: "chatcmpl-test".to_string(),
            created: 1_700_000_000,
            model: "qwen4-35b-a3b".to_string(),
            session_id: "sess-1".to_string(),
            active_scope: Some("personal".to_string()),
            include_usage: true,
        },
    )
    .collect()
    .await;

    assert_eq!(payloads.len(), 7);
    assert_eq!(payloads[6], "[DONE]");

    let role: Value = serde_json::from_str(&payloads[0]).unwrap();
    assert_eq!(role["id"], "chatcmpl-test");
    assert_eq!(role["object"], "chat.completion.chunk");
    assert_eq!(role["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(role["modesty_session_id"], "sess-1");
    assert_eq!(role["modesty_scope"], "personal");

    let reason: Value = serde_json::from_str(&payloads[1]).unwrap();
    assert_eq!(
        reason["choices"][0]["delta"]["reasoning_content"],
        "thinking "
    );

    let c1: Value = serde_json::from_str(&payloads[2]).unwrap();
    assert_eq!(c1["choices"][0]["delta"]["content"], "Hello ");
    let c2: Value = serde_json::from_str(&payloads[3]).unwrap();
    assert_eq!(c2["choices"][0]["delta"]["content"], "world");

    let stop: Value = serde_json::from_str(&payloads[4]).unwrap();
    assert_eq!(stop["choices"][0]["finish_reason"], "stop");

    let usage: Value = serde_json::from_str(&payloads[5]).unwrap();
    assert_eq!(usage["choices"], json!([]));
    assert_eq!(usage["usage"]["prompt_tokens"], 12);
    assert_eq!(usage["usage"]["completion_tokens"], 5);
    assert_eq!(usage["usage"]["total_tokens"], 17);
    assert_eq!(usage["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
    assert_eq!(
        usage["usage"]["completion_tokens_details"]["reasoning_tokens"],
        2
    );
}

#[tokio::test]
async fn openai_bridge_sse_stream_handles_preview_fallback_and_errors() {
    use futures_util::StreamExt;

    // Preview fallback when Done arrives without any ContentDelta.
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(StreamEvent::Done {
        trace: sample_turn_trace("fallback answer"),
    })
    .unwrap();
    drop(tx);
    let payloads: Vec<String> = openai_chat_sse_stream(
        rx,
        OpenAiSseMeta {
            completion_id: "chatcmpl-fb".to_string(),
            created: 1_700_000_001,
            model: "qwen4-35b-a3b".to_string(),
            session_id: "sess-fb".to_string(),
            active_scope: None,
            include_usage: false,
        },
    )
    .collect()
    .await;
    assert_eq!(payloads.len(), 4);
    let fb: Value = serde_json::from_str(&payloads[1]).unwrap();
    assert_eq!(fb["choices"][0]["delta"]["content"], "fallback answer");
    let stop: Value = serde_json::from_str(&payloads[2]).unwrap();
    assert_eq!(stop["choices"][0]["finish_reason"], "stop");
    assert_eq!(payloads[3], "[DONE]");

    // Mid-turn error emits in-band error object + [DONE].
    let (tx_err, rx_err) = tokio::sync::mpsc::unbounded_channel();
    tx_err
        .send(StreamEvent::Error {
            message: "backend timeout".to_string(),
        })
        .unwrap();
    drop(tx_err);
    let err_payloads: Vec<String> = openai_chat_sse_stream(
        rx_err,
        OpenAiSseMeta {
            completion_id: "chatcmpl-err".to_string(),
            created: 1_700_000_002,
            model: "qwen4-35b-a3b".to_string(),
            session_id: "sess-err".to_string(),
            active_scope: None,
            include_usage: false,
        },
    )
    .collect()
    .await;
    assert_eq!(err_payloads.len(), 3);
    let err_obj: Value = serde_json::from_str(&err_payloads[1]).unwrap();
    assert_eq!(err_obj["error"]["message"], "backend timeout");
    assert_eq!(err_payloads[2], "[DONE]");
}

#[tokio::test]
async fn openai_bridge_tool_choice_none_runs_stateless_without_tools_or_session() {
    use axum::routing::{get, post};
    use std::sync::Mutex as StdMutex;

    let captured_body: Arc<StdMutex<Option<Value>>> = Arc::new(StdMutex::new(None));
    let captured_ref = captured_body.clone();

    let mock_app = axum::Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{ "id": "mock-glimmer", "object": "model", "owned_by": "test" }]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let captured = captured_ref.clone();
                async move {
                    *captured.lock().unwrap() = Some(body);
                    let reply = r#"{"message":"Ready.","actions":[{"type":"write_cells","start_cell":"A1","values":[["Total","=SUM(B2:B4)"]]}]}"#;
                    let chunk1 = json!({
                        "id": "cmpl-excel-1",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-glimmer",
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": reply },
                            "finish_reason": Value::Null
                        }]
                    });
                    let chunk2 = json!({
                        "id": "cmpl-excel-1",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-glimmer",
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 20, "completion_tokens": 15, "total_tokens": 35 }
                    });
                    let sse = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        sse,
                    )
                }
            }),
        );

    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    let tmp = std::env::temp_dir().join(format!("modesty-oai-excel-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        base_url: format!("http://{mock_addr}/v1"),
        model: "mock-glimmer".to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let rt_check = rt.clone();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&json!({
            "model": "mock-glimmer",
            "tool_choice": "none",
            "temperature": 0.1,
            "max_tokens": 2048,
            "messages": [
                { "role": "system", "content": "Return workbook JSON only." },
                { "role": "user", "content": "Add a total row." }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["modesty_stateless"], true);
    let content = body["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(content.contains("\"write_cells\""));

    // Verify upstream received caller system prompt verbatim and zero tools.
    let sent = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("upstream called");
    assert!(sent.get("tools").is_none() || sent["tools"].is_null());
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["messages"][0]["content"], "Return workbook JSON only.");

    // Verify zero sessions were created in sessions.db.
    let sessions = rt_check.sessions.list_sessions().await.unwrap();
    assert!(
        sessions.is_empty(),
        "stateless tool_choice=none must not create sessions"
    );

    server.abort();
    mock_server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn openai_bridge_http_stream_true_emits_sse_and_preserves_non_streaming() {
    use axum::routing::{get, post};

    // Mock upstream OpenAI backend on 127.0.0.1:0.
    let mock_app = axum::Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{ "id": "mock-qwen", "object": "model", "owned_by": "test" }]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async {
                let body = concat!(
                    "data: {\"id\":\"cmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"mock-qwen\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"id\":\"cmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"mock-qwen\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo!\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"id\":\"cmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"mock-qwen\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
                    "data: [DONE]\n\n"
                );
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    body,
                )
            }),
        );

    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    let tmp = std::env::temp_dir().join(format!("modesty-oai-sse-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        base_url: format!("http://{mock_addr}/v1"),
        model: "mock-qwen".to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let url = format!("http://{addr}/v1/chat/completions");

    // 1. Pre-turn validation still fails with 400 (not text/event-stream) when stream: true.
    let bad = client
        .post(&url)
        .json(&json!({
            "model": "no-such-model",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let bad_ct = bad
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(!bad_ct.starts_with("text/event-stream"));

    // 2. stream: true returns text/event-stream with chat.completion.chunk frames and [DONE].
    let sse_resp = client
        .post(&url)
        .json(&json!({
            "model": "mock-qwen",
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [{"role": "user", "content": "say hello"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_ct = sse_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        sse_ct.starts_with("text/event-stream"),
        "expected text/event-stream, got {sse_ct}"
    );
    assert_eq!(
        sse_resp
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    assert!(sse_resp.headers().get("x-modesty-session-id").is_some());

    let sse_body = sse_resp.text().await.unwrap();
    let data_lines: Vec<&str> = sse_body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .collect();
    assert!(
        data_lines.len() >= 4,
        "expected at least 4 SSE data lines, got {data_lines:?}"
    );
    assert_eq!(data_lines.last().copied(), Some("[DONE]"));

    let mut combined = String::new();
    let mut saw_stop = false;
    let mut saw_usage = false;
    for raw in &data_lines[..data_lines.len() - 1] {
        let chunk: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(chunk["object"], "chat.completion.chunk");
        assert_eq!(chunk["model"], "mock-qwen");
        if let Some(arr) = chunk["choices"].as_array() {
            if let Some(first) = arr.first() {
                if let Some(txt) = first["delta"]["content"].as_str() {
                    combined.push_str(txt);
                }
                if first["finish_reason"] == "stop" {
                    saw_stop = true;
                }
            }
        }
        if chunk.get("usage").is_some() {
            saw_usage = true;
        }
    }
    assert_eq!(combined, "Hello!");
    assert!(saw_stop, "expected finish_reason=stop chunk");
    assert!(saw_usage, "expected trailing usage chunk");

    // 3. stream: false still returns application/json chat.completion.
    let json_resp = client
        .post(&url)
        .json(&json!({
            "model": "mock-qwen",
            "stream": false,
            "messages": [{"role": "user", "content": "say hello"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(json_resp.status(), StatusCode::OK);
    let json_ct = json_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(json_ct.starts_with("application/json"));
    let body: Value = json_resp.json().await.unwrap();
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["choices"][0]["message"]["content"], "Hello!");

    server.abort();
    mock_server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn bounded_bridge_drains_after_client_disconnect() {
    let (turn_tx, turn_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let (sse_tx, sse_rx) = tokio::sync::mpsc::channel::<StreamEvent>(4);
    let bridge = spawn_bounded_event_bridge(turn_rx, sse_tx);
    // The HTTP client goes away immediately.
    drop(sse_rx);
    // The turn keeps producing; the bridge must keep draining, not exit.
    for _ in 0..8 {
        turn_tx
            .send(StreamEvent::ContentDelta {
                text: "x".to_string(),
            })
            .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        !bridge.is_finished(),
        "bridge must keep draining after the client disconnects"
    );
    // The turn ends: its channel closes and the bridge finishes.
    drop(turn_tx);
    tokio::time::timeout(std::time::Duration::from_secs(2), bridge)
        .await
        .expect("bridge finishes once the turn ends")
        .unwrap();
}

fn burst() -> (tokio::sync::mpsc::UnboundedReceiver<StreamEvent>, String) {
    let (turn_tx, turn_rx) = tokio::sync::mpsc::unbounded_channel();
    let words: Vec<String> = (0..1000).map(|n| format!("{n} ")).collect();
    for text in words.clone() {
        turn_tx.send(StreamEvent::ContentDelta { text }).unwrap();
    }
    (turn_rx, words.concat())
}

/// A turn can hand over far more events at once than the channel holds. A client that reads
/// gets all of them.
#[tokio::test]
async fn bounded_bridge_delivers_a_burst_larger_than_the_channel() {
    let (turn_rx, sent) = burst();
    let (sse_tx, mut sse_rx) = tokio::sync::mpsc::channel(4);
    let _bridge = spawn_bounded_event_bridge(turn_rx, sse_tx);
    let mut got = String::new();
    while let Some(event) = sse_rx.recv().await {
        if let StreamEvent::ContentDelta { text } = event {
            got.push_str(&text);
        }
    }
    assert_eq!(got, sent);
}

/// A client that stops reading without going away does not hold up the turn's events for ever.
#[tokio::test(start_paused = true)]
async fn bounded_bridge_gives_up_on_a_client_that_stops_reading() {
    let (turn_rx, _) = burst();
    let (sse_tx, mut sse_rx) = tokio::sync::mpsc::channel(4);
    let bridge = spawn_bounded_event_bridge(turn_rx, sse_tx);
    tokio::time::timeout(std::time::Duration::from_secs(120), bridge)
        .await
        .expect("bridge drains once the client has stalled too long")
        .unwrap();
    let mut got = 0;
    while sse_rx.recv().await.is_some() {
        got += 1;
    }
    assert_eq!(got, 4);
}

#[tokio::test]
async fn bounded_sse_stream_emits_keepalive_when_idle() {
    let (_tx, rx) = tokio::sync::mpsc::channel::<StreamEvent>(4);
    use futures_util::StreamExt;
    let mut stream = Box::pin(
        crate::attachments::sse_payload_stream_bounded_with_keepalive(
            rx,
            "sess-keepalive".to_string(),
            std::time::Duration::from_millis(10),
            std::time::Duration::from_millis(50),
        ),
    );
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("stream yields a payload")
        .expect("payload present");
    assert!(
        first.starts_with(": keepalive"),
        "unexpected first payload: {first:?}"
    );
}

#[test]
fn chat_request_deserializes_output_mode_variants() {
    use modesty_core::OutputMode;

    let missing: ChatRequest = serde_json::from_value(json!({
        "message": "hello"
    }))
    .unwrap();
    assert_eq!(missing.output_mode, None);

    let null_val: ChatRequest = serde_json::from_value(json!({
        "message": "hello",
        "output_mode": null
    }))
    .unwrap();
    assert_eq!(null_val.output_mode, None);

    for (raw, expected) in [
        ("plain", Some(OutputMode::PlainSte100)),
        ("standard", Some(OutputMode::Standard)),
        ("technical", Some(OutputMode::Technical)),
    ] {
        let parsed: ChatRequest = serde_json::from_value(json!({
            "message": "hello",
            "output_mode": raw
        }))
        .unwrap();
        assert_eq!(parsed.output_mode.as_deref(), Some(raw));
        assert_eq!(
            parsed
                .output_mode
                .as_deref()
                .and_then(OutputMode::parse_str),
            expected
        );
    }
}

#[tokio::test]
async fn api_chat_propagates_output_mode_per_turn_without_mutating_runtime() {
    use axum::routing::{get, post};
    use modesty_core::PLAIN_STE100_OVERLAY_HEADER;
    use tokio::sync::Mutex as TokioMutex;

    let captured_bodies: Arc<TokioMutex<Vec<Value>>> = Arc::new(TokioMutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured_bodies);

    let mock_app = axum::Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{ "id": "mock-qwen", "object": "model", "owned_by": "test" }]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(req_body): Json<Value>| {
                let captured = Arc::clone(&captured_clone);
                async move {
                    captured.lock().await.push(req_body);
                    let body = concat!(
                        "data: {\"id\":\"cmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"mock-qwen\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Done.\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"cmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"mock-qwen\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        body,
                    )
                }
            }),
        );

    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    let tmp = std::env::temp_dir().join(format!("modesty-chat-om-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        base_url: format!("http://{mock_addr}/v1"),
        model: "mock-qwen".to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let initial_sys_prompt = rt.live_system_prompt.read().await.clone();
    let sid = rt.create_session().await;

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let url = format!("http://{addr}/api/chat");

    // Turn 1: output_mode = "plain"
    let r1 = client
        .post(&url)
        .json(&json!({
            "session_id": sid,
            "message": "Turn one plain",
            "output_mode": "plain"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let b1 = r1.text().await.unwrap();
    assert!(b1.contains("\"done\""), "expected done SSE frame: {b1}");

    // Turn 2: output_mode = "standard" on the same session
    let r2 = client
        .post(&url)
        .json(&json!({
            "session_id": sid,
            "message": "Turn two standard",
            "output_mode": "standard"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let b2 = r2.text().await.unwrap();
    assert!(b2.contains("\"done\""), "expected done SSE frame: {b2}");

    let reqs = captured_bodies.lock().await;
    let turn_reqs: Vec<&Value> = reqs
        .iter()
        .filter(|body| {
            body.get("tools")
                .and_then(|v| v.as_array())
                .is_some_and(|t| !t.is_empty())
        })
        .collect();
    assert_eq!(
        turn_reqs.len(),
        2,
        "expected exactly 2 chat turn requests, got {turn_reqs:?}"
    );

    let msgs1 = turn_reqs[0]["messages"].as_array().unwrap();
    assert!(
        !msgs1[0]["content"]
            .as_str()
            .unwrap_or("")
            .contains(PLAIN_STE100_OVERLAY_HEADER),
        "message 0 must stay untouched"
    );
    let last_user1 = msgs1.iter().rev().find(|m| m["role"] == "user").unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(last_user1.contains("Turn one plain"));
    assert!(last_user1.contains(PLAIN_STE100_OVERLAY_HEADER));

    let msgs2 = turn_reqs[1]["messages"].as_array().unwrap();
    assert!(
        msgs2.iter().all(|m| !m["content"]
            .as_str()
            .unwrap_or("")
            .contains(PLAIN_STE100_OVERLAY_HEADER)),
        "standard follow-up turn must not carry STE-100 overlay"
    );

    assert_eq!(*rt.live_system_prompt.read().await, initial_sys_prompt);

    server.abort();
    mock_server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn lan_and_tailscale_hosts_require_token_auth_and_ignore_spoofed_forwarded_ip() {
    use crate::auth::auth_client_key;
    use crate::client_conn::ClientConn;

    // 1. Spoofed X-Forwarded-For / CF-Connecting-IP from an untrusted peer IP is ignored.
    let mut spoof = HeaderMap::new();
    spoof.insert("cf-connecting-ip", HeaderValue::from_static("1.2.3.4"));
    spoof.insert("x-forwarded-for", HeaderValue::from_static("5.6.7.8"));
    let conn = ClientConn::from_account("198.51.100.99:44321", None);
    assert_eq!(auth_client_key(&spoof, Some(&conn)), "198.51.100.99");

    // 2. HTTP-level: with gateway_auth = On, LAN/Tailscale requests without token get 401; with valid token get 200.
    let tmp = std::env::temp_dir().join(format!("modesty-lan-auth-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("gateway_token"), "lan-secret-token\n").unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        gateway_auth: modesty_core::GatewayAuth::On,
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<ClientConn>(),
        )
        .await;
    });
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/api/sessions");

    let unauth_lan = client
        .get(&url)
        .header("Host", "192.168.1.50:8790")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_lan.status(), StatusCode::UNAUTHORIZED);

    let unauth_ts = client
        .get(&url)
        .header("Host", "100.64.0.24:8790")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_ts.status(), StatusCode::UNAUTHORIZED);

    let auth_ts = client
        .get(&url)
        .header("Host", "100.64.0.24:8790")
        .header("Authorization", "Bearer lan-secret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(auth_ts.status(), StatusCode::OK);

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn client_diagnostics_scrubs_secrets_sets_owner_mode_and_prunes_old_files() {
    use crate::routes::diagnostics::store_client_diagnostics_with_redactor;
    let dir = std::env::temp_dir().join(format!("modesty-diag-sec-{}", uuid::Uuid::new_v4()));
    let redactor = modesty_secrets::SecretRedactor::new(vec!["vault-secret-value-999".into()]);

    let leaky = br#"{"err":"failed with sk-live1234567890abcdef and vault-secret-value-999"}"#;
    let (fname, _) =
        store_client_diagnostics_with_redactor(&dir, leaky, &redactor, 2, 1024 * 1024).unwrap();
    let saved_path = dir.join(&fname);
    let content = std::fs::read_to_string(&saved_path).unwrap();
    assert!(!content.contains("sk-live1234567890abcdef"), "{content}");
    assert!(!content.contains("vault-secret-value-999"), "{content}");
    assert!(content.contains("[REDACTED]"), "{content}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&saved_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "diagnostic file must be 0600");
    }

    // Storing 3 more files with max_files = 2 prunes down to at most 2 files.
    for i in 0..3 {
        let body = format!("{{\"seq\":{i}}}");
        let _ = store_client_diagnostics_with_redactor(
            &dir,
            body.as_bytes(),
            &redactor,
            2,
            1024 * 1024,
        )
        .unwrap();
    }
    let count = std::fs::read_dir(&dir).unwrap().count();
    assert!(count <= 2, "expected <= 2 files after pruning, got {count}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_default_voice_is_one_the_gateway_lists() {
    use crate::web::{is_kokoro_voice, kokoro_voice_catalog, DEFAULT_VOICE};
    assert!(is_kokoro_voice(DEFAULT_VOICE));
    assert!(kokoro_voice_catalog()
        .iter()
        .any(|v| v["id"] == DEFAULT_VOICE));
}

#[tokio::test]
async fn asset_routes_list_serve_pin_and_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let sid = rt.create_session().await;
    let say = |role: &str, content: &str| ChatMessage {
        role: role.into(),
        content: content.into(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    rt.sessions
        .append_message(&sid, &say("user", "Build a budget page"))
        .await
        .unwrap();
    rt.sessions
        .append_message(
            &sid,
            &say(
                "assistant",
                "```html\n<html><head><title>Trip budget</title></head><body><script>1</script></body></html>\n```",
            ),
        )
        .await
        .unwrap();

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );
    let base = format!("http://{addr}");

    let list: Value = client
        .get(format!("{base}/api/assets?group=page"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["total"], 1);
    let asset = &list["assets"][0];
    assert_eq!(asset["title"], "Trip budget");
    assert_eq!(asset["group"], "page");
    assert_eq!(asset["current"]["note"], "Build a budget page");
    let id = asset["id"].as_str().unwrap().to_string();

    // The page is served sandboxed, so its scripts can never act as the gateway.
    let content = client
        .get(format!("{base}/api/assets/{id}/content?version=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(content.status(), 200);
    let csp = content.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.starts_with("sandbox allow-scripts;"), "{csp}");
    assert!(content.headers().get("x-frame-options").is_none());
    assert!(content
        .text()
        .await
        .unwrap()
        .contains("<title>Trip budget</title>"));

    let looked_up: Value = client
        .post(format!("{base}/api/assets/lookup"))
        .json(&json!({
            "kind": "html",
            "content": "<html><head><title>Trip budget</title></head><body><script>1</script></body></html>"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(looked_up["found"], true);
    assert_eq!(looked_up["asset"]["id"], id.as_str());
    assert_eq!(looked_up["version"], 1);

    let craft: Value = client
        .get(format!("{base}/api/assets/{id}/craft"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(craft["craft"]["version"], 1);
    assert_eq!(craft["craft"]["request"], "Build a budget page");
    assert_eq!(craft["craft"]["steps"], json!([]));
    // The newest version cannot be restored over itself.
    let no_restore = client
        .post(format!("{base}/api/assets/{id}/restore"))
        .json(&json!({ "version": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_restore.status(), 404);

    let patched: Value = client
        .patch(format!("{base}/api/assets/{id}"))
        .json(&json!({ "pinned": true, "title": "Lisbon budget" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["asset"]["pinned"], true);
    assert_eq!(patched["asset"]["title"], "Lisbon budget");

    let one: Value = client
        .get(format!("{base}/api/assets/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(one["versions"].as_array().unwrap().len(), 1);

    let gone = client
        .delete(format!("{base}/api/assets/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 200);
    let missing = client
        .get(format!("{base}/api/assets/{id}/content"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    server.abort();
}

#[test]
fn a_finished_turn_notification_names_the_piece_without_its_content() {
    let plain = crate::push::turn_done_payload("s1", None);
    assert_eq!(plain["aps"]["alert"]["body"], "Your turn finished.");
    assert!(plain.get("asset").is_none());
    assert!(plain["aps"].get("mutable-content").is_none());

    let note = |count: usize| crate::push::PieceNote {
        asset_id: "ast_0123456789abcdef".into(),
        title: "Lisbon trip budget".into(),
        kind: "html".into(),
        group: "page".into(),
        count,
    };
    let one = crate::push::turn_done_payload("s1", Some(&note(1)));
    assert_eq!(one["aps"]["alert"]["title"], "Modesty finished a piece");
    assert_eq!(one["aps"]["alert"]["body"], "Lisbon trip budget is ready.");
    assert_eq!(one["aps"]["mutable-content"], 1);
    assert_eq!(one["kind"], "piece_ready");
    assert_eq!(one["session_id"], "s1");
    assert_eq!(one["asset"]["id"], "ast_0123456789abcdef");
    assert_eq!(one["asset"]["group"], "page");
    assert_eq!(
        crate::push::turn_done_payload("s1", Some(&note(2)))["aps"]["alert"]["body"],
        "Lisbon trip budget and 1 more piece are ready."
    );
    assert_eq!(
        crate::push::turn_done_payload("s1", Some(&note(4)))["aps"]["alert"]["body"],
        "Lisbon trip budget and 3 more pieces are ready."
    );
    // Small enough for APNs (4 KiB) even with the longest title kept.
    let mut long = note(1);
    long.title = "é".repeat(500);
    let big = crate::push::turn_done_payload("s1", Some(&long));
    assert!(big.to_string().len() < 1024);
    assert_eq!(big["asset"]["title"].as_str().unwrap().chars().count(), 80);
}

/// A server that answers every request with a loaded engine's status after `delay`. It accepts
/// connections at once, so with a long delay it looks like a hung service.
async fn spawn_delayed_service(delay: Duration) -> String {
    let answer = move || async move {
        tokio::time::sleep(delay).await;
        Json(json!({"loaded": true, "model": "slow-model", "cache_max_tokens": 4096}))
    };
    let app = Router::new().fallback(answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

async fn spawn_gateway_for_engine(
    engine: &str,
    model: &str,
    memory: &str,
) -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.path().to_string_lossy().to_string(),
        base_url: format!("{engine}/v1"),
        model: model.to_string(),
        hindsight_url: memory.to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
    std::fs::write(tmp.path().join("gateway_token"), "status-test-token\n").unwrap();
    let app = build_router(ModestyRuntime::init(cfg, vault).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });
    (tmp, format!("http://{addr}"))
}

async fn get_status_json(url: String) -> Value {
    crate::build_http_client(None, None, true)
        .get(url)
        .bearer_auth("status-test-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn status_routes_answer_although_engine_and_memory_hang() {
    // Router keys from the environment would add Nous/OpenRouter/Gemini defaults
    // to /api/models; this test asserts the configured model only, or none.
    for k in [
        "NOUS_API_KEY",
        "NOUS_PROXY_URL",
        "MODESTY_NOUS_PROXY_URL",
        "OPENROUTER_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
    ] {
        std::env::remove_var(k);
    }
    let hung = spawn_delayed_service(Duration::from_secs(3600)).await;
    for (model, listed) in [("", 0), ("my-model", 1)] {
        let (_tmp, base) = spawn_gateway_for_engine(&hung, model, &hung).await;
        // Deploy scripts give /api/health 4 seconds and roll back when it does not answer.
        let answers = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(
                get_status_json(format!("{base}/api/status")),
                get_status_json(format!("{base}/api/health")),
                get_status_json(format!("{base}/api/models")),
            )
        });
        let (status, health, models) = answers.await.expect("a hung engine held up the gateway");
        assert_eq!(status["basalt"]["reachable"], false);
        assert_eq!(health["ok"], false);
        assert_eq!(health["status"], "down");
        assert_eq!(health["hindsight"]["healthy"], false);
        assert!(health["build_git_sha"].is_string());
        assert_eq!(status["active_model"], model);
        assert_eq!(models["models"].as_array().map(Vec::len), Some(listed));
    }
}

#[tokio::test]
async fn live_status_waits_for_a_slow_engine() {
    let slow = spawn_delayed_service(Duration::from_millis(2600)).await;
    let (_tmp, base) = spawn_gateway_for_engine(&slow, "", "").await;
    let (quick, live) = tokio::join!(
        get_status_json(format!("{base}/api/status")),
        get_status_json(format!("{base}/api/status?live=1")),
    );
    // Nothing was known, so the plain route did not wait for the answer.
    assert_eq!(quick["basalt"]["reachable"], false);
    assert_eq!(live["basalt"]["reachable"], true);
    assert_eq!(live["basalt"]["model"], "slow-model");
    let next = get_status_json(format!("{base}/api/status")).await;
    assert_eq!(next["basalt"]["reachable"], true);
}

/// A model that holds its first answer until `go_on`. Every answer is "Reply n.".
pub(crate) struct HeldModel {
    pub(crate) url: String,
    pub(crate) first_step: Arc<tokio::sync::Notify>,
    pub(crate) go_on: Arc<tokio::sync::Notify>,
    asked: Arc<std::sync::Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
}

impl HeldModel {
    pub(crate) async fn start() -> Self {
        let asked: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
        let first_step = Arc::new(tokio::sync::Notify::new());
        let go_on = Arc::new(tokio::sync::Notify::new());
        let shared = (asked.clone(), first_step.clone(), go_on.clone());
        let model = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |Json(body): Json<Value>| {
                let (asked, first_step, go_on) = shared.clone();
                async move {
                    let step = {
                        let mut asked = asked.lock().unwrap();
                        asked.push(body);
                        asked.len()
                    };
                    if step == 1 {
                        first_step.notify_one();
                        go_on.notified().await;
                    }
                    let text = format!("Reply {step}.");
                    let chunk = json!({
                        "id": "c", "object": "chat.completion.chunk", "created": 1, "model": "mock",
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": text },
                            "finish_reason": "stop"
                        }]
                    });
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, model).await;
        });
        Self {
            url,
            first_step,
            go_on,
            asked,
            server,
        }
    }

    pub(crate) fn prompts(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|r| r["messages"].to_string()).collect()
    }

    pub(crate) fn models(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        let name = |r: &Value| r["model"].as_str().unwrap_or_default().to_string();
        asked.iter().map(name).collect()
    }
}

impl Drop for HeldModel {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// Writing in a chat while it works must not stop the work (`POST /api/sessions/{id}/add`).
#[tokio::test]
async fn a_message_sent_while_a_turn_runs_joins_it() {
    assert!(ModestyRuntime::is_slash_command(" /Goal ship it"));
    assert!(!ModestyRuntime::is_slash_command("/boot is full"));

    let model = HeldModel::start().await;

    let dir = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        base_url: format!("{}/v1", model.url),
        model: "mock".to_string(),
        data_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::in_memory();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let sid = rt.create_session().await;
    let store = rt.sessions.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(rt)).await;
    });
    let client = reqwest::Client::new();
    let add = |text: &str| {
        client
            .post(format!("{base}/api/sessions/{sid}/add"))
            .json(&json!({ "message": text }))
            .send()
    };

    let idle = add("too early").await.unwrap();
    assert_eq!(idle.status(), StatusCode::CONFLICT);

    let turn = {
        let request = client
            .post(format!("{base}/api/chat"))
            .json(&json!({ "session_id": sid, "message": "sort the files" }));
        tokio::spawn(async move { request.send().await.unwrap().text().await.unwrap() })
    };
    model.first_step.notified().await;
    assert_eq!(add("  ").await.unwrap().status(), StatusCode::BAD_REQUEST);
    let command = add("/goal ship it").await.unwrap();
    assert_eq!(command.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let joined: Value = add("which day is it?").await.unwrap().json().await.unwrap();
    assert_eq!(joined["joined"], "turn");
    model.go_on.notify_one();

    let stream = turn.await.unwrap();
    let at = |text: &str| {
        stream
            .find(text)
            .unwrap_or_else(|| panic!("no {text}: {stream}"))
    };
    assert!(at("Reply 1.") < at("\"user_message\""));
    assert!(at("\"user_message\"") < at("Reply 2."));
    assert!(at("Reply 2.") < at("\"event\":\"done\""));
    let prompts = model.prompts();
    assert!(!prompts[0].contains("which day is it?"));
    assert!(prompts[1].contains("which day is it?"));

    let stored: Vec<(String, String)> = store
        .get_messages(&sid)
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.role, m.content))
        .collect();
    let said = |role: &str, text: &str| (role.to_string(), text.to_string());
    assert_eq!(
        stored,
        [
            said("user", "sort the files"),
            said("assistant", "Reply 1."),
            said("user", "which day is it?"),
            said("assistant", "Reply 2."),
        ]
    );
    assert_eq!(
        add("too late").await.unwrap().status(),
        StatusCode::CONFLICT
    );
    server.abort();
}
