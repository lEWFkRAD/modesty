//! Client diagnostics intake endpoint.
//!
//! Route:
//! - `POST /api/client-diagnostics` — store one client crash/diagnostic JSON
//!   payload verbatim on disk for later inspection.
//!
//! Auth is identical to every other `/api/*` route: the router-wide
//! `public_host_token_gate` middleware requires the paired-gateway token
//! (`Authorization: Bearer <token>`, session cookie, or media query token)
//! whenever the request arrives under the public host; loopback callers are
//! trusted, exactly as for `/api/chat`, `/api/sessions`, etc. This handler
//! adds no auth of its own and must never be exempted from that middleware.
//!
//! Payloads are stored byte-identical (no parse-and-reserialize) under
//! `~/modesty-diagnostics/` in the gateway user's home, one file per POST,
//! with a UTC-timestamped filename. The directory can be overridden with the
//! `MODESTY_DIAGNOSTICS_DIR` environment variable (used by tests).
//! Malformed JSON is rejected with 400 and nothing is written; bodies over
//! [`MAX_CLIENT_DIAGNOSTICS_BYTES`] are rejected with 413.

use std::path::PathBuf;

use axum::{body::Bytes, http::StatusCode, response::IntoResponse, Json};
use serde_json::json;

/// Crash/diagnostic JSON is small; anything past 5 MiB is not a client
/// diagnostic payload and is rejected rather than stored.
pub(crate) const MAX_CLIENT_DIAGNOSTICS_BYTES: usize = 5 * 1024 * 1024;

/// Directory that receives stored diagnostic payloads:
/// `$MODESTY_DIAGNOSTICS_DIR` when set, else `~/modesty-diagnostics`.
pub(crate) fn client_diagnostics_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MODESTY_DIAGNOSTICS_DIR") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("modesty-diagnostics")
}

/// Validate and store one diagnostic payload under `dir`, byte-identical.
/// Returns the stored filename on success; on rejection nothing is written.
pub(crate) fn store_client_diagnostics(
    dir: &std::path::Path,
    body: &[u8],
) -> Result<String, (StatusCode, String)> {
    if body.len() > MAX_CLIENT_DIAGNOSTICS_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "diagnostic payload too large: {} bytes (max {MAX_CLIENT_DIAGNOSTICS_BYTES})",
                body.len()
            ),
        ));
    }
    // Reject malformed JSON without writing anything. The parsed value is
    // discarded on purpose: the original bytes are what get stored.
    if serde_json::from_slice::<serde_json::Value>(body).is_err() {
        return Err((
            StatusCode::BAD_REQUEST,
            "request body is not valid JSON".to_string(),
        ));
    }
    std::fs::create_dir_all(dir).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to create diagnostics directory: {e}"),
        )
    })?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ");
    let filename = format!(
        "client-diagnostics-{stamp}-{}.json",
        uuid::Uuid::new_v4().simple()
    );
    std::fs::write(dir.join(&filename), body).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to store diagnostic payload: {e}"),
        )
    })?;
    Ok(filename)
}

pub(crate) async fn api_client_diagnostics(body: Bytes) -> impl IntoResponse {
    let dir = client_diagnostics_dir();
    match store_client_diagnostics(&dir, &body) {
        Ok(filename) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "id": filename,
                "filename": filename,
                "bytes": body.len(),
            })),
        )
            .into_response(),
        Err((status, msg)) => (
            status,
            Json(json!({
                "ok": false,
                "error": msg,
            })),
        )
            .into_response(),
    }
}
