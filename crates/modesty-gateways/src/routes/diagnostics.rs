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

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use axum::{body::Bytes, extract::State, http::StatusCode, response::IntoResponse, Json};
use modesty_core::ModestyRuntime;
use modesty_secrets::SecretRedactor;
use serde_json::json;

/// Crash/diagnostic JSON is small; anything past 5 MiB is not a client
/// diagnostic payload and is rejected rather than stored.
pub(crate) const MAX_CLIENT_DIAGNOSTICS_BYTES: usize = 5 * 1024 * 1024;
/// Retention limits for stored diagnostic JSON files.
pub(crate) const MAX_CLIENT_DIAGNOSTICS_FILES: usize = 50;
pub(crate) const MAX_CLIENT_DIAGNOSTICS_TOTAL_BYTES: u64 = 25 * 1024 * 1024;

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

fn prune_old_diagnostics(dir: &std::path::Path, max_files: usize, max_total_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf, u64)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            if !name.starts_with("client-diagnostics-") || !name.ends_with(".json") {
                return None;
            }
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((name, e.path(), meta.len()))
        })
        .collect();
    // Filenames begin with UTC timestamp `client-diagnostics-YYYYMMDDTHHMMSSmmmZ-...`,
    // so lexicographical order sorts oldest first.
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut total_bytes: u64 = files.iter().map(|(_, _, sz)| *sz).sum();
    let mut remaining = files.len();
    for (_, path, sz) in files {
        if remaining <= max_files && total_bytes <= max_total_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            remaining = remaining.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(sz);
        }
    }
}

/// Validate, scrub any credentials with `redactor` (preserving exact bytes when clean),
/// enforce owner-only permissions (`0600`/`0700`), and prune old files past retention caps.
pub(crate) fn store_client_diagnostics_with_redactor(
    dir: &std::path::Path,
    body: &[u8],
    redactor: &SecretRedactor,
    max_files: usize,
    max_total_bytes: u64,
) -> Result<(String, usize), (StatusCode, String)> {
    if body.len() > MAX_CLIENT_DIAGNOSTICS_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "diagnostic payload too large: {} bytes (max {MAX_CLIENT_DIAGNOSTICS_BYTES})",
                body.len()
            ),
        ));
    }
    if serde_json::from_slice::<serde_json::Value>(body).is_err() {
        return Err((
            StatusCode::BAD_REQUEST,
            "request body is not valid JSON".to_string(),
        ));
    }
    let to_write: Cow<'_, [u8]> = match std::str::from_utf8(body) {
        Ok(text) => match redactor.scrub_cow(text) {
            Cow::Borrowed(_) => Cow::Borrowed(body),
            Cow::Owned(scrubbed) => Cow::Owned(scrubbed.into_bytes()),
        },
        Err(_) => Cow::Borrowed(body),
    };
    std::fs::create_dir_all(dir).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to create diagnostics directory: {e}"),
        )
    })?;
    modesty_secrets::restrict_path_to_owner(dir);
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ");
    let filename = format!(
        "client-diagnostics-{stamp}-{}.json",
        uuid::Uuid::new_v4().simple()
    );
    let out_path = dir.join(&filename);
    std::fs::write(&out_path, &to_write).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to store diagnostic payload: {e}"),
        )
    })?;
    modesty_secrets::restrict_path_to_owner(&out_path);
    prune_old_diagnostics(dir, max_files, max_total_bytes);
    Ok((filename, to_write.len()))
}

/// Validate and store one diagnostic payload under `dir`, scrubbing built-in secret patterns.
#[cfg(test)]
pub(crate) fn store_client_diagnostics(
    dir: &std::path::Path,
    body: &[u8],
) -> Result<String, (StatusCode, String)> {
    let redactor = SecretRedactor::default_patterns();
    store_client_diagnostics_with_redactor(
        dir,
        body,
        &redactor,
        MAX_CLIENT_DIAGNOSTICS_FILES,
        MAX_CLIENT_DIAGNOSTICS_TOTAL_BYTES,
    )
    .map(|(name, _)| name)
}

pub(crate) async fn api_client_diagnostics(
    State(rt): State<Arc<ModestyRuntime>>,
    body: Bytes,
) -> impl IntoResponse {
    let dir = client_diagnostics_dir();
    let redactor = rt
        .redactor
        .read()
        .map(|r| r.clone())
        .unwrap_or_else(|_| SecretRedactor::default_patterns());
    match store_client_diagnostics_with_redactor(
        &dir,
        &body,
        &redactor,
        MAX_CLIENT_DIAGNOSTICS_FILES,
        MAX_CLIENT_DIAGNOSTICS_TOTAL_BYTES,
    ) {
        Ok((filename, bytes)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "id": filename,
                "filename": filename,
                "bytes": bytes,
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
