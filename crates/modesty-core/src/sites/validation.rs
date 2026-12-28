use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use modesty_effects::{EffectDecision, EffectPolicy, EffectRequest};
use serde_json::Value;
use url::Url;

use super::types::{LiveServeRoute, SiteExposure, SiteRecord, TailscaleHostStatus};
use super::{
    DEFAULT_SITE_PORT_END, DEFAULT_SITE_PORT_START, DENIED_PROXY_UPSTREAM_PORTS, MAX_SITE_FILES,
    MAX_SITE_FILE_BYTES, RESERVED_SLUGS,
};

pub fn validate_slug(raw: &str) -> Result<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > 48 {
        bail!("site slug must be 1..=48 characters (lowercase letters, digits, hyphens)");
    }
    if RESERVED_SLUGS.contains(&s.as_str()) {
        bail!("site slug '{s}' is reserved");
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        bail!("site slug '{s}' must start and end with a letter or digit");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        bail!("site slug '{s}' may only contain lowercase letters, digits, and hyphens");
    }
    if s.contains("--") {
        bail!("site slug '{s}' cannot contain consecutive hyphens");
    }
    Ok(s)
}

pub fn validate_mount_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok("/".to_string());
    }
    if !trimmed.starts_with('/') {
        bail!("mount_path must start with '/' (got '{trimmed}')");
    }
    if trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("mount_path contains forbidden characters: '{trimmed}'");
    }
    let normalized = trimmed.trim_end_matches('/');
    if normalized.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(normalized.to_string())
    }
}

pub fn validate_loopback_upstream(raw: &str) -> Result<(String, u16)> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("upstream_url cannot be empty");
    }
    let candidate = if trimmed.chars().all(|c| c.is_ascii_digit()) {
        let port: u16 = trimmed
            .parse()
            .map_err(|_| anyhow!("invalid local port '{trimmed}'"))?;
        if port == 0 {
            bail!("local port must be >= 1");
        }
        format!("http://127.0.0.1:{port}")
    } else if !trimmed.contains("://") {
        format!("http://{trimmed}")
    } else {
        trimmed.to_string()
    };

    let parsed = Url::parse(&candidate).with_context(|| format!("invalid upstream_url '{raw}'"))?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https" | "https+insecure") {
        bail!("upstream_url scheme must be http, https, or https+insecure (got '{scheme}')");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("upstream_url must not contain embedded credentials");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("upstream_url missing host"))?;
    if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        bail!(
            "proxy upstream_url must target loopback (127.0.0.1, localhost, or ::1); got '{host}'"
        );
    }
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow!("upstream_url missing port"))?;
    if port == 0 {
        bail!("upstream_url port must be >= 1");
    }
    if DENIED_PROXY_UPSTREAM_PORTS.contains(&port) {
        bail!(
            "proxy upstream port {port} belongs to one of Modesty's own host services and cannot be proxied"
        );
    }
    Ok((candidate, port))
}

pub fn validate_external_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("external_url cannot be empty");
    }
    let parsed = Url::parse(trimmed).with_context(|| format!("invalid external_url '{raw}'"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("external_url must not contain embedded credentials");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("external_url missing host"))?
        .to_ascii_lowercase();
    let is_tailnet_host = host.ends_with(".ts.net") || is_tailscale_cgnat_ip(&host);
    match parsed.scheme() {
        "https" => {}
        "http" if is_tailnet_host => {}
        other => {
            bail!(
                "external_url must use https:// (or http:// for *.ts.net / 100.64.0.0/10 tailnet hosts); got '{other}://'"
            );
        }
    }
    Ok(trimmed.to_string())
}

fn is_tailscale_cgnat_ip(host: &str) -> bool {
    let Ok(ip) = host.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    let oct = ip.octets();
    oct[0] == 100 && (64..=127).contains(&oct[1])
}

pub fn is_sensitive_static_dir(
    path: &Path,
    data_dir: &Path,
    allowed_site_dir: Option<&Path>,
) -> bool {
    let normalized = modesty_effects::normalize_lexical(path);
    let data_norm = modesty_effects::normalize_lexical(data_dir);
    let sites_root = data_norm.join("sites");

    // Inside data_dir: ONLY allow <data_dir>/sites/<slug> (never vault.enc / master.key / sessions.db)
    if normalized == data_norm || normalized.starts_with(&data_norm) {
        if let Some(allowed) = allowed_site_dir {
            let allowed_norm = modesty_effects::normalize_lexical(allowed);
            if normalized == allowed_norm || normalized.starts_with(&allowed_norm) {
                return false;
            }
        }
        // Allow subdirectories under <data_dir>/sites/<something> (not sites root itself)
        if normalized.starts_with(&sites_root) && normalized != sites_root {
            return false;
        }
        return true;
    }

    // Reject root / system dirs
    if normalized.parent().is_none() {
        return true;
    }
    let lower = normalized
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    for forbidden_prefix in ["/etc", "/proc", "/sys", "/dev", "/root/.ssh", "c:/windows"] {
        if lower == forbidden_prefix || lower.starts_with(&format!("{forbidden_prefix}/")) {
            return true;
        }
    }
    for comp in normalized.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_string_lossy().to_ascii_lowercase();
            if matches!(
                s.as_str(),
                ".ssh" | ".gnupg" | ".kube" | ".aws" | ".secrets" | ".modesty"
            ) {
                return true;
            }
        }
    }
    false
}

pub fn validate_static_dir(
    raw: &str,
    data_dir: &Path,
    allowed_site_dir: Option<&Path>,
) -> Result<PathBuf> {
    let expanded = crate::config::ModestyConfig::expand_path(raw.trim());
    if expanded.as_os_str().is_empty() {
        bail!("source_dir cannot be empty");
    }
    let candidate = if expanded.exists() {
        std::fs::canonicalize(&expanded)
            .with_context(|| format!("failed to canonicalize '{}'", expanded.display()))?
    } else {
        modesty_effects::normalize_lexical(&expanded)
    };
    if is_sensitive_static_dir(&candidate, data_dir, allowed_site_dir) {
        bail!(
            "refusing to serve sensitive directory '{}'",
            candidate.display()
        );
    }
    if candidate.exists() && !candidate.is_dir() {
        bail!("source_dir '{}' is not a directory", candidate.display());
    }
    Ok(candidate)
}

pub fn sanitize_rel_site_file(rel: &str) -> Result<PathBuf> {
    let trimmed = rel.trim().trim_start_matches("./");
    if trimmed.is_empty() || trimmed.len() > 240 {
        bail!("invalid site file path '{rel}'");
    }
    if trimmed.contains('\\') || trimmed.contains('\0') {
        bail!("site file path '{rel}' contains invalid characters");
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        bail!("site file path '{rel}' must be relative");
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => bail!("site file path '{rel}' cannot contain traversal segments"),
        }
    }
    if clean.as_os_str().is_empty() {
        bail!("invalid empty site file path '{rel}'");
    }
    Ok(clean)
}

pub fn check_command_allowed(policy: &EffectPolicy, command: &str) -> Result<()> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let req = EffectRequest::ExecCommand {
        command: trimmed.to_string(),
        cwd: None,
        timeout_secs: None,
    };
    if matches!(policy.evaluate(&req), EffectDecision::Deny) {
        bail!("site command rejected by Modesty hard-deny safety policy");
    }
    // A site restarts its command by itself, with nobody there to approve it.
    if let Some(rule) = policy.ask_first_command(trimmed, None) {
        bail!(
            "site command rejected: `{}` always asks the owner first",
            rule.pattern
        );
    }
    Ok(())
}

pub fn format_tailscale_url(dns_name: &str, https_port: u16, mount_path: &str) -> String {
    let host = dns_name.trim().trim_end_matches('.');
    let path = if mount_path.is_empty() || mount_path == "/" {
        ""
    } else {
        mount_path
    };
    if https_port == 443 {
        format!("https://{host}{path}")
    } else {
        format!("https://{host}:{https_port}{path}")
    }
}

pub fn parse_tailscale_status_json(raw: &str) -> Result<TailscaleHostStatus> {
    let v: Value =
        serde_json::from_str(raw).context("failed to parse `tailscale status --json`")?;
    let backend_state = v
        .get("BackendState")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let self_obj = v.get("Self");
    let dns_name = self_obj
        .and_then(|s| s.get("DNSName"))
        .and_then(|x| x.as_str())
        .map(|s| s.trim().trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());
    let hostname = self_obj
        .and_then(|s| s.get("HostName"))
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let online = self_obj
        .and_then(|s| s.get("Online"))
        .and_then(|x| x.as_bool())
        .unwrap_or(backend_state.eq_ignore_ascii_case("Running"));
    let ips = self_obj
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let tailnet_name = v
        .get("CurrentTailnet")
        .and_then(|t| t.get("Name").or_else(|| t.get("MagicDNSSuffix")))
        .and_then(|x| x.as_str())
        .or_else(|| v.get("MagicDNSSuffix").and_then(|x| x.as_str()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let funnel_capable = self_obj
        .and_then(|s| s.get("CapMap"))
        .and_then(|m| m.as_object())
        .map(|obj| {
            obj.keys()
                .any(|k| k == "funnel" || k.contains("/cap/funnel-ports"))
        })
        .unwrap_or(false);

    Ok(TailscaleHostStatus {
        available: true,
        online: online && backend_state.eq_ignore_ascii_case("Running"),
        backend_state,
        dns_name,
        hostname,
        tailnet_name,
        ips,
        funnel_capable,
        error: None,
    })
}

pub fn parse_serve_status_json(raw: &str) -> Result<Vec<LiveServeRoute>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" || trimmed == "null" {
        return Ok(Vec::new());
    }
    let v: Value =
        serde_json::from_str(trimmed).context("failed to parse `tailscale serve status --json`")?;
    let allow_funnel: HashSet<String> = v
        .get("AllowFunnel")
        .and_then(|x| x.as_object())
        .map(|obj| {
            obj.iter()
                .filter(|(_, val)| val.as_bool() == Some(true))
                .map(|(k, _)| k.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    let mut routes = Vec::new();
    let Some(web) = v.get("Web").and_then(|x| x.as_object()) else {
        return Ok(routes);
    };

    for (host_port, spec) in web {
        let (host, port) = split_host_port(host_port);
        let exposure = if allow_funnel.contains(&host_port.to_ascii_lowercase()) {
            SiteExposure::Funnel
        } else {
            SiteExposure::Tailnet
        };
        let Some(handlers) = spec.get("Handlers").and_then(|x| x.as_object()) else {
            continue;
        };
        for (mount_path, handler) in handlers {
            let norm_mount = validate_mount_path(mount_path).unwrap_or_else(|_| "/".to_string());
            let (target_kind, target) =
                if let Some(p) = handler.get("Proxy").and_then(|x| x.as_str()) {
                    ("proxy".to_string(), p.to_string())
                } else if let Some(p) = handler.get("Path").and_then(|x| x.as_str()) {
                    ("static".to_string(), p.to_string())
                } else if let Some(t) = handler.get("Text").and_then(|x| x.as_str()) {
                    ("text".to_string(), t.to_string())
                } else {
                    ("unknown".to_string(), String::new())
                };
            let url = format_tailscale_url(&host, port, &norm_mount);
            routes.push(LiveServeRoute {
                host: host.clone(),
                https_port: port,
                mount_path: norm_mount,
                target_kind,
                target,
                exposure,
                url,
            });
        }
    }
    routes.sort_by(|a, b| {
        a.https_port
            .cmp(&b.https_port)
            .then_with(|| a.mount_path.cmp(&b.mount_path))
    });
    Ok(routes)
}

pub(super) fn split_host_port(raw: &str) -> (String, u16) {
    if let Some((h, p)) = raw.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return (h.trim_end_matches('.').to_string(), port);
        }
    }
    (raw.trim_end_matches('.').to_string(), 443)
}

pub(super) fn route_matches_record(rec: &SiteRecord, route: &LiveServeRoute) -> bool {
    let rec_port = rec.https_port.unwrap_or(443);
    let rec_mount = if rec.mount_path.is_empty() {
        "/"
    } else {
        rec.mount_path.as_str()
    };
    route.https_port == rec_port && route.mount_path == rec_mount
}

pub(super) fn slug_from_discovered(route: &LiveServeRoute) -> String {
    let base = if route.mount_path != "/" {
        let seg = route
            .mount_path
            .trim_start_matches('/')
            .replace('/', "-")
            .to_ascii_lowercase();
        format!("ts-{}-{seg}", route.https_port)
    } else {
        format!("ts-{}", route.https_port)
    };
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    clean.trim_matches('-').to_string()
}

pub(super) fn friendly_name_from_discovered(route: &LiveServeRoute) -> String {
    if route.mount_path != "/" {
        let seg = route.mount_path.trim_start_matches('/');
        if route.https_port == 443 {
            format!("/{seg}")
        } else {
            format!(":{}/{seg}", route.https_port)
        }
    } else if route.target_kind == "static" {
        Path::new(&route.target)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| format!("{s} (:{})", route.https_port))
            .unwrap_or_else(|| format!("Port {}", route.https_port))
    } else if route.https_port == 443 {
        "Tailnet Root (:443)".to_string()
    } else {
        format!("Port {}", route.https_port)
    }
}

pub(super) fn allocate_next_port(records: &[SiteRecord], live: &[LiveServeRoute]) -> u16 {
    let mut used: HashSet<u16> = HashSet::new();
    for r in records {
        if let Some(p) = r.https_port {
            used.insert(p);
        }
    }
    for l in live {
        used.insert(l.https_port);
    }
    for p in DEFAULT_SITE_PORT_START..=DEFAULT_SITE_PORT_END {
        if !used.contains(&p) {
            return p;
        }
    }
    // Fallback outside default band
    for p in 8600..=8999 {
        if !used.contains(&p) && p != 8790 && p != 8765 {
            return p;
        }
    }
    DEFAULT_SITE_PORT_START
}

pub(super) fn upsert_record(list: &mut Vec<SiteRecord>, rec: SiteRecord) {
    if let Some(existing) = list.iter_mut().find(|s| s.id == rec.id) {
        *existing = rec;
    } else {
        list.push(rec);
    }
}

pub(super) fn write_site_files(
    dir: &Path,
    html: Option<&str>,
    files: Option<&BTreeMap<String, String>>,
) -> Result<()> {
    // Canonical containment root: every bundle destination is resolved against
    // this directory and must stay inside it (see write_site_file_contained).
    // Callers create `dir` before deploying into it.
    let root = std::fs::canonicalize(dir)
        .with_context(|| format!("failed to resolve site directory '{}'", dir.display()))?;
    let mut total_files = 0usize;
    if let Some(content) = html {
        if content.len() > MAX_SITE_FILE_BYTES {
            bail!("html exceeds maximum file size ({MAX_SITE_FILE_BYTES} bytes)");
        }
        write_site_file_contained(&root, Path::new("index.html"), content)?;
        total_files += 1;
    }
    if let Some(map) = files {
        if total_files + map.len() > MAX_SITE_FILES {
            bail!("site cannot exceed {MAX_SITE_FILES} files per deploy");
        }
        for (rel, content) in map {
            if content.len() > MAX_SITE_FILE_BYTES {
                bail!("file '{rel}' exceeds maximum size ({MAX_SITE_FILE_BYTES} bytes)");
            }
            let clean = sanitize_rel_site_file(rel)?;
            write_site_file_contained(&root, &clean, content)?;
        }
    }
    Ok(())
}

/// Write one bundle file under `root`, refusing to follow symlinks out of the
/// site directory: the destination's parent chain is canonicalized and must
/// stay inside `root`, and a destination that already exists as a symlink is
/// refused rather than truncated through (which would silently overwrite a
/// file outside the site directory).
fn write_site_file_contained(root: &Path, rel: &Path, content: &str) -> Result<()> {
    let dest = root.join(rel);
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("invalid site file path '{}'", rel.display()))?;
    std::fs::create_dir_all(parent)?;
    let canon_parent = std::fs::canonicalize(parent).with_context(|| {
        format!(
            "failed to resolve site file directory '{}'",
            parent.display()
        )
    })?;
    if !canon_parent.starts_with(root) {
        bail!(
            "refusing to write site file '{}': its directory resolves outside the site directory",
            rel.display()
        );
    }
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            bail!(
                "refusing to overwrite site file '{}': it is a symlink",
                rel.display()
            );
        }
    }
    let file_name = dest
        .file_name()
        .ok_or_else(|| anyhow!("invalid site file path '{}'", rel.display()))?;
    std::fs::write(canon_parent.join(file_name), content)?;
    Ok(())
}

pub(super) fn titleize_slug(slug: &str) -> String {
    slug.split('-')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut ch = part.chars();
            match ch.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + ch.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
