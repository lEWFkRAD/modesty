//! SSRF public URL guard, DNS resolver, redirect policy, and shared hardened HTTP clients.

use anyhow::{anyhow, Context, Result};
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub(crate) const WEB_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";
pub(crate) const MAX_FETCH_REDIRECTS: usize = 5;

// ---------------------------------------------------------------------------
// Module 1: SSRF Public URL Guard
// ---------------------------------------------------------------------------

/// Returns `true` if `ip` belongs to any non-public / restricted network range
/// (loopback, RFC1918 private, CGNAT, link-local / cloud metadata, ULA, multicast,
/// unspecified, reserved, or IPv4-mapped IPv6 of any blocked IPv4 range).
pub use modesty_peer::is_blocked_ip;

pub(crate) fn is_blocked_hostname(host_lower: &str) -> bool {
    host_lower.is_empty()
        || host_lower == "localhost"
        || host_lower == "ip6-localhost"
        || host_lower == "ip6-loopback"
        || host_lower == "host.docker.internal"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
        || host_lower.ends_with(".cluster.local")
        || host_lower == "metadata.google.internal"
        || host_lower.ends_with(".metadata.google.internal")
        || host_lower == "metadata"
}

pub(crate) fn validate_public_url_precheck(parsed: &reqwest::Url) -> Result<String> {
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(anyhow!(
                "SSRF guard blocked unsupported URL scheme '{}://' (only http/https allowed). Use read_file for local files.",
                other
            ));
        }
    }
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("SSRF guard rejected URL without host: {}", parsed))?;
    let host_clean = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if is_blocked_hostname(&host_clean) {
        return Err(anyhow!(
            "SSRF guard blocked restricted hostname '{}'. web_fetch only allows public http/https URLs; use terminal or browser_open(allow_localhost=true) for local services.",
            host_clean
        ));
    }
    if let Ok(ip) = host_clean.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(anyhow!(
                "SSRF guard blocked non-public IP '{}'. web_fetch only allows public http/https URLs; use terminal or browser_open(allow_localhost=true) for local services.",
                ip
            ));
        }
    }
    Ok(host_clean)
}

/// Strictly validates that `raw` is an `http://` or `https://` URL targeting a
/// public host (blocking restricted schemes, hostnames, literal IPs, AND any DNS
/// A/AAAA resolution pointing to a blocked IP).
pub async fn validate_public_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let parsed =
        reqwest::Url::parse(trimmed).with_context(|| format!("invalid URL: {}", trimmed))?;
    let host_clean = validate_public_url_precheck(&parsed)?;
    if host_clean.parse::<IpAddr>().is_ok() {
        return Ok(parsed.to_string());
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host_clean.as_str(), port))
        .await
        .with_context(|| format!("SSRF guard DNS lookup failed for '{}'", host_clean))?
        .collect();
    if addrs.is_empty() {
        return Err(anyhow!(
            "SSRF guard: DNS resolution returned no addresses for '{}'",
            host_clean
        ));
    }
    for addr in addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(anyhow!(
                "SSRF guard: host '{}' resolved to blocked IP '{}'. web_fetch only allows public http/https URLs; use terminal or browser_open(allow_localhost=true) for local services.",
                host_clean,
                addr.ip()
            ));
        }
    }
    Ok(parsed.to_string())
}

#[derive(Debug, Default)]
struct SsrfDnsResolver;

impl reqwest::dns::Resolve for SsrfDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().trim_end_matches('.').to_ascii_lowercase();
        Box::pin(async move {
            if is_blocked_hostname(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("SSRF DNS resolver blocked restricted hostname '{}'", host),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    format!("SSRF DNS resolver got no addresses for '{}'", host),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                if is_blocked_ip(addr.ip()) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "SSRF DNS resolver blocked non-public IP '{}' for host '{}'",
                            addr.ip(),
                            host
                        ),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

fn ssrf_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_FETCH_REDIRECTS {
            return attempt.error(anyhow!(
                "exceeded maximum redirects ({})",
                MAX_FETCH_REDIRECTS
            ));
        }
        if let Err(err) = validate_public_url_precheck(attempt.url()) {
            return attempt.error(err);
        }
        attempt.follow()
    })
}

fn build_hardened_client(
    connect_timeout: Duration,
    ssrf_dns: bool,
    redirect: reqwest::redirect::Policy,
) -> std::result::Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent(WEB_UA)
        .no_proxy()
        .connect_timeout(connect_timeout)
        .redirect(redirect);
    if ssrf_dns {
        builder = builder.dns_resolver(Arc::new(SsrfDnsResolver));
    }
    builder.build().map_err(|e| e.to_string())
}

pub(crate) fn shared_ssrf_client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            build_hardened_client(Duration::from_secs(10), true, ssrf_redirect_policy())
        })
        .as_ref()
        .map_err(|e| anyhow!("build SSRF-guarded web client: {}", e))
}

pub(crate) fn shared_ssrf_client_no_redirect() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            build_hardened_client(
                Duration::from_secs(10),
                true,
                reqwest::redirect::Policy::none(),
            )
        })
        .as_ref()
        .map_err(|e| anyhow!("build SSRF-guarded no-redirect web client: {}", e))
}

pub(crate) fn shared_local_searxng_client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            build_hardened_client(
                Duration::from_secs(2),
                false,
                reqwest::redirect::Policy::none(),
            )
        })
        .as_ref()
        .map_err(|e| anyhow!("build SearXNG client: {}", e))
}
