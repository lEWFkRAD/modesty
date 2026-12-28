//! Peer-to-peer relay client, incoming envelope processor, and per-data-dir
//! background SSE inbox worker (Slice 2 + Slice 3 auto-reply wiring).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use modesty_core::{
    peers::PeerAnswer,
    projects::{self, ProjectAlert, TagAnswer},
    ModestyRuntime,
};
use modesty_peer::{
    open_envelope, open_hello_envelope, seal_envelope, sha256_hex, InnerPayload, MessageDirection,
    MessageKind, OuterEnvelope, PayloadMeta, PeerContact, PeerError, PeerIdentity, PeerMessageRow,
    PeerStatus, PeerStore, TrustTier, DEFAULT_MAX_HOPS, MAX_TTL_SECS,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{watch, Mutex as TokioMutex};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use url::Url;

use crate::push::{self, PersonNote};
use crate::team_link::{self, arrive, Arriving};

use modesty_core::peers::own_name;
pub use modesty_core::peers::{
    load_peer_config, open_identity_and_store, peer_config_path, peer_db_path, peer_http_client,
    peer_identity_path, peer_sse_client, relay_post_envelope, save_peer_config,
    validate_and_resolve_relay_url, PeerRelayConfig,
};

const DEFAULT_PING_PONG_TTL_SECS: u32 = 300;
const SSE_INITIAL_BACKOFF_SECS: u64 = 1;
const SSE_MAX_BACKOFF_SECS: u64 = 30;
const SSE_MAX_BUFFER_BYTES: usize = 2 * 1024 * 1024;

// ---------------------------------------------------------------------------
// 1. Audit logging (metadata hash only — never logs plaintext bodies)
// ---------------------------------------------------------------------------

pub fn audit_peer_event(
    rt: &ModestyRuntime,
    action: &str,
    peer_id: &str,
    msg_id: &str,
    kind: &str,
    ok: bool,
) {
    let meta = format!("{msg_id}|{peer_id}|{kind}");
    let hash = sha256_hex(meta.as_bytes());
    let summary = format!("peer={peer_id} kind={kind} ok={ok}");
    let decision = if ok { "allowed" } else { "denied" };
    let detail = format!("msg_id={msg_id} meta_sha256={hash}");
    rt.effects
        .record_custom_audit("peer", action, &summary, decision, ok, &detail);
}

// ---------------------------------------------------------------------------
// 2. Relay HTTP auth & ack helpers (SSRF-validated + redirect-disabled)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ChallengeResponse {
    nonce: String,
}

#[derive(Debug, Deserialize)]
struct SessionResponse {
    token: String,
}

#[derive(Debug, Deserialize)]
struct AckResponse {
    #[serde(default)]
    deleted: usize,
}

/// Performs P-256 challenge-response authentication against `relay_url`
/// (`POST /v1/auth/challenge` -> sign -> `POST /v1/auth/session`).
pub async fn relay_authenticate(
    client: &reqwest::Client,
    relay_url: &str,
    allow_http_local: bool,
    identity: &PeerIdentity,
) -> Result<String> {
    let base = validate_and_resolve_relay_url(relay_url, allow_http_local).await?;
    let parsed = Url::parse(&base).context("invalid relay_url")?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("relay_url missing host"))?
        .to_string();

    let ch_resp = client
        .post(format!("{base}/v1/auth/challenge"))
        .json(&json!({
            "peer_id": identity.peer_id(),
            "ik": identity.id_pk_b64(),
        }))
        .send()
        .await
        .with_context(|| format!("POST {base}/v1/auth/challenge failed"))?;

    if !ch_resp.status().is_success() {
        let code = ch_resp.status();
        let body = ch_resp.text().await.unwrap_or_default();
        return Err(anyhow!("relay auth challenge HTTP {code}: {body}"));
    }

    let ch: ChallengeResponse = ch_resp
        .json()
        .await
        .context("failed to parse relay challenge response")?;
    if ch.nonce.trim().is_empty() {
        return Err(anyhow!("relay returned empty auth nonce"));
    }

    let sig = identity.sign_relay_auth(&host, &ch.nonce);
    let sess_resp = client
        .post(format!("{base}/v1/auth/session"))
        .json(&json!({
            "peer_id": identity.peer_id(),
            "ik": identity.id_pk_b64(),
            "nonce": ch.nonce,
            "sig": sig,
        }))
        .send()
        .await
        .with_context(|| format!("POST {base}/v1/auth/session failed"))?;

    if !sess_resp.status().is_success() {
        let code = sess_resp.status();
        let body = sess_resp.text().await.unwrap_or_default();
        return Err(anyhow!("relay auth session HTTP {code}: {body}"));
    }

    let sess: SessionResponse = sess_resp
        .json()
        .await
        .context("failed to parse relay session response")?;
    if sess.token.trim().is_empty() {
        return Err(anyhow!("relay returned empty session token"));
    }
    Ok(sess.token)
}

#[derive(Debug)]
enum AckError {
    Unauthorized,
    Other(anyhow::Error),
}

async fn relay_ack_inner(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    msg_ids: &[String],
) -> std::result::Result<usize, AckError> {
    if msg_ids.is_empty() {
        return Ok(0);
    }
    let resp = client
        .post(format!("{base}/v1/mailbox/ack"))
        .bearer_auth(token)
        .json(&json!({ "msg_ids": msg_ids }))
        .send()
        .await
        .map_err(|e| AckError::Other(anyhow!("POST {base}/v1/mailbox/ack failed: {e}")))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(AckError::Unauthorized);
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(AckError::Other(anyhow!("relay ack HTTP {status}: {body}")));
    }
    let ack: AckResponse = resp
        .json()
        .await
        .map_err(|e| AckError::Other(anyhow!("failed to parse ack response: {e}")))?;
    Ok(ack.deleted)
}

/// Acknowledges delivered `msg_ids` on `relay_url` (`POST /v1/mailbox/ack`).
pub async fn relay_ack_messages(
    client: &reqwest::Client,
    relay_url: &str,
    allow_http_local: bool,
    token: &str,
    msg_ids: &[String],
) -> Result<usize> {
    if msg_ids.is_empty() {
        return Ok(0);
    }
    let base = validate_and_resolve_relay_url(relay_url, allow_http_local).await?;
    match relay_ack_inner(client, &base, token, msg_ids).await {
        Ok(n) => Ok(n),
        Err(AckError::Unauthorized) => Err(anyhow!("relay ack HTTP 401 Unauthorized")),
        Err(AckError::Other(e)) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// 3. Incoming envelope processor
// ---------------------------------------------------------------------------

/// A sealed outbound envelope the caller should deliver after the synchronous
/// processing step completes so no `&PeerStore` is held across `.await`.
#[derive(Debug, Clone)]
pub struct PendingRelaySend {
    pub relay_url: String,
    pub envelope: OuterEnvelope,
}

/// Metadata passed to `modesty_core::peers::answer_peer_message` when an inbound message
/// arrives from an active contact.
#[derive(Clone, PartialEq, Eq)]
pub struct AutoReplyTrigger {
    pub peer_id: String,
    pub thread_id: String,
    pub msg_id: String,
    pub is_reply: bool,
    pub hop: u8,
    pub max_hops: u8,
    pub subject: Option<String>,
    pub body: String,
}

/// Outcomes are logged, so the message itself stays out of the debug text.
impl std::fmt::Debug for AutoReplyTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoReplyTrigger")
            .field("msg_id", &self.msg_id)
            .field("hop", &self.hop)
            .field("body_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// A message from an active contact, saved and ready to be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedMessage {
    pub peer_id: String,
    pub msg_id: String,
    pub kind: String,
    pub thread_id: String,
    /// Notify the owner at once instead of after Modesty tried to answer.
    pub tell_owner_now: bool,
    pub auto_reply: Option<AutoReplyTrigger>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundOutcome {
    Duplicate,
    DroppedBlocked,
    DroppedUnknown,
    HelloPending {
        peer_id: String,
    },
    HandshakeComplete {
        peer_id: String,
        /// The project whose link they used, if it was one.
        project_id: Option<String>,
    },
    PingReceived {
        peer_id: String,
    },
    PongReceived {
        peer_id: String,
    },
    MessageReceived(Box<ReceivedMessage>),
    ThreadStopped {
        peer_id: String,
    },
    /// Something about a shared project, and what the owner should hear of it.
    Project {
        note: Option<PersonNote>,
        then: Option<After>,
    },
}

/// What is left to do for a team once its store is closed again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum After {
    /// Tell the guests who just came in what is going on.
    Brief(String),
    /// Somebody in the team would like to have its link.
    GiveLink { project_id: String, to: String },
    /// Somebody tagged the owner's Modesty in these messages. Only their ids, because this can
    /// end up in a log.
    AnswerTags {
        project_id: String,
        messages: Vec<String>,
    },
}

impl InboundOutcome {
    pub(crate) fn quiet() -> Self {
        Self::Project {
            note: None,
            then: None,
        }
    }
}

#[derive(Debug)]
pub enum ProcessEnvelopeError {
    /// Cryptographic, schema, or recipient mismatch error that will never succeed on retry.
    Permanent(anyhow::Error),
    /// Transient local I/O or SQLite error; caller must NOT ACK the relay.
    Transient(anyhow::Error),
}

impl std::fmt::Display for ProcessEnvelopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Permanent(e) | Self::Transient(e) => write!(f, "{e}"),
        }
    }
}

fn classify_peer_err(e: PeerError) -> ProcessEnvelopeError {
    match e {
        PeerError::Store(_) | PeerError::Io(_) => ProcessEnvelopeError::Transient(anyhow!(e)),
        other => ProcessEnvelopeError::Permanent(anyhow!(other)),
    }
}

/// Processes one inbound envelope synchronously (zero `.await` while holding `&PeerStore`).
///
/// Marks `msg_id` as seen ONLY after processing succeeds so transient SQLite errors
/// never permanently discard an envelope.
pub fn process_incoming_envelope(
    rt: &ModestyRuntime,
    identity: &PeerIdentity,
    store: &PeerStore,
    allow_http_local: bool,
    env: &OuterEnvelope,
    pending_reply: &mut Option<PendingRelaySend>,
) -> std::result::Result<InboundOutcome, ProcessEnvelopeError> {
    if env.to != identity.peer_id() {
        return Err(ProcessEnvelopeError::Permanent(anyhow!(
            "envelope recipient '{}' does not match local peer '{}'",
            env.to,
            identity.peer_id()
        )));
    }
    env.validate_basic().map_err(classify_peer_err)?;
    let now = Utc::now().timestamp();
    env.validate_timestamp(now, true)
        .map_err(classify_peer_err)?;

    // Check dedup first without inserting; insert only after processing succeeds.
    if store.is_msg_seen(&env.msg_id).map_err(classify_peer_err)? {
        return Ok(InboundOutcome::Duplicate);
    }

    let blocked = store.is_blocked(&env.from).map_err(classify_peer_err)?;
    // What keeps a team going comes in from a blocked person too, see below.
    let contact_opt = store
        .contact_in_teams(&env.from)
        .map_err(classify_peer_err)?
        .map(|c| (c.status == PeerStatus::Blocked, c));
    let outcome = match contact_opt {
        Some((true, _)) => {
            audit_peer_event(
                rt,
                "peer_drop_blocked",
                &env.from,
                &env.msg_id,
                "unknown",
                false,
            );
            InboundOutcome::DroppedBlocked
        }
        // Somebody the owner blocked in a team, with a link to get in touch.
        None if blocked => {
            audit_peer_event(
                rt,
                "peer_drop_blocked",
                &env.from,
                &env.msg_id,
                "unknown",
                false,
            );
            InboundOutcome::DroppedBlocked
        }
        None => {
            let expected = store.has_active_invite().map_err(classify_peer_err)?
                || store.has_open_door(now).map_err(classify_peer_err)?;
            if !expected {
                audit_peer_event(
                    rt,
                    "peer_drop_unknown",
                    &env.from,
                    &env.msg_id,
                    "unknown",
                    false,
                );
                InboundOutcome::DroppedUnknown
            } else {
                let opened =
                    open_hello_envelope(identity, env, allow_http_local, |inv| {
                        match store.door_of_token(inv, now)? {
                            Some(_) => Ok(()),
                            None => store.validate_invite(inv).map(|_| ()),
                        }
                    });
                match opened {
                    Ok((payload, card)) => {
                        let inv_token = payload.invite_token.as_deref().unwrap_or("");
                        let door = store
                            .door_of_token(inv_token, now)
                            .map_err(classify_peer_err)?;
                        let default_tier = match door {
                            Some(_) => TrustTier::AskFirst,
                            None => {
                                store
                                    .validate_invite(inv_token)
                                    .map_err(classify_peer_err)?
                                    .default_tier
                            }
                        };
                        let contact = PeerContact {
                            peer_id: card.id.clone(),
                            display_name: card.name.clone(),
                            relay_url: card.relay.clone(),
                            id_pk: card.ik.clone(),
                            enc_pk: card.ek.clone(),
                            trust_tier: default_tier,
                            allowed_scope: None,
                            status: PeerStatus::PendingInbound,
                            max_auto_hops: DEFAULT_MAX_HOPS,
                            created_at: now,
                            last_seen_at: Some(now),
                        };
                        if let Some(door) = door {
                            let who = Arriving {
                                env,
                                hello: &payload,
                                contact,
                                door,
                            };
                            let outcome = arrive(rt, identity, store, who, pending_reply)
                                .map_err(classify_peer_err)?;
                            store
                                .mark_msg_seen(&env.msg_id)
                                .map_err(classify_peer_err)?;
                            return Ok(outcome);
                        }
                        store.upsert_contact(&contact).map_err(classify_peer_err)?;

                        let artifacts_json = json!({
                            "invite_token": inv_token,
                            "card_uri": payload.card_uri,
                        })
                        .to_string();
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: card.id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: MessageKind::Hello,
                            hop: payload.hop,
                            status: "pending_approval".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json,
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_hello_received",
                            &card.id,
                            &env.msg_id,
                            MessageKind::Hello.as_str(),
                            true,
                        );
                        InboundOutcome::HelloPending { peer_id: card.id }
                    }
                    Err(e) => {
                        debug!(
                            from = %env.from,
                            msg_id = %env.msg_id,
                            error = %e,
                            "dropped invalid envelope from unknown sender"
                        );
                        audit_peer_event(
                            rt,
                            "peer_drop_unknown",
                            &env.from,
                            &env.msg_id,
                            "unknown",
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    }
                }
            }
        }
        Some((_, contact)) => {
            let payload =
                open_envelope(identity, &contact.id_pk, env).map_err(classify_peer_err)?;
            let kind_str = payload.kind.as_str();
            if blocked
                && !store
                    .may_come_in(payload.kind, &payload.thread_id)
                    .map_err(classify_peer_err)?
            {
                audit_peer_event(
                    rt,
                    "peer_drop_blocked",
                    &contact.peer_id,
                    &env.msg_id,
                    kind_str,
                    false,
                );
                store
                    .mark_msg_seen(&env.msg_id)
                    .map_err(classify_peer_err)?;
                return Ok(InboundOutcome::DroppedBlocked);
            }
            let of_a_team = matches!(payload.kind, MessageKind::Project | MessageKind::Hello);
            if !of_a_team
                && store
                    .is_guest(&contact.peer_id)
                    .map_err(classify_peer_err)?
            {
                // A guest is in a team and nothing else: no messages to the owner or Modesty.
                audit_peer_event(
                    rt,
                    "peer_drop_guest",
                    &contact.peer_id,
                    &env.msg_id,
                    kind_str,
                    false,
                );
                store
                    .mark_msg_seen(&env.msg_id)
                    .map_err(classify_peer_err)?;
                return Ok(InboundOutcome::DroppedUnknown);
            }
            match payload.kind {
                MessageKind::HelloAck => {
                    if contact.status == PeerStatus::PendingOutbound {
                        store
                            .approve_contact(&contact.peer_id)
                            .map_err(classify_peer_err)?;
                        let _ = store.touch_contact_seen(&contact.peer_id);
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: contact.peer_id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: MessageKind::HelloAck,
                            hop: payload.hop,
                            status: "delivered".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json: "[]".to_string(),
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_handshake_complete",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            true,
                        );
                        InboundOutcome::HandshakeComplete {
                            peer_id: contact.peer_id,
                            project_id: None,
                        }
                    } else {
                        audit_peer_event(
                            rt,
                            "peer_drop_unexpected_hello_ack",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    }
                }
                MessageKind::Ping => {
                    store
                        .touch_contact_seen(&contact.peer_id)
                        .map_err(classify_peer_err)?;
                    if contact.status == PeerStatus::Active {
                        let mut meta = PayloadMeta::default();
                        if let Some(name) = payload.meta.name() {
                            if store
                                .take_name_of(identity.peer_id(), &contact.peer_id, name, now)
                                .map_err(classify_peer_err)?
                            {
                                meta = PayloadMeta::repeating(name);
                                let cfg = load_peer_config(&rt.data_dir_path());
                                if let Some((own, you)) = own_name(&cfg).zip(payload.meta.you()) {
                                    store
                                        .owner_is_called(&contact.peer_id, you, own)
                                        .map_err(classify_peer_err)?;
                                }
                                projects::changed();
                            }
                        }
                        let pong_payload = InnerPayload {
                            kind: MessageKind::Pong,
                            thread_id: payload.thread_id.clone(),
                            hop: payload.hop.saturating_add(1),
                            max_hops: payload.max_hops,
                            reply_to: Some(env.msg_id.clone()),
                            subject: None,
                            body: String::new(),
                            artifacts: Vec::new(),
                            meta,
                            card_uri: None,
                            invite_token: None,
                        };
                        match seal_envelope(
                            identity,
                            &contact.peer_id,
                            &contact.enc_pk,
                            &pong_payload,
                            DEFAULT_PING_PONG_TTL_SECS,
                        ) {
                            Ok(pong_env) => {
                                // Leave `pending_reply` populated so the async worker sends it!
                                *pending_reply = Some(PendingRelaySend {
                                    relay_url: contact.relay_url.clone(),
                                    envelope: pong_env,
                                });
                            }
                            Err(e) => {
                                warn!(
                                    peer_id = %contact.peer_id,
                                    error = %e,
                                    "failed to seal Pong reply"
                                );
                            }
                        }
                    }
                    InboundOutcome::PingReceived {
                        peer_id: contact.peer_id,
                    }
                }
                MessageKind::Pong => {
                    store
                        .touch_contact_seen(&contact.peer_id)
                        .map_err(classify_peer_err)?;
                    if let Some(name) = payload.meta.name() {
                        store
                            .name_known(&contact.peer_id, name)
                            .map_err(classify_peer_err)?;
                    }
                    InboundOutcome::PongReceived {
                        peer_id: contact.peer_id,
                    }
                }
                MessageKind::Stop => {
                    if contact.status != PeerStatus::Active {
                        audit_peer_event(
                            rt,
                            "peer_drop_inactive",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    } else {
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: contact.peer_id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: MessageKind::Stop,
                            hop: payload.hop,
                            status: "stopped".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json: serde_json::to_string(&payload.artifacts)
                                .unwrap_or_else(|_| "[]".to_string()),
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_thread_stopped",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            true,
                        );
                        InboundOutcome::ThreadStopped {
                            peer_id: contact.peer_id,
                        }
                    }
                }
                MessageKind::Question
                | MessageKind::Reply
                | MessageKind::TaskHandoff
                | MessageKind::Artifact => {
                    if contact.status != PeerStatus::Active {
                        audit_peer_event(
                            rt,
                            "peer_drop_inactive",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    } else {
                        store
                            .touch_contact_seen(&contact.peer_id)
                            .map_err(classify_peer_err)?;
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: contact.peer_id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: payload.kind,
                            hop: payload.hop,
                            status: "received".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json: serde_json::to_string(&payload.artifacts)
                                .unwrap_or_else(|_| "[]".to_string()),
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_message_received",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            true,
                        );

                        let auto_reply =
                            if matches!(payload.kind, MessageKind::Question | MessageKind::Reply) {
                                Some(AutoReplyTrigger {
                                    peer_id: contact.peer_id.clone(),
                                    thread_id: payload.thread_id.clone(),
                                    msg_id: env.msg_id.clone(),
                                    is_reply: payload.kind == MessageKind::Reply,
                                    hop: payload.hop,
                                    max_hops: payload.max_hops,
                                    subject: payload.subject.clone(),
                                    body: payload.body.clone(),
                                })
                            } else {
                                None
                            };

                        InboundOutcome::MessageReceived(Box::new(ReceivedMessage {
                            peer_id: contact.peer_id,
                            msg_id: env.msg_id.clone(),
                            kind: kind_str.to_string(),
                            thread_id: payload.thread_id.clone(),
                            // Tell the owner at once unless Modesty may answer by itself; then
                            // wait and see whether it can.
                            tell_owner_now: auto_reply.is_none()
                                || payload.kind == MessageKind::Reply
                                || contact.trust_tier == TrustTier::AskFirst,
                            auto_reply,
                        }))
                    }
                }
                MessageKind::Project => {
                    if contact.status != PeerStatus::Active {
                        audit_peer_event(
                            rt,
                            "peer_drop_inactive",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    } else {
                        store
                            .touch_contact_seen(&contact.peer_id)
                            .map_err(classify_peer_err)?;
                        let heard = projects::receive_note(
                            &rt.data_dir_path(),
                            identity.peer_id(),
                            store,
                            &contact,
                            &payload,
                        )
                        .map_err(classify_peer_err)?;
                        let project = store
                            .get_project(&payload.thread_id)
                            .map_err(classify_peer_err)?;
                        let project_id = payload.thread_id.clone();
                        let then = if heard.wants_link {
                            Some(After::GiveLink {
                                project_id,
                                to: contact.peer_id.clone(),
                            })
                        } else if !heard.questions.is_empty() {
                            Some(After::AnswerTags {
                                project_id,
                                messages: heard.questions,
                            })
                        } else {
                            None
                        };
                        InboundOutcome::Project {
                            then,
                            note: heard.alert.zip(project).map(|(alert, project)| {
                                // A file from one person is news from that person.
                                if project.pair {
                                    return PersonNote::Message {
                                        thread_id: project.project_id,
                                    };
                                }
                                PersonNote::Project {
                                    project_id: project.project_id,
                                    title: project.title,
                                    alert,
                                }
                            }),
                        }
                    }
                }
                MessageKind::Hello => {
                    let inv_token = payload
                        .invite_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let door = match inv_token {
                        Some(inv) => store.door_of_token(inv, now).map_err(classify_peer_err)?,
                        None => None,
                    };
                    match (contact.status, inv_token) {
                        // The link of a team, used by somebody who is known already.
                        (_, Some(_)) if door.is_some() => match door {
                            Some(door) => {
                                store
                                    .touch_contact_seen(&contact.peer_id)
                                    .map_err(classify_peer_err)?;
                                let who = Arriving {
                                    env,
                                    hello: &payload,
                                    contact,
                                    door,
                                };
                                arrive(rt, identity, store, who, pending_reply)
                                    .map_err(classify_peer_err)?
                            }
                            None => InboundOutcome::DroppedUnknown,
                        },
                        // Mutual/simultaneous add: we already explicitly added this peer
                        // (PendingOutbound) and they sent a cryptographically signed Hello
                        // carrying a valid single-use invite token from us. Complete the
                        // handshake automatically and send HelloAck so neither side deadlocks.
                        (PeerStatus::PendingOutbound, Some(inv))
                            if store.consume_invite(inv, &contact.peer_id).is_ok() =>
                        {
                            let project_id = store
                                .project_of_invite(inv)
                                .map_err(classify_peer_err)?
                                .map(|p| p.project_id);
                            accept_hello(
                                rt,
                                identity,
                                store,
                                env,
                                &payload,
                                &contact,
                                pending_reply,
                            )
                            .map_err(classify_peer_err)?;
                            InboundOutcome::HandshakeComplete {
                                peer_id: contact.peer_id,
                                project_id,
                            }
                        }
                        // Refreshed Hello while still PendingInbound (e.g. peer re-sent with a
                        // fresh invite after an earlier invite expired).
                        (PeerStatus::PendingInbound, Some(inv))
                            if store.validate_invite(inv).is_ok() =>
                        {
                            store
                                .touch_contact_seen(&contact.peer_id)
                                .map_err(classify_peer_err)?;
                            let artifacts_json = json!({
                                "invite_token": inv,
                                "card_uri": payload.card_uri,
                            })
                            .to_string();
                            let row = PeerMessageRow {
                                msg_id: env.msg_id.clone(),
                                thread_id: payload.thread_id.clone(),
                                peer_id: contact.peer_id.clone(),
                                direction: MessageDirection::Inbound,
                                kind: MessageKind::Hello,
                                hop: payload.hop,
                                status: "pending_approval".to_string(),
                                subject: payload.subject.clone(),
                                body: payload.body.clone(),
                                artifacts_json,
                                created_at: now,
                                delivered_at: Some(now),
                            };
                            store.save_message(&row).map_err(classify_peer_err)?;
                            audit_peer_event(
                                rt,
                                "peer_hello_received",
                                &contact.peer_id,
                                &env.msg_id,
                                kind_str,
                                true,
                            );
                            InboundOutcome::HelloPending {
                                peer_id: contact.peer_id,
                            }
                        }
                        // Someone the owner knows already opened the link of a project.
                        (PeerStatus::Active, Some(inv))
                            if store.project_of_invite(inv).is_ok_and(|p| p.is_some())
                                && store.consume_invite(inv, &contact.peer_id).is_ok() =>
                        {
                            if let Some(project) =
                                store.project_of_invite(inv).map_err(classify_peer_err)?
                            {
                                store
                                    .invite_to_project(
                                        identity.peer_id(),
                                        &project.project_id,
                                        &contact,
                                    )
                                    .map_err(classify_peer_err)?;
                                projects::changed();
                            }
                            InboundOutcome::quiet()
                        }
                        _ => {
                            audit_peer_event(
                                rt,
                                "peer_drop_duplicate_hello",
                                &contact.peer_id,
                                &env.msg_id,
                                kind_str,
                                false,
                            );
                            InboundOutcome::DroppedUnknown
                        }
                    }
                }
                MessageKind::RpcRequest
                | MessageKind::RpcResponse
                | MessageKind::RpcStreamChunk
                | MessageKind::RpcStreamEnd
                | MessageKind::RpcRequestChunk
                | MessageKind::RpcRequestEnd => {
                    audit_peer_event(
                        rt,
                        "peer_drop_tunnel_rpc_on_peer_mailbox",
                        &contact.peer_id,
                        &env.msg_id,
                        kind_str,
                        false,
                    );
                    InboundOutcome::DroppedUnknown
                }
            }
        }
    };

    // Persist dedup marker only after processing succeeded.
    store
        .mark_msg_seen(&env.msg_id)
        .map_err(classify_peer_err)?;
    Ok(outcome)
}

/// Connects with somebody whose Hello needs no further yes, and answers it.
pub(crate) fn accept_hello(
    rt: &ModestyRuntime,
    identity: &PeerIdentity,
    store: &PeerStore,
    env: &OuterEnvelope,
    hello: &InnerPayload,
    contact: &PeerContact,
    pending_reply: &mut Option<PendingRelaySend>,
) -> modesty_peer::Result<()> {
    let now = Utc::now().timestamp();
    store.approve_contact(&contact.peer_id)?;
    store.save_message(&PeerMessageRow {
        msg_id: env.msg_id.clone(),
        thread_id: hello.thread_id.clone(),
        peer_id: contact.peer_id.clone(),
        direction: MessageDirection::Inbound,
        kind: MessageKind::Hello,
        hop: hello.hop,
        status: "approved".to_string(),
        subject: hello.subject.clone(),
        body: hello.body.clone(),
        artifacts_json: "[]".to_string(),
        created_at: now,
        delivered_at: Some(now),
    })?;
    let cfg = load_peer_config(&rt.data_dir_path());
    let ack = InnerPayload {
        kind: MessageKind::HelloAck,
        thread_id: hello.thread_id.clone(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: Some(env.msg_id.clone()),
        subject: Some("Handshake accepted".to_string()),
        body: format!("{} accepted your connection.", cfg.display_name),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    match seal_envelope(
        identity,
        &contact.peer_id,
        &contact.enc_pk,
        &ack,
        MAX_TTL_SECS,
    ) {
        Ok(envelope) => {
            *pending_reply = Some(PendingRelaySend {
                relay_url: contact.relay_url.clone(),
                envelope,
            });
        }
        Err(e) => warn!(peer_id = %contact.peer_id, error = %e, "failed to seal HelloAck reply"),
    }
    audit_peer_event(
        rt,
        "peer_handshake_complete",
        &contact.peer_id,
        &env.msg_id,
        MessageKind::Hello.as_str(),
        true,
    );
    Ok(())
}

/// Asks a new contact into the project whose link they used. Only after the answer to their
/// Hello is on its way: an invitation that arrives before it comes from a stranger.
pub(crate) fn invite_by_link(data_dir: &Path, project_id: &str, peer_id: &str) {
    let invite = || -> anyhow::Result<()> {
        let (identity, store) = open_identity_and_store(data_dir)?;
        if let Some(contact) = store.get_contact(peer_id)? {
            store.invite_to_project(identity.peer_id(), project_id, &contact)?;
        }
        Ok(())
    };
    match invite() {
        Ok(()) => projects::changed(),
        Err(e) => warn!(error = %e, "could not ask a new contact into a project"),
    }
}

// ---------------------------------------------------------------------------
// 4. Per-data-dir background SSE inbox worker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct PeerWorkerStatus {
    pub running: bool,
    pub connected: bool,
    pub relay_url: Option<String>,
    pub last_error: Option<String>,
    pub last_seq_id: Option<i64>,
}

struct WorkerSlot {
    relay_url: String,
    allow_http_local: bool,
    shutdown_tx: watch::Sender<bool>,
    status: Arc<TokioMutex<PeerWorkerStatus>>,
    handle: JoinHandle<()>,
    /// Sends changes to shared projects.
    outgoing: JoinHandle<()>,
}

impl WorkerSlot {
    fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        self.handle.abort();
        self.outgoing.abort();
    }
}

/// Per-gateway registry of active peer SSE inbox workers (owned by [`crate::AppState`]).
#[derive(Default)]
pub struct PeerWorkerRegistry {
    slots: TokioMutex<HashMap<PathBuf, WorkerSlot>>,
}

impl Drop for PeerWorkerRegistry {
    fn drop(&mut self) {
        if let Ok(mut reg) = self.slots.try_lock() {
            for (_, slot) in reg.drain() {
                slot.stop();
            }
        }
    }
}

impl PeerWorkerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn worker_status(&self, data_dir: &Path) -> PeerWorkerStatus {
        let status_arc = {
            let reg = self.slots.lock().await;
            reg.get(data_dir).map(|slot| slot.status.clone())
        };
        match status_arc {
            Some(arc) => arc.lock().await.clone(),
            None => PeerWorkerStatus::default(),
        }
    }

    pub async fn stop_peer_worker(&self, data_dir: &Path) {
        let slot_opt = {
            let mut reg = self.slots.lock().await;
            reg.remove(data_dir)
        };
        if let Some(slot) = slot_opt {
            slot.stop();
            let mut st = slot.status.lock().await;
            st.running = false;
            st.connected = false;
        }
    }

    pub async fn ensure_peer_worker_started(&self, rt: Arc<ModestyRuntime>) {
        let data_dir = rt.data_dir_path();
        if !rt.config.extension_controls.peers_enabled {
            self.stop_peer_worker(&data_dir).await;
            return;
        }
        let cfg = load_peer_config(&data_dir);

        if !cfg.enabled || cfg.relay_url.trim().is_empty() {
            self.stop_peer_worker(&data_dir).await;
            return;
        }

        let relay_url = cfg.relay_url.trim().trim_end_matches('/').to_string();
        let allow_http_local = cfg.allow_http_local;

        let mut reg = self.slots.lock().await;
        if let Some(existing) = reg.get(&data_dir) {
            if existing.relay_url == relay_url
                && existing.allow_http_local == allow_http_local
                && !existing.handle.is_finished()
            {
                return;
            }
            if let Some(old) = reg.remove(&data_dir) {
                old.stop();
            }
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let status = Arc::new(TokioMutex::new(PeerWorkerStatus {
            running: true,
            connected: false,
            relay_url: Some(relay_url.clone()),
            last_error: None,
            last_seq_id: None,
        }));

        let outgoing = tokio::spawn(projects::run_outgoing(rt.clone(), shutdown_rx.clone()));
        let task_status = status.clone();
        let task_relay_url = relay_url.clone();
        let handle = tokio::spawn(async move {
            run_peer_worker_loop(
                rt,
                task_relay_url,
                allow_http_local,
                shutdown_rx,
                task_status,
            )
            .await;
        });

        reg.insert(
            data_dir,
            WorkerSlot {
                relay_url,
                allow_http_local,
                shutdown_tx,
                status,
                handle,
                outgoing,
            },
        );
    }
}

/// Whether the owner hears about a message that Modesty was allowed to answer by itself.
/// They do when it did not: only the owner knows, a limit was reached, or the model failed.
fn owner_should_know(answer: &Result<PeerAnswer>) -> bool {
    !matches!(answer, Ok(PeerAnswer::Sent(_) | PeerAnswer::Nothing))
}

/// Sends a phone notification about a contact without holding up the mailbox.
fn tell_owner(rt: &Arc<ModestyRuntime>, peer_id: &str, note: PersonNote) {
    let data_dir = rt.data_dir_path();
    let name = open_identity_and_store(&data_dir)
        .ok()
        .and_then(|(_, store)| store.get_contact(peer_id).ok().flatten())
        .map(|c| c.display_name)
        .unwrap_or_default();
    tokio::spawn(push::notify_person(
        data_dir,
        name,
        peer_id.to_string(),
        note,
    ));
}

#[derive(Debug, Default)]
struct ParsedSseEvent {
    id: Option<String>,
    event: Option<String>,
    data: Vec<String>,
}

/// Finds the earliest `\r\n\r\n` or `\n\n` delimiter inside a raw byte buffer
/// so multi-byte UTF-8 characters split across TCP chunks are never corrupted.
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

async fn run_peer_worker_loop(
    rt: Arc<ModestyRuntime>,
    relay_url: String,
    allow_http_local: bool,
    mut shutdown: watch::Receiver<bool>,
    status: Arc<TokioMutex<PeerWorkerStatus>>,
) {
    let sse_client = peer_sse_client();
    let api_client = peer_http_client();
    let data_dir = rt.data_dir_path();
    let mut backoff_secs = SSE_INITIAL_BACKOFF_SECS;
    let mut last_seq_id: Option<i64> = None;

    loop {
        if *shutdown.borrow() {
            break;
        }

        let identity = match open_identity_and_store(&data_dir) {
            Ok((id, _)) => id,
            Err(e) => {
                warn!(error = %e, "peer worker failed to load identity/store");
                {
                    let mut st = status.lock().await;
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

        let base_url = match validate_and_resolve_relay_url(&relay_url, allow_http_local).await {
            Ok(b) => b,
            Err(e) => {
                warn!(relay = %relay_url, error = %e, "peer worker relay URL validation failed");
                {
                    let mut st = status.lock().await;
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
                    warn!(relay = %base_url, error = %e, "peer worker auth failed");
                    {
                        let mut st = status.lock().await;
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
            Ok(r) => r,
            Err(e) => {
                warn!(relay = %base_url, error = %e, "peer worker SSE connect failed");
                {
                    let mut st = status.lock().await;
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

        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            warn!(relay = %base_url, status = %code, "peer worker SSE stream rejected");
            {
                let mut st = status.lock().await;
                st.connected = false;
                st.last_error = Some(format!("SSE HTTP {code}: {body}"));
            }
            if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                break;
            }
            backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
            continue;
        }

        backoff_secs = SSE_INITIAL_BACKOFF_SECS;
        info!(relay = %base_url, peer_id = %identity.peer_id(), "peer SSE stream connected");
        {
            let mut st = status.lock().await;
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
                stream_err = Some("SSE buffer exceeded maximum size".to_string());
                break;
            }

            while let Some((idx, delim_len)) = find_sse_delimiter_bytes(&raw_buf) {
                let block_bytes: Vec<u8> = raw_buf.drain(..idx + delim_len).collect();
                let block_str = match std::str::from_utf8(&block_bytes[..idx]) {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(error = %e, "non-UTF8 SSE event block dropped");
                        continue;
                    }
                };

                let Some(ev) = parse_sse_block(block_str) else {
                    continue;
                };

                let parsed_seq = ev.id.as_deref().and_then(|s| s.trim().parse::<i64>().ok());
                if ev.event.as_deref() != Some("envelope") {
                    if let Some(seq) = parsed_seq {
                        last_seq_id = Some(seq);
                        let mut st = status.lock().await;
                        st.last_seq_id = Some(seq);
                    }
                    continue;
                }

                let data_str = ev.data.join("\n");
                let env: OuterEnvelope = match serde_json::from_str(&data_str) {
                    Ok(e) => e,
                    Err(e) => {
                        warn!(error = %e, "failed to decode SSE envelope JSON");
                        continue;
                    }
                };

                let msg_id = env.msg_id.clone();
                let mut pending_reply: Option<PendingRelaySend> = None;
                let mut auto_reply_trigger: Option<(AutoReplyTrigger, Option<PersonNote>)> = None;
                let mut should_ack = false;
                let mut link_used: Option<(String, String)> = None;
                let mut after: Option<After> = None;

                // Open PeerStore tightly inside a sync block so it is dropped before any `.await`.
                let proc_res = {
                    match open_identity_and_store(&data_dir) {
                        Ok((_id, store)) => process_incoming_envelope(
                            &rt,
                            &identity,
                            &store,
                            allow_http_local,
                            &env,
                            &mut pending_reply,
                        ),
                        Err(e) => Err(ProcessEnvelopeError::Transient(e)),
                    }
                };

                match proc_res {
                    Ok(outcome) => {
                        info!(msg_id = %msg_id, outcome = ?outcome, "processed incoming peer envelope");
                        match outcome {
                            InboundOutcome::MessageReceived(received) => {
                                let ReceivedMessage {
                                    peer_id,
                                    thread_id,
                                    tell_owner_now,
                                    auto_reply,
                                    ..
                                } = *received;
                                let note = PersonNote::Message { thread_id };
                                if tell_owner_now {
                                    tell_owner(&rt, &peer_id, note);
                                    auto_reply_trigger = auto_reply.map(|t| (t, None));
                                } else {
                                    auto_reply_trigger = auto_reply.map(|t| (t, Some(note)));
                                }
                            }
                            InboundOutcome::HelloPending { peer_id } => {
                                tell_owner(&rt, &peer_id, PersonNote::WantsToConnect);
                            }
                            InboundOutcome::HandshakeComplete {
                                peer_id,
                                project_id,
                            } => {
                                // With a link, the owner hears that they are in the team.
                                if project_id.is_none() {
                                    tell_owner(&rt, &peer_id, PersonNote::Connected);
                                }
                                link_used = project_id.map(|id| (id, peer_id));
                            }
                            InboundOutcome::Project { note, then } => {
                                if let Some(note) = note {
                                    tell_owner(&rt, &env.from, note);
                                }
                                after = then;
                            }
                            _ => {}
                        }
                        should_ack = true;
                    }
                    Err(ProcessEnvelopeError::Permanent(e)) => {
                        warn!(msg_id = %msg_id, error = %e, "permanently rejected incoming peer envelope");
                        should_ack = true;
                    }
                    Err(ProcessEnvelopeError::Transient(e)) => {
                        warn!(msg_id = %msg_id, error = %e, "transient error processing envelope; skipping ACK for retry");
                        let mut st = status.lock().await;
                        st.last_error = Some(e.to_string());
                    }
                }

                // Deliver deferred reply envelope (e.g. Pong) outside the store borrow.
                if let Some(reply) = pending_reply {
                    if let Err(e) = relay_post_envelope(
                        &api_client,
                        &reply.relay_url,
                        allow_http_local,
                        &reply.envelope,
                    )
                    .await
                    {
                        warn!(error = %e, "failed to deliver deferred peer reply envelope");
                    }
                }
                if let Some((project_id, peer_id)) = link_used {
                    invite_by_link(&data_dir, &project_id, &peer_id);
                }
                match after {
                    Some(After::Brief(id)) => {
                        tokio::spawn(team_link::brief(rt.clone(), id));
                    }
                    Some(After::GiveLink { project_id, to }) => {
                        tokio::spawn(team_link::give_link(rt.clone(), project_id, to));
                    }
                    Some(After::AnswerTags {
                        project_id,
                        messages,
                    }) => {
                        tokio::spawn(answer_tags(
                            rt.clone(),
                            env.from.clone(),
                            project_id,
                            messages,
                        ));
                    }
                    None => {}
                }

                if should_ack {
                    let ids = [msg_id];
                    let ack_ok = match relay_ack_inner(&api_client, &base_url, &token, &ids).await {
                        Ok(_) => true,
                        Err(AckError::Unauthorized) => {
                            // Session token expired while stream was open — re-auth once and retry ACK.
                            match relay_authenticate(
                                &api_client,
                                &base_url,
                                allow_http_local,
                                &identity,
                            )
                            .await
                            {
                                Ok(new_tok) => {
                                    token = new_tok;
                                    relay_ack_inner(&api_client, &base_url, &token, &ids)
                                        .await
                                        .is_ok()
                                }
                                Err(e) => {
                                    warn!(error = %e, "re-auth for peer ACK failed");
                                    false
                                }
                            }
                        }
                        Err(AckError::Other(e)) => {
                            warn!(relay = %base_url, error = %e, "failed to ACK relay message");
                            false
                        }
                    };

                    if ack_ok {
                        if let Some(seq) = parsed_seq {
                            last_seq_id = Some(seq);
                            let mut st = status.lock().await;
                            st.last_seq_id = Some(seq);
                        }
                    }
                }

                if let Some((trig, later)) = auto_reply_trigger {
                    let rt = rt.clone();
                    tokio::spawn(async move {
                        let peer_id = trig.peer_id.clone();
                        let answer = modesty_core::peers::answer_peer_message(
                            rt.clone(),
                            modesty_core::peers::PeerAnswerInput {
                                peer_id: trig.peer_id,
                                thread_id: trig.thread_id,
                                incoming_msg_id: trig.msg_id,
                                incoming_is_reply: trig.is_reply,
                                incoming_hop: trig.hop,
                                incoming_max_hops: trig.max_hops,
                                incoming_subject: trig.subject,
                                incoming_body: trig.body,
                            },
                        )
                        .await;
                        if let Err(e) = &answer {
                            warn!(error = %e, "could not answer a contact's message");
                        }
                        if let Some(note) = later {
                            if owner_should_know(&answer) {
                                tell_owner(&rt, &peer_id, note);
                            }
                        }
                    });
                }
            }
        }

        if *shutdown.borrow() {
            break;
        }

        {
            let mut st = status.lock().await;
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

    let mut st = status.lock().await;
    st.running = false;
    st.connected = false;
}

/// Lets the owner's Modesty answer the messages that tag it, one after the other, and tells the
/// owner about what it could not settle.
async fn answer_tags(
    rt: Arc<ModestyRuntime>,
    from: String,
    project_id: String,
    messages: Vec<String>,
) {
    for message in messages {
        let answer = projects::answer_tag(rt.clone(), &project_id, &message).await;
        if let Err(e) = &answer {
            warn!(error = %e, "Modesty could not answer a tag");
        }
        if matches!(answer, Ok(TagAnswer::Said | TagAnswer::Nothing)) {
            continue;
        }
        let only_the_owner = matches!(answer, Ok(TagAnswer::OwnerIsAsked));
        match tag_note(&rt, &project_id, &message, only_the_owner) {
            Ok(Some(note)) => tell_owner(&rt, &from, note),
            Ok(None) => {}
            Err(e) => warn!(error = %e, "could not tell the owner about a tag"),
        }
    }
}

fn tag_note(
    rt: &ModestyRuntime,
    project_id: &str,
    message: &str,
    only_the_owner: bool,
) -> Result<Option<PersonNote>> {
    let (_, store) = open_identity_and_store(&rt.data_dir_path())?;
    let (Some(project), Some(message)) = (
        store.get_project(project_id)?,
        store.project_entry(project_id, message)?,
    ) else {
        return Ok(None);
    };
    let name = store
        .project_names(project_id)?
        .into_iter()
        .find(|(id, _)| *id == message.author)
        .map(|(_, name)| name)
        .unwrap_or_default();
    Ok(Some(PersonNote::Project {
        project_id: project.project_id,
        title: project.title,
        alert: match only_the_owner {
            true => ProjectAlert::OnlyYou { name },
            false => ProjectAlert::Tagged { name },
        },
    }))
}

async fn sleep_or_shutdown(shutdown: &mut watch::Receiver<bool>, secs: u64) -> bool {
    tokio::select! {
        _ = shutdown.changed() => true,
        _ = tokio::time::sleep(Duration::from_secs(secs)) => *shutdown.borrow(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_hears_about_what_modesty_did_not_settle() {
        assert!(!owner_should_know(&Ok(PeerAnswer::Sent("m".to_string()))));
        assert!(!owner_should_know(&Ok(PeerAnswer::Nothing)));
        assert!(owner_should_know(&Ok(PeerAnswer::Suggested(
            "m".to_string()
        ))));
        assert!(owner_should_know(&Ok(PeerAnswer::NeedsOwner)));
        assert!(owner_should_know(&Err(anyhow!("no model"))));
    }

    #[test]
    fn a_logged_outcome_has_no_message_text() {
        let trigger = AutoReplyTrigger {
            peer_id: "m1_bob".to_string(),
            thread_id: "thr_1".to_string(),
            msg_id: "m1".to_string(),
            is_reply: false,
            hop: 0,
            max_hops: 6,
            subject: Some("PRIVATE".to_string()),
            body: "PRIVATE".to_string(),
        };
        assert!(!format!("{trigger:?}").contains("PRIVATE"));
    }
}
