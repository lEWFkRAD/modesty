//! Integration test proving MOD-873 end-to-end phone pairing, header sanitization,
//! isolated `<data_dir>/tunnel/` storage, RPC, SSE chunked streaming, and offline safety
//! between `modesty-gateways` (`SelfHostedRelayTunnel`), `modesty-relay`, and a simulated
//! mobile peer matching `modesty-ios` wire format byte-for-byte.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::response::sse::{Event, Sse};
use axum::routing::get;
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine;
use futures_util::StreamExt;
use modesty_core::{
    ExtensionControlsConfig, ModestyConfig, ModestyRuntime, TunnelConfig, TunnelKind,
};
use modesty_gateways::tunnel::canonical_pair_v2_string;
use modesty_gateways::tunnel_relay::{tunnel_db_path, tunnel_identity_path};
use modesty_gateways::{build_router_with_state, AppState};
use modesty_peer::{
    decode_b64url, decode_verifying_key, generate_invite_token, open_envelope, seal_envelope,
    ContactCard, InnerPayload, MessageKind, OuterEnvelope, PayloadMeta, PeerIdentity,
    DEFAULT_MAX_HOPS, MAX_ENVELOPE_BYTES,
};
use modesty_relay::{build_router as build_relay_router, RelayConfig, RelayState};
use modesty_secrets::SecretVault;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::Signature;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcRequestWire {
    req_id: String,
    method: String,
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcResponseWire {
    req_id: String,
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcStreamChunkWire {
    req_id: String,
    seq: u64,
    #[serde(default)]
    data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcStreamEndWire {
    req_id: String,
    status: u16,
    #[serde(default)]
    error: Option<String>,
}

struct MockPhoneClient {
    identity: PeerIdentity,
    relay_base: String,
    relay_host: String,
    http: reqwest::Client,
    inbox_rx: mpsc::Receiver<(OuterEnvelope, usize)>,
    _stream_task: tokio::task::JoinHandle<()>,
}

impl MockPhoneClient {
    async fn connect(relay_base: String) -> Self {
        let identity = PeerIdentity::generate();
        let parsed = Url::parse(&relay_base).expect("valid relay base");
        let relay_host = parsed.host_str().expect("relay host").to_string();
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .expect("http client");

        let ch_resp: serde_json::Value = http
            .post(format!("{relay_base}/v1/auth/challenge"))
            .json(&serde_json::json!({
                "peer_id": identity.peer_id(),
                "ik": identity.id_pk_b64(),
            }))
            .send()
            .await
            .expect("challenge request")
            .json()
            .await
            .expect("challenge json");
        let nonce = ch_resp["nonce"].as_str().expect("nonce").to_string();
        let sig = identity.sign_relay_auth(&relay_host, &nonce);

        let sess_resp: serde_json::Value = http
            .post(format!("{relay_base}/v1/auth/session"))
            .json(&serde_json::json!({
                "peer_id": identity.peer_id(),
                "ik": identity.id_pk_b64(),
                "nonce": nonce,
                "sig": sig,
            }))
            .send()
            .await
            .expect("session request")
            .json()
            .await
            .expect("session json");
        let token = sess_resp["token"].as_str().expect("token").to_string();

        let (tx, rx) = mpsc::channel::<(OuterEnvelope, usize)>(64);
        let stream_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("sse client");
        let stream_url = format!("{relay_base}/v1/mailbox/stream");
        let ack_url = format!("{relay_base}/v1/mailbox/ack");
        let ack_client = http.clone();
        let tok_cl = token.clone();

        let stream_resp = stream_client
            .get(&stream_url)
            .bearer_auth(&token)
            .header("accept", "text/event-stream")
            .send()
            .await
            .expect("mailbox stream connect");
        assert!(stream_resp.status().is_success());

        let task = tokio::spawn(async move {
            let mut byte_stream = stream_resp.bytes_stream();
            let mut buf = Vec::new();
            while let Some(Ok(chunk)) = byte_stream.next().await {
                buf.extend_from_slice(&chunk);
                while let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
                    let block = String::from_utf8_lossy(&buf[..pos]).to_string();
                    buf.drain(..pos + 2);
                    let mut event_name = None;
                    let mut data_lines = Vec::new();
                    for line in block.lines() {
                        let l = line.trim_end_matches('\r');
                        if let Some(ev) = l.strip_prefix("event:") {
                            event_name = Some(ev.trim().to_string());
                        } else if let Some(d) = l.strip_prefix("data:") {
                            data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
                        }
                    }
                    if event_name.as_deref() == Some("envelope") {
                        let data_joined = data_lines.join("\n");
                        let raw_len = data_joined.len();
                        if let Ok(env) = serde_json::from_str::<OuterEnvelope>(&data_joined) {
                            let msg_id = env.msg_id.clone();
                            let _ = tx.send((env, raw_len)).await;
                            let _ = ack_client
                                .post(&ack_url)
                                .bearer_auth(&tok_cl)
                                .json(&serde_json::json!({ "msg_ids": [msg_id] }))
                                .send()
                                .await;
                        }
                    }
                }
            }
        });

        Self {
            identity,
            relay_base,
            relay_host,
            http,
            inbox_rx: rx,
            _stream_task: task,
        }
    }

    async fn post_envelope(&self, env: &OuterEnvelope) {
        let resp = self
            .http
            .post(format!("{}/v1/envelopes", self.relay_base))
            .json(env)
            .send()
            .await
            .expect("post envelope");
        assert!(
            resp.status().is_success(),
            "relay rejected envelope: {}",
            resp.status()
        );
    }

    async fn recv_open(&mut self, gw_ik: &str, timeout: Duration) -> Option<(InnerPayload, usize)> {
        let (env, raw_len) = tokio::time::timeout(timeout, self.inbox_rx.recv())
            .await
            .ok()??;
        let payload = open_envelope(&self.identity, gw_ik, &env).expect("valid gateway envelope");
        Some((payload, raw_len))
    }
}

async fn test_sse_route(
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let big_line = "X".repeat(220 * 1024);
    let events = vec![
        Ok(Event::default()
            .event("stream")
            .data(r#"{"event":"content_delta","text":"chunk-one"}"#)),
        Ok(Event::default().event("stream").data(big_line)),
        Ok(Event::default()
            .event("stream")
            .data(r#"{"event":"done","text":"finished"}"#)),
    ];
    Sse::new(futures_util::stream::iter(events))
}

async fn test_big_json_route() -> String {
    "{\"payload\":\"".to_string() + &"B".repeat(200 * 1024) + "\"}"
}

/// Held for the whole of each test in this file. `MODESTY_OFFLINE` applies to
/// the whole process, and a tunnel that starts while it is set never connects,
/// so the test that sets it must not run beside the one that needs a tunnel.
static OFFLINE_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn gateway_relay_tunnel_e2e_pairing_rpc_header_sanitization_and_sse() {
    let _env = OFFLINE_ENV_LOCK.lock().await;
    // 1. Start in-memory modesty-relay.
    let relay_cfg = RelayConfig {
        public_host: "127.0.0.1".to_string(),
        rate_limit_per_min: 600,
        mailbox_rate_limit_per_min: 600,
        ..RelayConfig::default()
    };
    let relay_state = Arc::new(RelayState::open_in_memory(relay_cfg).expect("relay state"));
    let relay_router = build_relay_router(relay_state);
    let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind relay");
    let relay_addr = relay_listener.local_addr().expect("relay addr");
    let relay_url = format!("http://{relay_addr}");
    let relay_srv = tokio::spawn(async move {
        let _ = axum::serve(
            relay_listener,
            relay_router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // 2. Configure gateway WITHOUT pairing_url and WITH peers_enabled = false.
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create data_dir");
    std::fs::write(
        data_dir.join("gateway_token"),
        "internal-secret-token-xyz\n",
    )
    .expect("write token");
    std::fs::write(data_dir.join("pairing_name"), "Studio GW\n").expect("write pairing_name");

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().into_owned(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        tunnel: TunnelConfig {
            provider: TunnelKind::SelfHostedRelay,
            relay_url: relay_url.clone(),
            public_url: None,
        },
        extension_controls: ExtensionControlsConfig {
            sites_enabled: true,
            peers_enabled: false,
            proactivity_enabled: true,
            ..ExtensionControlsConfig::default()
        },
        ..ModestyConfig::default()
    };

    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).expect("init runtime");
    let state = AppState::new(rt);
    let app = build_router_with_state(state.clone())
        .route("/_test/sse", get(test_sse_route))
        .route("/_test/big_json", get(test_big_json_route));

    let ep = state
        .tunnel
        .start(app.clone(), &data_dir)
        .await
        .expect("tunnel start");
    assert_eq!(ep.kind, TunnelKind::SelfHostedRelay);
    assert_eq!(ep.relay_url.as_deref(), Some(relay_url.as_str()));

    // Verify strict storage isolation from PeerWorkerRegistry.
    assert!(tunnel_identity_path(&data_dir).is_file());
    assert!(tunnel_db_path(&data_dir).is_file());
    assert!(!data_dir.join("peers").join("identity.key").exists());
    assert!(!data_dir.join("peers.db").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let id_mode = std::fs::metadata(tunnel_identity_path(&data_dir))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(id_mode, 0o600);
    }

    // Serve local HTTP gateway so we can fetch /api/pairing and /api/pairing.svg.
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gw");
    let gw_addr = gw_listener.local_addr().expect("gw addr");
    let gw_srv = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app).await;
    });
    let gw_http = reqwest::Client::new();
    let gw_base = format!("http://{gw_addr}");

    // Wait briefly until tunnel reports connected.
    for _ in 0..40 {
        if state.tunnel.health().await.connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        state.tunnel.health().await.connected,
        "relay tunnel should connect cleanly"
    );

    // 3. Fetch /api/pairing and /api/pairing.svg even with peers_enabled = false & no pairing_url.
    let pair_json: serde_json::Value = gw_http
        .get(format!("{gw_base}/api/pairing"))
        .send()
        .await
        .expect("GET /api/pairing")
        .json()
        .await
        .expect("pairing json");
    assert_eq!(pair_json["ok"], true);
    assert_eq!(pair_json["mode"], "relay");
    let payload_uri = pair_json["payload"].as_str().expect("payload uri");
    assert!(payload_uri.starts_with("modesty://pair?v=2&mode=relay&"));

    let svg_resp = gw_http
        .get(format!("{gw_base}/api/pairing.svg"))
        .send()
        .await
        .expect("GET /api/pairing.svg");
    assert_eq!(svg_resp.status(), reqwest::StatusCode::OK);
    let svg_text = svg_resp.text().await.expect("svg text");
    assert!(svg_text.contains("<svg"));

    // 4. Parse & verify signed v2 pairing URI offline (matching M4 client-core/Swift).
    let parsed = Url::parse(payload_uri).expect("parse v2 uri");
    let params: BTreeMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(params.get("v").map(String::as_str), Some("2"));
    assert_eq!(params.get("mode").map(String::as_str), Some("relay"));
    let gw_peer = params.get("peer").expect("peer");
    let gw_ik = params.get("ik").expect("ik");
    let gw_ek = params.get("ek").expect("ek");
    let inv = params.get("inv").expect("inv");
    let sig = params.get("sig").expect("sig");
    let name = params.get("name").expect("name");
    assert_eq!(name, "Studio GW");

    let canonical = canonical_pair_v2_string(gw_peer, name, &relay_url, gw_ik, gw_ek, inv);
    let vk = decode_verifying_key(gw_ik).expect("vk");
    let sig_bytes = decode_b64url(sig).expect("sig b64");
    let ecdsa_sig = Signature::from_slice(&sig_bytes).expect("ecdsa sig");
    vk.verify(canonical.as_bytes(), &ecdsa_sig)
        .expect("pairing v2 signature must verify");

    // 5. Unpaired rogue peer sending RpcRequest or bad inv Hello must be rejected.
    let mut rogue = MockPhoneClient::connect(relay_url.clone()).await;
    let rogue_rpc = RpcRequestWire {
        req_id: "rogue-1".to_string(),
        method: "GET".to_string(),
        path: "/api/sessions".to_string(),
        headers: BTreeMap::new(),
        body_b64: String::new(),
    };
    let rogue_payload = InnerPayload {
        kind: MessageKind::RpcRequest,
        thread_id: "rpc_rogue".to_string(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: serde_json::to_string(&rogue_rpc).unwrap(),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    let rogue_env = seal_envelope(&rogue.identity, gw_peer, gw_ek, &rogue_payload, 300).unwrap();
    rogue.post_envelope(&rogue_env).await;
    assert!(
        rogue
            .recv_open(gw_ik, Duration::from_millis(250))
            .await
            .is_none(),
        "unpaired peer RpcRequest must be rejected"
    );

    let rogue_card_inv = generate_invite_token();
    let rogue_card =
        ContactCard::create(&rogue.identity, "Rogue", &relay_url, &rogue_card_inv, true).unwrap();
    let bad_hello = InnerPayload::hello(&rogue_card, "invalid-invite-token-123");
    let bad_hello_env = seal_envelope(&rogue.identity, gw_peer, gw_ek, &bad_hello, 300).unwrap();
    rogue.post_envelope(&bad_hello_env).await;
    assert!(
        rogue
            .recv_open(gw_ik, Duration::from_millis(250))
            .await
            .is_none(),
        "Hello with invalid inv must be rejected"
    );

    // 6. Legitimate phone completes Hello -> HelloAck handshake using single-use `inv`.
    let mut phone = MockPhoneClient::connect(relay_url.clone()).await;
    assert_eq!(phone.relay_host, "127.0.0.1");
    let phone_card_inv = generate_invite_token();
    let phone_card = ContactCard::create(
        &phone.identity,
        "Customer iPhone",
        &relay_url,
        &phone_card_inv,
        true,
    )
    .unwrap();
    let hello = InnerPayload::hello(&phone_card, inv);
    let hello_env = seal_envelope(&phone.identity, gw_peer, gw_ek, &hello, 300).unwrap();
    phone.post_envelope(&hello_env).await;

    let (ack_payload, _) = phone
        .recv_open(gw_ik, Duration::from_secs(5))
        .await
        .expect("expected HelloAck");
    assert_eq!(ack_payload.kind, MessageKind::HelloAck);

    // Single-use inv replay by rogue must now fail.
    let replay_hello = InnerPayload::hello(&rogue_card, inv);
    let replay_env = seal_envelope(&rogue.identity, gw_peer, gw_ek, &replay_hello, 300).unwrap();
    rogue.post_envelope(&replay_env).await;
    assert!(
        rogue
            .recv_open(gw_ik, Duration::from_millis(250))
            .await
            .is_none(),
        "replayed single-use inv must be rejected"
    );

    // 7. Paired phone sends RPC with spoofed Host/Origin/Sec-Fetch-Site/X-Forwarded/Cookie headers.
    let mut spoofed_headers = BTreeMap::new();
    spoofed_headers.insert("Host".to_string(), "evil.attacker.com".to_string());
    spoofed_headers.insert(
        "Origin".to_string(),
        "https://evil.attacker.com".to_string(),
    );
    spoofed_headers.insert("Sec-Fetch-Site".to_string(), "cross-site".to_string());
    spoofed_headers.insert("X-Forwarded-For".to_string(), "1.2.3.4".to_string());
    spoofed_headers.insert("CF-Connecting-IP".to_string(), "5.6.7.8".to_string());
    spoofed_headers.insert("Cookie".to_string(), "modesty_session=wrong".to_string());

    let create_req = RpcRequestWire {
        req_id: "rpc-create-1".to_string(),
        method: "POST".to_string(),
        path: "/api/sessions".to_string(),
        headers: spoofed_headers.clone(),
        body_b64: B64_STD.encode(br#"{"origin":"ios"}"#),
    };
    let create_payload = InnerPayload {
        kind: MessageKind::RpcRequest,
        thread_id: "rpc_create_1".to_string(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: serde_json::to_string(&create_req).unwrap(),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    let create_env = seal_envelope(&phone.identity, gw_peer, gw_ek, &create_payload, 300).unwrap();
    phone.post_envelope(&create_env).await;

    let (create_resp_payload, _) = phone
        .recv_open(gw_ik, Duration::from_secs(5))
        .await
        .expect("expected POST /api/sessions RpcResponse");
    assert_eq!(create_resp_payload.kind, MessageKind::RpcResponse);
    let create_resp: RpcResponseWire = serde_json::from_str(&create_resp_payload.body).unwrap();
    assert_eq!(create_resp.req_id, "rpc-create-1");
    assert_eq!(create_resp.status, 200);
    let created_json: serde_json::Value =
        serde_json::from_slice(&B64_STD.decode(&create_resp.body_b64).unwrap()).unwrap();
    let created_sid = created_json["id"].as_str().expect("session id");
    assert!(!created_sid.is_empty());

    // 8. GET /api/sessions returns the created session.
    let list_req = RpcRequestWire {
        req_id: "rpc-list-1".to_string(),
        method: "GET".to_string(),
        path: "/api/sessions".to_string(),
        headers: spoofed_headers,
        body_b64: String::new(),
    };
    let list_payload = InnerPayload {
        kind: MessageKind::RpcRequest,
        thread_id: "rpc_list_1".to_string(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: serde_json::to_string(&list_req).unwrap(),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    let list_env = seal_envelope(&phone.identity, gw_peer, gw_ek, &list_payload, 300).unwrap();
    phone.post_envelope(&list_env).await;

    let (list_resp_payload, _) = phone
        .recv_open(gw_ik, Duration::from_secs(5))
        .await
        .expect("expected GET /api/sessions RpcResponse");
    assert_eq!(list_resp_payload.kind, MessageKind::RpcResponse);
    let list_resp: RpcResponseWire = serde_json::from_str(&list_resp_payload.body).unwrap();
    assert_eq!(list_resp.status, 200);
    let list_body = String::from_utf8(B64_STD.decode(&list_resp.body_b64).unwrap()).unwrap();
    assert!(list_body.contains(created_sid));

    // 9. SSE streaming with > 160 KiB event -> split into <= 160 KiB RpcStreamChunk frames
    //    with sealed OuterEnvelope size < MAX_ENVELOPE_BYTES (256 KiB) + RpcStreamEnd.
    let sse_req = RpcRequestWire {
        req_id: "rpc-sse-1".to_string(),
        method: "GET".to_string(),
        path: "/_test/sse".to_string(),
        headers: BTreeMap::from([("accept".to_string(), "text/event-stream".to_string())]),
        body_b64: String::new(),
    };
    let sse_payload = InnerPayload {
        kind: MessageKind::RpcRequest,
        thread_id: "rpc_sse_1".to_string(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: serde_json::to_string(&sse_req).unwrap(),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    let sse_env = seal_envelope(&phone.identity, gw_peer, gw_ek, &sse_payload, 300).unwrap();
    phone.post_envelope(&sse_env).await;

    let mut collected_sse = String::new();
    let mut expected_seq = 0u64;
    let mut saw_end = false;

    for _ in 0..32 {
        let (msg, raw_env_len) = phone
            .recv_open(gw_ik, Duration::from_secs(5))
            .await
            .expect("expected SSE chunk or end");
        assert!(
            raw_env_len <= MAX_ENVELOPE_BYTES,
            "sealed envelope exceeded 256 KiB cap: {raw_env_len}"
        );
        match msg.kind {
            MessageKind::RpcStreamChunk => {
                let chunk: RpcStreamChunkWire = serde_json::from_str(&msg.body).unwrap();
                assert_eq!(chunk.req_id, "rpc-sse-1");
                assert_eq!(chunk.seq, expected_seq);
                assert!(
                    chunk.data.len() <= 160 * 1024,
                    "chunk payload exceeded 160 KiB: {}",
                    chunk.data.len()
                );
                expected_seq += 1;
                collected_sse.push_str(&chunk.data);
            }
            MessageKind::RpcStreamEnd => {
                let end: RpcStreamEndWire = serde_json::from_str(&msg.body).unwrap();
                assert_eq!(end.req_id, "rpc-sse-1");
                assert_eq!(end.status, 200);
                assert_eq!(end.error, None);
                saw_end = true;
                break;
            }
            other => panic!("unexpected SSE response kind: {other:?}"),
        }
    }
    assert!(saw_end, "expected RpcStreamEnd");
    assert!(
        expected_seq >= 2,
        "220 KiB SSE payload should span >= 2 chunks"
    );
    assert!(collected_sse.contains("chunk-one"));
    assert!(collected_sse.contains(&"X".repeat(220 * 1024)));
    assert!(collected_sse.contains("finished"));

    // 10. Large non-SSE response (> 160 KiB) chunks cleanly under MAX_ENVELOPE_BYTES.
    let big_req = RpcRequestWire {
        req_id: "rpc-big-1".to_string(),
        method: "GET".to_string(),
        path: "/_test/big_json".to_string(),
        headers: BTreeMap::new(),
        body_b64: String::new(),
    };
    let big_payload = InnerPayload {
        kind: MessageKind::RpcRequest,
        thread_id: "rpc_big_1".to_string(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: serde_json::to_string(&big_req).unwrap(),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    let big_env = seal_envelope(&phone.identity, gw_peer, gw_ek, &big_payload, 300).unwrap();
    phone.post_envelope(&big_env).await;

    let mut collected_big = String::new();
    let mut big_seq = 0u64;
    let mut saw_big_end = false;
    for _ in 0..16 {
        let (msg, raw_len) = phone
            .recv_open(gw_ik, Duration::from_secs(5))
            .await
            .expect("expected big json chunk or end");
        assert!(raw_len <= MAX_ENVELOPE_BYTES);
        match msg.kind {
            MessageKind::RpcStreamChunk => {
                let chunk: RpcStreamChunkWire = serde_json::from_str(&msg.body).unwrap();
                assert_eq!(chunk.req_id, "rpc-big-1");
                assert_eq!(chunk.seq, big_seq);
                assert!(chunk.data.len() <= 160 * 1024);
                big_seq += 1;
                collected_big.push_str(&chunk.data);
            }
            MessageKind::RpcStreamEnd => {
                let end: RpcStreamEndWire = serde_json::from_str(&msg.body).unwrap();
                assert_eq!(end.req_id, "rpc-big-1");
                assert_eq!(end.status, 200);
                assert_eq!(end.error, None);
                saw_big_end = true;
                break;
            }
            other => panic!("unexpected big response kind: {other:?}"),
        }
    }
    assert!(saw_big_end);
    assert!(big_seq >= 2);
    assert!(collected_big.contains(&"B".repeat(200 * 1024)));

    state.tunnel.stop().await.expect("tunnel stop");
    gw_srv.abort();
    relay_srv.abort();
}

#[tokio::test]
async fn gateway_starts_cleanly_when_relay_unreachable_or_offline() {
    let _env = OFFLINE_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create data_dir");

    // Bind and immediately drop a TCP listener to obtain an unused local port.
    let dead_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        l.local_addr().expect("addr").port()
    };

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().into_owned(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        tunnel: TunnelConfig {
            provider: TunnelKind::SelfHostedRelay,
            relay_url: format!("http://127.0.0.1:{dead_port}"),
            public_url: None,
        },
        ..ModestyConfig::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).expect("init");
    let state = AppState::new(rt);
    let app = build_router_with_state(state.clone());

    // Starting tunnel against unreachable relay must return Ok immediately without failing boot.
    let ep = tokio::time::timeout(
        Duration::from_secs(2),
        state.tunnel.start(app.clone(), &data_dir),
    )
    .await
    .expect("tunnel start must not block")
    .expect("tunnel start must succeed when relay unreachable");
    assert_eq!(ep.kind, TunnelKind::SelfHostedRelay);

    // Pairing endpoint still works locally even when relay is unreachable.
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gw");
    let gw_addr = gw_listener.local_addr().expect("gw addr");
    let gw_srv = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app).await;
    });
    let pair_resp = reqwest::get(format!("http://{gw_addr}/api/pairing"))
        .await
        .expect("GET /api/pairing");
    assert_eq!(pair_resp.status(), reqwest::StatusCode::OK);

    // Also verify MODESTY_OFFLINE=1 cleanly defers outbound connections without error.
    std::env::set_var("MODESTY_OFFLINE", "1");
    let offline_ep = state
        .tunnel
        .start(build_router_with_state(state.clone()), &data_dir)
        .await
        .expect("MODESTY_OFFLINE=1 must not fail tunnel startup");
    assert_eq!(offline_ep.kind, TunnelKind::SelfHostedRelay);
    let st = state.tunnel.health().await;
    assert!(st.offline);
    assert!(!st.running);
    std::env::remove_var("MODESTY_OFFLINE");

    state.tunnel.stop().await.expect("stop");
    gw_srv.abort();
}
