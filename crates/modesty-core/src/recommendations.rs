//! MOD-872: Maintained model recommendation dataset, weekly Wi-Fi refresh,
//! offline fallback, and hardware-to-pack compatibility evaluation.
//!
//! Ships a compiled copy of `data/model-recommendations.v2.json` as baseline,
//! refreshes atomically over unmetered networks (weekly by default, no accounts
//! or subscriptions), and operates cleanly offline on the last fetched copy.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use reqwest::header::{ETAG, IF_NONE_MATCH};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

use crate::config::DEFAULT_RECOMMENDATIONS_URL;
use crate::hardware::{GpuProbe, HardwareProfileProbe};

pub const BUNDLED_RECOMMENDATIONS_JSON: &str =
    include_str!("../../../data/model-recommendations.v2.json");
pub const WEEKLY_REFRESH_SECS: u64 = 604_800;

const RECOMMENDATIONS_FILE: &str = "model-recommendations.json";
const RECOMMENDATIONS_META_FILE: &str = "model-recommendations-meta.json";
const ENV_RECOMMENDATIONS_URL: &str = "MODESTY_RECOMMENDATIONS_URL";
const ENV_NETWORK_METERED: &str = "MODESTY_NETWORK_METERED";
const ENV_OFFLINE: &str = "MODESTY_OFFLINE";

/// The version this build reads. Version 1 only knew Barbatos packs, and builds from that time
/// refuse version 2 and keep the list they were built with.
pub const DATASET_SCHEMA_VERSION: u32 = 2;

/// The program that runs a model.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    #[default]
    Barbatos,
    LlamaCpp,
}

impl EngineKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Barbatos => "Barbatos",
            Self::LlamaCpp => "llama.cpp",
        }
    }
}

/// How llama.cpp keeps the chat in memory: in full, or compressed to about half.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum CacheType {
    #[serde(rename = "f16")]
    F16,
    #[serde(rename = "q8_0")]
    Q8_0,
}

/// All that the model list may decide about how llama.cpp runs. The list comes from the
/// network, so this holds plain values with limits and never a piece of a command line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LlamaSettings {
    pub context_tokens: u32,
    pub parallel_chats: u8,
    pub cache_type: CacheType,
    /// Read pictures on the processor, which leaves more graphics memory for the chat.
    #[serde(default)]
    pub vision_on_cpu: bool,
}

/// A second file that belongs to a model, such as the part that reads pictures.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackFile {
    pub hf_subpath: String,
    pub filename: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecommendationPack {
    pub pack_id: String,
    pub display_name: String,
    pub family: String,
    #[serde(default)]
    pub engine: EngineKind,
    /// Only for Barbatos packs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub barbatos_arch: String,
    pub served_model_id: String,
    /// The Hugging Face repo of this pack, if it is not the one of the whole dataset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_repo: Option<String>,
    /// The commit the files are taken from, so a changed repo cannot change what is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_revision: Option<String>,
    pub hf_subpath: String,
    pub filename: String,
    pub sha256: String,
    pub size_bytes: u64,
    /// The part that lets the model look at pictures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<PackFile>,
    /// Only for llama.cpp packs, and required there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llama: Option<LlamaSettings>,
    pub min_vram_gib: f64,
    /// Minimum memory on machines where the CPU and GPU share one pool. Falls
    /// back to `min_vram_gib` and `min_ram_gib` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_unified_gib: Option<f64>,
    pub min_ram_gib: f64,
    pub min_disk_gib: f64,
    pub backends: Vec<String>,
    #[serde(default)]
    pub dflash2_pack_id: Option<String>,
    pub speed_label: String,
    pub quality_label: String,
    pub plain_note: String,
    pub status: String,
}

impl RecommendationPack {
    /// The size of all files of this pack together.
    pub fn download_bytes(&self) -> u64 {
        let vision = self.vision.as_ref().map_or(0, |file| file.size_bytes);
        self.size_bytes.saturating_add(vision)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HardwareTier {
    pub tier_id: String,
    pub vendor: String,
    pub mem_class: String,
    #[serde(default)]
    pub arch_tags: Vec<String>,
    #[serde(default)]
    pub gpu_patterns: Vec<String>,
    pub vram_gib_min: f64,
    pub vram_gib_max: f64,
    #[serde(default)]
    pub mac_silicon_tiers: Vec<String>,
    #[serde(default)]
    pub moe_expert_budget_gib: Option<f64>,
    #[serde(default)]
    pub barbatos_profile_id: Option<String>,
    pub recommended_pack_ids: Vec<String>,
    pub tier_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecommendationDataset {
    pub schema_version: u32,
    pub dataset_version: String,
    pub updated_at: String,
    pub hf_repo: String,
    pub packs: Vec<RecommendationPack>,
    pub hardware_tiers: Vec<HardwareTier>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecommendationMeta {
    pub last_checked_unix: u64,
    pub dataset_version: String,
    #[serde(default)]
    pub etag: Option<String>,
    pub source_url: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DatasetSource {
    Bundled,
    Cached,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoadOutcome {
    pub dataset: RecommendationDataset,
    pub source: DatasetSource,
    pub meta: Option<RecommendationMeta>,
    pub refreshed: bool,
    pub skipped_metered: bool,
    pub offline_fallback: bool,
    pub refresh_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PackTradeoffs {
    pub speed: String,
    pub quality: String,
    pub size_gib: f64,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PackRecommendation {
    pub pack: RecommendationPack,
    pub compatible: bool,
    pub recommended: bool,
    pub fit_reason: String,
    pub tradeoffs: PackTradeoffs,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecommendationReport {
    pub dataset_version: String,
    pub hf_repo: String,
    #[serde(default)]
    pub matched_tier: Option<HardwareTier>,
    pub packs: Vec<PackRecommendation>,
    /// What to tell the user when no pack in `packs` is compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_fit_message: Option<String>,
}

/// Parse the bundled recommendation dataset shipped with the binary.
pub fn load_bundled_dataset() -> Result<RecommendationDataset> {
    let dataset: RecommendationDataset = serde_json::from_str(BUNDLED_RECOMMENDATIONS_JSON)
        .context("failed to parse bundled model-recommendations.v2.json")?;
    validate_dataset(&dataset)?;
    Ok(dataset)
}

/// Validate dataset schema invariants before trusting or caching any downloaded payload.
pub fn validate_dataset(dataset: &RecommendationDataset) -> Result<()> {
    if dataset.schema_version != DATASET_SCHEMA_VERSION {
        bail!(
            "unsupported recommendation dataset schema_version: {}",
            dataset.schema_version
        );
    }
    if dataset.dataset_version.trim().is_empty() {
        bail!("recommendation dataset_version must not be empty");
    }
    if !is_valid_dataset_version(&dataset.dataset_version) {
        bail!(
            "invalid recommendation dataset_version format: {}",
            dataset.dataset_version
        );
    }
    let repo = dataset.hf_repo.trim();
    if repo.is_empty() || !repo.contains('/') || repo.contains("..") {
        bail!("invalid hf_repo in recommendation dataset: {repo}");
    }
    if dataset.packs.len() < 2 {
        bail!("recommendation dataset must declare at least two packs");
    }
    if dataset.hardware_tiers.is_empty() {
        bail!("recommendation dataset must declare at least one hardware tier");
    }

    let mut pack_ids = HashSet::new();
    for pack in &dataset.packs {
        if pack.pack_id.trim().is_empty() {
            bail!("pack_id must not be empty");
        }
        if !pack_ids.insert(pack.pack_id.clone()) {
            bail!("duplicate pack_id: {}", pack.pack_id);
        }
        if pack.display_name.trim().is_empty()
            || pack.served_model_id.trim().is_empty()
            || pack.hf_subpath.trim().is_empty()
            || pack.filename.trim().is_empty()
            || pack.plain_note.trim().is_empty()
        {
            bail!("pack {} has empty required metadata", pack.pack_id);
        }
        let trimmed_fname = pack.filename.trim();
        let trimmed_sub = pack.hf_subpath.trim();
        if trimmed_sub.contains("..")
            || trimmed_sub.contains('\\')
            || trimmed_sub.starts_with('/')
            || trimmed_fname.contains("..")
            || trimmed_fname == "."
            || trimmed_fname.contains('/')
            || trimmed_fname.contains('\\')
        {
            bail!("pack {} contains unsafe path segments", pack.pack_id);
        }
        match pack.engine {
            EngineKind::Barbatos if pack.barbatos_arch.trim().is_empty() => {
                bail!("Barbatos pack {} has no barbatos_arch", pack.pack_id)
            }
            EngineKind::Barbatos => {}
            EngineKind::LlamaCpp => validate_llama_pack(pack)?,
        }
        if pack.size_bytes == 0 || pack.backends.is_empty() {
            bail!(
                "pack {} must specify size_bytes > 0 and backends",
                pack.pack_id
            );
        }
        let valid_status = matches!(
            pack.status.as_str(),
            "verified" | "candidate" | "deprecated"
        );
        if !valid_status {
            bail!("pack {} has invalid status '{}'", pack.pack_id, pack.status);
        }
        let is_hex_64 = is_sha256(&pack.sha256);
        if pack.status == "verified" && !is_hex_64 {
            bail!(
                "verified pack {} must pin a 64-char sha256 digest",
                pack.pack_id
            );
        }
        if pack.status != "verified" && pack.sha256 != "pending" && !is_hex_64 {
            bail!("pack {} has invalid sha256 '{}'", pack.pack_id, pack.sha256);
        }
    }

    for tier in &dataset.hardware_tiers {
        if tier.tier_id.trim().is_empty() || tier.recommended_pack_ids.is_empty() {
            bail!(
                "hardware tier '{}' must have non-empty id and recommended_pack_ids",
                tier.tier_id
            );
        }
        for rec_id in &tier.recommended_pack_ids {
            if !pack_ids.contains(rec_id) {
                bail!(
                    "hardware tier '{}' references unknown pack_id '{}'",
                    tier.tier_id,
                    rec_id
                );
            }
        }
    }

    Ok(())
}

fn is_sha256(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A llama.cpp pack comes from somebody else's repo, so every file needs its checksum and the
/// repo its commit, whatever the status of the pack says.
fn validate_llama_pack(pack: &RecommendationPack) -> Result<()> {
    let id = &pack.pack_id;
    let Some(ref settings) = pack.llama else {
        bail!("llama.cpp pack {id} has no llama settings");
    };
    if !(4_096..=262_144).contains(&settings.context_tokens) {
        bail!("llama.cpp pack {id} has a context outside 4096 to 262144 tokens");
    }
    if !(1..=8).contains(&settings.parallel_chats) {
        bail!("llama.cpp pack {id} must allow 1 to 8 chats at once");
    }
    let pinned = pack
        .hf_revision
        .as_deref()
        .is_some_and(|r| r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit()));
    if !pinned {
        bail!("llama.cpp pack {id} must name the full commit of its repo");
    }
    if pack.hf_repo.is_none() {
        bail!("llama.cpp pack {id} must name its Hugging Face repo");
    }
    let id_is_plain = pack
        .served_model_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !id_is_plain || pack.served_model_id.starts_with('-') {
        bail!("llama.cpp pack {id} has an unusable served_model_id");
    }
    let model = PackFile {
        hf_subpath: pack.hf_subpath.clone(),
        filename: pack.filename.clone(),
        sha256: pack.sha256.clone(),
        size_bytes: pack.size_bytes,
    };
    for file in std::iter::once(&model).chain(pack.vision.as_ref()) {
        let plain_name = !file.filename.starts_with(['-', '.'])
            && file
                .filename
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !plain_name || !file.filename.ends_with(".gguf") {
            bail!("llama.cpp pack {id} has an unusable file name");
        }
        if !is_sha256(&file.sha256) || file.size_bytes == 0 {
            bail!(
                "llama.cpp pack {id} must pin the size and sha256 of {}",
                file.filename
            );
        }
    }
    if pack
        .vision
        .as_ref()
        .is_some_and(|v| v.filename == pack.filename)
    {
        bail!("llama.cpp pack {id} uses one file name twice");
    }
    Ok(())
}

fn is_valid_dataset_version(raw: &str) -> bool {
    let parts: Vec<&str> = raw.trim().split('.').collect();
    if !(3..=4).contains(&parts.len()) {
        return false;
    }
    parts
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Compare dotted numeric dataset versions such as `"2026.12.21.1"` vs `"2026.12.28.1"`.
pub fn compare_dataset_versions(a: &str, b: &str) -> Ordering {
    let parse_parts = |s: &str| -> Vec<u64> {
        s.trim()
            .split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let pa = parse_parts(a);
    let pb = parse_parts(b);
    let max_len = pa.len().max(pb.len());
    for i in 0..max_len {
        let va = pa.get(i).copied().unwrap_or(0);
        let vb = pb.get(i).copied().unwrap_or(0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    Ordering::Equal
}

fn is_env_truthy(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Determine whether the active network connection appears unmetered (Wi-Fi / Ethernet).
/// Honors `MODESTY_NETWORK_METERED=1|0` as an explicit override seam.
pub fn is_unmetered_network() -> bool {
    if let Some(metered) = is_env_truthy(ENV_NETWORK_METERED) {
        return !metered;
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = fs::read_dir("/sys/class/net") {
            let mut saw_unmetered_up = false;
            let mut saw_metered_up = false;
            for entry in entries.flatten() {
                let iface = entry.file_name().to_string_lossy().to_string();
                if iface == "lo" || iface.starts_with("docker") || iface.starts_with("veth") {
                    continue;
                }
                let operstate = fs::read_to_string(entry.path().join("operstate"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if operstate != "up" {
                    continue;
                }
                if iface.starts_with("wwan")
                    || iface.starts_with("ppp")
                    || iface.starts_with("rmnet")
                {
                    saw_metered_up = true;
                } else {
                    saw_unmetered_up = true;
                }
            }
            if saw_metered_up && !saw_unmetered_up {
                return false;
            }
        }
    }

    true
}

fn is_offline_mode() -> bool {
    is_env_truthy(ENV_OFFLINE).unwrap_or(false)
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn atomic_write_json<T: Serialize>(dest: &Path, value: &T) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        "{}.tmp.{}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("recommendations"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = dest.with_file_name(tmp_name);
    let payload = serde_json::to_vec_pretty(value)?;
    {
        let mut file = File::create(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
        file.write_all(&payload)?;
        file.sync_all()?;
    }
    fs::rename(&tmp_path, dest).with_context(|| {
        format!(
            "failed to rename {} -> {}",
            tmp_path.display(),
            dest.display()
        )
    })?;
    Ok(())
}

fn load_meta(data_dir: &Path) -> Option<RecommendationMeta> {
    let meta_path = data_dir.join(RECOMMENDATIONS_META_FILE);
    let raw = fs::read_to_string(meta_path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Load the best available recommendation dataset from `<data_dir>/model-recommendations.json`
/// or the bundled compiled copy, preferring whichever has the newer valid `dataset_version`.
pub fn load_recommendations(data_dir: &Path) -> Result<LoadOutcome> {
    let bundled = load_bundled_dataset()?;
    let cached_path = data_dir.join(RECOMMENDATIONS_FILE);
    let meta = load_meta(data_dir);

    if cached_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&cached_path) {
            if let Ok(cached) = serde_json::from_str::<RecommendationDataset>(&raw) {
                if validate_dataset(&cached).is_ok()
                    && compare_dataset_versions(&cached.dataset_version, &bundled.dataset_version)
                        != Ordering::Less
                {
                    return Ok(LoadOutcome {
                        dataset: cached,
                        source: DatasetSource::Cached,
                        meta,
                        refreshed: false,
                        skipped_metered: false,
                        offline_fallback: false,
                        refresh_error: None,
                    });
                }
            }
        }
    }

    Ok(LoadOutcome {
        dataset: bundled,
        source: DatasetSource::Bundled,
        meta,
        refreshed: false,
        skipped_metered: false,
        offline_fallback: false,
        refresh_error: None,
    })
}

fn resolve_recommendations_url(configured_url: Option<&str>) -> String {
    if let Ok(env_url) = std::env::var(ENV_RECOMMENDATIONS_URL) {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(cfg_url) = configured_url.map(str::trim).filter(|s| !s.is_empty()) {
        return cfg_url.to_string();
    }
    DEFAULT_RECOMMENDATIONS_URL.to_string()
}

/// Record a completed check that did not replace the current dataset.
fn keep_baseline_after_check(
    data_dir: &Path,
    mut baseline: LoadOutcome,
    now_unix: u64,
    source_url: String,
) -> LoadOutcome {
    let updated_meta = RecommendationMeta {
        last_checked_unix: now_unix,
        dataset_version: baseline.dataset.dataset_version.clone(),
        etag: baseline.meta.as_ref().and_then(|m| m.etag.clone()),
        source_url,
    };
    let _ = atomic_write_json(&data_dir.join(RECOMMENDATIONS_META_FILE), &updated_meta);
    baseline.meta = Some(updated_meta);
    baseline
}

/// Perform a weekly unmetered Wi-Fi check against the public recommendations dataset URL.
/// Requires no account, token, or subscription, and falls back cleanly on offline launches.
pub async fn maybe_refresh_recommendations(
    data_dir: &Path,
    configured_url: Option<&str>,
    force: bool,
) -> Result<LoadOutcome> {
    let mut baseline = load_recommendations(data_dir)?;

    if is_offline_mode() {
        baseline.offline_fallback = true;
        baseline.refresh_error = None;
        return Ok(baseline);
    }

    let now_unix = current_unix_secs();
    if !force {
        if let Some(ref meta) = baseline.meta {
            if now_unix.saturating_sub(meta.last_checked_unix) < WEEKLY_REFRESH_SECS {
                return Ok(baseline);
            }
        }
    }

    if !is_unmetered_network() {
        baseline.skipped_metered = true;
        return Ok(baseline);
    }

    let url = resolve_recommendations_url(configured_url);
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("modesty-recommendations/1")
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            baseline.offline_fallback = true;
            baseline.refresh_error = None;
            return Ok(baseline);
        }
    };

    let mut req = client.get(&url);
    if baseline.source == DatasetSource::Cached {
        if let Some(etag) = baseline.meta.as_ref().and_then(|m| m.etag.as_deref()) {
            if !etag.trim().is_empty() {
                req = req.header(IF_NONE_MATCH, etag);
            }
        }
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            baseline.offline_fallback = true;
            baseline.refresh_error = None;
            return Ok(baseline);
        }
    };

    if resp.status() == StatusCode::NOT_MODIFIED {
        return Ok(keep_baseline_after_check(data_dir, baseline, now_unix, url));
    }

    if !resp.status().is_success() {
        baseline.offline_fallback = true;
        baseline.refresh_error = None;
        return Ok(baseline);
    }

    let new_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let body = match resp.text().await {
        Ok(t) => t,
        Err(_) => {
            baseline.offline_fallback = true;
            baseline.refresh_error = None;
            return Ok(baseline);
        }
    };

    let fetched: RecommendationDataset = match serde_json::from_str(&body) {
        Ok(ds) => ds,
        Err(_) => {
            baseline.offline_fallback = true;
            baseline.refresh_error = None;
            return Ok(baseline);
        }
    };

    if validate_dataset(&fetched).is_err() {
        baseline.offline_fallback = true;
        baseline.refresh_error = None;
        return Ok(baseline);
    }

    // The published copy can lag behind the one compiled into this build. Never let
    // it bring back packs that a newer dataset has retired.
    if compare_dataset_versions(&fetched.dataset_version, &baseline.dataset.dataset_version)
        == Ordering::Less
    {
        return Ok(keep_baseline_after_check(data_dir, baseline, now_unix, url));
    }

    let new_meta = RecommendationMeta {
        last_checked_unix: now_unix,
        dataset_version: fetched.dataset_version.clone(),
        etag: new_etag,
        source_url: url,
    };

    atomic_write_json(&data_dir.join(RECOMMENDATIONS_FILE), &fetched)?;
    atomic_write_json(&data_dir.join(RECOMMENDATIONS_META_FILE), &new_meta)?;

    Ok(LoadOutcome {
        dataset: fetched,
        source: DatasetSource::Cached,
        meta: Some(new_meta),
        refreshed: true,
        skipped_metered: false,
        offline_fallback: false,
        refresh_error: None,
    })
}

fn is_unified_memory(gpu: &GpuProbe) -> bool {
    let name = gpu.name.to_ascii_lowercase();
    gpu.vendor.eq_ignore_ascii_case("apple")
        || gpu.arch_tag.as_deref() == Some("sm_121")
        || name.contains("gb10")
        || name.contains("dgx spark")
}

/// Explain what the smallest pack needs and what else the user can connect.
fn describe_no_fit(dataset: &RecommendationDataset) -> Option<String> {
    let smallest = dataset
        .packs
        .iter()
        .min_by(|a, b| a.min_vram_gib.total_cmp(&b.min_vram_gib))?;
    let supports = |backend: &str| {
        smallest
            .backends
            .iter()
            .any(|b| b.eq_ignore_ascii_case(backend))
    };
    let nvidia = format!(
        "an NVIDIA card with at least {:.0} GB of memory plus {:.0} GB of system memory",
        smallest.min_vram_gib, smallest.min_ram_gib
    );
    let apple = format!(
        "an Apple Silicon Mac with at least {:.0} GB",
        smallest
            .min_unified_gib
            .unwrap_or_else(|| smallest.min_vram_gib.max(smallest.min_ram_gib))
    );
    let needs = match (supports("cuda"), supports("metal")) {
        (true, true) => format!("either {nvidia}, or {apple}"),
        (true, false) => nvidia,
        (false, true) => apple,
        (false, false) => format!("{:.0} GB of system memory", smallest.min_ram_gib),
    };
    Some(format!(
        "No model fits on this computer, so Modesty needs one over the internet. Connect \
         OpenRouter, where some models are free, or Modesty Pro. To run a model right here, \
         a computer needs {:.0} GB of free disk space and {needs}. Another OpenAI-compatible \
         server works too: add it in Settings.",
        smallest.min_disk_gib
    ))
}

fn match_hardware_tier<'a>(
    probe: &HardwareProfileProbe,
    dataset: &'a RecommendationDataset,
) -> Option<&'a HardwareTier> {
    if let Some(gpu) = probe.primary_gpu() {
        let gpu_name_lower = gpu.name.to_ascii_lowercase();
        let mem_class = if is_unified_memory(gpu) {
            "unified"
        } else {
            "dedicated"
        };
        let vram_gib = gpu.vram_total_mib as f64 / 1024.0;

        let mut best: Option<(i32, &HardwareTier)> = None;
        for tier in &dataset.hardware_tiers {
            if tier.vendor != gpu.vendor && tier.vendor != "any" {
                continue;
            }
            if tier.mem_class != mem_class {
                continue;
            }
            if vram_gib + 0.5 < tier.vram_gib_min || vram_gib - 0.5 > tier.vram_gib_max {
                continue;
            }

            let mut score = 10;
            if let Some(ref tier_mac) = gpu.mac_silicon_tier {
                if !tier.mac_silicon_tiers.is_empty() {
                    if tier
                        .mac_silicon_tiers
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(tier_mac))
                    {
                        score += 50;
                    } else {
                        continue;
                    }
                }
            }
            if let Some(ref arch_tag) = gpu.arch_tag {
                if !tier.arch_tags.is_empty() {
                    if tier
                        .arch_tags
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(arch_tag))
                    {
                        score += 20;
                    } else {
                        continue;
                    }
                }
            }
            if tier
                .gpu_patterns
                .iter()
                .any(|pat| gpu_name_lower.contains(&pat.to_ascii_lowercase()))
            {
                score += 40;
            }

            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, tier));
            }
        }
        if let Some((_, tier)) = best {
            return Some(tier);
        }
    }

    dataset
        .hardware_tiers
        .iter()
        .find(|t| t.vendor == "cpu" || t.mem_class == "cpu")
}

/// Evaluate all packs in `dataset` against the probed machine hardware.
/// Returns compatible packs (including both Muse Glimmer and Qwen4 when hardware allows)
/// alongside explicit incompatibility explanations and plain-language tradeoffs.
pub fn evaluate_hardware_recommendations(
    probe: &HardwareProfileProbe,
    dataset: &RecommendationDataset,
) -> RecommendationReport {
    let matched_tier = match_hardware_tier(probe, dataset).cloned();
    let ram_gib = probe.total_ram_gib();
    let free_disk_gib = probe.free_disk_gib();
    let has_disk_reading = probe.disk.total_bytes > 0;
    let primary_gpu = probe.primary_gpu();

    let tier_rec_ids: Vec<&str> = matched_tier
        .as_ref()
        .map(|t| t.recommended_pack_ids.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let tier_moe_budget = matched_tier.as_ref().and_then(|t| t.moe_expert_budget_gib);

    let mut evaluated: Vec<PackRecommendation> = Vec::with_capacity(dataset.packs.len());

    for pack in &dataset.packs {
        let mut issues: Vec<String> = Vec::new();
        let mut partial_residency_note: Option<String> = None;

        if let Some(gpu) = primary_gpu {
            let backend_ok = pack
                .backends
                .iter()
                .any(|b| b.eq_ignore_ascii_case(&gpu.backend));
            if !backend_ok {
                issues.push(format!(
                    "Requires {} backend; detected {} ({}).",
                    pack.backends.join(" or "),
                    gpu.backend,
                    gpu.name
                ));
            }

            let vram_gib = gpu.vram_total_mib as f64 / 1024.0;
            let min_unified_gib = pack.min_unified_gib.filter(|_| is_unified_memory(gpu));
            if let Some(min_unified_gib) = min_unified_gib {
                if vram_gib + 0.5 < min_unified_gib {
                    issues.push(format!(
                        "Requires {min_unified_gib:.1} GiB unified memory; detected {vram_gib:.1} GiB."
                    ));
                }
            } else if vram_gib + 0.5 < pack.min_vram_gib {
                let allows_partial_moe = pack.family == "qwen4"
                    && tier_moe_budget.is_some()
                    && tier_rec_ids.contains(&pack.pack_id.as_str())
                    && vram_gib >= 9.5;
                if allows_partial_moe {
                    if let Some(budget) = tier_moe_budget {
                        partial_residency_note = Some(format!(
                            "Compatible via partial MoE expert caching ({budget:.1} GiB VRAM budget + host RAM)."
                        ));
                    }
                } else {
                    issues.push(format!(
                        "Requires {:.1} GiB VRAM; detected {:.1} GiB.",
                        pack.min_vram_gib, vram_gib
                    ));
                }
            }
        } else {
            let cpu_ok = pack.backends.iter().any(|b| b.eq_ignore_ascii_case("cpu"));
            if !cpu_ok {
                issues.push(
                    "Requires a CUDA or Apple Metal GPU; no supported GPU detected.".to_string(),
                );
            }
        }

        if ram_gib > 0.0 && ram_gib + 0.5 < pack.min_ram_gib {
            issues.push(format!(
                "Requires {:.1} GiB system RAM; detected {:.1} GiB.",
                pack.min_ram_gib, ram_gib
            ));
        }

        if has_disk_reading && free_disk_gib < pack.min_disk_gib {
            issues.push(format!(
                "Requires {:.1} GiB free disk space; detected {:.1} GiB free.",
                pack.min_disk_gib, free_disk_gib
            ));
        }

        let compatible = issues.is_empty();
        let recommended = compatible && tier_rec_ids.contains(&pack.pack_id.as_str());
        let fit_reason = if !compatible {
            issues.join(" ")
        } else if let Some(note) = partial_residency_note {
            note
        } else if let Some(gpu) = primary_gpu {
            format!(
                "Fits {} ({:.1} GiB VRAM/unified memory, {:.1} GiB RAM).",
                gpu.name,
                gpu.vram_total_mib as f64 / 1024.0,
                ram_gib
            )
        } else {
            format!("Compatible with CPU execution ({:.1} GiB RAM).", ram_gib)
        };

        let size_gib =
            ((pack.download_bytes() as f64 / (1024.0 * 1024.0 * 1024.0)) * 10.0).round() / 10.0;
        evaluated.push(PackRecommendation {
            pack: pack.clone(),
            compatible,
            recommended,
            fit_reason,
            tradeoffs: PackTradeoffs {
                speed: pack.speed_label.clone(),
                quality: pack.quality_label.clone(),
                size_gib,
                note: pack.plain_note.clone(),
            },
        });
    }

    evaluated.sort_by(|a, b| {
        let tier_rank = |rec: &PackRecommendation| -> usize {
            tier_rec_ids
                .iter()
                .position(|id| *id == rec.pack.pack_id)
                .unwrap_or(usize::MAX)
        };
        b.compatible
            .cmp(&a.compatible)
            .then_with(|| b.recommended.cmp(&a.recommended))
            .then_with(|| tier_rank(a).cmp(&tier_rank(b)))
            .then_with(|| a.pack.pack_id.cmp(&b.pack.pack_id))
    });

    let no_fit_message = if evaluated.iter().any(|rec| rec.compatible) {
        None
    } else {
        describe_no_fit(dataset)
    };

    RecommendationReport {
        dataset_version: dataset.dataset_version.clone(),
        hf_repo: dataset.hf_repo.clone(),
        matched_tier,
        packs: evaluated,
        no_fit_message,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hardware::{tests::env_lock, CpuProbe, DiskProbe, GpuProbe, RamProbe};
    use std::path::PathBuf;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// The list from the time when setup only installed Barbatos packs. It is no longer
    /// shipped, but its packs still have to work.
    pub(crate) fn barbatos_dataset() -> RecommendationDataset {
        let dataset =
            serde_json::from_str(include_str!("../testdata/barbatos-recommendations.json"))
                .unwrap();
        validate_dataset(&dataset).unwrap();
        dataset
    }

    async fn spawn_mock_dataset_server(
        body: String,
        etag: &str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/model-recommendations.v2.json");
        let etag_owned = etag.to_string();

        let handle = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let resp = if req_text.contains(&format!(
                    "if-none-match: {}",
                    etag_owned.to_ascii_lowercase()
                )) {
                    format!(
                        "HTTP/1.1 304 Not Modified\r\nETag: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        etag_owned
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        etag_owned,
                        body.len(),
                        body
                    )
                };
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        (url, handle)
    }

    #[test]
    fn bundled_dataset_offers_llama_cpp_models_that_can_look_at_pictures() {
        let ds = load_bundled_dataset().unwrap();
        assert_eq!(ds.packs.len(), 3);
        for pack in &ds.packs {
            assert_eq!(pack.engine, EngineKind::LlamaCpp, "{}", pack.pack_id);
            assert!(pack.vision.is_some(), "{}", pack.pack_id);
            assert!(!pack.plain_note.contains('\u{2014}'));
            // The disk check has to leave room for both files.
            let needed = pack.download_bytes() as f64 / (1024.0 * 1024.0 * 1024.0);
            assert!(pack.min_disk_gib > needed + 1.0, "{}", pack.pack_id);
        }
        // Bonsai is retired. Nothing in the shipped dataset may offer or mention it.
        assert!(!BUNDLED_RECOMMENDATIONS_JSON
            .to_ascii_lowercase()
            .contains("bonsai"));
        for tier in &ds.hardware_tiers {
            assert!(!tier.tier_note.contains('\u{2014}'));
        }
        assert!(barbatos_dataset()
            .packs
            .iter()
            .all(|pack| pack.engine == EngineKind::Barbatos));
    }

    #[test]
    fn llama_packs_need_pinned_files_and_plain_settings() {
        let good = load_bundled_dataset().unwrap();
        type Break = fn(&mut RecommendationPack);
        let broken: [(&str, Break); 15] = [
            ("no settings", |p| p.llama = None),
            ("tiny context", |p| {
                p.llama.as_mut().unwrap().context_tokens = 512
            }),
            ("huge context", |p| {
                p.llama.as_mut().unwrap().context_tokens = 1 << 30;
            }),
            ("no chats", |p| p.llama.as_mut().unwrap().parallel_chats = 0),
            ("branch, not commit", |p| {
                p.hf_revision = Some("main".into())
            }),
            ("short commit", |p| p.hf_revision = Some("4af51b3".into())),
            ("no commit", |p| p.hf_revision = None),
            ("no repo", |p| p.hf_repo = None),
            ("model id is a flag", |p| {
                p.served_model_id = "--host".into()
            }),
            ("model id with a space", |p| {
                p.served_model_id = "a --host 0.0.0.0".into();
            }),
            ("file name is a flag", |p| p.filename = "-m.gguf".into()),
            ("not a model file", |p| p.filename = "model.exe".into()),
            ("model without checksum", |p| p.sha256 = "pending".into()),
            ("pictures without checksum", |p| {
                p.vision.as_mut().unwrap().sha256 = String::new();
            }),
            ("one name twice", |p| {
                p.vision.as_mut().unwrap().filename = p.filename.clone();
            }),
        ];
        for (what, break_it) in broken {
            let mut ds = good.clone();
            break_it(&mut ds.packs[0]);
            assert!(validate_dataset(&ds).is_err(), "accepted: {what}");
        }
        // The list may not smuggle in settings this build does not know.
        let extra =
            r#"{"context_tokens":8192,"parallel_chats":1,"cache_type":"f16","args":["--host"]}"#;
        assert!(serde_json::from_str::<LlamaSettings>(extra).is_err());
        assert!(
            serde_json::from_str::<LlamaSettings>(&extra.replace(r#","args":["--host"]"#, ""))
                .is_ok()
        );
    }

    #[test]
    fn evaluate_recommendations_across_hardware_profiles() {
        let ds = barbatos_dataset();

        // 1. Blackwell RTX PRO 6000 96 GB -> both Muse Glimmer and Qwen4 compatible & recommended
        let rtx_pro_6000 = HardwareProfileProbe {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu: CpuProbe {
                model: "AMD Threadripper".to_string(),
                physical_cores: 32,
                logical_cores: 64,
            },
            ram: RamProbe {
                total_mib: 131072,
                available_mib: 120000,
            },
            gpus: vec![GpuProbe {
                name: "NVIDIA RTX PRO 6000 Blackwell Workstation Edition".to_string(),
                vendor: "nvidia".to_string(),
                backend: "cuda".to_string(),
                arch_tag: Some("sm_120".to_string()),
                mac_silicon_tier: None,
                vram_total_mib: 97887,
                vram_free_mib: 94000,
                compute_cap: Some("12.0".to_string()),
                driver_version: Some("580.95.05".to_string()),
            }],
            disk: DiskProbe {
                target_path: PathBuf::from("/tmp"),
                total_bytes: 1_000_000_000_000,
                free_bytes: 500_000_000_000,
            },
        };
        let report_6000 = evaluate_hardware_recommendations(&rtx_pro_6000, &ds);
        assert_eq!(
            report_6000
                .matched_tier
                .as_ref()
                .map(|t| t.tier_id.as_str()),
            Some("nvidia-blackwell-96g")
        );
        assert!(report_6000
            .packs
            .iter()
            .any(|r| r.pack.family == "muse_glimmer" && r.compatible && r.recommended));
        assert!(report_6000
            .packs
            .iter()
            .any(|r| r.pack.family == "qwen4" && r.compatible && r.recommended));

        // 2. RTX 3060 12 GB -> Muse Glimmer incompatible with clear VRAM reason; Qwen4 compatible
        let rtx_3060 = HardwareProfileProbe {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu: CpuProbe {
                model: "Intel Core i5".to_string(),
                physical_cores: 6,
                logical_cores: 12,
            },
            ram: RamProbe {
                total_mib: 32768,
                available_mib: 24000,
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
                driver_version: Some("560.35.03".to_string()),
            }],
            disk: DiskProbe {
                target_path: PathBuf::from("/tmp"),
                total_bytes: 500_000_000_000,
                free_bytes: 120_000_000_000,
            },
        };
        let report_3060 = evaluate_hardware_recommendations(&rtx_3060, &ds);
        assert_eq!(
            report_3060
                .matched_tier
                .as_ref()
                .map(|t| t.tier_id.as_str()),
            Some("nvidia-ampere-12g")
        );
        let glimmer_3060 = report_3060
            .packs
            .iter()
            .find(|r| r.pack.pack_id == "muse-glimmer-1.5-30b-nvfp4")
            .unwrap();
        assert!(!glimmer_3060.compatible);
        assert!(glimmer_3060.fit_reason.contains("20.0 GiB VRAM"));
        assert!(report_3060
            .packs
            .iter()
            .any(|r| r.pack.family == "qwen4" && r.compatible));

        // 3. Mac M4 Pro 24 GB -> Apple Metal Qwen4 compatible; CUDA-only Muse Glimmer incompatible
        let m4_pro = HardwareProfileProbe {
            os: "macos".to_string(),
            arch: "aarch64".to_string(),
            cpu: CpuProbe {
                model: "Apple M4 Pro".to_string(),
                physical_cores: 14,
                logical_cores: 14,
            },
            ram: RamProbe {
                total_mib: 24576,
                available_mib: 20000,
            },
            gpus: vec![GpuProbe {
                name: "Apple M4 Pro".to_string(),
                vendor: "apple".to_string(),
                backend: "metal".to_string(),
                arch_tag: Some("apple_m4".to_string()),
                mac_silicon_tier: Some("m4_pro".to_string()),
                vram_total_mib: 24576,
                vram_free_mib: 20000,
                compute_cap: None,
                driver_version: None,
            }],
            disk: DiskProbe {
                target_path: PathBuf::from("/Users/test"),
                total_bytes: 1_000_000_000_000,
                free_bytes: 300_000_000_000,
            },
        };
        let report_m4 = evaluate_hardware_recommendations(&m4_pro, &ds);
        assert_eq!(
            report_m4.matched_tier.as_ref().map(|t| t.tier_id.as_str()),
            Some("apple-m4-pro")
        );
        assert!(report_m4
            .packs
            .iter()
            .any(|r| r.pack.family == "qwen4" && r.compatible && r.recommended));
        let glimmer_m4 = report_m4
            .packs
            .iter()
            .find(|r| r.pack.family == "muse_glimmer")
            .unwrap();
        assert!(!glimmer_m4.compatible);
        assert!(glimmer_m4.fit_reason.contains("cuda"));

        assert!(report_m4.no_fit_message.is_none());

        // 4. CPU-only -> no pack fits, so the report says what else to connect
        let cpu_only = HardwareProfileProbe {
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
                target_path: PathBuf::from("/tmp"),
                total_bytes: 256_000_000_000,
                free_bytes: 80_000_000_000,
            },
        };
        let report_cpu = evaluate_hardware_recommendations(&cpu_only, &ds);
        assert_eq!(
            report_cpu.matched_tier.as_ref().map(|t| t.tier_id.as_str()),
            Some("cpu-low-vram-fallback")
        );
        assert!(report_cpu.packs.iter().all(|r| !r.compatible));
        assert!(report_cpu
            .no_fit_message
            .is_some_and(|m| m.contains("needs 20 GB of free disk space")));
    }

    const EXPECTED_NO_FIT_MESSAGE: &str = "No model fits on this computer, so Modesty needs one \
        over the internet. Connect OpenRouter, where some models are free, or Modesty Pro. To run \
        a model right here, a computer needs 11 GB of free disk space and either an NVIDIA card \
        with at least 11 GB of memory plus 8 GB of system memory, or an Apple Silicon Mac with at \
        least 16 GB. Another OpenAI-compatible server works too: add it in Settings.";

    fn probe_with_gpu(
        name: &str,
        arch_tag: &str,
        mac_tier: Option<&str>,
        gpu_gib: u64,
        ram_gib: u64,
        free_disk_gib: u64,
    ) -> HardwareProfileProbe {
        let is_mac = mac_tier.is_some();
        HardwareProfileProbe {
            os: if is_mac { "macos" } else { "linux" }.to_string(),
            arch: if is_mac { "aarch64" } else { "x86_64" }.to_string(),
            cpu: CpuProbe {
                model: "Test CPU".to_string(),
                physical_cores: 8,
                logical_cores: 16,
            },
            ram: RamProbe {
                total_mib: ram_gib * 1024,
                available_mib: ram_gib * 768,
            },
            gpus: vec![GpuProbe {
                name: name.to_string(),
                vendor: if is_mac { "apple" } else { "nvidia" }.to_string(),
                backend: if is_mac { "metal" } else { "cuda" }.to_string(),
                arch_tag: Some(arch_tag.to_string()),
                mac_silicon_tier: mac_tier.map(str::to_string),
                vram_total_mib: gpu_gib * 1024,
                vram_free_mib: gpu_gib * 1024,
                compute_cap: None,
                driver_version: None,
            }],
            disk: DiskProbe {
                target_path: PathBuf::from("/tmp"),
                total_bytes: 1_000_000_000_000,
                free_bytes: free_disk_gib * 1024 * 1024 * 1024,
            },
        }
    }

    #[test]
    fn small_machines_get_a_message_instead_of_a_pack() {
        let ds = load_bundled_dataset().unwrap();
        let too_small = [
            probe_with_gpu(
                "NVIDIA GeForce RTX 4070 Laptop GPU",
                "sm_89",
                None,
                8,
                32,
                500,
            ),
            probe_with_gpu("NVIDIA GeForce RTX 3070", "sm_86", None, 8, 32, 500),
            probe_with_gpu("NVIDIA GeForce RTX 3080", "sm_86", None, 10, 32, 500),
            // Enough graphics memory, but too little system memory or disk space.
            probe_with_gpu("NVIDIA GeForce RTX 3060", "sm_86", None, 12, 4, 500),
            probe_with_gpu("NVIDIA GeForce RTX 4090", "sm_89", None, 24, 64, 10),
            probe_with_gpu("Apple M1", "apple_m1", Some("m1"), 8, 8, 500),
        ];
        for probe in &too_small {
            let report = evaluate_hardware_recommendations(probe, &ds);
            let name = &probe.gpus[0].name;
            assert!(report.packs.iter().all(|r| !r.compatible), "{name}");
            assert_eq!(
                report.no_fit_message.as_deref(),
                Some(EXPECTED_NO_FIT_MESSAGE),
                "{name}"
            );
        }

        let (small, tight, large) = (
            "gemma-4-12b-qat-q4",
            "qwen3.8-27b-q3-k-xl",
            "qwen3.8-27b-q4-k-m",
        );
        let nvidia = |name, tag, gib| probe_with_gpu(name, tag, None, gib, 32, 500);
        let mac = |name, tag, tier, gib| probe_with_gpu(name, tag, Some(tier), gib, gib, 500);
        let big_enough = [
            (nvidia("NVIDIA GeForce GTX 1080 Ti", "sm_61", 11), small),
            (nvidia("NVIDIA GeForce RTX 4070", "sm_89", 12), small),
            (nvidia("NVIDIA GeForce RTX 5080", "sm_120", 16), tight),
            (nvidia("NVIDIA RTX A4500", "sm_86", 20), tight),
            (nvidia("NVIDIA GeForce RTX 4090", "sm_89", 24), large),
            (nvidia("NVIDIA GeForce RTX 5090", "sm_120", 32), large),
            (nvidia("NVIDIA RTX PRO 6000", "sm_120", 96), large),
            (mac("Apple M1", "apple_m1", "m1", 16), small),
            (mac("Apple M3 Pro", "apple_m3", "m3_pro", 18), small),
            (mac("Apple M4 Pro", "apple_m4", "m4_pro", 24), small),
            (mac("Apple M2 Max", "apple_m2", "m2_max", 32), tight),
            (mac("Apple M4 Max", "apple_m4", "m4_max", 64), large),
        ];
        for (probe, best) in &big_enough {
            let report = evaluate_hardware_recommendations(probe, &ds);
            let name = &probe.gpus[0].name;
            let first = &report.packs[0];
            assert_eq!(first.pack.pack_id, *best, "{name}");
            assert!(first.compatible && first.recommended, "{name}");
            assert!(report.no_fit_message.is_none(), "{name}");
        }
    }

    #[tokio::test]
    async fn older_published_dataset_does_not_replace_a_newer_bundled_one() {
        let _guard = env_lock().lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let data_dir = temp_dir.path();
        let bundled = load_bundled_dataset().unwrap();

        // The dataset published before Bonsai was retired.
        let mut old_ds = bundled.clone();
        old_ds.dataset_version = "2026.12.21.1".to_string();
        old_ds.packs[0].pack_id = "bonsai-27b-q1_0".to_string();
        for tier in &mut old_ds.hardware_tiers {
            tier.recommended_pack_ids = vec!["bonsai-27b-q1_0".to_string()];
        }
        validate_dataset(&old_ds).unwrap();
        let body = serde_json::to_string_pretty(&old_ds).unwrap();
        let (url, server_handle) = spawn_mock_dataset_server(body, "\"v2026-12-21-1\"").await;

        std::env::remove_var(ENV_OFFLINE);
        std::env::set_var(ENV_NETWORK_METERED, "0");
        std::env::set_var(ENV_RECOMMENDATIONS_URL, &url);

        let outcome = maybe_refresh_recommendations(data_dir, None, true)
            .await
            .unwrap();

        std::env::remove_var(ENV_NETWORK_METERED);
        std::env::remove_var(ENV_RECOMMENDATIONS_URL);
        server_handle.abort();

        assert!(!outcome.refreshed);
        assert!(!outcome.offline_fallback);
        assert_eq!(outcome.dataset, bundled);
        assert!(!data_dir.join(RECOMMENDATIONS_FILE).exists());
        // The check still counts, so the next one waits a week.
        let meta = load_meta(data_dir).unwrap();
        assert_eq!(meta.dataset_version, bundled.dataset_version);
        assert!(current_unix_secs().saturating_sub(meta.last_checked_unix) < 60);
    }

    #[tokio::test]
    async fn weekly_wifi_refresh_updates_without_rebuild() {
        let _guard = env_lock().lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let data_dir = temp_dir.path();

        let mut updated_ds = load_bundled_dataset().unwrap();
        updated_ds.dataset_version = "2099.01.07.1".to_string();
        updated_ds.packs[0].plain_note =
            "Updated via weekly Wi-Fi dataset refresh without rebuild.".to_string();
        let body = serde_json::to_string_pretty(&updated_ds).unwrap();

        let (url, server_handle) = spawn_mock_dataset_server(body, "\"v2099-01-07-1\"").await;

        std::env::remove_var(ENV_OFFLINE);
        std::env::set_var(ENV_RECOMMENDATIONS_URL, &url);

        // 1. Metered connection skips refresh without error.
        std::env::set_var(ENV_NETWORK_METERED, "1");
        let metered_outcome = maybe_refresh_recommendations(data_dir, None, true)
            .await
            .unwrap();
        assert!(metered_outcome.skipped_metered);
        assert!(!metered_outcome.refreshed);
        assert_eq!(metered_outcome.source, DatasetSource::Bundled);
        assert!(!data_dir.join(RECOMMENDATIONS_FILE).exists());

        // 2. Unmetered Wi-Fi + stale (> 7 days) metadata updates cached dataset atomically.
        let stale_meta = RecommendationMeta {
            last_checked_unix: current_unix_secs().saturating_sub(WEEKLY_REFRESH_SECS + 60),
            dataset_version: load_bundled_dataset().unwrap().dataset_version,
            etag: None,
            source_url: url.clone(),
        };
        atomic_write_json(&data_dir.join(RECOMMENDATIONS_META_FILE), &stale_meta).unwrap();

        std::env::set_var(ENV_NETWORK_METERED, "0");
        let refreshed_outcome = maybe_refresh_recommendations(data_dir, None, false)
            .await
            .unwrap();
        assert!(refreshed_outcome.refreshed);
        assert!(!refreshed_outcome.skipped_metered);
        assert_eq!(refreshed_outcome.source, DatasetSource::Cached);
        assert_eq!(refreshed_outcome.dataset.dataset_version, "2099.01.07.1");
        assert!(data_dir.join(RECOMMENDATIONS_FILE).is_file());

        // 3. Subsequent load picks up updated dataset without rebuild.
        let loaded = load_recommendations(data_dir).unwrap();
        assert_eq!(loaded.source, DatasetSource::Cached);
        assert_eq!(loaded.dataset.dataset_version, "2099.01.07.1");
        assert_eq!(
            loaded.dataset.packs[0].plain_note,
            "Updated via weekly Wi-Fi dataset refresh without rebuild."
        );

        // 4. Forced check within ETag window receives 304 Not Modified cleanly.
        let etag_outcome = maybe_refresh_recommendations(data_dir, None, true)
            .await
            .unwrap();
        assert!(!etag_outcome.refreshed);
        assert_eq!(etag_outcome.dataset.dataset_version, "2099.01.07.1");

        std::env::remove_var(ENV_NETWORK_METERED);
        std::env::remove_var(ENV_RECOMMENDATIONS_URL);
        server_handle.abort();
    }

    #[tokio::test]
    async fn offline_launch_uses_last_fetched_copy_without_errors() {
        let _guard = env_lock().lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let data_dir = temp_dir.path();

        let mut cached_ds = load_bundled_dataset().unwrap();
        cached_ds.dataset_version = "2099.02.01.1".to_string();
        cached_ds.packs[0].plain_note = "Last fetched offline copy.".to_string();
        atomic_write_json(&data_dir.join(RECOMMENDATIONS_FILE), &cached_ds).unwrap();
        atomic_write_json(
            &data_dir.join(RECOMMENDATIONS_META_FILE),
            &RecommendationMeta {
                last_checked_unix: 1,
                dataset_version: "2099.02.01.1".to_string(),
                etag: Some("\"cached\"".to_string()),
                source_url: "http://127.0.0.1:9/unreachable".to_string(),
            },
        )
        .unwrap();

        // Case A: Explicit MODESTY_OFFLINE=1 uses cached copy cleanly with zero error.
        std::env::set_var(ENV_OFFLINE, "1");
        std::env::set_var(ENV_NETWORK_METERED, "0");
        std::env::set_var(ENV_RECOMMENDATIONS_URL, "http://127.0.0.1:9/unreachable");

        let offline_outcome = maybe_refresh_recommendations(data_dir, None, true)
            .await
            .unwrap();
        assert!(offline_outcome.offline_fallback);
        assert!(offline_outcome.refresh_error.is_none());
        assert_eq!(offline_outcome.source, DatasetSource::Cached);
        assert_eq!(offline_outcome.dataset.dataset_version, "2099.02.01.1");

        // Case B: Network unreachable even without MODESTY_OFFLINE=1 still falls back cleanly.
        std::env::remove_var(ENV_OFFLINE);
        let unreachable_outcome = maybe_refresh_recommendations(data_dir, None, true)
            .await
            .unwrap();
        assert!(unreachable_outcome.offline_fallback);
        assert!(unreachable_outcome.refresh_error.is_none());
        assert_eq!(unreachable_outcome.source, DatasetSource::Cached);
        assert_eq!(
            unreachable_outcome.dataset.packs[0].plain_note,
            "Last fetched offline copy."
        );

        std::env::remove_var(ENV_NETWORK_METERED);
        std::env::remove_var(ENV_RECOMMENDATIONS_URL);
    }

    #[test]
    fn validate_dataset_rejects_unsafe_filename_and_subpath() {
        let base = load_bundled_dataset().unwrap();
        let unsafe_cases = [
            ("..", "GoodPack.basalt"),
            (".", "GoodPack.basalt"),
            ("../escape.basalt", "GoodPack.basalt"),
            ("sub/pack.basalt", "GoodPack.basalt"),
            ("sub\\pack.basalt", "GoodPack.basalt"),
            ("GoodPack.basalt", "../escape.basalt"),
            ("GoodPack.basalt", "dir/../escape.basalt"),
            ("GoodPack.basalt", "/abs.basalt"),
            ("GoodPack.basalt", "dir\\escape.basalt"),
        ];
        for (filename, hf_subpath) in unsafe_cases {
            let mut ds = base.clone();
            ds.packs[0].filename = filename.to_string();
            ds.packs[0].hf_subpath = hf_subpath.to_string();
            assert!(
                validate_dataset(&ds).is_err(),
                "expected validate_dataset to reject filename={filename:?}, hf_subpath={hf_subpath:?}"
            );
        }
    }

    #[tokio::test]
    async fn corrupted_cache_ignores_stale_etag_and_refetches() {
        let _guard = env_lock().lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let data_dir = temp_dir.path();

        let mut fresh_ds = load_bundled_dataset().unwrap();
        fresh_ds.dataset_version = "2099.03.15.1".to_string();
        fresh_ds.packs[0].plain_note = "Recovered after corrupted cache.".to_string();
        let body = serde_json::to_string_pretty(&fresh_ds).unwrap();
        let etag = "\"v2099-03-15-1\"";

        let (url, server_handle) = spawn_mock_dataset_server(body, etag).await;

        // Corrupt cached dataset JSON, while leaving intact meta.json carrying the server's ETag.
        fs::write(data_dir.join(RECOMMENDATIONS_FILE), "{not valid json!!!").unwrap();
        atomic_write_json(
            &data_dir.join(RECOMMENDATIONS_META_FILE),
            &RecommendationMeta {
                last_checked_unix: 1,
                dataset_version: "2099.03.15.1".to_string(),
                etag: Some(etag.to_string()),
                source_url: url.clone(),
            },
        )
        .unwrap();

        std::env::remove_var(ENV_OFFLINE);
        std::env::set_var(ENV_NETWORK_METERED, "0");
        std::env::set_var(ENV_RECOMMENDATIONS_URL, &url);

        let outcome = maybe_refresh_recommendations(data_dir, None, false)
            .await
            .unwrap();
        assert!(
            outcome.refreshed,
            "corrupted cache must refetch instead of sticking on 304"
        );
        assert_eq!(outcome.source, DatasetSource::Cached);
        assert_eq!(outcome.dataset.dataset_version, "2099.03.15.1");
        assert_eq!(
            outcome.dataset.packs[0].plain_note,
            "Recovered after corrupted cache."
        );

        let repaired = load_recommendations(data_dir).unwrap();
        assert_eq!(repaired.source, DatasetSource::Cached);
        assert_eq!(repaired.dataset.dataset_version, "2099.03.15.1");

        std::env::remove_var(ENV_NETWORK_METERED);
        std::env::remove_var(ENV_RECOMMENDATIONS_URL);
        server_handle.abort();
    }
}
