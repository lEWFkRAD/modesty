//! Modesty Pro hosted connector powering, customer-scoped vault isolation,
//! token refresh recovery, provider-drop reconnection, and health visibility (MOD-1144).
//!
//! Hard invariants:
//! - Customer credentials live ONLY in that customer's encrypted `vault.enc` (`secret://...`
//!   handles in manifests; never plaintext in manifests, chat, logs, or API responses).
//! - Cross-customer credential isolation: a connector running for customer A can NEVER
//!   resolve a handle belonging to customer B (`CustomerVaultGuard` fails closed).
//! - Token expiry recovery: proactive & on-demand OAuth refresh updates `vault.enc`,
//!   syncs `SecretRedactor`, and reconnects the MCP client without customer re-entry.
//! - Provider drop resilience: transient disconnects retry with bounded backoff; revoked
//!   tokens cleanly transition ONLY that connector to `reauth_required` while leaving
//!   the gateway and all other connectors healthy.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use modesty_core::ModestyRuntime;
use modesty_plugins::PluginManifest;
use modesty_secrets::SecretVault;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::RwLock;

use crate::oauth::maybe_refresh_oauth_token;
use crate::pro_hosting::validate_customer_id;

/// Health state of a hosted Pro connector visible to the customer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedConnectorState {
    Healthy,
    Refreshing,
    Degraded,
    Disconnected,
    ReauthRequired,
}

/// Customer-visible health record for one hosted connector (never contains secret values).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostedConnectorHealth {
    pub connector_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    pub customer_id: String,
    pub state: HostedConnectorState,
    pub enabled: bool,
    pub connected: bool,
    pub auth_mode: String,
    pub vault_backed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_expires_at: Option<i64>,
    pub refresh_count: u64,
    pub reconnect_attempts: u32,
    pub consecutive_failures: u32,
    pub provider_dropped: bool,
    pub needs_reauth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_healthy_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<DateTime<Utc>>,
    /// Always scrubbed through `SecretRedactor` before storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Customer-scoped vault access guard enforcing hard cross-customer credential isolation.
///
/// Even if a caller passes a `secret://cust:<other>/...` handle or attempts to open a
/// vault belonging to another customer, resolution fails closed with an explicit error.
#[derive(Debug, Clone)]
pub struct CustomerVaultGuard {
    owner_customer_id: String,
}

impl CustomerVaultGuard {
    pub fn new(customer_id: &str) -> Result<Self> {
        Ok(Self {
            owner_customer_id: validate_customer_id(customer_id)?,
        })
    }

    pub fn owner_customer_id(&self) -> &str {
        &self.owner_customer_id
    }

    /// Format a customer-namespaced vault scope (`cust:<customer_id>:<connector_scope>`).
    pub fn scoped_name(&self, connector_scope: &str) -> String {
        format!("cust:{}:{}", self.owner_customer_id, connector_scope.trim())
    }

    /// Verify that a vault scope or `secret://` handle does not reference a different customer.
    pub fn authorize_scope(&self, scope_or_handle: &str) -> Result<()> {
        let stripped = scope_or_handle
            .trim()
            .strip_prefix("secret://")
            .unwrap_or(scope_or_handle.trim());
        let scope_segment = stripped.split('/').next().unwrap_or("");
        if let Some(rest) = scope_segment.strip_prefix("cust:") {
            let target_customer = rest.split(':').next().unwrap_or("");
            if !target_customer.eq_ignore_ascii_case(&self.owner_customer_id) {
                return Err(anyhow!(
                    "cross-customer credential access denied: gateway '{}' cannot access scope owned by '{}'",
                    self.owner_customer_id,
                    target_customer
                ));
            }
        }
        Ok(())
    }

    /// Verify that the given `SecretVault` belongs to this customer (via its sealed
    /// `pro_identity/customer_id` tag when present) and resolve a secret handle safely.
    pub fn resolve_from_vault(
        &self,
        vault: &SecretVault,
        scope: &str,
        key: &str,
    ) -> Result<Option<String>> {
        self.authorize_scope(scope)?;
        if let Some(sealed_owner) = vault.get_unscoped("pro_identity", "customer_id") {
            if !sealed_owner.eq_ignore_ascii_case(&self.owner_customer_id) {
                return Err(anyhow!(
                    "cross-customer vault isolation violation: vault belongs to '{}', not '{}'",
                    sealed_owner,
                    self.owner_customer_id
                ));
            }
        }
        Ok(vault.get_unscoped(scope, key).map(ToString::to_string))
    }

    /// Seal a connector credential inside this customer's vault under an authorized scope.
    pub fn seal_in_vault(
        &self,
        vault: &mut SecretVault,
        scope: &str,
        key: &str,
        value: &str,
    ) -> Result<String> {
        self.authorize_scope(scope)?;
        if let Some(sealed_owner) = vault.get_unscoped("pro_identity", "customer_id") {
            if !sealed_owner.eq_ignore_ascii_case(&self.owner_customer_id) {
                return Err(anyhow!(
                    "cross-customer vault isolation violation: cannot write to vault owned by '{}'",
                    sealed_owner
                ));
            }
        }
        vault
            .set(scope, key, value)
            .map_err(|e| anyhow!("vault seal failed: {e}"))?;
        Ok(format!("secret://{scope}/{key}"))
    }
}

/// Validates that a plugin manifest contains NO plaintext secret values in `env` or `headers`
/// for sensitive keys — all secrets must be `secret://` vault handles.
pub fn audit_manifest_vault_only(manifest: &PluginManifest) -> Result<()> {
    for (k, v) in &manifest.env {
        let low = k.to_ascii_lowercase();
        let is_secret_key = low.contains("password")
            || low.contains("token")
            || low.contains("secret")
            || low.contains("api_key");
        if is_secret_key && !v.trim().is_empty() && !v.trim().starts_with("secret://") {
            return Err(anyhow!(
                "manifest '{}' stores plaintext credential in env var '{}' (must use secret:// vault handle)",
                manifest.name,
                k
            ));
        }
    }
    for (k, v) in &manifest.headers {
        let low = k.to_ascii_lowercase();
        if (low == "authorization" || low.contains("token") || low.contains("api-key"))
            && !v.contains("secret://")
        {
            return Err(anyhow!(
                "manifest '{}' stores plaintext credential in header '{}' (must use secret:// vault handle)",
                manifest.name,
                k
            ));
        }
    }
    Ok(())
}

/// Classifies whether an OAuth / provider error indicates permanent token revocation
/// (requires customer re-authorization) vs a transient network/provider drop.
pub fn is_permanent_revocation_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("invalid_grant")
        || low.contains("revoked")
        || low.contains("token has been expired or revoked")
        || low.contains("no refresh token saved")
        || low.contains("unauthorized_client")
}

/// Compute bounded exponential reconnect backoff (15s, 30s, 60s, 120s, 300s cap).
pub fn reconnect_backoff_secs(consecutive_failures: u32) -> i64 {
    let exp = consecutive_failures.saturating_sub(1).min(5);
    let secs = 15_i64.saturating_mul(1_i64 << exp);
    secs.min(300)
}

/// Hosted connector power supervisor owned by [`crate::AppState`].
pub struct HostedConnectorSupervisor {
    health: RwLock<BTreeMap<String, HostedConnectorHealth>>,
}

impl HostedConnectorSupervisor {
    pub fn new() -> Self {
        Self {
            health: RwLock::new(BTreeMap::new()),
        }
    }

    pub async fn snapshot(&self, rt: &Arc<ModestyRuntime>) -> Vec<HostedConnectorHealth> {
        let customer_id = rt
            .config
            .hosted
            .customer_id
            .clone()
            .unwrap_or_else(|| "local".to_string());
        let statuses = {
            let reg = rt.plugins.lock().await;
            reg.plugin_statuses()
        };
        let mut map = self.health.write().await;

        for st in statuses {
            let name = st.manifest.name.clone();
            let vault_backed = audit_manifest_vault_only(&st.manifest).is_ok();
            let auth_mode = if st.manifest.oauth.is_some() {
                "oauth".to_string()
            } else {
                "vault_token".to_string()
            };
            let token_expires_at = st.manifest.oauth.as_ref().and_then(|o| o.expires_at);
            let scrubbed_err = st.last_error.as_deref().map(|e| rt.scrub(e));

            let entry = map
                .entry(name.clone())
                .or_insert_with(|| HostedConnectorHealth {
                    connector_name: name.clone(),
                    connector_id: st.manifest.connector_id.clone(),
                    customer_id: customer_id.clone(),
                    state: if st.connected {
                        HostedConnectorState::Healthy
                    } else {
                        HostedConnectorState::Disconnected
                    },
                    enabled: st.manifest.enabled,
                    connected: st.connected,
                    auth_mode: auth_mode.clone(),
                    vault_backed,
                    token_expires_at,
                    refresh_count: 0,
                    reconnect_attempts: 0,
                    consecutive_failures: 0,
                    provider_dropped: false,
                    needs_reauth: false,
                    last_checked_at: Some(Utc::now()),
                    last_healthy_at: st.connected.then(Utc::now),
                    next_retry_at: None,
                    last_error: scrubbed_err.clone(),
                });

            entry.connector_id = st.manifest.connector_id.clone();
            entry.enabled = st.manifest.enabled;
            entry.connected = st.connected;
            entry.auth_mode = auth_mode;
            entry.vault_backed = vault_backed;
            entry.token_expires_at = token_expires_at;
            if st.connected && !entry.needs_reauth {
                entry.state = HostedConnectorState::Healthy;
                entry.provider_dropped = false;
                entry.consecutive_failures = 0;
                entry.next_retry_at = None;
                entry.last_healthy_at = Some(Utc::now());
                entry.last_error = None;
            } else if let Some(err) = scrubbed_err {
                entry.last_error = Some(err);
            }
        }

        map.values().cloned().collect()
    }

    /// Record a simulated or observed provider drop for `connector_name`, computing the
    /// next bounded retry window and keeping other connectors unaffected.
    pub async fn record_provider_drop(
        &self,
        rt: &Arc<ModestyRuntime>,
        connector_name: &str,
        raw_error: &str,
    ) -> HostedConnectorHealth {
        let scrubbed = rt.scrub(raw_error);
        let customer_id = rt
            .config
            .hosted
            .customer_id
            .clone()
            .unwrap_or_else(|| "local".to_string());
        let permanent = is_permanent_revocation_error(&scrubbed);
        let now = Utc::now();

        let mut map = self.health.write().await;
        let entry =
            map.entry(connector_name.to_string())
                .or_insert_with(|| HostedConnectorHealth {
                    connector_name: connector_name.to_string(),
                    connector_id: None,
                    customer_id,
                    state: HostedConnectorState::Degraded,
                    enabled: true,
                    connected: false,
                    auth_mode: "oauth".to_string(),
                    vault_backed: true,
                    token_expires_at: None,
                    refresh_count: 0,
                    reconnect_attempts: 0,
                    consecutive_failures: 0,
                    provider_dropped: true,
                    needs_reauth: false,
                    last_checked_at: Some(now),
                    last_healthy_at: None,
                    next_retry_at: None,
                    last_error: None,
                });

        entry.connected = false;
        entry.provider_dropped = true;
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_checked_at = Some(now);
        entry.last_error = Some(scrubbed);
        if permanent {
            entry.state = HostedConnectorState::ReauthRequired;
            entry.needs_reauth = true;
            entry.next_retry_at = None;
        } else {
            entry.state = HostedConnectorState::Degraded;
            entry.needs_reauth = false;
            let backoff = reconnect_backoff_secs(entry.consecutive_failures);
            entry.next_retry_at = Some(now + chrono::Duration::seconds(backoff));
        }
        entry.clone()
    }

    /// Refresh a connector's OAuth token (forcing refresh when `force == true` or token is
    /// expired/expiring) and reconnect if `reconnect == true`. Updates health state cleanly.
    pub async fn refresh_and_recover(
        &self,
        rt: &Arc<ModestyRuntime>,
        connector_name: &str,
        force: bool,
        reconnect: bool,
    ) -> Result<HostedConnectorHealth> {
        let mut manifest = {
            let reg = rt.plugins.lock().await;
            reg.list_manifests()
                .into_iter()
                .find(|m| m.name.eq_ignore_ascii_case(connector_name))
                .ok_or_else(|| anyhow!("connector '{connector_name}' is not installed"))?
        };

        // Enforce vault-only manifest invariant and customer-scope isolation before touching tokens.
        audit_manifest_vault_only(&manifest)?;
        if let Some(ref cid) = rt.config.hosted.customer_id {
            let guard = CustomerVaultGuard::new(cid)?;
            for scope in &manifest.secret_scopes {
                guard.authorize_scope(scope)?;
            }
        }

        let now = Utc::now();
        {
            let mut map = self.health.write().await;
            if let Some(entry) = map.get_mut(&manifest.name) {
                entry.state = HostedConnectorState::Refreshing;
                entry.last_checked_at = Some(now);
            }
        }

        let refreshed = match maybe_refresh_oauth_token(rt, &mut manifest, force).await {
            Ok(did_refresh) => did_refresh,
            Err(err) => {
                let updated = self.record_provider_drop(rt, &manifest.name, &err).await;
                return Ok(updated);
            }
        };

        if refreshed {
            let mut reg = rt.plugins.lock().await;
            reg.register_manifest(manifest.clone());
        }

        let mut reconnect_err: Option<String> = None;
        if reconnect {
            if let Err(err) = rt.upsert_and_connect_plugin(manifest.clone()).await {
                reconnect_err = Some(rt.scrub(&err));
            }
        }

        let customer_id = rt
            .config
            .hosted
            .customer_id
            .clone()
            .unwrap_or_else(|| "local".to_string());
        let mut map = self.health.write().await;
        let entry = map
            .entry(manifest.name.clone())
            .or_insert_with(|| HostedConnectorHealth {
                connector_name: manifest.name.clone(),
                connector_id: manifest.connector_id.clone(),
                customer_id,
                state: HostedConnectorState::Healthy,
                enabled: manifest.enabled,
                connected: true,
                auth_mode: if manifest.oauth.is_some() {
                    "oauth".to_string()
                } else {
                    "vault_token".to_string()
                },
                vault_backed: true,
                token_expires_at: manifest.oauth.as_ref().and_then(|o| o.expires_at),
                refresh_count: 0,
                reconnect_attempts: 0,
                consecutive_failures: 0,
                provider_dropped: false,
                needs_reauth: false,
                last_checked_at: Some(now),
                last_healthy_at: Some(now),
                next_retry_at: None,
                last_error: None,
            });

        entry.last_checked_at = Some(Utc::now());
        entry.token_expires_at = manifest.oauth.as_ref().and_then(|o| o.expires_at);
        if refreshed {
            entry.refresh_count = entry.refresh_count.saturating_add(1);
        }
        if reconnect {
            entry.reconnect_attempts = entry.reconnect_attempts.saturating_add(1);
        }

        if let Some(err) = reconnect_err {
            let permanent = is_permanent_revocation_error(&err);
            entry.connected = false;
            entry.provider_dropped = true;
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            entry.last_error = Some(err);
            entry.needs_reauth = permanent;
            entry.state = if permanent {
                HostedConnectorState::ReauthRequired
            } else {
                HostedConnectorState::Degraded
            };
            entry.next_retry_at = if permanent {
                None
            } else {
                Some(
                    Utc::now()
                        + chrono::Duration::seconds(reconnect_backoff_secs(
                            entry.consecutive_failures,
                        )),
                )
            };
        } else {
            entry.connected = true;
            entry.provider_dropped = false;
            entry.needs_reauth = false;
            entry.consecutive_failures = 0;
            entry.next_retry_at = None;
            entry.last_error = None;
            entry.last_healthy_at = Some(Utc::now());
            entry.state = HostedConnectorState::Healthy;
        }

        Ok(entry.clone())
    }

    /// Run one background sweep across all enabled hosted OAuth connectors:
    /// refreshes any expiring/expired token and attempts reconnect for degraded connectors
    /// whose retry backoff has elapsed.
    pub async fn power_sweep(&self, rt: &Arc<ModestyRuntime>) -> Vec<HostedConnectorHealth> {
        let manifests: Vec<PluginManifest> = {
            let reg = rt.plugins.lock().await;
            reg.list_manifests()
                .into_iter()
                .filter(|m| m.enabled && m.oauth.is_some())
                .collect()
        };

        let mut results = Vec::with_capacity(manifests.len());
        let now = Utc::now();
        for manifest in manifests {
            let should_retry_drop = {
                let map = self.health.read().await;
                map.get(&manifest.name).is_some_and(|h| {
                    h.provider_dropped
                        && !h.needs_reauth
                        && h.next_retry_at.is_none_or(|t| t <= now)
                })
            };
            let expiring = manifest
                .oauth
                .as_ref()
                .and_then(|o| o.expires_at)
                .is_some_and(|exp| exp <= now.timestamp() + 120);

            if expiring || should_retry_drop {
                if let Ok(updated) = self
                    .refresh_and_recover(rt, &manifest.name, should_retry_drop, true)
                    .await
                {
                    results.push(updated);
                }
            }
        }
        results
    }

    /// Spawn the background connector-powering loop for hosted gateways.
    pub fn spawn_background_loop(self: Arc<Self>, rt: Arc<ModestyRuntime>) {
        if !rt.config.hosted.enabled {
            return;
        }
        let interval_secs = rt.config.hosted.connector_refresh_secs.max(15);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(interval_secs));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let _ = self.power_sweep(&rt).await;
            }
        });
    }
}

impl Default for HostedConnectorSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Customer-visible HTTP routes
// ---------------------------------------------------------------------------

pub(crate) async fn api_pro_connectors_health(State(state): State<crate::AppState>) -> Json<Value> {
    let items = state.hosted_connectors.snapshot(&state.runtime).await;
    let healthy_count = items
        .iter()
        .filter(|i| i.state == HostedConnectorState::Healthy)
        .count();
    let needs_reauth_count = items.iter().filter(|i| i.needs_reauth).count();
    Json(json!({
        "ok": true,
        "hosted": state.runtime.config.hosted.enabled,
        "customer_id": state.runtime.config.hosted.customer_id,
        "total": items.len(),
        "healthy": healthy_count,
        "needs_reauth": needs_reauth_count,
        "connectors": items,
    }))
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct RefreshConnectorReq {
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub reconnect: bool,
}

pub(crate) async fn api_pro_connector_refresh(
    State(state): State<crate::AppState>,
    Path(name): Path<String>,
    body: Option<Json<RefreshConnectorReq>>,
) -> (StatusCode, Json<Value>) {
    let req = body.map(|b| b.0).unwrap_or_default();
    match state
        .hosted_connectors
        .refresh_and_recover(&state.runtime, &name, req.force, req.reconnect)
        .await
    {
        Ok(health) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "connector": health })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": state.runtime.scrub(&err.to_string()) })),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use modesty_core::{HostedConfig, ModestyConfig};
    use modesty_plugins::{PluginOAuthConfig, PluginTransport};
    use tokio::net::TcpListener;

    #[test]
    fn cross_customer_vault_isolation_fails_closed() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();

        let mut vault_a = SecretVault::open_or_create_auto(dir_a.path(), None).unwrap();
        vault_a
            .set("pro_identity", "customer_id", "alice-co")
            .unwrap();
        let guard_a = CustomerVaultGuard::new("alice-co").unwrap();
        let handle = guard_a
            .seal_in_vault(
                &mut vault_a,
                "cust:alice-co:mail",
                "password",
                "alice-pw-999",
            )
            .unwrap();
        assert_eq!(handle, "secret://cust:alice-co:mail/password");

        // Customer B's guard rejects accessing Customer A's scope handle AND rejects opening A's vault.
        let guard_b = CustomerVaultGuard::new("bob-co").unwrap();
        assert!(guard_b
            .authorize_scope("secret://cust:alice-co:mail/password")
            .is_err());
        assert!(guard_b
            .resolve_from_vault(&vault_a, "mail", "password")
            .is_err());

        // Customer B's own vault does not contain Customer A's credential.
        let mut vault_b = SecretVault::open_or_create_auto(dir_b.path(), None).unwrap();
        vault_b
            .set("pro_identity", "customer_id", "bob-co")
            .unwrap();
        assert_eq!(
            guard_b
                .resolve_from_vault(&vault_b, "cust:bob-co:mail", "password")
                .unwrap(),
            None
        );
    }

    #[test]
    fn manifest_audit_rejects_plaintext_credentials() {
        let mut bad = PluginManifest {
            name: "mail".to_string(),
            transport: PluginTransport::Stdio,
            command: "python3".to_string(),
            args: vec![],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::from([(
                "MAIL_PASSWORD".to_string(),
                "raw-plaintext-secret".to_string(),
            )]),
            secret_scopes: vec!["mail".to_string()],
            description: "Mail".to_string(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec![],
            connector_id: Some("mail".to_string()),
            oauth: None,
            allow_ssh_agent: false,
        };
        assert!(audit_manifest_vault_only(&bad).is_err());

        bad.env.insert(
            "MAIL_PASSWORD".to_string(),
            "secret://mail/password".to_string(),
        );
        assert!(audit_manifest_vault_only(&bad).is_ok());
    }

    #[tokio::test]
    async fn forced_token_expiry_recovers_via_vault_refresh_and_passes_log_audit() {
        let tmp = tempfile::tempdir().unwrap();
        let old_access = "modesty-test-old-access-SECRET-11111";
        let refresh_tok = "modesty-test-refresh-SECRET-22222";
        let client_sec = "modesty-test-client-SECRET-33333";
        let new_access = "modesty-test-new-access-SECRET-44444";

        // Start a local mock OAuth token server on loopback.
        let new_access_owned = new_access.to_string();
        let app = Router::new().route(
            "/oauth/token",
            post(move || {
                let tok = new_access_owned.clone();
                async move {
                    Json(json!({
                        "access_token": tok,
                        "refresh_token": "modesty-test-rotated-refresh-SECRET-55555",
                        "expires_in": 3600,
                        "token_type": "Bearer"
                    }))
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = ModestyConfig {
            data_dir: tmp.path().to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            hindsight_url: String::new(),
            hosted: HostedConfig {
                enabled: true,
                customer_id: Some("acme-pro".to_string()),
                tier: "pro".to_string(),
                public_url: Some("https://acme-pro.modesty.onyxisystems.com".to_string()),
                connector_refresh_secs: 60,
            },
            ..ModestyConfig::default()
        };
        let vault = SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Seal initial OAuth credentials in the customer's vault (never plaintext in manifest).
        {
            let mut vault = rt.vault.write().await;
            vault
                .set("pro_identity", "customer_id", "acme-pro")
                .unwrap();
            vault
                .set("calendar", "oauth_access_token", old_access)
                .unwrap();
            vault
                .set("calendar", "oauth_refresh_token", refresh_tok)
                .unwrap();
            vault
                .set("calendar", "oauth_client_secret", client_sec)
                .unwrap();
        }
        rt.sync_redactor().await;

        // Register a calendar connector with an EXPIRED token (expires_at in the past).
        let manifest = PluginManifest {
            name: "calendar".to_string(),
            transport: PluginTransport::Http,
            command: String::new(),
            args: vec![],
            url: Some("https://calendar.example.test/mcp".to_string()),
            headers: BTreeMap::from([(
                "Authorization".to_string(),
                "Bearer secret://calendar/oauth_access_token".to_string(),
            )]),
            env: BTreeMap::new(),
            secret_scopes: vec!["calendar".to_string()],
            description: "Hosted Calendar".to_string(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec![],
            connector_id: Some("calendar".to_string()),
            oauth: Some(PluginOAuthConfig {
                token_endpoint: format!("http://{addr}/oauth/token"),
                client_id: "modesty-pro-calendar".to_string(),
                token_endpoint_auth_method: "client_secret_post".to_string(),
                resource: None,
                scope: Some("calendar.events".to_string()),
                expires_at: Some(Utc::now().timestamp() - 600), // forced expiry!
            }),
            allow_ssh_agent: false,
        };
        assert!(audit_manifest_vault_only(&manifest).is_ok());
        {
            let mut reg = rt.plugins.lock().await;
            reg.register_manifest(manifest);
        }

        // Trigger hosted connector recovery (reconnect=false because MCP endpoint is synthetic).
        let sup = HostedConnectorSupervisor::new();
        let health = sup
            .refresh_and_recover(&rt, "calendar", false, false)
            .await
            .expect("forced expiry recovers without re-entry");
        assert_eq!(health.state, HostedConnectorState::Healthy);
        assert_eq!(health.refresh_count, 1);
        assert!(health.token_expires_at.unwrap() > Utc::now().timestamp() + 3000);
        assert!(!health.needs_reauth);

        // Verify vault now holds the refreshed token.
        {
            let vault = rt.vault.read().await;
            assert_eq!(
                vault.get_unscoped("calendar", "oauth_access_token"),
                Some(new_access)
            );
        }

        // Simulate a provider drop containing raw credentials in the error message and verify
        // both state transition and log/response scrubbing.
        let dropped = sup
            .record_provider_drop(
                &rt,
                "calendar",
                &format!("upstream 503 for token {new_access} / refresh {refresh_tok}"),
            )
            .await;
        assert_eq!(dropped.state, HostedConnectorState::Degraded);
        assert!(dropped.provider_dropped);
        assert!(dropped.next_retry_at.is_some());

        // Simulate permanent revocation -> transitions cleanly to ReauthRequired.
        let revoked = sup
            .record_provider_drop(
                &rt,
                "calendar",
                &format!("OAuth refresh rejected (HTTP 400): invalid_grant for {refresh_tok}"),
            )
            .await;
        assert_eq!(revoked.state, HostedConnectorState::ReauthRequired);
        assert!(revoked.needs_reauth);
        assert!(revoked.next_retry_at.is_none());

        // LOG AUDIT: verify ZERO raw secret material exists in manifest files OR health payloads.
        let audit_blob = format!(
            "{}\n{}\n{}",
            serde_json::to_string(&health).unwrap(),
            serde_json::to_string(&dropped).unwrap(),
            serde_json::to_string(&revoked).unwrap(),
        );
        let manifest_disk =
            std::fs::read_to_string(rt.plugins_dir().join("calendar.toml")).unwrap_or_default();
        for forbidden in [old_access, refresh_tok, client_sec, new_access] {
            assert!(
                !audit_blob.contains(forbidden),
                "secret leaked into health/log output!"
            );
            assert!(
                !manifest_disk.contains(forbidden),
                "secret leaked into connector manifest on disk!"
            );
        }

        srv.abort();
    }
}
