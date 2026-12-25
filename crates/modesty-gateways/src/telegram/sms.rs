use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use axum::{
    extract::{Form, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
};
use modesty_core::{ModestyRuntime, StreamEvent};

use super::{gw_state, parse_str_csv, sms_sender_allowed, xml_escape};
use crate::{compute_twilio_signature, constant_time_eq, is_public_host};

/// Twilio SMS webhook (`POST /api/sms/twilio`) returning TwiML XML.
pub(crate) fn twilio_seen_sids() -> &'static std::sync::Mutex<std::collections::VecDeque<String>> {
    static SEEN: OnceLock<std::sync::Mutex<std::collections::VecDeque<String>>> = OnceLock::new();
    SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(512)))
}

pub(crate) fn check_and_record_twilio_sid(sid: &str) -> bool {
    if sid.is_empty() {
        return true;
    }
    let mut g = twilio_seen_sids().lock().unwrap_or_else(|e| e.into_inner());
    if g.iter().any(|s| s == sid) {
        return false;
    }
    if g.len() >= 1024 {
        g.pop_front();
    }
    g.push_back(sid.to_string());
    true
}

/// Verifies `X-Twilio-Signature` HMAC-SHA1 and fails closed (`503`) if Twilio
/// `auth_token` is not configured in the vault.
pub(crate) async fn api_sms_twilio(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Form(params): Form<BTreeMap<String, String>>,
) -> axum::response::Response {
    // Reject missing signature BEFORE touching disk/vault (prevents unauth reload DoS).
    let Some(sig) = headers
        .get("x-twilio-signature")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        let has_token = {
            let vault = rt.vault.read().await;
            vault
                .get_unscoped("sms", "auth_token")
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
        };
        if !has_token {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "Twilio SMS webhook not configured (missing sms/auth_token)",
            )
                .into_response();
        }
        return (StatusCode::FORBIDDEN, "missing X-Twilio-Signature").into_response();
    };

    let (mut auth_token, mut allowed) = {
        let vault = rt.vault.read().await;
        let tok = vault
            .get_unscoped("sms", "auth_token")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let allowed = parse_str_csv(vault.get_unscoped("sms", "allowed_from").unwrap_or(""));
        (tok, allowed)
    };
    if auth_token.is_none() {
        rt.reload_vault_from_disk().await;
        let vault = rt.vault.read().await;
        auth_token = vault
            .get_unscoped("sms", "auth_token")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        allowed = parse_str_csv(vault.get_unscoped("sms", "allowed_from").unwrap_or(""));
    }

    let Some(auth_token) = auth_token else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Twilio SMS webhook not configured (missing sms/auth_token)",
        )
            .into_response();
    };

    let webhook_url = std::env::var("MODESTY_TWILIO_WEBHOOK_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let scheme = headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if is_public_host(&headers) {
                        "https"
                    } else {
                        "http"
                    }
                });
            let host = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("localhost");
            let path_and_query = uri
                .path_and_query()
                .map(|pq| pq.as_str())
                .unwrap_or("/api/sms/twilio");
            format!("{scheme}://{host}{path_and_query}")
        });

    let expected_sig = compute_twilio_signature(&auth_token, &webhook_url, &params);
    if !constant_time_eq(expected_sig.as_bytes(), sig.as_bytes()) {
        return (StatusCode::FORBIDDEN, "invalid X-Twilio-Signature").into_response();
    }

    // Reject replayed Twilio webhooks by MessageSid / SmsSid
    if let Some(msid) = params
        .get("MessageSid")
        .or_else(|| params.get("SmsSid"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if !check_and_record_twilio_sid(msid) {
            return (StatusCode::CONFLICT, "duplicate MessageSid").into_response();
        }
    }

    let from = params
        .get("From")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let body = params
        .get("Body")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    // SMS turns run with the owner's tools, so a blank list lets nobody in.
    if !sms_sender_allowed(&allowed, &from) {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response></Response>".to_string();
        return ([(header::CONTENT_TYPE, "application/xml")], xml).into_response();
    }

    let lower = body.to_ascii_lowercase();
    let reply_text = if let Some(rest) = lower.strip_prefix("approve ") {
        let id = rest.trim();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.decide_approval(id, true, tx).await {
            Ok(out) => format!("Approved: {}", out.output),
            Err(e) => format!("Approve failed: {e}"),
        }
    } else if let Some(rest) = lower.strip_prefix("deny ") {
        let id = rest.trim();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.decide_approval(id, false, tx).await {
            Ok(_) => "Denied.".to_string(),
            Err(e) => format!("Deny failed: {e}"),
        }
    } else if lower == "/new" {
        let sid = rt.create_session().await;
        gw_state().lock().await.set_sms_session(from, sid.clone());
        format!(
            "New Modesty session started ({}).",
            &sid[..sid.len().min(8)]
        )
    } else if lower == "/good" || lower == "/bad" {
        let fb = if lower == "/good" { "good" } else { "bad" };
        let sid_opt = gw_state().lock().await.get_sms_session(&from);
        if let Some(sid) = sid_opt {
            let _ = rt.rsi.set_latest_feedback(&sid, fb);
            format!("Recorded RSI feedback: {fb}.")
        } else {
            "No active session yet.".to_string()
        }
    } else if lower == "/rsi" {
        let sc = rt.rsi.scorecard(500).unwrap_or_default();
        format!(
            "Modesty RSI: {} turns, {} TIR hops, {:.2} client tools/turn, {:.0} tok/s",
            sc.total_turns,
            sc.total_tir_hops,
            sc.mean_client_tools_per_turn,
            sc.median_decode_tok_s
        )
    } else {
        let sid = {
            let existing = gw_state().lock().await.get_sms_session(&from);
            match existing {
                Some(id) => id,
                None => {
                    let id = rt.create_session().await;
                    gw_state()
                        .lock()
                        .await
                        .set_sms_session(from.clone(), id.clone());
                    id
                }
            }
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.run_turn(&sid, &body, tx).await {
            Ok(trace) => {
                let mut reply = String::new();
                while let Ok(ev) = rx.try_recv() {
                    if let StreamEvent::ContentDelta { text } = ev {
                        reply.push_str(&text);
                    }
                }
                let pending = rt.effects.list_pending();
                if let Some(ap) = pending.iter().find(|p| p.session_id == sid) {
                    format!(
                        "{reply}\n\n[Approval needed] {}\nReply: APPROVE {} or DENY {}",
                        ap.summary, ap.id, ap.id
                    )
                } else {
                    format!(
                        "{reply}\n(TIR: {} hops · {:.0} tok/s)",
                        trace.tir_hops.len(),
                        trace.decode_tok_s
                    )
                }
            }
            Err(e) => format!("Modesty error: {e}"),
        }
    };

    let clipped: String = reply_text.chars().take(1500).collect();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response><Message>{}</Message></Response>",
        xml_escape(&clipped)
    );
    ([(header::CONTENT_TYPE, "application/xml")], xml).into_response()
}
