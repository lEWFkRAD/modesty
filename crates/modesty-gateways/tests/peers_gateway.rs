//! End-to-end Slice 2 integration tests: two real `modesty-gateways` HTTP servers
//! communicating through a real `modesty-relay` HTTP/SSE server over ephemeral loopback ports.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use modesty_core::{BoxFuture, LlmTransport, ModestyConfig, ModestyRuntime, TurnCompletion};
use modesty_gateways::peers_worker::PeerWorkerRegistry;
use modesty_relay::{build_router as build_relay_router, RelayConfig, RelayState};
use modesty_secrets::SecretVault;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct TestRelay {
    url: String,
    _dir: TempDir,
    task: tokio::task::JoinHandle<()>,
}

impl TestRelay {
    async fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let cfg = RelayConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            db_path: dir.path().join("relay.db"),
            public_host: "127.0.0.1".to_string(),
            rate_limit_per_min: 1000,
            auth_rate_limit_per_min: 1000,
            mailbox_rate_limit_per_min: 1000,
            ..RelayConfig::default()
        };
        let state = Arc::new(RelayState::open(cfg).unwrap());
        let app = build_relay_router(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Self {
            url: format!("http://{addr}"),
            _dir: dir,
            task,
        }
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct TestGateway {
    base_url: String,
    data_dir: std::path::PathBuf,
    peer_workers: Arc<PeerWorkerRegistry>,
    _dir: TempDir,
    task: tokio::task::JoinHandle<()>,
}

impl TestGateway {
    async fn start() -> Self {
        Self::start_with(None).await
    }

    async fn start_with(model: Option<Arc<ScriptedModel>>) -> Self {
        let dir = TempDir::new().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().to_string_lossy().to_string(),
            cwd: dir.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        if let Some(model) = model {
            rt.basalt.set_transport_override(Some(model));
        }
        let data_dir = rt.data_dir_path();
        let state = modesty_gateways::AppState::new(rt);
        let peer_workers = state.peer_workers.clone();
        let app = modesty_gateways::build_router_with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            data_dir,
            peer_workers,
            _dir: dir,
            task,
        }
    }
}

impl Drop for TestGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn poll_until<F, Fut>(timeout: Duration, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    false
}

#[tokio::test]
async fn two_gateways_pair_send_drafts_ping_pong_and_block_invite_replay() {
    let relay_a = TestRelay::start().await;
    let relay_b = TestRelay::start().await;
    let alice = TestGateway::start().await;
    let bob = TestGateway::start().await;
    let charlie = TestGateway::start().await;
    let client = Client::new();

    // 1. Configure Alice on relay_a, Bob & Charlie on relay_b (cross-relay federation!).
    for (gw, name, relay_url) in [
        (&alice, "Alice", &relay_a.url),
        (&bob, "Bob", &relay_b.url),
        (&charlie, "Charlie", &relay_b.url),
    ] {
        let resp = client
            .post(format!("{}/api/peers/config", gw.base_url))
            .json(&json!({
                "relay_url": relay_url,
                "display_name": name,
                "allow_http_local": true,
                "enabled": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Wait for Alice and Bob SSE inbox workers to connect.
    for gw in [&alice, &bob] {
        let connected = poll_until(Duration::from_secs(5), || async {
            let v: Value = client
                .get(format!("{}/api/peers/status", gw.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            v["worker"]["connected"].as_bool() == Some(true)
        })
        .await;
        assert!(connected, "SSE worker did not connect in time");
    }

    // 2. Alice mints a Contact Card JSON + SVG QR code.
    let card_resp: Value = client
        .get(format!("{}/api/peers/card", alice.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(card_resp["ok"], true);
    let alice_id = card_resp["peer_id"].as_str().unwrap().to_string();
    let alice_card_uri = card_resp["uri"].as_str().unwrap().to_string();
    assert!(alice_card_uri.starts_with("modesty://peer?"));

    let svg_resp = client
        .get(format!("{}/api/peers/card.svg", alice.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(svg_resp.status(), StatusCode::OK);
    let svg_text = svg_resp.text().await.unwrap();
    assert!(svg_text.contains("<svg"));

    // 3. Both Bob and Charlie attempt to add Alice using the SAME single-use invite URI.
    let bob_add = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_card_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_add.status(), StatusCode::OK);

    let charlie_add = client
        .post(format!("{}/api/peers/add", charlie.base_url))
        .json(&json!({ "card_uri": alice_card_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(charlie_add.status(), StatusCode::OK);

    let bob_id: String = client
        .get(format!("{}/api/peers/status", bob.base_url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["peer_id"]
        .as_str()
        .unwrap()
        .to_string();
    let charlie_id: String = client
        .get(format!("{}/api/peers/status", charlie.base_url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["peer_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait for Alice to receive both PendingInbound Hellos over SSE.
    let both_pending = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers", alice.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let arr = v["contacts"].as_array().cloned().unwrap_or_default();
        arr.iter()
            .any(|c| c["peer_id"] == bob_id && c["status"] == "pending_inbound")
            && arr
                .iter()
                .any(|c| c["peer_id"] == charlie_id && c["status"] == "pending_inbound")
    })
    .await;
    assert!(both_pending, "Alice did not receive pending Hellos");

    // 4. Alice approves Bob (consuming the single-use invite).
    let approve_bob = client
        .post(format!("{}/api/peers/{bob_id}/approve", alice.base_url))
        .json(&json!({ "trust_tier": "ask_first" }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_bob.status(), StatusCode::OK);

    // 5. Alice trying to approve Charlie with the SAME already-consumed invite MUST fail 409!
    let approve_charlie = client
        .post(format!("{}/api/peers/{charlie_id}/approve", alice.base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        approve_charlie.status(),
        StatusCode::CONFLICT,
        "single-use invite must not approve a second distinct peer"
    );

    // Wait for Bob to receive Alice's HelloAck and upgrade Alice to Active.
    let bob_active = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers", bob.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["peer_id"] == alice_id && c["status"] == "active")
    })
    .await;
    assert!(bob_active, "Bob did not upgrade Alice to Active");

    // 6. Re-adding an already Active contact must return 409 Conflict (no overwrite).
    let readd = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_card_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(readd.status(), StatusCode::CONFLICT);

    // 7. Bob queues a draft, verifies /api/peers/drafts, approves it, and verifies duplicate approve fails 409.
    let draft_resp: Value = client
        .post(format!("{}/api/peers/{alice_id}/send", bob.base_url))
        .json(&json!({
            "subject": "Federated hello",
            "body": "Greetings from relay B to relay A!",
            "draft_only": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(draft_resp["queued_draft"], true);
    let draft_id = draft_resp["msg_id"].as_str().unwrap().to_string();

    let drafts_list: Value = client
        .get(format!("{}/api/peers/drafts", bob.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(drafts_list["drafts"].as_array().unwrap().len(), 1);

    let approve_draft_1 = client
        .post(format!(
            "{}/api/peers/messages/{draft_id}/approve",
            bob.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_draft_1.status(), StatusCode::OK);

    // Duplicate approval must fail with 409 Conflict (TOCTOU guard).
    let approve_draft_2 = client
        .post(format!(
            "{}/api/peers/messages/{draft_id}/approve",
            bob.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_draft_2.status(), StatusCode::CONFLICT);

    // Wait for Alice to receive Bob's decrypted message on /api/peers/:bob_id/messages.
    let alice_got_msg = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers/{bob_id}/messages", alice.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "Greetings from relay B to relay A!")
    })
    .await;
    assert!(alice_got_msg, "Alice never received Bob's approved draft");

    // 8. Ping -> Pong roundtrip: Bob sends Ping, Alice's worker sends Pong back, updating Bob's last_seen_at!
    let before_seen: Option<i64> = client
        .get(format!("{}/api/peers", bob.base_url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["contacts"][0]["last_seen_at"]
        .as_i64();
    tokio::time::sleep(Duration::from_secs(1)).await;

    let ping_resp = client
        .post(format!("{}/api/peers/{alice_id}/send", bob.base_url))
        .json(&json!({ "kind": "ping", "body": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ping_resp.status(), StatusCode::OK);

    let pong_seen = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers", bob.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let after = v["contacts"][0]["last_seen_at"].as_i64();
        match (before_seen, after) {
            (Some(b), Some(a)) => a > b,
            (None, Some(_)) => true,
            _ => false,
        }
    })
    .await;
    assert!(pong_seen, "Bob never received Pong reply from Alice");

    // Cleanly stop workers so background tasks don't linger.
    alice.peer_workers.stop_peer_worker(&alice.data_dir).await;
    bob.peer_workers.stop_peer_worker(&bob.data_dir).await;
    charlie
        .peer_workers
        .stop_peer_worker(&charlie.data_dir)
        .await;
}
#[tokio::test]
async fn mutual_simultaneous_add_completes_handshake_without_deadlock() {
    let relay = TestRelay::start().await;
    let alice = TestGateway::start().await;
    let bob = TestGateway::start().await;
    let client = Client::new();

    for (gw, name) in [(&alice, "Alice"), (&bob, "Bob")] {
        let resp = client
            .post(format!("{}/api/peers/config", gw.base_url))
            .json(&json!({
                "relay_url": relay.url,
                "display_name": name,
                "allow_http_local": true,
                "enabled": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Wait for SSE workers to connect before exchanging cards.
    for gw in [&alice, &bob] {
        let connected = poll_until(Duration::from_secs(5), || async {
            let v: Value = client
                .get(format!("{}/api/peers/status", gw.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            v["worker"]["connected"].as_bool() == Some(true)
        })
        .await;
        assert!(connected, "SSE worker did not connect");
    }

    // Both mint cards; verify /api/peers/card includes the inline matching SVG.
    let alice_card: Value = client
        .get(format!("{}/api/peers/card", alice.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_card: Value = client
        .get(format!("{}/api/peers/card", bob.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(alice_card["svg"].as_str().unwrap_or("").contains("<svg"));
    assert!(bob_card["svg"].as_str().unwrap_or("").contains("<svg"));

    let alice_id = alice_card["peer_id"].as_str().unwrap().to_string();
    let bob_id = bob_card["peer_id"].as_str().unwrap().to_string();
    let alice_uri = alice_card["uri"].as_str().unwrap().to_string();
    let bob_uri = bob_card["uri"].as_str().unwrap().to_string();

    // Simulate line-wrapping from copy-pasting via chat/SMS.
    let mid = bob_uri.len() / 2;
    let wrapped_bob_uri = format!("{}\n{}", &bob_uri[..mid], &bob_uri[mid..]);

    // Both add each other concurrently (neither clicks Approve).
    let (r_a, r_b) = tokio::join!(
        client
            .post(format!("{}/api/peers/add", alice.base_url))
            .json(&json!({ "card_uri": wrapped_bob_uri, "trust_tier": "ask_first" }))
            .send(),
        client
            .post(format!("{}/api/peers/add", bob.base_url))
            .json(&json!({ "card_uri": alice_uri, "trust_tier": "ask_first" }))
            .send(),
    );
    assert_eq!(r_a.unwrap().status(), StatusCode::OK);
    assert_eq!(r_b.unwrap().status(), StatusCode::OK);

    // Both gateways must resolve the mutual Hello and become Active without deadlock.
    for (gw, expected_peer) in [(&alice, &bob_id), (&bob, &alice_id)] {
        let active = poll_until(Duration::from_secs(5), || async {
            let v: Value = client
                .get(format!("{}/api/peers", gw.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            v["contacts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["peer_id"] == expected_peer.as_str() && c["status"] == "active")
        })
        .await;
        assert!(
            active,
            "mutual add did not become active for {expected_peer}"
        );
    }

    // Verify encrypted messaging works immediately afterward.
    let send_resp = client
        .post(format!("{}/api/peers/{bob_id}/send", alice.base_url))
        .json(&json!({ "body": "Mutual add works!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(send_resp.status(), StatusCode::OK);

    let bob_got = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers/{alice_id}/messages", bob.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "Mutual add works!")
    })
    .await;
    assert!(bob_got, "Bob did not receive message after mutual add");

    alice.peer_workers.stop_peer_worker(&alice.data_dir).await;
    bob.peer_workers.stop_peer_worker(&bob.data_dir).await;
}

#[tokio::test]
async fn delete_contact_and_disabled_worker_guard() {
    let relay = TestRelay::start().await;
    let alice = TestGateway::start().await;
    let bob = TestGateway::start().await;
    let client = Client::new();

    // Alice enabled, Bob configured with relay_url but enabled=false.
    let r1 = client
        .post(format!("{}/api/peers/config", alice.base_url))
        .json(&json!({
            "relay_url": relay.url,
            "display_name": "Alice",
            "allow_http_local": true,
            "enabled": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);

    let r2 = client
        .post(format!("{}/api/peers/config", bob.base_url))
        .json(&json!({
            "relay_url": relay.url,
            "display_name": "Bob",
            "allow_http_local": true,
            "enabled": false,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);

    let alice_card: Value = client
        .get(format!("{}/api/peers/card", alice.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_id = alice_card["peer_id"].as_str().unwrap().to_string();
    let alice_uri = alice_card["uri"].as_str().unwrap().to_string();

    // Adding while disabled must fail with 400.
    let disabled_add = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled_add.status(), StatusCode::BAD_REQUEST);
    let disabled_body: Value = disabled_add.json().await.unwrap();
    assert!(disabled_body["error"]
        .as_str()
        .unwrap_or("")
        .contains("disabled"));

    // Enable Bob and add Alice.
    let r3 = client
        .post(format!("{}/api/peers/config", bob.base_url))
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);

    let ok_add = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_add.status(), StatusCode::OK);

    // Delete the pending_outbound contact on Bob.
    let del1 = client
        .delete(format!("{}/api/peers/{alice_id}", bob.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del1.status(), StatusCode::OK);
    let del1_body: Value = del1.json().await.unwrap();
    assert_eq!(del1_body["deleted"], true);

    // Deleting again must return 404.
    let del2 = client
        .delete(format!("{}/api/peers/{alice_id}", bob.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del2.status(), StatusCode::NOT_FOUND);

    let list: Value = client
        .get(format!("{}/api/peers", bob.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["contacts"].as_array().unwrap().is_empty());

    alice.peer_workers.stop_peer_worker(&alice.data_dir).await;
    bob.peer_workers.stop_peer_worker(&bob.data_dir).await;
}

/// A model that writes whatever it was last told to, and notes the tools it was offered.
struct ScriptedModel {
    reply: std::sync::Mutex<String>,
    tools_offered: std::sync::atomic::AtomicUsize,
    turns: std::sync::atomic::AtomicUsize,
}

impl ScriptedModel {
    fn new(reply: &str) -> Arc<Self> {
        Arc::new(Self {
            reply: std::sync::Mutex::new(reply.to_string()),
            tools_offered: Default::default(),
            turns: Default::default(),
        })
    }

    fn say(&self, reply: &str) {
        *self.reply.lock().unwrap() = reply.to_string();
    }
}

impl LlmTransport for ScriptedModel {
    fn stream_chat_with_options<'a>(
        &'a self,
        _model: &'a str,
        _thinking: modesty_core::ThinkingLevel,
        _messages: &'a [modesty_core::ChatMessage],
        tools: &'a [Value],
        _opts: &'a modesty_core::BasaltRequestOptions,
        _tx: tokio::sync::mpsc::UnboundedSender<modesty_core::StreamEvent>,
    ) -> BoxFuture<'a, anyhow::Result<TurnCompletion>> {
        use std::sync::atomic::Ordering::SeqCst;
        self.tools_offered.fetch_add(tools.len(), SeqCst);
        self.turns.fetch_add(1, SeqCst);
        let done = TurnCompletion {
            content: self.reply.lock().unwrap().clone(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            tir_hops: Vec::new(),
            kv_rollbacks: 0,
            kv_tokens_reclaimed: 0,
            kv_folds: 0,
            kv_tokens_saved: 0,
            prompt_tokens: 8,
            completion_tokens: 8,
            cached_prompt_tokens: 0,
            reasoning_tokens: 0,
            decode_tok_s: 1.0,
            decode_elapsed_s: 0.1,
            kiln_loop_passes: 0,
            barbatos_tir_hops: None,
            barbatos_loop_passes: None,
            kiln_overlay_id: None,
            kiln_loop_mode: None,
            finish_reason: Some("stop".to_string()),
        };
        Box::pin(async move { Ok(done) })
    }

    fn fetch_models<'a>(
        &'a self,
        _fallback: &'a str,
    ) -> BoxFuture<'a, Vec<modesty_core::ModelInfo>> {
        Box::pin(async move { Vec::new() })
    }

    fn fetch_status<'a>(&'a self) -> BoxFuture<'a, modesty_core::BasaltStatus> {
        Box::pin(async move { modesty_core::BasaltStatus::default() })
    }

    fn model_profile(&self, model: &str) -> modesty_core::ModelProfile {
        modesty_core::ModelProfile::from_model_and_tir_mode(model, "kernel_merge")
    }
}

async fn get(gw: &TestGateway, path: &str) -> Value {
    Client::new()
        .get(format!("{}{path}", gw.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn post(gw: &TestGateway, path: &str, body: Value) -> (StatusCode, Value) {
    let resp = Client::new()
        .post(format!("{}{path}", gw.base_url))
        .json(&body)
        .send()
        .await
        .unwrap();
    (resp.status(), resp.json().await.unwrap_or(Value::Null))
}

/// Waits until `check` holds for the gateway's conversations and returns them.
async fn threads_when(gw: &TestGateway, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let threads = get(gw, "/api/peers/threads").await["threads"].take();
        if check(&threads) {
            return threads;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never happened: {what}; conversations: {threads:#}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_question_gets_a_suggestion_the_owner_edits_and_later_an_automatic_answer() {
    let relay = TestRelay::start().await;
    let alice_model = ScriptedModel::new("On [date].");
    let bob_model = ScriptedModel::new("NO_REPLY");
    let alice = TestGateway::start_with(Some(alice_model.clone())).await;
    let bob = TestGateway::start_with(Some(bob_model.clone())).await;
    for (gw, name) in [(&alice, "Alice"), (&bob, "Bob")] {
        let (status, _) = post(
            gw,
            "/api/peers/config",
            json!({"relay_url": relay.url, "display_name": name, "allow_http_local": true, "enabled": true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // Bob uses Alice's invite and Alice says yes.
    let card = get(&alice, "/api/peers/card").await["uri"].take();
    let (status, _) = post(&bob, "/api/peers/add", json!({ "card_uri": card })).await;
    assert_eq!(status, StatusCode::OK);
    let bob_id = get(&bob, "/api/peers/status").await["peer_id"]
        .as_str()
        .unwrap()
        .to_string();
    let alice_id = get(&alice, "/api/peers/status").await["peer_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        poll_until(Duration::from_secs(5), || async {
            get(&alice, "/api/peers/status").await["pending_inbound_count"] == 1
        })
        .await
    );
    let (status, _) = post(&alice, &format!("/api/peers/{bob_id}/approve"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        poll_until(Duration::from_secs(5), || async {
            get(&bob, "/api/peers").await["contacts"][0]["status"] == "active"
        })
        .await
    );

    // Bob asks. Alice sees it as unread, with a reply to look over. Nothing went back.
    let (status, sent) = post(
        &bob,
        &format!("/api/peers/{alice_id}/send"),
        json!({"body": "When do the parts arrive?", "subject": "Kitchen"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let thread_id = sent["thread_id"].as_str().unwrap().to_string();
    let threads = threads_when(&alice, "a suggestion", |t| !t[0]["suggestion"].is_null()).await;
    assert_eq!(threads.as_array().unwrap().len(), 1);
    assert_eq!(threads[0]["name"], "Bob");
    assert_eq!(threads[0]["subject"], "Kitchen");
    assert_eq!(threads[0]["unread"], 1);
    assert_eq!(
        threads[0]["last_message"]["body"],
        "When do the parts arrive?"
    );
    assert_eq!(threads[0]["suggestion"]["body"], "On [date].");
    assert_eq!(get(&alice, "/api/peers/status").await["unread_count"], 1);
    assert_eq!(get(&bob, "/api/peers/status").await["unread_count"], 0);

    let (status, read) = post(
        &alice,
        &format!("/api/peers/threads/{thread_id}/read"),
        json!({"peer_id": bob_id, "up_to": threads[0]["last_message"]["msg_id"]}),
    )
    .await;
    assert_eq!((status, &read["unread_count"]), (StatusCode::OK, &json!(0)));

    // Alice fills the gap and sends.
    let draft = threads[0]["suggestion"]["msg_id"].as_str().unwrap();
    let approve = format!("/api/peers/messages/{draft}/approve");
    let (status, _) = post(&alice, &approve, json!({"body": "  "})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post(&alice, &approve, json!({"body": "On Friday."})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post(&alice, &approve, json!({"body": "Twice?"})).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let threads = threads_when(&bob, "Alice's answer", |t| t[0]["unread"] == 1).await;
    assert_eq!(threads[0]["last_message"]["body"], "On Friday.");
    assert_eq!(threads[0]["last_message"]["kind"], "reply");
    assert!(threads[0]["suggestion"].is_null());

    // Now Alice lets her Modesty answer Bob by itself.
    alice_model.say("The shop opens at nine.");
    let resp = Client::new()
        .patch(format!("{}/api/peers/{bob_id}", alice.base_url))
        .json(&json!({"trust_tier": "read_answer"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let (status, _) = post(
        &bob,
        &format!("/api/peers/{alice_id}/send"),
        json!({"body": "When does the shop open?"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let threads = threads_when(&bob, "an automatic answer", |t| {
        t[0]["last_message"]["body"] == "The shop opens at nine."
    })
    .await;
    assert_eq!(threads.as_array().unwrap().len(), 2);

    // Two turns at Alice's, and neither had a single tool.
    use std::sync::atomic::Ordering::SeqCst;
    assert_eq!(alice_model.turns.load(SeqCst), 2);
    assert_eq!(alice_model.tools_offered.load(SeqCst), 0);
    assert_eq!(bob_model.tools_offered.load(SeqCst), 0);
}

/// Waits until `check` holds for what `path` returns.
async fn when(gw: &TestGateway, path: &str, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let v = get(gw, path).await;
        if check(&v) {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never happened: {what}; {path}: {v:#}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn yes(gw: &TestGateway, path: &str, body: Value) -> Value {
    let (status, v) = post(gw, path, body).await;
    assert_eq!(status, StatusCode::OK, "{path}: {v:#}");
    v
}

#[tokio::test]
async fn two_people_share_a_project_from_the_link_to_the_last_to_do() {
    let relay = TestRelay::start().await;
    let jeff_model = ScriptedModel::new("Two things.\nTODO: Order the sink | Maya");
    let jeff = TestGateway::start_with(Some(jeff_model.clone())).await;
    let maya = TestGateway::start_with(Some(ScriptedModel::new("NO_REPLY"))).await;
    assert_eq!(get(&jeff, "/api/people").await["ready"], false);
    for (gw, name) in [(&jeff, "Jeff"), (&maya, "Maya")] {
        // A relay on this computer needs the switch; the name comes the way the apps send it.
        yes(
            gw,
            "/api/peers/config",
            json!({"relay_url": relay.url, "allow_http_local": true}),
        )
        .await;
        let (status, _) = post(gw, "/api/people/start", json!({"name": "  "})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        yes(gw, "/api/people/start", json!({ "name": name })).await;
        let people = get(gw, "/api/people").await;
        assert_eq!(
            (&people["ready"], &people["me"]["name"]),
            (&json!(true), &json!(name))
        );
    }

    // Jeff starts a project and sends its link, with words around it, to somebody new.
    let kitchen = yes(
        &jeff,
        "/api/people/projects",
        json!({"title": " Our  kitchen "}),
    )
    .await;
    let kitchen = kitchen["id"].as_str().unwrap().to_string();
    let project = format!("/api/people/projects/{kitchen}");
    let invite = get(&jeff, &format!("/api/people/invite?project={kitchen}")).await;
    assert!(invite["svg"].as_str().unwrap().contains("<svg"));
    let link = invite["link"].as_str().unwrap();
    let (status, own) = post(&jeff, "/api/people/join", json!({ "link": link })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{own}");
    let (status, _) = post(&maya, "/api/people/join", json!({"link": "hello"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let joined = yes(
        &maya,
        "/api/people/join",
        json!({ "link": format!("Come and look: {link} see you!") }),
    )
    .await;
    assert_eq!(
        (&joined["name"], &joined["project"]),
        (&json!("Jeff"), &json!("Our kitchen"))
    );

    // Jeff sees who it is and says yes. That is all: Maya is in the project.
    let people = when(&jeff, "/api/people", "Maya asks", |v| {
        v["cards"][0]["type"] == "connect"
    })
    .await;
    assert_eq!(people["cards"][0]["name"], "Maya");
    assert_eq!(people["list"][0]["state"], "asks");
    let maya_id = people["cards"][0]["person"].as_str().unwrap().to_string();
    yes(&jeff, &format!("/api/peers/{maya_id}/approve"), json!({})).await;
    let seen = when(&maya, &project, "Maya is in", |v| {
        v["people"].as_array().is_some_and(|p| p.len() == 2)
    })
    .await;
    assert_eq!(
        (
            &seen["title"],
            &seen["mine"],
            &seen["host_name"],
            &seen["unread"]
        ),
        (
            &json!("Our kitchen"),
            &json!(false),
            &json!("Jeff"),
            &json!(0)
        )
    );

    // Maya writes, and Jeff finds it in the list and as a card.
    yes(
        &maya,
        &format!("{project}/messages"),
        json!({"text": "The wall is 3 metres"}),
    )
    .await;
    let people = when(&jeff, "/api/people", "Maya's words", |v| v["unread"] == 1).await;
    let card = &people["cards"][0];
    assert_eq!(
        (&card["type"], &card["title"], &card["line"]),
        (
            &json!("project"),
            &json!("Our kitchen"),
            &json!("Maya: The wall is 3 metres")
        )
    );
    yes(
        &jeff,
        &format!("{project}/read"),
        json!({ "up_to": card["up_to"] }),
    )
    .await;
    let people = get(&jeff, "/api/people").await;
    assert_eq!(
        (&people["unread"], &people["cards"]),
        (&json!(0), &json!([]))
    );

    // The to-do list goes both ways.
    yes(
        &jeff,
        &format!("{project}/todos"),
        json!({"text": "Measure the window", "who": maya_id}),
    )
    .await;
    let (status, _) = post(
        &jeff,
        &format!("{project}/todos"),
        json!({"text": "Paint", "who": "somebody"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let seen = when(&maya, &project, "the to-do", |v| {
        v["todos"][0]["text"] == "Measure the window"
    })
    .await;
    assert_eq!(seen["todos"][0]["who_name"], "You");
    let todo = seen["todos"][0]["id"].as_str().unwrap();
    yes(
        &maya,
        &format!("{project}/todos/{todo}"),
        json!({"done": true}),
    )
    .await;
    when(&jeff, &project, "ticked off", |v| {
        v["todos"][0]["done"] == true
    })
    .await;

    // A picture of 300 KB arrives whole and opens like any other file.
    use base64::Engine;
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    yes(
        &maya,
        &format!("{project}/pieces"),
        json!({ "name": "../plan.png", "data": format!("data:image/png;base64,{data}") }),
    )
    .await;
    let seen = when(&jeff, &project, "the picture", |v| {
        v["pieces"][0]["path"].is_string()
    })
    .await;
    assert_eq!(
        (&seen["pieces"][0]["name"], &seen["pieces"][0]["by"]),
        (&json!("plan.png"), &json!("Maya"))
    );
    // The same picture is the face of the project in the list.
    let all = get(&jeff, "/api/people").await;
    let row = all["list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["type"] == "project")
        .unwrap();
    assert_eq!(row["picture"], seen["pieces"][0]["path"]);
    let mut file = reqwest::Url::parse(&format!("{}/api/file", jeff.base_url)).unwrap();
    file.query_pairs_mut()
        .append_pair("path", seen["pieces"][0]["path"].as_str().unwrap());
    let resp = Client::new().get(file).send().await.unwrap();
    assert_eq!(resp.headers()["content-type"], "image/png");
    assert_eq!(resp.bytes().await.unwrap(), bytes);
    // Sharing by path follows the rules for opening files.
    for path in ["/etc/passwd", "~/.ssh/id_rsa", "../x"] {
        let (status, v) = post(&jeff, &format!("{project}/pieces"), json!({ "path": path })).await;
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {status} {v}"
        );
    }

    // Jeff asks Modesty in the project, and both see the answer and the new to-do.
    yes(
        &jeff,
        &format!("{project}/messages"),
        json!({"text": "Modesty, what is left? Put the sink on the list for Maya"}),
    )
    .await;
    for gw in [&jeff, &maya] {
        let seen = when(gw, &project, "Modesty's answer", |v| {
            v["talk"]
                .as_array()
                .and_then(|t| t.last())
                .is_some_and(|m| m["text"] == "Two things.")
        })
        .await;
        let last = seen["talk"].as_array().unwrap().last().unwrap();
        assert_eq!(last["by_modesty"], true);
        assert_eq!(seen["todos"][1]["text"], "Order the sink");
        assert_eq!(seen["todos"][1]["who"], json!(maya_id));
    }
    // Maya's own Modesty stayed quiet: it was not spoken to.
    assert_eq!(
        jeff_model.turns.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        jeff_model
            .tools_offered
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    // A request: only the one who was asked can answer it.
    yes(
        &jeff,
        &format!("{project}/requests"),
        json!({"text": "Please order the counter", "who": maya_id}),
    )
    .await;
    let waiting = when(&maya, "/api/people/requests", "the request", |v| {
        v["waiting"][0]["text"] == "Please order the counter"
    })
    .await;
    assert_eq!(waiting["waiting"][0]["from_name"], "Jeff");
    let people = get(&maya, "/api/people").await;
    let cards = people["cards"].as_array().unwrap();
    let card = cards.iter().find(|c| c["type"] == "request").unwrap();
    assert_eq!(
        (&card["request"], &card["project"], &card["name"]),
        (
            &waiting["waiting"][0]["id"],
            &json!(kitchen),
            &json!("Jeff")
        )
    );
    let request = waiting["waiting"][0]["id"].as_str().unwrap();
    let answer = format!("{project}/requests/{request}");
    let (status, _) = post(&jeff, &answer, json!({"state": "done"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    yes(
        &maya,
        &answer,
        json!({"state": "done", "note": "It comes on Monday"}),
    )
    .await;
    let asked = when(&jeff, "/api/people/requests", "the answer", |v| {
        v["asked"][0]["state"] == "done"
    })
    .await;
    assert_eq!(asked["asked"][0]["note"], "It comes on Monday");
    assert_eq!(
        get(&maya, "/api/people/requests").await["waiting"],
        json!([])
    );

    // Only Jeff can change the name or invite. A link also works for somebody already known.
    let (status, _) = post(
        &maya,
        &format!("{project}/rename"),
        json!({"title": "Mine"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    yes(
        &jeff,
        &format!("{project}/rename"),
        json!({"title": "Kitchen"}),
    )
    .await;
    when(&maya, &project, "the new name", |v| v["title"] == "Kitchen").await;
    let garden = yes(
        &jeff,
        "/api/people/projects",
        json!({"title": "Garden", "room": true}),
    )
    .await;
    let garden = garden["id"].as_str().unwrap();
    let link = get(&jeff, &format!("/api/people/invite?project={garden}")).await["link"].take();
    let joined = yes(&maya, "/api/people/join", json!({ "link": link })).await;
    assert_eq!(joined["known"], true);
    let seen = when(
        &maya,
        &format!("/api/people/projects/{garden}"),
        "in the garden too",
        |v| v["state"] == "active",
    )
    .await;
    assert_eq!(seen["room"], true);

    // The garden is a team. Maya starts a project in it, and Jeff's Modesty puts both of them in.
    let roses = yes(
        &maya,
        "/api/people/projects",
        json!({"title": "Roses", "team": garden}),
    )
    .await;
    assert_eq!(roses["ready"], false);
    let roses = roses["id"].as_str().unwrap();
    for (gw, line) in [(&maya, "You started Roses"), (&jeff, "Maya started Roses")] {
        let seen = when(
            gw,
            &format!("/api/people/projects/{garden}"),
            "roses",
            |v| v["projects"][0]["state"] == "active",
        )
        .await;
        assert_eq!(
            (&seen["projects"][0]["name"], &seen["starting"]),
            (&json!("Roses"), &json!([]))
        );
        let last = seen["talk"].as_array().unwrap().last().unwrap();
        assert_eq!(
            (&last["type"], &last["text"], &last["project"]),
            (&json!("started"), &json!("Roses"), &json!(roses))
        );
        let list = get(gw, "/api/people").await["list"].take();
        let list = list.as_array().unwrap();
        let team = list.iter().position(|e| e["id"] == garden).unwrap();
        assert_eq!(list[team]["line"], line);
        assert_eq!(list[team + 1]["id"], roses, "right behind its team");
        assert_eq!(list[team + 1]["team"], garden);
        assert!(list[team + 1]["people"].as_array().unwrap().len() == 1);
    }
    let inside = get(&jeff, &format!("/api/people/projects/{roses}")).await;
    assert_eq!(inside["team"], json!({"id": garden, "title": "Garden"}));
    assert_eq!(inside["may_invite"], true);
    let link = get(&jeff, &format!("/api/people/invite?project={roses}")).await["link"].take();
    let link = link.as_str().unwrap();
    assert!(link.ends_with("&project=Garden&team=1"), "{link}");
    for wrong in [
        json!({"title": "Soil", "team": roses}),
        json!({"title": "Soil", "team": garden, "people": [maya_id]}),
    ] {
        let (status, _) = post(&jeff, "/api/people/projects", wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    yes(
        &jeff,
        &format!("/api/people/projects/{garden}/read"),
        json!({"up_to": 99}),
    )
    .await;

    // Asked by name, Maya decides herself.
    let shed = yes(
        &jeff,
        "/api/people/projects",
        json!({"title": "Shed", "people": [maya_id]}),
    )
    .await;
    let shed = shed["id"].as_str().unwrap();
    let people = when(&maya, "/api/people", "the question", |v| {
        v["cards"].as_array().is_some_and(|c| {
            c.iter()
                .any(|c| c["type"] == "join" && c["title"] == "Shed")
        })
    })
    .await;
    assert_eq!(people["list"][0]["line"], "Jeff asks you to join");
    yes(
        &maya,
        &format!("/api/people/projects/{shed}/answer"),
        json!({"yes": false}),
    )
    .await;
    when(
        &jeff,
        &format!("/api/people/projects/{shed}"),
        "Maya said no",
        |v| v["people"].as_array().is_some_and(|p| p.len() == 1),
    )
    .await;

    // Words between the two of them, in one conversation however often it starts anew.
    let with_jeff = format!("/api/people/with/{}", joined["person"].as_str().unwrap());
    for text in ["Are you home?", "I have the tiles"] {
        yes(&maya, &with_jeff, json!({ "text": text })).await;
    }
    let with_maya = format!("/api/people/with/{maya_id}");
    let talk = when(&jeff, &with_maya, "both messages", |v| {
        v["messages"].as_array().is_some_and(|m| m.len() == 2)
    })
    .await;
    assert_eq!(talk["messages"][1]["text"], "I have the tiles");
    assert_eq!(talk["messages"][1]["mine"], false);
    let people = get(&jeff, "/api/people").await;
    let card = people["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "message")
        .unwrap();
    assert_eq!(card["texts"], json!(["Are you home?", "I have the tiles"]));
    yes(
        &jeff,
        &format!("{with_maya}/read"),
        json!({ "up_to": talk["up_to"] }),
    )
    .await;
    // What is left is Maya's picture in the project, which Jeff has not opened yet.
    let people = get(&jeff, "/api/people").await;
    let unread = |name: &str| {
        let list = people["list"].as_array().unwrap();
        list.iter().find(|e| e["name"] == name).unwrap()["unread"].clone()
    };
    assert_eq!((unread("Maya"), unread("Kitchen")), (json!(0), json!(1)));
    assert_eq!(people["unread"], 1);

    // Maya goes. Jeff's list says so, and hers is empty of it.
    yes(&maya, &format!("{project}/leave"), json!({})).await;
    when(&jeff, &project, "Maya left", |v| {
        v["people"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let (status, _) = post(&maya, &format!("{project}/messages"), json!({"text": "x"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
