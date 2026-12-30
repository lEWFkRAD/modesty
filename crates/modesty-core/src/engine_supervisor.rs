//! MOD-871: Barbatos inference engine resolution, process supervision,
//! `/health` + `/v1/models` readiness polling, `config.toml` update, and
//! runtime `BasaltClient` reload without leaving the setup flow.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::config::ModestyConfig;
use crate::recommendations::RecommendationPack;
use crate::runtime::ModestyRuntime;

pub const DEFAULT_BARBATOS_PORT: u16 = 8012;
pub const ENV_BARBATOS_BIN: &str = "MODESTY_BARBATOS_BIN";
pub const ENV_BARBATOS_PORT: &str = "MODESTY_BARBATOS_PORT";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineLaunchSpec {
    pub pack_id: String,
    pub pack_path: PathBuf,
    pub barbatos_arch: String,
    pub served_model_id: String,
    pub active_profile_path: Option<PathBuf>,
    pub dflash2_dir: Option<PathBuf>,
    pub port: u16,
    pub ready_timeout: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineLaunchResult {
    pub binary_path: PathBuf,
    pub bind_addr: String,
    pub base_url: String,
    pub served_model_id: String,
    pub pid: Option<u32>,
    pub passed_profile: bool,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineSupervisorStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub base_url: Option<String>,
    pub served_model_id: Option<String>,
}

struct SupervisedProcess {
    child: Child,
    base_url: String,
    served_model_id: String,
}

pub struct EngineSupervisor {
    process: Mutex<Option<SupervisedProcess>>,
}

impl Default for EngineSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineSupervisor {
    pub fn new() -> Self {
        Self {
            process: Mutex::new(None),
        }
    }

    pub async fn status(&self) -> EngineSupervisorStatus {
        let mut guard = self.process.lock().await;
        if let Some(proc) = guard.as_mut() {
            match proc.child.try_wait() {
                Ok(None) => {
                    return EngineSupervisorStatus {
                        running: true,
                        pid: proc.child.id(),
                        base_url: Some(proc.base_url.clone()),
                        served_model_id: Some(proc.served_model_id.clone()),
                    };
                }
                _ => {
                    *guard = None;
                }
            }
        }
        EngineSupervisorStatus {
            running: false,
            pid: None,
            base_url: None,
            served_model_id: None,
        }
    }

    pub async fn stop(&self) {
        let mut guard = self.process.lock().await;
        if let Some(mut proc) = guard.take() {
            let _ = proc.child.kill().await;
            let _ = proc.child.wait().await;
        }
    }

    /// Launch (or restart) `barbatos serve` for the selected pack, wait for `/health` and
    /// `/v1/models`, update `<data_dir>/config.toml`, and reload `runtime`'s `BasaltClient`.
    pub async fn launch_and_activate(
        &self,
        spec: EngineLaunchSpec,
        data_dir: &Path,
        runtime: Option<&ModestyRuntime>,
    ) -> Result<EngineLaunchResult> {
        let binary_path = resolve_barbatos_binary()?;
        if !spec.pack_path.is_file() {
            bail!(
                "installed model pack does not exist: {}",
                spec.pack_path.display()
            );
        }

        // Stop any previously supervised Barbatos child before binding the new one.
        self.stop().await;

        let port = if spec.port == 0 {
            pick_ephemeral_loopback_port()?
        } else {
            spec.port
        };
        let bind_addr = format!("127.0.0.1:{port}");
        let base_url = format!("http://{bind_addr}/v1");
        let args = build_barbatos_serve_args(&spec, &bind_addr);
        let passed_profile = args.iter().any(|a| a == "--profile");

        let mut cmd = Command::new(&binary_path);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().with_context(|| {
            format!("failed to spawn Barbatos binary {}", binary_path.display())
        })?;
        let pid = child.id();

        if let Err(err) = wait_for_barbatos_ready(&mut child, &bind_addr, spec.ready_timeout).await
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(err);
        }

        update_config_toml_for_pack(data_dir, &base_url, &spec.served_model_id)?;

        if let Some(rt) = runtime {
            rt.reload_basalt_endpoint(&base_url, Some(&spec.served_model_id))
                .await;
        }

        let mut guard = self.process.lock().await;
        *guard = Some(SupervisedProcess {
            child,
            base_url: base_url.clone(),
            served_model_id: spec.served_model_id.clone(),
        });

        Ok(EngineLaunchResult {
            binary_path,
            bind_addr,
            base_url,
            served_model_id: spec.served_model_id,
            pid,
            passed_profile,
            args,
        })
    }
}

/// Resolve the `barbatos` executable path from `MODESTY_BARBATOS_BIN`, sibling binary,
/// `~/.local/share/barbatos/releases/...`, `~/.local/bin`, or `PATH`.
pub fn resolve_barbatos_binary() -> Result<PathBuf> {
    let bin_name = if cfg!(windows) {
        "barbatos.exe"
    } else {
        "barbatos"
    };

    if let Ok(raw) = std::env::var(ENV_BARBATOS_BIN) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = ModestyConfig::expand_path(trimmed);
            if is_executable_file(&candidate) {
                return Ok(candidate);
            }
            bail!(
                "{ENV_BARBATOS_BIN} points to '{}', which does not exist or is not a file",
                candidate.display()
            );
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if is_executable_file(&sibling) {
                return Ok(sibling);
            }
        }
    }

    #[cfg(windows)]
    {
        if let Some(local_root) = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(dirs::data_local_dir)
        {
            let win_releases = local_root.join("Barbatos").join("releases");
            if let Some(found) = find_barbatos_in_releases(&win_releases, bin_name) {
                return Ok(found);
            }
            let win_bin = local_root.join("Barbatos").join("bin").join(bin_name);
            if is_executable_file(&win_bin) {
                return Ok(win_bin);
            }
        }
    }

    if let Some(home) = dirs::home_dir() {
        let releases_root = home
            .join(".local")
            .join("share")
            .join("barbatos")
            .join("releases");
        if let Some(found) = find_barbatos_in_releases(&releases_root, bin_name) {
            return Ok(found);
        }
        let local_bin = home.join(".local").join("bin").join(bin_name);
        if is_executable_file(&local_bin) {
            return Ok(local_bin);
        }
        let dev_release = home
            .join("barbatos")
            .join("target")
            .join("release")
            .join(bin_name);
        if is_executable_file(&dev_release) {
            return Ok(dev_release);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if is_executable_file(&candidate) {
                return Ok(candidate);
            }
        }
    }

    bail!(
        "Barbatos engine binary not found (checked {ENV_BARBATOS_BIN}, sibling binary, ~/.local/share/barbatos/releases, ~/.local/bin, and PATH)"
    )
}

fn find_barbatos_in_releases(releases_root: &Path, bin_name: &str) -> Option<PathBuf> {
    if !releases_root.is_dir() {
        return None;
    }
    let direct = releases_root.join(bin_name);
    if is_executable_file(&direct) {
        return Some(direct);
    }
    let mut candidates = Vec::new();
    if let Ok(entries) = std::fs::read_dir(releases_root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let b1 = p.join(bin_name);
                if is_executable_file(&b1) {
                    candidates.push(b1);
                }
                let b2 = p.join("bin").join(bin_name);
                if is_executable_file(&b2) {
                    candidates.push(b2);
                }
            }
        }
    }
    candidates.sort();
    candidates.pop()
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn default_barbatos_port() -> u16 {
    std::env::var(ENV_BARBATOS_PORT)
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_BARBATOS_PORT)
}

fn pick_ephemeral_loopback_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// Build the `barbatos serve` argument vector.
/// Omits `--profile` for `muse_glimmer` packs because `glimmer_server` does not consume `--profile`.
pub fn build_barbatos_serve_args(spec: &EngineLaunchSpec, bind_addr: &str) -> Vec<String> {
    let mut args = vec![
        "serve".to_string(),
        "--model".to_string(),
        spec.pack_path.to_string_lossy().into_owned(),
    ];

    if let Some(ref drafter) = spec.dflash2_dir {
        if drafter.exists() {
            args.push("--qwen4-dflash2".to_string());
            args.push(drafter.to_string_lossy().into_owned());
        }
    }

    if !spec.barbatos_arch.eq_ignore_ascii_case("muse_glimmer") {
        if let Some(ref profile_path) = spec.active_profile_path {
            if profile_path.is_file() {
                args.push("--profile".to_string());
                args.push(profile_path.to_string_lossy().into_owned());
            }
        }
    }

    args.push("--bind".to_string());
    args.push(bind_addr.to_string());
    args
}

async fn wait_for_barbatos_ready(
    child: &mut Child,
    bind_addr: &str,
    timeout: Duration,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .build()?;

    let health_url = format!("http://{bind_addr}/health");
    let models_url = format!("http://{bind_addr}/v1/models");
    let deadline = Instant::now() + timeout;

    loop {
        if let Some(status) = child.try_wait()? {
            let mut stderr_msg = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                use tokio::io::AsyncReadExt;
                let mut buf = Vec::new();
                let _ = tokio::time::timeout(Duration::from_secs(1), stderr.read_to_end(&mut buf))
                    .await;
                stderr_msg = String::from_utf8_lossy(&buf).trim().to_string();
            }
            if stderr_msg.is_empty() {
                bail!("barbatos exited before becoming ready (status: {status})");
            } else {
                let tail: String = stderr_msg
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                bail!("barbatos exited before becoming ready (status: {status}): {tail}");
            }
        }

        let health_ok =
            matches!(client.get(&health_url).send().await, Ok(r) if r.status().is_success());
        if health_ok {
            let models_ok =
                matches!(client.get(&models_url).send().await, Ok(r) if r.status().is_success());
            if models_ok {
                return Ok(());
            }
        }

        if Instant::now() >= deadline {
            bail!(
                "timed out after {}s waiting for Barbatos /health and /v1/models at {bind_addr}",
                timeout.as_secs()
            );
        }

        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

/// Update `<data_dir>/config.toml` with the active local Barbatos URL and model ID.
pub fn update_config_toml_for_pack(
    data_dir: &Path,
    base_url: &str,
    served_model_id: &str,
) -> Result<PathBuf> {
    std::fs::create_dir_all(data_dir)?;
    let cfg_path = data_dir.join("config.toml");
    let mut cfg = ModestyConfig::load(Some(&cfg_path))?;
    cfg.data_dir = data_dir.to_string_lossy().into_owned();
    cfg.base_url = base_url.trim().trim_end_matches('/').to_string();
    cfg.model = served_model_id.trim().to_string();
    cfg.save_to(&cfg_path)?;
    Ok(cfg_path)
}

/// Construct an `EngineLaunchSpec` from an installed pack and recommendation entry.
pub fn launch_spec_for_pack(
    pack: &RecommendationPack,
    pack_path: PathBuf,
    active_profile_path: Option<PathBuf>,
    port: Option<u16>,
) -> EngineLaunchSpec {
    EngineLaunchSpec {
        pack_id: pack.pack_id.clone(),
        pack_path,
        barbatos_arch: pack.barbatos_arch.clone(),
        served_model_id: pack.served_model_id.clone(),
        active_profile_path,
        dflash2_dir: None,
        port: port.unwrap_or_else(default_barbatos_port),
        ready_timeout: Duration::from_secs(60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::hardware::tests::env_lock;
    #[cfg(unix)]
    use modesty_secrets::SecretVault;

    #[test]
    fn build_args_omits_profile_for_muse_glimmer_and_passes_for_qwen4() {
        let tmp = tempfile::tempdir().unwrap();
        let pack_path = tmp.path().join("model.basalt");
        let profile_path = tmp.path().join("active-profile.json");
        std::fs::write(&pack_path, b"pack").unwrap();
        std::fs::write(&profile_path, b"{}").unwrap();

        let qwen_spec = EngineLaunchSpec {
            pack_id: "qwen4-35b-a3b-nvfp4-q8coda".to_string(),
            pack_path: pack_path.clone(),
            barbatos_arch: "qwen4_moe".to_string(),
            served_model_id: "qwen4-35b-a3b".to_string(),
            active_profile_path: Some(profile_path.clone()),
            dflash2_dir: None,
            port: 8012,
            ready_timeout: Duration::from_secs(10),
        };
        let qwen_args = build_barbatos_serve_args(&qwen_spec, "127.0.0.1:8012");
        assert!(qwen_args.iter().any(|a| a == "--profile"));

        let glimmer_spec = EngineLaunchSpec {
            pack_id: "muse-glimmer-1.5-30b-nvfp4".to_string(),
            pack_path,
            barbatos_arch: "muse_glimmer".to_string(),
            served_model_id: "glimmer-1.5-abliterated".to_string(),
            active_profile_path: Some(profile_path),
            dflash2_dir: None,
            port: 8012,
            ready_timeout: Duration::from_secs(10),
        };
        let glimmer_args = build_barbatos_serve_args(&glimmer_spec, "127.0.0.1:8012");
        assert!(!glimmer_args.iter().any(|a| a == "--profile"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_launches_mock_barbatos_polls_health_and_reloads_runtime() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = env_lock().lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("modesty-data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let pack_path = tmp.path().join("Qwen4-Test.basalt");
        let profile_path = tmp.path().join("active-profile.json");
        let args_log = tmp.path().join("mock_args.txt");
        std::fs::write(&pack_path, b"basalt-pack").unwrap();
        std::fs::write(&profile_path, b"{}").unwrap();

        let mock_bin = tmp.path().join("mock_barbatos");
        let script = format!(
            r#"#!/usr/bin/env python3
import http.server, json, sys, urllib.parse
args = sys.argv[1:]
open({args_log:?}, "w").write("\n".join(args))
bind = "127.0.0.1:8012"
for i, a in enumerate(args):
    if a == "--bind" and i + 1 < len(args):
        bind = args[i + 1]
host, port_s = bind.rsplit(":", 1)

class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        if self.path == "/health":
            body = b'{{"ok":true}}'
        elif self.path == "/v1/models":
            body = b'{{"data":[{{"id":"qwen4-35b-a3b","owned_by":"barbatos"}}]}}'
        elif self.path == "/v1/status":
            body = b'{{"loaded":true,"model":"qwen4-35b-a3b"}}'
        else:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

http.server.ThreadingHTTPServer((host, int(port_s)), H).serve_forever()
"#
        );
        std::fs::write(&mock_bin, script).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::env::set_var(ENV_BARBATOS_BIN, &mock_bin);

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().into_owned(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            model: "old-model".to_string(),
            ..ModestyConfig::default()
        };
        let runtime = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

        let supervisor = EngineSupervisor::new();
        let spec = EngineLaunchSpec {
            pack_id: "qwen4-35b-a3b-nvfp4-q8coda".to_string(),
            pack_path,
            barbatos_arch: "qwen4_moe".to_string(),
            served_model_id: "qwen4-35b-a3b".to_string(),
            active_profile_path: Some(profile_path),
            dflash2_dir: None,
            port: 0,
            ready_timeout: Duration::from_secs(10),
        };

        let res = supervisor
            .launch_and_activate(spec, &data_dir, Some(&runtime))
            .await
            .unwrap();
        assert!(res.passed_profile);
        assert_eq!(runtime.active_base_url(), res.base_url);
        assert_eq!(runtime.active_model().await, "qwen4-35b-a3b");

        let status = runtime.basalt.fetch_status().await;
        assert!(status.reachable);
        assert_eq!(status.model, "qwen4-35b-a3b");

        let saved_cfg = ModestyConfig::load(Some(&data_dir.join("config.toml"))).unwrap();
        assert_eq!(saved_cfg.base_url, res.base_url);
        assert_eq!(saved_cfg.model, "qwen4-35b-a3b");

        let recorded_args = std::fs::read_to_string(&args_log).unwrap();
        assert!(recorded_args.contains("--profile"));
        assert!(recorded_args.contains("--bind"));

        supervisor.stop().await;
        std::env::remove_var(ENV_BARBATOS_BIN);
    }
}
