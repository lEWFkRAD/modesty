//! `modesty update` subcommand: check, install (SHA-256 verified + rollback), publish, status.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use futures_util::StreamExt;
use modesty_core::{
    check_github_release, current_server_platform, evaluate_update_check, install_github_release,
    install_staged_binary, load_manifest, normalize_channel, publish_release, resolve_github_token,
    verify_sha256_file, GithubInstallOptions, ModestyConfig, PublishReleaseInput,
    UpdateCheckRequest, UpdateCheckResponse,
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

async fn fetch_remote_check(
    client: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    req: &UpdateCheckRequest,
) -> Result<(UpdateCheckResponse, String)> {
    let trimmed = base_url.trim_end_matches('/');
    let mut last_err = None;
    for prefix in ["/api/updates/check", "/v1/updates/check"] {
        let mut builder = client.get(format!("{trimmed}{prefix}")).query(&[
            ("platform", req.platform.as_str()),
            ("current_version", req.current_version.as_str()),
        ]);
        if let Some(code) = req.current_code {
            builder = builder.query(&[("current_code", code.to_string())]);
        }
        if let Some(ch) = req.channel.as_deref() {
            builder = builder.query(&[("channel", ch)]);
        }
        if let Some(tok) = token {
            builder = builder.bearer_auth(tok);
        }
        match builder.send().await {
            Ok(resp) if resp.status().is_success() => {
                let parsed: UpdateCheckResponse = resp
                    .json()
                    .await
                    .context("invalid JSON response from update feed")?;
                return Ok((parsed, trimmed.to_string()));
            }
            Ok(resp) => {
                last_err = Some(anyhow::anyhow!(
                    "update check at {trimmed}{prefix} returned HTTP {}",
                    resp.status()
                ));
            }
            Err(e) => {
                last_err = Some(anyhow::anyhow!("failed reaching {trimmed}{prefix}: {e}"));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("update feed unreachable")))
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
        return Ok(());
    }

    if !force && !check.update_available {
        println!(
            "Already up to date with github.com/{} (v{} == {}). Pass --force to reinstall.",
            check.repo, check.current_version, check.tag_name
        );
        return Ok(());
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
            json: as_json,
        } => {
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
                match fetch_remote_check(&client, &base, token.as_deref(), &req).await {
                    Ok((r, _)) => r,
                    Err(remote_err) => {
                        if url.is_some() {
                            return Err(remote_err);
                        }
                        let manifest = load_manifest(&cfg.resolved_updates_dir())?;
                        evaluate_update_check(
                            &manifest,
                            &req,
                            "/api/updates/download",
                            env!("CARGO_PKG_VERSION"),
                        )
                    }
                }
            } else {
                let manifest = load_manifest(&cfg.resolved_updates_dir())?;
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
        } => {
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
                fetch_remote_check(&client, &base, token.as_deref(), &req).await?;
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

            if let Some(expected_sha) = latest.sha256.as_deref() {
                if !verify_sha256_file(&staged_path, expected_sha)? {
                    let _ = fs::remove_file(&staged_path);
                    bail!("SHA-256 mismatch for downloaded update (aborting before install)");
                }
                println!("Verified SHA-256 ({expected_sha})");
            }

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
}
