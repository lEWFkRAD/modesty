// A window program: without this, Windows opens a black console next to the app, and closing
// that console ends the app.
#![cfg_attr(windows, windows_subsystem = "windows")]

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::TcpStream;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Icon, ResizeDirection, Window, WindowBuilder};
use wry::http::header::{
    HeaderValue, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
};
use wry::http::{Response, StatusCode};
use wry::{NewWindowResponse, PermissionKind, PermissionResponse, WebView, WebViewBuilder};

const BRIDGE_JS: &str = include_str!("bridge.js");
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

mod embedded_assets {
    include!(concat!(env!("OUT_DIR"), "/embedded_desktop_assets.rs"));
}
const MAX_HTML_PREVIEW_BYTES: u64 = 5 * 1024 * 1024;
const WIDGET_FULL_W: f64 = 388.0;
const WIDGET_FULL_H: f64 = 532.0;
const WIDGET_COMPACT_W: f64 = 352.0;
const WIDGET_COMPACT_H: f64 = 122.0;
const WIDGET_EDGE_MARGIN: f64 = 22.0;

const ALLOWED_OPEN_EXTS: &[&str] = &[
    "txt", "md", "json", "csv", "pdf", "png", "jpg", "jpeg", "gif", "webp", "mp3", "wav", "mp4",
    "mov", "log", "yaml", "yml", "toml", "rs", "js", "ts", "py", "css", "swift", "c", "h", "cpp",
    "go", "sql", "xlsx", "docx", "pptx",
];

#[derive(Debug)]
enum UserEvent {
    Ipc {
        id: u64,
        cmd: String,
        args: Value,
    },
    IpcReply {
        id: u64,
        ok: bool,
        payload: Value,
    },
    OpenExternal(String),
    PermissionDenied(&'static str),
    FocusWebView,
    RevealWindow,
    /// What is waiting for the owner in the chat rooms (requests mode only).
    RoomRequests(Value),
}

struct AppConfig {
    widget_mode: bool,
    requests_mode: bool,
    api_base: String,
    api_token: String,
    bind_addr: String,
    client_origin: String,
    glass_window: bool,
    start_theme: String,
    backend_child: Arc<Mutex<Option<Child>>>,
}

const MAX_CACHED_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CACHED_ASSET_ENTRIES: usize = 128;

struct CachedAsset {
    mtime: Option<SystemTime>,
    bytes: Vec<u8>,
}

struct ProtocolAssetCache {
    entries: Mutex<HashMap<PathBuf, CachedAsset>>,
}

impl ProtocolAssetCache {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn read_file(&self, target: &Path) -> std::io::Result<Vec<u8>> {
        let meta = fs::metadata(target)?;
        let len = meta.len();
        let mtime = meta.modified().ok();
        if len <= MAX_CACHED_ASSET_BYTES {
            if let Ok(guard) = self.entries.lock() {
                if let Some(entry) = guard.get(target) {
                    if entry.mtime == mtime {
                        return Ok(entry.bytes.clone());
                    }
                }
            }
        }
        let bytes = fs::read(target)?;
        if len <= MAX_CACHED_ASSET_BYTES {
            if let Ok(mut guard) = self.entries.lock() {
                if guard.len() >= MAX_CACHED_ASSET_ENTRIES && !guard.contains_key(target) {
                    guard.clear();
                }
                guard.insert(
                    target.to_path_buf(),
                    CachedAsset {
                        mtime,
                        bytes: bytes.clone(),
                    },
                );
            }
        }
        Ok(bytes)
    }
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

fn modesty_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("MODESTY_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let trimmed = local_app_data.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("Modesty");
            }
        }
        if let Some(local_dir) = dirs::data_local_dir() {
            return local_dir.join("Modesty");
        }
        home_dir().join("AppData").join("Local").join("Modesty")
    }
    #[cfg(not(windows))]
    {
        home_dir().join(".modesty")
    }
}

fn desktop_prefs_path() -> PathBuf {
    modesty_dir().join("desktop-prefs.json")
}

fn widget_prefs_path() -> PathBuf {
    modesty_dir().join("widget-prefs.json")
}

fn read_json_map(path: &Path) -> serde_json::Map<String, Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_json_map(path: &Path, map: &serde_json::Map<String, Value>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if let Ok(text) = serde_json::to_string_pretty(&Value::Object(map.clone())) {
        if fs::write(&tmp, format!("{text}\n")).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
            }
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn permission_key(kind: PermissionKind) -> Option<&'static str> {
    match kind {
        PermissionKind::Microphone => Some("microphone"),
        PermissionKind::Camera => Some("camera"),
        PermissionKind::DisplayCapture => Some("displayCapture"),
        _ => None,
    }
}

fn permission_allowed_in_prefs(prefs: &serde_json::Map<String, Value>, key: &str) -> bool {
    prefs
        .get("permissions")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get(key))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn load_media_permissions(prefs: &serde_json::Map<String, Value>) -> Value {
    json!({
        "microphone": permission_allowed_in_prefs(prefs, "microphone"),
        "camera": permission_allowed_in_prefs(prefs, "camera"),
        "displayCapture": permission_allowed_in_prefs(prefs, "displayCapture"),
    })
}

fn is_media_permission_allowed(kind: PermissionKind) -> bool {
    let Some(key) = permission_key(kind) else {
        return false;
    };
    if std::env::var("MODESTY_ALLOW_MEDIA_PERMISSIONS")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
    {
        return true;
    }
    let prefs = read_json_map(&desktop_prefs_path());
    permission_allowed_in_prefs(&prefs, key)
}

fn patch_json_map(path: &Path, patch: &serde_json::Map<String, Value>) -> Value {
    let mut cur = read_json_map(path);
    for (k, v) in patch {
        cur.insert(k.clone(), v.clone());
    }
    write_json_map(path, &cur);
    Value::Object(cur)
}

/// The look of a new install until the person picks another one.
const NEW_INSTALL_THEME: &str = "sage";
/// The look everyone had before new installs got their own.
const EARLIER_THEME: &str = "rack";

/// The look to show while no theme has been picked. Only an install whose data folder was
/// never used gets the new one, and that answer is saved, because the folder fills up
/// within seconds. A folder in use keeps the earlier look, and nothing is written to it.
/// `older_dir` is where an earlier version kept its data, if that was somewhere else.
fn settle_start_theme(dir: &Path, older_dir: Option<&Path>) -> String {
    let prefs_path = dir.join("desktop-prefs.json");
    if let Some(theme) = read_json_map(&prefs_path)
        .get("startTheme")
        .and_then(|v| v.as_str())
    {
        return theme.to_string();
    }
    let unused = match fs::read_dir(dir) {
        // install.sh puts the app's own pages in `desktop` before the first start.
        Ok(mut entries) => entries.all(|e| e.is_ok_and(|e| e.file_name() == "desktop")),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if !unused || older_dir.is_some_and(Path::exists) {
        return EARLIER_THEME.to_string();
    }
    let mut choice = serde_json::Map::new();
    choice.insert("startTheme".into(), NEW_INSTALL_THEME.into());
    patch_json_map(&prefs_path, &choice);
    NEW_INSTALL_THEME.to_string()
}

/// On Windows the data folder used to be `.modesty` in the home folder.
fn older_data_dir() -> Option<PathBuf> {
    let chosen = std::env::var("MODESTY_DATA_DIR").is_ok_and(|v| !v.trim().is_empty());
    (cfg!(windows) && !chosen).then(|| home_dir().join(".modesty"))
}

fn load_widget_prefs() -> Value {
    let saved = read_json_map(&widget_prefs_path());
    json!({
        "theme": saved.get("theme").and_then(|v| v.as_str()).unwrap_or("rack"),
        "compact": saved.get("compact").and_then(|v| v.as_bool()).unwrap_or(false),
        "pinned": saved.get("pinned").and_then(|v| v.as_bool()).unwrap_or(true),
        "allWorkspaces": saved.get("allWorkspaces").and_then(|v| v.as_bool()).unwrap_or(true),
        "x": saved.get("x").and_then(|v| v.as_i64()),
        "y": saved.get("y").and_then(|v| v.as_i64()),
        "sessionId": saved.get("sessionId").and_then(|v| v.as_str()),
    })
}

fn normalize_ui_scale(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        1.0
    } else {
        raw.clamp(0.8, 1.6)
    }
}

fn resolve_desktop_dir_from_exe(exe: &Path) -> Option<PathBuf> {
    if let Some(exe_dir) = exe.parent() {
        // macOS .app bundle: Modesty.app/Contents/MacOS/modesty-desktop -> ../Resources/desktop
        if let Some(parent) = exe_dir.parent() {
            for rel in ["Resources/desktop", "share/modesty/desktop"] {
                let cand = parent.join(rel);
                if cand.join("renderer/index.html").is_file() {
                    return Some(cand);
                }
            }
        }
    }
    for ancestor in exe.ancestors() {
        let cand = ancestor.join("desktop");
        if cand.join("renderer/index.html").is_file() {
            return Some(cand);
        }
    }
    None
}

fn resolve_desktop_dir() -> Option<PathBuf> {
    if std::env::var("MODESTY_USE_EMBEDDED_ASSETS").as_deref() == Ok("1") {
        return None;
    }
    if let Ok(env_dir) = std::env::var("MODESTY_DESKTOP_DIR") {
        let p = PathBuf::from(env_dir);
        if p.join("renderer/index.html").is_file() {
            return Some(p);
        }
    }
    if let Ok(env_data) = std::env::var("MODESTY_DATA_DIR") {
        let trimmed = env_data.trim();
        if !trimmed.is_empty() {
            let p = expand_tilde(trimmed).join("desktop");
            if p.join("renderer/index.html").is_file() {
                return Some(p);
            }
        }
    }
    let installed_cand = modesty_dir().join("desktop");
    if installed_cand.join("renderer/index.html").is_file() {
        return Some(installed_cand);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(found) = resolve_desktop_dir_from_exe(&exe) {
            return Some(found);
        }
    }
    let cwd_cand = PathBuf::from("desktop");
    if cwd_cand.join("renderer/index.html").is_file() {
        return Some(cwd_cand);
    }
    let home_cand = home_dir().join("modesty/desktop");
    if home_cand.join("renderer/index.html").is_file() {
        return Some(home_cand);
    }
    // Only while developing: a released program must not carry the folder it was built in.
    #[cfg(debug_assertions)]
    {
        let compile_cand = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../desktop");
        if compile_cand.join("renderer/index.html").is_file() {
            return Some(compile_cand.canonicalize().unwrap_or(compile_cand));
        }
    }
    None
}

fn find_sibling_binary(name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let local = home_dir().join(".local/bin").join(&exe_name);
    if local.is_file() {
        return Some(local);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

const COMPANION: &str = "modesty-hologram";
/// What Modesty starts may look at nothing and listen to nothing: it draws, and asks the gateway what is going on.
const COMPANION_ARGS: [&str; 8] = [
    "--size",
    "compact",
    "--stay",
    "--no-mind",
    "--no-screen",
    "--no-camera",
    "--no-mic",
    "--no-speakers",
];

/// Is this the program file of the companion? An updated one is "(deleted)" while the old one still runs.
fn is_companion_file(exe: &Path) -> bool {
    exe.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.trim_end_matches(" (deleted)") == COMPANION)
}

/// The companions that run now, whoever started them. Only this user's: the others cannot be read.
fn companion_pids() -> Vec<u32> {
    let Ok(all) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    all.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|exe| is_companion_file(&exe))
        })
        .collect()
}

/// The mouse on the desktop: `status`, `start` (never a second one) or `stop`.
fn companion(does: &str) -> Value {
    let bin = find_sibling_binary(COMPANION);
    let mut running = companion_pids();
    let mut error = None;
    match (does, &bin) {
        ("start", Some(bin)) if running.is_empty() => {
            match no_console(&mut Command::new(bin))
                .args(COMPANION_ARGS)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    running.push(child.id());
                    std::thread::spawn(move || child.wait());
                }
                Err(e) => error = Some(e.to_string()),
            }
        }
        ("start", None) => error = Some(format!("{COMPANION} is not installed")),
        ("stop", _) => {
            for pid in &running {
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
            let patience = std::time::Instant::now();
            while !running.is_empty() && patience.elapsed() < Duration::from_millis(1500) {
                std::thread::sleep(Duration::from_millis(50));
                running = companion_pids();
            }
        }
        _ => {}
    }
    json!({ "ok": error.is_none(), "error": error, "installed": bin.is_some(), "running": !running.is_empty() })
}

fn resolve_modesty_bin() -> Option<PathBuf> {
    if let Ok(b) = std::env::var("MODESTY_BIN") {
        let p = PathBuf::from(b);
        if p.is_file() {
            return Some(p);
        }
    }
    find_sibling_binary("modesty")
}

fn hostname_str() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default()
}

fn platform_targets() -> (&'static str, &'static str) {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    match (os, arch) {
        ("linux", "x86_64") => ("desktop-linux-x86_64", "server-linux-x86_64"),
        ("linux", "aarch64") => ("desktop-linux-aarch64", "server-linux-aarch64"),
        ("macos", "aarch64") => ("desktop-macos-aarch64", "server-macos-aarch64"),
        ("macos", "x86_64") => ("desktop-macos-x86_64", "server-macos-x86_64"),
        ("windows", "aarch64") => ("desktop-windows-aarch64", "server-windows-aarch64"),
        _ => ("desktop-windows-x86_64", "server-windows-x86_64"),
    }
}

fn parse_bind_addr(api_base: &str, fallback: &str) -> String {
    if let Ok(u) = url::Url::parse(api_base) {
        if let Some(host) = u.host_str() {
            let h = if host == "localhost" {
                "127.0.0.1"
            } else {
                host
            };
            let port = u
                .port_or_known_default()
                .unwrap_or(if u.scheme() == "https" { 443 } else { 80 });
            return format!("{h}:{port}");
        }
    }
    fallback.to_string()
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| matches!(h, "127.0.0.1" | "localhost" | "::1" | "[::1]"))
        })
        .unwrap_or(false)
}

fn tcp_reachable(addr: &str) -> bool {
    addr.parse()
        .ok()
        .and_then(|sa| TcpStream::connect_timeout(&sa, Duration::from_millis(250)).ok())
        .is_some()
}

/// Keeps a console program from opening a window of its own on Windows.
fn no_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Modesty works in the folder its server starts in. Opened from the Finder that is the top of the
/// disk, which nobody can write to, and on Windows it can be the program's own folder. Both become
/// the home folder; any other folder stays, so a start from a project in a terminal works there.
fn backend_dir(start: Option<PathBuf>, program: Option<&Path>, home: Option<PathBuf>) -> PathBuf {
    let home = home.unwrap_or_else(|| PathBuf::from("."));
    match start {
        Some(dir) if dir.parent().is_some() && program != Some(dir.as_path()) => dir,
        _ => home,
    }
}

fn ensure_local_backend(api_base: &str, bind_addr: &str) -> Option<Child> {
    if !is_loopback_url(api_base) || tcp_reachable(bind_addr) {
        return None;
    }
    let bin = resolve_modesty_bin()?;
    let program = std::env::current_exe().ok();
    let dir = backend_dir(
        std::env::current_dir().ok(),
        program.as_deref().and_then(Path::parent),
        dirs::home_dir(),
    );
    let mut child = no_console(&mut Command::new(bin))
        .args(["serve", "--bind", bind_addr])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .ok()?;
    for _ in 0..30 {
        if tcp_reachable(bind_addr) {
            return Some(child);
        }
        if let Ok(Some(_)) = child.try_wait() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(75));
    }
    Some(child)
}

fn decode_png_icon(bytes: &[u8]) -> Option<Icon> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let frame = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => frame.to_vec(),
        png::ColorType::Rgb => frame
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => frame
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => frame.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        _ => return None,
    };
    Icon::from_rgba(rgba, info.width, info.height).ok()
}

fn load_window_icon(desktop_dir: Option<&Path>) -> Option<Icon> {
    if let Some(dir) = desktop_dir {
        if let Ok(bytes) = fs::read(dir.join("icon.png")) {
            if let Some(icon) = decode_png_icon(&bytes) {
                return Some(icon);
            }
        }
    }
    embedded_assets::get_embedded_asset("icon.png").and_then(decode_png_icon)
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("json") => "application/json; charset=utf-8",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        _ => "application/octet-stream",
    }
}

fn build_response(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    let body_len = body.len();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response.headers_mut().insert(CONTENT_TYPE, value);
    }
    if let Ok(len_val) = HeaderValue::from_str(&body_len.to_string()) {
        response.headers_mut().insert(CONTENT_LENGTH, len_val);
    }
    response
}

fn with_cache_control(
    mut response: Response<Vec<u8>>,
    directive: &'static str,
) -> Response<Vec<u8>> {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(directive));
    response
}

#[cfg(target_os = "linux")]
fn gnome_wallpaper_path() -> Option<PathBuf> {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.background", "picture-uri"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let raw = raw.trim_matches('\'').trim();
    if raw.is_empty() || raw == "null" {
        return None;
    }
    let path = raw.strip_prefix("file://")?;
    let p = PathBuf::from(path);
    p.is_file().then_some(p)
}

#[cfg(target_os = "linux")]
fn serve_linux_wallpaper() -> Option<Response<Vec<u8>>> {
    let p = gnome_wallpaper_path()?;
    let bytes = std::fs::read(&p).ok()?;
    let mime = mime_for_path(&p);
    Some(build_response(StatusCode::OK, mime, bytes))
}

/// What a piece on the stage may do when it is served from its own address: run
/// its own inline script and styles, show embedded pictures, and nothing else.
/// No network, no access to the app around it.
const PIECE_CSP: &str =
    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
img-src data: blob:; media-src data: blob:; font-src data:; sandbox allow-scripts";
const PIECE_PATH_PREFIX: &str = "/__piece/";
const PIECE_STORE_LIMIT: usize = 24;
const PIECE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Pages the app has asked to show with their scripts running. A frame filled
/// from `srcdoc` inherits the app's own script rules, which forbid inline
/// script; a page served from here carries `PIECE_CSP` instead. Held in memory
/// only, newest last, oldest dropped.
#[derive(Default)]
struct PieceStore {
    pieces: Mutex<VecDeque<(String, Arc<Vec<u8>>)>>,
}

impl PieceStore {
    /// Keeps the page and returns the path to load it from.
    fn put(&self, html: &str) -> Result<String, &'static str> {
        if html.is_empty() {
            return Err("Nothing to show");
        }
        if html.len() > PIECE_MAX_BYTES {
            return Err("This page is too large to run on the stage");
        }
        let id: String = new_bridge_key().chars().take(32).collect();
        let mut pieces = self.pieces.lock().map_err(|_| "Piece store unavailable")?;
        while pieces.len() >= PIECE_STORE_LIMIT {
            pieces.pop_front();
        }
        pieces.push_back((id.clone(), Arc::new(html.as_bytes().to_vec())));
        Ok(format!("{PIECE_PATH_PREFIX}{id}"))
    }

    fn get(&self, uri_path: &str) -> Option<Arc<Vec<u8>>> {
        let id = uri_path.strip_prefix(PIECE_PATH_PREFIX)?;
        let pieces = self.pieces.lock().ok()?;
        pieces
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, body)| Arc::clone(body))
    }
}

fn serve_piece_response(store: &PieceStore, uri_path: &str) -> Response<Vec<u8>> {
    let mut response = match store.get(uri_path) {
        Some(body) => build_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            body.as_ref().clone(),
        ),
        None => build_response(StatusCode::NOT_FOUND, "text/plain", b"Not found".to_vec()),
    };
    // Set on the miss too, so nothing served under this path can ever run as the app.
    response
        .headers_mut()
        .insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(PIECE_CSP));
    with_cache_control(response, "no-store")
}

fn serve_wallpaper_response() -> Response<Vec<u8>> {
    #[cfg(target_os = "linux")]
    if let Some(resp) = serve_linux_wallpaper() {
        return with_cache_control(resp, "no-store");
    }
    with_cache_control(
        build_response(StatusCode::NOT_FOUND, "text/plain", b"Not found".to_vec()),
        "no-store",
    )
}

fn normalize_protocol_rel_path(uri_path: &str) -> Result<PathBuf, Box<Response<Vec<u8>>>> {
    let raw = uri_path.trim_start_matches('/');
    let rel = if raw.is_empty() {
        "renderer/index.html"
    } else {
        raw
    };
    let mut clean = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => {
                return Err(Box::new(build_response(
                    StatusCode::FORBIDDEN,
                    "text/plain",
                    b"Forbidden".to_vec(),
                )));
            }
        }
    }
    Ok(clean)
}

fn serve_embedded_protocol_asset(uri_path: &str) -> Response<Vec<u8>> {
    let clean = match normalize_protocol_rel_path(uri_path) {
        Ok(p) => p,
        Err(resp) => return *resp,
    };
    let key = clean
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    match embedded_assets::get_embedded_asset(&key) {
        Some(bytes) => with_cache_control(
            build_response(
                StatusCode::OK,
                mime_for_path(Path::new(&key)),
                bytes.to_vec(),
            ),
            "private, max-age=3600",
        ),
        None => build_response(StatusCode::NOT_FOUND, "text/plain", b"Not found".to_vec()),
    }
}

fn serve_protocol_asset_cached(
    canonical_root: &Path,
    uri_path: &str,
    cache: Option<&ProtocolAssetCache>,
) -> Response<Vec<u8>> {
    let clean = match normalize_protocol_rel_path(uri_path) {
        Ok(p) => p,
        Err(resp) => return *resp,
    };
    let full = canonical_root.join(&clean);
    match full.canonicalize() {
        Ok(target) if target.starts_with(canonical_root) && target.is_file() => {
            let read_res = match cache {
                Some(c) => c.read_file(&target),
                None => fs::read(&target),
            };
            match read_res {
                Ok(bytes) => with_cache_control(
                    build_response(StatusCode::OK, mime_for_path(&target), bytes),
                    "private, max-age=3600",
                ),
                Err(_) => build_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "text/plain",
                    b"Read error".to_vec(),
                ),
            }
        }
        _ => build_response(StatusCode::NOT_FOUND, "text/plain", b"Not found".to_vec()),
    }
}

fn serve_protocol_asset_or_embedded(
    canonical_root: Option<&Path>,
    uri_path: &str,
    cache: Option<&ProtocolAssetCache>,
) -> Response<Vec<u8>> {
    match canonical_root {
        Some(root) => serve_protocol_asset_cached(root, uri_path, cache),
        None => serve_embedded_protocol_asset(uri_path),
    }
}

#[cfg(test)]
fn serve_protocol_asset(desktop_dir: &Path, uri_path: &str) -> Response<Vec<u8>> {
    let Ok(root) = desktop_dir.canonicalize() else {
        return build_response(StatusCode::NOT_FOUND, "text/plain", b"Not found".to_vec());
    };
    serve_protocol_asset_cached(&root, uri_path, None)
}

fn is_sensitive_home_path(resolved: &Path, home_real: &Path) -> bool {
    if !resolved.starts_with(home_real) {
        return false;
    }
    const BLOCKED: &[&str] = &[
        ".ssh",
        ".gnupg",
        ".aws",
        ".kube",
        ".netrc",
        ".modesty/master.key",
        ".modesty/vault.enc",
    ];
    BLOCKED
        .iter()
        .any(|rel| resolved.starts_with(home_real.join(rel)))
}

fn expand_user_path(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.to_ascii_lowercase().starts_with("file://") {
        return url::Url::parse(s).ok().and_then(|u| u.to_file_path().ok());
    }
    if s == "~" {
        return Some(home_dir());
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return Some(home_dir().join(rest));
    }
    Some(PathBuf::from(s))
}

/// Hands a link or file to Windows itself. `cmd /C start` is not safe here: it
/// cuts a link at the first `&` and runs the rest as commands.
#[cfg(target_os = "windows")]
fn open_with_system(target: &str) -> bool {
    use std::ffi::c_void;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            window: *mut c_void,
            verb: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    const SW_SHOWNORMAL: i32 = 1;
    if target.contains('\0') {
        return false;
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(target));
    // SAFETY: both strings end in a zero and outlive the call; null is allowed
    // for the window, parameters and directory. A result above 32 is success.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        ) > 32
    }
}

#[cfg(not(target_os = "windows"))]
fn open_with_system(target: &str) -> bool {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(target_os = "macos"))]
    let program = "xdg-open";
    Command::new(program)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn handle_read_html_file(raw_path: &str) -> Value {
    let Some(p) = expand_user_path(raw_path) else {
        return json!({ "ok": false, "error": "Empty or malformed path" });
    };
    let Ok(resolved) = p.canonicalize() else {
        return json!({ "ok": false, "error": "File not found" });
    };
    let home_real = home_dir().canonicalize().unwrap_or_else(|_| home_dir());
    let tmp_real = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    if !resolved.starts_with(&home_real) && !resolved.starts_with(&tmp_real) {
        return json!({ "ok": false, "error": "Path outside home or temp directory" });
    }
    if is_sensitive_home_path(&resolved, &home_real) {
        return json!({ "ok": false, "error": "Path is inside a protected credential directory" });
    }
    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "html" | "htm" | "svg") {
        return json!({ "ok": false, "error": format!("Unsupported preview extension: .{ext}") });
    }
    let Ok(meta) = fs::metadata(&resolved) else {
        return json!({ "ok": false, "error": "Cannot stat file" });
    };
    if !meta.is_file() {
        return json!({ "ok": false, "error": "Target is not a regular file" });
    }
    if meta.len() > MAX_HTML_PREVIEW_BYTES {
        return json!({ "ok": false, "error": "File exceeds 5 MB preview limit" });
    }
    match fs::read_to_string(&resolved) {
        Ok(content) => {
            json!({ "ok": true, "path": resolved.to_string_lossy(), "content": content })
        }
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

/// Largest picture accepted as a wallpaper (48 MiB).
const WALLPAPER_MAX_BYTES: usize = 48 * 1024 * 1024;

/// The file extension for bytes that are a picture a wallpaper setter accepts.
fn picture_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// A file name stem made from a piece's title: letters, digits, `-` and `_` only.
fn safe_file_stem(title: &str) -> String {
    let mut out = String::new();
    for c in title.trim().chars() {
        if c.is_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
        if out.chars().count() >= 60 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "piece".to_string()
    } else {
        out
    }
}

/// Write a picture into `dir` under its title. An existing file with the same bytes is
/// reused; a different file with that name is never overwritten (`-2`, `-3`, ... is added).
fn save_picture(dir: &Path, title: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let ext = picture_ext(bytes).ok_or("Only PNG, JPEG and WebP pictures can be saved here.")?;
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let stem = safe_file_stem(title);
    for n in 1..=99u32 {
        let name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let path = dir.join(name);
        match fs::read(&path) {
            Ok(existing) if existing == bytes => return Ok(path),
            Ok(_) => continue,
            Err(_) => {
                fs::write(&path, bytes)
                    .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
                return Ok(path);
            }
        }
    }
    Err("Too many pictures already use that name.".to_string())
}

/// Largest file the page may put into the Downloads folder (64 MiB).
const SAVE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// The longest part of `text` that fits into `max` bytes and ends between two letters.
fn cut_to_bytes(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A file name that somebody else may have chosen, as a stem and an ending with its dot.
/// It holds no folder, does not start hidden, and has no invisible signs that show the
/// letters in another order than they are.
fn safe_file_name(name: &str) -> (String, String) {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = last
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
        })
        .map(|c| if "<>:\"|?*".contains(c) { '-' } else { c })
        .collect();
    let clean = clean
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((stem, ext)) if !stem.trim().is_empty() && ext.len() <= 16 => {
            (stem.trim_end().to_string(), format!(".{ext}"))
        }
        _ => (clean, String::new()),
    };
    let stem = cut_to_bytes(&stem, 160).trim_end();
    // Windows keeps these names for devices, whatever ending they have.
    let device = stem.split('.').next().unwrap_or("").to_ascii_uppercase();
    let is_device = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (device.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device.ends_with(|c: char| c.is_ascii_digit()));
    let stem = match stem {
        "" => "file".to_string(),
        _ if is_device => format!("file-{stem}"),
        _ => stem.to_string(),
    };
    (stem, ext)
}

/// Writes a new file into `dir`. What is there already is never touched: the new file is
/// then called `name (2)`, `name (3)` and so on.
fn save_copy(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let (stem, ext) = safe_file_name(name);
    for n in 1..=999u32 {
        let path = dir.join(if n == 1 {
            format!("{stem}{ext}")
        } else {
            format!("{stem} ({n}){ext}")
        });
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not write {}: {e}", path.display())),
        };
        if let Err(e) = file.write_all(bytes) {
            drop(file);
            // Half a file would look like the whole one.
            let _ = fs::remove_file(&path);
            return Err(format!("Could not write {}: {e}", path.display()));
        }
        drop(file);
        mark_from_elsewhere(&path);
        return Ok(path);
    }
    Err("Too many files already use that name.".to_string())
}

/// Tells Windows that the file came from outside, as a browser does, so that Windows warns
/// before it runs one. Other systems save it without the right to run.
#[cfg(windows)]
fn mark_from_elsewhere(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    if let Err(e) = fs::write(&stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
        eprintln!("[modesty-desktop] could not mark a saved file: {e}");
    }
}

#[cfg(not(windows))]
fn mark_from_elsewhere(_path: &Path) {}

fn save_file_in(dir: &Path, name: &str, data_b64: &str) -> Value {
    use base64::Engine;
    if data_b64.len() > SAVE_MAX_BYTES / 3 * 4 + 8 {
        return json!({ "ok": false, "error": "This file is too large to save here." });
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data_b64.trim()) else {
        return json!({ "ok": false, "error": "The file did not arrive whole." });
    };
    match save_copy(dir, name, &bytes) {
        Ok(path) => json!({
            "ok": true,
            "path": path.to_string_lossy(),
            "name": path.file_name().map(|n| n.to_string_lossy()),
        }),
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

fn handle_save_file(name: &str, data_b64: &str) -> Value {
    let dir = dirs::download_dir().unwrap_or_else(|| home_dir().join("Downloads"));
    save_file_in(&dir, name, data_b64)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

fn run_quiet(program: &Path, args: &[&str]) -> Result<(), String> {
    let status = no_console(&mut Command::new(program))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Could not run {}: {e}", program.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} did not accept the picture.", program.display()))
    }
}

/// Make `path` the desktop background with whatever this desktop offers.
fn apply_wallpaper(path: &Path) -> Result<(), String> {
    let target = path.to_string_lossy();
    if let Some(omarchy) = find_on_path("omarchy") {
        return run_quiet(&omarchy, &["theme", "bg", "set", &target]);
    }
    if let Some(gsettings) = find_on_path("gsettings") {
        let uri = url::Url::from_file_path(path)
            .map(|u| u.to_string())
            .map_err(|()| "The picture path is not absolute.".to_string())?;
        for key in ["picture-uri", "picture-uri-dark"] {
            run_quiet(
                &gsettings,
                &["set", "org.gnome.desktop.background", key, &uri],
            )?;
        }
        return Ok(());
    }
    Err("This desktop has no known way to set a wallpaper.".to_string())
}

/// Save a picture (base64) under `dir` and make it the wallpaper with `apply`.
fn set_wallpaper_with(
    dir: &Path,
    title: &str,
    data_b64: &str,
    apply: &dyn Fn(&Path) -> Result<(), String>,
) -> Value {
    use base64::Engine;
    if data_b64.len() > WALLPAPER_MAX_BYTES / 3 * 4 + 8 {
        return json!({ "ok": false, "error": "That picture is too large to be a wallpaper." });
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data_b64.trim()) else {
        return json!({ "ok": false, "error": "The picture did not arrive whole." });
    };
    let path = match save_picture(dir, title, &bytes) {
        Ok(p) => p,
        Err(error) => return json!({ "ok": false, "error": error }),
    };
    match apply(&path) {
        Ok(()) => json!({ "ok": true, "path": path.to_string_lossy() }),
        Err(error) => {
            json!({ "ok": false, "saved": true, "path": path.to_string_lossy(), "error": error })
        }
    }
}

fn handle_set_wallpaper(title: &str, data_b64: &str) -> Value {
    let dir = dirs::picture_dir()
        .unwrap_or_else(|| home_dir().join("Pictures"))
        .join("Modesty");
    set_wallpaper_with(&dir, title, data_b64, &apply_wallpaper)
}

fn handle_open_path(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if let Ok(u) = url::Url::parse(s) {
        if matches!(u.scheme(), "http" | "https") {
            return open_with_system(u.as_str());
        }
    }
    let Some(p) = expand_user_path(s) else {
        return false;
    };
    let Ok(resolved) = p.canonicalize() else {
        return false;
    };
    let home_real = home_dir().canonicalize().unwrap_or_else(|_| home_dir());
    if !resolved.starts_with(&home_real) || is_sensitive_home_path(&resolved, &home_real) {
        return false;
    }
    if resolved.is_file() {
        let ext = resolved
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !ALLOWED_OPEN_EXTS.contains(&ext.as_str()) {
            if let Some(parent) = resolved.parent() {
                return open_with_system(&parent.to_string_lossy());
            }
            return false;
        }
    }
    open_with_system(&resolved.to_string_lossy())
}

fn append_log_line(file_name: &str, src: &str, msg: &str, detail: &str) {
    let dir = modesty_dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file_name))
    {
        let stamp = utc_stamp(SystemTime::now());
        let _ = writeln!(f, "{stamp} [{src}] {msg} {detail}");
    }
}

/// Formats a time as `YYYY-MM-DDTHH:MM:SSZ` so log lines can be matched to events.
fn utc_stamp(at: SystemTime) -> String {
    let secs = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (h, mi, sec) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    // Civil date from a day count, after Howard Hinnant's days_from_civil inverse.
    let z = secs / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{sec:02}Z")
}

/// Wraps a script the shell injects so it cannot leak or fail silently.
///
/// An injected script runs at the top level of the page. A top-level `const`
/// or `let` there stays declared, so the same script throws a SyntaxError on
/// its second run, and the page only sees an opaque "Script error." The
/// function scope keeps declarations local, and the catch reports any runtime
/// failure to the log under `shell:<label>` with its real message.
fn guarded_script(label: &str, body: &str) -> String {
    let source =
        serde_json::to_string(&format!("shell:{label}")).unwrap_or_else(|_| "\"shell\"".into());
    format!(
        "(() => {{ try {{ {body} }} catch (e) {{ try {{ window.modestyDesktop?.logError?.({source}, String((e && e.message) || e), String((e && e.stack) || '')); }} catch {{}} }} }})();"
    )
}

/// Size of the main window where the screen has room for it, and the smallest it may get.
const MAIN_SIZE: (f64, f64) = (1340.0, 860.0);
const MAIN_MIN_SIZE: (f64, f64) = (920.0, 620.0);
const REQUESTS_CARD_W: f64 = 380.0;
const REQUESTS_CARD_H: f64 = 176.0;
const REQUESTS_POLL: Duration = Duration::from_secs(2);

/// Ask the local Modesty what is waiting for the owner. A plain HTTP/1.0 request, so
/// the answer ends when the connection closes. Anything unexpected gives `None`.
fn fetch_room_requests(api_base: &str, token: &str) -> Option<Value> {
    use std::io::Read;
    use std::net::ToSocketAddrs;

    let parsed = url::Url::parse(api_base).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    let host = parsed.host_str()?.to_string();
    let port = parsed.port_or_known_default()?;
    let addr = (host.as_str(), port).to_socket_addrs().ok()?.next()?;
    let timeout = Duration::from_secs(5);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let auth = if token.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    let request = format!(
        "GET /api/rooms/requests HTTP/1.0\r\nHost: {host}:{port}\r\n{auth}Accept: application/json\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = Vec::new();
    stream.take(1024 * 1024).read_to_end(&mut raw).ok()?;
    parse_room_requests_response(&raw)
}

fn parse_room_requests_response(raw: &[u8]) -> Option<Value> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let status = head.lines().next()?.split_whitespace().nth(1)?;
    if status != "200" {
        return None;
    }
    serde_json::from_slice(&raw[split + 4..]).ok()
}

fn room_request_count(payload: &Value) -> usize {
    ["requests", "approvals"]
        .iter()
        .map(|k| {
            payload
                .get(k)
                .and_then(|v| v.as_array())
                .map_or(0, Vec::len)
        })
        .sum()
}

/// Keep the card up to date: pass on every list that has something in it, and the
/// first empty one after that so the card can close.
fn spawn_room_requests_poll(api_base: String, token: String, proxy: EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        let mut had_items = false;
        loop {
            let payload = fetch_room_requests(&api_base, &token)
                .unwrap_or_else(|| json!({"requests": [], "approvals": []}));
            let has_items = room_request_count(&payload) > 0;
            if (has_items || had_items)
                && proxy.send_event(UserEvent::RoomRequests(payload)).is_err()
            {
                return;
            }
            had_items = has_items;
            std::thread::sleep(REQUESTS_POLL);
        }
    });
}

/// Show the card without taking the keyboard away from what the person is typing in.
#[cfg(windows)]
fn show_without_focus(window: &Window) {
    use tao::platform::windows::WindowExtWindows;

    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    const SW_SHOWNOACTIVATE: i32 = 4;
    // SAFETY: the HWND belongs to this live window and the call is synchronous.
    unsafe {
        ShowWindow(window.hwnd(), SW_SHOWNOACTIVATE);
    }
}

#[cfg(not(windows))]
fn show_without_focus(window: &Window) {
    window.set_visible(true);
}

/// Take the card off the screen. On Windows it was shown behind the window library's
/// back, so the library still believes it is hidden and would not hide it again.
#[cfg(windows)]
fn hide_card(window: &Window) {
    use tao::platform::windows::WindowExtWindows;

    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    const SW_HIDE: i32 = 0;
    // SAFETY: the HWND belongs to this live window and the call is synchronous.
    unsafe {
        ShowWindow(window.hwnd(), SW_HIDE);
    }
}

#[cfg(not(windows))]
fn hide_card(window: &Window) {
    window.set_visible(false);
}

/// Only one card per signed-in person: the lock is held for as long as this runs.
#[cfg(windows)]
fn take_requests_lock() -> Option<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = modesty_dir();
    let _ = fs::create_dir_all(&dir);
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(dir.join("requests-card.lock"))
        .ok()
}

type ScreenArea = (tao::dpi::PhysicalPosition<i32>, tao::dpi::PhysicalSize<u32>);

/// The part of the window's screen that the taskbar leaves free.
#[cfg(windows)]
fn work_area(window: &Window) -> Option<ScreenArea> {
    use tao::platform::windows::WindowExtWindows;

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }
    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    }
    const MONITOR_DEFAULTTOPRIMARY: u32 = 1;
    let mut info = MonitorInfo {
        size: std::mem::size_of::<MonitorInfo>() as u32,
        ..Default::default()
    };
    // SAFETY: the HWND belongs to this live window, and `info` is a MONITORINFO of the
    // size it states that outlives the call.
    let ok = unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(window.hwnd(), MONITOR_DEFAULTTOPRIMARY),
            &mut info,
        )
    };
    let work = info.work;
    let width = u32::try_from(work.right - work.left).ok()?;
    let height = u32::try_from(work.bottom - work.top).ok()?;
    (ok != 0 && width > 0 && height > 0).then(|| {
        (
            tao::dpi::PhysicalPosition::new(work.left, work.top),
            tao::dpi::PhysicalSize::new(width, height),
        )
    })
}

/// Other systems keep windows clear of their bars themselves.
#[cfg(not(windows))]
fn work_area(_window: &Window) -> Option<ScreenArea> {
    None
}

/// Room left for the menu bar, the Dock or a panel where the system does not tell us its size.
const UNKNOWN_BARS_H: f64 = 90.0;

/// The largest size up to `want` that fits into `area` with the window's own `border` around it.
fn fitted_size(want: (f64, f64), area: (f64, f64), border: (f64, f64)) -> (f64, f64) {
    (
        want.0.min(area.0 - border.0).max(1.0),
        want.1.min(area.1 - border.1).max(1.0),
    )
}

/// Keeps the main window inside the usable part of the screen. Windows opens a window at the size
/// asked for, so on a small or enlarged screen the message box ended up behind the taskbar.
fn fit_main_window(window: &Window) {
    let Some(monitor) = window
        .current_monitor()
        .or_else(|| window.primary_monitor())
    else {
        return;
    };
    let scale = monitor.scale_factor();
    let known = work_area(window);
    let (pos, size) = known.unwrap_or_else(|| (monitor.position(), monitor.size()));
    let pos = pos.to_logical::<f64>(scale);
    let mut area = size.to_logical::<f64>(scale);
    if known.is_none() {
        area.height -= UNKNOWN_BARS_H;
    }
    if area.width < 1.0 || area.height < 1.0 {
        return;
    }
    let outer = window.outer_size().to_logical::<f64>(scale);
    let inner = window.inner_size().to_logical::<f64>(scale);
    let border = (
        (outer.width - inner.width).max(0.0),
        (outer.height - inner.height).max(0.0),
    );
    let area = (area.width, area.height);
    let min = fitted_size(MAIN_MIN_SIZE, area, border);
    let fit = fitted_size(MAIN_SIZE, area, border);
    if min != MAIN_MIN_SIZE {
        window.set_min_inner_size(Some(LogicalSize::new(min.0, min.1)));
    }
    if fit != MAIN_SIZE {
        window.set_inner_size(LogicalSize::new(fit.0, fit.1));
    }
    if known.is_some() {
        window.set_outer_position(LogicalPosition::new(
            pos.x + ((area.0 - fit.0 - border.0) / 2.0).max(0.0),
            pos.y + ((area.1 - fit.1 - border.1) / 2.0).max(0.0),
        ));
    }
}

fn snap_widget(window: &Window, corner: &str) -> Option<(i32, i32)> {
    let monitor = window
        .current_monitor()
        .or_else(|| window.primary_monitor())?;
    let scale = monitor.scale_factor();
    let (m_pos, m_sz) = work_area(window).unwrap_or_else(|| (monitor.position(), monitor.size()));
    let m_pos = m_pos.to_logical::<f64>(scale);
    let m_sz = m_sz.to_logical::<f64>(scale);
    let w_sz = window.outer_size().to_logical::<f64>(scale);
    let (x, y) = match corner {
        "top-left" => (m_pos.x + WIDGET_EDGE_MARGIN, m_pos.y + WIDGET_EDGE_MARGIN),
        "top-right" => (
            m_pos.x + m_sz.width - w_sz.width - WIDGET_EDGE_MARGIN,
            m_pos.y + WIDGET_EDGE_MARGIN,
        ),
        "bottom-left" => (
            m_pos.x + WIDGET_EDGE_MARGIN,
            m_pos.y + m_sz.height - w_sz.height - WIDGET_EDGE_MARGIN,
        ),
        _ => (
            m_pos.x + m_sz.width - w_sz.width - WIDGET_EDGE_MARGIN,
            m_pos.y + m_sz.height - w_sz.height - WIDGET_EDGE_MARGIN,
        ),
    };
    window.set_outer_position(LogicalPosition::new(x, y));
    Some((x.round() as i32, y.round() as i32))
}

fn send_ipc_reply(webview: &WebView, id: u64, ok: bool, payload: &Value) {
    let json_payload = serde_json::to_string(payload).unwrap_or_else(|_| "null".into());
    let js = guarded_script(
        "ipc-reply",
        &format!("window.__modestyIpcResolve({id},{ok},{json_payload});"),
    );
    let _ = webview.evaluate_script(&js);
}

struct IpcCtx<'a> {
    cfg: &'a AppConfig,
    window: &'a Window,
    webview: &'a WebView,
    proxy: &'a EventLoopProxy<UserEvent>,
    control_flow: &'a mut ControlFlow,
    pieces: &'a PieceStore,
}

fn handle_ipc(ctx: IpcCtx<'_>, id: u64, cmd: &str, args: Value) {
    let IpcCtx {
        cfg,
        window,
        webview,
        proxy,
        control_flow,
        pieces,
    } = ctx;
    match cmd {
        "desktop:get-config" => {
            let prefs = read_json_map(&desktop_prefs_path());
            let ui_scale =
                normalize_ui_scale(prefs.get("uiScale").and_then(|v| v.as_f64()).unwrap_or(1.0));
            let glass_saved = prefs
                .get("glassWindow")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let (desktop_plat, server_plat) = platform_targets();
            send_ipc_reply(
                webview,
                id,
                true,
                &json!({
                    "apiBase": cfg.api_base,
                    "apiToken": cfg.api_token,
                    "bindAddr": cfg.bind_addr,
                    "homeDir": home_dir().to_string_lossy(),
                    "clientOrigin": cfg.client_origin,
                    "glassWindow": cfg.glass_window,
                    "glassWindowSaved": glass_saved,
                    "uiScale": ui_scale,
                    "startTheme": cfg.start_theme,
                    "appVersion": APP_VERSION,
                    "frameless": !cfg.widget_mode && std::env::var("MODESTY_NATIVE_TITLEBAR").as_deref() != Ok("1"),
                    "desktopPlatform": desktop_plat,
                    "serverPlatform": server_plat,
                }),
            );
        }
        "desktop:stage-piece" => {
            let html = args.get("html").and_then(|v| v.as_str()).unwrap_or("");
            match pieces.put(html) {
                Ok(path) => send_ipc_reply(webview, id, true, &Value::String(path)),
                Err(why) => send_ipc_reply(webview, id, false, &Value::String(why.into())),
            }
        }
        "desktop:read-html-file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            send_ipc_reply(webview, id, true, &handle_read_html_file(p));
        }
        "desktop:open-path" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            send_ipc_reply(webview, id, true, &Value::Bool(handle_open_path(p)));
        }
        "desktop:set-wallpaper" => {
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let data = args.get("data").and_then(|v| v.as_str()).unwrap_or("");
            send_ipc_reply(webview, id, true, &handle_set_wallpaper(title, data));
        }
        "desktop:save-file" => {
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let data = args.get("data").and_then(|v| v.as_str()).unwrap_or("");
            send_ipc_reply(webview, id, true, &handle_save_file(name, data));
        }
        "desktop:set-glass-window" => {
            let enabled = args
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut patch = serde_json::Map::new();
            patch.insert("glassWindow".into(), Value::Bool(enabled));
            patch_json_map(&desktop_prefs_path(), &patch);
            send_ipc_reply(
                webview,
                id,
                true,
                &json!({
                    "ok": true,
                    "glassWindowSaved": enabled,
                    "needsRelaunch": enabled != cfg.glass_window,
                }),
            );
        }
        "desktop:set-ui-scale" => {
            let scale =
                normalize_ui_scale(args.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0));
            let _ = webview.zoom(scale);
            let mut patch = serde_json::Map::new();
            patch.insert("uiScale".into(), json!(scale));
            patch_json_map(&desktop_prefs_path(), &patch);
            send_ipc_reply(webview, id, true, &json!({ "ok": true, "uiScale": scale }));
        }
        "desktop:get-permissions" => {
            let prefs = read_json_map(&desktop_prefs_path());
            send_ipc_reply(webview, id, true, &load_media_permissions(&prefs));
        }
        "desktop:set-permission" => {
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let granted = args
                .get("granted")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !matches!(kind, "microphone" | "camera" | "displayCapture") {
                send_ipc_reply(
                    webview,
                    id,
                    false,
                    &Value::String(format!("unsupported permission kind: {kind}")),
                );
                return;
            }
            let mut cur = read_json_map(&desktop_prefs_path());
            let mut perms = cur
                .get("permissions")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            perms.insert(kind.to_string(), Value::Bool(granted));
            cur.insert("permissions".into(), Value::Object(perms));
            write_json_map(&desktop_prefs_path(), &cur);
            send_ipc_reply(webview, id, true, &load_media_permissions(&cur));
        }
        "desktop:launch-hologram" | "desktop:companion" => {
            let does =
                args.get("does")
                    .and_then(Value::as_str)
                    .unwrap_or(if cmd == "desktop:companion" {
                        "status"
                    } else {
                        "start"
                    });
            send_ipc_reply(webview, id, true, &companion(does));
        }
        "desktop:launch-widget" => {
            let ok = std::env::current_exe()
                .ok()
                .and_then(|exe| Command::new(exe).arg("--widget").spawn().ok())
                .is_some();
            send_ipc_reply(webview, id, true, &json!({ "ok": ok }));
        }
        "desktop:relaunch" => {
            if let Ok(exe) = std::env::current_exe() {
                let mut cmd = Command::new(exe);
                if cfg.widget_mode {
                    cmd.arg("--widget");
                }
                let _ = cmd.spawn();
            }
            send_ipc_reply(webview, id, true, &Value::Bool(true));
            *control_flow = ControlFlow::Exit;
        }
        "desktop:install-update" => {
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("desktop")
                .to_ascii_lowercase();
            let channel = args
                .get("channel")
                .and_then(|v| v.as_str())
                .unwrap_or("stable")
                .to_string();
            let install_url = args
                .get("installUrl")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if kind == "server" {
                if let Some(bin) = resolve_modesty_bin() {
                    let api_base = cfg.api_base.clone();
                    let api_token = cfg.api_token.clone();
                    let proxy_bg = proxy.clone();
                    std::thread::spawn(move || {
                        let mut c = Command::new(&bin);
                        no_console(&mut c);
                        c.args([
                            "update",
                            "install",
                            "--url",
                            &api_base,
                            "--channel",
                            &channel,
                            "--dest",
                            &bin.to_string_lossy(),
                        ]);
                        if !api_token.is_empty() {
                            c.env("MODESTY_GATEWAY_TOKEN", &api_token);
                        }
                        let payload = match c.output() {
                            Ok(out) if out.status.success() => json!({
                                "ok": true,
                                "verified": true,
                                "needsRelaunch": true,
                                "action": "server-installed",
                                "message": String::from_utf8_lossy(&out.stdout).trim().to_string(),
                            }),
                            Ok(out) => json!({
                                "ok": false,
                                "error": String::from_utf8_lossy(&out.stderr).trim().to_string(),
                            }),
                            Err(e) => json!({ "ok": false, "error": e.to_string() }),
                        };
                        let _ = proxy_bg.send_event(UserEvent::IpcReply {
                            id,
                            ok: true,
                            payload,
                        });
                    });
                    return;
                }
            }
            if !install_url.is_empty() && handle_open_path(&install_url) {
                send_ipc_reply(
                    webview,
                    id,
                    true,
                    &json!({ "ok": true, "action": "opened-url", "message": "Opened update link in your browser." }),
                );
            } else {
                send_ipc_reply(
                    webview,
                    id,
                    true,
                    &json!({ "ok": false, "error": "No update installer URL available" }),
                );
            }
        }
        "desktop:log-error" | "widget:log-error" => {
            let file = if cmd.starts_with("widget") {
                "widget.log"
            } else {
                "desktop.log"
            };
            let src = args.get("source").and_then(|v| v.as_str()).unwrap_or("ui");
            let msg = args.get("message").and_then(|v| v.as_str()).unwrap_or("");
            let detail = args.get("detail").and_then(|v| v.as_str()).unwrap_or("");
            append_log_line(file, src, msg, detail);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:minimize" => {
            window.set_minimized(true);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:maximize" => {
            window.set_maximized(!window.is_maximized());
            send_ipc_reply(webview, id, true, &Value::Bool(window.is_maximized()));
        }
        "window:is-maximized" => {
            send_ipc_reply(webview, id, true, &Value::Bool(window.is_maximized()));
        }
        "window:start-drag" => {
            let _ = window.drag_window();
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:start-resize" => {
            let dir = match args.get("dir").and_then(|v| v.as_str()).unwrap_or("") {
                "n" => Some(ResizeDirection::North),
                "s" => Some(ResizeDirection::South),
                "e" => Some(ResizeDirection::East),
                "w" => Some(ResizeDirection::West),
                "ne" => Some(ResizeDirection::NorthEast),
                "nw" => Some(ResizeDirection::NorthWest),
                "se" => Some(ResizeDirection::SouthEast),
                "sw" => Some(ResizeDirection::SouthWest),
                _ => None,
            };
            if let Some(d) = dir {
                let _ = window.drag_resize_window(d);
            }
            send_ipc_reply(webview, id, true, &Value::Bool(dir.is_some()));
        }
        "window:close" => {
            send_ipc_reply(webview, id, true, &Value::Bool(true));
            *control_flow = ControlFlow::Exit;
        }
        "window:set-always-on-top" => {
            let on = args
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            window.set_always_on_top(on);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:set-size" => {
            if let (Some(w), Some(h)) = (
                args.get("width").and_then(|v| v.as_f64()),
                args.get("height").and_then(|v| v.as_f64()),
            ) {
                if w > 100.0 && h > 80.0 {
                    window.set_inner_size(LogicalSize::new(w, h));
                }
            }
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "widget:get-config" => {
            send_ipc_reply(
                webview,
                id,
                true,
                &json!({
                    "apiBase": cfg.api_base,
                    "apiToken": cfg.api_token,
                    "clientOrigin": cfg.client_origin,
                    "shortcut": std::env::var("MODESTY_WIDGET_SHORTCUT").unwrap_or_else(|_| "CommandOrControl+Shift+M".into()),
                    "platform": std::env::consts::OS,
                    "prefs": load_widget_prefs(),
                }),
            );
        }
        "widget:set-prefs" => {
            let mut clean = serde_json::Map::new();
            if let Some(obj) = args.as_object() {
                for key in ["theme", "compact", "pinned", "allWorkspaces", "sessionId"] {
                    if let Some(val) = obj.get(key) {
                        clean.insert(key.into(), val.clone());
                    }
                }
            }
            patch_json_map(&widget_prefs_path(), &clean);
            let next = load_widget_prefs();
            if let Some(compact) = clean.get("compact").and_then(|v| v.as_bool()) {
                let (w, h) = if compact {
                    (WIDGET_COMPACT_W, WIDGET_COMPACT_H)
                } else {
                    (WIDGET_FULL_W, WIDGET_FULL_H)
                };
                window.set_inner_size(LogicalSize::new(w, h));
            }
            if let Some(pinned) = next.get("pinned").and_then(|v| v.as_bool()) {
                window.set_always_on_top(pinned);
            }
            send_ipc_reply(webview, id, true, &next);
        }
        "requests:show" => {
            if cfg.requests_mode {
                let _ = snap_widget(window, "bottom-right");
                show_without_focus(window);
            }
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "requests:hide" => {
            if cfg.requests_mode {
                hide_card(window);
            }
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "widget:hide" => {
            window.set_minimized(true);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "widget:snap" => {
            let corner = args
                .get("corner")
                .and_then(|v| v.as_str())
                .unwrap_or("bottom-right");
            if let Some((x, y)) = snap_widget(window, corner) {
                let mut patch = serde_json::Map::new();
                patch.insert("x".into(), json!(x));
                patch.insert("y".into(), json!(y));
                patch_json_map(&widget_prefs_path(), &patch);
            }
            send_ipc_reply(webview, id, true, &load_widget_prefs());
        }
        "widget:open-full-app" => {
            let ok = std::env::current_exe()
                .ok()
                .and_then(|exe| Command::new(exe).spawn().ok())
                .is_some();
            send_ipc_reply(webview, id, true, &Value::Bool(ok));
        }
        "widget:quit" => {
            send_ipc_reply(webview, id, true, &Value::Bool(true));
            *control_flow = ControlFlow::Exit;
        }
        "focus_webview" => {
            window.set_focus();
            let _ = webview.focus();
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        _ => send_ipc_reply(
            webview,
            id,
            false,
            &Value::String(format!("Unknown IPC command: {cmd}")),
        ),
    }
}

const BRIDGE_KEY_SLOT: &str = "__MODESTY_BRIDGE_KEY__";

/// A fresh secret for this run. The bridge script carries it and the shell
/// refuses any command without it. WebKitGTK lets a frame inside the page post
/// to the same message handler as the page, and the message does not say which
/// frame sent it, so this is what keeps a piece on the stage from giving the
/// shell commands.
fn new_bridge_key() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    (0..4u64)
        .map(|i| {
            // Each `RandomState` is keyed from the operating system's random source.
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(i);
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

fn bridge_script(key: &str) -> String {
    BRIDGE_JS.replace(BRIDGE_KEY_SLOT, key)
}

fn ipc_key_matches(message: &Value, key: &str) -> bool {
    !key.is_empty() && message.get("key").and_then(|k| k.as_str()) == Some(key)
}

fn allow_navigation(url: &str) -> bool {
    url.starts_with("modesty://localhost/")
        // WebView2 maps the custom protocol to this local origin.
        || (cfg!(windows) && url.starts_with("http://modesty.localhost/"))
        || url == "about:blank"
        // WebKitGTK asks about frames inside the page too. A piece on the stage
        // or the wall is a sandboxed frame filled from `srcdoc`; refusing it
        // leaves a blank white page. Only a frame can ever hold this address.
        // The `#` form is a link to a heading inside the same piece.
        || url == "about:srcdoc"
        || url.starts_with("about:srcdoc#")
}

#[cfg(windows)]
fn frost_chat_window(window: &Window) {
    use tao::platform::windows::WindowExtWindows;

    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }
    #[repr(C)]
    struct CompositionData {
        attribute: u32,
        data: *mut AccentPolicy,
        size: usize,
    }
    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn SetWindowCompositionAttribute(hwnd: isize, data: *mut CompositionData) -> i32;
    }

    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
    let mut policy = AccentPolicy {
        state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
        flags: 0,
        // AABBGGRR. Use a light tint here since the renderer adds its own.
        gradient_color: 0x2418100c,
        animation_id: 0,
    };
    let mut data = CompositionData {
        attribute: WCA_ACCENT_POLICY,
        data: &mut policy,
        size: std::mem::size_of::<AccentPolicy>(),
    };
    // SAFETY: the HWND and both C-layout buffers remain live for this synchronous call.
    if unsafe { SetWindowCompositionAttribute(window.hwnd(), &mut data) } == 0 {
        eprintln!("Windows acrylic unavailable, keeping the transparent chat surface");
    }
}

/// Whether a child at `(x, y, width, height)` leaves no part of the window visible.
#[cfg(target_os = "linux")]
fn covers_window(child: (i32, i32, i32, i32), window: (i32, i32)) -> bool {
    let (x, y, width, height) = child;
    x <= 0 && y <= 0 && x + width >= window.0 && y + height >= window.1
}

/// Stop GTK from repainting the window background underneath the web view.
///
/// GTK fills the whole window in software on every frame, then the web view
/// covers all of it. At 3840x2400 that fill took most of each frame. When the
/// web view covers the window, draw only the web view. GTK still reports the
/// window as opaque, so the compositor does not blend or blur behind it. A
/// window with a client-side shadow has a margin around the web view, and GTK
/// keeps drawing that one.
#[cfg(target_os = "linux")]
fn skip_covered_background(window: &Window) {
    use gtk::prelude::*;
    use tao::platform::unix::WindowExtUnix;

    window.gtk_window().connect_draw(|win, cr| {
        let Some(child) = win.child().filter(|c| c.is_visible()) else {
            return gtk::glib::Propagation::Proceed;
        };
        let area = child.allocation();
        if !covers_window(
            (area.x(), area.y(), area.width(), area.height()),
            (win.allocated_width(), win.allocated_height()),
        ) {
            return gtk::glib::Propagation::Proceed;
        }
        win.propagate_draw(&child, cr);
        gtk::glib::Propagation::Stop
    });
}

fn main() -> wry::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("modesty-desktop {APP_VERSION} (Native Rust WebView Shell)\nUsage: modesty-desktop [--widget] [--requests] [--version] [--help]");
        return Ok(());
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("modesty-desktop {APP_VERSION}");
        return Ok(());
    }
    // The confirm card for chat-room requests: a small widget-style window that stays
    // hidden until something is waiting.
    let requests_mode = args.iter().any(|a| a == "--requests");
    let widget_mode = requests_mode || args.iter().any(|a| a == "--widget");
    #[cfg(windows)]
    let _requests_lock = if requests_mode {
        match take_requests_lock() {
            Some(lock) => Some(lock),
            None => return Ok(()),
        }
    } else {
        None
    };

    #[cfg(target_os = "linux")]
    {
        // Bypass ibus-gtk3 <-> WebKitGTK 2.52 <-> wry preedit keyboard lockups on X11/Wayland.
        if std::env::var_os("MODESTY_KEEP_IM_MODULE").is_none()
            && std::env::var_os("GTK_IM_MODULE").is_none()
        {
            std::env::set_var("GTK_IM_MODULE", "gtk-im-context-simple");
        }
        // WebKitGTK renders on GPU by default; the DMABUF renderer is opt-out only.
        // WEBKIT_DISABLE_DMABUF_RENDERER=1 restores the old software-rendering path
        // (escape hatch for historical NVIDIA repaint/input stalls on some Linux setups).
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "0");
        }
    }

    let desktop_dir = resolve_desktop_dir();
    // Before the server starts: it fills the folder this looks at.
    let start_theme = settle_start_theme(&modesty_dir(), older_data_dir().as_deref());
    let saved = read_json_map(&desktop_prefs_path());

    let bind_env = std::env::var("MODESTY_BIND").unwrap_or_else(|_| "127.0.0.1:8790".into());
    let api_base = std::env::var("MODESTY_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            saved
                .get("gatewayUrl")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| format!("http://{bind_env}"))
        .trim_end_matches('/')
        .to_string();

    let api_token = std::env::var("MODESTY_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            saved
                .get("gatewayToken")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
        .or_else(|| {
            ["gateway_token", "gateway.token"]
                .into_iter()
                .find_map(|f| {
                    fs::read_to_string(modesty_dir().join(f))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
        })
        .unwrap_or_default();

    let bind_addr = parse_bind_addr(&api_base, &bind_env);
    let glass_window = std::env::var("MODESTY_GLASS_WINDOW").as_deref() == Ok("1")
        || saved
            .get("glassWindow")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let initial_scale =
        normalize_ui_scale(saved.get("uiScale").and_then(|v| v.as_f64()).unwrap_or(1.0));

    let backend_child = Arc::new(Mutex::new(if widget_mode {
        None
    } else {
        ensure_local_backend(&api_base, &bind_addr)
    }));

    let cfg = AppConfig {
        widget_mode,
        requests_mode,
        api_base,
        api_token,
        bind_addr,
        client_origin: hostname_str(),
        glass_window,
        start_theme,
        backend_child: backend_child.clone(),
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut wb = WindowBuilder::new().with_window_icon(load_window_icon(desktop_dir.as_deref()));
    wb = if requests_mode {
        wb.with_title("Modesty Requests")
            .with_inner_size(LogicalSize::new(REQUESTS_CARD_W, REQUESTS_CARD_H))
            .with_decorations(false)
            .with_transparent(true)
            .with_background_color((0, 0, 0, 0))
            .with_resizable(false)
            .with_always_on_top(true)
            .with_focused(false)
            .with_visible(false)
    } else if widget_mode {
        let wp = load_widget_prefs();
        let compact = wp.get("compact").and_then(|v| v.as_bool()).unwrap_or(false);
        let pinned = wp.get("pinned").and_then(|v| v.as_bool()).unwrap_or(true);
        let (w, h) = if compact {
            (WIDGET_COMPACT_W, WIDGET_COMPACT_H)
        } else {
            (WIDGET_FULL_W, WIDGET_FULL_H)
        };
        wb.with_title("Modesty Widget")
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(WIDGET_COMPACT_W, WIDGET_COMPACT_H))
            .with_decorations(false)
            .with_transparent(true)
            .with_background_color((0, 0, 0, 0))
            .with_resizable(false)
            .with_always_on_top(pinned)
    } else {
        let native_bar = std::env::var("MODESTY_NATIVE_TITLEBAR").as_deref() == Ok("1");
        let main_wb = wb
            .with_title("Modesty")
            .with_inner_size(LogicalSize::new(MAIN_SIZE.0, MAIN_SIZE.1))
            .with_min_inner_size(LogicalSize::new(MAIN_MIN_SIZE.0, MAIN_MIN_SIZE.1))
            .with_decorations(native_bar)
            .with_transparent(glass_window)
            // Stay hidden until the first page load finishes: the window
            // otherwise shows as a blank/empty frame for the ~1s the web
            // view takes to paint (#116). Fallback timer below reveals
            // it if the load handler never fires.
            .with_visible(false);
        if glass_window {
            main_wb.with_background_color((0, 0, 0, 0))
        } else {
            main_wb
        }
    };
    #[cfg(windows)]
    let wb = if requests_mode {
        use tao::platform::windows::WindowBuilderExtWindows;
        wb.with_skip_taskbar(true)
    } else {
        wb
    };
    #[cfg(windows)]
    let wb = if glass_window && !widget_mode {
        use tao::platform::windows::WindowBuilderExtWindows;
        std::env::set_var("WEBVIEW2_DEFAULT_BACKGROUND_COLOR", "00000000");
        wb.with_no_redirection_bitmap(true)
    } else {
        wb
    };
    // GDK already starts each frame from a cleared buffer, so tao does not need
    // to clear a transparent window again.
    #[cfg(target_os = "linux")]
    let wb = {
        use tao::platform::unix::WindowBuilderExtUnix;
        wb.with_transparent_draw(false)
    };
    let window = wb.build(&event_loop).expect("failed to create window");
    #[cfg(target_os = "linux")]
    skip_covered_background(&window);

    if requests_mode {
        let _ = snap_widget(&window, "bottom-right");
    } else if widget_mode {
        let wp = load_widget_prefs();
        if let (Some(x), Some(y)) = (
            wp.get("x").and_then(|v| v.as_i64()),
            wp.get("y").and_then(|v| v.as_i64()),
        ) {
            window.set_outer_position(LogicalPosition::new(x as f64, y as f64));
        } else {
            let _ = snap_widget(&window, "bottom-right");
        }
    } else {
        fit_main_window(&window);
    }

    #[cfg(windows)]
    if glass_window && !widget_mode {
        frost_chat_window(&window);
    }

    let proto_root = desktop_dir
        .as_ref()
        .map(|d| d.canonicalize().unwrap_or_else(|_| d.clone()));
    let proto_cache = Arc::new(ProtocolAssetCache::new());
    let pieces = Arc::new(PieceStore::default());
    let proto_pieces = Arc::clone(&pieces);
    let debug_protocol = std::env::var_os("MODESTY_DESKTOP_DEBUG").is_some();
    let ipc_proxy = proxy.clone();
    let ext_proxy = proxy.clone();
    let perm_proxy = proxy.clone();
    let start_url = if requests_mode {
        "modesty://localhost/widget/requests.html"
    } else if widget_mode {
        "modesty://localhost/widget/widget.html"
    } else {
        "modesty://localhost/renderer/index.html"
    };

    let bridge_key = new_bridge_key();
    let builder = WebViewBuilder::new()
        .with_user_agent(format!("ModestyDesktop/{APP_VERSION}"))
        // Default-deny microphone, camera, and screen capture until the user
        // explicitly grants the capability in desktop preferences.
        .with_permission_handler(move |kind| {
            if is_media_permission_allowed(kind) {
                PermissionResponse::Allow
            } else {
                if let Some(key) = permission_key(kind) {
                    let _ = perm_proxy.send_event(UserEvent::PermissionDenied(key));
                }
                PermissionResponse::Deny
            }
        })
        .with_transparent(widget_mode || glass_window)
        .with_clipboard(true)
        .with_focused(!requests_mode)
        .with_initialization_script(bridge_script(&bridge_key))
        .with_custom_protocol("modesty".into(), move |_id, req| {
            let path = req.uri().path();
            if debug_protocol {
                eprintln!("[modesty-desktop] protocol request: {path}");
            }
            let resp = if path.trim_start_matches('/') == "__wallpaper" {
                serve_wallpaper_response()
            } else if path.starts_with(PIECE_PATH_PREFIX) {
                serve_piece_response(&proto_pieces, path)
            } else {
                serve_protocol_asset_or_embedded(proto_root.as_deref(), path, Some(&proto_cache))
            };
            resp.map(Into::into)
        })
        .with_ipc_handler(move |req| {
            if let Ok(v) = serde_json::from_str::<Value>(req.body()) {
                if !ipc_key_matches(&v, &bridge_key) {
                    return;
                }
                if let (Some(id), Some(cmd)) = (
                    v.get("id").and_then(|x| x.as_u64()),
                    v.get("cmd").and_then(|x| x.as_str()),
                ) {
                    let args = v.get("args").cloned().unwrap_or(Value::Null);
                    let _ = ipc_proxy.send_event(UserEvent::Ipc {
                        id,
                        cmd: cmd.to_string(),
                        args,
                    });
                }
            }
        })
        .with_navigation_handler(|url| allow_navigation(&url))
        .with_new_window_req_handler(move |url, _| {
            let _ = ext_proxy.send_event(UserEvent::OpenExternal(url));
            NewWindowResponse::Deny
        })
        .with_on_page_load_handler({
            let load_proxy = proxy.clone();
            let is_widget = widget_mode;
            let is_requests = requests_mode;
            move |ev, _| {
                if matches!(ev, wry::PageLoadEvent::Finished) {
                    if !is_widget {
                        let _ = load_proxy.send_event(UserEvent::RevealWindow);
                    }
                    if !is_requests {
                        let _ = load_proxy.send_event(UserEvent::FocusWebView);
                    }
                }
            }
        })
        .with_url(start_url);

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let webview = builder.build(&window)?;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().expect("GTK default vbox missing");
        builder.build_gtk(vbox)?
    };

    if requests_mode {
        spawn_room_requests_poll(cfg.api_base.clone(), cfg.api_token.clone(), proxy.clone());
    } else {
        let _ = webview.focus();
    }

    if !widget_mode {
        // Fallback if the page-load handler never fires (stalled web
        // view, protocol error): reveal the window anyway after 5s
        // instead of stranding it invisible.
        let fallback_proxy = proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            let _ = fallback_proxy.send_event(UserEvent::RevealWindow);
        });
    }
    if !widget_mode && (initial_scale - 1.0).abs() > 0.001 {
        let _ = webview.zoom(initial_scale);
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::Ipc { id, cmd, args }) => {
                handle_ipc(
                    IpcCtx {
                        cfg: &cfg,
                        window: &window,
                        webview: &webview,
                        proxy: &proxy,
                        control_flow,
                        pieces: &pieces,
                    },
                    id,
                    &cmd,
                    args,
                );
            }
            Event::UserEvent(UserEvent::IpcReply { id, ok, payload }) => {
                send_ipc_reply(&webview, id, ok, &payload);
            }
            Event::UserEvent(UserEvent::OpenExternal(url)) => {
                let _ = handle_open_path(&url);
            }
            Event::UserEvent(UserEvent::RevealWindow) => {
                window.set_visible(true);
            }
            Event::UserEvent(UserEvent::RoomRequests(payload)) => {
                // The page decides whether the card shows; it asks through
                // `requests:show` and `requests:hide`.
                let js = guarded_script(
                    "room-requests",
                    &format!(
                        "window.__modestyIpcEmit && window.__modestyIpcEmit('requests:update', {payload});"
                    ),
                );
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(UserEvent::PermissionDenied(kind)) => {
                let payload = json!({ "kind": kind });
                let js = guarded_script(
                    "permission-denied",
                    &format!(
                        "window.__modestyIpcEmit && window.__modestyIpcEmit('modesty:permission-denied', {payload});"
                    ),
                );
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(UserEvent::FocusWebView) => {
                window.set_focus();
                let _ = webview.focus();
                let _ = webview.evaluate_script(&guarded_script(
                    "focus-webview",
                    "if (document.body?.dataset?.activeView === 'chat') { const m = document.getElementById('msg'); if (m && document.activeElement !== m) m.focus(); }",
                ));
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(true),
                ..
            } => {
                let _ = webview.focus();
                let _ = webview.evaluate_script(&guarded_script(
                    "window-focused",
                    "const ae = document.activeElement; const isSightCtrl = ae && (ae.id === 'desktop-sight-btn' || ae.id === 'desktop-mic-btn' || ae.classList?.contains('vs-chip')); if ((!ae || ae === document.body || isSightCtrl) && document.body?.dataset?.activeView === 'chat') { document.getElementById('msg')?.focus(); }",
                ));
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                if let Ok(mut guard) = cfg.backend_child.lock() {
                    if let Some(mut child) = guard.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn the_server_never_works_at_the_top_of_the_disk_or_among_the_programs() {
        let home = std::env::temp_dir().join("home");
        let programs = home.join("programs");
        let project = home.join("project");
        let top = home.ancestors().last().unwrap().to_path_buf();
        let dir = |start: Option<&PathBuf>| {
            backend_dir(start.cloned(), Some(&programs), Some(home.clone()))
        };
        assert_eq!(dir(Some(&top)), home);
        assert_eq!(dir(Some(&programs)), home);
        assert_eq!(dir(None), home);
        assert_eq!(dir(Some(&project)), project);
        assert_eq!(dir(Some(&home)), home);
    }

    #[test]
    fn main_window_never_gets_larger_than_the_screen() {
        let border = (16.0, 9.0);
        // Room enough: the size asked for.
        assert_eq!(fitted_size(MAIN_SIZE, (1920.0, 1032.0), border), MAIN_SIZE);
        // 1920 x 1080 enlarged to 125 %: only the height has to give.
        assert_eq!(
            fitted_size(MAIN_SIZE, (1536.0, 816.0), border),
            (1340.0, 807.0)
        );
        // Enlarged to 150 %.
        assert_eq!(
            fitted_size(MAIN_SIZE, (1280.0, 672.0), border),
            (1264.0, 663.0)
        );
        // Smaller than the smallest size: that one gives way too.
        assert_eq!(
            fitted_size(MAIN_MIN_SIZE, (1093.0, 566.0), border),
            (920.0, 557.0)
        );
    }

    #[test]
    fn media_permissions_default_deny_until_explicitly_granted() {
        let empty = serde_json::Map::new();
        assert!(!permission_allowed_in_prefs(&empty, "microphone"));
        assert!(!permission_allowed_in_prefs(&empty, "camera"));
        assert!(!permission_allowed_in_prefs(&empty, "displayCapture"));
        assert_eq!(
            load_media_permissions(&empty),
            json!({ "microphone": false, "camera": false, "displayCapture": false })
        );

        let mut prefs = serde_json::Map::new();
        prefs.insert(
            "permissions".into(),
            json!({ "microphone": true, "camera": false }),
        );
        assert!(permission_allowed_in_prefs(&prefs, "microphone"));
        assert!(!permission_allowed_in_prefs(&prefs, "camera"));
        assert!(!permission_allowed_in_prefs(&prefs, "displayCapture"));
    }

    #[test]
    fn utc_stamp_formats_known_times() {
        let at = |secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        assert_eq!(utc_stamp(at(0)), "1970-01-01T00:00:00Z");
        assert_eq!(utc_stamp(at(951_782_399)), "2000-02-28T23:59:59Z");
        assert_eq!(utc_stamp(at(951_782_400)), "2000-02-29T00:00:00Z");
        assert_eq!(utc_stamp(at(1_798_146_846)), "2026-12-24T21:14:06Z");
    }

    #[test]
    fn room_requests_answer_is_read_only_when_it_is_a_200() {
        let ok = b"HTTP/1.0 200 OK\r\ncontent-type: application/json\r\n\r\n{\"requests\":[{\"id\":\"a\"}],\"approvals\":[]}";
        let payload = parse_room_requests_response(ok).expect("payload");
        assert_eq!(room_request_count(&payload), 1);
        assert!(parse_room_requests_response(b"HTTP/1.0 401 Unauthorized\r\n\r\n{}").is_none());
        assert!(parse_room_requests_response(b"HTTP/1.0 200 OK\r\n\r\nnot json").is_none());
        assert!(parse_room_requests_response(b"garbage").is_none());
        assert_eq!(
            room_request_count(&json!({"requests": [], "approvals": []})),
            0
        );
    }

    #[test]
    fn guarded_script_keeps_declarations_out_of_the_page_scope() {
        let js = guarded_script("window-focused", "const ae = 1;");
        // Everything sits inside one function, so nothing is declared at top level.
        assert!(js.starts_with("(() => { try { const ae = 1; } catch (e) {"));
        assert!(js.ends_with("})();"));
        assert!(js.contains("logError?.(\"shell:window-focused\","));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn background_is_skipped_only_when_the_web_view_covers_the_window() {
        assert!(covers_window((0, 0, 1340, 860), (1340, 860)));
        // A client-side shadow leaves a margin that GTK still has to draw.
        assert!(!covers_window((26, 23, 1340, 860), (1392, 912)));
        assert!(!covers_window((0, 0, 1340, 859), (1340, 860)));
        assert!(!covers_window((0, 0, 1339, 860), (1340, 860)));
    }

    #[test]
    fn accepts_webview2_startup_urls_only_on_windows() {
        for path in ["renderer/index.html", "widget/widget.html"] {
            assert!(allow_navigation(&format!("modesty://localhost/{path}")));
            assert_eq!(
                allow_navigation(&format!("http://modesty.localhost/{path}")),
                cfg!(windows)
            );
        }
        assert!(allow_navigation("about:blank"));
    }

    #[test]
    fn a_staged_piece_is_served_with_its_own_rules() {
        let store = PieceStore::default();
        let path = store.put("<h1>hi</h1><script>1</script>").expect("stored");
        assert!(path.starts_with(PIECE_PATH_PREFIX));
        assert_eq!(path.len(), PIECE_PATH_PREFIX.len() + 32);

        let response = serve_piece_response(&store, &path);
        assert_eq!(response.status(), StatusCode::OK);
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        assert_eq!(header(CONTENT_TYPE), "text/html; charset=utf-8");
        assert_eq!(header(CACHE_CONTROL), "no-store");
        let csp = header(CONTENT_SECURITY_POLICY);
        assert!(csp.contains("default-src 'none'"), "{csp}");
        assert!(csp.contains("sandbox allow-scripts"), "{csp}");
        assert!(!csp.contains("allow-same-origin"), "{csp}");
        assert!(!csp.contains("http"), "{csp}");
        assert_eq!(response.into_body(), b"<h1>hi</h1><script>1</script>");

        for miss in [
            "/__piece/",
            "/__piece/nope",
            "/__piece/../renderer/index.html",
        ] {
            let response = serve_piece_response(&store, miss);
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{miss}");
            assert!(response.headers().contains_key(CONTENT_SECURITY_POLICY));
        }
    }

    #[test]
    fn the_piece_store_refuses_bad_input_and_drops_the_oldest() {
        let store = PieceStore::default();
        assert!(store.put("").is_err());
        assert!(store.put(&"x".repeat(PIECE_MAX_BYTES + 1)).is_err());

        let first = store.put("first").expect("stored");
        let mut last = String::new();
        for n in 0..PIECE_STORE_LIMIT {
            last = store.put(&format!("piece {n}")).expect("stored");
        }
        assert!(store.get(&first).is_none());
        assert!(store.get(&last).is_some());
        assert_eq!(store.pieces.lock().unwrap().len(), PIECE_STORE_LIMIT);
    }

    #[test]
    fn bridge_commands_need_this_runs_key() {
        let key = new_bridge_key();
        assert_eq!(key.len(), 64);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(key, new_bridge_key());

        let script = bridge_script(&key);
        assert!(script.contains(&key));
        assert!(!script.contains(BRIDGE_KEY_SLOT));
        assert_eq!(BRIDGE_JS.matches(BRIDGE_KEY_SLOT).count(), 1);

        let signed = serde_json::json!({ "id": 1, "cmd": "window:close", "key": key });
        assert!(ipc_key_matches(&signed, &key));
        for bad in [
            serde_json::json!({ "id": 1, "cmd": "window:close" }),
            serde_json::json!({ "id": 1, "cmd": "window:close", "key": "" }),
            serde_json::json!({ "id": 1, "cmd": "window:close", "key": BRIDGE_KEY_SLOT }),
            serde_json::json!({ "id": 1, "cmd": "window:close", "key": 7 }),
        ] {
            assert!(!ipc_key_matches(&bad, &key), "{bad}");
        }
        assert!(!ipc_key_matches(&serde_json::json!({ "key": "" }), ""));
    }

    #[test]
    fn accepts_the_inline_frames_pieces_are_shown_in() {
        assert!(allow_navigation("about:srcdoc"));
        assert!(allow_navigation("about:srcdoc#totals"));
        for url in [
            "about:config",
            "about:srcdocs",
            "about:srcdoc/x",
            "data:text/html,x",
        ] {
            assert!(!allow_navigation(url), "{url}");
        }
    }

    #[test]
    fn rejects_other_origins() {
        for url in [
            "http://modesty.localhost.example.org/",
            "http://modesty.localhost@example.org/",
            "http://modesty.localhost:8080/",
            "http://localhost/",
            "https://example.org/",
        ] {
            assert!(!allow_navigation(url), "{url}");
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "modesty-desktop-test-{}-{name}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn build_response_sets_status_header_and_body() {
        let response = build_response(StatusCode::IM_A_TEAPOT, "text/plain", b"hello".to_vec());
        assert_eq!(response.status(), StatusCode::IM_A_TEAPOT);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/plain")
        );
        assert_eq!(response.into_body(), b"hello");
    }

    #[test]
    fn serve_protocol_asset_serves_valid_file_and_default_index() {
        let dir = temp_dir("serve-valid");
        let renderer = dir.join("renderer");
        fs::create_dir_all(&renderer).expect("create renderer dir");
        fs::write(renderer.join("index.html"), b"<html>ok</html>").expect("write index");
        fs::write(renderer.join("app.js"), b"window.app = true;").expect("write app");

        let index = serve_protocol_asset(&dir, "/");
        assert_eq!(index.status(), StatusCode::OK);
        assert_eq!(index.into_body(), b"<html>ok</html>");

        let empty_uri = serve_protocol_asset(&dir, "");
        assert_eq!(empty_uri.status(), StatusCode::OK);
        assert_eq!(empty_uri.into_body(), b"<html>ok</html>");

        let app = serve_protocol_asset(&dir, "/renderer/app.js");
        assert_eq!(app.status(), StatusCode::OK);
        assert_eq!(
            app.headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/javascript; charset=utf-8")
        );
        assert_eq!(app.into_body(), b"window.app = true;");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serve_protocol_asset_rejects_traversal_and_missing_files() {
        let dir = temp_dir("serve-deny");
        let renderer = dir.join("renderer");
        fs::create_dir_all(&renderer).expect("create renderer dir");
        fs::write(renderer.join("index.html"), b"<html>ok</html>").expect("write index");
        fs::write(dir.join("secret.txt"), b"nope").expect("write secret");

        let parent = serve_protocol_asset(&dir, "/../secret.txt");
        assert_eq!(parent.status(), StatusCode::FORBIDDEN);
        assert_eq!(parent.into_body(), b"Forbidden");

        let nested = serve_protocol_asset(&dir, "/renderer/../../../etc/passwd");
        assert_eq!(nested.status(), StatusCode::FORBIDDEN);

        let missing = serve_protocol_asset(&dir, "/renderer/missing.js");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(missing.into_body(), b"Not found");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn serve_protocol_asset_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let dir = temp_dir("serve-symlink");
        let renderer = dir.join("renderer");
        fs::create_dir_all(&renderer).expect("create renderer dir");
        fs::write(renderer.join("index.html"), b"<html>ok</html>").expect("write index");

        let outside = temp_dir("serve-outside");
        fs::write(outside.join("secret.txt"), b"outside secret").expect("write outside secret");
        symlink(outside.join("secret.txt"), renderer.join("leak.txt")).expect("create symlink");

        let leaked = serve_protocol_asset(&dir, "/renderer/leak.txt");
        assert_eq!(leaked.status(), StatusCode::NOT_FOUND);
        assert_eq!(leaked.into_body(), b"Not found");

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn is_sensitive_home_path_blocks_credential_dirs() {
        let home = PathBuf::from("/home/tester");
        for blocked in [
            ".ssh",
            ".ssh/id_ed25519",
            ".gnupg/private-keys-v1.d",
            ".aws/credentials",
            ".kube/config",
            ".netrc",
            ".modesty/master.key",
            ".modesty/vault.enc",
        ] {
            let resolved = home.join(blocked);
            assert!(
                is_sensitive_home_path(&resolved, &home),
                "{blocked} should be blocked"
            );
        }

        for allowed in [
            "worktrees/sdlc-w4/src/main.rs",
            ".modesty/config.toml",
            ".modesty/sessions.db",
            "Documents/notes.md",
        ] {
            let resolved = home.join(allowed);
            assert!(
                !is_sensitive_home_path(&resolved, &home),
                "{allowed} should be allowed"
            );
        }

        assert!(!is_sensitive_home_path(&home, &home));
        assert!(!is_sensitive_home_path(
            &PathBuf::from("/other/.ssh/id_rsa"),
            &home
        ));
    }

    #[test]
    fn parse_bind_addr_handles_localhost_ports_and_fallback() {
        assert_eq!(
            parse_bind_addr("http://localhost:8790", "127.0.0.1:9999"),
            "127.0.0.1:8790"
        );
        assert_eq!(
            parse_bind_addr("http://192.168.1.5:9000/v1", "127.0.0.1:9999"),
            "192.168.1.5:9000"
        );
        assert_eq!(
            parse_bind_addr("https://example.com/v1", "127.0.0.1:9999"),
            "example.com:443"
        );
        assert_eq!(
            parse_bind_addr("http://example.org/v1", "127.0.0.1:9999"),
            "example.org:80"
        );
        assert_eq!(
            parse_bind_addr("not a url", "127.0.0.1:8790"),
            "127.0.0.1:8790"
        );
    }

    #[test]
    fn is_loopback_url_accepts_only_local_hosts() {
        assert!(is_loopback_url("http://127.0.0.1:8790"));
        assert!(is_loopback_url("http://localhost:8787/v1"));
        assert!(is_loopback_url("http://[::1]:9000"));

        assert!(!is_loopback_url("http://10.0.0.5:8790"));
        assert!(!is_loopback_url("https://example.com"));
        assert!(!is_loopback_url("not a url"));
    }

    #[test]
    fn only_a_new_install_starts_with_the_new_look() {
        let root = temp_dir("start-theme");

        // Nothing there yet: the new look, and it stays once the folder has filled up.
        let new = root.join("new");
        assert_eq!(settle_start_theme(&new, None), NEW_INSTALL_THEME);
        fs::write(new.join("sessions.db"), "x").unwrap();
        assert_eq!(settle_start_theme(&new, None), NEW_INSTALL_THEME);

        // install.sh has put the app's own pages there, and nothing else.
        let script = root.join("script");
        fs::create_dir_all(script.join("desktop/renderer")).unwrap();
        assert_eq!(settle_start_theme(&script, None), NEW_INSTALL_THEME);

        // A folder in use keeps the earlier look, and its settings are not touched,
        // also when they can not be read.
        for (name, prefs) in [
            ("plain", None),
            ("prefs", Some("{\"gatewayUrl\": \"http://x\"}")),
            ("broken", Some("\u{feff}{\"gatewayUrl\": ")),
        ] {
            let used = root.join(name);
            fs::create_dir_all(&used).unwrap();
            fs::write(used.join("sessions.db"), "x").unwrap();
            if let Some(text) = prefs {
                fs::write(used.join("desktop-prefs.json"), text).unwrap();
            }
            assert_eq!(settle_start_theme(&used, None), EARLIER_THEME, "{name}");
            let after = fs::read_to_string(used.join("desktop-prefs.json")).ok();
            assert_eq!(after.as_deref(), prefs, "{name}");
        }

        // Someone who comes from the older data folder is not new.
        let moved = root.join("moved");
        assert_eq!(settle_start_theme(&moved, Some(&new)), EARLIER_THEME);
        assert!(!moved.exists());
        assert_eq!(
            settle_start_theme(&moved, Some(&root.join("no-older-folder"))),
            NEW_INSTALL_THEME
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_ui_scale_clamps_and_recovers() {
        assert_eq!(normalize_ui_scale(1.0), 1.0);
        assert_eq!(normalize_ui_scale(1.25), 1.25);
        assert_eq!(normalize_ui_scale(0.5), 0.8);
        assert_eq!(normalize_ui_scale(2.0), 1.6);
        assert_eq!(normalize_ui_scale(0.0), 1.0);
        assert_eq!(normalize_ui_scale(-1.0), 1.0);
        assert_eq!(normalize_ui_scale(f64::NAN), 1.0);
        assert_eq!(normalize_ui_scale(f64::INFINITY), 1.0);
    }

    #[test]
    fn the_companion_looks_at_nothing_and_listens_to_nothing() {
        for eye in [
            "--no-mind",
            "--no-screen",
            "--no-camera",
            "--no-mic",
            "--no-speakers",
        ] {
            assert!(COMPANION_ARGS.contains(&eye), "{eye} is missing");
        }
        assert!(is_companion_file(Path::new(
            "/home/a/.local/bin/modesty-hologram"
        )));
        assert!(is_companion_file(Path::new(
            "/usr/bin/modesty-hologram (deleted)"
        )));
        assert!(!is_companion_file(Path::new(
            "/usr/bin/modesty-hologram-helper"
        )));
        assert!(!is_companion_file(Path::new("/usr/bin/modesty")));
    }

    #[test]
    fn mime_for_path_maps_renderer_asset_types() {
        assert_eq!(
            mime_for_path(Path::new("index.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            mime_for_path(Path::new("APP.JS")),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            mime_for_path(Path::new("styles.css")),
            "text/css; charset=utf-8"
        );
        assert_eq!(mime_for_path(Path::new("icon.svg")), "image/svg+xml");
        assert_eq!(mime_for_path(Path::new("logo.PNG")), "image/png");
        assert_eq!(mime_for_path(Path::new("photo.jpeg")), "image/jpeg");
        assert_eq!(mime_for_path(Path::new("hero.webp")), "image/webp");
        assert_eq!(mime_for_path(Path::new("font.woff2")), "font/woff2");
        assert_eq!(
            mime_for_path(Path::new("manifest.json")),
            "application/json; charset=utf-8"
        );
        assert_eq!(mime_for_path(Path::new("intro.mp3")), "audio/mpeg");
        assert_eq!(mime_for_path(Path::new("intro.ogg")), "audio/ogg");
        assert_eq!(mime_for_path(Path::new("intro.wav")), "audio/wav");
        assert_eq!(
            mime_for_path(Path::new("archive.bin")),
            "application/octet-stream"
        );
        assert_eq!(
            mime_for_path(Path::new("no-extension")),
            "application/octet-stream"
        );
    }

    #[test]
    fn expand_tilde_expands_home_prefix() {
        let home = home_dir();
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/custom"), home.join("custom"));
        assert_eq!(expand_tilde(r"~\custom"), home.join("custom"));
        assert_eq!(expand_tilde("/abs/path"), PathBuf::from("/abs/path"));
    }

    #[test]
    fn resolve_desktop_dir_from_exe_handles_macos_app_and_linux_fhs() {
        let tmp =
            std::env::temp_dir().join(format!("modesty-desktop-paths-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);

        // macOS .app layout: Modesty.app/Contents/MacOS/modesty-desktop -> Contents/Resources/desktop
        let mac_exe = tmp.join("Modesty.app/Contents/MacOS/modesty-desktop");
        let mac_res = tmp.join("Modesty.app/Contents/Resources/desktop/renderer");
        fs::create_dir_all(mac_exe.parent().unwrap()).unwrap();
        fs::create_dir_all(&mac_res).unwrap();
        fs::write(mac_res.join("index.html"), "<!doctype html>").unwrap();
        assert_eq!(
            resolve_desktop_dir_from_exe(&mac_exe),
            Some(tmp.join("Modesty.app/Contents/Resources/desktop"))
        );

        // Linux FHS layout: <prefix>/bin/modesty-desktop -> <prefix>/share/modesty/desktop
        let lin_exe = tmp.join("usr/bin/modesty-desktop");
        let lin_share = tmp.join("usr/share/modesty/desktop/renderer");
        fs::create_dir_all(lin_exe.parent().unwrap()).unwrap();
        fs::create_dir_all(&lin_share).unwrap();
        fs::write(lin_share.join("index.html"), "<!doctype html>").unwrap();
        assert_eq!(
            resolve_desktop_dir_from_exe(&lin_exe),
            Some(tmp.join("usr/share/modesty/desktop"))
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn serve_protocol_asset_cached_sets_cache_headers_and_refreshes_on_change() {
        let dir = temp_dir("serve-cache");
        let renderer = dir.join("renderer");
        fs::create_dir_all(&renderer).expect("create renderer dir");
        let app_path = renderer.join("app.js");
        fs::write(&app_path, b"v1").expect("write v1");

        let root = dir.canonicalize().expect("canonicalize root");
        let cache = ProtocolAssetCache::new();

        let r1 = serve_protocol_asset_cached(&root, "/renderer/app.js", Some(&cache));
        assert_eq!(r1.status(), StatusCode::OK);
        assert_eq!(
            r1.headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, max-age=3600")
        );
        assert_eq!(
            r1.headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()),
            Some("2")
        );
        assert_eq!(r1.into_body(), b"v1");

        // Second read serves cached bytes.
        let r2 = serve_protocol_asset_cached(&root, "/renderer/app.js", Some(&cache));
        assert_eq!(r2.into_body(), b"v1");

        // Changing content and advancing mtime invalidates cache cleanly.
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&app_path, b"version-2").expect("write v2");
        let r3 = serve_protocol_asset_cached(&root, "/renderer/app.js", Some(&cache));
        assert_eq!(r3.into_body(), b"version-2");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_assets_serve_standalone_ui_and_reject_traversal() {
        const {
            assert!(
                embedded_assets::EMBEDDED_ASSET_COUNT >= 5,
                "expected compiled-in renderer, widget, and icon assets"
            );
        }

        let index = serve_protocol_asset_or_embedded(None, "/", None);
        assert_eq!(index.status(), StatusCode::OK);
        assert_eq!(
            index
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        assert!(!index.into_body().is_empty());

        let widget = serve_protocol_asset_or_embedded(None, "/widget/widget.html", None);
        assert_eq!(widget.status(), StatusCode::OK);
        assert!(!widget.into_body().is_empty());

        let icon_resp = serve_protocol_asset_or_embedded(None, "/icon.png", None);
        assert_eq!(icon_resp.status(), StatusCode::OK);
        assert_eq!(
            icon_resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert!(
            load_window_icon(None).is_some(),
            "embedded icon.png should decode"
        );

        let traversal = serve_protocol_asset_or_embedded(None, "/../Cargo.toml", None);
        assert_eq!(traversal.status(), StatusCode::FORBIDDEN);

        let missing = serve_protocol_asset_or_embedded(None, "/renderer/does-not-exist.js", None);
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn disk_desktop_dir_takes_precedence_over_embedded_assets() {
        let dir = temp_dir("disk-override");
        let renderer = dir.join("renderer");
        fs::create_dir_all(&renderer).expect("create renderer dir");
        fs::write(renderer.join("index.html"), b"<html>disk-override</html>").expect("write");
        let root = dir.canonicalize().expect("canonicalize");

        let resp = serve_protocol_asset_or_embedded(Some(&root), "/", None);
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.into_body(), b"<html>disk-override</html>");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_copy_lands_in_its_folder_and_never_on_another_file() {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let dir = temp_dir("save-copy");
        let named = |v: &Value| v["name"].as_str().unwrap().to_string();
        let first = save_file_in(&dir, "Kitchen plan.html", &b64(b"one"));
        assert_eq!(first["ok"], true);
        assert_eq!(named(&first), "Kitchen plan.html");
        let second = save_file_in(&dir, "Kitchen plan.html", &b64(b"two"));
        assert_eq!(named(&second), "Kitchen plan (2).html");
        assert_eq!(fs::read(dir.join("Kitchen plan.html")).unwrap(), b"one");
        assert_eq!(fs::read(dir.join("Kitchen plan (2).html")).unwrap(), b"two");

        // A name from somebody else can not lead out of the folder.
        for name in [
            "../../up.txt",
            "/etc/up.txt",
            "..\\..\\up.txt",
            "C:\\x\\up.txt",
        ] {
            let v = save_file_in(&dir, name, &b64(name.as_bytes()));
            let path = PathBuf::from(v["path"].as_str().unwrap());
            assert_eq!(path.parent(), Some(dir.as_path()), "{name}");
            assert!(named(&v).starts_with("up"), "{name}");
        }
        let broken = save_file_in(&dir, "a.txt", "not base64!");
        assert_eq!(broken["ok"], false);
        assert!(!dir.join("a.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_copy_does_not_follow_a_link_and_can_not_run() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("save-link");
        let outside = temp_dir("save-link-outside").join("mine.txt");
        fs::write(&outside, "mine").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("list.sh")).unwrap();
        let path = save_copy(&dir, "list.sh", b"theirs").unwrap();
        assert_eq!(path.file_name().unwrap(), "list (2).sh");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "mine");
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(outside.parent().unwrap());
    }

    #[test]
    fn a_file_name_from_somebody_else_is_made_plain() {
        let whole = |name: &str| {
            let (stem, ext) = safe_file_name(name);
            format!("{stem}{ext}")
        };
        assert_eq!(whole("Küche 2.pdf"), "Küche 2.pdf");
        assert_eq!(whole(".bashrc"), "bashrc");
        assert_eq!(whole(""), "file");
        assert_eq!(whole(".."), "file");
        assert_eq!(whole("a/"), "file");
        assert_eq!(whole("what? a:b.txt"), "what- a-b.txt");
        assert_eq!(whole("nul.txt"), "file-nul.txt");
        assert_eq!(whole("COM1"), "file-COM1");
        assert_eq!(whole("comet.txt"), "comet.txt");
        // Shown as "photoexe.jpg" while it ends in .exe.
        assert_eq!(whole("photo\u{202E}gpj.exe"), "photogpj.exe");
        assert_eq!(whole("line\nbreak.txt"), "linebreak.txt");
        let long = whole(&format!("{}.txt", "ü".repeat(400)));
        assert!(long.len() <= 180 && long.ends_with("ü.txt"));
    }

    #[test]
    fn wallpaper_pictures_are_checked_named_and_never_overwritten() {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let png =
            |tail: &[u8]| [&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], tail].concat();
        assert_eq!(picture_ext(&png(b"x")), Some("png"));
        assert_eq!(picture_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(picture_ext(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(picture_ext(b"<svg onload=alert(1)>"), None);
        assert_eq!(
            safe_file_stem("  Dusk ridge / v2: ../../etc  "),
            "Dusk-ridge-v2-etc"
        );
        assert_eq!(safe_file_stem("../.."), "piece");

        let dir = temp_dir("wallpaper");
        let applied = std::cell::RefCell::new(Vec::<PathBuf>::new());
        let apply = |p: &Path| -> Result<(), String> {
            applied.borrow_mut().push(p.to_path_buf());
            Ok(())
        };
        // Not a picture: nothing is written and nothing is applied.
        let no = set_wallpaper_with(&dir, "Notes", &b64(b"#!/bin/sh\nrm -rf ~"), &apply);
        assert_eq!(no["ok"], false);
        assert!(applied.borrow().is_empty());
        assert!(fs::read_dir(&dir).map(|d| d.count() == 0).unwrap_or(true));

        let first = set_wallpaper_with(&dir, "Dusk ridge", &b64(&png(b"one")), &apply);
        assert_eq!(first["ok"], true);
        assert_eq!(
            first["path"],
            dir.join("Dusk-ridge.png").to_string_lossy().as_ref()
        );
        // The same picture again reuses the file; a different one gets its own name.
        let again = set_wallpaper_with(&dir, "Dusk ridge", &b64(&png(b"one")), &apply);
        assert_eq!(again["path"], first["path"]);
        let second = set_wallpaper_with(&dir, "Dusk ridge", &b64(&png(b"two")), &apply);
        assert_eq!(
            second["path"],
            dir.join("Dusk-ridge-2.png").to_string_lossy().as_ref()
        );
        assert_eq!(fs::read(dir.join("Dusk-ridge.png")).unwrap(), png(b"one"));
        assert_eq!(applied.borrow().len(), 3);

        // A desktop that refuses still leaves the saved picture and says so.
        let refuse = |_: &Path| -> Result<(), String> { Err("no setter".into()) };
        let kept = set_wallpaper_with(&dir, "Poster", &b64(&png(b"p")), &refuse);
        assert_eq!(
            (kept["ok"].clone(), kept["saved"].clone()),
            (json!(false), json!(true))
        );
        assert!(dir.join("Poster.png").is_file());
        assert_eq!(
            set_wallpaper_with(&dir, "x", "not base64!!", &apply)["ok"],
            false
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
