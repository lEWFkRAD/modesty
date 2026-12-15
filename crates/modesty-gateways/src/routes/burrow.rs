//! Burrow target discovery and single-use nonce-gated jump routes.
//!
//! Security model:
//! - Target discovery returns connection metadata ONLY (never private keys, IdentityFile contents,
//!   tokens, or passwords).
//! - Every jump requires a fresh, single-use 60-second confirm nonce bound to `target_id`.
//! - `autonomous_dispatch` is structurally `false` — jumps must be interactively confirmed.

use axum::{
    extract::Query,
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const NONCE_TTL: Duration = Duration::from_secs(60);
const DEFAULT_SSH_PORT: u16 = 22;
const DEFAULT_STREAM_PORT: u16 = 8793;
const HOLOGRAM_TRIGGER_URL: &str = "http://127.0.0.1:8793/trigger/burrow";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BurrowTarget {
    pub id: String,
    pub label: String,
    pub role: String,
    pub tailnet_host: String,
    pub tailnet_ip: String,
    pub ssh_host: String,
    pub ssh_user: String,
    pub ssh_port: u16,
    pub stream_port: u16,
    pub online: bool,
    pub nonce: String,
}

#[derive(Debug, Clone)]
struct NonceEntry {
    target: BurrowTarget,
    expires_at: Instant,
}

#[derive(Debug, Clone, Serialize)]
struct ActiveBurrowSession {
    session_id: String,
    target_id: String,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct BurrowTargetsQuery {
    pub(crate) all: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct BurrowJumpReq {
    #[serde(default)]
    pub(crate) target_id: String,
    #[serde(default)]
    pub(crate) nonce: String,
}

#[derive(Debug, Clone, Default)]
struct RawTarget {
    id: String,
    label: String,
    role: String,
    tailnet_host: String,
    tailnet_ip: String,
    ssh_host: String,
    ssh_user: String,
    ssh_port: u16,
    stream_port: u16,
    online: bool,
    client_sold: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SshHostMeta {
    alias: String,
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
}

#[derive(Debug, Clone, Default)]
struct TailscalePeerStatus {
    dns_name: String,
    host_name: String,
    ips: Vec<String>,
    online: bool,
}

fn nonce_store() -> &'static Mutex<HashMap<String, NonceEntry>> {
    static STORE: OnceLock<Mutex<HashMap<String, NonceEntry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn active_session_store() -> &'static Mutex<Option<ActiveBurrowSession>> {
    static ACTIVE: OnceLock<Mutex<Option<ActiveBurrowSession>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(None))
}

fn issue_nonce_in(store: &Mutex<HashMap<String, NonceEntry>>, target: &BurrowTarget) -> String {
    let now = Instant::now();
    let nonce = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut stored_target = target.clone();
    stored_target.nonce = nonce.clone();

    if let Ok(mut guard) = store.lock() {
        guard.retain(|_, entry| entry.expires_at > now);
        guard.insert(
            nonce.clone(),
            NonceEntry {
                target: stored_target,
                expires_at: now + NONCE_TTL,
            },
        );
    }
    nonce
}

fn consume_nonce_in(
    store: &Mutex<HashMap<String, NonceEntry>>,
    target_id: &str,
    nonce: &str,
    now: Instant,
) -> Result<BurrowTarget, (StatusCode, String)> {
    let target_id = target_id.trim();
    let nonce = nonce.trim();
    if target_id.is_empty() || nonce.is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            "missing target_id or confirm nonce".to_string(),
        ));
    }

    let mut guard = store.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "nonce store lock poisoned".to_string(),
        )
    })?;

    guard.retain(|_, entry| entry.expires_at > now);

    let Some(entry) = guard.get(nonce) else {
        return Err((
            StatusCode::FORBIDDEN,
            "invalid, expired, or already consumed confirm nonce".to_string(),
        ));
    };

    if entry.target.id != target_id {
        return Err((
            StatusCode::FORBIDDEN,
            "confirm nonce does not match requested target_id".to_string(),
        ));
    }

    let consumed = guard.remove(nonce).ok_or_else(|| {
        (
            StatusCode::FORBIDDEN,
            "confirm nonce already consumed".to_string(),
        )
    })?;

    Ok(consumed.target)
}

fn include_all_flag(val: Option<&str>) -> bool {
    matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

fn home_dir_path() -> Option<PathBuf> {
    dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

fn fleet_toml_path() -> PathBuf {
    if let Some(home) = home_dir_path() {
        let candidate = home.join("fleet-ops").join("fleet.toml");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from("/home/modesty-owner/fleet-ops/fleet.toml")
}

fn ssh_config_path() -> Option<PathBuf> {
    home_dir_path().map(|h| h.join(".ssh").join("config"))
}

fn desktop_prefs_path() -> Option<PathBuf> {
    home_dir_path().map(|h| h.join(".modesty").join("desktop-prefs.json"))
}

fn parse_fleet_toml_str(content: &str) -> Vec<RawTarget> {
    let Ok(val) = toml::from_str::<toml::Value>(content) else {
        return Vec::new();
    };
    let Some(nodes) = val.get("nodes").and_then(|v| v.as_table()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (id, node_val) in nodes {
        let Some(tbl) = node_val.as_table() else {
            continue;
        };
        let get_str = |k: &str| -> String {
            tbl.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let status = get_str("status").to_ascii_lowercase();
        let role = get_str("role");
        let client_sold = status == "client-sold"
            || status == "client_sold"
            || role.to_ascii_lowercase().contains("client-sold");

        let label = {
            let l = get_str("label");
            if l.is_empty() {
                id.clone()
            } else {
                l
            }
        };
        let tailnet_host = get_str("tailnet_host");
        let tailnet_ip = get_str("tailnet_ip");
        let ssh_host = {
            let explicit = get_str("ssh_host");
            if !explicit.is_empty() {
                explicit
            } else if !tailnet_ip.is_empty() {
                tailnet_ip.clone()
            } else if !tailnet_host.is_empty() {
                tailnet_host.clone()
            } else {
                id.clone()
            }
        };
        let ssh_user = get_str("ssh_user");
        let ssh_port = tbl
            .get("ssh_port")
            .and_then(|v| v.as_integer())
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_SSH_PORT);
        let stream_port = tbl
            .get("stream_port")
            .and_then(|v| v.as_integer())
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_STREAM_PORT);

        out.push(RawTarget {
            id: id.clone(),
            label,
            role,
            tailnet_host,
            tailnet_ip,
            ssh_host,
            ssh_user,
            ssh_port,
            stream_port,
            online: false,
            client_sold,
        });
    }
    out
}

/// Parse OpenSSH config `Host` blocks extracting metadata ONLY (alias, HostName, User, Port).
/// Deliberately ignores `IdentityFile`, `CertificateFile`, `ProxyCommand`, tokens, and secrets.
fn parse_ssh_config_metadata(content: &str) -> Vec<SshHostMeta> {
    let mut results: Vec<SshHostMeta> = Vec::new();
    let mut current_indices: Vec<usize> = Vec::new();

    for raw_line in content.lines() {
        let line = match raw_line.split('#').next() {
            Some(s) => s.trim(),
            None => continue,
        };
        if line.is_empty() {
            continue;
        }

        // OpenSSH allows either whitespace or `=` between keyword and argument(s).
        let (key, val) = if let Some(eq_idx) = line.find('=') {
            let ws_idx = line.find(char::is_whitespace).unwrap_or(usize::MAX);
            if eq_idx < ws_idx {
                (line[..eq_idx].trim(), line[eq_idx + 1..].trim())
            } else {
                let mut parts = line.splitn(2, char::is_whitespace);
                (
                    parts.next().unwrap_or("").trim(),
                    parts.next().unwrap_or("").trim(),
                )
            }
        } else {
            let mut parts = line.splitn(2, char::is_whitespace);
            (
                parts.next().unwrap_or("").trim(),
                parts.next().unwrap_or("").trim(),
            )
        };

        if key.is_empty() || val.is_empty() {
            continue;
        }

        let key_lower = key.to_ascii_lowercase();
        let val_unquoted = val.trim_matches('"').trim_matches('\'').trim();

        match key_lower.as_str() {
            "host" => {
                current_indices.clear();
                // Keep only concrete host aliases (skip wildcards and negations).
                // For multi-alias blocks like `Host hiby r6iii`, take the primary alias.
                if let Some(primary) = val
                    .split_whitespace()
                    .map(|s| s.trim_matches('"').trim_matches('\''))
                    .find(|a| {
                        !a.is_empty() && !a.contains('*') && !a.contains('?') && !a.starts_with('!')
                    })
                {
                    if let Some(pos) = results
                        .iter()
                        .position(|r| r.alias.eq_ignore_ascii_case(primary))
                    {
                        current_indices.push(pos);
                    } else {
                        let idx = results.len();
                        results.push(SshHostMeta {
                            alias: primary.to_string(),
                            hostname: None,
                            user: None,
                            port: None,
                        });
                        current_indices.push(idx);
                    }
                }
            }
            "match" => {
                // Stop attributing directives once a Match block starts.
                current_indices.clear();
            }
            "hostname" => {
                for &idx in &current_indices {
                    if results[idx].hostname.is_none() && !val_unquoted.is_empty() {
                        results[idx].hostname = Some(val_unquoted.to_string());
                    }
                }
            }
            "user" => {
                for &idx in &current_indices {
                    if results[idx].user.is_none() && !val_unquoted.is_empty() {
                        results[idx].user = Some(val_unquoted.to_string());
                    }
                }
            }
            "port" => {
                if let Ok(port) = val_unquoted.parse::<u16>() {
                    if port > 0 {
                        for &idx in &current_indices {
                            if results[idx].port.is_none() {
                                results[idx].port = Some(port);
                            }
                        }
                    }
                }
            }
            // Explicitly ignore IdentityFile, CertificateFile, ProxyCommand, etc.
            _ => {}
        }
    }

    results
}

fn merge_desktop_prefs_stream_endpoints(
    targets: &mut BTreeMap<String, RawTarget>,
    prefs_content: &str,
) {
    let Ok(root) = serde_json::from_str::<Value>(prefs_content) else {
        return;
    };
    let Some(endpoints) = root
        .get("streamEndpoints")
        .or_else(|| root.get("stream_endpoints"))
    else {
        return;
    };

    let apply_entry = |targets: &mut BTreeMap<String, RawTarget>,
                       id_hint: Option<&str>,
                       host: Option<&str>,
                       port: Option<u16>,
                       label: Option<&str>| {
        let port = port.filter(|&p| p > 0);
        // Try matching an existing target by id, ssh_host, tailnet_host, or tailnet_ip.
        let matched_key = targets
            .iter()
            .find(|(k, t)| {
                id_hint.is_some_and(|id| k.eq_ignore_ascii_case(id))
                    || host.is_some_and(|h| {
                        !h.is_empty()
                            && (t.ssh_host.eq_ignore_ascii_case(h)
                                || t.tailnet_host.eq_ignore_ascii_case(h)
                                || t.tailnet_ip.eq_ignore_ascii_case(h))
                    })
            })
            .map(|(k, _)| k.clone());

        if let Some(key) = matched_key {
            if let Some(entry) = targets.get_mut(&key) {
                if let Some(p) = port {
                    entry.stream_port = p;
                }
                if let Some(l) = label.filter(|s| !s.is_empty()) {
                    if entry.label.is_empty() || entry.label == entry.id {
                        entry.label = l.to_string();
                    }
                }
            }
        } else if let Some(id) = id_hint.or(host).map(str::trim).filter(|s| !s.is_empty()) {
            let host_str = host.unwrap_or(id).trim().to_string();
            targets.insert(
                id.to_string(),
                RawTarget {
                    id: id.to_string(),
                    label: label.filter(|s| !s.is_empty()).unwrap_or(id).to_string(),
                    role: "Saved stream endpoint".to_string(),
                    tailnet_host: String::new(),
                    tailnet_ip: String::new(),
                    ssh_host: host_str,
                    ssh_user: String::new(),
                    ssh_port: DEFAULT_SSH_PORT,
                    stream_port: port.unwrap_or(DEFAULT_STREAM_PORT),
                    online: false,
                    client_sold: false,
                },
            );
        }
    };

    if let Some(arr) = endpoints.as_array() {
        for item in arr {
            if let Some(obj) = item.as_object() {
                let id_hint = obj
                    .get("id")
                    .or_else(|| obj.get("name"))
                    .and_then(|v| v.as_str());
                let host = obj
                    .get("host")
                    .or_else(|| obj.get("hostname"))
                    .or_else(|| obj.get("tailnet_host"))
                    .or_else(|| obj.get("tailnet_ip"))
                    .or_else(|| obj.get("ssh_host"))
                    .and_then(|v| v.as_str());
                let port = obj
                    .get("stream_port")
                    .or_else(|| obj.get("port"))
                    .and_then(|v| v.as_u64())
                    .and_then(|p| u16::try_from(p).ok());
                let label = obj.get("label").and_then(|v| v.as_str());
                apply_entry(targets, id_hint, host, port, label);
            }
        }
    } else if let Some(map) = endpoints.as_object() {
        for (k, v) in map {
            if let Some(p) = v.as_u64().and_then(|n| u16::try_from(n).ok()) {
                apply_entry(targets, Some(k), None, Some(p), None);
            } else if let Some(obj) = v.as_object() {
                let host = obj
                    .get("host")
                    .or_else(|| obj.get("hostname"))
                    .or_else(|| obj.get("tailnet_host"))
                    .or_else(|| obj.get("ssh_host"))
                    .and_then(|v| v.as_str());
                let port = obj
                    .get("stream_port")
                    .or_else(|| obj.get("port"))
                    .and_then(|v| v.as_u64())
                    .and_then(|p| u16::try_from(p).ok());
                let label = obj.get("label").and_then(|v| v.as_str());
                apply_entry(targets, Some(k), host, port, label);
            }
        }
    }
}

async fn probe_tailscale_peers() -> Vec<TailscalePeerStatus> {
    let fut = tokio::process::Command::new("tailscale")
        .args(["status", "--json"])
        .output();
    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(2), fut).await else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let Ok(root) = serde_json::from_slice::<Value>(&output.stdout) else {
        return Vec::new();
    };

    let mut peers = Vec::new();
    let mut extract_node = |node: &Value, default_online: bool| {
        let dns_name = node
            .get("DNSName")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let host_name = node
            .get("HostName")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let ips = node
            .get("TailscaleIPs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let online = node
            .get("Online")
            .and_then(|v| v.as_bool())
            .unwrap_or(default_online);
        if !dns_name.is_empty() || !host_name.is_empty() || !ips.is_empty() {
            peers.push(TailscalePeerStatus {
                dns_name,
                host_name,
                ips,
                online,
            });
        }
    };

    if let Some(self_node) = root.get("Self") {
        extract_node(self_node, true);
    }
    if let Some(peer_map) = root.get("Peer").and_then(|v| v.as_object()) {
        for peer in peer_map.values() {
            extract_node(peer, false);
        }
    }
    peers
}

fn enrich_tailscale_status(
    targets: &mut BTreeMap<String, RawTarget>,
    peers: &[TailscalePeerStatus],
) {
    for target in targets.values_mut() {
        let id_l = target.id.to_ascii_lowercase();
        let th_l = target
            .tailnet_host
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let sh_l = target.ssh_host.trim_end_matches('.').to_ascii_lowercase();

        if let Some(peer) = peers.iter().find(|p| {
            (!th_l.is_empty() && p.dns_name == th_l)
                || (!target.tailnet_ip.is_empty()
                    && p.ips.iter().any(|ip| ip == &target.tailnet_ip))
                || (!sh_l.is_empty()
                    && (p.dns_name == sh_l
                        || p.host_name == sh_l
                        || p.ips.iter().any(|ip| ip == &sh_l)))
                || (!id_l.is_empty() && p.host_name == id_l)
        }) {
            target.online = peer.online;
            if target.tailnet_host.is_empty() && !peer.dns_name.is_empty() {
                target.tailnet_host = peer.dns_name.clone();
            }
            if target.tailnet_ip.is_empty() {
                if let Some(ip4) = peer.ips.iter().find(|ip| ip.contains('.')) {
                    target.tailnet_ip = ip4.clone();
                }
            }
        }
    }
}

fn discover_raw_targets(
    fleet_path: Option<&Path>,
    ssh_path: Option<&Path>,
    prefs_path: Option<&Path>,
    tailscale_peers: &[TailscalePeerStatus],
    include_all: bool,
) -> Vec<RawTarget> {
    let mut map: BTreeMap<String, RawTarget> = BTreeMap::new();

    // 1. Parse fleet.toml [nodes.*] (gracefully skip if absent)
    if let Some(path) = fleet_path {
        if let Ok(content) = std::fs::read_to_string(path) {
            for node in parse_fleet_toml_str(&content) {
                map.insert(node.id.clone(), node);
            }
        }
    }

    // 2. Parse ~/.ssh/config Host blocks (metadata ONLY)
    if let Some(path) = ssh_path {
        if let Ok(content) = std::fs::read_to_string(path) {
            for ssh in parse_ssh_config_metadata(&content) {
                let matched_key = map
                    .iter()
                    .find(|(k, t)| {
                        k.eq_ignore_ascii_case(&ssh.alias)
                            || ssh.hostname.as_deref().is_some_and(|h| {
                                !h.is_empty()
                                    && (t.tailnet_ip.eq_ignore_ascii_case(h)
                                        || t.tailnet_host.eq_ignore_ascii_case(h)
                                        || t.ssh_host.eq_ignore_ascii_case(h))
                            })
                    })
                    .map(|(k, _)| k.clone());

                if let Some(key) = matched_key {
                    if let Some(entry) = map.get_mut(&key) {
                        if let Some(hn) = ssh.hostname {
                            if entry.ssh_host.is_empty() || entry.ssh_host == entry.id {
                                entry.ssh_host = hn;
                            }
                        }
                        if let Some(u) = ssh.user {
                            if entry.ssh_user.is_empty() {
                                entry.ssh_user = u;
                            }
                        }
                        if let Some(p) = ssh.port {
                            entry.ssh_port = p;
                        }
                    }
                } else {
                    let host = ssh.hostname.unwrap_or_else(|| ssh.alias.clone());
                    map.insert(
                        ssh.alias.clone(),
                        RawTarget {
                            id: ssh.alias.clone(),
                            label: ssh.alias.clone(),
                            role: "SSH host".to_string(),
                            tailnet_host: String::new(),
                            tailnet_ip: String::new(),
                            ssh_host: host,
                            ssh_user: ssh.user.unwrap_or_default(),
                            ssh_port: ssh.port.unwrap_or(DEFAULT_SSH_PORT),
                            stream_port: DEFAULT_STREAM_PORT,
                            online: false,
                            client_sold: false,
                        },
                    );
                }
            }
        }
    }

    // 3. Merge saved streamEndpoints from desktop-prefs.json
    if let Some(path) = prefs_path {
        if let Ok(content) = std::fs::read_to_string(path) {
            merge_desktop_prefs_stream_endpoints(&mut map, &content);
        }
    }

    // 4. Enrich online/offline status from tailscale status --json
    enrich_tailscale_status(&mut map, tailscale_peers);

    // 5. Filter client-sold nodes unless ?all=1
    if !include_all {
        map.retain(|_, t| !t.client_sold);
    }

    // 6. Always include "home" (onyx-linux) as a clean return target first
    let onyx_base = map.get("onyx-linux").cloned();
    let home_target = match onyx_base {
        Some(mut base) => {
            base.id = "home".to_string();
            if base.label.is_empty() {
                base.label = "Onyx-Linux (Home)".to_string();
            } else if !base.label.to_ascii_lowercase().contains("home") {
                base.label = format!("{} (Home)", base.label);
            }
            if base.role.is_empty() {
                base.role = "Home workstation (onyx-linux)".to_string();
            }
            base.online = true;
            base
        }
        None => RawTarget {
            id: "home".to_string(),
            label: "Onyx-Linux (Home)".to_string(),
            role: "Home workstation (onyx-linux)".to_string(),
            tailnet_host: "onyx-linux".to_string(),
            tailnet_ip: "127.0.0.1".to_string(),
            ssh_host: "onyx-linux".to_string(),
            ssh_user: std::env::var("USER").unwrap_or_default(),
            ssh_port: DEFAULT_SSH_PORT,
            stream_port: DEFAULT_STREAM_PORT,
            online: true,
            client_sold: false,
        },
    };

    let mut ordered = Vec::with_capacity(map.len() + 1);
    ordered.push(home_target);
    for (id, item) in map {
        if id == "home" {
            continue;
        }
        ordered.push(item);
    }
    ordered
}

/// `GET /api/burrow/targets`
pub(crate) async fn api_burrow_targets(Query(q): Query<BurrowTargetsQuery>) -> Json<Value> {
    let include_all = include_all_flag(q.all.as_deref());
    let peers = probe_tailscale_peers().await;

    let fleet_path = fleet_toml_path();
    let ssh_path = ssh_config_path();
    let prefs_path = desktop_prefs_path();

    let raw_targets = discover_raw_targets(
        Some(fleet_path.as_path()),
        ssh_path.as_deref(),
        prefs_path.as_deref(),
        &peers,
        include_all,
    );

    let store = nonce_store();
    let targets: Vec<BurrowTarget> = raw_targets
        .into_iter()
        .map(|raw| {
            let mut target = BurrowTarget {
                id: raw.id,
                label: raw.label,
                role: raw.role,
                tailnet_host: raw.tailnet_host,
                tailnet_ip: raw.tailnet_ip,
                ssh_host: raw.ssh_host,
                ssh_user: raw.ssh_user,
                ssh_port: raw.ssh_port,
                stream_port: raw.stream_port,
                online: raw.online,
                nonce: String::new(),
            };
            target.nonce = issue_nonce_in(store, &target);
            target
        })
        .collect();

    Json(json!({
        "targets": targets,
        "autonomous_dispatch": false,
    }))
}

/// `POST /api/burrow/jump`
pub(crate) async fn api_burrow_jump(
    headers: HeaderMap,
    Json(req): Json<BurrowJumpReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let target = consume_nonce_in(nonce_store(), &req.target_id, &req.nonce, Instant::now())
        .map_err(|(code, msg)| {
            (
                code,
                Json(json!({
                    "ok": false,
                    "error": msg,
                    "autonomous_dispatch": false,
                })),
            )
        })?;

    let session_id = uuid::Uuid::new_v4().to_string();
    if let Ok(mut active) = active_session_store().lock() {
        *active = Some(ActiveBurrowSession {
            session_id: session_id.clone(),
            target_id: target.id.clone(),
        });
    }

    // Optional non-blocking fire-and-forget trigger to local hologram listener if up.
    let bearer_token = crate::auth::extract_bearer_token(&headers)
        .or_else(|| std::env::var("MODESTY_API_TOKEN").ok())
        .or_else(|| std::env::var("MODESTY_WEB_TOKEN").ok())
        .unwrap_or_default();
    let trigger_payload = json!({
        "session_id": session_id,
        "target": target,
    });
    tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_millis(750))
            .build()
        else {
            return;
        };
        let mut req_builder = client.post(HOLOGRAM_TRIGGER_URL).json(&trigger_payload);
        if !bearer_token.is_empty() {
            req_builder = req_builder.bearer_auth(bearer_token);
        }
        let _ = req_builder.send().await;
    });

    Ok(Json(json!({
        "ok": true,
        "target": target,
        "session_id": session_id,
    })))
}

/// `POST /api/burrow/home`
pub(crate) async fn api_burrow_home() -> Json<Value> {
    if let Ok(mut active) = active_session_store().lock() {
        *active = None;
    }
    Json(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target(id: &str) -> BurrowTarget {
        BurrowTarget {
            id: id.to_string(),
            label: format!("Node {}", id),
            role: "test".to_string(),
            tailnet_host: format!("{}.tail0a1b2c.ts.net", id),
            tailnet_ip: "100.64.0.10".to_string(),
            ssh_host: "100.64.0.10".to_string(),
            ssh_user: "tester".to_string(),
            ssh_port: 22,
            stream_port: 8793,
            online: true,
            nonce: String::new(),
        }
    }

    #[test]
    fn nonce_issue_single_use_and_replay_rejected() {
        let store: Mutex<HashMap<String, NonceEntry>> = Mutex::new(HashMap::new());
        let target = sample_target("winhost");

        let nonce = issue_nonce_in(&store, &target);
        assert!(nonce.len() >= 32);

        // Mismatched target_id must be rejected with 403 and must NOT consume valid nonce for another target.
        let mismatch = consume_nonce_in(&store, "mac-mini", &nonce, Instant::now());
        assert_eq!(mismatch.unwrap_err().0, StatusCode::FORBIDDEN);

        // Missing nonce must be rejected with 403.
        let missing = consume_nonce_in(&store, "winhost", "", Instant::now());
        assert_eq!(missing.unwrap_err().0, StatusCode::FORBIDDEN);

        // Valid single-use consumption succeeds.
        let consumed = consume_nonce_in(&store, "winhost", &nonce, Instant::now())
            .expect("fresh nonce should succeed");
        assert_eq!(consumed.id, "winhost");

        // Replay of consumed nonce must be rejected with 403.
        let replay = consume_nonce_in(&store, "winhost", &nonce, Instant::now());
        assert_eq!(replay.unwrap_err().0, StatusCode::FORBIDDEN);

        // Expired nonce must be rejected with 403.
        let nonce2 = issue_nonce_in(&store, &target);
        let expired = consume_nonce_in(
            &store,
            "winhost",
            &nonce2,
            Instant::now() + NONCE_TTL + Duration::from_secs(1),
        );
        assert_eq!(expired.unwrap_err().0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn ssh_config_metadata_only_never_exposes_identity_file() {
        let ssh_cfg = r#"
# Global defaults
Host *
    ServerAliveInterval 30
    IdentityFile ~/.ssh/id_super_secret

Host winhost
    HostName 100.64.0.21
    User Administrator
    IdentityFile /home/modesty-owner/.ssh/private_winhost_key
    ProxyCommand ssh -W %h:%p bastion

Host hiby r6iii
    HostName 192.168.1.20
    Port 8022
    User u0_a123
    IdentityFile ~/.ssh/hiby_ed25519
    CertificateFile ~/.ssh/hiby_cert.pub
"#;

        let parsed = parse_ssh_config_metadata(ssh_cfg);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].alias, "winhost");
        assert_eq!(parsed[0].hostname.as_deref(), Some("100.64.0.21"));
        assert_eq!(parsed[0].user.as_deref(), Some("Administrator"));
        assert_eq!(parsed[0].port, None);

        assert_eq!(parsed[1].alias, "hiby");
        assert_eq!(parsed[1].hostname.as_deref(), Some("192.168.1.20"));
        assert_eq!(parsed[1].user.as_deref(), Some("u0_a123"));
        assert_eq!(parsed[1].port, Some(8022));

        // Verify IdentityFile / key paths never appear when discovering targets and serializing JSON.
        let tmp = tempfile::NamedTempFile::new().expect("temp ssh config");
        std::fs::write(tmp.path(), ssh_cfg).expect("write temp ssh config");
        let raw = discover_raw_targets(None, Some(tmp.path()), None, &[], false);
        let targets: Vec<BurrowTarget> = raw
            .into_iter()
            .map(|r| BurrowTarget {
                id: r.id,
                label: r.label,
                role: r.role,
                tailnet_host: r.tailnet_host,
                tailnet_ip: r.tailnet_ip,
                ssh_host: r.ssh_host,
                ssh_user: r.ssh_user,
                ssh_port: r.ssh_port,
                stream_port: r.stream_port,
                online: r.online,
                nonce: "test".to_string(),
            })
            .collect();
        let serialized = serde_json::to_string(&targets).expect("serialize targets");
        assert!(!serialized.contains("IdentityFile"));
        assert!(!serialized.contains("private_winhost_key"));
        assert!(!serialized.contains("hiby_ed25519"));
        assert!(!serialized.contains("id_super_secret"));
        assert!(!serialized.contains("ProxyCommand"));
        assert!(targets.iter().any(|t| t.id == "home"));
        assert!(targets.iter().any(|t| t.id == "hiby" && t.ssh_port == 8022));
    }

    #[test]
    fn fleet_toml_hides_client_sold_by_default_and_shows_with_all() {
        let toml_text = r#"
[nodes.onyx-linux]
label = "Onyx-Linux"
role = "Primary workstation"
tailnet_host = "onyx-linux.tail0a1b2c.ts.net"
tailnet_ip = "100.64.0.20"
ssh_user = "modesty-owner"
ssh_port = 22
status = "active"

[nodes.client-box]
label = "Client Box"
role = "Sold appliance"
tailnet_host = "client.tail0a1b2c.ts.net"
tailnet_ip = "100.99.99.99"
ssh_user = "client"
status = "client-sold"
"#;
        let tmp = tempfile::NamedTempFile::new().expect("temp fleet toml");
        std::fs::write(tmp.path(), toml_text).expect("write temp fleet toml");

        let default_targets = discover_raw_targets(Some(tmp.path()), None, None, &[], false);
        assert!(default_targets.iter().any(|t| t.id == "home"));
        assert!(!default_targets.iter().any(|t| t.id == "client-box"));

        let all_targets = discover_raw_targets(Some(tmp.path()), None, None, &[], true);
        assert!(all_targets.iter().any(|t| t.id == "client-box"));
    }
}
