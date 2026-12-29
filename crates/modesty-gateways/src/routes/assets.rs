//! The asset record over HTTP: one list of the work Modesty has made, read by every surface.
//!
//! - `GET /api/assets` — list, newest first (`group`, `kind`, `pinned`, `session_id`, `q`,
//!   `limit`, `offset`).
//! - `POST /api/assets/lookup` — `{ kind, content }` to the asset and version holding that text.
//! - `GET /api/assets/{id}` — one asset with all its versions.
//! - `PATCH /api/assets/{id}` — `{ "pinned": bool, "title": string }`, either or both.
//! - `DELETE /api/assets/{id}` — remove it and its stored copies.
//! - `GET /api/assets/{id}/content` — the bytes (`version=N`, `download=1`).
//! - `GET /api/assets/{id}/craft` — how a version was made (`version=N`).
//! - `POST /api/assets/{id}/restore` — `{ "version": N }` makes an older version the newest.
//!
//! The older `GET /api/artifacts` stays as it is for apps that still read it.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    Json,
};
use modesty_core::{AssetBody, AssetQuery, ModestyRuntime};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::routes::preview::{sanitize_content_disposition_filename, FILE_SANDBOX_CSP};

type ApiError = (StatusCode, String);

fn internal(e: anyhow::Error) -> ApiError {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// True for `/api/assets/{id}/content`, the one asset path loaded by `<img>`, `<audio>` and
/// `<iframe>` tags (which cannot send an Authorization header).
pub(crate) fn is_asset_content_path(path: &str) -> bool {
    path.strip_prefix("/api/assets/")
        .and_then(|rest| rest.strip_suffix("/content"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// Bring the record up to date with messages saved before it existed or by paths that
/// bypass the save hook. One scan at a time; a second caller does not wait for it.
pub(crate) async fn sync_assets_once(rt: &Arc<ModestyRuntime>) {
    static SCAN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_guard) = SCAN.try_lock() else { return };
    if let Err(e) = rt.sessions.sync_assets().await {
        tracing::warn!("asset scan failed: {e:#}");
    }
}

#[derive(Deserialize)]
pub(crate) struct AssetsListQuery {
    group: Option<String>,
    kind: Option<String>,
    pinned: Option<bool>,
    session_id: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

pub(crate) async fn api_assets_list(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(p): Query<AssetsListQuery>,
) -> Result<Json<Value>, ApiError> {
    sync_assets_once(&rt).await;
    let limit = p.limit.unwrap_or(60).clamp(1, 500);
    let offset = p.offset.unwrap_or(0);
    let (assets, total) = rt
        .sessions
        .list_assets(AssetQuery {
            group: p.group,
            kind: p.kind,
            pinned: p.pinned,
            session_id: p.session_id,
            search: p.q,
            limit,
            offset,
        })
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "assets": assets,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

pub(crate) async fn api_asset_get(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Some(asset) = rt.sessions.get_asset(&id).await.map_err(internal)? else {
        return Err((StatusCode::NOT_FOUND, "asset not found".into()));
    };
    let versions = rt
        .sessions
        .list_asset_versions(&id)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "asset": asset, "versions": versions })))
}

#[derive(Deserialize)]
pub(crate) struct AssetLookupReq {
    kind: String,
    content: String,
}

/// `POST /api/assets/lookup` — the record for a piece a surface only has the text of.
pub(crate) async fn api_asset_lookup(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<AssetLookupReq>,
) -> Result<Json<Value>, ApiError> {
    sync_assets_once(&rt).await;
    let found = rt
        .sessions
        .find_asset_by_content(req.kind.trim(), &req.content)
        .await
        .map_err(internal)?;
    Ok(Json(match found {
        Some((asset, version)) => json!({ "found": true, "asset": asset, "version": version }),
        None => json!({ "found": false }),
    }))
}

#[derive(Deserialize)]
pub(crate) struct AssetCraftQuery {
    version: Option<u32>,
}

/// `GET /api/assets/{id}/craft` — how a version was made.
pub(crate) async fn api_asset_craft(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<AssetCraftQuery>,
) -> Result<Json<Value>, ApiError> {
    match rt
        .sessions
        .asset_craft(&id, q.version)
        .await
        .map_err(internal)?
    {
        Some(craft) => Ok(Json(json!({ "craft": craft }))),
        None => Err((StatusCode::NOT_FOUND, "asset or version not found".into())),
    }
}

#[derive(Deserialize)]
pub(crate) struct AssetRestoreReq {
    version: u32,
}

/// `POST /api/assets/{id}/restore` — an older version becomes the newest, as a new version.
pub(crate) async fn api_asset_restore(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<AssetRestoreReq>,
) -> Result<Json<Value>, ApiError> {
    match rt
        .sessions
        .restore_asset_version(&id, req.version)
        .await
        .map_err(internal)?
    {
        Some(asset) => Ok(Json(json!({ "ok": true, "asset": asset }))),
        None => Err((
            StatusCode::NOT_FOUND,
            "no older version with that number to restore".into(),
        )),
    }
}

#[derive(Deserialize)]
pub(crate) struct AssetPatchReq {
    pinned: Option<bool>,
    title: Option<String>,
}

pub(crate) async fn api_asset_patch(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<AssetPatchReq>,
) -> Result<Json<Value>, ApiError> {
    if req.pinned.is_none() && req.title.is_none() {
        return Err((StatusCode::BAD_REQUEST, "nothing to change".into()));
    }
    if let Some(title) = req.title.as_deref() {
        if title.trim().is_empty() {
            return Err((StatusCode::BAD_REQUEST, "title cannot be empty".into()));
        }
    }
    let mut found = true;
    if let Some(pinned) = req.pinned {
        found &= rt
            .sessions
            .set_asset_pinned(&id, pinned)
            .await
            .map_err(internal)?;
    }
    if let (true, Some(title)) = (found, req.title.as_deref()) {
        found &= rt
            .sessions
            .rename_asset(&id, title)
            .await
            .map_err(internal)?;
    }
    let asset = if found {
        rt.sessions.get_asset(&id).await.map_err(internal)?
    } else {
        None
    };
    match asset {
        Some(asset) => Ok(Json(json!({ "ok": true, "asset": asset }))),
        None => Err((StatusCode::NOT_FOUND, "asset not found".into())),
    }
}

pub(crate) async fn api_asset_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !rt.sessions.delete_asset(&id).await.map_err(internal)? {
        return Err((StatusCode::NOT_FOUND, "asset not found".into()));
    }
    Ok(Json(json!({ "ok": true, "id": id })))
}

#[derive(Deserialize)]
pub(crate) struct AssetContentQuery {
    version: Option<u32>,
    download: Option<String>,
}

/// One `bytes=a-b` range against a body of `total` bytes, as `(start, end_exclusive)`.
pub(crate) fn parse_byte_range(spec: &str, total: u64) -> Option<(u64, u64)> {
    let spec = spec.trim().strip_prefix("bytes=")?;
    let spec = spec.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let n = b.parse::<u64>().ok().filter(|&n| n > 0)?;
        return Some((total.saturating_sub(n), total));
    }
    let start = a.parse::<u64>().ok().filter(|&s| s < total)?;
    let end = if b.is_empty() {
        total
    } else {
        b.parse::<u64>().ok()?.saturating_add(1).min(total)
    };
    (end > start).then_some((start, end))
}

pub(crate) async fn api_asset_content(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<AssetContentQuery>,
    req_headers: HeaderMap,
) -> axum::response::Response {
    let content = match rt.sessions.asset_content(&id, q.version).await {
        Ok(Some(c)) => c,
        Ok(None) => return (StatusCode::NOT_FOUND, "asset content not found").into_response(),
        Err(e) => return internal(e).into_response(),
    };
    let download = q
        .download
        .as_deref()
        .is_some_and(|d| !d.is_empty() && d != "0");

    // A widget is kept as text and served as the picture that it is.
    if let (AssetBody::Text(source), "image/png") = (&content.body, content.mime.as_str()) {
        let kind = [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "private, no-cache"),
        ];
        return match super::widgets::picture(&rt, &id, source).await {
            Ok(png) => (kind, png).into_response(),
            Err(e) => e.into_response(),
        };
    }

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content.mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Pages and pictures written by the model may hold scripts. They run in an opaque
    // origin with no network, so they can never act as the gateway's own pages.
    if content.mime.starts_with("text/html") || content.mime.starts_with("image/svg") {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(FILE_SANDBOX_CSP),
        );
    }
    let disposition = if download { "attachment" } else { "inline" };
    let file_name = sanitize_content_disposition_filename(&content.file_name);
    let ascii_name: String = file_name
        .chars()
        .map(|c| if c.is_ascii() { c } else { '_' })
        .collect();
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("{disposition}; filename=\"{ascii_name}\""))
            .unwrap_or_else(|_| HeaderValue::from_static(disposition)),
    );
    // A version never changes once written, so a versioned URL can be cached for good.
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if q.version.is_some() {
            "private, max-age=31536000, immutable"
        } else {
            "private, no-cache"
        }),
    );

    let path = match content.body {
        AssetBody::Text(text) => return (StatusCode::OK, headers, text).into_response(),
        AssetBody::File(path) => path,
    };
    let total = match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() => m.len(),
        _ => return (StatusCode::NOT_FOUND, "asset copy is missing").into_response(),
    };
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let range = req_headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|spec| parse_byte_range(spec, total));
    let (status, start, end) = match range {
        None => (StatusCode::OK, 0, total),
        Some(Some((start, end))) => (StatusCode::PARTIAL_CONTENT, start, end),
        Some(None) => {
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total}")) {
                headers.insert(header::CONTENT_RANGE, v);
            }
            return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
        }
    };
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{}/{total}", end - 1)) {
            headers.insert(header::CONTENT_RANGE, v);
        }
    }
    let read = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&path)?;
        f.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::with_capacity((end - start) as usize);
        f.take(end - start).read_to_end(&mut buf)?;
        Ok(buf)
    })
    .await;
    match read {
        Ok(Ok(bytes)) => (status, headers, bytes).into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not read asset copy",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_content_path_counts_as_media() {
        assert!(is_asset_content_path(
            "/api/assets/ast_0123456789abcdef/content"
        ));
        assert!(!is_asset_content_path("/api/assets"));
        assert!(!is_asset_content_path("/api/assets/ast_1"));
        assert!(!is_asset_content_path("/api/assets//content"));
        assert!(!is_asset_content_path("/api/assets/a/b/content"));
    }

    #[test]
    fn byte_ranges() {
        assert_eq!(parse_byte_range("bytes=0-3", 10), Some((0, 4)));
        assert_eq!(parse_byte_range("bytes=4-", 10), Some((4, 10)));
        assert_eq!(parse_byte_range("bytes=-3", 10), Some((7, 10)));
        assert_eq!(parse_byte_range("bytes=2-99", 10), Some((2, 10)));
        assert_eq!(parse_byte_range("bytes=10-", 10), None);
        assert_eq!(parse_byte_range("bytes=5-2", 10), None);
        assert_eq!(parse_byte_range("items=0-1", 10), None);
    }
}
