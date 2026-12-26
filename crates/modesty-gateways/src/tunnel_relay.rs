//! Zero-dependency self-hosted relay tunnel (`TunnelKind::SelfHostedRelay`) for MOD-873.
//!
//! Strictly isolated from `PeerWorkerRegistry`:
//! - Uses `<data_dir>/tunnel/identity.key` (`0600`) and `<data_dir>/tunnel/paired_devices.db`.
//! - Never reads or modifies `<data_dir>/peers/identity.key` or `<data_dir>/peers.db`.
//! - Continues serving phone pairing even when `extension_controls.peers_enabled = false`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, Uri};
use base64::engine::general_purpose::{
    STANDARD as B64_STD, STANDARD_NO_PAD as B64_STD_NO_PAD, URL_SAFE as B64_URL,
    URL_SAFE_NO_PAD as B64_URL_NO_PAD,
};
use base64::Engine;
use chrono::Utc;
use futures_util::StreamExt;
use modesty_core::peers::{
    peer_http_client, peer_sse_client, relay_post_envelope, validate_and_resolve_relay_url,
    RelayRejection,
};
use modesty_peer::{
    encode_b64url, open_envelope, open_hello_envelope, seal_envelope, validate_relay_url,
    InnerPayload, MessageKind, OuterEnvelope, PayloadMeta, PeerContact, PeerError, PeerIdentity,
    PeerStatus, PeerStore, TrustTier, DEFAULT_MAX_HOPS,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex as TokioMutex, RwLock};
use tokio::task::JoinHandle;
use tower::ServiceExt;
use tracing::{debug, info, warn};
use url::{Host, Url};

use crate::auth::load_gateway_token;
use crate::peers_worker::relay_authenticate;
use crate::tunnel::{
    canonical_pair_v2_string, is_offline_env, BoxFuture, GatewayTunnelProvider, TunnelEndpoint,
    TunnelKind, TunnelStatus,
};
use crate::web::pct_encode;

const PAIRING_INVITE_TTL_SECS: i64 = 86_400;
const DEFAULT_RPC_TTL_SECS: u32 = 300;
const SSE_INITIAL_BACKOFF_SECS: u64 = 1;
const SSE_MAX_BACKOFF_SECS: u64 = 30;
const SSE_MAX_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const MAX_RPC_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_RPC_RESPONSE_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Raw byte threshold for single `RpcResponse` envelopes so base64 + AEAD + JSON
/// stays comfortably under `MAX_ENVELOPE_BYTES = 256 KiB`.
const MAX_RPC_RESPONSE_RAW_BYTES: usize = 128 * 1024;
/// Maximum UTF-8 bytes per `RpcStreamChunk` payload (<= 160 KiB, ensuring sealed
/// `OuterEnvelope` remains under `MAX_ENVELOPE_BYTES = 256 KiB`).
const MAX_RPC_STREAM_CHUNK_BYTES: usize = 112 * 1024;
const SSE_CHUNK_COALESCE_WINDOW: Duration = Duration::from_millis(15);
/// The relay counts every envelope this gateway posts against one per-minute
/// budget for its IP address. A streamed answer sends its first envelopes as
/// fast as the text arrives, then at most one per `STREAM_ENVELOPE_GAP`, so a
/// long answer leaves room for the other traffic of the same gateway.
const STREAM_UNPACED_ENVELOPES: u64 = 50;
const STREAM_ENVELOPE_GAP: Duration = Duration::from_millis(200);
/// How long one envelope waits for the relay's rate limit to let it through.
/// The relay counts over 60 seconds, so room normally opens within that time.
const RELAY_ROOM_MAX_WAIT: Duration = Duration::from_secs(90);
const RELAY_ROOM_FIRST_PAUSE: Duration = Duration::from_millis(500);
const RELAY_ROOM_MAX_PAUSE: Duration = Duration::from_secs(4);
/// Unsent stream text held in memory while the relay makes us wait.
const MAX_UNSENT_STREAM_BYTES: usize = 4 * 1024 * 1024;

/// Signed pairing offer returned by [`SelfHostedRelayTunnel::mint_pairing_uri`].
#[derive(Debug, Clone)]
pub struct RelayPairingOffer {
    pub relay_url: String,
    pub peer_id: String,
    pub ik: String,
    pub ek: String,
    pub inv: String,
    pub sig: String,
    pub name: String,
    pub uri: String,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcRequestChunkWire {
    req_id: String,
    seq: u64,
    #[serde(default)]
    data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcRequestEndWire {
    req_id: String,
    chunks: u64,
    #[serde(default)]
    sha256: String,
}

/// Largest reassembled RPC request payload (the serialized `RpcRequestWire`
/// JSON). The decoded request-body cap (`MAX_RPC_REQUEST_BODY_BYTES`) still
/// applies after dispatch; this bounds the reassembly buffer itself.
const MAX_REASSEMBLED_REQUEST_BYTES: usize = 48 * 1024 * 1024;
/// How long a partial chunked request is kept waiting for its remaining
/// chunks before it is dropped.
const RPC_REQUEST_PARTIAL_TTL_SECS: u64 = 180;
/// Concurrent partial requests kept per sender peer.
const MAX_PARTIAL_REQUESTS_PER_SENDER: usize = 4;
/// Concurrent partial requests kept across all senders.
const MAX_PARTIAL_REQUESTS_GLOBAL: usize = 64;

struct PartialRpcRequest {
    chunks: BTreeMap<u64, String>,
    total_bytes: usize,
    first_seen: std::time::Instant,
}

/// Reassembles chunked RPC requests (`MessageKind::RpcRequestChunk` /
/// `RpcRequestEnd`) from clients whose serialized request exceeds one relay
/// envelope. Mirrors the response-side `RpcStreamChunk` framing: chunks are
/// sequence-numbered slices of the request JSON, and an end frame carrying
/// the chunk count and a SHA-256 of the full payload completes the request.
#[derive(Default)]
struct RpcRequestReassembler {
    partials: std::sync::Mutex<std::collections::HashMap<(String, String), PartialRpcRequest>>,
}

impl RpcRequestReassembler {
    fn evict_stale(map: &mut std::collections::HashMap<(String, String), PartialRpcRequest>) {
        let now = std::time::Instant::now();
        map.retain(|_, p| {
            now.duration_since(p.first_seen).as_secs() <= RPC_REQUEST_PARTIAL_TTL_SECS
        });
    }

    /// Store one chunk. `Err` carries a client-facing message for abuse or
    /// corruption (oversize, too many partials, conflicting chunk).
    fn add_chunk(&self, sender: &str, wire: &RpcRequestChunkWire) -> Result<(), String> {
        if wire.data.len() > modesty_peer::MAX_ENVELOPE_BYTES {
            return Err("request chunk exceeds envelope limit".to_string());
        }
        let mut map = self.partials.lock().unwrap_or_else(|p| p.into_inner());
        Self::evict_stale(&mut map);
        let key = (sender.to_string(), wire.req_id.clone());
        if !map.contains_key(&key) {
            let per_sender = map.keys().filter(|(s, _)| s == sender).count();
            if per_sender >= MAX_PARTIAL_REQUESTS_PER_SENDER
                || map.len() >= MAX_PARTIAL_REQUESTS_GLOBAL
            {
                return Err("too many partial requests in flight".to_string());
            }
        }
        let entry = map.entry(key.clone()).or_insert_with(|| PartialRpcRequest {
            chunks: BTreeMap::new(),
            total_bytes: 0,
            first_seen: std::time::Instant::now(),
        });
        if let Some(prev) = entry.chunks.get(&wire.seq) {
            if prev == &wire.data {
                return Ok(()); // duplicate delivery of the same chunk
            }
            return Err("conflicting chunk for sequence number".to_string());
        }
        entry.total_bytes += wire.data.len();
        if entry.total_bytes > MAX_REASSEMBLED_REQUEST_BYTES {
            map.remove(&key);
            return Err("reassembled request exceeds size limit".to_string());
        }
        entry.chunks.insert(wire.seq, wire.data.clone());
        Ok(())
    }

    /// Complete a chunked request: verify the chunk count and the SHA-256 of
    /// the concatenated payload, then parse it. The partial is consumed
    /// either way, so a failed request never lingers.
    fn finish(&self, sender: &str, end: &RpcRequestEndWire) -> Result<RpcRequestWire, String> {
        let mut map = self.partials.lock().unwrap_or_else(|p| p.into_inner());
        Self::evict_stale(&mut map);
        let partial = map
            .remove(&(sender.to_string(), end.req_id.clone()))
            .ok_or_else(|| "no partial request for end frame".to_string())?;
        if partial.chunks.len() as u64 != end.chunks {
            return Err(format!(
                "chunk count mismatch: got {}, expected {}",
                partial.chunks.len(),
                end.chunks
            ));
        }
        let mut body = String::with_capacity(partial.total_bytes);
        for i in 0..end.chunks {
            let part = partial
                .chunks
                .get(&i)
                .ok_or_else(|| format!("missing chunk {i}"))?;
            body.push_str(part);
        }
        if !end.sha256.is_empty() {
            use sha2::Digest;
            let digest = sha2::Sha256::digest(body.as_bytes());
            let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            if !hex.eq_ignore_ascii_case(&end.sha256) {
                return Err("reassembled request hash mismatch".to_string());
            }
        }
        let wire: RpcRequestWire =
            serde_json::from_str(&body).map_err(|e| format!("bad reassembled RpcRequest: {e}"))?;
        if wire.req_id != end.req_id {
            return Err("reassembled request id mismatch".to_string());
        }
        Ok(wire)
    }
}

pub fn tunnel_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tunnel")
}

pub fn tunnel_identity_path(data_dir: &Path) -> PathBuf {
    tunnel_dir(data_dir).join("identity.key")
}

pub fn tunnel_db_path(data_dir: &Path) -> PathBuf {
    tunnel_dir(data_dir).join("paired_devices.db")
}

fn should_allow_http_local(relay_url: &str) -> bool {
    for var in [
        "MODESTY_TUNNEL_ALLOW_HTTP_LOCAL",
        "MODESTY_PEER_ALLOW_HTTP_LOCAL",
    ] {
        if let Ok(val) = std::env::var(var) {
            if matches!(
                val.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            ) {
                return true;
            }
        }
    }
    let Ok(parsed) = Url::parse(relay_url.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" {
        return false;
    }
    match parsed.host() {
        Some(Host::Domain(d)) => {
            let lower = d.to_ascii_lowercase();
            let h = lower.trim_end_matches('.');
            h == "localhost" || h.ends_with(".localhost")
        }
        Some(Host::Ipv4(v4)) => v4.is_loopback(),
        Some(Host::Ipv6(v6)) => v6.is_loopback(),
        None => false,
    }
}

/// Opens the isolated tunnel identity and `paired_devices.db` under `<data_dir>/tunnel/`.
pub fn open_tunnel_identity_and_store(data_dir: &Path) -> Result<(PeerIdentity, PeerStore)> {
    let dir = tunnel_dir(data_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create tunnel dir {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(&dir, perms)
            .with_context(|| format!("failed to set 0700 on {}", dir.display()))?;
    }

    let id_path = tunnel_identity_path(data_dir);
    let identity = PeerIdentity::load_or_create(&id_path)
        .map_err(|e| anyhow!("failed to initialize tunnel identity: {e}"))?;

    let db_path = tunnel_db_path(data_dir);
    let store = PeerStore::open(&db_path)
        .map_err(|e| anyhow!("failed to open {}: {e}", db_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&db_path, perms)
            .with_context(|| format!("failed to set 0600 on {}", db_path.display()))?;
    }

    Ok((identity, store))
}

struct ActiveWorker {
    shutdown_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

/// Self-hosted `modesty-relay` gateway tunnel provider (`TunnelKind::SelfHostedRelay`).
pub struct SelfHostedRelayTunnel {
    relay_url: String,
    public_url: Option<String>,
    status: Arc<RwLock<TunnelStatus>>,
    worker: TokioMutex<Option<ActiveWorker>>,
}

impl SelfHostedRelayTunnel {
    pub fn new(relay_url: String, public_url: Option<String>) -> Self {
        let cleaned_relay = relay_url.trim().trim_end_matches('/').to_string();
        let cleaned_public = public_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        Self {
            relay_url: cleaned_relay.clone(),
            public_url: cleaned_public.clone(),
            status: Arc::new(RwLock::new(TunnelStatus {
                kind: TunnelKind::SelfHostedRelay,
                relay_url: Some(cleaned_relay),
                public_url: cleaned_public,
                ..TunnelStatus::default()
            })),
            worker: TokioMutex::new(None),
        }
    }

    /// Mints a single-use invite token in `<data_dir>/tunnel/paired_devices.db`
    /// and returns a signed `modesty://pair?v=2&mode=relay...` URI.
    pub fn mint_pairing_uri(
        &self,
        data_dir: &Path,
        display_name: &str,
        optional_direct_url: Option<&str>,
        optional_direct_token: Option<&str>,
    ) -> Result<RelayPairingOffer> {
        let allow_http_local = should_allow_http_local(&self.relay_url);
        let normalized_relay = validate_relay_url(&self.relay_url, allow_http_local)
            .map_err(|e| anyhow!("invalid tunnel relay URL: {e}"))?;
        let (identity, store) = open_tunnel_identity_and_store(data_dir)?;

        let clean_name = {
            let trimmed: String = display_name
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(48)
                .collect();
            if trimmed.is_empty() {
                "Modesty".to_string()
            } else {
                trimmed
            }
        };

        let inv = store
            .create_invite(
                "mobile-pairing",
                TrustTier::Collaborate,
                PAIRING_INVITE_TTL_SECS,
            )
            .map_err(|e| anyhow!("failed to store pairing invite token: {e}"))?;

        let peer_id = identity.peer_id().to_string();
        let ik = identity.id_pk_b64();
        let ek = identity.enc_pk_b64();
        let canonical =
            canonical_pair_v2_string(&peer_id, &clean_name, &normalized_relay, &ik, &ek, &inv);
        let sig = encode_b64url(&identity.sign_bytes(canonical.as_bytes()));

        let mut uri = format!(
            "modesty://pair?v=2&mode=relay&relay={}&peer={}&ik={}&ek={}&inv={}&sig={}&name={}",
            pct_encode(&normalized_relay),
            pct_encode(&peer_id),
            pct_encode(&ik),
            pct_encode(&ek),
            pct_encode(&inv),
            pct_encode(&sig),
            pct_encode(&clean_name),
        );
        if let Some(d_url) = optional_direct_url.map(str::trim).filter(|s| !s.is_empty()) {
            uri.push_str("&url=");
            uri.push_str(&pct_encode(d_url.trim_end_matches('/')));
            if let Some(d_tok) = optional_direct_token
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                uri.push_str("&token=");
                uri.push_str(&pct_encode(d_tok));
            }
        }

        Ok(RelayPairingOffer {
            relay_url: normalized_relay,
            peer_id,
            ik,
            ek,
            inv,
            sig,
            name: clean_name,
            uri,
        })
    }
}

impl Drop for SelfHostedRelayTunnel {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.worker.try_lock() {
            if let Some(active) = guard.take() {
                let _ = active.shutdown_tx.send(true);
                active.handle.abort();
            }
        }
    }
}

impl GatewayTunnelProvider for SelfHostedRelayTunnel {
    fn kind(&self) -> TunnelKind {
        TunnelKind::SelfHostedRelay
    }

    fn start<'a>(
        &'a self,
        router: axum::Router,
        data_dir: &'a Path,
    ) -> BoxFuture<'a, Result<TunnelEndpoint>> {
        Box::pin(async move {
            self.stop().await?;

            let allow_http_local = should_allow_http_local(&self.relay_url);
            let normalized_relay = validate_relay_url(&self.relay_url, allow_http_local)
                .map_err(|e| anyhow!("invalid tunnel relay URL: {e}"))?;
            let (identity, _store) = open_tunnel_identity_and_store(data_dir)?;

            let endpoint = TunnelEndpoint {
                kind: TunnelKind::SelfHostedRelay,
                public_url: self.public_url.clone(),
                relay_url: Some(normalized_relay.clone()),
                peer_id: Some(identity.peer_id().to_string()),
                ik: Some(identity.id_pk_b64()),
                ek: Some(identity.enc_pk_b64()),
            };

            let offline = is_offline_env();
            if offline {
                let mut st = self.status.write().await;
                st.running = false;
                st.connected = false;
                st.offline = true;
                st.relay_url = Some(normalized_relay);
                st.public_url = self.public_url.clone();
                st.peer_id = Some(identity.peer_id().to_string());
                st.last_error = None;
                return Ok(endpoint);
            }

            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let status_arc = Arc::clone(&self.status);
            let data_dir_owned = data_dir.to_path_buf();
            let relay_for_task = normalized_relay.clone();
            let public_for_status = self.public_url.clone();

            {
                let mut st = status_arc.write().await;
                st.running = true;
                st.connected = false;
                st.offline = false;
                st.relay_url = Some(normalized_relay);
                st.public_url = public_for_status;
                st.peer_id = Some(identity.peer_id().to_string());
                st.last_error = None;
            }

            let handle = tokio::spawn(async move {
                run_tunnel_loop(
                    router,
                    data_dir_owned,
                    relay_for_task,
                    allow_http_local,
                    shutdown_rx,
                    status_arc,
                )
                .await;
            });

            *self.worker.lock().await = Some(ActiveWorker {
                shutdown_tx,
                handle,
            });

            Ok(endpoint)
        })
    }

    fn stop<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let active = self.worker.lock().await.take();
            if let Some(slot) = active {
                let _ = slot.shutdown_tx.send(true);
                slot.handle.abort();
            }
            let mut st = self.status.write().await;
            st.running = false;
            st.connected = false;
            Ok(())
        })
    }

    fn health<'a>(&'a self) -> BoxFuture<'a, TunnelStatus> {
        Box::pin(async move { self.status.read().await.clone() })
    }
}

// ---------------------------------------------------------------------------
// Background SSE Tunnel Worker
// ---------------------------------------------------------------------------

enum TunnelInboundAction {
    Ignore,
    SendEnvelope(OuterEnvelope),
    DispatchRpc {
        contact_peer_id: String,
        contact_ek: String,
        req: RpcRequestWire,
    },
    DispatchRpcError {
        contact_peer_id: String,
        contact_ek: String,
        req_id: String,
        status: u16,
        message: String,
    },
}

enum ProcessError {
    Permanent(anyhow::Error),
    Transient(anyhow::Error),
}

fn classify_peer_err(e: PeerError) -> ProcessError {
    match e {
        PeerError::Store(_) | PeerError::Io(_) => ProcessError::Transient(anyhow!(e)),
        other => ProcessError::Permanent(anyhow!(other)),
    }
}

fn extract_rpc_json_value(payload: &InnerPayload) -> Result<serde_json::Value> {
    let trimmed = payload.body.trim();
    if !trimmed.is_empty() {
        return serde_json::from_str(trimmed).context("invalid RPC JSON body");
    }
    if let Some(extra) = &payload.meta.extra {
        return Ok(extra.clone());
    }
    Err(anyhow!("RPC payload missing JSON body"))
}

fn process_tunnel_envelope_sync(
    identity: &PeerIdentity,
    store: &PeerStore,
    base_relay_url: &str,
    allow_http_local: bool,
    env: &OuterEnvelope,
    reassembler: &RpcRequestReassembler,
) -> std::result::Result<TunnelInboundAction, ProcessError> {
    if env.to != identity.peer_id() {
        return Err(ProcessError::Permanent(anyhow!(
            "tunnel envelope recipient mismatch"
        )));
    }
    env.validate_basic().map_err(classify_peer_err)?;
    let now = Utc::now().timestamp();
    env.validate_timestamp(now, true)
        .map_err(classify_peer_err)?;

    if store.is_msg_seen(&env.msg_id).map_err(classify_peer_err)? {
        return Ok(TunnelInboundAction::Ignore);
    }

    let contact_opt = store.get_contact(&env.from).map_err(classify_peer_err)?;
    let action = match contact_opt {
        None => {
            if !store.has_active_invite().map_err(classify_peer_err)? {
                return Ok(TunnelInboundAction::Ignore);
            }
            let (payload, card) = open_hello_envelope(identity, env, allow_http_local, |inv| {
                store.validate_invite(inv).map(|_| ())
            })
            .map_err(classify_peer_err)?;

            let inv_token = payload
                .invite_token
                .as_deref()
                .ok_or_else(|| ProcessError::Permanent(anyhow!("hello missing invite_token")))?;
            store
                .consume_invite(inv_token, &card.id)
                .map_err(classify_peer_err)?;

            let mut contact = PeerContact::new(
                card.id.clone(),
                card.name.clone(),
                base_relay_url.to_string(),
                card.ik.clone(),
                card.ek.clone(),
                PeerStatus::Active,
            );
            contact.trust_tier = TrustTier::Collaborate;
            contact.last_seen_at = Some(now);
            store.upsert_contact(&contact).map_err(classify_peer_err)?;

            let ack = InnerPayload {
                kind: MessageKind::HelloAck,
                thread_id: payload.thread_id,
                hop: 0,
                max_hops: DEFAULT_MAX_HOPS,
                reply_to: Some(env.msg_id.clone()),
                subject: Some("Phone paired".to_string()),
                body: String::new(),
                artifacts: Vec::new(),
                meta: PayloadMeta {
                    sender_agent: Some("Modesty".to_string()),
                    requires_human: false,
                    extra: None,
                },
                card_uri: None,
                invite_token: None,
            };
            let ack_env = seal_envelope(identity, &card.id, &card.ek, &ack, DEFAULT_RPC_TTL_SECS)
                .map_err(classify_peer_err)?;
            info!(peer_id = %card.id, "paired mobile device over relay tunnel");
            TunnelInboundAction::SendEnvelope(ack_env)
        }
        Some(contact) => {
            if contact.status != PeerStatus::Active {
                return Err(ProcessError::Permanent(anyhow!(
                    "paired device {} is not active",
                    contact.peer_id
                )));
            }
            let payload =
                open_envelope(identity, &contact.id_pk, env).map_err(classify_peer_err)?;
            store
                .touch_contact_seen(&contact.peer_id)
                .map_err(classify_peer_err)?;

            match payload.kind {
                MessageKind::RpcRequest => {
                    let val = extract_rpc_json_value(&payload).map_err(ProcessError::Permanent)?;
                    let rpc_req: RpcRequestWire = serde_json::from_value(val)
                        .map_err(|e| ProcessError::Permanent(anyhow!("bad RpcRequest: {e}")))?;
                    TunnelInboundAction::DispatchRpc {
                        contact_peer_id: contact.peer_id,
                        contact_ek: contact.enc_pk,
                        req: rpc_req,
                    }
                }
                MessageKind::RpcRequestChunk => {
                    let val = extract_rpc_json_value(&payload).map_err(ProcessError::Permanent)?;
                    let chunk: RpcRequestChunkWire = serde_json::from_value(val).map_err(|e| {
                        ProcessError::Permanent(anyhow!("bad RpcRequestChunk: {e}"))
                    })?;
                    match reassembler.add_chunk(&contact.peer_id, &chunk) {
                        Ok(()) => TunnelInboundAction::Ignore,
                        Err(msg) => {
                            warn!(peer_id = %contact.peer_id, req_id = %chunk.req_id, error = %msg, "rejected RPC request chunk");
                            TunnelInboundAction::DispatchRpcError {
                                contact_peer_id: contact.peer_id,
                                contact_ek: contact.enc_pk,
                                req_id: chunk.req_id,
                                status: 413,
                                message: msg,
                            }
                        }
                    }
                }
                MessageKind::RpcRequestEnd => {
                    let val = extract_rpc_json_value(&payload).map_err(ProcessError::Permanent)?;
                    let end: RpcRequestEndWire = serde_json::from_value(val)
                        .map_err(|e| ProcessError::Permanent(anyhow!("bad RpcRequestEnd: {e}")))?;
                    match reassembler.finish(&contact.peer_id, &end) {
                        Ok(rpc_req) => TunnelInboundAction::DispatchRpc {
                            contact_peer_id: contact.peer_id,
                            contact_ek: contact.enc_pk,
                            req: rpc_req,
                        },
                        Err(msg) => {
                            warn!(peer_id = %contact.peer_id, req_id = %end.req_id, error = %msg, "rejected reassembled RPC request");
                            TunnelInboundAction::DispatchRpcError {
                                contact_peer_id: contact.peer_id,
                                contact_ek: contact.enc_pk,
                                req_id: end.req_id,
                                status: 400,
                                message: msg,
                            }
                        }
                    }
                }
                MessageKind::Ping => {
                    let pong = InnerPayload {
                        kind: MessageKind::Pong,
                        thread_id: payload.thread_id,
                        hop: payload.hop.saturating_add(1),
                        max_hops: payload.max_hops,
                        reply_to: Some(env.msg_id.clone()),
                        subject: None,
                        body: String::new(),
                        artifacts: Vec::new(),
                        meta: PayloadMeta::default(),
                        card_uri: None,
                        invite_token: None,
                    };
                    let pong_env = seal_envelope(
                        identity,
                        &contact.peer_id,
                        &contact.enc_pk,
                        &pong,
                        DEFAULT_RPC_TTL_SECS,
                    )
                    .map_err(classify_peer_err)?;
                    TunnelInboundAction::SendEnvelope(pong_env)
                }
                _ => TunnelInboundAction::Ignore,
            }
        }
    };

    store
        .mark_msg_seen(&env.msg_id)
        .map_err(classify_peer_err)?;
    Ok(action)
}

#[derive(Debug, Default)]
struct ParsedSseEvent {
    id: Option<String>,
    event: Option<String>,
    data: Vec<String>,
}

fn find_sse_delimiter_bytes(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.windows(2).position(|w| w == b"\n\n");
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(a), Some(b)) => {
            if a < b {
                Some((a, 2))
            } else {
                Some((b, 4))
            }
        }
        (Some(a), None) => Some((a, 2)),
        (None, Some(b)) => Some((b, 4)),
        (None, None) => None,
    }
}

fn parse_sse_block(block: &str) -> Option<ParsedSseEvent> {
    let mut ev = ParsedSseEvent::default();
    let mut saw_field = false;
    for raw_line in block.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        saw_field = true;
        if let Some(rest) = line.strip_prefix("id:") {
            ev.id = Some(rest.trim_start().to_string());
        } else if let Some(rest) = line.strip_prefix("event:") {
            ev.event = Some(rest.trim_start().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            ev.data
                .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
    }
    if saw_field {
        Some(ev)
    } else {
        None
    }
}

async fn ack_relay_msg(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    msg_id: &str,
) -> std::result::Result<(), bool> {
    let resp = client
        .post(format!("{base_url}/v1/mailbox/ack"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "msg_ids": [msg_id] }))
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => Ok(()),
        Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED => Err(true),
        _ => Err(false),
    }
}

async fn sleep_or_shutdown(shutdown: &mut watch::Receiver<bool>, secs: u64) -> bool {
    tokio::select! {
        _ = shutdown.changed() => true,
        _ = tokio::time::sleep(Duration::from_secs(secs)) => *shutdown.borrow(),
    }
}

async fn run_tunnel_loop(
    router: axum::Router,
    data_dir: PathBuf,
    relay_url: String,
    allow_http_local: bool,
    mut shutdown: watch::Receiver<bool>,
    status: Arc<RwLock<TunnelStatus>>,
) {
    let sse_client = peer_sse_client();
    let api_client = peer_http_client();
    let mut backoff_secs = SSE_INITIAL_BACKOFF_SECS;
    let mut last_seq_id: Option<i64> = None;
    let reassembler = RpcRequestReassembler::default();

    loop {
        if *shutdown.borrow() || is_offline_env() {
            break;
        }

        let identity = match open_tunnel_identity_and_store(&data_dir) {
            Ok((id, _)) => Arc::new(id),
            Err(e) => {
                warn!(error = %e, "tunnel failed to open identity/store");
                status.write().await.last_error = Some(e.to_string());
                if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                continue;
            }
        };

        let base_url = match validate_and_resolve_relay_url(&relay_url, allow_http_local).await {
            Ok(b) => b,
            Err(e) => {
                debug!(relay = %relay_url, error = %e, "tunnel relay unreachable/blocked; retrying");
                {
                    let mut st = status.write().await;
                    st.connected = false;
                    st.last_error = Some(e.to_string());
                }
                if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                continue;
            }
        };

        let mut token =
            match relay_authenticate(&api_client, &base_url, allow_http_local, &identity).await {
                Ok(t) => t,
                Err(e) => {
                    debug!(relay = %base_url, error = %e, "tunnel relay auth failed; retrying");
                    {
                        let mut st = status.write().await;
                        st.connected = false;
                        st.last_error = Some(e.to_string());
                    }
                    if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                        break;
                    }
                    backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                    continue;
                }
            };

        let mut req = sse_client
            .get(format!("{base_url}/v1/mailbox/stream"))
            .bearer_auth(&token)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(seq) = last_seq_id {
            req = req.header("Last-Event-ID", seq.to_string());
        }

        let resp = tokio::select! {
            _ = shutdown.changed() => break,
            r = req.send() => r,
        };

        let mut resp = match resp {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let code = r.status();
                let body = r.text().await.unwrap_or_default();
                {
                    let mut st = status.write().await;
                    st.connected = false;
                    st.last_error = Some(format!("SSE HTTP {code}: {body}"));
                }
                if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                continue;
            }
            Err(e) => {
                {
                    let mut st = status.write().await;
                    st.connected = false;
                    st.last_error = Some(e.to_string());
                }
                if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                continue;
            }
        };

        backoff_secs = SSE_INITIAL_BACKOFF_SECS;
        info!(relay = %base_url, peer_id = %identity.peer_id(), "relay tunnel connected");
        {
            let mut st = status.write().await;
            st.connected = true;
            st.last_error = None;
        }

        let mut raw_buf: Vec<u8> = Vec::new();
        let mut stream_err: Option<String> = None;

        loop {
            let chunk_opt = tokio::select! {
                _ = shutdown.changed() => break,
                res = resp.chunk() => match res {
                    Ok(Some(bytes)) => Some(bytes),
                    Ok(None) => None,
                    Err(e) => {
                        stream_err = Some(format!("SSE read error: {e}"));
                        None
                    }
                }
            };

            let Some(bytes) = chunk_opt else {
                break;
            };

            raw_buf.extend_from_slice(&bytes);
            if raw_buf.len() > SSE_MAX_BUFFER_BYTES {
                stream_err = Some("tunnel SSE buffer exceeded maximum size".to_string());
                break;
            }

            while let Some((idx, delim_len)) = find_sse_delimiter_bytes(&raw_buf) {
                let block_bytes: Vec<u8> = raw_buf.drain(..idx + delim_len).collect();
                let Ok(block_str) = std::str::from_utf8(&block_bytes[..idx]) else {
                    continue;
                };
                let Some(ev) = parse_sse_block(block_str) else {
                    continue;
                };
                let parsed_seq = ev.id.as_deref().and_then(|s| s.trim().parse::<i64>().ok());
                if ev.event.as_deref() != Some("envelope") {
                    if let Some(seq) = parsed_seq {
                        last_seq_id = Some(seq);
                    }
                    continue;
                }

                let data_str = ev.data.join("\n");
                let env: OuterEnvelope = match serde_json::from_str(&data_str) {
                    Ok(e) => e,
                    Err(e) => {
                        warn!(error = %e, "failed to decode tunnel envelope JSON");
                        continue;
                    }
                };
                let msg_id = env.msg_id.clone();

                let proc_res = {
                    match open_tunnel_identity_and_store(&data_dir) {
                        Ok((_id, store)) => process_tunnel_envelope_sync(
                            &identity,
                            &store,
                            &base_url,
                            allow_http_local,
                            &env,
                            &reassembler,
                        ),
                        Err(e) => Err(ProcessError::Transient(e)),
                    }
                };

                let should_ack = match proc_res {
                    Ok(action) => {
                        match action {
                            TunnelInboundAction::Ignore => {}
                            TunnelInboundAction::SendEnvelope(out_env) => {
                                if let Err(e) = relay_post_envelope(
                                    &api_client,
                                    &base_url,
                                    allow_http_local,
                                    &out_env,
                                )
                                .await
                                {
                                    warn!(error = %e, "failed to send tunnel control reply");
                                }
                            }
                            TunnelInboundAction::DispatchRpc {
                                contact_peer_id,
                                contact_ek,
                                req,
                            } => {
                                let rtr = router.clone();
                                let id_cl = Arc::clone(&identity);
                                let client_cl = api_client.clone();
                                let base_cl = base_url.clone();
                                let dir_cl = data_dir.clone();
                                tokio::spawn(async move {
                                    handle_rpc_request(RpcDispatchCtx {
                                        router: rtr,
                                        identity: id_cl,
                                        client: client_cl,
                                        relay_base_url: base_cl,
                                        allow_http_local,
                                        data_dir: dir_cl,
                                        peer_id: contact_peer_id,
                                        peer_ek: contact_ek,
                                        req,
                                    })
                                    .await;
                                });
                            }
                            TunnelInboundAction::DispatchRpcError {
                                contact_peer_id,
                                contact_ek,
                                req_id,
                                status,
                                message,
                            } => {
                                let rtr = router.clone();
                                let id_cl = Arc::clone(&identity);
                                let client_cl = api_client.clone();
                                let base_cl = base_url.clone();
                                let dir_cl = data_dir.clone();
                                tokio::spawn(async move {
                                    let ctx = RpcDispatchCtx {
                                        router: rtr,
                                        identity: id_cl,
                                        client: client_cl,
                                        relay_base_url: base_cl,
                                        allow_http_local,
                                        data_dir: dir_cl,
                                        peer_id: contact_peer_id,
                                        peer_ek: contact_ek,
                                        req: RpcRequestWire {
                                            req_id,
                                            method: String::new(),
                                            path: String::new(),
                                            headers: BTreeMap::new(),
                                            body_b64: String::new(),
                                        },
                                    };
                                    send_simple_rpc_error(&ctx, status, &message).await;
                                });
                            }
                        }
                        true
                    }
                    Err(ProcessError::Permanent(e)) => {
                        debug!(msg_id = %msg_id, error = %e, "rejected tunnel envelope");
                        true
                    }
                    Err(ProcessError::Transient(e)) => {
                        warn!(msg_id = %msg_id, error = %e, "transient error in tunnel envelope; skipping ACK");
                        status.write().await.last_error = Some(e.to_string());
                        false
                    }
                };

                if should_ack {
                    let acked = match ack_relay_msg(&api_client, &base_url, &token, &msg_id).await {
                        Ok(()) => true,
                        Err(true) => {
                            if let Ok(new_tok) = relay_authenticate(
                                &api_client,
                                &base_url,
                                allow_http_local,
                                &identity,
                            )
                            .await
                            {
                                token = new_tok;
                                ack_relay_msg(&api_client, &base_url, &token, &msg_id)
                                    .await
                                    .is_ok()
                            } else {
                                false
                            }
                        }
                        Err(false) => false,
                    };
                    if acked {
                        if let Some(seq) = parsed_seq {
                            last_seq_id = Some(seq);
                        }
                    }
                }
            }
        }

        if *shutdown.borrow() {
            break;
        }

        {
            let mut st = status.write().await;
            st.connected = false;
            if let Some(err) = stream_err {
                st.last_error = Some(err);
            }
        }

        if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
            break;
        }
        backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
    }

    let mut st = status.write().await;
    st.running = false;
    st.connected = false;
}

// ---------------------------------------------------------------------------
// Local Axum Router Dispatch & Header Sanitization
// ---------------------------------------------------------------------------

struct RpcDispatchCtx {
    router: axum::Router,
    identity: Arc<PeerIdentity>,
    client: reqwest::Client,
    relay_base_url: String,
    allow_http_local: bool,
    data_dir: PathBuf,
    peer_id: String,
    peer_ek: String,
    req: RpcRequestWire,
}

fn is_stripped_untrusted_header(name_lower: &str) -> bool {
    name_lower == "host"
        || name_lower == "origin"
        || name_lower == "sec-fetch-site"
        || name_lower == "cookie"
        || name_lower == "cf-connecting-ip"
        || name_lower == "authorization"
        || name_lower == "content-length"
        || name_lower == "transfer-encoding"
        || name_lower == "connection"
        || name_lower == "accept-encoding"
        || name_lower == "x-real-ip"
        || name_lower == "forwarded"
        || name_lower == "true-client-ip"
        || name_lower.starts_with("x-forwarded-")
}

fn decode_flexible_b64(input: &str) -> Result<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let clean: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    B64_STD
        .decode(&clean)
        .or_else(|_| B64_STD_NO_PAD.decode(&clean))
        .or_else(|_| B64_URL_NO_PAD.decode(&clean))
        .or_else(|_| B64_URL.decode(&clean))
        .map_err(|e| anyhow!("invalid base64 body: {e}"))
}

/// Builds a sanitized local `Request<Body>` from an untrusted `RpcRequestWire`.
///
/// Strips `Host`, `Origin`, `Sec-Fetch-Site`, `X-Forwarded-*`, `CF-Connecting-IP`,
/// `Cookie`, and `Authorization`, then injects `Host: 127.0.0.1` and internal
/// `Authorization: Bearer <gateway_token>` when configured.
fn build_sanitized_local_request(
    rpc: &RpcRequestWire,
    gateway_token: Option<&str>,
) -> Result<Request<Body>> {
    let method = Method::from_bytes(rpc.method.trim().as_bytes())
        .map_err(|e| anyhow!("invalid HTTP method: {e}"))?;
    let path = rpc.path.trim();
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
    {
        return Err(anyhow!("invalid RPC request path"));
    }
    let uri: Uri = path
        .parse()
        .map_err(|e| anyhow!("invalid RPC request URI: {e}"))?;

    let body_bytes = decode_flexible_b64(&rpc.body_b64)?;
    if body_bytes.len() > MAX_RPC_REQUEST_BODY_BYTES {
        return Err(anyhow!("RPC request body exceeds 16 MiB limit"));
    }

    let mut headers = HeaderMap::new();
    let mut has_content_type = false;
    for (raw_k, raw_v) in &rpc.headers {
        let lower = raw_k.trim().to_ascii_lowercase();
        if lower.is_empty() || is_stripped_untrusted_header(&lower) {
            continue;
        }
        let Ok(name) = HeaderName::from_bytes(lower.as_bytes()) else {
            continue;
        };
        let Ok(val) = HeaderValue::from_str(raw_v.trim()) else {
            continue;
        };
        if name == header::CONTENT_TYPE {
            has_content_type = true;
        }
        headers.insert(name, val);
    }

    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1"));
    if let Some(tok) = gateway_token.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {tok}")) {
            headers.insert(header::AUTHORIZATION, val);
        }
    }
    if !body_bytes.is_empty() && !has_content_type {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }

    let mut req = Request::builder().method(method).uri(uri);
    if let Some(hdrs) = req.headers_mut() {
        *hdrs = headers;
    }
    req.body(Body::from(body_bytes))
        .map_err(|e| anyhow!("failed to build local HTTP request: {e}"))
}

/// Runs `post` until the relay accepts the envelope. Only a rate-limit answer
/// (HTTP 429) is tried again, after a growing pause and never for longer than
/// `RELAY_ROOM_MAX_WAIT`. Every other failure is returned at once.
async fn post_when_relay_has_room<F, Fut>(mut post: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let give_up_at = tokio::time::Instant::now() + RELAY_ROOM_MAX_WAIT;
    let mut pause = RELAY_ROOM_FIRST_PAUSE;
    loop {
        let Err(err) = post().await else {
            return Ok(());
        };
        let rate_limited = err
            .downcast_ref::<RelayRejection>()
            .is_some_and(|r| r.status == reqwest::StatusCode::TOO_MANY_REQUESTS);
        if !rate_limited || tokio::time::Instant::now() + pause > give_up_at {
            return Err(err);
        }
        debug!(
            pause_ms = pause.as_millis(),
            "relay rate limit reached; waiting for room"
        );
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(RELAY_ROOM_MAX_PAUSE);
    }
}

/// Shortest time between two envelopes of one stream after `sent` envelopes.
fn min_envelope_gap(sent: u64) -> Duration {
    if sent < STREAM_UNPACED_ENVELOPES {
        Duration::ZERO
    } else {
        STREAM_ENVELOPE_GAP
    }
}

async fn send_rpc_payload(
    ctx: &RpcDispatchCtx,
    kind: MessageKind,
    body_json: String,
) -> std::result::Result<(), PeerError> {
    let payload = InnerPayload {
        kind,
        thread_id: format!("rpc_{}", ctx.req.req_id),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: body_json,
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    let env = seal_envelope(
        &ctx.identity,
        &ctx.peer_id,
        &ctx.peer_ek,
        &payload,
        DEFAULT_RPC_TTL_SECS,
    )?;
    // The relay drops a repeated `msg_id`, so posting the same envelope again is safe.
    post_when_relay_has_room(|| {
        relay_post_envelope(&ctx.client, &ctx.relay_base_url, ctx.allow_http_local, &env)
    })
    .await
    .map_err(|e| PeerError::Crypto(format!("relay send failed: {e}")))
}

async fn send_simple_rpc_error(ctx: &RpcDispatchCtx, status: u16, msg: &str) {
    let body_bytes = serde_json::json!({ "ok": false, "error": msg })
        .to_string()
        .into_bytes();
    let wire = RpcResponseWire {
        req_id: ctx.req.req_id.clone(),
        status,
        headers: BTreeMap::from([("content-type".to_string(), "application/json".to_string())]),
        body_b64: B64_STD.encode(&body_bytes),
    };
    if let Ok(json_str) = serde_json::to_string(&wire) {
        let _ = send_rpc_payload(ctx, MessageKind::RpcResponse, json_str).await;
    }
}

async fn send_chunked_text(ctx: &RpcDispatchCtx, seq: &mut u64, text: &str) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let mut start = 0usize;
    let mut max_slice = MAX_RPC_STREAM_CHUNK_BYTES;

    while start < text.len() {
        let mut end = (start + max_slice).min(text.len());
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = text.ceil_char_boundary(start + 1);
        }

        let piece = &text[start..end];
        let chunk_wire = RpcStreamChunkWire {
            req_id: ctx.req.req_id.clone(),
            seq: *seq,
            data: piece.to_string(),
        };
        let chunk_json = serde_json::to_string(&chunk_wire)?;

        match send_rpc_payload(ctx, MessageKind::RpcStreamChunk, chunk_json).await {
            Ok(()) => {
                *seq += 1;
                start = end;
                max_slice = MAX_RPC_STREAM_CHUNK_BYTES;
            }
            Err(PeerError::EnvelopeTooLarge { .. }) if (end - start) > 1024 => {
                max_slice = (end - start) / 2;
            }
            Err(e) => return Err(anyhow!("failed to send RpcStreamChunk: {e}")),
        }
    }
    Ok(())
}

async fn send_stream_end(ctx: &RpcDispatchCtx, status: u16, error: Option<String>) {
    let wire = RpcStreamEndWire {
        req_id: ctx.req.req_id.clone(),
        status,
        error,
    };
    if let Ok(json_str) = serde_json::to_string(&wire) {
        if let Err(e) = send_rpc_payload(ctx, MessageKind::RpcStreamEnd, json_str).await {
            warn!(req_id = %ctx.req.req_id, error = %e, "failed to send RpcStreamEnd");
        }
    }
}

/// A local SSE response body being forwarded, with the bytes not sent yet.
struct SseBody {
    stream: axum::body::BodyDataStream,
    unsent: Vec<u8>,
    /// Set once the body has finished or failed. The body must not be polled
    /// again after that: the SSE unfold panics when polled after returning
    /// None (futures-util unfold.rs).
    ended: bool,
    error: Option<String>,
}

impl SseBody {
    fn new(body: Body) -> Self {
        Self {
            stream: body.into_data_stream(),
            unsent: Vec::new(),
            ended: false,
            error: None,
        }
    }

    fn can_buffer_more(&self) -> bool {
        !self.ended && self.unsent.len() < MAX_UNSENT_STREAM_BYTES
    }

    /// Reads one piece of the body. Dropping this future loses nothing.
    /// Call it only while `ended` is false.
    async fn read_more(&mut self) {
        match self.stream.next().await {
            Some(Ok(bytes)) => self.unsent.extend_from_slice(&bytes),
            Some(Err(e)) => {
                self.error = Some(format!("SSE body error: {e}"));
                self.ended = true;
            }
            None => self.ended = true,
        }
    }

    /// Takes the whole characters received so far. After the end of the body,
    /// a character that was cut off is replaced rather than held back.
    fn take_text(&mut self) -> String {
        let mut text = decode_utf8_prefix(&mut self.unsent);
        if self.ended && !self.unsent.is_empty() {
            text.push_str(&String::from_utf8_lossy(&self.unsent));
            self.unsent.clear();
        }
        text
    }
}

fn decode_utf8_prefix(pending: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                out.push_str(s);
                pending.clear();
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    if let Ok(s) = std::str::from_utf8(&pending[..valid]) {
                        out.push_str(s);
                    }
                    pending.drain(..valid);
                    continue;
                }
                match e.error_len() {
                    None => break,
                    Some(n) => {
                        out.push('\u{FFFD}');
                        let drain_n = n.min(pending.len());
                        pending.drain(..drain_n);
                    }
                }
            }
        }
    }
    out
}

async fn handle_rpc_request(ctx: RpcDispatchCtx) {
    let gateway_token = load_gateway_token(&ctx.data_dir);
    let local_req = match build_sanitized_local_request(&ctx.req, gateway_token.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            send_simple_rpc_error(&ctx, 400, &e.to_string()).await;
            return;
        }
    };

    let resp = match ctx.router.clone().oneshot(local_req).await {
        Ok(r) => r,
        Err(err) => {
            send_simple_rpc_error(&ctx, 502, &format!("local dispatch error: {err}")).await;
            return;
        }
    };

    let status = resp.status().as_u16();
    let mut resp_headers = BTreeMap::new();
    for (k, v) in resp.headers() {
        if let Ok(s) = v.to_str() {
            resp_headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }

    let is_sse = resp.status().is_success()
        && resp_headers
            .get("content-type")
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"));

    if is_sse {
        let mut body = SseBody::new(resp.into_body());
        let mut seq: u64 = 0;
        let mut last_send: Option<tokio::time::Instant> = None;
        let mut send_err: Option<String> = None;

        loop {
            if body.unsent.is_empty() && !body.ended {
                body.read_more().await;
            }

            // Gather what arrives before the next envelope is due, up to one
            // full envelope.
            let mut send_at = tokio::time::Instant::now() + SSE_CHUNK_COALESCE_WINDOW;
            if let Some(last) = last_send {
                send_at = send_at.max(last + min_envelope_gap(seq));
            }
            while !body.ended && body.unsent.len() < MAX_RPC_STREAM_CHUNK_BYTES {
                if tokio::time::timeout_at(send_at, body.read_more())
                    .await
                    .is_err()
                {
                    break;
                }
            }

            let text = body.take_text();
            if text.is_empty() {
                if body.ended {
                    break;
                }
                // Only part of a character has arrived. Wait for the rest.
                body.read_more().await;
                continue;
            }

            last_send = Some(tokio::time::Instant::now());
            let sent = {
                let sending = send_chunked_text(&ctx, &mut seq, &text);
                tokio::pin!(sending);
                // Keep reading while the relay makes us wait. The chat routes
                // cut off a reader that falls behind, which would lose the
                // rest of the answer.
                loop {
                    tokio::select! {
                        res = &mut sending => break res,
                        () = body.read_more(), if body.can_buffer_more() => {}
                    }
                }
            };
            if let Err(e) = sent {
                send_err = Some(e.to_string());
                break;
            }
        }

        let stream_err = send_err.or(body.error);
        send_stream_end(&ctx, status, stream_err).await;
        return;
    }

    let body_bytes = match axum::body::to_bytes(resp.into_body(), MAX_RPC_RESPONSE_BODY_BYTES).await
    {
        Ok(b) => b,
        Err(e) => {
            send_simple_rpc_error(&ctx, 502, &format!("response body read failed: {e}")).await;
            return;
        }
    };

    if body_bytes.len() <= MAX_RPC_RESPONSE_RAW_BYTES {
        let resp_wire = RpcResponseWire {
            req_id: ctx.req.req_id.clone(),
            status,
            headers: resp_headers,
            body_b64: B64_STD.encode(&body_bytes),
        };
        if let Ok(json_str) = serde_json::to_string(&resp_wire) {
            match send_rpc_payload(&ctx, MessageKind::RpcResponse, json_str).await {
                Ok(()) => return,
                Err(PeerError::EnvelopeTooLarge { .. }) => {
                    // Fall through to chunked stream fallback if headers + payload exceeded 256 KiB.
                }
                Err(e) => {
                    warn!(req_id = %ctx.req.req_id, error = %e, "failed to send RpcResponse");
                    return;
                }
            }
        }
    }

    // Large non-SSE UTF-8 response fallback: chunk into <= 112 KiB RpcStreamChunk frames.
    if let Ok(text) = std::str::from_utf8(&body_bytes) {
        let mut seq: u64 = 0;
        let err = send_chunked_text(&ctx, &mut seq, text)
            .await
            .err()
            .map(|e| e.to_string());
        send_stream_end(&ctx, status, err).await;
    } else {
        send_simple_rpc_error(&ctx, 413, "binary response exceeds tunnel envelope limit").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_local_request_strips_untrusted_headers_and_injects_internal_auth() {
        let mut untrusted = BTreeMap::new();
        untrusted.insert("Host".to_string(), "evil.attacker.com".to_string());
        untrusted.insert(
            "Origin".to_string(),
            "https://evil.attacker.com".to_string(),
        );
        untrusted.insert("Sec-Fetch-Site".to_string(), "cross-site".to_string());
        untrusted.insert("X-Forwarded-For".to_string(), "1.2.3.4".to_string());
        untrusted.insert("X-Forwarded-Host".to_string(), "evil.com".to_string());
        untrusted.insert("CF-Connecting-IP".to_string(), "5.6.7.8".to_string());
        untrusted.insert("Cookie".to_string(), "modesty_session=forged".to_string());
        untrusted.insert("Authorization".to_string(), "Bearer forged".to_string());
        untrusted.insert("Accept".to_string(), "application/json".to_string());
        untrusted.insert("X-Basalt-Scope".to_string(), "work".to_string());

        let rpc = RpcRequestWire {
            req_id: "r1".to_string(),
            method: "POST".to_string(),
            path: "/api/sessions".to_string(),
            headers: untrusted,
            body_b64: B64_STD.encode(br#"{"origin":"ios"}"#),
        };

        let req = build_sanitized_local_request(&rpc, Some("internal-gw-tok")).unwrap();
        assert_eq!(req.headers().get(header::HOST).unwrap(), "127.0.0.1");
        assert_eq!(
            req.headers().get(header::AUTHORIZATION).unwrap(),
            "Bearer internal-gw-tok"
        );
        assert!(req.headers().get(header::ORIGIN).is_none());
        assert!(req.headers().get("sec-fetch-site").is_none());
        assert!(req.headers().get("x-forwarded-for").is_none());
        assert!(req.headers().get("x-forwarded-host").is_none());
        assert!(req.headers().get("cf-connecting-ip").is_none());
        assert!(req.headers().get(header::COOKIE).is_none());
        assert_eq!(
            req.headers().get(header::ACCEPT).unwrap(),
            "application/json"
        );
        assert_eq!(req.headers().get("x-basalt-scope").unwrap(), "work");
        assert_eq!(
            req.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
    }

    #[test]
    fn sanitized_local_request_rejects_bad_paths() {
        for bad_path in [
            "https://evil.com/api",
            "//evil.com/api",
            "/api\r\nInjected: 1",
        ] {
            let rpc = RpcRequestWire {
                req_id: "r2".to_string(),
                method: "GET".to_string(),
                path: bad_path.to_string(),
                headers: BTreeMap::new(),
                body_b64: String::new(),
            };
            assert!(
                build_sanitized_local_request(&rpc, None).is_err(),
                "expected error for bad path '{bad_path}'"
            );
        }
    }

    #[test]
    fn tunnel_store_is_isolated_from_peers_store() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let tunnel = SelfHostedRelayTunnel::new("https://relay.onyxisystems.com".to_string(), None);
        let offer = tunnel
            .mint_pairing_uri(data_dir, "Test Desk", None, None)
            .unwrap();

        assert!(offer.uri.starts_with("modesty://pair?v=2&mode=relay&"));
        assert!(tunnel_identity_path(data_dir).is_file());
        assert!(tunnel_db_path(data_dir).is_file());
        assert!(!data_dir.join("peers").join("identity.key").exists());
        assert!(!data_dir.join("peers.db").exists());
    }

    fn relay_refusal(status: u16) -> Result<()> {
        Err(RelayRejection {
            status: reqwest::StatusCode::from_u16(status)?,
            detail: String::new(),
        }
        .into())
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limited_envelope_waits_for_room_but_not_forever() {
        // Room opens after 45 seconds: the envelope gets through.
        let start = tokio::time::Instant::now();
        post_when_relay_has_room(|| async {
            if start.elapsed() < Duration::from_secs(45) {
                relay_refusal(429)
            } else {
                Ok(())
            }
        })
        .await
        .expect("the envelope goes through once the relay has room");

        // Room never opens: the caller gets the refusal back, and the relay is
        // not hammered in the meantime.
        let start = tokio::time::Instant::now();
        let posts = std::cell::Cell::new(0u32);
        let err = post_when_relay_has_room(|| {
            posts.set(posts.get() + 1);
            async { relay_refusal(429) }
        })
        .await
        .expect_err("a relay that never has room must end in an error");
        assert!(err.to_string().contains("429"), "{err}");
        assert!(start.elapsed() <= RELAY_ROOM_MAX_WAIT);
        assert!(start.elapsed() > Duration::from_secs(60));
        assert!(posts.get() < 30, "{} posts", posts.get());
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_rate_limit_refusal_is_tried_again() {
        for status in [400, 403, 413, 500, 507] {
            let posts = std::cell::Cell::new(0u32);
            let res = post_when_relay_has_room(|| {
                posts.set(posts.get() + 1);
                async move { relay_refusal(status) }
            })
            .await;
            assert!(res.is_err());
            assert_eq!(posts.get(), 1, "HTTP {status} must not be retried");
        }
    }

    fn chunk_wire(req_id: &str, seq: u64, data: &str) -> RpcRequestChunkWire {
        RpcRequestChunkWire {
            req_id: req_id.to_string(),
            seq,
            data: data.to_string(),
        }
    }

    fn end_wire(req_id: &str, chunks: u64, body: &str) -> RpcRequestEndWire {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(body.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        RpcRequestEndWire {
            req_id: req_id.to_string(),
            chunks,
            sha256: hex,
        }
    }

    #[test]
    fn reassembler_round_trip_in_order_and_out_of_order() {
        let body = serde_json::to_string(&RpcRequestWire {
            req_id: "req-1".to_string(),
            method: "POST".to_string(),
            path: "/api/chat".to_string(),
            headers: BTreeMap::new(),
            body_b64: "aGVsbG8=".to_string(),
        })
        .unwrap();
        let mid = body.len() / 2;
        let (a, b) = body.split_at(mid);

        let r = RpcRequestReassembler::default();
        // Out of order delivery must still reassemble.
        r.add_chunk("peer-a", &chunk_wire("req-1", 1, b)).unwrap();
        r.add_chunk("peer-a", &chunk_wire("req-1", 0, a)).unwrap();
        // A different sender cannot finish peer-a's request.
        assert!(r.finish("peer-b", &end_wire("req-1", 2, &body)).is_err());
        let wire = r.finish("peer-a", &end_wire("req-1", 2, &body)).unwrap();
        assert_eq!(wire.req_id, "req-1");
        assert_eq!(wire.path, "/api/chat");
        // The partial is consumed: a second finish fails.
        assert!(r.finish("peer-a", &end_wire("req-1", 2, &body)).is_err());
    }

    #[test]
    fn reassembler_rejects_bad_hash_missing_and_conflicts() {
        let r = RpcRequestReassembler::default();
        r.add_chunk("peer-a", &chunk_wire("req-2", 0, "abc"))
            .unwrap();
        // Hash of a different payload.
        let bad = end_wire("req-2", 1, "xyz");
        assert!(r.finish("peer-a", &bad).is_err());

        // Missing chunk: end claims 2 chunks, only seq 1 arrived.
        r.add_chunk("peer-a", &chunk_wire("req-3", 1, "def"))
            .unwrap();
        let missing = end_wire("req-3", 2, "abcdef");
        assert!(r.finish("peer-a", &missing).is_err());

        // Conflicting duplicate chunk is rejected; identical duplicate is fine.
        r.add_chunk("peer-a", &chunk_wire("req-4", 0, "abc"))
            .unwrap();
        r.add_chunk("peer-a", &chunk_wire("req-4", 0, "abc"))
            .unwrap();
        assert!(r
            .add_chunk("peer-a", &chunk_wire("req-4", 0, "abd"))
            .is_err());
    }
}
