//! The llama.cpp model server: which official build fits this computer, how it is
//! downloaded and unpacked, how it is started, and the guard that stops it when
//! Modesty goes away.
//!
//! The builds are pinned here by name, size and SHA-256. The model list is refreshed
//! from the network, so it may only choose among the checked values in
//! [`LlamaSettings`]. It never supplies a program or a command line.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::config::ModestyConfig;
use crate::hardware::HardwareProfileProbe;
use crate::model_installer::{fetch_verified, FetchRequest, InstallProgress, InstallStage};
use crate::recommendations::{CacheType, LlamaSettings};

/// Runs this program instead of the downloaded one.
pub const ENV_LLAMA_BIN: &str = "MODESTY_LLAMA_BIN";
/// Where the archives come from. Only loopback addresses are accepted here, for tests.
pub const ENV_LLAMA_BASE_URL: &str = "MODESTY_LLAMA_BASE_URL";
pub const DEFAULT_LLAMA_PORT: u16 = 8717;
/// The name of the hidden command that runs [`run_engine_guard`].
pub const ENGINE_GUARD_COMMAND: &str = "engine-guard";

pub const LLAMA_BUILD: &str = "b13721";
const RELEASE_BASE: &str = "https://github.com/ggml-org/llama.cpp/releases/download";

/// One archive of an official llama.cpp release.
#[derive(Debug, PartialEq, Eq)]
pub struct EngineArchive {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// The archives that together make up the model server for one kind of computer.
#[derive(Debug, PartialEq, Eq)]
pub struct EngineBuild {
    pub id: &'static str,
    pub archives: &'static [EngineArchive],
    /// The oldest NVIDIA driver this build runs on.
    pub min_driver: Option<&'static str>,
}

const WIN_CUDA_12: EngineBuild = EngineBuild {
    id: "win-cuda-12.4-x64",
    archives: &[
        EngineArchive {
            name: "llama-b13721-bin-win-cuda-12.4-x64.zip",
            size: 392_403_157,
            sha256: "c68e38aee54703a93b327d2bccf7b2ca6cb10218a5f003310459ff83c7f1fa45",
        },
        EngineArchive {
            name: "cudart-llama-bin-win-cuda-12.4-x64.zip",
            size: 391_443_627,
            sha256: "8c79a9b226de4b3cacfd1f83d24f962d0773be79f1e7b75c6af4ded7e32ae1d6",
        },
    ],
    min_driver: Some("528.33"),
};

const WIN_CUDA_13: EngineBuild = EngineBuild {
    id: "win-cuda-13.5-x64",
    archives: &[
        EngineArchive {
            name: "llama-b13721-bin-win-cuda-13.5-x64.zip",
            size: 229_816_666,
            sha256: "1ab73f4919e2be50c0320828f8dac306c2c67a162072c9e6bbbc8a147ff14050",
        },
        EngineArchive {
            name: "cudart-llama-bin-win-cuda-13.5-x64.zip",
            size: 426_314_199,
            sha256: "c2bf4cc202bfbaaa7a0b75f5082457c3811326947bb216059b72839d844e9cba",
        },
    ],
    min_driver: Some("580.00"),
};

const LINUX_CUDA_12: EngineBuild = EngineBuild {
    id: "ubuntu-cuda-12.8-x64",
    archives: &[
        EngineArchive {
            name: "llama-b13721-bin-ubuntu-cuda-12.8-x64.tar.gz",
            size: 244_413_633,
            sha256: "e83d6a49e4b885151b1c6c144d679e3362d7cc3992bb914f928811daf39ec141",
        },
        EngineArchive {
            name: "cudart-llama-b13721-bin-ubuntu-cuda-12.8-x64.tar.gz",
            size: 594_379_728,
            sha256: "1560b5b2f0e1976298a4f4309a79e0d73ab7ca4ee5618e7dd9caed03641f330a",
        },
    ],
    min_driver: Some("525.60"),
};

const LINUX_CUDA_13: EngineBuild = EngineBuild {
    id: "ubuntu-cuda-13.5-x64",
    archives: &[
        EngineArchive {
            name: "llama-b13721-bin-ubuntu-cuda-13.5-x64.tar.gz",
            size: 227_637_717,
            sha256: "511b671f876c6c63d48c0bc786d9b5cccf2b87c937c950600b253c964ad9f174",
        },
        EngineArchive {
            name: "cudart-llama-b13721-bin-ubuntu-cuda-13.5-x64.tar.gz",
            size: 444_080_248,
            sha256: "1f5dc14b76b390b1107ac2aa96e6e28cd64bff4d4ab9c69e87609f08608259b0",
        },
    ],
    min_driver: Some("580.00"),
};

const LINUX_ARM_CUDA_13: EngineBuild = EngineBuild {
    id: "ubuntu-cuda-13.5-arm64",
    archives: &[
        EngineArchive {
            name: "llama-b13721-bin-ubuntu-cuda-13.5-arm64.tar.gz",
            size: 222_867_623,
            sha256: "d36171c0ba777259f695ca0ebe3d9743cddaadfa933fd4488f37f343e1d293ce",
        },
        EngineArchive {
            name: "cudart-llama-b13721-bin-ubuntu-cuda-13.5-arm64.tar.gz",
            size: 559_873_904,
            sha256: "757d3a458b8059a0679aa20e5ed9d5dbea9cb571bcdeddab438a29902dcb9be0",
        },
    ],
    min_driver: Some("580.00"),
};

const MAC_METAL: EngineBuild = EngineBuild {
    id: "macos-arm64",
    archives: &[EngineArchive {
        name: "llama-b13721-bin-macos-arm64.tar.gz",
        size: 17_924_526,
        sha256: "0eda63d9a9d1753cde83c7441f32f4dab3d63b7834a1c58cfa5655a7eebfeb3b",
    }],
    min_driver: None,
};

/// `"580.95.05"` as `[580, 95]`, enough to compare two NVIDIA drivers.
fn driver_number(raw: &str) -> Option<[u32; 2]> {
    let mut parts = raw.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some([major, minor])
}

fn driver_is_at_least(have: &str, want: &str) -> bool {
    match (driver_number(have), driver_number(want)) {
        (Some(have), Some(want)) => have >= want,
        _ => false,
    }
}

/// The official build for this computer, or what the person has to do first.
pub fn engine_build_for(probe: &HardwareProfileProbe) -> Result<&'static EngineBuild> {
    let Some(gpu) = probe.primary_gpu() else {
        bail!("no supported graphics card was found for the local model server");
    };
    let arm = matches!(probe.arch.as_str(), "aarch64" | "arm64");
    // CUDA 12 has no code for the RTX 50 series and DGX Spark, CUDA 13 none for cards
    // older than the GTX 16 series, so each side gets the build that knows it.
    let new_card = gpu
        .arch_tag
        .as_deref()
        .is_some_and(|tag| tag.starts_with("sm_12"));
    let build = match (probe.os.as_str(), gpu.backend.as_str(), arm) {
        ("macos", "metal", true) => &MAC_METAL,
        ("windows", "cuda", false) if new_card => &WIN_CUDA_13,
        ("windows", "cuda", false) => &WIN_CUDA_12,
        ("linux", "cuda", false) if new_card => &LINUX_CUDA_13,
        ("linux", "cuda", false) => &LINUX_CUDA_12,
        ("linux", "cuda", true) => &LINUX_ARM_CUDA_13,
        (os, backend, _) => bail!(
            "there is no ready-made model server for {os} on {} with {backend}",
            probe.arch
        ),
    };
    if let (Some(want), Some(have)) = (build.min_driver, gpu.driver_version.as_deref()) {
        if !driver_is_at_least(have, want) {
            bail!(
                "the NVIDIA driver {have} is too old for the local model: it needs {want} or \
                 newer. Update the driver from nvidia.com, restart the computer and try again."
            );
        }
    }
    Ok(build)
}

pub fn engines_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("engines")
}

fn build_dir(engines_dir: &Path, build: &EngineBuild) -> PathBuf {
    engines_dir.join(format!("llama.cpp-{LLAMA_BUILD}-{}", build.id))
}

fn server_name() -> &'static str {
    if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    }
}

/// The Windows archives are flat, the others hold one folder.
fn find_server(dir: &Path) -> Option<PathBuf> {
    let flat = dir.join(server_name());
    if flat.is_file() {
        return Some(flat);
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(server_name()))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    found.pop()
}

fn configured_server() -> Result<Option<PathBuf>> {
    let Ok(raw) = std::env::var(ENV_LLAMA_BIN) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = ModestyConfig::expand_path(trimmed);
    if !path.is_file() {
        bail!(
            "{ENV_LLAMA_BIN} points to '{}', which is not a file",
            path.display()
        );
    }
    Ok(Some(path))
}

/// The model server that is already on this computer. An older build still counts, so an
/// update of Modesty never leaves the person without a model while offline.
pub fn installed_llama_server(engines_dir: &Path) -> Result<Option<PathBuf>> {
    if let Some(path) = configured_server()? {
        return Ok(Some(path));
    }
    let Ok(entries) = std::fs::read_dir(engines_dir) else {
        return Ok(None);
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("llama.cpp-")
        })
        .map(|entry| entry.path())
        .collect();
    let current = format!("llama.cpp-{LLAMA_BUILD}-");
    dirs.sort_by_key(|dir| {
        let name = dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        (name.starts_with(&current), name)
    });
    Ok(dirs.iter().rev().find_map(|dir| find_server(dir)))
}

fn archive_url(name: &str) -> Result<url::Url> {
    if let Ok(raw) = std::env::var(ENV_LLAMA_BASE_URL) {
        let raw = raw.trim().trim_end_matches('/');
        if !raw.is_empty() {
            let url = url::Url::parse(&format!("{raw}/{name}"))?;
            if !matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")) {
                bail!("{ENV_LLAMA_BASE_URL} only accepts a loopback address");
            }
            return Ok(url);
        }
    }
    Ok(url::Url::parse(&format!(
        "{RELEASE_BASE}/{LLAMA_BUILD}/{name}"
    ))?)
}

/// GitHub answers a release download with a redirect to its own file store.
fn may_download_engine_from(url: &url::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let test_server = std::env::var(ENV_LLAMA_BASE_URL).is_ok_and(|v| !v.trim().is_empty())
        && matches!(host, "127.0.0.1" | "localhost" | "[::1]");
    test_server
        || (url.scheme() == "https"
            && (host == "github.com" || host.ends_with(".githubusercontent.com")))
}

/// `tar` reads both kinds of archive: Windows 10 and later, macOS and Linux all have it. The
/// full path keeps another `tar` on the PATH of a Windows PC (Git brings one) out of it.
async fn unpack(archive: &Path, into: &Path) -> Result<()> {
    let program = if cfg!(windows) {
        PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string()))
            .join("System32")
            .join("tar.exe")
    } else {
        PathBuf::from("tar")
    };
    let mut cmd = tokio::process::Command::new(&program);
    cmd.arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd
        .output()
        .await
        .with_context(|| format!("failed to run {}", program.display()))?;
    if !out.status.success() {
        bail!(
            "could not unpack {}: {}",
            archive.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Makes sure the model server for this computer is there, and returns its program.
pub async fn ensure_llama_server<F>(
    probe: &HardwareProfileProbe,
    engines_dir: &Path,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(InstallProgress) + Send,
{
    if let Some(path) = configured_server()? {
        return Ok(path);
    }
    let program = install_build(engine_build_for(probe)?, engines_dir, on_progress).await?;
    let cuda = probe.primary_gpu().is_some_and(|gpu| gpu.backend == "cuda");
    // Without this the server would quietly run on the processor.
    if cuda && sees_the_card(&program).await == Some(false) {
        bail!(
            "the model server cannot use the graphics card, so the model would be far too slow. \
             Update the NVIDIA driver, restart the computer and run the setup again."
        );
    }
    Ok(program)
}

/// The server finds NVIDIA's libraries in its own folder.
#[cfg(target_os = "linux")]
pub(crate) fn add_library_path(cmd: &mut tokio::process::Command, program: &Path) -> Result<()> {
    if let Some(dir) = program.parent() {
        let mut dirs = vec![dir.to_path_buf()];
        if let Some(old) = std::env::var_os("LD_LIBRARY_PATH").filter(|v| !v.is_empty()) {
            dirs.extend(std::env::split_paths(&old));
        }
        cmd.env("LD_LIBRARY_PATH", std::env::join_paths(dirs)?);
    }
    Ok(())
}

/// Asks the server which graphics cards it can use. `None` if it gave no clear answer.
async fn sees_the_card(program: &Path) -> Option<bool> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg("--list-devices")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    #[cfg(target_os = "linux")]
    add_library_path(&mut cmd, program).ok()?;
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .ok()?
        .ok()?;
    card_in_device_list(&String::from_utf8_lossy(&out.stdout))
        .or_else(|| card_in_device_list(&String::from_utf8_lossy(&out.stderr)))
}

/// The server ends without an error when it finds no card, so only its list tells.
fn card_in_device_list(text: &str) -> Option<bool> {
    let (_, list) = text.split_once("Available devices:")?;
    Some(
        list.lines()
            .any(|line| line.trim_start().starts_with("CUDA")),
    )
}

/// On Linux, NVIDIA's libraries come in an archive with a folder of their own. The server only
/// finds them next to itself.
fn gather_beside_server(unpacked: &Path, server: &Path) -> Result<()> {
    let home = server
        .parent()
        .context("the model server has no folder of its own")?;
    if home == unpacked {
        return Ok(());
    }
    for entry in std::fs::read_dir(unpacked)? {
        let dir = entry?.path();
        if dir == home || !dir.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&dir)? {
            let file = file?;
            let to = home.join(file.file_name());
            if !to.exists() {
                std::fs::rename(file.path(), to)?;
            }
        }
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

async fn install_build<F>(
    build: &EngineBuild,
    engines_dir: &Path,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(InstallProgress) + Send,
{
    let target = build_dir(engines_dir, build);
    // The folder gets this name only after everything in it was checked and unpacked.
    if let Some(server) = find_server(&target) {
        return Ok(server);
    }

    std::fs::create_dir_all(engines_dir)?;
    let work = engines_dir.join(format!(".new-{}", build.id));
    let unpacked = work.join("unpacked");
    if unpacked.exists() {
        std::fs::remove_dir_all(&unpacked)?;
    }
    std::fs::create_dir_all(&unpacked)?;

    let total: u64 = build.archives.iter().map(|a| a.size).sum();
    let mut done = 0;
    for archive in build.archives {
        let path = work.join(archive.name);
        fetch_verified(
            FetchRequest {
                url: archive_url(archive.name)?,
                dest: &path,
                sha256: archive.sha256,
                size_bytes: archive.size,
                label: "the model server",
                // The unpacked files are about twice the size of the archives.
                disk_headroom_bytes: total.saturating_mul(2),
                url_allowed: may_download_engine_from,
            },
            |mut progress| {
                progress.received_bytes += done;
                progress.total_bytes = total;
                on_progress(progress);
            },
        )
        .await?;
        done += archive.size;
    }
    on_progress(InstallProgress {
        stage: InstallStage::Installing,
        received_bytes: total,
        total_bytes: total,
        message: "Unpacking the model server...".to_string(),
    });
    for archive in build.archives {
        unpack(&work.join(archive.name), &unpacked).await?;
    }
    let Some(server) = find_server(&unpacked) else {
        bail!("the model server archive did not contain {}", server_name());
    };
    gather_beside_server(&unpacked, &server)?;
    if target.exists() {
        std::fs::remove_dir_all(&target)?;
    }
    std::fs::rename(&unpacked, &target)
        .with_context(|| format!("failed to move the model server to {}", target.display()))?;
    let _ = std::fs::remove_dir_all(&work);
    find_server(&target).context("the model server disappeared after it was unpacked")
}

/// The command line of `llama-server`. Everything in it comes from checked values.
pub fn build_llama_server_args(
    model: &Path,
    vision: Option<&Path>,
    served_model_id: &str,
    settings: &LlamaSettings,
    port: u16,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "-m",
        &model.to_string_lossy(),
        "--alias",
        served_model_id,
        "--host",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "-ngl",
        "99",
        "-c",
        &settings.context_tokens.to_string(),
        "-np",
        &settings.parallel_chats.to_string(),
        "--jinja",
        "--no-ui",
        // No web page may read an answer. The key keeps out the rest.
        "--cors-origins",
        "localhost",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    if settings.cache_type == CacheType::Q8_0 {
        // A compressed chat memory needs flash attention.
        args.extend(["-fa", "on", "-ctk", "q8_0", "-ctv", "q8_0"].map(String::from));
    }
    if let Some(vision) = vision {
        args.push("--mmproj".to_string());
        args.push(vision.to_string_lossy().into_owned());
        if settings.vision_on_cpu {
            args.push("--no-mmproj-offload".to_string());
        }
    }
    args
}

#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static GUARD_PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// Called once by the `modesty` program, which knows [`ENGINE_GUARD_COMMAND`] and
/// [`crate::pdf::PDF_TEXT_COMMAND`].
pub fn set_engine_guard_program(program: PathBuf) {
    let _ = GUARD_PROGRAM.set(program);
}

pub(crate) fn engine_guard_program() -> Option<&'static PathBuf> {
    GUARD_PROGRAM.get()
}

/// Runs the model server and stops it as soon as standard input closes. Modesty holds the
/// other end, so the server also ends when Modesty is killed, as the desktop app does when its
/// window closes. Without this it would keep the graphics memory until a restart.
pub fn run_engine_guard(command: &[String]) -> Result<i32> {
    let (program, args) = command
        .split_first()
        .context("the engine guard needs a program to run")?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to start {program}"))?;

    let owner_gone = Arc::new(AtomicBool::new(false));
    let flag = owner_gone.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let mut stdin = std::io::stdin().lock();
        while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
        flag.store(true, Ordering::SeqCst);
    });
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().unwrap_or(1));
        }
        if owner_gone.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{tests::env_lock, CpuProbe, DiskProbe, GpuProbe, RamProbe};

    fn probe(os: &str, arch: &str, tag: &str, driver: Option<&str>) -> HardwareProfileProbe {
        let mac = os == "macos";
        HardwareProfileProbe {
            os: os.to_string(),
            arch: arch.to_string(),
            cpu: CpuProbe {
                model: "Test CPU".to_string(),
                physical_cores: 8,
                logical_cores: 16,
            },
            ram: RamProbe {
                total_mib: 32_768,
                available_mib: 24_000,
            },
            gpus: vec![GpuProbe {
                name: "Test card".to_string(),
                vendor: if mac { "apple" } else { "nvidia" }.to_string(),
                backend: if mac { "metal" } else { "cuda" }.to_string(),
                arch_tag: Some(tag.to_string()),
                mac_silicon_tier: None,
                vram_total_mib: 16_384,
                vram_free_mib: 16_000,
                compute_cap: None,
                driver_version: driver.map(str::to_string),
            }],
            disk: DiskProbe {
                target_path: PathBuf::from("."),
                total_bytes: 1 << 40,
                free_bytes: 1 << 39,
            },
        }
    }

    #[test]
    fn every_computer_gets_the_build_its_card_can_run() {
        for (os, arch, tag, driver, id) in [
            (
                "windows",
                "x86_64",
                "sm_61",
                Some("560.94"),
                "win-cuda-12.4-x64",
            ),
            (
                "windows",
                "x86_64",
                "sm_89",
                Some("581.80"),
                "win-cuda-12.4-x64",
            ),
            (
                "windows",
                "x86_64",
                "sm_120",
                Some("581.80"),
                "win-cuda-13.5-x64",
            ),
            (
                "linux",
                "x86_64",
                "sm_86",
                Some("560.35.03"),
                "ubuntu-cuda-12.8-x64",
            ),
            (
                "linux",
                "x86_64",
                "sm_120",
                Some("580.95.05"),
                "ubuntu-cuda-13.5-x64",
            ),
            (
                "linux",
                "aarch64",
                "sm_121",
                Some("580.95.05"),
                "ubuntu-cuda-13.5-arm64",
            ),
            // An unreadable driver version is no reason to stop.
            ("linux", "x86_64", "sm_89", None, "ubuntu-cuda-12.8-x64"),
            ("macos", "aarch64", "apple_m1", None, "macos-arm64"),
        ] {
            let build = engine_build_for(&probe(os, arch, tag, driver)).unwrap();
            assert_eq!(build.id, id);
        }
    }

    #[test]
    fn an_old_driver_or_an_unknown_computer_is_explained_before_the_download() {
        for (tag, driver) in [("sm_120", "572.16"), ("sm_89", "511.23")] {
            let old = probe("windows", "x86_64", tag, Some(driver));
            let err = engine_build_for(&old).unwrap_err().to_string();
            assert!(
                err.contains(driver) && err.contains("Update the driver"),
                "{err}"
            );
        }
        assert!(engine_build_for(&probe("windows", "aarch64", "sm_89", None)).is_err());
        assert!(engine_build_for(&probe("macos", "x86_64", "intel", None)).is_err());
        let mut no_card = probe("linux", "x86_64", "sm_89", None);
        no_card.gpus.clear();
        assert!(engine_build_for(&no_card).is_err());
    }

    #[test]
    fn the_command_line_only_listens_on_this_computer() {
        let settings = LlamaSettings {
            context_tokens: 32_768,
            parallel_chats: 1,
            cache_type: CacheType::Q8_0,
            vision_on_cpu: true,
        };
        let model = Path::new("/m/model.gguf");
        let line =
            build_llama_server_args(model, Some(Path::new("/m/v.gguf")), "m-1", &settings, 8717)
                .join(" ");
        assert_eq!(
            line,
            "-m /m/model.gguf --alias m-1 --host 127.0.0.1 --port 8717 -ngl 99 -c 32768 -np 1 \
             --jinja --no-ui --cors-origins localhost -fa on -ctk q8_0 -ctv q8_0 --mmproj /m/v.gguf \
             --no-mmproj-offload"
        );
        let plain = LlamaSettings {
            cache_type: CacheType::F16,
            vision_on_cpu: false,
            ..settings
        };
        let line = build_llama_server_args(model, None, "m-1", &plain, 1).join(" ");
        assert!(line.ends_with("--cors-origins localhost"), "{line}");
    }

    #[tokio::test]
    async fn the_newest_unpacked_build_is_used() {
        // Other tests name a server of their own through the environment.
        let _guard = env_lock().lock().await;
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(installed_llama_server(tmp.path()).unwrap(), None);
        let put = |dir: &str| {
            let dir = tmp.path().join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(server_name());
            std::fs::write(&file, b"x").unwrap();
            file
        };
        // A leftover of an interrupted setup does not count.
        put(".new-linux/unpacked");
        assert_eq!(installed_llama_server(tmp.path()).unwrap(), None);
        let old = put("llama.cpp-b9999-linux/llama-b9999");
        assert_eq!(installed_llama_server(tmp.path()).unwrap(), Some(old));
        let new = put(&format!("llama.cpp-{LLAMA_BUILD}-linux"));
        assert_eq!(installed_llama_server(tmp.path()).unwrap(), Some(new));
    }

    #[tokio::test]
    async fn archives_only_come_from_github_or_a_test_server() {
        let _guard = env_lock().lock().await;
        let github = archive_url("a.zip").unwrap();
        assert_eq!(
            github.as_str(),
            format!("https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_BUILD}/a.zip")
        );
        for (url, allowed) in [
            (github.as_str(), true),
            ("https://release-assets.githubusercontent.com/x", true),
            ("http://github.com/x", false),
            ("https://github.com.evil.example/x", false),
            ("https://evilgithubusercontent.com/x", false),
            ("http://127.0.0.1:1/x", false),
        ] {
            let url = url::Url::parse(url).unwrap();
            assert_eq!(may_download_engine_from(&url), allowed, "{url}");
        }
        std::env::set_var(ENV_LLAMA_BASE_URL, "https://evil.example");
        let refused = archive_url("a.zip");
        std::env::remove_var(ENV_LLAMA_BASE_URL);
        assert!(refused.is_err());
    }

    #[test]
    fn the_device_list_tells_whether_the_card_is_used() {
        let card = "Available devices:\n  CUDA0: NVIDIA RTX 4070 (12282 MiB, 11000 MiB free)\n";
        assert_eq!(card_in_device_list(card), Some(true));
        let none = "E ggml_cuda_init: failed to initialize CUDA\nAvailable devices:\n  (none)\n";
        assert_eq!(card_in_device_list(none), Some(false));
        assert_eq!(card_in_device_list("unknown argument"), None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_server_is_asked_with_its_own_libraries() {
        let tmp = tempfile::tempdir().unwrap();
        let program = tmp.path().join("llama-server");
        // Like the real one: it only sees the card if it finds the library.
        let script = "#!/bin/sh\necho 'Available devices:'\n\
             if [ -e \"${LD_LIBRARY_PATH%%:*}/libcudart.so.13\" ]; then echo '  CUDA0: Test'; \
             else echo '  (none)'; fi\n";
        crate::engine_supervisor::write_test_program(&program, script);
        assert_eq!(sees_the_card(&program).await, Some(false));
        std::fs::write(tmp.path().join("libcudart.so.13"), b"x").unwrap();
        assert_eq!(sees_the_card(&program).await, Some(true));
        assert_eq!(sees_the_card(&tmp.path().join("missing")).await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_server_is_checked_unpacked_and_then_kept() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _guard = env_lock().lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let inside = tmp.path().join("llama-test");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(inside.join("llama-server"), b"#!/bin/sh\n").unwrap();
        // NVIDIA's libraries come in a folder of their own.
        let nvidia = tmp.path().join("cudart-test");
        std::fs::create_dir_all(&nvidia).unwrap();
        std::fs::write(nvidia.join("libcudart.so.13"), b"x").unwrap();
        let archive = tmp.path().join("a.tar.gz");
        let packed = std::process::Command::new("tar")
            .args(["-czf"])
            .arg(&archive)
            .arg("-C")
            .arg(tmp.path())
            .args(["llama-test", "cudart-test"])
            .status()
            .unwrap();
        assert!(packed.success());
        let body = std::fs::read(&archive).unwrap();
        let sha256: &'static str = Box::leak(crate::updates::sha256_bytes(&body).into_boxed_str());
        let build = |sha256| EngineBuild {
            id: "test",
            archives: Box::leak(Box::new([EngineArchive {
                name: "a.tar.gz",
                size: body.len() as u64,
                sha256,
            }])),
            min_driver: None,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sent = body.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    sent.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&sent).await;
            }
        });
        std::env::set_var(ENV_LLAMA_BASE_URL, format!("http://{addr}"));
        let engines = tmp.path().join("engines");

        let wrong: &'static str = Box::leak("0".repeat(64).into_boxed_str());
        assert!(install_build(&build(wrong), &engines, |_| {})
            .await
            .is_err());
        assert_eq!(installed_llama_server(&engines).unwrap(), None);

        let program = install_build(&build(sha256), &engines, |_| {})
            .await
            .unwrap();
        assert!(program.is_file());
        assert!(program.with_file_name("libcudart.so.13").is_file());
        assert_eq!(
            std::fs::read_dir(build_dir(&engines, &build(sha256)))
                .unwrap()
                .count(),
            1
        );
        server.abort();
        std::env::remove_var(ENV_LLAMA_BASE_URL);
        // From now on nothing is downloaded, and nothing is left lying around.
        assert_eq!(
            install_build(&build(sha256), &engines, |_| {})
                .await
                .unwrap(),
            program
        );
        assert_eq!(installed_llama_server(&engines).unwrap(), Some(program));
        assert_eq!(std::fs::read_dir(&engines).unwrap().count(), 1);
    }
}
