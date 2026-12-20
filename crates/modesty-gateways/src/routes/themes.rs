use std::net::{IpAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use modesty_core::ModestyRuntime;
use serde::Deserialize;
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

const MAX_THEME_BYTES: usize = 512 * 1024;
const SHARE_TOKEN_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_SHARE_TOKENS: usize = 128;

struct ShareTokenEntry {
    token: String,
    theme_id: String,
    expires_at: Instant,
}

fn share_token_store() -> &'static Mutex<Vec<ShareTokenEntry>> {
    static STORE: OnceLock<Mutex<Vec<ShareTokenEntry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Vec::new()))
}

pub(crate) fn mint_share_token(theme_id: &str) -> String {
    let token = uuid::Uuid::new_v4().simple().to_string();
    let now = Instant::now();
    if let Ok(mut guard) = share_token_store().lock() {
        guard.retain(|e| e.expires_at > now);
        if guard.len() >= MAX_SHARE_TOKENS {
            let drain = guard.len() + 1 - MAX_SHARE_TOKENS;
            guard.drain(0..drain);
        }
        guard.push(ShareTokenEntry {
            token: token.clone(),
            theme_id: theme_id.to_string(),
            expires_at: now + SHARE_TOKEN_TTL,
        });
    }
    token
}

pub(crate) fn verify_share_token(theme_id: &str, candidate: &str) -> bool {
    let Some(safe_id) = sanitize_theme_id(theme_id) else {
        return false;
    };
    if candidate.len() < 16 || candidate.len() > 128 {
        return false;
    }
    let now = Instant::now();
    let Ok(mut guard) = share_token_store().lock() else {
        return false;
    };
    guard.retain(|e| e.expires_at > now);
    let mut matched = false;
    for entry in guard.iter() {
        if entry.theme_id == safe_id
            && entry.token.len() == candidate.len()
            && bool::from(entry.token.as_bytes().ct_eq(candidate.as_bytes()))
        {
            matched = true;
        }
    }
    matched
}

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

fn detect_reachable_lan_ip() -> Option<String> {
    // Non-transmitting UDP route lookup: prefer Tailscale CGNAT (100.64.0.0/10), then LAN IPv4.
    for probe in ["100.100.100.100:80", "1.1.1.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(local) = sock.local_addr() {
                    if let IpAddr::V4(v4) = local.ip() {
                        if !v4.is_loopback() && !v4.is_unspecified() {
                            return Some(v4.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn host_is_loopback(host: &str) -> bool {
    let bare = host.split(':').next().unwrap_or(host).trim();
    bare.eq_ignore_ascii_case("127.0.0.1")
        || bare.eq_ignore_ascii_case("localhost")
        || bare == "::1"
        || bare == "[::1]"
}

pub(crate) fn resolve_public_base(data_dir: &Path, headers: &HeaderMap) -> (String, bool) {
    if let Ok(raw) = std::fs::read_to_string(data_dir.join("pairing_url")) {
        let trimmed = raw.trim().trim_end_matches('/').to_string();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return (trimmed, false);
        }
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1:8790");

    if !host_is_loopback(host) {
        return (format!("http://{host}"), false);
    }

    let port = host
        .rsplit_once(':')
        .map(|(_, p)| p)
        .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or("8790");

    if let Some(lan_ip) = detect_reachable_lan_ip() {
        return (format!("http://{lan_ip}:{port}"), false);
    }
    (format!("http://{host}"), true)
}

#[derive(Deserialize, Default)]
pub(crate) struct ThemeShareQuery {
    pub(crate) share: Option<String>,
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn css_hex_from_aarrggbb(raw: Option<&str>, fallback: &str) -> String {
    let Some(s) = raw else {
        return fallback.to_string();
    };
    let clean = s.trim().trim_start_matches('#');
    if clean.len() == 8 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return format!("#{}", &clean[2..8]);
    }
    if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return format!("#{clean}");
    }
    fallback.to_string()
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
    headers: HeaderMap,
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

    let (base, is_loopback) = resolve_public_base(&rt.data_dir_path(), &headers);
    let share_tok = mint_share_token(&id);
    let share_url = format!("{base}/api/themes/{id}/share?share={share_tok}");
    let download_url = format!("{base}/api/themes/{id}?share={share_tok}");

    Json(json!({
        "ok": true,
        "id": id,
        "name": name,
        "filename": filename,
        "is_loopback": is_loopback,
        "public_base": base,
        "share_token": share_tok,
        "share_url": share_url,
        "download_url": download_url,
        "download_path": format!("/api/themes/{id}?share={share_tok}"),
        "qr_path": format!("/api/themes/{id}/qr.svg?share={share_tok}"),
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

pub(crate) async fn api_themes_share_page(
    State(rt): State<Arc<ModestyRuntime>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ThemeShareQuery>,
    headers: HeaderMap,
) -> axum::response::Response {
    let Some(safe_id) = sanitize_theme_id(&id) else {
        return (StatusCode::BAD_REQUEST, "invalid theme id").into_response();
    };
    let Some(path) = theme_file_path(&rt.data_dir_path(), &safe_id) else {
        return (StatusCode::BAD_REQUEST, "invalid theme id").into_response();
    };
    let Ok(raw_json) = std::fs::read_to_string(&path) else {
        return (StatusCode::NOT_FOUND, "theme not found").into_response();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw_json) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "corrupt theme").into_response();
    };

    let name = doc.get("name").and_then(|v| v.as_str()).unwrap_or(&safe_id);
    let colors = doc.get("colors");
    let bg = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("background"))
            .and_then(|v| v.as_str()),
        "#13161D",
    );
    let surface = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("surface"))
            .and_then(|v| v.as_str()),
        "#1B202B",
    );
    let bubble = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("bubbleMine"))
            .and_then(|v| v.as_str()),
        "#1E2C47",
    );
    let text = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("textPrimary"))
            .and_then(|v| v.as_str()),
        "#F1F4FA",
    );
    let muted = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("textSecondary"))
            .and_then(|v| v.as_str()),
        "#A4B0C6",
    );
    let accent = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("accent"))
            .and_then(|v| v.as_str()),
        "#E8B931",
    );
    let on_accent = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("onAccent"))
            .and_then(|v| v.as_str()),
        "#0D1016",
    );
    let secondary = css_hex_from_aarrggbb(
        colors
            .and_then(|c| c.get("secondary"))
            .and_then(|v| v.as_str()),
        "#3B82F6",
    );

    let (base, _) = resolve_public_base(&rt.data_dir_path(), &headers);
    let qs = q
        .share
        .as_deref()
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| format!("?share={s}"))
        .unwrap_or_default();
    let dl_path = format!("/api/themes/{safe_id}{qs}");
    let full_dl = format!("{base}{dl_path}");
    let encoded_dl =
        percent_encoding::utf8_percent_encode(&full_dl, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    let deep_link = format!("modesty://theme?url={encoded_dl}");
    let escaped_name = html_escape(name);
    let escaped_json_script = raw_json.replace("</", "<\\/");

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>{escaped_name} · Modesty Theme</title>
<style>
  *{{box-sizing:border-box}}
  body{{margin:0;min-height:100dvh;display:grid;place-items:center;padding:20px;background:{bg};color:{text};font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif}}
  .card{{width:100%;max-width:400px;background:{surface};border:1px solid rgba(128,128,128,.24);border-radius:20px;padding:22px;box-shadow:0 18px 44px rgba(0,0,0,.35)}}
  .badge{{display:inline-block;font-size:11px;font-weight:600;letter-spacing:.04em;text-transform:uppercase;color:{accent};margin-bottom:6px}}
  h1{{margin:0 0 6px;font-size:22px;line-height:1.2}}
  p{{margin:0 0 16px;font-size:13.5px;color:{muted};line-height:1.5}}
  .swatches{{display:flex;gap:8px;margin-bottom:18px}}
  .swatches i{{flex:1;height:28px;border-radius:9px;border:1px solid rgba(128,128,128,.25);display:block}}
  .btn{{display:block;width:100%;text-align:center;text-decoration:none;font:inherit;font-size:15px;font-weight:600;padding:13px 16px;border-radius:12px;border:none;cursor:pointer;margin-bottom:10px}}
  .btn-primary{{background:{accent};color:{on_accent}}}
  .btn-secondary{{background:{bubble};color:{text};border:1px solid rgba(128,128,128,.25)}}
  .btn-ghost{{background:transparent;color:{muted};border:1px solid rgba(128,128,128,.25);font-size:13.5px;padding:10px 14px}}
  .tip{{margin-top:8px;font-size:12px;color:{muted};line-height:1.45;text-align:center}}
</style>
</head>
<body>
  <main class="card">
    <div class="badge">Modesty Theme · Schema v1</div>
    <h1>{escaped_name}</h1>
    <p>Ready to install on Modesty for iOS or Android.</p>
    <div class="swatches">
      <i style="background:{bg}"></i>
      <i style="background:{surface}"></i>
      <i style="background:{bubble}"></i>
      <i style="background:{accent}"></i>
      <i style="background:{secondary}"></i>
    </div>
    <a class="btn btn-primary" href="{dl_path}" download="{safe_id}.modesty-theme.json">Download .modesty-theme.json</a>
    <a class="btn btn-secondary" href="{deep_link}">Open in Modesty App</a>
    <button type="button" class="btn btn-ghost" id="copy-btn">Copy Theme JSON</button>
    <div class="tip" id="status-tip">Tap Download, then open the file in Modesty → Appearance → Theme Builder → Import.</div>
  </main>
  <script id="theme-data" type="application/json">{escaped_json_script}</script>
  <script>
    document.getElementById('copy-btn').addEventListener('click', async function() {{
      const txt = document.getElementById('theme-data').textContent;
      try {{
        await navigator.clipboard.writeText(txt);
        document.getElementById('status-tip').textContent = 'Copied! Paste or import inside Modesty.';
      }} catch (_) {{
        document.getElementById('status-tip').textContent = 'Use the Download button above to save the theme file.';
      }}
    }});
  </script>
</body>
</html>"#
    );

    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'",
            ),
        ],
        html,
    )
        .into_response()
}

pub(crate) async fn api_themes_qr_svg(
    State(rt): State<Arc<ModestyRuntime>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ThemeShareQuery>,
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
    let (base, _) = resolve_public_base(&rt.data_dir_path(), &headers);
    let share_tok = q
        .share
        .filter(|s| verify_share_token(&safe_id, s))
        .unwrap_or_else(|| mint_share_token(&safe_id));
    let url = format!("{base}/api/themes/{safe_id}/share?share={share_tok}");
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

pub(crate) async fn api_themes_push(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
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
            Json(json!({ "ok": false, "error": "invalid theme document" })),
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
    if let Err(e) = std::fs::write(dir.join(&filename), &bytes) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("could not save theme: {e}") })),
        )
            .into_response();
    }

    let pushed_at = chrono::Utc::now().to_rfc3339();
    let (base, is_loopback) = resolve_public_base(&rt.data_dir_path(), &headers);
    let share_tok = mint_share_token(&id);
    let share_url = format!("{base}/api/themes/{id}/share?share={share_tok}");
    let download_url = format!("{base}/api/themes/{id}?share={share_tok}");
    let pushed_meta = json!({
        "id": id,
        "name": name,
        "filename": filename,
        "pushed_at": pushed_at,
        "share_url": share_url,
        "download_url": download_url,
    });
    let _ = std::fs::write(
        dir.join("_pushed.json"),
        serde_json::to_vec_pretty(&pushed_meta).unwrap_or_default(),
    );

    Json(json!({
        "ok": true,
        "id": id,
        "name": name,
        "pushed_at": pushed_at,
        "is_loopback": is_loopback,
        "share_url": share_url,
        "download_url": download_url,
        "qr_path": format!("/api/themes/{id}/qr.svg?share={share_tok}"),
    }))
    .into_response()
}

pub(crate) async fn api_themes_pushed(State(rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
    let dir = themes_dir(&rt.data_dir_path());
    let meta_path = dir.join("_pushed.json");
    let Ok(meta_text) = std::fs::read_to_string(&meta_path) else {
        return Json(json!({ "ok": true, "pushed": Value::Null }));
    };
    let Ok(meta) = serde_json::from_str::<Value>(&meta_text) else {
        return Json(json!({ "ok": true, "pushed": Value::Null }));
    };
    let Some(id) = meta
        .get("id")
        .and_then(|v| v.as_str())
        .and_then(sanitize_theme_id)
    else {
        return Json(json!({ "ok": true, "pushed": Value::Null }));
    };
    let doc_text = std::fs::read_to_string(dir.join(format!("{id}.modesty-theme.json"))).ok();
    let doc = doc_text.and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let Some(doc) = doc else {
        return Json(json!({ "ok": true, "pushed": Value::Null }));
    };
    Json(json!({
        "ok": true,
        "pushed": {
            "id": id,
            "name": meta.get("name").and_then(|v| v.as_str()).unwrap_or(&id),
            "pushed_at": meta.get("pushed_at").and_then(|v| v.as_str()).unwrap_or(""),
            "document": doc,
        }
    }))
}

#[derive(Deserialize)]
pub(crate) struct OmarchyExportReq {
    colors_toml: String,
    name: Option<String>,
}

fn omarchy_theme_slug(raw: &str) -> Option<String> {
    let clean = sanitize_theme_id(raw)?
        .to_ascii_lowercase()
        .replace('_', "-");
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

pub(crate) async fn api_themes_export_omarchy(
    AxumPath(id): AxumPath<String>,
    Json(req): Json<OmarchyExportReq>,
) -> axum::response::Response {
    let Some(slug) = omarchy_theme_slug(req.name.as_deref().unwrap_or(&id)) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid theme slug" })),
        )
            .into_response();
    };
    if req.colors_toml.is_empty() || req.colors_toml.len() > 16 * 1024 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid colors.toml size" })),
        )
            .into_response();
    }
    if toml::from_str::<toml::Value>(&req.colors_toml).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "colors.toml is not valid TOML" })),
        )
            .into_response();
    }
    let Some(home) = dirs::home_dir() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "could not resolve home directory" })),
        )
            .into_response();
    };
    let theme_dir = home.join(".config/omarchy/themes").join(&slug);
    if let Err(e) = std::fs::create_dir_all(&theme_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(
                json!({ "ok": false, "error": format!("could not create omarchy theme dir: {e}") }),
            ),
        )
            .into_response();
    }
    let out_path = theme_dir.join("colors.toml");
    if let Err(e) = std::fs::write(&out_path, req.colors_toml.as_bytes()) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("could not write colors.toml: {e}") })),
        )
            .into_response();
    }
    let display_name = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut ch = w.chars();
            match ch.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), ch.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    Json(json!({
        "ok": true,
        "slug": slug,
        "path": out_path.display().to_string(),
        "apply_cmd": format!("omarchy theme set \"{display_name}\""),
    }))
    .into_response()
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
    fn resolve_public_base_prefers_pairing_url_then_host_header() {
        let dir = std::env::temp_dir().join(format!("modesty-theme-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "100.64.0.9:8790".parse().unwrap());
        assert_eq!(
            resolve_public_base(&dir, &headers),
            ("http://100.64.0.9:8790".to_string(), false)
        );

        std::fs::write(dir.join("pairing_url"), "https://onyx.tailnet.ts.net/\n").unwrap();
        assert_eq!(
            resolve_public_base(&dir, &headers),
            ("https://onyx.tailnet.ts.net".to_string(), false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn share_token_is_scoped_to_theme_id() {
        let tok = mint_share_token("barbatos-custom");
        assert!(verify_share_token("barbatos-custom", &tok));
        assert!(!verify_share_token("other-theme", &tok));
        assert!(!verify_share_token(
            "barbatos-custom",
            "wrongtoken1234567890"
        ));
    }

    #[test]
    fn omarchy_theme_slug_normalizes_and_sanitizes() {
        assert_eq!(
            omarchy_theme_slug("Barbatos Custom"),
            Some("barbatos-custom".into())
        );
        assert_eq!(
            omarchy_theme_slug("tokyo_rain_2am"),
            Some("tokyo-rain-2am".into())
        );
        assert_eq!(omarchy_theme_slug("..."), None);
    }
}
