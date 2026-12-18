//! Tailscale-hosted sites manager, live discovery, and local dev-server supervision.
//!
//! Enables Modesty (via the `tailscale_site` builtin tool, `/api/sites` REST API,
//! CLI `modesty sites`, Desktop, PWA, TUI, iOS, and Android apps) to:
//! - Host static directories or inline HTML/file bundles over `tailscale serve`
//! - Reverse-proxy local loopback web apps over `tailscale serve` (with optional
//!   auto-restarting process supervision and secret-redacted logs)
//! - Auto-discover existing live `tailscale serve` routes on the current host
//! - Pin/bookmark Tailscale sites hosted on other tailnet nodes (e.g. WINHOST)
//!
//! Safety invariants:
//! - Tailnet-only by default (`exposure = "tailnet"`). Public Funnel requires
//!   explicit opt-in (`confirm_funnel = true`) and a Funnel-allowed port (443, 8443, 10000).
//! - Proxy upstreams are strictly loopback-only (`127.0.0.1`, `localhost`, `[::1]`),
//!   may never target Modesty's own host service ports (`DENIED_PROXY_UPSTREAM_PORTS`),
//!   and proxy sites are never Funnel-exposed: a proxy makes its upstream see an
//!   on-box loopback caller, a trust tier reserved for local processes.
//! - Static directories forbid sensitive credential paths (`.ssh`, `.gnupg`, `.kube`,
//!   `.aws`, and Modesty's data directory outside `<data_dir>/sites/<slug>`).
//! - Supervised commands are evaluated against `EffectPolicy::deny_command_patterns`
//!   and their logs are scrubbed through the shared `SecretRedactor`.

mod lifecycle;
mod supervisor;
#[cfg(test)]
mod tests;
mod types;
mod validation;

pub use self::types::{
    AdoptSiteRequest, CreateSiteRequest, LiveServeRoute, RouteMode, SiteExposure, SiteKind,
    SiteLogsResult, SiteProcessState, SiteProcessStatus, SiteRecord, SiteSource, SiteView,
    SitesSnapshot, SystemTailscaleRunner, TailscaleCmdOutput, TailscaleHostStatus, TailscaleRunner,
    UpdateSiteRequest,
};
pub use self::validation::{
    check_command_allowed, format_tailscale_url, is_sensitive_static_dir, parse_serve_status_json,
    parse_tailscale_status_json, sanitize_rel_site_file, validate_external_url,
    validate_loopback_upstream, validate_mount_path, validate_slug, validate_static_dir,
};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};

use anyhow::{anyhow, bail, Result};
use modesty_secrets::SecretRedactor;
use tokio::sync::Mutex;

use self::supervisor::SupervisedProcess;
use self::types::SitesStoreFile;
use self::validation::{
    allocate_next_port, friendly_name_from_discovered, route_matches_record, slug_from_discovered,
};

pub const DEFAULT_SITE_PORT_START: u16 = 8500;
pub const DEFAULT_SITE_PORT_END: u16 = 8599;
pub const ALLOWED_FUNNEL_PORTS: [u16; 3] = [443, 8443, 10000];
/// Loopback ports owned by Modesty's own host services. Proxy sites must never
/// target them: a proxy makes the upstream see an on-box loopback caller, which
/// is exactly the trust tier these services reserve for local processes.
pub const DENIED_PROXY_UPSTREAM_PORTS: &[u16] = &[
    8010, // Basalt door
    8011, // Basalt engine (legacy direct port)
    8012, // Barbatos engine
    8015, // Qwen4 decision adapter
    8120, // speech-to-text backend
    8790, // Modesty gateway
    8792, // Kindle Scribe notebook bridge
    8793, // Modesty demo gateway
    8795, // Modesty relay
    8800, // peer Modesty gateway (Morgan)
];
const MAX_SITE_FILES: usize = 128;
const MAX_SITE_FILE_BYTES: usize = 5 * 1024 * 1024;
const MAX_LOG_RING_LINES: usize = 400;
const TAILSCALE_CMD_TIMEOUT_SECS: u64 = 12;
const RESERVED_SLUGS: &[&str] = &[
    "status", "adopt", "new", "create", "pin", "all", "list", "logs", "start", "stop", "restart",
];

// ---------------------------------------------------------------------------
// TailscaleSitesManager
// ---------------------------------------------------------------------------

pub struct TailscaleSitesManager {
    data_dir: PathBuf,
    store_path: PathBuf,
    sites_root: PathBuf,
    logs_root: PathBuf,
    redactor: Arc<StdRwLock<SecretRedactor>>,
    runner: Arc<dyn TailscaleRunner>,
    store_lock: Mutex<()>,
    supervisors: Mutex<HashMap<String, SupervisedProcess>>,
}

impl TailscaleSitesManager {
    pub fn new(data_dir: PathBuf, redactor: Arc<StdRwLock<SecretRedactor>>) -> Self {
        Self::with_runner(data_dir, redactor, Arc::new(SystemTailscaleRunner))
    }

    pub fn with_runner(
        data_dir: PathBuf,
        redactor: Arc<StdRwLock<SecretRedactor>>,
        runner: Arc<dyn TailscaleRunner>,
    ) -> Self {
        let store_path = data_dir.join("sites.json");
        let sites_root = data_dir.join("sites");
        let logs_root = data_dir.join("sites-logs");
        Self {
            data_dir,
            store_path,
            sites_root,
            logs_root,
            redactor,
            runner,
            store_lock: Mutex::new(()),
            supervisors: Mutex::new(HashMap::new()),
        }
    }

    pub fn sites_root(&self) -> &Path {
        &self.sites_root
    }

    fn load_store_unlocked(&self) -> SitesStoreFile {
        let Ok(raw) = std::fs::read_to_string(&self.store_path) else {
            return SitesStoreFile::default();
        };
        serde_json::from_str::<SitesStoreFile>(&raw).unwrap_or_default()
    }

    fn save_store_unlocked(&self, store: &SitesStoreFile) -> Result<()> {
        if let Some(parent) = self.store_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(store)?;
        let tmp = self.store_path.with_extension("json.tmp");
        std::fs::write(&tmp, &body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.store_path)?;
        Ok(())
    }

    pub async fn tailscale_status(&self) -> TailscaleHostStatus {
        let args = vec!["status".to_string(), "--json".to_string()];
        match self.runner.run(&args).await {
            Ok(out) if out.success => match parse_tailscale_status_json(&out.stdout) {
                Ok(st) => st,
                Err(e) => TailscaleHostStatus {
                    available: true,
                    online: false,
                    error: Some(format!("failed to parse tailscale status: {e}")),
                    ..Default::default()
                },
            },
            Ok(out) => TailscaleHostStatus {
                available: true,
                online: false,
                error: Some(format!(
                    "tailscale status failed (exit {}): {}",
                    out.code,
                    out.stderr.trim()
                )),
                ..Default::default()
            },
            Err(e) => TailscaleHostStatus {
                available: false,
                online: false,
                error: Some(e.to_string()),
                ..Default::default()
            },
        }
    }

    pub async fn live_serve_routes(&self) -> Result<Vec<LiveServeRoute>> {
        let args = vec![
            "serve".to_string(),
            "status".to_string(),
            "--json".to_string(),
        ];
        let out = self.runner.run(&args).await?;
        if !out.success {
            let err_txt = out.stderr.trim();
            if err_txt.is_empty() && out.stdout.trim().is_empty() {
                return Ok(Vec::new());
            }
            bail!(
                "tailscale serve status failed (exit {}): {err_txt}",
                out.code
            );
        }
        parse_serve_status_json(&out.stdout)
    }

    pub async fn list_snapshot(&self) -> SitesSnapshot {
        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let records = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked().sites
        };
        let next_port = allocate_next_port(&records, &live);
        let sup_statuses = self.snapshot_process_statuses().await;
        let dns_fallback = ts
            .dns_name
            .as_deref()
            .or_else(|| live.first().map(|r| r.host.as_str()))
            .unwrap_or("localhost");

        let mut matched_live: HashSet<usize> = HashSet::new();
        let mut views: Vec<SiteView> = Vec::new();

        for rec in &records {
            let live_match = if rec.kind == SiteKind::External {
                None
            } else {
                live.iter()
                    .enumerate()
                    .find(|(_, r)| route_matches_record(rec, r))
            };
            if let Some((idx, _)) = live_match {
                matched_live.insert(idx);
            }
            let view = self.record_to_view(
                rec,
                live_match.map(|(_, r)| r),
                dns_fallback,
                sup_statuses.get(&rec.id).cloned(),
            );
            views.push(view);
        }

        // Append auto-discovered unmanaged live routes
        for (idx, route) in live.iter().enumerate() {
            if matched_live.contains(&idx) {
                continue;
            }
            let kind = if route.target_kind == "static" {
                SiteKind::Static
            } else {
                SiteKind::Proxy
            };
            let route_mode = if route.https_port == 443 && route.mount_path != "/" {
                RouteMode::Path
            } else {
                RouteMode::Port
            };
            let id = slug_from_discovered(route);
            let name = friendly_name_from_discovered(route);
            views.push(SiteView {
                id,
                name,
                description: format!(
                    "Live Tailscale serve ({} -> {})",
                    route.target_kind, route.target
                ),
                icon: if kind == SiteKind::Static {
                    "folder".to_string()
                } else {
                    "server".to_string()
                },
                kind,
                route_mode,
                source: SiteSource::Discovered,
                managed: false,
                adopted: false,
                pinned: false,
                https_port: Some(route.https_port),
                mount_path: route.mount_path.clone(),
                exposure: route.exposure,
                url: route.url.clone(),
                serving: true,
                source_dir: if kind == SiteKind::Static {
                    Some(route.target.clone())
                } else {
                    None
                },
                upstream_url: if kind == SiteKind::Proxy {
                    Some(route.target.clone())
                } else {
                    None
                },
                external_url: None,
                live_target: Some(route.target.clone()),
                command: None,
                cwd: None,
                auto_start: false,
                has_command: false,
                process: None,
                session_id: None,
                created_at: None,
                updated_at: None,
            });
        }

        views.sort_by(|a, b| {
            let tier = |s: &SiteView| -> u8 {
                if s.pinned {
                    0
                } else if s.source == SiteSource::Managed && s.serving {
                    1
                } else if s.source == SiteSource::Pinned {
                    2
                } else if s.source == SiteSource::Managed {
                    3
                } else {
                    4
                }
            };
            tier(a).cmp(&tier(b)).then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
        });

        SitesSnapshot {
            tailscale: ts,
            next_port,
            sites: views,
        }
    }

    pub async fn get_site(&self, id: &str) -> Option<SiteView> {
        let snap = self.list_snapshot().await;
        snap.sites.into_iter().find(|s| s.id == id)
    }

    fn record_to_view(
        &self,
        rec: &SiteRecord,
        live: Option<&LiveServeRoute>,
        dns_fallback: &str,
        proc_status: Option<SiteProcessStatus>,
    ) -> SiteView {
        let has_command = rec.command.as_deref().is_some_and(|c| !c.trim().is_empty());
        let process = if has_command {
            Some(proc_status.unwrap_or_default())
        } else {
            None
        };
        let (url, serving, source, managed, exposure) = match rec.kind {
            SiteKind::External => (
                rec.external_url.clone().unwrap_or_default(),
                true,
                SiteSource::Pinned,
                false,
                rec.exposure,
            ),
            SiteKind::Static | SiteKind::Proxy => {
                let u = live.map(|l| l.url.clone()).unwrap_or_else(|| {
                    format_tailscale_url(
                        dns_fallback,
                        rec.https_port.unwrap_or(443),
                        &rec.mount_path,
                    )
                });
                let exp = live.map(|l| l.exposure).unwrap_or(rec.exposure);
                (u, live.is_some(), SiteSource::Managed, true, exp)
            }
        };
        SiteView {
            id: rec.id.clone(),
            name: rec.name.clone(),
            description: rec.description.clone(),
            icon: rec.icon.clone(),
            kind: rec.kind,
            route_mode: rec.route_mode,
            source,
            managed,
            adopted: rec.adopted,
            pinned: rec.pinned,
            https_port: rec.https_port,
            mount_path: rec.mount_path.clone(),
            exposure,
            url,
            serving,
            source_dir: rec.source_dir.clone(),
            upstream_url: rec.upstream_url.clone(),
            external_url: rec.external_url.clone(),
            live_target: live.map(|l| l.target.clone()),
            command: rec.command.clone(),
            cwd: rec.cwd.clone(),
            auto_start: rec.auto_start,
            has_command,
            process,
            session_id: rec.session_id.clone(),
            created_at: Some(rec.created_at.clone()),
            updated_at: Some(rec.updated_at.clone()),
        }
    }

    async fn snapshot_process_statuses(&self) -> HashMap<String, SiteProcessStatus> {
        let sups = self.supervisors.lock().await;
        let mut out = HashMap::with_capacity(sups.len());
        for (id, sup) in sups.iter() {
            out.insert(id.clone(), sup.status.read().await.clone());
        }
        out
    }

    async fn find_record(&self, id: &str) -> Result<SiteRecord> {
        let _guard = self.store_lock.lock().await;
        self.load_store_unlocked()
            .sites
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| anyhow!("site '{id}' not found"))
    }

    async fn tailscale_serve(
        &self,
        https_port: u16,
        mount_path: &str,
        target: &str,
        exposure: SiteExposure,
    ) -> Result<()> {
        let sub = match exposure {
            SiteExposure::Tailnet => "serve",
            SiteExposure::Funnel => "funnel",
        };
        let mut args = vec![
            sub.to_string(),
            "--bg".to_string(),
            "--yes".to_string(),
            format!("--https={https_port}"),
        ];
        if !mount_path.is_empty() && mount_path != "/" {
            args.push(format!("--set-path={mount_path}"));
        }
        args.push(target.to_string());
        let out = self.runner.run(&args).await?;
        if !out.success {
            let msg = if !out.stderr.trim().is_empty() {
                out.stderr.trim().to_string()
            } else {
                out.stdout.trim().to_string()
            };
            bail!("tailscale {sub} failed (exit {}): {msg}", out.code);
        }
        Ok(())
    }

    async fn tailscale_unserve(
        &self,
        https_port: u16,
        mount_path: &str,
        exposure: SiteExposure,
    ) -> Result<()> {
        let mut args = vec!["serve".to_string(), format!("--https={https_port}")];
        if !mount_path.is_empty() && mount_path != "/" {
            args.push(format!("--set-path={mount_path}"));
        }
        args.push("off".to_string());
        let out = self.runner.run(&args).await?;
        if exposure == SiteExposure::Funnel {
            let mut fargs = vec!["funnel".to_string(), format!("--https={https_port}")];
            if !mount_path.is_empty() && mount_path != "/" {
                fargs.push(format!("--set-path={mount_path}"));
            }
            fargs.push("off".to_string());
            let _ = self.runner.run(&fargs).await;
        }
        if !out.success {
            let msg = out.stderr.trim();
            // Treat "not serving" / already off as idempotent success
            if !msg.to_ascii_lowercase().contains("no serve")
                && !msg.to_ascii_lowercase().contains("not found")
            {
                bail!("tailscale serve off failed (exit {}): {msg}", out.code);
            }
        }
        Ok(())
    }
}
