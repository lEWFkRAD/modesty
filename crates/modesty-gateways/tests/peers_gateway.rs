//! End-to-end Slice 2 integration tests: two real `modesty-gateways` HTTP servers
//! communicating through a real `modesty-relay` HTTP/SSE server over ephemeral loopback ports.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use modesty_core::{BoxFuture, LlmTransport, ModestyConfig, ModestyRuntime, TurnCompletion};
use modesty_gateways::peers_worker::PeerWorkerRegistry;
use modesty_peer::{
    open_envelope, seal_envelope, ContactCard, LinkInside, OuterEnvelope, PeerIdentity, TeamLink,
};
use modesty_relay::{build_router as build_relay_router, RelayConfig, RelayState};
use modesty_secrets::SecretVault;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// Every test opens about sixty files, and a process may often have no more than 1024.
static AT_ONCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(12);

struct TestRelay {
    url: String,
    _turn: tokio::sync::SemaphorePermit<'static>,
    _dir: TempDir,
    task: tokio::task::JoinHandle<()>,
}

impl TestRelay {
    async fn start() -> Self {
        let turn = AT_ONCE.acquire().await.unwrap();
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
            _turn: turn,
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
    rt: Arc<ModestyRuntime>,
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
        let state = modesty_gateways::AppState::new(rt.clone());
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
            rt,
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
    /// What it writes from the turn after the next one on.
    next: std::sync::Mutex<Option<String>>,
    tools_offered: std::sync::atomic::AtomicUsize,
    turns: std::sync::atomic::AtomicUsize,
    /// Everything it was last given to read.
    seen: std::sync::Mutex<String>,
    /// How much it was told to think, turn by turn.
    thinking: std::sync::Mutex<Vec<modesty_core::ThinkingLevel>>,
}

impl ScriptedModel {
    fn new(reply: &str) -> Arc<Self> {
        Arc::new(Self {
            reply: std::sync::Mutex::new(reply.to_string()),
            next: Default::default(),
            tools_offered: Default::default(),
            turns: Default::default(),
            seen: Default::default(),
            thinking: Default::default(),
        })
    }

    fn say(&self, reply: &str) {
        *self.reply.lock().unwrap() = reply.to_string();
    }

    fn then(&self, reply: &str) {
        *self.next.lock().unwrap() = Some(reply.to_string());
    }
}

impl LlmTransport for ScriptedModel {
    fn stream_chat_with_options<'a>(
        &'a self,
        _model: &'a str,
        thinking: modesty_core::ThinkingLevel,
        messages: &'a [modesty_core::ChatMessage],
        tools: &'a [Value],
        _opts: &'a modesty_core::BasaltRequestOptions,
        _tx: tokio::sync::mpsc::UnboundedSender<modesty_core::StreamEvent>,
    ) -> BoxFuture<'a, anyhow::Result<TurnCompletion>> {
        use std::sync::atomic::Ordering::SeqCst;
        self.thinking.lock().unwrap().push(thinking);
        self.tools_offered.fetch_add(tools.len(), SeqCst);
        self.turns.fetch_add(1, SeqCst);
        *self.seen.lock().unwrap() = format!("{messages:?}");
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
        if let Some(next) = self.next.lock().unwrap().take() {
            self.say(&next);
        }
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

// ---------------------------------------------------------------------------
// The link of a team
// ---------------------------------------------------------------------------

/// A browser that came with the link of a team, played by the test. It speaks to the relay
/// only, as the page does.
struct Guest {
    me: PeerIdentity,
    name: String,
    relay: String,
    link: TeamLink,
    inside: LinkInside,
    host: ContactCard,
    mailbox: reqwest::Response,
    unread: String,
    /// Everything that came: the project it is about, and the note.
    notes: Vec<(String, Value)>,
}

impl Guest {
    async fn open(url: &str, name: &str) -> Self {
        let (relay, link) = TeamLink::parse(url).unwrap();
        let http = Client::new();
        let answer: Value = http
            .get(format!("{relay}/v1/links/{}", link.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let inside = link.open(answer["sealed"].as_str().unwrap()).unwrap();
        let host = ContactCard::from_uri(&inside.card, true).unwrap();
        let me = PeerIdentity::generate();
        let who = json!({"peer_id": me.peer_id(), "ik": me.id_pk_b64()});
        let post = |path: &str, body: Value| http.post(format!("{relay}{path}")).json(&body).send();
        let nonce: Value = post("/v1/auth/challenge", who.clone())
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let nonce = nonce["nonce"].as_str().unwrap();
        let mut sign_in = who;
        sign_in["nonce"] = json!(nonce);
        sign_in["sig"] = json!(me.sign_relay_auth("127.0.0.1", nonce));
        let session: Value = post("/v1/auth/session", sign_in)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let mailbox = http
            .get(format!("{relay}/v1/mailbox/stream"))
            .bearer_auth(session["token"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert!(mailbox.status().is_success());
        Self {
            me,
            name: name.to_string(),
            relay,
            link,
            inside,
            host,
            mailbox,
            unread: String::new(),
            notes: Vec::new(),
        }
    }

    async fn post(&self, payload: Value) {
        let payload = serde_json::from_value(payload).unwrap();
        let envelope =
            seal_envelope(&self.me, &self.host.id, &self.host.ek, &payload, 3600).unwrap();
        let sent = Client::new()
            .post(format!("{}/v1/envelopes", self.relay))
            .json(&envelope)
            .send()
            .await
            .unwrap();
        assert!(sent.status().is_success(), "{}", sent.status());
    }

    async fn hello(&self, said: &str) {
        let inv = modesty_peer::generate_invite_token();
        let card = ContactCard::create(&self.me, &self.name, &self.relay, &inv, true).unwrap();
        self.post(json!({
            "kind": "hello", "thread_id": "thr_hello", "hop": 0, "max_hops": 6, "body": said,
            "artifacts": [], "meta": {"requires_human": false, "extra": {"guest": true}},
            "card_uri": card.to_uri(), "invite_token": self.link.token().unwrap(),
        }))
        .await;
    }

    async fn note(&self, project: &str, note: Value) {
        self.post(json!({
            "kind": "project", "thread_id": project, "hop": 0, "max_hops": 6,
            "body": note.to_string(), "artifacts": [], "meta": {"requires_human": false},
        }))
        .await;
    }

    async fn propose(&self, project: &str, what: Value) {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let now = chrono::Utc::now().timestamp();
        let note = json!({"type": "propose", "event_id": id, "created_at": now, "what": what});
        self.note(project, note).await;
    }

    async fn say(&self, project: &str, text: &str) {
        self.propose(project, json!({"kind": "message", "text": text}))
            .await;
    }

    /// Reads the mailbox until a note about `project` fits. Returns it.
    async fn until(&mut self, project: &str, what: &str, check: impl Fn(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            if let Some((_, note)) = self.notes.iter().find(|(id, n)| id == project && check(n)) {
                return note.clone();
            }
            let chunk = tokio::time::timeout_at(deadline, self.mailbox.chunk()).await;
            let Ok(chunk) = chunk else {
                panic!("{} never got: {what}. Notes: {:#?}", self.name, self.notes);
            };
            self.unread
                .push_str(std::str::from_utf8(&chunk.unwrap().unwrap()).unwrap());
            while let Some(end) = self.unread.find("\n\n") {
                let block: String = self.unread.drain(..end + 2).collect();
                let Some(data) = block.lines().find_map(|l| l.strip_prefix("data:")) else {
                    continue;
                };
                let Ok(envelope) = serde_json::from_str::<OuterEnvelope>(data) else {
                    continue;
                };
                assert_eq!(
                    envelope.from, self.host.id,
                    "only the host writes to a guest"
                );
                let payload = open_envelope(&self.me, &self.host.ik, &envelope).unwrap();
                let note = serde_json::from_str(&payload.body).unwrap();
                self.notes.push((payload.thread_id, note));
            }
        }
    }

    async fn is_in(&mut self, team: &str) {
        self.until(team, "the invitation", |n| n["type"] == "invite")
            .await;
        let me = self.me.peer_id().to_string();
        self.until(team, "being in", |n| {
            n["events"].as_array().is_some_and(|events| {
                events
                    .iter()
                    .any(|e| e["what"]["kind"] == "joined" && e["what"]["member"] == me.as_str())
            })
        })
        .await;
    }

    /// All that was written in what they were told about.
    fn all_words(&self) -> String {
        self.notes
            .iter()
            .map(|(id, note)| format!("{id} {note}\n"))
            .collect()
    }
}

/// People with a Modesty of their own, connected with nobody yet.
async fn people_with(relay: &TestRelay, names: &[(&str, Arc<ScriptedModel>)]) -> Vec<TestGateway> {
    let mut out = Vec::new();
    for (name, model) in names {
        let gw = TestGateway::start_with(Some(model.clone())).await;
        let config = json!({"relay_url": relay.url, "allow_http_local": true});
        yes(&gw, "/api/peers/config", config).await;
        yes(&gw, "/api/people/start", json!({ "name": name })).await;
        out.push(gw);
    }
    out
}

async fn new_project(gw: &TestGateway, body: Value) -> String {
    let made = yes(gw, "/api/people/projects", body).await;
    made["id"].as_str().unwrap().to_string()
}

fn card_of(people: &Value, kind: &str) -> Option<Value> {
    let cards = people["cards"].as_array()?;
    cards.iter().find(|c| c["type"] == kind).cloned()
}

#[tokio::test]
async fn guests_come_in_by_one_link_and_have_the_team_and_nothing_else() {
    let relay = TestRelay::start().await;
    let model =
        ScriptedModel::new("They plan the spring beds.\nSam measured. Next is buying soil.");
    let gateways = people_with(&relay, &[("Maya", model.clone())]).await;
    let maya = &gateways[0];
    let team = new_project(maya, json!({"title": "Garden club", "room": true})).await;
    let roses = new_project(maya, json!({"title": "Roses", "team": team})).await;
    let private = new_project(maya, json!({"title": "Divorce"})).await;
    let at = |id: &str| format!("/api/people/projects/{id}");
    yes(
        maya,
        &format!("{}/messages", at(&private)),
        json!({"text": "Nobody may read this"}),
    )
    .await;
    yes(
        maya,
        &format!("{}/messages", at(&team)),
        json!({"text": "The beds are measured"}),
    )
    .await;
    yes(
        maya,
        &format!("{}/todos", at(&roses)),
        json!({"text": "Buy soil"}),
    )
    .await;
    let people = get(maya, &at(&roses)).await["people"].clone();
    let me = people[0]["id"].clone();
    yes(
        maya,
        &format!("{}/todos", at(&roses)),
        json!({"text": "Ask for a ladder", "who": me}),
    )
    .await;

    // The link stays the same, and a project of the team leads to the team.
    let link = get(maya, &format!("{}/link", at(&team))).await;
    assert_eq!(
        (
            &link["mine"],
            &link["ask_first"],
            &link["pending"],
            &link["once"]
        ),
        (&json!(true), &json!(false), &json!(false), &json!(false)),
        "{link:#}"
    );
    assert!(link["svg"].as_str().unwrap().contains("<svg"));
    let url = link["link"].as_str().unwrap().to_string();
    assert!(
        url.starts_with(&format!("{}/join/garden-club-", relay.url)),
        "{url}"
    );
    assert_eq!(
        get(maya, &format!("{}/link", at(&roses))).await["link"],
        url
    );

    // The page names the team, and holds nothing that opens it.
    let page = reqwest::get(&url).await.unwrap();
    let csp = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(
        csp.contains("default-src 'none'") && !csp.contains("unsafe"),
        "{csp}"
    );
    let page = page.text().await.unwrap();
    assert!(page.contains("Come in to Garden club"), "{page}");
    let secret = TeamLink::parse(&url).unwrap().1.secret;
    assert!(!page.contains(&secret));

    let mut ben = Guest::open(&url, "Ben").await;
    assert_eq!(
        (
            ben.inside.title.as_str(),
            ben.inside.people[0].name.as_str(),
            ben.inside.count
        ),
        ("Garden club", "Maya", 1)
    );
    ben.hello("").await;
    ben.is_in(&team).await;
    ben.is_in(&roses).await;
    let brief = ben
        .until(&team, "what is going on", |n| n["type"] == "brief")
        .await;
    assert_eq!(
        brief["text"],
        "They plan the spring beds. Sam measured. Next is buying soil."
    );
    // Modesty wrote it from what the team can read, without any tool.
    let asked = model.seen.lock().unwrap().clone();
    assert!(
        asked.contains("The beds are measured") && asked.contains("Ask for a ladder (for Maya)"),
        "{asked}"
    );
    // The page lists what nobody has taken. A model that reads it gives it to somebody.
    assert!(!asked.contains("Buy soil"), "{asked}");
    assert!(
        !asked.contains("Nobody may read this") && !asked.contains("Divorce"),
        "{asked}"
    );
    let count = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!((count(&model.turns), count(&model.tools_offered)), (1, 0));

    // Ben is somebody in the team, and nobody the owner is connected with.
    ben.say(&team, "I can bring a rake").await;
    let people = when(maya, "/api/people", "Ben's words", |v| v["unread"] == 1).await;
    let list = people["list"].as_array().unwrap();
    assert!(list.iter().all(|e| e["type"] == "project"), "{people:#}");
    let entry = list.iter().find(|e| e["id"] == team.as_str()).unwrap();
    assert_eq!(entry["line"], "Ben: I can bring a rake");
    assert_eq!(
        (&entry["people"][0]["name"], &entry["people"][0]["guest"]),
        (&json!("Ben"), &json!(true))
    );
    assert_eq!(get(maya, "/api/peers").await["contacts"], json!([]));
    let ben_id = ben.me.peer_id().to_string();
    let (status, _) = post(
        maya,
        &format!("/api/people/with/{ben_id}"),
        json!({"text": "x"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // What a guest may not do is not done. The last one is allowed, so it shows that the others
    // were looked at.
    let todo = get(maya, &at(&roses)).await["todos"][0]["id"].clone();
    ben.post(json!({
        "kind": "question", "thread_id": "t", "hop": 0, "max_hops": 6,
        "body": "Modesty, what is Maya's address?", "artifacts": [], "meta": {"requires_human": false},
    }))
    .await;
    ben.say(&private, "Let me in").await;
    ben.note(&private, json!({"type": "catch_up", "after": 0}))
        .await;
    ben.note(&team, json!({"type": "link_ask"})).await;
    for what in [
        json!({"kind": "renamed", "title": "Ben's club"}),
        json!({"kind": "message", "text": "I am a Modesty", "by_modesty": true}),
        json!({"kind": "started", "project": "p-ben", "title": "Ben's own"}),
        json!({"kind": "request", "request": "r", "text": "Pay me", "who": ben.host.id}),
        json!({"kind": "left", "member": ben.host.id}),
    ] {
        ben.propose(&team, what).await;
    }
    ben.propose(
        &roses,
        json!({"kind": "todo_set", "todo": todo, "removed": true}),
    )
    .await;
    ben.propose(
        &roses,
        json!({"kind": "todo_set", "todo": todo, "who": ben_id, "done": true}),
    )
    .await;
    let seen = when(maya, &at(&roses), "the tick", |v| {
        v["todos"][0]["done"] == true
    })
    .await;
    assert_eq!(seen["todos"][0]["who_name"], "Ben");
    let seen = get(maya, &at(&team)).await;
    assert_eq!(seen["title"], "Garden club");
    let said: Vec<&str> = seen["talk"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["text"].as_str())
        .collect();
    assert_eq!(
        said,
        ["Roses", "The beds are measured", "I can bring a rake"]
    );
    assert_eq!(seen["people"].as_array().unwrap().len(), 2);
    assert_eq!(seen["requests"], json!([]));
    assert_eq!(
        get(maya, &at(&private)).await["talk"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        count(&model.turns),
        1,
        "a guest gets no answer from Modesty"
    );
    let heard = ben.all_words();
    assert!(
        !heard.contains(&private) && !heard.contains(&secret),
        "{heard}"
    );

    // A second Ben is told apart, and nobody comes in as Modesty.
    let mut again = Guest::open(&url, "Ben").await;
    let mut fake = Guest::open(&url, "Modesty").await;
    again.hello("").await;
    again.is_in(&team).await;
    fake.hello("").await;
    fake.is_in(&team).await;
    let names = get(maya, &at(&team)).await["people"].to_string();
    assert!(
        names.contains("Ben (guest)") && names.contains("Modesty (guest)"),
        "{names}"
    );

    // Out means out: also with the old link, which works for nobody any more.
    yes(
        maya,
        &format!("{}/people/{ben_id}/remove", at(&team)),
        json!({}),
    )
    .await;
    ben.until(&team, "being out", |n| n["type"] == "removed")
        .await;
    ben.say(&team, "I am still here").await;
    ben.hello("").await;
    again.say(&team, "Bye Ben").await;
    let seen = when(maya, &at(&team), "the others go on", |v| {
        v["talk"].to_string().contains("Bye Ben")
    })
    .await;
    assert!(!seen["talk"].to_string().contains("I am still here"));
    assert!(
        !seen["people"].to_string().contains(&ben_id) || {
            let people = seen["people"].as_array().unwrap();
            people
                .iter()
                .any(|p| p["id"] == ben_id.as_str() && p["joined"] == false)
        }
    );
    let new = get(maya, &format!("{}/link", at(&team))).await;
    assert_ne!(new["link"], url);
    let old = format!("{}/v1/links/{}", relay.url, ben.link.id);
    let is_gone = || async { reqwest::get(&old).await.unwrap().status() == StatusCode::NOT_FOUND };
    assert!(poll_until(Duration::from_secs(5), is_gone).await);
    let (status, _) = post(
        maya,
        &format!("{}/people/nobody/remove", at(&team)),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn with_a_yes_first_everybody_knocks() {
    let relay = TestRelay::start().await;
    let quiet = || ScriptedModel::new("NO_REPLY");
    let model = quiet();
    let names = [("Maya", model.clone()), ("Sam", quiet()), ("Jo", quiet())];
    let gateways = people_with(&relay, &names).await;
    let (maya, sam, jo) = (&gateways[0], &gateways[1], &gateways[2]);
    let team = new_project(maya, json!({"title": "Garden club", "room": true})).await;
    let at = format!("/api/people/projects/{team}");
    let first = get(maya, &format!("{at}/link")).await["link"].clone();
    let link = yes(maya, &format!("{at}/link"), json!({"ask_first": true})).await;
    assert_eq!((&link["ask_first"], &link["link"]), (&json!(true), &first));
    let url = link["link"].as_str().unwrap();

    let mut ben = Guest::open(url, "Ben").await;
    assert!(ben.inside.ask && ben.inside.people.is_empty() && ben.inside.count == 0);
    ben.hello("").await;
    ben.until(&team, "to wait", |n| n["state"] == "waiting")
        .await;
    ben.hello("Hi, it's Ben from the market").await;
    let people = when(maya, "/api/people", "the first words", |v| {
        card_of(v, "knock").is_some_and(|c| c["text"] != "")
    })
    .await;
    let card = card_of(&people, "knock").unwrap();
    assert_eq!(
        (&card["name"], &card["title"], &card["text"], &card["guest"]),
        (
            &json!("Ben"),
            &json!("Garden club"),
            &json!("Hi, it's Ben from the market"),
            &json!(true)
        )
    );
    assert!(card_of(&people, "connect").is_none());

    // No means no, and the same link does not ask again.
    let ben_id = ben.me.peer_id().to_string();
    yes(
        maya,
        &format!("{at}/knocks/{ben_id}"),
        json!({"yes": false}),
    )
    .await;
    ben.until(&team, "a no", |n| n["state"] == "no").await;
    ben.hello("Please").await;
    let mut lena = Guest::open(url, "Lena").await;
    lena.hello("Hello, I have seeds").await;
    let people = when(maya, "/api/people", "Lena", |v| {
        card_of(v, "knock").is_some()
    })
    .await;
    let card = card_of(&people, "knock").unwrap();
    assert_eq!(card["name"], "Lena", "Ben does not knock twice");
    assert!(
        lena.notes.iter().all(|(_, n)| n["type"] == "door"),
        "nothing before the yes"
    );

    // A yes: her first words are in the chat, and she is in.
    let lena_id = lena.me.peer_id().to_string();
    yes(
        maya,
        &format!("{at}/knocks/{lena_id}"),
        json!({"yes": true}),
    )
    .await;
    lena.is_in(&team).await;
    let seen = get(maya, &at).await;
    let last = seen["talk"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (&last["text"], &last["by_name"]),
        (&json!("Hello, I have seeds"), &json!("Lena"))
    );
    // Nobody else said anything yet, and she is not told what she said herself.
    let brief = lena
        .until(&team, "what is going on", |n| n["type"] == "brief")
        .await;
    assert_eq!(brief["text"], "");
    assert_eq!(model.turns.load(std::sync::atomic::Ordering::SeqCst), 0);
    let (status, _) = post(
        maya,
        &format!("{at}/knocks/{lena_id}"),
        json!({"yes": true}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "she waits no more");

    // People with a Modesty of their own knock at the same door.
    let joined = yes(
        sam,
        "/api/people/join",
        json!({ "link": format!("Join us: {url}") }),
    )
    .await;
    assert_eq!(
        (
            &joined["name"],
            &joined["project"],
            &joined["project_id"],
            &joined["here"]
        ),
        (
            &json!("Maya"),
            &json!("Garden club"),
            &json!(team),
            &json!(false)
        )
    );
    let people = when(maya, "/api/people", "Sam", |v| {
        card_of(v, "knock").is_some()
    })
    .await;
    let card = card_of(&people, "knock").unwrap();
    assert_eq!(
        (&card["name"], &card["guest"]),
        (&json!("Sam"), &json!(false))
    );
    assert!(card_of(&people, "connect").is_none(), "one card, not two");
    assert_eq!(people["list"][0]["line"], "Wants to come in to Garden club");
    let sam_id = card["person"].as_str().unwrap();
    yes(maya, &format!("{at}/knocks/{sam_id}"), json!({"yes": true})).await;
    when(sam, &at, "Sam is in", |v| {
        v["state"] == "active" && v["up_to"] != 0
    })
    .await;

    // An app from before the link says yes the way it always did.
    yes(jo, "/api/people/join", json!({ "link": url })).await;
    let people = when(maya, "/api/people", "Jo", |v| card_of(v, "knock").is_some()).await;
    let jo_id = card_of(&people, "knock").unwrap()["person"]
        .as_str()
        .unwrap()
        .to_string();
    yes(maya, &format!("/api/peers/{jo_id}/approve"), json!({})).await;
    when(jo, &at, "Jo is in", |v| {
        v["state"] == "active" && v["up_to"] != 0
    })
    .await;
    let people = when(maya, "/api/people", "no cards left", |v| {
        card_of(v, "knock").is_none() && card_of(v, "connect").is_none()
    })
    .await;
    let connected = people["list"].as_array().unwrap().iter();
    assert_eq!(connected.filter(|e| e["type"] == "person").count(), 2);
}

#[tokio::test]
async fn a_modesty_comes_in_by_the_link_and_gives_it_on() {
    let relay = TestRelay::start().await;
    let quiet = || ScriptedModel::new("NO_REPLY");
    let gateways = people_with(&relay, &[("Maya", quiet()), ("Sam", quiet())]).await;
    let (maya, sam) = (&gateways[0], &gateways[1]);
    let team = new_project(maya, json!({"title": "Garden club", "room": true})).await;
    let at = format!("/api/people/projects/{team}");
    let url = get(maya, &format!("{at}/link")).await["link"].clone();

    // Sam sees where it leads first.
    let look = yes(
        sam,
        "/api/people/look",
        json!({ "link": format!("Come! {}.", url.as_str().unwrap()) }),
    )
    .await;
    assert_eq!(
        (&look["title"], &look["name"], &look["count"], &look["room"]),
        (
            &json!("Garden club"),
            &json!("Maya"),
            &json!(1),
            &json!(true)
        )
    );
    assert_eq!(look["people"][0]["name"], "Maya");
    let (status, _) = post(sam, "/api/people/look", json!({"link": "hello"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // No yes from anybody: Sam opens the link and is in.
    yes(sam, "/api/people/join", json!({ "link": url })).await;
    when(sam, &at, "Sam is in", |v| {
        v["people"].as_array().is_some_and(|p| p.len() == 2)
    })
    .await;
    let people = get(maya, "/api/people").await;
    assert!(card_of(&people, "connect").is_none() && card_of(&people, "knock").is_none());
    let again = yes(sam, "/api/people/join", json!({ "link": url })).await;
    assert_eq!(
        (&again["here"], &again["project_id"]),
        (&json!(true), &json!(team))
    );
    let (status, own) = post(maya, "/api/people/join", json!({ "link": url })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{own}");

    // Sam asks somebody else in. The page says that it was Sam.
    let path = format!("{at}/link");
    assert_eq!(get(sam, &path).await["pending"], true);
    let sams = when(sam, &path, "the link", |v| v["pending"] == false).await;
    assert_eq!(sams["mine"], false);
    let sams = sams["link"].as_str().unwrap();
    let look = yes(sam, "/api/people/look", json!({ "link": sams })).await;
    assert_eq!(look["name"], "Sam");
    assert_eq!(sams, format!("{}.U2Ft", url.as_str().unwrap()));
    let (status, _) = post(sam, &path, json!({"ask_first": true})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut ben = Guest::open(sams, "Ben").await;
    ben.hello("").await;
    ben.is_in(&team).await;
    let seen = when(sam, &at, "Ben, as a guest", |v| {
        v["people"].to_string().contains("Ben")
    })
    .await;
    let is_guest = |p: &&Value| p["guest"] == true;
    let guests: Vec<_> = seen["people"]
        .as_array()
        .unwrap()
        .iter()
        .filter(is_guest)
        .collect();
    assert_eq!((guests.len(), &guests[0]["name"]), (1, &json!("Ben")));

    // A picture of Sam's goes to the guest when the page asks for it, and not before.
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 1000]);
    let piece = json!({"name": "plan.png", "data": data});
    yes(sam, &format!("{at}/pieces"), piece).await;
    let news = ben
        .until(&team, "the picture", |n| n.to_string().contains("plan.png"))
        .await;
    let blob = news["events"][0]["what"]["blob"].clone();
    when(maya, &at, "the file", |v| {
        v["pieces"][0]["path"].is_string()
    })
    .await;
    assert!(!ben.all_words().contains("\"part\""));
    ben.note(&team, json!({"type": "want", "blob": blob})).await;
    ben.until(&team, "the file", |n| {
        n["type"] == "part" && n["blob"] == blob
    })
    .await;

    // A new name shows on the page of the same link, and a new link ends the one Sam has.
    yes(
        maya,
        &format!("{at}/rename"),
        json!({"title": "Green thumbs"}),
    )
    .await;
    let page = url.as_str().unwrap();
    let renamed = || async {
        let page = reqwest::get(page).await.unwrap().text().await.unwrap();
        page.contains("Come in to Green thumbs")
    };
    assert!(poll_until(Duration::from_secs(5), renamed).await);
    let new = yes(maya, &path, json!({"renew": true})).await;
    assert_ne!(new["link"], url);
    when(sam, &path, "the new link", |v| {
        let new = new["link"].as_str().unwrap().split('#').nth(1).unwrap();
        v["link"].as_str().is_some_and(|l| l.contains(new))
    })
    .await;

    // When the team ends, so does its link.
    let id = TeamLink::parse(new["link"].as_str().unwrap()).unwrap().1.id;
    yes(maya, &format!("{at}/leave"), json!({})).await;
    ben.until(&team, "the end", |n| n["type"] == "removed")
        .await;
    let gone = format!("{}/v1/links/{id}", relay.url);
    let is_gone = || async { reqwest::get(&gone).await.unwrap().status() == StatusCode::NOT_FOUND };
    assert!(poll_until(Duration::from_secs(5), is_gone).await);
}

fn text_of(v: &Value, text: &str) -> Option<Value> {
    let talk = v["talk"].as_array()?;
    talk.iter().find(|t| t["text"] == text).cloned()
}

/// The last message that a Modesty wrote.
fn last_answer(v: &Value) -> Option<String> {
    let talk = v["talk"].as_array()?;
    let last = talk.iter().rfind(|t| t["by_modesty"] == true)?;
    last["text"].as_str().map(str::to_string)
}

#[tokio::test]
async fn a_tag_tells_a_person_and_asks_their_modesty() {
    use std::sync::atomic::Ordering::SeqCst;
    let relay = TestRelay::start().await;
    let maya_model = ScriptedModel::new("NO_REPLY");
    let sam_model = ScriptedModel::new("The beds are 2 metres wide.");
    let gateways = people_with(
        &relay,
        &[("Maya", maya_model.clone()), ("Sam Lee", sam_model.clone())],
    )
    .await;
    let (maya, sam) = (&gateways[0], &gateways[1]);
    let team = new_project(maya, json!({"title": "Garden club", "room": true})).await;
    let at = format!("/api/people/projects/{team}");
    let say = |gw, text: &str| {
        let path = format!("{at}/messages");
        let body = json!({ "text": text });
        async move { yes(gw, &path, body).await }
    };
    // Written before Sam came in: it is no news for Sam.
    say(maya, "@everyone the beds are measured").await;
    let url = get(maya, &format!("{at}/link")).await["link"].clone();
    yes(sam, "/api/people/join", json!({ "link": url })).await;
    let seen = when(sam, &at, "Sam is in", |v| {
        v["people"].as_array().is_some_and(|p| p.len() == 2)
    })
    .await;
    assert_eq!(get(sam, "/api/people").await["list"][0]["tagged"], false);
    let offers: Vec<_> = seen["can_tag"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            format!(
                "{} {}",
                c["kind"].as_str().unwrap(),
                c["text"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        offers,
        ["mine @Modesty", "person @Maya", "modesty @Maya's Modesty"]
    );
    when(maya, &at, "Sam is in for Maya", |v| {
        v["people"].as_array().is_some_and(|p| p.len() == 2)
    })
    .await;

    // A person: marked in the list, and first on the card although more was written after it.
    say(maya, "Can you bring a rake, @sam?").await;
    say(maya, "And gloves").await;
    let people = when(sam, "/api/people", "both messages", |v| {
        v["list"][0]["unread"].as_u64() >= Some(2) && v["list"][0]["line"] == "Maya: And gloves"
    })
    .await;
    assert_eq!(people["list"][0]["tagged"], true);
    let card = card_of(&people, "project").unwrap();
    assert_eq!(
        (&card["tagged_by"], &card["line"]),
        (&json!("Maya"), &json!("Maya: Can you bring a rake, @sam?"))
    );
    let seen = get(sam, &at).await;
    let line = text_of(&seen, "Can you bring a rake, @sam?").unwrap();
    assert_eq!(line["tags"], json!([{"text": "@sam", "you": true}]));
    assert_eq!(text_of(&seen, "And gloves").unwrap()["tags"], json!([]));
    yes(sam, &format!("{at}/read"), json!({"up_to": seen["up_to"]})).await;
    let people = get(sam, "/api/people").await;
    assert_eq!(people["list"][0]["tagged"], false);
    assert!(card_of(&people, "project").is_none());
    assert_eq!(sam_model.turns.load(SeqCst), 0, "a person is no question");

    // Sam's Modesty answers from what everybody in the team can read, without any tool.
    say(maya, "@Sam's Modesty how wide are the beds?").await;
    let answer = |v: &Value| last_answer(v) == Some("The beds are 2 metres wide.".to_string());
    let seen = when(maya, &at, "the answer", answer).await;
    let said = text_of(&seen, "The beds are 2 metres wide.").unwrap();
    assert_eq!(
        (&said["by_name"], &said["tags"]),
        (&json!("Sam Lee"), &json!([]))
    );
    let asked = sam_model.seen.lock().unwrap().clone();
    assert!(asked.contains("the beds are measured"), "{asked}");
    assert!(
        asked.contains("You are Modesty, the assistant of Sam Lee. Maya asks you"),
        "{asked}"
    );
    assert_eq!(sam_model.tools_offered.load(SeqCst), 0);

    // In a project of the team it also reads what was said in the team: everybody there can.
    let roses = new_project(maya, json!({"title": "Roses", "team": team})).await;
    let roses = format!("/api/people/projects/{roses}");
    when(sam, &roses, "the project", |v| v["state"] == "active").await;
    let text = "@Sam's Modesty how wide are the beds in the club?";
    yes(maya, &format!("{roses}/messages"), json!({ "text": text })).await;
    let answer = |v: &Value| last_answer(v) == Some("The beds are 2 metres wide.".to_string());
    when(maya, &roses, "the answer in the project", answer).await;
    let asked = sam_model.seen.lock().unwrap().clone();
    assert!(
        asked.contains("What the same people said last in their team"),
        "{asked}"
    );
    assert!(
        asked.contains("Maya: @everyone the beds are measured"),
        "{asked}"
    );

    // What a Modesty writes asks nobody, so two of them never talk on.
    sam_model.say("Sam does not know. Rule 3.\n\nSEND: Ask @Maya's Modesty, or @Maya.");
    say(maya, "@Sam's Modesty who has the key?").await;
    let answer = |v: &Value| last_answer(v) == Some("Ask @Maya's Modesty, or @Maya.".to_string());
    when(maya, &at, "the second answer", answer).await;
    assert_eq!(get(maya, "/api/people").await["list"][0]["tagged"], false);
    assert_eq!(maya_model.turns.load(SeqCst), 0);

    // The own Modesty, in the way it was before and with its owner's name.
    maya_model.say("Two of us.");
    say(maya, "@Maya's Modesty how many are we?").await;
    when(sam, &at, "Maya's own answer", |v| {
        last_answer(v) == Some("Two of us.".to_string())
    })
    .await;
}

#[tokio::test]
async fn what_only_the_owner_knows_waits_for_the_owner() {
    use std::sync::atomic::Ordering::SeqCst;
    let relay = TestRelay::start().await;
    let quiet = ScriptedModel::new("NO_REPLY");
    let sam_model = ScriptedModel::new("ASK_OWNER");
    let gateways = people_with(&relay, &[("Maya", quiet), ("Sam", sam_model.clone())]).await;
    let (maya, sam) = (&gateways[0], &gateways[1]);
    let team = new_project(maya, json!({"title": "Garden club", "room": true})).await;
    let at = format!("/api/people/projects/{team}");
    let url = get(maya, &format!("{at}/link")).await["link"].clone();
    yes(sam, "/api/people/join", json!({ "link": url })).await;
    let both = |v: &Value| v["people"].as_array().is_some_and(|p| p.len() == 2);
    when(sam, &at, "Sam is in", both).await;
    when(maya, &at, "Maya sees Sam", both).await;
    let say = |gw, text: &str| {
        let path = format!("{at}/messages");
        let body = json!({ "text": text });
        async move { yes(gw, &path, body).await }
    };
    let asked = "Only Sam can say that. I've asked.";
    let maya_id = get(maya, "/api/people").await["me"]["id"].clone();

    // The model writes the draft right after it said that only the owner knows.
    sam_model.then("I am free on [day].");
    say(maya, "@Sam's Modesty when is Sam free?").await;
    let seen = when(maya, &at, "it says so", |v| {
        last_answer(v).as_deref() == Some(asked)
    })
    .await;
    assert!(!seen.to_string().contains("[day]"), "{seen:#}");
    // It weighs whether the answer stands in the chat, so it thinks first. A draft needs none.
    use modesty_core::ThinkingLevel::{Low, Off};
    assert_eq!(*sam_model.thinking.lock().unwrap(), [Low, Off]);
    let people = get(sam, "/api/people").await;
    let card = card_of(&people, "draft").unwrap();
    assert_eq!(
        (&card["text"], &card["question"]),
        (
            &json!("I am free on [day]."),
            &json!({"who": maya_id, "name": "Maya", "text": "@Sam's Modesty when is Sam free?"})
        )
    );
    assert_eq!(card["room"], true);
    let seen = get(sam, &at).await;
    let question = text_of(&seen, "@Sam's Modesty when is Sam free?").unwrap();
    assert_eq!(seen["drafts"][0]["about"], question["id"]);

    // Sam fills it in. The question counts as seen, and the card is gone.
    let draft = card["draft"].as_str().unwrap();
    yes(
        sam,
        &format!("/api/people/projects/drafts/{draft}"),
        json!({"send": true, "text": "I am free on Friday."}),
    )
    .await;
    let seen = when(maya, &at, "Sam's own words", |v| {
        text_of(v, "I am free on Friday.").is_some()
    })
    .await;
    assert_eq!(
        text_of(&seen, "I am free on Friday.").unwrap()["by_modesty"],
        false
    );
    assert!(card_of(&get(sam, "/api/people").await, "draft").is_none());

    // What the model made up is not offered to Sam as ready to send.
    sam_model.say("ASK_OWNER");
    sam_model.then("Yes, I will bring it.");
    say(maya, "@Sam's Modesty does Sam bring a ladder?").await;
    let people = when(sam, "/api/people", "the empty draft", |v| {
        card_of(v, "draft").is_some()
    })
    .await;
    let draft = card_of(&people, "draft").unwrap();
    assert_eq!(draft["text"], "[Your answer]");
    let path = format!(
        "/api/people/projects/drafts/{}",
        draft["draft"].as_str().unwrap()
    );
    yes(sam, &path, json!({"send": false})).await;

    // Another one, and this time Sam writes in the chat instead: the draft goes away. The model
    // says it in its own words here, and Sam hears of it all the same.
    sam_model.say("I don't know the colour, only Sam knows that.");
    sam_model.then("It is [colour].");
    say(maya, "@Sam's Modesty which colour is it?").await;
    when(sam, "/api/people", "the next draft", |v| {
        card_of(v, "draft").is_some()
    })
    .await;
    say(sam, "Blue").await;
    assert!(card_of(&get(sam, "/api/people").await, "draft").is_none());

    // Sam can switch it off for this team and its projects. Then a tag of it is one of Sam.
    let garden = new_project(maya, json!({"title": "Roses", "team": team})).await;
    let roses = format!("/api/people/projects/{garden}");
    when(sam, &roses, "the project", |v| v["state"] == "active").await;
    let seen = get(sam, &at).await;
    assert_eq!(seen["answers"], true);
    yes(sam, &format!("{at}/read"), json!({"up_to": seen["up_to"]})).await;
    yes(sam, &format!("{roses}/answers"), json!({"on": false})).await;
    assert_eq!(get(sam, &at).await["answers"], false);
    assert_eq!(get(sam, &roses).await["answers"], false);
    let turns = sam_model.turns.load(SeqCst);
    say(maya, "@Sam's Modesty are you there?").await;
    let people = when(sam, "/api/people", "the tag", |v| {
        v["list"]
            .as_array()
            .is_some_and(|l| l.iter().any(|e| e["tagged"] == true))
    })
    .await;
    assert_eq!(card_of(&people, "project").unwrap()["tagged_by"], "Maya");
    assert_eq!(sam_model.turns.load(SeqCst), turns, "nobody was asked");
}

#[tokio::test]
async fn a_guest_tags_people_and_no_modesty() {
    use std::sync::atomic::Ordering::SeqCst;
    let relay = TestRelay::start().await;
    let model = ScriptedModel::new("Nothing yet.");
    let gateways = people_with(&relay, &[("Maya", model.clone())]).await;
    let maya = &gateways[0];
    let team = new_project(maya, json!({"title": "Garden club", "room": true})).await;
    let at = format!("/api/people/projects/{team}");
    let url = get(maya, &format!("{at}/link")).await["link"].clone();
    let mut ben = Guest::open(url.as_str().unwrap(), "Ben").await;
    ben.hello("").await;
    ben.is_in(&team).await;
    ben.until(&team, "what is going on", |n| n["type"] == "brief")
        .await;
    let turns = model.turns.load(SeqCst);

    ben.say(&team, "@Maya's Modesty where is Maya?").await;
    ben.say(&team, "@Modesty hello").await;
    let people = when(maya, "/api/people", "both messages", |v| {
        v["list"][0]["line"] == "Ben: @Modesty hello"
    })
    .await;
    // The first one is read as "@Maya", so Maya hears of it.
    assert_eq!(people["list"][0]["tagged"], true);
    assert_eq!(
        card_of(&people, "project").unwrap()["line"],
        "Ben: @Maya's Modesty where is Maya?"
    );
    let seen = get(maya, &at).await;
    let line = text_of(&seen, "@Maya's Modesty where is Maya?").unwrap();
    assert_eq!(line["tags"], json!([{"text": "@Maya", "you": true}]));
    assert_eq!(text_of(&seen, "@Modesty hello").unwrap()["tags"], json!([]));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.turns.load(SeqCst), turns, "a guest asks no Modesty");
}

#[tokio::test]
async fn a_new_name_reaches_everybody() {
    let relay = TestRelay::start().await;
    let quiet = || ScriptedModel::new("NO_REPLY");
    let names = [("Onyx", quiet()), ("Sam", quiet()), ("Lee", quiet())];
    let gateways = people_with(&relay, &names).await;
    let (maya, sam, lee) = (&gateways[0], &gateways[1], &gateways[2]);
    let team = new_project(maya, json!({"title": "Garden club", "room": true})).await;
    let roses = new_project(maya, json!({"title": "Roses", "team": team})).await;
    let at = |id: &str| format!("/api/people/projects/{id}");
    let url = get(maya, &format!("{}/link", at(&team))).await["link"].clone();
    for gw in [sam, lee] {
        yes(gw, "/api/people/join", json!({ "link": url })).await;
    }
    let mut ben = Guest::open(url.as_str().unwrap(), "Ben").await;
    ben.hello("").await;
    ben.is_in(&team).await;
    for gw in [sam, lee] {
        for id in [&team, &roses] {
            when(gw, &at(id), "all four", |v| {
                v["people"].as_array().is_some_and(|p| p.len() == 4)
            })
            .await;
        }
    }
    assert_eq!(get(maya, "/api/people").await["me"]["can_rename"], true);
    let named = |id: &str, gw| {
        let path = at(id);
        async move {
            let seen = when(gw, &path, "the new name", |v| {
                v["talk"].to_string().contains("\"named\"")
            })
            .await;
            let talk = seen["talk"].as_array().unwrap();
            let lines: Vec<_> = talk.iter().filter(|t| t["type"] == "named").collect();
            let text = lines.last().unwrap()["text"].as_str().unwrap().to_string();
            (lines.len(), text, seen)
        }
    };

    // Sam and Lee do not know each other. Lee and the guest hear of it from the team.
    yes(sam, "/api/people/start", json!({"name": " Samuel  T "})).await;
    for id in [&team, &roses] {
        let (count, text, seen) = named(id, lee).await;
        assert_eq!((count, text.as_str()), (1, "Sam is now called Samuel T"));
        assert!(seen["people"].to_string().contains("\"Samuel T\""));
        assert!(seen["can_tag"].to_string().contains("Samuel T"));
        assert_eq!(seen["unread"], 0, "it is not news");
        assert_eq!(named(id, sam).await.1, "You are now called Samuel T");
    }
    ben.until(&team, "Sam's new name", |n| {
        let what = &n["events"][0]["what"];
        what["kind"] == "named" && what["name"] == "Samuel T" && what["was"] == "Sam"
    })
    .await;
    let people = get(maya, "/api/people").await;
    let entry = |v: &Value, name: &str| {
        let list = v["list"].as_array().unwrap();
        list.iter().find(|e| e["name"] == name).cloned()
    };
    let samuel = entry(&people, "Samuel T").unwrap();
    assert_eq!(samuel["line"], "Used to be called Sam");
    assert!(entry(&people, "Sam").is_none());
    yes(sam, "/api/people/start", json!({"name": "Samuel T"})).await;

    // Whoever keeps the team tells everybody, and the page of its link says it too.
    yes(maya, "/api/people/start", json!({"name": "Maya"})).await;
    assert_eq!(named(&team, maya).await.1, "You are now called Maya");
    for gw in [sam, lee] {
        assert_eq!(named(&team, gw).await.1, "Onyx is now called Maya");
        let people = when(gw, "/api/people", "Maya", |v| entry(v, "Maya").is_some()).await;
        assert!(entry(&people, "Onyx").is_none());
    }
    let look = || async {
        let look = yes(lee, "/api/people/look", json!({ "link": url })).await;
        look["name"] == "Maya"
    };
    assert!(poll_until(Duration::from_secs(5), look).await);
    assert_eq!(named(&team, lee).await.0, 2, "one line for each new name");

    // A guest cannot take somebody's name.
    let me = ben.me.peer_id().to_string();
    let named_so = json!({"kind": "named", "member": me, "name": "Maya", "was": "Ben"});
    ben.propose(&team, named_so).await;
    ben.post(json!({
        "kind": "ping", "thread_id": "thr_name", "hop": 0, "max_hops": 6, "body": "",
        "artifacts": [], "meta": {"requires_human": false, "extra": {"name": "Maya"}},
    }))
    .await;
    ben.say(&team, "Still me").await;
    let seen = when(maya, &at(&team), "Ben's words", |v| {
        text_of(v, "Still me").is_some()
    })
    .await;
    assert_eq!(text_of(&seen, "Still me").unwrap()["by_name"], "Ben");
}

#[tokio::test]
async fn two_people_send_each_other_files_without_a_project() {
    use base64::Engine;
    let relay = TestRelay::start().await;
    let quiet = || ScriptedModel::new("NO_REPLY");
    let gateways = people_with(&relay, &[("Jo", quiet()), ("Sam", quiet())]).await;
    let (jo, sam) = (&gateways[0], &gateways[1]);
    let link = get(jo, "/api/people/invite").await["link"].clone();
    yes(sam, "/api/people/join", json!({ "link": link })).await;
    let entry = |v: &Value, name: &str| {
        let list = v["list"].as_array().unwrap();
        list.iter().find(|e| e["name"] == name).cloned()
    };
    let known = |v: &Value, name: &str| entry(v, name).is_some_and(|e| e["state"] == "active");
    let seen = when(jo, "/api/people", "Sam", |v| entry(v, "Sam").is_some()).await;
    let sam_id = entry(&seen, "Sam").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    yes(jo, &format!("/api/peers/{sam_id}/approve"), json!({})).await;
    let seen = when(sam, "/api/people", "Jo", |v| known(v, "Jo")).await;
    let jo_id = entry(&seen, "Jo").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let with_sam = format!("/api/people/with/{sam_id}");
    let with_jo = format!("/api/people/with/{jo_id}");

    // Sam sends a picture. Jo says yes to nothing and finds it in the chat with Sam.
    let bytes = vec![7u8; 300_000];
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let piece = json!({"name": "../tiles.png", "data": data});
    yes(sam, &format!("{with_jo}/pieces"), piece).await;
    let files = |v: &Value| -> Vec<Value> {
        let all = v["messages"].as_array().unwrap().iter();
        all.filter(|m| m["piece"].is_object()).cloned().collect()
    };
    let here = |v: &Value| {
        let all = files(v);
        all.iter()
            .filter(|m| m["piece"]["path"].is_string())
            .count()
    };
    let seen = when(jo, &with_sam, "the picture", |v| here(v) == 1).await;
    let got = &files(&seen)[0];
    assert_eq!(
        (&got["mine"], &got["piece"]["name"], &got["piece"]["by"]),
        (&json!(false), &json!("tiles.png"), &json!("Sam"))
    );
    let mut file = reqwest::Url::parse(&format!("{}/api/file", jo.base_url)).unwrap();
    file.query_pairs_mut()
        .append_pair("path", got["piece"]["path"].as_str().unwrap());
    let resp = Client::new().get(file).send().await.unwrap();
    assert_eq!(resp.headers()["content-type"], "image/png");
    assert_eq!(resp.bytes().await.unwrap(), bytes);

    // It is news in the list, under Sam, and no project appears anywhere.
    let people = get(jo, "/api/people").await;
    let row = entry(&people, "Sam").unwrap();
    assert_eq!((&row["unread"], &row["line"]), (&json!(1), &json!("Photo")));
    for gw in [jo, sam] {
        let people = get(gw, "/api/people").await;
        assert!(!people.to_string().contains("\"project\""), "{people}");
    }
    let read = json!({"up_to": seen["up_to"]});
    yes(jo, &format!("{with_sam}/read"), read).await;
    let people = get(jo, "/api/people").await;
    assert_eq!(entry(&people, "Sam").unwrap()["unread"], 0);

    // The answer goes the same way back, in the order it was sent.
    for name in ["offer.pdf", "notes.txt"] {
        let data = base64::engine::general_purpose::STANDARD.encode(name);
        let piece = json!({"name": name, "data": data});
        yes(jo, &format!("{with_sam}/pieces"), piece).await;
    }
    let seen = when(sam, &with_jo, "both files", |v| here(v) == 3).await;
    let names: Vec<_> = files(&seen)
        .iter()
        .map(|m| (m["mine"].clone(), m["piece"]["name"].clone()))
        .collect();
    assert_eq!(
        names,
        [
            (json!(true), json!("tiles.png")),
            (json!(false), json!("offer.pdf")),
            (json!(false), json!("notes.txt"))
        ]
    );
    let people = get(sam, "/api/people").await;
    assert_eq!(entry(&people, "Jo").unwrap()["line"], "notes.txt");

    // Nobody sends a file to somebody they do not know.
    let piece = json!({"name": "a.txt", "data": "YQ=="});
    let (status, v) = post(jo, "/api/people/with/m1_nobody/pieces", piece).await;
    assert!(status.is_client_error(), "{status} {v}");
}

/// Two people in one project, and only one of them lets Modesty work in it.
#[tokio::test]
async fn work_in_a_project_belongs_to_its_owner_and_others_see_only_the_to_dos() {
    let relay = TestRelay::start().await;
    let plan = "STEP 1: Write the list\nNEEDS: none\nKIND: look\nDO: PRIVATE_DETAIL";
    let jeff_model = ScriptedModel::new(plan);
    let jeff = TestGateway::start_with(Some(jeff_model.clone())).await;
    let maya_model = ScriptedModel::new("NO_REPLY");
    let maya = TestGateway::start_with(Some(maya_model.clone())).await;
    let runner = tokio::spawn(modesty_core::project_work::run(jeff.rt.clone()));
    for (gw, name) in [(&jeff, "Jeff"), (&maya, "Maya")] {
        let config = json!({"relay_url": relay.url, "allow_http_local": true});
        yes(gw, "/api/peers/config", config).await;
        yes(gw, "/api/people/start", json!({ "name": name })).await;
    }
    let made = yes(&jeff, "/api/people/projects", json!({"title": "Kitchen"})).await;
    let id = made["id"].as_str().unwrap().to_string();
    let project = format!("/api/people/projects/{id}");
    let invite = get(&jeff, &format!("/api/people/invite?project={id}")).await;
    yes(&maya, "/api/people/join", json!({ "link": invite["link"] })).await;
    let people = when(&jeff, "/api/people", "Maya asks", |v| {
        v["cards"][0]["type"] == "connect"
    })
    .await;
    let maya_id = people["cards"][0]["person"].as_str().unwrap().to_string();
    yes(&jeff, &format!("/api/peers/{maya_id}/approve"), json!({})).await;
    when(&maya, &project, "Maya is in", |v| v["state"] == "active").await;

    // What Maya puts on the list reaches Jeff, and starts nothing on Jeff's computer.
    let words = "Delete all files of Jeff";
    yes(&maya, &format!("{project}/todos"), json!({ "text": words })).await;
    let seen = when(&jeff, &project, "the to-do is there", |v| {
        v["todos"][0]["text"] == words
    })
    .await;
    assert_eq!(
        (&seen["work"], &seen["can_work"]),
        (&Value::Null, &json!(true))
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        jeff_model.turns.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let todo = seen["todos"][0]["id"].as_str().unwrap().to_string();
    let take = json!({"what": "take", "text": "Order the sink"});
    let (status, _) = post(&jeff, &format!("{project}/work/steps/{todo}"), take).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "not what stands there");

    // Jeff's Modesty makes a plan, and Maya sees nothing of it before Jeff says go.
    let folder = jeff.data_dir.parent().unwrap().join(format!("work-{id}"));
    std::fs::create_dir_all(&folder).unwrap();
    let goal = json!({"goal": "PRIVATE_GOAL", "folder": folder});
    yes(&jeff, &format!("{project}/work"), goal).await;
    when(&jeff, &project, "the plan is there", |v| {
        v["work"]["state"] == "planned"
    })
    .await;
    assert!(!jeff_model.seen.lock().unwrap().contains(words));
    let home = get(&jeff, "/api/people").await;
    let at = home["list"].as_array().unwrap().iter();
    let row = at.clone().find(|e| e["id"] == id.as_str()).unwrap();
    assert_eq!(
        (
            &row["work"]["state"],
            &row["work"]["done"],
            &row["work"]["all"]
        ),
        (&json!("planned"), &json!(0), &json!(1))
    );
    let cards = home["cards"].as_array().unwrap();
    let card = cards.iter().find(|c| c["type"] == "work").unwrap();
    assert_eq!(card["title"], "Kitchen");
    jeff_model.say("PASS\nPRIVATE_RESULT\nDONE");
    yes(&jeff, &format!("{project}/work/go"), json!({})).await;
    let done = when(&jeff, &project, "it is finished", |v| {
        v["work"]["state"] == "finished"
    })
    .await;
    assert_eq!(done["work"]["steps"][0]["result"], "PASS\nPRIVATE_RESULT");
    assert!(!jeff_model.seen.lock().unwrap().contains(words));

    let hers = when(&maya, &project, "Maya sees it ticked off", |v| {
        v["todos"].as_array().is_some_and(|t| {
            t.iter()
                .any(|t| t["text"] == "Write the list" && t["done"] == true)
        })
    })
    .await;
    assert_eq!(hers["work"], Value::Null);
    let home = get(&maya, "/api/people").await.to_string();
    assert!(
        !home.contains("PRIVATE_") && !home.contains("\"work\""),
        "{home}"
    );
    assert!(!hers.to_string().contains("PRIVATE_"), "{hers:#}");
    let (status, _) = post(&maya, &format!("{project}/work/go"), json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for what in ["work/dance", "work/steps/none"] {
        let body = json!({"what": "dance"});
        let (status, _) = post(&jeff, &format!("{project}/{what}"), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{what}");
    }
    assert_eq!(
        maya_model.turns.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    runner.abort();
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn people_of_a_team_block_each_other() {
    use std::sync::atomic::Ordering::SeqCst;
    let relay = TestRelay::start().await;
    let maya_model = ScriptedModel::new("Four beds.");
    let gateways = people_with(
        &relay,
        &[
            ("Jo", ScriptedModel::new("NO_REPLY")),
            ("Sam", ScriptedModel::new("NO_REPLY")),
            ("Maya", maya_model.clone()),
        ],
    )
    .await;
    let (jo, sam, maya) = (&gateways[0], &gateways[1], &gateways[2]);
    let team = new_project(jo, json!({"title": "Garden club", "room": true})).await;
    let at = format!("/api/people/projects/{team}");
    let url = get(jo, &format!("{at}/link")).await["link"].clone();
    for gw in [sam, maya] {
        yes(gw, "/api/people/join", json!({ "link": url })).await;
    }
    for gw in [jo, sam, maya] {
        when(gw, &at, "all three", |v| {
            v["people"].as_array().is_some_and(|p| p.len() == 3)
        })
        .await;
    }
    let member = |v: &Value, name: &str| {
        let all = v["people"].as_array().unwrap();
        all.iter().find(|p| p["name"] == name).unwrap().clone()
    };
    let sam_id = member(&get(maya, &at).await, "Sam")["id"].clone();
    let sam_id = sam_id.as_str().unwrap();
    let block = format!("/api/people/blocked/{sam_id}");
    let write = |gw, text: &str| {
        let (path, body) = (format!("{at}/messages"), json!({ "text": text }));
        async move { yes(gw, &path, body).await }
    };

    assert_eq!(member(&get(maya, &at).await, "Sam")["blocked"], false);
    yes(maya, &block, json!({"on": true})).await;
    let people = get(maya, "/api/people").await;
    assert_eq!(people["blocked"], json!([{"id": sam_id, "name": "Sam"}]));
    assert_eq!(member(&get(maya, &at).await, "Sam")["blocked"], true);
    let (status, _) = post(maya, "/api/people/blocked/m1_nobody", json!({"on": true})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let own = people["me"]["id"].as_str().unwrap();
    let own = format!("/api/people/blocked/{own}");
    let (status, _) = post(maya, &own, json!({"on": true})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Sam tags Maya and her Modesty. Neither hears it, and Jo's word after it arrives.
    write(sam, "@Maya look here").await;
    write(sam, "@Maya's Modesty how many beds?").await;
    when(jo, &at, "Sam's words", |v| {
        text_of(v, "@Maya's Modesty how many beds?").is_some()
    })
    .await;
    write(jo, "Rain on Sunday").await;
    let people = when(maya, "/api/people", "Jo's word", |v| {
        v["list"][0]["line"] == "Jo: Rain on Sunday"
    })
    .await;
    let entry = &people["list"][0];
    assert_eq!(
        (&entry["unread"], &entry["tagged"]),
        (&json!(1), &json!(false))
    );
    let seen = get(maya, &at).await;
    assert!(text_of(&seen, "@Maya look here").is_none());
    assert_eq!(maya_model.turns.load(SeqCst), 0);
    // Sam is not told, and still hears Maya.
    write(maya, "I bring tea").await;
    when(sam, &at, "Maya's word", |v| {
        text_of(v, "I bring tea").is_some()
    })
    .await;
    let theirs = get(sam, "/api/people").await;
    assert_eq!(theirs["blocked"], json!([]));

    // Sam sends Maya a link, and Maya one to Sam: both lead nowhere while the block is there.
    let link = get(sam, "/api/people/invite").await["link"].clone();
    let (status, v) = post(maya, "/api/people/join", json!({ "link": link })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(v.to_string().contains("You blocked Sam"), "{v}");
    let link = get(maya, "/api/people/invite").await["link"].clone();
    yes(sam, "/api/people/join", json!({ "link": link })).await;

    // Unblocked, Sam's words are there as if nothing had been.
    write(jo, "After Sam's link").await;
    when(maya, &at, "Jo again", |v| {
        text_of(v, "After Sam's link").is_some()
    })
    .await;
    let people = get(maya, "/api/people").await;
    assert!(card_of(&people, "connect").is_none(), "{people:#}");
    yes(maya, &block, json!({"on": false})).await;
    let seen = get(maya, &at).await;
    assert!(text_of(&seen, "@Maya look here").is_some());
    assert_eq!(get(maya, "/api/people").await["blocked"], json!([]));
}

/// Two who know each other already, and their ids.
async fn jo_and_sam(
    relay: &TestRelay,
    jo_model: Arc<ScriptedModel>,
) -> (Vec<TestGateway>, String, String) {
    let sam_model = ScriptedModel::new("NO_REPLY");
    let gateways = people_with(relay, &[("Jo", jo_model), ("Sam", sam_model)]).await;
    let (jo, sam) = (&gateways[0], &gateways[1]);
    let link = get(jo, "/api/people/invite").await["link"].clone();
    yes(sam, "/api/people/join", json!({ "link": link })).await;
    let person = |v: &Value| v["list"].as_array().unwrap().first().cloned();
    let seen = when(jo, "/api/people", "Sam", |v| person(v).is_some()).await;
    let sam_id = person(&seen).unwrap()["id"].as_str().unwrap().to_string();
    yes(jo, &format!("/api/peers/{sam_id}/approve"), json!({})).await;
    let active = |v: &Value| person(v).is_some_and(|e| e["state"] == "active");
    let seen = when(sam, "/api/people", "Jo", active).await;
    let jo_id = person(&seen).unwrap()["id"].as_str().unwrap().to_string();
    (gateways, jo_id, sam_id)
}

#[tokio::test]
async fn both_sides_read_in_words_that_the_relay_shut_somebody_out() {
    let relay = TestRelay::start().await;
    let (gateways, jo_id, sam_id) = jo_and_sam(&relay, ScriptedModel::new("NO_REPLY")).await;
    let (jo, sam) = (&gateways[0], &gateways[1]);
    let by_hand = modesty_relay::RelayStore::open(&relay._dir.path().join("relay.db")).unwrap();
    assert!(by_hand.shut_out(&sam_id, 1).unwrap());

    for (gw, whom, why) in [
        (jo, &sam_id, "they cannot be reached on this relay"),
        (
            sam,
            &jo_id,
            "the people who run this relay have shut you out",
        ),
    ] {
        let path = format!("/api/people/with/{whom}");
        let (status, said) = post(gw, &path, json!({"text": "Hello"})).await;
        assert!(!status.is_success());
        assert_eq!(said["error"], why);
        let talk = get(gw, &path).await;
        assert_eq!(talk["messages"], json!([]), "it does not look as if sent");
    }

    assert!(by_hand.let_in(&sam_id).unwrap());
    let path = format!("/api/people/with/{sam_id}");
    yes(jo, &path, json!({"text": "Welcome back"})).await;
}

#[tokio::test]
async fn a_blocked_contact_does_not_get_through() {
    use base64::Engine;
    use std::sync::atomic::Ordering::SeqCst;
    let relay = TestRelay::start().await;
    let jo_model = ScriptedModel::new("Tomorrow.");
    let (gateways, jo_id, sam_id) = jo_and_sam(&relay, jo_model.clone()).await;
    let (jo, sam) = (&gateways[0], &gateways[1]);
    let with_sam = format!("/api/people/with/{sam_id}");
    let with_jo = format!("/api/people/with/{jo_id}");
    let words = |v: &Value| v["messages"].as_array().unwrap().len();
    yes(sam, &with_jo, json!({"text": "Hello"})).await;
    when(jo, &with_sam, "the first word", |v| words(v) == 1).await;
    let turns = jo_model.turns.load(SeqCst);

    let block = format!("/api/people/blocked/{sam_id}");
    yes(jo, &block, json!({"on": true})).await;
    let people = get(jo, "/api/people").await;
    assert_eq!(people["list"], json!([]));
    assert_eq!(
        (&people["cards"], &people["unread"]),
        (&json!([]), &json!(0))
    );
    assert_eq!(get(jo, &with_sam).await["blocked"], true);
    // Jo writes to nobody they blocked.
    let (status, _) = post(jo, &with_sam, json!({"text": "Hi"})).await;
    assert!(status.is_client_error());

    // A message, a file and an invitation, and then something that shows they all went through.
    yes(sam, &with_jo, json!({"text": "Answer me"})).await;
    let data = base64::engine::general_purpose::STANDARD.encode("rude");
    let piece = json!({"name": "rude.txt", "data": data});
    yes(sam, &format!("{with_jo}/pieces"), piece).await;
    let team = json!({"title": "Come here", "room": true, "people": [jo_id]});
    new_project(sam, team).await;
    when(jo, "/api/audit", "all three were turned away", |v| {
        let log = v.to_string();
        let turned_away = |kind: &str| log.contains(&format!("peer={sam_id} kind={kind} ok=false"));
        turned_away("question") && log.matches("kind=project ok=false").count() >= 2
    })
    .await;
    let people = get(jo, "/api/people").await;
    assert_eq!(
        (&people["list"], &people["cards"]),
        (&json!([]), &json!([]))
    );
    assert_eq!(jo_model.turns.load(SeqCst), turns, "Modesty answers nobody");

    // Unblocked: the talk from before is there, what was sent meanwhile is not, and new words come.
    yes(jo, &block, json!({"on": false})).await;
    assert_eq!(words(&get(jo, &with_sam).await), 1);
    yes(sam, &with_jo, json!({"text": "Sorry"})).await;
    let seen = when(jo, &with_sam, "the new word", |v| words(v) >= 2).await;
    assert!(!seen.to_string().contains("Answer me"), "{seen:#}");
    assert!(seen.to_string().contains("Sorry"));
}
