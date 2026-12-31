//! MOD-871: Public Hugging Face model pack fetcher that carries on after an interrupted
//! download, SHA-256 verifier, fail-closed installer, active-profile writer, and first-run
//! state persistence.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::github_update::parse_sha256_from_checksum_text;
use crate::hardware::HardwareProfileProbe;
use crate::llama_engine::{engines_dir, ensure_llama_server};
use crate::recommendations::{
    EngineKind, HardwareTier, LlamaSettings, RecommendationDataset, RecommendationPack,
};

pub const DEFAULT_HF_BASE_URL: &str = "https://huggingface.co";
pub const ENV_HF_BASE_URL: &str = "MODESTY_HF_BASE_URL";
pub const ENV_ALLOW_LOCAL_HF: &str = "MODESTY_ALLOW_LOCAL_HF";
pub const ENV_BARBATOS_CONFIG_DIR: &str = "MODESTY_BARBATOS_CONFIG_DIR";
pub const FIRST_RUN_STATE_FILE: &str = "first_run_state.json";
pub const ACTIVE_PROFILE_FILE: &str = "active-profile.json";
pub const MIN_DISK_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackInstallError {
    InvalidHfUrl(String),
    InvalidPack(String),
    InsufficientDiskSpace {
        required_bytes: u64,
        available_bytes: u64,
    },
    DownloadFailed(String),
    MissingDigest(String),
    HashMismatch {
        expected: String,
        actual: String,
    },
    Io(String),
}

impl std::fmt::Display for PackInstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackInstallError::InvalidHfUrl(msg) => write!(f, "invalid Hugging Face URL: {msg}"),
            PackInstallError::InvalidPack(msg) => write!(f, "invalid pack specification: {msg}"),
            PackInstallError::InsufficientDiskSpace {
                required_bytes,
                available_bytes,
            } => write!(
                f,
                "insufficient free disk space: need {required_bytes} bytes, only {available_bytes} bytes available"
            ),
            PackInstallError::DownloadFailed(msg) => write!(f, "pack download failed: {msg}"),
            PackInstallError::MissingDigest(msg) => {
                write!(f, "fail-closed verification error (missing SHA-256): {msg}")
            }
            PackInstallError::HashMismatch { expected, actual } => write!(
                f,
                "SHA-256 verification failed: expected {expected}, computed {actual}"
            ),
            PackInstallError::Io(msg) => write!(f, "pack installation I/O error: {msg}"),
        }
    }
}

impl std::error::Error for PackInstallError {}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallStage {
    CheckingDisk,
    ResolvingDigest,
    Downloading,
    Verifying,
    Installing,
    Ready,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstallProgress {
    pub stage: InstallStage,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledPack {
    pub pack_id: String,
    pub filename: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub already_installed: bool,
    pub active_profile_path: Option<PathBuf>,
    /// The part that reads pictures, for models that have one.
    #[serde(default)]
    pub vision_path: Option<PathBuf>,
    /// The downloaded model server. Barbatos is looked up when it starts.
    #[serde(default)]
    pub engine_program: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledPackSummary {
    pub pack_id: Option<String>,
    pub display_name: Option<String>,
    pub filename: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub served_model_id: Option<String>,
}

/// A model server that Modesty set up and therefore starts again by itself. It holds all it
/// needs, so a model that leaves the list keeps working on computers that have it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedEngine {
    pub model_path: PathBuf,
    #[serde(default)]
    pub vision_path: Option<PathBuf>,
    pub served_model_id: String,
    pub settings: LlamaSettings,
    pub base_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct FirstRunState {
    pub completed: bool,
    #[serde(default)]
    pub installed_pack_id: Option<String>,
    #[serde(default)]
    pub installed_pack_path: Option<String>,
    #[serde(default)]
    pub active_model: Option<String>,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_engine: Option<ManagedEngine>,
}

fn allow_local_hf() -> bool {
    std::env::var(ENV_ALLOW_LOCAL_HF)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn validate_hf_url_policy(
    parsed: &Url,
    allow_local: bool,
) -> std::result::Result<(), PackInstallError> {
    let host = parsed
        .host_str()
        .ok_or_else(|| {
            PackInstallError::InvalidHfUrl(format!("missing host in '{}'", parsed.as_str()))
        })?
        .to_ascii_lowercase();

    let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]");
    let is_public_hf = host == "huggingface.co"
        || host == "hf.co"
        || host.ends_with(".huggingface.co")
        || host.ends_with(".hf.co");

    if allow_local {
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(PackInstallError::InvalidHfUrl(format!(
                "unsupported scheme '{}' for local HF test server",
                parsed.scheme()
            )));
        }
        if !is_loopback && !is_public_hf {
            return Err(PackInstallError::InvalidHfUrl(format!(
                "local HF override only allows loopback or huggingface.co hosts, got '{host}'"
            )));
        }
    } else {
        if parsed.scheme() != "https" {
            return Err(PackInstallError::InvalidHfUrl(format!(
                "Hugging Face downloads require https://, got '{}'",
                parsed.scheme()
            )));
        }
        if !is_public_hf {
            return Err(PackInstallError::InvalidHfUrl(format!(
                "refusing non-Hugging-Face host '{host}' (set {ENV_ALLOW_LOCAL_HF}=1 for local mock tests)"
            )));
        }
    }
    Ok(())
}

/// Resolve and validate the Hugging Face base URL.
/// Rejects non-Hugging-Face hosts unless `MODESTY_ALLOW_LOCAL_HF=1` is set for loopback tests.
pub fn resolve_hf_base_url() -> std::result::Result<Url, PackInstallError> {
    let raw = std::env::var(ENV_HF_BASE_URL)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_HF_BASE_URL.to_string());
    let parsed = Url::parse(&raw)
        .map_err(|e| PackInstallError::InvalidHfUrl(format!("unparseable URL '{raw}': {e}")))?;
    validate_hf_url_policy(&parsed, allow_local_hf())?;
    Ok(parsed)
}

fn validate_hf_repo_and_subpath(
    hf_repo: &str,
    hf_subpath: &str,
) -> std::result::Result<(String, String), PackInstallError> {
    let repo = hf_repo.trim().trim_matches('/');
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
    {
        return Err(PackInstallError::InvalidPack(format!(
            "invalid hf_repo '{hf_repo}'"
        )));
    }
    let sub = hf_subpath.trim().trim_start_matches('/');
    if sub.is_empty()
        || sub.contains('\\')
        || sub.split('/').any(|seg| {
            seg.is_empty()
                || seg == "."
                || seg == ".."
                || seg.contains("..")
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
    {
        return Err(PackInstallError::InvalidPack(format!(
            "invalid hf_subpath '{hf_subpath}'"
        )));
    }
    Ok((repo.to_string(), sub.to_string()))
}

fn validate_pack_filename(filename: &str) -> std::result::Result<String, PackInstallError> {
    let trimmed = filename.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(PackInstallError::InvalidPack(format!(
            "unsafe pack filename '{filename}'"
        )));
    }
    Ok(trimmed.to_string())
}

pub fn build_hf_pack_url(
    base: &Url,
    hf_repo: &str,
    hf_subpath: &str,
) -> std::result::Result<Url, PackInstallError> {
    build_hf_file_url(base, hf_repo, None, hf_subpath)
}

/// The address of a file at one commit of a repo, or at its newest one.
fn build_hf_file_url(
    base: &Url,
    hf_repo: &str,
    revision: Option<&str>,
    hf_subpath: &str,
) -> std::result::Result<Url, PackInstallError> {
    let (repo, sub) = validate_hf_repo_and_subpath(hf_repo, hf_subpath)?;
    let revision = revision.unwrap_or("main");
    if revision != "main" && !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PackInstallError::InvalidPack(format!(
            "invalid hf_revision '{revision}'"
        )));
    }
    let base_str = base.as_str().trim_end_matches('/');
    let full = format!("{base_str}/{repo}/resolve/{revision}/{sub}");
    Url::parse(&full)
        .map_err(|e| PackInstallError::InvalidHfUrl(format!("failed to build pack URL: {e}")))
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    let t = raw.trim();
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_file_hex(path: &Path) -> std::result::Result<String, PackInstallError> {
    let mut f = File::open(path).map_err(|e| PackInstallError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| PackInstallError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn set_readonly_pack_permissions(path: &Path) -> std::result::Result<(), PackInstallError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o444)).map_err(|e| {
            PackInstallError::Io(format!("chmod 0444 {} failed: {e}", path.display()))
        })?;
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)
            .map_err(|e| PackInstallError::Io(e.to_string()))?
            .permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms).map_err(|e| PackInstallError::Io(e.to_string()))?;
    }
    Ok(())
}

fn make_writable_if_exists(path: &Path) {
    if !path.exists() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn probe_free_disk_bytes(target_dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let existing = if target_dir.exists() {
            target_dir.to_path_buf()
        } else {
            target_dir
                .ancestors()
                .find(|p| p.exists())
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf()
        };
        let out = std::process::Command::new("df")
            .arg("-P")
            .arg("-k")
            .arg(&existing)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout.lines().nth(1)?;
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            return None;
        }
        let avail_kb = cols[cols.len() - 3].parse::<u64>().ok()?;
        Some(avail_kb.saturating_mul(1024))
    }
    #[cfg(windows)]
    {
        let drive = target_dir
            .to_string_lossy()
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
            .unwrap_or('C');
        let script = format!("[System.IO.DriveInfo]::new('{drive}:').AvailableFreeSpace");
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = target_dir;
        None
    }
}

fn ensure_sufficient_disk_space(
    free_bytes: Option<u64>,
    required_bytes: u64,
    target_dir: &Path,
) -> std::result::Result<u64, PackInstallError> {
    let available_bytes = free_bytes.ok_or_else(|| {
        PackInstallError::Io(format!(
            "unable to determine free disk space for {} before download (failing closed)",
            target_dir.display()
        ))
    })?;
    if available_bytes < required_bytes {
        return Err(PackInstallError::InsufficientDiskSpace {
            required_bytes,
            available_bytes,
        });
    }
    Ok(available_bytes)
}

async fn resolve_expected_sha256(
    http: &reqwest::Client,
    hf_base: &Url,
    hf_repo: &str,
    pack: &RecommendationPack,
) -> std::result::Result<String, PackInstallError> {
    let trimmed = pack.sha256.trim();
    if is_valid_sha256_hex(trimmed) {
        return Ok(trimmed.to_ascii_lowercase());
    }
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("pending") {
        return Err(PackInstallError::MissingDigest(format!(
            "pack '{}' has malformed sha256 '{}'",
            pack.pack_id, pack.sha256
        )));
    }

    // Companion `<hf_subpath>.sha256` lookup (unauthenticated public GET).
    let sha_subpath = format!("{}.sha256", pack.hf_subpath.trim_start_matches('/'));
    let sha_url = build_hf_pack_url(hf_base, hf_repo, &sha_subpath)?;
    let resp = http.get(sha_url.clone()).send().await.map_err(|e| {
        PackInstallError::MissingDigest(format!(
            "could not fetch companion checksum {sha_url}: {e}"
        ))
    })?;
    if !resp.status().is_success() {
        return Err(PackInstallError::MissingDigest(format!(
            "pack '{}' sha256 is pending and companion checksum {} returned HTTP {}",
            pack.pack_id,
            sha_url,
            resp.status()
        )));
    }
    let body = resp.text().await.map_err(|e| {
        PackInstallError::MissingDigest(format!("failed reading companion checksum {sha_url}: {e}"))
    })?;
    parse_sha256_from_checksum_text(&body, &pack.filename).ok_or_else(|| {
        PackInstallError::MissingDigest(format!(
            "companion checksum {} contained no valid 64-hex SHA-256 digest",
            sha_url
        ))
    })
}

/// A file to download, and what must be true of it.
pub(crate) struct FetchRequest<'a> {
    pub url: Url,
    pub dest: &'a Path,
    pub sha256: &'a str,
    pub size_bytes: u64,
    /// What the person reads while it is downloaded.
    pub label: &'a str,
    pub disk_headroom_bytes: u64,
    /// Checked for the address itself and for every redirect.
    pub url_allowed: fn(&Url) -> bool,
}

#[derive(Debug)]
pub(crate) struct Fetched {
    pub size_bytes: u64,
    pub was_there: bool,
}

/// What is known about the part file: how much there is, and the checksum up to there.
#[derive(Default)]
struct PartState {
    received: u64,
    hasher: Sha256,
}

enum FetchStop {
    /// Worth another try from where it stopped.
    Interrupted(String),
    Fatal(PackInstallError),
}

/// Tries in a row that bring nothing new before the download gives up.
const FETCH_ATTEMPTS: u32 = 6;
const FETCH_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 2_000 });

async fn hash_in_background(path: &Path) -> std::result::Result<String, PackInstallError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || sha256_file_hex(&path))
        .await
        .map_err(|e| PackInstallError::Io(e.to_string()))?
}

/// Reads what an earlier try left behind, so the download can go on from there.
async fn read_part(path: &Path) -> PartState {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut state = PartState::default();
        let mut file = File::open(&path)?;
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                return Ok::<_, std::io::Error>(state);
            }
            state.hasher.update(&buf[..n]);
            state.received += n as u64;
        }
    })
    .await
    .ok()
    .and_then(std::result::Result::ok)
    .unwrap_or_default()
}

/// Where a partial answer starts, from `Content-Range: bytes 100-199/200`.
fn content_range_start(resp: &reqwest::Response) -> Option<u64> {
    let raw = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)?
        .to_str()
        .ok()?;
    let range = raw.trim().strip_prefix("bytes ")?;
    range.split('-').next()?.trim().parse().ok()
}

/// One request that adds to the part file.
async fn fetch_once(
    http: &reqwest::Client,
    req: &FetchRequest<'_>,
    part_path: &Path,
    part: &mut PartState,
    disk_budget_bytes: u64,
    on_bytes: &mut (dyn FnMut(u64, u64) + Send),
) -> std::result::Result<(), FetchStop> {
    let url = &req.url;
    let mut request = http.get(url.clone());
    if part.received > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={}-", part.received));
    }
    let resp = request
        .send()
        .await
        .map_err(|e| FetchStop::Interrupted(format!("{url}: {e}")))?;
    let status = resp.status();
    if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && part.received > 0 {
        *part = PartState::default();
        return Err(FetchStop::Interrupted(format!(
            "{url} could not continue the download"
        )));
    }
    if !status.is_success() {
        let message = format!("{url} returned HTTP {status}");
        let passing = status.is_server_error()
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status == reqwest::StatusCode::REQUEST_TIMEOUT;
        return Err(if passing {
            FetchStop::Interrupted(message)
        } else {
            FetchStop::Fatal(PackInstallError::DownloadFailed(message))
        });
    }
    let goes_on = status == reqwest::StatusCode::PARTIAL_CONTENT
        && content_range_start(&resp) == Some(part.received);
    if status == reqwest::StatusCode::PARTIAL_CONTENT && !goes_on {
        return Err(FetchStop::Fatal(PackInstallError::DownloadFailed(format!(
            "{url} sent another part of the file than the one asked for"
        ))));
    }
    if !goes_on {
        // The server sends the whole file again.
        *part = PartState::default();
    }

    let announced = resp.content_length().map(|n| n + part.received);
    let max_allowed_bytes =
        max_allowed_download_bytes(req.size_bytes, announced, disk_budget_bytes)
            .map_err(FetchStop::Fatal)?;
    let total_bytes = announced.unwrap_or(req.size_bytes);
    let io = |e: std::io::Error| {
        FetchStop::Fatal(PackInstallError::Io(format!(
            "failed writing {}: {e}",
            part_path.display()
        )))
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(part_path)
        .map_err(io)?;
    // Also drops what an earlier try wrote after the last counted byte.
    file.set_len(part.received).map_err(io)?;
    file.seek(SeekFrom::End(0)).map_err(io)?;

    let mut stream = resp.bytes_stream();
    let mut last_reported = part.received;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| FetchStop::Interrupted(format!("stream interrupted for {url}: {e}")))?;
        let next = part.received.saturating_add(chunk.len() as u64);
        if next > max_allowed_bytes {
            return Err(FetchStop::Fatal(PackInstallError::DownloadFailed(format!(
                "download for {url} exceeded allowed size cap ({next} > {max_allowed_bytes} bytes)"
            ))));
        }
        file.write_all(&chunk).map_err(io)?;
        part.hasher.update(&chunk);
        part.received = next;
        if next - last_reported >= 512 * 1024 || next >= total_bytes {
            last_reported = next;
            on_bytes(next, total_bytes);
        }
    }
    if announced.is_some_and(|total| part.received < total) {
        return Err(FetchStop::Interrupted(format!("{url} ended early")));
    }
    file.sync_all().map_err(io)
}

/// Downloads a file, checks its SHA-256, and only then gives it its name. An interrupted
/// download keeps its part file and goes on from there, now or the next time.
pub(crate) async fn fetch_verified<F>(
    req: FetchRequest<'_>,
    mut on_progress: F,
) -> std::result::Result<Fetched, PackInstallError>
where
    F: FnMut(InstallProgress) + Send,
{
    let label = req.label;
    let url_allowed = req.url_allowed;
    if !url_allowed(&req.url) {
        return Err(PackInstallError::InvalidHfUrl(format!(
            "refusing to download from '{}'",
            req.url
        )));
    }
    let mut report = |stage, received_bytes, total_bytes, message: String| {
        on_progress(InstallProgress {
            stage,
            received_bytes,
            total_bytes,
            message,
        });
    };
    let dir = req.dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|e| PackInstallError::Io(format!("failed to create {}: {e}", dir.display())))?;

    if req.dest.is_file() {
        let size_bytes = fs::metadata(req.dest).map_or(req.size_bytes, |m| m.len());
        report(
            InstallStage::Verifying,
            0,
            size_bytes,
            format!("Checking {label}, which is already here..."),
        );
        if hash_in_background(req.dest)
            .await
            .is_ok_and(|actual| actual.eq_ignore_ascii_case(req.sha256))
        {
            return Ok(Fetched {
                size_bytes,
                was_there: true,
            });
        }
    }

    let mut part_name = req.dest.file_name().unwrap_or_default().to_os_string();
    part_name.push(".part");
    let part_path = req.dest.with_file_name(part_name);
    let mut part = PartState::default();
    if let Ok(meta) = fs::metadata(&part_path) {
        if meta.len() > 0 && meta.len() <= req.size_bytes {
            report(
                InstallStage::Verifying,
                0,
                req.size_bytes,
                format!("Reading what is already downloaded of {label}..."),
            );
            part = read_part(&part_path).await;
        }
    }

    report(
        InstallStage::CheckingDisk,
        part.received,
        req.size_bytes,
        format!("Checking free disk space for {label}..."),
    );
    let still_to_come = req.size_bytes.saturating_sub(part.received);
    let available = ensure_sufficient_disk_space(
        probe_free_disk_bytes(dir),
        still_to_come.saturating_add(req.disk_headroom_bytes),
        dir,
    )?;
    let disk_budget = available
        .saturating_sub(req.disk_headroom_bytes)
        .saturating_add(part.received);

    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error(std::io::Error::other("too many HTTP redirects"));
        }
        if url_allowed(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error(std::io::Error::other(
                "redirect to a host that is not allowed",
            ))
        }
    });
    // No limit on the whole download: a large model takes hours on a slow line. A stalled one
    // still ends, because no data may come for a minute.
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .redirect(redirect_policy)
        .user_agent("modesty-model-installer/1")
        .build()
        .map_err(|e| PackInstallError::DownloadFailed(e.to_string()))?;

    let mut attempt = 0;
    let mut best = part.received;
    // A part file can be complete already, if only the check at the end did not happen.
    while part.received < req.size_bytes || part.received == 0 {
        report(
            InstallStage::Downloading,
            part.received,
            req.size_bytes,
            format!("Downloading {label}..."),
        );
        let stop = fetch_once(
            &http,
            &req,
            &part_path,
            &mut part,
            disk_budget,
            &mut |received, total| {
                report(
                    InstallStage::Downloading,
                    received,
                    total,
                    format!("Downloading {label}..."),
                );
            },
        )
        .await;
        match stop {
            Ok(()) => break,
            Err(FetchStop::Fatal(e)) => {
                let _ = fs::remove_file(&part_path);
                return Err(e);
            }
            Err(FetchStop::Interrupted(message)) => {
                if part.received > best {
                    best = part.received;
                    attempt = 0;
                }
                attempt += 1;
                if attempt >= FETCH_ATTEMPTS {
                    return Err(PackInstallError::DownloadFailed(format!(
                        "{message}. What is downloaded so far is kept, so trying again goes on \
                         from there."
                    )));
                }
                report(
                    InstallStage::Downloading,
                    part.received,
                    req.size_bytes,
                    format!("The connection was lost. Going on with {label}..."),
                );
                tokio::time::sleep(FETCH_PAUSE * attempt).await;
            }
        }
    }

    report(
        InstallStage::Verifying,
        part.received,
        part.received,
        format!("Checking {label}..."),
    );
    let actual = hex_lower(&part.hasher.finalize());
    if !actual.eq_ignore_ascii_case(req.sha256) {
        let _ = fs::remove_file(&part_path);
        return Err(PackInstallError::HashMismatch {
            expected: req.sha256.to_string(),
            actual,
        });
    }
    make_writable_if_exists(req.dest);
    fs::rename(&part_path, req.dest).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        PackInstallError::Io(format!(
            "failed to move {} -> {}: {e}",
            part_path.display(),
            req.dest.display()
        ))
    })?;
    #[cfg(unix)]
    if let Ok(dir_f) = File::open(dir) {
        let _ = dir_f.sync_all();
    }
    Ok(Fetched {
        size_bytes: part.received,
        was_there: false,
    })
}

fn is_allowed_hf_url(url: &Url) -> bool {
    validate_hf_url_policy(url, allow_local_hf()).is_ok()
}

/// Downloads all files of a pack from public Hugging Face, checks them (fail-closed), and puts
/// them in `packs_dir`. `hf_repo` is the repo of the dataset; a pack may name its own.
pub async fn download_and_install_pack<F>(
    hf_repo: &str,
    pack: &RecommendationPack,
    packs_dir: &Path,
    disk_headroom_bytes: u64,
    mut on_progress: F,
) -> std::result::Result<InstalledPack, PackInstallError>
where
    F: FnMut(InstallProgress) + Send,
{
    let filename = validate_pack_filename(&pack.filename)?;
    let hf_base = resolve_hf_base_url()?;
    let repo = pack.hf_repo.as_deref().unwrap_or(hf_repo);
    let revision = pack.hf_revision.as_deref();
    let name = pack.display_name.as_str();
    let total = pack.download_bytes();
    let vision_bytes = total - pack.size_bytes;

    on_progress(InstallProgress {
        stage: InstallStage::ResolvingDigest,
        received_bytes: 0,
        total_bytes: total,
        message: format!("Looking up the checksum of {name}..."),
    });
    let lookup = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 5 && is_allowed_hf_url(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error(std::io::Error::other("redirect is not allowed"))
            }
        }))
        .user_agent("modesty-model-installer/1")
        .build()
        .map_err(|e| PackInstallError::DownloadFailed(e.to_string()))?;
    let sha256 = resolve_expected_sha256(&lookup, &hf_base, repo, pack).await?;

    let path = packs_dir.join(&filename);
    let model = fetch_verified(
        FetchRequest {
            url: build_hf_file_url(&hf_base, repo, revision, &pack.hf_subpath)?,
            dest: &path,
            sha256: &sha256,
            size_bytes: pack.size_bytes,
            label: name,
            disk_headroom_bytes: disk_headroom_bytes.saturating_add(vision_bytes),
            url_allowed: is_allowed_hf_url,
        },
        |mut progress| {
            progress.total_bytes += vision_bytes;
            on_progress(progress);
        },
    )
    .await?;
    set_readonly_pack_permissions(&path)?;

    let mut vision_path = None;
    if let Some(ref file) = pack.vision {
        let dest = packs_dir.join(validate_pack_filename(&file.filename)?);
        fetch_verified(
            FetchRequest {
                url: build_hf_file_url(&hf_base, repo, revision, &file.hf_subpath)?,
                dest: &dest,
                sha256: &file.sha256,
                size_bytes: file.size_bytes,
                label: &format!("the picture part of {name}"),
                disk_headroom_bytes,
                url_allowed: is_allowed_hf_url,
            },
            |mut progress| {
                progress.received_bytes += model.size_bytes;
                progress.total_bytes = total;
                on_progress(progress);
            },
        )
        .await?;
        set_readonly_pack_permissions(&dest)?;
        vision_path = Some(dest);
    }

    on_progress(InstallProgress {
        stage: InstallStage::Ready,
        received_bytes: total,
        total_bytes: total,
        message: if model.was_there {
            format!("{name} is already installed and verified.")
        } else {
            format!("Installed and verified {name}.")
        },
    });
    Ok(InstalledPack {
        pack_id: pack.pack_id.clone(),
        filename,
        path,
        sha256,
        size_bytes: model.size_bytes,
        already_installed: model.was_there,
        active_profile_path: None,
        vision_path,
        engine_program: None,
    })
}

/// Installs a pack and, for llama.cpp packs, the model server that runs it. The server comes
/// first: it is much smaller, and a driver that is too old shows up before the long download.
pub async fn install_pack_and_engine<F>(
    hf_repo: &str,
    pack: &RecommendationPack,
    probe: &HardwareProfileProbe,
    data_dir: &Path,
    packs_dir: &Path,
    mut on_progress: F,
) -> Result<InstalledPack>
where
    F: FnMut(InstallProgress) + Send,
{
    let engine_program = match pack.engine {
        EngineKind::Barbatos => None,
        EngineKind::LlamaCpp => {
            Some(ensure_llama_server(probe, &engines_dir(data_dir), &mut on_progress).await?)
        }
    };
    let mut installed = download_and_install_pack(
        hf_repo,
        pack,
        packs_dir,
        MIN_DISK_HEADROOM_BYTES,
        on_progress,
    )
    .await?;
    installed.engine_program = engine_program;
    Ok(installed)
}

pub fn default_barbatos_config_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var(ENV_BARBATOS_CONFIG_DIR) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return crate::config::ModestyConfig::expand_path(trimmed);
        }
    }
    let local_app_data = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| dirs::data_local_dir().map(|p| p.to_string_lossy().to_string()));
    let xdg_config = std::env::var("XDG_CONFIG_HOME").ok();
    let home = dirs::home_dir();
    crate::config::resolve_platform_data_dir(
        cfg!(windows),
        local_app_data.as_deref(),
        xdg_config.as_deref(),
        home.as_deref(),
        &["Barbatos"],
        &["barbatos"],
        &[".config", "barbatos"],
    )
}

fn canonicalize_json(val: &serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut sorted: BTreeMap<&str, &serde_json::Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), v);
            }
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in sorted {
                out.insert(k.to_string(), canonicalize_json(v));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize_json).collect())
        }
        other => other.clone(),
    }
}

/// Compute canonical profile SHA-256 over sorted-key compact JSON of
/// `{hardware_fingerprint, model_target, runtime_config}` (matching Barbatos MOD-17/19).
pub fn canonical_profile_sha256(
    hardware_fingerprint: &serde_json::Value,
    model_target: &serde_json::Value,
    runtime_config: &serde_json::Value,
) -> Result<String> {
    let mut core = serde_json::Map::new();
    core.insert(
        "hardware_fingerprint".to_string(),
        canonicalize_json(hardware_fingerprint),
    );
    core.insert("model_target".to_string(), canonicalize_json(model_target));
    core.insert(
        "runtime_config".to_string(),
        canonicalize_json(runtime_config),
    );
    let compact = serde_json::to_string(&serde_json::Value::Object(core))?;
    Ok(crate::updates::sha256_bytes(compact.as_bytes()))
}

fn atomic_write_json_file(path: &Path, value: &serde_json::Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("profile"),
        uuid::Uuid::new_v4().simple()
    ));
    let mut payload = serde_json::to_vec_pretty(value)?;
    payload.push(b'\n');
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&payload)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Write `~/.config/barbatos/active-profile.json` atomically matching Barbatos
/// `profiles/hardware-profile.schema.v1.json` and canonical SHA-256 verification.
pub fn write_active_barbatos_profile(
    config_dir: &Path,
    probe: &HardwareProfileProbe,
    matched_tier: Option<&HardwareTier>,
    pack: &RecommendationPack,
    pack_sha256: &str,
) -> Result<PathBuf> {
    let primary_gpu = probe.primary_gpu();
    let vendor = primary_gpu
        .map(|g| g.vendor.clone())
        .unwrap_or_else(|| "cpu".to_string());
    let backend = match primary_gpu.map(|g| g.backend.as_str()) {
        Some("cuda") => "barbatos-cuda",
        Some("metal") => "barbatos-metal",
        _ => "barbatos-cpu",
    };
    let arch_tag = primary_gpu
        .and_then(|g| g.arch_tag.clone())
        .unwrap_or_else(|| "cpu".to_string());
    let gpu_model = primary_gpu
        .map(|g| g.name.clone())
        .unwrap_or_else(|| probe.cpu.model.clone());
    let mem_class = matched_tier
        .map(|t| t.mem_class.clone())
        .unwrap_or_else(|| {
            if vendor == "apple" {
                "unified".to_string()
            } else if primary_gpu.is_some() {
                "dedicated".to_string()
            } else {
                "cpu".to_string()
            }
        });
    let vram_gib = primary_gpu
        .map(|g| ((g.vram_total_mib as f64 / 1024.0) * 10.0).round() / 10.0)
        .unwrap_or(0.0);
    let host_ram_gib = ((probe.total_ram_gib() * 10.0).round() / 10.0).max(1.0);
    let bandwidth_gbps = if vram_gib >= 80.0 {
        1792.0
    } else if vram_gib >= 23.0 {
        936.0
    } else if vram_gib >= 11.5 {
        360.0
    } else {
        200.0
    };
    let profile_id = matched_tier
        .and_then(|t| t.barbatos_profile_id.clone())
        .unwrap_or_else(|| format!("auto-{arch_tag}-{}", pack.pack_id));

    let mode = match pack.barbatos_arch.as_str() {
        "muse_glimmer" => "single_glimmer",
        _ => "single_qwen4",
    };

    let hardware_fingerprint = serde_json::json!({
        "vendor": vendor,
        "backend": backend,
        "arch_tag": arch_tag,
        "gpu_model": gpu_model,
        "gpu_count": probe.gpus.len(),
        "mem_class": mem_class,
        "vram_gib": vram_gib,
        "bandwidth_gbps": bandwidth_gbps,
        "host_ram_gib": host_ram_gib,
        "native_dtypes": ["fp16", "bf16", "fp8", "nvfp4"]
    });

    let model_target = serde_json::json!({
        "mode": mode,
        "primary_model": pack.served_model_id,
        "primary_quant": "NVFP4",
        "primary_pack_sha256": pack_sha256
    });

    let max_ctx: usize = if vram_gib >= 32.0 {
        262_144
    } else if vram_gib >= 20.0 {
        131_072
    } else {
        65_536
    };
    let slots: usize = if vram_gib >= 48.0 {
        4
    } else if vram_gib >= 20.0 {
        2
    } else {
        1
    };
    let moe_budget = matched_tier.and_then(|t| t.moe_expert_budget_gib);

    let mut runtime_config_map = serde_json::Map::new();
    runtime_config_map.insert("max_ctx".to_string(), serde_json::json!(max_ctx));
    runtime_config_map.insert("slots".to_string(), serde_json::json!(slots));
    runtime_config_map.insert("kv_quant".to_string(), serde_json::json!("fp8"));
    runtime_config_map.insert("auto_residual_compact".to_string(), serde_json::json!(true));
    runtime_config_map.insert("dflash2_enabled".to_string(), serde_json::json!(false));
    runtime_config_map.insert(
        "cuda_graphs".to_string(),
        serde_json::json!(vendor == "nvidia"),
    );
    runtime_config_map.insert("prefill_chunk_rows".to_string(), serde_json::json!(1024));
    runtime_config_map.insert("tir_enabled".to_string(), serde_json::json!(true));
    if let Some(budget) = moe_budget {
        runtime_config_map.insert(
            "moe_expert_budget_gib".to_string(),
            serde_json::json!(budget),
        );
    }
    runtime_config_map.insert("extra_env".to_string(), serde_json::json!({}));
    let runtime_config = serde_json::Value::Object(runtime_config_map);

    let profile_sha =
        canonical_profile_sha256(&hardware_fingerprint, &model_target, &runtime_config)?;

    let safety_envelope = serde_json::json!({
        "estimated_vram_gib": ((pack.min_vram_gib.max(4.0)) * 10.0).round() / 10.0,
        "min_free_vram_gib": 1.5,
        "max_temp_c": 83,
        "turbofit_ceiling_tier": format!("{:.0}gb-{}", vram_gib.max(4.0), mem_class),
        "stepdown_ladder": ["turbofit:auto"]
    });

    let profile_doc = serde_json::json!({
        "schema_version": "1.0.0",
        "profile_id": profile_id,
        "provenance": {
            "status": "estimated_prior",
            "source": "installer:first-run",
            "recorded_at": Utc::now().to_rfc3339(),
            "profile_sha256": profile_sha
        },
        "hardware_fingerprint": hardware_fingerprint,
        "model_target": model_target,
        "runtime_config": runtime_config,
        "safety_envelope": safety_envelope,
        "scorecard": {
            "workload_preset": "interactive"
        }
    });

    let out_path = config_dir.join(ACTIVE_PROFILE_FILE);
    atomic_write_json_file(&out_path, &profile_doc)?;
    Ok(out_path)
}

pub fn first_run_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FIRST_RUN_STATE_FILE)
}

pub fn load_first_run_state(data_dir: &Path) -> Option<FirstRunState> {
    let path = first_run_state_path(data_dir);
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_first_run_state(data_dir: &Path, state: &FirstRunState) -> Result<PathBuf> {
    let path = first_run_state_path(data_dir);
    let val = serde_json::to_value(state)?;
    atomic_write_json_file(&path, &val)?;
    Ok(path)
}

/// Scan `packs_dir` for installed models and enrich them with dataset metadata.
pub fn list_installed_packs(
    packs_dir: &Path,
    dataset: &RecommendationDataset,
) -> Vec<InstalledPackSummary> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(packs_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let matched = dataset
            .packs
            .iter()
            .find(|p| p.filename.eq_ignore_ascii_case(&filename));
        // Only the list tells a model from the picture part next to it, both are `.gguf`.
        let is_basalt = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("basalt"));
        if !is_basalt && matched.is_none() {
            continue;
        }
        out.push(InstalledPackSummary {
            pack_id: matched.map(|p| p.pack_id.clone()),
            display_name: matched.map(|p| p.display_name.clone()),
            filename,
            path,
            size_bytes,
            served_model_id: matched.map(|p| p.served_model_id.clone()),
        });
    }
    out.sort_by(|a, b| a.filename.cmp(&b.filename));
    out
}

/// Determine whether first-run setup should be presented to the user.
pub fn is_first_run_needed(
    data_dir: &Path,
    packs_dir: &Path,
    dataset: &RecommendationDataset,
) -> bool {
    if let Some(state) = load_first_run_state(data_dir) {
        if state.completed {
            return false;
        }
    }
    list_installed_packs(packs_dir, dataset).is_empty()
}

/// Remove the files of an installed pack and update `first_run_state.json` if it was active.
pub fn uninstall_pack(
    packs_dir: &Path,
    data_dir: &Path,
    pack_id_or_filename: &str,
    dataset: &RecommendationDataset,
) -> Result<bool> {
    let pack = dataset
        .packs
        .iter()
        .find(|p| p.pack_id == pack_id_or_filename || p.filename == pack_id_or_filename);
    let target_name = pack
        .map(|p| p.filename.clone())
        .unwrap_or_else(|| pack_id_or_filename.to_string());
    let validated = validate_pack_filename(&target_name).map_err(|e| anyhow::anyhow!("{e}"))?;
    let path = packs_dir.join(&validated);
    if !path.exists() {
        return Ok(false);
    }
    make_writable_if_exists(&path);
    fs::remove_file(&path).with_context(|| format!("failed to remove pack {}", path.display()))?;
    if let Some(vision) = pack.and_then(|p| p.vision.as_ref()) {
        // Two sizes of one model share their picture part.
        let still_used = dataset.packs.iter().any(|p| {
            p.vision
                .as_ref()
                .is_some_and(|v| v.filename == vision.filename)
                && packs_dir.join(&p.filename).is_file()
        });
        if !still_used {
            let vision_path = packs_dir.join(&vision.filename);
            make_writable_if_exists(&vision_path);
            let _ = fs::remove_file(&vision_path);
        }
    }

    if let Some(mut state) = load_first_run_state(data_dir) {
        let matches_state = state.installed_pack_id.as_deref() == Some(pack_id_or_filename)
            || state
                .installed_pack_path
                .as_deref()
                .is_some_and(|p| Path::new(p) == path);
        if matches_state {
            state.installed_pack_id = None;
            state.installed_pack_path = None;
            state.managed_engine = None;
            state.completed = false;
            state.updated_at = Utc::now().to_rfc3339();
            let _ = save_first_run_state(data_dir, &state);
        }
    }
    Ok(true)
}

const MAX_ABSOLUTE_PACK_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_PACK_SIZE_TOLERANCE_BYTES: u64 = 512 * 1024 * 1024;

/// Compute the fail-closed upper bound on streamed download bytes before SHA-256 verification.
/// Enforces an absolute ceiling, requires `Content-Length` consistency when present (never
/// trusting a compromised catalog `size_bytes` alone or falling back to a huge arbitrary cap
/// when both sizes are missing), and bounds against available free disk budget.
fn max_allowed_download_bytes(
    declared_pack_bytes: u64,
    content_length: Option<u64>,
    available_disk_budget_bytes: u64,
) -> std::result::Result<u64, PackInstallError> {
    if declared_pack_bytes > MAX_ABSOLUTE_PACK_BYTES {
        return Err(PackInstallError::InvalidPack(format!(
            "declared pack size {declared_pack_bytes} bytes exceeds maximum allowed {MAX_ABSOLUTE_PACK_BYTES} bytes"
        )));
    }
    let tolerance = (declared_pack_bytes / 20).min(MAX_PACK_SIZE_TOLERANCE_BYTES);
    let cap = match (declared_pack_bytes, content_length) {
        (0, None) | (0, Some(0)) => {
            return Err(PackInstallError::DownloadFailed(
                "refusing pack download with zero declared size and missing Content-Length"
                    .to_string(),
            ));
        }
        (0, Some(cl)) => {
            if cl > MAX_ABSOLUTE_PACK_BYTES {
                return Err(PackInstallError::DownloadFailed(format!(
                    "advertised Content-Length {cl} bytes exceeds absolute maximum {MAX_ABSOLUTE_PACK_BYTES} bytes"
                )));
            }
            cl
        }
        (declared, Some(cl)) => {
            if cl == 0 {
                return Err(PackInstallError::DownloadFailed(
                    "server advertised empty Content-Length 0 for non-empty pack".to_string(),
                ));
            }
            if cl > MAX_ABSOLUTE_PACK_BYTES {
                return Err(PackInstallError::DownloadFailed(format!(
                    "advertised Content-Length {cl} bytes exceeds absolute maximum {MAX_ABSOLUTE_PACK_BYTES} bytes"
                )));
            }
            let upper = declared.saturating_add(tolerance);
            let lower = declared.saturating_sub(tolerance);
            if cl > upper || cl < lower {
                return Err(PackInstallError::DownloadFailed(format!(
                    "server Content-Length {cl} bytes is inconsistent with declared pack size {declared} bytes (tolerance +/- {tolerance})"
                )));
            }
            cl
        }
        (declared, None) => declared
            .saturating_add(tolerance)
            .min(MAX_ABSOLUTE_PACK_BYTES),
    };

    if cap > available_disk_budget_bytes {
        return Err(PackInstallError::InsufficientDiskSpace {
            required_bytes: cap,
            available_bytes: available_disk_budget_bytes,
        });
    }
    Ok(cap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{tests::env_lock, CpuProbe, DiskProbe, GpuProbe, RamProbe};
    use crate::recommendations::{load_bundled_dataset, tests::barbatos_dataset, PackFile};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_pack(filename: &str, sha256: &str, size_bytes: u64) -> RecommendationPack {
        RecommendationPack {
            pack_id: "test-pack-v1".to_string(),
            display_name: "Test Pack".to_string(),
            family: "qwen4".to_string(),
            engine: EngineKind::Barbatos,
            hf_repo: None,
            hf_revision: None,
            vision: None,
            llama: None,
            barbatos_arch: "qwen4_moe".to_string(),
            served_model_id: "qwen4-35b-a3b".to_string(),
            hf_subpath: filename.to_string(),
            filename: filename.to_string(),
            sha256: sha256.to_string(),
            size_bytes,
            min_vram_gib: 10.0,
            min_unified_gib: None,
            min_ram_gib: 16.0,
            min_disk_gib: 1.0,
            backends: vec!["cuda".to_string()],
            dflash2_pack_id: None,
            speed_label: "Fast".to_string(),
            quality_label: "High".to_string(),
            plain_note: "Test pack note.".to_string(),
            status: "verified".to_string(),
        }
    }

    async fn spawn_mock_hf_server(
        routes: Vec<(String, Vec<u8>)>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let routes_cl = routes.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                    if let Some((_, body)) = routes_cl.iter().find(|(p, _)| p == path) {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = socket.write_all(header.as_bytes()).await;
                        let _ = socket.write_all(body).await;
                    } else {
                        let msg = b"Not Found";
                        let header = format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            msg.len()
                        );
                        let _ = socket.write_all(header.as_bytes()).await;
                        let _ = socket.write_all(msg).await;
                    }
                });
            }
        });

        (base_url, handle)
    }

    #[tokio::test]
    async fn hf_host_guard_blocks_unapproved_hosts_unless_local_override_enabled() {
        let _guard = env_lock().lock().await;
        std::env::set_var(ENV_HF_BASE_URL, "http://127.0.0.1:9999");
        std::env::remove_var(ENV_ALLOW_LOCAL_HF);
        let err = resolve_hf_base_url().unwrap_err();
        assert!(matches!(err, PackInstallError::InvalidHfUrl(_)));

        std::env::set_var(ENV_ALLOW_LOCAL_HF, "1");
        assert!(resolve_hf_base_url().is_ok());

        std::env::set_var(ENV_HF_BASE_URL, "https://evil.example.com");
        let err_evil = resolve_hf_base_url().unwrap_err();
        assert!(matches!(err_evil, PackInstallError::InvalidHfUrl(_)));

        std::env::remove_var(ENV_HF_BASE_URL);
        std::env::remove_var(ENV_ALLOW_LOCAL_HF);
        assert_eq!(
            resolve_hf_base_url().unwrap().as_str(),
            "https://huggingface.co/"
        );
    }

    #[tokio::test]
    async fn download_verify_atomic_install_and_fail_closed_tamper_cleanup() {
        let _guard = env_lock().lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let packs_dir = tmp.path().join("packs");

        let payload = b"BASALTMF-TEST-PACK-BYTES-0123456789ABCDEF".to_vec();
        let valid_sha = crate::updates::sha256_bytes(&payload);
        let companion_txt = format!("{valid_sha}  TestPack.basalt\n").into_bytes();

        let (base_url, server) = spawn_mock_hf_server(vec![
            (
                "/lEWFkRAD/Barbatos-Packs/resolve/main/TestPack.basalt".to_string(),
                payload.clone(),
            ),
            (
                "/lEWFkRAD/Barbatos-Packs/resolve/main/TestPack.basalt.sha256".to_string(),
                companion_txt,
            ),
        ])
        .await;

        std::env::set_var(ENV_HF_BASE_URL, &base_url);
        std::env::set_var(ENV_ALLOW_LOCAL_HF, "1");

        // 1. Tampered expected hash -> fails closed, deletes .part, never installs target.
        let bad_sha = "0".repeat(64);
        let bad_pack = sample_pack("TestPack.basalt", &bad_sha, payload.len() as u64);
        let err =
            download_and_install_pack("lEWFkRAD/Barbatos-Packs", &bad_pack, &packs_dir, 0, |_| {})
                .await
                .unwrap_err();
        assert!(matches!(err, PackInstallError::HashMismatch { .. }));
        assert!(!packs_dir.join("TestPack.basalt.part").exists());
        assert!(!packs_dir.join("TestPack.basalt").exists());

        // 2. "pending" hash resolves companion .sha256, downloads, verifies, installs read-only.
        let pending_pack = sample_pack("TestPack.basalt", "pending", payload.len() as u64);
        let mut stages = Vec::new();
        let installed = download_and_install_pack(
            "lEWFkRAD/Barbatos-Packs",
            &pending_pack,
            &packs_dir,
            0,
            |p| stages.push(p.stage),
        )
        .await
        .unwrap();

        assert!(!installed.already_installed);
        assert_eq!(installed.sha256, valid_sha);
        assert!(installed.path.is_file());
        assert!(!packs_dir.join("TestPack.basalt.part").exists());
        assert!(stages.contains(&InstallStage::Downloading));
        assert!(stages.contains(&InstallStage::Verifying));
        assert!(stages.contains(&InstallStage::Ready));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&installed.path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o444);
        }

        // 3. Re-running with matching file skips download cleanly.
        let second = download_and_install_pack(
            "lEWFkRAD/Barbatos-Packs",
            &pending_pack,
            &packs_dir,
            0,
            |_| {},
        )
        .await
        .unwrap();
        assert!(second.already_installed);

        // 4. Insufficient disk space fails before download.
        let huge_pack = sample_pack("Huge.basalt", &valid_sha, u64::MAX / 2);
        let disk_err = download_and_install_pack(
            "lEWFkRAD/Barbatos-Packs",
            &huge_pack,
            &packs_dir,
            MIN_DISK_HEADROOM_BYTES,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(
            disk_err,
            PackInstallError::InsufficientDiskSpace { .. }
        ));

        // 5. Oversized download (server delivers more bytes than pack.size_bytes + tolerance)
        // fails closed and leaves no .part or installed artifact behind.
        let tiny_declared_pack = sample_pack("Oversize.basalt", &valid_sha, 10);
        let (oversize_url, oversize_server) = spawn_mock_hf_server(vec![(
            "/lEWFkRAD/Barbatos-Packs/resolve/main/Oversize.basalt".to_string(),
            vec![b'X'; 2048],
        )])
        .await;
        std::env::set_var(ENV_HF_BASE_URL, &oversize_url);
        let oversize_err = download_and_install_pack(
            "lEWFkRAD/Barbatos-Packs",
            &tiny_declared_pack,
            &packs_dir,
            0,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(oversize_err, PackInstallError::DownloadFailed(_)));
        assert!(!packs_dir.join("Oversize.basalt.part").exists());
        assert!(!packs_dir.join("Oversize.basalt").exists());
        oversize_server.abort();

        std::env::remove_var(ENV_HF_BASE_URL);
        std::env::remove_var(ENV_ALLOW_LOCAL_HF);
        server.abort();
    }

    #[test]
    fn active_profile_and_first_run_state_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("barbatos-cfg");
        let data_dir = tmp.path().join("modesty-data");
        let packs_dir = tmp.path().join("packs");
        fs::create_dir_all(&packs_dir).unwrap();

        let ds = barbatos_dataset();
        assert!(is_first_run_needed(&data_dir, &packs_dir, &ds));

        let probe = HardwareProfileProbe {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu: CpuProbe {
                model: "AMD EPYC".to_string(),
                physical_cores: 16,
                logical_cores: 32,
            },
            ram: RamProbe {
                total_mib: 65536,
                available_mib: 50000,
            },
            gpus: vec![GpuProbe {
                name: "NVIDIA GeForce RTX 3060".to_string(),
                vendor: "nvidia".to_string(),
                backend: "cuda".to_string(),
                arch_tag: Some("sm_86".to_string()),
                mac_silicon_tier: None,
                vram_total_mib: 12288,
                vram_free_mib: 11800,
                compute_cap: Some("8.6".to_string()),
                driver_version: Some("560.35".to_string()),
            }],
            disk: DiskProbe {
                target_path: packs_dir.clone(),
                total_bytes: 500_000_000_000,
                free_bytes: 200_000_000_000,
            },
        };
        let pack = &ds.packs[1];
        let sha = "a".repeat(64);
        let profile_path = write_active_barbatos_profile(
            &cfg_dir,
            &probe,
            Some(&ds.hardware_tiers[0]),
            pack,
            &sha,
        )
        .unwrap();
        assert!(profile_path.is_file());

        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&profile_path).unwrap()).unwrap();
        assert_eq!(parsed["schema_version"], "1.0.0");
        let recomputed = canonical_profile_sha256(
            &parsed["hardware_fingerprint"],
            &parsed["model_target"],
            &parsed["runtime_config"],
        )
        .unwrap();
        assert_eq!(parsed["provenance"]["profile_sha256"], recomputed);

        let pack_file = packs_dir.join(&pack.filename);
        fs::write(&pack_file, b"basalt").unwrap();
        let st = FirstRunState {
            completed: true,
            installed_pack_id: Some(pack.pack_id.clone()),
            installed_pack_path: Some(pack_file.to_string_lossy().to_string()),
            active_model: Some(pack.served_model_id.clone()),
            updated_at: Utc::now().to_rfc3339(),
            managed_engine: None,
        };
        save_first_run_state(&data_dir, &st).unwrap();
        assert!(!is_first_run_needed(&data_dir, &packs_dir, &ds));

        assert!(uninstall_pack(&packs_dir, &data_dir, &pack.pack_id, &ds).unwrap());
        assert!(!pack_file.exists());
        assert!(is_first_run_needed(&data_dir, &packs_dir, &ds));

        // Verify 0-GPU CPU-only profile writes gpu_count: 0 cleanly.
        let cpu_only_probe = HardwareProfileProbe {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu: CpuProbe {
                model: "Generic CPU".to_string(),
                physical_cores: 8,
                logical_cores: 16,
            },
            ram: RamProbe {
                total_mib: 16384,
                available_mib: 12000,
            },
            gpus: Vec::new(),
            disk: DiskProbe {
                target_path: packs_dir.clone(),
                total_bytes: 256_000_000_000,
                free_bytes: 100_000_000_000,
            },
        };
        let cpu_pack = ds
            .packs
            .iter()
            .find(|p| p.pack_id == "qwen4-35b-a3b-compact-nvfp4")
            .unwrap();
        let cpu_profile_path =
            write_active_barbatos_profile(&cfg_dir, &cpu_only_probe, None, cpu_pack, &sha).unwrap();
        let cpu_parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cpu_profile_path).unwrap()).unwrap();
        assert_eq!(cpu_parsed["hardware_fingerprint"]["gpu_count"], 0);
        assert_eq!(cpu_parsed["hardware_fingerprint"]["vendor"], "cpu");
        assert_eq!(
            cpu_parsed["hardware_fingerprint"]["backend"],
            "barbatos-cpu"
        );
        let cpu_recomputed = canonical_profile_sha256(
            &cpu_parsed["hardware_fingerprint"],
            &cpu_parsed["model_target"],
            &cpu_parsed["runtime_config"],
        )
        .unwrap();
        assert_eq!(cpu_parsed["provenance"]["profile_sha256"], cpu_recomputed);
    }

    #[test]
    fn windows_local_app_data_paths_pin_identically_in_sandbox_and_host() {
        use crate::config::resolve_platform_data_dir;

        let host_local = r"C:\Users\Alice\AppData\Local";
        let msix_local = r"C:\Users\Alice\AppData\Local\Packages\OnyxIntelligenceSystemsLLC.Modesty_abc\LocalCache\Local";
        let fake_home = Path::new("/home/alice");

        for root in [host_local, msix_local] {
            let modesty_cfg = resolve_platform_data_dir(
                true,
                Some(root),
                None,
                Some(fake_home),
                &["Modesty"],
                &["modesty"],
                &[".modesty"],
            );
            let barbatos_cfg = resolve_platform_data_dir(
                true,
                Some(root),
                Some("/ignored/xdg"),
                Some(fake_home),
                &["Barbatos"],
                &["barbatos"],
                &[".config", "barbatos"],
            );
            let barbatos_packs = resolve_platform_data_dir(
                true,
                Some(root),
                Some("/ignored/xdg"),
                Some(fake_home),
                &["Barbatos", "packs"],
                &["barbatos", "packs"],
                &[".local", "share", "barbatos", "packs"],
            );

            assert_eq!(modesty_cfg, PathBuf::from(root).join("Modesty"));
            assert_eq!(barbatos_cfg, PathBuf::from(root).join("Barbatos"));
            assert_eq!(
                barbatos_packs,
                PathBuf::from(root).join("Barbatos").join("packs")
            );
            assert!(!barbatos_cfg.to_string_lossy().contains(".config"));
            assert!(!barbatos_packs.to_string_lossy().contains(".local"));
        }
    }

    #[test]
    fn download_size_cap_and_disk_probe_fail_closed() {
        let dir = Path::new("/tmp/packs");
        // Missing disk probe (None) fails closed instead of silently skipping.
        assert!(matches!(
            ensure_sufficient_disk_space(None, 1024, dir),
            Err(PackInstallError::Io(_))
        ));
        assert!(matches!(
            ensure_sufficient_disk_space(Some(512), 1024, dir),
            Err(PackInstallError::InsufficientDiskSpace {
                required_bytes: 1024,
                available_bytes: 512,
            })
        ));
        assert_eq!(
            ensure_sufficient_disk_space(Some(2048), 1024, dir).unwrap(),
            2048
        );

        let big_budget = 100 * 1024 * 1024 * 1024;
        // Zero declared size + missing/zero Content-Length must fail closed (no 128 GiB fallback).
        assert!(max_allowed_download_bytes(0, None, big_budget).is_err());
        assert!(max_allowed_download_bytes(0, Some(0), big_budget).is_err());
        // Declared size > absolute ceiling must fail.
        assert!(max_allowed_download_bytes(MAX_ABSOLUTE_PACK_BYTES + 1, None, big_budget).is_err());
        // Content-Length inconsistent with declared size (both above and below tolerance) must fail.
        assert!(max_allowed_download_bytes(10_000, Some(10_501), big_budget).is_err());
        assert!(max_allowed_download_bytes(10_000, Some(9_499), big_budget).is_err());
        // Consistent Content-Length passes and caps at Content-Length.
        assert_eq!(
            max_allowed_download_bytes(10_000, Some(10_200), big_budget).unwrap(),
            10_200
        );
        // Exceeding available disk budget fails.
        assert!(matches!(
            max_allowed_download_bytes(10_000, Some(10_000), 5_000),
            Err(PackInstallError::InsufficientDiskSpace { .. })
        ));
    }

    #[test]
    fn hf_subpath_and_redirect_policy_enforce_strict_allowlist() {
        assert!(
            validate_hf_repo_and_subpath("lEWFkRAD/Barbatos-Packs", "Pack_1.0-v2.basalt").is_ok()
        );
        assert!(
            validate_hf_repo_and_subpath("lEWFkRAD/Barbatos-Packs", "sub/Pack_1.0.basalt").is_ok()
        );
        for bad_sub in [
            "pack.basalt?download=1",
            "pack.basalt#frag",
            "pack%2Ffoo.basalt",
            "pack with space.basalt",
            "../escape.basalt",
            "sub//pack.basalt",
        ] {
            assert!(
                validate_hf_repo_and_subpath("lEWFkRAD/Barbatos-Packs", bad_sub).is_err(),
                "expected invalid hf_subpath for {bad_sub:?}"
            );
        }

        // Redirects allow HTTPS HF CDN hosts and block non-HTTPS or arbitrary external hosts.
        assert!(validate_hf_url_policy(
            &Url::parse("https://cas-bridge.xethub.hf.co/abc").unwrap(),
            false
        )
        .is_ok());
        assert!(validate_hf_url_policy(
            &Url::parse("https://cdn-lfs.huggingface.co/repos/foo").unwrap(),
            false
        )
        .is_ok());
        assert!(validate_hf_url_policy(
            &Url::parse("http://huggingface.co/lEWFkRAD/Barbatos-Packs").unwrap(),
            false
        )
        .is_err());
        assert!(validate_hf_url_policy(
            &Url::parse("https://evil.example.com/payload.basalt").unwrap(),
            true
        )
        .is_err());
    }

    /// How a test server answers one request.
    #[derive(Clone, Copy)]
    enum Answer {
        /// Honors a range, like Hugging Face and GitHub do.
        Proper,
        /// Announces everything, then hangs up after so many bytes.
        CutAfter(usize),
        /// Sends the whole file, whatever was asked for.
        IgnoresRange,
        /// Claims to continue, but from another place.
        WrongPlace,
        Broken,
    }

    /// Answers the requests in turn, the last answer from then on. Also gives back the ranges
    /// it was asked for.
    async fn spawn_flaky_server(
        body: Vec<u8>,
        answers: Vec<Answer>,
    ) -> (Url, Arc<Mutex<Vec<Option<usize>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/f", listener.local_addr().unwrap())).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            let mut turn = 0;
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let from = request
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="))
                    .and_then(|r| r.trim_end_matches('-').trim().parse::<usize>().ok());
                log.lock().unwrap().push(from);
                let answer = answers[turn.min(answers.len() - 1)];
                turn += 1;
                let start = from.unwrap_or(0);
                let (status, range, part) = match answer {
                    Answer::Broken => ("503 Busy", None, &[][..]),
                    Answer::IgnoresRange => ("200 OK", None, &body[..]),
                    Answer::WrongPlace => ("206 Partial", Some(start + 7), &body[start..]),
                    _ if from.is_some() => ("206 Partial", Some(start), &body[start..]),
                    _ => ("200 OK", None, &body[..]),
                };
                let mut head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    part.len()
                );
                if let Some(at) = range {
                    let last = body.len() - 1;
                    head += &format!("Content-Range: bytes {at}-{last}/{}\r\n", body.len());
                }
                head += "\r\n";
                let sent = match answer {
                    Answer::CutAfter(n) => &part[..n.min(part.len())],
                    _ => part,
                };
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(sent).await;
                let _ = socket.shutdown().await;
            }
        });
        (url, asked)
    }

    fn sample_body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    async fn fetch(
        url: Url,
        dest: &Path,
        body: &[u8],
    ) -> std::result::Result<Fetched, PackInstallError> {
        fetch_verified(
            FetchRequest {
                url,
                dest,
                sha256: &crate::updates::sha256_bytes(body),
                size_bytes: body.len() as u64,
                label: "the test file",
                disk_headroom_bytes: 0,
                url_allowed: |_| true,
            },
            |_| {},
        )
        .await
    }

    #[tokio::test]
    async fn an_interrupted_download_goes_on_where_it_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("model.gguf");
        let body = sample_body(3_000_000);
        let (url, asked) = spawn_flaky_server(
            body.clone(),
            vec![
                Answer::CutAfter(1_000_000),
                Answer::Broken,
                Answer::CutAfter(500_000),
                Answer::Proper,
            ],
        )
        .await;
        fetch(url, &dest, &body).await.unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
        assert!(!tmp.path().join("model.gguf.part").exists());
        assert_eq!(
            *asked.lock().unwrap(),
            [None, Some(1_000_000), Some(1_000_000), Some(1_500_000)]
        );
    }

    #[tokio::test]
    async fn a_download_goes_on_after_modesty_was_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("model.gguf");
        let part = tmp.path().join("model.gguf.part");
        let body = sample_body(400_000);

        fs::write(&part, &body[..150_000]).unwrap();
        let (url, asked) = spawn_flaky_server(body.clone(), vec![Answer::Proper]).await;
        fetch(url, &dest, &body).await.unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
        assert_eq!(*asked.lock().unwrap(), [Some(150_000)]);

        // Everything was there, only the check at the end was missing.
        fs::remove_file(&dest).unwrap();
        fs::write(&part, &body).unwrap();
        let (url, asked) = spawn_flaky_server(body.clone(), vec![Answer::Broken]).await;
        fetch(url, &dest, &body).await.unwrap();
        assert!(asked.lock().unwrap().is_empty());

        // A server that always sends the whole file.
        fs::remove_file(&dest).unwrap();
        fs::write(&part, &body[..150_000]).unwrap();
        let (url, _) = spawn_flaky_server(body.clone(), vec![Answer::IgnoresRange]).await;
        fetch(url, &dest, &body).await.unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
    }

    #[tokio::test]
    async fn a_download_never_ends_up_with_wrong_content() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("model.gguf");
        let part = tmp.path().join("model.gguf.part");
        let body = sample_body(400_000);

        fs::write(&part, &body[..150_000]).unwrap();
        let (url, _) = spawn_flaky_server(body.clone(), vec![Answer::WrongPlace]).await;
        let err = fetch(url, &dest, &body).await.unwrap_err();
        assert!(matches!(err, PackInstallError::DownloadFailed(_)), "{err}");
        assert!(!dest.exists() && !part.exists());

        // A damaged part file spoils this try and is gone for the next one.
        fs::write(&part, vec![0u8; 150_000]).unwrap();
        let (url, _) = spawn_flaky_server(body.clone(), vec![Answer::Proper]).await;
        let err = fetch(url.clone(), &dest, &body).await.unwrap_err();
        assert!(
            matches!(err, PackInstallError::HashMismatch { .. }),
            "{err}"
        );
        assert!(!dest.exists() && !part.exists());
        fetch(url, &dest, &body).await.unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
    }

    #[tokio::test]
    async fn a_download_that_gets_nowhere_stops_and_keeps_what_it_has() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("model.gguf");
        let body = sample_body(400_000);
        let (url, asked) = spawn_flaky_server(
            body.clone(),
            vec![Answer::CutAfter(100_000), Answer::Broken],
        )
        .await;
        let err = fetch(url, &dest, &body).await.unwrap_err().to_string();
        assert!(err.contains("trying again goes on from there"), "{err}");
        assert_eq!(asked.lock().unwrap().len(), FETCH_ATTEMPTS as usize);
        let part = fs::read(tmp.path().join("model.gguf.part")).unwrap();
        assert_eq!(part, &body[..100_000]);
    }

    #[tokio::test]
    async fn the_picture_part_comes_and_goes_with_its_models() {
        let _guard = env_lock().lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (packs_dir, data_dir) = (tmp.path().join("packs"), tmp.path().join("data"));
        let mut ds = load_bundled_dataset().unwrap();
        // The two sizes of Qwen share their picture part.
        ds.packs.truncate(2);
        let vision_body = b"GGUF picture part".to_vec();
        let mut routes = Vec::new();
        for pack in &mut ds.packs {
            let body = format!("GGUF {}", pack.pack_id).into_bytes();
            pack.sha256 = crate::updates::sha256_bytes(&body);
            pack.size_bytes = body.len() as u64;
            let vision: &mut PackFile = pack.vision.as_mut().unwrap();
            vision.sha256 = crate::updates::sha256_bytes(&vision_body);
            vision.size_bytes = vision_body.len() as u64;
            let root = format!(
                "/{}/resolve/{}",
                pack.hf_repo.as_ref().unwrap(),
                pack.hf_revision.as_ref().unwrap()
            );
            routes.push((format!("{root}/{}", pack.hf_subpath), body));
            routes.push((format!("{root}/{}", vision.hf_subpath), vision_body.clone()));
        }
        let (base_url, server) = spawn_mock_hf_server(routes).await;
        std::env::set_var(ENV_HF_BASE_URL, &base_url);
        std::env::set_var(ENV_ALLOW_LOCAL_HF, "1");

        let mut vision_path = PathBuf::new();
        for pack in &ds.packs {
            let mut last = 0;
            let installed = download_and_install_pack("other/repo", pack, &packs_dir, 0, |p| {
                assert_eq!(p.total_bytes, pack.download_bytes());
                last = p.received_bytes;
            })
            .await
            .unwrap();
            assert_eq!(last, pack.download_bytes());
            vision_path = installed.vision_path.unwrap();
            assert_eq!(fs::read(&vision_path).unwrap(), vision_body);
        }
        std::env::remove_var(ENV_HF_BASE_URL);
        std::env::remove_var(ENV_ALLOW_LOCAL_HF);
        server.abort();

        // The picture part is not a model of its own.
        assert_eq!(list_installed_packs(&packs_dir, &ds).len(), 2);
        assert!(uninstall_pack(&packs_dir, &data_dir, &ds.packs[0].pack_id, &ds).unwrap());
        assert!(vision_path.exists());
        assert!(uninstall_pack(&packs_dir, &data_dir, &ds.packs[1].pack_id, &ds).unwrap());
        assert!(!vision_path.exists());
    }
}
