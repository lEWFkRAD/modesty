//! Cloudflare Tunnels for Platforms swappable adapter (MOD-873).
//!
//! Once Cloudflare Tunnels for Platforms is provisioned under Onyx's account,
//! each customer gateway receives a dedicated tunnel token and HTTPS hostname
//! (`https://<customer-id>.modesty.onyxisystems.com`) implementing the same
//! `GatewayTunnelProvider` boundary without changing mobile pairing or RPC flows.

use std::path::Path;

use anyhow::{anyhow, Result};
use tokio::sync::RwLock;

use crate::tunnel::{
    is_offline_env, validate_tunnel_endpoint_url, BoxFuture, GatewayTunnelProvider, TunnelEndpoint,
    TunnelKind, TunnelStatus,
};

pub const ENV_CLOUDFLARE_TUNNEL_URL: &str = "MODESTY_CLOUDFLARE_TUNNEL_URL";
pub const ENV_CLOUDFLARE_TUNNEL_TOKEN: &str = "MODESTY_CLOUDFLARE_TUNNEL_TOKEN";

/// Swappable adapter for Cloudflare Tunnels for Platforms.
pub struct CloudflarePlatformTunnel {
    configured_public_url: Option<String>,
    status: RwLock<TunnelStatus>,
}

impl CloudflarePlatformTunnel {
    pub fn new(public_url: Option<String>) -> Self {
        let cleaned = public_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        Self {
            configured_public_url: cleaned.clone(),
            status: RwLock::new(TunnelStatus {
                kind: TunnelKind::CloudflarePlatform,
                public_url: cleaned,
                ..TunnelStatus::default()
            }),
        }
    }

    fn resolve_public_url(&self, data_dir: &Path) -> Option<String> {
        if let Ok(env_url) = std::env::var(ENV_CLOUDFLARE_TUNNEL_URL) {
            let trimmed = env_url.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        if let Some(url) = &self.configured_public_url {
            return Some(url.clone());
        }
        std::fs::read_to_string(data_dir.join("pairing_url"))
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
    }
}

impl GatewayTunnelProvider for CloudflarePlatformTunnel {
    fn kind(&self) -> TunnelKind {
        TunnelKind::CloudflarePlatform
    }

    fn start<'a>(
        &'a self,
        _router: axum::Router,
        data_dir: &'a Path,
    ) -> BoxFuture<'a, Result<TunnelEndpoint>> {
        Box::pin(async move {
            let offline = is_offline_env();
            let public_url = self.resolve_public_url(data_dir);
            let has_token = std::env::var(ENV_CLOUDFLARE_TUNNEL_TOKEN)
                .ok()
                .is_some_and(|v| !v.trim().is_empty());

            let Some(url) = public_url else {
                let msg = if has_token {
                    "Cloudflare Platform tunnel token present but tunnel public_url is not set"
                } else {
                    "Cloudflare Tunnels for Platforms adapter is awaiting provisioned tunnel credentials"
                };
                let mut st = self.status.write().await;
                st.running = false;
                st.connected = false;
                st.offline = offline;
                st.last_error = Some(msg.to_string());
                return Err(anyhow!("{msg}"));
            };

            let validated_url = match validate_tunnel_endpoint_url(&url, false) {
                Ok(u) => u,
                Err(e) => {
                    let msg = format!("Cloudflare Platform tunnel public_url invalid: {e}");
                    let mut st = self.status.write().await;
                    st.running = false;
                    st.connected = false;
                    st.offline = offline;
                    st.last_error = Some(msg.clone());
                    return Err(anyhow!("{msg}"));
                }
            };

            let mut st = self.status.write().await;
            st.running = true;
            st.connected = !offline;
            st.offline = offline;
            st.public_url = Some(validated_url.clone());
            st.last_error = None;

            Ok(TunnelEndpoint {
                kind: TunnelKind::CloudflarePlatform,
                public_url: Some(validated_url),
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use std::sync::Arc;

    #[tokio::test]
    async fn cloudflare_adapter_implements_swappable_provider_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let adapter: Arc<dyn GatewayTunnelProvider> = Arc::new(CloudflarePlatformTunnel::new(
            Some("https://cust-123.modesty.onyxisystems.com/".to_string()),
        ));

        assert_eq!(adapter.kind(), TunnelKind::CloudflarePlatform);
        let ep = adapter
            .start(Router::new(), tmp.path())
            .await
            .expect("configured https url starts cleanly");
        assert_eq!(ep.kind, TunnelKind::CloudflarePlatform);
        assert_eq!(
            ep.public_url.as_deref(),
            Some("https://cust-123.modesty.onyxisystems.com")
        );

        let st = adapter.health().await;
        assert!(st.running);
        adapter.stop().await.unwrap();
        assert!(!adapter.health().await.running);
    }

    #[tokio::test]
    async fn cloudflare_adapter_without_credentials_fails_gracefully_with_clear_status() {
        let tmp = tempfile::tempdir().unwrap();
        let adapter = CloudflarePlatformTunnel::new(None);
        let err = adapter
            .start(Router::new(), tmp.path())
            .await
            .expect_err("unprovisioned adapter returns error without panicking");
        assert!(err.to_string().contains("awaiting provisioned"));
        let st = adapter.health().await;
        assert!(!st.running);
        assert!(st.last_error.is_some());
    }
}
