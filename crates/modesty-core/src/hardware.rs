//! Cross-platform hardware inspection for MOD-871 first-run model sizing.
//!
//! Probes CPU, RAM, GPUs (NVIDIA CUDA via `nvidia-smi`, Apple Silicon Metal via `sysctl`),
//! and target disk free space without bundling any external dependencies.
//! Supports deterministic testing via the `MODESTY_MOCK_HARDWARE_JSON` environment variable
//! and the `HardwareProbeSource` trait.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub type ProbeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const ENV_MOCK_HARDWARE_JSON: &str = "MODESTY_MOCK_HARDWARE_JSON";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CpuProbe {
    pub model: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RamProbe {
    pub total_mib: u64,
    pub available_mib: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GpuProbe {
    pub name: String,
    pub vendor: String,
    pub backend: String,
    #[serde(default)]
    pub arch_tag: Option<String>,
    #[serde(default)]
    pub mac_silicon_tier: Option<String>,
    pub vram_total_mib: u64,
    pub vram_free_mib: u64,
    #[serde(default)]
    pub compute_cap: Option<String>,
    #[serde(default)]
    pub driver_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiskProbe {
    pub target_path: PathBuf,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HardwareProfileProbe {
    pub os: String,
    pub arch: String,
    pub cpu: CpuProbe,
    pub ram: RamProbe,
    pub gpus: Vec<GpuProbe>,
    pub disk: DiskProbe,
}

impl HardwareProfileProbe {
    pub fn total_ram_gib(&self) -> f64 {
        self.ram.total_mib as f64 / 1024.0
    }

    pub fn available_ram_gib(&self) -> f64 {
        self.ram.available_mib as f64 / 1024.0
    }

    pub fn free_disk_gib(&self) -> f64 {
        self.disk.free_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }

    pub fn total_disk_gib(&self) -> f64 {
        self.disk.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }

    /// Primary GPU if present, choosing the GPU with the largest total VRAM.
    pub fn primary_gpu(&self) -> Option<&GpuProbe> {
        self.gpus.iter().max_by_key(|gpu| gpu.vram_total_mib)
    }
}

pub trait HardwareProbeSource: Send + Sync {
    fn probe<'a>(&'a self, target_path: &'a Path) -> ProbeFuture<'a, Result<HardwareProfileProbe>>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NativeHardwareProbe;

impl HardwareProbeSource for NativeHardwareProbe {
    fn probe<'a>(&'a self, target_path: &'a Path) -> ProbeFuture<'a, Result<HardwareProfileProbe>> {
        Box::pin(async move { collect_hardware_profile(target_path).await })
    }
}

#[derive(Debug, Clone)]
pub struct MockHardwareProbe {
    pub snapshot: HardwareProfileProbe,
}

impl HardwareProbeSource for MockHardwareProbe {
    fn probe<'a>(&'a self, target_path: &'a Path) -> ProbeFuture<'a, Result<HardwareProfileProbe>> {
        Box::pin(async move {
            let mut out = self.snapshot.clone();
            if out.disk.target_path.as_os_str().is_empty() {
                out.disk.target_path = target_path.to_path_buf();
            }
            Ok(out)
        })
    }
}

/// Collect the current machine hardware profile, honoring `MODESTY_MOCK_HARDWARE_JSON`
/// when set for deterministic verification.
pub async fn collect_hardware_profile(target_path: &Path) -> Result<HardwareProfileProbe> {
    if let Ok(raw_mock) = std::env::var(ENV_MOCK_HARDWARE_JSON) {
        let trimmed = raw_mock.trim();
        if !trimmed.is_empty() {
            let mut parsed: HardwareProfileProbe = serde_json::from_str(trimmed)
                .context("MODESTY_MOCK_HARDWARE_JSON is not valid HardwareProfileProbe JSON")?;
            if parsed.disk.target_path.as_os_str().is_empty() {
                parsed.disk.target_path = target_path.to_path_buf();
            }
            return Ok(parsed);
        }
    }

    collect_native_hardware_profile(target_path).await
}

async fn run_cmd(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Convert CUDA compute capability (for example `"12.0"` or `"8.6"`) to `sm_120` / `sm_86`.
pub fn normalize_sm_tag(compute_cap: &str) -> Option<String> {
    let cleaned = compute_cap.trim();
    if cleaned.is_empty() {
        return None;
    }
    if let Some((major, minor)) = cleaned.split_once('.') {
        let maj = major.trim().parse::<u32>().ok()?;
        let min = minor.trim().parse::<u32>().ok()?;
        return Some(format!("sm_{maj}{min}"));
    }
    let digits: String = cleaned.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(format!("sm_{digits}"))
    }
}

/// Infer Apple Silicon tier (`m4_max`, `m4_pro`, `m4`, `m3_max`, `m3_pro`, `m3`, `m2`, `m1`, etc.).
pub fn infer_mac_silicon_tier(brand: &str) -> Option<String> {
    let lower = brand.to_ascii_lowercase();
    for gen_tag in ["m4", "m3", "m2", "m1"] {
        if lower.contains(gen_tag) {
            for suffix in ["ultra", "max", "pro"] {
                if lower.contains(suffix) {
                    return Some(format!("{gen_tag}_{suffix}"));
                }
            }
            return Some(gen_tag.to_string());
        }
    }
    None
}

/// Infer the Barbatos arch tag (`apple_m4`, `apple_m3`, `apple_m2`, `apple_m1`) from a Mac silicon tier.
pub fn apple_arch_tag_from_tier(tier: &str) -> String {
    if let Some((gen_tag, _)) = tier.split_once('_') {
        format!("apple_{gen_tag}")
    } else {
        format!("apple_{tier}")
    }
}

/// Parse `nvidia-smi --query-gpu=name,memory.total,memory.free,driver_version,compute_cap --format=csv,noheader,nounits`.
pub fn parse_nvidia_smi_probe_csv(raw: &str, host_ram_mib: u64) -> Vec<GpuProbe> {
    let mut gpus = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        if parts.len() < 5 {
            continue;
        }
        let cap_idx = parts.len() - 1;
        let drv_idx = parts.len() - 2;
        let free_idx = parts.len() - 3;
        let total_idx = parts.len() - 4;
        let name = parts[..total_idx].join(", ");
        let parse_mib = |raw_val: &str| -> Option<u64> {
            raw_val
                .trim_end_matches("MiB")
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| *v >= 0.0)
                .map(|v| v.round() as u64)
        };
        let compute_cap = {
            let v = parts[cap_idx].trim();
            if v.is_empty() || v.starts_with('[') {
                None
            } else {
                Some(v.to_string())
            }
        };
        let driver_version = {
            let v = parts[drv_idx].trim();
            if v.is_empty() || v.starts_with('[') {
                None
            } else {
                Some(v.to_string())
            }
        };
        let arch_tag = compute_cap.as_deref().and_then(normalize_sm_tag);
        let is_unified_nvidia = name.to_ascii_lowercase().contains("gb10")
            || name.to_ascii_lowercase().contains("dgx spark")
            || arch_tag.as_deref() == Some("sm_121");
        let vram_total_mib =
            parse_mib(parts[total_idx]).unwrap_or(if is_unified_nvidia { host_ram_mib } else { 0 });
        let vram_free_mib = parse_mib(parts[free_idx]).unwrap_or(vram_total_mib);

        gpus.push(GpuProbe {
            name: if name.is_empty() {
                "NVIDIA GPU".to_string()
            } else {
                name
            },
            vendor: "nvidia".to_string(),
            backend: "cuda".to_string(),
            arch_tag,
            mac_silicon_tier: None,
            vram_total_mib,
            vram_free_mib,
            compute_cap,
            driver_version,
        });
    }
    gpus
}

/// Parse `/proc/cpuinfo` into a `CpuProbe`.
pub fn parse_proc_cpuinfo(raw: &str) -> CpuProbe {
    let mut model: Option<String> = None;
    let mut logical_cores: u32 = 0;
    let mut physical_pairs: HashSet<(String, String)> = HashSet::new();
    let mut current_phys: Option<String> = None;
    let mut current_core: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let (Some(p), Some(c)) = (current_phys.take(), current_core.take()) {
                physical_pairs.insert((p, c));
            }
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(':') {
            let k = key.trim();
            let v = val.trim();
            if k == "processor" {
                logical_cores = logical_cores.saturating_add(1);
            } else if model.is_none()
                && (k == "model name" || k == "Hardware" || k == "Processor" || k == "cpu model")
                && !v.is_empty()
            {
                model = Some(v.to_string());
            } else if k == "physical id" {
                current_phys = Some(v.to_string());
            } else if k == "core id" {
                current_core = Some(v.to_string());
            }
        }
    }
    if let (Some(p), Some(c)) = (current_phys, current_core) {
        physical_pairs.insert((p, c));
    }

    let fallback_logical = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let logical = if logical_cores > 0 {
        logical_cores
    } else {
        fallback_logical
    };
    let physical = if !physical_pairs.is_empty() {
        physical_pairs.len() as u32
    } else {
        logical
    };

    CpuProbe {
        model: model.unwrap_or_else(|| format!("{} CPU", std::env::consts::ARCH)),
        physical_cores: physical,
        logical_cores: logical,
    }
}

/// Parse `/proc/meminfo` into a `RamProbe` (MiB).
pub fn parse_proc_meminfo_mib(raw: &str) -> Option<RamProbe> {
    let mut total_kib: Option<u64> = None;
    let mut avail_kib: Option<u64> = None;
    let mut free_kib: Option<u64> = None;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kib = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemFree:") {
            free_kib = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
    }
    let total = total_kib?;
    let avail = avail_kib.or(free_kib).unwrap_or(0).min(total);
    Some(RamProbe {
        total_mib: total / 1024,
        available_mib: avail / 1024,
    })
}

/// Parse macOS `vm_stat` output to estimate available memory in MiB.
pub fn parse_macos_vm_stat_available_mib(raw: &str, total_mib: u64) -> u64 {
    let mut page_size: u64 = 16384;
    if let Some(first) = raw.lines().next() {
        if let Some(pos) = first.find("page size of ") {
            let rest = &first[pos + "page size of ".len()..];
            if let Some(num) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                page_size = num;
            }
        }
    }
    let mut free_pages: u64 = 0;
    let mut inactive_pages: u64 = 0;
    let mut speculative_pages: u64 = 0;
    for line in raw.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let count = val.trim().trim_end_matches('.').parse::<u64>().unwrap_or(0);
        match key.trim() {
            "Pages free" => free_pages = count,
            "Pages inactive" => inactive_pages = count,
            "Pages speculative" => speculative_pages = count,
            _ => {}
        }
    }
    let avail_bytes = free_pages
        .saturating_add(inactive_pages)
        .saturating_add(speculative_pages)
        .saturating_mul(page_size);
    (avail_bytes / (1024 * 1024)).min(total_mib)
}

/// Parse `df -P -k <path>` into `(total_bytes, free_bytes)`.
pub fn parse_df_posix_bytes(raw: &str) -> Option<(u64, u64)> {
    let data_line = raw.lines().nth(1)?;
    let cols: Vec<&str> = data_line.split_whitespace().collect();
    let (blocks_idx, avail_idx) = if cols.len() >= 6 {
        (1, 3)
    } else if cols.len() == 5 {
        (0, 2)
    } else {
        return None;
    };
    let total_kib = cols[blocks_idx].parse::<u64>().ok()?;
    let avail_kib = cols[avail_idx].parse::<u64>().ok()?;
    Some((
        total_kib.saturating_mul(1024),
        avail_kib.saturating_mul(1024),
    ))
}

fn existing_disk_probe_path(target_path: &Path) -> PathBuf {
    let mut current = if target_path.as_os_str().is_empty() {
        Path::new("/")
    } else {
        target_path
    };
    loop {
        if current.exists() {
            return current.to_path_buf();
        }
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent,
            _ => return PathBuf::from("/"),
        }
    }
}

async fn collect_native_hardware_profile(target_path: &Path) -> Result<HardwareProfileProbe> {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let fallback_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);

    let (cpu, ram, disk) = if os == "macos" {
        collect_macos_host_stats(target_path, fallback_cores).await
    } else if os == "windows" {
        collect_windows_host_stats(target_path, fallback_cores).await
    } else {
        collect_linux_host_stats(target_path, fallback_cores).await
    };

    let mut gpus = Vec::new();
    if let Some(smi_out) = run_cmd(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total,memory.free,driver_version,compute_cap",
            "--format=csv,noheader,nounits",
        ],
        PROBE_TIMEOUT,
    )
    .await
    {
        gpus = parse_nvidia_smi_probe_csv(&smi_out, ram.total_mib);
    }

    if gpus.is_empty() && os == "macos" {
        if let Some(tier) = infer_mac_silicon_tier(&cpu.model) {
            let arch_tag = apple_arch_tag_from_tier(&tier);
            gpus.push(GpuProbe {
                name: cpu.model.clone(),
                vendor: "apple".to_string(),
                backend: "metal".to_string(),
                arch_tag: Some(arch_tag),
                mac_silicon_tier: Some(tier),
                vram_total_mib: ram.total_mib,
                vram_free_mib: ram.available_mib,
                compute_cap: None,
                driver_version: None,
            });
        } else if arch == "aarch64" {
            gpus.push(GpuProbe {
                name: cpu.model.clone(),
                vendor: "apple".to_string(),
                backend: "metal".to_string(),
                arch_tag: Some("apple_m1".to_string()),
                mac_silicon_tier: Some("m1".to_string()),
                vram_total_mib: ram.total_mib,
                vram_free_mib: ram.available_mib,
                compute_cap: None,
                driver_version: None,
            });
        }
    }

    Ok(HardwareProfileProbe {
        os,
        arch,
        cpu,
        ram,
        gpus,
        disk,
    })
}

async fn collect_linux_host_stats(
    target_path: &Path,
    fallback_cores: u32,
) -> (CpuProbe, RamProbe, DiskProbe) {
    let cpu = match std::fs::read_to_string("/proc/cpuinfo") {
        Ok(raw) => parse_proc_cpuinfo(&raw),
        Err(_) => CpuProbe {
            model: format!("{} CPU", std::env::consts::ARCH),
            physical_cores: fallback_cores,
            logical_cores: fallback_cores,
        },
    };
    let ram = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|raw| parse_proc_meminfo_mib(&raw))
        .unwrap_or(RamProbe {
            total_mib: 0,
            available_mib: 0,
        });
    let probe_dir = existing_disk_probe_path(target_path);
    let probe_dir_str = probe_dir.to_string_lossy().to_string();
    let (total_bytes, free_bytes) = run_cmd("df", &["-P", "-k", &probe_dir_str], PROBE_TIMEOUT)
        .await
        .and_then(|raw| parse_df_posix_bytes(&raw))
        .unwrap_or((0, 0));

    (
        cpu,
        ram,
        DiskProbe {
            target_path: target_path.to_path_buf(),
            total_bytes,
            free_bytes,
        },
    )
}

async fn collect_macos_host_stats(
    target_path: &Path,
    fallback_cores: u32,
) -> (CpuProbe, RamProbe, DiskProbe) {
    let (brand_out, mem_out, phys_out, log_out, vm_out) = tokio::join!(
        run_cmd("sysctl", &["-n", "machdep.cpu.brand_string"], PROBE_TIMEOUT),
        run_cmd("sysctl", &["-n", "hw.memsize"], PROBE_TIMEOUT),
        run_cmd("sysctl", &["-n", "hw.physicalcpu"], PROBE_TIMEOUT),
        run_cmd("sysctl", &["-n", "hw.logicalcpu"], PROBE_TIMEOUT),
        run_cmd("vm_stat", &[], PROBE_TIMEOUT),
    );
    let model = brand_out
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Apple Silicon".to_string());
    let physical_cores = phys_out
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(fallback_cores);
    let logical_cores = log_out
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(fallback_cores);
    let total_mib = mem_out
        .and_then(|s| s.parse::<u64>().ok())
        .map(|bytes| bytes / (1024 * 1024))
        .unwrap_or(0);
    let available_mib = vm_out
        .map(|raw| parse_macos_vm_stat_available_mib(&raw, total_mib))
        .unwrap_or(total_mib / 2);

    let probe_dir = existing_disk_probe_path(target_path);
    let probe_dir_str = probe_dir.to_string_lossy().to_string();
    let (total_bytes, free_bytes) = run_cmd("df", &["-P", "-k", &probe_dir_str], PROBE_TIMEOUT)
        .await
        .and_then(|raw| parse_df_posix_bytes(&raw))
        .unwrap_or((0, 0));

    (
        CpuProbe {
            model,
            physical_cores,
            logical_cores,
        },
        RamProbe {
            total_mib,
            available_mib,
        },
        DiskProbe {
            target_path: target_path.to_path_buf(),
            total_bytes,
            free_bytes,
        },
    )
}

async fn collect_windows_host_stats(
    target_path: &Path,
    fallback_cores: u32,
) -> (CpuProbe, RamProbe, DiskProbe) {
    let probe_path = if target_path.as_os_str().is_empty() {
        Path::new("C:\\")
    } else {
        target_path
    };
    let drive_letter = probe_path
        .to_string_lossy()
        .chars()
        .next()
        .filter(|c| c.is_ascii_alphabetic())
        .unwrap_or('C');

    let script = format!(
        "$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1 Name,NumberOfCores,NumberOfLogicalProcessors; \
         $os = Get-CimInstance Win32_OperatingSystem | Select-Object TotalVisibleMemorySize,FreePhysicalMemory; \
         $disk = Get-CimInstance Win32_LogicalDisk -Filter \"DeviceID='{drive_letter}:'\" | Select-Object Size,FreeSpace; \
         @{{ cpu_model=$cpu.Name; phys=$cpu.NumberOfCores; log=$cpu.NumberOfLogicalProcessors; \
             ram_tot_kib=$os.TotalVisibleMemorySize; ram_free_kib=$os.FreePhysicalMemory; \
             disk_tot=$disk.Size; disk_free=$disk.FreeSpace }} | ConvertTo-Json -Compress"
    );

    if let Some(json_out) = run_cmd(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        PROBE_TIMEOUT,
    )
    .await
    {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json_out) {
            let model = val
                .get("cpu_model")
                .and_then(|v| v.as_str())
                .unwrap_or("x86_64 CPU")
                .trim()
                .to_string();
            let physical_cores = val
                .get("phys")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
                .unwrap_or(fallback_cores);
            let logical_cores = val
                .get("log")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
                .unwrap_or(fallback_cores);
            let total_mib = val
                .get("ram_tot_kib")
                .and_then(|v| v.as_u64())
                .map(|k| k / 1024)
                .unwrap_or(0);
            let available_mib = val
                .get("ram_free_kib")
                .and_then(|v| v.as_u64())
                .map(|k| k / 1024)
                .unwrap_or(0);
            let total_bytes = val.get("disk_tot").and_then(|v| v.as_u64()).unwrap_or(0);
            let free_bytes = val.get("disk_free").and_then(|v| v.as_u64()).unwrap_or(0);
            return (
                CpuProbe {
                    model,
                    physical_cores,
                    logical_cores,
                },
                RamProbe {
                    total_mib,
                    available_mib,
                },
                DiskProbe {
                    target_path: target_path.to_path_buf(),
                    total_bytes,
                    free_bytes,
                },
            );
        }
    }

    (
        CpuProbe {
            model: format!("{} CPU", std::env::consts::ARCH),
            physical_cores: fallback_cores,
            logical_cores: fallback_cores,
        },
        RamProbe {
            total_mib: 0,
            available_mib: 0,
        },
        DiskProbe {
            target_path: target_path.to_path_buf(),
            total_bytes: 0,
            free_bytes: 0,
        },
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::OnceLock;

    pub(crate) fn env_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    #[test]
    fn parse_nvidia_smi_probe_rows() {
        let csv = "\
NVIDIA RTX PRO 6000 Blackwell Workstation Edition, 97887, 94000, 580.95.05, 12.0
NVIDIA GeForce RTX 3060, 12288, 11800, 560.35.03, 8.6
NVIDIA GB10, [N/A], [N/A], 580.95.05, 12.1
";
        let gpus = parse_nvidia_smi_probe_csv(csv, 131072);
        assert_eq!(gpus.len(), 3);

        assert_eq!(
            gpus[0].name,
            "NVIDIA RTX PRO 6000 Blackwell Workstation Edition"
        );
        assert_eq!(gpus[0].arch_tag.as_deref(), Some("sm_120"));
        assert_eq!(gpus[0].vram_total_mib, 97887);
        assert_eq!(gpus[0].backend, "cuda");

        assert_eq!(gpus[1].name, "NVIDIA GeForce RTX 3060");
        assert_eq!(gpus[1].arch_tag.as_deref(), Some("sm_86"));
        assert_eq!(gpus[1].vram_total_mib, 12288);

        assert_eq!(gpus[2].name, "NVIDIA GB10");
        assert_eq!(gpus[2].arch_tag.as_deref(), Some("sm_121"));
        assert_eq!(gpus[2].vram_total_mib, 131072);
    }

    #[test]
    fn parse_apple_silicon_tiers() {
        assert_eq!(
            infer_mac_silicon_tier("Apple M4 Pro").as_deref(),
            Some("m4_pro")
        );
        assert_eq!(
            infer_mac_silicon_tier("Apple M4 Max").as_deref(),
            Some("m4_max")
        );
        assert_eq!(infer_mac_silicon_tier("Apple M4").as_deref(), Some("m4"));
        assert_eq!(
            infer_mac_silicon_tier("Apple M3 Max").as_deref(),
            Some("m3_max")
        );
        assert_eq!(infer_mac_silicon_tier("Apple M1").as_deref(), Some("m1"));
        assert_eq!(infer_mac_silicon_tier("AMD Ryzen 9 7950X"), None);
        assert_eq!(apple_arch_tag_from_tier("m4_pro"), "apple_m4");
    }

    #[test]
    fn parse_linux_proc_files_and_df() {
        let cpuinfo = "\
processor\t: 0
model name\t: AMD Ryzen Threadripper 7970X 32-Cores
physical id\t: 0
core id\t\t: 0

processor\t: 1
model name\t: AMD Ryzen Threadripper 7970X 32-Cores
physical id\t: 0
core id\t\t: 1
";
        let cpu = parse_proc_cpuinfo(cpuinfo);
        assert_eq!(cpu.model, "AMD Ryzen Threadripper 7970X 32-Cores");
        assert_eq!(cpu.physical_cores, 2);
        assert_eq!(cpu.logical_cores, 2);

        let meminfo = "MemTotal:       65536000 kB\nMemFree:         2000000 kB\nMemAvailable:   48000000 kB\n";
        let ram = parse_proc_meminfo_mib(meminfo).unwrap();
        assert_eq!(ram.total_mib, 64000);
        assert_eq!(ram.available_mib, 46875);

        let df_out = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n/dev/nvme0n1p2   976762584 200000000 776762584      21% /\n";
        let (tot, free) = parse_df_posix_bytes(df_out).unwrap();
        assert_eq!(tot, 976_762_584 * 1024);
        assert_eq!(free, 776_762_584 * 1024);
    }

    #[tokio::test]
    async fn mock_hardware_env_seam_profiles() {
        let _guard = env_lock().lock().await;
        let profiles = [
            HardwareProfileProbe {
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
                    vram_free_mib: 96000,
                    compute_cap: Some("12.0".to_string()),
                    driver_version: Some("580.95.05".to_string()),
                }],
                disk: DiskProbe {
                    target_path: PathBuf::new(),
                    total_bytes: 1_000_000_000_000,
                    free_bytes: 500_000_000_000,
                },
            },
            HardwareProfileProbe {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu: CpuProbe {
                    model: "Intel Core i5-12400".to_string(),
                    physical_cores: 6,
                    logical_cores: 12,
                },
                ram: RamProbe {
                    total_mib: 32768,
                    available_mib: 26000,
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
            },
            HardwareProfileProbe {
                os: "macos".to_string(),
                arch: "aarch64".to_string(),
                cpu: CpuProbe {
                    model: "Apple M4 Pro".to_string(),
                    physical_cores: 14,
                    logical_cores: 14,
                },
                ram: RamProbe {
                    total_mib: 24576,
                    available_mib: 20480,
                },
                gpus: vec![GpuProbe {
                    name: "Apple M4 Pro".to_string(),
                    vendor: "apple".to_string(),
                    backend: "metal".to_string(),
                    arch_tag: Some("apple_m4".to_string()),
                    mac_silicon_tier: Some("m4_pro".to_string()),
                    vram_total_mib: 24576,
                    vram_free_mib: 20480,
                    compute_cap: None,
                    driver_version: None,
                }],
                disk: DiskProbe {
                    target_path: PathBuf::from("/Users/test"),
                    total_bytes: 1_000_000_000_000,
                    free_bytes: 300_000_000_000,
                },
            },
            HardwareProfileProbe {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpu: CpuProbe {
                    model: "Generic x86_64 CPU".to_string(),
                    physical_cores: 8,
                    logical_cores: 16,
                },
                ram: RamProbe {
                    total_mib: 16384,
                    available_mib: 14000,
                },
                gpus: Vec::new(),
                disk: DiskProbe {
                    target_path: PathBuf::from("/tmp"),
                    total_bytes: 256_000_000_000,
                    free_bytes: 100_000_000_000,
                },
            },
        ];

        for expected in profiles {
            let json = serde_json::to_string(&expected).unwrap();
            std::env::set_var(ENV_MOCK_HARDWARE_JSON, &json);
            let actual = collect_hardware_profile(Path::new("/tmp/barbatos-packs"))
                .await
                .unwrap();
            assert_eq!(actual.cpu, expected.cpu);
            assert_eq!(actual.ram, expected.ram);
            assert_eq!(actual.gpus, expected.gpus);
            if expected.disk.target_path.as_os_str().is_empty() {
                assert_eq!(
                    actual.disk.target_path,
                    PathBuf::from("/tmp/barbatos-packs")
                );
            }
        }
        std::env::remove_var(ENV_MOCK_HARDWARE_JSON);
    }
}
