//! Native host hardware telemetry for Modesty's proprioception sense.
//!
//! Probes local hardware directly with tight per-probe timeouts so a slow or missing
//! sensor never stalls a turn prologue:
//! - GPU: `nvidia-smi` (temperature, VRAM used/total MiB, utilization, model name).
//!   Skipped while every NVIDIA adapter is runtime-suspended, so polling never wakes a
//!   sleeping laptop GPU.
//! - Disk: `df -P -k <path>` (POSIX portable KiB columns -> exact GB & Use%)
//! - Memory & Load: `/proc/meminfo` & `/proc/loadavg` on Linux (zero subprocess cost)
//! - Network mesh: `tailscale status --json` (online / total peers)

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::proprioception::ProprioceptionConfig;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuReading {
    pub name: String,
    pub temp_c: Option<i32>,
    pub vram_used_mib: u64,
    pub vram_total_mib: u64,
    pub util_pct: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiskReading {
    pub mount: String,
    pub total_gb: f64,
    pub used_gb: f64,
    pub free_gb: f64,
    pub use_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemoryReading {
    pub total_gb: f64,
    pub available_gb: f64,
    pub used_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoadReading {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkReading {
    pub tailscale_peers_online: usize,
    pub total_peers: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NativeHardwareSnapshot {
    pub gpus: Vec<GpuReading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskReading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryReading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load: Option<LoadReading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkReading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_error: Option<String>,
}

async fn run_cmd_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    let fut = cmd.output();
    match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(out)) if out.status.success() => {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Ok(Ok(out)) => Err(format!("{program} exited with {}", out.status)),
        Ok(Err(e)) => Err(format!("{program} unavailable: {e}")),
        Err(_) => Err(format!(
            "{program} timed out after {}ms",
            timeout.as_millis()
        )),
    }
}

/// Parse `nvidia-smi --query-gpu=temperature.gpu,memory.used,memory.total,utilization.gpu,name --format=csv,noheader`.
pub fn parse_nvidia_smi_csv(raw: &str) -> Vec<GpuReading> {
    let mut gpus = Vec::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        if parts.len() < 5 {
            continue;
        }
        let temp_c = parts[0].trim_end_matches('C').trim().parse::<i32>().ok();
        let used = parts[1].trim_end_matches("MiB").trim().parse::<u64>().ok();
        let total = parts[2].trim_end_matches("MiB").trim().parse::<u64>().ok();
        let util_pct = parts[3].trim_end_matches('%').trim().parse::<u32>().ok();
        let name = parts[4..].join(", ");
        if let (Some(vram_used_mib), Some(vram_total_mib)) = (used, total) {
            gpus.push(GpuReading {
                name: if name.is_empty() {
                    "GPU".to_string()
                } else {
                    name
                },
                temp_c,
                vram_used_mib,
                vram_total_mib,
                util_pct,
            });
        }
    }
    gpus
}

/// Parse `df -P -k <path>` output into a `DiskReading`.
pub fn parse_df_posix_k(raw: &str) -> Option<DiskReading> {
    let data_line = raw.lines().nth(1)?;
    let cols: Vec<&str> = data_line.split_whitespace().collect();
    // Standard POSIX `df -P -k` has 6 columns:
    // Filesystem 1024-blocks Used Available Capacity Mounted_on
    // Note: in some sandboxed filesystems the Filesystem column can be empty, shifting to 5 cols.
    let (blocks_idx, used_idx, avail_idx, cap_idx, mount_idx) = if cols.len() >= 6 {
        (1, 2, 3, 4, 5)
    } else if cols.len() == 5 {
        (0, 1, 2, 3, 4)
    } else {
        return None;
    };

    let total_kib = cols[blocks_idx].parse::<f64>().ok()?;
    let used_kib = cols[used_idx].parse::<f64>().ok()?;
    let avail_kib = cols[avail_idx].parse::<f64>().ok()?;
    let use_pct = cols[cap_idx]
        .trim_end_matches('%')
        .parse::<f64>()
        .unwrap_or_else(|_| {
            if total_kib > 0.0 {
                (used_kib / total_kib) * 100.0
            } else {
                0.0
            }
        });
    let mount = cols[mount_idx..].join(" ");
    const KIB_PER_GB: f64 = 1024.0 * 1024.0;
    Some(DiskReading {
        mount,
        total_gb: total_kib / KIB_PER_GB,
        used_gb: used_kib / KIB_PER_GB,
        free_gb: avail_kib / KIB_PER_GB,
        use_pct,
    })
}

/// Parse `/proc/meminfo` text into `MemoryReading`.
pub fn parse_proc_meminfo(raw: &str) -> Option<MemoryReading> {
    let mut total_kib: Option<f64> = None;
    let mut avail_kib: Option<f64> = None;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kib = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        }
        if total_kib.is_some() && avail_kib.is_some() {
            break;
        }
    }
    let total = total_kib?;
    if total <= 0.0 {
        return None;
    }
    let avail = avail_kib.unwrap_or(0.0).min(total);
    const KIB_PER_GB: f64 = 1024.0 * 1024.0;
    Some(MemoryReading {
        total_gb: total / KIB_PER_GB,
        available_gb: avail / KIB_PER_GB,
        used_pct: ((total - avail) / total) * 100.0,
    })
}

/// Parse `/proc/loadavg` text into `LoadReading`.
pub fn parse_proc_loadavg(raw: &str) -> Option<LoadReading> {
    let mut parts = raw.split_whitespace();
    let one = parts.next()?.parse::<f64>().ok()?;
    let five = parts.next()?.parse::<f64>().ok()?;
    let fifteen = parts.next()?.parse::<f64>().ok()?;
    Some(LoadReading { one, five, fifteen })
}

/// Parse `tailscale status --json` (supports both modern `Peer` object map and legacy `Peers` array).
pub fn parse_tailscale_json(raw: &str) -> Option<NetworkReading> {
    let val: Value = serde_json::from_str(raw).ok()?;
    if let Some(map) = val.get("Peer").and_then(|v| v.as_object()) {
        let total = map.len();
        let online = map
            .values()
            .filter(|p| p.get("Online").and_then(|b| b.as_bool()).unwrap_or(false))
            .count();
        return Some(NetworkReading {
            tailscale_peers_online: online,
            total_peers: total,
        });
    }
    if let Some(arr) = val.get("Peers").and_then(|v| v.as_array()) {
        let total = arr.len();
        let online = arr
            .iter()
            .filter(|p| p.get("Online").and_then(|b| b.as_bool()).unwrap_or(false))
            .count();
        return Some(NetworkReading {
            tailscale_peers_online: online,
            total_peers: total,
        });
    }
    None
}

/// Linux sysfs directory that lists every PCI device.
const PCI_DEVICES_DIR: &str = "/sys/bus/pci/devices";
/// PCI vendor id of NVIDIA.
const NVIDIA_PCI_VENDOR: &str = "0x10de";
/// Reported in place of a GPU reading when the probe is skipped to leave the card asleep.
pub const GPU_ASLEEP_NOTE: &str = "asleep (left asleep, not probed)";

/// True when this host has at least one NVIDIA display adapter and every one of them is
/// runtime-suspended.
///
/// `nvidia-smi` wakes a suspended laptop GPU, which then draws several watts until it
/// suspends again. Measured on an RTX 4070 laptop, a probe every 30 seconds kept the card
/// awake 21 of 45 seconds. A suspended card has no load, VRAM use or heat worth reporting,
/// so the caller skips the probe. Hosts without runtime power management (desktops,
/// servers, non-Linux) never report `suspended` and are probed as before.
pub fn nvidia_gpus_all_suspended(pci_devices_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(pci_devices_dir) else {
        return false;
    };
    let mut found = false;
    for entry in entries.flatten() {
        let dev = entry.path();
        let attr = |name: &str| {
            std::fs::read_to_string(dev.join(name))
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default()
        };
        if attr("vendor") != NVIDIA_PCI_VENDOR {
            continue;
        }
        // PCI base class 0x03 is a display controller (VGA 0x0300, 3D 0x0302). This skips
        // the card's audio and USB functions, which keep their own power state.
        if !attr("class").starts_with("0x03") {
            continue;
        }
        found = true;
        if attr("power/runtime_status") != "suspended" {
            return false;
        }
    }
    found
}

/// Collect native hardware readings concurrently with tight per-probe timeouts.
/// Never fails; unavailable sensors populate their `*_error` field instead.
pub async fn collect_native_hardware(cwd: &str, timeout: Duration) -> NativeHardwareSnapshot {
    let disk_target = if !cwd.trim().is_empty() && std::path::Path::new(cwd).exists() {
        cwd
    } else {
        "/"
    };

    let df_args = ["-P", "-k", disk_target];
    // Reading sysfs does not wake the card, so this check is safe on every poll.
    let gpu_asleep = nvidia_gpus_all_suspended(Path::new(PCI_DEVICES_DIR));
    let gpu_probe = async {
        if gpu_asleep {
            return Err(GPU_ASLEEP_NOTE.to_string());
        }
        run_cmd_with_timeout(
            "nvidia-smi",
            &[
                "--query-gpu=temperature.gpu,memory.used,memory.total,utilization.gpu,name",
                "--format=csv,noheader",
            ],
            timeout,
        )
        .await
    };
    let (gpu_res, disk_res, net_res) = tokio::join!(
        gpu_probe,
        run_cmd_with_timeout("df", &df_args, timeout),
        run_cmd_with_timeout("tailscale", &["status", "--json"], timeout),
    );

    let mut snap = NativeHardwareSnapshot::default();

    match gpu_res {
        Ok(out) => {
            let parsed = parse_nvidia_smi_csv(&out);
            if parsed.is_empty() {
                snap.gpu_error = Some("no GPUs parsed".to_string());
            } else {
                snap.gpus = parsed;
            }
        }
        Err(e) => snap.gpu_error = Some(e),
    }

    match disk_res {
        Ok(out) => match parse_df_posix_k(&out) {
            Some(d) => snap.disk = Some(d),
            None => snap.disk_error = Some("df output parse failed".to_string()),
        },
        Err(e) => snap.disk_error = Some(e),
    }

    match net_res {
        Ok(out) => match parse_tailscale_json(&out) {
            Some(n) => snap.network = Some(n),
            None => snap.network_error = Some("tailscale JSON parse failed".to_string()),
        },
        Err(e) => snap.network_error = Some(e),
    }

    // Zero-subprocess Linux procfs reads (silently None on non-Linux)
    if let Ok(raw) = std::fs::read_to_string("/proc/meminfo") {
        snap.memory = parse_proc_meminfo(&raw);
    }
    if let Ok(raw) = std::fs::read_to_string("/proc/loadavg") {
        snap.load = parse_proc_loadavg(&raw);
    }

    snap
}

/// Evaluate whether native hardware is currently under pressure.
/// Returns a concise human-readable summary if pressured, or `None` when calm or sensors absent.
pub fn hardware_pressure(
    hw: &NativeHardwareSnapshot,
    cfg: &ProprioceptionConfig,
) -> Option<String> {
    let mut bits: Vec<String> = Vec::new();

    if !hw.gpus.is_empty() {
        let used: u64 = hw.gpus.iter().map(|g| g.vram_used_mib).sum();
        let total: u64 = hw.gpus.iter().map(|g| g.vram_total_mib).sum();
        if total > 0 {
            let frac = used as f64 / total as f64;
            if frac >= cfg.gpu_vram_pressure {
                bits.push(format!("GPU VRAM ~{:.0}% used", frac * 100.0));
            }
        }
        if let Some(max_temp) = hw.gpus.iter().filter_map(|g| g.temp_c).max() {
            if max_temp >= cfg.gpu_temp_pressure_c {
                bits.push(format!("GPU temp {max_temp}C"));
            }
        }
    }

    if let Some(ref disk) = hw.disk {
        // Guard against synthetic 0-byte / virtual root mounts where total_gb is tiny
        if disk.total_gb >= 1.0 {
            if disk.use_pct >= cfg.disk_pressure {
                bits.push(format!("disk ~{:.0}% full", disk.use_pct));
            }
            if disk.free_gb < cfg.disk_free_floor_gb {
                bits.push(format!("disk only ~{:.0}GB free", disk.free_gb));
            }
        }
    }

    if let Some(ref mem) = hw.memory {
        if mem.used_pct >= cfg.ram_pressure {
            bits.push(format!(
                "RAM ~{:.0}% used (~{:.1}GB avail)",
                mem.used_pct, mem.available_gb
            ));
        }
    }

    if bits.is_empty() {
        None
    } else {
        Some(bits.join("; "))
    }
}
