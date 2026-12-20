use std::collections::BTreeMap;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use modesty_llm::BoxFuture;
use serde::{Deserialize, Serialize};

use super::TAILSCALE_CMD_TIMEOUT_SECS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteKind {
    Static,
    Proxy,
    External,
}

impl SiteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Proxy => "proxy",
            Self::External => "external",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteMode {
    Port,
    Path,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SiteExposure {
    #[default]
    Tailnet,
    Funnel,
}

impl SiteExposure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tailnet => "tailnet",
            Self::Funnel => "funnel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteSource {
    Managed,
    Pinned,
    Discovered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteProcessState {
    Stopped,
    Starting,
    Running,
    Restarting,
    Crashed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteProcessStatus {
    pub state: SiteProcessState,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub started_at: Option<String>,
    pub last_exit_code: Option<i32>,
    pub last_error: Option<String>,
}

impl Default for SiteProcessStatus {
    fn default() -> Self {
        Self {
            state: SiteProcessState::Stopped,
            pid: None,
            restarts: 0,
            started_at: None,
            last_exit_code: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TailscaleHostStatus {
    pub available: bool,
    pub online: bool,
    pub backend_state: String,
    pub dns_name: Option<String>,
    pub hostname: Option<String>,
    pub tailnet_name: Option<String>,
    pub ips: Vec<String>,
    pub funnel_capable: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LiveServeRoute {
    pub host: String,
    pub https_port: u16,
    pub mount_path: String,
    pub target_kind: String,
    pub target: String,
    pub exposure: SiteExposure,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_site_icon")]
    pub icon: String,
    pub kind: SiteKind,
    pub route_mode: RouteMode,
    #[serde(default)]
    pub https_port: Option<u16>,
    #[serde(default = "default_mount_path")]
    pub mount_path: String,
    #[serde(default)]
    pub exposure: SiteExposure,
    #[serde(default)]
    pub source_dir: Option<String>,
    #[serde(default)]
    pub upstream_url: Option<String>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub adopted: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn default_site_icon() -> String {
    "globe".to_string()
}

fn default_mount_path() -> String {
    "/".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SitesStoreFile {
    #[serde(default = "default_store_version")]
    pub(super) version: u32,
    #[serde(default)]
    pub(super) sites: Vec<SiteRecord>,
}

fn default_store_version() -> u32 {
    1
}

impl Default for SitesStoreFile {
    fn default() -> Self {
        Self {
            version: 1,
            sites: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub kind: SiteKind,
    pub route_mode: RouteMode,
    pub source: SiteSource,
    pub managed: bool,
    pub adopted: bool,
    pub pinned: bool,
    pub https_port: Option<u16>,
    pub mount_path: String,
    pub exposure: SiteExposure,
    pub url: String,
    pub serving: bool,
    pub source_dir: Option<String>,
    pub upstream_url: Option<String>,
    pub external_url: Option<String>,
    pub live_target: Option<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub auto_start: bool,
    pub has_command: bool,
    pub process: Option<SiteProcessStatus>,
    pub session_id: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SitesSnapshot {
    pub tailscale: TailscaleHostStatus,
    pub next_port: u16,
    pub sites: Vec<SiteView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreateSiteRequest {
    pub slug: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    /// "static", "proxy", or "external" (auto-inferred if omitted)
    #[serde(default)]
    pub kind: Option<SiteKind>,
    /// "port" (default) or "path" (port 443 subpath)
    #[serde(default)]
    pub route_mode: Option<RouteMode>,
    #[serde(default)]
    pub https_port: Option<u16>,
    #[serde(default)]
    pub mount_path: Option<String>,
    #[serde(default)]
    pub exposure: Option<SiteExposure>,
    #[serde(default)]
    pub confirm_funnel: bool,
    #[serde(default)]
    pub source_dir: Option<String>,
    /// Convenience inline index.html for one-shot static site creation
    #[serde(default)]
    pub html: Option<String>,
    /// Relative path -> content map written into `<data_dir>/sites/<slug>/`
    #[serde(default)]
    pub files: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub upstream_url: Option<String>,
    #[serde(default)]
    pub local_port: Option<u16>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub auto_start: Option<bool>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateSiteRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub auto_start: Option<bool>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub html: Option<String>,
    #[serde(default)]
    pub files: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptSiteRequest {
    pub https_port: u16,
    #[serde(default = "default_mount_path")]
    pub mount_path: String,
    pub slug: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteLogsResult {
    pub id: String,
    pub lines: Vec<String>,
    pub total_lines: usize,
    pub log_path: String,
    pub running: bool,
    pub process: Option<SiteProcessStatus>,
}

// ---------------------------------------------------------------------------
// Tailscale CLI Runner abstraction (testable offline)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TailscaleCmdOutput {
    pub success: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait TailscaleRunner: Send + Sync {
    fn run<'a>(&'a self, args: &'a [String]) -> BoxFuture<'a, Result<TailscaleCmdOutput>>;
}

pub struct SystemTailscaleRunner;

impl SystemTailscaleRunner {
    fn resolve_binary() -> PathBuf {
        if let Ok(explicit) = std::env::var("MODESTY_TAILSCALE_BIN") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let win_default = PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe");
            if win_default.exists() {
                return win_default;
            }
            PathBuf::from("tailscale")
        }
        #[cfg(target_os = "macos")]
        {
            for cand in [
                "/opt/homebrew/bin/tailscale",
                "/usr/local/bin/tailscale",
                "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            ] {
                if Path::new(cand).exists() {
                    return PathBuf::from(cand);
                }
            }
            PathBuf::from("tailscale")
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for cand in ["/usr/bin/tailscale", "/usr/local/bin/tailscale"] {
                if Path::new(cand).exists() {
                    return PathBuf::from(cand);
                }
            }
            PathBuf::from("tailscale")
        }
    }
}

impl TailscaleRunner for SystemTailscaleRunner {
    fn run<'a>(&'a self, args: &'a [String]) -> BoxFuture<'a, Result<TailscaleCmdOutput>> {
        Box::pin(async move {
            let bin = Self::resolve_binary();
            let mut cmd = tokio::process::Command::new(&bin);
            cmd.args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let fut = cmd.output();
            let output = tokio::time::timeout(Duration::from_secs(TAILSCALE_CMD_TIMEOUT_SECS), fut)
                .await
                .map_err(|_| {
                    anyhow!("tailscale command timed out after {TAILSCALE_CMD_TIMEOUT_SECS}s")
                })?
                .with_context(|| {
                    format!("failed to execute tailscale binary '{}'", bin.display())
                })?;
            Ok(TailscaleCmdOutput {
                success: output.status.success(),
                code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Validation & Formatting Helpers
// ---------------------------------------------------------------------------
