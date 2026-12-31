//! MOD-871: the local model server (Barbatos or llama.cpp): process supervision,
//! `/health` + `/v1/models` readiness polling, `config.toml` update, and runtime
//! `BasaltClient` reload without leaving the setup flow. A llama.cpp server that setup
//! installed is also started again whenever Modesty runs.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock};

use modesty_secrets::SecretVault;
use uuid::Uuid;

use crate::config::{resolve_secret_handle, ModestyConfig, ThinkingLevel};
use crate::llama_engine::{
    build_llama_server_args, engine_guard_program, engines_dir, installed_llama_server,
    DEFAULT_LLAMA_PORT, ENGINE_GUARD_COMMAND,
};
use crate::model_installer::{
    load_first_run_state, save_first_run_state, InstalledPack, ManagedEngine,
};
use crate::recommendations::{EngineKind, LlamaSettings, RecommendationPack};
use crate::runtime::ModestyRuntime;

pub const DEFAULT_BARBATOS_PORT: u16 = 8012;
pub const ENV_BARBATOS_BIN: &str = "MODESTY_BARBATOS_BIN";
pub const ENV_BARBATOS_PORT: &str = "MODESTY_BARBATOS_PORT";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineLaunchSpec {
    pub pack_id: String,
    pub engine: EngineKind,
    /// The program to run. When unset, Barbatos and llama.cpp are looked up where they install.
    pub program: Option<PathBuf>,
    pub pack_path: PathBuf,
    /// Only for llama.cpp.
    pub vision_path: Option<PathBuf>,
    pub llama: Option<LlamaSettings>,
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
    /// What to remember so this engine starts again by itself.
    #[serde(default)]
    pub managed: Option<ManagedEngine>,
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

/// How long the guard gets to stop the engine before it is killed.
const GUARD_STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a managed engine is looked after.
const KEEP_RUNNING_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
enum Upkeep {
    NothingToDo,
    /// Another Modesty on this computer is loading it right now.
    LoadingElsewhere,
    Started,
}

#[derive(Default)]
pub struct EngineSupervisor {
    process: Mutex<Option<SupervisedProcess>>,
    /// Held while an engine starts, so setup and the restart by itself do not collide.
    launching: Mutex<()>,
    shut_down: AtomicBool,
}

impl EngineSupervisor {
    pub fn new() -> Self {
        Self::default()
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
            stop_child(&mut proc.child).await;
        }
    }

    async fn wait_for_shut_down(&self) {
        while !self.shut_down.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stops the engine for good: nothing starts it again in this process.
    pub async fn shut_down(&self) {
        self.shut_down.store(true, Ordering::SeqCst);
        let _launching = self.launching.lock().await;
        self.stop().await;
    }

    /// Launch (or restart) the engine for the selected pack, wait for `/health` and
    /// `/v1/models`, update `<data_dir>/config.toml`, and reload `runtime`'s `BasaltClient`.
    pub async fn launch_and_activate(
        &self,
        spec: EngineLaunchSpec,
        data_dir: &Path,
        vault: &RwLock<SecretVault>,
        runtime: Option<&ModestyRuntime>,
    ) -> Result<EngineLaunchResult> {
        let _launching = self.launching.lock().await;
        let key = match spec.engine {
            EngineKind::Barbatos => None,
            EngineKind::LlamaCpp => Some(local_model_key(&mut *vault.write().await)?),
        };
        let launched = self.start_locked(spec, data_dir, key.as_deref()).await?;
        match launched.managed {
            Some(ref managed) => {
                let thinking = point_config_at_llama(data_dir, managed)?;
                if let Some(rt) = runtime {
                    // Before the URL, so no turn reaches llama.cpp without its tools.
                    rt.basalt.set_tir_mode("off");
                    if let Some(level) = thinking {
                        rt.set_thinking_level(level).await;
                    }
                    if let Some(ref key) = key {
                        rt.use_local_model_key(key);
                    }
                }
            }
            None => {
                update_config_toml_for_pack(
                    data_dir,
                    &launched.base_url,
                    &launched.served_model_id,
                )?;
            }
        }
        if let Some(rt) = runtime {
            rt.reload_basalt_endpoint(&launched.base_url, Some(&launched.served_model_id))
                .await;
        }
        Ok(launched)
    }

    /// Starts the engine and waits until it answers. Changes no settings.
    async fn start_locked(
        &self,
        spec: EngineLaunchSpec,
        data_dir: &Path,
        key: Option<&str>,
    ) -> Result<EngineLaunchResult> {
        let engine = spec.engine;
        let name = engine.display_name();
        let binary_path = match (&spec.program, engine) {
            (Some(path), _) => path.clone(),
            (None, EngineKind::Barbatos) => resolve_barbatos_binary()?,
            (None, EngineKind::LlamaCpp) => installed_llama_server(&engines_dir(data_dir))?
                .context("the model server is not installed. Run setup again.")?,
        };
        if !spec.pack_path.is_file() {
            bail!(
                "installed model pack does not exist: {}",
                spec.pack_path.display()
            );
        }

        // Stop the engine that runs now before binding the new one.
        self.stop().await;

        let port = match engine {
            EngineKind::Barbatos if spec.port != 0 => spec.port,
            // Another program may sit on the usual port of a stranger's computer.
            EngineKind::LlamaCpp if spec.port != 0 && port_is_free(spec.port) => spec.port,
            _ => pick_ephemeral_loopback_port()?,
        };
        let bind_addr = format!("127.0.0.1:{port}");
        let base_url = format!("http://{bind_addr}/v1");
        let (args, managed) = match engine {
            EngineKind::Barbatos => (build_barbatos_serve_args(&spec, &bind_addr), None),
            EngineKind::LlamaCpp => {
                let settings = spec
                    .llama
                    .clone()
                    .with_context(|| format!("{} has no llama.cpp settings", spec.pack_id))?;
                let args = build_llama_server_args(
                    &spec.pack_path,
                    spec.vision_path.as_deref(),
                    &spec.served_model_id,
                    &settings,
                    port,
                );
                let managed = ManagedEngine {
                    model_path: spec.pack_path.clone(),
                    vision_path: spec.vision_path.clone(),
                    served_model_id: spec.served_model_id.clone(),
                    settings,
                    base_url: base_url.clone(),
                };
                (args, Some(managed))
            }
        };
        let passed_profile = args.iter().any(|a| a == "--profile");

        // A file and not a pipe: nobody reads a pipe later on, and a full one stops the engine.
        let log_path = data_dir.join("logs").join("engine.log");
        let mut child = spawn_engine(&binary_path, &args, engine, key, &log_path)
            .with_context(|| format!("failed to start {name} ({})", binary_path.display()))?;
        let pid = child.id();

        let ready = tokio::select! {
            ready = wait_for_engine_ready(
                &mut child, name, &bind_addr, key, spec.ready_timeout, &log_path,
            ) => ready,
            () = self.wait_for_shut_down() => Err(anyhow::anyhow!("Modesty is closing")),
        };
        if let Err(err) = ready {
            stop_child(&mut child).await;
            return Err(err);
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
            managed,
        })
    }

    /// Starts the model that setup installed whenever it is not running, for as long as Modesty
    /// runs. Does nothing on computers whose model somebody else looks after.
    pub async fn keep_managed_engine_running(self: Arc<Self>, runtime: Arc<ModestyRuntime>) {
        let mut failures = 0u32;
        while !self.shut_down.load(Ordering::SeqCst) {
            let done = self.start_managed_engine(&runtime).await;
            let elsewhere = matches!(done, Ok(Upkeep::LoadingElsewhere));
            runtime.local_model_starting.send_replace(elsewhere);
            match done {
                Ok(Upkeep::Started) => tracing::info!("started the local model"),
                Ok(_) => {}
                Err(ref err) => tracing::warn!("the local model did not start: {err:#}"),
            }
            failures = if done.is_err() { failures + 1 } else { 0 };
            let pause = if elsewhere {
                Duration::from_secs(1)
            } else {
                KEEP_RUNNING_INTERVAL * 2u32.pow(failures.min(5))
            };
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = self.wait_for_shut_down() => {}
            }
        }
    }

    async fn start_managed_engine(&self, runtime: &ModestyRuntime) -> Result<Upkeep> {
        let Ok(_launching) = self.launching.try_lock() else {
            return Ok(Upkeep::NothingToDo);
        };
        if self.shut_down.load(Ordering::SeqCst) || self.status().await.running {
            return Ok(Upkeep::NothingToDo);
        }
        let data_dir = runtime.data_dir_path();
        let Some(mut state) = load_first_run_state(&data_dir).filter(|s| s.completed) else {
            return Ok(Upkeep::NothingToDo);
        };
        let Some(managed) = state.managed_engine.clone() else {
            return Ok(Upkeep::NothingToDo);
        };
        // The person has connected Modesty to another server since.
        if runtime.active_base_url().trim_end_matches('/') != managed.base_url {
            return Ok(Upkeep::NothingToDo);
        }
        let key = local_model_key(&mut *runtime.vault.write().await)?;
        // Another Modesty on this computer may run it already.
        match look_at_server(&managed.base_url, &managed.served_model_id, &key).await {
            Found::Ready => return Ok(Upkeep::NothingToDo),
            Found::Loading => return Ok(Upkeep::LoadingElsewhere),
            Found::Nothing => {}
        }
        let port = url::Url::parse(&managed.base_url)
            .ok()
            .and_then(|url| url.port())
            .unwrap_or(DEFAULT_LLAMA_PORT);
        let spec = EngineLaunchSpec {
            pack_id: state.installed_pack_id.clone().unwrap_or_default(),
            engine: EngineKind::LlamaCpp,
            program: None,
            pack_path: managed.model_path.clone(),
            vision_path: managed.vision_path.clone(),
            llama: Some(managed.settings.clone()),
            barbatos_arch: String::new(),
            served_model_id: managed.served_model_id.clone(),
            active_profile_path: None,
            dflash2_dir: None,
            port,
            ready_timeout: LLAMA_READY_TIMEOUT,
        };
        runtime.local_model_starting.send_replace(true);
        let launched = self.start_locked(spec, &data_dir, Some(&key)).await?;
        runtime.use_local_model_key(&key);
        if launched.base_url != managed.base_url {
            // Another program took the port. Only the address changes, not the chosen model.
            let cfg_path = data_dir.join("config.toml");
            let mut cfg = ModestyConfig::load(Some(&cfg_path))?;
            cfg.base_url.clone_from(&launched.base_url);
            cfg.save_to(&cfg_path)?;
            runtime
                .reload_basalt_endpoint(&launched.base_url, None)
                .await;
            state.managed_engine = launched.managed;
            save_first_run_state(&data_dir, &state)?;
        }
        Ok(Upkeep::Started)
    }
}

/// Loading 16 GB from a slow disk takes minutes.
const LLAMA_READY_TIMEOUT: Duration = Duration::from_secs(300);

/// Where the key of the local model is kept in the vault. `config.toml` only names it.
pub const LOCAL_MODEL_KEY_HANDLE: &str = "secret://local_model/api_key";

/// llama-server listens on this computer only, but every web page open in a browser here can
/// call that. The key keeps them and other programs out.
fn local_model_key(vault: &mut SecretVault) -> Result<String> {
    if let Some(key) = resolve_secret_handle(vault, LOCAL_MODEL_KEY_HANDLE) {
        return Ok(key);
    }
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    vault.set("local_model", "api_key", &key)?;
    vault.save()?;
    Ok(key)
}

fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// What answers at the address of the local model.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    Ready,
    Loading,
    Nothing,
}

/// llama-server wants its key for everything but `/health`.
fn probe_client(key: Option<&str>, timeout: Duration) -> Result<reqwest::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(key) = key {
        let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))?;
        value.set_sensitive(true);
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
    Ok(reqwest::Client::builder()
        .default_headers(headers)
        .timeout(timeout)
        .build()?)
}

async fn look_at_server(base_url: &str, model: &str, key: &str) -> Found {
    let Ok(client) = probe_client(Some(key), Duration::from_secs(3)) else {
        return Found::Nothing;
    };
    let root = base_url.trim_end_matches("/v1");
    let Ok(health) = client.get(format!("{root}/health")).send().await else {
        return Found::Nothing;
    };
    // llama-server says so until the model is loaded.
    if health.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        return Found::Loading;
    }
    let Ok(resp) = client.get(format!("{base_url}/models")).send().await else {
        return Found::Nothing;
    };
    let list: serde_json::Value = resp.json().await.unwrap_or_default();
    let serves_it = list["data"]
        .as_array()
        .is_some_and(|models| models.iter().any(|m| m["id"] == model));
    if serves_it {
        Found::Ready
    } else {
        Found::Nothing
    }
}

/// Closing standard input tells the guard to stop the engine. Killing the guard itself would
/// leave the engine running, so that is only the last resort.
async fn stop_child(child: &mut Child) {
    if child.stdin.take().is_some()
        && tokio::time::timeout(GUARD_STOP_TIMEOUT, child.wait())
            .await
            .is_ok()
    {
        return;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Starts the engine, for llama.cpp through the guard if there is one.
fn spawn_engine(
    program: &Path,
    args: &[String],
    engine: EngineKind,
    key: Option<&str>,
    log_path: &Path,
) -> Result<Child> {
    if let Some(dir) = log_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let log = std::fs::File::create(log_path)?;
    let guard = engine_guard_program().filter(|_| engine == EngineKind::LlamaCpp);
    let mut cmd = match guard {
        Some(guard) => {
            let mut cmd = Command::new(guard);
            cmd.arg(ENGINE_GUARD_COMMAND).arg(program);
            cmd.stdin(Stdio::piped());
            cmd
        }
        None => {
            let mut cmd = Command::new(program);
            cmd.stdin(Stdio::null()).kill_on_drop(true);
            cmd
        }
    };
    cmd.args(args).stdout(log.try_clone()?).stderr(log);
    if let Some(key) = key {
        // Not on the command line, which every program on the computer can read.
        cmd.env("LLAMA_API_KEY", key);
    }
    #[cfg(windows)]
    cmd.creation_flags(crate::llama_engine::CREATE_NO_WINDOW);
    #[cfg(target_os = "linux")]
    if engine == EngineKind::LlamaCpp {
        crate::llama_engine::add_library_path(&mut cmd, program)?;
    }
    Ok(cmd.spawn()?)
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

fn log_tail(log_path: &Path) -> String {
    let raw = std::fs::read(log_path).unwrap_or_default();
    let text = String::from_utf8_lossy(&raw);
    let text = text.trim();
    let skip = text.chars().count().saturating_sub(400);
    text.chars().skip(skip).collect()
}

async fn wait_for_engine_ready(
    child: &mut Child,
    name: &str,
    bind_addr: &str,
    key: Option<&str>,
    timeout: Duration,
    log_path: &Path,
) -> Result<()> {
    let client = probe_client(key, Duration::from_secs(2))?;

    let health_url = format!("http://{bind_addr}/health");
    let models_url = format!("http://{bind_addr}/v1/models");
    let deadline = Instant::now() + timeout;

    loop {
        if let Some(status) = child.try_wait()? {
            let tail = log_tail(log_path);
            if tail.is_empty() {
                bail!("{name} exited before becoming ready ({status})");
            }
            bail!("{name} exited before becoming ready ({status}): {tail}");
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
                "timed out after {}s waiting for {name} at {bind_addr} (log: {})",
                timeout.as_secs(),
                log_path.display()
            );
        }

        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

/// Update `<data_dir>/config.toml` with the URL of the local model server and the model ID.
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

/// Points `config.toml` at a llama.cpp server. The tools run in Modesty there. The context is
/// far smaller than Barbatos offers, so an answer and its thinking may only take a part of it.
/// Returns the thinking level if it was changed.
fn point_config_at_llama(
    data_dir: &Path,
    managed: &ManagedEngine,
) -> Result<Option<ThinkingLevel>> {
    let first_time =
        load_first_run_state(data_dir).is_none_or(|state| state.managed_engine.is_none());
    let cfg_path =
        update_config_toml_for_pack(data_dir, &managed.base_url, &managed.served_model_id)?;
    let mut cfg = ModestyConfig::load(Some(&cfg_path))?;
    let context = managed.settings.context_tokens;
    cfg.tir_mode = "off".to_string();
    cfg.api_key = Some(LOCAL_MODEL_KEY_HANDLE.to_string());
    cfg.max_tokens = cfg.max_tokens.min(context / 4);
    cfg.reasoning_budget_tokens = cfg.reasoning_budget_tokens.min(context / 8);
    // A level the person chose stays.
    let untouched = cfg.thinking_level == ModestyConfig::default().thinking_level;
    let thinking = (first_time && untouched).then_some(ThinkingLevel::Low);
    if let Some(level) = thinking {
        cfg.thinking_level = level;
    }
    cfg.save_to(&cfg_path)?;
    Ok(thinking)
}

/// Construct an `EngineLaunchSpec` from an installed pack and recommendation entry.
pub fn launch_spec_for_pack(
    pack: &RecommendationPack,
    installed: &InstalledPack,
    active_profile_path: Option<PathBuf>,
    port: Option<u16>,
) -> EngineLaunchSpec {
    EngineLaunchSpec {
        pack_id: pack.pack_id.clone(),
        engine: pack.engine,
        program: installed.engine_program.clone(),
        pack_path: installed.path.clone(),
        vision_path: installed.vision_path.clone(),
        llama: pack.llama.clone(),
        barbatos_arch: pack.barbatos_arch.clone(),
        served_model_id: pack.served_model_id.clone(),
        active_profile_path,
        dflash2_dir: None,
        port: port.unwrap_or_else(|| match pack.engine {
            EngineKind::Barbatos => default_barbatos_port(),
            EngineKind::LlamaCpp => DEFAULT_LLAMA_PORT,
        }),
        ready_timeout: match pack.engine {
            EngineKind::Barbatos => Duration::from_secs(60),
            EngineKind::LlamaCpp => LLAMA_READY_TIMEOUT,
        },
    }
}

/// Writes a program for a test to start.
///
/// `cp` makes the file, not this process: Linux refuses to start a file that is open for writing, and
/// a process started by a test beside this one can hold it open for a moment.
#[cfg(all(test, unix))]
pub(crate) fn write_test_program(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let draft = path.with_extension("draft");
    std::fs::write(&draft, script).unwrap();
    std::fs::set_permissions(&draft, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = std::fs::remove_file(path);
    let copied = std::process::Command::new("cp")
        .arg("-p")
        .args([draft.as_path(), path])
        .status()
        .unwrap();
    assert!(copied.success());
    std::fs::remove_file(&draft).unwrap();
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
            engine: EngineKind::Barbatos,
            program: None,
            pack_path: pack_path.clone(),
            vision_path: None,
            llama: None,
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
            engine: EngineKind::Barbatos,
            program: None,
            pack_path,
            vision_path: None,
            llama: None,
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
        write_test_program(&mock_bin, &script);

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
            engine: EngineKind::Barbatos,
            program: None,
            pack_path,
            vision_path: None,
            llama: None,
            barbatos_arch: "qwen4_moe".to_string(),
            served_model_id: "qwen4-35b-a3b".to_string(),
            active_profile_path: Some(profile_path),
            dflash2_dir: None,
            port: 0,
            ready_timeout: Duration::from_secs(10),
        };

        let res = supervisor
            .launch_and_activate(spec, &data_dir, &runtime.vault, Some(&runtime))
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

    /// A stand-in for llama-server. `never ready` as the model name keeps it loading.
    #[cfg(unix)]
    fn write_mock_llama(dir: &Path) -> PathBuf {
        let path = dir.join("llama-server");
        let script = r#"#!/usr/bin/env python3
import http.server, json, os, sys
args = sys.argv[1:]
value = lambda flag: args[args.index(flag) + 1]
model = value("--alias")
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        loading = model == "never-ready"
        body = {"/health": {"status": "ok"}, "/v1/models": {"data": [{"id": model}]}}.get(self.path)
        allowed = self.path == "/health" or self.headers.get("Authorization") == "Bearer " + os.environ["LLAMA_API_KEY"]
        self.send_response(503 if loading else 401 if not allowed else 200 if body else 404)
        raw = json.dumps(body or {}).encode()
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
print("mock llama-server", " ".join(args), "key", len(os.environ["LLAMA_API_KEY"]), flush=True)
http.server.ThreadingHTTPServer((value("--host"), int(value("--port"))), H).serve_forever()
"#;
        write_test_program(&path, script);
        path
    }

    #[cfg(unix)]
    async fn key_of(rt: &ModestyRuntime) -> String {
        local_model_key(&mut *rt.vault.write().await).unwrap()
    }

    #[cfg(unix)]
    struct Llama {
        tmp: tempfile::TempDir,
        data_dir: PathBuf,
        program: PathBuf,
    }

    #[cfg(unix)]
    impl Llama {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().join("data");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::write(tmp.path().join("model.gguf"), b"GGUF").unwrap();
            let program = write_mock_llama(tmp.path());
            Self {
                tmp,
                data_dir,
                program,
            }
        }

        fn settings() -> LlamaSettings {
            LlamaSettings {
                context_tokens: 32_768,
                parallel_chats: 1,
                cache_type: crate::recommendations::CacheType::Q8_0,
                vision_on_cpu: false,
            }
        }

        fn spec(&self, model: &str) -> EngineLaunchSpec {
            EngineLaunchSpec {
                pack_id: "test".to_string(),
                engine: EngineKind::LlamaCpp,
                program: Some(self.program.clone()),
                pack_path: self.tmp.path().join("model.gguf"),
                vision_path: None,
                llama: Some(Self::settings()),
                barbatos_arch: String::new(),
                served_model_id: model.to_string(),
                active_profile_path: None,
                dflash2_dir: None,
                port: 0,
                ready_timeout: Duration::from_secs(20),
            }
        }

        fn runtime(&self, base_url: &str, model: &str) -> Arc<ModestyRuntime> {
            let cfg = ModestyConfig {
                data_dir: self.data_dir.to_string_lossy().into_owned(),
                base_url: base_url.to_string(),
                model: model.to_string(),
                ..ModestyConfig::default()
            };
            cfg.save_to(&self.data_dir.join("config.toml")).unwrap();
            ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap()
        }

        /// As if setup had finished some time ago.
        fn was_set_up(&self, base_url: &str) {
            let state = crate::model_installer::FirstRunState {
                completed: true,
                managed_engine: Some(ManagedEngine {
                    model_path: self.tmp.path().join("model.gguf"),
                    vision_path: None,
                    served_model_id: "local".to_string(),
                    settings: Self::settings(),
                    base_url: base_url.to_string(),
                }),
                ..Default::default()
            };
            save_first_run_state(&self.data_dir, &state).unwrap();
        }

        fn saved(&self) -> ModestyConfig {
            ModestyConfig::load(Some(&self.data_dir.join("config.toml"))).unwrap()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_starts_llama_and_moves_modesty_over_to_it() {
        let llama = Llama::new();
        let rt = llama.runtime("http://127.0.0.1:9/v1", "old-model");
        assert_eq!(rt.basalt.tir_mode(), "kernel_merge");
        let supervisor = EngineSupervisor::new();
        let done = supervisor
            .launch_and_activate(llama.spec("local"), &llama.data_dir, &rt.vault, Some(&rt))
            .await
            .unwrap();

        // Modesty now runs the tools itself, without a restart.
        assert_eq!(rt.basalt.tir_mode(), "off");
        assert_eq!(rt.active_base_url(), done.base_url);
        assert_eq!(rt.active_model().await, "local");
        assert_eq!(rt.active_thinking_level().await, ThinkingLevel::Low);
        let saved = llama.saved();
        assert_eq!(saved.tir_mode, "off");
        assert_eq!(saved.base_url, done.base_url);
        assert_eq!(saved.thinking_level, ThinkingLevel::Low);
        assert_eq!(
            (saved.max_tokens, saved.reasoning_budget_tokens),
            (8192, 4096)
        );
        assert_eq!(done.managed.unwrap().base_url, done.base_url);
        let log = std::fs::read_to_string(llama.data_dir.join("logs/engine.log")).unwrap();
        assert!(log.contains("--host 127.0.0.1"), "{log}");

        // The key is in the vault. The settings only name it, and nothing else shows it.
        assert_eq!(saved.api_key.as_deref(), Some(LOCAL_MODEL_KEY_HANDLE));
        let key = local_model_key(&mut *rt.vault.write().await).unwrap();
        assert!(key.len() == 64 && log.contains("key 64"), "{log}");
        assert!(!log.contains(&key) && !done.args.contains(&key));
        assert_eq!(rt.scrub(&format!("got {key}")).find(&key), None);

        supervisor.stop().await;
        assert_eq!(
            look_at_server(&done.base_url, "local", &key_of(&rt).await).await,
            Found::Nothing
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_model_comes_back_by_itself_and_leaves_the_chosen_model_alone() {
        let _guard = env_lock().lock().await;
        let llama = Llama::new();
        let port = pick_ephemeral_loopback_port().unwrap();
        let url = format!("http://127.0.0.1:{port}/v1");
        let rt = llama.runtime(&url, "nous/some-cloud-model");
        let first = EngineSupervisor::new();
        // Nothing was set up here, so there is nothing to start.
        assert_eq!(
            first.start_managed_engine(&rt).await.unwrap(),
            Upkeep::NothingToDo
        );

        llama.was_set_up(&url);
        std::env::set_var(crate::llama_engine::ENV_LLAMA_BIN, &llama.program);
        assert_eq!(
            first.start_managed_engine(&rt).await.unwrap(),
            Upkeep::Started
        );
        assert_eq!(
            look_at_server(&url, "local", &key_of(&rt).await).await,
            Found::Ready
        );
        assert_eq!(rt.active_model().await, "nous/some-cloud-model");
        assert_eq!(llama.saved().model, "nous/some-cloud-model");

        // A second Modesty on this computer uses it, and takes over when the first one ends.
        let second = EngineSupervisor::new();
        assert_eq!(
            second.start_managed_engine(&rt).await.unwrap(),
            Upkeep::NothingToDo
        );
        first.shut_down().await;
        assert_eq!(
            first.start_managed_engine(&rt).await.unwrap(),
            Upkeep::NothingToDo
        );
        assert_eq!(
            second.start_managed_engine(&rt).await.unwrap(),
            Upkeep::Started
        );
        second.stop().await;

        // The person has connected Modesty to another server.
        rt.reload_basalt_endpoint("http://127.0.0.1:9/v1", None)
            .await;
        assert_eq!(
            second.start_managed_engine(&rt).await.unwrap(),
            Upkeep::NothingToDo
        );
        std::env::remove_var(crate::llama_engine::ENV_LLAMA_BIN);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_taken_port_moves_the_model_and_a_loading_one_is_waited_for() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _guard = env_lock().lock().await;
        let llama = Llama::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let answer = Arc::new(std::sync::Mutex::new("503 Loading model"));
        let status = answer.clone();
        let other = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.read(&mut [0u8; 2048]).await;
                let status = *status.lock().unwrap();
                let head =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
            }
        });
        let rt = llama.runtime(&url, "local");
        llama.was_set_up(&url);
        std::env::set_var(crate::llama_engine::ENV_LLAMA_BIN, &llama.program);
        let supervisor = EngineSupervisor::new();
        assert_eq!(
            supervisor.start_managed_engine(&rt).await.unwrap(),
            Upkeep::LoadingElsewhere
        );

        // Some other program sits on the port.
        *answer.lock().unwrap() = "404 Not Found";
        assert_eq!(
            supervisor.start_managed_engine(&rt).await.unwrap(),
            Upkeep::Started
        );
        let moved = rt.active_base_url();
        assert_ne!(moved, url);
        assert_eq!(
            look_at_server(&moved, "local", &key_of(&rt).await).await,
            Found::Ready
        );
        assert_eq!(llama.saved().base_url, moved);
        let state = load_first_run_state(&llama.data_dir).unwrap();
        assert_eq!(state.managed_engine.unwrap().base_url, moved);
        supervisor.stop().await;
        other.abort();
        std::env::remove_var(crate::llama_engine::ENV_LLAMA_BIN);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn closing_modesty_does_not_wait_for_a_model_that_is_still_loading() {
        let llama = Llama::new();
        let supervisor = Arc::new(EngineSupervisor::new());
        let (spec, dir, starter) = (
            llama.spec("never-ready"),
            llama.data_dir.clone(),
            supervisor.clone(),
        );
        let start = tokio::spawn(async move {
            let vault = RwLock::new(SecretVault::in_memory());
            starter.launch_and_activate(spec, &dir, &vault, None).await
        });
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(!start.is_finished());
        let asked = Instant::now();
        supervisor.shut_down().await;
        assert!(asked.elapsed() < Duration::from_secs(3));
        let err = start.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("closing"), "{err}");
        assert!(!llama.data_dir.join("config.toml").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_model_that_does_not_start_says_why() {
        let llama = Llama::new();
        write_test_program(
            &llama.program,
            "#!/bin/sh\necho 'out of memory' >&2\nexit 3\n",
        );
        let err = EngineSupervisor::new()
            .launch_and_activate(
                llama.spec("local"),
                &llama.data_dir,
                &RwLock::new(SecretVault::in_memory()),
                None,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("llama.cpp exited") && err.contains("out of memory"),
            "{err}"
        );
    }
}
