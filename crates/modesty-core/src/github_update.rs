//! GitHub Releases self-updater for Modesty (CLI/TUI + Desktop GUI).
//!
//! Fetches the latest published release from `https://api.github.com/repos/<owner>/<repo>/releases/latest`
//! (with fallback to the newest non-draft release when only prereleases exist), selects the
//! matching host binaries (`modesty-Linux-X64`, `modesty-desktop-Linux-X64`, etc.) and optional
//! desktop GUI frontend archive (`modesty-desktop-assets.tar.gz`), streams downloads with live
//! progress reporting, verifies SHA-256 checksums when provided by GitHub (`asset.digest` or
//! companion `.sha256` / `SHA256SUMS`), smoke-tests `--version`, and atomically swaps binaries
//! and desktop UI assets with `.prev` backups & rollback.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::update_notice::InstallKind;
use crate::updates::{install_staged_binary, is_newer_version, parse_semver_loose, sha256_file};

/// Default public GitHub repository hosting Modesty release builds.
pub const DEFAULT_GITHUB_REPO: &str = "lEWFkRAD/modesty";
/// Default GitHub REST API base URL.
pub const DEFAULT_GITHUB_API_URL: &str = "https://api.github.com";

/// Selected downloadable asset from a GitHub Release.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Result of checking GitHub Releases for the latest Modesty build (CLI/TUI + Desktop GUI).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubReleaseCheck {
    pub repo: String,
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub release_name: String,
    pub html_url: String,
    pub published_at: String,
    pub prerelease: bool,
    pub release_notes: String,
    pub update_available: bool,
    pub target_os: String,
    pub target_arch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset: Option<GithubReleaseAsset>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum_asset_url: Option<String>,
    /// Matching native `modesty-desktop` binary asset for this host OS/arch, if published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_binary_asset: Option<GithubReleaseAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_checksum_asset_url: Option<String>,
    /// Desktop GUI frontend assets archive (`modesty-desktop-assets.tar.gz` / `.zip`), if published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_assets_archive: Option<GithubReleaseAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_assets_checksum_url: Option<String>,
    pub available_assets: Vec<String>,
}

/// Options controlling how a GitHub release (CLI + Desktop GUI) is downloaded and installed.
#[derive(Debug, Clone)]
pub struct GithubInstallOptions {
    /// Destination `modesty` binary path (defaults to `std::env::current_exe()`).
    pub dest_path: Option<PathBuf>,
    /// Also download & install the Desktop GUI (`modesty-desktop` binary + UI assets) when present.
    pub include_desktop: bool,
    /// Destination `modesty-desktop` binary path (defaults to sibling of `dest_path`).
    pub desktop_dest_path: Option<PathBuf>,
    /// Destination directory for extracted desktop UI assets (defaults to `~/.modesty/desktop`).
    pub desktop_assets_dir: Option<PathBuf>,
    /// Re-install even if already on the latest version.
    pub force: bool,
    /// Skip running `--version` smoke checks before swapping binaries.
    pub skip_smoke: bool,
    /// Optional GitHub bearer token (for private repos or higher rate limits).
    pub token: Option<String>,
    /// Allow `http://127.0.0.1` / `http://localhost` download URLs (tests only).
    pub allow_insecure_localhost: bool,
}

impl Default for GithubInstallOptions {
    fn default() -> Self {
        Self {
            dest_path: None,
            include_desktop: true,
            desktop_dest_path: None,
            desktop_assets_dir: None,
            force: false,
            skip_smoke: false,
            token: None,
            allow_insecure_localhost: false,
        }
    }
}

/// Summary of an installed `modesty-desktop` native shell binary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopBinaryInstallResult {
    pub asset_name: String,
    pub installed_version_output: String,
    pub sha256: String,
    pub verified_against_release: bool,
    pub dest_path: PathBuf,
    pub backup_path: PathBuf,
}

/// Summary of an installed Desktop GUI frontend asset bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopAssetsInstallResult {
    pub asset_name: String,
    pub sha256: String,
    pub verified_against_release: bool,
    pub dest_dir: PathBuf,
    pub backup_dir: PathBuf,
}

/// Summary of a completed GitHub self-update installation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubInstallResult {
    pub repo: String,
    pub tag_name: String,
    pub previous_version: String,
    pub installed_version: String,
    pub installed_version_output: String,
    pub asset_name: String,
    pub sha256: String,
    pub verified_against_release: bool,
    pub dest_path: PathBuf,
    pub backup_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_binary: Option<DesktopBinaryInstallResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_assets: Option<DesktopAssetsInstallResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_note: Option<String>,
}

/// Live progress events emitted during a GitHub update check/install flow.
#[derive(Debug, Clone)]
pub enum UpdateProgressEvent {
    Checking {
        repo: String,
    },
    Checked(Box<GithubReleaseCheck>),
    Downloading {
        asset_name: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying {
        expected_sha256: Option<String>,
    },
    Verified {
        sha256: String,
        matched_expected: bool,
    },
    SmokeTesting,
    Installing {
        dest_path: PathBuf,
    },
    Completed(Box<GithubInstallResult>),
    Failed(String),
}

#[derive(Debug, Clone, Deserialize)]
struct GithubApiRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubApiAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubApiAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// Validate a GitHub repository slug (`owner/repo`) against path traversal or URL injection.
pub fn validate_github_repo(raw: &str) -> Result<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches("https://github.com/")
        .trim_start_matches("http://github.com/")
        .trim_end_matches(".git")
        .trim_matches('/');
    let Some((owner, name)) = trimmed.split_once('/') else {
        bail!("invalid GitHub repository '{raw}' (expected 'owner/repo')");
    };
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        bail!("invalid GitHub repository '{raw}' (expected 'owner/repo')");
    }
    let valid_part = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_part(owner) || !valid_part(name) {
        bail!("invalid characters in GitHub repository '{raw}'");
    }
    Ok(format!("{owner}/{name}"))
}

/// Resolve an optional GitHub token from env vars (`GITHUB_TOKEN`, `GH_TOKEN`) or vault fallback.
pub fn resolve_github_token(vault_token: Option<String>) -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    vault_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Candidate GitHub release asset names in priority order for the `modesty` CLI/TUI binary.
///
/// Matches `.github/workflows/release.yml` (`modesty-${{ runner.os }}-${{ runner.arch }}`)
/// as well as lowercase/alternate conventions.
pub fn github_asset_candidates(os: &str, arch: &str) -> Vec<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => vec![
            "modesty-Linux-X64",
            "modesty-linux-x86_64",
            "modesty-linux-x64",
        ],
        ("linux", "aarch64") => vec![
            "modesty-Linux-ARM64",
            "modesty-linux-aarch64",
            "modesty-linux-arm64",
        ],
        ("macos", "aarch64") => vec![
            "modesty-macOS-ARM64",
            "modesty-macos-arm64",
            "modesty-darwin-arm64",
            "modesty-darwin-aarch64",
        ],
        ("macos", "x86_64") => vec![
            "modesty-macOS-X64",
            "modesty-macos-x64",
            "modesty-macos-x86_64",
            "modesty-darwin-x86_64",
        ],
        ("windows", "x86_64") => vec![
            "modesty-Windows-X64.exe",
            "modesty-windows-x64.exe",
            "modesty-windows-x86_64.exe",
        ],
        ("windows", "aarch64") => vec![
            "modesty-Windows-ARM64.exe",
            "modesty-windows-arm64.exe",
            "modesty-windows-aarch64.exe",
        ],
        _ => Vec::new(),
    }
}

/// Candidate GitHub release asset names for the native `modesty-desktop` GUI shell binary.
pub fn github_desktop_binary_candidates(os: &str, arch: &str) -> Vec<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => vec![
            "modesty-desktop-Linux-X64",
            "modesty-desktop-linux-x86_64",
            "modesty-desktop-linux-x64",
        ],
        ("linux", "aarch64") => vec![
            "modesty-desktop-Linux-ARM64",
            "modesty-desktop-linux-aarch64",
            "modesty-desktop-linux-arm64",
        ],
        ("macos", "aarch64") => vec![
            "modesty-desktop-macOS-ARM64",
            "modesty-desktop-macos-arm64",
            "modesty-desktop-darwin-arm64",
            "modesty-desktop-darwin-aarch64",
        ],
        ("macos", "x86_64") => vec![
            "modesty-desktop-macOS-X64",
            "modesty-desktop-macos-x64",
            "modesty-desktop-macos-x86_64",
            "modesty-desktop-darwin-x86_64",
        ],
        ("windows", "x86_64") => vec![
            "modesty-desktop-Windows-X64.exe",
            "modesty-desktop-windows-x64.exe",
            "modesty-desktop-windows-x86_64.exe",
        ],
        ("windows", "aarch64") => vec![
            "modesty-desktop-Windows-ARM64.exe",
            "modesty-desktop-windows-arm64.exe",
            "modesty-desktop-windows-aarch64.exe",
        ],
        _ => Vec::new(),
    }
}

/// Candidate GitHub release asset names for the cross-platform Desktop GUI frontend assets archive.
pub fn github_desktop_assets_candidates() -> &'static [&'static str] {
    &[
        "modesty-desktop-assets.tar.gz",
        "modesty-desktop-assets.tgz",
        "modesty-desktop-ui.tar.gz",
        "modesty-desktop-assets.zip",
    ]
}

fn parse_digest_sha256(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))
        .unwrap_or(raw)
        .trim();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Extract a 64-char hex SHA-256 digest for `asset_name` from a `.sha256` or `SHA256SUMS` file.
pub fn parse_sha256_from_checksum_text(text: &str, asset_name: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if lines.len() == 1 {
        let first_tok = lines[0].split_whitespace().next().unwrap_or("");
        if first_tok.len() == 64 && first_tok.bytes().all(|b| b.is_ascii_hexdigit()) {
            let rest = lines[0][first_tok.len()..].trim().trim_start_matches('*');
            if rest.is_empty()
                || rest.eq_ignore_ascii_case(asset_name)
                || rest
                    .rsplit('/')
                    .next()
                    .is_some_and(|f| f.eq_ignore_ascii_case(asset_name))
            {
                return Some(first_tok.to_ascii_lowercase());
            }
        }
    }
    for line in lines {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(fname_raw) = parts.next() else {
            continue;
        };
        let fname = fname_raw.trim_start_matches('*');
        if fname.eq_ignore_ascii_case(asset_name)
            || fname
                .rsplit('/')
                .next()
                .is_some_and(|f| f.eq_ignore_ascii_case(asset_name))
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn select_from_candidates<'a>(
    assets: &'a [GithubApiAsset],
    candidates: &[&str],
) -> Option<&'a GithubApiAsset> {
    for cand in candidates {
        if let Some(a) = assets.iter().find(|a| a.name == *cand) {
            return Some(a);
        }
    }
    for cand in candidates {
        if let Some(a) = assets.iter().find(|a| a.name.eq_ignore_ascii_case(cand)) {
            return Some(a);
        }
    }
    None
}

fn select_matching_asset<'a>(
    assets: &'a [GithubApiAsset],
    os: &str,
    arch: &str,
) -> Option<&'a GithubApiAsset> {
    let candidates = github_asset_candidates(os, arch);
    select_from_candidates(assets, &candidates)
}

fn select_matching_desktop_binary<'a>(
    assets: &'a [GithubApiAsset],
    os: &str,
    arch: &str,
) -> Option<&'a GithubApiAsset> {
    let candidates = github_desktop_binary_candidates(os, arch);
    select_from_candidates(assets, &candidates)
}

fn select_matching_desktop_assets(assets: &[GithubApiAsset]) -> Option<&GithubApiAsset> {
    select_from_candidates(assets, github_desktop_assets_candidates())
}

fn find_checksum_asset_url(assets: &[GithubApiAsset], asset_name: &str) -> Option<String> {
    let direct = format!("{asset_name}.sha256");
    if let Some(a) = assets.iter().find(|a| a.name.eq_ignore_ascii_case(&direct)) {
        return Some(a.browser_download_url.clone());
    }
    let direct_txt = format!("{asset_name}.sha256.txt");
    if let Some(a) = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&direct_txt))
    {
        return Some(a.browser_download_url.clone());
    }
    for generic in [
        "SHA256SUMS",
        "SHA256SUMS.txt",
        "checksums.txt",
        "sha256sums.txt",
    ] {
        if let Some(a) = assets.iter().find(|a| a.name.eq_ignore_ascii_case(generic)) {
            return Some(a.browser_download_url.clone());
        }
    }
    None
}

fn to_release_asset(a: &GithubApiAsset) -> GithubReleaseAsset {
    GithubReleaseAsset {
        name: a.name.clone(),
        download_url: a.browser_download_url.clone(),
        size: a.size,
        sha256: parse_digest_sha256(a.digest.as_deref()),
    }
}

fn build_github_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .user_agent(format!("modesty/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build HTTP client for GitHub updates")
}

fn validate_download_url(url_str: &str, allow_insecure_localhost: bool) -> Result<()> {
    let parsed =
        url::Url::parse(url_str).with_context(|| format!("invalid download URL: {url_str}"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if allow_insecure_localhost => {
            let host = parsed.host_str().unwrap_or("");
            if matches!(host, "127.0.0.1" | "localhost" | "::1") {
                Ok(())
            } else {
                bail!("refusing insecure non-localhost download URL: {url_str}");
            }
        }
        _ => bail!("refusing non-HTTPS download URL: {url_str}"),
    }
}

fn apply_github_headers(
    mut req: reqwest::RequestBuilder,
    token: Option<&str>,
    api_json: bool,
) -> reqwest::RequestBuilder {
    if api_json {
        req = req
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
    }
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.bearer_auth(tok);
    }
    req
}

fn resolve_api_base(api_base_override: Option<&str>) -> String {
    if let Some(u) = api_base_override.map(str::trim).filter(|s| !s.is_empty()) {
        return u.trim_end_matches('/').to_string();
    }
    if let Ok(env_u) = std::env::var("MODESTY_GITHUB_API_URL") {
        let trimmed = env_u.trim();
        if !trimmed.is_empty() {
            return trimmed.trim_end_matches('/').to_string();
        }
    }
    DEFAULT_GITHUB_API_URL.to_string()
}

/// Check GitHub Releases for the latest published build of `repo` for the current host platform.
pub async fn check_github_release(
    repo: &str,
    current_version: &str,
    token: Option<&str>,
    api_base_override: Option<&str>,
) -> Result<GithubReleaseCheck> {
    check_github_release_for_target(
        repo,
        current_version,
        std::env::consts::OS,
        std::env::consts::ARCH,
        token,
        api_base_override,
    )
    .await
}

/// Check GitHub Releases for a specific `(target_os, target_arch)` pair.
/// Whether a release tag names a version (`v1.2.3`), not something else such as a dated upload.
fn is_version_tag(tag: &str) -> bool {
    parse_semver_loose(tag).is_some()
}

async fn list_github_releases(
    client: &reqwest::Client,
    api_base: &str,
    repo_slug: &str,
    token: Option<&str>,
) -> Result<Vec<GithubApiRelease>> {
    let list_url = format!("{api_base}/repos/{repo_slug}/releases?per_page=30");
    let resp = apply_github_headers(client.get(&list_url), token, true)
        .send()
        .await
        .with_context(|| format!("failed to list GitHub releases for {repo_slug}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        bail!(
            "no published GitHub release found for {repo_slug} (HTTP {status}). Visit https://github.com/{repo_slug}/releases"
        );
    }
    resp.json()
        .await
        .context("invalid JSON in GitHub releases list response")
}

pub async fn check_github_release_for_target(
    repo: &str,
    current_version: &str,
    target_os: &str,
    target_arch: &str,
    token: Option<&str>,
    api_base_override: Option<&str>,
) -> Result<GithubReleaseCheck> {
    let repo_slug = validate_github_repo(repo)?;
    let api_base = resolve_api_base(api_base_override);
    let client = build_github_http_client()?;

    let latest_url = format!("{api_base}/repos/{repo_slug}/releases/latest");
    let resp = apply_github_headers(client.get(&latest_url), token, true)
        .send()
        .await
        .with_context(|| format!("failed to reach GitHub Releases for {repo_slug}"))?;

    let release: GithubApiRelease = if resp.status().is_success() {
        let latest: GithubApiRelease = resp
            .json()
            .await
            .context("invalid JSON in GitHub latest release response")?;
        if is_version_tag(&latest.tag_name) {
            latest
        } else {
            // A single file somebody put up under another name is not an update. Look behind it
            // for the newest real version.
            list_github_releases(&client, &api_base, &repo_slug, token)
                .await?
                .into_iter()
                .find(|r| !r.draft && !r.prerelease && is_version_tag(&r.tag_name))
                .unwrap_or(latest)
        }
    } else if resp.status() == reqwest::StatusCode::NOT_FOUND {
        list_github_releases(&client, &api_base, &repo_slug, token)
            .await?
            .into_iter()
            .find(|r| !r.draft)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no published GitHub releases exist yet for {repo_slug} (https://github.com/{repo_slug}/releases)"
                )
            })?
    } else if resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        bail!(
            "GitHub API rate limit hit (HTTP {}). Set GITHUB_TOKEN or GH_TOKEN and try again.",
            resp.status()
        );
    } else {
        bail!(
            "GitHub Releases API returned HTTP {} for {repo_slug}",
            resp.status()
        );
    };

    let tag_name = release.tag_name.trim().to_string();
    let latest_version = tag_name
        .strip_prefix('v')
        .or_else(|| tag_name.strip_prefix('V'))
        .unwrap_or(&tag_name)
        .to_string();
    let release_name = release
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Modesty {tag_name}"));
    let html_url = release
        .html_url
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("https://github.com/{repo_slug}/releases/tag/{tag_name}"));
    let published_at = release.published_at.unwrap_or_default();
    let release_notes = release.body.unwrap_or_default().trim().to_string();

    let available_assets: Vec<String> = release.assets.iter().map(|a| a.name.clone()).collect();
    let matched = select_matching_asset(&release.assets, target_os, target_arch);
    let checksum_asset_url =
        matched.and_then(|a| find_checksum_asset_url(&release.assets, &a.name));
    let asset = matched.map(to_release_asset);

    let desktop_bin_matched =
        select_matching_desktop_binary(&release.assets, target_os, target_arch);
    let desktop_checksum_asset_url =
        desktop_bin_matched.and_then(|a| find_checksum_asset_url(&release.assets, &a.name));
    let desktop_binary_asset = desktop_bin_matched.map(to_release_asset);

    let desktop_assets_matched = select_matching_desktop_assets(&release.assets);
    let desktop_assets_checksum_url =
        desktop_assets_matched.and_then(|a| find_checksum_asset_url(&release.assets, &a.name));
    let desktop_assets_archive = desktop_assets_matched.map(to_release_asset);

    let update_available =
        is_version_tag(&tag_name) && is_newer_version(current_version, None, &latest_version, None);

    Ok(GithubReleaseCheck {
        repo: repo_slug,
        current_version: current_version.to_string(),
        latest_version,
        tag_name,
        release_name,
        html_url,
        published_at,
        prerelease: release.prerelease,
        release_notes,
        update_available,
        target_os: target_os.to_string(),
        target_arch: target_arch.to_string(),
        asset,
        checksum_asset_url,
        desktop_binary_asset,
        desktop_checksum_asset_url,
        desktop_assets_archive,
        desktop_assets_checksum_url,
        available_assets,
    })
}

async fn download_and_verify_asset(
    client: &reqwest::Client,
    asset: &GithubReleaseAsset,
    checksum_asset_url: Option<&str>,
    staged_path: &Path,
    token: Option<&str>,
    allow_insecure_localhost: bool,
    progress: Option<&UnboundedSender<UpdateProgressEvent>>,
) -> Result<(String, bool)> {
    let emit = |ev: UpdateProgressEvent| {
        if let Some(tx) = progress {
            let _ = tx.send(ev);
        }
    };

    validate_download_url(&asset.download_url, allow_insecure_localhost)?;

    let mut expected_sha = asset.sha256.clone();
    if expected_sha.is_none() {
        if let Some(cs_url) = checksum_asset_url {
            if validate_download_url(cs_url, allow_insecure_localhost).is_ok() {
                if let Ok(resp) = apply_github_headers(client.get(cs_url), token, false)
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(text) = resp.text().await {
                            expected_sha = parse_sha256_from_checksum_text(&text, &asset.name);
                        }
                    }
                }
            }
        }
    }

    let total_hint = (asset.size > 0).then_some(asset.size);
    emit(UpdateProgressEvent::Downloading {
        asset_name: asset.name.clone(),
        downloaded_bytes: 0,
        total_bytes: total_hint,
    });

    let http_resp = apply_github_headers(client.get(&asset.download_url), token, false)
        .send()
        .await
        .with_context(|| format!("failed to download {} from GitHub", asset.name))?
        .error_for_status()
        .with_context(|| format!("GitHub download returned error for {}", asset.name))?;

    let total_bytes = http_resp.content_length().or(total_hint);
    let download_result: Result<()> = async {
        let mut out_file = fs::File::create(staged_path)?;
        let mut stream = http_resp.bytes_stream();
        let mut downloaded: u64 = 0;
        let mut last_emit = Instant::now();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.context("error reading GitHub release download stream")?;
            out_file.write_all(&bytes)?;
            downloaded = downloaded.saturating_add(bytes.len() as u64);
            if last_emit.elapsed() >= Duration::from_millis(80) {
                emit(UpdateProgressEvent::Downloading {
                    asset_name: asset.name.clone(),
                    downloaded_bytes: downloaded,
                    total_bytes,
                });
                last_emit = Instant::now();
            }
        }
        out_file.sync_all()?;
        emit(UpdateProgressEvent::Downloading {
            asset_name: asset.name.clone(),
            downloaded_bytes: downloaded,
            total_bytes: total_bytes.or(Some(downloaded)),
        });
        Ok(())
    }
    .await;

    if let Err(e) = download_result {
        let _ = fs::remove_file(staged_path);
        return Err(e);
    }

    emit(UpdateProgressEvent::Verifying {
        expected_sha256: expected_sha.clone(),
    });
    let staged_for_hash = staged_path.to_path_buf();
    let (actual_sha, actual_bytes) =
        tokio::task::spawn_blocking(move || sha256_file(&staged_for_hash))
            .await
            .context("SHA-256 verification task failed")??;
    if actual_bytes == 0 {
        let _ = fs::remove_file(staged_path);
        bail!("downloaded asset {} is empty (0 bytes)", asset.name);
    }
    let matched_expected = if let Some(exp) = expected_sha.as_deref() {
        if !actual_sha.eq_ignore_ascii_case(exp) {
            let _ = fs::remove_file(staged_path);
            bail!(
                "SHA-256 mismatch for {} (expected {}, got {}) — aborted before install",
                asset.name,
                exp,
                actual_sha
            );
        }
        true
    } else {
        false
    };
    emit(UpdateProgressEvent::Verified {
        sha256: actual_sha.clone(),
        matched_expected,
    });

    Ok((actual_sha, matched_expected))
}

async fn smoke_test_binary(staged_path: &Path, label: &str) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(staged_path, fs::Permissions::from_mode(0o755)) {
            let _ = fs::remove_file(staged_path);
            return Err(e.into());
        }
    }
    let staged_smoke = staged_path.to_path_buf();
    let smoke_res = tokio::task::spawn_blocking(move || {
        // A process started elsewhere in Modesty can briefly hold the just-written file open,
        // and Linux won't run a file that is open for writing. It clears within milliseconds.
        let mut tries = 0;
        loop {
            match StdCommand::new(&staged_smoke).arg("--version").output() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                result => return result,
            }
        }
    })
    .await
    .context("smoke test task failed")?;
    let out = match smoke_res {
        Ok(o) => o,
        Err(e) => {
            let _ = fs::remove_file(staged_path);
            return Err(anyhow::anyhow!(
                "smoke test failed for {label}: unable to execute downloaded binary: {e}"
            ));
        }
    };
    if !out.status.success() {
        let _ = fs::remove_file(staged_path);
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "smoke test failed for {label} (exit {:?}): {}",
            out.status.code(),
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn validate_archive_entry_path(entry: &str) -> Result<()> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        bail!("refusing desktop assets archive with absolute path: {trimmed}");
    }
    let path = Path::new(trimmed);
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("refusing desktop assets archive with unsafe path: {trimmed}");
            }
            _ => {}
        }
    }
    Ok(())
}

fn verify_no_symlinks_recursive(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            bail!(
                "refusing desktop assets archive containing symlink: {}",
                path.display()
            );
        }
        if meta.is_dir() {
            verify_no_symlinks_recursive(&path)?;
        }
    }
    Ok(())
}

fn extract_and_install_desktop_assets(
    archive_path: &Path,
    asset_name: &str,
    dest_dir: &Path,
    backup_dir: &Path,
) -> Result<()> {
    let parent = dest_dir.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "invalid desktop assets destination path: {}",
            dest_dir.display()
        )
    })?;
    fs::create_dir_all(parent)?;

    let stage_root = parent.join(format!(
        ".modesty-desktop-stage-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&stage_root)?;

    let res: Result<()> = (|| {
        let lower = asset_name.to_ascii_lowercase();
        let is_tar_gz = lower.ends_with(".tar.gz") || lower.ends_with(".tgz");
        if is_tar_gz {
            // Inspect archive entries BEFORE extracting to block path traversal.
            let list_out = StdCommand::new("tar")
                .arg("-tzf")
                .arg(archive_path)
                .output()
                .context("failed to inspect desktop assets tar.gz (is `tar` installed?)")?;
            if !list_out.status.success() {
                bail!(
                    "failed listing desktop assets archive: {}",
                    String::from_utf8_lossy(&list_out.stderr).trim()
                );
            }
            for line in String::from_utf8_lossy(&list_out.stdout).lines() {
                validate_archive_entry_path(line)?;
            }
            let ext_out = StdCommand::new("tar")
                .arg("-xzf")
                .arg(archive_path)
                .arg("-C")
                .arg(&stage_root)
                .output()
                .context("failed to extract desktop assets tar.gz")?;
            if !ext_out.status.success() {
                bail!(
                    "failed extracting desktop assets archive: {}",
                    String::from_utf8_lossy(&ext_out.stderr).trim()
                );
            }
        } else if lower.ends_with(".zip") {
            let ext_out = StdCommand::new("tar")
                .arg("-xf")
                .arg(archive_path)
                .arg("-C")
                .arg(&stage_root)
                .output()
                .context("failed to extract desktop assets zip")?;
            if !ext_out.status.success() {
                bail!(
                    "failed extracting desktop assets zip: {}",
                    String::from_utf8_lossy(&ext_out.stderr).trim()
                );
            }
        } else {
            bail!("unsupported desktop assets archive format: {asset_name}");
        }

        verify_no_symlinks_recursive(&stage_root)?;

        // Support archive roots containing either `renderer/index.html` or `desktop/renderer/index.html`.
        let extracted_root = if stage_root.join("renderer/index.html").is_file() {
            stage_root.clone()
        } else if stage_root.join("desktop/renderer/index.html").is_file() {
            stage_root.join("desktop")
        } else {
            bail!(
                "desktop assets archive {asset_name} is missing renderer/index.html — aborting install"
            );
        };

        let had_existing = dest_dir.exists();
        if had_existing {
            if backup_dir.exists() {
                fs::remove_dir_all(backup_dir).with_context(|| {
                    format!(
                        "failed clearing previous desktop backup {}",
                        backup_dir.display()
                    )
                })?;
            }
            fs::rename(dest_dir, backup_dir).with_context(|| {
                format!(
                    "failed backing up {} -> {}",
                    dest_dir.display(),
                    backup_dir.display()
                )
            })?;
        }

        if let Err(e) = fs::rename(&extracted_root, dest_dir) {
            if had_existing && backup_dir.exists() {
                let _ = fs::rename(backup_dir, dest_dir);
            }
            return Err(e).context("failed swapping desktop UI assets into place (rolled back)");
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&stage_root);
    res
}

fn default_desktop_binary_path(dest_bin: &Path) -> PathBuf {
    let bin_name = if cfg!(windows) {
        "modesty-desktop.exe"
    } else {
        "modesty-desktop"
    };
    dest_bin
        .parent()
        .map(|p| p.join(bin_name))
        .unwrap_or_else(|| PathBuf::from(bin_name))
}

fn default_desktop_assets_dir() -> PathBuf {
    if let Ok(env_data) = std::env::var("MODESTY_DATA_DIR") {
        let trimmed = env_data.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("desktop");
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".modesty")
        .join("desktop")
}

/// Make sure the update can be written before anything is downloaded.
fn check_writable(dir: &Path, staged_path: &Path, check: &GithubReleaseCheck) -> Result<()> {
    match fs::File::create(staged_path) {
        Ok(_) => {
            let _ = fs::remove_file(staged_path);
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => bail!(
            "Modesty may not change the files in {}. Install {} the way this copy was installed: {}",
            dir.display(),
            check.tag_name,
            check.html_url
        ),
        Err(err) => Err(err).with_context(|| format!("cannot write into {}", dir.display())),
    }
}

/// Download, SHA-256 verify (when checksum is available), `--version` smoke-test, and atomically
/// install the `modesty` CLI/TUI binary AND (when enabled & present) the `modesty-desktop` native
/// GUI binary + desktop frontend assets described by `check`.
pub async fn install_github_release(
    check: &GithubReleaseCheck,
    opts: GithubInstallOptions,
    progress: Option<UnboundedSender<UpdateProgressEvent>>,
) -> Result<GithubInstallResult> {
    let emit = |ev: UpdateProgressEvent| {
        if let Some(tx) = &progress {
            let _ = tx.send(ev);
        }
    };

    if !opts.force && !check.update_available {
        bail!(
            "Already up to date (v{} >= {}). Pass force to reinstall.",
            check.current_version,
            check.tag_name
        );
    }

    let asset = check.asset.as_ref().ok_or_else(|| {
        let avail = if check.available_assets.is_empty() {
            "none".to_string()
        } else {
            check.available_assets.join(", ")
        };
        anyhow::anyhow!(
            "Release {} has no prebuilt binary for {}-{} (available assets: {})",
            check.tag_name,
            check.target_os,
            check.target_arch,
            avail
        )
    })?;

    let dest_bin = match opts.dest_path {
        Some(p) => p,
        None => std::env::current_exe().context("cannot determine current executable path")?,
    };
    if let Some(refusal) = InstallKind::of(&dest_bin).refusal(check) {
        bail!(refusal);
    }
    let parent = dest_bin.parent().ok_or_else(|| {
        anyhow::anyhow!("invalid destination binary path: {}", dest_bin.display())
    })?;
    fs::create_dir_all(parent)?;

    let staged_path = parent.join(format!(
        ".modesty-gh-update-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    check_writable(parent, &staged_path, check)?;

    let client = build_github_http_client()?;

    // 1. CLI / TUI / server binary
    let (actual_sha, matched_expected) = download_and_verify_asset(
        &client,
        asset,
        check.checksum_asset_url.as_deref(),
        &staged_path,
        opts.token.as_deref(),
        opts.allow_insecure_localhost,
        progress.as_ref(),
    )
    .await?;

    let installed_version_output = if !opts.skip_smoke {
        emit(UpdateProgressEvent::SmokeTesting);
        smoke_test_binary(&staged_path, &asset.name).await?
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&staged_path, fs::Permissions::from_mode(0o755));
        }
        format!("modesty {}", check.latest_version)
    };

    emit(UpdateProgressEvent::Installing {
        dest_path: dest_bin.clone(),
    });
    let backup_path = PathBuf::from(format!("{}.prev", dest_bin.display()));
    install_staged_binary(&staged_path, &dest_bin, &backup_path)?;

    // 2. Desktop GUI binary + frontend assets (when enabled & published in the release)
    let mut desktop_binary: Option<DesktopBinaryInstallResult> = None;
    let mut desktop_assets: Option<DesktopAssetsInstallResult> = None;
    let mut desktop_note: Option<String> = None;

    if opts.include_desktop {
        let mut missing_parts: Vec<&str> = Vec::new();

        if let Some(d_asset) = check.desktop_binary_asset.as_ref() {
            let desktop_dest = opts
                .desktop_dest_path
                .clone()
                .unwrap_or_else(|| default_desktop_binary_path(&dest_bin));
            let d_parent = desktop_dest.parent().ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid destination desktop binary path: {}",
                    desktop_dest.display()
                )
            })?;
            fs::create_dir_all(d_parent)?;
            let d_staged = d_parent.join(format!(
                ".modesty-desktop-update-{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));

            let (d_sha, d_verified) = download_and_verify_asset(
                &client,
                d_asset,
                check.desktop_checksum_asset_url.as_deref(),
                &d_staged,
                opts.token.as_deref(),
                opts.allow_insecure_localhost,
                progress.as_ref(),
            )
            .await?;

            let d_ver_out = if !opts.skip_smoke {
                emit(UpdateProgressEvent::SmokeTesting);
                smoke_test_binary(&d_staged, &d_asset.name).await?
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&d_staged, fs::Permissions::from_mode(0o755));
                }
                format!("modesty-desktop {}", check.latest_version)
            };

            emit(UpdateProgressEvent::Installing {
                dest_path: desktop_dest.clone(),
            });
            let d_backup = PathBuf::from(format!("{}.prev", desktop_dest.display()));
            install_staged_binary(&d_staged, &desktop_dest, &d_backup)?;

            desktop_binary = Some(DesktopBinaryInstallResult {
                asset_name: d_asset.name.clone(),
                installed_version_output: d_ver_out,
                sha256: d_sha,
                verified_against_release: d_verified,
                dest_path: desktop_dest,
                backup_path: d_backup,
            });
        } else {
            missing_parts.push("desktop binary");
        }

        if let Some(a_asset) = check.desktop_assets_archive.as_ref() {
            let assets_dest = opts
                .desktop_assets_dir
                .clone()
                .unwrap_or_else(default_desktop_assets_dir);
            let a_parent = assets_dest.parent().ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid desktop assets directory: {}",
                    assets_dest.display()
                )
            })?;
            fs::create_dir_all(a_parent)?;
            let a_staged = a_parent.join(format!(
                ".modesty-desktop-assets-{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));

            let (a_sha, a_verified) = download_and_verify_asset(
                &client,
                a_asset,
                check.desktop_assets_checksum_url.as_deref(),
                &a_staged,
                opts.token.as_deref(),
                opts.allow_insecure_localhost,
                progress.as_ref(),
            )
            .await?;

            emit(UpdateProgressEvent::Installing {
                dest_path: assets_dest.clone(),
            });
            let a_backup = PathBuf::from(format!("{}.prev", assets_dest.display()));
            let a_staged_clone = a_staged.clone();
            let a_name = a_asset.name.clone();
            let a_dest_clone = assets_dest.clone();
            let a_backup_clone = a_backup.clone();
            let extract_res = tokio::task::spawn_blocking(move || {
                extract_and_install_desktop_assets(
                    &a_staged_clone,
                    &a_name,
                    &a_dest_clone,
                    &a_backup_clone,
                )
            })
            .await
            .context("desktop assets extraction task failed")?;
            let _ = fs::remove_file(&a_staged);
            extract_res?;

            desktop_assets = Some(DesktopAssetsInstallResult {
                asset_name: a_asset.name.clone(),
                sha256: a_sha,
                verified_against_release: a_verified,
                dest_dir: assets_dest,
                backup_dir: a_backup,
            });
        } else {
            missing_parts.push("desktop UI assets");
        }

        if !missing_parts.is_empty() {
            desktop_note = Some(format!(
                "{} not included in release {}",
                missing_parts.join(" & "),
                check.tag_name
            ));
        }
    } else {
        desktop_note = Some("desktop GUI update skipped (--no-desktop)".to_string());
    }

    let result = GithubInstallResult {
        repo: check.repo.clone(),
        tag_name: check.tag_name.clone(),
        previous_version: check.current_version.clone(),
        installed_version: check.latest_version.clone(),
        installed_version_output,
        asset_name: asset.name.clone(),
        sha256: actual_sha,
        verified_against_release: matched_expected,
        dest_path: dest_bin,
        backup_path,
        desktop_binary,
        desktop_assets,
        desktop_note,
    };
    emit(UpdateProgressEvent::Completed(Box::new(result.clone())));
    Ok(result)
}

/// Answers `/releases/latest` with the first release and the list with all of them.
#[cfg(test)]
pub(crate) async fn serve_releases(releases: serde_json::Value) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let body = if String::from_utf8_lossy(&buf[..n]).contains("/releases/latest") {
                releases[0].to_string()
            } else {
                releases.to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    base_url
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[cfg(unix)]
    use tokio::net::TcpListener;

    #[test]
    fn validates_github_repo_slugs() {
        assert_eq!(
            validate_github_repo("lEWFkRAD/modesty").unwrap(),
            "lEWFkRAD/modesty"
        );
        assert_eq!(
            validate_github_repo("https://github.com/lEWFkRAD/modesty.git").unwrap(),
            "lEWFkRAD/modesty"
        );
        assert!(validate_github_repo("").is_err());
        assert!(validate_github_repo("modesty").is_err());
        assert!(validate_github_repo("../etc/passwd").is_err());
        assert!(validate_github_repo("a/b/c").is_err());
        assert!(validate_github_repo("owner/repo?foo=1").is_err());
    }

    #[test]
    fn matches_platform_assets_for_all_targets_and_desktop() {
        let assets = vec![
            GithubApiAsset {
                name: "modesty-Linux-X64".into(),
                browser_download_url: "https://example.com/linux".into(),
                size: 100,
                digest: Some(
                    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        .into(),
                ),
            },
            GithubApiAsset {
                name: "modesty-desktop-Linux-X64".into(),
                browser_download_url: "https://example.com/desktop-linux".into(),
                size: 80,
                digest: None,
            },
            GithubApiAsset {
                name: "modesty-desktop-assets.tar.gz".into(),
                browser_download_url: "https://example.com/desktop-assets.tar.gz".into(),
                size: 40,
                digest: None,
            },
            GithubApiAsset {
                name: "modesty-macOS-ARM64".into(),
                browser_download_url: "https://example.com/macos".into(),
                size: 100,
                digest: None,
            },
            GithubApiAsset {
                name: "modesty-desktop-macOS-ARM64".into(),
                browser_download_url: "https://example.com/desktop-macos".into(),
                size: 80,
                digest: None,
            },
            GithubApiAsset {
                name: "modesty-Windows-X64.exe".into(),
                browser_download_url: "https://example.com/win".into(),
                size: 100,
                digest: None,
            },
            GithubApiAsset {
                name: "modesty-desktop-Windows-X64.exe".into(),
                browser_download_url: "https://example.com/desktop-win".into(),
                size: 80,
                digest: None,
            },
        ];

        assert_eq!(
            select_matching_asset(&assets, "linux", "x86_64")
                .unwrap()
                .name,
            "modesty-Linux-X64"
        );
        assert_eq!(
            select_matching_desktop_binary(&assets, "linux", "x86_64")
                .unwrap()
                .name,
            "modesty-desktop-Linux-X64"
        );
        assert_eq!(
            select_matching_desktop_assets(&assets).unwrap().name,
            "modesty-desktop-assets.tar.gz"
        );
        assert_eq!(
            select_matching_desktop_binary(&assets, "macos", "aarch64")
                .unwrap()
                .name,
            "modesty-desktop-macOS-ARM64"
        );
        assert_eq!(
            select_matching_desktop_binary(&assets, "windows", "x86_64")
                .unwrap()
                .name,
            "modesty-desktop-Windows-X64.exe"
        );
        assert!(select_matching_asset(&assets, "freebsd", "x86_64").is_none());
    }

    #[test]
    fn parses_sha256_checksum_files() {
        let h1 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let h2 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let sums = format!("{h1}  modesty-Linux-X64\n{h2} *dist/modesty-macOS-ARM64\n");
        assert_eq!(
            parse_sha256_from_checksum_text(&sums, "modesty-Linux-X64").as_deref(),
            Some(h1)
        );
        assert_eq!(
            parse_sha256_from_checksum_text(&sums, "modesty-macOS-ARM64").as_deref(),
            Some(h2)
        );
        assert_eq!(
            parse_sha256_from_checksum_text(h1, "modesty-Linux-X64").as_deref(),
            Some(h1)
        );
        assert!(parse_sha256_from_checksum_text(&sums, "modesty-Windows-X64.exe").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_that_belongs_to_somebody_else_is_named_before_any_download() {
        use std::os::unix::fs::PermissionsExt;
        let base = serve_releases(serde_json::json!([{
            "tag_name": "v9.0.0", "draft": false, "prerelease": false,
            "assets": [{ "name": "modesty-Linux-X64", "size": 1,
                "browser_download_url": "http://127.0.0.1:9/modesty-Linux-X64" }]
        }]))
        .await;
        let check =
            check_github_release_for_target("o/r", "1.0.0", "linux", "x86_64", None, Some(&base))
                .await
                .unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        if fs::File::create(dir.path().join("probe")).is_ok() {
            return; // An administrator may write everywhere.
        }
        let err = install_github_release(
            &check,
            GithubInstallOptions {
                dest_path: Some(dir.path().join("modesty")),
                allow_insecure_localhost: true,
                ..GithubInstallOptions::default()
            },
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.starts_with("Modesty may not change the files in"),
            "{err}"
        );
        assert!(err.contains("v9.0.0"), "{err}");
    }

    #[test]
    fn archive_path_validator_blocks_traversal() {
        assert!(validate_archive_entry_path("renderer/index.html").is_ok());
        assert!(validate_archive_entry_path("desktop/widget/widget.js").is_ok());
        assert!(validate_archive_entry_path("../etc/passwd").is_err());
        assert!(validate_archive_entry_path("renderer/../../evil").is_err());
        assert!(validate_archive_entry_path("/etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn end_to_end_check_download_verify_smoke_and_atomic_swap_with_desktop() {
        let payload: Vec<u8> = b"#!/bin/sh\necho 'modesty 0.2.0'\n".to_vec();
        let payload_sha = crate::updates::sha256_bytes(&payload);
        let desktop_payload: Vec<u8> = b"#!/bin/sh\necho 'modesty-desktop 0.2.0'\n".to_vec();
        let desktop_sha = crate::updates::sha256_bytes(&desktop_payload);

        // Build a real tar.gz desktop UI bundle containing renderer/index.html
        let tar_src = tempfile::tempdir().unwrap();
        fs::create_dir_all(tar_src.path().join("desktop/renderer")).unwrap();
        fs::write(
            tar_src.path().join("desktop/renderer/index.html"),
            b"<html>v0.2.0</html>",
        )
        .unwrap();
        let tar_out = tar_src.path().join("modesty-desktop-assets.tar.gz");
        let tar_status = StdCommand::new("tar")
            .arg("-czf")
            .arg(&tar_out)
            .arg("-C")
            .arg(tar_src.path())
            .arg("desktop")
            .status()
            .unwrap();
        assert!(tar_status.success());
        let assets_bytes = fs::read(&tar_out).unwrap();
        let assets_sha = crate::updates::sha256_bytes(&assets_bytes);

        let asset_name = github_asset_candidates(std::env::consts::OS, std::env::consts::ARCH)
            .first()
            .copied()
            .unwrap_or("modesty-Linux-X64")
            .to_string();
        let desktop_name =
            github_desktop_binary_candidates(std::env::consts::OS, std::env::consts::ARCH)
                .first()
                .copied()
                .unwrap_or("modesty-desktop-Linux-X64")
                .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let asset_name_srv = asset_name.clone();
        let desktop_name_srv = desktop_name.clone();
        let payload_srv = payload.clone();
        let desktop_srv = desktop_payload.clone();
        let assets_srv = assets_bytes.clone();
        let sha_srv = payload_sha.clone();
        let desktop_sha_srv = desktop_sha.clone();
        let assets_sha_srv = assets_sha.clone();
        let base_srv = base_url.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.contains("/releases/latest") {
                    let body = serde_json::json!({
                        "tag_name": "v0.2.0",
                        "name": "Modesty v0.2.0",
                        "body": "## Changes\n- Added TUI + Desktop GUI GitHub self-updater",
                        "html_url": "https://github.com/lEWFkRAD/modesty/releases/tag/v0.2.0",
                        "published_at": "2026-12-13T12:00:00Z",
                        "draft": false,
                        "prerelease": false,
                        "assets": [
                            {
                                "name": asset_name_srv,
                                "browser_download_url": format!("{base_srv}/dl/cli"),
                                "size": payload_srv.len(),
                                "digest": format!("sha256:{sha_srv}")
                            },
                            {
                                "name": desktop_name_srv,
                                "browser_download_url": format!("{base_srv}/dl/desktop"),
                                "size": desktop_srv.len(),
                                "digest": format!("sha256:{desktop_sha_srv}")
                            },
                            {
                                "name": "modesty-desktop-assets.tar.gz",
                                "browser_download_url": format!("{base_srv}/dl/assets"),
                                "size": assets_srv.len(),
                                "digest": format!("sha256:{assets_sha_srv}")
                            }
                        ]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if first_line.contains("/dl/cli") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_srv.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&payload_srv).await;
                } else if first_line.contains("/dl/desktop") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        desktop_srv.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&desktop_srv).await;
                } else if first_line.contains("/dl/assets") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        assets_srv.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&assets_srv).await;
                }
            }
        });

        let check = check_github_release("lEWFkRAD/modesty", "0.1.0", None, Some(&base_url))
            .await
            .unwrap();
        assert!(check.update_available);
        assert_eq!(check.tag_name, "v0.2.0");
        assert_eq!(check.asset.as_ref().unwrap().name, asset_name);
        assert_eq!(
            check.desktop_binary_asset.as_ref().unwrap().name,
            desktop_name
        );
        assert_eq!(
            check.desktop_assets_archive.as_ref().unwrap().name,
            "modesty-desktop-assets.tar.gz"
        );

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modesty");
        let desktop_dest = dir.path().join("modesty-desktop");
        let assets_dest = dir.path().join("desktop");
        fs::write(&dest, b"old-binary-bytes").unwrap();
        fs::write(&desktop_dest, b"old-desktop-bytes").unwrap();
        fs::create_dir_all(assets_dest.join("renderer")).unwrap();
        fs::write(assets_dest.join("renderer/index.html"), b"<html>old</html>").unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let installed = install_github_release(
            &check,
            GithubInstallOptions {
                dest_path: Some(dest.clone()),
                include_desktop: true,
                desktop_dest_path: Some(desktop_dest.clone()),
                desktop_assets_dir: Some(assets_dest.clone()),
                force: false,
                skip_smoke: false,
                token: None,
                allow_insecure_localhost: true,
            },
            Some(tx),
        )
        .await
        .unwrap();

        assert_eq!(installed.tag_name, "v0.2.0");
        assert_eq!(installed.installed_version_output, "modesty 0.2.0");
        assert!(installed.verified_against_release);
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert_eq!(
            fs::read(&installed.backup_path).unwrap(),
            b"old-binary-bytes"
        );

        let d_res = installed.desktop_binary.as_ref().unwrap();
        assert_eq!(d_res.installed_version_output, "modesty-desktop 0.2.0");
        assert!(d_res.verified_against_release);
        assert_eq!(fs::read(&desktop_dest).unwrap(), desktop_payload);
        assert_eq!(fs::read(&d_res.backup_path).unwrap(), b"old-desktop-bytes");

        let a_res = installed.desktop_assets.as_ref().unwrap();
        assert!(a_res.verified_against_release);
        assert_eq!(
            fs::read(assets_dest.join("renderer/index.html")).unwrap(),
            b"<html>v0.2.0</html>"
        );
        assert_eq!(
            fs::read(a_res.backup_dir.join("renderer/index.html")).unwrap(),
            b"<html>old</html>"
        );
        assert!(installed.desktop_note.is_none());

        let mut saw_completed = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, UpdateProgressEvent::Completed(_)) {
                saw_completed = true;
            }
        }
        assert!(saw_completed);
        srv.abort();
    }

    #[tokio::test]
    async fn an_upload_that_is_not_a_version_is_no_update_and_hides_none() {
        let upload = serde_json::json!({
            "tag_name": "windows-installer-2026-12-30", "draft": false, "prerelease": false,
            "assets": []
        });
        let base = serve_releases(serde_json::json!([upload])).await;
        let check = check_github_release("lEWFkRAD/modesty", "1.0.0", None, Some(&base))
            .await
            .unwrap();
        assert!(!check.update_available);

        let base = serve_releases(serde_json::json!([
            upload,
            { "tag_name": "v1.1.0-rc1", "draft": false, "prerelease": true, "assets": [] },
            { "tag_name": "v1.0.1", "draft": false, "prerelease": false, "assets": [] }
        ]))
        .await;
        let check = check_github_release("lEWFkRAD/modesty", "1.0.0", None, Some(&base))
            .await
            .unwrap();
        assert!(check.update_available);
        assert_eq!(check.tag_name, "v1.0.1");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sha256_mismatch_aborts_without_modifying_binary() {
        let payload: Vec<u8> = b"#!/bin/sh\necho 'modesty 0.2.0'\n".to_vec();
        let bad_sha = "0".repeat(64);
        let asset_name = github_asset_candidates(std::env::consts::OS, std::env::consts::ARCH)
            .first()
            .copied()
            .unwrap_or("modesty-Linux-X64")
            .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let payload_srv = payload.clone();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_srv.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&payload_srv).await;
            }
        });

        let check = GithubReleaseCheck {
            repo: "lEWFkRAD/modesty".into(),
            current_version: "0.1.0".into(),
            latest_version: "0.2.0".into(),
            tag_name: "v0.2.0".into(),
            release_name: "Modesty v0.2.0".into(),
            html_url: "https://github.com/lEWFkRAD/modesty/releases/tag/v0.2.0".into(),
            published_at: "2026-12-13T12:00:00Z".into(),
            prerelease: false,
            release_notes: String::new(),
            update_available: true,
            target_os: std::env::consts::OS.into(),
            target_arch: std::env::consts::ARCH.into(),
            asset: Some(GithubReleaseAsset {
                name: asset_name.clone(),
                download_url: format!("{base_url}/dl/{asset_name}"),
                size: payload.len() as u64,
                sha256: Some(bad_sha),
            }),
            checksum_asset_url: None,
            desktop_binary_asset: None,
            desktop_checksum_asset_url: None,
            desktop_assets_archive: None,
            desktop_assets_checksum_url: None,
            available_assets: vec![asset_name],
        };

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modesty");
        fs::write(&dest, b"original-good-binary").unwrap();

        let err = install_github_release(
            &check,
            GithubInstallOptions {
                dest_path: Some(dest.clone()),
                include_desktop: true,
                desktop_dest_path: None,
                desktop_assets_dir: None,
                force: false,
                skip_smoke: false,
                token: None,
                allow_insecure_localhost: true,
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));
        assert_eq!(fs::read(&dest).unwrap(), b"original-good-binary");
        srv.abort();
    }
}
