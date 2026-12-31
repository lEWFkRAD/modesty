//! `modesty update` subcommand: check, install (SHA-256 verified + rollback), publish, status.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use futures_util::StreamExt;
use modesty_core::update_notice::InstallKind;
use modesty_core::{
    check_github_release, current_server_platform, evaluate_update_check,
    generate_and_write_signing_key_file, install_github_release, install_staged_binary,
    load_manifest, load_manifest_verified, normalize_channel, publish_release,
    resolve_github_token, sign_manifest_file, verify_manifest_signature_with_verifying_keys,
    verify_required_sha256_file, GithubInstallOptions, ManifestVerifyMode, ModestyConfig,
    PublishReleaseInput, UpdateCheckRequest, UpdateCheckResponse, UpdateVerifyingKey,
    UpdatesManifest, MANIFEST_SIGNING_ALG, PINNED_RELEASE_KEYS,
};
use serde_json::json;

#[derive(Debug, Clone, Subcommand)]
pub enum UpdateAction {
    /// Check the gateway/relay update feed (or GitHub Releases) for a newer release
    Check {
        /// Check GitHub Releases directly instead of the local/self-hosted gateway feed
        #[arg(long)]
        github: bool,
        /// GitHub repository in owner/repo format (defaults to lEWFkRAD/modesty or MODESTY_GITHUB_REPO)
        #[arg(long)]
        repo: Option<String>,
        /// Gateway or relay base URL (defaults to updates_feed_url or http://<bind_addr>)
        #[arg(long)]
        url: Option<String>,
        /// Target platform (default: host server platform, e.g. server-linux-x86_64)
        #[arg(long)]
        platform: Option<String>,
        /// Override current version to test against the feed
        #[arg(long)]
        current_version: Option<String>,
        /// Optional numeric build code (e.g. Android versionCode)
        #[arg(long)]
        current_code: Option<u64>,
        /// Release channel: stable or canary
        #[arg(long)]
        channel: Option<String>,
        /// Allow unsigned local/dev manifests (debug/test builds only; rejected in release builds)
        #[arg(long)]
        allow_unsigned_dev: bool,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Download, SHA-256 verify, smoke-test, and atomically install the latest Modesty binary
    Install {
        /// Pull the latest prebuilt binary directly from GitHub Releases
        #[arg(long)]
        github: bool,
        /// GitHub repository in owner/repo format (defaults to lEWFkRAD/modesty or MODESTY_GITHUB_REPO)
        #[arg(long)]
        repo: Option<String>,
        /// Gateway or relay base URL (defaults to updates_feed_url or http://<bind_addr>)
        #[arg(long)]
        url: Option<String>,
        /// Release channel: stable or canary
        #[arg(long)]
        channel: Option<String>,
        /// Target platform override (default: current host OS/arch)
        #[arg(long)]
        platform: Option<String>,
        /// Destination binary path (defaults to the currently running executable)
        #[arg(long)]
        dest: Option<PathBuf>,
        /// Re-install even if already on the latest version
        #[arg(long)]
        force: bool,
        /// Skip running `--version` smoke check on the downloaded binary before swap
        #[arg(long)]
        skip_smoke: bool,
        /// Skip updating the Desktop GUI (`modesty-desktop` + desktop UI assets) when using --github
        #[arg(long)]
        no_desktop: bool,
        /// Allow unsigned local/dev manifests (debug/test builds only; rejected in release builds)
        #[arg(long)]
        allow_unsigned_dev: bool,
    },
    /// Generate an offline P-256 release signing keypair (writes 0600 PKCS#8 PEM private key)
    Keygen {
        /// Output path for the PKCS#8 PEM private signing key
        #[arg(long)]
        out: PathBuf,
        /// Optional key identifier override (defaults to k1_<hash> derived from public key)
        #[arg(long)]
        key_id: Option<String>,
        /// Emit machine-readable JSON (never includes the private key)
        #[arg(long)]
        json: bool,
    },
    /// Sign <updates_dir>/manifest.json with a P-256 PKCS#8 PEM release signing key
    SignManifest {
        /// Path to the PKCS#8 PEM private signing key
        #[arg(long)]
        key: PathBuf,
        /// Optional key identifier override (must match pinned key_id)
        #[arg(long)]
        key_id: Option<String>,
        /// Override local updates directory (defaults to config updates_dir / <data_dir>/updates)
        #[arg(long)]
        updates_dir: Option<PathBuf>,
        /// Explicit path to manifest.json (overrides --updates-dir)
        #[arg(long)]
        manifest: Option<PathBuf>,
    },
    /// Stage a release artifact (binary, APK, desktop archive, or TestFlight URL) into the update feed
    Publish {
        /// Platform identifier (e.g. android, ios, desktop, desktop-windows-x86_64, server-linux-x86_64)
        #[arg(long)]
        platform: String,
        /// Version string (e.g. 0.6.6 or 0.2.0)
        #[arg(long)]
        version: String,
        /// Optional monotonic build code (e.g. Android versionCode or iOS CFBundleVersion)
        #[arg(long)]
        version_code: Option<u64>,
        /// Release channel: stable or canary
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Local path to the release artifact (.apk, binary, .zip, etc.)
        #[arg(long)]
        file: Option<PathBuf>,
        /// External install URL (e.g. TestFlight link for iOS)
        #[arg(long)]
        install_url: Option<String>,
        /// Release notes shown to users in the update banner and Settings
        #[arg(long, default_value = "")]
        notes: String,
        /// Mark this update as mandatory / strongly recommended
        #[arg(long)]
        mandatory: bool,
        /// Override local updates directory (defaults to config updates_dir / <data_dir>/updates)
        #[arg(long)]
        updates_dir: Option<PathBuf>,
        /// Upload directly to a remote Modesty gateway URL instead of writing local disk
        #[arg(long)]
        upload_url: Option<String>,
    },
    /// Show installed Modesty version, update feed configuration, and locally published releases
    Status {
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

fn load_gateway_token(cfg: &ModestyConfig) -> Option<String> {
    cfg.load_gateway_token()
}

fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(format!("modesty-cli/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build HTTP client")
}

fn resolve_feed_base(cfg: &ModestyConfig, explicit: Option<&str>) -> Option<String> {
    if let Some(u) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(u.trim_end_matches('/').to_string());
    }
    if let Some(u) = cfg.resolved_updates_feed_url() {
        return Some(u);
    }
    let bind = cfg.bind_addr.trim();
    if !bind.is_empty() {
        let host = if bind.starts_with("http://") || bind.starts_with("https://") {
            bind.to_string()
        } else {
            format!("http://{bind}")
        };
        return Some(host.trim_end_matches('/').to_string());
    }
    None
}

#[derive(Debug, Clone)]
struct RemoteManifestResponse {
    server_version: Option<String>,
    upstream_feed_url: Option<String>,
    manifest: UpdatesManifest,
}

impl RemoteManifestResponse {
    fn from_json_value(value: serde_json::Value) -> Result<Self> {
        let server_version = value
            .get("server_version")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let upstream_feed_url = value
            .get("upstream_feed_url")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let manifest: UpdatesManifest = serde_json::from_value(value)?;
        Ok(Self {
            server_version,
            upstream_feed_url,
            manifest,
        })
    }
}

enum RemoteCheckError {
    Unreachable(anyhow::Error),
    Verification(anyhow::Error),
}

impl From<RemoteCheckError> for anyhow::Error {
    fn from(value: RemoteCheckError) -> Self {
        match value {
            RemoteCheckError::Unreachable(e) | RemoteCheckError::Verification(e) => e,
        }
    }
}

pub(crate) fn resolve_verify_mode(allow_unsigned_dev: bool) -> Result<ManifestVerifyMode> {
    #[cfg(debug_assertions)]
    {
        if allow_unsigned_dev {
            return Ok(ManifestVerifyMode::AllowUnsignedDev);
        }
        Ok(ManifestVerifyMode::Strict)
    }
    #[cfg(not(debug_assertions))]
    {
        if allow_unsigned_dev {
            bail!("--allow-unsigned-dev is disabled in release builds");
        }
        Ok(ManifestVerifyMode::Strict)
    }
}

fn pinned_verifying_keys() -> Vec<UpdateVerifyingKey<'static>> {
    PINNED_RELEASE_KEYS
        .iter()
        .map(|k| UpdateVerifyingKey {
            key_id: k.key_id,
            compressed_pk_b64url: k.compressed_pk_b64url,
            active: k.active,
        })
        .collect()
}

fn resolve_manifest_download_prefix(
    endpoint_prefix: &str,
    upstream_feed_url: Option<&str>,
) -> String {
    if let Some(feed) = upstream_feed_url.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = feed.trim_end_matches('/');
        if clean.contains("relay.") {
            return format!("{clean}/v1/updates/download");
        }
        return format!("{clean}/api/updates/download");
    }
    format!("{endpoint_prefix}/download")
}

async fn fetch_remote_check_with_keys(
    client: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    req: &UpdateCheckRequest,
    keys: &[UpdateVerifyingKey<'_>],
    verify_mode: ManifestVerifyMode,
) -> std::result::Result<(UpdateCheckResponse, String), RemoteCheckError> {
    let trimmed = base_url.trim_end_matches('/');
    let mut last_err = None;
    for prefix in ["/api/updates", "/v1/updates"] {
        let manifest_url = format!("{trimmed}{prefix}/manifest");
        let mut builder = client.get(&manifest_url);
        if let Some(tok) = token {
            builder = builder.bearer_auth(tok);
        }
        match builder.send().await {
            Ok(resp) if resp.status().is_success() => {
                let raw_json: serde_json::Value = resp.json().await.map_err(|e| {
                    RemoteCheckError::Verification(anyhow::anyhow!(
                        "invalid JSON manifest response from {manifest_url}: {e}"
                    ))
                })?;
                let parsed = RemoteManifestResponse::from_json_value(raw_json).map_err(|e| {
                    RemoteCheckError::Verification(anyhow::anyhow!(
                        "invalid manifest payload from {manifest_url}: {e}"
                    ))
                })?;
                verify_manifest_signature_with_verifying_keys(&parsed.manifest, keys, verify_mode)
                    .map_err(|e| {
                        RemoteCheckError::Verification(anyhow::anyhow!(
                            "update manifest signature verification failed for {manifest_url}: {e}"
                        ))
                    })?;
                let download_prefix =
                    resolve_manifest_download_prefix(prefix, parsed.upstream_feed_url.as_deref());
                let server_version = parsed
                    .server_version
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(env!("CARGO_PKG_VERSION"));
                let evaluated =
                    evaluate_update_check(&parsed.manifest, req, &download_prefix, server_version);
                return Ok((evaluated, trimmed.to_string()));
            }
            Ok(resp) => {
                last_err = Some(anyhow::anyhow!(
                    "update manifest at {manifest_url} returned HTTP {}",
                    resp.status()
                ));
            }
            Err(e) => {
                last_err = Some(anyhow::anyhow!("failed reaching {manifest_url}: {e}"));
            }
        }
    }
    Err(RemoteCheckError::Unreachable(last_err.unwrap_or_else(
        || anyhow::anyhow!("update feed unreachable"),
    )))
}

async fn fetch_remote_check(
    client: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    req: &UpdateCheckRequest,
    verify_mode: ManifestVerifyMode,
) -> std::result::Result<(UpdateCheckResponse, String), RemoteCheckError> {
    let keys = pinned_verifying_keys();
    fetch_remote_check_with_keys(client, base_url, token, req, &keys, verify_mode).await
}

/// Options controlling a GitHub release update/install invocation.
pub struct GithubUpdateCliOpts {
    pub repo_override: Option<String>,
    pub dest: Option<PathBuf>,
    pub force: bool,
    pub check_only: bool,
    pub skip_smoke: bool,
    pub include_desktop: bool,
    pub as_json: bool,
}

pub async fn run_github_update_cli(cfg: &ModestyConfig, opts: GithubUpdateCliOpts) -> Result<()> {
    let GithubUpdateCliOpts {
        repo_override,
        dest,
        force,
        check_only,
        skip_smoke,
        include_desktop,
        as_json,
    } = opts;
    let repo = repo_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| cfg.resolved_github_repo());
    let token = resolve_github_token(None);
    let check =
        check_github_release(&repo, env!("CARGO_PKG_VERSION"), token.as_deref(), None).await?;

    let other_way = InstallKind::at(dest.as_deref()).refusal(&check);

    if check_only {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&check)?);
            return Ok(());
        }
        if check.update_available {
            println!(
                "Update available from github.com/{}: v{} -> {}",
                check.repo, check.current_version, check.tag_name
            );
        } else {
            println!(
                "Up to date with github.com/{} (v{} / latest {})",
                check.repo, check.current_version, check.tag_name
            );
        }
        if let Some(asset) = &check.asset {
            println!(
                "CLI/TUI Asset: {} ({:.1} MB)",
                asset.name,
                asset.size as f64 / (1024.0 * 1024.0)
            );
            if let Some(sha) = &asset.sha256 {
                println!("SHA-256      : {sha}");
            }
        } else {
            println!(
                "CLI/TUI Asset: none for {}-{}",
                check.target_os, check.target_arch
            );
        }
        match (
            check.desktop_binary_asset.as_ref(),
            check.desktop_assets_archive.as_ref(),
        ) {
            (Some(b), Some(a)) => {
                println!(
                    "Desktop GUI  : {} ({:.1} MB) + {} ({:.1} MB)",
                    b.name,
                    b.size as f64 / (1024.0 * 1024.0),
                    a.name,
                    a.size as f64 / (1024.0 * 1024.0)
                );
            }
            (Some(b), None) => {
                println!(
                    "Desktop GUI  : {} ({:.1} MB)",
                    b.name,
                    b.size as f64 / (1024.0 * 1024.0)
                );
            }
            (None, Some(a)) => {
                println!(
                    "Desktop GUI  : {} ({:.1} MB)",
                    a.name,
                    a.size as f64 / (1024.0 * 1024.0)
                );
            }
            (None, None) => {
                println!("Desktop GUI  : not included in {}", check.tag_name);
            }
        }
        println!("Release URL  : {}", check.html_url);
        if let Some(other_way) = other_way.filter(|_| check.update_available) {
            println!("{other_way}");
        }
        return Ok(());
    }

    if !force && !check.update_available {
        println!(
            "Already up to date with github.com/{} (v{} == {}). Pass --force to reinstall.",
            check.repo, check.current_version, check.tag_name
        );
        return Ok(());
    }
    if let Some(other_way) = other_way {
        bail!(other_way);
    }

    println!(
        "Pulling Modesty {} from github.com/{} ({})…",
        check.tag_name,
        check.repo,
        check
            .asset
            .as_ref()
            .map(|a| a.name.as_str())
            .unwrap_or("binary")
    );
    let desktop_assets_dir = ModestyConfig::expand_path(&cfg.data_dir).join("desktop");
    let installed = install_github_release(
        &check,
        GithubInstallOptions {
            dest_path: dest,
            include_desktop,
            desktop_dest_path: None,
            desktop_assets_dir: Some(desktop_assets_dir),
            force,
            skip_smoke,
            token,
            allow_insecure_localhost: false,
        },
        None,
    )
    .await?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&installed)?);
        return Ok(());
    }

    let sha_note = if installed.verified_against_release {
        format!("SHA-256 verified ({})", installed.sha256)
    } else {
        format!("SHA-256 ({})", installed.sha256)
    };
    println!(
        "Updated {} to {} ({}) · {}",
        installed.dest_path.display(),
        installed.tag_name,
        installed.installed_version_output,
        sha_note
    );
    println!("Backup saved at {}", installed.backup_path.display());
    if let Some(db) = &installed.desktop_binary {
        println!(
            "Updated Desktop GUI {} ({}) — backup at {}",
            db.dest_path.display(),
            db.installed_version_output,
            db.backup_path.display()
        );
    }
    if let Some(da) = &installed.desktop_assets {
        println!(
            "Updated Desktop UI assets {} — backup at {}",
            da.dest_dir.display(),
            da.backup_dir.display()
        );
    }
    if let Some(note) = &installed.desktop_note {
        println!("Desktop GUI: {note}");
    }
    Ok(())
}

pub async fn run_update_cmd(cfg: &ModestyConfig, action: UpdateAction) -> Result<()> {
    match action {
        UpdateAction::Status { json: as_json } => {
            let updates_dir = cfg.resolved_updates_dir();
            let manifest = load_manifest(&updates_dir).unwrap_or_default();
            let exe = std::env::current_exe()
                .ok()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<unknown>".to_string());
            let feed_url = cfg.resolved_updates_feed_url();
            let github_repo = cfg.resolved_github_repo();
            let channel = cfg.resolved_update_channel();
            let target = current_server_platform();

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "platform": target,
                        "executable": exe,
                        "channel": channel,
                        "github_repo": github_repo,
                        "updates_dir": updates_dir,
                        "updates_feed_url": feed_url,
                        "published_releases": manifest.releases,
                    }))?
                );
            } else {
                println!("Modesty version : {}", env!("CARGO_PKG_VERSION"));
                println!("Host target     : {target}");
                println!("Executable      : {exe}");
                println!("Channel         : {channel}");
                println!("GitHub repo     : {github_repo}");
                println!("Updates dir     : {}", updates_dir.display());
                println!(
                    "Upstream feed   : {}",
                    feed_url.as_deref().unwrap_or("(local gateway)")
                );
                if manifest.releases.is_empty() {
                    println!("Local releases  : none published yet");
                } else {
                    println!("Local releases  : {}", manifest.releases.len());
                    for r in &manifest.releases {
                        let code = r
                            .version_code
                            .map(|c| format!(" (build {c})"))
                            .unwrap_or_default();
                        let kind = r
                            .filename
                            .as_deref()
                            .or(r.install_url.as_deref())
                            .unwrap_or("-");
                        println!(
                            "  - {:<24} {:<7} v{}{:<12} {}",
                            r.platform, r.channel, r.version, code, kind
                        );
                    }
                }
            }
            Ok(())
        }

        UpdateAction::Check {
            github,
            repo,
            url,
            platform,
            current_version,
            current_code,
            channel,
            allow_unsigned_dev,
            json: as_json,
        } => {
            let verify_mode = resolve_verify_mode(allow_unsigned_dev)?;
            if github || repo.is_some() {
                return run_github_update_cli(
                    cfg,
                    GithubUpdateCliOpts {
                        repo_override: repo,
                        dest: None,
                        force: false,
                        check_only: true,
                        skip_smoke: false,
                        include_desktop: true,
                        as_json,
                    },
                )
                .await;
            }
            let target = platform.unwrap_or_else(current_server_platform);
            let cur_ver = current_version.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
            let ch = normalize_channel(channel.as_deref().or(Some(&cfg.resolved_update_channel())));
            let req = UpdateCheckRequest {
                platform: target,
                current_version: cur_ver,
                current_code,
                channel: Some(ch),
            };

            let token = load_gateway_token(cfg);
            let client = build_http_client()?;
            let resp = if let Some(base) = resolve_feed_base(cfg, url.as_deref()) {
                match fetch_remote_check(&client, &base, token.as_deref(), &req, verify_mode).await
                {
                    Ok((r, _)) => r,
                    Err(RemoteCheckError::Verification(err)) => return Err(err),
                    Err(RemoteCheckError::Unreachable(remote_err)) => {
                        if url.is_some() {
                            return Err(remote_err);
                        }
                        let manifest =
                            load_manifest_verified(&cfg.resolved_updates_dir(), verify_mode)?;
                        evaluate_update_check(
                            &manifest,
                            &req,
                            "/api/updates/download",
                            env!("CARGO_PKG_VERSION"),
                        )
                    }
                }
            } else {
                let manifest = load_manifest_verified(&cfg.resolved_updates_dir(), verify_mode)?;
                evaluate_update_check(
                    &manifest,
                    &req,
                    "/api/updates/download",
                    env!("CARGO_PKG_VERSION"),
                )
            };

            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
                return Ok(());
            }

            if resp.update_available {
                if let Some(latest) = &resp.latest {
                    println!(
                        "Update available for {} ({}): v{} -> v{}",
                        resp.platform, resp.channel, resp.current_version, latest.version
                    );
                    if !latest.release_notes.is_empty() {
                        println!("Release notes: {}", latest.release_notes);
                    }
                    if let Some(sha) = &latest.sha256 {
                        println!("SHA-256      : {sha}");
                    }
                    if let Some(dl) = &latest.download_path {
                        println!("Download     : {dl}");
                    } else if let Some(iu) = &latest.install_url {
                        println!("Install URL  : {iu}");
                    }
                }
            } else {
                println!(
                    "Up to date ({} / {} @ v{})",
                    resp.platform, resp.channel, resp.current_version
                );
            }
            Ok(())
        }

        UpdateAction::Install {
            github,
            repo,
            url,
            channel,
            platform,
            dest,
            force,
            skip_smoke,
            no_desktop,
            allow_unsigned_dev,
        } => {
            let verify_mode = resolve_verify_mode(allow_unsigned_dev)?;
            if github || repo.is_some() {
                return run_github_update_cli(
                    cfg,
                    GithubUpdateCliOpts {
                        repo_override: repo,
                        dest,
                        force,
                        check_only: false,
                        skip_smoke,
                        include_desktop: !no_desktop,
                        as_json: false,
                    },
                )
                .await;
            }
            let target = platform.unwrap_or_else(current_server_platform);
            let ch = normalize_channel(channel.as_deref().or(Some(&cfg.resolved_update_channel())));
            let req = UpdateCheckRequest {
                platform: target,
                current_version: env!("CARGO_PKG_VERSION").to_string(),
                current_code: None,
                channel: Some(ch),
            };
            let base = resolve_feed_base(cfg, url.as_deref()).ok_or_else(|| {
                anyhow::anyhow!(
                    "no update feed URL configured (pass --url or set updates_feed_url)"
                )
            })?;
            let token = load_gateway_token(cfg);
            let client = build_http_client()?;

            let (resp, resolved_base) =
                fetch_remote_check(&client, &base, token.as_deref(), &req, verify_mode)
                    .await
                    .map_err(anyhow::Error::from)?;
            let latest = resp
                .latest
                .ok_or_else(|| anyhow::anyhow!("no release published for {}", resp.platform))?;
            if !force && !resp.update_available {
                println!(
                    "Already up to date ({} @ v{}). Pass --force to reinstall.",
                    resp.platform, resp.current_version
                );
                return Ok(());
            }

            let dl_path = latest.download_path.as_deref().ok_or_else(|| {
                anyhow::anyhow!("release v{} has no downloadable binary", latest.version)
            })?;
            let expected_sha = latest
                .sha256
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "release v{} is missing required sha256 digest for binary download",
                        latest.version
                    )
                })?;
            let dl_url = if dl_path.starts_with("http://") || dl_path.starts_with("https://") {
                dl_path.to_string()
            } else {
                format!("{resolved_base}{dl_path}")
            };

            let dest_bin = match dest {
                Some(p) => p,
                None => {
                    std::env::current_exe().context("cannot determine current executable path")?
                }
            };
            let parent = dest_bin
                .parent()
                .ok_or_else(|| anyhow::anyhow!("invalid destination binary path"))?;
            fs::create_dir_all(parent)?;

            let staged_path = parent.join(format!(
                ".modesty-update-{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));

            println!("Downloading v{} from {} ...", latest.version, dl_url);
            let mut req_builder = client.get(&dl_url);
            if let Some(tok) = token.as_deref() {
                req_builder = req_builder.bearer_auth(tok);
            }
            let http_resp = req_builder
                .send()
                .await
                .context("failed to download update binary")?
                .error_for_status()
                .context("update download returned error status")?;

            let mut out_file = fs::File::create(&staged_path)?;
            let mut stream = http_resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let bytes = chunk.context("error reading update stream")?;
                out_file.write_all(&bytes)?;
            }
            out_file.sync_all()?;
            drop(out_file);

            if let Err(err) = verify_required_sha256_file(&staged_path, Some(expected_sha)) {
                let _ = fs::remove_file(&staged_path);
                return Err(err);
            }
            println!("Verified SHA-256 ({expected_sha})");

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&staged_path, fs::Permissions::from_mode(0o755))?;
            }

            if !skip_smoke {
                let out = StdCommand::new(&staged_path)
                    .arg("--version")
                    .output()
                    .context("smoke test failed: unable to execute downloaded binary")?;
                if !out.status.success() {
                    let _ = fs::remove_file(&staged_path);
                    bail!(
                        "smoke test failed for downloaded binary (exit {:?})",
                        out.status.code()
                    );
                }
            }

            let backup_path = PathBuf::from(format!("{}.prev", dest_bin.display()));
            install_staged_binary(&staged_path, &dest_bin, &backup_path)?;
            println!(
                "Updated {} to v{} (backup at {}). Restart `modesty serve` to activate.",
                dest_bin.display(),
                latest.version,
                backup_path.display()
            );
            Ok(())
        }

        UpdateAction::Keygen { out, key_id, json } => {
            let (resolved_key_id, compressed_pk_b64url) =
                generate_and_write_signing_key_file(&out, key_id.as_deref())
                    .map_err(|e| anyhow::anyhow!("failed to generate update signing key: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "signing_alg": MANIFEST_SIGNING_ALG,
                        "key_id": resolved_key_id,
                        "compressed_pk_b64url": compressed_pk_b64url,
                        "private_key_path": out,
                    }))?
                );
            } else {
                println!("Generated P-256 release signing key (0600 PKCS#8 PEM)");
                println!("Key ID               : {resolved_key_id}");
                println!("Compressed PK (b64u) : {compressed_pk_b64url}");
                println!("Private key saved to : {}", out.display());
            }
            Ok(())
        }

        UpdateAction::SignManifest {
            key,
            key_id,
            updates_dir,
            manifest,
        } => {
            let manifest_path = manifest.unwrap_or_else(|| {
                updates_dir
                    .unwrap_or_else(|| cfg.resolved_updates_dir())
                    .join("manifest.json")
            });
            let (resolved_key_id, compressed_pk_b64url) =
                sign_manifest_file(&manifest_path, &key, key_id.as_deref())?;
            println!(
                "Signed {} ({}) with key_id={} (pk={})",
                manifest_path.display(),
                MANIFEST_SIGNING_ALG,
                resolved_key_id,
                compressed_pk_b64url
            );
            Ok(())
        }

        UpdateAction::Publish {
            platform,
            version,
            version_code,
            channel,
            file,
            install_url,
            notes,
            mandatory,
            updates_dir,
            upload_url,
        } => {
            let published_by = std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .ok();
            if let Some(remote_base) = upload_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let client = build_http_client()?;
                let token = load_gateway_token(cfg);
                let trimmed = remote_base.trim_end_matches('/');
                if let Some(src_file) = file {
                    let fname = src_file
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| anyhow::anyhow!("invalid artifact filename"))?;
                    let body = fs::read(&src_file)
                        .with_context(|| format!("failed reading {}", src_file.display()))?;
                    let mut builder = client
                        .put(format!(
                            "{trimmed}/api/updates/upload/{platform}/{version}/{fname}"
                        ))
                        .query(&[
                            ("channel", channel.as_str()),
                            ("notes", notes.as_str()),
                            ("mandatory", if mandatory { "true" } else { "false" }),
                        ])
                        .body(body);
                    if let Some(vc) = version_code {
                        builder = builder.query(&[("version_code", vc.to_string())]);
                    }
                    if let Some(pb) = published_by.as_deref() {
                        builder = builder.query(&[("published_by", pb)]);
                    }
                    if let Some(tok) = token.as_deref() {
                        builder = builder.bearer_auth(tok);
                    }
                    let resp = builder.send().await?.error_for_status()?;
                    let json_val: serde_json::Value = resp.json().await?;
                    println!("{}", serde_json::to_string_pretty(&json_val)?);
                } else {
                    let mut builder =
                        client
                            .post(format!("{trimmed}/api/updates/publish"))
                            .json(&json!({
                                "platform": platform,
                                "version": version,
                                "version_code": version_code,
                                "channel": channel,
                                "install_url": install_url,
                                "release_notes": notes,
                                "published_by": published_by,
                                "mandatory": mandatory,
                            }));
                    if let Some(tok) = token.as_deref() {
                        builder = builder.bearer_auth(tok);
                    }
                    let resp = builder.send().await?.error_for_status()?;
                    let json_val: serde_json::Value = resp.json().await?;
                    println!("{}", serde_json::to_string_pretty(&json_val)?);
                }
                return Ok(());
            }

            let target_dir = updates_dir.unwrap_or_else(|| cfg.resolved_updates_dir());
            let artifact = publish_release(
                &target_dir,
                PublishReleaseInput {
                    platform,
                    channel,
                    version,
                    version_code,
                    source_file: file,
                    raw_bytes: None,
                    install_url,
                    release_notes: notes,
                    published_by,
                    mandatory,
                },
            )?;
            println!(
                "Published {} ({}) v{} to {}",
                artifact.platform,
                artifact.channel,
                artifact.version,
                target_dir.display()
            );
            if let Some(sha) = &artifact.sha256 {
                println!("SHA-256: {sha} ({} bytes)", artifact.bytes.unwrap_or(0));
            }
            if let Some(url) = &artifact.install_url {
                println!("Install URL: {url}");
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_staged_binary_backs_up_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modesty");
        let staged = dir.path().join("modesty.staged");
        let backup = dir.path().join("modesty.prev");

        fs::write(&dest, b"old-bin").unwrap();
        fs::write(&staged, b"new-bin").unwrap();

        install_staged_binary(&staged, &dest, &backup).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new-bin");
        assert_eq!(fs::read(&backup).unwrap(), b"old-bin");
        assert!(!staged.exists());
    }

    #[test]
    fn resolve_verify_mode_respects_build_profile() {
        assert_eq!(
            resolve_verify_mode(false).unwrap(),
            ManifestVerifyMode::Strict
        );
        #[cfg(debug_assertions)]
        assert_eq!(
            resolve_verify_mode(true).unwrap(),
            ManifestVerifyMode::AllowUnsignedDev
        );
        #[cfg(not(debug_assertions))]
        assert!(resolve_verify_mode(true).is_err());
    }

    async fn spawn_mock_manifest_server(
        expected_path: &'static str,
        body: serde_json::Value,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = body.to_string();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let body_str = payload.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    let resp = if path == expected_path {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body_str.len(),
                            body_str
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn remote_manifest_response_and_upstream_prefix_verification() {
        use modesty_core::{generate_update_signing_key, sign_manifest_with_pem, ReleaseArtifact};

        let gen = generate_update_signing_key(Some("cli-test-k1")).unwrap();
        let mut signed_manifest = UpdatesManifest {
            schema_version: 1,
            updated_at: "2026-12-23T01:00:00Z".to_string(),
            signing_alg: None,
            key_id: None,
            signature: None,
            releases: vec![ReleaseArtifact {
                platform: "server-linux-x86_64".to_string(),
                channel: "stable".to_string(),
                version: "9.9.9".to_string(),
                version_code: None,
                filename: Some("modesty-linux".to_string()),
                sha256: Some("a".repeat(64)),
                bytes: Some(42),
                install_url: None,
                release_notes: "Signed release".to_string(),
                published_at: "2026-12-23T01:00:00Z".to_string(),
                published_by: Some("ci".to_string()),
                mandatory: false,
            }],
        };
        let (kid, pk_b64) =
            sign_manifest_with_pem(&mut signed_manifest, &gen.pkcs8_pem, Some("cli-test-k1"))
                .unwrap();

        let gw_body = json!({
            "ok": true,
            "server_version": "0.2.0",
            "channel": "stable",
            "upstream_feed_url": "https://relay.onyxisystems.com/",
            "schema_version": signed_manifest.schema_version,
            "updated_at": signed_manifest.updated_at,
            "signing_alg": signed_manifest.signing_alg,
            "key_id": signed_manifest.key_id,
            "signature": signed_manifest.signature,
            "releases": signed_manifest.releases,
        });
        let relay_body = json!({
            "ok": true,
            "server_version": "0.3.0",
            "schema_version": signed_manifest.schema_version,
            "updated_at": signed_manifest.updated_at,
            "signing_alg": signed_manifest.signing_alg,
            "key_id": signed_manifest.key_id,
            "signature": signed_manifest.signature,
            "releases": signed_manifest.releases,
        });
        let mut tampered = signed_manifest.clone();
        tampered.releases[0].sha256 = Some("b".repeat(64));
        let tampered_body = json!({
            "ok": true,
            "server_version": "0.2.0",
            "schema_version": tampered.schema_version,
            "updated_at": tampered.updated_at,
            "signing_alg": tampered.signing_alg,
            "key_id": tampered.key_id,
            "signature": tampered.signature,
            "releases": tampered.releases,
        });

        let (gw_addr, gw_srv) = spawn_mock_manifest_server("/api/updates/manifest", gw_body).await;
        let (relay_addr, relay_srv) =
            spawn_mock_manifest_server("/v1/updates/manifest", relay_body).await;
        let (bad_addr, bad_srv) =
            spawn_mock_manifest_server("/api/updates/manifest", tampered_body).await;

        let client = build_http_client().unwrap();
        let req = UpdateCheckRequest {
            platform: "server-linux-x86_64".to_string(),
            current_version: "0.1.0".to_string(),
            current_code: None,
            channel: Some("stable".to_string()),
        };
        let keys = [UpdateVerifyingKey {
            key_id: &kid,
            compressed_pk_b64url: &pk_b64,
            active: true,
        }];

        let (gw_resp, _) = fetch_remote_check_with_keys(
            &client,
            &format!("http://{gw_addr}"),
            None,
            &req,
            &keys,
            ManifestVerifyMode::Strict,
        )
        .await
        .unwrap_or_else(|e| panic!("gateway check failed: {}", anyhow::Error::from(e)));
        assert!(gw_resp.update_available);
        assert_eq!(
            gw_resp.latest.unwrap().download_path.as_deref(),
            Some("https://relay.onyxisystems.com/v1/updates/download/server-linux-x86_64/9.9.9/modesty-linux")
        );

        let (relay_resp, _) = fetch_remote_check_with_keys(
            &client,
            &format!("http://{relay_addr}"),
            None,
            &req,
            &keys,
            ManifestVerifyMode::Strict,
        )
        .await
        .unwrap_or_else(|e| panic!("relay check failed: {}", anyhow::Error::from(e)));
        assert!(relay_resp.update_available);
        assert_eq!(
            relay_resp.latest.unwrap().download_path.as_deref(),
            Some("/v1/updates/download/server-linux-x86_64/9.9.9/modesty-linux")
        );

        // Tampered signature must fail in Strict and (in debug builds) AllowUnsignedDev
        let bad_strict = fetch_remote_check_with_keys(
            &client,
            &format!("http://{bad_addr}"),
            None,
            &req,
            &keys,
            ManifestVerifyMode::Strict,
        )
        .await;
        assert!(matches!(bad_strict, Err(RemoteCheckError::Verification(_))));

        #[cfg(debug_assertions)]
        {
            let bad_res = fetch_remote_check_with_keys(
                &client,
                &format!("http://{bad_addr}"),
                None,
                &req,
                &keys,
                ManifestVerifyMode::AllowUnsignedDev,
            )
            .await;
            assert!(matches!(bad_res, Err(RemoteCheckError::Verification(_))));
        }

        gw_srv.abort();
        relay_srv.abort();
        bad_srv.abort();
    }

    #[tokio::test]
    async fn cli_keygen_and_sign_manifest_commands_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let updates_dir = data_dir.join("updates");
        let key_path = dir.path().join("keys").join("release.pem");

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            ..Default::default()
        };

        run_update_cmd(
            &cfg,
            UpdateAction::Keygen {
                out: key_path.clone(),
                key_id: Some("onyx-cli-k1".to_string()),
                json: true,
            },
        )
        .await
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        publish_release(
            &updates_dir,
            PublishReleaseInput {
                platform: "server-linux-x86_64".to_string(),
                channel: "stable".to_string(),
                version: "0.8.0".to_string(),
                version_code: None,
                source_file: None,
                raw_bytes: Some(("modesty".to_string(), b"cli-binary".to_vec())),
                install_url: None,
                release_notes: "CLI signed release".to_string(),
                published_by: Some("test".to_string()),
                mandatory: false,
            },
        )
        .unwrap();

        run_update_cmd(
            &cfg,
            UpdateAction::SignManifest {
                key: key_path.clone(),
                key_id: Some("onyx-cli-k1".to_string()),
                updates_dir: Some(updates_dir.clone()),
                manifest: None,
            },
        )
        .await
        .unwrap();

        let signed = load_manifest(&updates_dir).unwrap();
        assert_eq!(signed.signing_alg.as_deref(), Some(MANIFEST_SIGNING_ALG));
        assert_eq!(signed.key_id.as_deref(), Some("onyx-cli-k1"));
        assert!(signed.signature.is_some());
    }
}
