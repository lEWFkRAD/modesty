use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    extract::{Path as AxumPath, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use modesty_core::ModestyRuntime;
use serde_json::{json, Value};

const MAX_THEME_BYTES: usize = 512 * 1024;

pub(crate) fn sanitize_theme_id(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_end_matches(".modesty-theme.json")
        .trim_end_matches(".json");
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let clean = clean.trim_matches('-').to_string();
    if clean.is_empty() || clean.starts_with('.') {
        return None;
    }
    Some(clean)
}

fn themes_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("themes")
}

fn theme_file_path(data_dir: &Path, id: &str) -> Option<PathBuf> {
    let safe = sanitize_theme_id(id)?;
    Some(themes_dir(data_dir).join(format!("{safe}.modesty-theme.json")))
}

fn public_base_url(data_dir: &Path, headers: &HeaderMap) -> String {
    if let Ok(raw) = std::fs::read_to_string(data_dir.join("pairing_url")) {
        let trimmed = raw.trim().trim_end_matches('/').to_string();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return trimmed;
        }
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1:8790");
    format!("http://{host}")
}

pub(crate) async fn api_themes_list(State(rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
    let dir = themes_dir(&rt.data_dir_path());
    let mut items = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !fname.ends_with(".modesty-theme.json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let id = fname.trim_end_matches(".modesty-theme.json").to_string();
            let name = doc
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(&id)
                .to_string();
            items.push(json!({
                "id": id,
                "name": name,
                "filename": fname,
                "download_path": format!("/api/themes/{id}"),
                "qr_path": format!("/api/themes/{id}/qr.svg"),
                "document": doc,
            }));
        }
    }
    items.sort_by(|a, b| {
        a.get("name")
            .and_then(|v| v.as_str())
            .cmp(&b.get("name").and_then(|v| v.as_str()))
    });
    Json(json!({ "ok": true, "themes": items }))
}

pub(crate) async fn api_themes_save(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(doc): Json<Value>,
) -> axum::response::Response {
    let schema_ver = doc
        .get("schemaVersion")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let name = doc
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .unwrap_or("");
    let has_colors = doc.get("colors").and_then(|v| v.as_object()).is_some();
    if schema_ver != 1 || name.is_empty() || !has_colors {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "invalid theme document (expected schemaVersion: 1, name, and colors)"
            })),
        )
            .into_response();
    }

    let raw_id = doc
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(name);
    let Some(id) = sanitize_theme_id(raw_id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid theme id" })),
        )
            .into_response();
    };

    let Ok(bytes) = serde_json::to_vec_pretty(&doc) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "failed to serialize theme" })),
        )
            .into_response();
    };
    if bytes.len() > MAX_THEME_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "ok": false, "error": "theme payload exceeds 512 KB limit" })),
        )
            .into_response();
    }

    let dir = themes_dir(&rt.data_dir_path());
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("could not create themes dir: {e}") })),
        )
            .into_response();
    }
    let filename = format!("{id}.modesty-theme.json");
    let path = dir.join(&filename);
    if let Err(e) = std::fs::write(&path, &bytes) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("could not save theme: {e}") })),
        )
            .into_response();
    }

    Json(json!({
        "ok": true,
        "id": id,
        "name": name,
        "filename": filename,
        "download_path": format!("/api/themes/{id}"),
        "qr_path": format!("/api/themes/{id}/qr.svg"),
    }))
    .into_response()
}

pub(crate) async fn api_themes_get(
    State(rt): State<Arc<ModestyRuntime>>,
    AxumPath(id): AxumPath<String>,
) -> axum::response::Response {
    let Some(safe_id) = sanitize_theme_id(&id) else {
        return (StatusCode::BAD_REQUEST, "invalid theme id").into_response();
    };
    let Some(path) = theme_file_path(&rt.data_dir_path(), &safe_id) else {
        return (StatusCode::BAD_REQUEST, "invalid theme id").into_response();
    };
    let Ok(body) = std::fs::read(&path) else {
        return (StatusCode::NOT_FOUND, "theme not found").into_response();
    };
    let disp = format!("attachment; filename=\"{safe_id}.modesty-theme.json\"");
    (
        [
            (
                header::CONTENT_TYPE,
                "application/json; charset=utf-8".to_string(),
            ),
            (header::CONTENT_DISPOSITION, disp),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response()
}

pub(crate) async fn api_themes_qr_svg(
    State(rt): State<Arc<ModestyRuntime>>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    let Some(safe_id) = sanitize_theme_id(&id) else {
        return (StatusCode::BAD_REQUEST, "invalid theme id").into_response();
    };
    let Some(path) = theme_file_path(&rt.data_dir_path(), &safe_id) else {
        return (StatusCode::BAD_REQUEST, "invalid theme id").into_response();
    };
    if !path.is_file() {
        return (StatusCode::NOT_FOUND, "theme not found").into_response();
    }
    let base = public_base_url(&rt.data_dir_path(), &headers);
    let url = format!("{base}/api/themes/{safe_id}");
    let code = match qrcode::QrCode::new(url.as_bytes()) {
        Ok(c) => c,
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "could not build QR code").into_response();
        }
    };
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .dark_color(qrcode::render::svg::Color("#0A0F1C"))
        .light_color(qrcode::render::svg::Color("#FFFFFF"))
        .build();
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        svg,
    )
        .into_response()
}

pub(crate) async fn api_themes_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    AxumPath(id): AxumPath<String>,
) -> axum::response::Response {
    let Some(path) = theme_file_path(&rt.data_dir_path(), &id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid theme id" })),
        )
            .into_response();
    };
    if path.is_file() {
        let _ = std::fs::remove_file(&path);
    }
    Json(json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_theme_id_strips_suffixes_and_rejects_traversal() {
        assert_eq!(
            sanitize_theme_id("midnight-steel"),
            Some("midnight-steel".into())
        );
        assert_eq!(
            sanitize_theme_id("  Barbatos_01.modesty-theme.json "),
            Some("Barbatos_01".into())
        );
        assert_eq!(sanitize_theme_id("my theme!"), Some("my-theme".into()));
        assert_eq!(sanitize_theme_id(""), None);
        assert_eq!(sanitize_theme_id("..."), None);
        assert_eq!(
            sanitize_theme_id("../../../etc/passwd"),
            Some("etc-passwd".into())
        );
        assert_eq!(sanitize_theme_id(&"a".repeat(65)), None);
    }

    #[test]
    fn public_base_url_prefers_pairing_url_then_host_header() {
        let dir = std::env::temp_dir().join(format!("modesty-theme-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "100.64.0.9:8790".parse().unwrap());
        assert_eq!(public_base_url(&dir, &headers), "http://100.64.0.9:8790");

        std::fs::write(dir.join("pairing_url"), "https://onyx.tailnet.ts.net/\n").unwrap();
        assert_eq!(
            public_base_url(&dir, &headers),
            "https://onyx.tailnet.ts.net"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
