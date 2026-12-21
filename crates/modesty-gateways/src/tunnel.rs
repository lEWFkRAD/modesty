//! Swappable gateway tunnel boundary for zero-dependency mobile connectivity (MOD-873).
//!
//! `GatewayTunnelProvider` abstracts how the mobile companion connects to this gateway:
//! - `TunnelKind::SelfHostedRelay`: Default zero-dependency E2E tunnel over `modesty-relay`
//!   (`SelfHostedRelayTunnel`).
//! - `TunnelKind::CloudflarePlatform`: Swappable Cloudflare Tunnels for Platforms adapter
//!   (`CloudflarePlatformTunnel`).
//! - `TunnelKind::Direct`: Direct LAN/HTTPS URL configured via `<data_dir>/pairing_url`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use url::{Host, Url};

pub use modesty_core::{TunnelConfig, TunnelKind};

use crate::tunnel_cloudflare::CloudflarePlatformTunnel;
use crate::tunnel_relay::{RelayPairingOffer, SelfHostedRelayTunnel};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const PAIR_V2_DOMAIN: &str = "modesty-pair-v2";

/// Active tunnel endpoint advertised by the gateway for mobile pairing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelEndpoint {
    pub kind: TunnelKind,
    pub public_url: Option<String>,
    pub relay_url: Option<String>,
    pub peer_id: Option<String>,
    pub ik: Option<String>,
    pub ek: Option<String>,
}

/// Runtime health snapshot of the configured gateway tunnel provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelStatus {
    pub kind: TunnelKind,
    pub running: bool,
    pub connected: bool,
    pub offline: bool,
    pub relay_url: Option<String>,
    pub public_url: Option<String>,
    pub peer_id: Option<String>,
    pub last_error: Option<String>,
}

/// Swappable tunnel provider interface for phone-to-gateway connectivity.
pub trait GatewayTunnelProvider: Send + Sync {
    fn kind(&self) -> TunnelKind;

    fn start<'a>(
        &'a self,
        router: axum::Router,
        data_dir: &'a Path,
    ) -> BoxFuture<'a, Result<TunnelEndpoint>>;

    fn stop<'a>(&'a self) -> BoxFuture<'a, Result<()>>;

    fn health<'a>(&'a self) -> BoxFuture<'a, TunnelStatus>;
}

/// Canonical signing payload for `modesty://pair?v=2&mode=relay...` URIs.
pub fn canonical_pair_v2_string(
    peer: &str,
    name: &str,
    relay: &str,
    ik: &str,
    ek: &str,
    inv: &str,
) -> String {
    format!("{PAIR_V2_DOMAIN}\n{peer}\n{name}\n{relay}\n{ik}\n{ek}\n{inv}")
}

/// Returns `true` when `MODESTY_OFFLINE` explicitly disables outbound network connections.
pub fn is_offline_env() -> bool {
    std::env::var("MODESTY_OFFLINE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Validate a tunnel public endpoint URL.
/// Requires `https://` by default; allows `http://` only for loopback addresses when
/// `allow_http_loopback` is true (e.g. local LAN/loopback direct pairing).
pub fn validate_tunnel_endpoint_url(raw: &str, allow_http_loopback: bool) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed =
        Url::parse(trimmed).map_err(|e| anyhow!("invalid tunnel endpoint URL '{trimmed}': {e}"))?;
    let host = parsed
        .host()
        .ok_or_else(|| anyhow!("tunnel endpoint URL '{trimmed}' is missing a host"))?;
    let is_loopback = match host {
        Host::Domain(d) => {
            let lower = d.trim_end_matches('.').to_ascii_lowercase();
            lower == "localhost" || lower.ends_with(".localhost")
        }
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    match parsed.scheme() {
        "https" => Ok(trimmed.to_string()),
        "http" if allow_http_loopback && is_loopback => Ok(trimmed.to_string()),
        "http" => Err(anyhow!(
            "tunnel endpoint URL '{trimmed}' must use https:// (http:// is allowed only for loopback)"
        )),
        other => Err(anyhow!(
            "unsupported tunnel endpoint URL scheme '{other}' in '{trimmed}' (expected https://)"
        )),
    }
}

/// Direct HTTPS/LAN provider (`TunnelKind::Direct`) reading `<data_dir>/pairing_url`.
pub struct DirectTunnelProvider {
    configured_public_url: Option<String>,
    status: RwLock<TunnelStatus>,
}

impl DirectTunnelProvider {
    pub fn new(public_url: Option<String>) -> Self {
        let cleaned = public_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        Self {
            configured_public_url: cleaned.clone(),
            status: RwLock::new(TunnelStatus {
                kind: TunnelKind::Direct,
                public_url: cleaned,
                ..TunnelStatus::default()
            }),
        }
    }
}

impl GatewayTunnelProvider for DirectTunnelProvider {
    fn kind(&self) -> TunnelKind {
        TunnelKind::Direct
    }

    fn start<'a>(
        &'a self,
        _router: axum::Router,
        data_dir: &'a Path,
    ) -> BoxFuture<'a, Result<TunnelEndpoint>> {
        Box::pin(async move {
            let file_url = std::fs::read_to_string(data_dir.join("pairing_url"))
                .ok()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty());
            let raw_public_url = file_url.or_else(|| self.configured_public_url.clone());
            let public_url = match raw_public_url {
                Some(raw) => match validate_tunnel_endpoint_url(&raw, true) {
                    Ok(valid) => Some(valid),
                    Err(e) => {
                        let msg = e.to_string();
                        let mut st = self.status.write().await;
                        st.running = false;
                        st.connected = false;
                        st.offline = is_offline_env();
                        st.public_url = None;
                        st.last_error = Some(msg.clone());
                        return Err(anyhow!("{msg}"));
                    }
                },
                None => None,
            };

            let mut st = self.status.write().await;
            st.running = true;
            st.connected = public_url.is_some();
            st.offline = is_offline_env();
            st.public_url = public_url.clone();
            st.last_error = None;

            Ok(TunnelEndpoint {
                kind: TunnelKind::Direct,
                public_url,
                relay_url: None,
                peer_id: None,
                ik: None,
                ek: None,
            })
        })
    }

    fn stop<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut st = self.status.write().await;
            st.running = false;
            st.connected = false;
            Ok(())
        })
    }

    fn health<'a>(&'a self) -> BoxFuture<'a, TunnelStatus> {
        Box::pin(async move { self.status.read().await.clone() })
    }
}

/// Gateway tunnel lifecycle manager owned by [`crate::AppState`].
pub struct TunnelManager {
    config: TunnelConfig,
    data_dir: PathBuf,
    provider: Arc<dyn GatewayTunnelProvider>,
    relay_tunnel: Option<Arc<SelfHostedRelayTunnel>>,
    endpoint: RwLock<Option<TunnelEndpoint>>,
}

impl TunnelManager {
    pub fn from_config(config: TunnelConfig, data_dir: PathBuf) -> Self {
        let (provider, relay_tunnel): (
            Arc<dyn GatewayTunnelProvider>,
            Option<Arc<SelfHostedRelayTunnel>>,
        ) = match config.provider {
            TunnelKind::SelfHostedRelay => {
                let relay = Arc::new(SelfHostedRelayTunnel::new(
                    config.relay_url.clone(),
                    config.public_url.clone(),
                ));
                (relay.clone(), Some(relay))
            }
            TunnelKind::CloudflarePlatform => (
                Arc::new(CloudflarePlatformTunnel::new(config.public_url.clone())),
                None,
            ),
            TunnelKind::Direct => (
                Arc::new(DirectTunnelProvider::new(config.public_url.clone())),
                None,
            ),
        };
        Self {
            config,
            data_dir,
            provider,
            relay_tunnel,
            endpoint: RwLock::new(None),
        }
    }

    pub fn kind(&self) -> TunnelKind {
        self.config.provider
    }

    pub fn config(&self) -> &TunnelConfig {
        &self.config
    }

    pub fn provider(&self) -> Arc<dyn GatewayTunnelProvider> {
        Arc::clone(&self.provider)
    }

    pub async fn start(&self, router: axum::Router, data_dir: &Path) -> Result<TunnelEndpoint> {
        let ep = self.provider.start(router, data_dir).await?;
        *self.endpoint.write().await = Some(ep.clone());
        Ok(ep)
    }

    pub async fn stop(&self) -> Result<()> {
        self.provider.stop().await
    }

    pub async fn health(&self) -> TunnelStatus {
        self.provider.health().await
    }

    pub async fn endpoint(&self) -> Option<TunnelEndpoint> {
        self.endpoint.read().await.clone()
    }

    /// Mints a signed v2 relay pairing URI when `SelfHostedRelay` is the active provider.
    /// Safe to call synchronously even before `start()` connects to the relay or while offline.
    pub fn mint_relay_pairing_offer(
        &self,
        display_name: &str,
        optional_direct_url: Option<&str>,
        optional_direct_token: Option<&str>,
    ) -> Result<Option<RelayPairingOffer>> {
        let Some(relay) = &self.relay_tunnel else {
            return Ok(None);
        };
        let offer = relay.mint_pairing_uri(
            &self.data_dir,
            display_name,
            optional_direct_url,
            optional_direct_token,
        )?;
        Ok(Some(offer))
    }

    /// Returns the public HTTPS URL if Cloudflare or Direct tunnel is active/configured.
    pub fn public_url_sync(&self) -> Option<String> {
        if let Ok(guard) = self.endpoint.try_read() {
            if let Some(ep) = guard.as_ref() {
                if let Some(u) = ep
                    .public_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(u.trim_end_matches('/').to_string());
                }
            }
        }
        self.config
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_endpoint_url_requires_https_except_loopback() {
        assert_eq!(
            validate_tunnel_endpoint_url("https://gw.example.com/", false).unwrap(),
            "https://gw.example.com"
        );
        assert!(validate_tunnel_endpoint_url("http://gw.example.com", false).is_err());
        assert!(validate_tunnel_endpoint_url("http://gw.example.com", true).is_err());
        assert!(validate_tunnel_endpoint_url("http://127.0.0.1:8790/", false).is_err());
        assert_eq!(
            validate_tunnel_endpoint_url("http://127.0.0.1:8790/", true).unwrap(),
            "http://127.0.0.1:8790"
        );
        assert_eq!(
            validate_tunnel_endpoint_url("http://localhost:8790", true).unwrap(),
            "http://localhost:8790"
        );
        assert!(validate_tunnel_endpoint_url("ws://127.0.0.1:8790", true).is_err());
    }
}
