//! Shared self-hosted Modesty release manifest types, cryptographic signing/verification,
//! and version/segment helpers used by both `modesty-core` (`/api/updates/*`, `modesty update`)
//! and `modesty-relay` (`/v1/updates/*`).

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use chrono::Utc;
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::elliptic_curve::Generate;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{
    decode_b64url, decode_verifying_key, encode_b64url, verifying_key_compressed_bytes,
};
use crate::error::{PeerError, Result};

pub const UPDATES_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_UPDATE_CHANNEL: &str = "stable";
pub const MANIFEST_SIGNING_ALG: &str = "ecdsa-p256-sha256";
pub const MANIFEST_SIGNING_DOMAIN: &str = "modesty-updates-manifest-v1";
const UPDATE_KEY_ID_DOMAIN: &[u8] = b"modesty-update-key-v1";

/// A pinned P-256 ECDSA verifying key authorized to sign `UpdatesManifest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinnedUpdateKey {
    pub key_id: &'static str,
    pub compressed_pk_b64url: &'static str,
    pub active: bool,
    pub note: &'static str,
}

/// Borrowed view of an update verifying key for runtime or test key registries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateVerifyingKey<'a> {
    pub key_id: &'a str,
    pub compressed_pk_b64url: &'a str,
    pub active: bool,
}

/// Pinned release verifying keys embedded in client and gateway binaries.
///
/// Active production release keys have `active: true`; retired or superseded keys
/// remain listed with `active: false` for auditability and key rotation.
pub const PINNED_RELEASE_KEYS: &[PinnedUpdateKey] = &[
    PinnedUpdateKey {
        key_id: "onyx-release-2026-12",
        compressed_pk_b64url: "AjhJ9IpHySRcUzVZnuhuJ1wIacVnIsQr-r_hAC312pEN",
        active: true,
        note: "Onyx Intelligence Systems production P-256 release signing key (2026-12)",
    },
    PinnedUpdateKey {
        key_id: "onyx-release-pending-2026-01",
        compressed_pk_b64url: "AhXBgAhNGA70WjuwWbA8Y-3OKnF7kn_2ORHm6joTUaX6",
        active: false,
        note: "Retired initial placeholder (hash-to-curve, no known scalar)",
    },
];

/// Verification policy for `UpdatesManifest` signature checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ManifestVerifyMode {
    /// Fail closed unless the manifest carries a valid signature from an active pinned key.
    #[default]
    Strict,
    /// Permit completely unsigned manifests in debug builds only.
    /// If a signature field is present, invalid or tampered signatures still fail closed.
    #[cfg(debug_assertions)]
    AllowUnsignedDev,
}

impl ManifestVerifyMode {
    /// Returns `true` only when unsigned manifests are explicitly allowed in debug builds.
    pub fn allows_unsigned(self) -> bool {
        match self {
            Self::Strict => false,
            #[cfg(debug_assertions)]
            Self::AllowUnsignedDev => true,
        }
    }
}

/// Newly generated P-256 release signing keypair (private key kept in `Zeroizing<String>`).
pub struct GeneratedUpdateSigningKey {
    pub key_id: String,
    pub compressed_pk_b64url: String,
    pub pkcs8_pem: Zeroizing<String>,
}

impl fmt::Debug for GeneratedUpdateSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeneratedUpdateSigningKey")
            .field("key_id", &self.key_id)
            .field("compressed_pk_b64url", &self.compressed_pk_b64url)
            .field("pkcs8_pem", &"<redacted>")
            .finish()
    }
}

/// A single published release entry inside `<updates_dir>/manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseArtifact {
    pub platform: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    #[serde(default)]
    pub release_notes: String,
    pub published_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_by: Option<String>,
    #[serde(default)]
    pub mandatory: bool,
}

fn default_channel() -> String {
    DEFAULT_UPDATE_CHANNEL.to_string()
}

/// Root JSON document stored at `<updates_dir>/manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdatesManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_alg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default)]
    pub releases: Vec<ReleaseArtifact>,
}

fn default_schema_version() -> u32 {
    UPDATES_SCHEMA_VERSION
}

impl Default for UpdatesManifest {
    fn default() -> Self {
        Self {
            schema_version: UPDATES_SCHEMA_VERSION,
            updated_at: Utc::now().to_rfc3339(),
            signing_alg: None,
            key_id: None,
            signature: None,
            releases: Vec::new(),
        }
    }
}

/// Derive a deterministic `k1_<b64url>` key identifier from a 33-byte compressed P-256 public key.
pub fn derive_key_id(compressed_pk: &[u8; 33]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(UPDATE_KEY_ID_DOMAIN);
    hasher.update(compressed_pk);
    let digest = hasher.finalize();
    format!("k1_{}", encode_b64url(&digest[..12]))
}

#[derive(Serialize)]
struct CanonicalRelease<'a> {
    platform: &'a str,
    channel: &'a str,
    version: &'a str,
    version_code: Option<u64>,
    filename: Option<&'a str>,
    sha256: Option<&'a str>,
    bytes: Option<u64>,
    install_url: Option<&'a str>,
    release_notes: &'a str,
    published_at: &'a str,
    published_by: Option<&'a str>,
    mandatory: bool,
}

#[derive(Serialize)]
struct CanonicalManifestPayload<'a> {
    domain: &'static str,
    schema_version: u32,
    updated_at: &'a str,
    signing_alg: &'static str,
    key_id: &'a str,
    releases: Vec<CanonicalRelease<'a>>,
}

/// Compute the deterministic canonical UTF-8 JSON signing payload for `manifest`.
///
/// Releases are sorted across all `ReleaseArtifact` fields and serialized without
/// `skip_serializing_if` omissions so pretty-printing or relay re-serialization cannot
/// alter the signed bytes.
pub fn canonical_manifest_signing_bytes(manifest: &UpdatesManifest) -> Result<Vec<u8>> {
    let mut sorted = manifest.releases.clone();
    sorted.sort_by(|a, b| {
        a.platform
            .to_ascii_lowercase()
            .cmp(&b.platform.to_ascii_lowercase())
            .then_with(|| {
                a.channel
                    .to_ascii_lowercase()
                    .cmp(&b.channel.to_ascii_lowercase())
            })
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.version_code.cmp(&b.version_code))
            .then_with(|| a.filename.cmp(&b.filename))
            .then_with(|| a.sha256.cmp(&b.sha256))
            .then_with(|| a.bytes.cmp(&b.bytes))
            .then_with(|| a.install_url.cmp(&b.install_url))
            .then_with(|| a.release_notes.cmp(&b.release_notes))
            .then_with(|| a.published_at.cmp(&b.published_at))
            .then_with(|| a.published_by.cmp(&b.published_by))
            .then_with(|| a.mandatory.cmp(&b.mandatory))
            .then_with(|| a.platform.cmp(&b.platform))
            .then_with(|| a.channel.cmp(&b.channel))
    });

    let releases = sorted
        .iter()
        .map(|r| CanonicalRelease {
            platform: &r.platform,
            channel: &r.channel,
            version: &r.version,
            version_code: r.version_code,
            filename: r.filename.as_deref(),
            sha256: r.sha256.as_deref(),
            bytes: r.bytes,
            install_url: r.install_url.as_deref(),
            release_notes: &r.release_notes,
            published_at: &r.published_at,
            published_by: r.published_by.as_deref(),
            mandatory: r.mandatory,
        })
        .collect();

    let payload = CanonicalManifestPayload {
        domain: MANIFEST_SIGNING_DOMAIN,
        schema_version: manifest.schema_version,
        updated_at: &manifest.updated_at,
        signing_alg: MANIFEST_SIGNING_ALG,
        key_id: manifest.key_id.as_deref().unwrap_or(""),
        releases,
    };

    serde_json::to_vec(&payload)
        .map_err(|e| PeerError::Crypto(format!("failed to encode canonical manifest bytes: {e}")))
}

fn resolve_signing_key_id(
    signing_key: &SigningKey,
    key_id_override: Option<&str>,
) -> Result<String> {
    let pk_bytes = verifying_key_compressed_bytes(signing_key.verifying_key());
    match key_id_override {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(PeerError::InvalidKey(
                    "key_id override must not be empty".to_string(),
                ));
            }
            Ok(trimmed.to_string())
        }
        None => Ok(derive_key_id(&pk_bytes)),
    }
}

/// Generate a fresh P-256 ECDSA release signing keypair from `SysRng`.
pub fn generate_update_signing_key(
    key_id_override: Option<&str>,
) -> Result<GeneratedUpdateSigningKey> {
    let signing_key = SigningKey::generate_from_rng(&mut UnwrapErr(SysRng));
    let pk_bytes = verifying_key_compressed_bytes(signing_key.verifying_key());
    let key_id = resolve_signing_key_id(&signing_key, key_id_override)?;
    let compressed_pk_b64url = encode_b64url(&pk_bytes);
    let pkcs8_pem = signing_key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| PeerError::InvalidKey(format!("failed to encode PKCS#8 PEM key: {e}")))?;

    Ok(GeneratedUpdateSigningKey {
        key_id,
        compressed_pk_b64url,
        pkcs8_pem,
    })
}

/// Parse a PKCS#8 PEM-encoded P-256 ECDSA signing key.
pub fn parse_update_signing_key_pem(pem: &str) -> Result<SigningKey> {
    SigningKey::from_pkcs8_pem(pem.trim())
        .map_err(|e| PeerError::InvalidKey(format!("invalid PKCS#8 P-256 signing key PEM: {e}")))
}

/// Sign `manifest` in place using `signing_key` and self-verify the resulting signature.
pub fn sign_manifest_with_key(
    manifest: &mut UpdatesManifest,
    signing_key: &SigningKey,
    key_id_override: Option<&str>,
) -> Result<(String, String)> {
    let pk_bytes = verifying_key_compressed_bytes(signing_key.verifying_key());
    let pk_b64 = encode_b64url(&pk_bytes);
    let key_id = resolve_signing_key_id(signing_key, key_id_override)?;

    manifest.signing_alg = Some(MANIFEST_SIGNING_ALG.to_string());
    manifest.key_id = Some(key_id.clone());

    let canonical = canonical_manifest_signing_bytes(manifest)?;
    let sig: Signature = signing_key.sign(&canonical);
    manifest.signature = Some(encode_b64url(&sig.to_bytes()));

    let self_pin = [UpdateVerifyingKey {
        key_id: &key_id,
        compressed_pk_b64url: &pk_b64,
        active: true,
    }];
    verify_manifest_signature_with_verifying_keys(manifest, &self_pin, ManifestVerifyMode::Strict)?;
    Ok((key_id, pk_b64))
}

/// Sign `manifest` in place using a PKCS#8 PEM private key string.
pub fn sign_manifest_with_pem(
    manifest: &mut UpdatesManifest,
    pem: &str,
    key_id_override: Option<&str>,
) -> Result<(String, String)> {
    let signing_key = parse_update_signing_key_pem(pem)?;
    sign_manifest_with_key(manifest, &signing_key, key_id_override)
}

/// Generate a fresh P-256 signing keypair and write the PKCS#8 PEM private key atomically
/// to `out_path` with `0600` Unix permissions via `Zeroizing<String>`.
///
/// Refuses to overwrite an existing key file. Returns `(key_id, compressed_pk_b64url)`.
pub fn generate_and_write_signing_key_file(
    out_path: &Path,
    key_id_override: Option<&str>,
) -> Result<(String, String)> {
    if out_path.exists() {
        return Err(PeerError::InvalidKey(format!(
            "refusing to overwrite existing key file: {}",
            out_path.display()
        )));
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let generated = generate_update_signing_key(key_id_override)?;
    let file_name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("update-signing.pem");
    let tmp_name = format!(".{file_name}.{}.tmp", Uuid::new_v4().simple());
    let tmp_path = match out_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => std::path::PathBuf::from(tmp_name),
    };

    let write_res = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(generated.pkcs8_pem.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, out_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(out_path, fs::Permissions::from_mode(0o600))?;
    }

    Ok((generated.key_id, generated.compressed_pk_b64url))
}

/// Read a PKCS#8 PEM private key from `key_path` into `Zeroizing<String>`, sign `manifest`,
/// and self-verify the signature. Returns `(key_id, compressed_pk_b64url)`.
pub fn sign_manifest_from_key_file(
    manifest: &mut UpdatesManifest,
    key_path: &Path,
    key_id_override: Option<&str>,
) -> Result<(String, String)> {
    let pem = Zeroizing::new(fs::read_to_string(key_path)?);
    sign_manifest_with_pem(manifest, &pem, key_id_override)
}

/// Verify `manifest`'s signature against `PINNED_RELEASE_KEYS` under `mode`.
pub fn verify_manifest_signature(
    manifest: &UpdatesManifest,
    mode: ManifestVerifyMode,
) -> Result<()> {
    verify_manifest_signature_with_keys(manifest, PINNED_RELEASE_KEYS, mode)
}

/// Verify `manifest`'s signature against a caller-supplied pinned key registry under `mode`.
///
/// Fails closed on missing/unsigned manifests in `Strict` mode, and always fails closed if a
/// `signature` field is present and invalid, tampered, uses an unsupported algorithm, or
/// references an unknown or inactive/revoked `key_id`.
pub fn verify_manifest_signature_with_keys(
    manifest: &UpdatesManifest,
    keys: &[PinnedUpdateKey],
    mode: ManifestVerifyMode,
) -> Result<()> {
    let borrowed: Vec<UpdateVerifyingKey<'_>> = keys
        .iter()
        .map(|k| UpdateVerifyingKey {
            key_id: k.key_id,
            compressed_pk_b64url: k.compressed_pk_b64url,
            active: k.active,
        })
        .collect();
    verify_manifest_signature_with_verifying_keys(manifest, &borrowed, mode)
}

/// Verify `manifest`'s signature against a borrowed slice of `UpdateVerifyingKey` entries.
pub fn verify_manifest_signature_with_verifying_keys(
    manifest: &UpdatesManifest,
    keys: &[UpdateVerifyingKey<'_>],
    mode: ManifestVerifyMode,
) -> Result<()> {
    let Some(sig_raw) = manifest.signature.as_deref() else {
        if manifest.signing_alg.is_some() || manifest.key_id.is_some() {
            return Err(PeerError::InvalidSignature);
        }
        if mode.allows_unsigned() {
            return Ok(());
        }
        return Err(PeerError::InvalidSignature);
    };

    if sig_raw.trim().is_empty() {
        return Err(PeerError::InvalidSignature);
    }

    match manifest.signing_alg.as_deref() {
        Some(alg) if alg == MANIFEST_SIGNING_ALG => {}
        Some(other) => {
            return Err(PeerError::Crypto(format!(
                "unsupported manifest signing_alg: {other}"
            )));
        }
        None => {
            return Err(PeerError::Crypto(
                "manifest is missing signing_alg".to_string(),
            ));
        }
    }

    let key_id = match manifest.key_id.as_deref() {
        Some(k) if !k.trim().is_empty() && k == k.trim() => k,
        _ => {
            return Err(PeerError::InvalidKey(
                "manifest is missing valid key_id".to_string(),
            ));
        }
    };

    let pinned = keys
        .iter()
        .find(|entry| entry.key_id == key_id)
        .ok_or_else(|| PeerError::InvalidKey(format!("unknown update signing key_id: {key_id}")))?;

    if !pinned.active {
        return Err(PeerError::InvalidKey(format!(
            "revoked or inactive update signing key_id: {key_id}"
        )));
    }

    let vk: VerifyingKey = decode_verifying_key(pinned.compressed_pk_b64url)?;
    let sig_bytes = decode_b64url(sig_raw)?;
    if sig_bytes.len() != 64 {
        return Err(PeerError::InvalidSignature);
    }
    let sig = Signature::from_slice(&sig_bytes).map_err(|_| PeerError::InvalidSignature)?;
    let canonical = canonical_manifest_signing_bytes(manifest)?;
    vk.verify(&canonical, &sig)
        .map_err(|_| PeerError::InvalidSignature)
}

/// Validate a path segment (platform, version, or filename) against path traversal.
pub fn validate_segment_opt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
    {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Normalize channel name to `stable` or `canary`.
pub fn normalize_channel(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("canary") | Some("beta") | Some("nightly") => "canary".to_string(),
        _ => DEFAULT_UPDATE_CHANNEL.to_string(),
    }
}

/// Return platform lookup candidates from most specific to least specific.
/// For example `desktop-windows-x86_64` -> `["desktop-windows-x86_64", "desktop-windows", "desktop"]`.
pub fn platform_candidates(platform: &str) -> Vec<String> {
    let norm = platform.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    if norm.is_empty() {
        return out;
    }
    out.push(norm.clone());
    let parts: Vec<&str> = norm.split('-').collect();
    if parts.len() >= 3 {
        out.push(format!("{}-{}", parts[0], parts[1]));
    }
    if parts.len() >= 2 {
        out.push(parts[0].to_string());
    }
    out
}

/// Parse a semver-like string such as `v0.6.5-stream-guards` into `(major, minor, patch, pre)`.
pub fn parse_semver_loose(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() {
        return None;
    }
    let without_build = s.split('+').next().unwrap_or(s);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p.to_ascii_lowercase())),
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let patch = nums.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch, pre))
}

/// Determine whether `latest` is strictly newer than `current`.
pub fn is_newer_version(
    current_version: &str,
    current_code: Option<u64>,
    latest_version: &str,
    latest_code: Option<u64>,
) -> bool {
    if let (Some(cur_c), Some(lat_c)) = (current_code, latest_code) {
        return lat_c > cur_c;
    }
    match (
        parse_semver_loose(current_version),
        parse_semver_loose(latest_version),
    ) {
        (Some((cmaj, cmin, cpat, cpre)), Some((lmaj, lmin, lpat, lpre))) => {
            if (lmaj, lmin, lpat) != (cmaj, cmin, cpat) {
                return (lmaj, lmin, lpat) > (cmaj, cmin, cpat);
            }
            match (cpre, lpre) {
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (Some(cp), Some(lp)) => lp > cp,
                (None, None) => false,
            }
        }
        _ => {
            let cur = current_version.trim();
            let lat = latest_version.trim();
            !lat.is_empty() && lat != cur
        }
    }
}

/// Find the best matching release for `platform` and `channel` inside `manifest`.
pub fn find_matching_release<'a>(
    manifest: &'a UpdatesManifest,
    platform: &str,
    channel: &str,
) -> Option<&'a ReleaseArtifact> {
    let cands = platform_candidates(platform);
    let chs: &[&str] = if channel == "canary" {
        &["canary", "stable"]
    } else {
        &["stable"]
    };
    for cand in &cands {
        for ch in chs {
            if let Some(rel) = manifest.releases.iter().find(|r| {
                r.platform.eq_ignore_ascii_case(cand) && r.channel.eq_ignore_ascii_case(ch)
            }) {
                return Some(rel);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::elliptic_curve::sec1::ToSec1Point;

    fn sample_release(platform: &str, version: &str) -> ReleaseArtifact {
        ReleaseArtifact {
            platform: platform.to_string(),
            channel: "stable".to_string(),
            version: version.to_string(),
            version_code: Some(15),
            filename: Some(format!("modesty-{version}.bin")),
            sha256: Some(
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string(),
            ),
            bytes: Some(1234),
            install_url: None,
            release_notes: "Signed update release".to_string(),
            published_at: "2026-12-23T01:00:00Z".to_string(),
            published_by: Some("release-ci".to_string()),
            mandatory: false,
        }
    }

    fn sample_manifest() -> UpdatesManifest {
        UpdatesManifest {
            schema_version: UPDATES_SCHEMA_VERSION,
            updated_at: "2026-12-23T01:00:00Z".to_string(),
            signing_alg: None,
            key_id: None,
            signature: None,
            releases: vec![
                sample_release("server-linux-x86_64", "0.7.0"),
                sample_release("android", "0.7.0"),
            ],
        }
    }

    #[test]
    fn pinned_release_keys_are_valid_non_generator_sec1_points() {
        assert!(!PINNED_RELEASE_KEYS.is_empty());
        let generator_b64 =
            encode_b64url(p256::AffinePoint::GENERATOR.to_sec1_point(true).as_bytes());
        for k in PINNED_RELEASE_KEYS {
            let vk = decode_verifying_key(k.compressed_pk_b64url)
                .expect("pinned release key must be a valid compressed SEC1 P-256 point");
            assert_ne!(
                k.compressed_pk_b64url, generator_b64,
                "pinned key must never be generator G"
            );
            let encoded = encode_b64url(&verifying_key_compressed_bytes(&vk));
            assert_eq!(encoded, k.compressed_pk_b64url);
        }

        assert!(
            PINNED_RELEASE_KEYS.iter().any(|k| k.active),
            "at least one active pinned release key must be configured"
        );
        let placeholder = PINNED_RELEASE_KEYS
            .iter()
            .find(|k| k.key_id == "onyx-release-pending-2026-01")
            .expect("retired placeholder entry present");
        assert!(!placeholder.active, "placeholder key must stay retired");
        let seed_hash = Sha256::digest(b"modesty-pending-release-key-placeholder-2026-01:0");
        let mut expected = [0u8; 33];
        expected[0] = 0x02;
        expected[1..].copy_from_slice(&seed_hash);
        assert_eq!(encode_b64url(&expected), placeholder.compressed_pk_b64url);
    }

    #[test]
    fn sign_and_verify_roundtrip_and_canonical_order_invariance() {
        let gen = generate_update_signing_key(None).unwrap();
        let debug_str = format!("{gen:?}");
        assert!(
            !debug_str.contains("PRIVATE KEY"),
            "Debug formatting must never print PEM private key"
        );
        assert!(gen.pkcs8_pem.contains("BEGIN PRIVATE KEY"));

        let mut manifest = sample_manifest();
        let (kid, pk_b64) = sign_manifest_with_pem(&mut manifest, &gen.pkcs8_pem, None).unwrap();
        assert_eq!(kid, gen.key_id);
        assert_eq!(pk_b64, gen.compressed_pk_b64url);
        assert_eq!(manifest.signing_alg.as_deref(), Some(MANIFEST_SIGNING_ALG));

        let pins = [UpdateVerifyingKey {
            key_id: &kid,
            compressed_pk_b64url: &pk_b64,
            active: true,
        }];
        verify_manifest_signature_with_verifying_keys(&manifest, &pins, ManifestVerifyMode::Strict)
            .unwrap();

        // Reordering releases and re-serializing with pretty JSON must still verify.
        manifest.releases.reverse();
        let pretty = serde_json::to_string_pretty(&manifest).unwrap();
        let reloaded: UpdatesManifest = serde_json::from_str(&pretty).unwrap();
        verify_manifest_signature_with_verifying_keys(&reloaded, &pins, ManifestVerifyMode::Strict)
            .unwrap();
    }

    #[test]
    fn tampered_manifest_or_artifact_fields_fail_closed() {
        let gen = generate_update_signing_key(Some("test-key-1")).unwrap();
        let mut manifest = sample_manifest();
        let (kid, pk_b64) =
            sign_manifest_with_pem(&mut manifest, &gen.pkcs8_pem, Some("test-key-1")).unwrap();
        let pins = [UpdateVerifyingKey {
            key_id: &kid,
            compressed_pk_b64url: &pk_b64,
            active: true,
        }];

        // Tamper manifest metadata
        let mut m = manifest.clone();
        m.updated_at = "2026-12-24T00:00:00Z".to_string();
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.schema_version = 2;
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        // Tamper every ReleaseArtifact field
        let mut m = manifest.clone();
        m.releases[0].sha256 = Some("f".repeat(64));
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].version = "0.7.1".to_string();
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].bytes = Some(9999);
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].install_url = Some("https://evil.example.com/payload".to_string());
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].mandatory = true;
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].platform = "ios".to_string();
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].channel = "canary".to_string();
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].version_code = Some(99);
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].filename = Some("evil.bin".to_string());
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].release_notes = "tampered notes".to_string();
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].published_at = "2026-12-24T00:00:00Z".to_string();
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        let mut m = manifest.clone();
        m.releases[0].published_by = Some("attacker".to_string());
        assert!(verify_manifest_signature_with_verifying_keys(
            &m,
            &pins,
            ManifestVerifyMode::Strict
        )
        .is_err());
    }

    #[test]
    fn wrong_key_revoked_key_malformed_sig_and_dev_mode_policy() {
        let gen1 = generate_update_signing_key(Some("key-active")).unwrap();
        let gen2 = generate_update_signing_key(Some("key-wrong")).unwrap();

        let mut signed = sample_manifest();
        sign_manifest_with_pem(&mut signed, &gen1.pkcs8_pem, Some("key-active")).unwrap();

        let active_pins = [UpdateVerifyingKey {
            key_id: "key-active",
            compressed_pk_b64url: &gen1.compressed_pk_b64url,
            active: true,
        }];
        let wrong_pins = [UpdateVerifyingKey {
            key_id: "key-active",
            compressed_pk_b64url: &gen2.compressed_pk_b64url,
            active: true,
        }];
        let revoked_pins = [UpdateVerifyingKey {
            key_id: "key-active",
            compressed_pk_b64url: &gen1.compressed_pk_b64url,
            active: false,
        }];

        // Wrong key fails
        assert!(verify_manifest_signature_with_verifying_keys(
            &signed,
            &wrong_pins,
            ManifestVerifyMode::Strict
        )
        .is_err());
        // Revoked key fails
        assert!(verify_manifest_signature_with_verifying_keys(
            &signed,
            &revoked_pins,
            ManifestVerifyMode::Strict
        )
        .is_err());
        // Unknown key_id fails
        assert!(verify_manifest_signature_with_verifying_keys(
            &signed,
            &[],
            ManifestVerifyMode::Strict
        )
        .is_err());
        // Real PINNED_RELEASE_KEYS rejects test key
        assert!(verify_manifest_signature(&signed, ManifestVerifyMode::Strict).is_err());

        // Malformed signature fails in BOTH Strict and AllowUnsignedDev
        let mut bad_sig = signed.clone();
        bad_sig.signature = Some("not-valid-b64!!".to_string());
        assert!(verify_manifest_signature_with_verifying_keys(
            &bad_sig,
            &active_pins,
            ManifestVerifyMode::Strict
        )
        .is_err());
        #[cfg(debug_assertions)]
        assert!(verify_manifest_signature_with_verifying_keys(
            &bad_sig,
            &active_pins,
            ManifestVerifyMode::AllowUnsignedDev
        )
        .is_err());

        // Tampered payload with AllowUnsignedDev MUST STILL fail closed when signature is present!
        #[cfg(debug_assertions)]
        {
            let mut tampered_with_sig = signed.clone();
            tampered_with_sig.releases[0].bytes = Some(777);
            assert!(verify_manifest_signature_with_verifying_keys(
                &tampered_with_sig,
                &active_pins,
                ManifestVerifyMode::AllowUnsignedDev
            )
            .is_err());
        }

        // Unsupported signing_alg fails
        let mut bad_alg = signed.clone();
        bad_alg.signing_alg = Some("none".to_string());
        assert!(verify_manifest_signature_with_verifying_keys(
            &bad_alg,
            &active_pins,
            ManifestVerifyMode::Strict
        )
        .is_err());

        // Completely unsigned manifest: Strict fails, AllowUnsignedDev succeeds
        let unsigned = sample_manifest();
        assert!(verify_manifest_signature_with_verifying_keys(
            &unsigned,
            &active_pins,
            ManifestVerifyMode::Strict
        )
        .is_err());
        #[cfg(debug_assertions)]
        assert!(verify_manifest_signature_with_verifying_keys(
            &unsigned,
            &active_pins,
            ManifestVerifyMode::AllowUnsignedDev
        )
        .is_ok());

        // Stripped signature leaving key_id behind fails even in AllowUnsignedDev
        let mut stripped = unsigned.clone();
        stripped.key_id = Some("key-active".to_string());
        assert!(verify_manifest_signature_with_verifying_keys(
            &stripped,
            &active_pins,
            ManifestVerifyMode::Strict
        )
        .is_err());
        #[cfg(debug_assertions)]
        assert!(verify_manifest_signature_with_verifying_keys(
            &stripped,
            &active_pins,
            ManifestVerifyMode::AllowUnsignedDev
        )
        .is_err());
    }
}
