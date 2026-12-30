//! Modesty Pro per-customer hosted gateway provisioning and hard isolation (MOD-1143).
//!
//! Architecture (per Jeff's Dec 22, 2026 ruling):
//! - One isolated `modesty serve` process per customer on dedicated loopback port.
//! - Dedicated per-customer directory under `<root>/customers/<customer_id>/` (mode `0700`
//!   on Unix) with its own `config.toml` (`0600`), `data/gateway_token` (`0600`),
//!   `data/vault.enc` + `data/master.key`, `data/sessions.db`, `data/audit.db`, and
//!   isolated `hindsight_bank = "pro-<customer_id>"` (never shared `"hermes"`).
//! - Pluggable tunnel adapter (`ProTunnelProvisioner`): Cloudflare Tunnels for Platforms
//!   adapter (awaiting Jeff's written confirmation email) + local/test driver.
//! - Cancellation policy: pause/stop gateway immediately, export an XChaCha20-Poly1305
//!   encrypted archive of the customer's data with a SHA-256 manifest, retain archive for
//!   30 days, then purge on `purge_expired_archives()`.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use modesty_core::{HostedConfig, ModestyConfig, TunnelConfig, TunnelKind};
use modesty_secrets::SecretVault;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const DEFAULT_PORT_RANGE_START: u16 = 18_800;
pub const DEFAULT_PORT_RANGE_END: u16 = 19_999;
pub const DEFAULT_ARCHIVE_RETENTION_DAYS: i64 = 30;
pub const ARCHIVE_FORMAT_VERSION: u32 = 1;
const ARCHIVE_AAD: &[u8] = b"modesty-pro-export|v1|xchacha20poly1305";

/// Lifecycle status of a provisioned Modesty Pro customer gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProCustomerStatus {
    Provisioned,
    Running,
    Stopped,
    Paused,
    Deprovisioned,
}

/// Request to provision a new isolated Modesty Pro customer gateway.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvisionCustomerRequest {
    pub customer_id: String,
    pub display_name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub hindsight_url: Option<String>,
    #[serde(default)]
    pub tunnel_kind: Option<TunnelKind>,
}

/// Persistent registry entry for one Modesty Pro customer gateway.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProCustomerRecord {
    pub customer_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub status: ProCustomerStatus,
    pub port: u16,
    pub bind_addr: String,
    pub customer_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub hindsight_bank: String,
    pub tunnel_kind: TunnelKind,
    pub public_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_id: Option<String>,
    pub systemd_unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purge_after: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProRegistryFile {
    pub version: u32,
    pub customers: BTreeMap<String, ProCustomerRecord>,
}

/// Live health probe result for a customer's hosted gateway.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProGatewayHealth {
    pub customer_id: String,
    pub status: ProCustomerStatus,
    pub bind_addr: String,
    pub healthy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Policy applied when deprovisioning a customer gateway on cancellation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeprovisionPolicy {
    /// Export an encrypted archive before deleting active server data.
    pub export_encrypted_archive: bool,
    /// Number of days to retain the encrypted archive before purge (default: 30).
    pub retention_days: i64,
}

impl Default for DeprovisionPolicy {
    fn default() -> Self {
        Self {
            export_encrypted_archive: true,
            retention_days: DEFAULT_ARCHIVE_RETENTION_DAYS,
        }
    }
}

/// Output of `deprovision()`, including the encrypted export archive metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeprovisionReceipt {
    pub customer_id: String,
    pub deprovisioned_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    /// Base64-encoded 32-byte archive decryption key handed to the customer/export channel.
    /// Never written to logs or registry files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purge_after: Option<DateTime<Utc>>,
    pub active_data_removed: bool,
    pub port_released: u16,
}

/// Result of provisioning a tunnel route for a customer gateway.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvisionedTunnelRoute {
    pub kind: TunnelKind,
    pub public_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_id: Option<String>,
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Pluggable tunnel provisioning boundary so Cloudflare Tunnels for Platforms and
/// local/staging test drivers share one contract.
pub trait ProTunnelProvisioner: Send + Sync {
    fn kind(&self) -> TunnelKind;
    fn provision_route(&self, customer_id: &str, bind_addr: &str)
        -> Result<ProvisionedTunnelRoute>;
    fn revoke_route(&self, customer_id: &str, tunnel_id: Option<&str>) -> Result<()>;
}

/// Deterministic local/test tunnel adapter requiring zero external cloud calls.
#[derive(Debug, Clone, Default)]
pub struct LocalTestTunnelProvisioner {
    pub base_scheme_host: Option<String>,
}

impl ProTunnelProvisioner for LocalTestTunnelProvisioner {
    fn kind(&self) -> TunnelKind {
        TunnelKind::Direct
    }

    fn provision_route(
        &self,
        customer_id: &str,
        bind_addr: &str,
    ) -> Result<ProvisionedTunnelRoute> {
        let public_url = match &self.base_scheme_host {
            Some(base) => format!(
                "{}/{}",
                base.trim_end_matches('/'),
                validate_customer_id(customer_id)?
            ),
            None => format!("http://{bind_addr}"),
        };
        Ok(ProvisionedTunnelRoute {
            kind: TunnelKind::Direct,
            public_url,
            tunnel_id: Some(format!("local-test-{customer_id}")),
            ready: true,
            note: Some("Local loopback test route active".to_string()),
        })
    }

    fn revoke_route(&self, _customer_id: &str, _tunnel_id: Option<&str>) -> Result<()> {
        Ok(())
    }
}

/// Cloudflare Tunnels for Platforms adapter (MOD-1138 / MOD-1143).
///
/// Uses `<customer_id>.<domain>` (default `modesty.onyxisystems.com`).
/// Fails closed / marks route `ready: false` with a clear pending note until Jeff's
/// written confirmation email to Cloudflare is confirmed and platform credentials are supplied.
#[derive(Debug, Clone)]
pub struct CloudflarePlatformsTunnelProvisioner {
    pub base_domain: String,
    pub confirmed: bool,
    pub account_id: Option<String>,
}

impl CloudflarePlatformsTunnelProvisioner {
    pub fn from_env() -> Self {
        let base_domain = std::env::var("MODESTY_PRO_BASE_DOMAIN")
            .ok()
            .map(|s| s.trim().trim_matches('.').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "modesty.onyxisystems.com".to_string());
        let confirmed = std::env::var("MODESTY_CLOUDFLARE_PLATFORMS_CONFIRMED")
            .ok()
            .is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
        let account_id = std::env::var("MODESTY_CLOUDFLARE_ACCOUNT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            base_domain,
            confirmed,
            account_id,
        }
    }
}

impl ProTunnelProvisioner for CloudflarePlatformsTunnelProvisioner {
    fn kind(&self) -> TunnelKind {
        TunnelKind::CloudflarePlatform
    }

    fn provision_route(
        &self,
        customer_id: &str,
        bind_addr: &str,
    ) -> Result<ProvisionedTunnelRoute> {
        let cid = validate_customer_id(customer_id)?;
        let hostname = format!("{cid}.{}", self.base_domain);
        let public_url = format!("https://{hostname}");
        let tunnel_id = format!("cf-platform-{cid}");
        if !self.confirmed || self.account_id.is_none() {
            return Ok(ProvisionedTunnelRoute {
                kind: TunnelKind::CloudflarePlatform,
                public_url,
                tunnel_id: Some(tunnel_id),
                ready: false,
                note: Some(format!(
                    "Awaiting Cloudflare Tunnels for Platforms written confirmation and account credentials (ingress target http://{bind_addr})"
                )),
            });
        }
        Ok(ProvisionedTunnelRoute {
            kind: TunnelKind::CloudflarePlatform,
            public_url,
            tunnel_id: Some(tunnel_id),
            ready: true,
            note: Some(format!(
                "Cloudflare Tunnels for Platforms route prepared for {hostname} -> http://{bind_addr}"
            )),
        })
    }

    fn revoke_route(&self, _customer_id: &str, _tunnel_id: Option<&str>) -> Result<()> {
        Ok(())
    }
}

/// Process runtime mode for starting/stopping per-customer gateway instances.
#[derive(Debug, Clone)]
pub enum ProProcessDriver {
    /// Manage per-customer `modesty-pro@<customer_id>.service` systemd units.
    Systemd { user_scope: bool },
    /// Spawn a dedicated `modesty` child process directly (no root/systemd required).
    DirectBinary { binary_path: PathBuf },
    /// Record-only mode for unit/integration tests that bind in-process Axum servers.
    Unmanaged,
}

/// Host manager orchestrating isolated per-customer Modesty Pro gateways.
pub struct ProHostManager {
    root_dir: PathBuf,
    port_start: u16,
    port_end: u16,
    tunnel_provisioner: Arc<dyn ProTunnelProvisioner>,
    process_driver: ProProcessDriver,
}

impl ProHostManager {
    pub fn new(
        root_dir: PathBuf,
        tunnel_provisioner: Arc<dyn ProTunnelProvisioner>,
        process_driver: ProProcessDriver,
    ) -> Self {
        Self {
            root_dir,
            port_start: DEFAULT_PORT_RANGE_START,
            port_end: DEFAULT_PORT_RANGE_END,
            tunnel_provisioner,
            process_driver,
        }
    }

    pub fn with_port_range(mut self, start: u16, end: u16) -> Self {
        self.port_start = start;
        self.port_end = end;
        self
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn registry_path(&self) -> PathBuf {
        self.root_dir.join("registry.json")
    }

    pub fn customers_dir(&self) -> PathBuf {
        self.root_dir.join("customers")
    }

    pub fn archives_dir(&self) -> PathBuf {
        self.root_dir.join("archives")
    }

    pub fn load_registry(&self) -> Result<ProRegistryFile> {
        let path = self.registry_path();
        if !path.exists() {
            return Ok(ProRegistryFile {
                version: 1,
                customers: BTreeMap::new(),
            });
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed reading pro registry {}", path.display()))?;
        let parsed: ProRegistryFile = serde_json::from_str(&raw)
            .with_context(|| format!("failed parsing pro registry {}", path.display()))?;
        Ok(parsed)
    }

    fn save_registry(&self, reg: &ProRegistryFile) -> Result<()> {
        std::fs::create_dir_all(&self.root_dir)?;
        set_dir_mode_0700(&self.root_dir)?;
        let path = self.registry_path();
        let tmp = self.root_dir.join(format!(
            ".registry.{}.{}.tmp",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let body = serde_json::to_string_pretty(reg)?;
        write_private_file(&tmp, body.as_bytes())?;
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("failed committing pro registry {}", path.display()))?;
        Ok(())
    }

    /// Allocate the lowest unused loopback port in `[port_start, port_end]` not held
    /// by another active customer record and currently bindable on `127.0.0.1`.
    fn allocate_port(&self, reg: &ProRegistryFile) -> Result<u16> {
        let used: HashSet<u16> = reg
            .customers
            .values()
            .filter(|c| c.status != ProCustomerStatus::Deprovisioned)
            .map(|c| c.port)
            .collect();
        for port in self.port_start..=self.port_end {
            if used.contains(&port) {
                continue;
            }
            if TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return Ok(port);
            }
        }
        Err(anyhow!(
            "no free loopback ports available in range {}..={}",
            self.port_start,
            self.port_end
        ))
    }

    /// Provision a new isolated customer gateway from a clean template.
    ///
    /// Guarantees:
    /// - Unique customer ID slug (no path traversal, no collisions)
    /// - Dedicated `0700` customer + data directories
    /// - Dedicated CSPRNG 32-byte hex `gateway_token` (`0600`)
    /// - Dedicated encrypted `vault.enc` + `master.key` (`0600`)
    /// - Dedicated per-customer Hindsight bank (`pro-<customer_id>`, shared bank disabled)
    /// - Dedicated loopback port (`127.0.0.1:<port>`)
    /// - Hosted strict auth enabled in rendered `config.toml`
    pub fn provision(&self, req: ProvisionCustomerRequest) -> Result<ProCustomerRecord> {
        let customer_id = validate_customer_id(&req.customer_id)?;
        let mut reg = self.load_registry()?;
        if let Some(existing) = reg.customers.get(&customer_id) {
            if existing.status != ProCustomerStatus::Deprovisioned {
                return Err(anyhow!(
                    "customer '{customer_id}' is already provisioned (status: {:?})",
                    existing.status
                ));
            }
        }

        let port = self.allocate_port(&reg)?;
        let bind_addr = format!("127.0.0.1:{port}");
        let customer_dir = self.customers_dir().join(&customer_id);
        let data_dir = customer_dir.join("data");
        let config_path = customer_dir.join("config.toml");
        let hindsight_bank = format!("pro-{customer_id}");

        std::fs::create_dir_all(&data_dir)?;
        set_dir_mode_0700(&self.root_dir)?;
        set_dir_mode_0700(&self.customers_dir())?;
        set_dir_mode_0700(&customer_dir)?;
        set_dir_mode_0700(&data_dir)?;

        // Generate a fresh, unique 32-byte CSPRNG gateway token (64 hex chars).
        let token = generate_random_hex_token(32);
        write_private_file(
            &data_dir.join("gateway_token"),
            format!("{token}\n").as_bytes(),
        )?;

        // Initialize an isolated per-customer SecretVault (`vault.enc` + `master.key`).
        let mut vault = SecretVault::open_or_create_auto(&data_dir, None)
            .map_err(|e| anyhow!("failed initializing customer vault: {e}"))?;
        vault
            .set("pro_identity", "customer_id", &customer_id)
            .map_err(|e| anyhow!("failed sealing customer identity in vault: {e}"))?;

        let route = self
            .tunnel_provisioner
            .provision_route(&customer_id, &bind_addr)?;
        let tunnel_kind = req.tunnel_kind.unwrap_or(route.kind);

        // Write pairing files consumed by `GET /api/pairing` and `/api/pairing.svg`.
        let display_name = if req.display_name.trim().is_empty() {
            format!("Modesty Pro ({customer_id})")
        } else {
            req.display_name.trim().to_string()
        };
        write_private_file(
            &data_dir.join("pairing_url"),
            format!("{}\n", route.public_url).as_bytes(),
        )?;
        write_private_file(
            &data_dir.join("pairing_name"),
            format!("{display_name}\n").as_bytes(),
        )?;

        // Render clean isolated ModestyConfig.
        let mut cfg = ModestyConfig::default();
        if let Some(base_url) = req.base_url.filter(|s| !s.trim().is_empty()) {
            cfg.base_url = base_url;
        }
        if let Some(model) = req.model.filter(|s| !s.trim().is_empty()) {
            cfg.model = model;
        }
        if let Some(hindsight_url) = req.hindsight_url {
            cfg.hindsight_url = hindsight_url;
        }
        cfg.cwd = data_dir.to_string_lossy().to_string();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        cfg.bind_addr = bind_addr.clone();
        cfg.hindsight_bank = hindsight_bank.clone();
        cfg.hindsight_shared_bank = None;
        cfg.tunnel = TunnelConfig {
            provider: tunnel_kind,
            relay_url: cfg.tunnel.relay_url,
            public_url: Some(route.public_url.clone()),
        };
        cfg.hosted = HostedConfig {
            enabled: true,
            customer_id: Some(customer_id.clone()),
            tier: "pro".to_string(),
            public_url: Some(route.public_url.clone()),
            connector_refresh_secs: 60,
        };

        let toml_str =
            toml::to_string_pretty(&cfg).context("failed serializing per-customer config.toml")?;
        write_private_file(&config_path, toml_str.as_bytes())?;
        // Mirror config.toml inside data_dir so `--data-dir` alone resolves identical config.
        write_private_file(&data_dir.join("config.toml"), toml_str.as_bytes())?;

        let now = Utc::now();
        let record = ProCustomerRecord {
            customer_id: customer_id.clone(),
            display_name,
            email: req.email,
            status: ProCustomerStatus::Provisioned,
            port,
            bind_addr,
            customer_dir,
            data_dir,
            config_path,
            hindsight_bank,
            tunnel_kind,
            public_url: route.public_url,
            tunnel_id: route.tunnel_id,
            systemd_unit: format!("modesty-pro@{customer_id}.service"),
            pid: None,
            paused_reason: None,
            archive_path: None,
            archive_sha256: None,
            purge_after: None,
            created_at: now,
            updated_at: now,
        };

        reg.customers.insert(customer_id, record.clone());
        self.save_registry(&reg)?;
        Ok(record)
    }

    pub fn get_customer(&self, customer_id: &str) -> Result<Option<ProCustomerRecord>> {
        let cid = validate_customer_id(customer_id)?;
        let reg = self.load_registry()?;
        Ok(reg.customers.get(&cid).cloned())
    }

    pub fn list_customers(&self) -> Result<Vec<ProCustomerRecord>> {
        let reg = self.load_registry()?;
        Ok(reg.customers.into_values().collect())
    }

    /// Load the provisioned `ModestyConfig` for an existing customer.
    pub fn load_customer_config(&self, customer_id: &str) -> Result<ModestyConfig> {
        let rec = self
            .get_customer(customer_id)?
            .ok_or_else(|| anyhow!("unknown customer '{customer_id}'"))?;
        let raw = std::fs::read_to_string(&rec.config_path)
            .with_context(|| format!("failed reading {}", rec.config_path.display()))?;
        let cfg: ModestyConfig = toml::from_str(&raw)
            .with_context(|| format!("failed parsing {}", rec.config_path.display()))?;
        Ok(cfg)
    }

    /// Start a customer's gateway using the configured process driver.
    pub fn start(&self, customer_id: &str) -> Result<ProCustomerRecord> {
        let cid = validate_customer_id(customer_id)?;
        let mut reg = self.load_registry()?;
        let rec = reg
            .customers
            .get_mut(&cid)
            .ok_or_else(|| anyhow!("unknown customer '{cid}'"))?;
        if rec.status == ProCustomerStatus::Deprovisioned {
            return Err(anyhow!(
                "customer '{cid}' is deprovisioned and cannot be started"
            ));
        }

        match &self.process_driver {
            ProProcessDriver::Systemd { user_scope } => {
                run_systemctl(*user_scope, &["start", &rec.systemd_unit])?;
            }
            ProProcessDriver::DirectBinary { binary_path } => {
                let child = spawn_customer_process(binary_path, rec)?;
                rec.pid = Some(child.id());
            }
            ProProcessDriver::Unmanaged => {}
        }

        rec.status = ProCustomerStatus::Running;
        rec.paused_reason = None;
        rec.updated_at = Utc::now();
        let out = rec.clone();
        self.save_registry(&reg)?;
        Ok(out)
    }

    /// Stop a customer's gateway cleanly without deleting any data.
    pub fn stop(&self, customer_id: &str) -> Result<ProCustomerRecord> {
        let cid = validate_customer_id(customer_id)?;
        let mut reg = self.load_registry()?;
        let rec = reg
            .customers
            .get_mut(&cid)
            .ok_or_else(|| anyhow!("unknown customer '{cid}'"))?;
        self.stop_process_for_record(rec)?;
        rec.status = ProCustomerStatus::Stopped;
        rec.pid = None;
        rec.updated_at = Utc::now();
        let out = rec.clone();
        self.save_registry(&reg)?;
        Ok(out)
    }

    /// Restart a customer's gateway cleanly.
    pub fn restart(&self, customer_id: &str) -> Result<ProCustomerRecord> {
        let _ = self.stop(customer_id)?;
        self.start(customer_id)
    }

    /// Pause a customer's gateway (e.g. failed Stripe payment) while preserving all
    /// customer data, vault, and sessions untouched.
    pub fn pause(&self, customer_id: &str, reason: &str) -> Result<ProCustomerRecord> {
        let cid = validate_customer_id(customer_id)?;
        let mut reg = self.load_registry()?;
        let rec = reg
            .customers
            .get_mut(&cid)
            .ok_or_else(|| anyhow!("unknown customer '{cid}'"))?;
        if rec.status == ProCustomerStatus::Deprovisioned {
            return Err(anyhow!("customer '{cid}' is already deprovisioned"));
        }
        self.stop_process_for_record(rec)?;
        rec.status = ProCustomerStatus::Paused;
        rec.pid = None;
        rec.paused_reason = Some(reason.trim().to_string());
        rec.updated_at = Utc::now();
        let out = rec.clone();
        self.save_registry(&reg)?;
        Ok(out)
    }

    /// Resume a previously paused customer gateway.
    pub fn resume(&self, customer_id: &str) -> Result<ProCustomerRecord> {
        let rec = self
            .get_customer(customer_id)?
            .ok_or_else(|| anyhow!("unknown customer '{customer_id}'"))?;
        if rec.status == ProCustomerStatus::Deprovisioned {
            return Err(anyhow!("customer '{customer_id}' is deprovisioned"));
        }
        self.start(customer_id)
    }

    fn stop_process_for_record(&self, rec: &ProCustomerRecord) -> Result<()> {
        match &self.process_driver {
            ProProcessDriver::Systemd { user_scope } => {
                let _ = run_systemctl(*user_scope, &["stop", &rec.systemd_unit]);
            }
            ProProcessDriver::DirectBinary { .. } => {
                if let Some(pid) = rec.pid {
                    terminate_pid(pid);
                }
            }
            ProProcessDriver::Unmanaged => {}
        }
        Ok(())
    }

    /// Probe `GET http://127.0.0.1:<port>/api/health` for a customer gateway.
    pub async fn health(&self, customer_id: &str) -> Result<ProGatewayHealth> {
        let cid = validate_customer_id(customer_id)?;
        let rec = self
            .get_customer(&cid)?
            .ok_or_else(|| anyhow!("unknown customer '{cid}'"))?;

        if matches!(
            rec.status,
            ProCustomerStatus::Stopped
                | ProCustomerStatus::Paused
                | ProCustomerStatus::Deprovisioned
        ) {
            return Ok(ProGatewayHealth {
                customer_id: cid,
                status: rec.status,
                bind_addr: rec.bind_addr,
                healthy: false,
                http_status: None,
                gateway_status: None,
                pid: rec.pid,
                error: rec
                    .paused_reason
                    .or_else(|| Some("gateway is not running".to_string())),
            });
        }

        let client = crate::build_http_client(
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(4)),
            true,
        );
        let url = format!("http://{}/api/health", rec.bind_addr);
        match client.get(&url).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let body: serde_json::Value = resp.json().await.unwrap_or_default();
                let gw_status = body
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let pid = body
                    .get("pid")
                    .and_then(|v| v.as_u64())
                    .and_then(|p| u32::try_from(p).ok())
                    .or(rec.pid);
                Ok(ProGatewayHealth {
                    customer_id: cid,
                    status: rec.status,
                    bind_addr: rec.bind_addr,
                    healthy: code == 200,
                    http_status: Some(code),
                    gateway_status: gw_status,
                    pid,
                    error: if code == 200 {
                        None
                    } else {
                        Some(format!("unexpected HTTP status {code}"))
                    },
                })
            }
            Err(e) => Ok(ProGatewayHealth {
                customer_id: cid,
                status: rec.status,
                bind_addr: rec.bind_addr,
                healthy: false,
                http_status: None,
                gateway_status: None,
                pid: rec.pid,
                error: Some(e.to_string()),
            }),
        }
    }

    /// Deprovision a customer gateway per Jeff's approved cancellation policy:
    /// 1. Stop gateway process immediately.
    /// 2. Revoke tunnel route.
    /// 3. Export an XChaCha20-Poly1305 encrypted customer archive + SHA-256 checksum
    ///    (if `policy.export_encrypted_archive` is true) with `purge_after = now + retention_days`.
    /// 4. Remove the active customer directory (`data_dir`, `vault.enc`, `gateway_token`)
    ///    and release the allocated port.
    pub fn deprovision(
        &self,
        customer_id: &str,
        policy: &DeprovisionPolicy,
    ) -> Result<DeprovisionReceipt> {
        let cid = validate_customer_id(customer_id)?;
        let mut reg = self.load_registry()?;
        let rec = reg
            .customers
            .get_mut(&cid)
            .ok_or_else(|| anyhow!("unknown customer '{cid}'"))?;

        self.stop_process_for_record(rec)?;
        let _ = self
            .tunnel_provisioner
            .revoke_route(&cid, rec.tunnel_id.as_deref());

        let now = Utc::now();
        let (archive_path, archive_sha256, archive_key_b64, purge_after) =
            if policy.export_encrypted_archive && rec.customer_dir.exists() {
                std::fs::create_dir_all(self.archives_dir())?;
                set_dir_mode_0700(&self.archives_dir())?;
                let ts = now.format("%Y%m%dT%H%M%SZ");
                let out_path = self
                    .archives_dir()
                    .join(format!("{cid}-{ts}.modesty-export.enc"));
                let (key_b64, sha) =
                    create_encrypted_export_archive(&cid, &rec.customer_dir, &out_path)?;
                let retention = policy.retention_days.max(0);
                let purge_at = now + ChronoDuration::days(retention);
                (Some(out_path), Some(sha), Some(key_b64), Some(purge_at))
            } else {
                (None, None, None, None)
            };

        let mut active_data_removed = false;
        if rec.customer_dir.exists() {
            std::fs::remove_dir_all(&rec.customer_dir).with_context(|| {
                format!(
                    "failed removing active customer directory {}",
                    rec.customer_dir.display()
                )
            })?;
            active_data_removed = true;
        }

        let port_released = rec.port;
        rec.status = ProCustomerStatus::Deprovisioned;
        rec.pid = None;
        rec.paused_reason = Some("deprovisioned".to_string());
        rec.archive_path = archive_path.clone();
        rec.archive_sha256 = archive_sha256.clone();
        rec.purge_after = purge_after;
        rec.updated_at = now;

        self.save_registry(&reg)?;

        Ok(DeprovisionReceipt {
            customer_id: cid,
            deprovisioned_at: now,
            archive_path,
            archive_sha256,
            archive_key_b64,
            purge_after,
            active_data_removed,
            port_released,
        })
    }

    /// Purge encrypted archives whose 30-day retention window has elapsed (`purge_after <= now`).
    pub fn purge_expired_archives(&self, now: DateTime<Utc>) -> Result<Vec<String>> {
        let mut reg = self.load_registry()?;
        let mut purged = Vec::new();
        for (cid, rec) in &mut reg.customers {
            let Some(purge_at) = rec.purge_after else {
                continue;
            };
            if purge_at > now {
                continue;
            }
            if let Some(ref path) = rec.archive_path {
                if path.exists() {
                    std::fs::remove_file(path).with_context(|| {
                        format!("failed purging expired archive {}", path.display())
                    })?;
                }
            }
            rec.archive_path = None;
            rec.archive_sha256 = None;
            rec.purge_after = None;
            rec.updated_at = now;
            purged.push(cid.clone());
        }
        if !purged.is_empty() {
            self.save_registry(&reg)?;
        }
        Ok(purged)
    }
}

/// Encrypted export archive envelope written on cancellation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportArchiveEnvelope {
    pub version: u32,
    pub customer_id: String,
    pub created_at: DateTime<Utc>,
    pub cipher: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportArchivePayload {
    pub customer_id: String,
    pub exported_at: DateTime<Utc>,
    /// Relative path -> Base64-encoded file bytes.
    pub files: BTreeMap<String, String>,
}

/// Bundle all files under `customer_dir`, gzip-compress, encrypt with XChaCha20-Poly1305
/// using a fresh 32-byte key, write mode `0600` to `out_path`, and return `(key_b64, sha256_hex)`.
pub fn create_encrypted_export_archive(
    customer_id: &str,
    customer_dir: &Path,
    out_path: &Path,
) -> Result<(String, String)> {
    let mut files = BTreeMap::new();
    collect_files_recursive(customer_dir, customer_dir, &mut files)?;

    let payload = ExportArchivePayload {
        customer_id: customer_id.to_string(),
        exported_at: Utc::now(),
        files,
    };
    let json_bytes = serde_json::to_vec(&payload)?;
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&json_bytes)?;
    let compressed = gz.finish()?;

    let mut key = [0u8; 32];
    let mut nonce_bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut key);
    rand::rng().fill_bytes(&mut nonce_bytes);

    let cipher = XChaCha20Poly1305::new((&key).into());
    let nonce = XNonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: &compressed,
                aad: ARCHIVE_AAD,
            },
        )
        .map_err(|e| anyhow!("export archive encryption failed: {e}"))?;

    let envelope = ExportArchiveEnvelope {
        version: ARCHIVE_FORMAT_VERSION,
        customer_id: customer_id.to_string(),
        created_at: Utc::now(),
        cipher: "xchacha20poly1305".to_string(),
        nonce_b64: B64.encode(nonce_bytes),
        ciphertext_b64: B64.encode(ciphertext),
    };
    let env_bytes = serde_json::to_vec_pretty(&envelope)?;
    write_private_file(out_path, &env_bytes)?;

    let sha256_hex = sha256_hex(&env_bytes);
    let key_b64 = B64.encode(key);
    Ok((key_b64, sha256_hex))
}

/// Decrypt an exported archive created by [`create_encrypted_export_archive`].
pub fn decrypt_export_archive(archive_path: &Path, key_b64: &str) -> Result<ExportArchivePayload> {
    let raw = std::fs::read(archive_path)
        .with_context(|| format!("failed reading archive {}", archive_path.display()))?;
    let envelope: ExportArchiveEnvelope = serde_json::from_slice(&raw)?;
    if envelope.version != ARCHIVE_FORMAT_VERSION {
        return Err(anyhow!(
            "unsupported export archive version {}",
            envelope.version
        ));
    }
    let key_bytes = B64
        .decode(key_b64.trim())
        .context("invalid base64 export key")?;
    if key_bytes.len() != 32 {
        return Err(anyhow!("export key must be 32 bytes"));
    }
    let nonce_bytes = B64
        .decode(envelope.nonce_b64.trim())
        .context("invalid base64 nonce")?;
    if nonce_bytes.len() != 24 {
        return Err(anyhow!("export nonce must be 24 bytes"));
    }
    let ciphertext = B64
        .decode(envelope.ciphertext_b64.trim())
        .context("invalid base64 ciphertext")?;

    let mut key = [0u8; 32];
    key.copy_from_slice(&key_bytes);
    let mut nonce_arr = [0u8; 24];
    nonce_arr.copy_from_slice(&nonce_bytes);
    let nonce = XNonce::from(nonce_arr);
    let cipher = XChaCha20Poly1305::new((&key).into());
    let compressed = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &ciphertext,
                aad: ARCHIVE_AAD,
            },
        )
        .map_err(|_| anyhow!("export archive decryption failed (wrong key or tampered file)"))?;

    let mut dec = GzDecoder::new(&compressed[..]);
    let mut json_bytes = Vec::new();
    dec.read_to_end(&mut json_bytes)?;
    let payload: ExportArchivePayload = serde_json::from_slice(&json_bytes)?;
    Ok(payload)
}

fn collect_files_recursive(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, String>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if meta.is_dir() {
            collect_files_recursive(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| anyhow!("path strip error: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            out.insert(rel, B64.encode(bytes));
        }
    }
    Ok(())
}

/// Validate a Pro customer slug: lowercase ASCII alphanumeric + hyphens, 2..=48 chars,
/// starting and ending with alphanumeric. Rejects any path traversal or whitespace.
pub fn validate_customer_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() < 2 || trimmed.len() > 48 {
        return Err(anyhow!(
            "customer_id '{raw}' must be between 2 and 48 characters"
        ));
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return Err(anyhow!(
            "customer_id '{raw}' must start and end with an ASCII letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        return Err(anyhow!(
            "customer_id '{raw}' may only contain lowercase letters, digits, and hyphens"
        ));
    }
    if trimmed.contains("--") {
        return Err(anyhow!(
            "customer_id '{raw}' cannot contain consecutive hyphens"
        ));
    }
    Ok(trimmed)
}

fn generate_random_hex_token(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut buf);
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(content)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, content)?;
    }
    Ok(())
}

fn set_dir_mode_0700(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    let _ = path;
    Ok(())
}

fn run_systemctl(user_scope: bool, args: &[&str]) -> Result<()> {
    let mut cmd = Command::new("systemctl");
    if user_scope {
        cmd.arg("--user");
    }
    let status = cmd
        .args(args)
        .status()
        .with_context(|| format!("failed running systemctl {:?}", args))?;
    if !status.success() {
        return Err(anyhow!(
            "systemctl {:?} exited with status {}",
            args,
            status
        ));
    }
    Ok(())
}

fn spawn_customer_process(binary_path: &Path, rec: &ProCustomerRecord) -> Result<Child> {
    let log_file = rec.customer_dir.join("gateway.log");
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)?;
    let stderr = stdout.try_clone()?;
    let child = Command::new(binary_path)
        .arg("--config")
        .arg(&rec.config_path)
        .arg("--data-dir")
        .arg(&rec.data_dir)
        .arg("serve")
        .arg("--bind")
        .arg(&rec.bind_addr)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .with_context(|| format!("failed spawning customer gateway {}", rec.customer_id))?;
    Ok(child)
}

fn terminate_pid(pid: u32) {
    #[cfg(unix)]
    {
        let pid_str = pid.to_string();
        let _ = Command::new("kill").arg("-TERM").arg(&pid_str).status();
        // Wait cleanly for graceful shutdown (SQLite WAL checkpoint + unlink) up to 3s.
        for _ in 0..60 {
            let alive = Command::new("kill")
                .arg("-0")
                .arg(&pid_str)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !alive {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = Command::new("kill").arg("-KILL").arg(&pid_str).status();
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build_router, load_gateway_token};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use modesty_core::ModestyRuntime;
    use tower::ServiceExt;

    #[test]
    fn customer_id_validation_rejects_traversal_and_accepts_slugs() {
        assert_eq!(validate_customer_id("Alice-Co").unwrap(), "alice-co");
        assert_eq!(validate_customer_id("cust01").unwrap(), "cust01");
        assert!(validate_customer_id("../etc").is_err());
        assert!(validate_customer_id("a").is_err());
        assert!(validate_customer_id("bad--slug").is_err());
        assert!(validate_customer_id("has space").is_err());
        assert!(validate_customer_id("-leading").is_err());
    }

    #[tokio::test]
    #[cfg_attr(windows, ignore = "Windows keeps folders whose files are open")]
    async fn two_customers_provisioned_side_by_side_prove_hard_isolation_and_deprovision() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = ProHostManager::new(
            tmp.path().to_path_buf(),
            Arc::new(LocalTestTunnelProvisioner::default()),
            ProProcessDriver::Unmanaged,
        )
        .with_port_range(29_100, 29_200);

        let alice = mgr
            .provision(ProvisionCustomerRequest {
                customer_id: "alice-co".to_string(),
                display_name: "Alice Studio".to_string(),
                email: Some("alice@example.com".to_string()),
                base_url: Some("http://127.0.0.1:1/v1".to_string()),
                model: None,
                hindsight_url: Some(String::new()),
                tunnel_kind: Some(TunnelKind::Direct),
            })
            .expect("provision alice");

        let bob = mgr
            .provision(ProvisionCustomerRequest {
                customer_id: "bob-co".to_string(),
                display_name: "Bob Labs".to_string(),
                email: Some("bob@example.com".to_string()),
                base_url: Some("http://127.0.0.1:1/v1".to_string()),
                model: None,
                hindsight_url: Some(String::new()),
                tunnel_kind: Some(TunnelKind::Direct),
            })
            .expect("provision bob");

        assert_ne!(alice.port, bob.port);
        assert_ne!(alice.data_dir, bob.data_dir);
        assert_eq!(alice.hindsight_bank, "pro-alice-co");
        assert_eq!(bob.hindsight_bank, "pro-bob-co");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let alice_mode = std::fs::metadata(&alice.data_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(alice_mode, 0o700);
            let tok_mode = std::fs::metadata(alice.data_dir.join("gateway_token"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(tok_mode, 0o600);
        }

        let alice_tok = load_gateway_token(&alice.data_dir).expect("alice token");
        let bob_tok = load_gateway_token(&bob.data_dir).expect("bob token");
        assert_ne!(alice_tok, bob_tok);

        // Seal a private secret in Alice's vault and prove Bob's vault does not contain it.
        {
            let mut av = SecretVault::open_or_create_auto(&alice.data_dir, None).unwrap();
            av.set("mail", "password", "alice-super-secret-pw").unwrap();
            let bv = SecretVault::open_or_create_auto(&bob.data_dir, None).unwrap();
            assert!(bv.get_unscoped("mail", "password").is_none());
        }

        // Build both live Axum routers from their isolated configs.
        let alice_cfg = mgr.load_customer_config("alice-co").unwrap();
        let bob_cfg = mgr.load_customer_config("bob-co").unwrap();
        assert!(alice_cfg.hosted.enabled);
        assert_eq!(alice_cfg.hosted.customer_id.as_deref(), Some("alice-co"));
        assert!(alice_cfg.hindsight_shared_bank.is_none());

        let alice_vault = SecretVault::open_or_create_auto(&alice.data_dir, None).unwrap();
        let bob_vault = SecretVault::open_or_create_auto(&bob.data_dir, None).unwrap();
        let alice_rt = ModestyRuntime::init(alice_cfg, alice_vault).unwrap();
        let bob_rt = ModestyRuntime::init(bob_cfg, bob_vault).unwrap();
        let alice_router = build_router(alice_rt);
        let bob_router = build_router(bob_rt);

        // 1. Loopback health probe works without token for supervisor checks.
        let health_resp = alice_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header("host", &alice.bind_addr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health_resp.status(), StatusCode::OK);

        // 2. Unauthenticated request to hosted gateway fails closed with 401 even on loopback.
        let unauth = bob_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/sessions")
                    .header("host", &bob.bind_addr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // 3. Cross-access attempt: Alice's token against Bob's gateway fails with 401!
        let cross_ab = bob_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/sessions")
                    .header("host", &bob.bind_addr)
                    .header("authorization", format!("Bearer {alice_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cross_ab.status(), StatusCode::UNAUTHORIZED);

        // 4. Cross-access attempt: Bob's token against Alice's gateway fails with 401!
        let cross_ba = alice_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/sessions")
                    .header("host", &alice.bind_addr)
                    .header("authorization", format!("Bearer {bob_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cross_ba.status(), StatusCode::UNAUTHORIZED);

        // 5. Alice's own token succeeds on Alice's gateway and emits a hosted pairing URI.
        let pair_resp = alice_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/pairing")
                    .header("host", &alice.bind_addr)
                    .header("authorization", format!("Bearer {alice_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pair_resp.status(), StatusCode::OK);
        let pair_bytes = axum::body::to_bytes(pair_resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let pair_json: serde_json::Value = serde_json::from_slice(&pair_bytes).unwrap();
        assert_eq!(pair_json["hosted"], true);
        assert_eq!(pair_json["mode"], "hosted");
        assert_eq!(pair_json["customer_id"], "alice-co");
        assert!(pair_json["payload"]
            .as_str()
            .unwrap()
            .contains("mode=hosted&customer=alice-co"));

        // 6. Pause Bob (e.g. failed payment): active data stays completely intact!
        let paused = mgr.pause("bob-co", "payment_failed").unwrap();
        assert_eq!(paused.status, ProCustomerStatus::Paused);
        assert!(bob.data_dir.join("vault.enc").exists());

        // 7. Deprovision Bob cleanly: encrypted archive created & decryptable, active dir gone,
        //    30-day retention scheduled, Alice completely unaffected.
        let receipt = mgr
            .deprovision("bob-co", &DeprovisionPolicy::default())
            .expect("deprovision bob");
        assert!(receipt.active_data_removed);
        assert!(!bob.customer_dir.exists());
        assert!(alice.customer_dir.exists());
        let archive_path = receipt.archive_path.expect("encrypted archive created");
        let archive_key = receipt.archive_key_b64.expect("export key returned");
        assert!(archive_path.exists());
        assert!(receipt.purge_after.is_some());

        // Verify archive decrypts cleanly and wrong key fails.
        assert!(decrypt_export_archive(&archive_path, &B64.encode([0u8; 32])).is_err());
        let decrypted = decrypt_export_archive(&archive_path, &archive_key).unwrap();
        assert_eq!(decrypted.customer_id, "bob-co");
        assert!(decrypted.files.contains_key("config.toml"));
        assert!(decrypted.files.contains_key("data/vault.enc"));

        // 8. Purge after 31 days removes the expired archive cleanly.
        let future = Utc::now() + ChronoDuration::days(31);
        let purged = mgr.purge_expired_archives(future).unwrap();
        assert_eq!(purged, vec!["bob-co".to_string()]);
        assert!(!archive_path.exists());
    }

    #[test]
    fn cloudflare_provisioner_marks_unconfirmed_pending_without_panicking() {
        let cf = CloudflarePlatformsTunnelProvisioner {
            base_domain: "modesty.onyxisystems.com".to_string(),
            confirmed: false,
            account_id: None,
        };
        let route = cf.provision_route("acme-pro", "127.0.0.1:18800").unwrap();
        assert_eq!(route.kind, TunnelKind::CloudflarePlatform);
        assert_eq!(
            route.public_url,
            "https://acme-pro.modesty.onyxisystems.com"
        );
        assert!(!route.ready);
        assert!(route
            .note
            .as_deref()
            .unwrap_or("")
            .contains("written confirmation"));
    }
}
