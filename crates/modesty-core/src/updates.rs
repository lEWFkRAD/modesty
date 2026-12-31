//! Self-hosted Modesty release manifest, SHA-256 verification, and update checks.
//!
//! Used by `modesty serve` (`/api/updates/*`), `modesty update` CLI, and client apps
//! (Desktop, Android, iOS) to discover, verify, and install updates without requiring
//! external app stores or toolchains on end-user devices.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use modesty_peer::updates::{
    canonical_manifest_signing_bytes, derive_key_id, generate_and_write_signing_key_file,
    generate_update_signing_key, is_newer_version, normalize_channel, parse_semver_loose,
    platform_candidates, sign_manifest_from_key_file, sign_manifest_with_pem,
    verify_manifest_signature, verify_manifest_signature_with_keys,
    verify_manifest_signature_with_verifying_keys, GeneratedUpdateSigningKey, ManifestVerifyMode,
    PinnedUpdateKey, ReleaseArtifact, UpdateVerifyingKey, UpdatesManifest, DEFAULT_UPDATE_CHANNEL,
    MANIFEST_SIGNING_ALG, MANIFEST_SIGNING_DOMAIN, PINNED_RELEASE_KEYS, UPDATES_SCHEMA_VERSION,
};

/// Parameters supplied by a client checking for updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckRequest {
    pub platform: String,
    pub current_version: String,
    #[serde(default)]
    pub current_code: Option<u64>,
    #[serde(default)]
    pub channel: Option<String>,
}

/// Release payload returned inside an `UpdateCheckResponse`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatestReleaseInfo {
    pub platform: String,
    pub channel: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Relative gateway download path, e.g. `/api/updates/download/android/0.6.6/modesty.apk`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_path: Option<String>,
    /// External install URL (e.g. TestFlight) when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    pub release_notes: String,
    pub published_at: String,
    pub mandatory: bool,
}

/// Response returned by `GET /api/updates/check` and `GET /v1/updates/check`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResponse {
    pub ok: bool,
    pub platform: String,
    pub channel: String,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_code: Option<u64>,
    pub update_available: bool,
    pub server_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<LatestReleaseInfo>,
}

/// Request used by `publish_release` to stage a local file, raw bytes, or URL-only release.
#[derive(Debug, Clone)]
pub struct PublishReleaseInput {
    pub platform: String,
    pub channel: String,
    pub version: String,
    pub version_code: Option<u64>,
    pub source_file: Option<PathBuf>,
    pub raw_bytes: Option<(String, Vec<u8>)>,
    pub install_url: Option<String>,
    pub release_notes: String,
    pub published_by: Option<String>,
    pub mandatory: bool,
}

/// Validate a path segment (platform, version, or filename) against path traversal.
pub fn validate_segment(raw: &str) -> Result<String> {
    modesty_peer::updates::validate_segment_opt(raw)
        .ok_or_else(|| anyhow::anyhow!("invalid update path segment: {}", raw.trim()))
}

/// Normalize and validate a platform identifier.
pub fn normalize_platform(raw: &str) -> Result<String> {
    let lower = raw.trim().to_ascii_lowercase();
    validate_segment(&lower)
}

/// Current host target identifier for the `modesty` server/CLI binary.
pub fn current_server_platform() -> String {
    format!("server-{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Current host target identifier for the Modesty desktop app.
pub fn current_desktop_platform() -> String {
    format!(
        "desktop-{}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// Compute lowercase hex SHA-256 and byte length of a file by streaming in 64 KiB chunks.
pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path)
        .with_context(|| format!("failed to open file for SHA-256: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

/// Compute lowercase hex SHA-256 of an in-memory byte slice.
pub fn sha256_bytes(data: &[u8]) -> String {
    modesty_peer::sha256_hex(data)
}

/// Verify a file's SHA-256 digest matches `expected_hex` (case-insensitive).
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> Result<bool> {
    let (actual, _) = sha256_file(path)?;
    Ok(actual.eq_ignore_ascii_case(expected_hex.trim()))
}

/// Require a non-empty 64-char SHA-256 hex digest and verify `path` matches it.
pub fn verify_required_sha256_file(path: &Path, expected_hex: Option<&str>) -> Result<String> {
    let expected = expected_hex
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("missing required sha256 digest for downloaded binary"))?;
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid expected sha256 digest format");
    }
    let (actual, _) = sha256_file(path)?;
    if !actual.eq_ignore_ascii_case(expected) {
        bail!("SHA-256 mismatch for downloaded update (expected {expected}, got {actual})");
    }
    Ok(actual)
}

/// Verify an `UpdatesManifest` against `PINNED_RELEASE_KEYS` under `mode`.
pub fn verify_manifest_for_client(
    manifest: &UpdatesManifest,
    mode: ManifestVerifyMode,
) -> Result<()> {
    verify_manifest_signature(manifest, mode)
        .map_err(|e| anyhow::anyhow!("update manifest signature verification failed: {e}"))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Load `<updates_dir>/manifest.json`, returning an empty manifest if none exists yet.
pub fn load_manifest(updates_dir: &Path) -> Result<UpdatesManifest> {
    let path = updates_dir.join("manifest.json");
    if !path.exists() {
        return Ok(UpdatesManifest::default());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read updates manifest: {}", path.display()))?;
    let manifest: UpdatesManifest = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON in updates manifest: {}", path.display()))?;
    Ok(manifest)
}

/// Load `<updates_dir>/manifest.json` and enforce signature verification per `mode`.
///
/// Missing `manifest.json` fails closed under `ManifestVerifyMode::Strict` and returns an
/// empty default manifest only under `AllowUnsignedDev` in debug builds.
pub fn load_manifest_verified(
    updates_dir: &Path,
    mode: ManifestVerifyMode,
) -> Result<UpdatesManifest> {
    let path = updates_dir.join("manifest.json");
    if !path.exists() {
        if mode.allows_unsigned() {
            return Ok(UpdatesManifest::default());
        }
        bail!("updates manifest not found: {}", path.display());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read updates manifest: {}", path.display()))?;
    let manifest: UpdatesManifest = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON in updates manifest: {}", path.display()))?;
    verify_manifest_for_client(&manifest, mode)?;
    Ok(manifest)
}

fn write_manifest_atomic(path: &Path, manifest: &UpdatesManifest) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("manifest.json");
    let tmp = parent.join(format!("{file_name}.tmp.{}", uuid::Uuid::new_v4().simple()));
    let payload = serde_json::to_string_pretty(manifest)?;
    fs::write(&tmp, payload)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Atomically write `<updates_dir>/manifest.json`.
pub fn save_manifest(updates_dir: &Path, manifest: &UpdatesManifest) -> Result<()> {
    write_manifest_atomic(&updates_dir.join("manifest.json"), manifest)
}

/// Sign `manifest_path` in place using a PKCS#8 PEM private key at `key_path`,
/// self-verify, and write the signed manifest atomically. Returns `(key_id, compressed_pk_b64url)`.
pub fn sign_manifest_file(
    manifest_path: &Path,
    key_path: &Path,
    key_id_override: Option<&str>,
) -> Result<(String, String)> {
    if !manifest_path.is_file() {
        bail!("updates manifest not found: {}", manifest_path.display());
    }
    let raw = fs::read_to_string(manifest_path).with_context(|| {
        format!(
            "failed to read updates manifest: {}",
            manifest_path.display()
        )
    })?;
    let mut manifest: UpdatesManifest = serde_json::from_str(&raw).with_context(|| {
        format!(
            "invalid JSON in updates manifest: {}",
            manifest_path.display()
        )
    })?;
    let (key_id, pk_b64) = sign_manifest_from_key_file(&mut manifest, key_path, key_id_override)
        .map_err(|e| anyhow::anyhow!("failed to sign updates manifest: {e}"))?;
    write_manifest_atomic(manifest_path, &manifest)?;
    Ok((key_id, pk_b64))
}

/// Stage a release artifact (from file, raw bytes, or install URL) and update `manifest.json`.
pub fn publish_release(updates_dir: &Path, input: PublishReleaseInput) -> Result<ReleaseArtifact> {
    let platform = normalize_platform(&input.platform)?;
    let channel = normalize_channel(Some(&input.channel));
    let version = validate_segment(&input.version)?;

    let (filename, sha256, bytes) = if let Some(src) = input.source_file {
        if !src.is_file() {
            bail!("release artifact not found: {}", src.display());
        }
        let fname = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow::anyhow!("artifact has invalid filename"))?;
        let fname = validate_segment(fname)?;
        let dest_dir = updates_dir.join("releases").join(&platform).join(&version);
        fs::create_dir_all(&dest_dir)?;
        let dest_path = dest_dir.join(&fname);
        let tmp_path = dest_dir.join(format!("{fname}.tmp.{}", uuid::Uuid::new_v4().simple()));
        fs::copy(&src, &tmp_path).with_context(|| {
            format!(
                "failed to copy artifact {} -> {}",
                src.display(),
                tmp_path.display()
            )
        })?;
        let (digest, size) = sha256_file(&tmp_path)?;
        fs::rename(&tmp_path, &dest_path)?;
        (Some(fname), Some(digest), Some(size))
    } else if let Some((raw_fname, data)) = input.raw_bytes {
        let fname = validate_segment(&raw_fname)?;
        let dest_dir = updates_dir.join("releases").join(&platform).join(&version);
        fs::create_dir_all(&dest_dir)?;
        let dest_path = dest_dir.join(&fname);
        let tmp_path = dest_dir.join(format!("{fname}.tmp.{}", uuid::Uuid::new_v4().simple()));
        let mut f = File::create(&tmp_path)?;
        f.write_all(&data)?;
        f.sync_all()?;
        let digest = sha256_bytes(&data);
        let size = data.len() as u64;
        fs::rename(&tmp_path, &dest_path)?;
        (Some(fname), Some(digest), Some(size))
    } else if input
        .install_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty())
    {
        (None, None, None)
    } else {
        bail!("publish requires either an artifact file/bytes or an --install-url");
    };

    let artifact = ReleaseArtifact {
        platform: platform.clone(),
        channel: channel.clone(),
        version,
        version_code: input.version_code,
        filename,
        sha256,
        bytes,
        install_url: input
            .install_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        release_notes: input.release_notes.trim().to_string(),
        published_at: Utc::now().to_rfc3339(),
        published_by: input.published_by,
        mandatory: input.mandatory,
    };

    let mut manifest = load_manifest(updates_dir)?;
    manifest.schema_version = UPDATES_SCHEMA_VERSION;
    manifest.updated_at = Utc::now().to_rfc3339();
    // Clear any stale signature metadata when mutating releases/updated_at until re-signed.
    manifest.signing_alg = None;
    manifest.key_id = None;
    manifest.signature = None;
    manifest
        .releases
        .retain(|r| !(r.platform == platform && r.channel == channel));
    manifest.releases.push(artifact.clone());
    manifest
        .releases
        .sort_by(|a, b| a.platform.cmp(&b.platform).then(a.channel.cmp(&b.channel)));
    save_manifest(updates_dir, &manifest)?;

    Ok(artifact)
}

/// Find the best matching release in `manifest` for `(platform, channel)`.
///
/// Exact platform matches take priority over generic fallbacks (e.g. `desktop-windows-x86_64`
/// beats `desktop`). If `channel == "canary"` has no entry, falls back to `"stable"`.
pub fn find_matching_release<'a>(
    manifest: &'a UpdatesManifest,
    platform: &str,
    channel: &str,
) -> Option<&'a ReleaseArtifact> {
    let candidates = platform_candidates(platform);
    let channels: Vec<&str> = if channel == "canary" {
        vec!["canary", "stable"]
    } else {
        vec!["stable"]
    };
    for cand in &candidates {
        for ch in &channels {
            if let Some(rel) = manifest.releases.iter().find(|r| {
                r.platform.eq_ignore_ascii_case(cand) && r.channel.eq_ignore_ascii_case(ch)
            }) {
                return Some(rel);
            }
        }
    }
    None
}

/// Evaluate an update check request against `manifest`.
pub fn evaluate_update_check(
    manifest: &UpdatesManifest,
    req: &UpdateCheckRequest,
    download_prefix: &str,
    server_version: &str,
) -> UpdateCheckResponse {
    let channel = normalize_channel(req.channel.as_deref());
    let platform = req.platform.trim().to_ascii_lowercase();
    let matched = find_matching_release(manifest, &platform, &channel);

    let (update_available, latest) = match matched {
        Some(rel) => {
            let newer = is_newer_version(
                &req.current_version,
                req.current_code,
                &rel.version,
                rel.version_code,
            );
            let download_path = rel.filename.as_ref().map(|fname| {
                format!(
                    "{}/{}/{}/{}",
                    download_prefix.trim_end_matches('/'),
                    rel.platform,
                    rel.version,
                    fname
                )
            });
            let info = LatestReleaseInfo {
                platform: rel.platform.clone(),
                channel: rel.channel.clone(),
                version: rel.version.clone(),
                version_code: rel.version_code,
                filename: rel.filename.clone(),
                sha256: rel.sha256.clone(),
                bytes: rel.bytes,
                download_path,
                install_url: rel.install_url.clone(),
                release_notes: rel.release_notes.clone(),
                published_at: rel.published_at.clone(),
                mandatory: rel.mandatory,
            };
            (newer, Some(info))
        }
        None => (false, None),
    };

    UpdateCheckResponse {
        ok: true,
        platform,
        channel,
        current_version: req.current_version.clone(),
        current_code: req.current_code,
        update_available,
        server_version: server_version.to_string(),
        latest,
    }
}

/// Resolve an artifact file on disk ONLY if its `(platform, version, filename)` is registered
/// in `manifest.json` and resolves strictly inside `<updates_dir>/releases`.
pub fn resolve_registered_artifact(
    updates_dir: &Path,
    platform: &str,
    version: &str,
    filename: &str,
) -> Result<(PathBuf, ReleaseArtifact)> {
    let platform = normalize_platform(platform)?;
    let version = validate_segment(version)?;
    let filename = validate_segment(filename)?;

    let manifest = load_manifest(updates_dir)?;
    let rel = manifest
        .releases
        .into_iter()
        .find(|r| {
            r.platform == platform
                && r.version == version
                && r.filename.as_deref() == Some(filename.as_str())
        })
        .ok_or_else(|| anyhow::anyhow!("release artifact not registered in manifest"))?;

    let releases_root = fs::canonicalize(updates_dir.join("releases"))
        .context("updates releases directory missing")?;
    let target = fs::canonicalize(
        updates_dir
            .join("releases")
            .join(&platform)
            .join(&version)
            .join(&filename),
    )
    .context("release artifact file missing on disk")?;

    if !target.starts_with(&releases_root) || !target.is_file() {
        bail!("artifact path escapes updates releases root");
    }

    Ok((target, rel))
}

/// Atomically replace `dest_bin` with `staged_path`, saving the previous binary to `backup_path`
/// and rolling back automatically if the final rename fails.
pub fn install_staged_binary(
    staged_path: &Path,
    dest_bin: &Path,
    backup_path: &Path,
) -> Result<()> {
    let had_existing = dest_bin.exists();
    if had_existing {
        let _ = fs::remove_file(backup_path);
        fs::copy(dest_bin, backup_path).with_context(|| {
            format!(
                "failed to back up {} -> {}",
                dest_bin.display(),
                backup_path.display()
            )
        })?;
    }

    #[cfg(windows)]
    {
        if had_existing {
            let old_swap = PathBuf::from(format!("{}.old", dest_bin.display()));
            let _ = fs::remove_file(&old_swap);
            fs::rename(dest_bin, &old_swap)?;
            if let Err(e) = fs::rename(staged_path, dest_bin) {
                let _ = fs::rename(&old_swap, dest_bin);
                return Err(e).context("failed moving new binary into place (rolled back)");
            }
            let _ = fs::remove_file(&old_swap);
            return Ok(());
        }
    }

    if let Err(e) = fs::rename(staged_path, dest_bin) {
        if had_existing && backup_path.exists() {
            let _ = fs::copy(backup_path, dest_bin);
        }
        let _ = fs::remove_file(staged_path);
        return Err(e).context("failed to replace binary (rolled back)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_and_version_code_comparison() {
        assert!(is_newer_version("0.6.5", None, "0.6.6", None));
        assert!(is_newer_version(
            "v0.6.5-stream-guards",
            None,
            "0.6.5",
            None
        ));
        assert!(!is_newer_version("0.6.5", None, "0.6.5-rc1", None));
        assert!(!is_newer_version("0.6.6", None, "0.6.5", None));
        assert!(!is_newer_version("0.6.5", None, "0.6.5", None));
        assert!(is_newer_version("0.6.5", Some(14), "0.6.5", Some(15)));
        assert!(!is_newer_version("0.6.5", Some(15), "0.6.6", Some(15)));
    }

    #[test]
    fn rejects_path_traversal_segments() {
        assert!(validate_segment("../etc").is_err());
        assert!(validate_segment("a/b").is_err());
        assert!(validate_segment("..").is_err());
        assert!(validate_segment("").is_err());
        assert!(validate_segment("modesty-0.6.6.apk").is_ok());
    }

    #[test]
    fn publish_check_and_resolve_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("modesty-0.6.6.apk");
        fs::write(&src, b"fake-apk-payload-bytes").unwrap();

        let updates_dir = dir.path().join("updates");
        let published = publish_release(
            &updates_dir,
            PublishReleaseInput {
                platform: "android".to_string(),
                channel: "stable".to_string(),
                version: "0.6.6".to_string(),
                version_code: Some(15),
                source_file: Some(src),
                raw_bytes: None,
                install_url: None,
                release_notes: "Adds in-app self-updater".to_string(),
                published_by: Some("test".to_string()),
                mandatory: false,
            },
        )
        .unwrap();

        assert_eq!(published.platform, "android");
        assert_eq!(published.version_code, Some(15));
        assert_eq!(published.bytes, Some(22));
        assert_eq!(published.sha256.as_ref().unwrap().len(), 64);

        let manifest = load_manifest(&updates_dir).unwrap();
        let resp = evaluate_update_check(
            &manifest,
            &UpdateCheckRequest {
                platform: "android".to_string(),
                current_version: "0.6.5-stream-guards".to_string(),
                current_code: Some(14),
                channel: Some("stable".to_string()),
            },
            "/api/updates/download",
            "0.1.0",
        );
        assert!(resp.update_available);
        let latest = resp.latest.unwrap();
        assert_eq!(
            latest.download_path.as_deref(),
            Some("/api/updates/download/android/0.6.6/modesty-0.6.6.apk")
        );

        let (resolved_path, rel) =
            resolve_registered_artifact(&updates_dir, "android", "0.6.6", "modesty-0.6.6.apk")
                .unwrap();
        assert!(verify_sha256_file(&resolved_path, rel.sha256.as_deref().unwrap()).unwrap());
    }

    #[test]
    fn platform_fallback_matches_generic_when_specific_missing() {
        let mut manifest = UpdatesManifest::default();
        manifest.releases.push(ReleaseArtifact {
            platform: "desktop".to_string(),
            channel: "stable".to_string(),
            version: "0.2.0".to_string(),
            version_code: None,
            filename: Some("modesty-desktop.zip".to_string()),
            sha256: Some("abc".to_string()),
            bytes: Some(10),
            install_url: None,
            release_notes: "Generic desktop".to_string(),
            published_at: Utc::now().to_rfc3339(),
            published_by: None,
            mandatory: false,
        });
        let found = find_matching_release(&manifest, "desktop-windows-x86_64", "stable");
        assert!(found.is_some());
        assert_eq!(found.unwrap().version, "0.2.0");
    }

    #[test]
    fn publish_release_clears_stale_signature_fields() {
        let dir = tempfile::tempdir().unwrap();
        let updates_dir = dir.path().join("updates");
        let key_path = dir.path().join("release.pem");

        let (kid, pk_b64) =
            generate_and_write_signing_key_file(&key_path, Some("release-k1")).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Refuses to overwrite existing key file
        assert!(generate_and_write_signing_key_file(&key_path, None).is_err());

        publish_release(
            &updates_dir,
            PublishReleaseInput {
                platform: "ios".to_string(),
                channel: "stable".to_string(),
                version: "0.7.0".to_string(),
                version_code: Some(10),
                source_file: None,
                raw_bytes: None,
                install_url: Some("https://testflight.apple.com/join/modesty".to_string()),
                release_notes: "Initial release".to_string(),
                published_by: Some("ci".to_string()),
                mandatory: false,
            },
        )
        .unwrap();

        let manifest_path = updates_dir.join("manifest.json");
        let (signed_kid, signed_pk) =
            sign_manifest_file(&manifest_path, &key_path, Some("release-k1")).unwrap();
        assert_eq!(signed_kid, kid);
        assert_eq!(signed_pk, pk_b64);

        let signed = load_manifest(&updates_dir).unwrap();
        assert_eq!(signed.signing_alg.as_deref(), Some(MANIFEST_SIGNING_ALG));
        assert_eq!(signed.key_id.as_deref(), Some("release-k1"));
        assert!(signed.signature.is_some());

        let pins = [UpdateVerifyingKey {
            key_id: &kid,
            compressed_pk_b64url: &pk_b64,
            active: true,
        }];
        verify_manifest_signature_with_verifying_keys(&signed, &pins, ManifestVerifyMode::Strict)
            .unwrap();

        // Subsequent publish_release must clear stale signature fields
        publish_release(
            &updates_dir,
            PublishReleaseInput {
                platform: "android".to_string(),
                channel: "stable".to_string(),
                version: "0.7.1".to_string(),
                version_code: Some(11),
                source_file: None,
                raw_bytes: Some(("modesty.apk".to_string(), b"apk-bytes".to_vec())),
                install_url: None,
                release_notes: "Second release".to_string(),
                published_by: Some("ci".to_string()),
                mandatory: false,
            },
        )
        .unwrap();

        let after = load_manifest(&updates_dir).unwrap();
        assert!(after.signing_alg.is_none());
        assert!(after.key_id.is_none());
        assert!(after.signature.is_none());
    }

    #[test]
    fn load_manifest_verified_and_required_sha256_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let updates_dir = dir.path().join("updates");

        // Missing manifest fails in Strict, succeeds in AllowUnsignedDev
        assert!(load_manifest_verified(&updates_dir, ManifestVerifyMode::Strict).is_err());
        #[cfg(debug_assertions)]
        assert!(load_manifest_verified(&updates_dir, ManifestVerifyMode::AllowUnsignedDev).is_ok());

        // Unsigned manifest on disk fails in Strict, succeeds in AllowUnsignedDev
        publish_release(
            &updates_dir,
            PublishReleaseInput {
                platform: "server-linux-x86_64".to_string(),
                channel: "stable".to_string(),
                version: "0.7.0".to_string(),
                version_code: None,
                source_file: None,
                raw_bytes: Some(("modesty".to_string(), b"binary-bytes".to_vec())),
                install_url: None,
                release_notes: "Unsigned staging".to_string(),
                published_by: None,
                mandatory: false,
            },
        )
        .unwrap();
        assert!(load_manifest_verified(&updates_dir, ManifestVerifyMode::Strict).is_err());
        #[cfg(debug_assertions)]
        assert!(load_manifest_verified(&updates_dir, ManifestVerifyMode::AllowUnsignedDev).is_ok());

        // Signed with an unpinned key fails even in AllowUnsignedDev
        let key_path = dir.path().join("unpinned.pem");
        generate_and_write_signing_key_file(&key_path, None).unwrap();
        sign_manifest_file(&updates_dir.join("manifest.json"), &key_path, None).unwrap();
        assert!(load_manifest_verified(&updates_dir, ManifestVerifyMode::Strict).is_err());
        #[cfg(debug_assertions)]
        assert!(
            load_manifest_verified(&updates_dir, ManifestVerifyMode::AllowUnsignedDev).is_err()
        );

        // Required sha256 helper rejects None, empty, malformed, and mismatch
        let bin_path = dir.path().join("bin.tmp");
        fs::write(&bin_path, b"hello-binary").unwrap();
        let digest = sha256_bytes(b"hello-binary");
        assert!(verify_required_sha256_file(&bin_path, None).is_err());
        assert!(verify_required_sha256_file(&bin_path, Some("")).is_err());
        assert!(verify_required_sha256_file(&bin_path, Some("not-hex")).is_err());
        assert!(verify_required_sha256_file(&bin_path, Some(&"0".repeat(64))).is_err());
        assert_eq!(
            verify_required_sha256_file(&bin_path, Some(&digest)).unwrap(),
            digest
        );
    }
}
